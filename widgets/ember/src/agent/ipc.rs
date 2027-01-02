//! What Ember's agent backend needs from Noa, as a trait ([`Noa`]), and that
//! trait over Noa's control server ([`IpcConnect`] / [`IpcNoa`], `noa-ipc`).
//! Adapted from `widgets/discussion/src/live/ipc.rs` (D12): the backend sees
//! only the trait, so its tests run against a fake Noa.

use std::path::{Path, PathBuf};
use std::time::Duration;

use noa_ipc::{
    Client, ClientError, EventKind, Notification, Panel, Scope, ScopeSet, SendTextOptions,
    SpawnConfig, SpawnParams, SplitPlacement, TextSource, WireId,
};

use crate::model::NoaStatus;

/// JSON-RPC codes the backend tells apart (as `noa +ctl` does,
/// crates/noa-app/src/ctl.rs).
const RPC_UNKNOWN_PANE: i64 = -32002;
const RPC_PANE_CLOSED: i64 = -32004;
/// A paste refused with `requirePasteMode`: nothing was written.
const RPC_NOT_READY: i64 = -32010;
/// `maxChildren` reached on the board (`LimitReached`).
const RPC_LIMIT_REACHED: i64 = -32011;
/// How many floats a board holds (`MAX_STOWED_PER_BOARD`).
pub const BOARD_CAPACITY: u32 = 20;
const SCREEN_MAX_BYTES: usize = 8192;

pub const SCOPES_MISSING: &str =
    "エンバーにはエージェントの起動と入力が必要です（server-scopes = read,control,input）";
pub const BOARD_UNSUPPORTED: &str =
    "この Noa はボードのタブに対応していません（0.9.16 以降が必要です）。Noa を更新してください";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoaError {
    /// The connection is gone; reconnect.
    Link(String),
    /// The pane is gone: closed, or its program exited.
    PaneGone,
    /// A paste was refused because the pane has not enabled bracketed paste
    /// yet. Nothing was written.
    NotReady,
    /// The board already holds [`BOARD_CAPACITY`] panes.
    Full,
    /// The request timed out: whether Noa carried it out is unknown (a
    /// paste may have been typed).
    Unknown(String),
    /// Noa refused the request; the connection is fine.
    Refused(String),
}

impl std::fmt::Display for NoaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NoaError::Link(why) => write!(f, "Noa との接続が切れました: {why}"),
            NoaError::PaneGone => f.write_str("ペインが閉じています"),
            NoaError::NotReady => f.write_str("ペインがまだ貼り付けを受け付けていません"),
            NoaError::Full => write!(
                f,
                "エンバーのボードが満杯です（{BOARD_CAPACITY} 枚）。ボードの不要なペインを閉じてから依頼し直してください"
            ),
            NoaError::Unknown(why) => {
                write!(f, "Noa の応答がありません（実行されたかは不明）: {why}")
            }
            NoaError::Refused(why) => f.write_str(why),
        }
    }
}

/// Why a connection could not be opened, as readiness (D10) reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectError {
    pub status: NoaStatus,
    pub detail: String,
}

impl ConnectError {
    pub fn new(status: NoaStatus, detail: impl Into<String>) -> Self {
        Self {
            status,
            detail: detail.into(),
        }
    }
}

/// A pane, as far as the backend cares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneView {
    pub pane_id: u64,
    /// The board it is stowed on (`Panel.parentPaneId`).
    pub parent_pane_id: Option<u64>,
    pub label: Option<String>,
    /// `running` / `permission` / `input` / `finished` / `error`
    /// (`Panel.agent.state`).
    pub agent_state: Option<String>,
    /// How many reports the agent has made (`Panel.agent.seq`).
    pub agent_seq: u64,
    /// `permission` or `question` (`Panel.agent.blocked`).
    pub agent_blocked: Option<String>,
    /// e.g. `trust this folder` (`Panel.agent.detail`).
    pub agent_detail: Option<String>,
    /// `claude` / `codex` / `agy`, from the foreground process name
    /// (`Panel.agent.kind`).
    pub agent_kind: Option<String>,
    /// The pane's working directory (`Panel.cwd`).
    pub cwd: Option<String>,
    /// The pane child's `NOA_SURFACE_ID` (`Panel.surfaceId`): unlike the
    /// numeric id, it is not reused by a restarted Noa.
    pub surface_id: Option<String>,
}

impl PaneView {
    pub fn placeholder(pane_id: u64, parent: u64, label: &str) -> Self {
        Self {
            pane_id,
            parent_pane_id: Some(parent),
            label: Some(label.to_owned()),
            agent_state: None,
            agent_seq: 0,
            agent_blocked: None,
            agent_detail: None,
            agent_kind: None,
            cwd: None,
            surface_id: None,
        }
    }

