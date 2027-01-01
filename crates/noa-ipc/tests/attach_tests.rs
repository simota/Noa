//! Deterministic protocol tests for the raw noa client-mode attach channel.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, bounded, unbounded};
use noa_ipc::backend::{
    AttachSeed, GridResult, IpcBackend, PaneRef, Reseed, TextResult, WindowRef,
};
use noa_ipc::client::{Client, ClientError};
use noa_ipc::error::IpcError;
use noa_ipc::protocol::{PaneColors, Panel, SplitDirection, TextSource, WireId};
use noa_ipc::{
    ATTACH_ACKNOWLEDGEMENT_CLOSE_REASON, ATTACH_HANDSHAKE_CLOSE_REASON,
    ATTACH_TAKEN_OVER_CLOSE_REASON, ATTACH_UNACKNOWLEDGED_LIMIT_BYTES, AttachClient, AttachOutput,
    AttachOutputSender, Broadcaster, CAPABILITY_ATTACH_ACKNOWLEDGE, CAPABILITY_STYLED_HISTORY_V1,
    HistoryAnswer, HistoryPosition, MAX_HISTORY_PAGE_BYTES, PROTOCOL_VERSION, ScopeSet, Server,
    ServerConfig, StyledRows,
};
use serde_json::{Value, json};
use tungstenite::protocol::frame::coding::CloseCode;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

type Socket = WebSocket<MaybeTlsStream<std::net::TcpStream>>;

const PATIENCE: Duration = Duration::from_secs(30);
const RELEASE_LIMIT: Duration = Duration::from_secs(2);

static QA_TEST_LOCK: Mutex<()> = Mutex::new(());

struct TestBackend {
    seed: Mutex<Vec<u8>>,
    pane_name: Mutex<String>,
    listed: AtomicUsize,
    closed: Mutex<HashSet<PaneRef>>,
    outputs: Mutex<HashMap<(PaneRef, u64), AttachOutputSender>>,
    inputs: Mutex<Vec<(PaneRef, u64, Vec<u8>)>>,
    input_event: Sender<Instant>,
    input_rx: Receiver<Instant>,
    detached: Mutex<Vec<(PaneRef, u64)>>,
    newest_ended: Mutex<HashMap<PaneRef, u64>>,
    successors: Mutex<Vec<(PaneRef, u64)>>,
    detach_event: Sender<()>,
    detach_rx: Receiver<()>,
    resizes: Mutex<Vec<(PaneRef, u16, u16)>>,
    focused: Mutex<Vec<PaneRef>>,
    resize_event: Sender<()>,
    resize_rx: Receiver<()>,
    /// When set, `open_attach` reports that it started and then blocks until
    /// released, to hold the server between authentication and registration.
    open_gate: Mutex<Option<(Sender<()>, Receiver<()>)>>,
    list_gate: Mutex<Option<(Sender<()>, Receiver<()>)>>,
    write_gate: Mutex<Option<(Sender<()>, Receiver<()>)>>,
    resize_gate: Mutex<Option<(Sender<()>, Receiver<()>)>>,
    closes_before_hand_over: AtomicBool,
    asks: Mutex<Vec<(PaneRef, PaneColors)>>,
    has_no_room: AtomicBool,
    refused_inputs: AtomicUsize,
    written_records: Mutex<usize>,
    reseeds: Mutex<Vec<Instant>>,
    refusals_to_reseed: AtomicUsize,
    names_styled_history: AtomicBool,
    history_answers: Mutex<Vec<HistoryAnswer>>,
    history_asked: Mutex<Vec<(PaneRef, HistoryPosition)>>,
}

impl TestBackend {
    fn new() -> Self {
        let (input_event, input_rx) = bounded(8);
        let (detach_event, detach_rx) = unbounded();
        let (resize_event, resize_rx) = bounded(8);
        TestBackend {
            seed: Mutex::new(b"synthetic-seed".to_vec()),
            pane_name: Mutex::new("shell".to_string()),
            listed: AtomicUsize::new(0),
            closed: Mutex::new(HashSet::new()),
            outputs: Mutex::new(HashMap::new()),
            inputs: Mutex::new(Vec::new()),
            input_event,
            input_rx,
            detached: Mutex::new(Vec::new()),
            newest_ended: Mutex::new(HashMap::new()),
            successors: Mutex::new(Vec::new()),
            detach_event,
            detach_rx,
            resizes: Mutex::new(Vec::new()),
            focused: Mutex::new(Vec::new()),
            resize_event,
            resize_rx,
            open_gate: Mutex::new(None),
            list_gate: Mutex::new(None),
            write_gate: Mutex::new(None),
            resize_gate: Mutex::new(None),
            closes_before_hand_over: AtomicBool::new(false),
            asks: Mutex::new(Vec::new()),
            has_no_room: AtomicBool::new(false),
            refused_inputs: AtomicUsize::new(0),
            written_records: Mutex::new(0),
            reseeds: Mutex::new(Vec::new()),
            refusals_to_reseed: AtomicUsize::new(0),
            names_styled_history: AtomicBool::new(false),
            history_answers: Mutex::new(Vec::new()),
            history_asked: Mutex::new(Vec::new()),
        }
    }

    fn write_record(&self) {
        let (output, repaints, record) = {
            let mut written = self.written_records.lock().unwrap();
            let output = self.output();
            let repaints = output.repaints();
            let record = load_chunk(*written, RECORD_BYTES);
            *written += 1;
            (output, repaints, record)
        };
        std::thread::yield_now();
        output
            .send_unless_repainted_since(repaints, record)
            .expect("the channel of an acknowledging viewer stays open");
    }

    fn output(&self) -> AttachOutputSender {
        self.outputs
            .lock()
            .unwrap()
            .values()
            .next()
            .expect("attach output should be registered before seed returns")
            .clone()
    }
}

fn arm(gate: &Mutex<Option<(Sender<()>, Receiver<()>)>>) -> (Receiver<()>, Sender<()>) {
    let (started_tx, started_rx) = bounded(1);
    let (release_tx, release_rx) = bounded(1);
    *gate.lock().unwrap() = Some((started_tx, release_rx));
    (started_rx, release_tx)
}

fn pass(gate: &Mutex<Option<(Sender<()>, Receiver<()>)>>) {
    let armed = gate.lock().unwrap().take();
    if let Some((started, release)) = armed {
        started.send(()).unwrap();
        release.recv().unwrap();
    }
}

fn history_after(records: usize) -> HistoryPosition {
    HistoryPosition {
        space: WireId(u64::MAX),
        end: records as u64,
    }
}

impl IpcBackend for TestBackend {
    fn capabilities(&self) -> Vec<&'static str> {
        let mut capabilities = vec![CAPABILITY_ATTACH_ACKNOWLEDGE];
        if self.names_styled_history.load(Ordering::SeqCst) {
            capabilities.push(CAPABILITY_STYLED_HISTORY_V1);
        }
        capabilities
    }

    fn get_history(
        &self,
        pane: PaneRef,
        before: HistoryPosition,
    ) -> Result<HistoryAnswer, IpcError> {
        self.history_asked.lock().unwrap().push((pane, before));
        let answer = self.history_answers.lock().unwrap().pop();
        answer.ok_or(IpcError::UnknownPane)
    }

    fn reseed_attach(&self, pane: PaneRef, generation: u64) -> Result<Reseed, IpcError> {
        let refusals = &self.refusals_to_reseed;
        if refusals.load(Ordering::SeqCst) > 0 {
            refusals.fetch_sub(1, Ordering::SeqCst);
            return Ok(Reseed::TerminalIsInsideASequenceNoSeedCarries);
        }
        let written = self.written_records.lock().unwrap();
        let outputs = self.outputs.lock().unwrap();
        let output = outputs.get(&(pane, generation));
        let output = output.ok_or(IpcError::PaneClosed)?;
        self.reseeds.lock().unwrap().push(Instant::now());
        let history = Some(history_after(*written));
        let bytes = written.to_le_bytes().to_vec();
        output.resume_after_seed(bytes.len()).unwrap();
        Ok(Reseed::Seed {
            seed: AttachSeed { bytes, history },
            cols: 80,
            rows: 24,
        })
    }

    fn list_panels(&self) -> Arc<Vec<Panel>> {
        self.listed.fetch_add(1, Ordering::SeqCst);
        let gate = self.list_gate.lock().unwrap().take();
        if let Some((started, release)) = gate {
            started.send(()).unwrap();
            release.recv().unwrap();
        }
        Arc::new(vec![Panel {
            auto_approve: None,
            window_group_id: WireId(1),
            window_id: WireId(1),
            pane_id: WireId(1),
            name: self.pane_name.lock().unwrap().clone(),
            cwd: "/tmp".to_string(),
            branch: None,
            process: None,
            busy: false,
            attention: false,
            attachable: true,
            preview: Vec::new(),
            surface_id: None,
            agent: None,
            exit: None,
            parent_pane_id: None,
            label: None,
            spawn: None,
        }])
    }

    fn get_text(
        &self,
        pane: PaneRef,
        source: TextSource,
        max_bytes: usize,
    ) -> Result<TextResult, IpcError> {
        if pane != 1 {
            return Err(IpcError::UnknownPane);
        }
        assert_eq!(source, TextSource::Scrollback);
        assert_eq!(max_bytes, 1024);
        Ok(TextResult {
            text: "typed-scrollback".to_string(),
            truncated: false,
            alternate_screen: false,
        })
    }

    fn get_grid(
        &self,
        _pane: PaneRef,
        _start_row: u64,
        _row_count: u64,
    ) -> Result<GridResult, IpcError> {
        Err(IpcError::Unsupported("get_grid"))
    }

    fn send_text(
        &self,
        _pane: PaneRef,
        _text: &str,
        _paste: bool,
        _require_paste_mode: bool,
        _refuse_shell: bool,
    ) -> Result<(), IpcError> {
        Err(IpcError::Unsupported("send_text"))
    }

    fn focus_pane(&self, pane: PaneRef) -> Result<(), IpcError> {
        self.focused.lock().unwrap().push(pane);
        Ok(())
    }

    fn new_tab(&self, window: Option<WindowRef>) -> Result<PaneRef, IpcError> {
        assert_eq!(window, None);
        Ok(2)
    }

    fn split(&self, pane: PaneRef, direction: SplitDirection) -> Result<PaneRef, IpcError> {
        assert_eq!(pane, 1);
        assert_eq!(direction, SplitDirection::Vertical);
        Ok(11)
    }

    fn close_pane(&self, pane: PaneRef) -> Result<(), IpcError> {
        if pane != 1 {
            return Err(IpcError::UnknownPane);
        }
        self.closed.lock().unwrap().insert(pane);
        Ok(())
    }

    fn validate_attach(&self, pane: PaneRef) -> Result<(), IpcError> {
        if !matches!(pane, 1 | 2) {
            return Err(IpcError::UnknownPane);
        }
        if self.closed.lock().unwrap().contains(&pane) {
            return Err(IpcError::PaneClosed);
        }
        Ok(())
    }

    fn open_attach(
        &self,
        pane: PaneRef,
        generation: u64,
        output: AttachOutputSender,
    ) -> Result<AttachSeed, IpcError> {
        let gate = self.open_gate.lock().unwrap().take();
        if let Some((started, release)) = gate {
            started.send(()).unwrap();
            release.recv().unwrap();
        }
        self.validate_attach(pane)?;
        self.outputs
            .lock()
            .unwrap()
            .insert((pane, generation), output);
        Ok(AttachSeed {
            bytes: self.seed.lock().unwrap().clone(),
            history: Some(history_after(0)),
        })
    }

    fn write_attach(&self, pane: PaneRef, generation: u64, bytes: &[u8]) -> Result<(), IpcError> {
        pass(&self.write_gate);
        if !self
            .outputs
            .lock()
            .unwrap()
            .contains_key(&(pane, generation))
        {
            return Err(IpcError::PaneClosed);
        }
        if self.has_no_room.load(Ordering::SeqCst) {
            self.refused_inputs.fetch_add(1, Ordering::SeqCst);
            return Err(IpcError::NotReady("no room".to_string()));
        }
        self.inputs
            .lock()
            .unwrap()
            .push((pane, generation, bytes.to_vec()));
        let _ = self.input_event.send(Instant::now());
        Ok(())
    }

    fn detach_attach(&self, pane: PaneRef, generation: u64) -> Result<(), IpcError> {
        self.outputs
            .lock()
            .unwrap()
            .retain(|&(attached, current), _| attached != pane || current > generation);
        self.newest_ended
            .lock()
            .unwrap()
            .entry(pane)
            .and_modify(|ended| *ended = generation.max(*ended))
            .or_insert(generation);
        self.detached.lock().unwrap().push((pane, generation));
        let _ = self.detach_event.send(());
        Ok(())
    }

    fn hand_over_attach(&self, pane: PaneRef, successor: u64) -> Result<(), IpcError> {
        if self.closes_before_hand_over.load(Ordering::SeqCst) {
            self.closed.lock().unwrap().insert(pane);
            return Err(IpcError::PaneClosed);
        }
        self.successors.lock().unwrap().push((pane, successor));
        self.detach_attach(pane, successor - 1)
    }

    fn resize_pane(
        &self,
        pane: PaneRef,
        generation: u64,
        cols: u16,
        rows: u16,
    ) -> Result<(), IpcError> {
        self.validate_attach(pane)?;
        pass(&self.resize_gate);
        if self
            .newest_ended
            .lock()
            .unwrap()
            .get(&pane)
            .is_some_and(|&ended| generation <= ended)
        {
            return Err(IpcError::PaneClosed);
        }
        self.resizes.lock().unwrap().push((pane, cols, rows));
        let _ = self.resize_event.send(());
        Ok(())
    }

    fn take_asks(&self, pane: PaneRef, _: u64, colors: PaneColors) -> Result<(), IpcError> {
        self.asks.lock().unwrap().push((pane, colors));
        Ok(())
    }

    fn home_dir(&self) -> Option<String> {
        Some("/home/test".to_string())
    }
}

