use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read};
use std::net::Shutdown;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::error::{Error, ErrorCode, Result};
use crate::limits::{MAX_CLIENT_JSON, PROTOCOL_VERSION};
use crate::outbox::{Outbox, Outgoing};
use crate::paths::{self, Lease};
use crate::session::{Answer, Origin, Session};
use crate::wire::{self, ClientMessage, Event, Request, ServerMessage};

const MAX_CONNECTIONS: usize = 8;
const MAX_SOCKET_PATH: usize = 103;
const FIRST_MESSAGE_LIMIT: Duration = Duration::from_secs(2);
const CONNECT_LIMIT: Duration = Duration::from_secs(2);
const WRITE_LIMIT: Duration = Duration::from_secs(5);
const LAST_REPLIES_LIMIT: Duration = Duration::from_secs(10);
const END_NOTICE_LIMIT: Duration = Duration::from_secs(10);
const ACCEPT_POLL: Duration = Duration::from_millis(20);
const POLL_AT_REST: Duration = Duration::from_millis(25);
const POLL_WITH_A_REPLY_DUE: Duration = Duration::from_millis(2);

pub(crate) fn may_change_the_session(request: &Request) -> bool {
    !matches!(
        request.inside(),
        Request::Attach
            | Request::Status
            | Request::Console { .. }
            | Request::Network { .. }
            | Request::Inspect { .. }
            | Request::Probe { .. }
            | Request::Observe { .. }
            | Request::Outline { .. }
            | Request::Screenshot { .. }
            | Request::Steps
            | Request::Notes
            | Request::PageWidth
            | Request::FeedbackList
            | Request::FeedbackPrompt
            | Request::FeedbackAwait
    )
}

pub(crate) fn unanswered(request_may_have_changed_something: bool) -> Error {
    if request_may_have_changed_something {
        Error::new(
            ErrorCode::OutcomeUnknown,
            "操作の結果を確認できません。繰り返す前に status で状態を確認してください",
        )
    } else {
        Error::new(
            ErrorCode::Unavailable,
            "プレビューのサービスから応答がありませんでした",
        )
    }
}

fn current_user() -> libc::uid_t {
    // SAFETY: geteuid has no arguments and accesses no caller memory.
    unsafe { libc::geteuid() }
}

pub(crate) fn same_user(stream: &UnixStream) -> bool {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: zero is a valid value for the plain credential struct.
        let mut credentials: libc::ucred = unsafe { std::mem::zeroed() };
        let mut length = size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: the socket is open and the output buffer has the given length.
        let answered = unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&raw mut credentials).cast(),
                &mut length,
            )
        } == 0;
        answered && length as usize == size_of::<libc::ucred>() && credentials.uid == current_user()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let (mut user, mut group) = (0, 0);
        // SAFETY: the socket is open and both outputs are valid for writes.
        let answered = unsafe { libc::getpeereid(stream.as_raw_fd(), &mut user, &mut group) } == 0;
        answered && user == current_user()
    }
}

fn wait_for(stream: &UnixStream, events: libc::c_short, deadline: Instant) -> io::Result<()> {
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(ErrorKind::TimedOut.into());
        }
        let mut descriptor = libc::pollfd {
            fd: stream.as_raw_fd(),
            events,
            revents: 0,
        };
        let millis = left.as_millis().clamp(1, libc::c_int::MAX as u128) as libc::c_int;
        // SAFETY: poll receives one descriptor that `stream` keeps open.
        match unsafe { libc::poll(&mut descriptor, 1, millis) } {
            0 => {}
            1.. => return Ok(()),
            _ => {
                let error = io::Error::last_os_error();
                if error.kind() != ErrorKind::Interrupted {
                    return Err(error);
                }
            }
        }
    }
}

pub(crate) struct ReadBefore<'a> {
    pub stream: &'a UnixStream,
    pub deadline: Option<Instant>,
}

impl Read for ReadBefore<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if let Some(deadline) = self.deadline {
            wait_for(self.stream, libc::POLLIN, deadline)?;
        }
        let mut stream = self.stream;
        stream.read(buffer)
    }
}

fn unix_address(path: &Path) -> io::Result<(libc::sockaddr_un, libc::socklen_t)> {
    let bytes = path.as_os_str().as_bytes();
    // SAFETY: zero is a valid value for the C address structure.
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    if bytes.len() >= address.sun_path.len() || bytes.contains(&0) {
        return Err(ErrorKind::InvalidInput.into());
    }
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (target, source) in address.sun_path.iter_mut().zip(bytes) {
        *target = *source as libc::c_char;
    }
    let length = std::mem::offset_of!(libc::sockaddr_un, sun_path) + bytes.len() + 1;
    #[cfg(target_os = "macos")]
    {
        address.sun_len = length as u8;
    }
    Ok((address, length as libc::socklen_t))
}

pub(crate) fn connect_before(path: &Path, deadline: Instant) -> io::Result<UnixStream> {
    let (address, length) = unix_address(path)?;
    // SAFETY: socket accesses no caller memory and returns a new descriptor or -1.
    let descriptor = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
    if descriptor < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the descriptor was just created and has no other owner.
    let stream = UnixStream::from(unsafe { OwnedFd::from_raw_fd(descriptor) });
    // SAFETY: fcntl accesses no caller memory and the descriptor is open.
    if unsafe { libc::fcntl(descriptor, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
        return Err(io::Error::last_os_error());
    }
    stream.set_nonblocking(true)?;
    loop {
        if Instant::now() >= deadline {
            return Err(ErrorKind::TimedOut.into());
        }
        // SAFETY: the address is initialised and `length` covers its used part.
        if unsafe { libc::connect(descriptor, (&raw const address).cast(), length) } == 0 {
            break;
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::EISCONN) => break,
            Some(libc::EINTR) => {}
            Some(libc::EAGAIN) => thread::sleep(ACCEPT_POLL),
            Some(libc::EINPROGRESS | libc::EALREADY) => {
                wait_for(&stream, libc::POLLOUT, deadline)?;
                match stream.take_error()? {
                    Some(error) => return Err(error),
                    None => break,
                }
            }
            _ => return Err(error),
        }
    }
    stream.set_nonblocking(false)?;
    stream.set_write_timeout(Some(WRITE_LIMIT))?;
    Ok(stream)
}

