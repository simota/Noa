//! The files of this host for the devices that mirror it
//! (`docs/specs/remote-control.md` §6.2).

use std::collections::HashMap;
use std::ffi::{CStr, CString, OsStr, OsString};
use std::fmt::Display;
use std::fs::{self, DirBuilder, DirEntry, File, Metadata, OpenOptions, TryLockError};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use noa_ipc::files::{FileName, FilePart, MAX_STORED_FILE_BYTES, PartOf, Stored, StoredPart};
use noa_ipc::{HostFile, HostFileKind, HostFiles, IpcError, PaneRef};
use parking_lot::Mutex;

use crate::app::resolve_hover_path_with;
use crate::clipboard::TEMP_PNG_MAX_AGE;
use crate::ipc_bridge::IpcShared;
use crate::link_open::openable_file_link;

const MAX_UNFINISHED_FILES: usize = 4;
const DIRECTORY_PREFIX: &str = "noa-remote-file-";
const DIRECTORY_MODE: u32 = 0o700;
const FILE_MODE: u32 = 0o600;

pub(crate) struct RemoteFiles {
    shared: Arc<Mutex<IpcShared>>,
    home: Option<OsString>,
    temporary: PathBuf,
    unfinished: HashMap<u64, UnfinishedFile>,
    newest_id: u64,
}

impl RemoteFiles {
    pub(crate) fn new(shared: Arc<Mutex<IpcShared>>) -> Self {
        Self::within(shared, std::env::var_os("HOME"), std::env::temp_dir())
    }

    fn within(shared: Arc<Mutex<IpcShared>>, home: Option<OsString>, temporary: PathBuf) -> Self {
        Self {
            shared,
            home,
            temporary,
            unfinished: HashMap::new(),
            newest_id: 0,
        }
    }
}

