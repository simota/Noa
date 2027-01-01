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
use crate::events::UserEvent;
use crate::io_thread::RawAttachTap;
use crate::ipc_bridge::{
    AppIpcBackend, IpcActionKind, IpcActionReply, IpcAttachPane, IpcPendingTable,
};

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
        let set_clipboard = Box::new(|_| panic!("the clipboard was set"));
        RemoteFiles::within(
            pane.shared.clone(),
            Some(home),
            self.temporary(),
            set_clipboard,
        )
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

    for uri in ["file://", "file://localhost"] {
        assert_eq!(
            stat(&format!("{uri}{}", relative.path)),
            Some(relative.clone())
        );
    }
    let of_another_host = format!("file://evil-remote-host{}", relative.path);
    assert_eq!(stat(&of_another_host), None);

    pane.terminal.lock().cwd = None;
    assert_eq!(files.stat(pane.id, "src/main.rs").unwrap(), None);
    assert!(matches!(
        files.stat(pane.id + 1, "src/main.rs"),
        Err(IpcError::UnknownPane)
    ));
}

#[test]
fn a_file_has_one_path_however_it_is_written() {
    let place = Place::new();
    let pane = place.pane();
    fs::create_dir_all(place.work("src/deep")).unwrap();
    fs::write(place.work("src/f"), "in src").unwrap();
    fs::write(place.work("f"), "in work, longer").unwrap();
    symlink(place.work("src/deep"), place.work("link")).unwrap();
    let mut files = place.files_of(&pane);
    let mut stat = |path: &str| files.stat(pane.id, path).unwrap().unwrap();
    let plain = stat("src/f");
    for path in ["./src/f", "src/./f", "src//f", "src/../src/f"] {
        assert_eq!(stat(path), plain, "{path}");
    }
    let behind_the_link = stat("link/../f");
    assert_eq!(behind_the_link.size, 6);
    assert_eq!(
        behind_the_link.path,
        place.work("link/../f").to_str().unwrap()
    );
}

#[test]
fn a_stat_tells_where_the_links_on_the_way_lead() {
    let place = Place::new();
    let pane = place.pane();
    fs::create_dir_all(place.work("app")).unwrap();
    fs::create_dir_all(place.work("lib/src")).unwrap();
    symlink(place.work("lib/src"), place.work("app/shared")).unwrap();
    let mut files = place.files_of(&pane);
    let link = place.work("app/shared");
    let found = files.stat(pane.id, link.to_str().unwrap());
    let found = found.unwrap().unwrap();
    assert_eq!(found.path, link.to_str().unwrap());
    let real = place.0.canonicalize().unwrap().join("work/lib/src");
    assert_eq!(found.real_path.as_deref(), real.to_str());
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
fn a_file_sent_in_one_part_needs_a_place_among_the_unfinished_and_keeps_none() {
    let place = Place::new();
    let mut files = place.files();
    for name in ["a", "b", "c"] {
        begin(&mut files, name);
    }
    store(&mut files, "whole");
    begin(&mut files, "d");
    let whole = files.store(part(new_file("whole"), 0, b"content", true));
    assert!(matches!(whole, Err(IpcError::LimitReached(_))), "{whole:?}");
    assert_eq!(place.stored().len(), 5);
}

#[test]
fn an_unfinished_file_takes_nothing_else_with_it() {
    let place = Place::new();
    let mut files = place.files();
    begin(&mut files, "f");
    let directory = place.stored().pop().unwrap();
    fs::write(directory.join("other"), "precious").unwrap();
    drop(files);
    assert!(!directory.join("f").exists());
    assert_eq!(fs::read(directory.join("other")).unwrap(), b"precious");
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
    let clipboard = noa_ipc::CAPABILITY_CLIPBOARD_IMAGE_V1;
    assert!(backend(None).open_files().is_none());
    assert!(!backend(None).capabilities().contains(&clipboard));

    let device = ViewerDevice::new("office-mbp".parse().unwrap(), &Arc::new(()));
    fs::write(place.work("f"), "content").unwrap();
    let backend = backend(Some(device));
    let offers_its_clipboard = backend.capabilities().contains(&clipboard);
    assert_eq!(offers_its_clipboard, cfg!(target_os = "macos"));
    let mut files = backend.open_files().unwrap();
    let file = files.stat(pane.id, "f").unwrap().unwrap();
    assert_eq!(files.read(&file.path, 0, 16).unwrap().bytes, b"content");
}

#[test]
fn the_image_is_set_by_the_main_thread_of_the_host() {
    let place = Place::new();
    let pane = place.pane();
    let image = [PNG_SIGNATURE, b"pixels"].concat();
    let pending = IpcPendingTable::default();
    let main_thread = {
        let (pending, image) = (pending.clone(), image.clone());
        move |event| {
            let UserEvent::IpcAction { request_id } = event else {
                panic!("{event:?}");
            };
            let asked = pending.lock().remove(&request_id).unwrap();
            let IpcActionKind::SetClipboardImage { png } = asked.action else {
                panic!("another action");
            };
            assert_eq!(png, image);
            asked.reply.send(Ok(IpcActionReply::Ok)).is_ok()
        }
    };
    let device = ViewerDevice::new("office-mbp".parse().unwrap(), &Arc::new(()));
    let backend = AppIpcBackend {
        shared: pane.shared.clone(),
        events: Arc::new(main_thread),
        pending,
        next_request: Arc::default(),
        timeline: None,
        widgets: None,
        clients: OpenSessions::new(Arc::new(|_| true)),
        viewer: Some(device),
    };
    let mut files = backend.open_files().unwrap();
    let Stored::Finished(path) = files
        .store(part(new_file("image.png"), 0, &image, true))
        .unwrap()
    else {
        panic!("the only part ends the file");
    };
    files.set_clipboard_image(&path).unwrap();
    fs::remove_dir_all(Path::new(&path).parent().unwrap()).unwrap();
}

struct Backend {
    shared: Arc<Mutex<IpcShared>>,
    home: OsString,
    temporary: PathBuf,
    clipboard: Arc<Mutex<Vec<Vec<u8>>>>,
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
        let clipboard = Arc::clone(&self.clipboard);
        Some(Box::new(RemoteFiles::within(
            self.shared.clone(),
            Some(self.home.clone()),
            self.temporary.clone(),
            Box::new(move |png| {
                clipboard.lock().push(png);
                Ok(())
            }),
        )))
    }
}