fn unusable(socket: &Path, reason: impl std::fmt::Display) -> Error {
    Error::new(
        ErrorCode::Storage,
        format!("通信先を用意できません: {}: {reason}", socket.display()),
    )
}

pub(crate) struct Claim {
    socket: PathBuf,
    name: CString,
    directory: File,
    lease: Lease,
}

impl Claim {
    pub(crate) fn take(socket: &Path) -> Result<Option<Claim>> {
        let failed = |error: io::Error| unusable(socket, error);
        if !socket.is_absolute() || socket.as_os_str().len() > MAX_SOCKET_PATH {
            return Err(unusable(
                socket,
                format!("{MAX_SOCKET_PATH} バイト以内の絶対パスが必要です"),
            ));
        }
        let (Some(parent), Some(name)) = (socket.parent(), socket.file_name()) else {
            return Err(unusable(socket, "ファイル名がありません"));
        };
        let name = CString::new(name.as_bytes()).map_err(|error| unusable(socket, error))?;
        paths::private_dir(parent)?;
        let directory = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(parent)
            .map_err(failed)?;
        let lease = Lease::try_acquire(&socket.with_extension("lock"))?;
        Ok(lease.map(|lease| Claim {
            socket: socket.to_owned(),
            name,
            directory,
            lease,
        }))
    }

    fn remove_a_dead_socket(&self) -> Result<()> {
        let failed = |error: io::Error| unusable(&self.socket, error);
        let metadata = match fs::symlink_metadata(&self.socket) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(failed(error)),
        };
        if !metadata.file_type().is_socket() || metadata.uid() != current_user() {
            return Err(unusable(
                &self.socket,
                "このユーザーのソケットではないため置き換えません",
            ));
        }
        match connect_before(&self.socket, Instant::now() + CONNECT_LIMIT) {
            Ok(_) => Err(already_served()),
            Err(error) if error.kind() == ErrorKind::ConnectionRefused => {
                fs::remove_file(&self.socket).map_err(failed)
            }
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => Err(failed(error)),
        }
    }

    pub(crate) fn serve(self, session: Arc<dyn Session>) -> Result<Server> {
        self.remove_a_dead_socket()?;
        let failed = |error: io::Error| unusable(&self.socket, error);
        let listener = UnixListener::bind(&self.socket).map_err(failed)?;
        let metadata = fs::symlink_metadata(&self.socket).map_err(failed)?;
        let guard = SocketGuard {
            directory: self.directory,
            name: self.name,
            device: metadata.dev(),
            inode: metadata.ino(),
        };
        fs::set_permissions(&self.socket, fs::Permissions::from_mode(0o600)).map_err(failed)?;
        listener.set_nonblocking(true).map_err(failed)?;
        let stop = Arc::new(AtomicBool::new(false));
        let endpoint = Endpoint {
            session,
            listener,
            guard,
            lease: self.lease,
            stop: stop.clone(),
        };
        let thread = thread::Builder::new()
            .name("web-preview-service".into())
            .spawn(move || endpoint.run())
            .map_err(failed)?;
        Ok(Server {
            stop,
            thread: Some(thread),
        })
    }
}

fn already_served() -> Error {
    Error::new(
        ErrorCode::Conflict,
        "このワークツリーのプレビューはすでに動作しています",
    )
}

struct SocketGuard {
    directory: File,
    name: CString,
    device: u64,
    inode: u64,
}

impl Drop for SocketGuard {
    fn drop(&mut self) {
        // SAFETY: zero is a valid value for the plain stat buffer.
        let mut found: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: the directory is open, the name ends with NUL and the buffer is valid.
        let is_there = unsafe {
            libc::fstatat(
                self.directory.as_raw_fd(),
                self.name.as_ptr(),
                &mut found,
                libc::AT_SYMLINK_NOFOLLOW,
            )
        } == 0;
        if is_there
            && found.st_dev as u64 == self.device
            && found.st_ino == self.inode
            && found.st_mode & libc::S_IFMT == libc::S_IFSOCK
        {
            // SAFETY: the directory is open and the name ends with NUL.
            unsafe { libc::unlinkat(self.directory.as_raw_fd(), self.name.as_ptr(), 0) };
        }
    }
}

pub struct Server {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Server {
    pub fn start(session: Arc<dyn Session>, socket: &Path) -> Result<Server> {
        Claim::take(socket)?
            .ok_or_else(already_served)?
            .serve(session)
    }

    pub fn stop(mut self) -> Result<()> {
        self.finish()
    }

