//! Lossless raw PTY output tap used by the dedicated attach channel.
//!
//! This is intentionally separate from [`super::ipc_tap::IpcOutputTap`]:
//! `noa.output` is a lossy, throttled row-diff notification, while an attach
//! stream is byte-faithful: it disconnects when backpressure cannot clear, or
//! is repainted from a fresh seed when its viewer acknowledges output.

use std::num::NonZeroUsize;
use std::sync::Arc;

use parking_lot::Mutex;

use noa_grid::{AnswerColors, Terminal};
use noa_ipc::{AttachOutputSender, AttachSeed, HistoryPosition, Reseed, WireId};
use noa_pty::{ReadAhead, WriteGate};
use noa_vt::SharedParser;

use super::input_queue::{PtyInputQueue, QueueInputResult};

pub(super) const READ_AHEAD_WHILE_ACKNOWLEDGED_BYTES: NonZeroUsize =
    NonZeroUsize::new(512 * 1024).unwrap();

pub(super) trait RawAttachOutput: Send + Sync {
    fn repaints(&self) -> u64 {
        0
    }
    fn send_unless_repainted_since(&self, repaints: u64, bytes: Vec<u8>) -> bool;
    fn send_holding_the_program_unless_repainted_since(
        &self,
        repaints: u64,
        bytes: Vec<u8>,
    ) -> bool {
        self.send_unless_repainted_since(repaints, bytes)
    }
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

    fn send_unless_repainted_since(&self, repaints: u64, bytes: Vec<u8>) -> bool {
        self.0.send_unless_repainted_since(repaints, bytes).is_ok()
    }

    fn send_holding_the_program_unless_repainted_since(
        &self,
        repaints: u64,
        bytes: Vec<u8>,
    ) -> bool {
        self.0
            .send_holding_the_program_unless_repainted_since(repaints, bytes)
            .is_ok()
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
}

#[derive(Default)]
struct RawAttachState {
    closed: bool,
    newest_ended_generation: u64,
    heard_generation: Option<u64>,
    asks_taken_by: Option<u64>,
    active: Option<ActiveAttach>,
    bytes_of_an_unfinished_picture: Option<usize>,
    strings_no_repaint_restores: u64,
    may_be_inside_the_st_of_a_string_no_repaint_restores: bool,
    last_chunk_held_part_of_a_string_no_repaint_restores: bool,
    read_ahead: Option<ReadAhead>,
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

    fn limit_read_ahead(&self) {
        let Some(read_ahead) = &self.read_ahead else {
            return;
        };
        let active = self.active.as_ref();
        let is_acknowledged = active.is_some_and(|active| active.output.is_acknowledged());
        read_ahead.limit(is_acknowledged.then_some(READ_AHEAD_WHILE_ACKNOWLEDGED_BYTES));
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
    ) -> Result<AttachSeed, ()> {
        let output = Arc::new(ServerAttachOutput(output));
        let bytes = self.register_output_and_seed(generation, output, terminal)?;
        Ok(seed_at_the_present_position(bytes, terminal))
    }

