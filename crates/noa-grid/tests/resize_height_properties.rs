//! Height-only growth is a change of the history/live boundary, not a text
//! transformation. The oracle below is an intentionally plain Vec<Row> model.
//! Other operations generate reachable states; this does not independently
//! verify the semantics of the parser, printing, shrinking, or limit setters.
//!
//! Full campaign:
//! NOA_HEIGHT_SEEDS=20000 NOA_HEIGHT_STEPS=400 cargo test --release -p noa-grid \
//!   --test resize_height_properties generated_height_growth -- --nocapture
//! A failure writes both the original and a 1-minimal operation trace. Replay:
//! NOA_HEIGHT_REPLAY=target/height-resize-failures/SEED-minimal.txt cargo test \
//!   -p noa-grid --test resize_height_properties generated_height_growth -- --nocapture

use std::collections::VecDeque;
use std::path::Path;

use noa_core::{CellAttrs, GridSize};
use noa_grid::cursor::SavedCursor;
use noa_grid::search::SearchSnapshot;
use noa_grid::{
    Cursor, Row, Screen, SearchMatch, SearchState, Selection, SelectionPoint, Terminal,
};
use noa_vt::Stream;

#[derive(Debug)]
struct Failure {
    property: &'static str,
    detail: String,
    step: usize,
}

type Checked = Result<(), Failure>;

/// Full-row reference copy, deliberately without the production occupancy
/// watermark optimization. A selection left outside storage by an earlier
/// shrink can start selecting new blank rows on growth; preserving its old
/// text unconditionally would invent a contract the API does not promise.
fn selected_text(rows: &[Row], selection: Option<Selection>) -> Option<String> {
    let selection = selection?;
    let (start, end) =
        if (selection.anchor.y, selection.anchor.x) <= (selection.focus.y, selection.focus.x) {
            (selection.anchor, selection.focus)
        } else {
            (selection.focus, selection.anchor)
        };
    let mut text = String::new();
    let mut wrapped = false;
    for (y, row) in rows
        .iter()
        .enumerate()
        .take(end.y.saturating_add(1))
        .skip(start.y)
    {
        let last = row.cells.len().checked_sub(1)?;
        let left = if y == start.y {
            usize::from(start.x).min(last)
        } else {
            0
        };
        let right = if y == end.y {
            usize::from(end.x).min(last)
        } else {
            last
        };
        if y > start.y && !wrapped {
            text.push('\n');
        }
        let mut line = String::new();
        for (x, cell) in row.cells.iter().enumerate().take(right + 1).skip(left) {
            if cell.attrs.contains(CellAttrs::WIDE_SPACER)
                || (x == last && row.wrapped && cell.attrs.contains(CellAttrs::WIDE_PAD))
            {
                continue;
            }
            line.push(cell.ch);
            line.push_str(cell.combining());
        }
        text.push_str(if right == last && !row.wrapped {
            line.trim_end_matches(' ')
        } else {
            &line
        });
        wrapped = row.wrapped;
    }
    (!text.is_empty()).then_some(text)
}

fn check(condition: bool, property: &'static str, detail: impl FnOnce() -> String) -> Checked {
    if condition {
        Ok(())
    } else {
        Err(Failure {
            property,
            detail: detail(),
            step: 0,
        })
    }
}

/// A full materialized copy deliberately shares neither the paged history
/// representation nor its suffix-removal implementation.
struct GrowthModel {
    combined: Vec<Row>,
    history: usize,
    cursor: Cursor,
    saved: Option<SavedCursor>,
    selection: Option<Selection>,
    text: Option<String>,
    search: SearchState,
    evicted: usize,
    viewport: usize,
    locked: bool,
}

impl GrowthModel {
    fn new(screen: &Screen, new_rows: u16) -> Self {
        assert!(new_rows > screen.rows);
        let old_history = screen.scrollback_len();
        let mut combined: Vec<_> = (0..screen.total_rows())
            .map(|y| screen.absolute_row(y).expect("retained row exists"))
            .collect();
        let growth = usize::from(new_rows - screen.rows);
        let pull = if screen.cursor.y + 1 == screen.rows {
            growth.min(old_history)
        } else {
            0
        };
        let history = old_history - pull;
        combined.extend((0..growth - pull).map(|_| Row::new(screen.cols)));
        let mut cursor = screen.cursor;
        cursor.y += pull as u16;
        let saved = screen.saved_cursor.map(|mut saved| {
            saved.y += pull as u16;
            saved
        });
        let text = selected_text(&combined, screen.selection);
        Self {
            combined,
            history,
            cursor,
            saved,
            selection: screen.selection,
            text,
            search: screen.search.clone(),
            evicted: screen.rows_evicted(),
            viewport: screen.viewport_offset().min(history),
            locked: screen.viewport_locked(),
        }
    }

