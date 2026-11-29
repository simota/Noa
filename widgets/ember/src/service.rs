use std::collections::HashMap;
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::time::{Duration, Instant};

use crate::agent::plan::Plan;
use crate::agent::{guard, worktree};
use crate::backend::{
    Backend, BackendError, ChangeTarget, Completion, CompletionRequest, TurnOutcome,
};
use crate::model::*;
use crate::reuse::{self, PreparedReuse, ReuseMode, RunOrigin};
use crate::{
    client, context, memory,
    store::{self, Lease, Store},
};

/// What a run's thread tells the service.
enum Event {
    /// A T2 run's worktree was made and verified, from `base`. The turn
    /// starts only once the service has recorded it (`ack`): from then on
    /// the worktree is known to be Ember's, whatever happens to the
    /// service (review 2 #3).
    Made {
        run_id: String,
        base: String,
        ack: mpsc::Sender<Result<(), String>>,
    },
    Finished(Finished),
}

struct Finished {
    run_id: String,
    result: Result<Completion, BackendError>,
    /// A T2 run's worktree after its turn, whatever the turn ended as,
    /// returned with the result (review 2 #14).
    change: Option<ChangeSummary>,
    /// The agent may still be running ([`TurnOutcome::may_still_run`]).
    may_still_run: bool,
}

/// How long a run's thread waits for the service to record its worktree.
const OWN_WAIT: Duration = Duration::from_secs(60);
/// How often held change runs are checked for a closed pane.
const GONE_EVERY: Duration = Duration::from_millis(500);
/// Why a held change run cannot be deleted, or its repository take a new
/// change.
const HELD: &str = "変更のエージェントのペインが残っていて、まだ動いている可能性があります。ペインを閉じるか、確認済みにしてから操作してください";

/// The conversation a change was delegated from (D5).
struct Delegated {
    from: String,
    scope: Scope,
    /// Its repository when it was accepted.
    repository: Option<RepositoryId>,
}

/// Inputs already chosen for another run, copied without rereading the
/// original files. The service is the authority for these frozen copies.
struct Inherited {
    snapshot: ContextSnapshot,
    origin: Option<RunOrigin>,
    repository: Option<RepositoryId>,
    delegated: Option<Delegated>,
}

/// What a T2 run's thread needs to make its worktree (D9).
struct ChangeJob {
    /// The scope's directory.
    root: PathBuf,
    /// The repository recorded when the run was accepted.
    repository: RepositoryId,
    /// The worktree path recorded when the run was accepted.
    path: PathBuf,
    /// Ember's canonical data directory.
    store: PathBuf,
}

pub struct Service {
    store: Store,
    state: State,
    backend: Arc<dyn Backend>,
    failed: Option<String>,
    active: HashMap<String, Arc<AtomicBool>>,
    finished_tx: mpsc::Sender<Event>,
    finished_rx: mpsc::Receiver<Event>,
    /// When held change runs were last checked for a closed pane.
    gone_checked: Instant,
}

impl Service {
    /// The caller owns service.lock before constructing this controller.
    pub fn open(root: PathBuf, backend: Arc<dyn Backend>) -> Result<Self, String> {
        let store = Store::open(root)?;
        let mut state = store.load()?;
        let mut interrupted = false;
        for run in &mut state.runs {
            if run.status == RunStatus::Queued {
                run.status = RunStatus::Canceled;
                run.error = Some(
                    "前回の未開始の依頼は送信していません。内容を確認して新しく依頼してください"
                        .into(),
                );
                run.updated_at = now();
                interrupted = true;
            } else if matches!(run.status, RunStatus::Running | RunStatus::CancelRequested) {
                // Never replayed (D11). Its pane, if still on the board, is
                // left for the user; the next service adopts the board. A
                // change's agent may still be at work: its repository stays
                // held until the user resolves it (review 2 #7).
                run.held = run.kind == RunKind::Change;
                run.status = RunStatus::Uncertain;
                run.error = Some("前の実行サービスが終了しました。エージェントのペインが残っていれば、エンバーのボードで結果を確認できます。自動再送していません".into());
                run.updated_at = now();
                interrupted = true;
            }
        }
        if interrupted {
            let old = state.revision;
            state.revision = old.checked_add(1).ok_or("保存版の上限です")?;
            store.commit(old, &state)?;
        }
        let (finished_tx, finished_rx) = mpsc::channel();
        Ok(Self {
            store,
            state,
            backend,
            failed: None,
            active: HashMap::new(),
            finished_tx,
            finished_rx,
            gone_checked: Instant::now(),
        })
    }

    /// Ember's data directory, canonical: T2 worktrees go under it.
    fn worktree_store(&self) -> Result<PathBuf, String> {
        self.store
            .root()
            .canonicalize()
            .map_err(|e| format!("エンバーの保存先を確認できません: {e}"))
    }

    pub fn view(&self) -> View {
        let mut focusable = self.backend.focusable();
        focusable.retain(|id| self.state.runs.iter().any(|r| r.id == *id));
        View {
            state: self.state.clone(),
            readiness: self.backend.readiness(),
            notice: self.failed.clone(),
            focusable_runs: focusable,
        }
    }

    fn save(&mut self, mut candidate: State) -> Result<(), String> {
        if let Some(error) = &self.failed {
            return Err(error.clone());
        }
        candidate.revision = self
            .state
            .revision
            .checked_add(1)
            .ok_or("保存版の上限です")?;
        match self.store.commit(self.state.revision, &candidate) {
            Ok(()) => {
                self.state = candidate;
                Ok(())
            }
            Err(error) => {
                let message = format!("保存できないため新しい実行を停止しました: {error}");
                self.failed = Some(message.clone());
                for canceled in self.active.values() {
                    canceled.store(true, Ordering::Release);
                }
                Err(message)
            }
        }
    }

    pub fn command(&mut self, request_id: &str, intent: Command) -> Result<u64, String> {
        if !valid_id(request_id) {
            return Err("操作の受付番号が不正です".into());
        }
        let digest = store::digest(&serde_json::to_vec(&intent).map_err(|e| e.to_string())?);
        if let Some(receipt) = self
            .state
            .receipts
            .iter()
            .find(|r| r.request_id == request_id)
        {
            return if receipt.digest == digest {
                Ok(receipt.accepted_revision)
            } else {
                Err("同じ受付番号に異なる操作が指定されています".into())
            };
        }
        if let Some(error) = &self.failed {
            return Err(error.clone());
        }
        if self.state.receipts.len() >= MAX_RECEIPTS {
            return Err(
                "操作記録の上限に達しました。履歴をエクスポートして保存先を移行してください".into(),
            );
        }
        self.release_worktrees(&intent)?;
        let mut candidate = self.state.clone();
        self.apply(&mut candidate, &intent)?;
        let accepted = self
            .state
            .revision
            .checked_add(1)
            .ok_or("保存版の上限です")?;
        candidate.receipts.push(Receipt {
            request_id: request_id.into(),
            digest,
            accepted_revision: accepted,
        });
        self.save(candidate)?;
        if let Command::CancelRun { run_id } = &intent
            && let Some(canceled) = self.active.get(run_id)
        {
            canceled.store(true, Ordering::Release);
        }
        Ok(accepted)
    }

    fn apply(&self, state: &mut State, intent: &Command) -> Result<(), String> {
        match intent {
            Command::Send {
                text,
                scope,
                attachments,
            } => self
                .enqueue(state, RunKind::Conversation, text, scope, attachments, None)
                .map(drop),
            Command::StartRun {
                kind,
                objective,
                scope,
                attachments,
            } => self
                .enqueue(state, *kind, objective, scope, attachments, None)
                .map(drop),
            Command::StartFromRun {
                source_run_id,
                mode,
                kind,
                objective,
                scope,
                attachments,
            } => {
                let source = state
                    .runs
                    .iter()
                    .find(|run| run.id == *source_run_id)
                    .ok_or("再利用元の依頼が削除されたか見つかりません")?;
                if &source.scope != scope {
                    return Err(
                        "再利用元と参照範囲が異なります。元の範囲に戻して確認してください".into(),
                    );
                }
                let prepared = reuse::prepare(&self.store, source, *mode)?;
                let inherited = Inherited {
                    snapshot: ContextSnapshot {
                        scope: prepared.scope,
                        attachments: prepared.attachments,
                        reference: prepared.reference,
                        ..ContextSnapshot::default()
                    },
                    origin: Some(RunOrigin {
                        run_id: source.id.clone(),
                        mode: *mode,
                    }),
                    repository: source.repository.clone(),
                    delegated: None,
                };
                self.enqueue(
                    state,
                    *kind,
                    objective,
                    scope,
                    attachments,
                    Some(&inherited),
                )
                .map(drop)
            }
            Command::CancelRun { run_id } => {
                let run = state
                    .runs
                    .iter_mut()
                    .find(|r| r.id == *run_id)
                    .ok_or("依頼がありません")?;
                run.status = match run.status {
                    RunStatus::Queued => RunStatus::Canceled,
                    RunStatus::Running | RunStatus::CancelRequested => RunStatus::CancelRequested,
                    _ => run.status,
                };
                run.updated_at = now();
                Ok(())
            }
            Command::SaveMemory {
                id,
                expected_revision,
                scope,
                text,
            } => {
                if let Some(id) = id {
                    let entry = state
                        .memories
                        .iter()
                        .find(|m| m.id == *id)
                        .ok_or("記憶がありません")?;
                    if *expected_revision != Some(entry.revision) {
                        return Err("記憶が別の画面で更新されています。再読込してください".into());
                    }
                } else if expected_revision.is_some() {
                    return Err("新規の記憶に既存の版は指定できません".into());
                }
                memory::save(state, id.as_deref(), scope, text)
            }
            Command::DeleteMemory {
                id,
                expected_revision,
            } => {
                let entry = state
                    .memories
                    .iter()
                    .find(|m| m.id == *id)
                    .ok_or("記憶がありません")?;
                if *expected_revision != entry.revision {
                    return Err("記憶が別の画面で更新されています。再読込してください".into());
                }
                memory::delete(state, id)
            }
            Command::UpdateSettings { settings } => {
                state.settings = settings.clone();
                Ok(())
            }
            Command::ArchiveRun { run_id, archived } => {
                let run = state
                    .runs
                    .iter_mut()
                    .find(|r| r.id == *run_id)
                    .ok_or("依頼がありません")?;
                if !run.status.terminal() {
                    return Err("進行中の依頼は停止してから整理してください".into());
                }
                run.archived = *archived;
                Ok(())
            }
            Command::DeleteRun { run_id } => {
                let index = state
                    .runs
                    .iter()
                    .position(|r| r.id == *run_id)
                    .ok_or("依頼がありません")?;
                if !state.runs[index].status.terminal() {
                    return Err("進行中の依頼は削除できません".into());
                }
                if state.runs[index].held {
                    return Err(HELD.into());
                }
                state.runs.remove(index);
                state.messages.retain(|m| m.run_id != *run_id);
                state.context_epoch = state
                    .context_epoch
                    .checked_add(1)
                    .ok_or("文脈の版の上限です")?;
                Ok(())
            }
            Command::ClearConversation { scope } => {
                // Stored scopes are identities. Resolving the path again could
                // delete B's history after the old A directory became a link.
                scope.validate()?;
                if state
                    .runs
                    .iter()
                    .any(|r| &r.scope == scope && !r.status.terminal())
                {
                    return Err("この会話の進行中の依頼を停止してから削除してください".into());
                }
                if state.runs.iter().any(|r| &r.scope == scope && r.held) {
                    return Err(HELD.into());
                }
                state.messages.retain(|m| &m.scope != scope);
                state.runs.retain(|r| &r.scope != scope);
                state.context_epoch = state
                    .context_epoch
                    .checked_add(1)
                    .ok_or("文脈の版の上限です")?;
                Ok(())
            }
            Command::ResolveChange { run_id } => {
                let run = state
                    .runs
                    .iter_mut()
                    .find(|r| r.id == *run_id)
                    .ok_or("依頼がありません")?;
                if run.kind != RunKind::Change {
                    return Err("確認済みにできるのは変更の依頼だけです".into());
                }
                if !run.status.terminal() {
                    return Err("進行中の変更の依頼は停止してから確認済みにしてください".into());
                }
                run.held = false;
                run.updated_at = now();
                Ok(())
            }
        }
    }

