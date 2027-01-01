//! Files of the host over a real socket (`docs/specs/remote-control.md` §6.2).

use std::collections::HashMap;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use noa_ipc::files::{
    FilePart, MAX_FILE_NAME_BYTES, MAX_FILE_PART_BYTES, MAX_STORED_FILE_BYTES, PartOf, Stored,
    StoredPart,
};
use noa_ipc::widget::base64_encode;
use noa_ipc::{
    Broadcaster, CAPABILITY_HOST_FILES_V1, Client, ClientError, FileTransferError, GridResult,
    HostFile, HostFileKind, HostFiles, IpcBackend, IpcError, PROTOCOL_VERSION, Panel, ScopeSet,
    Server, ServerConfig, ServerHandle, SplitDirection, TextResult, TextSource,
};
use serde_json::{Value, json};
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

const DEADLINE: Duration = Duration::from_secs(60);
const TOKEN: &str = "file-test-token";
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const SCOPE_DENIED: i64 = -32003;
const PAYLOAD_TOO_LARGE: i64 = -32005;

#[derive(Debug, PartialEq)]
enum Asked {
    Stat(u64, String),
    Read {
        offset: u64,
        max_bytes: usize,
    },
    Store {
        offset: u64,
        length: usize,
        last: bool,
    },
    SetClipboardImage(String),
}

struct Gate {
    entered: mpsc::Sender<()>,
    release: mpsc::Receiver<()>,
}

#[derive(Default)]
struct Disk {
    asked: Mutex<Vec<Asked>>,
    versions: Mutex<Vec<Vec<u8>>>,
    stored: Mutex<HashMap<String, Vec<u8>>>,
    gate: Mutex<Option<Gate>>,
    closed: AtomicBool,
}

impl Disk {
    fn holding(versions: impl IntoIterator<Item = Vec<u8>>) -> Arc<Self> {
        Arc::new(Self {
            versions: Mutex::new(versions.into_iter().collect()),
            ..Self::default()
        })
    }

    fn take_asked(&self) -> Vec<Asked> {
        std::mem::take(&mut self.asked.lock().unwrap())
    }
}

struct Files {
    disk: Arc<Disk>,
    unfinished: Option<(String, Vec<u8>)>,
}

impl HostFiles for Files {
    fn stat(&mut self, pane: u64, path: &str) -> Result<Option<HostFile>, IpcError> {
        let asked = Asked::Stat(pane, path.to_owned());
        self.disk.asked.lock().unwrap().push(asked);
        Ok((path != "gone").then(|| host_file(path)))
    }

    fn read(&mut self, _: &str, offset: u64, max_bytes: usize) -> Result<FilePart, IpcError> {
        if let Some(gate) = self.disk.gate.lock().unwrap().take() {
            gate.entered.send(()).unwrap();
            gate.release.recv_timeout(DEADLINE).unwrap();
        }
        let asked = Asked::Read { offset, max_bytes };
        self.disk.asked.lock().unwrap().push(asked);
        let mut versions = self.disk.versions.lock().unwrap();
        if offset > 0 && versions.len() > 1 {
            versions.remove(0);
        }
        let content = &versions[0];
        let start = content.len().min(offset as usize);
        let end = content.len().min(start + max_bytes);
        Ok(FilePart {
            bytes: content[start..end].to_vec(),
            modified: versions.len().to_string(),
            size: content.len() as u64,
        })
    }

    fn store(&mut self, part: StoredPart) -> Result<Stored, IpcError> {
        self.disk.asked.lock().unwrap().push(Asked::Store {
            offset: part.offset,
            length: part.bytes.len(),
            last: part.last,
        });
        let (name, mut content) = match part.file {
            PartOf::New(name) => (name.as_str().to_owned(), Vec::new()),
            PartOf::Unfinished(7) => self.unfinished.take().unwrap(),
            PartOf::Unfinished(id) => panic!("no file {id} was begun"),
        };
        content.extend(part.bytes);
        if part.last {
            let path = format!("/stored/{name}");
            self.disk.stored.lock().unwrap().insert(name, content);
            return Ok(Stored::Finished(path));
        }
        self.unfinished = Some((name, content));
        Ok(Stored::Unfinished(7))
    }

