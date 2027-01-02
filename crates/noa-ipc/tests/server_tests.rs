//! Connection-level tests against a real loopback TCP + tungstenite client,
//! exercising the acceptance criteria in `docs/specs/noa-server.md`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use noa_ipc::backend::{GridResult, IpcBackend, PaneRef, TextResult, WindowRef};
use noa_ipc::error::IpcError;
use noa_ipc::protocol::CAPABILITY_BOARD_TIMELINE_V1;
use noa_ipc::protocol::{Panel, Row, SplitDirection, TextSource, WireId};
use noa_ipc::timeline::{MAX_POST_PARAMS_BYTES, TimelineCall, TimelineError, TimelineErrorKind};
use noa_ipc::{
    Broadcaster, ChangedPanel, FieldMask, PROTOCOL_VERSION, PanelField, ScopeSet, Server,
    ServerConfig,
};
use serde_json::{Value, json};
use tungstenite::client::IntoClientRequest;
use tungstenite::protocol::frame::coding::CloseCode;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

#[derive(Default)]
struct MockBackend {
    timeline_enabled: bool,
    timeline_calls: Mutex<Vec<&'static str>>,
    timeline_error: Mutex<Option<TimelineError>>,
    panels: Mutex<Vec<Panel>>,
    closed_panes: Mutex<std::collections::HashSet<u64>>,
    sent_text: Mutex<Vec<(u64, String, bool)>>,
    focused: Mutex<Vec<u64>>,
    grid_rows: Mutex<HashMap<u64, Vec<Row>>>,
    text: Mutex<HashMap<u64, String>>,
    /// Panes that make `get_text` return `IpcError::Internal` (R-3 test).
    internal_error_panes: Mutex<std::collections::HashSet<u64>>,
    /// Every `max_bytes` the server actually passed down to `get_text`,
    /// in call order (fix-pass-5 R-1: asserts the server clamps before
    /// calling the backend, not after).
    requested_max_bytes: Mutex<Vec<usize>>,
    /// Every `(pane, cols, rows)` that reached `resize_pane`, in call order.
    resized: Mutex<Vec<(u64, u16, u16)>>,
}

impl IpcBackend for MockBackend {
    fn capabilities(&self) -> Vec<&'static str> {
        if self.timeline_enabled {
            vec![CAPABILITY_BOARD_TIMELINE_V1]
        } else {
            vec![]
        }
    }

    fn timeline(&self, call: TimelineCall) -> Result<Value, TimelineError> {
        self.timeline_calls.lock().unwrap().push(call.method());
        if !self.timeline_enabled {
            return Err(TimelineError::unsupported());
        }
        if let Some(error) = self.timeline_error.lock().unwrap().take() {
            return Err(error);
        }
        Ok(json!({"method": call.method()}))
    }

    fn list_panels(&self) -> Arc<Vec<Panel>> {
        Arc::new(self.panels.lock().unwrap().clone())
    }

    fn get_text(
        &self,
        pane: PaneRef,
        _source: TextSource,
        max_bytes: usize,
    ) -> Result<TextResult, IpcError> {
        self.requested_max_bytes.lock().unwrap().push(max_bytes);
        if self.internal_error_panes.lock().unwrap().contains(&pane) {
            return Err(IpcError::Internal("backend exploded".to_string()));
        }
        if self.closed_panes.lock().unwrap().contains(&pane) {
            return Err(IpcError::PaneClosed);
        }
        match self.text.lock().unwrap().get(&pane) {
            Some(text) => Ok(TextResult {
                text: text.clone(),
                truncated: false,
                alternate_screen: false,
            }),
            None => Err(IpcError::UnknownPane),
        }
    }

    fn get_grid(
        &self,
        pane: PaneRef,
        start_row: u64,
        row_count: u64,
    ) -> Result<GridResult, IpcError> {
        let rows = self
            .grid_rows
            .lock()
            .unwrap()
            .get(&pane)
            .cloned()
            .ok_or(IpcError::UnknownPane)?;
        let oldest_row = rows.first().map_or(0, |row| row.row);
        let next_row = rows.last().map_or(0, |row| row.row.saturating_add(1));
        let rows: Vec<Row> = rows
            .into_iter()
            .filter(|r| r.row >= start_row && r.row < start_row + row_count)
            .collect();
        Ok(GridResult {
            cols: 80,
            coordinate_generation: 0,
            oldest_row,
            next_row,
            rows,
            has_more: false,
        })
    }

    fn send_text(
        &self,
        pane: PaneRef,
        text: &str,
        paste: bool,
        _require_paste_mode: bool,
        _refuse_shell: bool,
    ) -> Result<(), IpcError> {
        if self.closed_panes.lock().unwrap().contains(&pane) {
            return Err(IpcError::PaneClosed);
        }
        self.sent_text
            .lock()
            .unwrap()
            .push((pane, text.to_string(), paste));
        Ok(())
    }

    fn focus_pane(&self, pane: PaneRef) -> Result<(), IpcError> {
        if self.closed_panes.lock().unwrap().contains(&pane) {
            return Err(IpcError::PaneClosed);
        }
        self.focused.lock().unwrap().push(pane);
        Ok(())
    }

    fn new_tab(&self, _window: Option<WindowRef>) -> Result<PaneRef, IpcError> {
        Ok(999)
    }

    fn split(&self, pane: PaneRef, _direction: SplitDirection) -> Result<PaneRef, IpcError> {
        if self.closed_panes.lock().unwrap().contains(&pane) {
            return Err(IpcError::PaneClosed);
        }
        Ok(pane + 1000)
    }

    fn close_pane(&self, pane: PaneRef) -> Result<(), IpcError> {
        self.closed_panes.lock().unwrap().insert(pane);
        Ok(())
    }

    fn validate_attach(&self, pane: PaneRef) -> Result<(), IpcError> {
        if self.closed_panes.lock().unwrap().contains(&pane) {
            return Err(IpcError::PaneClosed);
        }
        Ok(())
    }

    fn resize_pane(
        &self,
        pane: PaneRef,
        _generation: u64,
        cols: u16,
        rows: u16,
    ) -> Result<(), IpcError> {
        self.resized.lock().unwrap().push((pane, cols, rows));
        Ok(())
    }
}

fn start_test_server(
    backend: Arc<MockBackend>,
    token: &str,
    scopes: ScopeSet,
) -> noa_ipc::ServerHandle {
    Server::start(
        ServerConfig {
            port: 0,
            bind_addr: ServerConfig::DEFAULT_BIND_ADDR,
            token: token.to_string(),
            allowed_scopes: scopes,
            hello_deadline: ServerConfig::DEFAULT_HELLO_DEADLINE,
            handshake_timeout: ServerConfig::DEFAULT_HANDSHAKE_TIMEOUT,
            max_connections: ServerConfig::DEFAULT_MAX_CONNECTIONS,
        },
        backend,
        Broadcaster::new(),
    )
    .expect("server should bind an ephemeral loopback port")
}

fn start_test_server_with_broadcaster(
    backend: Arc<MockBackend>,
    token: &str,
    scopes: ScopeSet,
    broadcaster: Broadcaster,
) -> noa_ipc::ServerHandle {
    Server::start(
        ServerConfig {
            port: 0,
            bind_addr: ServerConfig::DEFAULT_BIND_ADDR,
            token: token.to_string(),
            allowed_scopes: scopes,
            hello_deadline: ServerConfig::DEFAULT_HELLO_DEADLINE,
            handshake_timeout: ServerConfig::DEFAULT_HANDSHAKE_TIMEOUT,
            max_connections: ServerConfig::DEFAULT_MAX_CONNECTIONS,
        },
        backend,
        broadcaster,
    )
    .expect("server should bind an ephemeral loopback port")
}

fn start_test_server_with_hello_deadline(
    backend: Arc<MockBackend>,
    token: &str,
    scopes: ScopeSet,
    hello_deadline: Duration,
) -> noa_ipc::ServerHandle {
    Server::start(
        ServerConfig {
            port: 0,
            bind_addr: ServerConfig::DEFAULT_BIND_ADDR,
            token: token.to_string(),
            allowed_scopes: scopes,
            hello_deadline,
            handshake_timeout: ServerConfig::DEFAULT_HANDSHAKE_TIMEOUT,
            max_connections: ServerConfig::DEFAULT_MAX_CONNECTIONS,
        },
        backend,
        Broadcaster::new(),
    )
    .expect("server should bind an ephemeral loopback port")
}

fn start_test_server_with_handshake_timeout(
    backend: Arc<MockBackend>,
    token: &str,
    scopes: ScopeSet,
    handshake_timeout: Duration,
) -> noa_ipc::ServerHandle {
    Server::start(
        ServerConfig {
            port: 0,
            bind_addr: ServerConfig::DEFAULT_BIND_ADDR,
            token: token.to_string(),
            allowed_scopes: scopes,
            hello_deadline: ServerConfig::DEFAULT_HELLO_DEADLINE,
            handshake_timeout,
            max_connections: ServerConfig::DEFAULT_MAX_CONNECTIONS,
        },
        backend,
        Broadcaster::new(),
    )
    .expect("server should bind an ephemeral loopback port")
}

type Sock = WebSocket<MaybeTlsStream<std::net::TcpStream>>;

fn connect_plain(port: u16) -> Sock {
    let url = format!("ws://127.0.0.1:{port}/");
    let (socket, _resp) = tungstenite::connect(url).expect("connect should succeed");
    socket
}

fn connect_with_bearer(port: u16, token: &str) -> Sock {
    let url = format!("ws://127.0.0.1:{port}/");
    let mut request = url.into_client_request().unwrap();
    request
        .headers_mut()
        .insert("Authorization", format!("Bearer {token}").parse().unwrap());
    let (socket, _resp) = tungstenite::connect(request).expect("connect should succeed");
    socket
}

fn send_rpc(sock: &mut Sock, id: i64, method: &str, params: Value) {
    let req = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
    sock.send(Message::Text(req.to_string())).unwrap();
}

fn recv_json(sock: &mut Sock) -> Value {
    loop {
        match sock.read().unwrap() {
            Message::Text(text) => return serde_json::from_str(&text).unwrap(),
            Message::Ping(_) | Message::Pong(_) => continue,
            other => panic!("unexpected message: {other:?}"),
        }
    }
}

/// How long [`recv_notification`] waits for a pushed frame. Generous next to
/// the 50ms drain poll so a slow CI host does not flake.
const NOTIFICATION_TIMEOUT: Duration = Duration::from_secs(5);

/// [`recv_json`] for a frame the server pushes on its own: fails the test if
/// none arrives within [`NOTIFICATION_TIMEOUT`] instead of blocking forever
/// when the server never sends it.
fn recv_notification(sock: &mut Sock) -> Value {
    set_read_timeout(sock, Some(NOTIFICATION_TIMEOUT));
    let frame = loop {
        match sock.read() {
            Ok(Message::Text(text)) => break serde_json::from_str(&text).unwrap(),
            Ok(Message::Ping(_) | Message::Pong(_)) => continue,
            Err(tungstenite::Error::Io(err))
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                panic!("no notification arrived within {NOTIFICATION_TIMEOUT:?}")
            }
            other => panic!("expected a notification, got {other:?}"),
        }
    };
    set_read_timeout(sock, None);
    frame
}

fn set_read_timeout(sock: &mut Sock, timeout: Option<Duration>) {
    match sock.get_mut() {
        MaybeTlsStream::Plain(stream) => stream.set_read_timeout(timeout).unwrap(),
        _ => panic!("server_tests connect over plain TCP"),
    }
}

fn hello(
    sock: &mut Sock,
    id: i64,
    protocol_version: u64,
    token: Option<&str>,
    scopes: &[&str],
) -> Value {
    send_rpc(
        sock,
        id,
        "noa.hello",
        json!({ "protocolVersion": protocol_version, "token": token, "scopes": scopes }),
    );
    recv_json(sock)
}

const TIMELINE_BOARD: &str = "bd-0123456789abcdef";

fn timeline_post() -> Value {
    json!({
        "boardId": TIMELINE_BOARD, "producerId": "human", "requestId": "r1",
        "post": { "schemaVersion": 1, "kind": "summary", "outcome": "partial",
            "title": "Update", "summary": "Ready for review",
            "sourceRef": { "namespace": "manual", "sessionId": "s", "eventId": "e" } }
    })
}

