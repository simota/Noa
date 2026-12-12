//! Orbit: the orchestrator at the centre and its workers around it on
//! three orbits by what they ask of a person: those needing one on the
//! inner orbit, those at work on the middle one, the done and exited on
//! the outer one.

use std::f64::consts::{FRAC_PI_2, TAU};

use super::*;

pub(super) const SPEC: Spec = Spec {
    render,
    order,
    key: no_keys,
    help: &[],
};

/// The heading above the orbits; the caption and the legend below.
const CHROME_ROWS: usize = 3;
/// Below this many rows or columns for the orbits, the roster is drawn.
const SKY_MIN_ROWS: usize = 9;
const SKY_MIN_COLS: usize = 40;
/// Columns left clear beside the outer orbit for its satellites' labels.
const SIDE_COLS: f64 = 8.0;
/// Each orbit's size against the outer one's, inner to outer.
const RADII: [f64; 3] = [0.4, 0.7, 1.0];
/// Where each orbit's first satellite sits, in steps between satellites
/// past the top, so satellites of neighbouring orbits do not line up.
const PHASE: [f64; 3] = [0.0, 0.5, 0.25];
const NAME_MAX_COLS: usize = 16;
/// Where a label's mark may move off its point on the orbit to clear
/// another label, nearest first.
const NUDGES: [(isize, isize); 9] = [
    (0, 0),
    (1, 0),
    (-1, 0),
    (2, 0),
    (-2, 0),
    (0, -1),
    (0, 1),
    (3, 0),
    (-3, 0),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ring {
    Inner,
    Middle,
    Outer,
}

impl Ring {
    const ALL: [Self; 3] = [Self::Inner, Self::Middle, Self::Outer];

    fn of(group: Group) -> Self {
        match group {
            Group::Needs => Self::Inner,
            Group::Working => Self::Middle,
            Group::Done | Group::Exited => Self::Outer,
        }
    }
}

/// The workers on each orbit, inner to outer, each by number: the order
/// they sit in clockwise from the top.
fn rings(board: &Board) -> [Vec<Worker<'_>>; 3] {
    let mut workers: Vec<Worker<'_>> = board
        .workers()
        .into_iter()
        .map(|panel| Worker { board, panel })
        .collect();
    workers.sort_by_key(|worker| (worker.number(), worker.pane()));
    Ring::ALL.map(|ring| {
        workers
            .iter()
            .copied()
            .filter(|worker| Ring::of(worker.group()) == ring)
            .collect()
    })
}

/// The orchestrator while it needs someone, then round each orbit from
/// the inner one out.
fn order(board: &Board) -> Vec<u64> {
    panes(&ordered(board))
}

fn ordered(board: &Board) -> Vec<Worker<'_>> {
    board
        .lead()
        .map(|panel| Worker { board, panel })
        .into_iter()
        .chain(rings(board).into_iter().flatten())
        .collect()
}

fn render(board: &Board, cols: usize, rows: usize, now: Instant) -> Vec<String> {
    let area = rows.saturating_sub(CHROME_ROWS);
    let sky = (area >= SKY_MIN_ROWS && cols >= SKY_MIN_COLS)
        .then(|| sky(board, cols, area, now))
        .flatten();
    let Some(sky) = sky else {
        return roster(board, &ordered(board), cols, rows, now);
    };
    let mut lines = vec![heading(board, cols)];
    lines.extend((0..area).map(|row| sky.line(row)));
    lines.push(caption(board, cols, now));
    lines.push(legend(board.lang, cols));
    lines
}

/// "6 workers  ! 3  ● 2  ✓ 1": how many orbit the orchestrator, and how
/// many of them are on each orbit by group.
fn heading(board: &Board, cols: usize) -> String {
    let workers = board.workers();
    let count = workers.len();
    let mut line = Line::default();
    line.plain(" ").bold(&board.lang.pick(
        format!("ワーカー {count}"),
        format!("{count} worker{}", if count == 1 { "" } else { "s" }),
    ));
    for group in Group::ALL {
        let n = workers
            .iter()
            .filter(|panel| Status::of(panel).group() == group)
            .count();
        if n > 0 {
            line.plain("  ")
                .fg(board.ink(group.color()), &format!("{} {n}", group.mark()));
        }
    }
    line.finish(cols)
}

