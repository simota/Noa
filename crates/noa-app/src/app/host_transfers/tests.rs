use std::collections::HashMap;
use std::fs;

use crossbeam_channel::{Receiver, Sender, unbounded};
use noa_ipc::backend::{AttachSeed, GridResult, IpcBackend, PaneRef, TextResult, WindowRef};
use noa_ipc::files::{FilePart, MAX_STORED_FILE_BYTES, PartOf, Stored, StoredPart};
use noa_ipc::{AttachOutputSender, Broadcaster, HostFile, HostFiles, IpcError};
use parking_lot::Condvar;
use winit::keyboard::KeyCode;

use super::super::operating_side::tests::{HostTab, open_pane};
use super::*;
use crate::clipboard::PasteContents;
use crate::remote_attach::device_tests::{
    FakeLink, ForwardedServer, PATIENCE, attach_over_ipc, wait_until,
};
use crate::remote_attach::{
    RemoteAttachState, RemoteConnectionHandle, RemotePaneIdentity, RemoteTarget,
};

const TOKEN: &str = "token-of-transfers";
const PANE: PaneRef = 7;
const OTHER_PANE: PaneRef = 8;

#[derive(Clone, Debug, PartialEq)]
enum Arrived {
    Stored(String, usize),
    OnTheClipboard(String),
    Input(String),
}

fn stored(name: &str, length: usize) -> Arrived {
    Arrived::Stored(name.to_owned(), length)
}

fn input(text: &str) -> Arrived {
    Arrived::Input(text.to_owned())
}

fn on_the_clipboard(path: &str) -> Arrived {
    Arrived::OnTheClipboard(path.to_owned())
}

#[derive(Default)]
struct Host {
    arrived: Mutex<Vec<Arrived>>,
    outputs: Mutex<Vec<AttachOutputSender>>,
    takes_parts_below: Mutex<usize>,
    takes_files_again: Condvar,
    asked_to_store: Mutex<usize>,
    refusal: Mutex<Option<String>>,
    has_no_clipboard_for_images: Mutex<bool>,
    may_change_the_clipboard: Mutex<()>,
    may_read_input: Mutex<()>,
    refuses_images: Mutex<bool>,
    length_on_the_clipboard: Mutex<Option<usize>>,
    lengths_seen_by_ctrl_v: Mutex<Vec<Option<usize>>>,
}

impl Host {
    fn arrived(&self) -> Vec<Arrived> {
        self.arrived.lock().clone()
    }

    fn typed(&self) -> String {
        let arrived = self.arrived();
        let typed = arrived.iter().filter_map(|arrived| match arrived {
            Arrived::Input(text) => Some(text.as_str()),
            _ => None,
        });
        typed.collect()
    }

    fn take_files(&self, takes_files: bool) {
        self.take_parts_below(if takes_files { usize::MAX } else { 0 });
    }

    fn take_parts_below(&self, length: usize) {
        *self.takes_parts_below.lock() = length;
        self.takes_files_again.notify_all();
    }

    fn type_in(&self, bytes: &[u8]) {
        let typed = String::from_utf8(bytes.to_vec()).unwrap();
        for _ in bytes.iter().filter(|byte| **byte == CTRL_V) {
            let seen = *self.length_on_the_clipboard.lock();
            self.lengths_seen_by_ctrl_v.lock().push(seen);
        }
        let mut arrived = self.arrived.lock();
        if let Some(Arrived::Input(text)) = arrived.last_mut() {
            text.push_str(&typed);
        } else {
            arrived.push(Arrived::Input(typed));
        }
    }
}

struct FilesOfOneConnection {
    host: Arc<Host>,
    unfinished: Option<(String, usize)>,
    stored: HashMap<String, usize>,
}

impl HostFiles for FilesOfOneConnection {
    fn stat(&mut self, _: PaneRef, _: &str) -> Result<Option<HostFile>, IpcError> {
        Err(IpcError::Unsupported("stat"))
    }

    fn read(&mut self, _: &str, _: u64, _: usize) -> Result<FilePart, IpcError> {
        Err(IpcError::Unsupported("read"))
    }

    fn store(&mut self, part: StoredPart) -> Result<Stored, IpcError> {
        *self.host.asked_to_store.lock() += 1;
        let mut limit = self.host.takes_parts_below.lock();
        while part.bytes.len() >= *limit {
            self.host.takes_files_again.wait(&mut limit);
        }
        drop(limit);
        if let Some(refusal) = self.host.refusal.lock().clone() {
            return Err(IpcError::Internal(refusal));
        }
        let (name, before) = match part.file {
            PartOf::New(name) => (name.as_str().to_owned(), 0),
            PartOf::Unfinished(_) => self.unfinished.take().unwrap(),
        };
        let length = before + part.bytes.len();
        if !part.last {
            self.unfinished = Some((name, length));
            return Ok(Stored::Unfinished(1));
        }
        let path = format!("/there/{name}");
        self.stored.insert(path.clone(), length);
        self.host.arrived.lock().push(Arrived::Stored(name, length));
        Ok(Stored::Finished(path))
    }

    fn set_clipboard_image(&mut self, path: &str) -> Result<(), IpcError> {
        let length = self.stored.get(path).copied();
        assert!(length.is_some(), "{path} is of no transfer");
        let _may = self.host.may_change_the_clipboard.lock();
        if *self.host.refuses_images.lock() {
            return Err(IpcError::Internal("busy".to_owned()));
        }
        *self.host.length_on_the_clipboard.lock() = length;
        self.host.arrived.lock().push(on_the_clipboard(path));
        Ok(())
    }
}

struct Served(Arc<Host>);

impl IpcBackend for Served {
    fn list_panels(&self) -> Arc<Vec<noa_ipc::Panel>> {
        Arc::default()
    }

