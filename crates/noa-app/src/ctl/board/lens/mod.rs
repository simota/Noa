//! The board's switchable overviews ("lenses") over the same workers. One
//! lens is one file here: it hands [`Lens::spec`] a [`Spec`] whose `render`
//! draws only the body under the shared chrome ([`Board::render_lens`]).

use super::workflow::{Edge, Frame, Piece};
use super::*;

mod dag;
mod heatmap;
mod kanban;
mod matrix;
mod metro;
mod mission;
mod orbit;
mod signal;
mod swimlane;
mod treemap;

pub(super) use heatmap::Activity;
pub(super) use matrix::Worktrees;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Lens {
    Mission,
    Kanban,
    Swimlane,
    Orbit,
    Heatmap,
    Matrix,
    Signal,
    Treemap,
    Metro,
    Dag,
}

/// What a lens file gives the board. `order` is the order `j`/`k`, `n` and
/// the detail view's prev/next walk; `key` sees a key before the board's
/// own handling and returns whether it took it; `help` lists those keys.
pub(super) struct Spec {
    pub(super) render: fn(&Board, usize, usize, Instant) -> Vec<String>,
    pub(super) order: fn(&Board) -> Vec<u64>,
    pub(super) key: fn(&mut Board, &Key) -> bool,
    pub(super) help: &'static [LensKey],
}

pub(super) struct LensKey {
    pub(super) key: &'static str,
    pub(super) ja: &'static str,
    pub(super) en: &'static str,
}

impl Lens {
    pub(crate) const ALL: [Self; 10] = [
        Self::Mission,
        Self::Kanban,
        Self::Swimlane,
        Self::Orbit,
        Self::Heatmap,
        Self::Matrix,
        Self::Signal,
        Self::Treemap,
        Self::Metro,
        Self::Dag,
    ];

    pub(crate) fn cli(self) -> &'static str {
        match self {
            Self::Mission => "mission",
            Self::Kanban => "kanban",
            Self::Swimlane => "swimlane",
            Self::Orbit => "orbit",
            Self::Heatmap => "heatmap",
            Self::Matrix => "matrix",
            Self::Signal => "signal",
            Self::Treemap => "treemap",
            Self::Metro => "metro",
            Self::Dag => "dag",
        }
    }

    pub(super) fn title(self, lang: Lang) -> &'static str {
        match self {
            Self::Mission => lang.pick("ミッション", "Mission"),
            Self::Kanban => lang.pick("かんばん", "Kanban"),
            Self::Swimlane => lang.pick("スイムレーン", "Swimlane"),
            Self::Orbit => lang.pick("オービット", "Orbit"),
            Self::Heatmap => lang.pick("ヒートマップ", "Heatmap"),
            Self::Matrix => lang.pick("マトリクス", "Matrix"),
            Self::Signal => lang.pick("シグナル", "Signal"),
            Self::Treemap => lang.pick("ツリーマップ", "Treemap"),
            Self::Metro => lang.pick("メトロ", "Metro"),
            Self::Dag => lang.pick("DAG", "DAG"),
        }
    }

    fn spec(self) -> &'static Spec {
        match self {
            Self::Mission => &mission::SPEC,
            Self::Kanban => &kanban::SPEC,
            Self::Swimlane => &swimlane::SPEC,
            Self::Orbit => &orbit::SPEC,
            Self::Heatmap => &heatmap::SPEC,
            Self::Matrix => &matrix::SPEC,
            Self::Signal => &signal::SPEC,
            Self::Treemap => &treemap::SPEC,
            Self::Metro => &metro::SPEC,
            Self::Dag => &dag::SPEC,
        }
    }

    pub(super) fn order(self, board: &Board) -> Vec<u64> {
        (self.spec().order)(board)
    }

    pub(super) fn key(self, board: &mut Board, key: &Key) -> bool {
        (self.spec().key)(board, key)
    }
}

impl View {
    /// The overviews `v` steps through, in order; `V` goes back.
    pub(crate) fn cycle() -> impl Iterator<Item = View> {
        [View::List, View::Workflow]
            .into_iter()
            .chain(Lens::ALL.map(View::Lens))
    }

