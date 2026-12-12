//! The dependency graph: the orchestrator, its workers and theirs as boxes
//! in layers from left to right, joined by the only links the board knows:
//! who spawned whom (`Panel.parentPaneId`) and which worker `+ctl retry`
//! started in another's place (the journal's `retryOf`).

use super::orbit::{Canvas, Paint};
use super::*;

pub(super) const SPEC: Spec = Spec {
    render,
    order: tree_order,
    key: no_keys,
    help: &[],
};

/// The legend above the graph and the per-layer counts under it.
const CHROME_ROWS: usize = 2;
const BOX_ROWS: usize = 4;
const ROW_GAP: usize = 1;
/// Columns between two layers' boxes, the links' lanes in them.
const LAYER_GAP: usize = 6;
const SPAWN_LANE: usize = 2;
const RETRY_LANE: usize = 4;
/// A box's inner rows a spawn link and a retry link leave and enter by.
const SPAWN_PORT: usize = 1;
const RETRY_PORT: usize = 2;
const BOX_MIN_COLS: usize = 18;
const BOX_MAX_COLS: usize = 30;
const MARGIN: usize = 1;

const UP: u8 = 1;
const DOWN: u8 = 2;
const LEFT: u8 = 4;
const RIGHT: u8 = 8;

/// A box: the orchestrator (`worker` is `None` while its pane is not
/// listed) or a worker, the boxes it came from, and where it is drawn.
struct Vertex<'a> {
    pane: u64,
    worker: Option<Worker<'a>>,
    /// The box of the pane that spawned it.
    parent: Option<usize>,
    /// The box of the worker it was started again in place of.
    retry_of: Option<usize>,
    layer: usize,
    slot: usize,
}

impl Vertex<'_> {
    fn selected(&self, board: &Board) -> bool {
        board.selected == Some(self.pane)
    }

    fn color(&self, board: &Board) -> Ink {
        self.worker
            .map_or(DIM, |worker| board.ink(worker.status().color()))
    }
}

/// The orchestrator, then every worker in the board's tree order, each
/// in its layer and slot (its row of boxes).
fn graph(board: &Board) -> Vec<Vertex<'_>> {
    let lead = board.orchestrator().map(|pane| Vertex {
        pane,
        worker: board.panel(pane).map(|panel| Worker { board, panel }),
        parent: None,
        retry_of: None,
        layer: 0,
        slot: 0,
    });
    let mut vertices: Vec<Vertex<'_>> = lead
        .into_iter()
        .chain(board.tree().into_iter().map(|node| Vertex {
            pane: node.panel.pane_id.0,
            worker: Some(Worker {
                board,
                panel: node.panel,
            }),
            parent: None,
            retry_of: None,
            layer: 0,
            slot: 0,
        }))
        .collect();
    let index: HashMap<u64, usize> = vertices
        .iter()
        .enumerate()
        .map(|(at, vertex)| (vertex.pane, at))
        .collect();
    for (at, vertex) in vertices.iter_mut().enumerate() {
        let other = |pane: u64| index.get(&pane).copied().filter(|&found| found != at);
        vertex.parent = vertex
            .worker
            .and_then(|worker| worker.panel.parent_pane_id)
            .and_then(|parent| other(parent.0));
        vertex.retry_of = board
            .insight
            .traffic(vertex.pane)
            .and_then(|traffic| traffic.retry_of)
            .and_then(other);
    }
    layer(&mut vertices);
    slot(&mut vertices);
    vertices
}