    fn get_text(
        &self,
        _: PaneRef,
        _: noa_ipc::TextSource,
        _: usize,
    ) -> Result<TextResult, IpcError> {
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

    fn split(&self, _: PaneRef, _: noa_ipc::SplitDirection) -> Result<PaneRef, IpcError> {
        Err(IpcError::Unsupported("split"))
    }

    fn close_pane(&self, _: PaneRef) -> Result<(), IpcError> {
        Err(IpcError::Unsupported("close_pane"))
    }

    fn validate_attach(&self, _: PaneRef) -> Result<(), IpcError> {
        Ok(())
    }

    fn open_attach(
        &self,
        _: PaneRef,
        _: u64,
        output: AttachOutputSender,
    ) -> Result<AttachSeed, IpcError> {
        self.0.outputs.lock().push(output);
        Ok(Vec::new().into())
    }

    fn write_attach(&self, pane: PaneRef, _: u64, bytes: &[u8]) -> Result<(), IpcError> {
        let _may = (pane == PANE).then(|| self.0.may_read_input.lock());
        self.0.type_in(bytes);
        Ok(())
    }

    fn resize_pane(&self, _: PaneRef, _: u64, _: u16, _: u16) -> Result<(), IpcError> {
        Ok(())
    }

    fn capabilities(&self) -> Vec<&'static str> {
        let takes_images = !*self.0.has_no_clipboard_for_images.lock();
        takes_images
            .then_some(noa_ipc::CAPABILITY_CLIPBOARD_IMAGE_V1)
            .into_iter()
            .collect()
    }

    fn open_files(&self) -> Option<Box<dyn HostFiles>> {
        Some(Box::new(FilesOfOneConnection {
            host: Arc::clone(&self.0),
            unfinished: None,
            stored: HashMap::new(),
        }))
    }
}

struct Pane {
    connection: RemoteConnectionHandle,
    copied: Vec<u8>,
    copies_read: usize,
    is_bracketed: bool,
    questions: Vec<String>,
    notices: Vec<String>,
}

impl Pane {
    fn attach(link: &Arc<FakeLink>, pane_id: PaneRef) -> Self {
        let target = RemoteTarget::Device {
            device: device(),
            link: link.clone(),
            pane_id,
        };
        let connection = attach_over_ipc(
            target.into(),
            Arc::new(Mutex::new(Terminal::new(GridSize::new(80, 24)))),
            Arc::new(Mutex::new(RemoteAttachState::Detached)),
        );
        wait_until("the pane is attached", || {
            connection.attached_as().is_some()
        });
        Self {
            connection,
            copied: Vec::new(),
            copies_read: 0,
            is_bracketed: false,
            questions: Vec::new(),
            notices: Vec::new(),
        }
    }
}

impl PaneThere for Pane {
    fn attached_as(&self) -> Option<u64> {
        self.connection.attached_as()
    }

    fn has_room_for(&self, length: usize) -> bool {
        self.connection.has_room_for(length)
    }

    fn write(&mut self, bytes: Vec<u8>, until_read: Option<Turn>) {
        let held = until_read.map(|turn| Box::new(turn) as _);
        self.connection.send_input_holding(bytes, held);
    }

    fn asks_before_pasting(&mut self, text: &str) -> bool {
        let asks = crate::input::paste_is_unsafe(text, self.is_bracketed);
        if asks {
            self.questions.push(text.to_owned());
        }
        asks
    }

    fn begin_paste(&mut self, text: &str) -> Option<Vec<u8>> {
        crate::input::encode_paste(text, self.is_bracketed)
    }

    fn copied_image(&mut self) -> Option<Vec<u8>> {
        self.copies_read += 1;
        Some(self.copied.clone())
    }

    fn tell(&mut self, notice: String) {
        self.notices.push(notice);
    }
}

impl HostClipboards {
    fn holds(&self, device: &noa_remote::device::DeviceName, change: i64) -> bool {
        self.of(device).there.lock().shown == Some(change)
    }

    fn may_change(&self, device: &noa_remote::device::DeviceName) -> bool {
        self.of(device).there.lock().turns == 0
    }
}

type Ended = (u64, Result<Vec<String>, String>);

struct Viewer {
    host: Arc<Host>,
    pane: Pane,
    outbox: Outbox,
    clipboards: HostClipboards,
    pane_link: Arc<FakeLink>,
    files_link: Arc<FakeLink>,
    report: Report,
    ended: Receiver<Ended>,
    files_server: ForwardedServer,
    _pane_server: ForwardedServer,
}

impl Viewer {
    fn of_a_host(name: &str) -> Self {
        let host = Arc::<Host>::default();
        host.take_files(true);
        let serve = |what: &str| {
            let server = ForwardedServer::start_as(
                noa_ipc::server::server_instance_id(),
                Arc::new(Served(Arc::clone(&host))),
                Broadcaster::new(),
                &format!("ht-{name}-{what}"),
                TOKEN,
            );
            let link = FakeLink::up(server.socket.to_str().unwrap(), TOKEN);
            (server, link)
        };
        let (pane_server, pane_link) = serve("p");
        let (files_server, files_link) = serve("f");
        let pane = Pane::attach(&pane_link, PANE);
        let (tell, ended): (Sender<Ended>, _) = unbounded();
        Self {
            host,
            pane,
            outbox: Outbox::default(),
            clipboards: HostClipboards::default(),
            pane_link,
            files_link,
            report: Arc::new(move |id, outcome| {
                let _ = tell.send((id, outcome));
            }),
            ended,
            files_server,
            _pane_server: pane_server,
        }
    }

    fn route(&self) -> HostRoute {
        HostRoute {
            device: device(),
            link: self.files_link.clone(),
            clipboard: self.clipboards.of(&device()),
        }
    }

    fn paste(&mut self, contents: Vec<Content>) {
        let errand = Errand::paste(self.route(), contents, self.report.clone());
        self.outbox.send(errand, &mut self.pane);
    }

    fn ctrl_v(&self, change: i64) -> Errand {
        self.ctrl_v_with(change, Some(b"pixels".to_vec()))
    }

    fn ctrl_v_with(&self, change: i64, png: Option<Vec<u8>>) -> Errand {
        let png = png.map(Arc::new);
        let image = CopiedImage { change, png };
        Errand::press_ctrl_v(self.route(), vec![CTRL_V], image, self.report.clone())
    }

    fn press_ctrl_v(&mut self, change: i64) {
        let errand = self.ctrl_v(change);
        self.outbox.send(errand, &mut self.pane);
    }

    fn type_text(&mut self, text: &str) {
        self.outbox
            .type_in(text.as_bytes().to_vec(), &mut self.pane);
    }

    fn hear_an_end(&mut self) {
        let (id, outcome) = self.ended.recv_timeout(PATIENCE).expect("a transfer ends");
        self.outbox.hear(id, outcome, &mut self.pane);
    }

