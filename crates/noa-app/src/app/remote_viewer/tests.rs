use std::io::{BufRead, BufReader, Read};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::sync::atomic::{AtomicU32, Ordering};

use noa_config::RemoteName;
use noa_remote::device::PublicKey;
use noa_render::{CommandPaletteSnapshot, PaletteRow};

use super::*;
use crate::link_open::{LinkTarget, uri_target};
use crate::split_tree::PaneId;
use serde_json::{Value, json};

const DEADLINE: Duration = Duration::from_secs(120);
const SILENT: &str = "/silent";
const NEVER: Duration = Duration::from_secs(24 * 60 * 60);

fn until(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + DEADLINE;
    while !ready() {
        assert!(Instant::now() < deadline, "{what} took over {DEADLINE:?}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = format!("noa-viewer-{}-{number}", std::process::id());
        let path = std::env::temp_dir().join(name);
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn name(name: &str) -> DeviceName {
    name.parse().unwrap()
}

fn key(last: char) -> PublicKey {
    format!(
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI{}{last}",
        "A".repeat(42)
    )
    .parse()
    .unwrap()
}

fn access(socket: &str) -> LinkAccess {
    LinkAccess {
        socket: socket.into(),
        token: RemoteToken::new("token".to_owned()).unwrap(),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Did {
    Start(String),
    Connect(String),
    Disconnect(String),
    Forward(String, u16),
    Wake,
    End,
}

struct Hub {
    listed: Vec<(DeviceName, char, bool)>,
    links: HashMap<DeviceName, LinkNow>,
    forwards: HashMap<u16, Receiver<Result<u16, Reason>>>,
    slots: usize,
    notices: Option<Notices>,
}

#[derive(Clone)]
struct FakeViewer {
    hub: Arc<Mutex<Hub>>,
    store: Arc<TrustStore>,
    did: Sender<Did>,
}

impl FakeViewer {
    fn devices(&self) -> Vec<Device> {
        let approved = self.store.list().unwrap().hosts;
        let hub = self.hub.lock();
        let device = |(name, last, online): &(DeviceName, char, bool)| Device {
            name: name.clone(),
            fingerprint: key(*last).fingerprint(),
            online: *online,
            trust: match approved.iter().find(|host| host.name == *name) {
                Some(host) if host.key == key(*last) => Trust::Trusted,
                Some(_) => Trust::KeyChanged,
                None => Trust::Unknown,
            },
        };
        hub.listed.iter().map(device).collect()
    }
}

struct Started(FakeViewer);

impl Viewing for Started {
    fn devices(&self) -> Result<Vec<Device>, String> {
        Ok(self.0.devices())
    }

    fn connect(&self, name: &DeviceName) -> Result<(), Reason> {
        let device = self.0.devices().into_iter().find(|it| it.name == *name);
        let Some(device) = device else {
            return Err(Reason::ThisDevice(format!("the hub does not list {name}")));
        };
        if device.trust != Trust::Trusted {
            let listed = self.0.hub.lock().listed.clone();
            let (_, last, _) = listed.iter().find(|it| it.0 == *name).unwrap();
            let request = self.0.store.request(Role::Host, name, &key(*last));
            let _ = request.unwrap();
            return Err(Reason::NotTrusted);
        }
        let mut hub = self.0.hub.lock();
        if !hub.links.contains_key(name) && hub.links.len() >= hub.slots {
            return Err(reason_of(ConnectError::TooMany));
        }
        self.0.did.send(Did::Connect(name.to_string())).unwrap();
        let links = &mut hub.links;
        links
            .entry(name.clone())
            .or_insert(LinkNow::Down(Reason::Connecting));
        Ok(())
    }

    fn disconnect(&self, name: &DeviceName) {
        self.0.hub.lock().links.remove(name);
        self.0.did.send(Did::Disconnect(name.to_string())).unwrap();
    }

    fn link(&self, name: &DeviceName) -> LinkNow {
        let hub = self.0.hub.lock();
        let link = hub.links.get(name).cloned();
        link.unwrap_or(LinkNow::Down(Reason::NotConnected))
    }

    fn forward(&self, name: &DeviceName, port: NonZeroU16) -> Forwarding {
        let did = Did::Forward(name.to_string(), port.get());
        self.0.did.send(did).unwrap();
        let answer = self.0.hub.lock().forwards.remove(&port.get()).unwrap();
        Box::new(move || answer.recv().unwrap())
    }

    fn host_noa(&self, name: &DeviceName) -> Option<HostNoa> {
        match self.link(name) {
            LinkNow::Up(access) => Some(HostNoa {
                token: format!("secret of {}", access.socket.display()),
                socket: access.socket,
            }),
            LinkNow::Down(_) => None,
        }
    }

    fn bridge(&self, name: &DeviceName, directory: &Path) -> Result<Carrying, Reason> {
        if let LinkNow::Down(reason) = self.link(name) {
            return Err(reason);
        }
        let first = format!("{name}:{}\n", directory.display());
        let is_silent = directory == Path::new(SILENT);
        Ok(Box::new(move |mut here| {
            if is_silent {
                return Err(Reason::Lost);
            }
            here.write_all(first.as_bytes()).unwrap();
            let _ = std::io::copy(&mut &*here, &mut here);
            Ok(())
        }))
    }

    fn wake(&self) {
        self.0.did.send(Did::Wake).unwrap();
    }

    fn trust_store(&self) -> &TrustStore {
        &self.0.store
    }
}

impl Drop for Started {
    fn drop(&mut self) {
        self.0.hub.lock().links.clear();
        let _ = self.0.did.send(Did::End);
    }
}

struct World {
    viewer: RemoteViewer,
    fake: FakeViewer,
    did: Receiver<Did>,
    events: Receiver<RemoteViewerEvent>,
    opened: Receiver<String>,
    failures: Receiver<String>,
    directory: TempDir,
}

impl World {
    fn new(keep_unused: Duration) -> Self {
        let directory = TempDir::new();
        let (did_sender, did) = mpsc::channel();
        let fake = FakeViewer {
            hub: Arc::new(Mutex::new(Hub {
                listed: Vec::new(),
                links: HashMap::new(),
                forwards: HashMap::new(),
                slots: noa_remote::viewer::MAX_CONNECTED,
                notices: None,
            })),
            store: Arc::new(TrustStore::new(&directory.0)),
            did: did_sender,
        };
        let launch: Launch = Box::new({
            let fake = fake.clone();
            move |hub, notices| {
                fake.did.send(Did::Start(hub.to_string())).unwrap();
                fake.hub.lock().notices = Some(notices);
                Ok(Box::new(Started(fake.clone())))
            }
        });
        let (told, events) = mpsc::channel();
        let (fails, failures) = mpsc::channel();
        let told = Mutex::new((told, fails));
        let events_sink: EventSink = Arc::new(move |event| match event {
            UserEvent::RemoteViewer(event) => told.lock().0.send(event).is_ok(),
            UserEvent::HelperProgramFailed(message) => told.lock().1.send(message).is_ok(),
            other => panic!("{other:?}"),
        });
        let mut viewer = RemoteViewer::with(launch, keep_unused, events_sink);
        let (opens, opened) = mpsc::channel();
        let opens = Mutex::new(opens);
        viewer.open_uri = Arc::new(move |uri| opens.lock().send(uri.to_owned()).unwrap());
        viewer.runtime_directory = directory.0.join("r");
        viewer.home = Some(directory.0.clone());
        let web_preview = directory.0.join("web-preview");
        viewer.find_web_preview = Arc::new(move || {
            let is_there = web_preview.exists();
            is_there
                .then(|| web_preview.clone())
                .ok_or_else(|| "not installed".to_owned())
        });
        viewer.follow(&config(Some("noa@hub.example"), Some("office")));
        Self {
            viewer,
            fake,
            did,
            events,
            opened,
            failures,
            directory,
        }
    }

    fn with_home_approved(keep_unused: Duration) -> Self {
        let world = Self::new(keep_unused);
        world.approve("home", 'B');
        world.lists(&[("home", 'B', true)]);
        world
    }

    fn approve(&self, device: &str, last: char) {
        let store = &self.fake.store;
        let (name, key) = (name(device), key(last));
        let _ = store.request(Role::Host, &name, &key).unwrap();
        store
            .approve(Role::Host, &name, &key.fingerprint())
            .unwrap();
    }

    fn tells(&self, notice: Notice) {
        let mut hub = self.fake.hub.lock();
        if let Some(notices) = &mut hub.notices {
            notices(notice);
        }
    }

    fn lists(&self, devices: &[(&str, char, bool)]) {
        let devices = devices.iter();
        self.fake.hub.lock().listed = devices
            .map(|(device, last, online)| (name(device), *last, *online))
            .collect();
        self.tells(Notice::DevicesChanged);
    }

    fn links(&self, device: &str, link: LinkNow) {
        self.fake.hub.lock().links.insert(name(device), link);
        self.tells(Notice::LinkChanged(name(device)));
    }

    fn does(&self, expected: &[Did]) {
        for expected in expected {
            assert_eq!(self.did.recv_timeout(DEADLINE).as_ref(), Ok(expected));
        }
    }

    fn menu(&mut self) -> DeviceMenu {
        DeviceMenu::new(&self.viewer.list(), None)
    }

    fn shows(&mut self, expected: &[(&str, &str, bool)]) {
        until(&format!("showing {expected:?}"), || {
            rows(&self.menu().snapshot()) == expected
        });
    }

    fn failure(&self) -> String {
        loop {
            let event = self.events.recv_timeout(DEADLINE).unwrap();
            if let RemoteViewerEvent::ApprovalFailed(error) = event {
                return error;
            }
        }
    }

    fn forwards(&self, port: u16) -> Sender<Result<u16, Reason>> {
        let (answer, answered) = mpsc::channel();
        self.fake.hub.lock().forwards.insert(port, answered);
        answer
    }

    fn clicks(&self, uri: &str) {
        match uri_target(uri, Some(name("home"))) {
            LinkTarget::OnDevice(device, url) => self.viewer.open_link(device, url),
            other => panic!("{other:?}"),
        }
    }

    fn link_events(&self, count: usize) -> Vec<RemoteViewerEvent> {
        let next = || loop {
            match self.events.recv_timeout(DEADLINE).unwrap() {
                RemoteViewerEvent::Changed => {}
                event => return event,
            }
        };
        std::iter::repeat_with(next).take(count).collect()
    }

    fn installs_a_web_preview(&self, script: &str) {
        let root = &self.directory.0;
        std::fs::write(root.join("source"), format!("#!/bin/sh\n{script}")).unwrap();
        // execve(2), ETXTBSY: this process may not write a program that it runs.
        let mut install = std::process::Command::new("install");
        install.args(["-m", "755", "source", "web-preview"]);
        assert!(install.current_dir(root).status().unwrap().success());
    }

    fn places(&self) -> Vec<PathBuf> {
        match std::fs::read_dir(self.directory.0.join("r")) {
            Ok(entries) => entries.map(|entry| entry.unwrap().path()).collect(),
            Err(_) => Vec::new(),
        }
    }

    fn previews(&mut self, device: &str, directory: &str) -> RunningPreview {
        let before = self.places();
        let opened = self
            .viewer
            .open_web_preview(&name(device), in_directory(directory));
        assert_eq!(opened, Ok(()));
        let mut place = PathBuf::new();
        until("the start of the program", || {
            let places = self.places();
            let Some(new) = places.into_iter().find(|place| !before.contains(place)) else {
                return false;
            };
            place = new;
            place.join("started").exists()
        });
        RunningPreview { place }
    }

    fn ends(mut self, expected: &[Did]) {
        self.viewer.quit().wait();
        let did: Vec<Did> = self.did.try_iter().collect();
        assert_eq!(did, expected);
    }
}

fn config(hub: Option<&str>, name: Option<&str>) -> AppConfig {
    let mut config = AppConfig::from_startup(
        noa_config::StartupConfig::default(),
        false,
        noa_config::ConfigOverrides::default(),
    );
    config.remote_hub = hub.map(|hub| RemoteHub::parse(hub).unwrap());
    config.remote_name = name.map(|name| RemoteName::parse(name).unwrap());
    config
}

fn rows(snapshot: &CommandPaletteSnapshot) -> Vec<(&str, &str, bool)> {
    let row = |row| match row {
        &PaletteRow::Entry {
            ref title,
            ref hint,
            enabled,
            ..
        } => (title.as_str(), hint.as_deref().unwrap_or(""), enabled),
        PaletteRow::Header { label } => panic!("{label}"),
    };
    snapshot.rows.iter().map(row).collect()
}

fn selected(snapshot: &CommandPaletteSnapshot) -> &str {
    rows(snapshot)[snapshot.selected].0
}

fn start() -> Did {
    Did::Start("noa@hub.example".to_owned())
}

fn connect(device: &str) -> Did {
    Did::Connect(device.to_owned())
}

fn disconnect(device: &str) -> Did {
    Did::Disconnect(device.to_owned())
}

#[test]
fn the_list_shows_every_state_of_a_device() {
    let mut world = World::new(NEVER);
    world.shows(&[(
        "No device is listed yet. If this stays, check remote-hub.",
        "",
        false,
    )]);
    for (device, last) in [("away", 'B'), ("changed", 'B'), ("ready", 'B')] {
        world.approve(device, last);
    }
    world.approve("waiting", 'B');
    world.lists(&[
        ("away", 'B', false),
        ("changed", 'C', true),
        ("new", 'B', true),
        ("new-away", 'B', false),
        ("ready", 'B', true),
        ("waiting", 'B', true),
    ]);
    world.links("waiting", LinkNow::Down(Reason::WaitingForApproval));
    world.shows(&[
        ("away", "offline", false),
        ("changed — new key, approve this host again", "online", true),
        ("new — approve this host", "online", true),
        ("new-away — approve this host", "offline", true),
        ("ready", "online", true),
        (
            "waiting — waiting for approval on that machine",
            "online",
            true,
        ),
    ]);
}

#[test]
fn a_damaged_trust_file_is_said_in_the_list() {
    let list = DeviceList(Err("trust.json is damaged".to_owned()));
    let menu = DeviceMenu::new(&list, Some("server.local:61771".to_owned()));
    assert_eq!(
        rows(&menu.snapshot()),
        [
            ("trust.json is damaged", "", false),
            ("Connect to server.local:61771", "client-remote", true),
        ]
    );
    assert_eq!(menu.choice(), Some(DeviceChoice::Address));
}

#[test]
fn a_moved_selection_stays_on_its_device_when_the_list_changes() {
    let mut world = World::new(NEVER);
    let devices = [("a", 'B', true), ("b", 'C', true), ("c", 'D', true)];
    for (device, last, _) in devices {
        world.approve(device, last);
    }
    let shown = |online| [("b", "online", online), ("c", "online", online)];
    world.lists(&devices[1..]);
    world.shows(&shown(true));
    let mut menu = DeviceMenu::new(&world.viewer.known_list(), Some("h:1".to_owned()));
    assert_eq!(menu.choice(), Some(DeviceChoice::Open(name("b"))));

    world.lists(&devices);
    until("the third device", || {
        world.menu().snapshot().rows.len() == 3
    });
    menu.refresh(&world.viewer.known_list());
    assert_eq!(menu.choice(), Some(DeviceChoice::Open(name("a"))));
    menu.move_down();
    menu.move_down();
    assert_eq!(menu.choice(), Some(DeviceChoice::Open(name("c"))));

    world.lists(&devices[1..]);
    world.shows(&shown(true));
    menu.refresh(&world.viewer.known_list());
    assert_eq!(menu.choice(), Some(DeviceChoice::Open(name("c"))));
    menu.move_down();
    assert_eq!(menu.choice(), Some(DeviceChoice::Address));
    menu.move_down();
    menu.move_up();
    menu.move_up();
    menu.move_up();
    assert_eq!(menu.choice(), Some(DeviceChoice::Open(name("b"))));
}

#[test]
fn a_host_is_approved_only_by_leaving_the_default_answer() {
    let mut world = World::new(NEVER);
    world.menu();
    world.lists(&[("home", 'B', true)]);
    world.shows(&[("home — approve this host", "online", true)]);
    let Some(DeviceChoice::Approve(mut approval)) = world.menu().choice() else {
        panic!("a device that is not approved asks for approval");
    };
    let fingerprint = key('B').fingerprint();
    assert!(!approval.approves());
    let snapshot = approval.snapshot();
    assert_eq!(rows(&snapshot)[0].0, fingerprint.to_string());
    assert_eq!(selected(&snapshot), "Do not approve");

    approval.choose(true);
    assert!(approval.approves());
    assert_eq!(selected(&approval.snapshot()), "Approve home");
    world.viewer.approve(name("home"), fingerprint);
    world.shows(&[("home", "online", true)]);
    let hosts = world.fake.store.list().unwrap().hosts;
    assert_eq!(hosts.len(), 1);
    assert_eq!((&hosts[0].name, &hosts[0].key), (&name("home"), &key('B')));
    assert!(world.fake.store.list().unwrap().viewers.is_empty());
}

#[test]
fn a_changed_key_is_named_and_an_answer_for_the_earlier_key_approves_nothing() {
    let mut world = World::with_home_approved(NEVER);
    world.shows(&[("home", "online", true)]);
    world.lists(&[("home", 'C', true)]);
    world.shows(&[("home — new key, approve this host again", "online", true)]);
    let Some(DeviceChoice::Approve(approval)) = world.menu().choice() else {
        panic!("a changed key asks for approval");
    };
    let snapshot = approval.snapshot();
    assert_eq!(rows(&snapshot)[0].0, key('C').fingerprint().to_string());
    assert_eq!(
        rows(&snapshot)[2].0,
        "home had another key when it was approved."
    );
    assert_eq!(selected(&snapshot), "Do not approve");

    world.lists(&[("home", 'D', true)]);
    world.viewer.approve(name("home"), approval.fingerprint);
    assert_eq!(
        world.failure(),
        "the host home now asks with another key; compare its fingerprint again"
    );
    assert_eq!(world.fake.store.list().unwrap().hosts[0].key, key('B'));
}

#[test]
fn a_host_is_not_approved_where_its_fingerprint_is_not_shown_whole() {
    for (key_changed, answers) in [(false, 2), (true, 3)] {
        let approval = Approval {
            name: name("home"),
            fingerprint: key('B').fingerprint(),
            key_changed,
            approves: true,
        };
        let shown = approval.snapshot_when(true);
        assert_eq!(selected(&shown), "Approve home");
        let hidden = approval.snapshot_when(false);
        assert_eq!(hidden.query, "Enlarge the window to approve");
        assert_eq!(selected(&hidden), "Do not approve");
        assert_eq!(rows(&hidden)[answers + 1], ("Approve home", "", false));
    }
}

#[cfg(target_os = "macos")]
#[test]
fn a_small_area_does_not_show_a_whole_fingerprint() {
    use crate::macos_overlay::{PaneRectPt, palette_shows_whole};
    let area = |w, h| PaneRectPt {
        x: 0.0,
        y: 0.0,
        w,
        h,
    };
    for (key_changed, lowest) in [(false, 211.0), (true, 237.0)] {
        let approval = Approval {
            name: name("home"),
            fingerprint: key('B').fingerprint(),
            key_changed,
            approves: false,
        };
        let fingerprint = approval.fingerprint.to_string();
        let shows = |w, h| palette_shows_whole(area(w, h), &approval.snapshot(), &fingerprint);
        assert!(shows(720.0, 432.0));
        assert!(shows(720.0, lowest));
        assert!(!shows(720.0, lowest - 1.0));
        assert!(!shows(720.0, 200.0));
        assert!(!shows(300.0, 432.0));
    }
}

#[test]
fn every_device_can_be_reached_and_an_offline_one_is_not_opened() {
    let mut world = World::new(NEVER);
    let names = ["a", "b", "c", "d"];
    for device in names {
        world.approve(device, 'B');
    }
    world.lists(&names.map(|device| (device, 'B', false)));
    world.shows(&names.map(|device| (device, "offline", false)));
    let mut menu = world.menu();
    for device in names {
        assert_eq!(selected(&menu.snapshot()), device);
        assert_eq!(menu.choice(), None);
        menu.move_down();
    }
    assert_eq!(selected(&menu.snapshot()), "d");
    menu.refresh(&world.viewer.known_list());
    assert_eq!(selected(&menu.snapshot()), "d");
    menu.move_up();
    assert_eq!(selected(&menu.snapshot()), "c");
}

#[test]
fn the_focused_pane_stands_above_the_devices_and_hides_none() {
    let mut world = World::with_home_approved(NEVER);
    world.shows(&[("home", "online", true)]);
    let list = world.viewer.known_list();
    let mut menu = DeviceMenu::new(&list, None);
    let id = PaneId::new(7);
    let pane = |reconnecting: Option<&str>| {
        Some(UnconnectedPane {
            id,
            reconnecting: reconnecting.map(str::to_owned),
        })
    };
    let home = Some(DeviceChoice::Open(name("home")));

    menu.show_pane(pane(None), &list);
    assert!(menu.is_about(id));
    assert_eq!(menu.choice(), Some(DeviceChoice::Retry(id)));
    menu.move_down();
    assert_eq!(menu.choice(), home);
    menu.move_up();
    assert_eq!(menu.choice(), Some(DeviceChoice::Retry(id)));

    menu.show_pane(pane(Some("offline")), &list);
    assert_eq!(
        rows(&menu.snapshot()),
        [
            ("This pane reconnects: offline", "", false),
            ("home", "online", true),
        ]
    );
    assert_eq!(menu.choice(), home);

    menu.show_pane(None, &list);
    assert!(!menu.is_about(id));
    assert_eq!(rows(&menu.snapshot()), [("home", "online", true)]);
}

#[test]
fn the_viewer_starts_with_the_first_use_and_follows_the_settings() {
    let mut world = World::with_home_approved(NEVER);
    assert!(world.viewer.is_configured() && !world.viewer.is_running());
    let lease = world.viewer.lease(&name("home")).unwrap();
    world.does(&[start(), connect("home")]);
    world.links("home", LinkNow::Up(access("/a")));
    until("the link", || lease.access_if_up().is_some());

    let again = config(Some("noa@hub.example"), Some("office"));
    world.viewer.follow(&again);
    let other = config(Some("other.example"), Some("office"));
    world.viewer.follow(&other);
    world.does(&[
        Did::End,
        Did::Start("other.example".to_owned()),
        connect("home"),
    ]);
    until("the loss", || lease.access_if_up().is_none());
    world.links("home", LinkNow::Up(access("/b")));
    until("the other link", || lease.access_if_up().is_some());

    world.viewer.follow(&config(Some("other.example"), None));
    world.does(&[Did::End]);
    until("the end", || lease.access_if_up().is_none());
    assert!(!world.viewer.is_running());
    assert!(world.viewer.lease(&name("home")).is_none());

    world.viewer.follow(&again);
    world.does(&[start(), connect("home")]);
    world.viewer.wake();
    world.does(&[Did::Wake]);
    world.ends(&[Did::End]);
}

#[test]
fn two_panes_of_a_device_share_one_link_until_both_are_closed() {
    let mut world = World::with_home_approved(Duration::ZERO);
    let first = world.viewer.lease(&name("home")).unwrap();
    let second = world.viewer.lease(&name("home")).unwrap();
    assert!(Arc::ptr_eq(&first, &second));
    world.does(&[start(), connect("home")]);
    let (wake, woken) = crossbeam_channel::bounded(1);
    second.wake_on_change(Box::new(move |_| {
        let _ = wake.try_send(());
        std::ops::ControlFlow::Continue(())
    }));
    world.links("home", LinkNow::Up(access("/a")));
    until("the link", || second.access_if_up().is_some());
    woken.recv_timeout(DEADLINE).unwrap();

    drop(first);
    world.viewer.wake();
    world.does(&[Did::Wake]);
    assert!(second.access_if_up().is_some());

    drop(second);
    world.does(&[disconnect("home")]);
    world.ends(&[Did::End]);
}

#[test]
fn a_device_that_waits_for_a_slot_is_connected_once_another_lets_go() {
    let mut world = World::with_home_approved(Duration::ZERO);
    world.approve("studio", 'C');
    world.lists(&[("home", 'B', true), ("studio", 'C', true)]);
    world.fake.hub.lock().slots = 1;
    let home = world.viewer.lease(&name("home")).unwrap();
    world.does(&[start(), connect("home")]);
    let studio = world.viewer.lease(&name("studio")).unwrap();
    until("the reason", || {
        studio.problem().as_deref() == Some("16 devices are connected")
    });

    drop(home);
    world.does(&[disconnect("home"), connect("studio")]);
    until("the next reason", || {
        studio.problem().as_deref() == Some("connecting")
    });
    world.ends(&[Did::End]);
}

#[test]
fn a_free_slot_goes_past_the_devices_whose_users_have_left() {
    let later = Instant::now() + NEVER;
    let mut held = HeldLinks::default();
    let left = ["a", "b", "c", "d", "e"].map(name);
    let waiting = name("studio");
    for device in left.iter().chain([&waiting]) {
        held.hold(device.clone(), Arc::new(SharedLink::new()));
    }
    held.connect(|_| Err(reason_of(ConnectError::TooMany)));
    for device in &left {
        held.release(device, later);
    }
    let mut tried = Vec::new();
    held.connect(|device| {
        tried.push(device.clone());
        Ok(LinkNow::Up(access("/s")))
    });
    assert_eq!(tried, [waiting]);

    held.hold(left[0].clone(), Arc::new(SharedLink::new()));
    held.connect(|device| {
        tried.push(device.clone());
        Ok(LinkNow::Up(access("/a")))
    });
    assert_eq!(tried[1..], left[..1]);
}

#[test]
fn an_unused_link_is_kept_a_minute_and_a_new_pane_takes_it_over() {
    assert_eq!(KEEP_UNUSED_LINK, Duration::from_secs(60));
    let now = Instant::now();
    let at = |seconds| now + Duration::from_secs(seconds);
    let mut held = HeldLinks::default();
    let home = name("home");
    let (first, second) = (Arc::new(SharedLink::new()), Arc::new(SharedLink::new()));
    held.hold(home.clone(), Arc::clone(&first));
    held.connect(|_| Ok(LinkNow::Up(access("/a"))));
    assert_eq!(held.next_end(), None);
    held.release(&home, at(60));
    assert_eq!(held.next_end(), Some(at(60)));
    assert_eq!(held.take_ended(at(59)), []);

    held.hold(home.clone(), Arc::clone(&second));
    assert!(second.reason_if_down().is_none());
    held.connect(|_| panic!("the link is connected"));
    assert_eq!(held.take_ended(at(61)), []);
    held.release(&home, at(120));
    assert_eq!(held.take_ended(at(120)), [home]);
    assert_eq!(held.next_end(), None);
}

#[test]
fn a_new_pane_may_come_before_the_end_of_the_last_one_is_told() {
    let now = Instant::now();
    let mut held = HeldLinks::default();
    let home = name("home");
    held.hold(home.clone(), Arc::new(SharedLink::new()));
    held.hold(home.clone(), Arc::new(SharedLink::new()));
    held.release(&home, now);
    assert_eq!(held.take_ended(now), []);
    held.release(&home, now);
    assert_eq!(held.take_ended(now), [home]);
}

#[test]
fn a_pane_of_a_host_that_is_not_approved_connects_once_it_is() {
    let mut world = World::new(NEVER);
    world.lists(&[("home", 'B', true)]);
    let lease = world.viewer.lease(&name("home")).unwrap();
    until("the reason", || {
        lease.problem().as_deref() == Some("the device is not trusted as a host")
    });
    world.viewer.approve(name("home"), key('B').fingerprint());
    world.does(&[start(), connect("home")]);
    world.links("home", LinkNow::Down(Reason::WaitingForApproval));
    until("the next reason", || {
        lease.problem().as_deref() == Some("waiting for approval on that machine")
    });
    assert_eq!(world.viewer.problem(&name("home")), lease.problem());
    world.ends(&[Did::End]);
}

#[test]
fn a_viewer_that_cannot_start_says_why_in_one_line() {
    let launch: Launch = Box::new(|_, _| Err("no home\x1b[31m directory\nmore".to_owned()));
    let mut viewer = RemoteViewer::with(launch, NEVER, Arc::new(|_| true));
    viewer.follow(&config(Some("hub.example"), Some("office")));
    let lease = viewer.lease(&name("home")).unwrap();
    until("the reason", || {
        lease.problem().as_deref() == Some("no home[31m directory")
    });
    until("the list", || {
        let menu = DeviceMenu::new(&viewer.known_list(), None);
        rows(&menu.snapshot()) == [("no home[31m directory", "", false)]
    });
    viewer.quit().wait();
}

#[test]
fn a_link_of_the_host_is_opened_on_the_port_it_is_forwarded_to() {
    let mut world = World::with_home_approved(NEVER);
    let _lease = world.viewer.lease(&name("home")).unwrap();
    world.does(&[start(), connect("home")]);
    let (slow, quick) = (world.forwards(3000), world.forwards(443));
    world.clicks("http://0.0.0.0:3000/a?b#c");
    world.clicks("https://localhost/d");
    world.does(&[
        Did::Forward("home".to_owned(), 3000),
        Did::Forward("home".to_owned(), 443),
    ]);
    world.viewer.wake();
    world.does(&[Did::Wake]);

    quick.send(Ok(50_001)).unwrap();
    let opened = || world.opened.recv_timeout(DEADLINE).unwrap();
    assert_eq!(opened(), "https://localhost:50001/d");
    slow.send(Ok(3000)).unwrap();
    assert_eq!(opened(), "http://localhost:3000/a?b#c");
    world.ends(&[Did::End]);
}

#[test]
fn the_access_to_a_device_is_had_while_its_link_is_up_and_used() {
    let mut world = World::with_home_approved(NEVER);
    let home = name("home");
    let refusal = |viewer: &RemoteViewer| viewer.access(&home).err();
    let not_connected = Some(Reason::NotConnected.to_string());
    assert_eq!(refusal(&world.viewer), not_connected);
    let lease = world.viewer.lease(&home).unwrap();
    until("the connection", || {
        refusal(&world.viewer) == Some(Reason::Connecting.to_string())
    });
    world.does(&[start(), connect("home")]);
    world.links("home", LinkNow::Up(access("/up.sock")));
    until("the link", || world.viewer.access(&home).is_ok());
    drop(lease);
    assert_eq!(refusal(&world.viewer), not_connected);
}

#[test]
fn a_link_that_cannot_be_forwarded_is_not_opened_and_the_reason_is_told() {
    let mut world = World::with_home_approved(NEVER);
    let failed = |why: &str| {
        let text = format!("Port 3000 of home could not be opened: {why}");
        [RemoteViewerEvent::LinkFailed(text)]
    };
    world.clicks("http://localhost:3000/");
    assert_eq!(world.link_events(1), failed("not connected"));

    let _lease = world.viewer.lease(&name("home")).unwrap();
    world.does(&[start(), connect("home")]);
    world
        .forwards(3000)
        .send(Err(Reason::ThisDevice("no port\nmore".to_owned())))
        .unwrap();
    world.clicks("http://localhost:3000/");
    assert_eq!(world.link_events(1), failed("no port"));

    world.viewer.follow(&config(None, Some("office")));
    world.clicks("http://localhost:3000/");
    assert_eq!(world.link_events(1), failed("not connected"));
    world.viewer.quit().wait();
    let left: Vec<_> = world.events.try_iter().collect();
    assert!(
        left.iter()
            .all(|event| *event == RemoteViewerEvent::Changed),
        "{left:?}"
    );
    assert_eq!(world.opened.try_iter().count(), 0);
}

const WEB_PREVIEW_THAT_STAYS: &str = r#"
far=${1#--far=}
place=${far%/p}
{
  printf '%s\n' "$@" "$NOA_WEB_PREVIEW_HOST_NOA"
  pwd -P
  env | grep -cF 'secret of /a'
} >"$place/told"
: >"$place/started"
while [ -e "$place/started" ]; do sleep 0.02; done
"#;

fn in_directory(
    directory: &str,
) -> impl FnOnce() -> Result<PathBuf, String> + Send + 'static + use<> {
    let directory = PathBuf::from(directory);
    move || Ok(directory)
}

struct RunningPreview {
    place: PathBuf,
}

impl RunningPreview {
    fn text(&self, name: &str) -> String {
        std::fs::read_to_string(self.place.join(name)).unwrap()
    }

    fn connects(&self) -> UnixStream {
        let stream = UnixStream::connect(self.place.join("p")).unwrap();
        stream.set_read_timeout(Some(DEADLINE)).unwrap();
        stream.set_write_timeout(Some(DEADLINE)).unwrap();
        stream
    }

    fn is_refused(&self, reason: &str) {
        let mut line = String::new();
        self.connects().read_to_string(&mut line).unwrap();
        assert!(line.ends_with('\n'), "{line:?}");
        let told: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(told, json!({ "version": 1, "error": reason }));
    }

    fn is_bridged_to(&self, there: &str) {
        let stream = self.connects();
        let mut answers = BufReader::new(&stream);
        let mut line = String::new();
        answers.read_line(&mut line).unwrap();
        assert_eq!(line, format!("{there}\n"));
        let sent: Vec<u8> = there.bytes().cycle().take(1024 * 1024).collect();
        let mut returned = Vec::new();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                (&stream).write_all(&sent).unwrap();
                stream.shutdown(std::net::Shutdown::Write).unwrap();
            });
            answers.read_to_end(&mut returned).unwrap();
        });
        assert!(returned == sent);
    }

    fn knows(&self, socket: Value, token: Value) {
        let expected = json!({ "version": 1, "socket": socket, "token": token });
        until("the file of the host's Noa", || {
            serde_json::from_str::<Value>(&self.text("noa.json")).unwrap() == expected
        });
        assert_eq!(self.mode_of("noa.json"), 0o600);
    }

    fn mode_of(&self, name: &str) -> u32 {
        let found = std::fs::metadata(self.place.join(name)).unwrap();
        found.permissions().mode() & 0o777
    }

    fn ends(self) {
        std::fs::remove_file(self.place.join("started")).unwrap();
        until("the end of the place", || !self.place.exists());
    }
}

#[test]
fn a_web_preview_reaches_its_directory_on_its_host_as_long_as_it_runs() {
    let mut world = World::with_home_approved(Duration::ZERO);
    world.approve("studio", 'C');
    world.lists(&[("home", 'B', true), ("studio", 'C', true)]);
    world.installs_a_web_preview(WEB_PREVIEW_THAT_STAYS);
    let pane = world.viewer.lease(&name("home")).unwrap();
    world.does(&[start(), connect("home")]);
    world.links("home", LinkNow::Up(access("/a")));
    until("the link", || pane.access_if_up().is_some());

    let repo = "/repo with spaces/日本語";
    let first = world.previews("home", repo);
    let second = world.previews("home", "/b");
    let away = world.previews("studio", "/c");
    world.does(&[connect("studio")]);
    let home = world.directory.0.canonicalize().unwrap();
    for (preview, device) in [(&first, "home"), (&away, "studio")] {
        let (place, home) = (preview.place.display(), home.display());
        let told = format!("--far={place}/p\n--host={device}\n{place}/noa.json\n{home}\n0\n");
        assert_eq!(preview.text("told"), told);
    }
    assert_eq!(first.mode_of(""), 0o700);

    first.knows(json!("/a"), json!("secret of /a"));
    away.knows(Value::Null, Value::Null);
    std::thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| first.is_bridged_to(&format!("home:{repo}")));
            scope.spawn(|| second.is_bridged_to("home:/b"));
        }
    });
    away.is_refused("connecting");

    drop(pane);
    world.links("home", LinkNow::Down(Reason::Offline));
    first.knows(Value::Null, Value::Null);
    first.is_refused("the device is offline");
    world.links("home", LinkNow::Up(access("/again")));
    first.is_bridged_to(&format!("home:{repo}"));
    for preview in [&first, &second] {
        preview.knows(json!("/again"), json!("secret of /again"));
    }

    first.ends();
    second.is_bridged_to("home:/b");
    second.ends();
    world.does(&[disconnect("home")]);
    let (left, failures) = (away.place.clone(), world.failures.try_iter().count());
    assert_eq!(failures, 0);
    std::fs::remove_file(left.join("started")).unwrap();
    until("the end of the last place", || !left.exists());
    world.does(&[disconnect("studio")]);
    world.ends(&[Did::End]);
}

