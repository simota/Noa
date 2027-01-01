//! [`Terminal`] — the top-level state model. Implements [`noa_vt::Handler`],
//! dispatching parsed operations onto the active [`Screen`] and queuing report
//! replies (DA/DSR) for the pty writer.

mod handler;
mod kitty_graphics;
mod reports;
mod seed;
mod terminfo;

use std::collections::{HashMap, VecDeque};
use std::hash::{BuildHasher, RandomState};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use crate::cell::{Cell, Hyperlink, HyperlinkId, Row};
use crate::charset::CharsetState;
use crate::cursor::CursorStyle;
use crate::kitty::ImageStore;
use crate::kitty_keyboard::KittyKeyboard;
use crate::modes::ModeState;
use crate::osc::{
    Notification, Osc52Policy, ProgressCue, ProgressUpdate, PromptClickEvents, TerminalColors,
    TerminalProgress,
};
use crate::screen::Screen;
use crate::search::SearchMatch;
use crate::selection::SelectionPoint;
use crate::snapshot::{HistoryPage, HistoryRows, ScrollbackSnapshot, ScrollbackSnapshotInput};
use noa_core::{GridSize, Point};
use noa_vt::{EraseDisplay, SgrAttr};

/// Cap on the `XTWINOPS` title stack (`CSI 22/23 t`), mirroring the
/// unbounded-growth guardrails already used for `Screen::scrollback` and the
/// parser's `MAX_OSC_BYTES`/`MAX_PARAMS`. The oldest entry is evicted first.
const TITLE_STACK_CAP: usize = 64;

/// Longest window title kept, in bytes. Titles are cloned onto the title
/// stack, so an unbounded title lets output pin `TITLE_STACK_CAP` × the
/// longest title; no tab or window bar can show more anyway.
pub(crate) const MAX_TITLE_BYTES: usize = 4096;

/// Cap on queued desktop notifications (OSC 9 / OSC 777) awaiting drain by the
/// app layer. A misbehaving program can emit these faster than the main thread
/// consumes them; the oldest entry is evicted first, same as the title stack.
const NOTIFICATION_QUEUE_CAP: usize = 32;

/// Cap on distinct OSC 8 hyperlinks. Cells (including scrollback rows) store
/// indices into the registry, so entries can never be evicted safely; once the
/// cap is hit, further *new* links print as plain text instead. This bounds
/// memory against a program streaming unique URIs forever.
pub(crate) const HYPERLINK_REGISTRY_CAP: usize = 8192;
const _: () = assert!(HYPERLINK_REGISTRY_CAP < u16::MAX as usize);

/// Cap on recorded OSC 133 shell marks. Marks whose rows scrolled out of
/// trimmed history are useless (`scroll_to_prompt` skips them), so those are
/// pruned first; if every mark is still reachable, the oldest is evicted.
pub(crate) const SHELL_MARK_CAP: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HistoryPosition {
    space: u64,
    live_top: usize,
}

impl HistoryPosition {
    pub const fn space(self) -> u64 {
        self.space
    }

    pub const fn live_top(self) -> usize {
        self.live_top
    }
}

