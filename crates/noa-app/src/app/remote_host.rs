mod system;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::convert::Infallible;
use std::fmt;
use std::io;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use noa_config::{RemoteHub, RemoteName};
use noa_ipc::{Broadcaster, Scope, ScopeSet, Server, ServerConfig};
use noa_remote::device::DeviceName;
use noa_remote::host::{Host, HostHandle, Notice, Session, Sessions, Settings};

use super::ipc::BackendSource;
use super::{App, AppConfig};
use crate::events::{RemoteHostEvent, UserEvent};
use crate::ipc_bridge::EventSink;
pub(super) use system::SystemWatch;
use system::{IdleSleepAssertion, SleepBlocker};

const MAX_SESSION_CONNECTIONS: usize = 256;
const REQUEST_NOTIFICATION_INTERVAL: Duration = Duration::from_secs(10 * 60);
const MAX_REQUEST_NOTIFICATIONS_PER_INTERVAL: usize = 32;
const QUIT_TIME: Duration = Duration::from_secs(2);

#[derive(Clone, Debug, PartialEq, Eq)]
struct Target {
    hub: RemoteHub,
    name: RemoteName,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Wanted {
    Off,
    Incomplete(&'static str),
    Host(Target),
}

impl Wanted {
    fn by(config: &AppConfig) -> Self {
        if !config.remote_host {
            return Self::Off;
        }
        match (&config.remote_hub, &config.remote_name) {
            (Some(hub), Some(name)) => Self::Host(Target {
                hub: hub.clone(),
                name: name.clone(),
            }),
            (None, Some(_)) => Self::Incomplete("remote-host needs a valid remote-hub"),
            (Some(_), None) => Self::Incomplete("remote-host needs a valid remote-name"),
            (None, None) => {
                Self::Incomplete("remote-host needs a valid remote-hub and remote-name")
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum HostState {
    Off,
    Connecting,
    Online,
    Waiting { reason: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RemoteHostStatus {
    pub(super) state: HostState,
    pub(super) viewers: Vec<DeviceName>,
}

impl fmt::Display for RemoteHostStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.state {
            HostState::Off => f.write_str("off")?,
            HostState::Connecting => f.write_str("connecting")?,
            HostState::Online => f.write_str("online")?,
            HostState::Waiting { reason } => write!(f, "waiting: {reason}")?,
        }
        for (number, viewer) in self.viewers.iter().enumerate() {
            let before = if number == 0 { "; viewers: " } else { ", " };
            write!(f, "{before}{viewer}")?;
        }
        Ok(())
    }
}

trait Hosting {
    fn wake(&self);
}

impl Hosting for HostHandle {
    fn wake(&self) {
        HostHandle::wake(self);
    }
}

type Launch = Box<dyn Fn(u64, &Target) -> Result<Box<dyn Hosting>, String> + Send>;

enum Order {
    Start(u64, Target),
    Stop,
    Wake,
}

struct Worker {
    orders: Sender<Order>,
    ended: Receiver<Infallible>,
}

impl Worker {
    fn start(launch: Launch, events: EventSink) -> Self {
        let (orders, received) = mpsc::channel();
        let (ends, ended) = mpsc::channel();
        std::thread::spawn(move || {
            let _ends = ends;
            let mut hosting: Option<Box<dyn Hosting>> = None;
            for order in received {
                match order {
                    Order::Start(run, target) => {
                        hosting = None;
                        match launch(run, &target) {
                            Ok(started) => hosting = Some(started),
                            Err(error) => {
                                let notice = Notice::Waiting { error };
                                events(UserEvent::RemoteHost(RemoteHostEvent::Notice {
                                    run,
                                    notice,
                                }));
                            }
                        }
                    }
                    Order::Stop => hosting = None,
                    Order::Wake => {
                        if let Some(hosting) = &hosting {
                            hosting.wake();
                        }
                    }
                }
            }
            drop(hosting);
        });
        Self { orders, ended }
    }

    fn order(&self, order: Order) {
        let _ = self.orders.send(order);
    }
}

#[must_use]
pub(super) struct Quitting {
    what: &'static str,
    ended: Option<Receiver<Infallible>>,
    deadline: Instant,
}

impl Quitting {
    pub(super) fn new(what: &'static str, ended: Option<Receiver<Infallible>>) -> Self {
        Self {
            what,
            ended,
            deadline: Instant::now() + QUIT_TIME,
        }
    }

    pub(super) fn wait(self) {
        if let Some(ended) = self.ended {
            let left = self.deadline.saturating_duration_since(Instant::now());
            if ended.recv_timeout(left) == Err(mpsc::RecvTimeoutError::Timeout) {
                log::warn!("{}: not ended within {QUIT_TIME:?}", self.what);
            }
        }
    }
}

#[derive(Default)]
struct RequestLimit {
    told: HashMap<DeviceName, Instant>,
}

impl RequestLimit {
    fn allows(&mut self, device: &DeviceName, now: Instant) -> bool {
        self.told
            .retain(|_, at| now.saturating_duration_since(*at) < REQUEST_NOTIFICATION_INTERVAL);
        if self.told.contains_key(device)
            || self.told.len() >= MAX_REQUEST_NOTIFICATIONS_PER_INTERVAL
        {
            return false;
        }
        self.told.insert(device.clone(), now);
        true
    }
}

struct KeepAwake {
    blocker: Box<dyn SleepBlocker>,
    is_blocking: bool,
}

impl KeepAwake {
    fn new(blocker: Box<dyn SleepBlocker>) -> Self {
        Self {
            blocker,
            is_blocking: false,
        }
    }

    fn set(&mut self, blocks: bool) {
        if blocks != self.is_blocking {
            self.is_blocking = blocks;
            self.blocker.set_blocked(blocks);
        }
    }
}

impl Drop for KeepAwake {
    fn drop(&mut self) {
        self.set(false);
    }
}

#[derive(Clone)]
struct OpenSessions {
    count: Arc<AtomicUsize>,
    events: EventSink,
}

impl OpenSessions {
    fn new(events: EventSink) -> Self {
        Self {
            count: Arc::default(),
            events,
        }
    }

    fn begin(&self) -> OpenSession {
        self.count.fetch_add(1, Ordering::SeqCst);
        self.tell();
        OpenSession(self.clone())
    }

    fn any(&self) -> bool {
        self.count.load(Ordering::SeqCst) > 0
    }

    fn tell(&self) {
        (self.events)(UserEvent::RemoteHost(RemoteHostEvent::SessionsChanged));
    }
}

struct OpenSession(OpenSessions);

impl Drop for OpenSession {
    fn drop(&mut self) {
        self.0.count.fetch_sub(1, Ordering::SeqCst);
        self.0.tell();
    }
}

fn session_server(token: String) -> ServerConfig {
    let mut allowed_scopes = ScopeSet::empty();
    for scope in [Scope::Read, Scope::Control, Scope::Input, Scope::Attach] {
        allowed_scopes.insert(scope);
    }
    ServerConfig {
        port: 0,
        bind_addr: Ipv4Addr::LOCALHOST.into(),
        token,
        allowed_scopes,
        hello_deadline: ServerConfig::DEFAULT_HELLO_DEADLINE,
        handshake_timeout: ServerConfig::DEFAULT_HANDSHAKE_TIMEOUT,
        max_connections: MAX_SESSION_CONNECTIONS,
    }
}

struct ViewerSessions {
    backends: BackendSource,
    broadcaster: Broadcaster,
    open: OpenSessions,
}

impl Sessions for ViewerSessions {
    fn open(&mut self, _device: &DeviceName) -> io::Result<Session> {
        let token: String = rand::random::<[u8; 32]>()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let session = self.open.begin();
        let server = Server::start(
            session_server(token.clone()),
            Arc::new(self.backends.backend()),
            self.broadcaster.clone(),
        )?;
        Ok(Session {
            port: server.port(),
            token,
            guard: Box::new((server, session)),
        })
    }
}

fn settings(target: &Target) -> Result<Settings, String> {
    let home = dirs::home_dir().ok_or("no home directory")?;
    let data = dirs::data_dir().ok_or("no data directory")?;
    let program = super::noa_bin_path().ok_or("cannot tell the path of this Noa")?;
    // SAFETY: geteuid takes no arguments and always succeeds.
    let user = unsafe { libc::geteuid() };
    Ok(Settings {
        hub: target
            .hub
            .to_string()
            .parse()
            .map_err(|error| format!("remote-hub: {error}"))?,
        name: target
            .name
            .as_str()
            .parse()
            .map_err(|error| format!("remote-name: {error}"))?,
        known_hosts: home.join(".ssh").join("known_hosts"),
        directory: data.join("noa").join("remote"),
        runtime: PathBuf::from(format!("/tmp/noa-remote-{user}")),
        program: program.into(),
    })
}

pub(super) struct RemoteHost {
    launch: Option<Launch>,
    events: EventSink,
    worker: Option<Worker>,
    wanted: Wanted,
    run: u64,
    status: RemoteHostStatus,
    requests: RequestLimit,
    awake: KeepAwake,
    sessions: OpenSessions,
}

impl RemoteHost {
    pub(super) fn new(
        backends: BackendSource,
        broadcaster: Broadcaster,
        events: EventSink,
    ) -> Self {
        let sessions = OpenSessions::new(events.clone());
        let launch: Launch = Box::new({
            let (sessions, events) = (sessions.clone(), events.clone());
            move |run, target| {
                let sessions = ViewerSessions {
                    backends: backends.clone(),
                    broadcaster: broadcaster.clone(),
                    open: sessions.clone(),
                };
                let events = events.clone();
                let host = Host::start(settings(target)?, sessions, move |notice| {
                    events(UserEvent::RemoteHost(RemoteHostEvent::Notice {
                        run,
                        notice,
                    }));
                });
                Ok(Box::new(host))
            }
        });
        Self::with(
            launch,
            Box::new(IdleSleepAssertion::default()),
            sessions,
            events,
        )
    }

    fn with(
        launch: Launch,
        blocker: Box<dyn SleepBlocker>,
        sessions: OpenSessions,
        events: EventSink,
    ) -> Self {
        Self {
            launch: Some(launch),
            events,
            worker: None,
            wanted: Wanted::Off,
            run: 0,
            status: RemoteHostStatus {
                state: HostState::Off,
                viewers: Vec::new(),
            },
            requests: RequestLimit::default(),
            awake: KeepAwake::new(blocker),
            sessions,
        }
    }

    pub(super) fn has_session(&self) -> bool {
        self.sessions.any()
    }

    fn is_running(&self) -> bool {
        matches!(self.wanted, Wanted::Host(_))
    }

    fn follow(&mut self, config: &AppConfig) {
        let wanted = Wanted::by(config);
        if wanted == self.wanted {
            return;
        }
        self.run += 1;
        let state = match &wanted {
            Wanted::Off => HostState::Off,
            Wanted::Incomplete(reason) => HostState::Waiting {
                reason: (*reason).to_owned(),
            },
            Wanted::Host(_) => HostState::Connecting,
        };
        if let Wanted::Host(target) = &wanted {
            if let Some(launch) = self.launch.take() {
                self.worker = Some(Worker::start(launch, self.events.clone()));
            }
            self.order(Order::Start(self.run, target.clone()));
        } else {
            self.order(Order::Stop);
        }
        self.wanted = wanted;
        self.show(RemoteHostStatus {
            state,
            viewers: Vec::new(),
        });
    }

    fn order(&self, order: Order) {
        if let Some(worker) = &self.worker {
            worker.order(order);
        }
    }

    fn wake(&self) {
        self.order(Order::Wake);
    }

    fn hear(&mut self, run: u64, notice: Notice, now: Instant) -> Option<String> {
        let Wanted::Host(Target { name, .. }) = &self.wanted else {
            return None;
        };
        if run != self.run {
            return None;
        }
        let mut status = self.status.clone();
        match notice {
            Notice::Connecting => status.state = HostState::Connecting,
            Notice::Online => status.state = HostState::Online,
            Notice::Waiting { error } => status.state = HostState::Waiting { reason: error },
            Notice::Replaced => {
                status.state = HostState::Waiting {
                    reason: "another Noa with this device's key took the place on the hub".into(),
                };
            }
            Notice::Request { device, .. } => {
                return self.requests.allows(&device, now).then(|| {
                    format!(
                        "{name}: {device} asks to operate this Noa. \
                         Compare the fingerprint in Remote Devices"
                    )
                });
            }
            Notice::ViewerConnected(device) => {
                if !status.viewers.contains(&device) {
                    status.viewers.push(device);
                }
            }
            Notice::ViewerGone(device) => status.viewers.retain(|viewer| *viewer != device),
            Notice::ViewerFailed { device, error } => {
                log::warn!("remote host: {device} cannot connect: {error}");
            }
        }
        self.show(status);
        None
    }

    fn show(&mut self, status: RemoteHostStatus) {
        self.awake.set(!status.viewers.is_empty());
        if status != self.status {
            log::info!("remote host: {status}");
            self.status = status;
        }
    }

    pub(super) fn quit(&mut self) -> Quitting {
        self.awake.set(false);
        let worker = self.worker.take();
        Quitting::new("remote host", worker.map(|worker| worker.ended))
    }
}

impl App {
    pub(super) fn follow_remote_host_settings(&mut self) {
        self.remote_host.follow(&self.config);
        self.watch_system_while_remote_runs();
    }

    pub(super) fn watch_system_while_remote_runs(&mut self) {
        if !self.remote_host.is_running() && !self.remote_viewer.is_running() {
            self.system_watch = None;
        } else if self.system_watch.is_none() {
            let events = self.events.clone();
            self.system_watch = Some(SystemWatch::new(Box::new(move || {
                events(UserEvent::RemoteHost(RemoteHostEvent::SystemWoke));
            })));
        }
    }

    pub(super) fn on_remote_host_event(&mut self, event: RemoteHostEvent) {
        match event {
            RemoteHostEvent::Notice { run, notice } => {
                if let Some(body) = self.remote_host.hear(run, notice, Instant::now()) {
                    crate::notification::post_notification(None, &body);
                }
            }
            RemoteHostEvent::SessionsChanged => {}
            RemoteHostEvent::SystemWoke => {
                self.remote_host.wake();
                self.remote_viewer.wake();
            }
        }
    }
}