    fn set_clipboard_image(&mut self, stored: &str) -> Result<(), IpcError> {
        let asked = Asked::SetClipboardImage(stored.to_owned());
        self.disk.asked.lock().unwrap().push(asked);
        let is_stored = stored.starts_with("/stored/");
        is_stored
            .then_some(())
            .ok_or_else(|| IpcError::InvalidParams(format!("{stored} was not stored here")))
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        self.disk.closed.store(true, Ordering::SeqCst);
    }
}

fn host_file(path: &str) -> HostFile {
    HostFile {
        kind: HostFileKind::File,
        open_refused: path.ends_with(".sh"),
        path: format!("/work/{path}"),
        real_path: (path == "link").then(|| "/real/file".to_owned()),
        size: 12,
    }
}

struct Backend(Option<Arc<Disk>>);

impl IpcBackend for Backend {
    fn list_panels(&self) -> Arc<Vec<Panel>> {
        Arc::new(Vec::new())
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
        let disk = self.0.clone()?;
        Some(Box::new(Files {
            disk,
            unfinished: None,
        }))
    }
}

struct Host(ServerHandle);

impl Host {
    fn start(disk: Option<&Arc<Disk>>) -> Self {
        let config = ServerConfig {
            port: 0,
            bind_addr: ServerConfig::DEFAULT_BIND_ADDR,
            token: TOKEN.into(),
            allowed_scopes: ScopeSet::from_strings(["read", "control", "input", "attach"]),
            hello_deadline: DEADLINE,
            handshake_timeout: DEADLINE,
            max_connections: ServerConfig::DEFAULT_MAX_CONNECTIONS,
        };
        let backend = Arc::new(Backend(disk.cloned()));
        Self(Server::start(config, backend, Broadcaster::new()).unwrap())
    }

    fn url(&self) -> String {
        format!("ws://127.0.0.1:{}/", self.0.port())
    }

    fn client(&self, scopes: &[&str]) -> Client {
        let scopes = ScopeSet::from_strings(scopes.iter().copied());
        Client::connect(&self.url(), TOKEN, scopes).unwrap()
    }

    fn raw(&self, scopes: &[&str]) -> Raw {
        let (socket, _) = tungstenite::connect(self.url()).unwrap();
        let MaybeTlsStream::Plain(stream) = socket.get_ref() else {
            panic!("plain TCP expected");
        };
        stream.set_read_timeout(Some(DEADLINE)).unwrap();
        let mut raw = Raw(socket);
        let hello =
            json!({ "protocolVersion": PROTOCOL_VERSION, "token": TOKEN, "scopes": scopes });
        let reply = raw.call("noa.hello", hello);
        assert!(reply["error"].is_null(), "{reply}");
        raw
    }
}

struct Raw(WebSocket<MaybeTlsStream<std::net::TcpStream>>);

impl Raw {
    fn call(&mut self, method: &str, params: Value) -> Value {
        let request = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
        self.0.send(Message::Text(request.to_string())).unwrap();
        match self.0.read().unwrap() {
            Message::Text(text) => serde_json::from_str(&text).unwrap(),
            other => panic!("unexpected {other:?}"),
        }
    }

    fn code(&mut self, method: &str, params: Value) -> Option<i64> {
        self.call(method, params)["error"]["code"].as_i64()
    }
}

fn pattern(length: usize) -> Vec<u8> {
    (0..length).map(|at| (at * 31 % 251) as u8).collect()
}

