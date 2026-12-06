//! The backend against a fake Noa (Discussion's pattern): the fake also
//! plays the agent, answering a submitted brief by writing its reply file,
//! and reproduces the IPC races the review found.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use super::ipc::{Changes, Connect, ConnectError, Noa, NoaError, PaneSpec, PaneView};
use super::pane::Millis;
use super::plan::{DIR_VAR, Plan, WORKTREE_VAR};
use super::{Clock, NoaAgentBackend};
use crate::backend::{Backend, BackendError, ChangeTarget, CompletionRequest};
use crate::model::{AgentKind, AgentSetup, NoaStatus, Readiness, RunKind, Scope};

/// An agent at its input box, as Claude Code draws it.
const FAKE_IDLE: &str = "welcome\n────────────────────────────────────────\n> \n────────────────────────────────────────\n  status line";
/// Claude Code's folder trust prompt: its screen and Noa's detail.
const CLAUDE_TRUST: (&str, &str) = (
    "Accessing workspace:\n❯ 1. Yes, I trust this folder\n  2. No, exit",
    "trust this folder",
);
/// Antigravity 1.5.25's, as `Noa +ctl spawn` showed it.
const AGY_TRUST: (&str, &str) = (
    "Do you trust the contents of this project?\n> Yes, I trust this folder\n  No, exit\n  ↑/↓ Navigate · enter Confirm",
    "Trust this folder?",
);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Agent {
    /// Writes a valid reply, then reports idle.
    Reply,
    /// Writes a reply that breaks the contract, then reports idle.
    Invalid,
    /// Works forever.
    Silent,
    /// Its pane closes once the brief is submitted.
    Vanish,
    /// Writes a valid reply at once, keeps working, and reports idle this
    /// much later (touching `touch_on_submit` then, if set).
    ReplyThenWork(Millis),
    /// Writes a well-formed reply carrying another turn's nonce.
    ForeignReply,
}

#[derive(Debug, Clone)]
struct FakePane {
    label: String,
    parent: Option<u64>,
    state: Option<String>,
    seq: u64,
    blocked: Option<String>,
    detail: Option<String>,
    screen: String,
    kind: Option<String>,
    cwd: Option<String>,
    surface: String,
    /// The foreground is a plain shell: the server refuses input.
    shell: bool,
}

/// (when, pane, touch file, (reply path, nonce)).
type Later = (Millis, u64, Option<PathBuf>, (PathBuf, String));

struct World {
    now: Millis,
    up: bool,
    instance: String,
    /// Connection attempts refused before one succeeds.
    refuse_connects: usize,
    attempts: usize,
    next_pane: u64,
    next_surface: u64,
    panes: BTreeMap<u64, FakePane>,
    events: VecDeque<Changes>,
    typed: Vec<(u64, String, bool)>,
    spawned: Vec<(u64, PaneSpec)>,
    /// (float, the board it went on).
    floats: Vec<(u64, u64)>,
    /// (board, its cwd, its auto approval).
    boards: Vec<(u64, PathBuf, bool)>,
    /// Noa does not report a board's auto approval (the real server).
    approval_unknown: bool,
    closed: Vec<u64>,
    focused: Vec<u64>,
    /// New panes report this cwd instead of the one they were started in.
    cwd_override: Option<String>,
    capacity: usize,
    agent: Agent,
    /// The text a reply carries; `None`: the pane's label.
    answer: Option<String>,
    cancel_on_submit: Option<Arc<AtomicBool>>,
    drop_link_on_submit: bool,
    /// After a dropped link, connections are taken again this much later.
    relink_after: Option<Millis>,
    relink_at: Option<Millis>,
    /// The Noa that comes back is a new process: new instance id, every
    /// pane gone, and the old numbers handed to other panes.
    restart_on_relink: bool,
    /// The number the restarted Noa gives to another worker's pane.
    restart_reuses: Option<u64>,
    ctrl_c_idles: bool,
    /// New panes start on a folder trust prompt: (screen, detail).
    trust_prompt: Option<(&'static str, &'static str)>,
    /// New panes start held on another dialog: (blocked, detail).
    dialog: Option<(&'static str, &'static str)>,
    /// A file the agent writes on submit (a project change).
    touch_on_submit: Option<PathBuf>,
    /// The agent stops on a permission dialog once it starts the turn.
    dialog_on_submit: bool,
    /// The next paste is typed, but its answer is lost with the link.
    paste_lands_then_link_drops: bool,
    /// New panes come up with a plain shell in the foreground.
    shell_panes: bool,
    /// Agent work due later: (when, pane, touch file, the reply's path and
    /// nonce, then report idle).
    later: Vec<Later>,
    /// The later work closes the pane instead of reporting idle.
    vanish_later: bool,
    /// The later work rewrites the reply with this text first.
    rewrite_later: Option<String>,
}

#[derive(Clone)]
struct Fake(Arc<Mutex<World>>);

impl Fake {
    fn new() -> Self {
        Fake(Arc::new(Mutex::new(World {
            now: 0,
            up: true,
            instance: "noa-1".into(),
            refuse_connects: 0,
            attempts: 0,
            next_pane: 100,
            next_surface: 1,
            panes: BTreeMap::new(),
            events: VecDeque::new(),
            typed: Vec::new(),
            spawned: Vec::new(),
            floats: Vec::new(),
            boards: Vec::new(),
            approval_unknown: false,
            closed: Vec::new(),
            focused: Vec::new(),
            cwd_override: None,
            capacity: 20,
            agent: Agent::Reply,
            answer: Some("answer".into()),
            cancel_on_submit: None,
            drop_link_on_submit: false,
            relink_after: None,
            relink_at: None,
            restart_on_relink: false,
            restart_reuses: None,
            ctrl_c_idles: false,
            trust_prompt: None,
            dialog: None,
            touch_on_submit: None,
            dialog_on_submit: false,
            paste_lands_then_link_drops: false,
            shell_panes: false,
            later: Vec::new(),
            vanish_later: false,
            rewrite_later: None,
        })))
    }

    fn w(&self) -> MutexGuard<'_, World> {
        self.0.lock().unwrap()
    }

    fn typed(&self, pane: u64) -> Vec<String> {
        self.w()
            .typed
            .iter()
            .filter(|(p, ..)| *p == pane)
            .map(|(_, text, _)| text.clone())
            .collect()
    }

    fn pastes(&self, pane: u64) -> usize {
        self.w()
            .typed
            .iter()
            .filter(|(p, _, paste)| *p == pane && *paste)
            .count()
    }

    fn report(&self, pane: u64, state: &str) {
        self.w().report(pane, state, None, None);
    }
}

fn view(id: u64, pane: &FakePane) -> PaneView {
    PaneView {
        pane_id: id,
        parent_pane_id: pane.parent,
        label: Some(pane.label.clone()),
        agent_state: pane.state.clone(),
        agent_seq: pane.seq,
        agent_blocked: pane.blocked.clone(),
        agent_detail: pane.detail.clone(),
        agent_kind: pane.kind.clone(),
        cwd: pane.cwd.clone(),
        surface_id: Some(pane.surface.clone()),
    }
}

impl World {
    fn report(&mut self, pane: u64, state: &str, blocked: Option<&str>, detail: Option<&str>) {
        let Some(p) = self.panes.get_mut(&pane) else {
            return;
        };
        p.seq += 1;
        p.state = Some(state.into());
        p.blocked = blocked.map(Into::into);
        p.detail = detail.map(Into::into);
        let view = view(pane, p);
        self.events.push_back(Changes {
            panes: vec![view],
            ..Changes::default()
        });
    }

    fn remove(&mut self, pane: u64) {
        self.panes.remove(&pane);
        self.events.push_back(Changes {
            removed: vec![pane],
            ..Changes::default()
        });
    }

    fn up(&self) -> Result<(), NoaError> {
        if self.up {
            Ok(())
        } else {
            Err(NoaError::Link("closed".into()))
        }
    }

    fn insert(&mut self, id: u64, label: &str, parent: Option<u64>) {
        let surface = format!("surface-{}", self.next_surface);
        self.next_surface += 1;
        self.panes.insert(
            id,
            FakePane {
                label: label.into(),
                parent,
                state: None,
                seq: 0,
                blocked: None,
                detail: None,
                screen: FAKE_IDLE.into(),
                kind: None,
                cwd: None,
                surface,
                shell: false,
            },
        );
    }

    /// The brief a pasted line names: (reply path, nonce).
    fn brief(pasted: &str) -> (PathBuf, String) {
        let brief = pasted
            .split_whitespace()
            .find(|t| t.ends_with("brief.json"))
            .expect("the pasted line names the brief");
        let brief: serde_json::Value =
            serde_json::from_slice(&std::fs::read(brief).unwrap()).unwrap();
        (
            brief["reply"]["path"].as_str().unwrap().into(),
            brief["reply"]["nonce"].as_str().unwrap().into(),
        )
    }

