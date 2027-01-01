use std::io::Write;
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use crossbeam_channel::{Receiver, Sender};
use noa_ipc::backend::{GridResult, IpcBackend, PaneRef, TextResult, WindowRef};
use noa_ipc::{Broadcaster, IpcError};

use super::*;
use crate::remote_attach::device_tests::{
    EchoShell, FakeLink, ForwardedServer, PATIENCE, wait_until,
};
use crate::remote_attach::{LinkWake, PanesHere};

const OTHER_INSTANCE: &str = "0123456789abcdef0123456789abcdef";
const PATIENT: Timeouts = Timeouts {
    open: PATIENCE,
    answer: PATIENCE,
};
const END_AFTER_DROP: Duration = Duration::from_secs(2);
const BEFORE_A_REQUEST_TIMES_OUT: Duration = Duration::from_secs(4);
const DROPPED: &str =
    r#"{"jsonrpc":"2.0","method":"noa.layout","params":{"dropped":true,"windows":[]}}"#;
const UNREADABLE_LAYOUT: &str = r#"{"jsonrpc":"2.0","method":"noa.layout","params":{"windows":7}}"#;
const NOT_JSON: &str = "layout";

type OnApply =
    Box<dyn Fn(Option<u64>, &LayoutChange) -> Result<LayoutApplied, IpcError> + Send + Sync>;

struct Windows {
    windows: Mutex<Vec<WindowLayout>>,
    listings: AtomicUsize,
    on_list: Box<dyn Fn() + Send + Sync>,
    applied: Mutex<Vec<(u64, LayoutChange)>>,
    on_apply: OnApply,
    panels: Mutex<Vec<Panel>>,
}

impl Default for Windows {
    fn default() -> Self {
        Self {
            windows: Mutex::new(vec![window(1, 1)]),
            listings: AtomicUsize::new(0),
            on_list: Box::new(|| {}),
            applied: Mutex::default(),
            on_apply: Box::new(|_, _| Ok(applied(2))),
            panels: Mutex::default(),
        }
    }
}

impl Windows {
    fn listings(&self) -> usize {
        self.listings.load(Ordering::Acquire)
    }

    fn applied(&self) -> Vec<LayoutChange> {
        let applied = self.applied.lock();
        applied.iter().map(|(_, change)| change.clone()).collect()
    }
}

impl IpcBackend for Windows {
    fn capabilities(&self) -> Vec<&'static str> {
        vec![CAPABILITY_REMOTE_WINDOWS_V1]
    }

    fn list_windows(&self) -> Result<Vec<WindowLayout>, IpcError> {
        let windows = self.windows.lock().clone();
        self.listings.fetch_add(1, Ordering::AcqRel);
        (self.on_list)();
        Ok(windows)
    }

    fn apply_layout(
        &self,
        group: WindowRef,
        expected_revision: Option<u64>,
        change: LayoutChange,
    ) -> Result<LayoutApplied, IpcError> {
        self.applied.lock().push((group, change.clone()));
        (self.on_apply)(expected_revision, &change)
    }

    fn list_panels(&self) -> Arc<Vec<Panel>> {
        Arc::new(self.panels.lock().clone())
    }

    fn home_dir(&self) -> Option<String> {
        Some("/Users/home".to_owned())
    }

    fn get_text(
        &self,
        _: PaneRef,
        _: noa_ipc::TextSource,
        _: usize,
    ) -> Result<TextResult, IpcError> {
        Err(IpcError::Unsupported("get_text"))
    }

    fn get_grid(&self, _: PaneRef, _: u64, _: u64) -> Result<GridResult, IpcError> {
        Err(IpcError::Unsupported("get_grid"))
    }

    fn send_text(&self, _: PaneRef, _: &str, _: bool, _: bool, _: bool) -> Result<(), IpcError> {
        Err(IpcError::Unsupported("send_text"))
    }

    fn focus_pane(&self, _: PaneRef) -> Result<(), IpcError> {
        Err(IpcError::Unsupported("focus_pane"))
    }

    fn new_tab(&self, _: Option<WindowRef>) -> Result<PaneRef, IpcError> {
        Err(IpcError::Unsupported("new_tab"))
    }

    fn split(&self, _: PaneRef, _: noa_ipc::SplitDirection) -> Result<PaneRef, IpcError> {
        Err(IpcError::Unsupported("split"))
    }

    fn close_pane(&self, _: PaneRef) -> Result<(), IpcError> {
        Err(IpcError::Unsupported("close_pane"))
    }
}

struct Host {
    windows: Arc<Windows>,
    broadcaster: Broadcaster,
    forwarded: ForwardedServer,
}

impl Host {
    fn start(name: &str) -> Self {
        Self::with(name, Windows::default())
    }

    fn with(name: &str, windows: Windows) -> Self {
        let instance = noa_ipc::server::server_instance_id();
        Self::with_all(name, instance, windows, Broadcaster::new())
    }

    fn with_all(name: &str, instance: &str, windows: Windows, broadcaster: Broadcaster) -> Self {
        let windows = Arc::new(windows);
        let forwarded = ForwardedServer::start_as(
            instance,
            windows.clone(),
            broadcaster.clone(),
            &format!("ms-{name}"),
            name,
        );
        Self {
            windows,
            broadcaster,
            forwarded,
        }
    }

