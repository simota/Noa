//! GUI-boundary glue between the GUI-agnostic `noa-ipc` crate and the
//! winit-owned `App` (noa-server spec §L2 "クレート配置 & 統合点"). Mirrors
//! the AppleScript bridge's two seams (`crate::macos_applescript`): reads go
//! through a main-thread-published, lock-guarded snapshot; mutations are
//! injected as a [`crate::events::UserEvent`] over the `EventLoopProxy` and
//! answered through a pending-request table (DEC-C — `UserEvent` derives
//! `Eq`, so no reply channel can live inside a variant).
//!
//! This module itself stays winit/wgpu-free (only `WindowId`/`PaneId` values
//! are threaded through as opaque `u64`s from callers) so it composes with
//! `noa-ipc`'s dependency-free `IpcBackend` contract.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, bounded};
use parking_lot::Mutex;

use noa_core::{CellAttrs, Color, GridSize};
use noa_grid::{Cell, EncodedHistoryRows, HistoryPage, Row as GridRow, Terminal};
use noa_ipc::protocol::{Span, SpanColor};
use noa_ipc::{
    AttachSeed, Attr, GridResult, HistoryAnswer, HistoryPosition, HostFiles, IpcBackend, IpcError,
    LayoutApplied, LayoutChange, PaneRef, Panel, PanelAgent, PanelExit, Row as WireRow,
    SpawnParams, SpawnTarget, SplitDirection, StyledRows, TextResult, TextSource, TimelineCall,
    TimelineError, WindowLayout, WindowRef, WireId,
};
use noa_remote::device::DeviceName;

use crate::app::{OpenSessions, ViewerAct, ViewerDevice};
use crate::events::UserEvent;
use crate::io_thread::{PtyInputQueue, QueueInputResult, RawAttachTap, TakenAsks};
use crate::remote_files::RemoteFiles;
use crate::session_store::{AgentKind, PreviewLine, SessionCard, SessionCardId};

/// Maps IPC-visible pane ids (minted, monotonic u64s — DEC-B) to/from the
/// internal `(WindowId, PaneId)` address a caller resolves through `App`. A
/// pane that has since closed is caught by the liveness check every
/// `AppIpcBackend` call already performs against `App`'s live window/pane
/// set, so a stale registry entry only ever costs a `-32002 UnknownPane` —
/// never a stale mutation. `prune` additionally drops entries for panes gone
/// from the current snapshot (`App::sync_ipc_snapshot`), since `WindowId`/
/// `PaneId` are never reused and a closed pane's key can't reappear.
#[derive(Default)]
pub(crate) struct IpcRegistry {
    next_id: u64,
    by_pane: HashMap<(u64, u64), u64>,
    by_id: HashMap<u64, (u64, u64)>,
}

impl IpcRegistry {
    /// Returns the existing id for `(window_id, pane_id)`, minting a fresh
    /// one on first sight.
    pub(crate) fn mint(&mut self, window_id: u64, pane_id: u64) -> u64 {
        if let Some(id) = self.by_pane.get(&(window_id, pane_id)) {
            return *id;
        }
        self.next_id += 1;
        let id = self.next_id;
        self.by_pane.insert((window_id, pane_id), id);
        self.by_id.insert(id, (window_id, pane_id));
        id
    }

    pub(crate) fn resolve(&self, ipc_id: u64) -> Option<(u64, u64)> {
        self.by_id.get(&ipc_id).copied()
    }

    /// Removes every entry whose `(window_id, pane_id)` key is absent from
    /// `live_keys`.
    pub(crate) fn prune(&mut self, live_keys: &std::collections::HashSet<(u64, u64)>) {
        self.by_pane.retain(|key, id| {
            let live = live_keys.contains(key);
            if !live {
                self.by_id.remove(id);
            }
            live
        });
    }

    /// Pane-dnd P2-1: move `old`'s existing registration to `new`,
    /// preserving its minted ipc id — mirrors `SessionStore::rekey` (same id,
    /// new key). Without this, a cross-tab move leaves the registration
    /// keyed under the pane's old `(window_id, pane_id)`; the next
    /// `sync_ipc_snapshot` tick then sees no live pane at that key (`prune`)
    /// and mints a *brand-new* ipc id at the new key instead, changing the
    /// pane's wire-visible identity out from under any client that already
    /// resolved the old one. A no-op when `old` has no registration, or
    /// `new` is already registered (never expected in practice: `PaneId` is
    /// process-global and unique, so no other pane can occupy `new`).
    pub(crate) fn rekey(&mut self, old: (u64, u64), new: (u64, u64)) {
        if old == new || self.by_pane.contains_key(&new) {
            return;
        }
        let Some(id) = self.by_pane.remove(&old) else {
            return;
        };
        self.by_id.insert(id, new);
        self.by_pane.insert(new, id);
    }
}

/// The main-thread-published, lock-guarded read surface `AppIpcBackend`
/// serves `noa.listPanels`/`noa.getText`/`noa.getGrid` from — the read half
/// of the two-seam pattern (spec "制約": mutation via `EventLoopProxy` /
/// reads via shared snapshot). Rebuilt each `about_to_wait` tick by
/// `App::sync_ipc_snapshot`, mirroring `sync_applescript_snapshot`'s cadence
/// discipline.
#[derive(Default)]
pub(crate) struct IpcShared {
    pub(crate) registry: IpcRegistry,
    /// Wire-form panels, prebuilt so `noa.listPanels` and diffing never touch
    /// a `Terminal` lock. Shared, so a listing holds this lock only to take a
    /// reference, not to copy every panel.
    pub(crate) panels: Arc<Vec<Panel>>,
    pub(crate) windows: Option<Arc<Vec<WindowLayout>>>,
    /// `(window_id, pane_id) -> Arc<Mutex<Terminal>>` for the off-main-thread
    /// `getText`/`getGrid` reads (short-held lock, per spec "制約").
    pub(crate) terminals: HashMap<(u64, u64), Arc<Mutex<Terminal>>>,
    /// Pane-local raw attach endpoints. Unlike `terminals`, these are wired
    /// eagerly at pane spawn so an attach does not wait for the coarse read
    /// snapshot refresh.
    pub(crate) attach_panes: HashMap<(u64, u64), IpcAttachPane>,
    /// Ipc ids of panes that left `panels` while their Surface lived on.
    /// `App::sync_ipc_snapshot` reports one in `removedPaneIds` if its Surface
    /// closes before it is listed again; it is in neither listing by then.
    pub(crate) unlisted_live: std::collections::HashSet<u64>,
    pub(crate) operators: HashMap<u64, DeviceName>,
}

impl IpcShared {
    /// Pane-dnd P2-1/L2(e): move a pane's IPC registrations — its minted
    /// registry id, its raw-attach registration, and its `terminals` read
    /// handle — to its new window key after a cross-tab move, so a live raw
    /// attach connection and its wire-visible ipc id both survive the move
    /// instead of the registry entry being pruned and re-minted (severing
    /// the attach) on the next `App::sync_ipc_snapshot` tick.
    ///
    /// P2-4 (review round 4): `terminals` *is* rebuilt fresh from the live
    /// `Surface` set on every `sync_ipc_snapshot` tick, but that tick only
    /// runs on its own `about_to_wait` cadence — a `getText`/`getGrid` call
    /// landing between this move committing and the next tick would
    /// otherwise resolve the pane's ipc id through `registry` (already
    /// rekeyed, above) to its new key, then find no entry for it in
    /// `terminals` (still under the old key) and fail the lookup as a
    /// spurious `PaneClosed`. Moving it here, in the same lock as the other
    /// two maps, closes that window instead of leaving it open until
    /// whenever the next tick happens to run.
    pub(crate) fn rekey_pane(&mut self, old: (u64, u64), new: (u64, u64)) {
        self.registry.rekey(old, new);
        if old != new
            && let Some(attach) = self.attach_panes.remove(&old)
        {
            self.attach_panes.insert(new, attach);
        }
        if old != new
            && let Some(terminal) = self.terminals.remove(&old)
        {
            self.terminals.insert(new, terminal);
        }
    }

    /// P2 (review round 11): resolve a pane's ipc id to its live `terminals`
    /// read handle in a *single* lock hold. `getText`/`getGrid` previously
    /// resolved the id (locking, then unlocking) and only then looked the
    /// handle up under a second lock acquisition — a cross-tab
    /// [`Self::rekey_pane`] interleaving between the two moved the terminal
    /// to the new key, so the second lookup missed the (now stale) resolved
    /// key and failed as a spurious `PaneClosed` for a live pane. Doing both
    /// the registry resolution and the handle clone here, under one lock,
    /// closes that window — a rekey can only run entirely before or entirely
    /// after, and either ordering resolves a matching key/handle pair.
    /// Mirrors [`AppIpcBackend::resolve_attach_pane`]'s single-lock shape.
    pub(crate) fn resolve_terminal(&self, pane: PaneRef) -> Result<Arc<Mutex<Terminal>>, IpcError> {
        let key = self.registry.resolve(pane).ok_or(IpcError::UnknownPane)?;
        self.terminals
            .get(&key)
            .cloned()
            .ok_or(IpcError::PaneClosed)
    }

