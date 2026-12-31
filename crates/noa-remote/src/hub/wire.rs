use std::fmt;
use std::fs::File;
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::net::UnixStream;
use std::str::FromStr;
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::device::{DeviceName, PublicKey};

const MAX_HEADER_LEN: usize = 4096;
const COPY_BUFFER_LEN: usize = 64 * 1024;
const INPUT_POLL: Duration = Duration::from_secs(60);
pub(super) const HANGUP_POLL: Duration = Duration::from_millis(50);

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct DialId(String);

#[derive(Debug, thiserror::Error)]
#[error("a dial ID is 32 lowercase hexadecimal digits")]
pub struct InvalidDialId;

impl DialId {
    pub(super) fn random() -> io::Result<Self> {
        let mut bits = [0; 16];
        File::open("/dev/urandom")?.read_exact(&mut bits)?;
        Ok(Self(format!("{:032x}", u128::from_be_bytes(bits))))
    }
}

impl FromStr for DialId {
    type Err = InvalidDialId;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let valid =
            text.len() == 32 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        valid.then(|| Self(text.to_owned())).ok_or(InvalidDialId)
    }
}

impl TryFrom<String> for DialId {
    type Error = InvalidDialId;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

impl From<DialId> for String {
    fn from(id: DialId) -> Self {
        id.0
    }
}

impl fmt::Display for DialId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Peer {
    pub(super) device: DeviceName,
    pub(super) epoch: u64,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "request", rename_all = "lowercase")]
pub(super) enum Request {
    Dial { from: Peer, key: PublicKey },
    Accept { id: DialId },
    Replace,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "reply", rename_all = "lowercase")]
pub(super) enum Reply {
    Joined { with: Peer },
    Refused { reason: String },
}

pub(super) fn send(mut stream: &UnixStream, header: &impl Serialize) -> io::Result<()> {
    let mut line = serde_json::to_vec(header)?;
    line.push(b'\n');
    stream.write_all(&line)
}

pub(super) fn receive<T: DeserializeOwned>(stream: &UnixStream, within: Duration) -> io::Result<T> {
    let line = read_line(stream, Instant::now() + within)?;
    Ok(serde_json::from_slice(&line)?)
}

fn read_line(mut stream: &UnixStream, deadline: Instant) -> io::Result<Vec<u8>> {
    let mut line = Vec::new();
    while line.len() < MAX_HEADER_LEN {
        if !wait_readable(stream, deadline)? {
            return Err(io::Error::new(
                ErrorKind::TimedOut,
                "no header line in time",
            ));
        }
        let mut byte = [0];
        stream.read_exact(&mut byte)?;
        if byte == *b"\n" {
            return Ok(line);
        }
        line.extend(byte);
    }
    Err(io::Error::new(
        ErrorKind::InvalidData,
        "the header line is too long",
    ))
}

pub(crate) fn wait_readable(stream: impl AsFd, deadline: Instant) -> io::Result<bool> {
    let mut poll = libc::pollfd {
        fd: stream.as_fd().as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let millis = left.as_micros().div_ceil(1000).min(i32::MAX as u128) as i32;
        // SAFETY: `poll` is one valid pollfd for the whole call.
        match unsafe { libc::poll(&mut poll, 1, millis) } {
            0 => return Ok(false),
            1.. => return Ok(true),
            _ => {
                let error = io::Error::last_os_error();
                if error.kind() != ErrorKind::Interrupted {
                    return Err(error);
                }
            }
        }
    }
}

/// On macOS a thread that is about to block in recv(2) can miss the wake-up of a
/// shutdown(2) and then sleeps for good; one that waits in poll(2) sees it.
pub(super) struct Incoming<'a>(pub(super) &'a UnixStream);

impl Read for Incoming<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        while !wait_readable(self.0, Instant::now() + INPUT_POLL)? {}
        self.0.read(buffer)
    }
}

/// Asking poll(2) for POLLOUT alone leaves POLLHUP for a peer that closed its
/// socket: on macOS a poll for POLLIN also sets it after a mere `shutdown`.
pub(super) fn peer_is_gone(stream: &UnixStream) -> bool {
    let mut poll = libc::pollfd {
        fd: stream.as_raw_fd(),
        events: libc::POLLOUT,
        revents: 0,
    };
    // SAFETY: `poll` is one valid pollfd for the whole call.
    let ready = unsafe { libc::poll(&mut poll, 1, 0) };
    ready > 0 && poll.revents & libc::POLLHUP != 0
}

pub(super) fn copy(mut from: impl Read, mut to: impl Write) -> io::Result<()> {
    let mut buffer = vec![0; COPY_BUFFER_LEN];
    loop {
        match from.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(len) => to.write_all(&buffer[..len])?,
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::Shutdown;

    use super::*;

    #[test]
    fn random_ids_parse_and_differ() {
        let ids = [DialId::random().unwrap(), DialId::random().unwrap()];
        assert_ne!(ids[0], ids[1]);
        for id in ids {
            assert_eq!(id.to_string().parse::<DialId>().unwrap(), id);
        }
    }

    #[test]
    fn a_half_closed_peer_is_not_gone() {
        let (near, far) = UnixStream::pair().unwrap();
        assert!(!peer_is_gone(&near));
        (&far).write_all(b"unread").unwrap();
        far.shutdown(Shutdown::Write).unwrap();
        assert!(!peer_is_gone(&near));
        drop(far);
        assert!(peer_is_gone(&near));
    }

    #[test]
    fn a_header_leaves_the_stream_bytes_after_it() {
        let (near, far) = UnixStream::pair().unwrap();
        let with = Peer {
            device: "home".parse().unwrap(),
            epoch: 7,
        };
        send(&near, &Reply::Joined { with }).unwrap();
        (&near).write_all(b"raw").unwrap();
        let reply = receive::<Reply>(&far, Duration::from_secs(60)).unwrap();
        assert!(matches!(reply, Reply::Joined { with } if with.epoch == 7));
        let mut raw = [0; 3];
        (&far).read_exact(&mut raw).unwrap();
        assert_eq!(&raw, b"raw");
    }

    #[test]
    fn a_header_is_at_most_4_kib() {
        let read = |len: usize| {
            let (near, far) = UnixStream::pair().unwrap();
            let mut line = vec![b'x'; len];
            line[len - 1] = b'\n';
            (&near).write_all(&line).unwrap();
            read_line(&far, Instant::now() + Duration::from_secs(60))
        };
        assert_eq!(read(4096).unwrap().len(), 4095);
        assert_eq!(read(4097).unwrap_err().kind(), ErrorKind::InvalidData);
    }

    #[test]
    fn a_header_that_stalls_times_out() {
        let (near, far) = UnixStream::pair().unwrap();
        (&near).write_all(b"{").unwrap();
        let error = read_line(&far, Instant::now() + Duration::from_millis(20)).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::TimedOut);
    }
}
