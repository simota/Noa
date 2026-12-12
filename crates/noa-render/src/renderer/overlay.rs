//! Split out of the former monolithic `renderer.rs` — search prompt / command palette / confirm-dialog overlays.
//! Shares the parent module namespace via `use super::*`.

use super::*;

/// Append the open search-prompt overlay (Cmd+F), if any, to `instances`.
/// Deliberately NOT part of [`PaneRenderCache`]'s per-row cache — it is
/// recomputed fresh on every call so a buffer edit always repaints (the
/// per-row cache is keyed on grid content/highlight state, which a prompt
/// keystroke never touches). Appended after every other pane instance so it
/// draws on top of the pane's normal content, one row tall, right-aligned
/// to `snap.cols` at row 0 (REQ: top-right of the focused pane).
pub(super) fn append_search_prompt_instances(
    instances: &mut Vec<CellInstance>,
    snap: &FrameSnapshot,
    font: &mut FontGrid,
    theme: &Theme,
    target_format_is_srgb: bool,
    metrics: Metrics,
) {
    let Some(buffer) = snap.search_prompt.as_deref() else {
        return;
    };
    let cols = snap.cols;
    if cols == 0 {
        return;
    }

    let style = OverlayStyle::from_theme(theme);
    let text =
        search_prompt_display_text(buffer, snap.search_prompt_caret_tail, &snap.search, cols);
    let text_color = to_u8_color(surface_output_rgba(
        style.surface_fg(),
        target_format_is_srgb,
    ));
    let mut cells = search_prompt_segment_cells(&text, text_color);

    // Dim the trailing ` {i}/{n}` counter so it reads as secondary to the
    // query — same muted tone as palette hints. ` no matches` keeps the full
    // text colour: it is the answer, not a detail (SRCH-2). The suffix is
    // narrow, so its column count equals its char count, and it always sits
    // at the very end even after the front-drop clamp below (which only
    // removes leading cells).
    let muted_color = to_u8_color(surface_output_rgba(style.muted_fg(), target_format_is_srgb));
    let suffix_cols = search_prompt_suffix_cols(buffer, &snap.search);
    let suffix_color = if search_prompt_has_no_matches(buffer, &snap.search) {
        text_color
    } else {
        muted_color
    };

    // Second safety clamp: char-level truncation above can still overflow
    // the column count once double-width glyphs expand into a trailing
    // spacer cell. Drop from the front so the TAIL (the query text and the
    // i/n counter) stays visible, matching the buffer-clamp behavior above.
    if cells.len() > cols as usize {
        let excess = cells.len() - cols as usize;
        cells.drain(0..excess);
    }
    let counter_start = cells.len().saturating_sub(suffix_cols);
    for cell in &mut cells[counter_start..] {
        cell.color = suffix_color;
    }
    let x_start = cols - cells.len() as u16;
    append_top_right_band(
        instances,
        &cells,
        x_start,
        &style,
        font,
        target_format_is_srgb,
        metrics,
    );
}

/// Draw `cells` as a one-row band starting at column `x_start` of row 0: the
/// accent-tinted surface (the palette's selected-row tone), a vivid accent
/// bar along its bottom edge, and the glyphs. Shared by the search prompt
/// and the copy-mode badge, the two pane modes that change what keys do.
fn append_top_right_band(
    instances: &mut Vec<CellInstance>,
    cells: &[SegmentCell],
    x_start: u16,
    style: &OverlayStyle,
    font: &mut FontGrid,
    target_format_is_srgb: bool,
    metrics: Metrics,
) {
    // Accent-tinted surface (the palette's selected-row tone) rather than the
    // plain elevated surface: while the prompt is open it owns the keyboard,
    // so it must read as "active input field", not passive chrome.
    let bg_color = to_u8_color(surface_output_rgba(
        style.selected_bg(),
        target_format_is_srgb,
    ));
    for i in 0..cells.len() as u16 {
        instances.push(CellInstance {
            glyph_pos: [0, 0],
            glyph_size: [0, 0],
            bearing: [0, 0],
            grid_pos: [x_start + i, 0],
            color: bg_color,
            flags: 0,
        });
    }

    // A vivid accent bar along the prompt's bottom edge — the same accent
    // language as the palette's selected-row bar — so the open-search state
    // stays visible even when the eye is on the grid below.
    let accent_color = to_u8_color(surface_output_rgba(style.accent(), target_format_is_srgb));
    let bar_thickness = decoration_thickness(metrics).max(2);
    let bar_y = clamp_decoration_y(
        metrics.cell_h - bar_thickness as f32,
        bar_thickness,
        metrics,
    );
    let bar_width = metrics.cell_w.round().max(1.0) as u16;
    for i in 0..cells.len() as u16 {
        instances.push(CellInstance {
            glyph_pos: [0, 0],
            glyph_size: [bar_width, bar_thickness],
            bearing: [0, bar_y],
            grid_pos: [x_start + i, 0],
            color: accent_color,
            flags: CellInstance::FLAG_DECORATION,
        });
    }

    for mut run in segment_row(font, cells) {
        run.start_col += x_start;
        let shaped = font.shape_run(&run.cells);
        emit_run_glyph_instances(instances, font, &run, &shaped, 0, metrics);
    }
}

/// The copy-mode badge's text for a `cols`-wide pane: the mode, that the
/// view no longer follows output, then the keys that act right now (Enter
/// copies only with a selection; Esc clears a selection before it exits).
/// Key hints give way from the end first; the mode and the held output never
/// do, short of the pane being narrower than the mode's own name.
pub fn copy_mode_badge_text(has_selection: bool, cols: u16) -> String {
    let mut segments = vec!["Copy mode", "output held"];
    if has_selection {
        segments.extend(["Enter copy", "Esc clear"]);
    } else {
        segments.push("Esc exit");
    }
    let width = |segments: &[&str]| {
        segments
            .iter()
            .map(|segment| segment.chars().count())
            .sum::<usize>()
            + 3 * segments.len().saturating_sub(1)
            + 2
    };
    while segments.len() > 2 && width(&segments) > usize::from(cols) {
        segments.pop();
    }
    let text = format!(" {} ", segments.join(" \u{00B7} "));
    text.chars().take(usize::from(cols)).collect()
}

/// The copy-mode badge's text and key-hint inks on its band, held at 4.5:1
/// against the band in every theme.
pub fn copy_mode_badge_inks(theme: &Theme) -> (noa_core::Rgb, noa_core::Rgb, noa_core::Rgb) {
    let style = OverlayStyle::from_theme(theme);
    let rgb = |c: [f32; 4]| {
        noa_core::Rgb::new(
            (c[0] * 255.0).round() as u8,
            (c[1] * 255.0).round() as u8,
            (c[2] * 255.0).round() as u8,
        )
    };
    let band = rgb(style.selected_bg());
    let text = crate::theme::ensure_minimum_contrast(rgb(style.surface_fg()), band, 4.5);
    let muted = crate::theme::ensure_minimum_contrast(rgb(style.muted_fg()), band, 4.5);
    (text, muted, band)
}

