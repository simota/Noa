use crate::cell::{Cell, Hyperlink, Row};
use crate::snapshot::{HistoryPage, ScrollbackSnapshot};
use crate::terminal::HistoryPosition;
use crate::{CopyDirection, CopyModeState, Screen, SelectionPoint};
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
            assert!(rows.first + rows.rows.len() <= host.terminal.history_position().live_top());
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
fn a_page_never_reaches_into_the_live_area() {
    let host = Pane::with_output(20, 4, b"1\r\n2\r\n3\r\n4\r\n5\r\n6");
    let position = host.terminal.history_position();

    let HistoryPage::Rows(rows) =
        host.terminal
            .history_page(position.space(), position.live_top() + 3, 1 << 20)
    else {
        panic!("there is history");
    };

    assert_eq!(rows.first, 0);
    let texts: Vec<String> = rows.rows.iter().map(text_of).collect();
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
    pane.terminal.search_previous();
    let active = pane.terminal.active().search.active_match().unwrap();
    let found = pane.terminal.active().absolute_row(active.start.y).unwrap();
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
    let active = search.active_match().unwrap();
    let still_found = terminal.active().absolute_row(active.start.y).unwrap();
    assert_eq!(text_of(&still_found), text_of(&found));
}

#[test]
fn a_selection_in_replaced_rows_stays_when_the_rows_say_the_same() {
    let output = numbered_lines(0..300);
    let mut host = Pane::with_output(20, 4, &output);
    let mut viewer = Viewer::attach(&host);
    viewer.pane = Pane::with_output(20, 4, &output);
    viewer.pane.terminal.set_scrollback_limit_lines(100);
    viewer.position = viewer.pane.terminal.history_position();
    viewer.pane.terminal.set_scrollback_limit_lines(usize::MAX);
    let pages = fetch_all(&mut host, &mut viewer, &[2000], NO_OUTPUT);
    select_line(&mut viewer.pane, "line 250");
    viewer.pane.terminal.scroll_viewport_up(60);
    let top = top_visible_text(&viewer.pane);

    assert!(viewer.insert(pages).is_some());

    assert_eq!(
        viewer.pane.terminal.selected_text().as_deref(),
        Some("line 250")
    );
    assert_eq!(top_visible_text(&viewer.pane), top);
    assert_same_rows(&host, &viewer, "replaced rows");
}

#[test]
fn a_selection_in_replaced_rows_goes_with_its_text() {
    let mut viewer = Viewer::attach(&Pane::with_output(20, 2, b"live"));
    viewer.pane.feed(b"\r\nmine\r\nlive\r\nlive");
    viewer.position = viewer.pane.terminal.history_position();
    select_line(&mut viewer.pane, "mine");
    let older = one_line_page(20);

    assert_eq!(viewer.insert(vec![older.clone(), older]), Some(2));

    assert_eq!(viewer.pane.history_texts(), ["older", "older"]);
    assert_eq!(viewer.pane.terminal.selected_text(), None);
}

struct Replacement {
    pane: Pane,
    position: HistoryPosition,
}

impl Replacement {
    fn of(cols: u16, history: &[u8]) -> Self {
        let mut pane = Pane::new(cols, 1);
        pane.terminal
            .set_pixel_metrics(10, 20, u32::from(cols) * 10, 20);
        pane.feed(history);
        Replacement {
            position: pane.terminal.history_position(),
            pane,
        }
    }

    fn by(&mut self, output: &[u8]) {
        let page = page_of(self.pane.terminal.size.cols, output);
        let rows = page.rows.len();
        assert_eq!(
            self.pane
                .terminal
                .insert_history_before(self.position, vec![page]),
            Some(rows)
        );
    }
}

#[test]
fn a_selection_depends_only_on_the_text_it_covers() {
    type Case = (&'static str, &'static str, (u16, usize), (u16, usize), bool);
    let cases: [Case; 7] = [
        ("abc old\r\n", "abc new\r\n", (0, 0), (2, 0), true),
        ("old abc\r\n", "new abc\r\n", (4, 0), (7, 0), true),
        ("abc old\r\n", "abc new\r\n", (0, 0), (4, 0), false),
        (
            "old a\r\nb old\r\n",
            "new a\r\nb new\r\n",
            (4, 0),
            (0, 1),
            true,
        ),
        ("samesame\r\n!\r\n", "samesame!\r\n", (0, 0), (0, 1), false),
        ("samesame!\r\n", "samesame\r\n!\r\n", (0, 0), (0, 1), false),
        ("samesame!\r\n", "samesame\r\n!\r\n", (0, 0), (6, 0), true),
    ];
    for (old, new, anchor, focus, stays) in cases {
        let mut replacement = Replacement::of(8, old.as_bytes());
        replacement.pane.terminal.set_selection(
            SelectionPoint::new(anchor.0, anchor.1),
            SelectionPoint::new(focus.0, focus.1),
        );
        let selected = replacement.pane.terminal.selected_text();
        assert!(selected.is_some());

        replacement.by(new.as_bytes());

        let expected = selected.filter(|_| stays);
        assert_eq!(
            replacement.pane.terminal.selected_text(),
            expected,
            "{old:?} replaced by {new:?}, {anchor:?} to {focus:?}"
        );
    }
}

