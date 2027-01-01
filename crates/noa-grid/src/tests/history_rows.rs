use crate::cell::{Cell, Hyperlink, HyperlinkId, Row};
use crate::snapshot::{HistoryPage, HistoryRows, ScrollbackSnapshot};
use crate::terminal::HistoryPosition;
use crate::{CopyDirection, CopyModeState, CopyMotion, Screen, SelectionPoint};
use noa_vt::EraseDisplay;

struct Pane {
    terminal: Terminal,
    stream: Stream,
}

impl Pane {
    fn new(cols: u16, rows: u16) -> Self {
        Pane {
            terminal: Terminal::new(GridSize::new(cols, rows)),
            stream: Stream::new(),
        }
    }

    fn with_output(cols: u16, rows: u16, bytes: &[u8]) -> Self {
        let mut pane = Pane::new(cols, rows);
        pane.feed(bytes);
        pane
    }

    fn feed(&mut self, bytes: &[u8]) {
        self.stream.feed(bytes, &mut self.terminal);
    }

    fn resize(&mut self, cols: u16, rows: u16) {
        self.terminal.resize(GridSize::new(cols, rows));
    }

    fn history_len(&self) -> usize {
        self.terminal.primary.scrollback_len()
    }

    fn row_above_live_bottom(&self, distance: usize) -> Row {
        let primary = &self.terminal.primary;
        primary
            .absolute_row(primary.total_rows() - 1 - distance)
            .expect("the row is retained")
    }

    fn history_texts(&self) -> Vec<String> {
        (0..self.history_len())
            .map(|y| text_of(&self.terminal.primary.absolute_row(y).unwrap()))
            .collect()
    }
}

fn text_of(row: &Row) -> String {
    let text: String = row.cells.iter().map(Cell::text).collect();
    text.trim_end().to_owned()
}

struct Viewer {
    pane: Pane,
    host_position: HistoryPosition,
    position: HistoryPosition,
}

impl Viewer {
    fn attach(host: &Pane) -> Self {
        let size = host.terminal.size;
        let mut pane = Pane::new(size.cols, size.rows);
        pane.terminal.set_seed_input(true);
        pane.feed(&host.terminal.synthetic_seed());
        pane.terminal.set_seed_input(false);
        Viewer {
            host_position: host.terminal.history_position(),
            position: pane.terminal.history_position(),
            pane,
        }
    }

    fn insert(&mut self, pages: Vec<ScrollbackSnapshot>) -> Option<usize> {
        self.pane
            .terminal
            .insert_history_before(self.position, pages)
    }
}

fn feed_both(host: &mut Pane, viewer: &mut Viewer, bytes: &[u8]) {
    host.feed(bytes);
    viewer.pane.feed(bytes);
}

enum Fetched {
    Page(usize, ScrollbackSnapshot),
    NothingOlder,
    OtherSpace,
}

fn fetch_page(host: &Pane, space: u64, end: usize, max_bytes: usize) -> Fetched {
    match host.terminal.history_page(space, end, max_bytes) {
        HistoryPage::Rows(rows) => {
            let encoded = rows.encode().expect("a page encodes");
            let page = crate::snapshot::decode(&encoded.bytes).expect("a page decodes");
            assert!(!page.rows.is_empty());
            assert_eq!(encoded.first + page.rows.len(), end, "a page ends at `end`");
            Fetched::Page(encoded.first, page)
        }
        HistoryPage::NothingOlder => Fetched::NothingOlder,
        HistoryPage::OtherSpace => Fetched::OtherSpace,
    }
}

fn fetch_all(
    host: &mut Pane,
    viewer: &mut Viewer,
    page_sizes: &[usize],
    between_pages: impl Fn(usize) -> Vec<u8>,
) -> Vec<ScrollbackSnapshot> {
    let mut pages = Vec::new();
    let mut end = viewer.host_position.live_top();
    loop {
        let max_bytes = page_sizes[pages.len() % page_sizes.len()];
        match fetch_page(host, viewer.host_position.space(), end, max_bytes) {
            Fetched::Page(first, page) => {
                end = first;
                pages.push(page);
                let output = between_pages(pages.len());
                feed_both(host, viewer, &output);
            }
            Fetched::NothingOlder => break,
            Fetched::OtherSpace => panic!("the host kept its rows"),
        }
    }
    pages.reverse();
    pages
}

fn cell_and_link(terminal: &Terminal, cell: &Cell) -> (Cell, Option<Hyperlink>) {
    let link = cell
        .hyperlink
        .map(|id| terminal.hyperlinks[id.get()].clone());
    let plain = Cell {
        hyperlink: None,
        ..*cell
    };
    (plain, link)
}

fn without_moved_wide_pads(mut row: Row) -> Row {
    if !row.ends_with_wide_pad() {
        for cell in &mut row.cells {
            cell.attrs.remove(CellAttrs::WIDE_PAD);
        }
    }
    row
}

fn assert_same_rows(host: &Pane, viewer: &Viewer, context: &str) {
    let host_rows = host.terminal.primary.total_rows();
    let host_next = host.terminal.primary.rows_evicted() + host_rows;
    let count = host_rows.min(viewer.pane.terminal.primary.total_rows());
    for distance in 0..count {
        let mut expected = host.row_above_live_bottom(distance);
        let mut actual = viewer.pane.row_above_live_bottom(distance);
        let was_inserted = host_next - 1 - distance < viewer.host_position.live_top();
        if !was_inserted {
            expected = without_moved_wide_pads(expected);
            actual = without_moved_wide_pads(actual);
        }
        assert_eq!(
            actual.wrapped, expected.wrapped,
            "{context}: wrap, {distance} rows above the bottom"
        );
        assert_eq!(actual.cells.len(), expected.cells.len(), "{context}");
        for (x, (actual, expected)) in actual.cells.iter().zip(&expected.cells).enumerate() {
            assert_eq!(
                cell_and_link(&viewer.pane.terminal, actual),
                cell_and_link(&host.terminal, expected),
                "{context}: column {x}, {distance} rows above the bottom"
            );
        }
    }
}