fn start(scopes: ScopeSet) -> (Arc<TestBackend>, noa_ipc::ServerHandle) {
    let backend = Arc::new(TestBackend::new());
    let handle = start_with_broadcaster(backend.clone(), scopes, Broadcaster::new());
    (backend, handle)
}

fn start_with_broadcaster(
    backend: Arc<TestBackend>,
    scopes: ScopeSet,
    broadcaster: Broadcaster,
) -> noa_ipc::ServerHandle {
    start_with_limit(
        backend,
        scopes,
        broadcaster,
        "control-token",
        ServerConfig::DEFAULT_MAX_CONNECTIONS,
    )
}

fn start_with_limit(
    backend: Arc<TestBackend>,
    scopes: ScopeSet,
    broadcaster: Broadcaster,
    token: &str,
    max_connections: usize,
) -> noa_ipc::ServerHandle {
    Server::start(
        ServerConfig {
            port: 0,
            bind_addr: ServerConfig::DEFAULT_BIND_ADDR,
            token: token.to_string(),
            allowed_scopes: scopes,
            hello_deadline: ServerConfig::DEFAULT_HELLO_DEADLINE,
            handshake_timeout: ServerConfig::DEFAULT_HANDSHAKE_TIMEOUT,
            max_connections,
        },
        backend,
        broadcaster,
    )
    .unwrap()
}

fn connect(url: &str) -> Socket {
    let (mut socket, _) = tungstenite::connect(url).unwrap();
    set_read_timeout(&mut socket, PATIENCE);
    socket
}

fn connect_control(port: u16, scopes: &[&str]) -> Socket {
    let mut socket = connect(&format!("ws://127.0.0.1:{port}/"));
    send_rpc(
        &mut socket,
        1,
        "noa.hello",
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "token": "control-token",
            "scopes": scopes,
        }),
    );
    assert!(recv_json(&mut socket).get("result").is_some());
    socket
}

fn send_rpc(socket: &mut Socket, id: i64, method: &str, params: Value) {
    socket
        .send(Message::Text(
            json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }).to_string(),
        ))
        .unwrap();
}

fn recv_json(socket: &mut Socket) -> Value {
    loop {
        match socket.read().unwrap() {
            Message::Text(text) => return serde_json::from_str(&text).unwrap(),
            Message::Ping(payload) => socket.send(Message::Pong(payload)).unwrap(),
            Message::Pong(_) => {}
            other => panic!("unexpected control frame: {other:?}"),
        }
    }
}

fn recv_request(socket: &mut WebSocket<std::net::TcpStream>) -> Value {
    match socket.read().unwrap() {
        Message::Text(text) => serde_json::from_str(&text).unwrap(),
        other => panic!("unexpected control frame: {other:?}"),
    }
}

fn reserve(socket: &mut Socket, id: i64) -> (String, String) {
    reserve_pane(socket, id, 1)
}

fn reserve_pane(socket: &mut Socket, id: i64, pane: u64) -> (String, String) {
    send_rpc(
        socket,
        id,
        "noa.attach",
        json!({ "paneId": pane.to_string() }),
    );
    let response = recv_json(socket);
    let url = response["result"]["attachUrl"]
        .as_str()
        .unwrap()
        .to_string();
    let token = response["result"]["attachToken"]
        .as_str()
        .unwrap()
        .to_string();

    let (_, path) = url
        .strip_prefix("ws://")
        .and_then(|value| value.split_once('/'))
        .expect("attachUrl should be an absolute ws URL");
    assert_eq!(path, "attach");
    assert!(
        !url.contains(&token),
        "attachUrl must not contain its secret"
    );
    (url, token)
}

fn connect_attach(url: &str, token: String) -> Socket {
    let mut raw = connect(url);
    raw.send(Message::Binary(token.into_bytes())).unwrap();
    assert_eq!(read_seed(&mut raw), b"synthetic-seed");
    raw
}

fn wait_for_connection_count(handle: &noa_ipc::ServerHandle, expected: usize) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while handle.active_connection_count() != expected && Instant::now() < deadline {
        std::thread::yield_now();
    }
    assert_eq!(handle.active_connection_count(), expected);
}

fn set_read_timeout(socket: &mut Socket, timeout: Duration) {
    match socket.get_mut() {
        MaybeTlsStream::Plain(stream) => stream.set_read_timeout(Some(timeout)).unwrap(),
        _ => panic!("attach integration tests require a plain loopback socket"),
    }
}

fn wait_until_readable(socket: &mut Socket) {
    let mut byte = [0_u8; 1];
    match socket.get_mut() {
        MaybeTlsStream::Plain(stream) => {
            assert!(stream.peek(&mut byte).unwrap() > 0, "raw socket timed out")
        }
        _ => panic!("attach integration tests require a plain loopback socket"),
    }
}

fn wait_until_replies_stall(backend: &TestBackend) {
    let mut listed = backend.listed.load(Ordering::SeqCst);
    let mut changed_at = Instant::now();
    let deadline = changed_at + PATIENCE;
    while listed == 0 || changed_at.elapsed() < Duration::from_millis(300) {
        assert!(Instant::now() < deadline, "replies never stalled");
        std::thread::sleep(Duration::from_millis(10));
        let now_listed = backend.listed.load(Ordering::SeqCst);
        if now_listed != listed {
            listed = now_listed;
            changed_at = Instant::now();
        }
    }
    assert!(listed < 64, "every reply fit in the socket buffers");
}

fn read_binary(socket: &mut Socket) -> Vec<u8> {
    loop {
        match socket.read().unwrap() {
            Message::Binary(bytes) => return bytes,
            Message::Ping(payload) => socket.send(Message::Pong(payload)).unwrap(),
            Message::Pong(_) => {}
            Message::Close(frame) => panic!("raw attach closed unexpectedly: {frame:?}"),
            other => panic!("unexpected raw attach frame: {other:?}"),
        }
    }
}

fn read_output(raw: &mut noa_ipc::AttachClient, deadline: Instant) -> Result<Vec<u8>, ClientError> {
    loop {
        assert!(Instant::now() < deadline, "the raw channel stayed silent");
        if let Some(bytes) = raw.poll_raw()? {
            return Ok(bytes);
        }
    }
}

fn wait_for_detach(backend: &TestBackend, deadline: Instant) {
    backend
        .detach_rx
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .expect("no lease was detached in time");
}

fn read_seed(socket: &mut Socket) -> Vec<u8> {
    let mut seed = Vec::new();
    loop {
        match socket.read().unwrap() {
            Message::Binary(bytes) if bytes.is_empty() => return seed,
            Message::Binary(bytes) => seed.extend_from_slice(&bytes),
            Message::Ping(payload) => socket.send(Message::Pong(payload)).unwrap(),
            Message::Pong(_) => {}
            Message::Close(frame) => panic!("raw attach closed during seed: {frame:?}"),
            other => panic!("unexpected raw attach seed frame: {other:?}"),
        }
    }
}

fn load_chunk(index: usize, len: usize) -> Vec<u8> {
    let mut chunk = vec![(index % 251) as u8; len];
    chunk[..size_of::<u64>()].copy_from_slice(&(index as u64).to_le_bytes());
    chunk
}

fn latency_stats(samples: &[Duration]) -> (Duration, Duration) {
    assert!(!samples.is_empty());
    let mean_nanos = samples.iter().map(Duration::as_nanos).sum::<u128>() / samples.len() as u128;
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    let p95_index = (sorted.len() * 95).div_ceil(100) - 1;
    (
        Duration::from_nanos(mean_nanos.try_into().unwrap()),
        sorted[p95_index],
    )
}

#[test]
fn attach_scope_is_explicit_and_conflicts_until_detach() {
    let (_backend, handle) = start(ScopeSet::default_read_only());
    let (mut socket, _) =
        tungstenite::connect(format!("ws://127.0.0.1:{}/", handle.port())).unwrap();
    send_rpc(
        &mut socket,
        1,
        "noa.hello",
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "token": "control-token",
            "scopes": ["attach"],
        }),
    );
    assert_eq!(recv_json(&mut socket)["result"]["grantedScopes"], json!([]));
    send_rpc(&mut socket, 2, "noa.attach", json!({ "paneId": "1" }));
    assert_eq!(recv_json(&mut socket)["error"]["code"], -32003);
    drop(socket);
    drop(handle);

    let (backend, handle) = start(ScopeSet::from_strings(["attach"]));
    let mut socket = connect_control(handle.port(), &["attach"]);
    send_rpc(
        &mut socket,
        2,
        "noa.resizePane",
        json!({ "paneId": "1", "cols": 90, "rows": 30 }),
    );
    assert_eq!(recv_json(&mut socket)["error"]["code"], -32007);

    let _ = reserve(&mut socket, 3);
    send_rpc(
        &mut socket,
        4,
        "noa.resizePane",
        json!({ "paneId": "1", "cols": 90, "rows": 30 }),
    );
    assert_eq!(recv_json(&mut socket)["result"]["ok"], true);
    backend
        .resize_rx
        .recv_timeout(Duration::from_secs(1))
        .unwrap();
    assert_eq!(backend.resizes.lock().unwrap()[0], (1, 90, 30));

    send_rpc(
        &mut socket,
        5,
        "noa.resizePane",
        json!({ "paneId": "1", "cols": 4096, "rows": 256 }),
    );
    assert_eq!(recv_json(&mut socket)["result"]["ok"], true);
    backend
        .resize_rx
        .recv_timeout(Duration::from_secs(1))
        .unwrap();

    for (id, cols, rows) in [
        (6, 0, 1),
        (7, 4097, 1),
        (8, 1, 4097),
        (9, 4096, 257),
        (10, 65535, 65535),
    ] {
        send_rpc(
            &mut socket,
            id,
            "noa.resizePane",
            json!({ "paneId": "1", "cols": cols, "rows": rows }),
        );
        assert_eq!(recv_json(&mut socket)["error"]["code"], -32602);
    }
    assert_eq!(
        backend.resizes.lock().unwrap().as_slice(),
        &[(1, 90, 30), (1, 4096, 256)],
        "an unsafe grid size must be rejected before reaching the backend"
    );

    send_rpc(&mut socket, 11, "noa.attach", json!({ "paneId": "1" }));
    assert_eq!(recv_json(&mut socket)["error"]["code"], -32007);

    send_rpc(&mut socket, 12, "noa.detach", json!({ "paneId": "1" }));
    assert_eq!(recv_json(&mut socket)["result"]["ok"], true);
    let _ = reserve(&mut socket, 13);
}

