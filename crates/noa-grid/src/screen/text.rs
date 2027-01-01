//! `Screen` methods for scrollback queries, viewport scrolling,
//! selection, search, and visible-row extraction.

use super::*;

impl Screen {
    pub fn scrollback_len(&self) -> usize {
        self.scrollback.len()
    }

    pub(crate) fn scrollback_limit_bytes(&self) -> usize {
        self.scrollback.limit_bytes()
    }

    pub(crate) fn scrollback_limit_lines(&self) -> usize {
        self.scrollback.limit_lines()
    }

    /// Prepend a plain-text snapshot as older scrollback while preserving the
    /// current live grid. This is a cold path used by remote attach backfill;
    /// the text is rewrapped to the current width and stored with default
    /// styling because `noa.getText` intentionally carries no cell styles.
    ///
    /// `trailing_wrapped` marks whether `text`'s last row is a soft-wrap
    /// continuation of whatever content immediately follows it (the caller's
    /// merge boundary), as opposed to a hard line break. When true, the last
    /// inserted row's `wrapped` flag is set so it stays one logical line with
    /// what was already the oldest row before this prepend, instead of the
    /// two rows being split apart for copy/search/reflow.
    pub(crate) fn prepend_plain_text_history(
        &mut self,
        text: &str,
        trailing_wrapped: bool,
    ) -> usize {
        if text.is_empty() || !self.scrollback_enabled || self.cols == 0 {
            return 0;
        }
        let mut rows = Self::plain_text_rows(text, self.cols);
        if trailing_wrapped && let Some(last) = rows.last_mut() {
            last.wrapped = true;
        }
        let inserted = rows.len();
        if inserted == 0 {
            return 0;
        }

        let evicted = self.scrollback.prepend_rows(&rows);
        self.start_new_history_space();
        self.rows_evicted = self.rows_evicted.saturating_add(evicted);
        for placement in &mut self.kitty_placements {
            placement.anchor_abs_row = placement.anchor_abs_row.saturating_add(inserted);
        }
        self.selection = None;
        self.search.clear();
        self.scroll_shift = 0;
        self.clamp_viewport();
        inserted
    }

    /// Insert already-built `rows` as the oldest history, ahead of everything
    /// currently retained. The styled counterpart of
    /// [`Self::prepend_plain_text_history`]: restored scrollback
    /// (`scrollback-persist`) carries real colors, attributes, hyperlinks and
    /// combining tails, so it cannot go through the plain-text path, which
    /// re-derives every cell at the default pen.
    ///
    /// Rows are rewrapped to this screen's width first, so a snapshot taken in
    /// a narrower window does not restore with its old soft-wraps frozen in.
    pub(crate) fn prepend_row_history(&mut self, rows: Vec<Row>) -> Option<AddedHistory> {
        if rows.is_empty() || !self.scrollback_enabled || self.cols == 0 {
            return None;
        }
        let rows = crate::snapshot::rewrap(rows, self.cols);

        let old_live_top = self.live_area_abs_top();
        let evicted = self.scrollback.prepend_rows(&rows);
        self.rows_evicted = self.rows_evicted.saturating_add(evicted);
        let row_number_shift = self.live_area_abs_top() - old_live_top;
        if row_number_shift == 0 {
            return None;
        }
        self.start_new_history_space();
        for placement in &mut self.kitty_placements {
            placement.anchor_abs_row += row_number_shift;
        }
        self.selection = None;
        self.search.clear();
        self.scroll_shift = 0;
        self.clamp_viewport();
        Some(AddedHistory {
            rows_retained: rows.len().saturating_sub(evicted),
            row_number_shift,
        })
    }

    /// Drop the oldest `count` scrollback rows, keeping everything after them.
    ///
    /// Used to discard a restored record without touching the live session
    /// that has accumulated since (`erase_display(Scrollback)` would take
    /// both). Scrollback pages are immutable once packed and evict whole, so
    /// this rebuilds the survivors rather than cutting into a page — an O(n)
    /// walk of retained history, which is fine for a rare user-initiated
    /// command and keeps the bulk-output path untouched.
    ///
    /// Session-absolute row numbers of the survivors are preserved, so
    /// anything anchored to them (kitty placements, shell marks) stays put.
    /// Returns the number of rows actually dropped.
    pub(crate) fn discard_history_prefix(&mut self, count: usize) -> usize {
        let dropped = count.min(self.scrollback.len());
        if dropped == 0 {
            return 0;
        }
        let survivors: Vec<Row> = (dropped..self.scrollback.len())
            .filter_map(|y| self.scrollback.row(y))
            .collect();
        self.scrollback.clear();
        let evicted = self.scrollback.prepend_rows(&survivors);
        self.rows_evicted = self.rows_evicted.saturating_add(dropped + evicted);
        self.selection = None;
        self.search.clear();
        self.scroll_shift = 0;
        self.clamp_viewport();
        dropped
    }

    pub(crate) fn history_rows_before(&self, end: usize, max_bytes: usize) -> Vec<Row> {
        let end = end.min(self.live_area_abs_top());
        let mut rows = Vec::new();
        let mut spent = 0;
        for y in (0..end.saturating_sub(self.rows_evicted)).rev() {
            let Some(row) = self.scrollback.row(y) else {
                break;
            };
            spent += crate::snapshot::encoded_row_size(&row);
            if spent > max_bytes && !rows.is_empty() {
                break;
            }
            rows.push(row);
        }
        rows.reverse();
        rows
    }

