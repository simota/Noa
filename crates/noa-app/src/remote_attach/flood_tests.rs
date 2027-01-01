use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::ops::ControlFlow;

use noa_grid::kitty_clipboard::KittyClipboardRequest;
use noa_grid::{SelectionPoint, VisibleKittyPlacement};
use noa_ipc::backend::{GridResult, IpcBackend, PaneRef, TextResult, WindowRef};
use noa_ipc::{
    AttachOutputReceiver, AttachOutputSender, Broadcaster, CAPABILITY_ATTACH_ACKNOWLEDGE, IpcError,
    Reseed, Server, ServerConfig, ServerHandle, acknowledged_output_channel,
};

use super::device_tests::{PATIENCE, wait_until};
use super::*;
use crate::app::OpenSessions;
use crate::io_thread::{
    EchoStampedInput, ProgramOutput, PtyInputQueue, QueuedPtyInput, RawAttachTap, input_channel,
    input_channel_with_budget,
};
use crate::ipc_bridge::{AppIpcBackend, IpcAttachPane, IpcShared};

mod host_sizes;
mod styled;

const MORE_THAN_A_VIEWER_MAY_OWE: usize = 2 * noa_ipc::ATTACH_UNACKNOWLEDGED_LIMIT_BYTES as usize;
const SIZE: GridSize = GridSize { cols: 80, rows: 24 };

struct Host {
    app: AppIpcBackend,
    attached: IpcAttachPane,
    size: Mutex<GridSize>,
    sizes_from_the_viewer: Mutex<Vec<GridSize>>,
    history_is_withheld: AtomicBool,
    histories_given: AtomicUsize,
    each_history_waits_for: Mutex<Option<Receiver<()>>>,
    names_styled_history: AtomicBool,
    pages_asked_for: AtomicUsize,
    each_page_waits_for: Mutex<Option<Receiver<()>>>,
    repaints: AtomicUsize,
    each_repaint_waits_for: Mutex<Option<Receiver<()>>>,
}

