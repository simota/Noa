use std::ffi::OsString;
use std::fs::File;
use std::io::{self, ErrorKind, Read, Write};
use std::net::Shutdown;
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;

use crate::client::Client;
use crate::error::{Error, ErrorCode, Result};
use crate::paths;

const VERSION: u64 = 1;
const MAX_GREETING: usize = 8 * 1024;
const MAX_ERROR_CHARS: usize = 1_000;
const BUFFER: usize = 16 * 1024;
const LOOK_AT_THE_ENDS: Duration = Duration::from_secs(1);
const UNREAD_LIMIT: Duration = Duration::from_secs(10);
const DIRECTORY: &[u8] = b"--dir=";

#[derive(Serialize)]
struct Greeting<'a> {
    version: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    identity: Option<&'a Path>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'a str>,
}

fn unavailable(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::Unavailable, message)
}

fn write_greeting(
    output: &mut impl Write,
    identity: Option<&Path>,
    error: Option<&str>,
) -> io::Result<()> {
    let mut line = serde_json::to_vec(&Greeting {
        version: VERSION,
        identity,
        error,
    })?;
    line.push(b'\n');
    output.write_all(&line)
}

fn read_line(input: &mut impl Read) -> Result<Vec<u8>> {
    let mut line = Vec::new();
    let mut byte = [0];
    while line.last() != Some(&b'\n') {
        if line.len() == MAX_GREETING {
            return Err(unavailable(format!(
                "接続先の最初の応答が長すぎます（上限 {MAX_GREETING} バイト）"
            )));
        }
        match input.read(&mut byte) {
            Ok(0) => return Err(unavailable("接続先が応答する前に接続を閉じました")),
            Ok(_) => line.extend(byte),
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) if error.kind() == ErrorKind::TimedOut => {
                return Err(unavailable("接続先が時間内に応答しませんでした"));
            }
            Err(error) => {
                return Err(unavailable(format!("接続先の応答を読めません: {error}")));
            }
        }
    }
    Ok(line)
}

pub(crate) fn read_greeting(input: &mut impl Read) -> Result<PathBuf> {
    let unreadable = || unavailable("接続先の最初の応答を読み取れません");
    let greeting: Value = serde_json::from_slice(&read_line(input)?).map_err(|_| unreadable())?;
    if greeting["version"].as_u64() != Some(VERSION) {
        return Err(unavailable(
            "接続先のプレビューの版が異なります。両方の Mac の Noa を同じ版にしてください",
        ));
    }
    if let Some(error) = greeting["error"].as_str() {
        return Err(unavailable(error));
    }
    let identity = greeting["identity"].as_str().map(PathBuf::from);
    identity
        .filter(|identity| identity.is_absolute())
        .ok_or_else(unreadable)
}

pub fn run(arguments: Vec<OsString>) -> ExitCode {
    let standard = || -> io::Result<(File, File)> {
        let input = io::stdin().as_fd().try_clone_to_owned()?;
        let output = io::stdout().as_fd().try_clone_to_owned()?;
        Ok((input.into(), output.into()))
    };
    match standard() {
        Ok((input, output)) => join(connected(&arguments), input, output),
        Err(_) => ExitCode::FAILURE,
    }
}

fn directory_in(arguments: &[OsString]) -> Result<PathBuf> {
    let directory = match arguments {
        [argument] => argument.as_bytes().strip_prefix(DIRECTORY),
        _ => None,
    };
    directory
        .filter(|directory| !directory.is_empty())
        .map(|directory| OsString::from_vec(directory.to_vec()).into())
        .ok_or_else(|| {
            Error::new(
                ErrorCode::InvalidRequest,
                "bridge には --dir=ディレクトリ だけを指定してください",
            )
        })
}

fn connected(arguments: &[OsString]) -> Result<(PathBuf, UnixStream)> {
    let identity = paths::identity_of(&directory_in(arguments)?)?;
    let service = Client::connect_or_start(&identity)?.into_stream();
    Ok((identity, service))
}

