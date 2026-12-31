use std::any::Any;
use std::convert::Infallible;
use std::io::{self, ErrorKind, Read};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::process::Stdio;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle, ThreadId};
use std::time::{Duration, Instant};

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
const READS_AT_ONCE: usize = 16;
/// RFC 4253, section 6: a packet starts with its length, and OpenSSH ends a connection
/// at a length over 256 KiB (`PACKET_MAX_SIZE`). A packet that was cut off needs up to
/// 32 KiB more (`CHAN_TCP_PACKET_DEFAULT`) before ssh finds it broken.
static NO_PACKET: [u8; 64 * 1024] = [0xff; 64 * 1024];
const BREAK_TIME: Duration = Duration::from_millis(250);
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
            to_viewer: clone(&stream)?,
            sshd: sshd.serve_with_log(stream, OwnedFd::from(theirs))?,
            accept,
            guard,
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
    to_viewer: UnixStream,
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
            to_viewer,
            sshd,
            mut accept,
            guard,
            _directory,
        } = self;
        break_the_stream(&to_viewer);
        drop(sshd);
        drop(guard);
        let deadline = Instant::now() + HANGUP_TIME;
        while !accept.has_ended().unwrap_or(true)
            && Instant::now() < deadline
            && stopped.recv_timeout(HANGUP_POLL) == Err(RecvTimeoutError::Timeout)
        {}
    }
}

fn break_the_stream(to_viewer: &UnixStream) {
    let deadline = Instant::now() + BREAK_TIME;
    let mut left = &NO_PACKET[..];
    while !left.is_empty() && Instant::now() < deadline {
        match send_now(to_viewer, left) {
            Ok(sent) => left = &left[sent..],
            Err(error) if error.kind() == ErrorKind::WouldBlock => thread::sleep(HANGUP_POLL),
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}

fn send_now(stream: &UnixStream, bytes: &[u8]) -> io::Result<usize> {
    let (start, flags) = (bytes.as_ptr().cast(), libc::MSG_DONTWAIT);
    // SAFETY: `start` points to `bytes.len()` readable bytes for the whole call.
    let sent = unsafe { libc::send(stream.as_raw_fd(), start, bytes.len(), flags) };
    usize::try_from(sent).map_err(|_| io::Error::last_os_error())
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
        let is_revoked = loop {
            let is_revoked = !self.is_approved();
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
