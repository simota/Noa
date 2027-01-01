use std::sync::atomic::Ordering::{AcqRel, Acquire, Release};

use super::super::device_tests::FakeLink;
use super::*;

const LARGER: GridSize = GridSize {
    cols: 100,
    rows: 30,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Event {
    OutputApplied,
    NewSizeSaid,
    RepaintAskedFor,
    RepaintArrived,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Timers {
    Fire,
    NeverFire,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HistoryOfTheHost {
    Styled,
    Text,
}

#[derive(Default)]
struct Watch {
    events: Mutex<Vec<Event>>,
    under_way: AtomicUsize,
    most_under_way: AtomicUsize,
    turns: Mutex<Turns>,
}

#[derive(Default)]
struct Turns {
    asked_for: usize,
    begun: usize,
    ended: usize,
}

impl Watch {
    fn saw(&self, event: Event) {
        self.events.lock().push(event);
    }

    fn times(&self, event: Event) -> usize {
        let events = self.events.lock();
        events.iter().filter(|seen| **seen == event).count()
    }
}

struct WatchedAttach {
    attach: noa_ipc::AttachClient,
    wakes: Wakes,
    timers: Timers,
    watch: Arc<Watch>,
}

impl AttachTransport for WatchedAttach {
    fn take_seed(&mut self) -> Vec<u8> {
        self.attach.take_seed()
    }

    fn send_raw(&mut self, bytes: &[u8]) -> Result<(), TransportFailure> {
        AttachTransport::send_raw(&mut self.attach, bytes)
    }

    fn poll_raw(&mut self) -> Result<Option<Vec<u8>>, AttachFailure> {
        AttachTransport::poll_raw(&mut self.attach)
    }

    fn applied(&mut self, bytes: usize) -> Result<(), TransportFailure> {
        self.watch.saw(Event::OutputApplied);
        AttachTransport::applied(&mut self.attach, bytes)
    }

    fn bytes_until_acknowledgement(&self) -> usize {
        self.attach.bytes_until_acknowledgement()
    }

    fn acknowledge(&mut self) -> Result<(), TransportFailure> {
        AttachTransport::acknowledge(&mut self.attach)
    }

    fn ask_for_a_repaint(&mut self, unapplied_bytes: usize) -> Result<(), TransportFailure> {
        self.watch.saw(Event::RepaintAskedFor);
        let under_way = self.watch.under_way.fetch_add(1, AcqRel) + 1;
        self.watch.most_under_way.fetch_max(under_way, AcqRel);
        AttachTransport::ask_for_a_repaint(&mut self.attach, unapplied_bytes)
    }

    fn received_output(&mut self) -> Result<Option<AttachOutput>, AttachFailure> {
        let output = AttachTransport::received_output(&mut self.attach)?;
        if matches!(output, Some(AttachOutput::Repaint { .. })) {
            self.watch.saw(Event::RepaintArrived);
            self.watch.under_way.fetch_sub(1, AcqRel);
        }
        Ok(output)
    }

    fn rest(&self, until: Option<Instant>) {
        let Some(socket) = self.attach.socket_at_rest() else {
            return;
        };
        let mut turns = self.watch.turns.lock();
        turns.ended = turns.begun;
        drop(turns);
        let until = until.filter(|_| self.timers == Timers::Fire);
        self.wakes.sleep(Some(socket), until);
        let mut turns = self.watch.turns.lock();
        if turns.begun < turns.asked_for {
            turns.begun = turns.asked_for;
            self.take_the_wake_that_asked();
        }
    }

    fn set_poll_timeout(&mut self, timeout: Duration) -> Result<(), TransportFailure> {
        AttachTransport::set_poll_timeout(&mut self.attach, timeout)
    }

    fn close(&mut self) -> Result<(), TransportFailure> {
        AttachTransport::close(&mut self.attach)
    }

    fn send_ping(&mut self) -> Result<(), TransportFailure> {
        AttachTransport::send_ping(&mut self.attach)
    }

    fn take_pong(&mut self) -> bool {
        self.attach.take_pong()
    }
}

impl WatchedAttach {
    fn take_the_wake_that_asked(&self) {
        self.wakes.sleep(None, Some(Instant::now()));
    }
}

struct Mirror {
    host: HostPane,
    pane: Arc<MirroredPane>,
    terminal: Arc<Mutex<Terminal>>,
    bells: Arc<AtomicUsize>,
    watch: Arc<Watch>,
    sleeper: Arc<Waker>,
    stopping: Arc<AtomicBool>,
    attached: std::thread::JoinHandle<()>,
}

impl Mirror {
    fn start(timers: Timers) -> Self {
        Self::of_a_host_with(HistoryOfTheHost::Styled, timers)
    }

    fn of_a_host_with(history: HistoryOfTheHost, timers: Timers) -> Self {
        let host = HostPane::start();
        let is_styled = history == HistoryOfTheHost::Styled;
        host.host.names_styled_history.store(is_styled, Release);
        let pane = Arc::new(MirroredPane::new(None));
        pane.set_host_size(Some(SIZE));
        let (sleeper, wakes) = wake_pair().unwrap();
        let sleeper = Arc::new(sleeper);
        pane.wake_on_news(&sleeper);
        let mut terminal = terminal_of_a_viewer();
        terminal.set_keeps_view_on_resize(true);
        let terminal = Arc::new(Mutex::new(terminal));
        let notifier = Recorder::default();
        let bells = notifier.bells.clone();
        let mut stream = noa_vt::Stream::new();
        let desired_size = Arc::new(Mutex::new(SIZE));
        let connection = establish_connection(
            &mut AsMirrored {
                factory: IpcConnectionFactory,
                pane: Some(pane.clone()),
                link: Some(FakeLink::down()),
            },
            &host.credentials(),
            &terminal,
            &desired_size,
            &mut stream,
            &notifier,
            None,
        );
        let Ok(mut connection) = connection else {
            panic!("the attach failed");
        };
        let watch = Arc::<Watch>::default();
        let stopping = Arc::<AtomicBool>::default();
        let attached = std::thread::spawn({
            let (terminal, watch, stopping) = (terminal.clone(), watch.clone(), stopping.clone());
            let (pane_id, sleeper) = (host.pane, sleeper.clone());
            move || {
                let styled_history = StyledHistory::new(sleeper);
                assert_eq!(connection.seed_positions.is_some(), is_styled);
                styled_history.begin(connection.seed_positions);
                let (_commands, command_rx) = crossbeam_channel::bounded(1);
                let (history_wake, _history_woken) = crossbeam_channel::bounded(1);
                let outcome = run_connected(
                    pane_id,
                    1,
                    &mut connection.control,
                    &mut WatchedAttach {
                        attach: connection.attach,
                        wakes,
                        timers,
                        watch,
                    },
                    &terminal,
                    &mut stream,
                    &notifier,
                    &command_rx,
                    &AtomicU64::new(1),
                    &Mutex::new(()),
                    &stopping,
                    &Arc::default(),
                    &AtomicU64::new(1),
                    &AtomicU64::new(0),
                    &styled_history,
                    &history_wake,
                    &desired_size,
                    SIZE,
                );
                assert!(matches!(outcome, ConnectedOutcome::Shutdown));
            }
        });
        Self {
            host,
            pane,
            terminal,
            bells,
            watch,
            sleeper,
            stopping,
            attached,
        }
    }

    fn host_draws_at(&mut self, size: GridSize, name: &str) {
        self.host.host.resize(&mut self.host.terminal.lock(), size);
        let rows = 1..=size.rows;
        let rows = rows.map(|row| format!("\x1b[{row};1H{name} {row}\x1b[{row};{}H|", size.cols));
        let screen = format!("\x1b[2J{}", rows.collect::<String>());
        self.host.program.write(screen.as_bytes());
    }

    fn host_says(&self, size: GridSize) {
        self.watch.saw(Event::NewSizeSaid);
        self.pane.resize_as_the_host_did(&self.terminal, size);
        self.pane.set_host_size(Some(size));
    }

    fn wait_for_a_whole_turn(&self) {
        let mut turns = self.watch.turns.lock();
        turns.asked_for += 1;
        let this = turns.asked_for;
        self.sleeper.wake();
        drop(turns);
        wait_until("a turn of the attach loop", || {
            self.watch.turns.lock().ended >= this
        });
    }

    fn ring(&mut self) {
        let before = self.bells.load(Acquire);
        self.host.program.write(b"\x07");
        wait_until("a bell in live output", || {
            self.bells.load(Acquire) > before
        });
        self.wait_for_a_whole_turn();
    }

    fn hold_each_repaint(&self) -> Sender<()> {
        let (let_one_go, go_ahead) = crossbeam_channel::bounded(0);
        *self.host.host.each_repaint_waits_for.lock() = Some(go_ahead);
        let_one_go
    }

    fn let_repaints_go(&self, held: Sender<()>) {
        *self.host.host.each_repaint_waits_for.lock() = None;
        drop(held);
    }

    fn asked(&self) -> usize {
        self.watch.times(Event::RepaintAskedFor)
    }

    fn wait_until_asked(&self, times: usize) {
        wait_until("a repaint is asked for", || self.asked() >= times);
        assert_eq!(self.asked(), times);
    }

    fn end(self) {
        self.stopping.store(true, Release);
        self.sleeper.wake();
        self.attached.join().unwrap();
    }
}

#[test]
fn a_size_that_is_said_after_its_output_is_repainted_without_a_timer() {
    let mut mirror = Mirror::start(Timers::NeverFire);
    mirror.host_draws_at(LARGER, "drawn");
    wait_until("the output for the new size", || {
        row_text(&mirror.terminal.lock(), SIZE.rows - 1).contains("drawn 30")
    });
    mirror.wait_for_a_whole_turn();
    assert_eq!(mirror.asked(), 0);

    mirror.watch.events.lock().clear();
    mirror.host_says(LARGER);
    mirror.wait_until_asked(1);
    mirror.host.wait_until_shown_by(&mirror.terminal);
    mirror.wait_for_a_whole_turn();
    assert_eq!(
        *mirror.watch.events.lock(),
        [
            Event::NewSizeSaid,
            Event::RepaintAskedFor,
            Event::RepaintArrived,
            Event::OutputApplied,
        ]
    );
    mirror.end();
}

fn fifty_sizes() -> impl Iterator<Item = GridSize> {
    let dragged = (1..50).map(|n| GridSize::new(40 + n * 7 % 50, 10 + n * 5 % 17));
    dragged.chain([LARGER])
}

#[test]
fn fifty_sizes_in_a_row_have_one_repaint_under_way_and_end_with_the_screen_of_the_host() {
    for history in [HistoryOfTheHost::Styled, HistoryOfTheHost::Text] {
        let mut mirror = Mirror::of_a_host_with(history, Timers::NeverFire);
        for (n, size) in fifty_sizes().enumerate() {
            mirror.host_draws_at(size, &format!("size {n}"));
            mirror.host_says(size);
        }
        mirror.host.wait_until_shown_by(&mirror.terminal);
        mirror.wait_for_a_whole_turn();
        assert!(mirror.asked() > 0);
        assert_eq!(mirror.watch.most_under_way.load(Acquire), 1);
        mirror.end();
    }
}

#[test]
fn a_size_said_during_the_repaint_of_another_costs_one_more_whatever_history_the_host_has() {
    for history in [HistoryOfTheHost::Styled, HistoryOfTheHost::Text] {
        let mut mirror = Mirror::of_a_host_with(history, Timers::NeverFire);
        let held = mirror.hold_each_repaint();
        let first = GridSize::new(60, 20);
        mirror.host_draws_at(first, "first");
        mirror.host_says(first);
        mirror.wait_until_asked(1);
        mirror.host_says(LARGER);
        mirror.wait_for_a_whole_turn();
        assert_eq!(mirror.asked(), 1);

        held.send_timeout((), PATIENCE).unwrap();
        wait_until("the repaint of the first size", || {
            mirror.watch.times(Event::RepaintArrived) == 1
        });
        mirror.wait_for_a_whole_turn();
        assert_eq!(mirror.asked(), 2);

        mirror.host_draws_at(LARGER, "last");
        mirror.let_repaints_go(held);
        mirror.host.wait_until_shown_by(&mirror.terminal);
        mirror.wait_for_a_whole_turn();
        assert_eq!(mirror.asked(), 2);
        assert_eq!(mirror.watch.most_under_way.load(Acquire), 1);
        mirror.end();
    }
}

#[test]
fn fifty_sizes_during_one_repaint_cost_one_more_for_the_last_of_them() {
    let mut mirror = Mirror::start(Timers::NeverFire);
    let held = mirror.hold_each_repaint();
    for (n, size) in fifty_sizes().enumerate() {
        mirror.host_draws_at(size, &format!("size {n}"));
        mirror.host_says(size);
        mirror.wait_until_asked(1);
    }
    mirror.wait_for_a_whole_turn();
    assert_eq!(mirror.asked(), 1);

    mirror.let_repaints_go(held);
    mirror.wait_until_asked(2);
    wait_until("the second repaint", || {
        mirror.watch.times(Event::RepaintArrived) == 2
    });
    mirror.host.wait_until_shown_by(&mirror.terminal);
    mirror.wait_for_a_whole_turn();
    assert_eq!(mirror.asked(), 2);
    assert_eq!(mirror.watch.most_under_way.load(Acquire), 1);
    mirror.end();
}

#[test]
fn a_reader_gets_the_repaint_of_a_new_size_only_at_the_bottom() {
    let mut mirror = Mirror::start(Timers::Fire);
    let lines: String = (0..200).map(|n| format!("line {n}\r\n")).collect();
    mirror.host.program.write(lines.as_bytes());
    mirror.host.wait_until_shown_by(&mirror.terminal);
    mirror.terminal.lock().scroll_viewport_up(50);
    let top = row_text(&mirror.terminal.lock(), 0);
    assert_eq!(top, "line 127");

    for size in [GridSize::new(60, 24), LARGER] {
        mirror.host_draws_at(size, "unseen");
        mirror.host_says(size);
        mirror.ring();
        assert_eq!(row_text(&mirror.terminal.lock(), 0), top);
    }
    assert_eq!(mirror.asked(), 0);

    let held = mirror.hold_each_repaint();
    mirror.terminal.lock().scroll_viewport_to_bottom();
    mirror.wait_until_asked(1);
    mirror.terminal.lock().scroll_viewport_up(50);
    let read = screen_of(&mirror.terminal);
    mirror.let_repaints_go(held);
    wait_until("the repaint arrives while the reader reads", || {
        mirror.watch.times(Event::RepaintArrived) == 1
    });
    mirror.host_draws_at(SIZE, "unseen");
    mirror.wait_for_a_whole_turn();
    assert_eq!(screen_of(&mirror.terminal), read);
    mirror.host_says(SIZE);
    mirror.wait_for_a_whole_turn();
    assert_eq!(mirror.asked(), 1);

    mirror.terminal.lock().scroll_viewport_to_bottom();
    mirror.wait_until_asked(2);
    mirror.host.wait_until_shown_by(&mirror.terminal);
    mirror.wait_for_a_whole_turn();
    assert_eq!(mirror.asked(), 2);
    mirror.end();
}
