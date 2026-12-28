//! Batched application of ground-state ASCII line floods.
//!
//! [`Screen::apply_ascii_line_batch`] consumes a `Handler::print_ascii_lines`
//! span — complete `text (CR)? LF` lines of printable ASCII — as one batched
//! scroll: the rows that scroll off are sealed (or dropped) straight from
//! their byte spans, the grid header rotation runs once for the whole batch,
//! and only the rows still visible at the end are ever written to the live
//! grid. Semantically identical to replaying the span through
//! `print_str`/`execute_c0` per line; every scroll-adjacent piece of
//! bookkeeping (deferred sealing, viewport pinning, tracked points, dirty
//! and `scroll_shift` accounting) is replayed per sealed row in the same
//! order the per-line path produces.
//!
//! [`Screen::apply_sgr_ascii_line_batch`] is the styled sibling
//! (`Handler::print_sgr_ascii_lines` spans, `sgr* text sgr* (CR)? LF`
//! groups): lead SGRs update the pen before a line's text — giving each
//! batched row its own style template — and tail SGRs update it after. One
//! invariant keeps the batch machinery unchanged: every line must leave the
//! at-`LF` blank equal to the batch's entry blank (lines whose pen would
//! scroll a *different* background-erase blank fall back to per-line
//! replay), so all sealed/filled rows share one blank exactly like the
//! plain batch.
//!
//! [`super::text_batch`] batches lines of any text on the same
//! [`BatchScroll`].

use std::collections::VecDeque;
use std::ops::Range;

use noa_vt::{AsciiLines, PlainSgrUnits, SgrAsciiLine, SgrAsciiLines, SgrAttr};

use super::*;
use crate::cell::fill_default;
use crate::cursor::Pen;
use crate::scrollback::{PagedScrollback, write_units};

/// Longest lead+tail byte string the per-call style memo caches. Covers the
/// flood shapes that matter (a multi-param palette lead + reset tail is
/// ~26 bytes); rarer longer edges just re-parse.
const MEMO_KEY_MAX: usize = 48;
/// Entries in the per-call style memo — enough for a rotating palette
/// (drain fixtures cycle 6 styles) plus slack.
const MEMO_ENTRIES: usize = 8;

/// One memoized styled-line outcome: SGR decoding is a pure function of the
/// starting pen and the unit bytes, so `(pen_before, lead ++ tail)` fully
/// determines the line's cell template and the pen it leaves behind.
#[derive(Clone, Copy)]
pub(super) struct StyleMemoEntry {
    pen_before: Pen,
    key: [u8; MEMO_KEY_MAX],
    key_len: u8,
    lead_len: u8,
    pub(super) template: Cell,
    pub(super) pen_after: Pen,
}

/// A tiny per-batch-call LRU-ish ring of styled-line outcomes: a flood
/// repeats a handful of `sgr* text sgr*` shapes thousands of times per
/// span, so after the first few lines every line's template/pen come from
/// a byte-compare instead of a full SGR lex+parse+apply.
#[derive(Default)]
pub(super) struct StyleMemo {
    entries: [Option<StyleMemoEntry>; MEMO_ENTRIES],
    next_slot: usize,
}

impl StyleMemo {
    pub(super) fn lookup(&self, pen: &Pen, lead: &[u8], tail: &[u8]) -> Option<&StyleMemoEntry> {
        let key_len = lead.len() + tail.len();
        if key_len > MEMO_KEY_MAX {
            return None;
        }
        self.entries.iter().flatten().find(|e| {
            e.key_len as usize == key_len
                && e.lead_len as usize == lead.len()
                && e.pen_before == *pen
                && &e.key[..lead.len()] == lead
                && &e.key[lead.len()..key_len] == tail
        })
    }

    pub(super) fn insert(
        &mut self,
        pen_before: Pen,
        lead: &[u8],
        tail: &[u8],
        template: Cell,
        pen_after: Pen,
    ) {
        let key_len = lead.len() + tail.len();
        if key_len > MEMO_KEY_MAX {
            return;
        }
        let mut key = [0u8; MEMO_KEY_MAX];
        key[..lead.len()].copy_from_slice(lead);
        key[lead.len()..key_len].copy_from_slice(tail);
        self.entries[self.next_slot] = Some(StyleMemoEntry {
            pen_before,
            key,
            key_len: key_len as u8,
            lead_len: lead.len() as u8,
            template,
            pen_after,
        });
        self.next_slot = (self.next_slot + 1) % MEMO_ENTRIES;
    }
}

