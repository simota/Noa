//! Batched application of ground-state line floods of any text.
//!
//! [`Screen::apply_text_line_batch`] is the general sibling of
//! [`super::line_batch`]'s ASCII batches, for `Handler::print_text_lines`
//! spans: SGRs may fall anywhere in a line and text may be any scalars that
//! print as cells of their own. Builds, logs and test runs color single words
//! and mix scripts, so without it nearly every one of their lines was written
//! to the grid cell by cell only to be read back into history.
//!
//! Each line is parsed into cell units and style runs before anything is
//! committed, so a line the batch cannot take (a combining mark, a pen that
//! scrolls in another blank)
//! just ends the batch before it.

use std::ops::Range;

use noa_core::Color;
use noa_vt::{TextToken, TextTokens};

use super::line_batch::{BatchRow, StyleMemo};
use super::*;
use crate::scrollback::{
    MAX_TEXT_RUNS, PagedScrollback, TextRow, TextUnit, wide_units, write_units,
};

/// The parsed lines of a batch, one unit per cell: ASCII lines as bytes, the
/// others as [`wide_units`]-style UTF-16.
#[derive(Default)]
struct BatchText {
    ascii: Vec<u8>,
    units: Vec<u16>,
    /// Per style run of a line, the line's cell it ends before and a blank
    /// carrying its style.
    runs: Vec<(usize, Cell)>,
}

/// A row of a line: `cells` of it, printed at column `start`.
struct TextRec {
    start: usize,
    cells: Range<usize>,
    /// Where the line starts, in `units` if `wide` and in `ascii` otherwise.
    line: usize,
    wide: bool,
    runs: Range<usize>,
    wrapped: bool,
}

impl TextRec {
    fn row<'a, U>(
        &self,
        text: &'a [U],
        runs: &'a [(usize, Cell)],
        cols: u16,
        blank: Cell,
    ) -> TextRow<'a, U> {
        TextRow {
            text: &text[self.line + self.cells.start..self.line + self.cells.end],
            start: self.start,
            runs: &runs[self.runs.clone()],
            offset: self.cells.start,
            cols,
            wrapped: self.wrapped,
            blank,
        }
    }
}

fn write_row<U: TextUnit>(row: &TextRow<U>, cells: &mut [Cell]) {
    for (start, end, template) in row.runs_in(row.text.len()) {
        write_units(&mut cells[start..end], &row.text[start..end], *template);
    }
}

impl BatchRow for TextRec {
    type Text = BatchText;

    fn columns(&self) -> Range<usize> {
        self.start..self.start + self.cells.len()
    }

    fn wrapped(&self) -> bool {
        self.wrapped
    }

    fn seal(
        &self,
        text: &BatchText,
        cols: u16,
        blank: &Cell,
        scrollback: &mut PagedScrollback,
    ) -> usize {
        if self.wide {
            scrollback.push_text_row(&self.row(&text.units, &text.runs, cols, *blank))
        } else {
            scrollback.push_text_row(&self.row(&text.ascii, &text.runs, cols, *blank))
        }
    }

    fn write(&self, text: &BatchText, cells: &mut [Cell]) {
        let blank = Cell::default();
        if self.wide {
            write_row(&self.row(&text.units, &text.runs, 0, blank), cells);
        } else {
            write_row(&self.row(&text.ascii, &text.runs, 0, blank), cells);
        }
    }
}

/// A line parsed into [`BatchText`].
struct ParsedLine {
    /// Where its text starts, as in [`TextRec`].
    line: usize,
    wide: bool,
    cells: usize,
    runs: Range<usize>,
    last_printed: Option<char>,
    crlf: bool,
}

