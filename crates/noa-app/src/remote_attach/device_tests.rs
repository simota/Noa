use std::io;
use std::net::{Shutdown, TcpStream};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;

use noa_ipc::backend::{GridResult, IpcBackend, PaneRef, TextResult, WindowRef};
use noa_ipc::{AttachOutputSender, Broadcaster, IpcError, Scope, ScopeSet, Server, ServerConfig};

use super::device::{DeviceLink, LinkAccess};
use super::*;

const PATIENCE: Duration = Duration::from_secs(30);
const PANE: u64 = 7;

fn wait_until(what: &str, mut predicate: impl FnMut() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !predicate() {
        assert!(Instant::now() < deadline, "never happened: {what}");
        std::thread::yield_now();
    }
}

#[derive(Default)]
struct FakeLink {
    access: Mutex<Option<(PathBuf, String)>>,
    wakes: Mutex<Vec<Sender<()>>>,
    asked_while_down: AtomicUsize,
}

impl FakeLink {
    fn down() -> Arc<Self> {
        Arc::default()
    }

    fn up(socket: &str, token: &str) -> Arc<Self> {
        let link = Self::down();
        link.come_up(socket, token);
        link
    }

    fn come_up(&self, socket: impl Into<PathBuf>, token: &str) {
        *self.access.lock() = Some((socket.into(), token.to_string()));
        self.announce_change();
    }

    fn go_down(&self) {
        *self.access.lock() = None;
        self.announce_change();
    }

    fn announce_change(&self) {
        for wake in self.wakes.lock().iter() {
            let _ = wake.try_send(());
        }
    }

    fn asked_while_down(&self) -> usize {
        self.asked_while_down.load(Ordering::Acquire)
    }
}

impl DeviceLink for FakeLink {
    fn access_if_up(&self) -> Option<LinkAccess> {
        let access = self.access.lock().clone();
        if access.is_none() {
            self.asked_while_down.fetch_add(1, Ordering::AcqRel);
        }
        access.map(|(socket, token)| LinkAccess {
            socket,
            token: RemoteToken::new(token).unwrap(),
        })
    }

    fn wake_on_change(&self, wake: Sender<()>) {
        self.wakes.lock().push(wake);
    }
}

fn target(link: &Arc<FakeLink>) -> RemoteTarget {
    RemoteTarget::Device {
        device: "home-mini".parse().unwrap(),
        link: link.clone(),
        pane_id: PANE,
    }
}

#[derive(Clone)]
struct TickClock {
    waits: Arc<Mutex<Vec<Duration>>>,
    ticks: Receiver<()>,
}

impl TickClock {
    fn new() -> (Self, Sender<()>) {
        let (tick, ticks) = crossbeam_channel::unbounded();
        let clock = Self {
            waits: Arc::default(),
            ticks,
        };
        (clock, tick)
    }

    fn waits(&self) -> Vec<Duration> {
        self.waits.lock().clone()
    }
}

impl Clock for TickClock {
    fn wait(&self, delay: Duration, wake_rx: &Receiver<()>) -> bool {
        self.waits.lock().push(delay);
        crossbeam_channel::select! {
            recv(self.ticks) -> tick => tick.is_ok(),
            recv(wake_rx) -> _ => false,
        }
    }
}

#[derive(Clone)]
struct SilentNotifier;

impl ConnectionNotifier for SilentNotifier {
    fn redraw(&self) {}
}

#[derive(Clone)]
struct FakeSockets {
    link: Arc<FakeLink>,
    refuse: Arc<AtomicBool>,
    attempts: Arc<Mutex<Vec<(PathBuf, String)>>>,
    reserved: Arc<Mutex<Vec<u64>>>,
}

impl FakeSockets {
    fn new(link: &Arc<FakeLink>, refuse: bool) -> Self {
        Self {
            link: link.clone(),
            refuse: Arc::new(AtomicBool::new(refuse)),
            attempts: Arc::default(),
            reserved: Arc::default(),
        }
    }

    fn attempts(&self) -> Vec<(PathBuf, String)> {
        self.attempts.lock().clone()
    }
}

impl ConnectionFactory for FakeSockets {
    type Control = FakeSocket;

    fn connect(
        &mut self,
        control_url: &str,
        _token: &str,
        _requested_scopes: ScopeSet,
    ) -> Result<Self::Control, TransportFailure> {
        panic!("a device pane connected to {control_url}");
    }

