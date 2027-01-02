//! Synchronous control and raw-attach client for another noa instance.
//!
//! This module intentionally contains no reconnect policy or UI state. The
//! application owns those concerns while reusing this typed, sync transport.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
#[cfg(unix)]
use std::os::fd::{AsRawFd, RawFd};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
#[cfg(unix)]
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tungstenite::client::IntoClientRequest;
use tungstenite::protocol::WebSocketConfig;
use tungstenite::protocol::frame::coding::CloseCode;
use tungstenite::{Message, WebSocket};

use crate::attach::{
    ATTACH_ACKNOWLEDGE_EVERY_BYTES, ATTACH_BINARY_CHUNK_BYTES, MAX_ATTACH_SEED_BYTES,
};
use crate::auth::ScopeSet;
use crate::error::ErrorCode;
use crate::history::{CAPABILITY_STYLED_HISTORY_V1, HistoryPosition};
use crate::layout::{
    ApplyLayoutParams, ClosingPane, LayoutApplied, LayoutParams, WindowLayout, WindowsListResult,
};
use crate::protocol::{
    AttachAcknowledgement, AttachConflictData, AttachParams, AttachRepaint, AttachResult,
    AttachSeedHistory, CAPABILITY_ATTACH_ACKNOWLEDGE, EventKind, GetTextResult, HelloResult,
    LeaseLostData, ListPanelsResult, PaneColors, PaneIdResult, Panel, PanelField, SpawnConfig,
    SpawnParams, SplitDirection, SplitPlacement, TakeAsksParams, TextSource,
    UpdateSubscriptionParams, WireId, is_grid_size, parse_attach_frame,
};
#[cfg(unix)]
use crate::rest::has_something_to_read_within;
use crate::server::{ATTACH_HANDSHAKE_CLOSE_REASON, ATTACH_TAKEN_OVER_CLOSE_REASON};
use crate::timeline;

type Socket = WebSocket<PacedStream>;

/// Default raw-socket poll bound used by a dedicated sync connection-manager
/// thread. It keeps input/resize/shutdown command handling responsive without
/// treating an idle remote pane as disconnected.
pub const DEFAULT_ATTACH_POLL_TIMEOUT: Duration = Duration::from_millis(10);

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
pub const CONTROL_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const ATTACH_SEED_TIMEOUT: Duration = Duration::from_secs(10);
const SHORTEST_READ_TIMEOUT: Duration = Duration::from_millis(1);
const MAX_WS_MESSAGE_SIZE: usize = 1024 * 1024;
// The server sends a capped `getText` response (up to ~1 MiB after JSON
// wrapping) as a single unfragmented text frame, so the frame bound must be
// as large as the message bound or a default-sized scrollback read would be
// rejected on receipt.
pub(crate) const MAX_WS_FRAME_SIZE: usize = MAX_WS_MESSAGE_SIZE;
const ATTACH_PATH: &str = "/attach";
#[cfg(unix)]
const UNIX_SOCKET_ORIGIN: &str = "ws://localhost";

/// Largest `text` one `noa.sendText` may carry, measured as its JSON-encoded
/// string (`serde_json::to_string(text)`, quotes and escapes included). The
/// server reads one request frame of at most 256 KiB and closes the
/// connection with 1009 on a larger one; this leaves room for the rest of
/// the request around the text.
pub const MAX_SEND_TEXT_BYTES: usize = 250 * 1024;
/// Notifications kept while no one reads them; older ones are dropped first
/// and the next [`Client::next_notification`] reports the loss.
const MAX_BUFFERED_NOTIFICATIONS: usize = 1024;

/// A server-to-client notification received on the control socket.
#[derive(Clone, Debug)]
pub enum Notification {
    /// `noa.stateChanged`: panels that changed or were added, and the ids
    /// of panes that closed (`removedPaneIds`, empty when the server sent
    /// none). `dropped` means earlier notifications were lost (server- or
    /// client-side), removals included: the caller must re-read state with
    /// [`Client::list_panels`] and treat every cached pane missing from that
    /// list as removed.
    StateChanged {
        panels: Vec<Panel>,
        removed_pane_ids: Vec<u64>,
        dropped: bool,
    },
    Layout {
        windows: Vec<WindowLayout>,
        removed_window_group_ids: Vec<u64>,
        dropped: bool,
    },
    /// Any other notification (`noa.output`, …), by method name.
    Other { method: String, dropped: bool },
}

impl Notification {
    pub fn dropped(&self) -> bool {
        match self {
            Self::StateChanged { dropped, .. }
            | Self::Layout { dropped, .. }
            | Self::Other { dropped, .. } => *dropped,
        }
    }

    fn mark_dropped(&mut self) {
        match self {
            Self::StateChanged { dropped, .. }
            | Self::Layout { dropped, .. }
            | Self::Other { dropped, .. } => *dropped = true,
        }
    }

    fn lost_layouts() -> Self {
        Self::Layout {
            windows: Vec::new(),
            removed_window_group_ids: Vec::new(),
            dropped: true,
        }
    }
}

/// [`Client::spawn_board_tab`]'s request: `params` with `vars`' `PATH`,
/// `LANG` and `LC_*` added to its env where it sets none of its own.
fn board_tab_params(
    params: &SpawnParams,
    vars: impl Iterator<Item = (String, String)>,
) -> SpawnParams {
    let mut params = params.clone();
    let config = params.config.get_or_insert_with(SpawnConfig::default);
    for (key, value) in vars {
        if key == "PATH" || key == "LANG" || key.starts_with("LC_") {
            config.env.entry(key).or_insert(value);
        }
    }
    params
}

enum Stream {
    Tcp(TcpStream),
    #[cfg(unix)]
    Unix(UnixStream),
}

impl Stream {
    fn set_read_timeout(&self, timeout: Duration) -> io::Result<()> {
        match self {
            Self::Tcp(stream) => stream.set_read_timeout(Some(timeout)),
            #[cfg(unix)]
            Self::Unix(stream) => accept_disconnected_peer(stream.set_read_timeout(Some(timeout))),
        }
    }

    #[cfg(unix)]
    fn fd(&self) -> RawFd {
        match self {
            Self::Tcp(stream) => stream.as_raw_fd(),
            Self::Unix(stream) => stream.as_raw_fd(),
        }
    }

    fn set_write_timeout(&self, timeout: Duration) -> io::Result<()> {
        match self {
            Self::Tcp(stream) => stream.set_write_timeout(Some(timeout)),
            #[cfg(unix)]
            Self::Unix(stream) => accept_disconnected_peer(stream.set_write_timeout(Some(timeout))),
        }
    }
}

/// XNU's `sosetoptlock` answers EINVAL for a Unix socket whose peer has
/// closed, although the data the peer sent first is still there to read.
#[cfg(unix)]
fn accept_disconnected_peer(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(error) if error.raw_os_error() == Some(libc::EINVAL) => Ok(()),
        result => result,
    }
}

impl io::Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Tcp(stream) => stream.read(buf),
            #[cfg(unix)]
            Self::Unix(stream) => stream.read(buf),
        }
    }
}

impl io::Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Tcp(stream) => stream.write(buf),
            #[cfg(unix)]
            Self::Unix(stream) => stream.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Tcp(stream) => stream.flush(),
            #[cfg(unix)]
            Self::Unix(stream) => stream.flush(),
        }
    }
}

struct PacedStream {
    stream: Stream,
    read_timeout: Duration,
    waits_for_bytes: bool,
    has_read_all: bool,
}

impl PacedStream {
    fn set_read_timeout(&mut self, timeout: Duration) -> io::Result<()> {
        self.read_timeout = timeout;
        self.stream.set_read_timeout(timeout)
    }
}

/// On macOS 26, a recv(2) that begins while either end of its Unix socket calls
/// shutdown(2) can sleep on, as `ssh -L` shuts its end when the host has closed.
/// A poll(2) before it does not.
impl io::Read for PacedStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        #[cfg(unix)]
        {
            let patience = if self.waits_for_bytes {
                self.read_timeout
            } else {
                Duration::ZERO
            };
            if !has_something_to_read_within(self.stream.fd(), patience) {
                self.has_read_all = true;
                return Err(io::ErrorKind::WouldBlock.into());
            }
        }
        let read = self.stream.read(buf);
        self.has_read_all = read.as_ref().is_err_and(|error| {
            matches!(
                error.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
            )
        });
        read
    }
}

impl io::Write for PacedStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.stream.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

enum Endpoint {
    Tcp {
        origin: (String, u16),
    },
    #[cfg(unix)]
    Unix(PathBuf),
}

impl Endpoint {
    fn open_attach(&self, attach_url: &str, timeout: Duration) -> Result<Socket, ClientError> {
        match self {
            Self::Tcp { .. } => connect_websocket(attach_url, timeout),
            #[cfg(unix)]
            Self::Unix(path) => {
                let deadline = Instant::now() + timeout;
                unix_websocket(open_unix_by(path, deadline)?, ATTACH_PATH, deadline)
            }
        }
    }

    fn validate_attach_url(&self, attach_url: &str) -> Result<(), ClientError> {
        match self {
            Self::Tcp { origin } => validate_attach_url(attach_url, origin),
            #[cfg(unix)]
            Self::Unix(_) => validate_attach_path(attach_url),
        }
    }
}

enum NotificationRead {
    Kept,
    Skipped,
    Idle,
}

/// A connected JSON-RPC control client. Reconnect/backoff belongs to
/// `noa-app`; this type represents one live transport attempt.
/// Requests that exceed the server's frame limit are rejected locally with
/// [`ClientError::InvalidInput`], leaving the connection usable.
pub struct Client {
    socket: Socket,
    next_id: u64,
    granted_scopes: ScopeSet,
    server_instance_id: String,
    server_version: String,
    /// `noa.hello`'s `capabilities` (empty from a server predating them).
    capabilities: Vec<String>,
    home_dir: Option<String>,
    endpoint: Endpoint,
    /// Notifications that arrived while a request waited for its response.
    notifications: VecDeque<Notification>,
    notifications_dropped: bool,
    layouts_dropped: bool,
    newest_attach_tokens: HashMap<u64, String>,
    unreadable_message: bool,
    request_timeout: Duration,
}

impl Client {
    pub fn connect(
        control_url: &str,
        token: &str,
        requested_scopes: ScopeSet,
    ) -> Result<Self, ClientError> {
        Self::connect_with_timeouts(
            control_url,
            token,
            requested_scopes,
            CONNECT_TIMEOUT,
            CONTROL_REQUEST_TIMEOUT,
        )
    }

    #[cfg(unix)]
    pub fn connect_unix(
        path: &Path,
        token: &str,
        requested_scopes: ScopeSet,
    ) -> Result<Self, ClientError> {
        require_token(token)?;
        let deadline = Instant::now() + CONNECT_TIMEOUT;
        let stream = open_unix_by(path, deadline)?;
        let timeout = CONTROL_REQUEST_TIMEOUT;
        Self::hello_over_unix(stream, path, token, requested_scopes, deadline, timeout)
    }

    #[cfg(unix)]
    pub fn open_unix(path: &Path, timeout: Duration) -> Result<UnixStream, ClientError> {
        open_unix_by(path, Instant::now() + timeout)
    }

    #[cfg(unix)]
    pub fn connect_unix_over(
        stream: UnixStream,
        path: &Path,
        token: &str,
        requested_scopes: ScopeSet,
        timeout: Duration,
    ) -> Result<Self, ClientError> {
        require_token(token)?;
        let deadline = Instant::now() + timeout;
        let mut client =
            Self::hello_over_unix(stream, path, token, requested_scopes, deadline, timeout)?;
        client.request_timeout = timeout;
        Ok(client)
    }

    #[cfg(unix)]
    fn hello_over_unix(
        stream: UnixStream,
        path: &Path,
        token: &str,
        requested_scopes: ScopeSet,
        deadline: Instant,
        request_timeout: Duration,
    ) -> Result<Self, ClientError> {
        Self::hello(
            unix_websocket(stream, "/", deadline)?,
            Endpoint::Unix(path.to_path_buf()),
            token,
            requested_scopes,
            request_timeout,
        )
    }

    fn connect_with_timeouts(
        control_url: &str,
        token: &str,
        requested_scopes: ScopeSet,
        connect_timeout: Duration,
        request_timeout: Duration,
    ) -> Result<Self, ClientError> {
        require_token(token)?;
        let origin = websocket_origin(control_url)?;
        let socket = connect_websocket(control_url, connect_timeout)?;
        Self::hello(
            socket,
            Endpoint::Tcp { origin },
            token,
            requested_scopes,
            request_timeout,
        )
    }

    fn hello(
        mut socket: Socket,
        endpoint: Endpoint,
        token: &str,
        requested_scopes: ScopeSet,
        request_timeout: Duration,
    ) -> Result<Self, ClientError> {
        set_socket_io_timeout(&mut socket, request_timeout)?;
        let mut client = Client {
            socket,
            next_id: 1,
            granted_scopes: ScopeSet::empty(),
            server_instance_id: String::new(),
            server_version: String::new(),
            capabilities: Vec::new(),
            home_dir: None,
            endpoint,
            notifications: VecDeque::new(),
            notifications_dropped: false,
            layouts_dropped: false,
            newest_attach_tokens: HashMap::new(),
            unreadable_message: false,
            request_timeout: CONTROL_REQUEST_TIMEOUT,
        };
        let result: HelloResult = client.request_with_timeout(
            "noa.hello",
            serde_json::json!({
                "protocolVersion": crate::protocol::PROTOCOL_VERSION,
                "token": token,
                "scopes": requested_scopes.to_strings(),
            }),
            request_timeout,
        )?;
        if result.protocol_version != crate::protocol::PROTOCOL_VERSION {
            return Err(ClientError::Protocol(
                "server returned an incompatible protocol version".to_string(),
            ));
        }
        client.granted_scopes = ScopeSet::from_strings(result.granted_scopes);
        client.server_instance_id = result.server_instance_id;
        client.server_version = result.server_version;
        client.capabilities = result.capabilities;
        client.home_dir = result.home_dir;
        Ok(client)
    }

    pub fn granted_scopes(&self) -> ScopeSet {
        self.granted_scopes
    }

    /// The server's per-process identity from `noa.hello`; empty when the
    /// server predates the field. Pane ids are only meaningful within one
    /// server instance.
    pub fn server_instance_id(&self) -> &str {
        &self.server_instance_id
    }

    /// The server's version from this connection's `noa.hello`
    /// (`serverVersion`), so what a request needs of the server is judged
    /// on the server that will take it.
    pub fn server_version(&self) -> &str {
        &self.server_version
    }

    pub fn home_dir(&self) -> Option<&str> {
        self.home_dir.as_deref()
    }

