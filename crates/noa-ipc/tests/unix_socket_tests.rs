#![cfg(unix)]

use std::io;
use std::net::{Shutdown, TcpStream};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, unbounded};
use noa_ipc::backend::{GridResult, IpcBackend, PaneRef, TextResult, WindowRef};
use noa_ipc::error::IpcError;
use noa_ipc::protocol::{EventKind, Panel, SplitDirection, TextSource, WireId};
use noa_ipc::{
    AttachOutputSender, Broadcaster, Client, ClientError, Notification, ScopeSet, Server,
    ServerConfig, ServerHandle, TOO_MANY_CONNECTIONS_REASON,
};

const TOKEN: &str = "control-token";
const PATIENCE: Duration = Duration::from_secs(30);

fn panel() -> Panel {
    Panel {
        auto_approve: None,
        window_group_id: WireId(1),
        window_id: WireId(1),
        pane_id: WireId(1),
        name: "shell".to_string(),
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
    }
}

struct EchoBackend {
    seed: Vec<u8>,
    output: Mutex<Option<AttachOutputSender>>,
    detached_tx: Sender<PaneRef>,
    detached: Receiver<PaneRef>,
}

impl EchoBackend {
    fn new(seed: Vec<u8>) -> Arc<Self> {
        let (detached_tx, detached) = unbounded();
        Arc::new(Self {
            seed,
            output: Mutex::new(None),
            detached_tx,
            detached,
        })
    }
}

impl IpcBackend for EchoBackend {
    fn list_panels(&self) -> Arc<Vec<Panel>> {
        Arc::new(vec![panel()])
    }

    fn get_text(
        &self,
        _pane: PaneRef,
        _source: TextSource,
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

    fn split(&self, _pane: PaneRef, _direction: SplitDirection) -> Result<PaneRef, IpcError> {
        Err(IpcError::Unsupported("split"))
    }

    fn close_pane(&self, _pane: PaneRef) -> Result<(), IpcError> {
        Err(IpcError::Unsupported("close_pane"))
    }

    fn validate_attach(&self, pane: PaneRef) -> Result<(), IpcError> {
        if pane == 1 {
            Ok(())
        } else {
            Err(IpcError::UnknownPane)
        }
    }

    fn open_attach(
        &self,
        _pane: PaneRef,
        _generation: u64,
        output: AttachOutputSender,
    ) -> Result<Vec<u8>, IpcError> {
        *self.output.lock().unwrap() = Some(output);
        Ok(self.seed.clone())
    }

    fn write_attach(&self, _pane: PaneRef, _generation: u64, bytes: &[u8]) -> Result<(), IpcError> {
        let output = self.output.lock().unwrap().clone();
        output
            .ok_or(IpcError::PaneClosed)?
            .send(bytes.to_vec())
            .map_err(|_| IpcError::PaneClosed)
    }

    fn detach_attach(&self, pane: PaneRef, _generation: u64) -> Result<(), IpcError> {
        *self.output.lock().unwrap() = None;
        self.detached_tx.send(pane).unwrap();
        Ok(())
    }
}

struct Forwarder {
    path: PathBuf,
    accepted: Arc<AtomicUsize>,
    stopping: Arc<AtomicBool>,
    accept_thread: Option<thread::JoinHandle<()>>,
}

impl Forwarder {
    fn to_port(port: u16) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "noa-{}-{}.sock",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        Self::bind(path, port)
    }

    fn bind(path: PathBuf, port: u16) -> Self {
        let listener = UnixListener::bind(&path).unwrap();
        let accepted = Arc::new(AtomicUsize::new(0));
        let stopping = Arc::new(AtomicBool::new(false));
        let accept_thread = thread::spawn({
            let accepted = accepted.clone();
            let stopping = stopping.clone();
            move || {
                for near in listener.incoming() {
                    if stopping.load(Ordering::SeqCst) {
                        return;
                    }
                    accepted.fetch_add(1, Ordering::SeqCst);
                    relay(
                        near.unwrap(),
                        TcpStream::connect(("127.0.0.1", port)).unwrap(),
                    );
                }
            }
        });
        Self {
            path,
            accepted,
            stopping,
            accept_thread: Some(accept_thread),
        }
    }

