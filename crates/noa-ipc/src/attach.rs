//! Attach lease registry and the lossless raw-output queue.
//!
//! `noa-app` supplies the authoritative terminal integration through
//! [`crate::backend::IpcBackend::open_attach`]. This module deliberately owns
//! no terminal state: the backend registers [`AttachOutputSender`] and builds
//! the synthetic seed under its own single terminal lock, then returns the
//! seed before the server performs any WebSocket writes.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex};
use rand::RngCore;

use crate::auth::constant_time_eq;
use crate::backend::PaneRef;
#[cfg(unix)]
use crate::rest::{Waker, Wakes, wake_pair};

/// One-time attach reservations expire quickly so an abandoned control RPC
/// cannot pin a pane indefinitely.
pub const ATTACH_TOKEN_TTL: Duration = Duration::from_secs(10);

/// A slow raw client may buffer at most 1 MiB of PTY output in userspace.
pub const ATTACH_OUTPUT_CAPACITY_BYTES: usize = 1024 * 1024;

/// Producers wait at most two seconds for a slow raw client before closing
/// the queue. Bytes already accepted into the queue remain ordered and may be
/// drained; no accepted byte is silently dropped.
pub const ATTACH_BACKPRESSURE_TIMEOUT: Duration = Duration::from_secs(2);

/// Payload bound for every raw attach Binary message. Keeping application
/// chunks well below both peers' 256 KiB WebSocket frame cap makes large
/// seeds, pastes, and PTY bursts independent of tungstenite fragmentation.
pub const ATTACH_BINARY_CHUNK_BYTES: usize = 64 * 1024;

/// Aggregate client-side seed cap. It covers the maximum valid two-screen
/// grid (2 × `MAX_RESIZE_CELLS`) even when every cell carries full RGB/SGR
/// state plus a full 64-codepoint combining tail — about 830 bytes of seed
/// per cell, ~1.7 GiB in all — while still bounding a peer that never sends
/// the seed terminator.
pub(crate) const MAX_ATTACH_SEED_BYTES: usize = 2 * 1024 * 1024 * 1024;

/// Generations must remain unique across `Server::start` cycles. A registry is
/// server-owned and therefore short-lived during config reload, while stale
/// connection guards may outlive that server and call into the same backend.
static NEXT_ATTACH_GENERATION: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LeaseIdentity {
    pub pane: PaneRef,
    pub generation: u64,
}

#[derive(Debug, Default)]
struct LeaseEnd {
    taken_over: AtomicBool,
    expired: AtomicBool,
    wakes: Mutex<Weak<OutputInner>>,
}

#[derive(Clone, Debug)]
pub(crate) struct AttachLease {
    pub identity: LeaseIdentity,
    end: Arc<LeaseEnd>,
}

impl AttachLease {
    pub fn was_taken_over(&self) -> bool {
        self.end.taken_over.load(Ordering::Acquire)
    }

    pub fn wake_at_its_end(&self, receiver: &AttachOutputReceiver) {
        *self.end.wakes.lock() = Arc::downgrade(&receiver.inner);
    }
}

impl PartialEq for AttachLease {
    fn eq(&self, other: &Self) -> bool {
        self.identity == other.identity
    }
}

