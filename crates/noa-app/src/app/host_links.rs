//! Paths in the output of a mirrored pane, as links to the files of its host
//! (`docs/specs/remote-control.md` §6.2).

#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, Write};
use std::net::Shutdown;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use noa_config::FileLinkEditor;
use noa_ipc::files::FileName;
use noa_ipc::{
    Client, ClientError, FileTransferError, FileVersion, HostFile, HostFileKind, Scope, ScopeSet,
};
use noa_remote::device::DeviceName;
use noa_render::HoverLink;
use parking_lot::Mutex;
use winit::window::WindowId;

use super::App;
use super::input_ops::{PATH_PROBE_CACHE_CAP, PATH_PROBE_TTL, hover_range, path_hover_range};
use super::remote_viewer::first_line;
use super::state::{Surface, SurfaceTransport, ToastKind};
use crate::events::{HostFileEvent, UserEvent, WrittenPath};
use crate::ipc_bridge::EventSink;
use crate::link_open::{
    HostFileLink, LinkTarget, open_path_blocking, openable_file_link, uri_target,
};
use crate::remote_attach::{LinkAccess, is_another_instance};
use crate::remote_files::log_failure;
use crate::split_tree::PaneId;

const LARGEST_FILE: u64 = 64 * 1024 * 1024;
const NOTICE_AFTER: Duration = Duration::from_millis(500);
const OPEN_TIMEOUT: Duration = Duration::from_secs(1);
const DIRECTORY_PREFIX: &str = "noa-host-file-";
const DIRECTORY_MODE: u32 = 0o700;
const FILE_MODE: u32 = 0o400;

#[derive(Clone)]
pub(super) struct HostPane {
    device: DeviceName,
    pane_id: u64,
    server_instance: Option<String>,
    access: Result<LinkAccess, String>,
}

#[derive(Default)]
struct WireState {
    has_ended: bool,
    socket: Option<UnixStream>,
}

#[derive(Clone, Default)]
struct Wire(Arc<Mutex<WireState>>);

impl Wire {
    fn connect(&self, host: &HostPane) -> Result<Client, String> {
        let access = host.access.as_ref().map_err(Clone::clone)?;
        let socket = Client::open_unix(&access.socket, OPEN_TIMEOUT).map_err(client_problem)?;
        {
            let mut state = self.0.lock();
            if state.has_ended {
                return Err("the mirror has ended".to_owned());
            }
            state.socket = Some(socket.try_clone().map_err(|error| error.to_string())?);
        }
        let mut scopes = ScopeSet::empty();
        scopes.insert(Scope::Input);
        let client = access
            .connect_over(socket, scopes)
            .map_err(client_problem)?;
        let expected = host.server_instance.as_deref();
        if expected.is_some_and(|it| is_another_instance(it, client.server_instance_id())) {
            return Err(format!("Noa has started again on {}", host.device));
        }
        Ok(client)
    }

    fn has_ended(&self) -> bool {
        self.0.lock().has_ended
    }
}

struct Errand(Wire);

impl Drop for Errand {
    fn drop(&mut self) {
        let mut state = self.0.0.lock();
        state.has_ended = true;
        if let Some(socket) = state.socket.take() {
            let _ = socket.shutdown(Shutdown::Both);
        }
    }
}

type FileOnDevice = (DeviceName, String);

#[derive(Default)]
struct Claim {
    all: Arc<Mutex<HashSet<FileOnDevice>>>,
    files: Vec<FileOnDevice>,
}

