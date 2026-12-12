//! Execution timeline: one lane per worker on a shared time axis ending
//! now, each lane a bar of the statuses the board saw the worker in.

use super::*;

pub(super) const SPEC: Spec = Spec {
    render,
    order: tree_order,
    key: no_keys,
    help: &[],
};

/// The widest a worker's name is shown at the left of its lane.
const NAME_COLS: usize = 16;
/// From this width a lane's label also says how long since the spawn.
const ELAPSED_MIN_COLS: usize = 100;
/// The narrowest time axis worth drawing; below it the roster is shown.
const TRACK_MIN_COLS: usize = 8;
const UNKNOWN: &str = "╌";
const EIGHTHS: usize = 8;
const LEFT_BLOCKS: [&str; 7] = ["▏", "▎", "▍", "▌", "▋", "▊", "▉"];

const MINUTE: u64 = 60;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;
/// Window widths and the tick spacing of each.
const SCALES: [(u64, u64); 11] = [
    (MINUTE, 15),
    (5 * MINUTE, MINUTE),
    (15 * MINUTE, 5 * MINUTE),
    (30 * MINUTE, 10 * MINUTE),
    (HOUR, 15 * MINUTE),
    (2 * HOUR, 30 * MINUTE),
    (3 * HOUR, HOUR),
    (6 * HOUR, HOUR),
    (12 * HOUR, 3 * HOUR),
    (DAY, 6 * HOUR),
    (2 * DAY, 12 * HOUR),
];

/// What a lane says from one instant to the next: a status, or nothing
/// known about a worker that was already running.
type Stretch = Option<Status>;

/// A worker's lane: when each stretch begins, as seconds before now,
/// oldest first. Each lasts until the next; the last one until now.
fn stretches(worker: Worker<'_>, now: Instant) -> Vec<(f64, Stretch)> {
    let board = worker.board;
    let pane = worker.pane();
    let age = |at: Instant| now.saturating_duration_since(at).as_secs_f64();
    let seen = |at: Option<Instant>| at.or(board.opened).map(age);
    let mut out: Vec<(f64, Stretch)> = board
        .history
        .get(&pane)
        .into_iter()
        .flatten()
        .rev()
        .filter_map(|report| Some((seen(report.at)?, Some(report.status))))
        .collect();
    if let Some(&(status, at)) = board.since.get(&pane)
        && out.last().is_none_or(|last| last.1 != Some(status))
        && let Some(began) = seen(at)
    {
        let after_reports = out.last().map_or(began, |last| last.0.min(began));
        out.push((after_reports, Some(status)));
    }
    let spawned = worker
        .panel
        .spawn
        .as_ref()
        .zip(board.unix_now(now))
        .map(|(spawn, unix_now)| unix_now.saturating_sub(spawn.started_at) as f64);
    if let Some(started) = spawned
        && out.first().is_none_or(|first| started > first.0)
    {
        out.insert(0, (started, None));
    }
    if let Some(lost) = board.offline.map(age) {
        out.retain(|&(began, _)| began > lost);
        out.push((lost, None));
    }
    out
}

/// The narrowest window that holds a stretch begun `oldest` seconds ago,
/// with its tick spacing.
fn scale(oldest: f64) -> (u64, u64) {
    SCALES
        .into_iter()
        .find(|&(span, _)| oldest <= span as f64)
        .unwrap_or_else(|| {
            let days = (oldest / DAY as f64).ceil() as u64;
            (days * DAY, (days / 4).max(1) * DAY)
        })
}

fn span_text(secs: u64, lang: Lang) -> String {
    if secs >= 2 * DAY {
        let days = secs / DAY;
        return lang.pick(format!("{days} 日"), format!("{days}d"));
    }
    duration_text(Duration::from_secs(secs), lang)
}

/// One cell of a lane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cell {
    Blank,
    Unknown,
    Full(Status),
    /// `eighths` of the first status, the rest of the second.
    Split(Status, usize, Status),
}

