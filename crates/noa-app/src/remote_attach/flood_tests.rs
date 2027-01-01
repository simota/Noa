use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::ops::ControlFlow;

use noa_grid::SelectionPoint;
use noa_ipc::backend::{GridResult, IpcBackend, PaneRef, TextResult, WindowRef};
use noa_ipc::{
    AttachOutputSender, Broadcaster, CAPABILITY_ATTACH_ACKNOWLEDGE, IpcError, Reseed, Server,
    ServerConfig, ServerHandle,
};

use super::device_tests::{PATIENCE, wait_until};
use super::*;
use crate::app::OpenSessions;
use crate::io_thread::{
    EchoStampedInput, ProgramOutput, PtyInputQueue, QueuedPtyInput, RawAttachTap, input_channel,
    input_channel_with_budget,
};
use crate::ipc_bridge::{AppIpcBackend, IpcAttachPane, IpcShared};

const MORE_THAN_A_VIEWER_MAY_OWE: usize = 2 * noa_ipc::ATTACH_UNACKNOWLEDGED_LIMIT_BYTES as usize;
const SIZE: GridSize = GridSize { cols: 80, rows: 24 };

struct Host {
    app: AppIpcBackend,
    attached: IpcAttachPane,
    size: Mutex<GridSize>,
    sizes_from_the_viewer: Mutex<Vec<GridSize>>,
    history_is_withheld: AtomicBool,
    histories_given: AtomicUsize,
    repaints: AtomicUsize,
}

impl IpcBackend for Host {
    fn capabilities(&self) -> Vec<&'static str> {
        vec![CAPABILITY_ATTACH_ACKNOWLEDGE]
    }

    fn list_panels(&self) -> Arc<Vec<noa_ipc::Panel>> {
        self.app.list_panels()
    }

    fn get_text(
        &self,
        pane: PaneRef,
        source: noa_ipc::TextSource,
        max_bytes: usize,
    ) -> Result<TextResult, IpcError> {
        if self.history_is_withheld.load(Ordering::Acquire) {
            return Err(IpcError::NotReady("withheld".to_string()));
        }
        self.histories_given.fetch_add(1, Ordering::AcqRel);
        self.app.get_text(pane, source, max_bytes)
    }

    fn get_grid(&self, pane: PaneRef, start: u64, count: u64) -> Result<GridResult, IpcError> {
        self.app.get_grid(pane, start, count)
    }

    fn send_text(
        &self,
        pane: PaneRef,
        text: &str,
        paste: bool,
        require_paste_mode: bool,
        refuse_shell: bool,
    ) -> Result<(), IpcError> {
        self.app
            .send_text(pane, text, paste, require_paste_mode, refuse_shell)
    }

    fn focus_pane(&self, pane: PaneRef) -> Result<(), IpcError> {
        self.app.focus_pane(pane)
    }

    fn new_tab(&self, window: Option<WindowRef>) -> Result<PaneRef, IpcError> {
        self.app.new_tab(window)
    }

    fn split(
        &self,
        pane: PaneRef,
        direction: noa_ipc::SplitDirection,
    ) -> Result<PaneRef, IpcError> {
        self.app.split(pane, direction)
    }

    fn close_pane(&self, pane: PaneRef) -> Result<(), IpcError> {
        self.app.close_pane(pane)
    }

    fn validate_attach(&self, pane: PaneRef) -> Result<(), IpcError> {
        self.app.validate_attach(pane)
    }

    fn open_attach(
        &self,
        pane: PaneRef,
        generation: u64,
        output: AttachOutputSender,
    ) -> Result<Vec<u8>, IpcError> {
        self.app.open_attach(pane, generation, output)
    }

    fn reseed_attach(&self, pane: PaneRef, generation: u64) -> Result<Reseed, IpcError> {
        let reseeded = self.app.reseed_attach(pane, generation)?;
        self.repaints.fetch_add(1, Ordering::AcqRel);
        Ok(reseeded)
    }

    fn write_attach(&self, pane: PaneRef, generation: u64, bytes: &[u8]) -> Result<(), IpcError> {
        self.app.write_attach(pane, generation, bytes)
    }

    fn detach_attach(&self, pane: PaneRef, generation: u64) -> Result<(), IpcError> {
        self.app.detach_attach(pane, generation)
    }

    fn resize_pane(
        &self,
        _pane: PaneRef,
        generation: u64,
        cols: u16,
        rows: u16,
    ) -> Result<(), IpcError> {
        let size = GridSize::new(cols, rows);
        self.attached
            .apply_to_terminal(generation, |terminal| self.resize(terminal, size))?;
        self.sizes_from_the_viewer.lock().push(size);
        Ok(())
    }
}

