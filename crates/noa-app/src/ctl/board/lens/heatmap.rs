//! Activity heatmap: a row per worker, a cell per span of time, newest at
//! the right, shaded by how often its screen changed when the board read
//! it and coloured by the state it was in.

use std::collections::VecDeque;

use super::*;

pub(super) const SPEC: Spec = Spec {
    render,
    order: tree_order,
    key: no_keys,
    help: &[],
};

const BUCKET: Duration = Duration::from_secs(5);
const BUCKETS_KEPT: usize = 4 * 60 * 60 / 5;
/// Buckets a drawn cell may stand for: 5s 10s 30s 1m 2m 5m 10m 30m.
const SCALES: [u64; 8] = [1, 2, 6, 12, 24, 60, 120, 360];
const NAME_COLS: usize = 16;
const SHORT_NAME_COLS: usize = 8;
const MIN_CELLS: usize = 8;
const MIN_ROWS: usize = 4;

#[derive(Clone, Copy, Default)]
struct Bucket {
    reads: u32,
    changes: u32,
    status: Option<Status>,
}

impl Bucket {
    fn add(&mut self, other: Bucket) {
        self.reads += other.reads;
        self.changes += other.changes;
        if other.status.map(severity) >= self.status.map(severity) {
            self.status = other.status;
        }
    }
}

struct Trail {
    first: u64,
    buckets: VecDeque<Bucket>,
    checked: Instant,
    /// Since when the screen has been read without a gap.
    watched: Instant,
    changed: Option<Instant>,
}

/// What the board saw each worker's screen do, bucket by bucket.
#[derive(Default)]
pub(in super::super) struct Activity {
    epoch: Option<Instant>,
    trails: HashMap<u64, Trail>,
}

impl Activity {
    /// A read of `pane` at `now` that followed one at `before` closely
    /// enough for `changed` to have happened between the two.
    pub(in super::super) fn record(
        &mut self,
        pane: u64,
        (before, now): (Instant, Instant),
        status: Status,
        changed: bool,
    ) {
        let epoch = *self.epoch.get_or_insert(now);
        let index = bucket_at(epoch, now);
        let trail = self.trails.entry(pane).or_insert_with(|| Trail {
            first: index,
            buckets: VecDeque::new(),
            checked: before,
            watched: before,
            changed: None,
        });
        if before > trail.checked {
            trail.watched = before;
            trail.changed = None;
        }
        trail.checked = now;
        if changed {
            trail.changed = Some(now);
        }
        while trail.first + (trail.buckets.len() as u64) <= index {
            trail.buckets.push_back(Bucket::default());
        }
        while trail.buckets.len() > BUCKETS_KEPT {
            trail.buckets.pop_front();
            trail.first += 1;
        }
        if let Some(bucket) = index
            .checked_sub(trail.first)
            .and_then(|at| trail.buckets.get_mut(at as usize))
        {
            bucket.add(Bucket {
                reads: 1,
                changes: u32::from(changed),
                status: Some(status),
            });
        }
    }

    pub(in super::super) fn retain(&mut self, live: &[u64]) {
        self.trails.retain(|pane, _| live.contains(pane));
    }

    /// `width` cells of `per` buckets each, the last holding `now`.
    fn cells(&self, pane: u64, now: Instant, per: u64, width: usize) -> Vec<Bucket> {
        let mut cells = vec![Bucket::default(); width];
        let (Some(epoch), Some(trail)) = (self.epoch, self.trails.get(&pane)) else {
            return cells;
        };
        let newest = bucket_at(epoch, now) / per;
        for (offset, bucket) in trail.buckets.iter().enumerate() {
            let group = (trail.first + offset as u64) / per;
            let back = newest.saturating_sub(group) as usize;
            if back < width {
                cells[width - 1 - back].add(*bucket);
            }
        }
        cells
    }

    /// The finest scale at which all the board has watched fits `width`.
    fn scale(&self, now: Instant, width: usize) -> u64 {
        let newest = self.epoch.map_or(0, |epoch| bucket_at(epoch, now));
        SCALES
            .into_iter()
            .find(|per| newest / per < width as u64)
            .unwrap_or(SCALES[SCALES.len() - 1])
    }

