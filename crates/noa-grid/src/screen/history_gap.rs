use std::ops::Range;

use super::*;

const ROWS_READ_AT_FIRST: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistoryAtRepaint {
    Kept,
    Cleared,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistoryExtent {
    Whole,
    NewestPart,
}

#[derive(Clone, Copy)]
pub(super) struct HistoryGap {
    pub(super) row: usize,
    cuts_a_line: bool,
}

pub(crate) struct KeptHistory {
    scrollback: PagedScrollback,
    rows_evicted: usize,
    viewport_offset: usize,
    gaps: Vec<HistoryGap>,
    clears: u64,
}

#[derive(Clone)]
struct Stretch {
    rows: Range<usize>,
    cuts_a_line: bool,
}

enum Piece<'a> {
    Kept(Stretch),
    Filled(&'a str),
}

pub(crate) struct FetchedHistory<'a> {
    pub(crate) text: &'a str,
    pub(crate) above_the_rows_here: usize,
    pub(crate) extent: HistoryExtent,
}

struct Found {
    stretch: usize,
    text: Range<usize>,
}

impl Screen {
    pub(crate) fn history_clears(&self) -> u64 {
        self.history_clears
    }

    pub(crate) fn set_history_clears(&mut self, clears: u64) {
        self.history_clears = clears;
    }

    pub(crate) fn take_history(&mut self) -> KeptHistory {
        let mut emptied = PagedScrollback::new(self.scrollback.limit_bytes());
        emptied.set_limit_lines(self.scrollback.limit_lines());
        KeptHistory {
            scrollback: std::mem::replace(&mut self.scrollback, emptied),
            rows_evicted: self.rows_evicted,
            viewport_offset: std::mem::take(&mut self.viewport_offset),
            gaps: std::mem::take(&mut self.history_gaps),
            clears: self.history_clears,
        }
    }

    pub(crate) fn put_history_back_above_a_gap(&mut self, kept: KeptHistory) {
        let mut below = std::mem::replace(&mut self.scrollback, kept.scrollback);
        self.rows_evicted = kept.rows_evicted;
        self.history_gaps = kept.gaps;
        self.history_clears = kept.clears;
        self.end_history_in_a_gap();
        let rows_below = below.len();
        below.for_each_row(0..rows_below, |_, row| {
            self.rows_evicted += self.scrollback.push_row(row);
        });
        if kept.viewport_offset > 0 {
            self.viewport_offset = kept.viewport_offset + rows_below;
        }
        self.clamp_viewport();
    }

    fn end_history_in_a_gap(&mut self) {
        self.history_gaps.retain(|gap| gap.row > self.rows_evicted);
        let row = self.rows_evicted + self.scrollback.len();
        if self.history_gaps.last().is_some_and(|gap| gap.row == row) {
            return;
        }
        let newest = self.scrollback.len().checked_sub(1);
        let cuts_a_line = newest
            .and_then(|y| self.scrollback.row(y))
            .is_some_and(|row| row.wrapped);
        if cuts_a_line {
            for mut row in self.scrollback.take_tail(1) {
                row.wrapped = false;
                self.rows_evicted += self.scrollback.push_row(&row);
            }
        }
        self.history_gaps.push(HistoryGap { row, cuts_a_line });
    }

    pub(crate) fn has_history_gap(&self) -> bool {
        !self.history_gaps.is_empty()
    }

    pub(crate) fn forget_history_gaps(&mut self) {
        self.history_gaps.clear();
    }

    fn rows_above(&self, gap: HistoryGap) -> usize {
        gap.row
            .saturating_sub(self.rows_evicted)
            .min(self.scrollback.len())
    }

    pub(super) fn rows_above_the_last_gap(&self) -> usize {
        self.history_gaps
            .last()
            .map_or(0, |gap| self.rows_above(*gap))
    }

    pub(super) fn gaps_after_reflow(&self, lines: &[LineRemap]) -> Vec<HistoryGap> {
        let moved = |gap: &HistoryGap| {
            let old_row = self.rows_above(*gap);
            let line = lines.partition_point(|line| line.old_start < old_row);
            HistoryGap {
                row: lines.get(line).map_or(0, |line| line.new_base),
                ..*gap
            }
        };
        self.history_gaps.iter().map(moved).collect()
    }

    pub(super) fn put_gaps_back(&mut self, gaps: Vec<HistoryGap>, rows_dropped: usize) {
        self.history_gaps = gaps;
        for gap in &mut self.history_gaps {
            gap.row = self.rows_evicted + gap.row.saturating_sub(rows_dropped);
        }
    }

    pub(crate) fn text_below_the_gap(&self) -> Option<String> {
        self.text_snapshot_from(self.rows_above_the_last_gap())?
            .into_text()
    }

    pub(crate) fn fill_history_gaps(&mut self, fetched: FetchedHistory<'_>) -> isize {
        let stretches = self.stretches_above_the_gaps();
        let pieces = self.arrange(&stretches, fetched);
        let first_row_below = self.rows_above_the_last_gap();
        self.history_gaps.clear();
        self.rebuild_history(&pieces, first_row_below)
    }