    pub fn list_panels(&mut self) -> Result<Vec<Panel>, ClientError> {
        let result: ListPanelsResult = self.request("noa.listPanels", serde_json::json!({}))?;
        Ok(result.panels)
    }

    pub fn list_windows(&mut self) -> Result<Vec<WindowLayout>, ClientError> {
        let result: WindowsListResult = self.request("noa.windows.list", serde_json::json!({}))?;
        Ok(result.windows)
    }

    pub fn apply_layout(
        &mut self,
        params: &ApplyLayoutParams,
    ) -> Result<LayoutApplied, ClientError> {
        params.validate().map_err(ClientError::InvalidInput)?;
        self.request("noa.layout.apply", params)
    }

    pub fn get_text(
        &mut self,
        pane: u64,
        source: TextSource,
        max_bytes: Option<usize>,
    ) -> Result<GetTextResult, ClientError> {
        self.request(
            "noa.getText",
            serde_json::json!({
                "paneId": WireId(pane),
                "source": source,
                "maxBytes": max_bytes,
            }),
        )
    }

    pub fn focus_pane(&mut self, pane: u64) -> Result<(), ClientError> {
        self.request_ok(
            "noa.focusPane",
            serde_json::json!({ "paneId": WireId(pane) }),
        )
    }

    pub fn new_tab(&mut self, window: Option<u64>) -> Result<u64, ClientError> {
        let result: PaneIdResult = self.request(
            "noa.newTab",
            serde_json::json!({ "windowId": window.map(WireId) }),
        )?;
        Ok(result.pane_id.0)
    }

    pub fn split(&mut self, pane: u64, direction: SplitDirection) -> Result<u64, ClientError> {
        let result: PaneIdResult = self.request(
            "noa.split",
            serde_json::json!({
                "paneId": WireId(pane),
                "direction": direction,
            }),
        )?;
        Ok(result.pane_id.0)
    }

    /// Reserves a single-use raw channel without opening it. Most callers
    /// should use [`Self::attach`]; this lower-level split is useful when a
    /// connection manager needs to stage resources before the second socket.
    /// `noa.newTab` with agent-orchestration spawn extensions.
    pub fn spawn_tab(
        &mut self,
        window: Option<u64>,
        params: &SpawnParams,
    ) -> Result<u64, ClientError> {
        let mut body = serde_json::to_value(params).map_err(|_| {
            ClientError::InvalidInput("spawn parameters are not serializable".to_string())
        })?;
        if let (Some(window), Some(object)) = (window, body.as_object_mut()) {
            object.insert("windowId".to_string(), serde_json::json!(WireId(window)));
        }
        let result: PaneIdResult = self.request("noa.newTab", body)?;
        Ok(result.pane_id.0)
    }

    /// agent-orchestration D20: `noa.newTab` with `board: true` — a new tab
    /// whose pane is a board that orchestrates itself. Returns the board's
    /// IPC id; floats spawned with [`Self::spawn_split`]
    /// (`SplitPlacement::Float`) over that pane, with `parent_pane_id` set to
    /// it, are stowed on the board. `params` takes `focus`, `auto_approve`
    /// and a `config` of only `cwd` and `env`; the server refuses the rest.
    /// This process's `PATH`, `LANG` and `LC_*` go into the board's env
    /// unless `params` sets them, as `+ctl board --open` gives a board its
    /// orchestrator's: a Noa started from the Dock has none of them.
    ///
    /// A Noa without [`crate::CAPABILITY_BOARD_TAB`] ignores `board` and
    /// opens a shell tab: check [`Self::supports_board_tab`] first.
    pub fn spawn_board_tab(
        &mut self,
        window: Option<u64>,
        params: &SpawnParams,
    ) -> Result<u64, ClientError> {
        let params = board_tab_params(params, std::env::vars());
        let mut body = serde_json::to_value(&params).map_err(|_| {
            ClientError::InvalidInput("spawn parameters are not serializable".to_string())
        })?;
        if let Some(object) = body.as_object_mut() {
            object.insert("board".to_string(), Value::Bool(true));
            if let Some(window) = window {
                object.insert("windowId".to_string(), serde_json::json!(WireId(window)));
            }
        }
        let result: PaneIdResult = self.request("noa.newTab", body)?;
        Ok(result.pane_id.0)
    }

    /// Whether the connected Noa takes `board: true` on `noa.newTab`
    /// ([`Self::spawn_board_tab`]): `noa.hello` listed
    /// [`crate::CAPABILITY_BOARD_TAB`].
    pub fn supports_board_tab(&self) -> bool {
        self.has_capability(crate::protocol::CAPABILITY_BOARD_TAB)
    }

    /// Whether this connection's `noa.hello` listed `capability`.
    pub fn has_capability(&self, capability: &str) -> bool {
        self.capabilities.iter().any(|c| c == capability)
    }

    /// Whether the connected Noa serves the `noa.timeline.*` methods
    /// (`docs/specs/board-timeline.md` D5): `noa.hello` listed
    /// [`crate::CAPABILITY_BOARD_TIMELINE_V1`]. An older one answers them
    /// with -32601.
    pub fn supports_board_timeline(&self) -> bool {
        self.has_capability(crate::protocol::CAPABILITY_BOARD_TIMELINE_V1)
    }

    pub fn supports_repo_widgets(&self) -> bool {
        self.has_capability(crate::widget::CAPABILITY_REPO_WIDGETS_V1)
    }

    /// One typed repository widget call. A mutation must be retried with
    /// the same request id after an ambiguous transport failure.
    pub fn widget(&mut self, call: &crate::widget::WidgetCall) -> Result<Value, ClientError> {
        call.validate()
            .map_err(|err| ClientError::InvalidInput(err.to_string()))?;
        self.request(call.method(), call.params())
    }

    /// `noa.timeline.context`.
    pub fn timeline_context(
        &mut self,
        params: &timeline::ContextParams,
    ) -> Result<timeline::ContextResult, ClientError> {
        self.request(timeline::METHOD_CONTEXT, params)
    }

    /// `noa.timeline.boards`: one page, newest activity first. For the next
    /// page while `hasMore`, pass the result's `next_before` back as
    /// `params.before`.
    pub fn timeline_boards(
        &mut self,
        params: &timeline::BoardsParams,
    ) -> Result<timeline::BoardsResult, ClientError> {
        self.request(timeline::METHOD_BOARDS, params)
    }

    /// `noa.timeline.registerRun`.
    pub fn timeline_register_run(
        &mut self,
        params: &timeline::RegisterRunParams,
    ) -> Result<timeline::RegisterRunResult, ClientError> {
        self.request(timeline::METHOD_REGISTER_RUN, params)
    }

    /// `noa.timeline.setPublishPolicy`.
    pub fn timeline_set_publish_policy(
        &mut self,
        params: &timeline::SetPublishPolicyParams,
    ) -> Result<timeline::RunInfo, ClientError> {
        self.request(timeline::METHOD_SET_PUBLISH_POLICY, params)
    }

    /// `noa.timeline.post`. A `ClientError::Rpc` code names the failure's
    /// kind through [`timeline::TimelineErrorKind::from_code`].
    pub fn timeline_post(
        &mut self,
        params: &timeline::PostParams,
    ) -> Result<timeline::PostResult, ClientError> {
        self.request(timeline::METHOD_POST, params)
    }

    /// `noa.timeline.list`.
    pub fn timeline_list(
        &mut self,
        params: &timeline::ListParams,
    ) -> Result<timeline::PageResult, ClientError> {
        self.request(timeline::METHOD_LIST, params)
    }

    /// `noa.timeline.get`.
    pub fn timeline_get(
        &mut self,
        params: &timeline::GetParams,
    ) -> Result<timeline::GetResult, ClientError> {
        self.request(timeline::METHOD_GET, params)
    }

    /// `noa.timeline.changes`.
    pub fn timeline_changes(
        &mut self,
        params: &timeline::ChangesParams,
    ) -> Result<timeline::PageResult, ClientError> {
        self.request(timeline::METHOD_CHANGES, params)
    }

    /// `noa.split` with a placement (`auto` included) and agent-orchestration
    /// spawn extensions.
    pub fn spawn_split(
        &mut self,
        pane: u64,
        placement: SplitPlacement,
        params: &SpawnParams,
    ) -> Result<u64, ClientError> {
        let mut body = serde_json::to_value(params).map_err(|_| {
            ClientError::InvalidInput("spawn parameters are not serializable".to_string())
        })?;
        if let Some(object) = body.as_object_mut() {
            object.insert("paneId".to_string(), serde_json::json!(WireId(pane)));
            object.insert("direction".to_string(), serde_json::json!(placement));
        }
        let result: PaneIdResult = self.request("noa.split", body)?;
        Ok(result.pane_id.0)
    }

    /// `noa.sendText`. `paste: false` writes the UTF-8 bytes raw.
    pub fn send_text(&mut self, pane: u64, text: &str, paste: bool) -> Result<(), ClientError> {
        self.send_text_with(
            pane,
            text,
            SendTextOptions {
                paste,
                require_paste_mode: false,
                refuse_shell: false,
            },
        )
    }

    /// `noa.sendText` with every option. With `require_paste_mode` (and
    /// `paste`), a pane that has not enabled bracketed paste yet is refused
    /// with `ClientError::Rpc { code: -32010, .. }` and nothing is written;
    /// a server that predates the option ignores it and sends as usual.
    pub fn send_text_with(
        &mut self,
        pane: u64,
        text: &str,
        options: SendTextOptions,
    ) -> Result<(), ClientError> {
        let mut params =
            serde_json::json!({ "paneId": WireId(pane), "text": text, "paste": options.paste });
        if options.require_paste_mode {
            params["requirePasteMode"] = Value::Bool(true);
        }
        if options.refuse_shell {
            params["refuseShell"] = Value::Bool(true);
        }
        self.request_ok("noa.sendText", params)
    }

    /// `noa.subscribe`; `panes: None` subscribes to every pane. Returns the
    /// subscription id. Notifications then arrive through
    /// [`Self::next_notification`].
    pub fn subscribe(
        &mut self,
        events: &[EventKind],
        panes: Option<&[u64]>,
    ) -> Result<u64, ClientError> {
        self.subscribe_with(events, panes, None)
    }

    /// [`Self::subscribe`] with a `state_changed` field filter: with
    /// `fields`, a changed panel is delivered only when one of these fields
    /// changed (added panels and removals always are). `fields: None` sends
    /// no `fields` key, so the request is the one [`Self::subscribe`] sent
    /// before the filter existed.
    pub fn subscribe_with(
        &mut self,
        events: &[EventKind],
        panes: Option<&[u64]>,
        fields: Option<&[PanelField]>,
    ) -> Result<u64, ClientError> {
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct SubscribeResult {
            subscription_id: WireId,
        }
        let mut params = serde_json::json!({
            "events": events,
            "paneIds": panes.map(|panes| panes.iter().copied().map(WireId).collect::<Vec<_>>()),
        });
        if let Some(fields) = fields {
            params["fields"] = serde_json::json!(fields);
        }
        let result: SubscribeResult = self.request("noa.subscribe", params)?;
        Ok(result.subscription_id.0)
    }

    /// `noa.updateSubscription`: changes one of this connection's
    /// subscriptions in place, keeping its id. A key left `None` keeps its
    /// value; `Some(None)` for `pane_ids` / `fields` clears that filter. An
    /// unknown id (or another connection's) is `ClientError::Rpc { code:
    /// -32602, .. }`; a server that predates the method answers -32601.
    pub fn update_subscription(
        &mut self,
        params: &UpdateSubscriptionParams,
    ) -> Result<(), ClientError> {
        self.request_ok("noa.updateSubscription", params)
    }