pub struct Terminal {
    pub primary: Screen,
    /// Alternate screen — populated in inc≥2.
    pub alt: Option<Screen>,
    pub active_is_alt: bool,
    /// Generation of the active screen's coordinate space. Advanced whenever
    /// a control sequence switches or replaces the active [`Screen`], including
    /// a round trip through a retained alternate screen.
    screen_generation: u64,
    /// Opaque generation for IPC grid coordinates. Automatic scrollback
    /// eviction keeps this stable because `rows_evicted` preserves surviving
    /// row numbers. Operations that rebuild or collapse the coordinate space
    /// advance it so remote clients can discard every cached row atomically.
    grid_coordinate_generation: u64,
    pub modes: ModeState,
    /// G0/G1 designation + active (GL) slot for `SCS`/`SO`/`SI`.
    charset: CharsetState,
    /// The last printed character as shown and as received, when a
    /// character set mapped it (`│` from `x`), for REP. `None` when the
    /// last print was not mapped.
    rep_source: Option<(char, char)>,
    /// Whether the bytes being fed are a synthetic seed
    /// ([`Self::synthetic_seed`]). The seed-only controls (cell writes,
    /// default cursor style, REP character) act only then: from a program's
    /// output they would bypass printing or override the user's configured
    /// cursor style.
    seed_input: bool,
    /// Window title from OSC 0/2 (stored; unused by the inc-1 renderer).
    pub title: String,
    /// The cwd a title set by OSC 0/2 is bound to — a staleness fingerprint.
    /// A title set within the current prompt cycle binds to the cwd reported at
    /// the *end* of that cycle (the next OSC 7), so intra-prompt ordering of the
    /// title and cwd hooks does not matter (see [`Self::title_set_since_cwd_report`]).
    /// When the live cwd later diverges from this, the shell set the title for a
    /// directory it has since left (a stale startup title), so the tab-title
    /// resolver discounts it (tab-title REQ-TTL-5).
    pub title_cwd: Option<String>,
    /// Whether an OSC 0/2 title was set since the last OSC 7 cwd report. While
    /// set, the next cwd report re-binds [`Self::title_cwd`] to that report's
    /// cwd, so a title emitted *before* its prompt's cwd hook still fingerprints
    /// the correct (post-hook) directory.
    title_set_since_cwd_report: bool,
    /// Current working directory reported by OSC 7 as a decoded absolute path.
    pub cwd: Option<String>,
    /// OSC 8 hyperlink registry. Cells store indices into this table.
    pub hyperlinks: Vec<Hyperlink>,
    /// Reverse lookup for [`Self::hyperlinks`] so repeated OSC 8 sequences
    /// with the same target dedupe in O(1) instead of a linear registry scan:
    /// [`Self::hyperlink_hasher`]'s hash of a link's URI and id → its index.
    /// Keyed by the hash rather than an owned `Hyperlink`, so a link already
    /// registered is found from the sequence's bytes without copying them.
    hyperlink_index: HashMap<u64, usize>,
    /// Randomly keyed, like `HashMap`'s own, so output can't aim at
    /// collisions (they stay correct either way, just slower).
    hyperlink_hasher: RandomState,
    /// OSC 133 shell integration marks recorded at cursor positions, oldest
    /// first. A deque so evicting the oldest mark at [`SHELL_MARK_CAP`] is
    /// O(1) rather than a whole-buffer shift on every mark recorded once a
    /// long-lived shell session has filled it.
    pub shell_marks: VecDeque<ShellIntegrationMark>,
    /// Dynamic colors set through safe OSC 4/10/11/12 sequences.
    pub colors: TerminalColors,
    answer_colors: Option<Arc<crate::AnswerColors>>,
    /// Policy for OSC 52 clipboard writes/queries.
    pub osc52_policy: Osc52Policy,
    /// Whether DECRQCRA may report screen checksums, and XTCHECKSUM change
    /// how they are computed (`vt-xt-checksum-report`).
    pub xt_checksum_report: bool,
    /// The checksum variant RIS and DECSTR restore (`vt-xt-checksum-extension`).
    default_xt_checksum: crate::XtChecksumFlags,
    /// The checksum variant DECRQCRA uses, as XTCHECKSUM last set it.
    xt_checksum: crate::XtChecksumFlags,
    /// Glyph Protocol registrations (`ESC _ 25a1 ; r … ST`).
    pub(crate) glyph_glossary: crate::glyph_protocol::Glossary,
    /// Whether `CSI 21 t` may report the window title (`title-report`).
    /// Off by default, matching Ghostty: the reply echoes program-settable
    /// text (OSC 0/2) back into the pty as input — an injection vector.
    pub title_report: bool,
    /// Where a double-clicked word ends (`selection-word-chars`).
    pub word_boundaries: crate::WordBoundaries,
    /// `scrollback-compression`: compress idle scrollback pages on
    /// [`Terminal::trim_memory`] (Ghostty 1.4.0 default on).
    pub scrollback_compression: bool,
    /// XTMODKEYS modifyOtherKeys is at level 2 (`CSI > 4 ; 2 m`), matching
    /// Ghostty's `modify_other_keys_2` flag. Levels 0/1 clear it.
    pub modify_other_keys_2: bool,
    /// Whether the host window may be visible (Ghostty's `flags.visible`).
    /// Unknown visibility counts as visible; see [`Terminal::set_visible`].
    visible: bool,
    pub size: GridSize,
    keeps_view_on_resize: bool,
    /// Bytes the terminal must write back to the pty (query replies).
    pub pending_writes: Vec<u8>,
    /// Whether [`Self::take_pending_writes`] may return terminal-generated
    /// replies. Remote replica terminals disable this because the server-side
    /// terminal remains the sole reply authority.
    reply_writes_enabled: bool,
    /// Text payloads accepted by OSC 52 and ready for the app clipboard layer.
    pub pending_clipboard_writes: Vec<String>,
    /// OSC 52 clipboard *read* requests (`OSC 52;<t>;?`) the policy allowed.
    /// Each entry is the selection target to echo in the reply (e.g. `"c"`).
    /// The grid can't read the system clipboard, so the app layer fulfills
    /// these and writes the base64 reply back to the pty.
    pub pending_clipboard_reads: Vec<String>,
    /// OSC 5522 reads and committed writes for the app to complete; see
    /// [`Terminal::take_pending_kitty_clipboard`].
    pending_kitty_clipboard: Vec<crate::kitty_clipboard::KittyClipboardRequest>,
    /// OSC 5522 grants and the open write transaction.
    kitty_clipboard: crate::kitty_clipboard::KittyClipboardState,
    serves_clipboard: bool,
    /// `clipboard-write-limit-bytes` for OSC 5522 writes (`None`: unlimited).
    /// A write takes the value in effect when it begins.
    pub kitty_clipboard_write_limit: Option<usize>,
    /// Desktop notifications requested via OSC 9 / OSC 777, awaiting drain by
    /// [`Terminal::take_pending_notifications`]. Bounded at
    /// [`NOTIFICATION_QUEUE_CAP`]; the oldest is evicted on overflow.
    pending_notifications: VecDeque<Notification>,
    pending_agent_status: Option<Option<crate::AgentStatus>>,
    /// Agent-status reports since the last drain. `pending_agent_status`
    /// keeps only the latest, so this is what tells an orchestrator that two
    /// reports arrived in one batch (agent-orchestration D1, `Panel.agent.seq`).
    pending_agent_reports: u64,
    /// Whether the latest agent-status report (OSC 7501 or `777;noa-agent`)
    /// says the agent waits on an approval or an answer. Unlike
    /// `pending_agent_status` it is not drained, so a screen scan can ask.
    agent_awaits_answer: bool,
    /// Whether the last `OSC 7501` report was working/blocked, so a following
    /// `idle` reads as "response ended" rather than a fresh program's idle.
    program_status_active: bool,
    /// Program Resume reports since the last drain, oldest first: each is
    /// authenticated on its own, so a later one must not displace an earlier.
    pending_program_resumes: Vec<crate::ProgramResumeReport>,
    /// `OSC 22` pointer shape name (a CSS `cursor` / X11 cursor name, as
    /// Ghostty accepts); `None` is the terminal's default pointer.
    mouse_shape: Option<String>,
    mouse_shape_changed: bool,
    /// XTSHIFTESCAPE override; `None` uses the application's configured default.
    pub mouse_shift_capture: Option<bool>,
    /// Current `OSC 9;4` task state and its last-write-wins app-layer delta.
    progress: Option<TerminalProgress>,
    pending_progress_update: Option<ProgressUpdate>,
    /// Last one-shot transition cue in the current feed. A trailing Clear does
    /// not erase it, while a later completion/error replaces an earlier cue so
    /// retry order is preserved.
    pending_progress_cue: Option<ProgressCue>,
    /// Set by `BEL` (`0x07`); drained by [`Terminal::take_pending_bell`].
    pending_bell: bool,
    /// The `CSI 8 t` requests in the current feed, merged per axis; drained
    /// by [`Terminal::take_pending_window_resize`].
    pending_window_resize: Option<WindowResizeRequest>,
    /// Cell size in pixels, from the last `noa-app` pixel-metrics update.
    /// Zero until the first resize (`CSI 16 t`).
    cell_width_px: u32,
    cell_height_px: u32,
    /// Text-area (grid content) size in pixels. Zero until the first resize
    /// (`CSI 14 t`).
    text_area_width_px: u32,
    text_area_height_px: u32,
    /// `XTWINOPS` window-title stack (`CSI 22/23 t`), window-title only —
    /// icon-title variants (`Ps[1] == 1`) are unsupported and no-op. Each entry
    /// carries the title *and* its staleness fingerprint ([`Self::title_cwd`]),
    /// so a popped title is judged fresh against the cwd it was pushed at rather
    /// than a later title's cwd.
    title_stack: VecDeque<(String, Option<String>)>,
    /// Cursor style DECSCUSR 0 (`Default`) resets to. Seeded from
    /// `CursorStyle::default()`; `noa-app` overrides it from `cursor-style`.
    default_cursor_style: CursorStyle,
    /// Kitty keyboard protocol progressive-enhancement flag stacks (per screen).
    kitty_keyboard: KittyKeyboard,
    /// Kitty graphics image store (screen-independent; placements live on the
    /// screens). Owns decoded RGBA data and the global byte quota.
    pub kitty_images: ImageStore,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellIntegrationMarkKind {
    PromptStart,
    InputStart,
    CommandStart,
    CommandEnd,
}

/// A program's `CSI 8 ; rows ; cols t` request to resize the window to a
/// grid size. A zero dimension (omitted or `0`) keeps that dimension as is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowResizeRequest {
    pub rows: u16,
    pub cols: u16,
}

/// Direction for [`Terminal::scroll_to_prompt`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptJump {
    /// The nearest prompt above the current viewport top.
    Prev,
    /// The nearest prompt below the current viewport top.
    Next,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShellIntegrationMark {
    pub kind: ShellIntegrationMarkKind,
    pub point: SelectionPoint,
    pub exit_status: Option<i32>,
    /// A `PromptStart` from `133;A;k=c` / `k=s`: a continuation line of the
    /// prompt above it, not a new prompt.
    pub continuation: bool,
}

impl Terminal {
    pub fn new(size: GridSize) -> Self {
        Terminal {
            primary: Screen::new(size.cols, size.rows),
            alt: None,
            active_is_alt: false,
            screen_generation: 0,
            grid_coordinate_generation: 0,
            modes: ModeState::defaults(),
            charset: CharsetState::default(),
            rep_source: None,
            seed_input: false,
            title: String::new(),
            title_cwd: None,
            title_set_since_cwd_report: false,
            cwd: None,
            hyperlinks: Vec::new(),
            hyperlink_index: HashMap::new(),
            hyperlink_hasher: RandomState::new(),
            shell_marks: VecDeque::new(),
            colors: TerminalColors::default(),
            answer_colors: None,
            osc52_policy: Osc52Policy::default(),
            title_report: false,
            word_boundaries: crate::WordBoundaries::default(),
            xt_checksum_report: false,
            default_xt_checksum: crate::XtChecksumFlags::default(),
            xt_checksum: crate::XtChecksumFlags::default(),
            glyph_glossary: crate::glyph_protocol::Glossary::default(),
            scrollback_compression: true,
            modify_other_keys_2: false,
            visible: true,
            size,
            keeps_view_on_resize: false,
            pending_writes: Vec::new(),
            reply_writes_enabled: true,
            pending_clipboard_writes: Vec::new(),
            pending_clipboard_reads: Vec::new(),
            pending_kitty_clipboard: Vec::new(),
            kitty_clipboard: Default::default(),
            serves_clipboard: true,
            kitty_clipboard_write_limit: Some(64 * 1024 * 1024),
            pending_notifications: VecDeque::new(),
            pending_agent_status: None,
            agent_awaits_answer: false,
            pending_agent_reports: 0,
            program_status_active: false,
            pending_program_resumes: Vec::new(),
            mouse_shape: None,
            mouse_shape_changed: false,
            mouse_shift_capture: None,
            progress: None,
            pending_progress_update: None,
            pending_progress_cue: None,
            pending_bell: false,
            pending_window_resize: None,
            cell_width_px: 0,
            cell_height_px: 0,
            text_area_width_px: 0,
            text_area_height_px: 0,
            title_stack: VecDeque::new(),
            default_cursor_style: CursorStyle::default(),
            kitty_keyboard: KittyKeyboard::default(),
            kitty_images: ImageStore::new(),
        }
    }

