use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use noa_remote::viewer::SessionDir;
use serde::Serialize;

use super::DeviceLease;
use crate::helper_program::far_web_preview_command;

const SOCKET: &str = "p";
const HOST_NOA: &str = "noa.json";
const NEXT_HOST_NOA: &str = "noa.new";
const HOST_NOA_VERSION: u32 = 1;
const ACCEPT_RETRY: Duration = Duration::from_millis(100);

#[derive(Clone, PartialEq, Eq)]
pub(super) struct HostNoa {
    pub(super) socket: PathBuf,
    pub(super) token: String,
}

#[derive(Serialize)]
struct HostNoaFile<'a> {
    version: u32,
    socket: Option<&'a Path>,
    token: Option<&'a str>,
}

pub(super) struct Preview {
    pub(super) lease: Arc<DeviceLease>,
    pub(super) directory_there: PathBuf,
    place: SessionDir,
    written: Option<HostNoa>,
    has_ended: Arc<AtomicBool>,
}

impl Preview {
    pub(super) fn open(
        lease: Arc<DeviceLease>,
        directory_there: PathBuf,
        runtime_directory: &Path,
        host_noa: Option<HostNoa>,
        serve: impl Fn(UnixStream) + Send + 'static,
    ) -> Result<Self, String> {
        let place = SessionDir::create(runtime_directory).map_err(|error| error.to_string())?;
        let unusable = |error: io::Error| format!("cannot use {}: {error}", place.path().display());
        write_host_noa(place.path(), host_noa.as_ref()).map_err(unusable)?;
        let listener = UnixListener::bind(place.path().join(SOCKET)).map_err(unusable)?;
        let has_ended = Arc::new(AtomicBool::new(false));
        std::thread::spawn({
            let has_ended = Arc::clone(&has_ended);
            move || accept(&listener, &has_ended, serve)
        });
        Ok(Self {
            lease,
            directory_there,
            place,
            written: host_noa,
            has_ended,
        })
    }

    fn socket(&self) -> PathBuf {
        self.place.path().join(SOCKET)
    }

    pub(super) fn command(&self, web_preview: &Path) -> Command {
        let host_noa = self.place.path().join(HOST_NOA);
        far_web_preview_command(web_preview, &self.socket(), self.lease.name(), &host_noa)
    }

    pub(super) fn renew(&mut self, host_noa: Option<HostNoa>) {
        if self.written == host_noa {
            return;
        }
        match write_host_noa(self.place.path(), host_noa.as_ref()) {
            Ok(()) => self.written = host_noa,
            Err(error) => log::error!("web-preview: the file of the host's Noa: {error}"),
        }
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        self.has_ended.store(true, Ordering::Release);
        let _wakes_accept = UnixStream::connect(self.socket());
    }
}

fn accept(listener: &UnixListener, has_ended: &AtomicBool, serve: impl Fn(UnixStream)) {
    for stream in listener.incoming() {
        if has_ended.load(Ordering::Acquire) {
            return;
        }
        match stream {
            Ok(stream) if is_of_this_user(&stream) => serve(stream),
            Ok(_) => log::warn!("web-preview: refused a process of another user"),
            Err(error) => {
                log::warn!("web-preview: cannot accept a connection: {error}");
                std::thread::sleep(ACCEPT_RETRY);
            }
        }
    }
}

fn write_host_noa(directory: &Path, host_noa: Option<&HostNoa>) -> io::Result<()> {
    let text = serde_json::to_string(&HostNoaFile {
        version: HOST_NOA_VERSION,
        socket: host_noa.map(|it| it.socket.as_path()),
        token: host_noa.map(|it| it.token.as_str()),
    })?;
    let next = directory.join(NEXT_HOST_NOA);
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&next)?
        .write_all(text.as_bytes())?;
    fs::rename(&next, directory.join(HOST_NOA))
}

fn is_of_this_user(stream: &UnixStream) -> bool {
    // SAFETY: geteuid takes no arguments and always succeeds.
    peer_user(stream).is_some_and(|user| user == unsafe { libc::geteuid() })
}

#[cfg(target_os = "linux")]
fn peer_user(stream: &UnixStream) -> Option<libc::uid_t> {
    let mut peer = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut size = size_of_val(&peer) as libc::socklen_t;
    // SAFETY: `peer` is `size` writable bytes, and the socket is open.
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut peer).cast(),
            &raw mut size,
        )
    };
    (result == 0).then_some(peer.uid)
}

#[cfg(not(target_os = "linux"))]
fn peer_user(stream: &UnixStream) -> Option<libc::uid_t> {
    let (mut user, mut group) = (0, 0);
    // SAFETY: both pointers are to writable integers, and the socket is open.
    let result = unsafe { libc::getpeereid(stream.as_raw_fd(), &raw mut user, &raw mut group) };
    (result == 0).then_some(user)
}