/// The selected worker spelled out: number, mark, name, state, how long
/// since it started (when known) and what it is on.
fn caption(board: &Board, cols: usize, now: Instant) -> String {
    let mut line = Line::default();
    let Some(worker) = ordered(board).into_iter().find(|worker| worker.selected()) else {
        return line.finish(cols);
    };
    let color = worker.color();
    line.plain(" ")
        .fg(color, "▶ ")
        .plain(&format!("{} ", worker.tag()))
        .fg(color, worker.mark())
        .plain(" ")
        .bold(&fit(&worker.name(), NAME_MAX_COLS * 2))
        .fg(color, &format!("  {}", worker.state(StateForm::Full, now)));
    if let Some(span) = worker.elapsed(now) {
        line.fg(DIM, &format!(" · {}", elapsed_text(span, board.lang)));
    }
    let room = cols.saturating_sub(line.width + 3);
    if room > 0 {
        line.fg(DIM, &format!(" · {}", fit(&worker.detail(), room)));
    }
    line.finish(cols)
}

fn legend(lang: Lang, cols: usize) -> String {
    let mut line = Line::default();
    line.plain(" ").fg(BORDER, "⠒⠒ ").fg(
        DIM,
        lang.pick(
            "内側の軌道: 要対応 / 外側の軌道: 自律",
            "Inner orbit: needs attention / Outer orbit: autonomous",
        ),
    );
    line.finish(cols)
}

/// A satellite's label as placed: the columns `start..end` of row `y`
/// hold `▶` (selected), its mark at `x` and its number.
struct Placed<'a> {
    worker: Worker<'a>,
    x: usize,
    y: usize,
    start: usize,
    end: usize,
    /// Whether its name goes right of it (it is right of the centre).
    right: bool,
}

/// The orbits `cols` × `rows`, or `None` where the satellites' marks and
/// numbers cannot all be placed apart.
fn sky(board: &Board, cols: usize, rows: usize, now: Instant) -> Option<Canvas> {
    let centre = ((cols - 1) as f64 / 2.0, (rows - 1) as f64 / 2.0);
    // A cell is about twice as tall as it is wide: an orbit twice as wide
    // in columns as it is tall in rows looks round.
    let ry = centre.1.min((centre.0 - SIDE_COLS) / 2.0);
    let radii = RADII.map(|share| (2.0 * ry * share, ry * share));
    let mut canvas = Canvas::new(cols, rows);
    for radius in radii {
        track(&mut canvas, centre, radius);
    }
    let mut taken = vec![vec![false; cols]; rows];
    hub(board, &mut canvas, &mut taken, centre, radii[0]);
    let glow = board.offline.is_none() && board.unix_now(now).is_some_and(|unix| unix % 2 == 0);
    let mut placed = Vec::new();
    for ((workers, radius), phase) in rings(board).iter().zip(radii).zip(PHASE) {
        for (index, worker) in workers.iter().enumerate() {
            let angle = TAU * (index as f64 + phase) / workers.len() as f64 - FRAC_PI_2;
            let x = (centre.0 + radius.0 * angle.cos()).round() as isize;
            let y = (centre.1 + radius.1 * angle.sin()).round() as isize;
            let right = x as f64 >= centre.0;
            let satellite = place(*worker, (x, y), right, &taken, cols, rows)?;
            reserve(&mut taken, satellite.y, satellite.start, satellite.end);
            halo(
                &mut canvas,
                &taken,
                satellite.y,
                satellite.start,
                satellite.end,
            );
            draw_satellite(&mut canvas, &satellite, glow);
            placed.push(satellite);
        }
    }
    placed.sort_by_key(|satellite| !satellite.worker.selected());
    for satellite in &placed {
        name(&mut canvas, &mut taken, satellite);
    }
    Some(canvas)
}