    /// The active Kitty keyboard progressive-enhancement flags for the current
    /// screen (main vs alternate). `0` means the legacy encoding is in effect.
    /// `noa-app` reads this to select its key-encoding path.
    pub fn kitty_keyboard_flags(&self) -> u8 {
        self.kitty_keyboard.flags(self.active_is_alt)
    }

    /// Identity of the active screen's coordinate space.
    pub const fn screen_generation(&self) -> u64 {
        self.screen_generation
    }

    /// Identity of the active IPC grid coordinate space.
    pub const fn grid_coordinate_generation(&self) -> u64 {
        self.grid_coordinate_generation
    }

    fn invalidate_grid_coordinate_space(&mut self) {
        self.grid_coordinate_generation = self.grid_coordinate_generation.wrapping_add(1);
    }

    /// Set the cursor style DECSCUSR 0 resets to, and apply it immediately as
    /// the active cursor style. Called by `noa-app` from the `cursor-style`
    /// config at surface creation.
    pub fn set_default_cursor_style(&mut self, style: CursorStyle) {
        self.default_cursor_style = style;
        self.active_mut().cursor.style = style;
    }

    /// The active screen.
    /// Mark the bytes fed from now on as a synthetic seed (`true`) or as
    /// program output (`false`, the default); see [`Self::synthetic_seed`].
    pub fn set_seed_input(&mut self, seed: bool) {
        self.seed_input = seed;
        if seed {
            self.kitty_clipboard.abandon_write();
        }
    }

    /// Map a printed character through the active character set and
    /// remember the pair for REP when the mapping changed it.
    fn translate_for_print(&mut self, c: char) -> char {
        let shown = self.charset.translate(c);
        self.rep_source = (shown != c).then_some((shown, c));
        shown
    }

    pub fn active(&self) -> &Screen {
        if self.active_is_alt {
            self.alt.as_ref().unwrap_or(&self.primary)
        } else {
            &self.primary
        }
    }

    pub fn scrollback_len(&self) -> usize {
        self.active().scrollback_len()
    }

    /// Number of currently retained addressable rows in the active screen.
    pub fn active_total_rows(&self) -> usize {
        self.active().total_rows()
    }

    /// Oldest retained session-absolute row coordinate.
    pub fn active_oldest_row(&self) -> usize {
        self.active().rows_evicted()
    }

    /// Exclusive end of the active screen's retained session-absolute range.
    pub fn active_next_row(&self) -> usize {
        self.active_oldest_row()
            .saturating_add(self.active_total_rows())
    }

    /// A row in the active screen's stable session-absolute space. `None`
    /// if `y` has been evicted or is beyond [`Self::active_next_row`].
    pub fn active_absolute_row(&self, y: usize) -> Option<crate::cell::Row> {
        self.active().session_absolute_row(y)
    }

    pub fn viewport_offset(&self) -> usize {
        self.active().viewport_offset()
    }

    pub fn scroll_viewport_up(&mut self, rows: usize) {
        self.active_mut().scroll_viewport_up(rows);
    }

    pub fn scroll_viewport_down(&mut self, rows: usize) {
        self.active_mut().scroll_viewport_down(rows);
    }

    pub fn scroll_viewport_to_top(&mut self) {
        self.active_mut().scroll_viewport_to_top();
    }

    pub fn scroll_viewport_to_bottom(&mut self) {
        self.active_mut().scroll_viewport_to_bottom();
    }

    /// Explicitly pin the active viewport against pty-output following. This
    /// is distinct from the ordinary `viewport_offset > 0` lock and therefore
    /// also works when activated at the live bottom.
    pub fn lock_viewport(&mut self) {
        self.active_mut().set_viewport_locked(true);
    }

    pub(crate) fn copy_mode_points(&self) -> Option<crate::screen::TrackedCopyModePoints> {
        self.active().copy_mode_points()
    }

    pub(crate) fn set_copy_mode_points(
        &mut self,
        cursor: SelectionPoint,
        anchor: Option<SelectionPoint>,
    ) {
        self.active_mut().set_copy_mode_points(cursor, anchor);
    }

    /// Post-burst memory trim (driven by the app's quiescence timer): settle
    /// deferred scrollback and drop flood-sized scratch buffers on both
    /// screens, then (with `scrollback-compression`) compress idle history
    /// pages off-thread. Cheap when idle-clean; never changes observable
    /// state — a compressed page decompresses when it is next read.
    pub fn trim_memory(&mut self) {
        self.primary.trim_memory();
        if let Some(alt) = &mut self.alt {
            alt.trim_memory();
        }
        if self.scrollback_compression {
            self.primary.compress_scrollback();
        }
    }

    /// Whether scrolling or searching history decompressed a scrollback page
    /// since the last call. Such pages stay resident until the next
    /// [`Terminal::trim_memory`], which the caller should then schedule:
    /// without new output, its idle timer would not be armed.
    pub fn take_scrollback_decompressed(&self) -> bool {
        self.primary.take_scrollback_decompressed()
    }

    /// Release any copy-mode viewport locks, including a screen that became
    /// inactive after a primary/alternate-screen switch.
    pub fn unlock_viewport(&mut self) {
        self.primary.set_viewport_locked(false);
        if let Some(alt) = &mut self.alt {
            alt.set_viewport_locked(false);
        }
    }

    /// Clear every screen-local artifact owned by copy mode. This is
    /// deliberately independent of the active screen because a pty may switch
    /// primary/alternate screens while the app-level session is still alive.
    pub fn exit_copy_mode(&mut self) {
        self.primary.clear_selection();
        self.primary.clear_copy_mode_points();
        self.primary.set_viewport_locked(false);
        self.primary.scroll_viewport_to_bottom();
        if let Some(alt) = &mut self.alt {
            alt.clear_selection();
            alt.clear_copy_mode_points();
            alt.set_viewport_locked(false);
            alt.scroll_viewport_to_bottom();
        }
    }

    pub fn set_selection(&mut self, anchor: SelectionPoint, focus: SelectionPoint) {
        self.active_mut().set_selection(anchor, focus);
    }

    pub fn set_viewport_selection(&mut self, anchor: Point, focus: Point) {
        self.active_mut().set_viewport_selection(anchor, focus);
    }

    pub fn viewport_point_to_selection_point(&self, point: Point) -> SelectionPoint {
        self.active().viewport_point_to_selection_point(point)
    }

    /// Rows evicted from the active screen's scrollback over its lifetime.
    /// Selection coordinates shift down by the same amount, so a caller
    /// holding a `SelectionPoint` across events can re-align it.
    pub fn selection_rows_evicted(&self) -> usize {
        self.active().rows_evicted()
    }

    pub fn select_word_at_viewport_point(&mut self, point: Point) {
        let boundaries = self.word_boundaries.clone();
        self.active_mut()
            .select_word_at_viewport_point_with(point, &boundaries);
    }