    pub(crate) fn replace_history_before(
        &mut self,
        end: usize,
        rows: Vec<Row>,
    ) -> Option<AddedHistory> {
        let replaced = end.checked_sub(self.rows_evicted)?;
        let inserted = rows.len();
        if replaced == 0 && inserted == 0 {
            return None;
        }

        let moved_selection = |selection: Selection| {
            let (first, last) = selection.normalized();
            let moved = |y: usize| (y + inserted).checked_sub(replaced);
            let selected_in = |y: usize, row: &Row| {
                let mut text = String::new();
                let mut wrapped = false;
                append_selection_row(first, last, y, row, &mut wrapped, &mut text);
                let starts_inside_a_glyph = y == first.y
                    && row
                        .cells
                        .get(usize::from(first.x))
                        .is_some_and(|cell| cell.attrs.contains(CellAttrs::WIDE_SPACER));
                (text, wrapped && y < last.y, starts_inside_a_glyph)
            };
            (first.y..replaced.min(last.y + 1))
                .all(|y| {
                    moved(y).is_some_and(|moved| {
                        self.scrollback
                            .row(y)
                            .is_some_and(|old| selected_in(y, &old) == selected_in(y, &rows[moved]))
                    })
                })
                .then_some(())?;
            Some(Selection::new(
                SelectionPoint::new(selection.anchor.x, moved(selection.anchor.y)?),
                SelectionPoint::new(selection.focus.x, moved(selection.focus.y)?),
            ))
        };
        let selection = self.selection.and_then(moved_selection);
        let copy_mode_range = self.copy_mode_cursor.and_then(|cursor| {
            let anchor = self.copy_mode_anchor.unwrap_or(cursor);
            moved_selection(Selection::new(anchor, cursor))
        });
        let search_anchor = self.search_anchor();

        let history_len = self.scrollback.len();
        let mut history = rows;
        self.scrollback
            .for_each_row(replaced..history_len, |_, row| history.push(row.clone()));
        self.scrollback.clear();
        self.scrollback.prepend_rows(&history);
        let evicted = history.len() - self.scrollback.len();

        self.cut_placements_before(end);
        self.start_new_history_space();
        let numbers_in_use = history_len + self.grid.len();
        let row_number_shift = numbers_in_use + inserted - replaced;
        self.rows_evicted += numbers_in_use;
        for placement in &mut self.kitty_placements {
            placement.anchor_abs_row += row_number_shift;
        }
        self.prune_evicted_placements();
        self.selection = selection;
        if let Some(range) = copy_mode_range {
            self.copy_mode_cursor = Some(range.focus);
            self.copy_mode_anchor = self.copy_mode_anchor.and(Some(range.anchor));
        } else {
            self.invalidate_coordinate_space();
        }
        self.scroll_shift = 0;
        self.note_scrollback_evictions(evicted);

        if !self.search.query().is_empty() {
            let moved = |point: SelectionPoint| {
                let y = (point.y + inserted).saturating_sub(replaced + evicted);
                SelectionPoint::new(point.x, y)
            };
            let anchor = match search_anchor {
                SearchAnchor::Backward(point) => SearchAnchor::Backward(moved(point)),
                SearchAnchor::Forward(point) => SearchAnchor::Forward(moved(point)),
            };
            let query = self.search.query().to_owned();
            let matches = self.compute_search_matches(&query);
            self.search.set_query(query, matches, anchor);
        }

        Some(AddedHistory {
            rows_retained: inserted.saturating_sub(evicted),
            row_number_shift,
        })
    }

    fn plain_text_rows(text: &str, cols: u16) -> Vec<Row> {
        let mut staging = Screen::with_scrollback(cols, 1, true);
        staging.set_scrollback_limit_bytes(usize::MAX);
        for character in text.chars() {
            match character {
                '\n' => {
                    staging.carriage_return();
                    staging.index();
                }
                '\r' => staging.carriage_return(),
                character if !character.is_control() => staging.print(character, true, true),
                _ => {}
            }
        }

        let history_len = staging.scrollback_len();
        let mut rows = Vec::with_capacity(history_len + usize::from(!text.ends_with('\n')));
        staging.for_each_scrollback_row(0..history_len, |_, row| rows.push(row.clone()));
        if !text.ends_with('\n') {
            rows.push(staging.grid[0].clone());
        }
        rows
    }

    pub fn viewport_offset(&self) -> usize {
        self.viewport_offset
    }

    pub fn set_viewport_locked(&mut self, locked: bool) {
        self.viewport_locked = locked;
    }

    pub fn viewport_locked(&self) -> bool {
        self.viewport_locked
    }

    /// Set the scrollback byte limit at runtime (`0` disables scrollback and
    /// drops all history), evicting immediately. No-op on the alternate screen,
    /// which keeps no history. Evicted rows advance `rows_evicted` and shift the
    /// selection up so session-absolute coordinates stay valid.
    pub fn set_scrollback_limit_bytes(&mut self, bytes: usize) {
        if !self.scrollback_enabled {
            return;
        }
        let evicted = self.scrollback.set_limit_bytes(bytes);
        self.after_scrollback_limit_change(evicted);
    }

