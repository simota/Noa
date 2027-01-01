use std::fs::{self, File};
use std::io;
use std::net::{Shutdown, TcpListener, TcpStream};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime};

use noa_ipc::files::{FileName, MAX_STORED_FILE_BYTES, PartOf, Stored};
use noa_ipc::{
    Broadcaster, CAPABILITY_HOST_FILES_V1, Client, FileTransferError, GridResult, HostFileKind,
    IpcBackend, Panel, ScopeSet, Server, ServerConfig, ServerHandle, SplitDirection, TextResult,
    TextSource,
};

use super::*;
use crate::app::{OpenSessions, ViewerDevice};
use crate::io_thread::RawAttachTap;
use crate::ipc_bridge::{AppIpcBackend, IpcAttachPane};

const DEADLINE: Duration = Duration::from_secs(60);
const TOKEN: &str = "remote-files-token";

struct Place(PathBuf);

impl Place {
    fn new() -> Self {
        let name = format!("noa-files-test-{:032x}", rand::random::<u128>());
        let path = std::path::absolute(std::env::temp_dir())
            .unwrap()
            .join(name);
        for directory in ["work", "home", "temporary"] {
            fs::create_dir_all(path.join(directory)).unwrap();
        }
        Self(path)
    }

    fn work(&self, name: &str) -> PathBuf {
        self.0.join("work").join(name)
    }

    fn temporary(&self) -> PathBuf {
        self.0.join("temporary")
    }

    fn stored(&self) -> Vec<PathBuf> {
        let entries = fs::read_dir(self.temporary()).unwrap();
        entries.map(|entry| entry.unwrap().path()).collect()
    }

    fn pane(&self) -> Pane {
        let terminal = noa_grid::Terminal::new(noa_core::GridSize::new(80, 24));
        let terminal = Arc::new(Mutex::new(terminal));
        terminal.lock().cwd = Some(self.0.join("work").to_str().unwrap().to_owned());
        let (input, _typed) = crate::io_thread::input_channel();
        let attach = IpcAttachPane::new(terminal.clone(), RawAttachTap::default(), input);
        let mut shared = IpcShared::default();
        let id = shared.registry.mint(10, 1);
        shared.attach_panes.insert((10, 1), attach);
        Pane {
            id,
            terminal,
            shared: Arc::new(Mutex::new(shared)),
        }
    }

    fn files(&self) -> RemoteFiles {
        self.files_of(&self.pane())
    }

