use std::env;
use std::path::PathBuf;
use std::process::ExitCode;

use noa_remote::device::DeviceName;
use noa_remote::hub::{self, Command, HubError};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("noa-hub: {error}");
            ExitCode::from(error.exit_code())
        }
    }
}

fn run() -> Result<(), HubError> {
    let device = device_argument().ok_or(HubError::Usage)?;
    let command = env::var("SSH_ORIGINAL_COMMAND")
        .ok()
        .and_then(|text| Command::parse(&text))
        .ok_or(HubError::RefusedCommand)?;
    let home = env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
        .ok_or(HubError::NoHome)?;
    hub::session(&device, command, &home)
}

fn device_argument() -> Option<DeviceName> {
    let arguments: Vec<_> = env::args_os().skip(1).collect();
    let [session, flag, name] = arguments.as_slice() else {
        return None;
    };
    if session != "session" || flag != "--device" {
        return None;
    }
    name.to_str()?.parse().ok()
}