    fn connect(&self, scopes: ScopeSet) -> Result<Client, ClientError> {
        Client::connect_unix(&self.path, TOKEN, scopes)
    }
}

impl Drop for Forwarder {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::SeqCst);
        let _ = UnixStream::connect(&self.path);
        let _ = self.accept_thread.take().unwrap().join();
        let _ = std::fs::remove_file(&self.path);
    }
}

fn relay(near: UnixStream, far: TcpStream) {
    far.set_nodelay(true).unwrap();
    let (mut near_read, mut far_write) = (near.try_clone().unwrap(), far.try_clone().unwrap());
    thread::spawn(move || {
        let _ = io::copy(&mut near_read, &mut far_write);
        let _ = far_write.shutdown(Shutdown::Write);
    });
    let (mut far_read, mut near_write) = (far, near);
    thread::spawn(move || {
        let _ = io::copy(&mut far_read, &mut near_write);
        let _ = near_write.shutdown(Shutdown::Both);
    });
}

fn serve(
    backend: Arc<EchoBackend>,
    broadcaster: Broadcaster,
    max_connections: usize,
) -> (ServerHandle, Forwarder) {
    let handle = Server::start(
        ServerConfig {
            port: 0,
            bind_addr: ServerConfig::DEFAULT_BIND_ADDR,
            token: TOKEN.to_string(),
            allowed_scopes: ScopeSet::from_strings(["read", "attach"]),
            hello_deadline: ServerConfig::DEFAULT_HELLO_DEADLINE,
            handshake_timeout: ServerConfig::DEFAULT_HANDSHAKE_TIMEOUT,
            max_connections,
        },
        backend,
        broadcaster,
    )
    .unwrap();
    let forwarder = Forwarder::to_port(handle.port());
    (handle, forwarder)
}

fn attach_scopes() -> ScopeSet {
    ScopeSet::from_strings(["attach"])
}

#[test]
fn control_calls_and_notifications_pass_through_the_socket() {
    let broadcaster = Broadcaster::new();
    let (handle, forwarder) = serve(
        EchoBackend::new(Vec::new()),
        broadcaster.clone(),
        ServerConfig::DEFAULT_MAX_CONNECTIONS,
    );
    let scopes = ScopeSet::from_strings(["read"]);
    let direct =
        Client::connect(&format!("ws://127.0.0.1:{}/", handle.port()), TOKEN, scopes).unwrap();

    let mut client = forwarder.connect(scopes).unwrap();

    assert_eq!(client.granted_scopes(), scopes);
    assert_eq!(client.server_instance_id(), direct.server_instance_id());
    assert_eq!(client.server_version(), direct.server_version());
    assert_eq!(client.supports_board_tab(), direct.supports_board_tab());
    assert_eq!(client.list_panels().unwrap()[0].pane_id, WireId(1));

    client.subscribe(&[EventKind::StateChanged], None).unwrap();
    broadcaster.broadcast_state_changed(vec![panel()]);
    match client.next_notification(PATIENCE).unwrap() {
        Some(Notification::StateChanged {
            panels, dropped, ..
        }) => {
            assert_eq!(panels[0].pane_id, WireId(1));
            assert!(!dropped);
        }
        other => panic!("expected noa.stateChanged, got {other:?}"),
    }
}

#[test]
fn attach_seeds_echoes_answers_pings_and_closes_through_the_socket() {
    let seed = (0..(300 * 1024 + 17))
        .map(|index| (index % 251) as u8)
        .collect::<Vec<_>>();
    let backend = EchoBackend::new(seed.clone());
    let (_handle, forwarder) = serve(
        backend.clone(),
        Broadcaster::new(),
        ServerConfig::DEFAULT_MAX_CONNECTIONS,
    );
    let mut control = forwarder.connect(attach_scopes()).unwrap();

    let mut raw = control.attach(1).unwrap();
    assert_eq!(raw.seed(), seed);
    assert_eq!(forwarder.accepted.load(Ordering::SeqCst), 2);

    assert_eq!(raw.poll_raw().unwrap(), None);
    raw.send_raw(&seed).unwrap();
    let mut echoed = Vec::new();
    while echoed.len() < seed.len() {
        echoed.extend(raw.read_raw().unwrap());
    }
    assert_eq!(echoed, seed);

    raw.send_ping().unwrap();
    let deadline = Instant::now() + PATIENCE;
    while !raw.take_pong() {
        assert!(Instant::now() < deadline, "no pong arrived");
        assert_eq!(raw.poll_raw().unwrap(), None);
    }

    raw.close().unwrap();
    assert_eq!(backend.detached.recv_timeout(PATIENCE).unwrap(), 1);
}