    /// Read-only word lookup at `point` for Quick Look force-click
    /// (REQ-QLK-2): the word text and its start point, without mutating
    /// selection state.
    pub fn word_at_viewport_point(&self, point: Point) -> Option<(String, Point)> {
        self.active()
            .word_at_viewport_point_with(point, &self.word_boundaries)
    }

    pub fn select_line_at_viewport_point(&mut self, point: Point) {
        self.active_mut().select_line_at_viewport_point(point);
    }

    pub fn clear_selection(&mut self) {
        self.active_mut().clear_selection();
    }

    pub fn selected_text(&self) -> Option<String> {
        self.active().selected_text()
    }

    pub fn scrollback_text(&mut self) -> Option<String> {
        self.active_mut().scrollback_text()
    }

    /// Tail-bounded scrollback text (noa-server spec NFR-4 / FR-8): see
    /// [`crate::screen::Screen::scrollback_text_tail`].
    pub fn scrollback_text_tail(&mut self, max_bytes: usize) -> Option<(String, bool)> {
        self.active_mut().scrollback_text_tail(max_bytes)
    }

    /// Merge older plain-text history without disturbing either live screen.
    /// `trailing_wrapped` marks whether `text`'s last row soft-wraps into
    /// whatever content already sits at the merge boundary (see
    /// [`crate::screen::Screen::prepend_plain_text_history`]). Returns the
    /// number of source rows inserted before retention eviction.
    pub fn prepend_scrollback_text(&mut self, text: &str, trailing_wrapped: bool) -> usize {
        let inserted = self
            .primary
            .prepend_plain_text_history(text, trailing_wrapped);
        if inserted > 0 {
            self.invalidate_grid_coordinate_space();
            for mark in &mut self.shell_marks {
                mark.point.y = mark.point.y.saturating_add(inserted);
            }
        }
        inserted
    }

    /// Serialize the newest rows of the **primary** screen into a
    /// self-contained snapshot buffer (`crate::snapshot`), spending at most
    /// `max_bytes` of encoded payload. `saved_at` is stamped into the header
    /// for the record-view label; the grid does not read clocks.
    ///
    /// The primary screen is captured even while the alternate screen is
    /// active: the alternate screen is by definition a transient full-screen
    /// app view (vim, less), and restoring it into a fresh shell would show a
    /// dead frame of a program that is no longer running. What a restored
    /// pane wants is the shell history underneath.
    ///
    /// Returns `None` when there is nothing worth saving — an empty or fully
    /// blank primary screen, or a zero budget.
    /// `skip_row` omits one session-absolute row from the capture. The app
    /// passes the record separator it inserted at restore: that row is chrome
    /// the app synthesized, not something the program printed, so re-capturing
    /// it would bake it into the next record and leave one more behind on every
    /// relaunch until the history is a stack of separators.
    pub fn scrollback_snapshot_bytes(
        &self,
        max_bytes: usize,
        saved_at: u64,
        skip_row: Option<usize>,
    ) -> Option<Vec<u8>> {
        let input = self.scrollback_snapshot_input(max_bytes, skip_row)?;
        crate::snapshot::encode_tail(
            &input.rows,
            input.cols,
            saved_at,
            &input.hyperlinks,
            max_bytes,
        )
    }

    /// The rows a snapshot would serialize, without serializing them.
    ///
    /// Cloning rows is a memcpy; interning styles and deflating them is not,
    /// and this is called with the shared terminal locked on the main thread
    /// while the io thread waits to drain the pty. Callers that can encode
    /// elsewhere should take this and hand the result to
    /// [`crate::snapshot::encode_tail`] off the lock.
    pub fn scrollback_snapshot_input(
        &self,
        max_bytes: usize,
        skip_row: Option<usize>,
    ) -> Option<ScrollbackSnapshotInput> {
        if max_bytes == 0 {
            return None;
        }
        let screen = &self.primary;
        let skip_row = skip_row.and_then(|abs| abs.checked_sub(screen.rows_evicted()));
        // The live grid is blank below the cursor; without this the record
        // would restore with a screenful of empty lines after its last line.
        let mut end = screen.total_rows();
        while end > 0 {
            match screen.absolute_row(end - 1) {
                Some(row) if crate::snapshot::is_blank_row(&row) => end -= 1,
                _ => break,
            }
        }

        let mut collected = Vec::new();
        let mut spent = 0usize;
        for y in (0..end).rev() {
            if Some(y) == skip_row {
                continue;
            }
            let Some(mut row) = screen.absolute_row(y) else {
                break;
            };
            crate::snapshot::mark_images(&mut row);
            let size = crate::snapshot::encoded_row_size(&row);
            if spent + size > max_bytes && !collected.is_empty() {
                break;
            }
            spent += size;
            collected.push(row);
        }
        collected.reverse();

        if collected.is_empty() {
            return None;
        }
        Some(ScrollbackSnapshotInput {
            rows: collected,
            cols: screen.cols,
            hyperlinks: self.hyperlinks.clone(),
        })
    }

    /// Insert a decoded snapshot as the oldest history of the primary screen,
    /// remapping its snapshot-local hyperlink ids into this terminal's
    /// registry. Returns the number of rows that survived retention.
    ///
    /// Intended for a terminal that has not started reading its pty yet, which
    /// is why it takes ownership: the rows become history verbatim rather than
    /// being replayed as VT input, so nothing in the snapshot can move the
    /// cursor, change the title, or otherwise act on the live session.
    pub fn restore_scrollback_snapshot(&mut self, snapshot: ScrollbackSnapshot) -> usize {
        if snapshot.rows.is_empty() {
            return 0;
        }

        let rows = self.rows_with_registered_links(snapshot);
        let old_live_top = self.primary.live_area_abs_top();
        let inserted = self.primary.prepend_row_history(rows);
        let row_number_shift = self.primary.live_area_abs_top() - old_live_top;
        if row_number_shift > 0 {
            self.invalidate_grid_coordinate_space();
            for mark in &mut self.shell_marks {
                mark.point.y += row_number_shift;
            }
        }
        inserted
    }

    fn rows_with_registered_links(&mut self, snapshot: ScrollbackSnapshot) -> Vec<Row> {
        let ScrollbackSnapshot {
            mut rows,
            hyperlinks,
            ..
        } = snapshot;
        // Unconditional, including for an empty table: skipping the pass would
        // leave any surviving id pointing into *this* terminal's registry,
        // where it names an unrelated URI.
        let remapped: Vec<Option<HyperlinkId>> = hyperlinks
            .into_iter()
            .map(|link| self.intern_hyperlink(&link.uri, link.id.as_deref()))
            .collect();
        for row in &mut rows {
            for cell in &mut row.cells {
                if let Some(id) = cell.hyperlink {
                    cell.hyperlink = remapped.get(id.get()).copied().flatten();
                }
            }
        }
        rows
    }

    pub fn history_position(&self) -> HistoryPosition {
        HistoryPosition {
            space: self.primary.history_space(),
            live_top: self.primary.live_area_abs_top(),
        }
    }

    pub fn history_page(&self, space: u64, end: usize, max_bytes: usize) -> HistoryPage {
        if space != self.primary.history_space() {
            return HistoryPage::OtherSpace;
        }
        let rows = self.primary.history_rows_before(end, max_bytes);
        if rows.is_empty() {
            return HistoryPage::NothingOlder;
        }
        HistoryPage::Rows(HistoryRows {
            end: end.min(self.primary.live_area_abs_top()),
            rows,
            cols: self.primary.cols,
            hyperlinks: self.hyperlinks.clone(),
            max_bytes,
        })
    }