    /// The agent waits for input: `input` without `blocked`, or `finished`.
    pub fn idle(&self) -> bool {
        self.agent_seq > 0
            && self.agent_blocked.is_none()
            && matches!(self.agent_state.as_deref(), Some("input" | "finished"))
    }

    /// The agent works on a turn.
    pub fn busy(&self) -> bool {
        self.agent_seq > 0 && self.agent_state.as_deref() == Some("running")
    }

    /// The agent is held on a prompt the user must answer.
    pub fn held(&self) -> bool {
        self.agent_seq > 0
            && (self.agent_blocked.is_some() || self.agent_state.as_deref() == Some("permission"))
    }
}

/// What one `noa.stateChanged` said.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Changes {
    pub panes: Vec<PaneView>,
    pub removed: Vec<u64>,
    /// Earlier notifications were lost: list the panes again.
    pub dropped: bool,
}

/// What a new float runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneSpec {
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>,
    pub label: String,
}

/// The Noa the backend talks to over one connection.
pub trait Noa {
    /// The server's per-process instance id (`noa.hello`
    /// `serverInstanceId`); empty from a server that predates it. Pane ids
    /// restart at 1 in a new Noa process, so remembered panes are only
    /// valid under the same instance.
    fn instance(&self) -> String;
    fn panes(&mut self) -> Result<Vec<PaneView>, NoaError>;
    /// The next state change, waiting up to `wait`; `None` when none came.
    fn changes(&mut self, wait: Duration) -> Result<Option<Changes>, NoaError>;
    /// Opens a board tab (`noa.newTab` `board: true`) in `cwd`. D6: the read
    /// board never auto-approves; the change board does (`auto_approve`).
    /// Auto approval is per tab, so the two tiers need two boards.
    fn open_board(&mut self, cwd: &Path, auto_approve: bool) -> Result<u64, NoaError>;
    /// Whether `board`'s tab auto-approves now, as Noa reports it; `None`
    /// when Noa does not say. The user can toggle it at any time, so a
    /// board is put to use again only when this confirms the setting its
    /// tier needs (review 2 #12).
    fn board_auto_approve(&mut self, board: u64) -> Result<Option<bool>, NoaError>;
    /// Starts a float stowed on `board`; keyboard focus stays where it was.
    fn spawn_float(&mut self, board: u64, spec: &PaneSpec) -> Result<u64, NoaError>;
    /// Whether `pane` takes a paste as one (it has enabled bracketed paste).
    fn paste_ready(&mut self, pane: u64) -> Result<bool, NoaError>;
    /// The text `pane` shows.
    fn screen(&mut self, pane: u64) -> Result<String, NoaError>;
    /// Types `text` into `pane`, as one bracketed paste with `paste` (refused
    /// with [`NoaError::NotReady`] until the pane has enabled paste mode),
    /// else as raw bytes. Either way it is refused with
    /// [`NoaError::NotReady`], writing nothing, when the pane's foreground
    /// process is a plain shell: text meant for an agent would run there.
    fn type_text(&mut self, pane: u64, text: &str, paste: bool) -> Result<(), NoaError>;
    fn close_pane(&mut self, pane: u64) -> Result<(), NoaError>;
    /// Brings `pane` forward (`noa.focusPane`).
    fn focus_pane(&mut self, pane: u64) -> Result<(), NoaError>;
}

/// Opens connections to Noa; the backend calls it again after a lost one.
pub trait Connect {
    type Conn: Noa;
    fn connect(&mut self) -> Result<Self::Conn, ConnectError>;
}

/// [`Connect`] to the running Noa's control server, found the way Discussion
/// finds it: the config's bind/port and token.
#[derive(Debug, Default)]
pub struct IpcConnect;

pub struct IpcNoa {
    client: Client,
}

