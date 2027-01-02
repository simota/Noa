use std::any::Any;
use std::convert::Infallible;
use std::io::Read;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::process::Stdio;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle, ThreadId};
use std::time::{Duration, Instant};

use serde::Serialize;

use super::connection::{Connection, no_socket, socket_pair};
use super::directory::TemporaryDir;
use super::{POLL, Session, Settings, Signal};
use crate::device::DeviceName;
use crate::hub::{self, DialId};
use crate::ssh::{
    ForceCommandEndingWithStdin, InnerSshd, Process, SshError, SshdSession, is_login,
};
use crate::trust::{ApprovedDevice, FileIdentity, TrustStore};

const SESSION_FILE: &str = "session.json";
const SESSION_VERSION: u32 = 1;
const READS_AT_ONCE: usize = 16;
/// RFC 4253, section 6: a packet starts with its length, and OpenSSH ends a connection
/// at a length over 256 KiB (`PACKET_MAX_SIZE`). A packet that was cut off needs up to
/// 32 KiB more (`CHAN_TCP_PACKET_DEFAULT`) before ssh finds it broken.
static NO_PACKET: [u8; 64 * 1024] = [0xff; 64 * 1024];
const HANGUP_TIME: Duration = Duration::from_secs(1);
const HANGUP_POLL: Duration = Duration::from_millis(5);

#[derive(Serialize)]
struct SessionFile<'a> {
    port: u16,
    token: &'a str,
    version: u32,
}

pub(super) struct Viewer {
    pub(super) name: DeviceName,
    pub(super) id: ThreadId,
    pub(super) is_told: bool,
    stop: Option<Sender<Infallible>>,
    thread: Option<JoinHandle<bool>>,
}

impl Viewer {
    pub(super) fn accept(
        connection: &Connection,
        settings: &Settings,
        signals: Sender<Signal>,
        id: DialId,
        device: ApprovedDevice,
        session: Session,
    ) -> Result<Self, SshError> {
        let Session { port, token, guard } = session;
        let guard = Guard(Some(guard));
        let directory = TemporaryDir::create(&connection.runtime)?;
        let file = directory.path().join(SESSION_FILE);
        let contents = SessionFile {
            port,
            token: &token,
            version: SESSION_VERSION,
        };
        let contents = serde_json::to_string(&contents).expect("the contents are plain data");
        directory
            .private()
            .write_new(&[(SESSION_FILE, &contents)])?;
        let unusable = || SshError::UnusablePath {
            path: file.clone(),
            reason: "it is not UTF-8",
        };
        let arguments = ["+remote", "session", file.to_str().ok_or_else(unusable)?];
        let sshd = InnerSshd::install(
            directory.private(),
            &connection.key,
            std::slice::from_ref(&device.key),
            port,
            &ForceCommandEndingWithStdin::new(&settings.program, &arguments)?
                .in_home(&settings.home)?,
        )?;
        let (log, theirs) = socket_pair()?;
        log.set_nonblocking(true).map_err(no_socket)?;
        let (stop, stopped) = mpsc::channel();
        let (accept, stream) = connection
            .link
            .open(&hub::Command::Accept(id), Stdio::null())?;
        let name = device.name.clone();
        let serving = Serving {
            sshd: sshd.serve_with_log(stream, OwnedFd::from(theirs))?,
            accept,
            guard,
            _directory: directory,
        };
        let watch = Watch {
            stopped,
            log,
            approval: Approval::new(TrustStore::new(&settings.directory), device),
            signals,
        };
        let thread = thread::spawn(move || watch.run(serving));
        Ok(Self {
            name,
            id: thread.thread().id(),
            is_told: false,
            stop: Some(stop),
            thread: Some(thread),
        })
    }

    pub(super) fn is_served(&self) -> bool {
        self.thread
            .as_ref()
            .is_some_and(|thread| !thread.is_finished())
    }

    pub(super) fn end(&mut self) -> bool {
        self.stop = None;
        let thread = self.thread.take();
        thread.is_some_and(|thread| thread.join().unwrap_or(self.is_told))
    }
}

impl Drop for Viewer {
    fn drop(&mut self) {
        self.end();
    }
}

struct Serving {
    sshd: SshdSession,
    accept: Process,
    guard: Guard,
    _directory: TemporaryDir,
}

impl Serving {
    fn has_ended(&mut self) -> bool {
        self.sshd.has_ended().unwrap_or(true) || self.accept.has_ended().unwrap_or(true)
    }

