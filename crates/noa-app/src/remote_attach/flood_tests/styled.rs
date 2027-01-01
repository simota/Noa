use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;

use noa_core::{CellAttrs, Color};
use noa_grid::Cell;
use noa_ipc::{HistoryAnswer, HistoryPosition, MAX_HISTORY_PAGE_BYTES, StyledRows, WireId};

use super::super::device_tests::FakeLink;
use super::super::styled_history::{AfterCalm, RepaintForHistory, decode};
use super::*;

struct ForwardedPort {
    socket: PathBuf,
    is_closed: Arc<AtomicBool>,
    accepting: Option<std::thread::JoinHandle<()>>,
}

impl ForwardedPort {
    fn open(port: u16, name: &str) -> Self {
        let file = format!("noa-{}-styled-{name}.sock", std::process::id());
        let socket = std::env::temp_dir().join(file);
        let listener = UnixListener::bind(&socket).unwrap();
        let is_closed = Arc::<AtomicBool>::default();
        let accepting = std::thread::spawn({
            let is_closed = is_closed.clone();
            move || {
                for near in listener.incoming().map(Result::unwrap) {
                    if is_closed.load(Ordering::Acquire) {
                        return;
                    }
                    let far = TcpStream::connect(("127.0.0.1", port)).unwrap();
                    let (near_out, far_out) = (near.try_clone().unwrap(), far.try_clone().unwrap());
                    std::thread::spawn(move || {
                        let _ = std::io::copy(&mut &near, &mut &far);
                        let _ = far.shutdown(Shutdown::Write);
                    });
                    std::thread::spawn(move || {
                        let _ = std::io::copy(&mut &far_out, &mut &near_out);
                        let _ = near_out.shutdown(Shutdown::Write);
                    });
                }
            }
        });
        Self {
            socket,
            is_closed,
            accepting: Some(accepting),
        }
    }
}

impl Drop for ForwardedPort {
    fn drop(&mut self) {
        self.is_closed.store(true, Ordering::Release);
        let _ = UnixStream::connect(&self.socket);
        let _ = self.accepting.take().unwrap().join();
        let _ = std::fs::remove_file(&self.socket);
    }
}

struct DevicePane {
    host: HostPane,
    link: Arc<FakeLink>,
    forwarded: ForwardedPort,
}

impl DevicePane {
    fn start(name: &str) -> Self {
        let host = HostPane::start();
        let forwarded = ForwardedPort::open(host.server.port(), name);
        let link = FakeLink::up(forwarded.socket.to_str().unwrap(), "token");
        Self {
            host,
            link,
            forwarded,
        }
    }

    fn target(&self) -> RemoteTarget {
        RemoteTarget::Device {
            device: "home-mini".parse().unwrap(),
            link: self.link.clone(),
            pane_id: self.host.pane,
        }
    }

    fn write(&mut self, output: &[u8]) {
        for piece in output.chunks(16 * 1024) {
            self.host.program.write(piece);
        }
    }

    fn view(&self) -> Viewer {
        Viewer::of(self.target())
    }

    fn pages_asked_for(&self) -> usize {
        self.host.host.pages_asked_for.load(Ordering::Acquire)
    }

    fn repaints(&self) -> usize {
        self.host.host.repaints.load(Ordering::Acquire)
    }

    fn hold_each_page(&self) -> Sender<()> {
        let (let_one_go, go_ahead) = crossbeam_channel::bounded(0);
        *self.host.host.each_page_waits_for.lock() = Some(go_ahead);
        let_one_go
    }

    fn let_pages_go(&self) {
        *self.host.host.each_page_waits_for.lock() = None;
    }

    fn wait_until_page_is_asked_for(&self, page: usize) {
        wait_until("a page is asked for", || self.pages_asked_for() >= page);
    }

