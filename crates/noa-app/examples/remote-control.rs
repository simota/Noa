use std::io::{self, Write};
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::process::Command;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use noa_ipc::backend::{AttachSeed, GridResult, IpcBackend, PaneRef, TextResult, WindowRef};
use noa_ipc::protocol::{Panel, SplitDirection, TextSource, WireId};
use noa_ipc::{
    AttachOutputSender, Broadcaster, Client, ClientError, IpcError, Scope, ScopeSet, Server,
    ServerConfig,
};
use noa_remote::device::DeviceName;
use noa_remote::ssh::HubAddress;
use noa_remote::viewer::{self, Connected, Link, Reason, Viewer, ViewerHandle};
use noa_remote::{host, host::Host};
use serde_json::{Value, json};

const USAGE: &str = "usage: remote-control host HUB HUB_SOCKET NAME NOA | \
                     remote-control viewer HUB HUB_SOCKET HOST | \
                     remote-control host-of-windows HUB HUB_SOCKET NAME NOA | \
                     remote-control viewer-of-windows HUB HUB_SOCKET NAME";
const PANE: PaneRef = 1;
const TICK: Duration = Duration::from_millis(50);
const LINK_POLL: Duration = Duration::from_millis(50);

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    match arguments[..] {
        ["host", hub, socket, name, noa] => {
            let sessions = EchoSessions {
                pane: EchoPane::start(),
                broadcaster: Broadcaster::new(),
            };
            run_host(hub_at(hub, socket), name, noa, sessions, |order| {
                panic!("no order of a host: {order}")
            });
        }
        ["host-of-windows", hub, socket, name, noa] => {
            let (order, orders) = crossbeam_channel::unbounded();
            let sessions = noa_app::serve_windows(orders, tell).expect("the first shell starts");
            run_host(hub_at(hub, socket), name, noa, sessions, |line| {
                order.send(line).expect("the windows are served")
            });
        }
        ["viewer-of-windows", hub, socket, name] => run_viewer_of_windows(hub, socket, name),
        ["viewer", hub, socket, host] => run_viewer(hub_at(hub, socket), host),
        _ => panic!("{USAGE}"),
    }
}

fn tell(event: Value) {
    let _ = writeln!(io::stdout().lock(), "{event}");
}

fn hub_at(address: &str, socket: &str) -> HubAddress {
    let address: HubAddress = address.parse().expect("a hub address");
    address.through(Command::new("/usr/bin/nc").args(["-U", socket]))
}

struct Home {
    path: PathBuf,
    known_hosts: PathBuf,
    remote: PathBuf,
    runtime: PathBuf,
}

impl Home {
    fn of_this_process() -> Self {
        let home = PathBuf::from(std::env::var_os("HOME").expect("HOME is set"));
        Self {
            known_hosts: home.join(".ssh/known_hosts"),
            remote: noa_config::remote_dir().expect("a data directory"),
            runtime: home.join("r"),
            path: home,
        }
    }
}

fn all_scopes() -> ScopeSet {
    let mut scopes = ScopeSet::empty();
    for scope in [Scope::Read, Scope::Control, Scope::Input, Scope::Attach] {
        scopes.insert(scope);
    }
    scopes
}

fn run_host(
    hub: HubAddress,
    name: &str,
    noa: &str,
    sessions: impl host::Sessions,
    follow: impl Fn(String),
) {
    let home = Home::of_this_process();
    let settings = host::Settings {
        hub,
        name: name.parse().expect("a device name"),
        home: home.path,
        known_hosts: home.known_hosts,
        directory: home.remote,
        runtime: home.runtime,
        program: noa.into(),
    };
    let host = Host::start(settings, sessions, |notice| tell(notice_event(notice)));
    for order in io::stdin().lines().map_while(Result::ok) {
        match order.as_str() {
            "wake" => host.wake(),
            _ => follow(order),
        }
    }
}

fn notice_event(notice: host::Notice) -> Value {
    match notice {
        host::Notice::Connecting => json!({ "event": "connecting" }),
        host::Notice::Online => json!({ "event": "online" }),
        host::Notice::Waiting { error } => json!({ "event": "waiting", "error": error }),
        host::Notice::Replaced => json!({ "event": "replaced" }),
        host::Notice::Request {
            device,
            fingerprint,
            key_changed,
        } => json!({
            "event": "request",
            "device": device,
            "fingerprint": fingerprint.to_string(),
            "keyChanged": key_changed,
        }),
        host::Notice::ViewerConnected(device) => json!({ "event": "login", "device": device }),
        host::Notice::ViewerGone(device) => json!({ "event": "gone", "device": device }),
        host::Notice::ViewerFailed { device, error } => {
            json!({ "event": "failed", "device": device, "error": error })
        }
    }
}