    /// The next notification, waiting up to `timeout`. `Ok(None)` when none
    /// arrived in time.
    pub fn next_notification(
        &mut self,
        timeout: Duration,
    ) -> Result<Option<Notification>, ClientError> {
        if let Some(notification) = self.pop_notification() {
            return Ok(Some(notification));
        }
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(None);
            }
            set_socket_read_timeout(&mut self.socket, remaining)?;
            match self.read_notification()? {
                NotificationRead::Kept => return Ok(self.pop_notification()),
                NotificationRead::Skipped => {}
                NotificationRead::Idle => return Ok(None),
            }
        }
    }

    pub fn received_notification(&mut self) -> Result<Option<Notification>, ClientError> {
        set_socket_read_timeout(&mut self.socket, SHORTEST_READ_TIMEOUT)?;
        loop {
            if std::mem::take(&mut self.unreadable_message) {
                return Err(ClientError::Protocol(
                    "control message is neither a notification nor an answer".to_string(),
                ));
            }
            if let Some(notification) = self.pop_notification() {
                return Ok(Some(notification));
            }
            if let NotificationRead::Idle = self.read_notification()? {
                return Ok(None);
            }
        }
    }

    pub fn discard_received_notifications(&mut self) {
        self.notifications.clear();
        self.notifications_dropped = false;
        self.layouts_dropped = false;
        self.unreadable_message = false;
    }

    fn read_notification(&mut self) -> Result<NotificationRead, ClientError> {
        match self.socket.read() {
            Ok(Message::Text(text)) => {
                let value: Value = serde_json::from_str(&text).map_err(|_| {
                    ClientError::Protocol("control message is not valid JSON".to_string())
                })?;
                // A late response to a request that already gave up has
                // no owner left; skip it.
                match parse_notification(value) {
                    Ok(notification) => {
                        self.push_notification(notification);
                        Ok(NotificationRead::Kept)
                    }
                    Err(value) => {
                        self.unreadable_message |= !is_answer(value);
                        Ok(NotificationRead::Skipped)
                    }
                }
            }
            Ok(Message::Ping(payload)) => {
                self.socket
                    .send(Message::Pong(payload))
                    .map_err(ClientError::transport)?;
                Ok(NotificationRead::Skipped)
            }
            Ok(Message::Pong(_)) => Ok(NotificationRead::Skipped),
            Ok(Message::Close(frame)) => Err(ClientError::closed(frame)),
            Ok(_) => Err(ClientError::Protocol(
                "control channel received a non-text data frame".to_string(),
            )),
            Err(tungstenite::Error::Io(error))
                if error.kind() == std::io::ErrorKind::WouldBlock
                    || error.kind() == std::io::ErrorKind::TimedOut =>
            {
                Ok(NotificationRead::Idle)
            }
            Err(error) => Err(ClientError::transport(error)),
        }
    }

    fn push_notification(&mut self, notification: Notification) {
        if self.notifications.len() >= MAX_BUFFERED_NOTIFICATIONS {
            match self.notifications.pop_front() {
                Some(Notification::Layout { .. }) => self.layouts_dropped = true,
                _ => self.notifications_dropped = true,
            }
        }
        self.notifications.push_back(notification);
    }

    fn pop_notification(&mut self) -> Option<Notification> {
        if std::mem::take(&mut self.layouts_dropped) {
            return Some(Notification::lost_layouts());
        }
        let mut notification = self.notifications.pop_front()?;
        if !matches!(notification, Notification::Layout { .. })
            && std::mem::take(&mut self.notifications_dropped)
        {
            notification.mark_dropped();
        }
        Some(notification)
    }

    pub fn reserve_attach(&mut self, pane: u64) -> Result<AttachResult, ClientError> {
        self.reserve(attach_params(pane, false))
    }

    /// [`Self::reserve_attach`] for a pane that may have an owner, whose raw
    /// channel then ends with [`ClientError::AttachTakenOver`]. A server that
    /// predates takeover answers [`ClientError::AttachHeld`].
    pub fn reserve_attach_takeover(&mut self, pane: u64) -> Result<AttachResult, ClientError> {
        self.reserve(attach_params(pane, true))
    }

    pub fn reserve_attach_acknowledged_if_supported(
        &mut self,
        pane: u64,
        takeover: bool,
    ) -> Result<AttachResult, ClientError> {
        self.reserve(AttachParams {
            acknowledge: self.has_capability(CAPABILITY_ATTACH_ACKNOWLEDGE),
            ..attach_params(pane, takeover)
        })
    }

    pub fn reserve_attach_with_history_if_supported(
        &mut self,
        pane: u64,
        takeover: bool,
    ) -> Result<AttachResult, ClientError> {
        self.reserve(AttachParams {
            acknowledge: self.has_capability(CAPABILITY_ATTACH_ACKNOWLEDGE),
            history: self.has_capability(CAPABILITY_STYLED_HISTORY_V1),
            ..attach_params(pane, takeover)
        })
    }

    fn reserve(&mut self, params: AttachParams) -> Result<AttachResult, ClientError> {
        let pane = params.pane_id.0;
        let reservation: AttachResult =
            self.request("noa.attach", params)
                .map_err(|error| match error {
                    ClientError::Rpc { code, .. } if code == ErrorCode::AttachConflict.code() => {
                        ClientError::AttachHeld {
                            holder: None,
                            can_take_over: false,
                        }
                    }
                    error => error,
                })?;
        self.newest_attach_tokens
            .insert(pane, reservation.attach_token.clone());
        Ok(reservation)
    }

    pub fn attach(&mut self, pane: u64) -> Result<AttachClient, ClientError> {
        let reservation = self.reserve_attach(pane)?;
        self.open_reserved_attach(pane, &reservation)
    }

    /// Opens the raw channel for a lease already obtained with
    /// [`Self::reserve_attach`] or [`Self::reserve_attach_takeover`]. The
    /// reservation remains owned by this control connection, and a failed raw
    /// handshake releases it before returning, but not a newer reservation.
    pub fn open_reserved_attach(
        &mut self,
        pane: u64,
        reservation: &AttachResult,
    ) -> Result<AttachClient, ClientError> {
        self.endpoint.validate_attach_url(&reservation.attach_url)?;
        let opened = self
            .endpoint
            .open_attach(&reservation.attach_url, CONNECT_TIMEOUT)
            .and_then(|socket| {
                AttachClient::redeem(pane, reservation, socket, ATTACH_SEED_TIMEOUT)
            });
        match opened {
            Ok(client) => Ok(client),
            Err(err) => {
                if self.newest_attach_tokens.get(&pane) == Some(&reservation.attach_token) {
                    let _ = self.detach(pane);
                }
                Err(err)
            }
        }
    }

    pub fn detach(&mut self, pane: u64) -> Result<(), ClientError> {
        self.request_ok("noa.detach", serde_json::json!({ "paneId": WireId(pane) }))
    }

    pub fn resize_pane(&mut self, pane: u64, cols: u16, rows: u16) -> Result<(), ClientError> {
        if cols == 0 || rows == 0 {
            return Err(ClientError::InvalidInput(
                "remote pane dimensions must be non-zero".to_string(),
            ));
        }
        self.request_ok(
            "noa.resizePane",
            serde_json::json!({
                "paneId": WireId(pane),
                "cols": cols,
                "rows": rows,
            }),
        )
    }

    pub fn take_asks(&mut self, pane: u64, colors: &PaneColors) -> Result<(), ClientError> {
        self.request_ok(
            "noa.takeAsks",
            TakeAsksParams {
                pane_id: WireId(pane),
                colors: colors.clone(),
            },
        )
    }

    pub fn close_pane(&mut self, pane: u64) -> Result<(), ClientError> {
        self.request_ok(
            "noa.closePane",
            serde_json::json!({ "paneId": WireId(pane) }),
        )
    }

    fn request_ok(&mut self, method: &str, params: impl Serialize) -> Result<(), ClientError> {
        let result: Value = self.request(method, params)?;
        match result.as_object().and_then(|object| object.get("ok")) {
            Some(Value::Bool(true)) => Ok(()),
            _ => Err(ClientError::Protocol(format!(
                "{method} did not answer an object with ok:true"
            ))),
        }
    }

    fn request<T: DeserializeOwned>(
        &mut self,
        method: &str,
        params: impl Serialize,
    ) -> Result<T, ClientError> {
        self.request_with_timeout(method, params, self.request_timeout)
    }

    pub(crate) fn request_with_timeout<T: DeserializeOwned>(
        &mut self,
        method: &str,
        params: impl Serialize,
        timeout: Duration,
    ) -> Result<T, ClientError> {
        let id = self.next_id;
        let request = serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        })
        .to_string();
        // Each request is one unfragmented text frame. Check its encoded
        // size, including JSON escaping and the envelope, before sending:
        // a 1009 close would also interrupt subscriptions on this socket.
        if request.len() > crate::server::MAX_WS_FRAME_SIZE {
            return Err(ClientError::InvalidInput(format!(
                "{method} request exceeds the {} byte frame limit ({} bytes)",
                crate::server::MAX_WS_FRAME_SIZE,
                request.len()
            )));
        }
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.socket
            .send(Message::Text(request))
            .map_err(ClientError::transport)?;

        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(ClientError::request_timeout(method));
            }
            set_socket_read_timeout(&mut self.socket, remaining)?;
            let message = match self.socket.read() {
                Ok(message) => message,
                // The deadline passed with the connection still open: the
                // server is slow, not gone. A late response is skipped by
                // the next request (its id is not that request's).
                Err(tungstenite::Error::Io(error))
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        || error.kind() == std::io::ErrorKind::TimedOut =>
                {
                    return Err(ClientError::request_timeout(method));
                }
                Err(error) => return Err(ClientError::transport(error)),
            };
            match message {
                Message::Text(text) => match response_step(&text, id) {
                    ResponseStep::Notification(notification) => {
                        self.push_notification(notification);
                    }
                    // Notifications and responses for a different owner are
                    // outside this request's contract.
                    ResponseStep::Skip => {
                        self.unreadable_message |=
                            !serde_json::from_str(&text).is_ok_and(is_answer);
                    }
                    ResponseStep::Done(result) => return result,
                },
                Message::Ping(payload) => self
                    .socket
                    .send(Message::Pong(payload))
                    .map_err(ClientError::transport)?,
                Message::Pong(_) => {}
                Message::Close(frame) => return Err(ClientError::closed(frame)),
                _ => {
                    return Err(ClientError::Protocol(
                        "control channel received a non-text data frame".to_string(),
                    ));
                }
            }
        }
    }
}

/// One authenticated raw attach socket. The initial Binary-message sequence,
/// terminated by an empty Binary message, is reassembled as the synthetic
/// seed; subsequent messages are available through [`Self::read_raw`].
pub struct AttachClient {
    pane: u64,
    socket: Socket,
    seed: Vec<u8>,
    seed_history: Option<HistoryPosition>,
    /// Set when `poll_raw` silently drains a `Pong` frame. `take_pong`
    /// exposes it as a one-shot liveness signal for a caller-driven
    /// heartbeat; ordinary raw output never touches this flag.
    pong_received: bool,
    acknowledges: bool,
    applied_bytes: u64,
    acknowledged_bytes: u64,
    arriving_repaint: Option<(AttachRepaint, Vec<u8>)>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum AttachOutput {
    Live(Vec<u8>),
    RepaintAnnounced,
    Repaint {
        seed: Vec<u8>,
        cols: u16,
        rows: u16,
        history: Option<HistoryPosition>,
    },
}

impl AttachClient {
    pub fn connect(pane: u64, reservation: &AttachResult) -> Result<Self, ClientError> {
        Self::connect_with_timeouts(pane, reservation, CONNECT_TIMEOUT, ATTACH_SEED_TIMEOUT)
    }

    fn connect_with_timeouts(
        pane: u64,
        reservation: &AttachResult,
        connect_timeout: Duration,
        seed_timeout: Duration,
    ) -> Result<Self, ClientError> {
        validate_attach_path(&reservation.attach_url)?;
        let socket = connect_websocket(reservation.attach_url.as_str(), connect_timeout)?;
        Self::redeem(pane, reservation, socket, seed_timeout)
    }

    fn redeem(
        pane: u64,
        reservation: &AttachResult,
        mut socket: Socket,
        seed_timeout: Duration,
    ) -> Result<Self, ClientError> {
        set_socket_io_timeout(&mut socket, seed_timeout)?;
        let seed_deadline = Instant::now() + seed_timeout;
        socket
            .send(Message::Binary(
                reservation.attach_token.as_bytes().to_vec(),
            ))
            .map_err(ClientError::transport)?;
        let (seed, seed_history) =
            read_first_seed_until(&mut socket, reservation.history, seed_deadline)?;
        set_socket_read_timeout(&mut socket, DEFAULT_ATTACH_POLL_TIMEOUT)?;
        set_socket_write_timeout(&mut socket, CONTROL_REQUEST_TIMEOUT)?;
        Ok(AttachClient {
            pane,
            socket,
            seed,
            seed_history,
            pong_received: false,
            acknowledges: reservation.acknowledge,
            applied_bytes: 0,
            acknowledged_bytes: 0,
            arriving_repaint: None,
        })
    }

    pub fn pane(&self) -> u64 {
        self.pane
    }

    pub fn seed(&self) -> &[u8] {
        &self.seed
    }

    pub fn seed_history(&self) -> Option<HistoryPosition> {
        self.seed_history
    }

    pub fn take_seed(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.seed)
    }

    pub fn send_raw(&mut self, bytes: &[u8]) -> Result<(), ClientError> {
        for chunk in bytes.chunks(ATTACH_BINARY_CHUNK_BYTES) {
            self.socket
                .send(Message::Binary(chunk.to_vec()))
                .map_err(ClientError::transport)?;
        }
        Ok(())
    }

    pub fn read_raw(&mut self) -> Result<Vec<u8>, ClientError> {
        loop {
            if let Some(bytes) = self.poll_raw()? {
                return Ok(bytes);
            }
        }
    }

    /// Polls for one raw output frame. A socket read timeout is an idle poll,
    /// returned as `Ok(None)`; it is not a disconnect. This is the intended
    /// seam for a sync dedicated thread that must also service app commands.
    pub fn poll_raw(&mut self) -> Result<Option<Vec<u8>>, ClientError> {
        Ok(match self.poll_output()? {
            Some(AttachOutput::Live(bytes) | AttachOutput::Repaint { seed: bytes, .. }) => {
                Some(bytes)
            }
            Some(AttachOutput::RepaintAnnounced) | None => None,
        })
    }

    pub fn poll_output(&mut self) -> Result<Option<AttachOutput>, ClientError> {
        match poll_raw_frame(&mut self.socket)? {
            RawPollEvent::Data(bytes) => self.sort(bytes),
            RawPollEvent::Text(text) => {
                self.expect_repaint(&text)?;
                Ok(Some(AttachOutput::RepaintAnnounced))
            }
            RawPollEvent::Pong => {
                self.pong_received = true;
                Ok(None)
            }
            RawPollEvent::Idle => Ok(None),
        }
    }

    fn expect_repaint(&mut self, text: &str) -> Result<(), ClientError> {
        let announced = parse_attach_frame(text)
            .filter(|_| self.acknowledges && self.arriving_repaint.is_none())
            .filter(|repaint: &AttachRepaint| {
                (1..=MAX_ATTACH_SEED_BYTES as u64).contains(&repaint.seed_bytes)
                    && is_grid_size(repaint.cols, repaint.rows)
            });
        let Some(announced) = announced else {
            return Err(ClientError::Protocol(
                "attach channel received an unexpected text frame".to_string(),
            ));
        };
        self.arriving_repaint = Some((announced, Vec::new()));
        Ok(())
    }

    fn sort(&mut self, bytes: Vec<u8>) -> Result<Option<AttachOutput>, ClientError> {
        let Some((announced, seed)) = &mut self.arriving_repaint else {
            return Ok(Some(AttachOutput::Live(bytes)));
        };
        seed.extend_from_slice(&bytes);
        let AttachRepaint {
            seed_bytes,
            cols,
            rows,
            history,
        } = *announced;
        match (seed.len() as u64).cmp(&seed_bytes) {
            std::cmp::Ordering::Less => Ok(None),
            std::cmp::Ordering::Equal => {
                let seed = std::mem::take(seed);
                self.arriving_repaint = None;
                Ok(Some(AttachOutput::Repaint {
                    seed,
                    cols,
                    rows,
                    history,
                }))
            }
            std::cmp::Ordering::Greater => Err(ClientError::Protocol(
                "attach seed is longer than announced".to_string(),
            )),
        }
    }

    pub fn bytes_until_acknowledgement(&self) -> usize {
        let unreported = self.applied_bytes - self.acknowledged_bytes;
        ATTACH_ACKNOWLEDGE_EVERY_BYTES.saturating_sub(unreported) as usize
    }

    pub fn applied(&mut self, bytes: usize) -> Result<(), ClientError> {
        self.applied_bytes += bytes as u64;
        if self.bytes_until_acknowledgement() == 0 {
            self.acknowledge()?;
        }
        Ok(())
    }

    pub fn acknowledge(&mut self) -> Result<(), ClientError> {
        if self.applied_bytes == self.acknowledged_bytes {
            return Ok(());
        }
        self.send_acknowledgement(false)
    }

    pub fn ask_for_a_repaint(&mut self, unapplied_bytes: usize) -> Result<(), ClientError> {
        self.applied_bytes += unapplied_bytes as u64;
        self.send_acknowledgement(true)
    }

    fn send_acknowledgement(&mut self, asks_for_a_repaint: bool) -> Result<(), ClientError> {
        if !self.acknowledges {
            self.acknowledged_bytes = self.applied_bytes;
            return Ok(());
        }
        let acknowledgement = AttachAcknowledgement {
            applied_bytes: self.applied_bytes,
            asks_for_a_repaint,
        };
        let text = serde_json::to_string(&acknowledgement).expect("a number and a flag serialize");
        self.socket
            .send(Message::Text(text))
            .map_err(ClientError::transport)?;
        self.acknowledged_bytes = self.applied_bytes;
        Ok(())
    }

