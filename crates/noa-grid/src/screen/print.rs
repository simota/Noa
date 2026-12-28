//! `Screen` character printing and grapheme-cluster / combining-mark handling.

use super::*;
use unicode_segmentation::UnicodeSegmentation;

/// The scalar takes part in no UAX #29 joining rule, so a boundary always
/// separates it from a neighbor that also has this property. The rules that
/// suppress a boundary all need a non-`Other` side — CR LF, Hangul
/// L/V/T/LV/LVT, Extend/ZWJ/SpacingMark after, Prepend before, a
/// Linker/ZWJ/RI before — and each probe pair exposes one of those classes.
const NEVER_JOINS: u8 = 1 << 1;
/// Extend, ZWJ or SpacingMark: joins any non-control predecessor (GB9/GB9a).
const ATTACHES: u8 = 1 << 2;
/// Not a GB4 control: an [`ATTACHES`] scalar after it always joins.
const ACCEPTS_EXTEND: u8 = 1 << 3;

impl Screen {
    // ── printing ───────────────────────────────────────────────────

    /// Absolute addressing can place the cursor outside DECSLRM. Text there
    /// wraps at the screen edge until the cursor enters the margin interval.
    fn print_margins(&self, x: u16) -> (u16, u16) {
        let (left, right) = (self.left_margin(), self.right_margin());
        if (left..=right).contains(&x) {
            (left, right)
        } else {
            (0, self.cols.saturating_sub(1))
        }
    }

    /// [`Screen::print_width`] behind a direct-indexed BMP table. The
    /// per-scalar `unicode-width` multi-level lookup shows up at ~6% of the
    /// bulk unicode ingest profile; one byte per BMP codepoint (64 KiB,
    /// built lazily from `print_width` itself, so the two can never
    /// disagree) turns the dominant CJK case into a single indexed load.
    /// Astral scalars (emoji etc.) fall through to the crate lookup.
    #[inline]
    pub(super) fn print_width_fast(c: char) -> usize {
        let cp = c as u32;
        if cp < 0x10000 {
            static TABLE: std::sync::OnceLock<Box<[u8; 0x10000]>> = std::sync::OnceLock::new();
            let table = TABLE.get_or_init(|| {
                let mut table = Box::new([0u8; 0x10000]);
                for (cp, slot) in table.iter_mut().enumerate() {
                    // Surrogate codepoints are not `char`s and can never be
                    // looked up; their slots keep the arbitrary default.
                    *slot = char::from_u32(cp as u32).map_or(1, |c| Self::print_width(c) as u8);
                }
                table
            });
            usize::from(table[cp as usize])
        } else {
            Self::print_width(c)
        }
    }

    /// Print a scalar at the cursor, honoring the deferred-wrap latch.
    ///
    /// `grapheme_clustering` gates mode 2027 (DECSET `?2027`): when on, a
    /// scalar that [`Self::extends_cluster`] judges to continue the previous
    /// cluster attaches to that cluster's cell instead of printing into a new
    /// one. A narrow cluster that becomes an emoji may gain a spacer cell.
    pub fn print(&mut self, c: char, autowrap: bool, grapheme_clustering: bool) {
        self.print_inner(c, autowrap, grapheme_clustering, false, None);
    }

    pub(crate) fn print_with_insert(&mut self, c: char, autowrap: bool, grapheme_clustering: bool) {
        self.print_inner(c, autowrap, grapheme_clustering, true, None);
    }

    /// Seed repaint preserves the stored footprint, including a narrow emoji
    /// or a VS15 cluster whose base scalar normally occupies two columns.
    pub(crate) fn seed_print_cell(&mut self, c: char, width: u8, autowrap: bool) {
        if matches!(width, 1 | 2) && !c.is_control() {
            self.print_inner(c, autowrap, false, false, Some(usize::from(width)));
        }
    }

    pub(crate) fn seed_append_combining(&mut self, c: char) {
        if !c.is_control() {
            self.attach_combining_mark(c);
        }
    }

    fn print_inner(
        &mut self,
        c: char,
        autowrap: bool,
        grapheme_clustering: bool,
        insert_mode: bool,
        stored_width: Option<usize>,
    ) {
        if grapheme_clustering && self.extend_cluster_at_cursor(c, autowrap) {
            return;
        }
        let width = stored_width.unwrap_or_else(|| Self::print_width_fast(c));
        if width == 0 {
            self.attach_printed_combining_mark(c, autowrap, grapheme_clustering);
            return;
        }

        // The wrap boundary is fixed by where the cursor starts, even when a
        // wrap below moves it into the margins (Ghostty v1.3.1).
        let (left, right) = self.print_margins(self.cursor.x);
        if width == 2 && right <= left {
            let blank = self.blank();
            let (x, y) = (self.cursor.x as usize, self.cursor.y as usize);
            let Some(row) = self.grid.get_mut(y) else {
                return;
            };
            Self::clear_wide_at(row, x, &blank);
            row.dirty = true;
            self.cursor.pending_wrap = false;
            self.last_printed = Some(c);
            return;
        }

        // A wrap lands on the DECSLRM left margin even from a cursor right
        // of the margins (Ghostty v1.3.1).
        if self.cursor.pending_wrap && autowrap {
            self.mark_soft_wrap();
            self.index();
            self.cursor.x = self.left_margin();
            self.cursor.pending_wrap = false;
        }

        let wide_overflows = width == 2 && self.cursor.x.saturating_add(1) > right;
        // IRM inserts before a wide character that does not fit wraps, so
        // the blanks go into the row it leaves; one that is dropped (autowrap
        // off) inserts nothing (Ghostty v1.3.1).
        if insert_mode && (autowrap || !wide_overflows) {
            self.insert_blank_chars(width as u16);
        }

        if wide_overflows {
            if autowrap {
                let blank = self.blank();
                let x = self.cursor.x as usize;
                let pen = self.pen_blank();
                if let Some(row) = self.grid.get_mut(self.cursor.y as usize) {
                    Self::mark_wide_pad_with_pen(row, x, &blank, &pen);
                    row.dirty = true;
                }
                self.mark_soft_wrap();
                self.index();
                self.cursor.x = self.left_margin();
                self.cursor.pending_wrap = false;
            } else {
                // Without autowrap a wide character that does not fit before
                // the right margin is dropped: the cell keeps what it had
                // (xterm and Ghostty agree), and so does the latch (Ghostty
                // v1.3.1; xterm clears it), which shows if autowrap is
                // turned back on before the next character.
                self.last_printed = Some(c);
                return;
            }
        }

        let (x, y) = (self.cursor.x as usize, self.cursor.y as usize);
        let fg = self.cursor.fg;
        let bg = self.cursor.bg;
        let underline_color = self.cursor.underline_color;
        let hyperlink = self.cursor.hyperlink;
        let attrs = self.pen_attrs();
        let template = Cell {
            ch: c,
            fg,
            bg,
            underline_color,
            hyperlink,
            attrs,
            grapheme: None,
        };
        let Some(row) = self.grid.get_mut(y) else {
            return;
        };
        if x + width > row.cells.len() {
            return;
        }

        if width == 1 {
            // Wide-pair cleanup is only needed when the target carries a
            // layout flag (`clear_wide_at`'s neighbor writes are gated on
            // them, and its unconditional blank at `x` is overwritten by the
            // template below) — the common narrow overwrite skips both the
            // extra store and the blank construction entirely (SGR-dense
            // per-cell repaints hit this per cell).
            if row.cells[x]
                .attrs
                .intersects(CellAttrs::WIDE | CellAttrs::WIDE_SPACER)
            {
                // `Cell::blank(bg)` == `self.blank()`, built off the copied
                // pen so `row`'s borrow of `self.grid` stays undisturbed.
                Self::clear_wide_at(row, x, &Cell::blank(bg));
            }
            row.cells[x] = template;
        } else {
            let blank = Cell::blank(bg);
            Self::clear_wide_at(row, x, &blank);
            Self::clear_wide_at(row, x + 1, &blank);

            let mut lead = template;
            lead.attrs.insert(CellAttrs::WIDE);
            let mut spacer_attrs = attrs;
            spacer_attrs.insert(CellAttrs::WIDE_SPACER);
            row.cells[x] = lead;
            row.cells[x + 1] = Cell {
                ch: ' ',
                fg,
                bg,
                underline_color,
                hyperlink,
                attrs: spacer_attrs,
                grapheme: None,
            };
        }
        row.dirty = true;
        row.mark_occupied(x + width);

        if self.cursor.x.saturating_add(width as u16) > right {
            self.cursor.x = right;
            self.cursor.pending_wrap = true; // latch; stay in the last column
        } else {
            // A latch kept with autowrap off (or moved off the last column
            // by CBT, which keeps it) survives the print: once autowrap is
            // back on, the next character wraps (Ghostty v1.3.1).
            self.cursor.x += width as u16;
        }
        self.last_printed = Some(c);
    }

