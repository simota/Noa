mod admin;
mod authorized_keys;
mod client;
mod events;
mod list;
mod register;
mod run_dir;
mod wire;

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::device::{DeviceName, InvalidDeviceName, InvalidPublicKey, InvalidUserName};
use crate::registry::{Device, EnrollError, Registry, UnquotableExecutable};
pub use admin::{devices, enroll, revoke};
pub(crate) use events::{Event, ListedDevice};
use run_dir::RunDir;
pub use wire::DialId;
use wire::Peer;
pub(crate) use wire::wait_readable;

const TAKEOVER_TIME: Duration = Duration::from_secs(5);

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Register,
    Dial(DeviceName),
    Accept(DialId),
    List,
}

impl Command {
    pub fn parse(text: &str) -> Option<Self> {
        let command = text.strip_prefix("noa-hub ")?;
        if let Some(device) = command.strip_prefix("dial ") {
            return device.parse().ok().map(Self::Dial);
        }
        if let Some(id) = command.strip_prefix("accept ") {
            return id.parse().ok().map(Self::Accept);
        }
        match command {
            "register" => Some(Self::Register),
            "list" => Some(Self::List),
            _ => None,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum HubError {
    #[error(
        "usage: noa-hub enroll --name NAME --key KEY --user USER [--replace] | revoke NAME | \
         devices | session --device NAME --key BASE64 --user USER"
    )]
    Usage,
    #[error(transparent)]
    Name(#[from] InvalidDeviceName),
    #[error(transparent)]
    Key(#[from] InvalidPublicKey),
    #[error(transparent)]
    User(#[from] InvalidUserName),
    #[error(transparent)]
    Executable(#[from] UnquotableExecutable),
    #[error(transparent)]
    Enroll(#[from] EnrollError),
    #[error("refused: the commands are register, dial DEVICE, accept ID and list")]
    RefusedCommand,
    #[error("HOME is not set to an absolute path")]
    NoHome,
    #[error("{0} is not registered with one key in ~/.ssh/authorized_keys")]
    Unregistered(DeviceName),
    #[error("{0} is registered with another key than the one of this session")]
    OtherKey(DeviceName),
    #[error("{0} is offline")]
    Offline(DeviceName),
    #[error("refused: {0}")]
    Refused(String),
    #[error("the running register of {0} did not give way within {TAKEOVER_TIME:?}")]
    NotReplaced(DeviceName),
    #[error("{0} must be a directory of this user, with mode 0700 and not a symlink")]
    UnsafeDirectory(PathBuf),
    #[error("{0} must be a directory of this user, writable by nobody else and not a symlink")]
    UnsafeSshDirectory(PathBuf),
    #[error(
        "~/.ssh/authorized_keys must be a regular file of this user, writable by nobody else and \
         not a symlink"
    )]
    UnsafeKeysFile,
    #[error("{doing}: {source}")]
    Io {
        doing: &'static str,
        source: io::Error,
    },
}

impl HubError {
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::Usage | Self::RefusedCommand | Self::Name(_) | Self::Key(_) | Self::User(_) => 2,
            Self::Offline(_) => 3,
            _ => 1,
        }
    }
}

trait Doing<T> {
    fn doing(self, doing: &'static str) -> Result<T, HubError>;
}

impl<T> Doing<T> for io::Result<T> {
    fn doing(self, doing: &'static str) -> Result<T, HubError> {
        self.map_err(|source| HubError::Io { doing, source })
    }
}

pub fn session(device: &Device, command: Command, home: &Path) -> Result<(), HubError> {
    registered(&read_registry(home)?, device)?;
    let run_dir = RunDir::open(home)?;
    let sessions = run_dir
        .hold_session(&device.name)
        .doing("cannot lock the session")?;
    let registry = read_registry(home)?;
    let caller = registered(&registry, device)?;
    let this = Peer {
        device: caller.name.clone(),
        epoch: sessions.epoch().doing("cannot lock the session")?,
    };
    match command {
        Command::Register => register::run(&run_dir, this),
        Command::Dial(target) if registry.get(&target).is_none() => Err(HubError::Offline(target)),
        Command::Dial(target) => client::dial(&run_dir, this, &caller.key, &target),
        Command::Accept(id) => client::accept(&run_dir, &device.name, id),
        Command::List => list::run(&run_dir, home),
    }
}

fn registered<'a>(registry: &'a Registry, device: &Device) -> Result<&'a Device, HubError> {
    match registry.get(&device.name) {
        Some(found) if found.key == device.key => Ok(found),
        Some(_) => Err(HubError::OtherKey(device.name.clone())),
        None => Err(HubError::Unregistered(device.name.clone())),
    }
}

fn read_registry(home: &Path) -> Result<Registry, HubError> {
    match fs::read(home.join(".ssh/authorized_keys")) {
        Ok(bytes) => Ok(Registry::parse(&String::from_utf8_lossy(&bytes))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Registry::default()),
        Err(error) => Err(error).doing("cannot read ~/.ssh/authorized_keys"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "0123456789abcdef0123456789abcdef";

    #[test]
    fn the_four_commands_parse() {
        assert_eq!(Command::parse("noa-hub register"), Some(Command::Register));
        assert_eq!(Command::parse("noa-hub list"), Some(Command::List));
        assert_eq!(
            Command::parse("noa-hub dial home-mini"),
            Some(Command::Dial("home-mini".parse().unwrap()))
        );
        assert_eq!(
            Command::parse(&format!("noa-hub accept {ID}")),
            Some(Command::Accept(ID.parse().unwrap()))
        );
    }

    #[test]
    fn anything_else_is_refused() {
        for text in [
            "",
            "sh",
            "noa-hub",
            "noa-hub ",
            "noa-hub  register",
            " noa-hub register",
            "noa-hub register ",
            "noa-hub register\n",
            "noa-hub register; id",
            "noa-hub register x",
            "noa-hub list x",
            "noa-hub dial",
            "noa-hub dial ",
            "noa-hub dial  a",
            "noa-hub dial a b",
            "noa-hub dial ../a",
            "noa-hub accept",
            "noa-hub accept 1",
            &format!("noa-hub accept {}", ID.to_uppercase()),
            &format!("noa-hub accept {ID}0"),
            &format!("noa-hub accept {ID} "),
            "noa-hub session --device a",
            "/usr/bin/noa-hub register",
        ] {
            assert_eq!(Command::parse(text), None, "{text:?}");
        }
    }
}
