//! The active screen: a grid of rows, the cursor, the scroll region, tab
//! stops, and all the cursor/erase/scroll primitives the [`crate::Terminal`]
//! `Handler` implementation drives.

use crate::cell::{Cell, RingGrid, Row};
use crate::cursor::{Cursor, HorizontalMargins, SavedCursor, ScrollRegion};
use crate::logical_line::LogicalLine;
use crate::scrollback::PagedScrollback;
use crate::search::{RowSearch, SearchAnchor, SearchMatch, SearchState};
use crate::selection::{Selection, SelectionPoint, append_selection_row};
use crate::tabstops::Tabstops;
use noa_core::{CellAttrs, Point};
use noa_vt::{EraseDisplay, EraseLine};
use std::borrow::Cow;
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use unicode_width::UnicodeWidthChar;

/// Default `scrollback-limit-bytes`: total bytes of *scrollback* storage kept
/// before page-granular eviction. Matches Ghostty 1.4.0's 50 MB default (`0` disables
/// scrollback). Unlike Ghostty this bounds only the paged history, not the
/// active grid (which is unbounded-small at rows×cols).
const DEFAULT_SCROLLBACK_LIMIT_BYTES: usize = 50_000_000;

/// Hard cap on live kitty placements per screen. Image *data* is bounded by
/// [`crate::kitty::ImageStore`]'s byte quota, but placements (~100 B each) had
/// no ceiling — a client minting a fresh `p=` id per put grows the vec forever.
/// Far above any legitimate simultaneous-placement count.
pub(crate) const KITTY_PLACEMENT_CAP: usize = 4096;

/// Longest chain of Kitty relative placements (`P=`/`Q=` links from a
/// placement to its root) accepted at creation; deeper requests get
/// `ETOODEEP`. The spec requires supporting at least 8.
pub(crate) const KITTY_MAX_RELATIVE_DEPTH: usize = 8;

#[derive(Clone, Copy)]
struct ReflowPoint {
    x: u16,
    y: usize,
    pending_wrap: bool,
}

#[derive(Clone, Copy)]
struct ReflowAnchor {
    offset: usize,
    prefer_cell: bool,
}

#[derive(Clone, Copy)]
struct ReflowPosition {
    row: usize,
    x: u16,
}

/// How one logical line moved during a reflow pass: the old stream rows it
/// occupied (`old_start..old_start + old_len`) and the first row it now
/// occupies in the reflowed output (`new_base`). Used to re-anchor Kitty
/// placements onto the new row numbering.
#[derive(Clone, Copy)]
struct LineRemap {
    old_start: usize,
    old_len: usize,
    new_base: usize,
}

struct ReflowedLine {
    rows: Vec<Row>,
    cell_positions: Vec<Option<ReflowPosition>>,
    boundary_positions: Vec<ReflowPosition>,
}

