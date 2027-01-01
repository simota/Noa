//! The writable end of a [`Pty`](crate::Pty).

use std::io::{self, Write};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, RecvError, Select, Sender, TryRecvError};
use parking_lot::{Mutex, MutexGuard};

/// How recently the last pty write must have completed for the writer
/// thread to spin-poll before parking. Mirrors the io thread's hot-traffic
/// spin (same rationale, same tail): during serialized query/reply traffic
/// the next reply is enqueued 20–40µs after the previous write, so a parked
/// wake (20–80µs of scheduler latency) would otherwise sit on every
/// round-trip's critical path. Human-typing rates never keep this window
/// hot, so an interactive-but-quiet pane parks exactly as before.
const HOT_SPIN_WINDOW: Duration = Duration::from_millis(2);
/// Upper bound on one pre-park spin; caps the wasted spin at the trailing
/// edge of a write burst.
const HOT_SPIN_BUDGET: Duration = Duration::from_micros(150);
/// A completed write at or under this size counts as interactive traffic
/// (keystrokes and query replies are a handful of bytes) and arms the hot
/// spin; bulk writes (large pastes) do not.
const HOT_SPIN_MAX_WRITE: usize = 256;

trait WriteBuffer: AsRef<[u8]> + Send {}

impl<T: AsRef<[u8]> + Send> WriteBuffer for T {}

pub const WRITE_BYTE_CAP: usize = 8 * 1024 * 1024;
pub const WRITE_MIN_CHARGE: usize = 1024;

/// One budget for user input and terminal replies, including in-flight writes.
#[derive(Clone, Default)]
pub struct PtyWriteBudget(Arc<AtomicUsize>);

struct WriteReservation {
    budget: PtyWriteBudget,
    charge: usize,
}

impl Drop for WriteReservation {
    fn drop(&mut self) {
        self.budget.0.fetch_sub(self.charge, Ordering::AcqRel);
    }
}

#[derive(Clone, Default)]
pub struct WriteGate {
    oldest_admitted_generation: Arc<Mutex<u64>>,
}

impl WriteGate {
    pub fn revoke_before(&self, generation: u64) {
        let mut oldest = self.oldest_admitted_generation.lock();
        *oldest = generation.max(*oldest);
    }
}

#[derive(Clone)]
struct WritePass {
    gate: WriteGate,
    generation: u64,
}

impl WritePass {
    fn hold_unless_revoked(&self) -> Option<MutexGuard<'_, u64>> {
        let oldest = self.gate.oldest_admitted_generation.lock();
        (self.generation >= *oldest).then_some(oldest)
    }
}

const PASTE_START: &[u8] = b"\x1b[200~";
const PASTE_END: &[u8] = b"\x1b[201~";

#[derive(Default)]
struct SentPaste {
    is_open: bool,
    pass: Option<WritePass>,
    tail: Vec<u8>,
}

impl SentPaste {
    fn record(&mut self, pass: Option<&WritePass>, written: &[u8]) {
        let mut sent = std::mem::take(&mut self.tail);
        sent.extend_from_slice(written);
        for marker in sent.windows(PASTE_START.len()) {
            if marker == PASTE_START {
                self.is_open = true;
                self.pass = pass.cloned();
            } else if marker == PASTE_END {
                self.is_open = false;
            }
        }
        self.tail = sent.split_off(sent.len().saturating_sub(PASTE_START.len() - 1));
    }

    fn is_cut_off(&self) -> bool {
        self.is_open
            && self
                .pass
                .as_ref()
                .is_some_and(|pass| pass.hold_unless_revoked().is_none())
    }
}

/// Keeps a byte reservation alive through upstream queues and the real write.
pub struct BudgetedWrite<T> {
    data: T,
    reservation: WriteReservation,
    pass: Option<WritePass>,
}

impl<T: AsRef<[u8]>> AsRef<[u8]> for BudgetedWrite<T> {
    fn as_ref(&self) -> &[u8] {
        self.data.as_ref()
    }
}