    /// Bulk print a run of printable ASCII (`0x20..=0x7e`), semantically
    /// identical to calling [`Self::print`] once per byte. The per-scalar
    /// invariants — pen template, blank cell, margins — are hoisted out of
    /// the loop and cells are written row-segment at a time, so the dominant
    /// bulk-output case (streamed log/text lines) touches each cell once
    /// (Ghostty analog: `Terminal.printString`'s ground fast path).
    pub fn print_ascii_run(&mut self, bytes: &[u8], autowrap: bool, grapheme_clustering: bool) {
        debug_assert!(
            bytes.iter().all(|&b| (0x20..=0x7e).contains(&b)),
            "print_ascii_run only takes printable ASCII"
        );
        if self.cursor.x < self.left_margin() || self.cursor.x > self.right_margin() {
            // Crossing into the margins can change the wrap boundary mid-run.
            for &b in bytes {
                self.print(b as char, autowrap, grapheme_clustering);
            }
            return;
        }
        let mut bytes = bytes;
        if grapheme_clustering {
            // Only a run prefix can extend a pre-existing cluster; later
            // printable ASCII scalars always begin their own cluster.
            while let Some((&first, rest)) = bytes.split_first() {
                if !self.extend_cluster_at_cursor(first as char, autowrap) {
                    break;
                }
                bytes = rest;
            }
        }
        if bytes.is_empty() {
            return;
        }
        let blank = self.blank();
        let template = Cell {
            ch: ' ',
            fg: self.cursor.fg,
            bg: self.cursor.bg,
            underline_color: self.cursor.underline_color,
            hyperlink: self.cursor.hyperlink,
            attrs: self.pen_attrs(),
            grapheme: None,
        };
        let left = self.left_margin();
        let right = self.right_margin();
        let mut i = 0;
        while i < bytes.len() {
            if self.cursor.pending_wrap && autowrap {
                self.mark_soft_wrap();
                self.index();
                self.cursor.x = left;
                self.cursor.pending_wrap = false;
            }
            let x = self.cursor.x as usize;
            let Some(row) = self.grid.get_mut(self.cursor.y as usize) else {
                return;
            };
            if x + 1 > row.cells.len() {
                // Off the row entirely: per-scalar `print` drops every such
                // scalar without moving the cursor, so the whole rest drops.
                return;
            }
            // Cells available through the right margin (inclusive).
            let seg_end = (right as usize + 1).min(row.cells.len());
            let n = (seg_end - x).min(bytes.len() - i);
            // A wide pair straddling the segment can only leak a stray half
            // *outside* the segment through its two edge cells — an interior
            // hit's neighbor is also inside the segment and gets the same
            // unconditional overwrite below regardless of what cleanup would
            // have done to it, so checking every cell up front (a full read
            // pass over the segment before the write pass) re-reads bytes
            // the write is about to touch anyway for no benefit. Checking
            // just the two edges collapses that O(n) prescan to O(1)
            // (Ghostty analog: `printSliceFill`'s masked simple-cell check).
            let first_attrs = row.cells[x].attrs;
            if first_attrs.contains(CellAttrs::WIDE_SPACER) && x > 0 {
                row.cells[x - 1].set_from(&blank);
            }
            let last = x + n - 1;
            let last_attrs = if n > 1 {
                row.cells[last].attrs
            } else {
                first_attrs
            };
            if last_attrs.contains(CellAttrs::WIDE) && last + 1 < row.cells.len() {
                row.cells[last + 1].set_from(&blank);
            }
            for (cell, &b) in row.cells[x..x + n].iter_mut().zip(&bytes[i..i + n]) {
                *cell = Cell {
                    ch: b as char,
                    ..template
                };
            }
            row.dirty = true;
            row.mark_occupied(x + n);
            self.last_printed = Some(bytes[i + n - 1] as char);
            i += n;
            let new_x = self.cursor.x.saturating_add(n as u16);
            if new_x > right {
                self.cursor.x = right;
                self.cursor.pending_wrap = true; // latch; stay in the last column
            } else {
                self.cursor.x = new_x;
            }
        }
    }