    /// The agent takes the submitted brief.
    fn submit(&mut self, pane: u64) {
        let pasted = self
            .typed
            .iter()
            .rev()
            .find(|(p, _, paste)| *p == pane && *paste)
            .map(|(_, text, _)| text.clone())
            .unwrap_or_default();
        self.report(pane, "running", None, None);
        if let Some(flag) = self.cancel_on_submit.take() {
            flag.store(true, Ordering::Release);
        }
        let text = self
            .answer
            .clone()
            .unwrap_or_else(|| self.panes[&pane].label.clone());
        let write = |nonce: &str, path: &Path| {
            let body =
                serde_json::json!({"schema": 1, "nonce": nonce, "text": text, "delegate": null});
            std::fs::write(path, body.to_string()).unwrap();
        };
        match self.agent {
            Agent::ReplyThenWork(after) => {
                let (path, nonce) = Self::brief(&pasted);
                write(&nonce, &path);
                let touch = self.touch_on_submit.clone();
                self.later
                    .push((self.now + after, pane, touch, (path, nonce)));
                return;
            }
            Agent::ForeignReply => {
                let (path, _) = Self::brief(&pasted);
                write("ffffffffffffffffffffffffffffffff", &path);
                self.report(pane, "input", None, None);
                return;
            }
            _ => {}
        }
        if let Some(path) = &self.touch_on_submit {
            std::fs::write(path, "changed by the agent").unwrap();
        }
        if self.dialog_on_submit {
            self.report(pane, "permission", Some("permission"), Some("Allow Bash?"));
            return;
        }
        if self.drop_link_on_submit {
            self.up = false;
            self.relink_at = self.relink_after.map(|after| self.now + after);
        }
        match self.agent {
            Agent::Reply => {
                let (path, nonce) = Self::brief(&pasted);
                write(&nonce, &path);
                self.report(pane, "input", None, None);
            }
            Agent::Invalid => {
                let (path, nonce) = Self::brief(&pasted);
                std::fs::write(
                    path,
                    format!(r#"{{"schema":1,"nonce":"{nonce}","text":"x","extra":true}}"#),
                )
                .unwrap();
                self.report(pane, "input", None, None);
            }
            Agent::Silent | Agent::ReplyThenWork(_) | Agent::ForeignReply => {}
            Agent::Vanish => self.remove(pane),
        }
    }

    /// Agent work that was due by now.
    fn run_later(&mut self) {
        let now = self.now;
        let due: Vec<_> = self
            .later
            .iter()
            .filter(|(at, ..)| *at <= now)
            .cloned()
            .collect();
        self.later.retain(|(at, ..)| *at > now);
        for (_, pane, touch, (reply, nonce)) in due {
            if let Some(path) = touch {
                std::fs::write(path, "changed after the reply").unwrap();
            }
            if self.vanish_later {
                self.remove(pane);
                continue;
            }
            if let Some(text) = &self.rewrite_later {
                let body = serde_json::json!({"schema": 1, "nonce": nonce, "text": text, "delegate": null});
                std::fs::write(reply, body.to_string()).unwrap();
            }
            self.report(pane, "input", None, None);
        }
    }
}

impl Clock for Fake {
    fn now(&self) -> Millis {
        self.w().now
    }

    fn sleep(&self, duration: Duration) {
        self.w().now += duration.as_millis() as Millis;
    }
}

impl Connect for Fake {
    type Conn = Fake;

    fn connect(&mut self) -> Result<Fake, ConnectError> {
        let mut w = self.w();
        w.attempts += 1;
        if w.relink_at.is_some_and(|at| w.now >= at) {
            w.up = true;
            w.relink_at = None;
            if w.restart_on_relink {
                // A new Noa process: its own instance id, numbering from
                // the start again, so pane 100 is now another worker.
                w.instance = "noa-2".into();
                w.panes.clear();
                w.events.clear();
                w.boards.clear();
                let number = w.restart_reuses.unwrap_or(100);
                w.insert(number, "someone-else", None);
                w.next_pane = number + 1;
            }
        }
        if !w.up || w.refuse_connects > 0 {
            w.refuse_connects = w.refuse_connects.saturating_sub(1);
            return Err(ConnectError::new(
                NoaStatus::Unreachable,
                "Noa is not running",
            ));
        }
        Ok(self.clone())
    }
}

impl Noa for Fake {
    fn instance(&self) -> String {
        self.w().instance.clone()
    }

    fn panes(&mut self) -> Result<Vec<PaneView>, NoaError> {
        let w = self.w();
        w.up()?;
        Ok(w.panes.iter().map(|(id, p)| view(*id, p)).collect())
    }

    fn changes(&mut self, wait: Duration) -> Result<Option<Changes>, NoaError> {
        let mut w = self.w();
        w.up()?;
        w.now += wait.as_millis() as Millis;
        w.run_later();
        Ok(w.events.pop_front())
    }

    fn board_auto_approve(&mut self, board: u64) -> Result<Option<bool>, NoaError> {
        let w = self.w();
        w.up()?;
        if w.approval_unknown {
            return Ok(None);
        }
        Ok(w.boards.iter().find(|b| b.0 == board).map(|b| b.2))
    }

    fn open_board(&mut self, cwd: &Path, auto_approve: bool) -> Result<u64, NoaError> {
        let mut w = self.w();
        w.up()?;
        let id = 900 + w.boards.len() as u64;
        w.insert(id, &format!("board:{id}"), None);
        w.boards.push((id, cwd.to_path_buf(), auto_approve));
        Ok(id)
    }

    fn spawn_float(&mut self, board: u64, spec: &PaneSpec) -> Result<u64, NoaError> {
        let mut w = self.w();
        w.up()?;
        if !w.panes.contains_key(&board) {
            return Err(NoaError::PaneGone);
        }
        if w.panes.values().filter(|p| p.parent == Some(board)).count() >= w.capacity {
            return Err(NoaError::Full);
        }
        let id = w.next_pane;
        w.next_pane += 1;
        let trust = w.trust_prompt;
        w.insert(id, &spec.label, Some(board));
        let kind = ["claude", "codex", "agy"]
            .into_iter()
            .find(|k| spec.argv[4].starts_with(&format!("exec {k} ")));
        let shell = w.shell_panes;
        let cwd = w
            .cwd_override
            .clone()
            .unwrap_or_else(|| spec.cwd.display().to_string());
        if let Some(p) = w.panes.get_mut(&id) {
            p.shell = shell;
            p.kind = kind.map(Into::into);
            p.cwd = Some(cwd);
            if let Some((screen, _)) = trust {
                p.screen = screen.into();
            }
        }
        w.spawned.push((id, spec.clone()));
        w.floats.push((id, board));
        if let Some((_, detail)) = trust {
            w.report(id, "permission", Some("permission"), Some(detail));
        } else if let Some((blocked, detail)) = w.dialog {
            w.report(id, "input", Some(blocked), Some(detail));
        } else {
            w.report(id, "input", None, None);
        }
        Ok(id)
    }

    fn paste_ready(&mut self, pane: u64) -> Result<bool, NoaError> {
        let w = self.w();
        w.up()?;
        w.panes
            .get(&pane)
            .map(|p| !p.shell)
            .ok_or(NoaError::PaneGone)
    }

    fn screen(&mut self, pane: u64) -> Result<String, NoaError> {
        let w = self.w();
        w.up()?;
        w.panes
            .get(&pane)
            .map(|p| p.screen.clone())
            .ok_or(NoaError::PaneGone)
    }

    fn type_text(&mut self, pane: u64, text: &str, paste: bool) -> Result<(), NoaError> {
        let mut w = self.w();
        w.up()?;
        let p = w.panes.get(&pane).ok_or(NoaError::PaneGone)?;
        // The server's shell refusal: nothing is written.
        if p.shell {
            return Err(NoaError::NotReady);
        }
        let blocked = p.blocked.is_some();
        w.typed.push((pane, text.to_owned(), paste));
        if paste && w.paste_lands_then_link_drops {
            w.paste_lands_then_link_drops = false;
            w.up = false;
            w.relink_at = Some(w.now + 1_000);
            return Err(NoaError::Link("answer lost".into()));
        }
        match text {
            "\r" if blocked => {
                if let Some(p) = w.panes.get_mut(&pane) {
                    p.screen = FAKE_IDLE.into();
                }
                w.report(pane, "input", None, None);
            }
            "\r" => w.submit(pane),
            "\x03" if w.ctrl_c_idles => w.report(pane, "input", None, None),
            _ => {}
        }
        Ok(())
    }

    fn close_pane(&mut self, pane: u64) -> Result<(), NoaError> {
        let mut w = self.w();
        w.up()?;
        if !w.panes.contains_key(&pane) {
            return Err(NoaError::PaneGone);
        }
        w.closed.push(pane);
        w.remove(pane);
        Ok(())
    }

    fn focus_pane(&mut self, pane: u64) -> Result<(), NoaError> {
        let mut w = self.w();
        w.up()?;
        if !w.panes.contains_key(&pane) {
            return Err(NoaError::PaneGone);
        }
        w.focused.push(pane);
        Ok(())
    }
}

impl NoaAgentBackend<Fake, Fake> {
    /// The turn's result, for a test that does not look at whether its
    /// agent may still run.
    fn turn(
        &self,
        request: &CompletionRequest,
        canceled: &AtomicBool,
    ) -> Result<crate::backend::Completion, BackendError> {
        Backend::complete(self, request, canceled).result
    }
}

fn backend(fake: &Fake, root: &Path) -> NoaAgentBackend<Fake, Fake> {
    NoaAgentBackend::with(
        root.to_path_buf(),
        fake.clone(),
        fake.clone(),
        Arc::new(Readiness::ready),
    )
}

fn request(id: &str, kind: RunKind, scope: Scope, generation: u64) -> CompletionRequest {
    CompletionRequest {
        run_id: id.into(),
        kind,
        scope,
        generation,
        plan: Plan::resolve(AgentKind::Claude, kind),
        instructions: "Be Ember.".into(),
        input: r#"{"objective":"hello"}"#.into(),
        worktree: None,
    }
}

/// A project directory outside Ember's store.
fn project() -> (tempfile::TempDir, Scope) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    (
        temp,
        Scope::Project {
            root: root.display().to_string(),
        },
    )
}

