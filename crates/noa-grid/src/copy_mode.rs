//! Headless keyboard copy-mode state and movement semantics.

use noa_core::CellAttrs;

use crate::{Row, Screen, Selection, SelectionPoint, Terminal, WordBoundaries};

/// One-cell keyboard movement in copy mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyDirection {
    Left,
    Right,
    Up,
    Down,
}

/// Keyboard movement in copy mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyMotion {
    Cell(CopyDirection),
    /// To the first cell of the word the cursor is in, or of the previous one.
    WordStart,
    /// To the last cell of the word the cursor is in, or of the next one: the
    /// selection is inclusive, so extending from a word's first cell selects
    /// exactly that word.
    WordEnd,
    /// To the first cell of the screen row.
    RowStart,
    /// To the last non-blank cell of the screen row.
    RowEnd,
    /// By the rows a viewport page scroll moves.
    PageUp,
    PageDown,
    /// To the oldest retained row.
    BufferStart,
    /// To the end of the last row with content.
    BufferEnd,
}

/// Result of the two-stage Escape operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyModeCancel {
    SelectionCleared,
    Exit,
}

/// GUI-independent copy-mode cursor and anchor state.
///
/// Points use the active screen's current `scrollback + live grid` storage
/// coordinates. The active [`Screen`] mirrors these points so structural edits
/// can rebase them and record whether their rows were evicted before
/// [`Self::repair_eviction`] runs under the terminal's single lock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CopyModeState {
    cursor: SelectionPoint,
    anchor: Option<SelectionPoint>,
    active_is_alt: bool,
    screen_generation: u64,
    coordinate_generation: u64,
}

impl CopyModeState {
    /// Enter with a cursor at the shell cursor when it is visible, otherwise
    /// at the nearest visible selectable cell. The existing viewport is
    /// preserved and explicitly locked even when its offset is zero.
    pub fn enter(terminal: &mut Terminal) -> Option<Self> {
        terminal.lock_viewport();
        terminal.clear_selection();

        let (cursor, coordinate_generation) = {
            let screen = terminal.active();
            if screen.rows == 0 || screen.cols == 0 || screen.total_rows() == 0 {
                terminal.unlock_viewport();
                return None;
            }
            (entry_point(screen), screen.coordinate_generation())
        };

        terminal.set_copy_mode_points(cursor, None);
        Some(Self {
            cursor,
            anchor: None,
            active_is_alt: terminal.active_is_alt,
            screen_generation: terminal.screen_generation(),
            coordinate_generation,
        })
    }

    pub const fn cursor(&self) -> SelectionPoint {
        self.cursor
    }

    pub const fn anchor(&self) -> Option<SelectionPoint> {
        self.anchor
    }

    pub const fn has_selection(&self) -> bool {
        self.anchor.is_some()
    }

    /// Repair coordinate changes and re-assert the state-owned selection in
    /// one terminal critical section. If the active coordinate space is
    /// replaced or collapsed, restart at the visible shell cursor instead of
    /// applying points from the previous space.
    pub fn repair_eviction(&mut self, terminal: &mut Terminal) {
        if self.active_is_alt != terminal.active_is_alt
            || self.screen_generation != terminal.screen_generation()
            || self.coordinate_generation != terminal.active().coordinate_generation()
        {
            self.restart_on_active_screen(terminal);
            return;
        }

        let Some(tracked) = terminal.copy_mode_points() else {
            self.restart_on_active_screen(terminal);
            return;
        };
        self.cursor = tracked.cursor;
        self.anchor = tracked.anchor;

        let screen = terminal.active();
        self.cursor = if tracked.cursor_was_evicted {
            clamp_vertical_point(screen, self.cursor)
        } else {
            normalize_grid_point(screen, self.cursor)
        };
        self.anchor = self.anchor.map(|point| {
            if tracked.anchor_was_evicted {
                clamp_vertical_point(screen, point)
            } else {
                normalize_grid_point(screen, point)
            }
        });
        self.cursor = clamp_to_visible_rows(screen, self.cursor);
        terminal.set_copy_mode_points(self.cursor, self.anchor);

        match self.anchor {
            Some(anchor) => terminal.set_selection(anchor, self.cursor),
            None => terminal.clear_selection(),
        }
    }

    fn restart_on_active_screen(&mut self, terminal: &mut Terminal) {
        terminal.lock_viewport();
        let (cursor, coordinate_generation) = {
            let screen = terminal.active();
            (entry_point(screen), screen.coordinate_generation())
        };
        self.cursor = cursor;
        self.anchor = None;
        self.active_is_alt = terminal.active_is_alt;
        self.screen_generation = terminal.screen_generation();
        self.coordinate_generation = coordinate_generation;
        terminal.set_copy_mode_points(self.cursor, self.anchor);
        terminal.clear_selection();
    }

    /// Move by one semantic cell: [`Self::apply_motion`] with
    /// [`CopyMotion::Cell`].
    pub fn move_cursor(
        &mut self,
        terminal: &mut Terminal,
        direction: CopyDirection,
        extend: bool,
    ) -> bool {
        self.apply_motion(terminal, CopyMotion::Cell(direction), extend)
    }

    /// Move the cursor, scrolling the viewport as far as needed to show it.
    /// Extending starts an inclusive selection at the old cursor;
    /// non-extending movement clears the selection first. Returns whether the
    /// cursor moved.
    pub fn apply_motion(
        &mut self,
        terminal: &mut Terminal,
        motion: CopyMotion,
        extend: bool,
    ) -> bool {
        self.repair_eviction(terminal);
        if !extend {
            self.anchor = None;
            terminal.clear_selection();
        }

        let old_cursor = self.cursor;
        let destination = destination(
            terminal.active(),
            &terminal.word_boundaries,
            self.cursor,
            motion,
        )
        .filter(|&next| next != old_cursor);
        let Some(next) = destination else {
            terminal.set_copy_mode_points(self.cursor, self.anchor);
            return false;
        };

        // A page keeps the cursor's place on the screen, as the page scroll
        // outside copy mode does; `place` then only corrects at the ends.
        match motion {
            CopyMotion::PageUp => terminal.scroll_viewport_up(page_rows(terminal.active())),
            CopyMotion::PageDown => terminal.scroll_viewport_down(page_rows(terminal.active())),
            _ => {}
        }
        if extend {
            self.anchor.get_or_insert(old_cursor);
        }
        self.place(terminal, next);
        true
    }

