use std::io::{self, ErrorKind, Read};
use std::net::Shutdown;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::directory::TemporaryDir;
use super::{Settings, Signal};
use crate::hub::{self, Event};
use crate::reconnect::JsonLines;
use crate::ssh::{Client, DeviceKey, HubLink, InnerSshd, PrivateDir, Process, SshError};

const CONTROL: &str = "c";
const LONGEST_EVENT: usize = 4096;
const LONGEST_LIST: usize = 1024 * 1024;
const LAST_WORDS_TIME: Duration = Duration::from_secs(1);
const ASK_EVERY: Duration = Duration::from_secs(15);

pub(super) struct Connection {
    channel: Option<Channel>,
    is_registering: bool,
    master: Process,
    pub(super) link: HubLink,
    pub(super) key: DeviceKey,
    complaints: Complaints,
    next_ask: Option<Instant>,
    pub(super) runtime: PrivateDir,
    directory: TemporaryDir,
}

pub(super) enum Master {
    Runs,
    Answered,
}

impl Connection {
    pub(super) fn start(settings: &Settings, stopping: &Arc<AtomicBool>) -> Result<Self, SshError> {
        InnerSshd::check_program()?;
        let runtime = PrivateDir::open(&settings.runtime)?;
        let key = DeviceKey::load_or_create(&settings.directory)?;
        let client = Client::new(&key)?.asking_until(Arc::clone(stopping));
        let link = |directory: &TemporaryDir| {
            let known_hosts = &settings.known_hosts;
            HubLink::new(
                &client,
                &settings.hub,
                known_hosts,
                directory.private(),
                CONTROL,
            )
        };
        for left in TemporaryDir::left_by_dead_processes(&runtime) {
            if left.path().join(CONTROL).exists() {
                let _ = link(&left).and_then(|link| link.stop());
            }
        }
        let directory = TemporaryDir::create(&runtime)?;
        let link = link(&directory)?;
        let complaints = Complaints::new()?;
        Ok(Self {
            channel: None,
            is_registering: false,
            master: link.start(complaints.stdio()?)?,
            link,
            key,
            complaints,
            next_ask: None,
            runtime,
            directory,
        })
    }

    pub(super) fn check(&mut self) -> io::Result<Master> {
        self.complaints.read();
        if self.master.has_ended().unwrap_or(true) {
            return Err(ErrorKind::UnexpectedEof.into());
        }
        if self.next_ask.is_some_and(|next| Instant::now() >= next) {
            if !self.link.is_up().map_err(io::Error::other)? {
                return Err(io::Error::new(
                    ErrorKind::TimedOut,
                    "the ssh master does not answer",
                ));
            }
            self.next_ask = Some(Instant::now() + ASK_EVERY);
            return Ok(Master::Answered);
        }
        Ok(Master::Runs)
    }

    pub(super) fn is_asking(&self) -> bool {
        self.channel.is_some()
    }

    pub(super) fn is_registering(&self) -> bool {
        self.is_registering
    }

    pub(super) fn ask_for_the_name_when_up(
        &mut self,
        signals: &Sender<Signal>,
    ) -> Result<(), SshError> {
        if self.channel.is_none() && self.directory.path().join(CONTROL).exists() {
            self.open(&hub::Command::List, LONGEST_LIST, signals)?;
        }
        Ok(())
    }

    pub(super) fn register(&mut self, signals: &Sender<Signal>) -> Result<(), SshError> {
        self.open(&hub::Command::Register, LONGEST_EVENT, signals)?;
        self.is_registering = true;
        Ok(())
    }

    fn open(
        &mut self,
        command: &hub::Command,
        longest: usize,
        signals: &Sender<Signal>,
    ) -> Result<(), SshError> {
        self.channel = None;
        let (process, stream) = self.link.open(command, self.complaints.stdio()?)?;
        self.channel = Some(Channel::start(process, stream, longest, signals.clone())?);
        Ok(())
    }

    pub(super) fn event(&mut self) -> Option<io::Result<Event>> {
        self.channel.as_ref()?.events.as_ref()?.try_recv().ok()
    }

