mod contents;
mod fingerprint;

use std::fmt;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::device::{DeviceName, PublicKey};
use contents::{Contents, Header, VERSION, push_pending};
pub use fingerprint::{Fingerprint, InvalidFingerprint};

const REQUEST_REWRITE_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Viewer,
    Host,
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Viewer => "viewer",
            Self::Host => "host",
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub enum Access {
    Approved,
    Pending,
    KeyChanged,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovedDevice {
    pub name: DeviceName,
    pub key: PublicKey,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingDevice {
    pub role: Role,
    pub name: DeviceName,
    pub key: PublicKey,
    pub approved_key: Option<PublicKey>,
    pub requested_at_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listing {
    pub viewers: Vec<ApprovedDevice>,
    pub hosts: Vec<ApprovedDevice>,
    pub pending: Vec<PendingDevice>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PendingEntry {
    role: Role,
    name: DeviceName,
    key: PublicKey,
    requested_at_unix_ms: u64,
}

impl PendingEntry {
    fn is_for(&self, role: Role, name: &DeviceName) -> bool {
        self.role == role && self.name == *name
    }
}

#[derive(Debug, thiserror::Error)]
pub enum TrustError {
    #[error("{doing} {}: {source}", path.display())]
    Io {
        doing: &'static str,
        path: PathBuf,
        source: io::Error,
    },
    #[error("{} is damaged, so nothing is approved: {source}", path.display())]
    Damaged {
        path: PathBuf,
        source: serde_json::Error,
    },
    #[error("{} has version {found} and this Noa reads version {VERSION}, so nothing is approved", path.display())]
    OtherVersion { path: PathBuf, found: u32 },
    #[error("no {role} named {name} is waiting for approval")]
    NotPending { role: Role, name: DeviceName },
    #[error("the {role} {name} now asks with another key; compare its fingerprint again")]
    OtherFingerprint { role: Role, name: DeviceName },
    #[error("no {role} named {name} is approved")]
    NotApproved { role: Role, name: DeviceName },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Revision(Option<FileIdentity>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileIdentity {
    inode: u64,
    size: u64,
    changed: (i64, i64),
}

pub struct TrustStore(Arc<Shared>);

struct Shared {
    directory: PathBuf,
    file: PathBuf,
    unwritten: Mutex<Unwritten>,
}

#[derive(Default)]
struct Unwritten {
    requests: Vec<PendingEntry>,
    writer: Option<JoinHandle<()>>,
}

impl TrustStore {
    pub fn new(directory: impl Into<PathBuf>) -> Self {
        let directory = directory.into();
        Self(Arc::new(Shared {
            file: directory.join("trust.json"),
            directory,
            unwritten: Mutex::default(),
        }))
    }

    pub fn request(
        &self,
        role: Role,
        name: &DeviceName,
        key: &PublicKey,
    ) -> Result<Access, TrustError> {
        let mut unwritten = self.0.unwritten();
        let mut contents = self.0.load()?;
        let access = contents.access(role, name, key);
        if access == Access::Approved {
            return Ok(access);
        }
        contents.record_all(&unwritten.requests);
        let now = unix_now_ms();
        let entry = PendingEntry {
            role,
            name: name.clone(),
            key: key.clone(),
            requested_at_unix_ms: contents
                .newest_request_unix_ms()
                .map_or(now, |newest| newest.max(now)),
        };
        if contents.record(entry.clone()) {
            push_pending(&mut unwritten.requests, entry);
        }
        if !unwritten.requests.is_empty()
            && unwritten.writer.is_none()
            && let Some(wait) = self.0.write_requests(&mut unwritten)?
        {
            unwritten.writer = Some(self.0.write_requests_after(wait)?);
        }
        Ok(access)
    }

    pub fn approve(
        &self,
        role: Role,
        name: &DeviceName,
        fingerprint: &Fingerprint,
    ) -> Result<(), TrustError> {
        self.0.change(|contents| {
            let name = name.clone();
            match contents.take_pending(role, &name) {
                None => Err(TrustError::NotPending { role, name }),
                Some(key) if key.fingerprint() != *fingerprint => {
                    Err(TrustError::OtherFingerprint { role, name })
                }
                Some(key) => {
                    contents.approve(role, ApprovedDevice { name, key });
                    Ok(())
                }
            }
        })
    }

    pub fn revoke(&self, role: Role, name: &DeviceName) -> Result<(), TrustError> {
        self.0.change(|contents| {
            let name = name.clone();
            contents
                .revoke(role, &name)
                .then_some(())
                .ok_or(TrustError::NotApproved { role, name })
        })
    }

    pub fn dismiss(&self, role: Role, name: &DeviceName) -> Result<(), TrustError> {
        self.0.change(|contents| {
            let name = name.clone();
            contents
                .take_pending(role, &name)
                .map(drop)
                .ok_or(TrustError::NotPending { role, name })
        })
    }

    pub fn list(&self) -> Result<Listing, TrustError> {
        let unwritten = self.0.unwritten();
        let mut contents = self.0.load()?;
        contents.record_all(&unwritten.requests);
        Ok(contents.into_listing())
    }

    pub fn revision(&self) -> Result<Revision, TrustError> {
        let found = self.0.metadata()?;
        Ok(Revision(found.map(|found| FileIdentity {
            inode: found.ino(),
            size: found.size(),
            changed: (found.ctime(), found.ctime_nsec()),
        })))
    }
}

impl Drop for TrustStore {
    fn drop(&mut self) {
        let writer = self.0.unwritten().writer.take();
        if let Some(writer) = writer {
            writer.join().expect("the writer does not panic");
        }
    }
}

impl Shared {
    fn unwritten(&self) -> MutexGuard<'_, Unwritten> {
        self.unwritten
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn load(&self) -> Result<Contents, TrustError> {
        let bytes = match fs::read(&self.file) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Contents::default()),
            result => result.doing("cannot read", &self.file)?,
        };
        let damaged = |source| TrustError::Damaged {
            path: self.file.clone(),
            source,
        };
        let header: Header = serde_json::from_slice(&bytes).map_err(damaged)?;
        if header.version != VERSION {
            return Err(TrustError::OtherVersion {
                path: self.file.clone(),
                found: header.version,
            });
        }
        Contents::parse(&bytes).map_err(damaged)
    }

    fn change(
        &self,
        change: impl FnOnce(&mut Contents) -> Result<(), TrustError>,
    ) -> Result<(), TrustError> {
        let mut unwritten = self.unwritten();
        let lock = self.lock()?;
        self.rewrite(&lock, &mut unwritten, change)
    }

    fn write_requests(&self, unwritten: &mut Unwritten) -> Result<Option<Duration>, TrustError> {
        let lock = self.lock()?;
        let wait = self.time_until_next_request_rewrite()?;
        if wait.is_none() {
            self.rewrite(&lock, unwritten, |_| Ok(()))?;
        }
        Ok(wait)
    }

    fn write_requests_after(
        self: &Arc<Self>,
        wait: Duration,
    ) -> Result<JoinHandle<()>, TrustError> {
        let shared = Arc::clone(self);
        thread::Builder::new()
            .name("noa-trust-writer".to_owned())
            .spawn(move || {
                let mut next = Some(wait);
                while let Some(wait) = next {
                    thread::sleep(wait);
                    let mut unwritten = shared.unwritten();
                    next = shared.write_requests(&mut unwritten).unwrap_or(None);
                    if next.is_none() {
                        unwritten.writer = None;
                    }
                }
            })
            .doing("cannot start a thread to write", &self.file)
    }

    fn time_until_next_request_rewrite(&self) -> Result<Option<Duration>, TrustError> {
        let Some(found) = self.metadata()? else {
            return Ok(None);
        };
        let modified = found.modified().doing("cannot read", &self.file)?;
        Ok(SystemTime::now()
            .duration_since(modified)
            .ok()
            .and_then(|age| REQUEST_REWRITE_INTERVAL.checked_sub(age))
            .filter(|wait| !wait.is_zero()))
    }

    fn rewrite(
        &self,
        _lock: &File,
        unwritten: &mut Unwritten,
        change: impl FnOnce(&mut Contents) -> Result<(), TrustError>,
    ) -> Result<(), TrustError> {
        let before = self.load()?;
        let mut contents = before.clone();
        contents.record_all(&unwritten.requests);
        change(&mut contents)?;
        if contents != before {
            self.replace_file(&contents)?;
        }
        unwritten.requests.clear();
        Ok(())
    }

    fn replace_file(&self, contents: &Contents) -> Result<(), TrustError> {
        let staging = self.directory.join("trust.json.new");
        match fs::remove_file(&staging) {
            Err(error) if error.kind() != ErrorKind::NotFound => {
                return Err(error).doing("cannot remove", &staging);
            }
            _ => {}
        }
        let mut json = serde_json::to_vec_pretty(contents).expect("the contents are plain data");
        json.push(b'\n');
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&staging)
            .doing("cannot create", &staging)?;
        file.write_all(&json).doing("cannot write", &staging)?;
        file.sync_all().doing("cannot write", &staging)?;
        fs::rename(&staging, &self.file).doing("cannot replace", &self.file)
    }

    fn lock(&self) -> Result<File, TrustError> {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.directory)
            .doing("cannot create", &self.directory)?;
        let path = self.directory.join("trust.lock");
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)
            .doing("cannot open", &path)?;
        loop {
            match lock.lock() {
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                result => return result.map(|()| lock).doing("cannot lock", &path),
            }
        }
    }

    fn metadata(&self) -> Result<Option<fs::Metadata>, TrustError> {
        match fs::metadata(&self.file) {
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            result => result.map(Some).doing("cannot read", &self.file),
        }
    }
}

impl Contents {
    fn record_all(&mut self, requests: &[PendingEntry]) {
        for request in requests {
            self.record(request.clone());
        }
    }
}

trait Doing<T> {
    fn doing(self, doing: &'static str, path: &Path) -> Result<T, TrustError>;
}

impl<T> Doing<T> for io::Result<T> {
    fn doing(self, doing: &'static str, path: &Path) -> Result<T, TrustError> {
        self.map_err(|source| TrustError::Io {
            doing,
            path: path.to_owned(),
            source,
        })
    }
}

fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64)
}