    fn answers_on(&self, link: &FakeLink, token: &str) {
        link.come_up(&self.forwarded.socket, token);
    }

    fn link(&self, token: &str) -> Arc<FakeLink> {
        let link = FakeLink::down();
        self.answers_on(&link, token);
        link
    }

    fn sends_at_once(&self, times: usize, text: &str) {
        self.sends(&vec![text; times]);
    }

    fn sends(&self, texts: &[&str]) {
        let relayed = self.forwarded.relayed.lock();
        let mut near = relayed.last().unwrap();
        let _turn = self.forwarded.writing.lock();
        near.write_all(&frames(texts)).unwrap();
    }

    fn sends_without_a_pause(&self, texts: &[&str]) -> Sender<Infallible> {
        let frames = frames(texts).repeat(100);
        let relayed = self.forwarded.relayed.lock();
        let mut near = relayed.last().unwrap().try_clone().unwrap();
        holds_more_than_is_read_between_two_writes(&near);
        let writing = self.forwarded.writing.clone();
        let (goes_on, ended) = crossbeam_channel::bounded(0);
        std::thread::spawn(move || {
            while ended.try_recv() == Err(crossbeam_channel::TryRecvError::Empty) {
                let _turn = writing.lock();
                if near.write_all(&frames).is_err() {
                    return;
                }
            }
        });
        goes_on
    }

    fn cuts_the_connection(&self) {
        let relayed = self.forwarded.relayed.lock();
        relayed.last().unwrap().shutdown(Shutdown::Both).unwrap();
    }
}

fn holds_more_than_is_read_between_two_writes(socket: &UnixStream) {
    let bytes: libc::c_int = 256 * 1024;
    // SAFETY: the option value is one c_int that outlives the call.
    let set = unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_SNDBUF,
            std::ptr::from_ref(&bytes).cast(),
            size_of_val(&bytes) as libc::socklen_t,
        )
    };
    assert_eq!(set, 0);
}

fn frames(texts: &[&str]) -> Vec<u8> {
    let mut frames = Vec::new();
    for text in texts {
        // RFC 6455 §5.2: 126 announces a 16-bit payload length.
        frames.extend_from_slice(&[0x81, 126]);
        frames.extend_from_slice(&u16::try_from(text.len()).unwrap().to_be_bytes());
        frames.extend_from_slice(text.as_bytes());
    }
    frames
}

fn layout_message(windows: Vec<WindowLayout>, removed: &[u64], dropped: bool) -> String {
    serde_json::json!({
        "jsonrpc": "2.0",
        "method": "noa.layout",
        "params": noa_ipc::layout::LayoutParams {
            dropped,
            removed_window_group_ids: removed.iter().copied().map(WireId).collect(),
            windows,
        },
    })
    .to_string()
}

fn window(group: u64, revision: u64) -> WindowLayout {
    WindowLayout {
        revision,
        tabs: vec![noa_ipc::TabLayout {
            auto_approve: false,
            floats: Vec::new(),
            operated_by: None,
            root: Some(noa_ipc::LayoutNode::Pane {
                cols: 80,
                pane_id: WireId(group * 10),
                rows: 24,
            }),
            title: "sh".to_owned(),
            unlisted_splits: false,
            window_id: WireId(group),
        }],
        window_group_id: WireId(group),
    }
}

fn applied(revision: u64) -> LayoutApplied {
    LayoutApplied {
        pane_id: None,
        revision,
    }
}

fn ratio(window: u64, path: &[SplitChild], ratio: f64) -> LayoutChange {
    LayoutChange::SetRatio {
        window_id: WireId(window),
        path: path.to_vec(),
        ratio,
    }
}

fn equalize() -> LayoutChange {
    LayoutChange::Equalize {
        window_id: WireId(1),
    }
}

fn replaced(windows: Vec<WindowLayout>) -> MirrorEvent {
    MirrorEvent::Replaced {
        instance: noa_ipc::server::server_instance_id().to_owned(),
        windows,
    }
}

fn away(reason: AwayReason) -> MirrorEvent {
    MirrorEvent::Away { reason }
}

fn follow(link: &Arc<impl DeviceLink>) -> (MirrorSync, Receiver<MirrorEvent>) {
    let (told, events) = crossbeam_channel::unbounded();
    let sync = MirrorSync::start_within(PATIENT, link.clone(), move |event| {
        let _ = told.send(event);
    })
    .unwrap();
    (sync, events)
}

fn next<T>(received: &Receiver<T>) -> T {
    received.recv_timeout(PATIENCE).unwrap()
}

type Answer = Receiver<Result<LayoutApplied, ApplyError>>;

fn apply(sync: &MirrorSync, expected: Option<u64>, change: LayoutChange) -> Answer {
    apply_to(1, sync, expected, change)
}

fn apply_to(group: u64, sync: &MirrorSync, expected: Option<u64>, change: LayoutChange) -> Answer {
    let instance = noa_ipc::server::server_instance_id();
    apply_for(instance, group, sync, expected, change)
}

fn apply_for(
    instance: &str,
    group: u64,
    sync: &MirrorSync,
    expected: Option<u64>,
    change: LayoutChange,
) -> Answer {
    let (answer, answers) = crossbeam_channel::bounded(1);
    sync.apply(
        instance,
        group,
        expected,
        change,
        Box::new(move |result| answer.send(result).unwrap()),
    );
    answers
}

