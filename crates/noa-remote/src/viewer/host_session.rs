use std::io::{ErrorKind, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::process::Stdio;
use std::thread;

use super::Reason;
use crate::session::Command;
use crate::ssh::{DeviceLink, Process};
use crate::wait::EndedByShutdown;

const BUFFER_SIZE: usize = 16 * 1024;

pub struct HostSession {
    stream: UnixStream,
    _process: Process,
}

impl HostSession {
    pub(super) fn open(way: &DeviceLink, command: &Command) -> Result<Self, Reason> {
        let (process, stream) = way.open(&command.to_string(), Stdio::null())?;
        Ok(Self {
            stream,
            _process: process,
        })
    }

    pub fn carry(self, here: &UnixStream) -> Result<(), Reason> {
        let there = &self.stream;
        thread::scope(|scope| {
            scope.spawn(|| {
                copy(here, there);
                let _ = there.shutdown(Shutdown::Write);
            });
            let has_answered = copy(there, here);
            let _ = there.shutdown(Shutdown::Both);
            let _ = here.shutdown(Shutdown::Read);
            has_answered.then_some(()).ok_or(Reason::Lost)
        })
    }
}

fn copy(from: &UnixStream, mut to: &UnixStream) -> bool {
    let mut from = EndedByShutdown(from);
    let mut buffer = [0; BUFFER_SIZE];
    let mut has_read = false;
    loop {
        match from.read(&mut buffer) {
            Ok(0) => return has_read,
            Ok(length) => {
                has_read = true;
                if to.write_all(&buffer[..length]).is_err() {
                    return has_read;
                }
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(_) => return has_read,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    const DEADLINE: Duration = Duration::from_secs(120);

    fn pair_with_a_deadline() -> (UnixStream, UnixStream) {
        let (ours, theirs) = UnixStream::pair().unwrap();
        theirs.set_read_timeout(Some(DEADLINE)).unwrap();
        (ours, theirs)
    }

    fn session() -> (HostSession, UnixStream) {
        let (stream, there) = pair_with_a_deadline();
        let mut stays = std::process::Command::new("/bin/sleep");
        let process = Process::spawn(stays.arg("600")).unwrap();
        let session = HostSession {
            stream,
            _process: process,
        };
        (session, there)
    }

    fn rest(mut stream: &UnixStream) -> Vec<u8> {
        let mut rest = Vec::new();
        stream.read_to_end(&mut rest).unwrap();
        rest
    }

    #[test]
    fn a_host_that_says_nothing_is_lost_and_its_reason_can_still_be_told() {
        let (session, there) = session();
        let (here, program) = pair_with_a_deadline();
        drop(there);
        assert_eq!(session.carry(&here), Err(Reason::Lost));
        (&here).write_all(b"the reason").unwrap();
        drop(here);
        assert_eq!(rest(&program), b"the reason");
    }

    #[test]
    fn the_last_bytes_of_each_side_arrive_before_its_end_does() {
        let (session, there) = session();
        let (here, program) = pair_with_a_deadline();
        let carrying = thread::spawn(move || session.carry(&here));
        (&program).write_all(b"question").unwrap();
        program.shutdown(Shutdown::Write).unwrap();
        assert_eq!(rest(&there), b"question");
        (&there).write_all(b"answer").unwrap();
        drop(there);
        assert_eq!(rest(&program), b"answer");
        assert_eq!(carrying.join().unwrap(), Ok(()));
    }
}