/// One row's worth of pending batch output: a single contiguous slice of the
/// batch span printed starting at `start`, the style template its cells take
/// (per-line in the styled batch), plus the soft-wrap flag the row leaves
/// with. Rows built by the batch are always fresh (they enter the grid on a
/// scroll), so a record fully determines the row's content given the blank.
struct RowRec {
    start: usize,
    span: Range<usize>,
    template: Cell,
    wrapped: bool,
}

/// A row a batch emits, described well enough to be packed into history or
/// written to the grid, whichever its place at the end of the batch calls for.
pub(super) trait BatchRow {
    /// What the batch's rows refer into.
    type Text: ?Sized;
    /// The columns the row's text covers.
    fn columns(&self) -> Range<usize>;
    fn wrapped(&self) -> bool;
    /// Pack the row into `scrollback` as its newest, returning the rows that
    /// evicted.
    fn seal(
        &self,
        text: &Self::Text,
        cols: u16,
        blank: &Cell,
        scrollback: &mut PagedScrollback,
    ) -> usize;
    /// Write the row's text to `cells`, the cells of [`Self::columns`].
    fn write(&self, text: &Self::Text, cells: &mut [Cell]);
}

impl BatchRow for RowRec {
    type Text = [u8];

    #[inline]
    fn columns(&self) -> Range<usize> {
        self.start..self.start + self.span.len()
    }

    #[inline]
    fn wrapped(&self) -> bool {
        self.wrapped
    }

    /// No Cell row is ever built: the span, its per-line template, and the
    /// batch blank pack directly from the bytes.
    #[inline]
    fn seal(
        &self,
        data: &[u8],
        cols: u16,
        blank: &Cell,
        scrollback: &mut PagedScrollback,
    ) -> usize {
        scrollback.push_span_immediate(
            &data[self.span.clone()],
            self.start as u16,
            cols,
            &self.template,
            blank,
            self.wrapped,
        )
    }

    #[inline]
    fn write(&self, data: &[u8], cells: &mut [Cell]) {
        write_units(cells, &data[self.span.clone()], self.template);
    }
}

/// The scroll a line batch amortizes: every emitted row scrolls the region by
/// one, but only the rows still visible at the end reach the grid, in
/// [`Screen::finish_batch`].
pub(super) struct BatchScroll<R> {
    top: usize,
    bottom: usize,
    /// Whether rows leaving the region go to history.
    recorded: bool,
    full_height: bool,
    /// The blank every scroll of the batch uses.
    pub(super) blank: Cell,
    default_blank: bool,
    /// The last [`Self::ring_cap`] emitted rows: the ones still visible at
    /// the end (everything older seals through, or is dropped when the region
    /// does not record scrollback).
    ring: VecDeque<R>,
    ring_cap: usize,
    emissions: usize,
    /// Rows the region held before the batch that have sealed.
    grid_sealed: usize,
}

/// The two span walkers behind the shared batch core: [`AsciiLines`] for
/// plain spans (no per-line edge-SGR splitting cost) and [`SgrAsciiLines`]
/// for styled ones.
trait BatchLines<'a> {
    fn next_line(&mut self) -> Option<SgrAsciiLine<'a>>;
    fn remainder(&self) -> &'a [u8];
}

impl<'a> BatchLines<'a> for AsciiLines<'a> {
    fn next_line(&mut self) -> Option<SgrAsciiLine<'a>> {
        self.next().map(|l| SgrAsciiLine {
            lead: &[],
            text: l.text,
            tail: &[],
            crlf: l.crlf,
        })
    }

    fn remainder(&self) -> &'a [u8] {
        AsciiLines::remainder(self)
    }
}

impl<'a> BatchLines<'a> for SgrAsciiLines<'a> {
    fn next_line(&mut self) -> Option<SgrAsciiLine<'a>> {
        self.next()
    }

    fn remainder(&self) -> &'a [u8] {
        SgrAsciiLines::remainder(self)
    }
}