    fn finish(&mut self) -> Result<()> {
        self.stop.store(true, Ordering::Release);
        match self.thread.take().map(JoinHandle::join) {
            Some(Err(_)) => Err(Error::new(
                ErrorCode::Unavailable,
                "プレビューのサービスが異常終了しました",
            )),
            _ => Ok(()),
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}

struct Connection {
    stream: Arc<UnixStream>,
    thread: JoinHandle<()>,
}

fn wait_until_all_are_finished(connections: &[Connection], limit: Duration) {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline && connections.iter().any(|c| !c.thread.is_finished()) {
        thread::sleep(ACCEPT_POLL);
    }
}

fn hang_up(stream: &UnixStream) {
    for side in [Shutdown::Read, Shutdown::Write] {
        let _ = stream.shutdown(side);
    }
}

struct Endpoint {
    session: Arc<dyn Session>,
    listener: UnixListener,
    guard: SocketGuard,
    lease: Lease,
    stop: Arc<AtomicBool>,
}

impl Endpoint {
    fn run(self) {
        let is_overdue = Arc::new(AtomicBool::new(false));
        let mut connections: Vec<Connection> = Vec::new();
        while !self.stop.load(Ordering::Acquire) && self.session.ended().is_none() {
            connections.retain(|connection| !connection.thread.is_finished());
            match self.listener.accept() {
                Ok((stream, _)) if connections.len() < MAX_CONNECTIONS => {
                    connections.extend(self.connect(stream, &is_overdue));
                }
                Ok(_) => {}
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(_) => thread::sleep(ACCEPT_POLL),
            }
        }
        drop(self.listener);
        drop(self.guard);
        drop(self.lease);
        for connection in &connections {
            let _ = connection.stream.shutdown(Shutdown::Read);
        }
        wait_until_all_are_finished(&connections, LAST_REPLIES_LIMIT);
        is_overdue.store(true, Ordering::Release);
        wait_until_all_are_finished(&connections, END_NOTICE_LIMIT);
        for connection in connections {
            hang_up(&connection.stream);
            let _ = connection.thread.join();
        }
    }

    fn connect(&self, stream: UnixStream, is_overdue: &Arc<AtomicBool>) -> Option<Connection> {
        let stream = Arc::new(stream);
        let peer = Peer::new(self.session.clone(), stream.clone(), is_overdue.clone());
        let thread = thread::Builder::new()
            .name("web-preview-reader".into())
            .spawn(move || peer.run())
            .ok()?;
        Some(Connection { stream, thread })
    }
}

enum Due {
    Reply {
        id: u64,
        may_have_changed: bool,
        answered: Receiver<Result<Answer>>,
    },
    Refusal {
        id: u64,
        error: Error,
    },
    Events(Arc<Outbox>),
}

fn understood(message: Value) -> std::result::Result<ClientMessage, Option<(u64, Error)>> {
    let request = message.get("request");
    let field = |name| request.and_then(|request| request.get(name)?.as_u64());
    let id = field("id");
    if request.is_some() && field("protocol_version") != Some(u64::from(PROTOCOL_VERSION)) {
        return Err(id.map(|id| {
            let error = Error::new(
                ErrorCode::InvalidRequest,
                "プレビューのプロトコルの版が異なります。Noa を再起動してください",
            );
            (id, error)
        }));
    }
    serde_json::from_value(message).map_err(|error| {
        let error = Error::new(
            ErrorCode::InvalidRequest,
            format!("要求の形式が正しくありません: {error}"),
        );
        id.map(|id| (id, error))
    })
}

struct Owed {
    dues: Receiver<Due>,
    replies: Vec<Due>,
    events: Option<Arc<Outbox>>,
    is_reading: bool,
}

impl Owed {
    fn new(dues: Receiver<Due>) -> Self {
        Self {
            dues,
            replies: Vec::new(),
            events: None,
            is_reading: true,
        }
    }

    fn is_settled(&self) -> bool {
        !self.is_reading && self.replies.is_empty()
    }

    fn accept(&mut self, due: std::result::Result<Due, TryRecvError>) -> bool {
        match due {
            Ok(Due::Events(outbox)) => self.events = Some(outbox),
            Ok(due) => self.replies.push(due),
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => {
                self.is_reading = false;
                return false;
            }
        }
        true
    }

    fn wait(&mut self) -> Option<Outgoing> {
        let is_at_rest = self.replies.is_empty();
        match &self.events {
            Some(outbox) if is_at_rest => outbox.next(POLL_AT_REST),
            Some(outbox) => outbox.next(POLL_WITH_A_REPLY_DUE),
            None if is_at_rest => {
                let due = self.dues.recv().map_err(|_| TryRecvError::Disconnected);
                self.accept(due);
                None
            }
            None => {
                thread::sleep(POLL_WITH_A_REPLY_DUE);
                None
            }
        }
    }
}

struct Peer {
    session: Arc<dyn Session>,
    stream: Arc<UnixStream>,
    is_overdue: Arc<AtomicBool>,
    handing_over: Mutex<()>,
}

impl Peer {
    fn new(
        session: Arc<dyn Session>,
        stream: Arc<UnixStream>,
        is_overdue: Arc<AtomicBool>,
    ) -> Self {
        Self {
            session,
            stream,
            is_overdue,
            handing_over: Mutex::default(),
        }
    }

    fn handing_over(&self) -> MutexGuard<'_, ()> {
        self.handing_over
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn run(&self) {
        let is_usable = same_user(&self.stream)
            && self.stream.set_nonblocking(false).is_ok()
            && self.stream.set_write_timeout(Some(WRITE_LIMIT)).is_ok();
        if is_usable {
            thread::scope(|scope| {
                let (due, dues) = mpsc::channel();
                let writer = thread::Builder::new()
                    .name("web-preview-writer".into())
                    .spawn_scoped(scope, move || {
                        let _ = self.write(dues);
                        hang_up(&self.stream);
                    });
                if writer.is_ok() {
                    self.read(due);
                }
            });
        }
        hang_up(&self.stream);
    }

    fn read(&self, due: Sender<Due>) {
        let mut attached: Option<(u64, Arc<Outbox>)> = None;
        let mut input = ReadBefore {
            stream: &self.stream,
            deadline: Some(Instant::now() + FIRST_MESSAGE_LIMIT),
        };
        while let Ok(Some((message, _))) = wire::read_message(&mut input, MAX_CLIENT_JSON) {
            input.deadline = None;
            let _until_it_is_due = self.handing_over();
            let next = match understood(message) {
                Ok(ClientMessage::FrameTaken { seq }) => {
                    if let Some((_, outbox)) = &attached {
                        outbox.frame_taken(seq);
                    }
                    continue;
                }
                Ok(ClientMessage::Request { id, request, .. }) => {
                    if request == Request::Attach && attached.is_none() {
                        let outbox = Outbox::new();
                        attached = Some((self.session.attach(outbox.clone()), outbox.clone()));
                        let _ = due.send(Due::Events(outbox));
                    }
                    let origin = match attached {
                        Some((watcher, _)) => Origin::Widget(watcher),
                        None => Origin::Cli,
                    };
                    Due::Reply {
                        id,
                        may_have_changed: may_change_the_session(&request),
                        answered: self.session.submit(request, origin),
                    }
                }
                Err(Some((id, error))) => Due::Refusal { id, error },
                Err(None) => break,
            };
            if due.send(next).is_err() {
                break;
            }
        }
        if let Some((watcher, _)) = attached {
            self.session.detach(watcher);
        }
    }

    fn write(&self, dues: Receiver<Due>) -> io::Result<()> {
        let mut owed = Owed::new(dues);
        let mut ending = None;
        let mut answer_by = None;
        while !owed.is_settled() {
            match owed.wait() {
                Some(Outgoing::Ended { reason }) => {
                    ending = Some(reason);
                    answer_by = Some(Instant::now() + LAST_REPLIES_LIMIT);
                    let _ = self.stream.shutdown(Shutdown::Read);
                }
                Some(event) => self.forward(event, &mut owed)?,
                None => self.send_ready_replies(&mut owed)?,
            }
            if self.is_overdue.load(Ordering::Acquire)
                || answer_by.is_some_and(|limit| Instant::now() >= limit)
            {
                break;
            }
        }
        let Some(outbox) = owed.events.clone() else {
            return Ok(());
        };
        if let Some(reason) = self.session.ended() {
            outbox.end(&reason);
        }
        let view_and_end = [(); 2].map(|()| outbox.next(Duration::ZERO));
        for last in view_and_end.into_iter().flatten() {
            match last {
                Outgoing::Session(_) => self.forward(last, &mut owed)?,
                Outgoing::Frame(..) => {}
                Outgoing::Ended { reason } => ending = Some(reason),
            }
        }
        match ending {
            Some(reason) => self.forward(Outgoing::Ended { reason }, &mut owed),
            None => Ok(()),
        }
    }

    fn send_ready_replies(&self, owed: &mut Owed) -> io::Result<()> {
        loop {
            {
                let _every_request_taken_is_due = self.handing_over();
                while owed.accept(owed.dues.try_recv()) {}
            }
            let due = owed.replies.len();
            for reply in std::mem::take(&mut owed.replies) {
                owed.replies.extend(self.settle(reply)?);
            }
            if owed.replies.len() == due {
                return Ok(());
            }
        }
    }

    fn settle(&self, due: Due) -> io::Result<Option<Due>> {
        let (id, result) = match due {
            Due::Reply {
                id,
                may_have_changed,
                answered,
            } => match answered.try_recv() {
                Ok(result) => (id, result),
                Err(TryRecvError::Disconnected) => (id, Err(unanswered(may_have_changed))),
                Err(TryRecvError::Empty) => {
                    return Ok(Some(Due::Reply {
                        id,
                        may_have_changed,
                        answered,
                    }));
                }
            },
            Due::Refusal { id, error } => (id, Err(error)),
            Due::Events(_) => return Ok(None),
        };
        let (result, blob) = match result {
            Ok(Answer { reply, blob }) => (Ok(reply), blob),
            Err(error) => (Err(error), Vec::new()),
        };
        match self.send(&ServerMessage::Reply { id, result }, &blob) {
            Err(error) if error.kind() == ErrorKind::InvalidData => {
                let result = Err(Error::new(
                    ErrorCode::TooLarge,
                    "応答が通信の上限を超えています。件数を絞り込んでください",
                ));
                self.send(&ServerMessage::Reply { id, result }, &[])?;
            }
            sent => sent?,
        }
        Ok(None)
    }

    fn forward(&self, outgoing: Outgoing, owed: &mut Owed) -> io::Result<()> {
        self.send_ready_replies(owed)?;
        match outgoing {
            Outgoing::Session(view) => self.send(&ServerMessage::Event(Event::Session(view)), &[]),
            Outgoing::Frame(meta, bytes) => {
                let seq = meta.seq;
                match self.send(&ServerMessage::Event(Event::Frame(meta)), &bytes) {
                    Err(error) if error.kind() == ErrorKind::InvalidData => {
                        if let Some(outbox) = &owed.events {
                            outbox.frame_taken(seq);
                        }
                        Ok(())
                    }
                    sent => sent,
                }
            }
            Outgoing::Ended { reason } => {
                self.send(&ServerMessage::Event(Event::Ended { reason }), &[])
            }
        }
    }

    fn send(&self, message: &ServerMessage, blob: &[u8]) -> io::Result<()> {
        wire::write_message(&mut &*self.stream, message, blob)
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::sync::Mutex;

    use tempfile::TempDir;

    use super::*;
    use crate::limits::MAX_HOST_JSON;
    use crate::model::{FrameMeta, ImageFormat};
    use crate::testkit::{FakeSession, session_view, short_scratch};
    use crate::wire::Reply;

    const LONG: Duration = Duration::from_secs(30);

    struct Place {
        _directory: TempDir,
        socket: PathBuf,
    }

    impl Place {
        fn new() -> Self {
            let directory = short_scratch();
            let socket = directory.path().canonicalize().unwrap().join("run/s.sock");
            Self {
                _directory: directory,
                socket,
            }
        }

        fn serve(&self, session: impl Session + 'static) -> Server {
            Server::start(Arc::new(session), &self.socket).unwrap()
        }

        fn leave_a_dead_socket(&self) {
            paths::private_dir(self.socket.parent().unwrap()).unwrap();
            drop(UnixListener::bind(&self.socket).unwrap());
            eventually(|| {
                let deadline = Instant::now() + LONG;
                connect_before(&self.socket, deadline)
                    .is_err_and(|error| error.kind() == ErrorKind::ConnectionRefused)
            });
        }

        fn code(&self) -> ErrorCode {
            match Server::start(Arc::new(FakeSession::replying(Reply::Done)), &self.socket) {
                Ok(_) => panic!("{} was taken", self.socket.display()),
                Err(error) => error.code,
            }
        }

        fn call(&self) -> Caller {
            let deadline = Instant::now() + LONG;
            Caller {
                stream: connect_before(&self.socket, deadline).unwrap(),
            }
        }
    }

    struct Caller {
        stream: UnixStream,
    }

    impl Caller {
        fn ask(&self, id: u64, request: Request) {
            self.say(&ClientMessage::Request {
                id,
                protocol_version: PROTOCOL_VERSION,
                request,
            });
        }

        fn say(&self, message: &impl serde::Serialize) {
            wire::write_message(&mut &self.stream, message, &[]).unwrap();
        }

        fn hear(&self) -> Option<(ServerMessage, Vec<u8>)> {
            self.hear_within(LONG).unwrap()
        }

        fn hear_within(&self, limit: Duration) -> io::Result<Option<(ServerMessage, Vec<u8>)>> {
            let mut input = ReadBefore {
                stream: &self.stream,
                deadline: Some(Instant::now() + limit),
            };
            wire::read_message(&mut input, MAX_HOST_JSON)
        }

        fn hear_reply(&self) -> (u64, Result<Reply>) {
            match self.hear() {
                Some((ServerMessage::Reply { id, result }, _)) => (id, result),
                other => panic!("{other:?}"),
            }
        }
    }

    fn mode(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().mode() & 0o777
    }

    fn done() -> FakeSession {
        FakeSession::replying(Reply::Done)
    }

    fn eventually(holds: impl Fn() -> bool) {
        let deadline = Instant::now() + LONG;
        while !holds() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[derive(Clone, Default)]
    struct Held(Arc<Mutex<HeldState>>);

    #[derive(Default)]
    struct HeldState {
        answers: Vec<mpsc::Sender<Result<Answer>>>,
        outbox: Option<Arc<Outbox>>,
        has_been_left: bool,
        ended: Option<String>,
    }

    #[derive(Clone, Copy, Debug)]
    enum Told {
        ByTheOutbox,
        ByTheSession,
        ByBoth,
    }

    const EVERY_WAY_TO_END: [Told; 3] = [Told::ByTheOutbox, Told::ByTheSession, Told::ByBoth];

    impl Held {
        fn take(&self, index: usize) -> mpsc::Sender<Result<Answer>> {
            eventually(|| self.0.lock().unwrap().answers.len() > index);
            self.0.lock().unwrap().answers.remove(index)
        }

        fn outbox(&self) -> Arc<Outbox> {
            self.0.lock().unwrap().outbox.clone().unwrap()
        }

        fn has_been_left(&self) -> bool {
            self.0.lock().unwrap().has_been_left
        }

        fn end(&self, told: Told) {
            let mut state = self.0.lock().unwrap();
            if !matches!(told, Told::ByTheOutbox) {
                state.ended = Some("closed".into());
            }
            if !matches!(told, Told::ByTheSession) {
                state.outbox.as_ref().unwrap().end("closed");
            }
        }

        fn watched_from(&self, place: &Place) -> Caller {
            let caller = place.call();
            caller.ask(1, Request::Attach);
            self.take(0).send(plain(Reply::Done)).unwrap();
            assert_eq!(caller.hear(), Some(reply_to(1)));
            caller
        }
    }

    impl Session for Held {
        fn submit(&self, _request: Request, _origin: Origin) -> Receiver<Result<Answer>> {
            let (answer, answered) = mpsc::channel();
            self.0.lock().unwrap().answers.push(answer);
            answered
        }

        fn attach(&self, outbox: Arc<Outbox>) -> u64 {
            self.0.lock().unwrap().outbox = Some(outbox);
            1
        }

        fn detach(&self, _watcher: u64) {
            self.0.lock().unwrap().has_been_left = true;
        }

        fn ended(&self) -> Option<String> {
            self.0.lock().unwrap().ended.clone()
        }
    }

    fn plain(reply: Reply) -> Result<Answer> {
        Ok(Answer {
            reply,
            blob: Vec::new(),
        })
    }

    type Heard = (ServerMessage, Vec<u8>);

    fn reply_to(id: u64) -> Heard {
        let result = Ok(Reply::Done);
        (ServerMessage::Reply { id, result }, Vec::new())
    }

    fn the_view() -> Heard {
        let view = Event::Session(Box::new(session_view()));
        (ServerMessage::Event(view), Vec::new())
    }

    fn the_frame(seq: u64, bytes: &[u8]) -> Heard {
        let frame = Event::Frame(frame(seq));
        (ServerMessage::Event(frame), bytes.to_vec())
    }

    fn the_end() -> Heard {
        let ended = Event::Ended {
            reason: "closed".into(),
        };
        (ServerMessage::Event(ended), Vec::new())
    }

    #[test]
    fn the_socket_and_its_directory_are_for_this_user_only() {
        let place = Place::new();
        let server = place.serve(done());
        assert_eq!(mode(&place.socket), 0o600);
        assert_eq!(mode(place.socket.parent().unwrap()), 0o700);
        server.stop().unwrap();
        assert!(!place.socket.exists());
    }

    #[test]
    fn a_directory_others_can_read_is_refused_and_not_changed() {
        let place = Place::new();
        let directory = place.socket.parent().unwrap();
        fs::create_dir(directory).unwrap();
        fs::set_permissions(directory, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(place.code(), ErrorCode::Storage);
        assert_eq!(mode(directory), 0o755);
        assert_eq!(fs::read_dir(directory).unwrap().count(), 0);
    }

    #[test]
    fn a_live_socket_is_not_replaced() {
        let place = Place::new();
        let server = place.serve(done());
        assert_eq!(place.code(), ErrorCode::Conflict);
        assert!(Claim::take(&place.socket).unwrap().is_none());
        let caller = place.call();
        caller.ask(1, Request::Status);
        assert_eq!(caller.hear_reply(), (1, Ok(Reply::Done)));
        server.stop().unwrap();

        let without_a_lock = UnixListener::bind(&place.socket).unwrap();
        assert_eq!(place.code(), ErrorCode::Conflict);
        without_a_lock.set_nonblocking(true).unwrap();
        without_a_lock.accept().unwrap();
    }

    #[test]
    fn a_dead_socket_is_replaced() {
        let place = Place::new();
        place.leave_a_dead_socket();
        let claim = Claim::take(&place.socket).unwrap();
        let claim = claim.expect("nobody holds the lock");
        let _server = claim.serve(Arc::new(done())).unwrap();
        let caller = place.call();
        caller.ask(1, Request::Status);
        assert_eq!(caller.hear_reply().0, 1);
    }

    #[test]
    fn a_file_that_is_no_socket_is_left_alone() {
        let place = Place::new();
        paths::private_dir(place.socket.parent().unwrap()).unwrap();
        fs::write(&place.socket, b"kept").unwrap();
        assert_eq!(place.code(), ErrorCode::Storage);
        assert_eq!(fs::read(&place.socket).unwrap(), b"kept");
    }

    #[test]
    fn stopping_removes_only_the_socket_it_made() {
        let place = Place::new();
        let server = place.serve(done());
        let beside = place.socket.with_extension("new");
        let newer = UnixListener::bind(&beside).unwrap();
        fs::rename(&beside, &place.socket).unwrap();
        server.stop().unwrap();
        assert!(place.socket.exists());
        drop(newer);
    }

    #[test]
    fn a_client_that_sends_nothing_or_too_slowly_is_dropped() {
        let place = Place::new();
        let session = done();
        let _server = place.serve(session.clone());
        let (silent, slow) = (place.call(), place.call());
        let dripping = thread::spawn(move || {
            let mut stream = &slow.stream;
            while stream.write_all(&[0]).is_ok() {
                thread::sleep(Duration::from_millis(500));
            }
        });
        let asked = Instant::now();
        assert_eq!(silent.hear(), None);
        assert!(asked.elapsed() >= FIRST_MESSAGE_LIMIT - Duration::from_millis(500));
        dripping.join().unwrap();
        assert_eq!(session.requests(), []);
    }

    #[test]
    fn a_client_that_has_spoken_may_stay_silent() {
        let place = Place::new();
        let _server = place.serve(done());
        let caller = place.call();
        caller.ask(1, Request::Status);
        assert_eq!(caller.hear_reply().0, 1);
        thread::sleep(FIRST_MESSAGE_LIMIT + Duration::from_millis(500));
        caller.ask(2, Request::Status);
        assert_eq!(caller.hear_reply().0, 2);
    }

    #[test]
    fn no_more_than_eight_clients_are_served_at_once() {
        let place = Place::new();
        let _server = place.serve(done());
        let mut callers: Vec<Caller> = (0..MAX_CONNECTIONS).map(|_| place.call()).collect();
        for caller in &callers {
            caller.ask(1, Request::Status);
            assert_eq!(caller.hear_reply().0, 1);
        }
        assert!(matches!(place.call().hear_within(LONG), Ok(None) | Err(_)));
        callers.pop();
        eventually(|| {
            let caller = place.call();
            let asked = wire::write_message(
                &mut &caller.stream,
                &ClientMessage::Request {
                    id: 1,
                    protocol_version: PROTOCOL_VERSION,
                    request: Request::Status,
                },
                &[],
            );
            asked.is_ok() && matches!(caller.hear_within(LONG), Ok(Some(_)))
        });
    }

    #[test]
    fn replies_arrive_as_they_are_ready_with_their_blobs() {
        let place = Place::new();
        let session = Held::default();
        let _server = place.serve(session.clone());
        let caller = place.call();
        caller.ask(1, Request::FeedbackClear);
        caller.ask(2, Request::Status);
        let second = session.take(1);
        second
            .send(Ok(Answer {
                reply: Reply::Done,
                blob: vec![1, 2, 3],
            }))
            .unwrap();
        let done = |id| ServerMessage::Reply {
            id,
            result: Ok(Reply::Done),
        };
        assert_eq!(caller.hear(), Some((done(2), vec![1, 2, 3])));
        session.take(0).send(plain(Reply::Done)).unwrap();
        assert_eq!(caller.hear(), Some((done(1), Vec::new())));
    }

    #[test]
    fn a_dropped_answer_is_unknown_only_where_something_may_have_changed() {
        let place = Place::new();
        let session = Held::default();
        let _server = place.serve(session.clone());
        let caller = place.call();
        for (request, code) in [
            (Request::Status, ErrorCode::Unavailable),
            (Request::Unfreeze, ErrorCode::OutcomeUnknown),
            (Request::Status.at(3), ErrorCode::Unavailable),
            (Request::Unfreeze.at(3), ErrorCode::OutcomeUnknown),
        ] {
            caller.ask(1, request);
            drop(session.take(0));
            assert_eq!(caller.hear_reply().1.unwrap_err().code, code);
        }
    }

    #[test]
    fn another_protocol_version_and_an_unknown_request_are_refused() {
        let place = Place::new();
        let session = done();
        let _server = place.serve(session.clone());
        let caller = place.call();
        for (version, request) in [
            (PROTOCOL_VERSION + 1, "status"),
            (PROTOCOL_VERSION + 1, "from_the_future"),
            (PROTOCOL_VERSION, "from_the_future"),
        ] {
            caller.say(&serde_json::json!({
                "request": {"id": 7, "protocol_version": version, "request": request}
            }));
            let (id, result) = caller.hear_reply();
            let error = result.unwrap_err();
            assert_eq!((id, error.code), (7, ErrorCode::InvalidRequest));
            assert_eq!(
                error.message.contains("再起動"),
                version != PROTOCOL_VERSION,
                "{error}"
            );
        }
        assert_eq!(session.requests(), []);
    }

    #[test]
    fn a_reply_over_the_limit_is_an_error_and_the_connection_goes_on() {
        let place = Place::new();
        let session = Held::default();
        let _server = place.serve(session.clone());
        let caller = place.call();
        caller.ask(1, Request::Status);
        let long = Value::String("a".repeat(MAX_HOST_JSON));
        session.take(0).send(plain(Reply::Value(long))).unwrap();
        assert_eq!(caller.hear_reply().1.unwrap_err().code, ErrorCode::TooLarge);
        caller.ask(2, Request::Status);
        session.take(0).send(plain(Reply::Done)).unwrap();
        assert_eq!(caller.hear_reply(), (2, Ok(Reply::Done)));
    }

    fn frame(seq: u64) -> FrameMeta {
        FrameMeta {
            seq,
            format: ImageFormat::Jpeg,
            css_width: 390.0,
            css_height: 844.0,
            frozen: None,
            live: 1,
        }
    }

    #[test]
    fn an_attached_client_is_a_widget_and_gets_events_until_it_leaves() {
        let place = Place::new();
        let session = done();
        let _server = place.serve(session.clone());
        let caller = place.call();
        caller.ask(1, Request::Status);
        assert_eq!(caller.hear_reply(), (1, Ok(Reply::Done)));
        caller.ask(2, Request::Attach);
        assert_eq!(caller.hear_reply(), (2, Ok(Reply::Done)));
        caller.ask(3, Request::Attach);
        assert_eq!(caller.hear_reply(), (3, Ok(Reply::Done)));
        caller.ask(4, Request::Status);
        assert_eq!(caller.hear_reply(), (4, Ok(Reply::Done)));
        assert_eq!(
            session.requests(),
            [
                (Request::Status, Origin::Cli),
                (Request::Attach, Origin::Widget(1)),
                (Request::Attach, Origin::Widget(1)),
                (Request::Status, Origin::Widget(1)),
            ]
        );
        let [outbox] = session.watchers().try_into().ok().unwrap();
        outbox.put_session(session_view());
        let view = Event::Session(Box::new(session_view()));
        assert_eq!(
            caller.hear(),
            Some((ServerMessage::Event(view), Vec::new()))
        );
        drop(caller);
        eventually(|| session.watchers().is_empty());
    }

    #[test]
    fn a_frame_waits_until_the_last_one_was_taken_but_a_reply_does_not() {
        let place = Place::new();
        let session = done();
        let _server = place.serve(session.clone());
        let caller = place.call();
        caller.ask(1, Request::Attach);
        assert_eq!(caller.hear_reply(), (1, Ok(Reply::Done)));
        let outbox = session.watchers().remove(0);
        let event = |seq| ServerMessage::Event(Event::Frame(frame(seq)));
        outbox.put_frame(frame(1), Arc::new(vec![1]));
        assert_eq!(caller.hear(), Some((event(1), vec![1])));
        outbox.put_frame(frame(2), Arc::new(vec![2]));
        outbox.put_frame(frame(3), Arc::new(vec![3]));
        caller.ask(2, Request::Status);
        assert_eq!(caller.hear_reply().0, 2);
        caller.say(&ClientMessage::FrameTaken { seq: 1 });
        assert_eq!(caller.hear(), Some((event(3), vec![3])));
    }

    #[test]
    fn the_end_of_a_session_reaches_the_widget_after_the_last_reply() {
        for told in EVERY_WAY_TO_END {
            let place = Place::new();
            let session = Held::default();
            let server = place.serve(session.clone());
            let caller = session.watched_from(&place);
            caller.ask(2, Request::FeedbackClear);
            caller.ask(3, Request::Close);
            let (clear, close) = (session.take(0), session.take(0));
            session.end(told);
            eventually(|| session.has_been_left());
            if !matches!(told, Told::ByTheOutbox) {
                eventually(|| Claim::take(&place.socket).unwrap().is_some());
                assert!(!place.socket.exists());
            }
            close.send(plain(Reply::Done)).unwrap();
            assert_eq!(caller.hear(), Some(reply_to(3)), "{told:?}");
            clear.send(plain(Reply::Done)).unwrap();
            assert_eq!(caller.hear(), Some(reply_to(2)), "{told:?}");
            assert_eq!(caller.hear(), Some(the_end()), "{told:?}");
            assert_eq!(caller.hear(), None, "{told:?}");
            server.stop().unwrap();
        }
    }

    #[test]
    fn a_ready_reply_goes_before_a_view_a_frame_and_the_end() {
        const ROUNDS: u64 = 20;
        for _ in 0..ROUNDS {
            let place = Place::new();
            let session = Held::default();
            let _server = place.serve(session.clone());
            let caller = session.watched_from(&place);
            let outbox = session.outbox();
            let reply_and_then = |id, speak: &dyn Fn(), expected| {
                caller.ask(id, Request::FeedbackClear);
                let answer = session.take(0);
                answer.send(plain(Reply::Done)).unwrap();
                speak();
                assert_eq!(caller.hear(), Some(reply_to(id)));
                assert_eq!(caller.hear(), Some(expected));
            };
            reply_and_then(2, &|| outbox.put_session(session_view()), the_view());
            let bytes = Arc::new(vec![1]);
            let show = || outbox.put_frame(frame(1), bytes.clone());
            reply_and_then(3, &show, the_frame(1, &bytes));
            reply_and_then(4, &|| session.end(Told::ByBoth), the_end());
            assert_eq!(caller.hear(), None);
        }
    }

    struct Hasty {
        held: Held,
        speak: fn(&Held),
    }

    impl Session for Hasty {
        fn submit(&self, request: Request, origin: Origin) -> Receiver<Result<Answer>> {
            const LONG_ENOUGH_TO_BE_OVERTAKEN: Duration = Duration::from_millis(100);
            let is_attach = request == Request::Attach;
            let answered = self.held.submit(request, origin);
            self.held.take(0).send(plain(Reply::Done)).unwrap();
            if !is_attach {
                (self.speak)(&self.held);
                thread::sleep(LONG_ENOUGH_TO_BE_OVERTAKEN);
            }
            answered
        }

        fn attach(&self, outbox: Arc<Outbox>) -> u64 {
            self.held.attach(outbox)
        }

        fn detach(&self, watcher: u64) {
            self.held.detach(watcher);
        }

        fn ended(&self) -> Option<String> {
            self.held.ended()
        }
    }

    #[test]
    fn a_reply_that_is_ready_before_its_request_is_handed_over_goes_first_too() {
        let cases: [(fn(&Held), Heard); 3] = [
            (|held| held.outbox().put_session(session_view()), the_view()),
            (
                |held| held.outbox().put_frame(frame(1), Arc::new(vec![1])),
                the_frame(1, &[1]),
            ),
            (|held| held.end(Told::ByBoth), the_end()),
        ];
        for (speak, expected) in cases {
            let place = Place::new();
            let held = Held::default();
            let _server = place.serve(Hasty { held, speak });
            let caller = place.call();
            caller.ask(1, Request::Attach);
            assert_eq!(caller.hear(), Some(reply_to(1)));
            caller.ask(2, Request::FeedbackClear);
            assert_eq!(caller.hear(), Some(reply_to(2)));
            assert_eq!(caller.hear(), Some(expected));
        }
    }

    #[test]
    fn all_that_waits_goes_out_in_order_when_the_connection_closes() {
        for told in EVERY_WAY_TO_END {
            let session = Held::default();
            let outbox = Outbox::new();
            session.attach(outbox.clone());
            let (due, dues) = mpsc::channel();
            due.send(Due::Events(outbox.clone())).unwrap();
            let (answer, answered) = mpsc::channel();
            answer.send(plain(Reply::Done)).unwrap();
            due.send(Due::Reply {
                id: 1,
                may_have_changed: true,
                answered,
            })
            .unwrap();
            drop(due);
            outbox.put_frame(frame(1), Arc::new(vec![1]));
            outbox.put_session(session_view());
            session.end(told);

            let (stream, other_end) = UnixStream::pair().unwrap();
            let peer = Peer::new(Arc::new(session), Arc::new(stream), Arc::default());
            peer.write(dues).unwrap();
            drop(peer);
            let caller = Caller { stream: other_end };
            for expected in [Some(reply_to(1)), Some(the_view()), Some(the_end()), None] {
                assert_eq!(caller.hear(), expected, "{told:?}");
            }
        }
    }

    #[test]
    fn the_end_waits_no_longer_than_its_limit_for_an_answer() {
        let ending = EVERY_WAY_TO_END.map(|told| {
            let place = Place::new();
            let session = Held::default();
            let server = place.serve(session.clone());
            let caller = session.watched_from(&place);
            caller.ask(2, Request::Status);
            let never_answered = session.take(0);
            let asked = Instant::now();
            session.end(told);
            (told, place, server, caller, never_answered, asked)
        });
        for (told, _place, server, caller, _never_answered, asked) in ending {
            assert_eq!(caller.hear(), Some(the_end()), "{told:?}");
            assert!(asked.elapsed() >= LAST_REPLIES_LIMIT, "{told:?}");
            assert_eq!(caller.hear(), None, "{told:?}");
            server.stop().unwrap();
        }
    }

    fn stop_while_a_client_reads_only_every(pause: Option<Duration>) -> Duration {
        let place = Place::new();
        let session = done();
        let server = place.serve(session.clone());
        let caller = place.call();
        caller.ask(1, Request::Attach);
        assert_eq!(caller.hear_reply(), (1, Ok(Reply::Done)));
        let far_more_than_is_read = Arc::new(vec![0; 16 * 1024 * 1024]);
        session.watchers()[0].put_frame(frame(1), far_more_than_is_read);
        wait_for(&caller.stream, libc::POLLIN, Instant::now() + LONG).unwrap();
        session.end("closed");
        let is_stopped = AtomicBool::new(false);
        thread::scope(|scope| {
            scope.spawn(|| {
                let mut stream = &caller.stream;
                while let Some(pause) = pause
                    && !is_stopped.load(Ordering::Acquire)
                {
                    let _ = stream.read(&mut [0; 4096]);
                    thread::sleep(pause);
                }
            });
            let asked = Instant::now();
            server.stop().unwrap();
            is_stopped.store(true, Ordering::Release);
            asked.elapsed()
        })
    }

    #[test]
    fn a_client_that_reads_nothing_or_too_slowly_cannot_hold_the_stop() {
        const FAR_LONGER_THAN_A_STOP: Duration = Duration::from_secs(120);
        thread::scope(|scope| {
            for pause in [None, Some(Duration::from_millis(500))] {
                scope.spawn(move || {
                    let taken = stop_while_a_client_reads_only_every(pause);
                    assert!(taken < FAR_LONGER_THAN_A_STOP, "{pause:?}: {taken:?}");
                });
            }
        });
    }
}
