use super::*;
use crate::{HistoryAtRepaint, HistoryExtent};

const IN_THE_HISTORY: &str = "https://example.com/in-the-history";

fn fed(text: &str) -> Terminal {
    run_size(20, 3, text.as_bytes())
}

fn feed(terminal: &mut Terminal, text: &str) {
    Stream::new().feed(text.as_bytes(), terminal);
}

fn repaint(viewer: &mut Terminal, host: &Terminal) {
    let seed = host.compact_seed();
    viewer.repaint(&mut Stream::new(), &seed, host.size, HistoryAtRepaint::Kept);
}

fn top_row(terminal: &Terminal) -> String {
    let row = terminal.active().visible_row(0).unwrap();
    let text: String = row.cells.iter().map(|cell| cell.ch).collect();
    text.trim_end().to_string()
}

fn fetch_history(viewer: &mut Terminal, host: &mut Terminal, max_bytes: usize) {
    let (text, truncated) = host.scrollback_text_tail(max_bytes).unwrap();
    let below = viewer.text_below_the_history_gap().unwrap();
    assert!(text.ends_with(&below));
    let extent = if truncated {
        HistoryExtent::NewestPart
    } else {
        HistoryExtent::Whole
    };
    viewer.complete_history(&text, text.len() - below.len(), extent);
    assert!(!viewer.has_history_gap());
}

fn rows_with_colours(terminal: &Terminal) -> Vec<(String, Color)> {
    (0..terminal.primary.total_rows())
        .filter_map(|y| terminal.primary.absolute_row(y))
        .map(|row| {
            let text: String = row.cells.iter().map(|cell| cell.ch).collect();
            (text.trim_end().to_string(), row.cells[0].fg)
        })
        .collect()
}

#[test]
fn a_repaint_keeps_the_history_its_links_and_the_view() {
    let linked = format!("\x1b]8;;{IN_THE_HISTORY}\x1b\\link\x1b]8;;\x1b\\");
    let mut viewer = fed(&format!("{linked}\r\nold 1\r\nold 2\r\nold 3\r\nold 4"));
    viewer.scroll_viewport_up(2);
    assert_eq!(top_row(&viewer), "link");
    let host = fed("\x1b]8;;https://example.com/on-the-screen\x1b\\new 8\r\nnew 9");
    repaint(&mut viewer, &host);

    assert_eq!(top_row(&viewer), "link");
    let link = viewer.primary.absolute_row(0).unwrap().cells[0].hyperlink;
    assert_eq!(viewer.hyperlinks[link.unwrap().get()].uri, IN_THE_HISTORY);
    assert!(viewer.has_history_gap());
    assert_eq!(
        viewer.text_below_the_history_gap().unwrap(),
        "new 8\nnew 9\n"
    );
}

#[test]
fn a_gap_is_filled_between_the_rows_that_are_here() {
    let seen = "\x1b[31mred 1\r\nred 2\r\nred 3\r\nred 4\r\nred 5\r\n";
    let missed = "\x1b[32mgreen 6\r\ngreen 7\r\ngreen 8\r\ngreen 9\r\n";
    let mut host = fed(&format!("older\r\n{seen}"));
    let mut viewer = fed(seen);
    feed(&mut host, missed);
    repaint(&mut viewer, &host);
    fetch_history(&mut viewer, &mut host, usize::MAX);

    assert_eq!(viewer.scrollback_text(), host.scrollback_text());
    let colours = rows_with_colours(&viewer);
    let colour = |text: &str| colours.iter().find(|(row, _)| row == text).unwrap().1;
    assert_eq!(colour("older"), Color::Default);
    assert_eq!(colour("red 3"), Color::Palette(1));
    assert_eq!(colour("green 6"), Color::Default);
    assert_eq!(colour("green 9"), Color::Palette(2));
}

#[test]
fn rows_older_than_what_was_fetched_stay() {
    let lines = |numbers: std::ops::Range<usize>| -> String {
        numbers.map(|n| format!("\x1b[31mline {n}\r\n")).collect()
    };
    for missed in [10, 1000] {
        let mut host = fed(&lines(0..500));
        let mut viewer = fed(&lines(0..500));
        feed(&mut host, &lines(500..500 + missed));
        repaint(&mut viewer, &host);
        fetch_history(&mut viewer, &mut host, 2000);

        let shown = viewer.scrollback_text().unwrap();
        let (newest, _) = host.scrollback_text_tail(2000).unwrap();
        assert!(shown.ends_with(&newest), "{missed}");
        for n in 0..490 {
            let text = format!("line {n}");
            assert_eq!(
                rows_with_colours(&viewer)[n],
                (text, Color::Palette(1)),
                "{missed}"
            );
        }
        if missed == 10 {
            assert_eq!(Some(shown), host.scrollback_text());
        }
    }
}

#[test]
fn history_that_the_host_has_no_more_goes() {
    let mut viewer = fed("old 1\r\nold 2\r\nold 3\r\nold 4\r\nold 5");
    let mut host = fed("$ ");
    repaint(&mut viewer, &host);
    fetch_history(&mut viewer, &mut host, usize::MAX);
    assert_eq!(viewer.scrollback_text(), host.scrollback_text());

    let mut viewer = fed("old 1\r\nold 2\r\nold 3\r\nold 4\r\nold 5");
    let seed = host.compact_seed();
    viewer.repaint(
        &mut Stream::new(),
        &seed,
        host.size,
        HistoryAtRepaint::Cleared,
    );
    assert!(!viewer.has_history_gap());
    assert_eq!(viewer.scrollback_text(), host.scrollback_text());
}

