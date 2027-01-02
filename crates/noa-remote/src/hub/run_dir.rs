use std::fs::{self, DirBuilder, File, OpenOptions, TryLockError};
use std::io::{self, ErrorKind, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use super::wire::Peer;
use super::{Doing, HubError};
use crate::device::DeviceName;

const END_POLL: Duration = Duration::from_millis(5);

#[derive(Clone)]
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

    pub(super) fn hold_session(&self, device: &DeviceName) -> io::Result<SessionsLock> {
        let sessions = self.sessions(device)?;
        let mut shared = whole_file(libc::F_RDLCK as libc::c_short);
        record_lock(&sessions, libc::F_SETLKW, &mut shared)?;
        Ok(SessionsLock(sessions))
    }

    pub(super) fn shut_out_sessions(&self, device: &DeviceName) -> io::Result<SessionsLock> {
        let sessions = self.sessions(device)?;
        while !lock_alone(&sessions)? {
            if let Some(process) = session_process(&sessions)? {
                kill(process)?;
            }
            thread::sleep(END_POLL);
        }
        (&sessions).write_all(b"\n")?;
        Ok(SessionsLock(sessions))
    }

    pub(super) fn is_shut_out(&self, peer: &Peer) -> bool {
        let epoch = match fs::symlink_metadata(self.sessions_file(&peer.device)) {
            Ok(sessions) => sessions.len(),
            Err(error) if error.kind() == ErrorKind::NotFound => 0,
            Err(_) => return true,
        };
        epoch != peer.epoch
    }

    fn sessions(&self, device: &DeviceName) -> io::Result<File> {
        OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(self.sessions_file(device))
    }

    fn sessions_file(&self, device: &DeviceName) -> PathBuf {
        self.0.join(format!("{device}.sessions"))
    }

    fn lock(&self, device: &DeviceName) -> PathBuf {
        self.0.join(format!("{device}.lock"))
    }

    fn socket(&self, device: &DeviceName) -> PathBuf {
        self.0.join(format!("{device}.sock"))
    }
}

/// POSIX `fcntl` drops a process's record locks when it closes any descriptor of
/// the file, so each process opens `<device>.sessions` once and keeps it open.
pub(super) struct SessionsLock(File);

impl SessionsLock {
    pub(super) fn epoch(&self) -> io::Result<u64> {
        Ok(self.0.metadata()?.len())
    }
}

/// POSIX `fcntl` may report a lock held by another process as EACCES or EAGAIN.
fn lock_alone(sessions: &File) -> io::Result<bool> {
    let mut alone = whole_file(libc::F_WRLCK as libc::c_short);
    match record_lock(sessions, libc::F_SETLK, &mut alone) {
        Ok(()) => Ok(true),
        Err(error) if matches!(error.raw_os_error(), Some(libc::EACCES | libc::EAGAIN)) => {
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

fn kill(process: libc::pid_t) -> io::Result<()> {
    // SAFETY: kill takes no pointers.
    if unsafe { libc::kill(process, libc::SIGKILL) } == -1 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::ESRCH) {
            return Err(error);
        }
    }
    Ok(())
}

fn session_process(sessions: &File) -> io::Result<Option<libc::pid_t>> {
    let mut lock = whole_file(libc::F_WRLCK as libc::c_short);
    record_lock(sessions, libc::F_GETLK, &mut lock)?;
    if lock.l_type == libc::F_UNLCK as libc::c_short {
        Ok(None)
    } else if lock.l_pid > 0 {
        Ok(Some(lock.l_pid))
    } else {
        Err(io::Error::other(
            "a session runs in a process that is not visible from here",
        ))
    }
}

fn whole_file(kind: libc::c_short) -> libc::flock {
    // SAFETY: flock is plain integers, and zero is a value of each of them.
    let mut lock: libc::flock = unsafe { std::mem::zeroed() };
    lock.l_type = kind;
    lock.l_whence = libc::SEEK_SET as libc::c_short;
    lock
}

fn record_lock(file: &File, command: libc::c_int, lock: &mut libc::flock) -> io::Result<()> {
    // SAFETY: `file` is open and `lock` is a valid flock for the whole call.
    match unsafe { libc::fcntl(file.as_raw_fd(), command, std::ptr::from_mut(lock)) } {
        -1 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

pub(super) fn is_ours(found: &fs::Metadata) -> bool {
    // SAFETY: geteuid takes no arguments and always succeeds.
    found.uid() == unsafe { libc::geteuid() }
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
    if found.is_dir() && is_ours(&found) && found.mode() & 0o777 == 0o700 {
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