    /// Set the scrollback row limit (`scrollback-limit-lines`; `usize::MAX`
    /// for none), like [`Self::set_scrollback_limit_bytes`]. The first of the
    /// two limits reached evicts.
    pub fn set_scrollback_limit_lines(&mut self, lines: usize) {
        if !self.scrollback_enabled {
            return;
        }
        let evicted = self.scrollback.set_limit_lines(lines);
        self.after_scrollback_limit_change(evicted);
    }

    fn after_scrollback_limit_change(&mut self, evicted: usize) {
        if evicted > 0 {
            self.rows_evicted += evicted;
            self.selection = self
                .selection
                .and_then(|selection| selection.shift_rows_up(evicted));
            self.shift_copy_mode_points_up(evicted);
            self.prune_evicted_placements();
        }
        self.clamp_viewport();
    }

    pub(super) fn has_selectable_text(&self) -> bool {
        self.scrollback_has_text()
            || self
                .grid
                .iter()
                .any(|row| row.cells.iter().any(|cell| !cell.is_blank()))
    }

    pub(super) fn scrollback_has_text(&self) -> bool {
        self.scrollback.has_text()
    }

    pub fn scroll_viewport_up(&mut self, rows: usize) {
        self.viewport_offset = self
            .viewport_offset
            .saturating_add(rows)
            .min(self.max_viewport_offset());
    }

    pub fn scroll_viewport_down(&mut self, rows: usize) {
        self.viewport_offset = self.viewport_offset.saturating_sub(rows);
    }

    pub fn scroll_viewport_to_top(&mut self) {
        self.viewport_offset = self.max_viewport_offset();
    }

    pub fn scroll_viewport_to_bottom(&mut self) {
        self.viewport_offset = 0;
    }

    /// Rows evicted from the front of the scrollback over this screen's whole
    /// lifetime (see the field docs).
    pub fn rows_evicted(&self) -> usize {
        self.rows_evicted
    }

    /// Number of currently retained addressable rows (scrollback plus the
    /// live grid).
    pub fn total_rows(&self) -> usize {
        self.scrollback.len() + self.grid.len()
    }

    /// A row by its index in the currently retained `scrollback + grid`
    /// storage (`0` = oldest retained row).
    pub fn absolute_row(&self, y: usize) -> Option<Row> {
        self.storage_row(y).map(std::borrow::Cow::into_owned)
    }

    /// A row in session-absolute space. Coordinates below
    /// [`Self::rows_evicted`] refer to discarded content and stay invalid.
    pub(crate) fn session_absolute_row(&self, y: usize) -> Option<Row> {
        let retained_y = y.checked_sub(self.rows_evicted)?;
        self.storage_row(retained_y)
            .map(std::borrow::Cow::into_owned)
    }

    /// Scroll so the history row at `index` (into the current
    /// `scrollback + grid`, `0` = oldest retained row) becomes the top visible
    /// row, clamped to the scrollable range. Used by prompt-jump.
    pub fn scroll_viewport_to_history_index(&mut self, index: usize) {
        let rows = self.rows as usize;
        let total = self.scrollback.len() + self.grid.len();
        let live_start = total.saturating_sub(rows);
        self.viewport_offset = live_start
            .saturating_sub(index)
            .min(self.max_viewport_offset());
    }

    pub fn set_selection(&mut self, anchor: SelectionPoint, focus: SelectionPoint) {
        self.selection = Some(Selection::new(anchor, focus));
    }

    pub fn set_viewport_selection(&mut self, anchor: Point, focus: Point) {
        let row_base = self.visible_row_base();
        let anchor = self.clamped_viewport_point(anchor);
        let focus = self.clamped_viewport_point(focus);

        self.selection = Some(Selection::from_viewport_points(row_base, anchor, focus));
    }

    /// Convert a viewport cell to its storage coordinate at this instant.
    /// Lets a caller pin a drag anchor to content, so scrolling output can't
    /// re-anchor an in-progress selection.
    pub fn viewport_point_to_selection_point(&self, point: Point) -> SelectionPoint {
        let point = self.clamped_viewport_point(point);
        SelectionPoint::new(point.x, self.visible_row_base() + point.y as usize)
    }

    pub fn select_word_at_viewport_point(&mut self, point: Point) {
        self.select_word_at_viewport_point_with(point, &crate::WordBoundaries::default());
    }

    /// [`Self::select_word_at_viewport_point`] with words ending at
    /// `boundaries` (`selection-word-chars`).
    pub fn select_word_at_viewport_point_with(
        &mut self,
        point: Point,
        boundaries: &crate::WordBoundaries,
    ) {
        let point = self.clamped_viewport_point(point);
        let storage_y = self.visible_row_base() + point.y as usize;
        let Some(row) = self.storage_row(storage_y) else {
            self.selection = None;
            return;
        };
        let row: &Row = &row;
        if row.cells.is_empty() {
            self.selection = None;
            return;
        }

        let x = Self::word_cell_x(row, (point.x as usize).min(row.cells.len() - 1));
        let (start, end) = if Self::is_word_cell(&row.cells[x], boundaries) {
            Self::word_bounds(row, x, boundaries)
        } else {
            (x, x)
        };

        self.selection = Some(Selection::new(
            SelectionPoint::new(start as u16, storage_y),
            SelectionPoint::new(end as u16, storage_y),
        ));
    }

