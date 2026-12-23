use std::path::PathBuf;

use crate::error::{Error, ErrorCode, Result};
use crate::model::{Feedback, PromptDraft};

pub fn compose(_feedback: &Feedback, _shots: &[(u64, PathBuf)]) -> Result<PromptDraft> {
    Err(Error::new(
        ErrorCode::Unavailable,
        "プロンプトの作成は利用できません",
    ))
}
