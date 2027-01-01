use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::Receiver;

use noa_core::{GridSize, Point};
use noa_grid::Terminal;
use noa_ipc::files::{FilePart, MAX_FILE_PART_BYTES, Stored, StoredPart};
use noa_ipc::{
    Broadcaster, GridResult, HostFiles, IpcBackend, IpcError, PaneRef, Panel, SplitDirection,
    TextResult, TextSource,
};
use parking_lot::Condvar;

use super::*;
use crate::app::PaneRectApp;
use crate::app::state::RemoteSurfaceTransport;
use crate::remote_attach::device_tests::ForwardedServer;
use crate::remote_attach::{RemotePaneIdentity, RemotePlace, RemoteToken};
use crate::remote_files::without_detours;

const DEADLINE: Duration = Duration::from_secs(120);
const NEVER: Duration = Duration::from_secs(24 * 60 * 60);
const TOKEN: &str = "host-links-token";
const HOST_PANE: u64 = 7;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Asked {
    Stat(u64, String),
    Read(String),
}

struct OnHost {
    kind: HostFileKind,
    open_refused: bool,
    size: u64,
    content: Vec<u8>,
    modified: String,
    unreadable: bool,
}

impl OnHost {
    fn of(content: &[u8]) -> Self {
        Self {
            kind: HostFileKind::File,
            open_refused: false,
            size: content.len() as u64,
            content: content.to_vec(),
            modified: "1".to_owned(),
            unreadable: false,
        }
    }
}

#[derive(Default)]
struct DiskState {
    files: HashMap<String, OnHost>,
    other_names: HashMap<String, String>,
    asked: Vec<Asked>,
    directory: PathBuf,
    written_while_read: Option<OnHost>,
    is_stuck: bool,
    holds_reads: bool,
}

#[derive(Default)]
struct Disk {
    state: Mutex<DiskState>,
    changed: Condvar,
}

impl DiskState {
    fn id_of(&self, path: &str) -> String {
        let id = self.other_names.get(path).map_or(path, String::as_str);
        id.to_owned()
    }
}

impl Disk {
    fn put(&self, path: &str, file: OnHost) {
        self.state.lock().files.insert(path.to_owned(), file);
    }

    fn names_too(&self, path: &str, other_name: &str) {
        let names = &mut self.state.lock().other_names;
        names.insert(other_name.to_owned(), path.to_owned());
    }

    fn set_stuck(&self, is_stuck: bool) {
        self.state.lock().is_stuck = is_stuck;
        self.changed.notify_all();
    }

    fn set_holds_reads(&self, holds_reads: bool) {
        self.state.lock().holds_reads = holds_reads;
        self.changed.notify_all();
    }

    fn take_asked(&self) -> Vec<Asked> {
        std::mem::take(&mut self.state.lock().asked)
    }

    fn until_asked(&self, expected: &Asked) {
        let mut state = self.state.lock();
        while !state.asked.contains(expected) {
            let wait = self.changed.wait_for(&mut state, DEADLINE);
            assert!(!wait.timed_out(), "{expected:?} was not asked");
        }
    }

    fn take_question(&self, asked: Asked) -> parking_lot::MutexGuard<'_, DiskState> {
        let mut state = self.state.lock();
        let is_read = matches!(asked, Asked::Read(_));
        state.asked.push(asked);
        self.changed.notify_all();
        while state.is_stuck || is_read && state.holds_reads {
            let wait = self.changed.wait_for(&mut state, DEADLINE);
            assert!(!wait.timed_out(), "the host stays stuck");
        }
        state
    }
}

fn in_work(path: &str) -> String {
    if path.starts_with('/') {
        path.to_owned()
    } else {
        format!("/work/{path}")
    }
}

struct Files(Arc<Disk>);

impl HostFiles for Files {
    fn stat(&mut self, pane: PaneRef, path: &str) -> Result<Option<HostFile>, IpcError> {
        let state = self.0.take_question(Asked::Stat(pane, path.to_owned()));
        let path = without_detours(&state.directory.join(path));
        let path = path.into_os_string().into_string().unwrap();
        let id = state.id_of(&path);
        Ok(state.files.get(&id).map(|file| HostFile {
            id: Some(id),
            kind: file.kind,
            open_refused: file.open_refused,
            size: file.size,
            path,
        }))
    }

