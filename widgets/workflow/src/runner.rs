//! UI-independent live workflow controller. The model is committed before
//! adapter effects are dispatched; reopening observes receipts instead of
//! replaying a previous spawn or publication.

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::adapters::{Adapters, BoardCleanup, Observation, fs, git};
use crate::command::{
    CommandError, CommandErrorCode, CommandReceipt, CommandRequest, CommandStatus,
    MAX_COMMAND_RECEIPTS,
};
use crate::engine::{Effect, Engine, Input};
use crate::model::{AgentPreset, NodeKind, NodeState, Run, SCHEMA_VERSION, WorkflowDefinition};
use crate::planning::Planning;
use crate::store::{Store, StoredWorkflow};

// A timed-out socket caller releases its connection slot, but its command
// remains queued. Bound the runner queue independently of the transport.
const MAX_PENDING_COMMANDS: usize = 16;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Connection {
    Connecting,
    Connected,
    Disconnected(String),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct View {
    pub repository: PathBuf,
    pub definition: WorkflowDefinition,
    pub version: u64,
    pub run: Option<Run>,
    pub connection: Connection,
    pub notice: Option<String>,
    /// False while another process owns this repository's runner lease.
    pub can_control: bool,
    /// A Tasks handoff observes saved runs until an explicit Start or Resume.
    pub deferred: bool,
    pub presets: Vec<AgentPreset>,
    /// A generated draft never changes the saved definition or starts a run.
    pub planning: Option<Planning>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Intent {
    Save {
        definition: WorkflowDefinition,
        expected_version: u64,
    },
    Start {
        objective: String,
        origin_task: Option<crate::tasks::TaskOrigin>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        definition: Option<WorkflowDefinition>,
    },
    Generate {
        objective: String,
        definition: WorkflowDefinition,
        expected_version: u64,
    },
    CancelPlanning,
    FocusPlanning,
    ReconcilePlanning,
    SavePreset(AgentPreset),
    Pause,
    Resume,
    Cancel,
    Approve {
        node_id: String,
        digest: String,
    },
    Retry {
        node_id: String,
    },
    Repair,
    Reconcile {
        node_id: String,
    },
    Focus {
        node_id: String,
    },
    Answer {
        run_id: String,
        node_id: String,
        attempt: u32,
        request_id: String,
        input_sequence: u64,
        answer: String,
    },
    Refresh,
}

struct Shared {
    commands: mpsc::SyncSender<WorkerCommand>,
    views: Arc<Mutex<Option<View>>>,
    snapshot: Arc<Mutex<Option<View>>>,
    receipts: Arc<Mutex<BTreeMap<String, CommandReceipt>>>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

enum WorkerCommand {
    Act(Intent),
    Submit(
        CommandRequest,
        mpsc::Sender<Result<CommandReceipt, CommandError>>,
    ),
    Detach,
}

fn command_queue_error(error: mpsc::TrySendError<WorkerCommand>) -> CommandError {
    CommandError::new(
        CommandErrorCode::Unavailable,
        match error {
            mpsc::TrySendError::Full(_) => {
                "操作の待ち行列がいっぱいです。この要求は受け付けていません。先の操作の結果を確認してください"
            }
            mpsc::TrySendError::Disconnected(_) => "実行サービスとの接続が終了しました",
        },
    )
}

/// Clones keep the runner alive. After the last clone is dropped the
/// scheduler stops, retaining agent panes and durable receipts for reopen.
#[derive(Clone)]
pub struct Channel(Arc<Shared>);

impl Channel {
    pub fn open(
        repository: PathBuf,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let repository = git::repository(&repository)?;
        let root = data_root(&repository)?;
        Self::open_in(repository, root, wake)
    }

    /// Fill a Tasks handoff without recovering or scheduling an older run.
    pub fn open_deferred(
        repository: PathBuf,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let repository = git::repository(&repository)?;
        let root = data_root(&repository)?;
        Self::open_in_mode(repository, root, true, wake)
    }

    pub fn open_in(
        repository: PathBuf,
        root: PathBuf,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self, String> {
        Self::open_in_mode(repository, root, false, wake)
    }

    fn open_in_mode(
        repository: PathBuf,
        root: PathBuf,
        deferred: bool,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let repository = git::repository(&repository)?;
        fs::plain_dirs(&root)?;
        let root = std::fs::canonicalize(root).map_err(|e| e.to_string())?;
        let lease = fs::Lease::try_acquire(&root.join("runner.lock"))?;
        let store = Store::open(root.clone()).map_err(|e| e.to_string())?;
        let loaded = if lease.is_some() {
            store.load()
        } else {
            store.observe()
        }
        .map_err(|e| e.to_string())?;
        let stored = match loaded {
            Some(stored) => stored,
            None if lease.is_some() => store
                .save(0, &WorkflowDefinition::standard(), None)
                .map_err(|e| e.to_string())?,
            // Another owner may be between taking the runner lease and its
            // first snapshot. This placeholder is never written by observers.
            None => StoredWorkflow {
                schema_version: SCHEMA_VERSION,
                version: 0,
                definition: WorkflowDefinition::standard(),
                run: None,
                command_receipts: BTreeMap::new(),
            },
        };
        let engine = restore_stored(&stored, &repository)?;
        let presets = read_presets(&root)?;
        let board_directory = shared_board_directory(&root, &repository)?;
        let adapters = Adapters::new(repository.clone(), root.join("runs"))?
            .sharing_board_in(board_directory.clone());
        let planning = read_planning(&root, &repository)?;
        let planning_adapters = Adapters::new(repository.clone(), root.join("planning"))?
            .sharing_board_in(board_directory);
        let (commands, receive) = mpsc::sync_channel(MAX_PENDING_COMMANDS);
        let views = Arc::new(Mutex::new(None));
        let snapshot = Arc::new(Mutex::new(None));
        let receipts = Arc::new(Mutex::new(BTreeMap::new()));
        let channel = Self(Arc::new(Shared {
            commands,
            views: Arc::clone(&views),
            snapshot: Arc::clone(&snapshot),
            receipts: Arc::clone(&receipts),
            thread: Mutex::new(None),
        }));
        let mut worker = Worker {
            repository,
            root,
            store,
            stored,
            engine,
            adapters,
            planning,
            planning_adapters,
            planning_suspended: deferred,
            views,
            snapshot,
            receipts,
            wake: Arc::new(wake),
            notice: lease.is_none().then(|| OBSERVER_NOTICE.to_owned()),
            persistence_failed: false,
            lease,
            presets,
            deferred,
        };
        worker.publish();
        let thread = std::thread::Builder::new()
            .name("workflow-runner".into())
            .spawn(move || {
                if worker.lease.is_some() {
                    worker.recover();
                }
                let mut detached = false;
                let mut last_poll = Instant::now();
                loop {
                    match receive.recv_timeout(Duration::from_secs(1)) {
                        Ok(WorkerCommand::Act(intent)) => {
                            if let Err(error) = worker.intent(intent) {
                                worker.notice = Some(error);
                            }
                            worker.publish();
                        }
                        Ok(WorkerCommand::Submit(request, reply)) => {
                            let result = worker.submit(request);
                            if let Err(error) = &result {
                                worker.notice = Some(error.message.clone());
                            }
                            worker.publish();
                            // Losing the caller or its socket does not cancel a
                            // committed command. Its receipt remains queryable.
                            let _ = reply.send(result);
                        }
                        Ok(WorkerCommand::Detach) => detached = true,
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            worker.poll_active();
                            last_poll = Instant::now();
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                    // Several controller clients can keep the command queue
                    // nonempty. Their traffic must not starve worker polling,
                    // timeout reconciliation, or scheduled retry deadlines.
                    if last_poll.elapsed() >= Duration::from_secs(1) {
                        worker.poll_active();
                        last_poll = Instant::now();
                    }
                    if detached && !worker.has_autonomous_work() {
                        break;
                    }
                }
            })
            .map_err(|e| format!("実行スレッドを開始できません: {e}"))?;
        *channel
            .0
            .thread
            .lock()
            .map_err(|_| "実行スレッドの状態を保存できません")? = Some(thread);
        Ok(channel)
    }

    pub fn act(&self, intent: Intent) -> Result<(), String> {
        self.0
            .commands
            .try_send(WorkerCommand::Act(intent))
            .map_err(|error| command_queue_error(error).to_string())
    }

    pub fn poll(&self) -> Option<View> {
        self.0.views.lock().ok()?.take()
    }

    /// The shared controller has several readers. Unlike the native window's
    /// poll, a status request must not consume another client's update.
    pub fn snapshot(&self) -> Option<View> {
        self.0.snapshot.lock().ok()?.clone()
    }

    pub fn receipt(&self, request_id: &str) -> Option<CommandReceipt> {
        self.0.receipts.lock().ok()?.get(request_id).cloned()
    }

    /// Only the ordered runner validates the observed revision and identities.
    /// A timeout while waiting on the returned receiver is an unknown outcome,
    /// not evidence that the request was canceled or never accepted.
    pub fn submit(
        &self,
        request: CommandRequest,
    ) -> Result<mpsc::Receiver<Result<CommandReceipt, CommandError>>, CommandError> {
        request.digest()?;
        let (reply, receive) = mpsc::channel();
        self.0
            .commands
            .try_send(WorkerCommand::Submit(request, reply))
            .map_err(command_queue_error)?;
        Ok(receive)
    }

    /// Called only after the native window closes. The marker is queued
    /// after all its actions, so a last Start/Approve cannot be lost to a
    /// stale UI snapshot. Automatic work continues until human input or
    /// recovery is required; this is not a system daemon.
    pub fn finish_autonomous(self) -> Result<(), String> {
        let _ = self.0.commands.send(WorkerCommand::Detach);
        let thread = self
            .0
            .thread
            .lock()
            .map_err(|_| "実行スレッドの状態を読めません")?
            .take();
        if let Some(thread) = thread {
            thread.join().map_err(|_| {
                "実行スレッドが予期せず終了しました。保存済みの状態から再接続してください"
                    .to_owned()
            })?;
        }
        Ok(())
    }
}

struct Worker {
    repository: PathBuf,
    root: PathBuf,
    store: Store,
    stored: StoredWorkflow,
    engine: Option<Engine>,
    adapters: Adapters,
    planning: Option<Planning>,
    planning_adapters: Adapters,
    /// Handoffs observe an earlier planning job until an explicit action.
    planning_suspended: bool,
    views: Arc<Mutex<Option<View>>>,
    snapshot: Arc<Mutex<Option<View>>>,
    receipts: Arc<Mutex<BTreeMap<String, CommandReceipt>>>,
    wake: Arc<dyn Fn() + Send + Sync>,
    notice: Option<String>,
    persistence_failed: bool,
    lease: Option<fs::Lease>,
    presets: Vec<AgentPreset>,
    deferred: bool,
}

pub(crate) fn data_root(repository: &std::path::Path) -> Result<PathBuf, String> {
    let state = noa_config::session_state_path().ok_or("Noaの保存先が見つかりません")?;
    let data = state
        .parent()
        .ok_or("Noaの保存先が不正です")?
        .join("workflows");
    Ok(data.join(fs::hash(repository.as_os_str().as_encoded_bytes())))
}

pub fn close_unused_boards(repository: &std::path::Path) -> Result<BoardCleanup, String> {
    let repository = git::repository(repository)?;
    let root = data_root(&repository)?;
    let boards = shared_board_directory(&root, &repository)?;
    Adapters::new(repository, root.join("runs"))?
        .sharing_board_in(boards)
        .close_unused_boards()
}

fn shared_board_directory(
    root: &std::path::Path,
    repository: &std::path::Path,
) -> Result<PathBuf, String> {
    let common = git::common_dir(repository)?;
    Ok(root
        .parent()
        .ok_or("Noaの保存先が不正です")?
        .join(fs::hash(common.as_os_str().as_encoded_bytes())))
}

fn read_presets(root: &std::path::Path) -> Result<Vec<AgentPreset>, String> {
    let presets: Vec<AgentPreset> =
        fs::read_json(&root.join("agent-presets.json"))?.unwrap_or_default();
    if presets.len() > 32 {
        return Err("担当構成は32件以内にしてください".into());
    }
    for preset in &presets {
        preset.validate()?;
    }
    Ok(presets)
}

fn read_planning(
    root: &std::path::Path,
    repository: &std::path::Path,
) -> Result<Option<Planning>, String> {
    fs::read(&root.join("planning.json"), 32 * 1024 * 1024)?
        .map(|bytes| {
            let planning: Planning = serde_json::from_slice(&bytes)
                .map_err(|e| format!("保存済みの計画作成を読めません: {e}"))?;
            planning.validate(repository)?;
            Ok(planning)
        })
        .transpose()
}

/// Opens a frozen run for inspection, without starting a runner or connecting
/// to Noa. References exported to Tasks always point to this durable snapshot.
pub fn read_run(repository: &std::path::Path, id: &str) -> Result<Run, String> {
    if !crate::model::valid_id(id) {
        return Err("実行IDが不正です".into());
    }
    let repository = git::repository(repository)?;
    let bytes = fs::read(
        &data_root(&repository)?
            .join("runs")
            .join(id)
            .join("run.json"),
        32 * 1024 * 1024,
    )?
    .ok_or("指定されたWorkflow実行が見つかりません")?;
    let run: Run = serde_json::from_slice(&bytes).map_err(|e| format!("実行を読めません: {e}"))?;
    if run.repository != repository || run.id != id {
        return Err("実行とリポジトリが一致しません".into());
    }
    crate::engine::validate_run(&run).map_err(|e| e.to_string())?;
    Ok(run)
}

const OBSERVER_NOTICE: &str =
    "別の実行サービスが処理中です。現在は閲覧のみで、処理の区切りで操作を引き継ぎます";

fn restore_stored(
    stored: &StoredWorkflow,
    repository: &std::path::Path,
) -> Result<Option<Engine>, String> {
    if stored
        .run
        .as_ref()
        .is_some_and(|run| run.repository != repository)
    {
        return Err("保存された実行のリポジトリが一致しません".into());
    }
    stored
        .run
        .clone()
        .map(Engine::restore)
        .transpose()
        .map_err(|e| e.to_string())
}

impl Worker {
    fn has_autonomous_work(&self) -> bool {
        if self.persistence_failed || self.lease.is_none() {
            return false;
        }
        if !self.planning_suspended && self.planning.as_ref().is_some_and(Planning::autonomous) {
            return true;
        }
        if self.deferred {
            return false;
        }
        let Some(run) = self.engine.as_ref().map(Engine::run) else {
            return false;
        };
        if run
            .nodes
            .values()
            .any(|node| node.state == NodeState::Running)
        {
            return true;
        }
        !run.pause_requested
            && !run.cancel_requested
            && run.limit_reason.is_none()
            && run.nodes.values().any(|node| {
                matches!(node.state, NodeState::Pending | NodeState::Failed)
                    && node.retry_at.is_some()
            })
    }
    fn publish(&self) {
        let connection = if self.lease.is_none() {
            Connection::Disconnected("別の実行サービスを監視しています".into())
        } else if self.adapters.connected() || self.planning_adapters.connected() {
            Connection::Connected
        } else {
            Connection::Disconnected(
                self.planning_adapters
                    .connection_message
                    .clone()
                    .or_else(|| self.adapters.connection_message.clone())
                    .unwrap_or_else(|| "実行時にNoaへ接続します".into()),
            )
        };
        let view = View {
            repository: self.repository.clone(),
            definition: self.stored.definition.clone(),
            version: self.stored.version,
            run: self.engine.as_ref().map(|e| e.run().clone()),
            connection,
            notice: self.notice.clone(),
            can_control: self.lease.is_some() && !self.persistence_failed,
            deferred: self.deferred,
            presets: self.presets.clone(),
            planning: self.planning.clone(),
        };
        if let Ok(mut snapshot) = self.snapshot.lock() {
            *snapshot = Some(view.clone());
        }
        if let Ok(mut receipts) = self.receipts.lock() {
            *receipts = self.stored.command_receipts.clone();
        }
        if let Ok(mut latest) = self.views.lock() {
            *latest = Some(view);
        }
        (self.wake)();
    }

    fn save_planning(&mut self, planning: Planning) -> Result<(), String> {
        planning.validate(&self.repository)?;
        let bytes = serde_json::to_vec_pretty(&planning).map_err(|e| e.to_string())?;
        if bytes.len() > 32 * 1024 * 1024 {
            return Err("計画作成の保存サイズが上限を超えています".into());
        }
        match fs::atomic_write(&self.root.join("planning.json"), &bytes) {
            Ok(()) => {
                self.planning = Some(planning);
                Ok(())
            }
            Err(error) => {
                self.persistence_failed = true;
                Err(format!(
                    "計画作成を保存できないため新しい操作を停止しました: {error}"
                ))
            }
        }
    }

    fn poll_planning(&mut self, reconcile: bool) -> Result<(), String> {
        if self.planning_suspended || self.persistence_failed || self.lease.is_none() {
            return Ok(());
        }
        let Some(mut planning) = self.planning.clone().filter(Planning::active) else {
            return Ok(());
        };
        let result = planning.poll(&mut self.planning_adapters, reconcile);
        if self.planning.as_ref() != Some(&planning) {
            self.save_planning(planning)?;
        }
        result
    }

    fn save_engine(&mut self, engine: Engine) -> Result<(), String> {
        match self.store.save(
            self.stored.version,
            &self.stored.definition,
            Some(engine.run()),
        ) {
            Ok(stored) => {
                self.accept_saved_engine(engine, stored);
                Ok(())
            }
            Err(error) => {
                self.persistence_failed = true;
                Err(format!(
                    "状態を保存できないため新しい操作を停止しました: {error}"
                ))
            }
        }
    }

    fn accept_saved_engine(&mut self, engine: Engine, stored: StoredWorkflow) {
        self.stored = stored;
        self.engine = Some(engine);
        // Derived references follow the committed state. Their failure does
        // not turn a persisted dispatch into an ambiguous retry.
        if let Some(run) = self.engine.as_ref().map(Engine::run) {
            let projection =
                fs::write_json(&self.root.join("runs").join(&run.id).join("run.json"), run)
                    .and_then(|()| crate::tasks::publish(run));
            if let Err(error) = projection {
                self.notice = Some(format!(
                    "実行は保存済みですが関連成果を更新できません: {error}"
                ));
            }
        }
    }

    fn save_receipt(&mut self, receipt: CommandReceipt) -> Result<CommandReceipt, CommandError> {
        let id = receipt.request_id.clone();
        let stored = self
            .store
            .save_command(
                self.stored.version,
                &self.stored.definition,
                self.engine.as_ref().map(Engine::run),
                receipt,
            )
            .map_err(|error| {
                self.persistence_failed = true;
                // A directory sync may fail after atomic replacement. Do not
                // promise that a failed save means no receipt was committed.
                CommandError::new(
                    CommandErrorCode::OutcomeUnknown,
                    format!("操作の保存結果を確認できないため停止しました: {error}"),
                )
            })?;
        let receipt = stored.command_receipts[&id].clone();
        self.stored = stored;
        Ok(receipt)
    }

    fn command_guard(&self, request: &CommandRequest) -> Result<(), CommandError> {
        if self.lease.is_none() {
            return Err(CommandError::new(
                CommandErrorCode::NotController,
                OBSERVER_NOTICE,
            ));
        }
        if self.persistence_failed {
            return Err(CommandError::new(
                CommandErrorCode::Storage,
                "保存先を復旧して実行サービスを開き直してください",
            ));
        }
        let run_id = self.engine.as_ref().map(|engine| engine.run().id.as_str());
        let planning_id = self.planning.as_ref().map(|planning| planning.id.as_str());
        if request.expected_version != self.stored.version
            || request.expected_run_id.as_deref() != run_id
            || request.expected_planning_id.as_deref() != planning_id
        {
            return Err(CommandError::new(
                CommandErrorCode::Conflict,
                "表示後に保存版・実行・計画が変わりました。最新の内容を確認してください",
            ));
        }
        if let Intent::Save {
            expected_version, ..
        }
        | Intent::Generate {
            expected_version, ..
        } = &request.intent
            && *expected_version != request.expected_version
        {
            return Err(CommandError::new(
                CommandErrorCode::InvalidRequest,
                "操作本体と要求の表示版が一致しません",
            ));
        }
        self.check_intent_allowed(&request.intent)
            .map_err(|error| CommandError::new(CommandErrorCode::InvalidRequest, error))?;
        if self.stored.command_receipts.len() >= MAX_COMMAND_RECEIPTS {
            return Err(CommandError::new(
                CommandErrorCode::Unavailable,
                "操作receiptの保存上限です。過去の要求を削除せず、新しい操作の受付を停止しています",
            ));
        }
        Ok(())
    }

    fn submit(&mut self, request: CommandRequest) -> Result<CommandReceipt, CommandError> {
        let digest = request.digest()?;
        if let Some(receipt) = self.stored.command_receipts.get(&request.request_id) {
            if receipt.request_digest != digest {
                return Err(CommandError::new(
                    CommandErrorCode::Conflict,
                    "同じ要求IDに異なる内容が送られました。新しい操作には新しいIDを使用してください",
                ));
            }
            // Replays precede live guards: the original view is expected to
            // be stale after an acknowledged command or a controller restart.
            return receipt.replay();
        }
        self.command_guard(&request)?;
        self.notice = None;
        let receipt = CommandReceipt::new(&request, digest, now());
        if let Intent::Start {
            objective,
            origin_task,
            definition,
        } = &request.intent
        {
            let mut engine = self
                .prepare_start(
                    objective.clone(),
                    origin_task.clone(),
                    definition.clone(),
                    now(),
                )
                .map_err(|error| CommandError::new(CommandErrorCode::InvalidRequest, error))?;
            let effects = engine
                .handle(Input::Start { now: now() })
                .map_err(|error| {
                    CommandError::new(CommandErrorCode::InvalidRequest, error.to_string())
                })?;
            let receipt = self.commit_start(engine, receipt)?;
            self.deferred = false;
            self.publish();
            // Completed means the Start transition was durably accepted, not
            // that its workflow succeeded. Adapter failures belong to the run.
            if let Err(error) = self.effects(effects) {
                self.notice = Some(error);
            }
            return Ok(receipt);
        }

        // Other intents can touch a separate planning/preset store or send
        // guarded terminal input. Persist dispatch intent before invoking them;
        // a crash between those stores is uncertain and is never replayed.
        let mut receipt = self.save_receipt(receipt)?;
        self.publish();
        let dispatch_version = self.stored.version;
        let mut intent = request.intent;
        if let Intent::Save {
            expected_version, ..
        }
        | Intent::Generate {
            expected_version, ..
        } = &mut intent
        {
            // Only this receipt advanced the revision after the ordered guard.
            // This is not a refresh/rebase of a stale client request.
            *expected_version = dispatch_version;
        }
        let engine_intent = matches!(
            intent,
            Intent::Pause
                | Intent::Resume
                | Intent::Cancel
                | Intent::Approve { .. }
                | Intent::Retry { .. }
                | Intent::Repair
                | Intent::Reconcile { .. }
        );
        let result = self.intent(intent);
        receipt.updated_at = now().max(receipt.received_at);
        receipt.planning_id = self.planning.as_ref().map(|planning| planning.id.clone());
        match result {
            Ok(()) => receipt.status = CommandStatus::Completed,
            Err(error) => {
                // An engine refusal before a state save cannot have dispatched
                // its returned effects. Direct adapter calls cannot say this.
                receipt.status = if engine_intent
                    && !self.persistence_failed
                    && self.stored.version == dispatch_version
                {
                    CommandStatus::Rejected
                } else {
                    CommandStatus::Uncertain
                };
                receipt.set_message(error);
            }
        }
        if self.persistence_failed {
            receipt.status = CommandStatus::Uncertain;
            return Err(CommandError {
                code: CommandErrorCode::OutcomeUnknown,
                message: "操作後の保存結果が未確認です。元の要求IDで記録を確認してください".into(),
                receipt: Some(Box::new(receipt)),
            });
        }
        let receipt = self.save_receipt(receipt)?;
        self.publish();
        receipt.replay()
    }

    fn commit_start(
        &mut self,
        engine: Engine,
        mut receipt: CommandReceipt,
    ) -> Result<CommandReceipt, CommandError> {
        receipt.status = CommandStatus::Completed;
        receipt.run_id = Some(engine.run().id.clone());
        receipt.updated_at = now().max(receipt.received_at);
        let id = receipt.request_id.clone();
        let stored = self
            .store
            .save_command(
                self.stored.version,
                &self.stored.definition,
                Some(engine.run()),
                receipt,
            )
            .map_err(|error| {
                self.persistence_failed = true;
                CommandError::new(
                    CommandErrorCode::OutcomeUnknown,
                    format!("開始要求の保存結果を確認できません。再実行せず記録を確認してください: {error}"),
                )
            })?;
        let receipt = stored.command_receipts[&id].clone();
        self.accept_saved_engine(engine, stored);
        Ok(receipt)
    }

    fn apply(&mut self, input: Input) -> Result<Vec<Effect>, String> {
        if self.persistence_failed {
            return Err(
                "保存に失敗しています。保存先を復旧してウィンドウを開き直してください".into(),
            );
        }
        let mut engine = self
            .engine
            .clone()
            .ok_or("実行中のワークフローがありません")?;
        let old = engine.run().clone();
        let effects = engine.handle(input).map_err(|e| e.to_string())?;
        if *engine.run() != old || !effects.is_empty() {
            self.save_engine(engine)?;
        }
        Ok(effects)
    }

    fn accept(
        &mut self,
        node_id: String,
        attempt: u32,
        observation: Observation,
    ) -> Result<Vec<Effect>, String> {
        let now = now();
        let input = match observation {
            Observation::Running {
                external_ref,
                message,
            } => Input::ObservedRunning {
                node_id,
                attempt,
                external_ref,
                message,
                now,
            },
            Observation::Waiting {
                external_ref,
                message,
                input_sequence,
            } => Input::Waiting {
                node_id,
                attempt,
                external_ref,
                message,
                input_sequence,
                now,
            },
            Observation::Complete { outputs, target } => Input::Completed {
                node_id,
                attempt,
                outputs,
                target,
                now,
            },
            Observation::Failed {
                message,
                retryable,
                outputs,
            } => Input::Failed {
                node_id,
                attempt,
                message,
                retryable,
                outputs,
                now,
            },
            Observation::Uncertain {
                external_ref,
                message,
            } => Input::Uncertain {
                node_id,
                attempt,
                external_ref,
                message,
                now,
            },
            Observation::Canceled => Input::Canceled {
                node_id,
                attempt,
                now,
            },
        };
        self.apply(input)
    }

    fn effects(&mut self, effects: Vec<Effect>) -> Result<(), String> {
        if self.deferred && !effects.is_empty() {
            return Err("Tasksから開いた保存済み実行は、明示的に再開するまで操作できません".into());
        }
        let mut queue: VecDeque<Effect> = effects.into();
        let mut count = 0;
        while let Some(effect) = queue.pop_front() {
            count += 1;
            if count > 256 {
                return Err("工程の即時遷移が上限に達しました".into());
            }
            if self.persistence_failed {
                return Err("保存が復旧するまで工程を実行できません".into());
            }
            let run = self
                .engine
                .as_ref()
                .ok_or("実行がありません")?
                .run()
                .clone();
            let (node, attempt, observation) = match effect {
                Effect::Execute {
                    node,
                    attempt,
                    request_id,
                    inputs,
                    target,
                } => {
                    // An earlier effect in this batch can reach a run limit
                    // and enqueue cancellation behind the remaining executes.
                    // Dispatch only an attempt that is still allowed to start.
                    if run.pause_requested
                        || run.cancel_requested
                        || run.nodes.get(&node.id).is_none_or(|current| {
                            current.state != NodeState::Running
                                || current.attempt != attempt
                                || current.request_id != request_id
                                || current.cancel_requested
                        })
                    {
                        continue;
                    }
                    let id = node.id.clone();
                    let observation = self
                        .adapters
                        .execute(&run, *node, attempt, request_id, inputs, target);
                    (id, attempt, observation)
                }
                Effect::Reconcile {
                    node_id, attempt, ..
                } => {
                    let observation = self.adapters.observe(&run.id, &node_id, attempt, true);
                    (node_id, attempt, observation)
                }
                Effect::Cancel {
                    node_id, attempt, ..
                } => {
                    let observation = self.adapters.cancel(&run.id, &node_id, attempt);
                    (node_id, attempt, observation)
                }
            };
            queue.extend(self.accept(node, attempt, observation)?);
            self.publish();
        }
        Ok(())
    }

    fn recover(&mut self) {
        if let Err(error) = self.poll_planning(true) {
            self.notice = Some(error);
        }
        if self.persistence_failed {
            self.publish();
            return;
        }
        if self.deferred {
            self.publish();
            return;
        }
        let active: Vec<_> = self
            .engine
            .as_ref()
            .into_iter()
            .flat_map(|e| {
                e.run()
                    .nodes
                    .values()
                    .filter(|n| n.state.active())
                    .filter(|n| {
                        e.run()
                            .definition
                            .node(&n.node_id)
                            .is_some_and(|d| d.kind != NodeKind::Approval)
                    })
                    .map(|n| n.node_id.clone())
            })
            .collect();
        for node_id in active {
            let result = self
                .apply(Input::Reconcile {
                    node_id,
                    now: now(),
                })
                .and_then(|effects| self.effects(effects));
            if let Err(error) = result {
                self.notice = Some(error);
                break;
            }
        }
        self.publish();
    }

    fn poll_active(&mut self) {
        if self.lease.is_none() {
            if let Err(error) = self.poll_observer() {
                self.notice = Some(error);
                self.publish();
            }
            return;
        }
        if self.persistence_failed {
            return;
        }
        if let Err(error) = self.poll_planning(false) {
            self.notice = Some(error);
        }
        if self.deferred || self.persistence_failed {
            self.publish();
            return;
        }
        let Some(run) = self.engine.as_ref().map(|e| e.run().clone()) else {
            self.publish();
            return;
        };
        let active: Vec<_> = run
            .nodes
            .values()
            .filter(|n| n.state.active())
            .filter(|n| {
                run.definition
                    .node(&n.node_id)
                    .is_some_and(|d| d.kind != NodeKind::Approval)
            })
            .map(|n| (n.node_id.clone(), n.attempt, n.state))
            .collect();
        for (node_id, attempt, state) in active {
            // PR reconciliation can contact a remote service; it is an
            // explicit action after an uncertain acknowledgement.
            if run
                .definition
                .node(&node_id)
                .is_some_and(|n| n.kind == NodeKind::PullRequest)
                && state == NodeState::Uncertain
            {
                continue;
            }
            let observation = self.adapters.observe(&run.id, &node_id, attempt, false);
            if let Err(error) = self
                .accept(node_id, attempt, observation)
                .and_then(|effects| self.effects(effects))
            {
                self.notice = Some(error);
                break;
            }
        }
        if !matches!(run.state, NodeState::Succeeded | NodeState::Canceled)
            && let Err(error) = self
                .apply(Input::Tick { now: now() })
                .and_then(|effects| self.effects(effects))
        {
            self.notice = Some(error);
        }
        self.publish();
    }

    fn check_intent_allowed(&self, intent: &Intent) -> Result<(), String> {
        if self.persistence_failed {
            return Err("保存先を復旧してウィンドウを開き直してください".into());
        }
        if self.deferred
            && !matches!(
                intent,
                Intent::Save { .. }
                    | Intent::SavePreset(_)
                    | Intent::Start { .. }
                    | Intent::Generate { .. }
                    | Intent::CancelPlanning
                    | Intent::FocusPlanning
                    | Intent::ReconcilePlanning
                    | Intent::Resume
                    | Intent::Refresh
            )
        {
            return Err("保存済み実行への操作は「以前の実行を再開」後に行ってください".into());
        }
        Ok(())
    }

    fn prepare_start(
        &mut self,
        objective: String,
        origin_task: Option<crate::tasks::TaskOrigin>,
        definition: Option<WorkflowDefinition>,
        now: u64,
    ) -> Result<Engine, String> {
        if self.planning.as_ref().is_some_and(Planning::active) {
            return Err("計画作成の完了を確認するか中断してから実行してください".into());
        }
        if let Some(origin) = &origin_task {
            origin.validate(&self.repository, &objective)?;
        }
        if let Some(issue) = definition
            .as_ref()
            .and_then(|definition| definition.validate().into_iter().next())
        {
            return Err(format!("開始する定義が不正です: {}", issue.message));
        }
        if self
            .engine
            .as_ref()
            .is_some_and(|e| e.run().nodes.values().any(|n| n.state.active()))
        {
            return Err("前の実行に実行中・判断待ち・結果不明の工程があります".into());
        }
        if let Some(previous) = &self.engine {
            fs::write_json(
                &self
                    .root
                    .join("runs")
                    .join(&previous.run().id)
                    .join("run.json"),
                previous.run(),
            )?;
        }
        let base = git::head(&self.repository)?;
        let target = git::snapshot(&self.repository, &base)?;
        let id = format!("run-{now}-{}", self.stored.version);
        let definition = crate::adapters::ipc::freeze_assignments(
            definition.unwrap_or_else(|| self.stored.definition.clone()),
            crate::adapters::ipc::detect_agent,
        )?;
        let engine = Engine::new(
            id,
            definition,
            self.repository.clone(),
            objective,
            target,
            now,
        )
        .map_err(|e| e.to_string())?;
        let mut run = engine.into_run();
        run.origin_task = origin_task;
        Engine::restore(run).map_err(|e| e.to_string())
    }

    fn intent(&mut self, intent: Intent) -> Result<(), String> {
        if self.lease.is_none() {
            return match intent {
                Intent::Refresh => self.poll_observer(),
                _ => Err(OBSERVER_NOTICE.to_owned()),
            };
        }
        self.notice = None;
        self.check_intent_allowed(&intent)?;
        let start_deferred = self.deferred && matches!(intent, Intent::Start { .. });
        let resume_deferred = self.deferred && matches!(intent, Intent::Resume);
        let now = now();
        let input = match intent {
            Intent::Generate {
                objective,
                definition,
                expected_version,
            } => {
                if expected_version != self.stored.version {
                    return Err(
                        "表示後に状態が更新されました。最新の内容で計画を作成してください".into(),
                    );
                }
                if self.planning.as_ref().is_some_and(Planning::active) {
                    return Err("計画作成が進行中です。結果を確認するか中断してください".into());
                }
                let base = git::head(&self.repository)?;
                let target = git::snapshot(&self.repository, &base)?;
                let mut id = format!("planning-{now}-{}", self.stored.version);
                let mut suffix = 0u64;
                while self.root.join("planning").join(&id).exists()
                    || self.planning.as_ref().is_some_and(|plan| plan.id == id)
                {
                    suffix += 1;
                    id = format!("planning-{now}-{}-{suffix}", self.stored.version);
                }
                let mut planning = Planning::new(
                    id,
                    self.repository.clone(),
                    objective,
                    definition,
                    target,
                    now,
                )?;
                // A crash after this write is observed, never replayed. The
                // planning adapter also records its own dispatch receipt.
                self.save_planning(planning.clone())?;
                self.planning_suspended = false;
                self.publish();
                let result = planning.execute(&mut self.planning_adapters);
                self.save_planning(planning)?;
                return result;
            }
            Intent::CancelPlanning => {
                let mut planning = self.planning.clone().ok_or("作成中の計画がありません")?;
                if !planning.active() {
                    return Err("計画作成はすでに終了しています".into());
                }
                self.planning_suspended = false;
                let result = planning.cancel(&mut self.planning_adapters);
                self.save_planning(planning)?;
                return result;
            }
            Intent::FocusPlanning => {
                return self
                    .planning
                    .as_ref()
                    .ok_or("計画作成の記録がありません")?
                    .focus(&mut self.planning_adapters);
            }
            Intent::ReconcilePlanning => {
                self.planning_suspended = false;
                return self.poll_planning(true);
            }
            Intent::Save {
                definition,
                expected_version,
            } => {
                if expected_version != self.stored.version {
                    return Err("表示後に状態が更新されました。最新の内容で保存してください".into());
                }
                self.stored = self
                    .store
                    .save(
                        expected_version,
                        &definition,
                        self.engine.as_ref().map(Engine::run),
                    )
                    .map_err(|e| e.to_string())?;
                return Ok(());
            }
            Intent::SavePreset(preset) => {
                preset.validate()?;
                let mut next = self.presets.clone();
                if let Some(previous) = next.iter_mut().find(|p| p.name == preset.name) {
                    *previous = preset;
                } else {
                    next.push(preset);
                }
                if next.len() > 32 {
                    return Err("担当構成は32件まで保存できます".into());
                }
                fs::write_json(&self.root.join("agent-presets.json"), &next)?;
                self.presets = next;
                self.notice = Some("担当構成を保存しました".into());
                return Ok(());
            }
            Intent::Start {
                objective,
                origin_task,
                definition,
            } => {
                let engine = self.prepare_start(objective, origin_task, definition, now)?;
                self.save_engine(engine)?;
                Input::Start { now }
            }
            Intent::Pause => Input::Pause { now },
            Intent::Resume => Input::Resume { now },
            Intent::Cancel => Input::Cancel { now },
            Intent::Approve { node_id, digest } => {
                let run = self.engine.as_ref().ok_or("実行がありません")?.run();
                self.adapters.validate_evidence(run)?;
                let current_target = self.adapters.current_target(run)?;
                Input::Approve {
                    node_id,
                    digest,
                    current_target,
                    now,
                }
            }
            Intent::Retry { node_id } => {
                let run = self.engine.as_ref().ok_or("実行がありません")?.run();
                let kind = run.definition.node(&node_id).map(|node| node.kind);
                let current_target = match kind {
                    Some(NodeKind::Implement) => Some(self.adapters.retry_target(run, &node_id)?),
                    // The completed writer was closed before its Change was
                    // accepted, so the checkout is read as it is now; the
                    // engine re-verifies from the writer only if it changed.
                    Some(NodeKind::Approval | NodeKind::PullRequest) => {
                        Some(self.adapters.current_target(run)?)
                    }
                    _ => None,
                };
                match current_target {
                    Some(current_target) => Input::RetryAtTarget {
                        node_id,
                        current_target,
                        now,
                    },
                    None => Input::Retry { node_id, now },
                }
            }
            Intent::Repair => Input::Repair { now },
            Intent::Reconcile { node_id } => Input::Reconcile { node_id, now },
            Intent::Focus { node_id } => {
                let run = self.engine.as_ref().ok_or("実行がありません")?.run();
                let node = run.nodes.get(&node_id).ok_or("工程がありません")?;
                return self.adapters.focus(&run.id, &node_id, node.attempt);
            }
            Intent::Answer {
                run_id,
                node_id,
                attempt,
                request_id,
                input_sequence,
                answer,
            } => {
                let run = self.engine.as_ref().ok_or("実行がありません")?.run();
                let node = run.nodes.get(&node_id).ok_or("工程がありません")?;
                if run.id != run_id
                    || node.attempt != attempt
                    || node.request_id != request_id
                    || node.input_sequence != Some(input_sequence)
                    || node.state != NodeState::Waiting
                    || run.cancel_requested
                    || node.cancel_requested
                    || run
                        .definition
                        .node(&node_id)
                        .is_none_or(|definition| !definition.kind.uses_agent())
                {
                    return Err(
                        "回答先の実行・試行・入力待ち状態が変わりました。最新の要求を確認してください"
                            .into(),
                    );
                }
                return self
                    .adapters
                    .answer(&run_id, &node_id, attempt, input_sequence, &answer);
            }
            Intent::Refresh => {
                if !self.planning_suspended && self.planning.as_ref().is_some_and(Planning::active)
                {
                    self.poll_planning(true)?;
                }
                if self.deferred {
                    self.publish();
                    return Ok(());
                }
                self.adapters.reconnect()?;
                self.poll_active();
                return Ok(());
            }
        };
        let effects = self.apply(input)?;
        // A rejected Start/Resume leaves the handoff suspended. Persist the
        // explicit transition before permitting any effects or timer ticks.
        if start_deferred || resume_deferred {
            self.deferred = false;
        }
        self.effects(effects)?;
        if resume_deferred {
            self.recover();
        }
        Ok(())
    }

    /// Read-only snapshots use atomic replacement and checksum validation;
    /// they do not take the store lock and cannot make the owner lose a save.
    fn poll_observer(&mut self) -> Result<(), String> {
        self.planning = read_planning(&self.root, &self.repository)?;
        if let Some(stored) = self.store.observe().map_err(|e| e.to_string())? {
            let engine = restore_stored(&stored, &self.repository)?;
            self.stored = stored;
            self.engine = engine;
        }
        if let Some(lease) = fs::Lease::try_acquire(&self.root.join("runner.lock"))? {
            // Ownership can change between the observed snapshot and flock.
            // Always reload under the lease before restoring or dispatching.
            let stored = match self.store.load().map_err(|e| e.to_string())? {
                Some(stored) => stored,
                None => self
                    .store
                    .save(0, &WorkflowDefinition::standard(), None)
                    .map_err(|e| e.to_string())?,
            };
            let engine = restore_stored(&stored, &self.repository)?;
            // The old owner may have saved presets after this observer opened.
            // Reload under the lease before its first save can replace the file.
            self.presets = read_presets(&self.root)?;
            self.planning = read_planning(&self.root, &self.repository)?;
            self.stored = stored;
            self.engine = engine;
            self.lease = Some(lease);
            self.notice = Some("保存済みの状態から操作を引き継ぎました".into());
            self.recover();
        } else {
            self.presets = read_presets(&self.root)?;
            self.notice = Some(OBSERVER_NOTICE.to_owned());
            self.publish();
        }
        Ok(())
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| {
            duration.as_millis().min(u64::MAX as u128) as u64
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repository() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let directory = tempfile::tempdir().unwrap();
        let path = std::fs::canonicalize(directory.path()).unwrap();
        let repository = path.join("repo");
        std::fs::create_dir(&repository).unwrap();
        git::command(&repository, &["init", "-q"]).unwrap();
        git::command(&repository, &["config", "user.name", "Workflow Test"]).unwrap();
        git::command(
            &repository,
            &["config", "user.email", "workflow@example.invalid"],
        )
        .unwrap();
        std::fs::write(repository.join("README.md"), "fixture\n").unwrap();
        git::command(&repository, &["add", "README.md"]).unwrap();
        git::command(&repository, &["commit", "-qm", "fixture"]).unwrap();
        (directory, repository, path.join("state"))
    }

    #[test]
    fn worktrees_of_one_repository_share_a_board_directory() {
        let (directory, repository, _) = repository();
        let base = std::fs::canonicalize(directory.path()).unwrap();
        let lane = base.join("lane");
        git::command(
            &repository,
            &["worktree", "add", "-q", "--detach", lane.to_str().unwrap()],
        )
        .unwrap();
        let shared = |root: &str, checkout| {
            shared_board_directory(&base.join("workflows").join(root), checkout).unwrap()
        };
        assert_eq!(shared("a", &repository), shared("b", &lane));
        let (_other, other, _) = self::repository();
        assert_ne!(shared("a", &repository), shared("a", &other));
    }

    fn worker(repository: PathBuf, root: PathBuf, engine: Engine) -> Worker {
        let store = Store::open(root.clone()).unwrap();
        let stored = store
            .save(0, &engine.run().definition, Some(engine.run()))
            .unwrap();
        let adapters = Adapters::new(repository.clone(), root.join("runs")).unwrap();
        let planning_adapters = Adapters::new(repository.clone(), root.join("planning")).unwrap();
        let lease = fs::Lease::try_acquire(&root.join("runner.lock")).unwrap();
        Worker {
            repository,
            root,
            store,
            stored,
            engine: Some(engine),
            adapters,
            planning: None,
            planning_adapters,
            planning_suspended: false,
            views: Arc::new(Mutex::new(None)),
            snapshot: Arc::new(Mutex::new(None)),
            receipts: Arc::new(Mutex::new(BTreeMap::new())),
            wake: Arc::new(|| {}),
            notice: None,
            persistence_failed: false,
            lease,
            presets: Vec::new(),
            deferred: false,
        }
    }

    fn idle_worker() -> (tempfile::TempDir, Worker) {
        let (directory, repository, root) = repository();
        let head = git::head(&repository).unwrap();
        let engine = Engine::new(
            "run-before-planning".into(),
            WorkflowDefinition::standard(),
            repository.clone(),
            "An existing task".into(),
            git::snapshot(&repository, &head).unwrap(),
            now(),
        )
        .unwrap();
        (directory, worker(repository, root, engine))
    }

    fn command(worker: &Worker, id: &str, intent: Intent) -> CommandRequest {
        CommandRequest {
            schema_version: crate::command::COMMAND_SCHEMA_VERSION,
            request_id: id.into(),
            expected_version: worker.stored.version,
            expected_run_id: worker.engine.as_ref().map(|engine| engine.run().id.clone()),
            expected_planning_id: worker.planning.as_ref().map(|plan| plan.id.clone()),
            intent,
        }
    }

    #[test]
    fn command_guards_reject_a_replaced_run_or_planning_request_before_writes() {
        let (_directory, mut worker) = idle_worker();
        let before = worker.stored.clone();
        let mut request = command(&worker, "stale-run", Intent::Cancel);
        request.expected_run_id = Some("another-run".into());
        assert_eq!(
            worker.submit(request).unwrap_err().code,
            CommandErrorCode::Conflict
        );
        let mut request = command(&worker, "stale-plan", Intent::CancelPlanning);
        request.expected_planning_id = Some("another-planning".into());
        assert_eq!(
            worker.submit(request).unwrap_err().code,
            CommandErrorCode::Conflict
        );
        assert_eq!(worker.stored, before);
        assert!(!worker.adapters.connected());
    }

    #[test]
    fn a_save_uses_its_checked_revision_after_the_dispatch_receipt_and_replays_once() {
        let (_directory, mut worker) = idle_worker();
        let mut definition = worker.stored.definition.clone();
        definition.name = "Saved through the controller".into();
        let request = command(
            &worker,
            "save-request",
            Intent::Save {
                definition: definition.clone(),
                expected_version: worker.stored.version,
            },
        );
        let receipt = worker.submit(request.clone()).unwrap();
        assert_eq!(receipt.status, CommandStatus::Completed);
        assert_eq!(worker.stored.definition.name, definition.name);
        let after = worker.stored.clone();
        assert_eq!(worker.submit(request.clone()).unwrap(), receipt);
        assert_eq!(worker.stored, after);
        let mut different = request;
        different.intent = Intent::Cancel;
        assert_eq!(
            worker.submit(different).unwrap_err().code,
            CommandErrorCode::Conflict
        );
        assert_eq!(worker.stored, after);
    }

    #[test]
    fn nested_revision_mismatch_cannot_be_rebased_by_a_command_receipt() {
        let (_directory, mut worker) = idle_worker();
        let before = worker.stored.clone();
        let request = command(
            &worker,
            "mismatched-save",
            Intent::Save {
                definition: worker.stored.definition.clone(),
                expected_version: worker.stored.version + 1,
            },
        );
        assert_eq!(
            worker.submit(request).unwrap_err().code,
            CommandErrorCode::InvalidRequest
        );
        assert_eq!(worker.stored, before);
    }

    #[test]
    fn start_receipt_and_new_run_are_committed_together_and_survive_a_new_current_run() {
        let (_directory, mut worker) = idle_worker();
        let mut definition = worker.stored.definition.clone();
        for node in &mut definition.nodes {
            if node.kind.uses_agent() {
                node.agent.provider = "codex".into();
            }
        }
        // The cost gate prevents every adapter dispatch, without depending on
        // an installed agent, a live Noa server, or a fake executable on PATH.
        definition.limits.max_cost_microusd = Some(1);
        definition.limits.allow_unknown_cost = false;
        worker
            .intent(Intent::Save {
                definition,
                expected_version: worker.stored.version,
            })
            .unwrap();
        let request = command(
            &worker,
            "start-request",
            Intent::Start {
                objective: "Persist this request once".into(),
                origin_task: None,
                definition: None,
            },
        );
        let before_version = worker.stored.version;
        let receipt = worker.submit(request.clone()).unwrap();
        assert_eq!(receipt.status, CommandStatus::Completed);
        assert_eq!(receipt.version, before_version + 1);
        assert_eq!(
            receipt.run_id.as_deref(),
            worker.engine.as_ref().map(|e| e.run().id.as_str())
        );
        assert!(!worker.adapters.connected());
        let saved = Store::open(worker.root.clone())
            .unwrap()
            .load()
            .unwrap()
            .unwrap();
        assert_eq!(saved.command_receipts["start-request"], receipt);
        assert_eq!(saved.run.as_ref().map(|r| &r.id), receipt.run_id.as_ref());
        let second = command(
            &worker,
            "second-start",
            Intent::Start {
                objective: "A later intentional run".into(),
                origin_task: None,
                definition: None,
            },
        );
        let second_receipt = worker.submit(second).unwrap();
        assert_ne!(receipt.run_id, second_receipt.run_id);
        // Reloading the snapshot models a restarted controller's dedup index.
        worker.stored = Store::open(worker.root.clone())
            .unwrap()
            .load()
            .unwrap()
            .unwrap();
        let after = worker.stored.clone();
        assert_eq!(worker.submit(request).unwrap(), receipt);
        assert_eq!(worker.stored, after);
    }

    fn definition_without_pull_request() -> WorkflowDefinition {
        let mut definition = WorkflowDefinition::standard();
        definition.name = "Factory unit".into();
        definition
            .nodes
            .retain(|node| node.kind != NodeKind::PullRequest);
        definition.edges.retain(|edge| edge.to != "pr");
        for node in &mut definition.nodes {
            if node.kind.uses_agent() {
                node.agent.provider = "claude".into();
                node.agent.effort = Some("medium".into());
            }
        }
        definition.limits.max_cost_microusd = Some(1);
        definition.limits.allow_unknown_cost = false;
        assert!(definition.validate().is_empty());
        definition
    }

    #[test]
    fn start_with_definition_keeps_the_saved_draft() {
        let (_directory, mut worker) = idle_worker();
        let saved = worker.stored.definition.clone();
        let definition = definition_without_pull_request();
        let request = command(
            &worker,
            "start-with-definition",
            Intent::Start {
                objective: "Run the factory graph".into(),
                origin_task: None,
                definition: Some(definition.clone()),
            },
        );
        let receipt = worker.submit(request).unwrap();
        assert_eq!(receipt.status, CommandStatus::Completed);
        let run = worker.engine.as_ref().unwrap().run();
        assert_eq!(receipt.run_id.as_deref(), Some(run.id.as_str()));
        assert_eq!(run.definition.name, definition.name);
        assert_eq!(run.definition.nodes, definition.nodes);
        assert_eq!(run.definition.edges, definition.edges);
        assert!(run.definition.node("pr").is_none());
        let persisted = Store::open(worker.root.clone())
            .unwrap()
            .load()
            .unwrap()
            .unwrap();
        for stored in [&worker.stored, &persisted] {
            assert_eq!(stored.definition, saved);
            assert_eq!(stored.definition.revision, saved.revision);
            assert_eq!(
                stored.run.as_ref().map(|run| run.definition.name.as_str()),
                Some("Factory unit")
            );
        }
    }

    #[test]
    fn start_with_invalid_definition_is_refused_before_a_run_exists() {
        let (_directory, mut worker) = idle_worker();
        let before = worker.stored.clone();
        let previous_run = worker.engine.as_ref().unwrap().run().id.clone();
        let mut definition = definition_without_pull_request();
        definition.edges.push(crate::model::Edge {
            from: "approval".into(),
            to: "missing".into(),
            artifact: crate::model::ArtifactKind::Approval,
        });
        assert!(!definition.validate().is_empty());
        let request = command(
            &worker,
            "start-with-invalid-definition",
            Intent::Start {
                objective: "Must not start".into(),
                origin_task: None,
                definition: Some(definition),
            },
        );
        let error = worker.submit(request).unwrap_err();
        assert_eq!(error.code, CommandErrorCode::InvalidRequest);
        assert!(error.receipt.is_none());
        assert_eq!(worker.stored, before);
        assert_eq!(worker.engine.as_ref().unwrap().run().id, previous_run);
        let persisted = Store::open(worker.root.clone())
            .unwrap()
            .load()
            .unwrap()
            .unwrap();
        assert!(
            !persisted
                .command_receipts
                .contains_key("start-with-invalid-definition")
        );
        assert_eq!(persisted.run, before.run);
        assert!(!worker.adapters.connected());
    }

    #[test]
    fn a_start_that_cannot_commit_never_installs_the_new_run_or_its_receipt() {
        use std::os::unix::fs::symlink;

        let (_directory, mut worker) = idle_worker();
        let before = worker.stored.clone();
        let request = command(
            &worker,
            "uncommitted-start",
            Intent::Start {
                objective: "Do not dispatch".into(),
                origin_task: None,
                definition: None,
            },
        );
        let receipt = CommandReceipt::new(&request, request.digest().unwrap(), now());
        let mut candidate = worker.engine.as_ref().unwrap().run().clone();
        candidate.id = "new-run-not-committed".into();
        let mut engine = Engine::restore(candidate).unwrap();
        let effects = engine.handle(Input::Start { now: now() }).unwrap();
        assert!(!effects.is_empty());
        let state = worker.root.join("workflow.json");
        let retained = worker.root.join("retained-state.json");
        std::fs::rename(&state, &retained).unwrap();
        let retained_bytes = std::fs::read(&retained).unwrap();
        symlink(&retained, &state).unwrap();
        assert_eq!(
            worker.commit_start(engine, receipt).unwrap_err().code,
            CommandErrorCode::OutcomeUnknown
        );
        assert_eq!(worker.stored, before);
        assert_eq!(
            worker.engine.as_ref().unwrap().run().id,
            before.run.as_ref().unwrap().id
        );
        assert!(worker.persistence_failed);
        assert!(!worker.adapters.connected());
        assert_eq!(std::fs::read(&retained).unwrap(), retained_bytes);
    }

    #[test]
    fn an_interrupted_answer_is_reported_unknown_without_sending_again() {
        let (_directory, mut worker) = idle_worker();
        let request = command(
            &worker,
            "answer-before-crash",
            Intent::Answer {
                run_id: worker.engine.as_ref().unwrap().run().id.clone(),
                node_id: "implement".into(),
                attempt: 1,
                request_id: "run-before-planning-implement-1".into(),
                input_sequence: 17,
                answer: "yes".into(),
            },
        );
        let receipt = CommandReceipt::new(&request, request.digest().unwrap(), now());
        worker.save_receipt(receipt).unwrap();
        worker.stored = Store::open(worker.root.clone())
            .unwrap()
            .load()
            .unwrap()
            .unwrap();
        let before = worker.stored.clone();
        let error = worker.submit(request).unwrap_err();
        assert_eq!(error.code, CommandErrorCode::OutcomeUnknown);
        assert_eq!(error.receipt.unwrap().status, CommandStatus::Dispatching);
        assert_eq!(worker.stored, before);
        assert!(!worker.adapters.connected());
    }

    #[test]
    fn ordered_clients_cannot_overwrite_each_other_and_snapshots_are_not_consumed() {
        let (_directory, repository, root) = repository();
        let channel = Channel::open_in(repository, root, || {}).unwrap();
        let initial = channel.snapshot().unwrap();
        let request = |id: &str, name: &str| {
            let mut definition = initial.definition.clone();
            definition.name = name.into();
            CommandRequest {
                schema_version: crate::command::COMMAND_SCHEMA_VERSION,
                request_id: id.into(),
                expected_version: initial.version,
                expected_run_id: None,
                expected_planning_id: None,
                intent: Intent::Save {
                    definition,
                    expected_version: initial.version,
                },
            }
        };
        channel.poll();
        assert_eq!(channel.snapshot().unwrap().version, initial.version);
        let first = channel
            .submit(request("first-client", "First client"))
            .unwrap();
        let second = channel
            .submit(request("stale-client", "Second client"))
            .unwrap();
        let first = first
            .recv_timeout(Duration::from_secs(10))
            .unwrap()
            .unwrap();
        assert_eq!(
            second
                .recv_timeout(Duration::from_secs(10))
                .unwrap()
                .unwrap_err()
                .code,
            CommandErrorCode::Conflict
        );
        assert_eq!(channel.receipt("first-client").unwrap(), first);
        assert!(channel.receipt("stale-client").is_none());
        assert_eq!(channel.snapshot().unwrap().definition.name, "First client");
        channel.finish_autonomous().unwrap();
    }

    fn paused_channel() -> (tempfile::TempDir, Channel, mpsc::SyncSender<()>) {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let (directory, repository, root) = repository();
        let (entered, waiting) = mpsc::sync_channel(1);
        let (release, resume) = mpsc::sync_channel(0);
        let resume = Mutex::new(resume);
        let published = AtomicUsize::new(0);
        let channel = Channel::open_in(repository, root, move || {
            // The first publication is synchronous in open_in. Pause the
            // runner's recovery publication before it can consume commands.
            if published.fetch_add(1, Ordering::Relaxed) == 1 {
                entered.send(()).unwrap();
                // Dropping release also unblocks the worker if a test fails.
                let _ = resume.lock().unwrap().recv();
            }
        })
        .unwrap();
        waiting.recv_timeout(Duration::from_secs(10)).unwrap();
        (directory, channel, release)
    }

    #[test]
    fn a_full_command_queue_refuses_new_work_and_drains_in_order_before_detach() {
        let (_directory, channel, release) = paused_channel();
        let initial = channel.snapshot().unwrap();
        let request = |index: usize| {
            let mut definition = initial.definition.clone();
            definition.name = format!("Queued save {index}");
            // Each Save commits its dispatch receipt, definition, then final
            // receipt. Reordering any of these requests fails the version guard.
            let expected_version = initial.version + index as u64 * 3;
            CommandRequest {
                schema_version: crate::command::COMMAND_SCHEMA_VERSION,
                request_id: format!("queued-save-{index}"),
                expected_version,
                expected_run_id: None,
                expected_planning_id: None,
                intent: Intent::Save {
                    definition,
                    expected_version,
                },
            }
        };
        let queued = (0..MAX_PENDING_COMMANDS)
            .map(|index| channel.submit(request(index)).unwrap())
            .collect::<Vec<_>>();
        let overflow = request(MAX_PENDING_COMMANDS);
        let overflow_id = overflow.request_id.clone();
        let error = channel.submit(overflow).unwrap_err();
        assert_eq!(error.code, CommandErrorCode::Unavailable);
        assert!(error.receipt.is_none());
        assert!(channel.receipt(&overflow_id).is_none());
        assert!(channel.act(Intent::Pause).unwrap_err().contains("待ち行列"));
        assert_eq!(channel.snapshot().unwrap().version, initial.version);

        // Detach must wait for space and remain behind accepted commands.
        let closing = channel.clone();
        let finish = std::thread::spawn(move || closing.finish_autonomous());
        release.send(()).unwrap();
        for (index, reply) in queued.into_iter().enumerate() {
            let receipt = reply
                .recv_timeout(Duration::from_secs(10))
                .unwrap()
                .unwrap();
            assert_eq!(receipt.status, CommandStatus::Completed);
            assert_eq!(receipt.request_id, format!("queued-save-{index}"));
            assert_eq!(receipt.version, initial.version + (index as u64 + 1) * 3);
        }
        finish.join().unwrap().unwrap();
        let final_view = channel.snapshot().unwrap();
        assert_eq!(
            final_view.definition.name,
            format!("Queued save {}", MAX_PENDING_COMMANDS - 1)
        );
        assert!(channel.receipt(&overflow_id).is_none());
        let error = channel.submit(request(MAX_PENDING_COMMANDS)).unwrap_err();
        assert_eq!(error.code, CommandErrorCode::Unavailable);
        assert!(!error.message.contains("待ち行列"));
    }

    #[test]
    fn invalid_or_oversized_commands_do_not_consume_queue_capacity() {
        let (_directory, channel, release) = paused_channel();
        let initial = channel.snapshot().unwrap();
        let valid = CommandRequest {
            schema_version: crate::command::COMMAND_SCHEMA_VERSION,
            request_id: "valid-queued-save".into(),
            expected_version: initial.version,
            expected_run_id: None,
            expected_planning_id: None,
            intent: Intent::Save {
                definition: initial.definition.clone(),
                expected_version: initial.version,
            },
        };
        for invalid in [
            CommandRequest {
                schema_version: crate::command::COMMAND_SCHEMA_VERSION + 1,
                ..valid.clone()
            },
            CommandRequest {
                request_id: "../invalid".into(),
                ..valid.clone()
            },
            CommandRequest {
                intent: Intent::Start {
                    objective: "x".repeat(crate::command::MAX_COMMAND_BYTES),
                    origin_task: None,
                    definition: None,
                },
                ..valid.clone()
            },
        ] {
            let error = channel.submit(invalid).unwrap_err();
            assert_eq!(error.code, CommandErrorCode::InvalidRequest);
            assert!(error.receipt.is_none());
        }
        let replies = (0..MAX_PENDING_COMMANDS)
            .map(|_| channel.submit(valid.clone()).unwrap())
            .collect::<Vec<_>>();
        assert!(channel.receipt(&valid.request_id).is_none());
        release.send(()).unwrap();
        let mut accepted = None;
        for reply in replies {
            let receipt = reply
                .recv_timeout(Duration::from_secs(10))
                .unwrap()
                .unwrap();
            assert_eq!(receipt.status, CommandStatus::Completed);
            if let Some(previous) = &accepted {
                assert_eq!(&receipt, previous, "queued duplicate must replay once");
            }
            accepted = Some(receipt);
        }
        assert_eq!(channel.snapshot().unwrap().version, initial.version + 3);
        channel.finish_autonomous().unwrap();
    }

    fn planning(worker: &Worker) -> Planning {
        Planning::new(
            "planning-before-dispatch".into(),
            worker.repository.clone(),
            "依頼から全工程を作成する".into(),
            worker.stored.definition.clone(),
            worker.engine.as_ref().unwrap().run().target.clone(),
            now(),
        )
        .unwrap()
    }

    #[test]
    fn a_persisted_planning_request_blocks_duplicate_dispatch_and_observes_on_recovery() {
        let (_directory, mut worker) = idle_worker();
        let before = worker.stored.clone();
        let request = planning(&worker);
        let id = request.id.clone();
        worker.save_planning(request).unwrap();
        for intent in [
            Intent::Generate {
                objective: "A second request".into(),
                definition: worker.stored.definition.clone(),
                expected_version: worker.stored.version,
            },
            Intent::Start {
                objective: "Do not execute a draft still being planned".into(),
                origin_task: None,
                definition: None,
            },
        ] {
            assert!(worker.intent(intent).unwrap_err().contains("計画作成"));
        }
        worker.recover();
        let restored = read_planning(&worker.root, &worker.repository)
            .unwrap()
            .unwrap();
        assert_eq!(restored.state, NodeState::Uncertain);
        assert!(!worker.root.join("planning").join(&id).exists());
        assert!(!worker.planning_adapters.connected());
        assert_eq!(worker.stored, before);
        assert_eq!(
            worker.engine.as_ref().unwrap().run(),
            before.run.as_ref().unwrap()
        );

        worker.intent(Intent::CancelPlanning).unwrap();
        assert_eq!(worker.planning.as_ref().unwrap().state, NodeState::Canceled);
        assert_eq!(worker.stored, before);
    }

    #[test]
    fn handoffs_suspend_older_planning_but_an_explicit_planning_action_does_not_resume_the_run() {
        let (_directory, mut worker) = idle_worker();
        let before = worker.stored.clone();
        worker.save_planning(planning(&worker)).unwrap();
        worker.deferred = true;
        worker.planning_suspended = true;
        worker.recover();
        worker.poll_active();
        assert_eq!(worker.planning.as_ref().unwrap().state, NodeState::Pending);
        assert_eq!(worker.stored, before);

        worker.intent(Intent::ReconcilePlanning).unwrap();
        assert_eq!(
            worker.planning.as_ref().unwrap().state,
            NodeState::Uncertain
        );
        assert!(
            worker.deferred,
            "planning must not resume a previous workflow run"
        );
        assert_eq!(worker.stored, before);

        let mut request = worker.planning.clone().unwrap();
        request.state = NodeState::Running;
        worker.save_planning(request).unwrap();
        assert!(
            worker.has_autonomous_work(),
            "a newly requested plan can finish after closing a handoff"
        );
        worker.planning_suspended = true;
        assert!(!worker.has_autonomous_work());
    }

    #[test]
    fn observers_and_stale_requests_cannot_start_or_control_planning() {
        let (_directory, mut worker) = idle_worker();
        let before = worker.stored.clone();
        assert!(
            worker
                .intent(Intent::Generate {
                    objective: "A stale request".into(),
                    definition: worker.stored.definition.clone(),
                    expected_version: worker.stored.version - 1,
                })
                .is_err()
        );
        drop(worker.lease.take());
        for intent in [
            Intent::Generate {
                objective: "An observer request".into(),
                definition: worker.stored.definition.clone(),
                expected_version: worker.stored.version,
            },
            Intent::CancelPlanning,
            Intent::FocusPlanning,
            Intent::ReconcilePlanning,
        ] {
            assert_eq!(worker.intent(intent).unwrap_err(), OBSERVER_NOTICE);
        }
        assert!(worker.planning.is_none());
        assert!(!worker.root.join("planning.json").exists());
        assert_eq!(worker.stored, before);
    }

    #[test]
    fn planning_must_be_durable_before_an_agent_can_be_dispatched() {
        use std::os::unix::fs::symlink;

        let (_directory, mut worker) = idle_worker();
        let before = worker.stored.clone();
        let retained = worker.root.join("retained.txt");
        std::fs::write(&retained, "keep this file").unwrap();
        symlink(&retained, worker.root.join("planning.json")).unwrap();
        let result = worker.intent(Intent::Generate {
            objective: "Plan without replacing a linked state file".into(),
            definition: worker.stored.definition.clone(),
            expected_version: worker.stored.version,
        });
        assert!(result.unwrap_err().contains("保存"));
        assert!(worker.persistence_failed);
        assert!(worker.planning.is_none());
        assert!(!worker.planning_adapters.connected());
        assert_eq!(
            std::fs::read_dir(worker.root.join("planning"))
                .unwrap()
                .count(),
            0
        );
        assert_eq!(std::fs::read_to_string(retained).unwrap(), "keep this file");
        assert_eq!(worker.stored, before);
    }

    fn saved_attempt(
        repository: &std::path::Path,
        root: &std::path::Path,
        retry: bool,
        expired: bool,
    ) -> StoredWorkflow {
        let started = now().saturating_sub(10_000);
        let mut definition = WorkflowDefinition::standard();
        if expired {
            definition.limits.max_duration_ms = 5_000;
        }
        let head = git::head(repository).unwrap();
        let mut engine = Engine::new(
            "run-before-handoff".into(),
            definition.clone(),
            repository.to_owned(),
            "The previous task".into(),
            git::snapshot(repository, &head).unwrap(),
            started,
        )
        .unwrap();
        engine.handle(Input::Start { now: started }).unwrap();
        if retry {
            engine
                .handle(Input::Failed {
                    node_id: "task".into(),
                    attempt: 1,
                    message: "temporary".into(),
                    retryable: true,
                    outputs: Vec::new(),
                    now: started,
                })
                .unwrap();
            assert!(
                engine.run().nodes["task"]
                    .retry_at
                    .is_some_and(|at| at < now())
            );
        }
        Store::open(root.to_owned())
            .unwrap()
            .save(0, &definition, Some(engine.run()))
            .unwrap()
    }

    #[test]
    fn queued_executions_do_not_start_after_a_limit_requests_cancellation() {
        let (_directory, repository, root) = repository();
        let definition = WorkflowDefinition::standard();
        let head = git::head(&repository).unwrap();
        let mut engine = Engine::new(
            "run-queued-before-limit".into(),
            definition.clone(),
            repository.clone(),
            "Stop before dispatching queued work".into(),
            git::snapshot(&repository, &head).unwrap(),
            0,
        )
        .unwrap();
        let mut queued = engine.handle(Input::Start { now: 1 }).unwrap();
        // The runner can still have these Execute effects in its batch when
        // accepting another effect's result reaches the elapsed-time limit.
        queued.extend(
            engine
                .handle(Input::Tick {
                    now: definition.limits.max_duration_ms,
                })
                .unwrap(),
        );
        let mut worker = worker(repository, root.clone(), engine);
        worker.effects(queued).unwrap();
        let run = worker.engine.as_ref().unwrap().run();
        assert_eq!(run.nodes["task"].state, NodeState::Canceled);
        assert!(run.nodes["task"].outputs.is_empty());
        assert!(
            !root
                .join("runs")
                .join(&run.id)
                .join("jobs")
                .join("task-1")
                .exists(),
            "a canceled dispatch must not prepare or execute an adapter job"
        );
    }

    #[test]
    fn answers_are_bound_to_the_displayed_run_attempt_and_waiting_state() {
        let (_directory, repository, root) = repository();
        let head = git::head(&repository).unwrap();
        let started = now();
        let mut engine = Engine::new(
            "run-current-question".into(),
            WorkflowDefinition::standard(),
            repository.clone(),
            "Answer only the displayed question".into(),
            git::snapshot(&repository, &head).unwrap(),
            started,
        )
        .unwrap();
        engine.handle(Input::Start { now: started }).unwrap();
        engine
            .handle(Input::Completed {
                node_id: "task".into(),
                attempt: 1,
                outputs: vec![crate::model::Artifact::new(
                    crate::model::ArtifactKind::Task,
                    engine.run().target.digest(),
                    "captured objective",
                )],
                target: None,
                now: started,
            })
            .unwrap();
        let waiting = Input::Waiting {
            node_id: "plan".into(),
            attempt: 1,
            message: "A current question".into(),
            external_ref: None,
            input_sequence: Some(1),
            now: started,
        };
        engine.handle(waiting.clone()).unwrap();
        let run_id = engine.run().id.clone();
        let request_id = engine.run().nodes["plan"].request_id.clone();
        let answer = |run_id: String, attempt: u32, request_id: String| Intent::Answer {
            run_id,
            node_id: "plan".into(),
            attempt,
            request_id,
            input_sequence: 1,
            answer: "the answer".into(),
        };
        let mut worker = worker(repository, root, engine);
        for intent in [
            answer("run-previous-question".into(), 1, request_id.clone()),
            answer(run_id.clone(), 2, request_id.clone()),
            answer(run_id.clone(), 1, "previous-request".into()),
        ] {
            assert!(worker.intent(intent).unwrap_err().contains("回答先"));
        }
        // A current answer reaches the adapter. No job exists in this fixture,
        // so it stops before opening an IPC connection or sending any text.
        assert_eq!(
            worker
                .intent(answer(run_id.clone(), 1, request_id.clone()))
                .unwrap_err(),
            "工程の実行記録がありません"
        );
        let mut later_question = waiting.clone();
        if let Input::Waiting { input_sequence, .. } = &mut later_question {
            *input_sequence = Some(2);
        }
        let before = worker.engine.as_ref().unwrap().run().seq;
        worker
            .engine
            .as_mut()
            .unwrap()
            .handle(later_question)
            .unwrap();
        let updated = worker.engine.as_ref().unwrap().run();
        assert!(
            updated.seq > before,
            "a new question must be persisted even when its text is identical"
        );
        let restored =
            Engine::restore(serde_json::from_slice(&serde_json::to_vec(updated).unwrap()).unwrap())
                .unwrap();
        assert_eq!(restored.run().nodes["plan"].input_sequence, Some(2));
        assert!(
            worker
                .intent(answer(run_id.clone(), 1, request_id.clone()))
                .unwrap_err()
                .contains("回答先")
        );
        worker
            .engine
            .as_mut()
            .unwrap()
            .handle(Input::ObservedRunning {
                node_id: "plan".into(),
                attempt: 1,
                external_ref: None,
                message: "working again".into(),
                now: started,
            })
            .unwrap();
        assert_eq!(
            worker.engine.as_ref().unwrap().run().nodes["plan"].input_sequence,
            None
        );
        assert!(
            worker
                .intent(answer(run_id.clone(), 1, request_id.clone()))
                .unwrap_err()
                .contains("回答先")
        );
        let engine = worker.engine.as_mut().unwrap();
        engine.handle(waiting).unwrap();
        engine.handle(Input::Cancel { now: started }).unwrap();
        assert!(
            worker
                .intent(answer(run_id, 1, request_id))
                .unwrap_err()
                .contains("回答先")
        );
    }

    #[test]
    fn deferred_handoffs_do_not_recover_tick_or_resume_after_a_rejected_start() {
        for retry in [false, true] {
            let (_directory, repository, root) = repository();
            let before = saved_attempt(&repository, &root, retry, true);
            let channel = Channel::open_in_mode(repository, root.clone(), true, || {}).unwrap();
            assert!(channel.poll().unwrap().deferred);
            // Exercise the timer as well as refresh, refused operations, and close.
            std::thread::sleep(Duration::from_millis(1_100));
            channel
                .act(Intent::Start {
                    objective: String::new(),
                    origin_task: None,
                    definition: None,
                })
                .unwrap();
            channel.act(Intent::Resume).unwrap(); // The saved duration limit has expired.
            channel
                .act(Intent::Retry {
                    node_id: "task".into(),
                })
                .unwrap();
            channel.act(Intent::Refresh).unwrap();
            channel.clone().finish_autonomous().unwrap();
            let view = channel.poll().unwrap();
            assert!(view.deferred);
            let after = Store::open(root).unwrap().load().unwrap().unwrap();
            assert_eq!(after.version, before.version);
            assert_eq!(
                after.run, before.run,
                "opening a task must not advance the old run"
            );
        }
    }

    #[test]
    fn a_deferred_observer_stays_suspended_after_taking_the_lease() {
        let (_directory, repository, root) = repository();
        let before = saved_attempt(&repository, &root, false, false);
        let lease = fs::Lease::try_acquire(&root.join("runner.lock"))
            .unwrap()
            .unwrap();
        let channel = Channel::open_in_mode(repository.clone(), root.clone(), true, || {}).unwrap();
        assert!(!channel.poll().unwrap().can_control);
        drop(lease);
        channel.act(Intent::Refresh).unwrap();
        channel.clone().finish_autonomous().unwrap();
        let view = channel.poll().unwrap();
        assert!(view.can_control && view.deferred);
        assert_eq!(
            Store::open(root.clone())
                .unwrap()
                .load()
                .unwrap()
                .unwrap()
                .run,
            before.run
        );
        drop(channel);

        // The ordinary Workflow entry point retains its existing recovery behavior.
        let ordinary = Channel::open_in(repository, root.clone(), || {}).unwrap();
        ordinary.finish_autonomous().unwrap();
        let after = Store::open(root).unwrap().load().unwrap().unwrap();
        assert!(after.version > before.version);
        assert_ne!(after.run, before.run);
    }

    #[test]
    fn only_a_successful_explicit_start_or_resume_releases_a_handoff() {
        let (_directory, repository, root) = self::repository();
        let channel = Channel::open_in_mode(repository, root.clone(), true, || {}).unwrap();
        let initial = channel.poll().unwrap();
        let mut definition = initial.definition;
        definition.limits.max_cost_microusd = Some(1);
        definition.limits.allow_unknown_cost = false;
        for node in &mut definition.nodes {
            if node.kind.uses_agent() {
                node.agent.provider = "codex".into();
            }
        }
        channel
            .act(Intent::Save {
                definition,
                expected_version: initial.version,
            })
            .unwrap();
        channel
            .act(Intent::Start {
                objective: "The explicitly started task".into(),
                origin_task: None,
                definition: None,
            })
            .unwrap();
        channel.clone().finish_autonomous().unwrap();
        let view = channel.poll().unwrap();
        assert!(!view.deferred);
        assert_eq!(view.run.unwrap().state, NodeState::Waiting); // The real budget gate stops dispatch.

        let (_directory, repository, root) = self::repository();
        saved_attempt(&repository, &root, false, false);
        let channel = Channel::open_in_mode(repository, root, true, || {}).unwrap();
        channel.act(Intent::Resume).unwrap();
        channel.clone().finish_autonomous().unwrap();
        assert!(!channel.poll().unwrap().deferred);
    }

    #[test]
    fn detaching_drains_a_just_queued_start_before_deciding_to_exit() {
        let (_directory, repository, root) = repository();
        let channel = Channel::open_in(repository.clone(), root.clone(), || {}).unwrap();
        let version = channel.poll().unwrap().version;
        let mut definition = WorkflowDefinition::standard();
        // Cost is intentionally unknown: the model must record Start and
        // stop at its real budget gate without connecting to an agent.
        definition.limits.max_cost_microusd = Some(1_000_000);
        definition.limits.allow_unknown_cost = false;
        for node in &mut definition.nodes {
            if node.kind.uses_agent() {
                node.agent.provider = "codex".into();
            }
        }
        assert!(definition.validate().is_empty());
        channel
            .act(Intent::Save {
                definition,
                expected_version: version,
            })
            .unwrap();
        channel
            .act(Intent::Start {
                objective: "queued immediately before closing".into(),
                origin_task: None,
                definition: None,
            })
            .unwrap();
        channel.finish_autonomous().unwrap();
        let persisted = Store::open(root).unwrap().load().unwrap().unwrap();
        let run = persisted.run.unwrap();
        assert_eq!(run.state, NodeState::Waiting);
        assert_eq!(run.objective, "queued immediately before closing");
        assert_eq!(run.nodes["task"].attempt, 0);
        assert!(run.events.iter().any(|event| event.kind == "started"));
    }

    #[test]
    fn another_window_observes_then_takes_control_without_replaying_its_actions() {
        let (_directory, repository, root) = repository();
        let owner = Channel::open_in(repository.clone(), root.clone(), || {}).unwrap();
        let initial = owner.poll().unwrap();
        assert!(initial.can_control);
        let (changed, receive) = mpsc::channel();
        let observer = Channel::open_in(repository, root.clone(), move || {
            let _ = changed.send(());
        })
        .unwrap();
        receive.recv_timeout(Duration::from_secs(2)).unwrap();
        let observed = observer.poll().unwrap();
        assert!(!observed.can_control);
        assert_eq!(observed.version, initial.version);
        let mut rejected = observed.definition;
        rejected.name = "must never be saved".into();
        observer
            .act(Intent::Save {
                definition: rejected,
                expected_version: observed.version,
            })
            .unwrap();
        receive.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(!observer.poll().unwrap().can_control);
        let mut definition = initial.definition;
        definition.name = "saved by owner before detaching".into();
        let first_preset = AgentPreset::from_definition("Owner preset".into(), &definition);
        owner.act(Intent::SavePreset(first_preset.clone())).unwrap();
        owner
            .act(Intent::Save {
                definition: definition.clone(),
                expected_version: initial.version,
            })
            .unwrap();
        owner.finish_autonomous().unwrap();

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let promoted = loop {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            receive.recv_timeout(remaining).unwrap();
            if let Some(view) = observer.poll()
                && view.can_control
            {
                break view;
            }
        };
        assert_eq!(promoted.definition.name, definition.name);
        assert_eq!(promoted.presets, vec![first_preset.clone()]);
        assert!(promoted.version > initial.version);
        let mut taken_over = promoted.definition;
        taken_over.name = "saved after ownership transfer".into();
        observer
            .act(Intent::Save {
                definition: taken_over.clone(),
                expected_version: promoted.version,
            })
            .unwrap();
        let second_preset = AgentPreset::from_definition("Observer preset".into(), &taken_over);
        observer
            .act(Intent::SavePreset(second_preset.clone()))
            .unwrap();
        observer.finish_autonomous().unwrap();
        assert_eq!(
            read_presets(&root).unwrap(),
            vec![first_preset, second_preset]
        );
        let persisted = Store::open(root).unwrap().load().unwrap().unwrap();
        assert_eq!(persisted.definition.name, taken_over.name);
    }
}
