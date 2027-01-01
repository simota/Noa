//! `Screen` editing: kitty placements, scroll regions, cursor movement,
//! tab stops, margins, and erase/insert/delete.

use super::*;
use crate::kitty::KittyError;
use crate::kitty_placeholder::scan_row;
use std::collections::{HashMap, HashSet};

impl Screen {
    pub(crate) fn clear_scrollback(&mut self) {
        self.collapse_scrollback();
        self.clear_selection();
        self.clear_search();
    }

    /// Drop the scrollback and collapse the session-absolute coordinate
    /// space by its length: Kitty placements anchored in the cleared history
    /// go, survivors in the live area re-anchor into the shrunken space so
    /// they keep their screen position. Shared by [`Self::clear_scrollback`]
    /// (the app's "Clear Scrollback" action) and `ED 3`, which used to be two
    /// diverging copies — the former left every anchor `old_len` rows too
    /// high and pushed visible images off-screen (N06). Returns the number
    /// of rows removed, for callers that also shift a selection.
    fn collapse_scrollback(&mut self) -> usize {
        let old_len = self.scrollback.len();
        let old_live_top = self.live_area_abs_top();
        self.start_new_history_space();
        if old_len > 0 {
            self.invalidate_coordinate_space();
        }
        self.scrollback.clear();
        self.viewport_offset = 0;
        self.retain_kitty_placements(|p| {
            if p.anchor_abs_row < old_live_top {
                false
            } else {
                p.anchor_abs_row -= old_len;
                true
            }
        });
        old_len
    }

    /// Ghostty parity: the non-prompt branch of `Termio.clearScreen` — erase
    /// the rows above the cursor and shift the remaining rows up so the
    /// cursor's row content lands on row 0 (`cursor.y` becomes `0`;
    /// `cursor.x` is untouched). No-op if the cursor is already on row 0.
    pub(crate) fn erase_rows_above_cursor(&mut self) {
        let n = usize::from(self.cursor.y);
        if n == 0 {
            return;
        }
        let blank = self.blank();
        self.grid.canonicalize().rotate_left(n);
        for row in &mut self.grid.canonicalize()[self.rows as usize - n..] {
            row.clear(&blank);
        }
        for row in &mut self.grid {
            row.dirty = true;
        }
        self.cursor.y = 0;
        self.viewport_offset = 0;
        // The rotated-away rows may have carried the selection; content
        // moved, so don't let a later copy pick up whatever is written there
        // next (same rationale as `EraseDisplay::Complete` above).
        self.clear_selection();
        // Ghostty deletes all graphics placements on this screen here; the
        // shared `ImageStore` on `Terminal` (image data, quota-evicted) is
        // untouched since it also backs the alternate screen.
        let last = self.rows as usize - 1;
        self.remove_placements_intersecting_grid_rows(0, last);
    }

    pub(crate) fn select_all(&mut self) {
        let total_rows = self.scrollback.len() + self.grid.len();
        if total_rows == 0 || self.cols == 0 || !self.has_selectable_text() {
            self.selection = None;
            return;
        }

        self.selection = Some(Selection::new(
            SelectionPoint::new(0, 0),
            SelectionPoint::new(self.cols - 1, total_rows - 1),
        ));
    }

    /// Re-derive every placement's cell span (and the cell height its
    /// clipping uses) for a new cell size: Ghostty sizes placements from the
    /// current cell metrics, so an image drawn at its own pixel size covers
    /// more rows once the font shrinks.
    pub(crate) fn rescale_kitty_placements(&mut self, cell_w: u32, cell_h: u32) {
        for p in &mut self.kitty_placements {
            let Some([_, _, w, h]) = p.src else {
                continue;
            };
            let [trim_top, trim_bottom] = p.src_trim_y.map(f64::from);
            (p.cols, p.rows) = super::kitty_cell_span(
                [f64::from(w), f64::from(h) - trim_top - trim_bottom],
                [p.req_cols, p.req_rows],
                [cell_w, cell_h],
                [u32::from(p.cell_x_off), u32::from(p.cell_y_off)],
            );
            p.cell_px = [cell_w, cell_h];
        }
    }

    /// Insert a placement, replacing any existing one with the same
    /// `(image_id, placement_id)` — this is how an unnamed placement (`p=0`) of
    /// an image overwrites its predecessor. A replaced parent keeps its
    /// relative children: they follow it to its new position.
    pub fn insert_kitty_placement(&mut self, placement: KittyPlacement) {
        self.kitty_placements.retain(|p| p.key() != placement.key());
        // Abuse guard: a client minting a fresh `p=` id per put grows this
        // vec without bound (image *data* is quota-capped in `ImageStore`,
        // placements were not). Drop the oldest placement past the cap —
        // scroll-eviction pruning handles the normal decay path.
        if self.kitty_placements.len() >= KITTY_PLACEMENT_CAP {
            self.kitty_placements.remove(0);
        }
        self.kitty_placements.push(placement);
        self.drop_orphaned_kitty_placements();
    }

    /// Remove placements for which `should_delete` returns true, along with
    /// their relative descendants. Returns the image ids of all removed
    /// placements.
    pub fn delete_kitty_placements<F>(&mut self, should_delete: F) -> Vec<u32>
    where
        F: Fn(&KittyPlacement) -> bool,
    {
        let mut removed = Vec::new();
        self.kitty_placements.retain(|p| {
            if should_delete(p) {
                removed.push(p.image_id);
                false
            } else {
                true
            }
        });
        removed.extend(self.drop_orphaned_kitty_placements());
        removed
    }

    /// Drop placements whose content has scrolled entirely off the top of the
    /// scrollback (session-absolute rows below `rows_evicted`).
    pub fn prune_evicted_placements(&mut self) {
        let floor = self.rows_evicted;
        self.retain_kitty_placements(|p| p.anchor_abs_row + p.rows as usize > floor);
    }

    pub(super) fn cut_placements_before(&mut self, end: usize) {
        let cuts: HashMap<(u32, u32), i64> = self
            .kitty_placements
            .iter()
            .filter(|p| !p.is_virtual)
            .filter_map(|p| {
                let (top, _) = self.relative_placement_origin(p, &HashMap::new())?;
                Some((p.key(), end as i64 - top))
            })
            .filter(|&(_, cut)| cut > 0)
            .collect();
        let cut_of = |key| cuts.get(&key).copied().unwrap_or(0);
        self.kitty_placements.retain_mut(|p| {
            let cut = cut_of(p.key());
            match &mut p.parent {
                Some(parent) => {
                    let parent_cut = cut_of((parent.image_id, parent.placement_id));
                    parent.y_off = (i64::from(parent.y_off) + cut - parent_cut) as i32;
                }
                None => p.anchor_abs_row = p.anchor_abs_row.max(end),
            }
            cut == 0 || (cut < i64::from(p.rows) && cut_placement_top(p, cut))
        });
        self.drop_orphaned_kitty_placements();
    }

    /// `retain_mut` over the placements whose position is their own anchor,
    /// then delete the relative placements whose parent did not survive. The
    /// automatic, position-driven removals (scrolls, reflow, eviction) go
    /// through here; relative placements are skipped by `keep` since their
    /// anchors are meaningless and they follow their parent instead.
    pub(super) fn retain_kitty_placements(
        &mut self,
        mut keep: impl FnMut(&mut KittyPlacement) -> bool,
    ) {
        self.kitty_placements
            .retain_mut(|p| p.parent.is_some() || keep(p));
        // The cascaded children's images are kept, as Ghostty keeps them on
        // every automatic removal path (its `removeOrphans` frees only for an
        // uppercase `a=d`).
        self.drop_orphaned_kitty_placements();
    }