    /// `REP` (`CSI n b`): print `c` `n` times, leaving state identical to `n`
    /// calls of [`Self::print`] (or [`Self::print_with_insert`]).
    ///
    /// `n` reaches 65535 and is not capped (Ghostty), and this runs under
    /// the terminal lock, so a per-scalar loop let a stream of `A CSI 65535 b`
    /// freeze the app for seconds. With autowrap on and no insert mode the
    /// outcome is fixed, so whole row segments are written at once and rows
    /// that only repeat the grid skip the grid entirely
    /// ([`Self::repeat_wrapping`]); every row still reaches scrollback with
    /// its scroll bookkeeping. With autowrap off the cursor stops at the
    /// right edge, after which a print changes nothing, so the loop stops
    /// there. Anything else keeps the per-scalar loop.
    pub(crate) fn repeat_char(
        &mut self,
        c: char,
        n: usize,
        autowrap: bool,
        grapheme_clustering: bool,
        insert_mode: bool,
    ) {
        // Under mode 2027 only plain scalars are known never to join each
        // other; a combining mark (width 0) attaches on every print.
        let width = if grapheme_clustering {
            Self::plain_width(c)
        } else {
            Self::print_width_fast(c)
        };
        if width == 0 {
            for _ in 0..n {
                self.print_inner(c, autowrap, grapheme_clustering, insert_mode, None);
            }
            return;
        }
        let mut remaining = n;
        if grapheme_clustering {
            // Only a prefix can extend the cluster already at the cursor:
            // once `c` is printed, the cell a later `c` would join is `c`.
            while remaining > 0 && self.extend_cluster_at_cursor(c, autowrap) {
                remaining -= 1;
            }
        }
        if !autowrap {
            // The cursor only moves right and stops at the right edge (at
            // most `cols - 1` advancing prints). Once it stops, one print
            // settles the pending-wrap latch (a wide scalar that no longer
            // fits clears the latch and the cell) and every later print
            // repeats the same writes. `cols + 2` covers both.
            remaining = remaining.min(usize::from(self.cols) + 2);
        }
        if !autowrap || insert_mode {
            for _ in 0..remaining {
                self.print_inner(c, autowrap, grapheme_clustering, insert_mode, None);
            }
            return;
        }
        self.repeat_wrapping(c, width, remaining, grapheme_clustering);
    }

    /// The autowrap, non-insert body of [`Self::repeat_char`]: `remaining`
    /// prints of a scalar of `width` (1 or 2) that cannot join itself.
    /// Each iteration is one row segment: the wrap [`Self::print_inner`]
    /// would perform before its first scalar, then every scalar that fits
    /// through the right margin, written with the same wide-pair cleanup as
    /// a single print.
    ///
    /// Once every row of a full-width scroll region holds a full segment
    /// written by this loop, each further full row leaves the grid exactly
    /// as it found it: the top row (equal to every other wrapped row)
    /// scrolls off, and the new bottom row is written to match the old one.
    /// Those rows only seal into scrollback and run the per-scroll
    /// bookkeeping ([`Self::scroll_up_unchanged_region`]); the grid is not
    /// touched.
    fn repeat_wrapping(
        &mut self,
        c: char,
        width: usize,
        mut remaining: usize,
        grapheme_clustering: bool,
    ) {
        let blank = self.blank();
        let narrow = Cell {
            ch: c,
            fg: self.cursor.fg,
            bg: self.cursor.bg,
            underline_color: self.cursor.underline_color,
            hyperlink: self.cursor.hyperlink,
            attrs: self.pen_attrs(),
            grapheme: None,
        };
        let mut lead = narrow;
        lead.attrs.insert(CellAttrs::WIDE);
        let mut spacer = Cell { ch: ' ', ..narrow };
        spacer.attrs.insert(CellAttrs::WIDE_SPACER);
        let layout = CellAttrs::WIDE | CellAttrs::WIDE_SPACER;
        let (left, right) = (self.left_margin(), self.right_margin());
        let per_row = (usize::from(right) + 1).saturating_sub(usize::from(left)) / width;
        // The sealed row is the region's top row, which must already carry
        // its wrap (`wrapped`, wide pad): in a one-row region it is the
        // bottom row itself, not yet wrapped.
        let region_rows =
            usize::from(self.region.bottom).saturating_sub(usize::from(self.region.top)) + 1;
        let steady_capable = region_rows >= 2 && !self.has_narrow_horizontal_margins();
        // Consecutive iterations that scrolled the region and then wrote a
        // full segment from the left margin.
        let mut full_rows = 0usize;
        while remaining > 0 {
            if self.cursor.x < left || self.cursor.x > right || (width == 2 && right <= left) {
                // Outside DECSLRM each scalar re-picks its wrap boundary
                // (text wraps at the screen edge until it enters the
                // margins, then at the margin), and a wide scalar in a
                // one-column margin never prints; leave both to `print`.
                // The cursor enters the margins within two rows and stays.
                self.print_inner(c, true, grapheme_clustering, false, None);
                remaining -= 1;
                full_rows = 0;
                continue;
            }
            let scrolls = self.cursor.y == self.region.bottom;
            let mut wrapped = false;
            if self.cursor.pending_wrap {
                self.mark_soft_wrap();
                self.index();
                self.cursor.x = left;
                self.cursor.pending_wrap = false;
                wrapped = true;
            }
            if width == 2 && self.cursor.x.saturating_add(1) > right {
                let x = self.cursor.x as usize;
                let pen = self.pen_blank();
                if let Some(row) = self.grid.get_mut(self.cursor.y as usize) {
                    Self::mark_wide_pad_with_pen(row, x, &blank, &pen);
                    row.dirty = true;
                }
                self.mark_soft_wrap();
                self.index();
                self.cursor.x = left;
                self.cursor.pending_wrap = false;
                wrapped = true;
            }
            let x = self.cursor.x as usize;
            let count = remaining.min((right as usize + 1 - x) / width);
            let end = x + count * width;
            let row = match self.grid.get_mut(self.cursor.y as usize) {
                Some(row) if end <= row.cells.len() => row,
                // `print` writes nothing here and leaves the cursor put, so
                // every remaining print is the same no-op.
                _ => return,
            };
            if x >= row.occupied() {
                // Past the watermark every cell is default, so no wide pair
                // needs clearing (a row fresh from a scroll always is).
                if width == 1 {
                    row.cells[x..end].fill(narrow);
                } else {
                    for pair in row.cells[x..end].chunks_exact_mut(2) {
                        pair[0] = lead;
                        pair[1] = spacer;
                    }
                }
            } else if width == 1 {
                for cx in x..end {
                    if row.cells[cx].attrs.intersects(layout) {
                        Self::clear_wide_at(row, cx, &blank);
                    }
                    row.cells[cx] = narrow;
                }
            } else {
                for cx in (x..end).step_by(2) {
                    for cell_x in [cx, cx + 1] {
                        if row.cells[cell_x].attrs.intersects(layout) {
                            Self::clear_wide_at(row, cell_x, &blank);
                        }
                    }
                    row.cells[cx] = lead;
                    row.cells[cx + 1] = spacer;
                }
            }
            row.dirty = true;
            row.mark_occupied(end);
            self.last_printed = Some(c);
            if end > right as usize {
                self.cursor.x = right;
                self.cursor.pending_wrap = true; // latch; stay in the last column
            } else {
                self.cursor.x = end as u16;
            }
            remaining -= count;

            if steady_capable && scrolls && wrapped && x == usize::from(left) && count == per_row {
                full_rows += 1;
            } else {
                full_rows = 0;
            }
            // After one such iteration per region row, every region row was
            // written by one of them from the left margin, and every row but
            // the bottom was wrapped by its successor, which started from
            // the cursor state a full segment leaves. The next full row
            // would therefore reproduce the grid. Keep the last row
            // (possibly partial) for the loop.
            if full_rows >= region_rows && remaining > per_row {
                let skipped = (remaining - 1) / per_row;
                // A narrow full-width row of printable ASCII seals as a
                // byte span, like the line batch's rows.
                let text = (' '..='~').contains(&c).then(|| vec![c as u8; per_row]);
                for _ in 0..skipped {
                    self.scroll_up_unchanged_region(text.as_deref().map(|t| (t, &narrow)));
                }
                remaining -= skipped * per_row;
            }
        }
    }