    pub(super) fn is_online(&mut self) {
        self.complaints.forget();
        self.next_ask = Some(Instant::now() + ASK_EVERY);
    }

    pub(super) fn explain(&mut self, error: &io::Error) -> String {
        if error.kind() != ErrorKind::UnexpectedEof {
            return error.to_string();
        }
        let deadline = Instant::now() + LAST_WORDS_TIME;
        while let Some(channel) = &mut self.channel
            && !channel.process.has_ended().unwrap_or(true)
            && Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(10));
        }
        self.complaints
            .last()
            .unwrap_or_else(|| "the connection to the hub ended".to_owned())
    }
}

struct Channel {
    process: Process,
    stream: UnixStream,
    events: Option<Receiver<io::Result<Event>>>,
    reader: Option<JoinHandle<()>>,
}

impl Channel {
    fn start(
        process: Process,
        stream: UnixStream,
        longest: usize,
        signals: Sender<Signal>,
    ) -> Result<Self, SshError> {
        let mut lines = JsonLines::new(clone(&stream)?, longest);
        let (event, events) = mpsc::sync_channel(1);
        let reader = thread::spawn(move || {
            loop {
                let next = lines.next();
                let ended = next.is_err();
                if event.send(next).is_err() || signals.send(Signal::HubSpoke).is_err() || ended {
                    return;
                }
            }
        });
        Ok(Self {
            process,
            stream,
            events: Some(events),
            reader: Some(reader),
        })
    }
}

impl Drop for Channel {
    fn drop(&mut self) {
        let _ = self.stream.shutdown(Shutdown::Both);
        self.events = None;
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

struct Complaints {
    ours: UnixStream,
    theirs: UnixStream,
    tail: Vec<u8>,
}

impl Complaints {
    const LONGEST: usize = 1024;
    const READ_AT_ONCE: usize = 16;

    fn new() -> Result<Self, SshError> {
        let (ours, theirs) = socket_pair()?;
        ours.set_nonblocking(true).map_err(no_socket)?;
        Ok(Self {
            ours,
            theirs,
            tail: Vec::new(),
        })
    }

    fn stdio(&self) -> Result<Stdio, SshError> {
        Ok(OwnedFd::from(clone(&self.theirs)?).into())
    }

    fn read(&mut self) {
        let mut buffer = [0; Self::LONGEST];
        for _ in 0..Self::READ_AT_ONCE {
            let Ok(length @ 1..) = self.ours.read(&mut buffer) else {
                return;
            };
            self.tail.extend(&buffer[..length]);
            let old = self.tail.len().saturating_sub(Self::LONGEST);
            self.tail.drain(..old);
        }
    }

    fn forget(&mut self) {
        self.read();
        self.tail.clear();
    }

    fn last(&mut self) -> Option<String> {
        self.read();
        String::from_utf8_lossy(&self.tail)
            .lines()
            .map(|line| line.replace(char::is_control, "").trim().to_owned())
            .rfind(|line| !line.is_empty())
    }
}

pub(super) fn socket_pair() -> Result<(UnixStream, UnixStream), SshError> {
    UnixStream::pair().map_err(no_socket)
}

pub(super) fn no_socket(source: io::Error) -> SshError {
    SshError::Io {
        doing: "cannot make a socket pair".to_owned(),
        source,
    }
}

pub(super) fn clone(stream: &UnixStream) -> Result<UnixStream, SshError> {
    stream.try_clone().map_err(|source| SshError::Io {
        doing: "cannot copy a socket".to_owned(),
        source,
    })
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    #[test]
    fn the_last_complaint_is_one_short_printable_line() {
        let mut complaints = Complaints::new().unwrap();
        assert_eq!(complaints.last(), None);
        let mut theirs = clone(&complaints.theirs).unwrap();
        theirs
            .write_all(b"first\n\x1b[31mlast\x07\r\n\r\n")
            .unwrap();
        assert_eq!(complaints.last().unwrap(), "[31mlast");
        complaints.forget();
        assert_eq!(complaints.last(), None);
        theirs.write_all(&[b'x'; 5000]).unwrap();
        assert_eq!(complaints.last().unwrap(), "x".repeat(1024));
    }
}