pub(crate) struct AttachReservation {
    pub token: String,
    pub lease: AttachLease,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ReserveError {
    Conflict { holder: Option<String> },
    ServerStopped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AuthenticateError {
    Invalid,
    Expired,
}

enum LeasePhase {
    Reserved { token: String, expires_at: Instant },
    Active,
}

struct LeaseEntry {
    issuer: Arc<Issuer>,
    generation: u64,
    phase: LeasePhase,
    end: Arc<LeaseEnd>,
}

#[derive(Default)]
struct Issuer {
    client_name: Option<String>,
    stopped: AtomicBool,
}

#[derive(Default)]
struct RegistryState {
    panes: HashMap<PaneRef, LeaseEntry>,
    tokens: HashMap<String, PaneRef>,
    #[cfg(test)]
    activity_checks: HashMap<PaneRef, u32>,
}

/// Server-owned single-attach registry. Every mutation is generation-aware so
/// cleanup from an old socket cannot detach a newer connection for the pane.
#[derive(Clone, Default)]
pub(crate) struct AttachRegistry {
    state: Arc<Mutex<RegistryState>>,
    issuer: Arc<Issuer>,
}

impl AttachRegistry {
    pub fn for_server(&self, client_name: Option<String>) -> Self {
        AttachRegistry {
            state: self.state.clone(),
            issuer: Arc::new(Issuer {
                client_name,
                stopped: AtomicBool::new(false),
            }),
        }
    }

    pub fn stop(&self) -> Vec<LeaseIdentity> {
        let mut state = self.state.lock();
        self.issuer.stopped.store(true, Ordering::Relaxed);
        let released: Vec<LeaseIdentity> = state
            .panes
            .iter()
            .filter(|(_, entry)| Arc::ptr_eq(&entry.issuer, &self.issuer))
            .map(|(&pane, entry)| LeaseIdentity {
                pane,
                generation: entry.generation,
            })
            .collect();
        for identity in &released {
            remove_pane(&mut state, identity.pane);
        }
        released
    }

    pub fn reserve(&self, pane: PaneRef) -> Result<AttachReservation, ReserveError> {
        self.reserve_at(pane, Instant::now())
    }

    pub fn take_over(&self, pane: PaneRef) -> Result<AttachReservation, ReserveError> {
        self.grant_at(pane, Instant::now(), end_lease_for_takeover)
    }

    fn reserve_at(&self, pane: PaneRef, now: Instant) -> Result<AttachReservation, ReserveError> {
        self.grant_at(pane, now, |_, _| ())
    }

    fn grant_at(
        &self,
        pane: PaneRef,
        now: Instant,
        end_present_lease: impl FnOnce(&mut RegistryState, PaneRef),
    ) -> Result<AttachReservation, ReserveError> {
        let mut state = self.state.lock();
        if self.issuer.stopped.load(Ordering::Relaxed) {
            return Err(ReserveError::ServerStopped);
        }
        end_present_lease(&mut state, pane);
        cleanup_expired(&mut state, now);
        if let Some(present) = state.panes.get(&pane) {
            return Err(ReserveError::Conflict {
                holder: present.issuer.client_name.clone(),
            });
        }

        let generation = next_attach_generation();
        let token = loop {
            let candidate = random_token();
            if !state.tokens.contains_key(&candidate) {
                break candidate;
            }
        };
        let end = Arc::<LeaseEnd>::default();
        state.tokens.insert(token.clone(), pane);
        state.panes.insert(
            pane,
            LeaseEntry {
                issuer: self.issuer.clone(),
                generation,
                phase: LeasePhase::Reserved {
                    token: token.clone(),
                    expires_at: now + ATTACH_TOKEN_TTL,
                },
                end: end.clone(),
            },
        );

        Ok(AttachReservation {
            token,
            lease: AttachLease {
                identity: LeaseIdentity { pane, generation },
                end,
            },
        })
    }

    pub fn authenticate(&self, presented: &[u8]) -> Result<AttachLease, AuthenticateError> {
        self.authenticate_at(presented, Instant::now())
    }

    fn authenticate_at(
        &self,
        presented: &[u8],
        now: Instant,
    ) -> Result<AttachLease, AuthenticateError> {
        let mut state = self.state.lock();

        // The raw route is intentionally fixed (`/attach`), so the first
        // Binary frame is the only place the one-time secret is accepted.
        // Scan every outstanding token without an early return; a matching
        // token must not be observable through a HashMap lookup timing
        // difference. Tokens are all fixed-length 64-byte hex strings.
        let mut matched = None;
        for (token, &pane) in &state.tokens {
            if constant_time_eq(presented, token.as_bytes()) {
                matched = Some((token.clone(), pane));
            }
        }
        let Some((token, pane)) = matched else {
            cleanup_expired(&mut state, now);
            return Err(AuthenticateError::Invalid);
        };
        let Some(entry) = state.panes.get(&pane) else {
            state.tokens.remove(&token);
            return Err(AuthenticateError::Invalid);
        };
        if !Arc::ptr_eq(&entry.issuer, &self.issuer) {
            return Err(AuthenticateError::Invalid);
        }
        let expires_at = match &entry.phase {
            LeasePhase::Reserved { expires_at, .. } => *expires_at,
            LeasePhase::Active => return Err(AuthenticateError::Invalid),
        };
        let lease = AttachLease {
            identity: LeaseIdentity {
                pane,
                generation: entry.generation,
            },
            end: entry.end.clone(),
        };

        if now >= expires_at {
            expire_pane(&mut state, pane);
            return Err(AuthenticateError::Expired);
        }

        // Remove the token before activating the lease. A replay on another
        // `/attach` connection therefore cannot authenticate, even while the
        // first raw connection is still active.
        state.tokens.remove(&token);
        if let Some(entry) = state.panes.get_mut(&pane) {
            entry.phase = LeasePhase::Active;
        }
        Ok(lease)
    }

    pub fn release_pane(&self, pane: PaneRef) -> Option<LeaseIdentity> {
        let mut state = self.state.lock();
        let generation = state.panes.get(&pane)?.generation;
        remove_pane(&mut state, pane);
        Some(LeaseIdentity { pane, generation })
    }

    pub fn release_generation(&self, identity: LeaseIdentity) -> bool {
        let mut state = self.state.lock();
        let matches = state
            .panes
            .get(&identity.pane)
            .is_some_and(|entry| entry.generation == identity.generation);
        if matches {
            remove_pane(&mut state, identity.pane);
        }
        matches
    }

    /// Whether the backend has yet to hear that `lease` ended.
    pub fn release(&self, lease: &AttachLease) -> bool {
        self.release_generation(lease.identity) || lease.end.expired.load(Ordering::Acquire)
    }

    pub fn is_active(&self, identity: LeaseIdentity) -> bool {
        let state = self.state.lock();
        #[cfg(test)]
        let state = {
            let mut state = state;
            *state.activity_checks.entry(identity.pane).or_default() += 1;
            state
        };
        state.panes.get(&identity.pane).is_some_and(|entry| {
            entry.generation == identity.generation && matches!(entry.phase, LeasePhase::Active)
        })
    }

    /// `None` when `identity` does not own the pane's lease before
    /// `operation`, which then does not run, or no longer owns it after.
    pub fn with_current_lease<T>(
        &self,
        identity: LeaseIdentity,
        operation: impl FnOnce() -> T,
    ) -> Option<T> {
        if !self.is_current(identity) {
            return None;
        }
        let result = operation();
        self.is_current(identity).then_some(result)
    }

    fn is_current(&self, identity: LeaseIdentity) -> bool {
        let mut state = self.state.lock();
        cleanup_expired(&mut state, Instant::now());
        state
            .panes
            .get(&identity.pane)
            .is_some_and(|entry| entry.generation == identity.generation)
    }
}

#[cfg(all(test, unix))]
impl AttachRegistry {
    pub fn activity_checks(&self, pane: PaneRef) -> u32 {
        let state = self.state.lock();
        state.activity_checks.get(&pane).copied().unwrap_or(0)
    }

    pub fn is_asleep(&self, pane: PaneRef) -> bool {
        let state = self.state.lock();
        let connection = state
            .panes
            .get(&pane)
            .and_then(|entry| entry.end.wakes.lock().upgrade());
        connection.is_some_and(|connection| connection.state.lock().parked)
    }
}

fn next_attach_generation() -> u64 {
    // A hand-rolled CAS loop: `fetch_update` is deprecated and its
    // successor `try_update` is not stable on the 1.92 MSRV.
    let mut current = NEXT_ATTACH_GENERATION.load(Ordering::Relaxed);
    loop {
        let next = current.wrapping_add(1).max(1);
        match NEXT_ATTACH_GENERATION.compare_exchange_weak(
            current,
            next,
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            Ok(_) => return next,
            Err(actual) => current = actual,
        }
    }
}

fn cleanup_expired(state: &mut RegistryState, now: Instant) {
    let expired: Vec<PaneRef> = state
        .panes
        .iter()
        .filter_map(|(&pane, entry)| match entry.phase {
            LeasePhase::Reserved { expires_at, .. } if now >= expires_at => Some(pane),
            _ => None,
        })
        .collect();
    for pane in expired {
        expire_pane(state, pane);
    }
}

fn expire_pane(state: &mut RegistryState, pane: PaneRef) {
    if let Some(entry) = state.panes.get(&pane) {
        entry.end.expired.store(true, Ordering::Release);
    }
    remove_pane(state, pane);
}

fn end_lease_for_takeover(state: &mut RegistryState, pane: PaneRef) {
    if let Some(entry) = state.panes.get(&pane) {
        entry.end.taken_over.store(true, Ordering::Release);
    }
    remove_pane(state, pane);
}

fn remove_pane(state: &mut RegistryState, pane: PaneRef) {
    let Some(entry) = state.panes.remove(&pane) else {
        return;
    };
    if let LeasePhase::Reserved { token, .. } = entry.phase {
        state.tokens.remove(&token);
    }
    if let Some(connection) = entry.end.wakes.lock().upgrade() {
        connection.wake();
    }
}

fn random_token() -> String {
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    let mut token = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(token, "{byte:02x}");
    }
    token
}

struct OutputState {
    queue: VecDeque<Vec<u8>>,
    queued_bytes: usize,
    sender_count: usize,
    receiver_alive: bool,
    closed: bool,
    /// The receiver sleeps in [`AttachOutputReceiver::park`] and must be woken.
    #[cfg(unix)]
    parked: bool,
}

struct OutputInner {
    state: Mutex<OutputState>,
    readable: Condvar,
    writable: Condvar,
    /// `None` if the pair couldn't be created (fd exhaustion): the connection
    /// still works, paced by its socket read timeout.
    #[cfg(unix)]
    wake: Option<(Waker, Wakes)>,
}

impl OutputInner {
    /// Wake a parked receiver. The state lock (held by the caller) orders this
    /// against `park`'s check, so a wake can't be lost; a byte written just as
    /// `park` times out only causes one spurious return from the next `park`.
    #[cfg(unix)]
    fn wake_parked(&self, state: &mut OutputState) {
        if std::mem::take(&mut state.parked) {
            self.wake();
        }
    }

