mod held;
mod menu;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::convert::Infallible;
use std::num::NonZeroU16;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use noa_config::RemoteHub;
use noa_remote::device::DeviceName;
use noa_remote::trust::{Fingerprint, Role, TrustStore};
use noa_remote::viewer::{
    ConnectError, Device, Link, Notice, Reason, Settings, Trust, Viewer, ViewerHandle,
    default_runtime_directory,
};
use parking_lot::Mutex;

use super::remote_host::Quitting;
use super::{App, AppConfig};
use crate::events::{RemoteViewerEvent, UserEvent};
use crate::ipc_bridge::EventSink;
use crate::link_open::{LoopbackUrl, open_uri_blocking};
use crate::remote_attach::{DeviceLink, LinkAccess, LinkWake, PanesHere, RemoteToken};
use held::HeldLinks;
pub(super) use menu::{Approval, DeviceChoice, DeviceMenu, UnconnectedPane};

const KEEP_UNUSED_LINK: Duration = Duration::from_secs(60);

#[derive(Clone)]
enum LinkNow {
    Down(Reason),
    Up(LinkAccess),
}

impl From<Link> for LinkNow {
    fn from(link: Link) -> Self {
        match link {
            Link::Down(reason) => Self::Down(reason),
            Link::Up(connected) => match RemoteToken::new(connected.token.reveal().to_owned()) {
                Ok(token) => Self::Up(LinkAccess {
                    socket: connected.socket,
                    token,
                }),
                Err(_) => Self::Down(Reason::NotUnderstood),
            },
        }
    }
}

fn reason_of(error: ConnectError) -> Reason {
    match error {
        ConnectError::NotTrusted(_) => Reason::NotTrusted,
        ConnectError::KeyChanged(_) => Reason::KeyChanged,
        ConnectError::NotListed(_) | ConnectError::TooMany | ConnectError::Trust(_) => {
            Reason::ThisDevice(error.to_string())
        }
    }
}

fn sentence(reason: &Reason) -> String {
    match reason {
        Reason::WaitingForApproval => "waiting for approval on that machine".to_owned(),
        Reason::ThisDevice(text) => first_line(text),
        _ => reason.to_string(),
    }
}

pub(super) fn first_line(text: &str) -> String {
    let line = text.lines().next().unwrap_or_default();
    line.chars().filter(|char| !char.is_control()).collect()
}

type Forwarding = Box<dyn FnOnce() -> Result<u16, Reason> + Send>;
type OpenUri = Arc<dyn Fn(&str) + Send + Sync>;

fn link_failed(device: &DeviceName, url: &LoopbackUrl, reason: &Reason) -> UserEvent {
    UserEvent::RemoteViewer(RemoteViewerEvent::LinkFailed(format!(
        "Port {} of {device} could not be opened: {}",
        url.port(),
        sentence(reason)
    )))
}

trait Viewing: Send {
    fn devices(&self) -> Result<Vec<Device>, String>;
    fn connect(&self, name: &DeviceName) -> Result<(), Reason>;
    fn disconnect(&self, name: &DeviceName);
    fn link(&self, name: &DeviceName) -> LinkNow;
    fn forward(&self, name: &DeviceName, port: NonZeroU16) -> Forwarding;
    fn wake(&self);
    fn trust_store(&self) -> &TrustStore;
}

struct HubViewer {
    handle: ViewerHandle,
    store: TrustStore,
}

impl Viewing for HubViewer {
    fn devices(&self) -> Result<Vec<Device>, String> {
        self.handle.devices().map_err(|error| error.to_string())
    }

    fn connect(&self, name: &DeviceName) -> Result<(), Reason> {
        self.handle.connect(name).map_err(reason_of)
    }

    fn disconnect(&self, name: &DeviceName) {
        self.handle.disconnect(name);
    }

    fn link(&self, name: &DeviceName) -> LinkNow {
        self.handle.link(name).into()
    }

    fn forward(&self, name: &DeviceName, port: NonZeroU16) -> Forwarding {
        let forwarding = self.handle.forward(name, port);
        Box::new(move || forwarding.wait())
    }

    fn wake(&self) {
        self.handle.wake();
    }

    fn trust_store(&self) -> &TrustStore {
        &self.store
    }
}

type Notices = Box<dyn FnMut(Notice) + Send>;
type Launch = Box<dyn Fn(&RemoteHub, Notices) -> Result<Box<dyn Viewing>, String> + Send>;

fn launch_viewer(hub: &RemoteHub, notices: Notices) -> Result<Box<dyn Viewing>, String> {
    let home = dirs::home_dir().ok_or("no home directory")?;
    let directory = noa_config::remote_dir().ok_or("no data directory")?;
    let settings = Settings {
        hub: hub
            .to_string()
            .parse()
            .map_err(|error| format!("remote-hub: {error}"))?,
        known_hosts: home.join(".ssh").join("known_hosts"),
        directory,
        runtime_directory: default_runtime_directory(),
    };
    Ok(start_viewer(settings, notices))
}

