//! Kanban: a column each for the workers waiting on a person, those at
//! work and those done, every worker in the column its state puts it in.

use super::*;

pub(super) const SPEC: Spec = Spec {
    render,
    order,
    key,
    help: &[LensKey {
        key: "[ ]",
        ja: "前 / 次の空でない列へ(j/k は列ごとに順に進む)",
        en: "previous / next non-empty column (j/k walk one column after another)",
    }],
};

/// Below this width per column, one column is shown at a time.
const COLUMN_MIN_COLS: usize = 22;
const COLUMN_GAP: usize = 1;
const CARD_BODY: usize = 2;
const CARD_ROWS: usize = CARD_BODY + 2;
/// The column's title and the rule under it.
const HEAD_ROWS: usize = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Column {
    Waiting,
    Running,
    Done,
}

impl Column {
    const ALL: [Self; 3] = [Self::Waiting, Self::Running, Self::Done];

    pub(super) fn of(group: Group) -> Self {
        match group {
            Group::Needs => Self::Waiting,
            Group::Working => Self::Running,
            Group::Done | Group::Exited => Self::Done,
        }
    }

    fn title(self, lang: Lang) -> &'static str {
        match self {
            Self::Waiting => lang.pick("対応待ち", "WAITING"),
            Self::Running => lang.pick("作業中", "RUNNING"),
            Self::Done => lang.pick("完了", "DONE"),
        }
    }

    fn group(self) -> Group {
        match self {
            Self::Waiting => Group::Needs,
            Self::Running => Group::Working,
            Self::Done => Group::Done,
        }
    }
}

/// The workers of each column, most urgent first.
pub(super) fn columns(board: &Board) -> [Vec<Worker<'_>>; 3] {
    let workers = urgent_workers(board);
    Column::ALL.map(|column| {
        workers
            .iter()
            .copied()
            .filter(|worker| Column::of(worker.group()) == column)
            .collect()
    })
}

/// Down each column in turn.
fn order(board: &Board) -> Vec<u64> {
    columns(board)
        .iter()
        .flat_map(|column| panes(column))
        .collect()
}

/// `[` / `]`: the first worker of the previous / next column that has one.
fn key(board: &mut Board, key: &Key) -> bool {
    let forward = match key {
        Key::Char('[') => false,
        Key::Char(']') => true,
        _ => return false,
    };
    let firsts: Vec<Option<u64>> = columns(board)
        .iter()
        .map(|column| column.first().map(|worker| worker.pane()))
        .collect();
    let current = selected_column(board);
    let candidates: Vec<usize> = match (current, forward) {
        (Some(at), true) => (at + 1..firsts.len()).collect(),
        (Some(at), false) => (0..at).rev().collect(),
        (None, true) => (0..firsts.len()).collect(),
        (None, false) => (0..firsts.len()).rev().collect(),
    };
    if let Some(pane) = candidates.into_iter().find_map(|index| firsts[index]) {
        board.select(pane);
    }
    true
}

/// The column the selected worker is in.
fn selected_column(board: &Board) -> Option<usize> {
    columns(board)
        .iter()
        .position(|column| column.iter().any(|worker| worker.selected()))
}

fn render(board: &Board, cols: usize, rows: usize, now: Instant) -> Vec<String> {
    let columns = columns(board);
    if cols >= 3 * COLUMN_MIN_COLS + 2 * COLUMN_GAP {
        let width = (cols - 2 * COLUMN_GAP) / 3;
        let widths = [width, width, cols - 2 * COLUMN_GAP - 2 * width];
        let drawn: Vec<Vec<String>> = Column::ALL
            .iter()
            .zip(&columns)
            .zip(widths)
            .map(|((column, workers), width)| {
                let mut lines = head(board, *column, workers.len(), width);
                lines.extend(body(
                    board,
                    workers,
                    width,
                    rows.saturating_sub(HEAD_ROWS),
                    now,
                ));
                lines
            })
            .collect();
        return beside(&drawn, &widths, COLUMN_GAP, cols);
    }
    // One column at a time: the selected worker's, else the first with
    // workers; its title among the others' says which.
    let shown = selected_column(board)
        .or_else(|| columns.iter().position(|workers| !workers.is_empty()))
        .unwrap_or(0);
    let mut tabs = Line::default();
    for (index, (column, workers)) in Column::ALL.iter().zip(&columns).enumerate() {
        let title = format!("{} ({})", column.title(board.lang), workers.len());
        tabs.plain(" ");
        if index == shown {
            tabs.fg(board.ink(column.group().color()), &format!("[{title}]"));
        } else {
            tabs.fg(DIM, &format!(" {title} "));
        }
    }
    let mut lines = vec![tabs.finish(cols), rule(board, Column::ALL[shown], cols)];
    lines.extend(body(
        board,
        &columns[shown],
        cols,
        rows.saturating_sub(HEAD_ROWS),
        now,
    ));
    lines
}

