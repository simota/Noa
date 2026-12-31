use std::any::Any;
use std::convert::Infallible;
use std::io::Read;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::process::Stdio;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle, ThreadId};

use serde::Serialize;

use super::connection::{Connection, no_socket, socket_pair};
use super::directory::TemporaryDir;
use super::{POLL, Session, Settings, Signal};
use crate::device::DeviceName;
use crate::hub::{self, DialId};
use crate::ssh::{
    ForceCommandEndingWithStdin, InnerSshd, Process, SshError, SshdSession, is_login,
};
use crate::trust::{ApprovedDevice, TrustStore};

const SESSION_FILE: &str = "session.json";
const SESSION_VERSION: u32 = 1;
const READS_AT_ONCE: usize = 16;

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
        let directory = TemporaryDir::create(connection.directory.private(), "v")?;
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
            &ForceCommandEndingWithStdin::new(&settings.program, &arguments)?,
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
            _guard: guard,
            _directory: directory,
        };
        let watch = Watch {
            stopped,
            log,
            trust: TrustStore::new(&settings.directory),
            device,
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
    _guard: Guard,
    _directory: TemporaryDir,
}

impl Serving {
    fn has_ended(&mut self) -> bool {
        self.sshd.has_ended().unwrap_or(true) || self.accept.has_ended().unwrap_or(true)
    }
}

struct Watch {
    stopped: Receiver<Infallible>,
    log: UnixStream,
    trust: TrustStore,
    device: ApprovedDevice,
    signals: Sender<Signal>,
}

impl Watch {
    fn run(mut self, mut serving: Serving) -> bool {
        let id = thread::current().id();
        let mut unread = Some(Vec::new());
        loop {
            let ends = !self.is_approved() || serving.has_ended();
            if self.finds_a_login(&mut unread) {
                let _ = self.signals.send(Signal::ViewerLoggedIn(id));
            }
            if ends || self.stopped.recv_timeout(POLL) != Err(RecvTimeoutError::Timeout) {
                break;
            }
        }
        drop(serving);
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

    fn is_approved(&self) -> bool {
        self.trust
            .list()
            .is_ok_and(|listing| listing.viewers.contains(&self.device))
    }
}

struct Guard(Option<Box<dyn Any + Send>>);

impl Drop for Guard {
    fn drop(&mut self) {
        let guard = self.0.take();
        let _ = catch_unwind(AssertUnwindSafe(|| drop(guard)));
    }
}