pub fn join(connected: Result<(PathBuf, UnixStream)>, input: File, mut output: File) -> ExitCode {
    let greeted = connected.and_then(|(identity, service)| {
        service
            .set_write_timeout(Some(LOOK_AT_THE_ENDS))
            .and_then(|()| write_greeting(&mut output, Some(&identity), None))
            .map_err(|error| unavailable(error.to_string()))?;
        Ok(service)
    });
    match greeted {
        Ok(service) => {
            carry(input, output, service);
            ExitCode::SUCCESS
        }
        Err(error) => {
            let sentence: String = error.message.chars().take(MAX_ERROR_CHARS).collect();
            let _ = write_greeting(&mut output, None, Some(&sentence));
            ExitCode::FAILURE
        }
    }
}

fn carry(input: File, output: File, service: UnixStream) {
    let service = Arc::new(service);
    let (ended, one_side_ended) = mpsc::channel();
    let given = Arc::new(AtomicU64::new(0));
    let (from_the_service, service_ended) = (service.clone(), ended.clone());
    let giving = given.clone();
    thread::spawn(move || {
        give_out(&from_the_service, output, &giving);
        let _ = service_ended.send(());
    });
    let to_the_service = service.clone();
    thread::spawn(move || {
        take_in(input, &to_the_service);
        let _ = ended.send(());
    });
    wait_for_an_end(&one_side_ended, &service, &given);
    let _ = service.shutdown(Shutdown::Both);
}

fn wait_for_an_end(one_side_ended: &Receiver<()>, service: &UnixStream, given: &AtomicU64) {
    let mut reader = Reader {
        given: 0,
        since: Instant::now(),
    };
    while one_side_ended.recv_timeout(LOOK_AT_THE_ENDS) == Err(RecvTimeoutError::Timeout) {
        let given = given.load(Ordering::Relaxed);
        if reader.has_left(given, has_ended(service), Instant::now()) {
            return;
        }
    }
}

struct Reader {
    given: u64,
    since: Instant,
}

impl Reader {
    fn has_left(&mut self, given: u64, service_ended: bool, now: Instant) -> bool {
        if !service_ended || given != self.given {
            *self = Self { given, since: now };
        }
        now.duration_since(self.since) >= UNREAD_LIMIT
    }
}

