use std::cell::Cell;
use std::fs;
use std::sync::atomic::AtomicBool;

use noa_core::GridSize;
use noa_grid::Terminal;
use noa_ipc::{Client, EventKind, IpcBackend, ServerHandle};
use noa_remote::device::PublicKey;
use noa_remote::trust::Access;

use super::super::ViewerAct;
use super::super::ipc::{
    PublishedSnapshot, SharedService, SnapshotStep, next_snapshot, server_status,
};
use super::*;
use crate::ipc_bridge::{
    IpcActionKind, IpcActionReply, IpcAttachPane, PanelSurfaceFacts, PendingIpcAction, bare_panel,
};
use crate::session_store::AgentKind;

const DEADLINE: Duration = Duration::from_secs(120);

fn until(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + DEADLINE;
    while !ready() {
        assert!(Instant::now() < deadline, "{what} took over {DEADLINE:?}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn config(host: bool, hub: Option<&str>, name: Option<&str>) -> AppConfig {
    let mut config = AppConfig::from_startup(
        noa_config::StartupConfig::default(),
        false,
        noa_config::ConfigOverrides::default(),
    );
    config.remote_host = host;
    config.remote_hub = hub.map(|hub| RemoteHub::parse(hub).unwrap());
    config.remote_name = name.map(|name| RemoteName::parse(name).unwrap());
    config
}

fn complete(hub: &str) -> AppConfig {
    config(true, Some(hub), Some("home-mini"))
}

fn device(name: &str) -> DeviceName {
    name.parse().unwrap()
}

const KEY: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8g";
const OTHER_KEY: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIIzn5xo5TsdRcSIzwXFsC4M8HMM8jcvBOkp06kaTHpZO";

fn request(name: &str) -> Notice {
    Notice::Request {
        device: device(name),
        fingerprint: KEY.parse::<PublicKey>().unwrap().fingerprint(),
        key_changed: false,
    }
}

fn pending(role: Role, name: &str, key: &str) -> PendingDevice {
    PendingDevice {
        role,
        name: device(name),
        key: key.parse().unwrap(),
        previously_approved: None,
        requested_at_unix_ms: 0,
    }
}

fn no_events() -> EventSink {
    Arc::new(|_| true)
}

#[derive(Debug, PartialEq, Eq)]
enum Did {
    Start(u64, String),
    Wake(u64),
    End(u64),
}

struct FakeHosting {
    run: u64,
    did: Sender<Did>,
}

impl Hosting for FakeHosting {
    fn wake(&self) {
        self.did.send(Did::Wake(self.run)).unwrap();
    }
}

impl Drop for FakeHosting {
    fn drop(&mut self) {
        self.did.send(Did::End(self.run)).unwrap();
    }
}

#[derive(Clone, Default)]
struct RecordedBlocker(Arc<Mutex<Vec<bool>>>);

impl SleepBlocker for RecordedBlocker {
    fn set_blocked(&mut self, blocked: bool) {
        self.0.lock().push(blocked);
    }
}

struct World {
    host: RemoteHost,
    did: Receiver<Did>,
    blocker: RecordedBlocker,
}

impl World {
    fn new() -> Self {
        let (sender, did) = mpsc::channel();
        let launch: Launch = Box::new(move |run, target| {
            sender
                .send(Did::Start(run, target.hub.to_string()))
                .unwrap();
            let did = sender.clone();
            Ok(Box::new(FakeHosting { run, did }))
        });
        let blocker = RecordedBlocker::default();
        let sessions = OpenSessions::new(no_events());
        let host = RemoteHost::with(launch, Box::new(blocker.clone()), sessions, no_events());
        Self { host, did, blocker }
    }

    fn does(&self, expected: &[Did]) {
        for expected in expected {
            assert_eq!(self.did.recv_timeout(DEADLINE).as_ref(), Ok(expected));
        }
    }

    fn hears(&mut self, notice: Notice) -> Option<String> {
        self.host.hear(self.host.run, notice, Instant::now())
    }

    fn state(&self) -> &HostState {
        &self.host.status.state
    }

    fn does_nothing_more(mut self) {
        self.host.quit().wait();
        drop(self.host);
        assert_eq!(
            self.did.recv_timeout(DEADLINE),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
    }
}

fn waiting(reason: &str) -> HostState {
    HostState::Waiting {
        reason: reason.to_owned(),
    }
}

#[test]
fn the_host_runs_exactly_when_all_three_settings_are_there() {
    let (hub, name) = (Some("noa@hub.example:443"), Some("home-mini"));
    for server_enable in [false, true] {
        for (host, hub, name, expected) in [
            (false, None, None, HostState::Off),
            (false, hub, None, HostState::Off),
            (false, None, name, HostState::Off),
            (false, hub, name, HostState::Off),
            (
                true,
                None,
                None,
                waiting("remote-host needs a valid remote-hub and remote-name"),
            ),
            (
                true,
                hub,
                None,
                waiting("remote-host needs a valid remote-name"),
            ),
            (
                true,
                None,
                name,
                waiting("remote-host needs a valid remote-hub"),
            ),
            (true, hub, name, HostState::Connecting),
        ] {
            let mut config = config(host, hub, name);
            config.server_enable = server_enable;
            let runs = expected == HostState::Connecting;
            let mut world = World::new();
            world.host.follow(&config);
            assert_eq!(*world.state(), expected);
            if runs {
                world.does(&[Did::Start(1, "noa@hub.example:443".into())]);
                world.host.quit().wait();
                world.does(&[Did::End(1)]);
            }
            world.does_nothing_more();
        }
    }
}

#[test]
fn a_reload_starts_restarts_and_stops_the_host_only_when_its_settings_change() {
    let mut world = World::new();
    world.host.follow(&config(false, None, None));
    world.host.follow(&complete("one"));
    world.does(&[Did::Start(1, "one".into())]);
    world.hears(Notice::Online);

    let mut unrelated = complete("one");
    unrelated.server_enable = true;
    unrelated.font_size += 1.0;
    world.host.follow(&unrelated);
    assert_eq!(*world.state(), HostState::Online);

    world.host.follow(&complete("two"));
    assert_eq!(*world.state(), HostState::Connecting);
    world.does(&[Did::End(1), Did::Start(2, "two".into())]);

    world.host.follow(&config(true, None, Some("home-mini")));
    assert!(matches!(world.state(), HostState::Waiting { .. }));
    world.does(&[Did::End(2)]);

    world.host.follow(&complete("two"));
    world.does(&[Did::Start(4, "two".into())]);
    world.host.wake();
    world.does(&[Did::Wake(4)]);
    world
        .host
        .follow(&config(false, Some("two"), Some("home-mini")));
    assert_eq!(*world.state(), HostState::Off);
    world.does(&[Did::End(4)]);
    world.host.wake();
    world.does_nothing_more();
}

#[test]
fn a_reload_of_the_name_alone_starts_the_host_again() {
    let mut world = World::new();
    let named = |name| config(true, Some("one"), Some(name));
    world.host.follow(&named("home-mini"));
    world.hears(Notice::Online);

    world.host.follow(&named("home-mni"));
    assert_eq!(*world.state(), HostState::Connecting);
    let refused = "the hub has this device's key as home-mini, not as home-mni";
    world.hears(Notice::Waiting {
        error: refused.into(),
    });
    assert_eq!(*world.state(), waiting(refused));

    world.host.follow(&named("home-mini"));
    world.hears(Notice::Online);
    assert_eq!(*world.state(), HostState::Online);
    world.does(&[
        Did::Start(1, "one".into()),
        Did::End(1),
        Did::Start(2, "one".into()),
        Did::End(2),
        Did::Start(3, "one".into()),
    ]);
}

#[test]
fn notices_make_the_state_and_those_of_an_ended_run_do_not() {
    let mut world = World::new();
    world.host.follow(&complete("one"));
    world.hears(Notice::Online);
    world.hears(Notice::ViewerConnected(device("office")));
    world.hears(Notice::ViewerConnected(device("laptop")));
    world.hears(Notice::ViewerGone(device("office")));
    assert_eq!(world.host.status.to_string(), "online; viewers: laptop");
    world.hears(Notice::ViewerGone(device("laptop")));
    let refused = "noa@one: Permission denied (publickey).";
    world.hears(Notice::Waiting {
        error: refused.into(),
    });
    assert_eq!(*world.state(), waiting(refused));
    world.hears(Notice::Connecting);
    assert_eq!(*world.state(), HostState::Connecting);
    world.hears(Notice::Replaced);
    assert!(matches!(world.state(), HostState::Waiting { .. }));

    let ended = world.host.run;
    world.host.follow(&complete("two"));
    let now = Instant::now();
    world.host.hear(ended, Notice::Online, now);
    assert_eq!(world.host.hear(ended, request("office"), now), None);
    assert_eq!(*world.state(), HostState::Connecting);
    world.host.follow(&config(false, None, None));
    let last = world.host.run;
    world.host.hear(last, Notice::Online, now);
    assert_eq!(*world.state(), HostState::Off);
}

#[test]
fn a_host_that_cannot_start_says_why() {
    let (sender, heard) = mpsc::channel();
    let events: EventSink = Arc::new(move |event| sender.send(event).is_ok());
    let mut host = RemoteHost::with(
        Box::new(|_, _| Err("no home directory".into())),
        Box::new(RecordedBlocker::default()),
        OpenSessions::new(events.clone()),
        events,
    );
    host.follow(&complete("one"));
    let UserEvent::RemoteHost(RemoteHostEvent::Notice { run, notice }) =
        heard.recv_timeout(DEADLINE).unwrap()
    else {
        panic!("another event");
    };
    host.hear(run, notice, Instant::now());
    assert_eq!(host.status.state, waiting("no home directory"));
}

#[test]
fn a_flood_of_requests_is_one_notification_a_device_in_ten_minutes() {
    let mut world = World::new();
    world.host.follow(&complete("one"));
    let run = world.host.run;
    let start = Instant::now();
    let after = |minutes: u64| start + Duration::from_secs(60 * minutes);
    let expected = "home-mini: office-mbp asks to operate this Noa. \
                    Compare the fingerprint in Remote Devices";
    let mut hear = |name: &str, now| world.host.hear(run, request(name), now);
    assert_eq!(hear("office-mbp", start).as_deref(), Some(expected));
    for _ in 0..1000 {
        assert_eq!(hear("office-mbp", after(9)), None);
    }
    let invented = (0..1000).filter(|number| hear(&format!("v{number}"), after(9)).is_some());
    assert_eq!(invented.count(), MAX_REQUEST_NOTIFICATIONS_PER_INTERVAL - 1);
    assert_eq!(hear("office-mbp", after(9)), None);
    assert_eq!(hear("office-mbp", after(10)).as_deref(), Some(expected));
    assert_eq!(hear("v0", after(18)), None);
    assert!(hear("v0", after(19)).is_some());
    assert!(world.host.requests.told.len() <= MAX_REQUEST_NOTIFICATIONS_PER_INTERVAL);
}

fn world_at_its_limit(now: Instant) -> World {
    let mut world = World::new();
    world.host.follow(&complete("one"));
    let run = world.host.run;
    for number in 0..MAX_REQUEST_NOTIFICATIONS_PER_INTERVAL {
        let told = world.host.hear(run, request(&format!("v{number}")), now);
        assert!(told.is_some());
    }
    assert_eq!(world.host.next_held_request(), None);
    world
}

#[test]
fn a_request_held_back_by_the_overall_limit_is_told_when_the_limit_allows_it() {
    let start = Instant::now();
    let mut world = world_at_its_limit(start);
    let run = world.host.run;
    for name in ["office", "gone", "other-key", "host-only", "laptop"] {
        assert_eq!(world.host.hear(run, request(name), start), None);
    }
    let due = start + REQUEST_NOTIFICATION_INTERVAL;
    assert_eq!(world.host.next_held_request(), Some(due));

    let pending = [
        pending(Role::Viewer, "laptop", KEY),
        pending(Role::Viewer, "office", KEY),
        pending(Role::Viewer, "other-key", OTHER_KEY),
        pending(Role::Host, "host-only", KEY),
    ];
    let early = due - Duration::from_millis(1);
    assert!(
        world
            .host
            .release_held_requests(&pending[1..], early)
            .is_empty()
    );
    assert_eq!(world.host.next_held_request(), Some(due));
    assert_eq!(
        world.host.release_held_requests(&pending, due),
        ["home-mini: office asks to operate this Noa. \
             Compare the fingerprint in Remote Devices"]
    );
    assert_eq!(world.host.next_held_request(), None);
    let soon = due + Duration::from_secs(1);
    assert_eq!(world.host.hear(run, request("office"), soon), None);
    assert!(world.host.release_held_requests(&pending, soon).is_empty());
}

#[test]
fn a_held_request_is_told_once_the_store_can_be_read() {
    let temp = TempDir::new();
    let store = TrustStore::new(&temp.0);
    let key: PublicKey = KEY.parse().unwrap();
    let access = store.request(Role::Viewer, &device("office"), &key);
    assert_eq!(access.unwrap(), Access::Pending);
    let file = temp.0.join("trust.json");
    let readable = fs::read(&file).unwrap();

    let start = Instant::now();
    let mut world = world_at_its_limit(start);
    let run = world.host.run;
    assert_eq!(world.host.hear(run, request("office"), start), None);
    let due = start + REQUEST_NOTIFICATION_INTERVAL;
    let early = due - Duration::from_millis(1);
    let none = [""; 0];
    assert_eq!(world.host.tell_held_requests(&store, early), none);

    fs::write(&file, "{").unwrap();
    assert_eq!(world.host.tell_held_requests(&store, due), none);
    let again = world.host.next_held_request().unwrap();
    assert!(again > due);
    assert!(world.host.hear(run, request("laptop"), due).is_some());
    assert_eq!(world.host.next_held_request(), Some(again));

    fs::write(&file, readable).unwrap();
    assert_eq!(
        world.host.tell_held_requests(&store, again),
        ["home-mini: office asks to operate this Noa. \
             Compare the fingerprint in Remote Devices"]
    );
    assert_eq!(world.host.next_held_request(), None);
}

#[test]
fn held_requests_stay_within_the_limit_and_in_order_and_end_with_the_host() {
    let start = Instant::now();
    let mut world = world_at_its_limit(start);
    let run = world.host.run;
    let names: Vec<_> = (0..MAX_HELD_REQUESTS + 2)
        .map(|n| format!("w{n}"))
        .collect();
    for name in &names {
        assert_eq!(world.host.hear(run, request(name), start), None);
    }
    let pending: Vec<_> = names
        .iter()
        .map(|name| pending(Role::Viewer, name, KEY))
        .collect();
    let due = start + REQUEST_NOTIFICATION_INTERVAL;
    let told = world.host.release_held_requests(&pending, due);
    assert_eq!(told.len(), MAX_HELD_REQUESTS);
    assert!(told[0].contains(": w2 asks"), "{}", told[0]);

    assert_eq!(world.host.hear(run, request("late"), due), None);
    assert!(world.host.next_held_request().is_some());
    world.host.follow(&config(false, None, None));
    let later = due + REQUEST_NOTIFICATION_INTERVAL;
    assert!(world.host.release_held_requests(&pending, later).is_empty());
    assert_eq!(world.host.next_held_request(), None);
}

#[test]
fn the_limit_on_notifications_outlives_a_reload() {
    let mut world = World::new();
    world.host.follow(&complete("one"));
    assert!(world.hears(request("office")).is_some());
    world.host.follow(&complete("two"));
    assert_eq!(world.hears(request("office")), None);
}

#[test]
fn the_system_stays_awake_from_the_first_viewer_to_the_last() {
    let mut world = World::new();
    world.host.follow(&complete("one"));
    world.hears(Notice::Online);
    assert!(world.blocker.0.lock().is_empty());
    world.hears(Notice::ViewerConnected(device("office")));
    world.hears(Notice::ViewerConnected(device("laptop")));
    world.hears(Notice::ViewerGone(device("office")));
    assert_eq!(*world.blocker.0.lock(), [true]);
    world.hears(Notice::ViewerGone(device("laptop")));
    assert_eq!(*world.blocker.0.lock(), [true, false]);

    world.hears(Notice::ViewerConnected(device("office")));
    world.host.follow(&config(false, None, None));
    assert_eq!(*world.blocker.0.lock(), [true, false, true, false]);
}

#[test]
fn quitting_and_dropping_let_the_system_sleep_again() {
    for quits in [true, false] {
        let mut world = World::new();
        world.host.follow(&complete("one"));
        world.hears(Notice::ViewerConnected(device("office")));
        if quits {
            world.host.quit().wait();
            assert_eq!(*world.blocker.0.lock(), [true, false]);
        }
        drop(world.host);
        assert_eq!(*world.blocker.0.lock(), [true, false]);
    }
}

struct Stuck(Arc<AtomicBool>);

impl Hosting for Stuck {
    fn wake(&self) {}
}

impl Drop for Stuck {
    fn drop(&mut self) {
        until("the release", || self.0.load(Ordering::SeqCst));
    }
}

#[test]
fn quitting_does_not_wait_for_a_host_that_does_not_end() {
    let released = Arc::new(AtomicBool::new(false));
    let launch: Launch = Box::new({
        let released = Arc::clone(&released);
        move |_, _| Ok(Box::new(Stuck(Arc::clone(&released))))
    });
    let mut host = RemoteHost::with(
        launch,
        Box::new(RecordedBlocker::default()),
        OpenSessions::new(no_events()),
        no_events(),
    );
    host.follow(&complete("one"));
    host.quit().wait();
    assert!(!released.swap(true, Ordering::SeqCst));
}

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let name = format!("noa-remote-host-{:016x}", rand::random::<u64>());
        let path = std::env::temp_dir().join(name);
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn sessions_over(
    boards: Option<PathBuf>,
    widgets: Option<PathBuf>,
) -> (ViewerSessions, Receiver<UserEvent>) {
    let (sender, heard) = mpsc::channel();
    let sender = Mutex::new(sender);
    let snapshots = Arc::<Snapshots>::default();
    let events: EventSink = Arc::new({
        let snapshots = Arc::clone(&snapshots);
        move |event| {
            snapshots.publish(|| {});
            sender.lock().send(event).is_ok()
        }
    });
    let sessions = ViewerSessions {
        backends: BackendSource {
            shared: Arc::default(),
            events: events.clone(),
            pending: Arc::default(),
            next_request: Arc::default(),
            timeline: SharedService::new(boards),
            widgets: SharedService::new(widgets),
            clients: OpenSessions {
                snapshots: Arc::clone(&snapshots),
                ..OpenSessions::new(events.clone())
            },
        },
        broadcaster: Broadcaster::new(),
        open: OpenSessions {
            snapshots,
            ..OpenSessions::new(events)
        },
    };
    (sessions, heard)
}

fn answer_first_input(backends: &BackendSource) {
    let deadline = Instant::now() + DEADLINE;
    let is_first_input = |asked: &PendingIpcAction| {
        let IpcActionKind::ViewerAct { act, .. } = &asked.action else {
            return false;
        };
        *act == ViewerAct::Typed
    };
    let asked = loop {
        let mut pending = backends.pending.lock();
        if let Some((_, asked)) = pending.extract_if(|_, asked| is_first_input(asked)).next() {
            break asked;
        }
        drop(pending);
        assert!(Instant::now() < deadline, "no input asks for its sizes");
        std::thread::yield_now();
    };
    asked.reply.send(Ok(IpcActionReply::Ok)).unwrap();
}

fn sessions_without_a_publisher() -> (ViewerSessions, Receiver<UserEvent>) {
    let (mut sessions, _) = sessions_over(None, None);
    let (sender, heard) = mpsc::channel();
    sessions.open = OpenSessions::new(Arc::new(move |event| sender.send(event).is_ok()));
    (sessions, heard)
}

#[test]
fn a_session_gets_its_port_after_a_snapshot_made_for_it() {
    let (mut sessions, heard) = sessions_without_a_publisher();
    let snapshots = Arc::clone(&sessions.open.snapshots);
    let shared = Arc::clone(&sessions.backends.shared);
    let show = |name: &str| {
        let mut shared = shared.lock();
        let pane = shared.registry.mint(1, 1);
        let facts = PanelSurfaceFacts::default();
        let mut panel = bare_panel(pane, 1, 1, true, AgentKind::default(), facts);
        panel.name = name.to_owned();
        shared.panels = Arc::new(vec![panel]);
    };
    show("old");
    snapshots.publish(|| panic!("a snapshot is made for no session"));

    let (opened, sessions_opened) = mpsc::channel();
    std::thread::spawn(move || {
        for _ in 0..2 {
            opened.send(sessions.open(&device("office"))).unwrap();
        }
    });
    let mut open = Vec::new();
    for name in ["first", "second"] {
        let event = heard.recv_timeout(DEADLINE).unwrap();
        assert_eq!(
            event,
            UserEvent::RemoteHost(RemoteHostEvent::SessionsChanged)
        );
        assert!(sessions_opened.try_recv().is_err());
        snapshots.publish(|| show(name));
        let session = sessions_opened.recv_timeout(DEADLINE).unwrap().unwrap();
        let mut client = connect(session.port, &session.token).unwrap();
        assert_eq!(client.list_panels().unwrap()[0].name, name);
        open.push(session);
    }
}

#[test]
fn a_client_is_counted_and_greeted_once_the_ui_thread_has_published_for_it() {
    let (sender, heard) = mpsc::channel();
    let clients = OpenSessions::new(Arc::new(move |event| sender.send(event).is_ok()));
    assert!(!clients.any());

    let joining = clients.clone();
    let (joined, client) = mpsc::channel();
    std::thread::spawn(move || joined.send(joining.join()));
    let changed = UserEvent::RemoteHost(RemoteHostEvent::SessionsChanged);
    assert_eq!(heard.recv_timeout(DEADLINE).unwrap(), changed);
    assert!(clients.any());
    let published = Cell::new(false);
    clients.snapshots.publish(|| published.set(true));
    assert!(published.get());

    drop(client.recv_timeout(DEADLINE).unwrap());
    assert_eq!(heard.recv_timeout(DEADLINE).unwrap(), changed);
    assert!(!clients.any());
}

#[test]
fn a_session_without_a_snapshot_is_refused_when_noa_quits() {
    let (mut sessions, heard) = sessions_without_a_publisher();
    let open = sessions.open.clone();
    let mut host = RemoteHost::with(
        Box::new(|_, _| Err("not launched".into())),
        Box::new(RecordedBlocker::default()),
        open.clone(),
        no_events(),
    );
    let opening = std::thread::spawn(move || sessions.open(&device("office")).map(drop));
    heard.recv_timeout(DEADLINE).unwrap();
    host.quit().wait();
    let refused = opening.join().unwrap().unwrap_err();
    assert_eq!(refused.to_string(), "this Noa is quitting");
    assert!(!open.any());
}

fn users_server(sessions: &ViewerSessions) -> ServerHandle {
    Server::start(
        ServerConfig {
            allowed_scopes: ScopeSet::default_read_only(),
            ..session_server("the user's token".into())
        },
        Arc::new(sessions.backends.backend()),
        sessions.broadcaster.clone(),
    )
    .unwrap()
}

fn all_scopes() -> ScopeSet {
    ScopeSet::from_strings(["read", "control", "input", "attach"])
}

fn connect(port: u16, token: &str) -> Result<Client, noa_ipc::ClientError> {
    Client::connect(&format!("ws://127.0.0.1:{port}"), token, all_scopes())
}

#[test]
fn a_session_server_is_on_the_loopback_with_every_scope_and_256_connections() {
    let server = session_server("token".into());
    assert_eq!(server.port, 0);
    assert_eq!(server.bind_addr, Ipv4Addr::LOCALHOST);
    assert_eq!(server.allowed_scopes, all_scopes());
    assert_eq!(server.max_connections, 256);
}

#[test]
fn each_session_has_a_token_that_no_other_server_takes() {
    let (mut sessions, _heard) = sessions_over(None, None);
    let users = users_server(&sessions);
    let office = sessions.open(&device("office")).unwrap();
    let laptop = sessions.open(&device("laptop")).unwrap();
    let servers = [
        (
            users.port(),
            "the user's token",
            ScopeSet::default_read_only(),
        ),
        (office.port, office.token.as_str(), all_scopes()),
        (laptop.port, laptop.token.as_str(), all_scopes()),
    ];
    for (port, own, scopes) in servers {
        for (_, token, _) in servers {
            match connect(port, token) {
                Ok(client) => {
                    assert_eq!(token, own);
                    assert_eq!(client.granted_scopes(), scopes);
                }
                Err(error) => assert_ne!(token, own, "{error}"),
            }
        }
    }
    assert_eq!(office.token.len(), 64);

    drop(office.guard);
    until("the end of the first session", || {
        connect(office.port, &office.token).is_err()
    });
    connect(laptop.port, &laptop.token).unwrap();
    connect(users.port(), "the user's token").unwrap();
}

#[test]
fn a_pane_attached_in_a_session_is_held_by_the_device_of_that_session() {
    let (mut sessions, _heard) = sessions_over(None, None);
    let pane = {
        let (input, _typed) = crate::io_thread::input_channel();
        let terminal = Arc::new(Mutex::new(Terminal::new(GridSize::new(80, 24))));
        let tap = crate::io_thread::RawAttachTap::default();
        let mut shared = sessions.backends.shared.lock();
        let pane = shared.registry.mint(1, 1);
        shared
            .attach_panes
            .insert((1, 1), IpcAttachPane::new(terminal, tap, input));
        pane
    };
    let office = sessions.open(&device("office")).unwrap();
    let laptop = sessions.open(&device("laptop")).unwrap();
    let mut owner = connect(office.port, &office.token).unwrap();
    let _raw = owner.attach(pane).unwrap();

    let mut other = connect(laptop.port, &laptop.token).unwrap();
    assert!(matches!(
        other.reserve_attach(pane),
        Err(noa_ipc::ClientError::AttachHeld {
            holder: Some(holder),
            can_take_over: true,
        }) if holder == "office"
    ));
}

#[test]
fn a_device_is_gone_when_the_end_of_its_session_is_told() {
    let (mut sessions, heard) = sessions_over(None, None);
    let (told, ends) = mpsc::channel();
    let told = Mutex::new(told);
    let snapshots = Arc::clone(&sessions.open.snapshots);
    sessions.open = OpenSessions {
        snapshots: Arc::clone(&snapshots),
        ..OpenSessions::new(Arc::new(move |event| {
            snapshots.publish(|| {});
            told.lock().send(event).is_ok()
        }))
    };
    let pane = {
        let (input, _typed) = crate::io_thread::input_channel();
        let terminal = Arc::new(Mutex::new(Terminal::new(GridSize::new(80, 24))));
        let tap = crate::io_thread::RawAttachTap::default();
        let mut shared = sessions.backends.shared.lock();
        let attach = IpcAttachPane::new(terminal, tap, input);
        shared.attach_panes.insert((1, 1), attach);
        shared.registry.mint(1, 1)
    };
    let session = sessions.open(&device("office")).unwrap();
    ends.recv_timeout(DEADLINE).unwrap();
    let mut client = connect(session.port, &session.token).unwrap();
    client.reserve_attach_takeover(pane).unwrap();
    let request_id = loop {
        if let UserEvent::IpcAction { request_id } = heard.recv_timeout(DEADLINE).unwrap() {
            break request_id;
        }
    };
    let asked = sessions.backends.pending.lock().remove(&request_id);
    let Some(IpcActionKind::ViewerAct { viewer, .. }) = asked.map(|asked| asked.action) else {
        panic!("a takeover is told to the UI thread");
    };
    assert_eq!(viewer.name, device("office"));
    assert!(!viewer.is_gone());

    drop(session);
    let ended = ends.recv_timeout(DEADLINE).unwrap();
    assert_eq!(
        ended,
        UserEvent::RemoteHost(RemoteHostEvent::SessionsChanged)
    );
    assert!(viewer.is_gone());
}

#[test]
fn the_connections_at_rest_of_a_revoked_device_are_cut_and_those_of_another_stay() {
    let (mut sessions, _heard) = sessions_over(None, None);
    let office = sessions.open(&device("office")).unwrap();
    let laptop = sessions.open(&device("laptop")).unwrap();
    let mut revoked: Vec<_> = (0..20)
        .map(|_| connect(office.port, &office.token).unwrap())
        .collect();
    for client in revoked.iter_mut().step_by(2) {
        client.subscribe(&[EventKind::Layout], None).unwrap();
    }
    let mut kept = connect(laptop.port, &laptop.token).unwrap();
    assert_eq!(sessions.broadcaster.connection_count(), 21);

    drop(office.guard);
    until("the end of the connections of the revoked device", || {
        sessions.broadcaster.connection_count() == 1
    });
    for client in &mut revoked {
        assert!(client.list_panels().is_err());
    }
    kept.list_panels().unwrap();
}

#[test]
fn the_status_of_the_users_server_counts_no_viewer() {
    let (mut sessions, _heard) = sessions_over(None, None);
    let users = users_server(&sessions);
    let session = sessions.open(&device("office")).unwrap();
    let mut viewer = connect(session.port, &session.token).unwrap();
    viewer.list_panels().unwrap();
    let status = |clients| {
        let port = users.port();
        format!("Running (127.0.0.1:{port}, {clients} client(s))")
    };
    assert_eq!(server_status(Some(&users), None), status(0));
    let mut user = connect(users.port(), "the user's token").unwrap();
    user.list_panels().unwrap();
    assert_eq!(server_status(Some(&users), None), status(1));
}

#[test]
fn a_session_lists_and_attaches_panels_without_the_users_server() {
    let (mut sessions, heard) = sessions_over(None, None);
    let open = sessions.open.clone();
    let changed = || UserEvent::RemoteHost(RemoteHostEvent::SessionsChanged);
    let now = Instant::now();
    let users_server_runs = complete("one").server_enable;
    assert!(!users_server_runs);
    let step = |last, signature: &dyn Fn() -> u64| {
        next_snapshot(last, users_server_runs || open.any(), signature, now)
    };
    let must_not_be_asked = || panic!("a snapshot is considered without a session");
    assert_eq!(step(None, &must_not_be_asked), SnapshotStep::Unserved);

    let session = sessions.open(&device("office")).unwrap();
    assert_eq!(heard.try_recv(), Ok(changed()));
    let SnapshotStep::Build(published) = step(None, &|| 7) else {
        panic!("no snapshot is built for a session");
    };
    let (input, typed) = crate::io_thread::input_channel();
    let terminal = Arc::new(Mutex::new(Terminal::new(GridSize::new(80, 24))));
    let tap = crate::io_thread::RawAttachTap::default();
    let pane = {
        let mut shared = sessions.backends.shared.lock();
        let pane = shared.registry.mint(1, 1);
        shared
            .attach_panes
            .insert((1, 1), IpcAttachPane::new(terminal, tap, input));
        let facts = PanelSurfaceFacts::default();
        let panel = bare_panel(pane, 1, 1, true, AgentKind::default(), facts);
        shared.panels = Arc::new(vec![panel]);
        pane
    };
    let mut client = connect(session.port, &session.token).unwrap();
    let panels = client.list_panels().unwrap();
    assert_eq!(panels.len(), 1);
    assert_eq!(panels[0].pane_id, pane.into());
    assert!(panels[0].attachable);
    let mut attached = client.attach(pane).unwrap();
    attached.send_raw(b"ls\r").unwrap();
    answer_first_input(&sessions.backends);
    typed.recv_timeout(DEADLINE).unwrap();

    drop(session);
    assert_eq!(heard.try_recv(), Ok(changed()));
    assert_eq!(
        step(Some(published), &must_not_be_asked),
        SnapshotStep::Unserved
    );
}

#[test]
fn a_snapshot_is_built_again_when_it_changes_or_ages() {
    let start = Instant::now();
    let built = |step| -> Option<PublishedSnapshot> {
        match step {
            SnapshotStep::Build(published) => Some(published),
            _ => None,
        }
    };
    let first = built(next_snapshot(None, true, || 1, start));
    assert!(first.is_some());
    let soon = start + Duration::from_millis(499);
    assert_eq!(
        next_snapshot(first, true, || 1, soon),
        SnapshotStep::Current
    );
    assert!(built(next_snapshot(first, true, || 2, soon)).is_some());
    let later = start + Duration::from_millis(500);
    assert!(built(next_snapshot(first, true, || 1, later)).is_some());
}

#[test]
fn the_services_of_the_server_run_while_a_session_does_and_start_again_at_once() {
    let temp = TempDir::new();
    let (mut sessions, _heard) =
        sessions_over(Some(temp.0.join("boards")), Some(temp.0.join("widgets")));
    assert!(fs::read_dir(&temp.0).unwrap().next().is_none());
    let backends = sessions.backends.clone();
    for _ in 0..5 {
        let session = sessions.open(&device("office")).unwrap();
        let one = backends.backend();
        let other = backends.backend();
        assert!(Arc::ptr_eq(
            one.widgets.as_ref().unwrap(),
            other.widgets.as_ref().unwrap()
        ));
        assert!(Arc::ptr_eq(
            one.timeline.as_ref().unwrap(),
            other.timeline.as_ref().unwrap()
        ));
        let capabilities = one.capabilities();
        assert!(capabilities.contains(&noa_ipc::CAPABILITY_BOARD_TIMELINE_V1));
        assert!(capabilities.contains(&noa_ipc::CAPABILITY_REPO_WIDGETS_V1));
        let running = [Arc::downgrade(one.widgets.as_ref().unwrap())];
        drop((session, one, other));
        until("the end of the services", || running[0].upgrade().is_none());
    }
}

#[test]
fn the_widgets_outlast_a_restart_of_the_users_server_and_end_with_the_last_session() {
    let temp = TempDir::new();
    let root = temp.0.join("widgets");
    let (mut sessions, _heard) = sessions_over(None, Some(root.clone()));
    let backends = sessions.backends.clone();
    let running = || {
        backends
            .widgets
            .running()
            .map(|widgets| Arc::as_ptr(&widgets))
    };

    let mut users = Some(users_server(&sessions));
    let started = running();
    assert!(started.is_some());
    backends.with_the_same_widgets(|| {
        drop(users.take());
        users = Some(users_server(&sessions));
    });
    assert_eq!(running(), started);

    let session = sessions.open(&device("office")).unwrap();
    backends.with_the_same_widgets(|| users = None);
    assert_eq!(running(), started);
    drop(session);
    until("the end of the widgets", || running().is_none());
    let store = fs::File::open(root.join("store.lock")).unwrap();
    until("the release of the store", || store.try_lock().is_ok());
}

#[test]
fn keys_stay_in_the_data_directory_and_sockets_in_a_short_one() {
    let target = Target {
        hub: RemoteHub::parse("noa+a@[2001:db8::1]:2222").unwrap(),
        name: RemoteName::parse("home-mini").unwrap(),
    };
    let settings = settings(&target).unwrap();
    assert_eq!(settings.name, device("home-mini"));
    assert!(settings.directory.ends_with("noa/remote"));
    assert!(settings.known_hosts.ends_with(".ssh/known_hosts"));
    // SAFETY: geteuid takes no arguments and always succeeds.
    let user = unsafe { libc::geteuid() };
    assert_eq!(
        settings.runtime.to_str().unwrap(),
        format!("/tmp/noa-remote-{user}")
    );
    assert_eq!(settings.program, std::env::current_exe().unwrap());
}