    fn compare(&self, screen: &Screen) -> Checked {
        check(
            screen.scrollback_len() == self.history,
            "history_boundary",
            || {
                format!(
                    "expected {}, actual {}",
                    self.history,
                    screen.scrollback_len()
                )
            },
        )?;
        check(
            screen.total_rows() == self.combined.len(),
            "row_count",
            || {
                format!(
                    "expected {}, actual {}",
                    self.combined.len(),
                    screen.total_rows()
                )
            },
        )?;
        for (y, expected) in self.combined.iter().enumerate() {
            let actual = screen.absolute_row(y).expect("row count checked");
            check(actual.cells == expected.cells, "row_cells", || {
                format!(
                    "row {y}: expected {:?}, actual {:?}",
                    expected.cells, actual.cells
                )
            })?;
            check(actual.wrapped == expected.wrapped, "soft_wrap", || {
                format!("row {y}")
            })?;
        }
        // Debug includes all pen/charset fields, not only the coordinates.
        check(
            format!("{:?}", screen.cursor) == format!("{:?}", self.cursor),
            "cursor",
            || format!("expected {:?}, actual {:?}", self.cursor, screen.cursor),
        )?;
        check(
            format!("{:?}", screen.saved_cursor) == format!("{:?}", self.saved),
            "saved_cursor",
            || {
                format!(
                    "expected {:?}, actual {:?}",
                    self.saved, screen.saved_cursor
                )
            },
        )?;
        check(
            screen.selection == self.selection,
            "selection_coordinates",
            String::new,
        )?;
        check(screen.selected_text() == self.text, "selected_text", || {
            format!(
                "expected {:?}, actual {:?}",
                self.text,
                screen.selected_text()
            )
        })?;
        check(
            screen.search == self.search,
            "installed_search",
            String::new,
        )?;
        check(
            screen.rows_evicted() == self.evicted,
            "eviction_counter",
            String::new,
        )?;
        check(
            screen.viewport_offset() == self.viewport,
            "viewport",
            String::new,
        )?;
        check(
            screen.viewport_locked() == self.locked,
            "viewport_lock",
            String::new,
        )?;
        check(
            screen.region.top == 0 && screen.region.bottom + 1 == screen.rows,
            "scroll_region_reset",
            String::new,
        )?;
        check(
            screen.horizontal_margins.is_none(),
            "horizontal_margin_reset",
            String::new,
        )
    }
}

#[derive(Default, Debug)]
struct Coverage {
    operations: [u64; 24],
    growths: u64,
    with_history: u64,
    exhaust_history: u64,
    above_bottom: u64,
    soft_wrapped: u64,
    wide_pad: u64,
    saved_cursor: u64,
    selected: u64,
    searched: u64,
    pinned: u64,
    after_feed: u64,
    after_trim: u64,
}

fn grow(terminal: &mut Terminal, rows: u16, coverage: &mut Coverage) -> Checked {
    let screen = &terminal.primary;
    coverage.growths += 1;
    if screen.cursor.y + 1 == screen.rows && screen.scrollback_len() > 0 {
        coverage.with_history += 1;
        coverage.exhaust_history +=
            u64::from(usize::from(rows - screen.rows) >= screen.scrollback_len());
    } else if screen.cursor.y + 1 != screen.rows {
        coverage.above_bottom += 1;
    }
    let primary = GrowthModel::new(screen, rows);
    coverage.soft_wrapped += u64::from(primary.combined.iter().any(|row| row.wrapped));
    coverage.wide_pad += u64::from(primary.combined.iter().any(Row::ends_with_wide_pad));
    coverage.saved_cursor += u64::from(primary.saved.is_some());
    coverage.selected += u64::from(primary.selection.is_some());
    coverage.searched += u64::from(!primary.search.query().is_empty());
    let alternate = terminal
        .alt
        .as_ref()
        .map(|screen| GrowthModel::new(screen, rows));
    terminal.resize(GridSize::new(terminal.primary.cols, rows));
    primary.compare(&terminal.primary)?;
    if let (Some(model), Some(screen)) = (alternate, &terminal.alt) {
        model.compare(screen)?;
    }
    Ok(())
}

