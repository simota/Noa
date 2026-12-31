use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, ErrorKind, Read};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::process;

use crate::ssh::{PrivateDir, SshError};

const PREFIX: &str = "h";
const MARK_FILE: &str = "owner";
const MARK: &str = "noa-remote host\n";

pub(super) struct TemporaryDir(PrivateDir);

impl TemporaryDir {
    pub(super) fn of_this_process(parent: &PrivateDir) -> Result<Self, SshError> {
        let directory = Self::create(parent, &format!("{PREFIX}{}", process::id()))?;
        directory.private().write_new(&[(MARK_FILE, MARK)])?;
        Ok(directory)
    }

    pub(super) fn create(parent: &PrivateDir, name: &str) -> Result<Self, SshError> {
        let mut number = 0u32;
        loop {
            let path = parent.path().join(format!("{name}-{number}"));
            match DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => return PrivateDir::open(&path).map(Self),
                Err(error) if error.kind() == ErrorKind::AlreadyExists => number += 1,
                Err(source) => {
                    return Err(SshError::Io {
                        doing: format!("cannot create {}", path.display()),
                        source,
                    });
                }
            }
        }
    }

    pub(super) fn left_by_dead_processes(parent: &PrivateDir) -> Vec<Self> {
        let entries = fs::read_dir(parent.path()).into_iter().flatten().flatten();
        entries
            .filter(|entry| {
                entry
                    .file_name()
                    .to_str()
                    .and_then(owner)
                    .is_some_and(is_dead)
            })
            .filter_map(|entry| PrivateDir::open(&entry.path()).ok())
            .filter(is_marked)
            .map(Self)
            .collect()
    }

    pub(super) fn private(&self) -> &PrivateDir {
        &self.0
    }

    pub(super) fn path(&self) -> &Path {
        self.0.path()
    }
}

impl Drop for TemporaryDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(self.path());
    }
}

fn owner(name: &str) -> Option<libc::pid_t> {
    let (pid, number) = name.strip_prefix(PREFIX)?.split_once('-')?;
    number.parse::<u32>().ok()?;
    pid.parse().ok().filter(|pid| *pid > 0)
}

fn is_marked(directory: &PrivateDir) -> bool {
    read_mark(&directory.path().join(MARK_FILE)).is_ok_and(|mark| mark == MARK.as_bytes())
}

fn read_mark(path: &Path) -> io::Result<[u8; MARK.len()]> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let found = file.metadata()?;
    // SAFETY: geteuid takes no arguments and always succeeds.
    let is_ours = found.uid() == unsafe { libc::geteuid() };
    if !found.is_file() || !is_ours || found.len() != MARK.len() as u64 {
        return Err(ErrorKind::InvalidData.into());
    }
    let mut mark = [0; MARK.len()];
    file.read_exact(&mut mark)?;
    Ok(mark)
}

fn is_dead(pid: libc::pid_t) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    let found = unsafe { libc::kill(pid, 0) } == 0;
    !found && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_directory_named_after_a_process_has_an_owner() {
        assert_eq!(owner("h12-0"), Some(12));
        for other in [
            "",
            "h",
            "h12",
            "h12-",
            "h-1-0",
            "h0-0",
            "12-0",
            "trust.json",
            "h12-x",
        ] {
            assert_eq!(owner(other), None, "{other:?}");
        }
    }
}
