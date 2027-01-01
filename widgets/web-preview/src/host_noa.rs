use std::cell::Cell;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;

use noa_ipc::files::MAX_STORED_FILE_BYTES;
use noa_ipc::{
    CAPABILITY_HOST_FILES_V1, Client, ClientError, FileTransferError, HostFileKind, ScopeSet,
};
use serde::Deserialize;

use crate::error::{Error, ErrorCode, Result};
use crate::wire::{InputEvent, Request, UploadTo};

pub const VARIABLE: &str = "NOA_WEB_PREVIEW_HOST_NOA";
const VERSION: u64 = 1;
const MAX_PICTURE_BYTES: u64 = 64 * 1024 * 1024;
const SLOW_AFTER: Duration = Duration::from_millis(500);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostNoa {
    host: String,
    file: PathBuf,
}

#[derive(Deserialize)]
struct Written {
    version: u64,
    #[serde(default)]
    socket: Option<PathBuf>,
    #[serde(default)]
    token: String,
}

pub(crate) struct Access {
    pub socket: PathBuf,
    pub token: String,
}

fn unavailable(reason: String) -> Error {
    Error::new(ErrorCode::Unavailable, reason)
}

fn in_mib(bytes: u64) -> u64 {
    bytes / (1024 * 1024)
}

fn name_of(file: &Path) -> String {
    let name = file.file_name().unwrap_or(file.as_os_str());
    name.to_string_lossy().into_owned()
}

impl HostNoa {
    pub fn new(host: String, file: PathBuf) -> Self {
        Self { host, file }
    }

    pub(crate) fn host(&self) -> &str {
        &self.host
    }

    pub(crate) fn access(&self) -> Result<Access> {
        let host = &self.host;
        let away = || unavailable(format!("{host} の Noa とつながっていません"));
        let unreadable = |reason: &str| {
            unavailable(format!(
                "{host} の Noa への接続情報を読めません: {reason}: {}",
                self.file.display()
            ))
        };
        let written = match fs::read(&self.file) {
            Ok(written) => written,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Err(away()),
            Err(error) => return Err(unreadable(&error.to_string())),
        };
        let written: Written =
            serde_json::from_slice(&written).map_err(|_| unreadable("形式が違います"))?;
        if written.version != VERSION {
            return Err(unreadable("対応していない版です"));
        }
        Ok(Access {
            socket: written.socket.ok_or_else(away)?,
            token: written.token,
        })
    }

    pub(crate) fn connect<const SCOPES: usize>(&self, scopes: [&str; SCOPES]) -> Result<Client> {
        let Access { socket, token } = self.access()?;
        Client::connect_unix(&socket, &token, ScopeSet::from_strings(scopes))
            .map_err(|error| unavailable(format!("{} の Noa に接続できません: {error}", self.host)))
    }

    fn connect_for_files<const SCOPES: usize>(&self, scopes: [&str; SCOPES]) -> Result<Client> {
        let client = self.connect(scopes)?;
        if client.has_capability(CAPABILITY_HOST_FILES_V1) {
            return Ok(client);
        }
        Err(unavailable(format!(
            "{} の Noa はファイルの受け渡しに対応していません",
            self.host
        )))
    }

    fn refused(&self, error: ClientError) -> Error {
        let host = &self.host;
        unavailable(match error {
            ClientError::Rpc { message, .. } => format!("{host} の Noa が断りました: {message}"),
            ClientError::Timeout(_) => format!("{host} の Noa が応答しません"),
            error => format!("{host} の Noa との接続が切れました: {error}"),
        })
    }

    fn not_carried(&self, name: &str, error: FileTransferError) -> Error {
        match error {
            FileTransferError::Request(error) => self.refused(error),
            FileTransferError::TooLarge { limit } => Error::new(
                ErrorCode::TooLarge,
                format!("{name} は {} MiB を超えています", in_mib(limit)),
            ),
            FileTransferError::Changing => {
                unavailable(format!("{name} は読んでいる間に変わりました"))
            }
            FileTransferError::Source(error) => unreadable_here(name, &error),
        }
    }

    pub fn picture(&self, path: &Path) -> Result<Vec<u8>> {
        let mut client = self.connect_for_files(["input"])?;
        client
            .read_whole_file(&path.to_string_lossy(), MAX_PICTURE_BYTES)
            .map_err(|error| self.not_carried(&name_of(path), error))
    }

