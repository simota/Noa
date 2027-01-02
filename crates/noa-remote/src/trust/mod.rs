mod contents;
mod fingerprint;

use std::fmt;
use std::fs::{self, DirBuilder, File, Metadata, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Deserializer, Serialize};

use crate::device::{DeviceName, PublicKey};
use contents::{Contents, Header, VERSION};
pub use fingerprint::{Fingerprint, InvalidFingerprint};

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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PendingDevice {
    pub role: Role,
    pub name: DeviceName,
    pub key: PublicKey,
    #[serde(deserialize_with = "present_even_if_null")]
    pub previously_approved: Option<Fingerprint>,
    pub requested_at_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listing {
    pub viewers: Vec<ApprovedDevice>,
    pub hosts: Vec<ApprovedDevice>,
    pub pending: Vec<PendingDevice>,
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
    #[error("the {role} {name} is now approved with another key; compare its fingerprint again")]
    ApprovedWithOtherKey { role: Role, name: DeviceName },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Revision(Option<FileIdentity>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FileIdentity {
    inode: u64,
    size: u64,
    changed: (i64, i64),
}

impl From<&Metadata> for FileIdentity {
    fn from(found: &Metadata) -> Self {
        Self {
            inode: found.ino(),
            size: found.size(),
            changed: (found.ctime(), found.ctime_nsec()),
        }
    }
}

pub struct TrustStore {
    directory: PathBuf,
    file: PathBuf,
}

impl TrustStore {
    pub fn new(directory: impl Into<PathBuf>) -> Self {
        let directory = directory.into();
        Self {
            file: directory.join("trust.json"),
            directory,
        }
    }

    pub fn request(
        &self,
        role: Role,
        name: &DeviceName,
        key: &PublicKey,
    ) -> Result<Access, TrustError> {
        let lock = self.lock()?;
        let mut contents = self.load()?;
        let access = contents.access(role, name, key);
        if access != Access::Approved && contents.record_request(role, name, key, unix_now_ms()) {
            self.replace_file(&lock, &contents)?;
        }
        Ok(access)
    }

    pub fn approve(
        &self,
        role: Role,
        name: &DeviceName,
        fingerprint: &Fingerprint,
    ) -> Result<(), TrustError> {
        self.change(|contents| {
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

    pub fn revoke(
        &self,
        role: Role,
        name: &DeviceName,
        fingerprint: &Fingerprint,
    ) -> Result<(), TrustError> {
        self.change(|contents| {
            let name = name.clone();
            match contents.take_approved(role, &name) {
                None => Err(TrustError::NotApproved { role, name }),
                Some(key) if key.fingerprint() != *fingerprint => {
                    Err(TrustError::ApprovedWithOtherKey { role, name })
                }
                Some(_) => Ok(()),
            }
        })
    }

    pub fn dismiss(&self, role: Role, name: &DeviceName) -> Result<(), TrustError> {
        self.change(|contents| {
            let name = name.clone();
            contents
                .take_pending(role, &name)
                .map(drop)
                .ok_or(TrustError::NotPending { role, name })
        })
    }

    pub fn list(&self) -> Result<Listing, TrustError> {
        Ok(self.load()?.into_listing())
    }

    pub(crate) fn list_if_changed(
        &self,
        last_read: &mut Option<FileIdentity>,
    ) -> Result<Option<Listing>, TrustError> {
        let now = fs::metadata(&self.file).map(|found| FileIdentity::from(&found));
        if now.is_ok_and(|now| *last_read == Some(now)) {
            return Ok(None);
        }
        *last_read = None;
        let Some((identity, bytes)) = read(&self.file)? else {
            return Ok(Some(Contents::default().into_listing()));
        };
        let listing = self.parse(&bytes)?.into_listing();
        *last_read = Some(identity);
        Ok(Some(listing))
    }

    pub fn revision(&self) -> Result<Revision, TrustError> {
        let Some((identity, bytes)) = read(&self.file)? else {
            return Ok(Revision(None));
        };
        self.parse(&bytes)?;
        Ok(Revision(Some(identity)))
    }

    fn load(&self) -> Result<Contents, TrustError> {
        read(&self.file)?.map_or_else(|| Ok(Contents::default()), |(_, bytes)| self.parse(&bytes))
    }

    fn parse(&self, bytes: &[u8]) -> Result<Contents, TrustError> {
        let header: Header =
            serde_json::from_slice(bytes).map_err(|source| self.damaged(source))?;
        if header.version != VERSION {
            return Err(TrustError::OtherVersion {
                path: self.file.clone(),
                found: header.version,
            });
        }
        Contents::parse(bytes).map_err(|source| self.damaged(source))
    }

    fn damaged(&self, source: serde_json::Error) -> TrustError {
        TrustError::Damaged {
            path: self.file.clone(),
            source,
        }
    }

    fn change(
        &self,
        change: impl FnOnce(&mut Contents) -> Result<(), TrustError>,
    ) -> Result<(), TrustError> {
        let lock = self.lock()?;
        let mut contents = self.load()?;
        change(&mut contents)?;
        self.replace_file(&lock, &contents)
    }

    fn replace_file(&self, _lock: &File, contents: &Contents) -> Result<(), TrustError> {
        let staging = self.directory.join("trust.json.new");
        remove_if_present(&staging)?;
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
}

fn read(path: &Path) -> Result<Option<(FileIdentity, Vec<u8>)>, TrustError> {
    let mut file = match File::open(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        result => result.doing("cannot read", path)?,
    };
    let identity = FileIdentity::from(&file.metadata().doing("cannot read", path)?);
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).doing("cannot read", path)?;
    Ok(Some((identity, bytes)))
}

fn remove_if_present(path: &Path) -> Result<(), TrustError> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        result => result.doing("cannot remove", path),
    }
}

fn present_even_if_null<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Fingerprint>, D::Error> {
    Option::deserialize(deserializer)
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

#[cfg(test)]
pub(crate) mod testing {
    use super::*;

    type Change = fn(&TrustStore, Role, &ApprovedDevice);

    pub(crate) const WAYS_TO_LOSE_AN_APPROVAL: [(&str, Change); 4] = [
        ("a revocation", |store, role, device| {
            let shown = device.key.fingerprint();
            store.revoke(role, &device.name, &shown).unwrap();
        }),
        ("another file of the same size", |store, _, device| {
            let text = fs::read_to_string(&store.file).unwrap();
            let other = text.replace(&device.key.to_string(), &key('Z').to_string());
            assert_ne!(other, text);
            assert_eq!(other.len(), text.len());
            put_in_its_place(store, other.as_bytes());
        }),
        ("no file", |store, _, _| {
            fs::remove_file(&store.file).unwrap();
        }),
        ("a damaged file", |store, _, _| {
            fs::write(&store.file, "{").unwrap();
        }),
    ];

    pub(crate) fn put_in_its_place(store: &TrustStore, contents: &[u8]) {
        let beside = store.directory.join("other.json");
        fs::write(&beside, contents).unwrap();
        fs::rename(beside, &store.file).unwrap();
    }

    pub(crate) fn key(last: char) -> PublicKey {
        let zeros = "A".repeat(42);
        format!("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI{zeros}{last}")
            .parse()
            .unwrap()
    }

    pub(crate) fn approve(store: &TrustStore, role: Role, device: &ApprovedDevice) {
        let ApprovedDevice { name, key } = device;
        if store.request(role, name, key).unwrap() != Access::Approved {
            store.approve(role, name, &key.fingerprint()).unwrap();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ssh::testing::TempDir;

    #[test]
    fn only_a_file_with_another_identity_than_the_last_one_read_is_parsed() {
        let temp = TempDir::new();
        let store = TrustStore::new(&temp.0);
        fs::write(&store.file, "{").unwrap();
        let identity = FileIdentity::from(&fs::metadata(&store.file).unwrap());

        let mut last_read = Some(identity);
        assert!(matches!(store.list_if_changed(&mut last_read), Ok(None)));
        assert_eq!(last_read, Some(identity));
        for other in [
            FileIdentity {
                inode: identity.inode + 1,
                ..identity
            },
            FileIdentity {
                size: identity.size + 1,
                ..identity
            },
            FileIdentity {
                changed: (identity.changed.0, identity.changed.1 + 1),
                ..identity
            },
        ] {
            let mut last_read = Some(other);
            for _ in 0..2 {
                let looked = store.list_if_changed(&mut last_read);
                assert!(matches!(looked, Err(TrustError::Damaged { .. })));
                assert_eq!(last_read, None);
            }
        }

        fs::remove_file(&store.file).unwrap();
        let mut last_read = Some(identity);
        for _ in 0..2 {
            let listing = store.list_if_changed(&mut last_read).unwrap().unwrap();
            assert_eq!(listing, Contents::default().into_listing());
            assert_eq!(last_read, None);
        }
    }
}
