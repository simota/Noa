//! The seam between `noa-ipc` and whatever owns real panel state
//! (`noa-app`, in production; a `MockBackend` in tests). No Ghostty
//! analog — this mirrors the pattern the AppleScript bridge already uses
//! (`EventLoopProxy` for mutation, a shared snapshot for reads).

use std::sync::Arc;

use crate::AttachOutputSender;
use crate::error::IpcError;
use crate::files::HostFiles;
use crate::history::{HistoryAnswer, HistoryPosition};
use crate::layout::{LayoutApplied, LayoutChange, WindowLayout};
use crate::protocol::{PaneColors, Panel, Row, SpawnParams, SplitDirection, TextSource};
use crate::timeline::{TimelineCall, TimelineError};
use crate::widget::{WidgetCall, WidgetError};

/// An IPC-visible pane id. The app maps this to its internal pointer-derived
/// id; `noa-ipc` only ever sees `u64`.
pub type PaneRef = u64;

/// An IPC-visible window id.
pub type WindowRef = u64;

/// Where [`IpcBackend::spawn`] puts the new pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpawnTarget {
    /// A new tab in `window` (the active window if `None`).
    Tab { window: Option<WindowRef> },
    /// A split of `pane`; `direction: None` is `auto` placement.
    Split {
        pane: PaneRef,
        direction: Option<SplitDirection>,
    },
    /// A floating pane over `pane`.
    Float { pane: PaneRef },
    /// A new tab in `window` (the active window if `None`) whose pane runs
    /// this Noa's `+ctl board --of self`, labelled `board:<its IPC id>`
    /// (agent-orchestration D20).
    BoardTab { window: Option<WindowRef> },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachSeed {
    pub bytes: Vec<u8>,
    pub history: Option<HistoryPosition>,
}