/// Append the copy-mode badge at the pane's top right while copy mode is on
/// (`snap.copy_cursor`): copy mode pins the view against output and changes
/// what the arrow keys, Enter and Esc do, and its hollow cursor alone reads
/// as a frozen pane. Copy mode and the search prompt never coexist (an
/// overlay ends copy mode, spec copy-mode FR-17), so they share the corner.
pub(super) fn append_copy_mode_badge_instances(
    instances: &mut Vec<CellInstance>,
    snap: &FrameSnapshot,
    font: &mut FontGrid,
    theme: &Theme,
    target_format_is_srgb: bool,
    metrics: Metrics,
) {
    if snap.copy_cursor.is_none() || snap.search_prompt.is_some() || snap.cols == 0 {
        return;
    }
    let style = OverlayStyle::from_theme(theme);
    let (text_ink, muted_ink, _) = copy_mode_badge_inks(theme);
    let ink = |c: noa_core::Rgb| to_u8_color(surface_output_rgba(rgba(c), target_format_is_srgb));
    let text = copy_mode_badge_text(snap.selection.is_some(), snap.cols);
    let mut cells = search_prompt_segment_cells(&text, ink(muted_ink));
    let mode_cols = " Copy mode".chars().count().min(cells.len());
    for cell in &mut cells[..mode_cols] {
        cell.color = ink(text_ink);
        cell.bold = true;
    }
    let x_start = snap.cols - cells.len() as u16;
    append_top_right_band(
        instances,
        &cells,
        x_start,
        &style,
        font,
        target_format_is_srgb,
        metrics,
    );
}

/// The zoom badge's text for a `cols`-wide pane and the columns of its
/// waiting count (start, len), if any: that the pane is zoomed, how many
/// split panes it hides, and how many of those wait on the person. The
/// waiting count never gives way; the word "Zoomed" does first, then the
/// hidden count.
pub fn zoom_badge_text(badge: ZoomBadge, cols: u16) -> (String, Option<(usize, usize)>) {
    let waiting = (badge.waiting > 0).then(|| format!("! {} waiting", badge.waiting));
    let hidden = format!("{} hidden", badge.hidden);
    let candidates = [
        vec!["\u{2922} Zoomed", hidden.as_str()],
        vec!["\u{2922}", hidden.as_str()],
        vec!["\u{2922}"],
    ];
    let compose = |head: &[&str]| {
        let mut segments: Vec<&str> = head.to_vec();
        segments.extend(waiting.as_deref());
        format!(" {} ", segments.join(" \u{00B7} "))
    };
    let text = candidates
        .iter()
        .map(|head| compose(head))
        .find(|text| text_cols(text) <= usize::from(cols))
        .unwrap_or_else(|| compose(&candidates[2]));
    let text: String = text.chars().take(usize::from(cols)).collect();
    let span = waiting.as_deref().and_then(|waiting| {
        let start = text.find(waiting)?;
        Some((text[..start].chars().count(), waiting.chars().count()))
    });
    (text, span)
}

/// Append the zoom badge at the zoomed pane's top right (PANE-3): with the
/// other panes out of sight, it says how many the zoom hides and, bold in
/// the theme's red behind a `!`, how many of them wait on the person. The
/// search prompt and the copy-mode badge own the corner while they show.
pub(super) fn append_zoom_badge_instances(
    instances: &mut Vec<CellInstance>,
    snap: &FrameSnapshot,
    font: &mut FontGrid,
    theme: &Theme,
    target_format_is_srgb: bool,
    metrics: Metrics,
) {
    let Some(badge) = snap.zoom_badge else {
        return;
    };
    if snap.copy_cursor.is_some() || snap.search_prompt.is_some() || snap.cols == 0 {
        return;
    }
    let style = OverlayStyle::from_theme(theme);
    let (text_ink, _, band) = copy_mode_badge_inks(theme);
    let waiting_ink = crate::theme::text_on(theme.palette[1], &[band]);
    let ink = |c: noa_core::Rgb| to_u8_color(surface_output_rgba(rgba(c), target_format_is_srgb));
    let (text, span) = zoom_badge_text(badge, snap.cols);
    let mut cells = search_prompt_segment_cells(&text, ink(text_ink));
    if let Some((start, len)) = span {
        for cell in cells.iter_mut().skip(start).take(len) {
            cell.color = ink(waiting_ink);
            cell.bold = true;
        }
    }
    let x_start = snap.cols - cells.len() as u16;
    append_top_right_band(
        instances,
        &cells,
        x_start,
        &style,
        font,
        target_format_is_srgb,
        metrics,
    );
}

/// Append the inline IME pre-edit (composition) run, if any, to `instances`.
/// Ghostty-style inline composition: the composing glyphs are drawn in place
/// starting at the cursor cell, on the terminal's default background, with an
/// underline spanning the whole run to signal the text is uncommitted (the OS
/// candidate/conversion window is shown separately by the platform layer).
///
/// Recomputed fresh every call (never per-row cached — a composition edit
/// never touches grid content) and appended after the pane's normal content so
/// it draws on top, but before the modal overlays (search prompt / palette /
/// dialog) so those still win. The run is clamped to the pane's right edge:
/// cells that would overflow `snap.cols` are dropped from the TAIL (unlike the
/// right-aligned search prompt, which drops the front). Wide (double-width)
/// composing glyphs consume two columns via the same segment machinery the
/// search prompt uses.
pub(super) fn append_preedit_instances(
    instances: &mut Vec<CellInstance>,
    snap: &FrameSnapshot,
    font: &mut FontGrid,
    theme: &Theme,
    target_format_is_srgb: bool,
    metrics: Metrics,
) {
    let Some(preedit) = snap.preedit.as_ref() else {
        return;
    };
    let cols = snap.cols;
    let y = snap.cursor.y;
    if cols == 0 || preedit.text.is_empty() || snap.cursor.x >= cols {
        return;
    }
    let x_start = snap.cursor.x;
    let available = (cols - x_start) as usize;

    let text_color = to_u8_color(surface_output_rgba(
        theme.resolve_with_colors(Color::Default, true, &snap.colors),
        target_format_is_srgb,
    ));
    let mut cells = search_prompt_segment_cells(&preedit.text, text_color);
    // Clamp to the columns available between the cursor and the pane's right
    // edge, dropping the overflowing tail. A truncation that strands a
    // double-width lead (its blank spacer cut) leaves the lead occupying one
    // drawn column, acceptable for a transient composition preview.
    cells.truncate(available);
    if cells.is_empty() {
        return;
    }

    // Draw the composition on the terminal's default background so it fully
    // masks the underlying grid cells it overlays.
    let bg_color = to_u8_color(surface_output_rgba(
        theme.default_bg_with_colors(&snap.colors),
        target_format_is_srgb,
    ));
    for i in 0..cells.len() as u16 {
        instances.push(CellInstance {
            glyph_pos: [0, 0],
            glyph_size: [0, 0],
            bearing: [0, 0],
            grid_pos: [x_start + i, y],
            color: bg_color,
            flags: 0,
        });
    }

    for mut run in segment_row(font, &cells) {
        run.start_col += x_start;
        let shaped = font.shape_run(&run.cells);
        emit_run_glyph_instances(instances, font, &run, &shaped, y, metrics);
    }

    // Underline the whole run (one full-width rect per drawn column, matching
    // the cell UNDERLINE decoration geometry) — the visual signal that the
    // composition is uncommitted.
    let thickness = decoration_thickness(metrics);
    let width = metrics.cell_w.round().max(1.0) as u16;
    let base_y = underline_y(metrics, thickness, 0.0);
    for i in 0..cells.len() as u16 {
        push_decoration_rect(
            instances,
            DecorationCell {
                grid_x: x_start + i,
                grid_y: y,
                color: text_color,
            },
            DecorationRect::new(0, base_y, width, thickness),
        );
    }
}