    /// Select the whole logical line (the soft-wrap chain) the cursor is in.
    /// An existing selection grows to whole lines at both ends; when it
    /// already covers them, it takes in one more line in the direction it was
    /// made. Returns whether the selection changed.
    pub fn select_line(&mut self, terminal: &mut Terminal) -> bool {
        self.repair_eviction(terminal);
        let screen = terminal.active();
        let selection = Selection::new(self.anchor.unwrap_or(self.cursor), self.cursor);
        let (start, end) = selection.normalized();
        let backward = start != selection.anchor;

        let mut first = screen.logical_line_bounds(start.y).0;
        let mut last = screen.logical_line_bounds(end.y).1;
        // The full width, as a triple click selects: only a selection that
        // reaches the edge has its blank tail trimmed when copied, so one
        // ending on an empty line would otherwise copy a stray space.
        let line_span = |first: usize, last: usize| {
            let edge = SelectionPoint::new(screen.cols.saturating_sub(1), last);
            (
                SelectionPoint::new(0, first),
                normalize_grid_point(screen, edge),
            )
        };
        if self.anchor.is_some() && (start, end) == line_span(first, last) {
            if backward {
                let Some(above) = first.checked_sub(1) else {
                    return false;
                };
                first = screen.logical_line_bounds(above).0;
            } else {
                if last_content_row(screen).is_none_or(|content| last >= content) {
                    return false;
                }
                last = screen.logical_line_bounds(last + 1).1;
            }
        }

        let (start, end) = line_span(first, last);
        let (anchor, cursor) = if backward { (end, start) } else { (start, end) };
        self.anchor = Some(anchor);
        self.place(terminal, cursor);
        true
    }

    /// Put the cursor at `cursor`, scrolled into view, and publish it with the
    /// anchor and the selection they span.
    fn place(&mut self, terminal: &mut Terminal, cursor: SelectionPoint) {
        self.cursor = cursor;
        let (top, bottom) = visible_rows(terminal.active());
        if cursor.y < top {
            terminal.scroll_viewport_up(top - cursor.y);
        } else if cursor.y > bottom {
            terminal.scroll_viewport_down(cursor.y - bottom);
        }
        if let Some(anchor) = self.anchor {
            terminal.set_selection(anchor, cursor);
        }
        terminal.set_copy_mode_points(cursor, self.anchor);
    }

    /// Implement Escape's clear-then-exit behavior without ending the mode.
    pub fn cancel(&mut self, terminal: &mut Terminal) -> CopyModeCancel {
        self.repair_eviction(terminal);
        if self.anchor.take().is_some() {
            terminal.clear_selection();
            terminal.set_copy_mode_points(self.cursor, self.anchor);
            CopyModeCancel::SelectionCleared
        } else {
            CopyModeCancel::Exit
        }
    }
}

/// The storage rows of the viewport's first and last row.
fn visible_rows(screen: &Screen) -> (usize, usize) {
    let top = screen.visible_row_base();
    let bottom = top
        .saturating_add(screen.rows as usize)
        .saturating_sub(1)
        .min(screen.total_rows().saturating_sub(1));
    (top, bottom)
}

fn clamp_to_visible_rows(screen: &Screen, point: SelectionPoint) -> SelectionPoint {
    let (visible_top, visible_bottom) = visible_rows(screen);
    let y = point.y.clamp(visible_top, visible_bottom);
    if y == point.y {
        point
    } else {
        clamp_vertical_point(screen, SelectionPoint::new(point.x, y))
    }
}

/// Rows one page moves: a screenful less one row of overlap.
fn page_rows(screen: &Screen) -> usize {
    usize::from(screen.rows.saturating_sub(1).max(1))
}

/// Where `motion` takes `cursor`, or `None` when nothing lies that way.
fn destination(
    screen: &Screen,
    boundaries: &WordBoundaries,
    cursor: SelectionPoint,
    motion: CopyMotion,
) -> Option<SelectionPoint> {
    let cursor = normalize_grid_point(screen, cursor);
    let at_row = |y: usize| clamp_vertical_point(screen, SelectionPoint::new(cursor.x, y));
    match motion {
        CopyMotion::Cell(CopyDirection::Left) => {
            previous_selectable_x(screen, cursor).map(|x| SelectionPoint::new(x, cursor.y))
        }
        CopyMotion::Cell(CopyDirection::Right) => {
            next_selectable_x(screen, cursor).map(|x| SelectionPoint::new(x, cursor.y))
        }
        CopyMotion::Cell(CopyDirection::Up) => cursor.y.checked_sub(1).map(at_row),
        CopyMotion::Cell(CopyDirection::Down) => {
            (cursor.y + 1 < screen.total_rows()).then(|| at_row(cursor.y + 1))
        }
        CopyMotion::WordStart => word_start(screen, boundaries, cursor),
        CopyMotion::WordEnd => word_end(screen, boundaries, cursor),
        CopyMotion::RowStart => Some(SelectionPoint::new(0, cursor.y)),
        CopyMotion::RowEnd => Some(SelectionPoint::new(
            semantic_row_end(screen, cursor.y),
            cursor.y,
        )),
        CopyMotion::PageUp => {
            (cursor.y > 0).then(|| at_row(cursor.y.saturating_sub(page_rows(screen))))
        }
        // Not into the blank rows below the output: copied, they would be
        // trailing newlines.
        CopyMotion::PageDown => last_content_row(screen)
            .filter(|&last| cursor.y < last)
            .map(|last| at_row((cursor.y + page_rows(screen)).min(last))),
        CopyMotion::BufferStart => Some(SelectionPoint::new(0, 0)),
        CopyMotion::BufferEnd => last_content_row(screen)
            .map(|last| SelectionPoint::new(semantic_row_end(screen, last), last)),
    }
}