    fn store(&self, files: &[PathBuf]) -> Result<Vec<PathBuf>> {
        for file in files {
            can_be_stored(file)?;
        }
        let mut client = self.connect_for_files(["input"])?;
        let stored = files.iter().map(|file| {
            let name = name_of(file);
            let content = File::open(file).map_err(|error| unreadable_here(&name, &error))?;
            let stored = client.store_file(&name, content);
            stored
                .map(PathBuf::from)
                .map_err(|error| self.not_carried(&name, error))
        });
        stored.collect()
    }

    fn find_browser(&self, browser: &Path) -> Result<PathBuf> {
        let refused = |reason: &str| {
            let browser = browser.display();
            Error::new(ErrorCode::NoBrowser, format!("{reason}: {browser}"))
        };
        if !browser.is_absolute() && !browser.starts_with("~") {
            return Err(refused("絶対パスで指定してください"));
        }
        let mut client = self.connect_for_files(["read", "input"])?;
        let panes = client.list_panels().map_err(|error| self.refused(error))?;
        let pane = panes.iter().find(|pane| pane.attachable).ok_or_else(|| {
            unavailable(format!(
                "{} の Noa に開いているペインがありません",
                self.host
            ))
        })?;
        let found = client
            .stat_file(pane.pane_id.0, &browser.to_string_lossy())
            .map_err(|error| self.refused(error))?;
        match found {
            None => Err(refused(&format!("{} に見つかりません", self.host))),
            Some(found) if found.kind != HostFileKind::File => {
                Err(refused("ファイルではありません"))
            }
            Some(found) => Ok(found.path.into()),
        }
    }

    fn carry(&self, cargo: &Cargo) -> Result<Vec<PathBuf>> {
        match cargo {
            Cargo::Files(files) => self.store(files),
            Cargo::Browser(browser) => self.find_browser(browser).map(|found| vec![found]),
        }
    }
}

fn unreadable_here(name: &str, error: &io::Error) -> Error {
    Error::new(
        ErrorCode::InvalidRequest,
        format!("{name} を読めません: {error}"),
    )
}