impl<T> BudgetedWrite<T> {
    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> BudgetedWrite<U> {
        BudgetedWrite {
            data: f(self.data),
            reservation: self.reservation,
            pass: self.pass,
        }
    }

    pub fn is_revocable(&self) -> bool {
        self.pass.is_some()
    }

    pub fn revocable_by(self, gate: &WriteGate, generation: u64) -> Self {
        BudgetedWrite {
            pass: Some(WritePass {
                gate: gate.clone(),
                generation,
            }),
            ..self
        }
    }
}

impl PtyWriteBudget {
    fn reserve_len(&self, len: usize) -> Option<WriteReservation> {
        let charge = len.max(WRITE_MIN_CHARGE);
        // A hand-rolled CAS loop: `fetch_update` is deprecated and its
        // successor `try_update` is not stable on the 1.92 MSRV.
        let mut current = self.0.load(Ordering::Acquire);
        loop {
            let next = current
                .checked_add(charge)
                .filter(|&next| next <= WRITE_BYTE_CAP)?;
            match self
                .0
                .compare_exchange_weak(current, next, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => break,
                Err(actual) => current = actual,
            }
        }
        Some(WriteReservation {
            budget: self.clone(),
            charge,
        })
    }

    pub fn reserve<T: AsRef<[u8]>>(&self, data: T) -> Result<BudgetedWrite<T>, T> {
        match self.reserve_len(data.as_ref().len()) {
            Some(reservation) => Ok(BudgetedWrite {
                data,
                reservation,
                pass: None,
            }),
            None => Err(data),
        }
    }
}

struct WriteRequest(BudgetedWrite<Box<dyn WriteBuffer>>);

impl AsRef<[u8]> for WriteRequest {
    fn as_ref(&self) -> &[u8] {
        self.0.data.as_ref().as_ref()
    }
}

/// A cloneable, sendable handle for writing input bytes to the PTY master.
///
/// Writes are queued to a dedicated writer thread rather than hitting the
/// master fd directly: a blocking `write_all` stalls whenever the child stops
/// reading stdin (the kernel tty input queue holds only ~1KB in raw mode on
/// macOS), and running that on the io read loop froze the pane — pty reads,
/// redraws, and resizes all stop — and could deadlock permanently once the
/// child also blocked writing output. Queueing keeps every caller
/// non-blocking; the single consumer preserves write order across clones.
#[derive(Clone)]
pub struct PtyWriter {
    tx: Sender<Option<WriteRequest>>,
    budget: PtyWriteBudget,
    stopped: Arc<AtomicBool>,
    #[cfg(unix)]
    wake: Arc<std::os::unix::net::UnixStream>,
}