    fn files_of(&self, pane: &Pane) -> RemoteFiles {
        let home = self.0.join("home").into_os_string();
        RemoteFiles::within(pane.shared.clone(), Some(home), self.temporary())
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Pane {
    id: u64,
    terminal: Arc<Mutex<noa_grid::Terminal>>,
    shared: Arc<Mutex<IpcShared>>,
}

fn part(file: PartOf, offset: u64, bytes: &[u8], last: bool) -> StoredPart {
    StoredPart {
        file,
        offset,
        bytes: bytes.to_vec(),
        last,
    }
}

fn new_file(name: &str) -> PartOf {
    PartOf::New(FileName::new(name).unwrap())
}

fn begin(files: &mut RemoteFiles, name: &str) -> u64 {
    match files.store(part(new_file(name), 0, b"start", false)) {
        Ok(Stored::Unfinished(id)) => id,
        other => panic!("{other:?}"),
    }
}

fn store(files: &mut RemoteFiles, name: &str) -> PathBuf {
    match files.store(part(new_file(name), 0, b"content", true)) {
        Ok(Stored::Finished(path)) => path.into(),
        other => panic!("{other:?}"),
    }
}

fn make_private_directory(path: &Path) {
    let mut builder = DirBuilder::new();
    builder.mode(DIRECTORY_MODE).create(path).unwrap();
}

fn write_private(path: &Path, content: &str) {
    fs::write(path, content).unwrap();
    fs::set_permissions(path, PermissionsExt::from_mode(FILE_MODE)).unwrap();
}

fn make_stale(path: &Path) {
    let long_ago = SystemTime::now() - TEMP_PNG_MAX_AGE * 2;
    File::open(path).unwrap().set_modified(long_ago).unwrap();
}

fn put_a_link_in_place_of(directory: &Path, elsewhere: &Path, moved: &Path) {
    fs::rename(directory, moved).unwrap();
    symlink(elsewhere, directory).unwrap();
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn make_fifo(path: &Path) {
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    // SAFETY: the path is a valid NUL-terminated string for the call.
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
}

fn in_time<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    let (done, result) = mpsc::channel();
    std::thread::spawn(move || done.send(work()));
    result.recv_timeout(DEADLINE).expect("it blocks")
}

#[test]
fn a_path_is_resolved_as_a_click_at_the_host_resolves_it() {
    let place = Place::new();
    let pane = place.pane();
    fs::create_dir(place.work("src")).unwrap();
    fs::write(place.work("src/main.rs"), "fn main() {}").unwrap();
    fs::write(place.0.join("home/notes.md"), "notes").unwrap();
    let mut files = place.files_of(&pane);
    let mut stat = |path: &str| files.stat(pane.id, path).unwrap();

    let relative = stat("src/main.rs").unwrap();
    assert_eq!(relative.path, place.work("src/main.rs").to_str().unwrap());
    assert_eq!((relative.kind, relative.size), (HostFileKind::File, 12));
    assert_eq!(stat(&relative.path), Some(relative.clone()));
    let in_home = stat("~/notes.md").unwrap();
    let expected = place.0.join("home/notes.md");
    assert_eq!(in_home.path, expected.to_str().unwrap());
    assert_eq!(stat("src").unwrap().kind, HostFileKind::Directory);
    assert_eq!(stat("src/gone.rs"), None);
    assert_eq!(stat("src/main.rs/below"), None);

    pane.terminal.lock().cwd = None;
    assert_eq!(files.stat(pane.id, "src/main.rs").unwrap(), None);
    assert!(matches!(
        files.stat(pane.id + 1, "src/main.rs"),
        Err(IpcError::UnknownPane)
    ));
}

#[test]
fn a_stat_says_what_a_click_at_the_host_would_refuse_to_open() {
    let place = Place::new();
    let pane = place.pane();
    fs::write(place.work("plain.txt"), "text").unwrap();
    fs::write(place.work("run.command"), "true").unwrap();
    fs::write(place.work("alias"), b"book\0\0\0\0mark").unwrap();
    fs::write(place.work("program"), "true").unwrap();
    fs::set_permissions(place.work("program"), PermissionsExt::from_mode(0o755)).unwrap();
    symlink(place.work("run.command"), place.work("readme")).unwrap();
    make_fifo(&place.work("pipe"));
    let mut files = place.files_of(&pane);
    let id = pane.id;
    in_time(move || {
        let mut refused = |path: &str| files.stat(id, path).unwrap().unwrap().open_refused;
        assert!(!refused("plain.txt"));
        for path in ["run.command", "alias", "program", "readme"] {
            assert!(refused(path), "{path}");
        }
        let pipe = files.stat(id, "pipe").unwrap().unwrap();
        assert_eq!(pipe.kind, HostFileKind::Other);
    });
}

#[test]
fn a_part_comes_with_the_size_and_the_time_of_the_whole_file() {
    let place = Place::new();
    let mut files = place.files();
    let path = place.work("f");
    fs::write(&path, "0123456789").unwrap();
    let text = path.to_str().unwrap();
    let first = files.read(text, 0, 4).unwrap();
    assert_eq!((&first.bytes[..], first.size), (&b"0123"[..], 10));
    assert_eq!(files.read(text, 8, 4).unwrap().bytes, b"89");
    for offset in [10, 11, u64::MAX] {
        assert_eq!(files.read(text, offset, 4).unwrap().bytes, b"");
    }
    assert_eq!(files.read(text, 4, 4).unwrap().modified, first.modified);

    let later = SystemTime::now() + Duration::from_secs(5);
    let file = File::options().write(true).open(&path).unwrap();
    file.set_modified(later).unwrap();
    assert_ne!(files.read(text, 4, 4).unwrap().modified, first.modified);
}

#[test]
fn only_a_regular_file_with_an_absolute_path_is_read_and_a_fifo_is_refused_at_once() {
    let place = Place::new();
    make_fifo(&place.work("pipe"));
    symlink(place.work("pipe"), place.work("link")).unwrap();
    let mut files = place.files();
    let paths = ["pipe", "link", "", "gone"].map(|name| place.work(name));
    in_time(move || {
        for path in paths.iter().map(|path| path.to_str().unwrap()) {
            let read = files.read(path, 0, 8);
            assert!(matches!(read, Err(IpcError::InvalidParams(_))), "{read:?}");
        }
        for path in ["Cargo.toml", "", "a\0b"] {
            let read = files.read(path, 0, 8);
            assert!(matches!(read, Err(IpcError::InvalidParams(_))), "{read:?}");
        }
    });
}

#[test]
fn a_stored_file_is_private_and_alone_in_its_directory() {
    let place = Place::new();
    let mut files = place.files();
    let id = begin(&mut files, "画面 1.png");
    let last = files.store(part(PartOf::Unfinished(id), 5, b" end", true));
    let Ok(Stored::Finished(path)) = last else {
        panic!("{last:?}");
    };
    let path = PathBuf::from(path);
    assert!(path.is_absolute());
    assert_eq!(path.file_name().unwrap(), "画面 1.png");
    assert_eq!(fs::read(&path).unwrap(), b"start end");
    assert_eq!(mode(&path), 0o600);
    let directory = path.parent().unwrap();
    assert_eq!(mode(directory), 0o700);
    assert_eq!(directory.parent().unwrap(), place.temporary());

    let namesake = store(&mut files, "画面 1.png");
    assert_ne!(namesake, path);
    drop(files);
    assert!(path.exists() && namesake.exists());
}

#[test]
fn a_part_out_of_order_ends_its_file() {
    let place = Place::new();
    let mut files = place.files();
    for offset in [0, 4, 6] {
        let id = begin(&mut files, "f");
        for _ in 0..2 {
            let wrong = files.store(part(PartOf::Unfinished(id), offset, b"x", true));
            assert!(
                matches!(wrong, Err(IpcError::InvalidParams(_))),
                "{wrong:?}"
            );
            assert!(place.stored().is_empty());
        }
    }
    let wrong = files.store(part(new_file("f"), 1, b"x", true));
    assert!(matches!(wrong, Err(IpcError::InvalidParams(_))));
    assert!(place.stored().is_empty());
}

#[test]
fn a_file_holds_at_most_64_mib() {
    let place = Place::new();
    let mut files = place.files();
    let id = begin(&mut files, "big");
    let rest = vec![0; MAX_STORED_FILE_BYTES as usize - 5];
    let full = files.store(part(PartOf::Unfinished(id), 5, &rest, false));
    assert_eq!(full.unwrap(), Stored::Unfinished(id));
    let over = files.store(part(
        PartOf::Unfinished(id),
        MAX_STORED_FILE_BYTES,
        b"x",
        true,
    ));
    assert!(matches!(over, Err(IpcError::PayloadTooLarge)), "{over:?}");
    assert!(place.stored().is_empty());
}

#[test]
fn a_connection_has_at_most_four_unfinished_files() {
    let place = Place::new();
    let mut files = place.files();
    let begun = ["a", "b", "c", "d"].map(|name| begin(&mut files, name));
    let fifth = files.store(part(new_file("e"), 0, b"", false));
    assert!(matches!(fifth, Err(IpcError::LimitReached(_))), "{fifth:?}");
    assert_eq!(place.stored().len(), 4);

    let last = files.store(part(PartOf::Unfinished(begun[1]), 5, b"", true));
    assert!(matches!(last, Ok(Stored::Finished(_))), "{last:?}");
    begin(&mut files, "e");
    drop(files);
    assert_eq!(place.stored().len(), 1);
}

#[test]
fn only_stale_files_that_were_stored_here_are_removed_and_no_link_is_followed() {
    let place = Place::new();
    let mut files = place.files();
    let stale = store(&mut files, "stale");
    let generated = || place.temporary().join(generated_name());
    let own = || {
        let directory = generated();
        make_private_directory(&directory);
        directory
    };
    let left_empty = own();
    let mut directory_of = |name| store(&mut files, name).parent().unwrap().to_owned();

    let elsewhere = place.work("elsewhere");
    make_private_directory(&elsewhere);
    let precious = elsewhere.join("precious");
    write_private(&precious, "precious");
    let linked_directory = generated();
    symlink(&elsewhere, &linked_directory).unwrap();
    let holds_a_link = own();
    symlink(&precious, holds_a_link.join("link")).unwrap();
    let holds_a_directory = own();
    fs::create_dir(holds_a_directory.join("directory")).unwrap();
    let holds_more = directory_of("one");
    write_private(&holds_more.join("two"), "");
    let holds_another_file = directory_of("file");
    fs::set_permissions(
        holds_another_file.join("file"),
        PermissionsExt::from_mode(0o644),
    )
    .unwrap();
    let open_to_others = directory_of("file");
    fs::set_permissions(&open_to_others, PermissionsExt::from_mode(0o755)).unwrap();
    let other_name = place.temporary().join("other");
    make_private_directory(&other_name);
    write_private(&other_name.join("file"), "");
    let no_directory = generated();
    write_private(&no_directory, "");

    let now = SystemTime::now();
    remove_stale_files(&place.temporary(), now + TEMP_PNG_MAX_AGE / 2);
    assert!(stale.exists() && left_empty.exists());

    remove_stale_files(&place.temporary(), now + TEMP_PNG_MAX_AGE * 2);
    assert!(!stale.parent().unwrap().exists());
    assert!(!left_empty.exists());
    assert_eq!(fs::read(&precious).unwrap(), b"precious");
    assert!(fs::symlink_metadata(&linked_directory).is_ok());
    assert!(fs::symlink_metadata(holds_a_link.join("link")).is_ok());
    assert!(holds_a_directory.join("directory").exists());
    assert!(holds_more.join("one").exists() && holds_more.join("two").exists());
    assert!(open_to_others.join("file").exists());
    assert!(other_name.join("file").exists());
    assert!(holds_another_file.join("file").exists());
    assert!(no_directory.exists());
}

#[test]
fn a_directory_that_only_shares_the_prefix_is_kept() {
    let place = Place::new();
    let random = "0123456789abcdef0123456789abcdef";
    let names = [
        "backup".to_owned(),
        String::new(),
        random[1..].to_owned(),
        format!("{random}0"),
        random.to_uppercase(),
        format!("{}g", &random[1..]),
    ];
    let kept = names.map(|name| {
        let directory = place.temporary().join(format!("{DIRECTORY_PREFIX}{name}"));
        make_private_directory(&directory);
        let file = directory.join("file");
        write_private(&file, "precious");
        make_stale(&file);
        file
    });
    store(&mut place.files(), "new");
    for file in kept {
        assert_eq!(fs::read(&file).unwrap(), b"precious", "{}", file.display());
    }
}

#[test]
fn a_stored_file_whose_directory_was_renamed_is_kept() {
    let place = Place::new();
    for prefix in ["backup-", "0", ""] {
        let stored = store(&mut place.files(), "f");
        make_stale(&stored);
        let directory = stored.parent().unwrap();
        let name = directory.file_name().unwrap().to_str().unwrap();
        let id = name.strip_prefix(DIRECTORY_PREFIX).unwrap();
        let id = if prefix.is_empty() { &id[1..] } else { id };
        let renamed = directory.with_file_name(format!("{DIRECTORY_PREFIX}{prefix}{id}"));
        fs::rename(directory, &renamed).unwrap();
        store(&mut place.files(), "new");
        assert_eq!(fs::read(renamed.join("f")).unwrap(), b"content");
    }
}

#[test]
fn a_directory_replaced_by_a_link_during_the_cleaning_loses_nothing_elsewhere() {
    let place = Place::new();
    let elsewhere = place.work("elsewhere");
    make_private_directory(&elsewhere);
    write_private(&elsewhere.join("f"), "precious");
    make_stale(&elsewhere.join("f"));
    let stored = store(&mut place.files(), "f");
    make_stale(&stored);
    let path = stored.parent().unwrap().to_owned();
    let now = SystemTime::now();

    let cleaned = StoreDirectory::open_unless_in_use(path.clone());
    let cleaned = cleaned.unwrap().unwrap();
    let content = cleaned.stale_content(now).unwrap().unwrap();
    put_a_link_in_place_of(&path, &elsewhere, &place.work("moved"));
    assert!(cleaned.stale_content(now).unwrap().is_none());
    assert!(cleaned.remove_with(&content).is_err());

    assert_eq!(fs::read(elsewhere.join("f")).unwrap(), b"precious");
    assert!(!place.work("moved/f").exists());
}

#[test]
fn an_unfinished_file_whose_directory_is_replaced_by_a_link_loses_nothing_elsewhere() {
    let place = Place::new();
    let elsewhere = place.work("elsewhere");
    make_private_directory(&elsewhere);
    write_private(&elsewhere.join("f"), "precious");
    for finish in [true, false] {
        let mut files = place.files();
        let id = begin(&mut files, "f");
        let moved = place.work(&format!("moved-{finish}"));
        let directory = place.stored().pop().unwrap();
        put_a_link_in_place_of(&directory, &elsewhere, &moved);
        if finish {
            let last = files.store(part(PartOf::Unfinished(id), 5, b" end", true));
            assert!(matches!(last, Err(IpcError::Internal(_))), "{last:?}");
        }
        drop(files);
        assert_eq!(fs::read(elsewhere.join("f")).unwrap(), b"precious");
        assert!(!moved.join("f").exists());
        fs::remove_file(&directory).unwrap();
    }
}

#[test]
fn a_file_that_replaces_an_unfinished_one_is_kept_and_not_answered_as_stored() {
    let place = Place::new();
    let mut files = place.files();
    let id = begin(&mut files, "f");
    let path = place.stored().pop().unwrap().join("f");
    fs::rename(&path, place.work("moved")).unwrap();
    write_private(&path, "precious");
    let last = files.store(part(PartOf::Unfinished(id), 5, b" end", true));
    assert!(matches!(last, Err(IpcError::Internal(_))), "{last:?}");
    assert_eq!(fs::read(&path).unwrap(), b"precious");
}

#[test]
fn a_file_that_replaces_a_stored_one_outlives_the_cleaning_however_old_it_is() {
    for finish in [true, false] {
        let place = Place::new();
        let mut files = place.files();
        let path = if finish {
            store(&mut files, "f")
        } else {
            begin(&mut files, "f");
            place.stored().pop().unwrap().join("f")
        };
        fs::rename(&path, place.work("moved")).unwrap();
        write_private(&path, "precious");
        make_stale(&path);
        drop(files);
        store(&mut place.files(), "new");
        assert_eq!(fs::read(&path).unwrap(), b"precious");
    }
}

#[test]
fn a_file_that_changes_between_the_check_and_the_removal_is_kept_in_its_place() {
    type Change = fn(&Path, &Path);
    let changes: [Change; 3] = [
        |path, moved| {
            fs::rename(path, moved).unwrap();
            write_private(path, "precious");
        },
        |path, moved| {
            write_private(moved, "precious");
            fs::rename(moved, path).unwrap();
        },
        |path, _| write_private(path, "precious"),
    ];
    for change in changes {
        let place = Place::new();
        let stored = store(&mut place.files(), "f");
        make_stale(&stored);
        let directory = stored.parent().unwrap();
        let cleaned = StoreDirectory::open_unless_in_use(directory.to_owned());
        let cleaned = cleaned.unwrap().unwrap();
        let content = cleaned.stale_content(SystemTime::now()).unwrap().unwrap();
        change(&stored, &place.work("other"));
        assert!(cleaned.remove_with(&content).is_err());
        assert_eq!(fs::read(&stored).unwrap(), b"precious");
        assert_eq!(fs::read_dir(directory).unwrap().count(), 1);
    }
}

#[test]
fn a_file_left_by_a_noa_that_ended_in_the_transfer_is_removed_when_it_is_stale() {
    let place = Place::new();
    let mut files = place.files();
    let id = begin(&mut files, "f");
    let directory = place.stored().pop().unwrap();
    let mut ended = files.unfinished.remove(&id).unwrap();
    ended.finished = true;
    drop(ended);
    make_stale(&directory.join("f"));
    store(&mut files, "new");
    assert!(!directory.exists());
}

#[test]
fn a_file_in_transfer_outlives_the_cleaning_however_slow_it_is() {
    for end in [&b" end"[..], b""] {
        let place = Place::new();
        let (mut slow, mut other) = (place.files(), place.files());
        let id = begin(&mut slow, "slow");
        make_stale(&place.stored().pop().unwrap().join("slow"));
        store(&mut other, "another");
        let last = slow.store(part(PartOf::Unfinished(id), 5, end, true));
        let Ok(Stored::Finished(path)) = last else {
            panic!("{last:?}");
        };
        store(&mut other, "another");
        assert_eq!(fs::read(path).unwrap(), [b"start", end].concat());
    }
}

#[test]
fn a_new_file_removes_the_stale_ones() {
    let place = Place::new();
    let mut files = place.files();
    let stale = store(&mut files, "stale");
    make_stale(&stale);
    let kept = store(&mut files, "kept");
    store(&mut files, "another");
    assert!(!stale.exists());
    assert!(kept.exists());
}

#[test]
fn file_work_needs_no_lock_of_the_terminal_or_of_the_listing() {
    let place = Place::new();
    let pane = place.pane();
    fs::write(place.work("f"), "content").unwrap();
    let mut files = place.files_of(&pane);
    let path = place.work("f").to_str().unwrap().to_owned();
    let _terminal = pane.terminal.lock();
    let _shared = pane.shared.lock();
    in_time(move || {
        assert_eq!(files.read(&path, 0, 16).unwrap().bytes, b"content");
        store(&mut files, "f");
    });
}

#[test]
fn only_the_backend_of_a_remote_device_opens_files() {
    let place = Place::new();
    let pane = place.pane();
    let backend = |viewer| AppIpcBackend {
        shared: pane.shared.clone(),
        events: Arc::new(|event| panic!("{event:?} reached the main thread")),
        pending: Arc::default(),
        next_request: Arc::default(),
        timeline: None,
        widgets: None,
        clients: OpenSessions::new(Arc::new(|_| true)),
        viewer,
    };
    assert!(backend(None).open_files().is_none());

    let device = ViewerDevice::new("office-mbp".parse().unwrap(), &Arc::new(()));
    fs::write(place.work("f"), "content").unwrap();
    let mut files = backend(Some(device)).open_files().unwrap();
    let file = files.stat(pane.id, "f").unwrap().unwrap();
    assert_eq!(files.read(&file.path, 0, 16).unwrap().bytes, b"content");
}

struct Backend {
    shared: Arc<Mutex<IpcShared>>,
    home: OsString,
    temporary: PathBuf,
}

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
        Some(Box::new(RemoteFiles::within(
            self.shared.clone(),
            Some(self.home.clone()),
            self.temporary.clone(),
        )))
    }
}