/// A Kitty graphics placement: one on-screen display of a stored image.
///
/// The vertical anchor is a *session-absolute* row (the same coordinate system
/// as shell-integration marks: `rows_evicted + scrollback_len + cursor.y` at
/// creation). Normal scrolling that pushes rows into scrollback needs no
/// adjustment — the absolute coordinate keeps pointing at the same content; only
/// scrolls that discard content (alternate screen, region scrolls) shift or drop
/// placements.
#[derive(Clone, Debug, PartialEq)]
pub struct KittyPlacement {
    pub image_id: u32,
    /// `p=` placement id (0 = unnamed; the unnamed placement of an image is
    /// overwritten by a later unnamed placement of the same image).
    pub placement_id: u32,
    /// Session-absolute row of the placement's top-left cell.
    pub anchor_abs_row: usize,
    pub anchor_col: u16,
    /// Pixel offset within the starting cell (`X=`/`Y=`, clamped to the cell).
    pub cell_x_off: u16,
    pub cell_y_off: u16,
    /// Source crop `[x, y, w, h]` in image pixels, if the request cropped.
    pub src: Option<[u32; 4]>,
    /// Source pixels trimmed off the top and bottom of `src` beyond its whole
    /// pixels: a region scroll clipping an image scaled up by `c=` can cut a
    /// fraction of a source pixel per row.
    pub src_trim_y: [f32; 2],
    /// Effective cell span, resolved at creation from `c=`/`r=` or the image size.
    pub cols: u16,
    pub rows: u16,
    /// `c=`/`r=` as requested (0 = unset). The drawn size follows from these,
    /// the source rectangle and the cell size ([`kitty_image_size`]), so an
    /// image without them keeps its own pixel size instead of filling `cols ×
    /// rows` cells.
    pub req_cols: u32,
    pub req_rows: u32,
    /// Cell `[width, height]` (px) the span was derived from (kept current by
    /// `Screen::rescale_kitty_placements`). A region scroll clips a placement
    /// with no `r=` by whole cells of it.
    pub cell_px: [u32; 2],
    pub z: i32,
    /// `U=1` — a virtual placement referenced only by Unicode placeholders; it is
    /// never drawn directly.
    pub is_virtual: bool,
    /// `P=`/`Q=` — set for a relative placement, which is drawn at its
    /// parent's top-left plus the offset and lives exactly as long as the
    /// parent. Its position is always derived from the parent chain, so the
    /// anchor fields above are meaningless for it and scrolls, reflow and
    /// eviction never move or prune it on their own.
    pub parent: Option<KittyParent>,
}

/// The parent link of a Kitty relative placement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KittyParent {
    pub image_id: u32,
    pub placement_id: u32,
    /// `H=`/`V=` — cell offset from the parent's top-left cell.
    pub x_off: i32,
    pub y_off: i32,
}

impl KittyPlacement {
    /// The `(image_id, placement_id)` pair that identifies a placement on its
    /// screen (and that a relative placement's [`KittyParent`] refers to).
    pub(crate) fn key(&self) -> (u32, u32) {
        (self.image_id, self.placement_id)
    }

    /// This placement drawn with its top-left at viewport cell
    /// `(grid_x, grid_y)`, or `None` when its row span misses a
    /// `screen_rows`-tall viewport (or `grid_x` is beyond `i32`, which only a
    /// summed relative offset can reach).
    pub(crate) fn project(
        &self,
        grid_x: i64,
        grid_y: i64,
        screen_rows: u16,
    ) -> Option<VisibleKittyPlacement> {
        if grid_y + i64::from(self.rows) <= 0 || grid_y >= i64::from(screen_rows) {
            return None;
        }
        Some(VisibleKittyPlacement {
            image_id: self.image_id,
            placement_id: self.placement_id,
            grid_x: i32::try_from(grid_x).ok()?,
            grid_y: grid_y as i32,
            cell_x_off: self.cell_x_off,
            cell_y_off: self.cell_y_off,
            cols: self.cols,
            rows: self.rows,
            req_cols: self.req_cols,
            req_rows: self.req_rows,
            src: self.src,
            src_trim_y: self.src_trim_y,
            z: self.z,
        })
    }
}

/// The cells a Kitty placement spans (Ghostty 1.4.0's `Placement.gridSize`):
/// `c=` and `r=` together pin it; otherwise it is the drawn size plus the
/// offset into the first cell, rounded up to whole cells. `offset` is clamped
/// into the cell first.
pub(crate) fn kitty_cell_span(
    src: [f64; 2],
    req: [u32; 2],
    cell: [u32; 2],
    offset: [u32; 2],
) -> (u16, u16) {
    let (cols, rows) = if req[0] != 0 && req[1] != 0 {
        (req[0], req[1])
    } else {
        let offset = [0, 1].map(|i| offset[i].min(cell[i].saturating_sub(1)));
        let size = kitty_image_size(src, req, cell.map(f64::from), offset.map(f64::from));
        let span = |i: usize| {
            ((size[i].round() + f64::from(offset[i])) / f64::from(cell[i])).ceil() as u32
        };
        (span(0), span(1))
    };
    let clamp = |n: u32| n.clamp(1, u32::from(u16::MAX)) as u16;
    (clamp(cols), clamp(rows))
}