    /// Accepts a run; its id. A change run (T2) is checked first
    /// ([`Self::change_target`]) and records its repository and where its
    /// worktree goes; a project conversation records its repository, if it
    /// is in one, for a change it may delegate (review 2 #4). A run a
    /// conversation delegated adds no user message: the user did not write
    /// its objective.
    fn enqueue(
        &self,
        state: &mut State,
        kind: RunKind,
        objective: &str,
        scope: &Scope,
        attachments: &[String],
        inherited: Option<&Inherited>,
    ) -> Result<String, String> {
        let agent = state.settings.agent;
        let readiness = self.backend.readiness();
        if !readiness.ready_for(agent) {
            return Err(readiness.guidance(agent));
        }
        if objective.trim().is_empty() || objective.len() > MAX_TEXT_BYTES {
            return Err("依頼は空でない64 KiB以内の文章にしてください".into());
        }
        // Every unfinished run may still add its reply, and this run adds
        // the user's message (unless delegated) and its own reply.
        let pending = state.runs.iter().filter(|r| !r.status.terminal()).count();
        let delegated = inherited.is_some_and(|source| source.delegated.is_some());
        let adds = usize::from(!delegated) + 1;
        if state.runs.len() >= MAX_RUNS || state.messages.len() + pending + adds > MAX_MESSAGES {
            return Err("履歴の件数上限です。完了した依頼を整理してください".into());
        }
        let mut snapshot = context::snapshot(scope, attachments, state.context_epoch)?;
        if let Some(source) = inherited {
            if source.snapshot.scope != snapshot.scope {
                return Err(
                    "元の資料と参照範囲のリポジトリが異なるため、依頼を開始していません".into(),
                );
            }
            reuse::validate_attachments(&source.snapshot.attachments, &snapshot.scope)?;
            let added = std::mem::take(&mut snapshot.attachments);
            snapshot.attachments = source.snapshot.attachments.clone();
            for attachment in added {
                if snapshot
                    .attachments
                    .iter()
                    .any(|old| old.path == attachment.path)
                {
                    return Err("同じ資料を当時の内容と新しい内容で重複して共有できません。追加資料を外すか、再利用を解除して新しく依頼してください".into());
                }
                snapshot.attachments.push(attachment);
            }
            reuse::validate_attachments(&snapshot.attachments, &snapshot.scope)?;
            snapshot.reference = source.snapshot.reference.clone();
            if let Some(reference) = &snapshot.reference {
                reference.validate()?;
            }
        }
        let delegated = inherited.and_then(|source| source.delegated.as_ref());
        let repository = match (kind, &snapshot.scope) {
            (RunKind::Change, _) => {
                let repository = Self::change_target(state, &snapshot.scope)?;
                // The conversation's own place, as it was when the user
                // wrote to it: a path that now leads elsewhere is refused.
                if let Some(origin) = delegated
                    && (snapshot.scope != origin.scope
                        || origin.repository.as_ref() != Some(&repository))
                {
                    return Err(
                        "会話を受け付けた時とプロジェクトのリポジトリが異なるため、変更を開始していません"
                            .into(),
                    );
                }
                Some(repository)
            }
            (_, Scope::Project { root }) => worktree::identify(Path::new(root)).ok(),
            _ => None,
        };
        if let Some(expected) = inherited.and_then(|source| source.repository.as_ref())
            && repository.as_ref() != Some(expected)
        {
            return Err("再利用元を受け付けた時とプロジェクトのリポジトリが異なるため、依頼を開始していません".into());
        }
        let id = state.id("run")?;
        let worktree = match (kind, &repository) {
            (RunKind::Change, Some(repository)) => Some(
                worktree::path_for(&self.worktree_store()?, repository, &id)
                    .to_str()
                    .ok_or("エンバーの保存先は UTF-8 である必要があります")?
                    .to_owned(),
            ),
            _ => None,
        };
        let time = now();
        if delegated.is_none() {
            let message_id = state.id("message")?;
            state.messages.push(Message {
                id: message_id,
                scope: snapshot.scope.clone(),
                role: Role::User,
                content: objective.trim().into(),
                run_id: id.clone(),
                created_at: time,
                context_epoch: state.context_epoch,
            });
        }
        state.runs.push(Run {
            id: id.clone(),
            kind,
            scope: snapshot.scope.clone(),
            objective: objective.trim().into(),
            status: RunStatus::Queued,
            created_at: time,
            updated_at: time,
            agent: Some(agent),
            setup: Plan::resolve(agent, kind).setup,
            tier: Some(kind.tier()),
            repository,
            worktree,
            delegated_from: delegated.map(|d| d.from.clone()),
            origin: inherited.and_then(|source| source.origin.clone()),
            context: snapshot,
            ..Run::default()
        });
        if inherited.is_some() {
            // An explicit result is never silently shortened to fit a brief.
            context::build(state, &id)?;
        }
        Ok(id)
    }

    /// D5: a change runs only in a project with a Git repository (one the
    /// guard can compare), and at most one is pending per repository,
    /// whichever of its directories the scope is (review 2 #9). A change
    /// whose agent may still run (`held`) is pending too (review 2 #7).
    fn change_target(state: &State, scope: &Scope) -> Result<RepositoryId, String> {
        let Scope::Project { root } = scope else {
            return Err(
                "変更の依頼は Git リポジトリのプロジェクトでのみ受け付けます（個人の会話では変更を開始しません）"
                    .into(),
            );
        };
        let repository = worktree::repository(Path::new(root))?;
        if let Some(other) = state.runs.iter().find(|r| {
            r.kind == RunKind::Change
                && (!r.status.terminal() || r.held)
                && r.repository
                    .as_ref()
                    .is_some_and(|o| o.common_dir == repository.common_dir)
        }) {
            return Err(format!(
                "このリポジトリ（{}）では別の変更の依頼 {} が開始待ちか進行中、またはそのエージェントのペインが残っています。変更はサブディレクトリが違ってもリポジトリごとに一つずつです。終わってから（ペインが残っていれば閉じるか確認済みにしてから）依頼してください",
                repository.top, other.id
            ));
        }
        Ok(repository)
    }

    /// Starts the change a conversation's reply delegated (D5), without
    /// asking, in the repository the conversation was accepted in. The
    /// outcome is recorded on the conversation run (review 2 #11).
    fn delegate(&self, state: &mut State, from: usize, objective: &str) -> Delegation {
        if state.runs[from].context.context_epoch != state.context_epoch {
            return Delegation::Refused {
                reason: "会話中に記憶または履歴が変更されたため、以前の資料を使って変更を開始していません。内容を確認して新しく依頼してください".into(),
            };
        }
        let origin = Delegated {
            from: state.runs[from].id.clone(),
            scope: state.runs[from].scope.clone(),
            repository: state.runs[from].repository.clone(),
        };
        if objective.len() > MAX_TEXT_BYTES {
            return Delegation::Refused {
                reason: "変更の内容が64 KiBを超えています".into(),
            };
        }
        let scope = origin.scope.clone();
        let inherited = Inherited {
            snapshot: state.runs[from].context.clone(),
            origin: None,
            repository: origin.repository.clone(),
            delegated: Some(origin),
        };
        // Failure during context preflight must not leave an unacknowledged
        // queued run in the conversation's completion commit.
        let mut candidate = state.clone();
        match self.enqueue(
            &mut candidate,
            RunKind::Change,
            objective,
            &scope,
            &[],
            Some(&inherited),
        ) {
            Ok(run_id) => {
                *state = candidate;
                Delegation::Started { run_id }
            }
            Err(why) => Delegation::Refused {
                reason: why.chars().take(600).collect(),
            },
        }
    }

    /// D9: deleting a change run removes the worktree Ember made for it,
    /// with a plain `git worktree remove`, first. Only a worktree Ember
    /// recorded as its own (`worktree_base`) at exactly the path this store
    /// computes is removed; a planned path is never touched (review 2 #3).
    /// A worktree that is kept (git or the checks refuse) keeps its run
    /// too: the run records why, and the command fails saying so, so the
    /// changes are never left without the run that points to them. A run
    /// whose agent may still be running is not deleted at all (review 2
    /// #7).
    fn release_worktrees(&mut self, intent: &Command) -> Result<(), String> {
        let targets: Vec<Run> = match intent {
            Command::DeleteRun { run_id } => self
                .state
                .runs
                .iter()
                .filter(|r| r.id == *run_id && r.status.terminal())
                .cloned()
                .collect(),
            Command::ClearConversation { scope }
                if scope.validate().is_ok()
                    && self
                        .state
                        .runs
                        .iter()
                        .all(|r| &r.scope != scope || r.status.terminal()) =>
            {
                self.state
                    .runs
                    .iter()
                    .filter(|r| &r.scope == scope)
                    .cloned()
                    .collect()
            }
            _ => return Ok(()),
        };
        if targets.iter().any(|r| r.held) {
            return Err(HELD.into());
        }
        let owned: Vec<&Run> = targets
            .iter()
            .filter(|r| r.worktree_base.is_some())
            .collect();
        if owned.is_empty() {
            return Ok(());
        }
        if let Some(error) = &self.failed {
            return Err(error.clone());
        }
        let store = self.worktree_store()?;
        let mut removed = Vec::new();
        let mut kept = Vec::new();
        for run in owned {
            match Self::remove_worktree(&store, run) {
                Ok(()) => removed.push(run.id.clone()),
                Err(why) => kept.push((run.id.clone(), run.worktree.clone(), why)),
            }
        }
        if kept.is_empty() {
            return Ok(());
        }
        let mut candidate = self.state.clone();
        for run in &mut candidate.runs {
            if removed.contains(&run.id) {
                run.worktree_base = None;
            } else if let Some((_, _, why)) = kept.iter().find(|(id, ..)| *id == run.id) {
                run.worktree_note = Some(why.chars().take(1000).collect());
                run.updated_at = now();
            }
        }
        self.save(candidate)?;
        let (_, path, why) = &kept[0];
        Err(format!(
            "作業用 worktree {} を残したため、依頼を削除していません: {why}。差分を確認し、不要なら worktree を削除してから、もう一度削除してください",
            path.as_deref().unwrap_or_default()
        ))
    }

    /// Removes `run`'s worktree if it is the one Ember made: recorded as
    /// owned, at the path this store computes for the run's repository.
    fn remove_worktree(store: &Path, run: &Run) -> Result<(), String> {
        let (Some(path), Some(base), Some(repository)) =
            (&run.worktree, &run.worktree_base, &run.repository)
        else {
            return Err("作業用 worktree の記録が不完全なため削除していません".into());
        };
        if worktree::path_for(store, repository, &run.id) != Path::new(path) {
            return Err(
                "作業用 worktree の場所がこのエンバーの記録と一致しないため削除していません".into(),
            );
        }
        worktree::remove(Path::new(path), base, repository)
    }

    /// Poll completions and dispatch only after the corresponding state is durable.
    pub fn tick(&mut self) {
        while let Ok(event) = self.finished_rx.try_recv() {
            match event {
                Event::Made { run_id, base, ack } => {
                    let _ = ack.send(self.own(&run_id, base));
                }
                Event::Finished(finished) => {
                    self.active.remove(&finished.run_id);
                    if self.failed.is_none() {
                        let _ = self.complete(finished);
                    }
                }
            }
        }
        if self.failed.is_some() {
            return;
        }
        self.release_gone();
        loop {
            let conversations = self
                .state
                .runs
                .iter()
                .filter(|r| self.active.contains_key(&r.id) && r.kind == RunKind::Conversation)
                .count();
            let jobs = self.active.len().saturating_sub(conversations);
            let next = self
                .state
                .runs
                .iter()
                .find(|r| {
                    r.status == RunStatus::Queued
                        && if r.kind == RunKind::Conversation {
                            conversations < 1
                        } else {
                            jobs < 2
                        }
                })
                .map(|r| r.id.clone());
            let Some(id) = next else { break };
            if self.dispatch(&id).is_err() && self.failed.is_some() {
                break;
            }
        }
    }

    /// Records that `run_id`'s worktree is Ember's own, made from `base`
    /// (review 2 #3): the run's thread starts the turn only after this.
    fn own(&mut self, run_id: &str, base: String) -> Result<(), String> {
        let mut candidate = self.state.clone();
        let run = candidate
            .runs
            .iter_mut()
            .find(|r| {
                r.id == run_id
                    && r.kind == RunKind::Change
                    && matches!(r.status, RunStatus::Running | RunStatus::CancelRequested)
            })
            .ok_or("変更の依頼が実行中ではありません")?;
        run.worktree_base = Some(base);
        run.updated_at = now();
        self.save(candidate)
    }

    /// A held change run whose pane the backend has seen go is released
    /// (review 2 #7). Checked now and then, never blocking on a turn.
    fn release_gone(&mut self) {
        if self.gone_checked.elapsed() < GONE_EVERY {
            return;
        }
        self.gone_checked = Instant::now();
        let held: Vec<String> = self
            .state
            .runs
            .iter()
            .filter(|r| r.held)
            .map(|r| r.id.clone())
            .collect();
        if held.is_empty() {
            return;
        }
        let gone = self.backend.gone(&held);
        if gone.is_empty() {
            return;
        }
        let mut candidate = self.state.clone();
        for run in &mut candidate.runs {
            if gone.contains(&run.id) {
                run.held = false;
                run.updated_at = now();
            }
        }
        let _ = self.save(candidate);
    }