/// The orbit `radius` (columns, rows) round `centre` as a thin line of
/// braille dots, each cell holding 2 × 4 of them.
fn track(canvas: &mut Canvas, centre: (f64, f64), radius: (f64, f64)) {
    let (cols, rows) = (canvas.cols, canvas.rows());
    let mut dots = vec![vec![0u8; cols]; rows];
    let (rx, ry) = (radius.0 * 2.0, radius.1 * 4.0);
    let perimeter = TAU * ((rx * rx + ry * ry) / 2.0).sqrt();
    let samples = (perimeter * 1.5).max(8.0) as usize;
    for sample in 0..samples {
        let angle = TAU * sample as f64 / samples as f64;
        let x = (centre.0 * 2.0 + 1.0 + rx * angle.cos()).floor();
        let y = (centre.1 * 4.0 + 2.0 + ry * angle.sin()).floor();
        if x < 0.0 || y < 0.0 {
            continue;
        }
        let (x, y) = (x as usize, y as usize);
        if x / 2 < cols && y / 4 < rows {
            dots[y / 4][x / 2] |= braille_bit(x % 2, y % 4);
        }
    }
    for (row, line) in dots.iter().enumerate() {
        for (col, bits) in line.iter().enumerate() {
            if *bits != 0 {
                let dot = char::from_u32(0x2800 + u32::from(*bits)).unwrap_or(' ');
                canvas.put(col, row, &dot.to_string(), Paint::Fg(BORDER));
            }
        }
    }
}

/// The braille dot at column `x` (0–1) and row `y` (0–3) of a cell.
fn braille_bit(x: usize, y: usize) -> u8 {
    match (x, y) {
        (0, 3) => 0x40,
        (1, 3) => 0x80,
        (0, y) => 1 << y,
        (_, y) => 8 << y,
    }
}

/// The orchestrator at the centre: `◆` in its state's colour (`▶◆` while
/// selected), its name under it where the inner orbit leaves room.
fn hub(
    board: &Board,
    canvas: &mut Canvas,
    taken: &mut [Vec<bool>],
    centre: (f64, f64),
    inner: (f64, f64),
) {
    let (x, y) = (centre.0.round() as usize, centre.1.round() as usize);
    let lead = board.orchestrator();
    let panel = lead.and_then(|pane| board.panel(pane));
    let color = panel.map_or(DIM, |panel| board.ink(Status::of(panel).color()));
    let selected = lead.is_some() && board.selected == lead;
    let start = if selected { x - 1 } else { x };
    let mark = if selected { "▶◆" } else { "◆" };
    canvas.put(start, y, mark, Paint::Fg(color));
    reserve(taken, y, start, x + 1);
    halo(canvas, taken, y, start, x + 1);
    let Some(lead) = lead else {
        return;
    };
    // The inner orbit's width one row below the centre, less a column of
    // clearance each side.
    let below = 1.0 / inner.1;
    if below >= 1.0 {
        return;
    }
    let room = (2.0 * inner.0 * (1.0 - below * below).sqrt()) as usize;
    let name = fit(&board.name(lead), room.saturating_sub(2));
    if name.width() < 3 || y + 1 >= canvas.rows() {
        return;
    }
    let start = x + 1 - name.width().div_ceil(2);
    let ink = if selected {
        Paint::Bold
    } else {
        Paint::Fg(DIM)
    };
    canvas.put(start, y + 1, &name, ink);
    reserve(taken, y + 1, start, start + name.width());
    halo(canvas, taken, y + 1, start, start + name.width());
}

/// Blanks the orbit's dots in the columns either side of `start..end` of
/// row `y` that no label holds, so a label stands apart from the track.
fn halo(canvas: &mut Canvas, taken: &[Vec<bool>], y: usize, start: usize, end: usize) {
    let row = &taken[y];
    for x in [start.checked_sub(1), Some(end)].into_iter().flatten() {
        if x < row.len() && !row[x] {
            canvas.put(x, y, " ", Paint::Plain);
        }
    }
}

