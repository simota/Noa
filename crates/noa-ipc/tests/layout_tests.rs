//! The window layout over a real socket (`docs/specs/remote-control.md` §5.1).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use noa_ipc::layout::{
    ClosingPane, ClosingPaneKind, FloatAction, FloatLayout, FloatState, MAX_SPLIT_PATH_LEN,
    MAX_TAB_TITLE_BYTES, PaneSide, SplitChild, SplitOrientation,
};
use noa_ipc::protocol::UpdateSubscriptionParams;
use noa_ipc::{
    ApplyLayoutParams, Broadcaster, CAPABILITY_REMOTE_WINDOWS_V1, Client, ClientError, EventKind,
    GridResult, IpcBackend, IpcError, LayoutApplied, LayoutChange, LayoutNode, Notification,
    PROTOCOL_VERSION, Panel, Row, ScopeSet, Server, ServerConfig, ServerHandle, SplitDirection,
    TabLayout, TextResult, TextSource, WindowLayout, WireId,
};
use serde_json::{Value, json};
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

const DEADLINE: Duration = Duration::from_secs(60);
const TOKEN: &str = "layout-test-token";
const REVISION: u64 = 7;
const NEW_PANE: u64 = 90;
const QUEUE_CAP: usize = 256;
const UNSUPPORTED: i64 = -32018;
const STALE_REVISION: i64 = -32021;
const HOST_BUSY: i64 = -32022;
const BUSY_WINDOW: u64 = 8;
const LAST_PANE: i64 = -32023;
const LAST_WINDOW: u64 = 9;
const PROGRAMS_RUNNING: i64 = -32024;
const RUNNING_WINDOW: u64 = 10;
const SCOPE_DENIED: i64 = -32003;
const INVALID_PARAMS: i64 = -32602;

type Applied = (u64, Option<u64>, LayoutChange);

struct Gate {
    entered: mpsc::Sender<()>,
    release: mpsc::Receiver<()>,
}

struct Backend {
    capable: bool,
    windows: Vec<WindowLayout>,
    applied: Mutex<Vec<Applied>>,
    gate: Mutex<Option<Gate>>,
    sessions: Arc<AtomicUsize>,
}

struct OpenSession(Arc<AtomicUsize>);

impl Drop for OpenSession {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Backend {
    fn pass_gate(&self) {
        if let Some(gate) = self.gate.lock().unwrap().take() {
            gate.entered.send(()).unwrap();
            gate.release.recv_timeout(DEADLINE).unwrap();
        }
    }
}

impl IpcBackend for Backend {
    fn list_panels(&self) -> Arc<Vec<Panel>> {
        self.pass_gate();
        Arc::new(Vec::new())
    }
    fn get_text(&self, _: u64, _: TextSource, _: usize) -> Result<TextResult, IpcError> {
        Err(IpcError::UnknownPane)
    }
    fn get_grid(&self, _: u64, _: u64, _: u64) -> Result<GridResult, IpcError> {
        Err(IpcError::UnknownPane)
    }
    fn send_text(&self, _: u64, _: &str, _: bool, _: bool, _: bool) -> Result<(), IpcError> {
        Err(IpcError::UnknownPane)
    }
    fn focus_pane(&self, _: u64) -> Result<(), IpcError> {
        Err(IpcError::UnknownPane)
    }
    fn new_tab(&self, _: Option<u64>) -> Result<u64, IpcError> {
        Err(IpcError::UnknownPane)
    }
    fn split(&self, _: u64, _: SplitDirection) -> Result<u64, IpcError> {
        Err(IpcError::UnknownPane)
    }
    fn close_pane(&self, _: u64) -> Result<(), IpcError> {
        Err(IpcError::UnknownPane)
    }
    fn open_session(&self) -> Box<dyn Send> {
        self.sessions.fetch_add(1, Ordering::SeqCst);
        Box::new(OpenSession(Arc::clone(&self.sessions)))
    }
    fn list_windows(&self) -> Result<Vec<WindowLayout>, IpcError> {
        self.pass_gate();
        Ok(self.windows.clone())
    }
    fn apply_layout(
        &self,
        window_group: u64,
        expected_revision: Option<u64>,
        change: LayoutChange,
    ) -> Result<LayoutApplied, IpcError> {
        if expected_revision.is_some_and(|expected| expected != REVISION) {
            return Err(IpcError::StaleRevision { current: REVISION });
        }
        if window_group == BUSY_WINDOW {
            return Err(IpcError::HostBusy);
        }
        if window_group == LAST_WINDOW {
            return Err(IpcError::LastPane);
        }
        if window_group == RUNNING_WINDOW {
            let panes = ending_panes();
            return Err(IpcError::ProgramsRunning { panes });
        }
        let creates_pane = matches!(
            change,
            LayoutChange::NewTab { .. }
                | LayoutChange::NewWindow { .. }
                | LayoutChange::Split { .. }
        );
        self.applied
            .lock()
            .unwrap()
            .push((window_group, expected_revision, change));
        Ok(LayoutApplied {
            pane_id: creates_pane.then_some(WireId(NEW_PANE)),
            revision: REVISION + 1,
        })
    }
    fn capabilities(&self) -> Vec<&'static str> {
        if self.capable {
            vec![CAPABILITY_REMOTE_WINDOWS_V1]
        } else {
            Vec::new()
        }
    }
}

struct Host {
    backend: Arc<Backend>,
    broadcaster: Broadcaster,
    server: ServerHandle,
}