/// The last cell of the first word that ends after `cursor`. A word goes on
/// across a soft wrap.
fn word_end(
    screen: &Screen,
    boundaries: &WordBoundaries,
    cursor: SelectionPoint,
) -> Option<SelectionPoint> {
    let mut found = None;
    let mut from = usize::from(cursor.x) + 1;
    for y in cursor.y..screen.total_rows() {
        let row = screen.storage_row(y)?;
        for x in from..text_len(&row) {
            if row.cells[x].attrs.contains(CellAttrs::WIDE_SPACER) {
                continue;
            }
            if Screen::is_word_cell(&row.cells[x], boundaries) {
                found = Some(SelectionPoint::new(x as u16, y));
            } else if found.is_some() {
                return found;
            }
        }
        if found.is_some() && !row.wrapped {
            return found;
        }
        from = 0;
    }
    found
}

/// The first cell of the last word that starts before `cursor`. A word goes
/// on across a soft wrap.
fn word_start(
    screen: &Screen,
    boundaries: &WordBoundaries,
    cursor: SelectionPoint,
) -> Option<SelectionPoint> {
    let mut found = None;
    for y in (0..=cursor.y).rev() {
        let row = screen.storage_row(y)?;
        let mut to = text_len(&row);
        if y == cursor.y {
            to = to.min(usize::from(cursor.x));
        } else if found.is_some() && !row.wrapped {
            return found;
        }
        for x in (0..to).rev() {
            if row.cells[x].attrs.contains(CellAttrs::WIDE_SPACER) {
                continue;
            }
            if Screen::is_word_cell(&row.cells[x], boundaries) {
                found = Some(SelectionPoint::new(x as u16, y));
            } else if found.is_some() {
                return found;
            }
        }
    }
    found
}

/// The row's cells short of the filler a wide glyph leaves at the edge when
/// it wraps: layout, not a gap in the text.
fn text_len(row: &Row) -> usize {
    row.cells.len() - usize::from(row.ends_with_wide_pad())
}

fn last_content_row(screen: &Screen) -> Option<usize> {
    (0..screen.total_rows()).rev().find(|&y| {
        screen
            .storage_row(y)
            .is_some_and(|row| row.cells.iter().any(|cell| !cell.is_blank()))
    })
}

fn entry_point(screen: &Screen) -> SelectionPoint {
    let visible_top = screen.visible_row_base();
    let visible_bottom = visible_top
        .saturating_add(screen.rows as usize)
        .saturating_sub(1)
        .min(screen.total_rows().saturating_sub(1));
    let shell_y = screen.scrollback_len() + usize::from(screen.cursor.y);
    let y = shell_y.clamp(visible_top, visible_bottom);
    let point = SelectionPoint::new(screen.cursor.x, y);
    if y == shell_y {
        normalize_grid_point(screen, point)
    } else {
        clamp_vertical_point(screen, point)
    }
}

fn clamp_vertical_point(screen: &Screen, point: SelectionPoint) -> SelectionPoint {
    let y = point.y.min(screen.total_rows().saturating_sub(1));
    normalize_grid_point(
        screen,
        SelectionPoint::new(point.x.min(semantic_row_end(screen, y)), y),
    )
}

fn normalize_grid_point(screen: &Screen, point: SelectionPoint) -> SelectionPoint {
    let y = point.y.min(screen.total_rows().saturating_sub(1));
    let mut x = point.x.min(screen.cols.saturating_sub(1));
    if x > 0
        && screen.absolute_row(y).is_some_and(|row| {
            row.cells
                .get(usize::from(x))
                .is_some_and(|cell| cell.attrs.contains(CellAttrs::WIDE_SPACER))
        })
    {
        x -= 1;
    }
    SelectionPoint::new(x, y)
}

fn semantic_row_end(screen: &Screen, y: usize) -> u16 {
    let Some(row) = screen.absolute_row(y) else {
        return 0;
    };
    row.cells
        .iter()
        .enumerate()
        .rev()
        .find(|(_, cell)| !cell.is_blank() && !cell.attrs.contains(CellAttrs::WIDE_SPACER))
        .map_or(0, |(x, _)| x as u16)
}

fn previous_selectable_x(screen: &Screen, cursor: SelectionPoint) -> Option<u16> {
    let row = screen.absolute_row(cursor.y)?;
    let mut x = cursor.x.checked_sub(1)? as usize;
    while row
        .cells
        .get(x)
        .is_some_and(|cell| cell.attrs.contains(CellAttrs::WIDE_SPACER))
    {
        x = x.checked_sub(1)?;
    }
    Some(x as u16)
}

fn next_selectable_x(screen: &Screen, cursor: SelectionPoint) -> Option<u16> {
    let row = screen.absolute_row(cursor.y)?;
    let mut x = usize::from(cursor.x).checked_add(1)?;
    while x < row.cells.len()
        && row
            .cells
            .get(x)
            .is_some_and(|cell| cell.attrs.contains(CellAttrs::WIDE_SPACER))
    {
        x += 1;
    }
    (x < row.cells.len()).then_some(x as u16)
}

#[cfg(test)]
mod tests {
    use super::*;
    use noa_core::{GridSize, Point};

    fn terminal(cols: u16, rows: u16) -> Terminal {
        Terminal::new(GridSize::new(cols, rows))
    }

    fn set_row(term: &mut Terminal, y: usize, text: &str) {
        for (x, ch) in text.chars().enumerate() {
            term.primary.grid[y].cells[x].ch = ch;
        }
        // Direct cell pokes bypass the print path's occupancy tracking.
        term.primary.grid[y].mark_occupied(text.chars().count());
    }

    fn push_history_row(term: &mut Terminal, text: &str) {
        set_row(term, 0, text);
        let rows = term.primary.rows;
        term.primary.region.bottom = rows.saturating_sub(1);
        term.primary.scroll_up_region(1);
    }

    #[test]
    fn first_extended_move_creates_an_inclusive_two_cell_selection() {
        let mut term = terminal(5, 2);
        set_row(&mut term, 0, "abcd");
        term.primary.cursor.x = 1;

        let mut state = CopyModeState::enter(&mut term).expect("copy mode enters");
        assert!(state.move_cursor(&mut term, CopyDirection::Right, true));

        assert_eq!(state.cursor(), SelectionPoint::new(2, 0));
        assert_eq!(
            term.active().selection,
            Some(crate::Selection::new(
                SelectionPoint::new(1, 0),
                SelectionPoint::new(2, 0)
            ))
        );
    }

