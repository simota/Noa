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
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Completion {
    pub text: String,
    pub agent: AgentKind,
    pub setup: AgentSetup,
    pub pane_id: Option<u64>,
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

pub trait Backend: Send + Sync {
    fn complete(
        &self,
        request: &CompletionRequest,
        canceled: &AtomicBool,
    ) -> Result<Completion, BackendError>;

    /// The last known readiness (D10). Never blocks.
    fn readiness(&self) -> Readiness {
        Readiness::ready()
    }

    /// Starts a fresh readiness check in the background.
    fn refresh(&self) {}

    /// The service stops: release what outlives a run (T0 panes).
    fn shutdown(&self) {}
}