impl Host {
    fn start(capable: bool) -> Self {
        let backend = Arc::new(Backend {
            capable,
            windows: vec![split_window()],
            applied: Mutex::default(),
            gate: Mutex::default(),
            sessions: Arc::default(),
        });
        let broadcaster = Broadcaster::new();
        let server = Server::start(
            ServerConfig {
                port: 0,
                bind_addr: ServerConfig::DEFAULT_BIND_ADDR,
                token: TOKEN.into(),
                allowed_scopes: ScopeSet::from_strings(["read", "control", "input"]),
                hello_deadline: DEADLINE,
                handshake_timeout: DEADLINE,
                max_connections: ServerConfig::DEFAULT_MAX_CONNECTIONS,
            },
            backend.clone(),
            broadcaster.clone(),
        )
        .unwrap();
        Self {
            backend,
            broadcaster,
            server,
        }
    }

    fn client(&self, scopes: &[&str]) -> Client {
        Client::connect(
            &self.url(),
            TOKEN,
            ScopeSet::from_strings(scopes.iter().copied()),
        )
        .unwrap()
    }

    fn raw(&self, scopes: &[&str]) -> RawClient {
        let (socket, _) = tungstenite::connect(self.url()).unwrap();
        let MaybeTlsStream::Plain(stream) = socket.get_ref() else {
            panic!("plain TCP expected");
        };
        stream.set_read_timeout(Some(DEADLINE)).unwrap();
        let mut raw = RawClient { socket };
        let hello = raw.call(
            "noa.hello",
            json!({ "protocolVersion": PROTOCOL_VERSION, "token": TOKEN, "scopes": scopes }),
        );
        assert!(hello["error"].is_null(), "{hello}");
        raw
    }

    fn url(&self) -> String {
        format!("ws://127.0.0.1:{}/", self.server.port())
    }

    fn while_connection_is_busy(&self, raw: &mut RawClient, broadcast: impl FnOnce()) {
        let reply = self.while_call_is_pending(raw, "noa.listPanels", broadcast);
        assert!(reply["result"]["panels"].is_array());
    }

    fn while_call_is_pending(
        &self,
        raw: &mut RawClient,
        method: &str,
        broadcast: impl FnOnce(),
    ) -> Value {
        let (entered_tx, entered) = mpsc::channel();
        let (release, release_rx) = mpsc::channel();
        *self.backend.gate.lock().unwrap() = Some(Gate {
            entered: entered_tx,
            release: release_rx,
        });
        raw.send(method, json!({}));
        entered.recv_timeout(DEADLINE).unwrap();
        broadcast();
        release.send(()).unwrap();
        raw.read()
    }
}

struct RawClient {
    socket: WebSocket<MaybeTlsStream<std::net::TcpStream>>,
}

impl RawClient {
    fn send(&mut self, method: &str, params: Value) {
        let request = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
        self.send_text(request.to_string());
    }

    fn send_text(&mut self, text: String) {
        self.socket.send(Message::Text(text)).unwrap();
    }

    fn read(&mut self) -> Value {
        match self.socket.read().unwrap() {
            Message::Text(text) => serde_json::from_str(&text).unwrap(),
            other => panic!("unexpected {other:?}"),
        }
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        self.send(method, params);
        self.read()
    }

    fn apply(&mut self, change: Value) -> Value {
        self.call(
            "noa.layout.apply",
            json!({ "windowGroupId": "1", "expectedRevision": REVISION, "change": change }),
        )
    }

    fn subscribe(&mut self, params: Value) {
        let reply = self.call("noa.subscribe", params);
        assert!(reply["result"]["subscriptionId"].is_string(), "{reply}");
    }
}

fn pane(id: u64) -> LayoutNode {
    LayoutNode::Pane {
        cols: 80,
        pane_id: WireId(id),
        rows: 24,
    }
}

fn split(first: LayoutNode, second: LayoutNode) -> LayoutNode {
    LayoutNode::Split {
        first: Box::new(first),
        orientation: SplitOrientation::Horizontal,
        ratio: 0.5,
        second: Box::new(second),
    }
}

fn float(id: u64) -> FloatLayout {
    FloatLayout {
        cols: 40,
        h: 0.5,
        pane_id: WireId(id),
        rows: 10,
        state: FloatState::Collapsed,
        w: 0.25,
        x: 0.125,
        y: 0.75,
    }
}

fn tab(id: u64, root: impl Into<Option<LayoutNode>>, floats: Vec<FloatLayout>) -> TabLayout {
    TabLayout {
        auto_approve: false,
        floats,
        operated_by: None,
        root: root.into(),
        title: format!("tab {id}"),
        unlisted_splits: false,
        window_id: WireId(id),
    }
}

fn window(id: u64, revision: u64, tabs: Vec<TabLayout>) -> WindowLayout {
    WindowLayout {
        revision,
        tabs,
        window_group_id: WireId(id),
    }
}

fn one_pane_window(id: u64, revision: u64) -> WindowLayout {
    window(id, revision, vec![tab(id, pane(id), Vec::new())])
}

fn split_window() -> WindowLayout {
    let mut operated = tab(
        10,
        split(pane(11), split(pane(12), pane(13))),
        vec![float(14)],
    );
    operated.operated_by = Some("office-mbp".to_string());
    operated.auto_approve = true;
    window(1, REVISION, vec![operated, tab(20, pane(21), Vec::new())])
}

fn window_ids(params: &Value) -> Vec<&str> {
    params["windows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|window| window["windowGroupId"].as_str().unwrap())
        .collect()
}

fn next_layout(client: &mut Client) -> (Vec<WindowLayout>, Vec<u64>, bool) {
    let deadline = Instant::now() + DEADLINE;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "no layout arrived");
        if let Some(Notification::Layout {
            windows,
            removed_window_group_ids,
            dropped,
        }) = client.next_notification(left).unwrap()
        {
            return (windows, removed_window_group_ids, dropped);
        }
    }
}