fn assert_ends_after_drop<L>(sync: MirrorSync, events: &Receiver<MirrorEvent>, link: &Arc<L>) {
    let dropped = Instant::now();
    drop(sync);
    let has_ended = || {
        Arc::strong_count(link) == 1
            && events.try_recv() == Err(crossbeam_channel::TryRecvError::Disconnected)
    };
    while !has_ended() {
        assert!(
            dropped.elapsed() < END_AFTER_DROP,
            "a thread is still there"
        );
        std::thread::yield_now();
    }
}

fn gate() -> (Sender<()>, impl Fn() + Send + Sync + 'static) {
    let (opens, opened) = crossbeam_channel::unbounded::<()>();
    (opens, move || {
        let _ = opened.recv();
    })
}

#[test]
fn a_change_between_the_subscription_and_the_list_follows_the_list() {
    let broadcaster = Broadcaster::new();
    let changes = broadcaster.clone();
    let windows = Windows {
        on_list: Box::new(move || changes.broadcast_layout(vec![window(1, 2)], vec![9])),
        ..Windows::default()
    };
    let instance = noa_ipc::server::server_instance_id();
    let host = Host::with_all("between", instance, windows, broadcaster);
    let link = host.link("between");
    let (sync, events) = follow(&link);

    assert_eq!(next(&events), replaced(vec![window(1, 1)]));
    assert_eq!(
        next(&events),
        MirrorEvent::Changed {
            windows: vec![window(1, 2)],
            removed: vec![9],
        }
    );
    host.broadcaster.broadcast_layout(vec![], vec![1]);
    assert_eq!(
        next(&events),
        MirrorEvent::Changed {
            windows: vec![],
            removed: vec![1],
        }
    );
    assert_ends_after_drop(sync, &events, &link);
}

#[test]
fn a_loss_or_an_unreadable_message_lists_again_but_only_once_a_second() {
    let host = Host::start("dropped");
    let link = host.link("dropped");
    let started = Instant::now();
    let (_sync, events) = follow(&link);
    assert_eq!(next(&events), replaced(vec![window(1, 1)]));

    for (revision, message) in (2..).zip([DROPPED, UNREADABLE_LAYOUT, NOT_JSON]) {
        *host.windows.windows.lock() = vec![window(1, revision)];
        host.sends_at_once(20, message);
        assert_eq!(next(&events), replaced(vec![window(1, revision)]));
    }
    assert_eq!(host.windows.listings(), 4);
    assert!(started.elapsed() >= 3 * LISTING_INTERVAL);
    host.broadcaster
        .broadcast_layout(vec![window(1, 5)], vec![]);
    assert_eq!(
        next(&events),
        MirrorEvent::Changed {
            windows: vec![window(1, 5)],
            removed: vec![],
        }
    );
}

#[test]
fn a_listing_is_not_followed_by_a_change_that_arrived_before_it() {
    let (opens, listing) = gate();
    let host = Host::with(
        "earlier",
        Windows {
            on_list: Box::new(listing),
            ..Windows::default()
        },
    );
    let link = host.link("earlier");
    let (_sync, events) = follow(&link);
    let older = layout_message(vec![window(2, 1)], &[], false);
    let its_removal = layout_message(vec![], &[2], true);

    wait_until("the first listing", || host.windows.listings() == 1);
    host.sends(&[&older]);
    opens.send(()).unwrap();
    assert_eq!(next(&events), replaced(vec![window(1, 1)]));

    host.sends(&[DROPPED, &older, &its_removal]);
    wait_until("the second listing", || host.windows.listings() == 2);
    host.sends(&[&older, &its_removal]);
    opens.send(()).unwrap();
    assert_eq!(next(&events), replaced(vec![window(1, 1)]));

    host.broadcaster
        .broadcast_layout(vec![window(1, 2)], vec![]);
    assert_eq!(
        next(&events),
        MirrorEvent::Changed {
            windows: vec![window(1, 2)],
            removed: vec![],
        }
    );
}

#[test]
fn messages_without_a_pause_stop_neither_the_listings_nor_a_change() {
    let (listed, listings) = crossbeam_channel::unbounded();
    let host = Host::with(
        "flood",
        Windows {
            on_list: Box::new(move || listed.send(Instant::now()).unwrap()),
            ..Windows::default()
        },
    );
    let link = host.link("flood");
    let (sync, events) = follow(&link);
    assert_eq!(next(&events), replaced(vec![window(1, 1)]));

    let change = layout_message(vec![window(1, 1)], &[], false);
    let _flood = host.sends_without_a_pause(&[DROPPED, &change, &change]);
    for _ in 0..3 {
        while !matches!(next(&events), MirrorEvent::Replaced { .. }) {}
        assert_eq!(next(&apply(&sync, None, equalize())), Ok(applied(2)));
    }
    let listings: Vec<Instant> = listings.try_iter().collect();
    assert!(listings.len() >= 4);
    for pair in listings.windows(2) {
        assert!(pair[1] - pair[0] >= LISTING_INTERVAL);
    }
}

