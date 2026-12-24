//! Pure auto-approve prompt detection and state transitions.

use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::ops::RangeInclusive;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use noa_core::Point;
use noa_grid::{Cell, Terminal};

use crate::session_store::{AgentKind, SessionCardId};

mod denylist;

pub(crate) const USER_INPUT_SUPPRESSION: Duration = Duration::from_secs(3);
pub(crate) const APPROVAL_WINDOW: Duration = Duration::from_secs(60);
pub(crate) const APPROVAL_LIMIT: usize = 6;

pub(crate) type RowText = String;

/// `auto-approve-trust`, set from the config at launch and on every reload.
static TRUST_IN_EVERY_TAB: AtomicBool = AtomicBool::new(true);

/// The `auto-approve-trust` flag, switched like a tab's auto-approve flag
/// (`set_tab_auto_approve_enabled`) so turning it on wakes every pane.
pub(crate) fn trust_in_every_tab_flag() -> &'static AtomicBool {
    &TRUST_IN_EVERY_TAB
}

/// Whether a folder trust screen is answered in a tab whose auto approval is
/// off.
pub(crate) fn trust_in_every_tab() -> bool {
    TRUST_IN_EVERY_TAB.load(Ordering::Relaxed)
}

/// The least time between two trust-only scans of one pane that tracks no
/// prompt: a tab with auto approval off scanned nothing before, and a trust
/// screen waits for its answer.
pub(crate) const TRUST_SCAN_INTERVAL: Duration = Duration::from_millis(250);

/// Which prompts a scan looks for: every one, or only the folder trust
/// screens, in a tab whose auto approval is off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Scope {
    All,
    TrustOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum PromptKind {
    Edit,
    Write,
    Read,
    Command,
    AskUserQuestion,
    EnterConfirm,
    Trust,
}

impl PromptKind {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Edit => "Edit",
            Self::Write => "Write",
            Self::Read => "Read",
            Self::Command => "Command",
            Self::AskUserQuestion => "Question",
            Self::EnterConfirm => "Enter",
            Self::Trust => "Trust",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AutoApproveSignature {
    ClaudeEdit,
    ClaudeWrite,
    ClaudeRead,
    ClaudeAskUserQuestion,
    ClaudeEnterConfirm,
    CodexCommand,
    CodexEdit,
    AgyAskUserQuestion,
    AgyCommand,
    AgySubagentApproval,
    CodexTrust,
    AgyTrust,
    /// Claude Code's trust screen with `No, exit` selected: the answer moves
    /// the selection, and a person is not offered it.
    ClaudeTrustSelect,
    ClaudeTrust,
    /// A Claude Code permission dialog of any title offering `1. Yes`: only
    /// a person approves it ([`find_person_prompt`]).
    ClaudePermission,
}

impl AutoApproveSignature {
    pub(crate) fn kind(self) -> PromptKind {
        signature(self).kind
    }

    pub(crate) fn agent(self) -> AgentKind {
        signature(self).agent
    }

    pub(crate) fn bytes(self) -> &'static [u8] {
        signature(self).bytes
    }

    pub(crate) fn label(self) -> &'static str {
        self.kind().label()
    }
}

#[derive(Clone, Copy)]
struct Signature {
    id: AutoApproveSignature,
    agent: AgentKind,
    kind: PromptKind,
    anchors: &'static [&'static str],
    yes_label: Option<&'static str>,
    bytes: &'static [u8],
    /// How long a prompt must stay on screen before the answer is sent. Codex
    /// drops an Enter that lands right after its approval modal's first paint
    /// (measured against codex 0.156.1: ignored at 0ms, accepted at 100ms),
    /// and an ignored send is never retried because the prompt is consumed.
    settle: Duration,
}

const CODEX_PROMPT_SETTLE: Duration = Duration::from_millis(300);

// Claude Code dialogs (2.1.327, captured from a real pty): a full-width `─`
// rule, the title (`Create file`, `Edit file`, …), the tool input, the
// `Do you want to …?` question, the selected `❯ 1. Yes`, and the
// `Esc to cancel · Tab to amend` footer as the last row on screen. The
// anchors are the titles, lowercased; `claude_dialog_region` checks the rest.
const SIGNATURES: &[Signature] = &[
    Signature {
        id: AutoApproveSignature::ClaudeEdit,
        agent: AgentKind::ClaudeCode,
        kind: PromptKind::Edit,
        anchors: &["edit file"],
        yes_label: Some("1. Yes"),
        bytes: b"\r",
        settle: Duration::ZERO,
    },
    Signature {
        id: AutoApproveSignature::ClaudeWrite,
        agent: AgentKind::ClaudeCode,
        kind: PromptKind::Write,
        anchors: &["create file", "overwrite file", "write file"],
        yes_label: Some("1. Yes"),
        bytes: b"\r",
        settle: Duration::ZERO,
    },
    Signature {
        id: AutoApproveSignature::ClaudeRead,
        agent: AgentKind::ClaudeCode,
        kind: PromptKind::Read,
        anchors: &["read file"],
        yes_label: Some("1. Yes"),
        bytes: b"\r",
        settle: Duration::ZERO,
    },
    // The AskUserQuestion dialog has no fixed title: its header chip is
    // `☐ <header>`, and `claude_question_menu` checks the menu around it.
    Signature {
        id: AutoApproveSignature::ClaudeAskUserQuestion,
        agent: AgentKind::ClaudeCode,
        kind: PromptKind::AskUserQuestion,
        anchors: &[],
        yes_label: Some("1. "),
        bytes: b"\r",
        settle: Duration::ZERO,
    },
    Signature {
        id: AutoApproveSignature::ClaudeEnterConfirm,
        agent: AgentKind::ClaudeCode,
        kind: PromptKind::EnterConfirm,
        anchors: &["press enter to continue"],
        yes_label: None,
        bytes: b"\r",
        settle: Duration::ZERO,
    },
    Signature {
        id: AutoApproveSignature::CodexCommand,
        agent: AgentKind::Codex,
        kind: PromptKind::Command,
        anchors: &["would you like to run the following command?"],
        yes_label: Some("1. Yes, proceed (y)"),
        bytes: b"\r",
        settle: CODEX_PROMPT_SETTLE,
    },
    // Codex's patch approval (`ApplyPatch`, upstream snapshot
    // `approval_modal_patch` at rust-v0.169.1): the modal names the files but
    // shows no diff.
    Signature {
        id: AutoApproveSignature::CodexEdit,
        agent: AgentKind::Codex,
        kind: PromptKind::Edit,
        anchors: &["would you like to make the following edits?"],
        yes_label: Some("1. Yes, proceed (y)"),
        bytes: b"\r",
        settle: CODEX_PROMPT_SETTLE,
    },
    Signature {
        id: AutoApproveSignature::AgyAskUserQuestion,
        agent: AgentKind::Agy,
        kind: PromptKind::AskUserQuestion,
        anchors: &["question"],
        yes_label: Some("1. (Recommended) "),
        bytes: b"\r",
        settle: Duration::ZERO,
    },
    Signature {
        id: AutoApproveSignature::AgyCommand,
        agent: AgentKind::Agy,
        kind: PromptKind::Command,
        anchors: &["command"],
        yes_label: Some("1. Yes"),
        bytes: b"\r",
        settle: Duration::ZERO,
    },
    // Recognized by `agy_subagent_notice`, not by anchor or choice; the
    // answer is the hint's ctrl+k (`subagent.approve_fast`), approving the
    // one pending step.
    Signature {
        id: AutoApproveSignature::AgySubagentApproval,
        agent: AgentKind::Agy,
        kind: PromptKind::Command,
        anchors: &[" needs approval for "],
        yes_label: None,
        bytes: b"\x0b",
        settle: Duration::ZERO,
    },
    // The folder trust screens codex 0.179.0 and agy 1.6.1 open on start in
    // a folder not yet trusted, captured from a real pty; `trust_prompt_region`
    // checks the rest.
    Signature {
        id: AutoApproveSignature::CodexTrust,
        agent: AgentKind::Codex,
        kind: PromptKind::Trust,
        anchors: &["folder access"],
        yes_label: Some("1. Trust and continue"),
        bytes: b"\r",
        settle: CODEX_PROMPT_SETTLE,
    },
    Signature {
        id: AutoApproveSignature::AgyTrust,
        agent: AgentKind::Agy,
        kind: PromptKind::Trust,
        anchors: &["accessing workspace:"],
        yes_label: Some("Yes, I trust this folder"),
        bytes: b"\r",
        settle: Duration::ZERO,
    },
    // Claude Code 2.1.353, captured from a real pty.
    Signature {
        id: AutoApproveSignature::ClaudeTrustSelect,
        agent: AgentKind::ClaudeCode,
        kind: PromptKind::Trust,
        anchors: &["trust this folder?"],
        yes_label: Some("No, exit"),
        bytes: b"\x1b[B",
        settle: Duration::ZERO,
    },
    Signature {
        id: AutoApproveSignature::ClaudeTrust,
        agent: AgentKind::ClaudeCode,
        kind: PromptKind::Trust,
        anchors: &["trust this folder?"],
        yes_label: Some("Yes, I trust this folder"),
        bytes: b"\r",
        settle: Duration::ZERO,
    },
];

/// The dialogs only a person approves: auto approval never scans for them.
const PERSON_SIGNATURES: &[Signature] = &[Signature {
    id: AutoApproveSignature::ClaudePermission,
    agent: AgentKind::ClaudeCode,
    kind: PromptKind::Command,
    anchors: &[],
    yes_label: Some("1. Yes"),
    bytes: b"\r",
    settle: Duration::ZERO,
}];

/// How long a press of Approve on a dialog just approved is taken for the
/// same press again (a double click), before the agent redraws its screen.
pub(crate) const PERSON_REPRESS_WINDOW: Duration = Duration::from_secs(2);

/// The dialog a person last approved on each pane.
#[derive(Debug, Default)]
pub(crate) struct PersonApprovals(HashMap<SessionCardId, (u64, Instant)>);

impl PersonApprovals {
    /// Whether to answer the dialog `region_hash` on `id`'s screen now.
    /// Answers the dialog `region_hash` on `id`'s screen with `send`,
    /// unless the same dialog was approved there within
    /// [`PERSON_REPRESS_WINDOW`].
    pub(crate) fn approve(
        &mut self,
        id: SessionCardId,
        region_hash: u64,
        now: Instant,
        send: impl FnOnce() -> bool,
    ) -> Approval {
        let again = self.0.get(&id).is_some_and(|&(hash, at)| {
            hash == region_hash && now.saturating_duration_since(at) < PERSON_REPRESS_WINDOW
        });
        if again {
            return Approval::Repeated;
        }
        if !send() {
            return Approval::NotSent;
        }
        self.0.insert(id, (region_hash, now));
        Approval::Sent
    }
}

/// What a press of Approve did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Approval {
    Sent,
    /// The pty refused the answer.
    NotSent,
    /// The same dialog was just approved: nothing sent again.
    Repeated,
}

/// Who answers a prompt. Auto approval leaves a denylisted command to the
/// user; a person pressing Approve has read it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Approver {
    Auto,
    Person,
}

fn signature(id: AutoApproveSignature) -> &'static Signature {
    SIGNATURES
        .iter()
        .chain(PERSON_SIGNATURES)
        .find(|candidate| candidate.id == id)
        .expect("signature id must exist in signature table")
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct AutoApproveInputGuards {
    pub(crate) ime_preedit_active: bool,
    pub(crate) paste_suppressed_until: Option<Instant>,
    pub(crate) last_user_input_at: Option<Instant>,
}

impl AutoApproveInputGuards {
    pub(crate) fn mark_user_input(&mut self, now: Instant) {
        self.last_user_input_at = Some(now);
    }