#[test]
fn prompt_marks_and_images_go_with_the_rows_that_are_replaced() {
    let mut replacement = Replacement::of(
        20,
        b"\x1b]133;A\x1b\\\x1b_Ga=T,f=24,s=1,v=1,i=1,q=2,C=1;AAAA\x1b\\mine\r\n",
    );
    assert_eq!(replacement.pane.history_texts(), ["mine"]);
    assert_eq!(replacement.pane.terminal.primary.kitty_placements.len(), 1);

    replacement.by(b"other\r\n");

    let terminal = &mut replacement.pane.terminal;
    assert!(!terminal.scroll_to_prompt(PromptJump::Prev));
    terminal.scroll_viewport_to_top();
    assert!(terminal.primary.visible_kitty_placements().is_empty());
}

#[test]
fn an_image_keeps_the_part_on_rows_that_stay() {
    let mut pane = Pane::new(20, 4);
    pane.terminal.set_pixel_metrics(10, 20, 200, 80);
    let pixels = "AAAA".repeat(60);
    pane.feed(format!("\x1b_Ga=T,f=24,s=1,v=60,i=1,q=2,C=1;{pixels}\x1b\\").as_bytes());
    pane.feed(b"\x1b[4H\n");
    let position = pane.terminal.history_position();
    assert_eq!(position.live_top(), 1);
    let before = pane.terminal.primary.visible_kitty_placements();
    assert_eq!((before[0].grid_y, before[0].rows), (-1, 3));

    let pages = vec![page_of(20, b"other\r\nrows\r\n")];
    assert_eq!(
        pane.terminal.insert_history_before(position, pages),
        Some(2)
    );

    let after = pane.terminal.primary.visible_kitty_placements();
    assert_eq!((after[0].grid_y, after[0].rows), (0, 2));
    assert_eq!(after[0].src, Some([0, 20, 1, 40]));
}

fn pane_with_image_in_history_and_live_area(controls: &str, height: usize) -> Pane {
    let mut pane = Pane::new(20, 4);
    pane.terminal.set_pixel_metrics(10, 20, 200, 80);
    let pixels = vec![0u8; 10 * height * 3];
    pane.feed(&kitty_apc(
        &format!("a=T,f=24,s=10,v={height},i=1,p=1,q=2,C=1{controls}"),
        &pixels,
    ));
    pane.feed(b"\x1b[4H\n");
    assert_eq!(pane.history_len(), 1);
    pane
}

fn replace_history(pane: &mut Pane, output: &[u8]) {
    let position = pane.terminal.history_position();
    let pages = vec![page_of(pane.terminal.size.cols, output)];
    assert!(
        pane.terminal
            .insert_history_before(position, pages)
            .is_some()
    );
}

fn drawn_image(terminal: &Terminal) -> (f64, f64, f64) {
    let image = terminal.primary.visible_kitty_placements().remove(0);
    let [_, src_y, _, src_h] = image.src.unwrap().map(f64::from);
    let [trim_top, trim_bottom] = image.src_trim_y.map(f64::from);
    let top = f64::from(image.grid_y) * 20.0 + f64::from(image.cell_y_off);
    let [_, height] = drawn_size(terminal, 1);
    let src_bottom = src_y + src_h - trim_bottom;
    (top, top + height, src_bottom - (src_y + trim_top))
}