    fn wait_for_the_history(&self, viewer: &Viewer) {
        let deadline = Instant::now() + 2 * PATIENCE;
        loop {
            let difference = first_difference(
                &self.host.terminal.lock(),
                &viewer.terminal.lock(),
                usize::MAX,
            );
            let Some(difference) = difference else {
                break;
            };
            assert!(Instant::now() < deadline, "{difference}");
            std::thread::yield_now();
        }
        self.host.wait_until_seen_by(viewer);
        let texts_fetched = self.host.host.histories_given.load(Ordering::Acquire);
        assert_eq!(texts_fetched, 0);
    }

    fn leave(self, viewer: Viewer) {
        viewer.leave();
        drop(self.forwarded);
    }
}

fn shown_cell(terminal: &Terminal, cell: &Cell) -> (Cell, Option<noa_grid::Hyperlink>) {
    let link = cell
        .hyperlink
        .map(|id| terminal.hyperlinks[id.get()].clone());
    let mut cell = Cell {
        hyperlink: None,
        ..*cell
    };
    cell.attrs.remove(CellAttrs::WIDE_PAD);
    (cell, link)
}

fn first_difference(host: &Terminal, viewer: &Terminal, rows: usize) -> Option<String> {
    let [host_rows, viewer_rows] = [host, viewer].map(|it| it.primary.total_rows());
    if host_rows.min(rows) != viewer_rows.min(rows) {
        return Some(format!("{viewer_rows} rows for {host_rows}"));
    }
    (1..=host_rows.min(rows)).find_map(|above_the_end| {
        let there = host.primary.absolute_row(host_rows - above_the_end)?;
        let here = viewer.primary.absolute_row(viewer_rows - above_the_end)?;
        let cells = there.cells.iter().zip(&here.cells);
        let cells_differ = cells
            .clone()
            .any(|(there, here)| shown_cell(host, there) != shown_cell(viewer, here));
        let differs =
            cells_differ || there.cells.len() != here.cells.len() || there.wrapped != here.wrapped;
        differs.then(|| format!("{above_the_end} rows above the end"))
    })
}

fn styled_lines(numbers: std::ops::Range<usize>) -> Vec<u8> {
    let line = |n: usize| match n % 7 {
        0 => format!("\x1b[3{}mpalette {n}\x1b[0m plain\r\n", n % 8),
        1 => format!(
            "\x1b[1;4;38;2;{};2;3;58;2;9;8;7mrgb {n}\x1b[0m\r\n",
            n % 256
        ),
        2 => format!("e\u{301} 日本語 {n} 👩\u{200d}💻 界\r\n"),
        3 => format!(
            "\x1b]8;id=i{};https://example.com/{}\x1b\\link {n}\x1b]8;;\x1b\\ tail\r\n",
            n % 5,
            n % 50
        ),
        4 => format!("{n} {}界\r\n", "wrapped over rows ".repeat(6)),
        5 => "\r\n".to_owned(),
        _ => format!("\x1b[48;5;{}mpainted {n}\x1b[K\x1b[0m\r\n", n % 256),
    };
    numbers.map(line).collect::<String>().into_bytes()
}

#[test]
fn five_thousand_styled_rows_are_those_of_the_host_cell_by_cell() {
    let mut pane = DevicePane::start("rows");
    pane.write(&styled_lines(0..5000));
    let of_a_mirror_window = ListedPane {
        target: pane.target(),
        server_instance: None,
        mirrored: Some((SIZE, Arc::new(MirroredPane::new(None)))),
    };
    for shown_in in [ListedPane::from(pane.target()), of_a_mirror_window] {
        let asked_before = pane.pages_asked_for();
        let viewer = Viewer::of(shown_in);
        pane.wait_for_the_history(&viewer);
        assert!(viewer.history_rows() >= 5000);
        assert!(pane.pages_asked_for() > asked_before + 10);
        assert_eq!(pane.repaints(), 0);
        viewer.leave();
    }
}