impl IpcConnect {
    fn client() -> Result<Client, ConnectError> {
        let (config, _diagnostics) = noa_config::load_startup_config(
            noa_config::ConfigOverrides::default(),
        )
        .map_err(|err| {
            ConnectError::new(NoaStatus::Unreachable, format!("設定を読めません: {err:#}"))
        })?;
        if !config.server_enable {
            return Err(ConnectError::new(
                NoaStatus::ServerOff,
                "Noa の操作サーバーが無効です（server-enable = true が必要）",
            ));
        }
        let token = match config.server_token.filter(|token| !token.trim().is_empty()) {
            Some(token) => token,
            None => {
                let path = noa_config::server_token_path().ok_or_else(|| {
                    ConnectError::new(NoaStatus::Unreachable, "トークンの場所がわかりません")
                })?;
                std::fs::read_to_string(&path)
                    .map(|token| token.trim().to_owned())
                    .ok()
                    .filter(|token| !token.is_empty())
                    .ok_or_else(|| {
                        ConnectError::new(
                            NoaStatus::Unreachable,
                            format!(
                                "トークンがありません（{}）。Noa が起動しているか確認してください",
                                path.display()
                            ),
                        )
                    })?
            }
        };
        let url = control_url(&config.server_bind, config.server_port);
        let scopes = ScopeSet::from_strings(["read", "control", "input"]);
        let client = match Client::connect(&url, &token, scopes) {
            Ok(client) => client,
            Err(ClientError::Rpc { .. }) => {
                return Err(ConnectError::new(NoaStatus::ScopesMissing, SCOPES_MISSING));
            }
            Err(other) => {
                return Err(ConnectError::new(
                    NoaStatus::Unreachable,
                    format!("{url} に接続できません: {other}"),
                ));
            }
        };
        let granted = client.granted_scopes();
        if !granted.contains(Scope::Control) || !granted.contains(Scope::Input) {
            return Err(ConnectError::new(NoaStatus::ScopesMissing, SCOPES_MISSING));
        }
        if !client.supports_board_tab() {
            return Err(ConnectError::new(NoaStatus::Unreachable, BOARD_UNSUPPORTED));
        }
        Ok(client)
    }

    /// A one-off check for readiness (D10); the connection is closed again.
    pub fn probe() -> Result<(), ConnectError> {
        Self::client().map(drop)
    }
}

impl Connect for IpcConnect {
    type Conn = IpcNoa;

    fn connect(&mut self) -> Result<IpcNoa, ConnectError> {
        let mut client = Self::client()?;
        client
            .subscribe(&[EventKind::StateChanged], None)
            .map_err(|err| {
                ConnectError::new(NoaStatus::Unreachable, format!("購読できません: {err}"))
            })?;
        Ok(IpcNoa { client })
    }
}

fn control_url(bind: &str, port: u16) -> String {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
    let ip = match bind.parse().unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST)) {
        IpAddr::V4(v4) if v4.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(v6) if v6.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
        ip => ip,
    };
    format!("ws://{}/", SocketAddr::new(ip, port))
}

fn view(panel: &Panel) -> PaneView {
    PaneView {
        pane_id: panel.pane_id.0,
        parent_pane_id: panel.parent_pane_id.map(|id| id.0),
        label: panel.label.clone(),
        agent_state: panel.agent.as_ref().and_then(|a| a.state.clone()),
        agent_seq: panel.agent.as_ref().map_or(0, |a| a.seq),
        agent_blocked: panel.agent.as_ref().and_then(|a| a.blocked.clone()),
        agent_detail: panel.agent.as_ref().and_then(|a| a.detail.clone()),
        agent_kind: panel.agent.as_ref().and_then(|a| a.kind.clone()),
        cwd: Some(panel.cwd.clone()).filter(|c| !c.is_empty()),
        surface_id: panel.surface_id.clone(),
    }
}

/// How every agent-directed input is sent: through the server's shell
/// refusal, and a paste only once the pane has enabled paste mode.
fn send_options(paste: bool) -> SendTextOptions {
    SendTextOptions {
        paste,
        require_paste_mode: paste,
        refuse_shell: true,
    }
}

fn noa_error(err: ClientError) -> NoaError {
    match err {
        ClientError::Rpc {
            code: RPC_UNKNOWN_PANE | RPC_PANE_CLOSED,
            ..
        } => NoaError::PaneGone,
        ClientError::Rpc {
            code: RPC_NOT_READY,
            ..
        } => NoaError::NotReady,
        ClientError::Rpc {
            code: RPC_LIMIT_REACHED,
            ..
        } => NoaError::Full,
        ClientError::Rpc { code, message } => NoaError::Refused(format!("{message} ({code})")),
        // The connection is still up after these.
        ClientError::InvalidInput(why) => NoaError::Refused(why),
        ClientError::Timeout(why) => NoaError::Unknown(why),
        other => NoaError::Link(other.to_string()),
    }
}

impl Noa for IpcNoa {
    fn instance(&self) -> String {
        self.client.server_instance_id().to_owned()
    }

    fn panes(&mut self) -> Result<Vec<PaneView>, NoaError> {
        let panels = self.client.list_panels().map_err(noa_error)?;
        Ok(panels.iter().map(view).collect())
    }

    fn changes(&mut self, wait: Duration) -> Result<Option<Changes>, NoaError> {
        match self.client.next_notification(wait).map_err(noa_error)? {
            None => Ok(None),
            Some(Notification::StateChanged {
                panels,
                removed_pane_ids,
                dropped,
            }) => Ok(Some(Changes {
                panes: panels.iter().map(view).collect(),
                removed: removed_pane_ids,
                dropped,
            })),
            Some(Notification::Layout { dropped, .. } | Notification::Other { dropped, .. }) => {
                Ok(dropped.then(|| Changes {
                    dropped: true,
                    ..Changes::default()
                }))
            }
        }
    }

