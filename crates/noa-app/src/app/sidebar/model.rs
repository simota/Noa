use super::*;

impl App {
    /// The manual title of the tab hosting `card`, if one is set (tab-title
    /// REQ-TTL-11). Cards are per pane; the override is per tab, so every
    /// card of a split tab reflects the same title.
    pub(in crate::app) fn tab_title_override_for_card(
        &self,
        card: &SessionCardId,
    ) -> Option<String> {
        let state = self.windows.get(&WindowId::from(card.window_id.0))?;
        match &state.mirror {
            Some(mirror) => Some(mirror.name()),
            None => state.title_override.clone(),
        }
    }

    fn session_card_is_unlisted_remote(&self, card: &SessionCardId) -> bool {
        self.windows
            .get(&WindowId::from(card.window_id.0))
            .and_then(|state| state.surfaces.get(&card.pane_id))
            .is_some_and(Surface::is_unlisted_remote)
    }

    pub(in crate::app) fn home_of_card<'a>(
        &self,
        card: &SessionCardId,
        home_here: Option<&'a str>,
    ) -> Option<&'a str> {
        let surface = self
            .windows
            .get(&WindowId::from(card.window_id.0))
            .and_then(|state| state.surfaces.get(&card.pane_id));
        surface.map_or(home_here, |surface| {
            surface.home_of_its_directory(home_here)
        })
    }

    /// Build the per-frame sidebar draw model for `window_id` (FR-2/FR-5), or
    /// `None` when the window has no visible sidebar. Reads only the store and
    /// the pure layout — never a `Terminal` (AC-17). Computed before the redraw
    /// path borrows `gpu`/`state` mutably, so the drawer can run inline.
    /// Whether `card` belongs to a floating pane.
    pub(in crate::app) fn session_card_is_float(&self, card: &SessionCardId) -> bool {
        self.windows
            .get(&WindowId::from(card.window_id.0))
            .is_some_and(|state| state.is_float(card.pane_id))
    }

    pub(in crate::app) fn sidebar_draw_model(
        &self,
        window_id: WindowId,
    ) -> Option<SidebarDrawModel> {
        if self.tabs_in_sidebar(window_id) {
            return self.tab_rows_draw_model(window_id);
        }
        let inset = self.window_sidebar_inset_px(window_id);
        if inset == 0 {
            return None;
        }
        let gpu = self.gpu.as_ref()?;
        let state = self.windows.get(&window_id)?;
        // The sidebar rasterizes with its own dedicated, smaller font, so cell
        // placement uses that font's metrics (not the terminal font's).
        // This window's own sidebar grid: on a mixed-DPI setup the primary
        // belongs to whichever window's scale changed last, and using it here
        // would lay the cards out for that window's cell size.
        let metrics = gpu
            .sidebar_fonts
            .get(crate::app::helpers::sidebar_font_pixel_size(
                self.config.sidebar_font_size,
                state.window.scale_factor(),
            ))
            .metrics();
        // Folds in `sidebar_font_zoom()` so chrome details drawn at this
        // scale (drop indicator, borders, radii, glyph size) zoom coherently
        // with the cards laid out by `sidebar_metrics()` — the same factor,
        // applied at these two choke points only.
        let scale = state.window.scale_factor() as f32 * self.sidebar_font_zoom();
        let layout_metrics = self.sidebar_metrics(window_id);
        let height = state.window.inner_size().height.max(1);
        let band = PaneRectApp::new(0, 0, inset, height);
        let grid = grid_size_for_pane_rect(band, metrics, self.padding);

        let bounds = self.sidebar_layout_bounds(window_id, inset);
        let ids = self.sidebar_card_ids(window_id);
        let layout = layout_metrics.layout(bounds, &ids, state.sidebar_scroll);

        // Pixel → cell conversion, matching where a `Renderer` places cell (0,0):
        // at the padding origin. One closure per grid (band / card / menu).
        let cell_w = metrics.cell_w.max(1.0);
        let cell_h = metrics.cell_h.max(1.0);
        let pad_left = self.padding.left;
        let pad_top = self.padding.top;
        let to_cell = |grid: GridSize| {
            move |x: u32, y: u32| px_to_cell(x, y, pad_left, pad_top, cell_w, cell_h, grid)
        };
        let band_cell = to_cell(grid);

        let mut runs: Vec<SidebarTextRun> = Vec::new();
        let selected_id = Self::session_card_id(window_id, state.focused_pane);

        // The top header band (status label / center title / name pill) was
        // removed as redundant, and the dead `…` header menu (no v1 action) was
        // dropped — the toolbar's sole `+` action now sits at the sidebar's
        // top-right (SIDEBAR_HEADER_H is collapsed to 0). The `+` is drawn as its
        // own rounded chrome tile (see `draw_sidebar_band`), not baked into the
        // flat band, so it can carry a border + hover state like a real button.
        let btn = layout.new_button;
        let new_button_hover = state.sidebar_button_hover;

        // Card text on the flat backdrop, plus a transparent text overlay for
        // every fully-visible card (FR-2). A top-clipped progress card is also
        // promoted because its real bottom edge (and progress bar) is visible.
        let now = crate::localtime::wall_clock_now();
        let now_instant = Instant::now();
        let home = home_dir();
        let theme = active_theme(&gpu.theme, &gpu.preview_theme);
        let palette = &theme.palette;
        let panel_bg = theme.default_bg;
        let ink = SidebarInk::on(panel_bg);
        // Sessions that wait on the person but are scrolled out of view are
        // counted in the toolbar, which never scrolls (SB-11).
        let hidden_waits =
            layout_metrics.waiting_out_of_view(bounds, &ids, state.sidebar_scroll, |id| {
                self.session_store
                    .get(id)
                    .is_some_and(|card| card.waiting_rank().is_some())
            });
        runs.extend(waiting_cue_run(
            &band_cell,
            layout_metrics.bands(bounds).toolbar,
            layout.new_button,
            cell_h,
            scale,
            hidden_waits,
            ink.red,
        ));
        let mut cards: Vec<SidebarCardDraw> = Vec::new();
        // The card texture uses the same width as the laid-out row. The margin
        // is currently zero for a seamless list, but stays in the metric so the
        // pure layout remains the single source of geometry.
        let card_w = layout_metrics.card_w(inset).max(1);
        let card_band = PaneRectApp::new(0, 0, card_w, layout_metrics.card_h);
        let card_grid = grid_size_for_pane_rect(card_band, metrics, self.padding);
        let card_cell = to_cell(card_grid);
        // The card being drag-reordered is drawn as a floating copy below (2b),
        // so its static slot is left as a bare backdrop gap — the affordance that
        // the card has lifted out of the list.
        let dragging_id = state.sidebar_drag.filter(|d| d.active).map(|d| d.card);
        let hovered_id = state.sidebar_card_hover;
        for card_rects in &layout.cards {
            if Some(card_rects.id) == dragging_id {
                continue;
            }
            let Some(card) = self.session_store.get(&card_rects.id) else {
                continue;
            };
            let tab_title = self.tab_title_override_for_card(&card_rects.id);
            let home = self.home_of_card(&card_rects.id, home);
            let mut lines: CardLines = card_lines(card, now, home, tab_title.as_deref());
            lines.remote_unsupported = self.session_card_is_unlisted_remote(&card_rects.id);
            let renaming = self
                .sidebar_rename
                .as_ref()
                .filter(|session| session.window_id == window_id && session.card == card_rects.id)
                .map(|session| {
                    // Live IME composition appends to the displayed buffer
                    // (display only — it joins the real buffer on commit).
                    format!(
                        "{}{}",
                        session.buffer,
                        self.modal_preedit_for(window_id, ModalImeTarget::SidebarRename)
                    )
                });
            let renaming = renaming.as_deref();
            // The `…` glyph surfaces on the hovered card (discoverability) and
            // stays visible while its menu popup is open.
            let menu_hint =
                hovered_id == Some(card_rects.id) || state.sidebar_menu == Some(card_rects.id);
            let full = card_rects.bounds.h == layout_metrics.card_h;
            let progress_bar = card_progress_bar(&ink, card);
            let clipped_at_top = !full && card_rects.bounds.y == layout.viewport.y;
            let via_overlay =
                sidebar_card_uses_overlay(full, clipped_at_top, progress_bar.is_some());
            // Text lives in the overlay for a promoted card; only a flat
            // (non-promoted) partial card writes its text straight to the band.
            if !via_overlay {
                emit_card_text(
                    &mut runs, card_rects, card, &lines, &band_cell, palette, &ink, renaming,
                    menu_hint,
                );
            }

            if via_overlay {
                let selected = card_rects.id == selected_id;
                let auto_flash = self
                    .auto_approve_flash_until
                    .get(&card_rects.id)
                    .is_some_and(|until| now_instant < *until);
                let attention_flash = self
                    .attention_flash_until
                    .get(&card_rects.id)
                    .is_some_and(|until| now_instant < *until);
                let progress_flash = self
                    .progress_flashes
                    .get(&card_rects.id)
                    .filter(|flash| now_instant < flash.until)
                    .map(|flash| flash.kind);
                let local = layout_metrics.card_local_rects(card_rects.id, card_w);
                let mut card_runs = Vec::new();
                emit_card_text(
                    &mut card_runs,
                    &local,
                    card,
                    &lines,
                    &card_cell,
                    palette,
                    &ink,
                    renaming,
                    menu_hint,
                );
                // A promoted partial card samples only its visible vertical
                // slice of the full-height card texture: a card clipped at the
                // viewport top shows its lower slice (uv starts past 0); one
                // clipped only at the bottom shows its upper slice (uv from 0).
                // (A card short enough to be clipped at both ends — a viewport
                // narrower than one card — degrades to showing its lower slice.)
                let src_uv = if full {
                    [0.0, 0.0, 1.0, 1.0]
                } else {
                    let card_h = layout_metrics.card_h.max(1) as f32;
                    let clipped_top = if card_rects.bounds.y <= layout.viewport.y {
                        layout_metrics.card_h.saturating_sub(card_rects.bounds.h)
                    } else {
                        0
                    };
                    [
                        0.0,
                        clipped_top as f32 / card_h,
                        1.0,
                        card_rects.bounds.h as f32 / card_h,
                    ]
                };
                let selected_bg = sidebar_selected_card_bg(panel_bg);
                let hovered = hovered_id == Some(card_rects.id);
                let flash_fill = auto_flash || attention_flash || progress_flash.is_some();
                cards.push(SidebarCardDraw {
                    rect: card_rects.bounds,
                    grid: card_grid,
                    bg: if auto_flash {
                        sidebar_auto_flash_card_bg(panel_bg)
                    } else if attention_flash {
                        sidebar_attention_flash_card_bg(panel_bg, selected)
                    } else if let Some(kind) = progress_flash {
                        sidebar_progress_flash_card_bg(panel_bg, selected, kind)
                    } else if selected {
                        selected_bg
                    } else if hovered {
                        sidebar_hover_card_bg(panel_bg)
                    } else {
                        sidebar_card_bg(panel_bg)
                    },
                    filled: flash_fill || selected || hovered,
                    selected,
                    attention: card.attention,
                    status_rail: card_status_rail(&ink, card),
                    progress_bar,
                    runs: card_runs,
                    src_uv,
                });
            }
        }

        // Card `…` menu popup (FR-7): its own overlay, composited above the cards
        // so a card row can never hide it. Opens upward near the window bottom;
        // skipped when the open card has scrolled out of view or the window is
        // shorter than the popup.
        let menu = state.sidebar_menu.and_then(|open| {
            let card_rects = layout.cards.iter().find(|c| c.id == open)?;
            let popup = layout_metrics.card_menu_popup_rect(
                card_rects.menu_button,
                CARD_MENU_ITEMS.len(),
                inset,
                height,
            );
            if popup.w == 0 || popup.h == 0 || popup.bottom() > height {
                return None;
            }
            let menu_band = PaneRectApp::new(0, 0, popup.w, popup.h);
            let menu_grid = grid_size_for_pane_rect(menu_band, metrics, self.padding);
            let menu_cell = to_cell(menu_grid);
            let mut menu_runs = Vec::new();
            for (index, &item) in CARD_MENU_ITEMS.iter().enumerate() {
                let item_rect = layout_metrics.card_menu_item_rect(popup, index);
                let (col, row) = menu_cell(
                    item_rect.x.saturating_sub(popup.x),
                    item_rect.y.saturating_sub(popup.y),
                );
                menu_runs.push(SidebarTextRun::new(
                    col,
                    row,
                    format!(" {}", crate::sidebar::card_menu_label(item)),
                    chrome().fg,
                ));
            }
            Some(SidebarMenuDraw {
                rect: popup,
                grid: menu_grid,
                runs: menu_runs,
            })
        });

        // Active card drag (FR: reordering): float a copy of the dragged card
        // under the cursor and mark the insertion gap with an accent line. The
        // static copy stays in its slot (occluded by the float while overlapping)
        // so the list reads continuously; the line shows where a drop lands.
        let (dragging, drop_indicator) = state
            .sidebar_drag
            .filter(|drag| drag.active)
            .and_then(|drag| {
                let card = self.session_store.get(&drag.card)?;
                let tab_title = self.tab_title_override_for_card(&drag.card);
                let home = self.home_of_card(&drag.card, home);
                let mut lines = card_lines(card, now, home, tab_title.as_deref());
                lines.remote_unsupported = self.session_card_is_unlisted_remote(&drag.card);
                let local = layout_metrics.card_local_rects(drag.card, card_w);
                let mut card_runs = Vec::new();
                emit_card_text(
                    &mut card_runs,
                    &local,
                    card,
                    &lines,
                    &card_cell,
                    palette,
                    &ink,
                    None,
                    false,
                );
                // Floating top follows the cursor, clamped inside the band.
                let max_top = height.saturating_sub(layout_metrics.card_h) as i64;
                let top = (drag.current_y - drag.grab_dy).clamp(0, max_top) as u32;
                let float = SidebarCardDraw {
                    rect: SidebarRect::new(
                        layout_metrics.card_margin_x,
                        top,
                        card_w,
                        layout_metrics.card_h,
                    ),
                    grid: card_grid,
                    bg: sidebar_selected_card_bg(panel_bg),
                    filled: false,
                    selected: true,
                    attention: false,
                    status_rail: None,
                    progress_bar: card_progress_bar(&ink, card),
                    runs: card_runs,
                    src_uv: [0.0, 0.0, 1.0, 1.0],
                };
                // Drop indicator at the target gap, spanning the card width with a
                // small horizontal inset so it reads as a rule, not a full band.
                let vp = layout.viewport;
                let py = drag.current_y.clamp(0, u32::MAX as i64) as u32;
                let idx = layout_metrics.drop_index(vp, ids.len(), state.sidebar_scroll, py);
                let indicator = layout_metrics
                    .drop_indicator_y(vp, ids.len(), state.sidebar_scroll, idx)
                    .map(|y| {
                        let line_h = (SIDEBAR_DROP_INDICATOR_H * scale).round().max(1.0) as u32;
                        let inset_x = (12.0 * scale).round() as u32;
                        let w = inset.saturating_sub(inset_x.saturating_mul(2)).max(1);
                        SidebarRect::new(inset_x, y.saturating_sub(line_h / 2), w, line_h)
                    });
                Some((Some(float), indicator))
            })
            .unwrap_or((None, None));

        Some(SidebarDrawModel {
            inset,
            height,
            scale,
            card_h: layout_metrics.card_h,
            card_w,
            grid,
            runs,
            new_button: btn,
            new_button_hover,
            cards,
            menu,
            dragging,
            drop_indicator,
            background_opacity: self.shown_background_opacity(),
        })
    }
}