    /// The column count of a scalar [`Self::print_plain_text`] can write
    /// without cluster handling, or `0` if it must take the per-scalar path.
    /// Memoized per scalar for planes 0-1: deriving it probes the segmenter
    /// (see [`Self::join_props`]), far too slow to repeat, or to run for the
    /// whole table up front on the first non-ASCII byte.
    #[inline]
    pub(super) fn plain_width(c: char) -> usize {
        // Stored as `width + 1`: zero marks a slot not computed yet.
        static CACHE: [std::sync::atomic::AtomicU8; 0x20000] =
            [const { std::sync::atomic::AtomicU8::new(0) }; 0x20000];
        let compute = || {
            if c.is_ascii() || Self::is_plain_narrow(c) {
                1
            } else if Self::is_plain_wide(c) {
                2
            } else {
                0
            }
        };
        let Some(slot) = CACHE.get(c as usize) else {
            return compute();
        };
        let cached = slot.load(std::sync::atomic::Ordering::Relaxed);
        if cached != 0 {
            return usize::from(cached - 1);
        }
        let width = compute();
        slot.store(width as u8 + 1, std::sync::atomic::Ordering::Relaxed);
        width
    }

    /// Bulk print the longest prefix of `text` made of scalars with a non-zero
    /// [`Self::plain_width`], with autowrap on, and return its length in
    /// bytes. Semantically identical to calling [`Self::print`] once per
    /// scalar; the caller prints whatever follows some other way.
    ///
    /// Real text alternates scripts every few scalars (`漢字 and かな`), so
    /// the per-run setup of [`Self::print_ascii_run`] and
    /// [`Self::print_wide_scalars`] would otherwise dominate. Here the pen and
    /// margins are hoisted once and only a row boundary leaves the write loop.
    ///
    /// Only the prefix can extend a pre-existing cluster: plain scalars never
    /// join each other (pinned by `plain_scalars_never_join_each_other`).
    pub(crate) fn print_plain_text(&mut self, text: &str, grapheme_clustering: bool) -> usize {
        let (left, right) = (self.left_margin(), self.right_margin());
        if self.cursor.x < left || self.cursor.x > right || right <= left {
            return 0;
        }
        let mut chars = text.chars();
        if grapheme_clustering {
            while let Some(c) = chars.as_str().chars().next() {
                // The terminal takes this path only with autowrap on.
                if !self.extend_cluster_at_cursor(c, true) {
                    break;
                }
                chars.next();
            }
        }
        let consumed = |chars: &std::str::Chars<'_>| text.len() - chars.as_str().len();
        let mut next = match chars.as_str().chars().next() {
            Some(c) if Self::plain_width(c) != 0 => {
                chars.next();
                c
            }
            _ => return consumed(&chars),
        };
        let blank = self.blank();
        let narrow = Cell {
            ch: ' ',
            fg: self.cursor.fg,
            bg: self.cursor.bg,
            underline_color: self.cursor.underline_color,
            hyperlink: self.cursor.hyperlink,
            attrs: self.pen_attrs(),
            grapheme: None,
        };
        let mut lead = narrow;
        lead.attrs.insert(CellAttrs::WIDE);
        let mut spacer = narrow;
        spacer.attrs.insert(CellAttrs::WIDE_SPACER);
        let layout = CellAttrs::WIDE | CellAttrs::WIDE_SPACER;
        let seg_end = right as usize + 1;
        loop {
            let mut width = Self::plain_width(next);
            if self.cursor.pending_wrap {
                self.mark_soft_wrap();
                self.index();
                self.cursor.x = left;
                self.cursor.pending_wrap = false;
            }
            if width == 2 && self.cursor.x >= right {
                let x = self.cursor.x as usize;
                let pen = self.pen_blank();
                if let Some(row) = self.grid.get_mut(self.cursor.y as usize) {
                    Self::mark_wide_pad_with_pen(row, x, &blank, &pen);
                    row.dirty = true;
                }
                self.mark_soft_wrap();
                self.index();
                self.cursor.x = left;
            }
            let x = self.cursor.x as usize;
            let row = match self.grid.get_mut(self.cursor.y as usize) {
                Some(row) if seg_end <= row.cells.len() => row,
                _ => return consumed(&chars) - next.len_utf8(),
            };
            // Past the watermark every cell is default, so no wide pair can
            // need clearing: a row fresh from a scroll skips the check.
            let occupied = row.occupied();
            let mut k = x;
            let mut last = next;
            let unwritten = loop {
                if k + width > seg_end {
                    break Some(next);
                }
                if width == 1 {
                    if k < occupied && row.cells[k].attrs.intersects(layout) {
                        Self::clear_wide_at(row, k, &blank);
                    }
                    row.cells[k] = Cell { ch: next, ..narrow };
                    if next.is_ascii() {
                        // ASCII tail: every ASCII scalar is plain and narrow,
                        // so the bytes that follow are written straight from
                        // the source instead of being decoded and
                        // width-probed one scalar at a time. Same cells in
                        // the same order as the per-scalar steps below.
                        let rest = chars.as_str();
                        let n = rest.as_bytes()[..rest.len().min(seg_end - (k + 1))]
                            .iter()
                            .take_while(|b| b.is_ascii())
                            .count();
                        if n > 0 {
                            for &b in &rest.as_bytes()[..n] {
                                k += 1;
                                if k < occupied && row.cells[k].attrs.intersects(layout) {
                                    Self::clear_wide_at(row, k, &blank);
                                }
                                row.cells[k] = Cell {
                                    ch: char::from(b),
                                    ..narrow
                                };
                            }
                            next = char::from(rest.as_bytes()[n - 1]);
                            chars = rest[n..].chars();
                        }
                    }
                } else {
                    if k < occupied {
                        for cell_x in [k, k + 1] {
                            if row.cells[cell_x].attrs.intersects(layout) {
                                Self::clear_wide_at(row, cell_x, &blank);
                            }
                        }
                    }
                    row.cells[k] = Cell { ch: next, ..lead };
                    row.cells[k + 1] = spacer;
                }
                k += width;
                last = next;
                let before = chars.clone();
                let Some(c) = chars.next() else {
                    break None;
                };
                width = Self::plain_width(c);
                if width == 0 {
                    chars = before;
                    break None;
                }
                next = c;
            };
            row.dirty = true;
            row.mark_occupied(k);
            self.last_printed = Some(last);
            if k > right as usize {
                self.cursor.x = right;
                self.cursor.pending_wrap = true; // latch; stay in the last column
            } else {
                self.cursor.x = k as u16;
            }
            if unwritten.is_none() {
                return consumed(&chars);
            }
        }
    }

