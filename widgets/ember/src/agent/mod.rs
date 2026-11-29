//! [`NoaAgentBackend`]: every response comes from an agent CLI (claude,
//! codex or agy) running in a Noa pane (D1).
//!
//! For each run the backend writes `runs/<id>/brief.json` (service-owned),
//! puts the run on a pane of Ember's read board (T0: the scope's long-lived
//! pane, restarted when the context generation changes; T1: a disposable
//! float), pastes one line naming the brief, and takes the result from a
//! reply file in the agent's own writable area (`work/t0/<scope>/`,
//! `work/t1/<run>/` or `work/t2/<run>/`), checked against the turn's nonce
//! (D6, D7). The run is only a success once its turn has ended and the
//! project is unchanged (`guard`). The service's lanes share one control
//! connection.
//!
//! A T2 (change) run works in the detached worktree the service made for it
//! (`worktree`, D9), on a float on the change board, whose auto approval is
//! on (D6). The user's checkout is guarded like a read-only turn's: only
//! the worktree may change. A turn whose end is never confirmed is reported
//! as such ([`TurnOutcome::may_still_run`]), and the backend keeps watching
//! for its pane to go ([`Backend::gone`]).

pub mod change_preview;
pub mod guard;
pub mod installed;
pub mod ipc;
pub mod kind;
pub mod pane;
pub mod plan;
pub mod reply;
pub mod worktree;

#[cfg(test)]
mod tests;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::backend::{
    Backend, BackendError, ChangeTarget, Completion, CompletionRequest, TurnOutcome,
};
use crate::model::{AgentKind, NoaStatus, Readiness, Scope, valid_id};
use crate::store;
use ipc::{Connect, IpcConnect, Noa, NoaError, PaneSpec, PaneView};
use pane::{BoardKind, Millis, RunPane, Shared, T0Pane};
use plan::Tier;

/// How long a lane sleeps between steps, with the shared lock released.
const POLL: Duration = Duration::from_millis(150);
/// Pause between the pasted line and the Enter that submits it, so a TUI
/// that debounces paste sees two events (`noa +ctl send`'s `SUBMIT_DELAY`).
const SUBMIT_DELAY: Duration = Duration::from_millis(150);
/// A fresh pane is ready once its agent reports that it waits for input,
/// or its screen shows an input line and stays the same this long.
const QUIET_FOR: Millis = 1_500;
/// A pane that is not ready this long (and not held on a prompt) gets no
/// brief: the run fails, since nothing was sent. Agents start through the
/// login shell, so this is longer than Discussion's 30 s.
const READY_LIMIT: Millis = 60_000;
/// A reply file is taken in once it parses and has stayed the same this
/// long, even without the agent's idle report (Discussion's settle time).
const REPLY_STABLE_FOR: Millis = 600;
/// A reply file that does not parse is a failure once it has stayed the
/// same this long (or the agent reported idle after writing it).
const INVALID_STABLE_FOR: Millis = 5_000;
/// Panes started for one run before it fails: an agent that exits at once
/// would otherwise be respawned forever.
const MAX_SPAWNS: u8 = 2;
/// After Ctrl-C, a T1 pane is closed once this has passed.
const CANCEL_GRACE: Millis = 3_000;
/// A stop that no pane state confirms within this is uncertain.
const CANCEL_LIMIT: Millis = 30_000;
/// After a valid reply, the agent must report the end of its turn within
/// this; until then the run is neither completed nor its pane reused.
const END_LIMIT: Millis = 120_000;
/// A link that stays down this long while a submitted run waits for its
/// reply makes the run uncertain (D11).
const LINK_GRACE: Millis = 30_000;
/// A pane held on a dialog this long sends its run to 要確認; a shorter
/// hold may be a report in passing.
const HELD_GRACE: Millis = 2_000;
/// Claude Code's folder trust prompt, as Noa reports it, and the choice
/// that trusts the folder. Answered only for a fresh claude pane whose
/// foreground agent is claude in the directory Ember started it in, and
/// only where that directory is Ember's own: its store (personal scope) or
/// the worktree it made for this T2 run. Never in a user's checkout or for
/// another agent (D8, review #14).
const CLAUDE_TRUST_DETAIL: &str = "trust this folder";
const CLAUDE_TRUST_YES: &str = "Yes, I trust this folder";
const TRUST_KEYS_MAX: u8 = 4;
const TRUST_KEY_SHOWS_IN: Millis = 2_000;

/// Time as the backend sees it; tests drive a fake one.
pub trait Clock: Send + Sync {
    fn now(&self) -> Millis;
    fn sleep(&self, duration: Duration);
}

pub struct SystemClock(Instant);

impl Default for SystemClock {
    fn default() -> Self {
        Self(Instant::now())
    }
}