    /// Read-only word lookup at `point`, for the Quick Look force-click
    /// feature (REQ-QLK-2): reuses [`Self::word_bounds`], the same boundary
    /// logic as [`Self::select_word_at_viewport_point`], but never touches
    /// `self.selection` — not even temporarily. Returns the word text and its
    /// start point (viewport coords), or `None` over blank/boundary cells.
    pub fn word_at_viewport_point(&self, point: Point) -> Option<(String, Point)> {
        self.word_at_viewport_point_with(point, &crate::WordBoundaries::default())
    }

    /// [`Self::word_at_viewport_point`] with words ending at `boundaries`.
    pub fn word_at_viewport_point_with(
        &self,
        point: Point,
        boundaries: &crate::WordBoundaries,
    ) -> Option<(String, Point)> {
        let point = self.clamped_viewport_point(point);
        let storage_y = self.visible_row_base() + point.y as usize;
        let row = self.storage_row(storage_y)?;
        let row: &Row = &row;
        if row.cells.is_empty() {
            return None;
        }

        let x = Self::word_cell_x(row, (point.x as usize).min(row.cells.len() - 1));
        if !Self::is_word_cell(&row.cells[x], boundaries) {
            return None;
        }
        let (start, end) = Self::word_bounds(row, x, boundaries);

        let mut text = String::new();
        Self::push_selected_row_text(row, start, end, &mut text);
        if text.is_empty() {
            return None;
        }

        Some((
            text,
            Point {
                x: start as u16,
                y: point.y,
            },
        ))
    }

    /// Select the whole logical line at `point`: the soft-wrap chain the row
    /// belongs to, not just the single visual row (Ghostty's triple-click).
    pub fn select_line_at_viewport_point(&mut self, point: Point) {
        let point = self.clamped_viewport_point(point);
        let storage_y = self.visible_row_base() + point.y as usize;
        let (first, last) = self.logical_line_bounds(storage_y);

        self.selection = Some(Selection::new(
            SelectionPoint::new(0, first),
            SelectionPoint::new(self.cols.saturating_sub(1), last),
        ));
    }

    /// The `[first, last]` storage-row span of the logical line containing
    /// `storage_y`, following `Row::wrapped` continuation flags both ways.
    pub(crate) fn logical_line_bounds(&self, storage_y: usize) -> (usize, usize) {
        let mut first = storage_y;
        while first > 0 {
            let Some(prev) = self.storage_row(first - 1) else {
                break;
            };
            if !prev.wrapped {
                break;
            }
            first -= 1;
        }

        let total = self.scrollback.len() + self.grid.len();
        let mut last = storage_y;
        while last + 1 < total {
            let Some(row) = self.storage_row(last) else {
                break;
            };
            if !row.wrapped {
                break;
            }
            last += 1;
        }

        (first, last)
    }

    pub fn clear_selection(&mut self) {
        self.selection = None;
    }

    pub fn set_search_query(&mut self, query: impl Into<String>) {
        let query = query.into();
        let matches = self.compute_search_matches(&query);
        let anchor = self.search_anchor();
        self.install_search_matches(query, matches, anchor);
    }

    fn search_anchor(&self) -> SearchAnchor {
        // A fresh query anchors backward at the viewport bottom (activating
        // the bottom-most visible match rather than the oldest scrollback
        // row); an incremental edit anchors forward at the previous active
        // match so extending the query doesn't yank the viewport away.
        match self.search.active_match() {
            Some(active) => SearchAnchor::Forward(active.start),
            None => SearchAnchor::Backward(SelectionPoint::new(
                self.cols.saturating_sub(1),
                self.visible_row_base() + (self.rows as usize).saturating_sub(1),
            )),
        }
    }

    fn install_search_matches(
        &mut self,
        query: String,
        matches: Vec<SearchMatch>,
        anchor: SearchAnchor,
    ) {
        self.search.set_query(query, matches, anchor);
        if let Some(active) = self.search.active_match() {
            self.reveal_search_match(active);
        }
    }

    pub fn search_snapshot(&self) -> crate::search::SearchSnapshot {
        crate::search::SearchSnapshot {
            history: self.scrollback.search_snapshot(),
            live: self.grid.iter().cloned().collect(),
            history_len: self.scrollback_len(),
            rows_evicted: self.rows_evicted,
            coordinate_generation: self.coordinate_generation,
            cols: self.cols,
            anchor: self.search_anchor(),
        }
    }

    /// Do not attach stale coordinates to rows that changed during the scan.
    pub fn apply_search_snapshot(
        &mut self,
        snapshot: &crate::search::SearchSnapshot,
        query: String,
        matches: std::sync::Arc<[SearchMatch]>,
    ) -> bool {
        if self.cols != snapshot.cols
            || self.coordinate_generation != snapshot.coordinate_generation
            || self.rows_evicted != snapshot.rows_evicted
            || self.scrollback_len() != snapshot.history_len
            || self.grid.len() != snapshot.live.len()
            || self
                .grid
                .iter()
                .zip(&snapshot.live)
                .any(|(a, b)| a.wrapped != b.wrapped || a.cells != b.cells)
        {
            return false;
        }
        self.search
            .set_shared_query(query, matches, snapshot.anchor);
        if let Some(active) = self.search.active_match() {
            self.reveal_search_match(active);
        }
        true
    }