#[test]
fn ac1_timeline_scopes_and_dispatch_per_method() {
    let backend = Arc::new(MockBackend {
        timeline_enabled: true,
        ..Default::default()
    });
    let handle = start_test_server(backend.clone(), "tok", ScopeSet::parse_list("read,control"));
    let mut reader = connect_plain(handle.port());
    let mut writer = connect_plain(handle.port());
    let resp = hello(&mut reader, 1, PROTOCOL_VERSION, Some("tok"), &["read"]);
    assert_eq!(
        resp["result"]["capabilities"],
        json!(["boardTab", "boardTimelineV1"])
    );
    hello(&mut writer, 1, PROTOCOL_VERSION, Some("tok"), &["control"]);
    let run = "rn-0123456789abcdef";
    for (method, params, write) in [
        ("noa.timeline.context", json!({"paneId":"5"}), false),
        ("noa.timeline.boards", Value::Null, false),
        (
            "noa.timeline.list",
            json!({"boardId":TIMELINE_BOARD}),
            false,
        ),
        (
            "noa.timeline.get",
            json!({"boardId":TIMELINE_BOARD, "postId":"po-0123456789abcdef"}),
            false,
        ),
        (
            "noa.timeline.changes",
            json!({"boardId":TIMELINE_BOARD, "afterSeq":"0"}),
            false,
        ),
        (
            "noa.timeline.registerRun",
            json!({"orchestratorPaneId":"5", "requestId":"r1",
            "publishPolicy":{"owner":"worker"}}),
            true,
        ),
        (
            "noa.timeline.setPublishPolicy",
            json!({"boardId":TIMELINE_BOARD, "runId":run, "requestId":"r2",
            "publishPolicy":{"owner":"manual", "producerId":"human"}}),
            true,
        ),
        ("noa.timeline.post", timeline_post(), true),
    ] {
        let (granted, denied) = if write {
            (&mut writer, &mut reader)
        } else {
            (&mut reader, &mut writer)
        };
        send_rpc(denied, 2, method, params.clone());
        let resp = recv_json(denied);
        assert_eq!(resp["error"]["code"], -32003, "{method}: {resp}");
        assert!(resp["error"].get("data").is_none());
        // Malformed params are still a scope denial for a caller without the
        // scope, not a -32602 that describes the params.
        send_rpc(denied, 4, method, json!(["bad"]));
        let resp = recv_json(denied);
        assert_eq!(resp["error"]["code"], -32003, "{method}: {resp}");
        send_rpc(granted, 3, method, params);
        let resp = recv_json(granted);
        assert_eq!(resp["result"], json!({"method":method}), "{resp}");
        assert_eq!(*backend.timeline_calls.lock().unwrap(), [method]);
        backend.timeline_calls.lock().unwrap().clear();
    }
    // The same for widget writes: a read-only caller is denied before its
    // params are decoded.
    send_rpc(&mut reader, 5, "noa.widget.open", json!(["bad"]));
    let resp = recv_json(&mut reader);
    assert_eq!(resp["error"]["code"], -32003, "{resp}");
}

#[test]
fn ac1_timeline_capability_absent_and_unknown_method() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server(backend.clone(), "tok", ScopeSet::default_read_only());
    let mut sock = connect_plain(handle.port());
    let resp = hello(&mut sock, 1, PROTOCOL_VERSION, Some("tok"), &["read"]);
    assert_eq!(resp["result"]["capabilities"], json!(["boardTab"]));
    send_rpc(&mut sock, 2, "noa.timeline.boards", json!({}));
    let resp = recv_json(&mut sock);
    assert_eq!(resp["error"]["code"], -32018);
    assert_eq!(resp["error"]["data"], json!({"kind":"unsupported"}));
    send_rpc(&mut sock, 3, "noa.timeline.future", json!([]));
    let resp = recv_json(&mut sock);
    assert_eq!(resp["error"]["code"], -32601);
    assert!(resp["error"].get("data").is_none());
    send_rpc(&mut sock, 4, "noa.timeline.boards", json!([]));
    let resp = recv_json(&mut sock);
    assert_eq!(resp["error"]["code"], -32602);
    assert_eq!(resp["error"]["data"], json!({"kind":"invalid_params"}));
    assert_eq!(
        *backend.timeline_calls.lock().unwrap(),
        ["noa.timeline.boards"]
    );
}

#[test]
fn ac1_timeline_backend_error_preserves_details() {
    let mut error = TimelineError::new(TimelineErrorKind::OutcomeUnknown, "reply timed out");
    error.request_id = Some("r1".into());
    let backend = Arc::new(MockBackend {
        timeline_enabled: true,
        timeline_error: Mutex::new(Some(error)),
        ..Default::default()
    });
    let handle = start_test_server(backend, "tok", ScopeSet::parse_list("control"));
    let mut sock = connect_plain(handle.port());
    hello(&mut sock, 1, PROTOCOL_VERSION, Some("tok"), &["control"]);
    send_rpc(&mut sock, 2, "noa.timeline.post", timeline_post());
    assert_eq!(
        recv_json(&mut sock)["error"],
        json!({
            "code":-32009, "message":"reply timed out", "data":{"kind":"outcome_unknown", "requestId":"r1"}
        })
    );
}

#[test]
fn ac1_timeline_post_caps_original_params_not_rpc_envelope() {
    let backend = Arc::new(MockBackend {
        timeline_enabled: true,
        ..Default::default()
    });
    let handle = start_test_server(backend.clone(), "tok", ScopeSet::parse_list("control"));
    let mut sock = connect_plain(handle.port());
    hello(&mut sock, 1, PROTOCOL_VERSION, Some("tok"), &["control"]);
    let post = timeline_post().to_string();
    let body = post.strip_prefix('{').unwrap();
    for size in [MAX_POST_PARAMS_BYTES, MAX_POST_PARAMS_BYTES + 1] {
        let padding = " ".repeat(size - post.len());
        let request = format!(
            r#"{{"id":5,"jsonrpc":"2.0","other":{{"params":"nested"}},"method":"noa.timeline.post","par\u0061ms":{{{padding}{body}}}"#
        );
        sock.send(Message::Text(request)).unwrap();
        let resp = recv_json(&mut sock);
        if size == MAX_POST_PARAMS_BYTES {
            assert_eq!(resp["result"]["method"], "noa.timeline.post", "{resp}");
        } else {
            assert_eq!(resp["error"]["code"], -32602);
            assert_eq!(resp["error"]["data"]["kind"], "invalid_params");
        }
    }
    assert_eq!(
        *backend.timeline_calls.lock().unwrap(),
        ["noa.timeline.post"]
    );
}

// ---- AC-4: no/wrong token -> -32001, no backend method invoked ----

#[test]
fn ac4_missing_token_rejected() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server(
        backend.clone(),
        "secret-token",
        ScopeSet::default_read_only(),
    );
    let mut sock = connect_plain(handle.port());

    let resp = hello(&mut sock, 1, PROTOCOL_VERSION, None, &["read"]);
    assert_eq!(resp["error"]["code"], -32001);

    // A failed hello ends the connection: no method runs on it, and every
    // further token guess needs a fresh connection.
    assert_connection_closed(&mut sock);
    assert!(backend.sent_text.lock().unwrap().is_empty());
}

/// The server must close promptly — well inside the 10 s hello deadline,
/// which would otherwise close an unauthenticated connection anyway.
fn assert_connection_closed(sock: &mut Sock) {
    if let MaybeTlsStream::Plain(stream) = sock.get_mut() {
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
    }
    match sock.read() {
        Ok(Message::Close(_))
        | Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {}
        Err(tungstenite::Error::Io(err))
            if matches!(
                err.kind(),
                std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::UnexpectedEof
            ) => {}
        Err(tungstenite::Error::Protocol(_)) => {}
        other => panic!("expected the connection to close, got {other:?}"),
    }
}

#[test]
fn wrong_token_closes_the_connection_after_the_auth_error() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server(backend, "secret-token", ScopeSet::default_read_only());
    let mut sock = connect_plain(handle.port());

    let resp = hello(&mut sock, 1, PROTOCOL_VERSION, Some("wrong"), &["read"]);
    assert_eq!(resp["error"]["code"], -32001);
    assert_connection_closed(&mut sock);
}

fn connect_with_origin(port: u16, origin: &str) -> Sock {
    let mut request = format!("ws://127.0.0.1:{port}/")
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("Origin", origin.parse().unwrap());
    let (socket, _resp) = tungstenite::connect(request).expect("upgrade should complete");
    socket
}

#[test]
fn browser_origins_other_than_loopback_are_refused() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server(backend, "tok", ScopeSet::default_read_only());

    for origin in [
        "https://example.test",
        "http://rebind.example.test:61771",
        "null",
    ] {
        let mut sock = connect_with_origin(handle.port(), origin);
        match sock.read() {
            Ok(Message::Close(Some(frame))) => assert_eq!(frame.code, CloseCode::Policy),
            other => panic!("origin {origin} should be refused, got {other:?}"),
        }
    }
    for origin in [
        "http://localhost:3000",
        "http://127.0.0.1:8080",
        "http://[::1]",
    ] {
        let mut sock = connect_with_origin(handle.port(), origin);
        assert!(
            hello(&mut sock, 1, PROTOCOL_VERSION, Some("tok"), &["read"])
                .get("result")
                .is_some(),
            "origin {origin} should be allowed"
        );
    }
}

#[test]
fn subscribe_with_too_many_pane_ids_is_invalid_params() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server(backend, "tok", ScopeSet::default_read_only());
    let mut sock = connect_plain(handle.port());
    hello(&mut sock, 1, PROTOCOL_VERSION, Some("tok"), &["read"]);

    let pane_ids: Vec<String> = (0..1025).map(|id| id.to_string()).collect();
    send_rpc(
        &mut sock,
        2,
        "noa.subscribe",
        json!({ "events": ["output"], "paneIds": pane_ids }),
    );
    assert_eq!(recv_json(&mut sock)["error"]["code"], -32602);

    let pane_ids: Vec<String> = (0..1024).map(|id| id.to_string()).collect();
    send_rpc(
        &mut sock,
        3,
        "noa.subscribe",
        json!({ "events": ["output"], "paneIds": pane_ids }),
    );
    assert!(recv_json(&mut sock)["result"]["subscriptionId"].is_string());
}

#[test]
fn ac4_wrong_token_rejected() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server(backend, "secret-token", ScopeSet::default_read_only());
    let mut sock = connect_plain(handle.port());

    let resp = hello(&mut sock, 1, PROTOCOL_VERSION, Some("wrong"), &["read"]);
    assert_eq!(resp["error"]["code"], -32001);
    let _ = sock.close(None);
}

// ---- AC-5 / AC-6 / AC-20: scope matrix ----

#[test]
fn ac5_read_only_client_cannot_send_text_or_focus() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server(
        backend.clone(),
        "tok",
        ScopeSet::from_strings(["read", "control", "input"]),
    );
    let mut sock = connect_plain(handle.port());
    let resp = hello(&mut sock, 1, PROTOCOL_VERSION, Some("tok"), &["read"]);
    assert_eq!(resp["result"]["grantedScopes"], json!(["read"]));

    send_rpc(
        &mut sock,
        2,
        "noa.sendText",
        json!({ "paneId": "1", "text": "hi" }),
    );
    let resp = recv_json(&mut sock);
    assert_eq!(resp["error"]["code"], -32003);
    assert!(backend.sent_text.lock().unwrap().is_empty());

    send_rpc(&mut sock, 3, "noa.focusPane", json!({ "paneId": "1" }));
    let resp = recv_json(&mut sock);
    assert_eq!(resp["error"]["code"], -32003);
    assert!(backend.focused.lock().unwrap().is_empty());

    let _ = sock.close(None);
}

#[test]
fn ac6_control_without_input_cannot_send_text() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server(
        backend,
        "tok",
        ScopeSet::from_strings(["read", "control", "input"]),
    );
    let mut sock = connect_plain(handle.port());
    hello(
        &mut sock,
        1,
        PROTOCOL_VERSION,
        Some("tok"),
        &["read", "control"],
    );

    send_rpc(
        &mut sock,
        2,
        "noa.sendText",
        json!({ "paneId": "1", "text": "hi" }),
    );
    let resp = recv_json(&mut sock);
    assert_eq!(resp["error"]["code"], -32003);
    let _ = sock.close(None);
}