impl Host {
    fn resize(&self, terminal: &mut Terminal, size: GridSize) {
        let mut present = self.size.lock();
        if *present != size {
            *present = size;
            terminal.resize(size);
        }
    }
}

struct HostPane {
    host: Arc<Host>,
    terminal: Arc<Mutex<Terminal>>,
    program: ProgramOutput,
    typed: Receiver<QueuedPtyInput>,
    server: ServerHandle,
    pane: PaneRef,
}

impl HostPane {
    fn start() -> Self {
        Self::start_with_input(input_channel())
    }

    fn start_with_input((input, typed): (PtyInputQueue, Receiver<QueuedPtyInput>)) -> Self {
        let terminal = Arc::new(Mutex::new(Terminal::new(SIZE)));
        let tap = RawAttachTap::default();
        let attached = IpcAttachPane::new(terminal.clone(), tap.clone(), input);
        let mut shared = IpcShared::default();
        let pane = shared.registry.mint(1, 1);
        shared.attach_panes.insert((1, 1), attached.clone());
        shared.terminals.insert((1, 1), terminal.clone());
        let host = Arc::new(Host {
            app: AppIpcBackend {
                shared: Arc::new(Mutex::new(shared)),
                events: Arc::new(|_| true),
                pending: Arc::default(),
                next_request: Arc::default(),
                timeline: None,
                widgets: None,
                clients: OpenSessions::new(Arc::new(|_| true)),
                viewer: None,
            },
            attached,
            size: Mutex::new(SIZE),
            sizes_from_the_viewer: Mutex::default(),
            history_is_withheld: AtomicBool::default(),
            histories_given: AtomicUsize::default(),
            repaints: AtomicUsize::default(),
        });
        let config = ServerConfig {
            port: 0,
            bind_addr: ServerConfig::DEFAULT_BIND_ADDR,
            token: "token".to_string(),
            allowed_scopes: requested_scopes(),
            hello_deadline: ServerConfig::DEFAULT_HELLO_DEADLINE,
            handshake_timeout: ServerConfig::DEFAULT_HANDSHAKE_TIMEOUT,
            max_connections: ServerConfig::DEFAULT_MAX_CONNECTIONS,
        };
        Self {
            server: Server::start(config, host.clone(), Broadcaster::new()).unwrap(),
            program: ProgramOutput::of(terminal.clone(), tap),
            host,
            terminal,
            typed,
            pane,
        }
    }

    fn view_through(&self, port: u16) -> Viewer {
        let terminal = Arc::new(Mutex::new(Terminal::new(SIZE)));
        let notifier = BellCounter::default();
        let handle = spawn_connection_manager(
            RemoteConnectionCredentials::new(
                RemoteEndpoint::parse(&format!("127.0.0.1:{port}")).unwrap(),
                RemoteToken::new("token".to_string()).unwrap(),
                self.pane,
            ),
            terminal.clone(),
            Arc::new(Mutex::new(RemoteAttachState::Detached)),
            IpcConnectionFactory,
            SystemClock,
            notifier.clone(),
        )
        .unwrap();
        wait_until("the attach", || {
            handle.state() == RemoteAttachState::Connected
        });
        Viewer {
            handle,
            terminal,
            bells: notifier.0,
        }
    }

    fn view(&self) -> Viewer {
        self.view_through(self.server.port())
    }

    fn wait_until_seen_by(&self, viewer: &Viewer) {
        let deadline = Instant::now() + PATIENCE;
        loop {
            let shown = state_of(&viewer.terminal.lock());
            let wanted = state_of(&self.terminal.lock());
            if shown == wanted {
                return;
            }
            if Instant::now() > deadline {
                assert_eq!(shown, wanted);
            }
            std::thread::yield_now();
        }
    }
}

