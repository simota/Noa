use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use crate::error::Result;
use crate::outbox::Outbox;
use crate::wire::{Reply, Request};

mod board;
pub mod devtools;
mod film;
pub mod host;
pub mod inspect;
mod page;
mod replay;
mod steps;
pub mod tabs;
mod trial;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    Widget(u64),
    Cli,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Answer {
    pub reply: Reply,
    pub blob: Vec<u8>,
}

pub trait Session: Send + Sync {
    fn submit(&self, request: Request, origin: Origin) -> mpsc::Receiver<Result<Answer>>;
    fn attach(&self, outbox: Arc<Outbox>) -> u64;
    fn detach(&self, watcher: u64);
    fn expect_a_window_to_come_back(&self);
    fn ended(&self) -> Option<String>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub identity: PathBuf,
    pub file_root: Option<PathBuf>,
    pub state: PathBuf,
    pub browser: Option<PathBuf>,
    pub lease: Duration,
}
