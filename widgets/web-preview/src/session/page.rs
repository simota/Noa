use crate::error::{Error, ErrorCode};

pub(super) struct Page;

impl Page {
    pub(super) fn unavailable(&self) -> Error {
        Error::new(ErrorCode::Unavailable, "ページの操作は利用できません")
    }
}
