//! What `scripts/bench/remote-feel.py` asks of a pane, whether it is local or
//! mirrored (`docs/specs/remote-control.md` §9, S3).

use std::time::{SystemTime, UNIX_EPOCH};

use noa_core::CellAttrs;
use noa_grid::{Cell, Row};
use serde_json::{Value, json};

use super::*;
use crate::io_thread::QueueInputResult;

const REST_BETWEEN_KEYS: Duration = Duration::from_millis(20);
const LOOK_FOR_AN_ECHO_EVERY: Duration = Duration::from_micros(50);
const LOOK_FOR_A_CHANGE_EVERY: Duration = Duration::from_micros(500);
const STILL_FOR: Duration = Duration::from_secs(1);
const WAITS_FOR_A_PROMPT: Duration = Duration::from_secs(10);
const CONTROL_C: &[u8] = b"\x03";
const PROMPT: &str = "%";

pub(super) fn follow(
    surface: &Surface,
    (verb, rest): (&str, &str),
    tell: &(impl Fn(Value) + Clone + Send + 'static),
) {
    let queue = |bytes: &[u8]| surface.queue_input(bytes.into()) == QueueInputResult::Queued;
    let terminal = &surface.terminal;
    let typed = |accepted: bool| json!({ "event": "typed", "accepted": accepted });
    tell(match verb {
        "type" => typed(queue(format!("{rest}\r").as_bytes())),
        "paste" => {
            let text: String = serde_json::from_str(rest).expect("a text in JSON");
            let bracketed = terminal.lock().modes.bracketed_paste();
            terminal.lock().scroll_viewport_to_bottom();
            typed(input::encode_paste(&text, bracketed).is_some_and(|bytes| queue(&bytes)))
        }
        "scroll" => {
            match rest.parse().expect("rows, or 0 for the bottom") {
                0 => terminal.lock().scroll_viewport_to_bottom(),
                rows => terminal.lock().scroll_viewport_up(rows),
            }
            json!({ "event": "scrolled", "offset": terminal.lock().viewport_offset() })
        }
        "echo" => {
            let keys = rest.parse().expect("a number of keys");
            json!({ "event": "echoed", "milliseconds": echo_times(terminal, queue, keys) })
        }
        "watch" | "interrupt" => {
            let watch = Watch::start(&terminal.lock());
            let is_queued = verb == "watch" || queue(CONTROL_C);
            assert!(is_queued, "the pane takes no input");
            let (terminal, tell) = (Arc::clone(terminal), tell.clone());
            std::thread::spawn(move || tell(watch.until_still(&terminal)));
            return;
        }
        "text" => {
            let terminal = terminal.lock();
            let text = text_of(&screen_of(&terminal));
            json!({ "event": "text", "text": text, "cursor": cursor_of(&terminal) })
        }
        "cells" => cells_of(&terminal.lock()),
        _ => panic!("no order of a pane: {verb}"),
    });
}

fn echo_times(terminal: &Mutex<Terminal>, queue: impl Fn(&[u8]) -> bool, keys: u32) -> Vec<f64> {
    let place = |terminal: &Terminal| {
        let cursor = &terminal.active().cursor;
        (cursor.x, cursor.y, cursor.pending_wrap)
    };
    let shows = |key: u8, before| {
        let terminal = terminal.lock();
        let now = place(&terminal);
        let (x, y, is_at_the_edge) = now;
        let printed_at = usize::from(x).checked_sub(usize::from(!is_at_the_edge));
        let row = terminal.active().visible_row(y);
        let printed = row.and_then(|row| Some(row.cells[printed_at?].ch));
        now != before && printed == Some(char::from(key))
    };
    let letters = (b'a'..=b'z').cycle().zip(0..keys);
    let time = |(key, _)| {
        std::thread::sleep(REST_BETWEEN_KEYS);
        let before = place(&terminal.lock());
        let pressed = Instant::now();
        assert!(queue(&[key]), "the pane takes no input");
        while !shows(key, before) {
            std::thread::sleep(LOOK_FOR_AN_ECHO_EVERY);
        }
        pressed.elapsed().as_secs_f64() * 1000.0
    };
    letters.map(time).collect()
}

struct Watch {
    since: SystemTime,
    changed: SystemTime,
    shown: Vec<Vec<Cell>>,
}

impl Watch {
    fn start(terminal: &Terminal) -> Self {
        let now = SystemTime::now();
        Self {
            since: now,
            changed: now,
            shown: screen_of(terminal),
        }
    }

    fn until_still(mut self, terminal: &Mutex<Terminal>) -> Value {
        let started = Instant::now();
        let mut is_at_a_prompt = false;
        while !is_at_a_prompt && started.elapsed() < WAITS_FOR_A_PROMPT {
            std::thread::sleep(LOOK_FOR_A_CHANGE_EVERY);
            is_at_a_prompt = self.is_still(&terminal.lock(), SystemTime::now());
        }
        json!({
            "event": "stopped",
            "since": seconds(self.since),
            "changed": seconds(self.changed),
            "isAtAPrompt": is_at_a_prompt,
            "text": text_of(&self.shown),
        })
    }

    fn is_still(&mut self, terminal: &Terminal, now: SystemTime) -> bool {
        let shown = screen_of(terminal);
        if shown != self.shown {
            (self.shown, self.changed) = (shown, now);
        }
        let line = &self.shown[usize::from(terminal.active().cursor.y)];
        let line: String = line.iter().map(|cell| cell.ch).collect();
        let unchanged_for = now.duration_since(self.changed).unwrap_or_default();
        line.trim_end() == PROMPT && unchanged_for >= STILL_FOR
    }
}

fn screen_of(terminal: &Terminal) -> Vec<Vec<Cell>> {
    let rows = terminal.active().visible_rows().into_iter();
    rows.map(|row| row.cells).collect()
}

fn cursor_of(terminal: &Terminal) -> [u16; 2] {
    let cursor = &terminal.active().cursor;
    [cursor.x, cursor.y]
}

fn text_of(screen: &[Vec<Cell>]) -> String {
    let text = |row: &Vec<Cell>| row.iter().flat_map(Cell::text_chars).collect();
    let lines: Vec<String> = screen.iter().map(text).collect();
    lines.join("\n")
}

fn seconds(time: SystemTime) -> f64 {
    let time = time.duration_since(UNIX_EPOCH);
    time.expect("the time is after 1970").as_secs_f64()
}

fn cells_of(terminal: &Terminal) -> Value {
    let screen = terminal.active();
    let rows = (0..screen.total_rows()).filter_map(|y| screen.absolute_row(y));
    json!({
        "event": "cells",
        "size": [terminal.size.cols, terminal.size.rows],
        "cursor": cursor_of(terminal),
        "rows": rows.map(|row| runs_of(terminal, &row)).collect::<Vec<_>>(),
    })
}

fn runs_of(terminal: &Terminal, row: &Row) -> Value {
    let runs = row.cells.chunk_by(|cell, next| look(cell) == look(next));
    let runs = runs.map(|run| {
        let text: String = run.iter().flat_map(Cell::text_chars).collect();
        json!([run.len(), text, describe(terminal, &run[0])])
    });
    json!({
        "wrapped": row.wrapped,
        "endsWithWidePad": row.ends_with_wide_pad(),
        "runs": runs.collect::<Vec<_>>(),
    })
}

fn look(cell: &Cell) -> Cell {
    Cell {
        ch: ' ',
        grapheme: None,
        attrs: cell.attrs - CellAttrs::WIDE_PAD,
        ..*cell
    }
}

fn describe(terminal: &Terminal, cell: &Cell) -> String {
    let look = look(cell);
    if look == Cell::default() {
        return String::new();
    }
    let link = look.hyperlink.map(|id| &terminal.hyperlinks[id.get()]);
    format!(
        "fg {:?} bg {:?} underline {:?} {:?} link {link:?}",
        look.fg, look.bg, look.underline_color, look.attrs,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cells_after(output: &[u8]) -> Value {
        let mut terminal = Terminal::new(GridSize::new(10, 2));
        noa_vt::Stream::new().feed(output, &mut terminal);
        cells_of(&terminal)
    }

    #[test]
    fn the_cells_tell_text_attributes_links_and_history_apart() {
        let plain = cells_after(b"one\r\ntwo\r\nthree");
        assert_eq!(plain["rows"].as_array().unwrap().len(), 3);
        assert_eq!(plain["rows"][0]["runs"], json!([[10, "one       ", ""]]));
        assert_eq!(plain["cursor"], json!([5, 1]));
        for other in [
            &b"one\r\ntwo\r\nthreE"[..],
            b"\x1b[1mone\x1b[0m\r\ntwo\r\nthree",
            b"one\r\n\x1b[32mtwo\x1b[0m\r\nthree",
            b"one\r\n\x1b]8;;https://example.com/\x1b\\two\x1b]8;;\x1b\\\r\nthree",
            b"two\r\nthree",
        ] {
            assert_ne!(cells_after(other), plain, "{}", other.escape_ascii());
        }
    }

    #[test]
    fn the_filler_before_a_wrapped_wide_character_is_not_a_space() {
        let filled = cells_after("123456789界".as_bytes());
        let spaced = cells_after("123456789 界".as_bytes());
        assert_eq!(filled["rows"][0]["runs"], spaced["rows"][0]["runs"]);
        assert_eq!(filled["rows"][1], spaced["rows"][1]);
        assert_eq!(filled["rows"][0]["endsWithWidePad"], true);
        assert_eq!(spaced["rows"][0]["endsWithWidePad"], false);
    }

    #[test]
    fn a_combining_character_belongs_to_its_cell() {
        let cells = cells_after("e\u{301}日".as_bytes());
        let runs = cells["rows"][0]["runs"].as_array().unwrap();
        assert_eq!(runs[0], json!([1, "e\u{301}", ""]));
        assert_eq!([&runs[1][0], &runs[1][1]], [&json!(1), &json!("日")]);
    }

    #[test]
    fn every_key_is_timed_until_it_is_shown_also_at_the_edge_of_the_screen() {
        let terminal = Mutex::new(Terminal::new(GridSize::new(10, 2)));
        let echoes = |bytes: &[u8]| {
            noa_vt::Stream::new().feed(bytes, &mut *terminal.lock());
            true
        };
        assert_eq!(echo_times(&terminal, echoes, 25).len(), 25);
        let text = terminal.lock().scrollback_text().unwrap();
        assert!(text.ends_with("uvwxy"), "{text:?}");
    }

    #[test]
    fn a_screen_is_still_when_it_has_kept_its_prompt_for_a_while() {
        let mut terminal = Terminal::new(GridSize::new(10, 2));
        let mut watch = Watch::start(&terminal);
        let mut is_still_after = |output: &[u8], milliseconds| {
            noa_vt::Stream::new().feed(output, &mut terminal);
            let now = watch.since + Duration::from_millis(milliseconds);
            (watch.is_still(&terminal, now), watch.changed == now)
        };
        assert_eq!(is_still_after(b"flood", 10), (false, true));
        assert_eq!(is_still_after(b"", 5000), (false, false));
        assert_eq!(is_still_after(b"\r\n% ", 5010), (false, true));
        assert_eq!(is_still_after(b"", 6009), (false, false));
        assert_eq!(is_still_after(b"", 6010), (true, false));
    }
}