    pub fn insert_history_before(
        &mut self,
        position: HistoryPosition,
        oldest_page_first: Vec<ScrollbackSnapshot>,
    ) -> Option<usize> {
        let cols = usize::from(self.primary.cols);
        let has_other_width = |page: &ScrollbackSnapshot| {
            usize::from(page.cols) != cols || page.rows.iter().any(|row| row.cells.len() > cols)
        };
        if position.space != self.primary.history_space()
            || oldest_page_first.iter().any(has_other_width)
        {
            return None;
        }
        if position.live_top < self.primary.rows_evicted() {
            return Some(0);
        }

        let mut rows = Vec::new();
        for page in oldest_page_first {
            rows.extend(self.rows_with_registered_links(page));
        }
        rows.drain(..rows.len().saturating_sub(self.primary.history_row_limit()));
        for row in &mut rows {
            row.cells.resize(cols, Cell::default());
        }
        self.invalidate_grid_coordinate_space();
        self.shell_marks
            .retain(|mark| mark.point.y >= position.live_top);
        for mark in &mut self.shell_marks {
            mark.point.y += rows.len();
        }
        Some(self.primary.replace_history_before(position.live_top, rows))
    }

    /// Drop the oldest `count` rows of the primary screen's scrollback — the
    /// restored record, without the live history that followed it. Returns the
    /// number of rows dropped.
    pub fn discard_history_prefix(&mut self, count: usize) -> usize {
        let dropped = self.primary.discard_history_prefix(count);
        if dropped > 0 {
            self.invalidate_grid_coordinate_space();
        }
        dropped
    }

    pub fn set_search_query(&mut self, query: impl Into<String>) {
        self.active_mut().set_search_query(query);
    }

    pub fn apply_search_snapshot(
        &mut self,
        snapshot: &crate::search::SearchSnapshot,
        query: String,
        matches: Arc<[SearchMatch]>,
    ) -> bool {
        self.active_mut()
            .apply_search_snapshot(snapshot, query, matches)
    }

    pub fn clear_search(&mut self) {
        self.active_mut().clear_search();
    }

    pub fn search_next(&mut self) -> Option<SearchMatch> {
        self.active_mut().search_next()
    }

    pub fn search_previous(&mut self) -> Option<SearchMatch> {
        self.active_mut().search_previous()
    }

    /// Whether the cursor sits at a shell-integration prompt/input line
    /// rather than mid-command output.
    ///
    /// Ghostty parity: `Terminal.cursorIsAtPrompt`, which checks the cursor's
    /// row `semantic_prompt` tag and then the cursor cell's `semantic_content`
    /// directly (input/prompt → true, output → false) — Ghostty tags every
    /// row and cell as it prints. `noa-grid` has no per-row/per-cell semantic
    /// tags, only the flat `shell_marks` vector, so this approximates the
    /// same answer by scanning marks from the cursor upward (most recently
    /// recorded first) for the nearest row-tagging mark: `CommandEnd`
    /// (OSC 133;D) tags no row and is skipped; the first remaining mark at or
    /// above the cursor decides — `PromptStart` / `InputStart` means the
    /// cursor is at a prompt, `CommandStart` means a command is still
    /// running. No such mark means shell integration hasn't tagged anything
    /// yet, so treat it as not-a-prompt. This agrees with Ghostty's per-cell
    /// check for every realistic OSC 133 sequence (idle prompt, typing input,
    /// running command, post-command before the next prompt, no integration
    /// at all).
    pub fn cursor_is_at_prompt(&self) -> bool {
        if self.active_is_alt {
            return false;
        }
        let cursor_abs = self.primary.rows_evicted()
            + self.primary.scrollback_len()
            + usize::from(self.primary.cursor.y);
        self.shell_marks
            .iter()
            .rev()
            .filter(|mark| mark.kind != ShellIntegrationMarkKind::CommandEnd)
            .find(|mark| mark.point.y <= cursor_abs)
            .is_some_and(|mark| {
                matches!(
                    mark.kind,
                    ShellIntegrationMarkKind::PromptStart | ShellIntegrationMarkKind::InputStart
                )
            })
    }

    /// Ghostty's `Surface.maybePromptClick` for OSC 133 `click_events`: the
    /// SGR left press to send the shell for a plain left click at viewport
    /// cell `point`. `None` unless the shell's prompt asked for click events,
    /// the cursor is at that prompt, and the click is on or below the
    /// prompt's first row — continuation prompts (`k=c` / `k=s`) belong to
    /// the prompt above them, and later rows are included since the shell
    /// validates out-of-range clicks itself (as Kitty and Ghostty do). Like
    /// Ghostty, `click_events=1` reports the viewport row.
    pub fn prompt_click_report(&self, point: Point) -> Option<String> {
        let mode = self.primary.prompt_click_events?;
        if !self.cursor_is_at_prompt() {
            return None;
        }
        let rows_evicted = self.primary.rows_evicted();
        let cursor_abs =
            rows_evicted + self.primary.scrollback_len() + usize::from(self.primary.cursor.y);
        let prompt = self
            .shell_marks
            .iter()
            .rev()
            .find(|mark| {
                mark.kind == ShellIntegrationMarkKind::PromptStart
                    && !mark.continuation
                    && mark.point.y <= cursor_abs
            })?
            .point;
        let click = self.primary.viewport_point_to_selection_point(point);
        let click_abs = rows_evicted + click.y;
        if click_abs < prompt.y {
            return None;
        }
        let row = match mode {
            PromptClickEvents::Absolute => usize::from(point.y) + 1,
            PromptClickEvents::Relative => click_abs - prompt.y + 1,
        };
        Some(format!("\x1b[<0;{};{row}M", point.x + 1))
    }

    /// Ghostty parity: `Termio.clearScreen(history=true)` — the `clear_screen`
    /// keybind (Cmd+K). An emulator-level clear on the alternate screen would
    /// corrupt a running full-screen program's own idea of the display, so
    /// this is a complete no-op there. Otherwise scrollback is always erased;
    /// at a shell-integration prompt the whole display is erased too and the
    /// return value tells the caller to write a form feed (`0x0C`) so the
    /// shell repaints its prompt. Mid-command (or with no shell integration
    /// at all), only the rows above the cursor are erased — the cursor's row
    /// becomes row 0 — since nothing above it is a prompt the shell would
    /// otherwise redraw.
    ///
    /// Returns whether the caller must write a form feed to the pty.
    pub fn clear_screen_and_scrollback(&mut self) -> bool {
        if self.active_is_alt {
            return false;
        }

        self.invalidate_grid_coordinate_space();

        let at_prompt = self.cursor_is_at_prompt();
        let old_sb_len = self.primary.scrollback_len();
        let old_live_top = self.primary.rows_evicted() + old_sb_len;
        self.primary.erase_display(EraseDisplay::Scrollback);
        // `erase_display(Scrollback)` collapses the session-absolute
        // coordinate space by `old_sb_len`, re-anchoring surviving Kitty
        // placements accordingly (see the `EraseDisplay::Scrollback` arm in
        // `screen/edit.rs`). `shell_marks` live on `Terminal`, not `Screen`,
        // so that call can't reach them — collapse them here the same way:
        // drop marks anchored in the now-cleared history, shift survivors
        // down by the same amount.
        self.shell_marks.retain_mut(|mark| {
            if mark.point.y < old_live_top {
                false
            } else {
                mark.point.y -= old_sb_len;
                true
            }
        });

        if at_prompt {
            self.primary.erase_display(EraseDisplay::Complete);
            // Ghostty parity: the erased rows' shell-integration tags die
            // with them. Dropping every mark also guarantees a repeated
            // Cmd+K before the shell repaints its prompt returns `false`
            // (no double form feed).
            self.shell_marks.clear();
            self.primary.clear_search();
            true
        } else {
            let old_cursor_abs = self.primary.rows_evicted()
                + self.primary.scrollback_len()
                + usize::from(self.primary.cursor.y);
            self.primary.erase_rows_above_cursor();
            let new_cursor_abs = self.primary.rows_evicted()
                + self.primary.scrollback_len()
                + usize::from(self.primary.cursor.y);
            let shift = old_cursor_abs - new_cursor_abs;
            // Marks above the cursor's row were just erased along with their
            // rows (Ghostty parity: a row's tag dies with the row); survivors
            // shift down by the same amount the cursor's own row did.
            self.shell_marks.retain_mut(|mark| {
                if mark.point.y < old_cursor_abs {
                    false
                } else {
                    mark.point.y -= shift;
                    true
                }
            });
            self.primary.clear_search();
            false
        }
    }