impl Screen {
    /// Apply as much of `data` (a `Handler::print_ascii_lines` span) as one
    /// batched scroll, returning the bytes consumed — `0` when the screen
    /// state disqualifies the batch and the caller must replay lines
    /// individually. The caller guarantees autowrap is on and the active
    /// charset is ASCII; margins, cursor placement, and kitty placements are
    /// checked here.
    pub(crate) fn apply_ascii_line_batch(
        &mut self,
        data: &[u8],
        autowrap: bool,
        lnm: bool,
        grapheme_clustering: bool,
    ) -> usize {
        self.line_batch_core::<AsciiLines, false>(
            data,
            AsciiLines::new(data),
            autowrap,
            lnm,
            grapheme_clustering,
        )
    }

    /// The styled sibling: apply as much of a `Handler::print_sgr_ascii_lines`
    /// span (`sgr* text sgr* (CR)? LF` groups) as one batched scroll. Same
    /// return contract as [`Screen::apply_ascii_line_batch`]; a partial
    /// consume additionally happens when a line's tail pen would scroll a
    /// different background-erase blank than the batch entry's.
    pub(crate) fn apply_sgr_ascii_line_batch(
        &mut self,
        data: &[u8],
        autowrap: bool,
        lnm: bool,
        grapheme_clustering: bool,
    ) -> usize {
        self.line_batch_core::<SgrAsciiLines, true>(
            data,
            SgrAsciiLines::new(data),
            autowrap,
            lnm,
            grapheme_clustering,
        )
    }

    /// Apply each plain SGR unit of `run` to the pen, reusing `buf` for the
    /// decoded attributes. Unit-at-a-time application matches the per-byte
    /// dispatch order exactly.
    pub(super) fn apply_plain_sgr_run(&mut self, run: &[u8], buf: &mut Vec<SgrAttr>) {
        for unit in PlainSgrUnits::new(run) {
            noa_vt::parse_plain_sgr_unit(unit, buf);
            self.cursor.apply_sgr(buf);
        }
    }

    /// The pen's current print template — what `print_ascii_run` stamps into
    /// every cell it writes.
    pub(super) fn pen_template(&self) -> Cell {
        Cell {
            ch: ' ',
            fg: self.cursor.fg,
            bg: self.cursor.bg,
            underline_color: self.cursor.underline_color,
            hyperlink: self.cursor.hyperlink,
            attrs: self.pen_attrs(),
            grapheme: None,
        }
    }