    #[test]
    fn entry_and_redraw_preserve_a_visible_shell_cursor_in_trailing_blanks() {
        let mut term = terminal(6, 2);
        set_row(&mut term, 0, "abc");
        term.primary.cursor.x = 3;

        let mut state = CopyModeState::enter(&mut term).expect("copy mode enters");
        state.repair_eviction(&mut term);
        assert_eq!(state.cursor(), SelectionPoint::new(3, 0));

        assert!(state.move_cursor(&mut term, CopyDirection::Right, true));
        assert_eq!(state.cursor(), SelectionPoint::new(4, 0));
        assert_eq!(
            term.active().selection,
            Some(crate::Selection::new(
                SelectionPoint::new(3, 0),
                SelectionPoint::new(4, 0)
            ))
        );

        term.exit_copy_mode();
        let mut state = CopyModeState::enter(&mut term).expect("copy mode re-enters");
        assert!(state.move_cursor(&mut term, CopyDirection::Left, true));
        assert_eq!(
            term.active().selection,
            Some(crate::Selection::new(
                SelectionPoint::new(3, 0),
                SelectionPoint::new(2, 0)
            ))
        );
    }

    #[test]
    fn unmodified_move_clears_selection_before_moving() {
        let mut term = terminal(5, 2);
        set_row(&mut term, 0, "abcd");
        let mut state = CopyModeState::enter(&mut term).expect("copy mode enters");
        state.move_cursor(&mut term, CopyDirection::Right, true);

        assert!(state.move_cursor(&mut term, CopyDirection::Right, false));
        assert_eq!(state.cursor(), SelectionPoint::new(2, 0));
        assert_eq!(state.anchor(), None);
        assert_eq!(term.active().selection, None);
    }

    #[test]
    fn vertical_move_clamps_to_semantic_row_end_without_sticky_column() {
        let mut term = terminal(8, 3);
        set_row(&mut term, 0, "abcdef");
        set_row(&mut term, 1, "xy");
        set_row(&mut term, 2, "abcdef");
        term.primary.cursor.x = 5;

        let mut state = CopyModeState::enter(&mut term).expect("copy mode enters");
        assert!(state.move_cursor(&mut term, CopyDirection::Down, false));
        assert_eq!(state.cursor(), SelectionPoint::new(1, 1));
        assert!(state.move_cursor(&mut term, CopyDirection::Down, false));
        assert_eq!(state.cursor(), SelectionPoint::new(1, 2));
    }

    #[test]
    fn vertical_move_normalizes_a_wide_spacer_to_its_lead_cell() {
        let mut term = terminal(6, 2);
        set_row(&mut term, 0, "abcdef");
        term.primary.grid[1].cells[2].ch = '界';
        term.primary.grid[1].cells[2].attrs.insert(CellAttrs::WIDE);
        term.primary.grid[1].cells[3]
            .attrs
            .insert(CellAttrs::WIDE_SPACER);
        term.primary.grid[1].cells[4].ch = 'z';
        term.primary.grid[1].mark_occupied(5);
        term.primary.cursor.x = 3;

        let mut state = CopyModeState::enter(&mut term).expect("copy mode enters");
        assert!(state.move_cursor(&mut term, CopyDirection::Down, false));

        assert_eq!(state.cursor(), SelectionPoint::new(2, 1));
    }

    #[test]
    fn edge_move_scrolls_one_row_and_oldest_boundary_is_a_noop() {
        let mut term = terminal(4, 2);
        push_history_row(&mut term, "one");
        push_history_row(&mut term, "two");
        term.scroll_viewport_to_top();
        term.primary.cursor.y = 0;

        let mut state = CopyModeState::enter(&mut term).expect("copy mode enters");
        assert_eq!(state.cursor().y, 1);
        assert!(state.move_cursor(&mut term, CopyDirection::Down, false));
        assert_eq!(state.cursor().y, 2);
        assert_eq!(term.viewport_offset(), 1);

        term.scroll_viewport_to_top();
        state.cursor = SelectionPoint::new(0, 0);
        term.set_copy_mode_points(state.cursor, state.anchor);
        state.repair_eviction(&mut term);
        let before = (state.cursor(), term.viewport_offset());
        assert!(!state.move_cursor(&mut term, CopyDirection::Up, true));
        assert_eq!((state.cursor(), term.viewport_offset()), before);
    }

    #[test]
    fn live_bottom_edge_move_is_a_noop() {
        let mut term = terminal(4, 2);
        set_row(&mut term, 1, "last");
        term.primary.cursor.y = 1;
        let mut state = CopyModeState::enter(&mut term).expect("copy mode enters");
        let before = (
            state.cursor(),
            term.viewport_offset(),
            term.active().selection,
        );

        assert!(!state.move_cursor(&mut term, CopyDirection::Down, true));

        assert_eq!(
            (
                state.cursor(),
                term.viewport_offset(),
                term.active().selection
            ),
            before
        );
    }

    #[test]
    fn cancel_clears_selection_then_requests_exit() {
        let mut term = terminal(4, 2);
        set_row(&mut term, 0, "text");
        let mut state = CopyModeState::enter(&mut term).expect("copy mode enters");
        assert!(state.move_cursor(&mut term, CopyDirection::Right, true));

        assert_eq!(state.cancel(&mut term), CopyModeCancel::SelectionCleared);
        assert!(!state.has_selection());
        assert_eq!(term.active().selection, None);
        assert_eq!(state.cancel(&mut term), CopyModeCancel::Exit);
    }

    #[test]
    fn entry_preserves_scrollback_and_clamps_an_offscreen_shell_cursor() {
        let mut term = terminal(6, 2);
        for text in ["one", "two", "three"] {
            push_history_row(&mut term, text);
        }
        term.scroll_viewport_to_top();
        let offset = term.viewport_offset();
        term.primary.cursor.x = 5;
        term.primary.cursor.y = 1;

        let state = CopyModeState::enter(&mut term).expect("copy mode enters");

        assert_eq!(term.viewport_offset(), offset);
        assert_eq!(state.cursor().y, 1);
        assert_eq!(state.cursor().x, 2);
    }

