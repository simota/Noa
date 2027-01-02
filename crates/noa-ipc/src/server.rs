//! The JSON-RPC-over-WebSocket server (spec §L2 "Transport & Handshake",
//! sync tungstenite + thread-per-connection + crossbeam, no async runtime —
//! NFR-3).

use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::net::{IpAddr, Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::Value;
use tungstenite::Message;
use tungstenite::handshake::server::{Request, Response};
use tungstenite::protocol::frame::coding::CloseCode;
use tungstenite::protocol::{CloseFrame, WebSocketConfig};

/// Connections over [`ServerConfig::max_connections`] that may be refused at
/// once with a close frame rather than dropped unanswered. Each refusal is
/// bounded by the handshake timeout; past this many, excess accepts are
/// dropped as before, so a flood still costs a bounded number of threads.
const MAX_REFUSING_CONNECTIONS: usize = 4;

/// Close reason sent with code 1013 (Try Again Later) to a connection
/// refused at [`ServerConfig::max_connections`].
pub const TOO_MANY_CONNECTIONS_REASON: &str = "too many connections";

/// Close reason sent with code 1009 (Message Too Big) when a control frame
/// or message is over [`MAX_WS_FRAME_SIZE`]/[`MAX_WS_MESSAGE_SIZE`].
pub const MESSAGE_TOO_BIG_REASON: &str = "message too big";

/// How long [`close_and_drain`] keeps reading.
const CLOSE_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

/// Most pane ids one `noa.subscribe` may filter on. Each id is kept per
/// subscription and scanned on every broadcast while the connection map is
/// locked; far more than any window holds, far less than a 1 MiB message.
const MAX_SUBSCRIBE_PANE_IDS: usize = 1024;

/// Per-remote-source-IP cap on concurrent connections, a subset of the global
/// [`ServerConfig::max_connections`] budget (LAN-exposure hardening). On a
/// non-loopback (`server-bind = 0.0.0.0`) server, a single remote host —
/// authenticated or not — otherwise races the whole pool to exhaustion by
/// opening connections faster than the hello deadline reclaims them, denying every
/// other client. Capping per source IP keeps one host from monopolizing the
/// pool while still admitting one fully populated nine-pane Client Mode tab:
/// every attached pane holds control + raw sockets and briefly opens a third
/// read socket for scrollback backfill.
///
/// Loopback peers are deliberately exempt (see the accept loop): there every
/// local client shares `127.0.0.1`, so a per-IP cap couldn't tell a hostile
/// local script from a legitimate one and would only shrink the usable pool
/// for the default loopback-only deployment.
const MAX_REMOTE_PANES_PER_CLIENT_TAB: usize = 9;
const PEAK_CONNECTIONS_PER_REMOTE_PANE: usize = 3;
const MAX_CONNECTIONS_PER_REMOTE_IP: usize =
    MAX_REMOTE_PANES_PER_CLIENT_TAB * PEAK_CONNECTIONS_PER_REMOTE_PANE;

/// Bounds on a single incoming WebSocket frame/message (F-3 / DoS bound),
/// well above the largest legitimate request (`noa.sendText`'s text isn't
/// otherwise capped, but a well-behaved client's paste-sized input is far
/// under this) and far below tungstenite's 64 MiB/16 MiB defaults.
const MAX_WS_MESSAGE_SIZE: usize = 1024 * 1024;
pub(crate) const MAX_WS_FRAME_SIZE: usize = 256 * 1024;
const MAX_WS_WRITE_BUFFER_SIZE: usize = crate::attach::ATTACH_OUTPUT_CAPACITY_BYTES;
/// Leaves room for tungstenite's frame header inside its 1 MiB write buffer.
const MAX_WS_TEXT_PAYLOAD_SIZE: usize = MAX_WS_WRITE_BUFFER_SIZE - 1024;

/// Per-read/write idle bound during the WS handshake — the ceiling any one
/// `DeadlineStream` read/write call is ever given, even when more of the
/// absolute handshake deadline (R-2) remains.
const HANDSHAKE_IO_TIMEOUT: Duration = Duration::from_secs(5);

/// Write timeout applied to the raw `TcpStream` for the entire lifetime of a
/// connection *after* the WS handshake completes (R-4): without this, a
/// subscriber that stops reading while the server keeps pushing
/// notifications blocks this thread's `ws.send` forever once the kernel's
/// TCP send buffer fills — the thread never reaches its shutdown-flag poll
/// again, and its connection slot + broadcaster registration leak for the
/// life of the process.
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);

const SHUTDOWN_GRACE: Duration = Duration::from_secs(1);

const CONTROL_READ_POLL: Duration = Duration::from_millis(50);

/// Stable close reason for attach authentication/protocol failures. The raw
/// channel never carries JSON-RPC frames, so the noa error code is surfaced in
/// a policy-violation close frame instead.
pub const ATTACH_HANDSHAKE_CLOSE_REASON: &str = "-32008 attach handshake failure";

pub const ATTACH_TAKEN_OVER_CLOSE_REASON: &str = "attach taken over by another client";

pub const ATTACH_ACKNOWLEDGEMENT_CLOSE_REASON: &str = "invalid attach acknowledgement";

const ATTACH_PATH: &str = "/attach";
const ATTACH_READ_POLL: Duration = Duration::from_millis(1);
const ATTACH_INPUT_RETRY: Duration = Duration::from_millis(5);
/// Bound one output-drain turn so a continuously refilled PTY queue cannot
/// starve client input waiting on the same WebSocket.
const ATTACH_OUTPUT_BYTES_PER_POLL: usize = 64 * 1024;
const ATTACH_FULL_SOCKET_POLL: Duration = Duration::from_millis(50);

fn connection_ws_config() -> WebSocketConfig {
    #[allow(deprecated)]
    WebSocketConfig {
        max_send_queue: None,
        write_buffer_size: 128 * 1024,
        // Bounds both control and raw connections. Raw output also passes
        // through the exact byte-counted 1 MiB queue in `attach`.
        max_write_buffer_size: MAX_WS_WRITE_BUFFER_SIZE,
        max_message_size: Some(MAX_WS_MESSAGE_SIZE),
        max_frame_size: Some(MAX_WS_FRAME_SIZE),
        accept_unmasked_frames: false,
    }
}

use crate::attach::{
    ATTACH_BINARY_CHUNK_BYTES, AttachLease, AttachOutputReceiver, AttachRegistry,
    AttachTryRecvError, LeaseIdentity, ReserveError, acknowledged_output_channel, output_channel,
};
use crate::auth::{Scope, ScopeSet, constant_time_eq};
use crate::backend::{AttachSeed, IpcBackend, PaneRef, Reseed, SpawnTarget};
use crate::error::{ErrorCode, IpcError};
use crate::files::{CAPABILITY_HOST_FILES_V1, HostFiles};
use crate::history::{CAPABILITY_STYLED_HISTORY_V1, HistoryPosition};
use crate::layout::{
    ApplyLayoutParams, CAPABILITY_REMOTE_WINDOWS_V1, LayoutParams, WindowsListResult,
};
use crate::protocol::*;
use crate::push::{
    AddSubscriptionError, Broadcaster, EventMask, PushQueue, QueuedNotification,
    SubscriptionUpdate, UpdateSubscriptionError,
};
use crate::timeline::{MAX_POST_PARAMS_BYTES, TimelineCall, TimelineError};

/// Server startup configuration (spec §L2 "Config キー").
pub struct ServerConfig {
    /// `0` binds an OS-assigned ephemeral port (tests use this; production
    /// uses config `server-port`, default `61771`).
    pub port: u16,
    /// Interface address to bind (v2 LAN opt-in). Production uses config
    /// `server-bind`, default [`ServerConfig::DEFAULT_BIND_ADDR`] (loopback
    /// only, matching the locked v1 spec's FR-2). Token auth (FR-3) applies
    /// unconditionally regardless of bind address.
    pub bind_addr: std::net::IpAddr,
    pub token: String,
    pub allowed_scopes: ScopeSet,
    /// How long an accepted, WS-handshaked connection may go without
    /// completing `noa.hello` before it's closed and its slot reclaimed
    /// (R-1). Defaults to [`ServerConfig::DEFAULT_HELLO_DEADLINE`]; tests
    /// shorten this to make the deadline observable without a real wait.
    pub hello_deadline: Duration,
    /// Absolute wall-clock bound on completing the WS handshake itself
    /// (R-2): a slowloris that keeps feeding the raw TCP stream a few bytes
    /// every `HANDSHAKE_IO_TIMEOUT` would otherwise stall
    /// `accept_hdr_with_config` indefinitely, since a per-read idle timeout
    /// alone never expires as long as *some* byte arrives before each read
    /// times out. Defaults to [`ServerConfig::DEFAULT_HANDSHAKE_TIMEOUT`];
    /// tests shorten this to make the deadline observable without a real
    /// wait.
    pub handshake_timeout: Duration,
    /// Counts control and raw attach connections together (F-3 / DoS bound).
    pub max_connections: usize,
}

impl ServerConfig {
    pub const DEFAULT_MAX_CONNECTIONS: usize = 32;
    pub const DEFAULT_HELLO_DEADLINE: Duration = Duration::from_secs(10);
    pub const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
    pub const DEFAULT_BIND_ADDR: std::net::IpAddr =
        std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);
}

/// A handle to a running server. Dropping it stops the accept loop and
/// closes the listener.
pub struct ServerHandle {
    port: u16,
    bind_addr: std::net::IpAddr,
    shutdown: Arc<AtomicBool>,
    broadcaster: Broadcaster,
    connection_count: Arc<AtomicUsize>,
    control_connections: Arc<ControlConnections>,
    accept_thread: Option<JoinHandle<()>>,
    /// Shared with the accept thread. The handle keeps its own reference so
    /// the listener fd is guaranteed still open whenever
    /// [`ServerHandle::stop_accept_thread`] needs to force-close it — the fd
    /// can't have been dropped (and its number reused) while this `Arc` is
    /// alive.
    listener: Arc<TcpListener>,
}

impl ServerHandle {
    /// Bound on how long a shutdown waits for the accept thread to observe
    /// the flag and exit before detaching it with a warning.
    const JOIN_TIMEOUT: Duration = Duration::from_secs(2);

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn bind_addr(&self) -> std::net::IpAddr {
        self.bind_addr
    }

    pub fn broadcaster(&self) -> Broadcaster {
        self.broadcaster.clone()
    }

    /// Includes both control and raw attach WebSocket connections.
    pub fn active_connection_count(&self) -> usize {
        self.connection_count.load(Ordering::SeqCst)
    }

    pub fn control_connection_count(&self) -> usize {
        self.control_connections.0.lock().unwrap().len()
    }

    fn end_control_connections(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
        self.control_connections.stop_reading();
    }

    /// Stop the accept loop: set the shutdown flag, unblock the blocking
    /// `accept()` (wake connection, falling back to force-closing the
    /// listener socket), and join the thread with a bounded timeout.
    /// Returns whether the thread was actually reaped. Factored out of
    /// `Drop` so tests can drive the wake-failure path with an unreachable
    /// `wake_addr`.
    fn stop_accept_thread(&mut self, wake_addr: std::net::SocketAddr) -> bool {
        self.end_control_connections();
        let Some(handle) = self.accept_thread.take() else {
            return true;
        };
        // The accept thread sits in a *blocking* `accept()` (zero idle
        // wake-ups — it used to poll at 20ms forever); wake it with a
        // throwaway loopback connection so it can observe the shutdown
        // flag and exit.
        if let Err(err) = TcpStream::connect_timeout(&wake_addr, Duration::from_millis(250)) {
            // Wake connection failed (exhausted fd table, firewall filter,
            // half-torn-down network stack …). Force-close the listening
            // socket instead: on macOS a blocked `accept(2)` does NOT return
            // on `shutdown(2)` of a listening socket (that fails ENOTCONN),
            // but it does return `ECONNABORTED` once the socket itself is
            // deallocated — which `force_close_listener`'s dup2-to-/dev/null
            // achieves without ever double-closing a possibly-reused fd
            // number. Without this, the parked thread (and the port) leaked
            // for the life of the process.
            log::warn!(
                "noa-ipc: could not wake accept thread for shutdown ({err}); force-closing the listener"
            );
            force_close_listener(&self.listener);
        }
        // The accept loop rechecks the flag before handling any accepted
        // stream, so a wake connection is dropped unhandled; a force-closed
        // listener surfaces as an accept error, whose handler also rechecks
        // the flag. Either way the thread exits promptly — but bound the
        // wait anyway so a pathological stall can only cost `JOIN_TIMEOUT`,
        // never hang the caller (the main thread, on config-reload server
        // restarts).
        let deadline = Instant::now() + Self::JOIN_TIMEOUT;
        while !handle.is_finished() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        if !handle.is_finished() {
            log::warn!(
                "noa-ipc: accept thread did not stop within {:?}; detaching it",
                Self::JOIN_TIMEOUT
            );
            return false;
        }
        if let Err(err) = handle.join() {
            log::warn!("noa-ipc: accept thread panicked during shutdown: {err:?}");
            return false;
        }
        true
    }
}

/// Close the listening socket out from under a thread blocked in `accept()`
/// without freeing its fd *number*: `dup2` an fd for `/dev/null` over the
/// listener's fd. The kernel drops the socket's last reference (waking the
/// blocked `accept(2)` with `ECONNABORTED` — verified on macOS; `shutdown(2)`
/// on a listening socket fails `ENOTCONN` and wakes nothing), while the fd
/// number stays validly open on `/dev/null`, so the accept thread's eventual
/// `TcpListener` drop closes that harmless dup instead of racing a reused fd
/// (no double-close).
#[cfg(unix)]
fn force_close_listener(listener: &TcpListener) {
    use std::os::fd::AsRawFd;
    // Linux is the mirror image of macOS: the blocked `accept(2)` holds its
    // own file reference, so the dup2 below never wakes it, but `shutdown(2)`
    // on a listening socket does (accept returns `EINVAL`).
    #[cfg(target_os = "linux")]
    unsafe {
        libc::shutdown(listener.as_raw_fd(), libc::SHUT_RDWR);
    }
    match std::fs::File::open("/dev/null") {
        Ok(devnull) => {
            let rv = unsafe { libc::dup2(devnull.as_raw_fd(), listener.as_raw_fd()) };
            if rv < 0 {
                log::warn!(
                    "noa-ipc: dup2 over the listener fd failed: {}",
                    io::Error::last_os_error()
                );
            }
        }
        Err(err) => log::warn!("noa-ipc: cannot open /dev/null to close the listener: {err}"),
    }
}

#[cfg(not(unix))]
fn force_close_listener(_listener: &TcpListener) {
    // No safe way to close a listener out from under a blocked accept
    // without fd-number reuse hazards on this platform; the thread stays
    // parked until process exit (the pre-hardening behavior).
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        // An unspecified bind address (`0.0.0.0`/`::`) is reachable via the
        // matching loopback.
        let wake_ip = match self.bind_addr {
            std::net::IpAddr::V4(ip) if ip.is_unspecified() => {
                std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
            }
            std::net::IpAddr::V6(ip) if ip.is_unspecified() => {
                std::net::IpAddr::V6(std::net::Ipv6Addr::LOCALHOST)
            }
            ip => ip,
        };
        self.stop_accept_thread(std::net::SocketAddr::new(wake_ip, self.port));
    }
}

pub struct Server;

impl Server {
    /// Binds `<bind_addr>:<port>` and starts the accept loop. Defaults to
    /// `127.0.0.1` only (FR-2); binds a non-loopback interface only when the
    /// caller opts in via `config.bind_addr` (v2 LAN opt-in, `server-bind`).
    ///
    /// `broadcaster` is supplied by the caller rather than created here so
    /// long-lived push connections and attach ownership can outlive any one
    /// `Server::start`/`ServerHandle` drop cycle (e.g. `noa-app`'s
    /// config-reload server restart). Panes keep pushing without being
    /// re-wired, and old/new connection threads consult the same attach lease
    /// registry while their lifetimes overlap.
    pub fn start(
        config: ServerConfig,
        backend: Arc<dyn IpcBackend>,
        broadcaster: Broadcaster,
    ) -> io::Result<ServerHandle> {
        Self::start_with(None, config, backend, broadcaster)
    }

    pub fn start_for_client(
        client_name: String,
        config: ServerConfig,
        backend: Arc<dyn IpcBackend>,
        broadcaster: Broadcaster,
    ) -> io::Result<ServerHandle> {
        Self::start_with(Some(client_name), config, backend, broadcaster)
    }