#[test]
fn ac20_default_scopes_grant_read_only_even_if_more_requested() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server(backend, "tok", ScopeSet::default_read_only());
    let mut sock = connect_plain(handle.port());
    let resp = hello(
        &mut sock,
        1,
        PROTOCOL_VERSION,
        Some("tok"),
        &["read", "control", "input"],
    );
    assert_eq!(resp["result"]["grantedScopes"], json!(["read"]));
    let _ = sock.close(None);
}

#[test]
fn ac20_read_input_config_grants_input_not_control() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server(backend, "tok", ScopeSet::from_strings(["read", "input"]));
    let mut sock = connect_plain(handle.port());
    let resp = hello(
        &mut sock,
        1,
        PROTOCOL_VERSION,
        Some("tok"),
        &["read", "control", "input"],
    );
    let granted = resp["result"]["grantedScopes"].as_array().unwrap();
    let granted: Vec<&str> = granted.iter().map(|v| v.as_str().unwrap()).collect();
    assert!(granted.contains(&"input"));
    assert!(!granted.contains(&"control"));
    let _ = sock.close(None);
}

// ---- AC-7 / AC-21: hello version mismatch, unknown fields, unknown method ----

#[test]
fn ac7_legacy_protocols_are_rejected_before_seed_replay() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server(backend, "tok", ScopeSet::default_read_only());
    for version in [1, 2] {
        let mut sock = connect_plain(handle.port());
        let resp = hello(&mut sock, 1, version, Some("tok"), &["read"]);
        assert_eq!(resp["error"]["code"], -32006);
        let _ = sock.close(None);
    }
}

#[test]
fn ac7_unknown_fields_ignored() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server(backend, "tok", ScopeSet::default_read_only());
    let mut sock = connect_plain(handle.port());
    send_rpc(
        &mut sock,
        1,
        "noa.hello",
        json!({ "protocolVersion": PROTOCOL_VERSION, "token": "tok", "scopes": ["read"], "somethingUnknown": 42 }),
    );
    let resp = recv_json(&mut sock);
    assert_eq!(resp["result"]["grantedScopes"], json!(["read"]));
    let _ = sock.close(None);
}

#[test]
fn ac21_unknown_method_then_connection_still_works() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server(backend, "tok", ScopeSet::default_read_only());
    let mut sock = connect_plain(handle.port());
    hello(&mut sock, 1, PROTOCOL_VERSION, Some("tok"), &["read"]);

    send_rpc(&mut sock, 2, "noa.nonexistent", json!({}));
    let resp = recv_json(&mut sock);
    assert_eq!(resp["error"]["code"], -32601);

    send_rpc(&mut sock, 3, "noa.listPanels", json!({}));
    let resp = recv_json(&mut sock);
    assert!(
        resp.get("result").is_some(),
        "connection must still serve requests: {resp:?}"
    );
    let _ = sock.close(None);
}

// ---- AC-9: truncation helper ----

#[test]
fn ac9_truncation_helper_is_tail_priority() {
    let (text, truncated) = noa_ipc::protocol::truncate_tail("hello world", 5);
    assert!(truncated);
    assert_eq!(text, "world");

    let (text, truncated) = noa_ipc::protocol::truncate_tail("short", 100);
    assert!(!truncated);
    assert_eq!(text, "short");
}

#[test]
fn ac9_get_text_over_the_wire_truncates_and_flags() {
    let backend = Arc::new(MockBackend::default());
    backend.text.lock().unwrap().insert(1, "x".repeat(1000));
    let handle = start_test_server(backend, "tok", ScopeSet::default_read_only());
    let mut sock = connect_plain(handle.port());
    hello(&mut sock, 1, PROTOCOL_VERSION, Some("tok"), &["read"]);

    send_rpc(
        &mut sock,
        2,
        "noa.getText",
        json!({ "paneId": "1", "source": "screen", "maxBytes": 100 }),
    );
    let resp = recv_json(&mut sock);
    assert_eq!(resp["result"]["truncated"], true);
    assert_eq!(resp["result"]["text"].as_str().unwrap().len(), 100);
    let _ = sock.close(None);
}

#[test]
fn get_text_json_escaping_stays_within_the_websocket_message_cap() {
    const WS_MESSAGE_CAP: usize = 1024 * 1024;

    let backend = Arc::new(MockBackend::default());
    backend
        .text
        .lock()
        .unwrap()
        .insert(1, "\0".repeat(noa_ipc::protocol::MAX_TEXT_MAX_BYTES));
    let handle = start_test_server(backend, "tok", ScopeSet::default_read_only());
    let mut sock = connect_plain(handle.port());
    hello(&mut sock, 1, PROTOCOL_VERSION, Some("tok"), &["read"]);

    send_rpc(
        &mut sock,
        2,
        "noa.getText",
        json!({
            "paneId": "1",
            "source": "screen",
            "maxBytes": noa_ipc::protocol::MAX_TEXT_MAX_BYTES,
        }),
    );
    let response = loop {
        match sock.read().unwrap() {
            Message::Text(text) => break text,
            Message::Ping(_) | Message::Pong(_) => continue,
            other => panic!("unexpected message: {other:?}"),
        }
    };
    assert!(response.len() <= WS_MESSAGE_CAP);
    let response: Value = serde_json::from_str(&response).unwrap();
    assert_eq!(response["result"]["truncated"], true);
    assert!(!response["result"]["text"].as_str().unwrap().is_empty());

    send_rpc(&mut sock, 3, "noa.listPanels", json!({}));
    assert!(recv_json(&mut sock).get("result").is_some());
    let _ = sock.close(None);
}

// ---- AC-10: getGrid paging ----

#[test]
fn ac10_get_grid_returns_range_only_rows() {
    let backend = Arc::new(MockBackend::default());
    let rows: Vec<Row> = (0..50)
        .map(|i| Row {
            row: i,
            spans: vec![],
        })
        .collect();
    backend.grid_rows.lock().unwrap().insert(1, rows);
    let handle = start_test_server(backend, "tok", ScopeSet::default_read_only());
    let mut sock = connect_plain(handle.port());
    hello(&mut sock, 1, PROTOCOL_VERSION, Some("tok"), &["read"]);

    send_rpc(
        &mut sock,
        2,
        "noa.getGrid",
        json!({ "paneId": "1", "startRow": 10, "rowCount": 5 }),
    );
    let resp = recv_json(&mut sock);
    let rows = resp["result"]["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 5);
    assert_eq!(rows[0]["row"], 10);
    assert_eq!(rows[4]["row"], 14);
    assert_eq!(resp["result"]["coordinateGeneration"], 0);
    assert_eq!(resp["result"]["oldestRow"], 0);
    assert_eq!(resp["result"]["nextRow"], 50);
    let _ = sock.close(None);
}

#[test]
fn ac10_get_grid_has_more_when_capped() {
    let backend = Arc::new(MockBackend::default());
    let big_text = "y".repeat(5000);
    let rows: Vec<Row> = (0..200)
        .map(|i| Row {
            row: i,
            spans: vec![noa_ipc::protocol::Span {
                text: big_text.clone(),
                fg: None,
                bg: None,
                attrs: None,
            }],
        })
        .collect();
    backend.grid_rows.lock().unwrap().insert(1, rows);
    let handle = start_test_server(backend, "tok", ScopeSet::default_read_only());
    let mut sock = connect_plain(handle.port());
    hello(&mut sock, 1, PROTOCOL_VERSION, Some("tok"), &["read"]);

    send_rpc(
        &mut sock,
        2,
        "noa.getGrid",
        json!({ "paneId": "1", "startRow": 0, "rowCount": 200 }),
    );
    let resp = recv_json(&mut sock);
    assert_eq!(resp["result"]["hasMore"], true);
    let rows = resp["result"]["rows"].as_array().unwrap();
    assert!(rows.len() < 200);
    let _ = sock.close(None);
}

// ---- AC-15: unknown pane / pane closed / oversize ----

#[test]
fn ac15_unknown_pane_returns_32002() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server(backend, "tok", ScopeSet::default_read_only());
    let mut sock = connect_plain(handle.port());
    hello(&mut sock, 1, PROTOCOL_VERSION, Some("tok"), &["read"]);

    send_rpc(
        &mut sock,
        2,
        "noa.getText",
        json!({ "paneId": "999", "source": "screen" }),
    );
    let resp = recv_json(&mut sock);
    assert_eq!(resp["error"]["code"], -32002);
    let _ = sock.close(None);
}

#[test]
fn ac15_pane_closed_returns_32004() {
    let backend = Arc::new(MockBackend::default());
    backend.closed_panes.lock().unwrap().insert(5);
    let handle = start_test_server(backend, "tok", ScopeSet::from_strings(["read", "control"]));
    let mut sock = connect_plain(handle.port());
    hello(
        &mut sock,
        1,
        PROTOCOL_VERSION,
        Some("tok"),
        &["read", "control"],
    );

    send_rpc(&mut sock, 2, "noa.focusPane", json!({ "paneId": "5" }));
    let resp = recv_json(&mut sock);
    assert_eq!(resp["error"]["code"], -32004);
    let _ = sock.close(None);
}

#[test]
fn ac15_oversize_single_row_returns_32005() {
    let backend = Arc::new(MockBackend::default());
    let huge = "z".repeat(300 * 1024);
    backend.grid_rows.lock().unwrap().insert(
        1,
        vec![Row {
            row: 0,
            spans: vec![noa_ipc::protocol::Span {
                text: huge,
                fg: None,
                bg: None,
                attrs: None,
            }],
        }],
    );
    let handle = start_test_server(backend, "tok", ScopeSet::default_read_only());
    let mut sock = connect_plain(handle.port());
    hello(&mut sock, 1, PROTOCOL_VERSION, Some("tok"), &["read"]);

    send_rpc(
        &mut sock,
        2,
        "noa.getGrid",
        json!({ "paneId": "1", "startRow": 0, "rowCount": 1 }),
    );
    let resp = recv_json(&mut sock);
    assert_eq!(resp["error"]["code"], -32005);
    let _ = sock.close(None);
}

// ---- R-3: backend Internal error surfaces as -32603 ----

#[test]
fn r3_backend_internal_error_maps_to_32603() {
    let backend = Arc::new(MockBackend::default());
    backend.internal_error_panes.lock().unwrap().insert(1);
    let handle = start_test_server(backend, "tok", ScopeSet::default_read_only());
    let mut sock = connect_plain(handle.port());
    hello(&mut sock, 1, PROTOCOL_VERSION, Some("tok"), &["read"]);

    send_rpc(
        &mut sock,
        2,
        "noa.getText",
        json!({ "paneId": "1", "source": "screen" }),
    );
    let resp = recv_json(&mut sock);
    assert_eq!(resp["error"]["code"], -32603);
    let _ = sock.close(None);
}

// ---- R-5: JSON-RPC envelope validation ----

#[test]
fn r5_missing_jsonrpc_field_rejected() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server(backend, "tok", ScopeSet::default_read_only());
    let mut sock = connect_plain(handle.port());

    // Pre-auth: `noa.hello` itself must be rejected without a valid `jsonrpc`.
    let req = json!({ "id": 1, "method": "noa.hello", "params": { "protocolVersion": PROTOCOL_VERSION, "token": "tok", "scopes": ["read"] } });
    sock.send(Message::Text(req.to_string())).unwrap();
    let resp = recv_json(&mut sock);
    assert_eq!(resp["error"]["code"], -32600);

    // Connection stays open: a compliant hello now succeeds.
    let resp = hello(&mut sock, 2, PROTOCOL_VERSION, Some("tok"), &["read"]);
    assert_eq!(resp["result"]["grantedScopes"], json!(["read"]));

    // Post-auth: a subsequent method without `jsonrpc` is also rejected.
    let req = json!({ "id": 3, "method": "noa.listPanels", "params": {} });
    sock.send(Message::Text(req.to_string())).unwrap();
    let resp = recv_json(&mut sock);
    assert_eq!(resp["error"]["code"], -32600);

    // Connection still open after the rejection.
    send_rpc(&mut sock, 4, "noa.listPanels", json!({}));
    let resp = recv_json(&mut sock);
    assert!(resp.get("result").is_some());
    let _ = sock.close(None);
}

