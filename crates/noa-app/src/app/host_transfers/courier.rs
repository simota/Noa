use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Read;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use noa_ipc::files::MAX_STORED_FILE_BYTES;
use noa_ipc::{
    CAPABILITY_CLIPBOARD_IMAGE_V1, CAPABILITY_HOST_FILES_V1, Client, ClientError,
    FileTransferError, ScopeSet,
};
use noa_remote::device::DeviceName;
use parking_lot::{Condvar, Mutex};

use crate::clipboard::PasteContents;
use crate::remote_attach::DeviceLink;

const IMAGE_NAME: &str = "image.png";
const OPEN_TIMEOUT: Duration = Duration::from_secs(5);
pub(super) const TIME_TO_READ_AN_IMAGE: Duration = Duration::from_secs(1);

#[derive(Debug, PartialEq)]
pub(in crate::app) enum Content {
    File(PathBuf),
    Png(Vec<u8>),
}

impl Content {
    pub(in crate::app) fn of_a_paste(contents: PasteContents) -> Result<Vec<Self>, PasteContents> {
        match contents {
            PasteContents::FileUrls(paths) => Ok(paths.into_iter().map(Self::File).collect()),
            PasteContents::Image(png) => Ok(vec![Self::Png(png)]),
            other => Err(other),
        }
    }

    pub(super) fn name(&self) -> String {
        match self {
            Self::File(path) => name_of(path),
            Self::Png(_) => IMAGE_NAME.to_owned(),
        }
    }
}

fn name_of(path: &Path) -> String {
    let name = path.file_name().unwrap_or(path.as_os_str());
    name.to_string_lossy().into_owned()
}

pub(super) struct CopiedImage {
    pub(super) change: i64,
    pub(super) png: Option<Arc<Vec<u8>>>,
}

struct Shown {
    change: i64,
    stays_until: Instant,
}

#[derive(Default)]
struct ClipboardThere {
    is_taken: bool,
    shown: Option<Shown>,
}

#[derive(Default)]
pub(in crate::app) struct HostClipboard {
    there: Mutex<ClipboardThere>,
    is_free: Condvar,
}

impl HostClipboard {
    pub(super) fn turn_if_it_shows(self: &Arc<Self>, change: i64) -> Option<Turn> {
        let there = &mut *self.there.lock();
        let shown = there.shown.as_ref().filter(|_| !there.is_taken)?;
        (shown.change == change).then(|| self.take(there))
    }

    fn turn(self: &Arc<Self>) -> Turn {
        let mut there = self.there.lock();
        self.is_free.wait_while(&mut there, |there| there.is_taken);
        self.take(&mut there)
    }

    fn take(self: &Arc<Self>, there: &mut ClipboardThere) -> Turn {
        there.is_taken = true;
        Turn(Arc::clone(self))
    }
}

pub(super) struct Turn(Arc<HostClipboard>);

impl Turn {
    fn let_the_last_image_be_read(&self) {
        let shown_until = self.0.there.lock().shown.as_ref().map(|it| it.stays_until);
        let rest = shown_until.map(|until| until.saturating_duration_since(Instant::now()));
        std::thread::sleep(rest.unwrap_or_default());
    }

    fn show<E>(&self, change: i64, set: impl FnOnce() -> Result<(), E>) -> Result<(), E> {
        self.0.there.lock().shown = None;
        set()?;
        self.0.there.lock().shown = Some(Shown {
            change,
            stays_until: Instant::now() + TIME_TO_READ_AN_IMAGE,
        });
        Ok(())
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut there = self.0.there.lock();
        there.is_taken = false;
        if let Some(shown) = &mut there.shown {
            shown.stays_until = Instant::now() + TIME_TO_READ_AN_IMAGE;
        }
        self.0.is_free.notify_one();
    }
}

#[derive(Default)]
pub(in crate::app) struct HostClipboards(Mutex<HashMap<DeviceName, Arc<HostClipboard>>>);

impl HostClipboards {
    pub(super) fn of(&self, device: &DeviceName) -> Arc<HostClipboard> {
        Arc::clone(self.0.lock().entry(device.clone()).or_default())
    }
}

pub(super) type TurnWhenSet = Arc<Mutex<Option<Turn>>>;

pub(super) enum Cargo {
    Contents(Vec<Content>),
    Clipboard(CopiedImage, TurnWhenSet),
}

#[derive(Default)]
pub(super) struct Stop(Mutex<Stopping>);

#[derive(Default)]
struct Stopping {
    is_stopped: bool,
    socket: Option<UnixStream>,
}

impl Stop {
    pub(super) fn stop(&self) {
        let mut stopping = self.0.lock();
        stopping.is_stopped = true;
        if let Some(socket) = stopping.socket.take() {
            let _ = socket.shutdown(Shutdown::Both);
        }
    }

    fn goes_on_over(&self, socket: UnixStream) -> bool {
        let mut stopping = self.0.lock();
        stopping.socket = Some(socket);
        !stopping.is_stopped
    }