fn project_root(scope: &Scope) -> PathBuf {
    match scope {
        Scope::Project { root } => root.into(),
        Scope::Global => unreachable!(),
    }
}

fn root() -> (tempfile::TempDir, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    (temp, root)
}

/// The writable area a pane was started with.
fn area_of(spec: &PaneSpec) -> PathBuf {
    spec.env
        .iter()
        .find(|(k, _)| k == DIR_VAR)
        .map(|(_, v)| PathBuf::from(v))
        .unwrap()
}

#[test]
fn a_t0_pane_is_reused_per_scope_and_restarted_when_the_generation_changes() {
    let (_temp, root) = root();
    let (_project_dir, project) = project();
    let fake = Fake::new();
    let backend = backend(&fake, &root);
    let go = AtomicBool::new(false);
    let first = backend
        .turn(
            &request("run-1", RunKind::Conversation, Scope::Global, 0),
            &go,
        )
        .unwrap();
    assert_eq!(first.text, "answer");
    assert_eq!(first.agent, AgentKind::Claude);
    assert_eq!(first.setup, AgentSetup::new("haiku", "low"));
    let pane = first.pane_id.unwrap();
    let again = backend
        .turn(
            &request("run-2", RunKind::Conversation, Scope::Global, 0),
            &go,
        )
        .unwrap();
    assert_eq!(again.pane_id, Some(pane));
    assert_eq!(fake.w().spawned.len(), 1);
    assert_eq!(fake.pastes(pane), 2);

    // Another scope has a pane of its own.
    let other = backend
        .turn(
            &request("run-3", RunKind::Conversation, project.clone(), 0),
            &go,
        )
        .unwrap();
    assert_ne!(other.pane_id, Some(pane));
    assert_eq!(fake.w().spawned.len(), 2);

    // Memories changed: the old session is closed and a new one started.
    let fresh = backend
        .turn(
            &request("run-4", RunKind::Conversation, Scope::Global, 1),
            &go,
        )
        .unwrap();
    assert_ne!(fresh.pane_id, Some(pane));
    assert_eq!(fake.w().closed, [pane]);
    assert_eq!(fake.w().spawned.len(), 3);

    let w = fake.w();
    assert_eq!(w.boards.len(), 1, "one read board for every pane");
    assert_eq!(w.boards[0].1, root.join("work"));
    assert!(!w.boards[0].2, "the read board never auto-approves");
    let (_, spec) = &w.spawned[0];
    assert_eq!(spec.label, "ember:personal:conversation");
    // A T0 pane writes only in its scope's area, never where briefs live.
    let personal = area_of(spec);
    assert!(personal.starts_with(root.join("work/t0")), "{personal:?}");
    assert_eq!(spec.cwd, personal);
    assert_ne!(area_of(&w.spawned[1].1), personal, "one area per scope");
    assert!(spec.argv[4].contains("--permission-mode dontAsk"));
    let (_, spec) = &w.spawned[1];
    assert_eq!(
        spec.label,
        crate::agent::pane::label(&project, RunKind::Conversation)
    );
    assert_eq!(spec.cwd, project_root(&project));
    let brief: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("runs/run-1/brief.json")).unwrap())
            .unwrap();
    assert_eq!(brief["tier"], "converse");
    assert_eq!(brief["context"]["objective"], "hello");
    assert_eq!(brief["instructions"], "Be Ember.");
}

#[test]
fn a_t1_run_spawns_a_disposable_float_that_closes_with_the_reply() {
    let (_temp, root) = root();
    let fake = Fake::new();
    fake.w().answer = Some("# Document".into());
    let backend = backend(&fake, &root);
    let done = backend
        .turn(
            &request("run-doc", RunKind::Document, Scope::Global, 0),
            &AtomicBool::new(false),
        )
        .unwrap();
    assert_eq!(done.text, "# Document");
    assert_eq!(done.setup, AgentSetup::new("sonnet", "medium"));
    let pane = done.pane_id.unwrap();
    let w = fake.w();
    assert_eq!(w.spawned.len(), 1);
    assert_eq!(w.spawned[0].1.label, "ember:personal:document");
    assert_eq!(area_of(&w.spawned[0].1), root.join("work/t1/run-doc"));
    assert_eq!(w.closed, [pane]);
    drop(w);
    let typed = fake.typed(pane);
    assert_eq!(typed.len(), 2, "one pasted line and its Enter: {typed:?}");
    assert!(typed[0].contains("brief.json") && typed[0].contains("reply-run-doc.json"));
    assert_eq!(typed[1], "\r");
}

#[test]
fn a_stopped_t1_run_gets_ctrl_c_and_then_its_pane_is_closed() {
    let (_temp, root) = root();
    let fake = Fake::new();
    let stop = Arc::new(AtomicBool::new(false));
    {
        let mut w = fake.w();
        w.agent = Agent::Silent;
        w.cancel_on_submit = Some(stop.clone());
    }
    let backend = backend(&fake, &root);
    let result = backend.turn(
        &request("run-r", RunKind::Research, Scope::Global, 0),
        &stop,
    );
    assert_eq!(result, Err(BackendError::Canceled));
    let pane = fake.w().spawned[0].0;
    assert!(fake.typed(pane).contains(&"\x03".to_owned()));
    assert_eq!(fake.w().closed, [pane]);
}

#[test]
fn a_stopped_t0_run_keeps_its_pane_once_the_agent_is_idle_again() {
    let (_temp, root) = root();
    let fake = Fake::new();
    let stop = Arc::new(AtomicBool::new(false));
    {
        let mut w = fake.w();
        w.agent = Agent::Silent;
        w.ctrl_c_idles = true;
        w.cancel_on_submit = Some(stop.clone());
    }
    let backend = backend(&fake, &root);
    let result = backend.turn(
        &request("run-1", RunKind::Conversation, Scope::Global, 0),
        &stop,
    );
    assert_eq!(result, Err(BackendError::Canceled));
    assert!(fake.w().closed.is_empty());
    fake.w().agent = Agent::Reply;
    let next = backend
        .turn(
            &request("run-2", RunKind::Conversation, Scope::Global, 0),
            &AtomicBool::new(false),
        )
        .unwrap();
    assert_eq!(next.pane_id, Some(fake.w().spawned[0].0));
    assert_eq!(fake.w().spawned.len(), 1);
}

#[test]
fn a_stop_that_comes_while_the_link_is_down_sends_ctrl_c_after_reconnecting() {
    let (_temp, root) = root();
    let fake = Fake::new();
    let stop = Arc::new(AtomicBool::new(false));
    {
        let mut w = fake.w();
        w.agent = Agent::Silent;
        w.ctrl_c_idles = true;
        w.drop_link_on_submit = true;
        w.relink_after = Some(5_000);
        w.cancel_on_submit = Some(stop.clone());
    }
    let backend = backend(&fake, &root);
    let result = backend.turn(
        &request("run-1", RunKind::Conversation, Scope::Global, 0),
        &stop,
    );
    assert_eq!(result, Err(BackendError::Canceled));
    let pane = fake.w().spawned[0].0;
    assert!(fake.typed(pane).contains(&"\x03".to_owned()));
    assert!(fake.w().closed.is_empty(), "a T0 pane is kept");
}

#[test]
fn a_stop_no_pane_state_confirms_is_uncertain() {
    let (_temp, root) = root();
    let fake = Fake::new();
    let stop = Arc::new(AtomicBool::new(false));
    {
        let mut w = fake.w();
        w.agent = Agent::Silent;
        w.cancel_on_submit = Some(stop.clone());
    }
    let backend = backend(&fake, &root);
    let result = backend.turn(
        &request("run-1", RunKind::Conversation, Scope::Global, 0),
        &stop,
    );
    assert!(matches!(result, Err(BackendError::Uncertain(m)) if m.contains("停止")));
}

#[test]
fn a_pane_that_vanishes_before_its_reply_makes_the_run_uncertain() {
    let (_temp, root) = root();
    let fake = Fake::new();
    fake.w().agent = Agent::Vanish;
    let backend = backend(&fake, &root);
    let go = AtomicBool::new(false);
    let result = backend.turn(
        &request("run-1", RunKind::Conversation, Scope::Global, 0),
        &go,
    );
    assert!(matches!(result, Err(BackendError::Uncertain(m)) if m.contains("閉じた")));
    // The next message starts a new T0 pane and is never a replay.
    fake.w().agent = Agent::Reply;
    let next = backend
        .turn(
            &request("run-2", RunKind::Conversation, Scope::Global, 0),
            &go,
        )
        .unwrap();
    assert_eq!(fake.w().spawned.len(), 2);
    assert_eq!(fake.pastes(next.pane_id.unwrap()), 1);
}

