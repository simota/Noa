mod client;
mod files;
mod key;
mod process;
mod quote;
mod sshd;
mod user;

use std::io::{self, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};

use crate::device::InvalidUserName;
pub use crate::device::UserName;
pub use client::{Client, DeviceLink, HubAddress, HubLink};
pub use files::PrivateDir;
pub use key::DeviceKey;
pub use process::Process;
pub(crate) use sshd::is_login;
pub use sshd::{ForceCommandEndingWithStdin, InnerSshd, SshdSession};

const SSH: &str = "/usr/bin/ssh";
const SSH_KEYGEN: &str = "/usr/bin/ssh-keygen";
const SSHD: &str = "/usr/sbin/sshd";

#[derive(Debug, thiserror::Error)]
pub enum SshError {
    #[error("{0} must be a directory of this user, with mode 0700 and not a symlink")]
    UnsafeDirectory(PathBuf),
    #[error("{0} must belong to this user or to root, and others must not be able to write to it")]
    UnsafeParent(PathBuf),
    #[error("{0} must be a file of this user, with mode 0600 and not a symlink")]
    UnsafeKey(PathBuf),
    #[error("{0} is not an ed25519 key without a passphrase")]
    NotADeviceKey(PathBuf),
    #[error("OpenSSH cannot take the path {path:?}: {reason}")]
    UnusablePath { path: PathBuf, reason: &'static str },
    #[error("the socket path {path} has {length} bytes, and at most {limit} fit")]
    SocketPathTooLong {
        path: PathBuf,
        length: usize,
        limit: usize,
    },
    #[error("a process is listening on {0}")]
    SocketInUse(PathBuf),
    #[error("{0} is not a socket")]
    NotASocket(PathBuf),
    #[error("a hub address is [user@]host[:port], with an IPv6 host in brackets")]
    InvalidHubAddress,
    #[error(transparent)]
    InvalidUserName(#[from] InvalidUserName),
    #[error("a forced command has no control characters")]
    InvalidForceCommand,
    #[error("{SSHD} does not exist: install the package openssh-server")]
    NoSshd,
    #[error("{program} failed: {message}")]
    Failed { program: String, message: String },
    #[error("the ssh master at {0} does not answer")]
    NoAnswer(PathBuf),
    #[error("{doing}: {source}")]
    Io { doing: String, source: io::Error },
}

trait Doing<T> {
    fn doing(self, doing: impl Into<String>) -> Result<T, SshError>;
}

impl<T> Doing<T> for io::Result<T> {
    fn doing(self, doing: impl Into<String>) -> Result<T, SshError> {
        self.map_err(|source| SshError::Io {
            doing: doing.into(),
            source,
        })
    }
}

fn output(command: &mut Command, input: &str) -> Result<String, SshError> {
    let program = command.get_program().to_string_lossy().into_owned();
    let doing = || format!("cannot run {program}");
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .doing(doing())?;
    let written = child
        .stdin
        .take()
        .map_or(Ok(()), |mut stdin| stdin.write_all(input.as_bytes()));
    let output = child.wait_with_output().doing(doing())?;
    if !output.status.success() {
        let message = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(SshError::Failed { program, message });
    }
    written.doing(doing())?;
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
pub(crate) mod testing {
    use std::fs::{self, DirBuilder};
    use std::io::{ErrorKind, Read};
    use std::os::fd::OwnedFd;
    use std::os::unix::fs::DirBuilderExt;
    use std::os::unix::net::UnixStream;
    use std::path::PathBuf;
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Duration;

    use super::Process;

    pub(super) const DEADLINE: Duration = Duration::from_secs(120);

    pub(super) fn printed(command: &mut Command) -> String {
        let (mut ours, theirs) = UnixStream::pair().unwrap();
        ours.set_read_timeout(Some(DEADLINE)).unwrap();
        command
            .stdin(Stdio::null())
            .stdout(OwnedFd::from(theirs.try_clone().unwrap()))
            .stderr(OwnedFd::from(theirs));
        let _process = Process::spawn(command).unwrap();
        command.stdout(Stdio::null()).stderr(Stdio::null());
        let mut text = String::new();
        ours.read_to_string(&mut text).unwrap();
        text
    }

    pub(crate) struct TempDir(pub(crate) PathBuf);

    impl TempDir {
        pub(crate) fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            loop {
                let number = NEXT.fetch_add(1, Ordering::Relaxed);
                let name = format!("nr{}-{number}", std::process::id());
                let path = std::env::temp_dir().join(name);
                match DirBuilder::new().mode(0o700).create(&path) {
                    Ok(()) => return Self(path),
                    Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                    Err(error) => panic!("cannot create {}: {error}", path.display()),
                }
            }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}