#[test]
fn a_message_that_is_no_notification_and_no_answer_lists_again() {
    let (opens, answering) = gate();
    let host = Host::with(
        "nameless",
        Windows {
            on_apply: Box::new(move |_, _| {
                answering();
                Ok(applied(2))
            }),
            ..Windows::default()
        },
    );
    let link = host.link("nameless");
    let (sync, events) = follow(&link);
    assert_eq!(next(&events), replaced(vec![window(1, 1)]));

    let nameless = r#"{"jsonrpc":"2.0","method":7,"params":{"dropped":true}}"#;
    let numbered = r#"{"jsonrpc":"2.0","id":1,"method":"noa.layout","params":{"windows":[]}}"#;
    for (revision, message) in (2..).zip([nameless, numbered]) {
        *host.windows.windows.lock() = vec![window(1, revision)];
        host.sends(&[message]);
        assert_eq!(next(&events), replaced(vec![window(1, revision)]));
    }

    let answer = apply(&sync, None, equalize());
    wait_until("the change", || host.windows.applied().len() == 1);
    *host.windows.windows.lock() = vec![window(1, 4)];
    host.sends(&[nameless]);
    drop(opens);
    assert_eq!(next(&answer), Ok(applied(2)));
    assert_eq!(next(&events), replaced(vec![window(1, 4)]));

    let without_an_error =
        r#"{"jsonrpc":"2.0","id":1,"method":"noa.layout","params":{"windows":[]},"error":null}"#;
    *host.windows.windows.lock() = vec![window(1, 5)];
    host.sends(&[without_an_error]);
    assert_eq!(next(&events), replaced(vec![window(1, 5)]));
}

#[test]
fn a_connection_that_ends_is_made_again_to_the_same_instance() {
    let host = Host::start("again");
    let link = host.link("again");
    let (sync, events) = follow(&link);
    assert_eq!(next(&events), replaced(vec![window(1, 1)]));

    *host.windows.windows.lock() = vec![window(1, 5)];
    host.cuts_the_connection();
    assert!(matches!(
        next(&events),
        MirrorEvent::Away {
            reason: AwayReason::ConnectionEnded(_)
        }
    ));
    assert_eq!(next(&events), replaced(vec![window(1, 5)]));

    link.go_down();
    assert_eq!(next(&events), away(AwayReason::LinkDown));
    let answer = apply(&sync, None, equalize());
    assert_eq!(answer.try_recv(), Ok(Err(ApplyError::Away)));
    host.answers_on(&link, "again");
    assert_eq!(next(&events), replaced(vec![window(1, 5)]));
    assert_eq!(host.windows.applied(), []);
    assert_ends_after_drop(sync, &events, &link);
}

#[test]
fn a_host_that_was_started_again_is_listed_under_its_new_instance() {
    let host = Host::start("before");
    let link = host.link("before");
    let (sync, events) = follow(&link);
    assert_eq!(next(&events), replaced(vec![window(1, 1)]));

    link.go_down();
    assert_eq!(next(&events), away(AwayReason::LinkDown));
    drop(host);
    let restarted = Host::with_all(
        "after",
        OTHER_INSTANCE,
        Windows::default(),
        Broadcaster::new(),
    );
    restarted.answers_on(&link, "after");
    assert_eq!(
        next(&events),
        MirrorEvent::Replaced {
            instance: OTHER_INSTANCE.to_owned(),
            windows: vec![window(1, 1)],
        }
    );

    let meant_for_the_first_start = apply(&sync, None, equalize());
    assert_eq!(
        meant_for_the_first_start.try_recv(),
        Ok(Err(ApplyError::HostStartedAgain))
    );
    let last = ratio(1, &[], 0.5);
    let meant_for_this_start = apply_for(OTHER_INSTANCE, 1, &sync, Some(1), last.clone());
    assert_eq!(next(&meant_for_this_start), Ok(applied(2)));
    assert_eq!(restarted.windows.applied(), [last]);
}

#[test]
fn a_connection_that_still_answers_is_given_up_when_the_link_changes() {
    let old = Host::start("old");
    let new = Host::with(
        "new",
        Windows {
            windows: Mutex::new(vec![window(2, 1)]),
            ..Windows::default()
        },
    );
    let link = old.link("old");
    let (sync, events) = follow(&link);
    assert_eq!(next(&events), replaced(vec![window(1, 1)]));

    new.answers_on(&link, "new");
    assert_eq!(next(&events), away(AwayReason::LinkChanged));
    assert_eq!(next(&events), replaced(vec![window(2, 1)]));
    wait_until("the end of the old connection", || {
        old.forwarded.server.control_connection_count() == 0
    });
    old.broadcaster.broadcast_layout(vec![window(1, 2)], vec![]);
    new.broadcaster.broadcast_layout(vec![window(2, 2)], vec![]);
    assert_eq!(
        next(&events),
        MirrorEvent::Changed {
            windows: vec![window(2, 2)],
            removed: vec![],
        }
    );
    assert_eq!(next(&apply(&sync, None, equalize())), Ok(applied(2)));
    assert_eq!(old.windows.applied(), []);
    assert_eq!(new.windows.applied(), [equalize()]);
}