#[test]
fn r5_wrong_jsonrpc_version_rejected() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server(backend, "tok", ScopeSet::default_read_only());
    let mut sock = connect_plain(handle.port());
    hello(&mut sock, 1, PROTOCOL_VERSION, Some("tok"), &["read"]);

    let req = json!({ "jsonrpc": "1.0", "id": 2, "method": "noa.listPanels", "params": {} });
    sock.send(Message::Text(req.to_string())).unwrap();
    let resp = recv_json(&mut sock);
    assert_eq!(resp["error"]["code"], -32600);

    // Connection stays open.
    send_rpc(&mut sock, 3, "noa.listPanels", json!({}));
    let resp = recv_json(&mut sock);
    assert!(resp.get("result").is_some());
    let _ = sock.close(None);
}

// ---- R-1: Server::start refuses an empty configured token ----

#[test]
fn server_start_refuses_empty_token() {
    let backend = Arc::new(MockBackend::default());
    let result = Server::start(
        ServerConfig {
            port: 0,
            bind_addr: ServerConfig::DEFAULT_BIND_ADDR,
            token: String::new(),
            allowed_scopes: ScopeSet::default_read_only(),
            hello_deadline: ServerConfig::DEFAULT_HELLO_DEADLINE,
            handshake_timeout: ServerConfig::DEFAULT_HANDSHAKE_TIMEOUT,
            max_connections: ServerConfig::DEFAULT_MAX_CONNECTIONS,
        },
        backend,
        Broadcaster::new(),
    );
    assert!(
        result.is_err(),
        "an empty token must never be accepted as a live server config"
    );
}

#[test]
fn server_start_refuses_whitespace_only_token() {
    let backend = Arc::new(MockBackend::default());
    let result = Server::start(
        ServerConfig {
            port: 0,
            bind_addr: ServerConfig::DEFAULT_BIND_ADDR,
            token: "   ".to_string(),
            allowed_scopes: ScopeSet::default_read_only(),
            hello_deadline: ServerConfig::DEFAULT_HELLO_DEADLINE,
            handshake_timeout: ServerConfig::DEFAULT_HANDSHAKE_TIMEOUT,
            max_connections: ServerConfig::DEFAULT_MAX_CONNECTIONS,
        },
        backend,
        Broadcaster::new(),
    );
    assert!(result.is_err());
}

// ---- v2 LAN opt-in: `ServerConfig::bind_addr` (server-bind) ----

#[test]
fn bind_addr_explicit_loopback_still_works() {
    let backend = Arc::new(MockBackend::default());
    let handle = Server::start(
        ServerConfig {
            port: 0,
            bind_addr: std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            token: "tok".to_string(),
            allowed_scopes: ScopeSet::default_read_only(),
            hello_deadline: ServerConfig::DEFAULT_HELLO_DEADLINE,
            handshake_timeout: ServerConfig::DEFAULT_HANDSHAKE_TIMEOUT,
            max_connections: ServerConfig::DEFAULT_MAX_CONNECTIONS,
        },
        backend,
        Broadcaster::new(),
    )
    .expect("explicit loopback bind should still succeed");
    assert_eq!(
        handle.bind_addr(),
        std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
    );

    let mut sock = connect_plain(handle.port());
    let resp = hello(&mut sock, 1, PROTOCOL_VERSION, Some("tok"), &["read"]);
    assert!(resp.get("result").is_some());
    let _ = sock.close(None);
}

#[test]
fn bind_addr_inaddr_any_is_reachable_via_loopback() {
    // Lightweight proof of INADDR_ANY reachability: bind `0.0.0.0` and
    // connect through `127.0.0.1` (a real LAN test isn't practical in CI).
    let backend = Arc::new(MockBackend::default());
    let handle = Server::start(
        ServerConfig {
            port: 0,
            bind_addr: std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED),
            token: "tok".to_string(),
            allowed_scopes: ScopeSet::default_read_only(),
            hello_deadline: ServerConfig::DEFAULT_HELLO_DEADLINE,
            handshake_timeout: ServerConfig::DEFAULT_HANDSHAKE_TIMEOUT,
            max_connections: ServerConfig::DEFAULT_MAX_CONNECTIONS,
        },
        backend,
        Broadcaster::new(),
    )
    .expect("0.0.0.0 bind should succeed");
    assert_eq!(
        handle.bind_addr(),
        std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED)
    );

    let mut sock = connect_plain(handle.port());
    let resp = hello(&mut sock, 1, PROTOCOL_VERSION, Some("tok"), &["read"]);
    assert!(resp.get("result").is_some());
    let _ = sock.close(None);
}

// ---- R-2: unauthenticated connections cannot hold a slot forever ----

#[test]
fn r2_connection_without_hello_is_closed_after_the_hello_deadline() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server_with_hello_deadline(
        backend,
        "tok",
        ScopeSet::default_read_only(),
        Duration::from_millis(200),
    );
    let mut sock = connect_plain(handle.port());
    // Complete the WS handshake (implicit in `connect_plain`) but never send
    // `noa.hello`. Past the shortened deadline the server must close the
    // connection on its own rather than waiting on the client forever.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let result = loop {
        match sock.read() {
            Ok(Message::Ping(_)) | Ok(Message::Pong(_)) => {
                assert!(
                    std::time::Instant::now() < deadline,
                    "server never closed the idle connection"
                );
                continue;
            }
            other => break other,
        }
    };
    assert!(
        result.is_err(),
        "connection past its hello deadline must be closed, got {result:?}"
    );
}

#[test]
fn r2_slot_freed_by_a_reaped_connection_is_available_to_a_new_client() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server_with_hello_deadline(
        backend,
        "tok",
        ScopeSet::default_read_only(),
        Duration::from_millis(150),
    );

    // Open a connection and never send hello; let it sit past the deadline
    // so the server reaps it and frees its slot.
    let mut stalled = connect_plain(handle.port());
    std::thread::sleep(Duration::from_millis(400));
    // Drain until the socket reports the server-initiated close (R-2's
    // "socket reads EOF/close" acceptance bar).
    let closed = loop {
        match stalled.read() {
            Ok(Message::Ping(_)) | Ok(Message::Pong(_)) => continue,
            other => break other,
        }
    };
    assert!(
        closed.is_err(),
        "the stalled connection's socket must observe the close"
    );

    // A fresh connection can still complete a full hello -> request
    // round-trip, proving the server isn't wedged (and, if this were run at
    // max_connections, that the reaped slot was released).
    let mut fresh = connect_plain(handle.port());
    let resp = hello(&mut fresh, 1, PROTOCOL_VERSION, Some("tok"), &["read"]);
    assert_eq!(resp["result"]["grantedScopes"], json!(["read"]));
    let _ = fresh.close(None);
}

// ---- fix-pass-3 R-1: hello deadline is checked every loop iteration, not
// only inside the read-timeout branch ----

#[test]
fn unauthenticated_client_spamming_requests_is_still_disconnected_at_the_hello_deadline() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server_with_hello_deadline(
        backend,
        "tok",
        ScopeSet::default_read_only(),
        Duration::from_millis(100),
    );
    let mut sock = connect_plain(handle.port());

    // Round-trip a valid-JSON, non-`noa.hello` request as fast as this
    // thread can manage — well under the server's 50ms read-poll interval —
    // so `ws.read()` on the server side keeps returning `Ok` immediately
    // instead of ever falling into the old read-timeout branch that used to
    // be the *only* place checking the hello deadline.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let closed = loop {
        assert!(
            std::time::Instant::now() < deadline,
            "server never closed the spamming connection"
        );
        send_rpc(&mut sock, 1, "noa.listPanels", json!({}));
        match sock.read() {
            Ok(Message::Text(_)) | Ok(Message::Ping(_)) | Ok(Message::Pong(_)) => continue,
            other => break other,
        }
    };
    assert!(
        closed.is_err(),
        "an unauthenticated client that never stops sending requests must still be disconnected \
         once past the hello deadline, got {closed:?}"
    );
}

// ---- fix-pass-3 R-2: the WS handshake itself is bounded by an absolute
// deadline, not just a per-read idle timeout ----

#[test]
fn slowloris_handshake_is_closed_by_the_absolute_handshake_deadline() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server_with_handshake_timeout(
        backend,
        "tok",
        ScopeSet::default_read_only(),
        Duration::from_millis(150),
    );

    let mut raw = std::net::TcpStream::connect(("127.0.0.1", handle.port())).expect("tcp connect");
    raw.set_read_timeout(Some(Duration::from_secs(5))).unwrap();

    let request = format!(
        "GET / HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n",
        handle.port()
    );

    // Trickle the upgrade request one byte at a time. Each gap (30ms) is
    // comfortably under `HANDSHAKE_IO_TIMEOUT` (5s), so a per-read idle
    // timeout alone would never fire here — only the absolute deadline
    // (R-2, shortened to 150ms above) can close this connection.
    let mut write_failed = false;
    for byte in request.as_bytes() {
        if std::io::Write::write_all(&mut raw, std::slice::from_ref(byte)).is_err() {
            write_failed = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(30));
    }

    if !write_failed {
        let mut buf = [0u8; 16];
        match std::io::Read::read(&mut raw, &mut buf) {
            Ok(0) => {} // EOF: server closed the stalled handshake cleanly.
            Ok(n) => panic!(
                "expected the handshake to be abandoned, got {n} bytes: {:?}",
                &buf[..n]
            ),
            Err(err) => panic!("expected a clean close within the absolute deadline, got {err}"),
        }
    }
}

// ---- R-4: parse error (-32700) vs invalid request (-32600) ----

#[test]
fn r4_malformed_json_is_parse_error() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server(backend, "tok", ScopeSet::default_read_only());
    let mut sock = connect_plain(handle.port());

    sock.send(Message::Text("not json".to_string())).unwrap();
    let resp = recv_json(&mut sock);
    assert_eq!(resp["error"]["code"], -32700);

    // Connection stays open.
    let resp = hello(&mut sock, 1, PROTOCOL_VERSION, Some("tok"), &["read"]);
    assert_eq!(resp["result"]["grantedScopes"], json!(["read"]));
    let _ = sock.close(None);
}

#[test]
fn r4_well_formed_json_that_is_not_a_valid_request_is_invalid_request() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server(backend, "tok", ScopeSet::default_read_only());
    let mut sock = connect_plain(handle.port());

    for malformed in [json!([]), json!({}), json!({ "method": 1 })] {
        sock.send(Message::Text(malformed.to_string())).unwrap();
        let resp = recv_json(&mut sock);
        assert_eq!(
            resp["error"]["code"], -32600,
            "malformed request {malformed} should be -32600"
        );
    }

    // Connection stays open after every rejection.
    let resp = hello(&mut sock, 1, PROTOCOL_VERSION, Some("tok"), &["read"]);
    assert_eq!(resp["result"]["grantedScopes"], json!(["read"]));
    let _ = sock.close(None);
}

#[test]
fn positional_request_envelope_cannot_complete_hello() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server(backend, "tok", ScopeSet::default_read_only());
    let mut sock = connect_plain(handle.port());

    let request = json!([
        "2.0",
        1,
        "noa.hello",
        { "protocolVersion": PROTOCOL_VERSION, "token": "tok", "scopes": ["read"] }
    ]);
    sock.send(Message::Text(request.to_string())).unwrap();
    let response = recv_json(&mut sock);
    assert_eq!(response["error"]["code"], -32600);
    assert_eq!(response["id"], Value::Null);

    send_rpc(&mut sock, 2, "noa.listPanels", json!({}));
    assert_eq!(recv_json(&mut sock)["error"]["code"], -32001);

    let response = hello(&mut sock, 3, PROTOCOL_VERSION, Some("tok"), &["read"]);
    assert_eq!(response["result"]["grantedScopes"], json!(["read"]));
    let _ = sock.close(None);
}

