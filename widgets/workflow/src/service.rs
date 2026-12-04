//! A private, same-user endpoint for the repository's existing runner. Socket
//! delivery is not acceptance: only the runner's durable command receipt is.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::adapters::fs;
use crate::command::{CommandError, CommandErrorCode, CommandReceipt, CommandRequest};
use crate::runner::{Channel, View};

pub const PROTOCOL_VERSION: u32 = 1;
// The command's own limit excludes this small protocol envelope.
pub const MAX_REQUEST_BYTES: usize = crate::command::MAX_COMMAND_BYTES + 4096;
pub const MAX_RESPONSE_BYTES: usize = 96 * 1024 * 1024;
const MAX_CONNECTIONS: usize = 8;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
pub const COMMAND_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "method", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Status {
        protocol_version: u32,
    },
    Submit {
        protocol_version: u32,
        command: Box<CommandRequest>,
    },
    Receipt {
        protocol_version: u32,
        request_id: String,
    },
}

impl Request {
    pub fn version(&self) -> u32 {
        match self {
            Self::Status { protocol_version }
            | Self::Submit {
                protocol_version, ..
            }
            | Self::Receipt {
                protocol_version, ..
            } => *protocol_version,
        }
    }

    pub fn mutates(&self) -> bool {
        matches!(self, Self::Submit { .. })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Response {
    pub protocol_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<View>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt: Option<CommandReceipt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<CommandError>,
}

impl Response {
    fn empty() -> Self {
        Self {
            protocol_version: PROTOCOL_VERSION,
            view: None,
            receipt: None,
            error: None,
        }
    }

    fn error(error: CommandError) -> Self {
        Self {
            error: Some(error),
            ..Self::empty()
        }
    }
}

/// The canonical repository is the discovery key, not a transient pane ID.
/// Keep the Unix socket below macOS's 104-byte sockaddr_un limit as well.
pub fn socket_path(repository: &Path) -> Result<PathBuf, String> {
    if !repository.is_absolute() {
        return Err("リポジトリには絶対パスが必要です".into());
    }
    // Finder-launched apps and shells may have different TMPDIR values. The
    // endpoint must remain discoverable across those process environments.
    let base = PathBuf::from("/tmp")
        .canonicalize()
        .map_err(|error| format!("通信先を確認できません: {error}"))?;
    // SAFETY: geteuid has no arguments and accesses no caller memory.
    let name = format!("noa-workflow-{}", unsafe { libc::geteuid() });
    let directory = base.join(name);
    private_directory(&directory)?;
    let key = fs::hash(repository.as_os_str().as_encoded_bytes());
    let socket = directory.join(format!("{}.sock", &key[..24]));
    if socket.as_os_str().as_encoded_bytes().len() > 103 {
        return Err("通信先のパスが長すぎます".into());
    }
    Ok(socket)
}

fn private_directory(path: &Path) -> Result<File, String> {
    fs::plain_dirs(path)?;
    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .map_err(|error| format!("通信先のディレクトリを開けません: {error}"))?;
    let metadata = directory.metadata().map_err(|error| error.to_string())?;
    // Do not chmod an existing shared directory supplied by a caller.
    // SAFETY: geteuid has no arguments and accesses no caller memory.
    if metadata.uid() != unsafe { libc::geteuid() } || metadata.mode() & 0o077 != 0 {
        return Err(
            "通信先はこのユーザーだけが利用できるディレクトリである必要があります（0700）".into(),
        );
    }
    Ok(directory)
}

pub(crate) fn same_user(stream: &UnixStream) -> bool {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: zero is a valid initialization for the plain credential struct.
        let mut credentials: libc::ucred = unsafe { std::mem::zeroed() };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: the live socket and correctly sized output buffer are retained.
        unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut credentials as *mut libc::ucred).cast(),
                &mut len,
            ) == 0
                && len as usize == std::mem::size_of::<libc::ucred>()
                && credentials.uid == libc::geteuid()
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let mut uid = 0;
        let mut gid = 0;
        // SAFETY: getpeereid initializes the uid/gid of this connected socket.
        unsafe {
            libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) == 0 && uid == libc::geteuid()
        }
    }
}