#[test]
fn a_change_of_the_link_also_ends_the_wait_for_an_answer() {
    let (_opens, silence) = gate();
    let silent = Host::with(
        "quiet",
        Windows {
            on_list: Box::new(silence),
            ..Windows::default()
        },
    );
    let new = Host::start("loud");
    let link = silent.link("quiet");
    let (_sync, events) = follow(&link);
    wait_until("the listing", || silent.windows.listings() == 1);

    let changed = Instant::now();
    new.answers_on(&link, "loud");
    assert_eq!(next(&events), away(AwayReason::LinkChanged));
    assert!(changed.elapsed() < BEFORE_A_REQUEST_TIMES_OUT);
    assert_eq!(next(&events), replaced(vec![window(1, 1)]));
}

#[test]
fn a_change_is_answered_with_what_the_host_said() {
    let host = Host::with(
        "apply",
        Windows {
            on_apply: Box::new(|expected, change| match (expected, change) {
                (_, LayoutChange::NewTab { .. }) => Ok(LayoutApplied {
                    pane_id: Some(WireId(77)),
                    revision: 8,
                }),
                (Some(7), _) => Ok(applied(8)),
                (Some(_), _) => Err(IpcError::StaleRevision { current: 7 }),
                (None, LayoutChange::MoveTab { .. }) => {
                    Err(IpcError::OutcomeUnknown("too slow".to_owned()))
                }
                (None, _) => Err(IpcError::InvalidParams("nothing to equalize".to_owned())),
            }),
            ..Windows::default()
        },
    );
    let link = host.link("apply");
    let (sync, events) = follow(&link);
    assert_eq!(next(&events), replaced(vec![window(1, 1)]));

    let answer = |expected, change| next(&apply(&sync, expected, change));
    let new_tab = LayoutChange::NewTab {
        from_pane_id: WireId(10),
    };
    assert_eq!(
        answer(None, new_tab),
        Ok(LayoutApplied {
            pane_id: Some(WireId(77)),
            revision: 8,
        })
    );
    assert_eq!(answer(Some(7), equalize()), Ok(applied(8)));
    assert_eq!(
        answer(Some(6), equalize()),
        Err(ApplyError::Stale { current: 7 })
    );
    assert_eq!(
        answer(None, equalize()),
        Err(ApplyError::Refused {
            message: "nothing to equalize".to_owned(),
        })
    );
    assert_eq!(
        answer(Some(7), ratio(1, &[], 2.0)),
        Err(ApplyError::Refused {
            message: "ratio must be within 0..1".to_owned(),
        })
    );
    let move_tab = LayoutChange::MoveTab {
        window_id: WireId(1),
        by: 1,
    };
    assert_eq!(answer(None, move_tab), Err(ApplyError::Unknown));
    assert_eq!(host.windows.applied().len(), 5);
    assert!(events.is_empty());
}

#[test]
fn a_refused_close_is_answered_with_its_reason() {
    let ending = vec![ClosingPane {
        kind: noa_ipc::ClosingPaneKind::Split,
        pane_id: WireId(10),
        program: Some("cargo".to_owned()),
        running: true,
    }];
    let named = ending.clone();
    let host = Host::with(
        "close",
        Windows {
            on_apply: Box::new(move |_, change| match change {
                LayoutChange::ClosePane { .. } => Err(IpcError::LastPane),
                _ => Err(IpcError::ProgramsRunning {
                    panes: named.clone(),
                }),
            }),
            ..Windows::default()
        },
    );
    let link = host.link("close");
    let (sync, events) = follow(&link);
    next(&events);

    let pane = LayoutChange::ClosePane {
        pane_id: WireId(10),
        confirmed: true,
        named: ending.clone(),
    };
    let tab = LayoutChange::CloseTab {
        window_id: WireId(1),
        confirmed: false,
        named: Vec::new(),
    };
    assert_eq!(
        next(&apply(&sync, None, pane.clone())),
        Err(ApplyError::LastPane)
    );
    assert_eq!(
        next(&apply(&sync, None, tab.clone())),
        Err(ApplyError::ProgramsRunning { panes: ending })
    );
    assert_eq!(host.windows.applied(), [pane, tab]);
}

#[test]
fn a_change_without_an_answer_is_unknown_and_neither_it_nor_a_waiting_one_is_sent_later() {
    let (opens, silence) = gate();
    let host = Host::with(
        "unknown",
        Windows {
            on_apply: Box::new(move |_, _| {
                silence();
                Ok(applied(2))
            }),
            ..Windows::default()
        },
    );
    let link = host.link("unknown");
    let (sync, events) = follow(&link);
    assert_eq!(next(&events), replaced(vec![window(1, 1)]));

    let sent = apply(&sync, None, equalize());
    wait_until("the change", || host.windows.applied().len() == 1);
    let waiting = apply(&sync, None, equalize());
    link.go_down();
    assert_eq!(next(&sent), Err(ApplyError::Unknown));
    assert_eq!(next(&waiting), Err(ApplyError::Away));
    assert_eq!(next(&events), away(AwayReason::LinkDown));

    drop(opens);
    host.answers_on(&link, "unknown");
    assert_eq!(next(&events), replaced(vec![window(1, 1)]));
    let last = ratio(1, &[], 0.5);
    assert_eq!(next(&apply(&sync, Some(1), last.clone())), Ok(applied(2)));
    assert_eq!(host.windows.applied(), [equalize(), last]);
}

