use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use crate::ssh::{Process, SshError};

pub(super) const CONTROL: &str = "c";

pub(super) enum NotUp {
    Ended,
    Lost,
}

pub(super) struct Master(MasterWatch);

#[derive(Clone)]
pub(super) struct MasterWatch(Arc<Mutex<Option<Process>>>);

impl Master {
    pub(super) fn new(process: Process) -> Self {
        Self(MasterWatch(Arc::new(Mutex::new(Some(process)))))
    }

    pub(super) fn watch(&self) -> &MasterWatch {
        &self.0
    }
}

impl Drop for Master {
    fn drop(&mut self) {
        let process = self.0.process().take();
        drop(process);
    }
}

impl MasterWatch {
    fn process(&self) -> MutexGuard<'_, Option<Process>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn has_ended(&self) -> bool {
        match &mut *self.process() {
            Some(process) => process.has_ended().unwrap_or(true),
            None => true,
        }
    }
}

/// OpenSSH `ssh_session2` listens on the control path once the server has let the
/// client in, so a master that has the path and does not answer there is lost.
pub(super) fn wait_until_up(
    directory: &Path,
    process: &mut Process,
    is_up: impl Fn() -> Result<bool, SshError>,
    mut goes_on: impl FnMut() -> bool,
    deadline: Instant,
) -> Result<(), NotUp> {
    let control = directory.join(CONTROL);
    loop {
        if process.has_ended().unwrap_or(true) {
            return Err(NotUp::Ended);
        }
        if control.exists() {
            return if is_up().unwrap_or(false) {
                Ok(())
            } else {
                Err(NotUp::Lost)
            };
        }
        if !goes_on() || Instant::now() >= deadline {
            return Err(NotUp::Lost);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixListener;
    use std::process::Command;
    use std::thread;
    use std::time::Duration;

    use super::*;
    use crate::ssh::testing::TempDir;
    use crate::ssh::{Client, DeviceKey, HubLink, PrivateDir};

    #[test]
    fn a_master_that_never_answers_is_lost_long_before_the_deadline() {
        let temp = TempDir::new();
        let key = DeviceKey::load_or_create(&temp.0).unwrap();
        let link = HubLink::new(
            &Client::new(&key).unwrap(),
            &"hub.test".parse().unwrap(),
            Path::new("/known_hosts"),
            &PrivateDir::open(&temp.0).unwrap(),
            CONTROL,
        )
        .unwrap();
        let _hung = UnixListener::bind(temp.0.join(CONTROL)).unwrap();
        let mut process = Process::spawn(Command::new("/bin/sleep").arg("600")).unwrap();
        let deadline = Instant::now() + Duration::from_secs(600);
        let is_up = || link.is_up();
        let up = wait_until_up(&temp.0, &mut process, is_up, || true, deadline);
        assert!(matches!(up, Err(NotUp::Lost)));
        assert!(Instant::now() < deadline);
    }

    #[test]
    fn a_master_that_ends_by_itself_is_seen_by_its_watch_alone() {
        let process = Process::spawn(Command::new("/bin/sleep").arg("600")).unwrap();
        let pid = process.id() as libc::pid_t;
        let master = Master::new(process);
        let watch = master.watch().clone();
        assert!(!watch.has_ended());
        // SAFETY: kill takes two integers, and `pid` is a child that is not waited for.
        assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
        let deadline = Instant::now() + Duration::from_secs(120);
        while !watch.has_ended() {
            assert!(Instant::now() < deadline);
            thread::yield_now();
        }
    }
}