    fn connect_unix(
        &mut self,
        socket: &Path,
        token: &str,
        requested_scopes: ScopeSet,
    ) -> Result<Self::Control, TransportFailure> {
        if requested_scopes.contains(Scope::Attach) {
            self.attempts
                .lock()
                .push((socket.to_path_buf(), token.to_string()));
        }
        if self.refuse.load(Ordering::Acquire) {
            return Err(TransportFailure);
        }
        Ok(FakeSocket {
            sockets: self.clone(),
            path: socket.to_path_buf(),
            granted: requested_scopes,
        })
    }
}

struct FakeSocket {
    sockets: FakeSockets,
    path: PathBuf,
    granted: ScopeSet,
}

impl ControlTransport for FakeSocket {
    type Attach = FakeRaw;
    type Reservation = ();

    fn granted_scopes(&self) -> ScopeSet {
        self.granted
    }

    fn server_instance_id(&self) -> String {
        self.path.parent().unwrap().display().to_string()
    }

    fn reserve_attach(&mut self, pane_id: u64) -> Result<(), TransportFailure> {
        self.sockets.reserved.lock().push(pane_id);
        Ok(())
    }

    fn open_reserved_attach(
        &mut self,
        _pane_id: u64,
        _reservation: &(),
    ) -> Result<FakeRaw, TransportFailure> {
        Ok(FakeRaw {
            link: self.sockets.link.clone(),
            path: self.path.clone(),
        })
    }

    fn detach(&mut self, _pane_id: u64) -> Result<(), TransportFailure> {
        Ok(())
    }

    fn resize_pane(&mut self, _pane_id: u64, _size: GridSize) -> Result<(), TransportFailure> {
        Ok(())
    }

    fn get_scrollback(
        &mut self,
        _pane_id: u64,
    ) -> Result<RemoteScrollbackSnapshot, TransportFailure> {
        Err(TransportFailure)
    }
}

struct FakeRaw {
    link: Arc<FakeLink>,
    path: PathBuf,
}

impl AttachTransport for FakeRaw {
    fn take_seed(&mut self) -> Vec<u8> {
        Vec::new()
    }

    fn send_raw(&mut self, _bytes: &[u8]) -> Result<(), TransportFailure> {
        Ok(())
    }

    fn poll_raw(&mut self) -> Result<Option<Vec<u8>>, TransportFailure> {
        let access = self.link.access.lock();
        match access.as_ref() {
            Some((path, _)) if *path == self.path => Ok(None),
            _ => Err(TransportFailure),
        }
    }

    fn set_poll_timeout(&mut self, _timeout: Duration) -> Result<(), TransportFailure> {
        Ok(())
    }

    fn close(&mut self) -> Result<(), TransportFailure> {
        Ok(())
    }

    fn send_ping(&mut self) -> Result<(), TransportFailure> {
        Ok(())
    }

    fn take_pong(&mut self) -> bool {
        true
    }
}

fn terminal() -> Arc<Mutex<Terminal>> {
    Arc::new(Mutex::new(Terminal::new(GridSize::new(80, 24))))
}

fn spawn(link: &Arc<FakeLink>, sockets: &FakeSockets, clock: impl Clock) -> RemoteConnectionHandle {
    spawn_connection_manager(
        target(link),
        terminal(),
        Arc::new(Mutex::new(RemoteAttachState::Detached)),
        sockets.clone(),
        clock,
        SilentNotifier,
    )
    .unwrap()
}

fn assert_joins(handle: RemoteConnectionHandle) {
    assert!(handle.shutdown_and_join_timeout(<RemoteConnectionHandle>::JOIN_TIMEOUT));
}

fn seconds(delays: impl IntoIterator<Item = u64>) -> Vec<Duration> {
    delays.into_iter().map(Duration::from_secs).collect()
}

fn access(socket: &str, token: &str) -> (PathBuf, String) {
    (PathBuf::from(socket), token.to_string())
}

#[test]
fn a_place_round_trips_through_its_text() {
    for text in [
        "server.local:61771",
        "[::1]:61771",
        "device:home-mini",
        "device:61771",
    ] {
        assert_eq!(RemotePlace::parse(text).unwrap().to_string(), text);
    }
    assert!(matches!(
        RemotePlace::parse("device:61771"),
        Ok(RemotePlace::Device(_))
    ));
    for invalid in [
        "",
        "home-mini",
        "device",
        "device:",
        "device:-home",
        "device:Home",
        "device:home mini",
        "device:home/mini",
        "device:home:61771",
        " device:home-mini",
        "server.local:0",
    ] {
        assert!(RemotePlace::parse(invalid).is_err(), "{invalid}");
    }
}