    pub(super) fn is_overview(&self) -> bool {
        matches!(self, View::List | View::Workflow | View::Lens(_))
    }

    /// `--view NAME`: `list`, `fan-out` (`workflow`) or a lens's name.
    pub(crate) fn from_cli(name: &str) -> Option<View> {
        match name {
            "list" => Some(View::List),
            "fan-out" | "workflow" => Some(View::Workflow),
            _ => Lens::ALL
                .into_iter()
                .find(|lens| lens.cli() == name)
                .map(View::Lens),
        }
    }

    /// Every name [`View::from_cli`] takes, aliases in brackets.
    pub(crate) fn cli_names() -> String {
        ["list", "fan-out (workflow)"]
            .into_iter()
            .chain(Lens::ALL.map(Lens::cli))
            .collect::<Vec<_>>()
            .join(", ")
    }

    pub(super) fn title(&self, lang: Lang) -> &'static str {
        match self {
            View::Workflow => lang.pick("フロー", "Fan-out"),
            View::Lens(lens) => lens.title(lang),
            _ => lang.pick("一覧", "List"),
        }
    }

    /// The overview's name where the detail view and the footer point back.
    pub(super) fn back_word(&self, lang: Lang) -> &'static str {
        match self {
            View::Workflow => lang.pick("フロー", "flow"),
            View::Lens(lens) => lens.title(lang),
            _ => lang.pick("一覧", "list"),
        }
    }

    fn step(&self, step: isize) -> View {
        let cycle: Vec<View> = View::cycle().collect();
        let at = cycle.iter().position(|view| view == self).unwrap_or(0);
        let next = (at as isize + step).rem_euclid(cycle.len() as isize) as usize;
        cycle[next].clone()
    }
}

/// The help's views section: the lenses' own keys, then every view's
/// name, the current one in brackets, over as many lines as they take.
pub(super) struct ViewsHelp {
    pub(super) keys: Vec<(String, String)>,
    pub(super) names: Vec<String>,
}

impl Board {
    /// The overview shown, or the one a detail view goes back to.
    fn current_overview(&self) -> &View {
        if self.view.is_overview() {
            &self.view
        } else {
            &self.overview
        }
    }

    pub(super) fn next_view(&self) -> View {
        self.current_overview().step(1)
    }

    pub(crate) fn open_overview(&mut self, view: View) {
        if self.in_timeline() {
            self.leave_timeline(view.clone());
        } else {
            self.view = view.clone();
        }
        self.overview = view;
        self.result_shown = false;
        self.result_scroll = 0;
        self.past = 0;
    }

    /// `v` (`step` 1) and `V` (-1).
    pub(super) fn cycle_view(&mut self, step: isize) {
        let next = self.current_overview().step(step);
        let to_list = next == View::List;
        self.open_overview(next);
        // The other views show folded workers too. Reveal the selected one
        // in the list, without changing its number.
        if to_list && let Some(pane) = self.selected {
            self.select(pane);
        }
    }

    /// Header, view strip, then the lens's body: `rows` lines but the
    /// footer's.
    pub(super) fn render_lens(
        &self,
        lens: Lens,
        cols: usize,
        rows: usize,
        now: Instant,
    ) -> Vec<String> {
        let mut lines = self.header(cols, rows, now);
        if rows >= lines.len() + STRIP_MIN_BODY + 2 {
            lines.push(self.view_strip(cols));
        }
        let room = rows.saturating_sub(lines.len() + 1);
        if self.workers().is_empty() && self.lead().is_none() {
            lines.extend(self.empty_lines(cols, room, now));
            return lines;
        }
        lines.extend(
            (lens.spec().render)(self, cols, room, now)
                .into_iter()
                .take(room),
        );
        lines
    }