    fn stretches_above_the_gaps(&self) -> Vec<Stretch> {
        let mut start = 0;
        let mut stretches = Vec::new();
        for gap in &self.history_gaps {
            let rows = start..self.rows_above(*gap);
            start = rows.end;
            if !rows.is_empty() {
                stretches.push(Stretch {
                    rows,
                    cuts_a_line: gap.cuts_a_line,
                });
            }
        }
        stretches
    }

    fn arrange<'a>(&self, stretches: &[Stretch], fetched: FetchedHistory<'a>) -> Vec<Piece<'a>> {
        let FetchedHistory {
            text,
            above_the_rows_here,
            extent,
        } = fetched;
        let mut from_the_bottom = Vec::new();
        let mut above = stretches;
        let mut unplaced = above_the_rows_here;
        let mut reach = text.len();
        while let Some(lowest) = above.last() {
            let found = self.lowest_found_in(&text[..unplaced], above).or_else(|| {
                self.lowest_found_in(&text[..reach], &above[above.len() - 1..])
                    .map(|found| Found {
                        stretch: above.len() - 1,
                        ..found
                    })
            });
            let (stretch, in_the_text) = match &found {
                Some(found) => (above[found.stretch].clone(), found.text.clone()),
                None => {
                    let (end, _) = self.end_of(lowest, reach);
                    let shared = suffix_prefix_overlap(end.as_bytes(), &text.as_bytes()[..reach]);
                    if shared == 0 && extent == HistoryExtent::Whole {
                        break;
                    }
                    let all_above = Stretch {
                        rows: 0..lowest.rows.end,
                        cuts_a_line: lowest.cuts_a_line && shared > 0,
                    };
                    (all_above, 0..shared)
                }
            };
            let below = in_the_text.end.saturating_sub(unplaced);
            let (kept, removed) = self.without_the_last_bytes(stretch, below);
            let filled_from = in_the_text.end.saturating_sub(removed).min(unplaced);
            from_the_bottom.push(Piece::Filled(&text[filled_from..unplaced]));
            if !kept.rows.is_empty() {
                from_the_bottom.push(Piece::Kept(kept));
            }
            unplaced = in_the_text.start.min(unplaced);
            reach = unplaced;
            above = match found {
                Some(found) => &above[..found.stretch],
                None => &[],
            };
        }
        from_the_bottom.push(Piece::Filled(&text[..unplaced]));
        from_the_bottom.reverse();
        from_the_bottom
    }

    fn without_the_last_bytes(&self, stretch: Stretch, bytes: usize) -> (Stretch, usize) {
        let Stretch {
            mut rows,
            mut cuts_a_line,
        } = stretch;
        let mut removed = 0;
        while removed < bytes
            && !rows.is_empty()
            && let Some(row) = self.scrollback.row(rows.end - 1)
        {
            let mut text = String::new();
            Self::push_selected_row_text(&row, 0, row.cells.len() - 1, &mut text);
            removed += text.len() + usize::from(!row.wrapped && !cuts_a_line);
            rows.end -= 1;
            cuts_a_line = !rows.is_empty()
                && self
                    .scrollback
                    .row(rows.end - 1)
                    .is_some_and(|row| row.wrapped);
        }
        (Stretch { rows, cuts_a_line }, removed)
    }

    fn lowest_found_in(&self, text: &str, stretches: &[Stretch]) -> Option<Found> {
        let mut bytes_left = text.len();
        for (index, stretch) in stretches.iter().enumerate().rev() {
            let (end, is_all_of_it) = self.end_of(stretch, bytes_left);
            bytes_left = bytes_left.checked_sub(end.len())?;
            if is_all_of_it && let Some(at) = text.rfind(&end) {
                return Some(Found {
                    stretch: index,
                    text: at..at + end.len(),
                });
            }
        }
        None
    }

    fn end_of(&self, stretch: &Stretch, bytes: usize) -> (String, bool) {
        let Range { start, end } = stretch.rows;
        let mut count = ROWS_READ_AT_FIRST;
        loop {
            let first = end.saturating_sub(count).max(start);
            let rows = Selection::new(
                SelectionPoint::new(0, first),
                SelectionPoint::new(u16::MAX, end - 1),
            );
            let mut text = self.text_snapshot(rows).into_text().unwrap_or_default();
            if !stretch.cuts_a_line {
                text.push('\n');
            }
            if first == start || text.len() > bytes {
                return (text, first == start);
            }
            count *= 4;
        }
    }

    fn rebuild_history(&mut self, pieces: &[Piece<'_>], first_row_below: usize) -> isize {
        let old_len = self.scrollback.len();
        let untouched = match pieces {
            [Piece::Filled(""), Piece::Kept(top), ..] if top.rows.start == 0 => top.rows.end - 1,
            _ => 0,
        };
        let taken = self.scrollback.take_tail(old_len - untouched);
        let mut history = HistoryWriter {
            scrollback: &mut self.scrollback,
            cols: self.cols,
            line_across_a_seam: None,
            pushed: 0,
            evicted: 0,
        };
        for piece in pieces {
            match piece {
                Piece::Kept(Stretch { rows, cuts_a_line }) => {
                    let first = rows.start.max(untouched) - untouched;
                    let rows = &taken[first..rows.end - untouched];
                    if *cuts_a_line {
                        let (last, others) = rows.split_last().expect("no stretch is empty");
                        history.push_all(others);
                        history.go_on_after(&last.cells[..width_of_text(last)]);
                    } else {
                        history.push_all(rows);
                    }
                }
                Piece::Filled("") => {}
                Piece::Filled(text) => {
                    let (rows, last_width) = Self::plain_text_rows(text, self.cols);
                    match rows.split_last() {
                        Some((last, others)) if !text.ends_with('\n') => {
                            history.push_all(others);
                            history.go_on_after(&last.cells[..last_width]);
                        }
                        _ => history.push_all(&rows),
                    }
                }
            }
        }
        history.end_at_the_last_seam();
        history.push_all(&taken[first_row_below - untouched..]);

        let HistoryWriter {
            pushed, evicted, ..
        } = history;
        let moved = (untouched + pushed) as isize - old_len as isize;
        self.rows_evicted += evicted;
        for placement in &mut self.kitty_placements {
            placement.anchor_abs_row = placement.anchor_abs_row.saturating_add_signed(moved);
        }
        self.selection = None;
        self.search.clear();
        self.scroll_shift = 0;
        self.clamp_viewport();
        moved
    }
}