struct EchoSessions {
    pane: Arc<EchoPane>,
    broadcaster: Broadcaster,
}

impl host::Sessions for EchoSessions {
    fn open(&mut self, device: &DeviceName) -> io::Result<host::Session> {
        let token: String = rand::random::<[u8; 32]>()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let config = ServerConfig {
            port: 0,
            bind_addr: Ipv4Addr::LOCALHOST.into(),
            token: token.clone(),
            allowed_scopes: all_scopes(),
            hello_deadline: ServerConfig::DEFAULT_HELLO_DEADLINE,
            handshake_timeout: ServerConfig::DEFAULT_HANDSHAKE_TIMEOUT,
            max_connections: ServerConfig::DEFAULT_MAX_CONNECTIONS,
        };
        let server = Server::start(config, self.pane.clone(), self.broadcaster.clone())?;
        let port = server.port();
        tell(json!({ "event": "opened", "device": device, "port": port }));
        Ok(host::Session {
            port,
            token,
            guard: Box::new((server, TellsItsEnd)),
        })
    }
}

struct TellsItsEnd;

impl Drop for TellsItsEnd {
    fn drop(&mut self) {
        tell(json!({ "event": "closed" }));
    }
}

struct EchoPane(Mutex<Screen>);

struct Screen {
    cols: u16,
    rows: u16,
    output: Option<(u64, AttachOutputSender)>,
}

impl EchoPane {
    fn start() -> Arc<Self> {
        let pane = Arc::new(Self(Mutex::new(Screen {
            cols: 80,
            rows: 24,
            output: None,
        })));
        let ticking = Arc::clone(&pane);
        thread::spawn(move || {
            loop {
                let now = SystemTime::now().duration_since(UNIX_EPOCH);
                let now = now.expect("the time is after 1970").as_secs_f64();
                let _ = ticking.print(format!("tick {now:.3}\r\n").into_bytes());
                thread::sleep(TICK);
            }
        });
        pane
    }