fn sidebar_card_uses_overlay(full: bool, clipped_at_top: bool, has_progress: bool) -> bool {
    full || (clipped_at_top && has_progress)
}

/// The viewer's home directory, resolved once and cached: it drives every
/// card's cwd `~`-abbreviation and cannot change over the process lifetime, so
/// re-reading `HOME` on every redraw (once per frame) is pure overhead.
fn home_dir() -> Option<&'static str> {
    static HOME: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    HOME.get_or_init(|| std::env::var("HOME").ok()).as_deref()
}

/// The toolbar's bold count of rows that wait on the person but are scrolled
/// `(above, below)` the list, or `None` while there are none.
pub(super) fn waiting_cue_run(
    to_cell: &impl Fn(u32, u32) -> (u16, u16),
    toolbar: SidebarRect,
    new_button: SidebarRect,
    cell_h: f32,
    scale: f32,
    (above, below): (usize, usize),
    fg: Rgb,
) -> Option<SidebarTextRun> {
    if above + below == 0 {
        return None;
    }
    let pad = (12.0 * scale).round() as u32;
    let mut cue = String::new();
    if above > 0 {
        cue.push_str(&format!("\u{2191} {above} "));
    }
    if below > 0 {
        cue.push_str(&format!("\u{2193} {below} "));
    }
    cue.push_str("waiting");
    let rect = SidebarRect::new(
        toolbar.x + pad,
        toolbar.y + toolbar.h.saturating_sub(cell_h as u32) / 2,
        new_button.x.saturating_sub(toolbar.x + 2 * pad),
        toolbar.h,
    );
    window_run(to_cell, rect, cue, fg, true)
}