    #[test]
    fn explicit_viewport_lock_pins_output_even_from_live_offset_zero() {
        let mut term = terminal(4, 2);
        set_row(&mut term, 0, "one");
        let _state = CopyModeState::enter(&mut term).expect("copy mode enters");
        assert_eq!(term.viewport_offset(), 0);

        term.primary.scroll_up_region(1);

        assert_eq!(term.viewport_offset(), 1);
        assert_eq!(term.active().visible_row(0).expect("row").cells[0].ch, 'o');
    }

    #[test]
    fn repair_keeps_cursor_visible_after_external_viewport_changes() {
        let mut term = terminal(5, 2);
        for text in ["one", "two", "three"] {
            push_history_row(&mut term, text);
        }
        set_row(&mut term, 0, "live");
        let mut state = CopyModeState::enter(&mut term).expect("copy mode enters");
        assert!(state.move_cursor(&mut term, CopyDirection::Right, true));

        term.scroll_viewport_to_top();
        state.repair_eviction(&mut term);
        let top = term.active().visible_row_base();
        let bottom = top + usize::from(term.size.rows) - 1;
        assert!((top..=bottom).contains(&state.cursor().y));
        assert_eq!(state.cursor().y, bottom);
        assert_eq!(
            term.active().selection.expect("selection").focus,
            state.cursor()
        );

        term.scroll_viewport_to_bottom();
        state.repair_eviction(&mut term);
        let top = term.active().visible_row_base();
        let bottom = top + usize::from(term.size.rows) - 1;
        assert!((top..=bottom).contains(&state.cursor().y));
        assert_eq!(state.cursor().y, top);
    }

    #[test]
    fn partial_top_region_scroll_preserves_fixed_copy_points_and_viewport() {
        let mut term = terminal(6, 3);
        set_row(&mut term, 0, "top");
        set_row(&mut term, 1, "move");
        set_row(&mut term, 2, "fixed");
        term.primary.cursor.x = 0;
        term.primary.cursor.y = 2;
        term.primary.region.bottom = 1;
        let mut state = CopyModeState::enter(&mut term).expect("copy mode enters");
        assert!(state.move_cursor(&mut term, CopyDirection::Right, true));
        assert_eq!(term.selected_text().as_deref(), Some("fi"));

        term.primary.scroll_up_region(1);
        assert_eq!(term.viewport_offset(), 0);
        assert_eq!(
            term.active().visible_row(2).expect("fixed row").cells[0].ch,
            'f'
        );

        state.repair_eviction(&mut term);

        assert_eq!(state.anchor(), Some(SelectionPoint::new(0, 3)));
        assert_eq!(state.cursor(), SelectionPoint::new(1, 3));
        assert_eq!(term.selected_text().as_deref(), Some("fi"));
    }

    #[test]
    fn eviction_uses_structurally_shifted_copy_points() {
        let mut term = terminal(6, 3);
        set_row(&mut term, 2, "f");
        term.primary.cursor.x = 4;
        term.primary.cursor.y = 2;
        term.primary.region.bottom = 1;
        let mut state = CopyModeState::enter(&mut term).expect("copy mode enters");
        assert!(state.move_cursor(&mut term, CopyDirection::Right, true));
        assert_eq!(state.anchor(), Some(SelectionPoint::new(4, 2)));
        assert_eq!(state.cursor(), SelectionPoint::new(5, 2));

        for text in ["one", "two", "three"] {
            set_row(&mut term, 0, text);
            term.primary.scroll_up_region(1);
        }
        let tracked = term.copy_mode_points().expect("tracked copy points");
        assert_eq!(tracked.anchor, Some(SelectionPoint::new(4, 5)));
        assert_eq!(tracked.cursor, SelectionPoint::new(5, 5));

        let evicted_before = term.selection_rows_evicted();
        term.primary.set_scrollback_limit_bytes(0);
        assert_eq!(term.selection_rows_evicted() - evicted_before, 3);
        let tracked = term.copy_mode_points().expect("rebased copy points");
        assert_eq!(tracked.anchor, Some(SelectionPoint::new(4, 2)));
        assert_eq!(tracked.cursor, SelectionPoint::new(5, 2));
        assert!(!tracked.anchor_was_evicted);
        assert!(!tracked.cursor_was_evicted);

        state.repair_eviction(&mut term);

        assert_eq!(state.anchor(), Some(SelectionPoint::new(4, 2)));
        assert_eq!(state.cursor(), SelectionPoint::new(5, 2));
        assert_eq!(
            term.active().selection,
            Some(crate::Selection::new(
                SelectionPoint::new(4, 2),
                SelectionPoint::new(5, 2)
            ))
        );
    }

    #[test]
    fn partial_scroll_eviction_preserves_fixed_copy_points() {
        let mut term = terminal(4096, 3);
        term.primary.set_scrollback_limit_bytes(1);
        for ch in ['a', 'b'] {
            for cell in &mut term.primary.grid[0].cells {
                cell.ch = ch;
            }
            term.primary.grid[0].mark_all();
            term.primary.scroll_up_region(1);
        }
        assert_eq!(term.scrollback_len(), 2);

        set_row(&mut term, 2, "fixed!");
        term.primary.cursor.x = 4;
        term.primary.cursor.y = 2;
        term.primary.region.bottom = 1;
        let mut state = CopyModeState::enter(&mut term).expect("copy mode enters");
        assert!(state.move_cursor(&mut term, CopyDirection::Right, true));
        assert_eq!(term.selected_text().as_deref(), Some("d!"));

        for cell in &mut term.primary.grid[0].cells {
            cell.ch = 'c';
        }
        term.primary.grid[0].mark_all();
        let generation = term.active().coordinate_generation();
        let evicted_before = term.selection_rows_evicted();
        term.primary.scroll_up_region(1);

        assert_eq!(term.selection_rows_evicted() - evicted_before, 2);
        assert_eq!(term.active().coordinate_generation(), generation);
        let tracked = term.copy_mode_points().expect("tracked copy points");
        assert_eq!(tracked.anchor, Some(SelectionPoint::new(4, 3)));
        assert_eq!(tracked.cursor, SelectionPoint::new(5, 3));
        assert!(!tracked.anchor_was_evicted);
        assert!(!tracked.cursor_was_evicted);
        assert_eq!(
            term.active().selection,
            Some(crate::Selection::new(
                SelectionPoint::new(4, 3),
                SelectionPoint::new(5, 3)
            ))
        );

        state.repair_eviction(&mut term);

        assert_eq!(state.anchor(), Some(SelectionPoint::new(4, 3)));
        assert_eq!(state.cursor(), SelectionPoint::new(5, 3));
        assert_eq!(term.selected_text().as_deref(), Some("d!"));
    }

