use std::fs::{self, DirBuilder, File, OpenOptions, TryLockError};
use std::io::{self, ErrorKind};
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

use super::{Doing, HubError};
use crate::device::DeviceName;

pub(super) struct RunDir(PathBuf);

impl RunDir {
    pub(super) fn open(home: &Path) -> Result<Self, HubError> {
        let hub = home.join(".noa-hub");
        let run = hub.join("run");
        private_directory(&hub)?;
        private_directory(&run)?;
        Ok(Self(run))
    }

    pub(super) fn connect(&self, device: &DeviceName) -> Result<UnixStream, HubError> {
        match UnixStream::connect(self.socket(device)) {
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::NotFound | ErrorKind::ConnectionRefused
                ) =>
            {
                Err(HubError::Offline(device.clone()))
            }
            result => result.doing("cannot connect to the device's socket"),
        }
    }

    pub(super) fn claim(&self, device: &DeviceName) -> io::Result<Option<Claim>> {
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(self.lock(device))?;
        Ok(unless_locked(lock.try_lock())?.then(|| Claim {
            _lock: lock,
            socket: self.socket(device),
        }))
    }

    pub(super) fn is_online(&self, device: &DeviceName) -> io::Result<bool> {
        let lock = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(self.lock(device));
        match lock {
            Ok(lock) => Ok(!unless_locked(lock.try_lock_shared())?),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    fn lock(&self, device: &DeviceName) -> PathBuf {
        self.0.join(format!("{device}.lock"))
    }

    fn socket(&self, device: &DeviceName) -> PathBuf {
        self.0.join(format!("{device}.sock"))
    }
}

fn unless_locked(result: Result<(), TryLockError>) -> io::Result<bool> {
    match result {
        Ok(()) => Ok(true),
        Err(TryLockError::WouldBlock) => Ok(false),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

fn private_directory(path: &Path) -> Result<(), HubError> {
    let doing = "cannot prepare ~/.noa-hub/run";
    match DirBuilder::new().mode(0o700).create(path) {
        Err(error) if error.kind() != ErrorKind::AlreadyExists => return Err(error).doing(doing),
        _ => {}
    }
    let found = fs::symlink_metadata(path).doing(doing)?;
    // SAFETY: geteuid takes no arguments and always succeeds.
    let ours = found.uid() == unsafe { libc::geteuid() };
    if found.is_dir() && ours && found.mode() & 0o777 == 0o700 {
        Ok(())
    } else {
        Err(HubError::UnsafeDirectory(path.to_owned()))
    }
}

pub(super) struct Claim {
    _lock: File,
    socket: PathBuf,
}

impl Claim {
    pub(super) fn listen(&self) -> io::Result<UnixListener> {
        self.remove_socket()?;
        UnixListener::bind(&self.socket)
    }

    pub(super) fn remove_socket(&self) -> io::Result<()> {
        match fs::symlink_metadata(&self.socket) {
            Ok(found) if found.file_type().is_socket() => fs::remove_file(&self.socket),
            Ok(_) => Err(io::Error::new(
                ErrorKind::AlreadyExists,
                format!("{} is not a socket", self.socket.display()),
            )),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }
}