/// Append the open command-palette overlay (`cmd+shift+p`), if any, to
/// `instances`. Like the search prompt this is recomputed fresh every call
/// (never per-row cached — a query/selection change never touches grid
/// content), and appended after every other pane instance so it draws on
/// top. Extends the search-prompt pattern to a multi-row block: a query row
/// plus a 12-row window over the ranked entries (title left, keybind-symbol
/// hint right-aligned), anchored near the pane's top, with the selected row
/// raised on a brighter surface behind a 2px accent bar. Emits only row
/// highlights, decorations, and glyph runs — the rounded card backdrop
/// (surface, border, glow) is composited separately by the app via the card
/// pipeline before these instances draw.
pub(super) fn append_command_palette_instances(
    instances: &mut Vec<CellInstance>,
    snap: &FrameSnapshot,
    font: &mut FontGrid,
    theme: &Theme,
    target_format_is_srgb: bool,
    metrics: Metrics,
) {
    let Some(palette) = snap.command_palette.as_ref() else {
        return;
    };
    let Some(layout) = command_palette_layout(palette, snap.cols, snap.rows_n) else {
        return;
    };
    let PaletteLayout {
        x0,
        y0,
        inner,
        offset,
        shown,
        show_empty,
        show_legend,
        block_cols: block_w,
        block_rows,
    } = layout;
    let (inner, x0, y0) = (inner as usize, x0, y0);
    let visible = &palette.rows[offset..offset + shown];

    let style = OverlayStyle::from_theme(theme);
    let color = |c: [f32; 4]| to_u8_color(surface_output_rgba(c, target_format_is_srgb));
    let surface_fg = color(style.surface_fg());
    let muted_fg = color(style.muted_fg());
    let border = color(style.border());
    let accent = color(style.accent());
    let selected_wash = selected_row_wash_color(&style, target_format_is_srgb);

    let counter = palette_counter(palette, visible);

    // Query row content: `> query▏`, or `> ▏placeholder` when empty (G). The
    // thin left-eighth-block caret marks the insertion point.
    let query_is_empty = palette.query.is_empty();
    let caret_at = palette_caret_chars(palette);
    let query_left = if query_is_empty {
        format!("> {PALETTE_CARET}{PALETTE_PLACEHOLDER}")
    } else {
        let mut left = String::from("> ");
        left.extend(palette.query.chars().take(caret_at));
        left.push(PALETTE_CARET);
        left.extend(palette.query.chars().skip(caret_at));
        left
    };

    let has_list = shown > 0 || show_empty;

    // Query row (row 0 of the block).
    let query_text = palette_line(&query_left, counter.as_deref(), inner);
    let query_cols = query_text.chars().count();
    let mut query_fg = vec![surface_fg; query_cols];
    let query_bold = vec![false; query_cols];
    // The ">" prompt and the caret pick up the accent so the input row reads
    // as the palette's focused field.
    if let Some(slot) = query_fg.get_mut(1) {
        *slot = accent;
    }
    let caret_col = 1 + 2 + if query_is_empty { 0 } else { caret_at };
    if let Some(slot) = query_fg.get_mut(caret_col) {
        *slot = accent;
    }
    if query_is_empty {
        // The placeholder after the caret is muted.
        let start = 1 + 2 + 1; // leading pad + "> " + caret
        for slot in query_fg
            .iter_mut()
            .skip(start)
            .take(PALETTE_PLACEHOLDER.chars().count())
        {
            *slot = muted_fg;
        }
    }
    if let Some(counter) = counter.as_deref() {
        let clen = counter.chars().count();
        let start = 1 + inner - clen.min(inner);
        for slot in query_fg.iter_mut().skip(start).take(clen) {
            *slot = muted_fg;
        }
    }
    // `None`: this row's background is the block's own surface color, which
    // the scratch's clear already carries (glassmorphism fix 1) — an
    // additional quad here would just double-apply `overlay_surface_alpha()`
    // on top of the clear for no visual gain (same RGB either way).
    emit_palette_row(
        instances,
        font,
        metrics,
        x0,
        y0,
        None,
        &query_text,
        &query_fg,
        &query_bold,
    );

    // Hairline rule under the query row, separating it from the list (G).
    if has_list {
        let cell_w = metrics.cell_w.round().max(1.0) as u16;
        let cell_h = metrics.cell_h.round().max(1.0) as u16;
        let rule_y = cell_h.saturating_sub(1) as i16;
        for i in 0..block_w {
            push_decoration_rect(
                instances,
                DecorationCell {
                    grid_x: x0 + i,
                    grid_y: y0,
                    color: border,
                },
                DecorationRect::new(0, rule_y, cell_w, 1),
            );
        }
    }

    // List rows begin immediately below the query row.
    let list_y0 = y0 + 1;
    if show_empty {
        let text = palette_line(PALETTE_EMPTY_LABEL, None, inner);
        let fg = vec![muted_fg; text.chars().count()];
        let bold = vec![false; text.chars().count()];
        emit_palette_row(
            instances, font, metrics, x0, list_y0, None, &text, &fg, &bold,
        );
    } else {
        for (i, row) in visible.iter().enumerate() {
            let y = list_y0 + i as u16;
            match row {
                PaletteRow::Header { label } => {
                    // Muted, non-selectable section heading (F).
                    let text = palette_line(label, None, inner);
                    let fg = vec![muted_fg; text.chars().count()];
                    let bold = vec![false; text.chars().count()];
                    emit_palette_row(instances, font, metrics, x0, y, None, &text, &fg, &bold);
                }
                PaletteRow::Entry {
                    title,
                    hint,
                    match_positions,
                    enabled,
                } => {
                    let selected = offset + i == palette.selected;
                    let row_bg = selected.then_some(selected_wash);
                    let text = palette_line(title, hint.as_deref(), inner);
                    let ncols = text.chars().count();
                    let base_fg = if *enabled { surface_fg } else { muted_fg };
                    let mut fg = vec![base_fg; ncols];
                    let mut bold = vec![false; ncols];
                    // Dim the right-aligned keybind hint.
                    let hint_cols = hint.as_deref().map_or(0, |h| h.chars().count());
                    if hint_cols > 0 {
                        let start = 1 + inner - hint_cols.min(inner);
                        for slot in fg.iter_mut().skip(start).take(hint_cols) {
                            *slot = muted_fg;
                        }
                    }
                    // Highlight the query-matched title chars: bold, plus the
                    // accent color on non-selected rows (on the selected row the
                    // accent bar already marks it, so keep the fg readable — C).
                    if *enabled {
                        for &pos in match_positions {
                            let col = pos + 1; // +1 for the leading pad column
                            if col < ncols {
                                bold[col] = true;
                                if !selected {
                                    fg[col] = accent;
                                }
                            }
                        }
                    }
                    emit_palette_row(instances, font, metrics, x0, y, row_bg, &text, &fg, &bold);
                    if selected {
                        // A 2px accent bar at the row's left edge (D).
                        let cell_h = metrics.cell_h.round().max(1.0) as u16;
                        push_decoration_rect(
                            instances,
                            DecorationCell {
                                grid_x: x0,
                                grid_y: y,
                                color: accent,
                            },
                            DecorationRect::new(0, 0, 2, cell_h),
                        );
                    }
                }
            }
        }
    }
    if show_legend {
        let legend = command_palette_legend(palette, inner);
        let text = confirm_line(&legend, inner);
        let fg = vec![muted_fg; text.chars().count()];
        let bold = vec![false; text.chars().count()];
        let y = y0 + block_rows - 1;
        emit_palette_row(instances, font, metrics, x0, y, None, &text, &fg, &bold);
    }
    // No rectangular outline here: the palette's chrome (rounded corners,
    // border, drop shadow) is drawn by the rounded-card composite in `noa-app`
    // (H), which samples this block as a texture. The hairline rule and accent
    // bar above are interior cues that ride along inside the card.
}