    #[test]
    fn erase_scrollback_restarts_copy_state_in_the_shrunken_coordinate_space() {
        let mut term = terminal(6, 2);
        push_history_row(&mut term, "old");
        push_history_row(&mut term, "past");
        set_row(&mut term, 0, "live");
        term.primary.cursor.x = 0;
        term.primary.cursor.y = 0;
        let mut state = CopyModeState::enter(&mut term).expect("copy mode enters");
        assert!(state.move_cursor(&mut term, CopyDirection::Right, true));
        assert_eq!(term.selected_text().as_deref(), Some("li"));
        let generation = term.active().coordinate_generation();

        noa_vt::Stream::new().feed(b"\x1b[3J", &mut term);
        assert_ne!(term.active().coordinate_generation(), generation);
        assert_eq!(term.scrollback_len(), 0);

        state.repair_eviction(&mut term);

        assert_eq!(state.cursor(), SelectionPoint::new(0, 0));
        assert_eq!(state.anchor(), None);
        assert_eq!(term.selected_text(), None);
        assert!(term.primary.viewport_locked());
    }

    #[test]
    fn full_reset_restarts_copy_state_and_relocks_the_new_primary_screen() {
        let mut term = terminal(6, 2);
        set_row(&mut term, 0, "abcd");
        term.primary.cursor.x = 1;
        let mut state = CopyModeState::enter(&mut term).expect("copy mode enters");
        assert!(state.move_cursor(&mut term, CopyDirection::Right, true));
        let generation = term.screen_generation();

        noa_vt::Stream::new().feed(b"\x1bc", &mut term);
        assert_ne!(term.screen_generation(), generation);
        assert!(!term.primary.viewport_locked());

        state.repair_eviction(&mut term);

        assert_eq!(state.cursor(), SelectionPoint::new(0, 0));
        assert_eq!(state.anchor(), None);
        assert_eq!(term.active().selection, None);
        assert!(term.primary.viewport_locked());
    }

    #[test]
    fn eviction_repair_clamps_evicted_cursor_and_anchor_to_oldest_row() {
        let mut term = terminal(4, 2);
        push_history_row(&mut term, "one");
        push_history_row(&mut term, "two");
        term.scroll_viewport_to_top();
        let mut state = CopyModeState::enter(&mut term).expect("copy mode enters");
        state.cursor = SelectionPoint::new(2, 0);
        state.anchor = Some(SelectionPoint::new(0, 0));
        term.set_copy_mode_points(state.cursor, state.anchor);
        state.repair_eviction(&mut term);

        term.primary.set_scrollback_limit_bytes(0);
        state.repair_eviction(&mut term);

        assert_eq!(state.cursor().y, 0);
        assert_eq!(state.anchor().expect("anchor").y, 0);
        assert_eq!(term.active().selection.expect("selection").anchor.y, 0);
    }

    #[test]
    fn eviction_repair_preserves_surviving_logical_cursor_and_anchor_rows() {
        let mut term = terminal(80, 3);
        let full_row = "x".repeat(80);
        for _ in 0..400 {
            push_history_row(&mut term, &full_row);
        }
        set_row(&mut term, 0, &full_row);
        let mut state = CopyModeState::enter(&mut term).expect("copy mode enters");
        assert!(state.move_cursor(&mut term, CopyDirection::Right, true));
        let cursor_before = state.cursor();
        let anchor_before = state.anchor().expect("selection anchor");
        let evicted_before = term.selection_rows_evicted();

        term.primary.set_scrollback_limit_bytes(1);
        let evicted = term.selection_rows_evicted() - evicted_before;
        assert!(evicted > 0, "shrinking scrollback must evict old pages");
        state.repair_eviction(&mut term);

        assert_eq!(state.cursor().y, cursor_before.y - evicted);
        assert_eq!(
            state.anchor().expect("surviving anchor").y,
            anchor_before.y - evicted
        );
        assert_eq!(
            term.active().selection,
            Some(crate::Selection::new(
                state.anchor().expect("selection anchor"),
                state.cursor()
            ))
        );
        assert_eq!(semantic_row_end(term.active(), state.cursor().y), 79);
        assert!(state.move_cursor(&mut term, CopyDirection::Left, false));
        assert_eq!(state.cursor().x, cursor_before.x - 1);
    }

    #[test]
    fn empty_trailing_blank_and_wide_rows_have_semantic_endpoints() {
        let mut term = terminal(6, 3);
        set_row(&mut term, 0, "ab");
        term.primary.grid[1].cells[2].ch = '界';
        term.primary.grid[1].cells[2].attrs.insert(CellAttrs::WIDE);
        term.primary.grid[1].cells[3]
            .attrs
            .insert(CellAttrs::WIDE_SPACER);

        assert_eq!(semantic_row_end(&term.primary, 0), 1);
        assert_eq!(semantic_row_end(&term.primary, 1), 2);
        assert_eq!(semantic_row_end(&term.primary, 2), 0);
        assert_eq!(
            term.viewport_point_to_selection_point(Point { x: 0, y: 0 }),
            SelectionPoint::new(0, 0)
        );
    }