struct Viewer {
    handle: RemoteConnectionHandle,
    terminal: Arc<Mutex<Terminal>>,
    bells: Arc<AtomicUsize>,
}

impl Viewer {
    fn screen(&self) -> Vec<String> {
        let terminal = self.terminal.lock();
        let rows = 0..terminal.size.rows;
        rows.map(|y| row_text(&terminal, y)).collect()
    }

    fn history_rows(&self) -> usize {
        self.terminal.lock().primary.scrollback_len()
    }

    fn resize_as_the_window_does(&self, size: GridSize) {
        self.terminal.lock().resize(size);
        assert!(self.handle.resize(size));
    }

    fn leave(self) {
        assert_eq!(self.handle.state(), RemoteAttachState::Connected);
        assert!(self.handle.shutdown_and_join_timeout(PATIENCE));
    }
}

#[derive(Clone, Default)]
struct BellCounter(Arc<AtomicUsize>);

impl ConnectionNotifier for BellCounter {
    fn redraw(&self) {}

    fn bell(&self) {
        self.0.fetch_add(1, Ordering::AcqRel);
    }
}

fn state_of(terminal: &Terminal) -> (GridSize, String, String) {
    let mut with_both_screens = Terminal::new(terminal.size);
    with_both_screens.set_seed_input(true);
    noa_vt::Stream::new().feed(&terminal.synthetic_seed(), &mut with_both_screens);
    let seed = with_both_screens.synthetic_seed();
    let seed = seed.escape_ascii().to_string();
    (terminal.size, terminal.title.clone(), seed)
}

fn row_text(terminal: &Terminal, y: u16) -> String {
    let row = terminal.active().visible_row(y).unwrap();
    let text: String = row.cells.iter().map(|cell| cell.ch).collect();
    text.trim_end().to_string()
}

#[test]
fn a_viewer_that_applies_nothing_does_not_stop_a_program_that_writes_fifty_megabytes() {
    const WRITES: usize = 800;
    let mut host = HostPane::start();
    let viewer = host.view();

    let held = viewer.terminal.lock();
    let mut program = host.program;
    let (finished, writer) = crossbeam_channel::bounded(1);
    std::thread::spawn(move || {
        for index in 0..WRITES {
            let line = format!("\x1b[3{}mwrite {index} of a long build log\r\n", index % 8);
            program.write(line.repeat(64 * 1024 / line.len()).as_bytes());
        }
        program.write(b"\x07\x1b]2;built\x1b\\\x1b]9;4;1;70\x1b\\\x1b[?2004h$ ");
        let _ = finished.send(program);
    });
    host.program = writer
        .recv_timeout(PATIENCE)
        .expect("the program is held by a viewer that applies nothing");
    drop(held);

    host.wait_until_seen_by(&viewer);
    assert_eq!(viewer.terminal.lock().title, "built");
    assert_eq!(viewer.bells.load(Ordering::Acquire), 0);
    host.program.write(b"\x07");
    wait_until("a bell in live output", || {
        viewer.bells.load(Ordering::Acquire) == 1
    });
    viewer.leave();
}

struct Dice(u64);

impl Dice {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % limit as u64) as usize
    }

    fn output(&mut self, bytes: usize) -> Vec<u8> {
        const PARTS: &[&str] = &[
            "plain words ",
            "\r\n",
            "日本語の行 ",
            "👩‍💻 é ",
            "\x1b[1;38;2;10;200;30mgreen\x1b[0m",
            "\x1b[7;44m blue \x1b[m",
            "\x1b[H",
            "\x1b[5;9Hhere",
            "\x1b[2J",
            "\x1b[K",
            "\x1b[3;10r",
            "\x1b[r",
            "\x1b[?1049h",
            "\x1b[?1049l",
            "\x1b[?25l",
            "\x1b[?25h",
            "\x1b[2L\x1b[3P",
            "\x1b7moved\x1b8",
            "\t",
            "\x1b]2;a title\x07",
            "\x1b]2;another title\x1b\\",
            "\x1b]9;4;1;30\x1b\\",
            "\x1b]9;4;0\x1b\\",
            "\x1b]8;;https://example.com\x1b\\link\x1b]8;;\x1b\\",
        ];
        let mut output = Vec::new();
        while output.len() < bytes {
            output.extend_from_slice(PARTS[self.below(PARTS.len())].as_bytes());
        }
        output
    }

    fn write_in_pieces(&mut self, program: &mut ProgramOutput, output: &[u8]) {
        let mut rest = output;
        while !rest.is_empty() {
            let (piece, after) = rest.split_at(rest.len().min(1 + self.below(16 * 1024)));
            program.write(piece);
            rest = after;
        }
    }
}