    fn read(&mut self, path: &str, offset: u64, max_bytes: usize) -> Result<FilePart, IpcError> {
        let asked = Asked::Read(path.to_owned());
        let mut state = if max_bytes == 0 {
            self.0.state.lock()
        } else {
            self.0.take_question(asked)
        };
        if offset > 0
            && let Some(written) = state.written_while_read.take()
        {
            state.files.insert(path.to_owned(), written);
        }
        let file = &state.files[&state.id_of(path)];
        if file.unreadable {
            let why = format!("cannot read {path}: Permission denied");
            return Err(IpcError::InvalidParams(why));
        }
        let start = file.content.len().min(offset as usize);
        let end = file.content.len().min(start + max_bytes);
        Ok(FilePart {
            bytes: file.content[start..end].to_vec(),
            modified: file.modified.clone(),
            size: file.content.len() as u64,
        })
    }

    fn store(&mut self, _: StoredPart) -> Result<Stored, IpcError> {
        panic!("a link stores nothing at the host")
    }
}

struct Backend(Arc<Disk>);

impl IpcBackend for Backend {
    fn list_panels(&self) -> Arc<Vec<Panel>> {
        Arc::default()
    }
    fn get_text(&self, _: u64, _: TextSource, _: usize) -> Result<TextResult, IpcError> {
        Err(IpcError::UnknownPane)
    }
    fn get_grid(&self, _: u64, _: u64, _: u64) -> Result<GridResult, IpcError> {
        Err(IpcError::UnknownPane)
    }
    fn send_text(&self, _: u64, _: &str, _: bool, _: bool, _: bool) -> Result<(), IpcError> {
        Err(IpcError::UnknownPane)
    }
    fn focus_pane(&self, _: u64) -> Result<(), IpcError> {
        Err(IpcError::UnknownPane)
    }
    fn new_tab(&self, _: Option<u64>) -> Result<u64, IpcError> {
        Err(IpcError::UnknownPane)
    }
    fn split(&self, _: u64, _: SplitDirection) -> Result<u64, IpcError> {
        Err(IpcError::UnknownPane)
    }
    fn close_pane(&self, _: u64) -> Result<(), IpcError> {
        Err(IpcError::UnknownPane)
    }
    fn open_files(&self) -> Option<Box<dyn HostFiles>> {
        Some(Box::new(Files(self.0.clone())))
    }
}

struct Temporary(PathBuf);

impl Temporary {
    fn new() -> Self {
        let name = format!("noa-links-test-{:032x}", rand::random::<u128>());
        let path = std::env::temp_dir().join(name);
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn is_empty(&self) -> bool {
        fs::read_dir(&self.0).unwrap().next().is_none()
    }
}

impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Debug, PartialEq)]
struct Opened {
    path: PathBuf,
    line: Option<u32>,
    column: Option<u32>,
    editor: FileLinkEditor,
}

struct World {
    surface: Surface,
    pane: PaneId,
    host: HostPane,
    disk: Arc<Disk>,
    opener: HostFileOpener,
    events: Receiver<HostFileEvent>,
    opened: Receiver<Opened>,
    now: Instant,
    temporary: Temporary,
    _server: ForwardedServer,
}

