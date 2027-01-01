use noa_ipc::Client;

use super::*;
use crate::session_overview::OVERVIEW_TILE_MIN_RENDER_INTERVAL;

const TOKEN: &str = "token-a";

#[derive(Clone)]
struct TurnCounter {
    turns: Arc<AtomicUsize>,
    redraws: Arc<AtomicUsize>,
    overview: RemoteOverviewPublisher,
}

impl TurnCounter {
    fn new() -> Self {
        let overview = crate::io_thread::OverviewPublish {
            slot: Arc::default(),
            visible: Arc::new(AtomicBool::new(true)),
        };
        Self {
            turns: Arc::default(),
            redraws: Arc::default(),
            overview: RemoteOverviewPublisher::new(overview),
        }
    }

    fn turns(&self) -> usize {
        self.turns.load(Ordering::Acquire)
    }
}

impl ConnectionNotifier for TurnCounter {
    fn redraw(&self) {
        self.redraws.fetch_add(1, Ordering::AcqRel);
    }

    fn publish_overview(&self, terminal: &Terminal) {
        self.overview.publish(terminal);
    }

    fn flush_overview_if_due(&self, terminal: &Arc<Mutex<Terminal>>) -> bool {
        self.turns.fetch_add(1, Ordering::AcqRel);
        self.overview.flush_if_due(terminal)
    }

    fn overview_due_at(&self) -> Option<Instant> {
        self.overview.due_at()
    }
}

struct Pane {
    handle: RemoteConnectionHandle,
    counter: TurnCounter,
    terminal: Arc<Mutex<Terminal>>,
}

impl Pane {
    fn attach(pane: impl Into<ListedPane>) -> Self {
        let (counter, terminal) = (TurnCounter::new(), terminal());
        let handle = spawn_connection_manager(
            pane,
            terminal.clone(),
            Arc::new(Mutex::new(RemoteAttachState::Detached)),
            IpcConnectionFactory,
            SystemClock,
            counter.clone(),
        )
        .unwrap();
        wait_until("the attach", || {
            handle.state() == RemoteAttachState::Connected
        });
        let pane = Self {
            handle,
            counter,
            terminal,
        };
        pane.come_to_rest();
        pane
    }

    fn come_to_rest(&self) {
        let (mut turns, mut since) = (0, Instant::now());
        wait_until("rest", || {
            let now = self.counter.turns();
            if now != turns {
                (turns, since) = (now, Instant::now());
            }
            now > 0 && since.elapsed() > 2 * OVERVIEW_TILE_MIN_RENDER_INTERVAL
        });
    }

    fn is_connected(&self) -> bool {
        self.handle.state() == RemoteAttachState::Connected
    }
}

struct Host {
    shell: Arc<EchoShell>,
    forwarded: ForwardedServer,
    link: Arc<FakeLink>,
}

impl Host {
    fn start(name: &str) -> Self {
        let shell = Arc::new(EchoShell {
            hands_asks_over: true,
            ..EchoShell::default()
        });
        let forwarded = ForwardedServer::start(shell.clone(), Broadcaster::new(), name, TOKEN);
        let link = FakeLink::up(forwarded.socket.to_str().unwrap(), TOKEN);
        Self {
            shell,
            forwarded,
            link,
        }
    }

    fn by_address(&self, pane_id: u64) -> RemoteTarget {
        let address = format!("127.0.0.1:{}", self.forwarded.server.port());
        let token = RemoteToken::new(TOKEN.to_owned()).unwrap();
        let endpoint = RemoteEndpoint::parse(&address).unwrap();
        RemoteConnectionCredentials::new(endpoint, token, pane_id).into()
    }

    fn by_device(&self, pane_id: u64) -> RemoteTarget {
        RemoteTarget::Device {
            device: "home-mini".parse().unwrap(),
            link: self.link.clone(),
            pane_id,
        }
    }
}

fn well_before_a_heartbeat(what: &str, mut predicate: impl FnMut() -> bool) {
    let deadline = Instant::now() + REMOTE_HEARTBEAT_INTERVAL / 2;
    while !predicate() {
        assert!(Instant::now() < deadline, "waited for a timer: {what}");
        std::thread::yield_now();
    }
}

#[test]
fn twenty_idle_panes_turn_fewer_than_five_times_a_second_each() {
    let host = Host::start("idle");
    let by_address = (1..=10).map(|pane| host.by_address(pane));
    let by_device = (11..=20).map(|pane| host.by_device(pane));
    let panes: Vec<_> = by_address.chain(by_device).map(Pane::attach).collect();
    let turns = || panes.iter().map(|pane| pane.counter.turns());

    let (began, before) = (Instant::now(), turns().collect::<Vec<_>>());
    std::thread::sleep(Duration::from_secs(1));
    let after = turns().collect::<Vec<_>>();
    let seconds = began.elapsed().as_secs_f64();
    for (before, after) in before.into_iter().zip(after) {
        assert!(before > 0);
        let rate = (after - before) as f64 / seconds;
        assert!(rate < 5.0, "{rate} turns a second");
    }
    assert!(panes.iter().all(Pane::is_connected));
}