#[test]
fn output_that_goes_on_between_the_pages_stays_below_them() {
    let mut pane = DevicePane::start("between");
    pane.write(&styled_lines(0..5000));
    let let_one_go = pane.hold_each_page();
    let viewer = pane.view();
    for page in 1..=5 {
        pane.wait_until_page_is_asked_for(page);
        pane.write(&styled_lines(page * 10_000..page * 10_000 + 40));
        let_one_go.send_timeout((), PATIENCE).unwrap();
    }
    pane.wait_until_page_is_asked_for(6);
    assert!(viewer.history_rows() < 1000);
    pane.let_pages_go();
    drop(let_one_go);
    pane.wait_for_the_history(&viewer);
    assert_eq!(pane.repaints(), 0);
    pane.leave(viewer);
}

#[test]
fn after_a_flood_and_its_repaint_the_styled_rows_come_back() {
    let mut pane = DevicePane::start("flood");
    pane.write(&styled_lines(0..2000));
    let viewer = pane.view();
    pane.wait_for_the_history(&viewer);
    let missed = String::from_utf8(styled_lines(2000..5000)).unwrap();
    repaint_with(&mut pane.host, &viewer, &missed);
    pane.wait_for_the_history(&viewer);
    assert_eq!(viewer.bells.load(Ordering::Acquire), 0);
    pane.leave(viewer);
}

#[test]
fn five_thousand_equal_rows_are_counted() {
    let mut pane = DevicePane::start("equal");
    pane.write("same\r\n".repeat(5000).as_bytes());
    let let_one_go = pane.hold_each_page();
    let viewer = pane.view();
    pane.wait_until_page_is_asked_for(1);
    pane.write("same\r\n".repeat(77).as_bytes());
    pane.let_pages_go();
    drop(let_one_go);
    pane.wait_for_the_history(&viewer);
    assert_eq!(pane.repaints(), 0);
    pane.leave(viewer);
}

#[test]
fn a_resize_in_the_middle_of_the_fetch_starts_it_again() {
    let mut pane = DevicePane::start("resize");
    pane.write(&styled_lines(0..3000));
    let let_one_go = pane.hold_each_page();
    let viewer = pane.view();
    pane.wait_until_page_is_asked_for(1);
    let_one_go.send_timeout((), PATIENCE).unwrap();
    pane.wait_until_page_is_asked_for(2);
    let size = GridSize::new(61, 30);
    viewer.resize_as_the_window_does(size);
    wait_until("the resize reaches the host", || {
        pane.host.terminal.lock().size == size
    });
    pane.let_pages_go();
    drop(let_one_go);
    pane.wait_for_the_history(&viewer);
    assert!(pane.repaints() > 0);
    pane.leave(viewer);
}

#[test]
fn a_resize_while_the_reader_has_scrolled_up_asks_for_nothing_until_the_return() {
    let mut pane = DevicePane::start("reading-resize");
    pane.write(&styled_lines(0..3000));
    let let_one_go = pane.hold_each_page();
    let mut terminal = terminal_of_a_viewer();
    terminal.set_keeps_view_on_resize(true);
    let viewer = Viewer::with_terminal(pane.target(), terminal);
    pane.wait_until_page_is_asked_for(1);
    pane.write(&styled_lines(3000..3100));
    pane.host.wait_until_seen_by(&viewer);
    viewer.terminal.lock().scroll_viewport_up(20);
    let size = GridSize::new(61, 24);
    viewer.resize_as_the_window_does(size);
    wait_until("the resize reaches the host", || {
        pane.host.terminal.lock().size == size
    });
    let read = viewer.screen();
    pane.write(b"\x07");
    wait_until("a bell in live output", || {
        viewer.bells.load(Ordering::Acquire) == 1
    });
    assert_the_screen_stays(&viewer, &read);
    assert_eq!(pane.repaints(), 0);

    viewer.terminal.lock().scroll_viewport_to_bottom();
    wait_until("a repaint for the history", || pane.repaints() == 1);
    pane.let_pages_go();
    drop(let_one_go);
    pane.wait_for_the_history(&viewer);
    assert_eq!(pane.repaints(), 1);
    pane.leave(viewer);
}