    fn is_operated_by(&self, pane: PaneRef, device: &DeviceName) -> bool {
        let window = self.registry.resolve(pane).map(|(window, _)| window);
        window.and_then(|window| self.operators.get(&window)) == Some(device)
    }

    pub(crate) fn resolve_attach_pane(&self, pane: PaneRef) -> Result<IpcAttachPane, IpcError> {
        let key = self.registry.resolve(pane).ok_or(IpcError::UnknownPane)?;
        self.attach_panes
            .get(&key)
            .cloned()
            .ok_or(IpcError::PaneClosed)
    }
}

/// The local pane resources needed by the raw attach backend. Clones retain
/// the pane endpoint but [`RawAttachTap::shutdown`] permanently rejects a
/// raced open after the pane has closed.
#[derive(Clone)]
pub(crate) struct IpcAttachPane {
    terminal: Arc<Mutex<Terminal>>,
    raw_output: RawAttachTap,
    input: PtyInputQueue,
}

impl IpcAttachPane {
    pub(crate) fn new(
        terminal: Arc<Mutex<Terminal>>,
        raw_output: RawAttachTap,
        input: PtyInputQueue,
    ) -> Self {
        Self {
            terminal,
            raw_output,
            input,
        }
    }

    fn validate(&self) -> Result<(), IpcError> {
        self.raw_output
            .is_available()
            .then_some(())
            .ok_or(IpcError::PaneClosed)
    }

    fn open(
        &self,
        generation: u64,
        output: noa_ipc::AttachOutputSender,
    ) -> Result<AttachSeed, IpcError> {
        // This is the seed/live ordering boundary: the io thread also takes
        // this Terminal lock before parsing bytes and cloning the raw sink.
        // No socket or backpressured channel send occurs in this section.
        let mut terminal = self.terminal.lock();
        let seed = self
            .raw_output
            .register_and_seed(generation, output, &terminal)
            .map_err(|()| IpcError::PaneClosed)?;
        self.raw_output.end_asks_before(generation, &mut terminal);
        Ok(seed)
    }

    fn reseed(&self, generation: u64) -> Result<noa_ipc::Reseed, IpcError> {
        let terminal = self.terminal.lock();
        self.raw_output
            .reseed(generation, &terminal)
            .map_err(|()| IpcError::PaneClosed)
    }

    fn write(&self, generation: u64, bytes: &[u8]) -> Result<(), IpcError> {
        match self.raw_output.queue_input(generation, &self.input, bytes) {
            Ok(QueueInputResult::Queued | QueueInputResult::Deferred) => Ok(()),
            Ok(QueueInputResult::Dropped) => Err(IpcError::NotReady(
                "the pane has not read its earlier input".to_string(),
            )),
            Ok(QueueInputResult::Disconnected) => Err(IpcError::PaneClosed),
            Err(()) => Err(IpcError::PaneClosed),
        }
    }

    pub(crate) fn apply_to_terminal<T>(
        &self,
        generation: u64,
        apply: impl FnOnce(&mut Terminal) -> T,
    ) -> Result<T, IpcError> {
        let mut terminal = self.terminal.lock();
        self.raw_output
            .apply_to_terminal(generation, &mut terminal, apply)
            .map_err(|()| IpcError::PaneClosed)
    }

    pub(crate) fn note_heard(&self, generation: u64) {
        self.raw_output.note_heard(generation);
    }

    fn detach(&self, generation: u64) {
        self.raw_output.detach(generation);
    }

    fn hand_over(&self, successor: u64) -> Result<(), IpcError> {
        self.raw_output.hand_over(successor);
        self.raw_output
            .end_asks_before(successor, &mut self.terminal.lock());
        self.validate()
    }

    pub(crate) fn cwd(&self) -> Option<String> {
        self.terminal.lock().cwd.clone()
    }

    pub(crate) fn shutdown(&self) {
        self.raw_output.shutdown();
    }
}

/// One in-flight IPC mutation awaiting the main thread's reply (DEC-C).
pub(crate) struct PendingIpcAction {
    pub(crate) action: IpcActionKind,
    pub(crate) reply: Sender<Result<IpcActionReply, IpcError>>,
}

/// GUI-owned mutations, re-validated and executed on the main thread through
/// the same internal methods the existing `UserEvent` arms already call.
pub(crate) enum IpcActionKind {
    FocusPane {
        pane: PaneRef,
    },
    NewTab {
        window: Option<WindowRef>,
    },
    Split {
        pane: PaneRef,
        direction: SplitDirection,
    },
    ClosePane {
        pane: PaneRef,
    },
    SendText {
        pane: PaneRef,
        text: String,
        paste: bool,
        require_paste_mode: bool,
        refuse_shell: bool,
    },
    ResizePane {
        pane: PaneRef,
        generation: u64,
        cols: u16,
        rows: u16,
    },
    ViewerAct {
        pane: PaneRef,
        generation: u64,
        viewer: ViewerDevice,
        act: ViewerAct,
    },
    ViewerLeft {
        pane: PaneRef,
        generation: u64,
    },
    /// `noa.newTab`/`noa.split` with agent-orchestration extensions.
    Spawn {
        target: SpawnTarget,
        params: SpawnParams,
    },
    ApplyLayout {
        window_group: WindowRef,
        expected_revision: Option<u64>,
        change: LayoutChange,
    },
    SetClipboardImage {
        png: Vec<u8>,
    },
}

pub(crate) enum IpcActionReply {
    Ok,
    NewPane(PaneRef),
    LayoutApplied(LayoutApplied),
}

/// The shared pending-request table `UserEvent::IpcAction` resolves against.
pub(crate) type IpcPendingTable = Arc<Mutex<HashMap<u64, PendingIpcAction>>>;

/// How long a connection thread blocks for the main thread's reply before
/// treating the request as failed (guards against a wedged event loop). A
/// mutation that times out here may still land on the pty/window state
/// later — the main thread keeps executing the already-dispatched
/// `UserEvent::IpcAction` regardless of whether anyone is still waiting on
/// `rx`, it just fails to deliver a reply. Callers observe this as an
/// `OutcomeUnknown` error (-32009), since the action may succeed; v1 accepts
/// at-least-once/timeout-may-still-execute semantics for `control`/`input`
/// mutations rather than adding a cancellation path (spec F-7).
const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);

const ATTACH_END_POLL: Duration = Duration::from_millis(50);

/// Hard ceiling on `noa.getGrid`'s `rowCount`, independent of the client's
/// requested value (F-1 / NFR-2/NFR-4): bounds how many rows a single call
/// walks under the `Terminal` lock, regardless of `cap_grid_rows`' later
/// byte-budget trim. Sized generously above the 256KiB response cap's
/// typical row count so `hasMore` paging — not this clamp — is normally
/// what limits a response.
const MAX_GRID_ROWS_PER_REQUEST: u64 = 2048;

const ROOM_FOR_THE_FRAME_OF_A_PAGE_BYTES: usize = 1024;
const HISTORY_PAGE_BUDGET_BYTES: usize =
    noa_ipc::MAX_HISTORY_PAGE_BYTES - ROOM_FOR_THE_FRAME_OF_A_PAGE_BYTES;

fn terminal_text_result(
    terminal: &mut Terminal,
    source: TextSource,
    max_bytes: usize,
) -> TextResult {
    let (text, truncated) = match source {
        // Read the live bottom rows regardless of local scrollback so IPC
        // readers (e.g. `+ctl wait --stall`, `read`, board) observe ongoing
        // output while a user scrolls through history.
        TextSource::Screen => (screen_text(terminal.active().live_rows()), false),
        // Walks rows from the tail under the lock rather than
        // materializing the full `scrollback_text()` and truncating
        // after the fact (F-1 / NFR-4).
        TextSource::Scrollback => terminal.scrollback_text_tail(max_bytes).unwrap_or_default(),
    };
    TextResult {
        text,
        truncated,
        alternate_screen: terminal.active_is_alt,
    }
}

fn terminal_grid_result(terminal: &Terminal, start_row: u64, row_count: u64) -> GridResult {
    let cols = terminal.active().cols as u32;
    let coordinate_generation = terminal.grid_coordinate_generation();
    let oldest_row = terminal.active_oldest_row() as u64;
    let next_row = terminal.active_next_row() as u64;
    // Clamp independent of `cap_grid_rows`' later byte-budget trim (F-1):
    // never loop over an unclamped client-supplied `row_count` while holding
    // the `Terminal` lock.
    let clamped_row_count = row_count.min(MAX_GRID_ROWS_PER_REQUEST);
    let requested_end = start_row.saturating_add(row_count).min(next_row);
    let start = start_row.max(oldest_row).min(next_row);
    let end = start
        .saturating_add(clamped_row_count)
        .min(requested_end)
        .min(next_row)
        .max(start);
    let has_more = end < requested_end;
    let rows = (start..end)
        .filter_map(|y| {
            terminal
                .active_absolute_row(y as usize)
                .map(|grid_row| WireRow {
                    row: y,
                    spans: row_to_spans(&grid_row),
                })
        })
        .collect();
    GridResult {
        cols,
        coordinate_generation,
        oldest_row,
        next_row,
        rows,
        has_more,
    }
}

pub(crate) type EventSink = Arc<dyn Fn(UserEvent) -> bool + Send + Sync>;