#[test]
fn waiting_ratios_of_one_divider_are_reduced_to_the_last() {
    use SplitChild::{First, Second};
    let (opens, silence) = gate();
    let host = Host::with(
        "ratios",
        Windows {
            on_apply: Box::new(move |_, _| {
                silence();
                Ok(applied(2))
            }),
            ..Windows::default()
        },
    );
    let link = host.link("ratios");
    let (sync, events) = follow(&link);
    assert_eq!(next(&events), replaced(vec![window(1, 1)]));

    let set = |change| apply(&sync, Some(1), change);
    let sent = set(ratio(1, &[First], 0.1));
    wait_until("the first change", || host.windows.applied().len() == 1);
    let second = set(ratio(1, &[First], 0.2));
    let other_divider = set(ratio(1, &[Second], 0.3));
    let other_tab = set(ratio(2, &[First], 0.4));
    let third = set(ratio(1, &[First], 0.5));
    assert_eq!(second.try_recv(), Ok(Err(ApplyError::Superseded)));
    let structure = set(equalize());
    let after_it = set(ratio(1, &[First], 0.6));
    let last = set(ratio(1, &[First], 0.7));
    assert_eq!(after_it.try_recv(), Ok(Err(ApplyError::Superseded)));

    drop(opens);
    for kept in [sent, other_divider, other_tab, third, structure, last] {
        assert_eq!(next(&kept), Ok(applied(2)));
    }
    assert_eq!(
        host.windows.applied(),
        [
            ratio(1, &[First], 0.1),
            ratio(1, &[Second], 0.3),
            ratio(2, &[First], 0.4),
            ratio(1, &[First], 0.5),
            equalize(),
            ratio(1, &[First], 0.7),
        ]
    );
}

#[test]
fn a_waiting_ratio_is_replaced_across_changes_that_leave_its_divider_alone() {
    let (opens, silence) = gate();
    let host = Host::with(
        "across",
        Windows {
            on_apply: Box::new(move |_, _| {
                silence();
                Ok(applied(2))
            }),
            ..Windows::default()
        },
    );
    let link = host.link("across");
    let (sync, events) = follow(&link);
    assert_eq!(next(&events), replaced(vec![window(1, 1)]));

    let sent = apply(&sync, None, equalize());
    wait_until("the first change", || host.windows.applied().len() == 1);
    let title = LayoutChange::SetTitle {
        window_id: WireId(2),
        title: Some("logs".to_owned()),
    };
    let float = LayoutChange::Float {
        pane_id: WireId(20),
        action: noa_ipc::layout::FloatAction::New,
    };
    let move_pane = LayoutChange::MovePane {
        pane_id: WireId(20),
        target_pane_id: WireId(10),
        edge: noa_ipc::layout::PaneSide::Left,
    };
    let set = |value| apply(&sync, Some(1), ratio(1, &[], value));
    let first = set(0.2);
    let mut kept = vec![sent];
    kept.push(apply_to(2, &sync, None, title.clone()));
    kept.push(apply_to(2, &sync, None, float.clone()));
    kept.push(set(0.7));
    assert_eq!(first.try_recv(), Ok(Err(ApplyError::Superseded)));
    kept.push(apply_to(2, &sync, None, move_pane.clone()));
    kept.push(set(0.8));

    drop(opens);
    for kept in kept {
        assert_eq!(next(&kept), Ok(applied(2)));
    }
    assert_eq!(
        host.windows.applied(),
        [
            equalize(),
            title,
            float,
            ratio(1, &[], 0.7),
            move_pane,
            ratio(1, &[], 0.8),
        ]
    );
}

#[test]
fn a_waiting_ratio_is_replaced_across_a_pane_moved_within_another_window() {
    let listed = vec![window(1, 7), window(2, 1), window(3, 1)];
    let told = vec![with_the_tab_of_window_3(window(2, 2))];
    assert_replaces_a_ratio_across_a_move_beside_pane_30("elsewhere", listed, told, vec![3]);
}

#[test]
fn a_waiting_ratio_is_replaced_across_a_move_beside_a_pane_that_left_its_window() {
    let listed = vec![with_the_tab_of_window_3(window(1, 6)), window(2, 1)];
    let told = vec![window(1, 7), with_the_tab_of_window_3(window(2, 2))];
    assert_replaces_a_ratio_across_a_move_beside_pane_30("left", listed, told, vec![]);
}

fn with_the_tab_of_window_3(mut joined: WindowLayout) -> WindowLayout {
    joined.tabs.extend(window(3, 1).tabs);
    joined
}