    fn start_with(
        client_name: Option<String>,
        config: ServerConfig,
        backend: Arc<dyn IpcBackend>,
        broadcaster: Broadcaster,
    ) -> io::Result<ServerHandle> {
        if config.token.trim().is_empty() {
            // Defense in depth alongside `auth::load_or_create_token`'s
            // empty-token fallback (R-1): no call path can ever start a
            // server that authenticates every bearer with "".
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "server token must not be empty",
            ));
        }
        let bind_addr = config.bind_addr;
        // The listener stays *blocking*: the accept thread parks in
        // `accept()` and wakes only for a real connection (or the
        // `ServerHandle::drop` wake connection) instead of the previous
        // non-blocking accept + 20ms sleep poll, which burned ~42 wake-ups/s
        // for the whole life of the server even with zero clients.
        let listener = Arc::new(TcpListener::bind((bind_addr, config.port))?);
        let port = listener.local_addr()?.port();

        let shutdown = Arc::new(AtomicBool::new(false));
        let token = Arc::new(config.token);
        let allowed_scopes = config.allowed_scopes;
        let hello_deadline = config.hello_deadline;
        let handshake_timeout = config.handshake_timeout;
        let max_connections = config.max_connections;
        let connection_count = Arc::new(AtomicUsize::new(0));
        let connection_count_handle = connection_count.clone();
        let control_connections = Arc::<ControlConnections>::default();
        let control_connections_handle = control_connections.clone();
        let refusing_count = Arc::new(AtomicUsize::new(0));
        let do_subscribers_rest = client_name.is_some();
        let attach_registry = broadcaster.attach_registry().for_server(client_name);
        let per_ip_counts: Arc<Mutex<HashMap<IpAddr, usize>>> =
            Arc::new(Mutex::new(HashMap::new()));

        let shutdown_loop = shutdown.clone();
        let broadcaster_loop = broadcaster.clone();
        let listener_loop = listener.clone();
        let accept_thread = thread::spawn(move || {
            let mut open_streams: Vec<Weak<TcpStream>> = Vec::new();
            while !shutdown_loop.load(Ordering::SeqCst) {
                match listener_loop.accept() {
                    Ok((stream, addr)) => {
                        // Recheck after every (blocking) accept: a shutdown
                        // wake connection (see `ServerHandle::drop`) must be
                        // dropped unhandled, not given a connection thread.
                        if shutdown_loop.load(Ordering::SeqCst) {
                            drop(stream);
                            break;
                        }
                        // Refuse excess connections with a 1013 close after
                        // the handshake, so the client can tell "busy" from
                        // "gone"; past the few refusals allowed at once,
                        // close immediately rather than spawning a thread
                        // for them (F-3).
                        if connection_count.fetch_add(1, Ordering::SeqCst) >= max_connections {
                            connection_count.fetch_sub(1, Ordering::SeqCst);
                            if refusing_count.fetch_add(1, Ordering::SeqCst)
                                >= MAX_REFUSING_CONNECTIONS
                            {
                                refusing_count.fetch_sub(1, Ordering::SeqCst);
                                drop(stream);
                                continue;
                            }
                            let refusing_count = refusing_count.clone();
                            thread::spawn(move || {
                                if let Err(err) = refuse_connection(stream, handshake_timeout) {
                                    log::debug!("noa-ipc: refused connection ended: {err}");
                                }
                                refusing_count.fetch_sub(1, Ordering::SeqCst);
                            });
                            continue;
                        }
                        // Per-remote-IP cap (LAN-exposure hardening): keep a
                        // single non-loopback source from racing the whole
                        // pool to exhaustion. Loopback peers are exempt — a
                        // per-IP cap there would just shrink the default
                        // deployment's usable pool without isolating anything.
                        // `ip_slot` is `Some` only for a peer that consumed a
                        // per-IP slot, so the `ConnectionGuard` releases
                        // exactly what was reserved on every exit path.
                        let ip_slot = match reserve_ip_slot(&per_ip_counts, addr.ip()) {
                            IpSlot::Exempt => None,
                            IpSlot::Reserved(ip) => Some(ip),
                            IpSlot::Rejected => {
                                connection_count.fetch_sub(1, Ordering::SeqCst);
                                drop(stream);
                                continue;
                            }
                        };
                        let stream = Arc::new(stream);
                        open_streams.retain(|open| open.strong_count() > 0);
                        open_streams.push(Arc::downgrade(&stream));
                        let backend = backend.clone();
                        let token = token.clone();
                        let broadcaster = broadcaster_loop.clone();
                        let shutdown_conn = shutdown_loop.clone();
                        let connection_count = connection_count.clone();
                        let control_connections = control_connections.clone();
                        let per_ip_counts = per_ip_counts.clone();
                        let attach_registry = attach_registry.clone();
                        thread::spawn(move || {
                            // R-4: `handle_connection` owns a `ConnectionGuard`
                            // that decrements `connection_count` and
                            // unregisters the broadcaster connection on every
                            // exit path — normal return, `?`-propagated I/O
                            // error, *and* an unwinding panic (this crate
                            // doesn't set `panic = "abort"`, so the guard's
                            // `Drop` still runs). No cleanup happens out here
                            // anymore.
                            if let Err(err) = handle_connection(
                                stream,
                                backend,
                                token,
                                allowed_scopes,
                                hello_deadline,
                                handshake_timeout,
                                broadcaster,
                                shutdown_conn,
                                connection_count,
                                control_connections,
                                per_ip_counts,
                                ip_slot,
                                attach_registry,
                                do_subscribers_rest,
                            ) {
                                log::debug!("noa-ipc: connection ended: {err}");
                            }
                        });
                    }
                    Err(err) => {
                        // A shutdown that couldn't open a wake connection
                        // force-closes the listener instead, surfacing here
                        // as ECONNABORTED (see `stop_accept_thread`) — exit
                        // immediately rather than logging and backing off.
                        if shutdown_loop.load(Ordering::SeqCst) {
                            break;
                        }
                        // Transient accept failure (e.g. EMFILE, aborted
                        // connection). Back off briefly so a persistent error
                        // can't spin this thread; the loop condition rechecks
                        // the shutdown flag each iteration.
                        log::warn!("noa-ipc: accept error: {err}");
                        thread::sleep(Duration::from_millis(50));
                    }
                }
            }
            disconnect_after_grace(open_streams);
            release_leases(attach_registry, backend);
        });

        Ok(ServerHandle {
            port,
            bind_addr,
            shutdown,
            broadcaster,
            connection_count: connection_count_handle,
            control_connections: control_connections_handle,
            accept_thread: Some(accept_thread),
            listener,
        })
    }
}

fn release_leases(registry: AttachRegistry, backend: Arc<dyn IpcBackend>) {
    thread::spawn(move || {
        for identity in registry.stop() {
            let _ = backend.detach_attach(identity.pane, identity.generation);
        }
    });
}

fn disconnect_after_grace(mut open_streams: Vec<Weak<TcpStream>>) {
    open_streams.retain(|open| open.strong_count() > 0);
    if open_streams.is_empty() {
        return;
    }
    thread::spawn(move || {
        thread::sleep(SHUTDOWN_GRACE);
        for stream in open_streams.iter().filter_map(Weak::upgrade) {
            disconnect(&stream);
        }
    });
}

/// RFC 1122, 4.2.2.13: a connection that is closed with unread input is reset, and the peer
/// loses what was still on its way to it. A shutdown discards that input first.
fn disconnect(stream: &TcpStream) {
    if let Err(err) = stream.shutdown(Shutdown::Both) {
        log::debug!("noa-ipc: connection already closed at shutdown: {err}");
    }
}

/// Outcome of reserving a per-remote-IP connection slot in the accept loop.
enum IpSlot {
    /// Loopback peer — no per-IP accounting applies (see
    /// [`MAX_CONNECTIONS_PER_REMOTE_IP`]).
    Exempt,
    /// A non-loopback peer under its per-IP cap; the reserved slot must be
    /// released on connection teardown.
    Reserved(IpAddr),
    /// A non-loopback peer already at [`MAX_CONNECTIONS_PER_REMOTE_IP`] — the
    /// accept loop closes the stream immediately.
    Rejected,
}

/// Reserves a per-IP connection slot for `ip`, returning whether the accept
/// loop may proceed. Loopback is exempt; a non-loopback peer is admitted only
/// while it holds fewer than [`MAX_CONNECTIONS_PER_REMOTE_IP`] live
/// connections, incrementing its count on success. Released by
/// [`release_ip_slot`] (via `ConnectionGuard`) on teardown.
fn reserve_ip_slot(counts: &Mutex<HashMap<IpAddr, usize>>, ip: IpAddr) -> IpSlot {
    if ip.is_loopback() {
        return IpSlot::Exempt;
    }
    let mut counts = counts.lock().unwrap();
    let count = counts.entry(ip).or_insert(0);
    if *count >= MAX_CONNECTIONS_PER_REMOTE_IP {
        return IpSlot::Rejected;
    }
    *count += 1;
    IpSlot::Reserved(ip)
}

/// Releases a per-IP slot previously reserved by [`reserve_ip_slot`], removing
/// the map entry once its last connection is gone so an idle server holds no
/// per-IP bookkeeping.
fn release_ip_slot(counts: &Mutex<HashMap<IpAddr, usize>>, ip: IpAddr) {
    let mut counts = counts.lock().unwrap();
    if let Some(count) = counts.get_mut(&ip) {
        *count -= 1;
        if *count == 0 {
            counts.remove(&ip);
        }
    }
}

/// Per-connection session state, gated on a successful `noa.hello`.
struct Session {
    hello_done: bool,
    header_authed: bool,
    /// Set by a `noa.hello` that presented a wrong token. The connection is
    /// closed after that reply, so each guess costs a new connection.
    auth_failed: bool,
    granted_scopes: ScopeSet,
    attach_authority: String,
    attach_leases: HashMap<PaneRef, AttachLease>,
    backend_session: Option<Box<dyn Send>>,
    files: Option<Box<dyn HostFiles>>,
}

enum ConnectionRoute {
    Control {
        authority: String,
    },
    Attach,
    Invalid,
    /// A browser page on another origin; see [`origin_allowed`].
    ForbiddenOrigin,
}

/// Where a [`DeadlineStream`] is in its lifecycle: bounded by an absolute
/// wall-clock deadline during the WS handshake (R-2), or past it and running
/// under the normal fixed read-poll/write-timeout pair (R-4).
enum StreamMode {
    Handshake {
        deadline: Instant,
    },
    /// Handshake done, `noa.hello` not yet accepted: reads fail fast once the
    /// absolute hello deadline has passed. Without this, `tungstenite`'s
    /// `read()` loops internally until a *complete* message arrives, so an
    /// unauthenticated client trickling one incomplete frame (each byte
    /// inside the 50ms poll) never returns control to the loop's top-of-
    /// iteration deadline check.
    AwaitingHello {
        deadline: Instant,
    },
    Connected,
    #[cfg(unix)]
    ReadsWhatHasArrived,
}

/// Wraps the raw `TcpStream` so every read/write during the WS handshake is
/// bounded by an *absolute* deadline (R-2), not just a per-call idle timeout.
/// A per-call idle timeout alone never expires as long as some byte arrives
/// before each individual read/write times out — a slowloris client that
/// trickles the HTTP upgrade one byte at a time, each within
/// `HANDSHAKE_IO_TIMEOUT`, would hold the connection (and its slot) open
/// indefinitely. Each read/write here first computes the time remaining
/// until `deadline`, fails fast with `TimedOut` once none is left, and
/// otherwise arms the socket's timeout to `min(remaining, HANDSHAKE_IO_TIMEOUT)`
/// before delegating.
///
/// After a successful handshake, [`DeadlineStream::mark_connected`] switches
/// this to a plain pass-through with the connection's read-poll
/// (`CONTROL_READ_POLL`, none once hello is done and nothing is subscribed)
/// and write (`WRITE_TIMEOUT`, R-4) timeouts, not recomputed per call.
struct DeadlineStream {
    inner: Arc<TcpStream>,
    mode: StreamMode,
    #[cfg(test)]
    returned_reads: Arc<AtomicUsize>,
}

impl DeadlineStream {
    fn new_handshake(inner: impl Into<Arc<TcpStream>>, timeout: Duration) -> Self {
        DeadlineStream {
            inner: inner.into(),
            mode: StreamMode::Handshake {
                deadline: Instant::now() + timeout,
            },
            #[cfg(test)]
            returned_reads: Arc::default(),
        }
    }

    fn arm_handshake(&self, deadline: Instant) -> io::Result<()> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "handshake deadline exceeded",
            ));
        }
        let bound = remaining.min(HANDSHAKE_IO_TIMEOUT);
        self.inner.set_read_timeout(Some(bound))?;
        self.inner.set_write_timeout(Some(bound))?;
        Ok(())
    }

    /// Switches this stream from the handshake's absolute-deadline mode to
    /// the connection's normal steady-state timeouts, while keeping reads
    /// bounded by `hello_deadline` until [`Self::mark_hello_done`]. Called
    /// once, immediately after `accept_hdr_with_config` returns successfully.
    fn mark_connected(&mut self, hello_deadline: Instant) -> io::Result<()> {
        self.mode = StreamMode::AwaitingHello {
            deadline: hello_deadline,
        };
        self.inner.set_read_timeout(Some(CONTROL_READ_POLL))?;
        // R-4: a bounded write timeout for the connection's whole life, not
        // just the handshake — see `WRITE_TIMEOUT`'s doc comment.
        self.inner.set_write_timeout(Some(WRITE_TIMEOUT))?;
        Ok(())
    }

    fn mark_hello_done(&mut self, is_subscribed: bool) -> io::Result<()> {
        self.mode = StreamMode::Connected;
        let poll = is_subscribed.then_some(CONTROL_READ_POLL);
        self.inner.set_read_timeout(poll)
    }

    #[cfg(unix)]
    fn park_handle(&self) -> std::os::fd::RawFd {
        std::os::fd::AsRawFd::as_raw_fd(&self.inner)
    }

    #[cfg(not(unix))]
    fn park_handle(&self) {}

    fn mark_attach_connected(&mut self) -> io::Result<()> {
        self.mode = StreamMode::Connected;
        self.inner.set_read_timeout(Some(ATTACH_READ_POLL))?;
        self.inner
            .set_write_timeout(Some(crate::attach::ATTACH_BACKPRESSURE_TIMEOUT))?;
        Ok(())
    }

    fn never_wait_to_write(&self) -> io::Result<()> {
        self.inner.set_write_timeout(Some(ATTACH_READ_POLL))
    }

    #[cfg(unix)]
    fn leave_waiting_to(&mut self, receiver: &AttachOutputReceiver) {
        if receiver.can_sleep() {
            self.never_wait_to_read();
        }
    }

    #[cfg(unix)]
    fn never_wait_to_read(&mut self) {
        self.mode = StreamMode::ReadsWhatHasArrived;
    }

    #[cfg(not(unix))]
    fn never_wait_to_read(&mut self) {}
}

impl io::Read for DeadlineStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self.mode {
            StreamMode::Handshake { deadline } => self.arm_handshake(deadline)?,
            StreamMode::AwaitingHello { deadline } if Instant::now() >= deadline => {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "hello deadline exceeded",
                ));
            }
            #[cfg(unix)]
            StreamMode::ReadsWhatHasArrived
                if !crate::rest::has_something_to_read(self.park_handle()) =>
            {
                #[cfg(test)]
                self.returned_reads.fetch_add(1, Ordering::SeqCst);
                return Err(io::ErrorKind::WouldBlock.into());
            }
            StreamMode::AwaitingHello { .. } | StreamMode::Connected => {}
            #[cfg(unix)]
            StreamMode::ReadsWhatHasArrived => {}
        }
        let read = (&*self.inner).read(buf);
        #[cfg(test)]
        self.returned_reads.fetch_add(1, Ordering::SeqCst);
        read
    }
}

impl io::Write for DeadlineStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if let StreamMode::Handshake { deadline } = self.mode {
            self.arm_handshake(deadline)?;
        }
        (&*self.inner).write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        (&*self.inner).flush()
    }
}

/// Guarantees the two pieces of shared state a connection thread touches —
/// the accept loop's `connection_count` and the `Broadcaster`'s connection
/// registry — are released on *every* exit path out of `handle_connection`,
/// including an unwinding panic (R-4 audit): normal return, any `?`-
/// propagated I/O error, the hello-deadline close, the shutdown-flag close,
/// and a write-timeout/error. Constructed at the very top of
/// `handle_connection` (before the slot could otherwise be "half-owned")
/// with `conn_id: None`, then updated once `register_connection` succeeds;
/// `Drop` only unregisters a `Some` id, so a connection that never gets past
/// the handshake still frees its `connection_count` slot without touching a
/// broadcaster entry that was never created.
struct ConnectionGuard {
    broadcaster: Broadcaster,
    conn_id: Option<u64>,
    connection_count: Arc<AtomicUsize>,
    /// The per-IP slot this connection reserved, if any (`None` for loopback
    /// peers, which don't consume one). Released alongside the global count so
    /// a per-IP slot never leaks on any exit path — the same guarantee the
    /// `connection_count` decrement already gives (R-4 audit).
    per_ip_counts: Arc<Mutex<HashMap<IpAddr, usize>>>,
    ip_slot: Option<IpAddr>,
}

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        if let Some(conn_id) = self.conn_id {
            self.broadcaster.unregister_connection(conn_id);
        }
        if let Some(ip) = self.ip_slot {
            release_ip_slot(&self.per_ip_counts, ip);
        }
        self.connection_count.fetch_sub(1, Ordering::SeqCst);
    }
}

#[derive(Default)]
struct ControlConnections(Mutex<HashMap<u64, Arc<TcpStream>>>);

impl ControlConnections {
    fn begin(self: Arc<Self>, conn_id: u64, stream: Arc<TcpStream>) -> ControlConnection {
        self.0.lock().unwrap().insert(conn_id, stream);
        ControlConnection { all: self, conn_id }
    }

    fn stop_reading(&self) {
        for stream in self.0.lock().unwrap().values() {
            if let Err(err) = stream.shutdown(Shutdown::Read) {
                log::debug!("noa-ipc: connection already closed at shutdown: {err}");
            }
        }
    }
}

struct ControlConnection {
    all: Arc<ControlConnections>,
    conn_id: u64,
}

impl Drop for ControlConnection {
    fn drop(&mut self) {
        self.all.0.lock().unwrap().remove(&self.conn_id);
    }
}

fn header_str<'a>(req: &'a Request, name: &str) -> Option<&'a str> {
    req.headers()
        .get(name)
        .and_then(|value| value.to_str().ok())
}

/// Whether a WebSocket upgrade may proceed given its `Origin` and `Host`.
///
/// Native clients send no `Origin`. Browsers always do, and any page the
/// user visits can open `ws://127.0.0.1:<port>`, so a present `Origin` must
/// name a loopback host — or, for a dashboard reaching a LAN bind by
/// address, the same IP literal as `Host`. A host *name* matching `Host` is
/// not enough: DNS rebinding makes an attacker's name resolve to us.
fn origin_allowed(origin: Option<&str>, host: Option<&str>) -> bool {
    let Some(origin) = origin else {
        return true;
    };
    let Some(origin_host) = origin
        .split_once("://")
        .map(|(_, rest)| authority_host(rest.split('/').next().unwrap_or(rest)))
    else {
        return false;
    };
    if origin_host.eq_ignore_ascii_case("localhost")
        || origin_host
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
    {
        return true;
    }
    origin_host.parse::<IpAddr>().is_ok()
        && host.is_some_and(|host| authority_host(host) == origin_host)
}

/// The host of `host[:port]` / `[v6]:port`, brackets removed.
fn authority_host(authority: &str) -> &str {
    if let Some(rest) = authority.strip_prefix('[') {
        return rest.split(']').next().unwrap_or(rest);
    }
    authority
        .rsplit_once(':')
        .map_or(authority, |(host, _)| host)
}