impl Claim {
    fn takes(&mut self, file: &FileOnDevice) -> bool {
        if self.files.contains(file) {
            return true;
        }
        let is_free = self.all.lock().insert(file.clone());
        if is_free {
            self.files.push(file.clone());
        }
        is_free
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        let mut all = self.all.lock();
        for file in &self.files {
            all.remove(file);
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
enum Pointed {
    Uri(String),
    Path {
        written: WrittenPath,
        line: Option<u32>,
        column: Option<u32>,
    },
}

struct Answer {
    file: Option<HostFile>,
    good_until: Option<Instant>,
}

#[derive(Default)]
pub(super) struct HostLinks {
    answers: HashMap<WrittenPath, Answer>,
    asking: Option<(WrittenPath, Errand)>,
    waiting: Option<WrittenPath>,
    pointed: Option<(HoverLink, Pointed)>,
    fetches: HashMap<String, Errand>,
}

impl HostLinks {
    fn is_file(&mut self, written: &WrittenPath, now: Instant) -> bool {
        let answer = self.answers.get(written);
        let good_until = answer.and_then(|answer| answer.good_until);
        let is_fresh = good_until.is_some_and(|until| now < until);
        let is_asked = self.asking.as_ref().is_some_and(|(it, _)| it == written);
        self.waiting = (!is_fresh && !is_asked).then(|| written.clone());
        let file = answer.and_then(|answer| answer.file.as_ref());
        file.is_some_and(|file| file.kind == HostFileKind::File)
    }

    fn ask_next(&mut self, pane: PaneId, host: &HostPane, events: &EventSink) {
        if self.asking.is_some() || host.access.is_err() {
            return;
        }
        let Some(written) = self.waiting.take() else {
            return;
        };
        let wire = Wire::default();
        self.asking = Some((written.clone(), Errand(wire.clone())));
        let (host, events) = (host.clone(), events.clone());
        std::thread::spawn(move || {
            let file = wire
                .connect(&host)
                .and_then(|mut client| {
                    let found = client.stat_file(host.pane_id, &written.path);
                    found.map_err(client_problem)
                })
                .unwrap_or_else(|problem| {
                    log::debug!("{}: {}: {problem}", host.device, written.path);
                    None
                });
            events(UserEvent::HostFile(HostFileEvent::Answered {
                pane,
                written,
                file,
            }));
        });
    }

    fn answered(&mut self, written: WrittenPath, file: Option<HostFile>, at: Instant) {
        self.asking = None;
        if self.answers.len() >= PATH_PROBE_CACHE_CAP {
            self.answers.clear();
        }
        let good_until = Some(at + PATH_PROBE_TTL);
        self.answers.insert(written, Answer { file, good_until });
    }

    fn doubt(&mut self, path: &str) {
        for answer in self.answers.values_mut() {
            if answer.file.as_ref().is_some_and(|file| file.path == path) {
                answer.good_until = None;
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Heard {
    Nothing,
    Answer,
    Notice(String),
    Problem(String),
}

impl Surface {
    fn pointed_link(&self, with_osc8: bool) -> Option<(HoverLink, Pointed)> {
        let cell = self.last_mouse_cell?;
        let terminal = self.terminal.lock();
        let line = terminal.active().visible_logical_line(cell.y)?;
        let hyperlink = line
            .row()
            .cells
            .get(usize::from(cell.x))
            .and_then(|cell| cell.hyperlink);
        if let Some(id) = hyperlink.filter(|_| with_osc8) {
            let uri = terminal.hyperlinks.get(id.get())?.uri.clone();
            return Some((HoverLink::Registry(id.get()), Pointed::Uri(uri)));
        }
        if let Some(url) = line.url_at(cell.x) {
            let (start, end) = ((url.start_row, url.start_x), (url.end_row, url.end_x));
            return Some((hover_range(&line, start, end), Pointed::Uri(url.uri)));
        }
        let found = line.path_at(cell.x)?;
        let range = path_hover_range(&line, &found);
        let written = WrittenPath {
            cwd: terminal.cwd.clone(),
            path: found.path,
        };
        let (line, column) = (found.line, found.column);
        Some((
            range,
            Pointed::Path {
                written,
                line,
                column,
            },
        ))
    }

    fn hover_mirrored_link(&mut self, with_osc8: bool, now: Instant) -> Option<HoverLink> {
        let pointed = self.pointed_link(with_osc8);
        self.host_links.pointed.clone_from(&pointed);
        let (drawn, pointed) = pointed?;
        match pointed {
            Pointed::Uri(_) => Some(drawn),
            Pointed::Path { written, .. } => {
                self.host_links.is_file(&written, now).then_some(drawn)
            }
        }
    }

    pub(super) fn clicked_mirrored_link(&self, with_osc8: bool) -> Option<LinkTarget> {
        let here = self.pointed_link(with_osc8)?;
        let hovered = self.host_links.pointed.as_ref();
        let is_of_host = |(_, pointed): &(HoverLink, Pointed)| match pointed {
            Pointed::Uri(uri) => {
                matches!(
                    uri_target(uri, self.mirrored_from()),
                    LinkTarget::HostFile(_)
                )
            }
            Pointed::Path { .. } => true,
        };
        let has_to_match = is_of_host(&here) || hovered.is_some_and(is_of_host);
        if has_to_match && hovered != Some(&here) {
            return None;
        }
        let (drawn, pointed) = here;
        let is_underlined = self.hover_link == Some(drawn);
        match pointed {
            Pointed::Uri(uri) => {
                self.hover_link?;
                (is_underlined || !has_to_match).then(|| uri_target(&uri, self.mirrored_from()))
            }
            Pointed::Path {
                written,
                line,
                column,
            } => {
                let file = self.host_links.answers.get(&written)?.file.as_ref()?;
                let is_shown = is_underlined || file.kind != HostFileKind::File;
                is_shown.then(|| {
                    LinkTarget::HostFile(HostFileLink {
                        path: written.path,
                        confirmed: Some(file.clone()),
                        line,
                        column,
                    })
                })
            }
        }
    }

    fn hear_of_host_file(
        &mut self,
        event: HostFileEvent,
        host: Option<&HostPane>,
        events: &EventSink,
        now: Instant,
    ) -> Heard {
        let links = &mut self.host_links;
        match event {
            HostFileEvent::Answered {
                pane,
                written,
                file,
            } => {
                links.answered(written, file, now);
                if let Some(host) = host {
                    links.ask_next(pane, host, events);
                }
                Heard::Answer
            }
            HostFileEvent::FetchIsSlow { path, notice, .. } => {
                if links.fetches.contains_key(&path) {
                    Heard::Notice(notice)
                } else {
                    Heard::Nothing
                }
            }
            HostFileEvent::FetchEnded { path, problem, .. } => {
                let was_wanted = links.fetches.remove(&path).is_some();
                match problem.filter(|_| was_wanted) {
                    Some(problem) => {
                        links.doubt(&path);
                        Heard::Problem(problem)
                    }
                    None => Heard::Nothing,
                }
            }
            HostFileEvent::NotOpened { problem, .. } => Heard::Problem(problem),
        }
    }
}

type OpenFile = Arc<
    dyn Fn(&Path, Option<u32>, Option<u32>, FileLinkEditor) -> Result<(), String> + Send + Sync,
>;

struct Fetched {
    version: FileVersion,
    path: PathBuf,
}

#[derive(Clone)]
pub(super) struct HostFileOpener {
    events: EventSink,
    temporary: PathBuf,
    notice_after: Duration,
    open: OpenFile,
    fetched: Arc<Mutex<HashMap<FileOnDevice, Fetched>>>,
    under_way: Arc<Mutex<HashSet<FileOnDevice>>>,
}

impl HostFileOpener {
    pub(super) fn new(events: EventSink) -> Self {
        Self {
            events,
            temporary: std::env::temp_dir(),
            notice_after: NOTICE_AFTER,
            open: Arc::new(open_path_blocking),
            fetched: Arc::default(),
            under_way: Arc::default(),
        }
    }

    fn open(
        &self,
        links: &mut HostLinks,
        pane: PaneId,
        host: HostPane,
        link: HostFileLink,
        editor: FileLinkEditor,
    ) {
        let confirmed = link.confirmed.as_ref();
        let path = confirmed.map_or(&link.path, |file| &file.path).clone();
        let names = [&path[..], confirmed.map_or(&path[..], identity)];
        let mut claim = Claim {
            all: self.under_way.clone(),
            files: Vec::new(),
        };
        let is_free = names
            .iter()
            .all(|name| claim.takes(&(host.device.clone(), (*name).to_owned())));
        if links.fetches.contains_key(&path) || !is_free {
            return;
        }
        let wire = Wire::default();
        links.fetches.insert(path.clone(), Errand(wire.clone()));

        let (running, ended) = mpsc::channel::<Infallible>();
        let slow = UserEvent::HostFile(HostFileEvent::FetchIsSlow {
            pane,
            path: path.clone(),
            notice: format!("Fetching {} from {}…", short_name(&path), host.device),
        });
        let (events, notice_after) = (self.events.clone(), self.notice_after);
        std::thread::spawn(move || {
            if ended.recv_timeout(notice_after) == Err(RecvTimeoutError::Timeout) {
                events(slow);
            }
        });

        let opener = self.clone();
        std::thread::spawn(move || {
            let fetched = opener.fetch(&host, &link, &wire, &mut claim);
            drop((running, claim));
            let is_wanted = !wire.has_ended();
            let (name, device) = (short_name(&path), &host.device);
            let notice = |why: &String| format!("{name} of {device} could not be opened: {why}");
            let problem = fetched.as_ref().err().map(notice);
            (opener.events)(UserEvent::HostFile(HostFileEvent::FetchEnded {
                pane,
                path,
                problem,
            }));
            let Ok(Some(local)) = fetched else {
                return;
            };
            if is_wanted && let Err(why) = (opener.open)(&local, link.line, link.column, editor) {
                let problem = notice(&why);
                (opener.events)(UserEvent::HostFile(HostFileEvent::NotOpened {
                    pane,
                    problem,
                }));
            }
        });
    }

    fn fetch(
        &self,
        host: &HostPane,
        link: &HostFileLink,
        wire: &Wire,
        claim: &mut Claim,
    ) -> Result<Option<PathBuf>, String> {
        let mut client = wire.connect(host)?;
        let file = client
            .stat_file(host.pane_id, &link.path)
            .map_err(client_problem)?
            .ok_or("it is not there")?;
        let leads_elsewhere =
            |it: &HostFile| it.path != file.path && identity(it) != identity(&file);
        if link.confirmed.as_ref().is_some_and(leads_elsewhere) {
            return Err("its path now leads to another file, click it again".to_owned());
        }
        if let Some(refusal) = refusal(&file) {
            return Err(refusal.to_owned());
        }
        let name = Path::new(&file.path)
            .file_name()
            .and_then(|name| FileName::new(name.to_str()?))
            .ok_or("its name is not one of a file")?;
        let key = (host.device.clone(), identity(&file).to_owned());
        if !claim.takes(&key) {
            return Ok(None);
        }
        let version = client.file_version(&file.path).map_err(client_problem)?;
        let kept = self
            .fetched
            .lock()
            .get(&key)
            .and_then(|fetched| (fetched.version == version).then(|| fetched.path.clone()))
            .filter(|kept| is_whole(kept, version.size));
        let local = match kept {
            Some(kept) if kept.ends_with(name.as_str()) => kept,
            kept => {
                let (version, stored) = match kept {
                    Some(kept) => (
                        version,
                        keep(&self.temporary, &name, |path| {
                            fs::copy(&kept, path).map(drop)
                        }),
                    ),
                    None => {
                        let (version, content) = client
                            .read_versioned_file(&file.path, LARGEST_FILE)
                            .map_err(transfer_problem)?;
                        let stored = keep(&self.temporary, &name, |path| write_new(path, &content));
                        (version, stored)
                    }
                };
                let path = stored
                    .map_err(|error| format!("it could not be stored on this Mac: {error}"))?;
                let fetched = Fetched {
                    version,
                    path: path.clone(),
                };
                self.fetched.lock().insert(key, fetched);
                path
            }
        };
        openable_file_link(&local).map(Some)
    }
}

fn identity(file: &HostFile) -> &str {
    file.id.as_deref().unwrap_or(&file.path)
}

fn refusal(file: &HostFile) -> Option<&'static str> {
    match file.kind {
        HostFileKind::Directory => Some("it is a folder"),
        HostFileKind::Other => Some("it is not a regular file"),
        HostFileKind::File if file.open_refused => {
            Some("it would launch rather than open, or it is a Finder alias")
        }
        HostFileKind::File if file.size > LARGEST_FILE => Some("it is larger than 64 MiB"),
        HostFileKind::File => None,
    }
}

fn is_whole(path: &Path, size: u64) -> bool {
    fs::symlink_metadata(path).is_ok_and(|found| found.is_file() && found.len() == size)
}

fn write_new(path: &Path, content: &[u8]) -> io::Result<()> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(FILE_MODE)
        .open(path)?
        .write_all(content)
}

fn keep(
    temporary: &Path,
    name: &FileName,
    fill: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<PathBuf> {
    let directory = format!("{DIRECTORY_PREFIX}{:032x}", rand::random::<u128>());
    let directory = std::path::absolute(temporary)?.join(directory);
    DirBuilder::new().mode(DIRECTORY_MODE).create(&directory)?;
    let path = directory.join(name.as_str());
    fill(&path).inspect_err(|_| {
        log_failure(&path, fs::remove_file(&path));
        log_failure(&directory, fs::remove_dir(&directory));
    })?;
    Ok(path)
}

fn short_name(path: &str) -> String {
    first_line(path.rsplit('/').next().unwrap_or(path))
}

fn client_problem(error: ClientError) -> String {
    first_line(&match error {
        ClientError::Rpc { message, .. } => message,
        error => error.to_string(),
    })
}

fn transfer_problem(error: FileTransferError) -> String {
    match error {
        FileTransferError::Request(error) => client_problem(error),
        error => first_line(&error.to_string()),
    }
}

impl App {
    fn host_of_pane(&self, window_id: WindowId, pane_id: PaneId) -> Option<HostPane> {
        let surface = self.windows.get(&window_id)?.surfaces.get(&pane_id)?;
        let SurfaceTransport::Remote(remote) = &surface.transport else {
            return None;
        };
        let device = remote.identity.device()?;
        Some(HostPane {
            pane_id: remote.identity.pane_id,
            server_instance: remote.server_instance(),
            access: self.remote_viewer.access(&device),
            device,
        })
    }

    fn surface_mut(&mut self, window_id: WindowId, pane_id: PaneId) -> Option<&mut Surface> {
        self.windows.get_mut(&window_id)?.surfaces.get_mut(&pane_id)
    }

    pub(super) fn hover_mirrored_link(
        &mut self,
        window_id: WindowId,
        pane_id: PaneId,
    ) -> Option<(PaneId, HoverLink)> {
        let host = self.host_of_pane(window_id, pane_id)?;
        let events = self.events.clone();
        let with_osc8 = self.config.link_osc8;
        let surface = self.surface_mut(window_id, pane_id)?;
        let link = surface.hover_mirrored_link(with_osc8, Instant::now());
        surface.host_links.ask_next(pane_id, &host, &events);
        link.map(|link| (pane_id, link))
    }

    pub(super) fn open_host_file(&mut self, window_id: WindowId, link: HostFileLink) {
        let pane_id = self
            .windows
            .get(&window_id)
            .and_then(|state| state.last_mouse_pane);
        let Some(pane_id) = pane_id else {
            return;
        };
        let Some(host) = self.host_of_pane(window_id, pane_id) else {
            return;
        };
        let opener = self.host_file_opener.clone();
        let editor = self.config.file_link_editor;
        if let Some(surface) = self.surface_mut(window_id, pane_id) {
            opener.open(&mut surface.host_links, pane_id, host, link, editor);
        }
    }

    pub(super) fn on_host_file_event(&mut self, event: HostFileEvent) {
        let (HostFileEvent::Answered { pane, .. }
        | HostFileEvent::FetchIsSlow { pane, .. }
        | HostFileEvent::FetchEnded { pane, .. }
        | HostFileEvent::NotOpened { pane, .. }) = event;
        let window_id = self
            .windows
            .iter()
            .find(|(_, state)| state.contains_pane(pane))
            .map(|(id, _)| *id);
        let Some(window_id) = window_id else {
            return;
        };
        let host = self.host_of_pane(window_id, pane);
        let events = self.events.clone();
        let Some(surface) = self.surface_mut(window_id, pane) else {
            return;
        };
        match surface.hear_of_host_file(event, host.as_ref(), &events, Instant::now()) {
            Heard::Nothing => {}
            Heard::Answer => self.hover_again(window_id),
            Heard::Notice(text) => self.show_toast(text, ToastKind::Notice),
            Heard::Problem(text) => {
                self.show_error_toast(text);
                self.hover_again(window_id);
            }
        }
    }

    fn hover_again(&mut self, window_id: WindowId) {
        let hovers_elsewhere = self
            .hovered_link
            .is_some_and(|(hovered, _)| hovered != window_id);
        if !hovers_elsewhere {
            self.sync_hover_link(window_id);
        }
    }
}
