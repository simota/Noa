//! Shared-controller access for native windows and trusted local tools. The
//! native Channel performs every socket operation on its own worker thread.

use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::adapters::git;
use crate::command::{
    COMMAND_SCHEMA_VERSION, CommandError, CommandErrorCode, CommandReceipt, CommandRequest,
};
use crate::model::WorkflowDefinition;
use crate::runner::{self, Connection, Intent, View};
use crate::service::{self, PROTOCOL_VERSION, Request, Response, Server};

fn unavailable(message: impl Into<String>) -> CommandError {
    CommandError::new(CommandErrorCode::Unavailable, message)
}

fn uncertain(message: impl Into<String>, mutates: bool) -> CommandError {
    CommandError::new(
        if mutates {
            CommandErrorCode::OutcomeUnknown
        } else {
            CommandErrorCode::Unavailable
        },
        message,
    )
}

#[derive(Clone, Debug)]
pub struct Client {
    socket: PathBuf,
    repository: Option<PathBuf>,
}

impl Client {
    pub fn new(repository: impl AsRef<Path>) -> Result<Self, String> {
        let repository = git::repository(repository.as_ref())?;
        Ok(Self {
            socket: service::socket_path(&repository)?,
            repository: Some(repository),
        })
    }

    pub fn at(socket: PathBuf) -> Self {
        Self {
            socket,
            repository: None,
        }
    }

    pub fn socket(&self) -> &Path {
        &self.socket
    }

    fn connect(&self) -> Result<Option<UnixStream>, CommandError> {
        match std::fs::symlink_metadata(&self.socket) {
            Ok(metadata) => {
                // SAFETY: geteuid has no arguments and accesses no caller memory.
                if !metadata.file_type().is_socket()
                    || metadata.uid() != unsafe { libc::geteuid() }
                    || metadata.mode() & 0o077 != 0
                {
                    return Err(unavailable(
                        "通信先がこのユーザー専用のソケットではありません",
                    ));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(unavailable(format!("通信先を確認できません: {error}"))),
        }
        let stream = match service::connect_bounded(&self.socket, Duration::from_secs(2)) {
            Ok(stream) => stream,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
                ) =>
            {
                return Ok(None);
            }
            Err(error) => return Err(unavailable(format!("Workflowに接続できません: {error}"))),
        };
        if !service::same_user(&stream) {
            return Err(unavailable(
                "Workflow制御サービスの所有ユーザーが異なります",
            ));
        }
        Ok(Some(stream))
    }

    fn exchange(
        &self,
        mut stream: UnixStream,
        request: &Request,
    ) -> Result<Response, CommandError> {
        let bytes = serde_json::to_vec(request).map_err(|error| {
            CommandError::new(CommandErrorCode::InvalidRequest, error.to_string())
        })?;
        if bytes.len() > service::MAX_REQUEST_BYTES {
            return Err(CommandError::new(
                CommandErrorCode::InvalidRequest,
                "送信する操作がWorkflow通信上限を超えています",
            ));
        }
        let unknown = || {
            uncertain(
                "操作の応答を確認できません。再送せず元の要求IDでreceiptを照会してください",
                request.mutates(),
            )
        };
        service::write_bounded(&mut stream, &bytes, Duration::from_secs(5))
            .map_err(|_| unknown())?;
        stream
            .shutdown(std::net::Shutdown::Write)
            .map_err(|_| unknown())?;
        let bytes = service::read_bounded(
            &mut stream,
            service::COMMAND_TIMEOUT + Duration::from_secs(7),
            service::MAX_RESPONSE_BYTES,
        )
        .map_err(|_| unknown())?;
        let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| unknown())?;
        if value
            .get("protocol_version")
            .and_then(serde_json::Value::as_u64)
            != Some(PROTOCOL_VERSION as u64)
        {
            return Err(uncertain(
                "Workflow制御サービスのプロトコル版が異なります。同じ版に更新して再接続してください",
                request.mutates(),
            ));
        }
        let response: Response = serde_json::from_value(value).map_err(|_| unknown())?;
        if (response.error.is_some() && (response.view.is_some() || response.receipt.is_some()))
            || (!matches!(request, Request::Status { .. }) && response.view.is_some())
        {
            return Err(unknown());
        }
        for receipt in response.receipt.iter().chain(
            response
                .error
                .iter()
                .filter_map(|error| error.receipt.as_deref()),
        ) {
            let matches_request = match request {
                Request::Submit { command, .. } => {
                    receipt.request_id == command.request_id
                        && command
                            .digest()
                            .is_ok_and(|digest| receipt.request_digest == digest)
                }
                Request::Receipt { request_id, .. } => receipt.request_id == *request_id,
                Request::Status { .. } => false,
            };
            if receipt.validate().is_err() || !matches_request {
                return Err(uncertain(
                    "応答のreceiptの形式または要求との対応が不正です。元の要求IDで照会してください",
                    request.mutates(),
                ));
            }
        }
        if let Some(error) = response.error {
            return Err(error);
        }
        Ok(response)
    }