    pub fn clear_search(&mut self) {
        self.search.clear();
    }

    pub fn search_next(&mut self) -> Option<SearchMatch> {
        let m = self.search.next_match()?;
        self.reveal_search_match(m);
        Some(m)
    }

    pub fn search_previous(&mut self) -> Option<SearchMatch> {
        let m = self.search.previous_match()?;
        self.reveal_search_match(m);
        Some(m)
    }

    pub(super) fn compute_search_matches(&mut self, query: &str) -> Vec<SearchMatch> {
        let Some(mut search) = RowSearch::new(query) else {
            return Vec::new();
        };
        let scrollback_len = self.scrollback_len();
        let mut matches = Vec::new();
        self.for_each_scrollback_row(0..scrollback_len, |y, row| {
            search.append_matches(y, row, &mut matches);
        });
        for (idx, row) in self.grid.iter().enumerate() {
            search.append_matches(scrollback_len + idx, row, &mut matches);
        }
        matches
    }

    pub(super) fn reveal_search_match(&mut self, search_match: SearchMatch) {
        let rows = self.rows as usize;
        let scrollback_len = self.scrollback.len();
        let total = scrollback_len + self.grid.len();
        let live_start = total.saturating_sub(rows);
        let y = search_match.start.y.min(total.saturating_sub(1));
        let current_base = self.visible_row_base();
        let min_base = y.saturating_add(1).saturating_sub(rows);
        let max_base = y;

        let target_base = if current_base < min_base {
            min_base
        } else if current_base > max_base {
            max_base
        } else {
            current_base
        };
        self.viewport_offset = live_start
            .saturating_sub(target_base)
            .min(self.max_viewport_offset());
    }

    pub fn selected_text(&self) -> Option<String> {
        self.selection_snapshot()?.into_text()
    }

    pub fn selection_snapshot(&self) -> Option<crate::SelectionSnapshot> {
        Some(self.text_snapshot(self.selection?))
    }

    /// Menu validation needs only the first row that contributes text.
    pub fn has_selected_text(&self) -> bool {
        let Some(selection) = self.selection else {
            return false;
        };
        let (start, end) = selection.normalized();
        let mut wrapped = false;
        let mut text = String::new();
        let stop = end
            .y
            .saturating_add(1)
            .min(self.scrollback_len() + self.grid.len());
        (start.y..stop).any(|y| {
            if let Some(row) = self.storage_row(y) {
                append_selection_row(start, end, y, &row, &mut wrapped, &mut text);
            }
            !text.is_empty()
        })
    }

    fn text_snapshot(&self, selection: Selection) -> crate::SelectionSnapshot {
        let (start, end) = selection.normalized();
        let history_len = self.scrollback_len();
        let stop = end.y.saturating_add(1);
        let first_live = start.y.max(history_len);
        crate::SelectionSnapshot {
            selection,
            history: (start.y < history_len).then(|| {
                self.scrollback
                    .snapshot_range(start.y..stop.min(history_len))
            }),
            first_live,
            live: (first_live..stop.min(history_len + self.grid.len()))
                .map(|y| self.grid[y - history_len].clone())
                .collect(),
        }
    }

    /// Plain text for the active screen's retained history followed by the
    /// live grid, using the same cell-to-text rules as selection copy.
    pub fn scrollback_text(&mut self) -> Option<String> {
        self.scrollback_text_snapshot()?.into_text()
    }

    pub fn scrollback_text_snapshot(&self) -> Option<crate::SelectionSnapshot> {
        let len = self.scrollback_len() + self.grid.len();
        if len == 0 || self.cols == 0 || !self.has_selectable_text() {
            return None;
        }
        Some(self.text_snapshot(Selection::new(
            SelectionPoint::new(0, 0),
            SelectionPoint::new(u16::MAX, len - 1),
        )))
    }