#[test]
fn a_down_noa_is_reconnected_with_backoff_before_the_brief_goes_in() {
    let (_temp, root) = root();
    let fake = Fake::new();
    fake.w().refuse_connects = 2;
    let backend = backend(&fake, &root);
    let done = backend.turn(
        &request("run-1", RunKind::Document, Scope::Global, 0),
        &AtomicBool::new(false),
    );
    assert!(done.is_ok(), "{done:?}");
    assert_eq!(fake.w().attempts, 3);
    assert_eq!(backend.readiness().noa, NoaStatus::Ready);
}

#[test]
fn a_noa_that_stays_down_fails_the_run_without_sending_anything() {
    let (_temp, root) = root();
    let fake = Fake::new();
    fake.w().up = false;
    let backend = backend(&fake, &root);
    let result = backend.turn(
        &request("run-1", RunKind::Conversation, Scope::Global, 0),
        &AtomicBool::new(false),
    );
    assert!(matches!(result, Err(BackendError::Failed(m)) if m.contains("送っていません")));
    assert!(fake.w().typed.is_empty());
    assert_eq!(backend.readiness().noa, NoaStatus::Unreachable);
}

#[test]
fn a_link_lost_while_waiting_for_the_reply_makes_the_run_uncertain() {
    let (_temp, root) = root();
    let fake = Fake::new();
    {
        let mut w = fake.w();
        w.agent = Agent::Silent;
        w.drop_link_on_submit = true;
    }
    let backend = backend(&fake, &root);
    let result = backend.turn(
        &request("run-1", RunKind::Research, Scope::Global, 0),
        &AtomicBool::new(false),
    );
    assert!(matches!(result, Err(BackendError::Uncertain(m)) if m.contains("接続が切れた")));
    assert!(fake.w().attempts > 1, "it kept trying to reconnect");
}

#[test]
fn a_full_board_is_an_actionable_failure() {
    let (_temp, root) = root();
    let fake = Fake::new();
    fake.w().capacity = 0;
    let backend = backend(&fake, &root);
    let result = backend.turn(
        &request("run-1", RunKind::Document, Scope::Global, 0),
        &AtomicBool::new(false),
    );
    assert!(
        matches!(&result, Err(BackendError::Failed(m)) if m.contains("満杯") && m.contains("閉じて")),
        "{result:?}"
    );
    assert!(fake.w().typed.is_empty());
}

/// D9: a change runs only in the worktree the service made; without one
/// (or with a directory outside it) nothing starts.
#[test]
fn a_change_run_without_its_worktree_is_refused_before_anything_starts() {
    let (_temp, root) = root();
    let fake = Fake::new();
    let backend = backend(&fake, &root);
    let (_project_dir, plain) = project();
    let go = AtomicBool::new(false);
    let mut req = request("run-1", RunKind::Change, plain.clone(), 0);
    let result = backend.turn(&req, &go);
    assert!(
        matches!(&result, Err(BackendError::Failed(m)) if m.contains("worktree")),
        "{result:?}"
    );
    // A directory that is not inside the worktree.
    req.worktree = Some(ChangeTarget {
        worktree: root.join("worktrees/0123456789abcdef/run-1"),
        cwd: project_root(&plain),
    });
    assert!(matches!(
        backend.turn(&req, &go),
        Err(BackendError::Failed(_))
    ));
    let result = backend.turn(&request("run-2", RunKind::Change, Scope::Global, 0), &go);
    assert!(matches!(result, Err(BackendError::Failed(_))), "{result:?}");
    assert_eq!(fake.w().attempts, 0);
    assert!(!root.join("runs/run-1").exists());
}

/// A directory that is lexically inside the worktree but reached through
/// a link to elsewhere is not inside it: nothing starts, so neither the
/// pane's cwd, `NOA_EMBER_WORKTREE` nor codex's `-C` names it.
#[test]
fn a_change_directory_through_a_link_out_of_the_worktree_is_refused() {
    let (_temp, root) = root();
    let fake = Fake::new();
    let backend = backend(&fake, &root);
    let (_project_dir, scope, _repo) = git_project();
    let mut req = change("run-1", &scope, &root);
    let target = req.worktree.clone().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(elsewhere.path(), target.worktree.join("sub")).unwrap();
    req.worktree = Some(ChangeTarget {
        cwd: target.worktree.join("sub"),
        worktree: target.worktree.clone(),
    });
    let result = backend.turn(&req, &AtomicBool::new(false));
    assert!(
        matches!(&result, Err(BackendError::Failed(m)) if m.contains("worktree")),
        "{result:?}"
    );
    assert_eq!(fake.w().attempts, 0);
    assert!(!root.join("runs/run-1").exists());
}

#[test]
fn a_reply_that_breaks_the_contract_fails_and_closes_the_float() {
    let (_temp, root) = root();
    let fake = Fake::new();
    fake.w().agent = Agent::Invalid;
    let backend = backend(&fake, &root);
    let result = backend.turn(
        &request("run-1", RunKind::Document, Scope::Global, 0),
        &AtomicBool::new(false),
    );
    assert!(matches!(result, Err(BackendError::Failed(m)) if m.contains("形式")));
    assert_eq!(fake.w().closed.len(), 1);
}

/// The folder trust prompt of claude and agy is answered in Ember's own
/// directory and in the user's project alike.
#[test]
fn trust_prompts_are_answered_in_the_project_too() {
    for (agent, prompt) in [
        (AgentKind::Claude, CLAUDE_TRUST),
        (AgentKind::Agy, AGY_TRUST),
    ] {
        let (_temp, root) = root();
        let (_project_dir, project) = project();
        let fake = Fake::new();
        fake.w().trust_prompt = Some(prompt);
        let backend = backend(&fake, &root);
        let go = AtomicBool::new(false);
        for (n, scope) in [Scope::Global, project].into_iter().enumerate() {
            let mut request = request(&format!("run-{n}"), RunKind::Document, scope, 0);
            request.plan = Plan::resolve(agent, RunKind::Document);
            let done = backend.turn(&request, &go);
            assert!(done.is_ok(), "{agent:?} run-{n}: {done:?}");
            let pane = fake.w().spawned[n].0;
            assert_eq!(
                fake.typed(pane)[0],
                "\r",
                "{agent:?} run-{n}: the trust prompt was answered"
            );
        }
    }
}

#[test]
fn any_other_first_run_dialog_needs_attention_and_is_never_answered() {
    let (_temp, root) = root();
    let fake = Fake::new();
    // agy's per-directory trust prompt (or claude --restricted onboarding).
    fake.w().dialog = Some(("question", "Trust this directory?"));
    let backend = backend(&fake, &root);
    let started = fake.now();
    let result = backend.turn(
        &request("run-1", RunKind::Research, Scope::Global, 0),
        &AtomicBool::new(false),
    );
    let pane = fake.w().spawned[0].0;
    assert!(
        matches!(&result, Err(BackendError::Failed(m))
            if m.starts_with("要確認") && m.contains(&format!("ペイン {pane}")) && m.contains("Trust this directory?")),
        "{result:?}"
    );
    assert!(fake.typed(pane).is_empty(), "nothing typed into a dialog");
    assert!(fake.w().closed.is_empty(), "the pane stays for the user");
    assert!(
        fake.now() - started < 10_000,
        "it does not wait for a timeout"
    );
}

#[test]
fn a_dialog_during_the_turn_makes_the_run_uncertain_with_its_pane() {
    let (_temp, root) = root();
    let fake = Fake::new();
    fake.w().dialog_on_submit = true;
    let backend = backend(&fake, &root);
    let result = backend.turn(
        &request("run-1", RunKind::Conversation, Scope::Global, 0),
        &AtomicBool::new(false),
    );
    let pane = fake.w().spawned[0].0;
    assert!(
        matches!(&result, Err(BackendError::Uncertain(m)) if m.starts_with("要確認") && m.contains(&format!("ペイン {pane}"))),
        "{result:?}"
    );
    // The next message does not reuse the pane waiting on a dialog.
    fake.w().dialog_on_submit = false;
    backend
        .turn(
            &request("run-2", RunKind::Conversation, Scope::Global, 0),
            &AtomicBool::new(false),
        )
        .unwrap();
    assert_eq!(fake.w().spawned.len(), 2);
}

#[test]
fn a_turn_that_changed_the_project_is_not_a_success() {
    let (_temp, root) = root();
    let (_project_dir, project) = project();
    let dir = project_root(&project);
    std::fs::write(dir.join("kept.txt"), "kept").unwrap();
    let fake = Fake::new();
    fake.w().touch_on_submit = Some(dir.join("written.txt"));
    let backend = backend(&fake, &root);
    let result = backend.turn(
        &request("run-1", RunKind::Document, project.clone(), 0),
        &AtomicBool::new(false),
    );
    assert!(
        matches!(&result, Err(BackendError::Failed(m))
            if m.starts_with("要確認") && m.contains("written.txt") && !m.contains("kept.txt") && m.contains("返答は保存していません")),
        "{result:?}"
    );
    // An untouched project passes.
    fake.w().touch_on_submit = None;
    assert!(
        backend
            .turn(
                &request("run-2", RunKind::Document, project, 0),
                &AtomicBool::new(false)
            )
            .is_ok()
    );
}