fn assert_code(reply: &Value, code: i64) {
    assert_eq!(reply["error"]["code"], code, "{reply}");
}

#[test]
fn the_listing_has_the_agreed_json_shape_and_the_client_reads_it_back() {
    let host = Host::start(true);
    let reply = host.raw(&["read"]).call("noa.windows.list", json!({}));
    assert_eq!(
        reply["result"],
        json!({
            "windows": [{
                "windowGroupId": "1",
                "revision": 7,
                "tabs": [
                    {
                        "windowId": "10",
                        "title": "tab 10",
                        "operatedBy": "office-mbp",
                        "autoApprove": true,
                        "root": {
                            "orientation": "horizontal",
                            "ratio": 0.5,
                            "first": { "paneId": "11", "cols": 80, "rows": 24 },
                            "second": {
                                "orientation": "horizontal",
                                "ratio": 0.5,
                                "first": { "paneId": "12", "cols": 80, "rows": 24 },
                                "second": { "paneId": "13", "cols": 80, "rows": 24 }
                            }
                        },
                        "floats": [{
                            "paneId": "14", "cols": 40, "rows": 10,
                            "x": 0.125, "y": 0.75, "w": 0.25, "h": 0.5,
                            "state": "collapsed"
                        }]
                    },
                    {
                        "windowId": "20",
                        "title": "tab 20",
                        "autoApprove": false,
                        "root": { "paneId": "21", "cols": 80, "rows": 24 },
                        "floats": []
                    }
                ]
            }]
        })
    );
    let mut client = host.client(&["read"]);
    assert!(client.has_capability(CAPABILITY_REMOTE_WINDOWS_V1));
    assert_eq!(client.list_windows().unwrap(), [split_window()]);
}

#[test]
fn a_client_receives_changed_and_removed_windows() {
    let host = Host::start(true);
    let mut client = host.client(&["read"]);
    assert!(!host.broadcaster.has_layout_subscribers());
    client.subscribe(&[EventKind::StateChanged], None).unwrap();
    assert!(!host.broadcaster.has_layout_subscribers());
    client.subscribe(&[EventKind::Layout], None).unwrap();
    assert!(host.broadcaster.has_layout_subscribers());
    host.broadcaster
        .broadcast_layout(vec![split_window()], vec![3]);
    assert_eq!(
        next_layout(&mut client),
        (vec![split_window()], vec![3], false)
    );
}

#[test]
fn a_newer_layout_replaces_the_queued_one_of_the_same_window() {
    let host = Host::start(true);
    let mut raw = host.raw(&["read"]);
    raw.subscribe(json!({ "events": ["layout"] }));
    host.while_connection_is_busy(&mut raw, || {
        let broadcaster = &host.broadcaster;
        broadcaster.broadcast_layout(vec![one_pane_window(1, 1), one_pane_window(2, 1)], vec![]);
        broadcaster.broadcast_layout(vec![one_pane_window(1, 2)], vec![]);
        broadcaster.broadcast_layout(vec![one_pane_window(3, 1)], vec![]);
        broadcaster.broadcast_layout(vec![one_pane_window(1, 3)], vec![]);
        broadcaster.broadcast_layout(vec![], vec![3]);
    });
    let first = raw.read();
    assert_eq!(first["method"], "noa.layout");
    assert_eq!(window_ids(&first["params"]), ["2"]);
    let second = raw.read();
    assert_eq!(window_ids(&second["params"]), ["1"]);
    assert_eq!(second["params"]["windows"][0]["revision"], 3);
    assert_eq!(
        raw.read()["params"],
        json!({ "windows": [], "removedWindowGroupIds": ["3"], "dropped": false })
    );
}

#[test]
fn the_other_window_of_a_queued_move_comes_with_the_newer_layout() {
    let host = Host::start(true);
    let mut raw = host.raw(&["read"]);
    raw.subscribe(json!({ "events": ["layout"] }));
    let source = window(1, 8, vec![tab(10, pane(11), Vec::new())]);
    let target = |revision| window(2, revision, vec![tab(20, pane(21), Vec::new())]);
    for while_pending in ["noa.windows.list", "noa.listPanels"] {
        raw.call("noa.windows.list", json!({}));
        host.while_call_is_pending(&mut raw, while_pending, || {
            let broadcaster = &host.broadcaster;
            broadcaster.broadcast_layout(vec![source.clone(), target(1)], vec![]);
            broadcaster.broadcast_layout(vec![target(2)], vec![]);
            broadcaster.broadcast_layout(vec![target(3)], vec![]);
        });
        let moved = raw.read();
        assert_eq!(window_ids(&moved["params"]), ["2", "1"], "{while_pending}");
        assert_eq!(moved["params"]["windows"][0]["revision"], 3);

        raw.call("noa.windows.list", json!({}));
        host.while_call_is_pending(&mut raw, while_pending, || {
            let broadcaster = &host.broadcaster;
            broadcaster.broadcast_layout(vec![target(4)], vec![1]);
            broadcaster.broadcast_layout(vec![target(5)], vec![]);
        });
        let closed = raw.read();
        assert_eq!(window_ids(&closed["params"]), ["2"], "{while_pending}");
        assert_eq!(closed["params"]["removedWindowGroupIds"], json!(["1"]));
    }
}