/// Pixel → cell for a synthetic sidebar grid whose `Renderer` places cell (0,0)
/// at the padding origin, clamped into the grid.
pub(super) fn px_to_cell(
    x: u32,
    y: u32,
    pad_left: f32,
    pad_top: f32,
    cell_w: f32,
    cell_h: f32,
    grid: GridSize,
) -> (u16, u16) {
    let col = ((x as f32 - pad_left) / cell_w).round().max(0.0) as u16;
    let row = ((y as f32 - pad_top) / cell_h).round().max(0.0) as u16;
    (
        col.min(grid.cols.saturating_sub(1)),
        row.min(grid.rows.saturating_sub(1)),
    )
}

/// A single-rect text run positioned via `to_cell`, or `None` for an empty rect
/// or text (so callers can `extend`).
pub(super) fn window_run(
    to_cell: &impl Fn(u32, u32) -> (u16, u16),
    rect: SidebarRect,
    text: String,
    fg: Rgb,
    bold: bool,
) -> Option<SidebarTextRun> {
    if rect.w == 0 || rect.h == 0 || text.is_empty() {
        return None;
    }
    let (col, row) = to_cell(rect.x, rect.y);
    let (right_col, _) = to_cell(rect.x + rect.w, rect.y);
    let text = clip_run_text(&text, right_col.saturating_sub(col) as usize);
    Some(SidebarTextRun {
        col,
        row,
        text,
        fg,
        bg: None,
        bold,
    })
}

/// `text` cut to `max_cols` display columns, ending in `…` when anything was
/// cut. Inline SGR escapes (`ESC [ … m`) pass through without counting, so a
/// recolored meta or preview row clips by what is visible. Without this a
/// run spills past its rect: into the updated-time, or off the card where
/// the grid wraps the rest onto the next row.
fn clip_run_text(text: &str, max_cols: usize) -> String {
    if visible_width(text) <= max_cols {
        return text.to_string();
    }
    let budget = max_cols.saturating_sub(1);
    let mut out = String::new();
    let mut cols = 0;
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            out.push(ch);
            for c in chars.by_ref() {
                out.push(c);
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
            continue;
        }
        let width = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if cols + width > budget {
            break;
        }
        out.push(ch);
        cols += width;
    }
    if max_cols > 0 {
        out.push('\u{2026}');
    }
    out
}

/// `text` (plain, no escapes) keeping its last `max_cols` columns, led by
/// `…` when anything was cut — for a field whose caret is at the end.
fn clip_run_text_left(text: &str, max_cols: usize) -> String {
    if unicode_width::UnicodeWidthStr::width(text) <= max_cols {
        return text.to_string();
    }
    let budget = max_cols.saturating_sub(1);
    let mut kept: Vec<char> = Vec::new();
    let mut cols = 0;
    for ch in text.chars().rev() {
        let width = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if cols + width > budget {
            break;
        }
        kept.push(ch);
        cols += width;
    }
    let mut out = String::from(if max_cols > 0 { "\u{2026}" } else { "" });
    out.extend(kept.into_iter().rev());
    out
}

/// A truecolor SGR foreground prefix, embeddable inside a run's text (the run
/// text is fed through a `Stream`, so inline escapes recolor mid-run).
fn sgr_fg(color: Rgb) -> String {
    format!("\x1b[38;2;{};{};{}m", color.r, color.g, color.b)
}

/// Resolve a preview span's pure `noa_core::Color` to a concrete sidebar RGB:
/// the theme palette for indexed colors, the raw value for truecolor, and the
/// sidebar's dim fg for the default (so uncolored output reads as secondary
/// text on the card).
fn resolve_preview_color(color: noa_core::Color, palette: &[Rgb; 256], ink: &SidebarInk) -> Rgb {
    match color {
        noa_core::Color::Default => ink.dim,
        noa_core::Color::Palette(index) => palette[index as usize],
        noa_core::Color::Rgb(rgb) => rgb,
    }
}