#[test]
fn concurrent_attach_requests_yield_one_owner_and_one_conflict() {
    let (_backend, handle) = start(ScopeSet::from_strings(["attach"]));
    let mut left = connect_control(handle.port(), &["attach"]);
    let mut right = connect_control(handle.port(), &["attach"]);
    let gate = Arc::new(std::sync::Barrier::new(3));

    let (left_response, right_response) = std::thread::scope(|scope| {
        let left_gate = Arc::clone(&gate);
        let left_socket = &mut left;
        let left_request = scope.spawn(move || {
            left_gate.wait();
            send_rpc(left_socket, 2, "noa.attach", json!({ "paneId": "1" }));
            recv_json(left_socket)
        });

        let right_gate = Arc::clone(&gate);
        let right_socket = &mut right;
        let right_request = scope.spawn(move || {
            right_gate.wait();
            send_rpc(right_socket, 2, "noa.attach", json!({ "paneId": "1" }));
            recv_json(right_socket)
        });

        gate.wait();
        (left_request.join().unwrap(), right_request.join().unwrap())
    });

    let left_won = left_response.get("result").is_some();
    let right_won = right_response.get("result").is_some();
    assert_ne!(left_won, right_won, "exactly one request must own the pane");

    let (winner_response, loser_response, winner_socket) = if left_won {
        (&left_response, &right_response, &mut left)
    } else {
        (&right_response, &left_response, &mut right)
    };
    assert_eq!(loser_response["error"]["code"], -32007);

    // The losing request must not disturb the winning reservation: its
    // one-time token still establishes the raw channel and receives a seed.
    let url = winner_response["result"]["attachUrl"].as_str().unwrap();
    let token = winner_response["result"]["attachToken"]
        .as_str()
        .unwrap()
        .to_string();
    let raw = connect_attach(url, token);

    send_rpc(winner_socket, 3, "noa.detach", json!({ "paneId": "1" }));
    assert_eq!(recv_json(winner_socket)["result"]["ok"], true);
    drop(raw);
}

#[test]
fn delayed_detach_only_releases_the_calling_control_sessions_generation() {
    let (backend, handle) = start(ScopeSet::from_strings(["attach"]));
    let mut old_control = connect_control(handle.port(), &["attach"]);
    let (old_url, old_token) = reserve(&mut old_control, 2);
    let mut old_raw = connect_attach(&old_url, old_token);
    old_raw.close(None).unwrap();
    drop(old_raw);
    backend
        .detach_rx
        .recv_timeout(Duration::from_secs(1))
        .unwrap();

    let mut new_control = connect_control(handle.port(), &["attach"]);
    let (new_url, new_token) = reserve(&mut new_control, 2);
    let mut new_raw = connect_attach(&new_url, new_token);
    let new_generation = backend
        .outputs
        .lock()
        .unwrap()
        .keys()
        .find_map(|&(pane, generation)| (pane == 1).then_some(generation))
        .expect("new generation should own the raw output");

    send_rpc(
        &mut old_control,
        3,
        "noa.resizePane",
        json!({ "paneId": "1", "cols": 120, "rows": 40 }),
    );
    assert_eq!(recv_json(&mut old_control)["error"]["code"], -32007);
    assert!(
        backend
            .resize_rx
            .recv_timeout(Duration::from_millis(100))
            .is_err(),
        "a stale control session resized the new generation"
    );

    send_rpc(&mut old_control, 4, "noa.detach", json!({ "paneId": "1" }));
    assert_eq!(recv_json(&mut old_control)["result"]["ok"], true);
    assert!(
        backend
            .outputs
            .lock()
            .unwrap()
            .contains_key(&(1, new_generation)),
        "an old control session detached the new generation"
    );
    assert!(
        backend
            .detach_rx
            .recv_timeout(Duration::from_millis(100))
            .is_err(),
        "the delayed detach reached the backend"
    );

    new_raw
        .send(Message::Binary(b"still-owned".to_vec()))
        .unwrap();
    backend
        .input_rx
        .recv_timeout(Duration::from_secs(1))
        .unwrap();
    assert_eq!(
        backend.inputs.lock().unwrap().last().unwrap().2,
        b"still-owned"
    );
}

#[test]
fn ending_the_control_connection_revokes_its_unredeemed_attach_token() {
    let (_backend, handle) = start(ScopeSet::from_strings(["attach"]));
    let mut control = connect_control(handle.port(), &["attach"]);
    let (url, token) = reserve(&mut control, 2);
    control.close(None).unwrap();
    drop(control);
    wait_for_connection_count(&handle, 0);

    let (mut raw, _) = tungstenite::connect(&url).unwrap();
    raw.send(Message::Binary(token.into_bytes())).unwrap();
    let frame = match raw.read().unwrap() {
        Message::Close(Some(frame)) => frame,
        other => panic!("expected the revoked token to be refused, got {other:?}"),
    };
    assert_eq!(frame.code, CloseCode::Policy);

    // The pane is free again for a new control session.
    let mut fresh = connect_control(handle.port(), &["attach"]);
    let (fresh_url, fresh_token) = reserve(&mut fresh, 2);
    let _raw = connect_attach(&fresh_url, fresh_token);
}

#[test]
fn control_exit_during_raw_registration_never_leaves_a_stale_tap() {
    let (backend, handle) = start(ScopeSet::from_strings(["attach"]));
    let mut control = connect_control(handle.port(), &["attach"]);
    let (url, token) = reserve(&mut control, 2);

    let (started_tx, started_rx) = bounded(1);
    let (release_tx, release_rx) = bounded(1);
    *backend.open_gate.lock().unwrap() = Some((started_tx, release_rx));
    let raw = std::thread::spawn(move || {
        let (mut raw, _) = tungstenite::connect(&url).unwrap();
        raw.send(Message::Binary(token.into_bytes())).unwrap();
        // The seed or a close, depending on who won; either way drain it.
        let _ = raw.read();
        raw
    });
    started_rx.recv_timeout(Duration::from_secs(2)).unwrap();

    // The raw side has authenticated but not yet registered its tap.
    control.close(None).unwrap();
    drop(control);
    std::thread::sleep(Duration::from_millis(200));
    release_tx.send(()).unwrap();
    let _raw = raw.join().unwrap();

    let deadline = Instant::now() + Duration::from_secs(2);
    while !backend.outputs.lock().unwrap().is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        backend.outputs.lock().unwrap().is_empty(),
        "a tap registered for a released lease was never detached"
    );
}

#[test]
fn overlapping_server_generations_share_attach_ownership() {
    let backend = Arc::new(TestBackend::new());
    let broadcaster = Broadcaster::new();
    let scopes = ScopeSet::from_strings(["attach"]);
    let old_server = start_with_broadcaster(backend.clone(), scopes, broadcaster.clone());

    let mut old_control = connect_control(old_server.port(), &["attach"]);
    let (old_url, old_token) = reserve(&mut old_control, 2);
    let mut old_raw = connect_attach(&old_url, old_token);

    // A config reload can start a fresh listener while connection threads
    // from the previous listener are still winding down. Model that overlap
    // deterministically by keeping both server generations alive.
    let new_server = start_with_broadcaster(backend.clone(), scopes, broadcaster);
    let mut new_control = connect_control(new_server.port(), &["attach"]);
    send_rpc(&mut new_control, 2, "noa.attach", json!({ "paneId": "1" }));
    assert_eq!(recv_json(&mut new_control)["error"]["code"], -32007);

    old_raw.close(None).unwrap();
    drop(old_raw);
    backend
        .detach_rx
        .recv_timeout(Duration::from_secs(1))
        .unwrap();

    let (new_url, new_token) = reserve(&mut new_control, 3);
    let _new_raw = connect_attach(&new_url, new_token);

    send_rpc(
        &mut old_control,
        4,
        "noa.resizePane",
        json!({ "paneId": "1", "cols": 120, "rows": 40 }),
    );
    assert_eq!(recv_json(&mut old_control)["error"]["code"], -32007);
    assert!(
        backend
            .resize_rx
            .recv_timeout(Duration::from_millis(100))
            .is_err(),
        "a stale server generation resized the new attach owner"
    );
}

#[test]
fn first_binary_token_is_secret_safe_one_time_and_mismatch_closes_1008() {
    let (_backend, handle) = start(ScopeSet::from_strings(["attach"]));
    let mut control = connect_control(handle.port(), &["attach"]);
    let (url, token) = reserve(&mut control, 2);

    let (mut raw, _) = tungstenite::connect(&url).unwrap();
    raw.send(Message::Binary(b"wrong-token".to_vec())).unwrap();
    let frame = match raw.read().unwrap() {
        Message::Close(Some(frame)) => frame,
        other => panic!("expected close frame, got {other:?}"),
    };
    assert_eq!(frame.code, CloseCode::Policy);
    assert_eq!(frame.reason, ATTACH_HANDSHAKE_CLOSE_REASON);
    assert!(!frame.reason.contains(&token));

    // A random mismatch identifies no reservation. The actual token remains
    // valid, but is consumed before its successful connection becomes active.
    let (mut authenticated, _) = tungstenite::connect(&url).unwrap();
    authenticated
        .send(Message::Binary(token.as_bytes().to_vec()))
        .unwrap();
    assert_eq!(read_seed(&mut authenticated), b"synthetic-seed");

    let (mut replay, _) = tungstenite::connect(url).unwrap();
    replay.send(Message::Binary(token.into_bytes())).unwrap();
    let frame = match replay.read().unwrap() {
        Message::Close(Some(frame)) => frame,
        other => panic!("expected replay close frame, got {other:?}"),
    };
    assert_eq!(frame.code, CloseCode::Policy);
    assert_eq!(frame.reason, ATTACH_HANDSHAKE_CLOSE_REASON);
}

#[test]
fn typed_client_focus_pane_requires_control_scope() {
    let (backend, handle) = start(ScopeSet::from_strings(["read", "control"]));
    let control_url = format!("ws://127.0.0.1:{}/", handle.port());
    let mut control = Client::connect(
        &control_url,
        "control-token",
        ScopeSet::from_strings(["read", "control"]),
    )
    .unwrap();
    control.focus_pane(1).unwrap();
    assert_eq!(*backend.focused.lock().unwrap(), vec![1]);

    let mut read_only = Client::connect(
        &control_url,
        "control-token",
        ScopeSet::from_strings(["read"]),
    )
    .unwrap();
    assert!(matches!(
        read_only.focus_pane(1),
        Err(noa_ipc::ClientError::Rpc { code: -32003, .. })
    ));
    assert_eq!(backend.focused.lock().unwrap().len(), 1);
}

#[test]
fn typed_client_receives_seed_and_raw_bytes_and_sends_input_and_resize() {
    let (backend, handle) = start(ScopeSet::from_strings(["attach"]));
    let control_url = format!("ws://127.0.0.1:{}/", handle.port());
    let mut control = Client::connect(
        &control_url,
        "control-token",
        ScopeSet::from_strings(["attach"]),
    )
    .unwrap();
    let mut raw = control.attach(1).unwrap();
    assert_eq!(raw.seed(), b"synthetic-seed");

    let deadline = std::time::Instant::now() + Duration::from_secs(1);
    while handle.active_connection_count() != 2 && std::time::Instant::now() < deadline {
        std::thread::yield_now();
    }
    assert_eq!(handle.active_connection_count(), 2);

    // An idle 10 ms poll is not a disconnect; the same raw socket remains
    // usable for both later output and input.
    assert_eq!(raw.poll_raw().unwrap(), None);
    backend.output().send(b"live-output".to_vec()).unwrap();
    assert_eq!(raw.read_raw().unwrap(), b"live-output");

    raw.send_raw(b"client-input").unwrap();
    backend
        .input_rx
        .recv_timeout(Duration::from_secs(1))
        .unwrap();
    assert_eq!(backend.inputs.lock().unwrap()[0].2, b"client-input");

    control.resize_pane(1, 120, 40).unwrap();
    backend
        .resize_rx
        .recv_timeout(Duration::from_secs(1))
        .unwrap();
    assert_eq!(backend.resizes.lock().unwrap()[0], (1, 120, 40));

    control.detach(1).unwrap();
    backend
        .detach_rx
        .recv_timeout(Duration::from_secs(1))
        .unwrap();
    assert_eq!(backend.detached.lock().unwrap().len(), 1);
}

#[test]
fn typed_client_reassembles_seed_larger_than_one_websocket_frame() {
    let (backend, handle) = start(ScopeSet::from_strings(["attach"]));
    let seed = (0..(300 * 1024 + 17))
        .map(|index| (index % 251) as u8)
        .collect::<Vec<_>>();
    *backend.seed.lock().unwrap() = seed.clone();
    let control_url = format!("ws://127.0.0.1:{}/", handle.port());
    let mut control = Client::connect(
        &control_url,
        "control-token",
        ScopeSet::from_strings(["attach"]),
    )
    .unwrap();

    let raw = control.attach(1).unwrap();

    assert_eq!(raw.seed(), seed);
}