    fn dispatch(&mut self, id: &str) -> Result<(), String> {
        let built = context::build(&self.state, id);
        let store = self.worktree_store();
        let mut candidate = self.state.clone();
        let run = candidate
            .runs
            .iter_mut()
            .find(|r| r.id == id)
            .ok_or("依頼がありません")?;
        let job = match (run.kind, &run.scope, &run.repository, &run.worktree) {
            (RunKind::Change, Scope::Project { root }, Some(repository), Some(path)) => {
                store.map(|store| {
                    Some(ChangeJob {
                        root: PathBuf::from(root),
                        repository: repository.clone(),
                        path: PathBuf::from(path),
                        store,
                    })
                })
            }
            (RunKind::Change, ..) => {
                Err("変更の依頼のリポジトリと worktree の記録がありません".to_string())
            }
            _ => Ok(None),
        };
        let (input, memory_ids, job) = match (built, job) {
            (Ok((input, memory_ids)), Ok(job)) => (input, memory_ids, job),
            (Err(error), _) | (_, Err(error)) => {
                run.status = RunStatus::Failed;
                run.error = Some(error);
                return self.save(candidate);
            }
        };
        run.status = RunStatus::Running;
        run.updated_at = now();
        run.context.context_epoch = candidate.context_epoch;
        run.context.input_digest = Some(store::digest(input.as_bytes()));
        run.context.input = Some(input.clone());
        run.context.memory_ids = memory_ids;
        // The agent was fixed when the run was accepted; the tier is a
        // function of its kind, never of the brief (D4).
        let request = CompletionRequest {
            run_id: run.id.clone(),
            kind: run.kind,
            scope: run.scope.clone(),
            generation: candidate.context_epoch,
            plan: Plan::resolve(run.agent.unwrap_or_default(), run.kind),
            instructions: context::instructions(run.kind),
            input,
            worktree: None,
        };
        let repository = run.repository.clone();
        self.save(candidate)?;
        let canceled = Arc::new(AtomicBool::new(false));
        self.active.insert(id.into(), canceled.clone());
        let backend = self.backend.clone();
        let tx = self.finished_tx.clone();
        std::thread::spawn(move || {
            let finished = match job {
                Some(job) => run_change(&*backend, request, &canceled, &job, &tx),
                None => {
                    // Git must not block the service actor: requests and
                    // cancellations remain usable while this check runs.
                    let checked = match (&request.scope, &repository) {
                        (Scope::Project { root }, Some(expected)) => {
                            worktree::identify(Path::new(root)).as_ref() == Ok(expected)
                        }
                        (_, Some(_)) => false,
                        (_, None) => true,
                    };
                    let outcome = if !checked {
                        Err(BackendError::Failed("依頼を受け付けた時とプロジェクトのリポジトリが異なるため、実行していません".into())).into()
                    } else if canceled.load(Ordering::Acquire) {
                        Err(BackendError::Canceled).into()
                    } else {
                        turn(&*backend, &request, &canceled)
                    };
                    Some(Finished {
                        run_id: request.run_id,
                        result: outcome.result,
                        change: None,
                        may_still_run: outcome.may_still_run,
                    })
                }
            };
            if let Some(finished) = finished {
                let _ = tx.send(Event::Finished(finished));
            }
        });
        Ok(())
    }

    fn complete(&mut self, finished: Finished) -> Result<(), String> {
        let mut candidate = self.state.clone();
        let index = candidate
            .runs
            .iter()
            .position(|r| r.id == finished.run_id)
            .ok_or("依頼がありません")?;
        if candidate.runs[index].kind == RunKind::Change {
            candidate.runs[index].change = finished.change;
            candidate.runs[index].held = finished.may_still_run;
        }
        // A late success after a stop is not committed. A stop the backend
        // could not confirm stays uncertain, and a failure (such as a project
        // change found after the turn) stays a failure: only a confirmed
        // stop or a discarded success is recorded as stopped (D11, review #7).
        let result = match (candidate.runs[index].status, finished.result) {
            (RunStatus::CancelRequested, Ok(_)) => Err(BackendError::Canceled),
            (_, result) => result,
        };
        let usable =
            |c: &Completion| !c.text.trim().is_empty() && c.text.len() <= MAX_CONTEXT_BYTES;
        let result = match result {
            // Review 2 #8: a change is complete only when its worktree was
            // summarized against the base commit and HEAD never moved. The
            // agent's report is kept for the user either way.
            Ok(completion)
                if candidate.runs[index].kind == RunKind::Change && usable(&completion) =>
            {
                match unfinished_change(candidate.runs[index].change.as_ref()) {
                    None => Ok(completion),
                    Some(why) => {
                        candidate.runs[index].answer = Some(completion.text);
                        Err(BackendError::Uncertain(why))
                    }
                }
            }
            // D5: a conversation reply that delegates a change starts it in
            // the same commit as the conversation's completion; the outcome
            // is recorded on the conversation, apart from its text (review 2
            // #11).
            Ok(mut completion)
                if candidate.runs[index].kind == RunKind::Conversation && usable(&completion) =>
            {
                if let Some(objective) = completion.delegate.take() {
                    let outcome = self.delegate(&mut candidate, index, &objective);
                    candidate.runs[index].delegation = Some(outcome);
                }
                Ok(completion)
            }
            other => other,
        };
        let run = &mut candidate.runs[index];
        match result {
            Ok(result)
                if !result.text.trim().is_empty() && result.text.len() <= MAX_CONTEXT_BYTES =>
            {
                let artifact = if run.kind != RunKind::Conversation {
                    match self
                        .store
                        .write_artifact(&run.id, &run.objective, &result.text)
                    {
                        Ok(a) => Some(a),
                        Err(error) => {
                            self.failed = Some(format!(
                                "成果物を保存できないため新しい実行を停止しました: {error}"
                            ));
                            for cancel in self.active.values() {
                                cancel.store(true, Ordering::Release);
                            }
                            return Err(self.failed.clone().unwrap_or_default());
                        }
                    }
                } else {
                    None
                };
                run.status = RunStatus::Completed;
                run.answer = Some(result.text.clone());
                run.artifact = artifact;
                run.agent = Some(result.agent);
                run.setup = result.setup;
                run.pane_id = result.pane_id;
                let scope = run.scope.clone();
                let run_id = run.id.clone();
                let epoch = run.context.context_epoch;
                let message_id = candidate.id("message")?;
                candidate.messages.push(Message {
                    id: message_id,
                    scope,
                    role: Role::Assistant,
                    content: result.text,
                    run_id,
                    created_at: now(),
                    context_epoch: epoch,
                });
            }
            Ok(_) => {
                run.status = RunStatus::Failed;
                run.error = Some("応答が空、または容量上限を超えています".into());
            }
            Err(BackendError::Canceled) => {
                run.status = RunStatus::Canceled;
            }
            Err(BackendError::Failed(error)) => {
                run.status = RunStatus::Failed;
                run.error = Some(error.chars().take(2000).collect());
            }
            Err(BackendError::Uncertain(error)) => {
                run.status = RunStatus::Uncertain;
                run.error = Some(error.chars().take(2000).collect());
            }
        }
        candidate.runs[index].updated_at = now();
        self.save(candidate)?;
        if self.state.settings.notifications
            && self.state.runs[index].kind != RunKind::Conversation
            && matches!(
                self.state.runs[index].status,
                RunStatus::Completed | RunStatus::Failed | RunStatus::Uncertain
            )
        {
            // Persist the claim before delivery. A lost notification is visible
            // in the inbox; a crash must not produce repeated OS notifications.
            let mut candidate = self.state.clone();
            candidate.runs[index].notified_at = Some(now());
            self.save(candidate)?;
            if let Err(error) = crate::notifications::completed(&self.state.runs[index]) {
                let mut candidate = self.state.clone();
                candidate.runs[index].notification_error = Some(error);
                self.save(candidate)?;
            }
        }
        Ok(())
    }

    pub fn artifact(&self, run_id: &str) -> Result<String, String> {
        let artifact = self
            .state
            .runs
            .iter()
            .find(|r| r.id == run_id)
            .and_then(|r| r.artifact.as_ref())
            .ok_or("この依頼には保存済み成果物がありません")?;
        self.store.artifact(artifact)
    }

    /// Preparing a draft never starts work. Submission validates the source
    /// again, so a stale UI cannot resurrect a deleted request or result.
    pub fn prepare_reuse(&self, run_id: &str, mode: ReuseMode) -> Result<PreparedReuse, String> {
        let run = self
            .state
            .runs
            .iter()
            .find(|run| run.id == run_id)
            .ok_or("再利用元の依頼が削除されたか見つかりません")?;
        reuse::prepare(&self.store, run, mode)
    }

    pub fn change_preview(&self, run_id: &str) -> Result<String, String> {
        let run = self
            .state
            .runs
            .iter()
            .find(|run| run.id == run_id)
            .ok_or("変更の依頼が削除されたか見つかりません")?;
        crate::agent::change_preview::preview(&self.worktree_store()?, run)
    }

    pub fn export(&self) -> Result<String, String> {
        serde_json::to_string_pretty(&self.state).map_err(|e| e.to_string())
    }

    pub fn prepare_handoff(&self, run_id: &str) -> Result<crate::handoff::PreparedHandoff, String> {
        if let Some(error) = &self.failed {
            return Err(error.clone());
        }
        let run = self
            .state
            .runs
            .iter()
            .find(|r| r.id == run_id)
            .ok_or("依頼が削除されたか見つかりません")?;
        if let Some(artifact) = &run.artifact {
            self.store.artifact(artifact)?;
        }
        // Review 2 #10: a change goes to Workflow in its worktree, only while
        // it is the one Ember made and recorded, and it is still there and
        // registered with git.
        let worktree = if run.kind == RunKind::Change {
            let (Some(path), Some(_), Some(repository)) =
                (&run.worktree, &run.worktree_base, &run.repository)
            else {
                return Err(
                    "この変更の依頼には、エンバーが作った作業用 worktree の記録がありません".into(),
                );
            };
            let path = PathBuf::from(path);
            if worktree::path_for(&self.worktree_store()?, repository, &run.id) != path {
                return Err("作業用 worktree の場所がこのエンバーの記録と一致しません".into());
            }
            worktree::verify_owned(&path, repository)?;
            Some(path)
        } else {
            None
        };
        // What the user wrote, when an agent wrote the change's objective.
        let original = run.delegated_from.as_ref().map(|from| {
            self.state
                .messages
                .iter()
                .find(|m| m.run_id == *from && m.role == Role::User)
                .map(|m| m.content.clone())
        });
        // The actor serializes this write with deletion. A stale UI cannot
        // recreate a private handoff copy after the run has been removed.
        crate::handoff::prepare(
            self.store.root(),
            run,
            &crate::handoff::Source { worktree, original },
        )
    }

    /// Standalone mode ends after five idle minutes with no work, through
    /// the same cleanup as any other exit, so its T0 panes do not outlive it
    /// (review #13). `true` when the service should stop.
    fn exit_when_idle(&mut self, idle: Duration) -> bool {
        let idle = self.active.is_empty()
            && !self
                .state
                .runs
                .iter()
                .any(|r| r.status == RunStatus::Queued)
            && idle >= Duration::from_secs(300);
        if idle {
            self.shutdown();
        }
        idle
    }

    fn shutdown(&mut self) {
        for cancel in self.active.values() {
            cancel.store(true, Ordering::Release);
        }
        self.backend.shutdown();
        if self.failed.is_some() {
            return;
        }
        let mut candidate = self.state.clone();
        let mut changed = false;
        for run in &mut candidate.runs {
            if run.status == RunStatus::Queued {
                run.status = RunStatus::Canceled;
                run.error = Some("Noa が終了したため未開始の依頼を送信していません".into());
                run.updated_at = now();
                changed = true;
            } else if matches!(run.status, RunStatus::Running | RunStatus::CancelRequested) {
                run.held = run.kind == RunKind::Change;
                run.status = RunStatus::Uncertain;
                run.error =
                    Some("Noa が終了したため応答の受信を中断しました。自動再送していません".into());
                run.updated_at = now();
                changed = true;
            }
        }
        if changed {
            let _ = self.save(candidate);
        }
    }

    fn respond(&mut self, request: Request) -> Response {
        let mut response = Response {
            protocol_version: PROTOCOL_VERSION,
            accepted_revision: None,
            view: None,
            text: None,
            error: None,
            outcome_unknown: false,
        };
        if request.version() != PROTOCOL_VERSION {
            response.error = Some("通信バージョンが一致しません".into());
            return response;
        }
        let result = match request {
            Request::View { .. } => {
                response.view = Some(self.view());
                Ok(())
            }
            Request::RefreshBackend { .. } => {
                // The check runs in the background; the UI's next view
                // shows its result.
                self.backend.refresh();
                response.view = Some(self.view());
                Ok(())
            }
            Request::Command {
                request_id, intent, ..
            } => self.command(&request_id, intent).map(|revision| {
                response.accepted_revision = Some(revision);
                response.view = Some(self.view());
            }),
            Request::Artifact { run_id, .. } => self
                .artifact(&run_id)
                .map(|text| response.text = Some(text)),
            Request::PrepareReuse { run_id, mode, .. } => self
                .prepare_reuse(&run_id, mode)
                .and_then(|draft| serde_json::to_string(&draft).map_err(|error| error.to_string()))
                .map(|text| response.text = Some(text)),
            Request::ChangePreview { run_id, .. } => self
                .change_preview(&run_id)
                .map(|text| response.text = Some(text)),
            Request::PrepareHandoff { run_id, .. } => self
                .prepare_handoff(&run_id)
                .and_then(|prepared| serde_json::to_string(&prepared).map_err(|e| e.to_string()))
                .map(|text| response.text = Some(text)),
            Request::Export { .. } => self.export().map(|text| response.text = Some(text)),
            Request::FocusRun { run_id, .. } => {
                if self.state.runs.iter().any(|r| r.id == run_id) {
                    self.backend.focus(&run_id)
                } else {
                    Err("依頼が削除されたか見つかりません".into())
                }
            }
        };
        if let Err(error) = result {
            response.outcome_unknown = self.failed.is_some();
            response.error = Some(error);
        }
        response
    }
}

