use std::num::NonZeroU16;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Deserialize;

use super::board::{Board, Paused, Target, Ticket};
use super::directory::SessionDir;
use super::forwards::Forwards;
use super::master::{CONTROL, Master, NotUp, wait_until_up};
use super::stream::{Complaints, Lines};
use super::{Connected, Forwarded, Reason, Token};
use crate::device::DeviceName;
use crate::reconnect::Backoff;
use crate::session::Command;
use crate::ssh::{DeviceLink, Process, SshError};

const LOGIN_TIME: Duration = Duration::from_secs(45);
const HELLO_TIME: Duration = Duration::from_secs(15);
const LAST_WORDS_TIME: Duration = Duration::from_secs(1);
const ASK_FOR_APPROVAL_EVERY: Duration = Duration::from_secs(30);
const START_POLL: Duration = Duration::from_millis(20);
const POLL: Duration = Duration::from_millis(250);
const SOCKET: &str = "s";
const LONGEST_HELLO: usize = 4096;
const LONGEST_TOKEN: usize = 512;
const HELLO_VERSION: u32 = 1;

pub(super) fn run(board: &Board, name: &DeviceName, ticket: Ticket) {
    let mut backoff = Backoff::new();
    let mut forwards = Forwards::default();
    while let Some(target) = board.wait_for_target(name, ticket) {
        let spur = target.spur;
        let attempt = Attempt {
            board,
            name,
            ticket,
            target,
        };
        let mut up = Duration::ZERO;
        let reason = match attempt.connect() {
            Ok(mut connection) => {
                let since = Instant::now();
                let reason = attempt.watch(&mut connection, &mut forwards);
                up = since.elapsed();
                reason
            }
            Err(reason) => reason,
        };
        let wait = wait_after(&reason, up, &mut backoff);
        board.is_down(name, ticket, &attempt.target, reason);
        match board.pause(name, ticket, wait, spur) {
            Paused::Passed => {}
            Paused::Spurred => backoff = Backoff::new(),
            Paused::Ending => return,
        }
    }
}

fn wait_after(reason: &Reason, up: Duration, backoff: &mut Backoff) -> Duration {
    match reason {
        Reason::WaitingForApproval => ASK_FOR_APPROVAL_EVERY,
        _ => backoff.wait_after(up),
    }
}

struct Attempt<'a> {
    board: &'a Board,
    name: &'a DeviceName,
    ticket: Ticket,
    target: Target,
}

struct Connection {
    hello: Process,
    lines: Lines,
    master: Master,
    complaints: Complaints,
    link: Arc<DeviceLink>,
    _directory: SessionDir,
}

impl Connection {
    fn end(&mut self) -> Option<Reason> {
        self.complaints.read();
        if self.master.watch().has_ended() {
            return Some(Reason::Lost);
        }
        let hello_ended = self.hello.has_ended().unwrap_or(true);
        if self.lines.ignore_the_rest().is_err() || hello_ended {
            return Some(match self.link.is_up() {
                Ok(true) => Reason::EndedByHost,
                _ => Reason::Lost,
            });
        }
        None
    }
}