fn valid_calls() -> [(&'static str, Value); 3] {
    [
        ("noa.statFile", json!({ "paneId": "1", "path": "a.txt" })),
        (
            "noa.readFile",
            json!({ "path": "/work/a.txt", "offset": 0, "maxBytes": 8 }),
        ),
        (
            "noa.storeFile",
            json!({ "name": "a.txt", "offset": 0, "data": "", "last": true }),
        ),
    ]
}

#[test]
fn the_methods_are_unknown_to_a_server_that_opens_no_files() {
    let host = Host::start(None);
    assert!(
        !host
            .client(&["input"])
            .has_capability(CAPABILITY_HOST_FILES_V1)
    );
    for scopes in [&["input"][..], &["read"][..]] {
        let mut raw = host.raw(scopes);
        for (method, params) in valid_calls() {
            assert_eq!(raw.code(method, params), Some(METHOD_NOT_FOUND), "{method}");
        }
    }
}

#[test]
fn the_methods_need_the_input_scope() {
    let disk = Disk::holding([pattern(4)]);
    let host = Host::start(Some(&disk));
    let mut without = host.raw(&["read", "control", "attach"]);
    for (method, params) in valid_calls() {
        assert_eq!(without.code(method, params), Some(SCOPE_DENIED), "{method}");
        assert_eq!(without.code(method, json!([])), Some(SCOPE_DENIED));
    }
    assert_eq!(disk.take_asked(), []);

    assert!(
        host.client(&["input"])
            .has_capability(CAPABILITY_HOST_FILES_V1)
    );
    let mut with = host.raw(&["input"]);
    for (method, params) in valid_calls() {
        assert_eq!(with.code(method, params), None, "{method}");
    }
    assert_eq!(disk.take_asked().len(), 3);
}

#[test]
fn a_stat_answers_what_the_host_found_or_nothing() {
    let disk = Disk::holding([]);
    let host = Host::start(Some(&disk));
    let mut client = host.client(&["input"]);
    assert_eq!(
        client.stat_file(3, "run.sh").unwrap(),
        Some(host_file("run.sh"))
    );
    assert_eq!(client.stat_file(3, "gone").unwrap(), None);
    assert_eq!(disk.take_asked()[0], Asked::Stat(3, "run.sh".to_owned()));

    let reply = host
        .raw(&["input"])
        .call("noa.statFile", json!({ "paneId": "3", "path": "run.sh" }));
    assert_eq!(
        reply["result"],
        json!({ "file": { "kind": "file", "openRefused": true, "path": "/work/run.sh", "size": 12 } })
    );
    let reply = host
        .raw(&["input"])
        .call("noa.statFile", json!({ "paneId": "3", "path": "link" }));
    assert_eq!(reply["result"]["file"]["realPath"], "/real/file");
}

#[test]
fn a_file_of_one_mebibyte_goes_there_and_back_in_parts() {
    const LENGTH: usize = 1024 * 1024;
    let content = pattern(LENGTH);
    let disk = Disk::holding([content.clone()]);
    let host = Host::start(Some(&disk));
    let mut client = host.client(&["input"]);

    let path = client.store_file("shots/screen.png", &content[..]).unwrap();
    assert_eq!(path, "/stored/screen.png");
    assert!(disk.stored.lock().unwrap()["screen.png"] == content);
    let parts = LENGTH / MAX_FILE_PART_BYTES;
    let expected: Vec<Asked> = (0..parts)
        .map(|part| Asked::Store {
            offset: (part * MAX_FILE_PART_BYTES) as u64,
            length: MAX_FILE_PART_BYTES,
            last: part + 1 == parts,
        })
        .collect();
    assert_eq!(disk.take_asked(), expected);

    let read = client.read_whole_file("/f", LENGTH as u64).unwrap();
    assert!(read == content);
    let asked = disk.take_asked();
    assert_eq!(asked.len(), parts + 1);
    assert!(asked.iter().all(
        |asked| matches!(asked, Asked::Read { max_bytes, .. } if *max_bytes == MAX_FILE_PART_BYTES)
    ));
}

#[test]
fn an_image_that_was_stored_goes_on_the_clipboard_of_the_host_by_its_path() {
    let disk = Disk::holding([]);
    let host = Host::start(Some(&disk));
    let mut client = host.client(&["input"]);
    let path = client.store_file("image.png", &b"png"[..]).unwrap();
    disk.take_asked();

    client.set_clipboard_image(&path).unwrap();
    assert_eq!(disk.take_asked(), [Asked::SetClipboardImage(path.clone())]);
    let reply = host
        .raw(&["input"])
        .call("noa.setClipboardImage", json!({ "path": path }));
    assert_eq!(reply["result"], json!({}));

    let refused = client.set_clipboard_image("/etc/hosts").unwrap_err();
    assert!(
        matches!(&refused, ClientError::Rpc { code: INVALID_PARAMS, message }
            if message == "/etc/hosts was not stored here"),
        "{refused:?}"
    );
}

#[test]
fn the_clipboard_is_reached_where_files_are_stored_and_with_the_same_scope() {
    let image = || json!({ "path": "/stored/image.png" });
    let no_files = Host::start(None);
    let unknown = no_files
        .raw(&["input"])
        .code("noa.setClipboardImage", image());
    assert_eq!(unknown, Some(METHOD_NOT_FOUND));

    let disk = Disk::holding([]);
    let host = Host::start(Some(&disk));
    let mut without = host.raw(&["read", "control", "attach"]);
    let denied = without.code("noa.setClipboardImage", image());
    assert_eq!(denied, Some(SCOPE_DENIED));
    let mut with = host.raw(&["input"]);
    for malformed in [json!([]), json!({}), json!({ "path": 1 })] {
        let code = with.code("noa.setClipboardImage", malformed);
        assert_eq!(code, Some(INVALID_PARAMS));
    }
    assert_eq!(disk.take_asked(), []);
}

#[test]
fn an_empty_file_goes_there_and_back() {
    let disk = Disk::holding([Vec::new()]);
    let host = Host::start(Some(&disk));
    let mut client = host.client(&["input"]);
    assert_eq!(
        client.store_file("empty", io::empty()).unwrap(),
        "/stored/empty"
    );
    assert!(disk.stored.lock().unwrap()["empty"].is_empty());
    assert!(client.read_whole_file("/empty", 0).unwrap().is_empty());
}

#[test]
fn a_file_that_changes_while_it_is_read_is_read_again_once() {
    let (old, new, newest) = (pattern(100_000), vec![1; 100_000], vec![2; 100_000]);

    let disk = Disk::holding([old.clone(), new.clone()]);
    let host = Host::start(Some(&disk));
    let read = host
        .client(&["input"])
        .read_whole_file("/f", 1 << 20)
        .unwrap();
    assert!(read == new);

    let disk = Disk::holding([old, new, newest]);
    let host = Host::start(Some(&disk));
    let read = host.client(&["input"]).read_whole_file("/f", 1 << 20);
    assert!(matches!(read, Err(FileTransferError::Changing)), "{read:?}");
}

#[test]
fn a_file_that_changes_after_its_only_part_is_read_again() {
    let disk = Disk::holding([b"old".to_vec(), b"new".to_vec()]);
    let host = Host::start(Some(&disk));
    let read = host.client(&["input"]).read_whole_file("/f", 3).unwrap();
    assert_eq!(read, b"new");
}

#[test]
fn a_file_over_the_limit_is_refused_after_one_part() {
    let disk = Disk::holding([pattern(200_000)]);
    let host = Host::start(Some(&disk));
    let read = host.client(&["input"]).read_whole_file("/f", 199_999);
    assert!(matches!(
        read,
        Err(FileTransferError::TooLarge { limit: 199_999 })
    ));
    assert_eq!(disk.take_asked().len(), 1);
}

#[test]
fn nothing_is_sent_of_a_file_that_is_too_large_or_cannot_be_read() {
    struct Broken;
    impl io::Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("the disk is gone"))
        }
    }
    let disk = Disk::holding([]);
    let host = Host::start(Some(&disk));
    let mut client = host.client(&["input"]);
    let too_large = io::Read::take(io::repeat(0), MAX_STORED_FILE_BYTES + 1);
    assert!(matches!(
        client.store_file("big", too_large),
        Err(FileTransferError::TooLarge {
            limit: MAX_STORED_FILE_BYTES
        })
    ));
    let broken = io::Read::chain(&b"start"[..], Broken);
    assert!(matches!(
        client.store_file("broken", broken),
        Err(FileTransferError::Source(_))
    ));
    assert_eq!(disk.take_asked(), []);
}