#[test]
fn eight_bit_controls_that_were_printed_arrive_as_the_characters_they_are() {
    let mut pane = DevicePane::start("eight-bit");
    pane.write(&styled_lines(0..50));
    pane.write("a\u{85}b \u{9b}2J \u{9d}52;c;aGk=\u{9c}\r\n".as_bytes());
    pane.write("\x1b]8;;https://example.com/\u{85}\x1b\\link\x1b]8;;\x1b\\\r\n".as_bytes());
    pane.write(&styled_lines(50..100));
    let viewer = pane.view();
    pane.wait_for_the_history(&viewer);
    let text = viewer.terminal.lock().scrollback_text().unwrap();
    let printed = "a\u{85}b \u{9b}2J \u{9d}52;c;aGk=\u{9c}\n";
    assert!(text.contains(printed), "{text:?}");
    assert_eq!(viewer.bells.load(Ordering::Acquire), 0);
    assert!(viewer.clipboard_writes.lock().is_empty());
    assert_eq!(pane.repaints(), 0);
    pane.leave(viewer);
}

#[test]
fn a_row_of_many_long_links_keeps_them() {
    let mut pane = DevicePane::start("long-links");
    pane.write(&styled_lines(0..50));
    let uri = "x".repeat(2000);
    let link = |n: usize| format!("\x1b]8;;https://example.com/{n}/{uri}\x1b\\a");
    let row: String = (0..80).map(link).collect();
    pane.write(format!("{row}\x1b]8;;\x1b\\\r\n").as_bytes());
    pane.write(&styled_lines(50..100));
    let viewer = pane.view();
    pane.wait_for_the_history(&viewer);
    assert_eq!(pane.repaints(), 0);
    pane.leave(viewer);
}

#[test]
fn a_clear_in_the_middle_of_the_fetch_starts_it_again() {
    let mut pane = DevicePane::start("clear");
    pane.write(&styled_lines(0..3000));
    let let_one_go = pane.hold_each_page();
    let viewer = pane.view();
    pane.wait_until_page_is_asked_for(1);
    let_one_go.send_timeout((), PATIENCE).unwrap();
    pane.wait_until_page_is_asked_for(2);
    pane.write(b"\x1b[3J");
    pane.write(&styled_lines(7000..7300));
    pane.let_pages_go();
    drop(let_one_go);
    wait_until("a repaint for the history", || pane.repaints() == 1);
    pane.wait_for_the_history(&viewer);
    pane.leave(viewer);
}

#[test]
fn the_history_arrives_behind_the_alternate_screen_and_again_after_it() {
    let mut pane = DevicePane::start("alternate");
    pane.write(&styled_lines(0..3000));
    pane.write(b"\x1b[?1049h\x1b[Han editor");
    let viewer = pane.view();
    pane.wait_for_the_history(&viewer);
    assert!(viewer.screen()[0].starts_with("an editor"));
    assert_eq!(pane.repaints(), 0);

    pane.write(b"\x1b[?1049l");
    pane.write(&styled_lines(3000..3100));
    wait_until("a repaint for the history", || pane.repaints() == 1);
    pane.wait_for_the_history(&viewer);
    assert_eq!(pane.repaints(), 1);
    pane.leave(viewer);
}

#[test]
fn a_link_that_only_the_saved_cursor_knew_is_in_the_history_after_the_alternate_screen() {
    let mut pane = DevicePane::start("saved");
    pane.write(&styled_lines(0..60));
    pane.write(b"\x1b]8;;https://example.com/saved\x1b\\\x1b[?1049h\x1b]8;;\x1b\\");
    let viewer = pane.view();
    pane.wait_for_the_history(&viewer);

    pane.write(b"\x1b[?1049lX\x1b]8;;\x1b\\");
    pane.write("\r\n".repeat(30).as_bytes());
    wait_until("a repaint for the history", || pane.repaints() == 1);
    pane.wait_for_the_history(&viewer);
    pane.leave(viewer);
}