#[test]
fn a_clear_of_the_history_is_counted() {
    let mut terminal = fed("1\r\n2\r\n3\r\n4");
    let before = terminal.history_clears();
    feed(&mut terminal, "\x1b[2J5\r\n6\r\n7");
    assert_eq!(terminal.history_clears(), before);
    feed(&mut terminal, "\x1b[3J");
    assert_eq!(terminal.history_clears(), before + 1);
    feed(&mut terminal, "\x1bc");
    assert_eq!(terminal.history_clears(), before + 2);
}

#[test]
fn a_line_that_is_read_stays_in_view_when_the_window_grows_above_a_gap() {
    let lines = |numbers: std::ops::Range<usize>| -> String {
        numbers.map(|n| format!("line {n}\r\n")).collect()
    };
    for (cols, rows) in [(20, 9), (30, 3), (30, 9), (10, 9)] {
        let mut host = fed(&lines(0..40));
        let mut viewer = fed(&lines(0..40));
        viewer.set_keeps_view_on_resize(true);
        viewer.scroll_viewport_up(2);
        assert_eq!(top_row(&viewer), "line 36");
        feed(&mut host, &lines(40..80));
        repaint(&mut viewer, &host);
        assert_eq!(top_row(&viewer), "line 36");

        let size = GridSize::new(cols, rows);
        viewer.resize(size);
        assert_eq!(top_row(&viewer), "line 36", "{size:?}");
        host.resize(size);
        repaint(&mut viewer, &host);
        assert_eq!(top_row(&viewer), "line 36", "{size:?}");

        viewer.scroll_viewport_to_bottom();
        fetch_history(&mut viewer, &mut host, usize::MAX);
        assert_eq!(viewer.scrollback_text(), host.scrollback_text(), "{size:?}");
    }
}

#[test]
fn rows_that_the_host_took_back_onto_its_screen_are_not_here_twice() {
    for (cols, rows) in [(20, 9), (7, 9), (30, 20), (20, 60)] {
        for missed in ["", "one more\r\n"] {
            let lines: String = (0..40).map(|n| format!("\x1b[31mline {n}\r\n")).collect();
            let mut host = fed(&lines);
            let mut viewer = fed(&lines);
            repaint(&mut viewer, &host);
            let size = GridSize::new(cols, rows);
            viewer.resize(size);
            host.resize(size);
            feed(&mut host, missed);
            repaint(&mut viewer, &host);
            fetch_history(&mut viewer, &mut host, usize::MAX);
            assert_eq!(
                rows_with_colours(&viewer),
                rows_with_colours(&host),
                "{size:?} {missed:?}"
            );
        }
    }
}

struct Dice(u64);

impl Dice {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % limit as u64) as usize
    }
}

#[test]
fn whatever_was_missed_the_history_ends_as_the_one_of_the_host() {
    for run in 1..=300 {
        let mut dice = Dice(0x5eed_2027 * run);
        let max_bytes = [usize::MAX, 400][dice.below(2)];
        let mut host = fed("");
        let mut viewer = fed("");
        let mut line = 0;
        for _ in 0..30 {
            let mut output = String::new();
            for _ in 0..dice.below(12) {
                line += 1;
                let text = [
                    "same",
                    "",
                    "a line that is longer than the screen is wide",
                    "日本語",
                ][dice.below(4)];
                let end = ["\r\n", "\r\n", "\r\n", ""][dice.below(4)];
                output += &format!("\x1b[3{}m{text} {}{end}", line % 8, line % 5);
            }
            feed(&mut host, &output);
            match dice.below(4) {
                0 => repaint(&mut viewer, &host),
                1 => {
                    let size = GridSize::new(6 + dice.below(40) as u16, 2 + dice.below(8) as u16);
                    viewer.resize(size);
                    host.resize(size);
                    repaint(&mut viewer, &host);
                }
                2 => {
                    repaint(&mut viewer, &host);
                    if viewer.text_below_the_history_gap().is_some_and(|below| {
                        host.scrollback_text_tail(max_bytes)
                            .is_some_and(|(text, _)| text.ends_with(&below))
                    }) {
                        fetch_history(&mut viewer, &mut host, max_bytes);
                    }
                }
                _ => {
                    repaint(&mut viewer, &host);
                    feed(&mut host, &output);
                    feed(&mut viewer, &output);
                }
            }
        }
        feed(&mut host, "the end");
        repaint(&mut viewer, &host);
        fetch_history(&mut viewer, &mut host, max_bytes);
        let shown = viewer.scrollback_text().unwrap();
        let whole = host.scrollback_text().unwrap();
        if max_bytes == usize::MAX {
            assert_eq!(shown, whole, "run {run}");
        } else {
            let (newest, _) = host.scrollback_text_tail(max_bytes).unwrap();
            assert!(shown.ends_with(&newest), "run {run}: {shown}");
            let mut left = whole.chars();
            let is_in_order = shown
                .chars()
                .filter(|it| *it != '\n')
                .all(|shown| left.any(|it| it == shown));
            assert!(is_in_order, "run {run}: {shown}\n\n{whole}");
        }
    }
}