impl PtyWriter {
    /// Spawn the writer thread that owns the master's write half. The thread
    /// exits when every `PtyWriter` clone is dropped (channel disconnect) or a
    /// write fails (child gone → EIO); a write blocked on a full tty input
    /// queue is unblocked by the child reading or by `Pty` shutdown, including
    /// when a descendant keeps the slave open after its parent exits.
    ///
    /// `poll_fd` is an owned dup of the pty master, required when the master
    /// description carries `O_NONBLOCK` (the reader's drain mode): a full tty
    /// input queue then surfaces as `WouldBlock` instead of blocking, and the
    /// thread parks in `poll(POLLOUT)` until the child drains it — the exact
    /// behavior a blocking `write_all` had, minus the busy error.
    pub(crate) fn spawn(
        mut writer: Box<dyn Write + Send>,
        #[cfg_attr(not(unix), allow(unused_variables))] poll_fd: Option<std::os::fd::OwnedFd>,
    ) -> io::Result<Self> {
        let (tx, rx) = crossbeam_channel::unbounded::<Option<WriteRequest>>();
        let stopped = Arc::new(AtomicBool::new(false));
        let thread_stopped = stopped.clone();
        #[cfg(unix)]
        let (cancel, wake) = std::os::unix::net::UnixStream::pair()?;
        std::thread::Builder::new()
            .name("noa-pty-writer".into())
            .spawn(move || {
                let mut last_write_at: Option<Instant> = None;
                let mut sent_paste = SentPaste::default();
                let mut write = |bytes: &[u8], pass: Option<&WritePass>| {
                    let written = write_all_pollout(
                        &mut writer,
                        &poll_fd,
                        bytes,
                        pass,
                        &thread_stopped,
                        #[cfg(unix)]
                        std::os::fd::AsRawFd::as_raw_fd(&cancel),
                    )?;
                    writer.flush()?;
                    io::Result::Ok(written)
                };
                while !thread_stopped.load(Ordering::Acquire) {
                    let request = match rx.try_recv() {
                        Ok(request) => request,
                        Err(TryRecvError::Disconnected) => return,
                        Err(TryRecvError::Empty) => {
                            // Hot-traffic spin before parking (see
                            // `HOT_SPIN_WINDOW`); cold falls straight
                            // through to the blocking recv as before.
                            let mut spun = None;
                            if last_write_at.is_some_and(|at| at.elapsed() < HOT_SPIN_WINDOW) {
                                let deadline = Instant::now() + HOT_SPIN_BUDGET;
                                while Instant::now() < deadline {
                                    if let Ok(request) = rx.try_recv() {
                                        spun = Some(request);
                                        break;
                                    }
                                    std::hint::spin_loop();
                                }
                            }
                            match spun {
                                Some(request) => request,
                                None => match recv_without_yielding(&rx) {
                                    Ok(request) => request,
                                    Err(_) => return,
                                },
                            }
                        }
                    };
                    let Some(request) = request else {
                        return;
                    };
                    let end_of_cut_off_paste: &[u8] = if sent_paste.is_cut_off() {
                        PASTE_END
                    } else {
                        &[]
                    };
                    let pass = request.0.pass.as_ref();
                    if let Err(err) = [(end_of_cut_off_paste, None), (request.as_ref(), pass)]
                        .into_iter()
                        .try_for_each(|(bytes, pass)| {
                            let written = write(bytes, pass)?;
                            sent_paste.record(pass, &bytes[..written]);
                            Ok::<_, io::Error>(())
                        })
                    {
                        if !thread_stopped.load(Ordering::Acquire) {
                            log::warn!("pty writer thread stopping: {err}");
                        }
                        return;
                    }
                    last_write_at =
                        (request.as_ref().len() <= HOT_SPIN_MAX_WRITE).then(Instant::now);
                }
            })?;
        Ok(Self {
            tx,
            budget: PtyWriteBudget::default(),
            stopped,
            #[cfg(unix)]
            wake: Arc::new(wake),
        })
    }

    /// Queue all bytes without blocking. WouldBlock means the shared byte
    /// budget is full; no prefix of this request was accepted.
    pub fn write(&self, data: &[u8]) -> io::Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let reservation = self.budget.reserve_len(data.len()).ok_or_else(queue_full)?;
        self.send(WriteRequest(BudgetedWrite {
            data: Box::new(Box::<[u8]>::from(data)),
            reservation,
            pass: None,
        }))
    }

    /// Queue an owned buffer without copying it. The complete value is kept
    /// alive until the writer thread finishes the corresponding `write_all`
    /// and flush, so wrappers may carry an upstream memory-budget reservation.
    pub fn write_owned<T>(&self, data: T) -> io::Result<()>
    where
        T: AsRef<[u8]> + Send + 'static,
    {
        let reserved = self.budget.reserve(data).map_err(|_| queue_full())?;
        self.write_reserved(reserved)
    }

    pub fn budget(&self) -> PtyWriteBudget {
        self.budget.clone()
    }

    pub fn write_reserved<T: AsRef<[u8]> + Send + 'static>(
        &self,
        data: BudgetedWrite<T>,
    ) -> io::Result<()> {
        if !Arc::ptr_eq(&self.budget.0, &data.reservation.budget.0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "reservation belongs to another pty",
            ));
        }
        if data.as_ref().len() > data.reservation.charge {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "write exceeds its reservation",
            ));
        }
        self.send(WriteRequest(
            data.map(|bytes| Box::new(bytes) as Box<dyn WriteBuffer>),
        ))
    }

    fn send(&self, request: WriteRequest) -> io::Result<()> {
        if self.stopped.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "pty writer stopped",
            ));
        }
        self.tx
            .send(Some(request))
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "pty writer thread stopped"))
    }

    /// Cancel queued writes and wake a writer parked on a full PTY. A slave
    /// held by a descendant must not retain reservations after the pane closes.
    pub(crate) fn shutdown(&self) {
        if self.stopped.swap(true, Ordering::AcqRel) {
            return;
        }
        let _ = self.tx.send(None);
        #[cfg(unix)]
        {
            let _ = (&*self.wake).write_all(&[1]);
        }
    }

    /// No-op for API symmetry: the writer thread flushes after every queued
    /// chunk.
    pub fn flush(&self) -> io::Result<()> {
        Ok(())
    }
}

