//! The Signal lens: the traffic recorded between the orchestrator, on the
//! left, and each worker, on the right (a worker's own workers one step
//! further right), as bands as thick as their message counts. Sends and
//! answers come from the parent's `+ctl` journal, reports from the reports
//! the board saw, and whether a result file was written from its `lstat`.

use super::super::insight::Traffic;
use super::*;

pub(super) const SPEC: Spec = Spec {
    render,
    order: tree_order,
    key: no_keys,
    help: &[],
};

/// A worker's block: the sends band, the answers band, the reports band.
const BLOCK_ROWS: usize = 3;
/// The legend and the orchestrator's line.
const HEAD_ROWS: usize = 2;
/// " ┃ ": the orchestrator's trunk the bands leave from.
const TRUNK_COLS: usize = 3;
/// How much further right a worker's own worker's bands start.
const KID_INDENT: usize = 3;
const COUNT_COLS: usize = 13;
const LABEL_MIN_COLS: usize = 14;
const BAND_MAX_COLS: usize = 40;
/// The narrowest band drawn; narrower, the lens is one line per worker.
const BAND_MIN_COLS: usize = 4;
/// Eighths of a row, thinnest first.
const THICKNESS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

const SENT: Rgb = BLUE;
const ANSWERED: Rgb = ORANGE;
const REPORTED: Rgb = GREEN;

/// What was recorded of one worker's traffic. `None`: not known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Flow {
    traffic: Option<Traffic>,
    /// The reports the board kept, and whether it kept as many as it
    /// keeps (older ones were dropped).
    reports: usize,
    capped: bool,
    /// Whether a result file was written; `None` where none is known.
    result: Option<bool>,
    journal: Journal,
}

/// What the parent's journal said of the worker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Journal {
    /// Not looked at yet.
    Unread,
    Read,
    /// No journal: none to read, missing or unreadable.
    Missing,
    /// The journal has no spawn of this worker.
    NotIn,
}

fn flow(worker: Worker<'_>) -> Flow {
    let board = worker.board;
    let pane = worker.pane();
    let reports = board.history.get(&pane).map_or(0, Vec::len);
    let journal = match board.insight.task(pane) {
        None => Journal::Unread,
        Some(Task::NoJournal | Task::JournalMissing | Task::JournalUnreadable(_)) => {
            Journal::Missing
        }
        Some(Task::NotJournaled) => Journal::NotIn,
        Some(Task::NotSent | Task::Sent { .. }) => Journal::Read,
    };
    let result = match board.insight.result(pane) {
        Some(file @ ResultFile::Known(..)) => Some(file.written()),
        _ => None,
    };
    Flow {
        traffic: board.insight.traffic(pane),
        reports,
        capped: reports >= HISTORY_CAP,
        result,
        journal,
    }
}

impl Flow {
    fn busiest(&self) -> usize {
        let traffic = self
            .traffic
            .map_or(0, |traffic| traffic.sends.max(traffic.answers));
        traffic.max(self.reports)
    }
}

/// The band's glyph for `count` messages where the busiest flow has
/// `busiest`: a full block for the busiest, at least an eighth for one.
fn thickness(count: usize, busiest: usize) -> char {
    let eighths = (count * THICKNESS.len()).div_ceil(busiest.max(1));
    THICKNESS[eighths.clamp(1, THICKNESS.len()) - 1]
}

/// Whether each worker is a worker's worker, from the list's tree.
fn kids(board: &Board) -> HashSet<u64> {
    board
        .tree()
        .iter()
        .filter(|node| matches!(node.branch, Branch::Kid { .. }))
        .map(|node| node.panel.pane_id.0)
        .collect()
}