#[test]
fn positional_request_envelopes_cannot_dispatch_side_effects() {
    let backend = Arc::new(MockBackend::default());
    let scopes = ScopeSet::parse_list("read,input,control");
    let handle = start_test_server(backend.clone(), "tok", scopes);
    let mut sock = connect_plain(handle.port());
    hello(
        &mut sock,
        1,
        PROTOCOL_VERSION,
        Some("tok"),
        &["read", "input", "control"],
    );

    for (method, params) in [
        (
            "noa.sendText",
            json!({ "paneId": "1", "text": "must not be sent" }),
        ),
        ("noa.focusPane", json!({ "paneId": "1" })),
        ("noa.closePane", json!({ "paneId": "1" })),
    ] {
        let request = json!(["2.0", 2, method, params]);
        sock.send(Message::Text(request.to_string())).unwrap();
        let response = recv_json(&mut sock);
        assert_eq!(response["error"]["code"], -32600, "{method}: {response}");
        assert_eq!(response["id"], Value::Null);
    }
    assert!(backend.sent_text.lock().unwrap().is_empty());
    assert!(backend.focused.lock().unwrap().is_empty());
    assert!(backend.closed_panes.lock().unwrap().is_empty());

    send_rpc(
        &mut sock,
        3,
        "noa.sendText",
        json!({ "paneId": "1", "text": "valid request" }),
    );
    assert_eq!(recv_json(&mut sock)["result"]["ok"], true);
    assert_eq!(
        *backend.sent_text.lock().unwrap(),
        vec![(1, "valid request".to_string(), true)]
    );
    let _ = sock.close(None);
}

// ---- header-based auth (pre-authed via Authorization: Bearer) ----

#[test]
fn bearer_header_preauth_still_requires_hello_before_other_methods() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server(backend, "tok", ScopeSet::default_read_only());
    let mut sock = connect_with_bearer(handle.port(), "tok");

    // hello still required to establish protocol version / granted scopes.
    send_rpc(&mut sock, 1, "noa.listPanels", json!({}));
    let resp = recv_json(&mut sock);
    assert_eq!(resp["error"]["code"], -32001);

    // hello with no token in params succeeds because the header already authed.
    let resp = hello(&mut sock, 2, PROTOCOL_VERSION, None, &["read"]);
    assert_eq!(resp["result"]["grantedScopes"], json!(["read"]));
    let _ = sock.close(None);
}

// ---- push: subscribe / unsubscribe -> state_changed + output ----

#[test]
fn subscribe_delivers_state_changed_and_unsubscribe_stops_it() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server(backend, "tok", ScopeSet::default_read_only());
    let broadcaster = handle.broadcaster();
    let mut sock = connect_plain(handle.port());
    hello(&mut sock, 1, PROTOCOL_VERSION, Some("tok"), &["read"]);

    send_rpc(
        &mut sock,
        2,
        "noa.subscribe",
        json!({ "events": ["state_changed"] }),
    );
    let resp = recv_json(&mut sock);
    let sub_id = resp["result"]["subscriptionId"]
        .as_str()
        .unwrap()
        .to_string();

    let panel = Panel {
        auto_approve: None,
        window_group_id: WireId(1),
        window_id: WireId(1),
        pane_id: WireId(1),
        name: "shell".into(),
        cwd: "/tmp".into(),
        branch: None,
        process: None,
        busy: false,
        attention: false,
        attachable: true,
        preview: vec![],
        surface_id: None,
        agent: None,
        exit: None,
        parent_pane_id: None,
        label: None,
        spawn: None,
    };
    broadcaster.broadcast_state_changed(vec![panel.clone()]);

    // wait past the connection's 50ms read-timeout poll interval.
    std::thread::sleep(Duration::from_millis(150));
    let notif = recv_notification(&mut sock);
    assert_eq!(notif["method"], "noa.stateChanged");

    send_rpc(
        &mut sock,
        3,
        "noa.unsubscribe",
        json!({ "subscriptionId": sub_id }),
    );
    let resp = recv_json(&mut sock);
    assert_eq!(resp["result"]["ok"], true);

    // The same panel was delivered while subscribed, so a subscription that
    // survived the unsubscribe would push it again.
    broadcaster.broadcast_state_changed(vec![panel]);
    assert_no_notification(&mut sock, 4);
    let _ = sock.close(None);
}

// ---- pane subscriptions: removal notices, field filters, updateSubscription ----

fn test_panel(pane_id: u64) -> Panel {
    Panel {
        auto_approve: None,
        window_group_id: WireId(1),
        window_id: WireId(1),
        pane_id: WireId(pane_id),
        name: "shell".into(),
        cwd: "/tmp".into(),
        branch: None,
        process: None,
        busy: false,
        attention: false,
        attachable: true,
        preview: vec![],
        surface_id: None,
        agent: None,
        exit: None,
        parent_pane_id: None,
        label: None,
        spawn: None,
    }
}

/// Subscribes with `params` and returns the subscription id.
fn subscribe(sock: &mut Sock, id: i64, params: Value) -> String {
    send_rpc(sock, id, "noa.subscribe", params);
    let resp = recv_json(sock);
    resp["result"]["subscriptionId"]
        .as_str()
        .unwrap_or_else(|| panic!("subscribe should succeed, got {resp:?}"))
        .to_string()
}

/// Asserts nothing was pushed by anything enqueued before the call: the next
/// two frames are the responses to two `listPanels` probes. One probe is not
/// enough, because the server may have drained the queue just before the
/// enqueue and then answer the probe first. After writing that first
/// response it drains the queue again before it reads the second probe, so
/// a pending notification would arrive between the two responses.
fn assert_no_notification(sock: &mut Sock, probe_id: i64) {
    for _ in 0..2 {
        send_rpc(sock, probe_id, "noa.listPanels", json!({}));
        let resp = recv_json(sock);
        assert_eq!(
            resp["id"], probe_id,
            "expected the probe response, got {resp:?}"
        );
    }
}

fn state_changed_pane_ids(notif: &Value) -> Vec<String> {
    assert_eq!(notif["method"], "noa.stateChanged", "got {notif:?}");
    notif["params"]["panels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["paneId"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn a_removal_only_delta_reaches_a_subscriber_over_the_wire() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server(backend, "tok", ScopeSet::default_read_only());
    let broadcaster = handle.broadcaster();
    let mut sock = connect_plain(handle.port());
    hello(&mut sock, 1, PROTOCOL_VERSION, Some("tok"), &["read"]);
    subscribe(&mut sock, 2, json!({ "events": ["state_changed"] }));

    broadcaster.broadcast_state_delta(vec![], vec![1]);
    let notif = recv_notification(&mut sock);
    assert_eq!(notif["method"], "noa.stateChanged");
    assert_eq!(
        notif["params"],
        json!({ "panels": [], "removedPaneIds": ["1"] })
    );
    let _ = sock.close(None);
}

#[test]
fn subscribe_with_an_unknown_field_is_invalid_params_and_creates_no_subscription() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server(backend, "tok", ScopeSet::default_read_only());
    let broadcaster = handle.broadcaster();
    let mut sock = connect_plain(handle.port());
    hello(&mut sock, 1, PROTOCOL_VERSION, Some("tok"), &["read"]);

    send_rpc(
        &mut sock,
        2,
        "noa.subscribe",
        json!({ "events": ["state_changed"], "fields": ["agnt"] }),
    );
    let resp = recv_json(&mut sock);
    assert_eq!(resp["error"]["code"], -32602);

    assert!(!broadcaster.has_state_changed_subscribers());
    broadcaster.broadcast_state_changed(vec![test_panel(1)]);
    assert_no_notification(&mut sock, 3);
    let _ = sock.close(None);
}

#[test]
fn subscribe_with_a_non_string_field_is_invalid_params_and_creates_no_subscription() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server(backend, "tok", ScopeSet::default_read_only());
    let broadcaster = handle.broadcaster();
    let mut sock = connect_plain(handle.port());
    hello(&mut sock, 1, PROTOCOL_VERSION, Some("tok"), &["read"]);

    // serde's map form of the `agent` variant.
    send_rpc(
        &mut sock,
        2,
        "noa.subscribe",
        json!({ "events": ["state_changed"], "fields": [{ "agent": null }] }),
    );
    let resp = recv_json(&mut sock);
    assert_eq!(resp["error"]["code"], -32602, "got {resp:?}");

    assert!(!broadcaster.has_state_changed_subscribers());
    broadcaster.broadcast_state_changed(vec![test_panel(1)]);
    assert_no_notification(&mut sock, 3);
    let _ = sock.close(None);
}

#[test]
fn update_subscription_with_a_non_string_field_is_invalid_params_and_keeps_the_filter() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server(backend, "tok", ScopeSet::default_read_only());
    let broadcaster = handle.broadcaster();
    let mut sock = connect_plain(handle.port());
    hello(&mut sock, 1, PROTOCOL_VERSION, Some("tok"), &["read"]);
    let sub_id = subscribe(
        &mut sock,
        2,
        json!({ "events": ["state_changed"], "fields": ["preview"] }),
    );

    send_rpc(
        &mut sock,
        3,
        "noa.updateSubscription",
        json!({ "subscriptionId": sub_id, "fields": [{ "agent": null }] }),
    );
    let resp = recv_json(&mut sock);
    assert_eq!(resp["error"]["code"], -32602, "got {resp:?}");

    // Still `fields: ["preview"]`: an accepted `{"agent": null}` would have
    // turned it into `["agent"]` and delivered pane 2 instead.
    broadcaster.broadcast_state_delta(
        vec![
            ChangedPanel {
                panel: test_panel(1),
                fields: FieldMask::from_fields(&[PanelField::Preview]),
            },
            ChangedPanel {
                panel: test_panel(2),
                fields: FieldMask::from_fields(&[PanelField::Agent]),
            },
        ],
        vec![],
    );
    assert_eq!(
        state_changed_pane_ids(&recv_notification(&mut sock)),
        vec!["1"]
    );
    let _ = sock.close(None);
}

#[test]
fn update_subscription_returns_ok_and_the_next_broadcast_uses_the_new_filter() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server(backend, "tok", ScopeSet::default_read_only());
    let broadcaster = handle.broadcaster();
    let mut sock = connect_plain(handle.port());
    hello(&mut sock, 1, PROTOCOL_VERSION, Some("tok"), &["read"]);
    let sub_id = subscribe(
        &mut sock,
        2,
        json!({ "events": ["state_changed"], "paneIds": ["1"] }),
    );

    send_rpc(
        &mut sock,
        3,
        "noa.updateSubscription",
        json!({ "subscriptionId": sub_id, "paneIds": ["2"] }),
    );
    let resp = recv_json(&mut sock);
    assert_eq!(resp["result"], json!({ "ok": true }), "got {resp:?}");

    // Pane 1 left the scope and pane 2 entered it: the first frame is the
    // pane-2 notification, not a pane-1 one.
    broadcaster.broadcast_state_changed(vec![test_panel(1)]);
    broadcaster.broadcast_state_changed(vec![test_panel(1), test_panel(2)]);
    assert_eq!(
        state_changed_pane_ids(&recv_notification(&mut sock)),
        vec!["2"]
    );

    // One delta: pane 1 changed only `preview`, pane 2 changed `agent`.
    let delta = || {
        vec![
            ChangedPanel {
                panel: test_panel(1),
                fields: FieldMask::from_fields(&[PanelField::Preview]),
            },
            ChangedPanel {
                panel: test_panel(2),
                fields: FieldMask::from_fields(&[PanelField::Agent]),
            },
        ]
    };

    // `paneIds: null` clears the scope and `fields: ["agent"]` narrows the
    // changes: pane 1's preview-only change is filtered out. A server that
    // ignored the `fields` update would deliver both panes.
    send_rpc(
        &mut sock,
        4,
        "noa.updateSubscription",
        json!({ "subscriptionId": sub_id, "paneIds": null, "fields": ["agent"] }),
    );
    assert_eq!(recv_json(&mut sock)["result"]["ok"], true);
    broadcaster.broadcast_state_delta(delta(), vec![]);
    assert_eq!(
        state_changed_pane_ids(&recv_notification(&mut sock)),
        vec!["2"]
    );

    // `fields: null` clears the field filter: the same delta delivers both.
    send_rpc(
        &mut sock,
        5,
        "noa.updateSubscription",
        json!({ "subscriptionId": sub_id, "fields": null }),
    );
    assert_eq!(recv_json(&mut sock)["result"]["ok"], true);
    broadcaster.broadcast_state_delta(delta(), vec![]);
    assert_eq!(
        state_changed_pane_ids(&recv_notification(&mut sock)),
        vec!["1", "2"]
    );
    let _ = sock.close(None);
}