impl Attempt<'_> {
    fn stays(&self, within: Duration) -> bool {
        self.board
            .stays(self.name, self.ticket, &self.target, within)
    }

    fn connect(&self) -> Result<Connection, Reason> {
        let directory = SessionDir::create(&self.board.settings.runtime_directory)?;
        let link = DeviceLink::new(
            &self.target.hub,
            directory.private(),
            self.name,
            &self.target.user,
            &self.target.key,
            CONTROL,
        )?;
        let (mut complaints, stderr) = Complaints::new().map_err(no_socket)?;
        self.board.may_dial(self.name, self.ticket, &self.target)?;
        let mut master = link.start(stderr)?;
        let up = wait_until_up(
            directory.path(),
            &mut master,
            || link.is_up(),
            || {
                complaints.read();
                self.stays(START_POLL)
            },
            Instant::now() + LOGIN_TIME,
        );
        match up {
            Ok(()) => {}
            Err(NotUp::Lost) => return Err(Reason::Lost),
            Err(NotUp::Ended) => return Err(self.last_words(&mut complaints)),
        }

        let (mut hello, stream) = link.open(&Command::Hello.to_string(), Stdio::null())?;
        let mut lines = Lines::new(stream, LONGEST_HELLO).map_err(no_socket)?;
        let answer = match self.first_line(&mut hello, &mut lines) {
            Err(Reason::Refused) if !link.is_up().unwrap_or(false) => return Err(Reason::Lost),
            answer => answer?,
        };
        let Hello { port, token, .. } = Hello::parse(&answer).ok_or(Reason::NotUnderstood)?;
        link.forward(directory.private(), SOCKET, port.get())
            .map_err(|_| Reason::Lost)?;
        let socket = directory.path().join(SOCKET);
        let connected = Connected {
            socket,
            token: Token(token),
        };
        let mut connection = Connection {
            hello,
            lines,
            master: Master::new(master),
            complaints,
            link: Arc::new(link),
            _directory: directory,
        };
        self.publish(&mut connection, connected)?;
        Ok(connection)
    }

    fn publish(&self, connection: &mut Connection, connected: Connected) -> Result<(), Reason> {
        if let Some(reason) = connection.end() {
            return Err(reason);
        }
        self.board
            .has_a_way(self.name, self.ticket, Arc::clone(&connection.link));
        self.board
            .is_up(self.name, self.ticket, &self.target, connected);
        Ok(())
    }

    fn last_words(&self, complaints: &mut Complaints) -> Reason {
        let deadline = Instant::now() + LAST_WORDS_TIME;
        loop {
            complaints.read();
            if complaints.has_ended() || Instant::now() >= deadline || !self.stays(START_POLL) {
                return complaints.reason();
            }
        }
    }

    fn first_line(&self, hello: &mut Process, lines: &mut Lines) -> Result<Vec<u8>, Reason> {
        let deadline = Instant::now() + HELLO_TIME;
        loop {
            let has_ended = hello.has_ended()?;
            match lines.next() {
                Ok(Some(line)) => return Ok(line),
                Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
                    return Err(Reason::NotUnderstood);
                }
                Err(_) => return Err(Reason::Refused),
                Ok(None) if has_ended => return Err(Reason::Refused),
                Ok(None) => {}
            }
            if Instant::now() >= deadline || !self.stays(START_POLL) {
                return Err(Reason::Lost);
            }
        }
    }

    fn watch(&self, connection: &mut Connection, forwards: &mut Forwards) -> Reason {
        forwards.restore(&*connection.link);
        while self.stays(POLL) {
            if let Some(reason) = connection.end() {
                return reason;
            }
            while let Some(asked) = self.board.next_asked_forward(self.name, self.ticket) {
                let local = forwards.local_port(asked.port, &*connection.link);
                let is_lost = local == Err(Reason::Lost);
                let _ = asked.answer.send(local.map(|local_port| Forwarded {
                    local_port,
                    by: connection.master.watch().clone(),
                }));
                if is_lost {
                    break;
                }
            }
        }
        Reason::Lost
    }
}

impl From<SshError> for Reason {
    fn from(error: SshError) -> Self {
        Self::ThisDevice(error.to_string())
    }
}

fn no_socket(error: std::io::Error) -> Reason {
    Reason::ThisDevice(format!("cannot use a socket pair: {error}"))
}

#[derive(Deserialize)]
struct Hello {
    port: NonZeroU16,
    token: String,
    version: u32,
}