#[test]
fn an_overflowing_queue_marks_the_last_layout_dropped() {
    let host = Host::start(true);
    let mut raw = host.raw(&["read"]);
    raw.subscribe(json!({ "events": ["layout"] }));
    let last = QUEUE_CAP as u64 + 1;
    host.while_connection_is_busy(&mut raw, || {
        for id in 1..=last {
            host.broadcaster
                .broadcast_layout(vec![one_pane_window(id, 1)], vec![]);
        }
    });
    for id in 2..=last {
        let params = raw.read()["params"].take();
        assert_eq!(window_ids(&params), [id.to_string()]);
        assert_eq!(params["dropped"], id == last);
    }
}

#[test]
fn a_layout_evicted_by_output_is_still_reported_as_a_dropped_layout() {
    let host = Host::start(true);
    let mut raw = host.raw(&["read"]);
    raw.subscribe(json!({ "events": ["layout", "output"] }));
    host.while_connection_is_busy(&mut raw, || {
        host.broadcaster
            .broadcast_layout(vec![one_pane_window(1, 1)], vec![]);
        for row in 0..QUEUE_CAP as u64 {
            let line = Row { row, spans: vec![] };
            host.broadcaster.broadcast_output(1, 0, vec![line]);
        }
    });
    for _ in 0..QUEUE_CAP {
        let output = raw.read();
        assert_eq!(output["method"], "noa.output");
        assert!(output["params"]["dropped"].is_null());
    }
    let lost = raw.read();
    assert_eq!(lost["method"], "noa.layout");
    assert_eq!(
        lost["params"],
        json!({ "windows": [], "removedWindowGroupIds": [], "dropped": true })
    );
}

#[test]
fn a_pane_filter_hides_every_other_pane_of_a_layout() {
    let host = Host::start(true);
    let mut client = host.client(&["read"]);
    let subscription = client
        .subscribe(&[EventKind::Layout], Some(&[11, 13]))
        .unwrap();
    host.broadcaster
        .broadcast_layout(vec![one_pane_window(2, 1), split_window()], vec![]);
    let (windows, removed, _) = next_layout(&mut client);
    let mut visible = tab(10, split(pane(11), pane(13)), Vec::new());
    visible.operated_by = Some("office-mbp".to_string());
    visible.auto_approve = true;
    assert_eq!(windows, [window(1, REVISION, vec![visible])]);
    assert!(removed.is_empty());

    host.broadcaster.broadcast_layout(
        vec![window(1, 8, vec![tab(20, pane(21), Vec::new())])],
        vec![],
    );
    assert_eq!(next_layout(&mut client), (vec![], vec![1], false));

    client
        .update_subscription(&UpdateSubscriptionParams {
            subscription_id: WireId(subscription),
            pane_ids: Some(None),
            ..Default::default()
        })
        .unwrap();
    host.broadcaster
        .broadcast_layout(vec![split_window()], vec![]);
    assert_eq!(next_layout(&mut client).0, [split_window()]);
}

#[test]
fn a_listed_window_that_loses_its_last_subscribed_pane_is_reported_removed() {
    let host = Host::start(true);
    let mut client = host.client(&["read"]);
    client.subscribe(&[EventKind::Layout], Some(&[11])).unwrap();
    client.list_windows().unwrap();
    let without_11 = window(1, 8, vec![tab(10, pane(12), Vec::new())]);
    host.broadcaster
        .broadcast_layout(vec![without_11.clone()], vec![]);
    assert_eq!(next_layout(&mut client), (vec![], vec![1], false));

    host.broadcaster.broadcast_layout(vec![without_11], vec![]);
    host.broadcaster.broadcast_layout(vec![], vec![1]);
    host.broadcaster
        .broadcast_layout(vec![one_pane_window(11, 1)], vec![]);
    assert_eq!(
        next_layout(&mut client),
        (vec![one_pane_window(11, 1)], vec![], false)
    );
}

#[test]
fn a_listed_window_is_reported_removed_once_when_its_last_subscribed_float_closes() {
    let host = Host::start(true);
    let mut client = host.client(&["read"]);
    client
        .subscribe(&[EventKind::Layout], Some(&[14, 40]))
        .unwrap();
    client.list_windows().unwrap();
    let marker = |revision| one_pane_window(40, revision);
    let with_floats = |revision, floats| window(1, revision, vec![tab(10, pane(12), floats)]);
    let send = |window| host.broadcaster.broadcast_layout(vec![window], vec![]);

    send(with_floats(8, vec![float(14), float(15)]));
    send(marker(1));
    assert_eq!(next_layout(&mut client), (vec![marker(1)], vec![], false));

    send(with_floats(9, vec![float(15)]));
    send(marker(2));
    assert_eq!(next_layout(&mut client), (vec![], vec![1], false));
    assert_eq!(next_layout(&mut client), (vec![marker(2)], vec![], false));

    send(with_floats(10, vec![]));
    host.broadcaster.broadcast_layout(vec![], vec![1]);
    send(marker(3));
    assert_eq!(next_layout(&mut client), (vec![marker(3)], vec![], false));
}

#[test]
fn a_subscribed_float_opened_after_the_listing_counts_when_it_closes() {
    let host = Host::start(true);
    let mut client = host.client(&["read"]);
    client
        .subscribe(&[EventKind::Layout], Some(&[30, 40]))
        .unwrap();
    client.list_windows().unwrap();
    let with_floats = |revision, floats| window(1, revision, vec![tab(10, pane(12), floats)]);
    for changed in [
        with_floats(8, vec![float(30)]),
        with_floats(9, vec![]),
        one_pane_window(40, 1),
    ] {
        host.broadcaster.broadcast_layout(vec![changed], vec![]);
    }
    assert_eq!(next_layout(&mut client), (vec![], vec![1], false));
    assert_eq!(
        next_layout(&mut client),
        (vec![one_pane_window(40, 1)], vec![], false)
    );
}