#[allow(clippy::too_many_arguments)]
fn handle_connection(
    stream: Arc<TcpStream>,
    backend: Arc<dyn IpcBackend>,
    token: Arc<String>,
    allowed_scopes: ScopeSet,
    hello_deadline: Duration,
    handshake_timeout: Duration,
    broadcaster: Broadcaster,
    shutdown: Arc<AtomicBool>,
    connection_count: Arc<AtomicUsize>,
    control_connections: Arc<ControlConnections>,
    per_ip_counts: Arc<Mutex<HashMap<IpAddr, usize>>>,
    ip_slot: Option<IpAddr>,
    attach_registry: AttachRegistry,
    do_subscribers_rest: bool,
) -> io::Result<()> {
    let mut guard = ConnectionGuard {
        broadcaster: broadcaster.clone(),
        conn_id: None,
        connection_count,
        per_ip_counts,
        ip_slot,
    };

    stream.set_nonblocking(false)?;
    stream.set_nodelay(true).ok();
    let fallback_authority = stream.local_addr()?.to_string();

    let header_authed = Arc::new(AtomicBool::new(false));
    let header_authed_cb = header_authed.clone();
    let route = Arc::new(Mutex::new(None));
    let route_cb = route.clone();
    let token_cb = token.clone();
    let callback = move |req: &Request, response: Response| {
        let path = req.uri().path();
        let selected = if !origin_allowed(header_str(req, "Origin"), header_str(req, "Host")) {
            ConnectionRoute::ForbiddenOrigin
        } else if path == "/" {
            if let Some(value) = req.headers().get("Authorization")
                && let Ok(text) = value.to_str()
                && let Some(presented) = text.strip_prefix("Bearer ")
                && constant_time_eq(presented.as_bytes(), token_cb.as_bytes())
            {
                header_authed_cb.store(true, Ordering::SeqCst);
            }
            let authority = req
                .headers()
                .get("Host")
                .and_then(|value| value.to_str().ok())
                .filter(|host| !host.is_empty())
                .unwrap_or(&fallback_authority)
                .to_string();
            ConnectionRoute::Control { authority }
        } else if path == ATTACH_PATH && req.uri().query().is_none() {
            ConnectionRoute::Attach
        } else {
            ConnectionRoute::Invalid
        };
        *route_cb.lock().unwrap() = Some(selected);
        Ok(response)
    };

    // R-2: the handshake itself is now bounded by an absolute deadline via
    // `DeadlineStream`, not just a per-read idle timeout — see its doc
    // comment for why that distinction matters against a slowloris client.
    let deadline_stream = DeadlineStream::new_handshake(stream, handshake_timeout);
    let mut ws = tungstenite::accept_hdr_with_config(
        deadline_stream,
        callback,
        Some(connection_ws_config()),
    )
    .map_err(|err| io::Error::other(err.to_string()))?;
    let selected = route
        .lock()
        .unwrap()
        .take()
        .unwrap_or(ConnectionRoute::Invalid);
    match selected {
        ConnectionRoute::Control { authority } => {
            let connected_at = Instant::now();
            ws.get_mut().mark_connected(connected_at + hello_deadline)?;
            let (conn_id, queue) = broadcaster.register_connection();
            guard.conn_id = Some(conn_id);
            let _listed = control_connections.begin(conn_id, ws.get_ref().inner.clone());
            let mut session = Session {
                hello_done: false,
                header_authed: header_authed.load(Ordering::SeqCst),
                auth_failed: false,
                granted_scopes: ScopeSet::empty(),
                attach_authority: authority,
                attach_leases: HashMap::new(),
                backend_session: None,
                files: None,
            };
            let result = run_connection_loop(
                &mut ws,
                &backend,
                &token,
                allowed_scopes,
                &broadcaster,
                &attach_registry,
                conn_id,
                &queue,
                &mut session,
                &shutdown,
                connected_at,
                hello_deadline,
                do_subscribers_rest,
            );
            // Attach reservations and leases belong to the control session
            // that requested them. Once it ends — the client left, or a
            // config reload rotated the token or narrowed the scopes — an
            // unredeemed token must not still open a raw channel, and an
            // active one must not outlive the grant it was issued under.
            for lease in session.attach_leases.into_values() {
                if attach_registry.release(&lease) {
                    let identity = lease.identity;
                    let _ = backend.detach_attach(identity.pane, identity.generation);
                }
            }
            result
        }
        ConnectionRoute::Attach => {
            ws.get_mut().mark_attach_connected()?;
            run_attach_connection(&mut ws, &backend, &attach_registry, &shutdown)
        }
        ConnectionRoute::Invalid => close_policy(&mut ws, "invalid websocket path"),
        ConnectionRoute::ForbiddenOrigin => close_policy(&mut ws, "cross-origin request refused"),
    }
    // `guard` drops here on every path above (including the `?`s earlier in
    // this function and any error `run_connection_loop` returns),
    // unregistering the broadcaster connection and decrementing
    // `connection_count`.
}

#[allow(clippy::too_many_arguments)]
fn run_connection_loop(
    ws: &mut tungstenite::WebSocket<DeadlineStream>,
    backend: &Arc<dyn IpcBackend>,
    token: &str,
    allowed_scopes: ScopeSet,
    broadcaster: &Broadcaster,
    attach_registry: &AttachRegistry,
    conn_id: u64,
    queue: &Arc<PushQueue>,
    session: &mut Session,
    shutdown: &Arc<AtomicBool>,
    connected_at: Instant,
    hello_deadline: Duration,
    do_subscribers_rest: bool,
) -> io::Result<()> {
    loop {
        if shutdown.load(Ordering::SeqCst) {
            return Ok(());
        }
        // R-1: checked at the top of *every* iteration, before any read is
        // attempted — not just inside the read-timeout branch below. An
        // unauthenticated client that keeps sending well-formed
        // (non-`noa.hello`) requests fast enough that `ws.read()` always
        // returns `Ok` before the 50ms poll ever times out previously never
        // hit this check at all.
        if !session.hello_done && connected_at.elapsed() >= hello_deadline {
            return Ok(());
        }

        for item in queue.drain() {
            let text = notification_text(item);
            if text.len() > MAX_WS_TEXT_PAYLOAD_SIZE {
                // Sending it would fail and drop the connection. The update
                // is lost instead; `noa.listPanels` still reads the state.
                log::warn!(
                    "noa-ipc: dropping a {}-byte notification over the {MAX_WS_TEXT_PAYLOAD_SIZE}-byte limit",
                    text.len()
                );
                continue;
            }
            ws.send(Message::Text(text)).map_err(ws_err_to_io)?;
        }

        match ws.read() {
            Ok(Message::Text(text)) => {
                if let Some(response) = dispatch(
                    &text,
                    backend,
                    token,
                    allowed_scopes,
                    broadcaster,
                    attach_registry,
                    conn_id,
                    session,
                ) {
                    ws.send(Message::Text(response)).map_err(ws_err_to_io)?;
                }
                if session.auth_failed {
                    return Ok(());
                }
                if session.hello_done {
                    let is_subscribed = broadcaster.has_subscription(conn_id);
                    ws.get_mut().mark_hello_done(is_subscribed)?;
                    if do_subscribers_rest && is_subscribed && queue.can_end_a_sleep() {
                        ws.get_mut().never_wait_to_read();
                    }
                }
            }
            Ok(Message::Ping(payload)) => {
                ws.send(Message::Pong(payload)).map_err(ws_err_to_io)?;
            }
            Ok(Message::Close(_)) => return Ok(()),
            Ok(_) => {}
            Err(tungstenite::Error::Io(err))
                if err.kind() == io::ErrorKind::WouldBlock
                    || err.kind() == io::ErrorKind::TimedOut =>
            {
                // Plain 50ms read-poll timeout (or a write timing out, R-4) —
                // the hello-deadline check now lives at the top of the loop,
                // so this arm only needs to poll again or sleep.
                #[cfg(unix)]
                if matches!(ws.get_ref().mode, StreamMode::ReadsWhatHasArrived) {
                    queue.sleep_until_a_push_or_input(ws.get_ref().park_handle());
                }
                continue;
            }
            Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
                return Ok(());
            }
            Err(tungstenite::Error::Capacity(_)) => return close_too_big(ws),
            Err(err) => return Err(ws_err_to_io(err)),
        }
    }
}

/// Answers a connection over [`ServerConfig::max_connections`]: complete the
/// handshake (bounded by `handshake_timeout`), close with 1013 Try Again Later, and
/// read until the client's close reply so the request it already sent does
/// not reset the socket under the close frame.
fn refuse_connection(stream: TcpStream, handshake_timeout: Duration) -> io::Result<()> {
    stream.set_nonblocking(false)?;
    let deadline_stream = DeadlineStream::new_handshake(stream, handshake_timeout);
    let mut ws = tungstenite::accept_with_config(deadline_stream, Some(connection_ws_config()))
        .map_err(|err| io::Error::other(err.to_string()))?;
    let frame = CloseFrame {
        code: CloseCode::Again,
        reason: Cow::Borrowed(TOO_MANY_CONNECTIONS_REASON),
    };
    match ws.close(Some(frame)) {
        Ok(()) | Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {}
        Err(err) => return Err(ws_err_to_io(err)),
    }
    // The stream stays in handshake mode, so these reads end at its deadline
    // even if the client never answers.
    while ws.read().is_ok() {}
    Ok(())
}

fn close_too_big(ws: &mut tungstenite::WebSocket<DeadlineStream>) -> io::Result<()> {
    close_and_drain(ws, CloseCode::Size, MESSAGE_TOO_BIG_REASON)
}

fn close_taken_over(ws: &mut tungstenite::WebSocket<DeadlineStream>) -> io::Result<()> {
    close_and_drain(ws, CloseCode::Policy, ATTACH_TAKEN_OVER_CLOSE_REASON)
}

/// Closes a connection whose client may still be sending, then discards its
/// input (for at most [`CLOSE_DRAIN_TIMEOUT`]) so closing with unread input
/// does not reset the socket before the client has read the close frame.
fn close_and_drain(
    ws: &mut tungstenite::WebSocket<DeadlineStream>,
    code: CloseCode,
    reason: &'static str,
) -> io::Result<()> {
    let frame = CloseFrame {
        code,
        reason: Cow::Borrowed(reason),
    };
    match ws.close(Some(frame)) {
        Ok(()) | Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {}
        Err(err) => return Err(ws_err_to_io(err)),
    }
    ws.get_ref()
        .inner
        .set_read_timeout(Some(CONTROL_READ_POLL))?;
    // Read the raw socket, not through the `DeadlineStream`, whose expired
    // hello deadline would fail every read at once; its read timeout paces
    // the loop.
    let mut raw = &*ws.get_ref().inner;
    let deadline = Instant::now() + CLOSE_DRAIN_TIMEOUT;
    let mut buf = [0u8; 64 * 1024];
    while Instant::now() < deadline {
        match io::Read::read(&mut raw, &mut buf) {
            Ok(0) => break,
            Ok(_) => {}
            Err(err)
                if err.kind() == io::ErrorKind::WouldBlock
                    || err.kind() == io::ErrorKind::TimedOut => {}
            Err(_) => break,
        }
    }
    Ok(())
}

struct ActiveAttachGuard {
    registry: AttachRegistry,
    backend: Arc<dyn IpcBackend>,
    identity: LeaseIdentity,
}

impl Drop for ActiveAttachGuard {
    fn drop(&mut self) {
        if self.registry.release_generation(self.identity) {
            let _ = self
                .backend
                .detach_attach(self.identity.pane, self.identity.generation);
        }
    }
}

fn run_attach_connection(
    ws: &mut tungstenite::WebSocket<DeadlineStream>,
    backend: &Arc<dyn IpcBackend>,
    registry: &AttachRegistry,
    shutdown: &Arc<AtomicBool>,
) -> io::Result<()> {
    let Some(lease) = authenticate_attach(ws, registry, shutdown)? else {
        return Ok(());
    };
    let identity = lease.identity;
    let _guard = ActiveAttachGuard {
        registry: registry.clone(),
        backend: backend.clone(),
        identity,
    };

    let (output, receiver) = if lease.acknowledges {
        acknowledged_output_channel()
    } else {
        output_channel()
    };
    lease.wake_at_its_end(&receiver);
    // The backend performs raw-tap registration and seed snapshot atomically.
    // Only after it returns do we touch the socket, so a Terminal lock held by
    // the application can never include a WebSocket write.
    let opened = registry.with_current_lease(identity, || {
        backend.open_attach(identity.pane, identity.generation, output)
    });
    let Some(opened) = opened else {
        let _ = backend.detach_attach(identity.pane, identity.generation);
        return if lease.was_taken_over() {
            close_taken_over(ws)
        } else {
            close_attach_failure(ws)
        };
    };
    let Ok(seed) = opened else {
        return close_attach_failure(ws);
    };
    #[cfg(unix)]
    ws.get_mut().leave_waiting_to(&receiver);
    let served = if lease.acknowledges {
        ws.get_ref().never_wait_to_write()?;
        let served =
            run_acknowledged_loop(ws, backend, registry, shutdown, &lease, &receiver, &seed);
        ws.get_mut().mark_attach_connected()?;
        served
    } else {
        send_attach_seed(ws, &seed.bytes)
            .and_then(|()| run_raw_loop(ws, backend, registry, shutdown, identity, receiver))
    };
    if lease.was_taken_over() {
        return close_taken_over(ws);
    }
    disconnect(&ws.get_ref().inner);
    served
}

fn authenticate_attach(
    ws: &mut tungstenite::WebSocket<DeadlineStream>,
    registry: &AttachRegistry,
    shutdown: &Arc<AtomicBool>,
) -> io::Result<Option<AttachLease>> {
    let deadline = Instant::now() + crate::attach::ATTACH_TOKEN_TTL;
    loop {
        if shutdown.load(Ordering::SeqCst) || Instant::now() >= deadline {
            close_attach_failure(ws)?;
            return Ok(None);
        }
        match ws.read() {
            Ok(Message::Binary(presented)) => {
                return match registry.authenticate(&presented) {
                    Ok(lease) => Ok(Some(lease)),
                    Err(_) => {
                        close_attach_failure(ws)?;
                        Ok(None)
                    }
                };
            }
            Ok(Message::Ping(payload)) => {
                ws.send(Message::Pong(payload)).map_err(ws_err_to_io)?;
            }
            Ok(Message::Close(_)) => return Ok(None),
            Ok(_) => {
                close_attach_failure(ws)?;
                return Ok(None);
            }
            Err(tungstenite::Error::Io(err))
                if err.kind() == io::ErrorKind::WouldBlock
                    || err.kind() == io::ErrorKind::TimedOut => {}
            Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
                return Ok(None);
            }
            Err(err) => return Err(ws_err_to_io(err)),
        }
    }
}

fn run_raw_loop(
    ws: &mut tungstenite::WebSocket<DeadlineStream>,
    backend: &Arc<dyn IpcBackend>,
    registry: &AttachRegistry,
    shutdown: &Arc<AtomicBool>,
    identity: LeaseIdentity,
    receiver: AttachOutputReceiver,
) -> io::Result<()> {
    // A socket read returning `WouldBlock` proves tungstenite holds no buffered
    // frame, so only then is it safe to sleep on the socket.
    let mut socket_ready = true;
    let mut without_room: Option<(Vec<u8>, Instant)> = None;
    loop {
        if shutdown.load(Ordering::SeqCst) || !registry.is_active(identity) {
            return Ok(());
        }

        if !drain_attach_output(&receiver, |bytes| send_attach_output(ws, bytes))? {
            return Ok(());
        }

        if let Some((bytes, until)) = &without_room {
            match backend.write_attach(identity.pane, identity.generation, bytes) {
                Ok(()) => without_room = None,
                Err(IpcError::NotReady(_)) if Instant::now() < *until => {
                    std::thread::sleep(ATTACH_INPUT_RETRY);
                }
                Err(_) => return Ok(()),
            }
            continue;
        }

        if !socket_ready {
            socket_ready = receiver.park(ws.get_ref().park_handle(), Duration::MAX);
            continue;
        }

        match ws.read() {
            Ok(Message::Binary(bytes)) => {
                match backend.write_attach(identity.pane, identity.generation, &bytes) {
                    Ok(()) => {}
                    Err(IpcError::NotReady(_)) => {
                        without_room = Some((bytes, Instant::now() + WRITE_TIMEOUT));
                    }
                    Err(_) => return Ok(()),
                }
            }
            Ok(Message::Ping(payload)) => {
                ws.send(Message::Pong(payload)).map_err(ws_err_to_io)?;
            }
            Ok(Message::Pong(_)) => {}
            Ok(Message::Close(_)) => return Ok(()),
            Ok(_) => {
                close_attach_failure(ws)?;
                return Ok(());
            }
            Err(tungstenite::Error::Io(err))
                if err.kind() == io::ErrorKind::WouldBlock
                    || err.kind() == io::ErrorKind::TimedOut =>
            {
                socket_ready = false;
            }
            Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
                return Ok(());
            }
            Err(err) => return Err(ws_err_to_io(err)),
        }
    }
}