/// The query row's position counter, `"{n} / {total}"` (the theme picker's
/// format): which entry is highlighted among all matches. Shown only while
/// the list is windowed, when the highlight alone can't tell how much of the
/// list is off screen.
fn palette_counter(palette: &CommandPaletteSnapshot, visible: &[PaletteRow]) -> Option<String> {
    let is_entry = |row: &&PaletteRow| matches!(row, PaletteRow::Entry { .. });
    let shown_entries = visible.iter().filter(is_entry).count();
    if shown_entries >= palette.total_entries {
        return None;
    }
    let end = (palette.selected + 1).min(palette.rows.len());
    let position = palette.rows[..end].iter().filter(is_entry).count().max(1);
    Some(format!("{position} / {}", palette.total_entries))
}

/// Chars of the query before the caret.
fn palette_caret_chars(palette: &CommandPaletteSnapshot) -> usize {
    let len = palette.query.chars().count();
    palette.query_caret.map_or(len, |caret| caret.min(len))
}

/// The palette's placeholder query text (G) and empty-result label. Module
/// constants so [`command_palette_layout`] and the draw path measure and render
/// exactly the same strings.
const PALETTE_PLACEHOLDER: &str = "Type a command\u{2026}";
const PALETTE_EMPTY_LABEL: &str = "No matching commands. Backspace to edit, Esc to close.";

/// The Return key as the product's key hints name it (the settings card's
/// footer uses the same).
const PALETTE_ENTER_KEY: &str = if cfg!(target_os = "macos") {
    "\u{23ce}"
} else {
    "Enter"
};

/// The palette's key legend, in the footer hints' `key action` format,
/// naming only keys that act now: ↑↓ and Return need an entry to select
/// (Return an enabled one); Esc always closes. Hints give way from the
/// first, Esc last, until the legend fits `cols` columns.
pub fn command_palette_legend(palette: &CommandPaletteSnapshot, cols: usize) -> String {
    let entries = palette
        .rows
        .iter()
        .any(|row| matches!(row, PaletteRow::Entry { .. }));
    let runnable = matches!(
        palette.rows.get(palette.selected),
        Some(PaletteRow::Entry { enabled: true, .. })
    );
    let hints = [
        entries.then(|| "\u{2191}\u{2193} Select".to_string()),
        runnable.then(|| format!("{PALETTE_ENTER_KEY} Run")),
        Some("Esc Close".to_string()),
    ];
    let mut shown: Vec<String> = hints.into_iter().flatten().collect();
    while shown.len() > 1 && text_cols(&shown.join("   ")) > cols {
        shown.remove(0);
    }
    shown.join("   ")
}
/// "▏" left one-eighth block: the query row's thin caret (same glyph as the
/// search prompt's).
const PALETTE_CARET: char = '\u{258F}';
/// Minimum inner content width in columns. Fixing a generous floor keeps the
/// card from re-sizing on every keystroke as the match list narrows — the
/// width only ever exceeds this for unusually long titles/queries, and only
/// shrinks below it when the pane itself is narrower.
const PALETTE_MIN_INNER: usize = 56;
/// Alpha of the selected row's accent wash quad (D), independent of
/// `overlay_surface_alpha()` — see the long comment at
/// [`selected_row_wash_color`] for why this can't just be
/// `OverlayStyle::selected_bg()`. `0.20` matches the mix fraction
/// `OverlayStyle::from_theme` uses for `selected_bg`'s own (opaque-path /
/// native-overlay) RGB, so the two stay visually consistent.
const SELECTED_ROW_WASH_ALPHA: f32 = 0.20;

/// The resolved geometry of the palette block for a given grid: where it sits,
/// how big it is (in grid cells), and which slice of `rows` is visible. Shared
/// by the draw path ([`append_command_palette_instances`]) and `noa-app`'s
/// rounded-card composite (H), so both agree on the exact block rectangle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaletteLayout {
    /// Block origin in grid cells (top-left), within the pane.
    pub x0: u16,
    pub y0: u16,
    /// Block size in grid cells.
    pub block_cols: u16,
    pub block_rows: u16,
    /// The visible `rows` slice is `rows[offset..offset + shown]`.
    pub offset: usize,
    pub shown: usize,
    /// Inner content width in columns (block is `inner + 2` wide).
    pub inner: u16,
    /// Whether the empty-result label occupies the single list row.
    pub show_empty: bool,
    /// Whether the key legend occupies the block's last row.
    pub show_legend: bool,
}