#[test]
fn a_git_project_changed_during_a_codex_turn_names_the_paths() {
    let (_temp, root) = root();
    let (_project_dir, project) = project();
    let dir = project_root(&project);
    let git = |args: &[&str]| {
        assert!(
            std::process::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com", "-C"])
                .arg(&dir)
                .args(args)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .unwrap()
                .success()
        )
    };
    git(&["init", "-q", "--template="]);
    std::fs::write(dir.join("main.go"), "package main").unwrap();
    git(&["add", "main.go"]);
    git(&["commit", "-q", "-m", "init"]);
    let fake = Fake::new();
    fake.w().touch_on_submit = Some(dir.join("main.go"));
    let backend = backend(&fake, &root);
    let mut request = request("run-1", RunKind::Research, project, 0);
    request.plan = Plan::resolve(AgentKind::Codex, RunKind::Research);
    let result = backend.turn(&request, &AtomicBool::new(false));
    assert!(
        matches!(&result, Err(BackendError::Failed(m)) if m.contains("main.go")),
        "{result:?}"
    );
    let w = fake.w();
    // codex runs in its run's area and reads the project by path.
    assert_eq!(w.spawned[0].1.cwd, root.join("work/t1/run-1"));
}

#[test]
fn the_brief_is_pasted_without_a_timeline_header_and_names_the_project() {
    let (_temp, root) = root();
    let (_project_dir, project) = project();
    let fake = Fake::new();
    let backend = backend(&fake, &root);
    let done = backend
        .turn(
            &request("run-1", RunKind::Document, project.clone(), 0),
            &AtomicBool::new(false),
        )
        .unwrap();
    let typed = fake.typed(done.pane_id.unwrap());
    assert!(!typed[0].contains("noa-timeline"), "{typed:?}");
    assert!(typed[0].starts_with("Ember"));
    let brief: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("runs/run-1/brief.json")).unwrap())
            .unwrap();
    assert_eq!(
        brief["project_root"],
        project_root(&project).display().to_string()
    );
}

#[test]
fn run_directories_never_live_in_a_temporary_directory() {
    assert!(super::check_data_dir(Path::new("/tmp/ember")).is_err());
    assert!(super::check_data_dir(Path::new("/private/tmp/ember")).is_err());
    let temp = tempfile::tempdir().unwrap();
    if std::env::var_os("TMPDIR").is_some() {
        assert!(super::check_data_dir(temp.path()).is_err());
        // Not made yet, as on the first start: it cannot be resolved.
        assert!(super::check_data_dir(&temp.path().join("not-yet/ember")).is_err());
    }
    assert!(
        super::check_data_dir(Path::new(
            "/Users/someone/Library/Application Support/noa/ember"
        ))
        .is_ok()
    );
}

#[test]
fn shutdown_closes_the_conversation_panes() {
    let (_temp, root) = root();
    let fake = Fake::new();
    let backend = backend(&fake, &root);
    let done = backend
        .turn(
            &request("run-1", RunKind::Conversation, Scope::Global, 0),
            &AtomicBool::new(false),
        )
        .unwrap();
    backend.shutdown();
    assert_eq!(fake.w().closed, [done.pane_id.unwrap()]);
}

#[test]
fn a_restarted_backend_takes_back_embers_board() {
    let (_temp, root) = root();
    let fake = Fake::new();
    backend(&fake, &root)
        .turn(
            &request("run-1", RunKind::Conversation, Scope::Global, 0),
            &AtomicBool::new(false),
        )
        .unwrap();
    // A new service: its conversation pane is not reused, but the board is.
    backend(&fake, &root)
        .turn(
            &request("run-2", RunKind::Conversation, Scope::Global, 0),
            &AtomicBool::new(false),
        )
        .unwrap();
    let w = fake.w();
    assert_eq!(w.boards.len(), 1);
    assert_eq!(w.spawned.len(), 2);
}