    /// Whether `c` qualifies for [`Self::print_wide_run`]: a width-2 scalar
    /// that cannot extend another scalar inside the run. Hangul L (GB6) and
    /// skin-tone modifiers can join their predecessors, so both must take
    /// the per-scalar cluster path, including in the middle of a text run.
    pub(crate) fn is_plain_wide(c: char) -> bool {
        Self::print_width_fast(c) == 2
            && !matches!(c, '\u{1100}'..='\u{115f}' | '\u{a960}'..='\u{a97c}' | '\u{1F3FB}'..='\u{1F3FF}')
    }

    /// Bulk print a run of plain width-2 scalars (see [`Self::is_plain_wide`]),
    /// semantically identical to calling [`Self::print`] once per scalar —
    /// the CJK analog of [`Self::print_ascii_run`], with the same hoisted pen
    /// template and per-iteration wrap/latch handling as the per-scalar
    /// width-2 path.
    pub fn print_wide_run(&mut self, text: &str, autowrap: bool, grapheme_clustering: bool) {
        debug_assert!(text.chars().all(|c| Self::print_width_fast(c) == 2));
        if !text.chars().all(Self::is_plain_wide) {
            for c in text.chars() {
                self.print(c, autowrap, grapheme_clustering);
            }
            return;
        }
        self.print_wide_scalars(text.chars(), autowrap, grapheme_clustering);
    }

    /// Iterator-driven core of [`Self::print_wide_run`]: every yielded scalar
    /// must satisfy [`Self::is_plain_wide`]. Taking the scalars as an
    /// iterator lets `print_str` feed the chars it already decoded during
    /// run classification straight through, instead of re-slicing and
    /// re-decoding the source text a second time.
    pub(crate) fn print_wide_scalars<I>(
        &mut self,
        chars: I,
        autowrap: bool,
        grapheme_clustering: bool,
    ) where
        I: Iterator<Item = char>,
    {
        if self.cursor.x < self.left_margin() || self.cursor.x > self.right_margin() {
            for c in chars {
                self.print(c, autowrap, grapheme_clustering);
            }
            return;
        }
        let mut chars = chars.peekable();
        if grapheme_clustering {
            // Only a prefix can extend a pre-existing cluster (for example
            // Hangul LV after L, or an emoji after ZWJ). `is_plain_wide`
            // excludes scalars that could extend within the run itself.
            while let Some(&c) = chars.peek() {
                if !self.extend_cluster_at_cursor(c, autowrap) {
                    break;
                }
                chars.next();
            }
        }
        if chars.peek().is_none() {
            return;
        }
        if self.right_margin() <= self.left_margin() {
            // Degenerate margins take the width-2 special case in `print`;
            // keep the per-scalar path authoritative there.
            for c in chars {
                self.print(c, autowrap, grapheme_clustering);
            }
            return;
        }
        let blank = self.blank();
        let attrs = self.pen_attrs();
        let mut lead = Cell {
            ch: ' ',
            fg: self.cursor.fg,
            bg: self.cursor.bg,
            underline_color: self.cursor.underline_color,
            hyperlink: self.cursor.hyperlink,
            attrs,
            grapheme: None,
        };
        lead.attrs.insert(CellAttrs::WIDE);
        let mut spacer = lead;
        spacer.attrs.remove(CellAttrs::WIDE);
        spacer.attrs.insert(CellAttrs::WIDE_SPACER);
        let left = self.left_margin();
        let right = self.right_margin();
        // Row-segment writer: the wrap/margin decisions run once per row
        // segment instead of once per scalar, and the whole segment is
        // written under one `grid.get_mut` borrow. Semantically identical to
        // the old per-scalar loop — the latch can only engage at a segment
        // boundary, so no mid-segment scalar ever observes `pending_wrap`.
        let mut pending = chars.next();
        while let Some(first) = pending.take() {
            if self.cursor.pending_wrap && autowrap {
                self.mark_soft_wrap();
                self.index();
                self.cursor.x = left;
                self.cursor.pending_wrap = false;
            }
            if self.cursor.x.saturating_add(1) > right {
                if autowrap {
                    let x = self.cursor.x as usize;
                    let pen = self.pen_blank();
                    if let Some(row) = self.grid.get_mut(self.cursor.y as usize) {
                        Self::mark_wide_pad_with_pen(row, x, &blank, &pen);
                        row.dirty = true;
                    }
                    self.mark_soft_wrap();
                    self.index();
                    self.cursor.x = left;
                    self.cursor.pending_wrap = false;
                } else {
                    // No room before the margin and no autowrap: the scalar
                    // drops and the cell and the latch keep what they had
                    // (matches the per-scalar path).
                    self.last_printed = Some(first);
                    pending = chars.next();
                    continue;
                }
            }
            let x = self.cursor.x as usize;
            let Some(row) = self.grid.get_mut(self.cursor.y as usize) else {
                return;
            };
            if x + 2 > row.cells.len() {
                // Off the row: per-scalar `print` drops every such scalar
                // without further state change, so the whole rest drops.
                return;
            }
            // Wide pairs available on this row segment: through the right
            // margin (inclusive) and within the row. `x + 1 <= right` and
            // `x + 2 <= row.cells.len()` both hold here, so at least one
            // pair always fits.
            let seg_end = (right as usize + 1).min(row.cells.len());
            let fit = (seg_end - x) / 2;
            let mut cur = first;
            let mut wrote = 0usize;
            loop {
                let k = x + 2 * wrote;
                for cell_x in [k, k + 1] {
                    if row.cells[cell_x]
                        .attrs
                        .intersects(CellAttrs::WIDE | CellAttrs::WIDE_SPACER)
                    {
                        Self::clear_wide_at(row, cell_x, &blank);
                    }
                }
                row.cells[k] = Cell { ch: cur, ..lead };
                row.cells[k + 1] = spacer;
                self.last_printed = Some(cur);
                wrote += 1;
                if wrote == fit {
                    pending = chars.next();
                    break;
                }
                match chars.next() {
                    Some(next) => cur = next,
                    None => break,
                }
            }
            row.dirty = true;
            row.mark_occupied(x + 2 * wrote);
            let new_x = (x + 2 * wrote) as u16;
            if new_x > right {
                self.cursor.x = right;
                self.cursor.pending_wrap = true; // latch; stay in the last column
            } else {
                self.cursor.x = new_x;
            }
        }
    }

