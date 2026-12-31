use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;

use noa_remote::device::PublicKey;
use noa_remote::hub::{self, Command, HubError};
use noa_remote::registry::Device;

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
    let arguments: Vec<_> = env::args_os()
        .skip(1)
        .map(|argument| argument.into_string())
        .collect::<Result<_, _>>()
        .map_err(|_| HubError::Usage)?;
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    match arguments.as_slice() {
        ["session", "--device", name, "--key", base64, "--user", user] => {
            session(name, base64, user)
        }
        ["enroll", options @ ..] => enroll(options),
        ["revoke", name] => hub::revoke(&name.parse()?, &home()?),
        ["devices"] => hub::devices(&home()?),
        _ => Err(HubError::Usage),
    }
}

fn session(name: &str, base64: &str, user: &str) -> Result<(), HubError> {
    let device = Device {
        name: name.parse().map_err(|_| HubError::Usage)?,
        key: PublicKey::from_base64(base64).map_err(|_| HubError::Usage)?,
        user: user.parse().map_err(|_| HubError::Usage)?,
    };
    let command = env::var("SSH_ORIGINAL_COMMAND")
        .ok()
        .and_then(|text| Command::parse(&text))
        .ok_or(HubError::RefusedCommand)?;
    hub::session(&device, command, &home()?)
}

fn enroll(options: &[&str]) -> Result<(), HubError> {
    let (mut name, mut key, mut user, mut replace) = (None, None, None, false);
    let mut options = options.iter();
    while let Some(option) = options.next() {
        match *option {
            "--name" if name.is_none() => name = options.next(),
            "--key" if key.is_none() => key = options.next(),
            "--user" if user.is_none() => user = options.next(),
            "--replace" if !replace => replace = true,
            _ => return Err(HubError::Usage),
        }
    }
    let (Some(name), Some(key), Some(user)) = (name, key, user) else {
        return Err(HubError::Usage);
    };
    let device = Device {
        name: name.parse()?,
        key: key.parse()?,
        user: user.parse()?,
    };
    hub::enroll(&device, &this_executable()?, replace, &home()?)
}

fn this_executable() -> Result<PathBuf, HubError> {
    env::current_exe()
        .and_then(fs::canonicalize)
        .map_err(|source| HubError::Io {
            doing: "cannot find the path of this noa-hub",
            source,
        })
}

fn home() -> Result<PathBuf, HubError> {
    env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
        .ok_or(HubError::NoHome)
}