impl HostFiles for RemoteFiles {
    fn stat(&mut self, pane: PaneRef, path: &str) -> Result<Option<HostFile>, IpcError> {
        let pane = self.shared.lock().resolve_attach_pane(pane)?;
        let Some(path) = resolve_hover_path_with(path, pane.cwd().as_deref(), self.home.as_deref())
        else {
            return Ok(None);
        };
        let Ok(metadata) = fs::metadata(&path) else {
            return Ok(None);
        };
        Ok(Some(HostFile {
            kind: kind_of(&metadata),
            open_refused: openable_file_link(&path).is_err(),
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
                remove_stale_files(&self.temporary, SystemTime::now());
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
            return file.finish().map(Stored::Finished);
        }
        self.unfinished.insert(id, file);
        Ok(Stored::Unfinished(id))
    }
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

struct StoreDirectory {
    path: PathBuf,
    opened: File,
}

impl StoreDirectory {
    fn create(temporary: &Path) -> io::Result<Self> {
        let path = std::path::absolute(temporary)?.join(generated_name());
        DirBuilder::new().mode(DIRECTORY_MODE).create(&path)?;
        Self::open(path.clone())
            .and_then(|directory| {
                directory.opened.lock()?;
                Ok(directory)
            })
            .inspect_err(|_| log_failure(&path, fs::remove_dir(&path)))
    }

    fn open(path: PathBuf) -> io::Result<Self> {
        let opened = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(&path)?;
        if !is_private_directory(&opened.metadata()?) {
            return Err(io::Error::other("it is not a private directory"));
        }
        Ok(Self { path, opened })
    }

    fn open_unless_in_use(path: PathBuf) -> io::Result<Option<Self>> {
        let directory = Self::open(path)?;
        match directory.opened.try_lock() {
            Ok(()) => Ok(Some(directory)),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(err)) => Err(err),
        }
    }

    fn stale_content(&self, now: SystemTime) -> io::Result<Option<Vec<CString>>> {
        let names = fs::read_dir(&self.path)?
            .map(|entry| Ok(CString::new(entry?.file_name().into_vec())?))
            .collect::<io::Result<Vec<_>>>()?;
        let directory = self.opened.metadata()?;
        if !is_same_file(&fs::symlink_metadata(&self.path)?, &directory) {
            return Ok(None);
        }
        let modified = match names.as_slice() {
            [] => directory.modified()?,
            [name] => {
                let stored = self.open_file(name, libc::O_RDONLY | libc::O_NONBLOCK)?;
                let stored = stored.metadata()?;
                if !stored.is_file() || stored.mode() & 0o777 != FILE_MODE {
                    return Ok(None);
                }
                stored.modified()?
            }
            _ => return Ok(None),
        };
        let is_stale = now
            .duration_since(modified)
            .is_ok_and(|age| age > TEMP_PNG_MAX_AGE);
        Ok(is_stale.then_some(names))
    }

    fn open_file(&self, name: &CStr, flags: libc::c_int) -> io::Result<File> {
        let directory = self.opened.as_raw_fd();
        let flags = flags | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: the directory is open and `name` is a C string for the whole call.
        let file = unsafe { libc::openat(directory, name.as_ptr(), flags, FILE_MODE) };
        if file == -1 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: openat has just returned this descriptor, and nothing else owns it.
        Ok(unsafe { File::from_raw_fd(file) })
    }

    fn remove_with(&self, content: &[CString]) -> io::Result<()> {
        for name in content {
            // SAFETY: the directory is open and `name` is a C string for the whole call.
            if unsafe { libc::unlinkat(self.opened.as_raw_fd(), name.as_ptr(), 0) } == -1 {
                return Err(io::Error::last_os_error());
            }
        }
        fs::remove_dir(&self.path)
    }
}

struct UnfinishedFile {
    directory: StoreDirectory,
    name: CString,
    path: PathBuf,
    file: File,
    size: u64,
    finished: bool,
}

impl UnfinishedFile {
    fn create(temporary: &Path, name: &FileName) -> io::Result<Self> {
        let path_name = name.as_str();
        let name = CString::new(path_name)?;
        let directory = StoreDirectory::create(temporary)?;
        let file = directory
            .open_file(&name, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL)
            .inspect_err(|_| log_failure(&directory.path, directory.remove_with(&[])))?;
        Ok(Self {
            path: directory.path.join(path_name),
            directory,
            name,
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
        self.file
            .set_modified(SystemTime::now())
            .and_then(|()| self.check_is(fs::symlink_metadata(&self.path)?))
            .map_err(not_stored)?;
        self.finished = true;
        Ok(path)
    }

    fn check_is(&self, found: Metadata) -> io::Result<()> {
        if is_same_file(&found, &self.file.metadata()?) {
            Ok(())
        } else {
            Err(io::Error::other("it was replaced"))
        }
    }

    fn remove(&self) -> io::Result<()> {
        let flags = libc::O_RDONLY | libc::O_NONBLOCK;
        let found = self.directory.open_file(&self.name, flags)?;
        self.check_is(found.metadata()?)?;
        self.directory.remove_with(std::slice::from_ref(&self.name))
    }
}

impl Drop for UnfinishedFile {
    fn drop(&mut self) {
        if !self.finished {
            log_failure(&self.directory.path, self.remove());
        }
    }
}

fn log_failure(directory: &Path, removed: io::Result<()>) {
    if let Err(err) = removed {
        log::warn!("remote files: cannot remove {}: {err}", directory.display());
    }
}

fn remove_stale_files(temporary: &Path, now: SystemTime) {
    let entries = match fs::read_dir(temporary) {
        Ok(entries) => entries,
        Err(err) => return log_failure(temporary, Err(err)),
    };
    for entry in entries.flatten().filter(is_own_directory) {
        let path = entry.path();
        log_failure(&path, remove_if_stale(path.clone(), now));
    }
}

fn remove_if_stale(path: PathBuf, now: SystemTime) -> io::Result<()> {
    let Some(directory) = StoreDirectory::open_unless_in_use(path)? else {
        return Ok(());
    };
    match directory.stale_content(now)? {
        Some(content) => directory.remove_with(&content),
        None => Ok(()),
    }
}

fn is_own_directory(entry: &DirEntry) -> bool {
    is_generated_name(&entry.file_name())
        && entry
            .metadata()
            .is_ok_and(|found| is_private_directory(&found))
}

fn generated_name() -> String {
    format!("{DIRECTORY_PREFIX}{:032x}", rand::random::<u128>())
}

fn is_generated_name(name: &OsStr) -> bool {
    name.to_str()
        .and_then(|name| name.strip_prefix(DIRECTORY_PREFIX))
        .is_some_and(|random| {
            random.len() == 32
                && random
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        })
}

fn is_private_directory(found: &Metadata) -> bool {
    // SAFETY: geteuid takes no arguments and always succeeds.
    let user = unsafe { libc::geteuid() };
    found.is_dir() && found.uid() == user && found.mode() & 0o777 == DIRECTORY_MODE
}

fn is_same_file(one: &Metadata, other: &Metadata) -> bool {
    (one.dev(), one.ino()) == (other.dev(), other.ino())
}

#[cfg(test)]
mod tests;