    fn finish(&mut self) {
        let deadline = Instant::now() + PATIENCE;
        while self.outbox.is_busy() {
            assert!(Instant::now() < deadline, "what waits goes on");
            if self.outbox.under_way.is_some() {
                self.hear_an_end();
            } else {
                self.outbox.go_on(&mut self.pane);
                std::thread::yield_now();
            }
        }
    }

    fn wait_for(&self, expected: &[Arrived]) {
        wait_until(&format!("{expected:?}"), || self.host.arrived() == expected);
    }

    fn wait_for_ctrl_v_to_see(&self, lengths: &[usize]) {
        let lengths: Vec<_> = lengths.iter().copied().map(Some).collect();
        wait_until(&format!("⌃V sees {lengths:?}"), || {
            *self.host.lengths_seen_by_ctrl_v.lock() == lengths
        });
    }

    fn stored_lengths(&self) -> Vec<usize> {
        let arrived = self.host.arrived().into_iter();
        let lengths = arrived.filter_map(|arrived| match arrived {
            Arrived::Stored(_, length) => Some(length),
            _ => None,
        });
        lengths.collect()
    }

    fn press_ctrl_v_in_app(&mut self, change: i64, png: Vec<u8>) {
        self.pane.copied = png;
        let (route, report) = (self.route(), self.report.clone());
        let pane = &mut self.pane;
        self.outbox
            .press_ctrl_v(route, vec![CTRL_V], change, report, pane);
    }

    fn paste_a_newer_image_elsewhere(&mut self, older: Vec<u8>, newer: Vec<u8>) {
        self.host.take_parts_below(10);
        self.press_ctrl_v_in_app(5, older);
        self.wait_for_the_host_to_be_asked(1);
        self.press_ctrl_v_elsewhere(6, newer);
        self.wait_for_ctrl_v_to_see(&[6]);
    }

    fn press_ctrl_v_elsewhere(&mut self, change: i64, png: Vec<u8>) {
        let (tell, ended) = unbounded();
        let mut errand = self.ctrl_v_with(change, Some(png));
        errand.report = Arc::new(move |id, outcome| tell.send((id, outcome)).unwrap());
        let mut other_pane = Outbox::default();
        other_pane.send(errand, &mut self.pane);
        let (id, outcome) = ended.recv_timeout(PATIENCE).unwrap();
        other_pane.hear(id, outcome, &mut self.pane);
    }

    fn wait_for_the_host_to_be_asked(&self, times: usize) {
        wait_until("the host is asked to store", || {
            *self.host.asked_to_store.lock() == times
        });
    }
}

impl Drop for Viewer {
    fn drop(&mut self) {
        self.host.take_files(true);
    }
}

fn device() -> noa_remote::device::DeviceName {
    "home-mini".parse().unwrap()
}

struct Directory(PathBuf);