#[test]
fn leaving_the_alternate_screen_before_the_history_is_there_starts_it_again() {
    let mut pane = DevicePane::start("leaving");
    pane.write(&styled_lines(0..3000));
    pane.write(b"\x1b[?1049h\x1b[Han editor");
    let let_one_go = pane.hold_each_page();
    let viewer = pane.view();
    pane.wait_until_page_is_asked_for(1);
    pane.write(b"\x1b[?1049l$ ");
    wait_until("a repaint for the history", || pane.repaints() == 1);
    pane.let_pages_go();
    drop(let_one_go);
    pane.wait_for_the_history(&viewer);
    pane.leave(viewer);
}

#[test]
fn a_program_that_prints_every_100_ms_does_not_keep_the_history_away() {
    let mut pane = DevicePane::start("printing");
    pane.write(&styled_lines(0..1000));
    let viewer = pane.view();
    pane.wait_for_the_history(&viewer);
    repaint_with(&mut pane.host, &viewer, "$ ");

    let (stop, stopped) = crossbeam_channel::bounded::<()>(0);
    let mut program = pane.host.program;
    let printer = std::thread::spawn(move || {
        let pace = Duration::from_millis(100);
        while let Err(RecvTimeoutError::Timeout) = stopped.recv_timeout(pace) {
            program.write(b"tick\r\n");
        }
        program
    });
    wait_until("the history while the program prints", || {
        viewer.history_rows() > 1000
    });
    drop(stop);
    pane.host.program = printer.join().unwrap();
    pane.wait_for_the_history(&viewer);
    pane.leave(viewer);
}

#[test]
fn a_viewer_that_keeps_less_asks_for_no_more_than_it_keeps() {
    let mut pane = DevicePane::start("limit");
    pane.write(&styled_lines(0..5000));
    let mut terminal = Terminal::new(SIZE);
    terminal.set_scrollback_limit_lines(600);
    let viewer = Viewer::with_terminal(pane.target(), terminal);
    wait_until("the history", || viewer.history_rows() >= 600);
    let difference = first_difference(&pane.host.terminal.lock(), &viewer.terminal.lock(), 600);
    assert_eq!(difference, None);
    assert!(viewer.history_rows() < 1000);
    let asked = pane.pages_asked_for();

    let everything = pane.view_after_the_first(viewer);
    pane.wait_for_the_history(&everything);
    let asked_for_everything = pane.pages_asked_for() - asked;
    assert!(
        4 * asked < asked_for_everything,
        "{asked} of {asked_for_everything} pages"
    );
    pane.leave(everything);
}

impl DevicePane {
    fn view_after_the_first(&self, first: Viewer) -> Viewer {
        first.leave();
        self.view()
    }
}

#[test]
fn an_older_host_and_a_client_remote_pane_keep_the_text_way() {
    for is_older in [true, false] {
        let name = if is_older { "older" } else { "address" };
        let mut pane = DevicePane::start(name);
        pane.host
            .host
            .names_styled_history
            .store(!is_older, Ordering::Release);
        pane.write(&styled_lines(0..300));
        let viewer = if is_older {
            pane.view()
        } else {
            pane.host.view()
        };
        wait_for_the_whole_history(&pane.host, &viewer);
        wait_until_the_history_is_merged(&viewer);
        assert_eq!(
            viewer.terminal.lock().scrollback_text(),
            pane.host.terminal.lock().scrollback_text()
        );
        assert_eq!(pane.pages_asked_for(), 0, "{name}");
        pane.leave(viewer);
    }
}