fn render(board: &Board, cols: usize, rows: usize, now: Instant) -> Vec<String> {
    let workers = tree_workers(board);
    let flows: HashMap<u64, Flow> = workers
        .iter()
        .map(|worker| (worker.pane(), flow(*worker)))
        .collect();
    let busiest = flows.values().map(Flow::busiest).max().unwrap_or(0);
    let room_cols = cols.saturating_sub(TRUNK_COLS + KID_INDENT + 2 + COUNT_COLS + 1);
    let band_cols = (room_cols * 3 / 5)
        .min(BAND_MAX_COLS)
        .min(room_cols.saturating_sub(LABEL_MIN_COLS));
    let label_cols = room_cols - band_cols;
    let room = rows.saturating_sub(HEAD_ROWS);
    if band_cols < BAND_MIN_COLS || room < BLOCK_ROWS {
        let line = |worker: Worker<'_>| vec![compact(worker, &flows[&worker.pane()], cols)];
        return scrolled(board, &workers, line, 1, cols, rows);
    }
    let kids = kids(board);
    let layout = Layout {
        busiest,
        band_cols,
        label_cols,
        cols,
        trunk: trunk_color(board),
    };
    let mut out = vec![legend(board, cols), head(board, cols, now)];
    let block = |worker: Worker<'_>| {
        let kid = kids.contains(&worker.pane());
        block(worker, &flows[&worker.pane()], kid, &layout, now)
    };
    out.extend(scrolled(board, &workers, block, BLOCK_ROWS, cols, room));
    out
}

/// The orchestrator's colour, the trunk's; the border's without one.
fn trunk_color(board: &Board) -> Rgb {
    board
        .orchestrator()
        .and_then(|of| board.panel(of))
        .map_or(BORDER, |panel| board.ink(Status::of(panel).color()))
}

fn legend(board: &Board, cols: usize) -> String {
    let lang = board.lang;
    let mut line = Line::default();
    line.plain(" ")
        .fg(
            DIM,
            lang.pick(
                "帯の太さ = 記録されたメッセージ数   ",
                "Flow width = recorded message count   ",
            ),
        )
        .fg(SENT, "━▶")
        .fg(
            DIM,
            lang.pick(" 指示・追送(ジャーナル)  ", " sent (journal)  "),
        )
        .fg(ANSWERED, "━▶")
        .fg(DIM, lang.pick(" 回答  ", " answers  "))
        .fg(REPORTED, "◀━")
        .fg(
            DIM,
            lang.pick(" 報告(ボードが受信)  ", " reports (board)  "),
        )
        .fg(REPORTED, "■")
        .fg(DIM, lang.pick(" 結果ファイルあり", " result written"));
    line.finish(cols)
}

/// The orchestrator, atop the trunk, with its state.
fn head(board: &Board, cols: usize, now: Instant) -> String {
    let mut line = Line::default();
    let color = trunk_color(board);
    line.plain(" ").fg(color, "◆ ").bold(&fit(
        board.lang.pick("オーケストレーター", "orchestrator"),
        cols.saturating_sub(4),
    ));
    if let Some(pane) = board.orchestrator() {
        let state = board.state_text(
            pane,
            board.panel(pane).map_or(Status::Quiet, Status::of),
            StateForm::Short,
            now,
        );
        line.fg(color, &format!("  {state}"));
    }
    line.finish(cols)
}

struct Layout {
    busiest: usize,
    band_cols: usize,
    label_cols: usize,
    cols: usize,
    trunk: Rgb,
}

/// One band row: the trunk, the band (or nothing), its count, and a label.
struct Row {
    band: Option<(Rgb, usize, bool)>,
    count: Option<(Rgb, String)>,
    label: Vec<Piece>,
}