#[test]
fn random_writes_slow_reads_and_resizes_end_with_the_screen_of_the_host() {
    const ROUNDS: usize = 40;
    let mut dice = Dice(0x5eed_2027_0101);
    let mut host = HostPane::start();
    let viewer = host.view();
    let mut resizes = 0;
    for _ in 0..ROUNDS {
        match dice.below(6) {
            0 => {
                let held = viewer.terminal.lock();
                for _ in 0..1 + dice.below(4) {
                    let bytes = dice.below(MORE_THAN_A_VIEWER_MAY_OWE);
                    let output = dice.output(bytes);
                    dice.write_in_pieces(&mut host.program, &output);
                }
                drop(held);
            }
            1 => {
                let size = GridSize::new(20 + dice.below(100) as u16, 5 + dice.below(40) as u16);
                let mut held = viewer.terminal.lock();
                let output = dice.output(MORE_THAN_A_VIEWER_MAY_OWE);
                dice.write_in_pieces(&mut host.program, &output);
                host.host.resize(&mut host.terminal.lock(), size);
                held.resize(size);
                let output = dice.output(2000);
                dice.write_in_pieces(&mut host.program, &output);
                assert!(viewer.handle.resize(size));
                drop(held);
                resizes += 1;
                wait_until("the resize reaches the host", || {
                    host.host.sizes_from_the_viewer.lock().last() == Some(&size)
                });
            }
            2 => {
                let size = GridSize::new(20 + dice.below(100) as u16, 5 + dice.below(40) as u16);
                host.host.history_is_withheld.store(true, Ordering::Release);
                let held = viewer.terminal.lock();
                let output = dice.output(MORE_THAN_A_VIEWER_MAY_OWE);
                dice.write_in_pieces(&mut host.program, &output);
                drop(held);
                if dice.below(2) == 0 {
                    host.wait_until_seen_by(&viewer);
                }
                viewer.resize_as_the_window_does(size);
                wait_until("the resize reaches the host", || {
                    host.terminal.lock().size == size
                });
                host.wait_until_seen_by(&viewer);
                host.host
                    .history_is_withheld
                    .store(false, Ordering::Release);
            }
            3 => {
                let mut held = viewer.terminal.lock();
                held.scroll_viewport_up(1 + dice.below(30));
                let output = dice.output(MORE_THAN_A_VIEWER_MAY_OWE);
                dice.write_in_pieces(&mut host.program, &output);
                drop(held);
                let bytes = dice.below(MORE_THAN_A_VIEWER_MAY_OWE);
                let output = dice.output(bytes);
                dice.write_in_pieces(&mut host.program, &output);
                viewer.terminal.lock().scroll_viewport_to_bottom();
            }
            _ => {
                let bytes = dice.below(3000);
                let output = dice.output(bytes);
                dice.write_in_pieces(&mut host.program, &output);
            }
        }
        if dice.below(5) == 0 {
            host.wait_until_seen_by(&viewer);
        }
    }
    assert!(resizes > 5);

    host.wait_until_seen_by(&viewer);
    viewer.leave();
}

fn write_little_text_in_many_bytes(program: &mut ProgramOutput) {
    let colours = b"\x1b[31m\x1b[0m";
    program.write(&colours.repeat(MORE_THAN_A_VIEWER_MAY_OWE / colours.len()));
    program.write(b"new 1\r\nnew 2\r\nnew 3\r\n");
}

fn a_viewer_with_the_history_of_200_lines(host: &mut HostPane) -> Viewer {
    for line in 0..200 {
        host.program.write(format!("old {line}\r\n").as_bytes());
    }
    let viewer = host.view();
    wait_for_the_whole_history(host, &viewer);
    viewer
}

fn wait_for_the_whole_history(host: &HostPane, viewer: &Viewer) {
    let rows = host.terminal.lock().primary.scrollback_len();
    wait_until("the history", || viewer.history_rows() == rows);
}

