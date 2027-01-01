//! Follows the windows of one remote device over one connection
//! (`docs/specs/remote-control.md` §4.5, §5.1).

use std::collections::{HashMap, VecDeque};
use std::convert::Infallible;
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::ops::ControlFlow;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use noa_grid::{AgentBlock, AgentState, AgentStatus};
use noa_ipc::layout::SplitChild;
use noa_ipc::{
    ApplyLayoutParams, CAPABILITY_REMOTE_WINDOWS_V1, Client, ClientError, ClosingPane, ErrorCode,
    EventKind, LayoutApplied, LayoutChange, Notification, Panel, PanelAgent, PanelField, Scope,
    ScopeSet, WindowLayout, WireId,
};
use parking_lot::Mutex;

use crate::mirror::tab_panes;
use crate::remote_attach::{DeviceLink, LinkAccess, reconnect_delay};
use crate::sidebar::format_cwd;

#[cfg(test)]
mod tests;

const LISTING_INTERVAL: Duration = Duration::from_secs(1);
const OPEN_TIMEOUT: Duration = Duration::from_secs(1);
const MAX_SKIPPED_BEFORE_A_LISTING: usize = 256;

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
    Panels {
        panels: Vec<HostPanel>,
        removed: Vec<u64>,
        are_all: bool,
    },
    Away {
        reason: AwayReason,
    },
    Unsupported,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostPanel {
    pub pane: u64,
    pub process: Option<String>,
    pub agent: Option<AgentStatus>,
    pub agent_without_report: Option<String>,
    pub attention: bool,
    pub busy: bool,
    pub cwd: String,
    pub directory: String,
}

const SHOWN_FIELDS: [PanelField; 5] = [
    PanelField::Agent,
    PanelField::Attention,
    PanelField::Busy,
    PanelField::Cwd,
    PanelField::Process,
];

impl HostPanel {
    fn of(panel: Panel, home_there: Option<&str>) -> Self {
        let kind = panel.agent.as_ref().and_then(|agent| agent.kind.clone());
        let agent = panel.agent.and_then(agent_status);
        Self {
            pane: panel.pane_id.0,
            process: panel.process,
            agent_without_report: kind.filter(|_| agent.is_none()),
            agent,
            attention: panel.attention,
            busy: panel.busy,
            cwd: format_cwd(&panel.cwd, home_there, usize::MAX),
            directory: panel.cwd,
        }
    }

    pub(crate) fn known_directory(&self) -> Option<PathBuf> {
        let directory = PathBuf::from(&self.directory);
        directory.is_absolute().then_some(directory)
    }

    pub(crate) fn beside(&self, title: &str) -> String {
        let listed = [self.process.as_deref().unwrap_or_default(), &self.cwd];
        let shown = listed.into_iter().filter(|part| !part.is_empty());
        std::iter::once(title)
            .chain(shown)
            .collect::<Vec<_>>()
            .join(" · ")
    }
}

fn agent_status(told: PanelAgent) -> Option<AgentStatus> {
    let state = match told.state?.as_str() {
        "running" => AgentState::Running,
        "permission" => AgentState::Permission,
        "input" => AgentState::Input,
        "finished" => AgentState::Finished,
        "error" => AgentState::Error,
        _ => return None,
    };
    Some(AgentStatus {
        state,
        detail: told.detail.unwrap_or_default(),
        blocked: told.blocked.and_then(|blocked| {
            [AgentBlock::Permission, AgentBlock::Question]
                .into_iter()
                .find(|block| block.wire_name() == blocked)
        }),
        app: told.kind,
    })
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
    LastPane,
    ProgramsRunning { panes: Vec<ClosingPane> },
    Superseded,
    HostStartedAgain,
    Away,
    Unknown,
}

pub type Reply = Box<dyn FnOnce(Result<LayoutApplied, ApplyError>) + Send>;

pub struct MirrorSync {
    shared: Arc<Shared>,
}

