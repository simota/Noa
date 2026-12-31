//! Follows the windows of one remote device over one connection
//! (`docs/specs/remote-control.md` §4.5, §5.1).

use std::collections::VecDeque;
use std::convert::Infallible;
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender};
use noa_ipc::layout::SplitChild;
use noa_ipc::{
    ApplyLayoutParams, CAPABILITY_REMOTE_WINDOWS_V1, Client, ClientError, ErrorCode, EventKind,
    LayoutApplied, LayoutChange, Notification, Scope, ScopeSet, WindowLayout, WireId,
};
use parking_lot::Mutex;

use crate::remote_attach::{DeviceLink, LinkAccess, reconnect_delay};

#[cfg(test)]
mod tests;

const LISTING_INTERVAL: Duration = Duration::from_secs(1);
const OPEN_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Clone, Debug, PartialEq)]
pub enum MirrorEvent {
    Replaced {
        instance: String,
        windows: Vec<WindowLayout>,
    },
    Changed {
        windows: Vec<WindowLayout>,
        removed: Vec<u64>,
    },
    Away {
        reason: AwayReason,
    },
    Unsupported,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AwayReason {
    LinkDown,
    LinkChanged,
    ConnectionEnded(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApplyError {
    Stale { current: u64 },
    Refused { message: String },
    Superseded,
    Away,
    Unknown,
}

pub type Reply = Box<dyn FnOnce(Result<LayoutApplied, ApplyError>) + Send>;

pub struct MirrorSync {
    shared: Arc<Shared>,
    _ends_the_link_watch: Sender<Infallible>,
}

impl MirrorSync {
    pub fn start(
        link: Arc<dyn DeviceLink>,
        sink: impl FnMut(MirrorEvent) + Send + 'static,
    ) -> io::Result<Self> {
        let (wakes, waker) = UnixStream::pair()?;
        wakes.set_nonblocking(true)?;
        waker.set_nonblocking(true)?;
        let (change_tx, changes) = crossbeam_channel::bounded(1);
        link.wake_on_change(change_tx);
        let shared = Arc::new(Shared {
            link,
            waker,
            state: Mutex::default(),
        });
        let (ends_the_link_watch, ended) = crossbeam_channel::bounded(0);
        let sync = Self {
            shared: Arc::clone(&shared),
            _ends_the_link_watch: ends_the_link_watch,
        };
        let watched = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("noa-mirror-link".to_owned())
            .spawn(move || watched.watch_link(&changes, &ended))?;
        let worker = Worker {
            shared,
            wakes,
            sink,
            told_away: None,
            next_listing: None,
            failures: 0,
        };
        std::thread::Builder::new()
            .name("noa-mirror-sync".to_owned())
            .spawn(move || worker.run())?;
        Ok(sync)
    }

    pub fn apply(
        &self,
        group: u64,
        expected_revision: Option<u64>,
        change: LayoutChange,
        reply: Reply,
    ) {
        let order = Order {
            params: ApplyLayoutParams {
                window_group_id: WireId(group),
                expected_revision,
                change,
            },
            reply,
        };
        let mut state = self.shared.state.lock();
        if !state.takes_orders {
            drop(state);
            return (order.reply)(Err(ApplyError::Away));
        }
        let superseded = state.waiting.push(order);
        drop(state);
        self.shared.wake();
        if let Some(superseded) = superseded {
            (superseded.reply)(Err(ApplyError::Superseded));
        }
    }
}

impl Drop for MirrorSync {
    fn drop(&mut self) {
        let mut state = self.shared.state.lock();
        state.stopped = true;
        state.hang_up();
        drop(state);
        self.shared.wake();
    }
}

struct Order {
    params: ApplyLayoutParams,
    reply: Reply,
}

impl Order {
    fn divider(&self) -> Option<(WireId, WireId, &[SplitChild])> {
        match &self.params.change {
            LayoutChange::SetRatio {
                window_id, path, ..
            } => Some((self.params.window_group_id, *window_id, path)),
            _ => None,
        }
    }
}

#[derive(Default)]
struct Waiting(VecDeque<Order>);

impl Waiting {
    fn push(&mut self, order: Order) -> Option<Order> {
        let superseded = order.divider().and_then(|divider| {
            self.0
                .iter()
                .enumerate()
                .rev()
                .map_while(|(at, earlier)| Some((at, earlier.divider()?)))
                .find(|(_, earlier)| *earlier == divider)
                .map(|(at, _)| at)
        });
        let superseded = superseded.and_then(|at| self.0.remove(at));
        self.0.push_back(order);
        superseded
    }
}

#[derive(Default)]
struct State {
    stopped: bool,
    takes_orders: bool,
    waiting: Waiting,
    connection: Option<Connection>,
}

impl State {
    fn hang_up(&self) {
        if let Some(connection) = &self.connection {
            let _ = connection.socket.shutdown(Shutdown::Both);
        }
    }
}

struct Connection {
    access: LinkAccess,
    socket: UnixStream,
}

struct Shared {
    link: Arc<dyn DeviceLink>,
    waker: UnixStream,
    state: Mutex<State>,
}

impl Shared {
    fn wake(&self) {
        let _ = (&self.waker).write(&[0]);
    }

    fn is_stopped(&self) -> bool {
        self.state.lock().stopped
    }

    fn link_still_gives(&self, access: &LinkAccess) -> bool {
        self.link
            .access_if_up()
            .is_some_and(|now| now.is_same_as(access))
    }

    fn watch_link(&self, changes: &Receiver<()>, ended: &Receiver<Infallible>) {
        loop {
            crossbeam_channel::select! {
                recv(changes) -> change => if change.is_err() {
                    return;
                },
                recv(ended) -> _ => return,
            }
            let connection = self
                .state
                .lock()
                .connection
                .as_ref()
                .map(|c| c.access.clone());
            if connection.is_some_and(|access| !self.link_still_gives(&access)) {
                self.state.lock().hang_up();
            }
            self.wake();
        }
    }
}

struct Worker<S> {
    shared: Arc<Shared>,
    wakes: UnixStream,
    sink: S,
    told_away: Option<AwayReason>,
    next_listing: Option<Instant>,
    failures: u8,
}

impl<S: FnMut(MirrorEvent)> Worker<S> {
    fn run(mut self) {
        while !self.shared.is_stopped() {
            let Some(access) = self.shared.link.access_if_up() else {
                self.failures = 0;
                self.tell_away(AwayReason::LinkDown);
                self.sleep(None, None);
                continue;
            };
            let Err(end) = self.follow(&access);
            self.give_up_connection();
            match self.shared.link.access_if_up() {
                Some(now) if now.is_same_as(&access) => {
                    self.tell_away(AwayReason::ConnectionEnded(end.to_string()));
                    self.failures = self.failures.saturating_add(1);
                    self.wait_to_retry(&access);
                }
                Some(_) => {
                    self.failures = 0;
                    self.tell_away(AwayReason::LinkChanged);
                }
                None => {}
            }
        }
    }

    fn follow(&mut self, access: &LinkAccess) -> Result<Infallible, ClientError> {
        let socket = Client::open_unix(&access.socket, OPEN_TIMEOUT)?;
        self.shared.state.lock().connection = Some(Connection {
            access: access.clone(),
            socket: socket.try_clone().map_err(lost)?,
        });
        self.check_wanted(access)?;
        let mut client = access.connect_over(socket.try_clone().map_err(lost)?, scopes())?;
        if !client.has_capability(CAPABILITY_REMOTE_WINDOWS_V1) {
            self.failures = 0;
            self.tell(MirrorEvent::Unsupported);
            loop {
                self.check_wanted(access)?;
                if client.received_notification()?.is_none() {
                    self.sleep(Some(&socket), None);
                }
            }
        }

        client.subscribe(&[EventKind::Layout], None)?;
        let mut must_list = true;
        loop {
            self.check_wanted(access)?;
            if must_list && self.may_list() {
                let arrived_before = readable_changes(&mut client)?;
                let windows = client.list_windows()?;
                must_list = false;
                self.failures = 0;
                self.shared.state.lock().takes_orders = true;
                self.tell(MirrorEvent::Replaced {
                    instance: client.server_instance_id().to_owned(),
                    windows,
                });
                for change in arrived_before {
                    self.tell(change);
                }
                continue;
            }
            let order = self.shared.state.lock().waiting.0.pop_front();
            let sent = order.is_some();
            if let Some(order) = order {
                must_list |= send(&mut client, order)?;
            }
            if must_list {
                if !sent {
                    self.sleep(None, self.next_listing);
                }
                continue;
            }
            match client.received_notification() {
                Ok(Some(Notification::Layout {
                    windows,
                    removed_window_group_ids: removed,
                    dropped: false,
                })) => self.tell(MirrorEvent::Changed { windows, removed }),
                Ok(Some(notification)) => must_list = notification.dropped(),
                Ok(None) if sent => {}
                Ok(None) => self.sleep(Some(&socket), None),
                Err(ClientError::Protocol(_)) => must_list = true,
                Err(error) => return Err(error),
            }
        }
    }

    fn check_wanted(&self, access: &LinkAccess) -> Result<(), ClientError> {
        if self.shared.is_stopped() || !self.shared.link_still_gives(access) {
            Err(ClientError::Closed("the link has changed".to_owned()))
        } else {
            Ok(())
        }
    }

    fn may_list(&mut self) -> bool {
        let now = Instant::now();
        let may = self.next_listing.is_none_or(|next| next <= now);
        if may {
            self.next_listing = Some(now + LISTING_INTERVAL);
        }
        may
    }

    fn give_up_connection(&self) {
        let mut state = self.shared.state.lock();
        state.connection = None;
        state.takes_orders = false;
        let waiting = std::mem::take(&mut state.waiting);
        drop(state);
        for order in waiting.0 {
            (order.reply)(Err(ApplyError::Away));
        }
    }

    fn wait_to_retry(&mut self, access: &LinkAccess) {
        let until = Instant::now() + reconnect_delay(self.failures);
        while Instant::now() < until
            && !self.shared.is_stopped()
            && self.shared.link_still_gives(access)
        {
            self.sleep(None, Some(until));
        }
    }

    fn tell_away(&mut self, reason: AwayReason) {
        if self.told_away.as_ref() != Some(&reason) {
            self.tell(MirrorEvent::Away {
                reason: reason.clone(),
            });
            self.told_away = Some(reason);
        }
    }

    fn tell(&mut self, event: MirrorEvent) {
        self.told_away = None;
        if !self.shared.is_stopped() {
            (self.sink)(event);
        }
    }

    fn sleep(&self, socket: Option<&UnixStream>, until: Option<Instant>) {
        let wait = until.map_or(-1, |until| {
            let left = until.saturating_duration_since(Instant::now());
            i32::try_from(left.as_nanos().div_ceil(1_000_000)).unwrap_or(i32::MAX)
        });
        let mut polled = [
            self.wakes.as_raw_fd(),
            // POSIX poll(): an entry whose fd is negative is ignored.
            socket.map_or(-1, AsRawFd::as_raw_fd),
        ]
        .map(|fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        });
        // SAFETY: `polled` holds two entries.
        unsafe { libc::poll(polled.as_mut_ptr(), 2, wait) };
        while matches!((&self.wakes).read(&mut [0; 64]), Ok(1..)) {}
    }
}

fn scopes() -> ScopeSet {
    let mut scopes = ScopeSet::empty();
    for scope in [Scope::Read, Scope::Control, Scope::Input] {
        scopes.insert(scope);
    }
    scopes
}

fn lost(error: io::Error) -> ClientError {
    ClientError::Transport(error.to_string())
}

fn readable_changes(client: &mut Client) -> Result<Vec<MirrorEvent>, ClientError> {
    let mut changes = Vec::new();
    loop {
        match client.received_notification() {
            Ok(Some(Notification::Layout {
                windows,
                removed_window_group_ids: removed,
                dropped: false,
            })) => changes.push(MirrorEvent::Changed { windows, removed }),
            Ok(Some(_)) | Err(ClientError::Protocol(_)) => {}
            Ok(None) => return Ok(changes),
            Err(error) => return Err(error),
        }
    }
}

fn send(client: &mut Client, order: Order) -> Result<bool, ClientError> {
    let (answer, must_list) = match client.apply_layout(&order.params) {
        Ok(applied) => (Ok(applied), Ok(false)),
        Err(ClientError::StaleRevision { current }) => {
            (Err(ApplyError::Stale { current }), Ok(false))
        }
        Err(ClientError::Rpc { code, .. }) if code == ErrorCode::OutcomeUnknown.code() => {
            (Err(ApplyError::Unknown), Ok(false))
        }
        Err(ClientError::Rpc { message, .. } | ClientError::InvalidInput(message)) => {
            (Err(ApplyError::Refused { message }), Ok(false))
        }
        Err(ClientError::Protocol(_)) => (Err(ApplyError::Unknown), Ok(true)),
        Err(error) => (Err(ApplyError::Unknown), Err(error)),
    };
    (order.reply)(answer);
    must_list
}