fn reserve(taken: &mut [Vec<bool>], y: usize, start: usize, end: usize) {
    let end = end.min(taken[y].len());
    for cell in &mut taken[y][start..end] {
        *cell = true;
    }
}

/// Whether `start..end` of row `y` and the column either side of it are
/// clear of every label.
fn clear(taken: &[Vec<bool>], y: usize, start: usize, end: usize) -> bool {
    let row = &taken[y];
    (start.saturating_sub(1)..(end + 1).min(row.len())).all(|x| !row[x])
}

/// Where `worker`'s mark and number go nearest its point `at` on its
/// orbit, clear of the labels already placed.
fn place<'a>(
    worker: Worker<'a>,
    at: (isize, isize),
    right: bool,
    taken: &[Vec<bool>],
    cols: usize,
    rows: usize,
) -> Option<Placed<'a>> {
    let before = usize::from(worker.selected());
    let width = worker.mark().width() + worker.tag().width();
    NUDGES.iter().find_map(|(dx, dy)| {
        let (x, y) = (at.0 + dx, at.1 + dy);
        if x < before as isize || y < 0 || y as usize >= rows || x as usize + width > cols {
            return None;
        }
        let (x, y) = (x as usize, y as usize);
        let (start, end) = (x - before, x + width);
        clear(taken, y, start, end).then_some(Placed {
            worker,
            x,
            y,
            start,
            end,
            right,
        })
    })
}

fn draw_satellite(canvas: &mut Canvas, satellite: &Placed<'_>, glow: bool) {
    let worker = satellite.worker;
    let exited = worker.group() == Group::Exited;
    let color = worker.color();
    let mark = if glow && worker.group() == Group::Needs {
        Paint::Lit(color)
    } else {
        Paint::Fg(color)
    };
    let (x, y) = (satellite.x, satellite.y);
    if worker.selected() {
        canvas.put(x - 1, y, "▶", mark);
    }
    let tag = if worker.selected() {
        Paint::Bold
    } else if exited {
        Paint::Fg(BORDER)
    } else {
        Paint::Plain
    };
    let after = canvas.put(x, y, worker.mark(), mark);
    canvas.put(x + after, y, &worker.tag(), tag);
}

/// Halfway from `color` to white: the bright phase of a pulse.
fn brighter(color: Rgb) -> Rgb {
    let lift = |channel: u8| channel + (255 - channel) / 2;
    Rgb::new(lift(color.r), lift(color.g), lift(color.b))
}

/// The satellite's name beside its label, on the side away from the
/// centre, cut to the clear room there; none where under three columns
/// (or the whole name) fit.
fn name(canvas: &mut Canvas, taken: &mut [Vec<bool>], satellite: &Placed<'_>) {
    let worker = satellite.worker;
    let name = worker.name();
    let y = satellite.y;
    let cols = taken[y].len();
    let free = |x: usize| !taken[y][x];
    let room = if satellite.right {
        let run = (satellite.end..cols).take_while(|x| free(*x)).count();
        let edge = satellite.end + run == cols;
        run.saturating_sub(if edge { 1 } else { 2 })
    } else {
        let run = (0..satellite.start).rev().take_while(|x| free(*x)).count();
        let edge = run == satellite.start;
        run.saturating_sub(if edge { 1 } else { 2 })
    };
    let room = room.min(NAME_MAX_COLS);
    if room < name.width().min(3) {
        return;
    }
    let text = fit(&name, room);
    let ink = if worker.selected() {
        Paint::Bold
    } else if worker.group() == Group::Exited {
        Paint::Fg(BORDER)
    } else {
        Paint::Plain
    };
    let (start, end) = if satellite.right {
        (satellite.end + 1, satellite.end + 1 + text.width())
    } else {
        (satellite.start - 1 - text.width(), satellite.start - 1)
    };
    canvas.put(start, y, &text, ink);
    let (start, end) = (start.min(satellite.start), end.max(satellite.end));
    reserve(taken, y, start, end);
    halo(canvas, taken, y, start, end);
}

/// How a cell is drawn.
#[derive(Clone, Copy)]
pub(super) enum Paint {
    Plain,
    Bold,
    Fg(Ink),
    /// An ink halfway to white: the bright phase of a pulse.
    Lit(Ink),
}