    /// How long ago `pane`'s screen last changed, and whether that is only
    /// a lower bound (no change seen while watched). `None` while the board
    /// is not reading it.
    fn quiet(&self, pane: u64, now: Instant) -> Option<(Duration, bool)> {
        let trail = self.trails.get(&pane)?;
        if now.saturating_duration_since(trail.checked) > MOVED_GAP {
            return None;
        }
        let from = trail.changed.unwrap_or(trail.watched);
        Some((now.saturating_duration_since(from), trail.changed.is_none()))
    }
}

fn bucket_at(epoch: Instant, now: Instant) -> u64 {
    now.saturating_duration_since(epoch).as_secs() / BUCKET.as_secs()
}

fn severity(status: Status) -> u8 {
    match status {
        Status::Error => 2,
        status if status.failed() => 2,
        status if status.group() == Group::Needs => 1,
        _ => 0,
    }
}

/// The glyph of a cell, its ink and how many sevenths of that ink's light
/// it is drawn in; `None` where the screen was not read.
fn shade(bucket: Bucket) -> Option<(&'static str, Ink, usize)> {
    let status = bucket.status.filter(|_| bucket.reads > 0)?;
    let level = match bucket.changes * 4 / bucket.reads {
        _ if bucket.changes == 0 => 0,
        0 => 1,
        1 => 2,
        2 => 3,
        _ => 4,
    };
    const GLYPHS: [&str; 5] = ["░", "░", "▒", "▓", "█"];
    Some(match severity(status) {
        2 => (GLYPHS[level], RED, FULL),
        1 => (GLYPHS[level], ORANGE, FULL),
        _ if level == 0 => ("·", BORDER, FULL),
        _ => (GLYPHS[level], GREEN, level + 3),
    })
}

/// An ink at its own light.
const FULL: usize = 7;

/// `ink` at `sevenths` of its light: the quieter a cell, the darker.
fn dimmed(ink: Ink, sevenths: usize) -> Rgb {
    let Rgb { r, g, b } = ink_rgb(ink);
    let scale = |part: u8| (usize::from(part) * sevenths / FULL) as u8;
    Rgb::new(scale(r), scale(g), scale(b))
}

fn quiet_text(span: Duration, at_least: bool, lang: Lang) -> String {
    let span = duration_text(span, lang);
    let (ja, en) = if at_least { ("以上", "+") } else { ("", "") };
    lang.pick(format!("静か {span}{ja}"), format!("quiet {span}{en}"))
}

fn render(board: &Board, cols: usize, rows: usize, now: Instant) -> Vec<String> {
    let workers = tree_workers(board);
    let lang = board.lang;
    let tag_cols = workers
        .iter()
        .map(|worker| worker.tag().width())
        .max()
        .unwrap_or(1);
    let longest = workers
        .iter()
        .map(|worker| worker.name().width())
        .max()
        .unwrap_or(0);
    let quiet_cols = lang.pick(15, 10);
    // " ▶ " tag " " mark " " name " " cells " " quiet " "
    let fixed = 3 + tag_cols + 3 + 1 + 1 + quiet_cols + 1;
    let fitting = [NAME_COLS, SHORT_NAME_COLS].into_iter().find_map(|cap| {
        let name_cols = longest.min(cap);
        let cells = cols.checked_sub(fixed + name_cols)?;
        (cells >= MIN_CELLS).then_some((name_cols, cells))
    });
    let Some((name_cols, width)) = fitting.filter(|_| rows >= MIN_ROWS) else {
        return roster(board, &workers, cols, rows, now);
    };
    let per = board.activity.scale(now, width);
    let cell = BUCKET * per as u32;
    let indent = 3 + tag_cols + 3 + name_cols + 1;

    let mut heading = Line::default();
    let title = lang.pick("活動ヒートマップ", "Activity heatmap");
    let scale = duration_text(cell, lang);
    heading.plain(" ").bold(title).fg(
        DIM,
        &lang.pick(
            format!(" · 1 マス = {scale}"),
            format!(" · 1 cell = {scale}"),
        ),
    );
    let mut out = vec![heading.finish(cols)];

    let legend = legend(lang, cols);
    let spare = if rows > MIN_ROWS { legend.len() } else { 1 };
    let line = |worker: Worker<'_>| {
        let color = worker.color();
        let selected = worker.selected();
        let mut line = Line::default();
        line.plain(" ")
            .fg(color, if selected { "▶ " } else { "  " })
            .plain(&format!("{:>tag_cols$} ", worker.tag()))
            .fg(color, worker.mark())
            .plain(" ");
        let name = pad(&worker.name(), name_cols);
        if selected {
            line.bold(&name);
        } else {
            line.plain(&name);
        }
        line.plain(" ");
        for bucket in board.activity.cells(worker.pane(), now, per, width) {
            match shade(bucket) {
                Some((glyph, color, sevenths)) => {
                    line.rgb(dimmed(board.ink(color), sevenths), glyph)
                }
                None => line.plain(" "),
            };
        }
        if let Some((span, at_least)) = board.activity.quiet(worker.pane(), now) {
            let stuck = worker.group() == Group::Working && span >= QUIET_AFTER;
            let color = if stuck { board.ink(ORANGE) } else { DIM };
            line.plain(" ").fg(color, &quiet_text(span, at_least, lang));
        }
        vec![line.finish(cols)]
    };
    let room = rows.saturating_sub(out.len() + 1 + spare);
    out.extend(scrolled(board, &workers, line, 1, cols, room));

    let oldest = duration_text(cell * width as u32, lang);
    let oldest = lang.pick(format!("{oldest}前"), format!("-{oldest}"));
    let newest = lang.pick("今", "now");
    let mut axis = Line::default();
    axis.plain(&" ".repeat(indent)).fg(DIM, &oldest);
    let gap = width.saturating_sub(oldest.width() + newest.width());
    axis.fg(BORDER, &"─".repeat(gap)).fg(DIM, newest);
    out.push(axis.finish(cols));
    out.extend(legend.into_iter().take(spare));
    out
}