impl Clock for SystemClock {
    fn now(&self) -> Millis {
        self.0.elapsed().as_millis() as Millis
    }

    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

type Probe = Arc<dyn Fn() -> Readiness + Send + Sync>;

pub struct NoaAgentBackend<C: Connect, K: Clock = SystemClock> {
    /// Ember's store; briefs and replies live under `runs/`.
    root: PathBuf,
    shared: Mutex<Shared<C>>,
    clock: K,
    readiness: Arc<Mutex<Readiness>>,
    probe: Probe,
    probing: Arc<AtomicBool>,
    /// Runs whose turn ended with the agent maybe still running
    /// ([`TurnOutcome::may_still_run`]), for [`Backend::gone`].
    left_open: Mutex<HashSet<String>>,
    /// The last [`Backend::focusable`] answer, for when a turn holds the
    /// connection.
    focusable: Mutex<Vec<String>>,
}

/// Why a run's pane cannot be brought forward.
const PANE_NOT_OPEN: &str = "この依頼のペインはもう開いていないか、Noa の再起動で別のペインになりました。前面には出していません";

impl NoaAgentBackend<IpcConnect, SystemClock> {
    /// The backend for Ember's store at `root`, which must not be a
    /// temporary directory (see [`check_data_dir`]).
    pub fn new(root: PathBuf) -> Result<Self, String> {
        check_data_dir(&root)?;
        Ok(Self::with(
            root,
            IpcConnect,
            SystemClock::default(),
            Arc::new(probe),
        ))
    }
}

/// Briefs and replies live under the store, never under `/tmp` or
/// `$TMPDIR`: codex's workspace-write sandbox would make those writable
/// anyway, and other users or cleaners reach them.
pub fn check_data_dir(root: &std::path::Path) -> Result<(), String> {
    // A root not made yet (the first start) resolves through its nearest
    // existing ancestor, so `/var/…` still compares as `/private/var/…`.
    let resolve = |p: &std::path::Path| {
        p.ancestors()
            .find_map(|a| {
                let rest = p.strip_prefix(a).ok()?;
                Some(a.canonicalize().ok()?.join(rest))
            })
            .unwrap_or_else(|| p.to_path_buf())
    };
    let root = resolve(root);
    // `/private/tmp` is macOS's `/tmp`; refused everywhere, so the rule does
    // not depend on whether `/tmp` is a link (review #18).
    let mut temporary = vec![
        resolve(std::path::Path::new("/tmp")),
        PathBuf::from("/tmp"),
        PathBuf::from("/private/tmp"),
    ];
    temporary.extend(std::env::var_os("TMPDIR").map(|t| resolve(std::path::Path::new(&t))));
    if temporary.iter().any(|t| root.starts_with(t)) {
        return Err(format!(
            "エンバーの保存先 {} が一時ディレクトリの中にあります。依頼ファイルは一時ディレクトリに置けません",
            root.display()
        ));
    }
    Ok(())
}

/// The readiness check (D10): the control server, then the installed agents
/// as the login shell sees them.
fn probe() -> Readiness {
    let (noa, detail) = match IpcConnect::probe() {
        Ok(()) => (NoaStatus::Ready, None),
        Err(err) => (err.status, Some(err.detail)),
    };
    let agents = match installed::detect() {
        installed::Installed::Found(kinds) => Some(kinds),
        installed::Installed::Unknown(_) => None,
    };
    Readiness {
        noa,
        detail,
        agents,
    }
}

impl<C: Connect, K: Clock> NoaAgentBackend<C, K> {
    pub fn with(root: PathBuf, connect: C, clock: K, probe: Probe) -> Self {
        Self {
            shared: Mutex::new(Shared::new(connect, root.clone())),
            root,
            clock,
            readiness: Arc::new(Mutex::new(Readiness::default())),
            probe,
            probing: Arc::new(AtomicBool::new(false)),
            left_open: Mutex::new(HashSet::new()),
            focusable: Mutex::new(Vec::new()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Shared<C>> {
        self.shared.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn runs(&self) -> PathBuf {
        self.root.join("runs")
    }

    /// The only directory the run's agent may write (review #1): per scope
    /// for a T0 pane, which outlives its runs, and per run for T1. Neither
    /// holds briefs, the store or another scope's replies.
    fn area(&self, request: &CompletionRequest) -> PathBuf {
        let work = self.root.join("work");
        match request.plan.tier {
            Tier::Converse => {
                let key = store::digest(pane::scope_key(&request.scope).as_bytes());
                work.join("t0").join(&key[..16])
            }
            Tier::Produce => work.join("t1").join(&request.run_id),
            Tier::Change => work.join("t2").join(&request.run_id),
        }
    }

    /// A T2 run's worktree, which the service made and verified: the
    /// agent's directory must be inside it, exist, and be already resolved
    /// ([`worktree::scope_dir`]), so no link under the worktree takes the
    /// agent (or `NOA_EMBER_WORKTREE`, codex's `-C`) outside it (D9).
    fn change_target<'r>(
        request: &'r CompletionRequest,
        project: Option<&Path>,
    ) -> Result<&'r ChangeTarget, BackendError> {
        let inside = |target: &ChangeTarget| {
            target
                .cwd
                .strip_prefix(&target.worktree)
                .ok()
                .and_then(Path::to_str)
                .and_then(|subdir| worktree::scope_dir(&target.worktree, subdir).ok())
                .is_some_and(|resolved| resolved == target.cwd)
        };
        match (&request.worktree, project) {
            (Some(target), Some(_)) if inside(target) => Ok(target),
            _ => Err(BackendError::Failed(
                "変更の依頼の作業用 worktree がないため、開始していません".into(),
            )),
        }
    }

    /// What a turn that was sent ends as once the project is compared
    /// (reviews #2, #3, #7): any change, or anything that could not be
    /// compared, is 要確認 whatever the turn's own outcome.
    fn guarded(
        result: Result<Completion, BackendError>,
        before: Option<&guard::Snapshot>,
        pane: Option<u64>,
        tier: Tier,
    ) -> Result<Completion, BackendError> {
        let Some(before) = before else {
            return result;
        };
        let outcome = match &result {
            Ok(_) => String::new(),
            Err(BackendError::Canceled) => "（依頼は停止済み）".into(),
            Err(BackendError::Failed(e) | BackendError::Uncertain(e)) => {
                format!("（元の結果: {e}）")
            }
        };
        match before.diff() {
            Ok(diff) if diff.clean() => result,
            Ok(diff) => Err(BackendError::Failed(format!(
                "{}{outcome}",
                if tier == Tier::Change {
                    diff.change_message(pane)
                } else {
                    diff.message(pane)
                }
            ))),
            Err(why) => Err(BackendError::Failed(format!(
                "要確認: 実行後のプロジェクトの状態を確認できません（{why}）。返答は保存していません{outcome}"
            ))),
        }
    }
}

impl<C, K> NoaAgentBackend<C, K>
where
    C: Connect + Send,
    C::Conn: Send,
    K: Clock,
{
    /// One turn: the brief, the pane, the reply, and the guard over the
    /// project. `target` is a T2 run's worktree, already made.
    fn run_turn(
        &self,
        request: &CompletionRequest,
        canceled: &AtomicBool,
        project: Option<&Path>,
        target: Option<&ChangeTarget>,
    ) -> TurnOutcome {
        let (mut turn, before) = match self.start_turn(request, project, target) {
            Ok(started) => started,
            Err(error) => return Err(error).into(),
        };
        let result = loop {
            let outcome = {
                let mut shared = self.lock();
                turn.step(&mut shared, &self.clock, &self.readiness, canceled)
            };
            match outcome {
                Some(result) => break result,
                None => self.clock.sleep(POLL),
            }
        };
        let may_still_run = turn.sent && !turn.ended;
        if may_still_run {
            self.left_open
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(request.run_id.clone());
        }
        let result = if turn.sent {
            Self::guarded(result, before.as_ref(), turn.pane, request.plan.tier)
        } else {
            result
        };
        TurnOutcome {
            result,
            may_still_run,
        }
    }

    /// Everything before the pane: the brief on disk, the project's state
    /// recorded, and the turn ready to step.
    fn start_turn<'r>(
        &self,
        request: &'r CompletionRequest,
        project: Option<&Path>,
        target: Option<&ChangeTarget>,
    ) -> Result<(Turn<'r>, Option<guard::Snapshot>), BackendError> {
        let tier = request.plan.tier;
        let area = self.area(request);
        let launch = plan::launch(
            &request.plan,
            &area,
            project,
            target.map(|t| t.cwd.as_path()),
        )
        .map_err(BackendError::Failed)?;
        let run_dir = self.runs().join(&request.run_id);
        store::private_directory(&run_dir).map_err(BackendError::Failed)?;
        store::private_directory(&area).map_err(BackendError::Failed)?;
        let nonce = reply::nonce().map_err(BackendError::Failed)?;
        let reply_path = area.join(format!("reply-{}.json", request.run_id));
        match std::fs::remove_file(&reply_path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(BackendError::Failed(format!(
                    "以前の返答ファイルを片付けられません: {e}"
                )));
            }
        }
        // The project's state before the turn: a turn that changed it (for
        // T2: the user's checkout, outside the worktree) is never a success,
        // and one that cannot be compared in full is not sent at all.
        let before = match project {
            Some(root) => {
                let snapshot = guard::Snapshot::take(root).map_err(BackendError::Failed)?;
                if !snapshot.incomplete.is_empty() {
                    let what = if tier == Tier::Change {
                        "変更の依頼"
                    } else {
                        "読み取り専用の依頼"
                    };
                    return Err(BackendError::Failed(format!(
                        "要確認: このプロジェクトは変更を完全には検査できないため、{what}を送っていません（{}）",
                        snapshot.incomplete.join("、")
                    )));
                }
                Some(snapshot)
            }
            None => None,
        };
        let brief_path = run_dir.join(reply::BRIEF_FILE);
        let extra = reply::BriefFor {
            // D5: a conversation may delegate a change only in a project
            // with a Git repository; the service checks again.
            delegable: tier == Tier::Converse && before.as_ref().is_some_and(|b| b.is_git()),
            target,
        };
        let brief =
            reply::brief(request, &reply_path, &nonce, extra).map_err(BackendError::Failed)?;
        store::atomic_write(&brief_path, &brief).map_err(BackendError::Failed)?;
        // Claude's folder trust is answered only in Ember's own directories:
        // the store (personal scope) or this run's worktree.
        let auto_trust = request.plan.agent == AgentKind::Claude
            && (matches!(request.scope, Scope::Global) || tier == Tier::Change);
        let spec = PaneSpec {
            argv: launch.argv,
            cwd: launch.cwd,
            env: launch.env,
            label: pane::label(&request.scope, request.kind),
        };
        let turn = Turn::new(
            request,
            spec,
            Sent {
                line: reply::prompt_line(&brief_path, &reply_path),
                reply_path,
                nonce,
            },
            self.root.join("work"),
            auto_trust,
            self.clock.now(),
        );
        Ok((turn, before))
    }
}

impl<C, K> Backend for NoaAgentBackend<C, K>
where
    C: Connect + Send,
    C::Conn: Send,
    K: Clock,
{
    fn complete(&self, request: &CompletionRequest, canceled: &AtomicBool) -> TurnOutcome {
        if canceled.load(Ordering::Acquire) {
            return Err(BackendError::Canceled).into();
        }
        if !valid_id(&request.run_id) {
            return Err(BackendError::Failed("依頼の識別子が不正です".into())).into();
        }
        let project = match &request.scope {
            Scope::Project { root } => Some(PathBuf::from(root)),
            Scope::Global => None,
        };
        let target = match request.plan.tier {
            Tier::Change => match Self::change_target(request, project.as_deref()) {
                Ok(target) => Some(target),
                Err(error) => return Err(error).into(),
            },
            Tier::Converse | Tier::Produce => None,
        };
        self.run_turn(request, canceled, project.as_deref(), target)
    }

    fn gone(&self, runs: &[String]) -> Vec<String> {
        // A turn holding the connection is never waited for.
        let Ok(mut shared) = self.shared.try_lock() else {
            return Vec::new();
        };
        // A held run is often one whose link stayed down, and then no turn
        // may come to bring it back: the link is retried here, with the
        // same backoff, so its closed pane is still seen once Noa is back.
        if !shared.sync(self.clock.now(), &self.readiness) {
            return Vec::new();
        }
        let left = self.left_open.lock().unwrap_or_else(|e| e.into_inner());
        // `shared.runs` keeps a run's pane while Noa lists it; once a left
        // open pane closes, or its Noa is gone, it is forgotten.
        runs.iter()
            .filter(|run| left.contains(*run) && !shared.runs.contains_key(*run))
            .cloned()
            .collect()
    }

    fn focus(&self, run_id: &str) -> Result<(), String> {
        let now = self.clock.now();
        let mut shared = self.lock();
        if !shared.runs.contains_key(run_id) {
            return Err(PANE_NOT_OPEN.into());
        }
        if !shared.sync(now, &self.readiness) {
            return Err(format!(
                "Noa に接続できないため、ペインを前面に出せません（{}）",
                shared.link_detail
            ));
        }
        let pane = shared.run_pane(run_id).ok_or(PANE_NOT_OPEN)?;
        shared
            .call(now, |c| c.focus_pane(pane))
            .map_err(|e| format!("ペイン {pane} を前面に出せません: {e}"))
    }

    fn focusable(&self) -> Vec<String> {
        let mut cache = self.focusable.lock().unwrap_or_else(|e| e.into_inner());
        // A turn holding the connection is never waited for. A link that is
        // down is retried (with its backoff), as in [`Backend::gone`], but
        // only for a run's pane: an idle view never connects.
        if let Ok(mut shared) = self.shared.try_lock() {
            if !shared.runs.is_empty() {
                shared.sync(self.clock.now(), &self.readiness);
            }
            *cache = shared.focusable();
        }
        cache.clone()
    }

    fn readiness(&self) -> Readiness {
        self.readiness
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn refresh(&self) {
        if self.probing.swap(true, Ordering::AcqRel) {
            return;
        }
        let probe = self.probe.clone();
        let readiness = self.readiness.clone();
        let probing = self.probing.clone();
        let started = std::thread::Builder::new()
            .name("ember-readiness".into())
            .spawn(move || {
                let fresh = probe();
                *readiness.lock().unwrap_or_else(|e| e.into_inner()) = fresh;
                probing.store(false, Ordering::Release);
            });
        if started.is_err() {
            self.probing.store(false, Ordering::Release);
        }
    }

    fn shutdown(&self) {
        let now = self.clock.now();
        let mut shared = self.lock();
        if shared.up() {
            shared.close_t0(now);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Find or start the pane.
    Acquire,
    /// Wait until the pane takes the line, then paste and submit it.
    Prepare,
    /// The line is submitted: wait for the reply and the end of the turn
    /// (or a stop).
    Wait,
}

type Outcome = Option<Result<Completion, BackendError>>;

/// What one turn sends and where its answer comes back.
struct Sent {
    /// The pasted line naming the brief.
    line: String,
    reply_path: PathBuf,
    nonce: String,
}

/// One run's way through its pane.
struct Turn<'a> {
    request: &'a CompletionRequest,
    spec: PaneSpec,
    line: String,
    reply_path: PathBuf,
    nonce: String,
    board_cwd: PathBuf,
    auto_trust: bool,
    started: Millis,
    phase: Phase,
    pane: Option<u64>,
    /// The connection epoch the pane was taken under, and its surface once
    /// seen: a pane of another Noa instance, or another pane under the same
    /// number, is never typed into (review #5).
    epoch: u64,
    surface: Option<String>,
    spawns: u8,
    ready: bool,
    /// When a pane that does not become ready is given up; not moved by a
    /// busy pane (review #11).
    prepare_deadline: Millis,
    quiet: Option<(String, Millis)>,
    trust_keys: u8,
    trust_screen: Option<(String, Millis)>,
    /// A paste was attempted: from here on the project is compared at the
    /// end, whatever the outcome (review #2).
    sent: bool,
    /// The agent's turn is known to have ended (an idle report after the
    /// submit, a confirmed stop, or the pane gone). Until then a T0 pane is
    /// not reused.
    ended: bool,
    submitted_at: Millis,
    seq_at_submit: u64,
    /// A valid reply, waiting for the end of the turn.
    reply: Option<(reply::Reply, Millis)>,
    /// Since when the pane has been held on a dialog.
    held_since: Option<Millis>,
    /// The pane was started for this run. On a reused T0 pane, `error` is
    /// an earlier failed turn, not a sign-in.
    fresh: bool,
    reply_seen: Option<(Vec<u8>, Millis)>,
    /// When the stop was first seen, and when Ctrl-C went in.
    cancel_at: Option<Millis>,
    ctrl_c_at: Option<Millis>,
    seq_at_cancel: u64,
}

impl<'a> Turn<'a> {
    fn new(
        request: &'a CompletionRequest,
        spec: PaneSpec,
        sent: Sent,
        board_cwd: PathBuf,
        auto_trust: bool,
        started: Millis,
    ) -> Self {
        Self {
            request,
            spec,
            line: sent.line,
            reply_path: sent.reply_path,
            nonce: sent.nonce,
            board_cwd,
            auto_trust,
            started,
            phase: Phase::Acquire,
            pane: None,
            epoch: 0,
            surface: None,
            spawns: 0,
            ready: false,
            prepare_deadline: 0,
            quiet: None,
            trust_keys: 0,
            trust_screen: None,
            sent: false,
            ended: false,
            submitted_at: 0,
            seq_at_submit: 0,
            reply: None,
            held_since: None,
            fresh: false,
            reply_seen: None,
            cancel_at: None,
            ctrl_c_at: None,
            seq_at_cancel: 0,
        }
    }

    fn tier(&self) -> Tier {
        self.request.plan.tier
    }

    /// T1 and T2 panes belong to their run and close with it; a T0 pane
    /// stays.
    fn owned(&self) -> bool {
        self.tier() != Tier::Converse
    }

    /// T2 floats go on the change board (auto approval on), the others on
    /// the read board (D6).
    fn board(&self) -> BoardKind {
        if self.tier() == Tier::Change {
            BoardKind::Change
        } else {
            BoardKind::Read
        }
    }

    /// Records the pane this run took, so its 要確認 card can bring it
    /// forward while it is still that pane.
    fn took<C: Connect>(&mut self, shared: &mut Shared<C>, pane: u64) {
        self.pane = Some(pane);
        self.epoch = shared.epoch;
        shared.runs.insert(
            self.request.run_id.clone(),
            RunPane {
                pane,
                epoch: shared.epoch,
                surface: self.surface.clone(),
            },
        );
    }

    fn step<C: Connect>(
        &mut self,
        shared: &mut Shared<C>,
        clock: &impl Clock,
        readiness: &Mutex<Readiness>,
        canceled: &AtomicBool,
    ) -> Outcome {
        let now = clock.now();
        let up = shared.sync(now, readiness);
        let canceled = canceled.load(Ordering::Acquire);
        let outcome = match self.phase {
            Phase::Acquire => self.acquire(shared, now, up, canceled),
            Phase::Prepare => self.prepare(shared, clock, now, up, canceled),
            Phase::Wait => self.wait(shared, now, up, canceled),
        };
        // A T0 pane whose sent turn is not known to have ended may still be
        // working, or hold a half-typed line: it is retired, left open for
        // the user, never handed the next message.
        if outcome.is_some()
            && self.sent
            && !self.ended
            && let Some(pane) = self.pane
        {
            shared.t0.retain(|_, t0| t0.pane != pane);
        }
        outcome
    }

    /// The pane, if it is still the one this turn took: same Noa instance,
    /// same surface. `None` when it is gone or became another pane.
    fn view_of<C: Connect>(&mut self, shared: &mut Shared<C>, id: u64) -> Option<PaneView> {
        if shared.epoch != self.epoch {
            return None;
        }
        let view = shared.view(id)?;
        if let Some(surface) = &view.surface_id {
            match &self.surface {
                Some(known) if known != surface => return None,
                Some(_) => {}
                None => {
                    self.surface = Some(surface.clone());
                    if let Some(t0) = shared.t0.values_mut().find(|t0| t0.pane == id) {
                        t0.surface.get_or_insert_with(|| surface.clone());
                    }
                    if let Some(run) = shared.runs.get_mut(&self.request.run_id)
                        && run.pane == id
                    {
                        run.surface.get_or_insert_with(|| surface.clone());
                    }
                }
            }
        }
        Some(view)
    }

    /// Ends the run, closing its own pane first when it should go with it.
    fn finish<C: Connect>(
        &mut self,
        shared: &mut Shared<C>,
        now: Millis,
        close: bool,
        result: Result<Completion, BackendError>,
    ) -> Outcome {
        if close
            && self.owned()
            && let Some(pane) = self.pane
            && shared.up()
            && shared.epoch == self.epoch
            && shared.close(now, pane).is_ok()
        {
            // Its process is gone with the pane.
            self.ended = true;
        }
        Some(result)
    }

    fn failed(message: impl Into<String>) -> Result<Completion, BackendError> {
        Err(BackendError::Failed(message.into()))
    }

    fn uncertain(message: impl Into<String>) -> Result<Completion, BackendError> {
        Err(BackendError::Uncertain(message.into()))
    }

    fn completion(&self, reply: reply::Reply, pane: u64) -> Result<Completion, BackendError> {
        Ok(Completion {
            text: reply.text,
            agent: self.request.plan.agent,
            setup: self.request.plan.setup.clone(),
            pane_id: Some(pane),
            delegate: reply.delegate,
        })
    }

    fn acquire<C: Connect>(
        &mut self,
        shared: &mut Shared<C>,
        now: Millis,
        up: bool,
        canceled: bool,
    ) -> Outcome {
        if canceled {
            return Some(Err(BackendError::Canceled));
        }
        if !up {
            if now.saturating_sub(self.started) >= READY_LIMIT {
                return Some(Self::failed(format!(
                    "Noa に接続できないため依頼を送っていません（{}）",
                    shared.link_detail
                )));
            }
            return None;
        }
        let key = pane::scope_key(&self.request.scope);
        if self.tier() == Tier::Converse
            && let Some(t0) = shared.t0.get(&key).cloned()
        {
            let current = shared
                .view(t0.pane)
                .is_some_and(|view| pane::same_surface(t0.surface.as_deref(), &view));
            if current && t0.generation == self.request.generation && t0.plan == self.request.plan {
                // Its board may have had auto approval turned on since the
                // pane started: a read-only conversation goes on only where
                // Noa confirms it is still off, like a new float (D6).
                match shared.board_of_confirmed(now, BoardKind::Read, t0.pane) {
                    Ok(true) => {
                        self.surface = t0.surface.clone();
                        self.took(shared, t0.pane);
                        self.fresh = false;
                        self.enter_prepare(now);
                        return None;
                    }
                    // Asked again once the link is back.
                    Err(NoaError::Link(_)) => return None,
                    Ok(false) | Err(_) => {}
                }
            }
            // Memories changed (or the agent did, or its board's auto
            // approval): the CLI's own session still holds the old context
            // or the board's setting is wrong, so it is not reused (D6).
            shared.t0.remove(&key);
            if current {
                let _ = shared.close(now, t0.pane);
            }
        }
        if self.spawns >= MAX_SPAWNS {
            return Some(Self::failed(
                "エージェントのペインがすぐに閉じました。ボードのペインでエラーを確認してください",
            ));
        }
        self.spawns += 1;
        match shared.spawn(now, self.board(), &self.board_cwd, &self.spec) {
            Ok(id) => {
                self.surface = None;
                self.took(shared, id);
                self.fresh = true;
                if self.tier() == Tier::Converse {
                    shared.t0.insert(
                        key,
                        T0Pane {
                            pane: id,
                            surface: None,
                            generation: self.request.generation,
                            plan: self.request.plan.clone(),
                        },
                    );
                }
                self.enter_prepare(now);
                None
            }
            Err(NoaError::Link(_)) => None,
            Err(NoaError::Full) => Some(Self::failed(NoaError::Full.to_string())),
            Err(other) => Some(Self::failed(format!(
                "エージェントのペインを開けません: {other}"
            ))),
        }
    }

    /// How long the pane has been held on a dialog, counting from the first
    /// step that saw it.
    fn held_for(&mut self, now: Millis) -> Millis {
        now.saturating_sub(*self.held_since.get_or_insert(now))
    }

    fn enter_prepare(&mut self, now: Millis) {
        self.phase = Phase::Prepare;
        self.ready = false;
        self.prepare_deadline = now + READY_LIMIT;
        self.quiet = None;
        self.trust_keys = 0;
        self.trust_screen = None;
        self.held_since = None;
    }

    /// Back to finding a pane: this one closed (or became another) before
    /// anything was typed into it.
    fn lost_before_send<C: Connect>(&mut self, shared: &mut Shared<C>, id: u64) -> Outcome {
        shared.t0.retain(|_, t0| t0.pane != id);
        self.pane = None;
        self.phase = Phase::Acquire;
        None
    }

    fn prepare<C: Connect>(
        &mut self,
        shared: &mut Shared<C>,
        clock: &impl Clock,
        now: Millis,
        up: bool,
        canceled: bool,
    ) -> Outcome {
        let Some(id) = self.pane else {
            self.phase = Phase::Acquire;
            return None;
        };
        if canceled {
            // Nothing was typed: a T0 pane stays for the next message.
            return self.finish(shared, now, true, Err(BackendError::Canceled));
        }
        if !up {
            if now >= self.prepare_deadline {
                return Some(Self::failed(format!(
                    "Noa に接続できないため依頼を送っていません（{}）",
                    shared.link_detail
                )));
            }
            return None;
        }
        let Some(view) = self.view_of(shared, id) else {
            return self.lost_before_send(shared, id);
        };
        if self.answer_trust(shared, now, id, &view) {
            return None;
        }
        // Any dialog but Claude's folder trust in Ember's own directory
        // (answered above) is the user's: agy's directory trust, claude
        // --restricted's onboarding, a sign-in (agy reports `error` before
        // its first turn). Ember never answers it; the run goes to 要確認
        // and the pane stays open for the user (D8).
        if view.held() || (self.fresh && view.agent_state.as_deref() == Some("error")) {
            self.ready = false;
            self.quiet = None;
            if self.held_for(now) >= HELD_GRACE {
                return self.finish(
                    shared,
                    now,
                    false,
                    Self::failed(format!(
                        "要確認: ペイン {id} が確認画面で止まっています（{}）。エンバーは答えません。ペインで答えてから依頼し直してください。依頼は送っていません",
                        what(&view)
                    )),
                );
            }
            return None;
        }
        self.held_since = None;
        let ready = !view.busy() && (self.ready || self.check_ready(shared, now, id, &view));
        if !ready {
            if now >= self.prepare_deadline {
                // A T0 pane still busy with an earlier turn, or a first-run
                // screen Noa does not report: left open for the user, out of
                // reuse.
                shared.t0.retain(|_, t0| t0.pane != id);
                return self.finish(
                    shared,
                    now,
                    false,
                    Self::failed(format!(
                        "要確認: ペイン {id} のエージェントが入力を受け付ける状態になりませんでした。初回の確認画面や前の処理が残っていないかペインを確認してください。依頼は送っていません"
                    )),
                );
            }
            self.ready = false;
            self.quiet = if view.busy() { None } else { self.quiet.take() };
            return None;
        }
        let line = self.line.clone();
        match shared.call(now, |c| c.type_text(id, &line, true)) {
            Ok(()) => self.sent = true,
            // Nothing was written: not in paste mode yet, or a shell is in
            // the foreground (the server refuses it).
            Err(NoaError::NotReady) => {
                self.ready = false;
                return None;
            }
            Err(NoaError::PaneGone) => {
                shared.gone(id);
                return self.lost_before_send(shared, id);
            }
            // The line may have been typed (review #8): never resent.
            Err(err @ (NoaError::Link(_) | NoaError::Unknown(_))) => {
                self.sent = true;
                return Some(Self::uncertain(format!(
                    "要確認: ペイン {id} への依頼の貼り付けが届いたか確認できません（{err}）。再送していません。ペインを確認してください"
                )));
            }
            Err(other) => {
                return self.finish(
                    shared,
                    now,
                    true,
                    Self::failed(format!("依頼を貼り付けられませんでした: {other}")),
                );
            }
        }
        clock.sleep(SUBMIT_DELAY);
        let now = clock.now();
        self.seq_at_submit = shared.view(id).map_or(view.agent_seq, |v| v.agent_seq);
        if let Err(err) = shared.call(now, |c| c.type_text(id, "\r", false)) {
            // The line is in the pane; whether the agent took it is unknown,
            // and it may still sit in the input box.
            return Some(Self::uncertain(format!(
                "要確認: ペイン {id} に依頼を貼り付けた後、送信を確認できませんでした（{err}）。入力欄に依頼が残っている可能性があります。自動再送していません"
            )));
        }
        self.submitted_at = now;
        self.phase = Phase::Wait;
        None
    }

    /// Types one key toward trusting the folder into Claude Code's trust
    /// prompt, only for a fresh personal-scope claude pane whose foreground
    /// agent is claude in the directory it was started in. `true` while it
    /// is busy with that prompt.
    fn answer_trust<C: Connect>(
        &mut self,
        shared: &mut Shared<C>,
        now: Millis,
        id: u64,
        view: &PaneView,
    ) -> bool {
        let in_place = view
            .cwd
            .as_deref()
            .is_some_and(|cwd| std::path::Path::new(cwd) == self.spec.cwd);
        if !(self.auto_trust
            && self.fresh
            && in_place
            && view.agent_kind.as_deref() == Some("claude")
            && view.held()
            && view.agent_blocked.as_deref() == Some("permission")
            && view.agent_detail.as_deref() == Some(CLAUDE_TRUST_DETAIL)
            && self.trust_keys < TRUST_KEYS_MAX)
        {
            return false;
        }
        let Ok(text) = shared.call(now, |c| c.screen(id)) else {
            // Left to the held-prompt handling and its time limit.
            return false;
        };
        if let Some((before, at)) = &self.trust_screen
            && *before == text
            && now.saturating_sub(*at) < TRUST_KEY_SHOWS_IN
        {
            // The last key has not shown yet: never type it twice.
            return true;
        }
        let Some(key) = trust_key(&text) else {
            return false;
        };
        if shared.call(now, |c| c.type_text(id, key, false)).is_ok() {
            self.trust_keys += 1;
            self.trust_screen = Some((text, now));
        }
        true
    }

    /// Whether the pane takes the line now: its agent reports that it waits
    /// for input, or it takes a paste and shows a quiet input line.
    fn check_ready<C: Connect>(
        &mut self,
        shared: &mut Shared<C>,
        now: Millis,
        id: u64,
        view: &PaneView,
    ) -> bool {
        match shared.call(now, |c| c.paste_ready(id)) {
            Ok(true) => {}
            Ok(false) | Err(_) => return false,
        }
        let (quiet, input) = match shared.call(now, |c| c.screen(id)) {
            Ok(text) if text.trim().is_empty() => {
                self.quiet = None;
                (false, false)
            }
            Ok(text) => {
                let input = has_input(&text);
                let quiet = match &self.quiet {
                    Some((seen, since)) if *seen == text => now.saturating_sub(*since) >= QUIET_FOR,
                    _ => {
                        self.quiet = Some((text, now));
                        false
                    }
                };
                (quiet, input)
            }
            Err(_) => (false, false),
        };
        self.ready = view.idle() || (input && quiet);
        self.ready
    }

    /// The agent reported the end of a turn after this one was submitted.
    fn idle_after(&self, view: Option<&PaneView>) -> bool {
        view.is_some_and(|v| v.agent_seq > self.seq_at_submit && v.idle())
    }

    fn wait<C: Connect>(
        &mut self,
        shared: &mut Shared<C>,
        now: Millis,
        up: bool,
        canceled: bool,
    ) -> Outcome {
        let Some(id) = self.pane else {
            return Some(Self::uncertain(
                "ペインを見失いました。自動再送していません",
            ));
        };
        let view = if up { self.view_of(shared, id) } else { None };
        if up && view.is_none() {
            // Closed, or no longer the pane this turn used: its process has
            // ended either way. Nothing is ever typed into it again.
            self.ended = true;
            if canceled {
                return Some(Err(BackendError::Canceled));
            }
            // The agent never reported the end, so a reply taken earlier
            // may be a draft of work that did not finish (review #2).
            if self.reply.take().is_some() {
                return Some(Self::uncertain(
                    "返答は届きましたが、エージェントが処理の終了を報告する前にペインが閉じたか、Noa の再起動で別のペインになりました。返答は保存していません。自動再送していません",
                ));
            }
            return Some(Self::uncertain(
                "返答を受け取る前にエージェントのペインが閉じたか、Noa の再起動で別のペインになりました。処理の結果は確認できません。自動再送していません",
            ));
        }
        // A stop is decided before any reply is taken (review #7).
        if canceled {
            return self.stop(shared, now, up, id, view.as_ref());
        }
        if let Some(view) = view.as_ref().filter(|v| v.held()) {
            if self.held_for(now) >= HELD_GRACE {
                return Some(Self::uncertain(format!(
                    "要確認: ペイン {id} が実行中に確認画面で止まりました（{}）。エンバーは答えません。ペインで確認してください。自動再送していません",
                    what(view)
                )));
            }
        } else {
            self.held_since = None;
        }
        let idle_after = self.idle_after(view.as_ref());
        // The reply file as the turn ended is the answer, not one the agent
        // wrote earlier and may have replaced since.
        if idle_after {
            self.reply = None;
        }
        if self.reply.is_none() {
            match self.check_reply(idle_after, now) {
                Some(Ok(reply)) => self.reply = Some((reply, now)),
                Some(Err(error)) => {
                    self.ended = idle_after;
                    return self.finish(shared, now, true, Self::failed(error));
                }
                None => {}
            }
        }
        // A reply is a success only once the turn has ended (review #2): an
        // agent still working after writing it could change the project.
        if let Some((_, at)) = &self.reply {
            if idle_after {
                self.ended = true;
                let (reply, _) = self.reply.take().expect("checked above");
                let result = self.completion(reply, id);
                return self.finish(shared, now, true, result);
            }
            if now.saturating_sub(*at) >= END_LIMIT {
                return Some(Self::uncertain(format!(
                    "要確認: ペイン {id} の返答は届きましたが、エージェントの処理の終了を確認できません。返答は保存していません。ペインを確認してください"
                )));
            }
        }
        if !up
            && shared
                .down_since
                .is_some_and(|since| now.saturating_sub(since) >= LINK_GRACE)
        {
            return Some(Self::uncertain(format!(
                "Noa との接続が切れたため結果を確認できません（{}）。ペインを確認してください。自動再送していません",
                shared.link_detail
            )));
        }
        if now.saturating_sub(self.submitted_at) >= self.tier().reply_timeout_ms() {
            let held = view
                .filter(PaneView::held)
                .and_then(|v| v.agent_detail.or(v.agent_state))
                .map(|what| format!("ペインが確認待ちです（{what}）。"))
                .unwrap_or_default();
            return Some(Self::uncertain(format!(
                "時間内に返答がありませんでした。{held}ペインは確認のため残しています。自動再送していません"
            )));
        }
        None
    }

    /// D11: a turn that has already ended is simply discarded; otherwise
    /// Ctrl-C, then a T1 pane is closed after a grace period and a T0 pane
    /// is kept once its next idle report confirms the stop. A stop that
    /// nothing confirms within [`CANCEL_LIMIT`] is uncertain.
    fn stop<C: Connect>(
        &mut self,
        shared: &mut Shared<C>,
        now: Millis,
        up: bool,
        id: u64,
        view: Option<&PaneView>,
    ) -> Outcome {
        let since = *self.cancel_at.get_or_insert(now);
        if up && let Some(view) = view {
            match self.ctrl_c_at {
                None if self.idle_after(Some(view)) => {
                    // Nothing runs any more; the reply is not committed.
                    self.ended = true;
                    return self.finish(shared, now, true, Err(BackendError::Canceled));
                }
                // Sent once the link is up, even if the stop came while it
                // was down.
                None => match shared.call(now, |c| c.type_text(id, "\x03", false)) {
                    Ok(()) => {
                        self.ctrl_c_at = Some(now);
                        self.seq_at_cancel = view.agent_seq;
                    }
                    Err(NoaError::PaneGone) => {
                        shared.gone(id);
                        self.ended = true;
                        return Some(Err(BackendError::Canceled));
                    }
                    Err(_) => {}
                },
                Some(sent) if self.owned() => {
                    if now.saturating_sub(sent) >= CANCEL_GRACE && shared.close(now, id).is_ok() {
                        self.ended = true;
                        return Some(Err(BackendError::Canceled));
                    }
                }
                Some(_) => {
                    if view.agent_seq > self.seq_at_cancel && view.idle() {
                        self.ended = true;
                        return Some(Err(BackendError::Canceled));
                    }
                }
            }
        }
        (now.saturating_sub(since) >= CANCEL_LIMIT).then(|| {
            Self::uncertain(
                "停止を確認できませんでした。エージェントのペインを確認してください。自動再送していません",
            )
        })
    }

    /// The reply, once it can be taken: it parses for this turn's nonce and
    /// the agent reported idle after the submit, or its bytes have settled
    /// (D7). A stale or foreign reply never parses.
    fn check_reply(
        &mut self,
        idle_after: bool,
        now: Millis,
    ) -> Option<Result<reply::Reply, String>> {
        let bytes = match store::read(&self.reply_path, reply::MAX_REPLY_FILE_BYTES) {
            Ok(Some(bytes)) if !bytes.iter().all(u8::is_ascii_whitespace) => bytes,
            Ok(_) => {
                self.reply_seen = None;
                return None;
            }
            Err(error) => return Some(Err(format!("返答ファイルを読めません: {error}"))),
        };
        let since = match &self.reply_seen {
            Some((seen, since)) if *seen == bytes => *since,
            _ => {
                self.reply_seen = Some((bytes.clone(), now));
                now
            }
        };
        let settled = now.saturating_sub(since);
        match reply::parse(&bytes, &self.nonce, self.tier() == Tier::Converse) {
            Ok(reply) if idle_after || settled >= REPLY_STABLE_FOR => Some(Ok(reply)),
            Err(error)
                if (idle_after && settled >= REPLY_STABLE_FOR) || settled >= INVALID_STABLE_FOR =>
            {
                Some(Err(error))
            }
            _ => None,
        }
    }
}

/// What a held pane waits on, for a message.
fn what(view: &PaneView) -> String {
    view.agent_detail
        .clone()
        .or_else(|| view.agent_blocked.clone())
        .or_else(|| view.agent_state.clone())
        .unwrap_or_default()
}

/// The key that moves Claude Code's trust prompt toward trusting the
/// folder: Enter when "Yes, I trust this folder" is selected (`❯`), Down
/// when another choice is; `None` when the screen shows no such prompt.
fn trust_key(screen: &str) -> Option<&'static str> {
    if !screen.contains(CLAUDE_TRUST_YES) {
        return None;
    }
    let selected = screen
        .lines()
        .find(|line| line.trim_start().starts_with('❯'))?;
    Some(if selected.contains(CLAUDE_TRUST_YES) {
        "\r"
    } else {
        "\x1b[B"
    })
}

/// Whether the bottom of `screen` shows an agent's input line: a rule whose
/// next non-blank line starts with `>` or `❯` (Claude Code's and
/// Antigravity's input box), or Codex's `›` input line; not a dialog's
/// numbered choice (`❯ 1. Yes`). From Discussion's runner.
fn has_input(screen: &str) -> bool {
    fn is_rule(line: &str) -> bool {
        let line = line.trim();
        line.chars().count() >= 20 && line.chars().all(|ch| matches!(ch, '─' | '━' | '═'))
    }
    fn numbered(rest: &str) -> bool {
        let rest = rest.trim_start();
        let digits = rest.chars().take_while(char::is_ascii_digit).count();
        digits > 0 && rest[digits..].starts_with('.')
    }
    const BOX_REACH: usize = 12;
    const CODEX_REACH: usize = 4;
    let mut lines: Vec<&str> = screen.lines().map(str::trim_end).collect();
    while lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    let tail = &lines[lines.len().saturating_sub(BOX_REACH)..];
    let boxed = (0..tail.len()).filter(|&i| is_rule(tail[i])).any(|i| {
        tail[i + 1..]
            .iter()
            .map(|line| line.trim_start())
            .find(|line| !line.is_empty())
            .and_then(|line| line.strip_prefix('>').or_else(|| line.strip_prefix('❯')))
            .is_some_and(|rest| !numbered(rest))
    });
    let codex = lines
        .iter()
        .rev()
        .filter(|line| !line.trim().is_empty())
        .take(CODEX_REACH)
        .filter_map(|line| line.trim_start().strip_prefix('›'))
        .any(|rest| !numbered(rest));
    boxed || codex
}