    /// Kitty spec: "If its parent is deleted, it is deleted as well" —
    /// transitively. Returns the image ids of the placements removed.
    fn drop_orphaned_kitty_placements(&mut self) -> Vec<u32> {
        let mut removed = Vec::new();
        if !self.kitty_placements.iter().any(|p| p.parent.is_some()) {
            return removed;
        }
        loop {
            let keys: HashSet<(u32, u32)> = self
                .kitty_placements
                .iter()
                .map(KittyPlacement::key)
                .collect();
            let before = removed.len();
            self.kitty_placements.retain(|p| {
                let orphan = p
                    .parent
                    .is_some_and(|parent| !keys.contains(&(parent.image_id, parent.placement_id)));
                if orphan {
                    removed.push(p.image_id);
                }
                !orphan
            });
            if removed.len() == before {
                return removed;
            }
        }
    }

    /// The placement identified by `key` (`(image_id, placement_id)`).
    pub(crate) fn kitty_placement(&self, key: (u32, u32)) -> Option<&KittyPlacement> {
        self.kitty_placements.iter().find(|p| p.key() == key)
    }

    /// Walk `p`'s relative-parent chain to its root, returning the root and
    /// `p`'s summed `(x, y)` cell offset from the root's top-left. `None` only
    /// if a link is missing, which the orphan cascade never leaves behind.
    pub(crate) fn kitty_relative_origin<'a>(
        &'a self,
        p: &'a KittyPlacement,
    ) -> Option<(&'a KittyPlacement, i64, i64)> {
        let (mut current, mut dx, mut dy) = (p, 0i64, 0i64);
        // Cycles are rejected at creation, so a chain has at most `len` links.
        for _ in 0..=self.kitty_placements.len() {
            let Some(parent) = current.parent else {
                return Some((current, dx, dy));
            };
            dx += i64::from(parent.x_off);
            dy += i64::from(parent.y_off);
            current = self.kitty_placement((parent.image_id, parent.placement_id))?;
        }
        None
    }

    /// Session-absolute top-left `(row, col)` of relative placement `p`: its
    /// root's position plus the summed offsets, unclamped. A virtual root is
    /// positioned by `virtual_origins` (see [`Self::virtual_placement_origins`]);
    /// `None` when it has no entry there.
    pub(crate) fn relative_placement_origin(
        &self,
        p: &KittyPlacement,
        virtual_origins: &HashMap<(u32, u32), (i64, i64)>,
    ) -> Option<(i64, i64)> {
        let (root, dx, dy) = self.kitty_relative_origin(p)?;
        let (row, col) = if root.is_virtual {
            *virtual_origins.get(&root.key())?
        } else {
            (root.anchor_abs_row as i64, i64::from(root.anchor_col))
        };
        Some((row + dy, col + dx))
    }

    /// The virtual placement a placeholder run for `image_id` (and
    /// `placement_id`, when the placeholder encodes one) resolves to.
    pub(crate) fn virtual_placement_for(
        &self,
        image_id: u32,
        placement_id: u32,
    ) -> Option<&KittyPlacement> {
        self.kitty_placements.iter().find(|p| {
            p.is_virtual
                && p.image_id == image_id
                && (placement_id == 0 || p.placement_id == placement_id)
        })
    }

    /// Session-absolute `(row, col)` origins of the virtual placements whose
    /// placeholder cells appear in storage rows `rows` (`0` = oldest retained
    /// row) — per the Kitty spec, the minimum y and x of those cells.
    pub(crate) fn virtual_placement_origins(
        &self,
        rows: Range<usize>,
    ) -> HashMap<(u32, u32), (i64, i64)> {
        let mut origins: HashMap<(u32, u32), (i64, i64)> = HashMap::new();
        for idx in rows {
            let Some(row) = self.storage_row(idx) else {
                continue;
            };
            for run in scan_row(&row.cells) {
                let Some(vp) = self.virtual_placement_for(run.image_id, run.placement_id) else {
                    continue;
                };
                let origin = ((self.rows_evicted + idx) as i64, i64::from(run.screen_x));
                origins
                    .entry(vp.key())
                    .and_modify(|(min_row, min_col)| {
                        *min_row = (*min_row).min(origin.0);
                        *min_col = (*min_col).min(origin.1);
                    })
                    .or_insert(origin);
            }
        }
        origins
    }

    /// [`Self::virtual_placement_origins`] over the viewport rows.
    pub(crate) fn visible_virtual_placement_origins(&self) -> HashMap<(u32, u32), (i64, i64)> {
        let base = self.visible_row_base();
        self.virtual_placement_origins(base..(base + self.rows as usize).min(self.total_rows()))
    }

    /// Validate making the placement keyed `key` relative to `parent`: the
    /// parent must exist (`ENOPARENT`), `key` must not be among its ancestors
    /// (`ECYCLE` — a re-put of a parent onto its own descendant), and the
    /// chain — down to `key`'s deepest existing descendant — must stay within
    /// [`KITTY_MAX_RELATIVE_DEPTH`] (`ETOODEEP`).
    pub(crate) fn check_kitty_parent(
        &self,
        key: (u32, u32),
        parent: KittyParent,
    ) -> Result<(), KittyError> {
        let mut current = self
            .kitty_placement((parent.image_id, parent.placement_id))
            .ok_or(KittyError::NoParent)?;
        let mut depth = 1;
        loop {
            if current.key() == key {
                return Err(KittyError::Cycle);
            }
            let Some(next) = current.parent else {
                if depth + self.kitty_descendant_depth(key) > KITTY_MAX_RELATIVE_DEPTH {
                    return Err(KittyError::TooDeep);
                }
                return Ok(());
            };
            depth += 1;
            if depth > KITTY_MAX_RELATIVE_DEPTH {
                return Err(KittyError::TooDeep);
            }
            current = self
                .kitty_placement((next.image_id, next.placement_id))
                .ok_or(KittyError::NoParent)?;
        }
    }

    /// How many generations of relative placements hang below `key`.
    fn kitty_descendant_depth(&self, key: (u32, u32)) -> usize {
        self.kitty_placements
            .iter()
            .filter(|p| {
                p.parent
                    .is_some_and(|q| (q.image_id, q.placement_id) == key)
            })
            .map(|p| 1 + self.kitty_descendant_depth(p.key()))
            .max()
            .unwrap_or(0)
    }

    /// Placements projected into the current viewport (non-virtual, intersecting
    /// the visible rows), sorted by z ascending for back-to-front compositing.
    pub fn visible_kitty_placements(&self) -> Vec<VisibleKittyPlacement> {
        if self.kitty_placements.is_empty() {
            return Vec::new();
        }
        let base_abs = (self.rows_evicted + self.visible_row_base()) as i64;
        let mut out: Vec<VisibleKittyPlacement> = self
            .kitty_placements
            .iter()
            .filter(|p| !p.is_virtual)
            .filter_map(|p| {
                let (abs_row, col) = if p.parent.is_some() {
                    // A chain rooted at a virtual placement has no origin
                    // here; it is projected with its placeholder cells
                    // (`Terminal::kitty_placeholder_placements`).
                    self.relative_placement_origin(p, &HashMap::new())?
                } else {
                    (p.anchor_abs_row as i64, i64::from(p.anchor_col))
                };
                p.project(col, abs_row - base_abs, self.rows)
            })
            .collect();
        out.sort_by_key(|p| p.z);
        out
    }

    /// Remove placements intersecting a grid row band `[top, bottom]` (0-based
    /// grid rows). Used by the screen clears.
    pub(super) fn remove_placements_intersecting_grid_rows(&mut self, top: usize, bottom: usize) {
        if self.kitty_placements.is_empty() {
            return;
        }
        let base = self.live_area_abs_top();
        let r_top = base + top;
        let r_bot = base + bottom;
        self.retain_kitty_placements(|p| {
            let p_top = p.anchor_abs_row;
            let p_bot = p.anchor_abs_row + p.rows as usize;
            p_bot <= r_top || p_top > r_bot
        });
        // `retain_kitty_placements` keeps relative placements with their
        // parent, but a clear removes what it covers wherever the parent is
        // (one in scrollback can hang a child on screen), so test their
        // resolved rows too.
        let (r_top, r_bot) = (r_top as i64, r_bot as i64);
        let covered: HashSet<(u32, u32)> = self
            .kitty_placements
            .iter()
            .filter(|p| p.parent.is_some())
            .filter(|p| {
                self.relative_placement_origin(p, &HashMap::new())
                    .is_some_and(|(row, _)| row + i64::from(p.rows) > r_top && row <= r_bot)
            })
            .map(KittyPlacement::key)
            .collect();
        if !covered.is_empty() {
            self.delete_kitty_placements(|p| covered.contains(&p.key()));
        }
    }

    /// Track placements across a scroll-up of grid rows `[top, bottom]` by `n`.
    /// A full-screen scroll that recorded scrollback needs nothing (absolute
    /// coordinates already follow the pushed rows); one that didn't shifts
    /// anchors up by `n`, dropping those that fall off the top. A partial
    /// region scrolls the placements inside it (see
    /// [`Self::scroll_placements_in_region`]).
    pub(super) fn track_scroll_up(&mut self, top: usize, bottom: usize, n: usize, recorded: bool) {
        if self.kitty_placements.is_empty() {
            return;
        }
        let full = top == 0 && bottom == self.rows as usize - 1;
        if !full {
            let pushed = if recorded { n } else { 0 };
            self.scroll_placements_in_region(top, bottom, -(n as i64), pushed, None);
        } else if !recorded {
            let base = self.live_area_abs_top();
            self.retain_kitty_placements(|p| {
                if p.anchor_abs_row + p.rows as usize <= base + n {
                    false
                } else {
                    p.anchor_abs_row = p.anchor_abs_row.saturating_sub(n);
                    true
                }
            });
        }
    }

    /// Track placements across a scroll-down of grid rows `[top, bottom]` by `n`
    /// (`scroll_down_region` never records scrollback). A full-screen scroll
    /// shifts anchors down by `n` (dropping those pushed past the bottom); a
    /// partial region scrolls the placements inside it.
    pub(super) fn track_scroll_down(&mut self, top: usize, bottom: usize, n: usize) {
        if self.kitty_placements.is_empty() {
            return;
        }
        let full = top == 0 && bottom == self.rows as usize - 1;
        if full {
            let base = self.live_area_abs_top();
            let floor = base + self.rows as usize;
            self.retain_kitty_placements(|p| {
                p.anchor_abs_row += n;
                p.anchor_abs_row < floor
            });
        } else {
            self.scroll_placements_in_region(top, bottom, n as i64, 0, None);
        }
    }

    /// Move the placements lying wholly inside the scroll region — grid rows
    /// `[top, bottom]` and, with narrow horizontal margins, `columns` — by
    /// `delta` rows with the text, clipping what passes the region's edge and
    /// deleting those clipped away entirely (Ghostty 1.4.0, after Kitty).
    /// Placements straddling the region stay on their grid row. `pushed` is
    /// how many rows the scroll sealed into scrollback, moving the live area
    /// down in absolute rows.
    fn scroll_placements_in_region(
        &mut self,
        top: usize,
        bottom: usize,
        delta: i64,
        pushed: usize,
        columns: Option<(u16, u16)>,
    ) {
        if self.kitty_placements.is_empty() {
            return;
        }
        let base_after = self.live_area_abs_top() as i64;
        let base_before = base_after - pushed as i64;
        let (top, bottom) = (top as i64, bottom as i64);
        self.retain_kitty_placements(|p| {
            let r0 = p.anchor_abs_row as i64 - base_before;
            if r0 < 0 {
                // Starts in scrollback, which a region scroll never touches.
                return true;
            }
            let r1 = r0 + i64::from(p.rows) - 1;
            let inside_cols = columns.is_none_or(|(left, right)| {
                p.anchor_col >= left
                    && u32::from(p.anchor_col) + u32::from(p.cols) - 1 <= u32::from(right)
            });
            let mut new_r0 = r0;
            // A virtual placement's image grid is fixed; its placeholder
            // cells scroll with the text and carry the image rows they show.
            if !p.is_virtual && inside_cols && r0 >= top && r1 <= bottom {
                let (moved_top, moved_bottom) = (r0 + delta, r1 + delta);
                if moved_bottom < top || moved_top > bottom {
                    return false;
                }
                let clip_top = (top - moved_top).max(0);
                let clip_bottom = (moved_bottom - bottom).max(0);
                if clip_top + clip_bottom > 0 && !clip_placement_rows(p, clip_top, clip_bottom) {
                    return false;
                }
                new_r0 = moved_top + clip_top;
            }
            p.anchor_abs_row = (base_after + new_r0) as usize;
            true
        });
    }

    // ── vertical motion / scroll ────────────────────────────────────

    /// Index (IND / LF without CR): down one row, scrolling at the region bottom.
    /// At the bottom margin with the cursor outside the DECSLRM margins it
    /// neither scrolls nor moves (Ghostty v1.3.1).
    pub fn index(&mut self) {
        self.cursor.pending_wrap = false;
        if self.cursor.y == self.region.bottom {
            if (self.left_margin()..=self.right_margin()).contains(&self.cursor.x) {
                self.scroll_up_region(1);
            }
        } else if self.cursor.y + 1 < self.rows {
            self.cursor.y += 1;
        }
    }

    /// Reverse index (RI): up one row, scrolling down at the region top.
    /// A move up clears the deferred-wrap latch; a scroll keeps it, so the
    /// next print still wraps (Ghostty v1.3.1).
    /// At the top margin with the cursor outside the DECSLRM margins it
    /// neither scrolls nor moves.
    pub fn reverse_index(&mut self) {
        if self.cursor.y == self.region.top {
            if (self.left_margin()..=self.right_margin()).contains(&self.cursor.x) {
                self.scroll_down_region(1);
            } else {
                self.cursor.pending_wrap = false;
            }
        } else {
            self.cursor.pending_wrap = false;
            if self.cursor.y > 0 {
                self.cursor.y -= 1;
            }
        }
    }

    /// Seal `n` rows starting at logical row `top` into scrollback (deferred,
    /// O(1) per row — see `PagedScrollback::push_row_deferred`), replacing
    /// each in place with a recycled pre-blanked carcass (or a fresh blank
    /// row when the pool is empty). Shared by both `scroll_up_region`
    /// branches below; returns the row count evicted from scrollback by the
    /// push.
    fn seal_scrolled_rows(&mut self, top: usize, n: usize, blank: &Cell) -> usize {
        let default_blank = Self::is_default_blank(blank);
        let mut evicted = 0;
        for i in top..top + n {
            let replacement = match self.scrollback.take_blank_row(self.cols) {
                Some(row) if default_blank => row,
                Some(mut row) => {
                    row.clear(blank);
                    row
                }
                None => Self::row_with_blank(self.cols, blank),
            };
            let sealed = std::mem::replace(&mut self.grid[i], replacement);
            evicted += self.scrollback.push_row_deferred(sealed);
        }
        evicted
    }

    /// `SU`: scroll the region up by `n` rows. A region that starts at the
    /// top row scrolls like `IND` at its bottom (into scrollback on the
    /// primary screen); one below it deletes `n` lines at its top, so, as
    /// for DL, every row in it loses its soft-wrap flag (Ghostty v1.3.1).
    pub fn scroll_up(&mut self, n: u16) {
        let (top, bottom) = (self.region.top as usize, self.region.bottom as usize);
        if top == 0 || top > bottom || self.has_narrow_horizontal_margins() {
            self.scroll_up_region(n);
            return;
        }
        let old_wraps = self.region_wraps(top, bottom);
        self.scroll_up_region(n);
        let n = usize::from(n).min(bottom - top + 1);
        self.settle_shifted_wraps(top, bottom, n, &old_wraps);
    }

    /// The soft-wrap flags of rows `top..=bottom`.
    fn region_wraps(&mut self, top: usize, bottom: usize) -> Vec<bool> {
        self.grid.canonicalize()[top..=bottom]
            .iter()
            .map(|row| row.wrapped)
            .collect()
    }

    /// Soft-wrap flags after IL, DL, SD, RI at the top margin, or SU below
    /// the top row shifted rows `top..=bottom` by `n`, given the flags they
    /// had before (`old`). Ghostty v1.3.1 shifts by swapping each row with
    /// the one `n` away and clears the flag on both rows of every swap; a
    /// row no swap reached (the middle of the region when `n` is more than
    /// half of it, or all of it when `n` covers it) is only erased and
    /// keeps the flag it had.
    fn settle_shifted_wraps(&mut self, top: usize, bottom: usize, n: usize, old: &[bool]) {
        let len = bottom + 1 - top;
        let rows = self.grid.canonicalize();
        for (i, row) in rows[top..=bottom].iter_mut().enumerate() {
            let swapped = n < len && (i + n < len || i >= n);
            row.wrapped = !swapped && old[i];
        }
    }

    /// Scroll the scroll region up by `n` rows (top rows discarded; inc-1 has
    /// no scrollback retention — `PageList` lands in inc≥3).
    pub fn scroll_up_region(&mut self, n: u16) {
        let (top, bottom) = (self.region.top as usize, self.region.bottom as usize);
        if bottom < top {
            return;
        }
        let len = bottom - top + 1;
        let n = (n as usize).min(len);
        if n == 0 {
            return;
        }
        if self.has_narrow_horizontal_margins() {
            self.scroll_rectangle_up(top, bottom, n);
            let columns = (self.left_margin(), self.right_margin());
            self.scroll_placements_in_region(top, bottom, -(n as i64), 0, Some(columns));
            return;
        }
        let recorded = self.records_scrollback_for_region(top, bottom);
        let full_height = top == 0 && bottom + 1 == self.rows as usize;
        if n == 1 && full_height && recorded {
            // Every `LF`/`IND` at the bottom margin with the default
            // full-screen scroll region takes this exact shape — the
            // overwhelmingly common case in any line-oriented flood. It's
            // the general body below with every branch that this
            // combination always resolves the same way already folded in:
            // the single-row seal loop collapses to one move, the
            // `!full_height` point-shift and non-recorded post-rotate clear
            // are dead, and `track_scroll_up` is a guaranteed no-op when
            // `recorded` is true (see its own `|| recorded` early return) so
            // the call itself is skipped rather than made just to return.
            self.scroll_up_one_full_recorded();
            return;
        }
        let blank = self.blank();

        if full_height {
            // Ring fast path (wish#4 track B): a full-height scroll retires
            // the `n` top rows and welcomes `n` fresh rows at the bottom, but
            // every *other* row never changes physical storage slot — only
            // which logical index it answers to. Seal/replace the `n`
            // retiring rows in place (same per-row cost as the conventional
            // path below) and advance the ring base instead of
            // `Vec::rotate_left`ing every row header — see `RingGrid`'s doc
            // and `.agents/reports/wish4-apply-hotpath.md` §4②③ (that rotate
            // plus its driven `_platform_memmove` were ~11-34% of owner apply
            // time on exactly this call, depending on workload).
            if recorded {
                let evicted = self.seal_scrolled_rows(0, n, &blank);
                // full_height ⇒ no fixed live rows below the region for
                // `shift_tracked_points_down_from` to move (that call only
                // matters for the partial-region branch below).
                self.note_scrollback_evictions(evicted);
                self.pin_viewport_for_scrollback_push(n, true);
                self.grid.advance_base(n);
                // A scrollback-recording scroll is a pure translation of the
                // viewport: every surviving row keeps its content and dirty
                // bit (untouched — the ring never moved them), and the `n`
                // rows sealed in above already carry `dirty = true` from
                // their own construction/clear. `scroll_shift` tells the
                // renderer to translate its per-row cache instead of
                // rebuilding every row.
                self.scroll_shift = self.scroll_shift.saturating_add(n);
            } else {
                // Scrollback disabled: the retiring rows' content is simply
                // discarded, so blank them in place instead of sealing.
                // Each keeps its soft-wrap flag: Ghostty v1.3.1 recycles a
                // retired row as the new bottom row clearing only its cells.
                for i in 0..n {
                    let wrapped = self.grid[i].wrapped;
                    self.grid[i].clear(&blank);
                    self.grid[i].wrapped = wrapped;
                }
                self.grid.advance_base(n);
                // No scrollback to translate a cache against — every row's
                // on-screen identity changed, so the renderer needs a full
                // rebuild (matches the conventional path's `!recorded` case
                // below).
                for r in &mut self.grid {
                    r.dirty = true;
                }
            }
            self.track_scroll_up(top, bottom, n, recorded);
            return;
        }

        // Conventional path: partial regions (DECSTBM) stay correctness-first
        // — `canonicalize` pays the same O(rows) row-header rotate this whole
        // method used to pay unconditionally before the ring fast path above.
        if recorded {
            let old_scrollback_len = self.scrollback.len();
            let evicted = self.seal_scrolled_rows(top, n, &blank);
            // Appending the scrolled rows moves fixed live rows down in
            // storage coordinates. Apply that structural shift before
            // eviction rebases every surviving point upward.
            self.shift_tracked_points_down_from(old_scrollback_len.saturating_add(bottom + 1), n);
            self.note_scrollback_evictions(evicted);
            self.pin_viewport_for_scrollback_push(n, false);
        }
        // Below the top row with a styled (BCE) blank, Ghostty v1.3.1
        // scrolls by deleting lines at the region top, with DL's wrap rule.
        let bce_delete = top > 0 && !Self::is_default_blank(&blank);
        let old_wraps = if bce_delete {
            self.region_wraps(top, bottom)
        } else {
            Vec::new()
        };
        self.grid.canonicalize()[top..=bottom].rotate_left(n);
        if !recorded {
            // Below the top row, as in the full-height branch, a retired row
            // comes back at the bottom with its cells cleared but its
            // soft-wrap flag kept; a region from the top row (on the
            // alternate screen, which has no scrollback) gets fresh rows
            // (Ghostty v1.3.1).
            let keep = top > 0;
            for r in &mut self.grid.canonicalize()[(bottom + 1 - n)..=bottom] {
                let wrapped = keep && r.wrapped;
                r.clear(&blank);
                r.wrapped = wrapped;
            }
        }
        if bce_delete {
            self.settle_shifted_wraps(top, bottom, n, &old_wraps);
        }
        // `recorded && full_height` is impossible here (handled above), so
        // this is always the "rebuild the region" branch.
        for r in &mut self.grid.canonicalize()[top..=bottom] {
            r.dirty = true;
        }
        self.track_scroll_up(top, bottom, n, recorded);
    }

    /// The `n==1 && full_height && recorded` fast path split out of
    /// [`Self::scroll_up_region`] — see the call site for why every branch
    /// of the general body is safe to fold away for this shape. Must stay
    /// byte-for-byte equivalent to running the general body with those
    /// three conditions true.
    #[inline]
    fn scroll_up_one_full_recorded(&mut self) {
        let blank = self.blank();
        let default_blank = Self::is_default_blank(&blank);
        let replacement = match self.scrollback.take_blank_row(self.cols) {
            Some(row) if default_blank => row,
            Some(mut row) => {
                row.clear(&blank);
                row
            }
            None => Self::row_with_blank(self.cols, &blank),
        };
        let sealed = std::mem::replace(&mut self.grid[0], replacement);
        let evicted = self.scrollback.push_row_deferred(sealed);
        self.note_scrollback_evictions(evicted);
        self.pin_viewport_for_scrollback_push(1, true);
        // Ring counterpart of the old header rotate (wish#4 track B): the
        // sealed-and-replaced physical slot 0 becomes the new logical bottom
        // row by bumping the ring base — no row headers move.
        self.grid.advance_base(1);
        self.scroll_shift = self.scroll_shift.saturating_add(1);
    }

    /// [`Self::scroll_up_region`]`(1)` when the scroll leaves the grid
    /// unchanged: the region spans every column (no narrow DECSLRM), every
    /// row in it equals the top row, and the caller will write the new
    /// bottom row to equal the old one (REP's steady state, see
    /// `Screen::repeat_wrapping`). Only the seal of the top row and the
    /// per-scroll bookkeeping remain, in the order each `scroll_up_region`
    /// branch runs them; the region rows those branches mark dirty already
    /// are.
    ///
    /// `ascii_row` is the top row as one printable-ASCII span from column 0
    /// with its cell template, sealed straight from the bytes as the line
    /// batch does (`push_span_immediate`); otherwise the top row is packed
    /// inline from the grid (`push_row`), with no copy into a carcass. For a
    /// long run of identical rows both measured several times faster than
    /// the deferred worker path, and both leave the same history.
    pub(super) fn scroll_up_unchanged_region(&mut self, ascii_row: Option<(&[u8], &Cell)>) {
        let (top, bottom) = (self.region.top as usize, self.region.bottom as usize);
        debug_assert!(top < bottom && !self.has_narrow_horizontal_margins());
        let full_height = top == 0 && bottom + 1 == self.rows as usize;
        let recorded = self.records_scrollback_for_region(top, bottom);
        if recorded {
            let old_scrollback_len = self.scrollback.len();
            let evicted = match ascii_row {
                Some((text, template)) => {
                    let blank = self.blank();
                    self.scrollback
                        .push_span_immediate(text, 0, self.cols, template, &blank, true)
                }
                None => self.scrollback.push_row(&self.grid[top]),
            };
            if !full_height {
                self.shift_tracked_points_down_from(
                    old_scrollback_len.saturating_add(bottom + 1),
                    1,
                );
            }
            self.note_scrollback_evictions(evicted);
            self.pin_viewport_for_scrollback_push(1, full_height);
            if full_height {
                self.scroll_shift = self.scroll_shift.saturating_add(1);
                // `scroll_up_one_full_recorded` skips `track_scroll_up`: it
                // is a no-op for a recorded full-height scroll.
                return;
            }
        }
        self.track_scroll_up(top, bottom, 1, recorded);
    }

    /// Scroll the scroll region down by `n` rows (bottom rows discarded).
    pub fn scroll_down_region(&mut self, n: u16) {
        let (top, bottom) = (self.region.top as usize, self.region.bottom as usize);
        if bottom < top {
            return;
        }
        let len = bottom - top + 1;
        let n = (n as usize).min(len);
        if n == 0 {
            return;
        }
        if self.has_narrow_horizontal_margins() {
            self.scroll_rectangle_down(top, bottom, n);
            let columns = (self.left_margin(), self.right_margin());
            self.scroll_placements_in_region(top, bottom, n as i64, 0, Some(columns));
            return;
        }
        let blank = self.blank();
        let old_wraps = self.region_wraps(top, bottom);
        self.grid.canonicalize()[top..=bottom].rotate_right(n);
        for r in &mut self.grid.canonicalize()[top..(top + n)] {
            r.clear(&blank);
        }
        for r in &mut self.grid.canonicalize()[top..=bottom] {
            r.dirty = true;
        }
        // SD and RI insert lines at the region top, with IL's wrap rule.
        self.settle_shifted_wraps(top, bottom, n, &old_wraps);
        self.track_scroll_down(top, bottom, n);
    }

    pub(super) fn has_narrow_horizontal_margins(&self) -> bool {
        self.horizontal_margins.is_some_and(|margins| {
            margins.left != 0 || margins.right != self.cols.saturating_sub(1)
        })
    }

    fn scroll_rectangle_up(&mut self, top: usize, bottom: usize, n: usize) {
        let blank = self.blank();
        let left = self.left_margin() as usize;
        let right = self.right_margin() as usize;
        for dst in top..bottom + 1 - n {
            for x in left..=right {
                self.grid[dst].cells[x] = self.grid[dst + n].cells[x];
            }
        }
        for y in bottom + 1 - n..=bottom {
            self.grid[y].cells[left..=right].fill(blank);
        }
        for y in top..=bottom {
            let row = &mut self.grid[y];
            row.mark_occupied(right + 1);
            Self::clear_moved_wide_pad(&mut row.cells[left..=right]);
            Self::unpair_split_wide_cells(row);
            row.dirty = true;
        }
    }

    fn scroll_rectangle_down(&mut self, top: usize, bottom: usize, n: usize) {
        let blank = self.blank();
        let left = self.left_margin() as usize;
        let right = self.right_margin() as usize;
        for dst in (top + n..bottom + 1).rev() {
            for x in left..=right {
                self.grid[dst].cells[x] = self.grid[dst - n].cells[x];
            }
        }
        for y in top..top + n {
            self.grid[y].cells[left..=right].fill(blank);
        }
        for y in top..=bottom {
            let row = &mut self.grid[y];
            row.mark_occupied(right + 1);
            Self::clear_moved_wide_pad(&mut row.cells[left..=right]);
            Self::unpair_split_wide_cells(row);
            row.dirty = true;
        }
    }

    // ── horizontal / absolute motion ────────────────────────────────

    // A relative move stops at the margin in its direction of travel,
    // unless the cursor is already beyond that margin. Absolute placement
    // can put it there with DECOM off; then the screen edge is the limit.
    fn cursor_left_bound(&self) -> u16 {
        if self.cursor.x >= self.left_margin() {
            self.left_margin()
        } else {
            0
        }
    }

    fn cursor_right_bound(&self) -> u16 {
        if self.cursor.x <= self.right_margin() {
            self.right_margin()
        } else {
            self.cols.saturating_sub(1)
        }
    }

    pub fn carriage_return(&mut self) {
        self.cursor.x = self.cursor_left_bound();
        self.cursor.pending_wrap = false;
    }

    pub fn backspace(&mut self) {
        self.cursor_backward(1);
    }

    pub fn cursor_up(&mut self, n: u16) {
        self.cursor.pending_wrap = false;
        let n = n.max(1);
        // The top margin stops the cursor whenever it starts at or below it,
        // including from below the region (xterm, Ghostty); only a cursor
        // above the region can reach row 0.
        let top = if self.cursor.y >= self.region.top {
            self.region.top
        } else {
            0
        };
        self.cursor.y = self.cursor.y.saturating_sub(n).max(top);
    }

    pub fn cursor_down(&mut self, n: u16) {
        self.cursor.pending_wrap = false;
        let n = n.max(1);
        // Mirror of `cursor_up`: the bottom margin stops a cursor that starts
        // at or above it, including from above the region.
        let bottom = if self.cursor.y <= self.region.bottom {
            self.region.bottom
        } else {
            self.rows.saturating_sub(1)
        };
        self.cursor.y = self.cursor.y.saturating_add(n).min(bottom);
    }

    pub fn cursor_forward(&mut self, n: u16) {
        self.cursor.pending_wrap = false;
        let n = n.max(1);
        self.cursor.x = self
            .cursor
            .x
            .saturating_add(n)
            .min(self.cursor_right_bound());
    }

    /// `CUB` (and `BS`): left `n` columns, stopped only by the screen's
    /// first column. Ghostty v1.3.1 ignores the DECSLRM left margin here,
    /// even in origin mode (xterm stops at it); CR does honour it.
    pub fn cursor_backward(&mut self, n: u16) {
        self.cursor.pending_wrap = false;
        self.cursor.x = self.cursor.x.saturating_sub(n.max(1));
    }

    /// Absolute cursor placement (`CUP`/`HVP` with DECOM off). Ghostty's
    /// `setCursorPos` bounds the target by the *screen* unless origin mode is
    /// on — the left/right margins only constrain the origin-relative form
    /// ([`Self::cursor_position_with_origin`]) — so a TUI that draws outside
    /// a DECSLRM window lands where it asked, not snapped to the margin (N07).
    pub fn cursor_position(&mut self, row: u16, col: u16) {
        self.cursor.pending_wrap = false;
        self.cursor.y = row.saturating_sub(1).min(self.rows.saturating_sub(1));
        self.cursor.x = col.saturating_sub(1).min(self.cols.saturating_sub(1));
    }

    pub(crate) fn cursor_position_with_origin(&mut self, row: u16, col: u16, origin: bool) {
        if !origin {
            self.cursor_position(row, col);
            return;
        }
        self.cursor.pending_wrap = false;
        self.cursor.y = self
            .region
            .top
            .saturating_add(row.saturating_sub(1))
            .min(self.region.bottom);
        self.cursor.x = self
            .left_margin()
            .saturating_add(col.saturating_sub(1))
            .min(self.right_margin());
    }

    /// `CHA`/`HPA` with DECOM off: screen-bounded like [`Self::cursor_position`].
    pub fn cursor_col_abs(&mut self, col: u16) {
        self.cursor.pending_wrap = false;
        self.cursor.x = col.saturating_sub(1).min(self.cols.saturating_sub(1));
    }

    pub fn cursor_row_abs(&mut self, row: u16) {
        self.cursor.pending_wrap = false;
        self.cursor.y = row.saturating_sub(1).min(self.rows.saturating_sub(1));
    }

    /// Home is the top-left of the scrolling region under DECOM and of the
    /// screen otherwise (DECSLRM/DECSTBM/DECOM all home through here).
    pub(crate) fn home_cursor(&mut self, origin: bool) {
        self.cursor.pending_wrap = false;
        self.cursor.y = if origin { self.region.top } else { 0 };
        self.cursor.x = if origin { self.left_margin() } else { 0 };
    }

    pub(crate) fn reported_cursor_position(&self, origin: bool) -> (u16, u16) {
        let row_origin = if origin { self.region.top } else { 0 };
        let col_origin = if origin { self.left_margin() } else { 0 };
        (
            self.cursor.y.saturating_sub(row_origin) + 1,
            self.cursor.x.saturating_sub(col_origin) + 1,
        )
    }

    // HT/CHT/CBT leave the deferred-wrap latch alone (xterm, Ghostty): at
    // the right margin a tab does not move, and the next print still wraps.
    /// `HT`/`CHT`: stopped by the right margin; a cursor already beyond it
    /// does not move (Ghostty v1.3.1).
    pub fn tab(&mut self, n: u16) {
        let right = self.right_margin();
        if self.cursor.x >= right {
            return;
        }
        for _ in 0..n.max(1) {
            self.cursor.x = self.tabstops.next(self.cursor.x, self.cols).min(right);
        }
    }

    /// `CBT`: stopped by the DECSLRM left margin only in origin mode with
    /// the cursor at or right of it, else by the screen's first column
    /// (Ghostty v1.3.1).
    pub fn tab_back(&mut self, n: u16, origin: bool) {
        let left = if origin && self.cursor.x >= self.left_margin() {
            self.left_margin()
        } else {
            0
        };
        for _ in 0..n.max(1) {
            self.cursor.x = self.tabstops.prev(self.cursor.x).max(left);
        }
    }

    pub fn set_tab_stop(&mut self) {
        self.tabstops.set(self.cursor.x);
    }

    pub fn clear_tab_stop(&mut self) {
        self.tabstops.clear(self.cursor.x);
    }

    pub fn clear_all_tab_stops(&mut self) {
        self.tabstops.clear_all();
    }

    /// DECLRMM on. Margins stay unset (`None` already means the full width,
    /// which is what enabling the mode leaves in effect) until DECSLRM sets
    /// them; so does any margin a previous DECSLRM left in place.
    /// Setting DECLRMM leaves the cursor where it is (Ghostty v1.3.1).
    pub fn enable_horizontal_margins(&mut self) {}

    pub fn disable_horizontal_margins(&mut self) {
        self.horizontal_margins = None;
        self.cursor.x = self.cursor.x.min(self.cols.saturating_sub(1));
    }

    pub fn set_horizontal_margins(&mut self, left: u16, right: u16, origin: bool) {
        let last = self.cols.saturating_sub(1);
        let l = left.saturating_sub(1).min(last);
        let r = if right == 0 {
            last
        } else {
            right.saturating_sub(1).min(last)
        };
        if l < r {
            self.horizontal_margins = Some(HorizontalMargins { left: l, right: r });
            self.home_cursor(origin);
        }
    }

    pub fn save_cursor(&mut self, origin_mode: bool, charset: crate::charset::CharsetState) {
        let mut saved: crate::cursor::SavedCursor = self.cursor.into();
        saved.origin_mode = origin_mode;
        saved.charset = charset;
        self.saved_cursor = Some(saved);
    }

    /// Restore the saved cursor (DECRC, SCORC, `?1048l`, `?1049l`) and
    /// return the origin mode and character sets it was saved with. With
    /// nothing saved, both xterm and Ghostty restore the power-on state
    /// instead: home, default pen, origin mode off, ASCII character sets.
    pub fn restore_cursor(&mut self) -> (bool, crate::charset::CharsetState) {
        let saved = self
            .saved_cursor
            .unwrap_or_else(|| crate::cursor::Cursor::default().into());
        self.cursor.restore_from(saved);
        (saved.origin_mode, saved.charset)
    }

    // ── erase ────────────────────────────────────────────────────────

    pub fn erase_display(&mut self, mode: EraseDisplay) {
        // Erasing rewrites cells under the selection; drop a selection
        // touching the live area rather than letting a later copy pick up
        // whatever is written there next. (ED 3 handles its own shift below.)
        if mode != EraseDisplay::Scrollback
            && let Some(selection) = self.selection
        {
            let (_, end) = selection.normalized();
            if end.y >= self.scrollback.len() {
                self.selection = None;
            }
        }
        // Erasing in the display clears the deferred-wrap latch, so the
        // next character overwrites the last column instead of wrapping
        // (xterm and Ghostty agree). ED 3 leaves the screen alone.
        if mode != EraseDisplay::Scrollback {
            self.cursor.pending_wrap = false;
        }
        let blank = self.blank();
        let (x, y) = (self.cursor.x as usize, self.cursor.y as usize);
        match mode {
            EraseDisplay::Below => {
                let cols = self.grid[y].cells.len();
                self.grid[y].fill_range(x..cols, &blank);
                Self::heal_erase_edges(&mut self.grid[y], x..cols, &blank);
                // Like EL 0, erasing to the end of the cursor row ends its
                // soft wrap (Ghostty v1.3.1); ED 1 keeps the cursor row's.
                self.grid[y].wrapped = false;
                self.grid[y].dirty = true;
                for r in &mut self.grid.canonicalize()[y + 1..] {
                    r.clear(&blank);
                }
            }
            EraseDisplay::Above => {
                for r in &mut self.grid.canonicalize()[..y] {
                    r.clear(&blank);
                }
                self.grid[y].fill_range(0..x + 1, &blank);
                Self::heal_erase_edges(&mut self.grid[y], 0..x + 1, &blank);
                self.grid[y].dirty = true;
            }
            EraseDisplay::Complete => {
                for r in &mut self.grid {
                    r.clear(&blank);
                }
                // Ghostty parity: ED 2 removes placements intersecting the screen.
                let last = self.rows as usize - 1;
                self.remove_placements_intersecting_grid_rows(0, last);
            }
            EraseDisplay::ScrollComplete => self.scroll_clear(),
            EraseDisplay::Scrollback => {
                let old_len = self.collapse_scrollback();
                // Same collapse for the selection: a live-area selection
                // shifts with its rows, one touching cleared history is gone.
                self.selection = self
                    .selection
                    .and_then(|selection| selection.shift_rows_up(old_len));
            }
        }
    }

    /// `ED 22`: scroll the screen up by the rows that hold content — every
    /// row down to the last one with a non-blank cell (a background colour
    /// counts) — ignoring the scroll region and margins, the way new output
    /// would push them into the scrollback (the alternate screen has none,
    /// so they are dropped). The rows come in default-blank, not in the
    /// pen's background. The cursor moves with its row; when that row left
    /// the screen it goes to the top left (Ghostty v1.3.1).
    fn scroll_clear(&mut self) {
        let Some(last) = (0..self.rows as usize).rev().find(|&y| {
            self.grid[y]
                .cells
                .iter()
                .any(|cell| !cell.is_blank() || cell.bg != noa_core::Color::Default)
        }) else {
            return;
        };
        let n = last + 1;
        let (region, margins, bg) = (self.region, self.horizontal_margins, self.cursor.bg);
        self.region = ScrollRegion {
            top: 0,
            bottom: self.rows - 1,
        };
        self.horizontal_margins = None;
        self.cursor.bg = noa_core::Color::Default;
        self.scroll_up_region(n as u16);
        self.region = region;
        self.horizontal_margins = margins;
        self.cursor.bg = bg;
        match (self.cursor.y as usize).checked_sub(n) {
            Some(y) => self.cursor.y = y as u16,
            None => {
                self.cursor.x = 0;
                self.cursor.y = 0;
            }
        }
    }

    pub fn erase_line(&mut self, mode: EraseLine) {
        // Like ED, every EL clears the deferred-wrap latch.
        self.cursor.pending_wrap = false;
        let blank = self.blank();
        let (x, y) = (self.cursor.x as usize, self.cursor.y as usize);
        let row = &mut self.grid[y];
        let cols = row.cells.len();
        let range = match mode {
            EraseLine::Right => x..cols,
            EraseLine::Left => 0..x + 1,
            EraseLine::Complete => 0..cols,
        };
        row.fill_range(range.clone(), &blank);
        Self::heal_erase_edges(row, range, &blank);
        // Erasing to the end of the row ends its soft wrap; EL 1 and EL 2
        // keep it (Ghostty v1.3.1).
        if mode == EraseLine::Right {
            row.wrapped = false;
        }
        row.dirty = true;
    }

    /// `DECALN` — reset the scroll region and left/right margins, fill
    /// every cell of the active screen with `'E'`, and home the cursor.
    /// Modes are untouched. The pen loses its attribute flags and its
    /// underline colour but keeps its foreground and background, and the
    /// `E` cells take those two colours: Ghostty v1.3.1 does this (xterm
    /// fills with default colours).
    pub fn screen_alignment_test(&mut self) {
        self.cursor.attrs = CellAttrs::empty();
        self.cursor.underline_color = None;
        self.region = ScrollRegion {
            top: 0,
            bottom: self.rows.saturating_sub(1),
        };
        self.horizontal_margins = None;
        let template = Cell {
            ch: 'E',
            fg: self.cursor.fg,
            bg: self.cursor.bg,
            ..Cell::default()
        };
        for row in &mut self.grid {
            row.clear(&template);
        }
        self.cursor_position(1, 1);
    }

    // ── edit ─────────────────────────────────────────────────────────

    pub fn insert_blank_chars(&mut self, n: u16) {
        self.cursor.pending_wrap = false;
        let blank = self.blank();
        let x = self.cursor.x as usize;
        let y = self.cursor.y as usize;
        let right = self.right_margin() as usize;
        if x < self.left_margin() as usize || x > right {
            return;
        }
        let len = right + 1 - x;
        let n = (n.max(1) as usize).min(len);
        let row = &mut self.grid[y];
        // The rotate shifts occupied content right by `n`; the fill may
        // write a styled (BCE) blank into `x..x + n`.
        let shifted_occ = row.occupied().saturating_add(n).min(right + 1);
        row.cells[x..=right].rotate_right(n);
        for c in &mut row.cells[x..x + n] {
            c.set_from(&blank);
        }
        row.mark_occupied(shifted_occ);
        if !Self::is_default_blank(&blank) {
            row.mark_occupied(x + n);
        }
        Self::sanitize_wide_row(row, &blank);
        row.dirty = true;
    }

    pub fn delete_chars(&mut self, n: u16) {
        self.cursor.pending_wrap = false;
        let blank = self.blank();
        let x = self.cursor.x as usize;
        let y = self.cursor.y as usize;
        let right = self.right_margin() as usize;
        if x < self.left_margin() as usize || x > right {
            return;
        }
        self.reset_wide_pads_for_erase(x, &blank);
        let len = right + 1 - x;
        let n = (n.max(1) as usize).min(len);
        let row = &mut self.grid[y];
        row.cells[x..=right].rotate_left(n);
        for c in &mut row.cells[right + 1 - n..=right] {
            c.set_from(&blank);
        }
        // A wide-wrap filler DCH moves off the last column becomes a plain
        // erased cell (Ghostty v1.3.1 resets the spacer head it shifts).
        for cell in &mut row.cells[x..=right] {
            if cell.attrs.contains(CellAttrs::WIDE_PAD) {
                cell.set_from(&blank);
            }
        }
        // The left shift only moves content toward lower indices (the cells
        // it wraps to the end are overwritten by the fill), so the existing
        // watermark stays a valid bound — unless the fill is a styled (BCE)
        // blank, which reaches the row end.
        if !Self::is_default_blank(&blank) {
            row.mark_all();
        }
        Self::sanitize_wide_row(row, &blank);
        // DCH ends the row's soft wrap (Ghostty v1.3.1); ICH keeps it.
        row.wrapped = false;
        row.dirty = true;
    }

    /// ECH and DCH reset wide-wrap fillers the way Ghostty v1.3.1 resets
    /// its spacer heads: the one at the end of the cursor row, if the row is
    /// still soft-wrapped (they end the wrap), becomes a plain erased cell,
    /// and when they reach the
    /// wide character that wrapped to the start of the row (columns 0-1),
    /// the filler it left in the row above becomes a blank (that row stays
    /// wrapped). Printing over it, EL, ICH and ED leave the fillers alone.
    fn reset_wide_pads_for_erase(&mut self, x: usize, blank: &Cell) {
        let y = self.cursor.y as usize;
        let row = &mut self.grid[y];
        let wrapped = row.wrapped;
        if wrapped
            && let Some(last) = row.cells.last_mut()
            && last.attrs.contains(CellAttrs::WIDE_PAD)
        {
            last.set_from(blank);
            row.mark_all();
            row.dirty = true;
        }
        if x > 1
            || y == 0
            || !self.grid[y]
                .cells
                .first()
                .is_some_and(|cell| cell.attrs.contains(CellAttrs::WIDE))
        {
            return;
        }
        let above = &mut self.grid[y - 1];
        if let Some(last) = above.cells.last_mut()
            && last.attrs.contains(CellAttrs::WIDE_PAD)
        {
            last.set_from(blank);
            last.attrs.insert(CellAttrs::WIDE_PAD);
            above.mark_all();
            above.dirty = true;
        }
    }

    pub fn erase_chars(&mut self, n: u16) {
        self.cursor.pending_wrap = false;
        let blank = self.blank();
        let x = self.cursor.x as usize;
        self.reset_wide_pads_for_erase(x, &blank);
        let y = self.cursor.y as usize;
        let len = self.cols as usize - x;
        let n = (n.max(1) as usize).min(len);
        let row = &mut self.grid[y];
        row.fill_range(x..x + n, &blank);
        Self::heal_erase_edges(row, x..x + n, &blank);
        // ECH ends the row's soft wrap wherever it erases (Ghostty v1.3.1).
        row.wrapped = false;
        row.dirty = true;
    }

    pub fn insert_lines(&mut self, n: u16) {
        // Outside the scroll region IL/DL do nothing at all, not even clear
        // the deferred-wrap latch (xterm and Ghostty agree).
        if self.cursor.y < self.region.top
            || self.cursor.y > self.region.bottom
            || self.cursor.x < self.left_margin()
            || self.cursor.x > self.right_margin()
        {
            return;
        }
        self.cursor.pending_wrap = false;
        // IL/DL that act return the cursor to the left margin (VT510; xterm,
        // Ghostty).
        self.cursor.x = self.left_margin();
        let start = self.cursor.y as usize;
        let bottom = self.region.bottom as usize;
        let len = bottom - start + 1;
        let n = (n.max(1) as usize).min(len);
        if self.has_narrow_horizontal_margins() {
            self.scroll_rectangle_down(start, bottom, n);
            return;
        }
        let blank = self.blank();
        let old_wraps = self.region_wraps(start, bottom);
        self.grid.canonicalize()[start..=bottom].rotate_right(n);
        for r in &mut self.grid.canonicalize()[start..start + n] {
            r.clear(&blank);
        }
        for r in &mut self.grid.canonicalize()[start..=bottom] {
            r.dirty = true;
        }
        self.settle_shifted_wraps(start, bottom, n, &old_wraps);
        // Placements stay put: Kitty (and Ghostty 1.4.0) scroll images only
        // for IND/RI/SU/SD, not IL/DL.
    }

    pub fn delete_lines(&mut self, n: u16) {
        // Outside the scroll region IL/DL do nothing at all, not even clear
        // the deferred-wrap latch (xterm and Ghostty agree).
        if self.cursor.y < self.region.top
            || self.cursor.y > self.region.bottom
            || self.cursor.x < self.left_margin()
            || self.cursor.x > self.right_margin()
        {
            return;
        }
        self.cursor.pending_wrap = false;
        // IL/DL that act return the cursor to the left margin (VT510; xterm,
        // Ghostty).
        self.cursor.x = self.left_margin();
        let start = self.cursor.y as usize;
        let bottom = self.region.bottom as usize;
        let len = bottom - start + 1;
        let n = (n.max(1) as usize).min(len);
        if self.has_narrow_horizontal_margins() {
            self.scroll_rectangle_up(start, bottom, n);
            return;
        }
        let blank = self.blank();
        let old_wraps = self.region_wraps(start, bottom);
        self.grid.canonicalize()[start..=bottom].rotate_left(n);
        for r in &mut self.grid.canonicalize()[bottom + 1 - n..=bottom] {
            r.clear(&blank);
        }
        for r in &mut self.grid.canonicalize()[start..=bottom] {
            r.dirty = true;
        }
        self.settle_shifted_wraps(start, bottom, n, &old_wraps);
        // Placements stay put: Kitty (and Ghostty 1.4.0) scroll images only
        // for IND/RI/SU/SD, not IL/DL.
    }

    pub fn repeat_preceding_char(
        &mut self,
        n: u16,
        autowrap: bool,
        grapheme_clustering: bool,
        insert_mode: bool,
    ) {
        if let Some(c) = self.last_printed {
            self.repeat_char(
                c,
                usize::from(n.max(1)),
                autowrap,
                grapheme_clustering,
                insert_mode,
            );
        }
    }

    /// The reference `REP`: one full print per repetition. The differential
    /// tests pin [`Self::repeat_preceding_char`] to it.
    #[cfg(test)]
    pub(crate) fn repeat_preceding_char_per_scalar(
        &mut self,
        n: u16,
        autowrap: bool,
        grapheme_clustering: bool,
        insert_mode: bool,
    ) {
        if let Some(c) = self.last_printed {
            for _ in 0..n.max(1) {
                if insert_mode {
                    self.print_with_insert(c, autowrap, grapheme_clustering);
                } else {
                    self.print(c, autowrap, grapheme_clustering);
                }
            }
        }
    }
}