#[test]
fn no_further_part_is_sent_once_the_file_is_not_wanted() {
    let content = pattern(3 * MAX_FILE_PART_BYTES);
    let disk = Disk::holding([]);
    let host = Host::start(Some(&disk));
    let mut client = host.client(&["input"]);
    let asked = std::cell::Cell::new(0);
    let is_wanted = || asked.replace(asked.get() + 1) == 0;
    let stored = client.store_file_while("large", &content[..], is_wanted);
    assert!(matches!(stored, Err(FileTransferError::Source(_))));
    assert_eq!(disk.take_asked().len(), 1);
    assert!(disk.stored.lock().unwrap().is_empty());
}

#[test]
fn a_name_that_is_not_one_of_a_file_is_refused() {
    let disk = Disk::holding([]);
    let host = Host::start(Some(&disk));
    let mut raw = host.raw(&["input"]);
    let mut store = |name: &str| {
        let params = json!({ "name": name, "offset": 0, "data": "", "last": true });
        raw.code("noa.storeFile", params)
    };
    let too_long = "n".repeat(MAX_FILE_NAME_BYTES + 1);
    for name in ["", ".", "..", "/", "a/b", "../a", "a/", "a\0b", &too_long] {
        assert_eq!(store(name), Some(INVALID_PARAMS), "{name:?}");
    }
    assert_eq!(disk.take_asked(), []);
    let longest = "n".repeat(MAX_FILE_NAME_BYTES);
    for name in ["...", ".hidden", "画面 1.png", &longest] {
        assert_eq!(store(name), None, "{name:?}");
    }

    let mut client = host.client(&["input"]);
    for name in ["", "dir/", "dir/..", "/"] {
        let stored = client.store_file(name, io::empty());
        assert!(
            matches!(
                stored,
                Err(FileTransferError::Request(ClientError::Rpc {
                    code: INVALID_PARAMS,
                    ..
                }))
            ),
            "{name:?}: {stored:?}"
        );
    }
}

