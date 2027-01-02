mod board;
mod directory;
mod forwards;
mod host_session;
mod inner;
mod master;
mod outer;
mod stream;

use std::fmt;
use std::num::NonZeroU16;
use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::device::DeviceName;
use crate::session;
use crate::ssh::HubAddress;
use crate::trust::{Fingerprint, TrustError};
use board::Board;
pub use directory::SessionDir;
pub use host_session::HostSession;
use master::MasterWatch;

pub const MAX_CONNECTED: usize = 16;

pub struct Settings {
    pub hub: HubAddress,
    pub known_hosts: PathBuf,
    pub directory: PathBuf,
    pub runtime_directory: PathBuf,
}

pub fn default_runtime_directory() -> PathBuf {
    // SAFETY: geteuid takes no arguments and always succeeds.
    let user = unsafe { libc::geteuid() };
    format!("/tmp/noa-remote-{user}").into()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
    DevicesChanged,
    LinkChanged(DeviceName),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub name: DeviceName,
    pub fingerprint: Fingerprint,
    pub online: bool,
    pub trust: Trust,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trust {
    Trusted,
    Unknown,
    KeyChanged,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Link {
    Down(Reason),
    Up(Connected),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Connected {
    pub socket: PathBuf,
    pub token: Token,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Token(String);

impl Token {
    pub fn reveal(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(..)")
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Reason {
    #[error("not connected")]
    NotConnected,
    #[error("connecting")]
    Connecting,
    #[error("the hub cannot be reached")]
    HubUnreachable,
    #[error("the device is offline")]
    Offline,
    #[error("the device is not trusted as a host")]
    NotTrusted,
    #[error("the device has another key than the one that was approved")]
    KeyChanged,
    #[error("waiting for approval on the host")]
    WaitingForApproval,
    #[error("the host refused the connection")]
    Refused,
    #[error("the host answered in a way that this Noa does not understand")]
    NotUnderstood,
    #[error("the host ended the session")]
    EndedByHost,
    #[error("the connection was lost")]
    Lost,
    #[error("{0}")]
    ThisDevice(String),
}

#[derive(Debug, thiserror::Error)]
pub enum ConnectError {
    #[error("the hub does not list {0}")]
    NotListed(DeviceName),
    #[error("{0} is not trusted as a host: compare its fingerprint and approve it first")]
    NotTrusted(DeviceName),
    #[error("{0} has another key than the one that was approved: compare its fingerprint again")]
    KeyChanged(DeviceName),
    #[error("{MAX_CONNECTED} devices are connected")]
    TooMany,
    #[error(transparent)]
    Trust(#[from] TrustError),
}

pub struct Forwarding(Receiver<Result<Forwarded, Reason>>);

impl Forwarding {
    pub fn wait(self) -> Result<u16, Reason> {
        let forwarded = self.0.recv().unwrap_or(Err(Reason::NotConnected))?;
        if forwarded.by.has_ended() {
            return Err(Reason::Lost);
        }
        Ok(forwarded.local_port)
    }
}

struct Forwarded {
    local_port: u16,
    by: MasterWatch,
}

pub struct Viewer;

impl Viewer {
    pub fn start(
        settings: Settings,
        mut notices: impl FnMut(Notice) + Send + 'static,
    ) -> ViewerHandle {
        let board = Arc::new(Board::new(settings));
        let teller = thread::spawn({
            let board = Arc::clone(&board);
            move || {
                while let Some(notice) = board.next_notice() {
                    notices(notice);
                }
            }
        });
        let hub = thread::spawn({
            let board = Arc::clone(&board);
            move || outer::run(&board)
        });
        ViewerHandle {
            board,
            threads: Mutex::new(vec![hub, teller]),
        }
    }
}

pub struct ViewerHandle {
    board: Arc<Board>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl ViewerHandle {
    pub fn devices(&self) -> Result<Vec<Device>, TrustError> {
        self.board.devices()
    }

    pub fn connect(&self, name: &DeviceName) -> Result<(), ConnectError> {
        if let Some(ticket) = self.board.connect(name)? {
            let (board, name) = (Arc::clone(&self.board), name.clone());
            let thread = thread::spawn(move || inner::run(&board, &name, ticket));
            let mut threads = self.threads.lock().unwrap_or_else(PoisonError::into_inner);
            threads.retain(|thread| !thread.is_finished());
            threads.push(thread);
        }
        Ok(())
    }

    pub fn disconnect(&self, name: &DeviceName) {
        self.board.disconnect(name);
    }

    pub fn link(&self, name: &DeviceName) -> Link {
        self.board.link(name)
    }

    pub fn wait_for_change(&self, name: &DeviceName, from: &Link, within: Duration) -> Link {
        self.board.wait_for_change(name, from, within)
    }

    pub fn forward(&self, name: &DeviceName, port: NonZeroU16) -> Forwarding {
        Forwarding(self.board.ask_for_forward(name, port))
    }

    pub fn open(
        &self,
        name: &DeviceName,
        command: &session::Command,
    ) -> Result<HostSession, Reason> {
        HostSession::open(&*self.board.way_to(name)?, command)
    }

    pub fn wake(&self) {
        self.board.wake();
    }
}

impl Drop for ViewerHandle {
    fn drop(&mut self) {
        self.board.end();
        let threads = self.threads.get_mut();
        for thread in threads.unwrap_or_else(PoisonError::into_inner).drain(..) {
            if thread.thread().id() != thread::current().id() {
                let _ = thread.join();
            }
        }
    }
}