impl IpcBackend for Host {
    fn capabilities(&self) -> Vec<&'static str> {
        let mut capabilities = vec![
            CAPABILITY_ATTACH_ACKNOWLEDGE,
            noa_ipc::CAPABILITY_PANE_ASKS_V1,
        ];
        if self.names_styled_history.load(Ordering::Acquire) {
            capabilities.push(noa_ipc::CAPABILITY_STYLED_HISTORY_V1);
        }
        capabilities
    }

    fn get_history(
        &self,
        pane: PaneRef,
        before: noa_ipc::HistoryPosition,
    ) -> Result<noa_ipc::HistoryAnswer, IpcError> {
        self.pages_asked_for.fetch_add(1, Ordering::AcqRel);
        let go_ahead = self.each_page_waits_for.lock().clone();
        if let Some(go_ahead) = go_ahead {
            let _ = go_ahead.recv();
        }
        self.app.get_history(pane, before)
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
        let history = self.app.get_text(pane, source, max_bytes);
        self.histories_given.fetch_add(1, Ordering::AcqRel);
        let go_ahead = self.each_history_waits_for.lock().clone();
        if let Some(go_ahead) = go_ahead {
            let _ = go_ahead.recv();
        }
        history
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
    ) -> Result<noa_ipc::AttachSeed, IpcError> {
        self.app.open_attach(pane, generation, output)
    }

    fn reseed_attach(&self, pane: PaneRef, generation: u64) -> Result<Reseed, IpcError> {
        let go_ahead = self.each_repaint_waits_for.lock().clone();
        if let Some(go_ahead) = go_ahead {
            let _ = go_ahead.recv();
        }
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

    fn take_asks(
        &self,
        _pane: PaneRef,
        generation: u64,
        _colors: noa_ipc::PaneColors,
    ) -> Result<(), IpcError> {
        self.attached
            .apply_to_terminal(generation, |terminal| terminal.set_serves_clipboard(false))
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
            each_history_waits_for: Mutex::default(),
            names_styled_history: AtomicBool::new(true),
            pages_asked_for: AtomicUsize::default(),
            each_page_waits_for: Mutex::default(),
            repaints: AtomicUsize::default(),
            each_repaint_waits_for: Mutex::default(),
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

    fn credentials(&self) -> RemoteConnectionCredentials {
        credentials_of(self.pane, self.server.port())
    }

    fn view(&self) -> Viewer {
        Viewer::of(self.credentials())
    }

    fn wait_until_seen_by(&self, viewer: &Viewer) {
        self.wait_until_shown_by(&viewer.terminal);
    }

    fn wait_until_shown_by(&self, terminal: &Mutex<Terminal>) {
        let deadline = Instant::now() + PATIENCE;
        loop {
            let shown = state_of(&terminal.lock());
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

fn credentials_of(pane: PaneRef, port: u16) -> RemoteConnectionCredentials {
    RemoteConnectionCredentials::new(
        RemoteEndpoint::parse(&format!("127.0.0.1:{port}")).unwrap(),
        RemoteToken::new("token".to_string()).unwrap(),
        pane,
    )
}

fn terminal_of_a_viewer() -> Terminal {
    let mut terminal = Terminal::new(SIZE);
    terminal.set_reply_writes_enabled(false);
    terminal
}

struct Viewer {
    handle: RemoteConnectionHandle,
    terminal: Arc<Mutex<Terminal>>,
    bells: Arc<AtomicUsize>,
    clipboard_writes: Arc<Mutex<Vec<String>>>,
    clipboard_replies: Arc<Mutex<Vec<String>>>,
}

impl Viewer {
    fn of(pane: impl Into<ListedPane>) -> Self {
        Self::with_terminal(pane, terminal_of_a_viewer())
    }

    fn with_terminal(pane: impl Into<ListedPane>, terminal: Terminal) -> Self {
        let terminal = Arc::new(Mutex::new(terminal));
        let notifier = Recorder::default();
        let handle = spawn_connection_manager(
            pane,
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
        Self {
            handle,
            terminal,
            bells: notifier.bells,
            clipboard_writes: notifier.clipboard_writes,
            clipboard_replies: notifier.clipboard_replies,
        }
    }

    fn screen(&self) -> Vec<String> {
        screen_of(&self.terminal)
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
struct Recorder {
    bells: Arc<AtomicUsize>,
    clipboard_writes: Arc<Mutex<Vec<String>>>,
    clipboard_replies: Arc<Mutex<Vec<String>>>,
}

impl ConnectionNotifier for Recorder {
    fn redraw(&self) {}

    fn bell(&self) {
        self.bells.fetch_add(1, Ordering::AcqRel);
    }

    fn asks(&self, asks: RemoteAsks) {
        let mut writes = self.clipboard_writes.lock();
        writes.extend(asks.clipboard_writes);
        for request in asks.kitty_clipboard {
            match request {
                KittyClipboardRequest::Write(write) => {
                    let [(_, data)] = &write.contents[..] else {
                        panic!("{} formats", write.contents.len());
                    };
                    writes.push(String::from_utf8(data.to_vec()).unwrap());
                }
                KittyClipboardRequest::Reply(reply) => {
                    let reply = String::from_utf8(reply).unwrap();
                    self.clipboard_replies.lock().push(reply);
                }
                KittyClipboardRequest::Read(_) => panic!("{request:?}"),
            }
        }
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

fn screen_of(terminal: &Mutex<Terminal>) -> Vec<String> {
    let terminal = terminal.lock();
    let rows = 0..terminal.size.rows;
    rows.map(|y| row_text(&terminal, y)).collect()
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
    const ROUNDS: usize = 48;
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

fn sixel_picture() -> Vec<Vec<u8>> {
    const WIDTH: usize = 512;
    const BANDS: usize = 48;
    let mut picture = b"\x1bPq".to_vec();
    for band in 0..BANDS {
        for colour in 0..8 {
            let share = 12 * colour;
            picture.extend(format!("#{colour};2;{share};50;{}", 100 - share).bytes());
            picture.extend((0..WIDTH).map(|x| {
                let is_drawn = (x / 64 + band) % 8 == colour;
                if is_drawn { b'~' } else { b'?' }
            }));
            picture.push(b'$');
        }
        picture.push(b'-');
    }
    picture.extend(b"\x1b\\");
    picture.chunks(64 * 1024).map(<[u8]>::to_vec).collect()
}

fn kitty_picture_in_chunks(action: char) -> Vec<Vec<u8>> {
    const SIDE: usize = 256;
    const COMMANDS_PER_WRITE: usize = 15;
    let pixels = "AQID".repeat(SIDE * SIDE);
    let chunks = pixels.len().div_ceil(4096);
    let commands: Vec<String> = (0..chunks)
        .map(|n| {
            let keys = format!("a={action},f=24,s={SIDE},v={SIDE},i=7,");
            let keys = if n == 0 { &keys } else { "" };
            let pixels = &pixels[n * 4096..pixels.len().min((n + 1) * 4096)];
            let more = u8::from(n + 1 < chunks);
            format!("\x1b_G{keys}m={more};{pixels}\x1b\\")
        })
        .collect();
    let writes = commands.chunks(COMMANDS_PER_WRITE);
    writes.map(|write| write.concat().into_bytes()).collect()
}

fn pictures_of(terminal: &Mutex<Terminal>) -> Vec<(VisibleKittyPlacement, Arc<[u8]>)> {
    let terminal = terminal.lock();
    let placements = terminal.kitty_visible_placements().into_iter();
    placements
        .map(|it| {
            let pixels = terminal.kitty_image(it.image_id).unwrap().rgba.clone();
            (it, pixels)
        })
        .collect()
}

#[test]
fn a_picture_larger_than_a_viewer_may_owe_arrives_as_a_whole() {
    let mut shown_later = kitty_picture_in_chunks('t');
    shown_later.push(b"\x1b_Ga=p,i=7\x1b\\".to_vec());
    for picture in [sixel_picture(), kitty_picture_in_chunks('T'), shown_later] {
        assert!(picture.concat().len() > noa_ipc::ATTACH_UNACKNOWLEDGED_LIMIT_BYTES as usize);
        let mut host = HostPane::start();
        let viewer = host.view();
        for terminal in [&host.terminal, &viewer.terminal] {
            terminal.lock().set_pixel_metrics(10, 20, 800, 480);
        }

        let held = viewer.terminal.lock();
        for part in &picture {
            host.program.write(part);
        }
        host.program.write(b"\r\n$ ");
        drop(held);
        host.wait_until_seen_by(&viewer);
        let shown = pictures_of(&viewer.terminal);
        assert_eq!(shown.len(), 1);
        assert_eq!(shown, pictures_of(&host.terminal));
        assert_eq!(host.host.repaints.load(Ordering::Acquire), 0);

        host.program.write(b"\x1b_Ga=d,d=A\x1b\\");
        assert!(pictures_of(&host.terminal).is_empty());
        repaint_with(&mut host, &viewer, "$ ");
        viewer.leave();
    }
}

fn a_host_and_a_viewer_with_pictures() -> (HostPane, Viewer) {
    let host = HostPane::start();
    let viewer = host.view();
    for terminal in [&host.terminal, &viewer.terminal] {
        terminal.lock().set_pixel_metrics(10, 20, 800, 480);
    }
    (host, viewer)
}

const PICTURE_SENT: &[u8] = b"\x1b_Ga=t,f=24,s=1,v=1,i=7;AQID\x1b\\";
const PICTURE_SHOWN: &[u8] = b"\x1b_Ga=p,i=7\x1b\\";

#[test]
fn no_output_is_dropped_while_a_pane_holds_a_picture_wherever_it_is() {
    let shown = [PICTURE_SENT, PICTURE_SHOWN].concat();
    let under_a_program_on_the_other_screen = [&shown, &b"\x1b[?1049h"[..]].concat();
    let above_what_scrolls = [&shown, &b"\x1b[2;24r\x1b[2;1H"[..]].concat();
    for (before, after) in [
        (
            &under_a_program_on_the_other_screen[..],
            &b"\x1b[?1049l"[..],
        ),
        (PICTURE_SENT, PICTURE_SHOWN),
        (&above_what_scrolls, b""),
    ] {
        let (mut host, viewer) = a_host_and_a_viewer_with_pictures();
        host.program.write(before);
        let held = viewer.terminal.lock();
        write_little_text_in_many_bytes(&mut host.program);
        drop(held);
        host.program.write(after);
        host.program.write(b"$ ");
        host.wait_until_seen_by(&viewer);
        assert_eq!(host.host.repaints.load(Ordering::Acquire), 0);
        assert_eq!(pictures_of(&viewer.terminal).len(), 1);
        assert_eq!(pictures_of(&viewer.terminal), pictures_of(&host.terminal));

        host.program.write(b"\x1b_Ga=d,d=I,i=7\x1b\\");
        repaint_with(&mut host, &viewer, "$ ");
        assert!(pictures_of(&viewer.terminal).is_empty());
        viewer.leave();
    }
}

#[test]
fn a_window_that_grows_beside_a_picture_after_dropped_output_shows_the_text_of_the_host() {
    let (mut host, viewer) = a_host_and_a_viewer_with_pictures();
    host.host.history_is_withheld.store(true, Ordering::Release);
    let missed: String = (0..500).map(|n| format!("missed {n}\r\n")).collect();
    repaint_with(&mut host, &viewer, &missed);
    host.program.write(b"\x1b[2;1H");
    host.program.write(&[PICTURE_SENT, PICTURE_SHOWN].concat());
    host.program.write(b"\x1b[24;1Hprogress 50%");
    host.wait_until_seen_by(&viewer);
    assert_eq!(pictures_of(&host.terminal).len(), 1);
    assert_eq!(pictures_of(&viewer.terminal), pictures_of(&host.terminal));

    let taller = GridSize::new(80, 30);
    viewer.resize_as_the_window_does(taller);
    wait_until("the resize reaches the host", || {
        host.terminal.lock().size == taller
    });
    assert_eq!(row_text(&host.terminal.lock(), 29), "progress 50%");
    host.wait_until_seen_by(&viewer);
    host.program.write(b"\r\x1b[2Kdone\x1b[24;1H\x1b[2Kstatus");
    host.wait_until_seen_by(&viewer);
    let screen = viewer.screen();
    assert_eq!((&screen[23][..], &screen[29][..]), ("status", "done"));
    assert_eq!(screen, screen_of(&host.terminal));
    viewer.leave();
}

#[test]
fn text_after_a_picture_that_was_broken_off_is_dropped() {
    let mut host = HostPane::start();
    let viewer = host.view();
    host.program.write(&kitty_picture_in_chunks('T')[0]);
    repaint_with(&mut host, &viewer, "$ ");
    viewer.leave();
}

const COPIED: &str = "YWJj";
const COPIED_TIMES: usize = 64 * 1024;
const OSC_52_COPY_OF_ONE_WORD: &[u8] = b"\x1b]52;c;YWJj\x07";
const KITTY_COPY_BEGINS: &[u8] = b"\x1b]5522;type=write:id=w1\x1b\\";
const KITTY_COPY_ENDS: &[u8] = b"\x1b]5522;type=wdata\x1b\\";

fn kitty_copied(data: &str) -> Vec<u8> {
    format!("\x1b]5522;type=wdata:mime=dGV4dC9wbGFpbg==;{data}\x1b\\").into_bytes()
}

fn pieces_of(output: &[u8]) -> Vec<Vec<u8>> {
    output.chunks(64 * 1024).map(<[u8]>::to_vec).collect()
}

fn kitty_copy_cut_before_its_last(bytes: usize) -> Vec<Vec<u8>> {
    let data = kitty_copied(&COPIED.repeat(COPIED_TIMES));
    let copy = [KITTY_COPY_BEGINS, &data, KITTY_COPY_ENDS].concat();
    let (before, last) = copy.split_at(copy.len() - bytes);
    let mut pieces = pieces_of(before);
    pieces.extend((!last.is_empty()).then(|| last.to_vec()));
    pieces
}

fn kitty_copy_in_short_packets() -> Vec<Vec<u8>> {
    let packet = kitty_copied(&COPIED.repeat(COPIED_TIMES / 64));
    let mut pieces = vec![KITTY_COPY_BEGINS.to_vec()];
    pieces.extend(std::iter::repeat_n(packet, 64));
    pieces.push(KITTY_COPY_ENDS.to_vec());
    pieces
}

#[test]
fn a_copy_larger_than_a_viewer_may_owe_arrives_once_where_the_viewer_serves_the_clipboard() {
    let copied = "abc".repeat(COPIED_TIMES);
    let osc_52 = format!("\x1b]52;c;{}\x07", COPIED.repeat(COPIED_TIMES)).into_bytes();
    let mut a_short_one_after_it = pieces_of(&osc_52);
    a_short_one_after_it.push(OSC_52_COPY_OF_ONE_WORD.to_vec());
    for (pieces, wanted) in [
        (pieces_of(&osc_52), vec![copied.clone()]),
        (a_short_one_after_it, vec![copied.clone(), "abc".to_owned()]),
        (kitty_copy_cut_before_its_last(0), vec![copied.clone()]),
        (
            kitty_copy_cut_before_its_last(KITTY_COPY_ENDS.len()),
            vec![copied.clone()],
        ),
        (
            kitty_copy_cut_before_its_last(KITTY_COPY_ENDS.len() - 1),
            vec![copied.clone()],
        ),
        (kitty_copy_in_short_packets(), vec![copied.clone()]),
    ] {
        assert_copies_arrive_once(&pieces, &wanted);
    }
}

fn a_viewer_that_serves_the_clipboard_of(host: &HostPane) -> Viewer {
    let pane = Arc::new(MirroredPane::new(None));
    pane.set_colors(Arc::new(noa_ipc::PaneColors {
        background: (0, 0, 0),
        cursor: (1, 1, 1),
        foreground: (2, 2, 2),
        palette: Box::new([(3, 3, 3); noa_ipc::PALETTE_COLORS]),
    }));
    pane.set_operated_here(true);
    let viewer = Viewer::of(ListedPane {
        target: host.credentials().into(),
        server_instance: None,
        mirrored: Some((SIZE, pane.clone())),
    });
    wait_until("the viewer serves the clipboard", || pane.serves_asks());
    viewer
}

fn assert_copies_arrive_once(pieces: &[Vec<u8>], wanted: &[String]) {
    let mut host = HostPane::start();
    let viewer = a_viewer_that_serves_the_clipboard_of(&host);
    let held = viewer.terminal.lock();
    for piece in pieces {
        host.program.write(piece);
    }
    drop(held);
    wait_until("every copy", || {
        viewer.clipboard_writes.lock().len() >= wanted.len()
    });
    assert_eq!(host.host.repaints.load(Ordering::Acquire), 0);

    repaint_with(&mut host, &viewer, "$ ");
    let arrived = viewer.clipboard_writes.lock().clone();
    let lengths: Vec<usize> = arrived.iter().map(String::len).collect();
    assert!(arrived == wanted, "{lengths:?}");
    assert!(viewer.clipboard_replies.lock().is_empty());
    let mut at_the_host = host.terminal.lock();
    assert!(at_the_host.take_pending_clipboard_writes().is_empty());
    assert!(at_the_host.take_pending_kitty_clipboard().is_empty());
    drop(at_the_host);
    viewer.leave();
}

#[test]
fn output_is_dropped_again_after_the_viewer_refused_a_kitty_copy_that_then_stops() {
    let a_word = kitty_copied(COPIED);
    for host_refuses_too in [true, false] {
        for (allows_writes, most_bytes, error) in [(false, None, "EPERM"), (true, Some(2), "EFBIG")]
        {
            let mut host = HostPane::start();
            let viewer = a_viewer_that_serves_the_clipboard_of(&host);
            let refusing = [
                Some(&viewer.terminal),
                host_refuses_too.then_some(&host.terminal),
            ];
            for terminal in refusing.into_iter().flatten() {
                let mut terminal = terminal.lock();
                terminal.osc52_policy.allow_write = allows_writes;
                terminal.kitty_clipboard_write_limit = most_bytes;
            }
            host.program.write(KITTY_COPY_BEGINS);
            host.program.write(&a_word);
            wait_until("the refusal", || {
                !viewer.clipboard_replies.lock().is_empty()
            });
            let refusal = format!("\x1b]5522;type=write:status={error}:id=w1\x1b\\");
            assert_eq!(*viewer.clipboard_replies.lock(), [refusal]);

            let what = format!("a repaint after {error}, host refuses too: {host_refuses_too}");
            wait_until(&what, || {
                let held = viewer.terminal.lock();
                write_little_text_in_many_bytes(&mut host.program);
                drop(held);
                host.wait_until_seen_by(&viewer);
                host.host.repaints.load(Ordering::Acquire) > 0
            });
            viewer.leave();
        }
    }
}

struct PaneWithoutSockets {
    host: Arc<Mutex<Terminal>>,
    program: ProgramOutput,
    sent: AttachOutputReceiver,
    viewer: Arc<Mutex<Terminal>>,
    viewer_stream: noa_vt::Stream,
    asked: Recorder,
    applied_bytes: u64,
}

impl PaneWithoutSockets {
    fn start() -> Self {
        let host = Arc::new(Mutex::new(Terminal::new(SIZE)));
        host.lock().set_serves_clipboard(false);
        let tap = RawAttachTap::default();
        let (output, sent) = acknowledged_output_channel();
        tap.register_and_seed(1, output, &host.lock()).unwrap();
        Self {
            program: ProgramOutput::of(host.clone(), tap),
            host,
            sent,
            viewer: Arc::new(Mutex::new(terminal_of_a_viewer())),
            viewer_stream: noa_vt::Stream::new(),
            asked: Recorder::default(),
            applied_bytes: 0,
        }
    }

    fn bytes_that_arrive_of<'a>(&mut self, pieces: impl IntoIterator<Item = &'a [u8]>) -> usize {
        for piece in pieces {
            self.program.write(piece);
        }
        let mut arrived = 0;
        while let Ok(bytes) = self.sent.try_recv() {
            let fed = feed_remote_bytes(&mut self.viewer_stream, &self.viewer, &bytes, &self.asked);
            self.asked.asks(fed.asks);
            arrived += bytes.len();
        }
        self.applied_bytes += arrived as u64;
        assert!(self.sent.acknowledge(self.applied_bytes));
        arrived
    }

    fn assert_one_copy_arrives<'a>(
        &mut self,
        pieces: impl Iterator<Item = &'a [u8]> + Clone,
        copied: &str,
        cut: &str,
    ) {
        let wanted: usize = pieces.clone().map(<[u8]>::len).sum();
        let arrived = self.bytes_that_arrive_of(pieces);
        let writes = std::mem::take(&mut *self.asked.clipboard_writes.lock());
        let lengths: Vec<usize> = writes.iter().map(String::len).collect();
        assert!(writes == [copied], "{cut}: {lengths:?}");
        assert!(self.asked.clipboard_replies.lock().is_empty(), "{cut}");
        assert_eq!(arrived, wanted, "{cut}");
        let mut host = self.host.lock();
        assert!(host.take_pending_clipboard_writes().is_empty(), "{cut}");
        assert!(host.take_pending_kitty_clipboard().is_empty(), "{cut}");
    }
}

fn assert_a_copy_arrives_once_wherever_it_is_cut(packets: &[Vec<u8>], copied: &str) {
    const LAST_BYTES_OF_A_PACKET: usize = 64;
    const CUTS_ELSEWHERE: usize = 200;
    let copy = packets.concat();
    let mut near_an_end = std::collections::BTreeSet::new();
    let mut end = copy.len();
    for packet in packets.iter().rev().take(3) {
        near_an_end.extend(end.saturating_sub(LAST_BYTES_OF_A_PACKET).max(1)..end);
        end -= packet.len();
    }
    let mut pane = PaneWithoutSockets::start();
    for &cut in &near_an_end {
        let (before, after) = copy.split_at(cut);
        let in_two = before.chunks(64 * 1024).chain(after.chunks(64 * 1024));
        pane.assert_one_copy_arrives(in_two, copied, &format!("cut at {cut}"));
        let (one_byte, after) = after.split_at(1);
        let around_a_byte = before
            .chunks(64 * 1024)
            .chain([one_byte])
            .chain(after.chunks(64 * 1024));
        pane.assert_one_copy_arrives(around_a_byte, copied, &format!("only byte {cut}"));
    }
    let mut dice = Dice(0x5522);
    let mut elsewhere = std::collections::BTreeSet::new();
    while elsewhere.len() < CUTS_ELSEWHERE {
        let cut = 1 + dice.below(copy.len() - 1);
        if !near_an_end.contains(&cut) {
            elsewhere.insert(cut);
        }
    }
    for cut in elsewhere {
        let (before, after) = copy.split_at(cut);
        let in_two = before.chunks(64 * 1024).chain(after.chunks(64 * 1024));
        pane.assert_one_copy_arrives(in_two, copied, &format!("cut at {cut}"));
    }
}

#[test]
fn a_kitty_copy_of_32_packets_arrives_once_wherever_it_is_cut() {
    const WORDS: usize = 32_426;
    let data = COPIED.repeat(WORDS);
    let mut packets = vec![KITTY_COPY_BEGINS.to_vec()];
    for part in data.as_bytes().chunks(4096) {
        packets.push(kitty_copied(std::str::from_utf8(part).unwrap()));
    }
    assert_eq!(packets.len(), 1 + 32);
    assert_eq!(packets.concat().len(), 2 * 64 * 1024 + 1);
    packets.push(KITTY_COPY_ENDS.to_vec());
    assert_a_copy_arrives_once_wherever_it_is_cut(&packets, &"abc".repeat(WORDS));
}

#[test]
fn a_kitty_copy_of_one_packet_arrives_once_wherever_it_is_cut() {
    let packets = [
        KITTY_COPY_BEGINS.to_vec(),
        kitty_copied(&COPIED.repeat(COPIED_TIMES)),
        KITTY_COPY_ENDS.to_vec(),
    ];
    assert_a_copy_arrives_once_wherever_it_is_cut(&packets, &"abc".repeat(COPIED_TIMES));
}

#[test]
fn an_osc_52_copy_arrives_once_wherever_it_is_cut_and_however_it_ends() {
    let data = COPIED.repeat(COPIED_TIMES);
    let copied = "abc".repeat(COPIED_TIMES);
    std::thread::scope(|scope| {
        for end in ["\x07", "\x1b\\"] {
            let packet = format!("\x1b]52;c;{data}{end}").into_bytes();
            let copied = &copied;
            scope.spawn(move || assert_a_copy_arrives_once_wherever_it_is_cut(&[packet], copied));
        }
    });
}

#[test]
fn a_chunk_of_output_between_the_packets_of_a_kitty_copy_is_kept() {
    let data = kitty_copied(&COPIED.repeat(COPIED_TIMES));
    let pieces = pieces_of(&data);
    let text = [b'x'; 64 * 1024];
    let copy = [KITTY_COPY_BEGINS, &text]
        .into_iter()
        .chain(pieces.iter().map(Vec::as_slice))
        .chain([&text[..], KITTY_COPY_ENDS]);
    let mut pane = PaneWithoutSockets::start();
    pane.assert_one_copy_arrives(copy, &"abc".repeat(COPIED_TIMES), "mixed with text");
}

#[test]
fn one_chunk_after_a_string_that_must_arrive_is_kept_and_then_output_is_dropped() {
    const TEXT: &[u8] = b"$ ";
    let by_bel: &[&[u8]] = &[b"\x07", TEXT, TEXT];
    let by_st: [(&[&[u8]], usize); 4] = [
        (&[b"\x1b\\", TEXT, TEXT], 2),
        (&[b"\x1b", b"\\", TEXT, TEXT], 3),
        (&[b"\x1b\\", TEXT, b"$ \x1b", b"[m"], 3),
        (&[b"\x1b\\$ ", TEXT, TEXT], 2),
    ];
    for begun in [
        "\x1b]52;c;",
        "\x1b]5522;type=wdata:mime=dGV4dC9wbGFpbg==;",
        "\x1b]1337;SetUserVar=a=",
        "\x1bP$q",
        "\x1b_Ga=q;",
    ] {
        let more_than_a_viewer_may_owe = format!("\x1b]52;c;{}\x07", COPIED.repeat(COPIED_TIMES));
        let string = format!("{begun}{COPIED}");
        let before_the_end = [more_than_a_viewer_may_owe, string].concat();
        let pieces = pieces_of(before_the_end.as_bytes());
        let is_an_osc = begun.starts_with("\x1b]");
        let ends = by_st.iter().copied();
        for (end, kept) in ends.chain(is_an_osc.then_some((by_bel, 2))) {
            let wanted = before_the_end.len() + end[..kept].concat().len();
            let mut pane = PaneWithoutSockets::start();
            let output = pieces.iter().map(Vec::as_slice).chain(end.iter().copied());
            assert_eq!(
                pane.bytes_that_arrive_of(output),
                wanted,
                "{begun:?} {end:?}"
            );
        }
    }
}

#[test]
fn a_kitty_copy_that_only_the_host_refuses_arrives_once() {
    let data = kitty_copied(&COPIED.repeat(COPIED_TIMES));
    let pieces = pieces_of(&data);
    let copy = [KITTY_COPY_BEGINS]
        .into_iter()
        .chain(pieces.iter().map(Vec::as_slice))
        .chain([KITTY_COPY_ENDS]);
    for (allows_writes, most_bytes) in [(false, None), (true, Some(1000))] {
        let mut pane = PaneWithoutSockets::start();
        let mut host = pane.host.lock();
        host.osc52_policy.allow_write = allows_writes;
        host.kitty_clipboard_write_limit = most_bytes;
        drop(host);
        let host = format!("writes: {allows_writes}, at most {most_bytes:?}");
        pane.assert_one_copy_arrives(copy.clone(), &"abc".repeat(COPIED_TIMES), &host);
    }
}

#[test]
fn a_flood_of_linked_lines_is_dropped_like_plain_lines() {
    const LINE_BYTES: usize = 128;
    const CHUNKS: usize = 16;
    let open = format!("{}\x1b]8;;https://example.com/", "x".repeat(64));
    let close = "\x1b\\item\x1b]8;;\x1b\\\r\n";
    let path = "p".repeat(LINE_BYTES - open.len() - close.len());
    let flood = format!("{open}{path}{close}").repeat(CHUNKS * 64 * 1024 / LINE_BYTES);
    let (first, rest) = flood.as_bytes().split_at(open.len() + path.len() / 2);
    let (rest, last) = rest.split_at(rest.len() / (64 * 1024) * (64 * 1024));

    let mut host = HostPane::start();
    let viewer = host.view();
    let held = viewer.terminal.lock();
    host.program.write(first);
    for piece in pieces_of(rest) {
        host.program.write(&piece);
    }
    drop(held);
    wait_until("a repaint", || {
        host.host.repaints.load(Ordering::Acquire) > 0
    });
    host.program.write(last);
    host.program.write(b"$ ");
    host.wait_until_seen_by(&viewer);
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

        let back_at_the_bottom = Instant::now();
        viewer.terminal.lock().scroll_viewport_to_bottom();
        host.wait_until_seen_by(&viewer);
        assert_eq!(host.host.repaints.load(Ordering::Acquire), 2 * time);
        host.program.write(b"$ ");
        host.wait_until_seen_by(&viewer);
        wait_for_the_whole_history(&host, &viewer);
        assert!(back_at_the_bottom.elapsed() < REMOTE_HEARTBEAT_INTERVAL / 2);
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
    announces_a_repaint: bool,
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

    fn poll_output(&mut self) -> Result<Option<AttachOutput>, AttachFailure> {
        if std::mem::take(&mut self.announces_a_repaint) {
            return Ok(Some(AttachOutput::RepaintAnnounced));
        }
        Ok(self.poll_raw()?.map(AttachOutput::Live))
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
        &Recorder::default(),
        &commands.1,
        &AtomicU64::new(1),
        &Mutex::new(()),
        &AtomicBool::new(false),
        &Arc::new(Mutex::new(None)),
        &AtomicU64::new(DISCONNECTED_GENERATION),
        &AtomicU64::new(0),
        &StyledHistory::unused(),
        &crossbeam_channel::bounded(1).0,
        &Mutex::new(SIZE),
        SIZE,
    );
    assert_eq!(attach.reports, [32 * KIB, 32 * KIB, 31 * KIB]);
}

#[test]
fn a_history_on_its_way_when_a_repaint_is_announced_is_not_applied() {
    let mut host = HostPane::start();
    for line in 0..200 {
        host.program.write(format!("old {line}\r\n").as_bytes());
    }
    let (let_one_go, go_ahead) = crossbeam_channel::bounded(0);
    *host.host.each_history_waits_for.lock() = Some(go_ahead);
    let histories_asked_for = |count| {
        wait_until("the history is asked for", || {
            host.host.histories_given.load(Ordering::Acquire) == count
        });
    };

    let shown = Arc::new(Mutex::new(Terminal::new(SIZE)));
    let screen = host.terminal.lock().compact_seed();
    shown.lock().set_seed_input(true);
    noa_vt::Stream::new().feed(&screen, &mut *shown.lock());
    shown.lock().set_seed_input(false);
    assert_eq!(screen_of(&shown), screen_of(&host.terminal));

    let active = Arc::new(AtomicU64::new(1));
    let guard = Arc::<Mutex<()>>::default();
    let requested = Arc::new(AtomicU64::new(1));
    let announced = Arc::<AtomicU64>::default();
    let stopping = Arc::<AtomicBool>::default();
    let fetched = Arc::<Mutex<Option<CachedRemoteScrollback>>>::default();
    let (wake, woken) = crossbeam_channel::bounded(1);
    let worker = std::thread::spawn({
        let credentials = Arc::new(Mutex::new(host.credentials()));
        let (active, guard, requested) = (active.clone(), guard.clone(), requested.clone());
        let (announced, stopping) = (announced.clone(), stopping.clone());
        let (fetched, shown) = (fetched.clone(), shown.clone());
        move || {
            run_scrollback_worker(
                credentials,
                IpcConnectionFactory,
                active,
                guard,
                requested,
                announced,
                StyledHistory::unused(),
                stopping,
                woken,
                fetched,
                shown,
                Recorder::default(),
            );
        }
    });
    histories_asked_for(1);

    let mut control = noa_ipc::Client::connect(
        &format!("ws://127.0.0.1:{}", host.server.port()),
        "token",
        requested_scopes(),
    )
    .unwrap();
    run_connected(
        host.pane,
        1,
        &mut control,
        &mut AppliedOutput {
            announces_a_repaint: true,
            ..AppliedOutput::default()
        },
        &shown,
        &mut noa_vt::Stream::new(),
        &Recorder::default(),
        &crossbeam_channel::bounded(1).1,
        &active,
        &guard,
        &stopping,
        &fetched,
        &requested,
        &announced,
        &StyledHistory::unused(),
        &wake,
        &Mutex::new(SIZE),
        SIZE,
    );
    let_one_go.send_timeout((), PATIENCE).unwrap();
    schedule_scrollback_backfill(1, &requested, &wake);
    histories_asked_for(2);
    assert_eq!(shown.lock().primary.scrollback_len(), 0);

    stopping.store(true, Ordering::Release);
    drop((let_one_go, wake));
    worker.join().unwrap();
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

fn last_change_of_the_screen(
    terminal: &Mutex<Terminal>,
    looked_at_every: Duration,
    shows_the_end: impl Fn(&str) -> bool,
) -> Instant {
    const STILL: Duration = Duration::from_millis(250);
    let screen = || screen_of(terminal).join("\n") + "\n";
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
        std::thread::sleep(looked_at_every);
    }
}

fn rest_of_the_batch(
    first: &noa_pty::PtyData,
    mut next: impl FnMut() -> Option<noa_pty::PtyData>,
) -> Vec<noa_pty::PtyData> {
    let mut size = first.len();
    let mut rest = Vec::new();
    while size < 1024 * 1024
        && let Some(bytes) = next()
    {
        size += bytes.len();
        rest.push(bytes);
    }
    rest
}

struct RunningProgram {
    pty: noa_pty::Pty,
    host: Arc<Host>,
    server: ServerHandle,
    terminal: Arc<Mutex<Terminal>>,
    pane: PaneRef,
    is_as_far_behind: Receiver<()>,
    stop: Sender<()>,
    running: std::thread::JoinHandle<()>,
    typing: std::thread::JoinHandle<()>,
}

impl RunningProgram {
    fn of_shell(script: String, behind_by_bytes: usize) -> Self {
        let pty = noa_pty::Pty::spawn(noa_pty::PtyConfig {
            size: SIZE,
            command: Some(vec!["/bin/sh".to_string(), "-c".to_string(), script]),
            ..noa_pty::PtyConfig::default()
        })
        .unwrap();
        let host = HostPane::start_with_input(input_channel_with_budget(pty.writer().budget()));
        host.program.control_read_ahead_of(&pty);
        let HostPane {
            host,
            terminal,
            mut program,
            typed,
            server,
            pane,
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
        let (behind, is_as_far_behind) = crossbeam_channel::bounded(1);
        let running = std::thread::spawn(move || {
            let mut waiting = VecDeque::new();
            let mut waiting_bytes = 0;
            while waiting_bytes < behind_by_bytes
                && let Ok(noa_pty::PtyEvent::Data(bytes)) = output.recv()
            {
                waiting_bytes += bytes.len();
                waiting.push_back(bytes);
            }
            behind.send(()).unwrap();
            while let Some(bytes) = waiting.pop_front() {
                let rest = rest_of_the_batch(&bytes, || waiting.pop_front());
                program.write_batch(bytes, rest);
            }
            loop {
                let next = crossbeam_channel::select! {
                    recv(output) -> event => match event {
                        Ok(noa_pty::PtyEvent::Data(bytes)) => {
                            let rest = rest_of_the_batch(&bytes, || match output.try_recv() {
                                Ok(noa_pty::PtyEvent::Data(bytes)) => Some(bytes),
                                _ => None,
                            });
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
        Self {
            pty,
            host,
            server,
            terminal,
            pane,
            is_as_far_behind,
            stop,
            running,
            typing,
        }
    }

    fn view_over(&self, line: &Line) -> Viewer {
        Viewer::of(credentials_of(self.pane, line.port))
    }

    fn end(self) {
        drop(self.stop);
        self.running.join().unwrap();
        drop(self.pty);
        drop((self.server, self.host));
        self.typing.join().unwrap();
    }
}

fn print_the_load_at_the_start() {
    let mut of_the_last_minute = 0.0;
    // SAFETY: the pointer is to one `f64`, and one sample is asked for.
    let samples = unsafe { libc::getloadavg(&mut of_the_last_minute, 1) };
    assert_eq!(samples, 1);
    println!("1-minute load at the start: {of_the_last_minute:.2}");
}

const LINES_OF_ONE_LETTER: &str = "yes";
const LONG_LINES: &str =
    "yes \"a line of a program that never stops to write what it does to the screen .\"";

#[test]
fn an_interrupt_stops_a_flood_that_is_seen_over_a_slow_line() {
    interrupt_over_a_slow_line(LONG_LINES);
}

#[test]
fn an_interrupt_stops_a_flood_of_one_letter_lines_that_is_seen_over_a_slow_line() {
    interrupt_over_a_slow_line(LINES_OF_ONE_LETTER);
}

fn interrupt_over_a_slow_line(flood: &str) {
    const TIMES: usize = 10;
    print_the_load_at_the_start();
    let script = format!(
        "trap : INT; n=0; echo ready; while read line; do {flood}; n=$((n+1)); echo; echo \"stopped $n\"; done"
    );
    let program = RunningProgram::of_shell(script, 0);
    let line = Line::to(program.server.port());
    let viewer = program.view_over(&line);
    wait_until_the_history_is_merged(&viewer);
    let mut took = Vec::new();
    for time in 1..=TIMES {
        let repaints = program.host.repaints.load(Ordering::Acquire);
        assert!(viewer.handle.send_input(b"\r".to_vec()));
        wait_until("the line is full of the output of this round", || {
            program.host.repaints.load(Ordering::Acquire) > repaints + 2
                && !viewer.screen().iter().any(|row| row.starts_with("stopped"))
        });
        let pressed = Instant::now();
        let ended = interrupt_and_see_the_end(&viewer, &format!("stopped {time}\n"));
        took.push(ended.saturating_duration_since(pressed));
    }
    println!("from the interrupt to the last change of the screen: {took:?}");

    viewer.leave();
    program.end();
}

fn interrupt_and_see_the_end(viewer: &Viewer, end: &str) -> Instant {
    assert!(viewer.handle.send_input(vec![3]));
    last_change_of_the_screen(&viewer.terminal, Duration::from_micros(200), |screen| {
        screen.contains(end)
    })
}

fn signed_milliseconds(from: Instant, to: Instant) -> f64 {
    let after = to.saturating_duration_since(from).as_secs_f64();
    let before = from.saturating_duration_since(to).as_secs_f64();
    (after - before) * 1e3
}

#[test]
fn an_interrupt_stops_a_flood_that_ran_before_the_viewer_came() {
    interrupt_a_flood_that_ran_before(LONG_LINES);
}

#[test]
fn an_interrupt_stops_a_flood_of_one_letter_lines_that_ran_before_the_viewer_came() {
    interrupt_a_flood_that_ran_before(LINES_OF_ONE_LETTER);
}

fn interrupt_a_flood_that_ran_before(flood: &str) {
    const PANES: usize = 10;
    const MOST_THAT_IS_READ_AHEAD_BYTES: usize = 32 * 1024 * 1024;
    const END: &str = "stopped\n";
    print_the_load_at_the_start();
    let flooding = || {
        let script = format!("trap : INT; {flood}; echo; echo stopped; read line");
        let program = RunningProgram::of_shell(script, MOST_THAT_IS_READ_AHEAD_BYTES);
        let is_behind = program.is_as_far_behind.recv_timeout(PATIENCE);
        is_behind.expect("the flood never got as far ahead as it may");
        program
    };
    let mut at_the_host = Vec::new();
    let mut at_the_viewer = Vec::new();
    let mut after_the_host = Vec::new();
    let end_at_the_host = |program: &RunningProgram| {
        last_change_of_the_screen(&program.terminal, Duration::from_millis(2), |screen| {
            screen.contains(END)
        })
    };
    for _ in 0..PANES {
        let program = flooding();
        let pressed = Instant::now();
        program.pty.writer().write(&[3]).unwrap();
        at_the_host.push(end_at_the_host(&program).saturating_duration_since(pressed));
        program.end();

        let program = flooding();
        let line = Line::to(program.server.port());
        let viewer = program.view_over(&line);
        wait_until("the output is seen", || {
            viewer.screen().iter().filter(|row| !row.is_empty()).count() > SIZE.rows as usize / 2
        });
        let pressed = Instant::now();
        let (ended_here, ended_there) = std::thread::scope(|scope| {
            let ended_there = scope.spawn(|| end_at_the_host(&program));
            let ended_here = interrupt_and_see_the_end(&viewer, END);
            (ended_here, ended_there.join().unwrap())
        });
        at_the_viewer.push(ended_here.saturating_duration_since(pressed));
        after_the_host.push(signed_milliseconds(ended_there, ended_here));
        viewer.leave();
        program.end();
    }
    println!("from the interrupt to the last change of the screen of the host: {at_the_host:?}");
    println!("from the interrupt to the last change of the screen: {at_the_viewer:?}");
    println!(
        "from the last change at the host to the last change of the screen, in ms: {after_the_host:.1?}"
    );
}