#[test]
fn a_window_left_with_only_a_subscribed_float_is_reported_removed_once() {
    let host = Host::start(true);
    let mut client = host.client(&["read"]);
    client
        .subscribe(&[EventKind::Layout], Some(&[11, 14, 40]))
        .unwrap();
    client.list_windows().unwrap();
    let with_floats = |revision, floats| window(1, revision, vec![tab(10, pane(12), floats)]);
    for changed in [
        with_floats(8, vec![float(14)]),
        with_floats(9, vec![]),
        one_pane_window(40, 1),
    ] {
        host.broadcaster.broadcast_layout(vec![changed], vec![]);
    }
    assert_eq!(next_layout(&mut client), (vec![], vec![1], false));
    assert_eq!(
        next_layout(&mut client),
        (vec![one_pane_window(40, 1)], vec![], false)
    );
}

#[test]
fn a_layout_broadcast_during_a_listing_is_compared_with_that_listing() {
    let host = Host::start(true);
    let with = |id| window(1, 8, vec![tab(10, pane(id), Vec::new())]);
    let removed = json!({ "windows": [], "removedWindowGroupIds": ["1"], "dropped": false });

    let mut raw = host.raw(&["read"]);
    raw.subscribe(json!({ "events": ["layout"], "paneIds": ["11"] }));
    let listing = host.while_call_is_pending(&mut raw, "noa.windows.list", || {
        host.broadcaster.broadcast_layout(vec![with(12)], vec![]);
    });
    assert_eq!(window_ids(&listing["result"]), ["1"]);
    assert_eq!(raw.read()["params"], removed);

    let mut raw = host.raw(&["read"]);
    raw.subscribe(json!({ "events": ["layout"], "paneIds": ["30"] }));
    host.while_call_is_pending(&mut raw, "noa.windows.list", || {
        host.broadcaster.broadcast_layout(vec![with(30)], vec![]);
    });
    assert_eq!(window_ids(&raw.read()["params"]), ["1"]);
    host.broadcaster.broadcast_layout(vec![with(12)], vec![]);
    assert_eq!(raw.read()["params"], removed);
}

#[test]
fn a_closed_window_is_reported_only_to_a_subscription_that_covers_one_of_its_panes() {
    let host = Host::start(true);
    let mut on_split = host.client(&["read"]);
    let mut on_float = host.client(&["read"]);
    let mut on_nothing = host.client(&["read"]);
    let mut on_all = host.client(&["read"]);
    for (client, panes) in [
        (&mut on_split, Some(&[11, 40][..])),
        (&mut on_float, Some(&[14, 40][..])),
        (&mut on_nothing, Some(&[][..])),
        (&mut on_all, None),
    ] {
        client.subscribe(&[EventKind::Layout], panes).unwrap();
        client.list_windows().unwrap();
    }
    let broadcaster = &host.broadcaster;
    let other = one_pane_window(2, 1);
    let last = one_pane_window(40, 1);
    broadcaster.broadcast_layout(vec![other.clone()], vec![]);
    broadcaster.broadcast_layout(vec![], vec![2]);
    broadcaster.broadcast_layout(vec![], vec![1]);
    broadcaster.broadcast_layout(vec![last.clone()], vec![]);

    for client in [&mut on_split, &mut on_float] {
        assert_eq!(next_layout(client), (vec![], vec![1], false));
        assert_eq!(next_layout(client), (vec![last.clone()], vec![], false));
    }
    let mut seen = next_layout(&mut on_all);
    if seen.0 == [other] {
        seen = next_layout(&mut on_all);
    }
    assert_eq!(seen, (vec![], vec![2], false));
    assert_eq!(next_layout(&mut on_all), (vec![], vec![1], false));

    on_nothing.subscribe(&[EventKind::Layout], None).unwrap();
    broadcaster.broadcast_layout(vec![last.clone()], vec![]);
    assert_eq!(next_layout(&mut on_nothing), (vec![last], vec![], false));
}