#[test]
fn update_subscription_with_an_unknown_id_is_invalid_params() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server(backend, "tok", ScopeSet::default_read_only());
    let mut sock = connect_plain(handle.port());
    hello(&mut sock, 1, PROTOCOL_VERSION, Some("tok"), &["read"]);

    send_rpc(
        &mut sock,
        2,
        "noa.updateSubscription",
        json!({ "subscriptionId": "99" }),
    );
    let resp = recv_json(&mut sock);
    assert_eq!(resp["error"]["code"], -32602);
    assert_eq!(resp["error"]["message"], "unknown subscription");
    let _ = sock.close(None);
}

#[test]
fn update_subscription_with_another_connections_id_is_invalid_params_and_leaves_it_working() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server(backend, "tok", ScopeSet::default_read_only());
    let broadcaster = handle.broadcaster();
    let mut owner = connect_plain(handle.port());
    hello(&mut owner, 1, PROTOCOL_VERSION, Some("tok"), &["read"]);
    let sub_id = subscribe(
        &mut owner,
        2,
        json!({ "events": ["state_changed"], "paneIds": ["1"] }),
    );

    let mut other = connect_plain(handle.port());
    hello(&mut other, 1, PROTOCOL_VERSION, Some("tok"), &["read"]);
    send_rpc(
        &mut other,
        2,
        "noa.updateSubscription",
        json!({ "subscriptionId": sub_id, "paneIds": ["2"] }),
    );
    let resp = recv_json(&mut other);
    assert_eq!(resp["error"]["code"], -32602);
    assert_eq!(resp["error"]["message"], "unknown subscription");

    // The owner's filter is still `paneIds: ["1"]`.
    broadcaster.broadcast_state_changed(vec![test_panel(2)]);
    broadcaster.broadcast_state_changed(vec![test_panel(1), test_panel(2)]);
    assert_eq!(
        state_changed_pane_ids(&recv_notification(&mut owner)),
        vec!["1"]
    );
    let _ = owner.close(None);
    let _ = other.close(None);
}

#[test]
fn update_subscription_with_too_many_pane_ids_is_invalid_params_and_keeps_the_filter() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server(backend, "tok", ScopeSet::default_read_only());
    let broadcaster = handle.broadcaster();
    let mut sock = connect_plain(handle.port());
    hello(&mut sock, 1, PROTOCOL_VERSION, Some("tok"), &["read"]);
    let sub_id = subscribe(
        &mut sock,
        2,
        json!({ "events": ["state_changed"], "paneIds": ["1"] }),
    );

    let pane_ids: Vec<String> = (0..1025).map(|id| id.to_string()).collect();
    send_rpc(
        &mut sock,
        3,
        "noa.updateSubscription",
        json!({ "subscriptionId": sub_id, "paneIds": pane_ids }),
    );
    assert_eq!(recv_json(&mut sock)["error"]["code"], -32602);

    broadcaster.broadcast_state_changed(vec![test_panel(2)]);
    broadcaster.broadcast_state_changed(vec![test_panel(1), test_panel(2)]);
    assert_eq!(
        state_changed_pane_ids(&recv_notification(&mut sock)),
        vec!["1"]
    );
    let _ = sock.close(None);
}

#[test]
fn update_subscription_with_null_events_is_invalid_params() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server(backend, "tok", ScopeSet::default_read_only());
    let broadcaster = handle.broadcaster();
    let mut sock = connect_plain(handle.port());
    hello(&mut sock, 1, PROTOCOL_VERSION, Some("tok"), &["read"]);
    let sub_id = subscribe(&mut sock, 2, json!({ "events": ["state_changed"] }));

    send_rpc(
        &mut sock,
        3,
        "noa.updateSubscription",
        json!({ "subscriptionId": sub_id, "events": null }),
    );
    assert_eq!(recv_json(&mut sock)["error"]["code"], -32602);
    assert!(broadcaster.has_state_changed_subscribers());
    let _ = sock.close(None);
}

/// A valid `events` update reaches the broadcaster: an `output` subscription
/// updated to `events: []` stops receiving output, and `events: ["output"]`
/// brings it back under the same id.
#[test]
fn update_subscription_events_stop_and_resume_output() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server(backend, "tok", ScopeSet::default_read_only());
    let broadcaster = handle.broadcaster();
    let mut sock = connect_plain(handle.port());
    hello(&mut sock, 1, PROTOCOL_VERSION, Some("tok"), &["read"]);
    let sub_id = subscribe(&mut sock, 2, json!({ "events": ["output"] }));

    send_rpc(
        &mut sock,
        3,
        "noa.updateSubscription",
        json!({ "subscriptionId": sub_id, "events": [] }),
    );
    let resp = recv_json(&mut sock);
    assert_eq!(resp["result"], json!({ "ok": true }), "got {resp:?}");
    broadcaster.broadcast_output(1, 0, vec![]);
    assert_no_notification(&mut sock, 4);

    send_rpc(
        &mut sock,
        5,
        "noa.updateSubscription",
        json!({ "subscriptionId": sub_id, "events": ["output"] }),
    );
    let resp = recv_json(&mut sock);
    assert_eq!(resp["result"], json!({ "ok": true }), "got {resp:?}");
    broadcaster.broadcast_output(1, 0, vec![]);
    let notif = recv_notification(&mut sock);
    assert_eq!(notif["method"], "noa.output", "got {notif:?}");
    assert_eq!(notif["params"]["paneId"], "1");
    let _ = sock.close(None);
}

#[test]
fn repeated_removed_ids_reach_the_wire_once_in_first_occurrence_order() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server(backend, "tok", ScopeSet::default_read_only());
    let broadcaster = handle.broadcaster();
    let mut sock = connect_plain(handle.port());
    hello(&mut sock, 1, PROTOCOL_VERSION, Some("tok"), &["read"]);
    subscribe(&mut sock, 2, json!({ "events": ["state_changed"] }));

    broadcaster.broadcast_state_delta(vec![], vec![13, 14, 13]);
    let notif = recv_notification(&mut sock);
    assert_eq!(notif["method"], "noa.stateChanged");
    assert_eq!(
        notif["params"],
        json!({ "panels": [], "removedPaneIds": ["13", "14"] })
    );
    let _ = sock.close(None);
}

/// `noa.subscribe` predates `noa.updateSubscription` and parses as it always
/// has (FR-19): serde's map form of an event kind still subscribes.
#[test]
fn subscribe_with_a_map_form_event_subscribes_to_output_as_before() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server(backend, "tok", ScopeSet::default_read_only());
    let broadcaster = handle.broadcaster();
    let mut sock = connect_plain(handle.port());
    hello(&mut sock, 1, PROTOCOL_VERSION, Some("tok"), &["read"]);

    // serde's map form of the `output` variant.
    subscribe(&mut sock, 2, json!({ "events": [{ "output": null }] }));

    assert!(broadcaster.has_output_subscribers());
    assert!(!broadcaster.has_state_changed_subscribers());
    broadcaster.broadcast_output(1, 0, vec![]);
    let notif = recv_notification(&mut sock);
    assert_eq!(notif["method"], "noa.output", "got {notif:?}");
    assert_eq!(notif["params"]["paneId"], "1");
    let _ = sock.close(None);
}

#[test]
fn update_subscription_with_a_map_form_event_is_invalid_params_and_keeps_the_events() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server(backend, "tok", ScopeSet::default_read_only());
    let broadcaster = handle.broadcaster();
    let mut sock = connect_plain(handle.port());
    hello(&mut sock, 1, PROTOCOL_VERSION, Some("tok"), &["read"]);
    let sub_id = subscribe(&mut sock, 2, json!({ "events": ["state_changed"] }));

    send_rpc(
        &mut sock,
        3,
        "noa.updateSubscription",
        json!({ "subscriptionId": sub_id, "events": [{ "output": null }] }),
    );
    let resp = recv_json(&mut sock);
    assert_eq!(resp["error"]["code"], -32602, "got {resp:?}");

    // Still `state_changed` only: an accepted `{"output": null}` would have
    // swapped it for `output`.
    assert!(broadcaster.has_state_changed_subscribers());
    assert!(!broadcaster.has_output_subscribers());
    broadcaster.broadcast_output(1, 0, vec![]);
    broadcaster.broadcast_state_changed(vec![test_panel(1)]);
    assert_eq!(
        state_changed_pane_ids(&recv_notification(&mut sock)),
        vec!["1"]
    );
    let _ = sock.close(None);
}

/// `noa.subscribe` binds a by-position array as it always has (FR-19).
#[test]
fn subscribe_with_params_by_position_subscribes_as_before() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server(backend, "tok", ScopeSet::default_read_only());
    let broadcaster = handle.broadcaster();
    let mut sock = connect_plain(handle.port());
    hello(&mut sock, 1, PROTOCOL_VERSION, Some("tok"), &["read"]);

    subscribe(&mut sock, 2, json!([["state_changed"]]));

    assert!(broadcaster.has_state_changed_subscribers());
    broadcaster.broadcast_state_changed(vec![test_panel(1)]);
    assert_eq!(
        state_changed_pane_ids(&recv_notification(&mut sock)),
        vec!["1"]
    );
    let _ = sock.close(None);
}

/// By position `noa.subscribe` binds `[events, paneIds, fields]`: the new
/// `fields` is an optional third element, with field-name strings only, as
/// by name.
#[test]
fn subscribe_by_position_takes_fields_as_an_optional_third_element() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server(backend, "tok", ScopeSet::default_read_only());
    let broadcaster = handle.broadcaster();
    let mut sock = connect_plain(handle.port());
    hello(&mut sock, 1, PROTOCOL_VERSION, Some("tok"), &["read"]);

    send_rpc(
        &mut sock,
        2,
        "noa.subscribe",
        json!([["state_changed"], null, [{ "agent": null }]]),
    );
    let resp = recv_json(&mut sock);
    assert_eq!(resp["error"]["code"], -32602, "got {resp:?}");
    assert!(!broadcaster.has_state_changed_subscribers());

    subscribe(&mut sock, 3, json!([["state_changed"], null, ["agent"]]));
    // Pane 1 changed only `preview`, which the `agent` filter drops.
    broadcaster.broadcast_state_delta(
        vec![
            ChangedPanel {
                panel: test_panel(1),
                fields: FieldMask::from_fields(&[PanelField::Preview]),
            },
            ChangedPanel {
                panel: test_panel(2),
                fields: FieldMask::from_fields(&[PanelField::Agent]),
            },
        ],
        vec![],
    );
    assert_eq!(
        state_changed_pane_ids(&recv_notification(&mut sock)),
        vec!["2"]
    );
    let _ = sock.close(None);
}

#[test]
fn update_subscription_with_params_by_position_is_invalid_params_and_keeps_the_subscription() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server(backend, "tok", ScopeSet::default_read_only());
    let broadcaster = handle.broadcaster();
    let mut sock = connect_plain(handle.port());
    hello(&mut sock, 1, PROTOCOL_VERSION, Some("tok"), &["read"]);
    let sub_id = subscribe(&mut sock, 2, json!({ "events": ["output"] }));

    // By position this binds to `subscriptionId`, `events: []`,
    // `paneIds: null`, `fields: null` and would stop the output subscription.
    send_rpc(
        &mut sock,
        3,
        "noa.updateSubscription",
        json!([sub_id, [], null, null]),
    );
    let resp = recv_json(&mut sock);
    assert_eq!(resp["error"]["code"], -32602, "got {resp:?}");

    assert!(broadcaster.has_output_subscribers());
    broadcaster.broadcast_output(1, 0, vec![]);
    let notif = recv_notification(&mut sock);
    assert_eq!(notif["method"], "noa.output", "got {notif:?}");
    assert_eq!(notif["params"]["paneId"], "1");
    let _ = sock.close(None);
}