#[test]
fn the_end_of_the_viewer_leaves_no_place_of_a_web_preview() {
    let mut world = World::with_home_approved(NEVER);
    world.installs_a_web_preview(WEB_PREVIEW_THAT_STAYS);
    let preview = world.previews("home", "/a");
    world.viewer.quit().wait();
    until("the end of the place", || !preview.place.exists());
}

#[test]
fn a_host_that_ends_a_bridge_without_a_word_is_said_to_be_lost() {
    let mut world = World::with_home_approved(NEVER);
    world.installs_a_web_preview(WEB_PREVIEW_THAT_STAYS);
    let preview = world.previews("home", SILENT);
    world.links("home", LinkNow::Up(access("/a")));
    preview.knows(json!("/a"), json!("secret of /a"));
    preview.is_refused("the connection was lost");
    preview.ends();
}

#[test]
fn a_web_preview_that_cannot_start_or_fails_says_why_and_leaves_nothing() {
    let mut world = World::with_home_approved(NEVER);
    let home = name("home");
    let failure = |world: &World| world.failures.recv_timeout(DEADLINE).unwrap();
    let opens = |world: &mut World, directory: Result<&str, &str>| {
        let directory = directory.map(PathBuf::from).map_err(str::to_owned);
        world.viewer.open_web_preview(&home, || directory)
    };
    opens(&mut world, Ok("/a")).unwrap();
    assert_eq!(
        failure(&world),
        "Could not start Web Preview: not installed"
    );
    opens(&mut world, Err("not known\nyet")).unwrap();
    assert_eq!(failure(&world), "Could not start Web Preview: not known");
    world.installs_a_web_preview("echo 'no screen' >&2; exit 3");
    opens(&mut world, Ok("/a")).unwrap();
    assert_eq!(
        failure(&world),
        "Web Preview exited (exit status: 3): no screen"
    );
    until("the end of the place", || world.places().is_empty());

    world.viewer.follow(&config(None, Some("office")));
    let refused = opens(&mut world, Ok("/a"));
    assert_eq!(refused, Err("not connected".to_owned()));
}
