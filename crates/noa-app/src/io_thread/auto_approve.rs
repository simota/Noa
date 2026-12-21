//! Auto-approve candidate detection: runs the detection matrix against the
//! terminal state the io thread already has locked, and schedules the
//! stability rescan that catches a prompt going static after its final pty
//! frame.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;

use noa_core::Point;
use noa_grid::Terminal;

use crate::auto_approve::{
    self, AutoApproveInputGuards, AutoApproveSignature, AutoApproveState, Decision, DetectContext,
};

#[derive(Clone)]
pub(crate) struct AutoApprovePublish {
    /// P2-1: a swappable holder rather than a bare `Arc<AtomicBool>` — a
    /// cross-tab pane move (`App::move_pane_to_tab_at`) re-points this at the
    /// destination tab's flag, and every read below goes through the lock so
    /// a later toggle of either tab's flag is always observed, not just the
    /// value at spawn/move time.
    pub(crate) enabled: Arc<Mutex<Arc<AtomicBool>>>,
    pub(crate) guards: Arc<Mutex<AutoApproveInputGuards>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AutoApproveFeedback {
    pub(crate) signature: AutoApproveSignature,
    pub(crate) region_hash: u64,
    pub(crate) accepted: bool,
}

/// Delay for the second stability scan when a prompt becomes static after its
/// final pty frame. The scan stays event-driven: it is armed only after a first
/// matching prompt frame and cancelled when the prompt changes or is consumed.
const AUTO_APPROVE_STABILITY_RESCAN_DELAY: Duration = Duration::from_millis(350);

pub(super) struct AutoApproveCandidate {
    pub(super) signature: AutoApproveSignature,
    pub(super) region_hash: u64,
    pub(super) disable_after: bool,
}

pub(super) fn detect_auto_approve_candidate(
    term: &Terminal,
    publish: &AutoApprovePublish,
    state: &mut AutoApproveState,
) -> Option<AutoApproveCandidate> {
    detect_auto_approve_candidate_at(term, publish, state, Instant::now())
}

pub(super) fn detect_auto_approve_candidate_at(
    term: &Terminal,
    publish: &AutoApprovePublish,
    state: &mut AutoApproveState,
    now: Instant,
) -> Option<AutoApproveCandidate> {
    let Some(scope) = scan_scope(
        publish.enabled.lock().load(Ordering::Acquire),
        auto_approve::trust_in_every_tab(),
    ) else {
        state.reset_for_mode_off();
        return None;
    };
    if scope == auto_approve::Scope::TrustOnly && !state.take_trust_scan(now) {
        return None;
    }
    let ctx = DetectContext {
        now,
        alt_screen: term.active_is_alt,
        scrollback_offset: term.viewport_offset(),
        guards: *publish.guards.lock(),
        agent_awaits_answer: term.agent_awaits_answer(),
    };
    let rows = auto_approve::live_rows_from_terminal(term);
    let cursor = term.active().cursor;
    let decision = auto_approve::detect_and_update(
        &rows,
        Point {
            x: cursor.x,
            y: cursor.y,
        },
        ctx,
        state,
        scope,
    );
    if auto_approve::trace_enabled()
        && (!matches!(decision, Decision::Hold) || state.needs_static_rescan())
    {
        eprintln!(
            "[auto-approve] scan: {decision:?} alt={} offset={} guards={:?}",
            ctx.alt_screen, ctx.scrollback_offset, ctx.guards
        );
    }
    match decision {
        Decision::Fire {
            signature,
            region_hash,
            disable_after,
            ..
        } => Some(AutoApproveCandidate {
            signature,
            region_hash,
            disable_after,
        }),
        Decision::Hold | Decision::Suppressed(_) => None,
    }
}

/// What a tab scans for: every prompt with its auto approval on, only the
/// folder trust screens with it off and `auto-approve-trust` on, else
/// nothing.
pub(super) fn scan_scope(
    tab_enabled: bool,
    trust_in_every_tab: bool,
) -> Option<auto_approve::Scope> {
    if tab_enabled {
        Some(auto_approve::Scope::All)
    } else if trust_in_every_tab {
        Some(auto_approve::Scope::TrustOnly)
    } else {
        None
    }
}

pub(super) fn auto_approve_rescan_deadline(
    state: &AutoApproveState,
    now: Instant,
) -> Option<Instant> {
    let stability = state
        .needs_static_rescan()
        .then_some(now + AUTO_APPROVE_STABILITY_RESCAN_DELAY);
    match (stability, state.trust_scan_due()) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// Run one auto-approve scan against the locked terminal and recompute the
/// stability-rescan deadline. Shared between the explicit mode-ON rescan
/// channel and the elapsed stability-rescan timer in `io_thread::spawn`.
pub(super) fn rescan_auto_approve_at(
    terminal: &Mutex<Terminal>,
    publish: &AutoApprovePublish,
    state: &mut AutoApproveState,
    rescan_at: &mut Option<Instant>,
    now: Instant,
) -> Option<AutoApproveCandidate> {
    let candidate = {
        let term = terminal.lock();
        detect_auto_approve_candidate_at(&term, publish, state, now)
    };
    *rescan_at = auto_approve_rescan_deadline(state, now);
    candidate
}

fn request_rescan_on_enable<'a>(
    was_enabled: bool,
    now_enabled: bool,
    io_threads: impl IntoIterator<Item = &'a super::IoThreadHandle>,
) {
    if !was_enabled && now_enabled {
        for io_thread in io_threads {
            io_thread.request_auto_approve_rescan();
        }
    }
}

/// Update a tab's shared auto-approve flag and wake every local pane's io
/// thread on an OFF -> ON transition so an already-static dialog is scanned
/// without waiting for new pty output.
pub(crate) fn set_tab_auto_approve_enabled<'a>(
    tab_flag: &AtomicBool,
    enabled: bool,
    io_threads: impl IntoIterator<Item = &'a super::IoThreadHandle>,
) {
    let was_enabled = tab_flag.swap(enabled, Ordering::AcqRel);
    request_rescan_on_enable(was_enabled, enabled, io_threads);
}

/// Re-point a moved local pane's auto-approve flag holder at `dest_flag` and
/// wake its io thread if the pane's effective mode transitioned OFF -> ON.
pub(crate) fn retarget_pane_auto_approve(
    holder: &Mutex<Arc<AtomicBool>>,
    dest_flag: &Arc<AtomicBool>,
    io_thread: Option<&super::IoThreadHandle>,
) {
    let (was_enabled, now_enabled) = {
        let mut guard = holder.lock();
        let prev = guard.load(Ordering::Acquire);
        *guard = dest_flag.clone();
        (prev, dest_flag.load(Ordering::Acquire))
    };
    request_rescan_on_enable(was_enabled, now_enabled, io_thread);
}