fn styled_line(n: usize) -> String {
    match n % 9 {
        0 => format!("\x1b[3{}mred {n}\x1b[0m plain\r\n", n % 8),
        1 => format!(
            "\x1b[1;4;38;2;{};2;3;58;2;9;8;7mrgb {n}\x1b[0m\r\n",
            n % 256
        ),
        2 => format!("e\u{301}a\u{302}\u{303} 日本語 {n} 👩\u{200d}💻 界\r\n"),
        3 => format!(
            "\x1b]8;id=i{};https://example.com/{}\x1b\\link {n}\x1b]8;;\x1b\\ tail\r\n",
            n % 5,
            n % 50
        ),
        4 => format!("{n} {}\r\n", "wrapped text over several rows ".repeat(3)),
        5 => "\r\n".to_owned(),
        6 => format!("\x1b[48;5;{}mpainted {n}\x1b[K\x1b[0m\r\n", n % 256),
        7 => format!("{}界界界 {n}\r\n", "x".repeat(n % 23)),
        _ => format!("line {n}\x1b[20Gafter a gap\r\n"),
    }
}

fn styled_lines(range: std::ops::Range<usize>) -> Vec<u8> {
    range.map(styled_line).collect::<String>().into_bytes()
}

const NO_OUTPUT: fn(usize) -> Vec<u8> = |_| Vec::new();

#[test]
fn pages_of_any_size_rebuild_the_hosts_history_cell_by_cell() {
    for page_sizes in [&[1][..], &[700, 5000, 90], &[64 * 1024], &[16 << 20]] {
        let mut host = Pane::with_output(24, 6, &styled_lines(0..900));
        let mut viewer = Viewer::attach(&host);
        let pages = fetch_all(&mut host, &mut viewer, page_sizes, NO_OUTPUT);

        let inserted = viewer.insert(pages);

        assert_eq!(inserted, Some(host.history_len()));
        assert_eq!(viewer.pane.history_len(), host.history_len());
        assert_same_rows(&host, &viewer, "after the insertion");
    }
}

#[test]
fn output_between_the_pages_and_before_the_insertion_stays_below_them() {
    let mut host = Pane::with_output(24, 6, &styled_lines(0..500));
    let mut viewer = Viewer::attach(&host);
    let pages = fetch_all(&mut host, &mut viewer, &[3000, 500], |page| {
        styled_lines(page * 1000..page * 1000 + 13)
    });
    feed_both(&mut host, &mut viewer, &styled_lines(90_000..90_040));

    assert!(viewer.insert(pages).is_some());

    assert_eq!(viewer.pane.history_len(), host.history_len());
    assert_same_rows(&host, &viewer, "after the insertion");
    feed_both(&mut host, &mut viewer, &styled_lines(91_000..91_040));
    assert_same_rows(&host, &viewer, "after more output");
}

#[test]
fn five_thousand_equal_lines_are_counted_not_compared() {
    let mut host = Pane::with_output(20, 5, "same\r\n".repeat(5000).as_bytes());
    let mut viewer = Viewer::attach(&host);
    let pages = fetch_all(&mut host, &mut viewer, &[4096, 333], |_| {
        b"same\r\nsame\r\n".to_vec()
    });
    feed_both(&mut host, &mut viewer, "same\r\n".repeat(700).as_bytes());

    assert!(viewer.insert(pages).is_some());

    assert_eq!(viewer.pane.history_len(), host.history_len());
    assert_same_rows(&host, &viewer, "equal lines");
}

#[test]
fn a_line_that_wraps_from_history_into_the_live_area_stays_one_line() {
    let mut host = Pane::with_output(10, 3, b"top\r\n");
    host.feed("abcdefghij".repeat(5).as_bytes());
    let mut viewer = Viewer::attach(&host);
    let pages = fetch_all(&mut host, &mut viewer, &[200], NO_OUTPUT);
    assert!(viewer.insert(pages).is_some());

    assert!(viewer.pane.row_above_live_bottom(3).wrapped);
    host.resize(50, 3);
    viewer.pane.resize(50, 3);
    assert_same_rows(&host, &viewer, "after a reflow");
}

#[test]
fn blank_rows_are_part_of_a_page() {
    let mut host = Pane::with_output(20, 3, b"first\r\n");
    host.feed("\r\n".repeat(40).as_bytes());
    let end = host.terminal.history_position().live_top();
    let space = host.terminal.history_position().space();

    let empty_tables = 3 * 4;
    let blank_row = 5;
    let two_rows = empty_tables + 2 * blank_row;
    let Fetched::Page(first, page) = fetch_page(&host, space, end, two_rows) else {
        panic!("blank rows make a page");
    };
    assert_eq!((first, page.rows.len()), (end - 2, 2));

    let mut viewer = Viewer::attach(&host);
    let pages = fetch_all(&mut host, &mut viewer, &[50], NO_OUTPUT);
    assert_eq!(viewer.insert(pages), Some(host.history_len()));
    assert_same_rows(&host, &viewer, "blank rows");
}

#[test]
fn pages_of_blank_rows_follow_each_other_without_a_gap_on_any_budget() {
    let host = Pane::with_output(20, 1, "\r\n".repeat(7).as_bytes());
    let position = host.terminal.history_position();
    assert_eq!(position.live_top(), 7);
    for max_bytes in 0..60 {
        let mut end = position.live_top();
        let mut rows = 0;
        while let Fetched::Page(first, page) = fetch_page(&host, position.space(), end, max_bytes) {
            rows += page.rows.len();
            end = first;
        }
        assert_eq!((end, rows), (0, 7), "{max_bytes} bytes");
    }
}

#[test]
fn a_page_never_reaches_into_the_live_area() {
    let host = Pane::with_output(20, 4, b"1\r\n2\r\n3\r\n4\r\n5\r\n6");
    let position = host.terminal.history_position();

    let HistoryPage::Rows(rows) =
        host.terminal
            .history_page(position.space(), position.live_top() + 3, 1 << 20)
    else {
        panic!("there is history");
    };

    let encoded = rows.encode().unwrap();
    assert_eq!(encoded.first, 0);
    let page = crate::snapshot::decode(&encoded.bytes).unwrap();
    let texts: Vec<String> = page.rows.iter().map(text_of).collect();
    assert_eq!(texts, ["1", "2"]);
}