impl World {
    fn new(files: &[&str]) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let disk = Arc::<Disk>::default();
        disk.state.lock().directory = "/work".into();
        for path in files {
            disk.put(&in_work(path), OnHost::of(path.as_bytes()));
        }
        let server = ForwardedServer::start_as(
            noa_ipc::server::server_instance_id(),
            Arc::new(Backend(disk.clone())),
            Broadcaster::new(),
            &format!("links-{}", NEXT.fetch_add(1, Ordering::Relaxed)),
            TOKEN,
        );
        let device: DeviceName = "home".parse().unwrap();
        let host = HostPane {
            device: device.clone(),
            pane_id: HOST_PANE,
            server_instance: Some(noa_ipc::server::server_instance_id().to_owned()),
            access: Ok(LinkAccess {
                socket: server.socket.clone(),
                token: RemoteToken::new(TOKEN.to_owned()).unwrap(),
            }),
        };
        let identity = RemotePaneIdentity {
            endpoint: RemotePlace::Device(device).to_string(),
            pane_id: HOST_PANE,
            cached_title: None,
            server_instance: None,
        };
        let size = GridSize::new(80, 24);
        let surface = Surface::new(
            Arc::new(Mutex::new(Terminal::new(size))),
            SurfaceTransport::Remote(RemoteSurfaceTransport::detached(identity)),
            size,
            PaneRectApp::new(0, 0, 0, 0),
            Arc::default(),
            Arc::default(),
            Arc::default(),
        );
        let (tell, events) = mpsc::channel();
        let tell = Mutex::new(tell);
        let sink: EventSink = Arc::new(move |event| match event {
            UserEvent::HostFile(event) => tell.lock().send(event).is_ok(),
            other => panic!("{other:?}"),
        });
        let (opens, opened) = mpsc::channel();
        let opens = Mutex::new(opens);
        let temporary = Temporary::new();
        let opener = HostFileOpener {
            temporary: temporary.0.clone(),
            notice_after: NEVER,
            open: Arc::new(move |path, line, column, editor| {
                let path = path.to_owned();
                let _ = opens.lock().send(Opened {
                    path,
                    line,
                    column,
                    editor,
                });
                Ok(())
            }),
            ..HostFileOpener::new(sink)
        };
        Self {
            surface,
            pane: PaneId::alloc(),
            host,
            disk,
            opener,
            events,
            opened,
            now: Instant::now(),
            temporary,
            _server: server,
        }
    }

    fn shows(&mut self, text: &str) {
        let mut stream = noa_vt::Stream::new();
        let screen = format!("\x1b[2J\x1b[H{text}");
        stream.feed(screen.as_bytes(), &mut *self.surface.terminal.lock());
    }

    fn hovers(&mut self) -> bool {
        self.surface.last_mouse_cell = Some(Point { x: 1, y: 0 });
        let link = self.surface.hover_mirrored_link(true, self.now);
        let links = &mut self.surface.host_links;
        links.ask_next(self.pane, &self.host, &self.opener.events);
        self.surface.hover_link = link;
        link.is_some()
    }

    fn hovers_over(&mut self, text: &str) -> bool {
        self.shows(text);
        self.hovers()
    }

    fn hears(&mut self) -> Heard {
        let event = self.events.recv_timeout(DEADLINE).unwrap();
        let events = &self.opener.events;
        self.surface
            .hear_of_host_file(event, Some(&self.host), events, self.now)
    }

    fn underlines(&mut self, text: &str) -> bool {
        assert!(!self.hovers_over(text), "{text} before the answer");
        assert_eq!(self.hears(), Heard::Answer);
        self.hovers()
    }

    fn opens(&mut self, link: HostFileLink) {
        let links = &mut self.surface.host_links;
        let host = self.host.clone();
        self.opener
            .open(links, self.pane, host, link, FileLinkEditor::Code);
    }

    fn link_to_click(&self) -> Option<HostFileLink> {
        match self.surface.clicked_mirrored_link(true) {
            Some(LinkTarget::HostFile(link)) => Some(link),
            None => None,
            other => panic!("{other:?}"),
        }
    }

    fn clicks(&mut self) {
        let link = self.link_to_click().unwrap();
        self.opens(link);
    }

    fn clicks_uri(&mut self, uri: &str) {
        match uri_target(uri, self.surface.mirrored_from()) {
            LinkTarget::HostFile(link) => self.opens(link),
            other => panic!("{other:?}"),
        }
    }

    fn next_opened(&mut self) -> Opened {
        assert_eq!(self.hears(), Heard::Nothing);
        self.opened.recv_timeout(DEADLINE).unwrap()
    }

    fn opens_nothing_and_keeps_nothing(&self) {
        assert_eq!(self.opened.try_recv(), Err(mpsc::TryRecvError::Empty));
        assert!(self.temporary.is_empty());
    }

    fn reads(&self) -> usize {
        let asked = self.disk.take_asked();
        let reads = asked.iter().filter(|it| matches!(it, Asked::Read(_)));
        reads.count()
    }
}

impl Drop for World {
    fn drop(&mut self) {
        self.disk.set_stuck(false);
        self.disk.set_holds_reads(false);
    }
}

fn hyperlink(uri: &str) -> String {
    format!("\x1b]8;;{uri}\x07a/link\x1b]8;;\x07")
}

fn stat(path: &str) -> Asked {
    Asked::Stat(HOST_PANE, path.to_owned())
}