/// A text run right-aligned within `rect`: the run's column is backed off from
/// the rect's right edge by the text's display width (ASCII narrow, everything
/// else wide — enough for the updated-time strings this positions).
fn right_aligned_run(
    to_cell: &impl Fn(u32, u32) -> (u16, u16),
    rect: SidebarRect,
    text: String,
    fg: Rgb,
) -> Option<SidebarTextRun> {
    if rect.w == 0 || rect.h == 0 || text.is_empty() {
        return None;
    }
    let (left_col, row) = to_cell(rect.x, rect.y);
    let (right_col, _) = to_cell(rect.x + rect.w, rect.y);
    let width: u16 = text
        .chars()
        .map(|c| if c.is_ascii() { 1u16 } else { 2 })
        .sum();
    let col = right_col.saturating_sub(width).max(left_col);
    Some(SidebarTextRun {
        col,
        row,
        text,
        fg,
        bg: None,
        bold: false,
    })
}

/// Emit one card's text runs (status indicator, project icon, bold name with the
/// right-aligned updated-time, the meta row, and the configured preview rows)
/// through `to_cell`. Shared by the flat backdrop (window coords) and each
/// card overlay (card-local coords) so both agree on layout. `renaming`
/// carries the live rename buffer when this card's inline rename is open — it
/// replaces the name run with the buffer + caret in the accent color.
/// `menu_hint` surfaces the `…` glyph over its (always-live) hit region — on
/// for the hovered card and while the card's menu is open.
///
/// The meta row reads `process · ⎇ branch · cwd`, except that a state that
/// waits on the person leads it in bold (`approval needed · …`): the row is
/// cut from the right, so whatever leads it survives a narrow sidebar or a
/// large sidebar font.
#[allow(clippy::too_many_arguments)]
fn emit_card_text(
    out: &mut Vec<SidebarTextRun>,
    rects: &CardRects,
    card: &SessionCard,
    lines: &CardLines,
    to_cell: &impl Fn(u32, u32) -> (u16, u16),
    palette: &[Rgb; 256],
    ink: &SidebarInk,
    renaming: Option<&str>,
    menu_hint: bool,
) {
    // Keep every status shape in the same one-cell Nerd Font slot so changing
    // state never shifts the project name horizontally.
    let (status_glyph, status_fg) = status_indicator(ink, status_dot(card));
    out.extend(window_run(
        to_cell,
        rects.dot,
        status_glyph.to_string(),
        status_fg,
        false,
    ));
    out.extend(window_run(
        to_cell,
        rects.icon,
        icon_glyph(card.icon).to_string(),
        icon_color(ink, card.icon),
        false,
    ));
    let (name_text, name_fg) = match renaming {
        // Inline rename (FR-7): the buffer plus a caret, in the accent color.
        Some(buffer) => (format!("{buffer}▏"), ink.accent),
        None => (lines.name.clone(), ink.fg),
    };
    // Updated-time, right-aligned on the name row; the name stops a column
    // short of it (and of the `…` menu glyph), ellipsized, so the two never
    // run together. With no time shown, the name takes its column.
    let updated = right_aligned_run(to_cell, rects.updated, lines.updated.clone(), ink.dim);
    let name_rect = if updated.is_some() || rects.updated.w == 0 {
        rects.name_line
    } else {
        SidebarRect::new(
            rects.name_line.x,
            rects.name_line.y,
            rects.updated.right().saturating_sub(rects.name_line.x),
            rects.name_line.h,
        )
    };
    // Fit the name before it becomes a run, so the generic right-clip in
    // `window_run` never sees an over-long rename buffer (it would drop the
    // buffer's tail and caret, which a later left-clip cannot recover).
    let (name_col, _) = to_cell(name_rect.x, name_rect.y);
    let mut end = to_cell(name_rect.x + name_rect.w, name_rect.y).0;
    if let Some(time) = updated.as_ref() {
        end = end.min(time.col.saturating_sub(1));
    }
    if menu_hint && rects.menu_button.w > 0 {
        end = end.min(
            to_cell(rects.menu_button.x, rects.menu_button.y)
                .0
                .saturating_sub(1),
        );
    }
    let room = end.saturating_sub(name_col) as usize;
    // A rename keeps its caret in view: clip the buffer from the left.
    let name_text = if renaming.is_some() {
        clip_run_text_left(&name_text, room)
    } else {
        clip_run_text(&name_text, room)
    };
    let name_run = window_run(to_cell, name_rect, name_text, name_fg, true);
    out.extend(name_run);
    out.extend(updated);
    // The `…` menu affordance (its hit region is always live; the glyph shows
    // on hover / while its menu is open). Emitted after the name/time for the
    // same overflow-overwrite reason.
    if menu_hint {
        out.extend(window_run(
            to_cell,
            rects.menu_button,
            "⋯".to_string(),
            ink.dim,
            false,
        ));
    }

    // An open rename shows its keys where the meta row was, in the tab
    // title prompt's wording.
    if renaming.is_some() {
        out.extend(window_run(
            to_cell,
            rects.meta,
            crate::macos_overlay::TITLE_PROMPT_HINT.to_string(),
            ink.dim,
            false,
        ));
    } else if rects.meta.w > 0 && rects.meta.h > 0 {
        emit_meta_row(out, rects.meta, card, lines, to_cell, ink);
    }

    // The first preview row carries the auto-approve audit summary when
    // present; remaining rows show last-output preview in their original ANSI
    // colors. Rows the card has no preview line for stay blank.
    let audit = card.auto_approve_audit.back().map(|entry| {
        format!(
            "AUTO APPROVED {} · {} {}",
            card.auto_approve_audit.len(),
            entry.agent,
            entry.prompt
        )
    });
    let mut preview_index = 0;
    for (row_index, rect) in rects.preview.iter().enumerate() {
        if row_index == 0
            && let Some(audit) = audit.as_ref()
        {
            out.extend(window_run(to_cell, *rect, audit.clone(), ink.accent, false));
            continue;
        }
        let Some(line) = card.preview.get(preview_index) else {
            continue;
        };
        preview_index += 1;
        let mut text = String::new();
        for span in line {
            text.push_str(&sgr_fg(resolve_preview_color(span.fg, palette, ink)));
            text.push_str(&span.text);
        }
        let fg = line
            .first()
            .map(|span| resolve_preview_color(span.fg, palette, ink))
            .unwrap_or(ink.dim);
        out.extend(window_run(to_cell, *rect, text, fg, false));
    }
}

/// The state word that leads a card's meta row: set only while the card
/// waits on the person — an agent's reported approval, question or failure,
/// or an unread notification. The tone is the attention red; the caller
/// draws it bold, so the state never rests on colour alone.
fn waiting_lead(card: &SessionCard) -> Option<&'static str> {
    match &card.agent_status {
        Some(status) if status.state.needs_attention() => Some(status.state.label()),
        _ if card.attention => Some(ATTENTION_LABEL),
        _ => None,
    }
}

