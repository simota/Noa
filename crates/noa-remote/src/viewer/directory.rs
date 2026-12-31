use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use crate::ssh::{PrivateDir, SshError};

const MARKER: &str = "noa-viewer.lock";
const MARKER_BEFORE_ITS_LOCK: &str = "noa-viewer.new";

pub(super) struct SessionDir {
    directory: PrivateDir,
    _lock: File,
}

impl SessionDir {
    pub(super) fn create(parent: &Path) -> Result<Self, SshError> {
        let parent = PrivateDir::open(parent)?;
        let path = parent
            .path()
            .join(random_name().map_err(unusable(&parent))?);
        DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .map_err(unusable(&parent))?;
        let lock = mark(&path).map_err(|error| {
            let _ = fs::remove_dir_all(&path);
            unusable(&parent)(error)
        })?;
        Ok(Self {
            directory: PrivateDir::open(&path)?,
            _lock: lock,
        })
    }

    pub(super) fn left_by_dead_processes(parent: &Path) -> Result<Vec<Self>, SshError> {
        let parent = PrivateDir::open(parent)?;
        let entries = fs::read_dir(parent.path()).map_err(unusable(&parent))?;
        Ok(entries
            .flatten()
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
            .filter_map(|entry| take_over(entry.path()))
            .collect())
    }

    pub(super) fn private(&self) -> &PrivateDir {
        &self.directory
    }

    pub(super) fn path(&self) -> &Path {
        self.directory.path()
    }
}

impl Drop for SessionDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(self.path());
    }
}

fn unusable(parent: &PrivateDir) -> impl Fn(io::Error) -> SshError {
    let parent = parent.path().display();
    let doing = format!("cannot use {parent}");
    move |source| SshError::Io {
        doing: doing.clone(),
        source,
    }
}

fn random_name() -> io::Result<String> {
    let mut bits = [0; 8];
    File::open("/dev/urandom")?.read_exact(&mut bits)?;
    Ok(format!("{:016x}", u64::from_be_bytes(bits)))
}

fn mark(directory: &Path) -> io::Result<File> {
    let unlocked = directory.join(MARKER_BEFORE_ITS_LOCK);
    let marker = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&unlocked)?;
    marker.try_lock()?;
    fs::rename(&unlocked, directory.join(MARKER))?;
    Ok(marker)
}

fn take_over(path: PathBuf) -> Option<SessionDir> {
    let marker = OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path.join(MARKER))
        .ok()?;
    marker.try_lock().ok()?;
    let is_still_there = path.join(MARKER).exists();
    Some(SessionDir {
        directory: is_still_there.then(|| PrivateDir::open(&path).ok())??,
        _lock: marker,
    })
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;
    use crate::ssh::testing::TempDir;

    fn names(parent: &Path) -> Vec<PathBuf> {
        let mut names: Vec<_> = fs::read_dir(parent)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn each_directory_is_new_and_goes_with_its_owner() {
        let temp = TempDir::new();
        let parent = temp.0.join("run");
        let first = SessionDir::create(&parent).unwrap();
        let second = SessionDir::create(&parent).unwrap();
        assert_ne!(first.path(), second.path());
        fs::write(first.path().join("file"), "").unwrap();
        let kept = second.path().to_owned();
        drop(first);
        assert_eq!(names(&parent), [kept]);
        drop(second);
        assert_eq!(names(&parent), Vec::<PathBuf>::new());
    }

    #[test]
    fn only_a_marked_directory_whose_lock_nobody_holds_is_taken_over() {
        let temp = TempDir::new();
        let parent = temp.0.join("run");
        let held = SessionDir::create(&parent).unwrap();
        let foreign = parent.join("foreign");
        fs::create_dir(&foreign).unwrap();
        fs::write(foreign.join("file"), "kept").unwrap();
        let outside = temp.0.join("outside");
        DirBuilder::new().mode(0o700).create(&outside).unwrap();
        fs::write(outside.join(MARKER), "").unwrap();
        symlink(&outside, parent.join("link")).unwrap();
        let left = parent.join("left");
        DirBuilder::new().mode(0o700).create(&left).unwrap();
        fs::write(left.join(MARKER), "").unwrap();

        let taken = SessionDir::left_by_dead_processes(&parent).unwrap();
        let paths: Vec<_> = taken.iter().map(SessionDir::path).collect();
        assert_eq!(paths, [left.as_path()]);
        drop(taken);
        let mut expected = [held.path().to_owned(), foreign.clone(), parent.join("link")];
        expected.sort();
        assert_eq!(names(&parent), expected);
        assert!(outside.join(MARKER).exists());
        assert_eq!(fs::read_to_string(foreign.join("file")).unwrap(), "kept");
    }

    #[test]
    fn a_control_path_fits_in_the_default_directory() {
        let parent = super::super::default_runtime_directory();
        let path = parent
            .join(random_name().unwrap())
            .join(super::super::master::CONTROL);
        assert!(path.as_os_str().len() <= 86, "{}", path.display());
    }
}