    /// Tail-bounded variant of [`Self::scrollback_text`] (noa-server spec
    /// NFR-4 / FR-8): walks rows from the newest backward, rendering each
    /// row's text exactly once, until roughly `max_bytes` (plus a small margin
    /// for the trailing char-boundary trim below) are covered, then joins
    /// those rows forward — the full scrollback is never materialized.
    /// Returns `(text, truncated)`.
    pub fn scrollback_text_tail(&mut self, max_bytes: usize) -> Option<(String, bool)> {
        if self.cols == 0 || !self.has_selectable_text() {
            return None;
        }
        let scrollback_len = self.scrollback_len();
        let total = scrollback_len + self.grid.len();
        if total == 0 {
            return None;
        }
        // Covers the char-boundary trim's worst case (dropping up to 3
        // bytes of a multi-byte codepoint straddling the cut).
        const TRIM_MARGIN: usize = 4;
        let budget = max_bytes.saturating_add(TRIM_MARGIN);

        // Every rendered row's text lives in one buffer (rendered newest
        // chunk first, so not in display order); `tail` holds each kept row's
        // span in it, newest first, with whether it soft-wraps into the next.
        // Rows with no cells contribute nothing to the full text either.
        let mut buf = String::new();
        let mut tail: Vec<(usize, usize, bool)> = Vec::new();
        let mut start = total;
        let mut acc = 0usize;
        let render = |row: &Row, buf: &mut String| -> Option<(usize, usize, bool)> {
            let row_end = row.cells.len().checked_sub(1)?;
            let begin = buf.len();
            Self::push_selected_row_text(row, 0, row_end, buf);
            Some((begin, buf.len(), row.wrapped))
        };
        // The live grid first (borrowed rows) …
        while start > scrollback_len && acc < budget {
            start -= 1;
            let Some(row) = self.storage_row(start) else {
                break;
            };
            if let Some(span) = render(&row, &mut buf) {
                acc += span.1 - span.0 + usize::from(!span.2);
                tail.push(span);
            }
        }
        // … then history in chunks through the paged-storage visitor, which
        // decodes each page once instead of cloning row by row.
        const SCAN_CHUNK: usize = 256;
        let mut chunk: Vec<Option<(usize, usize, bool)>> = Vec::with_capacity(SCAN_CHUNK);
        while start > 0 && start <= scrollback_len && acc < budget {
            let chunk_start = start.saturating_sub(SCAN_CHUNK);
            chunk.clear();
            self.for_each_scrollback_row(chunk_start..start, |_, row| {
                chunk.push(render(row, &mut buf));
            });
            if chunk.is_empty() {
                break;
            }
            while let Some(span) = chunk.pop() {
                if acc >= budget {
                    break;
                }
                start -= 1;
                if let Some(span) = span {
                    acc += span.1 - span.0 + usize::from(!span.2);
                    tail.push(span);
                }
            }
        }

        let mut text = String::with_capacity(acc);
        let mut previous_wrapped = false;
        for (index, &(begin, end, wrapped)) in tail.iter().rev().enumerate() {
            if index > 0 && !previous_wrapped {
                text.push('\n');
            }
            text.push_str(&buf[begin..end]);
            previous_wrapped = wrapped;
        }

        if text.is_empty() {
            return None;
        }
        let already_truncated = start > 0;
        if text.len() <= max_bytes {
            return Some((text, already_truncated));
        }
        let cut = text.len() - max_bytes;
        let mut idx = cut;
        while idx < text.len() && !text.is_char_boundary(idx) {
            idx += 1;
        }
        text.drain(..idx);
        Some((text, true))
    }

    pub(crate) fn push_selected_row_text(
        row: &Row,
        start_x: usize,
        end_x: usize,
        text: &mut String,
    ) {
        let before_len = text.len();
        let pad_x = row.ends_with_wide_pad().then(|| row.cells.len() - 1);
        let trims_tail = end_x + 1 == row.cells.len() && !row.wrapped;
        // Cells past the occupancy watermark are default blanks, which the
        // tail trim below would only pop again: don't push them.
        let copy_end = if trims_tail {
            (end_x + 1).min(row.occupied()).max(start_x)
        } else {
            end_x + 1
        };
        for (x, cell) in row.cells[start_x..copy_end].iter().enumerate() {
            if cell.attrs.contains(CellAttrs::WIDE_SPACER) || pad_x == Some(start_x + x) {
                continue;
            }
            cell.push_text_to(text);
        }

        // Trim the blank tail of an unwrapped row; a soft-wrapped row is full
        // width, so its trailing spaces are real content continued on the
        // next row and must survive the join.
        if trims_tail {
            while text.len() > before_len && text.ends_with(' ') {
                text.pop();
            }
        }
    }

    pub(super) fn clamped_viewport_point(&self, point: Point) -> Point {
        Point {
            x: point.x.min(self.cols.saturating_sub(1)),
            y: point.y.min(self.rows.saturating_sub(1)),
        }
    }