/// Why a change run whose agent replied is not complete (review 2 #8):
/// its worktree could not be summarized, or HEAD moved.
fn unfinished_change(change: Option<&ChangeSummary>) -> Option<String> {
    match change {
        None => Some("要確認: 作業用 worktree の差分を記録できなかったため、完了にしていません。worktree を確認してください".into()),
        Some(change) if change.error.is_some() => Some(format!(
            "要確認: {}。完了にしていません。作業用 worktree を確認してください",
            change.headline()
        )),
        Some(change) if change.head_moved || change.commits > 0 => Some(format!(
            "要確認: エージェントが作業用 worktree の HEAD を動かしました（{}）。変更は未コミットで残す決まりのため、完了にしていません。worktree を確認してください",
            change.headline()
        )),
        Some(_) => None,
    }
}

/// One backend turn on a run's thread; a panic is an uncertain outcome
/// whose agent may still run.
fn turn(backend: &dyn Backend, request: &CompletionRequest, canceled: &AtomicBool) -> TurnOutcome {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        backend.complete(request, canceled)
    }))
    .unwrap_or_else(|_| TurnOutcome {
        result: Err(BackendError::Uncertain(
            "応答処理が予期せず終了しました".into(),
        )),
        may_still_run: true,
    })
}

fn failed_change(run_id: &str, why: String, change: Option<ChangeSummary>) -> Finished {
    Finished {
        run_id: run_id.to_owned(),
        result: Err(BackendError::Failed(why)),
        change,
        may_still_run: false,
    }
}

/// A T2 run on its thread (D9): the worktree is made and verified in the
/// repository recorded when the run was accepted, the service records it
/// as Ember's, the turn runs in the scope's directory inside it, and what
/// the agent left is summarized against the base commit and returned with
/// the result (review 2 #3, #4, #9, #14). `None` when the service is gone.
fn run_change(
    backend: &dyn Backend,
    mut request: CompletionRequest,
    canceled: &AtomicBool,
    job: &ChangeJob,
    tx: &mpsc::Sender<Event>,
) -> Option<Finished> {
    let id = request.run_id.clone();
    let made = match make_worktree(job, &id) {
        Ok(made) => made,
        Err(why) => return Some(failed_change(&id, why, None)),
    };
    let (ack, owned) = mpsc::channel();
    tx.send(Event::Made {
        run_id: id.clone(),
        base: made.base.clone(),
        ack,
    })
    .ok()?;
    match owned.recv_timeout(OWN_WAIT) {
        Ok(Ok(())) => {}
        Ok(Err(why)) => {
            return Some(failed_change(
                &id,
                format!("作業用 worktree を記録できないため、変更を開始していません: {why}"),
                None,
            ));
        }
        Err(_) => {
            return Some(failed_change(
                &id,
                "作業用 worktree を記録できないため、変更を開始していません".into(),
                None,
            ));
        }
    }
    // Resolved, so a link HEAD restores never starts the agent outside
    // the worktree.
    let cwd = match worktree::scope_dir(&made.path, &job.repository.subdir) {
        Ok(cwd) => cwd,
        Err(why) => return Some(failed_change(&id, why, Some(worktree::summarize(&made)))),
    };
    // Review 2 #1 (the human's decision): no sandbox bounds what the agent
    // writes, so the repository's shared Git area is recorded before the
    // turn and compared after it, like the checkout guard: any change
    // outside Ember's own registration, or a record that is not complete,
    // is 要確認.
    let shared = guard::SharedGit::take(Path::new(&job.repository.common_dir), &made.admin);
    if !shared.incomplete.is_empty() {
        return Some(failed_change(
            &id,
            format!(
                "要確認: リポジトリの共有 Git 領域を完全には記録できないため、変更の依頼を送っていません（{}）",
                shared.incomplete.join("、")
            ),
            Some(worktree::summarize(&made)),
        ));
    }
    request.worktree = Some(ChangeTarget {
        worktree: made.path.clone(),
        cwd,
    });
    let outcome = turn(backend, &request, canceled);
    let diff = shared.diff();
    let result = if diff.clean() {
        outcome.result
    } else {
        let was = match &outcome.result {
            Ok(_) => String::new(),
            Err(BackendError::Canceled) => "（依頼は停止済み）".into(),
            Err(BackendError::Failed(e) | BackendError::Uncertain(e)) => {
                format!("（元の結果: {e}）")
            }
        };
        Err(BackendError::Failed(format!(
            "{}{was}",
            diff.shared_message()
        )))
    };
    Some(Finished {
        run_id: id,
        result,
        change: Some(worktree::summarize(&made)),
        may_still_run: outcome.may_still_run,
    })
}

/// The worktree for `run_id`, only in the repository and at the path
/// recorded when the run was accepted (review 2 #4).
fn make_worktree(job: &ChangeJob, run_id: &str) -> Result<worktree::Made, String> {
    let now = worktree::repository(&job.root)?;
    if now != job.repository {
        return Err(
            "依頼を受け付けた時とプロジェクトのリポジトリが異なるため、変更を開始していません"
                .into(),
        );
    }
    if worktree::path_for(&job.store, &now, run_id) != job.path {
        return Err("作業用 worktree の場所が記録と一致しないため、変更を開始していません".into());
    }
    worktree::create(&now, &job.path)
}

fn same_user(stream: &UnixStream) -> bool {
    #[cfg(target_os = "linux")]
    {
        let mut credentials: libc::ucred = unsafe { std::mem::zeroed() };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: getsockopt receives the size and address of credentials.
        unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut credentials as *mut libc::ucred).cast(),
                &mut len,
            ) == 0
                && credentials.uid == libc::geteuid()
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let mut uid = 0;
        let mut gid = 0;
        // SAFETY: getpeereid initializes both uid/gid of this connected socket.
        unsafe {
            libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) == 0 && uid == libc::geteuid()
        }
    }
}

fn configure_connection(stream: &UnixStream) -> std::io::Result<()> {
    // macOS accepts sockets with the listener's nonblocking mode. Restore
    // blocking I/O so a split request can finish within the existing limits.
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))
}

const MAX_REQUEST_BYTES: usize = 1024 * 1024;