#[test]
fn an_image_cut_at_the_insertion_keeps_every_pixel_below_it() {
    let images = [
        ("", 30),
        (",Y=5", 20),
        (",Y=5", 30),
        (",Y=19", 2),
        (",Y=5,r=2", 30),
        (",Y=5,c=2", 30),
        (",Y=7,c=3,r=3", 30),
    ];
    for (controls, height) in images {
        let mut pane = pane_with_image_in_history_and_live_area(controls, height);
        let (top, bottom, src_height) = drawn_image(&pane.terminal);
        assert!(top < 0.0 && bottom > 0.0, "{controls}");

        replace_history(&mut pane, b"other\r\n");

        let (cut_top, cut_bottom, cut_src_height) = drawn_image(&pane.terminal);
        assert_eq!((cut_top, cut_bottom), (0.0, bottom), "{controls}");
        let expected = src_height * bottom / (bottom - top);
        assert!(
            (cut_src_height - expected).abs() < 0.01,
            "{controls}: {cut_src_height} of {expected} source rows"
        );
    }
}

#[test]
fn images_relative_to_a_cut_image_are_judged_by_their_own_rows() {
    let mut pane = pane_with_image_in_history_and_live_area("", 60);
    for (placement, controls) in [
        (2, "Q=1,H=2,V=0,h=20"),
        (3, "Q=1,H=4,V=1,h=20"),
        (4, "Q=1,H=6,V=2,h=20"),
        (5, "Q=1,H=8,V=0,h=40"),
        (6, "Q=4,H=8,V=-2,h=40"),
    ] {
        pane.feed(format!("\x1b_Ga=p,i=1,p={placement},P=1,{controls},q=2\x1b\\").as_bytes());
    }
    pane.terminal.scroll_viewport_to_top();
    let positions = |pane: &Pane| -> Vec<(u32, i32, i32)> {
        let images = pane.terminal.primary.visible_kitty_placements();
        images
            .iter()
            .map(|image| (image.placement_id, image.grid_x, image.grid_y))
            .collect()
    };
    assert_eq!(
        positions(&pane),
        [
            (1, 0, 0),
            (2, 2, 0),
            (3, 4, 1),
            (4, 6, 2),
            (5, 8, 0),
            (6, 14, 0)
        ]
    );

    replace_history(&mut pane, b"other\r\n");

    assert_eq!(
        positions(&pane),
        [(1, 0, 1), (3, 4, 1), (4, 6, 2), (5, 8, 1), (6, 14, 1)]
    );
}

#[test]
fn a_virtual_image_outlives_the_row_it_was_placed_on() {
    let mut pane = pane_with_image_in_history_and_live_area(",U=1,c=1,r=1", 20);
    pane.feed(b"\x1b[4H\n\n\n");

    replace_history(&mut pane, b"other\r\n");

    assert_eq!(pane.terminal.primary.kitty_placements.len(), 1);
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
fn copy_mode_selects_the_same_text_or_nothing_after_an_insertion() {
    use CopyDirection::{Down, Right};
    type Case<'a> = (&'a str, &'a str, u16, &'a [CopyDirection], bool);
    let cases: [Case; 8] = [
        ("abc\r\n", "axc\r\n", 0, &[Right, Right], false),
        ("abc\r\n", "abc\r\n", 0, &[Right, Right], true),
        ("abc old\r\n", "abc new\r\n", 0, &[Right, Right], true),
        ("old abc\r\n", "new abc\r\n", 4, &[Right, Right], true),
        (
            "a\r\nb\r\na\r\n",
            "a\r\nc\r\na\r\n",
            0,
            &[Down, Down],
            false,
        ),
        ("samesame\r\n!\r\n", "samesame!\r\n", 0, &[Down], false),
        ("samesame!\r\n", "samesame\r\n!\r\n", 0, &[Down], false),
        ("x\r\nend\r\n", "界\r\nend\r\n", 1, &[Down], false),
    ];
    for (old, new, start, motions, stays) in cases {
        let context = format!("{old:?} replaced by {new:?}");
        let mut replacement = Replacement::of(8, old.as_bytes());
        let terminal = &mut replacement.pane.terminal;
        terminal.scroll_viewport_to_top();
        let mut copy_mode = CopyModeState::enter(terminal).unwrap();
        for _ in 0..start {
            assert!(copy_mode.move_cursor(terminal, Right, false), "{context}");
        }
        for motion in motions {
            assert!(copy_mode.move_cursor(terminal, *motion, true), "{context}");
        }
        let selected = terminal.selected_text();
        assert!(selected.is_some(), "{context}");

        replacement.by(new.as_bytes());

        let terminal = &mut replacement.pane.terminal;
        let expected = selected.filter(|_| stays);
        assert_eq!(terminal.selected_text(), expected, "{context}");
        copy_mode.repair_eviction(terminal);
        assert_eq!(terminal.selected_text(), expected, "{context}, redrawn");
        assert_eq!(copy_mode.has_selection(), stays, "{context}");
    }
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