    fn open_board(&mut self, cwd: &Path, auto_approve: bool) -> Result<u64, NoaError> {
        let params = SpawnParams {
            config: Some(SpawnConfig {
                cwd: Some(cwd.to_string_lossy().into_owned()),
                ..SpawnConfig::default()
            }),
            focus: Some(false),
            auto_approve: Some(auto_approve),
            ..SpawnParams::default()
        };
        self.client
            .spawn_board_tab(None, &params)
            .map_err(noa_error)
    }

    fn board_auto_approve(&mut self, board: u64) -> Result<Option<bool>, NoaError> {
        // `Panel.autoApprove` is the tab's Toggle Auto Approve state; absent
        // from a Noa that predates it (unknown, so the board is not reused).
        // Listed afresh: the user can toggle it at any time.
        let panels = self.client.list_panels().map_err(noa_error)?;
        Ok(panels
            .iter()
            .find(|panel| panel.pane_id.0 == board)
            .and_then(|panel| panel.auto_approve))
    }

    fn spawn_float(&mut self, board: u64, spec: &PaneSpec) -> Result<u64, NoaError> {
        let params = SpawnParams {
            config: Some(SpawnConfig {
                command: Some(spec.argv.clone()),
                cwd: Some(spec.cwd.to_string_lossy().into_owned()),
                env: spec.env.iter().cloned().collect(),
                ..SpawnConfig::default()
            }),
            label: Some(spec.label.clone()),
            focus: Some(false),
            parent_pane_id: Some(WireId(board)),
            max_children: Some(BOARD_CAPACITY),
            ..SpawnParams::default()
        };
        self.client
            .spawn_split(board, SplitPlacement::Float, &params)
            .map_err(noa_error)
    }

    fn paste_ready(&mut self, pane: u64) -> Result<bool, NoaError> {
        // An empty paste that requires paste mode writes nothing either way
        // (`noa +ctl send`'s probe); a shell in the foreground is not ready.
        match self.client.send_text_with(pane, "", send_options(true)) {
            Ok(()) => Ok(true),
            Err(err) => match noa_error(err) {
                NoaError::NotReady => Ok(false),
                other => Err(other),
            },
        }
    }

    fn screen(&mut self, pane: u64) -> Result<String, NoaError> {
        self.client
            .get_text(pane, TextSource::Screen, Some(SCREEN_MAX_BYTES))
            .map(|text| text.text)
            .map_err(noa_error)
    }

    fn type_text(&mut self, pane: u64, text: &str, paste: bool) -> Result<(), NoaError> {
        self.client
            .send_text_with(pane, text, send_options(paste))
            .map_err(noa_error)
    }

    fn close_pane(&mut self, pane: u64) -> Result<(), NoaError> {
        self.client.close_pane(pane).map_err(noa_error)
    }

    fn focus_pane(&mut self, pane: u64) -> Result<(), NoaError> {
        self.client.focus_pane(pane).map_err(noa_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_errors_map_to_what_the_backend_does_next() {
        let rpc = |code| ClientError::Rpc {
            code,
            message: "m".into(),
        };
        assert_eq!(noa_error(rpc(-32002)), NoaError::PaneGone);
        assert_eq!(noa_error(rpc(-32004)), NoaError::PaneGone);
        assert_eq!(noa_error(rpc(-32010)), NoaError::NotReady);
        assert_eq!(noa_error(rpc(-32011)), NoaError::Full);
        assert_eq!(
            noa_error(rpc(-32003)),
            NoaError::Refused("m (-32003)".into())
        );
        assert!(matches!(
            noa_error(ClientError::Closed("bye".into())),
            NoaError::Link(_)
        ));
        // A timed-out send may have been typed: never treated as refused.
        assert!(matches!(
            noa_error(ClientError::Timeout("t".into())),
            NoaError::Unknown(_)
        ));
    }

    #[test]
    fn every_input_uses_the_servers_shell_refusal_and_paste_mode() {
        let paste = send_options(true);
        assert!(paste.paste && paste.require_paste_mode && paste.refuse_shell);
        let key = send_options(false);
        assert!(!key.paste && !key.require_paste_mode && key.refuse_shell);
    }

    #[test]
    fn an_unspecified_bind_connects_to_loopback() {
        assert_eq!(control_url("0.0.0.0", 7700), "ws://127.0.0.1:7700/");
        assert_eq!(control_url("::", 7700), "ws://[::1]:7700/");
    }
}