/// `Receiver::recv` calls sched_yield(2) four times before it sleeps (crossbeam-channel 0.5.15,
/// `flavors/list.rs`), and macOS keeps a thread that yields off a busy core for up to 10 ms
/// each time, whatever arrives meanwhile. `Select::select` sleeps at once.
fn recv_without_yielding<T>(messages: &Receiver<T>) -> Result<T, RecvError> {
    let mut select = Select::new();
    select.recv(messages);
    select.select().recv(messages)
}

fn queue_full() -> io::Error {
    io::Error::new(io::ErrorKind::WouldBlock, "pty write byte budget exhausted")
}

/// `write_all` that tolerates a nonblocking master: on `WouldBlock` it parks
/// in `poll(POLLOUT)` on `poll_fd` until the child drains the tty input
/// queue, then resumes. Without a poll fd (non-unix, dup failure — in which
/// case `O_NONBLOCK` was never set and `WouldBlock` cannot occur) it behaves
/// exactly like `write_all`.
fn write_all_pollout(
    writer: &mut Box<dyn Write + Send>,
    #[cfg_attr(not(unix), allow(unused_variables))] poll_fd: &Option<std::os::fd::OwnedFd>,
    bytes: &[u8],
    pass: Option<&WritePass>,
    stopped: &AtomicBool,
    #[cfg(unix)] cancel: std::os::fd::RawFd,
) -> io::Result<usize> {
    let mut buf = bytes;
    while !buf.is_empty() {
        if stopped.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "pty writer stopped",
            ));
        }
        let result = {
            let held = pass.map(WritePass::hold_unless_revoked);
            if matches!(held, Some(None)) {
                break;
            }
            writer.write(buf)
        };
        match result {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "failed to write whole buffer",
                ));
            }
            Ok(n) => buf = &buf[n..],
            #[cfg(unix)]
            Err(e) if e.kind() == io::ErrorKind::WouldBlock && poll_fd.is_some() => {
                use std::os::fd::AsRawFd as _;
                if let Some(fd) = poll_fd
                    && !crate::reader::wait_ready_or_cancel(fd.as_raw_fd(), libc::POLLOUT, cancel)
                {
                    return Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "pty writer stopped",
                    ));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(bytes.len() - buf.len())
}