#[test]
fn every_change_reaches_the_backend_decoded() {
    let id = WireId;
    let new_pane = Some(NEW_PANE.to_string());
    let float = |name, action| {
        let wire = json!({ "type": "float", "paneId": "14", "action": name });
        let pane_id = id(14);
        (wire, LayoutChange::Float { pane_id, action }, None)
    };
    let split = |name, side| {
        let wire = json!({ "type": "split", "fromPaneId": "11", "side": name });
        let from_pane_id = id(11);
        (
            wire,
            LayoutChange::Split { from_pane_id, side },
            new_pane.clone(),
        )
    };
    let title = |title: Option<&str>| {
        (
            json!({ "type": "setTitle", "windowId": "10", "title": title }),
            LayoutChange::SetTitle {
                window_id: id(10),
                title: title.map(str::to_string),
            },
            None,
        )
    };
    let longest_title = "t".repeat(MAX_TAB_TITLE_BYTES);
    let cases = [
        (
            json!({ "type": "setRatio", "windowId": "10", "path": ["second", "first"],
                "ratio": 0.25, "later": { "unknown": true } }),
            LayoutChange::SetRatio {
                window_id: id(10),
                path: vec![SplitChild::Second, SplitChild::First],
                ratio: 0.25,
            },
            None,
        ),
        (
            json!({ "type": "setRatio", "windowId": "10",
                "path": vec!["first"; MAX_SPLIT_PATH_LEN], "ratio": 1 }),
            LayoutChange::SetRatio {
                window_id: id(10),
                path: vec![SplitChild::First; MAX_SPLIT_PATH_LEN],
                ratio: 1.0,
            },
            None,
        ),
        (
            json!({ "type": "equalize", "windowId": "10" }),
            LayoutChange::Equalize { window_id: id(10) },
            None,
        ),
        (
            json!({ "type": "moveTab", "windowId": "10", "by": -1 }),
            LayoutChange::MoveTab {
                window_id: id(10),
                by: -1,
            },
            None,
        ),
        (
            json!({ "type": "moveTabToNewWindow", "windowId": "10" }),
            LayoutChange::MoveTabToNewWindow { window_id: id(10) },
            None,
        ),
        (
            json!({ "type": "movePane", "paneId": "11", "targetPaneId": "13", "edge": "up" }),
            LayoutChange::MovePane {
                pane_id: id(11),
                target_pane_id: id(13),
                edge: PaneSide::Up,
            },
            None,
        ),
        (
            json!({ "type": "swapPanes", "paneId": "11", "targetPaneId": "13" }),
            LayoutChange::SwapPanes {
                pane_id: id(11),
                target_pane_id: id(13),
            },
            None,
        ),
        title(Some("build")),
        title(Some(&longest_title)),
        title(None),
        (
            json!({ "type": "setAutoApprove", "windowId": "10", "on": true }),
            LayoutChange::SetAutoApprove {
                window_id: id(10),
                on: true,
            },
            None,
        ),
        float("float.new", FloatAction::New),
        float("float.toggle-focus", FloatAction::ToggleFocus),
        float("float.focus-next", FloatAction::FocusNext),
        float("float.focus-previous", FloatAction::FocusPrevious),
        float("float.toggle-collapse", FloatAction::ToggleCollapse),
        float("float.toggle-maximize", FloatAction::ToggleMaximize),
        float("float.cycle-anchor", FloatAction::CycleAnchor),
        (
            json!({ "type": "newTab", "fromPaneId": "11" }),
            LayoutChange::NewTab {
                from_pane_id: id(11),
            },
            new_pane.clone(),
        ),
        (
            json!({ "type": "newWindow", "fromPaneId": "11" }),
            LayoutChange::NewWindow {
                from_pane_id: id(11),
            },
            new_pane.clone(),
        ),
        split("left", PaneSide::Left),
        split("right", PaneSide::Right),
        split("up", PaneSide::Up),
        split("down", PaneSide::Down),
        (
            json!({ "type": "closePane", "paneId": "11", "confirmed": false }),
            LayoutChange::ClosePane {
                pane_id: id(11),
                confirmed: false,
                named: vec![],
            },
            None,
        ),
        (
            json!({ "type": "closeTab", "windowId": "10", "confirmed": true,
                "named": ending_panes_on_the_wire() }),
            LayoutChange::CloseTab {
                window_id: id(10),
                confirmed: true,
                named: ending_panes(),
            },
            None,
        ),
    ];
    let host = Host::start(true);
    let mut raw = host.raw(&["control", "input"]);
    let mut client = host.client(&["control", "input"]);
    for (wire, change, pane_id) in cases {
        let mut result = json!({ "revision": REVISION + 1 });
        if let Some(pane_id) = &pane_id {
            result["paneId"] = json!(pane_id);
        }
        assert_eq!(raw.apply(wire.clone())["result"], result, "{wire}");
        let params = ApplyLayoutParams {
            window_group_id: id(1),
            expected_revision: Some(REVISION),
            change: change.clone(),
        };
        let applied = client.apply_layout(&params).unwrap();
        assert_eq!(serde_json::to_value(applied).unwrap(), result);
        let expected = (1, Some(REVISION), change);
        assert_eq!(
            std::mem::take(&mut *host.backend.applied.lock().unwrap()),
            [expected.clone(), expected]
        );
    }
}

#[test]
fn a_stale_revision_is_refused_with_the_current_one() {
    let host = Host::start(true);
    let change = json!({ "type": "equalize", "windowId": "10" });
    let reply = host.raw(&["control"]).call(
        "noa.layout.apply",
        json!({ "windowGroupId": "1", "expectedRevision": 6, "change": change }),
    );
    assert_code(&reply, STALE_REVISION);
    assert_eq!(reply["error"]["data"], json!({ "revision": REVISION }));

    let mut client = host.client(&["control"]);
    let mut params = ApplyLayoutParams {
        window_group_id: WireId(1),
        expected_revision: Some(6),
        change: LayoutChange::Equalize {
            window_id: WireId(10),
        },
    };
    assert!(matches!(
        client.apply_layout(&params),
        Err(ClientError::StaleRevision { current: REVISION })
    ));
    params.expected_revision = None;
    assert_eq!(client.apply_layout(&params).unwrap().revision, REVISION + 1);
}

#[test]
fn a_move_refused_for_something_open_at_the_host_has_its_own_error() {
    let host = Host::start(true);
    let change = json!({ "type": "moveTabToNewWindow", "windowId": "10" });
    let reply = host.raw(&["control", "input"]).call(
        "noa.layout.apply",
        json!({ "windowGroupId": BUSY_WINDOW.to_string(), "change": change }),
    );
    assert_code(&reply, HOST_BUSY);

    let refused = host
        .client(&["control", "input"])
        .apply_layout(&ApplyLayoutParams {
            window_group_id: WireId(BUSY_WINDOW),
            expected_revision: None,
            change: LayoutChange::MoveTabToNewWindow {
                window_id: WireId(10),
            },
        });
    let Err(ClientError::Rpc { code, message }) = refused else {
        panic!("the move was {refused:?}");
    };
    assert_eq!(code, HOST_BUSY);
    assert_eq!(message, "busy: something is open at the host");
    assert!(host.backend.applied.lock().unwrap().is_empty());
}