    fn end_with_the_viewers_ssh(self, stopped: &Receiver<Infallible>) {
        let Self {
            sshd,
            mut accept,
            guard,
            _directory,
        } = self;
        let _last_words = sshd.end_with(&NO_PACKET);
        drop(guard);
        let deadline = Instant::now() + HANGUP_TIME;
        while !accept.has_ended().unwrap_or(true)
            && Instant::now() < deadline
            && stopped.recv_timeout(HANGUP_POLL) == Err(RecvTimeoutError::Timeout)
        {}
    }
}

struct Watch {
    stopped: Receiver<Infallible>,
    log: UnixStream,
    approval: Approval,
    signals: Sender<Signal>,
}

impl Watch {
    fn run(mut self, mut serving: Serving) -> bool {
        let id = thread::current().id();
        let mut unread = Some(Vec::new());
        let is_revoked = loop {
            let is_revoked = !self.approval.stands();
            let ends = is_revoked || serving.has_ended();
            if self.finds_a_login(&mut unread) {
                let _ = self.signals.send(Signal::ViewerLoggedIn(id));
            }
            if ends || self.stopped.recv_timeout(POLL) != Err(RecvTimeoutError::Timeout) {
                break is_revoked;
            }
        };
        if is_revoked {
            serving.end_with_the_viewers_ssh(&self.stopped);
        } else {
            drop(serving);
        }
        self.finds_a_login(&mut unread);
        let _ = self.signals.send(Signal::ViewerEnded(id));
        unread.is_none()
    }

    fn finds_a_login(&mut self, unread: &mut Option<Vec<u8>>) -> bool {
        let mut buffer = [0; 4096];
        for _ in 0..READS_AT_ONCE {
            let Ok(length @ 1..) = self.log.read(&mut buffer) else {
                break;
            };
            if let Some(lines) = unread {
                lines.extend(&buffer[..length]);
            }
        }
        let is_newline = |byte: &u8| *byte == b'\n';
        let found = unread
            .as_ref()
            .is_some_and(|lines| lines.split(is_newline).any(is_login));
        if found {
            *unread = None;
        }
        found
    }
}

struct Approval {
    store: TrustStore,
    device: ApprovedDevice,
    last_read: Option<FileIdentity>,
    stood: bool,
}

impl Approval {
    fn new(store: TrustStore, device: ApprovedDevice) -> Self {
        Self {
            store,
            device,
            last_read: None,
            stood: false,
        }
    }

    fn stands(&mut self) -> bool {
        match self.store.list_if_changed(&mut self.last_read) {
            Ok(Some(listing)) => self.stood = listing.viewers.contains(&self.device),
            Ok(None) => {}
            Err(_) => self.stood = false,
        }
        self.stood
    }
}

struct Guard(Option<Box<dyn Any + Send>>);

impl Drop for Guard {
    fn drop(&mut self) {
        let guard = self.0.take();
        let _ = catch_unwind(AssertUnwindSafe(|| drop(guard)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ssh::testing::TempDir;
    use crate::trust::Role;
    use crate::trust::testing::{WAYS_TO_LOSE_AN_APPROVAL, approve, key, put_in_its_place};

    fn office() -> ApprovedDevice {
        ApprovedDevice {
            name: "office".parse().unwrap(),
            key: key('B'),
        }
    }

    #[test]
    fn the_look_after_an_unchanged_one_sees_what_became_of_the_approval() {
        for (what, lose) in WAYS_TO_LOSE_AN_APPROVAL {
            let temp = TempDir::new();
            let store = TrustStore::new(&temp.0);
            let mut approval = Approval::new(TrustStore::new(&temp.0), office());
            approve(&store, Role::Viewer, &office());
            let good = std::fs::read(temp.0.join("trust.json")).unwrap();
            for _ in 0..2 {
                assert!(approval.stands(), "before {what}");
            }
            lose(&store, Role::Viewer, &office());
            for _ in 0..2 {
                assert!(!approval.stands(), "{what}");
            }
            put_in_its_place(&store, &good);
            assert!(approval.stands(), "after {what}");
        }
    }

    #[test]
    fn an_approval_is_seen_by_the_look_after_an_unchanged_one() {
        let temp = TempDir::new();
        let store = TrustStore::new(&temp.0);
        let mut approval = Approval::new(TrustStore::new(&temp.0), office());
        assert!(!approval.stands());
        let _ = store.request(Role::Viewer, &office().name, &office().key);
        for _ in 0..2 {
            assert!(!approval.stands());
        }
        approve(&store, Role::Viewer, &office());
        assert!(approval.stands());
    }

    #[test]
    fn an_unchanged_file_leaves_the_answer_of_the_last_read() {
        let temp = TempDir::new();
        let store = TrustStore::new(&temp.0);
        let mut approval = Approval::new(TrustStore::new(&temp.0), office());
        approve(&store, Role::Viewer, &office());
        assert!(approval.stands());
        approval.stood = false;
        assert!(!approval.stands());
    }
}