fn run_acknowledged_loop(
    ws: &mut tungstenite::WebSocket<DeadlineStream>,
    backend: &Arc<dyn IpcBackend>,
    registry: &AttachRegistry,
    shutdown: &AtomicBool,
    lease: &AttachLease,
    receiver: &AttachOutputReceiver,
    first_seed: &AttachSeed,
) -> io::Result<()> {
    let identity = lease.identity;
    let told = |history: Option<HistoryPosition>| history.filter(|_| lease.is_told_history);
    receiver.give_first_seed(first_seed.bytes.len());
    let mut outgoing = Outgoing::default();
    if let Some(history) = told(first_seed.history) {
        outgoing.push_text(&AttachSeedHistory { history });
    }
    outgoing.push_binary(&first_seed.bytes);
    outgoing.frames.push_back(Message::Binary(Vec::new()));
    let mut socket_ready = true;
    let mut without_room: Option<(Vec<u8>, Instant)> = None;
    loop {
        if shutdown.load(Ordering::SeqCst) || !registry.is_active(identity) {
            return Ok(());
        }
        if receiver.repaint_due_in(Instant::now()) == Some(Duration::ZERO) {
            match backend.reseed_attach(identity.pane, identity.generation) {
                Ok(Reseed::Seed { seed, cols, rows }) => {
                    outgoing.push_text(&AttachRepaint {
                        seed_bytes: seed.bytes.len() as u64,
                        cols,
                        rows,
                        history: told(seed.history),
                    });
                    outgoing.push_binary(&seed.bytes);
                }
                Ok(Reseed::TerminalIsInsideASequenceNoSeedCarries) => receiver.postpone_repaint(),
                Err(_) => return Ok(()),
            }
            continue;
        }

        let sending = outgoing.send(ws, receiver)?;
        if matches!(sending, Sending::Closed) {
            return Ok(());
        }
        if let Some((bytes, until)) = &without_room {
            match backend.write_attach(identity.pane, identity.generation, bytes) {
                Ok(()) => without_room = None,
                Err(IpcError::NotReady(_)) if Instant::now() < *until => {
                    std::thread::sleep(ATTACH_INPUT_RETRY);
                }
                Err(_) => return Ok(()),
            }
            continue;
        }

        if !socket_ready {
            let repaint_due_in = receiver
                .repaint_due_in(Instant::now())
                .unwrap_or(Duration::MAX);
            let socket = ws.get_ref().park_handle();
            socket_ready = match sending {
                Sending::SocketIsFull => receiver
                    .park_until_writable(socket, ATTACH_FULL_SOCKET_POLL.min(repaint_due_in)),
                Sending::MoreIsReady => receiver.park_until_writable(socket, Duration::ZERO),
                Sending::AllIsSent | Sending::Closed => receiver.park(socket, repaint_due_in),
            };
            continue;
        }

        match ws.read() {
            Ok(Message::Binary(bytes)) => {
                match backend.write_attach(identity.pane, identity.generation, &bytes) {
                    Ok(()) => {}
                    Err(IpcError::NotReady(_)) => {
                        without_room = Some((bytes, Instant::now() + WRITE_TIMEOUT));
                    }
                    Err(_) => return Ok(()),
                }
            }
            Ok(Message::Text(text)) => {
                outgoing.finish_writing(ws)?;
                let valid = parse_attach_frame(&text).filter(|it: &AttachAcknowledgement| {
                    it.applied_bytes <= outgoing.sent_bytes
                        && receiver.acknowledge(it.applied_bytes)
                });
                let Some(acknowledgement) = valid else {
                    ws.get_mut().mark_attach_connected()?;
                    return close_and_drain(
                        ws,
                        CloseCode::Protocol,
                        ATTACH_ACKNOWLEDGEMENT_CLOSE_REASON,
                    );
                };
                if acknowledgement.asks_for_a_repaint {
                    receiver.leave_behind();
                }
            }
            Ok(Message::Ping(_) | Message::Pong(_)) => {}
            Ok(Message::Close(_)) => return Ok(()),
            Ok(Message::Frame(_)) => return close_attach_failure(ws),
            Err(tungstenite::Error::Io(err)) if would_block(&err) => socket_ready = false,
            Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
                return Ok(());
            }
            Err(err) => return Err(ws_err_to_io(err)),
        }
    }
}

enum Sending {
    AllIsSent,
    MoreIsReady,
    SocketIsFull,
    Closed,
}

#[derive(Default)]
struct Outgoing {
    frames: VecDeque<Message>,
    bytes_being_written: u64,
    sent_bytes: u64,
}

impl Outgoing {
    fn push_binary(&mut self, bytes: &[u8]) {
        let chunks = bytes.chunks(ATTACH_BINARY_CHUNK_BYTES);
        self.frames
            .extend(chunks.map(|chunk| Message::Binary(chunk.to_vec())));
    }

    fn push_text(&mut self, told: &impl serde::Serialize) {
        let told = serde_json::to_string(told).expect("numbers serialize");
        self.frames.push_back(Message::Text(told));
    }

    fn finish_writing(
        &mut self,
        ws: &mut tungstenite::WebSocket<DeadlineStream>,
    ) -> io::Result<bool> {
        let is_finished = is_written(ws.flush())?;
        if is_finished {
            self.sent_bytes += std::mem::take(&mut self.bytes_being_written);
        }
        Ok(is_finished)
    }

    fn send(
        &mut self,
        ws: &mut tungstenite::WebSocket<DeadlineStream>,
        receiver: &AttachOutputReceiver,
    ) -> io::Result<Sending> {
        let sent_before = self.sent_bytes;
        loop {
            if !self.finish_writing(ws)? {
                return Ok(Sending::SocketIsFull);
            }
            if self.sent_bytes - sent_before >= ATTACH_OUTPUT_BYTES_PER_POLL as u64 {
                return Ok(Sending::MoreIsReady);
            }
            if self.frames.is_empty() {
                match receiver.try_recv() {
                    Ok(bytes) if bytes.len() <= ATTACH_BINARY_CHUNK_BYTES => {
                        self.frames.push_back(Message::Binary(bytes));
                    }
                    Ok(bytes) => self.push_binary(&bytes),
                    Err(AttachTryRecvError::Empty) => return Ok(Sending::AllIsSent),
                    Err(AttachTryRecvError::Closed) => return Ok(Sending::Closed),
                }
            }
            if let Some(frame) = self.frames.pop_front() {
                if let Message::Binary(bytes) = &frame {
                    self.bytes_being_written = bytes.len() as u64;
                }
                is_written(ws.write(frame))?;
            }
        }
    }
}

fn is_written(result: Result<(), tungstenite::Error>) -> io::Result<bool> {
    match result {
        Ok(()) => Ok(true),
        Err(tungstenite::Error::Io(err)) if would_block(&err) => Ok(false),
        Err(err) => Err(ws_err_to_io(err)),
    }
}

fn would_block(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}

/// [`send_attach_binary`] for an owned chunk: the usual pty read fits one
/// message and needs no copy.
fn send_attach_output(
    ws: &mut tungstenite::WebSocket<DeadlineStream>,
    bytes: Vec<u8>,
) -> io::Result<()> {
    if bytes.len() > ATTACH_BINARY_CHUNK_BYTES {
        return send_attach_binary(ws, &bytes);
    }
    ws.send(Message::Binary(bytes)).map_err(ws_err_to_io)
}

/// Send one logical raw byte stream as frame-safe Binary messages. WebSocket
/// message boundaries are not PTY boundaries; receivers concatenate bytes in
/// arrival order.
fn send_attach_binary(
    ws: &mut tungstenite::WebSocket<DeadlineStream>,
    bytes: &[u8],
) -> io::Result<()> {
    for chunk in bytes.chunks(ATTACH_BINARY_CHUNK_BYTES) {
        ws.send(Message::Binary(chunk.to_vec()))
            .map_err(ws_err_to_io)?;
    }
    Ok(())
}

/// The initial seed is a bounded sequence of Binary chunks followed by one
/// empty Binary message. The terminator is unambiguous because the raw output
/// loop starts only after this function returns.
fn send_attach_seed(
    ws: &mut tungstenite::WebSocket<DeadlineStream>,
    seed: &[u8],
) -> io::Result<()> {
    send_attach_binary(ws, seed)?;
    ws.send(Message::Binary(Vec::new())).map_err(ws_err_to_io)
}

fn drain_attach_output(
    receiver: &AttachOutputReceiver,
    mut send: impl FnMut(Vec<u8>) -> io::Result<()>,
) -> io::Result<bool> {
    let mut sent_bytes = 0usize;
    while sent_bytes < ATTACH_OUTPUT_BYTES_PER_POLL {
        match receiver.try_recv() {
            Ok(bytes) => {
                sent_bytes = sent_bytes.saturating_add(bytes.len());
                send(bytes)?;
            }
            Err(AttachTryRecvError::Empty) => return Ok(true),
            Err(AttachTryRecvError::Closed) => return Ok(false),
        }
    }
    Ok(true)
}

fn close_attach_failure(ws: &mut tungstenite::WebSocket<DeadlineStream>) -> io::Result<()> {
    close_policy(ws, ATTACH_HANDSHAKE_CLOSE_REASON)
}

fn close_policy(
    ws: &mut tungstenite::WebSocket<DeadlineStream>,
    reason: &'static str,
) -> io::Result<()> {
    let frame = CloseFrame {
        code: CloseCode::Policy,
        reason: Cow::Borrowed(reason),
    };
    match ws.close(Some(frame)) {
        Ok(()) | Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
            Ok(())
        }
        Err(err) => Err(ws_err_to_io(err)),
    }
}

fn ws_err_to_io(err: tungstenite::Error) -> io::Error {
    io::Error::other(err.to_string())
}

/// A notification's envelope, declared in the key order `serde_json::Map`
/// sorts to (as are its params' fields), so it serializes to the bytes the
/// equivalent `Value` did without building one.
#[derive(serde::Serialize)]
struct NotificationEnvelope<P> {
    jsonrpc: &'static str,
    method: &'static str,
    params: P,
}

fn notification_text(item: QueuedNotification) -> String {
    match item {
        QueuedNotification::StateChanged {
            panels,
            removed_pane_ids,
            dropped,
        } => serde_json::to_string(&NotificationEnvelope {
            jsonrpc: "2.0",
            method: "noa.stateChanged",
            params: StateChangedParams {
                dropped,
                panels,
                removed_pane_ids: removed_pane_ids.into_iter().map(WireId).collect(),
            },
        }),
        QueuedNotification::Output {
            pane_id,
            coordinate_generation,
            lines,
            dropped,
        } => serde_json::to_string(&NotificationEnvelope {
            jsonrpc: "2.0",
            method: "noa.output",
            params: OutputParams {
                coordinate_generation,
                dropped,
                lines,
                pane_id: WireId(pane_id),
            },
        }),
        QueuedNotification::Layout {
            windows,
            removed_window_group_ids,
            dropped,
            ..
        } => serde_json::to_string(&NotificationEnvelope {
            jsonrpc: "2.0",
            method: "noa.layout",
            params: LayoutParams {
                dropped,
                removed_window_group_ids: removed_window_group_ids
                    .into_iter()
                    .map(WireId)
                    .collect(),
                windows,
            },
        }),
    }
    .unwrap_or_default()
}

// ---- request/response envelope ----

#[derive(Clone, Debug, serde::Deserialize)]
struct RpcRequest {
    /// Present so a missing `jsonrpc` field still parses (defaults to
    /// `Value::Null`, which fails the `== "2.0"` check below) rather than
    /// erroring out at `serde_json::from_str` with a generic parse error —
    /// R-5 wants a missing field and a wrong version to both reach the same
    /// -32600 `InvalidRequest` path with a specific message.
    #[serde(default)]
    jsonrpc: Value,
    #[serde(default)]
    id: Value,
    method: String,
    #[serde(default)]
    params: Value,
}

const JSONRPC_VERSION: &str = "2.0";

struct RpcFail {
    code: ErrorCode,
    message: String,
    data: Option<Value>,
}

impl RpcFail {
    fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        RpcFail {
            code,
            message: message.into(),
            data: None,
        }
    }

    fn invalid_params() -> Self {
        RpcFail::new(ErrorCode::InvalidParams, "invalid params")
    }

    fn unknown_method(method: &str) -> Self {
        Self::new(
            ErrorCode::MethodNotFound,
            format!("unknown method: {method}"),
        )
    }

    fn response(self, id: Value) -> String {
        let mut error = serde_json::json!({ "code": self.code.code(), "message": self.message });
        if let Some(data) = self.data {
            error["data"] = data;
        }
        serde_json::json!({ "jsonrpc": "2.0", "id": id, "error": error }).to_string()
    }
}

impl From<TimelineError> for RpcFail {
    fn from(err: TimelineError) -> Self {
        Self {
            code: err.code(),
            data: Some(err.data()),
            message: err.message,
        }
    }
}

impl From<crate::widget::WidgetError> for RpcFail {
    fn from(err: crate::widget::WidgetError) -> Self {
        Self {
            code: err.code(),
            data: Some(err.data()),
            message: err.message,
        }
    }
}

/// Parses the `params` of `noa.updateSubscription`, which takes them by name
/// only: anything but a JSON object is -32602. That includes a by-position
/// array, which serde would otherwise bind to the struct's fields in
/// declaration order, so `[id, [], null, null]` would stop a subscription.
/// Every method that predates `noa.updateSubscription`, `noa.subscribe` and
/// `noa.unsubscribe` included, keeps plain `serde_json::from_value` and
/// answers such an array as it always has (FR-19).
fn parse_named_params<T: serde::de::DeserializeOwned>(params: Value) -> Result<T, RpcFail> {
    if !params.is_object() {
        return Err(RpcFail::invalid_params());
    }
    serde_json::from_value(params).map_err(|_| RpcFail::invalid_params())
}

impl From<IpcError> for RpcFail {
    fn from(err: IpcError) -> Self {
        let data = match &err {
            IpcError::StaleRevision { current } => Some(serde_json::json!({ "revision": current })),
            IpcError::ProgramsRunning { panes } => Some(serde_json::json!({ "panes": panes })),
            _ => None,
        };
        RpcFail {
            data,
            ..RpcFail::new(err.code(), err.to_string())
        }
    }
}

/// Declared in the key order `serde_json::Map` sorts to, so it serializes to
/// the same bytes as the equivalent `Value` without copying `id` or `result`.
#[derive(serde::Serialize)]
struct SuccessEnvelope<'a, R> {
    id: &'a Value,
    jsonrpc: &'static str,
    result: &'a R,
}

/// [`ListPanelsResult`], written from the backend's shared listing.
#[derive(serde::Serialize)]
struct ListPanelsReply<'a> {
    panels: &'a [Panel],
}

/// `result` is a `Value`, or a type whose fields are declared in sorted key
/// order (as [`ListPanelsResult`]'s are), so the bytes are the `Value`'s.
fn success_response<R: serde::Serialize>(id: &Value, result: &R) -> String {
    serde_json::to_string(&SuccessEnvelope {
        id,
        jsonrpc: "2.0",
        result,
    })
    .expect("a response result always serializes")
}

/// [`success_response`], or the payload-too-large error (-32005, FR-18) when
/// the response would not fit one WebSocket message: sending it would fail
/// and drop the connection. `getText` truncates instead
/// ([`capped_get_text_response`]).
fn bounded_success_response<T: serde::Serialize>(id: Value, result: &T) -> String {
    let response = success_response(&id, result);
    if response.len() <= MAX_WS_TEXT_PAYLOAD_SIZE {
        return response;
    }
    RpcFail::new(
        ErrorCode::PayloadTooLarge,
        format!(
            "response of {} bytes exceeds the {MAX_WS_TEXT_PAYLOAD_SIZE}-byte limit",
            response.len()
        ),
    )
    .response(id)
}

fn capped_get_text_response(id: &Value, mut result: Value) -> String {
    let response = success_response(id, &result);
    if response.len() <= MAX_WS_TEXT_PAYLOAD_SIZE {
        return response;
    }

    let Some(text) = result
        .get("text")
        .and_then(Value::as_str)
        .map(str::to_owned)
    else {
        return response;
    };
    result["truncated"] = Value::Bool(true);

    let mut fits = 0usize;
    let mut exceeds = text.len().saturating_add(1);
    while fits + 1 < exceeds {
        let candidate_bytes = fits + (exceeds - fits) / 2;
        let (candidate, _) = truncate_tail(&text, candidate_bytes);
        result["text"] = Value::String(candidate);
        let candidate_response = success_response(id, &result);
        if candidate_response.len() <= MAX_WS_TEXT_PAYLOAD_SIZE {
            fits = candidate_bytes;
        } else {
            exceeds = candidate_bytes;
        }
    }

    let (text, _) = truncate_tail(&text, fits);
    result["text"] = Value::String(text);
    success_response(id, &result)
}

fn error_response(id: Value, code: ErrorCode, message: &str) -> String {
    RpcFail::new(code, message).response(id)
}

// Only large post requests need a second pass. The parsed Value has lost
// whitespace and escape spellings; measure the original params object,
// excluding the RPC envelope. Serde skips nested values and quoted strings.
fn check_post_params_size(raw: &str) -> Result<(), TimelineError> {
    if raw.len() <= MAX_POST_PARAMS_BYTES {
        return Ok(());
    }
    let invalid = || TimelineError::invalid_params("invalid post params");
    let mut rest = raw.trim_start().strip_prefix('{').ok_or_else(invalid)?;
    loop {
        let mut keys = serde_json::Deserializer::from_str(rest).into_iter::<String>();
        let key = keys.next().and_then(Result::ok).ok_or_else(invalid)?;
        rest = rest[keys.byte_offset()..]
            .trim_start()
            .strip_prefix(':')
            .ok_or_else(invalid)?
            .trim_start();
        let mut values =
            serde_json::Deserializer::from_str(rest).into_iter::<serde::de::IgnoredAny>();
        values.next().and_then(Result::ok).ok_or_else(invalid)?;
        let len = values.byte_offset();
        if key == "params" && len > MAX_POST_PARAMS_BYTES {
            return Err(TimelineError::invalid_params("post params exceed 64 KiB"));
        }
        match rest[len..].trim_start().strip_prefix(',') {
            Some(next) => rest = next,
            None => return Ok(()),
        }
    }
}

fn require_scope(session: &Session, scope: Scope) -> Result<(), RpcFail> {
    if session.granted_scopes.contains(scope) {
        Ok(())
    } else {
        Err(RpcFail::new(
            ErrorCode::ScopeDenied,
            format!("missing scope: {}", scope.as_str()),
        ))
    }
}