    fn line_batch_core<'a, L: BatchLines<'a>, const STYLED: bool>(
        &mut self,
        data: &'a [u8],
        mut lines: L,
        autowrap: bool,
        lnm: bool,
        grapheme_clustering: bool,
    ) -> usize {
        if !self.can_batch_lines() {
            return 0;
        }
        let cols = self.cols as usize;
        debug_assert!(autowrap, "caller gates the batch on autowrap");
        let mut sgr_buf: Vec<SgrAttr> = Vec::new();
        let mut memo = StyleMemo::default();

        // ── prefix: the line in progress, replayed through the scalar
        // primitives. Its text lands on the (possibly remnant-bearing)
        // current bottom row with `print_ascii_run`'s full wide-cell
        // handling, and its LF runs a real `index()` scroll — after which
        // every row the batch touches is fresh by construction.
        let Some(first) = lines.next_line() else {
            return 0;
        };
        if STYLED && !first.lead.is_empty() {
            self.apply_plain_sgr_run(first.lead, &mut sgr_buf);
        }
        if !first.text.is_empty() {
            self.print_ascii_run(first.text, autowrap, grapheme_clustering);
        }
        if STYLED && !first.tail.is_empty() {
            self.apply_plain_sgr_run(first.tail, &mut sgr_buf);
        }
        if first.crlf {
            self.carriage_return();
        }
        if lnm {
            self.carriage_return();
        }
        self.index();

        // ── bulk: build one `RowRec` per emitted row by mirroring
        // `print_ascii_run`'s segment math (margins are default, so a
        // segment spans to the last column), then apply the batch below.
        let mut batch = self.begin_batch();
        let blank = batch.blank;
        let mut cur_template = self.pen_template();
        let mut x = usize::from(self.cursor.x);
        let mut latch = false;
        debug_assert!(!self.cursor.pending_wrap, "index() cleared the latch");
        let mut last_printed = None::<u8>;
        let mut cur: Option<RowRec> = None;
        let mut pos = data.len() - lines.remainder().len();

        macro_rules! emit {
            ($wrapped:expr) => {{
                let mut rec = cur.take().unwrap_or(RowRec {
                    start: 0,
                    span: 0..0,
                    template: cur_template,
                    wrapped: false,
                });
                rec.wrapped = $wrapped;
                self.emit_batch_row(&mut batch, rec, data);
            }};
        }

        while let Some(line) = lines.next_line() {
            debug_assert!(
                line.text.iter().all(|b| (0x20..=0x7e).contains(b)),
                "line-batch text is printable ASCII"
            );
            if STYLED && !(line.lead.is_empty() && line.tail.is_empty()) {
                // Run this line's style updates: the pen after the lead
                // units styles its cells (and is what a mid-text soft-wrap
                // would scroll with), the pen after the tail units is what
                // its LF scrolls with. Either scroll using a BCE blank
                // different from the batch's stops the batch *before* this
                // line (pen untouched, bytes left unconsumed) — the caller's
                // per-line replay applies it with true scrolls. Floods
                // repeat a handful of edge shapes, so the (pure) SGR
                // decoding is memoized per `(pen, lead ++ tail)`.
                let wraps = line.text.len() > cols - x;
                let pen_before = self.cursor.pen();
                let (template, pen_after) = match memo.lookup(&pen_before, line.lead, line.tail) {
                    Some(e) => (e.template, e.pen_after),
                    None => {
                        if !line.lead.is_empty() {
                            self.apply_plain_sgr_run(line.lead, &mut sgr_buf);
                        }
                        let template = self.pen_template();
                        if !line.tail.is_empty() {
                            self.apply_plain_sgr_run(line.tail, &mut sgr_buf);
                        }
                        let pen_after = self.cursor.pen();
                        self.cursor.set_pen(pen_before);
                        memo.insert(pen_before, line.lead, line.tail, template, pen_after);
                        (template, pen_after)
                    }
                };
                if (wraps && Cell::blank(template.bg) != blank)
                    || Cell::blank(pen_after.bg) != blank
                {
                    break;
                }
                self.cursor.set_pen(pen_after);
                cur_template = template;
            } else if STYLED {
                // A line with no edge SGRs prints with the *current* pen —
                // which the previous line's tail SGRs may have just changed
                // (e.g. `ESC[41m AAA ESC[0m` then a plain `BBB`: the reset
                // tail means BBB is unstyled, not red). Reusing the previous
                // line's post-lead template here painted exactly that stale
                // style (cycle-1 CONFIRMED bug); rebuild from the pen
                // instead — a handful of register copies per line.
                cur_template = self.pen_template();
            }
            let text_start = line.text.as_ptr() as usize - data.as_ptr() as usize;
            let text_len = line.text.len();
            let mut i = 0usize;
            while i < text_len {
                if latch {
                    emit!(true);
                    x = 0;
                    latch = false;
                }
                let n = (cols - x).min(text_len - i);
                let at = text_start + i;
                match &mut cur {
                    Some(rec) => rec.span.end += n,
                    None => {
                        cur = Some(RowRec {
                            start: x,
                            span: at..at + n,
                            template: cur_template,
                            wrapped: false,
                        });
                    }
                }
                last_printed = Some(data[at + n - 1]);
                let new_x = x + n;
                if new_x > cols - 1 {
                    x = cols - 1;
                    latch = true;
                } else {
                    x = new_x;
                }
                i += n;
            }
            if line.crlf || lnm {
                x = 0;
            }
            emit!(false);
            latch = false;
            pos = data.len() - lines.remainder().len();
        }

        self.finish_batch(batch, data);

        debug_assert!(!latch, "the final LF clears the wrap latch");
        self.cursor.x = x as u16;
        self.cursor.pending_wrap = false;
        if let Some(b) = last_printed {
            self.last_printed = Some(b as char);
        }
        pos
    }