    #[cfg(not(unix))]
    fn wake_parked(&self, _state: &mut OutputState) {}

    #[cfg(unix)]
    fn wake(&self) {
        if let Some((waker, _)) = &self.wake {
            waker.wake();
        }
    }

    #[cfg(not(unix))]
    fn wake(&self) {}
}

/// Producer endpoint registered by the application raw tap. Cloning is
/// supported for implementations that need to move the sink between their IO
/// thread and pane registry without exposing the receiver.
pub struct AttachOutputSender {
    inner: Arc<OutputInner>,
}

impl Clone for AttachOutputSender {
    fn clone(&self) -> Self {
        self.inner.state.lock().sender_count += 1;
        AttachOutputSender {
            inner: self.inner.clone(),
        }
    }
}

impl AttachOutputSender {
    pub fn send(&self, bytes: Vec<u8>) -> Result<(), AttachOutputError> {
        self.send_timeout(bytes, ATTACH_BACKPRESSURE_TIMEOUT)
    }

    pub fn send_timeout(&self, bytes: Vec<u8>, timeout: Duration) -> Result<(), AttachOutputError> {
        if bytes.is_empty() {
            return Ok(());
        }
        if bytes.len() > ATTACH_OUTPUT_CAPACITY_BYTES {
            self.close();
            return Err(AttachOutputError::CapacityExceeded);
        }

        let deadline = Instant::now() + timeout;
        let mut state = self.inner.state.lock();
        loop {
            if state.closed || !state.receiver_alive {
                return Err(AttachOutputError::Closed);
            }
            if state.queued_bytes + bytes.len() <= ATTACH_OUTPUT_CAPACITY_BYTES {
                state.queued_bytes += bytes.len();
                state.queue.push_back(bytes);
                self.inner.readable.notify_one();
                self.inner.wake_parked(&mut state);
                return Ok(());
            }

            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero()
                || self
                    .inner
                    .writable
                    .wait_for(&mut state, remaining)
                    .timed_out()
            {
                state.closed = true;
                self.inner.readable.notify_all();
                self.inner.writable.notify_all();
                self.inner.wake_parked(&mut state);
                return Err(AttachOutputError::TimedOut);
            }
        }
    }

