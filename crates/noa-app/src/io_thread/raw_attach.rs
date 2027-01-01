//! Lossless raw PTY output tap used by the dedicated attach channel.
//!
//! This is intentionally separate from [`super::ipc_tap::IpcOutputTap`]:
//! `noa.output` is a lossy, throttled row-diff notification, while an attach
//! stream is byte-faithful: it disconnects when backpressure cannot clear, or
//! is repainted from a fresh seed when its viewer acknowledges output.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::Mutex;

use noa_grid::Terminal;
use noa_ipc::{AttachDelivery, AttachOutputError, AttachOutputSender, Reseed};
use noa_pty::WriteGate;
use noa_vt::SharedParser;

use super::input_queue::{PtyInputQueue, QueueInputResult};

const READ_AHEAD_WHILE_ACKNOWLEDGED_BYTES: usize = 512 * 1024;

pub(super) trait RawAttachOutput: Send + Sync {
    fn repaints(&self) -> u64 {
        0
    }
    fn send_unless_repainted_since(
        &self,
        repaints: u64,
        bytes: Vec<u8>,
    ) -> Result<AttachDelivery, AttachOutputError>;
    fn is_acknowledged(&self) -> bool {
        false
    }
    fn resume_after_seed(&self, _seed_bytes: usize) -> bool {
        false
    }
    fn close(&self);
}

struct ServerAttachOutput(AttachOutputSender);

impl RawAttachOutput for ServerAttachOutput {
    fn repaints(&self) -> u64 {
        self.0.repaints()
    }

    fn send_unless_repainted_since(
        &self,
        repaints: u64,
        bytes: Vec<u8>,
    ) -> Result<AttachDelivery, AttachOutputError> {
        self.0.send_unless_repainted_since(repaints, bytes)
    }

    fn is_acknowledged(&self) -> bool {
        self.0.is_acknowledged()
    }

    fn resume_after_seed(&self, seed_bytes: usize) -> bool {
        self.0.resume_after_seed(seed_bytes).is_ok()
    }

    fn close(&self) {
        self.0.close();
    }
}

#[derive(Clone)]
struct ActiveAttach {
    generation: u64,
    output: Arc<dyn RawAttachOutput>,
    history_clears_seen: Arc<AtomicU64>,
}

#[derive(Default)]
struct RawAttachState {
    closed: bool,
    newest_ended_generation: u64,
    active: Option<ActiveAttach>,
}

impl RawAttachState {
    fn admits(&self, generation: u64) -> bool {
        !self.closed
            && generation > self.newest_ended_generation
            && self
                .active
                .as_ref()
                .is_none_or(|active| active.generation <= generation)
    }

    fn is_active(&self, generation: u64) -> bool {
        !self.closed
            && self
                .active
                .as_ref()
                .is_some_and(|active| active.generation == generation)
    }
}

/// Pane-owned raw attach state shared by the app backend and the PTY io
/// thread. The state mutex is never held while output can block.
#[derive(Clone)]
pub(crate) struct RawAttachTap {
    state: Arc<Mutex<RawAttachState>>,
    input_gate: WriteGate,
    parser: SharedParser,
}

impl Default for RawAttachTap {
    fn default() -> Self {
        Self {
            state: Arc::new(Mutex::new(RawAttachState::default())),
            input_gate: WriteGate::default(),
            parser: SharedParser::default(),
        }
    }
}

impl RawAttachTap {
    /// Install one server generation. The caller holds the pane's Terminal
    /// lock so registration and synthetic seed generation form one atomic
    /// boundary with the io thread's feed path.
    pub(crate) fn register_and_seed(
        &self,
        generation: u64,
        output: AttachOutputSender,
        terminal: &Terminal,
    ) -> Result<Vec<u8>, ()> {
        self.register_output_and_seed(generation, Arc::new(ServerAttachOutput(output)), terminal)
    }

    fn register_output(
        &self,
        generation: u64,
        output: Arc<dyn RawAttachOutput>,
        history_clears: u64,
    ) -> Result<(), ()> {
        let replaced = {
            let mut state = self.state.lock();
            if !state.admits(generation) {
                return Err(());
            }
            state.active.replace(ActiveAttach {
                generation,
                output,
                history_clears_seen: Arc::new(AtomicU64::new(history_clears)),
            })
        };
        if let Some(replaced) = replaced {
            replaced.output.close();
        }
        Ok(())
    }

    fn register_output_and_seed(
        &self,
        generation: u64,
        output: Arc<dyn RawAttachOutput>,
        terminal: &Terminal,
    ) -> Result<Vec<u8>, ()> {
        let pending = self.parser.pending_bytes().ok_or(())?;
        self.register_output(generation, output, terminal.history_clears())?;
        let mut seed = terminal.synthetic_seed();
        seed.extend_from_slice(&pending);
        Ok(seed)
    }