fn wait_until_the_history_is_merged(viewer: &Viewer) {
    wait_until("the history is merged", || {
        let generation = viewer.handle.generation.load(Ordering::Acquire);
        has_merged_history(&viewer.handle.scrollback, generation)
    });
}

fn repaint_with(host: &mut HostPane, viewer: &Viewer, lines: &str) {
    let before = host.host.repaints.load(Ordering::Acquire);
    let held = viewer.terminal.lock();
    write_little_text_in_many_bytes(&mut host.program);
    host.program.write(lines.as_bytes());
    drop(held);
    host.wait_until_seen_by(viewer);
    assert!(host.host.repaints.load(Ordering::Acquire) > before);
}

#[test]
fn after_a_flood_at_the_bottom_the_screen_and_then_the_history_of_the_host_come_back() {
    let mut host = HostPane::start();
    let viewer = a_viewer_with_the_history_of_200_lines(&mut host);
    let missed: String = (0..500).map(|n| format!("missed {n}\r\n")).collect();
    repaint_with(&mut host, &viewer, &missed);
    wait_for_the_whole_history(&host, &viewer);
    assert_eq!(
        viewer.terminal.lock().scrollback_text(),
        host.terminal.lock().scrollback_text()
    );
    viewer.leave();
}

fn flood_while_the_viewer_reads(host: &mut HostPane, viewer: &Viewer) {
    let before = host.host.repaints.load(Ordering::Acquire);
    let held = viewer.terminal.lock();
    write_little_text_in_many_bytes(&mut host.program);
    drop(held);
    wait_until("the repaint is on its way", || {
        host.host.repaints.load(Ordering::Acquire) == before + 1
    });
    for part in 0..50 {
        let line = format!("\x1b[3{}mflood {part}\r\n", part % 8);
        host.program.write(line.repeat(20).as_bytes());
    }
}

fn assert_the_screen_stays(viewer: &Viewer, read: &[String]) {
    let since = Instant::now();
    wait_until("the screen stayed for a while", || {
        assert_eq!(viewer.screen(), read);
        since.elapsed() > 2 * CALM_BEFORE_HISTORY
    });
}

#[test]
fn a_flood_changes_nothing_that_is_read_until_the_reader_is_at_the_bottom_again() {
    let mut host = HostPane::start();
    let viewer = a_viewer_with_the_history_of_200_lines(&mut host);
    for time in 1..=2 {
        viewer.terminal.lock().scroll_viewport_up(20);
        let read = viewer.screen();
        let fetched = host.host.histories_given.load(Ordering::Acquire);

        flood_while_the_viewer_reads(&mut host, &viewer);
        assert!(viewer.handle.send_input(b"x".to_vec()));
        let typed = host.typed.recv_timeout(PATIENCE).unwrap();
        assert_eq!(typed.as_ref(), b"x");
        assert_the_screen_stays(&viewer, &read);
        assert_eq!(host.host.repaints.load(Ordering::Acquire), 2 * time - 1);
        assert_eq!(host.host.histories_given.load(Ordering::Acquire), fetched);

        viewer.terminal.lock().scroll_viewport_to_bottom();
        host.wait_until_seen_by(&viewer);
        assert_eq!(host.host.repaints.load(Ordering::Acquire), 2 * time);
        host.program.write(b"$ ");
        host.wait_until_seen_by(&viewer);
        wait_for_the_whole_history(&host, &viewer);
    }
    viewer.leave();
}

#[test]
fn a_window_that_grows_before_the_history_is_back_shows_what_the_host_shows() {
    let mut host = HostPane::start();
    let viewer = a_viewer_with_the_history_of_200_lines(&mut host);
    host.host.history_is_withheld.store(true, Ordering::Release);
    repaint_with(&mut host, &viewer, "$ ");

    for (cols, rows) in [(80, 30), (120, 30), (60, 40)] {
        let size = GridSize::new(cols, rows);
        viewer.resize_as_the_window_does(size);
        wait_until("the resize reaches the host", || {
            host.terminal.lock().size == size
        });
        host.wait_until_seen_by(&viewer);
    }
    viewer.leave();
}