    #[cfg(unix)]
    pub fn received_raw(&mut self) -> Result<Option<Vec<u8>>, ClientError> {
        self.without_waiting(Self::poll_raw)
    }

    #[cfg(unix)]
    pub fn received_output(&mut self) -> Result<Option<AttachOutput>, ClientError> {
        self.without_waiting(Self::poll_output)
    }

    #[cfg(unix)]
    fn without_waiting<T>(&mut self, poll: impl FnOnce(&mut Self) -> T) -> T {
        self.socket.get_mut().waits_for_bytes = false;
        let received = poll(self);
        self.socket.get_mut().waits_for_bytes = true;
        received
    }

    #[cfg(unix)]
    pub fn socket_at_rest(&self) -> Option<RawFd> {
        let PacedStream {
            stream,
            has_read_all,
            ..
        } = self.socket.get_ref();
        has_read_all.then(|| stream.fd())
    }

    /// Sends an application-level `Ping` so a caller-driven heartbeat can
    /// detect a peer that has vanished without a TCP reset (e.g. a dropped
    /// Wi-Fi link) — an idle attach otherwise only ever sees read timeouts,
    /// which are indistinguishable from a merely quiet remote pane.
    pub fn send_ping(&mut self) -> Result<(), ClientError> {
        self.socket
            .send(Message::Ping(Vec::new()))
            .map_err(ClientError::transport)
    }

    /// Clears and returns whether a `Pong` was drained by `poll_raw` since
    /// the last call. One-shot so a heartbeat can treat it as an edge-typed
    /// liveness signal rather than a shared counter it must reset itself.
    pub fn take_pong(&mut self) -> bool {
        std::mem::take(&mut self.pong_received)
    }

    pub fn set_poll_timeout(&mut self, timeout: Duration) -> Result<(), ClientError> {
        if timeout.is_zero() {
            return Err(ClientError::InvalidInput(
                "attach poll timeout must be non-zero".to_string(),
            ));
        }
        set_socket_read_timeout(&mut self.socket, timeout)
    }

    pub fn close(&mut self) -> Result<(), ClientError> {
        self.socket.close(None).map_err(ClientError::transport)
    }
}

/// Outcome of one non-blocking-ish raw-attach socket poll. `Pong` is kept
/// distinct from `Idle` so a caller-driven heartbeat (`AttachClient::take_pong`)
/// can tell "the peer answered" from "nothing arrived before the timeout."
enum RawPollEvent {
    Data(Vec<u8>),
    Text(String),
    Pong,
    Idle,
}

fn read_first_seed_until(
    socket: &mut Socket,
    is_told_history: bool,
    deadline: Instant,
) -> Result<(Vec<u8>, Option<HistoryPosition>), ClientError> {
    let mut seed = Vec::new();
    let mut told = None;
    loop {
        set_socket_read_timeout(socket, remaining_until(deadline)?)?;
        match socket.read() {
            Ok(Message::Binary(bytes)) if bytes.is_empty() => {
                return Ok((seed, told));
            }
            Ok(Message::Binary(bytes)) => {
                let Some(next_len) = seed.len().checked_add(bytes.len()) else {
                    return Err(ClientError::Protocol(
                        "attach seed length overflowed".to_string(),
                    ));
                };
                if next_len > MAX_ATTACH_SEED_BYTES {
                    return Err(ClientError::Protocol(format!(
                        "attach seed exceeds the {} byte limit",
                        MAX_ATTACH_SEED_BYTES
                    )));
                }
                seed.extend_from_slice(&bytes);
            }
            Ok(Message::Ping(payload)) => socket
                .send(Message::Pong(payload))
                .map_err(ClientError::transport)?,
            Ok(Message::Pong(_)) => {}
            Ok(Message::Close(frame)) => return Err(ClientError::closed(frame)),
            Ok(Message::Text(text)) if is_told_history && seed.is_empty() && told.is_none() => {
                let AttachSeedHistory { history } = parse_attach_frame(&text).ok_or_else(|| {
                    ClientError::Protocol("the history of a seed is unreadable".to_string())
                })?;
                told = Some(history);
            }
            Ok(_) => {
                return Err(ClientError::Protocol(
                    "attach channel received a non-binary data frame".to_string(),
                ));
            }
            Err(tungstenite::Error::Io(error))
                if error.kind() == std::io::ErrorKind::WouldBlock
                    || error.kind() == std::io::ErrorKind::TimedOut =>
            {
                return Err(ClientError::Transport(
                    "attach seed deadline exceeded".to_string(),
                ));
            }
            Err(error) => return Err(ClientError::transport(error)),
        }
    }
}

fn poll_raw_frame(socket: &mut Socket) -> Result<RawPollEvent, ClientError> {
    loop {
        match socket.read() {
            Ok(Message::Binary(bytes)) => return Ok(RawPollEvent::Data(bytes)),
            Ok(Message::Text(text)) => return Ok(RawPollEvent::Text(text)),
            Ok(Message::Ping(payload)) => socket
                .send(Message::Pong(payload))
                .map_err(ClientError::transport)?,
            Ok(Message::Pong(_)) => return Ok(RawPollEvent::Pong),
            Ok(Message::Close(frame)) => return Err(ClientError::closed(frame)),
            Ok(_) => {
                return Err(ClientError::Protocol(
                    "attach channel received a non-binary data frame".to_string(),
                ));
            }
            Err(tungstenite::Error::Io(error))
                if error.kind() == std::io::ErrorKind::WouldBlock
                    || error.kind() == std::io::ErrorKind::TimedOut =>
            {
                return Ok(RawPollEvent::Idle);
            }
            Err(error) => return Err(ClientError::transport(error)),
        }
    }
}

fn attach_params(pane: u64, takeover: bool) -> AttachParams {
    AttachParams {
        pane_id: WireId(pane),
        takeover,
        acknowledge: false,
        history: false,
    }
}

fn set_socket_read_timeout(socket: &mut Socket, timeout: Duration) -> Result<(), ClientError> {
    let stream = socket.get_mut();
    stream.set_read_timeout(timeout).map_err(io_error)
}

fn set_socket_write_timeout(socket: &mut Socket, timeout: Duration) -> Result<(), ClientError> {
    let stream = &socket.get_mut().stream;
    stream.set_write_timeout(timeout).map_err(io_error)
}

fn set_socket_io_timeout(socket: &mut Socket, timeout: Duration) -> Result<(), ClientError> {
    set_socket_read_timeout(socket, timeout)?;
    set_socket_write_timeout(socket, timeout)
}

fn remaining_until(deadline: Instant) -> Result<Duration, ClientError> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        Err(ClientError::Transport(
            "websocket operation deadline exceeded".to_string(),
        ))
    } else {
        Ok(remaining)
    }
}

fn io_error(error: io::Error) -> ClientError {
    ClientError::Transport(error.to_string())
}

fn require_token(token: &str) -> Result<(), ClientError> {
    if token.trim().is_empty() {
        return Err(ClientError::InvalidInput(
            "control token must not be empty".to_string(),
        ));
    }
    Ok(())
}

fn client_ws_config() -> WebSocketConfig {
    #[allow(deprecated)]
    WebSocketConfig {
        max_send_queue: None,
        write_buffer_size: 128 * 1024,
        max_write_buffer_size: 1024 * 1024,
        max_message_size: Some(MAX_WS_MESSAGE_SIZE),
        max_frame_size: Some(MAX_WS_FRAME_SIZE),
        accept_unmasked_frames: false,
    }
}

fn websocket_request(url: &str) -> Result<tungstenite::http::Request<()>, ClientError> {
    url.into_client_request().map_err(ClientError::transport)
}

fn websocket_origin(url: &str) -> Result<(String, u16), ClientError> {
    let request = websocket_request(url)?;
    let uri = request.uri();
    if uri.scheme_str() != Some("ws") {
        return Err(ClientError::InvalidInput(
            "client mode currently requires a ws:// endpoint".to_string(),
        ));
    }
    let host = uri
        .host()
        .ok_or_else(|| ClientError::InvalidInput("websocket endpoint has no host".to_string()))?
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    Ok((host, uri.port_u16().unwrap_or(80)))
}

fn validate_attach_path(url: &str) -> Result<(), ClientError> {
    let request = websocket_request(url)?;
    let uri = request.uri();
    if uri.path() != ATTACH_PATH || uri.query().is_some() {
        return Err(ClientError::InvalidInput(
            "attach URL must use the fixed /attach endpoint".to_string(),
        ));
    }
    Ok(())
}

fn validate_attach_url(url: &str, control_origin: &(String, u16)) -> Result<(), ClientError> {
    validate_attach_path(url)?;
    if &websocket_origin(url)? != control_origin {
        return Err(ClientError::InvalidInput(
            "attach URL must use the control endpoint origin".to_string(),
        ));
    }
    Ok(())
}

fn connect_websocket(url: &str, timeout: Duration) -> Result<Socket, ClientError> {
    let deadline = Instant::now() + timeout;
    let request = websocket_request(url)?;
    let uri = request.uri().clone();
    if uri.scheme_str() != Some("ws") {
        return Err(ClientError::InvalidInput(
            "client mode currently requires a ws:// endpoint".to_string(),
        ));
    }
    let host = uri
        .host()
        .ok_or_else(|| ClientError::InvalidInput("websocket endpoint has no host".to_string()))?
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_string();
    let port = uri.port_u16().unwrap_or(80);
    let addresses = if let Ok(ip) = host.parse() {
        vec![SocketAddr::new(ip, port)]
    } else {
        run_with_deadline(deadline, "DNS resolution", move || {
            (host.as_str(), port)
                .to_socket_addrs()
                .map(|addresses| addresses.collect())
        })?
    };
    let mut last_error = None;
    let mut stream = None;
    for address in addresses {
        let remaining = remaining_until(deadline)?;
        match TcpStream::connect_timeout(&address, remaining) {
            Ok(connected) => {
                stream = Some(connected);
                break;
            }
            Err(error) => last_error = Some(error),
        }
    }
    let stream = stream.ok_or_else(|| {
        ClientError::Transport(
            last_error
                .map(|error| error.to_string())
                .unwrap_or_else(|| "websocket endpoint resolved to no addresses".to_string()),
        )
    })?;
    stream.set_nodelay(true).map_err(io_error)?;
    websocket_handshake(request, Stream::Tcp(stream), deadline)
}

#[cfg(unix)]
fn open_unix_by(path: &Path, deadline: Instant) -> Result<UnixStream, ClientError> {
    if !path.is_absolute() {
        return Err(ClientError::InvalidInput(
            "Unix socket path must be absolute".to_string(),
        ));
    }
    let path = path.to_path_buf();
    run_with_deadline(deadline, "Unix socket connect", move || {
        UnixStream::connect(path)
    })
}

#[cfg(unix)]
fn unix_websocket(
    stream: UnixStream,
    url_path: &str,
    deadline: Instant,
) -> Result<Socket, ClientError> {
    let request = websocket_request(&format!("{UNIX_SOCKET_ORIGIN}{url_path}"))?;
    websocket_handshake(request, Stream::Unix(stream), deadline)
}

fn websocket_handshake(
    request: tungstenite::http::Request<()>,
    stream: Stream,
    deadline: Instant,
) -> Result<Socket, ClientError> {
    let remaining = remaining_until(deadline)?;
    stream.set_read_timeout(remaining).map_err(io_error)?;
    stream.set_write_timeout(remaining).map_err(io_error)?;
    let stream = PacedStream {
        stream,
        read_timeout: remaining,
        waits_for_bytes: true,
        has_read_all: false,
    };
    let (socket, _) =
        tungstenite::client::client_with_config(request, stream, Some(client_ws_config()))
            .map_err(handshake_error)?;
    Ok(socket)
}

/// A failed websocket handshake: [`ClientError::HandshakeDropped`] when the
/// server ended the connection under it (EOF or reset after the TCP
/// connect), as one at its connection limit does past the few refusals it
/// answers with 1013; anything else (a timeout, an HTTP refusal) is
/// [`ClientError::Transport`].
fn handshake_error<Role: tungstenite::handshake::HandshakeRole>(
    error: tungstenite::HandshakeError<Role>,
) -> ClientError {
    use std::io::ErrorKind;
    use tungstenite::error::{Error, ProtocolError};
    let dropped = match &error {
        tungstenite::HandshakeError::Failure(
            Error::ConnectionClosed
            | Error::AlreadyClosed
            | Error::Protocol(ProtocolError::HandshakeIncomplete),
        ) => true,
        tungstenite::HandshakeError::Failure(Error::Io(io)) => matches!(
            io.kind(),
            ErrorKind::ConnectionReset
                | ErrorKind::ConnectionAborted
                | ErrorKind::BrokenPipe
                | ErrorKind::UnexpectedEof
        ),
        _ => false,
    };
    if dropped {
        ClientError::HandshakeDropped(error.to_string())
    } else {
        ClientError::Transport(error.to_string())
    }
}

/// `ToSocketAddrs` and `UnixStream::connect` take no timeout, and the latter
/// waits on Linux while the listen backlog is full (unix(7)).
fn run_with_deadline<T: Send + 'static>(
    deadline: Instant,
    operation: &str,
    call: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> Result<T, ClientError> {
    remaining_until(deadline)?;
    let (result_tx, result_rx) = std::sync::mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("noa-ipc-connect".to_string())
        .spawn(move || {
            let _ = result_tx.send(call());
        })
        .map_err(|error| {
            ClientError::Transport(format!("failed to start websocket {operation}: {error}"))
        })?;

    let remaining = remaining_until(deadline)?;
    match result_rx.recv_timeout(remaining) {
        Ok(result) => result.map_err(io_error),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(ClientError::Transport(format!(
            "websocket {operation} deadline exceeded"
        ))),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err(ClientError::Transport(
            format!("websocket {operation} stopped unexpectedly"),
        )),
    }
}

/// What one text message means to a request waiting for response `id`.
#[derive(Debug)]
enum ResponseStep<T> {
    /// A notification, kept for [`Client::next_notification`].
    Notification(Notification),
    /// A response for another request; keep reading.
    Skip,
    /// The request's outcome.
    Done(Result<T, ClientError>),
}

fn protocol_error<T>(message: &str) -> ResponseStep<T> {
    ResponseStep::Done(Err(ClientError::Protocol(message.to_string())))
}

fn response_step<T: DeserializeOwned>(text: &str, id: u64) -> ResponseStep<T> {
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return protocol_error("control response is not valid JSON-RPC");
    };
    let value = match parse_notification(value) {
        Ok(notification) => return ResponseStep::Notification(notification),
        Err(value) => value,
    };
    let Ok(response) = RpcResponse::from_value(value) else {
        return protocol_error("control response is not valid JSON-RPC");
    };
    if response.id.as_u64() != Some(id) {
        return ResponseStep::Skip;
    }
    ResponseStep::Done(response.outcome())
}