    fn change<T>(&self, change: impl FnOnce(&mut Screen) -> T) -> T {
        change(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn print(&self, bytes: Vec<u8>) -> Result<(), IpcError> {
        let output = self.change(|screen| screen.output.clone());
        let (_, output) = output.ok_or(IpcError::PaneClosed)?;
        output.send(bytes).map_err(|_| IpcError::PaneClosed)
    }
}

impl IpcBackend for EchoPane {
    fn list_panels(&self) -> Arc<Vec<Panel>> {
        Arc::new(vec![Panel {
            agent: None,
            attachable: true,
            attention: false,
            auto_approve: None,
            branch: None,
            busy: false,
            cwd: "/".to_owned(),
            exit: None,
            label: None,
            name: "echo".to_owned(),
            pane_id: WireId(PANE),
            parent_pane_id: None,
            preview: Vec::new(),
            process: None,
            spawn: None,
            surface_id: None,
            window_group_id: WireId(1),
            window_id: WireId(1),
        }])
    }

    fn validate_attach(&self, pane: PaneRef) -> Result<(), IpcError> {
        (pane == PANE).then_some(()).ok_or(IpcError::UnknownPane)
    }

    fn open_attach(
        &self,
        _pane: PaneRef,
        generation: u64,
        output: AttachOutputSender,
    ) -> Result<AttachSeed, IpcError> {
        self.change(|screen| {
            if matches!(screen.output, Some((newer, _)) if newer > generation) {
                return Err(IpcError::PaneClosed);
            }
            screen.output = Some((generation, output));
            Ok(format!("seed {}x{}\r\n", screen.cols, screen.rows)
                .into_bytes()
                .into())
        })
    }

    fn write_attach(&self, _pane: PaneRef, _generation: u64, bytes: &[u8]) -> Result<(), IpcError> {
        tell(json!({ "event": "typed", "text": String::from_utf8_lossy(bytes) }));
        self.print(bytes.to_vec())
    }

    fn detach_attach(&self, _pane: PaneRef, generation: u64) -> Result<(), IpcError> {
        self.change(|screen| screen.output.take_if(|(current, _)| *current <= generation));
        Ok(())
    }

    fn resize_pane(
        &self,
        _pane: PaneRef,
        _generation: u64,
        cols: u16,
        rows: u16,
    ) -> Result<(), IpcError> {
        self.change(|screen| (screen.cols, screen.rows) = (cols, rows));
        self.print(format!("size {cols}x{rows}\r\n").into_bytes())
    }

    fn get_text(&self, _: PaneRef, _: TextSource, _: usize) -> Result<TextResult, IpcError> {
        Err(IpcError::Unsupported("get_text"))
    }

    fn get_grid(&self, _: PaneRef, _: u64, _: u64) -> Result<GridResult, IpcError> {
        Err(IpcError::Unsupported("get_grid"))
    }

    fn send_text(&self, _: PaneRef, _: &str, _: bool, _: bool, _: bool) -> Result<(), IpcError> {
        Err(IpcError::Unsupported("send_text"))
    }

    fn focus_pane(&self, _: PaneRef) -> Result<(), IpcError> {
        Err(IpcError::Unsupported("focus_pane"))
    }

    fn new_tab(&self, _: Option<WindowRef>) -> Result<PaneRef, IpcError> {
        Err(IpcError::Unsupported("new_tab"))
    }

    fn split(&self, _: PaneRef, _: SplitDirection) -> Result<PaneRef, IpcError> {
        Err(IpcError::Unsupported("split"))
    }

    fn close_pane(&self, _: PaneRef) -> Result<(), IpcError> {
        Err(IpcError::Unsupported("close_pane"))
    }
}

enum Order {
    Type(String),
    Resize(u16, u16),
}

fn viewer_settings(hub: HubAddress) -> viewer::Settings {
    let home = Home::of_this_process();
    viewer::Settings {
        hub,
        known_hosts: home.known_hosts,
        directory: home.remote,
        runtime_directory: home.runtime,
    }
}

fn run_viewer_of_windows(hub: &str, socket: &str, name: &str) {
    let address = hub_at(hub, socket);
    let (order, orders) = mpsc::channel();
    thread::spawn(move || {
        for line in io::stdin().lines().map_while(Result::ok) {
            if order.send(line).is_err() {
                return;
            }
        }
    });
    noa_app::mirror_windows(
        noa_config::RemoteHub::parse(hub).expect("a hub address"),
        name.parse().expect("a device name"),
        move || viewer_settings(address.clone()),
        &orders,
        tell,
    );
}

fn run_viewer(hub: HubAddress, host: &str) {
    let viewer = Viewer::start(viewer_settings(hub), |_| {});
    let host: DeviceName = host.parse().expect("a device name");
    let (order, orders) = mpsc::channel();
    thread::scope(|scope| {
        scope.spawn(|| mirror(&viewer, &host, orders));
        for line in io::stdin().lines().map_while(Result::ok) {
            let (command, rest) = line.split_once(' ').unwrap_or((&line, ""));
            let sent = match command {
                "connect" => {
                    let error = viewer.connect(&host).err().map(|error| error.to_string());
                    tell(json!({ "event": "asked", "error": error }));
                    continue;
                }
                "disconnect" => {
                    viewer.disconnect(&host);
                    continue;
                }
                "type" => Order::Type(rest.to_owned()),
                "resize" => {
                    let (cols, rows) = rest.split_once(' ').expect("COLS ROWS");
                    Order::Resize(cols.parse().expect("COLS"), rows.parse().expect("ROWS"))
                }
                other => panic!("no order of a viewer: {other}"),
            };
            if order.send(sent).is_err() {
                return;
            }
        }
        drop(order);
    });
}

fn mirror(viewer: &ViewerHandle, host: &DeviceName, orders: Receiver<Order>) {
    let mut link = Link::Down(Reason::NotConnected);
    loop {
        let now = viewer.wait_for_change(host, &link, LINK_POLL);
        if now != link {
            tell(match &now {
                Link::Up(_) => json!({ "event": "up" }),
                Link::Down(reason) => json!({ "event": "down", "reason": reason.to_string() }),
            });
            link = now;
        }
        if let Link::Up(connected) = &link {
            match show_pane(connected, &orders) {
                Ok(()) => return,
                Err(error) => tell(json!({ "event": "detached", "error": error.to_string() })),
            }
        } else if matches!(orders.try_recv(), Err(TryRecvError::Disconnected)) {
            return;
        }
    }
}

fn show_pane(connected: &Connected, orders: &Receiver<Order>) -> Result<(), ClientError> {
    let token = connected.token.reveal();
    let mut control = Client::connect_unix(&connected.socket, token, all_scopes())?;
    let pane = control.list_panels()?[0].pane_id.0;
    let mut attached = control.attach(pane)?;
    let seed = String::from_utf8_lossy(attached.seed()).into_owned();
    tell(json!({ "event": "attached", "seed": seed, "token": token }));
    loop {
        match orders.try_recv() {
            Ok(Order::Type(text)) => attached.send_raw(text.as_bytes())?,
            Ok(Order::Resize(cols, rows)) => control.resize_pane(pane, cols, rows)?,
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => return Ok(()),
        }
        if let Some(bytes) = attached.poll_raw()? {
            tell(json!({ "event": "output", "text": String::from_utf8_lossy(&bytes) }));
        }
    }
}