/// The `noa-ipc` backend implementation wired to a running `App`. Cheap to
/// clone; every clone shares the same registry/snapshot/pending-table state.
#[derive(Clone)]
pub(crate) struct AppIpcBackend {
    pub(crate) shared: Arc<Mutex<IpcShared>>,
    pub(crate) events: EventSink,
    pub(crate) pending: IpcPendingTable,
    pub(crate) next_request: Arc<AtomicU64>,
    /// The board timeline service (`docs/specs/board-timeline.md` D2/D5);
    /// `None` when it did not start. The capability is absent then, and
    /// while its store did not open.
    pub(crate) timeline: Option<Arc<crate::timeline::TimelineHandle>>,
    pub(crate) widgets: Option<Arc<crate::widget::WidgetHandle>>,
    pub(crate) clients: OpenSessions,
    pub(crate) viewer: Option<ViewerDevice>,
}

impl AppIpcBackend {
    /// The timeline service when its store opened (L2-5: a store that
    /// cannot be opened leaves the capability out, as a service that did
    /// not start does). Waits for the service's first answer, on the
    /// connection thread.
    fn open_timeline(&self) -> Option<&crate::timeline::TimelineHandle> {
        self.timeline
            .as_deref()
            .filter(|timeline| timeline.opened())
    }

    /// Resolve a pane's ipc id to its live `terminals` read handle under a
    /// single `IpcShared` lock (P2 review round 11) — see
    /// [`IpcShared::resolve_terminal`] for why the resolution and the handle
    /// clone must not straddle two lock acquisitions.
    fn resolve_terminal(&self, pane: PaneRef) -> Result<Arc<Mutex<Terminal>>, IpcError> {
        self.shared.lock().resolve_terminal(pane)
    }

    fn resolve_attach_pane(&self, pane: PaneRef) -> Result<IpcAttachPane, IpcError> {
        self.shared.lock().resolve_attach_pane(pane)
    }

    fn post(
        &self,
        action: IpcActionKind,
    ) -> Result<(u64, Receiver<Result<IpcActionReply, IpcError>>), IpcError> {
        let request_id = self.next_request.fetch_add(1, Ordering::SeqCst);
        let (tx, rx): (Sender<Result<IpcActionReply, IpcError>>, Receiver<_>) = bounded(1);
        self.pending
            .lock()
            .insert(request_id, PendingIpcAction { action, reply: tx });
        if !(self.events)(UserEvent::IpcAction { request_id }) {
            self.pending.lock().remove(&request_id);
            return Err(IpcError::Internal("event loop gone".to_string()));
        }
        Ok((request_id, rx))
    }

    fn become_operator(
        &self,
        pane: PaneRef,
        attach: &IpcAttachPane,
        generation: u64,
        viewer: &ViewerDevice,
    ) -> Result<(), IpcError> {
        if attach.raw_output.is_heard(generation)
            && self.shared.lock().is_operated_by(pane, &viewer.name)
        {
            return Ok(());
        }
        let (_, sized) = self.post(IpcActionKind::ViewerAct {
            pane,
            generation,
            viewer: viewer.clone(),
            act: ViewerAct::Typed,
        })?;
        loop {
            match sized.recv_timeout(ATTACH_END_POLL) {
                Ok(result) => return result.map(|_| ()),
                Err(RecvTimeoutError::Timeout) if attach.raw_output.is_active(generation) => {}
                Err(_) => return Err(IpcError::PaneClosed),
            }
        }
    }

    fn give_side_to(&self, pane: PaneRef, generation: u64, act: ViewerAct) -> Result<(), IpcError> {
        let (_, heard) = self.post(match &self.viewer {
            Some(viewer) => IpcActionKind::ViewerAct {
                pane,
                generation,
                viewer: viewer.clone(),
                act,
            },
            None => IpcActionKind::ViewerLeft {
                pane,
                generation: generation - 1,
            },
        })?;
        match heard.recv_timeout(REQUEST_TIMEOUT) {
            Ok(_) | Err(RecvTimeoutError::Timeout) => Ok(()),
            Err(RecvTimeoutError::Disconnected) => Err(IpcError::PaneClosed),
        }
    }

    /// Submit a mutation to the main thread and block for its reply
    /// (DEC-C). A dropped reply sender (main thread tore the pane down
    /// mid-flight) surfaces as `PaneClosed`; a timeout as `OutcomeUnknown`.
    fn submit(&self, action: IpcActionKind) -> Result<IpcActionReply, IpcError> {
        let (request_id, rx) = self.post(action)?;
        match rx.recv_timeout(REQUEST_TIMEOUT) {
            Ok(result) => result,
            Err(_) => {
                self.pending.lock().remove(&request_id);
                // Already dispatched: the main thread may still carry it out.
                Err(IpcError::OutcomeUnknown("request timed out".to_string()))
            }
        }
    }
}

impl IpcBackend for AppIpcBackend {
    fn list_panels(&self) -> Arc<Vec<Panel>> {
        Arc::clone(&self.shared.lock().panels)
    }

    fn get_text(
        &self,
        pane: PaneRef,
        source: TextSource,
        max_bytes: usize,
    ) -> Result<TextResult, IpcError> {
        let terminal = self.resolve_terminal(pane)?;
        let mut terminal = terminal.lock();
        Ok(terminal_text_result(&mut terminal, source, max_bytes))
    }

    fn get_grid(
        &self,
        pane: PaneRef,
        start_row: u64,
        row_count: u64,
    ) -> Result<GridResult, IpcError> {
        let terminal = self.resolve_terminal(pane)?;
        let terminal = terminal.lock();
        Ok(terminal_grid_result(&terminal, start_row, row_count))
    }

    fn get_history(
        &self,
        pane: PaneRef,
        before: HistoryPosition,
    ) -> Result<HistoryAnswer, IpcError> {
        let end = usize::try_from(before.end).unwrap_or(usize::MAX);
        let terminal = self.resolve_terminal(pane)?;
        let page = terminal
            .lock()
            .history_page(before.space.0, end, HISTORY_PAGE_BUDGET_BYTES);
        let rows = match page {
            HistoryPage::Rows(rows) => rows,
            HistoryPage::NothingOlder => return Ok(HistoryAnswer::NothingOlder),
            HistoryPage::OtherSpace => return Ok(HistoryAnswer::AnotherSpace),
        };
        let encoded = rows.encode();
        let EncodedHistoryRows { first, bytes } =
            encoded.ok_or_else(|| IpcError::Internal("a history page did not encode".into()))?;
        Ok(HistoryAnswer::Page(StyledRows {
            first: first as u64,
            encoded: bytes,
        }))
    }

    fn send_text(
        &self,
        pane: PaneRef,
        text: &str,
        paste: bool,
        require_paste_mode: bool,
        refuse_shell: bool,
    ) -> Result<(), IpcError> {
        self.submit(IpcActionKind::SendText {
            pane,
            text: text.to_string(),
            paste,
            require_paste_mode,
            refuse_shell,
        })
        .map(|_| ())
    }

    fn focus_pane(&self, pane: PaneRef) -> Result<(), IpcError> {
        self.submit(IpcActionKind::FocusPane { pane }).map(|_| ())
    }

    fn new_tab(&self, window: Option<WindowRef>) -> Result<PaneRef, IpcError> {
        match self.submit(IpcActionKind::NewTab { window })? {
            IpcActionReply::NewPane(pane) => Ok(pane),
            _ => Err(IpcError::Internal("new_tab returned no pane".to_string())),
        }
    }

    fn split(&self, pane: PaneRef, direction: SplitDirection) -> Result<PaneRef, IpcError> {
        match self.submit(IpcActionKind::Split { pane, direction })? {
            IpcActionReply::NewPane(pane) => Ok(pane),
            _ => Err(IpcError::Internal("split returned no pane".to_string())),
        }
    }

    fn spawn(&self, target: SpawnTarget, params: SpawnParams) -> Result<PaneRef, IpcError> {
        match self.submit(IpcActionKind::Spawn { target, params })? {
            IpcActionReply::NewPane(id) => Ok(id),
            _ => Err(IpcError::Internal("unexpected reply".to_string())),
        }
    }

    fn close_pane(&self, pane: PaneRef) -> Result<(), IpcError> {
        self.submit(IpcActionKind::ClosePane { pane }).map(|_| ())
    }

    fn validate_attach(&self, pane: PaneRef) -> Result<(), IpcError> {
        self.resolve_attach_pane(pane)?.validate()
    }

    fn open_attach(
        &self,
        pane: PaneRef,
        generation: u64,
        output: noa_ipc::AttachOutputSender,
    ) -> Result<AttachSeed, IpcError> {
        let attach = self.resolve_attach_pane(pane)?;
        self.give_side_to(pane, generation, ViewerAct::Opened)?;
        attach.open(generation, output)
    }

    fn reseed_attach(&self, pane: PaneRef, generation: u64) -> Result<noa_ipc::Reseed, IpcError> {
        self.resolve_attach_pane(pane)?.reseed(generation)
    }

    fn write_attach(&self, pane: PaneRef, generation: u64, bytes: &[u8]) -> Result<(), IpcError> {
        let attach = self.resolve_attach_pane(pane)?;
        if let Some(viewer) = self.viewer.as_ref().filter(|_| !acts_by_itself(bytes)) {
            self.become_operator(pane, &attach, generation, viewer)?;
        }
        attach.write(generation, bytes)
    }