/// Each box one layer right of every box it came from. A loop in what the
/// journal says stops growing after as many rounds as there are boxes.
fn layer(vertices: &mut [Vertex<'_>]) {
    for _ in 0..vertices.len() {
        let mut moved = false;
        for at in 0..vertices.len() {
            let want = [vertices[at].parent, vertices[at].retry_of]
                .into_iter()
                .flatten()
                .map(|from| vertices[from].layer + 1)
                .max()
                .unwrap_or(0);
            if want > vertices[at].layer {
                vertices[at].layer = want;
                moved = true;
            }
        }
        if !moved {
            break;
        }
    }
}

/// Rows of boxes, in tree order once the boxes a box came from have
/// theirs: a box goes beside the one it came from (a retry before a
/// spawn) unless that row is taken in its layer, or in a layer a link to
/// it crosses, or further right.
fn slot(vertices: &mut [Vertex<'_>]) {
    let layers = vertices
        .iter()
        .map(|vertex| vertex.layer)
        .max()
        .unwrap_or(0)
        + 1;
    let mut free = vec![0usize; layers];
    let mut placed = vec![false; vertices.len()];
    while placed.iter().any(|done| !done) {
        let ready: Vec<usize> = (0..vertices.len())
            .filter(|&at| !placed[at])
            .filter(|&at| {
                [vertices[at].parent, vertices[at].retry_of]
                    .into_iter()
                    .flatten()
                    .all(|from| placed[from])
            })
            .collect();
        // Only a loop leaves nothing ready: it is laid out in tree order.
        let next = ready
            .first()
            .copied()
            .or_else(|| placed.iter().position(|done| !done));
        let Some(at) = next else {
            break;
        };
        let sources: Vec<usize> = [vertices[at].parent, vertices[at].retry_of]
            .into_iter()
            .flatten()
            .filter(|&from| placed[from])
            .collect();
        let layer = vertices[at].layer;
        let from_layer = sources
            .iter()
            .map(|&from| vertices[from].layer + 1)
            .min()
            .unwrap_or(layer)
            .min(layer);
        let beside = vertices[at]
            .retry_of
            .or(vertices[at].parent)
            .filter(|from| placed[*from])
            .map_or(0, |from| vertices[from].slot);
        let row = free[from_layer..]
            .iter()
            .copied()
            .max()
            .unwrap_or(0)
            .max(beside);
        for taken in &mut free[from_layer..=layer] {
            *taken = row + 1;
        }
        vertices[at].slot = row;
        placed[at] = true;
    }
}

/// How the boxes are drawn: full (number, mark, name and state) or
/// narrowed to number and mark.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fit {
    Full,
    Narrow,
}

struct Layout {
    fit: Fit,
    box_cols: usize,
}

impl Layout {
    fn x(&self, layer: usize) -> usize {
        MARGIN + layer * (self.box_cols + LAYER_GAP)
    }

    fn y(slot: usize) -> usize {
        slot * (BOX_ROWS + ROW_GAP)
    }
}

/// Full boxes where `layers` of them fit `cols`, else narrow ones, else
/// none.
fn layout(board: &Board, vertices: &[Vertex<'_>], cols: usize) -> Option<Layout> {
    let layers = vertices.iter().map(|vertex| vertex.layer).max()? + 1;
    let room = cols.checked_sub(2 * MARGIN + (layers - 1) * LAYER_GAP)?;
    let full = (room / layers).min(BOX_MAX_COLS);
    if full >= BOX_MIN_COLS {
        return Some(Layout {
            fit: Fit::Full,
            box_cols: full,
        });
    }
    let tag = vertices
        .iter()
        .map(|vertex| tag(board, vertex).width())
        .max()
        .unwrap_or(1);
    let narrow = tag + 4;
    (narrow * layers <= room).then_some(Layout {
        fit: Fit::Narrow,
        box_cols: narrow,
    })
}

fn tag(board: &Board, vertex: &Vertex<'_>) -> String {
    match vertex.worker {
        Some(worker) => worker.tag(),
        None if board.orchestrator() == Some(vertex.pane) => "◆".to_string(),
        None => String::new(),
    }
}

fn render(board: &Board, cols: usize, rows: usize, now: Instant) -> Vec<String> {
    let vertices = graph(board);
    let room = rows.saturating_sub(CHROME_ROWS);
    let layout = layout(board, &vertices, cols).filter(|_| room >= BOX_ROWS);
    let Some(layout) = layout else {
        return roster(board, &tree_workers(board), cols, rows, now);
    };
    let height = vertices
        .iter()
        .map(|vertex| Layout::y(vertex.slot) + BOX_ROWS)
        .max()
        .unwrap_or(0);
    let canvas = draw(board, &vertices, &layout, cols, height, now);
    let mut lines = vec![legend(board.lang, cols)];
    if height <= room {
        lines.extend((0..height).map(|row| canvas.line(row)));
    } else {
        let Some(view) = room.checked_sub(2).filter(|view| *view >= BOX_ROWS) else {
            return roster(board, &tree_workers(board), cols, rows, now);
        };
        let top = scroll(board, &vertices, height, view);
        let hidden = |out_of_view: &dyn Fn(usize) -> bool| -> Vec<Worker<'_>> {
            vertices
                .iter()
                .filter(|vertex| out_of_view(Layout::y(vertex.slot)))
                .filter_map(|vertex| vertex.worker)
                .collect()
        };
        let above = hidden(&|y| y + BOX_ROWS <= top);
        let below = hidden(&|y| y >= top + view);
        lines.push(marker(board, "↑", &above, cols));
        lines.extend((top..top + view).map(|row| canvas.line(row)));
        lines.push(marker(board, "↓", &below, cols));
    }
    lines.push(summary(board, &vertices, cols));
    lines
}

/// The first row shown of a graph `height` rows tall in `view` rows: the
/// selected box centred, as far as the graph goes.
fn scroll(board: &Board, vertices: &[Vertex<'_>], height: usize, view: usize) -> usize {
    let middle = vertices
        .iter()
        .find(|vertex| vertex.selected(board))
        .map_or(0, |vertex| Layout::y(vertex.slot) + BOX_ROWS / 2);
    middle
        .saturating_sub(view / 2)
        .min(height.saturating_sub(view))
}

fn marker(board: &Board, arrow: &str, hidden: &[Worker<'_>], cols: usize) -> String {
    if hidden.is_empty() {
        return Line::default().finish(cols);
    }
    hidden_line(board, arrow, hidden, cols)
}

/// "─ spawned  ╌ retried as": the two kinds of link drawn.
fn legend(lang: Lang, cols: usize) -> String {
    let mut line = Line::default();
    line.plain(" ")
        .fg(BORDER, "─▸")
        .fg(DIM, &format!(" {}  ", lang.pick("起動", "spawned")))
        .fg(DIM, "╌▸")
        .fg(DIM, &format!(" {}", lang.pick("再試行先", "retried as")));
    line.finish(cols)
}

/// Each layer's boxes counted by group: "1 ◆ ● 1 │ 2 ! 3 ● 2 ✓ 1".
fn summary(board: &Board, vertices: &[Vertex<'_>], cols: usize) -> String {
    let layers = vertices
        .iter()
        .map(|vertex| vertex.layer)
        .max()
        .unwrap_or(0)
        + 1;
    let mut line = Line::default();
    for layer in 0..layers {
        line.plain(if layer == 0 { " " } else { "  │ " });
        line.fg(
            DIM,
            &board
                .lang
                .pick(format!("第{}層", layer + 1), format!("layer {}", layer + 1)),
        );
        for group in Group::ALL {
            let n = vertices
                .iter()
                .filter(|vertex| vertex.layer == layer)
                .filter(|vertex| vertex.worker.is_some_and(|worker| worker.group() == group))
                .count();
            if n > 0 {
                line.plain(" ")
                    .fg(board.ink(group.color()), &format!("{} {n}", group.mark()));
            }
        }
    }
    line.finish(cols)
}

/// The links leaving one box of one kind (dashed: retry links).
type Family = (usize, bool);

/// The links between box sides, each cell's directions joined only with
/// those of links from the same box of the same kind: where two others
/// cross, the later is drawn over.
struct Links {
    cells: Vec<Vec<(u8, Option<Family>)>>,
}

impl Links {
    fn new(cols: usize, rows: usize) -> Self {
        Self {
            cells: vec![vec![(0, None); cols]; rows],
        }
    }

    fn mark(&mut self, x: usize, y: usize, bits: u8, family: Family) {
        let Some(cell) = self.cells.get_mut(y).and_then(|row| row.get_mut(x)) else {
            return;
        };
        if cell.1 == Some(family) {
            cell.0 |= bits;
        } else {
            *cell = (bits, Some(family));
        }
    }

    /// A straight run from `a` to `b` (one of them shared).
    fn run(&mut self, a: (usize, usize), b: (usize, usize), family: Family) {
        if a.1 == b.1 {
            let (from, to) = (a.0.min(b.0), a.0.max(b.0));
            for x in from..to {
                self.mark(x, a.1, RIGHT, family);
                self.mark(x + 1, a.1, LEFT, family);
            }
        } else {
            let (from, to) = (a.1.min(b.1), a.1.max(b.1));
            for y in from..to {
                self.mark(a.0, y, DOWN, family);
                self.mark(a.0, y + 1, UP, family);
            }
        }
    }

    fn draw(&self, canvas: &mut Canvas) {
        for (y, row) in self.cells.iter().enumerate() {
            for (x, (bits, family)) in row.iter().enumerate() {
                let Some((_, dashed)) = family else {
                    continue;
                };
                let ink = Paint::Fg(if *dashed { DIM } else { BORDER });
                canvas.put(x, y, &link_char(*bits, *dashed).to_string(), ink);
            }
        }
    }
}

fn link_char(bits: u8, dashed: bool) -> char {
    match bits {
        b if b == LEFT | RIGHT || b == LEFT || b == RIGHT => {
            if dashed {
                '╌'
            } else {
                '─'
            }
        }
        b if b == UP | DOWN || b == UP || b == DOWN => {
            if dashed {
                '╎'
            } else {
                '│'
            }
        }
        b if b == DOWN | RIGHT => '┌',
        b if b == DOWN | LEFT => '┐',
        b if b == UP | RIGHT => '└',
        b if b == UP | LEFT => '┘',
        b if b == UP | DOWN | RIGHT => '├',
        b if b == UP | DOWN | LEFT => '┤',
        b if b == LEFT | RIGHT | DOWN => '┬',
        b if b == LEFT | RIGHT | UP => '┴',
        _ => '┼',
    }
}

fn draw(
    board: &Board,
    vertices: &[Vertex<'_>],
    layout: &Layout,
    cols: usize,
    rows: usize,
    now: Instant,
) -> Canvas {
    let mut canvas = Canvas::new(cols, rows);
    let mut links = Links::new(cols, rows);
    let mut arrows = Vec::new();
    let edges = vertices.iter().enumerate().flat_map(|(at, vertex)| {
        [
            vertex.retry_of.map(|from| (from, at, true)),
            vertex.parent.map(|from| (from, at, false)),
        ]
        .into_iter()
        .flatten()
    });
    for (from, to, dashed) in edges {
        let (source, target) = (&vertices[from], &vertices[to]);
        if target.layer <= source.layer {
            continue;
        }
        let (port, lane) = if dashed {
            (RETRY_PORT, RETRY_LANE)
        } else {
            (SPAWN_PORT, SPAWN_LANE)
        };
        let right = layout.x(source.layer) + layout.box_cols;
        let start = (right, Layout::y(source.slot) + port);
        let lane = right - 1 + lane;
        let arrow = (layout.x(target.layer) - 1, Layout::y(target.slot) + port);
        let family = (from, dashed);
        links.run(start, (lane, start.1), family);
        links.run((lane, start.1), (lane, arrow.1), family);
        links.run((lane, arrow.1), arrow, family);
        arrows.push((arrow, dashed));
    }
    links.draw(&mut canvas);
    for ((x, y), dashed) in arrows {
        canvas.put(x, y, "▸", Paint::Fg(if dashed { DIM } else { BORDER }));
    }
    for vertex in vertices {
        draw_box(board, &mut canvas, vertex, layout, now);
    }
    canvas
}

/// A box in its state's colour, heavy while selected: number, mark and
/// name, then its state and since when (where known); narrowed, number
/// and mark alone.
fn draw_box(
    board: &Board,
    canvas: &mut Canvas,
    vertex: &Vertex<'_>,
    layout: &Layout,
    now: Instant,
) {
    let (x, y) = (layout.x(vertex.layer), Layout::y(vertex.slot));
    let width = layout.box_cols;
    let selected = vertex.selected(board);
    let color = vertex.color(board);
    let ink = Paint::Fg(color);
    let [h, v, tl, tr, bl, br] = if selected {
        ["━", "┃", "┏", "┓", "┗", "┛"]
    } else {
        ["─", "│", "┌", "┐", "└", "┘"]
    };
    let rule = h.repeat(width - 2);
    canvas.put(x, y, &format!("{tl}{rule}{tr}"), ink);
    for row in 1..BOX_ROWS - 1 {
        canvas.put(x, y + row, v, ink);
        canvas.put(x + 1, y + row, &" ".repeat(width - 2), Paint::Plain);
        canvas.put(x + width - 1, y + row, v, ink);
    }
    canvas.put(x, y + BOX_ROWS - 1, &format!("{bl}{rule}{br}"), ink);
    let exited = vertex
        .worker
        .is_some_and(|worker| worker.group() == Group::Exited);
    let tag_ink = if vertex.worker.is_none() || vertex.worker.and_then(Worker::number).is_none() {
        ink
    } else {
        Paint::Plain
    };
    let mut first = vec![(tag_ink, tag(board, vertex))];
    if let Some(worker) = vertex.worker.filter(|_| layout.fit == Fit::Narrow) {
        first.push((ink, format!(" {}", worker.mark())));
    }
    if layout.fit == Fit::Narrow {
        pieces(canvas, x + 1, y + 1, &first, width - 2);
        return;
    }
    if selected {
        first.insert(0, (ink, "▶ ".to_string()));
    }
    if let Some(worker) = vertex.worker.filter(|worker| worker.number().is_some()) {
        first.push((ink, format!(" {}", worker.mark())));
    }
    let name_ink = if selected {
        Paint::Bold
    } else if exited {
        Paint::Fg(DIM)
    } else {
        Paint::Plain
    };
    first.push((name_ink, format!(" {}", board.name(vertex.pane))));
    pieces(canvas, x + 2, y + 1, &first, width - 4);
    let Some(worker) = vertex.worker else {
        return;
    };
    let mut second = vec![(ink, worker.state(StateForm::Short, now))];
    if let Some(span) = worker.elapsed(now) {
        second.push((
            Paint::Fg(DIM),
            format!(" · {}", elapsed_text(span, board.lang)),
        ));
    }
    pieces(canvas, x + 2, y + 2, &second, width - 4);
}

/// `pieces` from column `x` of row `y`, the last that does not fit cut
/// with `…` and the rest dropped, in at most `room` columns.
fn pieces(canvas: &mut Canvas, x: usize, y: usize, pieces: &[(Paint, String)], room: usize) {
    let mut used = 0;
    for (ink, text) in pieces {
        let left = room - used;
        if left == 0 {
            break;
        }
        let text = fit(text, left);
        used += canvas.put(x + used, y, &text, *ink);
    }
}

#[cfg(test)]
mod tests {
    use super::super::fixture::*;
    use super::*;

    #[test]
    fn renders_every_line_at_the_pane_width() {
        assert_renders(Lens::Dag);
    }

    fn dag_board(workers: usize) -> Board {
        let mut board = board(workers);
        board.lang = Lang::En;
        board.open_overview(View::Lens(Lens::Dag));
        board
    }

    fn text(lines: &[String]) -> String {
        lines
            .iter()
            .map(|line| plain(line))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The body's lines: under the header and the view strip, above the
    /// footer.
    fn body(board: &Board, cols: usize, rows: usize) -> Vec<String> {
        render(board, cols, rows - 5, Instant::now())
    }

    #[test]
    fn every_line_is_the_pane_width_at_every_size() {
        for workers in [0, 1, 6, 20] {
            let mut board = dag_board(workers);
            for lang in [Lang::Ja, Lang::En] {
                board.lang = lang;
                for (cols, rows) in [(80, 24), (120, 40), (200, 60)] {
                    let lines = board.render(cols, rows, Instant::now());
                    assert_eq!(lines.len(), rows);
                    for line in &lines {
                        assert_eq!(plain(line).width(), cols, "{workers} {cols}x{rows}: {line}");
                    }
                }
            }
        }
    }

    /// Orchestrator 1 (surface `orch`), its workers 2–5, worker 3's own
    /// workers 6 and 7, and 5 started by `+ctl retry` in place of 4, as
    /// orchestrator 1's journal under `dir` says.
    fn retry_board(dir: &std::path::Path) -> Board {
        let journal = noa_config::ctl_journal_path_in(dir, "orch");
        std::fs::create_dir_all(journal.parent().unwrap()).unwrap();
        let events = [
            serde_json::json!({"ev": "spawn", "ts": 1, "pane": 4, "label": "w4"}),
            serde_json::json!({"ev": "spawn", "ts": 2, "pane": 5, "label": "w5", "retryOf": "4"}),
            serde_json::json!({"ev": "send", "ts": 3, "pane": 5, "text": "again", "seqBefore": 0}),
        ];
        let text: String = events.iter().map(|event| format!("{event}\n")).collect();
        std::fs::write(&journal, text).unwrap();
        let mut lead = panel(1, None, "lead", "running");
        lead.surface_id = Some("orch".to_string());
        let mut board = Board::new(Some(1), Some(99));
        board.insight.root = Some(dir.to_path_buf());
        board.update(
            vec![
                lead,
                panel(2, Some(1), "api", "running"),
                panel(3, Some(1), "ui", "running"),
                panel(4, Some(1), "db", "error"),
                panel(5, Some(1), "db-again", "running"),
                panel(6, Some(3), "css", "finished"),
                panel(7, Some(3), "icons", "permission"),
            ],
            Instant::now(),
        );
        board.refresh_files(Instant::now());
        board.lang = Lang::En;
        board.open_overview(View::Lens(Lens::Dag));
        board
    }

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("noa-dag-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_retry_whose_task_is_not_sent_yet_links_to_its_original() {
        let dir = temp_dir("unsent");
        let mut board = retry_board(&dir);
        let journal = noa_config::ctl_journal_path_in(&dir, "orch");
        let events = [
            serde_json::json!({"ev": "spawn", "ts": 1, "pane": 4, "label": "w4"}),
            serde_json::json!({"ev": "spawn", "ts": 2, "pane": 5, "label": "w5", "retryOf": "4"}),
        ];
        let text: String = events.iter().map(|event| format!("{event}\n")).collect();
        std::fs::write(&journal, text).unwrap();
        board.refresh_files(Instant::now() + Duration::from_secs(60));
        assert_eq!(board.insight.task(5), Some(&Task::NotSent));
        let vertices = graph(&board);
        assert_eq!(
            vertex(&vertices, 5).retry_of,
            Some(vertices.iter().position(|v| v.pane == 4).unwrap())
        );
        assert_eq!(vertex(&vertices, 5).layer, 2);
        std::fs::remove_dir_all(&dir).ok();
    }

    fn vertex<'a>(vertices: &'a [Vertex<'a>], pane: u64) -> &'a Vertex<'a> {
        vertices.iter().find(|vertex| vertex.pane == pane).unwrap()
    }

    #[test]
    fn layers_follow_who_spawned_whom_and_a_retry_goes_right_of_its_original() {
        let dir = temp_dir("layers");
        let board = retry_board(&dir);
        let vertices = graph(&board);
        let layer = |pane| vertex(&vertices, pane).layer;
        assert_eq!(layer(1), 0);
        assert_eq!((layer(2), layer(3), layer(4)), (1, 1, 1));
        assert_eq!((layer(6), layer(7)), (2, 2));
        assert_eq!(layer(5), 2, "retried 4, so right of it");
        assert_eq!(
            vertex(&vertices, 5).retry_of,
            Some(vertices.iter().position(|v| v.pane == 4).unwrap())
        );
        assert_eq!(vertex(&vertices, 5).parent, Some(0));
        let tree: Vec<u64> = board
            .workers()
            .iter()
            .map(|panel| panel.pane_id.0)
            .collect();
        for layer_no in 0..3 {
            let in_layer: Vec<(usize, u64)> = vertices
                .iter()
                .filter(|vertex| vertex.layer == layer_no)
                .map(|vertex| (vertex.slot, vertex.pane))
                .collect();
            let mut by_slot = in_layer.clone();
            by_slot.sort();
            let by_tree: Vec<u64> = by_slot
                .iter()
                .map(|(_, pane)| *pane)
                .filter(|pane| *pane != 1)
                .collect();
            let mut expected = by_tree.clone();
            expected.sort_by_key(|pane| tree.iter().position(|p| p == pane));
            assert_eq!(by_tree, expected, "layer {layer_no} is in tree order");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_spawn_and_retry_links_are_drawn_and_named() {
        let dir = temp_dir("links");
        let board = retry_board(&dir);
        let shown = text(&body(&board, 120, 40));
        assert!(
            shown
                .lines()
                .next()
                .unwrap()
                .contains("─▸ spawned  ╌▸ retried as"),
            "{shown}"
        );
        let dashed = shown.matches('╌').count() - 1;
        assert!(dashed > 0, "{shown}");
        assert_eq!(
            shown.matches('▸').count(),
            2 + 7,
            "two in the legend, one per link: {shown}"
        );
        assert!(!shown.to_lowercase().contains("critical"));
        assert!(!shown.to_lowercase().contains("blocked"));
        let without = dag_board(6);
        let plain_links = text(&body(&without, 120, 40));
        assert_eq!(
            plain_links.matches('╌').count(),
            1,
            "the legend only: {plain_links}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_summary_counts_each_layer_by_group() {
        let dir = temp_dir("summary");
        let board = retry_board(&dir);
        let lines = body(&board, 120, 40);
        let summary = plain(&lines[lines.len() - 1]);
        assert_eq!(
            summary.trim_end(),
            " layer 1 ● 1  │ layer 2 ! 1 ● 2  │ layer 3 ! 1 ● 1 ✓ 1",
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_selected_box_is_heavy_and_pointed_at() {
        let mut board = dag_board(6);
        let picks = board.picks();
        board.select(picks[0]);
        let shown = text(&body(&board, 120, 40));
        assert_eq!(shown.matches('┏').count(), 1, "{shown}");
        assert!(
            shown.contains(&format!("▶ {} ", board.number(picks[0]))),
            "{shown}"
        );
        board.key(Key::Char('j'));
        let next = board.selected.unwrap();
        assert_eq!(next, picks[1]);
        let shown = text(&body(&board, 120, 40));
        assert!(
            shown.contains(&format!("▶ {} ", board.number(next))),
            "{shown}"
        );
    }

    #[test]
    fn a_tall_graph_scrolls_to_the_selection() {
        let mut board = dag_board(20);
        let last = *board.picks().last().unwrap();
        board.select(last);
        let shown = text(&body(&board, 120, 40));
        assert!(
            shown.contains(&format!("▶ {} ", board.number(last))),
            "{shown}"
        );
        assert!(shown.contains('↑'), "{shown}");
        board.select(board.picks()[0]);
        let shown = text(&body(&board, 120, 40));
        assert!(shown.contains('↓'), "{shown}");
        assert!(
            shown.contains(&format!("▶ {} ", board.number(board.picks()[0]))),
            "{shown}"
        );
    }

    #[test]
    fn a_narrow_pane_narrows_the_boxes_then_falls_back_to_the_roster() {
        let dir = temp_dir("narrow");
        let board = retry_board(&dir);
        let vertices = graph(&board);
        let wide = layout(&board, &vertices, 120).unwrap();
        assert_eq!(wide.fit, Fit::Full);
        let narrow = layout(&board, &vertices, 50).unwrap();
        assert_eq!(narrow.fit, Fit::Narrow);
        let shown = text(&body(&board, 50, 40));
        assert!(!shown.contains("db-again"), "{shown}");
        let db = board.number(4);
        assert_eq!(board.selected, Some(4));
        assert!(shown.contains(&format!("┃{db} ×┃")), "{shown}");
        assert_eq!(
            layout(&board, &vertices, 29).map(|layout| layout.fit),
            Some(Fit::Narrow)
        );
        assert!(layout(&board, &vertices, 28).is_none());
        let shown = text(&body(&board, 28, 40));
        assert!(!shown.contains("spawned"), "{shown}");
        assert!(shown.contains("db-again"), "{shown}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_box_says_since_when_only_with_spawn_data() {
        let mut board = Board::new(Some(1), Some(99));
        let now = Instant::now();
        board.update(
            vec![
                panel(1, None, "lead", "running"),
                panel(2, Some(1), "bare", "running"),
                spawned(
                    panel(3, Some(1), "full", "running"),
                    &["claude", "--model", "opus"],
                    1_000,
                ),
            ],
            now,
        );
        board.wall = Some((1_000 + 12 * 60, now));
        board.lang = Lang::En;
        board.open_overview(View::Lens(Lens::Dag));
        let shown = text(&render(&board, 120, 30, now));
        let row_of = |name: &str| shown.lines().position(|line| line.contains(name)).unwrap();
        let state_line = |name: &str| shown.lines().nth(row_of(name) + 1).unwrap().to_string();
        assert!(state_line("full").contains("up 12m"), "{shown}");
        assert!(!state_line("bare").contains("up "), "{shown}");
    }
}