    /// Whether `c` qualifies for [`Self::print_narrow_scalars`]: a non-ASCII
    /// width-1 scalar (Cyrillic, Greek, most symbols) that no other
    /// qualifying scalar can join, so only a run prefix can extend a cluster.
    pub(crate) fn is_plain_narrow(c: char) -> bool {
        !c.is_ascii() && Self::print_width_fast(c) == 1 && Self::join_props(c) & NEVER_JOINS != 0
    }

    /// Bulk print a run of [`Self::is_plain_narrow`] scalars, semantically
    /// identical to calling [`Self::print`] once per scalar — the non-ASCII
    /// sibling of [`Self::print_ascii_run`], iterator-driven like
    /// [`Self::print_wide_scalars`] so `print_str`'s classification decode
    /// feeds it directly.
    pub(crate) fn print_narrow_scalars<I>(
        &mut self,
        chars: I,
        autowrap: bool,
        grapheme_clustering: bool,
    ) where
        I: Iterator<Item = char>,
    {
        if self.cursor.x < self.left_margin() || self.cursor.x > self.right_margin() {
            for c in chars {
                self.print(c, autowrap, grapheme_clustering);
            }
            return;
        }
        let mut chars = chars.peekable();
        if grapheme_clustering {
            // Only a prefix can extend a pre-existing cluster (for example a
            // pictograph after ZWJ); plain-narrow scalars never join each other.
            while chars
                .next_if(|&c| self.extend_cluster_at_cursor(c, autowrap))
                .is_some()
            {}
        }
        let Some(mut cur) = chars.next() else {
            return;
        };
        let bg = self.cursor.bg;
        let template = Cell {
            ch: ' ',
            fg: self.cursor.fg,
            bg,
            underline_color: self.cursor.underline_color,
            hyperlink: self.cursor.hyperlink,
            attrs: self.pen_attrs(),
            grapheme: None,
        };
        let left = self.left_margin();
        let right = self.right_margin();
        loop {
            if self.cursor.pending_wrap && autowrap {
                self.mark_soft_wrap();
                self.index();
                self.cursor.x = left;
                self.cursor.pending_wrap = false;
            }
            let x = self.cursor.x as usize;
            let Some(row) = self.grid.get_mut(self.cursor.y as usize) else {
                return;
            };
            if x + 1 > row.cells.len() {
                return;
            }
            let seg_end = (right as usize + 1).min(row.cells.len());
            let mut k = x;
            let more = loop {
                if row.cells[k]
                    .attrs
                    .intersects(CellAttrs::WIDE | CellAttrs::WIDE_SPACER)
                {
                    Self::clear_wide_at(row, k, &Cell::blank(bg));
                }
                row.cells[k] = Cell {
                    ch: cur,
                    ..template
                };
                self.last_printed = Some(cur);
                k += 1;
                match chars.next() {
                    Some(next) => cur = next,
                    None => break false,
                }
                if k == seg_end {
                    break true;
                }
            };
            row.dirty = true;
            row.mark_occupied(k);
            if k > right as usize {
                self.cursor.x = right;
                self.cursor.pending_wrap = true; // latch; stay in the last column
            } else {
                self.cursor.x = k as u16;
            }
            if !more {
                return;
            }
        }
    }

    pub(super) fn attach_combining_mark(&mut self, c: char) {
        let y = self.cursor.y as usize;
        let Some(row) = self.grid.get_mut(y) else {
            return;
        };
        let Some(x) = Self::combining_target_x(self.cursor.x, self.cursor.pending_wrap) else {
            return;
        };
        let Some(x) = Self::resolve_cluster_target(row, x) else {
            return;
        };

        row.cells[x].push_combining(c);
        row.dirty = true;
    }

    /// The column a zero-width scalar printed at the cursor attaches to, as
    /// Ghostty v1.3.1 picks it (before a spacer resolves to its lead and a
    /// blank target drops the scalar). In column 0 there is none, even with
    /// the deferred-wrap latch set (CBT keeps the latch while moving the
    /// cursor there). Otherwise, with mode 2027 off it is always the column
    /// before the cursor. With mode 2027 on it is the cursor's own column
    /// when autowrap is on and the latch is set (even after CBT moved the
    /// cursor off the last column), or when autowrap is off, the cursor is
    /// in the last column before its right limit and that cell holds a
    /// character (where a wide character that did not fit left the
    /// cursor), latch or not; otherwise it is the column before.
    fn mark_target_x(&self, autowrap: bool, clustering: bool) -> Option<usize> {
        let x = self.cursor.x;
        if x == 0 {
            return None;
        }
        if !clustering {
            return Some(usize::from(x - 1));
        }
        if autowrap {
            return Some(usize::from(if self.cursor.pending_wrap {
                x
            } else {
                x - 1
            }));
        }
        let right_limit = if x > self.right_margin() {
            self.cols
        } else {
            self.right_margin().saturating_add(1)
        };
        let at_cursor = x.saturating_add(1) == right_limit
            && self
                .grid
                .get(self.cursor.y as usize)
                .and_then(|row| row.cells.get(usize::from(x)))
                .is_some_and(|cell| !cell.is_blank());
        Some(usize::from(if at_cursor { x } else { x - 1 }))
    }

    /// A zero-width scalar printed with mode 2027 off, or one mode 2027 did
    /// not join to a cluster (see [`Self::mark_target_x`]).
    fn attach_printed_combining_mark(&mut self, c: char, autowrap: bool, clustering: bool) {
        let Some(target) = self.mark_target_x(autowrap, clustering) else {
            return;
        };
        let y = self.cursor.y as usize;
        let Some(row) = self.grid.get_mut(y) else {
            return;
        };
        let Some(target) = Self::resolve_cluster_target(row, target) else {
            return;
        };
        row.cells[target].push_combining(c);
        row.dirty = true;
    }

    pub(super) fn combining_target_x(cursor_x: u16, pending_wrap: bool) -> Option<usize> {
        if pending_wrap {
            Some(cursor_x as usize)
        } else {
            cursor_x.checked_sub(1).map(usize::from)
        }
    }

    /// Resolve a candidate `x` (from [`Self::combining_target_x`]) to the
    /// cell a combining/cluster-extending scalar actually attaches to: steps
    /// off a `WIDE_SPACER` onto its wide lead, and refuses a still-blank
    /// spacer or an empty cell (nothing to attach to). Shared by
    /// [`Self::attach_combining_mark`] and [`Self::extend_cluster_at_cursor`]
    /// so both honor the same wide-cell invariant (FM-2: a mark landing on
    /// the spacer instead of the lead would desync the cursor from the
    /// rendered cluster).
    pub(super) fn resolve_cluster_target(row: &Row, x: usize) -> Option<usize> {
        if x >= row.cells.len() {
            return None;
        }
        let mut x = x;
        if row.cells[x].attrs.contains(CellAttrs::WIDE_SPACER) && x > 0 {
            x -= 1;
        }
        if row.cells[x].attrs.contains(CellAttrs::WIDE_SPACER) || row.cells[x].is_blank() {
            return None;
        }
        Some(x)
    }