/// A worker's three rows: what was sent, what was answered, what came
/// back, each band ending in its count; beside them its number and name,
/// its state or why its journal says nothing, and its result file.
fn block(worker: Worker<'_>, flow: &Flow, kid: bool, layout: &Layout, now: Instant) -> Vec<String> {
    let lang = worker.board.lang;
    let color = worker.color();
    let selected = worker.selected();
    let traffic = flow.traffic.filter(|_| flow.journal == Journal::Read);
    let sent = traffic.map(|traffic| Row {
        band: (traffic.sends > 0).then_some((SENT, traffic.sends, true)),
        count: Some((
            if traffic.sends > 0 { SENT } else { DIM },
            lang.pick(
                format!("{} 指示", traffic.sends),
                format!("{} sent", traffic.sends),
            ),
        )),
        label: Vec::new(),
    });
    let answered = traffic
        .filter(|traffic| traffic.answers > 0)
        .map(|traffic| Row {
            band: Some((ANSWERED, traffic.answers, true)),
            count: Some((
                ANSWERED,
                lang.pick(
                    format!("{} 回答", traffic.answers),
                    format!("{} answered", traffic.answers),
                ),
            )),
            label: Vec::new(),
        });
    let reports = if flow.capped {
        format!("{HISTORY_CAP}+")
    } else {
        flow.reports.to_string()
    };
    let reported = Row {
        band: (flow.reports > 0).then_some((REPORTED, flow.reports, false)),
        count: Some((
            if flow.reports > 0 { REPORTED } else { DIM },
            lang.pick(
                format!("{reports} 報告"),
                if flow.reports == 1 {
                    "1 report".to_string()
                } else {
                    format!("{reports} reports")
                },
            ),
        )),
        label: Vec::new(),
    };
    let mut rows: [Row; BLOCK_ROWS] = [
        sent.unwrap_or_else(Row::empty),
        answered.unwrap_or_else(Row::empty),
        reported,
    ];
    let is_left_node = worker.number().is_none();
    if is_left_node {
        rows = [Row::empty(), Row::empty(), Row::empty()];
    }
    rows[0].label = vec![
        (Some(color), if selected { "▶ " } else { "  " }.to_string()),
        (None, format!("{} ", worker.tag())),
        (Some(color), format!("{} ", worker.mark())),
        (None, worker.name()),
    ];
    let note = match flow.journal {
        Journal::Missing => Some(lang.pick("ジャーナルなし", "no journal")),
        Journal::NotIn => Some(lang.pick("ジャーナルに記録なし", "not in journal")),
        Journal::Unread | Journal::Read => None,
    };
    rows[1].label = match note {
        Some(note) => vec![(Some(DIM), format!("    {note}"))],
        None => vec![(
            Some(color),
            format!("    {}", worker.state(StateForm::Short, now)),
        )],
    };
    let mut last = Vec::new();
    match flow.result {
        Some(true) => last.push((
            Some(REPORTED),
            lang.pick("    ■ 結果", "    ■ result").to_string(),
        )),
        Some(false) => last.push((
            Some(DIM),
            lang.pick("    □ 結果まだ", "    □ no result yet")
                .to_string(),
        )),
        None => {}
    }
    if let Some(of) = traffic.and_then(|traffic| traffic.retry_of) {
        let text = lang.pick(
            format!("  ↻ ペイン {of} の再試行"),
            format!("  ↻ retry of pane {of}"),
        );
        last.push((Some(DIM), text));
    }
    rows[2].label = last;
    rows.iter()
        .enumerate()
        .map(|(index, row)| band_line(row, index, kid, layout))
        .collect()
}

impl Row {
    fn empty() -> Self {
        Self {
            band: None,
            count: None,
            label: Vec::new(),
        }
    }
}

