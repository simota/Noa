use std::fs::{self, DirBuilder, File, OpenOptions, Permissions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use super::run_dir::is_ours;
use super::{Doing, HubError};

const MODE: u32 = 0o600;

pub(super) struct AuthorizedKeys {
    locked_directory: File,
    file: PathBuf,
    new_file: PathBuf,
}

impl AuthorizedKeys {
    pub(super) fn lock(home: &Path) -> Result<Self, HubError> {
        let doing = "cannot prepare ~/.ssh";
        let path = home.join(".ssh");
        match DirBuilder::new().mode(0o700).create(&path) {
            Err(error) if error.kind() != ErrorKind::AlreadyExists => {
                return Err(error).doing(doing);
            }
            _ => {}
        }
        let found = fs::symlink_metadata(&path).doing(doing)?;
        if !found.is_dir() || !is_ours(&found) || found.mode() & 0o022 != 0 {
            return Err(HubError::UnsafeSshDirectory(path));
        }
        let locked_directory = File::open(&path).doing(doing)?;
        locked_directory.lock().doing("cannot lock ~/.ssh")?;
        Ok(Self {
            locked_directory,
            file: path.join("authorized_keys"),
            new_file: path.join("authorized_keys.noa-hub-new"),
        })
    }

    pub(super) fn read(&self) -> Result<Vec<u8>, HubError> {
        let doing = "cannot read ~/.ssh/authorized_keys";
        match fs::symlink_metadata(&self.file) {
            Ok(found) if found.is_file() && is_ours(&found) => {}
            Ok(_) => return Err(HubError::UnsafeKeysFile(self.file.clone())),
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error).doing(doing),
        }
        let mut text = Vec::new();
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&self.file)
            .and_then(|mut file| file.read_to_end(&mut text))
            .doing(doing)?;
        Ok(text)
    }

    pub(super) fn write(&self, text: &[u8]) -> Result<(), HubError> {
        self.replace_file(text)
            .doing("cannot write ~/.ssh/authorized_keys")
    }

    fn replace_file(&self, text: &[u8]) -> io::Result<()> {
        self.remove_new_file()?;
        let written = self
            .write_new_file(text)
            .and_then(|()| fs::rename(&self.new_file, &self.file));
        if written.is_err() {
            self.remove_new_file()?;
        }
        written?;
        self.locked_directory.sync_all()
    }

    fn write_new_file(&self, text: &[u8]) -> io::Result<()> {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(MODE)
            .open(&self.new_file)?;
        file.set_permissions(Permissions::from_mode(MODE))?;
        file.write_all(text)?;
        file.sync_all()
    }

    fn remove_new_file(&self) -> io::Result<()> {
        match fs::remove_file(&self.new_file) {
            Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }
}