    /// Every overview's name on one line, the current one in brackets; cut
    /// at either end with `…` around the current one when they do not fit.
    pub(super) fn view_strip(&self, cols: usize) -> String {
        let views: Vec<View> = View::cycle().collect();
        let current = views
            .iter()
            .position(|view| view == self.current_overview())
            .unwrap_or(0);
        let titles: Vec<&str> = views.iter().map(|view| view.title(self.lang)).collect();
        let width = |index: usize| titles[index].width() + 2;
        let budget = cols.saturating_sub(1 + 4);
        let (mut low, mut high) = (current, current);
        let mut used = width(current);
        loop {
            let mut grew = false;
            if high + 1 < views.len() && used + 1 + width(high + 1) <= budget {
                high += 1;
                used += 1 + width(high);
                grew = true;
            }
            if low > 0 && used + 1 + width(low - 1) <= budget {
                low -= 1;
                used += 1 + width(low);
                grew = true;
            }
            if !grew {
                break;
            }
        }
        let mut line = Line::default();
        line.plain(" ");
        if low > 0 {
            line.fg(DIM, "… ");
        }
        for (index, title) in titles.iter().enumerate().take(high + 1).skip(low) {
            if index > low {
                line.plain(" ");
            }
            if index == current {
                line.fg(BLUE, "[").bold(title).fg(BLUE, "]");
            } else {
                line.fg(DIM, &format!(" {title} "));
            }
        }
        if high + 1 < views.len() {
            line.fg(DIM, " …");
        }
        line.finish(cols)
    }

    pub(super) fn views_help(&self, cols: usize) -> ViewsHelp {
        let mut keys = vec![
            (String::new(), String::new()),
            (self.lang.pick("ビュー", "Views").to_string(), String::new()),
        ];
        for lens in Lens::ALL {
            for help in lens.spec().help {
                let what = self.lang.pick(help.ja, help.en);
                keys.push((
                    help.key.to_string(),
                    format!("{}: {what}", lens.title(self.lang)),
                ));
            }
        }
        ViewsHelp {
            keys,
            names: self.view_names(cols),
        }
    }

    /// Every overview's name in order, the current one in brackets, broken
    /// over lines `cols` wide.
    fn view_names(&self, cols: usize) -> Vec<String> {
        let current = self.current_overview();
        let mut lines = Vec::new();
        let mut line = Line::default();
        line.plain("  ");
        for view in View::cycle() {
            let title = view.title(self.lang);
            if line.width > 2 && line.width + 1 + title.width() + 2 > cols {
                lines.push(std::mem::take(&mut line).finish(cols));
                line.plain("  ");
            }
            line.plain(" ");
            if &view == current {
                line.fg(BLUE, "[").bold(title).fg(BLUE, "]");
            } else {
                line.fg(DIM, &format!(" {title} "));
            }
        }
        lines.push(line.finish(cols));
        lines
    }
}

/// The fewest body rows a lens keeps under the view strip; a shorter pane
/// drops the strip.
const STRIP_MIN_BODY: usize = 2;

// ---------------------------------------------------------------------------
// What a lens draws from

/// A worker as a lens draws it: every value comes from its panel, the
/// board's history and the clock.
#[derive(Clone, Copy)]
pub(super) struct Worker<'a> {
    pub(super) board: &'a Board,
    pub(super) panel: &'a Panel,
}

impl<'a> Worker<'a> {
    pub(super) fn pane(self) -> u64 {
        self.panel.pane_id.0
    }

    /// `None` for the orchestrator heading the queue.
    pub(super) fn number(self) -> Option<usize> {
        self.board.numbers.get(&self.pane()).copied()
    }

    /// The number as the rows show it; `◆` for the orchestrator.
    pub(super) fn tag(self) -> String {
        self.number()
            .map_or_else(|| "◆".to_string(), |number| number.to_string())
    }

    pub(super) fn name(self) -> String {
        self.board.name(self.pane())
    }

    pub(super) fn status(self) -> Status {
        Status::of(self.panel)
    }

    pub(super) fn group(self) -> Group {
        self.status().group()
    }

    pub(super) fn selected(self) -> bool {
        self.board.selected == Some(self.pane())
    }

