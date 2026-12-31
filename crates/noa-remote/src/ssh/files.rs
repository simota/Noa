use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use super::{Doing, SshError};

/// `sizeof(sun_path)` is 104 in macOS `sys/un.h`, and a NUL ends it.
const SOCKET_PATH_LIMIT: usize = 103;
/// OpenSSH `muxserver_listen` binds `<ControlPath>.<16 random characters>` first.
const CONTROL_PATH_LIMIT: usize = SOCKET_PATH_LIMIT - 17;

#[derive(Clone, Debug)]
pub struct PrivateDir(PathBuf);

impl PrivateDir {
    pub fn open(path: &Path) -> Result<Self, SshError> {
        let path = std::path::absolute(path).doing("cannot resolve a relative directory")?;
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&path)
            .doing(format!("cannot create {}", path.display()))?;
        let found =
            fs::symlink_metadata(&path).doing(format!("cannot inspect {}", path.display()))?;
        if found.is_dir() && is_ours(&found) && found.mode() & 0o777 == 0o700 {
            Ok(Self(path))
        } else {
            Err(SshError::UnsafeDirectory(path))
        }
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub(super) fn write(&self, name: &str, text: &str) -> Result<PathBuf, SshError> {
        let path = self.0.join(name);
        let new = self.0.join(unique(name));
        let written = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&new)
            .and_then(|mut file| file.write_all(text.as_bytes()))
            .and_then(|()| fs::rename(&new, &path));
        written.doing(format!("cannot write {}", path.display()))?;
        Ok(path)
    }
}

pub(super) fn unique(name: &str) -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let number = NEXT.fetch_add(1, Ordering::Relaxed);
    format!(".{name}.{}-{number}", std::process::id())
}

pub(super) fn is_ours(found: &fs::Metadata) -> bool {
    // SAFETY: geteuid takes no arguments and always succeeds.
    found.uid() == unsafe { libc::geteuid() }
}

pub(super) fn check_socket_path(path: &Path) -> Result<(), SshError> {
    check_length(path, SOCKET_PATH_LIMIT)
}

pub(super) fn check_control_path(path: &Path) -> Result<(), SshError> {
    check_length(path, CONTROL_PATH_LIMIT)
}

fn check_length(path: &Path, limit: usize) -> Result<(), SshError> {
    let length = path.as_os_str().len();
    if length <= limit {
        return Ok(());
    }
    Err(SshError::SocketPathTooLong {
        path: path.to_owned(),
        length,
        limit,
    })
}

pub(super) fn remove_stale_socket(path: &Path) -> Result<(), SshError> {
    let inspecting = || format!("cannot inspect {}", path.display());
    let found = match fs::symlink_metadata(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        found => found.doing(inspecting())?,
    };
    if !found.file_type().is_socket() {
        return Err(SshError::NotASocket(path.to_owned()));
    }
    match UnixStream::connect(path) {
        Ok(_) => Err(SshError::SocketInUse(path.to_owned())),
        Err(error) if error.kind() == ErrorKind::ConnectionRefused => {
            fs::remove_file(path).doing(format!("cannot remove {}", path.display()))
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).doing(inspecting()),
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::os::unix::net::UnixListener;
    use std::time::{Duration, Instant};

    use super::super::testing::TempDir;
    use super::*;

    #[test]
    fn a_private_directory_is_made_with_its_parents_and_never_loosened() {
        let temp = TempDir::new();
        let path = temp.0.join("a/b");
        PrivateDir::open(&path).unwrap();
        for made in [&path, &temp.0.join("a")] {
            assert_eq!(fs::metadata(made).unwrap().mode() & 0o777, 0o700);
        }
        PrivateDir::open(&path).unwrap();

        let link = temp.0.join("link");
        symlink(&path, &link).unwrap();
        assert!(matches!(
            PrivateDir::open(&link),
            Err(SshError::UnsafeDirectory(_))
        ));
        fs::set_permissions(&path, fs::Permissions::from_mode(0o750)).unwrap();
        assert!(matches!(
            PrivateDir::open(&path),
            Err(SshError::UnsafeDirectory(_))
        ));
    }

    #[test]
    fn a_written_file_is_private_and_replaces_the_old_one() {
        let temp = TempDir::new();
        let directory = PrivateDir::open(&temp.0).unwrap();
        directory.write("file", "a long first text").unwrap();
        let path = directory.write("file", "second").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "second");
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        assert_eq!(fs::read_dir(&temp.0).unwrap().count(), 1);
    }

    #[test]
    fn a_socket_path_that_does_not_fit_is_an_error_that_says_so() {
        let path = |length: usize| PathBuf::from(format!("/{}", "x".repeat(length - 1)));
        check_socket_path(&path(103)).unwrap();
        check_control_path(&path(86)).unwrap();
        for (error, reason) in [
            (check_socket_path(&path(104)), "104 bytes, and at most 103"),
            (check_control_path(&path(87)), "87 bytes, and at most 86"),
        ] {
            let error = error.unwrap_err().to_string();
            assert!(error.contains(reason), "{error}");
        }
    }

    #[test]
    fn only_a_socket_without_a_listener_is_removed() {
        let temp = TempDir::new();
        let path = temp.0.join("s");
        remove_stale_socket(&path).unwrap();

        let listener = UnixListener::bind(&path).unwrap();
        assert!(matches!(
            remove_stale_socket(&path),
            Err(SshError::SocketInUse(_))
        ));
        drop(listener);
        let deadline = Instant::now() + Duration::from_secs(120);
        while let Err(error) = remove_stale_socket(&path) {
            let held_by_a_forked_child = matches!(error, SshError::SocketInUse(_));
            assert!(held_by_a_forked_child, "{error}");
            assert!(Instant::now() < deadline, "{error}");
            std::thread::yield_now();
        }
        assert!(!path.exists());

        fs::write(&path, "kept").unwrap();
        assert!(matches!(
            remove_stale_socket(&path),
            Err(SshError::NotASocket(_))
        ));
        assert_eq!(fs::read_to_string(&path).unwrap(), "kept");
    }
}