#[test]
fn refresh_reports_the_probe_in_the_background() {
    let (_temp, root) = root();
    let fake = Fake::new();
    let backend = NoaAgentBackend::with(
        root,
        fake.clone(),
        fake,
        Arc::new(|| Readiness {
            noa: NoaStatus::ServerOff,
            detail: None,
            agents: Some(vec![AgentKind::Codex]),
        }),
    );
    assert_eq!(backend.readiness().noa, NoaStatus::Checking);
    backend.refresh();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while backend.readiness().noa != NoaStatus::ServerOff {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    let readiness = backend.readiness();
    assert!(!readiness.ready_for(AgentKind::Codex));
    assert!(
        readiness
            .guidance(AgentKind::Codex)
            .contains("server-enable = true")
    );
}

// ---- review round 2 regressions ----

fn git_init(dir: &Path) {
    for args in [
        &["init", "-q", "--template="][..],
        &["add", "-A"],
        &["commit", "-q", "--allow-empty", "-m", "init"],
    ] {
        assert!(
            std::process::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com", "-C"])
                .arg(dir)
                .args(args)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .unwrap()
                .success()
        );
    }
}

/// Review #1: two runs at once each get their own text, and a T0 pane's
/// writable area holds neither another run's reply nor any brief.
#[test]
fn two_concurrent_runs_each_take_their_own_reply() {
    let (_temp, root) = root();
    let fake = Fake::new();
    fake.w().answer = None; // each reply carries its pane's label
    let backend = Arc::new(backend(&fake, &root));
    let chat = {
        let backend = backend.clone();
        std::thread::spawn(move || {
            backend.turn(
                &request("run-a", RunKind::Conversation, Scope::Global, 0),
                &AtomicBool::new(false),
            )
        })
    };
    let doc = {
        let backend = backend.clone();
        std::thread::spawn(move || {
            backend.turn(
                &request("run-b", RunKind::Document, Scope::Global, 0),
                &AtomicBool::new(false),
            )
        })
    };
    let chat = chat.join().unwrap().unwrap();
    let doc = doc.join().unwrap().unwrap();
    assert_eq!(chat.text, "ember:personal:conversation");
    assert_eq!(doc.text, "ember:personal:document");
    let w = fake.w();
    let t0 = w
        .spawned
        .iter()
        .find(|(_, s)| s.label.ends_with(":conversation"))
        .map(|(_, s)| area_of(s))
        .unwrap();
    assert!(!root.join("work/t1/run-b").starts_with(&t0));
    assert!(!root.join("runs").starts_with(&t0));
    assert!(!t0.starts_with(root.join("runs")));
}

/// Review #1: a well-formed reply with another turn's nonce is never taken.
#[test]
fn a_reply_with_another_turns_nonce_is_rejected() {
    let (_temp, root) = root();
    let fake = Fake::new();
    fake.w().agent = Agent::ForeignReply;
    let backend = backend(&fake, &root);
    let result = backend.turn(
        &request("run-b", RunKind::Document, Scope::Global, 0),
        &AtomicBool::new(false),
    );
    assert!(
        matches!(&result, Err(BackendError::Failed(m)) if m.contains("識別子")),
        "{result:?}"
    );
}

/// Review #1: a reply left at the path by an earlier attempt is removed
/// before the turn, so it cannot be taken while the agent still works.
#[test]
fn a_stale_reply_at_the_path_is_not_taken() {
    let (_temp, root) = root();
    let area = root.join("work/t1/run-1");
    std::fs::create_dir_all(&area).unwrap();
    let stale = area.join("reply-run-1.json");
    std::fs::write(&stale, r#"{"schema":1,"nonce":"x","text":"stale"}"#).unwrap();
    let fake = Fake::new();
    fake.w().agent = Agent::Silent;
    let backend = backend(&fake, &root);
    let result = backend.turn(
        &request("run-1", RunKind::Document, Scope::Global, 0),
        &AtomicBool::new(false),
    );
    assert!(
        matches!(result, Err(BackendError::Uncertain(_))),
        "{result:?}"
    );
}

/// Review #2: a reply written while the agent keeps working is not a
/// success until the turn ends, and a change made after it is caught.
#[test]
fn a_change_made_after_the_reply_but_before_the_turn_ends_is_caught() {
    let (_temp, root) = root();
    let (_project_dir, project) = project();
    let dir = project_root(&project);
    let fake = Fake::new();
    {
        let mut w = fake.w();
        w.agent = Agent::ReplyThenWork(5_000);
        w.touch_on_submit = Some(dir.join("late.txt"));
    }
    let backend = backend(&fake, &root);
    let result = backend.turn(
        &request("run-1", RunKind::Conversation, project, 0),
        &AtomicBool::new(false),
    );
    assert!(
        matches!(&result, Err(BackendError::Failed(m)) if m.starts_with("要確認") && m.contains("late.txt")),
        "{result:?}"
    );
}

/// A reply taken while the agent keeps working is not a success when its
/// pane closes (or Noa restarts) before the agent reports the end.
#[test]
fn a_pane_that_closes_after_the_reply_but_before_the_end_is_uncertain() {
    let (_temp, root) = root();
    let fake = Fake::new();
    {
        let mut w = fake.w();
        w.agent = Agent::ReplyThenWork(5_000);
        w.vanish_later = true;
    }
    let backend = backend(&fake, &root);
    let result = backend.turn(
        &request("run-1", RunKind::Document, Scope::Global, 0),
        &AtomicBool::new(false),
    );
    assert!(
        matches!(&result, Err(BackendError::Uncertain(m)) if m.contains("閉じた")),
        "{result:?}"
    );
}

/// The reply the agent leaves when its turn ends is the one taken, not a
/// draft it wrote first and replaced.
#[test]
fn a_reply_rewritten_before_the_turn_ends_is_taken_as_rewritten() {
    let (_temp, root) = root();
    let fake = Fake::new();
    {
        let mut w = fake.w();
        w.agent = Agent::ReplyThenWork(5_000);
        w.answer = Some("DRAFT".into());
        w.rewrite_later = Some("FINAL".into());
    }
    let backend = backend(&fake, &root);
    let done = backend
        .turn(
            &request("run-1", RunKind::Document, Scope::Global, 0),
            &AtomicBool::new(false),
        )
        .unwrap();
    assert_eq!(done.text, "FINAL");
}

/// Review #2: the comparison also covers a turn that ended badly.
#[test]
fn a_failed_turn_that_changed_the_project_is_reported_with_the_paths() {
    let (_temp, root) = root();
    let (_project_dir, project) = project();
    let dir = project_root(&project);
    let fake = Fake::new();
    {
        let mut w = fake.w();
        w.agent = Agent::Invalid;
        w.touch_on_submit = Some(dir.join("edited.txt"));
    }
    let backend = backend(&fake, &root);
    let result = backend.turn(
        &request("run-1", RunKind::Document, project, 0),
        &AtomicBool::new(false),
    );
    assert!(
        matches!(&result, Err(BackendError::Failed(m)) if m.starts_with("要確認") && m.contains("edited.txt") && m.contains("元の結果")),
        "{result:?}"
    );
}

/// Review #3: a project that cannot be compared in full is not sent.
#[test]
fn a_project_that_cannot_be_compared_in_full_is_refused_before_any_pane() {
    let (_temp, root) = root();
    let (_project_dir, project) = project();
    let dir = project_root(&project);
    std::fs::write(dir.join("tracked.txt"), "x").unwrap();
    git_init(&dir);
    std::fs::remove_file(dir.join("tracked.txt")).unwrap();
    let fifo = std::ffi::CString::new(dir.join("tracked.txt").display().to_string()).unwrap();
    // SAFETY: mkfifo only creates a FIFO at this NUL-terminated path.
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    let fake = Fake::new();
    let backend = backend(&fake, &root);
    let result = backend.turn(
        &request("run-1", RunKind::Document, project, 0),
        &AtomicBool::new(false),
    );
    assert!(
        matches!(&result, Err(BackendError::Failed(m)) if m.contains("完全には検査できない")),
        "{result:?}"
    );
    assert_eq!(fake.w().attempts, 0, "no pane is opened");
}

/// Review #5: after Noa restarts, the old pane numbers belong to other
/// panes; nothing is typed into them and no remembered pane is reused.
#[test]
fn a_restarted_noa_is_never_sent_input_for_a_remembered_pane() {
    let (_temp, root) = root();
    let fake = Fake::new();
    let stop = Arc::new(AtomicBool::new(false));
    {
        let mut w = fake.w();
        w.agent = Agent::Silent;
        w.drop_link_on_submit = true;
        w.relink_after = Some(2_000);
        w.restart_on_relink = true;
        w.cancel_on_submit = Some(stop.clone());
    }
    let backend = backend(&fake, &root);
    let result = backend.turn(
        &request("run-1", RunKind::Conversation, Scope::Global, 0),
        &stop,
    );
    assert!(result.is_err());
    // Pane 100 was ours before the restart and is another worker's now:
    // it got the brief and its Enter, and no Ctrl-C afterwards.
    assert_eq!(fake.typed(100), [fake.typed(100)[0].clone(), "\r".into()]);
    {
        let mut w = fake.w();
        w.agent = Agent::Reply;
        w.drop_link_on_submit = false;
    }
    let next = backend
        .turn(
            &request("run-2", RunKind::Conversation, Scope::Global, 0),
            &AtomicBool::new(false),
        )
        .unwrap();
    assert_ne!(next.pane_id, Some(100));
    assert_eq!(fake.typed(100).len(), 2);
}

/// Review #6: a pane with a shell in the foreground gets nothing typed.
#[test]
fn a_pane_with_a_shell_in_the_foreground_gets_no_input() {
    let (_temp, root) = root();
    let fake = Fake::new();
    fake.w().shell_panes = true;
    let backend = backend(&fake, &root);
    let result = backend.turn(
        &request("run-1", RunKind::Document, Scope::Global, 0),
        &AtomicBool::new(false),
    );
    assert!(
        matches!(&result, Err(BackendError::Failed(m)) if m.starts_with("要確認")),
        "{result:?}"
    );
    assert!(fake.w().typed.is_empty());
}

/// Review #7: a stop that arrives with the reply is decided first; with
/// the turn already over, the reply is discarded without a Ctrl-C.
#[test]
fn a_stop_with_the_reply_in_the_same_poll_wins_and_keeps_the_guard() {
    let (_temp, root) = root();
    let fake = Fake::new();
    let stop = Arc::new(AtomicBool::new(false));
    fake.w().cancel_on_submit = Some(stop.clone());
    let backend = backend(&fake, &root);
    let result = backend.turn(
        &request("run-1", RunKind::Conversation, Scope::Global, 0),
        &stop,
    );
    assert_eq!(result, Err(BackendError::Canceled));
    let pane = fake.w().spawned[0].0;
    assert!(!fake.typed(pane).contains(&"\x03".to_owned()));
    // With a project change, the stop does not hide it.
    let (_project_dir, project) = project();
    let stop = Arc::new(AtomicBool::new(false));
    {
        let mut w = fake.w();
        w.cancel_on_submit = Some(stop.clone());
        w.touch_on_submit = Some(project_root(&project).join("x.txt"));
    }
    let result = backend.turn(&request("run-2", RunKind::Conversation, project, 0), &stop);
    assert!(
        matches!(&result, Err(BackendError::Failed(m)) if m.contains("x.txt") && m.contains("停止済み")),
        "{result:?}"
    );
}

/// Review #8: a paste that landed but whose answer was lost is never
/// resent, and the pane is retired.
#[test]
fn a_paste_with_an_unknown_outcome_is_not_resent_and_its_pane_is_retired() {
    let (_temp, root) = root();
    let fake = Fake::new();
    fake.w().paste_lands_then_link_drops = true;
    let backend = backend(&fake, &root);
    let result = backend.turn(
        &request("run-1", RunKind::Conversation, Scope::Global, 0),
        &AtomicBool::new(false),
    );
    assert!(
        matches!(&result, Err(BackendError::Uncertain(m)) if m.contains("再送していません")),
        "{result:?}"
    );
    let first = fake.w().spawned[0].0;
    assert_eq!(fake.pastes(first), 1);
    let next = backend
        .turn(
            &request("run-2", RunKind::Conversation, Scope::Global, 0),
            &AtomicBool::new(false),
        )
        .unwrap();
    assert_ne!(next.pane_id, Some(first), "the retired pane is not reused");
    assert_eq!(fake.pastes(first), 1);
}

/// Review #11: a reused T0 pane that stays busy does not hold the lane
/// forever; it is given up and retired.
#[test]
fn a_t0_pane_that_stays_busy_is_given_up_and_retired() {
    let (_temp, root) = root();
    let fake = Fake::new();
    let backend = backend(&fake, &root);
    let go = AtomicBool::new(false);
    let first = backend
        .turn(
            &request("run-1", RunKind::Conversation, Scope::Global, 0),
            &go,
        )
        .unwrap()
        .pane_id
        .unwrap();
    fake.report(first, "running");
    let started = fake.now();
    let result = backend.turn(
        &request("run-2", RunKind::Conversation, Scope::Global, 0),
        &go,
    );
    assert!(
        matches!(&result, Err(BackendError::Failed(m)) if m.starts_with("要確認")),
        "{result:?}"
    );
    assert!(fake.now() - started < 5 * 60_000);
    let next = backend
        .turn(
            &request("run-3", RunKind::Conversation, Scope::Global, 0),
            &go,
        )
        .unwrap();
    assert_ne!(next.pane_id, Some(first));
}

/// Review #12: Ember's board is found again from the store, even empty,
/// and another tab whose child happens to carry an `ember:` label is not
/// taken for it.
#[test]
fn the_recorded_board_is_taken_back_and_no_other_tab_is() {
    let (_temp, root) = root();
    let fake = Fake::new();
    {
        let mut w = fake.w();
        w.insert(950, "board:950", None);
        w.insert(951, "ember:other:document", Some(950));
    }
    backend(&fake, &root)
        .turn(
            &request("run-1", RunKind::Document, Scope::Global, 0),
            &AtomicBool::new(false),
        )
        .unwrap();
    let ours = fake.w().boards[0].0;
    assert_ne!(ours, 950);
    // The T1 float closed: the board is empty when the next service starts.
    assert!(!fake.w().panes.values().any(|p| p.parent == Some(ours)));
    backend(&fake, &root)
        .turn(
            &request("run-2", RunKind::Document, Scope::Global, 0),
            &AtomicBool::new(false),
        )
        .unwrap();
    let w = fake.w();
    assert_eq!(w.boards.len(), 1, "the empty board was taken back");
    assert_eq!(
        w.floats.iter().map(|(_, b)| *b).collect::<Vec<_>>(),
        [ours, ours]
    );
}

/// Review #14: the folder-trust answer is only for claude.
#[test]
fn another_agent_showing_the_trust_text_gets_no_answer() {
    let (_temp, root) = root();
    let fake = Fake::new();
    fake.w().trust_prompt = Some(CLAUDE_TRUST);
    let backend = backend(&fake, &root);
    let mut request = request("run-1", RunKind::Document, Scope::Global, 0);
    request.plan = Plan::resolve(AgentKind::Codex, RunKind::Document);
    let result = backend.turn(&request, &AtomicBool::new(false));
    assert!(
        matches!(&result, Err(BackendError::Failed(m)) if m.starts_with("要確認")),
        "{result:?}"
    );
    let pane = fake.w().spawned[0].0;
    assert!(fake.typed(pane).is_empty());
}

// ---- T2: change runs ----

/// A Git project with one commit, and the scope for it.
fn git_project() -> (tempfile::TempDir, Scope, PathBuf) {
    let (temp, root) = super::worktree::tests::repo();
    (
        temp,
        Scope::Project {
            root: root.display().to_string(),
        },
        root,
    )
}

/// A change request in the worktree the service would have made for it, in
/// Ember's store `store`.
fn change(id: &str, scope: &Scope, store: &Path) -> CompletionRequest {
    let mut req = request(id, RunKind::Change, scope.clone(), 0);
    let repo = super::worktree::repository(&project_root(scope)).unwrap();
    let made =
        super::worktree::create(&repo, &super::worktree::path_for(store, &repo, id)).unwrap();
    req.worktree = Some(ChangeTarget {
        cwd: made.path.join(&repo.subdir),
        worktree: made.path,
    });
    req
}

/// D9 + D6 + D8 + review 2 #9: the pane starts in the scope's directory
/// inside the run's worktree, on the change board; the brief names both.
#[test]
fn a_change_run_works_in_its_directory_of_the_worktree_on_the_change_board() {
    let (_temp, root) = root();
    let (_repo, _, repo) = git_project();
    std::fs::create_dir(repo.join("packages")).unwrap();
    std::fs::write(repo.join("packages/README.md"), "a").unwrap();
    super::worktree::tests::git_in(&repo, &["add", "packages"]);
    super::worktree::tests::git_in(&repo, &["commit", "-q", "-m", "packages"]);
    let scope = Scope::Project {
        root: repo.join("packages").display().to_string(),
    };
    let fake = Fake::new();
    let req = change("run-c1", &scope, &root);
    let target = req.worktree.clone().unwrap();
    assert_eq!(target.cwd, target.worktree.join("packages"));
    fake.w().touch_on_submit = Some(target.cwd.join("added.txt"));
    let backend = backend(&fake, &root);
    let outcome = Backend::complete(&backend, &req, &AtomicBool::new(false));
    assert!(!outcome.may_still_run);
    let done = outcome.result.unwrap();
    assert_eq!(done.setup, AgentSetup::new("opus", "high"));
    assert_eq!(done.delegate, None);
    assert!(target.cwd.join("added.txt").is_file());
    let w = fake.w();
    let (pane, spec) = &w.spawned[0];
    assert_eq!(spec.cwd, target.cwd);
    assert_eq!(
        spec.label,
        crate::agent::pane::label(&scope, RunKind::Change)
    );
    assert!(spec.argv[4].contains("--permission-mode auto"));
    assert!(
        spec.env
            .contains(&(WORKTREE_VAR.to_owned(), target.cwd.display().to_string()))
    );
    assert_eq!(area_of(spec), root.join("work/t2/run-c1"));
    assert_eq!(w.boards.len(), 1);
    assert!(w.boards[0].2, "the change board auto-approves");
    assert_eq!(w.floats, [(*pane, w.boards[0].0)]);
    assert_eq!(w.closed, [*pane], "the float closes with its run");
    drop(w);
    let brief: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("runs/run-c1/brief.json")).unwrap())
            .unwrap();
    assert_eq!(brief["worktree"], target.worktree.display().to_string());
    assert_eq!(brief["working_directory"], target.cwd.display().to_string());
    assert_eq!(brief["tier"], "change");
    // The user's checkout shows nothing of it.
    let status = std::process::Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args(["status", "--porcelain", "--ignored"])
        .output()
        .unwrap();
    assert!(status.stdout.is_empty(), "{status:?}");
}