#[test]
fn an_address_whose_host_is_called_device_stays_an_address() {
    let place = RemotePlace::Address(RemoteEndpoint::parse("device:61771").unwrap());
    let restored = RemotePlace::parse(&place.to_string()).unwrap();
    let RemotePlace::Address(endpoint) = &restored else {
        panic!("{restored:?} is not an address");
    };
    assert!(endpoint.authority().eq_ignore_ascii_case("device:61771"));
    assert_eq!(restored.to_string(), place.to_string());
}

#[test]
fn a_device_pane_keeps_reconnecting_past_the_address_limit() {
    let link = FakeLink::up("/a/noa.sock", "token-a");
    let sockets = FakeSockets::new(&link, true);
    let (clock, tick) = TickClock::new();
    let handle = spawn(&link, &sockets, clock.clone());

    let retries = 2 * usize::from(MAX_RECONNECT_ATTEMPTS);
    for _ in 0..retries {
        tick.send(()).unwrap();
    }
    wait_until("the wait after the last tick", || {
        clock.waits().len() == retries + 1
    });

    assert_eq!(sockets.attempts().len(), retries + 1);
    assert_eq!(
        clock.waits(),
        seconds(
            [1, 2, 4, 8, 16]
                .into_iter()
                .chain(std::iter::repeat(30))
                .take(retries + 1)
        )
    );
    let state = handle.state();
    assert_eq!(
        state,
        RemoteAttachState::Reconnecting {
            attempt: 21,
            delay: Duration::from_secs(30),
        }
    );
    let identity = RemotePaneIdentity {
        endpoint: "device:home-mini".to_string(),
        pane_id: PANE,
        cached_title: None,
    };
    assert_eq!(
        tab_title(&identity, &state, "stale"),
        "device:home-mini · Reconnecting 21"
    );
    assert!(!handle.send_input(b"typed while away".to_vec()));
    assert_joins(handle);
}

#[test]
fn the_device_attempt_count_stops_at_its_largest_value_without_detaching() {
    let mut state = RemoteAttachState::disconnected();
    for _ in 0..300 {
        state.device_retry_failed();
    }
    assert_eq!(
        state,
        RemoteAttachState::Reconnecting {
            attempt: u8::MAX,
            delay: MAX_RECONNECT_DELAY,
        }
    );
}

#[test]
fn a_wait_ends_when_the_link_comes_up_with_another_path_and_token() {
    let link = FakeLink::up("/a/noa.sock", "token-a");
    let sockets = FakeSockets::new(&link, true);
    let (clock, _tick) = TickClock::new();
    let handle = spawn(&link, &sockets, clock.clone());
    wait_until("the first wait", || clock.waits().len() == 1);
    assert_eq!(sockets.attempts(), [access("/a/noa.sock", "token-a")]);

    link.come_up("/a/second.sock", "token-b");
    wait_until("the second wait", || clock.waits().len() == 2);
    assert_eq!(
        sockets.attempts(),
        [
            access("/a/noa.sock", "token-a"),
            access("/a/second.sock", "token-b"),
        ]
    );
    assert_joins(handle);
}

#[test]
fn no_attempt_is_made_while_the_link_is_down() {
    let link = FakeLink::down();
    let sockets = FakeSockets::new(&link, true);
    let (clock, _tick) = TickClock::new();
    let handle = spawn(&link, &sockets, clock.clone());

    wait_until("the first question", || link.asked_while_down() == 1);
    link.announce_change();
    wait_until("the second question", || link.asked_while_down() == 2);
    assert_eq!(sockets.attempts(), []);
    assert_eq!(handle.state(), RemoteAttachState::disconnected());
    assert!(!handle.send_input(b"typed while away".to_vec()));

    link.come_up("/a/noa.sock", "token-a");
    wait_until("the first wait", || clock.waits().len() == 1);
    assert_eq!(sockets.attempts().len(), 1);

    link.go_down();
    wait_until("a question after the loss", || link.asked_while_down() == 3);
    link.announce_change();
    wait_until("one more question", || link.asked_while_down() == 4);
    assert_eq!(sockets.attempts().len(), 1);

    link.come_up("/a/noa.sock", "token-b");
    wait_until("the second wait", || clock.waits().len() == 2);
    assert_eq!(
        sockets.attempts(),
        [
            access("/a/noa.sock", "token-a"),
            access("/a/noa.sock", "token-b"),
        ]
    );
    assert_joins(handle);
}