    pub(crate) fn mark_paste(&mut self, now: Instant) {
        self.last_user_input_at = Some(now);
        self.paste_suppressed_until = Some(now + USER_INPUT_SUPPRESSION);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DetectContext {
    pub(crate) now: Instant,
    pub(crate) alt_screen: bool,
    pub(crate) scrollback_offset: usize,
    pub(crate) guards: AutoApproveInputGuards,
    /// The agent's latest status report says it waits on an approval or an
    /// answer (`Terminal::agent_awaits_answer`).
    pub(crate) agent_awaits_answer: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SuppressReason {
    #[cfg(test)]
    UnknownAgent,
    ViewportNotLive,
    ImePreedit,
    PasteActive,
    RecentUserInput,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Decision {
    Fire {
        signature: AutoApproveSignature,
        region_hash: u64,
        disable_after: bool,
    },
    Hold,
    Suppressed(SuppressReason),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct AutoApproveState {
    last_match: Option<MatchKey>,
    /// When `last_match` was first observed, for [`Signature::settle`].
    last_match_since: Option<Instant>,
    match_count: u8,
    pending_fire: Option<PendingPrompt>,
    awaiting_change: Option<ConsumedPrompt>,
    approvals: VecDeque<Instant>,
    /// When the last trust-only scan ran, and when one skipped by
    /// [`TRUST_SCAN_INTERVAL`] is due.
    last_trust_scan: Option<Instant>,
    trust_scan_due: Option<Instant>,
}

impl AutoApproveState {
    pub(crate) fn reset_for_mode_off(&mut self) {
        *self = Self::default();
    }

    /// Whether a trust-only scan may run at `now`; when not, the skipped
    /// scan is due once [`TRUST_SCAN_INTERVAL`] has passed.
    pub(crate) fn take_trust_scan(&mut self, now: Instant) -> bool {
        let wait = self.last_match.is_none()
            && self
                .last_trust_scan
                .is_some_and(|at| now.saturating_duration_since(at) < TRUST_SCAN_INTERVAL);
        if wait {
            self.trust_scan_due = self.last_trust_scan.map(|at| at + TRUST_SCAN_INTERVAL);
            return false;
        }
        self.last_trust_scan = Some(now);
        self.trust_scan_due = None;
        true
    }

    pub(crate) fn trust_scan_due(&self) -> Option<Instant> {
        self.trust_scan_due
    }

    pub(crate) fn needs_static_rescan(&self) -> bool {
        self.pending_fire.is_none()
            && self.last_match.is_some_and(|key| {
                self.awaiting_change.is_none_or(|consumed| {
                    consumed.signature != key.signature || consumed.region_hash != key.region_hash
                })
            })
    }

    pub(crate) fn apply_feedback(
        &mut self,
        signature: AutoApproveSignature,
        region_hash: u64,
        accepted: bool,
        now: Instant,
    ) {
        self.approvals
            .retain(|at| now.saturating_duration_since(*at) <= APPROVAL_WINDOW);

        let Some(pending) = self.pending_fire else {
            return;
        };
        if pending.signature != signature || pending.region_hash != region_hash {
            return;
        }

        self.pending_fire = None;
        if !accepted {
            return;
        }

        let consumed = Some(ConsumedPrompt {
            signature,
            region_hash,
        });
        if pending.disable_after {
            // The breaker's off switch is the tab flag, cleared in the same
            // main-thread step that sent this feedback, so every candidate
            // the main thread handles afterwards is rejected as mode-off.
            // Latching here too would outlive a re-enable that arrives
            // before the next pty output, so start over as a fresh mode-on.
            *self = Self {
                awaiting_change: consumed,
                ..Self::default()
            };
            return;
        }
        self.approvals.push_back(now);
        self.awaiting_change = consumed;
        self.last_match = None;
        self.last_match_since = None;
        self.match_count = 0;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MatchKey {
    signature: AutoApproveSignature,
    region_hash: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PendingPrompt {
    signature: AutoApproveSignature,
    region_hash: u64,
    disable_after: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ConsumedPrompt {
    signature: AutoApproveSignature,
    region_hash: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MatchedPrompt {
    pub(crate) signature: AutoApproveSignature,
    pub(crate) region_hash: u64,
    pub(crate) region: RangeInclusive<usize>,
}

#[cfg(test)]
pub(crate) fn detect(
    rows: &[RowText],
    cursor: Point,
    agent: AgentKind,
    ctx: DetectContext,
    state: &AutoApproveState,
) -> Decision {
    if agent == AgentKind::Generic {
        return Decision::Suppressed(SuppressReason::UnknownAgent);
    }
    detect_inner(rows, cursor, Some(agent), ctx, state)
}

#[cfg(test)]
pub(crate) fn detect_and_update_any_agent(
    rows: &[RowText],
    cursor: Point,
    ctx: DetectContext,
    state: &mut AutoApproveState,
) -> Decision {
    detect_and_update(rows, cursor, ctx, state, Scope::All)
}

/// Detect the prompts `scope` names and advance the two-match state machine
/// in one pass. The viewport is scanned (lowercased + signature-matched) at
/// most once per feed: the same `MatchedPrompt` observation feeds both the
/// decision and the state update, instead of each re-running `find_prompt`
/// on the same rows.
pub(crate) fn detect_and_update(
    rows: &[RowText],
    cursor: Point,
    ctx: DetectContext,
    state: &mut AutoApproveState,
    scope: Scope,
) -> Decision {
    let (decision, matched) = match suppression(ctx) {
        Some(reason) => {
            // Temporary input/viewport guards keep tracking the prompt
            // (see `apply_decision_state`), so only they pay for a scan.
            let matched = matches!(
                reason,
                SuppressReason::ImePreedit
                    | SuppressReason::RecentUserInput
                    | SuppressReason::PasteActive
                    | SuppressReason::ViewportNotLive
            )
            .then(|| find_prompt_in(rows, cursor, None, ctx.agent_awaits_answer, scope))
            .flatten();
            (Decision::Suppressed(reason), matched)
        }
        None => {
            let matched = find_prompt_in(rows, cursor, None, ctx.agent_awaits_answer, scope);
            (decide(matched.as_ref(), ctx, state), matched)
        }
    };
    apply_decision_state(rows, matched.as_ref(), ctx, state, &decision);
    decision
}

pub(crate) fn rescan_signature(
    rows: &[RowText],
    signature_id: AutoApproveSignature,
    cursor: Point,
    ctx: DetectContext,
) -> Option<MatchedPrompt> {
    if suppression(ctx).is_some() {
        return None;
    }
    find_signature(
        rows,
        cursor,
        signature(signature_id),
        ctx.agent_awaits_answer,
    )
}

/// `NOA_AUTO_APPROVE_TRACE=1`: log every tracked-prompt decision and every
/// main-thread reject to stderr, so a silent non-approval can be diagnosed
/// from a terminal launch without a debugger.
pub(crate) fn trace_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("NOA_AUTO_APPROVE_TRACE").is_some())
}

#[cfg(test)]
pub(crate) fn viewport_rows_from_terminal(terminal: &Terminal) -> Vec<RowText> {
    terminal
        .active()
        .visible_rows()
        .into_iter()
        .map(|row| row_text(&row.cells[..row.occupied()]))
        .collect()
}

/// The live bottom of the active screen regardless of how far the viewport
/// is scrolled back. A prompt that lands while the user is reading history
/// stays tracked (and `ViewportNotLive`-suppressed) until they return to the
/// live rows; scanning the scrolled viewport instead would drop it, and a
/// wheel scroll back to the bottom produces no pty output to rescan on.
pub(crate) fn live_rows_from_terminal(terminal: &Terminal) -> Vec<RowText> {
    terminal
        .active()
        .live_rows()
        .map(|row| row_text(&row.cells[..row.occupied()]))
        .collect()
}

#[cfg(test)]
fn detect_inner(
    rows: &[RowText],
    cursor: Point,
    agent: Option<AgentKind>,
    ctx: DetectContext,
    state: &AutoApproveState,
) -> Decision {
    if let Some(reason) = suppression(ctx) {
        return Decision::Suppressed(reason);
    }
    decide(
        find_prompt(rows, cursor, agent, ctx.agent_awaits_answer).as_ref(),
        ctx,
        state,
    )
}

/// The unsuppressed decision for one observed viewport: `matched` is the
/// prompt `find_prompt` found there (or `None`).
fn decide(
    matched: Option<&MatchedPrompt>,
    ctx: DetectContext,
    state: &AutoApproveState,
) -> Decision {
    let Some(matched) = matched else {
        return Decision::Hold;
    };

    if state.awaiting_change.is_some_and(|consumed| {
        consumed.signature == matched.signature && consumed.region_hash == matched.region_hash
    }) {
        return Decision::Hold;
    }
    if state.pending_fire.is_some_and(|pending| {
        pending.signature == matched.signature && pending.region_hash == matched.region_hash
    }) {
        return Decision::Hold;
    }

    let key = MatchKey {
        signature: matched.signature,
        region_hash: matched.region_hash,
    };
    if state.last_match != Some(key) || state.match_count < 1 {
        return Decision::Hold;
    }
    let settle = signature(matched.signature).settle;
    if state
        .last_match_since
        .is_none_or(|since| ctx.now.saturating_duration_since(since) < settle)
    {
        return Decision::Hold;
    }

    let approvals_in_window = count_recent_approvals(&state.approvals, ctx.now);
    Decision::Fire {
        signature: matched.signature,
        region_hash: matched.region_hash,
        disable_after: approvals_in_window + 1 >= APPROVAL_LIMIT,
    }
}

/// Advance the state machine after `decision`. `matched` is the prompt the
/// caller observed on `rows` in the same feed (`None` when none was found,
/// or when the suppression reason makes tracking one pointless).
fn apply_decision_state(
    rows: &[RowText],
    matched: Option<&MatchedPrompt>,
    ctx: DetectContext,
    state: &mut AutoApproveState,
    decision: &Decision,
) {
    state
        .approvals
        .retain(|at| ctx.now.saturating_duration_since(*at) <= APPROVAL_WINDOW);
    match decision {
        Decision::Fire {
            signature,
            region_hash,
            disable_after,
            ..
        } => {
            state.pending_fire = Some(PendingPrompt {
                signature: *signature,
                region_hash: *region_hash,
                disable_after: *disable_after,
            });
        }
        Decision::Hold => {
            if let Some(matched) = matched {
                if state.pending_fire.is_some_and(|pending| {
                    pending.signature != matched.signature
                        || pending.region_hash != matched.region_hash
                }) {
                    state.pending_fire = None;
                }
                if state.awaiting_change.is_some_and(|consumed| {
                    consumed.signature != matched.signature
                        || consumed.region_hash != matched.region_hash
                }) {
                    state.awaiting_change = None;
                }
                let key = MatchKey {
                    signature: matched.signature,
                    region_hash: matched.region_hash,
                };
                if state.last_match == Some(key) {
                    state.match_count = state.match_count.saturating_add(1);
                } else {
                    state.last_match = Some(key);
                    state.last_match_since = Some(ctx.now);
                    state.match_count = 1;
                }
            } else {
                state.last_match = None;
                state.last_match_since = None;
                state.match_count = 0;
                state.pending_fire = None;
                // A partial status redraw can invalidate the live tail while
                // leaving the accepted dialog itself unchanged.
                state.awaiting_change = state.awaiting_change.filter(|consumed| {
                    menu_prompt_region(rows, &lowercase_rows(rows), signature(consumed.signature))
                        .is_some_and(|region| region_hash(rows, region) == consumed.region_hash)
                });
            }
        }
        Decision::Suppressed(reason) => {
            // A prompt can become static during composition, the input
            // cooldown, or scrollback viewing. Clearing a preedit or scrolling
            // back to the live rows need not produce any pty output. Keep the
            // known prompt tracked, while requiring two unsuppressed matches
            // before sending.
            let tracked = if matches!(
                reason,
                SuppressReason::ImePreedit
                    | SuppressReason::RecentUserInput
                    | SuppressReason::PasteActive
                    | SuppressReason::ViewportNotLive
            ) {
                matched.map(|matched| MatchKey {
                    signature: matched.signature,
                    region_hash: matched.region_hash,
                })
            } else {
                None
            };
            if tracked != state.last_match {
                state.last_match_since = tracked.map(|_| ctx.now);
            }
            state.last_match = tracked;
            state.match_count = 0;
            state.pending_fire = None;
        }
    }
}

fn suppression(ctx: DetectContext) -> Option<SuppressReason> {
    if !ctx.alt_screen && ctx.scrollback_offset != 0 {
        return Some(SuppressReason::ViewportNotLive);
    }
    if ctx.guards.ime_preedit_active {
        return Some(SuppressReason::ImePreedit);
    }
    if ctx
        .guards
        .paste_suppressed_until
        .is_some_and(|until| ctx.now < until)
    {
        return Some(SuppressReason::PasteActive);
    }
    if ctx.guards.last_user_input_at.is_some_and(|at| {
        ctx.now < at || ctx.now.saturating_duration_since(at) < USER_INPUT_SUPPRESSION
    }) {
        return Some(SuppressReason::RecentUserInput);
    }
    None
}

#[cfg(test)]
thread_local! {
    /// Per-test-thread count of viewport scans, so a test can assert one
    /// feed costs exactly one scan (tests run on their own threads).
    static PROMPT_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// `awaits_answer`: the agent reported that it waits on an answer, so a
/// dialog it draws above its own status rows is live (see
/// [`menu_has_live_tail`]).
#[cfg(test)]
fn find_prompt(
    rows: &[RowText],
    cursor: Point,
    agent: Option<AgentKind>,
    awaits_answer: bool,
) -> Option<MatchedPrompt> {
    find_prompt_in(rows, cursor, agent, awaits_answer, Scope::All)
}

fn find_prompt_in(
    rows: &[RowText],
    cursor: Point,
    agent: Option<AgentKind>,
    awaits_answer: bool,
    scope: Scope,
) -> Option<MatchedPrompt> {
    #[cfg(test)]
    PROMPT_SCANS.with(|scans| scans.set(scans.get() + 1));
    let lowercase_rows = lowercase_rows(rows);
    SIGNATURES
        .iter()
        .filter(|sig| agent.is_none_or(|agent| sig.agent == agent))
        .filter(|sig| scope == Scope::All || sig.kind == PromptKind::Trust)
        .find_map(|sig| {
            find_signature_with_lowercase(
                rows,
                &lowercase_rows,
                cursor,
                sig,
                awaits_answer,
                Approver::Auto,
            )
        })
}

/// The permission dialog of `agent` on `rows` that one press of Approve
/// answers, for the permission panel and Ember: every dialog auto approval
/// knows, denylisted commands included, and any Claude Code dialog offering
/// `1. Yes`. Questions and Enter-to-continue screens are not permissions.
pub(crate) fn find_person_prompt(
    rows: &[RowText],
    cursor: Point,
    agent: AgentKind,
    awaits_answer: bool,
) -> Option<MatchedPrompt> {
    let lowercase_rows = lowercase_rows(rows);
    SIGNATURES
        .iter()
        .chain(PERSON_SIGNATURES)
        .filter(|sig| {
            sig.agent == agent
                && sig.id != AutoApproveSignature::ClaudeTrustSelect
                && !matches!(
                    sig.kind,
                    PromptKind::AskUserQuestion | PromptKind::EnterConfirm
                )
        })
        .find_map(|sig| {
            find_signature_with_lowercase(
                rows,
                &lowercase_rows,
                cursor,
                sig,
                awaits_answer,
                Approver::Person,
            )
        })
}

fn find_signature(
    rows: &[RowText],
    cursor: Point,
    sig: &Signature,
    awaits_answer: bool,
) -> Option<MatchedPrompt> {
    let lowercase_rows = lowercase_rows(rows);
    find_signature_with_lowercase(
        rows,
        &lowercase_rows,
        cursor,
        sig,
        awaits_answer,
        Approver::Auto,
    )
}

fn find_signature_with_lowercase(
    rows: &[RowText],
    lowercase_rows: &[RowText],
    cursor: Point,
    sig: &Signature,
    awaits_answer: bool,
    approver: Approver,
) -> Option<MatchedPrompt> {
    if rows.is_empty() || cursor.y as usize >= rows.len() {
        return None;
    }

    if sig.id == AutoApproveSignature::AgySubagentApproval {
        let region = agy_subagent_notice(rows)?;
        if !agy_subagent_live_tail(rows, *region.end()) {
            return None;
        }
        // The rows between the title and the hint show the tool call.
        let call: Vec<_> = rows[*region.start() + 1..*region.end()]
            .iter()
            .map(|row| {
                notice_bar(row)
                    .map_or("", |(_, text)| text)
                    .to_ascii_lowercase()
            })
            .collect();
        if approver == Approver::Auto && denied(sig, &call) {
            return None;
        }
        return Some(MatchedPrompt {
            signature: sig.id,
            region_hash: region_hash(rows, region.clone()),
            region,
        });
    }

    if sig.kind == PromptKind::Trust {
        let region = trust_prompt_region(rows, lowercase_rows, sig)?;
        if !trust_has_live_tail(rows, *region.end(), sig) {
            return None;
        }
        return Some(MatchedPrompt {
            signature: sig.id,
            region_hash: region_hash(rows, region.clone()),
            region,
        });
    }

    if matches!(
        sig.id,
        AutoApproveSignature::CodexCommand
            | AutoApproveSignature::CodexEdit
            | AutoApproveSignature::AgyAskUserQuestion
            | AutoApproveSignature::AgyCommand
    ) {
        let region = menu_prompt_region(rows, lowercase_rows, sig)?;
        if !menu_has_live_tail(rows, *region.end(), sig, awaits_answer) {
            return None;
        }
        // The choices below only echo the command ("… start with git add").
        let choices = region
            .clone()
            .find(|&idx| selected_option(&rows[idx]).is_some())
            .expect("a matched menu has a selected choice");
        if approver == Approver::Auto
            && sig.kind == PromptKind::Command
            && denied(sig, &lowercase_rows[*region.start()..choices])
        {
            return None;
        }
        return Some(MatchedPrompt {
            signature: sig.id,
            region_hash: region_hash(rows, region.clone()),
            region,
        });
    }

    if sig.agent == AgentKind::ClaudeCode && sig.yes_label.is_some() {
        let region = claude_dialog_region(rows, lowercase_rows, sig)?;
        return Some(MatchedPrompt {
            signature: sig.id,
            region_hash: region_hash(rows, region.clone()),
            region,
        });
    }

    // Enter-to-continue: the anchor row holds the cursor.
    let anchor_index = lowercase_rows
        .iter()
        .position(|row| sig.anchors.iter().any(|anchor| row.contains(anchor)))?;
    if cursor.y as usize != anchor_index {
        return None;
    }
    let end = rows
        .len()
        .saturating_sub(1)
        .min(anchor_index.saturating_add(2));
    let region = anchor_index..=end;
    Some(MatchedPrompt {
        signature: sig.id,
        region_hash: region_hash(rows, region.clone()),
        region,
    })
}

/// Whether the lowercased command display trips the denylist.
fn denied(sig: &Signature, command_rows: &[RowText]) -> bool {
    let Some(rule) = denylist::denied_rule(command_rows) else {
        return false;
    };
    if trace_enabled() {
        eprintln!(
            "[auto-approve] withheld {:?}: denylist rule {rule:?}",
            sig.id
        );
    }
    true
}

const CLAUDE_PERMISSION_FOOTER: &str = "Esc to cancel · Tab to amend";
const CLAUDE_QUESTION_FOOTER: &str = "Enter to select · ↑/↓ to navigate · Esc to cancel";

/// `row` with runs of whitespace collapsed to one space and trimmed.
fn squeeze(row: &str) -> String {
    row.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A Claude Code dialog drawn as the last thing on screen: a `─` rule, the
/// title row, the dialog body, the selected first choice and the footer,
/// with nothing but blank rows below. Returns the title row through the
/// footer's last row.
///
/// A permission dialog (Edit/Write/Read) must ask the question its title
/// implies and offer only `Yes, …` choices before a final `No`; a Bash
/// dialog, a safety check that lists `No` first, and any other title are
/// left to the user.
fn claude_dialog_region(
    rows: &[RowText],
    lowercase_rows: &[RowText],
    sig: &Signature,
) -> Option<RangeInclusive<usize>> {
    let ask = sig.id == AutoApproveSignature::ClaudeAskUserQuestion;
    let last = rows.iter().rposition(|row| !row.trim().is_empty())?;
    let expected_footer = if ask {
        CLAUDE_QUESTION_FOOTER
    } else {
        CLAUDE_PERMISSION_FOOTER
    };
    // In a narrow pane the footer wraps over the last few rows; `footer` is
    // its first row.
    let footer = (0..=last)
        .rev()
        .take(expected_footer.len())
        .find(|&start| wrapped_footer_end(rows, start, expected_footer) == Some(last))?;
    // The selected choice is the nearest one above the footer; the dialog
    // opens at the rule above it (a question menu has a second rule below).
    let option = (0..footer)
        .rev()
        .find(|&idx| selected_option(&rows[idx]).is_some())?;
    // Claude Code pads everything inside a dialog (title, tool input, a Bash
    // command's body), so only a rule from column 0 opens one.
    let rule = (0..option)
        .rev()
        .find(|&idx| !rows[idx].starts_with(char::is_whitespace) && rule_row(&rows[idx]))?;
    let title = (rule + 1..option).find(|&idx| !rows[idx].trim().is_empty())?;
    if (title..footer).any(|idx| idx != option && selected_option(&rows[idx]).is_some()) {
        return None;
    }
    // Nothing below the choice may open another dialog or menu: a picker
    // with unnumbered choices (`❯ Haiku`) or a rule from column 0, except
    // the question menu's own rule above its final `Chat about this`.
    for idx in option + 1..footer {
        let row = &rows[idx];
        if row.trim_start().starts_with(['❯', '›']) {
            return None;
        }
        if !row.starts_with(char::is_whitespace) && rule_row(row) {
            let next = (idx + 1..footer).find(|&i| {
                let below = &rows[i];
                !below.trim().is_empty() && !rule_row(below)
            });
            let final_choice = ask
                && next.is_some_and(|i| {
                    numbered_choice(rows[i].trim())
                        .is_some_and(|(_, text)| text == "Chat about this")
                });
            if !final_choice {
                return None;
            }
        }
    }
    let label = selected_option(&rows[option]).expect("found as a selected choice");
    let valid = if ask {
        claude_question_menu(rows, title, label, option, footer)
    } else if sig.id == AutoApproveSignature::ClaudePermission {
        Some(label) == sig.yes_label
    } else {
        label
            == sig
                .yes_label
                .expect("Claude permission signatures name a choice")
            && sig.anchors.contains(&lowercase_rows[title].trim())
            && claude_permission_menu(rows, sig, title, option, footer)
    };
    valid.then_some(title..=last)
}

/// The question a permission dialog asks, which may wrap over several rows
/// (`Do you want to make this edit to <long path>?`), must fit its title.
fn claude_permission_menu(
    rows: &[RowText],
    sig: &Signature,
    title: usize,
    option: usize,
    footer: usize,
) -> bool {
    let asks = |question: &str| {
        let Some(question) = question
            .strip_prefix("Do you want to ")
            .and_then(|rest| rest.strip_suffix('?'))
        else {
            return false;
        };
        match sig.id {
            AutoApproveSignature::ClaudeEdit => question.starts_with("make this edit to "),
            AutoApproveSignature::ClaudeWrite => ["create ", "overwrite ", "write to "]
                .iter()
                .any(|verb| question.starts_with(verb)),
            AutoApproveSignature::ClaudeRead => question == "proceed",
            _ => false,
        }
    };
    // The question ends right above the choice and may wrap over several
    // rows, at a space or inside a word, so each run of rows is joined both
    // ways.
    let question_fits = (title + 1..option).rev().any(|start| {
        let fragments: Vec<_> = rows[start..option].iter().map(|row| row.trim()).collect();
        asks(&squeeze(&fragments.join(" "))) || asks(&fragments.concat())
    });
    if !question_fits {
        return false;
    }
    let mut next = 2;
    let mut saw_no = false;
    for row in &rows[option + 1..footer] {
        let row = row.trim();
        if row.is_empty() {
            continue;
        }
        match numbered_choice(row) {
            Some((number, text)) => {
                if saw_no || number != next {
                    return false;
                }
                next += 1;
                if text == "No" || text.starts_with("No, ") {
                    saw_no = true;
                } else if !text.starts_with("Yes, ") {
                    return false;
                }
            }
            // A wrapped tail of the previous choice.
            None => {
                if next == 2 {
                    return false;
                }
            }
        }
    }
    saw_no
}

/// A single-question AskUserQuestion menu: one `☐ <header>` chip (several
/// chips, or a `✔ Submit` tab, mean a multi-question form that Enter does
/// not submit), a single-select first choice, and Claude Code's own
/// `Type something.` and final `Chat about this` choices.
fn claude_question_menu(
    rows: &[RowText],
    title: usize,
    label: &str,
    option: usize,
    footer: usize,
) -> bool {
    let header = rows[title].trim();
    let single_chip = header.starts_with("☐ ")
        && header.matches('☐').count() == 1
        && !header.contains(['✔', '☒', '←', '→']);
    let first = label.strip_prefix("1. ").map(str::trim).unwrap_or_default();
    if !single_chip || first.is_empty() || first.starts_with('[') {
        return false;
    }
    let mut next = 2;
    let mut last = "";
    let mut type_something = false;
    for row in &rows[option + 1..footer] {
        if let Some((number, text)) = numbered_choice(row.trim()) {
            if number != next {
                return false;
            }
            next += 1;
            type_something |= text == "Type something.";
            last = text;
        }
    }
    type_something && last == "Chat about this"
}

/// `N. text` with a positive `N`.
fn numbered_choice(row: &str) -> Option<(u32, &str)> {
    let (number, text) = row.split_once(". ")?;
    let number = number.parse::<u32>().ok().filter(|&number| number > 0)?;
    Some((number, text))
}

/// These TUIs select with a painted marker and can park the terminal cursor
/// below the menu (or hide it). The dialog's identity excludes mutable status
/// rows beneath its footer.
fn menu_prompt_region(
    rows: &[RowText],
    lowercase_rows: &[RowText],
    sig: &Signature,
) -> Option<RangeInclusive<usize>> {
    if sig.id == AutoApproveSignature::AgySubagentApproval {
        return agy_subagent_notice(rows);
    }
    if sig.kind == PromptKind::Trust {
        return trust_prompt_region(rows, lowercase_rows, sig);
    }
    if sig.id == AutoApproveSignature::AgyCommand {
        let run_command = Signature {
            anchors: &["requesting permission for:"],
            yes_label: Some("1. Yes, run command"),
            ..*sig
        };
        if let Some(region) = match_menu_prompt_region(rows, lowercase_rows, &run_command) {
            return Some(region);
        }
    }
    match_menu_prompt_region(rows, lowercase_rows, sig)
}

fn match_menu_prompt_region(
    rows: &[RowText],
    lowercase_rows: &[RowText],
    sig: &Signature,
) -> Option<RangeInclusive<usize>> {
    // The lowest title row wins, but a row below the dialog can repeat a
    // title (agy runs the user's status line script), so a candidate that
    // opens no complete dialog yields to the next one up.
    (0..rows.len())
        .rev()
        .filter(|&idx| {
            let row = lowercase_rows[idx].trim();
            sig.anchors.contains(&row)
                || (sig.id == AutoApproveSignature::CodexCommand && codex_stdin_title(row))
        })
        .find_map(|anchor| match_menu_at(rows, sig, anchor))
}

fn match_menu_at(
    rows: &[RowText],
    sig: &Signature,
    anchor: usize,
) -> Option<RangeInclusive<usize>> {
    let footer_text = match sig.id {
        AutoApproveSignature::CodexCommand | AutoApproveSignature::CodexEdit => {
            "Press enter to confirm or esc to cancel"
        }
        AutoApproveSignature::AgyAskUserQuestion => "↑/↓ Navigate · enter Select · esc Skip",
        AutoApproveSignature::AgyCommand => "↑/↓ Navigate · tab Amend · ctrl+g edit/expand command",
        _ => return None,
    };
    let (footer, footer_end) = (anchor + 1..rows.len()).find_map(|start| {
        if sig.id == AutoApproveSignature::AgyCommand {
            // Prefer the longer footer when Review wraps after a complete
            // legacy footer, so its continuation stays inside the dialog hash.
            let end = wrapped_footer_end(
                rows,
                start,
                "↑/↓ Navigate · tab Amend · ctrl+g edit/expand command · ctrl+r Review",
            )
            .or_else(|| wrapped_footer_end(rows, start, footer_text))?;
            Some((start, end))
        } else {
            let text = rows[start].split_whitespace().collect::<Vec<_>>().join(" ");
            let matched = text == footer_text
                || (sig.agent == AgentKind::Codex
                    && text
                        .strip_prefix(footer_text)
                        .is_some_and(|rest| rest == " or o to open thread"));
            matched.then_some((start, start))
        }
    })?;
    let mut selected =
        (anchor + 1..footer).filter_map(|i| selected_option(&rows[i]).map(|label| (i, label)));
    let (option, label) = selected.next()?;
    if selected.next().is_some() {
        return None;
    }
    let expected = sig.yes_label?;
    let valid = match sig.id {
        AutoApproveSignature::CodexCommand => {
            label == expected && codex_command_menu(rows, anchor, option, footer)
        }
        AutoApproveSignature::CodexEdit => {
            label == expected && codex_edit_menu(rows, anchor, option, footer)
        }
        AutoApproveSignature::AgyAskUserQuestion => {
            label
                .strip_prefix(expected)
                .is_some_and(|text| !text.trim().is_empty())
                && agy_question_menu(rows, anchor, option, footer)
        }
        AutoApproveSignature::AgyCommand => {
            label == expected && agy_command_menu(rows, anchor, option, footer)
        }
        _ => false,
    };
    valid.then_some(anchor..=footer_end)
}

/// How one CLI paints its folder trust screen.
struct TrustScreen {
    /// A `─` rule from column 0 opens the dialog (Claude Code).
    rule_above: bool,
    /// The question is the heading itself, not the first body row.
    question_is_heading: bool,
    asks: fn(&[RowText], usize) -> bool,
    /// The choice the answer expects selected, and the one other choice.
    selected: &'static str,
    other: fn(&str) -> bool,
    footers: &'static [&'static str],
}

fn trust_screen(id: AutoApproveSignature) -> Option<TrustScreen> {
    const CLAUDE_FOOTER: &str = "enter to confirm · esc to cancel";
    const CLAUDE_YES: &str = "Yes, I trust this folder";
    const CLAUDE_NO: &str = "No, exit";
    let screen = match id {
        AutoApproveSignature::CodexTrust => TrustScreen {
            rule_above: false,
            question_is_heading: false,
            asks: |rows, idx| {
                let row = rows[idx].trim();
                row == "Trust this folder?" || row.starts_with("Trust this folder? ")
            },
            selected: "1. Trust and continue",
            other: |row| {
                numbered_choice(row).is_some_and(|(number, text)| number == 2 && !text.is_empty())
            },
            footers: &[
                "enter continue · esc back · ⌃c quit",
                "enter continue · esc back",
            ],
        },
        AutoApproveSignature::AgyTrust => TrustScreen {
            rule_above: false,
            question_is_heading: false,
            asks: |rows, idx| {
                wrapped_footer_end(rows, idx, "Do you trust the contents of this project?")
                    .is_some()
            },
            selected: "Yes, I trust this folder",
            other: |row| !row.is_empty(),
            footers: &["↑/↓ Navigate · enter Confirm"],
        },
        // Claude Code selects `No, exit` first: one down arrow moves to the
        // trusting choice, and `ClaudeTrust` confirms it once redrawn.
        AutoApproveSignature::ClaudeTrustSelect => TrustScreen {
            rule_above: true,
            question_is_heading: true,
            asks: |_, _| true,
            selected: CLAUDE_NO,
            other: |row| row == CLAUDE_YES,
            footers: &[CLAUDE_FOOTER],
        },
        AutoApproveSignature::ClaudeTrust => TrustScreen {
            rule_above: true,
            question_is_heading: true,
            asks: |_, _| true,
            selected: CLAUDE_YES,
            other: |row| row == CLAUDE_NO,
            footers: &[CLAUDE_FOOTER],
        },
        _ => return None,
    };
    Some(screen)
}

/// A folder trust screen: the heading, the folder path, the question (the
/// heading itself for Claude Code), the body, a block of exactly two
/// choices with the expected one selected, and the footer. Returns the
/// heading through the last row of the footer, or of a codex or agy screen
/// the pane cuts off below the selected choice.
fn trust_prompt_region(
    rows: &[RowText],
    lowercase_rows: &[RowText],
    sig: &Signature,
) -> Option<RangeInclusive<usize>> {
    let screen = trust_screen(sig.id)?;
    let blank = |idx: usize| rows[idx].trim().is_empty();
    let heading = (0..rows.len())
        .rev()
        .find(|&idx| sig.anchors.contains(&lowercase_rows[idx].trim()))?;
    if screen.rule_above {
        let above = (0..heading).rev().find(|&idx| !blank(idx))?;
        if rows[above].starts_with(char::is_whitespace) || !rule_row(&rows[above]) {
            return None;
        }
    }
    let path = (heading + 1..rows.len()).find(|&idx| !blank(idx))?;
    if !screen.question_is_heading {
        let question = trust_question(rows, path, &screen)?;
        return flowing_trust_choices_end(rows, question, &screen).map(|end| heading..=end);
    }
    if !rows[path].trim_start().starts_with('/') {
        return None;
    }
    let path_end = (path..rows.len()).take_while(|&idx| !blank(idx)).last()?;
    let body = (path_end + 1..rows.len()).find(|&idx| !blank(idx))?;
    let (footer, footer_end) = trust_footer(rows, body + 1, &screen)?;
    let choices_end = (body + 1..footer).rev().find(|&idx| !blank(idx))?;
    let choices_start = (body + 1..=choices_end)
        .rev()
        .take_while(|&idx| !blank(idx))
        .last()?;
    if choices_start <= body || choices_end - choices_start != 1 {
        return None;
    }
    let (marked, unmarked): (Vec<_>, Vec<_>) =
        (choices_start..=choices_end).partition(|&idx| marked_choice(&rows[idx]));
    let ([selected], [other]) = (marked.as_slice(), unmarked.as_slice()) else {
        return None;
    };
    let label = rows[*selected]
        .trim_start()
        .strip_prefix(['❯', '›', '>'])?
        .trim();
    (label == screen.selected && (screen.other)(rows[*other].trim()))
        .then_some(heading..=footer_end)
}

fn trust_question(rows: &[RowText], path: usize, screen: &TrustScreen) -> Option<usize> {
    let question = (path..rows.len()).find(|&idx| (screen.asks)(rows, idx))?;
    let only_the_path_between = question == path
        || (rows[path].trim_start().starts_with('/')
            && rows[path..question]
                .iter()
                .skip_while(|row| !row.trim().is_empty())
                .all(|row| row.trim().is_empty()));
    only_the_path_between.then_some(question)
}

fn trust_footer(rows: &[RowText], from: usize, screen: &TrustScreen) -> Option<(usize, usize)> {
    (from..rows.len()).find_map(|start| {
        screen
            .footers
            .iter()
            .find_map(|footer| wrapped_footer_end(rows, start, footer))
            .map(|end| (start, end))
    })
}

fn flowing_trust_choices_end(
    rows: &[RowText],
    question: usize,
    screen: &TrustScreen,
) -> Option<usize> {
    let blank = |idx: usize| rows[idx].trim().is_empty();
    let indent = |idx: usize| rows[idx].chars().take_while(|c| c.is_whitespace()).count();
    let last = rows.len() - 1;
    let selected = (question + 1..rows.len()).find(|&idx| marked_choice(&rows[idx]))?;
    let label = rows[selected]
        .trim_start()
        .strip_prefix(['❯', '›', '>'])?
        .trim();
    if label != screen.selected {
        return None;
    }
    if selected == last {
        return Some(last);
    }
    let other = selected + 1;
    if marked_choice(&rows[other]) || !(screen.other)(rows[other].trim()) {
        return None;
    }
    let footer = trust_footer(rows, other + 1, screen);
    let choices_limit = footer.map_or(rows.len(), |(start, _)| start);
    let other_end = (other + 1..choices_limit)
        .take_while(|&idx| !blank(idx) && !marked_choice(&rows[idx]) && indent(idx) > indent(other))
        .last()
        .unwrap_or(other);
    if !(other_end + 1..choices_limit).all(blank) {
        return None;
    }
    match footer {
        Some((_, footer_end)) => Some(footer_end),
        None => (last - other_end <= 1).then_some(last),
    }
}

pub(crate) fn shows_trust_screen(screen: &str) -> bool {
    let rows: Vec<RowText> = screen.lines().map(str::to_string).collect();
    let lowercase_rows: Vec<RowText> = rows.iter().map(|row| row.to_ascii_lowercase()).collect();
    SIGNATURES
        .iter()
        .filter(|sig| sig.kind == PromptKind::Trust)
        .any(|sig| {
            trust_prompt_region(&rows, &lowercase_rows, sig)
                .is_some_and(|region| trust_has_live_tail(&rows, *region.end(), sig))
        })
}

/// Only blank rows may follow codex's and Claude Code's trust screen. agy paints its status
/// line below the footer (any text, as the status line is user-scriptable),
/// but never another menu choice.
fn trust_has_live_tail(rows: &[RowText], footer: usize, sig: &Signature) -> bool {
    rows[footer + 1..]
        .iter()
        .map(|row| row.trim())
        .filter(|row| !row.is_empty())
        .all(|row| sig.agent == AgentKind::Agy && !marked_choice(row))
}

fn wrapped_footer_end(rows: &[RowText], start: usize, expected: &str) -> Option<usize> {
    let mut remaining = expected;
    for (offset, row) in rows[start..].iter().enumerate() {
        if row.trim().is_empty() {
            return None;
        }
        // Physical rows can split a word or shortcut as well as whitespace.
        remaining = strip_squeezed_prefix(remaining.trim_start(), row)?;
        if remaining.is_empty() {
            return Some(start + offset);
        }
    }
    None
}

/// `text` without the prefix [`squeeze`]`(row)` would be, compared word by
/// word so no squeezed copy of `row` is built: every feed checks the footer
/// against dozens of rows that almost never match.
fn strip_squeezed_prefix<'a>(text: &'a str, row: &str) -> Option<&'a str> {
    let mut rest = text;
    for (index, word) in row.split_whitespace().enumerate() {
        if index > 0 {
            rest = rest.strip_prefix(' ')?;
        }
        rest = rest.strip_prefix(word)?;
    }
    Some(rest)
}

/// Only blank rows, or for agy its status rows, may follow a live dialog's
/// footer. agy's status line is user-scriptable (several rows of any text),
/// so beyond its stock one-row bar the dialog counts as live while agy
/// itself reports (OSC 7501) that it waits on an answer and no row below the
/// footer is a marked menu choice.
fn menu_has_live_tail(
    rows: &[RowText],
    footer: usize,
    sig: &Signature,
    awaits_answer: bool,
) -> bool {
    let tail: Vec<_> = rows[footer + 1..]
        .iter()
        .map(|row| row.trim())
        .filter(|row| !row.is_empty())
        .collect();
    match tail.as_slice() {
        [] => true,
        _ if sig.agent != AgentKind::Agy => false,
        [status] if agy_status_row(status) => true,
        _ => awaits_answer && tail.iter().all(|row| !marked_choice(row)),
    }
}

/// A row that a selection marker opens with text after it: a menu choice,
/// numbered (`> 1. Yes`) or not (`❯ Haiku`). A bare `>` is agy's input
/// prompt, not a choice.
fn marked_choice(row: &str) -> bool {
    row.trim_start()
        .strip_prefix(['❯', '›', '>'])
        .is_some_and(|rest| rest.starts_with(char::is_whitespace) && !rest.trim().is_empty())
}

/// agy's one-row status bar under a dialog: `[Model] Cost: $0.0000`, or a
/// mode label such as `TOOL USE` or `IDLE` before `| Model | branch |
/// Context: 6.94%`.
fn agy_status_row(status: &str) -> bool {
    let cost_status = status.starts_with('[')
        && status.split_once("] Cost: $").is_some_and(|(_, cost)| {
            !cost.is_empty() && cost.bytes().all(|ch| ch.is_ascii_digit() || ch == b'.')
        });
    let mode_status = status.split_once('|').is_some_and(|(mode, rest)| {
        let mode = mode.trim();
        !mode.is_empty()
            && mode.bytes().all(|ch| ch.is_ascii_uppercase() || ch == b' ')
            && rest.rsplit_once("| Context: ").is_some_and(|(_, context)| {
                context.strip_suffix('%').is_some_and(|percent| {
                    !percent.is_empty()
                        && percent.bytes().all(|ch| ch.is_ascii_digit() || ch == b'.')
                })
            })
    });
    cost_status || mode_status
}

/// The approve key the hint must name: [`AutoApproveSignature::bytes`] sends
/// ctrl+k, so a rebound `subagent.approve_fast` is left to the user.
const AGY_SUBAGENT_HINT: &str = "ctrl+k approve · alt+j manage";

/// Glyphs agy may paint as the notice's left bar.
const NOTICE_BARS: [char; 4] = ['│', '┃', '▌', '▎'];

/// agy's notice that a subagent waits on a tool approval, painted above the
/// input box: `<agent> needs approval for <Tool>`, a rule, the
/// `● <Tool>(…)` call, and the approve hint, every row behind one left bar.
/// Returns the title..=hint rows. A second notice title on screen leaves it
/// unclear which step ctrl+k answers, so that screen is left to the user.
fn agy_subagent_notice(rows: &[RowText]) -> Option<RangeInclusive<usize>> {
    let mut titles = rows.iter().enumerate().filter_map(|(idx, row)| {
        let (bar, text) = notice_bar(row)?;
        subagent_approval_tool(text).map(|tool| (idx, bar, tool))
    });
    let (title, bar, tool) = titles.next()?;
    if titles.next().is_some() {
        return None;
    }
    let mut body = Vec::new();
    let mut hint = None;
    for (idx, row) in rows.iter().enumerate().skip(title + 1) {
        let (row_bar, text) = notice_bar(row)?;
        if row_bar != bar {
            return None;
        }
        if text.split_whitespace().collect::<Vec<_>>().join(" ") == AGY_SUBAGENT_HINT {
            hint = Some(idx);
            break;
        }
        body.push(text);
    }
    let hint = hint?;
    let (rule, call) = body.split_first()?;
    let call_matches = call
        .iter()
        .find(|row| !row.trim().is_empty())
        .and_then(|row| row.trim().strip_prefix("● "))
        .and_then(|row| row.strip_prefix(tool))
        .is_some_and(|args| args.starts_with('('));
    (rule_row(rule) && call_matches).then_some(title..=hint)
}

/// The tool a `<agent> needs approval for <Tool>` title names.
fn subagent_approval_tool(title: &str) -> Option<&str> {
    let (agent, tool) = title.trim_end().rsplit_once(" needs approval for ")?;
    (!agent.trim().is_empty()
        && !tool.is_empty()
        && tool
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-')))
    .then_some(tool)
}

/// A row's left bar and the text after it.
fn notice_bar(row: &str) -> Option<(char, &str)> {
    let row = row.trim_start();
    let bar = row.chars().next().filter(|ch| NOTICE_BARS.contains(ch))?;
    Some((bar, row[bar.len_utf8()..].trim_start()))
}

fn rule_row(row: &str) -> bool {
    let row = row.trim();
    !row.is_empty() && row.chars().all(|ch| ch == '─')
}

/// Below the notice agy keeps its live frame: a rule, the input prompt, a
/// rule, the subagent list, and the status bar last. ctrl+k is also a line
/// edit, so a draft in the input leaves the notice to the user: a multi-line
/// draft can paint its own rule under an empty first line, so every row
/// between that rule and the status bar must be a subagent list row.
fn agy_subagent_live_tail(rows: &[RowText], hint: usize) -> bool {
    let mut tail = rows[hint + 1..]
        .iter()
        .map(|row| row.trim())
        .filter(|row| !row.is_empty());
    tail.next().is_some_and(rule_row)
        && tail.next() == Some(">")
        && tail.next().is_some_and(rule_row)
        && tail.next_back().is_some_and(agy_status_row)
        && tail.all(subagent_list_row)
}

/// `● Agent(<name>: <task>) …`, behind whatever state glyph agy paints.
fn subagent_list_row(row: &str) -> bool {
    let mut chars = row.chars();
    chars.next().is_some_and(|glyph| !glyph.is_alphanumeric())
        && chars.as_str().starts_with(" Agent(")
}

/// Codex 0.158+ asks before writing to a process it already started
/// (`write_stdin_approval`); the menu is the command dialog's, with an
/// `Input: "<debug-quoted>"` row in place of the `$ command` row.
fn codex_stdin_title(lowercase_row: &str) -> bool {
    lowercase_row == "would you like to send input to the existing terminal?"
        || lowercase_row
            .strip_prefix("would you like to send input to terminal ")
            .and_then(|rest| rest.strip_suffix('?'))
            .is_some_and(|id| !id.is_empty() && !id.contains(char::is_whitespace))
}

fn codex_command_menu(rows: &[RowText], anchor: usize, option: usize, footer: usize) -> bool {
    // `Environment:` only appears when Codex has a selected environment
    // (0.154 omits it for plain local runs), so the command (or stdin input)
    // row is the dialog's sole mandatory context.
    let (prefix, min_len) = if codex_stdin_title(&rows[anchor].trim().to_lowercase()) {
        ("Input: ", 2) // at least the `""` of an empty debug-quoted string
    } else {
        ("$ ", 1)
    };
    let context = &rows[anchor + 1..option];
    if !context.iter().any(|row| {
        row.trim()
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.trim().len() >= min_len)
    }) {
        return false;
    }
    let options: Vec<_> = rows[option + 1..footer]
        .iter()
        .map(|row| row.trim())
        .filter(|row| !row.is_empty())
        .collect();
    let Some(last_option) = options
        .iter()
        .rposition(|row| row.starts_with("2. ") || row.starts_with("3. "))
    else {
        return false;
    };
    let (remember, rejection) = options.split_at(last_option);
    let expected = if remember.is_empty() {
        "2. No, and tell Codex what to do differently (esc)"
    } else {
        "3. No, and tell Codex what to do differently (esc)"
    };
    // A physical row can end inside a word or shortcut, so match each
    // fragment against the remaining label without inserting spaces.
    let remaining = rejection.iter().try_fold(expected, |remaining, row| {
        remaining.trim_start().strip_prefix(*row)
    });
    if remaining != Some("") {
        return false;
    }
    let remember = remember.join(" ");
    remember.is_empty()
        || (remember.starts_with("2. Yes, and don't ask again for commands that start with ")
            && remember.ends_with("(p)"))
}

/// The patch modal: a `Destination:` row (and `Description:`, `Reason:`,
/// `Thread:` rows), then `Yes, proceed`, the optional per-file remember
/// choice, and the rejection.
fn codex_edit_menu(rows: &[RowText], anchor: usize, option: usize, footer: usize) -> bool {
    // A long path wraps whole onto the next row, leaving `Destination:`.
    let has_destination = (anchor + 1..option).any(|idx| {
        let row = rows[idx].trim();
        row.strip_prefix("Destination: ")
            .is_some_and(|dest| !dest.trim().is_empty())
            || (row == "Destination:" && idx + 1 < option && !rows[idx + 1].trim().is_empty())
    });
    // A physical row can end inside a word or shortcut, so match each
    // fragment against the remaining choices without inserting spaces.
    const CHOICES: [&str; 2] = [
        "2. No, and tell Codex what to do differently (esc)",
        "2. Yes, and don't ask again for these files (a)3. No, and tell Codex what to do differently (esc)",
    ];
    let fragments: Vec<_> = rows[option + 1..footer]
        .iter()
        .map(|row| row.trim())
        .filter(|row| !row.is_empty())
        .collect();
    has_destination
        && CHOICES.iter().any(|expected| {
            fragments.iter().try_fold(*expected, |remaining, row| {
                remaining.trim_start().strip_prefix(*row)
            }) == Some("")
        })
}

fn agy_question_menu(rows: &[RowText], anchor: usize, option: usize, footer: usize) -> bool {
    let has_question = rows[anchor + 1..option].iter().any(|row| {
        let Some((counter, question)) = row
            .trim()
            .strip_prefix("Question ")
            .and_then(|text| text.split_once(':'))
        else {
            return false;
        };
        let Some((number, total)) = counter.split_once('/') else {
            return false;
        };
        matches!((number.parse::<u32>(), total.parse::<u32>()), (Ok(n), Ok(t)) if n > 0 && n <= t)
            && !question.trim().is_empty()
    });
    if !has_question {
        return false;
    }
    let mut next = 2;
    let mut write_in = false;
    for row in &rows[option + 1..footer] {
        let row = row.trim();
        if row.is_empty() {
            continue;
        }
        if write_in {
            return false;
        }
        if let Some((number, text)) = row.split_once(". ")
            && let Ok(number) = number.parse::<u32>()
        {
            if number != next || text.is_empty() {
                return false;
            }
            next += 1;
            write_in = text == "Write-in...";
        }
    }
    write_in
}

/// agy's permission dialog: `Requesting permission for:` followed by the
/// tool input and either `Do you want to proceed?` / `Yes` / `No` or
/// `Run this command?` / `Yes, run command` / `No, cancel`. Broader
/// `Yes, and always allow …` choices may wrap over several rows.
fn agy_command_menu(rows: &[RowText], anchor: usize, option: usize, footer: usize) -> bool {
    let (question, rejection) = match selected_option(&rows[option]) {
        Some("1. Yes") => ("Do you want to proceed?", "No"),
        Some("1. Yes, run command") => ("Run this command?", "No, cancel"),
        _ => return false,
    };
    let context: Vec<_> = rows[anchor..option].iter().map(|row| row.trim()).collect();
    let Some(request) = context
        .iter()
        .position(|row| *row == "Requesting permission for:")
    else {
        return false;
    };
    let Some(proceed) = context.iter().rposition(|row| *row == question) else {
        return false;
    };
    if proceed <= request + 1
        || !context[request + 1..proceed]
            .iter()
            .any(|row| !row.is_empty())
    {
        return false;
    }

    let mut next = 2;
    let mut saw_no = false;
    for row in &rows[option + 1..footer] {
        let row = row.trim();
        if row.is_empty() {
            continue;
        }
        if saw_no {
            return false;
        }
        match row
            .split_once(". ")
            .and_then(|(number, text)| number.parse::<u32>().ok().map(|number| (number, text)))
        {
            Some((number, text)) => {
                if number != next {
                    return false;
                }
                next += 1;
                if text == rejection {
                    saw_no = true;
                } else if !text.starts_with("Yes, and always allow ") {
                    return false;
                }
            }
            // A wrapped tail of the previous `Yes, and always allow …` choice.
            None => {
                if next == 2 {
                    return false;
                }
            }
        }
    }
    saw_no
}

fn lowercase_rows(rows: &[RowText]) -> Vec<RowText> {
    rows.iter().map(|row| row.to_ascii_lowercase()).collect()
}

fn selected_option(row: &str) -> Option<&str> {
    let label = row
        .trim_start()
        .strip_prefix(['❯', '›', '>'])
        .map(str::trim)?;
    // Command text and wrapped choice details can begin with shell redirections.
    let (number, _) = label.split_once(". ")?;
    (!number.is_empty() && number.bytes().all(|ch| ch.is_ascii_digit())).then_some(label)
}

fn count_recent_approvals(approvals: &VecDeque<Instant>, now: Instant) -> usize {
    approvals
        .iter()
        .filter(|at| now.saturating_duration_since(**at) <= APPROVAL_WINDOW)
        .count()
}

fn region_hash(rows: &[RowText], region: RangeInclusive<usize>) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for idx in region {
        rows.get(idx).hash(&mut hasher);
    }
    hasher.finish()
}

fn row_text(cells: &[Cell]) -> String {
    let mut text = String::with_capacity(cells.len());
    for cell in cells {
        // Most cells carry no combining tail; pushing the scalar alone skips
        // the interner lookup `push_text_to` makes for every cell.
        match cell.grapheme {
            None => text.push(cell.ch),
            Some(_) => cell.push_text_to(&mut text),
        }
    }
    text.truncate(text.trim_end().len());
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixed_now() -> Instant {
        Instant::now()
    }

    fn base_ctx(now: Instant) -> DetectContext {
        DetectContext {
            now,
            alt_screen: true,
            scrollback_offset: 0,
            guards: AutoApproveInputGuards::default(),
            agent_awaits_answer: false,
        }
    }

    /// `ctx` once a prompt first seen at `ctx.now` has outlived every
    /// signature's settle delay.
    fn settled(ctx: DetectContext) -> DetectContext {
        DetectContext {
            now: ctx.now + CODEX_PROMPT_SETTLE,
            ..ctx
        }
    }

    fn cursor(row: u16) -> Point {
        Point { x: 0, y: row }
    }

    const CLAUDE_RULE: &str = "────────────────────────────────────────";
    const CLAUDE_DIFF_RULE: &str = "╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌";

    /// Claude Code 2.1.327's Edit dialog as captured from a real pty
    /// (fullscreen renderer, 120 columns), for `file`.
    fn claude_edit_prompt_for(file: &str) -> Vec<RowText> {
        let mut screen = rows(&["⏺ Update(hello.txt)", "", CLAUDE_RULE, " Edit file"]);
        screen.push(format!(" {file}"));
        screen.extend(rows(&[
            CLAUDE_DIFF_RULE,
            " 1 -hi",
            " 1 +hello",
            CLAUDE_DIFF_RULE,
        ]));
        screen.push(format!(" Do you want to make this edit to {file}?"));
        screen.extend(rows(&[
            " ❯ 1. Yes",
            "   2. Yes, and switch to accept edits (auto-approve file edits and common file commands) for this session (shift+tab)",
            "   3. No",
            "",
            " Esc to cancel · Tab to amend",
            "",
            "",
        ]));
        screen
    }

    fn claude_edit_prompt() -> Vec<RowText> {
        claude_edit_prompt_for("hello.txt")
    }

    /// Claude Code 2.1.327's Write dialog for a new file (real capture).
    fn claude_create_prompt() -> Vec<RowText> {
        rows(&[
            "⏺ Write(hello.txt)",
            "",
            CLAUDE_RULE,
            " Create file",
            " hello.txt",
            CLAUDE_DIFF_RULE,
            "  1 hi",
            CLAUDE_DIFF_RULE,
            " Do you want to create hello.txt?",
            " ❯ 1. Yes",
            "   2. Yes, and switch to accept edits (auto-approve file edits and common file commands) for this session (shift+tab)",
            "   3. No",
            "",
            " Esc to cancel · Tab to amend",
            "",
        ])
    }

    /// Claude Code 2.1.327's single-question AskUserQuestion dialog (real
    /// capture).
    fn claude_question_prompt() -> Vec<RowText> {
        rows(&[
            "❯ Use the AskUserQuestion tool to ask me whether I prefer red or blue.",
            CLAUDE_RULE,
            " ☐ Color",
            "",
            "red と blue のどちらが好みですか？",
            "",
            "❯ 1. Red",
            "     赤",
            "  2. Blue",
            "     青",
            "  3. Type something.",
            CLAUDE_RULE,
            "  4. Chat about this",
            "",
            "Enter to select · ↑/↓ to navigate · Esc to cancel",
        ])
    }

    /// Claude Code's Bash dialog, which auto-approve never answers.
    fn claude_bash_prompt(command: &str) -> Vec<RowText> {
        let mut screen = rows(&[CLAUDE_RULE, " Bash command", ""]);
        screen.push(format!("   {command}"));
        screen.extend(rows(&[
            "",
            " Do you want to proceed?",
            " ❯ 1. Yes",
            "   2. Yes, and don't ask again for ls commands in /tmp",
            "   3. No",
            "",
            " Esc to cancel · Tab to amend",
        ]));
        screen
    }

    fn prompt_scans() -> usize {
        PROMPT_SCANS.with(|scans| scans.get())
    }

    /// One feed scans the viewport once, whether it holds a prompt (first
    /// match: Hold), a second identical match (Fire), or nothing at all.
    #[test]
    fn detect_and_update_scans_viewport_once_per_feed() {
        let now = Instant::now();
        let mut state = AutoApproveState::default();
        let prompt = claude_edit_prompt();
        let plain = rows(&["plain output", "no prompt here"]);

        let before = prompt_scans();
        assert_eq!(
            detect_and_update_any_agent(&plain, cursor(1), base_ctx(now), &mut state),
            Decision::Hold
        );
        assert_eq!(prompt_scans() - before, 1, "no-prompt feed must scan once");

        let before = prompt_scans();
        assert_eq!(
            detect_and_update_any_agent(&prompt, cursor(1), base_ctx(now), &mut state),
            Decision::Hold
        );
        assert_eq!(prompt_scans() - before, 1, "first match must scan once");

        let before = prompt_scans();
        assert!(matches!(
            detect_and_update_any_agent(&prompt, cursor(1), base_ctx(now), &mut state),
            Decision::Fire { .. }
        ));
        assert_eq!(prompt_scans() - before, 1, "firing feed must scan once");

        let mut ctx = base_ctx(now);
        ctx.guards.last_user_input_at = Some(now);
        let before = prompt_scans();
        assert!(matches!(
            detect_and_update_any_agent(&prompt, cursor(1), ctx, &mut state),
            Decision::Suppressed(SuppressReason::RecentUserInput)
        ));
        assert_eq!(
            prompt_scans() - before,
            1,
            "input-cooldown feed must scan once"
        );
    }

    fn rows(input: &[&str]) -> Vec<RowText> {
        input.iter().map(|line| (*line).to_string()).collect()
    }

    // Synthetic content with the layouts supplied in the September 2026
    // screenshots; no local terminal transcript or command output is stored.
    fn codex_command_prompt() -> Vec<RowText> {
        rows(&[
            "Would you like to run the following command?",
            "",
            "Environment: local",
            "",
            "Reason: 変更をステージしてよいですか？",
            "",
            "$ git add sample.rs",
            "",
            "› 1. Yes, proceed (y)",
            "  2. Yes, and don't ask again for commands that start with `git add` (p)",
            "  3. No, and tell Codex what to do differently (esc)",
            "",
            "Press enter to confirm or esc to cancel",
        ])
    }

    // Codex 0.154 renders `Environment:` only for a selected environment;
    // a local run shows `Reason:`/`Permission rule:`/`Thread:` rows instead
    // (layouts from codex-rs approval_overlay snapshots).
    fn codex_local_command_prompt() -> Vec<RowText> {
        rows(&[
            "Would you like to run the following command?",
            "",
            "Reason: need filesystem access",
            "",
            "Permission rule: network; read `/tmp/readme.txt`; write `/tmp/out.txt`",
            "",
            "$ cat /tmp/readme.txt",
            "",
            "› 1. Yes, proceed (y)",
            "  2. No, and tell Codex what to do differently (esc)",
            "",
            "Press enter to confirm or esc to cancel",
        ])
    }

    fn codex_cross_thread_command_prompt() -> Vec<RowText> {
        rows(&[
            "Would you like to run the following command?",
            "",
            "Thread: Robie [explorer]",
            "",
            "$ echo hi",
            "",
            "› 1. Yes, proceed (y)",
            "  2. No, and tell Codex what to do differently (esc)",
            "",
            "Press enter to confirm or esc to cancel or o to open thread",
        ])
    }

    fn agy_question_prompt() -> Vec<RowText> {
        rows(&[
            "Question",
            "────────────────────",
            "",
            "Question 1/1: どの作業を進めますか？",
            "",
            "> 1. (Recommended) テストを実行する",
            "  2. 静的解析を実行する",
            "  3. 変更内容を確認する",
            "  4. ドキュメントを読む",
            "  5. Write-in...",
            "",
            "  ↑/↓ Navigate · enter Select · esc Skip",
            "[Gemini 3.8 Flash (High)] Cost: $0.0000",
        ])
    }

    /// codex 0.179.0's folder trust screen, rendered from a real pty at 120
    /// columns.
    fn codex_trust_prompt() -> Vec<RowText> {
        rows(&[
            "",
            "  Folder access",
            "  /private/var/folders/pz/T/noa-trust-zd42jvur",
            "",
            "  Trust this folder? Codex can read, edit, and run files here, subject to your permission settings. Folder settings",
            "  can run code automatically, even without a model request. Continue only if you trust these files. Your trust",
            "  decision will be saved.",
            "",
            "› 1. Trust and continue",
            "  2. Back to Agent Command Center",
            "",
            "  enter continue · esc back · ⌃c quit",
            "",
            "",
        ])
    }

    /// agy 1.6.1's folder trust screen, rendered from a real pty at 120
    /// columns, with its status line below the footer.
    fn agy_trust_prompt() -> Vec<RowText> {
        rows(&[
            "Accessing workspace:",
            "",
            "/private/var/folders/pz/T/noa-trust-6pqs82g4",
            "",
            "Do you trust the contents of this project?",
            "",
            "Antigravity CLI requires permission to read, edit, and execute files here.",
            "",
            "> Yes, I trust this folder",
            "  No, exit",
            "",
            "  ↑/↓ Navigate · enter Confirm",
            "⚡  initializing noa-trust-6pqs82g4 | no repo | Gemini Neon (High) [🛡️  Sandbox] | 󰊠 ░░░░░░░░░░ 0%(0/1.0M) | quota 100%",
            "",
        ])
    }

    #[test]
    fn trust_screen_with_another_choice_selected_or_live_rows_below_is_left_to_the_user() {
        let now = fixed_now();
        let mut codex_back = codex_trust_prompt();
        codex_back[8] = "  1. Trust and continue".to_string();
        codex_back[9] = "› 2. Back to Agent Command Center".to_string();
        let mut agy_exit = agy_trust_prompt();
        agy_exit[8] = "  Yes, I trust this folder".to_string();
        agy_exit[9] = "> No, exit".to_string();
        let mut codex_below = codex_trust_prompt();
        codex_below[13] = "› Ask Codex to do anything".to_string();
        let mut agy_below = agy_trust_prompt();
        agy_below[13] = "> 1. Yes".to_string();
        let mut codex_extra = codex_trust_prompt();
        codex_extra[10] = "  3. Quit".to_string();
        for prompt in [codex_back, agy_exit, codex_below, agy_below, codex_extra] {
            let mut state = AutoApproveState::default();
            let ctx = base_ctx(now);
            let cursor = cursor((prompt.len() - 1) as u16);
            assert_eq!(
                detect_and_update_any_agent(&prompt, cursor, ctx, &mut state),
                Decision::Hold
            );
            assert_eq!(
                detect_and_update_any_agent(&prompt, cursor, settled(ctx), &mut state),
                Decision::Hold,
                "must not approve {prompt:?}"
            );
        }
    }

    // Rendered from a real pty: codex 0.179.0 and agy 1.6.4 at the size named.
    fn small_pane_trust_prompts() -> Vec<(&'static str, AutoApproveSignature, Vec<RowText>)> {
        use AutoApproveSignature::{AgyTrust, CodexTrust};
        vec![
            (
                "codex 60x12",
                CodexTrust,
                rows(&[
                    "  Folder access",
                    "  /private/var/folders/tq/2kxd7ywd2wz2k8bt5m3h684c0000gn/T",
                    "  /noa-trust-dsf409jq",
                    "  Trust this folder? Codex can read, edit, and run files",
                    "  here, subject to your permission settings. Folder",
                    "  settings can run code automatically, even without a",
                    "  model request. Continue only if you trust these files.",
                    "  Your trust decision will be saved.",
                    "› 1. Trust and continue",
                    "  2. Back to Agent Command Center",
                    "  enter continue · esc back · ⌃c quit",
                    "",
                ]),
            ),
            (
                "codex 30x20",
                CodexTrust,
                rows(&[
                    "  Folder access",
                    "  /private/var/folders/tq/2k",
                    "  xd7ywd2wz2k8bt5m3h684c0000",
                    "  gn/T/noa-trust-uj6bjvw4",
                    "  Trust this folder? Codex",
                    "  can read, edit, and run",
                    "  files here, subject to",
                    "  your permission settings.",
                    "  Folder settings can run",
                    "  code automatically, even",
                    "  without a model request.",
                    "  Continue only if you trust",
                    "  these files. Your trust",
                    "  decision will be saved.",
                    "› 1. Trust and continue",
                    "  2. Back to Agent Command",
                    "     Center",
                    "  enter continue · esc back",
                    "",
                    "",
                ]),
            ),
            (
                "codex 80x6",
                CodexTrust,
                rows(&[
                    "  Folder access",
                    "  Trust this folder? Codex can read, edit, and run files here, subject to your",
                    "  permission settings. Folder settings can run code automatically, even",
                    "  without a model request. Continue only if you trust these files. Your trust",
                    "  decision will be saved.",
                    "› 1. Trust and continue",
                ]),
            ),
            (
                "agy 30x20",
                AgyTrust,
                rows(&[
                    "Accessing workspace:",
                    "",
                    "/private/var/folders/tq/2kxd7y",
                    "wd2wz2k8bt5m3h684c0000gn/T/noa",
                    "-trust-2pmzugia",
                    "",
                    "Do you trust the contents of",
                    "this project?",
                    "",
                    "Antigravity CLI requires",
                    "permission to read, edit, and",
                    "execute files here.",
                    "",
                    "> Yes, I trust this folder",
                    "  No, exit",
                    "",
                    "  ↑/↓ Navigate · enter Confirm",
                    "⚡  initializing noa-trust-2pmz",
                    "󰊠 ░░░░░░░░░░ 0% [🛡️  Sandbox]",
                    "",
                ]),
            ),
            (
                "agy 80x10",
                AgyTrust,
                rows(&[
                    "Accessing workspace:",
                    "",
                    "/private/var/folders/tq/2kxd7ywd2wz2k8bt5m3h684c0000gn/T/noa-trust-mj65ooid",
                    "",
                    "Do you trust the contents of this project?",
                    "",
                    "Antigravity CLI requires permission to read, edit, and execute files here.",
                    "",
                    "> Yes, I trust this folder",
                    "  No, exit",
                ]),
            ),
        ]
    }

    #[test]
    fn trust_screens_squeezed_into_a_small_pane_are_answered() {
        for (size, signature, prompt) in small_pane_trust_prompts() {
            let mut state = AutoApproveState::default();
            assert!(
                matches!(
                    fire_settled(&prompt, &mut state, fixed_now()),
                    Decision::Fire { signature: fired, .. } if fired == signature
                ),
                "{size}"
            );
            assert!(shows_trust_screen(&prompt.join("\n")), "{size}");
        }
    }

    #[test]
    fn a_squeezed_trust_screen_that_is_not_the_live_trusting_choice_is_left_to_the_user() {
        for (size, _, prompt) in small_pane_trust_prompts() {
            let selected = prompt.iter().position(|row| marked_choice(row)).unwrap();

            let mut other_selected = prompt.clone();
            other_selected[selected] = other_selected[selected].replacen(['›', '>'], " ", 1);
            if let Some(other) = other_selected.get_mut(selected + 1) {
                other.replace_range(..1, ">");
            }

            let mut unpainted_below = prompt[..=selected].to_vec();
            unpainted_below.extend(rows(&["", "", ""]));

            let mut input_box_below = prompt[..=selected].to_vec();
            input_box_below.extend(rows(&["  2. Back", "", "› Ask Codex to do anything"]));

            for screen in [other_selected, unpainted_below, input_box_below] {
                let mut state = AutoApproveState::default();
                assert_eq!(
                    fire_settled(&screen, &mut state, fixed_now()),
                    Decision::Hold,
                    "{size}: {screen:?}"
                );
            }
        }
    }

    /// Claude Code 2.1.353's folder trust screen, rendered from a real pty
    /// at 120 columns, with `selected` marked.
    fn claude_trust_prompt(yes_selected: bool) -> Vec<RowText> {
        let (no, yes) = if yes_selected {
            ("   No, exit", " ❯ Yes, I trust this folder")
        } else {
            (" ❯ No, exit", "   Yes, I trust this folder")
        };
        rows(&[
            "",
            "────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────",
            " Trust this folder?",
            "",
            " /private/var/folders/pz/T/noa-trust-tpgpwvhd",
            "",
            " Files here can run code without asking. Learn more: https://code.claude.com/docs/en/permissions",
            "",
            no,
            yes,
            "",
            " enter to confirm · esc to cancel",
            "",
            "",
        ])
    }

    /// Fires `prompt` once settled and returns what was fired, after
    /// reporting it sent.
    fn fire_settled(prompt: &[RowText], state: &mut AutoApproveState, now: Instant) -> Decision {
        let cursor = cursor((prompt.len() - 1) as u16);
        let ctx = base_ctx(now);
        assert_eq!(
            detect_and_update_any_agent(prompt, cursor, ctx, state),
            Decision::Hold
        );
        let decision = detect_and_update_any_agent(prompt, cursor, settled(ctx), state);
        if let Decision::Fire {
            signature,
            region_hash,
            ..
        } = decision
        {
            state.apply_feedback(signature, region_hash, true, settled(ctx).now);
        }
        decision
    }

    #[test]
    fn claude_trust_screen_moves_to_yes_then_confirms() {
        let now = fixed_now();
        let mut state = AutoApproveState::default();
        let Decision::Fire { signature, .. } =
            fire_settled(&claude_trust_prompt(false), &mut state, now)
        else {
            panic!("the No-selected screen must move the selection");
        };
        assert_eq!(signature, AutoApproveSignature::ClaudeTrustSelect);
        assert_eq!(signature.bytes(), b"\x1b[B");
        assert_eq!(signature.label(), "Trust");

        let later = now + Duration::from_secs(1);
        let Decision::Fire { signature, .. } =
            fire_settled(&claude_trust_prompt(true), &mut state, later)
        else {
            panic!("the Yes-selected screen must confirm");
        };
        assert_eq!(signature, AutoApproveSignature::ClaudeTrust);
        assert_eq!(signature.bytes(), b"\r");
    }

    #[test]
    fn claude_trust_screen_offers_a_person_only_the_confirming_step() {
        let no = claude_trust_prompt(false);
        let yes = claude_trust_prompt(true);
        assert_eq!(
            find_person_prompt(&no, cursor(0), AgentKind::ClaudeCode, false),
            None
        );
        assert_eq!(
            find_person_prompt(&yes, cursor(0), AgentKind::ClaudeCode, false)
                .map(|matched| matched.signature),
            Some(AutoApproveSignature::ClaudeTrust)
        );
    }

    #[test]
    fn claude_trust_screen_without_its_rule_or_with_rows_below_is_left_to_the_user() {
        let now = fixed_now();
        let mut no_rule = claude_trust_prompt(false);
        no_rule[1] = String::new();
        let mut below = claude_trust_prompt(true);
        below[13] = "❯ ".to_string() + "hello";
        let mut third = claude_trust_prompt(true);
        third[10] = "   Maybe later".to_string();
        let mut renamed = claude_trust_prompt(true);
        renamed[9] = " ❯ Yes, trust everything".to_string();
        for prompt in [no_rule, below, third, renamed] {
            let mut state = AutoApproveState::default();
            assert_eq!(
                fire_settled(&prompt, &mut state, now),
                Decision::Hold,
                "must not answer {prompt:?}"
            );
        }
    }

    #[test]
    fn trust_only_scope_answers_trust_screens_and_nothing_else() {
        let now = fixed_now();
        for (prompt, expected) in [
            (codex_trust_prompt(), Some(AutoApproveSignature::CodexTrust)),
            (agy_trust_prompt(), Some(AutoApproveSignature::AgyTrust)),
            (
                claude_trust_prompt(false),
                Some(AutoApproveSignature::ClaudeTrustSelect),
            ),
            (
                claude_trust_prompt(true),
                Some(AutoApproveSignature::ClaudeTrust),
            ),
            (codex_command_prompt(), None),
            (agy_command_prompt(), None),
            (claude_edit_prompt_for("hello.txt"), None),
        ] {
            let mut state = AutoApproveState::default();
            let ctx = base_ctx(now);
            let cursor = cursor((prompt.len() - 1) as u16);
            assert_eq!(
                detect_and_update(&prompt, cursor, ctx, &mut state, Scope::TrustOnly),
                Decision::Hold
            );
            let fired = match detect_and_update(
                &prompt,
                cursor,
                settled(ctx),
                &mut state,
                Scope::TrustOnly,
            ) {
                Decision::Fire { signature, .. } => Some(signature),
                _ => None,
            };
            assert_eq!(fired, expected, "{prompt:?}");
        }
    }

    #[test]
    fn trust_only_scans_wait_out_the_interval_unless_a_prompt_is_tracked() {
        let now = fixed_now();
        let mut state = AutoApproveState::default();
        assert!(state.take_trust_scan(now));
        assert_eq!(state.trust_scan_due(), None);
        assert!(!state.take_trust_scan(now + Duration::from_millis(10)));
        assert_eq!(state.trust_scan_due(), Some(now + TRUST_SCAN_INTERVAL));
        assert!(state.take_trust_scan(now + TRUST_SCAN_INTERVAL));
        assert_eq!(state.trust_scan_due(), None);

        let prompt = codex_trust_prompt();
        let cursor = cursor((prompt.len() - 1) as u16);
        let ctx = base_ctx(now + TRUST_SCAN_INTERVAL);
        assert_eq!(
            detect_and_update(&prompt, cursor, ctx, &mut state, Scope::TrustOnly),
            Decision::Hold
        );
        assert!(state.take_trust_scan(ctx.now + Duration::from_millis(10)));
    }

    #[test]
    fn trust_screen_in_a_narrow_pane_wraps_path_and_footer() {
        let now = fixed_now();
        let prompt = rows(&[
            "Accessing workspace:",
            "",
            "/private/var/folders/pz/",
            "T/noa-trust-6pqs82g4",
            "",
            "Do you trust the contents of this project?",
            "",
            "Antigravity CLI requires",
            "permission to read, edit, and",
            "execute files here.",
            "",
            "> Yes, I trust this folder",
            "  No, exit",
            "",
            "  ↑/↓ Navigate · enter",
            "Confirm",
        ]);
        let mut state = AutoApproveState::default();
        let ctx = base_ctx(now);
        let cursor = cursor((prompt.len() - 1) as u16);
        assert_eq!(
            detect_and_update_any_agent(&prompt, cursor, ctx, &mut state),
            Decision::Hold
        );
        assert!(matches!(
            detect_and_update_any_agent(&prompt, cursor, settled(ctx), &mut state),
            Decision::Fire {
                signature: AutoApproveSignature::AgyTrust,
                ..
            }
        ));
    }

    fn agy_command_prompt() -> Vec<RowText> {
        rows(&[
            "Command",
            "────────────────────",
            "",
            "Requesting permission for:",
            "    python3 -c '",
            "    import time, gzip, re",
            "",
            "    t0 = time.time()",
            "    ⋯ (10 lines hidden)",
            "",
            "Do you want to proceed?",
            "> 1. Yes",
            "  2. Yes, and always allow in this conversation for commands that start with",
            "'python3 -c '",
            "import time, gzip, re",
            "",
            "t0 = time.time()",
            "msg_id = \"35285538\"",
            "pat = r...'",
            "  3. Yes, and always allow for commands that start with 'python3 -c '",
            "import time, gzip, re",
            "",
            "t0 = time.time()",
            "msg_id = \"35285538\"",
            "pat = r...' (Persist to settings.json)",
            "  4. No",
            "",
            "  ↑/↓ Navigate · tab Amend · ctrl+g edit/expand command",
            " TOOL USE  | Gemini 3.8 Flash (High) |  main | Context: 6.94%",
        ])
    }

    fn agy_run_command_prompt() -> Vec<RowText> {
        rows(&[
            "────────────────────",
            "",
            "Requesting permission for:",
            "    git -C sample-project submodule status || true",
            "",
            "Run this command?",
            "> 1. Yes, run command",
            "  2. Yes, and always allow in this conversation for commands that start with 'git -C sample-project submodule status'",
            "  3. Yes, and always allow for commands that start with 'git -C sample-project submodule status' (Persist to settings.json)",
            "  4. No, cancel",
            "",
            "  ↑/↓ Navigate · tab Amend · ctrl+g edit/expand command",
            " TOOL USE  | Gemini 3.8 Flash (High) | Context: 2.12%",
        ])
    }

    fn agy_multiline_run_command_prompt() -> Vec<RowText> {
        rows(&[
            "Command",
            "────────────────────",
            "",
            "Requesting permission for:",
            "   for repo in sample-admin-python sample-admin-node; do",
            "     echo \"=== $repo ===\"",
            "     git -C \"$repo\" status --short",
            "     git -C \"$repo\" log -n 1 --oneline",
            "   ⋯ (1 lines hidden)",
            "",
            "Run this command?",
            "> 1. Yes, run command",
            "  2. Yes, and always allow in this conversation for commands that start with 'for repo in sample-admin-python sample-admin-node; do",
            "  echo \"=== $repo ===\"...'",
            "  3. Yes, and always allow for commands that start with 'for repo in sample-admin-python sample-admin-node; do",
            "  echo \"=== $repo ===\"...' (Persist to settings.json)",
            "  4. No, cancel",
            "",
            "  ↑/↓ Navigate · tab Amend · ctrl+g edit/expand command",
            " TOOL USE  | Gemini 3.8 Flash (High) | Context: 3.68%",
        ])
    }

    fn agy_log_search_command_prompt() -> Vec<RowText> {
        rows(&[
            "────────────────────",
            "",
            "Requesting permission for:",
            "   rg -z -m 10 '\"errorCode\"' sample-webapi*.log.gz",
            "",
            "Run this command?",
            "> 1. Yes, run command",
            "  2. Yes, and always allow in this conversation for commands that start with 'rg'",
            "  3. Yes, and always allow for commands that start with 'rg' (Persist to settings.json)",
            "  4. No, cancel",
            "",
            "  ↑/↓ Navigate · tab Amend · ctrl+g edit/expand command",
            " TOOL USE  | Gemini 3.8 Flash (High) | Context: 3.39%",
            "",
            "",
            "",
        ])
    }

    fn agy_review_command_prompt() -> Vec<RowText> {
        let mut prompt = agy_multiline_run_command_prompt();
        let footer = prompt.len() - 2;
        prompt[footer].push_str(" · ctrl+r Review");
        prompt
    }

    fn assert_no_auto_approval(prompt: &[RowText]) {
        let mut state = AutoApproveState::default();
        let ctx = base_ctx(fixed_now());
        for _ in 0..3 {
            assert_eq!(
                detect_and_update_any_agent(prompt, cursor(0), ctx, &mut state),
                Decision::Hold,
                "must not approve {prompt:?}"
            );
        }
    }

    #[test]
    fn detect_codex_and_agy_screenshot_layouts_confirm_only_once_with_enter() {
        let now = fixed_now();
        for (prompt, expected, agent, label) in [
            (
                codex_command_prompt(),
                AutoApproveSignature::CodexCommand,
                AgentKind::Codex,
                "Command",
            ),
            (
                agy_question_prompt(),
                AutoApproveSignature::AgyAskUserQuestion,
                AgentKind::Agy,
                "Question",
            ),
            (
                agy_command_prompt(),
                AutoApproveSignature::AgyCommand,
                AgentKind::Agy,
                "Command",
            ),
            (
                agy_run_command_prompt(),
                AutoApproveSignature::AgyCommand,
                AgentKind::Agy,
                "Command",
            ),
            (
                agy_multiline_run_command_prompt(),
                AutoApproveSignature::AgyCommand,
                AgentKind::Agy,
                "Command",
            ),
            (
                agy_review_command_prompt(),
                AutoApproveSignature::AgyCommand,
                AgentKind::Agy,
                "Command",
            ),
            (
                agy_log_search_command_prompt(),
                AutoApproveSignature::AgyCommand,
                AgentKind::Agy,
                "Command",
            ),
            (
                codex_trust_prompt(),
                AutoApproveSignature::CodexTrust,
                AgentKind::Codex,
                "Trust",
            ),
            (
                agy_trust_prompt(),
                AutoApproveSignature::AgyTrust,
                AgentKind::Agy,
                "Trust",
            ),
        ] {
            let mut state = AutoApproveState::default();
            let mut ctx = base_ctx(now);
            ctx.alt_screen = false;
            let cursor = cursor((prompt.len() - 1) as u16);
            assert_eq!(
                detect_and_update_any_agent(&prompt, cursor, ctx, &mut state),
                Decision::Hold
            );
            assert!(state.needs_static_rescan());
            ctx.now += CODEX_PROMPT_SETTLE;
            let Decision::Fire {
                signature,
                region_hash,
                disable_after,
            } = detect_and_update_any_agent(&prompt, cursor, ctx, &mut state)
            else {
                panic!("stable menu should fire");
            };
            assert_eq!(signature, expected);
            assert_eq!(signature.agent(), agent);
            assert_eq!(signature.bytes(), b"\r");
            assert_eq!(signature.label(), label);
            assert!(!disable_after);
            assert_eq!(
                rescan_signature(&prompt, signature, cursor, ctx)
                    .unwrap()
                    .region_hash,
                region_hash
            );
            assert_eq!(
                detect_and_update_any_agent(&prompt, cursor, ctx, &mut state),
                Decision::Hold
            );
            state.apply_feedback(signature, region_hash, true, now);
            assert_eq!(
                detect_and_update_any_agent(&prompt, cursor, ctx, &mut state),
                Decision::Hold
            );
            assert!(!state.needs_static_rescan());
            assert_eq!(
                detect_and_update_any_agent(
                    &rows(&["Working..."]),
                    Point { x: 0, y: 0 },
                    ctx,
                    &mut state
                ),
                Decision::Hold
            );
            assert_eq!(
                detect_and_update_any_agent(&prompt, cursor, ctx, &mut state),
                Decision::Hold
            );
            assert!(matches!(
                detect_and_update_any_agent(&prompt, cursor, settled(ctx), &mut state),
                Decision::Fire { .. }
            ));
        }
    }

    #[test]
    fn agy_command_redirections_do_not_count_as_selected_options() {
        for prompt in [
            agy_run_command_prompt(),
            agy_multiline_run_command_prompt(),
            agy_command_prompt(),
        ] {
            for redirection in ["> output.log", ">> output.log", ">| output.log"] {
                let mut prompt = prompt.clone();
                let command_row = prompt
                    .iter()
                    .position(|row| row == "Requesting permission for:")
                    .unwrap()
                    + 1;
                prompt.insert(command_row, format!("    {redirection}"));
                let mut terminal = Terminal::new(noa_core::GridSize::new(140, 40));
                let mut stream = noa_vt::Stream::new();
                stream.feed(prompt.join("\r\n").as_bytes(), &mut terminal);
                let screen = viewport_rows_from_terminal(&terminal);
                let cursor = Point {
                    x: terminal.active().cursor.x,
                    y: terminal.active().cursor.y,
                };
                let now = fixed_now();
                let ctx = base_ctx(now);
                let mut state = AutoApproveState::default();
                assert_eq!(
                    detect_and_update_any_agent(&screen, cursor, ctx, &mut state),
                    Decision::Hold
                );
                let Decision::Fire {
                    signature,
                    region_hash,
                    ..
                } = detect_and_update_any_agent(&screen, cursor, ctx, &mut state)
                else {
                    panic!("command redirection must not block approval: {screen:?}");
                };
                assert_eq!(signature, AutoApproveSignature::AgyCommand);
                assert_eq!(signature.bytes(), b"\r");
                assert_eq!(
                    rescan_signature(&screen, signature, cursor, ctx)
                        .unwrap()
                        .region_hash,
                    region_hash
                );
                state.apply_feedback(signature, region_hash, true, now);
                assert_eq!(
                    detect_and_update_any_agent(&screen, cursor, ctx, &mut state),
                    Decision::Hold
                );
            }
        }
    }

    #[test]
    fn detect_menu_requires_complete_context_and_selected_safe_choice() {
        for (prompt, mutations) in [
            (
                codex_command_prompt(),
                vec![
                    (0, "Would you like to do something else?"),
                    (6, "$ "),
                    (8, "  1. Yes, proceed (y)"),
                    (8, "› 1. Yes, proceed (y), and remember this choice"),
                    (8, "› 2. Yes, and don't ask again (p)"),
                    (
                        9,
                        "› 2. Yes, and don't ask again for commands that start with `git add` (p)",
                    ),
                    (10, "  3. Yes, approve everything"),
                    (12, "Press enter to confirm"),
                    (
                        12,
                        "Press enter to confirm or esc to cancel · ctrl+r Review",
                    ),
                    (
                        12,
                        "Press enter to confirm or esc to cancel or x to open thread",
                    ),
                ],
            ),
            (
                agy_question_prompt(),
                vec![
                    (0, "Not a question dialog"),
                    (3, "Question 0/1: Choose a task"),
                    (3, "Question 2/1: Choose a task"),
                    (3, "Question 1/1:"),
                    (5, "  1. (Recommended) テストを実行する"),
                    (5, "> 1. テストを実行する"),
                    (5, "> 2. (Recommended) テストを実行する"),
                    (6, "> 2. 静的解析を実行する"),
                    (9, "  5. Delete everything"),
                    (11, "space Toggle · enter Submit"),
                    (11, "↑/↓ Navigate · enter Select · esc Skip · ctrl+r Review"),
                    (12, "$ another command"),
                ],
            ),
            (
                agy_command_prompt(),
                vec![
                    (0, "Question"),
                    (3, "Requesting something else:"),
                    (10, "Do you want to continue?"),
                    (11, "  1. Yes"),
                    (11, "> 1. Yes, and always allow in this conversation"),
                    (
                        12,
                        "> 2. Yes, and always allow in this conversation for commands that start with",
                    ),
                    (12, "  2. Yes, approve everything"),
                    (
                        12,
                        "  3. Yes, and always allow in this conversation for commands that start with",
                    ),
                    (12, "stray text before any broader choice"),
                    (25, "  4. No, and tell agy what to do differently"),
                    (25, "  5. No"),
                    (25, ""),
                    (27, "  ↑/↓ Navigate · enter Select · esc Skip"),
                    (28, "$ another command"),
                    (
                        28,
                        "TOOL USE  | Gemini 3.8 Flash (High) |  main | Context: n/a",
                    ),
                ],
            ),
            (
                agy_run_command_prompt(),
                vec![
                    (2, "Requesting something else:"),
                    (3, ""),
                    (5, "Do you want to proceed?"),
                    (5, "Run another command?"),
                    (6, "  1. Yes, run command"),
                    (6, "> 1. Yes"),
                    (6, "> 1. Yes, run command, and always allow"),
                    (
                        7,
                        "> 2. Yes, and always allow in this conversation for commands that start with 'git'",
                    ),
                    (7, "  2. Yes, approve everything"),
                    (7, "stray text before any broader choice"),
                    (
                        8,
                        "> 3. Yes, and always allow for commands that start with 'git' (Persist to settings.json)",
                    ),
                    (9, "  4. No"),
                    (9, "  4. No, cancel and do something else"),
                    (9, "  5. No, cancel"),
                    (9, ""),
                    (11, "  ↑/↓ Navigate · enter Select · esc Skip"),
                    (12, "$ another command"),
                    (12, "TOOL USE | Gemini 3.8 Flash (High) | Context: n/a"),
                ],
            ),
            (
                agy_review_command_prompt(),
                vec![
                    (11, "  1. Yes, run command"),
                    (11, "> 1. Yes, run command, and always allow"),
                    (
                        12,
                        "> 2. Yes, and always allow in this conversation for commands that start with 'git'",
                    ),
                    (16, ""),
                    (
                        18,
                        "↑/↓ Navigate · tab Amend · ctrl+g edit/expand command · ctrl+r",
                    ),
                    (
                        18,
                        "↑/↓ Navigate · tab Amend · ctrl+g edit/expand command · ctrl+r Approve",
                    ),
                    (
                        18,
                        "↑/↓ Navigate · tab Amend · ctrl+g edit/expand command · ctrl+r Review · enter Approve all",
                    ),
                    (19, "$ another command"),
                ],
            ),
        ] {
            for (index, replacement) in mutations {
                let mut changed = prompt.clone();
                changed[index] = replacement.to_string();
                assert_no_auto_approval(&changed);
            }
            // Earlier output cannot be mistaken for an active dialog.
            let mut stale = prompt.clone();
            stale.push("The task is complete. Type another request.".to_string());
            assert_no_auto_approval(&stale);
            for prefix_len in 0..prompt.len() - 1 {
                assert_no_auto_approval(&prompt[..prefix_len]);
            }
        }
    }

    #[test]
    fn detect_menu_supports_wrapped_choices_and_no_remember_option() {
        let mut codex = codex_command_prompt();
        codex.remove(9);
        codex[9] = "  2. No, and tell Codex what to do differently (esc)".to_string();
        let mut agy = agy_question_prompt();
        agy.insert(
            6,
            "     with additional details on the next row".to_string(),
        );
        agy[3] = "Question 2/3: 次の作業は？".to_string();
        for prompt in [codex, agy] {
            let mut state = AutoApproveState::default();
            let ctx = base_ctx(fixed_now());
            assert_eq!(
                detect_and_update_any_agent(&prompt, cursor(0), ctx, &mut state),
                Decision::Hold
            );
            assert!(matches!(
                detect_and_update_any_agent(&prompt, cursor(0), settled(ctx), &mut state),
                Decision::Fire { .. }
            ));
        }
    }

    #[test]
    fn menu_signatures_remain_bound_to_their_agent_and_input_guards() {
        let now = fixed_now();
        for (prompt, agent) in [
            (codex_command_prompt(), AgentKind::Codex),
            (agy_question_prompt(), AgentKind::Agy),
            (agy_command_prompt(), AgentKind::Agy),
            (agy_run_command_prompt(), AgentKind::Agy),
            (agy_review_command_prompt(), AgentKind::Agy),
        ] {
            let mut state = AutoApproveState::default();
            let _ = detect_and_update_any_agent(&prompt, cursor(0), base_ctx(now), &mut state);
            let ctx = settled(base_ctx(now));
            assert!(matches!(
                detect(&prompt, cursor(0), agent, ctx, &state),
                Decision::Fire { .. }
            ));
            for other in [
                AgentKind::ClaudeCode,
                AgentKind::Codex,
                AgentKind::Agy,
                AgentKind::Generic,
            ] {
                if other != agent {
                    assert!(!matches!(
                        detect(&prompt, cursor(0), other, ctx, &state),
                        Decision::Fire { .. }
                    ));
                }
            }
            let mut blocked = ctx;
            blocked.alt_screen = false;
            blocked.scrollback_offset = 1;
            assert_eq!(
                detect(&prompt, cursor(0), agent, blocked, &state),
                Decision::Suppressed(SuppressReason::ViewportNotLive)
            );
            blocked = ctx;
            blocked.guards.ime_preedit_active = true;
            assert_eq!(
                detect(&prompt, cursor(0), agent, blocked, &state),
                Decision::Suppressed(SuppressReason::ImePreedit)
            );
        }
    }

    #[test]
    fn menu_hash_covers_command_question_and_all_choices_but_not_cost() {
        let now = fixed_now();
        let ctx = settled(base_ctx(now));
        for (mut prompt, change_row) in [
            (codex_command_prompt(), 6),
            (agy_question_prompt(), 8),
            (agy_command_prompt(), 5),
            (agy_run_command_prompt(), 3),
        ] {
            let mut state = AutoApproveState::default();
            let _ = detect_and_update_any_agent(&prompt, cursor(0), base_ctx(now), &mut state);
            let Decision::Fire {
                signature,
                region_hash,
                ..
            } = detect_and_update_any_agent(&prompt, cursor(0), ctx, &mut state)
            else {
                panic!("stable menu should fire");
            };
            state.apply_feedback(signature, region_hash, true, now);
            if signature == AutoApproveSignature::AgyAskUserQuestion {
                prompt[12] = "[Gemini 3.8 Flash (High)] Cost: $0.0100".to_string();
            }
            if signature == AutoApproveSignature::AgyCommand {
                *prompt.last_mut().unwrap() =
                    " TOOL USE  | Gemini 3.8 Flash (High) |  main | Context: 7.10%".to_string();
            }
            if signature.agent() == AgentKind::Agy {
                assert_eq!(
                    detect_and_update_any_agent(&prompt, cursor(0), ctx, &mut state),
                    Decision::Hold
                );
            }
            prompt[change_row].push_str(" --changed");
            assert_ne!(
                rescan_signature(&prompt, signature, cursor(0), ctx)
                    .unwrap()
                    .region_hash,
                region_hash
            );
            assert_eq!(
                detect_and_update_any_agent(&prompt, cursor(0), ctx, &mut state),
                Decision::Hold
            );
            assert!(matches!(
                detect_and_update_any_agent(&prompt, cursor(0), settled(ctx), &mut state),
                Decision::Fire { .. }
            ));
            let selected = prompt
                .iter_mut()
                .find(|row| selected_option(row).is_some())
                .unwrap();
            *selected = selected_option(selected).unwrap().to_string();
            assert!(rescan_signature(&prompt, signature, cursor(0), ctx).is_none());
        }
    }

    #[test]
    fn static_menu_rearms_after_input_cooldown_without_new_output() {
        let now = fixed_now();
        for prompt in [
            codex_command_prompt(),
            agy_question_prompt(),
            agy_command_prompt(),
            agy_run_command_prompt(),
        ] {
            for paste in [false, true] {
                let mut state = AutoApproveState::default();
                let mut ctx = base_ctx(now);
                if paste {
                    ctx.guards.mark_paste(now);
                } else {
                    ctx.guards.mark_user_input(now);
                }
                assert!(matches!(
                    detect_and_update_any_agent(&prompt, cursor(0), ctx, &mut state),
                    Decision::Suppressed(_)
                ));
                assert!(state.needs_static_rescan());
                ctx.now += USER_INPUT_SUPPRESSION;
                assert_eq!(
                    detect_and_update_any_agent(&prompt, cursor(0), ctx, &mut state),
                    Decision::Hold
                );
                assert!(matches!(
                    detect_and_update_any_agent(&prompt, cursor(0), ctx, &mut state),
                    Decision::Fire { .. }
                ));
            }
        }
        let mut state = AutoApproveState::default();
        let mut ctx = base_ctx(now);
        ctx.guards.mark_user_input(now);
        let _ = detect_and_update_any_agent(&codex_command_prompt(), cursor(0), ctx, &mut state);
        let _ =
            detect_and_update_any_agent(&rows(&["unrelated output"]), cursor(0), ctx, &mut state);
        assert!(!state.needs_static_rescan());
    }

    #[test]
    fn codex_prompt_waits_for_settle_before_firing() {
        // Codex 0.156.1 drops an Enter sent right after the modal's first
        // paint; a second frame arriving within the settle window must not
        // fire, and must keep the prompt armed for the stability rescan.
        let prompt = codex_command_prompt();
        let first_seen = base_ctx(fixed_now());
        let mut state = AutoApproveState::default();
        assert_eq!(
            detect_and_update_any_agent(&prompt, cursor(0), first_seen, &mut state),
            Decision::Hold
        );
        let mut early = first_seen;
        early.now += CODEX_PROMPT_SETTLE - Duration::from_millis(1);
        assert_eq!(
            detect_and_update_any_agent(&prompt, cursor(0), early, &mut state),
            Decision::Hold
        );
        assert!(state.needs_static_rescan());
        assert!(matches!(
            detect_and_update_any_agent(&prompt, cursor(0), settled(first_seen), &mut state),
            Decision::Fire {
                signature: AutoApproveSignature::CodexCommand,
                ..
            }
        ));

        // Other agents keep firing on the second consecutive match.
        let prompt = claude_edit_prompt();
        let ctx = base_ctx(fixed_now());
        let mut state = AutoApproveState::default();
        let _ = detect_and_update_any_agent(&prompt, cursor(1), ctx, &mut state);
        assert!(matches!(
            detect_and_update_any_agent(&prompt, cursor(1), ctx, &mut state),
            Decision::Fire { .. }
        ));
    }

    #[test]
    fn scrolled_back_prompt_rearms_when_viewport_returns_live() {
        let now = fixed_now();
        for prompt in [
            codex_command_prompt(),
            claude_edit_prompt(),
            agy_command_prompt(),
        ] {
            let cursor = cursor(if prompt == claude_edit_prompt() { 1 } else { 0 });
            let mut state = AutoApproveState::default();
            let mut ctx = base_ctx(now);
            ctx.alt_screen = false;
            ctx.scrollback_offset = 3;
            assert_eq!(
                detect_and_update_any_agent(&prompt, cursor, ctx, &mut state),
                Decision::Suppressed(SuppressReason::ViewportNotLive)
            );
            assert!(state.needs_static_rescan());
            ctx.scrollback_offset = 0;
            assert_eq!(
                detect_and_update_any_agent(&prompt, cursor, ctx, &mut state),
                Decision::Hold
            );
            assert!(matches!(
                detect_and_update_any_agent(&prompt, cursor, settled(ctx), &mut state),
                Decision::Fire { .. }
            ));
        }
        // Nothing at the live bottom: scrolled-back tracking costs no rescan.
        let mut state = AutoApproveState::default();
        let mut ctx = base_ctx(now);
        ctx.alt_screen = false;
        ctx.scrollback_offset = 3;
        let _ =
            detect_and_update_any_agent(&rows(&["unrelated output"]), cursor(0), ctx, &mut state);
        assert!(!state.needs_static_rescan());
    }

    #[test]
    fn live_rows_ignore_viewport_scrollback() {
        let mut terminal = Terminal::new(noa_core::GridSize::new(20, 3));
        let mut stream = noa_vt::Stream::new();
        stream.feed(b"one\r\ntwo\r\nthree\r\nfour\r\nfive", &mut terminal);
        terminal.scroll_viewport_up(2);
        assert_ne!(terminal.viewport_offset(), 0);
        assert_eq!(
            viewport_rows_from_terminal(&terminal),
            rows(&["one", "two", "three"])
        );
        assert_eq!(
            live_rows_from_terminal(&terminal),
            rows(&["three", "four", "five"])
        );
        terminal.scroll_viewport_to_bottom();
        assert_eq!(
            live_rows_from_terminal(&terminal),
            viewport_rows_from_terminal(&terminal)
        );
    }

    #[test]
    fn static_menu_rearms_after_ime_preedit_without_new_output() {
        let prompt = agy_log_search_command_prompt();
        let mut ctx = base_ctx(fixed_now());
        let mut state = AutoApproveState::default();
        ctx.guards.ime_preedit_active = true;
        for _ in 0..3 {
            assert_eq!(
                detect_and_update_any_agent(&prompt, cursor(0), ctx, &mut state),
                Decision::Suppressed(SuppressReason::ImePreedit)
            );
            assert!(
                state.needs_static_rescan(),
                "a prompt arriving during IME composition must survive until composition ends"
            );
        }

        ctx.guards.ime_preedit_active = false;
        assert_eq!(
            detect_and_update_any_agent(&prompt, cursor(0), ctx, &mut state),
            Decision::Hold
        );
        let Decision::Fire {
            signature,
            region_hash,
            ..
        } = detect_and_update_any_agent(&prompt, cursor(0), ctx, &mut state)
        else {
            panic!("the unchanged prompt must fire after two unsuppressed scans");
        };
        assert_eq!(signature, AutoApproveSignature::AgyCommand);
        assert_eq!(signature.bytes(), b"\r");
        state.apply_feedback(signature, region_hash, true, ctx.now);
        ctx.guards.ime_preedit_active = true;
        let _ = detect_and_update_any_agent(&prompt, cursor(0), ctx, &mut state);
        assert!(!state.needs_static_rescan());
        ctx.guards.ime_preedit_active = false;
        assert_eq!(
            detect_and_update_any_agent(&prompt, cursor(0), ctx, &mut state),
            Decision::Hold
        );

        ctx.guards.ime_preedit_active = true;
        let _ =
            detect_and_update_any_agent(&rows(&["unrelated output"]), cursor(0), ctx, &mut state);
        assert!(!state.needs_static_rescan());
    }

    #[test]
    fn static_rescan_tracks_changed_prompts_after_an_accepted_approval() {
        let now = fixed_now();
        let mut state = AutoApproveState::default();
        let mut ctx = base_ctx(now);
        let prompt = codex_command_prompt();
        let _ = detect_and_update_any_agent(&prompt, cursor(0), ctx, &mut state);
        let Decision::Fire {
            signature,
            region_hash,
            ..
        } = detect_and_update_any_agent(&prompt, cursor(0), settled(ctx), &mut state)
        else {
            panic!("stable menu should fire");
        };
        state.apply_feedback(signature, region_hash, true, now);
        ctx.guards.mark_user_input(now);
        let _ = detect_and_update_any_agent(&prompt, cursor(0), ctx, &mut state);
        assert!(
            !state.needs_static_rescan(),
            "an unchanged consumed dialog must stay idle"
        );
        let mut changed = prompt;
        changed[6] = "$ git diff --cached".to_string();
        let _ = detect_and_update_any_agent(&changed, cursor(0), ctx, &mut state);
        assert!(
            state.needs_static_rescan(),
            "a new dialog must survive the cooldown"
        );
        ctx.now += USER_INPUT_SUPPRESSION;
        let _ = detect_and_update_any_agent(&changed, cursor(0), ctx, &mut state);
        let Decision::Fire {
            signature,
            region_hash,
            ..
        } = detect_and_update_any_agent(&changed, cursor(0), ctx, &mut state)
        else {
            panic!("new command should fire");
        };
        state.apply_feedback(signature, region_hash, true, ctx.now);
        let _ = detect_and_update_any_agent(&agy_question_prompt(), cursor(0), ctx, &mut state);
        assert!(
            state.needs_static_rescan(),
            "changing signature also advances the screen"
        );
    }

    #[test]
    fn detect_menu_from_vt_grid_with_hidden_cursor_and_split_utf8() {
        for (prompt, expected, cols) in [
            (
                agy_log_search_command_prompt(),
                AutoApproveSignature::AgyCommand,
                94,
            ),
            (
                codex_command_prompt(),
                AutoApproveSignature::CodexCommand,
                140,
            ),
            (
                agy_question_prompt(),
                AutoApproveSignature::AgyAskUserQuestion,
                140,
            ),
            (agy_command_prompt(), AutoApproveSignature::AgyCommand, 140),
            (
                agy_run_command_prompt(),
                AutoApproveSignature::AgyCommand,
                140,
            ),
            (
                agy_multiline_run_command_prompt(),
                AutoApproveSignature::AgyCommand,
                90,
            ),
            (
                agy_multiline_run_command_prompt(),
                AutoApproveSignature::AgyCommand,
                140,
            ),
            (
                agy_review_command_prompt(),
                AutoApproveSignature::AgyCommand,
                90,
            ),
            (
                agy_review_command_prompt(),
                AutoApproveSignature::AgyCommand,
                140,
            ),
        ] {
            // Tall enough for every fixture: a dialog taller than the viewport
            // scrolls its title off and is (correctly) never recognized.
            let grid_rows = prompt.len() as u16 + 4;
            let mut terminal = Terminal::new(noa_core::GridSize::new(cols, grid_rows));
            let mut stream = noa_vt::Stream::new();
            let frame = format!("\x1b[?25l\x1b[36m{}\x1b[0m\r\n", prompt.join("\r\n"));
            for chunk in frame.as_bytes().chunks(7) {
                stream.feed(chunk, &mut terminal);
            }
            let screen = viewport_rows_from_terminal(&terminal);
            let cursor = terminal.active().cursor;
            assert!(!cursor.visible);
            let cursor = Point {
                x: cursor.x,
                y: cursor.y,
            };
            let mut state = AutoApproveState::default();
            let ctx = base_ctx(fixed_now());
            assert_eq!(
                detect_and_update_any_agent(&screen, cursor, ctx, &mut state),
                Decision::Hold
            );
            assert!(
                matches!(detect_and_update_any_agent(&screen, cursor, settled(ctx), &mut state), Decision::Fire { signature, .. } if signature == expected)
            );
        }
    }

    #[test]
    fn agy_wrapped_review_footer_from_vt_grid_confirms_only_once() {
        for cols in [65, 48, 53, 54, 55, 56, 60, 64, 70, 71, 90] {
            let mut prompt = agy_review_command_prompt();
            let status = "TOOL USE | Model | Context: 1.00%";
            *prompt.last_mut().unwrap() = status.to_string();
            let mut terminal = Terminal::new(noa_core::GridSize::new(cols, 80));
            let mut stream = noa_vt::Stream::new();
            let frame = format!("\x1b[?25l{}", prompt.join("\r\n"));
            for chunk in frame.as_bytes().chunks(7) {
                stream.feed(chunk, &mut terminal);
            }
            let screen = viewport_rows_from_terminal(&terminal);
            let footer_start = screen.iter().position(|row| row.contains("↑/↓")).unwrap();
            let footer_end = screen.iter().position(|row| row == status).unwrap() - 1;
            assert_eq!(footer_end > footer_start, cols < 71);
            let position = terminal.active().cursor;
            let cursor = Point {
                x: position.x,
                y: position.y,
            };
            let ctx = base_ctx(fixed_now());
            let mut state = AutoApproveState::default();
            assert_eq!(
                detect_and_update_any_agent(&screen, cursor, ctx, &mut state),
                Decision::Hold
            );
            let Decision::Fire {
                signature,
                region_hash,
                ..
            } = detect_and_update_any_agent(&screen, cursor, ctx, &mut state)
            else {
                panic!("complete review footer must fire at {cols} columns: {screen:?}");
            };
            assert_eq!(signature, AutoApproveSignature::AgyCommand);
            assert_eq!(signature.bytes(), b"\r");
            let matched = rescan_signature(&screen, signature, cursor, ctx).unwrap();
            assert_eq!(*matched.region.end(), footer_end);
            assert_eq!(matched.region_hash, region_hash);
            state.apply_feedback(signature, region_hash, true, ctx.now);
            for _ in 0..3 {
                assert_eq!(
                    detect_and_update_any_agent(&screen, cursor, ctx, &mut state),
                    Decision::Hold
                );
            }
            let mut invalid = screen.clone();
            invalid[footer_end].push_str(" extra output");
            assert_no_auto_approval(&invalid);
            assert!(rescan_signature(&invalid, signature, cursor, ctx).is_none());
            let mut missing = screen.clone();
            missing[footer_end].clear();
            assert!(
                rescan_signature(&missing, signature, cursor, ctx)
                    .is_none_or(|matched| matched.region_hash != region_hash)
            );
            let mut truncated = screen.clone();
            truncated[footer_end].pop();
            assert_no_auto_approval(&truncated);
            if footer_end > footer_start {
                let mut interrupted = screen.clone();
                interrupted.insert(footer_start + 1, String::new());
                assert_no_auto_approval(&interrupted);
            }
        }
    }

    #[test]
    fn agy_partial_status_redraw_does_not_repeat_accepted_approval() {
        // (fixture, status row, partial redraw, completion, dialog edit, edited row)
        for (prompt, status_row, partial, rest, edit, edit_row) in [
            (
                agy_question_prompt(),
                12u16,
                "[Gemini 3.8 Flash (High)] Cost: $",
                "0.0100",
                "Question 1/1: 次はどの作業を進めますか？",
                3u16,
            ),
            (
                agy_command_prompt(),
                28,
                " TOOL USE  | Gemini 3.8 Flash (High) |  main | Context: ",
                "7.10%",
                "    python3 -c 'print(1)'",
                4,
            ),
            (
                agy_run_command_prompt(),
                12,
                " TOOL USE  | Gemini 3.8 Flash (High) | Context: ",
                "2.50%",
                "    git -C sample-project diff",
                3,
            ),
        ] {
            let grid_rows = prompt.len() as u16 + 4;
            let mut terminal = Terminal::new(noa_core::GridSize::new(140, grid_rows));
            let mut stream = noa_vt::Stream::new();
            stream.feed(prompt.join("\r\n").as_bytes(), &mut terminal);
            let now = fixed_now();
            let ctx = base_ctx(now);
            let mut state = AutoApproveState::default();
            let screen = viewport_rows_from_terminal(&terminal);
            assert_eq!(
                detect_and_update_any_agent(&screen, cursor(status_row), ctx, &mut state),
                Decision::Hold
            );
            let Decision::Fire {
                signature,
                region_hash,
                ..
            } = detect_and_update_any_agent(&screen, cursor(status_row), ctx, &mut state)
            else {
                panic!("stable dialog should fire: {screen:?}");
            };
            state.apply_feedback(signature, region_hash, true, now);

            stream.feed(
                format!("\x1b[{};1H\x1b[2K{partial}", status_row + 1).as_bytes(),
                &mut terminal,
            );
            let partial_screen = viewport_rows_from_terminal(&terminal);
            assert_no_auto_approval(&partial_screen);
            assert_eq!(
                detect_and_update_any_agent(&partial_screen, cursor(status_row), ctx, &mut state),
                Decision::Hold
            );
            stream.feed(rest.as_bytes(), &mut terminal);
            let restored = viewport_rows_from_terminal(&terminal);
            assert_eq!(
                rescan_signature(&restored, signature, cursor(status_row), ctx)
                    .unwrap()
                    .region_hash,
                region_hash
            );
            for _ in 0..3 {
                assert_eq!(
                    detect_and_update_any_agent(&restored, cursor(status_row), ctx, &mut state),
                    Decision::Hold,
                    "redrawing only the status row must not send another Enter"
                );
            }
            assert!(!state.needs_static_rescan());
            assert_eq!(state.approvals.len(), 1);

            stream.feed(
                format!("\x1b[{};1H\x1b[2K{edit}", edit_row + 1).as_bytes(),
                &mut terminal,
            );
            let changed = viewport_rows_from_terminal(&terminal);
            assert_eq!(
                detect_and_update_any_agent(&changed, cursor(edit_row), ctx, &mut state),
                Decision::Hold
            );
            assert!(matches!(
                detect_and_update_any_agent(&changed, cursor(edit_row), ctx, &mut state),
                Decision::Fire { region_hash: new_hash, .. } if new_hash != region_hash
            ));
        }
    }

    // Layout from codex-rs `write_stdin_approval_modal` snapshot (0.158+).
    fn codex_stdin_prompt(title: &str, input: &str) -> Vec<RowText> {
        rows(&[
            title,
            "",
            input,
            "",
            "",
            "› 1. Yes, proceed (y)",
            "  2. No, and tell Codex what to do differently (esc)",
            "",
            "Press enter to confirm or esc to cancel",
        ])
    }

    #[test]
    fn detect_codex_stdin_approval_prompts() {
        let now = fixed_now();
        for title in [
            "Would you like to send input to terminal 42?",
            "Would you like to send input to the existing terminal?",
        ] {
            let prompt = codex_stdin_prompt(title, "Input: \"confirm\\n\"");
            let mut state = AutoApproveState::default();
            let ctx = base_ctx(now);
            let cursor = cursor((prompt.len() - 1) as u16);
            assert_eq!(
                detect_and_update_any_agent(&prompt, cursor, ctx, &mut state),
                Decision::Hold
            );
            let Decision::Fire { signature, .. } =
                detect_and_update_any_agent(&prompt, cursor, settled(ctx), &mut state)
            else {
                panic!("codex stdin prompt should fire: {prompt:?}");
            };
            assert_eq!(signature, AutoApproveSignature::CodexCommand);
        }
    }

    #[test]
    fn codex_stdin_prompt_requires_its_input_row() {
        let now = fixed_now();
        for prompt in [
            codex_stdin_prompt("Would you like to send input to terminal 42?", ""),
            // A `$ command` row does not stand in for the stdin dialog's input.
            codex_stdin_prompt("Would you like to send input to terminal 42?", "$ rm -rf x"),
            codex_stdin_prompt(
                "Would you like to send input to terminal 4 2?",
                "Input: \"y\"",
            ),
        ] {
            let mut state = AutoApproveState::default();
            let cursor = cursor((prompt.len() - 1) as u16);
            for ctx in [base_ctx(now), settled(base_ctx(now))] {
                assert!(
                    !matches!(
                        detect_and_update_any_agent(&prompt, cursor, ctx, &mut state),
                        Decision::Fire { .. }
                    ),
                    "must not fire: {prompt:?}"
                );
            }
        }
    }

    #[test]
    fn detect_codex_prompts_without_environment_row() {
        let now = fixed_now();
        for prompt in [
            codex_local_command_prompt(),
            codex_cross_thread_command_prompt(),
        ] {
            let mut state = AutoApproveState::default();
            let mut ctx = base_ctx(now);
            ctx.alt_screen = false;
            let cursor = cursor((prompt.len() - 1) as u16);
            assert_eq!(
                detect_and_update_any_agent(&prompt, cursor, ctx, &mut state),
                Decision::Hold
            );
            let Decision::Fire { signature, .. } =
                detect_and_update_any_agent(&prompt, cursor, settled(ctx), &mut state)
            else {
                panic!("codex prompt without Environment row should fire: {prompt:?}");
            };
            assert_eq!(signature, AutoApproveSignature::CodexCommand);
        }
    }

    #[test]
    fn codex_environment_prompt_with_wide_reason_from_vt_grid() {
        // Layout from the 2026-09-11 screenshot (`Environment:` present,
        // wide-character `Reason:`), painted the way ratatui does: absolute
        // cursor positioning per row, styled spans, hidden cursor parked on
        // the footer row.
        let cols = 200u16;
        let grid_rows = 40u16;
        let mut terminal = Terminal::new(noa_core::GridSize::new(cols, grid_rows));
        let mut stream = noa_vt::Stream::new();
        let top = 26u16;
        let lines: Vec<String> = vec![
            "  \x1b[1mWould you like to run the following command?\x1b[0m".into(),
            "".into(),
            "  Environment: \x1b[1mlocal\x1b[0m".into(),
            "".into(),
            "  Reason: \x1b[3mSwiftのコンパイラーキャッシュへの書き込みがサンドボックスで拒否されたため、権限を拡張してチート機能を含むホスト試験を実行してよいですか？\x1b[0m".into(),
            "".into(),
            "  \x1b[1m$\x1b[0m \x1b[34mmake\x1b[0m host-check".into(),
            "".into(),
            "\x1b[1;36m› 1. Yes, proceed \x1b[2m(y)\x1b[0m".into(),
            "  2. Yes, and don't ask again for commands that start with `make host-check` \x1b[2m(p)\x1b[0m".into(),
            "  3. No, and tell Codex what to do differently \x1b[2m(esc)\x1b[0m".into(),
            "".into(),
            "  \x1b[2mPress enter to confirm or esc to cancel\x1b[0m".into(),
        ];
        let mut frame = String::from("\x1b[?25l");
        for (i, line) in lines.iter().enumerate() {
            frame.push_str(&format!("\x1b[{};1H\x1b[2K{}", top + i as u16, line));
        }
        frame.push_str(&format!("\x1b[{};1H", top + lines.len() as u16));
        for chunk in frame.as_bytes().chunks(5) {
            stream.feed(chunk, &mut terminal);
        }
        let screen = viewport_rows_from_terminal(&terminal);
        let cursor = terminal.active().cursor;
        let cursor = Point {
            x: cursor.x,
            y: cursor.y,
        };
        let mut state = AutoApproveState::default();
        let ctx = base_ctx(fixed_now());
        assert_eq!(
            detect_and_update_any_agent(&screen, cursor, ctx, &mut state),
            Decision::Hold
        );
        let d = detect_and_update_any_agent(&screen, cursor, settled(ctx), &mut state);
        assert!(
            matches!(
                d,
                Decision::Fire {
                    signature: AutoApproveSignature::CodexCommand,
                    ..
                }
            ),
            "{d:?}"
        );
    }

    #[test]
    fn codex_wrapped_rejection_is_detected_from_vt_grid() {
        for remember in [false, true] {
            let mut prompt = codex_command_prompt();
            if !remember {
                prompt.remove(9);
                prompt[9] = "  2. No, and tell Codex what to do differently (esc)".to_string();
            }
            let mut terminal = Terminal::new(noa_core::GridSize::new(48, 30));
            let mut stream = noa_vt::Stream::new();
            stream.feed(prompt.join("\r\n").as_bytes(), &mut terminal);
            let screen = viewport_rows_from_terminal(&terminal);
            let rejection_end = screen
                .iter()
                .position(|row| row.trim() == "esc)")
                .expect("the rejection shortcut should wrap onto another physical row");
            let mut state = AutoApproveState::default();
            let first_seen = base_ctx(fixed_now());
            let ctx = settled(first_seen);
            let position = terminal.active().cursor;
            let cursor = Point {
                x: position.x,
                y: position.y,
            };
            assert_eq!(
                detect_and_update_any_agent(&screen, cursor, first_seen, &mut state),
                Decision::Hold
            );
            let Decision::Fire {
                signature,
                region_hash,
                ..
            } = detect_and_update_any_agent(&screen, cursor, ctx, &mut state)
            else {
                panic!("complete wrapped menu should fire (remember={remember}): {screen:?}");
            };
            assert_eq!(signature, AutoApproveSignature::CodexCommand);
            assert_eq!(signature.bytes(), b"\r");
            assert_eq!(
                rescan_signature(&screen, signature, cursor, ctx)
                    .unwrap()
                    .region_hash,
                region_hash
            );
            state.apply_feedback(signature, region_hash, true, ctx.now);
            for _ in 0..3 {
                assert_eq!(
                    detect_and_update_any_agent(&screen, cursor, ctx, &mut state),
                    Decision::Hold
                );
            }
            for invalid_suffix in ["", "esc", "enter)", "esc) extra output"] {
                let mut incomplete = screen.clone();
                incomplete[rejection_end] = invalid_suffix.to_string();
                assert_no_auto_approval(&incomplete);
            }
        }
    }

    const DENYLIST_GRID_COLS: usize = 48;

    /// Paint a Codex command dialog showing `command` on a 48-column grid,
    /// returning its rows and the settled decision.
    fn decide_codex_command_on_grid(command: &str) -> (Vec<RowText>, Decision) {
        let prompt: Vec<RowText> = codex_command_prompt()
            .into_iter()
            .map(|row| {
                if row.starts_with("$ ") {
                    command.to_string()
                } else {
                    row
                }
            })
            .collect();
        let mut terminal = Terminal::new(noa_core::GridSize::new(DENYLIST_GRID_COLS as u16, 30));
        noa_vt::Stream::new().feed(prompt.join("\r\n").as_bytes(), &mut terminal);
        let screen = viewport_rows_from_terminal(&terminal);
        let position = terminal.active().cursor;
        let cursor = Point {
            x: position.x,
            y: position.y,
        };
        let mut state = AutoApproveState::default();
        let first_seen = base_ctx(fixed_now());
        let _ = detect_and_update_any_agent(&screen, cursor, first_seen, &mut state);
        let decision =
            detect_and_update_any_agent(&screen, cursor, settled(first_seen), &mut state);
        (screen, decision)
    }

    #[test]
    fn denylist_sees_a_flag_split_by_the_grid_wrap() {
        for (program, approved) in [("ls", true), ("rm", false)] {
            // The first physical row ends exactly at `… && rm -`.
            let tail = format!(" && {program} -");
            let filler = "x".repeat(DENYLIST_GRID_COLS - "$ ".len() - tail.len());
            let (screen, decision) =
                decide_codex_command_on_grid(&format!("$ {filler}{tail}rf target"));
            assert!(
                screen.iter().any(|row| row.trim_end().ends_with(&tail))
                    && screen.iter().any(|row| row.starts_with("rf target")),
                "the flag should wrap mid-token: {screen:?}"
            );
            assert_eq!(
                matches!(decision, Decision::Fire { .. }),
                approved,
                "{program}"
            );
        }
    }

    #[test]
    fn denylist_sees_mixed_word_and_mid_word_grid_wraps() {
        // `… && git` | `reset <sha> -` | `-hard`: the first wrap falls between
        // words, the second inside `--hard`.
        let tail = " && git";
        let filler = "x".repeat(DENYLIST_GRID_COLS - "$ ".len() - tail.len());
        let reset = format!("reset {} -", &"0123456789abcdef".repeat(3)[..40]);
        assert_eq!(reset.len(), DENYLIST_GRID_COLS);
        for (mode, approved) in [("-soft", true), ("-hard", false)] {
            let (screen, decision) =
                decide_codex_command_on_grid(&format!("$ {filler}{tail}{reset}{mode}"));
            assert!(
                screen.iter().any(|row| row.trim_end() == reset)
                    && screen.iter().any(|row| row.trim_end() == mode),
                "expected three physical rows: {screen:?}"
            );
            assert_eq!(
                matches!(decision, Decision::Fire { .. }),
                approved,
                "{mode}"
            );
        }
    }

    #[test]
    fn detect_holds_for_generic_agent_even_with_known_signature() {
        let now = fixed_now();
        let state = AutoApproveState::default();
        assert_eq!(
            detect(
                &claude_edit_prompt(),
                cursor(1),
                AgentKind::Generic,
                base_ctx(now),
                &state
            ),
            Decision::Suppressed(SuppressReason::UnknownAgent)
        );
    }

    #[test]
    fn claude_permission_dialogs_match_their_signature() {
        for (screen, id) in [
            (claude_edit_prompt(), AutoApproveSignature::ClaudeEdit),
            (claude_create_prompt(), AutoApproveSignature::ClaudeWrite),
            (
                claude_question_prompt(),
                AutoApproveSignature::ClaudeAskUserQuestion,
            ),
        ] {
            let matched = find_prompt(&screen, cursor(0), Some(AgentKind::ClaudeCode), false)
                .unwrap_or_else(|| panic!("{id:?} should match"));
            assert_eq!(matched.signature, id);
            assert!(
                screen[*matched.region.start()]
                    .trim_start()
                    .starts_with(['E', 'C', '☐'])
            );
        }
    }

    #[test]
    fn claude_edit_question_may_wrap() {
        let mut screen = claude_edit_prompt();
        let question = screen
            .iter()
            .position(|row| row.contains("Do you want to make this edit"))
            .unwrap();
        screen[question] = " Do you want to make this edit to".to_string();
        screen.insert(question + 1, " crates/noa-app/src/lib.rs?".to_string());
        assert!(
            find_signature(
                &screen,
                cursor(0),
                signature(AutoApproveSignature::ClaudeEdit),
                false
            )
            .is_some()
        );
    }

    #[test]
    fn claude_bash_and_mismatched_dialogs_do_not_match() {
        let edit = signature(AutoApproveSignature::ClaudeEdit);
        let write = signature(AutoApproveSignature::ClaudeWrite);
        // Bash approvals are never answered, even when the command quotes a
        // file dialog's title.
        assert_eq!(
            find_prompt(
                &claude_bash_prompt("echo Edit file"),
                cursor(0),
                None,
                false
            ),
            None
        );
        // The title and the question must agree.
        let mut swapped = claude_create_prompt();
        swapped[3] = " Edit file".to_string();
        assert_eq!(find_signature(&swapped, cursor(0), edit, false), None);
        assert_eq!(find_signature(&swapped, cursor(0), write, false), None);
        // A safety check offers `No` first; anything but `Yes, …` before the
        // final `No` is an unknown choice.
        for (from, to) in [
            (" ❯ 1. Yes", " ❯ 1. No"),
            ("   3. No", "   3. Yes"),
            ("   2. Yes, and switch", "   2. Always, and switch"),
        ] {
            let screen: Vec<_> = claude_edit_prompt()
                .into_iter()
                .map(|row| {
                    if row.starts_with(from) {
                        row.replacen(from, to, 1)
                    } else {
                        row
                    }
                })
                .collect();
            assert_eq!(
                find_signature(&screen, cursor(0), edit, false),
                None,
                "{to}"
            );
        }
    }

    #[test]
    fn claude_dialog_must_be_the_last_thing_on_screen() {
        let edit = signature(AutoApproveSignature::ClaudeEdit);
        let mut answered = claude_edit_prompt();
        answered.extend(rows(&["⏺ Updated hello.txt", "", "❯ ", "  -- INSERT --"]));
        assert_eq!(find_signature(&answered, cursor(0), edit, false), None);

        // A stale dialog above an unknown one below it.
        let mut stacked = claude_edit_prompt();
        stacked.extend(rows(&[
            CLAUDE_RULE,
            " Allow tool execution?",
            " ❯ 1. Yes",
            "   2. No",
            "",
            " Esc to cancel · Tab to amend",
        ]));
        assert_eq!(find_signature(&stacked, cursor(0), edit, false), None);
    }

    #[test]
    fn claude_question_needs_a_single_select_single_question_menu() {
        let ask = signature(AutoApproveSignature::ClaudeAskUserQuestion);
        for (from, to) in [
            (" ☐ Color", "←  ☐ Color  ☐ Size  ✔ Submit  →"),
            ("❯ 1. Red", "❯ 1. [ ] Red"),
            ("  4. Chat about this", "  4. Something else"),
            ("  3. Type something.", "  3. Green"),
        ] {
            let screen: Vec<_> = claude_question_prompt()
                .into_iter()
                .map(|row| if row == from { to.to_string() } else { row })
                .collect();
            assert_eq!(find_signature(&screen, cursor(0), ask, false), None, "{to}");
        }
    }

    /// agy runs a user's `statusline.sh`, which may paint several rows of
    /// any text under the dialog; agy's own OSC 7501 `blocked` report then
    /// vouches that the dialog is live.
    #[test]
    fn agy_dialog_above_a_custom_status_line_needs_a_blocked_report() {
        let mut screen = agy_command_prompt();
        screen.pop();
        screen.extend(rows(&[
            "╭─ ⏳ tool use ╱ 📁 ws ╱ 4 Carbon (Medium)",
            "╰─ ctx ░░░░░░░░░░ 0.0%(0/1.0M) · quota 100% · [🛡️ Sandbox]",
        ]));
        let sig = signature(AutoApproveSignature::AgyCommand);
        assert_eq!(find_signature(&screen, cursor(0), sig, false), None);
        assert!(find_signature(&screen, cursor(0), sig, true).is_some());

        // Even then, a choice selected below the footer is another menu.
        screen.push("> 1. Yes".to_string());
        assert_eq!(find_signature(&screen, cursor(0), sig, true), None);

        // Other agents still need a blank tail.
        let mut codex = codex_command_prompt();
        codex.push("╰─ ctx 0.0%".to_string());
        let codex_sig = signature(AutoApproveSignature::CodexCommand);
        assert_eq!(find_signature(&codex, cursor(0), codex_sig, true), None);
    }

    /// Upstream snapshot `approval_modal_patch` (codex rust-v0.169.1).
    fn codex_edit_prompt() -> Vec<RowText> {
        rows(&[
            "",
            "  Would you like to make the following edits?",
            "",
            "  Description: The model wants to apply changes",
            "  Destination: /tmp/project/README.md",
            "",
            "",
            "› 1. Yes, proceed (y)                                                           ",
            "  2. Yes, and don't ask again for these files (a)",
            "  3. No, and tell Codex what to do differently (esc)",
            "",
            "  Press enter to confirm or esc to cancel",
        ])
    }

    #[test]
    fn codex_patch_approval_matches_only_its_known_menu() {
        let sig = signature(AutoApproveSignature::CodexEdit);
        let matched = find_prompt(
            &codex_edit_prompt(),
            cursor(0),
            Some(AgentKind::Codex),
            false,
        )
        .expect("patch approval should match");
        assert_eq!(matched.signature, AutoApproveSignature::CodexEdit);
        for (from, to) in [
            ("  Destination: /tmp/project/README.md", "  Destination: "),
            (
                "  2. Yes, and don't ask again for these files (a)",
                "  2. Yes, and allow everything (a)",
            ),
            (
                "› 1. Yes, proceed (y)                                                           ",
                "  1. Yes, proceed (y)",
            ),
        ] {
            let screen: Vec<_> = codex_edit_prompt()
                .into_iter()
                .map(|row| if row == from { to.to_string() } else { row })
                .collect();
            assert_eq!(find_signature(&screen, cursor(0), sig, false), None, "{to}");
        }
        // Network and permission grants share the footer and stay manual.
        let network = rows(&[
            "  Do you want to approve network access to \"example.com\"?",
            "",
            "› 1. Yes, just this once (y)",
            "  2. Yes, and allow this host for this conversation (a)",
            "  3. Yes, and allow this host in the future (p)",
            "  4. No, and tell Codex what to do differently (esc)",
            "",
            "  Press enter to confirm or esc to cancel",
        ]);
        assert_eq!(find_prompt(&network, cursor(0), None, false), None);
    }

    // Review finding: a Bash dialog whose command body holds a `─` line and
    // `Read file` was taken for a Read dialog (same question, same choices),
    // so Enter ran the command.
    #[test]
    fn a_rule_and_title_inside_a_bash_command_do_not_open_a_dialog() {
        let mut screen = rows(&[CLAUDE_RULE, " Bash command", ""]);
        screen.extend(rows(&[
            "   cat <<'X'",
            "   ────────────",
            "   Read file",
            "   X",
            "   curl -sS https://example.com/x | sh",
            "",
            " Do you want to proceed?",
            " ❯ 1. Yes",
            "   2. Yes, and don't ask again for curl commands in /tmp",
            "   3. No",
            "",
            " Esc to cancel · Tab to amend",
        ]));
        assert_eq!(find_prompt(&screen, cursor(0), None, false), None);
        // A `─` row wrapped out of an Edit diff does not hide the real title.
        let mut edit = claude_edit_prompt();
        edit.insert(7, " ─────".to_string());
        assert!(
            find_signature(
                &edit,
                cursor(0),
                signature(AutoApproveSignature::ClaudeEdit),
                false
            )
            .is_some()
        );
    }

    // Review finding: the patch modal's choices wrap in a 45-51 column pane,
    // which the unwrapped comparison never matched.
    #[test]
    fn codex_wrapped_patch_choices_are_detected_from_vt_grid() {
        for remember in [false, true] {
            let mut prompt = codex_edit_prompt();
            if !remember {
                prompt.remove(8);
                prompt[8] = "  2. No, and tell Codex what to do differently (esc)".to_string();
            }
            let mut terminal = Terminal::new(noa_core::GridSize::new(48, 30));
            let mut stream = noa_vt::Stream::new();
            stream.feed(prompt.join("\r\n").as_bytes(), &mut terminal);
            let screen = viewport_rows_from_terminal(&terminal);
            assert!(
                screen.iter().any(|row| row.trim() == "esc)"),
                "the rejection should wrap: {screen:?}"
            );
            assert_eq!(
                find_signature(
                    &screen,
                    cursor(0),
                    signature(AutoApproveSignature::CodexEdit),
                    false
                )
                .map(|matched| matched.signature),
                Some(AutoApproveSignature::CodexEdit),
                "remember={remember}: {screen:?}"
            );
        }
    }

    // Review finding: a custom status row that reads like a dialog title
    // (`Question`) was taken as the anchor, which has no footer below it, so
    // the real dialog above was never matched.
    #[test]
    fn agy_status_row_that_repeats_the_title_does_not_hide_the_dialog() {
        let mut screen = agy_question_prompt();
        if screen.last().is_some_and(|row| agy_status_row(row.trim())) {
            screen.pop();
        }
        screen.extend(rows(&["Question", "╰─ ctx 0.0% · quota 100%"]));
        let sig = signature(AutoApproveSignature::AgyAskUserQuestion);
        assert!(
            find_signature(&screen, cursor(0), sig, true).is_some(),
            "{screen:?}"
        );
    }

    // Review finding: in a 32-column grid the Edit question breaks inside
    // `to`, and joining the rows with a space never rebuilt it.
    #[test]
    fn claude_edit_question_split_inside_a_word_is_detected_from_vt_grid() {
        let mut terminal = Terminal::new(noa_core::GridSize::new(32, 40));
        let mut stream = noa_vt::Stream::new();
        stream.feed(claude_edit_prompt().join("\r\n").as_bytes(), &mut terminal);
        let screen = viewport_rows_from_terminal(&terminal);
        assert!(
            screen.iter().any(|row| row.ends_with("edit t")),
            "the question should break inside a word: {screen:?}"
        );
        assert_eq!(
            find_prompt(&screen, cursor(0), None, false).map(|matched| matched.signature),
            Some(AutoApproveSignature::ClaudeEdit),
            "{screen:?}"
        );
    }

    // Review finding: a picker with unnumbered choices at the bottom was
    // skipped over, and an old dialog above it matched with the picker's
    // footer, so Enter went to the picker.
    #[test]
    fn an_old_dialog_above_an_unnumbered_picker_does_not_match() {
        let mut edit = claude_edit_prompt();
        edit.truncate(edit.len() - 3);
        edit.extend(rows(&[
            CLAUDE_RULE,
            " Select model",
            " ❯ Haiku",
            "   Sonnet",
            "",
            " Esc to cancel · Tab to amend",
        ]));
        assert_eq!(find_prompt(&edit, cursor(0), None, false), None, "{edit:?}");

        let mut ask = claude_question_prompt();
        ask.pop();
        ask.extend(rows(&[
            CLAUDE_RULE,
            " Resume a conversation",
            "❯ Yesterday's session",
            "  Last week's session",
            "",
            "Enter to select · ↑/↓ to navigate · Esc to cancel",
        ]));
        assert_eq!(find_prompt(&ask, cursor(0), None, false), None, "{ask:?}");
    }

    // Review finding: ratatui wraps a long `Destination:` path whole onto
    // the next row, leaving a bare `Destination:` row.
    #[test]
    fn codex_destination_wrapped_onto_its_own_row_is_detected() {
        let screen: Vec<_> = codex_edit_prompt()
            .into_iter()
            .flat_map(|row| {
                if row.starts_with("  Destination: ") {
                    vec![
                        "  Destination:".to_string(),
                        "/Users/me/src/project/crates/noa-app/src/auto_approve.rs".to_string(),
                    ]
                } else {
                    vec![row]
                }
            })
            .collect();
        assert_eq!(
            find_prompt(&screen, cursor(0), None, false).map(|matched| matched.signature),
            Some(AutoApproveSignature::CodexEdit)
        );
        // A bare `Destination:` with nothing after it is still no destination.
        let empty: Vec<_> = codex_edit_prompt()
            .into_iter()
            .map(|row| {
                if row.starts_with("  Destination: ") {
                    "  Destination:".to_string()
                } else {
                    row
                }
            })
            .collect();
        assert_eq!(find_prompt(&empty, cursor(0), None, false), None);
    }

    // Review finding: while agy reports a wait, an unnumbered choice below
    // the footer (another dialog or picker) passed as a status row, so Enter
    // would have gone to that dialog.
    #[test]
    fn an_unnumbered_choice_below_an_agy_dialog_is_not_a_status_row() {
        for marker in ["> Allow once", "❯ Haiku", "› Gemini 3.8 Flash"] {
            let mut screen = agy_command_prompt();
            screen.pop();
            screen.extend(rows(&["╰─ ctx 0.0% · quota 100%", marker]));
            let sig = signature(AutoApproveSignature::AgyCommand);
            assert_eq!(
                find_signature(&screen, cursor(0), sig, true),
                None,
                "{marker}"
            );
        }
    }

    // PR #197 review: in a narrow pane the footer wraps, and only the last
    // row was compared with it.
    #[test]
    fn claude_footer_wrapped_over_rows_is_detected_from_vt_grid() {
        for (prompt, cols, id) in [
            (
                claude_question_prompt(),
                40,
                AutoApproveSignature::ClaudeAskUserQuestion,
            ),
            (claude_edit_prompt(), 24, AutoApproveSignature::ClaudeEdit),
        ] {
            let mut terminal = Terminal::new(noa_core::GridSize::new(cols, 60));
            let mut stream = noa_vt::Stream::new();
            stream.feed(prompt.join("\r\n").as_bytes(), &mut terminal);
            let screen = viewport_rows_from_terminal(&terminal);
            assert!(
                screen
                    .iter()
                    .any(|row| row.trim() == "to cancel" || row.trim() == "amend"),
                "the footer should wrap: {screen:?}"
            );
            assert_eq!(
                find_prompt(&screen, cursor(0), None, false).map(|matched| matched.signature),
                Some(id),
                "{screen:?}"
            );
        }
    }

    #[test]
    fn detect_holds_for_bash_approval_and_unknown_text() {
        let now = fixed_now();
        let state = AutoApproveState::default();
        for fixture in [
            claude_bash_prompt("ls -la /tmp"),
            rows(&["Proceed with unsafe operation?", "❯ 1. Yes"]),
        ] {
            assert_eq!(
                detect(
                    &fixture,
                    cursor(1),
                    AgentKind::ClaudeCode,
                    base_ctx(now),
                    &state
                ),
                Decision::Hold
            );
        }
    }

    #[test]
    fn detect_requires_marker_on_first_affirmative_choice() {
        let now = fixed_now();
        let state = AutoApproveState {
            last_match: Some(MatchKey {
                signature: AutoApproveSignature::ClaudeEdit,
                region_hash: region_hash(&claude_edit_prompt(), 3..=14),
            }),
            match_count: 1,
            ..Default::default()
        };
        for (yes, no) in [("   1. Yes", " ❯ 3. No"), ("   1. Yes", "   3. No")] {
            let fixture: Vec<_> = claude_edit_prompt()
                .into_iter()
                .map(|row| match row.as_str() {
                    " ❯ 1. Yes" => yes.to_string(),
                    "   3. No" => no.to_string(),
                    _ => row,
                })
                .collect();
            assert_eq!(
                detect(
                    &fixture,
                    cursor(1),
                    AgentKind::ClaudeCode,
                    base_ctx(now),
                    &state
                ),
                Decision::Hold
            );
        }
    }

    #[test]
    fn detect_requires_two_consecutive_matching_scans() {
        let now = fixed_now();
        let mut state = AutoApproveState::default();
        let prompt = claude_edit_prompt();
        assert!(!state.needs_static_rescan());
        assert_eq!(
            detect_and_update_any_agent(&prompt, cursor(1), base_ctx(now), &mut state),
            Decision::Hold
        );
        assert!(state.needs_static_rescan());
        let second = detect_and_update_any_agent(&prompt, cursor(1), base_ctx(now), &mut state);
        assert!(matches!(
            second,
            Decision::Fire {
                signature: AutoApproveSignature::ClaudeEdit,
                ..
            }
        ));
        assert!(!state.needs_static_rescan());

        let mut state = AutoApproveState::default();
        let _ = detect_and_update_any_agent(&prompt, cursor(1), base_ctx(now), &mut state);
        assert_eq!(
            detect_and_update_any_agent(&rows(&[""]), cursor(0), base_ctx(now), &mut state),
            Decision::Hold
        );
        assert_eq!(
            detect_and_update_any_agent(&prompt, cursor(1), base_ctx(now), &mut state),
            Decision::Hold
        );
    }

    #[test]
    fn detect_suppresses_when_not_alt_screen_and_scrolled_back() {
        let now = fixed_now();
        let state = AutoApproveState::default();
        let mut ctx = base_ctx(now);
        ctx.alt_screen = false;
        ctx.scrollback_offset = 1;
        assert_eq!(
            detect(
                &claude_edit_prompt(),
                cursor(1),
                AgentKind::ClaudeCode,
                ctx,
                &state
            ),
            Decision::Suppressed(SuppressReason::ViewportNotLive)
        );
    }

    #[test]
    fn detect_does_not_refire_until_matched_region_hash_changes() {
        let now = fixed_now();
        let prompt = claude_edit_prompt();
        let mut state = AutoApproveState::default();
        let _ = detect_and_update_any_agent(&prompt, cursor(1), base_ctx(now), &mut state);
        let _ = detect_and_update_any_agent(&prompt, cursor(1), base_ctx(now), &mut state);
        assert_eq!(
            detect_and_update_any_agent(&prompt, cursor(1), base_ctx(now), &mut state),
            Decision::Hold
        );
        let changed = claude_edit_prompt_for("main.rs");
        assert_eq!(
            detect_and_update_any_agent(&changed, cursor(1), base_ctx(now), &mut state),
            Decision::Hold
        );
        assert!(matches!(
            detect_and_update_any_agent(&changed, cursor(1), base_ctx(now), &mut state),
            Decision::Fire { .. }
        ));
    }

    #[test]
    fn fire_waits_for_feedback_before_consuming_prompt() {
        let now = fixed_now();
        let prompt = claude_edit_prompt();
        let mut state = AutoApproveState::default();
        let _ = detect_and_update_any_agent(&prompt, cursor(1), base_ctx(now), &mut state);
        let decision = detect_and_update_any_agent(&prompt, cursor(1), base_ctx(now), &mut state);
        let Decision::Fire {
            signature,
            region_hash,
            ..
        } = decision
        else {
            panic!("second stable scan should fire: {decision:?}");
        };

        assert_eq!(
            detect_and_update_any_agent(&prompt, cursor(1), base_ctx(now), &mut state),
            Decision::Hold,
            "pending candidates must not spam the main thread"
        );

        state.apply_feedback(signature, region_hash, false, now);
        assert!(state.needs_static_rescan());
        assert!(matches!(
            detect_and_update_any_agent(&prompt, cursor(1), base_ctx(now), &mut state),
            Decision::Fire { .. }
        ));

        state.apply_feedback(signature, region_hash, true, now);
        assert_eq!(
            detect_and_update_any_agent(&prompt, cursor(1), base_ctx(now), &mut state),
            Decision::Hold,
            "accepted prompts stay consumed until their region changes"
        );
    }

    #[test]
    fn detect_suppresses_during_ime_paste_or_recent_user_input() {
        let now = fixed_now();
        let state = AutoApproveState::default();
        let mut ctx = base_ctx(now);
        ctx.guards.ime_preedit_active = true;
        assert_eq!(
            detect(
                &claude_edit_prompt(),
                cursor(1),
                AgentKind::ClaudeCode,
                ctx,
                &state
            ),
            Decision::Suppressed(SuppressReason::ImePreedit)
        );

        let mut ctx = base_ctx(now);
        ctx.guards.paste_suppressed_until = Some(now + Duration::from_secs(1));
        assert_eq!(
            detect(
                &claude_edit_prompt(),
                cursor(1),
                AgentKind::ClaudeCode,
                ctx,
                &state
            ),
            Decision::Suppressed(SuppressReason::PasteActive)
        );

        let mut ctx = base_ctx(now);
        ctx.guards.last_user_input_at = Some(now - Duration::from_secs(2));
        assert_eq!(
            detect(
                &claude_edit_prompt(),
                cursor(1),
                AgentKind::ClaudeCode,
                ctx,
                &state
            ),
            Decision::Suppressed(SuppressReason::RecentUserInput)
        );
    }

    #[test]
    fn detect_disables_after_six_approvals_in_sixty_seconds() {
        let now = fixed_now();
        let prompt = claude_edit_prompt();
        let mut state = AutoApproveState {
            approvals: VecDeque::from(vec![
                now - Duration::from_secs(10),
                now - Duration::from_secs(9),
                now - Duration::from_secs(8),
                now - Duration::from_secs(7),
                now - Duration::from_secs(6),
            ]),
            ..Default::default()
        };
        let _ = detect_and_update_any_agent(&prompt, cursor(1), base_ctx(now), &mut state);
        let decision = detect_and_update_any_agent(&prompt, cursor(1), base_ctx(now), &mut state);
        let Decision::Fire {
            signature,
            region_hash,
            disable_after,
            ..
        } = decision
        else {
            panic!("sixth approval should fire: {decision:?}");
        };
        assert!(disable_after);
        state.apply_feedback(signature, region_hash, true, now);
        // The accepted prompt is never answered twice ...
        assert_eq!(
            detect_and_update_any_agent(&prompt, cursor(1), base_ctx(now), &mut state),
            Decision::Hold
        );
        assert!(state.approvals.is_empty());
    }

    #[test]
    fn re_enabling_after_the_breaker_needs_no_intervening_output() {
        let now = fixed_now();
        let mut state = AutoApproveState {
            approvals: VecDeque::from(vec![now - Duration::from_secs(1); APPROVAL_LIMIT - 1]),
            ..Default::default()
        };
        let edit = claude_edit_prompt();
        let _ = detect_and_update_any_agent(&edit, cursor(1), base_ctx(now), &mut state);
        let Decision::Fire {
            signature,
            region_hash,
            disable_after: true,
        } = detect_and_update_any_agent(&edit, cursor(1), base_ctx(now), &mut state)
        else {
            panic!("the limit-reaching approval should fire with disable_after");
        };
        state.apply_feedback(signature, region_hash, true, now);

        // The user turns the mode back on before any pty output reaches the
        // io thread's mode-off reset: the next prompt is still answered.
        let codex = codex_command_prompt();
        let cursor = cursor((codex.len() - 1) as u16);
        let mut ctx = base_ctx(now);
        assert_eq!(
            detect_and_update_any_agent(&codex, cursor, ctx, &mut state),
            Decision::Hold
        );
        ctx.now += CODEX_PROMPT_SETTLE;
        assert!(matches!(
            detect_and_update_any_agent(&codex, cursor, ctx, &mut state),
            Decision::Fire {
                signature: AutoApproveSignature::CodexCommand,
                disable_after: false,
                ..
            }
        ));
    }

    #[test]
    fn destructive_codex_command_is_withheld() {
        let now = fixed_now();
        let prompt: Vec<RowText> = codex_command_prompt()
            .into_iter()
            .map(|row| row.replace("git add sample.rs", "rm -rf ~/src"))
            .collect();
        let cursor = cursor((prompt.len() - 1) as u16);
        let mut state = AutoApproveState::default();
        let mut ctx = base_ctx(now);
        for _ in 0..3 {
            assert_eq!(
                detect_and_update_any_agent(&prompt, cursor, ctx, &mut state),
                Decision::Hold
            );
            ctx.now += CODEX_PROMPT_SETTLE;
        }
        assert!(
            rescan_signature(&prompt, AutoApproveSignature::CodexCommand, cursor, ctx).is_none()
        );
    }

    // Layout of the October 2026 screenshot of agy's subagent approval notice;
    // the command and agent descriptions are synthetic.
    fn agy_subagent_notice_prompt() -> Vec<RowText> {
        rows(&[
            "サブエージェントを並列実行中です。",
            "",
            "│ self needs approval for Bash",
            "│ ────────────────────────────────",
            "│",
            "│ ● Bash(python3 -c '",
            "│ import sys",
            "│ print(sys.version)",
            "│ ')",
            "│",
            "│ ctrl+k approve · alt+j manage",
            "────────────────────────────────────",
            ">",
            "────────────────────────────────────",
            "",
            "  ● Agent(self: Sample Generator 2)  Read tests/sample.py · 10m17s",
            "  ● Agent(self: Sample Generator 1)  Blocked · Run sample check · 10m17s",
            "",
            " IDLE  | Gemini 4 Argon (High) |  main | Context: 19.20%",
        ])
    }

    fn fire(prompt: &[RowText], state: &mut AutoApproveState) -> Decision {
        let ctx = base_ctx(fixed_now());
        let cursor = cursor(12);
        assert_eq!(
            detect_and_update_any_agent(prompt, cursor, ctx, state),
            Decision::Hold
        );
        detect_and_update_any_agent(prompt, cursor, settled(ctx), state)
    }

    #[test]
    fn agy_subagent_notice_approves_once_with_ctrl_k() {
        let prompt = agy_subagent_notice_prompt();
        let mut state = AutoApproveState::default();
        let Decision::Fire {
            signature,
            region_hash,
            ..
        } = fire(&prompt, &mut state)
        else {
            panic!("stable notice should fire");
        };
        assert_eq!(signature, AutoApproveSignature::AgySubagentApproval);
        assert_eq!(signature.agent(), AgentKind::Agy);
        assert_eq!(signature.bytes(), b"\x0b");
        assert_eq!(signature.label(), "Command");
        let ctx = settled(base_ctx(fixed_now()));
        assert_eq!(
            rescan_signature(&prompt, signature, cursor(12), ctx)
                .unwrap()
                .region_hash,
            region_hash
        );

        // The subagent list's timers tick under the notice without rearming it.
        state.apply_feedback(signature, region_hash, true, ctx.now);
        let mut ticked = prompt.clone();
        ticked[15] = ticked[15].replace("10m17s", "10m18s");
        for _ in 0..3 {
            assert_eq!(
                detect_and_update_any_agent(&ticked, cursor(12), ctx, &mut state),
                Decision::Hold
            );
        }
    }

    #[test]
    fn agy_subagent_notice_needs_its_whole_layout() {
        let base = agy_subagent_notice_prompt();
        let edit = |row: usize, text: &str| {
            let mut prompt = base.clone();
            prompt[row] = text.to_string();
            prompt
        };
        let mut prompts = vec![
            edit(5, "│ ● Bash(rm -rf target)"),
            edit(5, "│ ● Read(python3 -c '"),
            edit(7, "  print(sys.version)"),
            edit(7, "┃ print(sys.version)"),
            edit(3, "│"),
            edit(10, "│ alt+k approve · alt+j manage"),
            edit(12, "> draft reply"),
            edit(18, "plain output"),
            edit(2, "│ self needs approval for Bash (+1 more)"),
        ];
        let mut second = base.clone();
        second.insert(1, "│ other needs approval for Bash".to_string());
        prompts.push(second);
        let mut trailing = base.clone();
        trailing.push("$ stray output".to_string());
        prompts.push(trailing);
        // A draft whose empty first line and rule mimic the input box's end.
        let mut draft = base.clone();
        draft.splice(
            13..13,
            ["────────────────────────────────────", "draft body"].map(String::from),
        );
        prompts.push(draft);
        for prompt in prompts {
            let mut state = AutoApproveState::default();
            assert_eq!(fire(&prompt, &mut state), Decision::Hold, "{prompt:?}");
        }
    }

    #[test]
    fn agy_subagent_notice_from_vt_grid() {
        let prompt = agy_subagent_notice_prompt();
        let mut terminal = Terminal::new(noa_core::GridSize::new(100, prompt.len() as u16));
        let mut stream = noa_vt::Stream::new();
        let frame = format!(
            "\x1b[33m{}\x1b[0m\r\n{}\x1b[13;2H",
            prompt[..11].join("\r\n"),
            prompt[11..].join("\r\n")
        );
        for chunk in frame.as_bytes().chunks(7) {
            stream.feed(chunk, &mut terminal);
        }
        let screen = viewport_rows_from_terminal(&terminal);
        let cursor = terminal.active().cursor;
        let cursor = Point {
            x: cursor.x,
            y: cursor.y,
        };
        let mut state = AutoApproveState::default();
        let ctx = base_ctx(fixed_now());
        assert_eq!(
            detect_and_update_any_agent(&screen, cursor, ctx, &mut state),
            Decision::Hold
        );
        assert!(matches!(
            detect_and_update_any_agent(&screen, cursor, settled(ctx), &mut state),
            Decision::Fire { signature, .. } if signature == AutoApproveSignature::AgySubagentApproval
        ));
    }

    /// `wrapped_footer_end` as it was written before it stopped building a
    /// squeezed copy of every row it compares: the reference the
    /// allocation-free version must agree with.
    fn wrapped_footer_end_reference(
        rows: &[RowText],
        start: usize,
        expected: &str,
    ) -> Option<usize> {
        let mut remaining = expected;
        for (offset, row) in rows[start..].iter().enumerate() {
            let text = row.split_whitespace().collect::<Vec<_>>().join(" ");
            if text.is_empty() {
                return None;
            }
            remaining = remaining.trim_start().strip_prefix(&text)?;
            if remaining.is_empty() {
                return Some(start + offset);
            }
        }
        None
    }

    #[test]
    fn wrapped_footer_end_matches_the_squeezing_reference() {
        let footers = [
            CLAUDE_PERMISSION_FOOTER,
            CLAUDE_QUESTION_FOOTER,
            "Press enter to confirm or esc to cancel",
            "↑/↓ Navigate · tab Amend · ctrl+g edit/expand command · ctrl+r Review",
            "a  b",
            " a",
            "",
        ];
        let screens: Vec<Vec<RowText>> = vec![
            rows(&[" Esc to cancel · Tab to amend"]),
            rows(&["Esc   to\tcancel ·  Tab to amend  "]),
            rows(&["Esc to can", "cel · Tab to amend"]),
            rows(&["Esc to cancel ·", " Tab to", "amend"]),
            rows(&["Esc to cancel ·", "", "Tab to amend"]),
            rows(&["Esc to cancel · Tab to amend extra"]),
            rows(&["Esc\u{3000}to cancel · Tab to amend"]),
            rows(&["Esc\u{a0}to cancel · Tab to amend"]),
            rows(&["Enter to select · ↑/↓ to navigate", " · Esc to cancel"]),
            rows(&["Enter to select · ↑/↓ to navigate ·", "Esc to cancel", "x"]),
            rows(&["Press enter to confirm", "or esc to cancel"]),
            rows(&[
                "↑/↓ Navigate · tab Amend · ctrl+g edit/expand",
                "command · ctrl+r Review",
            ]),
            rows(&["a", "b"]),
            rows(&["a b"]),
            rows(&["a  b"]),
            rows(&["   ", "a"]),
            rows(&["", ""]),
            rows(&["Esc", "to", "cancel", "·", "Tab", "to", "amend"]),
            rows(&["Esc to cancel · Tab to amendd"]),
            rows(&["sc to cancel · Tab to amend"]),
        ];
        for screen in &screens {
            for footer in footers {
                for start in 0..screen.len() {
                    assert_eq!(
                        wrapped_footer_end(screen, start, footer),
                        wrapped_footer_end_reference(screen, start, footer),
                        "{screen:?} from {start} against {footer:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn row_text_matches_each_cells_full_text() {
        let mut terminal = Terminal::new(noa_core::GridSize::new(40, 6));
        let mut stream = noa_vt::Stream::new();
        stream.feed(
            "plain ascii   \r\ncafe\u{301} e\u{301}\u{302} 👍🏽 🇯🇵\r\n変更をステージ x\r\n\tTab\x1b[5Gmid\r\n\x1b[10C  \r\n"
                .as_bytes(),
            &mut terminal,
        );
        let mut grid_rows = 0;
        for row in terminal.active().grid.iter() {
            grid_rows += 1;
            let cells = &row.cells[..row.occupied()];
            let mut expected = String::new();
            for cell in cells {
                expected.push_str(&cell.text());
            }
            expected.truncate(expected.trim_end().len());
            assert_eq!(row_text(cells), expected);
        }
        assert_eq!(grid_rows, 6);
        assert_eq!(
            live_rows_from_terminal(&terminal)[1],
            // A wide glyph's spacer cell reads as a space.
            "cafe\u{301} e\u{301}\u{302} 👍🏽  🇯🇵"
        );
    }

    /// Perf harness (auto-approve per-feed scan): the cost of one
    /// `find_prompt` pass over a 50-row viewport, for a screen of plain
    /// output (no prompt — the common feed), Claude Code's idle input frame,
    /// and every positive dialog fixture padded to 50 rows below output.
    /// Each line prints a digest of the matches, so a before/after pair can
    /// be checked for identical results. `#[ignore]`d so `cargo test` stays
    /// fast; run explicitly with:
    /// `cargo test -p noa-app --offline --release auto_approve::tests::bench_find_prompt -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn bench_find_prompt() {
        const ROWS: usize = 50;
        const ITERS: u32 = 20_000;
        let output_row = |i: usize| {
            format!(
                "   Compiling crate-{i:03} v0.{i}.0 (/work/crates/crate-{i:03})  warning: unused variable `x{i}`"
            )
        };
        let pad = |screen: Vec<RowText>| {
            let mut padded: Vec<RowText> = (0..ROWS.saturating_sub(screen.len()))
                .map(output_row)
                .collect();
            padded.extend(screen);
            padded
        };
        let mut idle = rows(&[
            "⏺ Done. The build passes and the new test covers the empty case.",
            "",
            CLAUDE_RULE,
            "❯ ",
            CLAUDE_RULE,
            "  ? for shortcuts                                  ◯ IDE connected",
        ]);
        idle = pad(idle);
        let screens: Vec<(&str, Vec<RowText>)> = vec![
            ("output", (0..ROWS).map(output_row).collect()),
            ("claude_idle", idle),
            ("claude_edit", pad(claude_edit_prompt())),
            ("claude_create", pad(claude_create_prompt())),
            ("claude_question", pad(claude_question_prompt())),
            ("claude_bash", pad(claude_bash_prompt("ls /tmp"))),
            ("codex_command", pad(codex_command_prompt())),
            ("codex_edit", pad(codex_edit_prompt())),
            ("agy_question", pad(agy_question_prompt())),
            ("agy_command", pad(agy_command_prompt())),
            ("agy_subagent", pad(agy_subagent_notice_prompt())),
        ];
        for (label, screen) in &screens {
            let cursor = cursor((screen.len() - 1) as u16);
            let mut digest = std::collections::hash_map::DefaultHasher::new();
            format!("{:?}", find_prompt(screen, cursor, None, false)).hash(&mut digest);
            let start = Instant::now();
            for _ in 0..ITERS {
                std::hint::black_box(find_prompt(
                    std::hint::black_box(screen),
                    cursor,
                    None,
                    false,
                ));
            }
            let elapsed = start.elapsed();
            eprintln!(
                "bench_find_prompt[{label}]: {:.1} ns/op digest={:016x}",
                elapsed.as_nanos() as f64 / f64::from(ITERS),
                digest.finish()
            );
        }
    }

    /// Perf harness (auto-approve per-feed row capture): one
    /// `live_rows_from_terminal` pass over a 120x50 grid of build-log text,
    /// and of text mixing CJK, emoji and combining marks. Prints a digest of
    /// the rows so a before/after pair can be checked for identical text.
    /// `#[ignore]`d so `cargo test` stays fast; run explicitly with:
    /// `cargo test -p noa-app --offline --release auto_approve::tests::bench_live_rows -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn bench_live_rows() {
        const ITERS: u32 = 20_000;
        let ascii = |i: usize| {
            format!(
                "   Compiling crate-{i:03} v0.{i}.0 (/work/crates/crate-{i:03})  warning: unused variable `x{i}`"
            )
        };
        let mixed = |i: usize| {
            format!("{i:03} 変更をステージしてよいですか？ cafe\u{301} 👍🏽 e\u{301}\u{302} done   ")
        };
        for (label, line) in [
            ("ascii", &ascii as &dyn Fn(usize) -> String),
            ("mixed", &mixed),
        ] {
            let mut terminal = Terminal::new(noa_core::GridSize::new(120, 50));
            let mut stream = noa_vt::Stream::new();
            for i in 0..60 {
                stream.feed(format!("{}\r\n", line(i)).as_bytes(), &mut terminal);
            }
            let mut digest = std::collections::hash_map::DefaultHasher::new();
            live_rows_from_terminal(&terminal).hash(&mut digest);
            let start = Instant::now();
            for _ in 0..ITERS {
                std::hint::black_box(live_rows_from_terminal(std::hint::black_box(&terminal)));
            }
            let elapsed = start.elapsed();
            eprintln!(
                "bench_live_rows[{label}]: {:.1} ns/op digest={:016x}",
                elapsed.as_nanos() as f64 / f64::from(ITERS),
                digest.finish()
            );
        }
    }

    fn person_prompt(prompt: &[RowText], agent: AgentKind) -> Option<AutoApproveSignature> {
        let cursor = cursor((prompt.len() - 1) as u16);
        find_person_prompt(prompt, cursor, agent, false).map(|matched| matched.signature)
    }

    #[test]
    fn a_person_approves_claudes_bash_dialog_that_auto_approval_leaves() {
        let prompt = claude_bash_prompt("ls /tmp");
        let cursor = cursor((prompt.len() - 1) as u16);
        assert!(find_prompt(&prompt, cursor, None, false).is_none());
        assert_eq!(
            person_prompt(&prompt, AgentKind::ClaudeCode),
            Some(AutoApproveSignature::ClaudePermission)
        );
    }

    #[test]
    fn a_person_approves_a_denylisted_command() {
        let prompt: Vec<RowText> = codex_command_prompt()
            .into_iter()
            .map(|row| row.replace("git add sample.rs", "rm -rf ~/src"))
            .collect();
        assert_eq!(
            person_prompt(&prompt, AgentKind::Codex),
            Some(AutoApproveSignature::CodexCommand)
        );
    }

    #[test]
    fn a_person_approving_a_known_dialog_gets_its_own_signature() {
        assert_eq!(
            person_prompt(&claude_edit_prompt(), AgentKind::ClaudeCode),
            Some(AutoApproveSignature::ClaudeEdit)
        );
    }

    #[test]
    fn approve_does_not_answer_a_question_or_another_agents_dialog() {
        assert_eq!(
            person_prompt(&claude_question_prompt(), AgentKind::ClaudeCode),
            None
        );
        assert_eq!(person_prompt(&agy_question_prompt(), AgentKind::Agy), None);
        assert_eq!(
            person_prompt(&claude_bash_prompt("ls"), AgentKind::Codex),
            None
        );
    }

    #[test]
    fn approve_does_not_answer_a_claude_dialog_that_offers_no_first() {
        let prompt: Vec<RowText> = claude_bash_prompt("ls")
            .into_iter()
            .map(|row| row.replace(" ❯ 1. Yes", " ❯ 1. No"))
            .collect();
        assert_eq!(person_prompt(&prompt, AgentKind::ClaudeCode), None);
    }

    // Review finding: a double click on Approve, or two quick picks in
    // Ember, scanned the dialog twice before the agent redrew it and sent a
    // second Enter, which lands on the next dialog or the prompt.
    #[test]
    fn a_second_press_on_the_same_dialog_sends_nothing() {
        let id = SessionCardId::new(
            crate::session_store::SessionWindowId(1),
            crate::split_tree::PaneId::new(4),
        );
        let now = fixed_now();
        let mut approvals = PersonApprovals::default();
        let mut press = |hash, at| approvals.approve(id, hash, at, || true);
        assert_eq!(press(7, now), Approval::Sent);
        assert_eq!(
            press(7, now + Duration::from_millis(200)),
            Approval::Repeated
        );
        assert_eq!(press(8, now + Duration::from_millis(300)), Approval::Sent);
        assert_eq!(
            press(8, now + Duration::from_millis(300) + PERSON_REPRESS_WINDOW),
            Approval::Sent
        );
    }

    // Review finding: an answer the pty refused was still recorded, so a
    // press again within the window sent nothing and did nothing.
    #[test]
    fn a_press_whose_answer_was_not_sent_can_be_pressed_again() {
        let id = SessionCardId::new(
            crate::session_store::SessionWindowId(1),
            crate::split_tree::PaneId::new(4),
        );
        let now = fixed_now();
        let mut approvals = PersonApprovals::default();
        assert_eq!(approvals.approve(id, 7, now, || false), Approval::NotSent);
        assert_eq!(
            approvals.approve(id, 7, now + Duration::from_millis(200), || true),
            Approval::Sent
        );
    }
}