impl Directory {
    fn new() -> Self {
        let name = format!("noa-transfers-{:032x}", rand::random::<u128>());
        let path = std::env::temp_dir().join(name);
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn file(&self, name: &str, content: &str) -> Content {
        let path = self.0.join(name);
        fs::write(&path, content).unwrap();
        Content::File(path)
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_pasted_image_is_stored_there_and_its_path_there_is_pasted() {
    let mut viewer = Viewer::of_a_host("image");
    viewer.paste(vec![Content::Png(b"pixels".to_vec())]);
    viewer.finish();
    viewer.wait_for(&[stored("image.png", 6), input("/there/image.png")]);

    viewer.pane.is_bracketed = true;
    viewer.paste(vec![Content::Png(vec![0; 200_000])]);
    viewer.finish();
    viewer.type_text("!");
    viewer.wait_for(&[
        stored("image.png", 6),
        input("/there/image.png"),
        stored("image.png", 200_000),
        input("\x1b[200~/there/image.png\x1b[201~!"),
    ]);
    assert!(viewer.pane.notices.is_empty());
}

#[test]
fn files_are_pasted_with_their_paths_there_in_order_and_escaped() {
    let here = Directory::new();
    let mut viewer = Viewer::of_a_host("files");
    viewer.paste(vec![here.file("one.txt", "1")]);
    viewer.finish();
    viewer.wait_for(&[stored("one.txt", 1), input("/there/one.txt")]);

    viewer.host.arrived.lock().clear();
    viewer.paste(vec![
        here.file("it's a file.txt", "22"),
        here.file("plain.txt", ""),
        here.file("画面 1.png", "4444"),
    ]);
    viewer.finish();
    viewer.wait_for(&[
        stored("it's a file.txt", 2),
        stored("plain.txt", 0),
        stored("画面 1.png", 4),
        input("'/there/it'\\''s a file.txt' /there/plain.txt '/there/画面 1.png'"),
    ]);
}

#[test]
fn a_folder_is_refused_with_a_notice_and_nothing_goes_there() {
    let here = Directory::new();
    fs::create_dir(here.0.join("src")).unwrap();
    let mut viewer = Viewer::of_a_host("folder");
    viewer.paste(vec![
        here.file("one.txt", "1"),
        Content::File(here.0.join("src")),
    ]);
    viewer.type_text("ls");
    viewer.finish();
    viewer.wait_for(&[input("ls")]);
    assert_eq!(
        viewer.pane.notices,
        ["Nothing was pasted: src is a folder, and only files can go to home-mini."]
    );
}

#[test]
fn ctrl_v_with_an_image_stores_it_sets_the_clipboard_there_and_then_presses_the_key() {
    let first = [
        stored("image.png", 6),
        on_the_clipboard("/there/image.png"),
        input("\x16"),
    ];
    let mut viewer = Viewer::of_a_host("ctrl-v");
    viewer.press_ctrl_v(5);
    viewer.finish();
    viewer.wait_for(&first);
    assert!(viewer.clipboards.holds(&device(), 5));
    assert!(!viewer.clipboards.holds(&"studio".parse().unwrap(), 5));

    viewer.press_ctrl_v(5);
    viewer.finish();
    let mut expected = first.to_vec();
    expected.extend_from_slice(&first[1..]);
    viewer.wait_for(&expected);

    viewer.press_ctrl_v(6);
    viewer.finish();
    expected.extend(first);
    viewer.wait_for(&expected);
}

#[test]
fn ctrl_v_with_an_image_never_reaches_a_host_whose_clipboard_takes_none() {
    let mut viewer = Viewer::of_a_host("no-clipboard");
    *viewer.host.has_no_clipboard_for_images.lock() = true;
    viewer.press_ctrl_v(5);
    viewer.type_text("3j");
    viewer.finish();
    viewer.wait_for(&[input("3j")]);
    assert_eq!(
        viewer.pane.notices,
        ["Nothing was pasted: the clipboard of home-mini takes no images from here."]
    );
    assert!(!viewer.clipboards.holds(&device(), 5));
}

#[test]
fn ctrl_v_with_an_image_that_cannot_be_read_is_told_and_what_waited_goes_on() {
    let mut viewer = Viewer::of_a_host("unreadable");
    let errand = viewer.ctrl_v_with(5, None);
    viewer.outbox.send(errand, &mut viewer.pane);
    viewer.type_text("3j");
    viewer.finish();
    viewer.wait_for(&[input("3j")]);
    assert_eq!(
        viewer.pane.notices,
        ["Nothing was pasted: the copied image cannot be read."]
    );
}

#[test]
fn two_panes_that_send_one_copied_image_at_once_both_find_it() {
    let mut viewer = Viewer::of_a_host("two-panes");
    viewer.host.take_files(false);
    viewer.press_ctrl_v(5);
    viewer.wait_for_the_host_to_be_asked(1);

    let (tell, ended) = unbounded();
    let mut errand = viewer.ctrl_v(5);
    errand.report = Arc::new(move |id, outcome| tell.send((id, outcome)).unwrap());
    let mut other_pane = Outbox::default();
    other_pane.send(errand, &mut viewer.pane);
    viewer.host.take_files(true);
    viewer.finish();
    let (id, outcome) = ended.recv_timeout(PATIENCE).unwrap();
    other_pane.hear(id, outcome, &mut viewer.pane);
    viewer.wait_for_ctrl_v_to_see(&[6, 6]);
}

#[test]
fn another_image_for_the_same_host_does_not_wait_for_a_large_one() {
    let mut viewer = Viewer::of_a_host("two-images");
    viewer.host.take_parts_below(10);
    let large = viewer.ctrl_v_with(5, Some(vec![0; 60]));
    viewer.outbox.send(large, &mut viewer.pane);
    viewer.wait_for_the_host_to_be_asked(1);

    let (tell, ended) = unbounded();
    let mut small = viewer.ctrl_v(6);
    small.report = Arc::new(move |id, outcome| tell.send((id, outcome)).unwrap());
    let mut other_pane = Outbox::default();
    other_pane.send(small, &mut viewer.pane);
    other_pane.type_in(b"b".to_vec(), &mut viewer.pane);
    let (id, outcome) = ended.recv_timeout(PATIENCE).unwrap();
    other_pane.hear(id, outcome, &mut viewer.pane);
    let small_one = [
        stored("image.png", 6),
        on_the_clipboard("/there/image.png"),
        input("\x16b"),
    ];
    viewer.wait_for(&small_one);
    assert!(viewer.clipboards.holds(&device(), 6));
    assert!(
        viewer.ended.is_empty(),
        "the large image is still under way"
    );

    viewer.host.take_files(true);
    viewer.finish();
    let large_one = [
        stored("image.png", 60),
        on_the_clipboard("/there/image.png"),
        input("\x16"),
    ];
    viewer.wait_for(&[small_one, large_one].concat());
    assert!(viewer.clipboards.holds(&device(), 5));
}

#[test]
fn each_ctrl_v_finds_the_image_it_was_pressed_for() {
    let (older, newer) = (vec![0; 60], b"pixels".to_vec());
    let mut viewer = Viewer::of_a_host("own-image");
    viewer.paste_a_newer_image_elsewhere(older, newer.clone());
    viewer.press_ctrl_v_in_app(6, newer);

    viewer.host.take_files(true);
    let (id, outcome) = viewer.ended.recv_timeout(PATIENCE).unwrap();
    let host = Arc::clone(&viewer.host);
    let as_it_is = host.may_change_the_clipboard.lock();
    viewer.outbox.hear(id, outcome, &mut viewer.pane);
    viewer.wait_for_ctrl_v_to_see(&[6, 60]);
    drop(as_it_is);
    viewer.finish();
    viewer.wait_for_ctrl_v_to_see(&[6, 60, 6]);
    assert!(viewer.pane.notices.is_empty());
}

#[test]
fn an_image_that_an_older_one_replaced_is_sent_again_over_a_new_connection() {
    let (older, newer) = (vec![0; 60], b"pixels".to_vec());
    let mut viewer = Viewer::of_a_host("replaced-and-cut");
    viewer.paste_a_newer_image_elsewhere(older, newer.clone());
    viewer.host.take_files(true);
    viewer.finish();
    for stream in viewer.files_server.relayed.lock().iter() {
        let _ = stream.shutdown(std::net::Shutdown::Both);
    }

    viewer.press_ctrl_v_in_app(6, newer);
    viewer.finish();
    viewer.wait_for_ctrl_v_to_see(&[6, 60, 6]);
    assert_eq!(viewer.stored_lengths(), [6, 60, 6]);
    assert!(viewer.pane.notices.is_empty());
}

#[test]
fn ctrl_v_behind_a_transfer_is_held_with_its_image() {
    let mut viewer = Viewer::of_a_host("held-image");
    viewer.press_ctrl_v_in_app(5, vec![0; 5]);
    viewer.finish();
    viewer.host.take_parts_below(10);
    viewer.paste(vec![Content::Png(vec![0; 60])]);
    viewer.press_ctrl_v_in_app(5, vec![0; 5]);
    viewer.press_ctrl_v_elsewhere(6, vec![0; 6]);
    viewer.wait_for_ctrl_v_to_see(&[5, 6]);

    viewer.host.take_files(true);
    viewer.finish();
    viewer.wait_for_ctrl_v_to_see(&[5, 6, 5]);
}

#[test]
fn one_image_pressed_twice_in_a_row_goes_over_once() {
    let mut viewer = Viewer::of_a_host("twice");
    viewer.host.take_files(false);
    viewer.press_ctrl_v_in_app(5, vec![0; 5]);
    viewer.press_ctrl_v_in_app(5, vec![0; 5]);
    viewer.host.take_files(true);
    viewer.finish();
    viewer.press_ctrl_v_in_app(5, vec![0; 5]);
    viewer.finish();
    viewer.wait_for_ctrl_v_to_see(&[5, 5, 5]);
    assert_eq!(viewer.stored_lengths(), [5]);
}

#[test]
fn ctrl_v_finds_its_image_whatever_the_host_copied_meanwhile() {
    let mut viewer = Viewer::of_a_host("copied-there");
    viewer.press_ctrl_v_in_app(5, vec![0; 5]);
    viewer.finish();
    viewer.wait_for_ctrl_v_to_see(&[5]);

    *viewer.host.length_on_the_clipboard.lock() = Some(99);
    viewer.press_ctrl_v_in_app(5, vec![0; 5]);
    viewer.finish();
    viewer.wait_for_ctrl_v_to_see(&[5, 5]);
    assert_eq!(viewer.stored_lengths(), [5]);
}

#[test]
fn an_image_whose_connection_was_lost_is_stored_anew() {
    let mut viewer = Viewer::of_a_host("stored-and-cut");
    viewer.press_ctrl_v_in_app(5, vec![0; 5]);
    viewer.finish();
    viewer.wait_for_ctrl_v_to_see(&[5]);
    for stream in viewer.files_server.relayed.lock().iter() {
        let _ = stream.shutdown(std::net::Shutdown::Both);
    }

    *viewer.host.length_on_the_clipboard.lock() = Some(99);
    viewer.press_ctrl_v_in_app(5, vec![0; 5]);
    viewer.finish();
    viewer.wait_for_ctrl_v_to_see(&[5, 5]);
    assert_eq!(viewer.stored_lengths(), [5, 5]);
    assert!(viewer.pane.notices.is_empty());
}

#[test]
fn presses_that_wait_share_one_copy_of_their_image() {
    let mut viewer = Viewer::of_a_host("one-copy");
    viewer.host.take_files(false);
    viewer.paste(vec![Content::Png(Vec::new())]);
    for (change, copies_read) in [(5, 1), (5, 1), (6, 2), (5, 2), (6, 2)] {
        viewer.press_ctrl_v_in_app(change, vec![0; change as usize]);
        assert_eq!(viewer.pane.copies_read, copies_read);
    }
    viewer.host.take_files(true);
    viewer.finish();
    viewer.wait_for_ctrl_v_to_see(&[5, 5, 6, 5, 6]);
}

#[test]
fn no_other_pane_changes_the_clipboard_there_before_the_key_is_sent() {
    let viewer = Viewer::of_a_host("one-step");
    let (mut outbox, mut pane) = outbox_that_waits_for_room(None);
    pane.room = 5;
    outbox.go_on(&mut pane);
    outbox.send(viewer.ctrl_v(5), &mut pane);
    let (id, outcome) = viewer.ended.recv_timeout(PATIENCE).unwrap();
    let is_free = || viewer.clipboards.may_change(&device());
    assert!(!is_free());
    outbox.hear(id, outcome, &mut pane);
    assert_eq!(pane.written, "abcde");
    assert!(!is_free());
    pane.room = 1;
    outbox.go_on(&mut pane);
    assert_eq!(pane.written, "abcde\x16");
    assert!(is_free());
}

#[test]
fn no_other_pane_changes_the_clipboard_there_before_the_key_is_read() {
    for typed_before in [1, 5 << 20] {
        let mut viewer = Viewer::of_a_host("slow-input");
        let mut other_pane = Pane::attach(&viewer.pane_link, OTHER_PANE);
        let host = Arc::clone(&viewer.host);
        let reads_no_input = host.may_read_input.lock();
        viewer.type_text(&"a".repeat(typed_before));
        viewer.press_ctrl_v_in_app(5, vec![0; 5]);
        viewer.finish();

        let (tell, ended) = unbounded();
        let mut newer = viewer.ctrl_v_with(6, Some(vec![0; 6]));
        newer.report = Arc::new(move |id, outcome| tell.send((id, outcome)).unwrap());
        let mut other_outbox = Outbox::default();
        other_outbox.send(newer, &mut other_pane);
        wait_until("both images are stored", || {
            viewer.stored_lengths() == [5, 6]
        });
        if typed_before == 1 {
            wait_until("the key has left", || viewer.pane.has_room_for(8 << 20));
        }
        assert!(!viewer.clipboards.may_change(&device()));

        drop(reads_no_input);
        let (id, outcome) = ended.recv_timeout(PATIENCE).unwrap();
        other_outbox.hear(id, outcome, &mut other_pane);
        viewer.wait_for_ctrl_v_to_see(&[5, 6]);
    }
}

#[test]
fn a_key_that_is_never_read_lets_other_panes_go_on_once_its_connection_ends() {
    let mut viewer = Viewer::of_a_host("unread-key");
    let host = Arc::clone(&viewer.host);
    let _reads_no_input = host.may_read_input.lock();
    viewer.press_ctrl_v_in_app(5, vec![0; 5]);
    viewer.finish();
    assert!(!viewer.clipboards.may_change(&device()));
    viewer.pane_link.go_down();
    wait_until("the clipboard is given back", || {
        viewer.clipboards.may_change(&device())
    });
}

#[test]
fn a_press_that_is_stopped_before_its_key_lets_other_panes_go_on() {
    let mut viewer = Viewer::of_a_host("stopped-press");
    viewer.press_ctrl_v(5);
    let ended = viewer.ended.recv_timeout(PATIENCE).unwrap();
    assert_eq!(ended.1, Ok(Vec::new()));
    viewer
        .outbox
        .press(Some(ESCAPE), vec![ESCAPE], &mut viewer.pane);
    viewer.press_ctrl_v_elsewhere(6, vec![0; 60]);
    viewer.wait_for_ctrl_v_to_see(&[60]);
}

#[test]
fn an_image_stays_there_while_a_program_reads_it() {
    let mut viewer = Viewer::of_a_host("stays");
    viewer.press_ctrl_v_in_app(5, vec![0; 5]);
    viewer.finish();
    let pressed_again = Instant::now();
    viewer.press_ctrl_v_in_app(5, vec![0; 5]);
    viewer.press_ctrl_v_in_app(6, vec![0; 6]);
    viewer.finish();
    assert!(pressed_again.elapsed() >= courier::TIME_TO_READ_AN_IMAGE);
    viewer.wait_for_ctrl_v_to_see(&[5, 5, 6]);
}

#[test]
fn an_image_counts_as_gone_once_a_change_of_the_clipboard_there_fails() {
    let mut viewer = Viewer::of_a_host("unsure");
    viewer.press_ctrl_v_in_app(5, vec![0; 5]);
    viewer.finish();
    *viewer.host.refuses_images.lock() = true;
    viewer.press_ctrl_v_in_app(6, vec![0; 6]);
    viewer.finish();
    assert_eq!(
        viewer.pane.notices,
        ["Nothing was pasted: home-mini refused image.png: internal error: busy"]
    );
    for change in [5, 6] {
        assert!(!viewer.clipboards.holds(&device(), change));
    }
    viewer.wait_for_ctrl_v_to_see(&[5]);
}

#[test]
fn only_the_connection_of_the_image_stored_last_outlasts_its_press() {
    let mut viewer = Viewer::of_a_host("one-connection-stays");
    let connections = Arc::strong_count(&viewer.host);
    viewer.paste_a_newer_image_elsewhere(vec![0; 60], b"pixels".to_vec());
    viewer.host.take_files(true);
    viewer.finish();
    wait_until("the other connections end", || {
        Arc::strong_count(&viewer.host) == connections + 1
    });
}

#[test]
fn pastes_that_wait_arrive_whole_however_much_they_are_together() {
    let mut viewer = Viewer::of_a_host("large-pastes");
    viewer.host.take_files(false);
    viewer.paste(vec![Content::Png(Vec::new())]);
    let paste = |letter: &str| letter.repeat(5 << 20);
    viewer.type_text(&paste("a"));
    viewer.type_text(&paste("b"));
    viewer.type_text("\r");
    viewer.host.take_files(true);
    viewer.finish();

    let all_input = ["/there/image.png", &paste("a"), &paste("b"), "\r"].concat();
    wait_until("all input", || {
        viewer.host.typed().len() >= all_input.len() || viewer.pane.attached_as().is_none()
    });
    assert!(viewer.host.typed() == all_input);
    assert!(viewer.pane.attached_as().is_some());
    assert_eq!(viewer.host.outputs.lock().len(), 1);
    assert!(viewer.pane.notices.is_empty());
}

#[test]
fn what_is_typed_and_pasted_meanwhile_follows_in_order() {
    let here = Directory::new();
    let mut viewer = Viewer::of_a_host("order");
    viewer.host.take_files(false);
    viewer.paste(vec![here.file("a.txt", "a")]);
    viewer.type_text(" b");
    viewer.type_text("c ");
    viewer.type_text("\x1b[200~text\x1b[201~");
    viewer.paste(vec![here.file("d.txt", "d")]);
    viewer.type_text(" ");
    viewer.press_ctrl_v(1);
    viewer.type_text("\r");
    viewer.wait_for_the_host_to_be_asked(1);
    viewer.pane.write(b"\x1b[<0;1;1M".to_vec(), None);
    viewer.wait_for(&[input("\x1b[<0;1;1M")]);

    viewer.host.arrived.lock().clear();
    viewer.host.take_files(true);
    viewer.finish();
    viewer.type_text("z");
    let all_input = "/there/a.txt bc \x1b[200~text\x1b[201~/there/d.txt \x16\rz";
    wait_until("all input in order", || viewer.host.typed() == all_input);
    let mut arrived = viewer.host.arrived();
    let after_the_clipboard = arrived.pop();
    assert!(
        matches!(&after_the_clipboard, Some(Arrived::Input(text)) if text.ends_with("\x16\rz")),
        "{after_the_clipboard:?}"
    );
    arrived.retain(|arrived| !matches!(arrived, Arrived::Input(_)));
    assert_eq!(
        arrived,
        [
            stored("a.txt", 1),
            stored("d.txt", 1),
            stored("image.png", 6),
            on_the_clipboard("/there/image.png"),
        ]
    );
}

#[test]
fn more_keys_than_the_connection_queues_wait_without_a_loss() {
    let mut viewer = Viewer::of_a_host("many-keys");
    viewer.host.take_files(false);
    viewer.paste(vec![Content::Png(Vec::new())]);
    let typed: String = (0..2000)
        .map(|at| char::from(b'a' + at as u8 % 26))
        .collect();
    for key in typed.split_inclusive(|_| true) {
        viewer.type_text(key);
    }
    viewer.host.take_files(true);
    viewer.finish();
    viewer.wait_for(&[
        stored("image.png", 0),
        input(&format!("/there/image.png{typed}")),
    ]);
}

#[test]
fn ctrl_c_or_escape_ends_the_transfer_and_drops_what_waits() {
    for (name, key, arrives) in [("ctrl-c", CTRL_C, "\x03next"), ("esc", ESCAPE, "next")] {
        let mut viewer = Viewer::of_a_host(name);
        viewer.host.take_files(false);
        viewer.paste(vec![Content::Png(b"pixels".to_vec())]);
        viewer.type_text("waiting");
        viewer.press_ctrl_v(1);
        viewer.wait_for_the_host_to_be_asked(1);

        let is_used_up = viewer.outbox.press(Some(key), vec![key], &mut viewer.pane);
        assert_eq!(is_used_up, key == ESCAPE);
        assert!(!viewer.outbox.is_busy());
        viewer.type_text("next");
        viewer.wait_for(&[input(arrives)]);

        viewer.hear_an_end();
        viewer.type_text("!");
        viewer.wait_for(&[input(&format!("{arrives}!"))]);
        assert!(viewer.pane.notices.is_empty(), "{:?}", viewer.pane.notices);
        assert!(!viewer.clipboards.holds(&device(), 1));

        let is_used_up = viewer.outbox.press(Some(key), vec![key], &mut viewer.pane);
        assert!(!is_used_up, "without a transfer the key is an ordinary one");
    }
}

#[test]
fn a_failure_is_told_and_what_waited_goes_on() {
    let here = Directory::new();
    let mut viewer = Viewer::of_a_host("failure");
    let fails = |viewer: &mut Viewer, contents: Vec<Content>, reason: &str| {
        viewer.host.arrived.lock().clear();
        viewer.pane.notices.clear();
        viewer.paste(contents);
        viewer.type_text("typed");
        viewer.finish();
        viewer.wait_for(&[input("typed")]);
        assert_eq!(
            viewer.pane.notices,
            [format!("Nothing was pasted: {reason}")]
        );
    };
    let image = || vec![Content::Png(b"pixels".to_vec())];

    let large = here.0.join("large.bin");
    let file = fs::File::create(&large).unwrap();
    file.set_len(MAX_STORED_FILE_BYTES + 1).unwrap();
    let large = Content::File(large);
    fails(&mut viewer, vec![large], "large.bin is larger than 64 MiB.");
    assert_eq!(*viewer.host.asked_to_store.lock(), 0);

    let refusal = "cannot store the file: No space left on device";
    *viewer.host.refusal.lock() = Some(refusal.to_owned());
    let told = format!("home-mini refused image.png: internal error: {refusal}");
    fails(&mut viewer, image(), &told);
    *viewer.host.refusal.lock() = None;

    viewer.files_link.go_down();
    fails(&mut viewer, image(), "home-mini is not connected.");
}

#[test]
fn a_connection_that_is_lost_ends_the_transfer_with_a_notice() {
    let mut viewer = Viewer::of_a_host("lost");
    viewer.host.take_files(false);
    viewer.press_ctrl_v(1);
    viewer.type_text("typed");
    viewer.wait_for_the_host_to_be_asked(1);
    for stream in viewer.files_server.relayed.lock().iter() {
        stream.shutdown(std::net::Shutdown::Both).unwrap();
    }
    viewer.finish();
    viewer.wait_for(&[input("typed")]);
    assert_eq!(
        viewer.pane.notices,
        ["Nothing was pasted: the connection to home-mini was lost."]
    );
    assert!(!viewer.clipboards.holds(&device(), 1));
}

#[test]
fn input_for_an_attachment_that_ended_reaches_no_later_one() {
    let mut viewer = Viewer::of_a_host("attachment");
    viewer.host.take_files(false);
    viewer.paste(vec![Content::Png(b"pixels".to_vec())]);
    viewer.type_text("old");
    let socket = viewer._pane_server.socket.clone();
    viewer.pane_link.go_down();
    wait_until("the pane is away", || viewer.pane.attached_as().is_none());
    viewer.pane_link.come_up(socket, TOKEN);
    wait_until("the pane is back", || viewer.pane.attached_as().is_some());

    viewer.type_text("new");
    viewer.host.take_files(true);
    viewer.hear_an_end();
    viewer.type_text("!");
    wait_until("only the new input", || viewer.host.typed() == "new!");
    assert_eq!(
        viewer.pane.notices,
        ["Nothing was pasted: the connection was lost."]
    );
}

#[test]
fn nothing_is_sent_for_a_pane_that_is_not_attached() {
    let mut viewer = Viewer::of_a_host("away");
    viewer.pane_link.go_down();
    wait_until("the pane is away", || viewer.pane.attached_as().is_none());
    viewer.paste(vec![Content::Png(b"pixels".to_vec())]);
    assert!(!viewer.outbox.is_busy());
    assert_eq!(
        viewer.pane.notices,
        ["Nothing was pasted: home-mini is not connected."]
    );
}

#[test]
fn a_transfer_ends_with_its_pane() {
    let mut viewer = Viewer::of_a_host("closed");
    viewer.host.take_files(false);
    for (times, shuts_down) in [(1, true), (2, false)] {
        let mut surface = surface_of("device:home-mini");
        let errand = Errand::paste(
            viewer.route(),
            vec![Content::Png(Vec::new())],
            viewer.report.clone(),
        );
        surface.outbox().unwrap().send(errand, &mut viewer.pane);
        viewer.wait_for_the_host_to_be_asked(times);
        if shuts_down {
            surface.shutdown();
            assert!(!surface.outbox().unwrap().is_busy());
        } else {
            drop(surface);
        }
        let (_, outcome) = viewer.ended.recv_timeout(PATIENCE).unwrap();
        assert!(outcome.is_err());
    }
}

#[test]
fn a_transfer_says_once_that_it_lasts() {
    let here = Directory::new();
    let mut viewer = Viewer::of_a_host("slow");
    viewer.host.take_files(false);
    let shown = |viewer: &mut Viewer| {
        let started = Instant::now();
        let due = viewer.outbox.next_notice().unwrap();
        assert!(due <= started + SLOW_AFTER);
        assert_eq!(viewer.outbox.take_notice(due - SLOW_AFTER), None);
        let notice = viewer.outbox.take_notice(due).unwrap();
        assert_eq!(viewer.outbox.take_notice(due + SLOW_AFTER), None);
        assert_eq!(viewer.outbox.next_notice(), None);
        notice
    };
    viewer.paste(vec![here.file("a.txt", "a")]);
    viewer.paste(vec![here.file("b.txt", "b"), here.file("c.txt", "c")]);
    viewer.press_ctrl_v(1);
    assert_eq!(
        shown(&mut viewer),
        "Sending a.txt to home-mini. Esc stops it."
    );
    viewer.host.take_files(true);
    viewer.hear_an_end();
    assert_eq!(
        shown(&mut viewer),
        "Sending 2 files to home-mini. Esc stops it."
    );
    viewer.hear_an_end();
    assert_eq!(
        shown(&mut viewer),
        "Sending the copied image to home-mini. Esc stops it."
    );
    viewer.hear_an_end();
    assert_eq!(viewer.outbox.next_notice(), None);
}

#[test]
fn what_waits_goes_on_only_after_the_answer_about_an_unsafe_path() {
    let here = Directory::new();
    for (name, agrees) in [("agreed", true), ("declined", false)] {
        let mut viewer = Viewer::of_a_host(name);
        viewer.paste(vec![here.file("two\nlines", "")]);
        viewer.hear_an_end();
        viewer.type_text("typed");
        let path = "'/there/two\nlines'";
        assert_eq!(viewer.pane.questions, [path]);
        viewer.wait_for(&[stored("two\nlines", 0)]);

        let agreed = agrees.then_some(path);
        assert!(viewer.outbox.hear_answer(agreed, &mut viewer.pane));
        assert!(!viewer.outbox.hear_answer(agreed, &mut viewer.pane));
        let arrives = if agrees {
            "'/there/two\rlines'typed"
        } else {
            "typed"
        };
        viewer.wait_for(&[stored("two\nlines", 0), input(arrives)]);
    }
}

#[derive(Default)]
struct NarrowPane {
    attached_as: Option<u64>,
    room: usize,
    written: String,
    notices: Vec<String>,
}

impl PaneThere for NarrowPane {
    fn attached_as(&self) -> Option<u64> {
        self.attached_as
    }

    fn has_room_for(&self, length: usize) -> bool {
        length <= self.room
    }

    fn write(&mut self, bytes: Vec<u8>, _: Option<Turn>) {
        self.room -= bytes.len();
        self.written.push_str(std::str::from_utf8(&bytes).unwrap());
    }

    fn asks_before_pasting(&mut self, _: &str) -> bool {
        false
    }

    fn begin_paste(&mut self, text: &str) -> Option<Vec<u8>> {
        Some(text.into())
    }

    fn copied_image(&mut self) -> Option<Vec<u8>> {
        None
    }

    fn tell(&mut self, notice: String) {
        self.notices.push(notice);
    }
}

fn outbox_that_waits_for_room(then: Option<Errand>) -> (Outbox, NarrowPane) {
    let mut outbox = Outbox {
        attached_as: Some(1),
        ..Outbox::default()
    };
    for input in ["abc", "de"] {
        outbox.waiting.push_back(Waiting::Input(input.into(), None));
    }
    outbox.waiting.extend(then.map(Waiting::Errand));
    let pane = NarrowPane {
        attached_as: Some(1),
        ..NarrowPane::default()
    };
    (outbox, pane)
}

#[test]
fn input_goes_on_whole_and_in_order_as_the_connection_has_room() {
    let (mut outbox, mut pane) = outbox_that_waits_for_room(None);
    assert!(!outbox.press(Some(ESCAPE), vec![ESCAPE], &mut pane));
    for (room, written) in [(2, ""), (4, "abc"), (2, "abcde"), (1, "abcde\x1b")] {
        assert!(outbox.is_busy());
        pane.room = room;
        outbox.go_on(&mut pane);
        assert_eq!(pane.written, written);
    }
    assert!(!outbox.is_busy());
}

#[test]
fn escape_ends_a_transfer_that_waits_behind_input() {
    let viewer = Viewer::of_a_host("behind-input");
    let (mut outbox, mut pane) = outbox_that_waits_for_room(Some(viewer.ctrl_v(1)));
    assert!(outbox.press(Some(ESCAPE), vec![ESCAPE], &mut pane));
    assert!(!outbox.is_busy());
    assert_eq!(pane.written, "");
}

#[test]
fn input_that_waits_for_room_reaches_no_later_attachment() {
    let (mut outbox, mut pane) = outbox_that_waits_for_room(None);
    pane.attached_as = Some(2);
    pane.room = 100;
    outbox.go_on(&mut pane);
    assert!(!outbox.is_busy());
    assert_eq!(pane.written, "");
    assert_eq!(
        pane.notices,
        ["The connection was lost before all input was sent."]
    );
}

fn surface_of(endpoint: &str) -> Surface {
    let size = GridSize::new(80, 24);
    let identity = RemotePaneIdentity {
        endpoint: endpoint.to_owned(),
        pane_id: PANE,
        cached_title: None,
        server_instance: None,
    };
    Surface::new(
        Arc::new(Mutex::new(Terminal::new(size))),
        SurfaceTransport::Remote(RemoteSurfaceTransport::detached(identity)),
        size,
        PaneRectApp::new(0, 0, 0, 0),
        Arc::default(),
        Arc::default(),
        Arc::default(),
    )
}

#[test]
fn only_a_pane_of_a_device_sends_what_is_pasted() {
    assert!(surface_of("device:home-mini").outbox().is_some());
    assert!(surface_of("server.local:61771").outbox().is_none());

    let mut tab = HostTab::default();
    let size = GridSize::new(80, 24);
    let id = PaneId::alloc();
    let _pane = open_pane(id, size, &mut tab, &Mutex::default());
    assert!(tab.surfaces.get_mut(&id).unwrap().outbox().is_none());
}

#[test]
fn only_files_and_images_are_sent_and_text_is_pasted_at_once() {
    let paths = vec![PathBuf::from("/a"), PathBuf::from("/b")];
    assert_eq!(
        Content::of_a_paste(PasteContents::FileUrls(paths)),
        Ok(vec![Content::File("/a".into()), Content::File("/b".into())])
    );
    assert_eq!(
        Content::of_a_paste(PasteContents::Image(vec![1])),
        Ok(vec![Content::Png(vec![1])])
    );
    for other in [
        || PasteContents::Text("ls".to_owned()),
        || PasteContents::Empty,
    ] {
        assert_eq!(Content::of_a_paste(other()), Err(other()));
    }
}

#[test]
fn a_key_is_known_by_what_it_sends_under_every_keyboard_protocol() {
    let byte = |key: Key, code: KeyCode, modifiers: ModifiersState, kitty_flags: u8| {
        let encode = |kitty_flags| {
            crate::input::encode_key_with_modes(
                &key,
                Some(&key),
                Some(PhysicalKey::Code(code)),
                None,
                modifiers,
                false,
                false,
                false,
                kitty_flags,
                false,
                false,
                true,
                false,
            )
        };
        let sent = encode(kitty_flags).unwrap();
        byte_of_key(&sent, modifiers, || encode(0))
    };
    let letter = |letter: &str| Key::Character(letter.into());
    let (none, ctrl) = (ModifiersState::empty(), ModifiersState::CONTROL);
    for flags in [0, 1, 0b11111] {
        assert_eq!(byte(letter("v"), KeyCode::KeyV, ctrl, flags), Some(CTRL_V));
        assert_eq!(byte(letter("c"), KeyCode::KeyC, ctrl, flags), Some(CTRL_C));
        let escape = byte(Key::Named(NamedKey::Escape), KeyCode::Escape, none, flags);
        assert_eq!(escape, Some(ESCAPE));
        let up = byte(Key::Named(NamedKey::ArrowUp), KeyCode::ArrowUp, none, flags);
        assert_eq!(up, None);
    }
    let with_alt = ctrl | ModifiersState::ALT;
    assert_eq!(byte(letter("v"), KeyCode::KeyV, with_alt, 1), None);
}