#[test]
fn dropping_a_pane_ends_its_threads_in_either_wait() {
    let down = FakeLink::down();
    let handle = spawn(&down, &FakeSockets::new(&down, true), SystemClock);
    wait_until("the wait for the link", || down.asked_while_down() == 1);
    assert_joins(handle);

    let up = FakeLink::up("/a/noa.sock", "token-a");
    let (clock, _tick) = TickClock::new();
    let handle = spawn(&up, &FakeSockets::new(&up, true), clock.clone());
    wait_until("the backoff wait", || clock.waits().len() == 1);
    assert_joins(handle);
}

#[test]
fn another_server_instance_detaches_a_device_pane_until_a_manual_retry() {
    let link = FakeLink::up("/a/noa.sock", "token-a");
    let sockets = FakeSockets::new(&link, false);
    let (clock, _tick) = TickClock::new();
    let handle = spawn(&link, &sockets, clock);
    wait_until("the first attach", || {
        handle.state() == RemoteAttachState::Connected
    });

    link.come_up("/a/second.sock", "token-b");
    wait_until("a reattach to the same instance", || {
        sockets.reserved.lock().len() == 2 && handle.state() == RemoteAttachState::Connected
    });

    link.come_up("/b/noa.sock", "token-c");
    wait_until("the detach", || {
        handle.state() == RemoteAttachState::Detached
    });
    assert_eq!(sockets.attempts().len(), 3);
    assert_eq!(*sockets.reserved.lock(), [PANE, PANE]);

    assert!(handle.manual_retry(target(&link)));
    wait_until("the attach to the new instance", || {
        handle.state() == RemoteAttachState::Connected
    });
    assert_eq!(
        sockets.attempts().last(),
        Some(&access("/b/noa.sock", "token-c"))
    );
    assert_eq!(link.wakes.lock().len(), 1);
    assert_joins(handle);
}

struct EchoShell {
    seed: Mutex<&'static [u8]>,
    output: Mutex<Option<AttachOutputSender>>,
}

impl IpcBackend for EchoShell {
    fn list_panels(&self) -> Arc<Vec<noa_ipc::Panel>> {
        Arc::default()
    }

    fn get_text(
        &self,
        _pane: PaneRef,
        _source: noa_ipc::TextSource,
        _max_bytes: usize,
    ) -> Result<TextResult, IpcError> {
        Err(IpcError::Unsupported("get_text"))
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

    fn focus_pane(&self, _pane: PaneRef) -> Result<(), IpcError> {
        Err(IpcError::Unsupported("focus_pane"))
    }

    fn new_tab(&self, _window: Option<WindowRef>) -> Result<PaneRef, IpcError> {
        Err(IpcError::Unsupported("new_tab"))
    }

    fn split(
        &self,
        _pane: PaneRef,
        _direction: noa_ipc::SplitDirection,
    ) -> Result<PaneRef, IpcError> {
        Err(IpcError::Unsupported("split"))
    }

    fn close_pane(&self, _pane: PaneRef) -> Result<(), IpcError> {
        Err(IpcError::Unsupported("close_pane"))
    }

    fn validate_attach(&self, _pane: PaneRef) -> Result<(), IpcError> {
        Ok(())
    }

    fn open_attach(
        &self,
        _pane: PaneRef,
        _generation: u64,
        output: AttachOutputSender,
    ) -> Result<Vec<u8>, IpcError> {
        *self.output.lock() = Some(output);
        Ok(self.seed.lock().to_vec())
    }

    fn write_attach(&self, _pane: PaneRef, _generation: u64, bytes: &[u8]) -> Result<(), IpcError> {
        let output = self.output.lock().clone();
        output
            .ok_or(IpcError::PaneClosed)?
            .send(bytes.to_vec())
            .map_err(|_| IpcError::PaneClosed)
    }

    fn resize_pane(&self, _pane: PaneRef, _cols: u16, _rows: u16) -> Result<(), IpcError> {
        Ok(())
    }
}

struct ForwardedServer {
    socket: PathBuf,
    relayed: Arc<Mutex<Vec<UnixStream>>>,
    stopping: Arc<AtomicBool>,
    accepting: Option<std::thread::JoinHandle<()>>,
    _server: noa_ipc::ServerHandle,
}

impl ForwardedServer {
    fn start(shell: Arc<EchoShell>, broadcaster: Broadcaster, name: &str, token: &str) -> Self {
        let server = Server::start(
            ServerConfig {
                port: 0,
                bind_addr: ServerConfig::DEFAULT_BIND_ADDR,
                token: token.to_string(),
                allowed_scopes: requested_scopes(),
                hello_deadline: ServerConfig::DEFAULT_HELLO_DEADLINE,
                handshake_timeout: ServerConfig::DEFAULT_HANDSHAKE_TIMEOUT,
                max_connections: ServerConfig::DEFAULT_MAX_CONNECTIONS,
            },
            shell,
            broadcaster,
        )
        .unwrap();
        let port = server.port();
        let socket = std::env::temp_dir().join(format!("noa-{}-{name}.sock", std::process::id()));
        let listener = UnixListener::bind(&socket).unwrap();
        let relayed = Arc::<Mutex<Vec<UnixStream>>>::default();
        let stopping = Arc::new(AtomicBool::new(false));
        let accepting = std::thread::spawn({
            let relayed = relayed.clone();
            let stopping = stopping.clone();
            move || {
                for near in listener.incoming() {
                    if stopping.load(Ordering::Acquire) {
                        return;
                    }
                    let near = near.unwrap();
                    relayed.lock().push(near.try_clone().unwrap());
                    relay(near, TcpStream::connect(("127.0.0.1", port)).unwrap());
                }
            }
        });
        Self {
            socket,
            relayed,
            stopping,
            accepting: Some(accepting),
            _server: server,
        }
    }
}

impl Drop for ForwardedServer {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        let _ = UnixStream::connect(&self.socket);
        let _ = self.accepting.take().unwrap().join();
        for near in self.relayed.lock().iter() {
            let _ = near.shutdown(Shutdown::Both);
        }
        let _ = std::fs::remove_file(&self.socket);
    }
}