struct HistoryWriter<'a> {
    scrollback: &'a mut PagedScrollback,
    cols: u16,
    line_across_a_seam: Option<Vec<Cell>>,
    pushed: usize,
    evicted: usize,
}

impl HistoryWriter<'_> {
    fn push_all(&mut self, rows: &[Row]) {
        for row in rows {
            let Some(line) = &mut self.line_across_a_seam else {
                self.push(row);
                continue;
            };
            line.extend_from_slice(&row.cells[..width_of_content(row)]);
            if !row.wrapped {
                self.lay_out_the_line(false);
            }
        }
    }

    fn go_on_after(&mut self, cells: &[Cell]) {
        self.line_across_a_seam
            .get_or_insert_default()
            .extend_from_slice(cells);
    }

    fn end_at_the_last_seam(&mut self) {
        self.lay_out_the_line(true);
    }

    fn lay_out_the_line(&mut self, goes_on_below: bool) {
        let Some(line) = self.line_across_a_seam.take() else {
            return;
        };
        let blank = Cell::default();
        let pool = &mut Vec::new();
        let mut rows = Screen::reflow_cells(&line, self.cols, &blank, false, Vec::new(), pool).rows;
        if goes_on_below && let Some((last, others)) = rows.split_last_mut() {
            last.wrapped = true;
            let above: usize = others.iter().map(width_of_content).sum();
            if line.len() - above + 1 == usize::from(self.cols) {
                last.cells[line.len() - above]
                    .attrs
                    .insert(CellAttrs::WIDE_PAD);
                last.mark_all();
            }
        }
        rows.iter().for_each(|row| self.push(row));
    }

    fn push(&mut self, row: &Row) {
        self.evicted += self.scrollback.push_row(row);
        self.pushed += 1;
    }
}

fn width_of_text(row: &Row) -> usize {
    let is_trimmed = |cell: &Cell| {
        cell.ch == ' '
            && cell.combining().is_empty()
            && !cell.attrs.contains(CellAttrs::WIDE_SPACER)
    };
    row.cells
        .iter()
        .rposition(|cell| !is_trimmed(cell))
        .map_or(0, |x| x + 1)
}

fn width_of_content(row: &Row) -> usize {
    if row.wrapped {
        row.cells.len() - usize::from(row.ends_with_wide_pad())
    } else {
        let blank = Cell::default();
        let last = row.cells.iter().rposition(|cell| *cell != blank);
        last.map_or(0, |x| x + 1)
    }
}

/// Length of the longest suffix of `text` that `next` begins with.
pub fn suffix_prefix_overlap(text: &[u8], next: &[u8]) -> usize {
    let pattern = &next[..next.len().min(text.len())];
    if pattern.is_empty() {
        return 0;
    }

    let mut prefix = vec![0; pattern.len()];
    for index in 1..pattern.len() {
        let mut matched = prefix[index - 1];
        while matched > 0 && pattern[index] != pattern[matched] {
            matched = prefix[matched - 1];
        }
        if pattern[index] == pattern[matched] {
            matched += 1;
        }
        prefix[index] = matched;
    }

    let mut matched = 0;
    for &byte in text {
        while matched > 0 && (matched == pattern.len() || byte != pattern[matched]) {
            matched = prefix[matched - 1];
        }
        if byte == pattern[matched] {
            matched += 1;
        }
    }
    matched
}