    /// mode 2027 cluster-extension entry point: if the scalar at the cursor
    /// continues the previous cell's cluster, attach it there (cursor stays
    /// put) and report so, or return `false` to fall through to the normal
    /// width-based print path.
    pub(super) fn extend_cluster_at_cursor(&mut self, c: char, autowrap: bool) -> bool {
        let Some(candidate) = self.mark_target_x(autowrap, true) else {
            return false;
        };
        let y = self.cursor.y as usize;
        let Some(row) = self.grid.get_mut(y) else {
            return false;
        };
        let Some(x) = Self::resolve_cluster_target(row, candidate) else {
            return false;
        };
        if !Self::extends_cluster(&row.cells[x], c) {
            return false;
        }
        let wants_wide = Self::push_cluster_scalar(&mut row.cells[x], c);
        row.dirty = true;
        let was_wide = row.cells[x].attrs.contains(CellAttrs::WIDE);
        if !was_wide && wants_wide {
            self.promote_cluster_to_wide(x);
        } else if was_wide && !wants_wide && c == '\u{fe0e}' {
            let blank = self.blank();
            let row = &mut self.grid[y];
            row.cells[x].attrs.remove(CellAttrs::WIDE);
            row.cells[x + 1] = blank;
            if self.cursor.pending_wrap {
                self.cursor.pending_wrap = false;
            } else if self.cursor.x as usize == x + 2 {
                self.cursor.x -= 1;
            }
        }
        true
    }

    /// Whether an attached scalar changed a narrow cluster's rendered width
    /// to two cells. Use sequence width so an invalid VS16 after plain text
    /// cannot widen it. Keycaps without VS16 also have an emoji footprint.
    pub(super) fn cluster_wants_wide(cell: &Cell) -> bool {
        (matches!(cell.ch, '#' | '*' | '0'..='9') && cell.combining().ends_with('\u{20e3}'))
            || Self::with_cell_text(cell, None, unicode_width::UnicodeWidthStr::width) >= 2
    }

    /// Run `f` over the cell's cluster text, plus `next` if given, from a
    /// stack buffer: the cluster paths run per scalar of every emoji/accent
    /// sequence, where a heap `String` per call dominated their cost.
    fn with_cell_text<R>(cell: &Cell, next: Option<char>, f: impl FnOnce(&str) -> R) -> R {
        let mut buf = [0u8; 4 + Cell::MAX_COMBINING_BYTES + 4];
        let tail = cell.combining();
        let mut len = cell.ch.encode_utf8(&mut buf).len();
        buf[len..len + tail.len()].copy_from_slice(tail.as_bytes());
        len += tail.len();
        if let Some(next) = next {
            len += next.encode_utf8(&mut buf[len..]).len();
        }
        f(std::str::from_utf8(&buf[..len]).expect("concatenated UTF-8"))
    }

    /// A cluster at `x` on the cursor row grew from one rendered cell to two
    /// (see [`Self::cluster_wants_wide`]): claim the next cell as its
    /// `WIDE_SPACER` and step the cursor past it. If the spacer would fall
    /// outside the right margin or the row, the cluster stays narrow — the
    /// glyph may overdraw its neighbor, but the grid never desyncs.
    fn promote_cluster_to_wide(&mut self, x: usize) {
        let spacer_x = x + 1;
        let (_, right) = self.print_margins(x as u16);
        if spacer_x > right as usize {
            return;
        }
        let blank = self.blank();
        let y = self.cursor.y as usize;
        let Some(row) = self.grid.get_mut(y) else {
            return;
        };
        if spacer_x >= row.cells.len() {
            return;
        }
        Self::clear_wide_at(row, spacer_x, &blank);
        let lead = &mut row.cells[x];
        lead.attrs.insert(CellAttrs::WIDE);
        let (fg, bg, underline_color, hyperlink) =
            (lead.fg, lead.bg, lead.underline_color, lead.hyperlink);
        let mut spacer_attrs = lead.attrs;
        spacer_attrs.remove(CellAttrs::WIDE);
        spacer_attrs.insert(CellAttrs::WIDE_SPACER);
        row.cells[spacer_x] = Cell {
            ch: ' ',
            fg,
            bg,
            underline_color,
            hyperlink,
            attrs: spacer_attrs,
            grapheme: None,
        };
        row.dirty = true;
        if self.cursor.x as usize == spacer_x {
            if self.cursor.x.saturating_add(1) > right {
                self.cursor.x = right;
                self.cursor.pending_wrap = true;
            } else {
                self.cursor.x += 1;
            }
        }
    }

    /// UAX #29 joining properties of `c` ([`NEVER_JOINS`], [`ATTACHES`],
    /// [`ACCEPTS_EXTEND`]) that let [`Self::extends_cluster`] settle the
    /// common cases without segmenting: the bulk unicode ingest profile spent
    /// ~40% of its time in per-scalar `String` + segmentation there. Each
    /// property is probed through the segmenter itself (like
    /// [`Self::print_width_fast`]'s table), so the fast answers can never
    /// disagree with the slow path. Memoized per scalar for planes 0-1.
    fn join_props(c: char) -> u8 {
        const COMPUTED: u8 = 1;
        static CACHE: [std::sync::atomic::AtomicU8; 0x20000] =
            [const { std::sync::atomic::AtomicU8::new(0) }; 0x20000];
        let compute = || {
            let breaks = |a: char, b: char| {
                let mut buf = [0u8; 8];
                let n = a.encode_utf8(&mut buf).len();
                let m = b.encode_utf8(&mut buf[n..]).len();
                let s = std::str::from_utf8(&buf[..n + m]).expect("two encoded scalars");
                s.graphemes(true).nth(1).is_some()
            };
            const L: char = '\u{1100}';
            const V: char = '\u{1161}';
            const T: char = '\u{11a8}';
            const LV: char = '\u{ac00}';
            const RI: char = '\u{1f1e6}';
            const EXTEND: char = '\u{0300}';
            let mut props = COMPUTED;
            if !c.is_control()
                && [L, V, LV, RI, 'a'].iter().all(|&p| breaks(p, c))
                && [V, T, RI, 'a'].iter().all(|&n| breaks(c, n))
            {
                props |= NEVER_JOINS;
            }
            if !breaks('a', c) {
                props |= ATTACHES;
            }
            if !breaks(c, EXTEND) {
                props |= ACCEPTS_EXTEND;
            }
            props
        };
        let Some(slot) = CACHE.get(c as usize) else {
            return compute();
        };
        let cached = slot.load(std::sync::atomic::Ordering::Relaxed);
        if cached & COMPUTED != 0 {
            return cached;
        }
        let props = compute();
        slot.store(props, std::sync::atomic::Ordering::Relaxed);
        props
    }