#[test]
fn typed_client_splits_large_input_without_changing_byte_order() {
    let (backend, handle) = start(ScopeSet::from_strings(["attach"]));
    let control_url = format!("ws://127.0.0.1:{}/", handle.port());
    let mut control = Client::connect(
        &control_url,
        "control-token",
        ScopeSet::from_strings(["attach"]),
    )
    .unwrap();
    let mut raw = control.attach(1).unwrap();
    let input = (0..(300 * 1024 + 17))
        .map(|index| (index % 251) as u8)
        .collect::<Vec<_>>();

    raw.send_raw(&input).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let received = backend
            .inputs
            .lock()
            .unwrap()
            .iter()
            .map(|(_, _, bytes)| bytes.len())
            .sum::<usize>();
        if received == input.len() {
            break;
        }
        assert!(Instant::now() < deadline, "large input was not delivered");
        let _ = backend.input_rx.recv_timeout(Duration::from_millis(10));
    }

    let received = backend
        .inputs
        .lock()
        .unwrap()
        .iter()
        .flat_map(|(_, _, bytes)| bytes.iter().copied())
        .collect::<Vec<_>>();
    assert_eq!(received, input);
}

#[test]
fn input_waits_for_room_in_the_pane_while_its_output_goes_on() {
    input_waits_for_room(|control| control.attach(1).unwrap());
}

#[test]
fn input_waits_for_room_in_the_pane_of_a_viewer_that_acknowledges() {
    input_waits_for_room(|control| RecordViewer::attach(control).raw);
}

fn input_waits_for_room(attach: impl FnOnce(&mut Client) -> AttachClient) {
    let (backend, server) = start(ScopeSet::from_strings(["attach"]));
    let mut control = attach_client(&server);
    let mut raw = attach(&mut control);
    backend.has_no_room.store(true, Ordering::SeqCst);
    raw.send_raw(b"first").unwrap();
    raw.send_raw(b"second").unwrap();
    let deadline = Instant::now() + PATIENCE;
    while backend.refused_inputs.load(Ordering::SeqCst) < 2 {
        assert!(Instant::now() < deadline, "the input was not offered again");
        std::thread::yield_now();
    }
    backend.output().send(b"output".to_vec()).unwrap();
    assert_eq!(read_output(&mut raw, deadline).unwrap(), b"output");

    backend.has_no_room.store(false, Ordering::SeqCst);
    for _ in 0..2 {
        backend.input_rx.recv_timeout(PATIENCE).unwrap();
    }
    let inputs = backend.inputs.lock().unwrap();
    let inputs: Vec<&[u8]> = inputs.iter().map(|(_, _, bytes)| &bytes[..]).collect();
    assert_eq!(inputs, [&b"first"[..], b"second"]);
}

#[test]
fn typed_client_covers_read_and_control_calls_needed_by_client_mode() {
    let (backend, handle) = start(ScopeSet::from_strings(["read", "control"]));
    let control_url = format!("ws://127.0.0.1:{}/", handle.port());
    let mut client = Client::connect(
        &control_url,
        "control-token",
        ScopeSet::from_strings(["read", "control"]),
    )
    .unwrap();

    let panels = client.list_panels().unwrap();
    assert_eq!(panels.len(), 1);
    assert_eq!(panels[0].pane_id, WireId(1));

    let text = client
        .get_text(1, TextSource::Scrollback, Some(1024))
        .unwrap();
    assert_eq!(text.pane_id, WireId(1));
    assert_eq!(text.text, "typed-scrollback");
    assert!(!text.truncated);

    assert_eq!(client.new_tab(None).unwrap(), 2);
    assert_eq!(client.split(1, SplitDirection::Vertical).unwrap(), 11);
    client.close_pane(1).unwrap();
    assert!(backend.closed.lock().unwrap().contains(&1));
}

#[test]
fn non_binary_raw_data_frame_is_rejected_and_close_pane_cleans_the_lease() {
    let (backend, handle) = start(ScopeSet::from_strings(["attach", "control"]));
    let mut control = connect_control(handle.port(), &["attach", "control"]);
    let (url, token) = reserve(&mut control, 2);
    let (mut raw, _) = tungstenite::connect(url).unwrap();
    raw.send(Message::Binary(token.into_bytes())).unwrap();
    assert_eq!(read_seed(&mut raw), b"synthetic-seed");
    raw.send(Message::Text("not raw bytes".to_string()))
        .unwrap();
    let frame = match raw.read().unwrap() {
        Message::Close(Some(frame)) => frame,
        other => panic!("expected policy close, got {other:?}"),
    };
    assert_eq!(frame.code, CloseCode::Policy);
    backend
        .detach_rx
        .recv_timeout(Duration::from_secs(1))
        .unwrap();

    // Attach again, then close the pane through the existing control method.
    let (url, token) = reserve(&mut control, 3);
    let (mut raw, _) = tungstenite::connect(url).unwrap();
    raw.send(Message::Binary(token.into_bytes())).unwrap();
    assert_eq!(read_seed(&mut raw), b"synthetic-seed");
    send_rpc(&mut control, 4, "noa.closePane", json!({ "paneId": "1" }));
    assert_eq!(recv_json(&mut control)["result"]["ok"], true);
    backend
        .detach_rx
        .recv_timeout(Duration::from_secs(1))
        .unwrap();
    assert!(backend.outputs.lock().unwrap().is_empty());
}

#[test]
fn typed_client_maps_attach_policy_close_to_handshake_error() {
    let (_backend, handle) = start(ScopeSet::from_strings(["attach"]));
    let mut control = connect_control(handle.port(), &["attach"]);
    let (url, _token) = reserve(&mut control, 2);
    let invalid = noa_ipc::AttachResult {
        attach_url: url,
        attach_token: "wrong-token".to_string(),
        acknowledge: false,
        history: false,
    };
    assert!(matches!(
        noa_ipc::AttachClient::connect(1, &invalid),
        Err(ClientError::AttachHandshakeFailure)
    ));
}

#[test]
fn unknown_websocket_path_is_not_reported_as_an_attach_auth_failure() {
    let (_backend, handle) = start(ScopeSet::empty());
    let url = format!("ws://127.0.0.1:{}/unknown", handle.port());
    let (mut socket, _) = tungstenite::connect(url).unwrap();
    let frame = match socket.read().unwrap() {
        Message::Close(Some(frame)) => frame,
        other => panic!("expected policy close, got {other:?}"),
    };
    assert_eq!(frame.code, CloseCode::Policy);
    assert_eq!(frame.reason, "invalid websocket path");
    assert!(!frame.reason.contains("-32008"));
}

#[test]
fn attach_connection_counts_toward_the_existing_32_connection_cap() {
    let _qa_guard = QA_TEST_LOCK.lock().unwrap();
    let (_backend, handle) = start(ScopeSet::from_strings(["attach"]));

    let mut first_control = connect_control(handle.port(), &["attach"]);
    let (first_url, first_token) = reserve_pane(&mut first_control, 2, 1);
    let _first_raw = connect_attach(&first_url, first_token);

    // Reserve another pane while a slot is available. Its second WebSocket
    // is opened only after control + raw connections occupy all 32 slots.
    let mut second_control = connect_control(handle.port(), &["attach"]);
    let (second_url, _second_token) = reserve_pane(&mut second_control, 2, 2);
    let mut filler_controls = Vec::with_capacity(29);
    for _ in 0..29 {
        filler_controls.push(connect_control(handle.port(), &[]));
    }
    wait_for_connection_count(&handle, 32);

    // REL-10: the 33rd WebSocket completes its handshake only to be closed
    // with 1013 Try Again Later; it never reaches the attach handshake.
    let (mut refused, _) = tungstenite::connect(&second_url).unwrap();
    match refused.read() {
        Ok(Message::Close(Some(frame))) => {
            assert_eq!(frame.code, CloseCode::Again);
            assert_eq!(frame.reason, noa_ipc::TOO_MANY_CONNECTIONS_REASON);
        }
        other => panic!("expected a 1013 close, got {other:?}"),
    }
    assert_eq!(handle.active_connection_count(), 32);
}