/// ` ┃ ▅▅▅▅▅▅▅▅▅▅▶  12 sent  ▶ 3 ● builder`, the band `index` of its block.
fn band_line(row: &Row, index: usize, kid: bool, layout: &Layout) -> String {
    let mut line = Line::default();
    line.plain(" ").fg(layout.trunk, "┃").plain(" ");
    let band_cols = if kid {
        line.fg(BORDER, if index == 0 { "└─ " } else { "   " });
        layout.band_cols
    } else {
        layout.band_cols + KID_INDENT
    };
    match row.band {
        Some((color, count, down)) => {
            let glyph = thickness(count, layout.busiest)
                .to_string()
                .repeat(band_cols);
            if down {
                line.fg(color, &glyph).fg(color, "▶");
            } else {
                line.fg(color, "◀").fg(color, &glyph);
            }
        }
        None => {
            line.plain(&" ".repeat(band_cols + 1));
        }
    }
    line.plain(" ");
    match &row.count {
        Some((color, text)) => line.fg(*color, &pad(text, COUNT_COLS)),
        None => line.plain(&" ".repeat(COUNT_COLS)),
    };
    line.plain(" ");
    let mut room = layout.label_cols;
    for (color, text) in &row.label {
        let text = fit(text, room);
        room -= text.width();
        match color {
            Some(color) => line.fg(*color, &text),
            None => line.bold(&text),
        };
    }
    line.finish(layout.cols)
}

/// One line per worker where the bands do not fit: `▶ 3 ● builder  ▶12
/// ▶2 ◀7 ■`.
fn compact(worker: Worker<'_>, flow: &Flow, cols: usize) -> String {
    let color = worker.color();
    let mut line = Line::default();
    line.plain(" ")
        .fg(color, if worker.selected() { "▶ " } else { "  " })
        .plain(&format!("{} ", worker.tag()))
        .fg(color, worker.mark())
        .plain(" ")
        .plain(&fit(&worker.name(), 16));
    if let Some(traffic) = flow.traffic.filter(|_| flow.journal == Journal::Read) {
        line.fg(SENT, &format!(" ▶{}", traffic.sends));
        if traffic.answers > 0 {
            line.fg(ANSWERED, &format!(" ▶{}", traffic.answers));
        }
    } else if flow.journal == Journal::Missing {
        line.fg(
            DIM,
            worker.board.lang.pick(" ジャーナルなし", " no journal"),
        );
    }
    let reports = if flow.capped {
        format!("{HISTORY_CAP}+")
    } else {
        flow.reports.to_string()
    };
    line.fg(REPORTED, &format!(" ◀{reports}"));
    if flow.result == Some(true) {
        line.fg(REPORTED, " ■");
    }
    line.finish(cols)
}

#[cfg(test)]
mod tests {
    use super::super::fixture::{self, plain};
    use super::*;
    use std::path::{Path, PathBuf};

    #[test]
    fn renders_every_line_at_the_pane_width() {
        fixture::assert_renders(Lens::Signal);
    }

    fn dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("noa-signal-{name}-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        dir.canonicalize().unwrap()
    }

    fn write_journal(dir: &Path, events: &[serde_json::Value]) {
        let path = noa_config::ctl_journal_path_in(dir, "orch");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let text: String = events.iter().map(|event| format!("{event}\n")).collect();
        std::fs::write(path, text).unwrap();
    }

    fn send(pane: u64, answer: bool) -> serde_json::Value {
        serde_json::json!({"ev": "send", "ts": 2, "pane": pane, "text": "go",
            "bytes": 2, "raw": false, "answer": answer, "seqBefore": 0})
    }

    fn reports(count: usize) -> Vec<Report> {
        (0..count)
            .map(|seq| Report {
                seq: seq as u64,
                status: Status::Running,
                detail: String::new(),
                at: None,
            })
            .collect()
    }

    /// Orchestrator 1 (surface `orch`, journals under `dir`) over
    /// `workers`, its files looked at, the Signal open.
    fn signal_board(dir: &Path, workers: Vec<Panel>) -> Board {
        let mut lead = fixture::panel(1, None, "lead", "running");
        lead.surface_id = Some("orch".to_string());
        let mut panels = vec![lead];
        panels.extend(workers);
        let mut board = Board::new(Some(1), Some(99));
        board.insight.root = Some(dir.to_path_buf());
        board.update(panels, Instant::now());
        board.refresh_files(Instant::now());
        board.lang = Lang::En;
        board.open_overview(View::Lens(Lens::Signal));
        board
    }

