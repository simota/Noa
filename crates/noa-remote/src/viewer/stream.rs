use std::io::{self, ErrorKind, Read};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::process::Stdio;

use super::Reason;

const READ_SIZE: usize = 16 * 1024;
const READS_AT_ONCE: usize = 16;

pub(super) struct Lines {
    stream: UnixStream,
    unread: Vec<u8>,
    longest: usize,
}

impl Lines {
    pub(super) fn new(stream: UnixStream, longest: usize) -> io::Result<Self> {
        stream.set_nonblocking(true)?;
        Ok(Self {
            stream,
            unread: Vec::new(),
            longest,
        })
    }

    pub(super) fn next(&mut self) -> io::Result<Option<Vec<u8>>> {
        loop {
            let end = self.unread.iter().position(|byte| *byte == b'\n');
            if end.unwrap_or(self.unread.len()) > self.longest {
                return Err(ErrorKind::InvalidData.into());
            }
            if let Some(end) = end {
                let mut line: Vec<u8> = self.unread.drain(..=end).collect();
                line.pop();
                return Ok(Some(line));
            }
            let Some(more) = read_now(&self.stream)? else {
                return Ok(None);
            };
            self.unread.extend(more);
        }
    }

    pub(super) fn ignore_the_rest(&mut self) -> io::Result<()> {
        self.unread.clear();
        for _ in 0..READS_AT_ONCE {
            if read_now(&self.stream)?.is_none() {
                break;
            }
        }
        Ok(())
    }
}

fn read_now(mut stream: &UnixStream) -> io::Result<Option<Vec<u8>>> {
    let mut buffer = vec![0; READ_SIZE];
    loop {
        match stream.read(&mut buffer) {
            Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
            Ok(length) => {
                buffer.truncate(length);
                return Ok(Some(buffer));
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => return Ok(None),
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

pub(super) struct Complaints {
    stream: UnixStream,
    tail: Vec<u8>,
    ended: bool,
}

impl Complaints {
    const LONGEST: usize = 4096;

    pub(super) fn new() -> io::Result<(Self, Stdio)> {
        let (ours, theirs) = UnixStream::pair()?;
        ours.set_nonblocking(true)?;
        let complaints = Self {
            stream: ours,
            tail: Vec::new(),
            ended: false,
        };
        Ok((complaints, OwnedFd::from(theirs).into()))
    }

    pub(super) fn read(&mut self) {
        for _ in 0..READS_AT_ONCE {
            match read_now(&self.stream) {
                Ok(Some(more)) => self.tail.extend(more),
                Ok(None) => break,
                Err(_) => {
                    self.ended = true;
                    break;
                }
            }
        }
        let old = self.tail.len().saturating_sub(Self::LONGEST);
        self.tail.drain(..old);
    }

    pub(super) fn has_ended(&self) -> bool {
        self.ended
    }

    /// The texts are those of OpenSSH `sshconnect.c` and `sshconnect2.c`, and of
    /// `noa-hub dial`.
    pub(super) fn reason(&self) -> Reason {
        let text = String::from_utf8_lossy(&self.tail);
        let known = [
            ("Host key verification failed", Reason::KeyChanged),
            ("Permission denied", Reason::Refused),
            ("did not accept in time", Reason::WaitingForApproval),
            ("noa-hub: refused", Reason::Refused),
            (" is offline", Reason::Offline),
        ];
        known
            .into_iter()
            .find_map(|(words, reason)| text.contains(words).then_some(reason))
            .unwrap_or(Reason::Lost)
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    fn read(longest: usize, bytes: &[u8]) -> Vec<Result<String, ErrorKind>> {
        let (ours, mut theirs) = UnixStream::pair().unwrap();
        theirs.write_all(bytes).unwrap();
        drop(theirs);
        let mut lines = Lines::new(ours, longest).unwrap();
        let mut read = Vec::new();
        while !matches!(read.last(), Some(Err(_))) {
            read.push(match lines.next() {
                Ok(line) => Ok(String::from_utf8(line.unwrap()).unwrap()),
                Err(error) => Err(error.kind()),
            });
        }
        read
    }

    #[test]
    fn a_line_is_whole_and_not_longer_than_its_limit() {
        let line = |text: &str| Ok(text.to_owned());
        let (ended, invalid) = (Err(ErrorKind::UnexpectedEof), Err(ErrorKind::InvalidData));
        assert_eq!(
            read(3, b"a\nbcd\n"),
            [line("a"), line("bcd"), ended.clone()]
        );
        assert_eq!(read(3, b"a\nb"), [line("a"), ended]);
        assert_eq!(read(3, b"a\nbcde\n"), [line("a"), invalid.clone()]);
        assert_eq!(read(3, b"bcde"), [invalid]);
    }

    #[test]
    fn a_line_that_is_not_there_yet_does_not_block() {
        let (ours, mut theirs) = UnixStream::pair().unwrap();
        let mut lines = Lines::new(ours, 10).unwrap();
        assert_eq!(lines.next().unwrap(), None);
        theirs.write_all(b"ab").unwrap();
        assert_eq!(lines.next().unwrap(), None);
        theirs.write_all(b"c\nd").unwrap();
        assert_eq!(lines.next().unwrap().unwrap(), b"abc");
        assert_eq!(lines.next().unwrap(), None);
    }

    #[test]
    fn what_ssh_and_the_hub_complain_about_is_one_of_our_own_reasons() {
        let reason = |text: &str| {
            let (mut complaints, theirs) = Complaints::new().unwrap();
            drop(theirs);
            complaints.tail = text.into();
            complaints.reason()
        };
        for (text, expected) in [
            ("", Reason::Lost),
            ("something else\n", Reason::Lost),
            (
                "Host key verification failed.\r\nPermission denied\n",
                Reason::KeyChanged,
            ),
            (
                "owner@noa-home: Permission denied (publickey).\r\n",
                Reason::Refused,
            ),
            ("noa-hub: home is offline\n", Reason::Offline),
            (
                "noa-hub: refused: too many dials wait at the device\n",
                Reason::Refused,
            ),
            (
                "noa-hub: refused: the device did not accept in time\n",
                Reason::WaitingForApproval,
            ),
        ] {
            assert_eq!(reason(text), expected, "{text:?}");
        }
    }

    #[test]
    fn a_flood_of_complaints_keeps_only_its_end() {
        let (ours, mut theirs) = UnixStream::pair().unwrap();
        ours.set_nonblocking(true).unwrap();
        let mut complaints = Complaints {
            stream: ours,
            tail: Vec::new(),
            ended: false,
        };
        for _ in 0..100 {
            theirs.write_all(&[b'x'; 1000]).unwrap();
            complaints.read();
        }
        theirs.write_all(b"noa-hub: home is offline").unwrap();
        drop(theirs);
        while !complaints.has_ended() {
            complaints.read();
        }
        assert_eq!(complaints.tail.len(), Complaints::LONGEST);
        assert_eq!(complaints.reason(), Reason::Offline);
    }
}