#[test]
fn a_server_admits_its_own_max_connections_and_refuses_the_next() {
    let _qa_guard = QA_TEST_LOCK.lock().unwrap();
    let scopes = ScopeSet::from_strings(["read"]);
    let handle = start_with_limit(
        Arc::new(TestBackend::new()),
        scopes,
        Broadcaster::new(),
        "control-token",
        40,
    );
    let url = format!("ws://127.0.0.1:{}/", handle.port());

    let mut admitted = (0..40)
        .map(|_| Client::connect(&url, "control-token", scopes).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(handle.active_connection_count(), 40);

    let mut refused = connect(&url);
    match refused.read() {
        Ok(Message::Close(Some(frame))) => {
            assert_eq!(frame.code, CloseCode::Again);
            assert_eq!(frame.reason, noa_ipc::TOO_MANY_CONNECTIONS_REASON);
        }
        other => panic!("expected a 1013 close, got {other:?}"),
    }
    for client in &mut admitted {
        assert_eq!(client.list_panels().unwrap().len(), 1);
    }
}

#[test]
fn each_of_two_servers_counts_its_own_control_connections() {
    let _qa_guard = QA_TEST_LOCK.lock().unwrap();
    let backend = Arc::new(TestBackend::new());
    let broadcaster = Broadcaster::new();
    let scopes = ScopeSet::from_strings(["read", "attach"]);
    let start = |token| {
        start_with_limit(
            backend.clone(),
            scopes,
            broadcaster.clone(),
            token,
            ServerConfig::DEFAULT_MAX_CONNECTIONS,
        )
    };
    let (idle, busy) = (start("idle-token"), start("busy-token"));
    let url = format!("ws://127.0.0.1:{}/", busy.port());
    let mut control = Client::connect(&url, "busy-token", scopes).unwrap();
    let raw = control.attach(1).unwrap();
    wait_for_connection_count(&busy, 2);
    assert_eq!(busy.control_connection_count(), 1);
    assert_eq!(idle.control_connection_count(), 0);

    drop((raw, control));
    wait_for_connection_count(&busy, 0);
    assert_eq!(busy.control_connection_count(), 0);
}

#[test]
fn dropping_one_of_two_servers_ends_only_its_own_connections_and_leases() {
    let _qa_guard = QA_TEST_LOCK.lock().unwrap();
    let backend = Arc::new(TestBackend::new());
    let broadcaster = Broadcaster::new();
    let scopes = ScopeSet::from_strings(["read", "attach"]);
    let kept = start_with_limit(
        backend.clone(),
        scopes,
        broadcaster.clone(),
        "kept-token",
        ServerConfig::DEFAULT_MAX_CONNECTIONS,
    );
    let dropped = start_with_limit(backend.clone(), scopes, broadcaster, "dropped-token", 2);
    let kept_url = format!("ws://127.0.0.1:{}/", kept.port());
    let dropped_url = format!("ws://127.0.0.1:{}/", dropped.port());

    for (url, token) in [(&kept_url, "dropped-token"), (&dropped_url, "kept-token")] {
        assert!(matches!(
            Client::connect(url, token, scopes),
            Err(ClientError::Rpc { code: -32001, .. })
        ));
    }
    wait_for_connection_count(&kept, 0);
    wait_for_connection_count(&dropped, 0);

    let mut kept_control = Client::connect(&kept_url, "kept-token", scopes).unwrap();
    let mut dropped_control = Client::connect(&dropped_url, "dropped-token", scopes).unwrap();
    let mut dropped_raw = dropped_control.attach(1).unwrap();
    let mut kept_raw = kept_control.attach(2).unwrap();
    assert!(matches!(
        kept_control.attach(1),
        Err(ClientError::AttachHeld {
            holder: None,
            can_take_over: true
        })
    ));
    assert!(matches!(
        Client::connect(&dropped_url, "dropped-token", scopes),
        Err(ClientError::TooManyConnections(_))
    ));

    let deadline = Instant::now() + RELEASE_LIMIT;
    drop(dropped);
    wait_for_detach(&backend, deadline);
    assert_eq!(backend.detached.lock().unwrap()[0].0, 1);
    let reservation = kept_control.reserve_attach(1).unwrap();
    assert!(read_output(&mut dropped_raw, deadline).is_err());
    while dropped_control.list_panels().is_ok() {
        assert!(Instant::now() < deadline);
    }
    assert!(Instant::now() < deadline);

    assert_eq!(kept_control.list_panels().unwrap().len(), 1);
    backend.output().send(b"still-here".to_vec()).unwrap();
    assert_eq!(
        read_output(&mut kept_raw, Instant::now() + PATIENCE).unwrap(),
        b"still-here"
    );
    kept_raw.send_raw(b"still-typing").unwrap();
    backend.input_rx.recv_timeout(PATIENCE).unwrap();
    let raw = kept_control.open_reserved_attach(1, &reservation).unwrap();
    assert_eq!(raw.seed(), b"synthetic-seed");
}

#[test]
fn an_attach_token_is_redeemed_only_on_the_server_that_issued_it() {
    let backend = Arc::new(TestBackend::new());
    let broadcaster = Broadcaster::new();
    let scopes = ScopeSet::from_strings(["attach"]);
    let issuer = start_with_broadcaster(backend.clone(), scopes, broadcaster.clone());
    let other = start_with_broadcaster(backend, scopes, broadcaster);
    let mut control = Client::connect(
        &format!("ws://127.0.0.1:{}/", issuer.port()),
        "control-token",
        scopes,
    )
    .unwrap();
    let reservation = control.reserve_attach(1).unwrap();

    let elsewhere = noa_ipc::AttachResult {
        attach_url: format!("ws://127.0.0.1:{}/attach", other.port()),
        attach_token: reservation.attach_token.clone(),
        acknowledge: false,
        history: false,
    };
    assert!(matches!(
        noa_ipc::AttachClient::connect(1, &elsewhere),
        Err(ClientError::AttachHandshakeFailure)
    ));

    let raw = control.open_reserved_attach(1, &reservation).unwrap();
    assert_eq!(raw.seed(), b"synthetic-seed");
}

fn two_servers_with_one_registry() -> (Arc<TestBackend>, [noa_ipc::ServerHandle; 2]) {
    let backend = Arc::new(TestBackend::new());
    let broadcaster = Broadcaster::new();
    let scopes = ScopeSet::from_strings(["attach"]);
    let servers =
        [(); 2].map(|()| start_with_broadcaster(backend.clone(), scopes, broadcaster.clone()));
    (backend, servers)
}

fn attach_client(server: &noa_ipc::ServerHandle) -> Client {
    Client::connect(
        &format!("ws://127.0.0.1:{}/", server.port()),
        "control-token",
        ScopeSet::from_strings(["attach"]),
    )
    .unwrap()
}

fn end_of_channel(raw: &mut AttachClient) -> ClientError {
    let deadline = Instant::now() + PATIENCE;
    loop {
        if let Err(error) = read_output(raw, deadline) {
            return error;
        }
    }
}

#[test]
fn a_takeover_moves_the_pane_between_two_servers_with_one_registry() {
    let (backend, [office, home]) = two_servers_with_one_registry();
    let mut former = attach_client(&office);
    let mut former_raw = former.attach(1).unwrap();
    backend.output().send(b"for-the-former".to_vec()).unwrap();

    let mut owner = attach_client(&home);
    let reservation = owner.reserve_attach_takeover(1).unwrap();
    assert!(
        backend.outputs.lock().unwrap().is_empty(),
        "the former owner was still registered when the lease was granted"
    );
    assert!(matches!(
        former.resize_pane(1, 90, 30),
        Err(ClientError::AttachTakenOver)
    ));
    assert!(matches!(
        end_of_channel(&mut former_raw),
        ClientError::AttachTakenOver
    ));

    let mut raw = owner.open_reserved_attach(1, &reservation).unwrap();
    assert_eq!(raw.seed(), b"synthetic-seed");
    backend.output().send(b"for-the-owner".to_vec()).unwrap();
    assert_eq!(
        read_output(&mut raw, Instant::now() + PATIENCE).unwrap(),
        b"for-the-owner"
    );

    former.detach(1).unwrap();
    drop((former_raw, former));
    wait_for_connection_count(&office, 0);
    raw.send_raw(b"typed").unwrap();
    backend.input_rx.recv_timeout(PATIENCE).unwrap();
    owner.resize_pane(1, 120, 40).unwrap();
    assert_eq!(*backend.resizes.lock().unwrap(), [(1, 120, 40)]);
}

fn some_colors() -> PaneColors {
    let mut palette = Box::new([(0, 0, 0); noa_ipc::PALETTE_COLORS]);
    palette[255] = (7, 8, 255);
    PaneColors {
        background: (1, 2, 3),
        cursor: (4, 5, 6),
        foreground: (250, 251, 252),
        palette,
    }
}

#[test]
fn only_the_owner_of_a_pane_takes_what_its_programs_ask_for() {
    let (backend, [office, home]) = two_servers_with_one_registry();
    let colors = some_colors();
    let mut former = attach_client(&office);
    let refused = former.take_asks(1, &colors);
    assert!(
        matches!(refused, Err(ClientError::Rpc { code: -32007, .. })),
        "{refused:?}"
    );

    let _raw = former.attach(1).unwrap();
    former.take_asks(1, &colors).unwrap();
    assert_eq!(*backend.asks.lock().unwrap(), [(1, colors.clone())]);

    attach_client(&home).reserve_attach_takeover(1).unwrap();
    let refused = former.take_asks(1, &colors);
    assert!(
        matches!(refused, Err(ClientError::AttachTakenOver)),
        "{refused:?}"
    );
    assert_eq!(backend.asks.lock().unwrap().len(), 1);
}

#[test]
fn colors_of_another_shape_are_refused() {
    let whole = serde_json::to_value(some_colors()).unwrap();
    assert_eq!(
        serde_json::from_value::<PaneColors>(whole.clone()).unwrap(),
        some_colors()
    );
    let mut short = whole.clone();
    short["palette"].as_array_mut().unwrap().pop();
    let mut long = whole.clone();
    long["palette"]
        .as_array_mut()
        .unwrap()
        .push(json!("#000000"));
    let mut named = whole;
    named["cursor"] = json!("red");
    for wrong in [short, long, named] {
        assert!(serde_json::from_value::<PaneColors>(wrong).is_err());
    }
}

#[test]
fn the_home_directory_is_told_to_a_client_that_may_read() {
    let (_backend, handle) = start(ScopeSet::from_strings(["read", "attach"]));
    let home_for = |scopes: &[&str]| {
        let url = format!("ws://127.0.0.1:{}/", handle.port());
        let scopes = ScopeSet::from_strings(scopes.iter().copied());
        let client = Client::connect(&url, "control-token", scopes).unwrap();
        client.home_dir().map(str::to_owned)
    };
    assert_eq!(home_for(&["read"]).as_deref(), Some("/home/test"));
    assert_eq!(home_for(&["attach"]), None);
}

#[test]
fn a_takeover_closes_the_former_channel_with_its_own_reason() {
    let (_backend, handle) = start(ScopeSet::from_strings(["attach"]));
    let mut former = connect_control(handle.port(), &["attach"]);
    let (url, token) = reserve(&mut former, 2);
    let mut former_raw = connect_attach(&url, token);

    let mut owner = connect_control(handle.port(), &["attach"]);
    send_rpc(
        &mut owner,
        2,
        "noa.attach",
        json!({ "paneId": "1", "takeover": true }),
    );
    assert!(recv_json(&mut owner)["result"]["attachToken"].is_string());

    let frame = match former_raw.read().unwrap() {
        Message::Close(Some(frame)) => frame,
        other => panic!("expected close frame, got {other:?}"),
    };
    assert_eq!(frame.code, CloseCode::Policy);
    assert_eq!(frame.reason, ATTACH_TAKEN_OVER_CLOSE_REASON);
}

#[test]
fn input_of_a_former_owner_is_dropped_and_does_not_hide_the_reason() {
    let (backend, [office, home]) = two_servers_with_one_registry();
    let mut former = attach_client(&office);
    let mut former_raw = former.attach(1).unwrap();
    let (started, release) = arm(&backend.write_gate);
    former_raw.send_raw(b"accepted-before").unwrap();
    started.recv_timeout(PATIENCE).unwrap();
    for _ in 0..64 {
        former_raw.send_raw(&[b'x'; 1024]).unwrap();
    }

    let mut owner = attach_client(&home);
    let reservation = owner.reserve_attach_takeover(1).unwrap();
    release.send(()).unwrap();
    assert!(matches!(
        end_of_channel(&mut former_raw),
        ClientError::AttachTakenOver
    ));

    let mut raw = owner.open_reserved_attach(1, &reservation).unwrap();
    raw.send_raw(b"owner").unwrap();
    backend.input_rx.recv_timeout(PATIENCE).unwrap();
    let typed: Vec<_> = backend
        .inputs
        .lock()
        .unwrap()
        .iter()
        .map(|(_, _, bytes)| bytes.clone())
        .collect();
    assert_eq!(typed, [b"owner"]);
}

#[test]
fn only_a_takeover_hands_the_pane_over_to_its_new_generation() {
    let (backend, handle) = start(ScopeSet::from_strings(["attach"]));
    let mut former = attach_client(&handle);
    drop(former.attach(1).unwrap());
    former.detach(1).unwrap();
    let _former_raw = former.attach(1).unwrap();
    assert!(backend.successors.lock().unwrap().is_empty());

    let mut owner = attach_client(&handle);
    let reservation = owner.reserve_attach_takeover(1).unwrap();
    let _raw = owner.open_reserved_attach(1, &reservation).unwrap();
    let attached: Vec<_> = backend.outputs.lock().unwrap().keys().copied().collect();
    assert_eq!(attached.len(), 1);
    assert_eq!(*backend.successors.lock().unwrap(), attached);
}

#[test]
fn a_queued_resize_of_a_former_owner_is_refused() {
    let (backend, [office, home]) = two_servers_with_one_registry();
    let mut former = connect_control(office.port(), &["attach"]);
    let (url, token) = reserve(&mut former, 2);
    let _former_raw = connect_attach(&url, token);
    let (started, release) = arm(&backend.resize_gate);
    send_rpc(
        &mut former,
        3,
        "noa.resizePane",
        json!({ "paneId": "1", "cols": 90, "rows": 30 }),
    );
    started.recv_timeout(PATIENCE).unwrap();

    let mut owner = attach_client(&home);
    owner.reserve_attach_takeover(1).unwrap();
    owner.resize_pane(1, 120, 40).unwrap();
    release.send(()).unwrap();

    assert_eq!(recv_json(&mut former)["error"]["code"], -32007);
    assert_eq!(*backend.resizes.lock().unwrap(), [(1, 120, 40)]);
}

#[test]
fn a_takeover_of_an_unredeemed_reservation_makes_its_token_worthless() {
    let (_backend, [office, home]) = two_servers_with_one_registry();
    let mut former = attach_client(&office);
    let stale = former.reserve_attach(1).unwrap();
    let mut owner = attach_client(&home);
    let reservation = owner.reserve_attach_takeover(1).unwrap();

    assert!(matches!(
        former.open_reserved_attach(1, &stale),
        Err(ClientError::AttachHandshakeFailure)
    ));
    let raw = owner.open_reserved_attach(1, &reservation).unwrap();
    assert_eq!(raw.seed(), b"synthetic-seed");
}

#[test]
fn a_takeover_while_the_former_channel_opens_ends_it() {
    let (backend, [office, home]) = two_servers_with_one_registry();
    let mut former = attach_client(&office);
    let stale = former.reserve_attach(1).unwrap();
    let mut owner = attach_client(&home);
    let (started, release) = arm(&backend.open_gate);

    let (opened, reservation) = std::thread::scope(|scope| {
        let opening = scope.spawn(|| former.open_reserved_attach(1, &stale));
        started.recv_timeout(PATIENCE).unwrap();
        let reservation = owner.reserve_attach_takeover(1);
        release.send(()).unwrap();
        (opening.join().unwrap(), reservation.unwrap())
    });

    assert!(matches!(opened, Err(ClientError::AttachTakenOver)));
    assert!(backend.outputs.lock().unwrap().is_empty());
    let raw = owner.open_reserved_attach(1, &reservation).unwrap();
    assert_eq!(raw.seed(), b"synthetic-seed");
}

#[test]
fn ten_takeovers_at_once_leave_exactly_one_owner() {
    let (backend, servers) = two_servers_with_one_registry();
    let mut first = attach_client(&servers[0]);
    let mut first_raw = first.attach(1).unwrap();
    let gate = std::sync::Barrier::new(10);
    let mut clients: Vec<Client> = (0..10).map(|i| attach_client(&servers[i % 2])).collect();

    let opened: Vec<Result<AttachClient, ClientError>> = std::thread::scope(|scope| {
        let racing: Vec<_> = clients
            .iter_mut()
            .map(|client| {
                scope.spawn(|| {
                    gate.wait();
                    let reservation = client.reserve_attach_takeover(1).unwrap();
                    client.open_reserved_attach(1, &reservation)
                })
            })
            .collect();
        racing
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .collect()
    });

    assert!(matches!(
        end_of_channel(&mut first_raw),
        ClientError::AttachTakenOver
    ));
    assert_eq!(backend.outputs.lock().unwrap().len(), 1);
    backend.output().send(b"for-the-owner".to_vec()).unwrap();
    let mut owners = 0;
    for result in opened {
        let end = match result {
            Ok(mut raw) => match read_output(&mut raw, Instant::now() + PATIENCE) {
                Ok(bytes) => {
                    assert_eq!(bytes, b"for-the-owner");
                    owners += 1;
                    continue;
                }
                Err(end) => end,
            },
            Err(end) => end,
        };
        assert!(
            matches!(
                end,
                ClientError::AttachTakenOver | ClientError::AttachHandshakeFailure
            ),
            "{end:?}"
        );
    }
    assert_eq!(owners, 1);
}

#[test]
fn an_attach_without_takeover_leaves_the_owner_alone_and_names_the_parameter() {
    let (backend, handle) = start(ScopeSet::from_strings(["read", "attach"]));
    let mut owner = attach_client(&handle);
    let mut raw = owner.attach(1).unwrap();
    let mut other = connect_control(handle.port(), &["attach"]);
    for (id, params) in [
        (2, json!({ "paneId": "1" })),
        (3, json!({ "paneId": "1", "takeover": false })),
        (4, json!(["1"])),
    ] {
        send_rpc(&mut other, id, "noa.attach", params);
        let error = &recv_json(&mut other)["error"];
        assert_eq!(error["code"], -32007);
        assert_eq!(error["data"], json!({ "takeover": true }));
    }
    send_rpc(
        &mut other,
        5,
        "noa.attach",
        json!({ "paneId": "1", "takeover": "yes" }),
    );
    assert_eq!(recv_json(&mut other)["error"]["code"], -32602);
    let mut reader = connect_control(handle.port(), &["read"]);
    send_rpc(
        &mut reader,
        2,
        "noa.attach",
        json!({ "paneId": "1", "takeover": true }),
    );
    assert_eq!(recv_json(&mut reader)["error"]["code"], -32003);

    raw.send_raw(b"still-typing").unwrap();
    backend.input_rx.recv_timeout(PATIENCE).unwrap();
    assert!(backend.detached.lock().unwrap().is_empty());
}

#[test]
fn a_held_pane_tells_the_name_that_its_owners_server_was_started_for() {
    let backend = Arc::new(TestBackend::new());
    let broadcaster = Broadcaster::new();
    let scopes = ScopeSet::from_strings(["attach"]);
    let home = start_with_broadcaster(backend.clone(), scopes, broadcaster.clone());
    let office = Server::start_for_client(
        "office-mbp".to_string(),
        ServerConfig {
            port: 0,
            bind_addr: ServerConfig::DEFAULT_BIND_ADDR,
            token: "control-token".to_string(),
            allowed_scopes: scopes,
            hello_deadline: ServerConfig::DEFAULT_HELLO_DEADLINE,
            handshake_timeout: ServerConfig::DEFAULT_HANDSHAKE_TIMEOUT,
            max_connections: ServerConfig::DEFAULT_MAX_CONNECTIONS,
        },
        backend,
        broadcaster,
    )
    .unwrap();
    let mut owner = attach_client(&office);
    let mut other = attach_client(&home);
    let held_by = |client: &mut Client| match client.reserve_attach(1) {
        Err(ClientError::AttachHeld {
            holder,
            can_take_over: true,
        }) => holder,
        Err(error) => panic!("{error:?}"),
        Ok(_) => panic!("the pane was free"),
    };

    owner.reserve_attach(1).unwrap();
    assert_eq!(held_by(&mut other).as_deref(), Some("office-mbp"));
    let _raw = {
        let reservation = owner.reserve_attach_takeover(1).unwrap();
        owner.open_reserved_attach(1, &reservation).unwrap()
    };
    assert_eq!(held_by(&mut other).as_deref(), Some("office-mbp"));

    other.reserve_attach_takeover(1).unwrap();
    assert_eq!(held_by(&mut owner), None);
}

#[test]
fn a_conflict_of_a_server_without_takeover_is_held_and_not_offered() {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let old_server = std::thread::spawn(move || {
        let mut socket = tungstenite::accept(listener.accept().unwrap().0).unwrap();
        for answer in [
            json!({ "result": {
                "protocolVersion": PROTOCOL_VERSION,
                "grantedScopes": ["attach"],
                "serverVersion": "0.1.0",
            } }),
            json!({ "error": { "code": -32007, "message": "pane already has an attach lease" } }),
            json!({ "error": { "code": -32002, "message": "unknown pane or window" } }),
            json!({ "error": {
                "code": -32007,
                "message": "control session does not own the current attach lease",
            } }),
        ] {
            let mut answer = answer;
            answer["jsonrpc"] = json!("2.0");
            answer["id"] = recv_request(&mut socket)["id"].clone();
            socket.send(Message::Text(answer.to_string())).unwrap();
        }
    });
    let mut client = Client::connect(
        &format!("ws://127.0.0.1:{port}/"),
        "control-token",
        ScopeSet::from_strings(["attach"]),
    )
    .unwrap();

    let held = client.reserve_attach(1).err().unwrap();
    assert!(matches!(
        held,
        ClientError::AttachHeld {
            holder: None,
            can_take_over: false
        }
    ));
    assert_eq!(held.to_string(), "the pane is held by another client");
    assert!(matches!(
        client.reserve_attach_takeover(1),
        Err(ClientError::Rpc { code: -32002, .. })
    ));
    assert!(matches!(
        client.resize_pane(1, 80, 24),
        Err(ClientError::Rpc { code: -32007, .. })
    ));
    old_server.join().unwrap();
}

#[test]
fn a_former_owner_is_told_of_the_takeover_after_its_channel_and_its_successor_are_gone() {
    let (backend, [office, home]) = two_servers_with_one_registry();
    let mut former = attach_client(&office);
    let mut former_raw = former.attach(1).unwrap();
    let mut owner = attach_client(&home);
    owner.reserve_attach_takeover(1).unwrap();
    assert!(matches!(
        end_of_channel(&mut former_raw),
        ClientError::AttachTakenOver
    ));
    drop(former_raw);
    let deadline = Instant::now() + PATIENCE;
    while office.active_connection_count() > 1 {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    owner.detach(1).unwrap();

    assert!(matches!(
        former.resize_pane(1, 90, 30),
        Err(ClientError::AttachTakenOver)
    ));
    let _raw = former.attach(1).unwrap();
    former.resize_pane(1, 90, 30).unwrap();
    former.detach(1).unwrap();
    assert!(matches!(
        former.resize_pane(1, 91, 31),
        Err(ClientError::Rpc { code: -32007, .. })
    ));
    assert_eq!(*backend.resizes.lock().unwrap(), [(1, 90, 30)]);
}

#[test]
fn a_takeover_whose_handover_fails_is_an_error_and_holds_nothing() {
    let (backend, handle) = start(ScopeSet::from_strings(["attach"]));
    let mut former = attach_client(&handle);
    former.reserve_attach(1).unwrap();
    let mut caller = attach_client(&handle);
    backend
        .closes_before_hand_over
        .store(true, Ordering::SeqCst);
    assert!(matches!(
        caller.reserve_attach_takeover(1),
        Err(ClientError::Rpc { code: -32004, .. })
    ));

    backend.closed.lock().unwrap().clear();
    let mut other = attach_client(&handle);
    let raw = other.attach(1).unwrap();
    assert_eq!(raw.seed(), b"synthetic-seed");
}

#[test]
fn opening_an_old_reservation_keeps_the_newer_one_of_the_same_client() {
    let (_backend, handle) = start(ScopeSet::from_strings(["attach"]));
    let mut client = attach_client(&handle);
    let old = client.reserve_attach(1).unwrap();
    let new = client.reserve_attach_takeover(1).unwrap();
    assert!(matches!(
        client.open_reserved_attach(1, &old),
        Err(ClientError::AttachHandshakeFailure)
    ));
    let raw = client.open_reserved_attach(1, &new).unwrap();
    assert_eq!(raw.seed(), b"synthetic-seed");
}

#[test]
fn dropping_a_server_releases_leases_while_a_request_is_still_running() {
    let _qa_guard = QA_TEST_LOCK.lock().unwrap();
    let backend = Arc::new(TestBackend::new());
    let broadcaster = Broadcaster::new();
    let scopes = ScopeSet::from_strings(["read", "attach"]);
    let kept = start_with_broadcaster(backend.clone(), scopes, broadcaster.clone());
    let dropped = start_with_broadcaster(backend.clone(), scopes, broadcaster);
    let mut kept_control = connect_control(kept.port(), &["attach"]);
    let mut dropped_control = connect_control(dropped.port(), &["read", "attach"]);
    reserve(&mut dropped_control, 2);

    let (started_tx, started_rx) = bounded(1);
    let (release_tx, release_rx) = bounded(1);
    *backend.list_gate.lock().unwrap() = Some((started_tx, release_rx));
    send_rpc(&mut dropped_control, 3, "noa.listPanels", json!({}));
    started_rx.recv_timeout(PATIENCE).unwrap();

    let deadline = Instant::now() + RELEASE_LIMIT;
    drop(dropped);
    wait_for_detach(&backend, deadline);
    let (url, token) = reserve(&mut kept_control, 2);
    assert!(Instant::now() < deadline);
    let _raw = connect_attach(&url, token);
    release_tx.send(()).unwrap();
}

#[test]
fn dropping_a_server_releases_leases_while_a_raw_channel_is_still_opening() {
    let _qa_guard = QA_TEST_LOCK.lock().unwrap();
    let backend = Arc::new(TestBackend::new());
    let broadcaster = Broadcaster::new();
    let scopes = ScopeSet::from_strings(["attach"]);
    let kept = start_with_broadcaster(backend.clone(), scopes, broadcaster.clone());
    let dropped = start_with_broadcaster(backend.clone(), scopes, broadcaster);
    let mut kept_control = connect_control(kept.port(), &["attach"]);
    let mut dropped_control = connect_control(dropped.port(), &["attach"]);
    reserve_pane(&mut dropped_control, 2, 1);
    let (stale_url, stale_token) = reserve_pane(&mut dropped_control, 3, 2);

    let (started_tx, started_rx) = bounded(1);
    let (release_tx, release_rx) = bounded(1);
    *backend.open_gate.lock().unwrap() = Some((started_tx, release_rx));
    let mut stale_raw = connect(&stale_url);
    stale_raw
        .send(Message::Binary(stale_token.into_bytes()))
        .unwrap();
    started_rx.recv_timeout(PATIENCE).unwrap();

    let deadline = Instant::now() + RELEASE_LIMIT;
    drop(dropped);
    wait_for_detach(&backend, deadline);
    wait_for_detach(&backend, deadline);
    let (first_url, first_token) = reserve_pane(&mut kept_control, 2, 1);
    let (second_url, second_token) = reserve_pane(&mut kept_control, 3, 2);
    assert!(Instant::now() < deadline);
    let _first_raw = connect_attach(&first_url, first_token);
    let mut second_raw = connect_attach(&second_url, second_token);

    release_tx.send(()).unwrap();
    wait_for_detach(&backend, Instant::now() + PATIENCE);
    let mut registered = backend
        .outputs
        .lock()
        .unwrap()
        .keys()
        .map(|&(pane, _)| pane)
        .collect::<Vec<_>>();
    registered.sort_unstable();
    assert_eq!(registered, [1, 2], "the stopped server left its output");
    second_raw
        .send(Message::Binary(b"still-typing".to_vec()))
        .unwrap();
    backend.input_rx.recv_timeout(PATIENCE).unwrap();
}

#[test]
fn dropping_a_server_releases_leases_of_clients_that_stopped_reading() {
    let _qa_guard = QA_TEST_LOCK.lock().unwrap();
    let (backend, handle) = start(ScopeSet::from_strings(["read", "attach"]));
    *backend.pane_name.lock().unwrap() = "x".repeat(900 * 1024);
    let mut control = connect_control(handle.port(), &["read", "attach"]);
    reserve(&mut control, 2);
    for id in 3..67 {
        send_rpc(&mut control, id, "noa.listPanels", json!({}));
    }
    wait_until_replies_stall(&backend);

    let deadline = Instant::now() + RELEASE_LIMIT;
    drop(handle);
    wait_for_detach(&backend, deadline);
    assert_eq!(backend.detached.lock().unwrap()[0].0, 1);
}

#[test]
fn attach_added_processing_latency_stays_below_one_millisecond() {
    let _qa_guard = QA_TEST_LOCK.lock().unwrap();
    let (backend, handle) = start(ScopeSet::from_strings(["attach"]));
    let mut control = connect_control(handle.port(), &["attach"]);
    let (url, token) = reserve(&mut control, 2);
    let mut raw = connect_attach(&url, token);
    set_read_timeout(&mut raw, Duration::from_secs(2));

    const WARMUP_SAMPLES: usize = 64;
    const MEASURED_SAMPLES: usize = 512;
    const INPUT: &[u8] = b"latency-input";
    const OUTPUT: &[u8] = b"\x1b[38;5;42mlatency-output\x1b[0m\r\n";

    let mut input_latencies = Vec::with_capacity(MEASURED_SAMPLES);
    for sample in 0..WARMUP_SAMPLES + MEASURED_SAMPLES {
        let started = Instant::now();
        raw.send(Message::Binary(INPUT.to_vec())).unwrap();
        let backend_write = backend
            .input_rx
            .recv_timeout(Duration::from_secs(2))
            .unwrap();
        if sample >= WARMUP_SAMPLES {
            input_latencies.push(backend_write.duration_since(started));
        }
    }

    let output = backend.output();
    let mut feed_sink = Vec::with_capacity((WARMUP_SAMPLES + MEASURED_SAMPLES) * OUTPUT.len());
    let mut receive_feed_latencies = Vec::with_capacity(MEASURED_SAMPLES);
    for sample in 0..WARMUP_SAMPLES + MEASURED_SAMPLES {
        output.send(OUTPUT.to_vec()).unwrap();
        // Socket readiness is awaited outside the measured region. The
        // budget is noa-added receive/decode/feed work, not network wait.
        wait_until_readable(&mut raw);
        let started = Instant::now();
        let received = read_binary(&mut raw);
        feed_sink.extend_from_slice(&received);
        let elapsed = started.elapsed();
        assert_eq!(received, OUTPUT);
        if sample >= WARMUP_SAMPLES {
            receive_feed_latencies.push(elapsed);
        }
    }
    std::hint::black_box(&feed_sink);

    let (input_mean, input_p95) = latency_stats(&input_latencies);
    let (feed_mean, feed_p95) = latency_stats(&receive_feed_latencies);
    let budget = Duration::from_millis(1);
    assert!(
        input_mean < budget && input_p95 < budget,
        "input receipt to backend write exceeded budget: mean={input_mean:?}, p95={input_p95:?}"
    );
    assert!(
        feed_mean < budget && feed_p95 < budget,
        "raw receive/feed equivalent exceeded budget: mean={feed_mean:?}, p95={feed_p95:?}"
    );
}

#[test]
fn normal_receiver_delivers_fifty_mib_in_order_without_disconnect() {
    let _qa_guard = QA_TEST_LOCK.lock().unwrap();
    let (backend, handle) = start(ScopeSet::from_strings(["attach"]));
    let mut control = connect_control(handle.port(), &["attach"]);
    let (url, token) = reserve(&mut control, 2);
    let mut raw = connect_attach(&url, token);
    set_read_timeout(&mut raw, Duration::from_secs(5));

    const CHUNK_BYTES: usize = 64 * 1024;
    const CHUNK_COUNT: usize = 800;
    // 64 KiB every 6.25 ms = 10 MiB/s. Sending 800 chunks therefore holds
    // that rate for five seconds rather than proving only an equivalent
    // burst volume.
    const CHUNK_INTERVAL: Duration = Duration::from_micros(6_250);
    const TRANSFER_DEADLINE: Duration = Duration::from_secs(30);
    assert_eq!(CHUNK_BYTES * CHUNK_COUNT, 50 * 1024 * 1024);

    let output = backend.output();
    let started = Instant::now();
    let sender = std::thread::spawn(move || {
        let pacing_origin = Instant::now();
        for index in 0..CHUNK_COUNT {
            output
                .send(load_chunk(index, CHUNK_BYTES))
                .expect("normal receiver must not trigger disconnect-on-overflow");
            let next = pacing_origin + CHUNK_INTERVAL * (index as u32 + 1);
            let remaining = next.saturating_duration_since(Instant::now());
            if !remaining.is_zero() {
                std::thread::sleep(remaining);
            }
        }
    });

    for index in 0..CHUNK_COUNT {
        let received = read_binary(&mut raw);
        let expected = load_chunk(index, CHUNK_BYTES);
        assert!(received == expected, "load chunk {index} was out of order");
    }
    sender.join().unwrap();

    // The 30-second bound is deliberately a generous CI liveness watchdog
    // rather than a noisy micro-benchmark threshold; fixed-rate duration and
    // byte equality/order are the main gates.
    assert!(
        started.elapsed() < TRANSFER_DEADLINE,
        "50 MiB loopback transfer exceeded the CI liveness deadline"
    );

    raw.send(Message::Binary(b"connection-still-live".to_vec()))
        .unwrap();
    backend
        .input_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("raw attach disconnected after sustained transfer");
}

/// Idle wakeups/CPU of one attached connection, plus output and input latency
/// and flood throughput. A report, not an assertion (timing depends on the
/// machine); run with `--release --ignored --nocapture`.
#[test]
#[ignore]
fn attach_perf_report() {
    let _lock = QA_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    fn rusage() -> (i64, f64) {
        let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
        unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) };
        let cpu = usage.ru_utime.tv_sec as f64
            + usage.ru_utime.tv_usec as f64 * 1e-6
            + usage.ru_stime.tv_sec as f64
            + usage.ru_stime.tv_usec as f64 * 1e-6;
        (usage.ru_nvcsw + usage.ru_nivcsw, cpu)
    }
    fn percentiles(label: &str, mut samples: Vec<Duration>) {
        samples.sort();
        let at = |pct: usize| samples[(samples.len() - 1) * pct / 100];
        println!(
            "{label}: p50={:?} p95={:?} p99={:?}",
            at(50),
            at(95),
            at(99)
        );
    }

    let (backend, handle) = start(ScopeSet::from_strings(["attach"]));
    let mut control = connect_control(handle.port(), &["attach"]);
    let (url, token) = reserve(&mut control, 2);
    let mut raw = connect_attach(&url, token);
    let output = backend.output();

    let idle = Duration::from_secs(5);
    let (switches, cpu) = rusage();
    std::thread::sleep(idle);
    let (switches_after, cpu_after) = rusage();
    println!(
        "idle: {:.0} ctx-switches/s, {:.3}% of a core",
        (switches_after - switches) as f64 / idle.as_secs_f64(),
        (cpu_after - cpu) / idle.as_secs_f64() * 100.0
    );

    set_read_timeout(&mut raw, Duration::from_secs(5));
    let mut samples = Vec::new();
    for _ in 0..2000 {
        std::thread::sleep(Duration::from_micros(300));
        let start = Instant::now();
        output.send(vec![b'x'; 64]).unwrap();
        read_binary(&mut raw);
        samples.push(start.elapsed());
    }
    percentiles("output latency (idle queue)", samples);

    let mut samples = Vec::new();
    for _ in 0..2000 {
        std::thread::sleep(Duration::from_micros(300));
        let start = Instant::now();
        raw.send(Message::Binary(vec![b'k'])).unwrap();
        backend
            .input_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        samples.push(start.elapsed());
    }
    percentiles("input latency", samples);

    let total = 256usize << 20;
    let chunk = vec![b'y'; 16 * 1024];
    let sender = output.clone();
    let start = Instant::now();
    let producer = std::thread::spawn(move || {
        let mut sent = 0;
        while sent < total {
            sender.send(chunk.clone()).unwrap();
            sent += chunk.len();
        }
    });
    let (mut received, cpu_start) = (0usize, rusage().1);
    while received < total {
        received += read_binary(&mut raw).len();
    }
    let elapsed = start.elapsed();
    producer.join().unwrap();
    println!(
        "flood: {:.0} MiB/s, {:.2} core-seconds per GiB",
        received as f64 / (1 << 20) as f64 / elapsed.as_secs_f64(),
        (rusage().1 - cpu_start) / (received as f64 / (1u64 << 30) as f64)
    );

    // Input fairness: the keystroke path while output floods the connection.
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let producer = std::thread::spawn({
        let (stop, sender) = (stop.clone(), output.clone());
        move || {
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                sender.send(vec![b'z'; 16 * 1024]).unwrap();
            }
        }
    });
    let mut samples = Vec::new();
    let mut next_key = Instant::now();
    let flood_until = Instant::now() + Duration::from_secs(4);
    while Instant::now() < flood_until {
        read_binary(&mut raw);
        if Instant::now() >= next_key {
            let start = Instant::now();
            raw.send(Message::Binary(vec![b'k'])).unwrap();
            while backend.input_rx.try_recv().is_err() {
                read_binary(&mut raw);
            }
            samples.push(start.elapsed());
            next_key = Instant::now() + Duration::from_millis(5);
        }
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    while !producer.is_finished() {
        read_binary(&mut raw);
    }
    producer.join().unwrap();
    percentiles("input latency during flood", samples);
}