/// Cut `top` rows off the top and `bottom` off the bottom of placement `p`,
/// as Ghostty 1.4.0's `clipTop` / `clipBottom` for an image drawn at its own
/// size: it loses whole cells of source pixels. The cell offset stays.
/// `false` when no source pixels would remain (or `p` has no source
/// rectangle), so the caller deletes it.
///
/// Deliberate divergence for a scaled image (`c=` and/or `r=`): Ghostty crops
/// one with `r=` by an integer share of its source per row and treats one with
/// `c=` alone as unscaled, so a strongly scaled image loses too little source
/// and shrinks (or keeps) its drawn size wrongly. Here the drawn rows cut are
/// converted back to source pixels by the image's scale, kept fractional in
/// [`KittyPlacement::src_trim_y`], so the rest of the image keeps its scale.
fn clip_placement_rows(p: &mut KittyPlacement, top: i64, bottom: i64) -> bool {
    let top_px = u64::from(p.cell_px[1]) * top as u64;
    clip_placement(p, top, top_px, bottom)
}

fn cut_placement_top(p: &mut KittyPlacement, rows: i64) -> bool {
    let cell_h = u64::from(p.cell_px[1]);
    let offset_y = u64::from(p.cell_y_off).min(cell_h.saturating_sub(1));
    let is_drawn = clip_placement(p, rows, cell_h * rows as u64 - offset_y, 0);
    p.cell_y_off = 0;
    is_drawn
}