    pub(crate) fn reseed(&self, generation: u64, terminal: &Terminal) -> Result<Reseed, ()> {
        let active = self.state.lock().active.clone();
        let active = active
            .filter(|active| active.generation == generation)
            .ok_or(())?;
        let Some(pending) = self.parser.pending_bytes() else {
            return Ok(Reseed::TerminalIsInsideASequenceNoSeedCarries);
        };
        let mut bytes = terminal.compact_seed();
        bytes.extend_from_slice(title_sequence(&terminal.title).as_bytes());
        bytes.extend_from_slice(&pending);
        if !active.output.resume_after_seed(bytes.len()) {
            return Err(());
        }
        let clears = terminal.history_clears();
        Ok(Reseed::Seed {
            bytes,
            cols: terminal.size.cols,
            rows: terminal.size.rows,
            clears_history: active.history_clears_seen.swap(clears, Ordering::AcqRel) != clears,
        })
    }

    pub(crate) fn limit_read_ahead(&self, pty: &noa_pty::Pty) {
        let active = self.state.lock().active.clone();
        let is_acknowledged = active.is_some_and(|active| active.output.is_acknowledged());
        pty.limit_read_ahead(is_acknowledged.then_some(READ_AHEAD_WHILE_ACKNOWLEDGED_BYTES));
    }

    pub(super) fn parser(&self) -> SharedParser {
        self.parser.clone()
    }

    /// Clone the currently active generation's sink. Called while the same
    /// Terminal lock that parsed the bytes is still held; sending happens
    /// only after that lock is released.
    pub(super) fn sink(&self, terminal: &Terminal) -> Option<RawAttachSink> {
        let active = self.state.lock().active.clone()?;
        Some(RawAttachSink {
            generation: active.generation,
            repaints: active.output.repaints(),
            output: active.output,
            history_clears: terminal.history_clears(),
            history_clears_seen: active.history_clears_seen,
        })
    }

    /// Enqueue attach input only while `generation` is still active. Holding
    /// this short state lock through the nonblocking queue operation makes a
    /// stale socket unable to race a detach/new-generation transition.
    pub(crate) fn queue_input(
        &self,
        generation: u64,
        input: &PtyInputQueue,
        bytes: &[u8],
    ) -> Result<QueueInputResult, ()> {
        let state = self.state.lock();
        if !state.is_active(generation) {
            return Err(());
        }
        Ok(match input.reserve(bytes.into()) {
            Some(bytes) => input.queue_reserved(bytes.revocable_by(&self.input_gate, generation)),
            None => QueueInputResult::Dropped,
        })
    }

    /// Runs `apply` unless a newer generation has the pane, and lets none
    /// take it meanwhile. The caller holds the pane's Terminal lock, as for
    /// [`Self::register_and_seed`].
    pub(crate) fn apply_to_terminal<T>(
        &self,
        generation: u64,
        terminal: &mut Terminal,
        apply: impl FnOnce(&mut Terminal) -> T,
    ) -> Result<T, ()> {
        let state = self.state.lock();
        if !state.admits(generation) {
            return Err(());
        }
        Ok(apply(terminal))
    }

    pub(crate) fn hand_over(&self, successor: u64) {
        self.input_gate.revoke_before(successor);
        self.detach(successor - 1);
    }

    pub(crate) fn detach(&self, generation: u64) -> bool {
        let detached = {
            let mut state = self.state.lock();
            state.newest_ended_generation = state.newest_ended_generation.max(generation);
            state
                .active
                .take_if(|active| active.generation <= generation)
        };
        if let Some(detached) = detached {
            detached.output.close();
            true
        } else {
            false
        }
    }

    pub(crate) fn is_active(&self, generation: u64) -> bool {
        self.state.lock().is_active(generation)
    }

    pub(crate) fn is_available(&self) -> bool {
        !self.state.lock().closed
    }

    /// Permanently close this pane endpoint. Unlike `detach`, a later
    /// generation cannot register after pane teardown.
    pub(crate) fn shutdown(&self) {
        let active = {
            let mut state = self.state.lock();
            state.closed = true;
            state.active.take()
        };
        if let Some(active) = active {
            active.output.close();
        }
    }

    #[cfg(test)]
    pub(super) fn register_test(
        &self,
        generation: u64,
        output: Arc<dyn RawAttachOutput>,
    ) -> Result<(), ()> {
        self.register_output(generation, output, 0)
    }

    #[cfg(test)]
    pub(super) fn register_test_and_seed(
        &self,
        generation: u64,
        output: Arc<dyn RawAttachOutput>,
        terminal: &Terminal,
    ) -> Result<Vec<u8>, ()> {
        self.register_output_and_seed(generation, output, terminal)
    }
}

fn title_sequence(title: &str) -> String {
    let title = title.replace(char::is_control, "");
    format!("\x1b]2;{title}\x1b\\")
}

pub(super) struct RawAttachSink {
    generation: u64,
    repaints: u64,
    output: Arc<dyn RawAttachOutput>,
    history_clears: u64,
    history_clears_seen: Arc<AtomicU64>,
}

impl RawAttachSink {
    pub(super) fn send(self, tap: &RawAttachTap, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        match self
            .output
            .send_unless_repainted_since(self.repaints, bytes.to_vec())
        {
            Ok(AttachDelivery::Queued) => self
                .history_clears_seen
                .store(self.history_clears, Ordering::Release),
            Ok(AttachDelivery::LeftOut) => {}
            Err(_) => {
                tap.detach(self.generation);
            }
        }
    }
}
