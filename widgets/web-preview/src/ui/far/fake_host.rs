use std::collections::HashMap;
use std::io;
use std::net::{Shutdown, TcpStream};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use noa_ipc::files::{FilePart, PartOf, Stored, StoredPart};
use noa_ipc::{
    Attr, Broadcaster, GridResult, HostFile, HostFileKind, HostFiles, IpcBackend, IpcError, Panel,
    PanelAgent, Row, ScopeSet, Server, ServerConfig, ServerHandle, Span, SplitDirection,
    TextResult, TextSource, WireId,
};
use tempfile::TempDir;

type Answer<T> = std::result::Result<T, IpcError>;

const RULE: &str = "────────────────────────────────";

#[derive(Default)]
pub struct Desk {
    pub files: Mutex<HashMap<String, Vec<u8>>>,
    pub claimed_size: Mutex<Option<u64>>,
    pub reads: Mutex<Vec<String>>,
    pub stored: Mutex<Vec<(String, Vec<u8>)>>,
    pub panels: Mutex<Vec<Panel>>,
    pub typed: Mutex<Vec<(u64, String)>>,
    pub parts: Mutex<usize>,
    pub links: Mutex<HashMap<String, String>>,
    pub tells_no_real_path: Mutex<bool>,
    pub connections: Mutex<usize>,
    is_held: Mutex<bool>,
    let_go: Condvar,
}

impl Desk {
    pub fn has_worktrees(&self, tops: impl IntoIterator<Item = &'static str>) {
        let marks = tops.into_iter().map(|top| (format!("{top}/.git"), vec![]));
        self.files.lock().unwrap().extend(marks);
    }

    pub fn hold(&self) {
        *self.is_held.lock().unwrap() = true;
    }

    pub fn let_go(&self) {
        *self.is_held.lock().unwrap() = false;
        self.let_go.notify_all();
    }

    fn wait_while_held(&self) {
        let held = self.is_held.lock().unwrap();
        drop(self.let_go.wait_while(held, |held| *held).unwrap());
    }
}

pub fn panel(id: u64, cwd: &str) -> Panel {
    Panel {
        agent: Some(PanelAgent {
            blocked: None,
            detail: None,
            kind: Some("claude".into()),
            seq: 1,
            state: Some("input".into()),
        }),
        attachable: true,
        attention: false,
        auto_approve: None,
        branch: None,
        busy: false,
        cwd: cwd.into(),
        exit: None,
        label: None,
        name: "claude".into(),
        pane_id: WireId(id),
        parent_pane_id: None,
        preview: Vec::new(),
        process: None,
        spawn: None,
        surface_id: None,
        window_group_id: WireId(1),
        window_id: WireId(1),
    }
}

fn empty_screen() -> Vec<Row> {
    let plain = |text: &str| Span {
        text: text.into(),
        ..Span::default()
    };
    let placeholder = Span {
        attrs: Some(vec![Attr::Faint]),
        ..plain("Try this")
    };
    let rows = [
        vec![],
        vec![plain(RULE)],
        vec![plain("❯ "), placeholder],
        vec![plain(RULE)],
        vec![plain("  ? for shortcuts")],
    ];
    let numbered = (0..).zip(rows);
    numbered.map(|(row, spans)| Row { row, spans }).collect()
}

struct Backend(Arc<Desk>);

impl IpcBackend for Backend {
    fn list_panels(&self) -> Arc<Vec<Panel>> {
        Arc::new(self.0.panels.lock().unwrap().clone())
    }

    fn get_text(&self, _: u64, _: TextSource, _: usize) -> Answer<TextResult> {
        Err(IpcError::Unsupported("get_text"))
    }

    fn get_grid(&self, _: u64, start: u64, count: u64) -> Answer<GridResult> {
        let rows = empty_screen();
        let asked = start..start + count;
        Ok(GridResult {
            cols: 80,
            coordinate_generation: 1,
            oldest_row: 0,
            next_row: rows.len() as u64,
            rows: rows
                .into_iter()
                .filter(|row| asked.contains(&row.row))
                .collect(),
            has_more: false,
        })
    }

    fn send_text(&self, pane: u64, text: &str, _: bool, _: bool, _: bool) -> Answer<()> {
        self.0.typed.lock().unwrap().push((pane, text.into()));
        Ok(())
    }

    fn focus_pane(&self, _: u64) -> Answer<()> {
        Err(IpcError::Unsupported("focus_pane"))
    }

    fn new_tab(&self, _: Option<u64>) -> Answer<u64> {
        Err(IpcError::Unsupported("new_tab"))
    }

    fn split(&self, _: u64, _: SplitDirection) -> Answer<u64> {
        Err(IpcError::Unsupported("split"))
    }

    fn close_pane(&self, _: u64) -> Answer<()> {
        Err(IpcError::Unsupported("close_pane"))
    }

    fn open_files(&self) -> Option<Box<dyn HostFiles>> {
        *self.0.connections.lock().unwrap() += 1;
        Some(Box::new(Files {
            desk: self.0.clone(),
            unfinished: None,
        }))
    }
}

struct Files {
    desk: Arc<Desk>,
    unfinished: Option<(String, Vec<u8>)>,
}

impl Drop for Files {
    fn drop(&mut self) {
        *self.desk.connections.lock().unwrap() -= 1;
    }
}