    fn is_stopped(&self) -> bool {
        self.0.lock().is_stopped
    }
}

#[derive(Clone)]
pub(in crate::app) struct HostRoute {
    pub(in crate::app) device: DeviceName,
    pub(in crate::app) link: Arc<dyn DeviceLink>,
    pub(in crate::app) clipboard: Arc<HostClipboard>,
}

impl HostRoute {
    pub(super) fn deliver(&self, cargo: Cargo, stop: &Stop) -> Result<Vec<String>, String> {
        match cargo {
            Cargo::Contents(contents) => {
                for content in &contents {
                    self.check(content)?;
                }
                let mut client = self.connect(stop)?;
                if !client.has_capability(CAPABILITY_HOST_FILES_V1) {
                    let device = &self.device;
                    return Err(format!("the Noa on {device} cannot take files yet."));
                }
                let contents = contents.into_iter();
                contents
                    .map(|content| self.store(&mut client, &content))
                    .collect()
            }
            Cargo::Clipboard(image, turn) => {
                *turn.lock() = Some(self.show(image, stop)?);
                Ok(Vec::new())
            }
        }
    }

    fn show(&self, image: CopiedImage, stop: &Stop) -> Result<Turn, String> {
        if let Some(turn) = self.clipboard.turn_if_it_shows(image.change) {
            return Ok(turn);
        }
        let png = image.png.ok_or("the copied image cannot be read.")?;
        let mut client = self.connect(stop)?;
        if !client.has_capability(CAPABILITY_CLIPBOARD_IMAGE_V1) {
            let device = &self.device;
            return Err(format!(
                "the clipboard of {device} takes no images from here."
            ));
        }
        let path = self.store_as(IMAGE_NAME, &mut client, &png[..])?;
        drop(png);
        let turn = self.clipboard.turn();
        turn.let_the_last_image_be_read();
        if stop.is_stopped() {
            return Err(self.connection_lost());
        }
        turn.show(image.change, || client.set_clipboard_image(&path))
            .map_err(|error| self.refusal(IMAGE_NAME, error))?;
        Ok(turn)
    }

    fn check(&self, content: &Content) -> Result<(), String> {
        let Content::File(path) = content else {
            return Ok(());
        };
        let name = name_of(path);
        let metadata = fs::metadata(path).map_err(|error| unreadable(&name, &error))?;
        if metadata.is_dir() {
            let device = &self.device;
            return Err(format!(
                "{name} is a folder, and only files can go to {device}."
            ));
        }
        if !metadata.is_file() {
            return Err(format!("{name} is not a regular file."));
        }
        if metadata.len() > MAX_STORED_FILE_BYTES {
            return Err(too_large(&name));
        }
        Ok(())
    }

    fn connect(&self, stop: &Stop) -> Result<Client, String> {
        let access = self.link.access_if_up().ok_or_else(|| self.is_away())?;
        let lost = |_| self.connection_lost();
        let socket = Client::open_unix(&access.socket, OPEN_TIMEOUT).map_err(lost)?;
        let to_shut = socket.try_clone().map_err(|_| self.connection_lost())?;
        if !stop.goes_on_over(to_shut) {
            return Err(self.connection_lost());
        }
        let scopes = ScopeSet::from_strings(["input"]);
        access.connect_over(socket, scopes).map_err(lost)
    }

    fn store(&self, client: &mut Client, content: &Content) -> Result<String, String> {
        let name = content.name();
        match content {
            Content::File(path) => {
                let file = File::open(path).map_err(|error| unreadable(&name, &error))?;
                self.store_as(&name, client, file)
            }
            Content::Png(png) => self.store_as(&name, client, &png[..]),
        }
    }

    fn store_as(
        &self,
        name: &str,
        client: &mut Client,
        content: impl Read,
    ) -> Result<String, String> {
        let stored = client.store_file(name, content);
        stored.map_err(|error| match error {
            FileTransferError::Request(error) => self.refusal(name, error),
            FileTransferError::TooLarge { .. } => too_large(name),
            FileTransferError::Source(error) => unreadable(name, &error),
            FileTransferError::Changing => error.to_string(),
        })
    }

    fn refusal(&self, name: &str, error: ClientError) -> String {
        let device = &self.device;
        match error {
            ClientError::Rpc { message, .. } => format!("{device} refused {name}: {message}"),
            ClientError::Timeout(_) => format!("{device} did not answer."),
            _ => self.connection_lost(),
        }
    }

    pub(super) fn is_away(&self) -> String {
        format!("{} is not connected.", self.device)
    }

    fn connection_lost(&self) -> String {
        format!("the connection to {} was lost.", self.device)
    }
}

fn too_large(name: &str) -> String {
    format!(
        "{name} is larger than {} MiB.",
        MAX_STORED_FILE_BYTES / (1024 * 1024)
    )
}

fn unreadable(name: &str, error: &std::io::Error) -> String {
    format!("{name} cannot be read: {error}")
}
