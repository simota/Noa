//! Execution metro: one line per worker with a station for each state it
//! reported, in order and evenly spaced, the current one last.

use super::*;

pub(super) const SPEC: Spec = Spec {
    render,
    order,
    key: no_keys,
    help: &[],
};

const NAME_COLS: usize = 16;
/// Rail between one station's text and the next station.
const RAIL_GAP: usize = 4;
/// Stations' room a hidden-count marker leaves, else it is shortened.
const MARKER_LEAVES: usize = 12;

/// A worker's line and the line it branches off.
struct Stop<'a> {
    worker: Worker<'a>,
    /// Drawn before the line's label, on its own row and on the rows below.
    gutter: String,
    below: String,
}

/// The listed worker `pane`'s line branches off: the one it retries, else
/// the one that spawned it.
fn branches_off(worker: Worker<'_>, listed: &[u64]) -> (Option<u64>, bool) {
    let pane = worker.pane();
    let earlier = |from: &u64| *from < pane && listed.contains(from);
    let retried = worker
        .board
        .insight
        .traffic(pane)
        .and_then(|traffic| traffic.retry_of)
        .filter(earlier);
    if retried.is_some() {
        return (retried, true);
    }
    let parent = worker.panel.parent_pane_id.map(|parent| parent.0);
    let lead = worker.board.orchestrator();
    (
        parent.filter(|from| Some(*from) != lead && earlier(from)),
        false,
    )
}

/// The lines in drawing order: the list's, each followed by the lines that
/// branch off it.
fn stops(board: &Board) -> Vec<Stop<'_>> {
    let workers = tree_workers(board);
    let listed = panes(&workers);
    let from: Vec<(Option<u64>, bool)> = workers
        .iter()
        .map(|&worker| branches_off(worker, &listed))
        .collect();
    let mut out = Vec::new();
    let roots = (0..workers.len()).filter(|&at| from[at].0.is_none());
    let mut pending: Vec<(usize, String, String)> = roots
        .rev()
        .map(|at| (at, String::new(), String::new()))
        .collect();
    while let Some((at, gutter, below)) = pending.pop() {
        let pane = workers[at].pane();
        let branches: Vec<usize> = (0..workers.len())
            .filter(|&child| from[child].0 == Some(pane))
            .collect();
        for (index, &child) in branches.iter().enumerate().rev() {
            let last = index + 1 == branches.len();
            let elbow = if last { "╰" } else { "├" };
            let turn = if from[child].1 { "↻" } else { "─" };
            let pipe = if last { "  " } else { "│ " };
            pending.push((
                child,
                format!("{below}{elbow}{turn}"),
                format!("{below}{pipe}"),
            ));
        }
        out.push(Stop {
            worker: workers[at],
            gutter,
            below,
        });
    }
    out
}

fn order(board: &Board) -> Vec<u64> {
    stops(board).iter().map(|stop| stop.worker.pane()).collect()
}

/// A state a worker reached: its word and how many reports in a row said
/// it. `status` is `None` for the spawn.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Station {
    word: String,
    status: Option<Status>,
    count: usize,
}

impl Station {
    fn text(&self) -> String {
        if self.count > 1 {
            format!("{} ×{}", self.word, self.count)
        } else {
            self.word.clone()
        }
    }
}

fn word(status: Status, lang: Lang) -> String {
    match status {
        Status::Permission => lang.pick("承認", "approval"),
        Status::Question => lang.pick("質問", "question"),
        Status::Input => lang.pick("入力", "input"),
        Status::Error => lang.pick("エラー", "error"),
        Status::Attention => lang.pick("通知", "notified"),
        Status::Running | Status::Command => lang.pick("作業中", "running"),
        Status::Finished => lang.pick("完了", "finished"),
        Status::Quiet => lang.pick("報告なし", "no report"),
        status if status.failed() => return status.label(lang),
        Status::Exited(_) => lang.pick("終了", "exited"),
    }
    .to_string()
}

/// The stations oldest first, and whether the board dropped older reports.
fn stations(worker: Worker<'_>) -> (Vec<Station>, bool) {
    let board = worker.board;
    let lang = board.lang;
    let history = board.history.get(&worker.pane());
    let capped = history.is_some_and(|history| history.len() >= HISTORY_CAP);
    let mut out: Vec<Station> = Vec::new();
    if worker.panel.spawn.is_some() && !capped {
        out.push(Station {
            word: lang.pick("起動", "spawned").to_string(),
            status: None,
            count: 1,
        });
    }
    let mut push = |status: Status| match out.last_mut() {
        Some(last) if last.status == Some(status) => last.count += 1,
        _ => out.push(Station {
            word: word(status, lang),
            status: Some(status),
            count: 1,
        }),
    };
    let reports = history.into_iter().flatten().rev();
    let mut newest = None;
    for report in reports {
        push(report.status);
        newest = Some(report.status);
    }
    let current = worker.status();
    // A spawned worker that never reported stays at its spawn.
    let silent = current == Status::Quiet && newest.is_none() && worker.panel.spawn.is_some();
    if newest != Some(current) && !silent {
        push(current);
    }
    (out, capped)
}