    fn text(board: &Board, cols: usize, rows: usize) -> String {
        render(board, cols, rows, Instant::now())
            .iter()
            .map(|line| plain(line))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The three rows of `name`'s block.
    fn block_of<'a>(all: &'a str, name: &str) -> Vec<&'a str> {
        let lines: Vec<&str> = all.lines().collect();
        let at = lines
            .iter()
            .position(|line| line.contains(&format!(" {name}")))
            .unwrap_or_else(|| panic!("{name}: {all}"));
        lines[at..at + BLOCK_ROWS].to_vec()
    }

    #[test]
    fn bands_count_what_the_journal_and_the_board_recorded() {
        let dir = dir("counts");
        let result = dir.join("result-api.md");
        std::fs::write(&result, "done\n").unwrap();
        write_journal(
            &dir,
            &[
                serde_json::json!({"ev": "spawn", "ts": 1, "pane": 2, "label": "api",
                    "result": result.to_string_lossy()}),
                send(2, false),
                send(2, false),
                send(2, true),
                send(2, false),
                serde_json::json!({"ev": "spawn", "ts": 1, "pane": 3, "label": "ui"}),
            ],
        );
        let mut board = signal_board(
            &dir,
            vec![
                fixture::panel(2, Some(1), "api", "running"),
                fixture::panel(3, Some(1), "ui", "running"),
                fixture::panel(4, Some(1), "docs", "running"),
            ],
        );
        board.history.insert(2, reports(HISTORY_CAP));
        board.history.insert(3, reports(4));
        let all = text(&board, 120, 40);
        let api = block_of(&all, "api");
        assert!(api[0].contains("▁▶ 3 sent"), "{all}");
        assert!(api[1].contains("▶ 1 answered"), "{all}");
        assert!(api[2].contains("◀█"), "{all}");
        assert!(api[2].contains("50+ reports"), "{all}");
        assert!(api[2].contains("■ result"), "{all}");
        let ui = block_of(&all, "ui");
        assert!(ui[0].contains("0 sent"), "{all}");
        assert!(!ui[0].contains('▶') || ui[0].contains("▶ 2"), "{all}");
        assert!(!ui[1].contains("answered"), "{all}");
        assert!(ui[2].contains("◀▁"), "{all}");
        assert!(ui[2].contains("4 reports"), "{all}");
        assert!(ui[2].contains("□ no result yet"), "{all}");
        let docs = block_of(&all, "docs");
        assert!(docs[1].contains("not in journal"), "{all}");
        assert!(!docs[0].contains("sent"), "{all}");
        assert!(docs[2].contains("1 report "), "{all}");
        assert!(all.contains("Flow width = recorded message count"), "{all}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_worker_whose_parent_has_no_journal_shows_its_reports_only() {
        let dir = dir("missing");
        let mut board = signal_board(&dir, vec![fixture::panel(2, Some(1), "api", "running")]);
        board.history.insert(2, reports(2));
        let all = text(&board, 120, 40);
        let api = block_of(&all, "api");
        assert!(!api[0].contains("sent"), "{all}");
        assert!(!api[0].contains('█'), "{all}");
        assert!(api[1].contains("no journal"), "{all}");
        assert!(api[2].contains("◀█"), "{all}");
        assert!(api[2].contains("2 reports"), "{all}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn bands_thicken_with_their_count_up_to_the_busiest() {
        assert_eq!(thickness(50, 50), '█');
        assert_eq!(thickness(1, 50), '▁');
        assert_eq!(thickness(25, 50), '▄');
        assert_eq!(thickness(0, 0), '▁');
    }

    #[test]
    fn a_workers_worker_hangs_one_step_further_right() {
        let dir = dir("kid");
        let board = signal_board(
            &dir,
            vec![
                fixture::panel(2, Some(1), "api", "running"),
                fixture::panel(3, Some(2), "helper", "running"),
            ],
        );
        let all = text(&board, 120, 40);
        let helper = block_of(&all, "helper");
        assert!(helper[0].starts_with(" ┃ └─ "), "{all}");
        let api = block_of(&all, "api");
        assert!(!api[0].contains('└'), "{all}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_selected_worker_is_marked_and_kept_in_view() {
        let mut board = fixture::board(20);
        board.lang = Lang::En;
        board.open_overview(View::Lens(Lens::Signal));
        let last = *board.picks().last().unwrap();
        board.select(last);
        let all = text(&board, 120, 24);
        let marked: Vec<&str> = all
            .lines()
            .skip(HEAD_ROWS)
            .filter(|line| line.contains("▶ "))
            .collect();
        assert_eq!(marked.len(), 1, "{all}");
        assert!(
            marked[0].contains(&format!("▶ {} ", board.number(last))),
            "{all}"
        );
        assert!(all.contains('↑'), "{all}");
        board.key(Key::Char('k'));
        assert_ne!(board.selected, Some(last));
    }

    #[test]
    fn a_narrow_pane_gets_one_line_per_worker() {
        let mut board = fixture::board(3);
        board.lang = Lang::En;
        board.open_overview(View::Lens(Lens::Signal));
        board.select(3);
        let all = text(&board, 30, 10);
        assert!(all.contains("▶ 2 ! w3"), "{all}");
        assert!(all.contains("◀1"), "{all}");
    }

    #[test]
    fn every_line_is_the_pane_width() {
        for workers in [0, 1, 6, 20] {
            let mut board = fixture::board(workers);
            board.open_overview(View::Lens(Lens::Signal));
            if let Some(&last) = board.picks().last() {
                board.select(last);
            }
            for lang in [Lang::Ja, Lang::En] {
                board.lang = lang;
                for (cols, rows) in [(80, 24), (120, 40), (200, 60)] {
                    let lines = board.render(cols, rows, Instant::now());
                    assert_eq!(lines.len(), rows);
                    for line in &lines {
                        assert_eq!(
                            plain(line).width(),
                            cols,
                            "{workers} workers {cols}x{rows}: {line:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn nothing_is_drawn_from_a_spawn_the_panel_does_not_have() {
        let mut board = fixture::board(3);
        board.lang = Lang::En;
        board.open_overview(View::Lens(Lens::Signal));
        let all = fixture::screen(&board, 120, 40);
        assert!(!all.contains("up "), "{all}");
    }

    /// Printed for a person to read with `--nocapture`.
    #[test]
    fn a_sample_board_reads_as_signal_flow() {
        let dir = dir("sample");
        let result = dir.join("result-api.md");
        std::fs::write(&result, "done\n").unwrap();
        let mut events = vec![
            serde_json::json!({"ev": "spawn", "ts": 1, "pane": 2, "label": "api",
                "result": result.to_string_lossy()}),
            serde_json::json!({"ev": "spawn", "ts": 1, "pane": 3, "label": "ui",
                "result": dir.join("result-ui.md").to_string_lossy(), "retryOf": "9"}),
            serde_json::json!({"ev": "spawn", "ts": 1, "pane": 5, "label": "docs"}),
        ];
        events.extend((0..6).map(|_| send(2, false)));
        events.extend((0..2).map(|_| send(2, true)));
        events.push(send(3, false));
        write_journal(&dir, &events);
        let mut board = signal_board(
            &dir,
            vec![
                fixture::panel(2, Some(1), "api", "running"),
                fixture::panel(3, Some(1), "ui", "permission"),
                fixture::panel(4, Some(2), "helper", "running"),
                fixture::panel(5, Some(1), "docs", "finished"),
            ],
        );
        board.history.insert(2, reports(12));
        board.history.insert(3, reports(3));
        board.history.insert(5, reports(HISTORY_CAP));
        board.select(3);
        let all = fixture::screen(&board, 120, 40);
        println!("{all}");
        assert!(all.contains("retry of pane 9"), "{all}");
        assert!(all.contains("□ no result yet"), "{all}");
        std::fs::remove_dir_all(&dir).ok();
    }
}