fn link(path: &str) -> HostFileLink {
    HostFileLink {
        path: path.to_owned(),
        confirmed: None,
        line: None,
        column: None,
    }
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn a_path_is_underlined_only_once_the_host_says_it_is_a_file() {
    let mut world = World::new(&["src/main.rs"]);
    world.disk.put(
        "/work/src/app",
        OnHost {
            kind: HostFileKind::Directory,
            ..OnHost::of(b"")
        },
    );
    assert!(world.underlines("src/main.rs"));
    assert!(!world.underlines("src/gone.rs"));
    assert!(!world.underlines("src/app"));
    let expected = ["src/main.rs", "src/gone.rs", "src/app"].map(stat);
    assert_eq!(world.disk.take_asked(), expected);
}

#[test]
fn an_answer_holds_for_three_seconds_and_serves_until_the_next_one() {
    let mut world = World::new(&["a/b"]);
    assert!(world.underlines("a/b"));
    world.now += PATH_PROBE_TTL - Duration::from_millis(1);
    assert!(world.hovers());
    assert!(world.surface.host_links.asking.is_none());

    world.disk.state.lock().files.clear();
    world.now += Duration::from_millis(1);
    assert!(world.hovers());
    assert!(world.hovers());
    assert_eq!(world.hears(), Heard::Answer);
    assert!(!world.hovers());
    assert_eq!(world.disk.take_asked(), [stat("a/b"), stat("a/b")]);
}

#[test]
fn one_question_is_under_way_and_only_the_newest_path_waits() {
    let mut world = World::new(&["a/1", "a/2", "a/3"]);
    world.disk.set_stuck(true);
    for path in ["a/1", "a/2", "a/3"] {
        assert!(!world.hovers_over(path));
    }
    world.disk.until_asked(&stat("a/1"));
    world.disk.set_stuck(false);
    assert_eq!(world.hears(), Heard::Answer);
    assert_eq!(world.hears(), Heard::Answer);
    assert!(world.hovers());
    assert_eq!(world.disk.take_asked(), [stat("a/1"), stat("a/3")]);
}

#[test]
fn the_answer_for_one_directory_is_none_for_another() {
    let mut world = World::new(&["a/b"]);
    world.surface.terminal.lock().cwd = Some("/work".to_owned());
    assert!(world.underlines("a/b"));
    world.surface.terminal.lock().cwd = Some("/elsewhere".to_owned());
    assert!(!world.hovers());
    assert!(world.link_to_click().is_none());
}

#[test]
fn a_host_that_is_away_is_not_asked() {
    let mut world = World::new(&["a/b"]);
    let access = std::mem::replace(&mut world.host.access, Err("offline".to_owned()));
    assert!(!world.hovers_over("a/b"));
    assert!(world.surface.host_links.asking.is_none());
    world.host.access = access;
    assert!(!world.hovers());
    assert_eq!(world.hears(), Heard::Answer);
    assert!(world.hovers());
}

#[test]
fn a_path_that_changed_on_screen_since_the_hover_opens_nothing() {
    let mut world = World::new(&["a/old", "a/new"]);
    assert!(world.underlines("a/new"));
    assert!(world.underlines("a/old"));
    assert!(world.link_to_click().is_some());
    for now in ["a/new", "a/older", "a/", "text"] {
        world.shows(now);
        assert_eq!(world.link_to_click(), None, "{now}");
    }
}

#[test]
fn a_click_opens_a_private_read_only_copy_at_the_written_place() {
    let mut world = World::new(&[]);
    let length = MAX_FILE_PART_BYTES + 10;
    let content: Vec<u8> = (0..length).map(|at| (at * 31 % 251) as u8).collect();
    world.disk.put("/work/src/メモ.rs", OnHost::of(&content));
    assert!(world.underlines("src/メモ.rs:42:7"));
    world.clicks();
    let opened = world.next_opened();
    assert_eq!((opened.line, opened.column), (Some(42), Some(7)));
    assert_eq!(opened.editor, FileLinkEditor::Code);
    assert_eq!(opened.path.file_name().unwrap(), "メモ.rs");
    assert!(fs::read(&opened.path).unwrap() == content);
    assert_eq!(mode(&opened.path), 0o400);
    let directory = opened.path.parent().unwrap();
    assert_eq!(mode(directory), 0o700);
    let temporary = fs::canonicalize(&world.temporary.0).unwrap();
    assert_eq!(directory.parent().unwrap(), temporary);
}

#[test]
fn a_file_is_fetched_again_only_when_it_changed_or_its_copy_is_gone() {
    let mut world = World::new(&["a/f"]);
    world.opens(link("/work/a/f"));
    let first = world.next_opened().path;
    assert!(world.reads() > 0);

    world.opens(link("a/f"));
    assert_eq!(world.next_opened().path, first);
    assert_eq!(world.reads(), 0);

    let touched = |content: &[u8], modified: &str| OnHost {
        modified: modified.to_owned(),
        ..OnHost::of(content)
    };
    world.disk.put("/work/a/f", touched(b"new", "2"));
    world.opens(link("/work/a/f"));
    let second = world.next_opened().path;
    assert_ne!(second, first);
    assert_eq!(fs::read(&second).unwrap(), b"new");
    assert_eq!(fs::read(&first).unwrap(), b"a/f");

    fs::remove_file(&second).unwrap();
    world.opens(link("/work/a/f"));
    assert_eq!(fs::read(world.next_opened().path).unwrap(), b"new");
}

#[test]
fn what_cannot_be_opened_is_refused_with_its_reason_and_not_fetched() {
    let mut world = World::new(&[]);
    let refused = [
        (
            "run.command",
            OnHost {
                open_refused: true,
                ..OnHost::of(b"true")
            },
            "it would launch rather than open, or it is a Finder alias",
        ),
        (
            "folder",
            OnHost {
                kind: HostFileKind::Directory,
                ..OnHost::of(b"")
            },
            "it is a folder",
        ),
        (
            "pipe",
            OnHost {
                kind: HostFileKind::Other,
                ..OnHost::of(b"")
            },
            "it is not a regular file",
        ),
        (
            "big",
            OnHost {
                size: LARGEST_FILE + 1,
                ..OnHost::of(b"")
            },
            "it is larger than 64 MiB",
        ),
    ];
    for (name, file, why) in refused {
        world.disk.put(&format!("/work/{name}"), file);
        world.opens(link(&format!("/work/{name}")));
        let notice = format!("{name} of home could not be opened: {why}");
        assert_eq!(world.hears(), Heard::Problem(notice));
    }
    world.opens(link("/work/gone"));
    let notice = "gone of home could not be opened: it is not there".to_owned();
    assert_eq!(world.hears(), Heard::Problem(notice));
    assert_eq!(world.reads(), 0);
    world.opens_nothing_and_keeps_nothing();
}

#[test]
fn a_launchable_file_is_underlined_and_refused_on_the_click() {
    let mut world = World::new(&[]);
    let launchable = OnHost {
        open_refused: true,
        ..OnHost::of(b"true")
    };
    world.disk.put("/work/bin/run.command", launchable);
    assert!(world.underlines("bin/run.command"));
    world.clicks();
    assert!(matches!(world.hears(), Heard::Problem(_)));
    world.opens_nothing_and_keeps_nothing();
}

#[test]
fn a_fetched_file_is_judged_again_on_this_mac() {
    let mut world = World::new(&["a/run.command"]);
    let alias = OnHost::of(b"book\0\0\0\0mark\0\0\0\0");
    world.disk.put("/work/a/alias", alias);
    for path in ["/work/a/run.command", "/work/a/alias"] {
        world.opens(link(path));
        assert!(matches!(world.hears(), Heard::Problem(_)), "{path}");
        assert_eq!(world.opened.try_recv(), Err(mpsc::TryRecvError::Empty));
    }
}

#[test]
fn a_second_click_does_nothing_while_a_slow_fetch_says_that_it_runs() {
    let mut world = World::new(&["a/f"]);
    world.opener.notice_after = Duration::ZERO;
    world.disk.set_stuck(true);
    world.opens(link("/work/a/f"));
    let notice = "Fetching f from home…".to_owned();
    assert_eq!(world.hears(), Heard::Notice(notice));
    world.opens(link("/work/a/f"));
    world.disk.until_asked(&stat("/work/a/f"));
    world.disk.set_stuck(false);
    world.next_opened();
    let asked = world.disk.take_asked();
    let stats = asked.iter().filter(|it| matches!(it, Asked::Stat(..)));
    assert_eq!(stats.count(), 1);
    assert!(world.surface.host_links.fetches.is_empty());
    assert!(world.events.try_recv().is_err());
    assert!(world.opened.try_recv().is_err());
}

#[test]
fn the_notice_of_a_fetch_that_has_ended_is_not_shown() {
    let mut world = World::new(&[]);
    let late = HostFileEvent::FetchIsSlow {
        pane: world.pane,
        path: "/work/a/f".to_owned(),
        notice: "late".to_owned(),
    };
    let events = world.opener.events.clone();
    let heard = world
        .surface
        .hear_of_host_file(late, None, &events, world.now);
    assert_eq!(heard, Heard::Nothing);
}

#[test]
fn a_failure_says_why() {
    let mut world = World::new(&[]);
    let secret = OnHost {
        unreadable: true,
        ..OnHost::of(b"x")
    };
    world.disk.put("/work/secret", secret);
    world.opens(link("/work/secret"));
    let why = "cannot read /work/secret: Permission denied";
    let notice = format!("secret of home could not be opened: {why}");
    assert_eq!(world.hears(), Heard::Problem(notice));

    world.host.server_instance = Some("another instance".to_owned());
    world.opens(link("/work/secret"));
    let why = "Noa has started again on home";
    let notice = format!("secret of home could not be opened: {why}");
    assert_eq!(world.hears(), Heard::Problem(notice));

    world.host.access = Err("offline".to_owned());
    world.opens(link("/work/secret"));
    let notice = "secret of home could not be opened: offline".to_owned();
    assert_eq!(world.hears(), Heard::Problem(notice));
    world.opens_nothing_and_keeps_nothing();
}

#[test]
fn a_mirror_that_ends_ends_its_fetches_and_its_question() {
    let mut world = World::new(&["a/f"]);
    world.disk.set_stuck(true);
    assert!(!world.hovers_over("a/f"));
    world.opens(link("/work/a/f"));
    world.disk.until_asked(&stat("a/f"));
    world.disk.until_asked(&stat("/work/a/f"));
    world.surface.shutdown();
    for _ in 0..2 {
        match world.events.recv_timeout(DEADLINE).unwrap() {
            HostFileEvent::Answered { file, .. } => assert_eq!(file, None),
            HostFileEvent::FetchEnded { problem, .. } => assert!(problem.is_some()),
            other => panic!("{other:?}"),
        }
    }
    assert!(world.disk.state.lock().is_stuck);
    world.opens_nothing_and_keeps_nothing();
}

#[test]
fn a_fetch_that_arrives_after_the_mirror_ended_opens_nothing() {
    let mut world = World::new(&["a/f"]);
    let wire = Wire::default();
    drop(Errand(wire.clone()));
    let fetched = world.opener.fetch(
        &world.host,
        &link("/work/a/f"),
        &wire,
        &mut Claim::default(),
    );
    assert_eq!(fetched, Err("the mirror has ended".to_owned()));
    world.surface.shutdown();
    world.opens_nothing_and_keeps_nothing();
}

#[test]
fn a_file_uri_of_a_mirrored_pane_opens_the_file_of_the_host() {
    let mut world = World::new(&["a b.txt"]);
    for host in ["", "localhost", "home", "HOME.local"] {
        world.clicks_uri(&format!("file://{host}/work/a%20b.txt#L3"));
        let opened = world.next_opened();
        assert_eq!(fs::read(&opened.path).unwrap(), b"a b.txt");
        assert_eq!((opened.line, opened.column), (None, None));
    }
    world.disk.take_asked();
    world.clicks_uri("file://mac-mini.local/work/a%20b.txt");
    assert!(matches!(world.hears(), Heard::Problem(_)));
    let asked = stat("file://mac-mini.local/work/a%20b.txt");
    assert_eq!(world.disk.take_asked(), [asked]);
}

#[test]
fn a_path_that_leads_elsewhere_since_the_hover_opens_only_after_another_look() {
    let mut world = World::new(&["src/main.rs"]);
    world.disk.put("/other/src/main.rs", OnHost::of(b"other"));
    assert!(world.underlines("src/main.rs"));

    world.disk.state.lock().directory = "/other".into();
    world.shows("\x1b]7;file://another-host.invalid/other\x07src/main.rs");
    assert_eq!(world.surface.terminal.lock().cwd, None);
    world.clicks();
    let why = "its path now leads to another file, click it again";
    let notice = format!("main.rs of home could not be opened: {why}");
    assert_eq!(world.hears(), Heard::Problem(notice));
    assert_eq!(world.reads(), 0);
    world.opens_nothing_and_keeps_nothing();

    assert!(world.hovers());
    assert_eq!(world.hears(), Heard::Answer);
    assert!(world.hovers());
    world.clicks();
    assert_eq!(fs::read(world.next_opened().path).unwrap(), b"other");
}

#[test]
fn a_file_uri_that_changed_on_screen_since_the_hover_opens_nothing() {
    let mut world = World::new(&["a/link"]);
    let (first, second) = (
        hyperlink("file:///work/a.txt"),
        hyperlink("file:///work/b.txt"),
    );
    assert!(world.hovers_over(&first));
    assert_eq!(world.link_to_click(), Some(link("/work/a.txt")));
    world.shows(&second);
    assert_eq!(world.link_to_click(), None);
    world.shows("a/link");
    assert_eq!(world.link_to_click(), None);

    assert!(world.hovers_over(&second));
    assert_eq!(world.link_to_click(), Some(link("/work/b.txt")));

    world.shows(&format!("\x1bc{first}"));
    assert!(world.hovers());
    let drawn = world.surface.hover_link;
    world.shows(&format!("\x1bc{second}"));
    assert_eq!(world.link_to_click(), None);
    assert!(world.hovers());
    assert_eq!(world.surface.hover_link, drawn);

    assert!(world.underlines("a/link"));
    world.shows(&second);
    assert_eq!(world.link_to_click(), None);
}

#[test]
fn a_hovered_file_that_changed_into_a_web_link_opens_nothing() {
    let mut world = World::new(&["a/link"]);
    let (web, other_web) = (
        hyperlink("https://example.com/b"),
        hyperlink("https://example.com/c"),
    );
    assert!(world.underlines("a/link"));
    for now in [&web[..], "https://example.com/b", "http://localhost:3000/"] {
        world.shows(now);
        assert_eq!(world.surface.clicked_mirrored_link(true), None, "{now}");
    }
    assert!(world.hovers_over(&hyperlink("file:///work/a/link")));
    world.shows(&web);
    assert_eq!(world.surface.clicked_mirrored_link(true), None);

    assert!(world.hovers());
    let opens = |uri: &str| Some(LinkTarget::Uri(uri.to_owned()));
    let clicked = world.surface.clicked_mirrored_link(true);
    assert_eq!(clicked, opens("https://example.com/b"));
    world.shows(&other_web);
    let clicked = world.surface.clicked_mirrored_link(true);
    assert_eq!(clicked, opens("https://example.com/c"));
    world.shows("a/link");
    assert_eq!(world.surface.clicked_mirrored_link(true), None);
}

#[test]
fn a_link_that_is_not_hovered_is_not_clicked() {
    let mut world = World::new(&["a/f"]);
    assert!(world.underlines("a/f"));
    for text in [
        "a/f".to_owned(),
        hyperlink("file:///work/a/f"),
        hyperlink("https://example.com"),
    ] {
        assert!(world.hovers_over(&text));
        world.surface.hover_link = None;
        assert_eq!(world.surface.clicked_mirrored_link(true), None, "{text:?}");
    }
}

#[test]
fn one_file_is_fetched_once_for_two_panes_and_two_spellings() {
    let mut world = World::new(&["a/f"]);
    world.disk.set_holds_reads(true);
    assert!(world.underlines("a/f"));
    world.clicks();
    world.disk.until_asked(&Asked::Read("/work/a/f".to_owned()));

    let other_pane = PaneId::alloc();
    let mut other_links = HostLinks::default();
    let click = world.link_to_click().unwrap();
    for link in [click, link("/work/a/f"), link("./a/../a/f")] {
        let (host, editor) = (world.host.clone(), FileLinkEditor::Code);
        let opener = &world.opener;
        opener.open(&mut other_links, other_pane, host, link, editor);
    }
    let end_of_the_other = HostFileEvent::FetchEnded {
        pane: other_pane,
        path: "./a/../a/f".to_owned(),
        problem: None,
    };
    assert_eq!(
        world.events.recv_timeout(DEADLINE).unwrap(),
        end_of_the_other
    );

    world.disk.set_holds_reads(false);
    let first = world.next_opened().path;
    assert_eq!(world.reads(), 2);
    world.opens(link("./a/f"));
    assert_eq!(world.next_opened().path, first);
    assert_eq!(world.reads(), 0);
    assert!(world.opened.try_recv().is_err());
    assert_eq!(fs::read_dir(&world.temporary.0).unwrap().count(), 1);
}

#[test]
fn one_file_is_fetched_once_for_two_names_of_it() {
    let mut world = World::new(&["src/f"]);
    for other_name in ["/work/Src/f", "/work/src/F"] {
        world.disk.names_too("/work/src/f", other_name);
    }
    assert!(world.underlines("src/f"));
    let first_click = world.link_to_click().unwrap();
    assert!(world.underlines("Src/f"));
    let second_click = world.link_to_click().unwrap();
    world.disk.set_holds_reads(true);
    world.opens(first_click);
    world
        .disk
        .until_asked(&Asked::Read("/work/src/f".to_owned()));

    let mut other_links = HostLinks::default();
    let (pane, editor) = (PaneId::alloc(), FileLinkEditor::Code);
    for link in [second_click.clone(), link("/work/Src/f")] {
        let host = world.host.clone();
        let opener = &world.opener;
        opener.open(&mut other_links, pane, host, link, editor);
    }
    let end_of_the_other = HostFileEvent::FetchEnded {
        pane,
        path: "/work/Src/f".to_owned(),
        problem: None,
    };
    let event = world.events.recv_timeout(DEADLINE).unwrap();
    assert_eq!(event, end_of_the_other);

    world.disk.set_holds_reads(false);
    let first = world.next_opened().path;
    assert_eq!(world.reads(), 2);
    world.opens(second_click);
    assert_eq!(world.next_opened().path, first);
    assert_eq!(fs::read_dir(&world.temporary.0).unwrap().count(), 1);

    world.opens(link("/work/src/F"));
    let renamed = world.next_opened().path;
    assert_eq!(renamed.file_name().unwrap(), "F");
    assert_eq!(fs::read(&renamed).unwrap(), b"src/f");
    assert_eq!(mode(&renamed), 0o400);
    assert_eq!(world.reads(), 0);
    assert!(world.opened.try_recv().is_err());
}

#[test]
fn a_directory_under_another_name_is_no_other_file() {
    let mut world = World::new(&["src/f"]);
    world.disk.names_too("/work/src/f", "/Work/src/f");
    assert!(world.underlines("src/f"));
    world.disk.state.lock().directory = "/Work".into();
    world.clicks();
    assert_eq!(fs::read(world.next_opened().path).unwrap(), b"src/f");
}

#[test]
fn a_file_replaced_by_a_newer_one_since_the_hover_opens() {
    let mut world = World::new(&["src/f"]);
    assert!(world.underlines("src/f"));
    world.disk.put("/work/src/newer", OnHost::of(b"newer"));
    world.disk.names_too("/work/src/newer", "/work/src/f");
    world.clicks();
    assert_eq!(fs::read(world.next_opened().path).unwrap(), b"newer");
}

#[test]
fn a_file_written_while_it_is_fetched_is_kept_as_what_was_read_last() {
    let mut world = World::new(&[]);
    let old = OnHost::of(&vec![1; MAX_FILE_PART_BYTES + 1]);
    let new = vec![2; MAX_FILE_PART_BYTES + 2];
    world.disk.put("/work/log", old);
    world.disk.state.lock().written_while_read = Some(OnHost {
        modified: "2".to_owned(),
        ..OnHost::of(&new)
    });
    world.opens(link("/work/log"));
    let first = world.next_opened().path;
    assert!(fs::read(&first).unwrap() == new);
    assert!(world.reads() > 0);
    world.opens(link("/work/log"));
    assert_eq!(world.next_opened().path, first);
    assert_eq!(world.reads(), 0);
}

#[test]
fn a_click_on_a_folder_says_why_it_does_not_open() {
    let mut world = World::new(&[]);
    let folder = OnHost {
        kind: HostFileKind::Directory,
        ..OnHost::of(b"")
    };
    world.disk.put("/work/src/app", folder);
    assert!(!world.hovers_over("src/app"));
    assert_eq!(world.link_to_click(), None);
    assert_eq!(world.hears(), Heard::Answer);
    assert!(!world.hovers());
    world.clicks();
    let notice = "app of home could not be opened: it is a folder".to_owned();
    assert_eq!(world.hears(), Heard::Problem(notice));
    assert_eq!(world.reads(), 0);
    world.opens_nothing_and_keeps_nothing();

    world.shows("src/ape");
    assert_eq!(world.link_to_click(), None);
    assert!(!world.underlines("src/gone"));
    assert_eq!(world.link_to_click(), None);
}

#[test]
fn a_file_that_no_application_opens_says_why() {
    let mut world = World::new(&["a/f"]);
    world.opener.open = Arc::new(|_, _, _, _| Err("`open` failed".to_owned()));
    world.opens(link("/work/a/f"));
    assert_eq!(world.hears(), Heard::Nothing);
    let notice = "f of home could not be opened: `open` failed".to_owned();
    assert_eq!(world.hears(), Heard::Problem(notice));
}