#[test]
fn growth_keeps_wide_wrap_filler() {
    let mut terminal = Terminal::new(GridSize::new(4, 2));
    Stream::new().feed("abc界Z\r\n2".as_bytes(), &mut terminal);
    assert!(
        terminal
            .primary
            .absolute_row(0)
            .unwrap()
            .ends_with_wide_pad()
    );
    terminal.select_all();
    terminal.set_search_query("abc界");
    grow(&mut terminal, 3, &mut Coverage::default()).unwrap();
}

#[test]
fn growth_keeps_cursor_on_wide_spacer() {
    let mut terminal = Terminal::new(GridSize::new(4, 2));
    Stream::new().feed("A\r\nB\r\n界x\x1b[2;2H\x1b7".as_bytes(), &mut terminal);
    assert!(
        terminal.primary.grid[1].cells[1]
            .attrs
            .contains(CellAttrs::WIDE_SPACER)
    );
    grow(&mut terminal, 3, &mut Coverage::default()).unwrap();
}

#[test]
fn growth_copies_a_selection_that_previously_extended_beyond_storage() {
    // Reduced counterexample to the first (incorrect) oracle premise:
    // newly added blank rows can enter a selection left outside storage.
    run(
        &Case {
            cols: 15,
            rows: 2,
            ops: vec![
                Op(4, 24799, 40253),
                Op(10, 36407, 8417),
                Op(4, 43938, 6840),
                Op(4, 62045, 49020),
            ],
        },
        &mut Coverage::default(),
    )
    .unwrap();
}

#[test]
fn bounded_height_growth_matches_vector_model() {
    // Exhaustive only over this finite pattern family, not all possible rows:
    // 4 widths × 4 heights × 9 exact history lengths × 4 growths × 3 text
    // patterns × 2 cursor setups = 3,456 cases. On height 1 both cursor
    // setups share a row but differ in the pending-wrap latch.
    let mut cases = 0;
    let mut coverage = Coverage::default();
    for cols in 1..=4 {
        for rows in 1..=4 {
            for history in 0..=8usize {
                for growth in 1..=4 {
                    for pattern in 0..3 {
                        for bottom in [false, true] {
                            let mut terminal = Terminal::new(GridSize::new(cols, rows));
                            let mut stream = Stream::new();
                            let line = match pattern {
                                0 => "a".repeat(usize::from(cols)),
                                1 => format!(
                                    "\x1b[31;44m{}{}\x1b[0m",
                                    "界".repeat(usize::from(cols / 2)),
                                    if cols % 2 == 1 { "a" } else { "" }
                                ),
                                _ => "e\u{301}".repeat(usize::from(cols)),
                            };
                            for _ in 0..history + usize::from(rows) - 1 {
                                stream.feed(line.as_bytes(), &mut terminal);
                                stream.feed(b"\r\n", &mut terminal);
                            }
                            stream.feed(line.as_bytes(), &mut terminal);
                            assert_eq!(terminal.scrollback_len(), history);
                            stream.feed(b"\x1b7", &mut terminal);
                            if !bottom {
                                stream.feed(b"\x1b[1;1H", &mut terminal);
                            }
                            terminal.select_all();
                            terminal.set_search_query("a");
                            terminal.scroll_viewport_up(history / 2);
                            let pinned = terminal.primary.search_snapshot();
                            let matches = pinned.find_matches("a", || false);
                            grow(&mut terminal, rows + growth, &mut coverage).unwrap_or_else(|failure| {
                                panic!("cols={cols}, rows={rows}, history={history}, growth={growth}, pattern={pattern}, bottom={bottom}: {failure:?}");
                            });
                            assert_eq!(pinned.find_matches("a", || false), matches);
                            cases += 1;
                        }
                    }
                }
            }
        }
    }
    assert_eq!(cases, 3456);
    println!("bounded_cases={cases}; {coverage:?}");
}

