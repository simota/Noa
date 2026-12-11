use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::adapters::fs::{self, Lease};
use crate::adapters::git;
use crate::adapters::process::{self, Ended};
use crate::command::{CommandError, CommandErrorCode};
use crate::model::{ArtifactKind, Millis, NodeKind, NodeState, Run, TargetSnapshot};

pub const SCHEMA_VERSION: u32 = 1;
pub const DEFAULT_CHECK_TIMEOUT_SECS: u64 = 3600;
const MAX_QUEUE_BYTES: u64 = 16 * 1024 * 1024;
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
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckRecord {
    pub argv: Vec<String>,
    pub exit_code: Option<i32>,
    pub log: PathBuf,
    pub duration_ms: u64,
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
        for (index, entry) in self.entries.iter().enumerate() {
            if entry.seq <= previous {
                return Err("統合キューの順序番号が増加していません".into());
            }
            previous = entry.seq;
            if !crate::model::valid_id(&entry.run_id)
                || entry.source_branch != source_branch(&entry.run_id)
                || !object_id(&entry.tip_sha)
                || !object_id(&entry.base_sha)
                || entry.dirty_digest.is_empty()
                || self.entries[..index]
                    .iter()
                    .any(|other| other.run_id == entry.run_id)
            {
                return Err(format!("統合キューの項目 {} が不正です", entry.seq));
            }
            if entry.state == EntryState::Checking {
                checking += 1;
                if entry.head_before.is_none() {
                    return Err(format!(
                        "検査中の項目 {} に開始前のHEADがありません",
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

    pub fn find_run(&self, run_id: &str) -> Option<&Entry> {
        self.entries.iter().find(|entry| entry.run_id == run_id)
    }

    pub fn append(&mut self, run_id: &str, target: &TargetSnapshot, now: Millis) -> Entry {
        let entry = Entry {
            seq: self.entries.last().map_or(1, |last| last.seq + 1),
            run_id: run_id.to_owned(),
            source_branch: source_branch(run_id),
            tip_sha: target.head_sha.clone(),
            base_sha: target.base_sha.clone(),
            dirty_digest: target.dirty_digest.clone(),
            enqueued_at: now,
            state: EntryState::Waiting,
            head_before: None,
            merge_commit: None,
            already_merged: false,
            reason: None,
            source_tip: None,
            conflicts: Vec::new(),
            check: None,
            finished_at: None,
        };
        self.entries.push(entry.clone());
        entry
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
    pub tip_in_head: bool,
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
    } else if observed.tip_in_head {
        Fresh::AlreadyMerged
    } else {
        Fresh::Merge
    }
}

pub struct ResumeObservation {
    pub merge_head: Option<String>,
    pub unmerged: bool,
    pub head: String,
    pub head_parents: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Resume {
    Recheck,
    Landed,
    Fresh,
    Refuse(String),
}

pub fn decide_resume(entry: &Entry, observed: &ResumeObservation) -> Resume {
    let Some(before) = entry.head_before.as_deref() else {
        return Resume::Refuse("検査中の項目に開始前のHEADがありません".into());
    };
    match observed.merge_head.as_deref() {
        Some(merge_head)
            if merge_head == entry.tip_sha && !observed.unmerged && observed.head == before =>
        {
            Resume::Recheck
        }
        Some(merge_head) => Resume::Refuse(format!(
            "中断した統合と異なるマージが進行中です (MERGE_HEAD {merge_head})。作業ツリーを確認してください"
        )),
        None if observed.head == before => Resume::Fresh,
        None if observed.head_parents == [before, entry.tip_sha.as_str()] => Resume::Landed,
        None => Resume::Refuse(
            "中断した統合の開始後にHEADが別のコミットへ移動しています。作業ツリーを確認してください"
                .into(),
        ),
    }
}

pub fn check_verdict(ended: Ended) -> Option<ReturnReason> {
    match ended {
        Ended::Exited(0) => None,
        Ended::Exited(_) | Ended::Signaled => Some(ReturnReason::CheckFailed),
        Ended::TimedOut => Some(ReturnReason::CheckTimeout),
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
        if must_exist
            && git::resolve_commit(&repository, &format!("refs/heads/{branch}"))
                .map_err(unavailable)?
                .is_none()
        {
            return Err(invalid(format!("ブランチ {branch} がありません")));
        }
        let state_root = crate::bundle::state_root(&repository).map_err(unavailable)?;
        Ok(Self {
            dir: queue_dir(&state_root, branch),
            repository,
            branch: branch.to_owned(),
        })
    }

    fn queue_file(&self) -> PathBuf {
        self.dir.join("queue.json")
    }

    fn read(&self) -> Result<Option<Queue>, CommandError> {
        let Some(bytes) = fs::read(&self.queue_file(), MAX_QUEUE_BYTES).map_err(unavailable)?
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

    fn write(&self, queue: &Queue) -> Result<(), CommandError> {
        fs::write_json(&self.queue_file(), queue).map_err(storage)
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
        self.write(&queue)?;
        Ok(queue)
    }

    fn on_branch(&self) -> Result<bool, CommandError> {
        Ok(git::symbolic_head(&self.repository).map_err(unavailable)?
            == Some(format!("refs/heads/{}", self.branch)))
    }
}

fn read_saved_run(target: &Target, run_id: &str) -> Result<Run, CommandError> {
    let state_root = crate::bundle::state_root(&target.repository).map_err(unavailable)?;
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
    crate::runner::read_run(&target.repository, run_id).map_err(unavailable)
}

pub fn enqueue(path: &Path, branch: &str, run_id: &str) -> Result<Enqueued, CommandError> {
    if !crate::model::valid_id(run_id) {
        return Err(invalid("実行IDが不正です"));
    }
    let target = Target::open(path, branch, true)?;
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
    let run = read_saved_run(&target, run_id)?;
    check_admissible(&run).map_err(invalid)?;
    let entry = queue.append(run_id, &run.target, now());
    target.write(&queue)?;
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
    let _lease = Lease::try_acquire(&target.dir.join("integrate.lock"))
        .map_err(unavailable)?
        .ok_or_else(|| conflict("この統合ブランチは別の integrate が処理中です"))?;
    let queue = target.read()?;
    let Some(entry) = queue.as_ref().and_then(Queue::next).cloned() else {
        return Ok(idle(queue.as_ref()));
    };
    if !target.on_branch()? {
        return Err(conflict(format!(
            "リポジトリで {branch} がチェックアウトされていません"
        )));
    }
    let work = Work {
        target: &target,
        entry,
        argv,
        timeout,
    };
    if work.entry.state == EntryState::Checking {
        match decide_resume(&work.entry, &work.observe_resume()?) {
            Resume::Recheck => return work.check(),
            Resume::Landed => {
                let head = git::head(&target.repository).map_err(unavailable)?;
                return work.finish_merged(Some(head), false);
            }
            Resume::Fresh => {}
            Resume::Refuse(message) => return Err(conflict(message)),
        }
    }
    work.fresh()
}

struct Work<'a> {
    target: &'a Target,
    entry: Entry,
    argv: &'a [String],
    timeout: Duration,
}

impl Work<'_> {
    fn repository(&self) -> &Path {
        &self.target.repository
    }

    fn observe_resume(&self) -> Result<ResumeObservation, CommandError> {
        let repository = self.repository();
        let head = git::head(repository).map_err(unavailable)?;
        Ok(ResumeObservation {
            merge_head: git::merge_head(repository).map_err(unavailable)?,
            unmerged: !git::unmerged_paths(repository)
                .map_err(unavailable)?
                .is_empty(),
            head_parents: git::parents(repository, &head).map_err(unavailable)?,
            head,
        })
    }

    fn fresh(mut self) -> Result<Integrated, CommandError> {
        let repository = self.repository().to_owned();
        if git::merge_head(&repository).map_err(unavailable)?.is_some() {
            return Err(conflict(
                "マージが進行中です (MERGE_HEAD)。完了か中止をしてから再実行してください",
            ));
        }
        if git::has_tracked_changes(&repository).map_err(unavailable)? {
            return Err(conflict(
                "追跡ファイルに未コミットの変更があります。コミットか破棄をしてから再実行してください",
            ));
        }
        let head = git::head(&repository).map_err(unavailable)?;
        let source_tip = git::resolve_commit(
            &repository,
            &format!("refs/heads/{}", self.entry.source_branch),
        )
        .map_err(unavailable)?;
        let tip_in_head = source_tip.as_deref() == Some(self.entry.tip_sha.as_str())
            && git::is_ancestor(&repository, &self.entry.tip_sha, &head).map_err(unavailable)?;
        let decision = decide_fresh(
            &self.entry,
            &FreshObservation {
                source_tip: source_tip.clone(),
                tip_in_head,
            },
        );
        self.entry.head_before = Some(head);
        match decision {
            Fresh::Return(reason) => {
                if reason == ReturnReason::TipChanged {
                    self.entry.source_tip = source_tip;
                }
                self.finish_returned(reason)
            }
            Fresh::AlreadyMerged => self.finish_merged(None, true),
            Fresh::Merge => self.merge(),
        }
    }

    fn merge(mut self) -> Result<Integrated, CommandError> {
        self.entry.state = EntryState::Checking;
        self.entry.check = None;
        self.entry.conflicts.clear();
        self.target.save(&self.entry)?;
        let repository = self.repository().to_owned();
        let message = format!(
            "Merge branch '{}' into {}",
            self.entry.source_branch, self.target.branch
        );
        let merged = git::outcome(
            &repository,
            &[
                "merge",
                "--no-ff",
                "--no-commit",
                "-m",
                &message,
                &self.entry.tip_sha,
            ],
        )
        .map_err(unavailable)?;
        match git::merge_head(&repository).map_err(unavailable)? {
            None => {
                self.back_to_waiting()?;
                Err(conflict(format!("マージできません: {}", merged.message())))
            }
            Some(merge_head) if merge_head != self.entry.tip_sha => Err(conflict(format!(
                "マージ後のMERGE_HEAD {merge_head} が対象と一致しません。作業ツリーを確認してください"
            ))),
            Some(_) => {
                let unmerged = git::unmerged_paths(&repository).map_err(unavailable)?;
                if !unmerged.is_empty() {
                    self.entry.conflicts = unmerged;
                    return self.abort_and_return(ReturnReason::Conflict);
                }
                if merged.code != 0 {
                    self.abort()?;
                    self.back_to_waiting()?;
                    return Err(conflict(format!("マージできません: {}", merged.message())));
                }
                self.check()
            }
        }
    }

    fn check(mut self) -> Result<Integrated, CommandError> {
        let log = self.target.dir.join(format!(
            "{}-{}.check.log",
            self.entry.seq, self.entry.run_id
        ));
        let file = open_log(&log).map_err(storage)?;
        let started = Instant::now();
        let ended = match process::run_logged(self.argv, self.repository(), file, self.timeout) {
            Ok(ended) => ended,
            Err(message) => {
                self.abort()?;
                self.back_to_waiting()?;
                return Err(invalid(message));
            }
        };
        self.entry.check = Some(CheckRecord {
            argv: self.argv.to_vec(),
            exit_code: match ended {
                Ended::Exited(code) => Some(code),
                Ended::Signaled | Ended::TimedOut => None,
            },
            log,
            duration_ms: started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
        });
        match check_verdict(ended) {
            None => self.commit(),
            Some(reason) => self.abort_and_return(reason),
        }
    }

    fn commit(self) -> Result<Integrated, CommandError> {
        let repository = self.repository().to_owned();
        let unchanged = self.target.on_branch()?
            && Some(git::head(&repository).map_err(unavailable)?) == self.entry.head_before
            && git::merge_head(&repository)
                .map_err(unavailable)?
                .as_deref()
                == Some(self.entry.tip_sha.as_str())
            && git::unmerged_paths(&repository)
                .map_err(unavailable)?
                .is_empty();
        if !unchanged {
            self.target.save(&self.entry)?;
            return Err(conflict(
                "検査中にブランチ・HEAD・MERGE_HEADが変わりました。作業ツリーを確認してください",
            ));
        }
        let committed = match git::outcome(&repository, &["commit", "--no-edit", "--quiet"]) {
            Ok(committed) => committed,
            Err(message) => {
                self.target.save(&self.entry)?;
                return Err(unavailable(message));
            }
        };
        if committed.code != 0 {
            self.target.save(&self.entry)?;
            return Err(conflict(format!(
                "マージをコミットできません: {}",
                committed.message()
            )));
        }
        let head = git::head(&repository).map_err(unavailable)?;
        self.finish_merged(Some(head), false)
    }

    fn abort(&self) -> Result<(), CommandError> {
        let repository = self.repository();
        let fail = |message: String| -> Result<(), CommandError> {
            self.target.save(&self.entry)?;
            Err(conflict(message))
        };
        match git::outcome(repository, &["merge", "--abort"]) {
            Ok(aborted) if aborted.code == 0 => {}
            Ok(aborted) => {
                return fail(format!("マージを中止できません: {}", aborted.message()));
            }
            Err(message) => return fail(message),
        }
        let restored = git::merge_head(repository).map_err(unavailable)?.is_none()
            && Some(git::head(repository).map_err(unavailable)?) == self.entry.head_before
            && !git::has_tracked_changes(repository).map_err(unavailable)?;
        if !restored {
            return fail(
                "マージ中止後の作業ツリーが開始前の状態に戻っていません。作業ツリーを確認してください"
                    .into(),
            );
        }
        Ok(())
    }

    fn abort_and_return(self, reason: ReturnReason) -> Result<Integrated, CommandError> {
        self.abort()?;
        self.finish_returned(reason)
    }

    fn back_to_waiting(&mut self) -> Result<(), CommandError> {
        self.entry.state = EntryState::Waiting;
        self.entry.head_before = None;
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

fn open_log(path: &Path) -> Result<std::fs::File, String> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))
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
        queue().append("run-1", &clean_target(), 7)
    }

    #[test]
    fn appended_entries_wait_in_order_with_increasing_sequence_numbers() {
        let mut queue = queue();
        let first = queue.append("run-1", &clean_target(), 1);
        let second = queue.append("run-2", &clean_target(), 2);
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
        let third = queue.append("run-3", &clean_target(), 3);
        assert_eq!(third.seq, 3);
        queue.entries[2].state = EntryState::Checking;
        queue.entries[2].head_before = Some(HEAD.into());
        assert_eq!(queue.next().unwrap().run_id, "run-3");
        assert_eq!(queue.waiting(), 1);
        queue.validate(Path::new("/repo"), "factory/unit").unwrap();
    }

    #[test]
    fn a_queue_for_another_place_or_with_broken_entries_is_refused() {
        let mut valid = queue();
        valid.append("run-1", &clean_target(), 1);
        valid.append("run-2", &clean_target(), 2);
        assert!(valid.validate(Path::new("/other"), "factory/unit").is_err());
        assert!(valid.validate(Path::new("/repo"), "factory/other").is_err());
        let broken: [fn(&mut Queue); 7] = [
            |q| q.schema_version = 2,
            |q| q.entries[1].seq = 1,
            |q| q.entries[1].run_id = "run-1".into(),
            |q| q.entries[1].source_branch = "noa-workflow/other".into(),
            |q| q.entries[1].tip_sha = "main".into(),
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

    fn fresh(entry: &Entry, source_tip: Option<&str>, tip_in_head: bool) -> Fresh {
        decide_fresh(
            entry,
            &FreshObservation {
                source_tip: source_tip.map(str::to_owned),
                tip_in_head,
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

    fn resume(merge_head: Option<&str>, unmerged: bool, head: &str, parents: &[&str]) -> Resume {
        let mut entry = entry();
        entry.state = EntryState::Checking;
        entry.head_before = Some(HEAD.into());
        decide_resume(
            &entry,
            &ResumeObservation {
                merge_head: merge_head.map(str::to_owned),
                unmerged,
                head: head.into(),
                head_parents: parents.iter().map(|p| (*p).to_owned()).collect(),
            },
        )
    }

    #[test]
    fn an_interrupted_entry_is_rechecked_marked_landed_restarted_or_refused() {
        assert_eq!(resume(Some(TIP), false, HEAD, &[BASE]), Resume::Recheck);
        assert_eq!(resume(None, false, MERGED, &[HEAD, TIP]), Resume::Landed);
        assert_eq!(resume(None, false, HEAD, &[BASE]), Resume::Fresh);
        for refused in [
            resume(Some(TIP), true, HEAD, &[BASE]),
            resume(Some(MERGED), false, HEAD, &[BASE]),
            resume(Some(TIP), false, MERGED, &[HEAD, TIP]),
            resume(None, false, MERGED, &[HEAD]),
            resume(None, false, MERGED, &[TIP, HEAD]),
            resume(None, false, MERGED, &[HEAD, BASE]),
        ] {
            assert!(matches!(refused, Resume::Refuse(_)), "{refused:?}");
        }
        let mut unrecorded = entry();
        unrecorded.state = EntryState::Checking;
        assert!(matches!(
            decide_resume(
                &unrecorded,
                &ResumeObservation {
                    merge_head: Some(TIP.into()),
                    unmerged: false,
                    head: HEAD.into(),
                    head_parents: vec![BASE.into()],
                }
            ),
            Resume::Refuse(_)
        ));
    }

    #[test]
    fn only_a_zero_exit_passes_the_check() {
        assert_eq!(check_verdict(Ended::Exited(0)), None);
        assert_eq!(
            check_verdict(Ended::Exited(1)),
            Some(ReturnReason::CheckFailed)
        );
        assert_eq!(
            check_verdict(Ended::Signaled),
            Some(ReturnReason::CheckFailed)
        );
        assert_eq!(
            check_verdict(Ended::TimedOut),
            Some(ReturnReason::CheckTimeout)
        );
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