#[test]
fn a_host_without_older_rows_says_so() {
    let mut host = Pane::new(20, 4);
    let start = host.terminal.history_position();
    assert!(matches!(
        fetch_page(&host, start.space(), start.live_top(), 1000),
        Fetched::NothingOlder
    ));

    host.feed(&styled_lines(0..50));
    host.terminal.set_scrollback_limit_lines(8);
    let oldest = host.terminal.primary.rows_evicted();
    assert!(oldest > 2);
    for end in [0, 1, oldest - 1, oldest] {
        assert!(matches!(
            fetch_page(&host, start.space(), end, 1000),
            Fetched::NothingOlder
        ));
    }
    assert!(matches!(
        fetch_page(&host, start.space(), oldest + 1, 0),
        Fetched::Page(first, _) if first == oldest
    ));
}

fn one_line_page(cols: u16) -> ScrollbackSnapshot {
    page_of(
        cols,
        b"\x1b]8;;https://example.com/page\x1b\\older\x1b]8;;\x1b\\\r\n",
    )
}

fn page_of(cols: u16, output: &[u8]) -> ScrollbackSnapshot {
    let bytes = run_size(cols, 1, output)
        .scrollback_snapshot_bytes(1 << 20, 0, None)
        .unwrap();
    crate::snapshot::decode(&bytes).unwrap()
}