/// Compute the palette block geometry for a `cols`x`grid_rows` grid, or `None`
/// when the grid is too small to host even the query row. Pure — no font/GPU —
/// so `noa-app` can call it to size and place the rounded card (H).
pub fn command_palette_layout(
    palette: &CommandPaletteSnapshot,
    cols: u16,
    grid_rows: u16,
) -> Option<PaletteLayout> {
    let cols = cols as usize;
    let grid_rows = grid_rows as usize;
    // Need at least the query row plus one padding column each side.
    if cols < 3 || grid_rows < 1 {
        return None;
    }

    // The key legend takes the bottom row when the grid has room for it
    // and at least one list row (PAL-7).
    let show_legend = grid_rows >= 3;
    // Window the list to at most 12 rows (A), further clamped to the grid.
    let capacity = grid_rows
        .saturating_sub(1 + usize::from(show_legend))
        .min(12);
    let (offset, shown) = palette_scroll_window(palette.rows.len(), palette.selected, capacity);
    let visible = &palette.rows[offset..offset + shown];
    let show_empty = palette.rows.is_empty() && capacity > 0;

    let counter_cols = palette_counter(palette, visible).map_or(0, |c| c.chars().count());
    // "> " + caret + query/placeholder.
    let query_left_cols = 3 + if palette.query.is_empty() {
        PALETTE_PLACEHOLDER.chars().count()
    } else {
        palette.query.chars().count()
    };
    let query_w = query_left_cols
        + if counter_cols > 0 {
            2 + counter_cols
        } else {
            0
        };

    let row_width = |row: &PaletteRow| match row {
        PaletteRow::Header { label } => label.chars().count(),
        PaletteRow::Entry { title, hint, .. } => {
            let hint_w = hint.as_deref().map_or(0, |h| h.chars().count());
            title.chars().count() + if hint_w > 0 { 2 + hint_w } else { 0 }
        }
    };
    let content_w = visible
        .iter()
        .map(row_width)
        .max()
        .unwrap_or(0)
        .max(if show_empty {
            PALETTE_EMPTY_LABEL.chars().count()
        } else {
            0
        });

    // A fixed generous floor (see [`PALETTE_MIN_INNER`]) keeps the width
    // stable while typing. The same formula is self-consistent when re-run on
    // the app's block-sized mini grid (`cols == block_w`): the `cols - 2`
    // clamp reproduces exactly the outer `inner`.
    let inner = content_w.max(query_w).max(PALETTE_MIN_INNER).min(cols - 2);
    let block_w = inner + 2;
    let height = 1 + shown + usize::from(show_empty) + usize::from(show_legend);
    let x0 = (cols - block_w) / 2;
    // Anchor near the top (~20% down), clamped so the block fits the grid (A).
    let y0 = (grid_rows / 5).min(grid_rows.saturating_sub(height));

    Some(PaletteLayout {
        x0: x0 as u16,
        y0: y0 as u16,
        block_cols: block_w as u16,
        block_rows: height as u16,
        offset,
        shown,
        inner: inner as u16,
        show_empty,
        show_legend,
    })
}

/// The selected row's accent wash color (D). NOT `style.selected_bg()`: that
/// stamps `overlay_surface_alpha()` into its own alpha, which is meant for
/// contexts (the macOS native overlay) that paint it as this row's *only*
/// fill. Here it's drawn as an extra quad on top of a scratch already
/// cleared to `overlay_surface_alpha()` (glassmorphism fix 1) — standard
/// "over" blending can only ever *raise* alpha above whatever's underneath
/// for any nonzero quad alpha (`src_a + dst_a*(1-src_a) > dst_a` whenever
/// `dst_a < 1`), so reusing the surface alpha here would double-apply it,
/// exactly like the plain rows used to (they now emit no quad at all —
/// `overlay_surface_alpha()` reaches them purely through the clear). Using a
/// *fixed* low wash alpha instead bounds the overshoot: at
/// `overlay_surface_alpha() = 0.68`, this row lands at
/// `0.20 + 0.68*0.80 = 0.744` instead of the old `0.68 + 0.68*0.32 = 0.898` —
/// closer to the other rows' exact `0.68`, though not identical (that would
/// need a second draw pass with a dst-alpha-preserving blend, ordered
/// between this row's background and its glyphs — more machinery than one
/// row's density warrants). At `overlay_surface_alpha() = 1.0` (glassmorphism
/// off) this is exactly `0.20 + 1.0*0.80 = 1.0`, so the non-glass render is
/// unaffected.
///
/// Color space: `OverlayStyle::selected_bg`'s original color (`theme.rs`'s
/// `blend(surface_bg, OVERLAY_ACCENT, 0.20)`) lerps 8-bit sRGB channels
/// directly. But this quad is composited by the GPU's fixed-function blend
/// hardware, which — whenever the render target is an `*Srgb` format
/// (`target_format_is_srgb`) — blends in LINEAR light, not sRGB-encoded
/// values (`surface_output_rgba` pre-linearizes every other color this
/// module emits for exactly that reason). A plain accent quad at
/// `SELECTED_ROW_WASH_ALPHA` would therefore mix a visibly brighter, more
/// saturated color than the old sRGB-space blend intended on a dark theme —
/// a silent restyle, not just an alpha change. Pre-compensate: solve for the
/// LINEAR quad value `q` that reproduces the OLD sRGB-lerped `selected_bg`
/// once the GPU blends it against `surface_bg` at this wash's alpha `a`:
/// ```text
/// s2l(q) = (s2l(target) - (1 - a) * s2l(surface)) / a
/// ```
/// where `target` is the old `selected_bg`, `surface` is `surface_bg`, and
/// `s2l` is the sRGB electro-optical transfer function (`srgb_to_linear`) —
/// packed directly as the linear value (skipping a redundant
/// encode-then-decode round trip through `color()`, which would only cost
/// precision). For a light theme `q` can go negative — the target is darker
/// than `(1 - a) * surface` alone reaches even at `q = 0` — so no quad color
/// can hit it exactly at this alpha; clamped to `0.0` and the (still
/// bounded, still smaller than reusing `overlay_surface_alpha()` would have
/// been) residual is accepted. See
/// `selected_row_wash_reproduces_the_old_srgb_lerp_after_gpu_blend` in
/// `renderer/tests/overlay.rs` for the measured error in both cases.
///
/// When the target ISN'T sRGB, `surface_output_rgba` is a passthrough and
/// the GPU blends the stored values directly, so the same solve runs on the
/// stored values without the transfer function. (A plain accent quad no
/// longer does: `selected_bg` can be tinted less than the wash alpha, and
/// the accent is raised against the band after the band is derived.)
pub(super) fn selected_row_wash_color(
    style: &OverlayStyle,
    target_format_is_srgb: bool,
) -> [u8; 4] {
    let a = SELECTED_ROW_WASH_ALPHA;
    if target_format_is_srgb {
        let [tr, tg, tb, _] = style.selected_bg();
        let [sr, sg, sb, _] = style.surface_bg();
        let compensate = |target: f32, surface: f32| {
            ((srgb_to_linear(target) - (1.0 - a) * srgb_to_linear(surface)) / a).clamp(0.0, 1.0)
        };
        to_u8_color([
            compensate(tr, sr),
            compensate(tg, sg),
            compensate(tb, sb),
            a,
        ])
    } else {
        let [tr, tg, tb, _] = style.selected_bg();
        let [sr, sg, sb, _] = style.surface_bg();
        let compensate =
            |target: f32, surface: f32| ((target - (1.0 - a) * surface) / a).clamp(0.0, 1.0);
        to_u8_color([
            compensate(tr, sr),
            compensate(tg, sg),
            compensate(tb, sb),
            a,
        ])
    }
}