    /// A row from the combined `scrollback + live grid` storage: borrowed for a
    /// live row, cloned for a history row (materialized straight from packed
    /// storage once scrollback is paged). Random-access; callers that walk a
    /// contiguous history range should prefer [`Self::for_each_scrollback_row`]
    /// to avoid per-row allocation.
    pub(crate) fn storage_row(&self, y: usize) -> Option<Cow<'_, Row>> {
        let scrollback_len = self.scrollback.len();
        if y < scrollback_len {
            self.scrollback.row(y).map(Cow::Owned)
        } else {
            self.grid.get(y - scrollback_len).map(Cow::Borrowed)
        }
    }

    /// Visit scrollback rows `range` (`0` = oldest) in order. The single seam
    /// history consumers (search, selection) go through, so paged storage can
    /// hand back a reused buffer instead of cloning each row.
    pub(super) fn for_each_scrollback_row(
        &mut self,
        range: Range<usize>,
        f: impl FnMut(usize, &Row),
    ) {
        self.scrollback.for_each_row(range, f);
    }

    pub(super) fn word_cell_x(row: &Row, x: usize) -> usize {
        if x > 0
            && row.cells[x].attrs.contains(CellAttrs::WIDE_SPACER)
            && row.cells[x - 1].attrs.contains(CellAttrs::WIDE)
        {
            x - 1
        } else {
            x
        }
    }

    pub(super) fn word_bounds(
        row: &Row,
        x: usize,
        boundaries: &crate::WordBoundaries,
    ) -> (usize, usize) {
        let mut start = x;
        while start > 0 {
            let prev = Self::word_cell_x(row, start - 1);
            if prev == start || !Self::is_word_cell(&row.cells[prev], boundaries) {
                break;
            }
            start = prev;
        }

        let mut end = Self::visual_cell_end(row, x);
        while end + 1 < row.cells.len() {
            let next = Self::word_cell_x(row, end + 1);
            if next <= end || !Self::is_word_cell(&row.cells[next], boundaries) {
                break;
            }
            end = Self::visual_cell_end(row, next);
        }

        (start, end)
    }

    pub(super) fn visual_cell_end(row: &Row, x: usize) -> usize {
        if row.cells[x].attrs.contains(CellAttrs::WIDE)
            && x + 1 < row.cells.len()
            && row.cells[x + 1].attrs.contains(CellAttrs::WIDE_SPACER)
        {
            x + 1
        } else {
            x
        }
    }

    pub(crate) fn is_word_cell(cell: &Cell, boundaries: &crate::WordBoundaries) -> bool {
        if cell.attrs.contains(CellAttrs::WIDE_SPACER) {
            return false;
        }
        let Some(first) = cell.text_chars().next() else {
            return false;
        };
        !first.is_whitespace() && !boundaries.contains(first)
    }

    pub fn visible_row_base(&self) -> usize {
        let rows = self.rows as usize;
        let scrollback_len = self.scrollback.len();
        let total = scrollback_len + self.grid.len();
        let live_start = total.saturating_sub(rows);

        live_start.saturating_sub(self.viewport_offset)
    }

    /// A read-only reference to one visible row (`0..rows`), without
    /// cloning the whole screen like [`Screen::visible_rows`] does. Used by
    /// mouse-hover paths (hyperlink/URL detection) that run on every
    /// `CursorMoved`/`ModifiersChanged` event and only need to inspect the
    /// single row under the pointer.
    pub fn visible_row(&self, viewport_y: u16) -> Option<Cow<'_, Row>> {
        if viewport_y >= self.rows {
            return None;
        }
        let idx = self.visible_row_base() + viewport_y as usize;
        self.storage_row(idx)
    }

    /// The soft-wrapped line through one visible row (`0..rows`): that row
    /// plus the rows chained to it by `Row::wrapped`, which may reach into
    /// scrollback or past the viewport's bottom edge.
    pub fn visible_logical_line(&self, viewport_y: u16) -> Option<LogicalLine<'_>> {
        if viewport_y >= self.rows {
            return None;
        }
        let idx = self.visible_row_base() + viewport_y as usize;
        let margins = self
            .horizontal_margins
            .map(|m| (usize::from(m.left), usize::from(m.right)));
        LogicalLine::collect(|y| self.storage_row(y), idx, margins, viewport_y, self.rows)
    }

    /// The live bottom rows of this screen, independent of `viewport_offset`.
    /// Unlike [`Self::visible_rows`], this ignores any local scrollback offset
    /// and borrows the live grid in place without cloning rows.
    pub fn live_rows(&self) -> crate::cell::RowIter<'_> {
        debug_assert_eq!(self.grid.len(), usize::from(self.rows));
        self.grid.iter()
    }

    pub fn visible_rows(&self) -> Vec<Row> {
        let mut out_rows = Vec::new();
        self.visible_rows_into(&mut out_rows);
        out_rows
    }

    /// In-place variant of [`Self::visible_rows`]: recycles `out_rows`'
    /// existing row/cell allocations while preserving the read-only contract.
    pub fn visible_rows_into(&self, out_rows: &mut Vec<Row>) {
        let rows = self.rows as usize;
        let scrollback_len = self.scrollback.len();
        let start = self.visible_row_base();

        out_rows.truncate(rows);
        out_rows.reserve(rows.saturating_sub(out_rows.len()));

        for (slot_idx, idx) in (start..start + rows).enumerate() {
            if idx < scrollback_len {
                if slot_idx == out_rows.len() {
                    out_rows.push(Row::new(self.cols));
                }
                if !self.scrollback.row_into(idx, &mut out_rows[slot_idx]) {
                    out_rows[slot_idx] = Row::new(self.cols);
                }
            } else {
                let row = &self.grid[idx - scrollback_len];
                match out_rows.get_mut(slot_idx) {
                    Some(slot) => slot.copy_from(row),
                    None => out_rows.push(row.clone()),
                }
            }
        }
    }

    /// Clone the visible rows AND report which were dirty, clearing the
    /// source dirty bits in the same locked pass (WP4, REQ-PERF-1).
    ///
    /// Atomicity: a concurrent io-thread write landing after the clear
    /// correctly re-dirties the row for the *next* frame; a write between
    /// clone-and-clear cannot happen because both steps run under the one
    /// `&mut self` call. The returned `Vec<bool>` is parallel to the
    /// returned `Vec<Row>` (same length, same index order) and reports each
    /// row's dirty state *before* this call cleared it.
    ///
    /// Scrollback rows never mutate after being pushed (they are immutable
    /// packed history) and always report `dirty = false`; the renderer's
    /// `row_base`-keyed invalidation forces a full pane rebuild whenever the
    /// viewport scrolls into history, so no per-history-row damage is needed.
    pub fn take_visible_rows_with_damage(&mut self) -> (Vec<Row>, Vec<bool>) {
        let mut out_rows = Vec::new();
        let mut out_dirty = Vec::new();
        self.take_visible_rows_with_damage_into(&mut out_rows, &mut out_dirty);
        (out_rows, out_dirty)
    }

    /// In-place variant of [`Self::take_visible_rows_with_damage`]: recycles
    /// `out_rows`' existing `Row`/cell allocations via `clone_from` (a
    /// steady-state frame allocates nothing here), instead of cloning every
    /// visible row into a fresh `Vec` each frame.
    pub fn take_visible_rows_with_damage_into(
        &mut self,
        out_rows: &mut Vec<Row>,
        out_dirty: &mut Vec<bool>,
    ) {
        self.take_visible_rows_with_damage_into_reusing_clean(out_rows, out_dirty, false);
    }

    /// Variant of [`Self::take_visible_rows_with_damage_into`] that may leave
    /// clean row slots untouched when the caller has already proven that
    /// `out_rows` represents the exact same viewport as this call. This preserves
    /// correctness for dirty rows while avoiding clean-row cell copies in the
    /// renderer's steady-state snapshot path.
    pub fn take_visible_rows_with_damage_into_reusing_clean(
        &mut self,
        out_rows: &mut Vec<Row>,
        out_dirty: &mut Vec<bool>,
        reuse_clean_rows: bool,
    ) {
        let rows = self.rows as usize;
        let scrollback_len = self.scrollback.len();
        let start = self.visible_row_base();

        out_rows.truncate(rows);
        out_dirty.clear();
        out_dirty.reserve(rows);

        for (slot_idx, idx) in (start..start + rows).enumerate() {
            if idx < scrollback_len {
                out_dirty.push(false);
                if reuse_clean_rows && let Some(slot) = out_rows.get_mut(slot_idx) {
                    slot.dirty = false;
                    continue;
                }
                if slot_idx == out_rows.len() {
                    out_rows.push(Row::new(self.cols));
                }
                if !self.scrollback.row_into(idx, &mut out_rows[slot_idx]) {
                    out_rows[slot_idx] = Row::new(self.cols);
                }
            } else {
                let row = &mut self.grid[idx - scrollback_len];
                let dirty = row.dirty;
                out_dirty.push(dirty);
                if reuse_clean_rows
                    && !dirty
                    && let Some(slot) = out_rows.get_mut(slot_idx)
                {
                    slot.dirty = false;
                    continue;
                }
                match out_rows.get_mut(slot_idx) {
                    Some(slot) => slot.copy_from(row),
                    None => out_rows.push(row.clone()),
                }
                row.dirty = false;
            }
        }
    }

    /// Consume the rows-scrolled-off-the-top count accumulated by
    /// scrollback-recording scrolls since the previous call (see
    /// `Screen::scroll_shift`). Paired with
    /// [`Self::take_visible_rows_with_damage`] in the same locked snapshot
    /// pass; the renderer validates it against the absolute row base before
    /// translating its cache, so a stale value degrades to a full rebuild,
    /// never to wrong output.
    pub fn take_scroll_shift(&mut self) -> usize {
        std::mem::take(&mut self.scroll_shift)
    }

    /// Non-consuming read of the same counter [`Self::take_scroll_shift`]
    /// drains. Lets a caller inspect this frame's accumulated full-height
    /// scroll count *before* deciding whether to reuse a recycled row
    /// buffer, without disturbing the value `take_scroll_shift` later
    /// reports on the same snapshot pass.
    pub fn peek_scroll_shift(&self) -> usize {
        self.scroll_shift
    }
}