fn assert_replaces_a_ratio_across_a_move_beside_pane_30(
    name: &str,
    listed: Vec<WindowLayout>,
    told: Vec<WindowLayout>,
    removed: Vec<u64>,
) {
    let revision = AtomicUsize::new(7);
    let (opens, silence) = gate();
    let host = Host::with(
        name,
        Windows {
            windows: Mutex::new(listed),
            on_apply: Box::new(move |expected, change| {
                silence();
                if !matches!(change, LayoutChange::SetRatio { .. }) {
                    return Ok(applied(2));
                }
                let current = revision.load(Ordering::Acquire) as u64;
                if expected != Some(current) {
                    return Err(IpcError::StaleRevision { current });
                }
                revision.fetch_add(1, Ordering::AcqRel);
                Ok(applied(current + 1))
            }),
            ..Windows::default()
        },
    );
    let link = host.link(name);
    let (sync, events) = follow(&link);
    next(&events);
    host.broadcaster
        .broadcast_layout(told.clone(), removed.clone());
    assert_eq!(
        next(&events),
        MirrorEvent::Changed {
            windows: told,
            removed,
        }
    );

    let title = LayoutChange::SetTitle {
        window_id: WireId(2),
        title: None,
    };
    let sent = apply_to(2, &sync, None, title.clone());
    wait_until("the first change", || host.windows.applied().len() == 1);
    let old = apply(&sync, Some(7), ratio(1, &[], 0.2));
    let move_pane = LayoutChange::MovePane {
        pane_id: WireId(20),
        target_pane_id: WireId(30),
        edge: noa_ipc::layout::PaneSide::Left,
    };
    let moved = apply_to(2, &sync, None, move_pane.clone());
    let last = apply(&sync, Some(7), ratio(1, &[], 0.7));
    assert_eq!(old.try_recv(), Ok(Err(ApplyError::Superseded)));

    drop(opens);
    assert_eq!(next(&sent), Ok(applied(2)));
    assert_eq!(next(&moved), Ok(applied(2)));
    assert_eq!(next(&last), Ok(applied(8)));
    assert_eq!(
        host.windows.applied(),
        [title, move_pane, ratio(1, &[], 0.7)]
    );
}

fn panel(pane: u64, process: &str, cwd: &str) -> Panel {
    serde_json::from_value(serde_json::json!({
        "windowGroupId": "1", "windowId": "1", "paneId": pane.to_string(),
        "name": "", "cwd": cwd, "process": process, "busy": true,
        "attention": false, "preview": [],
    }))
    .unwrap()
}

fn host_panel(pane: u64, process: &str, cwd: &str, directory: &str) -> HostPanel {
    HostPanel {
        pane,
        process: Some(process.to_owned()),
        agent: None,
        agent_without_report: None,
        attention: false,
        busy: true,
        cwd: cwd.to_owned(),
        directory: directory.to_owned(),
    }
}

#[test]
fn the_panels_follow_every_listing_and_then_each_change() {
    let windows = Windows {
        panels: Mutex::new(vec![
            panel(10, "zsh", "/Users/home/src"),
            panel(11, "vim", "/Users/homely"),
        ]),
        ..Windows::default()
    };
    let host = Host::with("panels", windows);
    let link = host.link("panels");
    let (_sync, events) = follow(&link);
    let listed = MirrorEvent::Panels {
        panels: vec![
            host_panel(10, "zsh", "~/src", "/Users/home/src"),
            host_panel(11, "vim", "/Users/homely", "/Users/homely"),
        ],
        removed: vec![],
        are_all: true,
    };
    assert_eq!(next(&events), replaced(vec![window(1, 1)]));
    assert_eq!(next(&events), listed);

    let mut asking = panel(10, "claude", "/Users/home");
    asking.attention = true;
    asking.agent = Some(PanelAgent {
        blocked: Some("question".to_owned()),
        detail: Some("which one?".to_owned()),
        kind: Some("claude".to_owned()),
        seq: 3,
        state: Some("input".to_owned()),
    });
    let changed = |panel, field| noa_ipc::ChangedPanel {
        panel,
        fields: noa_ipc::FieldMask::from_fields(&[field]),
    };
    let only_its_preview = changed(panel(11, "vim", "/"), PanelField::Preview);
    host.broadcaster.broadcast_state_delta(
        vec![only_its_preview, changed(asking, PanelField::Agent)],
        vec![11],
    );
    assert_eq!(
        next(&events),
        MirrorEvent::Panels {
            panels: vec![HostPanel {
                attention: true,
                agent: Some(AgentStatus {
                    state: AgentState::Input,
                    detail: "which one?".to_owned(),
                    blocked: Some(AgentBlock::Question),
                    app: Some("claude".to_owned()),
                }),
                ..host_panel(10, "claude", "~", "/Users/home")
            }],
            removed: vec![11],
            are_all: false,
        }
    );

    let lost =
        r#"{"jsonrpc":"2.0","method":"noa.stateChanged","params":{"dropped":true,"panels":[]}}"#;
    host.sends(&[lost]);
    assert_eq!(next(&events), replaced(vec![window(1, 1)]));
    assert_eq!(next(&events), listed);
}

#[test]
fn the_directory_of_a_pane_is_known_once_the_host_tells_a_whole_one() {
    let known = |cwd| host_panel(1, "zsh", "~", cwd).known_directory();
    for directory in ["/", "/Users/home/src", "/repo with spaces/日本語"] {
        assert_eq!(known(directory), Some(directory.into()));
    }
    for unknown in ["", "~", "src"] {
        assert_eq!(known(unknown), None);
    }
}

