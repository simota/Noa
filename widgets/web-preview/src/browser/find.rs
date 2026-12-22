use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use crate::error::{Error, ErrorCode, Result};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Search {
    pub browser: Option<PathBuf>,
    pub searched: Vec<String>,
}

pub fn find(
    _explicit: Option<&Path>,
    _env: Option<&OsStr>,
    _saved: Option<&Path>,
    _roots: &[PathBuf],
) -> Result<Search> {
    Err(Error::new(
        ErrorCode::Unavailable,
        "ブラウザの検索は利用できません",
    ))
}