/// The drawn pixel size of a Kitty placement (Ghostty 1.4.0's
/// `Placement.pixelSize`): with neither `c=` nor `r=` the source keeps its own
/// size; with both it fills the cells; with one the other side follows the
/// source's aspect ratio. The cell offset comes off the requested side, so
/// the far edge stays on the cell boundary. `src` is the source rectangle's
/// size, already intersected with the image.
pub fn kitty_image_size(
    src: [f64; 2],
    req: [u32; 2],
    cell: [f64; 2],
    offset: [f64; 2],
) -> [f64; 2] {
    let [sw, sh] = src;
    let side = |n: u32, cell: f64, offset: f64| (f64::from(n) * cell - offset).max(0.0);
    let scale = |value: f64, num: f64, den: f64| if den == 0.0 { 0.0 } else { value * num / den };
    match req {
        [0, 0] => [sw, sh],
        [c, 0] => {
            let w = side(c, cell[0], offset[0]);
            [w, scale(w, sh, sw)]
        }
        [0, r] => {
            let h = side(r, cell[1], offset[1]);
            [scale(h, sw, sh), h]
        }
        [c, r] => [side(c, cell[0], offset[0]), side(r, cell[1], offset[1])],
    }
}

/// A placement projected into the current viewport for the renderer.
#[derive(Clone, Debug, PartialEq)]
pub struct VisibleKittyPlacement {
    pub image_id: u32,
    pub placement_id: u32,
    /// Viewport cell coordinates; may be negative when the image spills above or
    /// to the left of the visible area.
    pub grid_x: i32,
    pub grid_y: i32,
    pub cell_x_off: u16,
    pub cell_y_off: u16,
    pub cols: u16,
    pub rows: u16,
    /// `c=`/`r=` as requested (0 = unset); see [`kitty_image_size`].
    pub req_cols: u32,
    pub req_rows: u32,
    pub src: Option<[u32; 4]>,
    /// See [`KittyPlacement::src_trim_y`].
    pub src_trim_y: [f32; 2],
    pub z: i32,
}

pub struct Screen {
    pub rows: u16,
    pub cols: u16,
    pub grid: RingGrid,
    pub cursor: Cursor,
    pub selection: Option<Selection>,
    /// The OSC 133;A `click_events` mode the shell's latest prompt asked for
    /// on this screen (Ghostty's `semantic_prompt.click`). It persists until
    /// another prompt sets it; RIS rebuilds the screen, which clears it.
    pub(crate) prompt_click_events: Option<crate::osc::PromptClickEvents>,
    pub search: SearchState,
    pub saved_cursor: Option<SavedCursor>,
    pub region: ScrollRegion,
    pub horizontal_margins: Option<HorizontalMargins>,
    pub tabstops: Tabstops,
    /// Kitty graphics placements anchored on this screen (empty on most screens).
    pub kitty_placements: Vec<KittyPlacement>,
    scrollback: PagedScrollback,
    scrollback_enabled: bool,
    viewport_offset: usize,
    /// Keep the currently visible rows anchored while new output enters
    /// scrollback. Unlike the ordinary `viewport_offset > 0` scroll lock,
    /// this also pins a viewport activated at the live bottom (`offset == 0`).
    viewport_locked: bool,
    /// Copy-mode points mirrored from [`crate::CopyModeState`] so structural
    /// screen edits can transform them at the same time as their content.
    copy_mode_cursor: Option<SelectionPoint>,
    copy_mode_anchor: Option<SelectionPoint>,
    copy_mode_cursor_was_evicted: bool,
    copy_mode_anchor_was_evicted: bool,
    /// Changes when an edit collapses the retained coordinate space in a way
    /// that cannot safely preserve every copy-mode point.
    coordinate_generation: u64,
    /// Rows evicted from the front of the scrollback over this screen's whole
    /// lifetime. Lets callers keep session-absolute row coordinates (e.g.
    /// shell-integration marks) stable across scrollback trimming: a stored
    /// `rows_evicted + history_index` stays valid, and a coordinate below the
    /// current `rows_evicted` denotes content that has scrolled off for good.
    rows_evicted: usize,
    history_space: u64,
    /// Rows scrolled off the top by scrollback-recording full-viewport
    /// scrolls since the last snapshot (`take_scroll_shift`). Lets the
    /// renderer treat such a scroll as a translation of its cached row
    /// instances instead of a full-pane rebuild.
    scroll_shift: usize,
    pub(crate) last_printed: Option<char>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TrackedCopyModePoints {
    pub(crate) cursor: SelectionPoint,
    pub(crate) anchor: Option<SelectionPoint>,
    pub(crate) cursor_was_evicted: bool,
    pub(crate) anchor_was_evicted: bool,
}

pub(crate) struct AddedHistory {
    pub(crate) rows_retained: usize,
    pub(crate) row_number_shift: usize,
}

fn unused_history_space() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

mod edit;
mod line_batch;
mod print;
mod reflow;
mod text;
mod text_batch;

impl Screen {
    pub fn new(cols: u16, rows: u16) -> Self {
        Self::with_scrollback(cols, rows, true)
    }