// Every operation has a compact textual spelling (kind a b), so even a shrunk
// trace is directly replayable without copying Rust or adding a dependency.
// 0..3 print, 4/20 resize, 5 bottom, 6 move, 7 save, 8 bytes, 9 lines,
// 10 select, 11 search, 12 pin snapshots, 13 viewport, 14 settle packing,
// 15 pen, 16 restore, 17 autowrap, 18 clear history, 19 margins,
// 21 alternate screen, 22 viewport lock, 23 erase row.
#[derive(Clone, Copy, Debug)]
struct Op(u8, u16, u16);

#[derive(Clone, Debug)]
struct Case {
    cols: u16,
    rows: u16,
    ops: Vec<Op>,
}

impl Case {
    fn encode(&self) -> String {
        let mut text = format!("{} {}\n", self.cols, self.rows);
        for Op(kind, a, b) in &self.ops {
            text.push_str(&format!("{kind} {a} {b}\n"));
        }
        text
    }

    fn read(path: &Path) -> Self {
        let text = std::fs::read_to_string(path).expect("read replay trace");
        let mut numbers = text
            .split_whitespace()
            .map(|s| s.parse::<u16>().expect("trace integer"));
        let cols = numbers.next().expect("trace columns");
        let rows = numbers.next().expect("trace rows");
        assert!(cols > 0 && rows > 0);
        let mut ops = Vec::new();
        while let Some(kind) = numbers.next() {
            assert!(kind < 24);
            ops.push(Op(
                kind as u8,
                numbers.next().expect("operand a"),
                numbers.next().expect("operand b"),
            ));
        }
        Self { cols, rows, ops }
    }
}