#[test]
fn a_window_that_changes_its_size_during_a_flood_keeps_the_line_that_is_read() {
    let mut host = HostPane::start();
    let viewer = a_viewer_with_the_history_of_200_lines(&mut host);
    viewer.terminal.lock().set_keeps_view_on_resize(true);
    viewer.terminal.lock().scroll_viewport_up(50);
    let top = || row_text(&viewer.terminal.lock(), 0);
    let read = top();
    assert_eq!(read, "old 127");

    flood_while_the_viewer_reads(&mut host, &viewer);
    for (cols, rows) in [(80, 30), (100, 36), (60, 20)] {
        let size = GridSize::new(cols, rows);
        viewer.resize_as_the_window_does(size);
        wait_until("the resize reaches the host", || {
            host.terminal.lock().size == size
        });
        assert_eq!(top(), read);
    }
    assert_eq!(host.host.repaints.load(Ordering::Acquire), 1);

    viewer.terminal.lock().scroll_viewport_to_bottom();
    host.wait_until_seen_by(&viewer);
    viewer.leave();
}

#[test]
fn a_new_width_keeps_the_selection_unless_rows_were_dropped_that_are_not_back_yet() {
    for after_a_flood in [false, true] {
        let mut host = HostPane::start();
        host.program.write("the same\r\n".repeat(5000).as_bytes());
        host.program.write(b"$ ");
        let viewer = host.view();
        if after_a_flood {
            repaint_with(&mut host, &viewer, "$ ");
        }
        wait_for_the_whole_history(&host, &viewer);
        wait_until_the_history_is_merged(&viewer);
        let repaints = host.host.repaints.load(Ordering::Acquire);
        assert_eq!(repaints > 0, after_a_flood);

        let rows = viewer.history_rows();
        viewer.terminal.lock().set_keeps_view_on_resize(true);
        let points = [(2, rows - 100), (5, rows - 90)].map(|(x, y)| SelectionPoint::new(x, y));
        viewer.terminal.lock().set_selection(points[0], points[1]);
        let selected = viewer.terminal.lock().primary.selection;
        let text = viewer.terminal.lock().selected_text();
        assert!(text.as_ref().is_some_and(|text| text.contains("the same")));
        for cols in [100, 60, 120, 80] {
            let size = GridSize::new(cols, SIZE.rows);
            viewer.resize_as_the_window_does(size);
            wait_until("the resize reaches the host", || {
                host.terminal.lock().size == size
            });
            host.program.write(b"$ ");
            host.wait_until_seen_by(&viewer);
            let shown = viewer.terminal.lock();
            assert_eq!(shown.primary.scrollback_len(), rows, "{cols} columns");
            assert_eq!(shown.primary.selection, selected, "{cols} columns");
            assert_eq!(shown.selected_text(), text, "{cols} columns");
        }
        assert_eq!(host.host.repaints.load(Ordering::Acquire), repaints);
        viewer.leave();
    }
}

#[test]
fn a_repaint_that_cannot_get_the_size_of_the_view_is_asked_for_once() {
    let [host, here] = [(80, 24), (80, 30)].map(|(cols, rows)| GridSize::new(cols, rows));
    let mut size = SizeShown::of(host);
    assert!(!size.has_changed_to(host));
    assert!(size.has_changed_to(here));
    size.repainted(host, here);
    assert!(size.has_changed_to(here));
    size.repainted(host, here);
    assert!(!size.has_changed_to(here));
    size.repainted(here, here);
    assert!(!size.has_changed_to(here));
}

#[derive(Default)]
struct AppliedOutput {
    frames: VecDeque<usize>,
    unreported: usize,
    reports: Vec<usize>,
}

impl AttachTransport for AppliedOutput {
    fn take_seed(&mut self) -> Vec<u8> {
        Vec::new()
    }

    fn send_raw(&mut self, _bytes: &[u8]) -> Result<(), TransportFailure> {
        Ok(())
    }

    fn poll_raw(&mut self) -> Result<Option<Vec<u8>>, AttachFailure> {
        let frame = self.frames.pop_front().ok_or(AttachFailure::Transport)?;
        Ok((frame > 0).then(|| vec![b'x'; frame]))
    }

    fn applied(&mut self, bytes: usize) -> Result<(), TransportFailure> {
        self.unreported += bytes;
        if self.unreported >= 32 * 1024 {
            self.acknowledge()?;
        }
        Ok(())
    }

