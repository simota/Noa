use std::collections::HashMap;
use std::io::{self, ErrorKind, Write};
use std::net::Shutdown;
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use super::events::{End, Event, Events, watch_stdin};
use super::run_dir::{Claim, RunDir};
use super::wire::{self, DialId, Reply, Request};
use super::{Doing, HubError, TAKEOVER_TIME};
use crate::device::{DeviceName, PublicKey};

const TAKEOVER_POLL: Duration = Duration::from_millis(20);
const HEADER_TIME: Duration = Duration::from_secs(5);
const ACCEPT_TIME: Duration = Duration::from_secs(15);
const MAX_WAITING_DIALS: usize = 16;
const MAX_JOINED_STREAMS: usize = 64;

pub(super) fn run(run_dir: &RunDir, device: &DeviceName) -> Result<(), HubError> {
    let (end, ended) = mpsc::channel();
    watch_stdin(end.clone());
    let Some(claim) = take_over(run_dir, device, &ended)? else {
        return Ok(());
    };
    let listener = claim
        .listen()
        .doing("cannot listen on the device's socket")?;
    let events = Events::start(end.clone());
    let switchboard = Arc::new(Switchboard {
        lines: Mutex::default(),
        events: events.clone(),
        end,
    });
    if !events.send(Event::Registered) {
        return Ok(());
    }
    thread::spawn(move || switchboard.listen(&listener));
    let end = ended.recv().unwrap_or(End::StdinClosed);
    claim
        .remove_socket()
        .doing("cannot remove the device's socket")?;
    match end {
        End::Failed(error) => return Err(error),
        End::Replaced => {
            let _ = events.send(Event::Replaced);
        }
        End::StdinClosed => {}
    }
    events.flush();
    Ok(())
}

fn take_over(
    run_dir: &RunDir,
    device: &DeviceName,
    ended: &Receiver<End>,
) -> Result<Option<Claim>, HubError> {
    let deadline = Instant::now() + TAKEOVER_TIME;
    let mut asked: Option<UnixStream> = None;
    loop {
        if let Some(claim) = run_dir.claim(device).doing("cannot lock the device")? {
            return Ok(Some(claim));
        }
        if Instant::now() >= deadline {
            return Err(HubError::NotReplaced(device.clone()));
        }
        asked =
            asked.filter(|stream| matches!(wire::wait_readable(stream, Instant::now()), Ok(false)));
        if asked.is_none() {
            asked = ask_to_give_way(run_dir, device)?;
        }
        match ended.recv_timeout(TAKEOVER_POLL) {
            Err(RecvTimeoutError::Timeout) => {}
            Ok(End::Failed(error)) => return Err(error),
            Ok(_) | Err(RecvTimeoutError::Disconnected) => return Ok(None),
        }
    }
}

fn ask_to_give_way(run_dir: &RunDir, device: &DeviceName) -> Result<Option<UnixStream>, HubError> {
    match run_dir.connect(device) {
        Ok(stream) => Ok(wire::send(&stream, &Request::Replace)
            .is_ok()
            .then_some(stream)),
        Err(HubError::Offline(_)) => Ok(None),
        Err(error) => Err(error),
    }
}

struct Switchboard {
    lines: Mutex<Lines>,
    events: Events,
    end: Sender<End>,
}

#[derive(Default)]
struct Lines {
    waiting: HashMap<DialId, WaitingDial>,
    joined: usize,
}

struct WaitingDial {
    caller: Arc<UnixStream>,
    accept: SyncSender<Accepted>,
}

struct Accepted {
    stream: UnixStream,
    _seat: Seat,
}

struct Seat(Arc<Switchboard>);

impl Drop for Seat {
    fn drop(&mut self) {
        self.0.lines().joined -= 1;
    }
}

impl Switchboard {
    fn lines(&self) -> MutexGuard<'_, Lines> {
        self.lines.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn listen(self: &Arc<Self>, listener: &UnixListener) {
        for stream in listener.incoming() {
            match stream {
                Ok(stream) => {
                    let switchboard = Arc::clone(self);
                    let served = thread::Builder::new().spawn(move || switchboard.serve(stream));
                    if let Err(error) = served {
                        eprintln!("noa-hub: dropped a connection: {error}");
                    }
                }
                Err(error) if error.kind() == ErrorKind::ConnectionAborted => {}
                Err(source) => {
                    let _ = self.end.send(End::Failed(HubError::Io {
                        doing: "cannot take a connection",
                        source,
                    }));
                    return;
                }
            }
        }
    }