    /// Whether the screen state lets a run of lines scroll as one batch.
    pub(crate) fn can_batch_lines(&self) -> bool {
        let top = self.region.top as usize;
        let bottom = self.region.bottom as usize;
        // The batch models every post-scroll row as fresh and every line
        // feed as a scroll: it needs the cursor on the bottom row of a
        // region at least two rows tall, default margins, and no kitty
        // placements whose scroll tracking would otherwise need per-scroll
        // replay. Anything else falls back to the per-line path.
        // A scroll that records no scrollback, of the whole screen or of a
        // region below the top row, recycles the retired row with its
        // soft-wrap flag (Ghostty v1.3.1, see `scroll_up_region`), so its
        // rows are not fresh either.
        let recycles_rows = !self.records_scrollback_for_region(top, bottom)
            && (top > 0 || bottom + 1 == usize::from(self.rows));
        bottom > top
            && usize::from(self.cursor.y) == bottom
            && self.cursor.x < self.cols
            && self.horizontal_margins.is_none()
            && self.kitty_placements.is_empty()
            && !recycles_rows
    }

    /// Start a batch on a screen that [`Self::can_batch_lines`] and whose
    /// bottom region row a scroll just brought in.
    pub(super) fn begin_batch<R>(&self) -> BatchScroll<R> {
        let top = self.region.top as usize;
        let bottom = self.region.bottom as usize;
        let blank = self.blank();
        let ring_cap = bottom - top;
        BatchScroll {
            top,
            bottom,
            recorded: self.records_scrollback_for_region(top, bottom),
            full_height: top == 0 && bottom + 1 == self.rows as usize,
            blank,
            default_blank: Self::is_default_blank(&blank),
            ring: VecDeque::with_capacity(ring_cap.min(64)),
            ring_cap,
            emissions: 0,
            grid_sealed: 0,
        }
    }

    /// Print `row` on the bottom region row and scroll it up by one.
    #[inline]
    pub(super) fn emit_batch_row<R: BatchRow>(
        &mut self,
        batch: &mut BatchScroll<R>,
        row: R,
        text: &R::Text,
    ) {
        batch.emissions += 1;
        if batch.ring.len() == batch.ring_cap {
            // The oldest pending row seals through — but only after every
            // pre-existing row above the bottom has sealed (they scroll off
            // first).
            if batch.grid_sealed < batch.ring_cap {
                self.seal_grid_rows(batch, batch.ring_cap);
            }
            let popped = batch.ring.pop_front().expect("ring is full");
            if batch.recorded {
                let old_len = self.scrollback.len();
                let evicted = popped.seal(text, self.cols, &batch.blank, &mut self.scrollback);
                self.note_batch_push(old_len, evicted, batch.full_height);
            }
        }
        batch.ring.push_back(row);
    }

    /// Scroll the batch's rows into the grid.
    pub(super) fn finish_batch<R: BatchRow>(&mut self, mut batch: BatchScroll<R>, text: &R::Text) {
        if batch.emissions == 0 {
            return;
        }
        let k_grid = batch.emissions.min(batch.ring_cap);
        self.seal_grid_rows(&mut batch, k_grid);
        let BatchScroll {
            top,
            bottom,
            recorded,
            full_height,
            blank,
            default_blank,
            mut ring,
            emissions,
            ..
        } = batch;
        if full_height {
            // Ring fast path (wish#4 track B): the batch's one amortized
            // header rotate becomes an O(1) base bump. The `k_grid`
            // retiring logical rows land on the bottom and every one of
            // them is rewritten below (`fill_batch_row` over the last
            // `ring.len()` rows plus the `!recorded` bottom clear), so
            // the ring's "already replaced or cleared" contract holds.
            self.grid.advance_base(k_grid);
        } else {
            self.grid.canonicalize()[top..=bottom].rotate_left(k_grid);
        }
        let r = ring.len();
        for (k, rec) in ring.drain(..).enumerate() {
            let y = bottom - r + k;
            Self::fill_batch_row(
                &mut self.grid[y],
                &rec,
                text,
                &blank,
                default_blank,
                recorded,
            );
        }
        if !recorded {
            self.grid[bottom].clear(&blank);
        }
        if recorded && full_height {
            // Pure viewport translation, exactly like the scalar path:
            // per-row dirty bits rotated with their rows, and the
            // renderer translates its cache by the accumulated shift.
            self.scroll_shift = self.scroll_shift.saturating_add(emissions);
        } else if full_height {
            for row in &mut self.grid {
                row.dirty = true;
            }
        } else {
            for row in &mut self.grid.canonicalize()[top..=bottom] {
                row.dirty = true;
            }
        }
    }