#[cfg(test)]
mod copy_tests {
    #[test]
    fn select_all_copy_does_not_read_history_rows_under_lock() {
        for history_len in [10_000, 100_000, 1_000_000] {
            let mut terminal = crate::Terminal::new(noa_core::GridSize::new(2, 1));
            noa_vt::Stream::new().feed(b"x", &mut terminal);
            let screen = &mut terminal.primary;
            screen.scrollback.set_limit_bytes(128 * 1024 * 1024);
            screen.scrollback.set_limit_lines(history_len);
            for _ in 0..history_len {
                screen.scrollback.push_row(&screen.grid[0]);
            }
            assert_eq!(screen.scrollback_len(), history_len);

            let terminal = std::sync::Mutex::new(terminal);
            crate::scrollback::ROW_READS.set(0);
            let (copy, export) = {
                let mut term = terminal.lock().unwrap();
                term.select_all();
                (
                    term.active().selection_snapshot().unwrap(),
                    term.active().scrollback_text_snapshot().unwrap(),
                )
            };
            assert_eq!(crate::scrollback::ROW_READS.get(), 0);
            drop(terminal);
            let expected = "x\n".repeat(history_len) + "x";
            assert_eq!(copy.into_text().unwrap(), expected);
            assert_eq!(export.into_text().unwrap(), expected);
        }
    }
}
