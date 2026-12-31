use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::Path;

use crate::ssh::{PrivateDir, SshError};

const MARK_FILE: &str = "owner";
const MARK: &str = "noa-remote host\n";

pub(super) struct TemporaryDir {
    directory: PrivateDir,
    _lock: File,
}

impl TemporaryDir {
    pub(super) fn create(parent: &PrivateDir) -> Result<Self, SshError> {
        loop {
            let path = parent.path().join(random_name()?);
            let failed = |source| SshError::Io {
                doing: format!("cannot create {}", path.display()),
                source,
            };
            match DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => {
                    let made = lock_and_mark(&path).map_err(failed).and_then(|lock| {
                        Ok(Self {
                            directory: PrivateDir::open(&path)?,
                            _lock: lock,
                        })
                    });
                    if made.is_err() {
                        let _ = fs::remove_dir_all(&path);
                    }
                    return made;
                }
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(source) => return Err(failed(source)),
            }
        }
    }

    pub(super) fn left_by_dead_processes(parent: &PrivateDir) -> Vec<Self> {
        let entries = fs::read_dir(parent.path()).into_iter().flatten().flatten();
        entries
            .filter_map(|entry| {
                let lock = lock_of_a_dead_process(&entry.path())?;
                Some(Self {
                    directory: PrivateDir::open(&entry.path()).ok()?,
                    _lock: lock,
                })
            })
            .collect()
    }

    pub(super) fn private(&self) -> &PrivateDir {
        &self.directory
    }

    pub(super) fn path(&self) -> &Path {
        self.directory.path()
    }
}

impl Drop for TemporaryDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(self.path());
    }
}

fn random_name() -> Result<String, SshError> {
    let mut bits = [0; 6];
    File::open("/dev/urandom")
        .and_then(|mut random| random.read_exact(&mut bits))
        .map_err(|source| SshError::Io {
            doing: "cannot read /dev/urandom".to_owned(),
            source,
        })?;
    Ok(bits.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn lock_and_mark(directory: &Path) -> std::io::Result<File> {
    let mut mark = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(directory.join(MARK_FILE))?;
    mark.lock()?;
    mark.write_all(MARK.as_bytes())?;
    Ok(mark)
}

fn lock_of_a_dead_process(directory: &Path) -> Option<File> {
    let mut lock = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(directory.join(MARK_FILE))
        .ok()?;
    lock.try_lock().ok()?;
    is_a_marker(&mut lock).ok()?.then_some(lock)
}

fn is_a_marker(file: &mut File) -> std::io::Result<bool> {
    let found = file.metadata()?;
    // SAFETY: geteuid takes no arguments and always succeeds.
    let is_ours = found.uid() == unsafe { libc::geteuid() };
    let is_as_long = found.len() == MARK.len() as u64;
    if !found.is_file() || !is_ours || found.nlink() == 0 || !is_as_long {
        return Ok(false);
    }
    let mut mark = [0; MARK.len()];
    file.read_exact(&mut mark)?;
    Ok(mark == MARK.as_bytes())
}

#[cfg(test)]
mod tests {
    use std::os::fd::OwnedFd;
    use std::path::PathBuf;

    use super::*;
    use crate::ssh::testing::TempDir;

    fn names(parent: &PrivateDir) -> Vec<PathBuf> {
        let mut names: Vec<_> = fs::read_dir(parent.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn only_a_marked_directory_whose_lock_is_free_was_left_behind() {
        let temp = TempDir::new();
        let parent = PrivateDir::open(&temp.0).unwrap();
        let held = [
            TemporaryDir::create(&parent).unwrap(),
            TemporaryDir::create(&parent).unwrap(),
        ];
        assert_ne!(held[0].path(), held[1].path());
        let left = |name: &str, mark: Option<&str>| {
            let directory = PrivateDir::open(&temp.0.join(name)).unwrap();
            if let Some(mark) = mark {
                directory.write_new(&[(MARK_FILE, mark)]).unwrap();
            }
        };
        left("unmarked", None);
        left("empty mark", Some(""));
        left("other mark", Some("noa-remote host\nand more"));
        std::os::unix::fs::symlink("unmarked", temp.0.join("link")).unwrap();
        let kept = names(&parent);
        left("dead", Some(MARK));

        let found = TemporaryDir::left_by_dead_processes(&parent);
        let paths: Vec<_> = found.iter().map(TemporaryDir::path).collect();
        assert_eq!(paths, [temp.0.join("dead")]);
        assert!(TemporaryDir::left_by_dead_processes(&parent).is_empty());
        drop(found);
        assert_eq!(names(&parent), kept);
        drop(held);
        assert_eq!(names(&parent).len(), kept.len() - 2);
    }

    #[test]
    fn what_is_no_file_keeps_its_data() {
        let (reader, mut writer) = std::io::pipe().unwrap();
        let data = format!("{MARK}more");
        writer.write_all(data.as_bytes()).unwrap();
        drop(writer);
        let mut pipe = File::from(OwnedFd::from(reader));

        assert!(!is_a_marker(&mut pipe).unwrap());
        let mut kept = String::new();
        pipe.read_to_string(&mut kept).unwrap();
        assert_eq!(kept, data);
    }
}