fn start_viewer(settings: Settings, notices: Notices) -> Box<dyn Viewing> {
    Box::new(HubViewer {
        store: TrustStore::new(settings.directory.clone()),
        handle: Viewer::start(settings, notices),
    })
}

struct LinkState {
    now: LinkNow,
    wakes: Vec<LinkWake>,
}

struct SharedLink(Mutex<LinkState>);

impl SharedLink {
    fn new() -> Self {
        Self(Mutex::new(LinkState {
            now: LinkNow::Down(Reason::Connecting),
            wakes: Vec::new(),
        }))
    }

    fn set(&self, now: LinkNow) {
        let mut state = self.0.lock();
        state.now = now;
        let LinkState { now, wakes } = &mut *state;
        let access = match now {
            LinkNow::Up(access) => Some(&*access),
            LinkNow::Down(_) => None,
        };
        wakes.retain(|wake| wake(access).is_continue());
    }

    fn reason_if_down(&self) -> Option<Reason> {
        match &self.0.lock().now {
            LinkNow::Down(reason) => Some(reason.clone()),
            LinkNow::Up(_) => None,
        }
    }
}

pub(super) struct DeviceLease {
    name: DeviceName,
    link: Arc<SharedLink>,
    orders: Sender<Order>,
    panes_here: PanesHere,
}

impl DeviceLease {
    pub(super) fn name(&self) -> &DeviceName {
        &self.name
    }

    pub(super) fn problem(&self) -> Option<String> {
        self.link.reason_if_down().as_ref().map(sentence)
    }
}

impl DeviceLink for DeviceLease {
    fn access_if_up(&self) -> Option<LinkAccess> {
        match &self.link.0.lock().now {
            LinkNow::Up(access) => Some(access.clone()),
            LinkNow::Down(_) => None,
        }
    }

    fn wake_on_change(&self, wake: LinkWake) {
        self.link.0.lock().wakes.push(wake);
    }

    fn panes_here(&self) -> &PanesHere {
        &self.panes_here
    }
}

