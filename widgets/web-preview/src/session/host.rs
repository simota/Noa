use std::sync::{Arc, mpsc};

use super::page::Page;
use super::{Answer, Config, Origin, Session};
use crate::browser::Launcher;
use crate::error::Result;
use crate::outbox::Outbox;
use crate::wire::Request;

pub struct Host;

impl Host {
    pub fn start(_config: Config, _launcher: Box<dyn Launcher>) -> Result<Arc<Host>> {
        Err(Page.unavailable())
    }
}

impl Session for Host {
    fn submit(&self, _request: Request, _origin: Origin) -> mpsc::Receiver<Result<Answer>> {
        let (answer, answered) = mpsc::sync_channel(1);
        let _ = answer.send(Err(Page.unavailable()));
        answered
    }

    fn attach(&self, _outbox: Arc<Outbox>) -> u64 {
        0
    }

    fn detach(&self, _watcher: u64) {}

    fn ended(&self) -> Option<String> {
        None
    }
}