impl std::fmt::Debug for PtyWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PtyWriter").finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use crossbeam_channel::{Receiver, Sender, bounded};

    use super::*;

    struct BlockingWriter {
        entered: Sender<()>,
        release: Receiver<()>,
    }

    impl Write for BlockingWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let _ = self.entered.send(());
            self.release
                .recv()
                .map_err(|_| io::Error::other("release channel closed"))?;
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    struct TrackedBuffer {
        bytes: Box<[u8]>,
        dropped: Sender<()>,
    }

    impl AsRef<[u8]> for TrackedBuffer {
        fn as_ref(&self) -> &[u8] {
            &self.bytes
        }
    }

    impl Drop for TrackedBuffer {
        fn drop(&mut self) {
            let _ = self.dropped.send(());
        }
    }

    #[test]
    fn owned_buffer_lives_until_the_real_pty_write_finishes() {
        let (entered_tx, entered_rx) = bounded(1);
        let (release_tx, release_rx) = bounded(1);
        let (dropped_tx, dropped_rx) = bounded(1);
        let writer = PtyWriter::spawn(
            Box::new(BlockingWriter {
                entered: entered_tx,
                release: release_rx,
            }),
            None,
        )
        .unwrap();

        writer
            .write_owned(TrackedBuffer {
                bytes: b"guarded".to_vec().into_boxed_slice(),
                dropped: dropped_tx,
            })
            .unwrap();
        entered_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("writer should enter the real write");
        assert!(
            dropped_rx.try_recv().is_err(),
            "the owned wrapper was released before write_all completed"
        );

        release_tx.send(()).unwrap();
        dropped_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("the owned wrapper should release after the write");
    }

    #[test]
    fn replies_and_upstream_input_share_one_nonblocking_budget() {
        let writer = PtyWriter::spawn(Box::new(io::sink()), None).unwrap();
        let budget = writer.budget();
        let input = budget.reserve(vec![0; WRITE_BYTE_CAP]).ok().unwrap();
        assert_eq!(
            writer.write(b"reply").unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        assert_eq!(
            writer.write_owned(vec![1]).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        drop(input);
        assert_eq!(budget.0.load(Ordering::Acquire), 0);
        writer.write(b"reply").unwrap();
    }

    #[test]
    fn writer_failure_releases_queued_and_in_flight_reservations() {
        let (entered_tx, entered_rx) = bounded(1);
        let (release_tx, release_rx) = bounded(1);
        let writer = PtyWriter::spawn(
            Box::new(BlockingWriter {
                entered: entered_tx,
                release: release_rx,
            }),
            None,
        )
        .unwrap();
        let budget = writer.budget();
        writer.write(b"first").unwrap();
        entered_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        let remaining = budget
            .reserve(vec![0; WRITE_BYTE_CAP - WRITE_MIN_CHARGE])
            .ok()
            .unwrap();
        writer.write_reserved(remaining).unwrap();
        assert_eq!(
            writer.write(b"reply").unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        drop(release_tx); // Force the real write to fail.
        let deadline = Instant::now() + Duration::from_secs(1);
        while budget.0.load(Ordering::Acquire) != 0 && Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert_eq!(budget.0.load(Ordering::Acquire), 0);
        assert_eq!(
            writer.write(b"after failure").unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
        assert_eq!(budget.0.load(Ordering::Acquire), 0);
    }

    #[cfg(unix)]
    struct FullSocket {
        stream: std::os::unix::net::UnixStream,
        blocked: Sender<()>,
    }

    #[cfg(unix)]
    impl Write for FullSocket {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let result = self.stream.write(bytes);
            if result
                .as_ref()
                .is_err_and(|e| e.kind() == io::ErrorKind::WouldBlock)
            {
                let _ = self.blocked.try_send(());
            }
            result
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[cfg(unix)]
    fn socket_writer() -> (PtyWriter, Receiver<()>, std::os::unix::net::UnixStream) {
        let (stream, peer) = std::os::unix::net::UnixStream::pair().unwrap();
        stream.set_nonblocking(true).unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let fd = stream.try_clone().unwrap().into();
        let (blocked, is_blocked) = bounded(1);
        let writer = PtyWriter::spawn(Box::new(FullSocket { stream, blocked }), Some(fd)).unwrap();
        (writer, is_blocked, peer)
    }

    #[cfg(unix)]
    fn read_until(peer: &mut std::os::unix::net::UnixStream, end: &[u8]) -> Vec<u8> {
        let mut received = Vec::new();
        let mut chunk = [0; 65536];
        while !received.ends_with(end) {
            let count = io::Read::read(peer, &mut chunk).unwrap();
            assert!(count > 0);
            received.extend_from_slice(&chunk[..count]);
        }
        received
    }

    #[cfg(unix)]
    fn write_for(writer: &PtyWriter, gate: &WriteGate, generation: u64, bytes: Vec<u8>) {
        let reserved = writer.budget().reserve(bytes).ok().unwrap();
        writer
            .write_reserved(reserved.revocable_by(gate, generation))
            .unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn a_revoked_write_stops_where_it_is_and_later_writers_follow_a_closed_paste() {
        let (writer, is_blocked, mut peer) = socket_writer();
        let gate = WriteGate::default();
        let paste = [PASTE_START, &[b'a'; WRITE_BYTE_CAP / 2]].concat();
        write_for(&writer, &gate, 1, paste.clone());
        write_for(&writer, &gate, 1, b"rest".to_vec());
        is_blocked.recv_timeout(Duration::from_secs(30)).unwrap();

        gate.revoke_before(2);
        writer.write(b"local").unwrap();
        write_for(&writer, &gate, 2, b"owner".to_vec());

        let received = read_until(&mut peer, b"localowner");
        let kept = received
            .strip_suffix(&[PASTE_END, b"localowner"].concat()[..])
            .expect("the paste was left open");
        assert!(paste.starts_with(kept));
        assert!(kept.len() < paste.len());
    }

    #[test]
    #[cfg(unix)]
    fn a_paste_is_closed_once_and_only_when_it_was_revoked_while_open() {
        let (writer, _is_blocked, mut peer) = socket_writer();
        let gate = WriteGate::default();
        write_for(&writer, &gate, 1, b"\x1b[20".to_vec());
        write_for(&writer, &gate, 1, b"0~first half".to_vec());
        read_until(&mut peer, b"first half");
        writer.write(b"reply").unwrap();
        assert_eq!(read_until(&mut peer, b"reply"), b"reply");

        gate.revoke_before(2);
        write_for(&writer, &gate, 1, b"second half\x1b[201~".to_vec());
        write_for(&writer, &gate, 2, b"owner".to_vec());
        write_for(&writer, &gate, 2, b"typed".to_vec());
        assert_eq!(read_until(&mut peer, b"typed"), b"\x1b[201~ownertyped");

        write_for(&writer, &gate, 2, b"\x1b[200~whole\x1b[201~".to_vec());
        read_until(&mut peer, PASTE_END);
        gate.revoke_before(3);
        write_for(&writer, &gate, 3, b"next".to_vec());
        assert_eq!(read_until(&mut peer, b"next"), b"next");
    }

    #[test]
    #[cfg(unix)]
    fn shutdown_releases_bytes_even_when_a_peer_keeps_the_slave_open() {
        let (mut stream, _held_peer) = std::os::unix::net::UnixStream::pair().unwrap();
        stream.set_nonblocking(true).unwrap();
        // Fill the kernel buffer first so cancellation must wake POLLOUT,
        // rather than merely discard a request the worker has not started.
        loop {
            match stream.write(&[0; 65536]) {
                Ok(n) => assert!(n > 0),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) => panic!("fill socket: {error}"),
            }
        }
        let fd = stream.try_clone().unwrap().into();
        let (blocked, entered) = bounded(1);
        let writer = PtyWriter::spawn(Box::new(FullSocket { stream, blocked }), Some(fd)).unwrap();
        let budget = writer.budget();
        writer.write_owned(vec![0; WRITE_BYTE_CAP]).unwrap();
        entered.recv_timeout(Duration::from_secs(1)).unwrap();
        writer.shutdown();
        let deadline = Instant::now() + Duration::from_secs(1);
        while budget.0.load(Ordering::Acquire) != 0 && Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert_eq!(budget.0.load(Ordering::Acquire), 0);
        assert_eq!(
            writer.write(b"late").unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
    }
}
