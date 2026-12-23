use std::path::Path;
use std::sync::Arc;

use crate::error::Result;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentPane {
    pub id: u64,
    pub instance: String,
    pub kind: String,
    pub name: String,
    pub cwd: String,
    pub here: bool,
    pub refusal: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CourierEvent {
    Panes(Result<Vec<AgentPane>>),
    Sent { pane: u64, result: Result<()> },
}

pub struct Courier;

impl Courier {
    pub fn start(_wake: Arc<dyn Fn() + Send + Sync>) -> Courier {
        Courier
    }

    pub fn list(&self, _identity: &Path) {}

    pub fn send(&self, _pane: &AgentPane, _text: String) {}

    pub fn poll(&self) -> Vec<CourierEvent> {
        Vec::new()
    }
}
