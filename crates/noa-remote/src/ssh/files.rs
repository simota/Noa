use std::ffi::OsStr;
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
        let path: PathBuf = std::path::absolute(path)
            .doing("cannot resolve a relative directory")?
            .components()
            .collect();
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&path)
            .doing(format!("cannot create {}", path.display()))?;
        let found =
            fs::symlink_metadata(&path).doing(format!("cannot inspect {}", path.display()))?;
        if !found.is_dir() || !is_ours(&found) || found.mode() & 0o777 != 0o700 {
            return Err(SshError::UnsafeDirectory(path));
        }
        path.parent()
            .map_or(Ok(()), |parent| check_parents(parent, user()))?;
        Ok(Self(path))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub(super) fn keep(&self, name: &str, text: &str) -> Result<PathBuf, SshError> {
        let staged = self.stage(name, text)?;
        let mut path = staged.path.clone();
        for number in 2.. {
            match fs::hard_link(&staged.new, &path) {
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                kept => {
                    kept.doing(format!("cannot write {}", path.display()))?;
                    break;
                }
            }
            let found =
                fs::symlink_metadata(&path).doing(format!("cannot inspect {}", path.display()))?;
            if is_private_file(&found) {
                let kept = fs::read(&path).doing(format!("cannot read {}", path.display()))?;
                if kept == text.as_bytes() {
                    break;
                }
            }
            path = self.0.join(match name.split_once('.') {
                Some((stem, kind)) => format!("{stem}.{number}.{kind}"),
                None => format!("{name}.{number}"),
            });
        }
        Ok(path)
    }

    pub(super) fn stage(&self, name: &str, text: &str) -> Result<Staged, SshError> {
        let path = self.0.join(name);
        let doing = format!("cannot write {}", path.display());
        let (mut file, new) = loop {
            let new = self.0.join(unique(name));
            let mut options = OpenOptions::new();
            match options.write(true).create_new(true).mode(0o600).open(&new) {
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                made => break (made.doing(&doing)?, new),
            }
        };
        let staged = Staged { new, path };
        file.write_all(text.as_bytes()).doing(doing)?;
        Ok(staged)
    }

    pub(super) fn socket(&self, name: &str) -> Result<PathBuf, SshError> {
        if Path::new(name).file_name() != Some(OsStr::new(name)) {
            return Err(SshError::UnusablePath {
                path: name.into(),
                reason: "it is not the name of a file",
            });
        }
        Ok(self.0.join(name))
    }
}

pub(super) struct Staged {
    pub(super) new: PathBuf,
    pub(super) path: PathBuf,
}

impl Staged {
    pub(super) fn publish(self) -> Result<PathBuf, SshError> {
        let doing = format!("cannot write {}", self.path.display());
        fs::rename(&self.new, &self.path).doing(doing)?;
        Ok(self.path.clone())
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.new);
    }
}

/// Whoever can write to a directory can rename what is in it. In a sticky one, only
/// the owner of an entry can, also when it is a symlink (sticky(7)).
fn check_parents(directory: &Path, user: libc::uid_t) -> Result<(), SshError> {
    let directory: PathBuf = directory.components().collect();
    for parent in directory.ancestors() {
        let inspecting = || format!("cannot inspect {}", parent.display());
        let found = fs::symlink_metadata(parent).doing(inspecting())?;
        if ![user, 0].contains(&found.uid()) {
            return Err(SshError::UnsafeParent(parent.to_owned()));
        }
        if found.is_symlink() {
            let target = fs::read_link(parent).doing(inspecting())?;
            check_parents(&parent.with_file_name("").join(target), user)?;
            continue;
        }
        if found.mode() & 0o022 != 0 && found.mode() & 0o1000 == 0 {
            return Err(SshError::UnsafeParent(parent.to_owned()));
        }
    }
    Ok(())
}

pub(super) fn unique(name: &str) -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let number = NEXT.fetch_add(1, Ordering::Relaxed);
    format!(".{name}.{}-{number}", std::process::id())
}

fn user() -> libc::uid_t {
    // SAFETY: geteuid takes no arguments and always succeeds.
    unsafe { libc::geteuid() }
}

fn is_ours(found: &fs::Metadata) -> bool {
    found.uid() == user()
}

