use std::any::Any;
use std::io::{self, ErrorKind, Read};
use std::net::Shutdown;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::process::Stdio;
use std::sync::mpsc::Sender;
use std::thread::{self, JoinHandle, ThreadId};
use std::time::Instant;

use serde::Serialize;

use super::connection::{Connection, clone, no_socket, socket_pair};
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
    log: UnixStream,
    thread: Option<JoinHandle<()>>,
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
        log.set_read_timeout(Some(POLL)).map_err(no_socket)?;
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
            log: clone(&log)?,
            trust: TrustStore::new(&settings.directory),
            device,
            signals,
        };
        let thread = thread::spawn(move || watch.run(serving));
        Ok(Self {
            name,
            id: thread.thread().id(),
            is_told: false,
            log,
            thread: Some(thread),
        })
    }

    pub(super) fn is_served(&self) -> bool {
        self.thread
            .as_ref()
            .is_some_and(|thread| !thread.is_finished())
    }
}

impl Drop for Viewer {
    fn drop(&mut self) {
        let _ = self.log.shutdown(Shutdown::Both);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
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
    log: UnixStream,
    trust: TrustStore,
    device: ApprovedDevice,
    signals: Sender<Signal>,
}

impl Watch {
    fn run(mut self, mut serving: Serving) {
        let id = thread::current().id();
        let mut next_check = Instant::now();
        let mut logged_in = false;
        let mut unread = Vec::new();
        let mut buffer = [0; 4096];
        loop {
            if Instant::now() >= next_check {
                if !self.is_approved() || serving.has_ended() {
                    break;
                }
                next_check = Instant::now() + POLL;
            }
            let length = match self.log.read(&mut buffer) {
                Ok(0) => break,
                Ok(length) => length,
                Err(error) if is_no_end(&error) => 0,
                Err(_) => break,
            };
            if !logged_in {
                unread.extend(&buffer[..length]);
                let is_newline = |byte: &u8| *byte == b'\n';
                let complete = unread.iter().rposition(is_newline).map_or(0, |end| end + 1);
                let mut lines = unread[..complete].split(is_newline);
                logged_in = lines.any(is_login);
                unread.drain(..complete);
                if logged_in {
                    let _ = self.signals.send(Signal::ViewerLoggedIn(id));
                }
            }
        }
        drop(serving);
        let _ = self.signals.send(Signal::ViewerEnded(id));
    }

    fn is_approved(&self) -> bool {
        self.trust
            .list()
            .is_ok_and(|listing| listing.viewers.contains(&self.device))
    }
}

fn is_no_end(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
    )
}

struct Guard(Option<Box<dyn Any + Send>>);

impl Drop for Guard {
    fn drop(&mut self) {
        let guard = self.0.take();
        let _ = catch_unwind(AssertUnwindSafe(|| drop(guard)));
    }
}
