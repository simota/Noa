//! Mission Control: how many workers run, wait and are done, over a grid
//! of status cards, those that need a person first.

use super::*;

pub(super) const SPEC: Spec = Spec {
    render,
    order,
    key: no_keys,
    help: &[],
};

const CARD_MIN_COLS: usize = 26;
const CARD_GAP: usize = 1;
const CARD_BODY: usize = 4;
const CARD_ROWS: usize = CARD_BODY + 2;
const TILE_MIN_COLS: usize = 14;
const TILE_ROWS: usize = 3;

fn order(board: &Board) -> Vec<u64> {
    panes(&urgent_workers(board))
}

/// How many cards a row holds in a pane `cols` wide.
pub(super) fn columns(cols: usize) -> usize {
    ((cols + CARD_GAP) / (CARD_MIN_COLS + CARD_GAP)).max(1)
}

fn render(board: &Board, cols: usize, rows: usize, now: Instant) -> Vec<String> {
    let workers = urgent_workers(board);
    let tiles = cols >= 3 * TILE_MIN_COLS + 2 && rows >= TILE_ROWS + CARD_ROWS;
    let mut out = counters(board, &workers, cols, tiles);
    let room = rows.saturating_sub(out.len());
    if room < CARD_ROWS {
        out.extend(roster(board, &workers, cols, room, now));
    } else {
        out.extend(grid(board, &workers, cols, room, now));
    }
    out
}