/// UnixStream::connect has no timeout and a full listen backlog can block it.
/// Use a nonblocking descriptor so even discovery has an absolute deadline.
pub(crate) fn connect_bounded(path: &Path, timeout: Duration) -> std::io::Result<UnixStream> {
    let bytes = path.as_os_str().as_encoded_bytes();
    // SAFETY: zero initializes the C socket-address structure.
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    if bytes.len() >= address.sun_path.len() || bytes.contains(&0) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid Unix socket path",
        ));
    }
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (target, source) in address.sun_path.iter_mut().zip(bytes) {
        *target = *source as libc::c_char;
    }
    let len =
        (std::mem::offset_of!(libc::sockaddr_un, sun_path) + bytes.len() + 1) as libc::socklen_t;
    #[cfg(target_os = "macos")]
    {
        address.sun_len = len as u8;
    }
    // SAFETY: socket returns a new descriptor, with no borrowed memory.
    let descriptor = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
    if descriptor < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: the descriptor was just created and has exactly one owner.
    let descriptor = unsafe { OwnedFd::from_raw_fd(descriptor) };
    let stream = UnixStream::from(descriptor);
    stream.set_nonblocking(true)?;
    // SAFETY: set close-on-exec on this retained owned descriptor.
    if unsafe { libc::fcntl(stream.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let deadline = Instant::now() + timeout;
    loop {
        if Instant::now() >= deadline {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        // SAFETY: address is initialized and len describes its populated fields.
        if unsafe {
            libc::connect(
                stream.as_raw_fd(),
                (&address as *const libc::sockaddr_un).cast(),
                len,
            )
        } == 0
        {
            return Ok(stream);
        }
        let error = std::io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::EISCONN) => return Ok(stream),
            Some(libc::EINTR) => continue,
            // A Unix listen backlog that is full reports EAGAIN on Linux;
            // that attempt was not queued, so connect itself must be retried.
            Some(libc::EAGAIN) => {
                std::thread::sleep(
                    Duration::from_millis(10)
                        .min(deadline.saturating_duration_since(Instant::now())),
                );
            }
            Some(libc::EINPROGRESS) | Some(libc::EALREADY) => {
                let mut descriptor = libc::pollfd {
                    fd: stream.as_raw_fd(),
                    events: libc::POLLOUT,
                    revents: 0,
                };
                let remaining = deadline
                    .saturating_duration_since(Instant::now())
                    .as_millis();
                // SAFETY: poll receives one live descriptor and a bounded timeout.
                let ready = unsafe {
                    libc::poll(
                        &mut descriptor,
                        1,
                        remaining.clamp(1, libc::c_int::MAX as u128) as libc::c_int,
                    )
                };
                if ready < 0 {
                    let error = std::io::Error::last_os_error();
                    if error.kind() != std::io::ErrorKind::Interrupted {
                        return Err(error);
                    }
                } else if ready > 0 {
                    if let Some(error) = stream.take_error()? {
                        return Err(error);
                    }
                    return Ok(stream);
                }
            }
            _ => return Err(error),
        }
    }
}