type Change = (&'static str, fn(&mut Pane));

const SPACE_CHANGES: [Change; 13] = [
    ("RIS", |pane| pane.feed(b"\x1bc")),
    ("ED 3", |pane| pane.feed(b"\x1b[3J")),
    ("wider", |pane| pane.resize(30, 4)),
    ("narrower", |pane| pane.resize(9, 4)),
    ("taller from the last row", |pane| pane.resize(20, 7)),
    ("clear scrollback", |pane| pane.terminal.clear_scrollback()),
    ("clear screen", |pane| {
        pane.terminal.clear_screen_and_scrollback();
    }),
    ("prepended text", |pane| {
        pane.terminal.prepend_scrollback_text("older\n", false);
    }),
    ("restored record", |pane| {
        pane.terminal.restore_scrollback_snapshot(one_line_page(20));
    }),
    ("restored record over the limit", |pane| {
        pane.terminal.set_scrollback_limit_lines(2);
        pane.feed(b"\x1b[4H\n\n\n");
        let retained = pane.terminal.restore_scrollback_snapshot(one_line_page(20));
        assert_eq!(retained, 0);
    }),
    ("history erased on the screen itself", |pane| {
        pane.terminal
            .primary
            .erase_display(EraseDisplay::Scrollback);
    }),
    ("screen itself made taller", |pane| {
        pane.feed(b"\x1b[4H");
        pane.terminal.primary.resize(20, 7, true);
    }),
    ("another screen", |pane| {
        pane.terminal.primary = Screen::new(20, 4);
    }),
];

const SPACE_KEEPERS: [Change; 9] = [
    ("output and eviction", |pane| {
        pane.terminal.set_scrollback_limit_lines(20);
        let evicted = pane.terminal.primary.rows_evicted();
        pane.feed(&styled_lines(0..200));
        assert!(pane.terminal.primary.rows_evicted() > evicted);
    }),
    ("no history kept", |pane| {
        pane.terminal.set_scrollback_limit_bytes(0);
        pane.feed(&styled_lines(0..20));
    }),
    ("record restored without a history to hold it", |pane| {
        pane.terminal.set_scrollback_limit_bytes(0);
        let retained = pane.terminal.restore_scrollback_snapshot(one_line_page(20));
        assert_eq!(retained, 0);
    }),
    ("fewer rows", |pane| pane.resize(20, 2)),
    ("taller above the last row", |pane| {
        pane.feed(b"\x1b[H");
        pane.resize(20, 7);
    }),
    ("alternate screen", |pane| {
        pane.feed(b"\x1b[?1049h\x1b[3Japp\x1b[?1049l");
    }),
    ("erased screen", |pane| pane.feed(b"\x1b[2J\x1b[Hnew")),
    ("scroll region", |pane| {
        pane.feed(b"\x1b[1;3r\x1b[3;1H\n\n\x1bM\x1b[2T\x1b[r");
    }),
    ("discarded record", |pane| {
        pane.terminal.discard_history_prefix(1);
    }),
];

#[test]
fn every_change_of_the_row_numbers_is_noticed_on_both_halves() {
    for (name, change) in SPACE_CHANGES {
        let mut host = Pane::with_output(20, 4, &styled_lines(0..40));
        let mut viewer = Viewer::attach(&host);
        let before = host.terminal.history_position();

        change(&mut host);
        assert!(
            matches!(
                fetch_page(&host, before.space(), before.live_top(), 1000),
                Fetched::OtherSpace
            ),
            "{name}"
        );
        assert_ne!(host.terminal.history_position().space(), before.space());

        change(&mut viewer.pane);
        let texts = viewer.pane.history_texts();
        let links = viewer.pane.terminal.hyperlinks.len();
        let now = viewer.pane.terminal.history_position();
        let page = one_line_page(viewer.pane.terminal.size.cols);
        assert_eq!(viewer.insert(vec![page]), None, "{name}");
        assert_eq!(viewer.pane.history_texts(), texts, "{name}");
        assert_eq!(viewer.pane.terminal.hyperlinks.len(), links, "{name}");
        assert_eq!(viewer.pane.terminal.history_position(), now, "{name}");
    }
}

#[test]
fn what_keeps_the_row_numbers_keeps_the_space() {
    for (name, change) in SPACE_KEEPERS {
        let mut pane = Pane::with_output(20, 4, &styled_lines(0..40));
        let before = pane.terminal.history_position();
        change(&mut pane);
        let after = pane.terminal.history_position();
        assert_eq!(after.space(), before.space(), "{name}");
        assert!(after.live_top() >= before.live_top(), "{name}");
    }
}

#[test]
fn an_insertion_starts_a_new_space() {
    let host = Pane::with_output(20, 4, b"live");
    let mut viewer = Viewer::attach(&host);
    assert_eq!(viewer.insert(vec![one_line_page(20)]), Some(1));
    assert_eq!(viewer.insert(vec![one_line_page(20)]), None);
    assert_eq!(viewer.pane.history_texts(), ["older"]);
}

#[test]
fn discarding_a_record_keeps_the_numbers_of_the_rows_that_stay() {
    let mut pane = Pane::new(80, 3);
    pane.terminal.set_scrollback_limit_bytes(128 * 1024);
    for n in 0..30_000 {
        pane.feed(format!("{n:0>79}\r\n").as_bytes());
    }
    let last = pane.terminal.history_position().live_top() - 1;
    let before = text_of(&pane.terminal.active_absolute_row(last).unwrap());

    pane.terminal.discard_history_prefix(1);

    assert_eq!(pane.terminal.history_position().live_top() - 1, last);
    let after = text_of(&pane.terminal.active_absolute_row(last).unwrap());
    assert_eq!(after, before);
}

#[test]
fn a_page_of_another_width_is_refused() {
    let host = Pane::with_output(20, 4, b"live");
    let mut viewer = Viewer::attach(&host);
    assert_eq!(viewer.insert(vec![one_line_page(21)]), None);

    let mut too_long = one_line_page(20);
    too_long.rows[0].cells.resize(21, Cell::default());
    assert_eq!(viewer.insert(vec![too_long]), None);
    assert_eq!(viewer.pane.history_len(), 0);
}

fn numbered_lines(range: std::ops::Range<usize>) -> Vec<u8> {
    range
        .map(|n| format!("line {n}\r\n"))
        .collect::<String>()
        .into_bytes()
}

fn top_visible_text(pane: &Pane) -> String {
    text_of(&pane.terminal.active().visible_row(0).unwrap())
}

fn select_line(pane: &mut Pane, text: &str) {
    let y = pane
        .history_texts()
        .iter()
        .position(|row| row == text)
        .expect("the line is in the history");
    let last = text.len() as u16 - 1;
    pane.terminal
        .set_selection(SelectionPoint::new(last, y), SelectionPoint::new(0, y));
}

#[test]
fn selection_scroll_position_and_search_stay_on_their_text() {
    let mut host = Pane::with_output(20, 4, &numbered_lines(0..300));
    let mut viewer = Viewer::attach(&host);
    let pages = fetch_all(&mut host, &mut viewer, &[2000], NO_OUTPUT);
    feed_both(&mut host, &mut viewer, &numbered_lines(300..340));
    let pane = &mut viewer.pane;
    pane.terminal.set_search_query("line 31");
    select_line(pane, "line 320");
    pane.terminal.scroll_viewport_to_bottom();
    pane.terminal.scroll_viewport_up(25);
    let top = top_visible_text(pane);
    let selection = pane.terminal.active().selection.unwrap();

    assert!(viewer.insert(pages).is_some());

    let terminal = &viewer.pane.terminal;
    assert_eq!(top_visible_text(&viewer.pane), top);
    assert_eq!(terminal.selected_text().as_deref(), Some("line 320"));
    let moved = terminal.active().selection.unwrap();
    assert_eq!((moved.anchor.x, moved.focus.x), (7, 0));
    assert!(moved.anchor.y > selection.anchor.y);
    let search = &terminal.active().search;
    assert_eq!(search.query(), "line 31");
    assert_eq!(
        search.matches().len(),
        11,
        "`line 31` and `line 310` to `line 319`"
    );
    for found in search.matches() {
        let row = terminal.active().absolute_row(found.start.y).unwrap();
        assert!(text_of(&row).starts_with("line 31"));
    }
}

fn pane_with_rows_around_a_position() -> (Pane, HistoryPosition) {
    pane_with_output_before_row(0, b"")
}

fn pane_with_output_before_row(row: usize, output: &[u8]) -> (Pane, HistoryPosition) {
    let mut pane = Pane::new(20, 4);
    pane.terminal.set_pixel_metrics(10, 20, 200, 80);
    let lines = [
        "old 0", "old 1", "kept 2", "kept 3", "kept 4", "kept 5", "kept 6", "kept 7",
    ];
    let mut position = pane.terminal.history_position();
    for (y, line) in lines.iter().enumerate() {
        if y > 0 {
            pane.feed(b"\r\n");
        }
        if y == row {
            pane.feed(output);
        }
        pane.feed(line.as_bytes());
        if y == 5 {
            position = pane.terminal.history_position();
        }
    }
    assert_eq!(position.live_top(), 2);
    (pane, position)
}

fn replace_old_rows(pane: &mut Pane, position: HistoryPosition) {
    let page = page_of(20, b"new a\r\nnew b\r\nnew c\r\nnew d\r\nnew e\r\n");
    assert_eq!(
        pane.terminal.insert_history_before(position, vec![page]),
        Some(5)
    );
    assert_eq!(
        pane.history_texts(),
        [
            "new a", "new b", "new c", "new d", "new e", "kept 2", "kept 3"
        ]
    );
}

#[test]
fn a_selection_stays_unless_it_touches_a_replaced_row() {
    let cases = [
        ((0, 2), (5, 2), Some("kept 2")),
        ((5, 3), (0, 2), Some("kept 2\nkept 3")),
        ((0, 3), (5, 6), Some("kept 3\nkept 4\nkept 5\nkept 6")),
        ((0, 0), (4, 0), None),
        ((4, 1), (0, 1), None),
        ((19, 1), (5, 2), None),
        ((5, 7), (0, 1), None),
    ];
    for (anchor, focus, expected) in cases {
        let (mut pane, position) = pane_with_rows_around_a_position();
        pane.terminal.set_selection(
            SelectionPoint::new(anchor.0, anchor.1),
            SelectionPoint::new(focus.0, focus.1),
        );
        assert!(pane.terminal.selected_text().is_some());

        replace_old_rows(&mut pane, position);

        assert_eq!(
            pane.terminal.selected_text().as_deref(),
            expected,
            "{anchor:?} to {focus:?}"
        );
    }
}

#[test]
fn copy_mode_stays_unless_it_touches_a_replaced_row() {
    use CopyDirection::{Down, Up};
    type Case = (usize, &'static [CopyDirection], Option<&'static str>);
    let cases: [Case; 6] = [
        (2, &[], Some("kept 2")),
        (2, &[Down], Some("kept 2\nk")),
        (3, &[Up], Some("kept 2\nk")),
        (1, &[], None),
        (1, &[Down], None),
        (2, &[Up], None),
    ];
    for (start, motions, expected) in cases {
        let context = format!("from row {start} by {motions:?}");
        let (mut pane, position) = pane_with_rows_around_a_position();
        let terminal = &mut pane.terminal;
        terminal.scroll_viewport_to_top();
        let mut copy_mode = CopyModeState::enter(terminal).unwrap();
        copy_mode.apply_motion(terminal, CopyMotion::RowStart, false);
        while copy_mode.cursor().y > start {
            assert!(copy_mode.move_cursor(terminal, Up, false), "{context}");
        }
        assert_eq!(copy_mode.cursor(), SelectionPoint::new(0, start));
        for motion in motions {
            assert!(copy_mode.move_cursor(terminal, *motion, true), "{context}");
        }
        let cursor = copy_mode.cursor();

        replace_old_rows(&mut pane, position);

        let terminal = &mut pane.terminal;
        for _ in 0..2 {
            let selected = expected.filter(|_| !motions.is_empty());
            assert_eq!(terminal.selected_text().as_deref(), selected, "{context}");
            copy_mode.repair_eviction(terminal);
            assert_eq!(copy_mode.has_selection(), selected.is_some(), "{context}");
        }
        if expected.is_some() {
            let moved = SelectionPoint::new(cursor.x, cursor.y + 3);
            assert_eq!(copy_mode.cursor(), moved, "{context}");
        }
    }
}

#[test]
fn an_image_stays_unless_it_is_anchored_in_a_replaced_row() {
    for (row, controls, stays) in [
        (0, "r=1", false),
        (1, "r=1", false),
        (1, "r=3", false),
        (2, "r=1", true),
        (2, "r=3", true),
        (4, "r=2", true),
        (1, "U=1,c=1,r=1", true),
    ] {
        let context = format!("{controls} on row {row}");
        let image = kitty_apc(&format!("a=T,f=24,s=1,v=1,i=1,q=2,C=1,{controls}"), &[0; 3]);
        let (mut pane, position) = pane_with_output_before_row(row, &image);
        let drawn = |pane: &Pane| {
            let images = pane.terminal.primary.visible_kitty_placements();
            images
                .iter()
                .map(|image| (image.grid_y, image.rows, image.src))
                .collect::<Vec<_>>()
        };
        pane.terminal.scroll_viewport_up(2);
        let before = drawn(&pane);

        replace_old_rows(&mut pane, position);

        let images = pane.terminal.primary.kitty_placements.len();
        assert_eq!(images, usize::from(stays), "{context}");
        if stays {
            assert_eq!(drawn(&pane), before, "{context}");
        } else {
            pane.terminal.scroll_viewport_to_top();
            assert!(drawn(&pane).is_empty(), "{context}");
        }
    }
}

#[test]
fn a_scrolled_view_of_rows_that_stay_shows_the_same_rows() {
    for distance in 0..=2 {
        let (mut pane, position) = pane_with_rows_around_a_position();
        pane.terminal.scroll_viewport_up(distance);
        let top = top_visible_text(&pane);
        assert_eq!(top, format!("kept {}", 4 - distance));

        replace_old_rows(&mut pane, position);

        assert_eq!(top_visible_text(&pane), top);
    }
}

#[test]
fn a_prompt_mark_goes_with_its_replaced_row() {
    let mut pane = Pane::with_output(20, 1, b"\x1b]133;A\x1b\\mine\r\n");
    let position = pane.terminal.history_position();

    let inserted = pane
        .terminal
        .insert_history_before(position, vec![one_line_page(20)]);

    assert_eq!(inserted, Some(1));
    assert_eq!(pane.history_texts(), ["older"]);
    assert!(!pane.terminal.scroll_to_prompt(PromptJump::Prev));
}

#[test]
fn prompt_marks_stay_on_their_rows_when_a_restored_record_is_dropped() {
    let mut pane = Pane::with_output(20, 1, b"\x1b]133;A\x1b\\prompt\r\nA\r\nB\r\n");
    pane.terminal.set_scrollback_limit_lines(3);

    let retained = pane.terminal.restore_scrollback_snapshot(one_line_page(20));

    assert_eq!(retained, 0);
    assert!(pane.terminal.scroll_to_prompt(PromptJump::Prev));
    assert_eq!(top_visible_text(&pane), "prompt");
}

#[test]
fn copy_mode_keeps_its_selection() {
    let mut host = Pane::with_output(20, 4, &numbered_lines(0..50));
    let mut viewer = Viewer::attach(&host);
    let pages = fetch_all(&mut host, &mut viewer, &[2000], NO_OUTPUT);
    feed_both(&mut host, &mut viewer, &numbered_lines(50..60));
    viewer.pane.feed(b"\x1b[1;5H");
    let terminal = &mut viewer.pane.terminal;
    let mut copy_mode = CopyModeState::enter(terminal).unwrap();
    copy_mode.move_cursor(terminal, CopyDirection::Left, true);
    copy_mode.move_cursor(terminal, CopyDirection::Left, true);
    let selected = terminal.selected_text();
    assert!(selected.is_some());

    assert!(viewer.insert(pages).is_some());

    let terminal = &mut viewer.pane.terminal;
    assert_eq!(terminal.selected_text(), selected);
    copy_mode.repair_eviction(terminal);
    assert!(copy_mode.has_selection());
    assert_eq!(terminal.selected_text(), selected);
}

#[test]
fn prompt_marks_and_images_move_with_their_rows() {
    let mut host = Pane::with_output(20, 4, &numbered_lines(0..50));
    let mut viewer = Viewer::attach(&host);
    viewer.pane.terminal.set_pixel_metrics(10, 20, 200, 80);
    let pages = fetch_all(&mut host, &mut viewer, &[2000], NO_OUTPUT);
    feed_both(&mut host, &mut viewer, b"\x1b]133;A\x1b\\prompt\r\n");
    feed_both(
        &mut host,
        &mut viewer,
        b"\x1b_Ga=T,f=24,s=1,v=1,i=1,q=2;AAAA\x1b\\",
    );
    feed_both(&mut host, &mut viewer, &numbered_lines(50..60));
    let distance_of_image = |pane: &Pane| {
        let position = pane.terminal.history_position();
        position.live_top() - pane.terminal.primary.kitty_placements[0].anchor_abs_row
    };
    let distance = distance_of_image(&viewer.pane);

    assert!(viewer.insert(pages).is_some());

    assert_eq!(distance_of_image(&viewer.pane), distance);
    assert!(viewer.pane.terminal.scroll_to_prompt(PromptJump::Prev));
    assert_eq!(top_visible_text(&viewer.pane), "prompt");
}

#[test]
fn the_viewers_limit_drops_the_oldest_rows_first() {
    let mut host = Pane::with_output(20, 4, &styled_lines(0..900));
    type Limit = (fn(&mut Terminal), usize, usize);
    let limits: [Limit; 3] = [
        (|t| t.set_scrollback_limit_lines(100), 75, 125),
        (|t| t.set_scrollback_limit_bytes(70_000), 100, 1000),
        (|t| t.set_scrollback_limit_lines(0), 0, 0),
    ];
    for (set_limit, least, most) in limits {
        let mut viewer = Viewer::attach(&host);
        set_limit(&mut viewer.pane.terminal);
        let pages = fetch_all(&mut host, &mut viewer, &[4000], NO_OUTPUT);
        viewer.pane.terminal.set_selection(
            SelectionPoint::new(0, viewer.pane.history_len()),
            SelectionPoint::new(5, viewer.pane.history_len()),
        );
        let selected = viewer.pane.terminal.selected_text();

        let inserted = viewer.insert(pages).expect("the space is the same");

        let kept = viewer.pane.history_len();
        assert!((least..=most).contains(&kept), "{kept} rows kept");
        assert!(kept < host.history_len());
        assert_eq!(inserted, kept);
        assert_eq!(viewer.pane.terminal.selected_text(), selected);
        assert_same_rows(&host, &viewer, "the newest rows");
    }
}

fn full_lines(name: &str, count: usize) -> Vec<u8> {
    (0..count)
        .map(|n| format!("\x1b[38;5;{}m{name}{n:0>79}\r\n", n % 256))
        .collect::<String>()
        .into_bytes()
}

#[test]
fn a_full_history_makes_room_only_among_the_inserted_rows() {
    type Limit = (fn(&mut Terminal), &'static str, usize);
    let most_rows = |bytes: usize| (bytes + bytes / 4) / (80 * 8);
    let limits: [Limit; 4] = [
        (
            |t| t.set_scrollback_limit_bytes(70_000),
            "70,000 bytes",
            most_rows(70_000),
        ),
        (
            |t| t.set_scrollback_limit_bytes(90_000),
            "90,000 bytes",
            most_rows(90_000),
        ),
        (
            |t| t.set_scrollback_limit_bytes(200_000),
            "200,000 bytes",
            most_rows(200_000),
        ),
        (
            |t| t.set_scrollback_limit_lines(110),
            "110 lines",
            110 + 110 / 4,
        ),
    ];
    let host = Pane::with_output(80, 1, &full_lines("H", 20));
    for (set_limit, limit, most) in limits {
        for replaced in [0, 1, 30] {
            for newer in [1, 27, 80, 100, 103, 104, 130, 250] {
                let context = format!("{limit}, {replaced} replaced, {newer} newer");
                let mut viewer = Pane::new(80, 1);
                set_limit(&mut viewer.terminal);
                viewer.feed(&full_lines("R", replaced));
                let position = viewer.terminal.history_position();
                viewer.feed(&full_lines("L", newer));
                let evicted = viewer.terminal.primary.rows_evicted();
                let first_kept = position.live_top().saturating_sub(evicted);
                let kept = viewer.history_texts().split_off(first_kept);
                viewer.terminal.scroll_viewport_to_bottom();
                viewer.terminal.scroll_viewport_up(kept.len());
                viewer.terminal.set_selection(
                    SelectionPoint::new(0, first_kept),
                    SelectionPoint::new(79, first_kept),
                );
                assert_eq!(top_visible_text(&viewer), kept[0], "{context}");
                let Fetched::Page(0, page) =
                    fetch_page(&host, host.terminal.history_position().space(), 20, 1 << 20)
                else {
                    panic!("the host has one page");
                };

                let inserted = viewer
                    .terminal
                    .insert_history_before(position, vec![page])
                    .expect("the space is the same");

                let texts = viewer.history_texts();
                assert!(texts.ends_with(&kept), "{context}");
                if position.live_top() >= evicted {
                    assert_eq!(texts.len(), inserted + kept.len(), "{context}");
                    assert!(inserted == 20 || kept.len() + 20 > 109, "{context}");
                }
                assert_eq!(top_visible_text(&viewer), kept[0], "{context}");
                assert_eq!(
                    viewer.terminal.selected_text().as_ref(),
                    Some(&kept[0]),
                    "{context}"
                );
                assert!(texts.len() <= most.max(kept.len()), "{context}");

                viewer.feed(&full_lines("N", 40));
                let added = (0..40).map(|n| format!("N{n:0>79}"));
                let all: Vec<String> = texts.into_iter().chain(added).collect();
                assert!(all.ends_with(&viewer.history_texts()), "{context}");
            }
        }
    }
}

#[test]
fn a_small_limit_keeps_the_newest_rows_that_fit() {
    let plain = |name: &str, count: usize| -> Vec<u8> {
        (0..count)
            .flat_map(|n| format!("{name}{n:0>79}\r\n").into_bytes())
            .collect()
    };
    let row_bytes = 80 * 8 + 8;
    for limit in [20_000, 65_536, 70_000, 90_000, 200_000] {
        for older in [20, 100, 101, 102, 103, 104, 200, 600] {
            for newer in [0, 1, 10] {
                let context = format!("{limit} bytes, {older} older, {newer} newer");
                let mut host = Pane::with_output(80, 1, &plain("L", older));
                let mut viewer = Viewer::attach(&host);
                viewer.pane.terminal.set_scrollback_limit_bytes(limit);
                let pages = fetch_all(&mut host, &mut viewer, &[1 << 20], NO_OUTPUT);
                feed_both(&mut host, &mut viewer, &plain("N", newer));

                let inserted = viewer.insert(pages).expect("the space is the same");

                let kept = viewer.pane.history_len();
                assert_eq!(kept, inserted + newer, "{context}");
                assert_same_rows(&host, &viewer, &context);
                assert!(
                    inserted == older || kept * row_bytes >= limit / 4 * 3 - 2 * row_bytes,
                    "{kept} rows kept, {context}"
                );
                if limit == 65_536 && newer == 0 {
                    assert_eq!(inserted, older.min(100), "{context}");
                }
                assert!(kept * row_bytes <= limit + newer * row_bytes, "{context}");

                viewer.pane.terminal.trim_memory();

                assert_eq!(viewer.pane.history_len(), kept, "trimmed, {context}");
            }
        }
    }
}

#[test]
fn no_more_rows_are_taken_from_the_pages_than_the_viewer_may_keep() {
    type Limit = (fn(&mut Terminal), std::ops::RangeInclusive<usize>);
    let limits: [Limit; 4] = [
        (|t| t.set_scrollback_limit_lines(100), 100..=100),
        (
            |t| t.set_scrollback_limit_bytes(70_000),
            300..=70_000 / (20 * 8),
        ),
        (|t| t.set_scrollback_limit_lines(0), 0..=0),
        (|t| t.set_scrollback_limit_bytes(0), 0..=0),
    ];
    let mut host = Pane::with_output(20, 1, "\r\n".repeat(3000).as_bytes());
    for (set_limit, expected) in limits {
        let mut viewer = Viewer::attach(&host);
        set_limit(&mut viewer.pane.terminal);
        let pages = fetch_all(&mut host, &mut viewer, &[1 << 20], NO_OUTPUT);

        assert!(viewer.insert(pages).is_some());

        let taken = viewer.pane.terminal.history_position().live_top() - viewer.position.live_top();
        assert!(expected.contains(&taken), "{taken} rows taken");
    }
}

#[test]
fn nothing_goes_in_front_of_rows_the_viewer_dropped() {
    let mut host = Pane::with_output(20, 4, &styled_lines(0..100));
    let mut viewer = Viewer::attach(&host);
    viewer.pane.terminal.set_scrollback_limit_lines(20);
    let pages = fetch_all(&mut host, &mut viewer, &[4000], NO_OUTPUT);
    feed_both(&mut host, &mut viewer, &styled_lines(100..300));
    let texts = viewer.pane.history_texts();

    assert_eq!(viewer.insert(pages), Some(0));

    assert_eq!(viewer.pane.history_texts(), texts);
    assert_same_rows(&host, &viewer, "after the insertion");
}

struct Random(u64);

impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 16) as usize % limit
    }
}

