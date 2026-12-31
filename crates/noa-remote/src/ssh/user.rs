use std::process::Command;

use super::{SshError, output};
use crate::device::UserName;

impl UserName {
    pub fn current() -> Result<Self, SshError> {
        let name = output(Command::new("/usr/bin/id").arg("-un"), "")?;
        Ok(name.trim_end().parse()?)
    }
}
