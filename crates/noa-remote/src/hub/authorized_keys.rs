use std::ffi::{CStr, CString};
use std::fs::{self, DirBuilder, File, Metadata, OpenOptions, Permissions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

use super::run_dir::is_ours;
use super::{Doing, HubError};

const FILE: &CStr = c"authorized_keys";
const MODE: u32 = 0o600;

pub(super) struct AuthorizedKeys {
    directory: File,
}

impl AuthorizedKeys {
    pub(super) fn lock(home: &Path) -> Result<Self, HubError> {
        let path = home.join(".ssh");
        Self::lock_opened(open_directory(&path)?, &path)
    }

    fn lock_opened(directory: File, path: &Path) -> Result<Self, HubError> {
        let doing = "cannot lock ~/.ssh";
        directory.lock().doing(doing)?;
        let locked = directory.metadata().doing(doing)?;
        let named = fs::symlink_metadata(path).doing(doing)?;
        if (locked.dev(), locked.ino()) != (named.dev(), named.ino()) {
            return Err(io::Error::other("it was replaced during the wait")).doing(doing);
        }
        Ok(Self { directory })
    }

    pub(super) fn read(&self) -> Result<Vec<u8>, HubError> {
        let doing = "cannot read ~/.ssh/authorized_keys";
        let mut file = match self.open(FILE, libc::O_RDONLY | libc::O_NONBLOCK) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) if error.raw_os_error() == Some(libc::ELOOP) => {
                return Err(HubError::UnsafeKeysFile);
            }
            Err(error) => return Err(error).doing(doing),
        };
        let found = file.metadata().doing(doing)?;
        if !found.is_file() || !is_ours(&found) || writable_by_others(&found) {
            return Err(HubError::UnsafeKeysFile);
        }
        let mut text = Vec::new();
        file.read_to_end(&mut text).doing(doing)?;
        Ok(text)
    }

    pub(super) fn write(&self, text: &[u8]) -> Result<(), HubError> {
        self.replace_file(text)
            .doing("cannot write ~/.ssh/authorized_keys")
    }

    fn replace_file(&self, text: &[u8]) -> io::Result<()> {
        let (name, file) = self.create_new_file()?;
        let written = fill(&file, text).and_then(|()| self.rename_to_keys(&name));
        if written.is_err() {
            self.remove(&name)?;
        }
        written?;
        self.directory.sync_all()
    }

    fn create_new_file(&self) -> io::Result<(CString, File)> {
        let mut number = 0_u32;
        loop {
            let name = CString::new(format!("authorized_keys.noa-hub-new-{number}"))?;
            match self.open(&name, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL) {
                Err(error) if error.kind() == ErrorKind::AlreadyExists => number += 1,
                result => return result.map(|file| (name, file)),
            }
        }
    }

    fn open(&self, name: &CStr, flags: libc::c_int) -> io::Result<File> {
        let flags = flags | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: the directory is open and `name` is a C string for the whole call.
        let file = unsafe { libc::openat(self.directory.as_raw_fd(), name.as_ptr(), flags, MODE) };
        succeeded(file)?;
        // SAFETY: openat has just returned this descriptor, and nothing else owns it.
        Ok(unsafe { File::from_raw_fd(file) })
    }

    fn rename_to_keys(&self, name: &CStr) -> io::Result<()> {
        let directory = self.directory.as_raw_fd();
        // SAFETY: the directory is open and both names are C strings for the whole call.
        succeeded(unsafe { libc::renameat(directory, name.as_ptr(), directory, FILE.as_ptr()) })
    }

    fn remove(&self, name: &CStr) -> io::Result<()> {
        // SAFETY: the directory is open and `name` is a C string for the whole call.
        succeeded(unsafe { libc::unlinkat(self.directory.as_raw_fd(), name.as_ptr(), 0) })
    }
}

fn open_directory(path: &Path) -> Result<File, HubError> {
    let doing = "cannot prepare ~/.ssh";
    match DirBuilder::new().mode(0o700).create(path) {
        Err(error) if error.kind() != ErrorKind::AlreadyExists => return Err(error).doing(doing),
        _ => {}
    }
    let unsafe_directory = || HubError::UnsafeSshDirectory(path.to_owned());
    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path);
    let directory = match directory {
        Err(error) if matches!(error.raw_os_error(), Some(libc::ELOOP | libc::ENOTDIR)) => {
            return Err(unsafe_directory());
        }
        result => result.doing(doing)?,
    };
    let found = directory.metadata().doing(doing)?;
    if !is_ours(&found) || writable_by_others(&found) {
        return Err(unsafe_directory());
    }
    Ok(directory)
}

fn writable_by_others(found: &Metadata) -> bool {
    found.mode() & 0o022 != 0
}

fn fill(mut file: &File, text: &[u8]) -> io::Result<()> {
    file.set_permissions(Permissions::from_mode(MODE))?;
    file.write_all(text)?;
    file.sync_all()
}

fn succeeded(result: libc::c_int) -> io::Result<()> {
    if result == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;
    use std::path::PathBuf;

    use super::*;

    struct Home(PathBuf);

    impl Home {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("nk{}-{name}", std::process::id()));
            DirBuilder::new().mode(0o700).create(&path).unwrap();
            Self(path)
        }

        fn ssh(&self) -> PathBuf {
            self.0.join(".ssh")
        }

        fn put_a_link_in_place_of_ssh(&self) {
            fs::rename(self.ssh(), self.0.join("moved")).unwrap();
            let elsewhere = self.0.join("elsewhere");
            fs::create_dir(&elsewhere).unwrap();
            fs::write(elsewhere.join("authorized_keys"), "theirs").unwrap();
            symlink(&elsewhere, self.ssh()).unwrap();
        }

        fn assert_elsewhere_is_unchanged(&self) {
            let elsewhere = self.0.join("elsewhere");
            assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 1);
            assert_eq!(
                fs::read(elsewhere.join("authorized_keys")).unwrap(),
                b"theirs"
            );
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_directory_replaced_during_the_wait_for_its_lock_is_refused() {
        let home = Home::new("wait");
        let opened = open_directory(&home.ssh()).unwrap();
        home.put_a_link_in_place_of_ssh();
        assert!(AuthorizedKeys::lock_opened(opened, &home.ssh()).is_err());
        home.assert_elsewhere_is_unchanged();
    }

    #[test]
    fn a_directory_replaced_under_the_lock_is_not_followed() {
        let home = Home::new("held");
        let keys = AuthorizedKeys::lock(&home.0).unwrap();
        keys.write(b"first").unwrap();
        home.put_a_link_in_place_of_ssh();
        assert_eq!(keys.read().unwrap(), b"first");
        keys.write(b"second").unwrap();
        assert_eq!(
            fs::read(home.0.join("moved/authorized_keys")).unwrap(),
            b"second"
        );
        home.assert_elsewhere_is_unchanged();
    }
}