    fn detach_attach(&self, pane: PaneRef, generation: u64) -> Result<(), IpcError> {
        // A pane-close cleanup may already have removed the bridge. Detach is
        // intentionally idempotent, and a stale generation can never clear
        // a newer one because RawAttachTap performs the generation check.
        if let Ok(attach) = self.resolve_attach_pane(pane) {
            attach.detach(generation);
            if self.viewer.is_some() {
                self.post(IpcActionKind::ViewerLeft { pane, generation })?;
            }
        }
        Ok(())
    }

    fn hand_over_attach(&self, pane: PaneRef, successor: u64) -> Result<(), IpcError> {
        self.resolve_attach_pane(pane)?.hand_over(successor)?;
        self.give_side_to(pane, successor, ViewerAct::TookOver)
    }

    fn resize_pane(
        &self,
        pane: PaneRef,
        generation: u64,
        cols: u16,
        rows: u16,
    ) -> Result<(), IpcError> {
        self.resolve_attach_pane(pane)?.validate()?;
        self.submit(match &self.viewer {
            Some(viewer) => IpcActionKind::ViewerAct {
                pane,
                generation,
                viewer: viewer.clone(),
                act: ViewerAct::Wants(GridSize::new(cols, rows)),
            },
            None => IpcActionKind::ResizePane {
                pane,
                generation,
                cols,
                rows,
            },
        })
        .map(|_| ())
    }

    fn take_asks(
        &self,
        pane: PaneRef,
        generation: u64,
        colors: noa_ipc::PaneColors,
    ) -> Result<(), IpcError> {
        let Some(viewer) = &self.viewer else {
            return Err(IpcError::Unsupported("take_asks"));
        };
        let attach = self.resolve_attach_pane(pane)?;
        attach.validate()?;
        let asks = TakenAsks::new(attach.raw_output, generation, answer_colors(colors));
        self.submit(IpcActionKind::ViewerAct {
            pane,
            generation,
            viewer: viewer.clone(),
            act: ViewerAct::TakesAsks(Arc::new(asks)),
        })
        .map(|_| ())
    }

    fn home_dir(&self) -> Option<String> {
        self.viewer.as_ref()?;
        dirs::home_dir().map(|home| home.to_string_lossy().into_owned())
    }

    fn open_session(&self) -> Box<dyn Send> {
        Box::new(self.clients.join())
    }

    fn list_windows(&self) -> Result<Vec<WindowLayout>, IpcError> {
        let windows = self.shared.lock().windows.clone();
        windows
            .map(|windows| windows.as_ref().clone())
            .ok_or_else(|| IpcError::NotReady("the windows are not listed yet".to_string()))
    }

    fn apply_layout(
        &self,
        window_group: WindowRef,
        expected_revision: Option<u64>,
        change: LayoutChange,
    ) -> Result<LayoutApplied, IpcError> {
        match self.submit(IpcActionKind::ApplyLayout {
            window_group,
            expected_revision,
            change,
        })? {
            IpcActionReply::LayoutApplied(applied) => Ok(applied),
            _ => Err(IpcError::Internal("unexpected reply".to_string())),
        }
    }

    /// Answered by the timeline service thread, never the main thread: the
    /// panels snapshot `IpcShared` already publishes (as `listPanels`
    /// reads it) goes with the call, for its live bindings.
    fn timeline(&self, call: TimelineCall) -> Result<serde_json::Value, TimelineError> {
        let Some(timeline) = self.open_timeline() else {
            return Err(TimelineError::unsupported());
        };
        let panels = Arc::clone(&self.shared.lock().panels);
        timeline.call(call, panels)
    }

    fn widget(&self, call: noa_ipc::WidgetCall) -> Result<serde_json::Value, noa_ipc::WidgetError> {
        let Some(widgets) = self.widgets.as_ref().filter(|service| service.opened()) else {
            return Err(noa_ipc::WidgetError::unsupported());
        };
        widgets.call(call)
    }

    fn open_files(&self) -> Option<Box<dyn HostFiles>> {
        self.viewer.as_ref()?;
        let backend = self.clone();
        let set_clipboard = Box::new(move |png| {
            backend
                .submit(IpcActionKind::SetClipboardImage { png })
                .map(|_| ())
        });
        let files = RemoteFiles::new(Arc::clone(&self.shared), set_clipboard);
        Some(Box::new(files))
    }

    fn capabilities(&self) -> Vec<&'static str> {
        let mut capabilities = vec![
            noa_ipc::CAPABILITY_REMOTE_WINDOWS_V1,
            noa_ipc::CAPABILITY_ATTACH_ACKNOWLEDGE,
            noa_ipc::CAPABILITY_STYLED_HISTORY_V1,
        ];
        if self.viewer.is_some() {
            capabilities.push(noa_ipc::CAPABILITY_PANE_ASKS_V1);
            if crate::clipboard::TAKES_IMAGES {
                capabilities.push(noa_ipc::CAPABILITY_CLIPBOARD_IMAGE_V1);
            }
        }
        if self.open_timeline().is_some() {
            capabilities.push(noa_ipc::CAPABILITY_BOARD_TIMELINE_V1);
        }
        if self
            .widgets
            .as_ref()
            .is_some_and(|service| service.opened())
        {
            capabilities.push(noa_ipc::CAPABILITY_REPO_WIDGETS_V1);
            capabilities.push(noa_ipc::widget::CAPABILITY_WIDGET_OPERATIONS_V1);
        }
        capabilities
    }
}

fn acts_by_itself(bytes: &[u8]) -> bool {
    matches!(bytes, b"\x1b[I" | b"\x1b[O") || is_clipboard_answer(bytes)
}

pub(crate) fn is_clipboard_answer(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\x1b]52;") || bytes.starts_with(b"\x1b]5522;")
}

fn answer_colors(told: noa_ipc::PaneColors) -> noa_grid::AnswerColors {
    let rgb = |(r, g, b)| noa_core::Rgb::new(r, g, b);
    noa_grid::AnswerColors {
        foreground: rgb(told.foreground),
        background: rgb(told.background),
        cursor: rgb(told.cursor),
        palette: Box::new(told.palette.map(rgb)),
    }
}

/// Join screen rows into plain text for `noa.getText(source: "screen")` (live
/// rows) and AppleScript `contents` (visible viewport) (R-2). Trailing spaces
/// are trimmed per unwrapped row — a soft-wrapped row is full width, so its
/// trailing spaces are real content continued on the next row and must survive
/// the join (mirrors `noa-grid`'s `push_selected_row_text`). The trim tracks
/// each row's own start offset so it can never eat into a preceding wrapped
/// row's real trailing spaces.
pub(crate) fn screen_text<'a>(rows: impl IntoIterator<Item = &'a GridRow>) -> String {
    rows.into_iter().fold(String::new(), |mut out, row| {
        let before_len = out.len();
        // A wide glyph's spacer and the pad before a wide glyph wrapped to
        // the next row are layout, not text (as in selection extraction).
        let pad_x = row.ends_with_wide_pad().then(|| row.cells.len() - 1);
        for (x, cell) in row.cells.iter().enumerate() {
            if cell.attrs.contains(CellAttrs::WIDE_SPACER) || pad_x == Some(x) {
                continue;
            }
            cell.push_text_to(&mut out);
        }
        if !row.wrapped {
            while out.len() > before_len && out.ends_with(' ') {
                out.pop();
            }
            out.push('\n');
        }
        out
    })
}

/// Coalesce a grid row's cells into color/attr runs (mirrors
/// `io_thread::sidebar::preview_spans`' fg-only coalescing, widened to also
/// track bg/attrs per spec §L2 "Grid ペイロード").
pub(crate) fn row_to_spans(row: &GridRow) -> Vec<Span> {
    let mut spans: Vec<Span> = Vec::new();
    for cell in &row.cells {
        if cell.attrs.contains(CellAttrs::WIDE_SPACER) {
            continue;
        }
        let fg = wire_color(cell.fg);
        let bg = wire_color(cell.bg);
        let attrs = wire_attrs(cell);
        let same_style = spans
            .last()
            .is_some_and(|span: &Span| span.fg == fg && span.bg == bg && span.attrs == attrs);
        if same_style {
            let span = spans.last_mut().expect("checked above");
            cell.push_text_to(&mut span.text);
        } else {
            let mut text = String::new();
            cell.push_text_to(&mut text);
            spans.push(Span {
                text,
                fg,
                bg,
                attrs,
            });
        }
    }
    spans
}

fn wire_color(color: Color) -> Option<SpanColor> {
    match color {
        Color::Default => None,
        Color::Palette(index) => Some(SpanColor::Palette(index)),
        Color::Rgb(rgb) => Some(SpanColor::rgb(rgb.r, rgb.g, rgb.b)),
    }
}