/// Emit one palette row: its `block_w` background cells (if `bg` is `Some` —
/// `None` means this row's background is the block's own surface color,
/// already carried by the scratch's clear, so no quad is drawn for it; see
/// [`append_command_palette_instances`]) then its shaped glyph run, with a
/// per-column foreground and per-column bold flag (so match highlights and
/// dimmed hints paint within a single row). `text` is `inner + 2` columns of
/// ASCII/width-1 glyphs, so column index equals char index.
#[allow(clippy::too_many_arguments)]
fn emit_palette_row(
    instances: &mut Vec<CellInstance>,
    font: &mut FontGrid,
    metrics: Metrics,
    x0: u16,
    y: u16,
    bg: Option<[u8; 4]>,
    text: &str,
    fg_by_col: &[[u8; 4]],
    bold_by_col: &[bool],
) {
    let cells = palette_segment_cells(text, fg_by_col, bold_by_col);
    if let Some(bg) = bg {
        for i in 0..cells.len() as u16 {
            instances.push(CellInstance {
                glyph_pos: [0, 0],
                glyph_size: [0, 0],
                bearing: [0, 0],
                grid_pos: [x0 + i, y],
                color: bg,
                flags: 0,
            });
        }
    }
    for mut run in segment_row(font, &cells) {
        run.start_col += x0;
        let shaped = font.shape_run(&run.cells);
        emit_run_glyph_instances(instances, font, &run, &shaped, y, metrics);
    }
}

/// Like [`overlay_segment_cells`] but also carries a per-column bold flag, used
/// by the palette to embolden query-matched title chars (C).
fn palette_segment_cells(
    text: &str,
    fg_by_col: &[[u8; 4]],
    bold_by_col: &[bool],
) -> Vec<SegmentCell> {
    let fallback = fg_by_col.last().copied().unwrap_or([255, 255, 255, 255]);
    let blank = |color: [u8; 4], bold: bool| SegmentCell {
        ch: ' ',
        combining: Vec::new(),
        span: 1,
        bold,
        italic: false,
        selected: false,
        active_search: false,
        search_match: false,
        cursor: false,
        color,
    };

    let mut cells = Vec::new();
    let mut col = 0usize;
    for ch in text.chars() {
        let color = fg_by_col.get(col).copied().unwrap_or(fallback);
        let bold = bold_by_col.get(col).copied().unwrap_or(false);
        match UnicodeWidthChar::width(ch).unwrap_or(0) {
            0 => {
                if let Some(last) = cells.last_mut() {
                    let last: &mut SegmentCell = last;
                    last.combining.push(ch);
                }
            }
            2 => {
                cells.push(SegmentCell {
                    ch,
                    span: 2,
                    ..blank(color, bold)
                });
                cells.push(blank(color, bold));
                col += 2;
            }
            _ => {
                cells.push(SegmentCell {
                    ch,
                    ..blank(color, bold)
                });
                col += 1;
            }
        }
    }
    cells
}

/// Append the open confirmation dialog (paste protection / clipboard-read),
/// if any, to `instances`. The compact centered message + key-hint block —
/// its breathing room and chrome (rounded corners, border, drop shadow,
/// scrim) come from `noa-app`'s rounded-card composite, exactly like the
/// command palette, so the two modals share one visual language. Recomputed
/// fresh every call and drawn on top of everything else.
pub(super) fn append_confirm_dialog_instances(
    instances: &mut Vec<CellInstance>,
    snap: &FrameSnapshot,
    font: &mut FontGrid,
    theme: &Theme,
    target_format_is_srgb: bool,
    metrics: Metrics,
) {
    let Some(dialog) = snap.confirm_dialog.as_ref() else {
        return;
    };
    let Some(layout) = confirm_dialog_layout(dialog, snap.cols, snap.rows_n) else {
        return;
    };

    let style = OverlayStyle::from_theme(theme);
    let surface_fg = to_u8_color(surface_output_rgba(
        style.surface_fg(),
        target_format_is_srgb,
    ));
    let muted_fg = to_u8_color(surface_output_rgba(style.muted_fg(), target_format_is_srgb));

    // Every row is the block's own surface color (the dialog has no
    // selected/differing row) — `None` so none draws a background quad;
    // the scratch's clear already carries `overlay_surface_alpha()`
    // (glassmorphism fix 1), and a same-color quad on top would just
    // double-apply it, as the whole card used to before this fix.
    let inner = layout.inner as usize;
    let rows = confirm_dialog_rows(dialog, layout)
        .into_iter()
        .map(|(text, hint)| {
            let fg = if hint { muted_fg } else { surface_fg };
            OverlayRow::uniform(confirm_line(&text, inner), None, fg)
        });
    for (i, row) in rows.enumerate() {
        append_overlay_row(
            instances,
            font,
            metrics,
            layout.x0,
            layout.y0 + i as u16,
            &row,
        );
    }
}

/// The display width of `text` in terminal columns.
pub(super) fn text_cols(text: &str) -> usize {
    text.chars().map(display_width).sum()
}

/// `text` word-wrapped into lines of at most `width` columns; a word wider
/// than a line is broken between characters.
fn wrap_to_cols(text: &str, width: usize) -> Vec<String> {
    let mut lines = vec![String::new()];
    for word in text.split(' ').filter(|word| !word.is_empty()) {
        let line = lines.last_mut().expect("lines starts non-empty");
        let gap = usize::from(!line.is_empty());
        if text_cols(line) + gap + text_cols(word) <= width {
            if gap == 1 {
                line.push(' ');
            }
            line.push_str(word);
            continue;
        }
        if !line.is_empty() {
            lines.push(String::new());
        }
        for ch in word.chars() {
            let line = lines.last_mut().expect("lines starts non-empty");
            if !line.is_empty() && text_cols(line) + display_width(ch) > width {
                lines.push(String::new());
            }
            lines.last_mut().expect("lines starts non-empty").push(ch);
        }
    }
    lines
}

/// One confirm-dialog row padded to `inner` display columns, with the
/// block's one-column margin either side.
fn confirm_line(text: &str, inner: usize) -> String {
    let pad = inner.saturating_sub(text_cols(text));
    format!(" {text}{} ", " ".repeat(pad))
}