const RECORD_BYTES: usize = 4 * 1024;
const FIRST_SEED: &[u8] = b"synthetic-seed";

struct RecordViewer {
    raw: AttachClient,
    shown_records: usize,
    repaints: usize,
}

impl RecordViewer {
    fn attach(control: &mut Client) -> Self {
        let reservation = control
            .reserve_attach_acknowledged_if_supported(1, false)
            .unwrap();
        assert!(reservation.acknowledge);
        let mut raw = control.open_reserved_attach(1, &reservation).unwrap();
        assert_eq!(raw.take_seed(), FIRST_SEED);
        raw.applied(FIRST_SEED.len()).unwrap();
        raw.acknowledge().unwrap();
        Self {
            raw,
            shown_records: 0,
            repaints: 0,
        }
    }

    fn apply_one(&mut self) {
        match self.raw.poll_output().unwrap() {
            None | Some(AttachOutput::RepaintAnnounced) => self.raw.acknowledge().unwrap(),
            Some(AttachOutput::Live(record)) => {
                assert!(
                    record == load_chunk(self.shown_records, RECORD_BYTES),
                    "record {} did not follow",
                    self.shown_records
                );
                self.shown_records += 1;
                self.raw.applied(record.len()).unwrap();
            }
            Some(AttachOutput::Repaint {
                seed, cols, rows, ..
            }) => {
                assert_eq!((cols, rows), (80, 24));
                let seeded = usize::from_le_bytes(seed[..].try_into().unwrap());
                assert!(seeded > self.shown_records, "the seed shows nothing new");
                self.shown_records = seeded;
                self.repaints += 1;
                self.raw.applied(seed.len()).unwrap();
            }
        }
    }