/// The meta row: `[lead · ][AUTO ON · ]badge[ · state][ · detail][ · ⎇ branch][ · cwd]`.
/// The lead is its own bold run; everything after it is one run recoloured
/// inline. The cwd is fitted to the columns left after the rest, keeping its
/// root and tail (middle-truncated) instead of losing the tail to the row's
/// right-edge cut.
fn emit_meta_row(
    out: &mut Vec<SidebarTextRun>,
    meta: SidebarRect,
    card: &SessionCard,
    lines: &CardLines,
    to_cell: &impl Fn(u32, u32) -> (u16, u16),
    ink: &SidebarInk,
) {
    let (left_col, row) = to_cell(meta.x, meta.y);
    let right_col = to_cell(meta.x + meta.w, meta.y).0;
    let mut cols = right_col.saturating_sub(left_col) as usize;
    let mut col = left_col;
    let lead = waiting_lead(card);
    if let Some(lead) = lead {
        let text = clip_run_text(lead, cols);
        let width = unicode_width::UnicodeWidthStr::width(text.as_str());
        out.push(SidebarTextRun {
            col,
            row,
            text,
            fg: ink.red,
            bg: None,
            bold: true,
        });
        col = col.saturating_add(width as u16);
        cols = cols.saturating_sub(width);
    }
    if cols == 0 {
        return;
    }

    let (badge, badge_fg) = if lines.remote_unsupported {
        ("PROCESS N/A".to_string(), ink.dim)
    } else {
        process_badge(ink, card.agent.kind, &lines.process, card.busy)
    };
    let mut text = String::new();
    let mut run_fg = badge_fg;
    if lead.is_some() {
        text.push_str(&sgr_fg(ink.dim));
        text.push_str(" · ");
        run_fg = ink.dim;
    }
    if lines.remote_unsupported {
        text.push_str(&sgr_fg(ink.dim));
        text.push_str("AUTO N/A · ");
    } else if card.auto_approve_enabled {
        text.push_str(&sgr_fg(ink.accent));
        text.push_str("AUTO ON");
        text.push_str(&sgr_fg(ink.dim));
        text.push_str(" · ");
        if lead.is_none() {
            run_fg = ink.accent;
        }
    }
    text.push_str(&sgr_fg(badge_fg));
    text.push_str(&badge);
    // A state that does not wait on the person follows the badge in a quiet
    // tone: `running` in the badge's own colour, an ended turn neutral.
    if let Some(status) = card
        .agent_status
        .as_ref()
        .filter(|status| !status.state.needs_attention())
    {
        let tone = if status.state == noa_grid::AgentState::Finished {
            ink.dim
        } else {
            badge_fg
        };
        text.push_str(&sgr_fg(tone));
        text.push_str(" · ");
        text.push_str(status.state.label());
        if card.turn_unseen && status.state == noa_grid::AgentState::Finished {
            text.push_str(&sgr_fg(ink.fg));
            text.push_str(", ");
            text.push_str(UNSEEN_LABEL);
        }
    }
    if let Some(status) = card
        .agent_status
        .as_ref()
        .filter(|status| !status.detail.is_empty())
    {
        text.push_str(&sgr_fg(ink.dim));
        text.push_str(" · ");
        text.push_str(&status.detail);
    }
    if !lines.branch.is_empty() {
        text.push_str(&sgr_fg(ink.dim));
        text.push_str(" · ⎇ ");
        text.push_str(&lines.branch);
    }
    if !lines.cwd.is_empty() {
        let used = visible_width(&text);
        let room = cols.saturating_sub(used + 3);
        if room >= CWD_MIN_COLS {
            text.push_str(&sgr_fg(ink.dim));
            text.push_str(" · ");
            text.push_str(&crate::sidebar::format_cwd(&lines.cwd, None, room));
        }
    }
    out.push(SidebarTextRun {
        col,
        row,
        text: clip_run_text(&text, cols),
        fg: run_fg,
        bg: None,
        bold: false,
    });
}

/// Below this many columns a cwd is left off the meta row rather than shown
/// as a bare `~/…`.
const CWD_MIN_COLS: usize = 6;