struct Transfer {
    viewer: Viewer,
    pages: Vec<ScrollbackSnapshot>,
    end: usize,
    is_complete: bool,
}

impl Transfer {
    fn start(host: &Pane) -> Self {
        let viewer = Viewer::attach(host);
        Transfer {
            end: viewer.host_position.live_top(),
            viewer,
            pages: Vec::new(),
            is_complete: false,
        }
    }
}

#[derive(Default)]
struct Outcomes {
    inserted: usize,
    refused: usize,
    after_eviction: usize,
}

fn random_output(random: &mut Random, size: GridSize) -> Vec<u8> {
    let n = random.below(1_000_000);
    match random.below(27) {
        0 => b"\x1b[3J".to_vec(),
        1 => b"\x1bc".to_vec(),
        2 => b"\x1b[2J\x1b[H".to_vec(),
        3 => b"\x1b[22J".to_vec(),
        4 => format!(
            "\x1b[{};{}Hplaced {n}",
            1 + random.below(size.rows.into()),
            1 + random.below(size.cols.into())
        )
        .into_bytes(),
        5 => format!("\x1b[1;{}r\x1b[{}H\n\n\x1b[r", size.rows - 1, size.rows - 1).into_bytes(),
        6 => b"\x1bM\x1b[2L\x1b[M".to_vec(),
        7 => format!("\x1b[?1049h{n}\r\n").into_bytes(),
        10..=12 => b"\x1b[?1049l".to_vec(),
        8 => b"\x1b[H".to_vec(),
        9 => format!("\x1b[{}H", size.rows).into_bytes(),
        _ => styled_lines(n..n + 1 + random.below(30)),
    }
}