#[test]
fn an_attach_url_naming_another_port_still_attaches_through_the_socket() {
    let (_handle, forwarder) = serve(
        EchoBackend::new(b"seed".to_vec()),
        Broadcaster::new(),
        ServerConfig::DEFAULT_MAX_CONNECTIONS,
    );
    let mut control = forwarder.connect(attach_scopes()).unwrap();
    let mut reservation = control.reserve_attach(1).unwrap();

    reservation.attach_url = "ws://192.0.2.1:9/elsewhere".to_string();
    assert!(matches!(
        control.open_reserved_attach(1, &reservation),
        Err(ClientError::InvalidInput(_))
    ));

    reservation.attach_url = "ws://192.0.2.1:9/attach".to_string();
    let raw = control.open_reserved_attach(1, &reservation).unwrap();
    assert_eq!(raw.seed(), b"seed");
}

#[test]
fn a_relative_path_names_the_same_socket_after_the_working_directory_changes() {
    const TEST: &str = "a_relative_path_names_the_same_socket_after_the_working_directory_changes";
    const DIRECTORIES: &str = "NOA_IPC_TEST_DIRECTORIES";
    let Some(root) = std::env::var_os(DIRECTORIES).map(PathBuf::from) else {
        let root = std::env::temp_dir().join(format!("noa-{}", std::process::id()));
        std::fs::create_dir_all(root.join("a")).unwrap();
        std::fs::create_dir_all(root.join("b")).unwrap();
        let status = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", TEST])
            .env(DIRECTORIES, &root)
            .current_dir(root.join("a"))
            .status()
            .unwrap();
        std::fs::remove_dir_all(&root).unwrap();
        assert!(status.success());
        return;
    };

    let (handle, _) = serve(
        EchoBackend::new(b"seed".to_vec()),
        Broadcaster::new(),
        ServerConfig::DEFAULT_MAX_CONNECTIONS,
    );
    let connected = Forwarder::bind(root.join("a/v.sock"), handle.port());
    let other = Forwarder::bind(root.join("b/v.sock"), handle.port());
    let mut control = Client::connect_unix(Path::new("v.sock"), TOKEN, attach_scopes()).unwrap();

    std::env::set_current_dir(root.join("b")).unwrap();
    assert_eq!(control.attach(1).unwrap().seed(), b"seed");
    assert_eq!(connected.accepted.load(Ordering::SeqCst), 2);
    assert_eq!(other.accepted.load(Ordering::SeqCst), 0);
}

#[test]
fn a_missing_socket_path_is_a_transport_error() {
    let missing = Path::new("/nonexistent/noa.sock");
    assert!(matches!(
        Client::connect_unix(missing, TOKEN, attach_scopes()),
        Err(ClientError::Transport(_))
    ));
}

#[test]
fn server_refusals_keep_their_errors_through_the_socket() {
    let (_handle, forwarder) = serve(EchoBackend::new(Vec::new()), Broadcaster::new(), 1);
    assert!(matches!(
        Client::connect_unix(&forwarder.path, " ", attach_scopes()),
        Err(ClientError::InvalidInput(_))
    ));

    let mut control = forwarder.connect(attach_scopes()).unwrap();
    assert!(matches!(
        control.attach(2),
        Err(ClientError::Rpc { code: -32002, .. })
    ));
    for refused in [
        forwarder.connect(attach_scopes()).err(),
        control.attach(1).err(),
    ] {
        match refused {
            Some(ClientError::TooManyConnections(reason)) => {
                assert!(reason.contains(TOO_MANY_CONNECTIONS_REASON))
            }
            other => panic!("expected the connection limit, got {other:?}"),
        }
    }
}