/// `TITLE (count)` over a rule in the column's colour.
fn head(board: &Board, column: Column, count: usize, cols: usize) -> Vec<String> {
    let color = board.ink(column.group().color());
    let mut title = Line::default();
    title
        .plain(" ")
        .fg(color, &format!("{} ", column.group().mark()))
        .bold(&fit(column.title(board.lang), cols.saturating_sub(10)))
        .fg(DIM, &format!(" ({count})"));
    vec![title.finish(cols), rule(board, column, cols)]
}

fn rule(board: &Board, column: Column, cols: usize) -> String {
    let mut line = Line::default();
    line.fg(board.ink(column.group().color()), &"─".repeat(cols));
    line.finish(cols)
}

/// The column's cards, scrolled to the selected one, or one line each
/// where a card does not fit.
fn body(
    board: &Board,
    workers: &[Worker<'_>],
    cols: usize,
    room: usize,
    now: Instant,
) -> Vec<String> {
    if room < CARD_ROWS {
        return roster(board, workers, cols, room, now);
    }
    scrolled(
        board,
        workers,
        |worker| kanban_card(worker, cols, now),
        CARD_ROWS,
        cols,
        room,
    )
}

/// Number and name, then the mark, state and what it last said; an exited
/// worker's card is dimmed.
fn kanban_card(worker: Worker<'_>, cols: usize, now: Instant) -> Vec<String> {
    let exited = worker.group() == Group::Exited;
    let color = if exited { DIM } else { worker.color() };
    let selected = worker.selected();
    let name = format!(
        "{}{} {}",
        if selected { "▶ " } else { "" },
        worker.tag(),
        worker.name()
    );
    let body = [
        vec![if exited {
            (Some(DIM), name)
        } else {
            (None, name)
        }],
        vec![
            (
                Some(color),
                format!("{} {}", worker.mark(), worker.state(StateForm::Short, now)),
            ),
            (Some(DIM), format!(" · {}", worker.detail())),
        ],
    ];
    card(selected, color, Vec::new(), &body, cols, CARD_BODY)
}

#[cfg(test)]
mod tests {
    use super::super::fixture::*;
    use super::*;

    #[test]
    fn renders_every_line_at_the_pane_width() {
        assert_renders(Lens::Kanban);
    }

    fn column_of(board: &Board, pane: u64) -> Option<Column> {
        Column::ALL
            .into_iter()
            .zip(columns(board))
            .find(|(_, workers)| workers.iter().any(|worker| worker.pane() == pane))
            .map(|(column, _)| column)
    }

    #[test]
    fn a_worker_moves_column_when_its_state_changes() {
        let mut board = board(0);
        let lead = panel(1, None, "lead", "running");
        let worker = |state: &str| panel(2, Some(1), "mover", state);
        board.update(vec![lead.clone(), worker("running")], Instant::now());
        assert_eq!(column_of(&board, 2), Some(Column::Running));
        board.update(vec![lead.clone(), worker("permission")], Instant::now());
        assert_eq!(column_of(&board, 2), Some(Column::Waiting));
        board.update(vec![lead.clone(), worker("finished")], Instant::now());
        assert_eq!(column_of(&board, 2), Some(Column::Done));
        let mut exited = worker("running");
        exited.exit = Some(noa_ipc::PanelExit { code: Some(0) });
        board.update(vec![lead, exited], Instant::now());
        assert_eq!(column_of(&board, 2), Some(Column::Done));
    }

    #[test]
    fn columns_are_headed_by_their_title_and_count() {
        let mut board = board(6);
        board.lang = Lang::En;
        board.open_overview(View::Lens(Lens::Kanban));
        let text = screen(&board, 120, 40);
        let heads = text.lines().nth(4).unwrap();
        assert!(heads.contains("WAITING (3)"), "{text}");
        assert!(heads.contains("RUNNING (2)"), "{text}");
        assert!(heads.contains("DONE (1)"), "{text}");
        let waiting = heads.find("WAITING").unwrap();
        let running = heads.find("RUNNING").unwrap();
        assert!(waiting < running);
    }

    #[test]
    fn j_walks_down_each_column_and_brackets_jump_columns() {
        let mut board = board(6);
        board.open_overview(View::Lens(Lens::Kanban));
        let order = board.picks();
        let columns: Vec<Option<Column>> =
            order.iter().map(|pane| column_of(&board, *pane)).collect();
        let mut sorted = columns.clone();
        sorted.sort_by_key(|column| column.map(|column| column as usize));
        assert_eq!(columns, sorted);
        assert_eq!(
            column_of(&board, board.selected.unwrap()),
            Some(Column::Waiting)
        );
        board.key(Key::Char(']'));
        assert_eq!(
            column_of(&board, board.selected.unwrap()),
            Some(Column::Running)
        );
        board.key(Key::Char(']'));
        assert_eq!(
            column_of(&board, board.selected.unwrap()),
            Some(Column::Done)
        );
        board.key(Key::Char(']'));
        assert_eq!(
            column_of(&board, board.selected.unwrap()),
            Some(Column::Done)
        );
        board.key(Key::Char('['));
        assert_eq!(
            column_of(&board, board.selected.unwrap()),
            Some(Column::Running)
        );
        board.key(Key::Char('k'));
        assert_eq!(
            column_of(&board, board.selected.unwrap()),
            Some(Column::Waiting)
        );
        assert_eq!(board.view, View::Lens(Lens::Kanban));
    }

    #[test]
    fn brackets_skip_an_empty_column() {
        let mut board = Board::new(Some(1), Some(99));
        board.update(
            vec![
                panel(1, None, "lead", "running"),
                panel(2, Some(1), "waits", "permission"),
                panel(3, Some(1), "done", "finished"),
            ],
            Instant::now(),
        );
        board.open_overview(View::Lens(Lens::Kanban));
        board.select(2);
        board.key(Key::Char(']'));
        assert_eq!(board.selected, Some(3));
        board.key(Key::Char('['));
        assert_eq!(board.selected, Some(2));
    }

    #[test]
    fn a_tall_column_scrolls_to_the_selection_and_counts_the_rest() {
        let mut board = Board::new(Some(1), Some(99));
        let mut panels = vec![panel(1, None, "lead", "running")];
        panels.extend((2..14).map(|id| panel(id, Some(1), &format!("run{id}"), "running")));
        board.update(panels, Instant::now());
        board.lang = Lang::En;
        board.open_overview(View::Lens(Lens::Kanban));
        let last = *board.picks().last().unwrap();
        board.select(last);
        let text = screen(&board, 120, 24);
        assert!(
            text.contains(&format!("▶ {} {}", board.number(last), board.name(last))),
            "{text}"
        );
        assert!(text.contains("↑"), "{text}");
        board.select(board.picks()[0]);
        let text = screen(&board, 120, 24);
        assert!(text.contains("↓"), "{text}");
    }

    #[test]
    fn a_narrow_pane_shows_the_selected_column_alone() {
        let mut board = board(6);
        board.lang = Lang::En;
        board.open_overview(View::Lens(Lens::Kanban));
        let running = board
            .picks()
            .into_iter()
            .find(|pane| column_of(&board, *pane) == Some(Column::Running))
            .unwrap();
        board.select(running);
        let text = screen(&board, 60, 24);
        assert!(text.contains("[RUNNING (2)]"), "{text}");
        assert!(text.contains(&board.name(running)), "{text}");
    }
}