/// Parses and dispatches one request, returning the response text to send
/// (or `None` — never happens today, every request gets a response, but the
/// signature stays permissive for future fire-and-forget notifications).
#[allow(clippy::too_many_arguments)]
fn dispatch(
    raw: &str,
    backend: &Arc<dyn IpcBackend>,
    token: &str,
    allowed_scopes: ScopeSet,
    broadcaster: &Broadcaster,
    attach_registry: &AttachRegistry,
    conn_id: u64,
    session: &mut Session,
) -> Option<String> {
    // R-4: syntactically-invalid JSON is -32700 ParseError; syntactically
    // valid JSON that isn't a well-formed request object (not an object at
    // all, a batch array, or missing/wrong-typed `method`) is -32600
    // InvalidRequest. Two stages so each gets its own code instead of both
    // collapsing into ParseError via a single `from_str::<RpcRequest>`.
    let value: Value = match serde_json::from_str(raw) {
        Ok(v) => v,
        Err(_) => {
            return Some(error_response(
                Value::Null,
                ErrorCode::ParseError,
                "parse error",
            ));
        }
    };
    // Serde also decodes a struct from an array in field order. A request
    // such as ["2.0", 1, "noa.closePane", {"paneId":"1"}] would therefore
    // reach the backend without this envelope check. Batch requests are not
    // supported either; only a JSON object may authenticate or dispatch.
    if !value.is_object() {
        return Some(error_response(
            Value::Null,
            ErrorCode::InvalidRequest,
            "invalid request",
        ));
    }
    let req: RpcRequest = match serde_json::from_value(value) {
        Ok(r) => r,
        Err(_) => {
            return Some(error_response(
                Value::Null,
                ErrorCode::InvalidRequest,
                "invalid request",
            ));
        }
    };
    let id = req.id.clone();

    // R-3: the public spec pins `id` to `number | string` (§2 JSON-RPC
    // 規約). Anything else — missing (defaults to `Value::Null` above),
    // `null`, an object, an array, or a bool — must fail closed with
    // -32600 InvalidRequest before dispatch, including side-effecting
    // methods like `sendText`/`closePane`; echo `id: null` since the
    // offending id itself isn't a valid response id. Checked before
    // `noa.hello` too, so a bad id can't even complete auth.
    if !matches!(id, Value::Number(_) | Value::String(_)) {
        return Some(error_response(
            Value::Null,
            ErrorCode::InvalidRequest,
            "id must be a number or string",
        ));
    }

    // R-5: reject anything but exactly "2.0" (missing counts as invalid)
    // before any dispatch — including `noa.hello` itself (pre-auth) and
    // every other method (post-auth). The connection stays open; only this
    // one request is rejected, mirroring every other per-request error path
    // here.
    if req.jsonrpc.as_str() != Some(JSONRPC_VERSION) {
        return Some(error_response(
            id,
            ErrorCode::InvalidRequest,
            "missing or unsupported jsonrpc version, expected \"2.0\"",
        ));
    }

    if req.method == "noa.hello" {
        return Some(handle_hello(
            id,
            req.params,
            token,
            allowed_scopes,
            session,
            backend.as_ref(),
        ));
    }

    if !session.hello_done {
        return Some(error_response(
            id,
            ErrorCode::Auth,
            "noa.hello required before other methods",
        ));
    }

    // The listing, the most frequent and largest result, is written
    // directly rather than through a `Value`: same bytes, a third the work.
    if req.method == "noa.listPanels" {
        return Some(match require_scope(session, Scope::Read) {
            Ok(()) => bounded_success_response(
                id,
                &ListPanelsReply {
                    panels: &backend.list_panels(),
                },
            ),
            Err(fail) => fail.response(id),
        });
    }

    let is_get_text = req.method == "noa.getText";
    let outcome = (|| -> Result<Value, RpcFail> {
        match req.method.as_str() {
            "noa.getText" => {
                require_scope(session, Scope::Read)?;
                handle_get_text(backend, req.params)
            }
            "noa.getGrid" => {
                require_scope(session, Scope::Read)?;
                handle_get_grid(backend, req.params)
            }
            "noa.getHistory" => {
                require_scope(session, Scope::Read)?;
                crate::history::answer(backend.as_ref(), req.params).map_err(Into::into)
            }
            "noa.sendText" => {
                require_scope(session, Scope::Input)?;
                handle_send_text(backend, req.params)
            }
            "noa.focusPane" => {
                require_scope(session, Scope::Control)?;
                handle_focus_pane(backend, req.params)
            }
            "noa.newTab" => {
                require_scope(session, Scope::Control)?;
                handle_new_tab(backend, session, req.params)
            }
            "noa.split" => {
                require_scope(session, Scope::Control)?;
                handle_split(backend, session, req.params)
            }
            "noa.closePane" => {
                require_scope(session, Scope::Control)?;
                handle_close_pane(backend, attach_registry, req.params)
            }
            "noa.attach" => {
                require_scope(session, Scope::Attach)?;
                handle_attach(backend, attach_registry, session, req.params)
            }
            "noa.detach" => {
                require_scope(session, Scope::Attach)?;
                handle_detach(backend, attach_registry, session, req.params)
            }
            "noa.resizePane" => {
                require_scope(session, Scope::Attach)?;
                handle_resize_pane(backend, attach_registry, session, req.params)
            }
            "noa.takeAsks" => {
                require_scope(session, Scope::Attach)?;
                handle_take_asks(backend, attach_registry, session, req.params)
            }
            "noa.subscribe" => {
                require_scope(session, Scope::Read)?;
                handle_subscribe(broadcaster, conn_id, req.params)
            }
            "noa.updateSubscription" => {
                require_scope(session, Scope::Read)?;
                handle_update_subscription(broadcaster, conn_id, req.params)
            }
            "noa.unsubscribe" => {
                require_scope(session, Scope::Read)?;
                handle_unsubscribe(broadcaster, conn_id, req.params)
            }
            "noa.windows.list" => {
                require_scope(session, Scope::Read)?;
                require_remote_windows(backend)?;
                let windows = broadcaster.list_windows_for(conn_id, || backend.list_windows())?;
                Ok(serde_json::to_value(WindowsListResult { windows }).unwrap())
            }
            "noa.layout.apply" => {
                require_scope(session, Scope::Control)?;
                require_remote_windows(backend)?;
                handle_apply_layout(backend, session, req.params)
            }
            "noa.statFile" | "noa.readFile" | "noa.storeFile" | "noa.setClipboardImage" => {
                let permitted = require_scope(session, Scope::Input);
                let files = session
                    .files
                    .as_deref_mut()
                    .ok_or_else(|| RpcFail::unknown_method(&req.method))?;
                permitted?;
                crate::files::answer(files, &req.method, req.params).map_err(Into::into)
            }
            // Scope first, as for every other method: an unauthorized caller
            // gets -32003, not param validation details.
            method if method.starts_with("noa.widget.") => {
                let scope = crate::widget::WidgetCall::method_scope(method)
                    .ok_or_else(|| RpcFail::unknown_method(method))?;
                require_scope(session, scope)?;
                let call = crate::widget::WidgetCall::parse(method, req.params)?
                    .ok_or_else(|| RpcFail::unknown_method(method))?;
                debug_assert_eq!(call.scope(), scope);
                backend.widget(call).map_err(Into::into)
            }
            method if method.starts_with("noa.timeline.") => {
                let scope = TimelineCall::method_scope(method)
                    .ok_or_else(|| RpcFail::unknown_method(method))?;
                require_scope(session, scope)?;
                let call = TimelineCall::parse(method, req.params)?
                    .ok_or_else(|| RpcFail::unknown_method(method))?;
                debug_assert_eq!(call.scope(), scope);
                if matches!(call, TimelineCall::Post(_)) {
                    check_post_params_size(raw)?;
                }
                backend.timeline(call).map_err(Into::into)
            }
            method => Err(RpcFail::unknown_method(method)),
        }
    })();

    Some(match outcome {
        Ok(result) if is_get_text => capped_get_text_response(&id, result),
        Ok(result) => bounded_success_response(id, &result),
        Err(fail) => fail.response(id),
    })
}

/// Per-process server identity returned from `noa.hello` (see
/// [`HelloResult::server_instance_id`]). Minted lazily on first use so a
/// process that never serves a hello pays nothing.
pub fn server_instance_id() -> &'static str {
    static ID: OnceLock<String> = OnceLock::new();
    ID.get_or_init(|| {
        use rand::RngCore;
        let mut bytes = [0u8; 16];
        rand::thread_rng().fill_bytes(&mut bytes);
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    })
}

fn handle_hello(
    id: Value,
    params: Value,
    token: &str,
    allowed_scopes: ScopeSet,
    session: &mut Session,
    backend: &dyn IpcBackend,
) -> String {
    let hello: HelloParams = match serde_json::from_value(params) {
        Ok(p) => p,
        Err(_) => return error_response(id, ErrorCode::InvalidParams, "invalid params"),
    };

    if hello.protocol_version != PROTOCOL_VERSION {
        return error_response(id, ErrorCode::VersionMismatch, "protocol version mismatch");
    }

    if !session.header_authed {
        match &hello.token {
            Some(presented) if constant_time_eq(presented.as_bytes(), token.as_bytes()) => {}
            _ => {
                session.auth_failed = true;
                return error_response(id, ErrorCode::Auth, "invalid token");
            }
        }
    }

    session.hello_done = true;
    let requested = ScopeSet::from_strings(&hello.scopes);
    session.granted_scopes = requested.intersection(allowed_scopes);
    if session.backend_session.is_none() {
        session.backend_session = Some(backend.open_session());
        session.files = backend.open_files();
    }

    let result = HelloResult {
        protocol_version: PROTOCOL_VERSION,
        granted_scopes: session.granted_scopes.to_strings(),
        server_version: env!("CARGO_PKG_VERSION").to_string(),
        server_instance_id: server_instance_id().to_string(),
        capabilities: SERVER_CAPABILITIES
            .iter()
            .copied()
            .chain(backend.capabilities())
            .chain(session.files.as_ref().map(|_| CAPABILITY_HOST_FILES_V1))
            .map(str::to_owned)
            .collect(),
        home_dir: backend
            .home_dir()
            .filter(|_| session.granted_scopes.contains(Scope::Read)),
    };
    success_response(&id, &serde_json::to_value(result).unwrap())
}

fn handle_get_text(backend: &Arc<dyn IpcBackend>, params: Value) -> Result<Value, RpcFail> {
    let p: GetTextParams = serde_json::from_value(params).map_err(|_| RpcFail::invalid_params())?;
    // R-1: clamp, don't reject — an over-large maxBytes is capped to
    // MAX_TEXT_MAX_BYTES before it ever reaches the backend, so an
    // authenticated client can't force an unbounded scrollback walk under
    // the terminal lock (NFR-4). Tail-truncation + `truncated: true` below
    // already communicates that the response is partial.
    let max_bytes = p
        .max_bytes
        .unwrap_or(DEFAULT_TEXT_MAX_BYTES)
        .min(MAX_TEXT_MAX_BYTES);
    let backend_result = backend.get_text(p.pane_id.0, p.source, max_bytes)?;
    let mut text = backend_result.text;
    let truncated_here = text.len() > max_bytes;
    if truncated_here {
        text.drain(..tail_start(&text, max_bytes));
    }
    // Moved in after `to_value`, which would copy this (up to 1 MiB) string.
    let mut result = serde_json::to_value(GetTextResult {
        pane_id: p.pane_id,
        text: String::new(),
        truncated: truncated_here || backend_result.truncated,
        alternate_screen: backend_result.alternate_screen,
    })
    .unwrap();
    result["text"] = Value::String(text);
    Ok(result)
}

fn handle_get_grid(backend: &Arc<dyn IpcBackend>, params: Value) -> Result<Value, RpcFail> {
    let p: GetGridParams = serde_json::from_value(params).map_err(|_| RpcFail::invalid_params())?;
    let backend_result = backend.get_grid(p.pane_id.0, p.start_row, p.row_count)?;
    let backend_has_more = backend_result.has_more;
    let (rows, has_more) =
        cap_grid_rows(backend_result.rows, DEFAULT_GRID_CAP_BYTES).map_err(|GridCapExceeded| {
            RpcFail::new(ErrorCode::PayloadTooLarge, "row exceeds response cap")
        })?;
    let has_more = has_more || backend_has_more;
    let result = GetGridResult {
        pane_id: p.pane_id,
        cols: backend_result.cols,
        start_row: p.start_row,
        coordinate_generation: backend_result.coordinate_generation,
        oldest_row: backend_result.oldest_row,
        next_row: backend_result.next_row,
        rows,
        has_more,
    };
    Ok(serde_json::to_value(result).unwrap())
}

fn handle_send_text(backend: &Arc<dyn IpcBackend>, params: Value) -> Result<Value, RpcFail> {
    let p: SendTextParams =
        serde_json::from_value(params).map_err(|_| RpcFail::invalid_params())?;
    backend.send_text(
        p.pane_id.0,
        &p.text,
        p.paste.unwrap_or(true),
        p.require_paste_mode.unwrap_or(false),
        p.refuse_shell.unwrap_or(false),
    )?;
    Ok(serde_json::to_value(OkResult::ok()).unwrap())
}

fn handle_focus_pane(backend: &Arc<dyn IpcBackend>, params: Value) -> Result<Value, RpcFail> {
    let p: PaneIdParams = serde_json::from_value(params).map_err(|_| RpcFail::invalid_params())?;
    backend.focus_pane(p.pane_id.0)?;
    Ok(serde_json::to_value(OkResult::ok()).unwrap())
}

fn handle_new_tab(
    backend: &Arc<dyn IpcBackend>,
    session: &Session,
    params: Value,
) -> Result<Value, RpcFail> {
    let p: NewTabParams = serde_json::from_value(params).map_err(|_| RpcFail::invalid_params())?;
    let window = p.window_id.map(|w| w.0);
    let pane_id = if p.board {
        check_board_tab_params(session, &p.spawn)?;
        check_spawn_params(session, &p.spawn)?;
        backend.spawn(SpawnTarget::BoardTab { window }, p.spawn)?
    } else if p.spawn.is_extended() {
        check_spawn_params(session, &p.spawn)?;
        backend.spawn(SpawnTarget::Tab { window }, p.spawn)?
    } else {
        backend.new_tab(window)?
    };
    Ok(serde_json::to_value(PaneIdResult {
        pane_id: WireId(pane_id),
    })
    .unwrap())
}

fn handle_split(
    backend: &Arc<dyn IpcBackend>,
    session: &Session,
    params: Value,
) -> Result<Value, RpcFail> {
    let p: SplitParams = serde_json::from_value(params).map_err(|_| RpcFail::invalid_params())?;
    let direction = p.direction.direction();
    let pane_id = match direction {
        Some(direction) if !p.spawn.is_extended() => backend.split(p.pane_id.0, direction)?,
        _ => {
            check_spawn_params(session, &p.spawn)?;
            // Auto approval is per tab; a split or float would change it for
            // every pane already in that tab.
            if p.spawn.auto_approve.is_some() {
                return Err(RpcFail::new(
                    ErrorCode::InvalidParams,
                    "autoApprove applies to noa.newTab only",
                ));
            }
            // Only an orchestrator's worker may be a float IPC can see
            // (floating-panes REQ-023 as amended).
            if p.direction == SplitPlacement::Float && p.spawn.parent_pane_id.is_none() {
                return Err(RpcFail::new(
                    ErrorCode::InvalidParams,
                    "direction \"float\" needs parentPaneId",
                ));
            }
            let target = if p.direction == SplitPlacement::Float {
                SpawnTarget::Float { pane: p.pane_id.0 }
            } else {
                SpawnTarget::Split {
                    pane: p.pane_id.0,
                    direction,
                }
            };
            backend.spawn(target, p.spawn)?
        }
    };
    Ok(serde_json::to_value(PaneIdResult {
        pane_id: WireId(pane_id),
    })
    .unwrap())
}

/// Validation shared by the extended `newTab`/`split` forms
/// (agent-orchestration D2): a config that runs or types something needs
/// `input` on top of `control`, and every field is bounded.
fn check_spawn_params(session: &Session, params: &SpawnParams) -> Result<(), RpcFail> {
    // Answering agent prompts on the user's behalf types into the pane.
    if params.auto_approve == Some(true) {
        require_scope(session, Scope::Input)?;
    }
    if let Some(config) = &params.config {
        if config.needs_input_scope() {
            require_scope(session, Scope::Input)?;
        }
        if config.command.as_ref().is_some_and(|argv| argv.is_empty()) {
            return Err(RpcFail::new(
                ErrorCode::InvalidParams,
                "config.command must not be empty",
            ));
        }
        if config
            .env
            .keys()
            .any(|key| key.is_empty() || key.contains('='))
        {
            return Err(RpcFail::new(
                ErrorCode::InvalidParams,
                "config.env keys must be non-empty and contain no '='",
            ));
        }
    }
    if params
        .label
        .as_ref()
        .is_some_and(|label| label.len() > MAX_SPAWN_LABEL_BYTES)
    {
        return Err(RpcFail::new(
            ErrorCode::InvalidParams,
            format!("label exceeds {MAX_SPAWN_LABEL_BYTES} bytes"),
        ));
    }
    // A pane labelled `board:<id>` is taken for that orchestrator's board.
    // The board itself is spawned with that label and no parent; a worker
    // (which has a parent) must not claim it.
    if params.parent_pane_id.is_some()
        && params
            .label
            .as_ref()
            .is_some_and(|label| label.starts_with(BOARD_LABEL_PREFIX))
    {
        return Err(RpcFail::new(
            ErrorCode::InvalidParams,
            format!("a pane with parentPaneId cannot take a \"{BOARD_LABEL_PREFIX}\" label"),
        ));
    }
    Ok(())
}

/// agent-orchestration D20: what `noa.newTab` with `board: true` refuses.
/// The server runs the board and names it, so the request may not: no
/// `label` (the server assigns `board:<id>`), no `parentPaneId` (a board is
/// nobody's worker), and of `config` only `cwd` and `env`. Running the
/// board is running a program in a new pane, which takes `input`.
fn check_board_tab_params(session: &Session, params: &SpawnParams) -> Result<(), RpcFail> {
    require_scope(session, Scope::Input)?;
    let refused = if params.label.is_some() {
        Some("label")
    } else if params.parent_pane_id.is_some() {
        Some("parentPaneId")
    } else if params.max_children.is_some() {
        Some("maxChildren")
    } else {
        params.config.as_ref().and_then(|config| {
            if config.command.is_some() {
                Some("config.command")
            } else if config.initial_input.is_some() {
                Some("config.initialInput")
            } else if config.wait_after_command {
                Some("config.waitAfterCommand")
            } else {
                None
            }
        })
    };
    match refused {
        Some(field) => Err(RpcFail::new(
            ErrorCode::InvalidParams,
            format!("{field} does not go with board: true (the server sets up the board pane)"),
        )),
        None => Ok(()),
    }
}

/// The label prefix that marks an orchestrator's board pane.
const BOARD_LABEL_PREFIX: &str = "board:";

fn handle_close_pane(
    backend: &Arc<dyn IpcBackend>,
    attach_registry: &AttachRegistry,
    params: Value,
) -> Result<Value, RpcFail> {
    let p: PaneIdParams = serde_json::from_value(params).map_err(|_| RpcFail::invalid_params())?;
    backend.close_pane(p.pane_id.0)?;
    if let Some(identity) = attach_registry.release_pane(p.pane_id.0) {
        let _ = backend.detach_attach(identity.pane, identity.generation);
    }
    Ok(serde_json::to_value(OkResult::ok()).unwrap())
}