#[test]
fn input_an_answer_and_a_resize_leave_a_pane_at_rest_at_once() {
    let host = Host::start("queued");
    for target in [host.by_address(1), host.by_device(2)] {
        let pane = Pane::attach(target);
        let shows = |text: &str| screen(&pane.terminal).contains(text);

        assert!(pane.handle.send_input(b"typed".to_vec()));
        well_before_a_heartbeat("the input", || shows("typed"));
        pane.come_to_rest();

        assert_eq!(pane.handle.answers().offer(b"answer"), Offered::Taken);
        well_before_a_heartbeat("the answer", || shows("answer"));
        pane.come_to_rest();

        let size = GridSize::new(100, 30);
        host.shell.sizes.lock().clear();
        assert!(pane.handle.resize(size));
        well_before_a_heartbeat("the size", || *host.shell.sizes.lock() == [size]);
        assert_joins(pane.handle);
    }
}

#[test]
fn more_input_than_fits_one_turn_goes_out_in_order() {
    let host = Host::start("burst");
    let pane = Pane::attach(host.by_address(1));
    let writing = pane.terminal.lock();
    assert!(pane.handle.send_input(b"<".to_vec()));
    let mut sent = String::from("<");
    for key in 0..COMMAND_CHANNEL_CAPACITY - 1 {
        let key = char::from(b'a' + (key % 26) as u8);
        assert!(pane.handle.send_input(key.to_string().into_bytes()));
        sent.push(key);
    }
    drop(writing);
    well_before_a_heartbeat("the last key", || {
        screen(&pane.terminal).replace('\n', "").contains(&sent)
    });
    assert_joins(pane.handle);
}

#[test]
fn what_is_due_after_the_last_output_is_done_at_rest() {
    let host = Host::start("due");
    let pane = Pane::attach(host.by_address(1));
    let output = host.shell.outputs.lock()[&1].clone();
    let redraws = pane.counter.redraws.load(Ordering::Acquire);
    output.send(b"\x1b[?2026hold".to_vec()).unwrap();
    well_before_a_heartbeat("the redraw of a held frame", || {
        pane.counter.redraws.load(Ordering::Acquire) >= redraws + 2
    });

    output.send(b"\x1b[?2026l".to_vec()).unwrap();
    pane.come_to_rest();
    for shown in ["1", "2", "3"] {
        output.send(format!("\r{shown}").into_bytes()).unwrap();
    }
    well_before_a_heartbeat("the overview", || {
        let snapshot = pane.counter.overview.target.slot.lock();
        let first = snapshot.as_ref().map(|shown| shown.rows[0].cells[0].ch);
        first == Some('3')
    });
    assert_joins(pane.handle);
}

#[test]
fn new_colors_reach_the_host_from_a_pane_at_rest() {
    let host = Host::start("new-colors");
    let (listed, mirrored) = mirrored(&host.link, GridSize::new(80, 24));
    let pane = Pane::attach(listed);
    assert!(host.shell.told_colors.lock().is_empty());
    mirrored.set_colors(asks::colors(1));
    well_before_a_heartbeat("the colors", || host.shell.told_colors.lock().len() == 1);
    assert_joins(pane.handle);
}

#[test]
fn whatever_ends_a_connection_wakes_a_pane_at_rest() {
    type End = fn(&Host, &Pane);
    let ends: [(&str, End); 4] = [
        ("takeover", |host, _| {
            let (link, scopes) = (&host.link, ScopeSet::parse_list("read,attach"));
            let access = link.access().unwrap();
            let mut other: Client = access.connect(scopes).unwrap();
            other.reserve_attach_takeover(1).unwrap();
        }),
        ("link", |host, _| host.link.go_down()),
        ("close", |host, _| {
            host.shell.outputs.lock().remove(&1);
        }),
        ("too-much-input", |_, pane| {
            let too_much = vec![b'x'; REMOTE_INPUT_PENDING_BYTE_CAP + 1];
            assert!(!pane.handle.send_input(too_much));
        }),
    ];
    for (name, end) in ends {
        let host = Host::start(name);
        let pane = Pane::attach(host.by_device(1));
        end(&host, &pane);
        well_before_a_heartbeat(name, || !pane.is_connected());
        assert_joins(pane.handle);
    }
}

#[test]
fn a_shutdown_wakes_a_pane_at_rest() {
    let host = Host::start("shutdown");
    for target in [host.by_address(1), host.by_device(2)] {
        assert_joins(Pane::attach(target).handle);
    }
}
