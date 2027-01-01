use std::process::ExitCode;

use web_preview::bridge;
use web_preview::browser::guard;
use web_preview::cli;
use web_preview::error::{Error, ErrorCode};

const GUARD: &str = "guard";
const BRIDGE: &str = "bridge";

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1).peekable();
    if args.next_if(|command| command == GUARD).is_some() {
        return guard::run(args.collect());
    }
    if args.next_if(|command| command == BRIDGE).is_some() {
        return bridge::run(args.collect());
    }
    if args.next_if(|command| command == bridge::STARTER).is_some() {
        return bridge::start(args.collect());
    }
    match args.map(|arg| arg.into_string()).collect() {
        Ok(args) => cli::run(args),
        Err(arg) => {
            let error = Error::new(
                ErrorCode::InvalidRequest,
                format!("引数は UTF-8 で指定してください: {}", arg.to_string_lossy()),
            );
            eprintln!("{error}");
            ExitCode::from(error.exit_code())
        }
    }
}