/// The dialog's rows in `layout`, top to bottom: the message wrapped to the
/// block's width, consequences first as the message puts them, then the key
/// hint (`true`), last. When the grid cannot hold every message row, the
/// last one shown ends in `…` and the hint keeps its place.
pub(super) fn confirm_dialog_rows(
    dialog: &ConfirmDialogSnapshot,
    layout: ConfirmDialogLayout,
) -> Vec<(String, bool)> {
    let inner = layout.inner as usize;
    let mut message = wrap_to_cols(&dialog.message, inner);
    let hint = wrap_to_cols(&dialog.hint, inner);
    let room = (layout.block_rows as usize)
        .saturating_sub(hint.len())
        .max(1);
    if message.len() > room {
        message.truncate(room);
        let last = message.last_mut().expect("room is at least one row");
        while !last.is_empty() && text_cols(last) + 1 > inner {
            last.pop();
        }
        last.push('\u{2026}');
    }
    let rows = message
        .into_iter()
        .map(|line| (line, false))
        .chain(hint.into_iter().map(|line| (line, true)));
    rows.take(layout.block_rows as usize).collect()
}

/// The resolved geometry of the confirm-dialog block for a given grid: where
/// it sits and how big it is (grid cells). Pure — no font/GPU — and shared by
/// the draw path ([`append_confirm_dialog_instances`]) and `noa-app`'s
/// rounded-card composite, so both agree on the exact block rectangle. The
/// formula is self-consistent when re-run on the app's block-sized mini grid
/// (`cols == block_cols`, `grid_rows == block_rows`): it reproduces the same
/// block at origin (0, 0).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConfirmDialogLayout {
    /// Block origin in grid cells (top-left), within the pane.
    pub x0: u16,
    pub y0: u16,
    /// Block size in grid cells (the wrapped message rows + hint rows).
    pub block_cols: u16,
    pub block_rows: u16,
    /// Inner content width in columns (block is `inner + 2` wide).
    pub inner: u16,
}

/// Compute the dialog block geometry for a `cols`x`grid_rows` grid, or `None`
/// when the grid is too small to host two text rows. The message wraps to
/// the block's width instead of being cut at the right, so what a close
/// loses is never hidden; the block is as tall as the wrapped rows need, up
/// to the grid.
pub fn confirm_dialog_layout(
    dialog: &ConfirmDialogSnapshot,
    cols: u16,
    grid_rows: u16,
) -> Option<ConfirmDialogLayout> {
    let cols = cols as usize;
    let grid_rows = grid_rows as usize;
    if cols < 3 || grid_rows < 2 {
        return None;
    }
    let inner = text_cols(&dialog.message)
        .max(text_cols(&dialog.hint))
        .min(cols - 2);
    let block_w = inner + 2;
    let height = (wrap_to_cols(&dialog.message, inner).len()
        + wrap_to_cols(&dialog.hint, inner).len())
    .min(grid_rows);
    let x0 = (cols - block_w) / 2;
    let y0 = (grid_rows - height) / 2;
    Some(ConfirmDialogLayout {
        x0: x0 as u16,
        y0: y0 as u16,
        block_cols: block_w as u16,
        block_rows: height as u16,
        inner: inner as u16,
    })
}

/// One row of a modal overlay block: a full-`block_w`-column line of text, an
/// optional background color, and a per-column foreground (so a palette entry
/// can paint its title and its dimmed keybind hint in different colors within
/// one row).
pub(super) struct OverlayRow {
    text: String,
    /// `None` when this row's background is the block's own surface color —
    /// already carried by the scratch's clear, so no quad is drawn (see
    /// [`append_confirm_dialog_instances`]). `Some` for a row that needs a
    /// visibly different fill.
    bg: Option<[u8; 4]>,
    /// One foreground color per column of `text`.
    fg: Vec<[u8; 4]>,
}

impl OverlayRow {
    /// A row painted in a single foreground color.
    fn uniform(text: String, bg: Option<[u8; 4]>, fg: [u8; 4]) -> Self {
        let cols = text.chars().count();
        OverlayRow {
            text,
            bg,
            fg: vec![fg; cols],
        }
    }
}

/// Emit one overlay row's background rects (`block_w` cells wide, from `row`'s
/// text length, skipped entirely when `row.bg` is `None`) plus its
/// per-column-colored shaped glyphs at grid row `y`.
pub(super) fn append_overlay_row(
    instances: &mut Vec<CellInstance>,
    font: &mut FontGrid,
    metrics: Metrics,
    x0: u16,
    y: u16,
    row: &OverlayRow,
) {
    let cells = overlay_segment_cells(&row.text, &row.fg);
    if let Some(bg) = row.bg {
        for i in 0..cells.len() as u16 {
            instances.push(CellInstance {
                glyph_pos: [0, 0],
                glyph_size: [0, 0],
                bearing: [0, 0],
                grid_pos: [x0 + i, y],
                color: bg,
                flags: 0,
            });
        }
    }
    for mut run in segment_row(font, &cells) {
        run.start_col += x0;
        let shaped = font.shape_run(&run.cells);
        emit_run_glyph_instances(instances, font, &run, &shaped, y, metrics);
    }
}

/// Turn an overlay row's full-width text into row-local [`SegmentCell`]s (one
/// per column), coloring each by `fg_by_col`. Mirrors
/// [`search_prompt_segment_cells`]'s width handling (double-width lead +
/// spacer, zero-width combining attaches to the previous cell) but assigns a
/// possibly different color per column.
pub(super) fn overlay_segment_cells(text: &str, fg_by_col: &[[u8; 4]]) -> Vec<SegmentCell> {
    let fallback = fg_by_col.last().copied().unwrap_or([255, 255, 255, 255]);
    let blank = |color: [u8; 4]| SegmentCell {
        ch: ' ',
        combining: Vec::new(),
        span: 1,
        bold: false,
        italic: false,
        selected: false,
        active_search: false,
        search_match: false,
        cursor: false,
        color,
    };

    let mut cells = Vec::new();
    let mut col = 0usize;
    for ch in text.chars() {
        let color = fg_by_col.get(col).copied().unwrap_or(fallback);
        match UnicodeWidthChar::width(ch).unwrap_or(0) {
            0 => {
                if let Some(last) = cells.last_mut() {
                    let last: &mut SegmentCell = last;
                    last.combining.push(ch);
                }
            }
            2 => {
                cells.push(SegmentCell {
                    ch,
                    span: 2,
                    ..blank(color)
                });
                cells.push(blank(color));
                col += 2;
            }
            _ => {
                cells.push(SegmentCell { ch, ..blank(color) });
                col += 1;
            }
        }
    }
    cells
}

/// Which `count`-length list slice to render given `selected` and a row
/// `capacity`: the whole list when it fits, otherwise a `capacity`-tall
/// window scrolled just far enough to keep `selected` on screen. Returns
/// `(offset, shown)`.
pub(super) fn palette_scroll_window(
    count: usize,
    selected: usize,
    capacity: usize,
) -> (usize, usize) {
    if capacity == 0 || count == 0 {
        return (0, 0);
    }
    if count <= capacity {
        return (0, count);
    }
    let offset = if selected < capacity {
        0
    } else {
        (selected + 1 - capacity).min(count - capacity)
    };
    (offset, capacity)
}

