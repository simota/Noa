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
use noa_remote::trust::{Fingerprint, PendingDevice, Role, TrustStore};
use parking_lot::{Condvar, Mutex};

use super::ipc::BackendSource;
use super::{App, AppConfig, ViewerDevice};
use crate::events::{RemoteHostEvent, UserEvent};
use crate::ipc_bridge::EventSink;
pub(super) use system::SystemWatch;
use system::{IdleSleepAssertion, SleepBlocker};

const MAX_SESSION_CONNECTIONS: usize = 256;
const REQUEST_NOTIFICATION_INTERVAL: Duration = Duration::from_secs(10 * 60);
const MAX_REQUEST_NOTIFICATIONS_PER_INTERVAL: usize = 32;
const MAX_HELD_REQUESTS: usize = 32;
const UNREADABLE_STORE_RETRY: Duration = Duration::from_secs(5);
const QUIT_TIME: Duration = Duration::from_secs(2);
const SNAPSHOT_TIME: Duration = Duration::from_secs(5);
const CLIENT_SNAPSHOT_TIME: Duration = Duration::from_secs(2);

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
    held: Vec<(DeviceName, Fingerprint)>,
    release_at: Option<Instant>,
}

impl RequestLimit {
    fn allows(&mut self, device: &DeviceName, fingerprint: &Fingerprint, now: Instant) -> bool {
        self.told
            .retain(|_, at| now.saturating_duration_since(*at) < REQUEST_NOTIFICATION_INTERVAL);
        if self.told.contains_key(device) {
            return false;
        }
        self.held.retain(|(held, _)| held != device);
        if self.told.len() >= MAX_REQUEST_NOTIFICATIONS_PER_INTERVAL {
            if self.held.is_empty() {
                let oldest = self.told.values().min();
                self.release_at = oldest.map(|told| *told + REQUEST_NOTIFICATION_INTERVAL);
            }
            if self.held.len() >= MAX_HELD_REQUESTS {
                self.held.remove(0);
            }
            self.held.push((device.clone(), fingerprint.clone()));
            return false;
        }
        self.told.insert(device.clone(), now);
        true
    }

    fn next_release(&self) -> Option<Instant> {
        self.release_at.filter(|_| !self.held.is_empty())
    }

    fn release(&mut self, pending: &[PendingDevice], now: Instant) -> Vec<DeviceName> {
        std::mem::take(&mut self.held)
            .into_iter()
            .filter(|(device, fingerprint)| {
                pending.iter().any(|request| {
                    request.role == Role::Viewer
                        && request.name == *device
                        && request.key.fingerprint() == *fingerprint
                })
            })
            .filter(|(device, fingerprint)| self.allows(device, fingerprint, now))
            .map(|(device, _)| device)
            .collect()
    }
}