fn ending_panes() -> Vec<ClosingPane> {
    let pane = |kind, id, program: Option<&str>, running| ClosingPane {
        kind,
        pane_id: WireId(id),
        program: program.map(str::to_string),
        running,
    };
    vec![
        pane(ClosingPaneKind::Split, 11, Some("cargo"), true),
        pane(ClosingPaneKind::Float, 14, None, true),
        pane(ClosingPaneKind::Worker, 15, None, false),
    ]
}

fn ending_panes_on_the_wire() -> Value {
    json!([
        { "kind": "split", "paneId": "11", "program": "cargo", "running": true },
        { "kind": "float", "paneId": "14", "running": true },
        { "kind": "worker", "paneId": "15", "running": false },
    ])
}

#[test]
fn a_refused_close_says_why_in_a_type_of_its_own() {
    let host = Host::start(true);
    let mut raw = host.raw(&["control", "input"]);
    let change = json!({ "type": "closePane", "paneId": "11", "confirmed": false });
    let mut close_in = |window: u64| {
        let window = window.to_string();
        raw.call(
            "noa.layout.apply",
            json!({ "windowGroupId": window, "change": change }),
        )
    };
    assert_code(&close_in(LAST_WINDOW), LAST_PANE);
    let running = close_in(RUNNING_WINDOW);
    assert_code(&running, PROGRAMS_RUNNING);
    assert_eq!(
        running["error"]["data"],
        json!({ "panes": ending_panes_on_the_wire() })
    );

    let mut client = host.client(&["control", "input"]);
    let mut close_in = |window| {
        client.apply_layout(&ApplyLayoutParams {
            window_group_id: WireId(window),
            expected_revision: None,
            change: LayoutChange::ClosePane {
                pane_id: WireId(11),
                confirmed: false,
                named: vec![],
            },
        })
    };
    assert!(matches!(close_in(LAST_WINDOW), Err(ClientError::LastPane)));
    let Err(ClientError::ProgramsRunning { panes }) = close_in(RUNNING_WINDOW) else {
        panic!("the running programs are named");
    };
    assert_eq!(panes, ending_panes());
    assert!(host.backend.applied.lock().unwrap().is_empty());
}

#[test]
fn both_methods_are_unsupported_without_the_capability() {
    let host = Host::start(false);
    let mut raw = host.raw(&["read", "control"]);
    assert_code(&raw.call("noa.windows.list", json!({})), UNSUPPORTED);
    assert_code(
        &raw.apply(json!({ "type": "equalize", "windowId": "10" })),
        UNSUPPORTED,
    );
    let client = host.client(&["read"]);
    assert!(!client.has_capability(CAPABILITY_REMOTE_WINDOWS_V1));
    assert!(host.backend.applied.lock().unwrap().is_empty());
}

#[test]
fn each_method_needs_its_scope() {
    let host = Host::start(true);
    let equalize = json!({ "type": "equalize", "windowId": "10" });
    let approve = |on: bool| json!({ "type": "setAutoApprove", "windowId": "10", "on": on });

    let mut without_read = host.raw(&["control", "input"]);
    assert_code(
        &without_read.call("noa.windows.list", json!({})),
        SCOPE_DENIED,
    );
    assert_code(
        &without_read.call("noa.subscribe", json!({ "events": ["layout"] })),
        SCOPE_DENIED,
    );
    let mut without_control = host.raw(&["read", "input"]);
    assert_code(&without_control.apply(equalize), SCOPE_DENIED);
    assert_code(&without_control.apply(json!("malformed")), SCOPE_DENIED);
    let mut without_input = host.raw(&["read", "control"]);
    assert_code(&without_input.apply(approve(true)), SCOPE_DENIED);
    assert!(host.backend.applied.lock().unwrap().is_empty());
    assert_eq!(
        without_input.apply(approve(false))["result"]["revision"],
        REVISION + 1
    );
}

#[test]
fn malformed_changes_are_refused_before_the_backend() {
    let host = Host::start(true);
    let mut raw = host.raw(&["control", "input"]);
    let ratio = |ratio: Value| json!({ "type": "setRatio", "windowId": "10", "path": ["first"], "ratio": ratio });
    let path =
        |path: Value| json!({ "type": "setRatio", "windowId": "10", "path": path, "ratio": 0.5 });
    for change in [
        ratio(json!(-0.01)),
        ratio(json!(1.01)),
        ratio(Value::Null),
        ratio(json!("0.5")),
        path(json!(vec!["first"; MAX_SPLIT_PATH_LEN + 1])),
        path(json!(["third"])),
        path(json!("first")),
        json!({ "type": "setTitle", "windowId": "10",
            "title": "t".repeat(MAX_TAB_TITLE_BYTES + 1) }),
        json!({ "type": "setTitle", "windowId": "10" }),
        json!({ "type": "setTitle", "windowId": "10", "title": 5 }),
        json!({ "type": "setAutoApprove", "windowId": "10", "on": "true" }),
        json!({ "type": "moveTab", "windowId": "10", "by": 0.5 }),
        json!({ "type": "movePane", "paneId": "11", "targetPaneId": "12", "edge": "center" }),
        json!({ "type": "float", "paneId": "14", "action": "explode" }),
        json!({ "type": "split", "fromPaneId": "11", "side": "auto" }),
        path(json!([{ "first": null }])),
        json!({ "type": "movePane", "paneId": "11", "targetPaneId": "12", "edge": { "left": null } }),
        json!({ "type": "float", "paneId": "14", "action": { "float.new": null } }),
        json!({ "type": "split", "fromPaneId": "11", "side": { "left": null } }),
        json!({ "type": { "equalize": null }, "windowId": "10" }),
        json!({ "type": "newTab", "fromPaneId": { "id": 11 } }),
        json!({ "type": "newTab" }),
        json!({ "type": "swapPanes", "paneId": "11" }),
        json!({ "type": "explode", "windowId": "10" }),
        json!({ "type": "closePane", "paneId": "11" }),
        json!({ "type": "closePane", "confirmed": false }),
        json!({ "type": "closeTab", "windowId": "10", "confirmed": "yes" }),
        json!({ "type": "closeTab", "windowId": "10", "confirmed": true, "named": ["11"] }),
        json!({ "type": "closeTab", "windowId": "10", "confirmed": true,
            "named": [{ "kind": { "split": null }, "paneId": "11", "running": true }] }),
        json!({ "windowId": "10" }),
        json!(["equalize", "10"]),
        Value::Null,
    ] {
        let reply = raw.apply(change.clone());
        assert_eq!(reply["error"]["code"], INVALID_PARAMS, "{change}: {reply}");
    }
    for params in [
        json!({ "windowGroupId": "1", "change": ratio(json!(0.5)) }),
        json!({ "windowGroupId": "1", "expectedRevision": "7", "change": ratio(json!(0.5)) }),
        json!({ "windowGroupId": "x", "expectedRevision": 7, "change": ratio(json!(0.5)) }),
        json!(["1", 7, ratio(json!(0.5))]),
    ] {
        assert_code(&raw.call("noa.layout.apply", params), INVALID_PARAMS);
    }
    let infinite = json!({ "jsonrpc": "2.0", "id": 1, "method": "noa.layout.apply", "params": {
        "windowGroupId": "1", "expectedRevision": 7, "change": ratio(json!("INFINITE")) } });
    raw.send_text(infinite.to_string().replace("\"INFINITE\"", "1e999"));
    assert_code(&raw.read(), -32700);
    assert!(host.backend.applied.lock().unwrap().is_empty());
    assert!(raw.apply(ratio(json!(0)))["result"].is_object());
}