fn wire_attrs(cell: &Cell) -> Option<Vec<Attr>> {
    let mut out = Vec::new();
    let attrs = cell.attrs;
    if attrs.contains(CellAttrs::BOLD) {
        out.push(Attr::Bold);
    }
    if attrs.contains(CellAttrs::FAINT) {
        out.push(Attr::Faint);
    }
    if attrs.contains(CellAttrs::ITALIC) {
        out.push(Attr::Italic);
    }
    if attrs.contains(CellAttrs::DOUBLE_UNDERLINE) {
        out.push(Attr::DoubleUnderline);
    } else if attrs.contains(CellAttrs::CURLY_UNDERLINE) {
        out.push(Attr::CurlyUnderline);
    } else if attrs.contains(CellAttrs::DOTTED_UNDERLINE) {
        out.push(Attr::DottedUnderline);
    } else if attrs.contains(CellAttrs::DASHED_UNDERLINE) {
        out.push(Attr::DashedUnderline);
    } else if attrs.contains(CellAttrs::UNDERLINE) {
        out.push(Attr::Underline);
    }
    if attrs.contains(CellAttrs::BLINK) {
        out.push(Attr::Blink);
    }
    if attrs.contains(CellAttrs::INVERSE) {
        out.push(Attr::Inverse);
    }
    if attrs.contains(CellAttrs::INVISIBLE) {
        out.push(Attr::Invisible);
    }
    if attrs.contains(CellAttrs::STRIKETHROUGH) {
        out.push(Attr::Strikethrough);
    }
    if attrs.contains(CellAttrs::OVERLINE) {
        out.push(Attr::Overline);
    }
    if out.is_empty() { None } else { Some(out) }
}

/// The per-pane facts `Panel` carries that live on the app's `Surface`
/// rather than on its `SessionCard` (agent-orchestration D1).
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct PanelSurfaceFacts {
    pub(crate) surface_id: Option<String>,
    pub(crate) exit: Option<crate::events::ChildExit>,
    pub(crate) parent_pane_id: Option<u64>,
    pub(crate) label: Option<String>,
    /// The directory the pane was spawned in, for `Panel.cwd` until shell
    /// integration (OSC 7) reports one.
    pub(crate) cwd: Option<String>,
    /// What an IPC spawn ran here (`Panel.spawn`).
    pub(crate) spawn: Option<noa_ipc::PanelSpawn>,
    /// The tab's Toggle Auto Approve state (`Panel.autoApprove`).
    pub(crate) auto_approve: Option<bool>,
}

/// `SessionCard` -> wire `Panel` (spec §L2 "ID モデル & Panel メタデータ":
/// "`SessionCard` を鏡写しにする"). `preview` reuses the card's own color
/// runs, converted through the same [`wire_color`] mapping as grid rows.
pub(crate) fn card_to_panel(
    ipc_id: u64,
    window_group_id: u64,
    window_id: u64,
    card: &SessionCard,
    attachable: bool,
    facts: PanelSurfaceFacts,
) -> Panel {
    Panel {
        window_group_id: window_group_id.into(),
        window_id: window_id.into(),
        pane_id: ipc_id.into(),
        name: card.display_name().to_string(),
        cwd: if card.cwd.is_empty() {
            facts.cwd.unwrap_or_default()
        } else {
            card.cwd.clone()
        },
        branch: card.branch.clone(),
        process: card.process.clone(),
        busy: card.busy,
        attention: card.attention,
        attachable,
        preview: card
            .preview
            .iter()
            .enumerate()
            .map(|(row, line)| preview_line_to_row(row as u64, line))
            .collect(),
        surface_id: facts.surface_id,
        agent: panel_agent(card),
        exit: facts.exit.map(|exit| PanelExit {
            code: exit.exit_code,
        }),
        parent_pane_id: facts.parent_pane_id.map(WireId),
        label: facts.label,
        spawn: facts.spawn,
        auto_approve: facts.auto_approve,
    }
}

/// A `Panel` for a live pane with no session card yet (an orchestrator's
/// worker before its first output): no name, cwd, or preview to show. An
/// agent spawned straight from argv still lists its `agent.kind`, as
/// `card_to_panel` does, so `send` waits for its bracketed paste.
pub(crate) fn bare_panel(
    ipc_id: u64,
    window_group_id: u64,
    window_id: u64,
    attachable: bool,
    agent_kind: AgentKind,
    facts: PanelSurfaceFacts,
) -> Panel {
    Panel {
        window_group_id: window_group_id.into(),
        window_id: window_id.into(),
        pane_id: ipc_id.into(),
        name: String::new(),
        cwd: facts.cwd.unwrap_or_default(),
        branch: None,
        process: None,
        busy: false,
        attention: false,
        attachable,
        preview: Vec::new(),
        surface_id: facts.surface_id,
        agent: agent_wire_kind(agent_kind).map(|kind| PanelAgent {
            kind: Some(kind.to_string()),
            state: None,
            detail: None,
            seq: 0,
            blocked: None,
        }),
        exit: facts.exit.map(|exit| PanelExit {
            code: exit.exit_code,
        }),
        parent_pane_id: facts.parent_pane_id.map(WireId),
        label: facts.label,
        spawn: facts.spawn,
        auto_approve: facts.auto_approve,
    }
}

/// `Panel.agent`: present when the pane runs a recognized agent or any
/// report has arrived (a report survives its agent leaving only until the
/// session store clears it).
fn panel_agent(card: &SessionCard) -> Option<PanelAgent> {
    let kind = agent_wire_kind(card.agent.kind);
    if kind.is_none() && card.agent_status.is_none() && card.agent_seq == 0 {
        return None;
    }
    Some(PanelAgent {
        kind: kind.map(str::to_string),
        state: card
            .agent_status
            .as_ref()
            .map(|status| agent_wire_state(status.state).to_string()),
        detail: card
            .agent_status
            .as_ref()
            .map(|status| status.detail.clone())
            .filter(|detail| !detail.is_empty()),
        seq: card.agent_seq,
        blocked: card
            .agent_status
            .as_ref()
            .and_then(|status| status.blocked)
            .map(|blocked| blocked.wire_name().to_string()),
    })
}

fn agent_wire_kind(kind: AgentKind) -> Option<&'static str> {
    match kind {
        AgentKind::ClaudeCode => Some("claude"),
        AgentKind::Codex => Some("codex"),
        AgentKind::Agy => Some("agy"),
        AgentKind::Generic => None,
    }
}

/// The `OSC 777;noa-agent` state names, which are also the wire names.
fn agent_wire_state(state: noa_grid::AgentState) -> &'static str {
    use noa_grid::AgentState;
    match state {
        AgentState::Running => "running",
        AgentState::Permission => "permission",
        AgentState::Input => "input",
        AgentState::Finished => "finished",
        AgentState::Error => "error",
    }
}

/// `row` is a 0-based index into `preview`'s lines, not an absolute grid
/// row — previews are relative to the pane's most recent viewport.
fn preview_line_to_row(row: u64, line: &PreviewLine) -> WireRow {
    WireRow {
        row,
        spans: line
            .iter()
            .map(|span| Span {
                text: span.text.clone(),
                fg: wire_color(span.fg),
                bg: None,
                attrs: None,
            })
            .collect(),
    }
}