/// RUNNING, WAITING and DONE with their counts: three framed tiles, or one
/// line where the pane is short or narrow.
fn counters(board: &Board, workers: &[Worker<'_>], cols: usize, tiles: bool) -> Vec<String> {
    let count = |groups: &[Group]| {
        workers
            .iter()
            .filter(|worker| groups.contains(&worker.group()))
            .count()
    };
    let lang = board.lang;
    let counts = [
        (
            lang.pick("作業中", "RUNNING"),
            Group::Working,
            count(&[Group::Working]),
        ),
        (
            lang.pick("対応待ち", "WAITING"),
            Group::Needs,
            count(&[Group::Needs]),
        ),
        (
            lang.pick("完了", "DONE"),
            Group::Done,
            count(&[Group::Done, Group::Exited]),
        ),
    ];
    let color = |group: Group, n: usize| {
        if n == 0 {
            BORDER
        } else {
            board.ink(group.color())
        }
    };
    if !tiles {
        let mut line = Line::default();
        for (title, group, n) in counts {
            let color = color(group, n);
            line.plain(" ")
                .fg(color, &format!("{} {title} ", group.mark()))
                .bold(&n.to_string())
                .plain("  ");
        }
        return vec![line.finish(cols)];
    }
    let width = (cols - 2) / 3;
    let drawn: Vec<Vec<String>> = counts
        .iter()
        .map(|(title, group, n)| {
            let color = color(*group, *n);
            let mut frame = Frame::new(Edge::Solid, color);
            frame.label = vec![(Some(color), format!("{} {title}", group.mark()))];
            frame.centred = true;
            frame.draw(&[vec![(Some(color), n.to_string())]], width, 1)
        })
        .collect();
    beside(&drawn, &[width; 3], 1, cols)
}

/// One card per worker, as many to a row as fit, scrolled by rows of cards
/// to keep the selected one in view.
fn grid(
    board: &Board,
    workers: &[Worker<'_>],
    cols: usize,
    room: usize,
    now: Instant,
) -> Vec<String> {
    let per_row = columns(cols);
    let card_cols = (cols - CARD_GAP * (per_row - 1)) / per_row;
    let rows: Vec<&[Worker<'_>]> = workers.chunks(per_row).collect();
    let at = workers
        .iter()
        .position(|worker| worker.selected())
        .map(|index| index / per_row);
    let window = Window::around(rows.len(), at, room, CARD_ROWS);
    let (above, below) = window.marks(rows.len(), room, CARD_ROWS);
    let mut out = Vec::new();
    if above {
        let hidden = &workers[..window.start * per_row];
        out.push(hidden_line(board, "↑", hidden, cols));
    }
    for row in &rows[window.start..window.end] {
        let drawn: Vec<Vec<String>> = row
            .iter()
            .map(|worker| status_card(*worker, card_cols, now))
            .collect();
        out.extend(beside(&drawn, &vec![card_cols; row.len()], CARD_GAP, cols));
    }
    if below {
        let hidden = &workers[(window.end * per_row).min(workers.len())..];
        out.push(hidden_line(board, "↓", hidden, cols));
    }
    out
}

/// Number and name on the border; inside, what runs it, its state, what
/// it is on and how long since it started, each only when known.
fn status_card(worker: Worker<'_>, cols: usize, now: Instant) -> Vec<String> {
    let lang = worker.board.lang;
    let color = worker.color();
    let selected = worker.selected();
    let facts = worker
        .kind()
        .into_iter()
        .chain(worker.model())
        .chain(
            worker
                .effort()
                .map(|effort| lang.pick(format!("推論量 {effort}"), format!("effort {effort}"))),
        )
        .collect::<Vec<_>>()
        .join(" · ");
    let elapsed = worker
        .elapsed(now)
        .map(|span| elapsed_text(span, lang))
        .unwrap_or_default();
    let label = vec![(
        Some(color),
        format!(
            "{}{} {}",
            if selected { "▶ " } else { "" },
            worker.tag(),
            worker.name()
        ),
    )];
    let body = [
        vec![(Some(DIM), facts)],
        vec![(
            Some(color),
            format!("{} {}", worker.mark(), worker.state(StateForm::Full, now)),
        )],
        vec![(Some(DIM), worker.detail())],
        vec![(Some(DIM), elapsed)],
    ];
    card(selected, color, label, &body, cols, CARD_BODY)
}

#[cfg(test)]
mod tests {
    use super::super::fixture::*;
    use super::*;

    #[test]
    fn renders_every_line_at_the_pane_width() {
        assert_renders(Lens::Mission);
    }

    #[test]
    fn a_room_of_one_card_row_draws_the_selected_card_whole() {
        let mut board = board(20);
        board.open_overview(View::Lens(Lens::Mission));
        let per_row = columns(80);
        let last = urgent_workers(&board).last().unwrap().pane();
        board.select(last);
        let workers = urgent_workers(&board);
        assert!(workers.len() > per_row);
        for room in CARD_ROWS..CARD_ROWS + 2 {
            let drawn = grid(&board, &workers, 80, room, Instant::now());
            assert!(drawn.len() <= room, "{room}: {} lines", drawn.len());
            let text: Vec<String> = drawn.iter().map(|line| plain(line)).collect();
            assert!(text.iter().any(|line| line.contains('┏')), "{text:#?}");
            assert!(text.iter().any(|line| line.contains('┗')), "{text:#?}");
        }
    }

    #[test]
    fn a_worker_awaiting_approval_comes_before_one_at_work() {
        let mut board = Board::new(Some(1), Some(99));
        board.update(
            vec![
                panel(1, None, "lead", "running"),
                panel(2, Some(1), "builder", "running"),
                panel(3, Some(1), "asker", "permission"),
            ],
            Instant::now(),
        );
        assert_eq!(order(&board), [3, 2]);
        board.open_overview(View::Lens(Lens::Mission));
        board.lang = Lang::En;
        let text = screen(&board, 80, 30);
        let asker = text.find("asker").unwrap();
        let builder = text.find("builder").unwrap();
        assert!(asker < builder, "{text}");
        assert_eq!(board.selected, Some(3));
        board.key(Key::Char('j'));
        assert_eq!(board.selected, Some(2));
        board.key(Key::Char('k'));
        assert_eq!(board.selected, Some(3));
    }

    #[test]
    fn the_column_count_follows_the_width() {
        assert_eq!(columns(24), 1);
        assert_eq!(columns(52), 1);
        assert_eq!(columns(53), 2);
        assert_eq!(columns(80), 3);
        assert_eq!(columns(200), 7);
        let mut board = board(4);
        board.open_overview(View::Lens(Lens::Mission));
        let top_row = |cols: usize| {
            screen(&board, cols, 40)
                .lines()
                .find(|line| line.contains("w2"))
                .map(|line| line.matches(['┌', '┏']).count())
                .unwrap()
        };
        assert_eq!(top_row(53), 2);
        assert_eq!(top_row(120), 4);
    }

    #[test]
    fn counters_count_running_waiting_and_done() {
        let mut board = board(6);
        board.lang = Lang::En;
        board.open_overview(View::Lens(Lens::Mission));
        let text = screen(&board, 120, 40);
        let tiles: Vec<&str> = text.lines().skip(4).take(3).collect();
        assert!(tiles[0].contains("● RUNNING"), "{text}");
        assert!(tiles[0].contains("! WAITING"), "{text}");
        assert!(tiles[0].contains("✓ DONE"), "{text}");
        let counts: Vec<&str> = tiles[1]
            .split_whitespace()
            .filter(|word| *word != "│")
            .collect();
        assert_eq!(counts, ["2", "3", "1"], "{text}");
    }

    #[test]
    fn a_card_says_only_what_is_known() {
        let mut board = Board::new(Some(1), Some(99));
        let now = Instant::now();
        board.update(
            vec![
                panel(1, None, "lead", "running"),
                panel(2, Some(1), "bare", "running"),
                spawned(
                    panel(3, Some(1), "full", "running"),
                    &["claude", "--model", "opus", "--effort", "high"],
                    1_000,
                ),
            ],
            now,
        );
        board.wall = Some((1_000 + 12 * 60, now));
        board.lang = Lang::En;
        let workers = tree_workers(&board);
        let card_text = |pane: u64| {
            let worker = workers.iter().find(|worker| worker.pane() == pane).unwrap();
            status_card(*worker, 40, now)
                .iter()
                .map(|line| plain(line))
                .collect::<Vec<_>>()
                .join("\n")
        };
        let full = card_text(3);
        assert!(full.contains("claude · opus · effort high"), "{full}");
        assert!(full.contains("up 12m"), "{full}");
        let bare = card_text(2);
        assert!(bare.contains("claude"), "{bare}");
        assert!(!bare.contains("·"), "{bare}");
        assert!(!bare.contains("up "), "{bare}");
        assert!(bare.contains("no report yet"), "{bare}");
    }

    #[test]
    fn the_grid_scrolls_to_the_selected_card() {
        let mut board = board(20);
        board.open_overview(View::Lens(Lens::Mission));
        let last = *board.picks().last().unwrap();
        board.select(last);
        let name = board.name(last);
        let text = screen(&board, 80, 24);
        assert!(
            text.contains(&format!("▶ {} {name}", board.number(last))),
            "{text}"
        );
        assert!(text.contains('↑'), "{text}");
    }
}