/// The keys to the cells and what they measure, over one line or two.
fn legend(lang: Lang, cols: usize) -> Vec<String> {
    let mut keys = Line::default();
    keys.plain(" ")
        .fg(BORDER, "·")
        .fg(DIM, lang.pick(" 静か  ", " Quiet  "))
        .rgb(dimmed(GREEN, 4), "░")
        .rgb(dimmed(GREEN, 5), "▒")
        .rgb(dimmed(GREEN, 6), "▓")
        .rgb(dimmed(GREEN, FULL), "█")
        .fg(DIM, lang.pick(" 活動  ", " Active  "))
        .fg(ORANGE, "░▓")
        .fg(DIM, lang.pick(" 対応待ち  ", " Wait  "))
        .fg(RED, "░▓")
        .fg(DIM, lang.pick(" エラー", " Error"));
    let note = lang.pick(
        "活動は画面出力の観測で、進捗ではありません",
        "activity is observed output, not progress",
    );
    if keys.width + 3 + note.width() <= cols {
        keys.fg(DIM, " · ").fg(DIM, note);
        return vec![keys.finish(cols)];
    }
    let mut second = Line::default();
    second
        .plain(" ")
        .fg(DIM, &fit(note, cols.saturating_sub(1)));
    vec![keys.finish(cols), second.finish(cols)]
}

#[cfg(test)]
mod tests {
    use super::super::fixture::*;
    use super::*;

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    /// A board of `workers` whose screens were read every second for
    /// `span` seconds; `changes(pane, second)` says whether one changed.
    fn watched(workers: usize, span: u64, changes: impl Fn(u64, u64) -> bool) -> (Board, Instant) {
        let mut board = board(workers);
        board.lang = Lang::En;
        board.open_overview(View::Lens(Lens::Heatmap));
        let start = Instant::now();
        let mut texts = HashMap::new();
        for second in 0..=span {
            for pane in 2..workers as u64 + 2 {
                let text = texts.entry(pane).or_insert(0u64);
                if changes(pane, second) {
                    *text += 1;
                }
                let screen = format!("output {text}\n");
                board.set_screen_at(pane, &screen, start + secs(second));
            }
        }
        (board, start + secs(span))
    }

    fn lines(board: &Board, cols: usize, rows: usize, now: Instant) -> Vec<String> {
        render(board, cols, rows, now)
            .iter()
            .map(|line| plain(line))
            .collect()
    }