    pub(super) fn mark(self) -> &'static str {
        self.status().mark()
    }

    /// The state's colour; dimmed while the board is offline.
    pub(super) fn color(self) -> Ink {
        self.board.ink(self.status().color())
    }

    /// "承認待ち 5 秒", "作業中 8 秒前に出力", or shorter by `form`.
    pub(super) fn state(self, form: StateForm, now: Instant) -> String {
        self.board.state_text(self.pane(), self.status(), form, now)
    }

    /// `claude`, `codex`, or the process name.
    pub(super) fn kind(self) -> Option<String> {
        Some(worker_kind(self.panel)).filter(|kind| !kind.is_empty())
    }

    pub(super) fn model(self) -> Option<String> {
        model_and_effort(&self.panel.spawn.as_ref()?.argv).0
    }

    pub(super) fn effort(self) -> Option<String> {
        model_and_effort(&self.panel.spawn.as_ref()?.argv).1
    }

    /// How long since its spawn started.
    pub(super) fn elapsed(self, now: Instant) -> Option<Duration> {
        let started = self.panel.spawn.as_ref()?.started_at;
        let unix_now = self.board.unix_now(now)?;
        Some(Duration::from_secs(unix_now.saturating_sub(started)))
    }

    /// Its last word, else the task sent to it, else that it has not
    /// reported yet.
    pub(super) fn detail(self) -> String {
        self.board.card_detail(self.panel)
    }

    pub(super) fn urgency(self) -> Urgency {
        self.board.urgency(self.panel)
    }
}

/// The orchestrator while it needs someone, then every worker in the
/// list's tree order.
pub(super) fn tree_workers(board: &Board) -> Vec<Worker<'_>> {
    board
        .lead()
        .into_iter()
        .chain(board.workers())
        .map(|panel| Worker { board, panel })
        .collect()
}

/// [`tree_workers`], the most urgent first (the queue's order), ties by
/// number.
pub(super) fn urgent_workers(board: &Board) -> Vec<Worker<'_>> {
    let mut workers = tree_workers(board);
    workers.sort_by_key(|worker| {
        let lead = Some(worker.pane()) == board.orchestrator();
        (
            !lead,
            worker.urgency(),
            board.number(worker.pane()),
            worker.pane(),
        )
    });
    workers
}

pub(super) fn panes(workers: &[Worker<'_>]) -> Vec<u64> {
    workers.iter().map(|worker| worker.pane()).collect()
}

/// The selection order of the fan-out and of a lens that keeps the list's.
pub(super) fn tree_order(board: &Board) -> Vec<u64> {
    panes(&tree_workers(board))
}

/// A lens without keys of its own.
pub(super) fn no_keys(_: &mut Board, _: &Key) -> bool {
    false
}

/// "起動から 12 分" ("up 12m").
pub(super) fn elapsed_text(span: Duration, lang: Lang) -> String {
    let span = duration_text(span, lang);
    lang.pick(format!("起動から {span}"), format!("up {span}"))
}

/// The blocks `start..end` of `len` blocks `height` lines high that fit
/// `room` lines with the selected block `at` in view, leaving a line above
/// and below for [`hidden_line`] wherever blocks are hidden.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Window {
    pub(super) start: usize,
    pub(super) end: usize,
}

impl Window {
    pub(super) fn around(len: usize, at: Option<usize>, room: usize, height: usize) -> Self {
        if len * height <= room {
            return Self { start: 0, end: len };
        }
        let at = at.unwrap_or(0).min(len - 1);
        let blocks = |lines: usize| (lines / height).max(1);
        if room < height + 2 {
            let shown = blocks(room);
            let start = (at + 1).saturating_sub(shown);
            return Self {
                start,
                end: (start + shown).min(len),
            };
        }
        let below_only = blocks(room - 1);
        if at < below_only {
            return Self {
                start: 0,
                end: below_only,
            };
        }
        let both = blocks(room - 2);
        let start = at + 1 - both;
        if start + both >= len {
            return Self {
                start: len - below_only,
                end: len,
            };
        }
        Self {
            start,
            end: start + both,
        }
    }
}