/// `noa.unsubscribe` binds a by-position array as it always has (FR-19).
#[test]
fn unsubscribe_with_params_by_position_removes_the_subscription_as_before() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server(backend, "tok", ScopeSet::default_read_only());
    let broadcaster = handle.broadcaster();
    let mut sock = connect_plain(handle.port());
    hello(&mut sock, 1, PROTOCOL_VERSION, Some("tok"), &["read"]);
    let sub_id = subscribe(&mut sock, 2, json!({ "events": ["state_changed"] }));

    send_rpc(&mut sock, 3, "noa.unsubscribe", json!([sub_id]));
    let resp = recv_json(&mut sock);
    assert_eq!(resp["result"], json!({ "ok": true }), "got {resp:?}");

    // `{ ok:true }` is the answer for any id, so check that it was removed.
    assert!(!broadcaster.has_state_changed_subscribers());
    broadcaster.broadcast_state_changed(vec![test_panel(1)]);
    assert_no_notification(&mut sock, 4);
    let _ = sock.close(None);
}

/// A response without its `id`, to compare the answers to two requests.
fn without_id(mut resp: Value) -> Value {
    resp.as_object_mut()
        .expect("a response is a JSON object")
        .remove("id");
    resp
}

/// Only `noa.updateSubscription`, which is new, rejects `params` given by
/// position (AC-3). Every method that predates it answers a by-position array
/// as it always has: bound to its params in field order, so a v3 client that
/// sends one gets the answer it would get by name, or -32602 for
/// `noa.newTab` / `noa.split`, which never took one.
#[test]
fn only_update_subscription_rejects_params_by_position() {
    let backend = Arc::new(MockBackend::default());
    backend.text.lock().unwrap().insert(1, "hello".to_string());
    backend.grid_rows.lock().unwrap().insert(
        1,
        vec![Row {
            row: 0,
            spans: vec![],
        }],
    );
    let scopes = ["read", "control", "input", "attach"];
    let handle = start_test_server(backend.clone(), "tok", ScopeSet::from_strings(scopes));

    // `noa.hello` by position authenticates, with the same answer as by name.
    let mut by_name = connect_plain(handle.port());
    let expected = hello(&mut by_name, 1, PROTOCOL_VERSION, Some("tok"), &scopes);
    assert_eq!(expected["result"]["grantedScopes"], json!(scopes));
    let _ = by_name.close(None);
    let mut sock = connect_plain(handle.port());
    send_rpc(
        &mut sock,
        1,
        "noa.hello",
        json!([PROTOCOL_VERSION, "tok", scopes]),
    );
    assert_eq!(recv_json(&mut sock), expected);

    // Each call by position gets the answer of the same call by name, so
    // both reached the handler with the same params.
    let calls = [
        (
            "noa.getText",
            json!(["1", "screen"]),
            json!({ "paneId": "1", "source": "screen" }),
        ),
        (
            "noa.getGrid",
            json!(["1", 0, 10]),
            json!({ "paneId": "1", "startRow": 0, "rowCount": 10 }),
        ),
        (
            "noa.sendText",
            json!(["1", "x"]),
            json!({ "paneId": "1", "text": "x" }),
        ),
        ("noa.focusPane", json!(["1"]), json!({ "paneId": "1" })),
    ];
    for (id, (method, by_position, by_name)) in (2..).step_by(2).zip(calls) {
        send_rpc(&mut sock, id, method, by_name);
        let expected = without_id(recv_json(&mut sock));
        assert_ne!(
            expected["error"]["code"], -32602,
            "{method} by name must be valid for the comparison to mean anything"
        );
        send_rpc(&mut sock, id + 1, method, by_position);
        assert_eq!(
            without_id(recv_json(&mut sock)),
            expected,
            "{method} by position"
        );
    }
    assert_eq!(backend.requested_max_bytes.lock().unwrap().len(), 2);
    assert_eq!(backend.sent_text.lock().unwrap().len(), 2);
    assert_eq!(*backend.focused.lock().unwrap(), vec![1, 1]);

    // `noa.closePane` by position targets a different open pane than the call
    // by name, so a no-op that only answers success is caught: the pane must
    // be newly added to the backend's closed set.
    send_rpc(&mut sock, 12, "noa.closePane", json!({ "paneId": "2" }));
    let by_name = without_id(recv_json(&mut sock));
    assert_eq!(by_name["result"], json!({ "ok": true }), "got {by_name:?}");
    assert_eq!(
        *backend.closed_panes.lock().unwrap(),
        std::collections::HashSet::from([2])
    );
    send_rpc(&mut sock, 13, "noa.closePane", json!(["3"]));
    assert_eq!(
        without_id(recv_json(&mut sock)),
        by_name,
        "closePane by position"
    );
    assert_eq!(
        *backend.closed_panes.lock().unwrap(),
        std::collections::HashSet::from([2, 3])
    );

    // `noa.attach`, `noa.resizePane` and `noa.detach` hold a lease between
    // calls, so each form runs the whole cycle: attach, resize under the
    // lease, detach. A second attach succeeding shows the first detach
    // released the lease, and the backend sees the resize arguments in
    // (cols, rows) order from both forms.
    let cycles = [
        (
            json!({ "paneId": "1" }),
            json!({ "paneId": "1", "cols": 80, "rows": 24 }),
            json!({ "paneId": "1" }),
        ),
        (json!(["1"]), json!(["1", 80, 24]), json!(["1"])),
    ];
    for (id, (attach, resize, detach)) in (20..).step_by(3).zip(cycles) {
        send_rpc(&mut sock, id, "noa.attach", attach.clone());
        let resp = recv_json(&mut sock);
        assert!(
            resp["result"]["attachToken"].is_string(),
            "{attach}: {resp:?}"
        );
        send_rpc(&mut sock, id + 1, "noa.resizePane", resize.clone());
        let resp = recv_json(&mut sock);
        assert_eq!(resp["result"], json!({ "ok": true }), "{resize}: {resp:?}");
        send_rpc(&mut sock, id + 2, "noa.detach", detach.clone());
        let resp = recv_json(&mut sock);
        assert_eq!(resp["result"], json!({ "ok": true }), "{detach}: {resp:?}");
        // The lease is free again right after this form's detach: attaching
        // pane 1 on the same open connection succeeds.
        send_rpc(&mut sock, id + 100, "noa.attach", json!({ "paneId": "1" }));
        let resp = recv_json(&mut sock);
        assert!(
            resp["result"]["attachToken"].is_string(),
            "attach after {detach}: {resp:?}"
        );
        send_rpc(&mut sock, id + 101, "noa.detach", json!({ "paneId": "1" }));
        let resp = recv_json(&mut sock);
        assert_eq!(resp["result"], json!({ "ok": true }), "{resp:?}");
    }
    assert_eq!(
        *backend.resized.lock().unwrap(),
        vec![(1, 80, 24), (1, 80, 24)]
    );

    // `noa.newTab` and `noa.split` flatten their spawn params, and a struct
    // with a flattened field never deserialized from an array: still -32602.
    for (id, (method, params)) in (30..).zip([
        ("noa.newTab", json!([])),
        ("noa.split", json!(["1", "horizontal"])),
    ]) {
        send_rpc(&mut sock, id, method, params);
        let resp = recv_json(&mut sock);
        assert_eq!(resp["error"]["code"], -32602, "{method}: got {resp:?}");
    }

    // `noa.subscribe` and `noa.unsubscribe` bind by position too (what they
    // then deliver is pinned by the `*_by_position_*_as_before` tests), and
    // `noa.updateSubscription` takes its params by name only.
    let sub_id = subscribe(&mut sock, 40, json!([["state_changed"]]));
    send_rpc(
        &mut sock,
        41,
        "noa.updateSubscription",
        json!([&sub_id, [], null, null]),
    );
    let resp = recv_json(&mut sock);
    assert_eq!(resp["error"]["code"], -32602, "got {resp:?}");
    send_rpc(&mut sock, 42, "noa.unsubscribe", json!([&sub_id]));
    let resp = recv_json(&mut sock);
    assert_eq!(resp["result"], json!({ "ok": true }), "got {resp:?}");
    let _ = sock.close(None);
}

#[test]
fn update_subscription_without_read_scope_is_32003() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server(backend, "tok", ScopeSet::from_strings(["read", "control"]));
    let mut sock = connect_plain(handle.port());
    let resp = hello(&mut sock, 1, PROTOCOL_VERSION, Some("tok"), &["control"]);
    assert_eq!(resp["result"]["grantedScopes"], json!(["control"]));

    send_rpc(
        &mut sock,
        2,
        "noa.updateSubscription",
        json!({ "subscriptionId": "1" }),
    );
    assert_eq!(recv_json(&mut sock)["error"]["code"], -32003);
    let _ = sock.close(None);
}

// ---- R-2: per-connection subscription cap ----

#[test]
fn subscribe_beyond_the_per_connection_cap_returns_32005_and_unsubscribing_frees_a_slot() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server(backend, "tok", ScopeSet::default_read_only());
    let mut sock = connect_plain(handle.port());
    hello(&mut sock, 1, PROTOCOL_VERSION, Some("tok"), &["read"]);

    let mut sub_ids = Vec::new();
    for i in 0..16 {
        send_rpc(
            &mut sock,
            2 + i,
            "noa.subscribe",
            json!({ "events": ["state_changed"] }),
        );
        let resp = recv_json(&mut sock);
        let sub_id = resp["result"]["subscriptionId"]
            .as_str()
            .unwrap_or_else(|| panic!("subscription {i} of 16 should succeed, got {resp:?}"))
            .to_string();
        sub_ids.push(sub_id);
    }

    // The 17th subscription on the same connection is rejected — the
    // connection itself stays open (a subsequent request still round-trips).
    send_rpc(
        &mut sock,
        100,
        "noa.subscribe",
        json!({ "events": ["state_changed"] }),
    );
    let resp = recv_json(&mut sock);
    assert_eq!(resp["error"]["code"], -32005);
    assert_eq!(resp["error"]["message"], "subscription limit exceeded");

    send_rpc(&mut sock, 101, "noa.listPanels", json!({}));
    let resp = recv_json(&mut sock);
    assert!(
        resp.get("result").is_some(),
        "the connection must still be usable after a rejected subscribe"
    );

    // Unsubscribing one of the 16 frees a slot for a new subscription.
    send_rpc(
        &mut sock,
        102,
        "noa.unsubscribe",
        json!({ "subscriptionId": sub_ids[0] }),
    );
    let resp = recv_json(&mut sock);
    assert_eq!(resp["result"]["ok"], true);

    send_rpc(
        &mut sock,
        103,
        "noa.subscribe",
        json!({ "events": ["state_changed"] }),
    );
    let resp = recv_json(&mut sock);
    assert!(
        resp["result"]["subscriptionId"].is_string(),
        "a freed slot allows a new subscription"
    );

    let _ = sock.close(None);
}

// ---- one Broadcaster survives a server restart (config-reload) ----

#[test]
fn broadcaster_survives_a_server_restart_and_leaves_no_stale_connections() {
    let broadcaster = Broadcaster::new();

    let backend_a = Arc::new(MockBackend::default());
    let handle_a = start_test_server_with_broadcaster(
        backend_a,
        "tok",
        ScopeSet::default_read_only(),
        broadcaster.clone(),
    );
    let mut sock_a = connect_plain(handle_a.port());
    hello(&mut sock_a, 1, PROTOCOL_VERSION, Some("tok"), &["read"]);
    send_rpc(
        &mut sock_a,
        2,
        "noa.subscribe",
        json!({ "events": ["output"] }),
    );
    let resp = recv_json(&mut sock_a);
    assert!(resp.get("result").is_some());
    assert_eq!(broadcaster.connection_count(), 1);

    // Simulate `restart_ipc_server`: drop the old server (closes its
    // listener + connections) and start a fresh one bound to a new
    // ephemeral port, reusing the *same* broadcaster (the fix under test).
    drop(handle_a);
    let _ = sock_a.close(None);

    let backend_b = Arc::new(MockBackend::default());
    let handle_b = start_test_server_with_broadcaster(
        backend_b,
        "tok",
        ScopeSet::default_read_only(),
        broadcaster.clone(),
    );
    let mut sock_b = connect_plain(handle_b.port());
    hello(&mut sock_b, 1, PROTOCOL_VERSION, Some("tok"), &["read"]);
    send_rpc(
        &mut sock_b,
        2,
        "noa.subscribe",
        json!({ "events": ["output"] }),
    );
    let resp = recv_json(&mut sock_b);
    assert!(resp.get("result").is_some());

    // The old connection from server A must have unregistered itself by
    // now (its thread self-terminates once the listener/socket is torn
    // down), leaving exactly the one live connection from server B.
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while broadcaster.connection_count() > 1 && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        broadcaster.connection_count(),
        1,
        "no stale connection entries from the old server"
    );

    // A broadcast on the shared broadcaster reaches the new server's
    // subscriber — this is the actual bug: pre-restart panes push into the
    // same broadcaster the new server's connections are registered on.
    broadcaster.broadcast_output(7, 0, vec![]);
    std::thread::sleep(Duration::from_millis(150));
    let notif = recv_notification(&mut sock_b);
    assert_eq!(notif["method"], "noa.output");
    assert_eq!(notif["params"]["paneId"], "7");
    assert_eq!(notif["params"]["coordinateGeneration"], 0);

    let _ = sock_b.close(None);
}