/// Read through EOF with a deadline for the whole message. A peer that slowly
/// drips bytes cannot reserve a connection worker indefinitely.
pub(crate) fn read_bounded(
    stream: &mut UnixStream,
    timeout: Duration,
    limit: usize,
) -> std::io::Result<Vec<u8>> {
    let deadline = Instant::now() + timeout;
    let mut bytes = Vec::new();
    let mut buffer = [0_u8; 8192];
    loop {
        if Instant::now() >= deadline {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        // Reading nonblocking avoids resetting socket options after a peer has
        // closed, which macOS may reject even with buffered data still readable.
        // SAFETY: the descriptor and writable buffer remain live for recv.
        let received = unsafe {
            libc::recv(
                stream.as_raw_fd(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                libc::MSG_DONTWAIT,
            )
        };
        if received >= 0 {
            let count = received as usize;
            if count == 0 {
                return Ok(bytes);
            }
            if bytes.len().saturating_add(count) > limit {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "message exceeds the transport limit",
                ));
            }
            bytes.extend_from_slice(&buffer[..count]);
            continue;
        }
        let error = std::io::Error::last_os_error();
        if error.kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        if error.kind() != std::io::ErrorKind::WouldBlock {
            return Err(error);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        let timeout_ms = remaining.as_millis().clamp(1, libc::c_int::MAX as u128) as libc::c_int;
        let mut descriptor = libc::pollfd {
            fd: stream.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: poll receives one retained descriptor and a nonnegative timeout.
        if unsafe { libc::poll(&mut descriptor, 1, timeout_ms) } < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() != std::io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }
}

pub(crate) fn write_bounded(
    stream: &mut UnixStream,
    bytes: &[u8],
    timeout: Duration,
) -> std::io::Result<()> {
    stream.set_nonblocking(true)?;
    let deadline = Instant::now() + timeout;
    let mut remaining = bytes;
    while !remaining.is_empty() {
        if Instant::now() >= deadline {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        match stream.write(remaining) {
            Ok(0) => return Err(std::io::ErrorKind::WriteZero.into()),
            Ok(count) => remaining = &remaining[count..],
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                let millis = deadline
                    .saturating_duration_since(Instant::now())
                    .as_millis();
                let mut descriptor = libc::pollfd {
                    fd: stream.as_raw_fd(),
                    events: libc::POLLOUT,
                    revents: 0,
                };
                // SAFETY: poll receives one retained descriptor and a bounded timeout.
                if unsafe {
                    libc::poll(
                        &mut descriptor,
                        1,
                        millis.clamp(1, libc::c_int::MAX as u128) as libc::c_int,
                    )
                } < 0
                {
                    let error = std::io::Error::last_os_error();
                    if error.kind() != std::io::ErrorKind::Interrupted {
                        return Err(error);
                    }
                }
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn dispatch(channel: &Channel, request: Request) -> Response {
    if request.version() != PROTOCOL_VERSION {
        return Response::error(CommandError::new(
            CommandErrorCode::InvalidRequest,
            "Workflow制御サービスのプロトコル版が異なります。同じ版のアプリに再接続してください",
        ));
    }
    match request {
        Request::Status { .. } => match channel.snapshot() {
            Some(view) => Response {
                view: Some(view),
                ..Response::empty()
            },
            None => Response::error(CommandError::new(
                CommandErrorCode::Unavailable,
                "Workflowの状態をまだ取得できません",
            )),
        },
        Request::Receipt { request_id, .. } => {
            if !crate::model::valid_id(&request_id) {
                return Response::error(CommandError::new(
                    CommandErrorCode::InvalidRequest,
                    "要求IDの形式が不正です",
                ));
            }
            Response {
                receipt: channel.receipt(&request_id),
                ..Response::empty()
            }
        }
        Request::Submit { command, .. } => {
            let request_id = command.request_id.clone();
            let receiver = match channel.submit(*command) {
                Ok(receiver) => receiver,
                Err(message) => {
                    return Response::error(CommandError::new(
                        CommandErrorCode::Unavailable,
                        message,
                    ));
                }
            };
            match receiver.recv_timeout(COMMAND_TIMEOUT) {
                Ok(Ok(receipt)) => Response {
                    receipt: Some(receipt),
                    ..Response::empty()
                },
                Ok(Err(error)) => Response::error(error),
                Err(_) => Response::error(CommandError {
                    code: CommandErrorCode::OutcomeUnknown,
                    message: format!(
                        "操作の結果を確認できません。再送せず要求ID {request_id} のreceiptを照会してください"
                    ),
                    receipt: channel.receipt(&request_id).map(Box::new),
                }),
            }
        }
    }
}

fn connection(channel: Channel, mut stream: UnixStream) {
    if !same_user(&stream) {
        return;
    }
    // A complete request remains readable after its peer closes. Do not
    // change socket options before draining it: macOS may reject those
    // changes for a closed peer. Both bounded helpers handle nonblocking I/O.
    let bytes = match read_bounded(&mut stream, REQUEST_TIMEOUT, MAX_REQUEST_BYTES) {
        Ok(bytes) => bytes,
        Err(_) => return,
    };
    let response = match serde_json::from_slice::<Request>(&bytes) {
        Ok(request) => dispatch(&channel, request),
        Err(_) => Response::error(CommandError::new(
            CommandErrorCode::InvalidRequest,
            "Workflow制御要求のJSON形式が不正です",
        )),
    };
    let bytes = match serde_json::to_vec(&response) {
        Ok(bytes) if bytes.len() <= MAX_RESPONSE_BYTES => bytes,
        _ => match serde_json::to_vec(&Response::error(CommandError::new(
            CommandErrorCode::Unavailable,
            "Workflowの応答が通信上限を超えています",
        ))) {
            Ok(bytes) => bytes,
            Err(_) => return,
        },
    };
    // A lost response never cancels or repeats the durable operation.
    let _ = write_bounded(&mut stream, &bytes, Duration::from_secs(5));
}

struct SocketGuard {
    directory: File,
    name: std::ffi::CString,
    device: u64,
    inode: u64,
}

impl Drop for SocketGuard {
    fn drop(&mut self) {
        // SAFETY: zero initializes a plain stat buffer, and fstatat receives
        // one leaf under the directory descriptor retained since binding.
        let mut metadata: libc::stat = unsafe { std::mem::zeroed() };
        let found = unsafe {
            libc::fstatat(
                self.directory.as_raw_fd(),
                self.name.as_ptr(),
                &mut metadata,
                libc::AT_SYMLINK_NOFOLLOW,
            )
        } == 0;
        if found
            && metadata.st_dev as u128 == u128::from(self.device)
            && metadata.st_ino as u128 == u128::from(self.inode)
            && metadata.st_mode & libc::S_IFMT == libc::S_IFSOCK
        {
            // SAFETY: remove only the inode this endpoint created, never a
            // replacement file, symlink, or a newer service's socket.
            unsafe {
                libc::unlinkat(self.directory.as_raw_fd(), self.name.as_ptr(), 0);
            }
        }
    }
}

/// The holder controls the endpoint's lifetime, not the runner's. Dropping a
/// remote client therefore cannot shut down a GUI- or CLI-owned controller.
pub struct Server {
    socket: PathBuf,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Server {
    pub fn start(channel: Channel) -> Result<Self, String> {
        let view = channel.snapshot().ok_or("Workflowの初期状態がありません")?;
        Self::start_at(channel, socket_path(&view.repository)?)
    }

    /// Explicit endpoints support isolated processes and integration tests.
    pub fn start_at(channel: Channel, socket: PathBuf) -> Result<Self, String> {
        if !channel.snapshot().is_some_and(|view| view.can_control) {
            return Err("別の実行サービスが所有しているため制御口を公開できません".into());
        }
        if !socket.is_absolute() || socket.as_os_str().as_encoded_bytes().len() > 103 {
            return Err("通信先には103バイト以内の絶対パスが必要です".into());
        }
        let parent = socket.parent().ok_or("通信先の親がありません")?;
        let directory = private_directory(parent)?;
        let lease = fs::Lease::acquire(&socket.with_extension("lock"))?;
        match std::fs::symlink_metadata(&socket) {
            Ok(metadata) => {
                // SAFETY: geteuid has no arguments and accesses no caller memory.
                if !metadata.file_type().is_socket() || metadata.uid() != unsafe { libc::geteuid() }
                {
                    return Err("通信先がこのユーザーのソケットではないため置き換えません".into());
                }
                match connect_bounded(&socket, REQUEST_TIMEOUT) {
                    Ok(_) => return Err("既存のWorkflow制御口が応答しています".into()),
                    Err(error)
                        if matches!(
                            error.kind(),
                            std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::NotFound
                        ) => {}
                    Err(error) => return Err(format!("既存の通信先を確認できません: {error}")),
                }
                std::fs::remove_file(&socket).map_err(|error| error.to_string())?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.to_string()),
        }
        let listener = UnixListener::bind(&socket).map_err(|error| error.to_string())?;
        let metadata = std::fs::symlink_metadata(&socket).map_err(|error| error.to_string())?;
        let name = std::ffi::CString::new(
            socket
                .file_name()
                .ok_or("通信先の名前がありません")?
                .as_encoded_bytes(),
        )
        .map_err(|error| error.to_string())?;
        let guard = SocketGuard {
            directory,
            name,
            device: metadata.dev(),
            inode: metadata.ino(),
        };
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))
            .map_err(|error| error.to_string())?;
        listener
            .set_nonblocking(true)
            .map_err(|error| error.to_string())?;
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("workflow-service".into())
            .spawn(move || {
                let _lease = lease;
                let _guard = guard;
                let mut connections: Vec<std::thread::JoinHandle<()>> = Vec::new();
                while !stopped.load(Ordering::Acquire) {
                    let mut index = 0;
                    while index < connections.len() {
                        if connections[index].is_finished() {
                            let _ = connections.swap_remove(index).join();
                        } else {
                            index += 1;
                        }
                    }
                    match listener.accept() {
                        Ok((stream, _)) if connections.len() < MAX_CONNECTIONS => {
                            let channel = channel.clone();
                            if let Ok(thread) = std::thread::Builder::new()
                                .name("workflow-connection".into())
                                .spawn(move || connection(channel, stream))
                            {
                                connections.push(thread);
                            }
                        }
                        Ok(_) => {}
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(20));
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                        Err(_) => break,
                    }
                }
                drop(listener);
                for thread in connections {
                    let _ = thread.join();
                }
            })
            .map_err(|error| format!("Workflow制御口を開始できません: {error}"))?;
        Ok(Self {
            socket,
            stop,
            thread: Some(thread),
        })
    }

    pub fn socket(&self) -> &Path {
        &self.socket
    }

    pub fn stop(mut self) -> Result<(), String> {
        self.shutdown()
    }

    fn shutdown(&mut self) -> Result<(), String> {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            thread
                .join()
                .map_err(|_| "Workflow制御口が予期せず終了しました".to_owned())?;
        }
        Ok(())
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_complete_request_is_committed_after_its_peer_has_closed() {
        use crate::adapters::git;
        use crate::command::{COMMAND_SCHEMA_VERSION, CommandStatus};
        use crate::runner::Intent;

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let repository = root.join("repo");
        std::fs::create_dir(&repository).unwrap();
        git::command(&repository, &["init", "-q"]).unwrap();
        git::command(
            &repository,
            &[
                "-c",
                "user.name=Workflow Service Test",
                "-c",
                "user.email=workflow-service@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--allow-empty",
                "-qm",
                "fixture",
            ],
        )
        .unwrap();
        let channel = Channel::open_in(repository, root.join("state"), || {}).unwrap();
        let before = channel.snapshot().unwrap();
        let mut definition = before.definition;
        definition.name = "Accepted before reply delivery".into();
        let request = Request::Submit {
            protocol_version: PROTOCOL_VERSION,
            command: Box::new(CommandRequest {
                schema_version: COMMAND_SCHEMA_VERSION,
                request_id: "closed-peer-save".into(),
                expected_version: before.version,
                expected_run_id: None,
                expected_planning_id: None,
                intent: Intent::Save {
                    definition,
                    expected_version: before.version,
                },
            }),
        };
        let (mut client, server) = UnixStream::pair().unwrap();
        // macOS accepted sockets may inherit the nonblocking listener mode.
        server.set_nonblocking(true).unwrap();
        client
            .write_all(&serde_json::to_vec(&request).unwrap())
            .unwrap();
        client.shutdown(std::net::Shutdown::Write).unwrap();
        drop(client);

        // Force the full-close case before handling starts, rather than rely
        // on a race between the listener and a client's lost acknowledgement.
        connection(channel.clone(), server);
        let receipt = channel.receipt("closed-peer-save").unwrap();
        assert_eq!(receipt.status, CommandStatus::Completed);
        assert_eq!(
            channel.snapshot().unwrap().definition.name,
            "Accepted before reply delivery"
        );
        channel.finish_autonomous().unwrap();
    }

    #[test]
    fn split_and_closed_requests_are_read_until_eof() {
        let (mut client, mut server) = UnixStream::pair().unwrap();
        let producer = std::thread::spawn(move || {
            client.write_all(b"first").unwrap();
            std::thread::sleep(Duration::from_millis(15));
            client.write_all(b"second").unwrap();
        });
        assert_eq!(
            read_bounded(&mut server, Duration::from_secs(1), 32).unwrap(),
            b"firstsecond"
        );
        producer.join().unwrap();
    }

    #[test]
    fn slow_drip_does_not_extend_a_request_deadline() {
        let (mut client, mut server) = UnixStream::pair().unwrap();
        let producer = std::thread::spawn(move || {
            for _ in 0..20 {
                if client.write_all(b"x").is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        let error = read_bounded(&mut server, Duration::from_millis(100), 32).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
        drop(server);
        producer.join().unwrap();
    }

    #[test]
    fn oversized_request_is_refused_without_waiting_for_eof() {
        let (mut client, mut server) = UnixStream::pair().unwrap();
        client.write_all(b"too long").unwrap();
        assert_eq!(
            read_bounded(&mut server, Duration::from_secs(1), 3)
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn private_endpoint_directory_never_follows_a_symlink_or_chmods_shared_paths() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let shared = root.join("shared");
        std::fs::create_dir(&shared).unwrap();
        std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(private_directory(&shared).is_err());
        assert_eq!(std::fs::metadata(&shared).unwrap().mode() & 0o777, 0o755);
        let link = root.join("link");
        std::os::unix::fs::symlink(&shared, &link).unwrap();
        assert!(private_directory(&link).is_err());
    }

    #[test]
    fn socket_guard_does_not_remove_a_replacement_file() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let socket = root.join("s");
        let listener = UnixListener::bind(&socket).unwrap();
        let metadata = std::fs::symlink_metadata(&socket).unwrap();
        let guard = SocketGuard {
            directory: File::open(&root).unwrap(),
            name: std::ffi::CString::new("s").unwrap(),
            device: metadata.dev(),
            inode: metadata.ino(),
        };
        std::fs::remove_file(&socket).unwrap();
        std::fs::write(&socket, b"keep").unwrap();
        drop(listener);
        drop(guard);
        assert_eq!(std::fs::read(&socket).unwrap(), b"keep");
    }
}