fn relay(near: UnixStream, far: TcpStream) {
    let (mut near_read, mut far_write) = (near.try_clone().unwrap(), far.try_clone().unwrap());
    std::thread::spawn(move || {
        let _ = io::copy(&mut near_read, &mut far_write);
        let _ = far_write.shutdown(Shutdown::Write);
    });
    let (mut far_read, mut near_write) = (far, near);
    std::thread::spawn(move || {
        let _ = io::copy(&mut far_read, &mut near_write);
        let _ = near_write.shutdown(Shutdown::Both);
    });
}

#[test]
fn a_device_pane_types_loses_its_link_and_shows_the_new_seed() {
    let shell = Arc::new(EchoShell {
        seed: Mutex::new(b"\x1b[2J\x1b[Hfirst seed\r\n"),
        output: Mutex::new(None),
    });
    let broadcaster = Broadcaster::new();
    let first = ForwardedServer::start(shell.clone(), broadcaster.clone(), "first", "token-a");
    let link = FakeLink::down();
    let terminal = terminal();
    let handle = spawn_connection_manager(
        target(&link),
        terminal.clone(),
        Arc::new(Mutex::new(RemoteAttachState::Detached)),
        IpcConnectionFactory,
        SystemClock,
        SilentNotifier,
    )
    .unwrap();
    let screen = || terminal.lock().scrollback_text().unwrap_or_default();

    link.come_up(&first.socket, "token-a");
    wait_until("the first attach", || {
        handle.state() == RemoteAttachState::Connected
    });
    assert!(screen().contains("first seed"));
    assert!(handle.send_input(b"typed text".to_vec()));
    wait_until("the echo", || screen().contains("typed text"));

    link.go_down();
    drop(first);
    wait_until("the loss", || {
        handle.state() == RemoteAttachState::disconnected()
    });
    assert!(!handle.send_input(b"typed while away".to_vec()));

    *shell.seed.lock() = b"\x1b[2J\x1b[Hsecond seed\r\n";
    let second = ForwardedServer::start(shell, broadcaster, "second", "token-b");
    link.come_up(&second.socket, "token-b");
    wait_until("the second attach", || {
        handle.state() == RemoteAttachState::Connected
    });
    assert!(screen().contains("second seed"));
    assert!(!screen().contains("typed while away"));
    assert!(handle.send_input(b"typed again".to_vec()));
    wait_until("the second echo", || screen().contains("typed again"));
    assert_joins(handle);
}
