use std::fs::{self, DirBuilder};
use std::io::ErrorKind;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::Command;

use super::files::{PrivateDir, is_ours, unique};
use super::{Doing, SSH_KEYGEN, SshError, output};
use crate::device::PublicKey;

const KEY_FILE: &str = "device_ed25519";

#[derive(Clone, Debug)]
pub struct DeviceKey {
    file: PathBuf,
    public: PublicKey,
}

impl DeviceKey {
    pub fn load_or_create(directory: &Path) -> Result<Self, SshError> {
        let directory = PrivateDir::open(directory)?;
        let file = directory.path().join(KEY_FILE);
        let inspecting = || format!("cannot inspect {}", file.display());
        let found = match fs::symlink_metadata(&file) {
            Err(error) if error.kind() == ErrorKind::NotFound => {
                create(&directory, &file)?;
                fs::symlink_metadata(&file).doing(inspecting())?
            }
            found => found.doing(inspecting())?,
        };
        if !found.is_file() || !is_ours(&found) || found.mode() & 0o177 != 0 {
            return Err(SshError::UnsafeKey(file));
        }
        let public = output(
            Command::new(SSH_KEYGEN)
                .args(["-y", "-P", "", "-f"])
                .arg(&file),
            "",
        )?
        .trim_end()
        .parse()
        .map_err(|_| SshError::NotADeviceKey(file.clone()))?;
        Ok(Self { file, public })
    }

    pub fn public(&self) -> &PublicKey {
        &self.public
    }

    pub(super) fn file(&self) -> &Path {
        &self.file
    }
}

fn create(directory: &PrivateDir, file: &Path) -> Result<(), SshError> {
    let making = directory.path().join(unique(KEY_FILE));
    let doing = || format!("cannot create {}", file.display());
    DirBuilder::new()
        .mode(0o700)
        .create(&making)
        .doing(doing())?;
    let new = making.join("key");
    let made = output(
        Command::new(SSH_KEYGEN)
            .args(["-q", "-t", "ed25519", "-N", "", "-C", "", "-f"])
            .arg(&new),
        "",
    )
    .and_then(|_| match fs::hard_link(&new, file) {
        Err(error) if error.kind() == ErrorKind::AlreadyExists => Ok(()),
        linked => linked.doing(doing()),
    });
    let removed = fs::remove_dir_all(&making).doing(doing());
    made.and(removed)
}

pub fn fingerprint(key: &PublicKey) -> Result<String, SshError> {
    let mut command = Command::new(SSH_KEYGEN);
    command.args(["-l", "-E", "sha256", "-f", "-"]);
    let line = output(&mut command, &format!("{key}\n"))?;
    line.split(' ')
        .find(|word| word.starts_with("SHA256:"))
        .map(str::to_owned)
        .ok_or_else(|| SshError::Failed {
            program: SSH_KEYGEN.to_owned(),
            message: format!("no fingerprint in {line:?}"),
        })
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::thread;

    use super::super::testing::TempDir;
    use super::*;

    #[test]
    fn a_key_is_made_once_and_then_loaded() {
        let temp = TempDir::new();
        let directory = temp.0.join("remote");
        let made = DeviceKey::load_or_create(&directory).unwrap();
        let loaded = DeviceKey::load_or_create(&directory).unwrap();
        assert_eq!(made.public(), loaded.public());
        assert_eq!(made.file(), directory.join("device_ed25519"));
        assert_eq!(fs::metadata(made.file()).unwrap().mode() & 0o777, 0o600);
        assert_eq!(fs::metadata(&directory).unwrap().mode() & 0o777, 0o700);
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 1);
    }

    #[test]
    fn two_first_starts_agree_on_one_key() {
        let temp = TempDir::new();
        let load = || DeviceKey::load_or_create(&temp.0).unwrap().public;
        let keys: Vec<PublicKey> = thread::scope(|scope| {
            let starts: Vec<_> = (0..4).map(|_| scope.spawn(load)).collect();
            starts
                .into_iter()
                .map(|start| start.join().unwrap())
                .collect()
        });
        assert!(keys.iter().all(|key| *key == keys[0]), "{keys:?}");
    }

    #[test]
    fn a_key_that_others_can_reach_is_refused() {
        let temp = TempDir::new();
        let key = DeviceKey::load_or_create(&temp.0).unwrap();
        let refused = || {
            matches!(
                DeviceKey::load_or_create(&temp.0),
                Err(SshError::UnsafeKey(_))
            )
        };
        for mode in [0o640, 0o604, 0o620, 0o700] {
            fs::set_permissions(key.file(), fs::Permissions::from_mode(mode)).unwrap();
            assert!(refused(), "{mode:o}");
        }
        fs::set_permissions(key.file(), fs::Permissions::from_mode(0o600)).unwrap();
        let moved = temp.0.join("moved");
        fs::rename(key.file(), &moved).unwrap();
        symlink(&moved, key.file()).unwrap();
        assert!(refused());
    }

    #[test]
    fn a_key_in_an_open_directory_is_refused() {
        let temp = TempDir::new();
        DeviceKey::load_or_create(&temp.0).unwrap();
        fs::set_permissions(&temp.0, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(matches!(
            DeviceKey::load_or_create(&temp.0),
            Err(SshError::UnsafeDirectory(_))
        ));
    }

    #[test]
    fn a_key_is_never_made_through_a_link() {
        let temp = TempDir::new();
        let target = PrivateDir::open(&temp.0.join("target")).unwrap();
        let link = temp.0.join("link");
        symlink(target.path(), &link).unwrap();
        for path in [link.join(""), link] {
            assert!(matches!(
                DeviceKey::load_or_create(&path),
                Err(SshError::UnsafeDirectory(_))
            ));
        }
        assert_eq!(fs::read_dir(target.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_fingerprint_is_the_one_ssh_keygen_prints_for_the_key_file() {
        let temp = TempDir::new();
        let key = DeviceKey::load_or_create(&temp.0).unwrap();
        let print = fingerprint(key.public()).unwrap();
        let printed = Command::new(SSH_KEYGEN)
            .arg("-lf")
            .arg(key.file())
            .output()
            .unwrap();
        let printed = String::from_utf8(printed.stdout).unwrap();
        assert_eq!(printed.split(' ').nth(1), Some(print.as_str()));

        let known =
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFqIBMc3T+yE3Qbl0Y4Uuw676oP3U1O83/WWE01lI/FJ";
        assert_eq!(
            fingerprint(&known.parse().unwrap()).unwrap(),
            "SHA256:650v/j2zKdGcF+Axfbp+4/rd8ndCH4gl15Mzqqgz8lg"
        );
    }
}