fn require_remote_windows(backend: &Arc<dyn IpcBackend>) -> Result<(), RpcFail> {
    if backend
        .capabilities()
        .contains(&CAPABILITY_REMOTE_WINDOWS_V1)
    {
        Ok(())
    } else {
        Err(RpcFail::new(
            ErrorCode::Unsupported,
            format!("this server does not have {CAPABILITY_REMOTE_WINDOWS_V1}"),
        ))
    }
}

fn handle_apply_layout(
    backend: &Arc<dyn IpcBackend>,
    session: &Session,
    params: Value,
) -> Result<Value, RpcFail> {
    if !params.get("change").is_some_and(Value::is_object) {
        return Err(RpcFail::invalid_params());
    }
    let p: ApplyLayoutParams = parse_named_params(params)?;
    if p.change.needs_input() {
        require_scope(session, Scope::Input)?;
    }
    p.validate()
        .map_err(|reason| RpcFail::new(ErrorCode::InvalidParams, reason))?;
    let applied = backend.apply_layout(p.window_group_id.0, p.expected_revision, p.change)?;
    Ok(serde_json::to_value(applied).unwrap())
}

fn handle_attach(
    backend: &Arc<dyn IpcBackend>,
    attach_registry: &AttachRegistry,
    session: &mut Session,
    params: Value,
) -> Result<Value, RpcFail> {
    let p: AttachParams = serde_json::from_value(params).map_err(|_| RpcFail::invalid_params())?;
    backend.validate_attach(p.pane_id.0)?;
    let reserved = if p.takeover {
        attach_registry.take_over(p.pane_id.0)
    } else {
        attach_registry.reserve(p.pane_id.0)
    };
    let reservation = reserved.map_err(|err| match err {
        ReserveError::Conflict { holder } => RpcFail {
            code: ErrorCode::AttachConflict,
            message: "pane already has an attach lease".to_string(),
            data: Some(
                serde_json::to_value(AttachConflictData {
                    takeover: true,
                    holder,
                })
                .unwrap(),
            ),
        },
        ReserveError::ServerStopped => RpcFail::new(ErrorCode::Internal, "server is shutting down"),
    })?;
    let identity = reservation.lease.identity;
    let capabilities = backend.capabilities();
    let acknowledge = p.acknowledge && capabilities.contains(&CAPABILITY_ATTACH_ACKNOWLEDGE);
    let history = acknowledge && p.history && capabilities.contains(&CAPABILITY_STYLED_HISTORY_V1);
    if acknowledge {
        attach_registry.expect_acknowledgements(identity, history);
    }
    if p.takeover
        && let Err(error) = backend.hand_over_attach(identity.pane, identity.generation)
    {
        if attach_registry.release_generation(identity) {
            let _ = backend.detach_attach(identity.pane, identity.generation);
        }
        return Err(error.into());
    }
    session.attach_leases.insert(p.pane_id.0, reservation.lease);
    let attach_url = format!("ws://{}{ATTACH_PATH}", session.attach_authority);
    Ok(serde_json::to_value(AttachResult {
        attach_token: reservation.token,
        attach_url,
        acknowledge,
        history,
    })
    .unwrap())
}

fn handle_detach(
    backend: &Arc<dyn IpcBackend>,
    attach_registry: &AttachRegistry,
    session: &mut Session,
    params: Value,
) -> Result<Value, RpcFail> {
    let p: DetachParams = serde_json::from_value(params).map_err(|_| RpcFail::invalid_params())?;
    if let Some(lease) = session.attach_leases.remove(&p.pane_id.0)
        && attach_registry.release(&lease)
    {
        let identity = lease.identity;
        backend.detach_attach(identity.pane, identity.generation)?;
    }
    Ok(serde_json::to_value(OkResult::ok()).unwrap())
}

fn handle_resize_pane(
    backend: &Arc<dyn IpcBackend>,
    attach_registry: &AttachRegistry,
    session: &Session,
    params: Value,
) -> Result<Value, RpcFail> {
    let p: ResizePaneParams =
        serde_json::from_value(params).map_err(|_| RpcFail::invalid_params())?;
    if !is_grid_size(p.cols, p.rows) {
        return Err(RpcFail::invalid_params());
    }
    with_own_lease(attach_registry, session, p.pane_id.0, |generation| {
        backend.resize_pane(p.pane_id.0, generation, p.cols, p.rows)
    })
}

fn handle_take_asks(
    backend: &Arc<dyn IpcBackend>,
    attach_registry: &AttachRegistry,
    session: &Session,
    params: Value,
) -> Result<Value, RpcFail> {
    let p: TakeAsksParams = parse_named_params(params)?;
    with_own_lease(attach_registry, session, p.pane_id.0, |generation| {
        backend.take_asks(p.pane_id.0, generation, p.colors)
    })
}

fn with_own_lease(
    attach_registry: &AttachRegistry,
    session: &Session,
    pane: PaneRef,
    operation: impl FnOnce(u64) -> Result<(), IpcError>,
) -> Result<Value, RpcFail> {
    let lease = session.attach_leases.get(&pane).ok_or_else(|| {
        RpcFail::new(
            ErrorCode::AttachConflict,
            "control session does not own the attach lease",
        )
    })?;
    let identity = lease.identity;
    let done = attach_registry.with_current_lease(identity, || operation(identity.generation));
    let Some(done) = done else {
        if lease.was_taken_over() {
            return Err(RpcFail {
                code: ErrorCode::AttachConflict,
                message: ATTACH_TAKEN_OVER_CLOSE_REASON.to_string(),
                data: Some(serde_json::to_value(LeaseLostData { taken_over: true }).unwrap()),
            });
        }
        return Err(RpcFail::new(
            ErrorCode::AttachConflict,
            "control session does not own the current attach lease",
        ));
    };
    done?;
    Ok(serde_json::to_value(OkResult::ok()).unwrap())
}

fn handle_subscribe(
    broadcaster: &Broadcaster,
    conn_id: u64,
    params: Value,
) -> Result<Value, RpcFail> {
    let p: SubscribeParams =
        serde_json::from_value(params).map_err(|_| RpcFail::invalid_params())?;
    if p.pane_ids
        .as_ref()
        .is_some_and(|ids| ids.len() > MAX_SUBSCRIBE_PANE_IDS)
    {
        return Err(RpcFail::invalid_params());
    }
    let mask = EventMask::from_events(&p.events);
    let pane_ids = p
        .pane_ids
        .map(|ids| ids.into_iter().map(|id| id.0).collect::<HashSet<u64>>());
    let fields = p.fields.map(|f| FieldMask::from_fields(&f));
    let sub_id = broadcaster
        .add_subscription_filtered(conn_id, mask, pane_ids, fields)
        .map_err(|err| match err {
            AddSubscriptionError::ConnectionNotFound => {
                RpcFail::new(ErrorCode::InvalidRequest, "connection not registered")
            }
            // R-2: cap on subscriptions per connection — the connection stays
            // open, this one `noa.subscribe` call just fails.
            AddSubscriptionError::LimitExceeded => {
                RpcFail::new(ErrorCode::PayloadTooLarge, "subscription limit exceeded")
            }
        })?;
    Ok(serde_json::to_value(SubscribeResult {
        subscription_id: WireId(sub_id),
    })
    .unwrap())
}

/// `noa.updateSubscription`: everything is validated before the broadcaster
/// is touched, so a rejected update leaves the subscription as it was. An
/// unknown id and another connection's id get the same answer.
fn handle_update_subscription(
    broadcaster: &Broadcaster,
    conn_id: u64,
    params: Value,
) -> Result<Value, RpcFail> {
    let p: UpdateSubscriptionParams = parse_named_params(params)?;
    if p.pane_ids
        .as_ref()
        .and_then(Option::as_ref)
        .is_some_and(|ids| ids.len() > MAX_SUBSCRIBE_PANE_IDS)
    {
        return Err(RpcFail::invalid_params());
    }
    let update = SubscriptionUpdate {
        events: p.events.map(|events| EventMask::from_events(&events)),
        pane_ids: p
            .pane_ids
            .map(|ids| ids.map(|ids| ids.into_iter().map(|id| id.0).collect::<HashSet<u64>>())),
        fields: p
            .fields
            .map(|fields| fields.map(|f| FieldMask::from_fields(&f))),
    };
    broadcaster
        .update_subscription(conn_id, p.subscription_id.0, update)
        .map_err(|err| match err {
            UpdateSubscriptionError::ConnectionNotFound => {
                RpcFail::new(ErrorCode::InvalidRequest, "connection not registered")
            }
            UpdateSubscriptionError::SubscriptionNotFound => {
                RpcFail::new(ErrorCode::InvalidParams, "unknown subscription")
            }
        })?;
    Ok(serde_json::to_value(OkResult::ok()).unwrap())
}