#[test]
fn a_part_over_64_kib_or_malformed_is_refused() {
    let disk = Disk::holding([pattern(MAX_FILE_PART_BYTES * 2)]);
    let host = Host::start(Some(&disk));
    let mut raw = host.raw(&["input"]);
    let mut part = |bytes: usize| {
        let data = base64_encode(&pattern(bytes));
        let params = json!({ "name": "f", "offset": 0, "data": data, "last": true });
        raw.code("noa.storeFile", params)
    };
    for bytes in [MAX_FILE_PART_BYTES + 1, MAX_FILE_PART_BYTES + 3] {
        assert_eq!(part(bytes), Some(PAYLOAD_TOO_LARGE));
    }
    assert_eq!(part(MAX_FILE_PART_BYTES), None);
    disk.take_asked();

    for params in [
        json!({ "offset": 0, "data": "", "last": true }),
        json!({ "name": "f", "fileId": "7", "offset": 0, "data": "", "last": true }),
        json!({ "name": "f", "offset": -1, "data": "", "last": true }),
        json!({ "name": "f", "offset": 0, "data": "*", "last": true }),
        json!({ "name": "f", "offset": 0, "data": "" }),
        json!(["f", null, 0, "", true]),
    ] {
        let code = raw.code("noa.storeFile", params.clone());
        assert_eq!(code, Some(INVALID_PARAMS), "{params}");
    }
    assert_eq!(disk.take_asked(), []);

    let params = json!({ "path": "/f", "offset": 0, "maxBytes": u64::MAX });
    let reply = raw.call("noa.readFile", params);
    let expected = base64_encode(&pattern(MAX_FILE_PART_BYTES * 2)[..MAX_FILE_PART_BYTES]);
    assert!(reply["result"]["data"] == expected);
}

#[test]
fn a_slow_disk_stops_no_other_connection() {
    let disk = Disk::holding([pattern(10)]);
    let (entered_tx, entered) = mpsc::channel();
    let (release, release_rx) = mpsc::channel();
    *disk.gate.lock().unwrap() = Some(Gate {
        entered: entered_tx,
        release: release_rx,
    });
    let host = Host::start(Some(&disk));
    let mut reader = host.client(&["input"]);
    let mut other = host.client(&["read", "input"]);
    std::thread::scope(|scope| {
        let reading = scope.spawn(move || reader.read_whole_file("/f", 10));
        entered.recv_timeout(DEADLINE).unwrap();
        assert!(other.list_panels().unwrap().is_empty());
        assert!(other.stat_file(1, "a.txt").unwrap().is_some());
        release.send(()).unwrap();
        assert!(reading.join().unwrap().unwrap() == pattern(10));
    });
}

#[test]
fn the_files_of_a_connection_are_dropped_with_it() {
    let disk = Disk::holding([]);
    let host = Host::start(Some(&disk));
    let mut raw = host.raw(&["input"]);
    let params = json!({ "name": "f", "offset": 0, "data": "AAAA", "last": false });
    let reply = raw.call("noa.storeFile", params);
    assert_eq!(reply["result"], json!({ "fileId": "7" }));
    assert!(!disk.closed.load(Ordering::SeqCst));
    drop(raw);
    let deadline = Instant::now() + DEADLINE;
    while !disk.closed.load(Ordering::SeqCst) {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert!(disk.stored.lock().unwrap().is_empty());
}