fn serve(place: &Place, pane: &Pane) -> (ServerHandle, String) {
    let scopes = ScopeSet::from_strings(["input"]);
    let server = Server::start_for_client(
        "office-mbp".to_owned(),
        ServerConfig {
            port: 0,
            bind_addr: ServerConfig::DEFAULT_BIND_ADDR,
            token: TOKEN.to_owned(),
            allowed_scopes: scopes,
            hello_deadline: DEADLINE,
            handshake_timeout: DEADLINE,
            max_connections: ServerConfig::DEFAULT_MAX_CONNECTIONS,
        },
        Arc::new(Backend {
            shared: pane.shared.clone(),
            home: place.0.join("home").into_os_string(),
            temporary: place.temporary(),
        }),
        Broadcaster::new(),
    )
    .unwrap();
    let url = format!("ws://127.0.0.1:{}/", server.port());
    (server, url)
}

fn connect(url: &str) -> Client {
    Client::connect(url, TOKEN, ScopeSet::from_strings(["input"])).unwrap()
}

#[test]
fn a_file_of_one_mebibyte_goes_to_the_host_and_back() {
    let place = Place::new();
    let pane = place.pane();
    let (_server, url) = serve(&place, &pane);
    let mut client = connect(&url);
    assert!(client.has_capability(CAPABILITY_HOST_FILES_V1));
    let content: Vec<u8> = (0..1024 * 1024).map(|at| (at * 31 % 251) as u8).collect();

    let path = client.store_file("/here/screen.png", &content[..]).unwrap();
    assert!(path.ends_with("/screen.png"), "{path}");
    let found = client.stat_file(pane.id, &path).unwrap().unwrap();
    assert_eq!(found.path, path);
    assert_eq!(found.size, content.len() as u64);
    assert!(!found.open_refused);
    assert!(client.read_whole_file(&path, found.size).unwrap() == content);

    let too_large = client.read_whole_file(&path, found.size - 1);
    assert!(matches!(too_large, Err(FileTransferError::TooLarge { .. })));
}

#[test]
fn a_connection_that_ends_in_the_middle_leaves_no_file() {
    const TWO_PARTS_AND_A_BIT: u64 = 200 * 1024;
    let place = Place::new();
    let (server, _) = serve(&place, &place.pane());
    let relay = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let url = format!("ws://127.0.0.1:{}/", relay.local_addr().unwrap().port());
    let storing = std::thread::spawn(move || {
        let content = vec![0; 1024 * 1024];
        connect(&url).store_file("cut.bin", &content[..])
    });
    let (viewer, _) = relay.accept().unwrap();
    let host = TcpStream::connect(("127.0.0.1", server.port())).unwrap();
    let answers = (host.try_clone().unwrap(), viewer.try_clone().unwrap());
    std::thread::spawn(move || io::copy(&mut &answers.0, &mut &answers.1));
    io::copy(&mut (&viewer).take(TWO_PARTS_AND_A_BIT), &mut &host).unwrap();
    assert_eq!(place.stored().len(), 1);

    host.shutdown(Shutdown::Both).unwrap();
    viewer.shutdown(Shutdown::Both).unwrap();
    assert!(storing.join().unwrap().is_err());
    let deadline = Instant::now() + DEADLINE;
    while !place.stored().is_empty() {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
}