    /// Slot in a 256-entry direct-mapped memo keyed on a cluster (base scalar
    /// + interned tail) and the scalar being added to it.
    fn memo_slot(ch: char, tail: Option<crate::grapheme::GraphemeId>, next: char) -> usize {
        let tail = tail.map_or(0, crate::grapheme::GraphemeId::raw);
        let key = (u64::from(ch) << 42) ^ (u64::from(tail) << 21) ^ u64::from(next);
        (key.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 56) as usize
    }

    /// [`Cell::push_combining`] then [`Self::cluster_wants_wide`], memoized:
    /// both are pure in (base, tail, scalar) because interned tails never
    /// change, and together they were ~9% of the bulk unicode ingest profile
    /// (interner lock + hash, width of the grown cluster).
    fn push_cluster_scalar(cell: &mut Cell, c: char) -> bool {
        type Tail = Option<crate::grapheme::GraphemeId>;
        type Memo = [Option<(char, Tail, char, Tail, bool)>; 256];
        thread_local! {
            static MEMO: std::cell::RefCell<Memo> = const { std::cell::RefCell::new([None; 256]) };
        }
        let (ch, tail) = (cell.ch, cell.grapheme);
        let slot = Self::memo_slot(ch, tail, c);
        MEMO.with_borrow_mut(|memo| {
            if let Some((memo_ch, memo_tail, memo_c, grown, wants_wide)) = memo[slot]
                && (memo_ch, memo_tail, memo_c) == (ch, tail, c)
            {
                cell.grapheme = grown;
                return wants_wide;
            }
            cell.push_combining(c);
            let wants_wide = Self::cluster_wants_wide(cell);
            // A tail the interner refused (cap reached) may intern later;
            // only a tail that actually grew is stable enough to replay.
            if cell.grapheme != tail {
                memo[slot] = Some((ch, tail, c, cell.grapheme, wants_wide));
            }
            wants_wide
        })
    }

    /// UAX #29 boundaries prevent a trailing ZWJ from swallowing unrelated
    /// text and keep regional-indicator pairs separate from the next flag.
    pub(super) fn extends_cluster(target: &Cell, next: char) -> bool {
        if target.ch.is_ascii() && next.is_ascii() {
            return false;
        }
        // A tail-less cell is trivially one cluster, so the pair rules decide
        // alone. A tail may already hold several clusters (marks attached
        // with mode 2027 off), which only the whole-text segmentation sees.
        if target.grapheme.is_none() {
            let (ch_props, next_props) = (Self::join_props(target.ch), Self::join_props(next));
            if next_props & ATTACHES != 0 && ch_props & ACCEPTS_EXTEND != 0 {
                return true;
            }
            if ch_props & next_props & NEVER_JOINS != 0 {
                return false;
            }
        }
        // Tailed cells (emoji with VS16, ZWJ sequences) and the pairs the table
        // can't decide (Hangul runs) come from a small set per stream, and an
        // interned tail never changes, so the whole-text verdict is memoized
        // on (base, tail id, next) in a direct-mapped table.
        type Memo = [Option<(char, Option<crate::grapheme::GraphemeId>, char, bool)>; 256];
        thread_local! {
            static MEMO: std::cell::RefCell<Memo> = const { std::cell::RefCell::new([None; 256]) };
        }
        let segment = || {
            Self::with_cell_text(target, Some(next), |text| {
                text.graphemes(true).nth(1).is_none()
            })
        };
        let tail = target.grapheme;
        let slot = Self::memo_slot(target.ch, tail, next);
        MEMO.with_borrow_mut(|memo| match memo[slot] {
            Some((ch, memo_tail, memo_next, extends))
                if ch == target.ch && memo_tail == tail && memo_next == next =>
            {
                extends
            }
            _ => {
                let extends = segment();
                memo[slot] = Some((target.ch, tail, next, extends));
                extends
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One scalar per UAX #29 class, plus the bulk-corpus scalars.
    const CLASSES: &[char] = &[
        'a',
        '#',
        '\u{e9}',
        '\u{441}',
        '\u{300}',
        '\u{fe0f}',
        '\u{fe0e}',
        '\u{200d}',
        '\u{200b}',
        '\u{ad}',
        '\u{903}',
        '\u{600}',
        '\u{1100}',
        '\u{1161}',
        '\u{11a8}',
        '\u{ac00}',
        '\u{ac01}',
        '\u{1f1e6}',
        '\u{1f1ef}',
        '\u{1f600}',
        '\u{1f3fb}',
        '\u{2764}',
        '\u{915}',
        '\u{94d}',
        'あ',
        '漢',
        '、',
        '\u{3099}',
        '\u{ff9e}',
        '\u{e0061}',
        '\u{20e3}',
        '\u{1f441}',
        '\u{1f5e8}',
        '\u{103aa}',
        '\u{20000}',
    ];

    fn segmenter_extends(target: &Cell, next: char) -> bool {
        let mut text = target.text();
        text.push(next);
        text.graphemes(true).nth(1).is_none()
    }

    #[test]
    fn extends_cluster_fast_paths_agree_with_the_segmenter() {
        let mut targets = Vec::new();
        for &ch in CLASSES {
            let cell = Cell {
                ch,
                ..Cell::default()
            };
            targets.push(cell);
            for &tail in CLASSES {
                let mut with_tail = cell;
                with_tail.set_combining(&tail.to_string());
                targets.push(with_tail);
            }
        }
        // Twice: the second pass answers from the memo.
        for _ in 0..2 {
            for target in &targets {
                for &next in CLASSES {
                    assert_eq!(
                        Screen::extends_cluster(target, next),
                        segmenter_extends(target, next),
                        "target {:?} next {next:?}",
                        target.text()
                    );
                }
            }
        }
    }

    #[test]
    fn never_joining_scalars_always_break_against_each_other() {
        let reps: Vec<char> = CLASSES
            .iter()
            .copied()
            .filter(|&c| Screen::join_props(c) & NEVER_JOINS != 0)
            .collect();
        assert!(reps.contains(&'あ') && reps.contains(&'\u{1f600}') && reps.contains(&'\u{915}'));
        for c in (0..0x20000).step_by(7).filter_map(char::from_u32) {
            if Screen::join_props(c) & NEVER_JOINS == 0 {
                continue;
            }
            for &r in &reps {
                for pair in [[c, r], [r, c]] {
                    let text: String = pair.iter().collect();
                    assert_eq!(text.graphemes(true).count(), 2, "{pair:?} joined");
                }
            }
        }
    }
}
