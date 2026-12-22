use std::path::Path;
use std::sync::Arc;

use crate::error::{Error, ErrorCode, Result};
use crate::session::Session;

pub struct Server;

impl Server {
    pub fn start(_session: Arc<dyn Session>, _socket: &Path) -> Result<Server> {
        Err(Error::new(
            ErrorCode::Unavailable,
            "プレビューのサービスは利用できません",
        ))
    }

    pub fn stop(self) -> Result<()> {
        Ok(())
    }
}