/// The lane `width` cells wide over the last `span` seconds.
fn cells(stretches: &[(f64, Stretch)], span: u64, width: usize) -> Vec<Cell> {
    let slice = span as f64 / (width * EIGHTHS) as f64;
    let at = |eighth: usize| {
        let ago = span as f64 - (eighth as f64 + 0.5) * slice;
        stretches
            .iter()
            .rev()
            .find(|&&(began, _)| began >= ago)
            .map(|&(_, stretch)| stretch)
    };
    let mut cells: Vec<Cell> = (0..width)
        .map(|cell| {
            let parts: [Option<Stretch>; EIGHTHS] =
                std::array::from_fn(|eighth| at(cell * EIGHTHS + eighth));
            let (first, last) = (parts[0], parts[EIGHTHS - 1]);
            let lead = parts.iter().take_while(|&&part| part == first).count();
            match (first.flatten(), last.flatten()) {
                (Some(a), Some(b)) if lead < EIGHTHS && a != b => Cell::Split(a, lead, b),
                _ => match parts[EIGHTHS / 2] {
                    Some(Some(status)) => Cell::Full(status),
                    Some(None) => Cell::Unknown,
                    None => Cell::Blank,
                },
            }
        })
        .collect();
    // A state younger than half a cell still shows at the right edge.
    if let Some(&(_, Some(status))) = stretches.last()
        && let Some(last) = cells.last_mut()
        && !matches!(*last, Cell::Full(shown) | Cell::Split(_, _, shown) if shown == status)
    {
        *last = Cell::Full(status);
    }
    cells
}

fn draw(line: &mut Line, board: &Board, cells: &[Cell]) {
    for &cell in cells {
        match cell {
            Cell::Blank => {
                line.plain(" ");
            }
            Cell::Unknown => {
                line.fg(BORDER, UNKNOWN);
            }
            Cell::Full(status) => {
                line.fg(board.ink(status.color()), "█");
            }
            Cell::Split(a, eighths, b) => {
                let Rgb { r, g, b: bl } = ink_rgb(board.ink(b.color()));
                line.text.push_str(&format!("\x1b[48;2;{r};{g};{bl}m"));
                line.fg(board.ink(a.color()), LEFT_BLOCKS[eighths - 1]);
                line.text.push_str("\x1b[49m");
            }
        }
    }
}

/// The widths of a lane's label.
struct Label {
    number: usize,
    name: usize,
    elapsed: usize,
}

