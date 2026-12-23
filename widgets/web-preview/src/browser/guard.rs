use std::ffi::OsString;
use std::process::ExitCode;

use crate::error::{Error, ErrorCode};

pub fn run(_args: Vec<OsString>) -> ExitCode {
    let error = Error::new(ErrorCode::Unavailable, "guard は利用できません");
    eprintln!("{error}");
    ExitCode::from(error.exit_code())
}
