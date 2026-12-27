use std::collections::HashSet;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::adapters::fs::{self, Lease};
use crate::adapters::git;
use crate::adapters::process::{self, Ended, RunError};
use crate::command::{CommandError, CommandErrorCode};
use crate::model::{ArtifactKind, Millis, NodeKind, NodeState, Run, TargetSnapshot};

pub const SCHEMA_VERSION: u32 = 1;
pub const DEFAULT_CHECK_TIMEOUT_SECS: u64 = 3600;
pub const MAX_QUEUE_BYTES: usize = 16 * 1024 * 1024;
pub const ENQUEUE_LIMIT_BYTES: usize = MAX_QUEUE_BYTES / 2;
const QUEUE_LOCK_WAIT: Duration = Duration::from_secs(10);
const PROTECTED_BRANCHES: [&str; 2] = ["main", "master"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryState {
    Waiting,
    Checking,
    Merged,
    Returned,
}

impl EntryState {
    pub fn finished(self) -> bool {
        matches!(self, Self::Merged | Self::Returned)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReturnReason {
    TipChanged,
    Empty,
    Uncommitted,
    Conflict,
    CheckFailed,
    CheckTimeout,
    CheckChangedTree,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckRecord {
    pub candidate: String,
    pub argv: Vec<String>,
    pub exit_code: Option<i32>,
    pub log: PathBuf,
    pub duration_ms: u64,
    pub passed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub seq: u64,
    pub run_id: String,
    pub source_branch: String,
    pub tip_sha: String,
    pub base_sha: String,
    pub dirty_digest: String,
    pub enqueued_at: Millis,
    pub state: EntryState,
    #[serde(default)]
    pub head_before: Option<String>,
    #[serde(default)]
    pub candidate: Option<String>,
    #[serde(default)]
    pub attempt: u32,
    #[serde(default)]
    pub merge_commit: Option<String>,
    #[serde(default)]
    pub already_merged: bool,
    #[serde(default)]
    pub reason: Option<ReturnReason>,
    #[serde(default)]
    pub source_tip: Option<String>,
    #[serde(default)]
    pub conflicts: Vec<String>,
    #[serde(default)]
    pub check: Option<CheckRecord>,
    #[serde(default)]
    pub finished_at: Option<Millis>,
}

impl Entry {
    pub fn passed_candidate(&self) -> Option<&str> {
        self.candidate.as_deref().filter(|candidate| {
            self.check
                .as_ref()
                .is_some_and(|check| check.passed && check.candidate == *candidate)
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Queue {
    pub schema_version: u32,
    pub repository: PathBuf,
    pub branch: String,
    pub entries: Vec<Entry>,
}

fn object_id(value: &str) -> bool {
    (value.len() == 40 || value.len() == 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn source_branch(run_id: &str) -> String {
    format!("noa-workflow/{run_id}")
}

impl Queue {
    pub fn new(repository: PathBuf, branch: String) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            repository,
            branch,
            entries: Vec::new(),
        }
    }

    pub fn validate(&self, repository: &Path, branch: &str) -> Result<(), String> {
        if self.schema_version != SCHEMA_VERSION {
            return Err(format!(
                "統合キューの形式 {} には対応していません",
                self.schema_version
            ));
        }
        if self.repository != repository || self.branch != branch {
            return Err("統合キューのリポジトリ・ブランチが一致しません".into());
        }
        let mut previous = 0;
        let mut checking = 0;
        let mut seen = HashSet::new();
        for entry in &self.entries {
            if entry.seq <= previous {
                return Err("統合キューの順序番号が増加していません".into());
            }
            previous = entry.seq;
            if !crate::model::valid_id(&entry.run_id)
                || entry.source_branch != source_branch(&entry.run_id)
                || !object_id(&entry.tip_sha)
                || !object_id(&entry.base_sha)
                || entry.candidate.as_deref().is_some_and(|c| !object_id(c))
                || entry.dirty_digest.is_empty()
                || !seen.insert(entry.run_id.as_str())
            {
                return Err(format!("統合キューの項目 {} が不正です", entry.seq));
            }
            if let Some(check) = &entry.check
                && (!object_id(&check.candidate)
                    || (check.passed
                        && (check.exit_code != Some(0)
                            || entry.candidate.as_deref() != Some(check.candidate.as_str()))))
            {
                return Err(format!(
                    "統合キューの項目 {} の検査記録が候補・終了コードと矛盾しています",
                    entry.seq
                ));
            }
            if entry.state == EntryState::Checking {
                checking += 1;
                if entry.head_before.is_none() {
                    return Err(format!(
                        "検査中の項目 {} に開始時のブランチ先頭がありません",
                        entry.seq
                    ));
                }
            }
        }
        if checking > 1 {
            return Err("検査中の項目が複数あります".into());
        }
        Ok(())
    }

    pub fn encode(&self, limit: usize) -> Result<Vec<u8>, String> {
        let bytes = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        if bytes.len() > limit {
            return Err(format!(
                "統合キューが上限 {limit} バイトを超えるため保存できません"
            ));
        }
        Ok(bytes)
    }

    pub fn find_run(&self, run_id: &str) -> Option<&Entry> {
        self.entries.iter().find(|entry| entry.run_id == run_id)
    }

    pub fn append(
        &mut self,
        run_id: &str,
        target: &TargetSnapshot,
        now: Millis,
    ) -> Result<Entry, String> {
        let seq = match self.entries.last() {
            Some(last) => last
                .seq
                .checked_add(1)
                .ok_or("統合キューの順序番号が上限に達しました")?,
            None => 1,
        };
        let entry = Entry {
            seq,
            run_id: run_id.to_owned(),
            source_branch: source_branch(run_id),
            tip_sha: target.head_sha.clone(),
            base_sha: target.base_sha.clone(),
            dirty_digest: target.dirty_digest.clone(),
            enqueued_at: now,
            state: EntryState::Waiting,
            head_before: None,
            candidate: None,
            attempt: 0,
            merge_commit: None,
            already_merged: false,
            reason: None,
            source_tip: None,
            conflicts: Vec::new(),
            check: None,
            finished_at: None,
        };
        self.entries.push(entry.clone());
        Ok(entry)
    }

    pub fn next(&self) -> Option<&Entry> {
        self.entries
            .iter()
            .find(|entry| entry.state == EntryState::Checking)
            .or_else(|| {
                self.entries
                    .iter()
                    .find(|entry| entry.state == EntryState::Waiting)
            })
    }

    pub fn position(&self, seq: u64) -> usize {
        match self.entries.iter().find(|entry| entry.seq == seq) {
            Some(entry) if !entry.state.finished() => {
                1 + self
                    .entries
                    .iter()
                    .filter(|other| other.seq < seq && !other.state.finished())
                    .count()
            }
            _ => 0,
        }
    }

    pub fn waiting(&self) -> usize {
        self.entries
            .iter()
            .filter(|entry| entry.state == EntryState::Waiting)
            .count()
    }
}

pub fn queue_dir(state_root: &Path, branch: &str) -> PathBuf {
    state_root
        .join("integration")
        .join(fs::hash(branch.as_bytes()))
}

pub fn refuse_default_branch(branch: &str, origin_default: Option<&str>) -> Result<(), String> {
    if PROTECTED_BRANCHES.contains(&branch) || origin_default == Some(branch) {
        return Err(format!(
            "{branch} は既定ブランチです。統合キューはローカルの統合ブランチだけに使えます"
        ));
    }
    Ok(())
}

pub fn check_admissible(run: &Run) -> Result<(), String> {
    if run.state != NodeState::Succeeded {
        return Err("成功した実行だけを統合キューに追加できます".into());
    }
    let approvals: Vec<_> = run
        .definition
        .nodes
        .iter()
        .filter(|node| node.kind == NodeKind::Approval)
        .collect();
    if approvals.is_empty() {
        return Err("承認工程のない実行は統合キューに追加できません".into());
    }
    let digest = run.target.digest();
    for approval in approvals {
        let approved = run.node(&approval.id).is_some_and(|node| {
            node.state == NodeState::Succeeded
                && node.outputs.iter().any(|artifact| {
                    artifact.kind == ArtifactKind::Approval && artifact.target_digest == digest
                })
        });
        if !approved {
            return Err(format!(
                "承認工程 {} が現在の対象に対して完了していません",
                approval.id
            ));
        }
    }
    if !object_id(&run.target.head_sha) || !object_id(&run.target.base_sha) {
        return Err("実行の対象コミットが不正です".into());
    }
    Ok(())
}

pub struct FreshObservation {
    pub source_tip: Option<String>,
    pub tip_in_branch: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Fresh {
    Return(ReturnReason),
    AlreadyMerged,
    Merge,
}

pub fn decide_fresh(entry: &Entry, observed: &FreshObservation) -> Fresh {
    if observed.source_tip.as_deref() != Some(entry.tip_sha.as_str()) {
        Fresh::Return(ReturnReason::TipChanged)
    } else if entry.tip_sha == entry.base_sha {
        Fresh::Return(ReturnReason::Empty)
    } else if entry.dirty_digest != fs::hash(&[]) {
        Fresh::Return(ReturnReason::Uncommitted)
    } else if observed.tip_in_branch {
        Fresh::AlreadyMerged
    } else {
        Fresh::Merge
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Resume {
    Merged,
    Publish,
    Rebuild,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CandidateSeen {
    Missing,
    InBranch,
    NotInBranch,
}

pub fn decide_resume(entry: &Entry, branch_tip: &str, seen: Option<CandidateSeen>) -> Resume {
    match (entry.passed_candidate(), seen) {
        (Some(_), Some(CandidateSeen::InBranch)) => Resume::Merged,
        (Some(_), Some(CandidateSeen::NotInBranch))
            if entry.head_before.as_deref() == Some(branch_tip) =>
        {
            Resume::Publish
        }
        _ => Resume::Rebuild,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Gate {
    Stop,
    Rebuild,
    Publish,
}

pub fn publish_gate(entry: &Entry, stop_requested: bool, parents: Option<&[String]>) -> Gate {
    let exact_parents = match (entry.head_before.as_deref(), parents) {
        (Some(head), Some(parents)) => parents == [head, entry.tip_sha.as_str()],
        _ => false,
    };
    if stop_requested {
        Gate::Stop
    } else if entry.passed_candidate().is_none() || !exact_parents {
        Gate::Rebuild
    } else {
        Gate::Publish
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    Passed,
    Returned(ReturnReason),
    Interrupted,
}

pub fn check_verdict(ended: Ended, tree_intact: bool) -> Verdict {
    match ended {
        Ended::Exited(0) if tree_intact => Verdict::Passed,
        Ended::Exited(0) => Verdict::Returned(ReturnReason::CheckChangedTree),
        Ended::Exited(_) | Ended::Signaled => Verdict::Returned(ReturnReason::CheckFailed),
        Ended::TimedOut => Verdict::Returned(ReturnReason::CheckTimeout),
        Ended::Interrupted => Verdict::Interrupted,
    }
}

pub fn publish_holder(
    worktrees: &[git::Worktree],
    branch_ref: &str,
    owned: &Path,
) -> Result<Option<PathBuf>, String> {
    let holders: Vec<_> = worktrees
        .iter()
        .filter(|worktree| worktree.branch.as_deref() == Some(branch_ref))
        .filter(|worktree| worktree.path != owned)
        .collect();
    match holders.as_slice() {
        [] => Ok(None),
        [holder] => Ok(Some(holder.path.clone())),
        _ => Err(format!(
            "{branch_ref} が複数のworktreeでチェックアウトされています"
        )),
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Enqueued {
    pub entry: Entry,
    pub replayed: bool,
    pub position: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Merged,
    Returned,
    Idle,
}

#[derive(Debug, Clone, Serialize)]
pub struct Integrated {
    pub outcome: Outcome,
    pub entry: Option<Entry>,
    pub waiting: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct Listing {
    pub branch: String,
    pub queue_dir: PathBuf,
    pub entries: Vec<Entry>,
}

fn invalid(message: impl Into<String>) -> CommandError {
    CommandError::new(CommandErrorCode::InvalidRequest, message)
}

fn conflict(message: impl Into<String>) -> CommandError {
    CommandError::new(CommandErrorCode::Conflict, message)
}

fn unavailable(message: impl Into<String>) -> CommandError {
    CommandError::new(CommandErrorCode::Unavailable, message)
}

fn storage(message: impl Into<String>) -> CommandError {
    CommandError::new(CommandErrorCode::Storage, message)
}

fn now() -> Millis {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| {
            duration.as_millis().min(u128::from(u64::MAX)) as u64
        })
}

fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned())
}

struct Target {
    repository: PathBuf,
    branch: String,
    dir: PathBuf,
}

impl Target {
    fn open(path: &Path, branch: &str, must_exist: bool) -> Result<Self, CommandError> {
        let repository = git::repository(path).map_err(unavailable)?;
        if !git::valid_branch_name(&repository, branch).map_err(unavailable)? {
            return Err(invalid(format!("ブランチ名が不正です: {branch}")));
        }
        let origin_default = git::origin_default_branch(&repository).map_err(unavailable)?;
        refuse_default_branch(branch, origin_default.as_deref()).map_err(invalid)?;
        let target = Self {
            dir: queue_dir(
                &crate::bundle::state_root(&repository).map_err(unavailable)?,
                branch,
            ),
            repository,
            branch: branch.to_owned(),
        };
        if must_exist && target.branch_tip()?.is_none() {
            return Err(invalid(format!("ブランチ {branch} がありません")));
        }
        Ok(target)
    }

    fn branch_ref(&self) -> String {
        format!("refs/heads/{}", self.branch)
    }

    fn branch_tip(&self) -> Result<Option<String>, CommandError> {
        git::resolve_commit(&self.repository, &self.branch_ref()).map_err(unavailable)
    }

    fn existing_tip(&self) -> Result<String, CommandError> {
        self.branch_tip()?
            .ok_or_else(|| conflict(format!("ブランチ {} がありません", self.branch)))
    }

    fn worktree(&self) -> PathBuf {
        self.dir.join("worktree")
    }

    fn queue_file(&self) -> PathBuf {
        self.dir.join("queue.json")
    }

    fn pgid_file(&self) -> PathBuf {
        self.dir.join("check.pgid")
    }

    fn read(&self) -> Result<Option<Queue>, CommandError> {
        let Some(bytes) =
            fs::read(&self.queue_file(), MAX_QUEUE_BYTES as u64).map_err(unavailable)?
        else {
            return Ok(None);
        };
        let queue: Queue = serde_json::from_slice(&bytes)
            .map_err(|e| unavailable(format!("統合キューを読めません: {e}")))?;
        queue
            .validate(&self.repository, &self.branch)
            .map_err(unavailable)?;
        Ok(Some(queue))
    }

    fn write(&self, queue: &Queue, limit: usize) -> Result<(), CommandError> {
        let bytes = queue.encode(limit).map_err(storage)?;
        fs::atomic_write(&self.queue_file(), &bytes).map_err(storage)
    }

    fn lock_queue(&self) -> Result<Lease, CommandError> {
        let started = Instant::now();
        loop {
            if let Some(lease) =
                Lease::try_acquire(&self.dir.join("queue.lock")).map_err(unavailable)?
            {
                return Ok(lease);
            }
            if started.elapsed() >= QUEUE_LOCK_WAIT {
                return Err(conflict("統合キューを別の操作が更新中です"));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn save(&self, entry: &Entry) -> Result<Queue, CommandError> {
        let _lock = self.lock_queue()?;
        let mut queue = self
            .read()?
            .ok_or_else(|| unavailable("統合キューが見つかりません"))?;
        let slot = queue
            .entries
            .iter_mut()
            .find(|saved| saved.seq == entry.seq && saved.run_id == entry.run_id)
            .ok_or_else(|| unavailable("統合キューの項目が見つかりません"))?;
        *slot = entry.clone();
        queue
            .validate(&self.repository, &self.branch)
            .map_err(unavailable)?;
        self.write(&queue, MAX_QUEUE_BYTES)?;
        Ok(queue)
    }

    fn busy(&self) -> CommandError {
        let running = match fs::read(&self.pgid_file(), 64) {
            Ok(Some(bytes)) => format!(
                "。記録された検査のプロセスグループ: {}",
                String::from_utf8_lossy(&bytes).trim()
            ),
            Ok(None) | Err(_) => String::new(),
        };
        conflict(format!(
            "この統合ブランチは別の integrate が処理中です{running}"
        ))
    }
}

fn read_saved_run(repository: &Path, run_id: &str) -> Result<Run, CommandError> {
    let state_root = crate::bundle::state_root(repository).map_err(unavailable)?;
    let path = crate::bundle::run_dir(&state_root.join("runs"), run_id)
        .map_err(invalid)?
        .join("run.json");
    match std::fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(invalid(format!("Workflow実行 {run_id} が見つかりません")));
        }
        Err(error) => return Err(unavailable(error.to_string())),
        Ok(_) => {}
    }
    crate::runner::read_run(repository, run_id).map_err(unavailable)
}

/// `run_checkout` names the checkout whose controller saved the run when it
/// is another worktree of the same repository than `path`. Its branch
/// `noa-workflow/<run-id>` is in the shared refs either way.
pub fn enqueue(
    path: &Path,
    branch: &str,
    run_id: &str,
    run_checkout: Option<&Path>,
) -> Result<Enqueued, CommandError> {
    if !crate::model::valid_id(run_id) {
        return Err(invalid("実行IDが不正です"));
    }
    let target = Target::open(path, branch, true)?;
    let run_repository = match run_checkout {
        Some(checkout) => {
            let checkout = git::repository(checkout).map_err(invalid)?;
            if git::common_dir(&checkout).map_err(unavailable)?
                != git::common_dir(&target.repository).map_err(unavailable)?
            {
                return Err(invalid(
                    "--run-repoは統合先と同じリポジトリのworktreeを指定してください",
                ));
            }
            checkout
        }
        None => target.repository.clone(),
    };
    let _lock = target.lock_queue()?;
    let mut queue = target
        .read()?
        .unwrap_or_else(|| Queue::new(target.repository.clone(), target.branch.clone()));
    if let Some(entry) = queue.find_run(run_id) {
        return Ok(Enqueued {
            entry: entry.clone(),
            replayed: true,
            position: queue.position(entry.seq),
        });
    }
    let run = read_saved_run(&run_repository, run_id)?;
    check_admissible(&run).map_err(invalid)?;
    let entry = queue.append(run_id, &run.target, now()).map_err(storage)?;
    target.write(&queue, ENQUEUE_LIMIT_BYTES)?;
    Ok(Enqueued {
        position: queue.position(entry.seq),
        entry,
        replayed: false,
    })
}

pub fn list(path: &Path, branch: &str) -> Result<Listing, CommandError> {
    let target = Target::open(path, branch, false)?;
    let entries = target
        .read()?
        .map(|queue| queue.entries)
        .unwrap_or_default();
    Ok(Listing {
        branch: target.branch,
        queue_dir: target.dir,
        entries,
    })
}

pub fn integrate(
    path: &Path,
    branch: &str,
    timeout: Duration,
    argv: &[String],
    interrupt: &AtomicBool,
) -> Result<Integrated, CommandError> {
    if argv.is_empty() {
        return Err(invalid("検査コマンドが必要です"));
    }
    let target = Target::open(path, branch, true)?;
    let idle = |queue: Option<&Queue>| Integrated {
        outcome: Outcome::Idle,
        entry: None,
        waiting: queue.map_or(0, Queue::waiting),
    };
    match target.read()? {
        Some(queue) if queue.next().is_some() => {}
        queue => return Ok(idle(queue.as_ref())),
    }
    let lease = Lease::try_acquire(&target.dir.join("integrate.lock"))
        .map_err(unavailable)?
        .ok_or_else(|| target.busy())?;
    let queue = target.read()?;
    let Some(entry) = queue.as_ref().and_then(Queue::next).cloned() else {
        return Ok(idle(queue.as_ref()));
    };
    let work = Work {
        target: &target,
        entry,
        argv,
        timeout,
        interrupt,
        lease: &lease,
    };
    if work.entry.state == EntryState::Checking {
        let tip = target.existing_tip()?;
        let seen = match work.entry.passed_candidate() {
            None => None,
            Some(candidate) => Some(
                match git::resolve_commit(&target.repository, candidate).map_err(unavailable)? {
                    None => CandidateSeen::Missing,
                    Some(_)
                        if git::is_ancestor(&target.repository, candidate, &tip)
                            .map_err(unavailable)? =>
                    {
                        CandidateSeen::InBranch
                    }
                    Some(_) => CandidateSeen::NotInBranch,
                },
            ),
        };
        match decide_resume(&work.entry, &tip, seen) {
            Resume::Merged => {
                let candidate = work.entry.candidate.clone();
                return work.finish_merged(candidate, false);
            }
            Resume::Publish => return work.publish(),
            Resume::Rebuild => {}
        }
    }
    work.fresh()
}

struct Work<'a> {
    target: &'a Target,
    entry: Entry,
    argv: &'a [String],
    timeout: Duration,
    interrupt: &'a AtomicBool,
    lease: &'a Lease,
}

impl Work<'_> {
    fn repository(&self) -> &Path {
        &self.target.repository
    }

    fn fresh(mut self) -> Result<Integrated, CommandError> {
        let repository = self.repository().to_owned();
        let head = self.target.existing_tip()?;
        let source_tip = git::resolve_commit(
            &repository,
            &format!("refs/heads/{}", self.entry.source_branch),
        )
        .map_err(unavailable)?;
        let tip_in_branch = source_tip.as_deref() == Some(self.entry.tip_sha.as_str())
            && git::is_ancestor(&repository, &self.entry.tip_sha, &head).map_err(unavailable)?;
        let decision = decide_fresh(
            &self.entry,
            &FreshObservation {
                source_tip: source_tip.clone(),
                tip_in_branch,
            },
        );
        self.entry.head_before = Some(head);
        self.entry.candidate = None;
        self.entry.check = None;
        match decision {
            Fresh::Return(reason) => {
                if reason == ReturnReason::TipChanged {
                    self.entry.source_tip = source_tip;
                }
                self.finish_returned(reason)
            }
            Fresh::AlreadyMerged => self.finish_merged(None, true),
            Fresh::Merge => self.build(),
        }
    }

    fn build(mut self) -> Result<Integrated, CommandError> {
        self.entry.state = EntryState::Checking;
        self.entry.check = None;
        self.entry.conflicts.clear();
        self.target.save(&self.entry)?;
        let head_before = self.entry.head_before.clone().unwrap_or_default();
        let worktree = self.prepare_worktree(&head_before)?;
        let message = format!(
            "Merge branch '{}' into {}",
            self.entry.source_branch, self.target.branch
        );
        let merged = git::outcome(
            &worktree,
            &[
                "merge",
                "--no-ff",
                "--no-overwrite-ignore",
                "-m",
                &message,
                &self.entry.tip_sha,
            ],
        )
        .map_err(unavailable)?;
        if merged.code != 0 {
            let unmerged = git::unmerged_paths(&worktree).map_err(unavailable)?;
            if git::merge_head(&worktree).map_err(unavailable)?.is_some() && !unmerged.is_empty() {
                self.entry.conflicts = unmerged
                    .iter()
                    .map(|path| String::from_utf8_lossy(path).into_owned())
                    .collect();
                let aborted =
                    git::outcome(&worktree, &["merge", "--abort"]).map_err(unavailable)?;
                if aborted.code != 0 {
                    self.target.save(&self.entry)?;
                    return Err(conflict(format!(
                        "統合用worktreeのマージを中止できません: {}",
                        aborted.message()
                    )));
                }
                return self.finish_returned(ReturnReason::Conflict);
            }
            self.back_to_waiting()?;
            return Err(conflict(format!(
                "候補のマージコミットを作れません ({}): {}",
                worktree.display(),
                merged.message()
            )));
        }
        let candidate = git::head(&worktree).map_err(unavailable)?;
        let parents = git::parents(&worktree, &candidate).map_err(unavailable)?;
        if parents != [head_before.as_str(), self.entry.tip_sha.as_str()] {
            self.target.save(&self.entry)?;
            return Err(conflict(format!(
                "候補 {candidate} の親が開始時のブランチ先頭と対象ではありません"
            )));
        }
        self.entry.candidate = Some(candidate);
        self.entry.attempt = self
            .entry
            .attempt
            .checked_add(1)
            .ok_or_else(|| storage("検査の試行番号が上限に達しました"))?;
        self.target.save(&self.entry)?;
        self.check(&worktree)
    }

    fn prepare_worktree(&self, head_before: &str) -> Result<PathBuf, CommandError> {
        let worktree = self.target.worktree();
        match std::fs::symlink_metadata(&worktree) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let path = worktree
                    .to_str()
                    .ok_or_else(|| unavailable("統合用worktreeのパスがUTF-8ではありません"))?;
                let added = git::outcome(
                    self.repository(),
                    &["worktree", "add", "--detach", "--force", path, head_before],
                )
                .map_err(unavailable)?;
                if added.code != 0 {
                    return Err(unavailable(format!(
                        "統合用worktreeを作れません: {}",
                        added.message()
                    )));
                }
            }
            Err(error) => return Err(unavailable(error.to_string())),
            Ok(_) => self.verify_owned(&worktree)?,
        }
        for args in [
            ["reset", "--hard", "--quiet"].as_slice(),
            &["checkout", "--force", "--detach", "--quiet", head_before],
            &["clean", "-fd", "--quiet"],
        ] {
            git::command(&worktree, args).map_err(unavailable)?;
        }
        let ready = git::head(&worktree).map_err(unavailable)? == head_before
            && git::symbolic_head(&worktree)
                .map_err(unavailable)?
                .is_none()
            && git::merge_head(&worktree).map_err(unavailable)?.is_none()
            && !git::has_tracked_changes(&worktree).map_err(unavailable)?;
        if !ready {
            return Err(unavailable(format!(
                "統合用worktree {} を開始状態に戻せません",
                worktree.display()
            )));
        }
        Ok(worktree)
    }

    fn verify_owned(&self, worktree: &Path) -> Result<(), CommandError> {
        let refused = || {
            conflict(format!(
                "{} はこのリポジトリの統合用worktreeではありません。削除せずに停止しました",
                worktree.display()
            ))
        };
        let owned = canonical(worktree);
        let listed = git::worktrees(self.repository())
            .map_err(unavailable)?
            .iter()
            .any(|listed| canonical(&listed.path) == owned);
        if !listed || !std::fs::symlink_metadata(worktree).is_ok_and(|meta| meta.is_dir()) {
            return Err(refused());
        }
        match git::repository(worktree) {
            Ok(top) if top == owned => Ok(()),
            _ => Err(refused()),
        }
    }

    fn check(mut self, worktree: &Path) -> Result<Integrated, CommandError> {
        let log = self.target.dir.join(format!(
            "{}-{}.check.{}.log",
            self.entry.seq, self.entry.run_id, self.entry.attempt
        ));
        let file = fs::create_new(&log).map_err(storage)?;
        let (program, arguments) = self
            .argv
            .split_first()
            .ok_or_else(|| invalid("検査コマンドが必要です"))?;
        let mut command = Command::new(program);
        command.args(arguments).current_dir(worktree);
        git::remove_git_environment(&mut command);
        let pgid_file = self.target.pgid_file();
        let started = Instant::now();
        let ran = process::run_logged(
            command,
            file,
            self.timeout,
            self.lease.as_raw_fd(),
            self.interrupt,
            |pid| fs::atomic_write(&pgid_file, pid.to_string().as_bytes()),
        );
        let duration_ms = started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
        match std::fs::remove_file(&pgid_file) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(storage(error.to_string()));
            }
            _ => {}
        }
        let ended = match ran {
            Ok(ended) => ended,
            Err(RunError::NotStarted(message)) => {
                self.back_to_waiting()?;
                return Err(invalid(message));
            }
            Err(RunError::Failed(message)) => {
                self.target.save(&self.entry)?;
                return Err(unavailable(message));
            }
        };
        let tree_intact = ended == Ended::Exited(0) && self.tree_intact(worktree)?;
        let verdict = check_verdict(ended, tree_intact);
        self.entry.check = Some(CheckRecord {
            candidate: self.entry.candidate.clone().unwrap_or_default(),
            argv: self.argv.to_vec(),
            exit_code: match ended {
                Ended::Exited(code) => Some(code),
                Ended::Signaled | Ended::TimedOut | Ended::Interrupted => None,
            },
            log,
            duration_ms,
            passed: verdict == Verdict::Passed,
        });
        match verdict {
            Verdict::Passed => {
                self.target.save(&self.entry)?;
                self.publish()
            }
            Verdict::Returned(reason) => self.finish_returned(reason),
            Verdict::Interrupted => {
                self.target.save(&self.entry)?;
                Err(unavailable(
                    "検査を中断しました。項目は検査中のままです。integrate を再実行してください",
                ))
            }
        }
    }

    fn tree_intact(&self, worktree: &Path) -> Result<bool, CommandError> {
        Ok(self.entry.candidate.as_deref()
            == Some(git::head(worktree).map_err(unavailable)?.as_str())
            && git::symbolic_head(worktree).map_err(unavailable)?.is_none()
            && !git::has_tracked_changes(worktree).map_err(unavailable)?)
    }

    fn publish(self) -> Result<Integrated, CommandError> {
        let repository = self.repository().to_owned();
        let parents = match self.entry.passed_candidate() {
            Some(candidate) => {
                match git::resolve_commit(&repository, candidate).map_err(unavailable)? {
                    Some(_) => Some(git::parents(&repository, candidate).map_err(unavailable)?),
                    None => None,
                }
            }
            None => None,
        };
        match publish_gate(
            &self.entry,
            self.interrupt.load(Ordering::Acquire),
            parents.as_deref(),
        ) {
            Gate::Stop => {
                return Err(unavailable(
                    "中断要求により公開前に停止しました。合格した候補は保存済みです。integrate を再実行すると公開します",
                ));
            }
            Gate::Rebuild => return self.fresh(),
            Gate::Publish => {}
        }
        let (Some(candidate), Some(head_before)) = (
            self.entry.passed_candidate().map(str::to_owned),
            self.entry.head_before.clone(),
        ) else {
            return Err(unavailable("合格した候補がないため公開できません"));
        };
        let branch_ref = self.target.branch_ref();
        let worktrees: Vec<_> = git::worktrees(&repository)
            .map_err(unavailable)?
            .into_iter()
            .map(|mut worktree| {
                worktree.path = canonical(&worktree.path);
                worktree
            })
            .collect();
        let holder = publish_holder(&worktrees, &branch_ref, &canonical(&self.target.worktree()))
            .map_err(conflict)?;
        match holder {
            Some(holder) => {
                if self.target.existing_tip()? != head_before {
                    return self.moved();
                }
                let merge_options = format!("branch.{}.mergeOptions=", self.target.branch);
                let merged = git::outcome(
                    &holder,
                    &[
                        "-c",
                        "merge.autoStash=false",
                        "-c",
                        &merge_options,
                        "merge",
                        "--ff-only",
                        "--no-autostash",
                        "--no-squash",
                        "--no-overwrite-ignore",
                        "--quiet",
                        &candidate,
                    ],
                )
                .map_err(unavailable)?;
                if merged.code != 0 {
                    return Err(conflict(format!(
                        "{} を {candidate} へ早送りできません: {}。原因を解消して再実行すると公開だけを行います",
                        holder.display(),
                        merged.message()
                    )));
                }
            }
            None => {
                let reason = format!("workflow-control integrate {}", self.entry.run_id);
                let updated = git::outcome(
                    &repository,
                    &[
                        "update-ref",
                        "-m",
                        &reason,
                        &branch_ref,
                        &candidate,
                        &head_before,
                    ],
                )
                .map_err(unavailable)?;
                if updated.code != 0 {
                    if self.target.existing_tip()? != head_before {
                        return self.moved();
                    }
                    return Err(conflict(format!(
                        "{branch_ref} を更新できません: {}",
                        updated.message()
                    )));
                }
            }
        }
        if self.target.existing_tip()? != candidate {
            return Err(conflict(format!(
                "公開後の {branch_ref} が候補 {candidate} と一致しません"
            )));
        }
        self.finish_merged(Some(candidate), false)
    }

    fn moved(mut self) -> Result<Integrated, CommandError> {
        self.back_to_waiting()?;
        Err(conflict(format!(
            "検査中に {} が移動したため公開しませんでした。再実行すると新しい先頭で作り直します",
            self.target.branch
        )))
    }

    fn back_to_waiting(&mut self) -> Result<(), CommandError> {
        self.entry.state = EntryState::Waiting;
        self.entry.head_before = None;
        self.entry.candidate = None;
        self.entry.check = None;
        self.target.save(&self.entry).map(|_| ())
    }

    fn finish_returned(mut self, reason: ReturnReason) -> Result<Integrated, CommandError> {
        self.entry.state = EntryState::Returned;
        self.entry.reason = Some(reason);
        self.finish(Outcome::Returned)
    }

    fn finish_merged(
        mut self,
        merge_commit: Option<String>,
        already_merged: bool,
    ) -> Result<Integrated, CommandError> {
        self.entry.state = EntryState::Merged;
        self.entry.merge_commit = merge_commit;
        self.entry.already_merged = already_merged;
        self.finish(Outcome::Merged)
    }

    fn finish(mut self, outcome: Outcome) -> Result<Integrated, CommandError> {
        self.entry.finished_at = Some(now());
        let queue = self.target.save(&self.entry)?;
        Ok(Integrated {
            outcome,
            entry: Some(self.entry),
            waiting: queue.waiting(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Engine;
    use crate::model::{Artifact, WorkflowDefinition};

    const BASE: &str = "1111111111111111111111111111111111111111";
    const TIP: &str = "2222222222222222222222222222222222222222";
    const HEAD: &str = "3333333333333333333333333333333333333333";
    const MERGED: &str = "4444444444444444444444444444444444444444";

    fn clean_target() -> TargetSnapshot {
        TargetSnapshot {
            base_sha: BASE.into(),
            head_sha: TIP.into(),
            dirty_digest: fs::hash(&[]),
        }
    }

    fn queue() -> Queue {
        Queue::new(PathBuf::from("/repo"), "factory/unit".into())
    }

    fn entry() -> Entry {
        queue().append("run-1", &clean_target(), 7).unwrap()
    }

    #[test]
    fn appended_entries_wait_in_order_with_increasing_sequence_numbers() {
        let mut queue = queue();
        let first = queue.append("run-1", &clean_target(), 1).unwrap();
        let second = queue.append("run-2", &clean_target(), 2).unwrap();
        assert_eq!((first.seq, second.seq), (1, 2));
        assert_eq!(first.source_branch, "noa-workflow/run-1");
        assert_eq!(first.tip_sha, TIP);
        assert_eq!(first.base_sha, BASE);
        assert_eq!(first.state, EntryState::Waiting);
        assert_eq!(queue.next().unwrap().run_id, "run-1");
        assert_eq!((queue.position(1), queue.position(2)), (1, 2));
        assert_eq!(queue.waiting(), 2);
        assert_eq!(queue.find_run("run-2").unwrap().seq, 2);
        assert!(queue.find_run("run-3").is_none());
        queue.validate(Path::new("/repo"), "factory/unit").unwrap();

        queue.entries[0].state = EntryState::Returned;
        assert_eq!(queue.next().unwrap().run_id, "run-2");
        assert_eq!((queue.position(1), queue.position(2)), (0, 1));
        let third = queue.append("run-3", &clean_target(), 3).unwrap();
        assert_eq!(third.seq, 3);
        queue.entries[2].state = EntryState::Checking;
        queue.entries[2].head_before = Some(HEAD.into());
        assert_eq!(queue.next().unwrap().run_id, "run-3");
        assert_eq!(queue.waiting(), 1);
        queue.validate(Path::new("/repo"), "factory/unit").unwrap();
    }

    #[test]
    fn a_queue_that_holds_a_run_twice_is_refused() {
        let mut queue = queue();
        for (index, run) in ["run-1", "run-2", "run-1"].into_iter().enumerate() {
            queue.append(run, &clean_target(), index as u64).unwrap();
        }
        let error = queue
            .validate(Path::new("/repo"), "factory/unit")
            .unwrap_err();
        assert!(error.contains("項目 3 "), "{error}");
        queue.entries.pop();
        queue.validate(Path::new("/repo"), "factory/unit").unwrap();
    }

    #[test]
    fn a_queue_for_another_place_or_with_broken_entries_is_refused() {
        let mut valid = queue();
        valid.append("run-1", &clean_target(), 1).unwrap();
        valid.append("run-2", &clean_target(), 2).unwrap();
        assert!(valid.validate(Path::new("/other"), "factory/unit").is_err());
        assert!(valid.validate(Path::new("/repo"), "factory/other").is_err());
        let broken: [fn(&mut Queue); 11] = [
            |q| q.schema_version = 2,
            |q| q.entries[1].seq = 1,
            |q| q.entries[1].run_id = "run-1".into(),
            |q| q.entries[1].source_branch = "noa-workflow/other".into(),
            |q| q.entries[1].tip_sha = "main".into(),
            |q| q.entries[1].candidate = Some("HEAD".into()),
            |q| {
                q.entries[1].candidate = Some(MERGED.into());
                q.entries[1].check = Some(CheckRecord {
                    candidate: MERGED.into(),
                    argv: vec!["false".into()],
                    exit_code: Some(1),
                    log: PathBuf::from("/state/2-run-2.check.1.log"),
                    duration_ms: 1,
                    passed: true,
                });
            },
            |q| {
                q.entries[1].candidate = Some(MERGED.into());
                q.entries[1].check = Some(CheckRecord {
                    candidate: TIP.into(),
                    argv: vec!["true".into()],
                    exit_code: Some(0),
                    log: PathBuf::from("/state/2-run-2.check.1.log"),
                    duration_ms: 1,
                    passed: true,
                });
            },
            |q| {
                q.entries[1].check = Some(CheckRecord {
                    candidate: "HEAD".into(),
                    argv: vec!["false".into()],
                    exit_code: Some(1),
                    log: PathBuf::from("/state/2-run-2.check.1.log"),
                    duration_ms: 1,
                    passed: false,
                });
            },
            |q| q.entries[0].state = EntryState::Checking,
            |q| {
                for entry in &mut q.entries {
                    entry.state = EntryState::Checking;
                    entry.head_before = Some(HEAD.into());
                }
            },
        ];
        for (index, damage) in broken.into_iter().enumerate() {
            let mut queue = valid.clone();
            damage(&mut queue);
            assert!(
                queue.validate(Path::new("/repo"), "factory/unit").is_err(),
                "{index}"
            );
        }
        let mut json = serde_json::to_value(&valid).unwrap();
        json["entries"][0]["note"] = serde_json::json!("unknown");
        assert!(serde_json::from_value::<Queue>(json).is_err());
    }

    #[test]
    fn sequence_numbers_never_wrap_and_writes_respect_the_size_bound() {
        let mut queue = queue();
        queue.append("run-1", &clean_target(), 1).unwrap();
        queue.entries[0].seq = u64::MAX;
        assert!(queue.append("run-2", &clean_target(), 2).is_err());
        assert_eq!(queue.entries.len(), 1);
        let size = queue.encode(MAX_QUEUE_BYTES).unwrap().len();
        assert!(queue.encode(size).is_ok());
        assert!(queue.encode(size - 1).is_err());
    }

    #[test]
    fn queue_directories_are_one_hashed_component_per_branch() {
        let root = Path::new("/state");
        let first = queue_dir(root, "factory/a");
        let second = queue_dir(root, "factory-a");
        assert_ne!(first, second);
        assert_eq!(first.parent().unwrap(), root.join("integration"));
        let name = first.file_name().unwrap().to_str().unwrap();
        assert_eq!(name.len(), 64);
        assert!(name.bytes().all(|b| b.is_ascii_hexdigit()));
    }

    #[test]
    fn default_branches_are_refused() {
        assert!(refuse_default_branch("main", None).is_err());
        assert!(refuse_default_branch("master", None).is_err());
        assert!(refuse_default_branch("trunk", Some("trunk")).is_err());
        assert!(refuse_default_branch("factory/unit", Some("trunk")).is_ok());
    }

    fn fresh(entry: &Entry, source_tip: Option<&str>, tip_in_branch: bool) -> Fresh {
        decide_fresh(
            entry,
            &FreshObservation {
                source_tip: source_tip.map(str::to_owned),
                tip_in_branch,
            },
        )
    }

    #[test]
    fn a_fresh_entry_is_returned_merged_or_sent_to_merge_in_order() {
        let entry = entry();
        assert_eq!(
            fresh(&entry, Some(HEAD), false),
            Fresh::Return(ReturnReason::TipChanged)
        );
        assert_eq!(
            fresh(&entry, None, false),
            Fresh::Return(ReturnReason::TipChanged)
        );
        let mut empty = entry.clone();
        empty.base_sha = TIP.into();
        assert_eq!(
            fresh(&empty, Some(TIP), true),
            Fresh::Return(ReturnReason::Empty)
        );
        let mut dirty = entry.clone();
        dirty.dirty_digest = fs::hash(b"local edit");
        assert_eq!(
            fresh(&dirty, Some(TIP), true),
            Fresh::Return(ReturnReason::Uncommitted)
        );
        assert_eq!(fresh(&entry, Some(TIP), true), Fresh::AlreadyMerged);
        assert_eq!(fresh(&entry, Some(TIP), false), Fresh::Merge);
    }

    fn checking(candidate: Option<&str>, passed: Option<bool>) -> Entry {
        let mut entry = entry();
        entry.state = EntryState::Checking;
        entry.head_before = Some(HEAD.into());
        entry.candidate = candidate.map(str::to_owned);
        entry.check = passed.map(|passed| CheckRecord {
            candidate: MERGED.into(),
            argv: vec!["true".into()],
            exit_code: Some(0),
            log: PathBuf::from("/state/1-run-1.check.1.log"),
            duration_ms: 1,
            passed,
        });
        entry
    }

    #[test]
    fn an_interrupted_entry_resumes_only_from_a_persisted_passed_candidate() {
        use CandidateSeen::{InBranch, Missing, NotInBranch};
        let passed = checking(Some(MERGED), Some(true));
        assert_eq!(
            decide_resume(&passed, MERGED, Some(InBranch)),
            Resume::Merged
        );
        assert_eq!(decide_resume(&passed, TIP, Some(InBranch)), Resume::Merged);
        assert_eq!(
            decide_resume(&passed, HEAD, Some(NotInBranch)),
            Resume::Publish
        );
        assert_eq!(
            decide_resume(&passed, TIP, Some(NotInBranch)),
            Resume::Rebuild
        );
        assert_eq!(decide_resume(&passed, HEAD, Some(Missing)), Resume::Rebuild);
        let mut other = checking(Some(TIP), Some(true));
        other.check.as_mut().unwrap().candidate = MERGED.into();
        for unproven in [
            checking(Some(MERGED), Some(false)),
            checking(Some(MERGED), None),
            checking(None, Some(true)),
            checking(None, None),
            other,
        ] {
            assert_eq!(
                decide_resume(&unproven, MERGED, Some(InBranch)),
                Resume::Rebuild
            );
            assert_eq!(
                decide_resume(&unproven, HEAD, Some(NotInBranch)),
                Resume::Rebuild
            );
            assert_eq!(decide_resume(&unproven, HEAD, None), Resume::Rebuild);
        }
    }

    #[test]
    fn a_stop_request_or_an_unprovable_candidate_blocks_the_publish() {
        let passed = checking(Some(MERGED), Some(true));
        let parents = [HEAD.to_owned(), TIP.to_owned()];
        assert_eq!(publish_gate(&passed, false, Some(&parents)), Gate::Publish);
        assert_eq!(publish_gate(&passed, true, Some(&parents)), Gate::Stop);
        assert_eq!(publish_gate(&passed, false, None), Gate::Rebuild);
        let swapped = [TIP.to_owned(), HEAD.to_owned()];
        assert_eq!(publish_gate(&passed, false, Some(&swapped)), Gate::Rebuild);
        let failed = checking(Some(MERGED), Some(false));
        assert_eq!(publish_gate(&failed, false, Some(&parents)), Gate::Rebuild);
    }

    #[test]
    fn only_a_zero_exit_on_an_unchanged_tree_passes_the_check() {
        assert_eq!(check_verdict(Ended::Exited(0), true), Verdict::Passed);
        assert_eq!(
            check_verdict(Ended::Exited(0), false),
            Verdict::Returned(ReturnReason::CheckChangedTree)
        );
        for ended in [Ended::Exited(1), Ended::Signaled] {
            assert_eq!(
                check_verdict(ended, true),
                Verdict::Returned(ReturnReason::CheckFailed)
            );
        }
        assert_eq!(
            check_verdict(Ended::TimedOut, true),
            Verdict::Returned(ReturnReason::CheckTimeout)
        );
        assert_eq!(
            check_verdict(Ended::Interrupted, true),
            Verdict::Interrupted
        );
    }

    #[test]
    fn a_branch_is_published_where_it_is_checked_out_or_by_ref_update() {
        let worktree = |path: &str, branch: Option<&str>| git::Worktree {
            path: PathBuf::from(path),
            head: Some(HEAD.into()),
            branch: branch.map(str::to_owned),
        };
        let owned = Path::new("/state/worktree");
        let branch = "refs/heads/factory/unit";
        let listed = [
            worktree("/repo", Some("refs/heads/main")),
            worktree("/state/worktree", None),
        ];
        assert_eq!(publish_holder(&listed, branch, owned).unwrap(), None);
        let listed = [
            worktree("/repo", Some("refs/heads/main")),
            worktree("/elsewhere", Some(branch)),
        ];
        assert_eq!(
            publish_holder(&listed, branch, owned).unwrap(),
            Some(PathBuf::from("/elsewhere"))
        );
        let listed = [worktree("/state/worktree", Some(branch))];
        assert_eq!(publish_holder(&listed, branch, owned).unwrap(), None);
        let listed = [worktree("/a", Some(branch)), worktree("/b", Some(branch))];
        assert!(publish_holder(&listed, branch, owned).is_err());
    }

    fn run(definition: WorkflowDefinition) -> Run {
        let mut run = Engine::new(
            "run-1".into(),
            definition,
            PathBuf::from("/repo"),
            "Integrate the change".into(),
            clean_target(),
            1,
        )
        .unwrap()
        .into_run();
        run.state = NodeState::Succeeded;
        let digest = run.target.digest();
        for node in run.definition.nodes.clone() {
            let saved = run.nodes.get_mut(&node.id).unwrap();
            saved.state = NodeState::Succeeded;
            saved.outputs = vec![Artifact::new(
                node.kind.output_kind(),
                digest.clone(),
                "done",
            )];
        }
        run
    }

    #[test]
    fn only_a_succeeded_run_approved_for_its_current_target_is_admissible() {
        let approved = run(WorkflowDefinition::standard());
        check_admissible(&approved).unwrap();

        let mut pending = approved.clone();
        pending.state = NodeState::Running;
        assert!(check_admissible(&pending).is_err());

        let mut waiting = approved.clone();
        waiting.nodes.get_mut("approval").unwrap().state = NodeState::Waiting;
        assert!(check_admissible(&waiting).is_err());

        let mut stale = approved.clone();
        stale.nodes.get_mut("approval").unwrap().outputs[0].target_digest = "old".into();
        assert!(check_admissible(&stale).is_err());

        let mut without_artifact = approved.clone();
        without_artifact
            .nodes
            .get_mut("approval")
            .unwrap()
            .outputs
            .clear();
        assert!(check_admissible(&without_artifact).is_err());

        let mut definition = WorkflowDefinition::standard();
        definition
            .nodes
            .retain(|node| !matches!(node.kind, NodeKind::Approval | NodeKind::PullRequest));
        definition
            .edges
            .retain(|edge| definition.nodes.iter().any(|node| node.id == edge.to));
        assert!(check_admissible(&run(definition)).is_err());

        let mut symbolic = approved;
        symbolic.target.head_sha = "HEAD".into();
        assert!(check_admissible(&symbolic).is_err());
    }
}
