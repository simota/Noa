use std::collections::HashMap;
use std::io::{self, BufRead, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;

use noa_ipc::backend::{GridResult, IpcBackend, PaneRef, TextResult, WindowRef};
use noa_ipc::{AttachOutputSender, Broadcaster, IpcError, Scope, ScopeSet, Server, ServerConfig};

use parking_lot::Condvar;

use super::device::{DeviceLink, LinkAccess, LinkWake};
use super::*;

mod asks;
mod rest;

pub(crate) const PATIENCE: Duration = Duration::from_secs(30);
const PANE: u64 = 7;

pub(crate) fn wait_until(what: &str, mut predicate: impl FnMut() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !predicate() {
        assert!(Instant::now() < deadline, "never happened: {what}");
        std::thread::yield_now();
    }
}

#[derive(Default)]
pub(crate) struct FakeLink {
    access: Mutex<Option<(PathBuf, String)>>,
    wakes: Mutex<Vec<LinkWake>>,
    panes_here: PanesHere,
    asked_while_down: AtomicUsize,
}

impl FakeLink {
    pub(crate) fn down() -> Arc<Self> {
        Arc::default()
    }

    pub(crate) fn up(socket: &str, token: &str) -> Arc<Self> {
        let link = Self::down();
        link.come_up(socket, token);
        link
    }

    pub(crate) fn come_up(&self, socket: impl Into<PathBuf>, token: &str) {
        *self.access.lock() = Some((socket.into(), token.to_string()));
        self.announce_change();
    }

    pub(crate) fn go_down(&self) {
        *self.access.lock() = None;
        self.announce_change();
    }

    fn announce_change(&self) {
        let access = self.access();
        self.wakes
            .lock()
            .retain(|wake| wake(access.as_ref()).is_continue());
    }

    fn access(&self) -> Option<LinkAccess> {
        let access = self.access.lock().clone();
        access.map(|(socket, token)| LinkAccess {
            socket,
            token: RemoteToken::new(token).unwrap(),
        })
    }

    fn asked_while_down(&self) -> usize {
        self.asked_while_down.load(Ordering::Acquire)
    }
}

impl DeviceLink for FakeLink {
    fn access_if_up(&self) -> Option<LinkAccess> {
        let access = self.access();
        if access.is_none() {
            self.asked_while_down.fetch_add(1, Ordering::AcqRel);
        }
        access
    }

    fn wake_on_change(&self, wake: LinkWake) {
        self.wakes.lock().push(wake);
    }

    fn panes_here(&self) -> &PanesHere {
        &self.panes_here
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
    held_by: Arc<Mutex<Option<String>>>,
}

impl FakeSockets {
    fn new(link: &Arc<FakeLink>, refuse: bool) -> Self {
        Self {
            link: link.clone(),
            refuse: Arc::new(AtomicBool::new(refuse)),
            attempts: Arc::default(),
            reserved: Arc::default(),
            held_by: Arc::default(),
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

    fn reserve(&mut self, pane_id: u64, takes_over: bool) -> Result<(), ReserveFailure> {
        let held_by = self.sockets.held_by.lock().clone();
        if let Some(holder) = held_by.filter(|_| !takes_over) {
            return Err(ReserveFailure::Held {
                by: Some(holder),
                can_take_over: true,
            });
        }
        *self.sockets.held_by.lock() = None;
        Ok(self.reserve_attach(pane_id)?)
    }

    fn open_reserved_attach(
        &mut self,
        _pane_id: u64,
        _reservation: &(),
    ) -> Result<FakeRaw, AttachFailure> {
        Ok(FakeRaw {
            link: self.sockets.link.clone(),
            path: self.path.clone(),
        })
    }

    fn detach(&mut self, _pane_id: u64) -> Result<(), TransportFailure> {
        Ok(())
    }

    fn resize_pane(&mut self, _pane_id: u64, _size: GridSize) -> Result<(), AttachFailure> {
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

    fn poll_raw(&mut self) -> Result<Option<Vec<u8>>, AttachFailure> {
        let access = self.link.access.lock();
        match access.as_ref() {
            Some((path, _)) if *path == self.path => Ok(None),
            _ => Err(AttachFailure::Transport),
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
        server_instance: None,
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

#[derive(Clone, Default)]
struct OldLists(Arc<AtomicUsize>);

impl ConnectionNotifier for OldLists {
    fn redraw(&self) {}

    fn listed_server_is_gone(&self) {
        self.0.fetch_add(1, Ordering::AcqRel);
    }
}

#[test]
fn a_pane_of_an_old_list_is_attached_only_to_the_server_that_listed_it() {
    let link = FakeLink::up("/b/noa.sock", "token-a");
    let sockets = FakeSockets::new(&link, true);
    let old_lists = OldLists::default();
    let told = || old_lists.0.load(Ordering::Acquire);
    let (clock, tick) = TickClock::new();
    let handle = spawn_connection_manager(
        ListedPane {
            target: target(&link),
            server_instance: Some("/a".to_owned()),
            mirrored: None,
        },
        terminal(),
        Arc::new(Mutex::new(RemoteAttachState::Detached)),
        sockets.clone(),
        clock.clone(),
        old_lists.clone(),
    )
    .unwrap();
    wait_until("the wait after a lost attempt", || clock.waits().len() == 1);
    assert_eq!(told(), 0);

    sockets.refuse.store(false, Ordering::Release);
    tick.send(()).unwrap();
    wait_until("the news of the restart", || told() == 1);
    assert_eq!(handle.state(), RemoteAttachState::Detached);

    assert!(handle.manual_retry(target(&link)));
    wait_until("the same news after a retry", || told() == 2);
    assert_eq!(*sockets.reserved.lock(), [0; 0]);

    link.come_up("/a/noa.sock", "token-b");
    assert!(handle.manual_retry(target(&link)));
    wait_until("the attach to the server of the list", || {
        handle.state() == RemoteAttachState::Connected
    });
    link.come_up("/b/noa.sock", "token-c");
    wait_until("the detach", || {
        handle.state() == RemoteAttachState::Detached
    });
    assert_eq!((told(), sockets.reserved.lock().len()), (2, 1));
    assert_eq!(handle.attached_instance().as_deref(), Some("/a"));
    assert!(handle.manual_retry(target(&link)));
    wait_until("the attach that the person asked for", || {
        handle.state() == RemoteAttachState::Connected
    });
    assert_eq!(handle.attached_instance().as_deref(), Some("/b"));
    assert_joins(handle);
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Attempt {
    pub(crate) state: RemoteAttachState,
    pub(crate) was_told_of_a_restart: bool,
    pub(crate) attached: usize,
}

pub(crate) fn attempt_on(
    server_instance: &str,
    pane: impl FnOnce(RemoteTarget) -> ListedPane,
) -> Attempt {
    let link = FakeLink::up(&format!("{server_instance}/noa.sock"), "token");
    let sockets = FakeSockets::new(&link, false);
    let old_lists = OldLists::default();
    let was_told = || old_lists.0.load(Ordering::Acquire) > 0;
    let handle = spawn_connection_manager(
        pane(target(&link)),
        terminal(),
        Arc::new(Mutex::new(RemoteAttachState::Detached)),
        sockets.clone(),
        TickClock::new().0,
        old_lists.clone(),
    )
    .unwrap();
    wait_until("the end of the attempt", || {
        was_told() || handle.state() == RemoteAttachState::Connected
    });
    let attempt = Attempt {
        state: handle.state(),
        was_told_of_a_restart: was_told(),
        attached: sockets.reserved.lock().len(),
    };
    assert_joins(handle);
    attempt
}

#[derive(Default)]
pub(crate) struct EchoShell {
    seed: Mutex<&'static [u8]>,
    outputs: Mutex<HashMap<PaneRef, AttachOutputSender>>,
    hands_asks_over: bool,
    told_colors: Mutex<Vec<noa_ipc::PaneColors>>,
    sizes: Mutex<Vec<GridSize>>,
}

impl IpcBackend for EchoShell {
    fn capabilities(&self) -> Vec<&'static str> {
        let asks = self.hands_asks_over;
        asks.then_some(noa_ipc::CAPABILITY_PANE_ASKS_V1)
            .into_iter()
            .collect()
    }

    fn take_asks(
        &self,
        _pane: PaneRef,
        _generation: u64,
        colors: noa_ipc::PaneColors,
    ) -> Result<(), IpcError> {
        self.told_colors.lock().push(colors);
        Ok(())
    }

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
        pane: PaneRef,
        _generation: u64,
        output: AttachOutputSender,
    ) -> Result<noa_ipc::AttachSeed, IpcError> {
        self.outputs.lock().insert(pane, output);
        Ok(self.seed.lock().to_vec().into())
    }

    fn write_attach(&self, pane: PaneRef, _generation: u64, bytes: &[u8]) -> Result<(), IpcError> {
        let output = self.outputs.lock().get(&pane).cloned();
        output
            .ok_or(IpcError::PaneClosed)?
            .send(bytes.to_vec())
            .map_err(|_| IpcError::PaneClosed)
    }

    fn resize_pane(
        &self,
        _pane: PaneRef,
        _generation: u64,
        cols: u16,
        rows: u16,
    ) -> Result<(), IpcError> {
        self.sizes.lock().push(GridSize::new(cols, rows));
        Ok(())
    }
}

#[derive(Default)]
struct Gate {
    is_shut: Mutex<bool>,
    opened: Condvar,
}

impl Gate {
    fn shut(&self) {
        *self.is_shut.lock() = true;
    }

    fn open(&self) {
        *self.is_shut.lock() = false;
        self.opened.notify_all();
    }

    fn pass(&self) {
        let mut is_shut = self.is_shut.lock();
        while *is_shut {
            self.opened.wait(&mut is_shut);
        }
    }
}

pub(crate) struct ForwardedServer {
    pub(crate) socket: PathBuf,
    pub(crate) relayed: Arc<Mutex<Vec<UnixStream>>>,
    pub(crate) writing: Arc<Mutex<()>>,
    raw_answers: Arc<Gate>,
    stopping: Arc<AtomicBool>,
    accepting: Option<std::thread::JoinHandle<()>>,
    pub(crate) server: noa_ipc::ServerHandle,
}

impl ForwardedServer {
    fn start(shell: Arc<EchoShell>, broadcaster: Broadcaster, name: &str, token: &str) -> Self {
        let instance = noa_ipc::server::server_instance_id();
        Self::start_as(instance, shell, broadcaster, name, token)
    }

    pub(crate) fn start_as(
        instance: &str,
        backend: Arc<dyn IpcBackend>,
        broadcaster: Broadcaster,
        name: &str,
        token: &str,
    ) -> Self {
        Self::start_for(None, instance, backend, broadcaster, name, token)
    }

    fn start_for(
        client: Option<&str>,
        instance: &str,
        backend: Arc<dyn IpcBackend>,
        broadcaster: Broadcaster,
        name: &str,
        token: &str,
    ) -> Self {
        let real_instance = noa_ipc::server::server_instance_id();
        assert_eq!(instance.len(), real_instance.len());
        let instance = instance.to_owned();
        let config = ServerConfig {
            port: 0,
            bind_addr: ServerConfig::DEFAULT_BIND_ADDR,
            token: token.to_string(),
            allowed_scopes: ScopeSet::parse_list("read,input,control,attach"),
            hello_deadline: ServerConfig::DEFAULT_HELLO_DEADLINE,
            handshake_timeout: ServerConfig::DEFAULT_HANDSHAKE_TIMEOUT,
            max_connections: 4 * ServerConfig::DEFAULT_MAX_CONNECTIONS,
        };
        let server = match client {
            Some(client) => {
                Server::start_for_client(client.to_owned(), config, backend, broadcaster)
            }
            None => Server::start(config, backend, broadcaster),
        }
        .unwrap();
        let port = server.port();
        let socket = std::env::temp_dir().join(format!("noa-{}-{name}.sock", std::process::id()));
        let listener = UnixListener::bind(&socket).unwrap();
        let relayed = Arc::<Mutex<Vec<UnixStream>>>::default();
        let raw_answers = Arc::<Gate>::default();
        let writing = Arc::<Mutex<()>>::default();
        let stopping = Arc::new(AtomicBool::new(false));
        let accepting = std::thread::spawn({
            let relayed = relayed.clone();
            let raw_answers = raw_answers.clone();
            let writing = writing.clone();
            let stopping = stopping.clone();
            move || {
                for near in listener.incoming() {
                    if stopping.load(Ordering::Acquire) {
                        return;
                    }
                    let near = near.unwrap();
                    relayed.lock().push(near.try_clone().unwrap());
                    let far = TcpStream::connect(("127.0.0.1", port)).unwrap();
                    relay(
                        near,
                        far,
                        instance.clone(),
                        writing.clone(),
                        raw_answers.clone(),
                    );
                }
            }
        });
        Self {
            socket,
            relayed,
            raw_answers,
            writing,
            stopping,
            accepting: Some(accepting),
            server,
        }
    }
}

impl Drop for ForwardedServer {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        self.raw_answers.open();
        let _ = UnixStream::connect(&self.socket);
        let _ = self.accepting.take().unwrap().join();
        for near in self.relayed.lock().iter() {
            let _ = near.shutdown(Shutdown::Both);
        }
        let _ = std::fs::remove_file(&self.socket);
    }
}

fn relay(
    near: UnixStream,
    far: TcpStream,
    instance: String,
    writing: Arc<Mutex<()>>,
    raw_answers: Arc<Gate>,
) {
    let (near_read, mut far_write) = (near.try_clone().unwrap(), far.try_clone().unwrap());
    std::thread::spawn(move || {
        let mut near_read = io::BufReader::new(near_read);
        let mut request_line = Vec::new();
        let _ = near_read.read_until(b'\n', &mut request_line);
        let gate = if request_line.starts_with(b"GET /attach ") {
            raw_answers
        } else {
            Arc::default()
        };
        let (mut far_read, mut near_write) = (far, near);
        std::thread::spawn(move || {
            let real_instance = noa_ipc::server::server_instance_id().as_bytes();
            let mut chunk = vec![0; 64 * 1024];
            while let Ok(length @ 1..) = far_read.read(&mut chunk) {
                let sent = &mut chunk[..length];
                if let Some(at) = sent
                    .windows(real_instance.len())
                    .position(|window| window == real_instance)
                {
                    sent[at..][..instance.len()].copy_from_slice(instance.as_bytes());
                }
                gate.pass();
                let _turn = writing.lock();
                if near_write.write_all(sent).is_err() {
                    break;
                }
            }
            let _ = near_write.shutdown(Shutdown::Both);
        });
        let _ = far_write.write_all(&request_line);
        let _ = io::copy(&mut near_read, &mut far_write);
        let _ = far_write.shutdown(Shutdown::Write);
    });
}

#[test]
fn a_device_pane_types_loses_its_link_and_shows_the_new_seed() {
    let shell = Arc::new(EchoShell {
        seed: Mutex::new(b"\x1b[2J\x1b[Hfirst seed\r\n"),
        ..EchoShell::default()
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

#[test]
fn a_device_pane_taken_over_stays_detached_until_a_manual_retry() {
    let broadcaster = Broadcaster::new();
    let server = ForwardedServer::start(Arc::default(), broadcaster, "taken", "token-a");
    let link = FakeLink::up(server.socket.to_str().unwrap(), "token-a");
    let (clock, tick) = TickClock::new();
    let handle = spawn_connection_manager(
        target(&link),
        terminal(),
        Arc::new(Mutex::new(RemoteAttachState::Detached)),
        IpcConnectionFactory,
        clock.clone(),
        SilentNotifier,
    )
    .unwrap();
    wait_until("the first attach", || {
        handle.state() == RemoteAttachState::Connected
    });

    let connect =
        || noa_ipc::Client::connect_unix(&server.socket, "token-a", requested_scopes()).unwrap();
    let mut other = connect();
    let reservation = other.reserve_attach_takeover(PANE).unwrap();
    let raw = other.open_reserved_attach(PANE, &reservation).unwrap();
    wait_until("the end by the takeover", || {
        handle.state() != RemoteAttachState::Connected
    });
    assert_eq!(handle.state(), RemoteAttachState::Detached);

    drop(raw);
    other.detach(PANE).unwrap();
    link.announce_change();
    connect().reserve_attach(PANE).unwrap();
    assert_eq!(handle.state(), RemoteAttachState::Detached);
    assert_eq!(clock.waits(), []);

    assert!(handle.manual_retry(target(&link)));
    wait_until("the attach that the person asked for", || {
        let _ = tick.send(());
        handle.state() == RemoteAttachState::Connected
    });
    assert_joins(handle);
}

#[test]
fn a_resize_refused_after_a_takeover_detaches_before_the_close_reason_arrives() {
    let broadcaster = Broadcaster::new();
    let server = ForwardedServer::start(Arc::default(), broadcaster, "refused", "token-a");
    let link = FakeLink::up(server.socket.to_str().unwrap(), "token-a");
    let (clock, tick) = TickClock::new();
    let handle = spawn_connection_manager(
        target(&link),
        terminal(),
        Arc::new(Mutex::new(RemoteAttachState::Detached)),
        IpcConnectionFactory,
        clock.clone(),
        SilentNotifier,
    )
    .unwrap();
    wait_until("the first attach", || {
        handle.state() == RemoteAttachState::Connected
    });

    server.raw_answers.shut();
    let connect =
        || noa_ipc::Client::connect_unix(&server.socket, "token-a", requested_scopes()).unwrap();
    let mut other = connect();
    other.reserve_attach_takeover(PANE).unwrap();
    assert_eq!(handle.state(), RemoteAttachState::Connected);
    assert!(handle.resize(GridSize::new(100, 30)));
    wait_until("the end by the refused resize", || {
        handle.state() != RemoteAttachState::Connected
    });
    assert_eq!(handle.state(), RemoteAttachState::Detached);

    other.detach(PANE).unwrap();
    server.raw_answers.open();
    link.announce_change();
    let _ = tick.send(());
    connect().reserve_attach(PANE).unwrap();
    assert_eq!(handle.state(), RemoteAttachState::Detached);
    assert_eq!(clock.waits(), []);
    assert_joins(handle);
}

type Fetches = Arc<Mutex<Vec<(String, u64)>>>;
type Sent = Arc<Mutex<Vec<(PathBuf, Vec<u8>)>>>;

#[derive(Clone)]
struct StubbornSockets {
    instances: Arc<Mutex<std::collections::VecDeque<&'static str>>>,
    sent: Sent,
    fetched: Fetches,
    checked: Arc<AtomicUsize>,
}

impl StubbornSockets {
    fn new(instances: &[&'static str]) -> Self {
        Self {
            instances: Arc::new(Mutex::new(instances.iter().copied().collect())),
            sent: Arc::default(),
            fetched: Arc::default(),
            checked: Arc::default(),
        }
    }
}

impl ConnectionFactory for StubbornSockets {
    type Control = StubbornSocket;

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
        _token: &str,
        requested_scopes: ScopeSet,
    ) -> Result<Self::Control, TransportFailure> {
        let instance = if requested_scopes.contains(Scope::Attach) {
            "attached"
        } else {
            self.checked.fetch_add(1, Ordering::AcqRel);
            self.instances.lock().pop_front().unwrap_or("attached")
        };
        Ok(StubbornSocket {
            sockets: self.clone(),
            path: socket.to_path_buf(),
            granted: requested_scopes,
            instance,
        })
    }
}

struct StubbornSocket {
    sockets: StubbornSockets,
    path: PathBuf,
    granted: ScopeSet,
    instance: &'static str,
}

impl ControlTransport for StubbornSocket {
    type Attach = StubbornRaw;
    type Reservation = ();

    fn granted_scopes(&self) -> ScopeSet {
        self.granted
    }

    fn server_instance_id(&self) -> String {
        self.instance.to_owned()
    }

    fn reserve_attach(&mut self, _pane_id: u64) -> Result<(), TransportFailure> {
        Ok(())
    }

    fn open_reserved_attach(
        &mut self,
        _pane_id: u64,
        _reservation: &(),
    ) -> Result<StubbornRaw, AttachFailure> {
        Ok(StubbornRaw {
            path: self.path.clone(),
            sent: self.sockets.sent.clone(),
        })
    }

    fn detach(&mut self, _pane_id: u64) -> Result<(), TransportFailure> {
        Ok(())
    }

    fn resize_pane(&mut self, _pane_id: u64, _size: GridSize) -> Result<(), AttachFailure> {
        Ok(())
    }

    fn get_scrollback(
        &mut self,
        pane_id: u64,
    ) -> Result<RemoteScrollbackSnapshot, TransportFailure> {
        let fetched = (self.instance.to_owned(), pane_id);
        self.sockets.fetched.lock().push(fetched);
        Ok(RemoteScrollbackSnapshot {
            text: format!("history of {}\n{}", self.instance, "\n".repeat(22)),
            truncated: false,
        })
    }
}

struct StubbornRaw {
    path: PathBuf,
    sent: Sent,
}

impl AttachTransport for StubbornRaw {
    fn take_seed(&mut self) -> Vec<u8> {
        Vec::new()
    }

    fn send_raw(&mut self, bytes: &[u8]) -> Result<(), TransportFailure> {
        self.sent.lock().push((self.path.clone(), bytes.to_vec()));
        Ok(())
    }

    fn poll_raw(&mut self) -> Result<Option<Vec<u8>>, AttachFailure> {
        std::thread::yield_now();
        Ok(None)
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

fn spawn_stubborn(
    link: &Arc<FakeLink>,
    sockets: &StubbornSockets,
    clock: impl Clock,
) -> RemoteConnectionHandle {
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

#[test]
fn a_change_of_the_link_ends_a_connection_whose_socket_still_answers() {
    let link = FakeLink::up("/old", "token-a");
    let sockets = StubbornSockets::new(&[]);
    let (clock, _tick) = TickClock::new();
    let handle = spawn_stubborn(&link, &sockets, clock);
    let is_connected = || handle.state() == RemoteAttachState::Connected;
    wait_until("the attach", is_connected);
    assert!(handle.send_input(b"before".to_vec()));
    wait_until("the input", || sockets.sent.lock().len() == 1);

    link.go_down();
    wait_until("the end", || !is_connected());
    assert!(!handle.send_input(b"typed while away".to_vec()));

    link.come_up("/new", "token-b");
    wait_until("the second attach", is_connected);
    assert!(handle.send_input(b"after".to_vec()));
    wait_until("the second input", || sockets.sent.lock().len() == 2);
    assert_eq!(
        *sockets.sent.lock(),
        [
            (PathBuf::from("/old"), b"before".to_vec()),
            (PathBuf::from("/new"), b"after".to_vec()),
        ]
    );
    assert_joins(handle);
}

#[test]
fn an_input_that_waits_for_the_old_connection_goes_nowhere_once_the_link_has_changed() {
    let changes: [&dyn Fn(&FakeLink); 3] = [
        &|link| *link.access.lock() = None,
        &|link| *link.access.lock() = Some(access("/new", "token-a")),
        &|link| *link.access.lock() = Some(access("/old", "token-b")),
    ];
    for change in changes {
        let link = FakeLink::up("/old", "token-a");
        let sent = Sent::default();
        let mut raw = StubbornRaw {
            path: "/old".into(),
            sent: sent.clone(),
        };
        let route = target(&link).route().unwrap().watch();
        let (_sleeper, wakes) = wake_pair().unwrap();
        let mut attach = AttachOverRoute {
            attach: &mut raw,
            route: &route,
            wakes: &wakes,
        };
        assert!(attach.send_raw(b"before").is_ok());
        assert!(attach.poll_raw().is_ok());
        change(&link);
        assert!(attach.send_raw(b"after").is_err());
        assert!(attach.poll_raw().is_err());
        assert_eq!(*sent.lock(), [("/old".into(), b"before".to_vec())]);
    }
}

#[test]
fn a_history_of_another_server_instance_is_dropped() {
    let link = FakeLink::up("/a", "token-a");
    let sockets = StubbornSockets::new(&["restarted"]);
    let handle = spawn_stubborn(&link, &sockets, SystemClock);
    wait_until("the history", || handle.scrollback_snapshot().is_some());
    assert!(sockets.checked.load(Ordering::Acquire) >= 2);
    let fetched = sockets.fetched.lock().clone();
    assert!(!fetched.is_empty());
    assert!(fetched.iter().all(|fetch| fetch.0 == "attached"));
    let snapshot = handle.scrollback_snapshot().unwrap();
    assert!(snapshot.text.starts_with("history of attached"));
    assert_joins(handle);
}

#[derive(Clone, Default)]
struct CountingNotifier(Arc<AtomicU64>);

impl ConnectionNotifier for CountingNotifier {
    fn redraw(&self) {}

    fn attempts_past_largest(&self, count: u64) {
        self.0.store(count, Ordering::Release);
    }
}

#[test]
fn the_shown_attempt_goes_on_past_255_and_starts_again_after_an_attach() {
    let link = FakeLink::up("/a/noa.sock", "token-a");
    let sockets = FakeSockets::new(&link, true);
    let (clock, tick) = TickClock::new();
    let counted = CountingNotifier::default();
    let handle = spawn_connection_manager(
        target(&link),
        terminal(),
        Arc::new(Mutex::new(RemoteAttachState::Detached)),
        sockets.clone(),
        clock.clone(),
        counted.clone(),
    )
    .unwrap();
    let identity = RemotePaneIdentity {
        endpoint: "device:home-mini".to_string(),
        pane_id: PANE,
        cached_title: Some("vim".to_string()),
        server_instance: None,
    };
    let title = || {
        let past_largest = counted.0.load(Ordering::Acquire);
        tab_title(
            &identity,
            ShownState::new(&handle.state(), past_largest),
            "stale",
        )
    };

    let after = |retries: usize| {
        while clock.waits().len() <= retries {
            let waits = clock.waits().len();
            tick.send(()).unwrap();
            wait_until("the next wait", || clock.waits().len() > waits);
        }
    };
    after(254);
    assert_eq!(title(), "vim · home-mini · Reconnecting 255");
    after(255);
    assert_eq!(title(), "vim · home-mini · Reconnecting 256");
    after(299);
    assert_eq!(title(), "vim · home-mini · Reconnecting 300");

    sockets.refuse.store(false, Ordering::Release);
    tick.send(()).unwrap();
    wait_until("the attach", || {
        handle.state() == RemoteAttachState::Connected
    });
    sockets.refuse.store(true, Ordering::Release);
    link.go_down();
    wait_until("the loss", || {
        handle.state() == RemoteAttachState::disconnected()
    });
    assert_eq!(title(), "vim · home-mini · Reconnecting 1");
    assert_joins(handle);
}

#[test]
fn a_device_pane_has_its_device_in_the_title() {
    let identity = |cached_title: Option<&str>| RemotePaneIdentity {
        endpoint: "device:home-mini".to_string(),
        pane_id: PANE,
        cached_title: cached_title.map(str::to_string),
        server_instance: None,
    };
    let title = |cached, state, live| tab_title(&identity(cached), &state, live);
    let connected = RemoteAttachState::Connected;
    let detached = RemoteAttachState::Detached;
    assert_eq!(title(None, connected.clone(), "vim"), "vim · home-mini");
    assert_eq!(title(Some("sh"), connected.clone(), " "), "sh · home-mini");
    assert_eq!(title(None, connected, ""), "device:home-mini");
    assert_eq!(
        title(Some("sh"), detached, "vim"),
        "sh · home-mini · Detached"
    );
}

fn mirrored(link: &Arc<FakeLink>, viewer_size: GridSize) -> (ListedPane, Arc<MirroredPane>) {
    let pane = Arc::new(MirroredPane::new(Some("office-mbp".parse().unwrap())));
    let listed = ListedPane {
        target: target(link),
        server_instance: None,
        mirrored: Some((viewer_size, pane.clone())),
    };
    (listed, pane)
}

pub(crate) fn attach_over_ipc(
    pane: ListedPane,
    terminal: Arc<Mutex<Terminal>>,
    state: Arc<Mutex<RemoteAttachState>>,
) -> RemoteConnectionHandle {
    spawn_connection_manager(
        pane,
        terminal,
        state,
        IpcConnectionFactory,
        SystemClock,
        SilentNotifier,
    )
    .unwrap()
}

fn screen(terminal: &Mutex<Terminal>) -> String {
    terminal.lock().scrollback_text().unwrap_or_default()
}

#[test]
fn a_mirrored_pane_names_its_holder_and_is_taken_over_only_on_request() {
    let link = FakeLink::up("/a/noa.sock", "token-a");
    let sockets = FakeSockets::new(&link, false);
    *sockets.held_by.lock() = Some("studio".to_owned());
    let (clock, _tick) = TickClock::new();
    let terminal = terminal();
    let size = terminal.lock().size;
    let handle = spawn_connection_manager(
        mirrored(&link, size).0,
        terminal.clone(),
        Arc::new(Mutex::new(RemoteAttachState::Detached)),
        sockets.clone(),
        clock.clone(),
        SilentNotifier,
    )
    .unwrap();
    let held = RemoteAttachState::Held(Holder(Some("studio".parse().unwrap())));
    wait_until("the news of the holder", || handle.state() == held);
    assert!(screen(&terminal).contains("studio has this pane."));
    assert!(screen(&terminal).contains("Press a key to take it over."));
    assert!(!handle.send_input(b"typed at a held pane".to_vec()));

    link.announce_change();
    assert!(handle.resize(GridSize::new(100, 30)));
    assert_eq!(handle.state(), held);
    assert_eq!((sockets.attempts().len(), clock.waits()), (1, vec![]));

    assert!(handle.take_over());
    wait_until("the takeover", || {
        handle.state() == RemoteAttachState::Connected
    });
    assert_eq!(*sockets.reserved.lock(), [PANE]);
    assert!(!handle.take_over());
    assert_joins(handle);
}

#[test]
fn a_mirrored_pane_takes_its_own_stale_lease_without_a_question() {
    let link = FakeLink::up("/a/noa.sock", "token-a");
    let sockets = FakeSockets::new(&link, false);
    *sockets.held_by.lock() = Some("office-mbp".to_owned());
    let terminal = terminal();
    let size = terminal.lock().size;
    let handle = spawn_connection_manager(
        mirrored(&link, size).0,
        terminal,
        Arc::new(Mutex::new(RemoteAttachState::Detached)),
        sockets.clone(),
        TickClock::new().0,
        SilentNotifier,
    )
    .unwrap();
    wait_until("the attach", || {
        handle.state() == RemoteAttachState::Connected
    });
    assert_joins(handle);
}

#[test]
fn a_mirrored_pane_leaves_a_single_pane_that_works_here_alone_until_a_person_asks() {
    let server = ForwardedServer::start_for(
        Some("office-mbp"),
        noa_ipc::server::server_instance_id(),
        Arc::<EchoShell>::default(),
        Broadcaster::new(),
        "both",
        "token-a",
    );
    let link = FakeLink::up(server.socket.to_str().unwrap(), "token-a");
    let single_terminal = terminal();
    let single = attach_over_ipc(
        target(&link).into(),
        single_terminal.clone(),
        Arc::new(Mutex::new(RemoteAttachState::Detached)),
    );
    wait_until("the single pane", || {
        single.state() == RemoteAttachState::Connected
    });

    let terminal = terminal();
    let size = terminal.lock().size;
    let mirror = attach_over_ipc(
        mirrored(&link, size).0,
        terminal.clone(),
        Arc::new(Mutex::new(RemoteAttachState::Detached)),
    );
    let this_device = Holder(Some("office-mbp".parse().unwrap()));
    wait_until("the mirror rests", || {
        mirror.state() == RemoteAttachState::Held(this_device.clone())
    });
    assert_eq!(single.state(), RemoteAttachState::Connected);
    assert!(single.send_input(b"still mine".to_vec()));
    wait_until("the echo", || {
        screen(&single_terminal).contains("still mine")
    });

    assert!(mirror.take_over());
    wait_until("the takeover", || {
        mirror.state() == RemoteAttachState::Connected
            && single.state() == RemoteAttachState::Detached
    });
    assert_joins(mirror);

    let next_link = FakeLink::up(server.socket.to_str().unwrap(), "token-a");
    assert!(single.manual_retry(target(&next_link)));
    wait_until("the single pane over its new link", || {
        single.state() == RemoteAttachState::Connected
    });
    let mirror = attach_over_ipc(
        mirrored(&next_link, size).0,
        terminal,
        Arc::new(Mutex::new(RemoteAttachState::Detached)),
    );
    wait_until("the mirror rests again", || {
        mirror.state() == RemoteAttachState::Held(this_device.clone())
    });
    assert_eq!(single.state(), RemoteAttachState::Connected);
    assert_joins(mirror);
    assert_joins(single);
}

#[test]
fn a_mirrored_pane_waits_while_a_single_pane_asks_for_the_same_lease() {
    let link = FakeLink::up("/a/noa.sock", "token-a");
    let (_, pane) = mirrored(&link, GridSize::new(80, 24));
    let sockets = FakeSockets::new(&link, false);
    *sockets.held_by.lock() = Some("office-mbp".to_owned());
    let asking = link.panes_here().begin(PANE);
    let mut factory = AsMirrored {
        factory: sockets.clone(),
        pane: Some(pane.clone()),
        link: Some(link.clone()),
    };
    let mut reserve = || {
        factory
            .connect_unix(Path::new("/a/noa.sock"), "token-a", requested_scopes())
            .ok()
            .unwrap()
            .reserve_attach(PANE)
    };
    assert!(reserve().is_err());
    assert_eq!(pane.take_holder(), None);
    assert!(sockets.reserved.lock().is_empty());

    drop(asking);
    assert!(reserve().is_ok());
    assert_eq!(*sockets.reserved.lock(), [PANE]);
}

#[test]
fn a_mirrored_pane_that_another_device_takes_rests_until_it_is_taken_back() {
    let server = ForwardedServer::start(Arc::default(), Broadcaster::new(), "mirror", "token-a");
    let link = FakeLink::up(server.socket.to_str().unwrap(), "token-a");
    let terminal = terminal();
    let size = terminal.lock().size;
    let handle = attach_over_ipc(
        mirrored(&link, size).0,
        terminal.clone(),
        Arc::new(Mutex::new(RemoteAttachState::Detached)),
    );
    wait_until("the first attach", || {
        handle.state() == RemoteAttachState::Connected
    });

    let connect =
        || noa_ipc::Client::connect_unix(&server.socket, "token-a", requested_scopes()).unwrap();
    let mut other = connect();
    let reservation = other.reserve_attach_takeover(PANE).unwrap();
    let _raw = other.open_reserved_attach(PANE, &reservation).unwrap();
    wait_until("the loss", || {
        handle.state() == RemoteAttachState::Held(Holder(None))
    });
    assert!(screen(&terminal).contains("Another device has this pane."));

    assert!(handle.take_over());
    wait_until("the pane is back", || {
        handle.state() == RemoteAttachState::Connected
    });
    assert_joins(handle);
}

#[test]
fn a_mirrored_pane_sends_the_viewers_size_and_reads_the_seed_at_the_hosts() {
    let link = FakeLink::up("/a/noa.sock", "token-a");
    let (host, viewer) = (GridSize::new(60, 10), GridSize::new(100, 30));
    let (_, pane) = mirrored(&link, viewer);
    pane.set_host_size(Some(host));
    let mut sockets = AsMirrored {
        factory: FakeSockets::new(&link, false),
        pane: Some(pane.clone()),
        link: Some(link.clone()),
    };
    let scopes = requested_scopes();
    let mut control = sockets
        .connect_unix(Path::new("/a/noa.sock"), "token-a", scopes)
        .ok()
        .unwrap();
    assert!(control.resize_pane(PANE, viewer).is_ok());
    assert_eq!(control.size_after_resize(viewer), host);

    let says_the_new_size = std::thread::spawn({
        let pane = pane.clone();
        move || pane.set_host_size(Some(viewer))
    });
    assert!(control.resize_pane(PANE, viewer).is_ok());
    says_the_new_size.join().unwrap();
    assert_eq!(control.size_after_resize(viewer), viewer);

    pane.set_host_size(None);
    assert_eq!(control.size_after_resize(host), host);
}
