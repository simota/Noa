use std::collections::HashMap;
use std::fs::{self, File};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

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

pub(in crate::app) struct CopiedImage {
    pub(in crate::app) change: i64,
    pub(in crate::app) png: Option<Vec<u8>>,
}

struct StoredImage {
    client: Client,
    socket: UnixStream,
    path: String,
}

type ImageThere = Mutex<Option<StoredImage>>;

struct Held {
    change: i64,
    stays_until: Instant,
}

impl Held {
    fn from_now(change: i64) -> Self {
        Self {
            change,
            stays_until: Instant::now() + TIME_TO_READ_AN_IMAGE,
        }
    }
}

#[derive(Default)]
struct HostClipboard {
    held: Mutex<Option<Held>>,
    images: Mutex<ImagesThere>,
}

#[derive(Default)]
struct ImagesThere {
    in_use: HashMap<i64, Weak<ImageThere>>,
    kept: Option<(i64, Arc<ImageThere>)>,
}

impl HostClipboard {
    fn image(&self, change: i64) -> Arc<ImageThere> {
        let in_use = &mut self.images.lock().in_use;
        in_use.retain(|_, image| image.strong_count() > 0);
        if let Some(image) = in_use.get(&change).and_then(Weak::upgrade) {
            return image;
        }
        let image = Arc::default();
        in_use.insert(change, Arc::downgrade(&image));
        image
    }

    fn keep_while_an_older_one_can_replace_it(&self, change: i64, image: &Arc<ImageThere>) {
        let images = &mut *self.images.lock();
        images.kept.take_if(|(kept, _)| *kept <= change);
        let mut others = images.in_use.iter();
        let can_be_replaced =
            others.any(|(other, image)| *other < change && image.strong_count() > 0);
        if images.kept.is_none() && can_be_replaced {
            images.kept = Some((change, Arc::clone(image)));
        }
    }

    fn change_to(
        &self,
        change: i64,
        image: &mut StoredImage,
        stop: &Stop,
    ) -> Result<(), ClientError> {
        let mut held = self.held.lock();
        if let Some(held) = &*held {
            std::thread::sleep(held.stays_until.saturating_duration_since(Instant::now()));
        }
        let to_shut = image.socket.try_clone();
        if !to_shut.is_ok_and(|socket| stop.goes_on_over(socket)) {
            return Err(ClientError::Closed("the transfer was stopped".to_owned()));
        }
        *held = None;
        image.client.set_clipboard_image(&image.path)?;
        *held = Some(Held::from_now(change));
        stop.let_go();
        Ok(())
    }
}

fn is_ready(held: &mut Option<Held>, change: i64) -> bool {
    let is_held = held.as_ref().is_some_and(|held| held.change == change);
    if is_held {
        *held = Some(Held::from_now(change));
    }
    is_held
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
        held.is_some_and(|mut held| is_ready(&mut held, change))
    }

    pub(super) fn to_change(&self, device: &DeviceName, copied: CopiedImage) -> ClipboardChange {
        let clipboard = self.of(device);
        let there = clipboard.image(copied.change);
        ClipboardChange {
            copied,
            clipboard,
            there,
        }
    }
}

pub(super) struct ClipboardChange {
    copied: CopiedImage,
    clipboard: Arc<HostClipboard>,
    there: Arc<ImageThere>,
}

pub(super) enum Cargo {
    Contents(Vec<Content>),
    Clipboard(ClipboardChange),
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

    fn let_go(&self) {
        self.0.lock().socket = None;
    }

    fn is_stopped(&self) -> bool {
        self.0.lock().is_stopped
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
                let (mut client, _) = self.connect(stop)?;
                if !client.has_capability(CAPABILITY_HOST_FILES_V1) {
                    let device = &self.device;
                    return Err(format!("the Noa on {device} cannot take files yet."));
                }
                let contents = contents.into_iter();
                contents
                    .map(|content| self.store(&mut client, &content))
                    .collect()
            }
            Cargo::Clipboard(change) => {
                self.change_clipboard(change, stop)?;
                Ok(Vec::new())
            }
        }
    }

    fn change_clipboard(&self, to: ClipboardChange, stop: &Stop) -> Result<(), String> {
        let change = to.copied.change;
        let mut there = to.there.lock();
        if is_ready(&mut to.clipboard.held.lock(), change) {
            return Ok(());
        }
        let refused = |error| self.refusal(IMAGE_NAME, error);
        let is_changed = match there.as_mut() {
            Some(image) => match to.clipboard.change_to(change, image, stop) {
                Err(error) if stop.is_stopped() => return Err(refused(error)),
                changed => changed.is_ok(),
            },
            None => false,
        };
        if !is_changed {
            let png = to.copied.png.ok_or("the copied image cannot be read.")?;
            let image = there.insert(self.store_image(png, stop)?);
            let changed = to.clipboard.change_to(change, image, stop);
            changed.map_err(refused)?;
        }
        let clipboard = &to.clipboard;
        clipboard.keep_while_an_older_one_can_replace_it(change, &to.there);
        Ok(())
    }

    fn store_image(&self, png: Vec<u8>, stop: &Stop) -> Result<StoredImage, String> {
        let (mut client, socket) = self.connect(stop)?;
        if !client.has_capability(CAPABILITY_CLIPBOARD_IMAGE_V1) {
            let device = &self.device;
            return Err(format!(
                "the clipboard of {device} takes no images from here."
            ));
        }
        let path = self.store(&mut client, &Content::Png(png))?;
        Ok(StoredImage {
            client,
            socket,
            path,
        })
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

    fn connect(&self, stop: &Stop) -> Result<(Client, UnixStream), String> {
        let access = self.link.access_if_up().ok_or_else(|| self.is_away())?;
        let lost = |_| self.connection_lost();
        let socket = Client::open_unix(&access.socket, OPEN_TIMEOUT).map_err(lost)?;
        let copy = || socket.try_clone().map_err(|_| self.connection_lost());
        let (to_shut, to_keep) = (copy()?, copy()?);
        if !stop.goes_on_over(to_shut) {
            return Err(self.connection_lost());
        }
        let scopes = ScopeSet::from_strings(["input"]);
        let client = access.connect_over(socket, scopes).map_err(lost)?;
        Ok((client, to_keep))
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