impl MirrorSync {
    pub fn start(
        link: Arc<dyn DeviceLink>,
        sink: impl FnMut(MirrorEvent) + Send + 'static,
    ) -> io::Result<Self> {
        let (wakes, waker) = UnixStream::pair()?;
        wakes.set_nonblocking(true)?;
        waker.set_nonblocking(true)?;
        let shared = Arc::new(Shared {
            link,
            waker,
            state: Mutex::default(),
        });
        let woken = Arc::downgrade(&shared);
        shared
            .link
            .wake_on_change(Box::new(move |access| match woken.upgrade() {
                Some(shared) => {
                    shared.link_changed_to(access);
                    ControlFlow::Continue(())
                }
                None => ControlFlow::Break(()),
            }));
        let sync = Self {
            shared: Arc::clone(&shared),
        };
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
        instance: &str,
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
        let refusal = match state.takes_orders_for.as_deref() {
            None => Some(ApplyError::Away),
            Some(connected) if connected != instance => Some(ApplyError::HostStartedAgain),
            Some(_) => None,
        };
        if let Some(refusal) = refusal {
            drop(state);
            return (order.reply)(Err(refusal));
        }
        let State { waiting, homes, .. } = &mut *state;
        let superseded = waiting.push(order, homes);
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

    fn may_reshape(&self, group: WireId, tab: WireId, homes: &Homes) -> bool {
        let is_in_group = |pane: &WireId| {
            let sent_to = self.params.window_group_id;
            homes.0.get(&pane.0).map_or(sent_to, |home| WireId(*home)) == group
        };
        match &self.params.change {
            LayoutChange::SetRatio { .. }
            | LayoutChange::SetTitle { .. }
            | LayoutChange::SetAutoApprove { .. }
            | LayoutChange::MoveTab { .. }
            | LayoutChange::NewTab { .. }
            | LayoutChange::NewWindow { .. } => false,
            LayoutChange::Equalize { window_id }
            | LayoutChange::MoveTabToNewWindow { window_id }
            | LayoutChange::CloseTab { window_id, .. } => *window_id == tab,
            LayoutChange::ClosePane { pane_id, .. }
            | LayoutChange::Float { pane_id, .. }
            | LayoutChange::Split {
                from_pane_id: pane_id,
                ..
            } => is_in_group(pane_id),
            LayoutChange::MovePane {
                pane_id,
                target_pane_id,
                ..
            }
            | LayoutChange::SwapPanes {
                pane_id,
                target_pane_id,
            } => is_in_group(pane_id) || is_in_group(target_pane_id),
        }
    }
}

#[derive(Default)]
struct Homes(HashMap<u64, u64>);

impl Homes {
    fn change(&mut self, windows: &[WindowLayout], removed: &[u64]) {
        self.0.retain(|_, home| {
            !removed.contains(home) && windows.iter().all(|now| now.window_group_id.0 != *home)
        });
        for window in windows {
            let panes = window.tabs.iter().flat_map(tab_panes);
            self.0
                .extend(panes.map(|pane| (pane, window.window_group_id.0)));
        }
    }
}

#[derive(Default)]
struct Waiting(VecDeque<Order>);

impl Waiting {
    fn push(&mut self, order: Order, homes: &Homes) -> Option<Order> {
        let superseded = order.divider().and_then(|divider| {
            let (group, tab, _) = divider;
            self.0
                .iter()
                .enumerate()
                .rev()
                .take_while(|(_, earlier)| !earlier.may_reshape(group, tab, homes))
                .find(|(_, earlier)| earlier.divider() == Some(divider))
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
    takes_orders_for: Option<String>,
    waiting: Waiting,
    homes: Homes,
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

    fn link_changed_to(&self, now: Option<&LinkAccess>) {
        let state = self.state.lock();
        if let Some(connection) = &state.connection
            && !now.is_some_and(|now| now.is_same_as(&connection.access))
        {
            state.hang_up();
        }
        drop(state);
        self.wake();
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

        client.subscribe_with(
            &[EventKind::Layout, EventKind::StateChanged],
            None,
            Some(&SHOWN_FIELDS),
        )?;
        let mut must_list = true;
        let mut last_listing_was_unreadable = false;
        loop {
            self.check_wanted(access)?;
            if must_list && self.may_list() {
                match self.list(&mut client) {
                    Ok(windows) => {
                        must_list = false;
                        last_listing_was_unreadable = false;
                        self.failures = 0;
                        let instance = client.server_instance_id().to_owned();
                        let mut state = self.shared.state.lock();
                        state.takes_orders_for = Some(instance.clone());
                        state.homes = Homes::default();
                        state.homes.change(&windows, &[]);
                        drop(state);
                        self.tell(MirrorEvent::Replaced { instance, windows });
                        self.list_panels(&mut client)?;
                    }
                    Err(ClientError::Protocol(_)) if !last_listing_was_unreadable => {
                        last_listing_was_unreadable = true;
                    }
                    Err(error) => return Err(error),
                }
                continue;
            }
            let order = self.shared.state.lock().waiting.0.pop_front();
            let sent = order.is_some();
            if let Some(order) = order {
                must_list |= send(&mut client, order)?;
            }
            match client.received_notification() {
                Ok(Some(_)) if must_list => {}
                Ok(Some(Notification::Layout {
                    windows,
                    removed_window_group_ids: removed,
                    dropped: false,
                })) => {
                    let mut state = self.shared.state.lock();
                    state.homes.change(&windows, &removed);
                    drop(state);
                    self.tell(MirrorEvent::Changed { windows, removed });
                }
                Ok(Some(Notification::StateChanged {
                    panels,
                    removed_pane_ids: removed,
                    dropped: false,
                })) => self.tell_panels(&client, panels, removed, false),
                Ok(Some(notification)) => must_list = notification.dropped(),
                Ok(None) if sent => {}
                Ok(None) => {
                    let until = self.next_listing.filter(|_| must_list);
                    self.sleep(Some(&socket), until);
                }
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

    fn may_list(&self) -> bool {
        self.next_listing.is_none_or(|next| next <= Instant::now())
    }

    fn list(&mut self, client: &mut Client) -> Result<Vec<WindowLayout>, ClientError> {
        for _ in 0..MAX_SKIPPED_BEFORE_A_LISTING {
            match client.received_notification() {
                Ok(Some(_)) | Err(ClientError::Protocol(_)) => {}
                Ok(None) => break,
                Err(error) => return Err(error),
            }
        }
        let listed = client.list_windows();
        self.next_listing = Some(Instant::now() + LISTING_INTERVAL);
        client.discard_received_notifications();
        listed
    }

    fn list_panels(&mut self, client: &mut Client) -> Result<(), ClientError> {
        match client.list_panels() {
            Ok(panels) => self.tell_panels(client, panels, Vec::new(), true),
            Err(error @ (ClientError::Rpc { .. } | ClientError::Protocol(_))) => {
                log::warn!("the panes of a device could not be described: {error}");
            }
            Err(error) => return Err(error),
        }
        Ok(())
    }

    fn tell_panels(
        &mut self,
        client: &Client,
        panels: Vec<Panel>,
        removed: Vec<u64>,
        are_all: bool,
    ) {
        if panels.is_empty() && removed.is_empty() {
            return;
        }
        let home_there = client.home_dir();
        let panels = panels.into_iter();
        self.tell(MirrorEvent::Panels {
            panels: panels
                .map(|panel| HostPanel::of(panel, home_there))
                .collect(),
            removed,
            are_all,
        });
    }

    fn give_up_connection(&self) {
        let mut state = self.shared.state.lock();
        state.connection = None;
        state.takes_orders_for = None;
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

fn send(client: &mut Client, order: Order) -> Result<bool, ClientError> {
    let (answer, must_list) = match client.apply_layout(&order.params) {
        Ok(applied) => (Ok(applied), Ok(false)),
        Err(ClientError::StaleRevision { current }) => {
            (Err(ApplyError::Stale { current }), Ok(false))
        }
        Err(ClientError::LastPane) => (Err(ApplyError::LastPane), Ok(false)),
        Err(ClientError::ProgramsRunning { panes }) => {
            (Err(ApplyError::ProgramsRunning { panes }), Ok(false))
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