fn clip_placement(p: &mut KittyPlacement, top: i64, top_px: u64, bottom: i64) -> bool {
    let Some([x, mut y, w, mut h]) = p.src else {
        return false;
    };
    let [cell_w, cell_h] = p.cell_px.map(u64::from);
    // The offset in effect: clamped into the current cell, which may have
    // shrunk since the placement was made (Ghostty's `cellOffset`).
    let offset_y = u64::from(p.cell_y_off).min(cell_h.saturating_sub(1));
    if p.req_cols > 0 || p.req_rows > 0 {
        let [mut trim_top, mut trim_bottom] = p.src_trim_y.map(f64::from);
        // Source pixels per drawn pixel: the drawn height of an `r=` image
        // fills its rows less the offset; one sized by `c=` alone follows its
        // drawn width.
        let source_per_drawn = if p.req_rows > 0 {
            let drawn_h = (u64::from(p.req_rows) * cell_h).saturating_sub(offset_y);
            (f64::from(h) - trim_top - trim_bottom) / drawn_h.max(1) as f64
        } else {
            let offset_x = u64::from(p.cell_x_off).min(cell_w.saturating_sub(1));
            let drawn_w = (u64::from(p.req_cols) * cell_w).saturating_sub(offset_x);
            f64::from(w) / drawn_w.max(1) as f64
        };
        if top > 0 {
            trim_top += top_px as f64 * source_per_drawn;
            if f64::from(h) - trim_top - trim_bottom <= 0.0 {
                return false;
            }
            p.rows -= top as u16;
            p.req_rows = p.req_rows.saturating_sub(top as u32);
        }
        if bottom > 0 {
            // The rows left show this many drawn pixels, less the offset into
            // the first cell.
            let visible = cell_h * u64::from(p.rows - bottom as u16);
            if visible <= offset_y {
                return false;
            }
            let shown = (visible - offset_y) as f64 * source_per_drawn;
            trim_bottom = trim_bottom.max(f64::from(h) - trim_top - shown);
            p.rows -= bottom as u16;
            p.req_rows = p.req_rows.saturating_sub(bottom as u32);
        }
        p.src_trim_y = [trim_top as f32, trim_bottom as f32];
        return true;
    }
    if top > 0 {
        if top_px >= u64::from(h) {
            return false;
        }
        // `kitty_place` intersected the source with the image, so this stays
        // within the image's (bounded) height.
        y += top_px as u32;
        h -= top_px as u32;
        p.rows -= top as u16;
    }
    if bottom > 0 {
        // The rows left show this many source pixels, less the offset into
        // the first cell.
        let visible = cell_h * u64::from(p.rows - bottom as u16);
        if visible <= offset_y {
            return false;
        }
        h = u64::from(h).min(visible - offset_y) as u32;
        p.rows -= bottom as u16;
    }
    p.src = Some([x, y, w, h]);
    true
}
