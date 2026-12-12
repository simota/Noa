//! Resource map: a squarified treemap with a rectangle per worker, its area
//! the time since the worker's spawn and its colour the worker's state.

use super::*;

pub(super) const SPEC: Spec = Spec {
    render,
    order,
    key: no_keys,
    help: &[],
};

const MIN_MAP_ROWS: usize = 4;
/// The fewest map cells a worker must be able to get on average.
const MIN_CELLS_EACH: usize = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Area {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
}

/// How long the worker has run: up to when the board saw it exit, else up
/// to `now`. `None` without a spawn start time.
fn age(worker: Worker<'_>, now: Instant) -> Option<Duration> {
    let elapsed = worker.elapsed(now)?;
    let exited = match worker.board.since.get(&worker.pane()) {
        Some((Status::Exited(_), Some(at))) => now.saturating_duration_since(*at),
        _ => Duration::ZERO,
    };
    Some(elapsed.saturating_sub(exited))
}

/// The workers with a known age, longest first, then those without.
fn split(board: &Board, now: Instant) -> (Vec<(Worker<'_>, Duration)>, Vec<Worker<'_>>) {
    let mut timed = Vec::new();
    let mut untimed = Vec::new();
    for worker in tree_workers(board) {
        match age(worker, now) {
            Some(age) => timed.push((worker, age)),
            None => untimed.push(worker),
        }
    }
    timed.sort_by_key(|(worker, age)| {
        (
            std::cmp::Reverse(age.as_secs()),
            board.number(worker.pane()),
        )
    });
    (timed, untimed)
}

fn order(board: &Board) -> Vec<u64> {
    let (timed, untimed) = split(board, Instant::now());
    timed
        .into_iter()
        .map(|(worker, _)| worker)
        .chain(untimed)
        .map(Worker::pane)
        .collect()
}

/// Rectangles tiling `area`, one per weight and in its order, with areas in
/// proportion to the weights as far as whole cells allow, none empty.
/// `weights` are positive, largest first, and no more than `area`'s cells.
fn squarify(weights: &[f64], area: Area) -> Vec<Area> {
    let mut out = Vec::with_capacity(weights.len());
    let mut rest = area;
    while out.len() < weights.len() {
        let left = &weights[out.len()..];
        // A cell is about twice as high as it is wide.
        let column = rest.w >= 2 * rest.h;
        let (side, long) = if column {
            (rest.h, rest.w)
        } else {
            (rest.w, rest.h)
        };
        let unit = (rest.w * rest.h) as f64 / left.iter().sum::<f64>();
        let (side_unit, long_unit) = if column { (2.0, 1.0) } else { (1.0, 2.0) };
        let worst = |count: usize| {
            let thick = left[..count].iter().sum::<f64>() * unit / side as f64;
            left[..count]
                .iter()
                .map(|weight| {
                    let ratio = (weight * unit / thick * side_unit) / (thick * long_unit);
                    ratio.max(ratio.recip())
                })
                .fold(0.0, f64::max)
        };
        // At least so many that the rest still has a cell each.
        let fewest = left.len().saturating_sub(side * (long - 1)).max(1);
        let most = side.min(left.len());
        let mut count = fewest;
        while count < most && worst(count + 1) <= worst(count) {
            count += 1;
        }
        let sum: f64 = left[..count].iter().sum();
        let thick = if count == left.len() {
            long
        } else {
            let spare = long - (left.len() - count).div_ceil(side);
            ((sum * unit / side as f64).round() as usize).clamp(1, spare)
        };
        let mut start = 0;
        let mut cumulative = 0.0;
        for (index, weight) in left[..count].iter().enumerate() {
            cumulative += weight;
            let end = if index + 1 == count {
                side
            } else {
                ((cumulative / sum * side as f64).round() as usize)
                    .clamp(start + 1, side - (count - 1 - index))
            };
            out.push(if column {
                Area {
                    x: rest.x,
                    y: rest.y + start,
                    w: thick,
                    h: end - start,
                }
            } else {
                Area {
                    x: rest.x + start,
                    y: rest.y,
                    w: end - start,
                    h: thick,
                }
            });
            start = end;
        }
        if column {
            rest.x += thick;
            rest.w -= thick;
        } else {
            rest.y += thick;
            rest.h -= thick;
        }
    }
    out
}

#[derive(Clone, Copy)]
struct Cell {
    /// `\0` behind a wide character.
    ch: char,
    color: Option<Rgb>,
    bold: bool,
}

struct Canvas {
    cells: Vec<Vec<Cell>>,
}

impl Canvas {
    fn new(cols: usize, rows: usize) -> Self {
        let blank = Cell {
            ch: ' ',
            color: None,
            bold: false,
        };
        Self {
            cells: vec![vec![blank; cols]; rows],
        }
    }

    fn put(&mut self, x: usize, y: usize, text: &str, color: Option<Rgb>, bold: bool) {
        let mut x = x;
        for ch in text.chars() {
            let width = ch.width().unwrap_or(0);
            if width == 0 || x + width > self.cells[y].len() {
                continue;
            }
            self.cells[y][x] = Cell { ch, color, bold };
            for behind in 1..width {
                self.cells[y][x + behind] = Cell {
                    ch: '\0',
                    color,
                    bold,
                };
            }
            x += width;
        }
    }

    fn lines(&self, cols: usize) -> Vec<String> {
        self.cells
            .iter()
            .map(|row| {
                let mut line = Line::default();
                let mut run = String::new();
                for (x, cell) in row.iter().enumerate() {
                    if cell.ch != '\0' {
                        run.push(cell.ch);
                    }
                    let ends = row.get(x + 1).is_none_or(|next| {
                        next.bold != cell.bold
                            || next.color.map(|Rgb(r, g, b)| (r, g, b))
                                != cell.color.map(|Rgb(r, g, b)| (r, g, b))
                    });
                    if ends {
                        if cell.bold {
                            line.text.push_str("\x1b[1m");
                        }
                        match cell.color {
                            Some(color) => line.fg(color, &run),
                            None => line.plain(&run),
                        };
                        if cell.bold {
                            line.text.push_str("\x1b[22m");
                        }
                        run.clear();
                    }
                }
                line.finish(cols)
            })
            .collect()
    }
}

/// The longest of "mark number name", "mark number" and the number that
/// fits `room`; a name is cut only while three columns of it remain.
fn label(worker: Worker<'_>, room: usize) -> Option<String> {
    let short = format!("{} {}", worker.mark(), worker.tag());
    let name = worker.name();
    let name_room = room.saturating_sub(short.width() + 1);
    if name_room >= name.width().min(3) {
        return Some(format!("{short} {}", fit(&name, name_room)));
    }
    [short, worker.tag()]
        .into_iter()
        .find(|text| text.width() <= room)
}

fn draw(canvas: &mut Canvas, worker: Worker<'_>, age: Duration, area: Area) {
    let Area { x, y, w, h } = area;
    let color = Some(worker.color());
    let selected = worker.selected();
    if w < 2 || h < 2 {
        let fill = if selected { "█" } else { "▒" };
        for row in y..y + h {
            canvas.put(x, row, &fill.repeat(w), color, selected);
        }
        let tag = worker.tag();
        if tag.width() < w {
            canvas.put(x, y, &tag, color, true);
        }
        return;
    }
    let (flat, upright, [tl, tr, bl, br]) = if selected {
        ('━', '┃', ['┏', '┓', '┗', '┛'])
    } else {
        ('─', '│', ['┌', '┐', '└', '┘'])
    };
    let across = flat.to_string().repeat(w - 2);
    canvas.put(x, y, &format!("{tl}{across}{tr}"), color, selected);
    canvas.put(x, y + h - 1, &format!("{bl}{across}{br}"), color, selected);
    for row in y + 1..y + h - 1 {
        canvas.put(x, row, &upright.to_string(), color, selected);
        canvas.put(x + w - 1, row, &upright.to_string(), color, selected);
    }
    let pick = if selected { "▶" } else { "" };
    let time = duration_text(age, worker.board.lang);
    // Inside the box where it has a row, else on its top border.
    let (left, top, room) = if h > 2 && w > 4 {
        (x + 2, y + 1, w - 4)
    } else {
        (x + 1, y, w - 2)
    };
    let Some(text) = label(worker, room.saturating_sub(pick.width())) else {
        if pick.width() <= room {
            canvas.put(left, top, pick, color, true);
        }
        return;
    };
    canvas.put(left, top, &format!("{pick}{text}"), color, true);
    if h > 3 && w > 4 && time.width() <= room {
        canvas.put(left, y + 2, &time, None, selected);
    }
    let state = worker.status().label(worker.board.lang);
    if h > 4 && w > 4 && state.width() <= room {
        canvas.put(left, y + 3, &state, color, false);
    }
}

/// The workers without a start time on one line, the selected one first
/// when they do not all fit.
fn strip(board: &Board, untimed: &[Worker<'_>], cols: usize) -> String {
    let lang = board.lang;
    let title = lang.pick(" 開始時刻なし:", " no start time:");
    let entry = |worker: &Worker<'_>| {
        let pick = if worker.selected() { "▶" } else { "" };
        format!(
            "{pick}{} {} {}",
            worker.mark(),
            worker.tag(),
            fit(&worker.name(), 12)
        )
    };
    let mut shown: Vec<&Worker<'_>> = untimed.iter().collect();
    let full = title.width()
        + shown
            .iter()
            .map(|worker| entry(worker).width() + 2)
            .sum::<usize>();
    if full > cols {
        shown.sort_by_key(|worker| !worker.selected());
    }
    let mut line = Line::default();
    line.fg(DIM, title);
    let mut drawn = 0;
    for worker in &shown {
        let text = entry(worker);
        let more = shown.len() - drawn - 1;
        let tail = if more > 0 { 5 } else { 0 };
        if line.width + 2 + text.width() + tail > cols {
            break;
        }
        line.plain("  ");
        if worker.selected() {
            line.bold(&text);
        } else {
            line.fg(worker.color(), &text);
        }
        drawn += 1;
    }
    if drawn < shown.len() {
        line.fg(DIM, &format!("  +{}", shown.len() - drawn));
    }
    line.finish(cols)
}

fn render(board: &Board, cols: usize, rows: usize, now: Instant) -> Vec<String> {
    let lang = board.lang;
    let (timed, untimed) = split(board, now);
    let strip_rows = usize::from(!untimed.is_empty());
    let map_rows = rows.saturating_sub(2 + strip_rows);
    if map_rows < MIN_MAP_ROWS || cols * map_rows < timed.len() * MIN_CELLS_EACH {
        let workers: Vec<Worker<'_>> = timed
            .iter()
            .map(|(worker, _)| *worker)
            .chain(untimed.iter().copied())
            .collect();
        return roster(board, &workers, cols, rows, now);
    }
    let mut heading = Line::default();
    heading
        .plain(" ")
        .bold(lang.pick("経過時間順", "By elapsed time"));
    let mut out = vec![heading.finish(cols)];

    let mut canvas = Canvas::new(cols, map_rows);
    if timed.is_empty() {
        let note = lang.pick(
            "開始時刻の分かるワーカーはいません",
            "no worker has a known start time",
        );
        canvas.put(1, map_rows / 2, &fit(note, cols - 2), Some(DIM), false);
    } else {
        let weights: Vec<f64> = timed
            .iter()
            .map(|(_, age)| age.as_secs().max(1) as f64)
            .collect();
        let whole = Area {
            x: 0,
            y: 0,
            w: cols,
            h: map_rows,
        };
        for ((worker, age), area) in timed.iter().zip(squarify(&weights, whole)) {
            draw(&mut canvas, *worker, *age, area);
        }
    }
    out.extend(canvas.lines(cols));
    if strip_rows == 1 {
        out.push(strip(board, &untimed, cols));
    }
    let legend = lang.pick(
        " 面積: 経過時間 · 色: ワーカーの状態",
        " Area: elapsed time · Colour: worker state",
    );
    let mut line = Line::default();
    line.fg(DIM, &fit(legend, cols));
    out.push(line.finish(cols));
    out
}

#[cfg(test)]
mod tests {
    use super::super::fixture::*;
    use super::*;

    const START: u64 = 1_000;

    /// An orchestrator and a worker per `(state, minutes up)`; `None`
    /// minutes is a worker without spawn data.
    fn sample_board(workers: &[(&str, Option<u64>)]) -> (Board, Instant) {
        let now = Instant::now();
        let at = START + 24 * 3600;
        let mut panels = vec![panel(1, None, "lead", "running")];
        for (index, (state, minutes)) in workers.iter().enumerate() {
            let id = index as u64 + 2;
            let worker = panel(id, Some(1), &format!("w{id}"), state);
            panels.push(match minutes {
                Some(minutes) => spawned(worker, &["claude"], at - minutes * 60),
                None => worker,
            });
        }
        let mut board = Board::new(Some(1), Some(99));
        board.update(panels, now);
        board.wall = Some((at, now));
        board.lang = Lang::En;
        board.open_overview(View::Lens(Lens::Treemap));
        (board, now)
    }

    fn lines(board: &Board, cols: usize, rows: usize, now: Instant) -> Vec<String> {
        render(board, cols, rows, now)
            .iter()
            .map(|line| plain(line))
            .collect()
    }

    #[test]
    fn renders_every_line_at_the_pane_width() {
        assert_renders(Lens::Treemap);
        let states = ["running", "permission", "finished", "input", "error"];
        for count in [0, 1, 6, 20] {
            let workers: Vec<(&str, Option<u64>)> = (0..count)
                .map(|i| (states[i % 5], (i % 4 != 3).then_some(1 + 7 * i as u64)))
                .collect();
            let (mut board, now) = sample_board(&workers);
            for lang in [Lang::Ja, Lang::En] {
                board.lang = lang;
                for (cols, rows) in [(80, 24), (120, 40), (200, 60), (24, 6), (40, 10)] {
                    let drawn = board.render(cols, rows, now);
                    assert_eq!(drawn.len(), rows);
                    for line in drawn {
                        assert_eq!(plain(&line).width(), cols, "{count} {cols}: {line:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn rectangles_tile_the_area_exactly() {
        for count in 1..=20usize {
            for (w, h) in [(120, 34), (80, 18), (24, 8), (200, 52), (6, 20), (20, 1)] {
                for skew in [0u32, 1, 3] {
                    let weights: Vec<f64> = (0..count)
                        .map(|i| ((count - i) as f64).powi(skew as i32))
                        .collect();
                    let areas = squarify(&weights, Area { x: 0, y: 0, w, h });
                    assert_eq!(areas.len(), count);
                    let mut covered = vec![0u8; w * h];
                    for area in &areas {
                        assert!(area.w > 0 && area.h > 0, "{count} {w}x{h} {areas:?}");
                        for y in area.y..area.y + area.h {
                            for x in area.x..area.x + area.w {
                                assert!(x < w && y < h, "{area:?}");
                                covered[y * w + x] += 1;
                            }
                        }
                    }
                    assert!(
                        covered.iter().all(|&times| times == 1),
                        "{count} {w}x{h} skew {skew}: {areas:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn area_follows_elapsed_time() {
        let areas = squarify(
            &[3.0, 1.0],
            Area {
                x: 0,
                y: 0,
                w: 40,
                h: 20,
            },
        );
        assert_eq!(
            areas.iter().map(|a| a.w * a.h).collect::<Vec<_>>(),
            [600, 200]
        );
    }

    #[test]
    fn an_exited_worker_stops_growing_when_the_board_sees_it_exit() {
        let (mut board, now) = sample_board(&[("running", Some(10))]);
        let mut exited = spawned(
            panel(2, Some(1), "w2", "running"),
            &["claude"],
            START + 24 * 3600 - 600,
        );
        exited.exit = Some(serde_json::from_value(serde_json::json!({ "code": 0 })).unwrap());
        let seen = now + Duration::from_secs(60);
        board.update(vec![panel(1, None, "lead", "running"), exited], seen);
        board.wall = Some((START + 24 * 3600 + 60, seen));
        let later = seen + Duration::from_secs(3600);
        let worker = tree_workers(&board)[0];
        assert_eq!(age(worker, later), Some(Duration::from_secs(11 * 60)));
    }

    #[test]
    fn a_worker_without_spawn_data_gets_no_area_and_no_time() {
        let (board, now) = sample_board(&[("running", Some(10)), ("permission", None)]);
        let text = lines(&board, 80, 20, now);
        let strip = text.iter().find(|l| l.contains("no start time")).unwrap();
        assert!(strip.contains("w3"), "{strip}");
        assert!(!strip.contains("10m"), "{strip}");
        let map = text[1..text.len() - 2].join("\n");
        assert!(!map.contains("w3"), "{map}");
        assert!(map.contains("10m"), "{map}");
        assert!(text[0].contains("By elapsed time"));
        assert!(
            text.last()
                .unwrap()
                .contains("Area: elapsed time · Colour: worker state")
        );
    }

    #[test]
    fn the_selected_rectangle_has_the_heavy_border() {
        let (mut board, now) =
            sample_board(&[("running", Some(30)), ("input", Some(10)), ("error", None)]);
        assert_eq!(order(&board), [2, 3, 4]);
        board.select(3);
        let text = lines(&board, 80, 20, now).join("\n");
        assert!(text.contains("▶? 2 w3"), "{text}");
        assert_eq!(text.matches('┏').count(), 1, "{text}");
        board.select(4);
        let text = lines(&board, 80, 20, now).join("\n");
        assert!(text.contains("▶× 3 w4"), "{text}");
        assert_eq!(text.matches('┏').count(), 0, "{text}");
    }

    #[test]
    fn a_label_shrinks_from_name_to_number_to_nothing() {
        let (board, _) = sample_board(&[("running", Some(1))]);
        let worker = tree_workers(&board)[0];
        assert_eq!(label(worker, 10).as_deref(), Some("● 1 w2"));
        assert_eq!(label(worker, 4).as_deref(), Some("● 1"));
        assert_eq!(label(worker, 2).as_deref(), Some("1"));
        assert_eq!(label(worker, 0), None);
    }
}