/// Where the stations of a line start and how far apart they are.
struct Track {
    gutter: usize,
    number: usize,
    name: usize,
    slot: usize,
}

impl Track {
    fn of(stops: &[Stop<'_>], cols: usize) -> Self {
        let widest =
            |width: &dyn Fn(&Stop<'_>) -> usize| stops.iter().map(width).max().unwrap_or(0);
        Self {
            gutter: widest(&|stop| stop.gutter.width()),
            number: widest(&|stop| stop.worker.tag().width()),
            name: widest(&|stop| stop.worker.name().width())
                .min(NAME_COLS)
                .min(cols / 4),
            slot: widest(&|stop| {
                stations(stop.worker)
                    .0
                    .iter()
                    .map(|station| 2 + station.text().width())
                    .max()
                    .unwrap_or(0)
            }) + RAIL_GAP,
        }
    }
}

/// One worker's line, and the column its current station is at.
fn rail(stop: &Stop<'_>, track: &Track, cols: usize) -> (String, usize) {
    let worker = stop.worker;
    let board = worker.board;
    let color = worker.color();
    let selected = worker.selected();
    let mut line = Line::default();
    line.plain(" ")
        .fg(color, if selected { "▶ " } else { "  " })
        .fg(color, &stop.gutter)
        .plain(&format!("{:>n$} ", worker.tag(), n = track.number));
    let name = pad(&worker.name(), track.name);
    if selected {
        line.bold(&name);
    } else {
        line.plain(&name);
    }
    let indent = track.gutter - stop.gutter.width();
    line.plain(" ").fg(color, &"─".repeat(indent + 2));

    let (stations, capped) = stations(worker);
    let room = cols.saturating_sub(line.width + 1);
    // The last station needs no rail after it.
    let fitting = |room: usize| ((room + RAIL_GAP) / track.slot).max(1);
    let mut shown = fitting(room).min(stations.len());
    let marker = |hidden: usize| {
        if capped {
            "… ──".to_string()
        } else {
            board.lang.pick(
                format!("… 以前 +{hidden} ──"),
                format!("… +{hidden} earlier ──"),
            )
        }
    };
    if shown < stations.len() || capped {
        let widest = marker(stations.len()).width();
        shown = fitting(room.saturating_sub(widest)).min(stations.len());
    }
    let hidden = stations.len() - shown;
    if hidden > 0 || capped {
        let mut marker = marker(hidden);
        if marker.width() + MARKER_LEAVES > room {
            marker = if capped {
                "…".to_string()
            } else {
                format!("…+{hidden} ")
            };
        }
        line.fg(DIM, &marker);
    }
    let mut current_at = line.width;
    for (index, station) in stations.iter().enumerate().skip(hidden) {
        let current = index + 1 == stations.len();
        let station_color = board.ink(station.status.map_or(GREY, Status::color));
        current_at = line.width;
        let text = fit(&station.text(), cols.saturating_sub(line.width + 2));
        line.fg(station_color, if current { "● " } else { "○ " });
        if current {
            line.bold(&text);
        } else {
            line.fg(DIM, &text);
            let used = 2 + text.width();
            line.plain(" ")
                .fg(color, &"─".repeat(track.slot.saturating_sub(used + 2)))
                .plain(" ");
        }
    }
    (line.finish(cols), current_at)
}

/// The current station's detail, under it where there is room for it.
fn detail(stop: &Stop<'_>, track: &Track, current_at: usize, cols: usize) -> String {
    let worker = stop.worker;
    let start = 3 + track.gutter + track.number + 1 + track.name + 3;
    let text = worker.detail();
    let mut line = Line::default();
    line.plain("   ").fg(worker.color(), &stop.below);
    let at = current_at
        .min(cols.saturating_sub(text.width() + 3))
        .max(start);
    line.plain(&" ".repeat(at.saturating_sub(line.width)))
        .fg(BORDER, "└ ");
    let text = fit(&text, cols.saturating_sub(line.width + 1));
    line.fg(if worker.selected() { GREY } else { DIM }, &text);
    line.finish(cols)
}

fn render(board: &Board, cols: usize, rows: usize, now: Instant) -> Vec<String> {
    let stops = stops(board);
    let track = Track::of(&stops, cols);
    if cols < 3 + track.gutter + track.number + track.name + 16 {
        let workers: Vec<Worker<'_>> = stops.iter().map(|stop| stop.worker).collect();
        return roster(board, &workers, cols, rows, now);
    }
    // Detail under every line when all of them fit, else under the
    // selected one.
    let every = stops.len() * 2 <= rows;
    let selected = stops.iter().position(|stop| stop.worker.selected());
    let extra = usize::from(!every && selected.is_some() && rows > 1);
    let window = if every {
        Window {
            start: 0,
            end: stops.len(),
        }
    } else {
        Window::around(stops.len(), selected, rows - extra, 1)
    };
    let workers: Vec<Worker<'_>> = stops.iter().map(|stop| stop.worker).collect();
    let mut out = Vec::new();
    if window.start > 0 {
        out.push(hidden_line(board, "↑", &workers[..window.start], cols));
    }
    for stop in &stops[window.start..window.end] {
        let (line, current_at) = rail(stop, &track, cols);
        out.push(line);
        if every || (extra > 0 && stop.worker.selected()) {
            out.push(detail(stop, &track, current_at, cols));
        }
    }
    if window.end < stops.len() {
        out.push(hidden_line(board, "↓", &workers[window.end..], cols));
    }
    out.truncate(rows);
    out
}

#[cfg(test)]
mod tests {
    use super::super::fixture::{self, panel, plain, screen, spawned};
    use super::*;

    fn reported(id: u64, parent: u64, state: &str, seq: u64) -> Panel {
        let mut panel = panel(id, Some(parent), &format!("w{id}"), state);
        panel.agent.as_mut().unwrap().seq = seq;
        panel
    }

    fn watched(updates: &[Vec<Panel>]) -> Board {
        let mut board = Board::new(Some(1), Some(99));
        board.lang = Lang::En;
        for panels in updates {
            let mut all = vec![panel(1, None, "lead", "running")];
            all[0].surface_id = Some("0x1".to_string());
            all.extend(panels.iter().cloned());
            board.update(all, Instant::now());
        }
        board.open_overview(View::Lens(Lens::Metro));
        board
    }

    fn line_of(text: &str, name: &str) -> String {
        text.lines()
            .find(|line| line.contains(&format!(" {name} ")))
            .unwrap_or_else(|| panic!("{name}: {text}"))
            .to_string()
    }

    #[test]
    fn renders_every_line_at_the_pane_width() {
        fixture::assert_renders(Lens::Metro);
        for workers in [0, 1, 6, 20] {
            let mut board = fixture::board(workers);
            board.open_overview(View::Lens(Lens::Metro));
            for (cols, rows) in [(80, 24), (120, 40), (200, 60)] {
                let lines = board.render(cols, rows, Instant::now());
                assert_eq!(lines.len(), rows);
                for line in lines {
                    assert_eq!(plain(&line).width(), cols, "{workers} {cols}x{rows}");
                }
            }
        }
    }

    #[test]
    fn stations_are_in_report_order_with_repeats_counted() {
        let board = watched(&[
            vec![reported(2, 1, "running", 1)],
            vec![reported(2, 1, "running", 2)],
            vec![reported(2, 1, "permission", 3)],
            vec![reported(2, 1, "running", 4)],
        ]);
        let line = line_of(&screen(&board, 120, 20), "w2");
        let order = ["○ running ×2", "○ approval", "● running"];
        let at: Vec<usize> = order.map(|text| line.find(text).expect(&line)).to_vec();
        assert!(at.is_sorted(), "{line}");
        let column = |text: &str| line[..line.find(text).unwrap()].width();
        assert_eq!(
            column("○ approval") - column("○ running"),
            column("● running") - column("○ approval"),
            "{line}"
        );
        assert!(!line.contains("spawned"), "{line}");
    }

    #[test]
    fn a_spawn_station_needs_spawn_data() {
        let known = spawned(reported(2, 1, "running", 1), &["claude"], 9);
        let board = watched(&[vec![known, reported(3, 1, "running", 1)]]);
        let text = screen(&board, 120, 20);
        assert!(line_of(&text, "w2").contains("○ spawned"), "{text}");
        let bare = line_of(&text, "w3");
        assert!(!bare.contains("spawned"), "{bare}");
        assert!(!text.contains("up "), "{text}");
    }

    #[test]
    fn long_histories_keep_the_newest_stations() {
        let updates: Vec<Vec<Panel>> = (1..=12)
            .map(|seq| {
                let state = if seq % 2 == 0 {
                    "permission"
                } else {
                    "running"
                };
                vec![reported(2, 1, state, seq)]
            })
            .collect();
        let board = watched(&updates);
        let line = line_of(&screen(&board, 80, 20), "w2");
        assert!(line.contains("earlier"), "{line}");
        assert!(line.contains("● approval"), "{line}");
        let hidden: usize = line
            .split_once('+')
            .and_then(|(_, rest)| rest.split(' ').next())
            .unwrap()
            .parse()
            .unwrap();
        let shown = line.matches(['○', '●']).count();
        assert_eq!(hidden + shown, 12, "{line}");
    }

    #[test]
    fn a_child_branches_off_its_parent() {
        let board = watched(&[vec![
            reported(2, 1, "running", 1),
            reported(3, 2, "running", 1),
        ]]);
        let text = screen(&board, 120, 20);
        assert!(line_of(&text, "w3").contains("╰─"), "{text}");
        assert!(!line_of(&text, "w2").contains('╰'), "{text}");
    }

    #[test]
    fn a_retried_worker_branches_into_its_retry() {
        let root = std::env::temp_dir().join(format!("noa-metro-{}", std::process::id()));
        let journal = noa_config::ctl_journal_path_in(&root, "0x1");
        std::fs::create_dir_all(journal.parent().unwrap()).unwrap();
        std::fs::write(
            &journal,
            concat!(
                r#"{"ev":"spawn","pane":4,"retryOf":"2","argv":["claude"]}"#,
                "\n",
                r#"{"ev":"send","pane":4,"text":"again","bytes":5}"#,
                "\n",
            ),
        )
        .unwrap();
        let mut board = watched(&[vec![
            reported(2, 1, "error", 1),
            reported(3, 1, "running", 1),
            reported(4, 1, "running", 1),
        ]]);
        board.insight.root = Some(root.clone());
        board.refresh_files(Instant::now());
        std::fs::remove_dir_all(&root).unwrap();

        let order = order(&board);
        let at = order.iter().position(|&pane| pane == 2).unwrap();
        assert_eq!(order[at + 1], 4, "{order:?}");
        let text = screen(&board, 120, 20);
        assert!(line_of(&text, "w4").contains("╰↻"), "{text}");
        assert!(!line_of(&text, "w3").contains('↻'), "{text}");
    }

    /// Workers 2–4 of orchestrator 1, whose journal says `events`.
    fn journaled(name: &str, events: &str) -> Board {
        let root = std::env::temp_dir().join(format!("noa-metro-{name}-{}", std::process::id()));
        let journal = noa_config::ctl_journal_path_in(&root, "0x1");
        std::fs::create_dir_all(journal.parent().unwrap()).unwrap();
        std::fs::write(&journal, events).unwrap();
        let mut board = watched(&[vec![
            reported(2, 1, "error", 1),
            reported(3, 1, "running", 1),
            reported(4, 1, "running", 1),
        ]]);
        board.insight.root = Some(root.clone());
        board.refresh_files(Instant::now());
        std::fs::remove_dir_all(&root).unwrap();
        board
    }

    const RETRY_SPAWN: &str = concat!(
        r#"{"ev":"spawn","pane":4,"retryOf":"2","argv":["claude"]}"#,
        "\n"
    );

    #[test]
    fn a_retry_whose_task_is_not_sent_yet_branches_off_its_original() {
        let board = journaled("unsent", RETRY_SPAWN);
        assert_eq!(board.insight.task(4), Some(&Task::NotSent));
        assert_eq!(order(&board), [2, 4, 3]);
        let text = screen(&board, 120, 20);
        assert!(line_of(&text, "w4").contains("╰↻"), "{text}");
    }

    #[test]
    fn the_narrow_list_is_in_the_order_the_selection_moves() {
        let board = journaled("narrow", RETRY_SPAWN);
        let drawn: String = render(&board, 20, 10, Instant::now())
            .iter()
            .map(|line| plain(line))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!drawn.contains('─'), "the list, not the lines: {drawn}");
        let at = |name: &str| {
            drawn
                .find(name)
                .unwrap_or_else(|| panic!("{name}: {drawn}"))
        };
        let mut names = ["w2", "w3", "w4"];
        names.sort_by_key(|name| at(name));
        let by_pane: Vec<u64> = names
            .iter()
            .map(|name| name[1..].parse().unwrap())
            .collect();
        assert_eq!(by_pane, order(&board), "{drawn}");
    }

    #[test]
    fn the_selected_line_is_marked_and_keeps_its_detail() {
        let mut board = fixture::board(20);
        board.open_overview(View::Lens(Lens::Metro));
        board.lang = Lang::En;
        let last = *board.picks().last().unwrap();
        board.select(last);
        let text = screen(&board, 80, 16);
        let lines: Vec<&str> = text.lines().collect();
        let at = lines.iter().position(|line| line.contains('▶')).unwrap();
        assert!(lines[at].contains(&format!("w{last}")), "{text}");
        assert!(lines[at + 1].contains('└'), "{text}");
        assert_eq!(text.matches('└').count(), 1, "{text}");
    }
}
