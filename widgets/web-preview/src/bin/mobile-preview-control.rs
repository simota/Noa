use std::process::ExitCode;

use web_preview::mobile::cli;

fn main() -> ExitCode {
    cli::run(std::env::args_os().skip(1))
}