    #[test]
    fn exit_clears_selection_lock_and_offset_on_primary_and_alt() {
        let mut term = terminal(4, 2);
        push_history_row(&mut term, "one");
        push_history_row(&mut term, "two");
        term.primary.scroll_viewport_to_top();
        term.primary.set_viewport_locked(true);
        term.primary
            .set_selection(SelectionPoint::new(0, 0), SelectionPoint::new(1, 0));

        let mut stream = noa_vt::Stream::new();
        stream.feed(b"\x1b[?1049h", &mut term);
        term.lock_viewport();
        term.set_selection(SelectionPoint::new(0, 0), SelectionPoint::new(1, 0));

        term.exit_copy_mode();

        assert_eq!(term.primary.selection, None);
        assert_eq!(term.primary.viewport_offset(), 0);
        assert!(!term.primary.viewport_locked());
        let alt = term.alt.as_ref().expect("alternate screen exists");
        assert_eq!(alt.selection, None);
        assert_eq!(alt.viewport_offset(), 0);
        assert!(!alt.viewport_locked());
    }

    fn fed(cols: u16, rows: u16, output: &str) -> Terminal {
        let mut term = terminal(cols, rows);
        noa_vt::Stream::new().feed(output.as_bytes(), &mut term);
        term
    }

    /// Copy mode with only a cursor, put at storage `(x, y)`.
    fn state_at(term: &mut Terminal, x: u16, y: usize) -> CopyModeState {
        let mut state = CopyModeState::enter(term).expect("copy mode enters");
        state.place(term, SelectionPoint::new(x, y));
        state
    }

    fn assert_cursor_visible(term: &Terminal, state: &CopyModeState) {
        let (top, bottom) = visible_rows(term.active());
        assert!((top..=bottom).contains(&state.cursor().y));
    }

    #[test]
    fn word_end_then_word_start_select_exactly_one_word() {
        let mut term = fed(30, 2, "git commit (fix)");
        let mut state = state_at(&mut term, 4, 0);
        assert!(state.apply_motion(&mut term, CopyMotion::WordEnd, true));
        assert_eq!(term.selected_text().as_deref(), Some("commit"));
        // Punctuation is not a stop of its own.
        assert!(state.apply_motion(&mut term, CopyMotion::WordEnd, true));
        assert_eq!(term.selected_text().as_deref(), Some("commit (fix"));

        // From a word's middle, back to its own start and then the previous.
        let mut state = state_at(&mut term, 9, 0);
        assert!(state.apply_motion(&mut term, CopyMotion::WordStart, false));
        assert_eq!(state.cursor(), SelectionPoint::new(4, 0));
        assert!(state.apply_motion(&mut term, CopyMotion::WordStart, false));
        assert_eq!(state.cursor(), SelectionPoint::new(0, 0));
        assert!(!state.apply_motion(&mut term, CopyMotion::WordStart, false));
        assert_eq!(state.cursor(), SelectionPoint::new(0, 0));
    }

    #[test]
    fn word_motions_use_the_configured_boundaries() {
        let mut term = fed(20, 2, "a/bc:de");
        let mut state = state_at(&mut term, 0, 0);
        state.apply_motion(&mut term, CopyMotion::WordEnd, false);
        assert_eq!(state.cursor().x, 3);

        term.word_boundaries = WordBoundaries::new(['/']);
        let mut state = state_at(&mut term, 2, 0);
        state.apply_motion(&mut term, CopyMotion::WordEnd, false);
        assert_eq!(state.cursor().x, 6);
    }

    #[test]
    fn a_word_goes_on_across_a_soft_wrap_but_not_a_line_end() {
        // "abcdefgh" wraps after 5 columns; "xyz" starts a line of its own
        // right after a row that is full to the edge.
        let mut term = fed(5, 5, "abcdefgh\r\n12345\r\nxyz");
        let mut state = state_at(&mut term, 0, 0);
        assert!(state.apply_motion(&mut term, CopyMotion::WordEnd, true));
        assert_eq!(term.selected_text().as_deref(), Some("abcdefgh"));
        assert!(state.apply_motion(&mut term, CopyMotion::WordEnd, false));
        assert_eq!(state.cursor(), SelectionPoint::new(4, 2));
        assert!(state.apply_motion(&mut term, CopyMotion::WordEnd, false));
        assert_eq!(state.cursor(), SelectionPoint::new(2, 3));
        assert!(!state.apply_motion(&mut term, CopyMotion::WordEnd, false));

        for expected in [(0, 3), (0, 2), (0, 0)] {
            assert!(state.apply_motion(&mut term, CopyMotion::WordStart, false));
            assert_eq!(
                state.cursor(),
                SelectionPoint::new(expected.0, expected.1),
                "word start"
            );
        }
    }

    #[test]
    fn word_motions_step_over_wide_cells_and_the_wide_wrap_filler() {
        // Five columns hold two wide glyphs and a filler column.
        let mut term = fed(5, 4, "日本語版 x");
        assert!(term.primary.grid[0].ends_with_wide_pad());
        let mut state = state_at(&mut term, 0, 0);
        assert!(state.apply_motion(&mut term, CopyMotion::WordEnd, true));
        assert_eq!(state.cursor(), SelectionPoint::new(2, 1));
        assert_eq!(term.selected_text().as_deref(), Some("日本語版"));
        assert!(state.apply_motion(&mut term, CopyMotion::WordStart, false));
        assert_eq!(state.cursor(), SelectionPoint::new(0, 0));
    }

    #[test]
    fn row_ends_ignore_trailing_blanks_and_clear_or_extend() {
        let mut term = fed(10, 2, "  ab cd   ");
        let mut state = state_at(&mut term, 4, 0);
        assert!(state.apply_motion(&mut term, CopyMotion::RowEnd, true));
        assert_eq!(state.cursor(), SelectionPoint::new(6, 0));
        assert!(!state.apply_motion(&mut term, CopyMotion::RowEnd, true));
        assert!(state.apply_motion(&mut term, CopyMotion::RowStart, true));
        assert_eq!(state.anchor(), Some(SelectionPoint::new(4, 0)));
        assert_eq!(term.selected_text().as_deref(), Some("  ab "));
        assert!(!state.apply_motion(&mut term, CopyMotion::RowStart, false));
        assert_eq!(term.active().selection, None, "moving clears");
    }