impl HostFiles for Files {
    fn stat(&mut self, pane: u64, path: &str) -> Answer<Option<HostFile>> {
        let panels = self.desk.panels.lock().unwrap();
        if !panels.iter().any(|panel| panel.pane_id == WireId(pane)) {
            return Err(IpcError::UnknownPane);
        }
        let files = self.desk.files.lock().unwrap();
        let (kind, size) = match files.get(path) {
            Some(content) => (HostFileKind::File, content.len() as u64),
            None if panels.iter().any(|panel| panel.cwd == path) => (HostFileKind::Directory, 0),
            None => return Ok(None),
        };
        let links = self.desk.links.lock().unwrap();
        let real_path = links.get(path).cloned().unwrap_or_else(|| path.into());
        Ok(Some(HostFile {
            kind,
            open_refused: false,
            path: path.into(),
            real_path: (!*self.desk.tells_no_real_path.lock().unwrap()).then_some(real_path),
            size,
        }))
    }

    fn read(&mut self, path: &str, offset: u64, max_bytes: usize) -> Answer<FilePart> {
        if offset == 0 {
            self.desk.reads.lock().unwrap().push(path.into());
        }
        let files = self.desk.files.lock().unwrap();
        let content = files
            .get(path)
            .ok_or_else(|| IpcError::InvalidParams(format!("cannot read {path}")))?;
        let start = content.len().min(offset as usize);
        let end = content.len().min(start + max_bytes);
        let claimed = *self.desk.claimed_size.lock().unwrap();
        Ok(FilePart {
            bytes: content[start..end].to_vec(),
            modified: "1".into(),
            size: claimed.unwrap_or(content.len() as u64),
        })
    }

    fn store(&mut self, part: StoredPart) -> Answer<Stored> {
        *self.desk.parts.lock().unwrap() += 1;
        self.desk.wait_while_held();
        let (name, mut content) = match part.file {
            PartOf::New(name) => (name.as_str().into(), Vec::new()),
            PartOf::Unfinished(_) => self.unfinished.take().unwrap(),
        };
        content.extend(part.bytes);
        if !part.last {
            self.unfinished = Some((name, content));
            return Ok(Stored::Unfinished(1));
        }
        let mut stored = self.desk.stored.lock().unwrap();
        let path = format!("/stored/{}/{name}", stored.len() + 1);
        stored.push((name, content));
        Ok(Stored::Finished(path))
    }

    fn set_clipboard_image(&mut self, _: &str) -> Answer<()> {
        Err(IpcError::Unsupported("set_clipboard_image"))
    }
}

pub struct FakeHost {
    pub desk: Arc<Desk>,
    pub file: PathBuf,
    directory: TempDir,
    connections: usize,
    server: Option<ServerHandle>,
}

impl FakeHost {
    pub fn connected() -> Self {
        let directory = tempfile::tempdir_in("/tmp").unwrap();
        let mut host = Self {
            desk: Arc::default(),
            file: directory.path().join("host-noa.json"),
            directory,
            connections: 0,
            server: None,
        };
        host.connects_anew();
        host
    }

    fn write(&self, socket: Option<PathBuf>, token: Option<&str>) {
        let written = serde_json::json!({"version": 1, "socket": socket, "token": token});
        let next = self.directory.path().join("next.json");
        std::fs::write(&next, written.to_string()).unwrap();
        std::fs::rename(next, &self.file).unwrap();
    }

    pub fn goes_away(&mut self) {
        self.write(None, None);
        self.server = None;
    }

    pub fn connects_anew(&mut self) {
        self.connections += 1;
        let token = format!("token of connection {}", self.connections);
        let config = ServerConfig {
            port: 0,
            bind_addr: ServerConfig::DEFAULT_BIND_ADDR,
            token: token.clone(),
            allowed_scopes: ScopeSet::from_strings(["read", "control", "input"]),
            hello_deadline: ServerConfig::DEFAULT_HELLO_DEADLINE,
            handshake_timeout: ServerConfig::DEFAULT_HANDSHAKE_TIMEOUT,
            max_connections: ServerConfig::DEFAULT_MAX_CONNECTIONS,
        };
        let backend = Arc::new(Backend(self.desk.clone()));
        let server = Server::start(config, backend, Broadcaster::new()).unwrap();
        let name = format!("{}.sock", self.connections);
        let socket = self.directory.path().join(name);
        let (listener, port) = (UnixListener::bind(&socket).unwrap(), server.port());
        thread::spawn(move || {
            for near in listener.incoming() {
                if let Ok(far) = TcpStream::connect(("127.0.0.1", port)) {
                    relay(near.unwrap(), far);
                }
            }
        });
        self.server = Some(server);
        self.write(Some(socket), Some(&token));
    }
}

impl Drop for FakeHost {
    fn drop(&mut self) {
        self.desk.let_go();
    }
}

fn relay(near: UnixStream, far: TcpStream) {
    let (mut near_read, mut far_write) = (near.try_clone().unwrap(), far.try_clone().unwrap());
    thread::spawn(move || {
        let _ = io::copy(&mut near_read, &mut far_write);
        let _ = far_write.shutdown(Shutdown::Write);
    });
    let (mut far_read, mut near_write) = (far, near);
    thread::spawn(move || {
        let _ = io::copy(&mut far_read, &mut near_write);
        let _ = near_write.shutdown(Shutdown::Both);
    });
}