/// The display width of `text`, skipping inline SGR escapes.
fn visible_width(text: &str) -> usize {
    let mut cols = 0;
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
            continue;
        }
        cols += unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
    }
    cols
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_store::{PreviewSpan, SessionStore, WallClock};
    use noa_core::Color;

    #[test]
    fn top_clipped_progress_card_uses_overlay() {
        assert!(sidebar_card_uses_overlay(false, true, true));
    }

    #[test]
    fn partial_card_without_a_visible_progress_edge_stays_on_the_band() {
        assert!(!sidebar_card_uses_overlay(false, true, false));
        assert!(!sidebar_card_uses_overlay(false, false, true));
    }

    #[test]
    fn full_card_always_uses_overlay() {
        assert!(sidebar_card_uses_overlay(true, false, false));
    }

    fn wall(hour: u32, minute: u32) -> WallClock {
        WallClock {
            year: 2026,
            month: 7,
            day: 8,
            hour,
            minute,
        }
    }

    /// A 10x20-cell grid with no padding, so `px_to_cell(x, y)` is simply
    /// `(x / 10, y / 20)` clamped into the grid — a stable fixture for the
    /// positioning helpers.
    fn cell_at() -> impl Fn(u32, u32) -> (u16, u16) {
        move |x, y| {
            px_to_cell(
                x,
                y,
                0.0,
                0.0,
                10.0,
                20.0,
                GridSize {
                    cols: 100,
                    rows: 100,
                },
            )
        }
    }

    #[test]
    fn px_to_cell_maps_origin_and_rounds_to_nearest_cell() {
        assert_eq!(
            px_to_cell(
                0,
                0,
                0.0,
                0.0,
                10.0,
                20.0,
                GridSize {
                    cols: 100,
                    rows: 100
                }
            ),
            (0, 0)
        );
        // 24px / 10 = 2.4 → col 2; 30px / 20 = 1.5 → row 2 (round half up).
        assert_eq!(
            px_to_cell(
                24,
                30,
                0.0,
                0.0,
                10.0,
                20.0,
                GridSize {
                    cols: 100,
                    rows: 100
                }
            ),
            (2, 2)
        );
    }

    #[test]
    fn px_to_cell_applies_padding_origin() {
        // With an 8px left pad, x=18 sits one cell past the padding origin.
        assert_eq!(
            px_to_cell(
                18,
                0,
                8.0,
                0.0,
                10.0,
                20.0,
                GridSize {
                    cols: 100,
                    rows: 100
                }
            ),
            (1, 0)
        );
    }

    #[test]
    fn px_to_cell_clamps_to_grid_bounds() {
        let grid = GridSize { cols: 4, rows: 3 };
        assert_eq!(px_to_cell(9999, 9999, 0.0, 0.0, 10.0, 20.0, grid), (3, 2));
        // A negative logical position (x below the padding origin) clamps to 0.
        assert_eq!(px_to_cell(0, 0, 50.0, 50.0, 10.0, 20.0, grid), (0, 0));
    }

    #[test]
    fn window_run_rejects_empty_rect_or_text() {
        let to_cell = cell_at();
        assert!(
            window_run(
                &to_cell,
                SidebarRect::new(0, 0, 0, 20),
                "x".into(),
                Rgb::new(1, 2, 3),
                false
            )
            .is_none()
        );
        assert!(
            window_run(
                &to_cell,
                SidebarRect::new(0, 0, 10, 0),
                "x".into(),
                Rgb::new(1, 2, 3),
                false
            )
            .is_none()
        );
        assert!(
            window_run(
                &to_cell,
                SidebarRect::new(0, 0, 10, 20),
                String::new(),
                Rgb::new(1, 2, 3),
                false
            )
            .is_none()
        );
    }

    #[test]
    fn window_run_positions_and_carries_style() {
        let to_cell = cell_at();
        let run = window_run(
            &to_cell,
            SidebarRect::new(20, 40, 30, 20),
            "hi".into(),
            Rgb::new(9, 8, 7),
            true,
        )
        .unwrap();
        assert_eq!((run.col, run.row), (2, 2));
        assert_eq!(run.text, "hi");
        assert_eq!(run.fg, Rgb::new(9, 8, 7));
        assert!(run.bold);
        assert_eq!(run.bg, None);
    }

    #[test]
    fn right_aligned_run_backs_off_by_display_width() {
        let to_cell = cell_at();
        // Rect spans cols [1, 6); "12分前" is 3 wide (2) + 2 ascii = width 8?
        // Use a plain ASCII string for a deterministic width: "3m" → width 2.
        let run = right_aligned_run(
            &to_cell,
            SidebarRect::new(10, 0, 50, 20),
            "3m".into(),
            Rgb::new(1, 1, 1),
        )
        .unwrap();
        // Right edge is col 6 (x=60), backed off by width 2 → col 4.
        assert_eq!(run.col, 4);
        assert_eq!(run.row, 0);
    }

    #[test]
    fn right_aligned_run_counts_wide_chars_as_two() {
        let to_cell = cell_at();
        // "昨日" is two wide chars → display width 4.
        let run = right_aligned_run(
            &to_cell,
            SidebarRect::new(0, 0, 100, 20),
            "昨日".into(),
            Rgb::new(1, 1, 1),
        )
        .unwrap();
        // Right edge col 10 (x=100) minus width 4 → col 6.
        assert_eq!(run.col, 6);
    }

    #[test]
    fn right_aligned_run_clamps_to_left_edge_when_too_wide() {
        let to_cell = cell_at();
        // A string wider than the rect can't push the column below the left edge.
        let run = right_aligned_run(
            &to_cell,
            SidebarRect::new(20, 0, 20, 20),
            "wwwwwwww".into(),
            Rgb::new(1, 1, 1),
        )
        .unwrap();
        assert_eq!(run.col, 2); // left edge = x 20 → col 2
    }

    #[test]
    fn right_aligned_run_rejects_empty() {
        let to_cell = cell_at();
        assert!(
            right_aligned_run(
                &to_cell,
                SidebarRect::new(0, 0, 0, 20),
                "x".into(),
                Rgb::new(1, 1, 1)
            )
            .is_none()
        );
        assert!(
            right_aligned_run(
                &to_cell,
                SidebarRect::new(0, 0, 10, 20),
                String::new(),
                Rgb::new(1, 1, 1)
            )
            .is_none()
        );
    }

    #[test]
    fn resolve_preview_color_maps_each_color_kind() {
        let mut palette = [Rgb::new(0, 0, 0); 256];
        palette[5] = Rgb::new(50, 60, 70);
        let ink = test_ink();
        assert_eq!(
            resolve_preview_color(Color::Default, &palette, &ink),
            ink.dim
        );
        assert_eq!(
            resolve_preview_color(Color::Palette(5), &palette, &ink),
            Rgb::new(50, 60, 70)
        );
        assert_eq!(
            resolve_preview_color(Color::Rgb(Rgb::new(1, 2, 3)), &palette, &ink),
            Rgb::new(1, 2, 3)
        );
    }

    #[test]
    fn sgr_fg_emits_truecolor_escape() {
        assert_eq!(sgr_fg(Rgb::new(10, 20, 30)), "\x1b[38;2;10;20;30m");
    }

    fn store_card(busy: bool, process: &str) -> SessionCard {
        let mut store = SessionStore::new();
        let id = SessionCardId::new(SessionWindowId(1), PaneId::new(0));
        store.apply(SessionDelta::Upsert {
            id,
            seq: 1,
            name: "build".to_string(),
            cwd: "/Users/dev/proj".to_string(),
            busy,
            updated_at: wall(10, 0),
            preview: Some(vec![vec![PreviewSpan {
                text: "output".to_string(),
                fg: Color::Default,
            }]]),
        });
        store.apply(SessionDelta::Process {
            id,
            process: Some(process.to_string()),
        });
        store.get(&id).unwrap().clone()
    }

    #[test]
    fn status_indicator_uses_distinct_shapes_and_colors() {
        let ink = test_ink();
        let cases = [
            (StatusDot::Blue, "\u{f04b}", ink.blue),
            (StatusDot::Green, "\u{f10c}", ink.green),
            (StatusDot::Yellow, "\u{f0f3}", ink.yellow),
            (StatusDot::Red, "\u{f12a}", ink.red),
            (StatusDot::Ended, "\u{f04d}", ink.dim),
        ];
        for (status, expected_glyph, expected_color) in cases {
            let (glyph, color) = status_indicator(&ink, status);
            assert_eq!(glyph, expected_glyph);
            assert_eq!(color, expected_color);
        }
    }

    #[test]
    fn status_rail_is_categorical_and_follows_attention_precedence() {
        let mut card = store_card(false, "cargo");
        assert_eq!(card_status_rail(&test_ink(), &card), None);

        card.busy = true;
        assert_eq!(
            card_status_rail(&test_ink(), &card).map(|rail| rail.kind),
            Some(StatusRailKind::Activity)
        );
        card.unread_bell = true;
        assert_eq!(
            card_status_rail(&test_ink(), &card).map(|rail| rail.kind),
            Some(StatusRailKind::UnreadBell)
        );
        card.attention = true;
        assert_eq!(
            card_status_rail(&test_ink(), &card).map(|rail| rail.kind),
            Some(StatusRailKind::Attention)
        );
    }

    /// The inks over a black terminal background under the dark chrome,
    /// independent of whichever palette another test installed.
    fn test_ink() -> SidebarInk {
        SidebarInk::derive(Rgb::new(0, 0, 0), crate::chrome::CHROME_DARK)
    }

    /// Non-zero sub-rects so every run region emits; one preview row.
    /// A card as wide as the default 360-point sidebar's (36 cells here).
    fn card_rects() -> CardRects {
        CardRects {
            id: SessionCardId::new(SessionWindowId(1), PaneId::new(0)),
            bounds: SidebarRect::new(0, 0, 360, 120),
            icon: SidebarRect::new(10, 0, 20, 20),
            name_line: SidebarRect::new(30, 0, 290, 20),
            meta: SidebarRect::new(10, 40, 340, 20),
            preview: vec![SidebarRect::new(10, 60, 340, 20)],
            updated: SidebarRect::new(260, 0, 80, 20),
            dot: SidebarRect::new(0, 0, 10, 20),
            menu_button: SidebarRect::new(340, 0, 20, 20),
        }
    }

    #[test]
    fn a_long_name_stops_before_the_updated_time_with_an_ellipsis() {
        let card = store_card(false, "cargo");
        let mut lines = card_lines(&card, wall(10, 3), None, None);
        lines.name = "A really long manual title for the third session".to_string();
        let palette = [Rgb::new(0, 0, 0); 256];
        let to_cell = cell_at();
        let mut out = Vec::new();
        emit_card_text(
            &mut out,
            &card_rects(),
            &card,
            &lines,
            &to_cell,
            &palette,
            &test_ink(),
            None,
            false,
        );
        let name = out.iter().find(|run| run.bold).expect("name run");
        let time = out
            .iter()
            .find(|run| run.text == lines.updated)
            .expect("updated-time run");
        assert!(name.text.ends_with('\u{2026}'), "{:?}", name.text);
        let name_end =
            name.col as usize + unicode_width::UnicodeWidthStr::width(name.text.as_str());
        assert!(
            name_end < time.col as usize,
            "name {name_end} runs into time {}",
            time.col
        );
    }

    #[test]
    fn an_overlong_rename_keeps_its_tail_and_caret_in_view() {
        let card = store_card(false, "cargo");
        let lines = card_lines(&card, wall(10, 3), None, None);
        let palette = [Rgb::new(0, 0, 0); 256];
        let to_cell = cell_at();
        let buffer = "a rename buffer far wider than the card's name line END";
        let mut out = Vec::new();
        emit_card_text(
            &mut out,
            &card_rects(),
            &card,
            &lines,
            &to_cell,
            &palette,
            &test_ink(),
            Some(buffer),
            false,
        );
        let name = out.iter().find(|run| run.bold).expect("name run");
        assert!(name.text.starts_with('\u{2026}'), "{:?}", name.text);
        assert!(name.text.ends_with("END\u{258f}"), "{:?}", name.text);
        assert_eq!(name.text.matches('\u{2026}').count(), 1, "{:?}", name.text);
    }

    #[test]
    fn clipping_counts_only_visible_text_and_keeps_escapes() {
        let red = sgr_fg(Rgb::new(255, 0, 0));
        let text = format!("abc{red}defgh");
        assert_eq!(clip_run_text(&text, 8), text);
        assert_eq!(clip_run_text(&text, 5), format!("abc{red}d\u{2026}"));
        assert_eq!(
            clip_run_text_left("rename buffer\u{258f}", 6),
            "\u{2026}ffer\u{258f}"
        );
    }

    #[test]
    fn emit_card_text_emits_bold_name_run() {
        let card = store_card(false, "cargo");
        let lines = card_lines(&card, wall(10, 3), None, None);
        let palette = [Rgb::new(0, 0, 0); 256];
        let to_cell = cell_at();
        let mut out = Vec::new();
        emit_card_text(
            &mut out,
            &card_rects(),
            &card,
            &lines,
            &to_cell,
            &palette,
            &test_ink(),
            None,
            false,
        );

        let name = out.iter().find(|r| r.text == "build").expect("name run");
        assert!(name.bold, "the card name renders bold");
        assert_eq!(name.fg, test_ink().fg);
    }

    #[test]
    fn emit_card_text_shows_updated_time_when_idle() {
        let card = store_card(false, "cargo");
        let lines = card_lines(&card, wall(10, 3), None, None);
        assert!(
            !lines.updated.is_empty(),
            "idle card carries a relative time"
        );
        let palette = [Rgb::new(0, 0, 0); 256];
        let to_cell = cell_at();
        let mut out = Vec::new();
        emit_card_text(
            &mut out,
            &card_rects(),
            &card,
            &lines,
            &to_cell,
            &palette,
            &test_ink(),
            None,
            false,
        );
        assert!(
            out.iter().any(|r| r.text == lines.updated),
            "the updated-time run is emitted for an idle card"
        );
    }

    #[test]
    fn emit_card_text_hides_updated_time_when_busy() {
        let card = store_card(true, "cargo");
        let lines = card_lines(&card, wall(10, 3), None, None);
        assert!(lines.updated.is_empty(), "a busy card has no relative time");
        let palette = [Rgb::new(0, 0, 0); 256];
        let to_cell = cell_at();
        let mut out = Vec::new();
        emit_card_text(
            &mut out,
            &card_rects(),
            &card,
            &lines,
            &to_cell,
            &palette,
            &test_ink(),
            None,
            false,
        );
        // With an empty updated string, no right-aligned time run is produced.
        assert!(
            out.iter().all(|r| !r.text.is_empty()),
            "no empty-text run is emitted"
        );
    }

    #[test]
    fn emit_card_text_uses_neutral_notification_copy_for_attention() {
        let mut card = store_card(true, "claude");
        card.attention = true;
        let lines = card_lines(&card, wall(10, 3), None, None);
        let palette = [Rgb::new(0, 0, 0); 256];
        let to_cell = cell_at();
        let mut out = Vec::new();
        emit_card_text(
            &mut out,
            &card_rects(),
            &card,
            &lines,
            &to_cell,
            &palette,
            &test_ink(),
            None,
            false,
        );

        assert!(out.iter().any(|run| run.text.contains(ATTENTION_LABEL)));
        assert!(out.iter().all(|run| !run.text.contains("応答待ち")));
    }

    #[test]
    fn emit_card_text_renaming_replaces_name_with_caret_in_accent() {
        let card = store_card(false, "cargo");
        let lines = card_lines(&card, wall(10, 3), None, None);
        let palette = [Rgb::new(0, 0, 0); 256];
        let to_cell = cell_at();
        let mut out = Vec::new();
        emit_card_text(
            &mut out,
            &card_rects(),
            &card,
            &lines,
            &to_cell,
            &palette,
            &test_ink(),
            Some("foo"),
            false,
        );

        let rename = out
            .iter()
            .find(|r| r.text.starts_with("foo"))
            .expect("rename run");
        assert!(rename.text.contains('▏'), "the rename buffer shows a caret");
        assert_eq!(rename.fg, test_ink().accent);
        assert!(
            out.iter().all(|r| r.text != "build"),
            "the original name is replaced"
        );
    }

    #[test]
    fn emit_card_text_menu_hint_emits_ellipsis_glyph() {
        let card = store_card(false, "cargo");
        let lines = card_lines(&card, wall(10, 3), None, None);
        let palette = [Rgb::new(0, 0, 0); 256];
        let to_cell = cell_at();

        let mut with_hint = Vec::new();
        emit_card_text(
            &mut with_hint,
            &card_rects(),
            &card,
            &lines,
            &to_cell,
            &palette,
            &test_ink(),
            None,
            true,
        );
        assert!(
            with_hint.iter().any(|r| r.text == "⋯"),
            "menu hint shows the ⋯ glyph"
        );

        let mut without_hint = Vec::new();
        emit_card_text(
            &mut without_hint,
            &card_rects(),
            &card,
            &lines,
            &to_cell,
            &palette,
            &test_ink(),
            None,
            false,
        );
        assert!(
            without_hint.iter().all(|r| r.text != "⋯"),
            "no ⋯ glyph without the hint"
        );
    }

    #[test]
    fn remote_card_names_process_and_auto_approve_as_unsupported() {
        let card = store_card(false, "idle");
        let mut lines = card_lines(&card, wall(10, 3), None, None);
        lines.remote_unsupported = true;
        let palette = [Rgb::new(0, 0, 0); 256];
        let to_cell = cell_at();
        let mut out = Vec::new();
        emit_card_text(
            &mut out,
            &card_rects(),
            &card,
            &lines,
            &to_cell,
            &palette,
            &test_ink(),
            None,
            false,
        );

        assert!(
            out.iter()
                .any(|run| { run.text.contains("AUTO N/A") && run.text.contains("PROCESS N/A") })
        );
    }

    fn report(card: &mut SessionCard, state: noa_grid::AgentState, detail: &str) {
        card.agent_status = Some(noa_grid::AgentStatus {
            state,
            detail: detail.to_string(),
            blocked: None,
            app: None,
        });
    }

    fn meta_runs(card: &SessionCard, meta_px: u32) -> Vec<SidebarTextRun> {
        let mut lines = card_lines(card, wall(10, 3), None, None);
        lines.branch = "feature/a-long-branch".to_string();
        let mut rects = card_rects();
        rects.meta = SidebarRect::new(10, 40, meta_px, 20);
        let mut out = Vec::new();
        emit_card_text(
            &mut out,
            &rects,
            card,
            &lines,
            &cell_at(),
            &[Rgb::new(0, 0, 0); 256],
            &test_ink(),
            None,
            false,
        );
        out.retain(|run| run.row == 2);
        out
    }

    // SB-3: the state that waits on the person leads the meta row in bold,
    // so a narrow sidebar or a large sidebar font cuts the detail, the
    // branch and the cwd first — never the state.
    #[test]
    fn a_waiting_state_leads_the_meta_row_in_bold_and_survives_a_narrow_card() {
        let mut card = store_card(false, "claude");
        card.auto_approve_enabled = true;
        report(
            &mut card,
            noa_grid::AgentState::Permission,
            "Bash: cargo test --workspace",
        );
        let runs = meta_runs(&card, 160);
        let lead = &runs[0];
        assert_eq!(lead.text, "approval needed");
        assert!(lead.bold);
        assert_eq!(lead.fg, test_ink().red);
        let rest = &runs[1];
        assert_eq!(rest.col, lead.col + 15);
        assert!(rest.text.ends_with('\u{2026}'), "{:?}", rest.text);
        let wide = meta_runs(&card, 2000);
        let all: String = wide.iter().map(|run| run.text.as_str()).collect();
        for part in [
            "AUTO ON",
            "Claude Code",
            "Bash: cargo test",
            "feature/a-long-branch",
        ] {
            assert!(all.contains(part), "{part} missing from {all:?}");
        }
    }

    // SB-2: a finished turn is neither urgent nor a success: no bold lead,
    // no red, and the word is in the neutral dim tone.
    #[test]
    fn a_finished_turn_is_neutral() {
        let mut card = store_card(false, "claude");
        report(&mut card, noa_grid::AgentState::Finished, "");
        let ink = test_ink();
        let runs = meta_runs(&card, 2000);
        assert_eq!(runs.len(), 1);
        assert!(!runs[0].bold);
        let neutral = format!("{} · response ended", sgr_fg(ink.dim));
        assert!(runs[0].text.contains(&neutral), "{:?}", runs[0].text);
        assert!(!runs[0].text.contains(&sgr_fg(ink.red)));
        assert_eq!(status_indicator(&ink, status_dot(&card)).1, ink.dim);
    }

    // R-4: an ended turn nobody has read says so in a word and a glyph, in
    // neutral tones: never red, never bold, never a lead.
    #[test]
    fn an_unseen_ended_turn_says_so_without_becoming_urgent() {
        let mut card = store_card(false, "claude");
        report(&mut card, noa_grid::AgentState::Finished, "");
        card.turn_unseen = true;
        let ink = test_ink();
        let runs = meta_runs(&card, 2000);
        assert_eq!(runs.len(), 1);
        assert!(!runs[0].bold);
        let word = format!("response ended{}, unseen", sgr_fg(ink.fg));
        assert!(runs[0].text.contains(&word), "{:?}", runs[0].text);
        assert!(!runs[0].text.contains(&sgr_fg(ink.red)));
        let (glyph, fg) = status_indicator(&ink, status_dot(&card));
        assert_eq!(fg, ink.fg);
        assert_ne!(glyph, status_indicator(&ink, StatusDot::Ended).0);
        assert_eq!(card_status_rail(&ink, &card), None);
    }

    // SB-10: the cwd is fitted by display width to the room the row has
    // left, keeping its root and its last segment.
    #[test]
    fn the_cwd_keeps_its_tail_in_the_room_the_meta_row_leaves() {
        let mut card = store_card(false, "zsh");
        card.cwd = "/Users/dev/リポジトリ/プロジェクト/ノア".to_string();
        let mut lines = card_lines(&card, wall(10, 3), Some("/Users/dev"), None);
        lines.branch.clear();
        let mut rects = card_rects();
        rects.meta = SidebarRect::new(10, 40, 260, 20);
        let mut out = Vec::new();
        emit_card_text(
            &mut out,
            &rects,
            &card,
            &lines,
            &cell_at(),
            &[Rgb::new(0, 0, 0); 256],
            &test_ink(),
            None,
            false,
        );
        let meta = out.iter().find(|run| run.row == 2).expect("meta run");
        assert!(meta.text.ends_with("/ノア"), "{:?}", meta.text);
        assert!(meta.text.contains("~/…/"), "{:?}", meta.text);
        assert!(visible_width(&meta.text) <= 26, "{:?}", meta.text);
    }

    // SB-10: a name may use the time column when no time is shown.
    #[test]
    fn a_busy_card_name_uses_the_empty_time_column() {
        let card = store_card(true, "cargo");
        let mut lines = card_lines(&card, wall(10, 3), None, None);
        assert!(lines.updated.is_empty());
        lines.name = "a name exactly long enough to need the time col".to_string();
        let mut out = Vec::new();
        emit_card_text(
            &mut out,
            &card_rects(),
            &card,
            &lines,
            &cell_at(),
            &[Rgb::new(0, 0, 0); 256],
            &test_ink(),
            None,
            false,
        );
        let name = out.iter().find(|run| run.bold).expect("name run");
        assert!(
            name.col as usize + visible_width(&name.text) > 32,
            "{:?}",
            name.text
        );
    }

    #[test]
    fn attention_flash_tints_both_resting_and_selected_backgrounds() {
        let panel = Rgb::new(10, 20, 30);
        let resting = sidebar_attention_flash_card_bg(panel, false);
        let selected = sidebar_attention_flash_card_bg(panel, true);

        assert_ne!(resting, sidebar_card_bg(panel));
        assert_ne!(selected, sidebar_selected_card_bg(panel));
        assert_ne!(selected, resting);
    }
}