    fn register_output(&self, generation: u64, output: Arc<dyn RawAttachOutput>) -> Result<(), ()> {
        let replaced = {
            let mut state = self.state.lock();
            if !state.admits(generation) {
                return Err(());
            }
            let replaced = state.active.replace(ActiveAttach { generation, output });
            state.limit_read_ahead();
            replaced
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
        self.register_output(generation, output)?;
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
        Ok(Reseed::Seed {
            seed: seed_at_the_present_position(bytes, terminal),
            cols: terminal.size.cols,
            rows: terminal.size.rows,
        })
    }

    pub(crate) fn control_read_ahead_of(&self, pty: &noa_pty::Pty) {
        let mut state = self.state.lock();
        state.read_ahead = Some(pty.read_ahead());
        state.limit_read_ahead();
    }

    pub(super) fn parser(&self) -> SharedParser {
        self.parser.clone()
    }

    /// Clone the currently active generation's sink. Called while the same
    /// Terminal lock that parsed the bytes is still held; sending happens
    /// only after that lock is released.
    pub(super) fn sink(&self, terminal: &Terminal, bytes: &[u8]) -> Option<RawAttachSink> {
        let mut state = self.state.lock();
        let ended = self.parser.strings_no_repaint_restores();
        let ended_before = std::mem::replace(&mut state.strings_no_repaint_restores, ended);
        let inside_an_st = self
            .parser
            .may_be_inside_the_st_of_a_string_no_repaint_restores();
        let inside_an_st_before = std::mem::replace(
            &mut state.may_be_inside_the_st_of_a_string_no_repaint_restores,
            inside_an_st,
        );
        let may_be_inside = self.parser.may_be_inside_a_string_no_repaint_restores();
        let holds_part_of_a_string = ended != ended_before
            || inside_an_st_before && bytes.first() == Some(&b'\\')
            || may_be_inside && self.parser.is_inside_a_string_no_repaint_restores();
        let follows_part_of_a_string = std::mem::replace(
            &mut state.last_chunk_held_part_of_a_string_no_repaint_restores,
            holds_part_of_a_string,
        );
        let active = state.active.clone()?;
        let unfinished = terminal.bytes_of_an_unfinished_picture();
        let unfinished_before =
            std::mem::replace(&mut state.bytes_of_an_unfinished_picture, unfinished);
        let holds_the_program = holds_part_of_a_string
            || follows_part_of_a_string
            || may_be_inside
            || terminal.stores_a_picture()
            || unfinished.is_some() && unfinished != unfinished_before;
        Some(RawAttachSink {
            generation: active.generation,
            repaints: active.output.repaints(),
            output: active.output,
            holds_the_program,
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
            let detached = state
                .active
                .take_if(|active| active.generation <= generation);
            state.limit_read_ahead();
            detached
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

    pub(crate) fn end_asks_before(&self, generation: u64, terminal: &mut Terminal) {
        let taken = &mut self.state.lock().asks_taken_by;
        if taken.take_if(|taker| *taker < generation).is_some() {
            terminal.set_serves_clipboard(true);
            terminal.set_answer_colors(None);
        }
    }

    pub(crate) fn note_heard(&self, generation: u64) {
        self.state.lock().heard_generation = Some(generation);
    }

    pub(crate) fn is_heard(&self, generation: u64) -> bool {
        self.state.lock().heard_generation == Some(generation)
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
        self.register_output(generation, output)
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

fn seed_at_the_present_position(bytes: Vec<u8>, terminal: &Terminal) -> AttachSeed {
    let position = terminal.history_position();
    let history = Some(HistoryPosition {
        space: WireId(position.space()),
        end: position.live_top() as u64,
    });
    AttachSeed { bytes, history }
}

fn title_sequence(title: &str) -> String {
    let title = title.replace(char::is_control, "");
    format!("\x1b]2;{title}\x1b\\")
}

pub(crate) struct TakenAsks {
    tap: RawAttachTap,
    generation: u64,
    colors: Arc<AnswerColors>,
}

impl TakenAsks {
    pub(crate) fn new(tap: RawAttachTap, generation: u64, colors: AnswerColors) -> Self {
        Self {
            tap,
            generation,
            colors: Arc::new(colors),
        }
    }

    pub(crate) fn hand_over(&self, terminal: &mut Terminal) {
        let mut state = self.tap.state.lock();
        if state.admits(self.generation) {
            state.asks_taken_by = Some(self.generation);
            terminal.set_serves_clipboard(false);
            terminal.set_answer_colors(Some(Arc::clone(&self.colors)));
        }
    }
}

impl std::fmt::Debug for TakenAsks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TakenAsks")
            .field("generation", &self.generation)
            .field("colors", &self.colors)
            .finish_non_exhaustive()
    }
}

impl PartialEq for TakenAsks {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}

impl Eq for TakenAsks {}

pub(super) struct RawAttachSink {
    generation: u64,
    repaints: u64,
    output: Arc<dyn RawAttachOutput>,
    holds_the_program: bool,
}

impl RawAttachSink {
    pub(super) fn send(self, tap: &RawAttachTap, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let bytes = bytes.to_vec();
        let is_taken = if self.holds_the_program {
            self.output
                .send_holding_the_program_unless_repainted_since(self.repaints, bytes)
        } else {
            self.output
                .send_unless_repainted_since(self.repaints, bytes)
        };
        if !is_taken {
            tap.detach(self.generation);
        }
    }
}