fn run_random_transfers(seed: u64, outcomes: &mut Outcomes) {
    let mut random = Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    let mut host = Pane::new(20, 6);
    host.terminal.set_scrollback_limit_lines(300);
    let mut transfer = Transfer::start(&host);
    for step in 0..400 {
        let context = format!("seed {seed}, step {step}");
        let viewer = &mut transfer.viewer;
        match random.below(10) {
            0 if random.below(4) == 0 => {
                let (cols, rows) = match random.below(3) {
                    0 => (8 + random.below(30) as u16, host.terminal.size.rows),
                    _ => (host.terminal.size.cols, 2 + random.below(10) as u16),
                };
                host.resize(cols, rows);
                viewer.pane.resize(cols, rows);
            }
            1..=5 => {
                let output = random_output(&mut random, host.terminal.size);
                feed_both(&mut host, viewer, &output);
            }
            _ if !transfer.is_complete => {
                let space = viewer.host_position.space();
                let max_bytes = 1 + random.below(6000);
                match fetch_page(&host, space, transfer.end, max_bytes) {
                    Fetched::Page(first, page) => {
                        transfer.end = first;
                        transfer.pages.insert(0, page);
                    }
                    Fetched::NothingOlder => transfer.is_complete = true,
                    Fetched::OtherSpace => {
                        transfer.pages.clear();
                        transfer.pages.push(one_line_page(host.terminal.size.cols));
                        transfer.is_complete = true;
                    }
                }
            }
            _ => {
                let host_kept_its_numbers =
                    host.terminal.history_position().space() == viewer.host_position.space();
                let pages = std::mem::take(&mut transfer.pages);
                let answer = viewer.insert(pages);
                assert_eq!(answer.is_some(), host_kept_its_numbers, "{context}");
                if answer.is_some() {
                    assert!(viewer.pane.history_len() >= host.history_len(), "{context}");
                    assert_same_rows(&host, viewer, &context);
                    outcomes.inserted += 1;
                    outcomes.after_eviction +=
                        usize::from(host.terminal.primary.rows_evicted() > 0);
                } else {
                    outcomes.refused += 1;
                }
                transfer = Transfer::start(&host);
            }
        }
    }
}

