use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crate::error::{Error, ErrorCode, Result};
use crate::link::{HostLink, LinkEvent};
use crate::session::Answer;
use crate::wire::Request;

fn unavailable() -> Error {
    Error::new(
        ErrorCode::Unavailable,
        "プレビューのサービスに接続できません",
    )
}

pub struct Client;

impl Client {
    pub fn connect(_identity: &Path) -> Result<Option<Client>> {
        Ok(None)
    }

    pub fn connect_or_start(_identity: &Path) -> Result<Client> {
        Err(unavailable())
    }

    pub fn request(&mut self, _request: &Request, _timeout: Duration) -> Result<Answer> {
        Err(unavailable())
    }
}

pub struct Link;

impl Link {
    pub fn open(_identity: PathBuf, _wake: Arc<dyn Fn() + Send + Sync>) -> Link {
        Link
    }
}

impl HostLink for Link {
    fn request(&self, _request: Request) -> u64 {
        0
    }

    fn frame_taken(&self, _seq: u64) {}

    fn poll(&self) -> Vec<LinkEvent> {
        Vec::new()
    }

    fn reconnect(&self) {}
}