    /// Seal the region's pre-batch rows up to its `end`th, in order.
    fn seal_grid_rows<R>(&mut self, batch: &mut BatchScroll<R>, end: usize) {
        while batch.grid_sealed < end {
            if batch.recorded {
                self.seal_grid_row(
                    batch.top + batch.grid_sealed,
                    &batch.blank,
                    batch.default_blank,
                    batch.full_height,
                );
            }
            batch.grid_sealed += 1;
        }
    }

    /// Take a pre-blanked row for the batch (recycled pool row, re-blanked
    /// for a styled (BCE) blank, or freshly built) — the same three-way
    /// choice the scalar seal path makes for its replacement rows.
    fn take_batch_blank(&mut self, blank: &Cell, default_blank: bool) -> Row {
        match self.scrollback.take_blank_row(self.cols) {
            Some(row) if default_blank => row,
            Some(mut row) => {
                row.clear(blank);
                row
            }
            None => Self::row_with_blank(self.cols, blank),
        }
    }

    /// Seal one pre-existing grid row into the deferred scrollback ring
    /// behind a recycled blank replacement (recorded regions only).
    fn seal_grid_row(&mut self, y: usize, blank: &Cell, default_blank: bool, full_height: bool) {
        let replacement = self.take_batch_blank(blank, default_blank);
        let sealed = std::mem::replace(&mut self.grid[y], replacement);
        self.scrollback_push_sealed(sealed, full_height);
    }

    /// Push one sealed row and settle the same per-scroll bookkeeping the
    /// scalar `scroll_up_region(1)` performs around its push. Packs the row
    /// immediately (keeping `pending` drained so the batch's span rows take
    /// the immediate fast path — see [`noa-grid` scrollback]
    /// `push_span_immediate`).
    fn scrollback_push_sealed(&mut self, row: Row, full_height: bool) {
        let old_len = self.scrollback.len();
        let evicted = self.scrollback.push_row_immediate(row);
        self.note_batch_push(old_len, evicted, full_height);
    }

    /// Settle the bookkeeping of a history push that `old_len` rows preceded
    /// and that evicted `evicted`.
    #[inline]
    fn note_batch_push(&mut self, old_len: usize, evicted: usize, full_height: bool) {
        let bottom = self.region.bottom as usize;
        if !full_height {
            self.shift_tracked_points_down_from(old_len.saturating_add(bottom + 1), 1);
        }
        self.note_scrollback_evictions(evicted);
        self.pin_viewport_for_scrollback_push(1, full_height);
    }

    /// Fill a grid row with a record's content. Recorded regions hand the
    /// batch pre-blanked replacement rows, so only the slice is written;
    /// non-recording regions overwrite a stale row wholesale (blank around
    /// the slice), reproducing what its per-scroll `clear` + print would
    /// have left.
    fn fill_batch_row<R: BatchRow>(
        row: &mut Row,
        rec: &R,
        text: &R::Text,
        blank: &Cell,
        default_blank: bool,
        recorded: bool,
    ) {
        let columns = rec.columns();
        if !recorded {
            if default_blank {
                let end = row.occupied();
                let slice_end = columns.end;
                fill_default(&mut row.cells[..columns.start.min(end)]);
                if end > slice_end {
                    fill_default(&mut row.cells[slice_end..end]);
                }
                row.occ = slice_end as u32;
            } else {
                row.cells.fill(*blank);
                row.occ = row.cells.len() as u32;
            }
        }
        if !columns.is_empty() {
            let end = columns.end;
            rec.write(text, &mut row.cells[columns]);
            row.mark_occupied(end);
        }
        row.wrapped = rec.wrapped();
        row.dirty = true;
    }
}