    fn apply_until(&mut self, mut is_done: impl FnMut(&Self) -> bool) {
        let deadline = Instant::now() + PATIENCE;
        while !is_done(self) {
            assert!(Instant::now() < deadline, "the viewer never caught up");
            self.apply_one();
        }
    }
}

fn records_that_fit_without_an_acknowledgement() -> usize {
    ATTACH_UNACKNOWLEDGED_LIMIT_BYTES as usize / RECORD_BYTES
}

fn leave_behind(backend: &TestBackend) -> usize {
    let records = 2 * records_that_fit_without_an_acknowledgement();
    for _ in 0..records {
        backend.write_record();
    }
    records
}

#[test]
fn output_resumes_from_exactly_the_seed_however_often_the_viewer_falls_behind() {
    let _qa_guard = QA_TEST_LOCK.lock().unwrap();
    let (backend, server) = start(ScopeSet::from_strings(["attach"]));
    let mut control = attach_client(&server);
    let mut viewer = RecordViewer::attach(&mut control);
    let flooding = Arc::new(AtomicBool::new(true));
    let writer = std::thread::spawn({
        let backend = backend.clone();
        let flooding = flooding.clone();
        move || {
            while flooding.load(Ordering::SeqCst) {
                backend.write_record();
            }
            *backend.written_records.lock().unwrap()
        }
    });

    viewer.apply_until(|viewer| viewer.repaints == 5);
    flooding.store(false, Ordering::SeqCst);
    let written = writer.join().unwrap();

    viewer.apply_until(|viewer| viewer.shown_records == written);
    let reseeds = backend.reseeds.lock().unwrap();
    for pair in reseeds.windows(2) {
        let apart = pair[1] - pair[0];
        assert!(apart >= Duration::from_millis(50), "{apart:?} apart");
    }
}

#[test]
fn output_within_the_limit_goes_out_without_any_acknowledgement() {
    let (backend, server) = start(ScopeSet::from_strings(["attach"]));
    let mut control = attach_client(&server);
    let mut viewer = RecordViewer::attach(&mut control);
    let deadline = Instant::now() + PATIENCE;
    for index in 0..records_that_fit_without_an_acknowledgement() {
        backend.write_record();
        let record = read_output(&mut viewer.raw, deadline).unwrap();
        assert!(record == load_chunk(index, RECORD_BYTES), "record {index}");
    }
    assert!(backend.reseeds.lock().unwrap().is_empty());
}