    fn serve(self: &Arc<Self>, stream: UnixStream) {
        match wire::receive(&stream, HEADER_TIME) {
            Ok(Request::Dial { from, key }) => self.dial(stream, from, key),
            Ok(Request::Accept { id }) => self.accept(stream, &id),
            Ok(Request::Replace) => {
                let _ = self.end.send(End::Replaced);
            }
            Err(error) => refuse(&stream, &error.to_string()),
        }
    }

    fn dial(&self, stream: UnixStream, from: DeviceName, key: PublicKey) {
        let id = match DialId::random() {
            Ok(id) => id,
            Err(error) => return refuse(&stream, &error.to_string()),
        };
        let stream = Arc::new(stream);
        let (accept, accepts) = mpsc::sync_channel(1);
        {
            let mut lines = self.lines();
            lines
                .waiting
                .retain(|_, dial| !wire::peer_is_gone(&dial.caller));
            if lines.waiting.len() >= MAX_WAITING_DIALS {
                drop(lines);
                return refuse(&stream, "too many dials wait at the device");
            }
            let caller = Arc::clone(&stream);
            lines
                .waiting
                .insert(id.clone(), WaitingDial { caller, accept });
        }
        let event = Event::Dial {
            id: id.clone(),
            from,
            key,
        };
        if !self.events.send(event) {
            self.lines().waiting.remove(&id);
            return refuse(&stream, "the device does not read its events");
        }
        match self.wait_for_accept(&id, &accepts) {
            Some(accepted) => join(&stream, &accepted.stream),
            None => refuse(&stream, "the device did not accept in time"),
        }
    }

    fn wait_for_accept(&self, id: &DialId, accepts: &Receiver<Accepted>) -> Option<Accepted> {
        if let Ok(accepted) = accepts.recv_timeout(ACCEPT_TIME) {
            return Some(accepted);
        }
        let expired = self.lines().waiting.remove(id).is_some();
        if expired { None } else { accepts.recv().ok() }
    }

    fn accept(self: &Arc<Self>, stream: UnixStream, id: &DialId) {
        let dial = {
            let mut lines = self.lines();
            if lines.joined >= MAX_JOINED_STREAMS {
                Err("too many streams are open at the device")
            } else if let Some(dial) = lines.waiting.remove(id) {
                lines.joined += 1;
                Ok((dial, Seat(Arc::clone(self))))
            } else {
                Err("no such dial waits here")
            }
        };
        match dial {
            Ok((dial, seat)) => {
                let _ = dial.accept.send(Accepted {
                    stream,
                    _seat: seat,
                });
            }
            Err(reason) => refuse(&stream, reason),
        }
    }
}

fn refuse(stream: &UnixStream, reason: &str) {
    let _ = wire::send(
        stream,
        &Reply::Refused {
            reason: reason.to_owned(),
        },
    );
}

fn join(dialer: &UnixStream, acceptor: &UnixStream) {
    let begin = |stream: &UnixStream| {
        stream.set_write_timeout(Some(wire::HANGUP_POLL))?;
        wire::send(stream, &Reply::Joined)
    };
    if begin(dialer).is_err() {
        return refuse(acceptor, "the caller is gone");
    }
    if begin(acceptor).is_err() {
        return;
    }
    let [dialer_is_done, acceptor_is_done] = [AtomicBool::new(false), AtomicBool::new(false)];
    thread::scope(|scope| {
        scope.spawn(|| pass_on(dialer, acceptor, &dialer_is_done, &acceptor_is_done));
        pass_on(acceptor, dialer, &acceptor_is_done, &dialer_is_done);
    });
}

fn pass_on(from: &UnixStream, to: &UnixStream, from_is_done: &AtomicBool, to_is_done: &AtomicBool) {
    let from_died = || wire::peer_is_gone(from) && !to_is_done.load(Ordering::Acquire);
    let output = UnlessStalled {
        to,
        give_up: from_died,
    };
    if wire::copy(from, output).is_ok() {
        from_is_done.store(true, Ordering::Release);
    }
    let _ = to.shutdown(Shutdown::Write);
    while !to_is_done.load(Ordering::Acquire) {
        if from_died() {
            let _ = to.shutdown(Shutdown::Both);
            return;
        }
        thread::sleep(wire::HANGUP_POLL);
    }
}

struct UnlessStalled<'a, F> {
    to: &'a UnixStream,
    give_up: F,
}

impl<F: Fn() -> bool> Write for UnlessStalled<'_, F> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        loop {
            match self.to.write(bytes) {
                Err(error) if error.kind() == ErrorKind::WouldBlock && !(self.give_up)() => {}
                result => return result,
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