    pub fn clear_scrollback(&mut self) {
        if self.primary.scrollback_len() > 0 {
            self.invalidate_grid_coordinate_space();
        }
        self.primary.clear_scrollback();
    }

    /// Set the scrollback byte limit at runtime (`0` disables scrollback),
    /// evicting immediately. Applies to the primary screen; the alternate
    /// screen keeps no history. `noa-app` calls this from the `scrollback-limit`
    /// config at surface creation.
    pub fn set_scrollback_limit_bytes(&mut self, bytes: usize) {
        self.primary.set_scrollback_limit_bytes(bytes);
    }

    /// Set the scrollback row limit (`scrollback-limit-lines`; `usize::MAX`
    /// for none), evicting immediately, like [`Self::set_scrollback_limit_bytes`].
    pub fn set_scrollback_limit_lines(&mut self, lines: usize) {
        self.primary.set_scrollback_limit_lines(lines);
    }

    /// Set the Kitty/SIXEL image storage byte budget (`image-storage-limit`),
    /// evicting immediately if the new limit is smaller.
    pub fn set_kitty_image_limit(&mut self, bytes: usize) {
        // #TODO(agent): OUT-OF-SCOPE — `set_byte_limit` evicts as if nothing
        // were placed; pass the referenced ids so a lowered limit spares
        // images still on screen, as transmit-time eviction does.
        let evicted = self.kitty_images.set_byte_limit(bytes);
        self.drop_kitty_placements_of(&evicted);
    }

    /// Advance Kitty graphics animations to the monotonic time `now_ms` (supplied
    /// by the app layer so `noa-grid` stays timer-free). Returns whether any
    /// frame changed (repaint) and the next animation deadline in the same clock.
    pub fn advance_kitty_animations(&mut self, now_ms: u64) -> crate::kitty::AnimationTick {
        self.kitty_images.advance_animations(now_ms)
    }

    /// Whether any stored image is currently animating (drives redraw scheduling).
    pub fn has_kitty_animation(&self) -> bool {
        self.kitty_images.has_running_animation()
    }

    /// A cheap `Arc` clone of a flag mirroring [`Self::has_kitty_animation`],
    /// meant to be fetched once per pane (at surface creation) and polled via
    /// `AtomicBool::load` from then on — the app layer's idle-animation timer
    /// uses this to skip locking a terminal that isn't animating, instead of
    /// locking every pane every tick just to ask.
    pub fn kitty_animation_flag(&self) -> Arc<AtomicBool> {
        self.kitty_images.animation_flag()
    }

    pub fn select_all(&mut self) {
        self.active_mut().select_all();
    }

    /// Resize the terminal to a new cell grid (from a window resize). Resizes
    /// every screen, reflows soft-wrapped lines, and updates the recorded size.
    pub fn resize(&mut self, size: GridSize) {
        let columns_changed = size.cols != self.size.cols;
        let active_next_before = self.active_next_row();
        if columns_changed {
            self.invalidate_grid_coordinate_space();
        }
        // The primary screen reflows only with DECAWM on; the alternate
        // screen never does (Ghostty v1.3.1): full-screen programs lay it out
        // themselves and repaint on SIGWINCH.
        let autowrap = self.modes.autowrap();
        let resize = if self.keeps_view_on_resize {
            Screen::resize_keeping_view
        } else {
            Screen::resize
        };
        resize(&mut self.primary, size.cols, size.rows, autowrap);
        if let Some(alt) = &mut self.alt {
            resize(alt, size.cols, size.rows, false);
        }
        self.size = size;
        if !columns_changed && self.active_next_row() < active_next_before {
            self.invalidate_grid_coordinate_space();
        }
    }

    pub fn set_keeps_view_on_resize(&mut self, keeps: bool) {
        self.keeps_view_on_resize = keeps;
    }

    /// Enable or suppress terminal-generated report replies at the drain
    /// boundary. Disabling also discards replies queued before this call.
    ///
    /// Local terminals leave this enabled. Client-mode replica terminals must
    /// disable it so DA/DSR and similar replies are not reflected to the remote
    /// attach channel.
    pub fn set_reply_writes_enabled(&mut self, enabled: bool) {
        self.reply_writes_enabled = enabled;
        if !enabled {
            self.pending_writes.clear();
        }
    }

    /// Take the queued report-reply bytes (for the io thread → pty writer).
    /// The queue is always drained, but suppressed terminals return no bytes.
    /// Record whether the host window may be visible. When it changed while
    /// the program has DEC mode 2033 set, queues the report on
    /// [`Self::pending_writes`] — behind every reply already queued, so
    /// reports leave in the order the state changed — and returns `true` so
    /// the caller can have them flushed. A replica terminal never reports:
    /// the server-side terminal does.
    pub fn set_visible(&mut self, visible: bool) -> bool {
        if self.visible == visible {
            return false;
        }
        self.visible = visible;
        let report = self.reply_writes_enabled && self.modes.report_visibility();
        if report {
            self.pending_writes
                .extend_from_slice(visibility_report(visible));
        }
        report
    }

    pub fn take_pending_writes(&mut self) -> Vec<u8> {
        let pending = std::mem::take(&mut self.pending_writes);
        if self.reply_writes_enabled {
            pending
        } else {
            Vec::new()
        }
    }

    pub fn take_pending_clipboard_writes(&mut self) -> Vec<String> {
        std::mem::take(&mut self.pending_clipboard_writes)
    }

    /// Drain OSC 52 clipboard read requests for the app to fulfill. Each is a
    /// selection target string to echo in the base64 reply.
    pub fn take_pending_clipboard_reads(&mut self) -> Vec<String> {
        std::mem::take(&mut self.pending_clipboard_reads)
    }

    /// Drain OSC 5522 clipboard requests for the app to complete, oldest
    /// first. Each carries the reply encoders its outcome needs.
    pub fn take_pending_kitty_clipboard(
        &mut self,
    ) -> Vec<crate::kitty_clipboard::KittyClipboardRequest> {
        std::mem::take(&mut self.pending_kitty_clipboard)
    }

    pub fn is_inside_a_kitty_clipboard_write(&self) -> bool {
        self.kitty_clipboard.is_writing()
    }

    pub fn set_serves_clipboard(&mut self, serves: bool) {
        self.serves_clipboard = serves;
        if serves {
            self.kitty_clipboard.abandon_refused_write();
        }
    }

    /// Grant OSC 5522 password `pw` reads and/or writes for this session
    /// (a prompt's "remember", or a paste event's one-time password).
    pub fn grant_kitty_clipboard(&mut self, pw: &str, read: bool, write: bool, one_time: bool) {
        self.kitty_clipboard.grants.grant(pw, read, write, one_time);
    }

    /// Drain queued desktop notifications (OSC 9 / OSC 777) for the app layer,
    /// oldest first. Empty when nothing was requested since the last drain.
    pub fn take_pending_notifications(&mut self) -> Vec<Notification> {
        self.pending_notifications.drain(..).collect()
    }

    pub fn take_pending_program_resumes(&mut self) -> Vec<crate::ProgramResumeReport> {
        std::mem::take(&mut self.pending_program_resumes)
    }

    pub fn take_pending_agent_status(&mut self) -> Option<Option<crate::AgentStatus>> {
        self.pending_agent_status.take()
    }

    /// How many agent-status reports arrived since the last call; the
    /// status itself is drained by [`Self::take_pending_agent_status`].
    pub fn take_pending_agent_reports(&mut self) -> u64 {
        std::mem::take(&mut self.pending_agent_reports)
    }