fn is_answer(message: Value) -> bool {
    message.get("method").is_none()
        && RpcResponse::from_value(message).is_ok_and(|response| {
            response.id.is_u64()
                && !matches!(response.outcome::<Value>(), Err(ClientError::Protocol(_)))
        })
}

/// A JSON-RPC notification (a `method` and no `id`), or the value back for
/// a response. A notification's panels are moved out of it, not copied.
fn parse_notification(mut value: Value) -> Result<Notification, Value> {
    if value.get("id").is_some_and(|id| !id.is_null()) {
        return Err(value);
    }
    let Some(method) = value.get("method").and_then(Value::as_str) else {
        return Err(value);
    };
    if method == "noa.layout" {
        return Ok(layout_notification(value["params"].take()));
    }
    let state_changed = method == "noa.stateChanged";
    let params = value.get_mut("params");
    let dropped = params
        .as_ref()
        .and_then(|params| params.get("dropped"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if state_changed {
        let (panels, removed) = match params {
            Some(params) => (
                params
                    .get_mut("panels")
                    .and_then(|panels| serde_json::from_value::<Vec<Panel>>(panels.take()).ok()),
                params
                    .get_mut("removedPaneIds")
                    .map_or(Some(Vec::new()), |ids| removed_pane_ids(ids.take())),
            ),
            None => (None, Some(Vec::new())),
        };
        // A panel or removal list this client cannot read is reported as a
        // loss, so the caller re-reads state instead of missing a change.
        return Ok(match (panels, removed) {
            (Some(panels), Some(removed_pane_ids)) => Notification::StateChanged {
                panels,
                removed_pane_ids,
                dropped,
            },
            _ => Notification::StateChanged {
                panels: Vec::new(),
                removed_pane_ids: Vec::new(),
                dropped: true,
            },
        });
    }
    let method = value["method"].as_str().unwrap_or_default().to_string();
    Ok(Notification::Other { method, dropped })
}

fn layout_notification(params: Value) -> Notification {
    match serde_json::from_value::<LayoutParams>(params) {
        Ok(params) => Notification::Layout {
            windows: params.windows,
            removed_window_group_ids: params
                .removed_window_group_ids
                .into_iter()
                .map(|WireId(id)| id)
                .collect(),
            dropped: params.dropped,
        },
        Err(_) => Notification::lost_layouts(),
    }
}

/// A present `removedPaneIds` value as pane ids; `None` when it is not a list
/// of ids (`null` included: the server omits the key when it has none).
fn removed_pane_ids(ids: Value) -> Option<Vec<u64>> {
    let ids = serde_json::from_value::<Vec<WireId>>(ids).ok()?;
    Some(ids.into_iter().map(|WireId(id)| id).collect())
}

#[derive(serde::Deserialize)]
struct RpcResponse {
    #[serde(default)]
    jsonrpc: Option<String>,
    #[serde(default)]
    id: Value,
    #[serde(default)]
    result: Option<Value>,
    #[serde(default)]
    error: Option<RpcError>,
}

impl RpcResponse {
    /// `serde_json::from_value`, with `result` moved out of the object
    /// rather than rebuilt from it: the result is the bulk of a reply (a
    /// pane listing), and is converted again into the caller's type.
    fn from_value(value: Value) -> Result<Self, serde_json::Error> {
        // A sequence is a struct too, by position; leave that to serde.
        let Value::Object(mut object) = value else {
            return serde_json::from_value(value);
        };
        let mut field = |key| object.remove(key).unwrap_or(Value::Null);
        // Each field as its `#[serde(default)]` type reads it: `null` and
        // absent are the same.
        Ok(RpcResponse {
            jsonrpc: serde_json::from_value(field("jsonrpc"))?,
            id: field("id"),
            result: Some(field("result")).filter(|result| !result.is_null()),
            error: serde_json::from_value(field("error"))?,
        })
    }

    fn outcome<T: DeserializeOwned>(self) -> Result<T, ClientError> {
        let invalid = |message: &str| Err(ClientError::Protocol(message.to_string()));
        if self.jsonrpc.as_deref() != Some("2.0") {
            return invalid("control response has an invalid jsonrpc version");
        }
        if let Some(error) = self.error {
            return Err(error.into());
        }
        let Some(result) = self.result else {
            return invalid("control response has no result");
        };
        serde_json::from_value(result).or_else(|_| invalid("control result has an invalid shape"))
    }
}

/// Options of [`Client::send_text_with`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SendTextOptions {
    /// Send through the bracketed-paste-aware encoding (`false`: raw bytes).
    pub paste: bool,
    /// Refuse (`-32010`) instead of sending while the pane has not enabled
    /// bracketed paste. Only meaningful with `paste`.
    pub require_paste_mode: bool,
    /// Refuse (`-32010`) instead of sending while the pane's foreground
    /// process is a plain shell, probed by the server at the moment of the
    /// request (`refuseShell`).
    pub refuse_shell: bool,
}

#[derive(serde::Deserialize)]
struct RpcError {
    code: i64,
    message: String,
    #[serde(default)]
    data: Value,
}

#[derive(serde::Deserialize)]
struct ProgramsRunningData {
    panes: Vec<ClosingPane>,
}

impl From<RpcError> for ClientError {
    fn from(error: RpcError) -> Self {
        if error.code == ErrorCode::StaleRevision.code()
            && let Some(current) = error.data.get("revision").and_then(Value::as_u64)
        {
            return Self::StaleRevision { current };
        }
        if error.code == ErrorCode::LastPane.code() {
            return Self::LastPane;
        }
        if error.code == ErrorCode::ProgramsRunning.code()
            && let Ok(ProgramsRunningData { panes }) = ProgramsRunningData::deserialize(&error.data)
        {
            return Self::ProgramsRunning { panes };
        }
        if error.code == ErrorCode::AttachConflict.code() {
            if let Ok(LeaseLostData { taken_over: true }) = LeaseLostData::deserialize(&error.data)
            {
                return Self::AttachTakenOver;
            }
            if let Ok(AttachConflictData { takeover, holder }) =
                AttachConflictData::deserialize(&error.data)
            {
                return Self::AttachHeld {
                    holder,
                    can_take_over: takeover,
                };
            }
        }
        Self::Rpc {
            code: error.code,
            message: error.message,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("invalid client input: {0}")]
    InvalidInput(String),
    #[error("websocket transport error: {0}")]
    Transport(String),
    /// The server ended the connection during the websocket handshake,
    /// after the TCP connect succeeded: a server at its connection limit
    /// drops the refusals past the few it closes with 1013, so retrying
    /// later can succeed.
    #[error("the server dropped the connection during the websocket handshake: {0}")]
    HandshakeDropped(String),
    /// A request's response did not arrive within its deadline while the
    /// connection stayed open: the server may still answer (late), so this
    /// is not a lost connection.
    #[error("request timed out: {0}")]
    Timeout(String),
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("rpc error {code}: {message}")]
    Rpc { code: i64, message: String },
    #[error("stale revision; the window is at revision {current}")]
    StaleRevision { current: u64 },
    #[error("last pane: nothing else would stay open at the host")]
    LastPane,
    #[error("the close needs a confirmation of every pane that ends with it")]
    ProgramsRunning { panes: Vec<ClosingPane> },
    #[error("{ATTACH_HANDSHAKE_CLOSE_REASON}")]
    AttachHandshakeFailure,
    #[error("{ATTACH_TAKEN_OVER_CLOSE_REASON}")]
    AttachTakenOver,
    #[error("the pane is held by {}", .holder.as_deref().unwrap_or("another client"))]
    AttachHeld {
        holder: Option<String>,
        can_take_over: bool,
    },
    /// The server is at its connection limit and closed this connection
    /// with 1013 (Try Again Later); retrying later can succeed.
    #[error("the server has too many connections open (websocket closed: {0})")]
    TooManyConnections(String),
    /// The server closed the connection with 1009 (Message Too Big): a
    /// request was over its frame or message size bound.
    #[error("a request was too large for the server (websocket closed: {0})")]
    MessageTooBig(String),
    #[error("websocket closed: {0}")]
    Closed(String),
}

impl ClientError {
    fn transport(error: tungstenite::Error) -> Self {
        ClientError::Transport(error.to_string())
    }

    fn request_timeout(method: &str) -> Self {
        ClientError::Timeout(format!(
            "no response to {method} within the request deadline"
        ))
    }

    fn closed(frame: Option<tungstenite::protocol::CloseFrame<'static>>) -> Self {
        match frame {
            Some(frame) if frame.reason.starts_with("-32008") => {
                ClientError::AttachHandshakeFailure
            }
            Some(frame) if frame.reason == ATTACH_TAKEN_OVER_CLOSE_REASON => {
                ClientError::AttachTakenOver
            }
            Some(frame) if frame.code == CloseCode::Again => {
                ClientError::TooManyConnections(format!("{} {}", frame.code, frame.reason))
            }
            Some(frame) if frame.code == CloseCode::Size => {
                ClientError::MessageTooBig(format!("{} {}", frame.code, frame.reason))
            }
            Some(frame) => ClientError::Closed(format!("{} {}", frame.code, frame.reason)),
            None => ClientError::Closed("without close frame".to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::OkResult;
    use std::net::TcpListener;
    use std::thread;

    const PANEL: &str = r##"{"windowGroupId":"1","windowId":"1","paneId":"7","name":"w","cwd":"/r","busy":false,"attention":true,"preview":[{"row":0,"spans":[{"text":"a","fg":"#5fc4a0"},{"text":"b","fg":3}]}],"agent":{"kind":"claude","state":"running","seq":4},"parentPaneId":"1","label":"x"}"##;

    /// Messages a request can receive, each an edge of `response_step`.
    fn response_corpus() -> Vec<String> {
        let ok = format!(r#"{{"panels":[{PANEL}]}}"#);
        let mut dup_field = PANEL.replacen(r#""name":"w""#, r#""name":"w","name":"v""#, 1);
        dup_field = format!(r#"{{"panels":[{dup_field}]}}"#);
        [
            format!(r#"{{"id":5,"jsonrpc":"2.0","result":{ok}}}"#),
            format!(r#"{{"jsonrpc":"2.0","result":{ok},"id":5}}"#),
            format!(r#"{{"id":5,"result":{ok}}}"#),
            format!(r#"{{"id":5,"jsonrpc":"1.0","result":{ok}}}"#),
            format!(r#"{{"id":5,"jsonrpc":2,"result":{ok}}}"#),
            format!(r#"{{"id":5,"jsonrpc":null,"result":{ok}}}"#),
            r#"{"error":{"code":-32004,"message":"pane closed"},"id":5,"jsonrpc":"2.0"}"#.into(),
            format!(r#"{{"error":{{"code":-1,"message":"m"}},"id":5,"jsonrpc":"2.0","result":{ok}}}"#),
            r#"{"error":{"code":-1,"message":"m"},"id":5,"jsonrpc":"2.0","result":7}"#.into(),
            r#"{"error":{"code":"x","message":"m"},"id":5,"jsonrpc":"2.0"}"#.into(),
            format!(r#"{{"error":null,"id":5,"jsonrpc":"2.0","result":{ok}}}"#),
            r#"{"id":5,"jsonrpc":"2.0","result":null}"#.into(),
            r#"{"id":5,"jsonrpc":"2.0"}"#.into(),
            r#"{"id":5,"jsonrpc":"2.0","result":{"panels":7}}"#.into(),
            r#"{"id":5,"jsonrpc":"2.0","result":[]}"#.into(),
            format!(r#"{{"id":4,"jsonrpc":"2.0","result":{ok}}}"#),
            format!(r#"{{"id":"5","jsonrpc":"2.0","result":{ok}}}"#),
            format!(r#"{{"id":5.0,"jsonrpc":"2.0","result":{ok}}}"#),
            format!(r#"{{"id":-5,"jsonrpc":"2.0","result":{ok}}}"#),
            format!(r#"{{"jsonrpc":"2.0","result":{ok}}}"#),
            format!(r#"{{"id":null,"jsonrpc":"2.0","result":{ok}}}"#),
            format!(r#"{{"id":5,"jsonrpc":"2.0","method":"noa.x","result":{ok}}}"#),
            format!(r#"{{"id":5,"jsonrpc":"2.0","result":{ok},"extra":[1,{{"a":2}}]}}"#),
            format!(r#"{{"id":5,"jsonrpc":"2.0","result":{{"panels":[],"more":1}},"result":{ok}}}"#),
            format!(r#"{{"id":5,"id":4,"jsonrpc":"2.0","result":{ok}}}"#),
            format!(r#"{{"id":5,"jsonrpc":"2.0","result":{dup_field}}}"#),
            format!(r#"{{"jsonrpc":"2.0","method":"noa.stateChanged","params":{{"panels":[{PANEL}]}}}}"#),
            r#"{"jsonrpc":"2.0","method":"noa.stateChanged","params":{"dropped":true,"panels":[]}}"#.into(),
            r#"{"jsonrpc":"2.0","method":"noa.stateChanged","params":{"panels":[{"bad":1}]}}"#.into(),
            r#"{"jsonrpc":"2.0","method":"noa.output","params":{"dropped":true}}"#.into(),
            r#"{"id":null,"method":"noa.output"}"#.into(),
            r#"{"method":7,"id":5,"jsonrpc":"2.0","result":{"panels":[]}}"#.into(),
            format!(r#"{{"id":5,"jsonrpc":"2.0","result":{ok}}} trailing"#),
            format!(r#"  {{"id":5,"jsonrpc":"2.0","result":{ok}}}  "#),
            r#"[{"id":5,"jsonrpc":"2.0","result":{"panels":[]}}]"#.into(),
            r#"{"id":18446744073709551615,"jsonrpc":"2.0","result":{"panels":[]}}"#.into(),
            "not json".into(),
            String::new(),
        ]
        .into()
    }

    fn step_text<T: DeserializeOwned + std::fmt::Debug>(text: &str, id: u64) -> String {
        format!("{:?}", response_step::<T>(text, id))
    }

    /// [`response_step`] as it read every reply before the result was
    /// moved out: the envelope through serde's derive.
    fn response_step_by_derive<T: DeserializeOwned>(text: &str, id: u64) -> ResponseStep<T> {
        let Ok(value) = serde_json::from_str::<Value>(text) else {
            return protocol_error("control response is not valid JSON-RPC");
        };
        if let Some(notification) = parse_notification_by_ref(&value) {
            return ResponseStep::Notification(notification);
        }
        let Ok(response) = serde_json::from_value::<RpcResponse>(value) else {
            return protocol_error("control response is not valid JSON-RPC");
        };
        if response.id.as_u64() != Some(id) {
            return ResponseStep::Skip;
        }
        if response.jsonrpc.as_deref() != Some("2.0") {
            return protocol_error("control response has an invalid jsonrpc version");
        }
        if let Some(error) = response.error {
            return ResponseStep::Done(Err(ClientError::Rpc {
                code: error.code,
                message: error.message,
            }));
        }
        let Some(result) = response.result else {
            return protocol_error("control response has no result");
        };
        match serde_json::from_value(result) {
            Ok(result) => ResponseStep::Done(Ok(result)),
            Err(_) => protocol_error("control result has an invalid shape"),
        }
    }

    /// [`parse_notification`] as it was, reading a copy of the panels.
    fn parse_notification_by_ref(value: &Value) -> Option<Notification> {
        if value.get("id").is_some_and(|id| !id.is_null()) {
            return None;
        }
        let method = value.get("method")?.as_str()?;
        let params = value.get("params");
        let dropped = params
            .and_then(|params| params.get("dropped"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if method == "noa.stateChanged" {
            let panels = params
                .and_then(|params| params.get("panels"))
                .and_then(|panels| serde_json::from_value::<Vec<Panel>>(panels.clone()).ok());
            let removed = match params.and_then(|params| params.get("removedPaneIds")) {
                None => Some(Vec::new()),
                Some(ids) => serde_json::from_value::<Vec<WireId>>(ids.clone())
                    .ok()
                    .map(|ids| ids.into_iter().map(|id| id.0).collect()),
            };
            return Some(match (panels, removed) {
                (Some(panels), Some(removed_pane_ids)) => Notification::StateChanged {
                    panels,
                    removed_pane_ids,
                    dropped,
                },
                _ => Notification::StateChanged {
                    panels: Vec::new(),
                    removed_pane_ids: Vec::new(),
                    dropped: true,
                },
            });
        }
        Some(Notification::Other {
            method: method.to_string(),
            dropped,
        })
    }

    // REL-10/REL-04: the server's "busy" (1013) and "too big" (1009)
    // closes each have their own error, so a caller can tell them from the
    // server going away.
    #[test]
    fn busy_and_too_big_closes_are_their_own_errors() {
        use std::borrow::Cow;
        use tungstenite::protocol::CloseFrame;
        let close = |code, reason: &'static str| {
            ClientError::closed(Some(CloseFrame {
                code,
                reason: Cow::Borrowed(reason),
            }))
        };
        assert!(matches!(
            close(CloseCode::Again, crate::server::TOO_MANY_CONNECTIONS_REASON),
            ClientError::TooManyConnections(_)
        ));
        assert!(matches!(
            close(CloseCode::Size, crate::server::MESSAGE_TOO_BIG_REASON),
            ClientError::MessageTooBig(_)
        ));
        assert!(matches!(
            close(CloseCode::Away, "server shutdown"),
            ClientError::Closed(_)
        ));
    }

    // The limit leaves room for the request around the text inside the
    // server's 256 KiB frame bound.
    #[test]
    fn the_largest_send_text_fits_one_server_frame() {
        let text = "\"".repeat(MAX_SEND_TEXT_BYTES / 2 - 1);
        let encoded = serde_json::to_string(&text).unwrap();
        assert!(encoded.len() <= MAX_SEND_TEXT_BYTES);
        let request = serde_json::json!({
            "jsonrpc": "2.0",
            "id": u64::MAX,
            "method": "noa.sendText",
            "params": {
                "paneId": WireId(u64::MAX),
                "text": text,
                "paste": true,
                "requirePasteMode": true,
            },
        });
        assert!(request.to_string().len() <= crate::server::MAX_WS_FRAME_SIZE);
    }

    fn client_with_replies(replies: Vec<Value>) -> (Client, thread::JoinHandle<Vec<Value>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("ws://{}/", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let config = WebSocketConfig {
                max_frame_size: Some(crate::server::MAX_WS_FRAME_SIZE),
                ..WebSocketConfig::default()
            };
            let mut socket = tungstenite::accept_with_config(stream, Some(config)).unwrap();
            let hello = serde_json::json!({
                "protocolVersion": crate::protocol::PROTOCOL_VERSION,
                "grantedScopes": [],
                "serverVersion": "t",
            });
            let mut requests = Vec::new();
            for result in std::iter::once(hello).chain(replies) {
                let Message::Text(text) = socket.read().unwrap() else {
                    panic!("text request expected");
                };
                let request: Value = serde_json::from_str(&text).unwrap();
                socket
                    .send(Message::Text(
                        serde_json::json!({
                            "jsonrpc": "2.0", "id": request["id"], "result": result,
                        })
                        .to_string(),
                    ))
                    .unwrap();
                requests.push(request);
            }
            requests
        });
        let client = Client::connect_with_timeouts(
            &url,
            "token",
            ScopeSet::empty(),
            Duration::from_secs(2),
            Duration::from_secs(2),
        )
        .unwrap();
        (client, server)
    }

    #[test]
    fn oversized_requests_are_not_sent_and_leave_the_connection_usable() {
        let (mut client, server) = client_with_replies(vec![
            serde_json::json!({ "ok": true }),
            serde_json::json!({ "panels": [] }),
        ]);
        let overhead = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "noa.sendText",
            "params": { "paneId": "7", "text": "", "paste": false },
        })
        .to_string()
        .len();
        let at_limit = "x".repeat(crate::server::MAX_WS_FRAME_SIZE - overhead);
        client.send_text(7, &at_limit, false).unwrap();

        // The whole encoded frame is bounded, including its envelope,
        // escaping and multibyte text, rather than just the input length.
        for oversized in [
            format!("{at_limit}x"),
            "\n".repeat(crate::server::MAX_WS_FRAME_SIZE / 2),
            "あ".repeat(crate::server::MAX_WS_FRAME_SIZE / 3 + 1),
        ] {
            let result = client.send_text(7, &oversized, false);
            assert!(
                matches!(result, Err(ClientError::InvalidInput(_))),
                "{result:?}"
            );
        }
        let spawn = client.spawn_tab(
            None,
            &SpawnParams {
                config: Some(SpawnConfig {
                    env: [(
                        "PROMPT".to_string(),
                        "x".repeat(crate::server::MAX_WS_FRAME_SIZE),
                    )]
                    .into(),
                    ..SpawnConfig::default()
                }),
                ..SpawnParams::default()
            },
        );
        assert!(
            matches!(spawn, Err(ClientError::InvalidInput(_))),
            "{spawn:?}"
        );
        assert!(client.list_panels().unwrap().is_empty());
        drop(client);

        let requests = server.join().unwrap();
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[1]["method"], "noa.sendText");
        assert_eq!(requests[1]["params"]["text"], at_limit);
        assert_eq!(requests[2]["method"], "noa.listPanels");
    }

    #[test]
    fn mutation_methods_require_an_object_with_ok_true() {
        type Operation = fn(&mut Client) -> Result<(), ClientError>;
        let operations: [(&str, Operation); 6] = [
            ("noa.focusPane", |client| client.focus_pane(7)),
            ("noa.sendText", |client| client.send_text(7, "hello", false)),
            ("noa.detach", |client| client.detach(7)),
            ("noa.resizePane", |client| client.resize_pane(7, 80, 24)),
            ("noa.closePane", |client| client.close_pane(7)),
            ("noa.updateSubscription", |client| {
                client.update_subscription(&UpdateSubscriptionParams {
                    subscription_id: WireId(1),
                    events: None,
                    pane_ids: None,
                    fields: None,
                })
            }),
        ];
        let rejected = [
            serde_json::json!({ "ok": false }),
            serde_json::json!([true]),
            serde_json::json!({}),
            serde_json::json!({ "ok": "true" }),
        ];
        let replies = rejected
            .iter()
            .cloned()
            .chain(std::iter::once(serde_json::json!({ "ok": true })))
            .flat_map(|reply| std::iter::repeat_n(reply, operations.len()))
            .collect();
        let (mut client, server) = client_with_replies(replies);
        for response in rejected {
            for (method, operation) in operations {
                let result = operation(&mut client);
                assert!(
                    matches!(&result, Err(ClientError::Protocol(message)) if message.contains(method)),
                    "{method} accepted {response}: {result:?}"
                );
            }
        }
        for (_, operation) in operations {
            operation(&mut client).unwrap();
        }
        drop(client);
        let requests = server.join().unwrap();
        for (index, request) in requests.iter().skip(1).enumerate() {
            assert_eq!(request["method"], operations[index % operations.len()].0);
        }
    }

    #[test]
    fn a_notification_reads_as_from_a_copy_of_its_panels() {
        let mut corpus = response_corpus();
        corpus.extend(
            [
                r#"{"method":"noa.stateChanged"}"#,
                r#"{"method":"noa.stateChanged","params":7}"#,
                r#"{"method":"noa.stateChanged","params":[{"panels":[]}]}"#,
                r#"{"method":"noa.stateChanged","params":{"dropped":"yes","panels":[]}}"#,
                r#"{"method":"noa.stateChanged","params":{"dropped":false,"panels":null}}"#,
                r#"{"method":"noa.stateChanged","params":{"panels":[],"dropped":true},"id":null}"#,
                r#"{"method":"noa.output","params":{"dropped":true,"panels":[]},"id":0}"#,
                r#"{"method":"","params":{}}"#,
                r#"{"method":["noa.stateChanged"]}"#,
                r#"[{"method":"noa.stateChanged"}]"#,
                r#"{"method":"noa.stateChanged","params":{"panels":[],"removedPaneIds":["13"]}}"#,
                r#"{"method":"noa.stateChanged","params":{"panels":[],"removedPaneIds":["13","14"],"dropped":true}}"#,
                r#"{"method":"noa.stateChanged","params":{"panels":[],"removedPaneIds":[13]}}"#,
                r#"{"method":"noa.stateChanged","params":{"panels":[],"removedPaneIds":[]}}"#,
                r#"{"method":"noa.stateChanged","params":{"panels":[],"removedPaneIds":null}}"#,
                r#"{"method":"noa.stateChanged","params":{"panels":[],"removedPaneIds":7}}"#,
                r#"{"method":"noa.stateChanged","params":{"panels":[],"removedPaneIds":["x"]}}"#,
                r#"{"method":"noa.stateChanged","params":{"panels":[],"removedPaneIds":[{"a":1}]}}"#,
                r#"{"method":"noa.stateChanged","params":{"panels":[{"bad":1}],"removedPaneIds":["13"]}}"#,
                r#"{"method":"noa.stateChanged","params":{"removedPaneIds":["13"]}}"#,
                r#"{"method":"noa.output","params":{"removedPaneIds":7}}"#,
            ]
            .map(String::from),
        );
        corpus.push(format!(
            r#"{{"method":"noa.stateChanged","params":{{"panels":[{PANEL}],"removedPaneIds":["8"]}}}}"#
        ));
        for text in &corpus {
            let Ok(value) = serde_json::from_str::<Value>(text) else {
                continue;
            };
            let old = parse_notification_by_ref(&value);
            match parse_notification(value.clone()) {
                Ok(notification) => {
                    assert_eq!(
                        format!("{old:?}"),
                        format!("{:?}", Some(notification)),
                        "{text}"
                    );
                }
                Err(back) => {
                    assert!(old.is_none(), "{text}");
                    assert_eq!(back, value, "a response comes back untouched: {text}");
                }
            }
        }
    }

    fn state_changed(text: &str) -> (Vec<Panel>, Vec<u64>, bool) {
        let value = serde_json::from_str::<Value>(text).unwrap();
        match parse_notification(value) {
            Ok(Notification::StateChanged {
                panels,
                removed_pane_ids,
                dropped,
            }) => (panels, removed_pane_ids, dropped),
            other => panic!("not a stateChanged: {other:?}"),
        }
    }

    #[test]
    fn removed_pane_ids_are_read_when_present() {
        let (panels, removed, dropped) = state_changed(&format!(
            r#"{{"jsonrpc":"2.0","method":"noa.stateChanged","params":{{"panels":[{PANEL}],"removedPaneIds":["13","14"],"dropped":true}}}}"#
        ));
        assert_eq!(panels.len(), 1);
        assert_eq!(panels[0].pane_id, WireId(7));
        assert_eq!(removed, [13, 14]);
        assert!(dropped);
    }

    #[test]
    fn absent_removed_pane_ids_read_as_none_removed() {
        let (panels, removed, dropped) = state_changed(&format!(
            r#"{{"jsonrpc":"2.0","method":"noa.stateChanged","params":{{"panels":[{PANEL}]}}}}"#
        ));
        assert_eq!(panels.len(), 1);
        assert!(removed.is_empty());
        assert!(!dropped);
    }

    #[test]
    fn a_removal_only_frame_reads_as_removals_with_no_panels() {
        let (panels, removed, dropped) = state_changed(
            r#"{"jsonrpc":"2.0","method":"noa.stateChanged","params":{"panels":[],"removedPaneIds":["13"]}}"#,
        );
        assert!(panels.is_empty());
        assert_eq!(removed, [13]);
        assert!(!dropped);
    }

    // A removal list this client cannot read may hide a closed pane, so it
    // reads as a loss (re-list), the same as an unreadable `panels`, and
    // the readable panels beside it are not delivered either.
    #[test]
    fn malformed_removed_pane_ids_read_as_a_loss() {
        for ids in [
            "7",
            "null",
            r#"["x"]"#,
            r#"[{"a":1}]"#,
            r#""13""#,
            r#"{"13":1}"#,
        ] {
            let (panels, removed, dropped) = state_changed(&format!(
                r#"{{"jsonrpc":"2.0","method":"noa.stateChanged","params":{{"panels":[{PANEL}],"removedPaneIds":{ids}}}}}"#
            ));
            assert!(panels.is_empty(), "{ids}");
            assert!(removed.is_empty(), "{ids}");
            assert!(dropped, "{ids}");
        }
    }

    #[test]
    fn events_and_fields_of_a_newer_server_do_not_end_the_connection() {
        let layout = |windows: Value| {
            serde_json::json!({
                "jsonrpc": "2.0", "method": "noa.layout",
                "params": { "windows": windows, "later": 1 },
            })
        };
        let window = |state: &str| {
            serde_json::json!([{
                "windowGroupId": "1", "revision": 2, "later": {}, "tabs": [{
                    "windowId": "3", "title": "t", "autoApprove": false, "later": [],
                    "root": { "paneId": "5", "cols": 80, "rows": 24, "later": null },
                    "floats": [{
                        "paneId": "6", "cols": 20, "rows": 3, "state": state,
                        "x": 0, "y": 0, "w": 1, "h": 1
                    }],
                }],
            }])
        };
        let frames = [
            serde_json::json!({ "jsonrpc": "2.0", "method": "noa.later", "params": [1] }),
            layout(window("normal")),
            layout(window("docked")),
            serde_json::json!({ "jsonrpc": "2.0", "method": "noa.layout" }),
            serde_json::json!({
                "jsonrpc": "2.0", "id": 2, "result": { "windows": window("normal"), "later": 1 }
            }),
        ];
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("ws://{}/", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            let mut socket = tungstenite::accept(listener.accept().unwrap().0).unwrap();
            socket.read().unwrap();
            let hello = serde_json::json!({
                "jsonrpc": "2.0", "id": 1, "result": {
                    "protocolVersion": crate::protocol::PROTOCOL_VERSION,
                    "grantedScopes": [], "serverVersion": "t",
                },
            });
            socket.send(Message::Text(hello.to_string())).unwrap();
            socket.read().unwrap();
            for frame in frames {
                socket.send(Message::Text(frame.to_string())).unwrap();
            }
        });
        let patience = Duration::from_secs(60);
        let mut client =
            Client::connect_with_timeouts(&url, "token", ScopeSet::empty(), patience, patience)
                .unwrap();

        let listed = client.list_windows().unwrap();

        let mut next = || client.next_notification(patience).unwrap();
        assert!(
            matches!(next(), Some(Notification::Other { method, .. }) if method == "noa.later")
        );
        assert!(matches!(
            next(),
            Some(Notification::Layout { windows, dropped: false, .. }) if windows == listed
        ));
        for _ in 0..2 {
            assert!(matches!(
                next(),
                Some(Notification::Layout { windows, dropped: true, .. }) if windows.is_empty()
            ));
        }
        drop(client);
        server.join().unwrap();
    }

    #[test]
    fn a_full_buffer_reports_a_loss_on_the_kind_that_was_lost() {
        let layout = || layout_notification(serde_json::json!({ "windows": [] }));
        let other = || Notification::Other {
            method: "noa.output".to_string(),
            dropped: false,
        };
        let buffered = |oldest: [Notification; 2]| {
            let (mut client, server) = client_with_replies(Vec::new());
            for notification in oldest {
                client.push_notification(notification);
            }
            while client.notifications.len() < MAX_BUFFERED_NOTIFICATIONS {
                client.push_notification(other());
            }
            client.push_notification(other());
            server.join().unwrap();
            client
        };

        let mut client = buffered([layout(), other()]);
        assert!(matches!(
            client.pop_notification(),
            Some(Notification::Layout { dropped: true, .. })
        ));
        assert!(matches!(
            client.pop_notification(),
            Some(Notification::Other { dropped: false, .. })
        ));

        let mut client = buffered([other(), layout()]);
        assert!(matches!(
            client.pop_notification(),
            Some(Notification::Layout { dropped: false, .. })
        ));
        assert!(matches!(
            client.pop_notification(),
            Some(Notification::Other { dropped: true, .. })
        ));
    }

    #[test]
    fn a_reply_reads_as_through_the_derived_envelope() {
        let mut corpus = response_corpus();
        // Envelopes serde's derive also reads by position, and odd fields.
        corpus.extend(
            [
                r#"["2.0",5,{"panels":[]}]"#,
                r#"["2.0",5,null,[-1,"m"]]"#,
                r#"["2.0"]"#,
                r#"{"id":5,"jsonrpc":"2.0","error":[-2,"seq"]}"#,
                r#"{"id":5,"jsonrpc":"2.0","error":{"code":1,"message":"m","data":{}}}"#,
                r#"{"id":5,"jsonrpc":"2.0","error":{"code":1}}"#,
                r#"{"id":5,"jsonrpc":"2.0","error":7,"result":{"panels":[]}}"#,
                r#"{"id":5,"jsonrpc":["2.0"],"result":{"panels":[]}}"#,
                r#"{"id":{"n":5},"jsonrpc":"2.0","result":{"panels":[]}}"#,
                r#"5"#,
                r#"null"#,
                r#""text""#,
            ]
            .map(String::from),
        );
        for id in [4, 5, u64::MAX] {
            for text in &corpus {
                assert_eq!(
                    step_text::<ListPanelsResult>(text, id),
                    format!(
                        "{:?}",
                        response_step_by_derive::<ListPanelsResult>(text, id)
                    ),
                    "{text}"
                );
                assert_eq!(
                    step_text::<Value>(text, id),
                    format!("{:?}", response_step_by_derive::<Value>(text, id)),
                    "{text}"
                );
                assert_eq!(
                    step_text::<OkResult>(text, id),
                    format!("{:?}", response_step_by_derive::<OkResult>(text, id)),
                    "{text}"
                );
            }
        }
    }

    #[test]
    fn response_steps_are_pinned() {
        let corpus = response_corpus();
        let steps: Vec<String> = corpus
            .iter()
            .map(|text| step_text::<ListPanelsResult>(text, 5))
            .collect();
        fn kind(step: &str) -> &str {
            if step.starts_with("Done(Ok") {
                "ok"
            } else if step.starts_with("Done(Err(Rpc") {
                "rpc"
            } else if step.starts_with("Done(Err(Protocol") {
                "protocol"
            } else if step.starts_with("Notification") {
                "notification"
            } else {
                step
            }
        }
        let kinds: Vec<&str> = steps.iter().map(|step| kind(step)).collect();
        assert_eq!(
            kinds,
            [
                "ok",
                "ok",
                "protocol",
                "protocol",
                "protocol",
                "protocol",
                "rpc",
                "rpc",
                "rpc",
                "protocol",
                "ok",
                "protocol",
                "protocol",
                "protocol",
                "protocol",
                "Skip",
                "Skip",
                "Skip",
                "Skip",
                "Skip",
                "Skip",
                "ok",
                "ok",
                "ok",
                "Skip",
                "ok",
                "notification",
                "notification",
                "notification",
                "notification",
                "notification",
                "ok",
                "protocol",
                "ok",
                "protocol",
                "Skip",
                "protocol",
                "protocol",
            ]
        );
        // The last of duplicated keys wins, as a `Value` keeps it.
        assert!(steps[23].contains(r#"name: "w""#), "{}", steps[23]);
        assert!(steps[25].contains(r#"name: "v""#), "{}", steps[25]);
        assert!(steps[6].contains("-32004") && steps[6].contains("pane closed"));
        assert!(steps[29].contains("dropped: true"), "{}", steps[29]);
    }

    // Review finding #6: only a connection the server ended under the
    // handshake is retried by `+ctl`; a timeout or an HTTP refusal is not.
    #[test]
    fn a_dropped_handshake_is_told_from_other_failures() {
        use tungstenite::error::{Error, ProtocolError};
        type Failed = tungstenite::HandshakeError<
            tungstenite::handshake::client::ClientHandshake<std::io::Cursor<Vec<u8>>>,
        >;
        for error in [
            Error::Protocol(ProtocolError::HandshakeIncomplete),
            Error::ConnectionClosed,
            Error::Io(std::io::ErrorKind::ConnectionReset.into()),
            Error::Io(std::io::ErrorKind::BrokenPipe.into()),
        ] {
            let mapped = handshake_error(Failed::Failure(error));
            assert!(
                matches!(mapped, ClientError::HandshakeDropped(_)),
                "{mapped:?}"
            );
        }
        for error in [
            Error::Io(std::io::ErrorKind::TimedOut.into()),
            Error::Io(std::io::ErrorKind::WouldBlock.into()),
            Error::Protocol(ProtocolError::WrongHttpMethod),
        ] {
            let mapped = handshake_error(Failed::Failure(error));
            assert!(matches!(mapped, ClientError::Transport(_)), "{mapped:?}");
        }
    }

    // Review finding #6: past its few 1013 refusals, a full server drops a
    // connection during the handshake; that read as an unreachable Noa.
    #[test]
    fn a_connection_dropped_during_the_handshake_is_handshake_dropped() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("ws://{}/", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            drop(stream);
        });
        let result = Client::connect_with_timeouts(
            &url,
            "token",
            ScopeSet::empty(),
            Duration::from_secs(2),
            Duration::from_secs(2),
        );
        assert!(
            matches!(result, Err(ClientError::HandshakeDropped(_))),
            "{:?}",
            result.err()
        );
        server.join().unwrap();
    }

    #[test]
    fn control_hello_has_a_bounded_response_deadline() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("ws://{}/", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut socket = tungstenite::accept(stream).unwrap();
            assert!(matches!(socket.read().unwrap(), Message::Text(_)));
            thread::sleep(Duration::from_millis(200));
        });

        let started = Instant::now();
        let result = Client::connect_with_timeouts(
            &url,
            "token",
            ScopeSet::empty(),
            Duration::from_millis(100),
            Duration::from_millis(50),
        );
        assert!(matches!(result, Err(ClientError::Timeout(_))));
        assert!(started.elapsed() < Duration::from_secs(1));
        server.join().unwrap();
    }

    // Review finding: a request past its deadline on a live connection read
    // as a lost connection (`Transport`), which ended a long `+ctl wait`.
    // It is its own error, and the connection keeps working afterwards: the
    // late response is skipped by the next request.
    #[test]
    fn a_request_past_its_deadline_is_a_timeout_and_the_connection_survives() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("ws://{}/", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut socket = tungstenite::accept(stream).unwrap();
            let id = |message: Message| -> u64 {
                let Message::Text(text) = message else {
                    panic!("text request expected");
                };
                serde_json::from_str::<Value>(&text).unwrap()["id"]
                    .as_u64()
                    .unwrap()
            };
            let hello = id(socket.read().unwrap());
            let reply = |id: u64, result: Value| {
                Message::Text(
                    serde_json::json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string(),
                )
            };
            socket
                .send(reply(
                    hello,
                    serde_json::json!({
                        "protocolVersion": crate::protocol::PROTOCOL_VERSION,
                        "grantedScopes": [],
                        "serverVersion": "t",
                    }),
                ))
                .unwrap();
            // The first listing is answered only after the client gave up.
            let slow = id(socket.read().unwrap());
            thread::sleep(Duration::from_millis(150));
            socket
                .send(reply(slow, serde_json::json!({ "panels": [] })))
                .unwrap();
            let next = id(socket.read().unwrap());
            socket
                .send(reply(next, serde_json::json!({ "panels": [] })))
                .unwrap();
            let _ = socket.read();
        });

        let mut client = Client::connect_with_timeouts(
            &url,
            "token",
            ScopeSet::empty(),
            Duration::from_secs(2),
            Duration::from_millis(50),
        )
        .unwrap();
        // The hello's serverVersion is kept for the client's own requests.
        assert_eq!(client.server_version(), "t");
        let first: Result<ListPanelsResult, _> = client.request_with_timeout(
            "noa.listPanels",
            serde_json::json!({}),
            Duration::from_millis(50),
        );
        assert!(matches!(first, Err(ClientError::Timeout(_))), "{first:?}");
        thread::sleep(Duration::from_millis(200));
        assert!(client.list_panels().unwrap().is_empty());
        drop(client);
        server.join().unwrap();
    }

    // AC-4: `subscribe` sends the request it sent before `fields` existed
    // (no `fields` key); `subscribe_with` adds the key only when asked.
    #[test]
    fn subscribe_sends_no_fields_key_and_subscribe_with_sends_one() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("ws://{}/", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut socket = tungstenite::accept(stream).unwrap();
            let mut requests = Vec::new();
            for result in [
                serde_json::json!({
                    "protocolVersion": crate::protocol::PROTOCOL_VERSION,
                    "grantedScopes": ["read"],
                    "serverVersion": "t",
                }),
                serde_json::json!({ "subscriptionId": "1" }),
                serde_json::json!({ "subscriptionId": "2" }),
            ] {
                let Message::Text(text) = socket.read().unwrap() else {
                    panic!("text request expected");
                };
                let id = serde_json::from_str::<Value>(&text).unwrap()["id"].clone();
                socket
                    .send(Message::Text(
                        serde_json::json!({ "jsonrpc": "2.0", "id": id, "result": result })
                            .to_string(),
                    ))
                    .unwrap();
                requests.push(text);
            }
            requests
        });

        let mut client = Client::connect_with_timeouts(
            &url,
            "token",
            ScopeSet::from_strings(["read"]),
            Duration::from_secs(2),
            Duration::from_secs(2),
        )
        .unwrap();
        let events = [EventKind::StateChanged];
        assert_eq!(client.subscribe(&events, Some(&[3])).unwrap(), 1);
        assert_eq!(
            client
                .subscribe_with(&events, None, Some(&[PanelField::Agent]))
                .unwrap(),
            2
        );
        drop(client);
        let requests = server.join().unwrap();

        // The request exactly as `subscribe` built it before `fields`.
        assert_eq!(
            requests[1],
            r#"{"id":2,"jsonrpc":"2.0","method":"noa.subscribe","params":{"events":["state_changed"],"paneIds":["3"]}}"#
        );
        let with_fields: Value = serde_json::from_str(&requests[2]).unwrap();
        assert_eq!(
            with_fields["params"],
            serde_json::json!({
                "events": ["state_changed"],
                "paneIds": null,
                "fields": ["agent"],
            })
        );
    }

    // AC-3: only `{"ok":true}` confirms an update; `ok:false` is not success.
    #[test]
    fn update_subscription_rejects_a_negative_ok_response() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("ws://{}/", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut socket = tungstenite::accept(stream).unwrap();
            for result in [
                serde_json::json!({
                    "protocolVersion": crate::protocol::PROTOCOL_VERSION,
                    "grantedScopes": ["read"],
                    "serverVersion": "t",
                }),
                serde_json::json!({ "ok": false }),
                serde_json::json!({ "ok": true }),
            ] {
                let Message::Text(text) = socket.read().unwrap() else {
                    panic!("text request expected");
                };
                let id = serde_json::from_str::<Value>(&text).unwrap()["id"].clone();
                socket
                    .send(Message::Text(
                        serde_json::json!({ "jsonrpc": "2.0", "id": id, "result": result })
                            .to_string(),
                    ))
                    .unwrap();
            }
        });

        let mut client = Client::connect_with_timeouts(
            &url,
            "token",
            ScopeSet::from_strings(["read"]),
            Duration::from_secs(2),
            Duration::from_secs(2),
        )
        .unwrap();
        let params = UpdateSubscriptionParams {
            subscription_id: WireId(1),
            events: None,
            pane_ids: None,
            fields: None,
        };
        let negative = client.update_subscription(&params);
        assert!(
            matches!(negative, Err(ClientError::Protocol(_))),
            "{negative:?}"
        );
        client.update_subscription(&params).unwrap();
        drop(client);
        server.join().unwrap();
    }

    // Only a JSON object with `"ok": true` confirms an update; serde would
    // otherwise read `OkResult` from the array `[true]` by position.
    #[test]
    fn update_subscription_rejects_a_non_object_result() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("ws://{}/", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut socket = tungstenite::accept(stream).unwrap();
            for result in [
                serde_json::json!({
                    "protocolVersion": crate::protocol::PROTOCOL_VERSION,
                    "grantedScopes": ["read"],
                    "serverVersion": "t",
                }),
                serde_json::json!([true]),
                serde_json::json!({ "ok": true }),
            ] {
                let Message::Text(text) = socket.read().unwrap() else {
                    panic!("text request expected");
                };
                let id = serde_json::from_str::<Value>(&text).unwrap()["id"].clone();
                socket
                    .send(Message::Text(
                        serde_json::json!({ "jsonrpc": "2.0", "id": id, "result": result })
                            .to_string(),
                    ))
                    .unwrap();
            }
        });

        let mut client = Client::connect_with_timeouts(
            &url,
            "token",
            ScopeSet::from_strings(["read"]),
            Duration::from_secs(2),
            Duration::from_secs(2),
        )
        .unwrap();
        let params = UpdateSubscriptionParams {
            subscription_id: WireId(1),
            events: None,
            pane_ids: None,
            fields: None,
        };
        let array = client.update_subscription(&params);
        assert!(matches!(array, Err(ClientError::Protocol(_))), "{array:?}");
        client.update_subscription(&params).unwrap();
        drop(client);
        server.join().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_raw_channel_is_at_rest_only_once_every_message_of_one_write_was_taken() {
        use std::io::Write as _;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let reservation = AttachResult {
            attach_url: format!("ws://{}/attach", listener.local_addr().unwrap()),
            attach_token: "one-time-token".to_string(),
            acknowledge: false,
            history: false,
        };
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut socket = tungstenite::accept(stream).unwrap();
            socket.read().unwrap();
            let seed_and_output = [
                &[0x82, 4][..],
                b"seed",
                &[0x82, 0],
                &[0x82, 3],
                b"one",
                &[0x8a, 0],
                &[0x82, 3],
                b"two",
                &[0x82, 5],
                b"th",
            ];
            let mut stream = socket.get_ref();
            stream.write_all(&seed_and_output.concat()).unwrap();
            socket
        });

        let mut raw = AttachClient::connect(1, &reservation).unwrap();
        let socket = server.join().unwrap();
        assert_eq!(raw.seed(), b"seed");
        let mut taken = Vec::new();
        while raw.socket_at_rest().is_none() {
            taken.extend(raw.received_raw().unwrap());
        }
        assert_eq!(taken, [b"one", b"two"]);
        assert!(raw.take_pong());

        socket.get_ref().write_all(b"ree").unwrap();
        let (_waker, wakes) = crate::wake_pair().unwrap();
        assert!(wakes.sleep(raw.socket_at_rest(), None));
        assert_eq!(raw.received_raw().unwrap().unwrap(), b"three");
        assert_eq!(raw.socket_at_rest(), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_raw_channel_read_after_an_idle_poll_is_not_at_rest_while_a_message_is_left() {
        use std::io::Write as _;

        let (mut far, near) = UnixStream::pair().unwrap();
        let stream = PacedStream {
            stream: Stream::Unix(near),
            read_timeout: Duration::from_millis(1),
            waits_for_bytes: true,
            has_read_all: false,
        };
        let role = tungstenite::protocol::Role::Client;
        let mut raw = AttachClient {
            pane: 1,
            socket: tungstenite::WebSocket::from_raw_socket(stream, role, None),
            seed: Vec::new(),
            seed_history: None,
            pong_received: false,
            acknowledges: false,
            applied_bytes: 0,
            acknowledged_bytes: 0,
            arriving_repaint: None,
        };
        raw.set_poll_timeout(Duration::from_millis(1)).unwrap();
        assert_eq!(raw.poll_raw().unwrap(), None);
        assert!(raw.socket_at_rest().is_some());

        far.write_all(&[0x82, 1, b'A', 0x82, 1, b'B']).unwrap();
        assert_eq!(raw.read_raw().unwrap(), b"A");
        assert_eq!(raw.socket_at_rest(), None);
        assert_eq!(raw.received_raw().unwrap().unwrap(), b"B");
    }

    #[test]
    fn attach_seed_has_a_bounded_response_deadline() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let reservation = AttachResult {
            attach_url: format!("ws://{}/attach", listener.local_addr().unwrap()),
            attach_token: "one-time-token".to_string(),
            acknowledge: false,
            history: false,
        };
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut socket = tungstenite::accept(stream).unwrap();
            assert_eq!(
                socket.read().unwrap(),
                Message::Binary(b"one-time-token".to_vec())
            );
            thread::sleep(Duration::from_millis(200));
        });

        let started = Instant::now();
        let result = AttachClient::connect_with_timeouts(
            1,
            &reservation,
            Duration::from_millis(100),
            Duration::from_millis(50),
        );
        assert!(matches!(result, Err(ClientError::Transport(_))));
        assert!(started.elapsed() < Duration::from_secs(1));
        server.join().unwrap();
    }

    fn answer_to_an_announced_repaint(announced: &Value) -> Result<(), ClientError> {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let reservation = AttachResult {
            attach_url: format!("ws://{}/attach", listener.local_addr().unwrap()),
            attach_token: "token".to_string(),
            acknowledge: true,
            history: false,
        };
        let announced = Message::Text(announced.to_string());
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut socket = tungstenite::accept(stream).unwrap();
            socket.read().unwrap();
            socket.send(Message::Binary(Vec::new())).unwrap();
            socket.send(announced).unwrap();
            socket.send(Message::Binary(vec![b' '; 4])).unwrap();
            while socket.read().is_ok() {}
        });
        let mut client = AttachClient::connect(1, &reservation).unwrap();
        let answer = loop {
            match client.poll_output() {
                Ok(None | Some(AttachOutput::RepaintAnnounced)) => {}
                Ok(Some(_)) => break Ok(()),
                Err(error) => break Err(error),
            }
        };
        drop(client);
        server.join().unwrap();
        answer
    }

    #[test]
    fn a_repaint_of_a_size_that_no_pane_may_have_is_refused() {
        let repaint =
            |cols: u16, rows: u16| serde_json::json!({ "repaint": 4, "cols": cols, "rows": rows });
        for (cols, rows) in [(1, 1), (4096, 256), (256, 4096)] {
            answer_to_an_announced_repaint(&repaint(cols, rows)).unwrap();
        }
        for (cols, rows) in [(0, 24), (80, 0), (4097, 1), (1, 4097), (4096, 257)] {
            let answer = answer_to_an_announced_repaint(&repaint(cols, rows));
            assert!(
                matches!(answer, Err(ClientError::Protocol(_))),
                "{cols} x {rows}: {answer:?}"
            );
        }
    }

    #[test]
    fn attach_url_is_fixed_to_the_control_origin_and_path() {
        let origin = websocket_origin("ws://127.0.0.1:61771/").unwrap();
        assert!(validate_attach_url("ws://127.0.0.1:61771/attach", &origin).is_ok());
        assert!(validate_attach_url("ws://127.0.0.1:61772/attach", &origin).is_err());
        assert!(validate_attach_url("ws://127.0.0.1:61771/other", &origin).is_err());
        assert!(validate_attach_url("ws://127.0.0.1:61771/attach?x=1", &origin).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_unix_stream_whose_peer_has_closed_still_yields_what_it_sent() {
        use std::io::{Read, Write};
        let (near, mut far) = UnixStream::pair().unwrap();
        far.write_all(b"last words").unwrap();
        drop(far);

        let mut stream = Stream::Unix(near);
        stream.set_read_timeout(Duration::from_secs(1)).unwrap();
        stream.set_write_timeout(Duration::from_secs(1)).unwrap();
        let mut received = Vec::new();
        stream.read_to_end(&mut received).unwrap();
        assert_eq!(received, b"last words");
    }

    #[cfg(unix)]
    #[test]
    fn an_end_that_comes_as_a_read_begins_is_read_at_either_end_of_a_unix_socket() {
        use std::io::{Read as _, Write as _};
        use std::net::Shutdown;

        let patience = Duration::from_secs(30);
        let (ended, end) = std::sync::mpsc::channel();
        for round in 0..40_000 {
            let (near, far) = UnixStream::pair().unwrap();
            let own = near.try_clone().unwrap();
            let mut stream = PacedStream {
                stream: Stream::Unix(near),
                read_timeout: patience,
                waits_for_bytes: true,
                has_read_all: false,
            };
            let ended = ended.clone();
            thread::spawn(move || {
                let _ = stream.write_all(b"request");
                stream.set_read_timeout(patience).unwrap();
                ended.send(stream.read(&mut [0]).ok()).unwrap();
            });
            if round % 2 == 0 {
                far.shutdown(Shutdown::Write).unwrap();
            } else {
                own.shutdown(Shutdown::Both).unwrap();
            }
            assert_eq!(end.recv_timeout(2 * patience), Ok(Some(0)), "round {round}");
        }
    }

    #[cfg(unix)]
    fn client_that_was_sent(messages: Vec<Value>) -> (Client, tungstenite::WebSocket<UnixStream>) {
        let (near, far) = UnixStream::pair().unwrap();
        let (written_tx, written_rx) = std::sync::mpsc::channel();
        let server = thread::spawn(move || {
            let mut far = tungstenite::accept(far).unwrap();
            let hello = far.read().unwrap().into_text().unwrap();
            let id = serde_json::from_str::<Value>(&hello).unwrap()["id"].clone();
            let answer = serde_json::json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": crate::protocol::PROTOCOL_VERSION,
                    "serverVersion": "0",
                    "grantedScopes": [],
                },
            });
            far.write(Message::Text(answer.to_string())).unwrap();
            for message in messages {
                far.write(Message::Text(message.to_string())).unwrap();
            }
            far.flush().unwrap();
            written_tx.send(()).unwrap();
            far
        });
        let (path, patience) = (Path::new("/noa.sock"), Duration::from_secs(30));
        let client =
            Client::connect_unix_over(near, path, "token", ScopeSet::empty(), patience).unwrap();
        written_rx.recv().unwrap();
        (client, server.join().unwrap())
    }

    #[cfg(unix)]
    #[test]
    fn a_message_that_is_no_notification_and_no_answer_is_reported_once() {
        let late_answer = serde_json::json!({ "jsonrpc": "2.0", "id": 1, "result": {} });
        let nameless = serde_json::json!({ "jsonrpc": "2.0", "method": 7 });
        let last = serde_json::json!({ "jsonrpc": "2.0", "method": "noa.last" });
        let (mut client, _server) = client_that_was_sent(vec![late_answer, nameless, last]);
        assert!(matches!(
            client.received_notification(),
            Err(ClientError::Protocol(_))
        ));
        assert!(matches!(
            client.received_notification(),
            Ok(Some(Notification::Other { method, .. })) if method == "noa.last"
        ));
        assert!(matches!(client.received_notification(), Ok(None)));
    }

    #[test]
    fn only_a_result_or_an_error_under_a_number_is_an_answer() {
        let error = serde_json::json!({ "code": -32021, "message": "", "data": { "revision": 8 } });
        for answer in [
            serde_json::json!({ "jsonrpc": "2.0", "id": 1, "result": {} }),
            serde_json::json!({ "jsonrpc": "2.0", "id": 1, "error": error }),
        ] {
            assert!(is_answer(answer.clone()), "{answer}");
        }
        for other in [
            serde_json::json!({ "jsonrpc": "2.0", "id": 1 }),
            serde_json::json!({ "jsonrpc": "2.0", "id": 1, "error": null }),
            serde_json::json!({ "jsonrpc": "2.0", "id": 1, "error": "no" }),
            serde_json::json!({ "jsonrpc": "2.0", "id": "1", "result": {} }),
            serde_json::json!({ "jsonrpc": "2.0", "id": 1, "method": "noa.layout", "result": {} }),
        ] {
            assert!(!is_answer(other.clone()), "{other}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn notifications_that_arrived_together_are_received_without_a_wait_between_them() {
        let notifications = ["noa.first", "noa.second"]
            .map(|method| serde_json::json!({ "jsonrpc": "2.0", "method": method }));
        let (mut client, server) = client_that_was_sent(notifications.into());
        let mut received = || {
            client
                .received_notification()
                .unwrap()
                .map(|notification| match notification {
                    Notification::Other { method, .. } => method,
                    other => panic!("{other:?}"),
                })
        };
        assert_eq!(received().as_deref(), Some("noa.first"));
        assert_eq!(received().as_deref(), Some("noa.second"));
        assert_eq!(received(), None);
        drop(server);
        assert!(client.received_notification().is_err());
    }

    #[test]
    fn dns_resolution_is_bounded_by_the_connect_deadline() {
        let started = Instant::now();
        let deadline = started + Duration::from_millis(25);
        let result = run_with_deadline(deadline, "DNS resolution", || {
            thread::sleep(Duration::from_millis(500));
            Ok(Vec::<SocketAddr>::new())
        });

        assert!(
            matches!(result, Err(ClientError::Transport(message)) if message.contains("DNS resolution deadline"))
        );
        assert!(
            started.elapsed() < Duration::from_millis(250),
            "DNS must not outlive the caller's connect deadline"
        );
    }

    // agent-orchestration D20: the board gets the client's PATH and locale,
    // which a Noa started from the Dock lacks, unless the request set them;
    // the rest of the request and of the environment is left alone.
    #[test]
    fn a_board_tab_takes_the_clients_path_and_locale() {
        let given = SpawnParams {
            config: Some(SpawnConfig {
                cwd: Some("/repo".to_string()),
                env: [("LANG".to_string(), "C".to_string())].into(),
                ..SpawnConfig::default()
            }),
            focus: Some(false),
            auto_approve: Some(true),
            ..SpawnParams::default()
        };
        let vars = [
            ("PATH", "/opt/bin:/usr/bin"),
            ("LANG", "ja_JP.UTF-8"),
            ("LC_CTYPE", "UTF-8"),
            ("HOME", "/Users/x"),
            ("NOA_TOKEN", "secret"),
        ]
        .into_iter()
        .map(|(key, value)| (key.to_string(), value.to_string()));

        let params = board_tab_params(&given, vars);

        let config = params.config.as_ref().unwrap();
        assert_eq!(config.env["PATH"], "/opt/bin:/usr/bin");
        assert_eq!(config.env["LANG"], "C");
        assert_eq!(config.env["LC_CTYPE"], "UTF-8");
        assert_eq!(config.env.len(), 3);
        assert_eq!(config.cwd.as_deref(), Some("/repo"));
        assert_eq!(config.command, None);
        assert_eq!(params.focus, Some(false));
        assert_eq!(params.auto_approve, Some(true));
        assert_eq!(params.label, None);
        // Without a config of its own, one is made for the env.
        let bare = board_tab_params(
            &SpawnParams::default(),
            std::iter::once(("PATH".to_string(), "/usr/bin".to_string())),
        );
        assert_eq!(bare.config.unwrap().env["PATH"], "/usr/bin");
    }
}
