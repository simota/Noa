use crate::browser::Cdp;
use crate::error::{Error, ErrorCode, Result};
use crate::model::{ElementInfo, Target};

pub fn inspect(_cdp: &mut dyn Cdp, _session: &str, _target: &Target) -> Result<ElementInfo> {
    Err(Error::new(
        ErrorCode::Unavailable,
        "要素の調査は利用できません",
    ))
}