    /// Whether the agent's latest status report says it waits on an approval
    /// or an answer (`blocked` in OSC 7501, `permission`/`input` in
    /// `777;noa-agent`).
    pub fn agent_awaits_answer(&self) -> bool {
        self.agent_awaits_answer
    }

    fn set_pending_agent_status(&mut self, status: Option<crate::AgentStatus>) {
        self.agent_awaits_answer = status.as_ref().is_some_and(|status| {
            matches!(
                status.state,
                crate::AgentState::Permission | crate::AgentState::Input
            )
        });
        self.pending_agent_status = Some(status);
        self.pending_agent_reports += 1;
    }

    /// The `OSC 22` pointer shape the application asked for, if any.
    pub fn mouse_shape(&self) -> Option<&str> {
        self.mouse_shape.as_deref()
    }

    /// Whether [`Self::mouse_shape`] changed since the previous call.
    pub fn take_mouse_shape_changed(&mut self) -> bool {
        std::mem::take(&mut self.mouse_shape_changed)
    }

    pub(crate) fn set_mouse_shape(&mut self, shape: Option<String>) {
        if self.mouse_shape != shape {
            self.mouse_shape = shape;
            self.mouse_shape_changed = true;
        }
    }

    /// Current task progress reported by the foreground terminal application.
    pub const fn progress(&self) -> Option<TerminalProgress> {
        self.progress
    }

    /// Drain the final progress change since the previous call.
    pub fn take_pending_progress_update(&mut self) -> Option<ProgressUpdate> {
        self.pending_progress_update.take()
    }

    /// Drain the last one-shot progress cue since the previous call.
    pub fn take_pending_progress_cue(&mut self) -> Option<ProgressCue> {
        self.pending_progress_cue.take()
    }

    /// Build the OSC 52 reply carrying `text` for selection `target`
    /// (e.g. `"c"`), to be written back to the pty by the app layer.
    pub fn osc52_read_reply(target: &str, text: &str) -> Vec<u8> {
        crate::osc::osc52_reply_bytes(target.as_bytes(), text.as_bytes())
    }

    /// Drain the BEL latch: `true` the first call after a `0x07`, `false`
    /// otherwise. Mirrors [`Terminal::take_pending_writes`]'s drain shape.
    pub fn take_pending_bell(&mut self) -> bool {
        std::mem::take(&mut self.pending_bell)
    }

    /// Set the checksum variant RIS and DECSTR restore
    /// (`vt-xt-checksum-extension`). Like a mode default, this also changes
    /// the current variant.
    pub fn set_default_xt_checksum(&mut self, flags: crate::XtChecksumFlags) {
        self.default_xt_checksum = flags;
        self.xt_checksum = flags;
    }

    /// Drain the `CSI 8 t` window-resize request since the previous call.
    /// The app decides whether to honor it (`vt-window-resize-allowed`).
    pub fn take_pending_window_resize(&mut self) -> Option<WindowResizeRequest> {
        self.pending_window_resize.take()
    }

    /// Whether shell integration currently reports a foreground command.
    ///
    /// OSC 133 `C` marks command start and the next `D`/prompt mark clears it.
    /// If no integration marks have arrived, return false rather than treating
    /// an idle login shell as a running program.
    pub fn has_running_program(&self) -> bool {
        self.shell_marks
            .back()
            .is_some_and(|mark| mark.kind == ShellIntegrationMarkKind::CommandStart)
    }

    /// Update the pixel-metric fields backing `XTWINOPS` reports
    /// (`CSI 14/16 t`). The sole caller is `noa-app`'s pane-resize path —
    /// the only place outside this crate that reaches into `Terminal`'s
    /// window-geometry state.
    pub fn set_pixel_metrics(
        &mut self,
        cell_w: u32,
        cell_h: u32,
        text_area_w: u32,
        text_area_h: u32,
    ) {
        if (cell_w, cell_h) != (self.cell_width_px, self.cell_height_px) && cell_w > 0 && cell_h > 0
        {
            self.primary.rescale_kitty_placements(cell_w, cell_h);
            if let Some(alt) = &mut self.alt {
                alt.rescale_kitty_placements(cell_w, cell_h);
            }
        }
        self.cell_width_px = cell_w;
        self.cell_height_px = cell_h;
        self.text_area_width_px = text_area_w;
        self.text_area_height_px = text_area_h;
    }

    pub fn set_base_colors(
        &mut self,
        default_fg: noa_core::Rgb,
        default_bg: noa_core::Rgb,
        cursor: noa_core::Rgb,
        palette: [noa_core::Rgb; 256],
    ) {
        self.colors
            .set_base_colors(default_fg, default_bg, cursor, palette);
    }

    pub fn set_answer_colors(&mut self, colors: Option<Arc<crate::AnswerColors>>) {
        self.answer_colors = colors;
    }

    fn apply_sgr(&mut self, attrs: &[SgrAttr]) {
        self.active_mut().cursor.apply_sgr(attrs);
    }

    fn active_mut(&mut self) -> &mut Screen {
        if self.active_is_alt {
            let cols = self.size.cols;
            let rows = self.size.rows;
            self.alt
                .get_or_insert_with(|| Screen::alternate(cols, rows))
        } else {
            &mut self.primary
        }
    }

    /// Register the link to `uri` with `id` in the OSC 8 registry, deduping
    /// against what is already there; the strings are copied only for a new
    /// link. `None` once the registry is full — the caller drops the link
    /// rather than mislabeling a cell with someone else's URI.
    fn intern_hyperlink(&mut self, uri: &str, id: Option<&str>) -> Option<HyperlinkId> {
        let hash = self.hyperlink_hasher.hash_one((uri, id));
        let same = |link: &Hyperlink| link.uri == uri && link.id.as_deref() == id;
        if let Some(&index) = self.hyperlink_index.get(&hash) {
            if self.hyperlinks.get(index).is_some_and(same) {
                return HyperlinkId::new(index);
            }
            // Another link has this hash: settle it by a registry scan.
            if let Some(index) = self.hyperlinks.iter().position(same) {
                return HyperlinkId::new(index);
            }
        }
        if self.hyperlinks.len() >= HYPERLINK_REGISTRY_CAP {
            return None;
        }
        let index = self.hyperlinks.len();
        self.hyperlinks.push(Hyperlink {
            uri: uri.to_owned(),
            id: id.map(str::to_owned),
        });
        // On a collision the first link keeps the slot; later ones are found
        // by the scan above.
        self.hyperlink_index.entry(hash).or_insert(index);
        HyperlinkId::new(index)
    }

    fn set_current_hyperlink(&mut self, uri: &str, id: Option<&str>) {
        self.active_mut().cursor.hyperlink = self.intern_hyperlink(uri, id);
    }

    fn clear_current_hyperlink(&mut self) {
        self.active_mut().cursor.hyperlink = None;
    }

    fn record_shell_mark(
        &mut self,
        kind: ShellIntegrationMarkKind,
        exit_status: Option<i32>,
        continuation: bool,
    ) {
        let screen = self.active();
        // Session-absolute row: stays valid across scrollback trimming, so a
        // recorded mark keeps pointing at the same line as history scrolls off
        // (see `Screen::rows_evicted`).
        let rows_evicted = screen.rows_evicted();
        let point = SelectionPoint::new(
            screen.cursor.x,
            rows_evicted + screen.scrollback_len() + screen.cursor.y as usize,
        );
        if self.shell_marks.len() >= SHELL_MARK_CAP {
            // Probe before pruning: once the buffer is full this runs on
            // every recorded mark, and usually nothing is prunable, so a
            // read-only scan beats `retain`'s per-element move bookkeeping.
            if self
                .shell_marks
                .iter()
                .any(|mark| mark.point.y < rows_evicted)
            {
                self.shell_marks.retain(|mark| mark.point.y >= rows_evicted);
            }
            if self.shell_marks.len() >= SHELL_MARK_CAP {
                self.shell_marks.pop_front();
            }
        }
        self.shell_marks.push_back(ShellIntegrationMark {
            kind,
            point,
            exit_status,
            continuation,
        });
    }