fn request_notification(name: &RemoteName, device: &DeviceName) -> String {
    format!("{name}: {device} asks to operate this Noa. Compare the fingerprint in Remote Devices")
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

#[derive(Default)]
pub(super) struct Snapshots {
    counts: Mutex<SnapshotCounts>,
    changed: Condvar,
}

#[derive(Default)]
struct SnapshotCounts {
    asked: u64,
    published: u64,
    is_closed: bool,
}

impl Snapshots {
    fn ask(&self) -> u64 {
        let mut counts = self.counts.lock();
        counts.asked += 1;
        counts.asked
    }

    pub(super) fn publish(&self, snapshot: impl FnOnce()) {
        let asked = {
            let counts = self.counts.lock();
            if counts.asked == counts.published {
                return;
            }
            counts.asked
        };
        snapshot();
        self.counts.lock().published = asked;
        self.changed.notify_all();
    }

    fn close(&self) {
        self.counts.lock().is_closed = true;
        self.changed.notify_all();
    }

    fn wait_for(&self, asked: u64, at_most: Duration) -> io::Result<()> {
        let deadline = Instant::now() + at_most;
        let mut counts = self.counts.lock();
        while counts.published < asked {
            if counts.is_closed {
                return Err(io::Error::other("this Noa is quitting"));
            }
            if self.changed.wait_until(&mut counts, deadline).timed_out()
                && counts.published < asked
            {
                return Err(io::Error::other("this Noa did not list its panes in time"));
            }
        }
        Ok(())
    }
}

#[derive(Clone)]
pub(crate) struct OpenSessions {
    count: Arc<AtomicUsize>,
    pub(super) snapshots: Arc<Snapshots>,
    events: EventSink,
}

impl OpenSessions {
    pub(crate) fn new(events: EventSink) -> Self {
        Self {
            count: Arc::default(),
            snapshots: Arc::default(),
            events,
        }
    }

    fn begin(&self) -> io::Result<OpenSession> {
        let (session, asked) = self.announce();
        self.snapshots.wait_for(asked, SNAPSHOT_TIME)?;
        Ok(session)
    }

    pub(crate) fn join(&self) -> OpenSession {
        let (session, asked) = self.announce();
        if let Err(err) = self.snapshots.wait_for(asked, CLIENT_SNAPSHOT_TIME) {
            log::warn!("noa-ipc: a client starts without a window listing: {err}");
        }
        session
    }

    fn announce(&self) -> (OpenSession, u64) {
        self.count.fetch_add(1, Ordering::SeqCst);
        let session = OpenSession(self.clone());
        let asked = self.snapshots.ask();
        self.tell();
        (session, asked)
    }

    pub(super) fn any(&self) -> bool {
        self.count.load(Ordering::SeqCst) > 0
    }

    fn tell(&self) {
        (self.events)(UserEvent::RemoteHost(RemoteHostEvent::SessionsChanged));
    }
}

pub(crate) struct OpenSession(OpenSessions);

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

pub(super) struct ViewerSessions {
    pub(super) backends: BackendSource,
    pub(super) broadcaster: Broadcaster,
    pub(super) open: OpenSessions,
}

impl Sessions for ViewerSessions {
    fn open(&mut self, device: &DeviceName) -> io::Result<Session> {
        let token: String = rand::random::<[u8; 32]>()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let session = self.open.begin()?;
        let alive = Arc::new(());
        let viewer = ViewerDevice::new(device.clone(), &alive);
        let server = Server::start_for_client(
            device.to_string(),
            session_server(token.clone()),
            Arc::new(self.backends.backend_of(Some(viewer))),
            self.broadcaster.clone(),
        )?;
        Ok(Session {
            port: server.port(),
            token,
            guard: Box::new((server, alive, session)),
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
        home,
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

    pub(super) fn state(&self) -> &HostState {
        &self.status.state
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
            Notice::Request {
                device,
                fingerprint,
                ..
            } => {
                return self
                    .requests
                    .allows(&device, &fingerprint, now)
                    .then(|| request_notification(name, &device));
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

    fn next_held_request(&self) -> Option<Instant> {
        self.requests.next_release()
    }

    fn tell_held_requests(&mut self, store: &TrustStore, now: Instant) -> Vec<String> {
        if self.next_held_request().is_none_or(|due| now < due) {
            return Vec::new();
        }
        match store.list() {
            Ok(listing) => self.release_held_requests(&listing.pending, now),
            Err(error) => {
                log::debug!("remote host: held requests wait for the approvals: {error}");
                self.requests.release_at = Some(now + UNREADABLE_STORE_RETRY);
                Vec::new()
            }
        }
    }

    fn release_held_requests(&mut self, pending: &[PendingDevice], now: Instant) -> Vec<String> {
        let Wanted::Host(Target { name, .. }) = &self.wanted else {
            self.requests.held.clear();
            return Vec::new();
        };
        let released = self.requests.release(pending, now);
        released
            .iter()
            .map(|device| request_notification(name, device))
            .collect()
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
        self.sessions.snapshots.close();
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
        self.refresh_remote_devices();
    }

    pub(super) fn on_remote_host_event(&mut self, event: RemoteHostEvent) {
        match event {
            RemoteHostEvent::Notice { run, notice } => {
                if let Some(body) = self.remote_host.hear(run, notice, Instant::now()) {
                    crate::notification::post_notification(None, &body);
                }
                self.refresh_remote_devices();
            }
            RemoteHostEvent::SessionsChanged => {
                self.on_viewer_sessions_changed();
                let snapshots = Arc::clone(&self.remote_host.sessions.snapshots);
                snapshots.publish(|| {
                    self.publish_ipc_snapshots();
                });
                let clients = Arc::clone(&self.ipc_backends.clients.snapshots);
                clients.publish(|| {
                    self.sync_remote_layout();
                });
            }
            RemoteHostEvent::SystemWoke => {
                self.remote_host.wake();
                self.remote_viewer.wake();
            }
        }
    }

    pub(super) fn tick_held_remote_requests(&mut self) -> Option<Instant> {
        self.remote_host.next_held_request()?;
        let store = TrustStore::new(noa_config::remote_dir()?);
        for body in self.remote_host.tell_held_requests(&store, Instant::now()) {
            crate::notification::post_notification(None, &body);
        }
        self.remote_host.next_held_request()
    }
}