    fn call(&self, request: &Request) -> Result<Response, CommandError> {
        let stream = self.connect()?.ok_or_else(|| {
            unavailable(
                "Workflow制御サービスが動作していません。Workflowを開くかserveを起動してください",
            )
        })?;
        self.exchange(stream, request)
    }

    fn check_view(&self, response: Response) -> Result<View, CommandError> {
        let view = response
            .view
            .ok_or_else(|| unavailable("応答にWorkflowの状態がありません"))?;
        if self
            .repository
            .as_ref()
            .is_some_and(|expected| expected != &view.repository)
        {
            return Err(unavailable(
                "Workflow制御サービスのリポジトリが一致しません",
            ));
        }
        Ok(view)
    }

    /// Only an absent/refused endpoint permits owner election. An invalid,
    /// incompatible or unresponsive live service must not create a second one.
    fn discover(&self) -> Result<Option<View>, CommandError> {
        let Some(stream) = self.connect()? else {
            return Ok(None);
        };
        self.check_view(self.exchange(
            stream,
            &Request::Status {
                protocol_version: PROTOCOL_VERSION,
            },
        )?)
        .map(Some)
    }

    pub fn status(&self) -> Result<View, CommandError> {
        self.check_view(self.call(&Request::Status {
            protocol_version: PROTOCOL_VERSION,
        })?)
    }

    pub fn submit(&self, command: CommandRequest) -> Result<CommandReceipt, CommandError> {
        command.digest()?;
        let response = match self.call(&Request::Submit {
            protocol_version: PROTOCOL_VERSION,
            command: Box::new(command),
        }) {
            Ok(response) => response,
            Err(error) => {
                // Start can be durably completed while its adapter effects
                // outlast the response deadline. A validated receipt is the
                // acceptance authority even when attached to a timeout error.
                return match error.receipt.as_deref() {
                    Some(receipt) => receipt.replay(),
                    None => Err(error),
                };
            }
        };
        let receipt = response.receipt.ok_or_else(|| {
            uncertain(
                "応答に操作receiptがありません。元の要求IDで照会してください",
                true,
            )
        })?;
        receipt.replay()
    }

    pub fn receipt(&self, request_id: &str) -> Result<Option<CommandReceipt>, CommandError> {
        if !crate::model::valid_id(request_id) {
            return Err(CommandError::new(
                CommandErrorCode::InvalidRequest,
                "要求IDの形式が不正です",
            ));
        }
        let response = self.call(&Request::Receipt {
            protocol_version: PROTOCOL_VERSION,
            request_id: request_id.into(),
        })?;
        Ok(response.receipt)
    }
}

fn request_id() -> String {
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    format!(
        "gui-{millis}-{}-{}",
        std::process::id(),
        SERIAL.fetch_add(1, Ordering::Relaxed)
    )
}