/// An authenticated connection waiting for notifications is closed by the
/// server going away (a config-reload restart), not left open until its
/// client next writes.
#[test]
fn stopping_the_server_closes_an_idle_subscribed_connection() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server(backend, "tok", ScopeSet::default_read_only());
    let mut sock = connect_plain(handle.port());
    hello(&mut sock, 1, PROTOCOL_VERSION, Some("tok"), &["read"]);
    send_rpc(
        &mut sock,
        2,
        "noa.subscribe",
        json!({ "events": ["state_changed"] }),
    );
    assert!(recv_json(&mut sock).get("result").is_some());
    // Long enough for the connection thread to be waiting, not reading.
    std::thread::sleep(Duration::from_millis(200));

    let stopped = std::time::Instant::now();
    drop(handle);
    assert_connection_closed(&mut sock);
    assert!(
        stopped.elapsed() < Duration::from_millis(500),
        "closed after {:?}",
        stopped.elapsed()
    );
}

#[test]
fn a_subscription_made_after_a_rest_delivers_each_time() {
    let broadcaster = Broadcaster::new();
    let handle = start_test_server_with_broadcaster(
        Arc::new(MockBackend::default()),
        "tok",
        ScopeSet::default_read_only(),
        broadcaster.clone(),
    );
    let mut sock = connect_plain(handle.port());
    hello(&mut sock, 1, PROTOCOL_VERSION, Some("tok"), &["read"]);

    for pane in [7, 8] {
        let id = subscribe(&mut sock, 2, json!({ "events": ["output"] }));
        for _ in 0..2 {
            broadcaster.broadcast_output(pane, 0, vec![]);
            let notification = recv_notification(&mut sock);
            assert_eq!(notification["method"], "noa.output");
            assert_eq!(notification["params"]["paneId"], pane.to_string());
        }
        send_rpc(
            &mut sock,
            3,
            "noa.unsubscribe",
            json!({ "subscriptionId": id }),
        );
        assert_eq!(recv_json(&mut sock)["id"], 3);
    }
}

// ---- F-3: bounded WS message size ----

#[test]
fn f3_oversized_message_closes_the_connection() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server(backend, "tok", ScopeSet::default_read_only());
    let mut sock = connect_plain(handle.port());
    hello(&mut sock, 1, PROTOCOL_VERSION, Some("tok"), &["read"]);

    // Over the server's 1 MiB max_message_size (F-3): the connection must be
    // torn down rather than the server accepting an unbounded payload.
    let oversized = "x".repeat(2 * 1024 * 1024);
    let req = json!({ "jsonrpc": "2.0", "id": 2, "method": "noa.sendText", "params": { "paneId": "1", "text": oversized } });
    let _ = sock.send(Message::Text(req.to_string()));

    let result = loop {
        match sock.read() {
            Ok(Message::Text(_)) => continue,
            Ok(Message::Ping(_)) | Ok(Message::Pong(_)) => continue,
            other => break other,
        }
    };
    // REL-04: the teardown starts with a 1009 Message Too Big close, so the
    // client can say why it lost the connection.
    match result {
        Ok(Message::Close(Some(frame))) => {
            assert_eq!(frame.code, CloseCode::Size);
            assert_eq!(frame.reason, noa_ipc::MESSAGE_TOO_BIG_REASON);
        }
        other => panic!("oversized message should close with 1009, got {other:?}"),
    }
}

// ---- sendText paste param: omitted/true means the existing bracketed-paste
// path, false is raw injection. Extra unknown fields stay ignored (F-1). ----

#[test]
fn send_text_paste_param_reaches_backend() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server(
        backend.clone(),
        "tok",
        ScopeSet::from_strings(["read", "control", "input"]),
    );
    let mut sock = connect_plain(handle.port());
    hello(
        &mut sock,
        1,
        PROTOCOL_VERSION,
        Some("tok"),
        &["read", "control", "input"],
    );

    send_rpc(
        &mut sock,
        2,
        "noa.sendText",
        json!({ "paneId": "1", "text": "hi", "paste": false }),
    );
    let resp = recv_json(&mut sock);
    assert_eq!(resp["result"]["ok"], json!(true));

    send_rpc(
        &mut sock,
        3,
        "noa.sendText",
        json!({ "paneId": "1", "text": "ho" }),
    );
    let resp = recv_json(&mut sock);
    assert_eq!(resp["result"]["ok"], json!(true));

    send_rpc(
        &mut sock,
        4,
        "noa.sendText",
        json!({ "paneId": "1", "text": "he", "paste": true, "unexpectedField": 1 }),
    );
    let resp = recv_json(&mut sock);
    assert_eq!(resp["result"]["ok"], json!(true));

    let sent = backend.sent_text.lock().unwrap();
    assert_eq!(
        *sent,
        vec![
            (1, "hi".to_string(), false),
            (1, "ho".to_string(), true),
            (1, "he".to_string(), true)
        ]
    );
    let _ = sock.close(None);
}

// ---- fix-pass-5 R-1: getText maxBytes is clamped server-side before the
// backend call (NFR-4: no unbounded scrollback walk under the terminal lock
// just because an authenticated client asked for a huge maxBytes) ----

#[test]
fn fix5_r1_get_text_max_bytes_is_clamped_before_backend_call() {
    let backend = Arc::new(MockBackend::default());
    backend.text.lock().unwrap().insert(1, "x".repeat(10));
    let handle = start_test_server(backend.clone(), "tok", ScopeSet::default_read_only());
    let mut sock = connect_plain(handle.port());
    hello(&mut sock, 1, PROTOCOL_VERSION, Some("tok"), &["read"]);

    send_rpc(
        &mut sock,
        2,
        "noa.getText",
        json!({ "paneId": "1", "source": "screen", "maxBytes": 50 * 1024 * 1024 }),
    );
    let resp = recv_json(&mut sock);
    assert!(
        resp.get("result").is_some(),
        "clamped request still succeeds: {resp:?}"
    );

    let seen = backend.requested_max_bytes.lock().unwrap().clone();
    assert_eq!(
        seen,
        vec![noa_ipc::protocol::MAX_TEXT_MAX_BYTES],
        "backend must only ever see the clamped cap"
    );
    let _ = sock.close(None);
}

#[test]
fn fix5_r1_get_text_max_bytes_under_cap_passes_through_unclamped() {
    let backend = Arc::new(MockBackend::default());
    backend.text.lock().unwrap().insert(1, "x".repeat(10));
    let handle = start_test_server(backend.clone(), "tok", ScopeSet::default_read_only());
    let mut sock = connect_plain(handle.port());
    hello(&mut sock, 1, PROTOCOL_VERSION, Some("tok"), &["read"]);

    send_rpc(
        &mut sock,
        2,
        "noa.getText",
        json!({ "paneId": "1", "source": "screen", "maxBytes": 100 }),
    );
    let resp = recv_json(&mut sock);
    assert!(resp.get("result").is_some());

    let seen = backend.requested_max_bytes.lock().unwrap().clone();
    assert_eq!(
        seen,
        vec![100],
        "a request already under the cap is passed through unmodified"
    );
    let _ = sock.close(None);
}

// ---- fix-pass-5 R-3: `id` must be a JSON number or string; anything else
// (missing/null/object/array/bool) is -32600 before dispatch, including
// side-effecting methods, both pre- and post-auth ----

#[test]
fn fix5_r3_missing_id_rejected_pre_and_post_auth() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server(backend, "tok", ScopeSet::default_read_only());
    let mut sock = connect_plain(handle.port());

    let req = json!({ "jsonrpc": "2.0", "method": "noa.hello", "params": { "protocolVersion": PROTOCOL_VERSION, "token": "tok", "scopes": ["read"] } });
    sock.send(Message::Text(req.to_string())).unwrap();
    let resp = recv_json(&mut sock);
    assert_eq!(resp["error"]["code"], -32600);
    assert_eq!(resp["id"], Value::Null);

    hello(&mut sock, 1, PROTOCOL_VERSION, Some("tok"), &["read"]);

    let req = json!({ "jsonrpc": "2.0", "method": "noa.listPanels", "params": {} });
    sock.send(Message::Text(req.to_string())).unwrap();
    let resp = recv_json(&mut sock);
    assert_eq!(resp["error"]["code"], -32600);

    send_rpc(&mut sock, 3, "noa.listPanels", json!({}));
    let resp = recv_json(&mut sock);
    assert!(
        resp.get("result").is_some(),
        "connection stays open after rejection: {resp:?}"
    );
    let _ = sock.close(None);
}

#[test]
fn fix5_r3_invalid_id_types_rejected_without_backend_side_effect() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server(backend.clone(), "tok", ScopeSet::parse_list("read,input"));
    let mut sock = connect_plain(handle.port());
    hello(
        &mut sock,
        1,
        PROTOCOL_VERSION,
        Some("tok"),
        &["read", "input"],
    );

    for bad_id in [Value::Null, json!({}), json!([]), json!(true)] {
        let req = json!({
            "jsonrpc": "2.0",
            "id": bad_id,
            "method": "noa.sendText",
            "params": { "paneId": "1", "text": "should not be sent" },
        });
        sock.send(Message::Text(req.to_string())).unwrap();
        let resp = recv_json(&mut sock);
        assert_eq!(
            resp["error"]["code"], -32600,
            "bad id {bad_id:?} must be rejected: {resp:?}"
        );
    }
    assert!(
        backend.sent_text.lock().unwrap().is_empty(),
        "no side-effecting method may dispatch with an invalid id"
    );

    // Connection still serves a valid follow-up.
    send_rpc(&mut sock, 99, "noa.listPanels", json!({}));
    let resp = recv_json(&mut sock);
    assert!(
        resp.get("result").is_some(),
        "connection stays open: {resp:?}"
    );
    let _ = sock.close(None);
}

// FR-18: a response too large for one WebSocket message is answered with
// -32005 instead of failing the send and dropping the connection.
#[test]
fn oversized_response_is_payload_too_large_and_the_connection_survives() {
    let backend = Arc::new(MockBackend::default());
    let handle = start_test_server(backend.clone(), "tok", ScopeSet::default_read_only());
    let mut sock = connect_plain(handle.port());
    hello(&mut sock, 1, PROTOCOL_VERSION, Some("tok"), &["read"]);
    {
        let mut panels = backend.panels.lock().unwrap();
        for pane in 0..40 {
            let mut panel = test_panel(pane);
            panel.cwd = format!("/{}", "x".repeat(32 * 1024));
            panels.push(panel);
        }
    }

    send_rpc(&mut sock, 2, "noa.listPanels", json!({}));
    let resp = recv_json(&mut sock);
    assert_eq!(
        resp["error"]["code"],
        -32005,
        "{}",
        &resp.to_string()[..200]
    );

    backend.panels.lock().unwrap().truncate(1);
    send_rpc(&mut sock, 3, "noa.listPanels", json!({}));
    let resp = recv_json(&mut sock);
    assert!(resp.get("result").is_some(), "{resp:?}");
    let _ = sock.close(None);
}
