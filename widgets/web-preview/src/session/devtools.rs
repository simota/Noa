use crate::browser::CdpEvent;
use crate::model::{ConsoleEntry, ConsoleFilter, Level, NetworkEntry, NetworkFilter};

#[derive(Default)]
pub struct Recorder;

impl Recorder {
    pub fn new() -> Self {
        Self
    }

    pub fn on_event(&mut self, _event: &CdpEvent) -> bool {
        false
    }

    pub fn note(&mut self, _level: Level, _text: &str) {}

    pub fn console(&self, _filter: &ConsoleFilter) -> Vec<ConsoleEntry> {
        Vec::new()
    }

    pub fn network(&self, _filter: &NetworkFilter) -> Vec<NetworkEntry> {
        Vec::new()
    }

    pub fn seqs(&self) -> (u64, u64) {
        (0, 0)
    }
}