    pub fn alternate(cols: u16, rows: u16) -> Self {
        Self::with_scrollback(cols, rows, false)
    }

    fn with_scrollback(cols: u16, rows: u16, scrollback_enabled: bool) -> Self {
        Screen {
            rows,
            cols,
            grid: (0..rows)
                .map(|_| Row::new(cols))
                .collect::<Vec<Row>>()
                .into(),
            cursor: Cursor::default(),
            selection: None,
            prompt_click_events: None,
            search: SearchState::default(),
            saved_cursor: None,
            region: ScrollRegion {
                top: 0,
                bottom: rows.saturating_sub(1),
            },
            horizontal_margins: None,
            tabstops: Tabstops::new(cols),
            kitty_placements: Vec::new(),
            scrollback: PagedScrollback::new(if scrollback_enabled {
                DEFAULT_SCROLLBACK_LIMIT_BYTES
            } else {
                0
            }),
            scrollback_enabled,
            viewport_offset: 0,
            viewport_locked: false,
            copy_mode_cursor: None,
            copy_mode_anchor: None,
            copy_mode_cursor_was_evicted: false,
            copy_mode_anchor_was_evicted: false,
            coordinate_generation: 0,
            scroll_shift: 0,
            rows_evicted: 0,
            history_space: unused_history_space(),
            last_printed: None,
        }
    }

    /// A blank cell carrying the current pen background (background-color-erase).
    fn blank(&self) -> Cell {
        Cell::blank(self.cursor.bg)
    }

    pub(crate) const fn coordinate_generation(&self) -> u64 {
        self.coordinate_generation
    }

    pub(crate) const fn copy_mode_points(&self) -> Option<TrackedCopyModePoints> {
        match self.copy_mode_cursor {
            Some(cursor) => Some(TrackedCopyModePoints {
                cursor,
                anchor: self.copy_mode_anchor,
                cursor_was_evicted: self.copy_mode_cursor_was_evicted,
                anchor_was_evicted: self.copy_mode_anchor_was_evicted,
            }),
            None => None,
        }
    }

    pub(crate) fn set_copy_mode_points(
        &mut self,
        cursor: SelectionPoint,
        anchor: Option<SelectionPoint>,
    ) {
        self.copy_mode_cursor = Some(cursor);
        self.copy_mode_anchor = anchor;
        self.copy_mode_cursor_was_evicted = false;
        self.copy_mode_anchor_was_evicted = false;
    }

    pub(crate) fn clear_copy_mode_points(&mut self) {
        self.copy_mode_cursor = None;
        self.copy_mode_anchor = None;
        self.copy_mode_cursor_was_evicted = false;
        self.copy_mode_anchor_was_evicted = false;
    }

    pub(super) fn shift_copy_mode_points_up(&mut self, rows: usize) {
        if let Some(cursor) = &mut self.copy_mode_cursor {
            self.copy_mode_cursor_was_evicted |= cursor.y < rows;
            cursor.y = cursor.y.saturating_sub(rows);
        }
        if let Some(anchor) = &mut self.copy_mode_anchor {
            self.copy_mode_anchor_was_evicted |= anchor.y < rows;
            anchor.y = anchor.y.saturating_sub(rows);
        }
    }