#[test]
fn a_random_insertion_is_refused_or_equals_the_host() {
    let mut outcomes = Outcomes::default();
    for seed in 1..=60 {
        run_random_transfers(seed, &mut outcomes);
    }
    assert!(outcomes.inserted > 200, "{} inserted", outcomes.inserted);
    assert!(outcomes.refused > 200, "{} refused", outcomes.refused);
    assert!(
        outcomes.after_eviction > 50,
        "{} after an eviction",
        outcomes.after_eviction
    );
}

#[test]
fn a_page_of_blank_rows_stops_at_the_row_limit_and_holds_no_cells() {
    let host = Pane::with_output(4000, 1, "\r\n".repeat(5000).as_bytes());
    let position = host.terminal.history_position();
    let HistoryPage::Rows(rows) =
        host.terminal
            .history_page(position.space(), position.live_top(), 1 << 20)
    else {
        panic!("there is history");
    };
    assert_eq!(rows.rows.len(), crate::MAX_HISTORY_PAGE_ROWS);
    assert!(rows.rows.iter().all(|row| row.cells.capacity() == 0));
    let encoded = rows.encode().unwrap();
    assert_eq!(
        encoded.first,
        position.live_top() - crate::MAX_HISTORY_PAGE_ROWS
    );
}

fn lone_row_page(row: &Row, hyperlinks: &[Hyperlink]) -> ScrollbackSnapshot {
    let page = HistoryRows {
        end: 1,
        rows: vec![row.clone()],
        cols: row.cells.len() as u16,
        hyperlinks: hyperlinks.to_vec(),
        max_bytes: 1,
    };
    let encoded = page.encode().unwrap();
    assert!(encoded.bytes.len() <= 64 * 1024);
    let max_body = crate::snapshot::MAX_HISTORY_PAGE_BODY_BYTES as u64;
    let page = crate::snapshot::decode_within(&encoded.bytes, max_body).expect("it is small");
    assert_eq!(page.rows.len(), 1);
    page
}