/// D6: the change board is opened once, with auto approval, and only for
/// T2; T0/T1 stay on the read board.
#[test]
fn the_change_board_is_opened_once_with_auto_approve() {
    let (_temp, root) = root();
    let (_repo, scope, _) = git_project();
    let fake = Fake::new();
    let backend = backend(&fake, &root);
    let go = AtomicBool::new(false);
    backend
        .turn(&request("run-1", RunKind::Document, Scope::Global, 0), &go)
        .unwrap();
    backend.turn(&change("run-2", &scope, &root), &go).unwrap();
    backend.turn(&change("run-3", &scope, &root), &go).unwrap();
    backend
        .turn(&request("run-4", RunKind::Research, Scope::Global, 0), &go)
        .unwrap();
    let w = fake.w();
    let read: Vec<_> = w.boards.iter().filter(|b| !b.2).collect();
    let changes: Vec<_> = w.boards.iter().filter(|b| b.2).collect();
    assert_eq!((read.len(), changes.len()), (1, 1), "{:?}", w.boards);
    let on = |board: u64| w.floats.iter().filter(|(_, b)| *b == board).count();
    assert_eq!(on(changes[0].0), 2);
    assert_eq!(on(read[0].0), 2);
    drop(w);
    // A new service takes the recorded change board back.
    drop(backend);
    super::tests::backend(&fake, &root)
        .turn(&change("run-5", &scope, &root), &go)
        .unwrap();
    assert_eq!(fake.w().boards.iter().filter(|b| b.2).count(), 1);
}

/// A conversation pane is handed the next message only while Noa confirms
/// that its board's auto approval is still off: once the user turns it on,
/// or Noa cannot say, the pane is closed and the conversation goes on in a
/// new pane on a read board without it.
#[test]
fn a_t0_pane_on_a_board_that_now_auto_approves_is_not_reused() {
    for unknown in [false, true] {
        let (_temp, root) = root();
        let fake = Fake::new();
        let backend = backend(&fake, &root);
        let go = AtomicBool::new(false);
        let say = |id: &str| {
            backend
                .turn(&request(id, RunKind::Conversation, Scope::Global, 0), &go)
                .unwrap()
                .pane_id
                .unwrap()
        };
        let first = say("run-1");
        let board = fake.w().boards[0].0;
        if unknown {
            fake.w().approval_unknown = true;
        } else {
            fake.w().boards[0].2 = true;
        }
        let second = say("run-2");
        assert_ne!(second, first, "unknown: {unknown}");
        assert_eq!(fake.pastes(first), 1, "unknown: {unknown}");
        let w = fake.w();
        assert!(w.closed.contains(&first), "unknown: {unknown}");
        let (_, on) = *w.floats.iter().find(|(f, _)| *f == second).unwrap();
        assert_ne!(on, board, "unknown: {unknown}");
        assert!(
            w.boards.iter().any(|b| b.0 == on && !b.2),
            "the new board does not auto-approve: {:?}",
            w.boards
        );
    }
}

/// Review 2 #12: a board whose auto approval was toggled, or that Noa does
/// not report, gets no new float: a new board with the right setting is
/// opened, and the old one is closed only when nothing is left on it.
#[test]
fn a_toggled_or_unconfirmed_board_is_never_reused() {
    let (_temp, root) = root();
    let (_repo, scope, _) = git_project();
    let fake = Fake::new();
    let go = AtomicBool::new(false);
    let backend = backend(&fake, &root);
    backend.turn(&change("run-1", &scope, &root), &go).unwrap();
    backend
        .turn(&request("run-2", RunKind::Document, Scope::Global, 0), &go)
        .unwrap();
    let (change_board, read_board) = {
        let w = fake.w();
        (w.boards[0].0, w.boards[1].0)
    };
    // The user turns the change board's auto approval off and the read
    // board's on.
    fake.w().boards[0].2 = false;
    fake.w().boards[1].2 = true;
    backend.turn(&change("run-3", &scope, &root), &go).unwrap();
    backend
        .turn(&request("run-4", RunKind::Document, Scope::Global, 0), &go)
        .unwrap();
    {
        let w = fake.w();
        assert_eq!(w.boards.len(), 4, "{:?}", w.boards);
        assert!(w.boards[2].2, "a new change board auto-approves");
        assert!(!w.boards[3].2, "a new read board does not");
        let boards_used: Vec<u64> = w.floats.iter().map(|(_, b)| *b).collect();
        assert_eq!(
            boards_used,
            [change_board, read_board, w.boards[2].0, w.boards[3].0]
        );
        // The old boards were empty: closed.
        assert!(w.closed.contains(&change_board) && w.closed.contains(&read_board));
    }
    // After a restart, a recorded board whose setting changed is not
    // taken back.
    fake.w().boards[2].2 = false;
    drop(backend);
    super::tests::backend(&fake, &root)
        .turn(&change("run-5", &scope, &root), &go)
        .unwrap();
    assert_eq!(fake.w().boards.len(), 5);
    assert!(fake.w().boards[4].2);

    // Noa that does not report the setting: a new board every time; one
    // that still holds a pane left for the user stays open.
    fake.w().approval_unknown = true;
    let backend = super::tests::backend(&fake, &root);
    fake.w().dialog = Some(("question", "Trust this directory?"));
    assert!(
        backend
            .turn(&request("run-6", RunKind::Research, Scope::Global, 0), &go)
            .is_err()
    );
    fake.w().dialog = None;
    let held_board = fake.w().boards.last().unwrap().0;
    backend
        .turn(&request("run-7", RunKind::Research, Scope::Global, 0), &go)
        .unwrap();
    let w = fake.w();
    assert_ne!(w.boards.last().unwrap().0, held_board);
    assert!(!w.closed.contains(&held_board), "its pane is the user's");
}