impl BatchText {
    /// Parse the line at the head of `tokens`, moving `screen`'s pen past it.
    /// `None` if the batch, which scrolls in blanks of background `blank`,
    /// cannot take the line printed at column `x`: the pen and `tokens` are
    /// then wherever parsing stopped.
    fn parse_line(
        &mut self,
        tokens: &mut TextTokens<'_>,
        screen: &mut Screen,
        memo: &mut StyleMemo,
        sgr: &mut Vec<noa_vt::SgrAttr>,
        blank: Color,
        x: usize,
    ) -> Option<ParsedLine> {
        let ascii_start = self.ascii.len();
        let units_start = self.units.len();
        let runs_start = self.runs.len();
        let cols = usize::from(screen.cols);
        let mut wide = false;
        // Whether a wrap inside the line scrolls in the batch's blank.
        let mut wraps_clean = true;
        let mut last = None;
        let mut template = screen.pen_template();
        let crlf = loop {
            match tokens.next()? {
                TextToken::Sgr(unit) => {
                    let pen = screen.cursor.pen();
                    template = match memo.lookup(&pen, unit, &[]) {
                        Some(known) => {
                            screen.cursor.set_pen(known.pen_after);
                            known.template
                        }
                        None => {
                            screen.apply_plain_sgr_run(unit, sgr);
                            let template = screen.pen_template();
                            memo.insert(pen, unit, &[], template, screen.cursor.pen());
                            template
                        }
                    };
                }
                TextToken::Text(text, ascii) => {
                    if ascii && !wide {
                        self.ascii.extend_from_slice(text.as_bytes());
                    } else {
                        if !wide {
                            wide = true;
                            let line = &self.ascii[ascii_start..];
                            self.units.extend(line.iter().map(|&b| u16::from(b)));
                            self.ascii.truncate(ascii_start);
                        }
                        if ascii {
                            self.units.extend(text.bytes().map(u16::from));
                        } else {
                            for c in text.chars() {
                                match Screen::plain_width(c) {
                                    1 => self.units.push(u16::try_from(c as u32).ok()?),
                                    2 if cols > 1 => {
                                        let cells = self.units.len() - units_start;
                                        if (x + cells) % cols == cols - 1 {
                                            self.push_wide_pad(cells, runs_start, &template);
                                        }
                                        self.units.extend(wide_units(c));
                                    }
                                    _ => return None,
                                }
                            }
                        }
                    }
                    last = text.chars().next_back();
                    wraps_clean &= template.bg == blank;
                    let end = if wide {
                        self.units.len() - units_start
                    } else {
                        self.ascii.len() - ascii_start
                    };
                    self.runs.push((end, template));
                }
                TextToken::End { crlf } => break crlf,
            }
        };
        let cells = self.runs[runs_start..].last().map_or(0, |&(end, _)| end);
        if cells > cols - x && !wraps_clean
            || screen.cursor.bg != blank
            || self.runs.len() - runs_start > MAX_TEXT_RUNS
        {
            return None;
        }
        Some(ParsedLine {
            line: if wide { units_start } else { ascii_start },
            wide,
            cells,
            runs: runs_start..self.runs.len(),
            last_printed: last,
            crlf,
        })
    }
}

impl BatchText {
    /// Fill the last column of a row, cell `cells` of the line, that a wide
    /// glyph does not fit: a blank in the pen of `template` that is flagged
    /// as filler (see `Screen::mark_wide_pad_with_pen`).
    fn push_wide_pad(&mut self, cells: usize, runs_start: usize, template: &Cell) {
        if self.runs[runs_start..].last().map_or(0, |&(end, _)| end) < cells {
            self.runs.push((cells, *template));
        }
        let mut pad = Cell {
            hyperlink: None,
            ..*template
        };
        pad.attrs.insert(CellAttrs::WIDE_PAD);
        self.units.push(u16::SPACE);
        self.runs.push((cells + 1, pad));
    }
}

impl Screen {
    /// Apply as many of the lines of `data` (a `Handler::print_text_lines`
    /// span) as one batched scroll as it can take, returning the bytes
    /// consumed. The caller guarantees that autowrap is on, insert mode off
    /// and the active charset ASCII, that [`Self::can_batch_lines`], and that
    /// the cursor's row was scrolled in by the line feed before `data`.
    pub(crate) fn apply_text_line_batch(&mut self, data: &str, lnm: bool) -> usize {
        debug_assert!(self.can_batch_lines() && !self.cursor.pending_wrap);
        let cols = usize::from(self.cols);
        let mut batch = self.begin_batch::<TextRec>();
        let blank = batch.blank.bg;
        let mut text = BatchText::default();
        let mut memo = StyleMemo::default();
        let mut sgr = Vec::new();
        let mut x = usize::from(self.cursor.x);
        let mut last_printed = None;
        let mut rest = TextTokens::new(data);
        while !rest.remainder().is_empty() {
            let pen = self.cursor.pen();
            let mut tokens = rest.clone();
            let parsed = text.parse_line(&mut tokens, self, &mut memo, &mut sgr, blank, x);
            let Some(line) = parsed else {
                self.cursor.set_pen(pen);
                break;
            };
            rest = tokens;
            last_printed = line.last_printed.or(last_printed);
            let mut start = 0;
            loop {
                let end = line.cells.min(start + cols - x);
                let wrapped = end < line.cells;
                let rec = TextRec {
                    start: x,
                    cells: start..end,
                    line: line.line,
                    wide: line.wide,
                    runs: line.runs.clone(),
                    wrapped,
                };
                self.emit_batch_row(&mut batch, rec, &text);
                if !wrapped {
                    // A full row latches the wrap with the cursor on its last
                    // column; the line feed then clears the latch.
                    x = (x + end - start).min(cols - 1);
                    break;
                }
                start = end;
                x = 0;
            }
            if line.crlf || lnm {
                x = 0;
            }
        }
        self.finish_batch(batch, &text);
        self.cursor.x = x as u16;
        if last_printed.is_some() {
            self.last_printed = last_printed;
        }
        data.len() - rest.remainder().len()
    }
}