impl Paint {
    fn same(self, other: Self) -> bool {
        match (self, other) {
            (Self::Plain, Self::Plain) | (Self::Bold, Self::Bold) => true,
            (Self::Fg(a), Self::Fg(b)) | (Self::Lit(a), Self::Lit(b)) => a == b,
            _ => false,
        }
    }
}

#[derive(Clone, Copy)]
struct Cell {
    ch: char,
    ink: Paint,
    /// The cell holds the left half of a wide character.
    wide: bool,
    /// The cell is the right half of the wide character before it.
    tail: bool,
}

const BLANK: Cell = Cell {
    ch: ' ',
    ink: Paint::Plain,
    wide: false,
    tail: false,
};

/// A grid of character cells to draw on anywhere, then read back as lines
/// exactly `cols` wide; a wide character takes two cells, and drawing over
/// half of one blanks the other half.
pub(super) struct Canvas {
    pub(super) cols: usize,
    cells: Vec<Vec<Cell>>,
}

impl Canvas {
    pub(super) fn new(cols: usize, rows: usize) -> Self {
        Self {
            cols,
            cells: vec![vec![BLANK; cols]; rows],
        }
    }

    pub(super) fn rows(&self) -> usize {
        self.cells.len()
    }

    /// `text` from column `x` of row `y`, cut at the right edge; returns
    /// the columns it took.
    pub(super) fn put(&mut self, x: usize, y: usize, text: &str, ink: Paint) -> usize {
        let Some(row) = self.cells.get_mut(y) else {
            return 0;
        };
        let mut at = x;
        for ch in text.chars() {
            let width = ch.width().unwrap_or(0);
            if width == 0 {
                continue;
            }
            if at + width > row.len() {
                break;
            }
            for cell in at..at + width {
                if row[cell].tail {
                    row[cell - 1] = BLANK;
                }
                if row[cell].wide && cell + 1 < row.len() {
                    row[cell + 1] = BLANK;
                }
            }
            row[at] = Cell {
                ch,
                ink,
                wide: width == 2,
                tail: false,
            };
            if width == 2 {
                row[at + 1] = Cell {
                    tail: true,
                    ..BLANK
                };
            }
            at += width;
        }
        at - x
    }

    pub(super) fn line(&self, y: usize) -> String {
        let mut line = Line::default();
        let mut run = String::new();
        let mut ink = Paint::Plain;
        let flush = |line: &mut Line, run: &mut String, ink: Paint| {
            match ink {
                Paint::Plain => line.plain(run),
                Paint::Bold => line.bold(run),
                Paint::Fg(color) => line.fg(color, run),
                Paint::Lit(color) => line.rgb(brighter(ink_rgb(color)), run),
            };
            run.clear();
        };
        for cell in self.cells[y].iter().filter(|cell| !cell.tail) {
            let cell_ink = if cell.ch == ' ' {
                Paint::Plain
            } else {
                cell.ink
            };
            if !cell_ink.same(ink) && !run.is_empty() {
                flush(&mut line, &mut run, ink);
            }
            if run.is_empty() {
                ink = cell_ink;
            }
            run.push(cell.ch);
        }
        flush(&mut line, &mut run, ink);
        line.finish(self.cols)
    }
}

#[cfg(test)]
mod tests {
    use super::super::fixture::*;
    use super::*;

    #[test]
    fn renders_every_line_at_the_pane_width() {
        assert_renders(Lens::Orbit);
    }

    fn orbit_board(workers: usize) -> Board {
        let mut board = board(workers);
        board.lang = Lang::En;
        board.open_overview(View::Lens(Lens::Orbit));
        board
    }

