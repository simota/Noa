//! The service's seam to whatever produces a response (D1). The production
//! implementation is [`crate::agent::NoaAgentBackend`]: an agent CLI in a
//! Noa pane. The service's tests use a fake.

use std::sync::atomic::AtomicBool;

use crate::agent::plan::Plan;
use crate::model::{AgentKind, AgentSetup, Readiness, RunKind, Scope};

#[derive(Clone, Debug)]
pub struct CompletionRequest {
    pub run_id: String,
    pub kind: RunKind,
    pub scope: Scope,
    /// The store's context generation the input was built at. A T0 pane
    /// started at an older generation is restarted (D6).
    pub generation: u64,
    pub plan: Plan,
    pub instructions: String,
    /// The JSON context `context::build` produced.
    pub input: String,
    /// A T2 run's worktree, already made and verified by the service (D9).
    pub worktree: Option<ChangeTarget>,
}

/// Where a T2 agent works.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangeTarget {
    /// The worktree Ember made for the run.
    pub worktree: std::path::PathBuf,
    /// The scope's directory inside it: the agent's working directory and
    /// what it may change (review 2 #9). The worktree itself when the scope
    /// is the repository's top.
    pub cwd: std::path::PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Completion {
    pub text: String,
    pub agent: AgentKind,
    pub setup: AgentSetup,
    pub pane_id: Option<u64>,
    /// A conversation's request to start a change (D5), for the service to
    /// validate.
    pub delegate: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BackendError {
    Canceled,
    Failed(String),
    Uncertain(String),
}

impl std::fmt::Display for BackendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Canceled => f.write_str("応答を停止しました"),
            Self::Failed(message) | Self::Uncertain(message) => f.write_str(message),
        }
    }
}

/// How a turn ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnOutcome {
    pub result: Result<Completion, BackendError>,
    /// The turn was sent and its end was never confirmed (the agent never
    /// reported the end of its turn and its pane was not closed): the agent
    /// may still be working (review 2 #7).
    pub may_still_run: bool,
}

impl From<Result<Completion, BackendError>> for TurnOutcome {
    /// A turn that never reached an agent, or whose end is known.
    fn from(result: Result<Completion, BackendError>) -> Self {
        Self {
            result,
            may_still_run: false,
        }
    }
}

pub trait Backend: Send + Sync {
    fn complete(&self, request: &CompletionRequest, canceled: &AtomicBool) -> TurnOutcome;

    /// The last known readiness (D10). Never blocks.
    fn readiness(&self) -> Readiness {
        Readiness::ready()
    }

    /// Starts a fresh readiness check in the background.
    fn refresh(&self) {}

    /// The service stops: release what outlives a run (T0 panes).
    fn shutdown(&self) {}

    /// Brings `run_id`'s pane forward, only while it is still the pane the
    /// run used (same Noa instance and surface).
    fn focus(&self, _run_id: &str) -> Result<(), String> {
        Err("この依頼のペインはありません".into())
    }

    /// The runs whose pane [`Backend::focus`] can bring forward now. Never
    /// blocks on a running turn: it may answer from the last look.
    fn focusable(&self) -> Vec<String> {
        Vec::new()
    }

    /// Of `runs`, whose turns this backend ended with
    /// [`TurnOutcome::may_still_run`], those whose pane is now known to be
    /// gone (closed, or its Noa ended). Never blocks on a running turn: it
    /// may answer nothing. A run this backend does not know (one from
    /// before a restart) is never answered.
    fn gone(&self, _runs: &[String]) -> Vec<String> {
        Vec::new()
    }
}