fn next(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

fn generated(seed: u64, steps: usize) -> Case {
    let mut state = seed;
    let cols = 1 + (next(&mut state) % 32) as u16;
    let rows = 1 + (next(&mut state) % 8) as u16;
    let ops = (0..steps)
        .map(|_| {
            Op(
                (next(&mut state) % 24) as u8,
                next(&mut state) as u16,
                next(&mut state) as u16,
            )
        })
        .collect();
    Case { cols, rows, ops }
}

const QUERIES: [&str; 7] = ["a", "界", "needle", " ", "ab", "e\u{301}", "absent!"];

struct Pinned {
    snapshot: SearchSnapshot,
    query: &'static str,
    expected: Vec<SearchMatch>,
    text: Option<(noa_grid::SelectionSnapshot, Option<String>)>,
}

impl Pinned {
    fn check_search(&self) -> Checked {
        check(
            self.snapshot.find_matches(self.query, || false).as_ref() == Some(&self.expected),
            "immutable_search_snapshot",
            || self.query.into(),
        )
    }

    fn finish(self) -> Checked {
        self.check_search()?;
        if let Some((snapshot, expected)) = self.text {
            check(
                snapshot.into_text() == expected,
                "immutable_selection_snapshot",
                String::new,
            )?;
        }
        Ok(())
    }
}

fn run(case: &Case, coverage: &mut Coverage) -> Checked {
    let mut terminal = Terminal::new(GridSize::new(case.cols, case.rows));
    terminal.set_scrollback_limit_lines(128);
    let mut stream = Stream::new();
    let mut snapshots = VecDeque::<Pinned>::new();
    let mut trimmed = false;
    for (step, &Op(kind, a, b)) in case.ops.iter().enumerate() {
        coverage.operations[usize::from(kind)] += 1;
        let result = (|| -> Checked {
            match kind {
                0..=3 => {
                    let fragments = [
                        "a",
                        "needle",
                        "界",
                        "e\u{301}",
                        "abc界Z",
                        "\x1b[31mred\x1b[0m",
                        "\x1b]8;;https://example.test\x1b\\link\x1b]8;;\x1b\\",
                        " ",
                    ];
                    let text =
                        fragments[usize::from(a) % fragments.len()].repeat(1 + usize::from(b % 6));
                    stream.feed(text.as_bytes(), &mut terminal);
                    if kind != 3 {
                        stream.feed(b"\r\n", &mut terminal);
                    }
                    trimmed = false;
                }
                4 | 20 => {
                    let rows = 1 + a % 16;
                    if rows > terminal.primary.rows {
                        coverage.pinned += u64::from(!snapshots.is_empty());
                        coverage.after_trim += u64::from(trimmed);
                        coverage.after_feed += u64::from(!trimmed);
                        grow(&mut terminal, rows, coverage)?;
                        for snapshot in &snapshots {
                            snapshot.check_search()?;
                        }
                    } else {
                        terminal.resize(GridSize::new(case.cols, rows));
                    }
                }
                5 => stream.feed(
                    format!("\x1b[{};{}H", terminal.active().rows, 1 + a % case.cols).as_bytes(),
                    &mut terminal,
                ),
                6 => stream.feed(
                    format!(
                        "\x1b[{};{}H",
                        1 + a % terminal.active().rows,
                        1 + b % case.cols
                    )
                    .as_bytes(),
                    &mut terminal,
                ),
                7 => stream.feed(b"\x1b7", &mut terminal),
                8 => terminal.set_scrollback_limit_bytes(
                    [0, 1, 512, 4096, 65536, 64 * 1024 * 1024][usize::from(a) % 6],
                ),
                9 => terminal
                    .set_scrollback_limit_lines([0, 1, 7, 31, 128, usize::MAX][usize::from(a) % 6]),
                10 => {
                    let total = terminal.active().total_rows();
                    terminal.set_selection(
                        SelectionPoint::new(a % case.cols, usize::from(a) % total),
                        SelectionPoint::new(b % case.cols, usize::from(b) % total),
                    );
                }
                11 => terminal.set_search_query(QUERIES[usize::from(a) % QUERIES.len()]),
                12 => {
                    if snapshots.len() == 2 {
                        snapshots.pop_front().unwrap().finish()?;
                    }
                    let query = QUERIES[usize::from(a) % QUERIES.len()];
                    let snapshot = terminal.active().search_snapshot();
                    let expected = snapshot.find_matches(query, || false).unwrap();
                    let text = terminal
                        .active()
                        .selection_snapshot()
                        .map(|snapshot| (snapshot, terminal.selected_text()));
                    snapshots.push_back(Pinned {
                        snapshot,
                        query,
                        expected,
                        text,
                    });
                }
                13 => match a % 3 {
                    0 => terminal.scroll_viewport_up(usize::from(b % 32)),
                    1 => terminal.scroll_viewport_down(usize::from(b % 32)),
                    _ => terminal.scroll_viewport_to_bottom(),
                },
                14 => {
                    terminal.trim_memory();
                    trimmed = true;
                }
                15 => stream.feed(format!("\x1b[4{}m", a % 8).as_bytes(), &mut terminal),
                16 => stream.feed(b"\x1b8", &mut terminal),
                17 => stream.feed(
                    if a % 2 == 0 { b"\x1b[?7h" } else { b"\x1b[?7l" },
                    &mut terminal,
                ),
                18 => terminal.clear_scrollback(),
                19 => stream.feed(
                    format!(
                        "\x1b[1;{}r\x1b[?69h\x1b[1;{}s",
                        terminal.active().rows,
                        case.cols
                    )
                    .as_bytes(),
                    &mut terminal,
                ),
                21 => stream.feed(
                    if a % 2 == 0 {
                        b"\x1b[?1049h"
                    } else {
                        b"\x1b[?1049l"
                    },
                    &mut terminal,
                ),
                22 => terminal.primary.set_viewport_locked(a % 2 == 0),
                23 => stream.feed(b"\x1b[2K", &mut terminal),
                _ => unreachable!("trace operation validated"),
            }
            Ok(())
        })();
        if let Err(mut failure) = result {
            failure.step = step;
            return Err(failure);
        }
    }
    for snapshot in snapshots {
        if let Err(mut failure) = snapshot.finish() {
            failure.step = case.ops.len().saturating_sub(1);
            return Err(failure);
        }
    }
    Ok(())
}

/// Delete chunks, then single operations until no single deletion preserves
/// the same failed property. This is 1-minimal, not a globally shortest proof.
fn shrink(mut case: Case, property: &'static str) -> Case {
    let mut chunk = case.ops.len().div_ceil(2).max(1);
    loop {
        let mut removed = false;
        let mut start = 0;
        while start < case.ops.len() {
            let mut trial = case.clone();
            trial.ops.drain(start..(start + chunk).min(trial.ops.len()));
            if run(&trial, &mut Coverage::default())
                .is_err_and(|failure| failure.property == property)
            {
                case = trial;
                removed = true;
            } else {
                start += chunk;
            }
        }
        if chunk == 1 && !removed {
            return case;
        }
        if !removed {
            chunk = (chunk / 2).max(1);
        }
    }
}

fn count_env(name: &str, default: u64) -> u64 {
    std::env::var(name).map_or(default, |value| {
        value
            .parse()
            .expect("nonnegative integer environment option")
    })
}

fn identity(program: &str, args: &[&str]) -> String {
    match std::process::Command::new(program)
        .args(args)
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .output()
    {
        Ok(output) if output.status.success() => {
            String::from_utf8_lossy(&output.stdout).into_owned()
        }
        outcome => format!("unavailable: {outcome:?}"),
    }
}

fn workspace_path(path: &Path) -> std::path::PathBuf {
    if path.is_absolute() {
        path.to_owned()
    } else {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join(path)
    }
}

#[test]
fn generated_height_growth() {
    if let Some(path) = std::env::var_os("NOA_HEIGHT_REPLAY") {
        let mut coverage = Coverage::default();
        run(
            &Case::read(&workspace_path(Path::new(&path))),
            &mut coverage,
        )
        .unwrap();
        println!("replay passed: {coverage:?}");
        return;
    }
    let seeds = count_env("NOA_HEIGHT_SEEDS", 128);
    let steps = count_env("NOA_HEIGHT_STEPS", 128) as usize;
    let first = count_env("NOA_HEIGHT_SEED_START", 1);
    let mut coverage = Coverage::default();
    for seed in first..first.checked_add(seeds).expect("seed range fits u64") {
        let mut case = generated(seed, steps);
        if let Err(failure) = run(&case, &mut coverage) {
            let directory = std::env::var_os("NOA_HEIGHT_FAILURE_DIR")
                .map(|path| workspace_path(Path::new(&path)))
                .unwrap_or_else(|| workspace_path(Path::new("target/height-resize-failures")));
            std::fs::create_dir_all(&directory).expect("create failure directory");
            std::fs::write(
                directory.join(format!("{seed}-original.txt")),
                case.encode(),
            )
            .expect("save original");
            let source_files = [
                "crates/noa-grid/src/screen/reflow.rs",
                "crates/noa-grid/src/scrollback.rs",
                "crates/noa-grid/tests/resize_height_properties.rs",
            ];
            let metadata = format!(
                "seed={seed}\nsteps={steps}\npackage={}\nfailure={failure:?}\nrustc={}\ncommit={}\nsource files={source_files:?}\nblob hashes={}\n",
                env!("CARGO_PKG_VERSION"),
                identity("rustc", &["--version"]),
                identity("git", &["rev-parse", "HEAD"]),
                identity(
                    "git",
                    &[
                        "hash-object",
                        source_files[0],
                        source_files[1],
                        source_files[2]
                    ]
                )
            );
            std::fs::write(directory.join(format!("{seed}-metadata.txt")), metadata)
                .expect("save metadata");
            case.ops.truncate(failure.step + 1);
            let minimal = shrink(case, failure.property);
            let path = directory.join(format!("{seed}-minimal.txt"));
            std::fs::write(&path, minimal.encode()).expect("save minimal");
            let confirmed = run(&minimal, &mut Coverage::default()).unwrap_err();
            assert_eq!(confirmed.property, failure.property);
            panic!(
                "seed={seed}, steps={steps}, package={}, property={}, detail={}, minimal={} operations; replay with NOA_HEIGHT_REPLAY={}",
                env!("CARGO_PKG_VERSION"),
                failure.property,
                failure.detail,
                minimal.ops.len(),
                path.display()
            );
        }
    }
    println!("seeds={seeds}, steps={steps}, first={first}; {coverage:?}");
    if seeds >= 128 && steps >= 128 {
        assert!(
            coverage.with_history > 0 && coverage.exhaust_history > 0 && coverage.above_bottom > 0
        );
        assert!(coverage.soft_wrapped > 0 && coverage.wide_pad > 0 && coverage.saved_cursor > 0);
        assert!(coverage.selected > 0 && coverage.searched > 0 && coverage.pinned > 0);
        assert!(coverage.after_feed > 0 && coverage.after_trim > 0);
        assert!(coverage.operations.iter().all(|&count| count > 0));
    }
}