#[test]
fn a_page_is_bounded_in_bytes_and_in_rows() {
    let mut host = HostPane::start();
    host.program.write(&styled_lines(0..3000));
    host.program.write("\r\n".repeat(6000).as_bytes());
    let app = &host.host.app;
    let position = host.terminal.lock().history_position();
    let mut before = HistoryPosition {
        space: WireId(position.space()),
        end: position.live_top() as u64,
    };
    let mut rows_of_pages = Vec::new();
    while let HistoryAnswer::Page(page) = app.get_history(host.pane, before).unwrap() {
        assert!(page.encoded.len() <= MAX_HISTORY_PAGE_BYTES);
        let decoded = decode(&page, before.end).expect("a page is readable");
        assert!(decoded.rows.iter().all(|row| row.cells.len() <= 80));
        rows_of_pages.push(decoded.rows.len());
        before.end = page.first;
    }
    assert_eq!(rows_of_pages[..2], [2048, 2048]);
    assert_eq!(rows_of_pages.iter().sum::<usize>(), position.live_top());
    assert_eq!(before.end, 0);

    for end in [0, u64::MAX] {
        let answer = app
            .get_history(host.pane, HistoryPosition { end, ..before })
            .unwrap();
        assert_eq!(matches!(answer, HistoryAnswer::NothingOlder), end == 0);
    }
    host.program.write(b"\x1bc");
    assert_eq!(
        app.get_history(host.pane, before).unwrap(),
        HistoryAnswer::AnotherSpace
    );
}

#[test]
fn the_scroll_position_and_a_selection_stay_when_the_history_arrives() {
    let mut pane = DevicePane::start("selection");
    pane.write(&styled_lines(0..3000));
    let let_one_go = pane.hold_each_page();
    let viewer = pane.view();
    pane.wait_until_page_is_asked_for(1);
    pane.write(&styled_lines(3000..3100));
    pane.host.wait_until_seen_by(&viewer);
    {
        let mut shown = viewer.terminal.lock();
        shown.set_selection(SelectionPoint::new(1, 60), SelectionPoint::new(9, 64));
        shown.scroll_viewport_up(30);
    }
    let seen = || {
        let shown = viewer.terminal.lock();
        (shown.viewport_offset(), shown.selected_text())
    };
    let (screen, before) = (viewer.screen(), seen());
    assert!(before.1.is_some());
    let rows = viewer.history_rows();
    pane.let_pages_go();
    drop(let_one_go);
    wait_until("the history", || viewer.history_rows() > rows);
    assert_eq!((viewer.screen(), seen()), (screen, before));
    pane.wait_for_the_rows(&viewer);
    pane.leave(viewer);
}

impl DevicePane {
    fn wait_for_the_rows(&self, viewer: &Viewer) {
        wait_until("the rows of the host", || {
            let host = self.host.terminal.lock();
            first_difference(&host, &viewer.terminal.lock(), usize::MAX).is_none()
        });
    }
}

#[test]
fn a_repaint_for_the_history_waits_until_the_reader_is_at_the_bottom_again() {
    let mut pane = DevicePane::start("reading");
    pane.write(&styled_lines(0..1000));
    let let_one_go = pane.hold_each_page();
    let viewer = pane.view();
    pane.wait_until_page_is_asked_for(1);
    pane.write(b"\x1b[3J");
    pane.write(&styled_lines(1000..1100));
    pane.host.wait_until_seen_by(&viewer);
    viewer.terminal.lock().scroll_viewport_up(20);
    let read = viewer.screen();
    pane.let_pages_go();
    drop(let_one_go);
    assert_the_screen_stays(&viewer, &read);
    assert_eq!(pane.repaints(), 0);

    viewer.terminal.lock().scroll_viewport_to_bottom();
    wait_until("a repaint for the history", || pane.repaints() == 1);
    pane.wait_for_the_history(&viewer);
    pane.leave(viewer);
}

#[test]
fn random_output_resizes_clears_and_floods_end_with_the_rows_of_the_host() {
    const ROUNDS: usize = 24;
    let mut dice = Dice(0x5eed_2027_0102);
    let mut pane = DevicePane::start("random");
    pane.write(&styled_lines(0..500));
    let viewer = pane.view();
    for round in 0..ROUNDS {
        match dice.below(5) {
            0 => {
                let held = viewer.terminal.lock();
                let output = dice.output(MORE_THAN_A_VIEWER_MAY_OWE);
                dice.write_in_pieces(&mut pane.host.program, &output);
                drop(held);
            }
            1 => {
                let size = GridSize::new(20 + dice.below(100) as u16, 5 + dice.below(40) as u16);
                viewer.resize_as_the_window_does(size);
                wait_until("the resize reaches the host", || {
                    pane.host.terminal.lock().size == size
                });
            }
            2 => pane.write(b"\x1b[3J"),
            _ => {
                let bytes = dice.below(20_000);
                let output = dice.output(bytes);
                dice.write_in_pieces(&mut pane.host.program, &output);
            }
        }
        pane.write(&styled_lines(round * 100..round * 100 + dice.below(90)));
        if dice.below(4) == 0 {
            pane.host.wait_until_seen_by(&viewer);
        }
    }
    pane.write(b"\x1b[?1049l\x1b[r");
    pane.write(&styled_lines(90_000..90_200));
    pane.wait_for_the_history(&viewer);
    pane.leave(viewer);
}