/// D9 guard: during a T2 turn only the worktree may change; a change to
/// the user's own checkout is 要確認.
#[test]
fn a_change_to_the_main_checkout_during_a_t2_turn_trips_the_guard() {
    let (_temp, root) = root();
    let (_repo, scope, repo) = git_project();
    let fake = Fake::new();
    fake.w().touch_on_submit = Some(repo.join("tracked.txt"));
    let backend = backend(&fake, &root);
    let result = backend.turn(&change("run-c", &scope, &root), &AtomicBool::new(false));
    assert!(
        matches!(&result, Err(BackendError::Failed(m))
            if m.starts_with("要確認") && m.contains("tracked.txt") && m.contains("worktree の外")),
        "{result:?}"
    );
}

/// The folder-trust answer covers the directory Ember made for this run,
/// and nothing else: a pane whose cwd is not that directory gets no key.
#[test]
fn claudes_trust_prompt_is_answered_only_in_the_directory_ember_started() {
    let (_temp, root) = root();
    let (_repo, scope, repo) = git_project();
    let fake = Fake::new();
    fake.w().trust_prompt = Some(CLAUDE_TRUST);
    let backend = backend(&fake, &root);
    let go = AtomicBool::new(false);
    let done = backend.turn(&change("run-1", &scope, &root), &go).unwrap();
    let typed = fake.typed(done.pane_id.unwrap());
    assert_eq!(typed[0], "\r", "the trust prompt was answered: {typed:?}");

    // The same prompt in a pane that is not in Ember's worktree.
    fake.w().cwd_override = Some(repo.display().to_string());
    let result = backend.turn(&change("run-2", &scope, &root), &go);
    let pane = fake.w().spawned[1].0;
    assert!(
        matches!(&result, Err(BackendError::Failed(m)) if m.starts_with("要確認")),
        "{result:?}"
    );
    assert!(fake.typed(pane).is_empty());
}

/// Review 2 #7: a turn whose end is not confirmed says its agent may still
/// run, and the backend reports its pane gone only once it is.
#[test]
fn a_turn_left_running_is_reported_until_its_pane_is_gone() {
    let (_temp, root) = root();
    let (_repo, scope, _) = git_project();
    let fake = Fake::new();
    fake.w().dialog_on_submit = true;
    let backend = backend(&fake, &root);
    let go = AtomicBool::new(false);
    let outcome = Backend::complete(&backend, &change("run-1", &scope, &root), &go);
    assert!(
        matches!(&outcome.result, Err(BackendError::Uncertain(m)) if m.starts_with("要確認")),
        "{outcome:?}"
    );
    assert!(outcome.may_still_run);
    let pane = fake.w().spawned[0].0;
    let ids = ["run-1".to_owned(), "run-unknown".to_owned()];
    assert!(backend.gone(&ids).is_empty(), "its pane is still open");
    fake.w().remove(pane);
    assert_eq!(backend.gone(&ids), ["run-1"]);

    // A turn whose end was confirmed never was left running.
    fake.w().dialog_on_submit = false;
    let outcome = Backend::complete(&backend, &change("run-2", &scope, &root), &go);
    assert!(outcome.result.is_ok() && !outcome.may_still_run);
}

/// A held run's pane that closes while the link is down is still seen gone
/// once Noa is back, with no other turn to reconnect: `gone` (and
/// `focusable`) retry the link themselves, never before the backoff.
#[test]
fn a_held_run_is_released_after_the_link_comes_back() {
    let (_temp, root) = root();
    let (_repo, scope, _) = git_project();
    let fake = Fake::new();
    fake.w().dialog_on_submit = true;
    let backend = backend(&fake, &root);
    let go = AtomicBool::new(false);
    let outcome = Backend::complete(&backend, &change("run-1", &scope, &root), &go);
    assert!(outcome.may_still_run, "{outcome:?}");
    let pane = fake.w().spawned[0].0;
    let ids = ["run-1".to_owned()];
    assert_eq!(backend.focusable(), ["run-1"]);

    // The link drops, and the pane closes while it is down.
    fake.w().up = false;
    assert!(backend.gone(&ids).is_empty());
    fake.w().panes.remove(&pane);
    let attempts = fake.w().attempts;
    assert!(backend.gone(&ids).is_empty());
    assert!(backend.focusable().is_empty());
    assert_eq!(
        fake.w().attempts,
        attempts,
        "not retried before the backoff"
    );

    // Noa is back: past the backoff the link is retried and the run's pane
    // is found gone.
    fake.w().up = true;
    fake.w().now += 10_000;
    assert_eq!(backend.gone(&ids), ["run-1"]);
    assert!(fake.w().attempts > attempts, "the backend reconnected");
}

/// A run at 要確認 whose pane stays open can be brought forward again once
/// a dropped link is back, without another turn reconnecting it.
#[test]
fn a_pane_is_focusable_again_after_the_link_comes_back() {
    let (_temp, root) = root();
    let fake = Fake::new();
    fake.w().dialog = Some(("question", "Trust this directory?"));
    let backend = backend(&fake, &root);
    let go = AtomicBool::new(false);
    let _ = backend.turn(&request("run-1", RunKind::Research, Scope::Global, 0), &go);
    assert_eq!(backend.focusable(), ["run-1"]);
    fake.w().up = false;
    assert!(backend.focusable().is_empty());
    fake.w().up = true;
    fake.w().now += 10_000;
    assert_eq!(backend.focusable(), ["run-1"]);
}

/// FocusRun: a run's pane is brought forward only while it is the same
/// pane (same instance and surface); a closed pane, a number reused by
/// another surface, or a restarted Noa is refused and nothing is focused.
#[test]
fn focus_run_refuses_a_stale_pane() {
    let (_temp, root) = root();
    let fake = Fake::new();
    // A run left at 要確認 with its pane open.
    fake.w().dialog = Some(("question", "Trust this directory?"));
    let backend = backend(&fake, &root);
    let go = AtomicBool::new(false);
    assert!(
        backend
            .turn(&request("run-1", RunKind::Research, Scope::Global, 0), &go)
            .is_err()
    );
    let pane = fake.w().spawned[0].0;
    assert_eq!(backend.focusable(), ["run-1"]);
    backend.focus("run-1").unwrap();
    assert_eq!(fake.w().focused, [pane]);
    assert!(backend.focus("run-unknown").is_err());

    // The number now belongs to another surface.
    {
        let mut w = fake.w();
        w.panes.get_mut(&pane).unwrap().surface = "surface-other".into();
        w.report(pane, "input", None, None);
    }
    assert!(backend.focusable().is_empty());
    assert!(
        backend
            .focus("run-1")
            .unwrap_err()
            .contains("前面には出していません")
    );
    assert_eq!(fake.w().focused, [pane]);

    // A second run's pane, then Noa restarts and hands that pane's number
    // to another worker.
    fake.w().dialog = Some(("question", "Trust this directory?"));
    let _ = backend.turn(&request("run-2", RunKind::Research, Scope::Global, 0), &go);
    let second = fake.w().spawned[1].0;
    assert_eq!(backend.focusable(), ["run-2"]);
    {
        let mut w = fake.w();
        w.up = false;
        w.relink_at = Some(w.now);
        w.restart_on_relink = true;
        w.restart_reuses = Some(second);
    }
    // The first look finds the link gone.
    assert!(backend.focus("run-2").is_err());
    assert!(backend.focusable().is_empty());
    // Past the backoff the backend reconnects, to the new Noa, which lists
    // another pane under the run's old number (review 2 #13).
    let attempts = fake.w().attempts;
    fake.w().now += 10_000;
    let error = backend.focus("run-2").unwrap_err();
    {
        let w = fake.w();
        assert!(w.attempts > attempts, "the backend reconnected");
        assert_eq!(w.instance, "noa-2");
        assert_eq!(w.panes[&second].label, "someone-else");
    }
    assert!(error.contains("前面には出していません"), "{error}");
    assert!(
        backend.focusable().is_empty(),
        "the same number on another Noa is not the run's pane"
    );
    assert_eq!(fake.w().focused, [pane], "nothing else was focused");
}
