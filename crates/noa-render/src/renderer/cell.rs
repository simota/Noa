//! Split out of the former monolithic `renderer.rs` — cell/row instance construction, highlights, per-pane rebuild.
//! Shares the parent module namespace via `use super::*`.

use super::*;

pub(super) fn pixel_overlay_instance(rect: PaneRect, color: [u8; 4]) -> CellInstance {
    CellInstance {
        glyph_pos: [0, 0],
        glyph_size: [to_u16_saturating(rect.w), to_u16_saturating(rect.h)],
        bearing: [0, 0],
        grid_pos: [to_u16_saturating(rect.x), to_u16_saturating(rect.y)],
        color,
        flags: CellInstance::FLAG_DIVIDER,
    }
}

pub(super) fn to_u16_saturating(value: u32) -> u16 {
    value.min(u32::from(u16::MAX)) as u16
}

/// Full (always-rebuild-every-row) instance build, used directly by unit
/// tests that exercise the per-cell/per-glyph logic in isolation and as the
/// reference path `PaneRenderCache`'s per-row patching must stay
/// output-identical to (AC-WP4-03). `Renderer::rebuild_panes` does not call
/// this — it drives [`rebuild_row_instances`] per pane through
/// [`update_pane_cache`] instead, so unchanged rows can be skipped.
/// `cfg(test)`-only: nothing in the non-test build calls it anymore.
#[cfg(test)]
pub(super) fn rebuild_cell_instances(
    instances: &mut Vec<CellInstance>,
    snap: &FrameSnapshot,
    font: &mut FontGrid,
    theme: &Theme,
    target_format_is_srgb: bool,
) -> ([f32; 4], (f32, f32)) {
    let metrics = font.metrics();
    let clear_color = surface_output_rgba(
        theme.default_bg_with_colors(&snap.colors),
        target_format_is_srgb,
    );

    let mut bg_rows = Vec::with_capacity(snap.rows.len());
    let mut glyph_rows = Vec::with_capacity(snap.rows.len());
    let mut deco_rows = Vec::with_capacity(snap.rows.len());
    let mut scratch = RowBuildScratch::default();
    for (row_idx, row) in snap.rows.iter().enumerate() {
        let mut bg = Vec::new();
        let mut glyph = Vec::new();
        let mut deco = Vec::new();
        rebuild_row_instances(
            row_idx as u16,
            row,
            snap,
            font,
            theme,
            target_format_is_srgb,
            metrics,
            &mut scratch,
            RowInstanceBuffers {
                bg: &mut bg,
                glyph: &mut glyph,
                decoration: &mut deco,
            },
        );
        bg_rows.push(bg);
        glyph_rows.push(glyph);
        deco_rows.push(deco);
    }

    instances.clear();
    flatten_row_segments(instances, &bg_rows, &glyph_rows, &deco_rows);
    append_preedit_instances(instances, snap, font, theme, target_format_is_srgb, metrics);
    append_search_prompt_instances(instances, snap, font, theme, target_format_is_srgb, metrics);
    append_copy_mode_badge_instances(instances, snap, font, theme, target_format_is_srgb, metrics);
    append_zoom_badge_instances(instances, snap, font, theme, target_format_is_srgb, metrics);
    push_cursor_glide(instances, snap, theme, metrics, target_format_is_srgb);
    append_command_palette_instances(instances, snap, font, theme, target_format_is_srgb, metrics);
    append_confirm_dialog_instances(instances, snap, font, theme, target_format_is_srgb, metrics);

    (clear_color, (metrics.cell_w, metrics.cell_h))
}

/// Per-row working memory [`rebuild_row_instances`] refills for every row it
/// builds. One instance lives on the `Renderer` and is threaded through
/// [`update_pane_cache`], so the intermediate segmentation / highlight /
/// run buffers are allocated once and reused instead of being rebuilt from
/// zero capacity for each dirty row.
#[derive(Default)]
pub(super) struct RowBuildScratch {
    segment_cells: Vec<SegmentCell>,
    runs: RunPool,
    highlights: Vec<CellHighlight>,
}

/// The three parallel output bands [`rebuild_row_instances`] fills in place,
/// grouped into one param so the caller's `PaneRenderCache` row slots (or a
/// scratch `Vec` in tests) pass as a single unit instead of three positional
/// `&mut Vec` args.
pub(super) struct RowInstanceBuffers<'a> {
    pub(super) bg: &'a mut Vec<CellInstance>,
    pub(super) glyph: &'a mut Vec<CellInstance>,
    pub(super) decoration: &'a mut Vec<CellInstance>,
}

fn projected_copy_cursor(snap: &FrameSnapshot, rows: usize) -> Option<(u16, u16)> {
    snap.copy_cursor.and_then(|point| {
        point
            .y
            .checked_sub(snap.row_base)
            .and_then(|y| (y < rows).then_some((point.x, y as u16)))
    })
}

