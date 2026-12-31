use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::net::Shutdown;
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::thread;
use std::time::Duration;

use super::run_dir::RunDir;
use super::wire::{self, DialId, Reply, Request};
use super::{Doing, HubError};
use crate::device::DeviceName;
use crate::registry::Device;

const REPLY_TIME: Duration = Duration::from_secs(30);

pub(super) fn dial(run_dir: &RunDir, caller: &Device, target: &DeviceName) -> Result<(), HubError> {
    let request = Request::Dial {
        from: caller.name.clone(),
        key: caller.key.clone(),
    };
    stream(run_dir.connect(target)?, &request, target)
}

pub(super) fn accept(run_dir: &RunDir, device: &DeviceName, id: DialId) -> Result<(), HubError> {
    stream(run_dir.connect(device)?, &Request::Accept { id }, device)
}

fn stream(hub: UnixStream, request: &Request, register: &DeviceName) -> Result<(), HubError> {
    let reply = wire::send(&hub, request).and_then(|()| wire::receive(&hub, REPLY_TIME));
    match reply {
        Ok(Reply::Joined) => {}
        Ok(Reply::Refused { reason }) => return Err(HubError::Refused(reason)),
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::UnexpectedEof | ErrorKind::ConnectionReset | ErrorKind::BrokenPipe
            ) =>
        {
            return Err(HubError::Offline(register.clone()));
        }
        Err(error) => return Err(error).doing("no answer from the device's register"),
    }
    relay_stdio(hub).doing("the stream broke")
}

fn relay_stdio(hub: UnixStream) -> io::Result<()> {
    let (stdin, stdout) = take_stdio()?;
    let hub = Arc::new(hub);
    let input_is_done = Arc::new(AtomicBool::new(false));
    let (input, input_ended) = mpsc::channel();
    thread::spawn({
        let hub = Arc::clone(&hub);
        let input_is_done = Arc::clone(&input_is_done);
        move || {
            let copied = wire::copy(&stdin, &*hub);
            input_is_done.store(copied.is_ok(), Ordering::Release);
            let _ = input.send(copied);
            let _ = hub.shutdown(Shutdown::Write);
        }
    });
    let hub_died = || wire::peer_is_gone(&hub) && !input_is_done.load(Ordering::Acquire);
    wire::copy(&*hub, Output::start(stdout, hub_died))?;
    loop {
        match input_ended.recv_timeout(wire::HANGUP_POLL) {
            Ok(result) => return result,
            Err(RecvTimeoutError::Timeout) if !wire::peer_is_gone(&hub) => {}
            Err(_) => {
                return input_ended
                    .try_recv()
                    .unwrap_or_else(|_| Err(ErrorKind::BrokenPipe.into()));
            }
        }
    }
}

struct Output<F> {
    chunks: SyncSender<Vec<u8>>,
    written: Receiver<io::Result<()>>,
    give_up: F,
}

impl<F: Fn() -> bool> Output<F> {
    fn start(stdout: File, give_up: F) -> Self {
        let (chunks, queue) = mpsc::sync_channel::<Vec<u8>>(1);
        let (result, written) = mpsc::channel();
        thread::spawn(move || {
            for chunk in queue {
                let _ = result.send((&stdout).write_all(&chunk));
            }
            close_output(stdout);
        });
        Self {
            chunks,
            written,
            give_up,
        }
    }
}

impl<F: Fn() -> bool> Write for Output<F> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let broken = || io::Error::from(ErrorKind::BrokenPipe);
        self.chunks.send(bytes.to_vec()).map_err(|_| broken())?;
        loop {
            match self.written.recv_timeout(wire::HANGUP_POLL) {
                Ok(result) => return result.map(|()| bytes.len()),
                Err(RecvTimeoutError::Timeout) if !(self.give_up)() => {}
                Err(_) => return Err(broken()),
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn take_stdio() -> io::Result<(File, File)> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let input = File::from(stdin.as_fd().try_clone_to_owned()?);
    let output = File::from(stdout.as_fd().try_clone_to_owned()?);
    let null = OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/null")?;
    for fd in [stdin.as_raw_fd(), stdout.as_raw_fd()] {
        // SAFETY: both descriptors are open, and `null` outlives the call.
        if unsafe { libc::dup2(null.as_raw_fd(), fd) } == -1 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok((input, output))
}

/// sshd may give a command one socket as both stdin and stdout (OpenSSH
/// `do_exec_no_pty` without `USE_PIPES`): closing one descriptor of it is no end
/// of file, and on a pipe `shutdown` fails with ENOTSOCK and the close is enough.
fn close_output(output: File) {
    // SAFETY: `output` owns an open descriptor for the whole call.
    unsafe { libc::shutdown(output.as_raw_fd(), libc::SHUT_WR) };
}
