use std::io::{self, BufRead, BufReader, ErrorKind, Read};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use serde::de::DeserializeOwned;

use crate::wait::EndedByShutdown;

const FIRST_WAIT: Duration = Duration::from_secs(1);
const LONGEST_WAIT: Duration = Duration::from_secs(30);
const GOOD_AFTER: Duration = Duration::from_secs(2);
const STABLE_AFTER: Duration = Duration::from_secs(60);

pub(crate) struct Backoff {
    next: Duration,
}

impl Backoff {
    pub(crate) fn new() -> Self {
        Self { next: FIRST_WAIT }
    }

    pub(crate) fn wait_after(&mut self, online: Duration) -> Duration {
        if (GOOD_AFTER..STABLE_AFTER).contains(&online) {
            return self.next;
        }
        if online >= STABLE_AFTER {
            self.next = FIRST_WAIT;
        }
        let wait = self.next;
        self.next = (wait * 2).min(LONGEST_WAIT);
        wait
    }
}

pub(crate) struct JsonLines {
    stream: BufReader<EndedByShutdown<UnixStream>>,
    longest: usize,
}

impl JsonLines {
    pub(crate) fn new(stream: UnixStream, longest: usize) -> Self {
        Self {
            stream: BufReader::new(EndedByShutdown(stream)),
            longest,
        }
    }

    pub(crate) fn next<T: DeserializeOwned>(&mut self) -> io::Result<T> {
        let mut line = Vec::new();
        let limit = self.longest as u64 + 1;
        (&mut self.stream)
            .take(limit)
            .read_until(b'\n', &mut line)?;
        let invalid = |reason| io::Error::new(ErrorKind::InvalidData, reason);
        if line.pop_if(|last| *last == b'\n').is_none() {
            return Err(if line.len() > self.longest {
                invalid("the hub sent a line that is too long")
            } else {
                io::Error::new(ErrorKind::UnexpectedEof, "the hub ended the connection")
            });
        }
        serde_json::from_slice(&line).map_err(|_| invalid("the hub sent a line that is no event"))
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    #[test]
    fn waits_double_to_half_a_minute_and_start_again_after_a_minute_online() {
        let mut backoff = Backoff::new();
        let mut waits = |online, count| -> Vec<u64> {
            (0..count)
                .map(|_| backoff.wait_after(Duration::from_secs(online)).as_secs())
                .collect()
        };
        assert_eq!(waits(0, 7), [1, 2, 4, 8, 16, 30, 30]);
        assert_eq!(waits(59, 1), [30]);
        assert_eq!(waits(60, 1), [1]);
        assert_eq!(waits(0, 2), [2, 4]);
    }

    #[test]
    fn the_loss_of_a_link_that_was_good_is_no_failure_to_connect() {
        let mut backoff = Backoff::new();
        let mut waits = |online, count| -> Vec<u64> {
            (0..count)
                .map(|_| backoff.wait_after(Duration::from_secs(online)).as_secs())
                .collect()
        };
        assert_eq!(waits(2, 5), [1, 1, 1, 1, 1]);
        assert_eq!(waits(1, 2), [1, 2]);
        assert_eq!(waits(10, 3), [4, 4, 4]);
    }

    fn read(bytes: &[u8]) -> Vec<Result<u32, ErrorKind>> {
        let (near, mut far) = UnixStream::pair().unwrap();
        far.write_all(bytes).unwrap();
        drop(far);
        let mut lines = JsonLines::new(near, 4);
        let mut read = Vec::new();
        while !matches!(read.last(), Some(Err(_))) {
            read.push(lines.next().map_err(|error| error.kind()));
        }
        read
    }

    #[test]
    fn each_line_is_one_value_of_a_limited_length() {
        let (ended, invalid) = (Err(ErrorKind::UnexpectedEof), Err(ErrorKind::InvalidData));
        assert_eq!(read(b"1\n2345\n"), [Ok(1), Ok(2345), ended]);
        assert_eq!(read(b"1\n2"), [Ok(1), ended]);
        assert_eq!(read(b"1\n23456\n"), [Ok(1), invalid]);
        assert_eq!(read(b"23456"), [invalid]);
        assert_eq!(read(b"no\n1\n"), [invalid]);
        assert_eq!(read(b"\n"), [invalid]);
    }
}