/// Build one row's background / glyph / decoration instance segments. Pure
/// function of `(y, row, snap, ...)` — no cross-row state — which is what
/// makes per-row caching in [`PaneRenderCache`] safe: a clean row's segments
/// from a previous frame are byte-identical to what this function would
/// produce again, because nothing here reaches outside the row.
///
/// Genuine 8-way arity, not accidental sprawl: 5 read-only rendering inputs
/// plus the row index, plus one grouped in/out param standing in for the
/// pass's 3 independent output bands (`RowInstanceBuffers`).
#[allow(clippy::too_many_arguments)]
pub(super) fn rebuild_row_instances(
    y: u16,
    row: &Row,
    snap: &FrameSnapshot,
    font: &mut FontGrid,
    theme: &Theme,
    target_format_is_srgb: bool,
    metrics: Metrics,
    scratch: &mut RowBuildScratch,
    out: RowInstanceBuffers<'_>,
) {
    // In/out Vec params (not return-by-value): the caller owns the
    // allocation across frames (`PaneRenderCache`'s per-row slots), so a
    // dirty row reuses last frame's capacity instead of starting every
    // rebuild from a fresh zero-capacity `Vec`.
    let RowInstanceBuffers {
        bg: bg_instances,
        glyph: glyph_instances,
        decoration: decoration_instances,
    } = out;
    bg_instances.clear();
    glyph_instances.clear();
    decoration_instances.clear();
    let RowBuildScratch {
        segment_cells,
        runs,
        highlights,
    } = scratch;
    segment_cells.clear();

    // Cursor shape only depends on pane-wide snapshot state (position,
    // DECSCUSR style, focus, blink phase), so it is resolved once per row
    // rather than recomputed per cell.
    let copy_cursor = projected_copy_cursor(snap, usize::from(snap.rows_n));
    let cursor_visual = if snap.copy_cursor.is_some() {
        CursorVisual::None
    } else {
        cursor_visual_for(snap, theme)
    };
    let cursor_shape = CursorShapeMetrics::new(theme, metrics, 1);
    let cursor_block_full_cell = cursor_shape.is_full_cell(metrics);
    let row_highlights = RowHighlights::new(snap, y, row.cells.len(), highlights);
    // Restored-record gutter (`scrollback-persist` spec §5): this row's
    // session-absolute index falls inside a persisted-snapshot range the
    // caller restored, so column 0 gets an extra marker quad below — unless
    // selection/search/cursor already own that cell's background (checked
    // per-cell, since those apply to column 0 like any other column).
    let record_row_hit = snap
        .record_rows
        .as_ref()
        .is_some_and(|range| range.contains(&(snap.abs_row_base + usize::from(y))));

    // Cells past the watermark are default blanks. Without a highlight, cursor,
    // gutter or link range on this row, each one draws nothing and feeds the same
    // cell to segmentation, so the first of them stands for the rest.
    let blank_tail = row_highlights.cells.is_none()
        && snap.cursor.y != y
        && copy_cursor.is_none_or(|(_, cursor_y)| cursor_y != y)
        && !record_row_hit
        && !matches!(
            snap.hover_link,
            Some(HoverLink::Range { y_start, y_end, .. }) if (y_start..=y_end).contains(&y)
        );
    let walked = if blank_tail {
        (row.occupied() + 1).min(row.cells.len())
    } else {
        row.cells.len()
    };

    // `minimum-contrast` adjustment is a pure function of (fg, bg), and a run
    // of cells shares both, so the row reuses the last pair's answer. At the
    // default floor the adjustment is the identity, so it is skipped outright.
    let contrast_active = theme.contrast_floor_active();
    let mut last_contrast: Option<(noa_core::Rgb, noa_core::Rgb, noa_core::Rgb)> = None;
    for (col_idx, cell) in row.cells[..walked].iter().enumerate() {
        let x = col_idx as u16;
        let highlight = row_highlights.get(col_idx);
        let selected = highlight.selected;
        let active_search = highlight.active_search;
        let search_match = highlight.search_match;
        let wide = cell.attrs.contains(CellAttrs::WIDE);
        let wide_spacer = cell.attrs.contains(CellAttrs::WIDE_SPACER);
        let cursor_here =
            cursor_visual != CursorVisual::None && snap.cursor.x == x && snap.cursor.y == y;
        let copy_cursor_here = copy_cursor == Some((x, y));
        // A wide glyph's spacer joins the block fill when the cursor sits on
        // its lead, so the inverted glyph's right half lands on cursor-colored
        // background instead of splitting visually at the cell boundary.
        let cursor_on_lead = cursor_visual != CursorVisual::None
            && wide_spacer
            && snap.cursor.y == y
            && snap.cursor.x.saturating_add(1) == x;
        // Only the block styles fill the cell and invert the glyph — bar,
        // underline, and the unfocused hollow outline are separate
        // decoration-pass overlays that leave the glyph's own colors alone
        // (REQ-CURSOR-2/3/4).
        let cursor_block_fill =
            (cursor_here || cursor_on_lead) && cursor_visual == CursorVisual::Block;

        let inverse = cell.attrs.contains(CellAttrs::INVERSE);
        let normal_fg_rgb = theme.resolve_rgb_with_colors(cell.fg, true, &snap.colors);
        let normal_bg_rgb = theme.resolve_rgb_with_colors(cell.bg, false, &snap.colors);
        let (cell_bg_rgb, cell_text_rgb) = if inverse {
            (normal_fg_rgb, normal_bg_rgb)
        } else {
            (normal_bg_rgb, normal_fg_rgb)
        };
        let (under_bg_rgb, under_text_rgb) = if selected {
            (theme.selection_bg, theme.selection_fg)
        } else if active_search {
            (theme.active_search_bg, theme.active_search_fg)
        } else if search_match {
            (theme.search_bg, theme.search_fg)
        } else {
            (cell_bg_rgb, cell_text_rgb)
        };
        let block_colors =
            cursor_block_fill.then(|| cursor_colors(theme, snap, cell_text_rgb, cell_bg_rgb));
        let (bg_rgb, text_base_rgb) = match block_colors {
            Some(colors) if cursor_block_full_cell => (colors.fill, colors.text),
            Some(colors) => (under_bg_rgb, colors.text),
            None => (under_bg_rgb, under_text_rgb),
        };

        // Background quad: skip when it's the plain default bg (the
        // clear color already fills that), unless inverted.
        let bg_is_default = matches!(cell.bg, Color::Default) && !inverse;
        let full_cell_cursor = cursor_block_fill && cursor_block_full_cell;
        if full_cell_cursor || selected || active_search || search_match || !bg_is_default {
            let bg = surface_output_rgb(bg_rgb, target_format_is_srgb);
            bg_instances.push(CellInstance {
                glyph_pos: [0, 0],
                glyph_size: [0, 0],
                bearing: [0, 0],
                grid_pos: [x, y],
                color: to_u8_color(bg),
                flags: if full_cell_cursor {
                    CellInstance::FLAG_CURSOR
                } else {
                    0
                },
            });
        }
        if let Some(colors) = block_colors.filter(|_| !cursor_block_full_cell) {
            push_cursor_decorations(
                bg_instances,
                DecorationCell {
                    grid_x: x,
                    grid_y: y,
                    color: to_u8_color(surface_output_rgb(colors.fill, target_format_is_srgb)),
                },
                CursorVisual::Block,
                cursor_shape,
            );
        }

        // Restored-record gutter: one extra opaque quad at column 0, layered
        // on top of the cell's own background quad above (the bg pass draws
        // in push order, so a later instance wins the pixel) but never over
        // selection/search-match/cursor, which already won this cell's
        // background above and must stay as the user sees them. The glyph
        // pass runs entirely after every pane's bg pass, so this never hides
        // the column-0 glyph.
        if x == 0
            && record_row_hit
            && !(cursor_block_fill || selected || active_search || search_match)
        {
            let gutter = surface_output_rgb(theme.record_gutter(), target_format_is_srgb);
            bg_instances.push(CellInstance {
                glyph_pos: [0, 0],
                glyph_size: [0, 0],
                bearing: [0, 0],
                grid_pos: [0, y],
                color: to_u8_color(gutter),
                flags: 0,
            });
        }

        let mut text_rgb = match last_contrast {
            _ if !contrast_active => text_base_rgb,
            Some((fg, bg, adjusted)) if fg == text_base_rgb && bg == bg_rgb => adjusted,
            _ => {
                let adjusted = theme.contrast_adjusted_fg(text_base_rgb, bg_rgb);
                last_contrast = Some((text_base_rgb, bg_rgb, adjusted));
                adjusted
            }
        };
        // SGR 2 (faint/dim): render the ink at half opacity over its own
        // background, i.e. `(fg + bg) / 2`. This matches Ghostty's `native`
        // dim — measured against Ghostty on the same display, a faint white
        // glyph core resolved to `(248+33)/2 ≈ 141` (exactly a 0.5 blend
        // toward the terminal bg). Without this, noa left faint text at full
        // intensity, so dimmed secondary UI text (e.g. a statusline's muted
        // labels) read brighter than Ghostty.
        if cell.attrs.contains(CellAttrs::FAINT) {
            text_rgb = crate::blend(text_rgb, bg_rgb, 0.5);
        }
        let text_color = surface_output_rgb(text_rgb, target_format_is_srgb);

        let invisible = cell.attrs.contains(CellAttrs::INVISIBLE);
        // Decorations span the glyph's full footprint: a wide lead emits
        // 2-cell-wide rects and its spacer emits none.
        let deco_span: u16 = if wide { 2 } else { 1 };
        if !invisible && !wide_spacer {
            let decoration_color = if let Some(color) = cell.underline_color {
                let underline = theme.resolve_rgb_with_colors(color, true, &snap.colors);
                surface_output_rgb(
                    theme.contrast_adjusted_fg(underline, bg_rgb),
                    target_format_is_srgb,
                )
            } else {
                text_color
            };
            push_cell_decorations(
                decoration_instances,
                x,
                y,
                cell.attrs,
                to_u8_color(decoration_color),
                metrics,
                deco_span,
            );
            if is_hover_link_cell(snap, cell, x, y) {
                push_hover_link_underline(
                    decoration_instances,
                    x,
                    y,
                    to_u8_color(text_color),
                    metrics,
                    deco_span,
                );
            }
        }

        // Bar / underline / hollow-outline cursor shapes render as extra
        // decoration-pass rects layered on top of the cell's own content
        // (independent of the cell's own INVISIBLE/WIDE_SPACER attrs —
        // the cursor is a UI overlay, not part of the cell's own ink).
        if cursor_here && cursor_visual != CursorVisual::Block {
            let fill = cursor_colors(theme, snap, text_base_rgb, bg_rgb).fill;
            push_cursor_decorations(
                decoration_instances,
                DecorationCell {
                    grid_x: x,
                    grid_y: y,
                    color: to_u8_color(surface_output_rgb(fill, target_format_is_srgb)),
                },
                cursor_visual,
                CursorShapeMetrics::new(theme, metrics, deco_span),
            );
        }
        if copy_cursor_here {
            let fill =
                theme.contrast_adjusted_fg(snap.colors.cursor().unwrap_or(text_base_rgb), bg_rgb);
            push_cursor_decorations(
                decoration_instances,
                DecorationCell {
                    grid_x: x,
                    grid_y: y,
                    color: to_u8_color(surface_output_rgb(fill, target_format_is_srgb)),
                },
                CursorVisual::Hollow,
                CursorShapeMetrics::copy_mode(metrics, deco_span),
            );
        }

        // WP2 (REQ-SHAPE-1/4/6): feed this cell into the row's
        // shape-run segmentation instead of rasterizing it inline here.
        // Invisible cells are forced blank so shaping never produces
        // ink for them (mirrors the old `!invisible` glyph-skip check);
        // a plain blank/wide-spacer cell needs no special-casing here
        // because it naturally rasterizes to an empty glyph, filtered
        // out in `emit_run_glyph_instances`. A Kitty Unicode placeholder
        // cell (`U+10EEEE` + row/column diacritics) is likewise blanked:
        // the image layer draws its image piece, so the placeholder scalar
        // and its diacritics must never rasterize as text.
        let placeholder = cell.ch == PLACEHOLDER;
        let (shape_ch, shape_combining) = if invisible || placeholder {
            (' ', Vec::new())
        } else {
            (cell.ch, cell.combining().chars().collect())
        };
        segment_cells.push(SegmentCell {
            ch: shape_ch,
            combining: shape_combining,
            span: if cell.attrs.contains(CellAttrs::WIDE) {
                2
            } else {
                1
            },
            bold: cell.attrs.contains(CellAttrs::BOLD),
            italic: cell.attrs.contains(CellAttrs::ITALIC),
            selected,
            active_search,
            search_match,
            cursor: cursor_block_fill,
            color: to_u8_color(text_color),
        });
    }
    if let Some(blank) = segment_cells.last().filter(|_| walked < row.cells.len()) {
        let blank = blank.clone();
        segment_cells.resize(row.cells.len(), blank);
    }

    // REQ-SHAPE-1/6: shape this row's runs and emit glyph instances from
    // the SHAPED GLYPH list, not per source cell (FM-04) — see
    // `emit_run_glyph_instances`. A ligature therefore naturally
    // collapses to one instance at its cluster-start cell (the cells it
    // covers get no glyph instance at all), and a combining mark
    // becomes an extra instance anchored at its base cell, positioned
    // by its own shaped offset instead of an independent per-char pen
    // bearing (REQ-SHAPE-4).
    segment_row_into(font, segment_cells, runs);
    for run in runs.runs() {
        let shaped = font.shape_run(&run.cells);
        emit_run_glyph_instances(glyph_instances, font, run, &shaped, y, metrics);
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct CellHighlight {
    selected: bool,
    active_search: bool,
    search_match: bool,
}

pub(super) struct RowHighlights<'a> {
    cells: Option<&'a [CellHighlight]>,
}

impl<'a> RowHighlights<'a> {
    fn new(snap: &FrameSnapshot, y: u16, cols: usize, buf: &'a mut Vec<CellHighlight>) -> Self {
        if cols == 0 || (snap.selection.is_none() && snap.search.matches().is_empty()) {
            return Self { cells: None };
        }

        buf.clear();
        buf.resize(cols, CellHighlight::default());
        let cells = buf.as_mut_slice();

        let storage_y = snap.row_base + y as usize;
        if let Some((start_x, end_x)) = selection_row_span(snap.selection, storage_y) {
            mark_highlight_span(cells, start_x, end_x, |cell| {
                cell.selected = true;
            });
        }

        let active = snap.search.active_match();
        for search_match in snap.search.matches_on_row(storage_y) {
            let start_x = if storage_y == search_match.start.y {
                search_match.start.x
            } else {
                0
            };
            let end_x = if storage_y == search_match.end.y {
                search_match.end.x
            } else {
                u16::MAX
            };
            mark_highlight_span(cells, start_x, end_x, |cell| {
                cell.search_match = true;
                cell.active_search |= active == Some(*search_match);
            });
        }

        Self { cells: Some(cells) }
    }

    fn get(&self, idx: usize) -> CellHighlight {
        self.cells
            .and_then(|cells| cells.get(idx))
            .copied()
            .unwrap_or_default()
    }
}

/// The columns `selection` covers on storage row `storage_y` (`end_x` is
/// `u16::MAX` when it runs on to the next row). This span is the only way a
/// selection reaches a row's instances, so a row whose span is unchanged
/// needs no rebuild when the selection moves (see [`update_pane_cache`]).
pub(super) fn selection_row_span(
    selection: Option<Selection>,
    storage_y: usize,
) -> Option<(u16, u16)> {
    let (start, end) = selection?.normalized();
    if storage_y < start.y || end.y < storage_y {
        return None;
    }
    let start_x = if storage_y == start.y { start.x } else { 0 };
    let end_x = if storage_y == end.y { end.x } else { u16::MAX };
    Some((start_x, end_x))
}

pub(super) fn mark_highlight_span(
    cells: &mut [CellHighlight],
    start_x: u16,
    end_x: u16,
    mut mark: impl FnMut(&mut CellHighlight),
) {
    let Some(max_x) = cells.len().checked_sub(1) else {
        return;
    };
    let start = usize::from(start_x).min(max_x);
    let end = usize::from(end_x).min(max_x);
    if start > end {
        return;
    }
    for cell in &mut cells[start..=end] {
        mark(cell);
    }
}

/// Concatenate row-indexed bg/glyph/decoration segments in the GLOBAL
/// bg-then-glyph-then-decoration order every row depends on (FM-12): a
/// glyph descender from row `r` can overflow into row `r+1`'s space and
/// must blend OVER row `r+1`'s background, which only holds if EVERY row's
/// bg instance precedes EVERY row's glyph instance in the flattened list.
/// Grouping instances per-row (`[row0: bg,glyph,deco, row1: ...]`) would
/// break this and is NOT a valid alternative here.
pub(super) fn flatten_row_segments(
    instances: &mut Vec<CellInstance>,
    bg_rows: &[Vec<CellInstance>],
    glyph_rows: &[Vec<CellInstance>],
    deco_rows: &[Vec<CellInstance>],
) {
    for row in bg_rows {
        instances.extend_from_slice(row);
    }
    for row in glyph_rows {
        instances.extend_from_slice(row);
    }
    for row in deco_rows {
        instances.extend_from_slice(row);
    }
}

/// Result of [`update_pane_cache`]: the pane's clear color, cell size, how
/// many rows were regenerated, and the two z-band boundary offsets (relative to
/// the pane's appended instance range) the image layer interleaves at.
pub(super) struct PaneRebuild {
    pub(super) clear_color: [f32; 4],
    pub(super) cell_size: (f32, f32),
    pub(super) rows_rebuilt: u64,
    /// The retained cell bands were written on at least one pass.
    pub(super) cells_changed: bool,
    /// Number of background instances (offset where band 0 → band 1 splits).
    pub(super) bg_len: u32,
    /// Number of background + glyph + decoration instances, i.e. the offset
    /// where the pane's UI-overlay instances begin (band 1 → band 2 split).
    pub(super) text_len: u32,
    /// `false` when the eviction-retry loop gave up: some instances may
    /// reference reclaimed atlas rectangles, so this frame must not be the
    /// last one drawn (the renderer surfaces it via
    /// [`super::Renderer::needs_follow_up_frame`]).
    pub(super) stable: bool,
}

/// Full-copy adapter for the existing atlas/cache test oracles.
#[cfg(test)]
pub(super) fn rebuild_pane_cached(
    cache: &mut PaneRenderCache,
    instances: &mut Vec<CellInstance>,
    snap: &FrameSnapshot,
    font: &mut FontGrid,
    theme: &Theme,
    target_format_is_srgb: bool,
) -> PaneRebuild {
    let mut scratch = RowBuildScratch::default();
    let result = update_pane_cache(
        cache,
        snap,
        font,
        theme,
        target_format_is_srgb,
        &mut scratch,
    );
    instances.extend_from_slice(&cache.flat);
    instances.extend_from_slice(&cache.overlays);
    result
}

/// Rebuild dirty rows and the pane's small UI overlay separately. Keeping
/// the cell bands in the pane cache lets the renderer leave an unchanged
/// pane's CPU/GPU instance range untouched.
pub(super) fn update_pane_cache(
    cache: &mut PaneRenderCache,
    snap: &FrameSnapshot,
    font: &mut FontGrid,
    theme: &Theme,
    target_format_is_srgb: bool,
    scratch: &mut RowBuildScratch,
) -> PaneRebuild {
    let metrics = font.metrics();
    let clear_color = surface_output_rgba(
        theme.default_bg_with_colors(&snap.colors),
        target_format_is_srgb,
    );
    let cell_size = (metrics.cell_w, metrics.cell_h);

    // Compare-then-clone: the cached key is checked field-by-field against
    // the snapshot (cheap-to-diverge scalars first), and a fresh key — whose
    // colors/theme/search members are real clones — is built only when
    // something actually changed. On the steady-state frame nothing is
    // cloned at all.
    let atlas_identity = font.atlas_identity();
    // Shared with `Renderer::pane_rebuild_would_be_full`'s read-only
    // prediction of this same decision (see `super::frame_invalidation_key_matches`'s
    // doc comment) — kept as one function so the two can never drift apart.
    let key_fields_match = |k: &FrameInvalidationKey, atlas_gen: u64| {
        super::frame_invalidation_key_matches(k, snap, theme, cell_size, atlas_identity, atlas_gen)
    };

    let rows = snap.rows.len();
    let new_cursor = CursorCacheKey {
        shell_x: snap.cursor.x,
        shell_y: snap.cursor.y,
        shell_visible: snap.cursor.visible,
        shell_style: snap.cursor.style,
        focused: snap.focused,
        blink_visible: snap.cursor_blink_visible,
        gliding: snap.cursor_glide.is_some(),
        copy_mode_active: snap.copy_cursor.is_some(),
        copy_cursor: projected_copy_cursor(snap, rows),
    };
    let mut rows_rebuilt: u64 = 0;
    let mut cells_changed = false;
    let mut bg_len = 0;
    let mut glyph_len = 0;
    let mut deco_len = 0;
    let mut stable = false;

    // Scroll fast path (see `FrameSnapshot::scroll_shift`): when the only
    // pane-wide change since the cached frame is the viewport sliding down
    // `scroll_shift` rows over immutable content — absolute base advanced by
    // exactly that amount, storage base too (no scrollback eviction, so
    // selection/search highlights translate with the content), and every
    // other invalidation trigger unchanged — translate the cached row
    // segments up by `scroll_shift` and patch their baked y coordinate
    // instead of rebuilding the whole pane. Rows that slid into view at the
    // bottom, plus the cursor's old/new rows (a baked cursor overlay does
    // not translate with content), are re-dirtied inside the pass loop.
    let mut shifted_in = 0usize;
    let mut cursor_rows_after_shift: [Option<usize>; 4] = [None, None, None, None];
    if snap.scroll_shift > 0
        && snap.scroll_shift < rows
        && cache.bg.len() == rows
        && cache
            .prev_row_base
            .is_some_and(|base| base + snap.scroll_shift == snap.row_base)
        && cache.key.as_ref().is_some_and(|prev_key| {
            prev_key.abs_row_base + snap.scroll_shift == snap.abs_row_base
                && key_fields_match(prev_key, font.atlas_eviction_generation())
        })
    {
        let shift = snap.scroll_shift;
        for band in [&mut cache.bg, &mut cache.glyph, &mut cache.deco] {
            band.rotate_left(shift);
            for row in band[rows - shift..].iter_mut() {
                row.clear();
            }
            for (row_idx, row) in band[..rows - shift].iter_mut().enumerate() {
                for inst in row.iter_mut() {
                    inst.grid_pos[1] = row_idx as u16;
                }
            }
        }
        if let Some(key) = cache.key.as_mut() {
            key.abs_row_base = snap.abs_row_base;
        }
        shifted_in = shift;
        cursor_rows_after_shift = [
            cache
                .prev_cursor
                .map(|prev| (prev.shell_y as usize).saturating_sub(shift)),
            Some(new_cursor.shell_y as usize),
            cache.prev_cursor.and_then(|prev| {
                prev.copy_cursor
                    .and_then(|(_, y)| usize::from(y).checked_sub(shift))
            }),
            new_cursor.copy_cursor.map(|(_, y)| usize::from(y)),
        ];
    }

    for _pass in 0..MAX_ATLAS_EVICTION_REBUILD_PASSES {
        let eviction_before = font.atlas_eviction_generation();

        // Any pane-wide trigger bundled in `FrameInvalidationKey` differing
        // from the cached previous-frame key forces every row dirty. A pane's
        // first frame (`cache.key` still `None`) is also a full rebuild. A
        // recorded scroll whose translation fast path did not apply must also
        // rebuild: a pinned viewport can keep the same absolute base while a
        // dirty live row becomes an immutable, clean history row.
        // A selection change alone is not pane-wide: the previous selection
        // is kept here and only rows whose selected span changed are dirtied
        // below (`selection_row_span`), so dragging a selection rebuilds the
        // row or two it moved across instead of the whole pane.
        let mut selection_moved_from = None;
        let full = cache.bg.len() != rows
            || (snap.scroll_shift > 0 && shifted_in == 0)
            || !cache.key.as_ref().is_some_and(|k| {
                let matches = k.abs_row_base == snap.abs_row_base
                    && super::frame_invalidation_key_matches_except_selection(
                        k,
                        snap,
                        theme,
                        cell_size,
                        atlas_identity,
                        eviction_before,
                    )
                    && super::selection_change_is_row_local(k, cache.prev_row_base, snap);
                if matches && k.selection != snap.selection {
                    selection_moved_from = Some(k.selection);
                }
                matches
            });

        let mut dirty: Vec<bool> = if full {
            vec![true; rows]
        } else {
            snap.row_dirty.clone()
        };

        if let Some(previous) = selection_moved_from {
            for (y, slot) in dirty.iter_mut().enumerate() {
                let storage_y = snap.row_base + y;
                if selection_row_span(previous, storage_y)
                    != selection_row_span(snap.selection, storage_y)
                {
                    *slot = true;
                }
            }
        }

        // Narrower than the pane-wide triggers: a change to the cursor's
        // position or its rendered shape (movement, DECSCUSR style, focus, or
        // blink phase) dirties EXACTLY the two affected rows, not the whole
        // pane.
        if !full
            && let Some(prev) = cache.prev_cursor
            && prev != new_cursor
        {
            if let Some(slot) = dirty.get_mut(prev.shell_y as usize) {
                *slot = true;
            }
            if let Some(slot) = dirty.get_mut(new_cursor.shell_y as usize) {
                *slot = true;
            }
            if let Some((_, y)) = prev.copy_cursor
                && let Some(slot) = dirty.get_mut(y as usize)
            {
                *slot = true;
            }
            if let Some((_, y)) = new_cursor.copy_cursor
                && let Some(slot) = dirty.get_mut(y as usize)
            {
                *slot = true;
            }
        }

        if !full && shifted_in > 0 {
            for slot in dirty[rows - shifted_in..].iter_mut() {
                *slot = true;
            }
            for row in cursor_rows_after_shift.into_iter().flatten() {
                if let Some(slot) = dirty.get_mut(row) {
                    *slot = true;
                }
            }
        }

        // A full rebuild invalidates every row's CONTENT, not its storage:
        // keep each row slot's capacity (every row is rebuilt below, and
        // `rebuild_row_instances` clears the slot first) so a selection
        // change or theme swap does not free and re-grow every row buffer.
        // Only a row-count change touches the outer vectors.
        if full {
            cache.bg.resize_with(rows, Vec::new);
            cache.glyph.resize_with(rows, Vec::new);
            cache.deco.resize_with(rows, Vec::new);
            cache.flat.clear();
        }

        let mut rebuilt_rows_this_pass = 0_u64;
        for (row_idx, row) in snap.rows.iter().enumerate() {
            if dirty.get(row_idx).copied().unwrap_or(true) {
                rebuild_row_instances(
                    row_idx as u16,
                    row,
                    snap,
                    font,
                    theme,
                    target_format_is_srgb,
                    metrics,
                    scratch,
                    RowInstanceBuffers {
                        bg: &mut cache.bg[row_idx],
                        glyph: &mut cache.glyph[row_idx],
                        decoration: &mut cache.deco[row_idx],
                    },
                );
                rows_rebuilt += 1;
                rebuilt_rows_this_pass += 1;
            }
        }

        bg_len = cache.bg.iter().map(|row| row.len() as u32).sum();
        glyph_len = cache.glyph.iter().map(|row| row.len() as u32).sum();
        deco_len = cache.deco.iter().map(|row| row.len() as u32).sum();

        if full || rebuilt_rows_this_pass > 0 || cache.flat.is_empty() {
            cache.flat.clear();
            flatten_row_segments(&mut cache.flat, &cache.bg, &cache.glyph, &cache.deco);
            cells_changed = true;
        }

        cache.overlays.clear();
        let instances = &mut cache.overlays;
        append_preedit_instances(instances, snap, font, theme, target_format_is_srgb, metrics);
        append_search_prompt_instances(
            instances,
            snap,
            font,
            theme,
            target_format_is_srgb,
            metrics,
        );
        append_copy_mode_badge_instances(
            instances,
            snap,
            font,
            theme,
            target_format_is_srgb,
            metrics,
        );
        append_zoom_badge_instances(instances, snap, font, theme, target_format_is_srgb, metrics);
        push_cursor_glide(instances, snap, theme, metrics, target_format_is_srgb);
        append_command_palette_instances(
            instances,
            snap,
            font,
            theme,
            target_format_is_srgb,
            metrics,
        );
        append_confirm_dialog_instances(
            instances,
            snap,
            font,
            theme,
            target_format_is_srgb,
            metrics,
        );

        let eviction_after = font.atlas_eviction_generation();
        if eviction_after == eviction_before {
            stable = true;
            break;
        }

        // A glyph eviction can make any row-cache segment from before the
        // eviction sample a now-reused atlas rectangle. Force the next pass
        // through the full rebuild path against the updated epoch.
        cache.key = None;
    }

    if !stable {
        log::warn!(
            "glyph atlas kept evicting across {MAX_ATLAS_EVICTION_REBUILD_PASSES} rebuild passes; row cache may be unstable"
        );
        cache.key = None;
    }

    if stable {
        // `stable` guarantees the atlas generation did not move during the
        // final pass, so this generation matches the built row segments.
        let final_gen = font.atlas_eviction_generation();
        let key_current = cache
            .key
            .as_ref()
            .is_some_and(|k| k.abs_row_base == snap.abs_row_base && key_fields_match(k, final_gen));
        if !key_current
            && let Some(key) = cache.key.as_mut().filter(|k| {
                k.abs_row_base == snap.abs_row_base
                    && super::frame_invalidation_key_matches_except_selection(
                        k,
                        snap,
                        theme,
                        cell_size,
                        atlas_identity,
                        final_gen,
                    )
            })
        {
            // Only the selection moved: update it in place rather than
            // cloning the colors/theme/search into a fresh key.
            key.selection = snap.selection;
        } else if !key_current {
            cache.key = Some(FrameInvalidationKey {
                abs_row_base: snap.abs_row_base,
                active_is_alt: snap.active_is_alt,
                cols: snap.cols,
                rows: snap.rows_n,
                colors: snap.colors.clone(),
                theme: theme.clone(),
                selection: snap.selection,
                search: snap.search.clone(),
                cell_size,
                hover_link: snap.hover_link,
                record_rows: snap.record_rows.clone(),
                atlas_identity,
                atlas_eviction_generation: final_gen,
            });
        }
    }
    cache.prev_cursor = Some(new_cursor);
    cache.prev_row_base = Some(snap.row_base);

    PaneRebuild {
        clear_color,
        cell_size,
        rows_rebuilt,
        cells_changed,
        bg_len,
        text_len: bg_len + glyph_len + deco_len,
        stable,
    }
}

/// Emit one `CellInstance` per shaped glyph in `shaped` (FM-04 structural
/// mitigation: iterate the shaped-glyph list, never ask a source cell
/// "should I draw a glyph" — there is no per-cell suppressed flag to
/// forget). Each glyph is anchored at `run.start_col + glyph.cluster`: for
/// a ligature that is the cluster-start cell (the cells it covers get no
/// instance at all, since no `ShapedGlyph` in `shaped` carries their
/// cluster index — no double-draw); for a combining mark it is the mark's
/// base cell. Shaped offsets are relative to the advancing pen within that
/// cluster; a cluster with several advancing glyphs shares one fit scale.
pub(super) fn emit_run_glyph_instances(
    glyph_instances: &mut Vec<CellInstance>,
    font: &mut FontGrid,
    run: &ShapeRun,
    shaped: &[ShapedGlyph],
    row: u16,
    metrics: Metrics,
) {
    // A blank stretch asks for one empty glyph over and over.
    let mut last_empty = None;
    let mut remaining = shaped;
    while let Some(first) = remaining.first() {
        let cluster = first.cluster as usize;
        let end = remaining
            .iter()
            .position(|g| g.cluster != first.cluster)
            .unwrap_or(remaining.len());
        let (glyphs, rest) = remaining.split_at(end);
        remaining = rest;
        let (Some(cell), Some(render_info)) =
            (run.cells.get(cluster), run.cell_render.get(cluster))
        else {
            continue;
        };

        // Span (grid columns) the glyph is allotted, so a fallback glyph
        // whose native advance overshoots it gets fit to the span instead
        // of bleeding into the neighbor cell (see
        // `noa_font::raster::rasterize_with_variations`'s doc comment).
        // Take the max of the actual cell footprint (including a wide
        // spacer, even when it belongs to a different run) and the distance
        // to the next distinct cluster
        // (covers multi-cell ligature glyphs when `liga`/`calt` are
        // re-enabled via config — their cluster-start cell is width 1).
        let char_span = usize::from(render_info.span);
        let cluster_span = rest
            .iter()
            .map(|g| g.cluster as usize)
            .find(|&c| c > cluster)
            .unwrap_or(run.cells.len())
            .saturating_sub(cluster)
            .max(1);
        let span = char_span.max(cluster_span).min(u8::MAX as usize) as u8;
        let advance: i64 = glyphs.iter().map(|g| i64::from(g.x_advance)).sum();
        let scale = if glyphs.iter().filter(|g| g.x_advance > 0).count() > 1 {
            (f32::from(span) * metrics.cell_w / (advance.max(1) as f32)).clamp(0.01, 1.0)
        } else {
            1.0
        };
        let mut pen = 0i64;
        for glyph in glyphs {
            let x = ((pen + i64::from(glyph.x_offset)) as f32 * scale).round() as i32;
            pen += i64::from(glyph.x_advance);
            let key = (
                glyph.face_id,
                glyph.glyph_id,
                cell.style,
                span,
                scale.to_bits(),
            );
            if last_empty == Some(key) {
                continue;
            }
            let raster =
                font.raster_shaped_scaled(glyph.face_id, glyph.glyph_id, cell.style, span, scale);
            if raster.atlas_size[0] == 0 || raster.atlas_size[1] == 0 {
                last_empty = Some(key);
                continue;
            }

            let mut flags = CellInstance::FLAG_GLYPH;
            if render_info.cursor {
                flags |= CellInstance::FLAG_CURSOR;
            }
            if raster.color {
                flags |= CellInstance::FLAG_COLOR_GLYPH;
            }

            let base_bearing = glyph_cell_bearing(metrics, raster.bearing);
            let bearing = [
                base_bearing[0].saturating_add(clamp_to_i16(x)),
                base_bearing[1]
                    .saturating_sub(clamp_to_i16((glyph.y_offset as f32 * scale).round() as i32)),
            ];
            let anchor_col = run.start_col.saturating_add(glyph.cluster as u16);

            glyph_instances.push(CellInstance {
                glyph_pos: raster.atlas_pos,
                glyph_size: raster.atlas_size,
                bearing,
                grid_pos: [anchor_col, row],
                color: render_info.color,
                flags,
            });
        }
    }
}

pub(super) fn clamp_to_i16(value: i32) -> i16 {
    value.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
}