fn serve(place: &Place, pane: &Pane) -> (ServerHandle, String) {
    serve_with_clipboard(place, pane, Arc::default())
}

fn serve_with_clipboard(
    place: &Place,
    pane: &Pane,
    clipboard: Arc<Mutex<Vec<Vec<u8>>>>,
) -> (ServerHandle, String) {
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
            clipboard,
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
fn only_a_png_this_connection_stored_goes_on_the_clipboard() {
    let place = Place::new();
    let clipboard = Arc::<Mutex<Vec<Vec<u8>>>>::default();
    let (_server, url) = serve_with_clipboard(&place, &place.pane(), clipboard.clone());
    let (mut client, mut other) = (connect(&url), connect(&url));
    let image = [PNG_SIGNATURE, b"pixels"].concat();
    let stored = client.store_file("image.png", &image[..]).unwrap();
    let text = client.store_file("image.png", &b"no image"[..]).unwrap();
    let not_stored = place.work("own.png");
    fs::write(&not_stored, &image).unwrap();

    let beside_it = format!("{stored}/../image.png");
    for path in [not_stored.to_str().unwrap(), &beside_it, &text, ""] {
        let refused = client.set_clipboard_image(path);
        assert!(refused.is_err(), "{path} was taken");
    }
    let of_another_connection = other.set_clipboard_image(&stored).unwrap_err();
    assert!(
        of_another_connection
            .to_string()
            .contains("this connection did not store it"),
        "{of_another_connection}"
    );
    assert!(clipboard.lock().is_empty());

    client.set_clipboard_image(&stored).unwrap();
    assert_eq!(*clipboard.lock(), [image]);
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

#[test]
fn a_pane_that_no_listing_has_tells_its_own_directory_as_it_is_now() {
    let place = Place::new();
    let pane = place.pane();
    let float = {
        let terminal = noa_grid::Terminal::new(noa_core::GridSize::new(80, 24));
        let terminal = Arc::new(Mutex::new(terminal));
        let (input, _typed) = crate::io_thread::input_channel();
        let attach = IpcAttachPane::new(terminal.clone(), RawAttachTap::default(), input);
        let mut shared = pane.shared.lock();
        shared.attach_panes.insert((10, 2), attach);
        Pane {
            id: shared.registry.mint(10, 2),
            terminal,
            shared: pane.shared.clone(),
        }
    };
    let (_server, url) = serve(&place, &pane);
    let mut client = connect(&url);
    assert!(pane.shared.lock().panels.is_empty());
    let mut directory_of = |pane: &Pane| {
        let found = client.stat_file(pane.id, ".").unwrap()?;
        assert_eq!(found.kind, HostFileKind::Directory);
        Some(PathBuf::from(found.path))
    };

    assert_eq!(directory_of(&float), None);
    for name in ["with spaces", "日本語"] {
        let directory = place.work(name);
        fs::create_dir(&directory).unwrap();
        float.terminal.lock().cwd = Some(directory.to_str().unwrap().to_owned());
        assert_eq!(directory_of(&float), Some(directory));
    }
    assert_eq!(directory_of(&pane), Some(place.0.join("work")));
}