    pub(super) fn shift_tracked_points_down_from(&mut self, first_row: usize, rows: usize) {
        let shift = |point: &mut SelectionPoint| {
            if point.y >= first_row {
                point.y = point.y.saturating_add(rows);
            }
        };
        if let Some(cursor) = &mut self.copy_mode_cursor {
            shift(cursor);
        }
        if let Some(anchor) = &mut self.copy_mode_anchor {
            shift(anchor);
        }
        if let Some(selection) = &mut self.selection {
            shift(&mut selection.anchor);
            shift(&mut selection.focus);
        }
    }

    pub(crate) const fn history_space(&self) -> u64 {
        self.history_space
    }

    fn start_new_history_space(&mut self) {
        self.history_space = unused_history_space();
    }

    pub(super) fn invalidate_coordinate_space(&mut self) {
        self.coordinate_generation = self.coordinate_generation.wrapping_add(1);
        self.clear_copy_mode_points();
    }

    /// The character last passed through [`Screen::print`] on this screen,
    /// used by `REP` (`CSI b`) and restored verbatim by the client-mode
    /// seed protocol (`crate::terminal::seed`).
    pub(crate) fn last_printed(&self) -> Option<char> {
        self.last_printed
    }

    /// Seed-only: sets `last_printed` without touching grid content, so the
    /// synthetic seed can recreate a replica's `REP` state exactly even
    /// when the source's last-printed character is no longer the last cell
    /// visited while repainting the grid.
    pub(crate) fn set_last_printed(&mut self, ch: char) {
        self.last_printed = Some(ch);
    }

    fn pen_attrs(&self) -> CellAttrs {
        let mut attrs = self.cursor.attrs;
        attrs.remove(CellAttrs::WIDE | CellAttrs::WIDE_SPACER);
        attrs
    }

    fn print_width(c: char) -> usize {
        c.width().unwrap_or(1).min(2)
    }

    fn left_margin(&self) -> u16 {
        self.horizontal_margins.map_or(0, |m| m.left)
    }

    fn right_margin(&self) -> u16 {
        self.horizontal_margins
            .map_or(self.cols.saturating_sub(1), |m| m.right)
    }

    /// Mark the cursor row as soft-wrapped into the next one, as an
    /// autowrap from the cursor's column does. Ghostty records the wrap
    /// only when that column is the screen's last: text wrapping at a
    /// DECSLRM right margin inside the screen, or from a column the latch
    /// was kept at after the cursor moved (CBT keeps it), leaves the row
    /// unwrapped, so reflow and selection treat it as a hard line end.
    fn mark_soft_wrap(&mut self) {
        if self.cursor.x != self.cols.saturating_sub(1) {
            return;
        }
        if let Some(row) = self.grid.get_mut(self.cursor.y as usize) {
            row.wrapped = true;
        }
    }

    fn clear_wide_at(row: &mut Row, x: usize, blank: &Cell) {
        if x >= row.cells.len() {
            return;
        }

        if row.cells[x].attrs.contains(CellAttrs::WIDE_SPACER) && x > 0 {
            row.cells[x - 1].set_from(blank);
        }
        if row.cells[x].attrs.contains(CellAttrs::WIDE) && x + 1 < row.cells.len() {
            row.cells[x + 1].set_from(blank);
        }
        row.cells[x].set_from(blank);
        // `blank` may carry a background color (BCE): account for the
        // unconditional write at `x`. The neighbor writes above only hit
        // cells that carried a layout flag — non-default, so already under
        // the watermark.
        row.mark_occupied(x + 1);
    }

    /// Blank the cell a wide glyph could not fit into before it wrapped. In
    /// the last column it is also flagged as filler (see
    /// [`Row::ends_with_wide_pad`]), so a later reflow does not mistake it for
    /// a space; at a narrower right margin it stays an ordinary blank.
    pub(super) fn mark_wide_pad(row: &mut Row, x: usize, blank: &Cell) {
        if x >= row.cells.len() {
            return;
        }
        Self::clear_wide_at(row, x, blank);
        if x + 1 == row.cells.len() {
            row.cells[x].attrs.insert(CellAttrs::WIDE_PAD);
        }
    }

