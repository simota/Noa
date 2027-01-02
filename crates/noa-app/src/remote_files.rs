//! The files of this host for the devices that mirror it
//! (`docs/specs/remote-control.md` §6.2).

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fmt::Display;
use std::fs::{self, DirBuilder, File, Metadata, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use noa_ipc::files::{FileName, FilePart, MAX_STORED_FILE_BYTES, PartOf, Stored, StoredPart};
use noa_ipc::{HostFile, HostFileKind, HostFiles, IpcError, PaneRef};
use parking_lot::Mutex;

use crate::app::resolve_hover_path_with;
use crate::ipc_bridge::IpcShared;
use crate::link_open::openable_file_link;

const MAX_UNFINISHED_FILES: usize = 4;
const DIRECTORY_PREFIX: &str = "noa-remote-file-";
const DIRECTORY_MODE: u32 = 0o700;
const FILE_MODE: u32 = 0o600;
const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

pub(crate) type SetClipboard = Box<dyn Fn(Vec<u8>) -> Result<(), IpcError> + Send>;

pub(crate) struct RemoteFiles {
    shared: Arc<Mutex<IpcShared>>,
    home: Option<OsString>,
    temporary: PathBuf,
    unfinished: HashMap<u64, UnfinishedFile>,
    newest_id: u64,
    stored: HashSet<String>,
    set_clipboard: SetClipboard,
}

impl RemoteFiles {
    pub(crate) fn new(shared: Arc<Mutex<IpcShared>>, set_clipboard: SetClipboard) -> Self {
        let home = std::env::var_os("HOME");
        Self::within(shared, home, std::env::temp_dir(), set_clipboard)
    }

    fn within(
        shared: Arc<Mutex<IpcShared>>,
        home: Option<OsString>,
        temporary: PathBuf,
        set_clipboard: SetClipboard,
    ) -> Self {
        Self {
            shared,
            home,
            temporary,
            unfinished: HashMap::new(),
            newest_id: 0,
            stored: HashSet::new(),
            set_clipboard,
        }
    }
}

impl HostFiles for RemoteFiles {
    fn stat(&mut self, pane: PaneRef, path: &str) -> Result<Option<HostFile>, IpcError> {
        let pane = self.shared.lock().resolve_attach_pane(pane)?;
        let named = match path.strip_prefix("file://") {
            Some(_) => noa_grid::local_file_uri_path(path),
            None => Some(path.to_owned()),
        };
        let Some(path) = named.and_then(|path| {
            resolve_hover_path_with(&path, pane.cwd().as_deref(), self.home.as_deref())
        }) else {
            return Ok(None);
        };
        let Ok(metadata) = fs::metadata(&path) else {
            return Ok(None);
        };
        let path = plainest_path(path, &metadata);
        Ok(Some(HostFile {
            kind: kind_of(&metadata),
            open_refused: openable_file_link(&path).is_err(),
            real_path: fs::canonicalize(&path)
                .ok()
                .and_then(|real| real.into_os_string().into_string().ok()),
            path: path_text(path)?,
            size: metadata.len(),
        }))
    }

    fn read(&mut self, path: &str, offset: u64, max_bytes: usize) -> Result<FilePart, IpcError> {
        let refused =
            |reason: &dyn Display| IpcError::InvalidParams(format!("cannot read {path}: {reason}"));
        let mut file = open_regular_file(Path::new(path)).map_err(|err| refused(&err))?;
        let metadata = file.metadata().map_err(|err| refused(&err))?;
        let size = metadata.len();
        let mut bytes = Vec::new();
        if offset < size {
            file.seek(SeekFrom::Start(offset))
                .and_then(|_| file.take(max_bytes as u64).read_to_end(&mut bytes))
                .map_err(|err| IpcError::Internal(format!("cannot read {path}: {err}")))?;
        }
        Ok(FilePart {
            bytes,
            modified: format!("{}.{:09}", metadata.mtime(), metadata.mtime_nsec()),
            size,
        })
    }

    fn store(&mut self, part: StoredPart) -> Result<Stored, IpcError> {
        let (id, mut file) = match part.file {
            PartOf::New(name) => {
                if self.unfinished.len() >= MAX_UNFINISHED_FILES {
                    return Err(IpcError::LimitReached(format!(
                        "{MAX_UNFINISHED_FILES} files are unfinished on this connection"
                    )));
                }
                self.newest_id += 1;
                let file = UnfinishedFile::create(&self.temporary, &name).map_err(not_stored)?;
                (self.newest_id, file)
            }
            PartOf::Unfinished(id) => {
                let file = self.unfinished.remove(&id).ok_or_else(|| {
                    IpcError::InvalidParams(format!("no file {id} is unfinished"))
                })?;
                (id, file)
            }
        };
        file.append(part.offset, &part.bytes)?;
        if part.last {
            let path = file.finish()?;
            self.stored.insert(path.clone());
            return Ok(Stored::Finished(path));
        }
        self.unfinished.insert(id, file);
        Ok(Stored::Unfinished(id))
    }

    fn set_clipboard_image(&mut self, stored: &str) -> Result<(), IpcError> {
        let refused = |reason: &dyn Display| {
            IpcError::InvalidParams(format!("cannot put {stored} on the clipboard: {reason}"))
        };
        if !self.stored.contains(stored) {
            return Err(refused(&"this connection did not store it"));
        }
        let mut image = Vec::new();
        open_regular_file(Path::new(stored))
            .and_then(|file| file.take(MAX_STORED_FILE_BYTES).read_to_end(&mut image))
            .map_err(|err| refused(&err))?;
        if !image.starts_with(PNG_SIGNATURE) {
            return Err(refused(&"it is no PNG image"));
        }
        (self.set_clipboard)(image)
    }
}

fn plainest_path(path: PathBuf, metadata: &Metadata) -> PathBuf {
    let plain = without_detours(&path);
    let is_the_same = fs::metadata(&plain)
        .is_ok_and(|found| (found.dev(), found.ino()) == (metadata.dev(), metadata.ino()));
    if is_the_same { plain } else { path }
}

pub(crate) fn without_detours(path: &Path) -> PathBuf {
    let mut plain = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                plain.pop();
            }
            component => plain.push(component),
        }
    }
    plain
}