    fn bytes_until_acknowledgement(&self) -> usize {
        32 * 1024 - self.unreported
    }

    fn acknowledge(&mut self) -> Result<(), TransportFailure> {
        self.reports.push(std::mem::take(&mut self.unreported));
        Ok(())
    }

    fn set_poll_timeout(&mut self, _timeout: Duration) -> Result<(), TransportFailure> {
        Ok(())
    }

    fn close(&mut self) -> Result<(), TransportFailure> {
        Ok(())
    }

    fn send_ping(&mut self) -> Result<(), TransportFailure> {
        Ok(())
    }

    fn take_pong(&mut self) -> bool {
        false
    }
}

#[test]
fn applied_output_is_reported_every_32_kib_however_it_arrives() {
    const KIB: usize = 1024;
    let host = HostPane::start();
    let mut control = noa_ipc::Client::connect(
        &format!("ws://127.0.0.1:{}", host.server.port()),
        "token",
        requested_scopes(),
    )
    .unwrap();
    let mut attach = AppliedOutput {
        frames: VecDeque::from([31 * KIB, 64 * KIB, 0]),
        ..AppliedOutput::default()
    };
    let commands = crossbeam_channel::bounded(1);
    run_connected(
        host.pane,
        1,
        &mut control,
        &mut attach,
        &Arc::new(Mutex::new(Terminal::new(SIZE))),
        &mut noa_vt::Stream::new(),
        &BellCounter::default(),
        &commands.1,
        &AtomicU64::new(1),
        &Mutex::new(()),
        &AtomicBool::new(false),
        &Arc::new(Mutex::new(None)),
        &AtomicU64::new(DISCONNECTED_GENERATION),
        &AtomicU64::new(0),
        &crossbeam_channel::bounded(1).0,
        &Mutex::new(SIZE),
        SIZE,
    );
    assert_eq!(attach.reports, [32 * KIB, 32 * KIB, 31 * KIB]);
}

struct Line {
    port: u16,
    stopping: Arc<AtomicBool>,
    accepting: Option<std::thread::JoinHandle<()>>,
}

impl Line {
    const BYTES_PER_SECOND: f64 = 20e6 / 8.0;
    const ONE_WAY: Duration = Duration::from_millis(15);

    fn to(server: u16) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let stopping = Arc::<AtomicBool>::default();
        let accepting = std::thread::spawn({
            let stopping = stopping.clone();
            move || {
                let [up, down] = [(); 2].map(|()| Arc::new(Mutex::new(Instant::now())));
                for near in listener.incoming() {
                    if stopping.load(Ordering::Acquire) {
                        return;
                    }
                    let near = near.unwrap();
                    let far = TcpStream::connect(("127.0.0.1", server)).unwrap();
                    near.set_nodelay(true).unwrap();
                    far.set_nodelay(true).unwrap();
                    let (near_too, far_too) = (near.try_clone().unwrap(), far.try_clone().unwrap());
                    Self::carry(near, far, up.clone());
                    Self::carry(far_too, near_too, down.clone());
                }
            }
        });
        Self {
            port,
            stopping,
            accepting: Some(accepting),
        }
    }

    fn carry(mut from: TcpStream, mut to: TcpStream, free_at: Arc<Mutex<Instant>>) {
        let (sent, arriving) = crossbeam_channel::unbounded::<(Instant, Vec<u8>)>();
        std::thread::spawn(move || {
            let mut chunk = [0; 8 * 1024];
            while let Ok(length @ 1..) = from.read(&mut chunk) {
                let on_the_line = {
                    let mut free_at = free_at.lock();
                    let takes = Duration::from_secs_f64(length as f64 / Self::BYTES_PER_SECOND);
                    *free_at = Instant::now().max(*free_at) + takes;
                    *free_at
                };
                sleep_until(on_the_line);
                let _ = sent.send((on_the_line + Self::ONE_WAY, chunk[..length].to_vec()));
            }
        });
        std::thread::spawn(move || {
            for (arrives_at, bytes) in arriving {
                sleep_until(arrives_at);
                if to.write_all(&bytes).is_err() {
                    break;
                }
            }
            let _ = to.shutdown(Shutdown::Both);
        });
    }
}

impl Drop for Line {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        let _ = self.accepting.take().unwrap().join();
    }
}