    #[test]
    fn every_line_is_the_pane_width_at_every_size() {
        for workers in [0, 1, 6, 20] {
            let mut board = orbit_board(workers);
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

    /// The body's lines: under the header and the view strip, above the
    /// footer.
    fn body(board: &Board, cols: usize, rows: usize, now: Instant) -> Vec<String> {
        render(board, cols, rows - 5, now)
    }

    /// Where each worker's number is drawn, by the column and row of its
    /// mark.
    fn marks(board: &Board, lines: &[String]) -> HashMap<u64, (usize, usize)> {
        let mut found = HashMap::new();
        for worker in tree_workers(board) {
            let label = format!("{}{}", worker.mark(), worker.tag());
            for (row, line) in lines.iter().enumerate() {
                let text = plain(line);
                for (at, _) in text.match_indices(&label) {
                    let after = text[at + label.len()..].chars().next();
                    if after.is_none_or(|ch| !ch.is_ascii_digit()) {
                        found.insert(worker.pane(), (text[..at].width(), row));
                    }
                }
            }
        }
        found
    }

    #[test]
    fn needing_workers_orbit_inside_working_ones_inside_finished_ones() {
        let board = orbit_board(6);
        let now = Instant::now();
        let lines = body(&board, 120, 40, now);
        let marks = marks(&board, &lines);
        assert_eq!(
            marks.len(),
            6,
            "{}",
            lines
                .iter()
                .map(|l| plain(l))
                .collect::<Vec<_>>()
                .join("\n")
        );
        let rows = 40 - 5 - CHROME_ROWS;
        let centre = ((120 - 1) as f64 / 2.0, (rows - 1) as f64 / 2.0 + 1.0);
        let reach = |pane: u64| {
            let (x, y) = marks[&pane];
            let (dx, dy) = ((x as f64 - centre.0) / 2.0, y as f64 - centre.1);
            (dx * dx + dy * dy).sqrt()
        };
        let [inner, middle, outer] = rings(&board);
        let farthest = |ring: &[Worker<'_>]| {
            ring.iter()
                .map(|worker| reach(worker.pane()))
                .fold(0.0, f64::max)
        };
        let nearest = |ring: &[Worker<'_>]| {
            ring.iter()
                .map(|worker| reach(worker.pane()))
                .fold(f64::MAX, f64::min)
        };
        assert_eq!(
            (inner.len(), middle.len(), outer.len()),
            (3, 2, 1),
            "fixture states: running, permission, finished, input, error"
        );
        assert!(farthest(&inner) < nearest(&middle));
        assert!(farthest(&middle) < nearest(&outer));
    }

    #[test]
    fn a_satellite_keeps_its_place_from_frame_to_frame() {
        let mut board = orbit_board(20);
        let now = Instant::now();
        let first = marks(&board, &body(&board, 120, 40, now));
        assert_eq!(first.len(), 20);
        board.select(board.picks()[3]);
        let later = now + Duration::from_millis(1500);
        let second = marks(&board, &body(&board, 120, 40, later));
        assert_eq!(first, second);
    }

    #[test]
    fn labels_never_overlap_each_other_or_the_centre() {
        for workers in [6, 20] {
            let board = orbit_board(workers);
            for (cols, rows) in [(80, 24), (120, 40), (200, 60)] {
                let lines = body(&board, cols, rows, Instant::now());
                let text: Vec<String> = lines.iter().map(|line| plain(line)).collect();
                assert_eq!(
                    marks(&board, &lines).len(),
                    workers,
                    "{cols}x{rows}\n{}",
                    text.join("\n")
                );
                assert_eq!(text.iter().filter(|line| line.contains('◆')).count(), 1);
            }
        }
    }

    #[test]
    fn names_go_before_numbers_when_room_runs_out() {
        let board = orbit_board(20);
        let wide = body(&board, 200, 60, Instant::now());
        let cramped = body(&board, 80, 24, Instant::now());
        let named = |lines: &[String]| {
            let text: String = lines.iter().map(|line| plain(line)).collect();
            (2..22)
                .filter(|id| text.contains(&format!(" w{id}")))
                .count()
        };
        assert_eq!(marks(&board, &cramped).len(), 20);
        assert!(
            named(&cramped) < named(&wide),
            "{} {}",
            named(&cramped),
            named(&wide)
        );
    }

    #[test]
    fn workers_needing_someone_pulse_with_the_clock() {
        let board = orbit_board(6);
        let now = Instant::now();
        let second = now + Duration::from_secs(1);
        let waiting = rings(&board)[0][0];
        let label = format!("{}{}", waiting.mark(), waiting.tag());
        let row = |lines: &[String]| {
            lines
                .iter()
                .find(|line| plain(line).contains(&label))
                .cloned()
                .unwrap()
        };
        let (a, b) = (
            row(&body(&board, 120, 40, now)),
            row(&body(&board, 120, 40, second)),
        );
        assert_ne!(a, b);
        assert_eq!(plain(&a), plain(&b));

        let mut calm = Board::new(Some(1), Some(99));
        let now = Instant::now();
        calm.update(
            vec![
                panel(1, None, "lead", "running"),
                panel(2, Some(1), "busy", "running"),
                panel(3, Some(1), "done", "finished"),
            ],
            now,
        );
        calm.open_overview(View::Lens(Lens::Orbit));
        let second = now + Duration::from_secs(1);
        assert_eq!(body(&calm, 120, 40, now), body(&calm, 120, 40, second));
    }

    #[test]
    fn the_selected_satellite_is_marked_and_spelled_out_below() {
        let mut board = orbit_board(6);
        let pick = rings(&board)[1][1];
        let (pane, number) = (pick.pane(), pick.tag());
        board.select(pane);
        let lines = body(&board, 120, 40, Instant::now());
        let text: Vec<String> = lines.iter().map(|line| plain(line)).collect();
        let mark = format!("▶●{number}");
        assert_eq!(
            text.iter().filter(|line| line.contains(&mark)).count(),
            1,
            "{}",
            text.join("\n")
        );
        let caption = &text[text.len() - 2];
        assert!(
            caption.contains(&format!("▶ {number} ● {}", board.name(pane))),
            "{caption}"
        );
        assert!(caption.contains("working"), "{caption}");
        assert!(text[0].contains("6 workers"), "{}", text[0]);
        assert!(
            text[text.len() - 1].contains("Inner orbit: needs attention / Outer orbit: autonomous")
        );
    }

    #[test]
    fn j_walks_the_orbits_from_the_inside_out() {
        let mut board = orbit_board(6);
        let expected: Vec<u64> = rings(&board).iter().flatten().map(|w| w.pane()).collect();
        assert_eq!(board.picks(), expected);
        board.select(expected[0]);
        board.key(Key::Char('j'));
        assert_eq!(board.selected, Some(expected[1]));
    }

    #[test]
    fn the_caption_says_since_when_only_with_spawn_data() {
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
        board.open_overview(View::Lens(Lens::Orbit));
        let caption = |board: &Board| plain(&caption(board, 120, now));
        board.select(3);
        assert!(caption(&board).contains("up 12m"), "{}", caption(&board));
        board.select(2);
        assert!(!caption(&board).contains("up "), "{}", caption(&board));
        assert!(caption(&board).contains("bare"), "{}", caption(&board));
    }

    #[test]
    fn a_small_pane_gets_the_roster() {
        let board = orbit_board(6);
        let small = body(&board, 120, 13, Instant::now());
        let text: String = small.iter().map(|line| plain(line)).collect();
        assert!(
            !text.contains('⠀') && !text.contains("Inner orbit"),
            "{text}"
        );
        assert!(text.contains("w2"), "{text}");
        let narrow = body(&board, SKY_MIN_COLS - 1, 40, Instant::now());
        assert!(
            !narrow
                .iter()
                .any(|line| plain(line).contains("Inner orbit"))
        );
    }

    #[test]
    fn the_canvas_keeps_wide_characters_whole() {
        let mut canvas = Canvas::new(8, 1);
        canvas.put(0, 0, "日本語", Paint::Plain);
        canvas.put(1, 0, "x", Paint::Plain);
        assert_eq!(plain(&canvas.line(0)), " x本語  ");
        canvas.put(6, 0, "日本", Paint::Plain);
        assert_eq!(plain(&canvas.line(0)).width(), 8);
    }
}