    fn push_notification(&mut self, notification: Notification) {
        if self.pending_notifications.len() >= NOTIFICATION_QUEUE_CAP {
            self.pending_notifications.pop_front();
        }
        self.pending_notifications.push_back(notification);
    }

    fn set_progress(&mut self, progress: Option<TerminalProgress>) {
        if self.progress == progress {
            return;
        }
        if matches!(progress, Some(TerminalProgress::Normal(value)) if value.get() == 100) {
            self.pending_progress_cue = Some(ProgressCue::Complete);
        }
        if matches!(progress, Some(TerminalProgress::Error(_)))
            && !matches!(self.progress, Some(TerminalProgress::Error(_)))
        {
            self.pending_progress_cue = Some(ProgressCue::Error);
        }
        self.progress = progress;
        self.pending_progress_update = Some(match progress {
            Some(progress) => ProgressUpdate::Set(progress),
            None => ProgressUpdate::Clear,
        });
    }

    /// Scroll the viewport to the nearest shell-integration prompt mark
    /// (`OSC 133;A`) in `direction`, relative to the current viewport top.
    /// Returns `true` if a target prompt was found and the viewport moved.
    ///
    /// Marks are compared in session-absolute coordinates so trimmed history
    /// (evicted rows) is skipped rather than jumped into.
    pub fn scroll_to_prompt(&mut self, direction: PromptJump) -> bool {
        let screen = self.active();
        let rows_evicted = screen.rows_evicted();
        let abs_top = rows_evicted + screen.visible_row_base();

        let target = self
            .shell_marks
            .iter()
            .filter(|mark| mark.kind == ShellIntegrationMarkKind::PromptStart && !mark.continuation)
            .map(|mark| mark.point.y)
            .filter(|&abs| abs >= rows_evicted)
            .fold(None, |best: Option<usize>, abs| match direction {
                PromptJump::Prev if abs < abs_top => Some(best.map_or(abs, |b| b.max(abs))),
                PromptJump::Next if abs > abs_top => Some(best.map_or(abs, |b| b.min(abs))),
                _ => best,
            });

        let Some(target_abs) = target else {
            return false;
        };
        self.active_mut()
            .scroll_viewport_to_history_index(target_abs - rows_evicted);
        true
    }

    /// `CSI 22 t` — push the current window title onto the title stack,
    /// evicting the oldest entry once [`TITLE_STACK_CAP`] is reached.
    fn push_title(&mut self) {
        if self.title_stack.len() >= TITLE_STACK_CAP {
            self.title_stack.pop_front();
        }
        self.title_stack
            .push_back((self.title.clone(), self.title_cwd.clone()));
    }

    /// `CSI 23 t` — pop the most recently pushed title back into effect,
    /// restoring its staleness fingerprint alongside it. No-op on an empty
    /// stack. The restored title's freshness is fixed to its pushed cwd, so a
    /// following OSC 7 must not re-bind it — clear the since-cwd-report flag.
    fn pop_title(&mut self) {
        if let Some((title, title_cwd)) = self.title_stack.pop_back() {
            self.title = title;
            self.title_cwd = title_cwd;
            self.title_set_since_cwd_report = false;
        }
    }

    fn enter_alt_screen(&mut self, clear: bool) {
        let changes_active_space = !self.active_is_alt || clear || self.alt.is_none();
        let was_primary = !self.active_is_alt;
        if clear || self.alt.is_none() {
            let mut alt = Screen::alternate(self.size.cols, self.size.rows);
            alt.cursor.visible = self.modes.cursor_visible();
            // Re-entering while already on the alternate screen (`?1049h`
            // after `?1049h` or `?47h`) clears it but, as in xterm and
            // Ghostty, keeps the cursor, margins and tab stops it had.
            if !was_primary && let Some(old) = &self.alt {
                carry_terminal_state(old, &mut alt);
                // The clear is an erase of the whole display, with the
                // pen's background (Ghostty v1.3.1), and like every erase it
                // clears the latch; the cursor ?1049 just saved there
                // survives it.
                alt.erase_display(EraseDisplay::Complete);
                alt.saved_cursor = old.saved_cursor;
            } else if let Some(old) = &self.alt {
                // Entering from the primary screen erases the alternate one
                // before the cursor comes over from the primary, so the
                // erase takes the background of the pen the alternate
                // screen last had, not the current one (Ghostty v1.3.1: a
                // `?1047l` that left it red, then `?1049h`, shows red).
                alt.cursor.bg = old.cursor.bg;
                alt.erase_display(EraseDisplay::Complete);
                // The cursor saved on the alternate screen (DECSC there)
                // survives the switches and the clear (Ghostty v1.3.1).
                alt.saved_cursor = old.saved_cursor;
            }
            self.alt = Some(alt);
        } else if let Some(alt) = &mut self.alt {
            alt.cursor.visible = self.modes.cursor_visible();
        }
        if was_primary && let Some(alt) = &mut self.alt {
            carry_terminal_state(&self.primary, alt);
        }
        self.active_is_alt = true;
        if changes_active_space {
            self.screen_generation = self.screen_generation.wrapping_add(1);
            self.invalidate_grid_coordinate_space();
        }
        self.primary.clear_selection();
        self.primary.clear_search();
        if let Some(alt) = &mut self.alt {
            alt.clear_selection();
            alt.clear_search();
        }
    }

    fn leave_alt_screen(&mut self, restore_cursor: bool, clear_alt: bool) {
        let was_alt = self.active_is_alt;
        self.active_is_alt = false;
        if was_alt {
            self.screen_generation = self.screen_generation.wrapping_add(1);
            self.invalidate_grid_coordinate_space();
        }
        self.primary.scroll_viewport_to_bottom();
        if was_alt && let Some(alt) = &mut self.alt {
            // ?1047l erases the alternate screen before switching, with the
            // pen's background (Ghostty v1.3.1: a later ?47h shows it so),
            // which clears the latch the cursor carries.
            if clear_alt {
                alt.erase_display(EraseDisplay::Complete);
            }
            carry_terminal_state(alt, &mut self.primary);
        }
        self.primary.cursor.visible = self.modes.cursor_visible();
        if restore_cursor {
            let (origin, charset) = self.primary.restore_cursor();
            self.modes.set(6, false, origin);
            self.charset = charset;
        }
        if was_alt {
            self.primary.clear_selection();
            self.primary.clear_search();
            if let Some(alt) = &mut self.alt {
                alt.clear_selection();
                alt.clear_search();
            }
        }
    }
}

/// Copy the state xterm keeps once per terminal rather than per screen from
/// the screen being left to the one being entered: the cursor (position,
/// deferred-wrap latch, SGR pen, shape), the scroll margins and the tab
/// stops. Ghostty likewise copies the cursor on every screen switch and keeps
/// margins and tab stops on the terminal. Without this, `CSI ? 47 l` (or
/// `1047 l`) put the cursor back where the primary screen last had it, and a
/// tab stop or margin set before entering the alternate screen did not apply
/// there. Mode 1049's save/restore runs around this, so it still wins.
/// The character REP repeats is per terminal too (Ghostty v1.3.1 repeats a
/// character printed on the other screen).
fn carry_terminal_state(from: &Screen, to: &mut Screen) {
    let visible = to.cursor.visible;
    to.cursor = from.cursor;
    to.cursor.visible = visible;
    to.last_printed = from.last_printed;
    to.region = from.region;
    to.horizontal_margins = from.horizontal_margins;
    to.tabstops = from.tabstops.clone();
}

/// `CSI ? 999 ; Ps n`: 1 = potentially visible, 2 = not visible.
pub(crate) fn visibility_report(visible: bool) -> &'static [u8] {
    if visible {
        b"\x1b[?999;1n"
    } else {
        b"\x1b[?999;2n"
    }
}