impl Window {
    /// Whether the line saying what is hidden above, and the one below, fit
    /// `room` beside the window's blocks; the blocks come first.
    pub(super) fn marks(self, len: usize, room: usize, height: usize) -> (bool, bool) {
        let spare = room.saturating_sub((self.end - self.start) * height);
        let above = self.start > 0 && spare > 0;
        let below = self.end < len && spare > usize::from(above);
        (above, below)
    }
}

/// "↑ あと 3 件 · うち要対応 1": what a window leaves out of `hidden`.
pub(super) fn hidden_line(
    board: &Board,
    arrow: &str,
    hidden: &[Worker<'_>],
    cols: usize,
) -> String {
    let needs = hidden
        .iter()
        .filter(|worker| worker.group() == Group::Needs)
        .count();
    more_line(arrow, (hidden.len(), needs), 0, cols, board.lang)
}

/// `blocks` (one per worker of `workers`, each `height` lines) scrolled
/// into `room` lines to keep the selected worker in view, with a line
/// saying what is hidden above and below.
pub(super) fn scrolled(
    board: &Board,
    workers: &[Worker<'_>],
    blocks: impl Fn(Worker<'_>) -> Vec<String>,
    height: usize,
    cols: usize,
    room: usize,
) -> Vec<String> {
    let at = workers.iter().position(|worker| worker.selected());
    let window = Window::around(workers.len(), at, room, height);
    let (above, below) = window.marks(workers.len(), room, height);
    let mut out = Vec::new();
    if above {
        out.push(hidden_line(board, "↑", &workers[..window.start], cols));
    }
    for worker in &workers[window.start..window.end] {
        out.extend(blocks(*worker));
    }
    if below {
        out.push(hidden_line(board, "↓", &workers[window.end..], cols));
    }
    out.truncate(room);
    out
}

/// One line per worker of `workers`: number, mark, name, state and detail,
/// the selected one marked, scrolled to keep it in view. A lens draws this
/// until it draws something of its own.
pub(super) fn roster(
    board: &Board,
    workers: &[Worker<'_>],
    cols: usize,
    rows: usize,
    now: Instant,
) -> Vec<String> {
    let number_cols = workers
        .iter()
        .map(|worker| worker.tag().width())
        .max()
        .unwrap_or(1);
    let name_cols = workers
        .iter()
        .map(|worker| worker.name().width())
        .max()
        .unwrap_or(0)
        .min(ROSTER_NAME_COLS);
    let line = |worker: Worker<'_>| {
        let color = worker.color();
        let mut line = Line::default();
        line.plain(" ")
            .fg(color, if worker.selected() { "▶ " } else { "  " })
            .plain(&format!("{:>number_cols$} ", worker.tag()))
            .fg(color, worker.mark())
            .plain(" ")
            .plain(&pad(&worker.name(), name_cols))
            .fg(color, &format!("  {}", worker.state(StateForm::Short, now)));
        let room = cols.saturating_sub(line.width + 3);
        if room > 0 {
            line.fg(DIM, &format!(" · {}", fit(&worker.detail(), room)));
        }
        vec![line.finish(cols)]
    };
    scrolled(board, workers, line, 1, cols, rows)
}

const ROSTER_NAME_COLS: usize = 20;

/// `parts` side by side, each `widths[i]` wide and `gap` apart, padded to
/// `cols`; a part shorter than the tallest is filled with blank lines.
pub(super) fn beside(
    parts: &[Vec<String>],
    widths: &[usize],
    gap: usize,
    cols: usize,
) -> Vec<String> {
    let height = parts.iter().map(Vec::len).max().unwrap_or(0);
    let used: usize = widths.iter().sum::<usize>() + gap * widths.len().saturating_sub(1);
    (0..height)
        .map(|row| {
            let mut line = String::new();
            for (index, (part, width)) in parts.iter().zip(widths).enumerate() {
                if index > 0 {
                    line.push_str(&" ".repeat(gap));
                }
                match part.get(row) {
                    Some(text) => line.push_str(text),
                    None => line.push_str(&Line::default().finish(*width)),
                }
            }
            line.push_str(&" ".repeat(cols.saturating_sub(used)));
            line
        })
        .collect()
}

/// A bordered card `cols` wide: `label` on its top border, `body` inside,
/// heavy and in `color` while selected, else light in the border colour.
pub(super) fn card(
    selected: bool,
    color: Ink,
    label: Vec<Piece>,
    body: &[Vec<Piece>],
    cols: usize,
    height: usize,
) -> Vec<String> {
    let (edge, border) = if selected {
        (Edge::Heavy, color)
    } else {
        (Edge::Solid, BORDER)
    };
    let mut frame = Frame::new(edge, border);
    frame.label = label;
    frame.draw(body, cols, height)
}

#[cfg(test)]
pub(super) mod fixture {
    use super::*;
    use noa_ipc::PanelSpawn;

    pub(in super::super) fn panel(id: u64, parent: Option<u64>, label: &str, state: &str) -> Panel {
        serde_json::from_value(serde_json::json!({
            "windowGroupId": "1", "windowId": "1", "paneId": id.to_string(),
            "parentPaneId": parent.map(|id| id.to_string()),
            "name": label, "label": label, "cwd": "/repo", "busy": false,
            "attention": false, "preview": [],
            "agent": {"kind": "claude", "state": state, "seq": 1}
        }))
        .unwrap()
    }

    pub(in super::super) fn spawned(mut panel: Panel, argv: &[&str], started_at: u64) -> Panel {
        panel.spawn = Some(PanelSpawn {
            argv: argv.iter().map(|arg| arg.to_string()).collect(),
            started_at,
        });
        panel
    }

    const STATES: [&str; 5] = ["running", "permission", "finished", "input", "error"];

    /// An orchestrator (pane 1) and `workers` workers (panes 2…), their
    /// states in turn running, permission, finished, input and error.
    pub(in super::super) fn board(workers: usize) -> Board {
        let mut panels = vec![panel(1, None, "lead", "running")];
        panels.extend((0..workers).map(|index| {
            let id = index as u64 + 2;
            panel(id, Some(1), &format!("w{id}"), STATES[index % STATES.len()])
        }));
        let mut board = Board::new(Some(1), Some(99));
        board.update(panels, Instant::now());
        board
    }

    pub(in super::super) fn plain(line: &str) -> String {
        let mut text = String::new();
        let mut chars = line.chars();
        while let Some(ch) = chars.next() {
            if ch == '\x1b' {
                for ch in chars.by_ref() {
                    if ch.is_ascii_alphabetic() {
                        break;
                    }
                }
            } else {
                text.push(ch);
            }
        }
        text
    }

    pub(in super::super) fn screen(board: &Board, cols: usize, rows: usize) -> String {
        board
            .render(cols, rows, Instant::now())
            .iter()
            .map(|line| plain(line))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// `lens` with 0, 1 and 20 workers at 80×24 and 200×60 (and a few
    /// cramped sizes), in both languages, with a selection at the end of
    /// its order: `rows` lines, each exactly `cols` wide.
    pub(in super::super) fn assert_renders(lens: Lens) {
        for workers in [0, 1, 20] {
            let mut board = board(workers);
            board.open_overview(View::Lens(lens));
            if let Some(&last) = board.picks().last() {
                board.select(last);
            }
            for lang in [Lang::Ja, Lang::En] {
                board.lang = lang;
                for (cols, rows) in [(80, 24), (200, 60), (24, 6), (40, 10), (120, 13)] {
                    let lines = board.render(cols, rows, Instant::now());
                    assert_eq!(lines.len(), rows, "{lens:?} {workers} {cols}x{rows}");
                    for line in &lines {
                        assert_eq!(
                            plain(line).width(),
                            cols,
                            "{lens:?} {workers} workers {cols}x{rows}: {line:?}"
                        );
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fixture::*;
    use super::*;

    #[test]
    fn v_walks_every_view_in_order_and_wraps() {
        let mut board = board(3);
        let order: Vec<View> = View::cycle().collect();
        assert_eq!(order.len(), 12);
        assert_eq!(
            order[..3],
            [View::List, View::Workflow, View::Lens(Lens::Mission)]
        );
        assert_eq!(order[11], View::Lens(Lens::Dag));
        for expected in order.iter().skip(1).chain([&View::List]) {
            board.key(Key::Char('v'));
            assert_eq!(&board.view, expected);
        }
        for expected in order.iter().rev() {
            board.key(Key::Char('V'));
            assert_eq!(&board.view, expected);
        }
    }

    #[test]
    fn every_lens_takes_the_overview_keys() {
        for lens in Lens::ALL {
            let mut board = board(3);
            board.open_overview(View::Lens(lens));
            board.select(3);
            board.key(Key::Enter);
            assert_eq!(board.view, View::Detail(3), "{lens:?}");
            board.key(Key::Esc);
            assert_eq!(board.view, View::Lens(lens), "{lens:?}");
            assert_eq!(board.key(Key::Char('g')), Some(Action::Focus(3)));
            board.select(2);
            let digit = char::from_digit(board.number(3) as u32, 10).unwrap();
            board.key(Key::Char(digit));
            assert_eq!(board.selected, Some(3), "{lens:?}");
            board.key(Key::Char('n'));
            assert!(board.selected.is_some());
            board.key(Key::Esc);
            assert_eq!(board.view, View::List, "{lens:?}");
            assert_eq!(board.overview, View::List);
        }
    }

    #[test]
    fn the_selection_survives_switching_views() {
        let mut board = board(6);
        board.select(5);
        for _ in 0..24 {
            board.key(Key::Char('v'));
            assert_eq!(board.selected, Some(5), "{:?}", board.view);
        }
        board.key(Key::Char('V'));
        board.key(Key::Enter);
        assert_eq!(board.view, View::Detail(5));
        board.key(Key::Char('v'));
        assert_eq!(board.view, View::List);
        assert_eq!(board.selected, Some(5));
    }

    #[test]
    fn view_names_parse_with_their_alias() {
        assert_eq!(View::from_cli("list"), Some(View::List));
        assert_eq!(View::from_cli("fan-out"), Some(View::Workflow));
        assert_eq!(View::from_cli("workflow"), Some(View::Workflow));
        for lens in Lens::ALL {
            assert_eq!(View::from_cli(lens.cli()), Some(View::Lens(lens)));
        }
        assert_eq!(View::from_cli("Mission"), None);
        assert_eq!(View::from_cli("flow"), None);
        assert!(View::cli_names().contains("fan-out (workflow)"));
        assert!(View::cli_names().ends_with("metro, dag"));
    }

    #[test]
    fn the_strip_keeps_the_current_view_in_a_narrow_pane() {
        let mut board = board(1);
        board.lang = Lang::En;
        board.open_overview(View::Lens(Lens::Dag));
        let wide = plain(&board.view_strip(200));
        assert!(wide.contains("List") && wide.contains("[DAG]"), "{wide}");
        assert!(!wide.contains('…'));
        for cols in [24, 40, 60, 80] {
            let strip = plain(&board.view_strip(cols));
            assert_eq!(strip.width(), cols);
            assert!(strip.contains("[DAG]"), "{cols}: {strip}");
            assert!(strip.contains('…'), "{cols}: {strip}");
        }
        board.open_overview(View::Lens(Lens::Orbit));
        let strip = plain(&board.view_strip(60));
        assert!(strip.contains("[Orbit]"), "{strip}");
        assert!(
            strip.starts_with(" … ") && strip.trim_end().ends_with('…'),
            "{strip}"
        );
    }

    #[test]
    fn lens_views_show_the_strip_and_the_footer_names_the_next_view() {
        let mut board = board(2);
        board.lang = Lang::En;
        board.open_overview(View::Lens(Lens::Mission));
        let text = screen(&board, 120, 30);
        assert!(text.contains("[Mission]"), "{text}");
        assert!(text.contains("NOA / MISSION"), "{text}");
        let footer = text.lines().last().unwrap().to_string();
        assert!(footer.contains("v Kanban"), "{footer}");
        board.open_overview(View::List);
        let text = screen(&board, 120, 30);
        assert!(!text.contains("[List]"), "{text}");
        assert!(text.lines().last().unwrap().contains("v Fan-out"));
        board.open_overview(View::Lens(Lens::Dag));
        assert!(
            screen(&board, 120, 30)
                .lines()
                .last()
                .unwrap()
                .contains("v List")
        );
    }

    #[test]
    fn the_help_lists_the_views_and_their_keys() {
        let mut board = board(1);
        board.lang = Lang::En;
        board.open_overview(View::Lens(Lens::Kanban));
        board.key(Key::Char('?'));
        screen(&board, 200, 30);
        for _ in 0..80 {
            board.key(Key::Char('j'));
        }
        let text = screen(&board, 200, 30);
        assert!(text.contains("[Kanban]"), "{text}");
        assert!(
            text.contains("Kanban: previous / next non-empty column"),
            "{text}"
        );
    }

    #[test]
    fn a_window_keeps_the_selection_with_room_for_what_it_hides() {
        assert_eq!(
            Window::around(3, Some(2), 10, 1),
            Window { start: 0, end: 3 }
        );
        assert_eq!(
            Window::around(10, Some(0), 5, 1),
            Window { start: 0, end: 4 }
        );
        assert_eq!(
            Window::around(10, Some(5), 5, 1),
            Window { start: 3, end: 6 }
        );
        assert_eq!(
            Window::around(10, Some(9), 5, 1),
            Window { start: 6, end: 10 }
        );
        assert_eq!(
            Window::around(10, Some(9), 2, 1),
            Window { start: 8, end: 10 }
        );
        assert_eq!(
            Window::around(10, Some(4), 14, 6),
            Window { start: 3, end: 5 }
        );
        assert_eq!(
            Window::around(10, Some(4), 5, 6),
            Window { start: 4, end: 5 }
        );
        for len in 1..12 {
            for at in 0..len {
                for height in [1, 4, 6] {
                    for room in height + 2..20 {
                        let window = Window::around(len, Some(at), room, height);
                        assert!(window.start <= at && at < window.end);
                        let marks = usize::from(window.start > 0) + usize::from(window.end < len);
                        let lines = (window.end - window.start) * height + marks;
                        assert!(lines <= room, "{len} {at} {room} {height}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_room_too_low_for_the_hidden_lines_keeps_the_selected_block_whole() {
        let mut board = board(20);
        board.open_overview(View::Lens(Lens::Signal));
        let panes = panes(&tree_workers(&board));
        for height in [3, 4, 6] {
            for room in height..height + 2 {
                for &pane in &panes {
                    board.select(pane);
                    let workers = tree_workers(&board);
                    let block = |worker: Worker<'_>| -> Vec<String> {
                        (0..height)
                            .map(|row| format!("<{}:{row}>", worker.pane()))
                            .collect()
                    };
                    let drawn = scrolled(&board, &workers, block, height, 80, room).join("");
                    for row in 0..height {
                        assert!(
                            drawn.contains(&format!("<{pane}:{row}>")),
                            "pane {pane} row {row} of {height} in {room}: {drawn}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_panel_without_spawn_has_no_model_effort_or_elapsed() {
        let mut board = board(0);
        let lead = panel(1, None, "lead", "running");
        let bare = panel(2, Some(1), "bare", "running");
        let full = spawned(
            panel(3, Some(1), "full", "running"),
            &["claude", "--model", "opus", "--effort", "high"],
            1_000,
        );
        let now = Instant::now();
        board.update(vec![lead, bare, full], now);
        board.wall = Some((1_000 + 12 * 60, now));
        let workers = tree_workers(&board);
        let bare = workers.iter().find(|worker| worker.pane() == 2).unwrap();
        assert_eq!(
            (bare.model(), bare.effort(), bare.elapsed(now)),
            (None, None, None)
        );
        let full = workers.iter().find(|worker| worker.pane() == 3).unwrap();
        assert_eq!(full.model().as_deref(), Some("opus"));
        assert_eq!(full.effort().as_deref(), Some("high"));
        assert_eq!(full.elapsed(now), Some(Duration::from_secs(12 * 60)));
    }
}
