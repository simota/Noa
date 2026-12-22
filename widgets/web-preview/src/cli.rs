use std::process::ExitCode;

use crate::error::{Error, ErrorCode};

pub fn run(_args: Vec<String>) -> ExitCode {
    let error = Error::new(
        ErrorCode::Unavailable,
        "web-preview-control のコマンドは利用できません",
    );
    eprintln!("{error}");
    ExitCode::from(error.exit_code())
}