impl From<Vec<u8>> for AttachSeed {
    fn from(bytes: Vec<u8>) -> Self {
        Self {
            bytes,
            history: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reseed {
    Seed {
        seed: AttachSeed,
        cols: u16,
        rows: u16,
    },
    TerminalIsInsideASequenceNoSeedCarries,
}

#[derive(Clone, Debug)]
pub struct TextResult {
    pub text: String,
    /// Whether the backend itself already truncated (e.g. to avoid an
    /// unbounded scrollback read). The server additionally applies
    /// [`crate::protocol::truncate_tail`] with the requested `maxBytes` and
    /// ORs the two flags — see that function's doc comment.
    pub truncated: bool,
    /// The pane is on the alternate screen (`GetTextResult.alternateScreen`).
    pub alternate_screen: bool,
}

#[derive(Clone, Debug)]
pub struct GridResult {
    pub cols: u32,
    /// Opaque identity of the row-coordinate space.
    pub coordinate_generation: u64,
    /// Oldest retained session-absolute row coordinate.
    pub oldest_row: u64,
    /// Exclusive end of the retained session-absolute row range.
    pub next_row: u64,
    pub rows: Vec<Row>,
    /// Set when the backend itself stopped short of `rowCount` for a reason
    /// the server's own byte-budget trim ([`crate::protocol::cap_grid_rows`])
    /// wouldn't otherwise detect — e.g. a `rowCount` clamp applied before
    /// walking the terminal (F-1 / NFR-2). ORed with the server's own
    /// `hasMore` computation.
    pub has_more: bool,
}

/// The backend contract `noa-ipc`'s server dispatches every RPC method to.
/// Implementations must not block on network I/O; the server calls these
/// synchronously from a connection thread.
pub trait IpcBackend: Send + Sync + 'static {
    /// The listing, shared: a backend that publishes snapshots hands out a
    /// reference to the current one instead of a copy per request.
    fn list_panels(&self) -> Arc<Vec<Panel>>;

    fn get_text(
        &self,
        pane: PaneRef,
        source: TextSource,
        max_bytes: usize,
    ) -> Result<TextResult, IpcError>;

    fn get_grid(
        &self,
        pane: PaneRef,
        start_row: u64,
        row_count: u64,
    ) -> Result<GridResult, IpcError>;

    fn get_history(
        &self,
        _pane: PaneRef,
        _before: HistoryPosition,
    ) -> Result<HistoryAnswer, IpcError> {
        Err(IpcError::Unsupported("get_history"))
    }

    /// `paste`: `true` sends `text` through the bracketed-paste-aware
    /// encoding (the default); `false` writes `text`'s UTF-8 bytes to the
    /// pty as-is (see [`crate::protocol::SendTextParams::paste`]).
    /// `require_paste_mode` with `paste`: refuse with [`IpcError::NotReady`],
    /// writing nothing, while the pane has not enabled bracketed paste.
    /// `refuse_shell`: refuse with [`IpcError::NotReady`], writing nothing,
    /// when the pane's foreground process, probed now, is a plain shell
    /// ([`crate::is_plain_shell`]).
    fn send_text(
        &self,
        pane: PaneRef,
        text: &str,
        paste: bool,
        require_paste_mode: bool,
        refuse_shell: bool,
    ) -> Result<(), IpcError>;

    fn focus_pane(&self, pane: PaneRef) -> Result<(), IpcError>;

    /// Creates a new tab (and its initial pane) in `window` (the active
    /// window if `None`), returning the new pane's ipc id.
    fn new_tab(&self, window: Option<WindowRef>) -> Result<PaneRef, IpcError>;

    fn split(&self, pane: PaneRef, direction: SplitDirection) -> Result<PaneRef, IpcError>;

    fn close_pane(&self, pane: PaneRef) -> Result<(), IpcError>;

    /// `noa.newTab`/`noa.split` carrying any agent-orchestration extension
    /// (a spawn config, label, parent, `focus`, or `direction: auto`).
    /// Requests without one keep using [`Self::new_tab`]/[`Self::split`], so
    /// existing backends stay source-compatible through this default.
    fn spawn(&self, _target: SpawnTarget, _params: SpawnParams) -> Result<PaneRef, IpcError> {
        Err(IpcError::Unsupported("spawn"))
    }

    /// Checks that `pane` exists and supports raw attach before the server
    /// reserves a one-time token. Existing backend implementations remain
    /// source-compatible through the default unsupported result.
    fn validate_attach(&self, _pane: PaneRef) -> Result<(), IpcError> {
        Err(IpcError::Unsupported("validate_attach"))
    }

    /// Atomically registers `output` as the pane's raw PTY tap and snapshots
    /// the synthetic VT seed. The application implementation must perform
    /// both operations under one terminal lock acquisition. This method must
    /// return before any WebSocket write occurs. It can run after the lease
    /// moved on, so it must refuse a `generation` lower than the registered
    /// one, or one that [`Self::detach_attach`] ended.
    fn open_attach(
        &self,
        _pane: PaneRef,
        _generation: u64,
        _output: AttachOutputSender,
    ) -> Result<AttachSeed, IpcError> {
        Err(IpcError::Unsupported("open_attach"))
    }

    /// Takes a fresh seed and calls [`AttachOutputSender::resume_after_seed`]
    /// under one terminal lock acquisition, like [`Self::open_attach`].
    fn reseed_attach(&self, _pane: PaneRef, _generation: u64) -> Result<Reseed, IpcError> {
        Err(IpcError::Unsupported("reseed_attach"))
    }

    /// Delivers one raw binary client frame to the attached pane's PTY input
    /// path. The generation prevents a stale socket from writing into a newer
    /// attach lease. [`IpcError::NotReady`]: the pane has no room for the
    /// frame yet, so none of it was written.
    fn write_attach(
        &self,
        _pane: PaneRef,
        _generation: u64,
        _bytes: &[u8],
    ) -> Result<(), IpcError> {
        Err(IpcError::Unsupported("write_attach"))
    }

    /// Releases application-owned tap/input state for `generation` and every
    /// older one: of two takeovers in a row, the later may be reported first.
    /// The default is intentionally idempotent so legacy backends stay
    /// compatible.
    fn detach_attach(&self, _pane: PaneRef, _generation: u64) -> Result<(), IpcError> {
        Ok(())
    }

    /// A takeover gave the pane to `successor`: every older generation ends as
    /// in [`Self::detach_attach`], and its input that the PTY has not accepted
    /// is dropped, which a plain detach leaves queued.
    fn hand_over_attach(&self, pane: PaneRef, successor: u64) -> Result<(), IpcError> {
        self.detach_attach(pane, successor - 1)
    }

    /// Applies grid-first remote resize for an attached pane. A backend that
    /// queues it compares `generation` when it applies the size: the lease
    /// may have ended since.
    fn resize_pane(
        &self,
        _pane: PaneRef,
        _generation: u64,
        _cols: u16,
        _rows: u16,
    ) -> Result<(), IpcError> {
        Err(IpcError::Unsupported("resize_pane"))
    }

    fn take_asks(
        &self,
        _pane: PaneRef,
        _generation: u64,
        _colors: PaneColors,
    ) -> Result<(), IpcError> {
        Err(IpcError::Unsupported("take_asks"))
    }

    fn home_dir(&self) -> Option<String> {
        None
    }

    /// Called when a client's `noa.hello` is accepted, before the reply; the
    /// server drops the result when that client's connection ends.
    fn open_session(&self) -> Box<dyn Send> {
        Box::new(())
    }

    fn list_windows(&self) -> Result<Vec<WindowLayout>, IpcError> {
        Err(IpcError::Unsupported("list_windows"))
    }

    fn apply_layout(
        &self,
        _window_group: WindowRef,
        _expected_revision: Option<u64>,
        _change: LayoutChange,
    ) -> Result<LayoutApplied, IpcError> {
        Err(IpcError::Unsupported("apply_layout"))
    }

    /// One parsed `noa.timeline.*` request (`docs/specs/board-timeline.md`
    /// D2), called from the connection thread after its scope was checked;
    /// the result is the method's result object. A backend without a
    /// timeline service refuses every call as `unsupported`.
    fn timeline(&self, _call: TimelineCall) -> Result<serde_json::Value, TimelineError> {
        Err(TimelineError::unsupported())
    }

    /// Repository widgets are owned by a service independent of the GUI loop.
    fn widget(&self, _call: WidgetCall) -> Result<serde_json::Value, WidgetError> {
        Err(WidgetError::unsupported())
    }

    fn open_files(&self) -> Option<Box<dyn HostFiles>> {
        None
    }

    /// Capabilities this backend adds to `noa.hello` after the server's own
    /// ([`crate::protocol::SERVER_CAPABILITIES`]), e.g.
    /// [`crate::protocol::CAPABILITY_BOARD_TIMELINE_V1`] once its timeline
    /// service started (D5).
    fn capabilities(&self) -> Vec<&'static str> {
        Vec::new()
    }
}