fn can_be_stored(file: &Path) -> Result<()> {
    let name = name_of(file);
    let found = fs::metadata(file).map_err(|error| unreadable_here(&name, &error))?;
    if !found.is_file() {
        return Err(Error::new(
            ErrorCode::InvalidRequest,
            format!("{name} はファイルではありません"),
        ));
    }
    if found.len() > MAX_STORED_FILE_BYTES {
        let most = in_mib(MAX_STORED_FILE_BYTES);
        return Err(Error::new(
            ErrorCode::TooLarge,
            format!("{name} は {most} MiB を超えています"),
        ));
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cargo {
    Files(Vec<PathBuf>),
    Browser(PathBuf),
}

impl Cargo {
    pub fn of(request: &Request) -> Option<Cargo> {
        match request.inside() {
            Request::Upload { files, .. }
            | Request::Input {
                event: InputEvent::Drop { files, .. },
                ..
            } => Some(Cargo::Files(files.clone())),
            Request::Restart {
                browser: Some(browser),
            } => Some(Cargo::Browser(browser.clone())),
            _ => None,
        }
    }
}

pub fn name_the_paths_of_the_host(request: &mut Request, paths: Vec<PathBuf>) {
    match request {
        Request::At { request, .. } | Request::InTab { request, .. } => {
            name_the_paths_of_the_host(request, paths);
        }
        Request::Upload { files, .. }
        | Request::Input {
            event: InputEvent::Drop { files, .. },
            ..
        } => *files = paths,
        Request::Restart { browser } => *browser = paths.into_iter().next(),
        _ => {}
    }
}

pub fn can_move_what_the_page_shows(request: &Request) -> bool {
    let rules = request.rules();
    let only_points = matches!(
        request.inside(),
        Request::Input {
            event: InputEvent::Move { .. },
            ..
        }
    );
    rules.may_change_the_session() && !rules.is_answered_while_held() && !only_points
}

pub fn dismissal_of_the_chooser(request: &Request) -> Option<Request> {
    match request {
        Request::InTab { tab, request } => {
            dismissal_of_the_chooser(request).map(|dismissal| dismissal.in_tab(*tab))
        }
        Request::Upload {
            to: UploadTo::Chooser(id),
            ..
        } => Some(Request::DismissChooser { id: *id }),
        _ => None,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PorterNews {
    IsSlow(u64),
    Done {
        id: u64,
        paths: Result<Vec<PathBuf>>,
    },
}

pub struct Porter {
    orders: mpsc::Sender<(u64, Cargo)>,
    news: mpsc::Receiver<PorterNews>,
    newest: Cell<u64>,
}

impl Porter {
    pub fn start(noa: HostNoa, wake: Arc<dyn Fn() + Send + Sync>) -> Porter {
        let (orders, ordered) = mpsc::channel::<(u64, Cargo)>();
        let (happened, news) = mpsc::channel();
        thread::spawn(move || {
            let tell = |news| {
                let is_heard = happened.send(news).is_ok();
                wake();
                is_heard
            };
            for (id, cargo) in ordered {
                let (done, carried) = mpsc::channel();
                let noa = noa.clone();
                thread::spawn(move || done.send(noa.carry(&cargo)));
                let paths = carried.recv_timeout(SLOW_AFTER).or_else(|_| {
                    tell(PorterNews::IsSlow(id));
                    carried.recv()
                });
                let paths = paths.expect("the cargo is carried or refused");
                if !tell(PorterNews::Done { id, paths }) {
                    return;
                }
            }
        });
        Porter {
            orders,
            news,
            newest: Cell::new(0),
        }
    }

    pub fn carry(&self, cargo: Cargo) -> u64 {
        let id = self.newest.get() + 1;
        self.newest.set(id);
        self.orders
            .send((id, cargo))
            .expect("the porter's thread runs as long as orders can be sent");
        id
    }

    pub fn poll(&self) -> Vec<PorterNews> {
        self.news.try_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::scratch;

    fn refusal(noa: &HostNoa) -> String {
        noa.access().err().unwrap().message
    }

    #[test]
    fn the_file_is_read_anew_each_time_and_tells_when_the_host_is_away() {
        let directory = scratch();
        let file = directory.path().join("host-noa.json");
        let noa = HostNoa::new("studio".into(), file.clone());
        let away = "studio の Noa とつながっていません";
        assert_eq!(refusal(&noa), away);
        for (socket, token) in [("/run/1.sock", "first"), ("/run/2.sock", "second")] {
            let written = serde_json::json!({"version": 1, "socket": socket, "token": token});
            let next = directory.path().join("next");
            fs::write(&next, written.to_string()).unwrap();
            fs::rename(&next, &file).unwrap();
            let access = noa.access().unwrap();
            assert_eq!(access.socket, Path::new(socket));
            assert_eq!(access.token, token);
        }
        fs::write(&file, r#"{"version":1,"socket":null,"token":"x"}"#).unwrap();
        assert_eq!(refusal(&noa), away);
    }

    #[test]
    fn a_file_of_another_form_is_refused_without_telling_its_token() {
        let directory = scratch();
        let file = directory.path().join("host-noa.json");
        let noa = HostNoa::new("studio".into(), file.clone());
        for written in [
            r#"{"version":2,"socket":"/run/1.sock","token":"secret"}"#,
            r#"{"version":"secret","socket":"/run/1.sock","token":"secret"}"#,
            "secret",
        ] {
            fs::write(&file, written).unwrap();
            let refusal = refusal(&noa);
            assert!(refusal.contains("接続情報を読めません"), "{refusal}");
            assert!(!refusal.contains("secret"), "{refusal}");
        }
    }

    #[test]
    fn paths_are_exchanged_inside_every_wrapper_of_a_request() {
        let to = UploadTo::Chooser(7);
        let upload = |file: &str| {
            let files = vec![file.into()];
            Request::Upload {
                to: to.clone(),
                files,
            }
            .in_tab(3)
        };
        let restart = |browser: &str| {
            let browser = Some(browser.into());
            Request::Restart { browser }.at(2)
        };
        for (mut request, cargo, named) in [
            (
                upload("/here"),
                Cargo::Files(vec!["/here".into()]),
                upload("/there"),
            ),
            (
                restart("/here"),
                Cargo::Browser("/here".into()),
                restart("/there"),
            ),
        ] {
            assert_eq!(Cargo::of(&request), Some(cargo));
            name_the_paths_of_the_host(&mut request, vec!["/there".into()]);
            assert_eq!(request, named);
        }
        let dismissal = Request::DismissChooser { id: 7 }.in_tab(3);
        assert_eq!(dismissal_of_the_chooser(&upload("/here")), Some(dismissal));
        assert_eq!(Cargo::of(&Request::Restart { browser: None }.at(2)), None);
    }
}