    /// [`Self::mark_wide_pad`] for a wide glyph being printed: the skipped
    /// cell takes the whole pen (colours, underline colour and attribute
    /// flags), not only its background, as in Ghostty v1.3.1, at the screen
    /// edge and at a DECSLRM right margin alike.
    pub(super) fn mark_wide_pad_with_pen(row: &mut Row, x: usize, blank: &Cell, pen: &Cell) {
        if x >= row.cells.len() {
            return;
        }
        Self::mark_wide_pad(row, x, blank);
        let cell = &mut row.cells[x];
        let layout = cell.attrs & CellAttrs::WIDE_PAD;
        cell.fg = pen.fg;
        cell.underline_color = pen.underline_color;
        cell.attrs = pen.attrs | layout;
    }

    /// The pen as a blank cell (see [`Self::mark_wide_pad_with_pen`]).
    pub(super) fn pen_blank(&self) -> Cell {
        Cell {
            ch: ' ',
            fg: self.cursor.fg,
            bg: self.cursor.bg,
            underline_color: self.cursor.underline_color,
            attrs: self.pen_attrs(),
            ..Cell::default()
        }
    }

    /// Seed-only (`Handler::seed_mark_wide_pad`): flag the cell under the
    /// cursor as filler, leaving the cursor and its latch alone.
    pub(crate) fn seed_mark_wide_pad(&mut self) {
        let (x, y) = (self.cursor.x as usize, self.cursor.y as usize);
        if let Some(row) = self.grid.get_mut(y)
            && let Some(cell) = row.cells.get_mut(x)
        {
            cell.attrs.insert(CellAttrs::WIDE_PAD);
            row.mark_occupied(x + 1);
            row.dirty = true;
        }
    }

    /// Clear the filler flag from cells a shift or rectangle scroll moved: they
    /// no longer sit where their row's soft wrap left them.
    fn clear_moved_wide_pad(cells: &mut [Cell]) {
        for cell in cells {
            cell.attrs.remove(CellAttrs::WIDE_PAD);
        }
    }

    fn sanitize_wide_row(row: &mut Row, blank: &Cell) {
        // Cells past the occupancy watermark are default (no layout flags),
        // so the invariant scan can stop there. Writes below only touch
        // cells that carry a layout flag — already under the watermark.
        let end = row.occupied();
        let mut x = 0;
        while x < end {
            let attrs = row.cells[x].attrs;
            if attrs.contains(CellAttrs::WIDE) {
                if x + 1 >= row.cells.len()
                    || !row.cells[x + 1].attrs.contains(CellAttrs::WIDE_SPACER)
                {
                    row.cells[x].set_from(blank);
                } else {
                    x += 2;
                    continue;
                }
            } else if attrs.contains(CellAttrs::WIDE_SPACER)
                && (x == 0 || !row.cells[x - 1].attrs.contains(CellAttrs::WIDE))
            {
                row.cells[x].set_from(blank);
            }
            x += 1;
        }
    }

    /// After a DECSLRM rectangle scroll split wide characters at a margin:
    /// each orphaned half (a lead without its spacer, a spacer without its
    /// lead) becomes an empty narrow cell that keeps its own style (Ghostty
    /// v1.3.1), where an edit inside the row (ICH, DCH) erases it with the
    /// pen's background instead ([`Self::sanitize_wide_row`]).
    fn unpair_split_wide_cells(row: &mut Row) {
        let end = row.occupied();
        let mut x = 0;
        while x < end {
            let attrs = row.cells[x].attrs;
            let orphan = if attrs.contains(CellAttrs::WIDE) {
                if x + 1 < row.cells.len()
                    && row.cells[x + 1].attrs.contains(CellAttrs::WIDE_SPACER)
                {
                    x += 2;
                    continue;
                }
                true
            } else {
                attrs.contains(CellAttrs::WIDE_SPACER)
                    && (x == 0 || !row.cells[x - 1].attrs.contains(CellAttrs::WIDE))
            };
            if orphan {
                let cell = &mut row.cells[x];
                cell.ch = ' ';
                cell.grapheme = None;
                cell.attrs.remove(CellAttrs::WIDE | CellAttrs::WIDE_SPACER);
            }
            x += 1;
        }
    }