fn command(view: &View, intent: Intent) -> CommandRequest {
    CommandRequest {
        schema_version: COMMAND_SCHEMA_VERSION,
        request_id: request_id(),
        expected_version: view.version,
        expected_run_id: view.run.as_ref().map(|run| run.id.clone()),
        expected_planning_id: view.planning.as_ref().map(|planning| planning.id.clone()),
        intent,
    }
}

struct Views {
    pending: Option<View>,
    displayed: Option<View>,
}

struct Shared {
    commands: mpsc::SyncSender<ClientCommand>,
    views: Arc<Mutex<Views>>,
    thread: Mutex<Option<std::thread::JoinHandle<Result<(), String>>>>,
}

enum ClientCommand {
    Submit(Box<CommandRequest>),
    Finish,
}

enum Mode {
    Owner {
        channel: runner::Channel,
        server: Server,
    },
    Remote(Client),
    Observer {
        channel: runner::Channel,
        client: Client,
    },
}

fn await_submission(
    channel: &runner::Channel,
    receiver: mpsc::Receiver<Result<CommandReceipt, CommandError>>,
    request_id: &str,
    request_digest: &str,
    timeout: Duration,
) -> Result<CommandReceipt, CommandError> {
    match receiver.recv_timeout(timeout) {
        Ok(result) => result,
        Err(_) => {
            // Start publishes its durable acceptance before adapter effects.
            // A slow adapter must not make an owning window report a known
            // completed command as uncertain while remote clients see success.
            if let Some(receipt) = channel.receipt(request_id)
                && receipt.validate().is_ok()
                && receipt.request_id == request_id
                && receipt.request_digest == request_digest
            {
                return receipt.replay();
            }
            Err(uncertain(
                format!(
                    "操作の結果を確認できません。要求ID {request_id} のreceiptを照会してください"
                ),
                true,
            ))
        }
    }
}

impl Mode {
    fn refresh(
        &mut self,
        reconnect: impl FnOnce() -> Result<Self, String>,
    ) -> Result<View, CommandError> {
        let replacement = match self {
            Self::Remote(client) => match client.discover()? {
                Some(view) => return Ok(view),
                None => Some(reconnect().map_err(unavailable)?),
            },
            Self::Observer { channel, client } => {
                if channel.snapshot().is_some_and(|view| view.can_control) {
                    // Legacy read-only observers can acquire the runner lease
                    // later. Publish the same runner before exposing control.
                    Some(Self::Owner {
                        server: Server::start_at(channel.clone(), client.socket.clone())
                            .map_err(unavailable)?,
                        channel: channel.clone(),
                    })
                } else if client.discover()?.is_some() {
                    Some(Self::Remote(client.clone()))
                } else {
                    None
                }
            }
            Self::Owner { .. } => None,
        };
        if let Some(mode) = replacement {
            *self = mode;
        }
        self.status()
    }

    fn status(&self) -> Result<View, CommandError> {
        match self {
            Self::Owner { channel, .. } | Self::Observer { channel, .. } => channel
                .snapshot()
                .ok_or_else(|| unavailable("Workflowの状態を取得できません")),
            Self::Remote(client) => client.status(),
        }
    }

    fn submit(&self, command: CommandRequest) -> Result<CommandReceipt, CommandError> {
        match self {
            Self::Owner { channel, .. } | Self::Observer { channel, .. } => {
                let request_id = command.request_id.clone();
                let digest = command.digest()?;
                let receiver = channel.submit(command)?;
                await_submission(
                    channel,
                    receiver,
                    &request_id,
                    &digest,
                    service::COMMAND_TIMEOUT,
                )
            }
            Self::Remote(client) => client.submit(command),
        }
    }

    fn finish(self) -> Result<(), String> {
        match self {
            Self::Owner { channel, server } => {
                let result = channel.finish_autonomous();
                let stopped = server.stop();
                result.and(stopped)
            }
            Self::Observer { channel, .. } => channel.finish_autonomous(),
            // A proxy window owns only its transport worker, never the runner.
            Self::Remote(_) => Ok(()),
        }
    }
}