/// One `inner`-column line for the palette block: `left` at the leading edge,
/// optional `right` flush to the trailing edge, spaces between. Palette
/// titles and keybind hints are ASCII (one column per char), so column count
/// equals char count. A one-space pad is added on each side, producing an
/// `inner + 2`-column string.
pub(super) fn palette_line(left: &str, right: Option<&str>, inner: usize) -> String {
    let mut cols = vec![' '; inner];
    for (i, ch) in left.chars().enumerate() {
        if i >= inner {
            break;
        }
        cols[i] = ch;
    }
    if let Some(right) = right {
        let rlen = right.chars().count();
        if rlen <= inner {
            let start = inner - rlen;
            for (i, ch) in right.chars().enumerate() {
                cols[start + i] = ch;
            }
        }
    }
    let mut line = String::with_capacity(inner + 2);
    line.push(' ');
    line.extend(cols);
    line.push(' ');
    line
}

/// Compose the prompt's display text: `Find: {before}▏{after} {status}`. The
/// status is either the 1-based active match counter or an explicit
/// `no matches` state for a non-empty query with zero hits. Clamps to `cols`
/// by trimming around the caret, so it stays on screen.
pub(super) fn search_prompt_display_text(
    buffer: &str,
    caret_tail: usize,
    search: &SearchState,
    cols: u16,
) -> String {
    let suffix = search_prompt_suffix(buffer, search);
    let (before, after) = search_prompt_visible_text(buffer, caret_tail, search, cols);
    format!("{SEARCH_PROMPT_PREFIX}{before}{SEARCH_PROMPT_CARET}{after}{suffix}")
}

const SEARCH_PROMPT_PREFIX: &str = "Find: ";
const SEARCH_PROMPT_CARET: char = '\u{258F}'; // "▏" left one eighth block, reads as a thin caret.

fn display_width(ch: char) -> usize {
    UnicodeWidthChar::width(ch).unwrap_or(0)
}

/// The parts of `buffer` either side of the caret that fit in `cols` alongside
/// the prompt's fixed text. Text before the caret keeps at least half of the
/// room when it needs it; each side gives what it leaves unused to the other.
fn search_prompt_visible_text<'a>(
    buffer: &'a str,
    caret_tail: usize,
    search: &SearchState,
    cols: u16,
) -> (&'a str, &'a str) {
    let fixed = SEARCH_PROMPT_PREFIX.len() + 1 + search_prompt_suffix_cols(buffer, search);
    let available = usize::from(cols).saturating_sub(fixed);

    let caret = match caret_tail.checked_sub(1) {
        None => buffer.len(),
        Some(skip) => buffer.char_indices().rev().nth(skip).map_or(0, |(i, _)| i),
    };
    let (before, after) = buffer.split_at(caret);
    let width = |text: &str| text.chars().map(display_width).sum::<usize>();
    let before_room =
        width(before).min((available / 2).max(available.saturating_sub(width(after))));
    let after_room = available - before_room;

    let mut used = 0;
    let start = before
        .char_indices()
        .rev()
        .take_while(|(_, ch)| {
            used += display_width(*ch);
            used <= before_room
        })
        .last()
        .map_or(before.len(), |(i, _)| i);
    let mut used = 0;
    let end = after
        .char_indices()
        .find(|(_, ch)| {
            used += display_width(*ch);
            used > after_room
        })
        .map_or(after.len(), |(i, _)| i);
    (&before[start..], &after[..end])
}

/// Whether the prompt's answer is "no matches": the typed query has been
/// searched and found nothing.
fn search_prompt_has_no_matches(buffer: &str, search: &SearchState) -> bool {
    !buffer.is_empty() && buffer == search.query() && search.matches().is_empty()
}

/// The trailing status suffix of the search prompt. While the typed text
/// differs from the last searched query (the search is still running, the
/// first one included) it is ` …`, so no count is shown before this query
/// has one (SRCH-2, R-12). A searched query with no hits gets a readable
/// state instead of an ambiguous `0/0`; otherwise the suffix is the 1-based
/// active index / total match count (`0/0` for the empty prompt).
pub(super) fn search_prompt_suffix(buffer: &str, search: &SearchState) -> String {
    if buffer != search.query() {
        return " \u{2026}".to_string();
    }
    if search_prompt_has_no_matches(buffer, search) {
        return " no matches".to_string();
    }

    let total = search.matches().len();
    let current = search.active_index().map_or(0, |idx| idx + 1);
    format!(" {current}/{total}")
}

/// Column count of the search prompt's status suffix (all narrow — ASCII
/// and "…" — so columns == chars).
pub(super) fn search_prompt_suffix_cols(buffer: &str, search: &SearchState) -> usize {
    search_prompt_suffix(buffer, search).chars().count()
}

/// The search prompt's caret column, shared with the OS IME anchor. The
/// prompt is right-aligned and the cell clamp drops from the front, so only
/// the visible text after the caret and the trailing ASCII status separate it
/// from the right edge. If the pane is too narrow to show the caret, anchor at
/// its left edge.
pub fn search_prompt_caret_col(
    buffer: &str,
    caret_tail: usize,
    search: &SearchState,
    cols: u16,
) -> u16 {
    let (_, after) = search_prompt_visible_text(buffer, caret_tail, search, cols);
    let after_cols: usize = after.chars().map(display_width).sum();
    usize::from(cols).saturating_sub(search_prompt_suffix_cols(buffer, search) + after_cols + 1)
        as u16
}

/// Turn the prompt's display text into row-local [`SegmentCell`]s, one per
/// column — a double-width character gets a lead cell plus a blank spacer
/// cell (mirroring `noa_grid::Screen`'s WIDE/WIDE_SPACER print path), and a
/// zero-width combining mark attaches to the previous cell instead of
/// consuming its own column.
pub(super) fn search_prompt_segment_cells(text: &str, color: [u8; 4]) -> Vec<SegmentCell> {
    let blank = |color: [u8; 4]| SegmentCell {
        ch: ' ',
        combining: Vec::new(),
        span: 1,
        bold: false,
        italic: false,
        selected: false,
        active_search: false,
        search_match: false,
        cursor: false,
        color,
    };

    let mut cells = Vec::new();
    for ch in text.chars() {
        match UnicodeWidthChar::width(ch).unwrap_or(0) {
            0 => {
                if let Some(last) = cells.last_mut() {
                    let last: &mut SegmentCell = last;
                    last.combining.push(ch);
                }
            }
            2 => {
                cells.push(SegmentCell {
                    ch,
                    span: 2,
                    ..blank(color)
                });
                cells.push(blank(color));
            }
            _ => cells.push(SegmentCell { ch, ..blank(color) }),
        }
    }
    cells
}