    fn row<'a>(lines: &'a [String], name: &str) -> &'a str {
        lines.iter().find(|line| line.contains(name)).unwrap()
    }

    #[test]
    fn renders_every_line_at_the_pane_width() {
        super::super::fixture::assert_renders(Lens::Heatmap);
        for workers in [0, 1, 6, 20] {
            let (mut board, now) = watched(workers, 90, |_, second| second % 3 == 0);
            for lang in [Lang::Ja, Lang::En] {
                board.lang = lang;
                for (cols, rows) in [(80, 24), (120, 40), (200, 60)] {
                    let drawn = board.render(cols, rows, now);
                    assert_eq!(drawn.len(), rows);
                    for line in drawn {
                        assert_eq!(plain(&line).width(), cols, "{workers} {line:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_busy_screen_is_darker_than_a_still_one_and_unread_time_is_blank() {
        let (board, now) = watched(1, 39, |_, second| second < 20);
        let cells = board.activity.cells(2, now, 1, 10);
        let drawn: String = cells
            .iter()
            .map(|cell| shade(*cell).map_or(" ", |(glyph, ..)| glyph))
            .collect();
        assert_eq!(drawn, "  ████····");
    }

    #[test]
    fn hue_follows_the_state_held_in_the_bucket() {
        let bucket = |status, changes| Bucket {
            reads: 4,
            changes,
            status: Some(status),
        };
        let hue = |b| shade(b).map(|(glyph, ink, sevenths)| (glyph, dimmed(ink, sevenths)));
        let rgb = |ink| ink_rgb(ink);
        assert_eq!(hue(bucket(Status::Permission, 0)), Some(("░", rgb(ORANGE))));
        assert_eq!(hue(bucket(Status::Error, 4)), Some(("█", rgb(RED))));
        assert_eq!(hue(bucket(Status::Running, 0)), Some(("·", rgb(BORDER))));
        assert_eq!(hue(bucket(Status::Running, 4)), Some(("█", rgb(GREEN))));
        assert_eq!(hue(Bucket::default()), None);
        let mut mixed = bucket(Status::Error, 0);
        mixed.add(bucket(Status::Running, 4));
        assert!(matches!(mixed.status, Some(Status::Error)));
    }

    #[test]
    fn a_stuck_worker_says_how_long_it_has_been_quiet() {
        let (board, now) = watched(2, 300, |pane, second| {
            pane == 2 && second <= 60 || second % 2 == 0 && pane == 9
        });
        let text = lines(&board, 120, 20, now);
        assert!(row(&text, "w2").contains("quiet 4m"), "{text:?}");
        assert!(!row(&text, "w2").contains("4m+"), "{text:?}");
        assert!(row(&text, "w3").contains("quiet 5m+"), "{text:?}");
        let later = lines(&board, 120, 20, now + secs(30));
        assert!(!row(&later, "w2").contains("quiet"), "{later:?}");
    }

    #[test]
    fn a_read_after_a_gap_dates_no_change() {
        let mut board = board(1);
        let start = Instant::now();
        board.set_screen_at(2, "a\n", start);
        board.set_screen_at(2, "b\n", start + secs(60));
        assert!(board.activity.trails.is_empty());
        board.set_screen_at(2, "b\n", start + secs(61));
        assert_eq!(
            board.activity.quiet(2, start + secs(61)),
            Some((secs(1), true))
        );
    }

    #[test]
    fn the_scale_widens_with_history_and_is_labelled() {
        let (board, now) = watched(1, 600, |_, _| true);
        assert_eq!(board.activity.scale(now, 200), 1);
        assert_eq!(board.activity.scale(now, 50), 6);
        let text = lines(&board, 80, 20, now).join("\n");
        assert!(text.contains("1 cell = 30s"), "{text}");
    }

    #[test]
    fn a_trail_is_capped_and_dropped_with_its_worker() {
        let mut board = board(2);
        let start = Instant::now();
        for hour in 0..10 {
            let at = start + secs(hour * 3600);
            board.activity.record(2, (at, at), Status::Running, true);
        }
        assert!(board.activity.trails[&2].buckets.len() <= BUCKETS_KEPT);
        board.update(vec![panel(1, None, "lead", "running")], start);
        assert!(board.activity.trails.is_empty());
    }

    #[test]
    fn the_selected_row_is_marked_and_scrolled_into_view() {
        let (mut board, now) = watched(20, 10, |_, _| true);
        board.select(21);
        let text = lines(&board, 80, 12, now);
        assert!(row(&text, "w21").contains('▶'), "{text:?}");
        assert_eq!(text.iter().filter(|line| line.contains('▶')).count(), 1);
        assert!(text.iter().any(|line| line.contains("Quiet")), "{text:?}");
    }
}