fn initialize(repository: PathBuf, deferred: bool) -> Result<Mode, String> {
    let repository = git::repository(&repository)?;
    let client = Client::new(&repository)?;
    if client
        .discover()
        .map_err(|error| error.to_string())?
        .is_some()
    {
        return Ok(Mode::Remote(client));
    }
    let channel = if deferred {
        runner::Channel::open_deferred(repository, || {})?
    } else {
        runner::Channel::open(repository, || {})?
    };
    if channel.snapshot().is_some_and(|view| view.can_control) {
        let server = Server::start(channel.clone())?;
        return Ok(Mode::Owner { channel, server });
    }
    // Another new window may have obtained the runner lease but not yet bound
    // its endpoint. An older binary may own only the runner: stay read-only.
    for _ in 0..20 {
        if client
            .discover()
            .map_err(|error| error.to_string())?
            .is_some()
        {
            drop(channel);
            return Ok(Mode::Remote(client));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(Mode::Observer { channel, client })
}

fn command_notice(is_save: bool, request_id: &str, error: CommandError) -> String {
    let message = if error.code == CommandErrorCode::OutcomeUnknown {
        format!("{}（要求ID: {request_id}）", error.message)
    } else {
        error.message
    };
    if is_save {
        format!("保存できません: {message}")
    } else {
        message
    }
}

fn publish(views: &Mutex<Views>, wake: &dyn Fn(), view: View) {
    if let Ok(mut views) = views.lock() {
        views.pending = Some(view);
    }
    wake();
}

/// A window-local command queue. `act_at` captures exactly the state the UI
/// displayed; a later background update cannot retarget a pending action.
#[derive(Clone)]
pub struct Channel(Arc<Shared>);

impl Channel {
    pub fn open(
        repository: PathBuf,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self, String> {
        Self::open_mode(repository, false, wake)
    }

    pub fn open_deferred(
        repository: PathBuf,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self, String> {
        Self::open_mode(repository, true, wake)
    }

    fn open_mode(
        repository: PathBuf,
        deferred: bool,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let initial = View {
            repository: repository.clone(),
            definition: WorkflowDefinition::standard(),
            version: 0,
            run: None,
            connection: Connection::Connecting,
            notice: None,
            can_control: false,
            deferred,
            presets: Vec::new(),
            planning: None,
        };
        let views = Arc::new(Mutex::new(Views {
            pending: Some(initial.clone()),
            displayed: None,
        }));
        let (commands, receive) = mpsc::sync_channel(64);
        let state = Arc::clone(&views);
        let thread = std::thread::Builder::new()
            .name("workflow-client".into())
            .spawn(move || {
                let mut last = initial;
                let mut mode = match initialize(repository.clone(), deferred) {
                    Ok(mode) => mode,
                    Err(message) => {
                        last.connection = Connection::Disconnected(message.clone());
                        last.notice = Some(message);
                        publish(&state, &wake, last);
                        return Ok(());
                    }
                };
                let mut notice: Option<String> = None;
                let mut defer_recovery = deferred;
                loop {
                    let resume_deferred = defer_recovery || last.deferred;
                    match mode.refresh(|| initialize(repository.clone(), resume_deferred)) {
                        Ok(mut view) => {
                            if let Some(message) = &notice {
                                view.notice = Some(message.clone());
                            }
                            last = view;
                        }
                        Err(error) => {
                            last.can_control = false;
                            last.connection = Connection::Disconnected(error.message.clone());
                            last.notice = Some(error.message);
                        }
                    }
                    publish(&state, &wake, last.clone());
                    match receive.recv_timeout(Duration::from_secs(1)) {
                        Ok(ClientCommand::Submit(request)) => {
                            let is_save = matches!(request.intent, Intent::Save { .. });
                            let releases_handoff =
                                matches!(request.intent, Intent::Start { .. } | Intent::Resume);
                            let request_id = request.request_id.clone();
                            notice = match mode.submit(*request) {
                                Ok(_) => {
                                    if releases_handoff {
                                        defer_recovery = false;
                                    }
                                    None
                                }
                                Err(error) => Some(command_notice(is_save, &request_id, error)),
                            };
                        }
                        Ok(ClientCommand::Finish) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                            return mode.finish();
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                    }
                }
            })
            .map_err(|error| format!("Workflow接続スレッドを開始できません: {error}"))?;
        Ok(Self(Arc::new(Shared {
            commands,
            views,
            thread: Mutex::new(Some(thread)),
        })))
    }

    pub fn poll(&self) -> Option<View> {
        let mut views = self.0.views.lock().ok()?;
        let view = views.pending.take()?;
        views.displayed = Some(view.clone());
        Some(view)
    }

    pub fn act_at(&self, view: &View, intent: Intent) -> Result<(), String> {
        if !view.can_control {
            return Err("Workflow制御サービスへの接続を確認してください".into());
        }
        let request = command(view, intent);
        request.digest().map_err(|error| error.to_string())?;
        self.0
            .commands
            .try_send(ClientCommand::Submit(Box::new(request)))
            .map_err(|error| match error {
                mpsc::TrySendError::Full(_) => {
                    "操作の待ち行列がいっぱいです。結果を確認してから操作してください".into()
                }
                mpsc::TrySendError::Disconnected(_) => {
                    "Workflow制御サービスとの接続が終了しました".into()
                }
            })
    }

    pub fn act(&self, intent: Intent) -> Result<(), String> {
        let view = self
            .0
            .views
            .lock()
            .map_err(|_| "表示状態を取得できません")?
            .displayed
            .clone()
            .ok_or("Workflowの表示状態をまだ取得できません")?;
        self.act_at(&view, intent)
    }

    pub fn finish_autonomous(self) -> Result<(), String> {
        // This is called after the native event loop returns, so waiting for
        // earlier queued commands cannot block text editing or painting.
        let _ = self.0.commands.send(ClientCommand::Finish);
        let thread = self
            .0
            .thread
            .lock()
            .map_err(|_| "接続スレッドの状態を取得できません")?
            .take();
        match thread {
            Some(thread) => thread
                .join()
                .map_err(|_| "Workflow接続スレッドが予期せず終了しました".to_owned())?,
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::CommandStatus;

    fn request() -> CommandRequest {
        CommandRequest {
            schema_version: COMMAND_SCHEMA_VERSION,
            request_id: "receipt-response".into(),
            expected_version: 1,
            expected_run_id: None,
            expected_planning_id: None,
            intent: Intent::Pause,
        }
    }

    fn receipt(status: CommandStatus) -> CommandReceipt {
        let request = request();
        let mut receipt = CommandReceipt::new(&request, request.digest().unwrap(), 10);
        receipt.status = status;
        receipt.version = 2;
        receipt
    }

    fn response(receipt: &CommandReceipt, as_error: bool) -> serde_json::Value {
        if as_error {
            serde_json::json!({
                "protocol_version": PROTOCOL_VERSION,
                "error": {
                    "code": "outcome_unknown",
                    "message": "The command response timed out",
                    "receipt": receipt,
                },
            })
        } else {
            serde_json::json!({
                "protocol_version": PROTOCOL_VERSION,
                "receipt": receipt,
            })
        }
    }

    fn with_response<T>(response: serde_json::Value, call: impl FnOnce(Client) -> T) -> T {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let socket = temp.path().canonicalize().unwrap().join("reply.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600)).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let bytes = service::read_bounded(
                &mut stream,
                Duration::from_secs(2),
                service::MAX_REQUEST_BYTES,
            )
            .unwrap();
            serde_json::from_slice::<Request>(&bytes).unwrap();
            service::write_bounded(
                &mut stream,
                &serde_json::to_vec(&response).unwrap(),
                Duration::from_secs(2),
            )
            .unwrap();
        });
        let result = call(Client::at(socket));
        server.join().unwrap();
        result
    }

    fn local_channel(receipt: CommandReceipt) -> (tempfile::TempDir, runner::Channel) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let repository = root.join("repo");
        std::fs::create_dir(&repository).unwrap();
        git::command(&repository, &["init", "-q"]).unwrap();
        let state = root.join("state");
        crate::store::Store::open(state.clone())
            .unwrap()
            .save_command(0, &WorkflowDefinition::standard(), None, receipt)
            .unwrap();
        let channel = runner::Channel::open_in(repository, state, || {}).unwrap();
        (temp, channel)
    }

    #[test]
    fn local_submission_recovers_durable_outcomes_after_timeout_or_response_loss() {
        for status in [
            CommandStatus::Completed,
            CommandStatus::Rejected,
            CommandStatus::Dispatching,
            CommandStatus::Uncertain,
        ] {
            let (_temp, channel) = local_channel(receipt(status));
            let request = request();
            let digest = request.digest().unwrap();
            let saved = channel.receipt(&request.request_id).unwrap();
            let version = channel.snapshot().unwrap().version;
            for disconnected in [false, true] {
                let (reply, receive) = mpsc::channel();
                let reply = if disconnected {
                    drop(reply);
                    None
                } else {
                    Some(reply)
                };
                let result = await_submission(
                    &channel,
                    receive,
                    &request.request_id,
                    &digest,
                    Duration::ZERO,
                );
                if status == CommandStatus::Completed {
                    assert_eq!(result.unwrap(), saved);
                } else {
                    let error = result.unwrap_err();
                    assert_eq!(
                        error.code,
                        if status == CommandStatus::Rejected {
                            CommandErrorCode::InvalidRequest
                        } else {
                            CommandErrorCode::OutcomeUnknown
                        }
                    );
                    assert_eq!(error.receipt.as_deref(), Some(&saved));
                }
                drop(reply);
                assert_eq!(channel.snapshot().unwrap().version, version);
                assert_eq!(channel.receipt(&request.request_id), Some(saved.clone()));
            }
            channel.finish_autonomous().unwrap();
        }
    }

    #[test]
    fn local_submission_does_not_recover_another_payload_or_replace_a_refusal() {
        let (_temp, channel) = local_channel(receipt(CommandStatus::Completed));
        let mut conflicting = request();
        conflicting.intent = Intent::Cancel;
        let digest = conflicting.digest().unwrap();
        let version = channel.snapshot().unwrap().version;
        for request_id in [conflicting.request_id.as_str(), "missing-request"] {
            let (_reply, receive) = mpsc::channel();
            let error = await_submission(&channel, receive, request_id, &digest, Duration::ZERO)
                .unwrap_err();
            assert_eq!(error.code, CommandErrorCode::OutcomeUnknown);
            assert!(error.receipt.is_none());
        }
        let receive = channel.submit(conflicting.clone()).unwrap();
        let error = await_submission(
            &channel,
            receive,
            &conflicting.request_id,
            &digest,
            Duration::from_secs(2),
        )
        .unwrap_err();
        assert_eq!(error.code, CommandErrorCode::Conflict);
        assert!(error.receipt.is_none());
        assert_eq!(channel.snapshot().unwrap().version, version);
        channel.finish_autonomous().unwrap();
    }

    #[test]
    fn submit_classifies_receipts_in_both_success_and_error_responses() {
        for status in [
            CommandStatus::Completed,
            CommandStatus::Rejected,
            CommandStatus::Dispatching,
            CommandStatus::Uncertain,
        ] {
            for as_error in [false, true] {
                let receipt = receipt(status);
                let result = with_response(response(&receipt, as_error), |client| {
                    client.submit(request())
                });
                if status == CommandStatus::Completed {
                    assert_eq!(result.unwrap(), receipt);
                } else {
                    let error = result.unwrap_err();
                    assert_eq!(
                        error.code,
                        if status == CommandStatus::Rejected {
                            CommandErrorCode::InvalidRequest
                        } else {
                            CommandErrorCode::OutcomeUnknown
                        }
                    );
                    assert_eq!(error.receipt.as_deref(), Some(&receipt));
                }
            }
        }
    }

    #[test]
    fn submit_does_not_trust_another_requests_receipt_or_unsupported_schema() {
        for field in ["request_id", "request_digest", "schema_version"] {
            for as_error in [false, true] {
                let mut receipt = receipt(CommandStatus::Completed);
                match field {
                    "request_id" => receipt.request_id = "another-request".into(),
                    "request_digest" => receipt.request_digest = "0".repeat(64),
                    "schema_version" => receipt.schema_version += 1,
                    _ => unreachable!(),
                }
                let error = with_response(response(&receipt, as_error), |client| {
                    client.submit(request())
                })
                .unwrap_err();
                assert_eq!(error.code, CommandErrorCode::OutcomeUnknown, "{field}");
                assert!(
                    error.receipt.is_none(),
                    "an invalid receipt must not escape"
                );
            }
        }
    }

    #[test]
    fn malformed_receipts_leave_submission_outcomes_unknown() {
        for (field, value) in [
            ("version", serde_json::json!(0)),
            ("updated_at", serde_json::json!(9)),
            ("run_id", serde_json::json!("../other-run")),
            ("status", serde_json::json!("future-status")),
        ] {
            for as_error in [false, true] {
                let mut response = response(&receipt(CommandStatus::Completed), as_error);
                let receipt = if as_error {
                    &mut response["error"]["receipt"]
                } else {
                    &mut response["receipt"]
                };
                receipt[field] = value.clone();
                let error = with_response(response, |client| client.submit(request())).unwrap_err();
                assert_eq!(error.code, CommandErrorCode::OutcomeUnknown, "{field}");
                assert!(error.receipt.is_none());
            }
        }
    }

    #[test]
    fn contradictory_success_and_error_payloads_do_not_establish_acceptance() {
        let receipt = receipt(CommandStatus::Completed);
        let mut response = response(&receipt, true);
        response["receipt"] = serde_json::to_value(receipt).unwrap();
        let error = with_response(response, |client| client.submit(request())).unwrap_err();
        assert_eq!(error.code, CommandErrorCode::OutcomeUnknown);
        assert!(error.receipt.is_none());
    }

    #[test]
    fn receipt_lookup_returns_valid_statuses_without_reclassifying_them() {
        for status in [
            CommandStatus::Completed,
            CommandStatus::Rejected,
            CommandStatus::Dispatching,
            CommandStatus::Uncertain,
        ] {
            let receipt = receipt(status);
            let found = with_response(response(&receipt, false), |client| {
                client.receipt(&receipt.request_id)
            })
            .unwrap();
            assert_eq!(found, Some(receipt));
        }
        let missing = with_response(
            serde_json::json!({ "protocol_version": PROTOCOL_VERSION }),
            |client| client.receipt("not-found"),
        )
        .unwrap();
        assert_eq!(missing, None);
    }

    #[test]
    fn receipt_lookup_refuses_invalid_receipts_including_error_details() {
        for field in ["request_id", "request_digest", "schema_version", "version"] {
            for as_error in [false, true] {
                let mut receipt = receipt(CommandStatus::Completed);
                match field {
                    "request_id" => receipt.request_id = "another-request".into(),
                    "request_digest" => receipt.request_digest = "not-a-digest".into(),
                    "schema_version" => receipt.schema_version += 1,
                    "version" => receipt.version = 0,
                    _ => unreachable!(),
                }
                let error = with_response(response(&receipt, as_error), |client| {
                    client.receipt("receipt-response")
                })
                .unwrap_err();
                assert_eq!(error.code, CommandErrorCode::Unavailable, "{field}");
                assert!(error.receipt.is_none());
            }
        }
    }

    #[test]
    fn receipt_lookup_does_not_treat_a_status_response_as_a_missing_receipt() {
        let view = View {
            repository: PathBuf::from("/project"),
            definition: WorkflowDefinition::standard(),
            version: 7,
            run: None,
            connection: Connection::Connected,
            notice: None,
            can_control: true,
            deferred: true,
            presets: Vec::new(),
            planning: None,
        };
        let error = with_response(
            serde_json::json!({ "protocol_version": PROTOCOL_VERSION, "view": view }),
            |client| client.receipt("receipt-response"),
        )
        .unwrap_err();
        assert_eq!(error.code, CommandErrorCode::Unavailable);
        assert!(error.receipt.is_none());
    }

    #[test]
    fn every_save_failure_clears_the_native_pending_save_without_losing_the_id() {
        for code in [
            CommandErrorCode::Conflict,
            CommandErrorCode::Unavailable,
            CommandErrorCode::Storage,
            CommandErrorCode::OutcomeUnknown,
        ] {
            let notice =
                command_notice(true, "save-42", CommandError::new(code, "確認してください"));
            assert!(notice.starts_with("保存できません:"));
            if code == CommandErrorCode::OutcomeUnknown {
                assert!(notice.contains("save-42"));
            }
        }
    }

    #[test]
    fn absent_remote_endpoint_reconnects_without_replaying_a_command() {
        let temp = tempfile::tempdir().unwrap();
        let socket = temp.path().canonicalize().unwrap().join("absent.sock");
        let mut mode = Mode::Remote(Client::at(socket));
        let called = std::sync::atomic::AtomicBool::new(false);
        let error = mode
            .refresh(|| {
                called.store(true, Ordering::Release);
                Err("new owner unavailable".into())
            })
            .unwrap_err();
        assert!(called.load(Ordering::Acquire));
        assert_eq!(error.code, CommandErrorCode::Unavailable);
    }

    #[test]
    fn invalid_remote_endpoint_never_elects_a_replacement_owner() {
        let temp = tempfile::tempdir().unwrap();
        let socket = temp.path().canonicalize().unwrap().join("not-a-socket");
        std::fs::write(&socket, b"preserve").unwrap();
        let mut mode = Mode::Remote(Client::at(socket.clone()));
        let called = std::sync::atomic::AtomicBool::new(false);
        assert!(
            mode.refresh(|| {
                called.store(true, Ordering::Release);
                Err("must not be called".into())
            })
            .is_err()
        );
        assert!(!called.load(Ordering::Acquire));
        assert_eq!(std::fs::read(socket).unwrap(), b"preserve");
    }

    #[test]
    fn native_commands_bind_to_the_displayed_revision() {
        let view = View {
            repository: PathBuf::from("/project"),
            definition: WorkflowDefinition::standard(),
            version: 7,
            run: None,
            connection: Connection::Connected,
            notice: None,
            can_control: true,
            deferred: true,
            presets: Vec::new(),
            planning: None,
        };
        let request = command(&view, Intent::Pause);
        let mut updated = view;
        updated.version = 8;
        assert_eq!(request.expected_version, 7);
        assert_eq!(command(&updated, Intent::Pause).expected_version, 8);
        assert_ne!(
            request.request_id,
            command(&updated, Intent::Pause).request_id
        );
    }

    #[test]
    fn response_loss_reports_uncertainty_without_resending() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let socket = root.join("c.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600)).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let bytes = service::read_bounded(
                &mut stream,
                Duration::from_secs(1),
                service::MAX_REQUEST_BYTES,
            )
            .unwrap();
            assert!(matches!(
                serde_json::from_slice::<Request>(&bytes).unwrap(),
                Request::Submit { .. }
            ));
            // Closing without an ACK must not cause a second connection.
        });
        let error = Client::at(socket)
            .submit(CommandRequest {
                schema_version: COMMAND_SCHEMA_VERSION,
                request_id: "lost-response".into(),
                expected_version: 1,
                expected_run_id: None,
                expected_planning_id: None,
                intent: Intent::Pause,
            })
            .unwrap_err();
        assert_eq!(error.code, CommandErrorCode::OutcomeUnknown);
        server.join().unwrap();
    }
}