#[test]
fn an_agent_that_has_not_reported_yet_is_still_named() {
    let told = |state: Option<&str>| {
        let mut panel = panel(10, "node", "/");
        panel.agent = Some(PanelAgent {
            blocked: None,
            detail: None,
            kind: Some("codex".to_owned()),
            seq: 0,
            state: state.map(str::to_owned),
        });
        HostPanel::of(panel, None)
    };
    let silent = told(None);
    assert_eq!(silent.agent, None);
    assert_eq!(silent.agent_without_report.as_deref(), Some("codex"));

    let running = told(Some("running"));
    assert_eq!(running.agent.unwrap().app.as_deref(), Some("codex"));
    assert_eq!(running.agent_without_report, None);
}

#[test]
fn a_device_costs_one_thread() {
    let host = Host::start("single");
    for link in [FakeLink::down(), host.link("single")] {
        let (sync, events) = follow(&link);
        next(&events);
        let [handle, worker] = [1, 1];
        assert_eq!(Arc::strong_count(&sync.shared), handle + worker);
    }
}

#[test]
fn dropping_the_handle_ends_the_threads_while_the_host_is_silent() {
    let (_opens, silence) = gate();
    let silent = Host::with(
        "silent",
        Windows {
            on_list: Box::new(silence),
            ..Windows::default()
        },
    );
    let link = silent.link("silent");
    let (sync, events) = follow(&link);
    wait_until("the listing", || silent.windows.listings() == 1);
    assert_ends_after_drop(sync, &events, &link);

    let directory = Scratch::new("handshake");
    let socket = directory.0.join("s");
    let listener = UnixListener::bind(&socket).unwrap();
    let link = FakeLink::up(socket.to_str().unwrap(), "token");
    let (sync, events) = follow(&link);
    let _accepted = listener.accept().unwrap();
    assert_ends_after_drop(sync, &events, &link);

    let link = FakeLink::down();
    let (sync, events) = follow(&link);
    assert_eq!(next(&events), away(AwayReason::LinkDown));
    assert_ends_after_drop(sync, &events, &link);
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("noa-ms-{}-{name}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_host_without_the_capability_is_unsupported_until_the_link_changes() {
    let old = ForwardedServer::start_as(
        noa_ipc::server::server_instance_id(),
        Arc::new(EchoShell::default()),
        Broadcaster::new(),
        "ms-older",
        "older",
    );
    let link = FakeLink::down();
    link.come_up(&old.socket, "older");
    let (sync, events) = follow(&link);
    assert_eq!(next(&events), MirrorEvent::Unsupported);
    let answer = apply(&sync, None, equalize());
    assert_eq!(answer.try_recv(), Ok(Err(ApplyError::Away)));

    let updated = Host::start("updated");
    updated.answers_on(&link, "updated");
    assert_eq!(next(&events), away(AwayReason::LinkChanged));
    assert_eq!(next(&events), replaced(vec![window(1, 1)]));
}

#[test]
fn the_sink_and_a_reply_may_send_the_next_change() {
    let host = Host::start("nested");
    let link = host.link("nested");
    let sync = Arc::new(OnceLock::<MirrorSync>::new());
    let (answer, answers) = crossbeam_channel::unbounded();
    let from_sink = Arc::downgrade(&sync);
    let started = MirrorSync::start_within(PATIENT, link.clone(), move |event| {
        if matches!(event, MirrorEvent::Replaced { .. }) {
            let from_reply = from_sink.clone();
            let answer = answer.clone();
            let instance = noa_ipc::server::server_instance_id();
            from_sink.upgrade().unwrap().wait().apply(
                instance,
                1,
                None,
                equalize(),
                Box::new(move |first| {
                    answer.send(first).unwrap();
                    from_reply.upgrade().unwrap().wait().apply(
                        instance,
                        1,
                        None,
                        equalize(),
                        Box::new(move |second| answer.send(second).unwrap()),
                    );
                }),
            );
        }
    })
    .unwrap();
    assert!(sync.set(started).is_ok());
    assert_eq!(next(&answers), Ok(applied(2)));
    assert_eq!(next(&answers), Ok(applied(2)));
}

struct CountedLink {
    link: Arc<FakeLink>,
    asked: AtomicUsize,
}

impl DeviceLink for CountedLink {
    fn access_if_up(&self) -> Option<LinkAccess> {
        self.asked.fetch_add(1, Ordering::AcqRel);
        self.link.access_if_up()
    }

    fn wake_on_change(&self, wake: LinkWake) {
        self.link.wake_on_change(wake);
    }

    fn panes_here(&self) -> &PanesHere {
        self.link.panes_here()
    }
}

#[test]
fn an_idle_worker_sleeps() {
    let host = Host::start("idle");
    let [up, down] = [host.link("idle"), FakeLink::down()].map(|link| {
        Arc::new(CountedLink {
            link,
            asked: AtomicUsize::new(0),
        })
    });
    let (_up_sync, up_events) = follow(&up);
    let (_down_sync, down_events) = follow(&down);
    assert_eq!(next(&up_events), replaced(vec![window(1, 1)]));
    assert_eq!(next(&down_events), away(AwayReason::LinkDown));

    let asked = || [&up, &down].map(|link| link.asked.load(Ordering::Acquire));
    let mut window = (Instant::now(), asked());
    wait_until("a second with at most one wake", || {
        std::thread::sleep(Duration::from_millis(10));
        let now = asked();
        if now.iter().zip(window.1).any(|(now, then)| now - then > 1) {
            window = (Instant::now(), now);
        }
        window.0.elapsed() >= Duration::from_secs(1)
    });
}