#[test]
fn the_client_refuses_a_malformed_change_without_sending_it() {
    let host = Host::start(true);
    let mut client = host.client(&["control"]);
    let ratio = |ratio| LayoutChange::SetRatio {
        window_id: WireId(10),
        path: vec![SplitChild::First],
        ratio,
    };
    for (expected_revision, change) in [
        (Some(REVISION), ratio(f64::NAN)),
        (Some(REVISION), ratio(f64::INFINITY)),
        (None, ratio(0.5)),
    ] {
        let params = ApplyLayoutParams {
            window_group_id: WireId(1),
            expected_revision,
            change,
        };
        assert!(matches!(
            client.apply_layout(&params),
            Err(ClientError::InvalidInput(_))
        ));
    }
    assert!(host.backend.applied.lock().unwrap().is_empty());
}

#[test]
fn a_change_that_can_turn_auto_approval_on_or_close_a_pane_needs_input_too() {
    let host = Host::start(true);
    let changes = [
        json!({ "type": "closePane", "paneId": "11", "confirmed": false }),
        json!({ "type": "closeTab", "windowId": "10", "confirmed": false }),
        json!({ "type": "movePane", "paneId": "11", "targetPaneId": "21", "edge": "up" }),
        json!({ "type": "swapPanes", "paneId": "11", "targetPaneId": "12" }),
        json!({ "type": "moveTab", "windowId": "10", "by": 1 }),
        json!({ "type": "moveTabToNewWindow", "windowId": "10" }),
        json!({ "type": "float", "paneId": "11", "action": "float.new" }),
        json!({ "type": "float", "paneId": "14", "action": "float.toggle-collapse" }),
    ];

    let mut without_input = host.raw(&["read", "control"]);
    for change in &changes {
        let refused = without_input.apply(change.clone());
        assert_code(&refused, SCOPE_DENIED);
        assert_eq!(refused["error"]["message"], "missing scope: input");
    }
    assert!(host.backend.applied.lock().unwrap().is_empty());

    let mut without_control = host.raw(&["read", "input"]);
    let mut with_both = host.raw(&["control", "input"]);
    for change in changes {
        assert_code(&without_control.apply(change.clone()), SCOPE_DENIED);
        let applied = with_both.apply(change);
        assert_eq!(applied["result"]["revision"], REVISION + 1);
    }
}

#[test]
fn a_tab_without_a_split_is_listed_and_filtered_by_its_floats() {
    let floating = window(3, 1, vec![tab(30, None, vec![float(31)])]);
    let wire = serde_json::to_value(&floating).unwrap();
    assert!(wire["tabs"][0].get("root").is_none(), "{wire}");
    assert_eq!(
        serde_json::from_value::<WindowLayout>(wire).unwrap(),
        floating
    );

    let host = Host::start(true);
    let mut watcher = host.raw(&["read"]);
    watcher.subscribe(json!({ "events": ["layout"], "paneIds": ["31"] }));
    host.broadcaster
        .broadcast_layout(vec![one_pane_window(4, 1), floating], Vec::new());
    let heard = watcher.read();
    assert_eq!(window_ids(&heard["params"]), ["3"], "{heard}");
}

#[test]
fn a_backend_knows_a_session_from_its_hello_to_its_end() {
    let host = Host::start(true);
    let open = || host.backend.sessions.load(Ordering::SeqCst);
    let (stranger, _) = tungstenite::connect(host.url()).unwrap();
    let first = host.client(&["read"]);
    assert_eq!(open(), 1);
    let second = host.raw(&["read"]);
    assert_eq!(open(), 2);

    drop((stranger, first, second));
    let deadline = Instant::now() + DEADLINE;
    while open() > 0 {
        assert!(Instant::now() < deadline, "a session outlived its client");
        std::thread::yield_now();
    }
}