    pub fn close(&self) {
        let mut state = self.inner.state.lock();
        state.closed = true;
        self.inner.readable.notify_all();
        self.inner.writable.notify_all();
        self.inner.wake_parked(&mut state);
    }
}

impl Drop for AttachOutputSender {
    fn drop(&mut self) {
        let mut state = self.inner.state.lock();
        state.sender_count = state.sender_count.saturating_sub(1);
        if state.sender_count == 0 {
            state.closed = true;
            self.inner.readable.notify_all();
            self.inner.wake_parked(&mut state);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AttachOutputError {
    #[error("attach output receiver closed")]
    Closed,
    #[error("attach output exceeded the 1 MiB capacity")]
    CapacityExceeded,
    #[error("attach output remained backpressured until its deadline")]
    TimedOut,
}

pub(crate) struct AttachOutputReceiver {
    inner: Arc<OutputInner>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AttachTryRecvError {
    Empty,
    Closed,
}

impl AttachOutputReceiver {
    pub fn try_recv(&self) -> Result<Vec<u8>, AttachTryRecvError> {
        let mut state = self.inner.state.lock();
        if let Some(bytes) = state.queue.pop_front() {
            state.queued_bytes -= bytes.len();
            self.inner.writable.notify_all();
            return Ok(bytes);
        }
        if state.closed || state.sender_count == 0 {
            Err(AttachTryRecvError::Closed)
        } else {
            Err(AttachTryRecvError::Empty)
        }
    }

    /// Sleep until `socket` is readable or output is ready to drain, for at
    /// most `timeout`. Returns whether the socket should be read. Without a
    /// wake pair this returns `true` at once and the socket's read timeout
    /// paces the caller instead.
    #[cfg(unix)]
    pub fn park(&self, socket: std::os::fd::RawFd, timeout: Duration) -> bool {
        let Some((_, wakes)) = &self.inner.wake else {
            return true;
        };
        let until = {
            let mut state = self.inner.state.lock();
            if state.queue.is_empty() && !state.closed && state.sender_count != 0 {
                state.parked = true;
                Instant::now().checked_add(timeout)
            } else {
                Some(Instant::now())
            }
        };
        let is_readable = wakes.sleep(Some(socket), until);
        self.inner.state.lock().parked = false;
        is_readable
    }

    #[cfg(not(unix))]
    pub fn park(&self, _socket: (), _timeout: Duration) -> bool {
        true
    }
}

impl Drop for AttachOutputReceiver {
    fn drop(&mut self) {
        let mut state = self.inner.state.lock();
        state.receiver_alive = false;
        state.closed = true;
        self.inner.writable.notify_all();
    }
}

pub(crate) fn output_channel() -> (AttachOutputSender, AttachOutputReceiver) {
    let inner = Arc::new(OutputInner {
        state: Mutex::new(OutputState {
            queue: VecDeque::new(),
            queued_bytes: 0,
            sender_count: 1,
            receiver_alive: true,
            closed: false,
            #[cfg(unix)]
            parked: false,
        }),
        readable: Condvar::new(),
        writable: Condvar::new(),
        #[cfg(unix)]
        wake: wake_pair().ok(),
    });
    (
        AttachOutputSender {
            inner: inner.clone(),
        },
        AttachOutputReceiver { inner },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    mod park {
        use super::*;
        use std::io::Write as _;
        use std::os::fd::AsRawFd as _;
        use std::os::unix::net::UnixStream;

        const LONG: Duration = Duration::from_secs(5);

        /// Parks on a second thread, then runs `wake`; the park must return
        /// well before its timeout, reporting `socket_expected`.
        fn assert_wakes(
            wake: impl FnOnce(&AttachOutputSender, &mut UnixStream),
            socket_expected: bool,
        ) {
            let (sender, receiver) = output_channel();
            let (mut peer, socket) = UnixStream::pair().unwrap();
            let fd = socket.as_raw_fd();
            let parked = std::thread::spawn(move || {
                let start = Instant::now();
                let ready = receiver.park(fd, LONG);
                (ready, start.elapsed())
            });
            std::thread::sleep(Duration::from_millis(50));
            wake(&sender, &mut peer);
            let (ready, elapsed) = parked.join().unwrap();
            assert_eq!(ready, socket_expected);
            assert!(elapsed < LONG / 2, "park slept {elapsed:?}");
            drop(socket);
        }

        #[test]
        fn output_wakes_a_parked_receiver() {
            assert_wakes(|sender, _| sender.send(vec![1]).unwrap(), false);
        }

        #[test]
        fn closing_wakes_a_parked_receiver() {
            assert_wakes(|sender, _| sender.close(), false);
        }

        #[test]
        fn client_input_wakes_a_parked_receiver_and_reports_the_socket() {
            assert_wakes(|_, peer| peer.write_all(b"k").unwrap(), true);
        }

        #[test]
        fn dropping_the_last_sender_wakes_a_parked_receiver() {
            let (sender, receiver) = output_channel();
            let (_peer, socket) = UnixStream::pair().unwrap();
            let fd = socket.as_raw_fd();
            let parked = std::thread::spawn(move || {
                let start = Instant::now();
                receiver.park(fd, LONG);
                start.elapsed()
            });
            std::thread::sleep(Duration::from_millis(50));
            drop(sender);
            assert!(parked.join().unwrap() < LONG / 2);
        }

        #[test]
        fn park_returns_at_once_while_output_is_queued() {
            let (sender, receiver) = output_channel();
            let (_peer, socket) = UnixStream::pair().unwrap();
            sender.send(vec![1]).unwrap();
            let start = Instant::now();
            assert!(!receiver.park(socket.as_raw_fd(), LONG));
            assert!(start.elapsed() < LONG / 2);
        }

        #[test]
        fn park_times_out_when_nothing_happens() {
            let (_sender, receiver) = output_channel();
            let (_peer, socket) = UnixStream::pair().unwrap();
            let start = Instant::now();
            assert!(!receiver.park(socket.as_raw_fd(), Duration::from_millis(30)));
            assert!(start.elapsed() >= Duration::from_millis(25));
        }

        #[test]
        fn a_closed_peer_reports_the_socket_so_the_read_sees_eof() {
            let (_sender, receiver) = output_channel();
            let (peer, socket) = UnixStream::pair().unwrap();
            drop(peer);
            assert!(receiver.park(socket.as_raw_fd(), LONG));
        }

        #[test]
        fn whatever_ends_a_lease_ends_the_sleep_of_its_connection() {
            type End = fn(&AttachRegistry);
            let ends: [End; 3] = [
                |registry| assert_eq!(registry.stop().len(), 1),
                |registry| assert!(registry.take_over(7).is_ok()),
                |registry| assert!(registry.release_pane(7).is_some()),
            ];
            for end in ends {
                let registry = AttachRegistry::default();
                let token = registry.reserve(7).unwrap().token;
                let lease = registry.authenticate(token.as_bytes()).unwrap();
                let (_sender, receiver) = output_channel();
                let (_peer, socket) = UnixStream::pair().unwrap();
                lease.wake_at_its_end(&receiver);
                end(&registry);
                let start = Instant::now();
                assert!(!receiver.park(socket.as_raw_fd(), LONG));
                assert!(start.elapsed() < LONG / 2);
                assert!(!registry.is_active(lease.identity));
            }
        }
    }

    #[test]
    fn registry_enforces_single_attach_and_expiry_without_sleep() {
        let registry = AttachRegistry::default();
        let now = Instant::now();
        let first = registry.reserve_at(7, now).unwrap();
        assert!(matches!(
            registry.reserve_at(7, now),
            Err(ReserveError::Conflict { .. })
        ));

        assert_eq!(first.token.len(), 64);
        assert!(first.token.bytes().all(|byte| byte.is_ascii_hexdigit()));

        // The lease expires at the deadline, not one tick after it.
        assert_eq!(
            registry.authenticate_at(first.token.as_bytes(), now + ATTACH_TOKEN_TTL),
            Err(AuthenticateError::Expired)
        );
        let second = registry.reserve_at(7, now + ATTACH_TOKEN_TTL).unwrap();
        assert_ne!(first.token, second.token);
    }

    #[test]
    fn an_expired_reservation_is_still_released_to_the_backend() {
        let registry = AttachRegistry::default();
        let now = Instant::now();
        let expired = registry.reserve_at(7, now).unwrap().lease;
        let released = registry.reserve_at(8, now).unwrap().lease;
        assert!(registry.release(&released));
        assert!(!registry.release(&released));

        registry.reserve_at(9, now + ATTACH_TOKEN_TTL).unwrap();

        assert!(registry.release(&expired));
    }

    #[test]
    fn current_lease_operation_rejects_expired_and_released_generations() {
        let registry = AttachRegistry::default();
        let current = registry.reserve(7).unwrap();
        assert_eq!(
            registry.with_current_lease(current.lease.identity, || "owned"),
            Some("owned")
        );

        assert!(registry.release_generation(current.lease.identity));
        assert_eq!(
            registry.with_current_lease(current.lease.identity, || "stale"),
            None
        );

        let expired = registry
            .reserve_at(8, Instant::now() - ATTACH_TOKEN_TTL)
            .unwrap();
        assert_eq!(
            registry.with_current_lease(expired.lease.identity, || "expired"),
            None
        );
    }

    #[test]
    fn token_is_one_time_and_mismatch_does_not_identify_or_release_a_pane() {
        let registry = AttachRegistry::default();
        let reservation = registry.reserve(9).unwrap();
        assert_eq!(
            registry.authenticate(b"wrong"),
            Err(AuthenticateError::Invalid)
        );
        assert!(matches!(
            registry.reserve(9),
            Err(ReserveError::Conflict { .. })
        ));
        let identity = registry
            .authenticate(reservation.token.as_bytes())
            .unwrap()
            .identity;
        assert_eq!(
            registry.authenticate(reservation.token.as_bytes()),
            Err(AuthenticateError::Invalid)
        );
        assert!(registry.is_active(identity));
    }

    #[test]
    fn stale_generation_cleanup_cannot_release_a_new_lease() {
        let registry = AttachRegistry::default();
        let first = registry.reserve(3).unwrap();
        let first_id = registry
            .authenticate(first.token.as_bytes())
            .unwrap()
            .identity;
        assert!(registry.release_generation(first_id));

        let second = registry.reserve(3).unwrap();
        let second_id = registry
            .authenticate(second.token.as_bytes())
            .unwrap()
            .identity;
        assert!(!registry.release_generation(first_id));
        assert!(registry.is_active(second_id));
    }

    #[test]
    fn stopping_one_server_releases_its_leases_and_refuses_new_ones() {
        let stopped = AttachRegistry::default();
        let running = stopped.for_server(None);
        let reserved = stopped.reserve(1).unwrap().lease.identity;
        let active = stopped.reserve(2).unwrap();
        let active = stopped
            .authenticate(active.token.as_bytes())
            .unwrap()
            .identity;
        let other = running.reserve(3).unwrap();

        let mut released = stopped.stop();
        released.sort_by_key(|identity| identity.pane);
        assert_eq!(released, [reserved, active]);
        assert!(!stopped.is_active(active));
        assert!(matches!(
            stopped.reserve(1),
            Err(ReserveError::ServerStopped)
        ));

        assert!(running.reserve(1).is_ok());
        assert!(running.reserve(2).is_ok());
        assert_eq!(
            running.authenticate(other.token.as_bytes()),
            Ok(other.lease)
        );
    }

    #[test]
    fn a_lease_can_pass_to_another_server_while_its_operation_runs() {
        let stopped = AttachRegistry::default();
        let running = stopped.for_server(None);
        let old = stopped.reserve(1).unwrap().lease.identity;

        let mut new = None;
        let late = stopped.with_current_lease(old, || {
            assert_eq!(stopped.stop(), [old]);
            new = Some(running.reserve(1).unwrap());
        });

        assert_eq!(late, None);
        let new = new.unwrap();
        assert!(new.lease.identity.generation > old.generation);
        assert_eq!(running.authenticate(new.token.as_bytes()), Ok(new.lease));
    }

    #[test]
    fn byte_capacity_is_exact_and_timeout_closes_the_queue() {
        let (sender, receiver) = output_channel();
        sender
            .send_timeout(vec![1; ATTACH_OUTPUT_CAPACITY_BYTES], Duration::ZERO)
            .unwrap();
        assert_eq!(
            sender.send_timeout(vec![2], Duration::ZERO),
            Err(AttachOutputError::TimedOut)
        );
        assert_eq!(
            receiver.try_recv().unwrap().len(),
            ATTACH_OUTPUT_CAPACITY_BYTES
        );
        assert_eq!(receiver.try_recv(), Err(AttachTryRecvError::Closed));
    }

    #[test]
    fn separate_registries_issue_distinct_process_generations() {
        let first = AttachRegistry::default();
        let second = AttachRegistry::default();
        let first_reservation = first.reserve(7).unwrap();
        let second_reservation = second.reserve(7).unwrap();

        let first_identity = first
            .authenticate(first_reservation.token.as_bytes())
            .unwrap()
            .identity;
        let second_identity = second
            .authenticate(second_reservation.token.as_bytes())
            .unwrap()
            .identity;

        assert_ne!(first_identity.generation, second_identity.generation);
    }
}