    #[test]
    fn a_page_keeps_the_screen_place_and_stops_at_both_ends() {
        let lines: Vec<String> = (0..20).map(|n| format!("line{n:02}")).collect();
        let mut term = fed(10, 5, &lines.join("\r\n"));
        assert_eq!(term.active().total_rows(), 20);
        let mut state = state_at(&mut term, 0, 17);
        assert_eq!(term.viewport_offset(), 0);

        assert!(state.apply_motion(&mut term, CopyMotion::PageUp, true));
        assert_eq!(state.cursor().y, 13);
        assert_eq!(term.viewport_offset(), 4);
        assert_eq!(
            term.selected_text().as_deref(),
            Some("line13\nline14\nline15\nline16\nl")
        );
        while state.apply_motion(&mut term, CopyMotion::PageUp, true) {
            assert_cursor_visible(&term, &state);
        }
        assert_eq!(state.cursor().y, 0);
        assert_eq!(term.viewport_offset(), 15);
        while state.apply_motion(&mut term, CopyMotion::PageDown, false) {
            assert_cursor_visible(&term, &state);
        }
        assert_eq!(state.cursor().y, 19);
        assert_eq!(term.viewport_offset(), 0);
    }

    #[test]
    fn buffer_ends_reach_the_oldest_row_and_the_last_output() {
        let lines: Vec<String> = (0..9).map(|n| format!("row{n}")).collect();
        // Leaves blank rows under the output, as after a clear.
        let mut term = fed(10, 6, &format!("{}\x1b[2;1H\x1b[J", lines.join("\r\n")));
        let mut state = CopyModeState::enter(&mut term).expect("copy mode enters");

        assert!(state.apply_motion(&mut term, CopyMotion::BufferStart, false));
        assert_eq!(state.cursor(), SelectionPoint::new(0, 0));
        assert_cursor_visible(&term, &state);
        assert!(state.apply_motion(&mut term, CopyMotion::BufferEnd, true));
        assert_eq!(state.cursor(), SelectionPoint::new(3, 3));
        assert_cursor_visible(&term, &state);
        assert_eq!(
            term.selected_text().as_deref(),
            Some("row0\nrow1\nrow2\nrow3")
        );
        assert!(!state.apply_motion(&mut term, CopyMotion::PageDown, true));
    }

    #[test]
    fn motions_on_an_empty_screen_do_nothing() {
        let mut term = terminal(5, 3);
        let mut state = CopyModeState::enter(&mut term).expect("copy mode enters");
        for motion in [
            CopyMotion::WordStart,
            CopyMotion::WordEnd,
            CopyMotion::RowStart,
            CopyMotion::RowEnd,
            CopyMotion::PageUp,
            CopyMotion::PageDown,
            CopyMotion::BufferStart,
            CopyMotion::BufferEnd,
        ] {
            assert!(!state.apply_motion(&mut term, motion, true), "{motion:?}");
            assert_eq!(state.cursor(), SelectionPoint::new(0, 0));
            assert_eq!(term.active().selection, None);
        }
    }

    #[test]
    fn motions_stay_on_the_alternate_screen() {
        let mut term = fed(8, 3, "a\r\nb\r\nc\r\nd\r\ne\x1b[?1049h\x1b[Htop\r\nlow");
        let mut state = CopyModeState::enter(&mut term).expect("copy mode enters");
        assert!(state.apply_motion(&mut term, CopyMotion::BufferStart, false));
        assert!(state.apply_motion(&mut term, CopyMotion::BufferEnd, true));
        assert_eq!(term.selected_text().as_deref(), Some("top\nlow"));
        assert_eq!(term.viewport_offset(), 0);
    }

    #[test]
    fn select_line_takes_the_wrap_chain_then_the_next_line() {
        let mut term = fed(5, 6, "one\r\nabcdefgh\r\n\r\nlast");
        let mut state = state_at(&mut term, 1, 2);
        assert!(state.select_line(&mut term));
        assert_eq!(term.selected_text().as_deref(), Some("abcdefgh"));
        assert!(state.select_line(&mut term));
        assert_eq!(term.selected_text().as_deref(), Some("abcdefgh\n"));
        assert!(state.select_line(&mut term));
        assert_eq!(term.selected_text().as_deref(), Some("abcdefgh\n\nlast"));
        assert!(!state.select_line(&mut term), "nothing below the output");
        assert_eq!(term.selected_text().as_deref(), Some("abcdefgh\n\nlast"));
    }

    #[test]
    fn select_line_goes_on_past_a_line_with_a_wide_glyph_at_the_edge() {
        let mut term = fed(4, 3, "日本\r\nab");
        let mut state = state_at(&mut term, 0, 0);
        assert!(state.select_line(&mut term));
        assert_eq!(term.selected_text().as_deref(), Some("日本"));
        assert!(state.select_line(&mut term));
        assert_eq!(term.selected_text().as_deref(), Some("日本\nab"));
    }

    #[test]
    fn select_line_grows_a_selection_in_the_direction_it_was_made() {
        let mut term = fed(8, 4, "one\r\ntwo\r\nthree\r\nfour");
        let mut state = state_at(&mut term, 1, 2);
        state.apply_motion(&mut term, CopyMotion::Cell(CopyDirection::Up), true);
        assert!(state.select_line(&mut term));
        assert_eq!(term.selected_text().as_deref(), Some("two\nthree"));
        assert_eq!(state.cursor(), SelectionPoint::new(0, 1));
        assert!(state.select_line(&mut term));
        assert_eq!(term.selected_text().as_deref(), Some("one\ntwo\nthree"));
        assert!(!state.select_line(&mut term));
    }

    #[test]
    fn select_line_scrolls_and_survives_output_and_eviction() {
        let lines: Vec<String> = (0..12).map(|n| format!("n{n:02}")).collect();
        let mut term = fed(8, 3, &lines.join("\r\n"));
        let mut state = state_at(&mut term, 0, 1);
        for _ in 0..4 {
            assert!(state.select_line(&mut term));
            assert_cursor_visible(&term, &state);
        }
        let selected = Some("n01\nn02\nn03\nn04");
        assert_eq!(term.selected_text().as_deref(), selected);
        noa_vt::Stream::new().feed(b"\r\nmore\r\noutput", &mut term);
        state.repair_eviction(&mut term);
        assert_eq!(term.selected_text().as_deref(), selected);
        assert_cursor_visible(&term, &state);
    }
}