/// Bound the whole request, not just each pause between chunks. Otherwise a
/// slow peer can keep the single service actor from ticking or canceling runs.
fn read_request(stream: &mut UnixStream, timeout: Duration) -> std::io::Result<Vec<u8>> {
    let deadline = Instant::now() + timeout;
    let mut bytes = Vec::new();
    let mut buffer = [0_u8; 8192];
    loop {
        if Instant::now() >= deadline {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        // macOS can reject socket-option changes after the peer closes.
        // Receive without changing the socket's blocking mode or timeouts;
        // buffered bytes and the final EOF remain readable after that close.
        // SAFETY: the socket is retained and the buffer is writable for its length.
        let received = unsafe {
            libc::recv(
                stream.as_raw_fd(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                libc::MSG_DONTWAIT,
            )
        };
        if received >= 0 {
            let count = received as usize;
            if count == 0 {
                return Ok(bytes);
            }
            if bytes.len() + count > MAX_REQUEST_BYTES {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "request exceeds 1 MiB",
                ));
            }
            bytes.extend_from_slice(&buffer[..count]);
            continue;
        }
        let error = std::io::Error::last_os_error();
        if error.kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        if error.kind() != std::io::ErrorKind::WouldBlock {
            return Err(error);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            continue;
        }
        let timeout_ms = remaining.as_millis().clamp(1, libc::c_int::MAX as u128) as libc::c_int;
        let mut descriptor = libc::pollfd {
            fd: stream.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: poll receives one live descriptor and a nonnegative timeout.
        let ready = unsafe { libc::poll(&mut descriptor, 1, timeout_ms) };
        if ready < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() != std::io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
        // Readiness, hangup, timeout and interruption all recheck the same
        // deadline before the next nonblocking receive.
    }
}

fn alive(pid: u32) -> bool {
    if pid == 0 || pid > i32::MAX as u32 {
        return false;
    }
    // SAFETY: signal zero probes existence without delivering a signal.
    unsafe {
        libc::kill(pid as i32, 0) == 0
            || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
}

pub fn run(root: PathBuf, backend: Arc<dyn Backend>) -> Result<(), String> {
    store::private_directory(&root)?;
    let Some(_lease) = Lease::acquire(&root.join("service.lock"))? else {
        return Ok(());
    };
    let socket = client::socket_path(&root)?;
    if let Ok(meta) = std::fs::symlink_metadata(&socket) {
        if !meta.file_type().is_socket() {
            return Err("通信先が既存の通常ファイルです。削除していません".into());
        }
        std::fs::remove_file(&socket).map_err(|e| e.to_string())?;
    }
    backend.refresh();
    let mut service = Service::open(root, backend)?;
    let listener = UnixListener::bind(&socket).map_err(|e| e.to_string())?;
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| e.to_string())?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let owner = std::env::var("NOA_EMBER_OWNER_PID")
        .ok()
        .and_then(|s| s.parse::<u32>().ok());
    let mut last_client = Instant::now();
    let mut previews: Vec<crate::preview_job::PreviewJob> = Vec::new();
    loop {
        if owner.is_some_and(|pid| !alive(pid)) {
            service.shutdown();
            break;
        }
        service.tick();
        previews.retain(|job| {
            let current = service.state.runs.iter().find(|run| run.id == job.run_id());
            !job.poll(current)
        });
        match listener.accept() {
            Ok((mut stream, _)) => {
                if !same_user(&stream) {
                    continue;
                }
                // A peer may disappear during setup; one bad connection must
                // not take down the service or abandon its active runs.
                let bytes = match configure_connection(&stream)
                    .and_then(|()| read_request(&mut stream, Duration::from_secs(2)))
                {
                    Ok(bytes) => bytes,
                    Err(_) => continue,
                };
                let response = match serde_json::from_slice::<Request>(&bytes) {
                    Ok(request) => {
                        last_client = Instant::now();
                        if let Request::ChangePreview {
                            protocol_version,
                            run_id,
                        } = &request
                            && *protocol_version == PROTOCOL_VERSION
                            && let Some(run) =
                                service.state.runs.iter().find(|run| run.id == *run_id)
                        {
                            // A diff may inspect a large worktree. Keep both
                            // Git and the reply write off the single writer so
                            // cancel, completion and other windows stay usable.
                            if previews.len() < 2 {
                                previews.push(crate::preview_job::PreviewJob::start(
                                    service.store.root().to_path_buf(),
                                    run.clone(),
                                    stream,
                                ));
                                continue;
                            }
                            let response = Response {
                                protocol_version: PROTOCOL_VERSION,
                                accepted_revision: None,
                                view: None,
                                text: None,
                                error: Some(
                                    "別の差分を確認しています。完了してからもう一度開いてください"
                                        .into(),
                                ),
                                outcome_unknown: false,
                            };
                            if let Ok(bytes) = serde_json::to_vec(&response) {
                                let _ = stream.write_all(&bytes);
                            }
                            continue;
                        }
                        service.respond(request)
                    }
                    Err(_) => Response {
                        protocol_version: PROTOCOL_VERSION,
                        accepted_revision: None,
                        view: None,
                        text: None,
                        error: Some("操作の形式を確認してください".into()),
                        outcome_unknown: false,
                    },
                };
                if let Ok(bytes) = serde_json::to_vec(&response) {
                    let _ = stream.write_all(&bytes);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(e) => {
                service.shutdown();
                return Err(e.to_string());
            }
        }
        if owner.is_none() && previews.is_empty() && service.exit_when_idle(last_client.elapsed()) {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(listener);
    let _ = std::fs::remove_file(socket);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, atomic::AtomicUsize};

    #[test]
    fn accepted_connections_use_bounded_blocking_io() {
        let (_client, server) = UnixStream::pair().unwrap();
        // Reproduce the mode inherited by accept on macOS on every platform.
        server.set_nonblocking(true).unwrap();
        configure_connection(&server).unwrap();
        assert_eq!(server.read_timeout().unwrap(), Some(Duration::from_secs(2)));
        assert_eq!(
            server.write_timeout().unwrap(),
            Some(Duration::from_secs(5))
        );
        // SAFETY: F_GETFL reads flags from the live descriptor without writing.
        let flags = unsafe { libc::fcntl(server.as_raw_fd(), libc::F_GETFL) };
        assert_ne!(flags, -1);
        assert_eq!(flags & libc::O_NONBLOCK, 0);
    }

    fn request_from_peer(payload: Vec<u8>) -> std::io::Result<Vec<u8>> {
        let (mut client, mut server) = UnixStream::pair().unwrap();
        let writer = std::thread::spawn(move || {
            let middle = payload.len() / 2;
            let _ = client.write_all(&payload[..middle]);
            let _ = client.write_all(&payload[middle..]);
            let _ = client.shutdown(std::net::Shutdown::Write);
        });
        let result = read_request(&mut server, Duration::from_secs(5));
        drop(server);
        writer.join().unwrap();
        result
    }

    #[test]
    fn request_reader_preserves_split_requests_until_eof() {
        let payload = serde_json::to_vec(&Request::View {
            protocol_version: PROTOCOL_VERSION,
        })
        .unwrap();
        assert_eq!(request_from_peer(payload.clone()).unwrap(), payload);
    }

    #[test]
    fn request_reader_keeps_the_one_mib_size_limit() {
        let payload = vec![b'x'; MAX_REQUEST_BYTES];
        assert_eq!(request_from_peer(payload.clone()).unwrap(), payload);
        let error = request_from_peer(vec![b'x'; MAX_REQUEST_BYTES + 1]).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    }

    #[test]
    fn request_reader_drains_a_peer_that_closed_before_reading() {
        let (mut client, mut server) = UnixStream::pair().unwrap();
        let payload = b"finished request";
        client.write_all(payload).unwrap();
        drop(client);
        assert_eq!(
            read_request(&mut server, Duration::from_secs(5)).unwrap(),
            payload.to_vec()
        );
    }

    #[test]
    fn trickled_requests_cannot_extend_the_total_read_deadline() {
        let (mut client, mut server) = UnixStream::pair().unwrap();
        let (ready_tx, ready_rx) = mpsc::channel();
        let writer = std::thread::spawn(move || {
            client.write_all(b"x").unwrap();
            ready_tx.send(()).unwrap();
            // Every gap is much shorter than the read budget, while the
            // complete request lasts twice as long. A per-read timeout alone
            // would accept it and block cancellation for the entire stream.
            for _ in 0..60 {
                std::thread::sleep(Duration::from_millis(20));
                if client.write_all(b"x").is_err() {
                    return;
                }
            }
            let _ = client.shutdown(std::net::Shutdown::Write);
        });
        ready_rx.recv().unwrap();
        let result = read_request(&mut server, Duration::from_millis(600));
        drop(server);
        writer.join().unwrap();
        // Unix socket timeouts are WouldBlock on Linux and can be TimedOut
        // on other platforms; either must end this connection, not the actor.
        assert!(matches!(
            result.unwrap_err().kind(),
            std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
        ));
    }

    struct FakeBackend {
        calls: AtomicUsize,
        release: AtomicBool,
        inputs: Mutex<Vec<String>>,
    }

    impl FakeBackend {
        fn new(release: bool) -> Arc<Self> {
            Arc::new(Self {
                calls: AtomicUsize::new(0),
                release: AtomicBool::new(release),
                inputs: Mutex::new(Vec::new()),
            })
        }
    }

    impl Backend for FakeBackend {
        fn complete(&self, request: &CompletionRequest, canceled: &AtomicBool) -> TurnOutcome {
            let answer = || -> Result<Completion, BackendError> {
                self.inputs.lock().unwrap().push(request.input.clone());
                self.calls.fetch_add(1, Ordering::SeqCst);
                let deadline = Instant::now() + Duration::from_secs(5);
                while !self.release.load(Ordering::SeqCst) {
                    if canceled.load(Ordering::Acquire) {
                        return Err(BackendError::Canceled);
                    }
                    assert!(Instant::now() < deadline, "test did not release backend");
                    std::thread::sleep(Duration::from_millis(2));
                }
                Ok(Completion {
                    text: "# A complete document\n\nThe requested result.".into(),
                    agent: request.plan.agent,
                    setup: request.plan.setup.clone(),
                    pane_id: Some(7),
                    delegate: None,
                })
            };
            answer().into()
        }
    }

    fn setup(release: bool) -> (tempfile::TempDir, Service, Arc<FakeBackend>) {
        let temp = tempfile::tempdir().unwrap();
        let backend = FakeBackend::new(release);
        let service = Service::open(temp.path().canonicalize().unwrap(), backend.clone()).unwrap();
        (temp, service, backend)
    }

    fn document() -> Command {
        Command::StartRun {
            kind: RunKind::Document,
            objective: "Write a document".into(),
            scope: Scope::Global,
            attachments: Vec::new(),
        }
    }

    fn until(service: &mut Service, predicate: impl Fn(&Service) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while !predicate(service) {
            service.tick();
            assert!(Instant::now() < deadline, "service condition timed out");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn a_run_records_the_planned_agent_tier_and_its_pane() {
        let (_temp, mut service, _backend) = setup(true);
        service
            .command(
                "pick-codex",
                Command::UpdateSettings {
                    settings: Settings {
                        agent: AgentKind::Codex,
                        notifications: false,
                    },
                },
            )
            .unwrap();
        service.command("planned-document", document()).unwrap();
        let run = &service.state.runs[0];
        assert_eq!(run.agent, Some(AgentKind::Codex));
        assert_eq!(run.tier, Some(Tier::Produce));
        assert_eq!(run.setup, AgentSetup::new("gpt-6.1-terra", "medium"));
        until(&mut service, |s| {
            s.state.runs[0].status == RunStatus::Completed
        });
        assert_eq!(service.state.runs[0].pane_id, Some(7));
    }

    /// Each accepted run used to reserve room for its own reply only, so two
    /// replies pending near the bound pushed the state past it and the
    /// failed save stopped the service.
    #[test]
    fn replies_still_pending_count_toward_the_message_bound() {
        let (_temp, mut service, backend) = setup(false);
        let run_id = service.state.id("run").unwrap();
        service.state.runs.push(Run {
            id: run_id.clone(),
            status: RunStatus::Completed,
            answer: Some("done".into()),
            ..Run::default()
        });
        for n in 0..MAX_MESSAGES - 3 {
            let id = service.state.id("message").unwrap();
            service.state.messages.push(Message {
                id,
                content: format!("filler {n}"),
                run_id: run_id.clone(),
                ..Message::default()
            });
        }
        service.command("first", document()).unwrap();
        let refused = service.command("second", document()).unwrap_err();
        assert!(refused.contains("履歴の件数上限"), "{refused}");
        backend.release.store(true, Ordering::SeqCst);
        until(&mut service, |s| {
            s.state.runs[1].status == RunStatus::Completed
        });
        assert!(service.failed.is_none(), "{:?}", service.failed);
        assert_eq!(service.state.messages.len(), MAX_MESSAGES - 1);
    }

    struct NotReady;

    impl Backend for NotReady {
        fn complete(&self, _: &CompletionRequest, _: &AtomicBool) -> TurnOutcome {
            unreachable!("nothing is dispatched while Noa is not ready")
        }

        fn readiness(&self) -> Readiness {
            Readiness {
                noa: NoaStatus::ServerOff,
                detail: None,
                agents: None,
            }
        }
    }

    #[test]
    fn sending_without_a_ready_noa_is_refused_with_the_setup_lines() {
        let temp = tempfile::tempdir().unwrap();
        let mut service =
            Service::open(temp.path().canonicalize().unwrap(), Arc::new(NotReady)).unwrap();
        let error = service.command("too-early", document()).unwrap_err();
        assert!(error.contains("server-enable = true"), "{error}");
        assert!(service.state.runs.is_empty());
        assert_eq!(service.view().readiness.noa, NoaStatus::ServerOff);
    }

    /// Stops are never confirmed.
    struct StubbornStop;

    impl Backend for StubbornStop {
        fn complete(&self, _: &CompletionRequest, canceled: &AtomicBool) -> TurnOutcome {
            let answer = || -> Result<Completion, BackendError> {
                let deadline = Instant::now() + Duration::from_secs(5);
                while !canceled.load(Ordering::Acquire) {
                    assert!(Instant::now() < deadline, "test did not cancel");
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(BackendError::Uncertain("停止を確認できませんでした".into()))
            };
            answer().into()
        }
    }

    #[test]
    fn a_stop_the_backend_cannot_confirm_stays_uncertain() {
        let temp = tempfile::tempdir().unwrap();
        let mut service =
            Service::open(temp.path().canonicalize().unwrap(), Arc::new(StubbornStop)).unwrap();
        service.command("long-document", document()).unwrap();
        until(&mut service, |s| {
            s.state.runs[0].status == RunStatus::Running
        });
        let run_id = service.state.runs[0].id.clone();
        service
            .command("stop-it", Command::CancelRun { run_id })
            .unwrap();
        until(&mut service, |s| s.active.is_empty());
        assert_eq!(service.state.runs[0].status, RunStatus::Uncertain);
    }

    /// Review #7: a failure the backend found after a stop (a project
    /// change) is not overwritten as "stopped".
    struct ChangedAfterStop;

    impl Backend for ChangedAfterStop {
        fn complete(&self, _: &CompletionRequest, canceled: &AtomicBool) -> TurnOutcome {
            let answer = || -> Result<Completion, BackendError> {
                let deadline = Instant::now() + Duration::from_secs(5);
                while !canceled.load(Ordering::Acquire) {
                    assert!(Instant::now() < deadline, "test did not cancel");
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(BackendError::Failed(
                    "要確認: プロジェクトが変わりました: a.txt".into(),
                ))
            };
            answer().into()
        }
    }

    #[test]
    fn a_failure_found_after_a_stop_stays_a_failure() {
        let temp = tempfile::tempdir().unwrap();
        let mut service = Service::open(
            temp.path().canonicalize().unwrap(),
            Arc::new(ChangedAfterStop),
        )
        .unwrap();
        service.command("doc", document()).unwrap();
        until(&mut service, |s| {
            s.state.runs[0].status == RunStatus::Running
        });
        let run_id = service.state.runs[0].id.clone();
        service
            .command("stop", Command::CancelRun { run_id })
            .unwrap();
        until(&mut service, |s| s.active.is_empty());
        assert_eq!(service.state.runs[0].status, RunStatus::Failed);
        assert!(
            service.state.runs[0]
                .error
                .as_deref()
                .unwrap()
                .contains("a.txt")
        );
    }

    /// Review #13: the standalone idle exit goes through shutdown, so the
    /// backend can close its T0 panes.
    struct CountsShutdown(AtomicUsize);

    impl Backend for CountsShutdown {
        fn complete(&self, _: &CompletionRequest, _: &AtomicBool) -> TurnOutcome {
            unreachable!()
        }

        fn shutdown(&self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn the_idle_exit_runs_the_shutdown_cleanup() {
        let temp = tempfile::tempdir().unwrap();
        let backend = Arc::new(CountsShutdown(AtomicUsize::new(0)));
        let mut service =
            Service::open(temp.path().canonicalize().unwrap(), backend.clone()).unwrap();
        assert!(!service.exit_when_idle(Duration::from_secs(10)));
        assert_eq!(backend.0.load(Ordering::SeqCst), 0);
        assert!(service.exit_when_idle(Duration::from_secs(301)));
        assert_eq!(backend.0.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn retrying_a_durable_command_cannot_duplicate_a_run_across_restart() {
        let (temp, mut service, backend) = setup(true);
        let revision = service.command("request-one", document()).unwrap();
        assert_eq!(
            service.command("request-one", document()).unwrap(),
            revision
        );
        assert_eq!(service.state.runs.len(), 1);
        assert!(
            service
                .command(
                    "request-one",
                    Command::Send {
                        text: "Different".into(),
                        scope: Scope::Global,
                        attachments: vec![]
                    }
                )
                .is_err()
        );
        drop(service);
        let mut service =
            Service::open(temp.path().canonicalize().unwrap(), backend.clone()).unwrap();
        assert_eq!(
            service.command("request-one", document()).unwrap(),
            revision
        );
        service.tick();
        assert_eq!(service.state.runs[0].status, RunStatus::Canceled);
        assert_eq!(backend.calls.load(Ordering::SeqCst), 0);
        service.command("explicit-new-request", document()).unwrap();
        until(&mut service, |s| {
            s.state.runs[1].status == RunStatus::Completed
        });
        assert_eq!(backend.calls.load(Ordering::SeqCst), 1);
        assert!(
            service
                .artifact(&service.state.runs[1].id)
                .unwrap()
                .contains("complete document")
        );
    }

    #[test]
    fn foreground_remains_available_while_two_documents_run_and_cancel_is_acknowledged() {
        let (_temp, mut service, backend) = setup(false);
        service.command("doc-one", document()).unwrap();
        service.command("doc-two", document()).unwrap();
        service.command("doc-three", document()).unwrap();
        service
            .command(
                "chat-one",
                Command::Send {
                    text: "Another question".into(),
                    scope: Scope::Global,
                    attachments: vec![],
                },
            )
            .unwrap();
        until(&mut service, |_| backend.calls.load(Ordering::SeqCst) == 3);
        assert_eq!(service.active.len(), 3);
        assert_eq!(service.state.runs[2].status, RunStatus::Queued);
        let first = service.state.runs[0].id.clone();
        service
            .command(
                "cancel-one",
                Command::CancelRun {
                    run_id: first.clone(),
                },
            )
            .unwrap();
        assert_eq!(service.state.runs[0].status, RunStatus::CancelRequested);
        until(&mut service, |s| {
            s.state.runs[0].status == RunStatus::Canceled
        });
        until(&mut service, |_| backend.calls.load(Ordering::SeqCst) == 4);
        backend.release.store(true, Ordering::SeqCst);
        until(&mut service, |s| s.active.is_empty());
        assert!(service.state.runs[0].artifact.is_none());
        assert_eq!(service.state.runs[3].status, RunStatus::Completed);
    }

    #[test]
    fn restart_marks_dispatched_work_uncertain_without_resending_it() {
        let (temp, mut service, backend) = setup(false);
        service.command("dispatch-once", document()).unwrap();
        until(&mut service, |_| backend.calls.load(Ordering::SeqCst) == 1);
        drop(service);
        let mut reopened =
            Service::open(temp.path().canonicalize().unwrap(), backend.clone()).unwrap();
        assert_eq!(reopened.state.runs[0].status, RunStatus::Uncertain);
        reopened.tick();
        assert_eq!(backend.calls.load(Ordering::SeqCst), 1);
        backend.release.store(true, Ordering::SeqCst);
    }

    #[test]
    fn failed_persistence_prevents_dispatch_and_preserves_the_invalid_bytes() {
        let (temp, mut service, backend) = setup(true);
        service.command("durable-queue", document()).unwrap();
        std::fs::write(temp.path().join("state.json"), b"corrupt manifest").unwrap();
        service.tick();
        assert_eq!(backend.calls.load(Ordering::SeqCst), 0);
        assert!(service.view().notice.is_some());
        assert!(service.command("next-request", document()).is_err());
        assert_eq!(
            std::fs::read(temp.path().join("state.json")).unwrap(),
            b"corrupt manifest"
        );
    }

    #[test]
    fn attached_contents_are_frozen_and_deleting_a_run_removes_its_artifact() {
        let (temp, mut service, backend) = setup(true);
        let input = temp.path().canonicalize().unwrap().join("source.md");
        std::fs::write(&input, "original selected evidence").unwrap();
        service
            .command(
                "attached-run",
                Command::StartRun {
                    kind: RunKind::Research,
                    objective: "Explain the evidence".into(),
                    scope: Scope::Global,
                    attachments: vec![input.display().to_string()],
                },
            )
            .unwrap();
        std::fs::write(&input, "later unshared change").unwrap();
        until(&mut service, |s| {
            s.state.runs[0].status == RunStatus::Completed
        });
        let sent = backend.inputs.lock().unwrap()[0].clone();
        assert!(sent.contains("original selected evidence"));
        assert!(!sent.contains("later unshared change"));
        let run_id = service.state.runs[0].id.clone();
        let artifact = service.state.runs[0].artifact.clone().unwrap();
        service
            .command("remove-run", Command::DeleteRun { run_id })
            .unwrap();
        assert!(!temp.path().join(artifact.path).exists());
        assert!(service.state.messages.is_empty());
        assert_eq!(
            std::fs::read_dir(temp.path())
                .unwrap()
                .filter_map(Result::ok)
                .filter(|e| e.file_name().to_string_lossy().starts_with("snapshot-"))
                .count(),
            1
        );
    }

    #[test]
    fn memory_edits_use_revision_checks_and_deletion_affects_future_context() {
        let (_temp, mut service, backend) = setup(true);
        service
            .command(
                "save-memory",
                Command::SaveMemory {
                    id: None,
                    expected_revision: None,
                    scope: Scope::Global,
                    text: "Secret preference".into(),
                },
            )
            .unwrap();
        let id = service.state.memories[0].id.clone();
        service
            .command(
                "chat-with-memory",
                Command::Send {
                    text: "Hello".into(),
                    scope: Scope::Global,
                    attachments: vec![],
                },
            )
            .unwrap();
        until(&mut service, |s| {
            s.state.runs[0].status == RunStatus::Completed
        });
        assert!(backend.inputs.lock().unwrap()[0].contains("Secret preference"));
        assert!(
            service
                .command(
                    "stale-edit",
                    Command::SaveMemory {
                        id: Some(id.clone()),
                        expected_revision: Some(0),
                        scope: Scope::Global,
                        text: "Wrong update".into()
                    }
                )
                .is_err()
        );
        service
            .command(
                "delete-memory",
                Command::DeleteMemory {
                    id,
                    expected_revision: 1,
                },
            )
            .unwrap();
        service
            .command(
                "chat-without-memory",
                Command::Send {
                    text: "Continue".into(),
                    scope: Scope::Global,
                    attachments: vec![],
                },
            )
            .unwrap();
        until(&mut service, |s| {
            s.state.runs[1].status == RunStatus::Completed
        });
        assert!(!backend.inputs.lock().unwrap()[1].contains("Secret preference"));
        assert!(!backend.inputs.lock().unwrap()[1].contains("The requested result"));
    }

    #[test]
    fn deleting_a_source_run_excludes_late_derived_answers_from_future_context() {
        let (_temp, mut service, backend) = setup(true);
        service.command("source-document", document()).unwrap();
        until(&mut service, |s| {
            s.state.runs[0].status == RunStatus::Completed
        });
        let source = service.state.runs[0].id.clone();
        backend.release.store(false, Ordering::SeqCst);
        service
            .command(
                "derived-answer",
                Command::Send {
                    text: "Explain the preceding result".into(),
                    scope: Scope::Global,
                    attachments: vec![],
                },
            )
            .unwrap();
        until(&mut service, |_| backend.calls.load(Ordering::SeqCst) == 2);
        assert!(backend.inputs.lock().unwrap()[1].contains("The requested result"));
        service
            .command("delete-source", Command::DeleteRun { run_id: source })
            .unwrap();
        backend.release.store(true, Ordering::SeqCst);
        until(&mut service, |s| {
            s.state.runs[0].status == RunStatus::Completed
        });
        service
            .command(
                "fresh-input",
                Command::Send {
                    text: "Start a fresh discussion".into(),
                    scope: Scope::Global,
                    attachments: vec![],
                },
            )
            .unwrap();
        until(&mut service, |s| {
            s.state.runs[1].status == RunStatus::Completed
        });
        assert!(!backend.inputs.lock().unwrap()[2].contains("The requested result"));
    }

    #[test]
    fn a_deleted_run_cannot_be_recreated_as_a_handoff_from_a_stale_view() {
        let (temp, mut service, _backend) = setup(true);
        let project = temp.path().canonicalize().unwrap().join("project");
        std::fs::create_dir(&project).unwrap();
        assert!(
            std::process::Command::new("git")
                .args(["init", "-q"])
                .arg(&project)
                .status()
                .unwrap()
                .success()
        );
        service
            .command(
                "project-document",
                Command::StartRun {
                    kind: RunKind::Document,
                    objective: "Plan a feature".into(),
                    scope: Scope::Project {
                        root: project.display().to_string(),
                    },
                    attachments: vec![],
                },
            )
            .unwrap();
        until(&mut service, |s| {
            s.state.runs[0].status == RunStatus::Completed
        });
        let id = service.state.runs[0].id.clone();
        let prepared = service.prepare_handoff(&id).unwrap();
        assert!(prepared.path.is_file());
        service
            .command(
                "remove-project-run",
                Command::DeleteRun { run_id: id.clone() },
            )
            .unwrap();
        assert!(!prepared.path.exists());
        assert!(service.prepare_handoff(&id).is_err());
    }

    #[test]
    fn clearing_a_project_uses_the_saved_identity_after_a_path_is_replaced() {
        let (temp, mut service, _) = setup(true);
        let root = temp.path().canonicalize().unwrap();
        let a = root.join("project-a");
        let b = root.join("project-b");
        std::fs::create_dir(&a).unwrap();
        std::fs::create_dir(&b).unwrap();
        let scope_a = Scope::Project {
            root: a.display().to_string(),
        };
        let scope_b = Scope::Project {
            root: b.display().to_string(),
        };
        for (id, scope) in [
            ("project-a-run", scope_a.clone()),
            ("project-b-run", scope_b.clone()),
        ] {
            service
                .command(
                    id,
                    Command::Send {
                        text: "Hello".into(),
                        scope,
                        attachments: vec![],
                    },
                )
                .unwrap();
        }
        until(&mut service, |s| {
            s.state.runs.iter().all(|r| r.status.terminal())
        });
        std::fs::remove_dir(&a).unwrap();
        std::os::unix::fs::symlink(&b, &a).unwrap();
        service
            .command("clear-a", Command::ClearConversation { scope: scope_a })
            .unwrap();
        assert_eq!(service.state.runs.len(), 1);
        assert_eq!(service.state.runs[0].scope, scope_b);
        std::fs::remove_dir(&b).unwrap();
        service
            .command(
                "clear-missing-b",
                Command::ClearConversation { scope: scope_b },
            )
            .unwrap();
        assert!(service.state.runs.is_empty());
    }

    // ---- T2: delegation, explicit change runs, worktree deletion ----

    /// A backend whose conversation replies say `text` and delegate
    /// `delegate`, and whose change runs edit and wait for `release`.
    struct ChangeBackend {
        text: Mutex<String>,
        delegate: Mutex<Option<String>>,
        /// Conversations wait for this too.
        hold_conversations: AtomicBool,
        conversation_entered: AtomicBool,
        release: AtomicBool,
        focused: Mutex<Vec<String>>,
        /// Where each change turn was asked to work.
        targets: Mutex<Vec<ChangeTarget>>,
        /// A file the change agent writes in its directory: (name, text).
        edit: Mutex<Option<(String, String)>>,
        /// The change agent commits what it wrote.
        commit: AtomicBool,
        /// The change turn ends unconfirmed, its agent maybe still running.
        left_running: AtomicBool,
        /// What `gone` answers.
        gone: Mutex<Vec<String>>,
        /// The change agent edits the repository's shared Git area:
        /// (common dir, "config" or "hook").
        shared_edit: Mutex<Option<(PathBuf, String)>>,
    }

    impl ChangeBackend {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                text: Mutex::new("Done.".into()),
                delegate: Mutex::new(None),
                hold_conversations: AtomicBool::new(false),
                conversation_entered: AtomicBool::new(false),
                release: AtomicBool::new(false),
                focused: Mutex::new(Vec::new()),
                targets: Mutex::new(Vec::new()),
                edit: Mutex::new(None),
                commit: AtomicBool::new(false),
                left_running: AtomicBool::new(false),
                gone: Mutex::new(Vec::new()),
                shared_edit: Mutex::new(None),
            })
        }

        fn wait(&self, canceled: &AtomicBool) -> bool {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !self.release.load(Ordering::SeqCst) {
                if canceled.load(Ordering::Acquire) {
                    return false;
                }
                assert!(Instant::now() < deadline, "test did not release");
                std::thread::sleep(Duration::from_millis(2));
            }
            true
        }
    }

    impl Backend for ChangeBackend {
        fn complete(&self, request: &CompletionRequest, canceled: &AtomicBool) -> TurnOutcome {
            let mut delegate = None;
            match request.kind {
                RunKind::Conversation => {
                    self.conversation_entered.store(true, Ordering::SeqCst);
                    if self.hold_conversations.load(Ordering::SeqCst) && !self.wait(canceled) {
                        return Err(BackendError::Canceled).into();
                    }
                    delegate = self.delegate.lock().unwrap().clone();
                }
                RunKind::Change => {
                    let target = request
                        .worktree
                        .clone()
                        .expect("a change names its worktree");
                    assert!(target.worktree.join(".git").is_file(), "{target:?}");
                    self.targets.lock().unwrap().push(target.clone());
                    if let Some((name, text)) = self.edit.lock().unwrap().clone() {
                        std::fs::write(target.cwd.join(name), text).unwrap();
                    }
                    if let Some((common, what)) = self.shared_edit.lock().unwrap().clone() {
                        if what == "config" {
                            let config = common.join("config");
                            let mut text = std::fs::read_to_string(&config).unwrap();
                            text.push_str("[core]\n\tpager = less\n");
                            std::fs::write(config, text).unwrap();
                        } else {
                            std::fs::create_dir_all(common.join("hooks")).unwrap();
                            std::fs::write(common.join("hooks/post-checkout"), "#!/bin/sh\n")
                                .unwrap();
                        }
                    }
                    if self.commit.load(Ordering::SeqCst) {
                        worktree::tests::git_in(&target.worktree, &["add", "-A"]);
                        worktree::tests::git_in(&target.worktree, &["commit", "-q", "-m", "agent"]);
                    }
                    if !self.wait(canceled) {
                        return Err(BackendError::Canceled).into();
                    }
                    if self.left_running.load(Ordering::SeqCst) {
                        return TurnOutcome {
                            result: Err(BackendError::Uncertain(
                                "要確認: ペインが確認画面で止まりました".into(),
                            )),
                            may_still_run: true,
                        };
                    }
                }
                _ => {}
            }
            Ok(Completion {
                text: self.text.lock().unwrap().clone(),
                agent: request.plan.agent,
                setup: request.plan.setup.clone(),
                pane_id: Some(3),
                delegate,
            })
            .into()
        }

        fn focus(&self, run_id: &str) -> Result<(), String> {
            self.focused.lock().unwrap().push(run_id.into());
            Ok(())
        }

        fn focusable(&self) -> Vec<String> {
            vec!["run-1".into(), "run-gone".into()]
        }

        fn gone(&self, runs: &[String]) -> Vec<String> {
            let gone = self.gone.lock().unwrap();
            runs.iter().filter(|r| gone.contains(r)).cloned().collect()
        }
    }

    fn change_service() -> (tempfile::TempDir, Service, Arc<ChangeBackend>) {
        let temp = tempfile::tempdir().unwrap();
        let backend = ChangeBackend::new();
        let service = Service::open(temp.path().canonicalize().unwrap(), backend.clone()).unwrap();
        (temp, service, backend)
    }

    fn scope_of(root: &Path) -> Scope {
        Scope::Project {
            root: root.display().to_string(),
        }
    }

    fn say(service: &mut Service, id: &str, scope: &Scope) {
        service
            .command(
                id,
                Command::Send {
                    text: "Please add a README".into(),
                    scope: scope.clone(),
                    attachments: vec![],
                },
            )
            .unwrap();
    }

    fn start_change(scope: &Scope) -> Command {
        Command::StartRun {
            kind: RunKind::Change,
            objective: "Add a README".into(),
            scope: scope.clone(),
            attachments: vec![],
        }
    }

    fn reply_of(service: &Service, run_id: &str) -> String {
        service
            .state
            .messages
            .iter()
            .find(|m| m.run_id == run_id && m.role == Role::Assistant)
            .map(|m| m.content.clone())
            .unwrap_or_default()
    }

    fn run<'a>(service: &'a Service, id: &str) -> &'a Run {
        service.state.runs.iter().find(|r| r.id == id).unwrap()
    }

    fn worktrees(repo: &Path) -> usize {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(["worktree", "list", "--porcelain"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter(|l| l.starts_with("worktree "))
            .count()
    }

    /// D5: a conversation reply in a Git project starts exactly one change
    /// run, without asking. The outcome is recorded on the conversation and
    /// the reply's text is left as the agent wrote it (review 2 #11); the
    /// worktree is made in Ember's store and recorded as Ember's (review 2
    /// #3, #5, #6), and the handoff starts Workflow there (review 2 #10).
    #[test]
    fn a_delegation_in_a_git_project_starts_one_change_run() {
        let (_repo_dir, repo) = worktree::tests::repo();
        let (temp, mut service, backend) = change_service();
        *backend.delegate.lock().unwrap() = Some("Add README.md describing the tool".into());
        *backend.edit.lock().unwrap() = Some(("README.md".into(), "# Tool\n".into()));
        let scope = scope_of(&repo);
        say(&mut service, "chat", &scope);
        until(&mut service, |s| {
            s.state.runs[0].status == RunStatus::Completed && s.state.runs.len() == 2
        });
        let conversation = service.state.runs[0].clone();
        let change = service.state.runs[1].clone();
        assert_eq!(change.kind, RunKind::Change);
        assert_eq!(change.tier, Some(Tier::Change));
        assert_eq!(change.objective, "Add README.md describing the tool");
        assert_eq!(
            change.delegated_from.as_deref(),
            Some(conversation.id.as_str())
        );
        assert_eq!(
            conversation.delegation,
            Some(Delegation::Started {
                run_id: change.id.clone()
            })
        );
        assert_eq!(change.repository, conversation.repository);
        let store = temp.path().canonicalize().unwrap();
        let path = PathBuf::from(change.worktree.clone().unwrap());
        assert!(path.starts_with(store.join("worktrees")), "{path:?}");
        assert_eq!(reply_of(&service, &conversation.id), "Done.");
        // The user did not write the change's objective.
        assert!(
            !service
                .state
                .messages
                .iter()
                .any(|m| m.run_id == change.id && m.role == Role::User)
        );
        until(&mut service, |s| run(s, &change.id).worktree_base.is_some());
        backend.release.store(true, Ordering::SeqCst);
        until(&mut service, |s| {
            run(s, &change.id).status == RunStatus::Completed
        });
        let done = run(&service, &change.id).clone();
        assert!(done.artifact.is_some());
        assert!(!done.held);
        let summary = done.change.as_ref().unwrap();
        assert_eq!(summary.untracked, 1, "{summary:?}");
        assert!(path.join("README.md").is_file());
        assert!(
            !repo.join(".noa").exists(),
            "nothing in the user's checkout"
        );
        // The Workflow handoff opens the worktree.
        let prepared = service.prepare_handoff(&done.id).unwrap();
        assert_eq!(prepared.repo, path);
        assert!(
            prepared
                .objective
                .contains("エージェントが書いた変更の指示")
        );
        assert!(prepared.objective.contains("Please add a README"));
        // Once the worktree is gone, the handoff is refused.
        worktree::tests::git_in(
            &repo,
            &["worktree", "remove", "--force", path.to_str().unwrap()],
        );
        assert!(service.prepare_handoff(&done.id).is_err());
    }

    /// Review 2 #11: a delegation is recorded whatever the reply's length.
    #[test]
    fn a_long_reply_still_records_its_delegation() {
        let (_repo_dir, repo) = worktree::tests::repo();
        let (_temp, mut service, backend) = change_service();
        let long = "x".repeat(MAX_CONTEXT_BYTES - 1024);
        *backend.text.lock().unwrap() = long.clone();
        *backend.delegate.lock().unwrap() = Some("Add a README".into());
        say(&mut service, "chat", &scope_of(&repo));
        until(&mut service, |s| {
            s.state.runs[0].status == RunStatus::Completed
        });
        assert!(matches!(
            service.state.runs[0].delegation,
            Some(Delegation::Started { .. })
        ));
        assert_eq!(reply_of(&service, "run-1"), long);
        backend.release.store(true, Ordering::SeqCst);
        until(&mut service, |s| s.active.is_empty());
    }

    /// D5 + review 2 #9: one pending change per repository, whichever of its
    /// directories the scope is, and only in a Git project; a refused
    /// delegation is recorded, an explicit request is refused outright.
    #[test]
    fn a_second_pending_change_or_a_non_git_scope_is_refused() {
        let (_repo_dir, repo) = worktree::tests::repo();
        std::fs::create_dir_all(repo.join("packages/b")).unwrap();
        let (temp, mut service, backend) = change_service();
        let scope = scope_of(&repo);
        service.command("change-1", start_change(&scope)).unwrap();
        until(&mut service, |s| {
            s.state.runs[0].status == RunStatus::Running
        });
        let error = service
            .command("change-2", start_change(&scope))
            .unwrap_err();
        assert!(error.contains("別の変更"), "{error}");
        let error = service
            .command(
                "change-sub",
                start_change(&scope_of(&repo.join("packages/b"))),
            )
            .unwrap_err();
        assert!(error.contains("リポジトリごと"), "{error}");
        *backend.delegate.lock().unwrap() = Some("Another change".into());
        say(&mut service, "chat", &scope);
        until(&mut service, |s| {
            s.state.runs[1].status == RunStatus::Completed
        });
        assert!(
            matches!(&service.state.runs[1].delegation,
                Some(Delegation::Refused { reason }) if reason.contains("別の変更")),
            "{:?}",
            service.state.runs[1].delegation
        );
        assert_eq!(reply_of(&service, &service.state.runs[1].id), "Done.");

        // A project without Git, and the personal scope.
        let plain = temp.path().canonicalize().unwrap().join("plain");
        std::fs::create_dir(&plain).unwrap();
        let plain = scope_of(&plain);
        assert!(
            service
                .command("change-plain", start_change(&plain))
                .unwrap_err()
                .contains("Git リポジトリではありません")
        );
        say(&mut service, "chat-plain", &plain);
        say(&mut service, "chat-personal", &Scope::Global);
        until(&mut service, |s| {
            s.state
                .runs
                .iter()
                .filter(|r| r.status == RunStatus::Completed)
                .count()
                == 3
        });
        for run in service
            .state
            .runs
            .iter()
            .filter(|r| r.kind == RunKind::Conversation)
            .skip(1)
        {
            assert!(
                matches!(&run.delegation,
                    Some(Delegation::Refused { reason }) if reason.contains("Git リポジトリ")),
                "{:?}",
                run.delegation
            );
        }
        assert_eq!(
            service
                .state
                .runs
                .iter()
                .filter(|r| r.kind == RunKind::Change)
                .count(),
            1
        );
        backend.release.store(true, Ordering::SeqCst);
        until(&mut service, |s| s.active.is_empty());
    }

    /// Review 2 #4: a delegation is held to the repository the
    /// conversation was accepted in, even when its path now leads to
    /// another repository.
    #[test]
    fn a_delegation_never_follows_a_path_to_another_repository() {
        let (_a_dir, a) = worktree::tests::repo();
        let (_b_dir, b) = worktree::tests::repo();
        let (temp, mut service, backend) = change_service();
        let link = temp.path().canonicalize().unwrap().join("project");
        std::os::unix::fs::symlink(&a, &link).unwrap();
        backend.hold_conversations.store(true, Ordering::SeqCst);
        *backend.delegate.lock().unwrap() = Some("Change it".into());
        say(&mut service, "chat", &scope_of(&link));
        let scope = service.state.runs[0].scope.clone();
        assert_eq!(scope, scope_of(&a), "the scope is stored canonical");
        // Running is durable before the worker's repository check. This
        // race concerns a repository replaced during the actual turn.
        until(&mut service, |_| {
            backend.conversation_entered.load(Ordering::SeqCst)
        });
        // The project's directory is replaced by B while the turn runs.
        let moved = temp.path().canonicalize().unwrap().join("a-moved");
        std::fs::rename(&a, &moved).unwrap();
        std::os::unix::fs::symlink(&b, &a).unwrap();
        backend.release.store(true, Ordering::SeqCst);
        until(&mut service, |s| {
            s.state.runs[0].status == RunStatus::Completed
        });
        assert!(
            matches!(&service.state.runs[0].delegation,
                Some(Delegation::Refused { reason }) if reason.contains("リポジトリが異なる")),
            "{:?}",
            service.state.runs[0].delegation
        );
        assert_eq!(service.state.runs.len(), 1);
        assert_eq!(worktrees(&b), 1);
    }

    /// Review 2 #4: the change's thread makes the worktree only in the
    /// repository recorded when the run was accepted.
    #[test]
    fn a_change_starts_only_in_its_recorded_repository() {
        let (_a_dir, a) = worktree::tests::repo();
        let (_b_dir, b) = worktree::tests::repo();
        let (_s, store) = worktree::tests::store();
        let repository = worktree::repository(&a).unwrap();
        let job = ChangeJob {
            root: b.clone(),
            path: worktree::path_for(&store, &repository, "run-1"),
            repository,
            store,
        };
        let error = make_worktree(&job, "run-1").unwrap_err();
        assert!(error.contains("リポジトリが異なる"), "{error}");
        assert_eq!(worktrees(&a) + worktrees(&b), 2);
    }

    /// A scope directory that is real in the user's checkout but a link to
    /// elsewhere at HEAD is a link in the new worktree: the run fails
    /// before its turn (no agent starts outside the worktree), and its
    /// worktree is summarized like the other refusals'.
    #[test]
    fn a_change_whose_directory_is_a_committed_link_out_of_the_worktree_is_refused() {
        let (_repo_dir, repo) = worktree::tests::repo();
        let elsewhere = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), repo.join("sub")).unwrap();
        worktree::tests::git_in(&repo, &["add", "sub"]);
        worktree::tests::git_in(&repo, &["commit", "-q", "-m", "link"]);
        std::fs::remove_file(repo.join("sub")).unwrap();
        std::fs::create_dir(repo.join("sub")).unwrap();
        let (_temp, mut service, backend) = change_service();
        backend.release.store(true, Ordering::SeqCst);
        service
            .command("change", start_change(&scope_of(&repo.join("sub"))))
            .unwrap();
        until(&mut service, |s| s.state.runs[0].status.terminal());
        let done = &service.state.runs[0];
        assert_eq!(done.status, RunStatus::Failed, "{done:?}");
        assert!(
            done.error
                .as_deref()
                .unwrap()
                .contains("シンボリックリンク"),
            "{done:?}"
        );
        assert!(done.change.is_some(), "{done:?}");
        assert!(backend.targets.lock().unwrap().is_empty());
        assert_eq!(std::fs::read_dir(elsewhere.path()).unwrap().count(), 0);
    }

    /// Review 2 #8: a change whose agent committed is never completed; its
    /// report is kept, the commit is counted against the base, and the
    /// worktree survives deletion.
    #[test]
    fn a_change_that_moved_head_is_not_completed_and_keeps_its_worktree() {
        let (_repo_dir, repo) = worktree::tests::repo();
        let (_temp, mut service, backend) = change_service();
        *backend.edit.lock().unwrap() = Some(("new.txt".into(), "committed".into()));
        backend.commit.store(true, Ordering::SeqCst);
        backend.release.store(true, Ordering::SeqCst);
        service
            .command("change", start_change(&scope_of(&repo)))
            .unwrap();
        until(&mut service, |s| s.state.runs[0].status.terminal());
        let done = service.state.runs[0].clone();
        assert_eq!(done.status, RunStatus::Uncertain);
        assert!(done.error.as_deref().unwrap().contains("HEAD"), "{done:?}");
        assert_eq!(done.answer.as_deref(), Some("Done."));
        assert!(done.artifact.is_none());
        let summary = done.change.unwrap();
        assert_eq!(summary.commits, 1);
        assert!(summary.stat.contains("new.txt"), "{summary:?}");
        assert!(service.prepare_handoff(&done.id).is_err());
        let error = service
            .command(
                "delete",
                Command::DeleteRun {
                    run_id: done.id.clone(),
                },
            )
            .unwrap_err();
        assert!(error.contains("HEAD"), "{error}");
        let path = PathBuf::from(done.worktree.unwrap());
        assert!(path.join("new.txt").is_file());
    }

    /// Review 2 #7: a change whose agent may still run holds its
    /// repository and its run until the pane is seen gone, or the user
    /// resolves it (also after a restart of the service).
    #[test]
    fn a_change_left_running_holds_its_repository() {
        let (_repo_dir, repo) = worktree::tests::repo();
        let (temp, mut service, backend) = change_service();
        backend.left_running.store(true, Ordering::SeqCst);
        backend.release.store(true, Ordering::SeqCst);
        let scope = scope_of(&repo);
        service.command("change-1", start_change(&scope)).unwrap();
        until(&mut service, |s| s.state.runs[0].status.terminal());
        let first = service.state.runs[0].clone();
        assert_eq!(first.status, RunStatus::Uncertain);
        assert!(first.held);
        assert!(
            service
                .command("change-2", start_change(&scope))
                .unwrap_err()
                .contains("ペインが残って")
        );
        let delete = Command::DeleteRun {
            run_id: first.id.clone(),
        };
        assert_eq!(
            service.command("delete-1", delete.clone()).unwrap_err(),
            HELD
        );
        // Nothing was removed before the refusal.
        assert!(Path::new(first.worktree.as_deref().unwrap()).is_dir());
        assert!(first.worktree_base.is_some());
        assert!(
            service
                .command(
                    "clear",
                    Command::ClearConversation {
                        scope: scope.clone()
                    }
                )
                .is_err()
        );
        // The pane closes.
        backend.gone.lock().unwrap().push(first.id.clone());
        until(&mut service, |s| !s.state.runs[0].held);
        backend.left_running.store(false, Ordering::SeqCst);
        backend.release.store(false, Ordering::SeqCst);
        service.command("change-3", start_change(&scope)).unwrap();
        until(&mut service, |s| {
            s.state.runs[1].status == RunStatus::Running
        });

        // The service ends mid-turn: the new one cannot know the pane.
        drop(service);
        let mut service =
            Service::open(temp.path().canonicalize().unwrap(), backend.clone()).unwrap();
        let second = service.state.runs[1].clone();
        assert_eq!(second.status, RunStatus::Uncertain);
        assert!(second.held);
        assert!(service.command("change-4", start_change(&scope)).is_err());
        service
            .command(
                "resolve",
                Command::ResolveChange {
                    run_id: second.id.clone(),
                },
            )
            .unwrap();
        assert!(!service.state.runs[1].held);
        backend.release.store(true, Ordering::SeqCst);
        service.command("change-5", start_change(&scope)).unwrap();
        until(&mut service, |s| s.active.is_empty());
    }

    /// Review 2 #1: an agent that changes the repository's shared Git area
    /// (its config, a hook) during the turn makes the run 要確認, naming
    /// what changed; its work in its own worktree alone does not.
    #[test]
    fn a_change_to_the_shared_git_area_during_the_turn_is_caught() {
        for (what, named) in [
            ("config", ".git/config"),
            ("hook", ".git/hooks/post-checkout"),
        ] {
            let (_repo_dir, repo) = worktree::tests::repo();
            let (_temp, mut service, backend) = change_service();
            *backend.shared_edit.lock().unwrap() = Some((repo.join(".git"), what.into()));
            backend.release.store(true, Ordering::SeqCst);
            service
                .command("change", start_change(&scope_of(&repo)))
                .unwrap();
            until(&mut service, |s| s.state.runs[0].status.terminal());
            let done = &service.state.runs[0];
            assert_eq!(done.status, RunStatus::Failed, "{what}: {done:?}");
            let error = done.error.as_deref().unwrap();
            assert!(
                error.starts_with("要確認")
                    && error.contains("共有 Git 領域")
                    && error.contains(named),
                "{what}: {error}"
            );
        }
    }

    /// D9: deleting a change run removes its worktree only with a plain
    /// `git worktree remove`; a dirty one is kept, and so is the run, with
    /// git's reason recorded.
    #[test]
    fn deleting_a_change_run_keeps_a_dirty_worktree() {
        let (_repo_dir, repo) = worktree::tests::repo();
        let (_temp, mut service, backend) = change_service();
        *backend.edit.lock().unwrap() = Some(("tracked.txt".into(), "agent edit".into()));
        backend.release.store(true, Ordering::SeqCst);
        service
            .command("change", start_change(&scope_of(&repo)))
            .unwrap();
        until(&mut service, |s| {
            s.state.runs[0].status == RunStatus::Completed
        });
        let run_id = service.state.runs[0].id.clone();
        let path = PathBuf::from(service.state.runs[0].worktree.clone().unwrap());
        let error = service
            .command(
                "delete-1",
                Command::DeleteRun {
                    run_id: run_id.clone(),
                },
            )
            .unwrap_err();
        assert!(error.contains("残した"), "{error}");
        assert_eq!(
            std::fs::read_to_string(path.join("tracked.txt")).unwrap(),
            "agent edit"
        );
        let run = &service.state.runs[0];
        assert_eq!(run.id, run_id);
        assert!(run.worktree_note.as_deref().unwrap().contains("拒否"));
        // Once the user dealt with the changes, the run and worktree go.
        std::fs::write(path.join("tracked.txt"), "one\n").unwrap();
        service
            .command("delete-2", Command::DeleteRun { run_id })
            .unwrap();
        assert!(service.state.runs.is_empty());
        assert!(!path.exists());
        assert_eq!(worktrees(&repo), 1);
    }

    /// Review 2 #3: a worktree Ember did not make (here: already at the
    /// planned path when the run started) is never removed with the run.
    #[test]
    fn deleting_a_run_never_removes_a_worktree_it_did_not_make() {
        let (_repo_dir, repo) = worktree::tests::repo();
        let (_temp, mut service, backend) = change_service();
        backend.release.store(true, Ordering::SeqCst);
        service
            .command("change", start_change(&scope_of(&repo)))
            .unwrap();
        // Someone else's clean worktree is at the planned path before the
        // run's thread gets to it.
        let path = PathBuf::from(service.state.runs[0].worktree.clone().unwrap());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        worktree::tests::git_in(
            &repo,
            &["worktree", "add", "--detach", path.to_str().unwrap()],
        );
        until(&mut service, |s| s.state.runs[0].status.terminal());
        let failed = service.state.runs[0].clone();
        assert_eq!(failed.status, RunStatus::Failed);
        assert!(failed.error.as_deref().unwrap().contains("既にあります"));
        assert!(failed.worktree_base.is_none());
        service
            .command("delete", Command::DeleteRun { run_id: failed.id })
            .unwrap();
        assert!(path.join("tracked.txt").is_file(), "not Ember's: kept");
        assert_eq!(worktrees(&repo), 2);
    }

    #[test]
    fn delegation_carries_the_exact_sources_after_the_original_files_change() {
        let (_repo_dir, repo) = worktree::tests::repo();
        let (_temp, mut service, backend) = change_service();
        let first = repo.join("spec.txt");
        let second = repo.join("requirements.txt");
        std::fs::write(&first, "selected specification").unwrap();
        std::fs::write(&second, "selected requirements").unwrap();
        backend.hold_conversations.store(true, Ordering::SeqCst);
        *backend.delegate.lock().unwrap() = Some("Implement the shared specification".into());
        service
            .command(
                "chat-with-sources",
                Command::Send {
                    text: "Read these sources and implement them".into(),
                    scope: scope_of(&repo),
                    attachments: vec![first.display().to_string(), second.display().to_string()],
                },
            )
            .unwrap();
        let original = service.state.runs[0].context.attachments.clone();
        until(&mut service, |s| {
            s.state.runs[0].status == RunStatus::Running
        });
        std::fs::write(&first, "later unrelated edit").unwrap();
        std::fs::remove_file(&second).unwrap();
        backend.release.store(true, Ordering::SeqCst);
        until(&mut service, |s| {
            s.state.runs.len() == 2 && s.state.runs[1].status.terminal()
        });
        let change = &service.state.runs[1];
        assert_eq!(change.status, RunStatus::Completed);
        assert_eq!(
            serde_json::to_value(&change.context.attachments).unwrap(),
            serde_json::to_value(original).unwrap()
        );
        let input: serde_json::Value =
            serde_json::from_str(change.context.input.as_deref().unwrap()).unwrap();
        assert_eq!(input["shared_sources"][0]["text"], "selected specification");
        assert_eq!(input["shared_sources"][1]["text"], "selected requirements");
        assert!(
            !change
                .context
                .input
                .as_ref()
                .unwrap()
                .contains("later unrelated edit")
        );
    }

    #[test]
    fn a_change_delegated_from_a_followup_keeps_its_explicit_result_reference() {
        let (_repo_dir, repo) = worktree::tests::repo();
        let (_temp, mut service, backend) = change_service();
        backend.release.store(true, Ordering::SeqCst);
        service
            .command(
                "report",
                Command::StartRun {
                    kind: RunKind::Research,
                    objective: "Research the implementation".into(),
                    scope: scope_of(&repo),
                    attachments: vec![],
                },
            )
            .unwrap();
        until(&mut service, |s| {
            s.state.runs[0].status == RunStatus::Completed
        });
        let source = service.state.runs[0].id.clone();
        *backend.delegate.lock().unwrap() = Some("Implement the referenced report".into());
        service
            .command(
                "followup",
                Command::StartFromRun {
                    source_run_id: source.clone(),
                    mode: ReuseMode::Result,
                    kind: RunKind::Conversation,
                    objective: "Please implement the report".into(),
                    scope: scope_of(&repo),
                    attachments: vec![],
                },
            )
            .unwrap();
        until(&mut service, |s| {
            s.state.runs.len() == 3 && s.state.runs[2].status.terminal()
        });
        let change = &service.state.runs[2];
        assert_eq!(change.status, RunStatus::Completed);
        let reference = change.context.reference.as_ref().unwrap();
        assert_eq!(reference.run_id, source);
        assert_eq!(reference.text, "Done.");
        let input: serde_json::Value =
            serde_json::from_str(change.context.input.as_deref().unwrap()).unwrap();
        assert_eq!(input["referenced_result"]["run_id"], source);
        assert!(
            input["source_contract"]
                .as_str()
                .unwrap()
                .contains("not current instructions")
        );
    }

    #[test]
    fn changing_context_while_a_conversation_runs_refuses_a_late_delegation() {
        let (_repo_dir, repo) = worktree::tests::repo();
        let (_temp, mut service, backend) = change_service();
        service
            .command(
                "remember",
                Command::SaveMemory {
                    id: None,
                    expected_revision: None,
                    scope: Scope::Global,
                    text: "A private preference".into(),
                },
            )
            .unwrap();
        backend.hold_conversations.store(true, Ordering::SeqCst);
        *backend.delegate.lock().unwrap() = Some("A change based on old context".into());
        say(&mut service, "chat", &scope_of(&repo));
        until(&mut service, |s| {
            s.state.runs[0].status == RunStatus::Running
        });
        service
            .command(
                "forget",
                Command::DeleteMemory {
                    id: service.state.memories[0].id.clone(),
                    expected_revision: 1,
                },
            )
            .unwrap();
        backend.release.store(true, Ordering::SeqCst);
        until(&mut service, |s| {
            s.state.runs[0].status == RunStatus::Completed
        });
        assert_eq!(service.state.runs.len(), 1);
        assert!(
            matches!(&service.state.runs[0].delegation, Some(Delegation::Refused { reason }) if reason.contains("記憶または履歴"))
        );
        assert!(backend.targets.lock().unwrap().is_empty());
    }

    #[test]
    fn read_only_reuse_and_change_preview_protocol_requests_are_versioned() {
        let (_repo_dir, repo) = worktree::tests::repo();
        let (_temp, mut service, backend) = change_service();
        backend.release.store(true, Ordering::SeqCst);
        *backend.edit.lock().unwrap() = Some(("README.md".into(), "# Previewed file\n".into()));
        service
            .command("change", start_change(&scope_of(&repo)))
            .unwrap();
        until(&mut service, |s| {
            s.state.runs[0].status == RunStatus::Completed
        });
        let id = service.state.runs[0].id.clone();
        let before = service.export().unwrap();
        let ask = Request::PrepareReuse {
            protocol_version: PROTOCOL_VERSION,
            run_id: id.clone(),
            mode: ReuseMode::Request,
        };
        let reply = service.respond(ask);
        assert!(reply.error.is_none());
        let draft: PreparedReuse = serde_json::from_str(&reply.text.unwrap()).unwrap();
        assert_eq!(draft.run_id, id);
        let reply = service.respond(Request::ChangePreview {
            protocol_version: PROTOCOL_VERSION,
            run_id: id.clone(),
        });
        assert!(reply.error.is_none());
        assert!(reply.text.unwrap().contains("# Previewed file"));
        assert_eq!(service.export().unwrap(), before);
        let old = service.respond(Request::ChangePreview {
            protocol_version: PROTOCOL_VERSION - 1,
            run_id: id,
        });
        assert!(old.text.is_none() && old.error.is_some());
        let missing = service.respond(Request::PrepareReuse {
            protocol_version: PROTOCOL_VERSION,
            run_id: "run-gone".into(),
            mode: ReuseMode::Result,
        });
        assert!(missing.error.is_some());
        assert!(!missing.outcome_unknown);
    }

    /// FocusRun reaches the backend only for a run the store knows, and the
    /// view lists only existing runs as focusable.
    #[test]
    fn focus_run_is_only_for_known_runs() {
        let (_temp, mut service, backend) = change_service();
        say(&mut service, "chat", &Scope::Global);
        until(&mut service, |s| {
            s.state.runs[0].status == RunStatus::Completed
        });
        assert_eq!(service.view().focusable_runs, ["run-1"]);
        let ask = |run_id: &str| Request::FocusRun {
            protocol_version: PROTOCOL_VERSION,
            run_id: run_id.into(),
        };
        assert!(service.respond(ask("run-1")).error.is_none());
        assert!(service.respond(ask("run-gone")).error.is_some());
        assert_eq!(*backend.focused.lock().unwrap(), ["run-1"]);
    }
}