impl Label {
    fn of(workers: &[Worker<'_>], cols: usize, now: Instant) -> Self {
        let widest = |text: &dyn Fn(Worker<'_>) -> String| {
            workers
                .iter()
                .map(|&worker| text(worker).width())
                .max()
                .unwrap_or(0)
        };
        Self {
            number: widest(&|worker| worker.tag()),
            name: widest(&|worker| worker.name()).min(NAME_COLS).min(cols / 4),
            elapsed: if cols >= ELAPSED_MIN_COLS {
                widest(&|worker| elapsed_label(worker, now))
            } else {
                0
            },
        }
    }

    /// Marker, number, mark, name, elapsed and the gap before the axis.
    fn cols(&self) -> usize {
        let elapsed = if self.elapsed > 0 {
            self.elapsed + 1
        } else {
            0
        };
        1 + 2 + self.number + 1 + 2 + self.name + elapsed + 1
    }
}

fn elapsed_label(worker: Worker<'_>, now: Instant) -> String {
    worker
        .elapsed(now)
        .map(|span| elapsed_text(span, worker.board.lang))
        .unwrap_or_default()
}

fn lane(
    worker: Worker<'_>,
    label: &Label,
    span: u64,
    width: usize,
    cols: usize,
    now: Instant,
) -> String {
    let color = worker.color();
    let selected = worker.selected();
    let mut line = Line::default();
    line.plain(" ")
        .fg(color, if selected { "▶ " } else { "  " })
        .plain(&format!("{:>n$} ", worker.tag(), n = label.number))
        .fg(color, worker.mark())
        .plain(" ");
    let name = pad(&worker.name(), label.name);
    if selected {
        line.bold(&name);
    } else {
        line.plain(&name);
    }
    if label.elapsed > 0 {
        line.plain(" ")
            .fg(DIM, &pad(&elapsed_label(worker, now), label.elapsed));
    }
    line.plain(" ");
    draw(
        &mut line,
        worker.board,
        &cells(&stretches(worker, now), span, width),
    );
    line.finish(cols)
}

/// The scale's name, the tick labels and the ticked axis.
fn ruler(lang: Lang, span: u64, tick: u64, left: usize, width: usize, cols: usize) -> [String; 2] {
    let mut text = String::new();
    let now = lang.pick("いま", "now");
    let now_at = width.saturating_sub(now.width());
    let mut ticks = vec!['─'; width];
    let mut used = 0;
    for ago in (1..=span / tick).rev().map(|n| n * tick) {
        let at = ((span - ago) as f64 / span as f64 * width as f64) as usize;
        ticks[at.min(width - 1)] = '┬';
        let label = format!("-{}", span_text(ago, lang));
        if at >= used && at + label.width() < now_at {
            text.push_str(&" ".repeat(at - used));
            text.push_str(&label);
            used = at + label.width();
        }
    }
    ticks[width - 1] = '┐';
    text.push_str(&" ".repeat(now_at.saturating_sub(used)));
    text.push_str(now);

    let span = span_text(span, lang);
    let title = lang.pick(format!("幅 {span}"), format!("span {span}"));
    let mut head = Line::default();
    head.plain(" ")
        .fg(DIM, &pad(&title, left.saturating_sub(1)))
        .fg(DIM, &text);
    let mut axis = Line::default();
    axis.plain(&" ".repeat(left))
        .fg(BORDER, &ticks.into_iter().collect::<String>());
    [head.finish(cols), axis.finish(cols)]
}

/// The colours' names, as many as fit.
fn legend(board: &Board, cols: usize) -> String {
    let lang = board.lang;
    let entries = [
        (BLUE, "█", lang.pick("作業中", "working")),
        (ORANGE, "█", lang.pick("対応待ち", "waiting")),
        (RED, "█", lang.pick("エラー", "error")),
        (GREEN, "█", lang.pick("完了", "done")),
        (GREY, "█", lang.pick("終了", "exited")),
        (BORDER, UNKNOWN, lang.pick("不明", "unknown")),
    ];
    let mut line = Line::default();
    line.plain(" ");
    for (color, glyph, name) in entries {
        if line.width + name.width() + 4 > cols {
            break;
        }
        line.fg(board.ink(color), glyph)
            .plain(" ")
            .fg(DIM, name)
            .plain("  ");
    }
    line.finish(cols)
}

fn render(board: &Board, cols: usize, rows: usize, now: Instant) -> Vec<String> {
    let workers = tree_workers(board);
    let label = Label::of(&workers, cols, now);
    let left = label.cols();
    let width = cols.saturating_sub(left + 1);
    if width < TRACK_MIN_COLS {
        return roster(board, &workers, cols, rows, now);
    }
    let oldest = workers
        .iter()
        .filter_map(|&worker| stretches(worker, now).first().map(|first| first.0))
        .fold(0.0, f64::max);
    let (span, tick) = scale(oldest);
    let mut out = Vec::new();
    if rows >= 4 {
        out.extend(ruler(board.lang, span, tick, left, width, cols));
    }
    let legend_rows = usize::from(rows >= 6);
    let lanes = scrolled(
        board,
        &workers,
        |worker| vec![lane(worker, &label, span, width, cols, now)],
        1,
        cols,
        rows - out.len() - legend_rows,
    );
    out.extend(lanes);
    if legend_rows > 0 {
        out.push(legend(board, cols));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::super::fixture::{self, panel, plain, spawned};
    use super::*;

    fn after(start: Instant, secs: u64) -> Instant {
        start + Duration::from_secs(secs)
    }

    fn reported(id: u64, state: &str, seq: u64) -> Panel {
        let mut panel = panel(id, Some(1), &format!("w{id}"), state);
        panel.agent.as_mut().unwrap().seq = seq;
        panel
    }

    fn watched(updates: &[(u64, Vec<Panel>)]) -> (Board, Instant) {
        let start = Instant::now();
        let mut board = Board::new(Some(1), Some(99));
        board.lang = Lang::En;
        for (secs, panels) in updates {
            let mut all = vec![panel(1, None, "lead", "running")];
            all.extend(panels.iter().cloned());
            board.update(all, after(start, *secs));
        }
        board.open_overview(View::Lens(Lens::Swimlane));
        (board, start)
    }

    fn drawn(board: &Board, cols: usize, rows: usize, now: Instant) -> Vec<String> {
        board
            .render(cols, rows, now)
            .iter()
            .map(|line| plain(line))
            .collect()
    }

    #[test]
    fn renders_every_line_at_the_pane_width() {
        fixture::assert_renders(Lens::Swimlane);
        for workers in [0, 1, 6, 20] {
            let board = {
                let mut board = fixture::board(workers);
                board.open_overview(View::Lens(Lens::Swimlane));
                board
            };
            for (cols, rows) in [(80, 24), (120, 40), (200, 60)] {
                let lines = drawn(&board, cols, rows, after(Instant::now(), 90));
                assert_eq!(lines.len(), rows);
                for line in lines {
                    assert_eq!(line.width(), cols, "{workers} {cols}x{rows}: {line}");
                }
            }
        }
    }

    #[test]
    fn a_stretch_runs_from_one_report_to_the_next() {
        let (board, start) = watched(&[
            (0, vec![reported(2, "running", 1)]),
            (60, vec![reported(2, "permission", 2)]),
            (90, vec![reported(2, "finished", 3)]),
        ]);
        let worker = tree_workers(&board)[0];
        assert_eq!(
            stretches(worker, after(start, 120)),
            [
                (120.0, Some(Status::Running)),
                (60.0, Some(Status::Permission)),
                (30.0, Some(Status::Finished)),
            ]
        );
    }

    #[test]
    fn a_status_change_without_a_report_starts_a_stretch() {
        let mut exited = reported(2, "running", 1);
        exited.exit = serde_json::from_value(serde_json::json!({ "code": 0 })).unwrap();
        let (board, start) = watched(&[(0, vec![reported(2, "running", 1)]), (40, vec![exited])]);
        let worker = tree_workers(&board)[0];
        assert_eq!(
            stretches(worker, after(start, 100)),
            [
                (100.0, Some(Status::Running)),
                (60.0, Some(Status::Exited(Some(0)))),
            ]
        );
    }

    #[test]
    fn time_before_the_board_opened_is_unknown_only_after_a_known_spawn() {
        let (mut board, start) = watched(&[(0, vec![reported(2, "running", 1)])]);
        let worker = tree_workers(&board)[0];
        assert_eq!(
            stretches(worker, after(start, 30)),
            [(30.0, Some(Status::Running))]
        );
        assert!(
            !drawn(&board, 80, 20, after(start, 30))[6].contains(UNKNOWN),
            "no spawn, no stroke"
        );

        let unix = board.wall.unwrap().0;
        board.panels[1] = spawned(board.panels[1].clone(), &["claude"], unix - 600);
        let worker = tree_workers(&board)[0];
        let all = stretches(worker, after(start, 30));
        assert_eq!(all[0], (630.0, None));
        let lane = drawn(&board, 80, 20, after(start, 30))
            .into_iter()
            .find(|line| line.contains("w2"))
            .unwrap();
        assert!(lane.contains(UNKNOWN), "{lane}");
    }

    #[test]
    fn a_lost_connection_leaves_the_rest_unknown() {
        let (mut board, start) = watched(&[(0, vec![reported(2, "running", 1)])]);
        board.offline = Some(after(start, 20));
        assert_eq!(
            stretches(tree_workers(&board)[0], after(start, 50)),
            [(50.0, Some(Status::Running)), (30.0, None)]
        );
    }

    #[test]
    fn a_boundary_inside_a_cell_is_drawn_in_eighths() {
        let lane = [
            (80.0, Some(Status::Running)),
            (35.0, Some(Status::Permission)),
        ];
        let cells = cells(&lane, 80, 8);
        assert_eq!(cells[3], Cell::Full(Status::Running));
        assert_eq!(
            cells[4],
            Cell::Split(Status::Running, 4, Status::Permission)
        );
        assert_eq!(cells[5], Cell::Full(Status::Permission));
    }

    #[test]
    fn a_state_just_begun_shows_at_the_right_edge() {
        let lane = [(600.0, Some(Status::Running)), (0.0, Some(Status::Error))];
        assert_eq!(
            cells(&lane, 900, 10).last(),
            Some(&Cell::Full(Status::Error))
        );
    }

    #[test]
    fn the_window_steps_to_hold_the_oldest_instant() {
        assert_eq!(scale(0.0).0, MINUTE);
        assert_eq!(scale(61.0).0, 5 * MINUTE);
        assert_eq!(scale(301.0).0, 15 * MINUTE);
        assert_eq!(scale(1000.0).0, 30 * MINUTE);
        assert_eq!(scale((3 * DAY) as f64 + 1.0).0, 4 * DAY);
        let (board, start) = watched(&[(0, vec![reported(2, "running", 1)])]);
        let lines = drawn(&board, 120, 20, after(start, 240)).join("\n");
        assert!(lines.contains("span 5m"), "{lines}");
        assert!(lines.contains("-4m") && lines.contains("now"), "{lines}");
        assert!(
            lines.contains("waiting") && lines.contains("unknown"),
            "{lines}"
        );
    }

    #[test]
    fn a_worker_without_spawn_data_shows_no_elapsed_time() {
        let (mut board, start) = watched(&[(0, vec![reported(2, "running", 1)])]);
        let text = drawn(&board, 120, 20, after(start, 30)).join("\n");
        assert!(!text.contains("up "), "{text}");
        let unix = board.wall.unwrap().0;
        board.panels[1] = spawned(board.panels[1].clone(), &["claude"], unix - 720);
        let text = drawn(&board, 120, 20, after(start, 30)).join("\n");
        assert!(text.contains("up 12m"), "{text}");
    }

    #[test]
    fn lanes_scroll_to_keep_the_marked_selection() {
        let mut board = fixture::board(20);
        board.open_overview(View::Lens(Lens::Swimlane));
        let last = *board.picks().last().unwrap();
        board.select(last);
        let text = drawn(&board, 80, 16, Instant::now()).join("\n");
        let marked = text.lines().find(|line| line.contains('▶')).unwrap();
        assert!(marked.contains(&format!("w{last}")), "{text}");
        assert!(text.contains('↑'), "{text}");
    }
}