fn random_colour(random: &mut Random) -> Color {
    let [r, g, b] = [(); 3].map(|()| random.below(256) as u8);
    Color::Rgb(noa_core::Rgb::new(r, g, b))
}

fn a_row_of_links(uri_of: impl FnMut(usize) -> String) -> (Row, Vec<Hyperlink>) {
    let links = (0..80).map(uri_of);
    let links: Vec<_> = links.map(|uri| Hyperlink { uri, id: None }).collect();
    let cell = |link: usize| Cell {
        ch: 'a',
        fg: Color::Palette(1),
        attrs: CellAttrs::WIDE,
        hyperlink: HyperlinkId::new(link),
        ..Cell::default()
    };
    (Row::from_cells((0..80).map(cell).collect(), false, false), links)
}

#[test]
fn a_lone_row_that_fits_a_page_when_it_is_compressed_comes_whole() {
    let tail = "x".repeat(2000);
    for count in [30, 31, 80] {
        let (mut row, links) = a_row_of_links(|n| format!("https://example.com/{n}/{tail}"));
        row.cells.truncate(count);
        let page = lone_row_page(&row, &links);
        assert_eq!(page.rows[0].cells, row.cells);
        assert_eq!(page.hyperlinks, links[..count]);
    }

    let accented = |n: u32| {
        let mut cell = Cell {
            ch: 'e',
            fg: Color::Rgb(noa_core::Rgb::new((n / 256) as u8, n as u8, 7)),
            ..Cell::default()
        };
        cell.set_combining("\u{301}");
        cell
    };
    let row = Row::from_cells((0..2200).map(accented).collect(), false, false);
    assert_eq!(lone_row_page(&row, &[]).rows[0].cells, row.cells);
}

#[test]
fn a_row_too_large_for_any_page_loses_links_then_colours_and_marks_last() {
    let mut random = Random(0x5eed_2027_0101);
    let (row, links) = a_row_of_links(|_| {
        let digit = |()| char::from(b'0' + random.below(75) as u8);
        [(); 3000].map(digit).iter().collect()
    });
    let page = lone_row_page(&row, &links);
    assert_eq!(text_of(&page.rows[0]), "a".repeat(80));
    assert!(page.hyperlinks.is_empty());
    let cells = &page.rows[0].cells;
    assert!(cells.iter().all(|cell| cell.hyperlink.is_none()));
    assert!(cells.iter().all(|cell| cell.fg == Color::Palette(1)));
    assert!(cells.iter().all(|cell| cell.attrs == CellAttrs::WIDE));

    let layout = CellAttrs::WIDE | CellAttrs::WIDE_PAD;
    let painted = |_| {
        let mut cell = Cell {
            ch: 'e',
            fg: random_colour(&mut random),
            bg: random_colour(&mut random),
            underline_color: Some(random_colour(&mut random)),
            attrs: CellAttrs::BOLD | layout,
            ..Cell::default()
        };
        cell.set_combining("\u{301}");
        cell
    };
    let row = Row::from_cells((0..9000).map(painted).collect(), true, false);
    let page = lone_row_page(&row, &[]);
    assert!(page.rows[0].wrapped);
    assert_eq!(text_of(&page.rows[0]), "e\u{301}".repeat(9000));
    let cells = &page.rows[0].cells;
    assert!(cells.iter().all(|cell| cell.fg == Color::Default));
    assert!(cells.iter().all(|cell| cell.attrs == layout));

    let marked = |_| {
        let mark = |()| char::from_u32(0x300 + random.below(0x70) as u32).unwrap();
        let mut cell = Cell {
            ch: 'e',
            ..Cell::default()
        };
        cell.set_combining(&[(); 60].map(mark).iter().collect::<String>());
        cell
    };
    let row = Row::from_cells((0..3000).map(marked).collect(), false, false);
    assert_eq!(text_of(&lone_row_page(&row, &[]).rows[0]), "e".repeat(3000));
}