fn sleep_until(then: Instant) {
    std::thread::sleep(then.saturating_duration_since(Instant::now()));
}

fn last_change_of_the_screen(viewer: &Viewer, shows_the_end: impl Fn(&str) -> bool) -> Instant {
    const STILL: Duration = Duration::from_millis(250);
    let screen = || viewer.screen().join("\n") + "\n";
    let deadline = Instant::now() + PATIENCE;
    let mut shown = screen();
    let mut changed_at = Instant::now();
    loop {
        let now_shown = screen();
        if now_shown != shown {
            shown = now_shown;
            changed_at = Instant::now();
        }
        if shows_the_end(&shown) && changed_at.elapsed() > STILL {
            return changed_at;
        }
        assert!(
            Instant::now() < deadline,
            "the flood never stopped: {shown}"
        );
        std::thread::sleep(Duration::from_micros(200));
    }
}

#[test]
fn an_interrupt_stops_a_flood_that_is_seen_over_a_slow_line() {
    interrupt_over_a_slow_line(
        "yes \"a line of a program that never stops to write what it does to the screen .\"",
    );
}

#[test]
fn an_interrupt_stops_a_flood_of_one_letter_lines_that_is_seen_over_a_slow_line() {
    interrupt_over_a_slow_line("yes");
}

fn interrupt_over_a_slow_line(flood: &str) {
    const TIMES: usize = 10;
    let pty = noa_pty::Pty::spawn(noa_pty::PtyConfig {
        size: SIZE,
        command: Some(vec![
            "/bin/sh".to_string(),
            "-c".to_string(),
            format!(
                "trap : INT; n=0; echo ready; while read line; do {flood}; n=$((n+1)); echo; echo \"stopped $n\"; done"
            ),
        ]),
        ..noa_pty::PtyConfig::default()
    })
    .unwrap();
    let host = HostPane::start_with_input(input_channel_with_budget(pty.writer().budget()));
    let line = Line::to(host.server.port());
    let viewer = host.view_through(line.port);
    host.program.limit_read_ahead(&pty);
    let HostPane {
        mut program,
        typed,
        host,
        server,
        ..
    } = host;
    let writer = pty.writer();
    let typing = std::thread::spawn(move || {
        for bytes in typed {
            let stamped = EchoStampedInput::new(bytes, Arc::default());
            writer.write_reserved(stamped).unwrap();
        }
    });
    let output = pty.event_rx().clone();
    let (stop, stopped) = crossbeam_channel::bounded::<()>(0);
    let running = std::thread::spawn(move || {
        loop {
            let next = crossbeam_channel::select! {
                recv(output) -> event => match event {
                    Ok(noa_pty::PtyEvent::Data(bytes)) => {
                        let mut size = bytes.len();
                        let mut rest = Vec::new();
                        while size < 1024 * 1024
                            && let Ok(noa_pty::PtyEvent::Data(bytes)) = output.try_recv()
                        {
                            size += bytes.len();
                            rest.push(bytes);
                        }
                        program.write_batch(bytes, rest);
                        ControlFlow::Continue(())
                    }
                    _ => ControlFlow::Break(()),
                },
                recv(stopped) -> _ => ControlFlow::Break(()),
            };
            if next.is_break() {
                return;
            }
        }
    });

    wait_until_the_history_is_merged(&viewer);
    let mut took = Vec::new();
    for time in 1..=TIMES {
        let repaints = host.repaints.load(Ordering::Acquire);
        assert!(viewer.handle.send_input(b"\r".to_vec()));
        wait_until("the line is full of the output of this round", || {
            host.repaints.load(Ordering::Acquire) > repaints + 2
                && !viewer.screen().iter().any(|row| row.starts_with("stopped"))
        });
        let pressed = Instant::now();
        assert!(viewer.handle.send_input(vec![3]));
        let end = format!("stopped {time}\n");
        let changed = last_change_of_the_screen(&viewer, |screen| screen.contains(&end));
        took.push(changed.saturating_duration_since(pressed));
    }
    println!("from the interrupt to the last change of the screen: {took:?}");

    viewer.leave();
    drop(stop);
    running.join().unwrap();
    drop(pty);
    drop((server, host));
    typing.join().unwrap();
}
