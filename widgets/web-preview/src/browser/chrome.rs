use std::path::{Path, PathBuf};

use super::{Launched, Launcher};
use crate::error::{Error, ErrorCode, Result};

pub struct ChromeLauncher;

impl ChromeLauncher {
    pub fn new(_guard: PathBuf, _state: PathBuf) -> Self {
        Self
    }
}

impl Launcher for ChromeLauncher {
    fn launch(&mut self, _browser: Option<&Path>) -> Result<Launched> {
        Err(Error::new(
            ErrorCode::Unavailable,
            "ブラウザの起動は利用できません",
        ))
    }
}