/// `SessionCardId` -> the `(window_id, pane_id)` key `IpcRegistry`/
/// `IpcShared::terminals` index by.
pub(crate) fn registry_key(id: SessionCardId) -> (u64, u64) {
    (id.window_id.0, id.pane_id.get())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_store::{SessionDelta, SessionStore, SessionWindowId};
    use noa_core::Rgb;
    use noa_grid::cell::Cell;

    fn agent_card(process: Option<&str>) -> SessionCard {
        let mut store = crate::session_store::SessionStore::new();
        let id = SessionCardId::new(crate::session_store::SessionWindowId(1), noa_grid_pane(1));
        store.apply(crate::session_store::SessionDelta::Upsert {
            id,
            name: "agent".to_string(),
            cwd: "/repo".to_string(),
            busy: false,
            preview: None,
            updated_at: crate::localtime::wall_clock_now(),
            seq: 1,
        });
        store.apply(crate::session_store::SessionDelta::Process {
            id,
            process: process.map(str::to_string),
        });
        store.get(&id).unwrap().clone()
    }

    fn noa_grid_pane(id: u64) -> crate::split_tree::PaneId {
        crate::split_tree::PaneId::new(id)
    }

    // agent-orchestration D1.
    #[test]
    fn panel_carries_agent_kind_state_and_surface_facts() {
        let mut card = agent_card(Some("codex"));
        card.agent_status = Some(noa_grid::AgentStatus {
            state: noa_grid::AgentState::Permission,
            detail: "Bash".to_string(),
            blocked: Some(noa_grid::AgentBlock::Permission),
            app: Some("codex".to_string()),
        });
        card.agent_seq = 4;
        let facts = PanelSurfaceFacts {
            auto_approve: None,
            surface_id: Some("0x00000000000000aa".to_string()),
            exit: Some(crate::events::ChildExit {
                runtime_ms: 10,
                exit_code: Some(1),
            }),
            parent_pane_id: Some(3),
            label: Some("review".to_string()),
            cwd: None,
            spawn: Some(noa_ipc::PanelSpawn {
                argv: vec!["codex".to_string(), "--yolo".to_string()],
                started_at: 1_700_000_000,
            }),
        };

        let panel = card_to_panel(8, 1, 2, &card, true, facts);

        assert_eq!(
            panel.agent,
            Some(PanelAgent {
                kind: Some("codex".to_string()),
                state: Some("permission".to_string()),
                detail: Some("Bash".to_string()),
                seq: 4,
                blocked: Some("permission".to_string()),
            })
        );
        assert_eq!(
            panel.spawn,
            Some(noa_ipc::PanelSpawn {
                argv: vec!["codex".to_string(), "--yolo".to_string()],
                started_at: 1_700_000_000,
            })
        );
        assert_eq!(panel.exit, Some(PanelExit { code: Some(1) }));
        assert_eq!(panel.surface_id.as_deref(), Some("0x00000000000000aa"));
        assert_eq!(panel.parent_pane_id, Some(WireId(3)));
        assert_eq!(panel.label.as_deref(), Some("review"));
    }

    #[test]
    fn a_plain_shell_panel_has_no_agent_or_orchestration_fields() {
        let panel = card_to_panel(
            8,
            1,
            2,
            &agent_card(Some("zsh")),
            true,
            PanelSurfaceFacts::default(),
        );

        assert!(panel.agent.is_none());
        assert!(panel.exit.is_none() && panel.parent_pane_id.is_none() && panel.label.is_none());
    }

    #[test]
    fn a_panel_carries_its_tabs_auto_approve_state() {
        let on = PanelSurfaceFacts {
            auto_approve: Some(true),
            ..PanelSurfaceFacts::default()
        };
        let card = agent_card(Some("claude"));
        assert_eq!(
            card_to_panel(8, 1, 2, &card, true, on.clone()).auto_approve,
            Some(true)
        );
        assert_eq!(
            bare_panel(8, 1, 2, true, AgentKind::Generic, on).auto_approve,
            Some(true)
        );
        assert_eq!(
            card_to_panel(8, 1, 2, &card, true, PanelSurfaceFacts::default()).auto_approve,
            None
        );
    }

    // Review finding: every spawned worker listed `"cwd":""`, since only
    // shell integration fills the card's cwd; the spawn's directory stands
    // in until it does.
    #[test]
    fn a_spawned_panes_cwd_stands_in_until_its_shell_reports_one() {
        let facts = PanelSurfaceFacts {
            cwd: Some("/repo-wt/fix".to_string()),
            ..PanelSurfaceFacts::default()
        };
        let mut card = agent_card(Some("claude"));
        card.cwd = String::new();
        assert_eq!(
            card_to_panel(8, 1, 2, &card, true, facts.clone()).cwd,
            "/repo-wt/fix"
        );
        assert_eq!(
            bare_panel(8, 1, 2, true, AgentKind::Generic, facts.clone()).cwd,
            "/repo-wt/fix"
        );

        card.cwd = "/repo-wt/fix/crates".to_string();
        assert_eq!(
            card_to_panel(8, 1, 2, &card, true, facts).cwd,
            "/repo-wt/fix/crates"
        );
    }

    // Review finding (REL-01): a worker spawned into an agent is listed
    // bare until its first output; its argv already names the agent.
    #[test]
    fn a_bare_panel_takes_its_agent_kind_from_the_spawn_argv() {
        let id = SessionCardId::new(SessionWindowId(2), noa_grid_pane(8));
        for (argv0, expected) in [
            (Some("/usr/local/bin/codex"), Some("codex")),
            (Some("./deploy.sh"), None),
            (None, None),
        ] {
            let mut store = SessionStore::new();
            if let Some(argv0) = argv0 {
                store.register_spawn(id, AgentKind::from_spawn(argv0));
            }
            let panel = bare_panel(
                8,
                1,
                2,
                true,
                store.pending_agent_kind(id),
                PanelSurfaceFacts::default(),
            );
            assert_eq!(
                panel.agent.and_then(|agent| agent.kind).as_deref(),
                expected
            );
        }
    }

    #[test]
    fn a_recognized_agent_without_reports_still_has_its_kind() {
        let panel = card_to_panel(
            8,
            1,
            2,
            &agent_card(Some("claude")),
            true,
            PanelSurfaceFacts::default(),
        );

        assert_eq!(
            panel.agent,
            Some(PanelAgent {
                kind: Some("claude".to_string()),
                state: None,
                detail: None,
                seq: 0,
                blocked: None,
            })
        );
    }

    // Observed live: a worker spawned as `spawn -- claude` (no shell) listed
    // `agent: {seq, state}` without a kind, since no foreground process was
    // ever recorded for it. The report's app names it, else the spawn argv.
    #[test]
    fn a_pane_without_a_process_takes_its_kind_from_the_report_or_the_spawn() {
        let id = SessionCardId::new(SessionWindowId(2), noa_grid_pane(8));
        for (argv0, app, expected) in [
            (Some("claude"), Some("antigravity"), Some("agy")),
            (Some("/opt/bin/claude"), None, Some("claude")),
            (None, None, None),
            (Some("make"), None, None),
        ] {
            let mut store = SessionStore::new();
            if let Some(argv0) = argv0 {
                store.register_spawn(id, AgentKind::from_spawn(argv0));
            }
            let at = crate::localtime::wall_clock_now();
            store.apply(SessionDelta::Upsert {
                id,
                name: "worker".into(),
                cwd: String::new(),
                busy: false,
                preview: None,
                updated_at: at,
                seq: 1,
            });
            store.apply(SessionDelta::AgentStatus {
                id,
                status: Some(noa_grid::AgentStatus {
                    state: noa_grid::AgentState::Running,
                    detail: String::new(),
                    blocked: None,
                    app: app.map(str::to_string),
                }),
                at,
                reports: 1,
            });
            let card = store.get(&id).unwrap();
            let panel = card_to_panel(8, 1, 2, card, true, PanelSurfaceFacts::default());
            assert_eq!(panel.agent.unwrap().kind.as_deref(), expected);
        }
    }

    // AU-01: `blocked` comes only from an `OSC 7501` blocked report, so a
    // hook's `input` (no `blocked`) is told apart from a question dialog.
    #[test]
    fn only_a_blocked_report_sets_blocked() {
        let mut card = agent_card(Some("claude"));
        let blocked = |card: &SessionCard| {
            card_to_panel(8, 1, 2, card, true, PanelSurfaceFacts::default())
                .agent
                .and_then(|agent| agent.blocked)
        };
        card.agent_status = Some(noa_grid::AgentStatus {
            state: noa_grid::AgentState::Input,
            detail: String::new(),
            blocked: Some(noa_grid::AgentBlock::Question),
            app: Some("claude-code".to_string()),
        });
        assert_eq!(blocked(&card).as_deref(), Some("question"));

        card.agent_status = Some(noa_grid::AgentStatus {
            state: noa_grid::AgentState::Input,
            detail: String::new(),
            blocked: None,
            app: None,
        });
        assert_eq!(blocked(&card), None);
    }

    #[test]
    fn registry_mint_is_idempotent_and_resolves_both_ways() {
        let mut registry = IpcRegistry::default();
        let first = registry.mint(10, 1);
        let second = registry.mint(10, 1);
        assert_eq!(
            first, second,
            "minting the same pane twice returns the same id"
        );

        let third = registry.mint(10, 2);
        assert_ne!(first, third);

        assert_eq!(registry.resolve(first), Some((10, 1)));
        assert_eq!(
            registry.resolve(999),
            None,
            "unminted id resolves to nothing"
        );
    }

    #[test]
    fn prune_drops_entries_absent_from_the_live_set_and_keeps_the_rest() {
        let mut registry = IpcRegistry::default();
        let closed = registry.mint(10, 1);
        let kept = registry.mint(10, 2);

        let mut live = std::collections::HashSet::new();
        live.insert((10, 2));
        registry.prune(&live);

        assert_eq!(
            registry.resolve(closed),
            None,
            "pane absent from the live set is pruned"
        );
        assert_eq!(
            registry.resolve(kept),
            Some((10, 2)),
            "pane present in the live set survives"
        );

        // A closed pane's id never comes back, even if its key is minted
        // again (fresh id, not a resurrection of the pruned one).
        let reminted = registry.mint(10, 1);
        assert_ne!(reminted, closed);
    }

    // Pane-dnd P2-1: a cross-tab move must preserve the pane's minted ipc id
    // under its new `(window_id, pane_id)` key — not prune the old key and
    // mint a fresh id, which would change the pane's wire-visible identity
    // out from under a client that already resolved the old one.
    #[test]
    fn rekey_preserves_the_minted_id_under_the_new_key() {
        let mut registry = IpcRegistry::default();
        let other = registry.mint(10, 2);
        let id = registry.mint(10, 1);

        registry.rekey((10, 1), (20, 1));

        assert_eq!(
            registry.resolve(id),
            Some((20, 1)),
            "the id now resolves to the new key"
        );
        assert_eq!(
            registry.by_pane.get(&(10, 1)),
            None,
            "the old key is no longer registered"
        );
        assert_eq!(
            registry.mint(20, 1),
            id,
            "re-minting the new key returns the same (preserved) id, not a fresh one"
        );
        assert_eq!(
            registry.resolve(other),
            Some((10, 2)),
            "an unrelated pane's registration is untouched"
        );
    }

    // P2-4 (pane-dnd review round 4): `IpcShared::rekey_pane` must move all
    // three of a pane's registrations — registry id, raw-attach endpoint,
    // *and* its `terminals` read handle — to the new key in the same call,
    // not just the first two. A `getText`/`getGrid` landing between a
    // cross-tab move and the next `sync_ipc_snapshot` tick resolves the
    // pane's ipc id through the (already-rekeyed) registry, so a stale
    // `terminals` entry would fail that lookup as a spurious `PaneClosed`.
    #[test]
    fn rekey_pane_moves_registry_attach_and_terminals_to_the_new_key() {
        let mut shared = IpcShared::default();
        let ipc_id = shared.registry.mint(10, 1);
        let terminal = Arc::new(Mutex::new(Terminal::new(noa_core::GridSize::new(80, 24))));
        shared.terminals.insert((10, 1), terminal.clone());
        let (queue, _rx) = crate::io_thread::input_channel();
        shared.attach_panes.insert(
            (10, 1),
            IpcAttachPane::new(terminal.clone(), RawAttachTap::default(), queue),
        );

        shared.rekey_pane((10, 1), (20, 1));

        assert_eq!(
            shared.registry.resolve(ipc_id),
            Some((20, 1)),
            "the minted registry id follows the pane"
        );
        assert!(
            !shared.terminals.contains_key(&(10, 1)),
            "the old terminals key is gone"
        );
        assert!(
            Arc::ptr_eq(
                shared
                    .terminals
                    .get(&(20, 1))
                    .expect("terminal moved to the new key"),
                &terminal
            ),
            "the same terminal handle follows the pane, not a fresh lookup"
        );
        assert!(
            !shared.attach_panes.contains_key(&(10, 1)),
            "the old attach_panes key is gone"
        );
        assert!(
            shared.attach_panes.contains_key(&(20, 1)),
            "the raw-attach registration follows the pane"
        );
    }

    // P2 (pane-dnd review round 11): `getText`/`getGrid` must resolve the
    // pane's ipc id AND clone its `terminals` handle under one lock. The old
    // two-phase path resolved the key, released the lock, then re-acquired it
    // to fetch the handle — a cross-tab `rekey_pane` interleaving between the
    // two moved the terminal off the resolved key, so the second lookup
    // missed and returned a spurious `PaneClosed` for a live pane. This test
    // pins the two-phase break (a key resolved *before* a rekey no longer
    // finds its terminal) and shows the single-call resolve still returns the
    // live handle.
    #[test]
    fn resolve_terminal_survives_a_rekey_that_breaks_the_two_phase_lookup() {
        let mut shared = IpcShared::default();
        let ipc_id = shared.registry.mint(10, 1);
        let terminal = Arc::new(Mutex::new(Terminal::new(noa_core::GridSize::new(80, 24))));
        shared.terminals.insert((10, 1), terminal.clone());

        // Phase 1 of the old path: resolve the id to its current key.
        let stale_key = shared
            .registry
            .resolve(ipc_id)
            .expect("live pane resolves before the move");
        assert_eq!(stale_key, (10, 1));

        // A cross-tab move rekeys the pane before the old path's phase 2.
        shared.rekey_pane((10, 1), (20, 1));
        assert!(
            !shared.terminals.contains_key(&stale_key),
            "the two-phase lookup would now miss: terminal moved off the resolved key"
        );

        // The single-lock resolve resolves the (rekeyed) id and clones its
        // handle together, so it returns the live terminal rather than a
        // spurious PaneClosed.
        let fetched = shared
            .resolve_terminal(ipc_id)
            .expect("live pane still resolves through the combined path");
        assert!(
            Arc::ptr_eq(&fetched, &terminal),
            "the combined resolve returns the same live handle at the new key"
        );
    }

    #[test]
    fn resolve_terminal_reports_unknown_pane_and_pane_closed_distinctly() {
        let mut shared = IpcShared::default();
        // An id that was never minted is UnknownPane.
        assert!(matches!(
            shared.resolve_terminal(999),
            Err(IpcError::UnknownPane)
        ));
        // A minted id whose terminal handle is absent is PaneClosed.
        let ipc_id = shared.registry.mint(10, 1);
        assert!(matches!(
            shared.resolve_terminal(ipc_id),
            Err(IpcError::PaneClosed)
        ));
    }

    #[test]
    fn rekey_is_a_no_op_when_the_old_key_has_no_registration_or_the_new_key_is_taken() {
        let mut registry = IpcRegistry::default();
        let a = registry.mint(10, 1);
        let b = registry.mint(10, 2);

        // Nothing registered under (99, 9) — rekeying it must not disturb
        // any existing entry.
        registry.rekey((99, 9), (100, 1));
        assert_eq!(registry.resolve(a), Some((10, 1)));
        assert_eq!(registry.resolve(b), Some((10, 2)));

        // The destination key is already taken by `b` — `a` must not
        // clobber it (this never occurs in practice, since `PaneId` is
        // process-global and unique, but the guard must still hold).
        registry.rekey((10, 1), (10, 2));
        assert_eq!(
            registry.resolve(a),
            Some((10, 1)),
            "a's registration is left in place when the destination is taken"
        );
        assert_eq!(registry.resolve(b), Some((10, 2)));
    }

    fn cell(ch: char, fg: Color) -> Cell {
        Cell {
            ch,
            fg,
            ..Cell::default()
        }
    }

    #[test]
    fn row_to_spans_coalesces_same_style_runs() {
        let row = GridRow::from_cells(
            vec![
                cell('a', Color::Default),
                cell('b', Color::Default),
                cell('c', Color::Rgb(Rgb::new(255, 0, 0))),
            ],
            false,
            false,
        );
        let spans = row_to_spans(&row);
        assert_eq!(
            spans.len(),
            2,
            "adjacent same-style cells fold into one span"
        );
        assert_eq!(spans[0].text, "ab");
        assert_eq!(spans[0].fg, None, "Color::Default omits the wire fg field");
        assert_eq!(spans[1].text, "c");
        assert_eq!(spans[1].fg, Some(SpanColor::rgb(255, 0, 0)));
    }

    #[test]
    fn screen_text_preserves_wrapped_row_trailing_spaces() {
        // R-2: a wrapped row's real trailing spaces must survive even when
        // the row after it is blank and unwrapped — the trim on the blank
        // row must not reach back across the row boundary into the wrapped
        // row's content.
        let wrapped = GridRow::from_cells(
            vec![
                cell('a', Color::Default),
                cell(' ', Color::Default),
                cell(' ', Color::Default),
            ],
            true,
            false,
        );
        let blank = GridRow::from_cells(vec![cell(' ', Color::Default)], false, false);
        let text = screen_text(&[wrapped, blank]);
        assert_eq!(
            text, "a  \n",
            "wrapped row's trailing spaces survive; only the blank row's own space is trimmed"
        );
    }

    #[test]
    fn screen_text_skips_wide_spacers_and_wrap_pads() {
        let wide = |ch| Cell {
            ch,
            attrs: CellAttrs::WIDE,
            ..Cell::default()
        };
        let spacer = || Cell {
            ch: ' ',
            attrs: CellAttrs::WIDE_SPACER,
            ..Cell::default()
        };
        let pad = Cell {
            ch: ' ',
            attrs: CellAttrs::WIDE_PAD,
            ..Cell::default()
        };
        let first = GridRow::from_cells(
            vec![
                wide('あ'),
                spacer(),
                wide('い'),
                spacer(),
                cell('-', Color::Default),
                pad,
            ],
            true,
            false,
        );
        let second = GridRow::from_cells(
            vec![
                wide('う'),
                spacer(),
                cell('A', Color::Default),
                cell(' ', Color::Default),
            ],
            false,
            false,
        );
        assert_eq!(screen_text(&[first, second]), "あい-うA\n");
    }

    #[test]
    fn wire_color_maps_every_color_variant() {
        assert_eq!(wire_color(Color::Default), None);
        assert_eq!(wire_color(Color::Palette(5)), Some(SpanColor::Palette(5)));
        assert_eq!(
            wire_color(Color::Rgb(Rgb::new(1, 2, 3))),
            Some(SpanColor::rgb(1, 2, 3))
        );
    }

    #[test]
    fn grid_result_reports_tail_bounds_and_stable_rows_after_eviction() {
        let mut terminal = Terminal::new(noa_core::GridSize::new(80, 4));
        let mut bytes = Vec::new();
        for i in 0..2_000 {
            bytes.extend_from_slice(format!("line-{i:04}-{}\r\n", "x".repeat(68)).as_bytes());
        }
        noa_vt::Stream::new().feed(&bytes, &mut terminal);
        terminal.set_scrollback_limit_bytes(1);

        let oldest = terminal.active_oldest_row() as u64;
        let next = terminal.active_next_row() as u64;
        let tail_start = next.saturating_sub(48).max(oldest);
        let result = terminal_grid_result(&terminal, tail_start, 48);

        assert!(oldest > 0, "test setup must evict retained scrollback");
        assert_eq!(result.oldest_row, oldest);
        assert_eq!(result.next_row, next);
        assert_eq!(
            result.coordinate_generation,
            terminal.grid_coordinate_generation()
        );
        assert_eq!(result.rows.first().map(|row| row.row), Some(tail_start));
        assert_eq!(result.rows.last().map(|row| row.row), Some(next - 1));
        assert!(result.rows.iter().all(|row| row.row >= oldest));
    }

    #[test]
    fn grid_result_applies_row_cap_after_the_evicted_prefix() {
        let mut terminal = Terminal::new(noa_core::GridSize::new(80, 4));
        let mut bytes = Vec::new();
        for i in 0..6_000 {
            bytes.extend_from_slice(format!("line-{i:04}-{}\r\n", "x".repeat(68)).as_bytes());
        }
        noa_vt::Stream::new().feed(&bytes, &mut terminal);
        terminal.set_scrollback_limit_bytes(1);

        let oldest = terminal.active_oldest_row() as u64;
        assert!(oldest > MAX_GRID_ROWS_PER_REQUEST);
        let result = terminal_grid_result(&terminal, 0, oldest + 1);

        assert_eq!(result.rows.len(), 1);
        assert_eq!(result.rows[0].row, oldest);
        assert!(!result.has_more);
    }

    #[test]
    fn text_result_screen_reads_live_rows_when_scrolled_back() {
        let mut terminal = Terminal::new(noa_core::GridSize::new(80, 24));
        let mut stream = noa_vt::Stream::new();
        let mut bytes = Vec::new();
        for i in 0..100 {
            bytes.extend_from_slice(format!("line-{i:03}\r\n").as_bytes());
        }
        stream.feed(&bytes, &mut terminal);
        terminal.scroll_viewport_up(30);
        assert_eq!(terminal.viewport_offset(), 30);

        stream.feed(b"LIVE-1\r\n", &mut terminal);
        let first = terminal_text_result(
            &mut terminal,
            TextSource::Screen,
            noa_ipc::protocol::DEFAULT_TEXT_MAX_BYTES,
        );
        assert!(
            first.text.contains("LIVE-1"),
            "screen text must read the live rows while scrolled back: {:?}",
            first.text
        );
        assert!(
            !first.text.contains("line-050"),
            "screen text must not return the scrolled-back viewport: {:?}",
            first.text
        );

        // Further output pushes more rows into scrollback (pinning the scrolled
        // viewport), while live rows keep changing — stall detection depends on
        // getText(screen) observing the live change.
        stream.feed(b"LIVE-2\r\n", &mut terminal);
        let second = terminal_text_result(
            &mut terminal,
            TextSource::Screen,
            noa_ipc::protocol::DEFAULT_TEXT_MAX_BYTES,
        );
        assert_ne!(
            first.text, second.text,
            "screen text must reflect live updates while scrolled back"
        );
        assert!(second.text.contains("LIVE-2"));

        // Matches the active screen's tail `rows` (active_next_row - rows .. active_next_row).
        let rows = usize::from(terminal.active().rows);
        let next = terminal.active_next_row();
        let tail_rows: Vec<GridRow> = (next.saturating_sub(rows)..next)
            .filter_map(|y| terminal.active_absolute_row(y))
            .collect();
        assert_eq!(second.text, screen_text(&tail_rows));

        // Scrolling back to bottom must produce the exact same screen text.
        terminal.scroll_viewport_to_bottom();
        assert_eq!(terminal.viewport_offset(), 0);
        let at_bottom = terminal_text_result(
            &mut terminal,
            TextSource::Screen,
            noa_ipc::protocol::DEFAULT_TEXT_MAX_BYTES,
        );
        assert_eq!(second.text, at_bottom.text);
    }

    #[test]
    fn a_pane_that_has_gone_is_not_handed_over() {
        let terminal = Arc::new(Mutex::new(Terminal::new(noa_core::GridSize::new(80, 24))));
        let (input, _typed) = crate::io_thread::input_channel();
        let attach = IpcAttachPane::new(terminal, RawAttachTap::default(), input);
        let mut shared = IpcShared::default();
        let pane = shared.registry.mint(10, 1);
        shared.attach_panes.insert((10, 1), attach.clone());
        let backend = AppIpcBackend {
            shared: Arc::new(Mutex::new(shared)),
            events: Arc::new(|_| true),
            pending: Arc::default(),
            next_request: Arc::default(),
            timeline: None,
            widgets: None,
            clients: OpenSessions::new(Arc::new(|_| true)),
            viewer: None,
        };
        backend.hand_over_attach(pane, 2).unwrap();
        attach.shutdown();
        assert!(matches!(
            backend.hand_over_attach(pane, 3),
            Err(IpcError::PaneClosed)
        ));
        backend.shared.lock().registry.prune(&Default::default());
        assert!(matches!(
            backend.hand_over_attach(pane, 4),
            Err(IpcError::UnknownPane)
        ));
    }

    #[test]
    fn a_takeover_stops_the_former_owners_input_that_the_program_has_not_read() {
        const PATIENCE: std::time::Duration = std::time::Duration::from_secs(30);
        const FORMER_INPUT: usize = 256 * 1024;
        let pty = noa_pty::Pty::spawn(noa_pty::PtyConfig {
            command: Some(vec![
                "/bin/sh".to_string(),
                "-c".to_string(),
                "trap start=1 USR1; stty raw -echo; printf ready; \
                 until [ \"$start\" ]; do sleep 0.05; done; cat"
                    .to_string(),
            ]),
            ..noa_pty::PtyConfig::default()
        })
        .unwrap();
        let read_until = |end: &[u8]| {
            let mut read = Vec::new();
            while !read.ends_with(end) {
                match pty.event_rx().recv_timeout(PATIENCE).unwrap() {
                    noa_pty::PtyEvent::Data(bytes) => read.extend_from_slice(&bytes),
                    other => panic!("the program ended: {other:?}"),
                }
            }
            read
        };
        read_until(b"ready");
        let start_reading = || {
            let program = libc::pid_t::try_from(pty.child_pid().unwrap()).unwrap();
            assert_eq!(unsafe { libc::kill(program, libc::SIGUSR1) }, 0);
        };

        let (input, input_rx) = crate::io_thread::input_channel_with_budget(pty.writer().budget());
        let forwarded = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let writer = pty.writer();
        let forwarding = std::thread::spawn({
            let forwarded = forwarded.clone();
            move || {
                for bytes in input_rx {
                    let length = bytes.as_ref().len();
                    let stamped = crate::io_thread::EchoStampedInput::new(bytes, Arc::default());
                    writer.write_reserved(stamped).unwrap();
                    forwarded.fetch_add(length, Ordering::AcqRel);
                }
            }
        });

        let terminal = Arc::new(Mutex::new(Terminal::new(noa_core::GridSize::new(80, 24))));
        let mut shared = IpcShared::default();
        let pane = shared.registry.mint(10, 1);
        shared.attach_panes.insert(
            (10, 1),
            IpcAttachPane::new(terminal, RawAttachTap::default(), input.clone()),
        );
        let scopes = noa_ipc::ScopeSet::from_strings(["attach"]);
        let server = noa_ipc::Server::start(
            noa_ipc::ServerConfig {
                port: 0,
                bind_addr: noa_ipc::ServerConfig::DEFAULT_BIND_ADDR,
                token: "token".to_string(),
                allowed_scopes: scopes,
                hello_deadline: noa_ipc::ServerConfig::DEFAULT_HELLO_DEADLINE,
                handshake_timeout: noa_ipc::ServerConfig::DEFAULT_HANDSHAKE_TIMEOUT,
                max_connections: noa_ipc::ServerConfig::DEFAULT_MAX_CONNECTIONS,
            },
            Arc::new(AppIpcBackend {
                shared: Arc::new(Mutex::new(shared)),
                events: Arc::new(|_| true),
                pending: Arc::default(),
                next_request: Arc::default(),
                timeline: None,
                widgets: None,
                clients: OpenSessions::new(Arc::new(|_| true)),
                viewer: None,
            }),
            noa_ipc::Broadcaster::new(),
        )
        .unwrap();
        let url = format!("ws://127.0.0.1:{}/", server.port());
        let connect = || noa_ipc::Client::connect(&url, "token", scopes).unwrap();

        let paste = [&b"\x1b[200~"[..], &vec![b'a'; FORMER_INPUT], b"\x1b[201~"].concat();
        let mut former = connect();
        let mut former_raw = former.attach(pane).unwrap();
        former_raw.send_raw(&paste).unwrap();
        let deadline = std::time::Instant::now() + PATIENCE;
        while forwarded.load(Ordering::Acquire) < paste.len() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }

        let mut owner = connect();
        let reservation = owner.reserve_attach_takeover(pane).unwrap();
        let mut raw = owner.open_reserved_attach(pane, &reservation).unwrap();
        assert_eq!(
            input.queue(b"local".to_vec().into_boxed_slice()),
            QueueInputResult::Queued
        );
        raw.send_raw(b"owner").unwrap();
        assert!(pty.event_rx().is_empty(), "the program read too early");
        start_reading();
        let read = read_until(b"localowner");

        let from_former = read.strip_suffix(b"localowner").unwrap();
        let kept = from_former.strip_suffix(b"\x1b[201~");
        let kept = kept.unwrap_or(from_former);
        assert!(kept.len() < FORMER_INPUT / 4, "{} bytes", kept.len());
        assert!(paste.starts_with(kept));
        assert_eq!(from_former.len() > kept.len(), !kept.is_empty());

        drop((raw, owner, former_raw, former, server, input));
        forwarding.join().unwrap();
    }
}