impl Drop for DeviceLease {
    fn drop(&mut self) {
        let _ = self.orders.send(Order::Release(self.name.clone()));
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ListedDevice {
    device: Device,
    waits_there: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DeviceList(Result<Vec<ListedDevice>, String>);

impl DeviceList {
    fn empty() -> Self {
        Self(Ok(Vec::new()))
    }
}

enum Order {
    Start(RemoteHub),
    Stop,
    Wake,
    List,
    Hear(Notice),
    Approve(DeviceName, Fingerprint),
    Hold(DeviceName, Arc<SharedLink>),
    Release(DeviceName),
    OpenLink(DeviceName, LoopbackUrl),
    Quit,
}

struct Worker {
    launch: Launch,
    events: EventSink,
    open_uri: OpenUri,
    orders: Sender<Order>,
    list: Arc<Mutex<DeviceList>>,
    keep_unused: Duration,
    held: HeldLinks,
    viewing: Result<Box<dyn Viewing>, Reason>,
}

impl Worker {
    fn run(mut self, orders: &Receiver<Order>) {
        loop {
            self.let_go_of_unused_links(Instant::now());
            let order = match self.held.next_end() {
                Some(end) => orders.recv_timeout(end.saturating_duration_since(Instant::now())),
                None => orders.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            match order {
                Ok(Order::Quit) | Err(RecvTimeoutError::Disconnected) => return,
                Ok(order) => self.follow(order),
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }

    fn follow(&mut self, order: Order) {
        match order {
            Order::Start(hub) => {
                self.stop(Reason::Connecting);
                let orders = self.orders.clone();
                let notices = Box::new(move |notice| {
                    let _ = orders.send(Order::Hear(notice));
                });
                self.viewing = (self.launch)(&hub, notices).map_err(Reason::ThisDevice);
                self.connect_held();
                self.publish();
            }
            Order::Stop => {
                self.stop(Reason::NotConnected);
                self.show(DeviceList::empty());
            }
            Order::Wake => {
                if let Ok(viewing) = &self.viewing {
                    viewing.wake();
                }
            }
            Order::List => self.publish(),
            Order::Hear(Notice::DevicesChanged) => {
                self.connect_held();
                self.publish();
            }
            Order::Hear(Notice::LinkChanged(name)) => {
                if let Ok(viewing) = &self.viewing {
                    self.held.set_connected(&name, || viewing.link(&name));
                }
                self.publish();
            }
            Order::Approve(name, fingerprint) => {
                if let Err(error) = self.approve(&name, &fingerprint) {
                    self.tell(RemoteViewerEvent::ApprovalFailed(first_line(&error)));
                }
                self.connect_held();
                self.publish();
            }
            Order::Hold(name, link) => {
                self.held.hold(name, link);
                self.connect_held();
                self.publish();
            }
            Order::Release(name) => {
                let end = Instant::now() + self.keep_unused;
                self.held.release(&name, end);
            }
            Order::OpenLink(name, url) => self.open_link(name, url),
            Order::Quit => {}
        }
    }

    fn stop(&mut self, reason: Reason) {
        self.held.set_all(&LinkNow::Down(reason.clone()));
        self.viewing = Err(reason);
    }

    fn connect_held(&mut self) {
        match &self.viewing {
            Ok(viewing) => self.held.connect(|name| {
                viewing.connect(name)?;
                Ok(viewing.link(name))
            }),
            Err(reason) => self.held.set_all(&LinkNow::Down(reason.clone())),
        }
    }

    fn let_go_of_unused_links(&mut self, now: Instant) {
        let ended = self.held.take_ended(now);
        if let (Ok(viewing), false) = (&self.viewing, ended.is_empty()) {
            for name in &ended {
                viewing.disconnect(name);
            }
            self.connect_held();
        }
    }

    fn open_link(&self, name: DeviceName, url: LoopbackUrl) {
        let events = self.events.clone();
        match &self.viewing {
            Ok(viewing) => {
                let forwarding = viewing.forward(&name, url.port());
                let open_uri = Arc::clone(&self.open_uri);
                std::thread::spawn(move || match forwarding() {
                    Ok(local_port) => open_uri(&url.through(local_port)),
                    Err(reason) => {
                        events(link_failed(&name, &url, &reason));
                    }
                });
            }
            Err(reason) => {
                events(link_failed(&name, &url, reason));
            }
        }
    }

    fn approve(&self, name: &DeviceName, fingerprint: &Fingerprint) -> Result<(), String> {
        let viewing = self.viewing.as_ref().map_err(sentence)?;
        let is_approved = viewing.devices()?.into_iter().any(|device| {
            device.trust == Trust::Trusted
                && device.name == *name
                && device.fingerprint == *fingerprint
        });
        if is_approved {
            return Ok(());
        }
        if let Err(Reason::ThisDevice(error)) = viewing.connect(name) {
            return Err(error);
        }
        viewing
            .trust_store()
            .approve(Role::Host, name, fingerprint)
            .map_err(|error| error.to_string())
    }

    fn publish(&self) {
        let viewing = match &self.viewing {
            Ok(viewing) => viewing,
            Err(Reason::ThisDevice(error)) => {
                return self.show(DeviceList(Err(first_line(error))));
            }
            Err(_) => return self.show(DeviceList::empty()),
        };
        self.show(DeviceList(match viewing.devices() {
            Ok(devices) => Ok(devices
                .into_iter()
                .map(|device| ListedDevice {
                    waits_there: matches!(
                        viewing.link(&device.name),
                        LinkNow::Down(Reason::WaitingForApproval)
                    ),
                    device,
                })
                .collect()),
            Err(error) => Err(first_line(&error)),
        }));
    }

    fn show(&self, list: DeviceList) {
        *self.list.lock() = list;
        self.tell(RemoteViewerEvent::Changed);
    }

    fn tell(&self, event: RemoteViewerEvent) {
        (self.events)(UserEvent::RemoteViewer(event));
    }
}

struct Running {
    orders: Sender<Order>,
    ended: Receiver<Infallible>,
}

pub(super) struct RemoteViewer {
    launch: Option<Launch>,
    events: EventSink,
    open_uri: OpenUri,
    keep_unused: Duration,
    hub: Option<RemoteHub>,
    running: Option<Running>,
    list: Arc<Mutex<DeviceList>>,
    leases: HashMap<DeviceName, Weak<DeviceLease>>,
}

impl RemoteViewer {
    pub(super) fn new(events: EventSink) -> Self {
        Self::with(Box::new(launch_viewer), KEEP_UNUSED_LINK, events)
    }

    pub(super) fn of(
        hub: RemoteHub,
        settings: impl Fn() -> Settings + Send + 'static,
        events: EventSink,
    ) -> Self {
        let launch = move |_: &RemoteHub, notices| Ok(start_viewer(settings(), notices));
        let mut viewer = Self::with(Box::new(launch), KEEP_UNUSED_LINK, events);
        viewer.hub = Some(hub);
        viewer
    }

    fn with(launch: Launch, keep_unused: Duration, events: EventSink) -> Self {
        Self {
            launch: Some(launch),
            events,
            open_uri: Arc::new(open_uri_blocking),
            keep_unused,
            hub: None,
            running: None,
            list: Arc::new(Mutex::new(DeviceList::empty())),
            leases: HashMap::new(),
        }
    }

    pub(super) fn is_configured(&self) -> bool {
        self.hub.is_some()
    }

    pub(super) fn is_running(&self) -> bool {
        self.is_configured() && self.running.is_some()
    }

    fn follow(&mut self, config: &AppConfig) {
        let hub = config
            .remote_name
            .as_ref()
            .and(config.remote_hub.as_ref())
            .cloned();
        if hub == self.hub {
            return;
        }
        self.order(match &hub {
            Some(hub) => Order::Start(hub.clone()),
            None => Order::Stop,
        });
        self.hub = hub;
    }

    fn begin(&mut self) {
        let (Some(hub), None) = (&self.hub, &self.running) else {
            return;
        };
        let Some(launch) = self.launch.take() else {
            return;
        };
        let (orders, received) = mpsc::channel();
        let (ends, ended) = mpsc::channel();
        let worker = Worker {
            launch,
            events: self.events.clone(),
            open_uri: Arc::clone(&self.open_uri),
            orders: orders.clone(),
            list: Arc::clone(&self.list),
            keep_unused: self.keep_unused,
            held: HeldLinks::default(),
            viewing: Err(Reason::Connecting),
        };
        std::thread::spawn(move || {
            let _ends = ends;
            worker.run(&received);
        });
        let _ = orders.send(Order::Start(hub.clone()));
        self.running = Some(Running { orders, ended });
    }

    fn order(&self, order: Order) {
        if let Some(running) = &self.running {
            let _ = running.orders.send(order);
        }
    }

    fn list(&mut self) -> DeviceList {
        self.begin();
        self.order(Order::List);
        self.known_list()
    }

    pub(super) fn known_list(&self) -> DeviceList {
        self.list.lock().clone()
    }

    pub(super) fn lease(&mut self, name: &DeviceName) -> Option<Arc<DeviceLease>> {
        if !self.is_configured() {
            return None;
        }
        self.begin();
        if let Some(lease) = self.leases.get(name).and_then(Weak::upgrade) {
            return Some(lease);
        }
        let orders = self.running.as_ref()?.orders.clone();
        let link = Arc::new(SharedLink::new());
        let _ = orders.send(Order::Hold(name.clone(), Arc::clone(&link)));
        let lease = Arc::new(DeviceLease {
            name: name.clone(),
            link,
            orders,
            panes_here: PanesHere::default(),
        });
        self.leases.retain(|_, lease| lease.strong_count() > 0);
        self.leases.insert(name.clone(), Arc::downgrade(&lease));
        Some(lease)
    }

    pub(super) fn problem(&self, name: &DeviceName) -> Option<String> {
        self.leases.get(name)?.upgrade()?.problem()
    }

    pub(super) fn access(&self, name: &DeviceName) -> Result<LinkAccess, String> {
        let lease = self.leases.get(name).and_then(Weak::upgrade);
        let lease = lease.ok_or_else(|| sentence(&Reason::NotConnected))?;
        let link = lease.link.0.lock();
        match &link.now {
            LinkNow::Up(access) => Ok(access.clone()),
            LinkNow::Down(reason) => Err(sentence(reason)),
        }
    }

    pub(super) fn approve(&self, name: DeviceName, fingerprint: Fingerprint) {
        self.order(Order::Approve(name, fingerprint));
    }

    pub(super) fn open_link(&self, device: DeviceName, url: LoopbackUrl) {
        if self.running.is_some() {
            self.order(Order::OpenLink(device, url));
        } else {
            (self.events)(link_failed(&device, &url, &Reason::NotConnected));
        }
    }

    pub(super) fn wake(&self) {
        self.order(Order::Wake);
    }

    pub(super) fn quit(&mut self) -> Quitting {
        self.order(Order::Quit);
        let running = self.running.take();
        Quitting::new("remote viewer", running.map(|running| running.ended))
    }
}

impl Drop for RemoteViewer {
    fn drop(&mut self) {
        self.order(Order::Quit);
    }
}

impl App {
    pub(super) fn follow_remote_viewer_settings(&mut self) {
        self.remote_viewer.follow(&self.config);
        self.watch_system_while_remote_runs();
    }

    pub(super) fn list_devices(&mut self) -> DeviceList {
        let list = self.remote_viewer.list();
        self.watch_system_while_remote_runs();
        list
    }

    pub(super) fn lease_device(&mut self, name: &DeviceName) -> Option<Arc<DeviceLease>> {
        let lease = self.remote_viewer.lease(name);
        self.watch_system_while_remote_runs();
        lease
    }
}