pub(super) fn is_private_file(found: &fs::Metadata) -> bool {
    found.is_file() && is_ours(found) && found.mode() & 0o177 == 0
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
        assert!(matches!(
            PrivateDir::open(&link.join("")),
            Err(SshError::UnsafeDirectory(_))
        ));
        fs::set_permissions(&path, fs::Permissions::from_mode(0o750)).unwrap();
        assert!(matches!(
            PrivateDir::open(&path),
            Err(SshError::UnsafeDirectory(_))
        ));
    }

    #[test]
    fn a_directory_that_others_can_replace_is_refused() {
        let temp = TempDir::new();
        let shared = temp.0.join("shared");
        PrivateDir::open(&shared.join("ours")).unwrap();
        let link = temp.0.join("link");
        symlink("shared/ours", &link).unwrap();
        symlink("link", temp.0.join("link to a link")).unwrap();
        let through_links = temp.0.join("link to a link/inner");
        for (mode, refused) in [
            (0o755, false),
            (0o775, true),
            (0o702, true),
            (0o1777, false),
        ] {
            fs::set_permissions(&shared, fs::Permissions::from_mode(mode)).unwrap();
            for path in [&shared.join("ours"), &through_links] {
                match PrivateDir::open(path) {
                    Ok(_) => assert!(!refused, "{mode:o} {}", path.display()),
                    Err(SshError::UnsafeParent(parent)) => {
                        assert!(refused, "{mode:o} {}", path.display());
                        assert!(parent.ends_with("shared"), "{}", parent.display());
                    }
                    Err(error) => panic!("{error}"),
                }
            }
        }
    }

    #[test]
    fn a_link_that_its_owner_can_replace_is_refused() {
        let temp = TempDir::new();
        let link = temp.0.join("link");
        symlink("/", &link).unwrap();
        let us = fs::symlink_metadata(&link).unwrap().uid();
        for path in [link.clone(), link.join(""), link.join("usr")] {
            check_parents(&path, us).unwrap();
            match check_parents(&path, us + 1) {
                Err(SshError::UnsafeParent(parent)) => assert_eq!(parent, link),
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn a_socket_is_a_name_in_the_directory() {
        let temp = TempDir::new();
        let directory = PrivateDir::open(&temp.0).unwrap();
        assert_eq!(directory.socket("s:1").unwrap(), temp.0.join("s:1"));
        for bad in ["", ".", "..", "a/b", "../a", "/tmp/a", "a/"] {
            assert!(directory.socket(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_written_file_is_private_and_replaces_the_old_one() {
        let temp = TempDir::new();
        let directory = PrivateDir::open(&temp.0).unwrap();
        let write = |text| directory.stage("file", text).unwrap().publish().unwrap();
        write("a long first text");
        let path = write("second");
        assert_eq!(fs::read_to_string(&path).unwrap(), "second");
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        assert_eq!(fs::read_dir(&temp.0).unwrap().count(), 1);
    }

    #[test]
    fn a_kept_file_never_changes_and_is_used_again_for_the_same_text() {
        let temp = TempDir::new();
        let directory = PrivateDir::open(&temp.0).unwrap();
        for (text, name) in [
            ("one", "a.k"),
            ("two", "a.2.k"),
            ("one", "a.k"),
            ("three", "a.3.k"),
            ("two", "a.2.k"),
        ] {
            let path = directory.keep("a.k", text).unwrap();
            assert_eq!(path, temp.0.join(name));
            assert_eq!(fs::read_to_string(&path).unwrap(), text);
        }
        assert_eq!(fs::read_dir(&temp.0).unwrap().count(), 3);
    }

    #[test]
    fn only_a_private_file_is_used_again() {
        let temp = TempDir::new();
        let directory = PrivateDir::open(&temp.0.join("ours")).unwrap();
        let outside = temp.0.join("outside");
        fs::write(&outside, "text").unwrap();
        fs::set_permissions(&outside, fs::Permissions::from_mode(0o600)).unwrap();
        symlink(&outside, directory.path().join("a.k")).unwrap();
        symlink("nothing", directory.path().join("a.2.k")).unwrap();
        fs::create_dir(directory.path().join("a.3.k")).unwrap();
        let loose = directory.path().join("a.4.k");
        fs::write(&loose, "text").unwrap();
        fs::set_permissions(&loose, fs::Permissions::from_mode(0o620)).unwrap();
        for _ in 0..2 {
            let path = directory.keep("a.k", "text").unwrap();
            assert_eq!(path, directory.path().join("a.5.k"));
            assert_eq!(fs::read_to_string(&path).unwrap(), "text");
        }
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