impl Hello {
    fn parse(line: &[u8]) -> Option<Self> {
        let hello: Self = serde_json::from_slice(line).ok()?;
        let is_token = (1..=LONGEST_TOKEN).contains(&hello.token.len())
            && hello.token.bytes().all(|byte| byte.is_ascii_graphic());
        (hello.version == HELLO_VERSION && is_token).then_some(hello)
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::os::unix::net::UnixStream;
    use std::process::Command;

    use super::super::Link;
    use super::super::board::tests::{Fixture, device};
    use super::*;

    type Change = &'static dyn Fn(&Fixture);

    const ONLINE: [(&str, char, bool); 1] = [("home", 'B', true)];
    const OFFLINE: [(&str, char, bool); 1] = [("home", 'B', false)];

    fn dialling(fixture: &Fixture) -> (DeviceName, Ticket, Target) {
        fixture.approve("home", 'B');
        fixture.hub_is_up(&ONLINE);
        let (home, ticket) = (device("home"), fixture.connect("home"));
        let target = fixture.board.wait_for_target(&home, ticket).unwrap();
        (home, ticket, target)
    }

    #[test]
    fn what_changes_while_a_dial_is_prepared_prevents_it() {
        let changes: [(Change, Reason); 7] = [
            (&|_| {}, Reason::Lost),
            (
                &|fixture| fixture.board.disconnect(&device("home")),
                Reason::NotConnected,
            ),
            (&|fixture| fixture.board.end(), Reason::NotConnected),
            (&|fixture| fixture.list(&OFFLINE), Reason::Offline),
            (
                &|fixture| {
                    fixture.list(&OFFLINE);
                    fixture.list(&ONLINE);
                },
                Reason::Connecting,
            ),
            (&|fixture| fixture.revoke("home", 'B'), Reason::NotTrusted),
            (
                &|fixture| {
                    fixture.approve("home", 'C');
                    fixture.list(&[("home", 'C', true)]);
                },
                Reason::Connecting,
            ),
        ];
        for (change, expected) in changes {
            let fixture = Fixture::new();
            let (home, ticket, target) = dialling(&fixture);
            change(&fixture);
            let attempt = Attempt {
                board: &fixture.board,
                name: &home,
                ticket,
                target,
            };
            assert_eq!(attempt.connect().err(), Some(expected));
        }
    }

    #[test]
    fn a_hello_whose_session_has_ended_is_never_up() {
        for (process_ends, stream_ends) in [(true, false), (false, true), (false, false)] {
            let fixture = Fixture::new();
            let (home, ticket, target) = dialling(&fixture);
            let directory = SessionDir::create(&fixture.temp.0.join("r")).unwrap();
            let private = directory.private();
            let (user, key) = (&target.user, &target.key);
            let link = DeviceLink::new(&target.hub, private, &home, user, key, CONTROL).unwrap();
            let sleep = || Process::spawn(Command::new("/bin/sleep").arg("600")).unwrap();
            let (ours, theirs) = UnixStream::pair().unwrap();
            (&theirs).write_all(b"hello\n").unwrap();
            let theirs = (!stream_ends).then_some(theirs);
            let mut hello = sleep();
            if process_ends {
                hello = Process::spawn(&mut Command::new("/usr/bin/true")).unwrap();
                while !hello.has_ended().unwrap() {
                    std::thread::yield_now();
                }
            }
            let mut connection = Connection {
                hello,
                lines: Lines::new(ours, LONGEST_HELLO).unwrap(),
                master: Master::new(sleep()),
                complaints: Complaints::new().unwrap().0,
                link: Arc::new(link),
                _directory: directory,
            };
            let attempt = Attempt {
                board: &fixture.board,
                name: &home,
                ticket,
                target,
            };
            assert_eq!(connection.lines.next().unwrap().unwrap(), b"hello");
            let connected = Connected {
                socket: "/s".into(),
                token: Token("t".to_owned()),
            };
            let published = attempt.publish(&mut connection, connected.clone());
            let (result, link) = if process_ends || stream_ends {
                (Err(Reason::Lost), Link::Down(Reason::Connecting))
            } else {
                (Ok(()), Link::Up(connected))
            };
            assert_eq!((published, fixture.board.link(&home)), (result, link));
            drop(theirs);
        }
    }

    #[test]
    fn a_host_that_has_to_approve_is_asked_every_half_a_minute() {
        let mut backoff = Backoff::new();
        let mut wait = |reason| wait_after(&reason, Duration::ZERO, &mut backoff).as_secs();
        assert_eq!(wait(Reason::WaitingForApproval), 30);
        assert_eq!(wait(Reason::WaitingForApproval), 30);
        assert_eq!(wait(Reason::Lost), 1);
        assert_eq!(wait(Reason::Refused), 2);
        assert_eq!(wait(Reason::WaitingForApproval), 30);
    }

    #[test]
    fn a_hello_is_one_object_with_a_port_a_token_and_the_known_version() {
        let hello = |text: &str| {
            let Hello { port, token, .. } = Hello::parse(text.as_bytes())?;
            Some((port.get(), token))
        };
        let good = r#"{"port":61771,"token":"t0-k.n","version":1}"#;
        assert_eq!(hello(good), Some((61771, "t0-k.n".to_owned())));
        let longest = "x".repeat(LONGEST_TOKEN);
        assert!(hello(&good.replace("t0-k.n", &longest)).is_some());
        for bad in [
            "",
            "61771",
            r#"{"port":61771,"version":1}"#,
            &good.replace("61771", "0"),
            &good.replace("61771", "65536"),
            &good.replace("61771", "\"61771\""),
            &good.replace("t0-k.n", ""),
            &good.replace("t0-k.n", "a b"),
            &good.replace("t0-k.n", r"a\nb"),
            &good.replace("t0-k.n", &format!("{longest}x")),
            &good.replace("\"version\":1", "\"version\":2"),
            &format!("{good}{good}"),
        ] {
            assert_eq!(hello(bad), None, "{bad}");
        }
    }
}