#[test]
fn a_seed_waits_until_little_is_unapplied_and_the_terminal_can_give_one() {
    let (backend, server) = start(ScopeSet::from_strings(["attach"]));
    let mut control = attach_client(&server);
    let mut viewer = RecordViewer::attach(&mut control);
    let written = leave_behind(&backend);
    backend.refusals_to_reseed.store(3, Ordering::SeqCst);

    viewer.apply_until(|viewer| viewer.shown_records == written);
    assert_eq!(viewer.repaints, 1);
    assert_eq!(backend.refusals_to_reseed.load(Ordering::SeqCst), 0);
    backend.write_record();
    viewer.apply_until(|viewer| viewer.shown_records == written + 1);
    assert_eq!(viewer.repaints, 1);
}

fn connect_acknowledged(control: &mut Socket, id: i64) -> Socket {
    send_rpc(
        control,
        id,
        "noa.attach",
        json!({ "paneId": "1", "acknowledge": true }),
    );
    let result = recv_json(control)["result"].clone();
    assert_eq!(result["acknowledge"], true);
    let token = result["attachToken"].as_str().unwrap().to_string();
    connect_attach(result["attachUrl"].as_str().unwrap(), token)
}

#[test]
fn a_wrong_acknowledgement_ends_the_channel_as_a_protocol_error() {
    let (backend, server) = start(ScopeSet::from_strings(["attach"]));
    let mut control = connect_control(server.port(), &["attach"]);
    let seed = FIRST_SEED.len();
    let claims = |applied: usize| json!({ "applied": applied }).to_string();
    let wrong = [
        vec!["applied".to_string()],
        vec!["{}".to_string()],
        vec!["[0]".to_string()],
        vec![json!({ "applied": -1 }).to_string()],
        vec![claims(seed + 1)],
        vec![claims(seed), claims(seed - 1)],
    ];
    for (id, frames) in (2..).zip(wrong) {
        let mut raw = connect_acknowledged(&mut control, id);
        for frame in &frames {
            raw.send(Message::Text(frame.clone())).unwrap();
        }
        let frame = match raw.read().unwrap() {
            Message::Close(Some(frame)) => frame,
            other => panic!("{frames:?} was answered with {other:?}"),
        };
        assert_eq!(frame.code, CloseCode::Protocol, "{frames:?}");
        assert_eq!(frame.reason, ATTACH_ACKNOWLEDGEMENT_CLOSE_REASON);
        drop(raw);
        wait_for_detach(&backend, Instant::now() + PATIENCE);
    }
}

#[test]
fn a_viewer_that_asks_for_it_gets_a_repaint_although_it_is_not_behind() {
    let (backend, server) = start(ScopeSet::from_strings(["attach"]));
    let mut control = attach_client(&server);
    let mut viewer = RecordViewer::attach(&mut control);
    backend.write_record();
    viewer.apply_until(|viewer| viewer.shown_records == 1);

    viewer.raw.ask_for_a_repaint(0).unwrap();
    let deadline = Instant::now() + PATIENCE;
    let repaint = loop {
        assert!(Instant::now() < deadline, "no repaint came");
        match viewer.raw.poll_output().unwrap() {
            None | Some(AttachOutput::RepaintAnnounced) => {}
            Some(output) => break output,
        }
    };
    let AttachOutput::Repaint { seed, .. } = repaint else {
        panic!("{repaint:?}");
    };
    assert_eq!(seed, 1usize.to_le_bytes());
}

#[test]
fn a_viewer_that_applied_nothing_gets_one_repaint_when_it_asks_for_it() {
    let (backend, server) = start(ScopeSet::from_strings(["attach"]));
    let mut control = attach_client(&server);
    let mut viewer = RecordViewer::attach(&mut control);
    let input_after_the_acknowledgement = b"x";
    viewer
        .raw
        .send_raw(input_after_the_acknowledgement)
        .unwrap();
    backend.input_rx.recv_timeout(PATIENCE).unwrap();
    let written = leave_behind(&backend);
    let deadline = Instant::now() + PATIENCE;
    let mut unapplied = 0;
    while unapplied as u64 <= ATTACH_UNACKNOWLEDGED_LIMIT_BYTES {
        unapplied += read_output(&mut viewer.raw, deadline).unwrap().len();
    }

    viewer.raw.ask_for_a_repaint(unapplied).unwrap();
    viewer.apply_until(|viewer| viewer.shown_records == written);
    backend.write_record();
    viewer.apply_until(|viewer| viewer.shown_records == written + 1);
    assert_eq!(viewer.repaints, 1);
}

#[test]
fn input_arrives_while_the_viewer_reads_nothing() {
    let (backend, server) = start(ScopeSet::from_strings(["attach"]));
    *backend.seed.lock().unwrap() = vec![b's'; 32 * 1024 * 1024];
    let mut control = attach_client(&server);
    let reservation = control
        .reserve_attach_acknowledged_if_supported(1, false)
        .unwrap();
    let mut raw = connect(&reservation.attach_url);
    raw.send(Message::Binary(reservation.attach_token.into_bytes()))
        .unwrap();
    wait_until_readable(&mut raw);
    leave_behind(&backend);

    for key in [b"\x03", b"q"] {
        raw.send(Message::Binary(key.to_vec())).unwrap();
        backend.input_rx.recv_timeout(PATIENCE).unwrap();
        assert_eq!(backend.inputs.lock().unwrap().last().unwrap().2, key);
    }
}

#[test]
fn a_channel_that_is_behind_can_be_resized_taken_over_and_detached() {
    let (backend, server) = start(ScopeSet::from_strings(["attach"]));
    let mut former = attach_client(&server);
    let mut former_viewer = RecordViewer::attach(&mut former);
    leave_behind(&backend);
    former.resize_pane(1, 100, 30).unwrap();
    assert_eq!(backend.resizes.lock().unwrap().as_slice(), [(1, 100, 30)]);

    let mut owner = attach_client(&server);
    let reservation = owner
        .reserve_attach_acknowledged_if_supported(1, true)
        .unwrap();
    assert!(matches!(
        end_of_channel(&mut former_viewer.raw),
        ClientError::AttachTakenOver
    ));

    let mut raw = owner.open_reserved_attach(1, &reservation).unwrap();
    leave_behind(&backend);
    owner.detach(1).unwrap();
    end_of_channel(&mut raw);
    RecordViewer::attach(&mut owner);
}

#[test]
fn a_server_that_stops_releases_a_channel_that_is_behind() {
    let _qa_guard = QA_TEST_LOCK.lock().unwrap();
    let (backend, server) = start(ScopeSet::from_strings(["attach"]));
    let mut control = attach_client(&server);
    let mut viewer = RecordViewer::attach(&mut control);
    leave_behind(&backend);

    let deadline = Instant::now() + RELEASE_LIMIT;
    drop(server);
    wait_for_detach(&backend, deadline);
    end_of_channel(&mut viewer.raw);
}

#[test]
fn a_viewer_that_does_not_ask_to_acknowledge_keeps_the_old_rules() {
    let _qa_guard = QA_TEST_LOCK.lock().unwrap();
    let (backend, server) = start(ScopeSet::from_strings(["attach"]));
    let mut control = connect_control(server.port(), &["attach"]);
    send_rpc(&mut control, 2, "noa.attach", json!({ "paneId": "1" }));
    let result = recv_json(&mut control)["result"].clone();
    let keys: Vec<&String> = result.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["attachToken", "attachUrl"]);
    let token = result["attachToken"].as_str().unwrap().to_string();
    let mut raw = connect_attach(result["attachUrl"].as_str().unwrap(), token);

    const MORE_THAN_THE_SOCKETS_AND_THE_QUEUE_HOLD: usize = 64 * 1024 * 1024 / RECORD_BYTES;
    let output = backend.output();
    let accepted = (0..MORE_THAN_THE_SOCKETS_AND_THE_QUEUE_HOLD)
        .take_while(|index| output.send(load_chunk(*index, RECORD_BYTES)).is_ok())
        .count();
    assert!(accepted > records_that_fit_without_an_acknowledgement());
    assert!(accepted < MORE_THAN_THE_SOCKETS_AND_THE_QUEUE_HOLD);
    assert!(backend.reseeds.lock().unwrap().is_empty());
    for index in 0..records_that_fit_without_an_acknowledgement() + 1 {
        let record = read_binary(&mut raw);
        assert!(record == load_chunk(index, RECORD_BYTES), "record {index}");
    }
}

#[test]
fn a_text_frame_ends_a_channel_without_acknowledgements_as_before() {
    let (_backend, server) = start(ScopeSet::from_strings(["attach"]));
    let mut control = connect_control(server.port(), &["attach"]);
    let (url, token) = reserve(&mut control, 2);
    let mut raw = connect_attach(&url, token);
    raw.send(Message::Text(json!({ "applied": 0 }).to_string()))
        .unwrap();
    assert!(matches!(
        raw.read().unwrap(),
        Message::Close(Some(frame)) if frame.reason == ATTACH_HANDSHAKE_CLOSE_REASON
    ));
}

fn seed_histories(viewer: &mut AttachClient) -> [Option<HistoryPosition>; 2] {
    let first = viewer.seed_history();
    viewer.take_seed();
    viewer.applied(FIRST_SEED.len()).unwrap();
    viewer.ask_for_a_repaint(0).unwrap();
    let deadline = Instant::now() + PATIENCE;
    loop {
        assert!(Instant::now() < deadline, "no repaint came");
        if let Some(AttachOutput::Repaint { history, .. }) = viewer.poll_output().unwrap() {
            return [first, history];
        }
    }
}

#[test]
fn every_seed_tells_its_position_to_a_viewer_that_asks_a_host_that_knows_it() {
    for (host_knows, viewer_asks) in [(true, true), (true, false), (false, true)] {
        let (backend, server) = start(ScopeSet::from_strings(["attach"]));
        backend
            .names_styled_history
            .store(host_knows, Ordering::SeqCst);
        *backend.written_records.lock().unwrap() = 3;
        let mut control = attach_client(&server);
        let reservation = if viewer_asks {
            control.reserve_attach_with_history_if_supported(1, false)
        } else {
            control.reserve_attach_acknowledged_if_supported(1, false)
        }
        .unwrap();
        assert!(reservation.acknowledge);
        assert_eq!(reservation.history, host_knows && viewer_asks);
        let mut viewer = control.open_reserved_attach(1, &reservation).unwrap();

        let told = [0, 3].map(|records| reservation.history.then(|| history_after(records)));
        assert_eq!(seed_histories(&mut viewer), told);
    }
}

#[test]
fn a_page_of_history_arrives_whole_for_a_client_that_may_read() {
    let (backend, server) = start(ScopeSet::from_strings(["read", "attach"]));
    let url = format!("ws://127.0.0.1:{}", server.port());
    let connect =
        |scope| Client::connect(&url, "control-token", ScopeSet::from_strings([scope])).unwrap();
    let before = history_after(900);
    let largest = HistoryAnswer::Page(StyledRows {
        first: 17,
        encoded: load_chunk(5, MAX_HISTORY_PAGE_BYTES),
    });
    let too_large = HistoryAnswer::Page(StyledRows {
        first: 17,
        encoded: vec![0; MAX_HISTORY_PAGE_BYTES + 1],
    });
    *backend.history_answers.lock().unwrap() = vec![
        too_large,
        HistoryAnswer::AnotherSpace,
        HistoryAnswer::NothingOlder,
        largest.clone(),
    ];

    let refused = connect("attach").get_history(1, before).unwrap_err();
    assert!(matches!(refused, ClientError::Rpc { code: -32003, .. }));
    assert!(backend.history_asked.lock().unwrap().is_empty());

    let mut reader = connect("read");
    for answer in [
        largest,
        HistoryAnswer::NothingOlder,
        HistoryAnswer::AnotherSpace,
    ] {
        assert_eq!(reader.get_history(1, before).unwrap(), answer);
    }
    assert_eq!(*backend.history_asked.lock().unwrap(), [(1, before); 3]);
    for _ in ["too large", "no such pane"] {
        let refused = reader.get_history(1, before).unwrap_err();
        assert!(matches!(refused, ClientError::Rpc { .. }), "{refused:?}");
    }
}

#[test]
fn the_position_in_a_request_for_history_is_checked() {
    let (backend, server) = start(ScopeSet::from_strings(["read"]));
    let mut control = connect_control(server.port(), &["read"]);
    let wrong = [
        json!(["1", "2", 3]),
        json!({ "paneId": "1", "space": "2" }),
        json!({ "paneId": "1", "space": "2", "end": -1 }),
        json!({ "paneId": "1", "space": "x", "end": 1 }),
    ];
    for (id, params) in (2..).zip(wrong) {
        send_rpc(&mut control, id, "noa.getHistory", params.clone());
        assert_eq!(
            recv_json(&mut control)["error"]["code"],
            -32602,
            "{params:?}"
        );
    }
    assert!(backend.history_asked.lock().unwrap().is_empty());
}
