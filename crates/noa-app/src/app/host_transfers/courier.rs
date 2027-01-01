use std::collections::HashMap;
use std::fs::{self, File};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::Duration;

use noa_ipc::files::MAX_STORED_FILE_BYTES;
use noa_ipc::{
    CAPABILITY_CLIPBOARD_IMAGE_V1, CAPABILITY_HOST_FILES_V1, Client, ClientError,
    FileTransferError, ScopeSet,
};
use noa_remote::device::DeviceName;
use parking_lot::Mutex;

use crate::clipboard::PasteContents;
use crate::remote_attach::DeviceLink;

const IMAGE_NAME: &str = "image.png";
const OPEN_TIMEOUT: Duration = Duration::from_secs(5);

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

pub(in crate::app) struct CopiedImage {
    pub(in crate::app) change: i64,
    pub(in crate::app) png: Option<Vec<u8>>,
}

#[derive(Default)]
struct HostClipboard {
    held: Mutex<Option<i64>>,
    on_the_way: Mutex<HashMap<i64, Weak<Mutex<()>>>>,
}

impl HostClipboard {
    fn turn_to_send(&self, change: i64) -> Arc<Mutex<()>> {
        let mut on_the_way = self.on_the_way.lock();
        on_the_way.retain(|_, turn| turn.strong_count() > 0);
        if let Some(turn) = on_the_way.get(&change).and_then(Weak::upgrade) {
            return turn;
        }
        let turn = Arc::default();
        on_the_way.insert(change, Arc::downgrade(&turn));
        turn
    }
}

#[derive(Clone, Default)]
pub(in crate::app) struct HostClipboards(Arc<Mutex<HashMap<DeviceName, Arc<HostClipboard>>>>);

impl HostClipboards {
    fn of(&self, device: &DeviceName) -> Arc<HostClipboard> {
        Arc::clone(self.0.lock().entry(device.clone()).or_default())
    }

    pub(in crate::app) fn holds(&self, device: &DeviceName, change: i64) -> bool {
        let clipboard = self.of(device);
        let held = clipboard.held.try_lock();
        held.is_some_and(|held| *held == Some(change))
    }
}

pub(super) enum Cargo {
    Contents(Vec<Content>),
    Clipboard(CopiedImage, HostClipboards),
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
}

#[derive(Clone)]
pub(in crate::app) struct HostRoute {
    pub(in crate::app) device: DeviceName,
    pub(in crate::app) link: Arc<dyn DeviceLink>,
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
            Cargo::Clipboard(image, clipboards) => {
                let clipboard = clipboards.of(&self.device);
                let turn = clipboard.turn_to_send(image.change);
                let _turn = turn.lock();
                if *clipboard.held.lock() == Some(image.change) {
                    return Ok(Vec::new());
                }
                let png = image.png.ok_or("the copied image cannot be read.")?;
                let mut client = self.connect(stop)?;
                if !client.has_capability(CAPABILITY_CLIPBOARD_IMAGE_V1) {
                    let device = &self.device;
                    return Err(format!(
                        "the clipboard of {device} takes no images from here."
                    ));
                }
                let content = Content::Png(png);
                let stored = self.store(&mut client, &content)?;
                let mut held = clipboard.held.lock();
                client
                    .set_clipboard_image(&stored)
                    .map_err(|error| self.refusal(&content.name(), error))?;
                *held = Some(image.change);
                Ok(Vec::new())
            }
        }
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
        let stored = match content {
            Content::File(path) => {
                let file = File::open(path).map_err(|error| unreadable(&name, &error))?;
                client.store_file(&name, file)
            }
            Content::Png(png) => client.store_file(&name, &png[..]),
        };
        stored.map_err(|error| match error {
            FileTransferError::Request(error) => self.refusal(&name, error),
            FileTransferError::TooLarge { .. } => too_large(&name),
            FileTransferError::Source(error) => unreadable(&name, &error),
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