fn page_of(output: &str) -> StyledRows {
    let mut host = HostPane::start();
    host.program.write(output.as_bytes());
    let position = host.terminal.lock().history_position();
    let before = HistoryPosition {
        space: WireId(position.space()),
        end: position.live_top() as u64,
    };
    match host.host.app.get_history(host.pane, before).unwrap() {
        HistoryAnswer::Page(page) => page,
        answer => panic!("{answer:?}"),
    }
}

#[test]
fn a_page_that_is_not_the_one_asked_for_is_not_taken() {
    let page = page_of(&"line\r\n".repeat(40));
    let end = 17;
    assert!(decode(&page, end).is_some());
    assert!(decode(&page, end + 1).is_none());
    let broken = StyledRows {
        first: page.first,
        encoded: page.encoded[..page.encoded.len() / 2].to_vec(),
    };
    assert!(decode(&broken, end).is_none());
    let past_all_numbers = StyledRows {
        first: u64::MAX,
        ..page
    };
    assert!(decode(&past_all_numbers, end).is_none());
}

#[test]
fn a_page_with_control_characters_is_not_taken() {
    let encoded = |ch: char, uri: &str| {
        let cell = Cell {
            ch,
            fg: Color::Palette(1),
            hyperlink: noa_grid::HyperlinkId::new(0),
            ..Cell::default()
        };
        let row = noa_grid::Row::from_cells(vec![cell], false, false);
        let links = [noa_grid::Hyperlink {
            uri: uri.to_owned(),
            id: None,
        }];
        let encoded = noa_grid::snapshot::encode_tail(&[row], 80, 0, &links, 4096).unwrap();
        StyledRows { first: 0, encoded }
    };
    let uri = "https://example.com";
    assert!(decode(&encoded('a', uri), 1).is_some());
    assert!(decode(&encoded('\u{85}', "https://example.com/\u{85}"), 1).is_some());
    assert!(decode(&encoded('\n', uri), 1).is_none());
    assert!(decode(&encoded('\x1b', uri), 1).is_none());
    assert!(decode(&encoded('a', "https://example.com\x1b\\"), 1).is_none());
}

#[test]
fn steady_output_puts_a_fetch_off_for_five_seconds_at_most() {
    let start = Instant::now();
    let mut calm = AfterCalm::soon_after(start);
    assert_eq!(calm.due_at(), start + Duration::from_millis(500));
    for tenth in 1..=100 {
        let now = start + Duration::from_millis(100) * tenth;
        calm.output_at(now);
        let quiet = now + Duration::from_millis(500);
        assert_eq!(calm.due_at(), quiet.min(start + Duration::from_secs(5)));
    }
}

#[test]
fn repaints_that_bring_no_history_are_asked_for_less_and_less_often() {
    let now = Instant::now();
    let mut repaint = RepaintForHistory::default();
    let mut wait = || {
        repaint.want(now);
        repaint.want(now + PATIENCE);
        let wait = repaint.due_at().unwrap() - now;
        repaint.is_on_its_way();
        wait.as_millis()
    };
    assert_eq!(
        [(); 7].map(|()| wait()),
        [500, 1500, 2500, 4500, 8500, 16500, 30500]
    );
    repaint.history_arrived();
    repaint.want(now);
    assert_eq!(repaint.due_at(), Some(now + Duration::from_millis(500)));
}