    /// [`Self::sanitize_wide_row`] for a row whose `erased` range was just
    /// overwritten by `blank`: only a pair straddling either edge can have been
    /// split, so full-screen repaints (an EL per row) needn't rescan the row.
    fn heal_erase_edges(row: &mut Row, erased: std::ops::Range<usize>, blank: &Cell) {
        if erased.start > 0 && row.cells[erased.start - 1].attrs.contains(CellAttrs::WIDE) {
            row.cells[erased.start - 1].set_from(blank);
        }
        if erased.end < row.cells.len()
            && row.cells[erased.end].attrs.contains(CellAttrs::WIDE_SPACER)
        {
            row.cells[erased.end].set_from(blank);
        }
        #[cfg(debug_assertions)]
        {
            let mut full = row.clone();
            Self::sanitize_wide_row(&mut full, blank);
            debug_assert!(
                full.cells == row.cells,
                "a wide pair was already split outside the erased range"
            );
        }
    }

    /// Post-burst memory trim: settle deferred scrollback rows into packed
    /// pages and release the flood-sized scratch buffers (recycled-row pool,
    /// spare page, parked pack workers). Cheap when there is nothing to
    /// settle; never touches visible content.
    pub fn trim_memory(&mut self) {
        let evicted = self.scrollback.trim_memory();
        self.note_scrollback_evictions(evicted);
    }

    /// Whether reading history decompressed a page since the last call.
    pub fn take_scrollback_decompressed(&self) -> bool {
        self.scrollback.take_decompressed()
    }

    /// Compress idle scrollback pages in the background
    /// (`scrollback-compression`), sparing the rows the viewport shows.
    pub fn compress_scrollback(&self) {
        let start = self.visible_row_base();
        let end = (start + self.rows as usize).min(self.scrollback.len());
        self.scrollback.compress_idle(start..end.max(start));
    }

    /// Keep a historical viewport anchored when rows enter scrollback. An
    /// explicit live-bottom lock pins only full-height translations; a partial
    /// region leaves fixed live rows in place and must keep them visible.
    fn pin_viewport_for_scrollback_push(&mut self, n: usize, full_height: bool) {
        if self.viewport_offset > 0 || (self.viewport_locked && full_height) {
            self.viewport_offset = (self.viewport_offset + n).min(self.max_viewport_offset());
        }
    }

    fn max_viewport_offset(&self) -> usize {
        self.scrollback.len()
    }

    fn clamp_viewport(&mut self) {
        self.viewport_offset = self.viewport_offset.min(self.max_viewport_offset());
    }

    fn records_scrollback_for_region(&self, top: usize, _bottom: usize) -> bool {
        self.scrollback_enabled && top == 0
    }

    fn push_scrollback_row(&mut self, row: Row) {
        if !self.scrollback_enabled {
            return;
        }
        let evicted = self.scrollback.push_row(&row);
        self.note_scrollback_evictions(evicted);
    }

    /// Book-keeping owed after pushing rows into scrollback: shift the
    /// selection and placements past any evicted rows and re-clamp the
    /// viewport. Split from [`Self::push_scrollback_row`] so scroll paths
    /// can push borrowed rows directly and settle the eviction debt once.
    fn note_scrollback_evictions(&mut self, evicted: usize) {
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

    fn row_with_blank(cols: u16, blank: &Cell) -> Row {
        let mut row = Row::new(cols);
        if blank != &Cell::default() {
            row.clear(blank);
        }
        row
    }

    fn is_default_blank(cell: &Cell) -> bool {
        *cell == Cell::default()
    }

    // ── Kitty graphics placements ───────────────────────────────────

    /// Session-absolute row of grid row 0 (the top of the live area).
    pub(crate) fn live_area_abs_top(&self) -> usize {
        self.rows_evicted + self.scrollback.len()
    }
}