fn handle_unsubscribe(
    broadcaster: &Broadcaster,
    conn_id: u64,
    params: Value,
) -> Result<Value, RpcFail> {
    let p: UnsubscribeParams =
        serde_json::from_value(params).map_err(|_| RpcFail::invalid_params())?;
    broadcaster.remove_subscription(conn_id, p.subscription_id.0);
    Ok(serde_json::to_value(OkResult::ok()).unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The JSON-RPC bytes clients saw when the envelope was a `Value`.
    fn value_envelope(id: &Value, result: &Value) -> String {
        serde_json::json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string()
    }

    #[test]
    fn success_envelope_bytes_match_a_value_envelope() {
        let results = [
            Value::Null,
            serde_json::json!({ "z": 1, "a": [1, "two", null], "text": "\"é\n" }),
            serde_json::to_value(GetTextResult {
                pane_id: WireId(7),
                text: "tail".to_string(),
                truncated: true,
                alternate_screen: false,
            })
            .unwrap(),
        ];
        for id in [Value::from(1), Value::from("req"), Value::Null] {
            for result in &results {
                assert_eq!(success_response(&id, result), value_envelope(&id, result));
            }
        }
    }

    /// Panels with every optional field set, and with none: each key a
    /// listing or a `stateChanged` can carry.
    fn wire_panels() -> Vec<Panel> {
        use crate::protocol::{Attr, PanelAgent, PanelExit, PanelSpawn, Row, Span, SpanColor};
        let full = Panel {
            auto_approve: None,
            window_group_id: WireId(3),
            window_id: WireId(4),
            pane_id: WireId(12),
            name: "claude · \"worker\"\n".to_string(),
            cwd: "/tmp/wt/é".to_string(),
            branch: Some("orch/x".to_string()),
            process: Some("claude".to_string()),
            busy: true,
            attention: true,
            attachable: false,
            preview: vec![Row {
                row: 9,
                spans: vec![
                    Span {
                        text: "● ".to_string(),
                        fg: Some(SpanColor::rgb(95, 196, 160)),
                        bg: Some(SpanColor::Palette(8)),
                        attrs: Some(vec![Attr::Bold, Attr::CurlyUnderline]),
                    },
                    Span {
                        text: "plain\t".to_string(),
                        ..Span::default()
                    },
                ],
            }],
            surface_id: Some("0x00000000000000ff".to_string()),
            agent: Some(PanelAgent {
                kind: Some("claude".to_string()),
                state: Some("permission".to_string()),
                detail: Some("Bash(rm)".to_string()),
                seq: 41,
                blocked: Some("permission".to_string()),
            }),
            exit: Some(PanelExit { code: Some(-1) }),
            parent_pane_id: Some(WireId(1)),
            label: Some("worker-12".to_string()),
            spawn: Some(PanelSpawn {
                argv: vec!["claude".to_string(), "--model".to_string()],
                started_at: 1_700_000_000,
            }),
        };
        let bare = Panel {
            auto_approve: None,
            window_group_id: WireId(0),
            window_id: WireId(u64::MAX),
            pane_id: WireId(1),
            name: String::new(),
            cwd: String::new(),
            branch: None,
            process: None,
            busy: false,
            attention: false,
            attachable: true,
            preview: Vec::new(),
            surface_id: None,
            agent: Some(PanelAgent {
                kind: None,
                state: None,
                detail: None,
                seq: 0,
                blocked: None,
            }),
            exit: Some(PanelExit { code: None }),
            parent_pane_id: None,
            label: None,
            spawn: None,
        };
        let mut none = bare.clone();
        none.agent = None;
        none.exit = None;
        vec![full, bare, none]
    }

    struct ListingBackend(Vec<Panel>);
    impl IpcBackend for ListingBackend {
        fn list_panels(&self) -> Arc<Vec<Panel>> {
            Arc::new(self.0.clone())
        }
        fn get_text(
            &self,
            pane: PaneRef,
            source: crate::protocol::TextSource,
            max_bytes: usize,
        ) -> Result<crate::backend::TextResult, IpcError> {
            NoopBackend.get_text(pane, source, max_bytes)
        }
        fn get_grid(
            &self,
            pane: PaneRef,
            start_row: u64,
            row_count: u64,
        ) -> Result<crate::backend::GridResult, IpcError> {
            NoopBackend.get_grid(pane, start_row, row_count)
        }
        fn send_text(
            &self,
            pane: PaneRef,
            text: &str,
            paste: bool,
            require_paste_mode: bool,
            refuse_shell: bool,
        ) -> Result<(), IpcError> {
            NoopBackend.send_text(pane, text, paste, require_paste_mode, refuse_shell)
        }
        fn focus_pane(&self, pane: PaneRef) -> Result<(), IpcError> {
            NoopBackend.focus_pane(pane)
        }
        fn new_tab(&self, window: Option<crate::backend::WindowRef>) -> Result<PaneRef, IpcError> {
            NoopBackend.new_tab(window)
        }
        fn split(
            &self,
            pane: PaneRef,
            direction: crate::protocol::SplitDirection,
        ) -> Result<PaneRef, IpcError> {
            NoopBackend.split(pane, direction)
        }
        fn close_pane(&self, pane: PaneRef) -> Result<(), IpcError> {
            NoopBackend.close_pane(pane)
        }
    }

    // A listing's bytes are the ones the `Value` path wrote: keys sorted at
    // every level.
    #[test]
    fn list_panels_response_bytes_match_the_value_path() {
        let panels = wire_panels();
        let backend: Arc<dyn IpcBackend> = Arc::new(ListingBackend(panels.clone()));
        let broadcaster = Broadcaster::new();
        let registry = broadcaster.attach_registry();
        for (raw, id) in [
            (
                r#"{"jsonrpc":"2.0","id":5,"method":"noa.listPanels","params":{}}"#,
                Value::from(5),
            ),
            (
                r#"{"jsonrpc":"2.0","id":"x","method":"noa.listPanels"}"#,
                Value::from("x"),
            ),
        ] {
            let response = dispatch(
                raw,
                &backend,
                "tok",
                ScopeSet::from_strings(["read"]),
                &broadcaster,
                &registry,
                1,
                &mut session(),
            )
            .unwrap();
            let result = serde_json::to_value(ListPanelsResult {
                panels: panels.clone(),
            })
            .unwrap();
            assert_eq!(response, value_envelope(&id, &result));
        }
    }

    fn split_window() -> crate::WindowLayout {
        serde_json::from_value(serde_json::json!({
            "windowGroupId": "1", "revision": 2, "tabs": [{
                "windowId": "3", "title": "t", "operatedBy": "office", "autoApprove": true,
                "root": {
                    "orientation": "vertical", "ratio": 0.25,
                    "first": { "paneId": "5", "cols": 80, "rows": 6 },
                    "second": { "paneId": "6", "cols": 80, "rows": 18 }
                },
                "floats": [{
                    "paneId": "7", "cols": 20, "rows": 3,
                    "x": 0.1, "y": 0.2, "w": 0.3, "h": 0.4, "state": "maximized"
                }]
            }]
        }))
        .unwrap()
    }

    // A notification's bytes are the ones the `Value` path wrote.
    #[test]
    fn notification_bytes_match_the_value_path() {
        use crate::protocol::{OutputParams, StateChangedParams};
        let rows = wire_panels().remove(0).preview;
        let items = || {
            let mut items = Vec::new();
            for (removed, dropped) in [(vec![], false), (vec![7, 3, u64::MAX], true)] {
                for panels in [Vec::new(), wire_panels()] {
                    items.push(QueuedNotification::StateChanged {
                        panels,
                        removed_pane_ids: removed.clone(),
                        dropped,
                    });
                }
            }
            for dropped in [false, true] {
                items.push(QueuedNotification::Output {
                    pane_id: 9,
                    coordinate_generation: 2,
                    lines: rows.clone(),
                    dropped,
                });
                items.push(QueuedNotification::Layout {
                    windows: vec![split_window()],
                    removed_window_group_ids: vec![4],
                    dropped,
                    moves_panes: false,
                });
            }
            items
        };
        let oracle = |item: QueuedNotification| {
            match item {
                QueuedNotification::StateChanged {
                    panels,
                    removed_pane_ids,
                    dropped,
                } => serde_json::json!({
                    "jsonrpc": "2.0",
                    "method": "noa.stateChanged",
                    "params": StateChangedParams {
                        panels,
                        removed_pane_ids: removed_pane_ids.into_iter().map(WireId).collect(),
                        dropped,
                    },
                }),
                QueuedNotification::Output {
                    pane_id,
                    coordinate_generation,
                    lines,
                    dropped,
                } => serde_json::json!({
                    "jsonrpc": "2.0",
                    "method": "noa.output",
                    "params": OutputParams {
                        pane_id: WireId(pane_id),
                        coordinate_generation,
                        lines,
                        dropped,
                    },
                }),
                QueuedNotification::Layout {
                    windows,
                    removed_window_group_ids,
                    dropped,
                    ..
                } => serde_json::json!({
                    "jsonrpc": "2.0",
                    "method": "noa.layout",
                    "params": LayoutParams {
                        windows,
                        removed_window_group_ids: removed_window_group_ids
                            .into_iter()
                            .map(WireId)
                            .collect(),
                        dropped,
                    },
                }),
            }
            .to_string()
        };
        for (item, expected) in items().into_iter().zip(items().into_iter().map(oracle)) {
            assert_eq!(notification_text(item), expected);
        }
    }

    fn session() -> Session {
        Session {
            hello_done: true,
            header_authed: false,
            auth_failed: false,
            granted_scopes: ScopeSet::from_strings(["read", "control", "input"]),
            attach_authority: String::new(),
            attach_leases: HashMap::new(),
            backend_session: None,
            files: None,
        }
    }

    // REL-14: a worker spawned with `label: "board:7"` was taken for pane
    // 7's board. The board itself has that label and no parent.
    #[test]
    fn only_a_pane_without_a_parent_may_take_a_board_label() {
        let board = SpawnParams {
            label: Some("board:7".to_string()),
            ..SpawnParams::default()
        };
        assert!(check_spawn_params(&session(), &board).is_ok());

        let worker = SpawnParams {
            parent_pane_id: Some(WireId(7)),
            ..board.clone()
        };
        let refused = check_spawn_params(&session(), &worker).unwrap_err();
        assert_eq!(refused.code, ErrorCode::InvalidParams);

        let ordinary = SpawnParams {
            label: Some("boarding".to_string()),
            ..worker
        };
        assert!(check_spawn_params(&session(), &ordinary).is_ok());
    }

    #[test]
    fn default_get_text_response_fits_the_client_frame_bound() {
        // A default-sized text made entirely of characters JSON must escape
        // grows past the raw byte count once wrapped; the capped response
        // must still be accepted by the client's frame limit.
        let text = "\"".repeat(DEFAULT_TEXT_MAX_BYTES);
        let result = serde_json::to_value(GetTextResult {
            pane_id: WireId(1),
            text,
            truncated: false,
            alternate_screen: false,
        })
        .unwrap();
        let response = capped_get_text_response(&Value::from(1), result);
        assert!(response.len() <= crate::client::MAX_WS_FRAME_SIZE);
        assert!(response.len() <= MAX_WS_TEXT_PAYLOAD_SIZE);
    }

    #[test]
    fn raw_output_drain_yields_to_input_after_a_bounded_byte_turn() {
        let (sender, receiver) = crate::attach::output_channel();
        for _ in 0..128 {
            sender.send(vec![b'x'; 1024]).unwrap();
        }

        let mut frames = 0usize;
        let mut bytes = 0usize;
        assert!(
            drain_attach_output(&receiver, |frame| {
                frames += 1;
                bytes += frame.len();
                Ok(())
            })
            .unwrap()
        );
        assert_eq!(bytes, ATTACH_OUTPUT_BYTES_PER_POLL);
        assert_eq!(frames, 64);
        assert!(
            receiver.try_recv().is_ok(),
            "the next turn retains queued output"
        );
    }
    use std::net::TcpListener;

    fn tcp_pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let client = TcpStream::connect(addr).unwrap();
        let (server, _) = listener.accept().unwrap();
        (client, server)
    }

    #[test]
    fn only_frames_that_left_as_a_whole_count_as_sent() {
        const FRAME_ON_THE_LINE: usize = ATTACH_BINARY_CHUNK_BYTES + 10;
        let (mut viewer, server) = tcp_pair();
        let stream = DeadlineStream::new_handshake(server, Duration::ZERO);
        stream.never_wait_to_write().unwrap();
        let mut ws = tungstenite::WebSocket::from_raw_socket(
            DeadlineStream {
                mode: StreamMode::Connected,
                ..stream
            },
            tungstenite::protocol::Role::Server,
            Some(connection_ws_config()),
        );
        let (_sender, receiver) = crate::attach::acknowledged_output_channel();
        let mut outgoing = Outgoing::default();
        outgoing.push_binary(&vec![0; 64 * 1024 * 1024]);
        while !matches!(
            outgoing.send(&mut ws, &receiver).unwrap(),
            Sending::SocketIsFull
        ) {}
        drop(ws);

        let mut arrived = Vec::new();
        io::Read::read_to_end(&mut viewer, &mut arrived).unwrap();
        assert_eq!(
            outgoing.sent_bytes,
            (arrived.len() / FRAME_ON_THE_LINE * ATTACH_BINARY_CHUNK_BYTES) as u64
        );
    }

    // ---- R-2: DeadlineStream enforces an absolute handshake deadline ----

    #[test]
    fn deadline_stream_read_fails_fast_once_the_absolute_deadline_has_passed() {
        let (_client, server) = tcp_pair();
        let mut stream = DeadlineStream::new_handshake(server, Duration::from_millis(1));
        std::thread::sleep(Duration::from_millis(20));
        let mut buf = [0u8; 8];
        let err = io::Read::read(&mut stream, &mut buf).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn deadline_stream_write_fails_fast_once_the_absolute_deadline_has_passed() {
        let (_client, server) = tcp_pair();
        let mut stream = DeadlineStream::new_handshake(server, Duration::from_millis(1));
        std::thread::sleep(Duration::from_millis(20));
        let err = io::Write::write(&mut stream, b"x").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn deadline_stream_arms_the_socket_timeout_to_the_remaining_deadline_capped_by_handshake_io_timeout()
     {
        let (_client, server) = tcp_pair();
        let stream = DeadlineStream::new_handshake(server, Duration::from_millis(50));
        // Plenty of deadline left, but the per-call bound is still capped at
        // `HANDSHAKE_IO_TIMEOUT`, never the other way around.
        stream
            .arm_handshake(Instant::now() + Duration::from_secs(60))
            .unwrap();
        let bound = stream.inner.read_timeout().unwrap().unwrap();
        assert!(bound <= HANDSHAKE_IO_TIMEOUT);
    }

    #[cfg(unix)]
    #[test]
    fn a_stream_that_never_waits_to_read_gives_what_has_arrived_and_then_the_end() {
        let (mut client, server) = tcp_pair();
        server.set_read_timeout(None).unwrap();
        let mut stream = DeadlineStream::new_handshake(server, Duration::ZERO);
        stream.leave_waiting_to(&crate::attach::output_channel().1);
        let (read, of_read) = std::sync::mpsc::channel();
        thread::spawn(move || {
            let nothing = io::Read::read(&mut stream, &mut [0; 8]);
            read.send((nothing, stream)).unwrap();
        });
        let (nothing, mut stream) = of_read
            .recv_timeout(Duration::from_secs(30))
            .expect("the read waits for bytes");
        assert_eq!(nothing.unwrap_err().kind(), io::ErrorKind::WouldBlock);

        let mut next = || {
            wait_until_something_arrived(&stream.inner);
            io::Read::read(&mut stream, &mut [0; 8]).unwrap()
        };
        io::Write::write_all(&mut client, b"key").unwrap();
        assert_eq!(next(), 3);
        drop(client);
        assert_eq!(next(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn a_stream_waits_to_read_when_its_receiver_cannot_sleep() {
        for channel in [output_channel, acknowledged_output_channel] {
            let (_client, server) = tcp_pair();
            let mut stream = DeadlineStream::new_handshake(server, Duration::ZERO);
            stream.mark_attach_connected().unwrap();
            let (sender, mut receiver) = channel();
            drop(sender);
            receiver.lose_its_wakes();
            stream.leave_waiting_to(&receiver);
            assert!(matches!(stream.mode, StreamMode::Connected));
            let waits_for = stream.inner.read_timeout().unwrap();
            assert!(waits_for.is_some_and(|it| it >= ATTACH_READ_POLL));
        }
    }

    #[cfg(unix)]
    fn wait_until_something_arrived(stream: &TcpStream) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !crate::rest::has_something_to_read(std::os::fd::AsRawFd::as_raw_fd(stream)) {
            assert!(Instant::now() < deadline, "nothing arrives");
            thread::yield_now();
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_peer_whose_last_words_were_not_read_gets_everything_and_the_end() {
        let (mut client, mut server) = tcp_pair();
        io::Write::write_all(&mut client, b"unread").unwrap();
        wait_until_something_arrived(&server);
        io::Write::write_all(&mut server, b"the last output").unwrap();
        disconnect(&server);
        drop(server);
        let mut arrived = Vec::new();
        io::Read::read_to_end(&mut client, &mut arrived).unwrap();
        assert_eq!(arrived, b"the last output");
    }

    // ---- R-4: post-handshake timeouts + exit-path cleanup guarantee ----

    #[test]
    fn deadline_stream_mark_connected_applies_the_steady_state_timeouts() {
        let (client, server) = tcp_pair();
        // The kernel quantizes socket timeouts (for example, 50 ms can read
        // back as 52 ms). Calibrate on the independent peer, then require the
        // exact same settings on the stream after its state transition.
        client
            .set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
        client.set_write_timeout(Some(WRITE_TIMEOUT)).unwrap();
        let expected_read = client.read_timeout().unwrap();
        let expected_write = client.write_timeout().unwrap();
        let mut stream = DeadlineStream::new_handshake(server, Duration::from_secs(5));
        stream
            .mark_connected(Instant::now() + Duration::from_secs(10))
            .unwrap();
        assert_eq!(stream.inner.read_timeout().unwrap(), expected_read);
        assert_eq!(stream.inner.write_timeout().unwrap(), expected_write);
    }

    #[test]
    fn deadline_stream_read_fails_fast_past_the_hello_deadline_until_hello_is_done() {
        let (mut client, server) = tcp_pair();
        let mut stream = DeadlineStream::new_handshake(server, Duration::from_secs(5));
        stream
            .mark_connected(Instant::now() + Duration::from_millis(1))
            .unwrap();
        std::thread::sleep(Duration::from_millis(20));
        // Bytes are available, but the hello deadline has passed: fail fast
        // rather than feeding tungstenite's read loop.
        io::Write::write_all(&mut client, b"x").unwrap();
        let mut buf = [0u8; 8];
        let err = io::Read::read(&mut stream, &mut buf).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);

        // Once hello completes the same stream reads normally.
        stream.mark_hello_done(true).unwrap();
        assert_eq!(io::Read::read(&mut stream, &mut buf).unwrap(), 1);
    }

    #[test]
    fn connection_guard_decrements_connection_count_on_drop_even_with_no_registered_conn_id() {
        // Covers an exit path before `register_connection` ever ran (e.g. an
        // I/O error during the handshake) — the accept loop's slot must
        // still be freed even though there's no broadcaster entry to remove.
        let broadcaster = Broadcaster::new();
        let connection_count = Arc::new(AtomicUsize::new(1));
        {
            let _guard = ConnectionGuard {
                broadcaster: broadcaster.clone(),
                conn_id: None,
                connection_count: connection_count.clone(),
                per_ip_counts: Arc::new(Mutex::new(HashMap::new())),
                ip_slot: None,
            };
        }
        assert_eq!(connection_count.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn connection_guard_unregisters_the_broadcaster_connection_on_drop() {
        let broadcaster = Broadcaster::new();
        let (conn_id, _queue) = broadcaster.register_connection();
        assert_eq!(broadcaster.connection_count(), 1);
        let connection_count = Arc::new(AtomicUsize::new(1));
        {
            let _guard = ConnectionGuard {
                broadcaster: broadcaster.clone(),
                conn_id: Some(conn_id),
                connection_count: connection_count.clone(),
                per_ip_counts: Arc::new(Mutex::new(HashMap::new())),
                ip_slot: None,
            };
        }
        assert_eq!(broadcaster.connection_count(), 0);
        assert_eq!(connection_count.load(Ordering::SeqCst), 0);
    }

    // ---- per-remote-IP connection cap (LAN-exposure hardening) ----

    #[test]
    fn loopback_peers_are_exempt_from_the_per_ip_cap() {
        let counts = Mutex::new(HashMap::new());
        let ip: IpAddr = "127.0.0.1".parse().unwrap();
        // Far more than the cap — every one is admitted and nothing is
        // recorded, so the default loopback deployment keeps the full pool.
        for _ in 0..MAX_CONNECTIONS_PER_REMOTE_IP * 4 {
            assert!(matches!(reserve_ip_slot(&counts, ip), IpSlot::Exempt));
        }
        assert!(counts.lock().unwrap().is_empty());
    }

    #[test]
    fn a_non_loopback_source_is_capped_and_a_released_slot_is_reusable() {
        let counts = Mutex::new(HashMap::new());
        let ip: IpAddr = "192.168.1.50".parse().unwrap();
        for _ in 0..MAX_CONNECTIONS_PER_REMOTE_IP {
            assert!(matches!(reserve_ip_slot(&counts, ip), IpSlot::Reserved(_)));
        }
        // The (cap + 1)-th concurrent connection from the same host is refused.
        assert!(matches!(reserve_ip_slot(&counts, ip), IpSlot::Rejected));

        // Freeing one slot lets the host connect again.
        release_ip_slot(&counts, ip);
        assert!(matches!(reserve_ip_slot(&counts, ip), IpSlot::Reserved(_)));
    }

    #[test]
    fn client_mode_scrollback_peak_fits_the_per_ip_cap() {
        let counts = Mutex::new(HashMap::new());
        let ip: IpAddr = "192.168.1.50".parse().unwrap();
        for _ in 0..4 * PEAK_CONNECTIONS_PER_REMOTE_PANE {
            assert!(matches!(reserve_ip_slot(&counts, ip), IpSlot::Reserved(_)));
        }
    }

    #[test]
    fn one_source_hitting_its_cap_does_not_block_a_different_source() {
        let counts = Mutex::new(HashMap::new());
        let hog: IpAddr = "192.168.1.50".parse().unwrap();
        for _ in 0..MAX_CONNECTIONS_PER_REMOTE_IP {
            let _ = reserve_ip_slot(&counts, hog);
        }
        assert!(matches!(reserve_ip_slot(&counts, hog), IpSlot::Rejected));

        let other: IpAddr = "192.168.1.51".parse().unwrap();
        assert!(matches!(
            reserve_ip_slot(&counts, other),
            IpSlot::Reserved(_)
        ));
    }

    // ---- shutdown hardening: the accept thread must never leak ----

    /// Minimal backend for lifecycle-only tests: no RPC is ever dispatched.
    struct NoopBackend;
    impl IpcBackend for NoopBackend {
        fn list_panels(&self) -> Arc<Vec<Panel>> {
            Arc::default()
        }
        fn get_text(
            &self,
            _pane: PaneRef,
            _source: crate::protocol::TextSource,
            _max_bytes: usize,
        ) -> Result<crate::backend::TextResult, IpcError> {
            Err(IpcError::PaneClosed)
        }
        fn get_grid(
            &self,
            _pane: PaneRef,
            _start_row: u64,
            _row_count: u64,
        ) -> Result<crate::backend::GridResult, IpcError> {
            Err(IpcError::PaneClosed)
        }
        fn send_text(
            &self,
            _pane: PaneRef,
            _text: &str,
            _paste: bool,
            _require_paste_mode: bool,
            _refuse_shell: bool,
        ) -> Result<(), IpcError> {
            Err(IpcError::PaneClosed)
        }
        fn focus_pane(&self, _pane: PaneRef) -> Result<(), IpcError> {
            Err(IpcError::PaneClosed)
        }
        fn new_tab(&self, _window: Option<crate::backend::WindowRef>) -> Result<PaneRef, IpcError> {
            Err(IpcError::PaneClosed)
        }
        fn split(
            &self,
            _pane: PaneRef,
            _direction: crate::protocol::SplitDirection,
        ) -> Result<PaneRef, IpcError> {
            Err(IpcError::PaneClosed)
        }
        fn close_pane(&self, _pane: PaneRef) -> Result<(), IpcError> {
            Err(IpcError::PaneClosed)
        }
    }

    mod control_connections_at_rest {
        use super::*;
        use crate::client::{Client, Notification};

        const PATIENCE: Duration = Duration::from_secs(30);

        fn wait_until(what: &str, mut is_so: impl FnMut() -> bool) {
            let deadline = Instant::now() + PATIENCE;
            while !is_so() {
                assert!(Instant::now() < deadline, "{what} never came");
                thread::sleep(Duration::from_millis(1));
            }
        }

        fn connect(port: u16) -> Client {
            let url = format!("ws://127.0.0.1:{port}/");
            Client::connect(&url, "token", ScopeSet::parse_list("read")).unwrap()
        }

        fn client_and_returned_reads(
            broadcaster: &Broadcaster,
            do_subscribers_rest: bool,
        ) -> (Client, Arc<AtomicUsize>) {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let broadcaster = broadcaster.clone();
            let (tell_reads, reads) = crossbeam_channel::bounded(1);
            thread::spawn(move || {
                let (stream, _) = listener.accept().unwrap();
                let stream = DeadlineStream::new_handshake(stream, PATIENCE);
                tell_reads.send(stream.returned_reads.clone()).unwrap();
                let mut ws = tungstenite::accept(stream).unwrap();
                let connected_at = Instant::now();
                ws.get_mut()
                    .mark_connected(connected_at + PATIENCE)
                    .unwrap();
                let backend: Arc<dyn IpcBackend> = Arc::new(NoopBackend);
                let (conn_id, queue) = broadcaster.register_connection();
                let _ = run_connection_loop(
                    &mut ws,
                    &backend,
                    "token",
                    ScopeSet::parse_list("read"),
                    &broadcaster,
                    &broadcaster.attach_registry(),
                    conn_id,
                    &queue,
                    &mut hello_session(),
                    &Arc::default(),
                    connected_at,
                    PATIENCE,
                    do_subscribers_rest,
                );
            });
            (connect(port), reads.recv().unwrap())
        }

        #[test]
        fn one_without_a_subscription_does_not_return_from_its_read() {
            let broadcaster = Broadcaster::new();
            let (mut resting, returned_to_resting) = client_and_returned_reads(&broadcaster, false);
            let (mut subscribed, returned_to_subscribed) =
                client_and_returned_reads(&broadcaster, false);
            subscribed.subscribe(&[EventKind::Layout], None).unwrap();

            for _ in 0..2 {
                resting.list_panels().unwrap();
                let resting_before = returned_to_resting.load(Ordering::SeqCst);
                let subscribed_before = returned_to_subscribed.load(Ordering::SeqCst);
                wait_until("the poll of a subscribed connection", || {
                    returned_to_subscribed.load(Ordering::SeqCst) >= subscribed_before + 5
                });
                assert_eq!(returned_to_resting.load(Ordering::SeqCst), resting_before);
            }
        }

        #[cfg(unix)]
        #[test]
        fn a_notification_wakes_one_with_a_subscription_that_rests() {
            const READS_OF_A_TURN: usize = 1;
            let broadcaster = Broadcaster::new();
            let (mut resting, returned_to_resting) = client_and_returned_reads(&broadcaster, true);
            let (mut polling, returned_to_polling) = client_and_returned_reads(&broadcaster, false);
            resting.subscribe(&[EventKind::Layout], None).unwrap();
            polling.subscribe(&[EventKind::Output], None).unwrap();

            for closed in 1..=3 {
                let resting_before = returned_to_resting.load(Ordering::SeqCst);
                let polling_before = returned_to_polling.load(Ordering::SeqCst);
                wait_until("the poll of the other connection", || {
                    returned_to_polling.load(Ordering::SeqCst) >= polling_before + 5
                });
                let turned = returned_to_resting.load(Ordering::SeqCst) - resting_before;
                assert!(turned <= READS_OF_A_TURN, "{turned} reads at rest");

                broadcaster.broadcast_layout(Vec::new(), vec![closed]);
                let told = resting.next_notification(PATIENCE).unwrap();
                assert!(
                    matches!(
                        &told,
                        Some(Notification::Layout { removed_window_group_ids, .. })
                            if *removed_window_group_ids == [closed]
                    ),
                    "{told:?}"
                );
                resting.list_panels().unwrap();
            }
        }

        #[cfg(unix)]
        #[test]
        fn only_one_with_a_subscription_to_the_server_of_one_client_has_a_wake_pair() {
            let local = server();
            let of_one_client = server_of_one_client();
            let connect_to = |server: &ServerHandle| [(); 3].map(|()| connect(server.port()));
            let mut at_local = connect_to(&local);
            let mut at_one_client = connect_to(&of_one_client);
            for clients in [&mut at_local, &mut at_one_client] {
                clients[0].subscribe(&[EventKind::Layout], None).unwrap();
                for client in clients {
                    client.list_panels().unwrap();
                }
            }
            assert_eq!(local.broadcaster().wake_pairs(), 0);
            assert_eq!(of_one_client.broadcaster().wake_pairs(), 1);
        }

        fn config() -> ServerConfig {
            ServerConfig {
                port: 0,
                bind_addr: ServerConfig::DEFAULT_BIND_ADDR,
                token: "token".to_string(),
                allowed_scopes: ScopeSet::parse_list("read"),
                hello_deadline: PATIENCE,
                handshake_timeout: PATIENCE,
                max_connections: 32,
            }
        }

        fn server() -> ServerHandle {
            Server::start(config(), Arc::new(NoopBackend), Broadcaster::new()).unwrap()
        }

        fn server_of_one_client() -> ServerHandle {
            let (backend, broadcaster) = (Arc::new(NoopBackend), Broadcaster::new());
            Server::start_for_client("office".into(), config(), backend, broadcaster).unwrap()
        }

        fn twenty_clients_half_of_them_subscribed(server: &ServerHandle) -> Vec<Client> {
            let client = |number: usize| {
                let mut client = connect(server.port());
                if number.is_multiple_of(2) {
                    client.subscribe(&[EventKind::Layout], None).unwrap();
                }
                client
            };
            (0..20).map(client).collect()
        }

        #[test]
        fn twenty_of_them_end_before_the_grace_of_a_shutdown_begins() {
            for server in [server(), server_of_one_client()] {
                let _clients = twenty_clients_half_of_them_subscribed(&server);
                assert_eq!(server.control_connection_count(), 20);

                server.end_control_connections();
                wait_until("the end of every connection thread", || {
                    server.active_connection_count() == 0
                });
                assert_eq!(server.control_connection_count(), 0);
                assert!(!server.accept_thread.as_ref().unwrap().is_finished());
            }
        }

        #[test]
        fn twenty_of_them_end_with_the_server() {
            for server in [server(), server_of_one_client()] {
                let _clients = twenty_clients_half_of_them_subscribed(&server);
                let connections = server.connection_count.clone();
                assert_eq!(connections.load(Ordering::SeqCst), 20);

                drop(server);
                wait_until("the end of every connection thread", || {
                    connections.load(Ordering::SeqCst) == 0
                });
            }
        }

        #[test]
        fn one_that_announces_too_much_is_let_go_although_its_client_stays() {
            let server = server();
            let url = format!("ws://127.0.0.1:{}/", server.port());
            let (mut client, _) = tungstenite::connect(url).unwrap();
            let hello = serde_json::json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "noa.hello",
                "params": {"protocolVersion": PROTOCOL_VERSION, "token": "token", "scopes": []},
            });
            client.send(Message::Text(hello.to_string())).unwrap();
            assert!(
                client
                    .read()
                    .unwrap()
                    .into_text()
                    .unwrap()
                    .contains("result")
            );
            assert_eq!(server.active_connection_count(), 1);

            let mut header = vec![0x81, 0xff];
            header.extend((MAX_WS_FRAME_SIZE as u64 + 1).to_be_bytes());
            header.extend([0; 4]);
            io::Write::write_all(client.get_mut(), &header).unwrap();
            wait_until("the end of the connection", || {
                server.active_connection_count() == 0
            });
        }
    }

    #[cfg(unix)]
    mod raw_channels_at_rest {
        use super::*;
        use crate::client::{AttachClient, Client, ClientError};

        const PATIENCE: Duration = Duration::from_secs(30);

        #[derive(Default)]
        struct EchoBackend {
            outputs: Mutex<HashMap<PaneRef, crate::AttachOutputSender>>,
        }

        impl IpcBackend for EchoBackend {
            fn capabilities(&self) -> Vec<&'static str> {
                vec![CAPABILITY_ATTACH_ACKNOWLEDGE]
            }
            fn list_panels(&self) -> Arc<Vec<Panel>> {
                NoopBackend.list_panels()
            }
            fn get_text(
                &self,
                pane: PaneRef,
                source: crate::protocol::TextSource,
                max_bytes: usize,
            ) -> Result<crate::backend::TextResult, IpcError> {
                NoopBackend.get_text(pane, source, max_bytes)
            }
            fn get_grid(
                &self,
                pane: PaneRef,
                start_row: u64,
                row_count: u64,
            ) -> Result<crate::backend::GridResult, IpcError> {
                NoopBackend.get_grid(pane, start_row, row_count)
            }
            fn send_text(
                &self,
                pane: PaneRef,
                text: &str,
                paste: bool,
                require_paste_mode: bool,
                refuse_shell: bool,
            ) -> Result<(), IpcError> {
                NoopBackend.send_text(pane, text, paste, require_paste_mode, refuse_shell)
            }
            fn focus_pane(&self, pane: PaneRef) -> Result<(), IpcError> {
                NoopBackend.focus_pane(pane)
            }
            fn new_tab(
                &self,
                window: Option<crate::backend::WindowRef>,
            ) -> Result<PaneRef, IpcError> {
                NoopBackend.new_tab(window)
            }
            fn split(
                &self,
                pane: PaneRef,
                direction: crate::protocol::SplitDirection,
            ) -> Result<PaneRef, IpcError> {
                NoopBackend.split(pane, direction)
            }
            fn close_pane(&self, pane: PaneRef) -> Result<(), IpcError> {
                NoopBackend.close_pane(pane)
            }
            fn validate_attach(&self, _pane: PaneRef) -> Result<(), IpcError> {
                Ok(())
            }
            fn open_attach(
                &self,
                pane: PaneRef,
                _generation: u64,
                output: crate::AttachOutputSender,
            ) -> Result<AttachSeed, IpcError> {
                self.outputs.lock().unwrap().insert(pane, output);
                Ok(Vec::new().into())
            }
            fn write_attach(
                &self,
                pane: PaneRef,
                _generation: u64,
                bytes: &[u8],
            ) -> Result<(), IpcError> {
                let output = self.outputs.lock().unwrap()[&pane].clone();
                output
                    .send(bytes.to_vec())
                    .map_err(|_| IpcError::PaneClosed)
            }
        }

        struct Host {
            registry: AttachRegistry,
            server: ServerHandle,
        }

        impl Host {
            fn start() -> Self {
                let broadcaster = Broadcaster::new();
                let config = ServerConfig {
                    port: 0,
                    bind_addr: ServerConfig::DEFAULT_BIND_ADDR,
                    token: "token".to_string(),
                    allowed_scopes: ScopeSet::parse_list("read,attach"),
                    hello_deadline: ServerConfig::DEFAULT_HELLO_DEADLINE,
                    handshake_timeout: ServerConfig::DEFAULT_HANDSHAKE_TIMEOUT,
                    max_connections: 64,
                };
                let backend = Arc::new(EchoBackend::default());
                Self {
                    registry: broadcaster.attach_registry(),
                    server: Server::start(config, backend, broadcaster).unwrap(),
                }
            }

            fn client(&self) -> Client {
                let url = format!("ws://127.0.0.1:{}/", self.server.port());
                Client::connect(&url, "token", ScopeSet::parse_list("read,attach")).unwrap()
            }

            fn attach(&self, pane: PaneRef) -> (Client, AttachClient) {
                let mut client = self.client();
                let raw = if acknowledges(pane) {
                    let reservation = client
                        .reserve_attach_acknowledged_if_supported(pane, false)
                        .unwrap();
                    assert!(reservation.acknowledge);
                    client.open_reserved_attach(pane, &reservation).unwrap()
                } else {
                    client.attach(pane).unwrap()
                };
                self.wait_until_asleep(pane);
                (client, raw)
            }

            fn wait_until_asleep(&self, pane: PaneRef) {
                let deadline = Instant::now() + PATIENCE;
                while !self.registry.is_asleep(pane) {
                    assert!(Instant::now() < deadline, "pane {pane} never came to rest");
                    thread::yield_now();
                }
            }
        }

        fn acknowledges(pane: PaneRef) -> bool {
            pane.is_multiple_of(2)
        }

        fn next(raw: &mut AttachClient) -> Result<Vec<u8>, ClientError> {
            let deadline = Instant::now() + PATIENCE;
            loop {
                if let Some(bytes) = raw.poll_raw()? {
                    return Ok(bytes);
                }
                assert!(Instant::now() < deadline, "nothing came");
            }
        }

        #[test]
        fn twenty_of_them_turn_fewer_than_five_times_a_second_each() {
            let host = Host::start();
            let panes = 1..=20;
            let _attached: Vec<_> = panes.clone().map(|pane| host.attach(pane)).collect();
            let turns = || {
                panes
                    .clone()
                    .map(|pane| host.registry.activity_checks(pane))
            };

            let (began, before) = (Instant::now(), turns().collect::<Vec<_>>());
            thread::sleep(Duration::from_secs(1));
            let after = turns().collect::<Vec<_>>();
            let seconds = began.elapsed().as_secs_f64();
            for (before, after) in before.into_iter().zip(after) {
                assert!(before > 0);
                let rate = f64::from(after - before) / seconds;
                assert!(rate < 5.0, "{rate} turns a second");
            }
        }

        #[test]
        fn input_wakes_one_and_its_output_comes_back() {
            let host = Host::start();
            for pane in [1, 2] {
                let (_client, mut raw) = host.attach(pane);
                for key in [b"a", b"b"] {
                    raw.send_raw(key).unwrap();
                    assert_eq!(next(&mut raw).unwrap(), key);
                    host.wait_until_asleep(pane);
                }
            }
        }

        #[test]
        fn a_takeover_a_detach_and_a_shutdown_end_one() {
            for pane in [1, 2] {
                let host = Host::start();
                let (_former, mut raw) = host.attach(pane);
                let mut owner = host.client();
                let reservation = owner.reserve_attach_takeover(pane).unwrap();
                assert!(matches!(next(&mut raw), Err(ClientError::AttachTakenOver)));

                let mut raw = owner.open_reserved_attach(pane, &reservation).unwrap();
                host.wait_until_asleep(pane);
                owner.detach(pane).unwrap();
                assert!(next(&mut raw).is_err());

                let (_client, mut raw) = host.attach(pane);
                drop(host.server);
                assert!(next(&mut raw).is_err());
            }
        }
    }

    /// The wake-failure path (`stop_accept_thread` with an unreachable wake
    /// address, standing in for an exhausted fd table or filtered loopback)
    /// must still unblock the parked `accept()` — by force-closing the
    /// listening socket — and reap the thread within the bounded join,
    /// instead of logging and leaking it (the pre-hardening behavior).
    #[test]
    fn wake_failure_force_closes_the_listener_and_reaps_the_accept_thread() {
        let mut handle = Server::start(
            ServerConfig {
                port: 0,
                bind_addr: ServerConfig::DEFAULT_BIND_ADDR,
                token: "lifecycle-test-token".to_string(),
                allowed_scopes: ScopeSet::empty(),
                hello_deadline: ServerConfig::DEFAULT_HELLO_DEADLINE,
                handshake_timeout: ServerConfig::DEFAULT_HANDSHAKE_TIMEOUT,
                max_connections: ServerConfig::DEFAULT_MAX_CONNECTIONS,
            },
            Arc::new(NoopBackend),
            Broadcaster::new(),
        )
        .expect("server should bind an ephemeral loopback port");

        // A loopback port that refuses connections: bind an ephemeral
        // listener, note its port, and drop it before connecting.
        let dead_port = {
            let probe = TcpListener::bind("127.0.0.1:0").unwrap();
            probe.local_addr().unwrap().port()
        };
        let dead_addr =
            std::net::SocketAddr::new(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), dead_port);

        assert!(
            handle.stop_accept_thread(dead_addr),
            "wake failure must fall back to closing the listener so the \
             accept thread exits and joins within the bounded timeout"
        );
        // `Drop` runs after `accept_thread` was taken — a no-op second stop.
    }

    /// The normal shutdown path (reachable wake address) still reaps the
    /// thread — guarding the refactor of `Drop` into `stop_accept_thread`.
    #[test]
    fn normal_shutdown_wakes_and_reaps_the_accept_thread() {
        let mut handle = Server::start(
            ServerConfig {
                port: 0,
                bind_addr: ServerConfig::DEFAULT_BIND_ADDR,
                token: "lifecycle-test-token".to_string(),
                allowed_scopes: ScopeSet::empty(),
                hello_deadline: ServerConfig::DEFAULT_HELLO_DEADLINE,
                handshake_timeout: ServerConfig::DEFAULT_HANDSHAKE_TIMEOUT,
                max_connections: ServerConfig::DEFAULT_MAX_CONNECTIONS,
            },
            Arc::new(NoopBackend),
            Broadcaster::new(),
        )
        .expect("server should bind an ephemeral loopback port");
        let wake_addr = std::net::SocketAddr::new(handle.bind_addr(), handle.port());
        assert!(handle.stop_accept_thread(wake_addr));
    }

    #[test]
    fn releasing_the_last_slot_removes_the_ip_bookkeeping_entry() {
        let counts = Mutex::new(HashMap::new());
        let ip: IpAddr = "10.0.0.9".parse().unwrap();
        assert!(matches!(reserve_ip_slot(&counts, ip), IpSlot::Reserved(_)));
        release_ip_slot(&counts, ip);
        assert!(
            counts.lock().unwrap().is_empty(),
            "no idle per-IP entry should linger"
        );
    }

    fn hello_session() -> Session {
        Session {
            hello_done: false,
            header_authed: false,
            auth_failed: false,
            granted_scopes: ScopeSet::empty(),
            attach_authority: String::new(),
            attach_leases: HashMap::new(),
            backend_session: None,
            files: None,
        }
    }

    #[test]
    fn hello_returns_a_non_empty_instance_id_stable_across_connections() {
        let params = serde_json::json!({
            "protocolVersion": PROTOCOL_VERSION,
            "token": "tok",
            "scopes": ["read"],
        });
        let mut first = hello_session();
        let mut second = hello_session();
        let a = handle_hello(
            Value::from(1),
            params.clone(),
            "tok",
            ScopeSet::default_read_only(),
            &mut first,
            &NoopBackend,
        );
        let b = handle_hello(
            Value::from(2),
            params,
            "tok",
            ScopeSet::default_read_only(),
            &mut second,
            &NoopBackend,
        );
        let a: Value = serde_json::from_str(&a).unwrap();
        let b: Value = serde_json::from_str(&b).unwrap();
        let id_a = a["result"]["serverInstanceId"].as_str().unwrap();
        let id_b = b["result"]["serverInstanceId"].as_str().unwrap();
        assert_eq!(id_a.len(), 32);
        assert_eq!(id_a, id_b);
        assert_eq!(id_a, server_instance_id());
    }

    /// Asserts `params` is -32602 from [`parse_named_params`].
    fn assert_invalid_params<T: serde::de::DeserializeOwned>(params: Value) {
        match parse_named_params::<T>(params.clone()) {
            Ok(_) => panic!("{params} was accepted"),
            Err(fail) => assert_eq!(fail.code, ErrorCode::InvalidParams, "{params}"),
        }
    }

    /// Asserts serde alone binds the array `params` to `T` by position, and
    /// [`parse_named_params`] still rejects it.
    fn assert_by_position_rejected<T: serde::de::DeserializeOwned>(params: Value) {
        assert!(
            serde_json::from_value::<T>(params.clone()).is_ok(),
            "{params} no longer binds by position, so this case proves nothing"
        );
        assert_invalid_params::<T>(params);
    }

    /// Only `noa.updateSubscription` parses with [`parse_named_params`]; the
    /// other methods' by-position behaviour, `noa.subscribe` and
    /// `noa.unsubscribe` included, is pinned over the wire by
    /// `only_update_subscription_rejects_params_by_position` in
    /// `tests/server_tests.rs`.
    #[test]
    fn update_subscription_params_given_by_position_are_invalid_params() {
        use serde_json::json;
        assert_by_position_rejected::<UpdateSubscriptionParams>(json!(["1", [], null, null]));
        assert_by_position_rejected::<UpdateSubscriptionParams>(json!(["1"]));
        for scalar in [json!(null), json!("1"), json!(1), json!(true)] {
            assert_invalid_params::<UpdateSubscriptionParams>(scalar);
        }
    }

    #[test]
    fn update_subscription_params_given_by_name_still_parse() {
        use serde_json::json;
        let update: UpdateSubscriptionParams =
            parse_named_params(json!({ "subscriptionId": "1", "events": [], "paneIds": null }))
                .unwrap_or_else(|_| panic!("by-name params were rejected"));
        assert_eq!(update.subscription_id, WireId(1));
        assert_eq!(update.events, Some(vec![]));
        assert_eq!(update.pane_ids, Some(None));
    }
}