fn read_some(mut input: impl Read, buffer: &mut [u8]) -> Option<usize> {
    loop {
        match input.read(buffer) {
            Ok(0) => return None,
            Ok(read) => return Some(read),
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
}

fn give_out(service: &UnixStream, mut output: File, given: &AtomicU64) {
    let mut buffer = [0; BUFFER];
    while let Some(read) = read_some(service, &mut buffer) {
        if output.write_all(&buffer[..read]).is_err() {
            return;
        }
        given.fetch_add(read as u64, Ordering::Relaxed);
    }
}

enum Handed {
    Over,
    ToNobody,
    AfterTheInputEnded,
}

fn take_in(input: File, service: &UnixStream) {
    let mut buffer = [0; BUFFER];
    let mut service_listens = true;
    while let Some(read) = read_some(&input, &mut buffer) {
        if !service_listens {
            continue;
        }
        match hand_over(&buffer[..read], service, &input) {
            Handed::Over => {}
            Handed::ToNobody => service_listens = false,
            Handed::AfterTheInputEnded => return,
        }
    }
}

fn hand_over(mut left: &[u8], mut service: &UnixStream, input: &File) -> Handed {
    while !left.is_empty() {
        match service.write(left) {
            Ok(written) => left = &left[written..],
            Err(error) => match error.kind() {
                ErrorKind::Interrupted => {}
                ErrorKind::WouldBlock | ErrorKind::TimedOut if has_ended(input) => {
                    return Handed::AfterTheInputEnded;
                }
                ErrorKind::WouldBlock | ErrorKind::TimedOut => {}
                _ => return Handed::ToNobody,
            },
        }
    }
    Handed::Over
}

fn has_ended(side: &impl AsRawFd) -> bool {
    let mut descriptor = libc::pollfd {
        fd: side.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: poll receives one descriptor that `side` keeps open.
    let answered = unsafe { libc::poll(&mut descriptor, 1, 0) };
    answered > 0 && descriptor.revents & (libc::POLLHUP | libc::POLLERR) != 0
}

#[cfg(test)]
mod tests {
    use std::os::fd::OwnedFd;
    use std::thread::JoinHandle;

    use super::*;
    use crate::limits::MAX_HOST_JSON;
    use crate::model::{FrameMeta, ImageFormat};
    use crate::testkit::{scratch, worktree};
    use crate::wire::{self, ClientMessage, Event, ServerMessage};

    const LONG: Duration = Duration::from_secs(60);
    const SEVERAL_MIB: usize = 6 * 1024 * 1024;

    fn file(stream: UnixStream) -> File {
        OwnedFd::from(stream).into()
    }

    struct Ends {
        input: UnixStream,
        output: UnixStream,
        service: UnixStream,
        ended: mpsc::Receiver<()>,
        bridge: JoinHandle<()>,
    }

    impl Ends {
        fn new() -> Self {
            let [(input, taken), (output, given), (service, held)] =
                [(); 3].map(|()| UnixStream::pair().unwrap());
            for end in [&input, &output, &service] {
                end.set_read_timeout(Some(LONG)).unwrap();
                end.set_write_timeout(Some(LONG)).unwrap();
            }
            let (ending, ended) = mpsc::channel();
            held.set_write_timeout(Some(LOOK_AT_THE_ENDS)).unwrap();
            let bridge = thread::spawn(move || {
                carry(file(taken), file(given), held);
                ending.send(()).unwrap();
            });
            Self {
                input,
                output,
                service,
                ended,
                bridge,
            }
        }

        fn ends(self) {
            self.ended.recv_timeout(LONG).unwrap();
            self.bridge.join().unwrap();
        }
    }

    fn several_mib(seed: usize) -> Vec<u8> {
        (0..SEVERAL_MIB)
            .map(|at| (at.wrapping_mul(31).wrapping_add(seed) >> 3) as u8)
            .collect()
    }

    fn read_in_small_pieces(mut from: &UnixStream, length: usize) -> Vec<u8> {
        let mut read = Vec::with_capacity(length);
        let mut piece = [0; 777];
        while read.len() < length {
            let most = piece.len().min(length - read.len());
            let count = from.read(&mut piece[..most]).unwrap();
            assert!(count > 0, "ended after {} bytes", read.len());
            read.extend(&piece[..count]);
        }
        read
    }

    #[test]
    fn bytes_pass_unchanged_both_ways_at_once_although_both_readers_are_slow() {
        let ends = Ends::new();
        let (asked, answered) = (several_mib(1), several_mib(2));
        thread::scope(|scope| {
            scope.spawn(|| (&ends.input).write_all(&asked).unwrap());
            scope.spawn(|| (&ends.service).write_all(&answered).unwrap());
            scope.spawn(|| {
                assert!(read_in_small_pieces(&ends.service, SEVERAL_MIB) == asked);
            });
            assert!(read_in_small_pieces(&ends.output, SEVERAL_MIB) == answered);
        });
        drop(ends.input.shutdown(Shutdown::Both));
        ends.ends();
    }

    #[test]
    fn a_side_that_is_not_read_does_not_hold_the_other() {
        let ends = Ends::new();
        let (asked, answered) = (several_mib(1), several_mib(2));
        thread::scope(|scope| {
            let unread = scope.spawn(|| (&ends.service).write_all(&answered).unwrap());
            scope.spawn(|| (&ends.input).write_all(&asked).unwrap());
            assert!(read_in_small_pieces(&ends.service, SEVERAL_MIB) == asked);
            assert!(!unread.is_finished());
            assert!(read_in_small_pieces(&ends.output, SEVERAL_MIB) == answered);
        });
        drop(ends.service.shutdown(Shutdown::Both));
        ends.ends();
    }

    #[test]
    fn messages_with_blobs_arrive_whole() {
        let ends = Ends::new();
        let blob = several_mib(3);
        let meta = FrameMeta {
            seq: 4,
            format: ImageFormat::Jpeg,
            css_width: 390.0,
            css_height: 844.0,
            frozen: None,
            live: 1,
        };
        let frame = ServerMessage::Event(Event::Frame(meta));
        let taken = ClientMessage::FrameTaken { seq: 4 };
        thread::scope(|scope| {
            scope.spawn(|| wire::write_message(&mut &ends.service, &frame, &blob).unwrap());
            let arrived = wire::read_message(&mut &ends.output, MAX_HOST_JSON).unwrap();
            assert!(arrived == Some((frame.clone(), blob.clone())));
        });
        wire::write_message(&mut &ends.input, &taken, &[]).unwrap();
        let arrived = wire::read_message(&mut &ends.service, MAX_HOST_JSON).unwrap();
        assert_eq!(arrived, Some((taken, Vec::new())));
    }

    #[test]
    fn the_end_of_the_input_ends_the_service_after_its_last_bytes() {
        let ends = Ends::new();
        (&ends.input).write_all(b"last words").unwrap();
        ends.input.shutdown(Shutdown::Write).unwrap();
        let mut heard = String::new();
        (&ends.service).read_to_string(&mut heard).unwrap();
        assert_eq!(heard, "last words");
        ends.ends();
    }

    #[test]
    fn the_end_of_the_service_ends_the_output_after_its_last_bytes() {
        let Ends {
            input,
            output,
            service,
            ended,
            ..
        } = Ends::new();
        (&service).write_all(b"last words").unwrap();
        drop(service);
        ended.recv_timeout(LONG).unwrap();
        let mut heard = String::new();
        (&output).read_to_string(&mut heard).unwrap();
        assert_eq!(heard, "last words");
        drop(input);
    }

    #[test]
    fn a_service_that_listens_no_more_is_still_heard_to_its_end() {
        let ends = Ends::new();
        ends.service.shutdown(Shutdown::Read).unwrap();
        (&ends.input).write_all(&several_mib(1)).unwrap();
        (&ends.service).write_all(b"last words").unwrap();
        assert_eq!(read_in_small_pieces(&ends.output, 10), b"last words");
        assert!(ends.ended.try_recv().is_err());
        ends.service.shutdown(Shutdown::Write).unwrap();
        ends.ends();
    }

    #[test]
    fn a_service_that_takes_nothing_does_not_outlast_the_input() {
        let ends = Ends::new();
        ends.input.set_nonblocking(true).unwrap();
        let piece = [0; BUFFER];
        let mut untaken_since = None;
        loop {
            match (&ends.input).write(&piece) {
                Ok(written) => {
                    assert!(written > 0);
                    untaken_since = None;
                }
                Err(error) => {
                    assert_eq!(error.kind(), ErrorKind::WouldBlock);
                    let since = untaken_since.get_or_insert_with(std::time::Instant::now);
                    if since.elapsed() > LOOK_AT_THE_ENDS / 4 {
                        break;
                    }
                    thread::sleep(Duration::from_millis(5));
                }
            }
        }
        assert!(ends.ended.try_recv().is_err());
        ends.input.shutdown(Shutdown::Both).unwrap();
        ends.ends();
    }

    #[test]
    fn only_a_reader_that_takes_nothing_after_the_end_of_the_service_has_left() {
        let start = Instant::now();
        let mut reader = Reader {
            given: 0,
            since: start,
        };
        let almost = UNREAD_LIMIT - LOOK_AT_THE_ENDS;
        let mut now = start;
        for (given, service_ended) in [(1, false), (1, false), (1, true), (2, true), (3, true)] {
            now += almost;
            assert!(!reader.has_left(given, service_ended, now), "{given}");
        }
        assert!(!reader.has_left(3, true, now + almost));
        assert!(reader.has_left(3, true, now + UNREAD_LIMIT));
    }

    fn first_line(connected: Result<(PathBuf, UnixStream)>) -> String {
        let (output, given) = UnixStream::pair().unwrap();
        let (input, taken) = UnixStream::pair().unwrap();
        output.set_read_timeout(Some(LONG)).unwrap();
        drop(input);
        join(connected, file(taken), file(given));
        String::from_utf8(read_line(&mut &output).unwrap()).unwrap()
    }

    #[test]
    fn the_first_line_names_the_top_of_the_worktree() {
        let repository = worktree();
        let nested = repository.path().join("日本語 site");
        std::fs::create_dir(&nested).unwrap();
        let mut argument = OsString::from("--dir=");
        argument.push(&nested);
        let directory = directory_in(&[argument]).unwrap();
        let identity = paths::identity_of(&directory).unwrap();
        let (_service, held) = UnixStream::pair().unwrap();
        let line = first_line(Ok((identity, held)));
        let top = repository.path().canonicalize().unwrap();
        let expected = format!("{{\"version\":1,\"identity\":\"{}\"}}\n", top.display());
        assert_eq!(line, expected);
        assert_eq!(read_greeting(&mut line.as_bytes()), Ok(top));
    }

    #[test]
    fn what_cannot_be_connected_is_told_in_the_first_line() {
        let missing = scratch().path().join("missing");
        let mut argument = OsString::from("--dir=");
        argument.push(&missing);
        for refused in [
            connected(&[argument]),
            connected(&[]),
            connected(&["--dir=".into()]),
            connected(&["--repo=/".into()]),
            connected(&["--dir=/".into(), "--dir=/".into()]),
            Err(unavailable("あ".repeat(MAX_GREETING))),
        ] {
            let sentence = refused.as_ref().unwrap_err().message.clone();
            let line = first_line(refused);
            assert!(line.starts_with("{\"version\":1,\"error\":\""), "{line}");
            let told = read_greeting(&mut line.as_bytes()).unwrap_err();
            assert!(sentence.starts_with(&told.message) && !told.message.is_empty());
        }
    }

    #[test]
    fn a_service_that_hung_up_already_still_gets_one_line() {
        let (service, held) = UnixStream::pair().unwrap();
        drop(service);
        let (output, given) = UnixStream::pair().unwrap();
        let (_input, taken) = UnixStream::pair().unwrap();
        join(Ok(("/repo".into(), held)), file(taken), file(given));
        let mut told = String::new();
        (&output).read_to_string(&mut told).unwrap();
        assert_eq!(told.lines().count(), 1, "{told}");
    }

    #[test]
    fn a_directory_that_json_cannot_name_is_an_error() {
        let identity = PathBuf::from(OsString::from_vec(b"/\xff".to_vec()));
        let (_service, held) = UnixStream::pair().unwrap();
        let line = first_line(Ok((identity, held)));
        assert!(line.starts_with("{\"version\":1,\"error\":\""), "{line}");
    }

    #[test]
    fn a_greeting_is_read_to_its_end_and_no_further() {
        let mut input = "{\"version\":1,\"identity\":\"/repo\",\"more\":2}\nrest".as_bytes();
        assert_eq!(read_greeting(&mut input), Ok(PathBuf::from("/repo")));
        assert_eq!(input, b"rest");
    }

    #[test]
    fn a_greeting_has_at_most_8_kib() {
        let start = "{\"version\":1,\"identity\":\"/";
        let end = "\"}\n";
        let of = |length: usize| {
            let filling = "a".repeat(length - start.len() - end.len());
            format!("{start}{filling}{end}")
        };
        assert!(read_greeting(&mut of(MAX_GREETING).as_bytes()).is_ok());
        assert!(read_greeting(&mut of(MAX_GREETING + 1).as_bytes()).is_err());
        assert!(read_greeting(&mut io::repeat(b'a')).is_err());
    }

    #[test]
    fn what_is_no_greeting_is_refused() {
        for line in [
            "",
            "{\"version\":1,\"identity\":\"/repo\"}",
            "\n",
            "[1]\n",
            "{\"version\":1}\n",
            "{\"version\":2,\"identity\":\"/repo\"}\n",
            "{\"identity\":\"/repo\"}\n",
            "{\"version\":1,\"identity\":\"repo\"}\n",
            "Last login: today\n",
        ] {
            assert!(read_greeting(&mut line.as_bytes()).is_err(), "{line:?}");
        }
        let error = read_greeting(&mut "{\"version\":1,\"error\":\"理由です\"}\n".as_bytes());
        assert_eq!(error.unwrap_err().message, "理由です");
    }
}