fn kind_of(metadata: &Metadata) -> HostFileKind {
    if metadata.is_file() {
        HostFileKind::File
    } else if metadata.is_dir() {
        HostFileKind::Directory
    } else {
        HostFileKind::Other
    }
}

fn open_regular_file(path: &Path) -> io::Result<File> {
    let refused = |reason| Err(io::Error::new(io::ErrorKind::InvalidInput, reason));
    if !path.is_absolute() {
        return refused("the path is not absolute");
    }
    if !fs::metadata(path)?.is_file() {
        return refused("not a regular file");
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return refused("not a regular file");
    }
    Ok(file)
}

fn path_text(path: PathBuf) -> Result<String, IpcError> {
    path.into_os_string().into_string().map_err(|path| {
        IpcError::Internal(format!("{} is not valid UTF-8", Path::new(&path).display()))
    })
}

fn not_stored(err: io::Error) -> IpcError {
    IpcError::Internal(format!("cannot store the file: {err}"))
}

struct UnfinishedFile {
    directory: PathBuf,
    path: PathBuf,
    file: File,
    size: u64,
    finished: bool,
}

impl UnfinishedFile {
    fn create(temporary: &Path, name: &FileName) -> io::Result<Self> {
        let directory = format!("{DIRECTORY_PREFIX}{:032x}", rand::random::<u128>());
        let directory = std::path::absolute(temporary)?.join(directory);
        DirBuilder::new().mode(DIRECTORY_MODE).create(&directory)?;
        let path = directory.join(name.as_str());
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(FILE_MODE)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)
            .inspect_err(|_| log_failure(&directory, fs::remove_dir(&directory)))?;
        Ok(Self {
            directory,
            path,
            file,
            size: 0,
            finished: false,
        })
    }

    fn append(&mut self, offset: u64, bytes: &[u8]) -> Result<(), IpcError> {
        if offset != self.size {
            return Err(IpcError::InvalidParams(format!(
                "the next part starts at {}, not at {offset}",
                self.size
            )));
        }
        let size = self.size + bytes.len() as u64;
        if size > MAX_STORED_FILE_BYTES {
            return Err(IpcError::PayloadTooLarge);
        }
        self.file.write_all(bytes).map_err(not_stored)?;
        self.size = size;
        Ok(())
    }

    fn finish(mut self) -> Result<String, IpcError> {
        let path = path_text(self.path.clone())?;
        self.finished = true;
        Ok(path)
    }
}

impl Drop for UnfinishedFile {
    fn drop(&mut self) {
        if !self.finished {
            log_failure(&self.path, fs::remove_file(&self.path));
            log_failure(&self.directory, fs::remove_dir(&self.directory));
        }
    }
}

pub(crate) fn log_failure(path: &Path, removed: io::Result<()>) {
    if let Err(err) = removed {
        log::warn!("remote files: cannot remove {}: {err}", path.display());
    }
}

#[cfg(test)]
mod tests;
