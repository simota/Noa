// On macOS the modal overlays render as native AppKit cards
// (`crate::macos_overlay`), so this file's wgpu modal-card slice (the four
// `draw_*_card` composites and their helpers) is the non-macOS fallback and
// compiles as dead code there. The scrollbar thumbs / bell flash / sidebar
// helpers below stay live on every platform.
#![cfg_attr(target_os = "macos", allow(dead_code))]

use noa_render::{OverlayStyle, command_palette_layout, confirm_dialog_layout};
use std::fmt::Write as _;

use super::render::ensure_scratch;
use super::*;
use crate::theme_settings::{
    CURRENT_THEME_NOTE, FOOTER_KEY_BACKTAB, GLASS_MANAGED_NOTE, INVALID_VALUE_NOTE, Liveness,
    RowDraft, SettingsListItem, SettingsRowKind, Swatch, ThemeSettings, ThemeSettingsMode,
    attribute_chip_segments, contrast_label, footer_hint_list, match_count_label, sample_lines,
    sample_swatches, settings_list_window, settings_row_display_value, unsaved_label,
};

/// Corner radius (logical px) of a modal overlay card (H) — the shared
/// large-card chrome radius.
const PALETTE_CARD_CORNER_RADIUS: f32 = crate::chrome::RADIUS_LG;
/// Outer soft drop-shadow width (logical px) of a modal card (H).
const PALETTE_CARD_GLOW_WIDTH: f32 = 18.0;
/// Peak opacity of the card's drop shadow (fades to 0 over the glow width).
const PALETTE_CARD_SHADOW_ALPHA: f32 = 0.65;
/// Interior padding between the card edge and the text block, in cell units
/// (horizontal is in `cell_w`, vertical in `cell_h`), so the query row and
/// list breathe instead of hugging the rounded border.
const PALETTE_CARD_PAD_X_CELLS: f32 = 1.25;
const PALETTE_CARD_PAD_Y_CELLS: f32 = 0.5;
/// Opacity of the modal scrim dimming the pane behind an open modal.
const PALETTE_SCRIM_ALPHA: u8 = 72;

/// Lazily (re)build the reused modal-card renderer + card pipeline for this
/// surface format, or when a font-size change moves the interior padding.
/// With the padding, grid cell (c,r) maps to texture pixel (pad + c*cell_w,
/// pad + r*cell_h) and the scratch is the block size plus the padded rim.
/// `font_px` is the pixel size of the window this card is being drawn into.
/// The shared overlay renderer is keyed on it as well as on format and
/// padding: modal cards rasterize terminal cells, so a card drawn with
/// another window's grid would carry that window's glyph size, geometry and
/// atlas into this one. Under mixed DPI that is visible as a card whose text
/// does not match the pane behind it.
fn ensure_overlay_card_gpu(
    gpu: &mut GpuState,
    surface_format: wgpu::TextureFormat,
    interior: GridPadding,
    font_px: f32,
) {
    if gpu
        .palette_renderer
        .as_ref()
        .is_none_or(|renderer| renderer.target_format() != surface_format)
        || gpu.palette_padding != interior
        || gpu.palette_font_px != font_px
    {
        let pipelines = gpu.pipelines.get(&gpu.device, surface_format);
        let font_atlases = gpu.font_atlases.get(
            &gpu.device,
            &gpu.queue,
            surface_format,
            gpu.fonts.get(font_px),
        );
        gpu.palette_renderer = Renderer::with_pipelines(
            &gpu.device,
            &gpu.queue,
            &pipelines,
            &font_atlases,
            gpu.fonts.get_mut(font_px),
            interior,
        )
        .ok();
        gpu.palette_padding = interior;
        gpu.palette_font_px = font_px;
    }
    ensure_card_pipeline(gpu, surface_format);
}

/// Ensure just the rounded-card pipeline exists — for composites that need no
/// mini-grid renderer (the scrollbar thumb and the visual-bell flash).
fn ensure_card_pipeline(gpu: &mut GpuState, surface_format: wgpu::TextureFormat) {
    if gpu
        .palette_card
        .as_ref()
        .is_none_or(|card| card.format != surface_format)
    {
        gpu.palette_card = Some(OverviewChromeCardPipeline {
            format: surface_format,
            // Overlay cards float over the terminal grid and blend with it;
            // their translucency comes from `OverlayStyle`'s surface alpha,
            // not from rewriting the window's alpha channel.
            glass: false,
            pipeline: CardPipeline::new(
                &gpu.device,
                surface_format,
                wgpu::BlendState::ALPHA_BLENDING,
            ),
        });
    }
}

/// Ensure `slot` holds a 1x1 texture of exactly `rgba` (straight, the alpha
/// carries the overlay's opacity), creating it on first use.
/// Returns whether it actually built the texture (`false` if `slot` was
/// already `Some`), so `ChromeTextures` call sites can feed
/// [`ChromeTextures::record_rebuild`] (NFR-2/AC-18).
#[must_use]
fn ensure_tint_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    slot: &mut Option<(wgpu::Texture, wgpu::TextureView)>,
    label: &'static str,
    rgba: [u8; 4],
) -> bool {
    if slot.is_some() {
        return false;
    }
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        &rgba,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(4),
            rows_per_image: Some(1),
        },
        wgpu::Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        },
    );
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    *slot = Some((texture, view));
    true
}

/// Straight display-space `[f32; 4]` (an [`OverlayStyle`] getter) back to the
/// 8-bit `Rgb` the synthetic-terminal feed path wants.
fn rgb_from_rgba(c: [f32; 4]) -> Rgb {
    Rgb::new(
        (c[0] * 255.0).round() as u8,
        (c[1] * 255.0).round() as u8,
        (c[2] * 255.0).round() as u8,
    )
}

/// Ensure the shared 1x1 scrim texture exists (its alpha carries the modal
/// scrim opacity), plus the drop-shadow source every card composite needs.
fn ensure_scrim(gpu: &mut GpuState) {
    let GpuState {
        device,
        queue,
        palette_scrim,
        ..
    } = gpu;
    // Not `ChromeTextures`-tracked: the scrim is a flat translucent black at
    // every theme, so it never needs invalidating on a theme swap.
    let _ = ensure_tint_texture(
        device,
        queue,
        palette_scrim,
        "noa-command-palette-scrim",
        [0, 0, 0, PALETTE_SCRIM_ALPHA],
    );
    ensure_shadow_source(gpu);
}

/// Ensure the fully transparent 1x1 source the drop-shadow pass samples
/// exists (see [`GpuState::palette_shadow_source`]). Separate from
/// [`ensure_scrim`] because the toast card needs it without wanting the
/// modal scrim — it dims nothing.
fn ensure_shadow_source(gpu: &mut GpuState) {
    let GpuState {
        device,
        queue,
        palette_shadow_source,
        ..
    } = gpu;
    let _ = ensure_tint_texture(
        device,
        queue,
        palette_shadow_source,
        "noa-command-palette-shadow-source",
        [0, 0, 0, 0],
    );
}

/// Composite the already-rasterized `palette_scratch` block as a modal card
/// over the pane: a translucent scrim dimming the whole pane, then a soft
/// black drop shadow, then the elevated surface with a themed 1px border.
/// Shared by the command palette and the confirm dialog so every modal
/// carries identical chrome. `opacity` scales every pass (the open
/// fade-in); 1.0 is fully settled.
///
/// The card's *fill* is drawn by exactly one of these passes. The shadow
/// pass samples a fully transparent 1x1 source instead of the scratch, so it
/// contributes only the glow outside the card shape (`card.wgsl` returns the
/// glow before it ever samples the texture) — drawing the real fill in both
/// passes would blend it over itself, which is invisible while the surface
/// is opaque but drives a frosted one from `0.68` to `0.90` and defeats the
/// glass.
///
/// The glass alpha itself lives in the scratch's *clear color*, which is the
/// only stage that touches the fill alone: glyphs blend over it opaque
/// (`a_src + a_dst·(1-a_src)` = 1 for a covered pixel), non-default cell
/// backgrounds draw their own opaque quads, and `card.wgsl` gives the border
/// stroke the border color's alpha. Applying it here instead — as this
/// pass's `opacity` — would scale the *whole* sampled texture, taking the
/// text and the stroke down with the surface.
#[allow(clippy::too_many_arguments)]
fn composite_modal_card(
    gpu: &GpuState,
    view: &wgpu::TextureView,
    surface_size: PixelSize,
    pane_rect: PaneRect,
    x: u32,
    y: u32,
    block_px: PixelSize,
    border: [f32; 4],
    scale: f32,
    opacity: f32,
) {
    let placement = |selected| CardTexturePlacement {
        texture_view: &gpu.chrome_textures.palette_scratch.as_ref().unwrap().2,
        x,
        y,
        w: block_px.w,
        h: block_px.h,
        selected,
    };

    let scrim_style = CardStyle {
        background: [0.0; 4],
        border_color: [0.0; 4],
        focus_color: [0.0; 4],
        corner_radius: 0.0,
        border_width: 0.0,
        focus_width: 0.0,
        focus_glow_width: 0.0,
    };
    // Pass 1: fill + soft black drop shadow (selected → the shader's glow path).
    let shadow_style = CardStyle {
        background: [0.0; 4],
        border_color: [0.0; 4],
        focus_color: [0.0, 0.0, 0.0, PALETTE_CARD_SHADOW_ALPHA],
        corner_radius: PALETTE_CARD_CORNER_RADIUS * scale,
        border_width: 0.0,
        focus_width: 0.0,
        focus_glow_width: PALETTE_CARD_GLOW_WIDTH * scale,
    };
    // Pass 2: fill + themed 1px border, no glow (unselected → the border path).
    let border_style = CardStyle {
        background: [0.0; 4],
        border_color: border,
        focus_color: border,
        corner_radius: PALETTE_CARD_CORNER_RADIUS * scale,
        border_width: 1.0 * scale,
        focus_width: 1.0 * scale,
        focus_glow_width: 0.0,
    };
    let card = &gpu.palette_card.as_ref().unwrap().pipeline;
    card.overlay_texture_cards_with_opacity(
        &gpu.device,
        &gpu.queue,
        view,
        surface_size,
        &scrim_style,
        &[CardTexturePlacement {
            texture_view: &gpu.palette_scrim.as_ref().unwrap().1,
            x: pane_rect.x,
            y: pane_rect.y,
            w: pane_rect.w,
            h: pane_rect.h,
            selected: false,
        }],
        opacity,
    );
    // Glow only: the transparent source contributes nothing inside the card
    // shape, leaving the fill to the border pass below.
    card.overlay_texture_cards_with_opacity(
        &gpu.device,
        &gpu.queue,
        view,
        surface_size,
        &shadow_style,
        &[CardTexturePlacement {
            texture_view: &gpu.palette_shadow_source.as_ref().unwrap().1,
            x,
            y,
            w: block_px.w,
            h: block_px.h,
            selected: true,
        }],
        opacity,
    );
    // The one pass that draws the surface: fill + border. The glass alpha is
    // *not* applied here — `card.wgsl` multiplies `u.opacity` into the whole
    // sampled texture, which would take the glyphs down with the fill.
    card.overlay_texture_cards_with_opacity(
        &gpu.device,
        &gpu.queue,
        view,
        surface_size,
        &border_style,
        &[placement(false)],
        opacity,
    );
}

/// The interior padding (px) and padded block size (px) for a
/// `block_cols`x`block_rows` cell block under the current font metrics.
fn modal_block_geometry(
    metrics: noa_font::Metrics,
    cols: u16,
    rows: u16,
) -> (GridPadding, PixelSize) {
    let (cell_w, cell_h) = (metrics.cell_w, metrics.cell_h);
    let pad_x = (PALETTE_CARD_PAD_X_CELLS * cell_w).round();
    let pad_y = (PALETTE_CARD_PAD_Y_CELLS * cell_h).round();
    let interior = GridPadding::new(pad_y, pad_x, pad_y, pad_x);
    let block_px = PixelSize {
        w: ((cols as f32) * cell_w + 2.0 * pad_x).ceil().max(1.0) as u32,
        h: ((rows as f32) * cell_h + 2.0 * pad_y).ceil().max(1.0) as u32,
    };
    (interior, block_px)
}

/// Window-pixel origin of a cell block at grid `(x0, y0)` within `pane_rect`,
/// pulled back by the interior padding so the text block itself stays
/// grid-aligned.
#[allow(clippy::too_many_arguments)]
fn modal_block_origin(
    pane_rect: PaneRect,
    padding: GridPadding,
    metrics: noa_font::Metrics,
    x0: u16,
    y0: u16,
    interior: GridPadding,
) -> (u32, u32) {
    let x = (pane_rect.x as f32 + padding.left + (x0 as f32) * metrics.cell_w - interior.left)
        .round()
        .max(0.0) as u32;
    let y = (pane_rect.y as f32 + padding.top + (y0 as f32) * metrics.cell_h - interior.top)
        .round()
        .max(0.0) as u32;
    (x, y)
}

/// Composite the open command palette as a single rounded card over the focused
/// pane (H). The block (query row + windowed list) is rasterized into a scratch
/// texture by the reused `palette_renderer`, then composited as one modal card
/// (scrim, shadow, surface + border — see [`composite_modal_card`]). Runs
/// inline in `redraw` after the panes and sidebar so the modal always draws on
/// top. The overlay's own square outline is dropped (the card supplies the
/// chrome); the hairline rule and accent bar ride inside the texture.
#[allow(clippy::too_many_arguments)]
pub(in crate::app) fn draw_command_palette_card(
    gpu: &mut GpuState,
    // Pixel size of the window being drawn into; see `ensure_overlay_card_gpu`.
    font_px: f32,
    surface_format: wgpu::TextureFormat,
    view: &wgpu::TextureView,
    surface_size: PixelSize,
    palette: &CommandPaletteSnapshot,
    pane_rect: PaneRect,
    pane_cols: u16,
    pane_rows: u16,
    padding: GridPadding,
    scale: f32,
    opacity: f32,
) {
    let Some(layout) = command_palette_layout(palette, pane_cols, pane_rows) else {
        return;
    };
    let metrics = gpu.fonts.get(font_px).metrics();
    let (interior, block_px) = modal_block_geometry(metrics, layout.block_cols, layout.block_rows);
    ensure_overlay_card_gpu(gpu, surface_format, interior, font_px);
    if ensure_scratch(
        &mut gpu.chrome_textures.palette_scratch,
        &gpu.device,
        block_px,
        surface_format,
        "noa-command-palette",
    ) {
        #[cfg(debug_assertions)]
        gpu.chrome_textures.record_rebuild();
    }
    ensure_scrim(gpu);
    if gpu.palette_renderer.is_none()
        || gpu.palette_card.is_none()
        || gpu.chrome_textures.palette_scratch.is_none()
        || gpu.palette_shadow_source.is_none()
    {
        return;
    }

    // Rasterize the block into the scratch texture on a mini grid exactly the
    // block's size. The whole list goes along (the layout re-run on that grid
    // windows it to the same rows, and the position counter needs the
    // highlight's place in the full list); the block fills the mini grid, so
    // the overlay draws at its origin.
    let mini = palette.clone();
    let style = OverlayStyle::from_theme(active_theme(&gpu.theme, &gpu.preview_theme));
    {
        let mut term = Terminal::new(GridSize::new(layout.block_cols, layout.block_rows));
        let mut snapshot = FrameSnapshot::from_terminal(&mut term);
        snapshot.cursor.visible = false;
        snapshot.command_palette = Some(mini);
        let scratch_view = &gpu.chrome_textures.palette_scratch.as_ref().unwrap().2;
        let renderer = gpu.palette_renderer.as_mut().unwrap();
        renderer.resize(block_px);
        renderer.rebuild_cells(
            &snapshot,
            gpu.fonts.get_mut(font_px),
            active_theme(&gpu.theme, &gpu.preview_theme),
        );
        // After `rebuild_cells` (which resets clear_color from the snapshot's
        // opaque bg) so the scratch's fill actually carries the palette's
        // translucent surface alpha under glassmorphism.
        renderer.set_clear_color(style.surface_bg());
        renderer.sync_atlas(&gpu.device, &gpu.queue, gpu.fonts.get_mut(font_px));
        renderer.draw(&gpu.device, &gpu.queue, scratch_view);
    }

    let (x, y) = modal_block_origin(pane_rect, padding, metrics, layout.x0, layout.y0, interior);
    composite_modal_card(
        gpu,
        view,
        surface_size,
        pane_rect,
        x,
        y,
        block_px,
        style.border(),
        scale,
        opacity,
    );
}

/// Composite the open confirmation dialog (paste protection / clipboard-read)
/// as a rounded modal card over the focused pane — the same scrim + shadow +
/// surface + border chrome as the command palette, so the two modals share one
/// visual language. Reuses the palette's renderer, scratch, and scrim; the two
/// composites fully submit before the other rasterizes, so same-frame reuse is
/// safe (same pattern as the sidebar's per-card scratch).
#[allow(clippy::too_many_arguments)]
pub(in crate::app) fn draw_confirm_dialog_card(
    gpu: &mut GpuState,
    // Pixel size of the window being drawn into; see `ensure_overlay_card_gpu`.
    font_px: f32,
    surface_format: wgpu::TextureFormat,
    view: &wgpu::TextureView,
    surface_size: PixelSize,
    dialog: &noa_render::ConfirmDialogSnapshot,
    pane_rect: PaneRect,
    pane_cols: u16,
    pane_rows: u16,
    padding: GridPadding,
    scale: f32,
) {
    let Some(layout) = confirm_dialog_layout(dialog, pane_cols, pane_rows) else {
        return;
    };
    let metrics = gpu.fonts.get(font_px).metrics();
    let (interior, block_px) = modal_block_geometry(metrics, layout.block_cols, layout.block_rows);
    ensure_overlay_card_gpu(gpu, surface_format, interior, font_px);
    if ensure_scratch(
        &mut gpu.chrome_textures.palette_scratch,
        &gpu.device,
        block_px,
        surface_format,
        "noa-command-palette",
    ) {
        #[cfg(debug_assertions)]
        gpu.chrome_textures.record_rebuild();
    }
    ensure_scrim(gpu);
    if gpu.palette_renderer.is_none()
        || gpu.palette_card.is_none()
        || gpu.chrome_textures.palette_scratch.is_none()
        || gpu.palette_shadow_source.is_none()
    {
        return;
    }

    let style = OverlayStyle::from_theme(active_theme(&gpu.theme, &gpu.preview_theme));
    {
        let mut term = Terminal::new(GridSize::new(layout.block_cols, layout.block_rows));
        let mut snapshot = FrameSnapshot::from_terminal(&mut term);
        snapshot.cursor.visible = false;
        snapshot.confirm_dialog = Some(dialog.clone());
        let scratch_view = &gpu.chrome_textures.palette_scratch.as_ref().unwrap().2;
        let renderer = gpu.palette_renderer.as_mut().unwrap();
        renderer.resize(block_px);
        renderer.rebuild_cells(
            &snapshot,
            gpu.fonts.get_mut(font_px),
            active_theme(&gpu.theme, &gpu.preview_theme),
        );
        // After `rebuild_cells` (which resets clear_color from the snapshot's
        // opaque bg) so the scratch's fill actually carries the palette's
        // translucent surface alpha under glassmorphism.
        renderer.set_clear_color(style.surface_bg());
        renderer.sync_atlas(&gpu.device, &gpu.queue, gpu.fonts.get_mut(font_px));
        renderer.draw(&gpu.device, &gpu.queue, scratch_view);
    }

    let (x, y) = modal_block_origin(pane_rect, padding, metrics, layout.x0, layout.y0, interior);
    // The dialog appears at full opacity — it is a blocking prompt, so it
    // must be legible the instant it opens.
    composite_modal_card(
        gpu,
        view,
        surface_size,
        pane_rect,
        x,
        y,
        block_px,
        style.border(),
        scale,
        1.0,
    );
}

/// Composite a small centered toast card — the `cols × rows` resize overlay —
/// over the window: the modal surface + border + soft shadow chrome, without
/// the scrim (the toast is informational, not modal). The text is fed through
/// a one-row synthetic terminal so it renders with the same font/metrics as
/// every other overlay.
#[allow(clippy::too_many_arguments)]
pub(in crate::app) fn draw_toast_card(
    gpu: &mut GpuState,
    // Pixel size of the window being drawn into; see `ensure_overlay_card_gpu`.
    font_px: f32,
    surface_format: wgpu::TextureFormat,
    view: &wgpu::TextureView,
    surface_size: PixelSize,
    // Where in the surface the toast is centered; see `window_card_area`.
    area: PaneRectApp,
    text: &str,
    tone: crate::macos_overlay::ToastTone,
    scale: f32,
) {
    // OVL-1: measured in display columns (CJK is two), at most the window
    // less a margin, wrapping onto a second row instead of running off it.
    let metrics = gpu.fonts.get(font_px).metrics();
    let max_cols = ((area.w as f32 / metrics.cell_w.max(1.0)) as usize).saturating_sub(4);
    let text = tone.display_text(text);
    let lines = toast_lines(&text, max_cols.max(8));
    let cols = lines
        .iter()
        .map(|line| text_cols(line))
        .max()
        .unwrap_or(1)
        .max(1) as u16;
    let rows = lines.len().max(1) as u16;
    let (interior, block_px) = modal_block_geometry(metrics, cols, rows);
    ensure_overlay_card_gpu(gpu, surface_format, interior, font_px);
    ensure_shadow_source(gpu);
    if ensure_scratch(
        &mut gpu.chrome_textures.palette_scratch,
        &gpu.device,
        block_px,
        surface_format,
        "noa-command-palette",
    ) {
        #[cfg(debug_assertions)]
        gpu.chrome_textures.record_rebuild();
    }
    if gpu.palette_renderer.is_none()
        || gpu.palette_card.is_none()
        || gpu.chrome_textures.palette_scratch.is_none()
        || gpu.palette_shadow_source.is_none()
    {
        return;
    }

    let style = OverlayStyle::from_theme(active_theme(&gpu.theme, &gpu.preview_theme));
    {
        let fg = rgb_from_rgba(style.surface_fg());
        let bg = rgb_from_rgba(style.surface_bg());
        let mut body = String::new();
        if tone == crate::macos_overlay::ToastTone::Error {
            sgr_fg(
                &mut body,
                crate::chrome::overlay_danger(active_theme(&gpu.theme, &gpu.preview_theme), &style),
            );
        }
        for (row, line) in lines.iter().enumerate() {
            cup(&mut body, row as u16, 0);
            body.push_str(line);
        }
        let mut term = Terminal::new(GridSize::new(cols, rows));
        term.set_base_colors(
            fg,
            bg,
            fg,
            active_theme(&gpu.theme, &gpu.preview_theme).palette,
        );
        let mut stream = Stream::new();
        stream.feed(b"\x1b[?7l", &mut term);
        stream.feed(body.as_bytes(), &mut term);
        let mut snapshot = FrameSnapshot::from_terminal(&mut term);
        snapshot.cursor.visible = false;
        let scratch_view = &gpu.chrome_textures.palette_scratch.as_ref().unwrap().2;
        let renderer = gpu.palette_renderer.as_mut().unwrap();
        renderer.resize(block_px);
        renderer.rebuild_cells(
            &snapshot,
            gpu.fonts.get_mut(font_px),
            active_theme(&gpu.theme, &gpu.preview_theme),
        );
        // After `rebuild_cells` (which resets clear_color from the snapshot's
        // opaque bg) so the scratch's fill actually carries the palette's
        // translucent surface alpha under glassmorphism.
        renderer.set_clear_color(style.surface_bg());
        renderer.sync_atlas(&gpu.device, &gpu.queue, gpu.fonts.get_mut(font_px));
        renderer.draw(&gpu.device, &gpu.queue, scratch_view);
    }

    let (x, y) = centered_in(area, block_px);
    let border = style.border();
    let shadow_style = CardStyle {
        background: [0.0; 4],
        border_color: [0.0; 4],
        focus_color: [0.0, 0.0, 0.0, PALETTE_CARD_SHADOW_ALPHA],
        corner_radius: crate::chrome::RADIUS_MD * scale,
        border_width: 0.0,
        focus_width: 0.0,
        focus_glow_width: crate::chrome::GLOW_SELECTED * scale,
    };
    let border_style = CardStyle {
        background: [0.0; 4],
        border_color: border,
        focus_color: border,
        corner_radius: crate::chrome::RADIUS_MD * scale,
        border_width: 1.0 * scale,
        focus_width: 1.0 * scale,
        focus_glow_width: 0.0,
    };
    let card = &gpu.palette_card.as_ref().unwrap().pipeline;
    // Same one-fill discipline as `composite_modal_card`: the shadow pass
    // draws the glow from a fully transparent source, so the surface is
    // composited exactly once. Compositing the real scratch in both passes
    // blends the fill over itself — invisible while it is opaque, but a
    // frosted `glassmorphism` toast would climb from 0.68 to ~0.90 and end
    // up the one near-solid surface on screen.
    card.overlay_texture_cards(
        &gpu.device,
        &gpu.queue,
        view,
        surface_size,
        &shadow_style,
        &[CardTexturePlacement {
            texture_view: &gpu.palette_shadow_source.as_ref().unwrap().1,
            x,
            y,
            w: block_px.w,
            h: block_px.h,
            selected: true,
        }],
    );
    card.overlay_texture_cards(
        &gpu.device,
        &gpu.queue,
        view,
        surface_size,
        &border_style,
        &[CardTexturePlacement {
            texture_view: &gpu.chrome_textures.palette_scratch.as_ref().unwrap().2,
            x,
            y,
            w: block_px.w,
            h: block_px.h,
            selected: false,
        }],
    );
}

/// `(horizontal padding, height)` in pixels of the in-window tab bar: one
/// row of terminal cells padded like a modal card row.
pub(in crate::app) fn tab_bar_geometry(metrics: noa_font::Metrics) -> (u32, u32) {
    let (interior, block_px) = modal_block_geometry(metrics, 1, 1);
    (interior.left as u32, block_px.h)
}

/// Paint the in-window tab bar across the top of the surface, from `x`
/// (right of the sidebar band) at `y` (below the titlebar chrome). `tabs`
/// are the OS window's tabs in order; `active` is the one being drawn.
#[allow(clippy::too_many_arguments)]
pub(in crate::app) fn draw_tab_bar(
    gpu: &mut GpuState,
    font_px: f32,
    surface_format: wgpu::TextureFormat,
    view: &wgpu::TextureView,
    surface_size: PixelSize,
    (x, y): (u32, u32),
    tabs: &[super::super::linux_tabs::BarTab],
    active: usize,
) {
    let metrics = gpu.fonts.get(font_px).metrics();
    let (interior, _) = modal_block_geometry(metrics, 1, 1);
    let (pad_x, height) = tab_bar_geometry(metrics);
    let block_px = PixelSize {
        w: surface_size.w.saturating_sub(x).max(1),
        h: height,
    };
    let cols = super::super::linux_tabs::tab_bar_cols(block_px.w, pad_x, metrics.cell_w);
    ensure_overlay_card_gpu(gpu, surface_format, interior, font_px);
    if ensure_scratch(
        &mut gpu.chrome_textures.tab_bar_scratch,
        &gpu.device,
        block_px,
        surface_format,
        "noa-tab-bar",
    ) {
        #[cfg(debug_assertions)]
        gpu.chrome_textures.record_rebuild();
    }
    if gpu.palette_renderer.is_none()
        || gpu.palette_card.is_none()
        || gpu.chrome_textures.tab_bar_scratch.is_none()
    {
        return;
    }

    let theme = active_theme(&gpu.theme, &gpu.preview_theme);
    let style = OverlayStyle::from_theme(theme);
    {
        let tones = super::super::linux_tabs::TabBarTones::new(
            rgb_from_rgba(style.muted_fg()),
            rgb_from_rgba(style.surface_fg()),
            rgb_from_rgba(style.accent()),
            crate::chrome::overlay_danger(theme, &style),
            rgb_from_rgba(style.surface_bg()),
            theme.default_bg,
        );
        let text = super::super::linux_tabs::tab_bar_row_ansi(tabs, active, cols, &tones);
        let fg = rgb_from_rgba(style.muted_fg());
        let bg = rgb_from_rgba(style.surface_bg());
        let mut term = Terminal::new(GridSize::new(cols, 1));
        term.set_base_colors(fg, bg, fg, theme.palette);
        Stream::new().feed(text.as_bytes(), &mut term);
        let mut snapshot = FrameSnapshot::from_terminal(&mut term);
        snapshot.cursor.visible = false;
        let scratch_view = &gpu.chrome_textures.tab_bar_scratch.as_ref().unwrap().2;
        let renderer = gpu.palette_renderer.as_mut().unwrap();
        renderer.resize(block_px);
        renderer.rebuild_cells(
            &snapshot,
            gpu.fonts.get_mut(font_px),
            active_theme(&gpu.theme, &gpu.preview_theme),
        );
        renderer.set_clear_color(style.surface_bg());
        renderer.sync_atlas(&gpu.device, &gpu.queue, gpu.fonts.get_mut(font_px));
        renderer.draw(&gpu.device, &gpu.queue, scratch_view);
    }

    let flat = CardStyle {
        background: [0.0; 4],
        border_color: [0.0; 4],
        focus_color: [0.0; 4],
        corner_radius: 0.0,
        border_width: 0.0,
        focus_width: 0.0,
        focus_glow_width: 0.0,
    };
    gpu.palette_card
        .as_ref()
        .unwrap()
        .pipeline
        .overlay_texture_cards(
            &gpu.device,
            &gpu.queue,
            view,
            surface_size,
            &flat,
            &[CardTexturePlacement {
                texture_view: &gpu.chrome_textures.tab_bar_scratch.as_ref().unwrap().2,
                x,
                y,
                w: block_px.w,
                h: block_px.h,
                selected: false,
            }],
        );
}

/// `(interior padding, card size)` of the non-macOS right-click menu: a
/// modal-style cell block of `cols x rows`.
pub(in crate::app) fn context_menu_geometry(
    metrics: noa_font::Metrics,
    cols: u16,
    rows: u16,
) -> (GridPadding, PixelSize) {
    modal_block_geometry(metrics, cols, rows)
}

/// Paint the open non-macOS right-click menu as a floating card at its
/// stored origin: one row per entry, the hovered item in the accent colors,
/// disabled items muted, separators as rules.
pub(in crate::app) fn draw_context_menu(
    gpu: &mut GpuState,
    font_px: f32,
    surface_format: wgpu::TextureFormat,
    view: &wgpu::TextureView,
    surface_size: PixelSize,
    menu: &super::super::context_menu::ContextMenuSession,
    scale: f32,
) {
    use super::super::context_menu::{ContextMenuEntry, ContextMenuSession};

    let cols = ContextMenuSession::cols(&menu.entries);
    let (label_w, hint_w) = ContextMenuSession::column_widths(&menu.entries);
    let rows = menu.entries.len().min(u16::MAX as usize) as u16;
    let metrics = gpu.fonts.get(font_px).metrics();
    let (interior, block_px) = modal_block_geometry(metrics, cols, rows);
    ensure_overlay_card_gpu(gpu, surface_format, interior, font_px);
    ensure_shadow_source(gpu);
    if ensure_scratch(
        &mut gpu.chrome_textures.context_menu_scratch,
        &gpu.device,
        block_px,
        surface_format,
        "noa-context-menu",
    ) {
        #[cfg(debug_assertions)]
        gpu.chrome_textures.record_rebuild();
    }
    if gpu.palette_renderer.is_none()
        || gpu.palette_card.is_none()
        || gpu.chrome_textures.context_menu_scratch.is_none()
        || gpu.palette_shadow_source.is_none()
    {
        return;
    }

    let theme = active_theme(&gpu.theme, &gpu.preview_theme);
    let style = OverlayStyle::from_theme(theme);
    {
        let sgr = |fg: [f32; 4]| {
            let c = rgb_from_rgba(fg);
            format!("\x1b[38;2;{};{};{}m", c.r, c.g, c.b)
        };
        let accent_bg = rgb_from_rgba(style.accent_bg());
        let mut text = String::from("\x1b[?7l");
        for (index, entry) in menu.entries.iter().enumerate() {
            if index > 0 {
                text.push_str("\r\n");
            }
            match entry {
                ContextMenuEntry::Separator => {
                    text.push_str(&sgr(style.border()));
                    text.push_str(&"\u{2500}".repeat(cols as usize));
                }
                ContextMenuEntry::Item {
                    label,
                    hint,
                    enabled,
                    ..
                } => {
                    let hovered = *enabled && menu.hovered == Some(index);
                    if !enabled {
                        text.push_str(&sgr(style.muted_fg()));
                    } else if hovered {
                        text.push_str(&sgr(style.accent_fg()));
                        let _ = write!(
                            text,
                            "\x1b[48;2;{};{};{}m",
                            accent_bg.r, accent_bg.g, accent_bg.b
                        );
                    }
                    let _ = write!(text, " {label:<label_w$}");
                    if hint_w > 0 {
                        // Hints read as secondary: muted unless the row is
                        // highlighted.
                        if *enabled && !hovered {
                            text.push_str(&sgr(style.muted_fg()));
                        }
                        let hint = hint.as_deref().unwrap_or("");
                        let _ = write!(text, "  {hint:>hint_w$}");
                    }
                    text.push(' ');
                }
            }
            text.push_str("\x1b[0m");
        }
        let fg = rgb_from_rgba(style.surface_fg());
        let bg = rgb_from_rgba(style.surface_bg());
        let mut term = Terminal::new(GridSize::new(cols, rows.max(1)));
        term.set_base_colors(fg, bg, fg, theme.palette);
        Stream::new().feed(text.as_bytes(), &mut term);
        let mut snapshot = FrameSnapshot::from_terminal(&mut term);
        snapshot.cursor.visible = false;
        let scratch_view = &gpu.chrome_textures.context_menu_scratch.as_ref().unwrap().2;
        let renderer = gpu.palette_renderer.as_mut().unwrap();
        renderer.resize(block_px);
        renderer.rebuild_cells(
            &snapshot,
            gpu.fonts.get_mut(font_px),
            active_theme(&gpu.theme, &gpu.preview_theme),
        );
        renderer.set_clear_color(style.surface_bg());
        renderer.sync_atlas(&gpu.device, &gpu.queue, gpu.fonts.get_mut(font_px));
        renderer.draw(&gpu.device, &gpu.queue, scratch_view);
    }

    let border = style.border();
    let shadow_style = CardStyle {
        background: [0.0; 4],
        border_color: [0.0; 4],
        focus_color: [0.0, 0.0, 0.0, PALETTE_CARD_SHADOW_ALPHA],
        corner_radius: crate::chrome::RADIUS_MD * scale,
        border_width: 0.0,
        focus_width: 0.0,
        focus_glow_width: crate::chrome::GLOW_SELECTED * scale,
    };
    let border_style = CardStyle {
        background: [0.0; 4],
        border_color: border,
        focus_color: border,
        corner_radius: crate::chrome::RADIUS_MD * scale,
        border_width: 1.0 * scale,
        focus_width: 1.0 * scale,
        focus_glow_width: 0.0,
    };
    let card = &gpu.palette_card.as_ref().unwrap().pipeline;
    // One fill only, as in `draw_toast_card`: the shadow pass samples the
    // transparent source so a frosted card is not composited twice.
    card.overlay_texture_cards(
        &gpu.device,
        &gpu.queue,
        view,
        surface_size,
        &shadow_style,
        &[CardTexturePlacement {
            texture_view: &gpu.palette_shadow_source.as_ref().unwrap().1,
            x: menu.x,
            y: menu.y,
            w: block_px.w,
            h: block_px.h,
            selected: true,
        }],
    );
    card.overlay_texture_cards(
        &gpu.device,
        &gpu.queue,
        view,
        surface_size,
        &border_style,
        &[CardTexturePlacement {
            texture_view: &gpu.chrome_textures.context_menu_scratch.as_ref().unwrap().2,
            x: menu.x,
            y: menu.y,
            w: block_px.w,
            h: block_px.h,
            selected: false,
        }],
    );
}

/// Largest logical size (cols x rows) of the theme-settings overlay's content
/// grid. The card takes what the pane offers up to these (less a margin), so
/// a long theme list or settings table shows as many rows as fit instead of
/// a fixed handful, and names/values have room before they are cut.
const THEME_SETTINGS_MAX_COLS: u16 = 84;
const THEME_SETTINGS_MAX_ROWS: u16 = 32;

/// The settings card's text grid for a pane area `pane_cols` × `pane_rows`.
fn theme_settings_card_grid(pane_cols: u16, pane_rows: u16) -> (u16, u16) {
    let cols = THEME_SETTINGS_MAX_COLS
        .min(pane_cols.saturating_sub(8))
        .max(30);
    let rows = THEME_SETTINGS_MAX_ROWS
        .min(pane_rows.saturating_sub(4))
        .max(12);
    (cols, rows)
}

/// Composite the open theme-settings overlay as a rounded modal card
/// (theme-settings-ui R-2/R-5/R-7), mirroring
/// [`draw_command_palette_card`]'s texture-raster-then-composite structure.
/// Unlike the palette, the content is plain ANSI text/colored cells fed
/// through a synthetic [`Terminal`] (the same technique [`draw_toast_card`]
/// uses) rather than the palette's specialized `CommandPaletteSnapshot`
/// path — the two-section layout and the sample pane's color swatches don't
/// fit that path's shape, and this way needs **no noa-render changes at
/// all**: cell backgrounds/foregrounds are the renderer's ordinary per-cell
/// colors, not a new pipeline (pre-mortem CRITICAL constraint).
#[allow(clippy::too_many_arguments)]
pub(in crate::app) fn draw_theme_settings_card(
    gpu: &mut GpuState,
    // Pixel size of the window being drawn into; see `ensure_overlay_card_gpu`.
    font_px: f32,
    surface_format: wgpu::TextureFormat,
    view: &wgpu::TextureView,
    surface_size: PixelSize,
    state: &ThemeSettings,
    // The window's pane area beside the sidebar, not the focused split, so
    // a narrow split never squeezes the card (SET-1).
    pane_rect: PaneRect,
    _padding: GridPadding,
    scale: f32,
    opacity: f32,
) {
    let cell = gpu.fonts.get(font_px).metrics();
    let pane_cols = (pane_rect.w as f32 / cell.cell_w.max(1.0)) as u16;
    let pane_rows = (pane_rect.h as f32 / cell.cell_h.max(1.0)) as u16;
    let (cols, rows) = theme_settings_card_grid(pane_cols, pane_rows);
    let metrics = gpu.fonts.get(font_px).metrics();
    let (interior, block_px) = modal_block_geometry(metrics, cols, rows);
    ensure_overlay_card_gpu(gpu, surface_format, interior, font_px);
    if ensure_scratch(
        &mut gpu.chrome_textures.palette_scratch,
        &gpu.device,
        block_px,
        surface_format,
        "noa-theme-settings",
    ) {
        #[cfg(debug_assertions)]
        gpu.chrome_textures.record_rebuild();
    }
    ensure_scrim(gpu);
    if gpu.palette_renderer.is_none()
        || gpu.palette_card.is_none()
        || gpu.chrome_textures.palette_scratch.is_none()
        || gpu.palette_shadow_source.is_none()
    {
        return;
    }

    let theme = active_theme(&gpu.theme, &gpu.preview_theme);
    let style = OverlayStyle::from_theme(theme);
    {
        let text = theme_settings_overlay_text(state, cols, rows, card_colors(theme));
        let fg = rgb_from_rgba(style.surface_fg());
        let bg = rgb_from_rgba(style.surface_bg());
        let mut term = Terminal::new(GridSize::new(cols, rows));
        term.set_base_colors(fg, bg, fg, theme.palette);
        let mut stream = Stream::new();
        stream.feed(text.as_bytes(), &mut term);
        let mut snapshot = FrameSnapshot::from_terminal(&mut term);
        snapshot.cursor.visible = false;
        let scratch_view = &gpu.chrome_textures.palette_scratch.as_ref().unwrap().2;
        let renderer = gpu.palette_renderer.as_mut().unwrap();
        renderer.resize(block_px);
        renderer.rebuild_cells(&snapshot, gpu.fonts.get_mut(font_px), theme);
        // After `rebuild_cells` (which resets clear_color from the snapshot's
        // opaque bg) so the scratch's fill actually carries the palette's
        // translucent surface alpha under glassmorphism.
        renderer.set_clear_color(style.surface_bg());
        renderer.sync_atlas(&gpu.device, &gpu.queue, gpu.fonts.get_mut(font_px));
        renderer.draw(&gpu.device, &gpu.queue, scratch_view);
    }

    // Center the card in the pane (pixel-centered; the text grid lives inside
    // the pre-rasterized scratch texture, so no cell alignment is needed).
    let x = pane_rect.x + pane_rect.w.saturating_sub(block_px.w) / 2;
    let y = pane_rect.y + pane_rect.h.saturating_sub(block_px.h) / 2;
    composite_modal_card(
        gpu,
        view,
        surface_size,
        pane_rect,
        x,
        y,
        block_px,
        style.border(),
        scale,
        opacity,
    );
}

/// Card size (cells) for the process-monitor overlay (panel-metrics-view):
/// wide enough for the process/CPU/mem/proc/elapsed/location columns.
const PROCESS_MONITOR_COLS: u16 = 72;
const PROCESS_MONITOR_ROWS: u16 = 20;

/// Draw the process-monitor overlay's card (off-macOS wgpu path; native
/// AppKit renders its own on macOS, `macos_overlay::sync_process_monitor`).
/// Mirrors [`draw_theme_settings_card`]: build the whole card as one
/// ANSI-escaped string, feed it through a synthetic [`Terminal`], and
/// rasterize via the shared modal-card scratch texture.
#[allow(clippy::too_many_arguments)]
pub(in crate::app) fn draw_process_monitor_card(
    gpu: &mut GpuState,
    // Pixel size of the window being drawn into; see `ensure_overlay_card_gpu`.
    font_px: f32,
    surface_format: wgpu::TextureFormat,
    view: &wgpu::TextureView,
    surface_size: PixelSize,
    monitor: &crate::process_monitor::ProcessMonitor,
    pane_rect: PaneRect,
    pane_cols: u16,
    pane_rows: u16,
    _padding: GridPadding,
    scale: f32,
    opacity: f32,
) {
    let cols = PROCESS_MONITOR_COLS
        .min(pane_cols.saturating_sub(4))
        .max(20);
    let rows = PROCESS_MONITOR_ROWS
        .min(pane_rows.saturating_sub(4))
        .max(10);
    let metrics = gpu.fonts.get(font_px).metrics();
    let (interior, block_px) = modal_block_geometry(metrics, cols, rows);
    ensure_overlay_card_gpu(gpu, surface_format, interior, font_px);
    if ensure_scratch(
        &mut gpu.chrome_textures.palette_scratch,
        &gpu.device,
        block_px,
        surface_format,
        "noa-process-monitor",
    ) {
        #[cfg(debug_assertions)]
        gpu.chrome_textures.record_rebuild();
    }
    ensure_scrim(gpu);
    if gpu.palette_renderer.is_none()
        || gpu.palette_card.is_none()
        || gpu.chrome_textures.palette_scratch.is_none()
        || gpu.palette_shadow_source.is_none()
    {
        return;
    }

    let theme = active_theme(&gpu.theme, &gpu.preview_theme);
    let style = OverlayStyle::from_theme(theme);
    {
        let text = process_monitor_overlay_text(
            monitor,
            cols,
            rows,
            rgb_from_rgba(style.muted_fg()),
            rgb_from_rgba(style.accent()),
        );
        let fg = rgb_from_rgba(style.surface_fg());
        let bg = rgb_from_rgba(style.surface_bg());
        let mut term = Terminal::new(GridSize::new(cols, rows));
        term.set_base_colors(fg, bg, fg, theme.palette);
        let mut stream = Stream::new();
        stream.feed(text.as_bytes(), &mut term);
        let mut snapshot = FrameSnapshot::from_terminal(&mut term);
        snapshot.cursor.visible = false;
        let scratch_view = &gpu.chrome_textures.palette_scratch.as_ref().unwrap().2;
        let renderer = gpu.palette_renderer.as_mut().unwrap();
        renderer.resize(block_px);
        renderer.rebuild_cells(&snapshot, gpu.fonts.get_mut(font_px), theme);
        // After `rebuild_cells` (which resets clear_color from the snapshot's
        // opaque bg) so the scratch's fill actually carries the palette's
        // translucent surface alpha under glassmorphism.
        renderer.set_clear_color(style.surface_bg());
        renderer.sync_atlas(&gpu.device, &gpu.queue, gpu.fonts.get_mut(font_px));
        renderer.draw(&gpu.device, &gpu.queue, scratch_view);
    }

    let x = pane_rect.x + pane_rect.w.saturating_sub(block_px.w) / 2;
    let y = pane_rect.y + pane_rect.h.saturating_sub(block_px.h) / 2;
    composite_modal_card(
        gpu,
        view,
        surface_size,
        pane_rect,
        x,
        y,
        block_px,
        style.border(),
        scale,
        opacity,
    );
}

/// Fixed-width column layout for one process-monitor row (matches the
/// header). Truncates `location` rather than wrapping, so a long tab/pane
/// label never overflows into the next column.
fn process_monitor_row_line(
    process: &str,
    cpu: &str,
    mem: &str,
    proc_count: &str,
    elapsed: &str,
    location: &str,
    location_width: usize,
) -> String {
    let location: String = location.chars().take(location_width).collect();
    format!(
        "{process:<14.14}{cpu:>7}{mem:>10}{proc_count:>5}{elapsed:>10}  {location:<width$}",
        width = location_width
    )
}

/// Build the process-monitor card's whole content as one ANSI-escaped
/// string (mirrors `theme_settings_overlay_text`): a title, a header row,
/// then one row per pane (sorted/selected per `monitor`'s pure state),
/// highlighting the selected row and truncating to `rows` so the fixed-grid
/// wgpu degrade never overflows the card.
fn process_monitor_overlay_text(
    monitor: &crate::process_monitor::ProcessMonitor,
    cols: u16,
    rows: u16,
    muted: Rgb,
    accent: Rgb,
) -> String {
    use crate::process_monitor::{
        format_cpu, format_elapsed, format_mem, format_proc_count, format_process, sort_label,
    };

    let mut out = String::new();
    out.push_str("\x1b[?7l");
    cup(&mut out, 0, 1);
    sgr_fg(&mut out, accent);
    let _ = write!(
        out,
        "Process Monitor \u{b7} sort: {}",
        sort_label(monitor.sort())
    );
    sgr_reset(&mut out);
    cup(&mut out, 1, 1);
    sgr_fg(&mut out, muted);
    out.push_str("\u{2191}\u{2193} select \u{b7} Enter jump \u{b7} s sort \u{b7} Esc close");
    sgr_reset(&mut out);

    let location_width = (cols as usize).saturating_sub(46).max(8);
    let header_row = 3;
    cup(&mut out, header_row, 1);
    sgr_fg(&mut out, muted);
    out.push_str(&process_monitor_row_line(
        "PROCESS",
        "CPU",
        "MEM",
        "N",
        "ELAPSED",
        "LOCATION",
        location_width,
    ));
    sgr_reset(&mut out);

    let now = std::time::SystemTime::now();
    let first_row = header_row + 1;
    let visible_rows = rows.saturating_sub(first_row + 1) as usize;
    // Selection-centered window (same policy as the native card, MINOR-5):
    // the selected row must stay inside the visible slice even when the pane
    // list overflows the card.
    let (offset, shown) = crate::process_monitor::visible_window(
        monitor.rows().len(),
        monitor.selected(),
        visible_rows,
    );
    for (i, row) in monitor.rows()[offset..offset + shown].iter().enumerate() {
        let r = first_row + i as u16;
        let selected = offset + i == monitor.selected();
        cup(&mut out, r, 1);
        if selected {
            sgr_bg(&mut out, accent);
        }
        out.push_str(&process_monitor_row_line(
            format_process(row.process.as_deref()),
            &format_cpu(row.cpu_permille),
            &format_mem(row.mem_bytes),
            &format_proc_count(row.proc_count),
            &format_elapsed(row.started_at, now),
            &row.location,
            location_width,
        ));
        if selected {
            sgr_reset(&mut out);
        }
    }
    out
}

fn cup(out: &mut String, row: u16, col: u16) {
    let _ = write!(out, "\x1b[{};{}H", row + 1, col + 1);
}

fn sgr_fg(out: &mut String, rgb: Rgb) {
    let _ = write!(out, "\x1b[38;2;{};{};{}m", rgb.r, rgb.g, rgb.b);
}

fn sgr_bg(out: &mut String, rgb: Rgb) {
    let _ = write!(out, "\x1b[48;2;{};{};{}m", rgb.r, rgb.g, rgb.b);
}

fn sgr_reset(out: &mut String) {
    out.push_str("\x1b[0m");
}

/// Render `draft`'s current value as a short display string (E).
fn format_row_value(kind: SettingsRowKind, draft: &RowDraft, editing: bool) -> String {
    settings_row_display_value(kind, draft, editing)
}

/// The colors the theme/settings card text is drawn with, resolved once
/// from the overlay style.
#[derive(Clone, Copy)]
struct CardColors {
    muted: Rgb,
    accent: Rgb,
    danger: Rgb,
    /// The selected row's band — the palette's selected-row tone, so the
    /// highlight reads the same in every overlay.
    selected_bg: Rgb,
    /// Hairline rules between the card's header, body and footer.
    rule: Rgb,
}

/// The card colors for `theme` — the theme the card is drawn in, so a
/// previewed theme's card carries its own danger ink, not the committed one.
fn card_colors(theme: &noa_render::Theme) -> CardColors {
    let style = OverlayStyle::from_theme(theme);
    CardColors {
        muted: rgb_from_rgba(style.muted_fg()),
        accent: rgb_from_rgba(style.accent()),
        danger: crate::chrome::overlay_danger(theme, &style),
        selected_bg: rgb_from_rgba(style.selected_bg()),
        rule: rgb_from_rgba(style.border()),
    }
}

/// Build the overlay's whole content as one ANSI-escaped string, fed through
/// [`Stream::feed`] into a fresh synthetic [`Terminal`] by the caller.
/// Dispatches on [`ThemeSettings::mode`] (theme-settings-ui split): a
/// session only ever shows the picker half or the rows half, never both
/// (DEC-2).
fn theme_settings_overlay_text(
    state: &ThemeSettings,
    cols: u16,
    rows: u16,
    colors: CardColors,
) -> String {
    match state.mode() {
        ThemeSettingsMode::Theme => theme_picker_overlay_text(state, cols, rows, colors),
        ThemeSettingsMode::Settings => settings_rows_overlay_text(state, cols, rows, colors),
    }
}

/// The display width of `text` in terminal columns.
fn text_cols(text: &str) -> usize {
    unicode_width::UnicodeWidthStr::width(text)
}

/// `text` cut to at most `width` columns, ending in `…` when anything was
/// cut, so a clipped value or name never reads as complete.
fn fit_cols(text: &str, width: usize) -> String {
    if text_cols(text) <= width {
        return text.to_string();
    }
    if width == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut used = 0;
    for ch in text.chars() {
        let w = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + w > width - 1 {
            break;
        }
        out.push(ch);
        used += w;
    }
    out.push('\u{2026}');
    out
}

/// A toast's text as at most two rows of `max_cols` display columns,
/// word-wrapped; only a message longer than that is cut, with "…".
fn toast_lines(text: &str, max_cols: usize) -> Vec<String> {
    wrap_cols(text, max_cols, 2)
}

/// `text` cut from its start to at most `width` columns, beginning with `…`
/// when anything was cut — for a value being typed, whose end matters.
fn fit_cols_head(text: &str, width: usize) -> String {
    if text_cols(text) <= width {
        return text.to_string();
    }
    if width == 0 {
        return String::new();
    }
    let mut kept = Vec::new();
    let mut used = 0;
    for ch in text.chars().rev() {
        let w = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + w > width - 1 {
            break;
        }
        kept.push(ch);
        used += w;
    }
    std::iter::once('\u{2026}')
        .chain(kept.into_iter().rev())
        .collect()
}

/// Word-wrap `text` into at most `lines` lines of `width` columns; the last
/// line is ellipsized when the text runs longer.
fn wrap_cols(text: &str, width: usize, lines: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        let candidate = if current.is_empty() {
            word.to_string()
        } else {
            format!("{current} {word}")
        };
        if text_cols(&candidate) <= width || current.is_empty() {
            current = candidate;
            continue;
        }
        out.push(std::mem::take(&mut current));
        current = word.to_string();
    }
    if !current.is_empty() {
        out.push(current);
    }
    if out.len() > lines {
        let rest = out[lines - 1..].join(" ");
        out.truncate(lines - 1);
        out.push(rest);
    }
    out.into_iter().map(|line| fit_cols(&line, width)).collect()
}

/// Most rows the footer's key hints take.
const FOOTER_MAX_ROWS: usize = 2;

/// Key hints for a footer of `width` columns, as `key action` pairs, on one
/// row or, when the required ones cannot share one, on up to
/// [`FOOTER_MAX_ROWS`]. Pairs marked optional are dropped, first to last,
/// until the rest fit; the required ones (how to change, how to commit and
/// what Esc discards) always stay, each whole on its row.
fn footer_lines(hints: &[(&str, &str, bool)], width: usize) -> Vec<String> {
    let line = footer_hint_row(hints, width);
    let required: Vec<String> = hints
        .iter()
        .filter(|(_, _, optional)| !optional)
        .map(|(key, action, _)| format!("{key} {action}"))
        .collect();
    if text_cols(&line) <= width || required.len() < 2 {
        return vec![fit_cols(&line, width)];
    }
    let mut lines: Vec<String> = Vec::new();
    for hint in required {
        let full = lines.len() == FOOTER_MAX_ROWS;
        match lines.last_mut() {
            Some(last) if full || text_cols(last) + 2 + text_cols(&hint) <= width => {
                last.push_str("  ");
                last.push_str(&hint);
            }
            _ => lines.push(hint),
        }
    }
    lines.iter().map(|line| fit_cols(line, width)).collect()
}

/// Key hints for a footer of `width` columns on one row, as `key action`
/// pairs: optional pairs dropped, first to last, until the rest fit, the
/// required ones closed up; wider than `width` when even they do not fit.
fn footer_hint_row(hints: &[(&str, &str, bool)], width: usize) -> String {
    let join = |keep: &[bool]| {
        hints
            .iter()
            .zip(keep)
            .filter(|(_, keep)| **keep)
            .map(|((key, action, _), _)| format!("{key} {action}"))
            .collect::<Vec<_>>()
            .join("   ")
    };
    let mut keep = vec![true; hints.len()];
    let mut line = join(&keep);
    for (i, (_, _, optional)) in hints.iter().enumerate() {
        if text_cols(&line) <= width {
            break;
        }
        if *optional {
            keep[i] = false;
            line = join(&keep);
        }
    }
    // The required hints (how to save, what Esc discards) close up before
    // anything of theirs is cut.
    if text_cols(&line) > width {
        line = line.replace("   ", "  ");
    }
    line
}

/// A hairline rule across the card's full width at `row`.
fn write_rule(out: &mut String, row: u16, cols: u16, color: Rgb) {
    cup(out, row, 0);
    sgr_fg(out, color);
    out.push_str(&"\u{2500}".repeat(cols as usize));
    sgr_reset(out);
}

/// The card's title row: the title on the left and, while the change waits
/// for Save to reach the chrome, that note on the right.
fn write_card_title(
    out: &mut String,
    state: &ThemeSettings,
    title: &str,
    cols: u16,
    colors: CardColors,
) {
    cup(out, 0, 0);
    out.push_str("\x1b[1m");
    out.push_str(title);
    sgr_reset(out);
    // Right of the title: the unsaved-edit count (SET-2) — what Esc would
    // throw away, so it wins the room — then the "updates on Save" note
    // when it still fits whole.
    let mut right = cols as usize;
    let room_from = text_cols(title) + 2;
    if let Some(unsaved) = unsaved_label(state.unsaved_count()) {
        let shown = fit_cols(&unsaved, right.saturating_sub(room_from));
        right = right.saturating_sub(text_cols(&shown));
        cup(out, 0, right as u16);
        out.push_str(&shown);
        right = right.saturating_sub(2);
    }
    const BADGE: &str = "Chrome/tabs update on Save";
    if state.badge_visible() && right >= room_from + text_cols(BADGE) {
        right -= text_cols(BADGE);
        cup(out, 0, right as u16);
        sgr_fg(out, colors.accent);
        out.push_str(BADGE);
    }
    sgr_reset(out);
}

/// Rows the error band takes above the footer: none without an error.
const ERROR_BAND_ROWS: u16 = 3;

/// SET-6/SET-4: a failed or refused save on its own wrapped band ending
/// at `bottom` (inclusive) — danger ink behind a "⚠" so it is not colour
/// alone — never in place of the key hints.
fn write_error_band(out: &mut String, bottom: u16, cols: u16, error: &str, colors: CardColors) {
    let top = bottom.saturating_sub(ERROR_BAND_ROWS - 1);
    sgr_fg(out, colors.danger);
    out.push_str("\x1b[1m");
    for (i, line) in wrap_cols(
        &format!("\u{26a0} {error}"),
        cols as usize,
        ERROR_BAND_ROWS as usize,
    )
    .iter()
    .enumerate()
    {
        cup(out, top + i as u16, 0);
        out.push_str(line);
    }
    sgr_reset(out);
}

/// The footer's key hint rows for `state` on a card `cols` wide.
fn card_footer_lines(state: &ThemeSettings, cols: u16) -> Vec<String> {
    let hints = footer_hint_list(
        state.mode(),
        state.settings_search_active(),
        state.unsaved_count(),
        state.can_save(),
    );
    let hints = hints
        .iter()
        .map(|hint| (hint.key, hint.action.as_str(), hint.optional))
        .collect::<Vec<_>>();
    footer_lines(&hints, cols as usize)
}

/// The footer from `row` down: the key hints, kept even while a save error
/// shows (the error has its own band above, [`write_error_band`]), so
/// Enter's retry and Esc's discard stay named beside it.
fn write_card_footer(out: &mut String, row: u16, lines: &[String], colors: CardColors) {
    sgr_fg(out, colors.muted);
    for (i, line) in lines.iter().enumerate() {
        cup(out, row + i as u16, 0);
        out.push_str(line);
    }
    sgr_reset(out);
}

/// Width of the sample pane on the Theme card's right, and the gap before it.
const SAMPLE_COLS: u16 = 26;
const SAMPLE_GAP: u16 = 3;

/// The "Theme" overlay: a filterable theme list on the left and a sample of
/// the highlighted theme on the right, the list taking every row the card
/// has. `\x1b[?7l` disables autowrap first (matches [`draw_toast_card`]) so
/// a too-long value never bleeds onto the next logical row.
fn theme_picker_overlay_text(
    state: &ThemeSettings,
    cols: u16,
    rows: u16,
    colors: CardColors,
) -> String {
    let mut out = String::new();
    out.push_str("\x1b[?7l");
    write_card_title(&mut out, state, "Theme", cols, colors);

    // The sample needs its own column band; a card too narrow for both gives
    // the list the whole width (the terminal itself still previews).
    let show_sample = cols >= SAMPLE_COLS + SAMPLE_GAP + 24;
    let list_width = if show_sample {
        cols - SAMPLE_COLS - SAMPLE_GAP
    } else {
        cols
    };
    let sample_col = list_width + SAMPLE_GAP;

    let total = state.filtered_len();
    let highlighted = state.highlighted_index();

    // Row 1: the filter field (what typing does) with the match position.
    let count_label = match_count_label(highlighted, total);
    let field_room = (list_width as usize).saturating_sub(text_cols(&count_label) + 2);
    cup(&mut out, 1, 0);
    sgr_fg(&mut out, colors.accent);
    out.push('/');
    sgr_reset(&mut out);
    out.push(' ');
    // The caret sits where typing lands: before the placeholder, after text.
    if state.filter().is_empty() {
        sgr_fg(&mut out, colors.accent);
        out.push('\u{258f}');
        sgr_fg(&mut out, colors.muted);
        out.push_str(&fit_cols(
            "Type to filter themes",
            field_room.saturating_sub(2),
        ));
    } else {
        out.push_str(&fit_cols(state.filter(), field_room.saturating_sub(2)));
        sgr_fg(&mut out, colors.accent);
        out.push('\u{258f}');
    }
    sgr_reset(&mut out);
    cup(
        &mut out,
        1,
        list_width.saturating_sub(text_cols(&count_label) as u16),
    );
    sgr_fg(&mut out, colors.muted);
    out.push_str(&count_label);
    sgr_reset(&mut out);

    // Row 2: the All/Dark/Light filter (Tab cycles it) and, on the right,
    // the favorites toggle.
    let mut chip_col = 0u16;
    for segment in attribute_chip_segments(state.attribute_filter()) {
        cup(&mut out, 2, chip_col);
        let text = if segment.active {
            sgr_fg(&mut out, colors.accent);
            format!("[{}]", segment.label)
        } else {
            sgr_fg(&mut out, colors.muted);
            format!(" {} ", segment.label)
        };
        out.push_str(&text);
        chip_col += text_cols(&text) as u16;
        sgr_reset(&mut out);
    }
    cup(&mut out, 2, chip_col + 1);
    sgr_fg(&mut out, colors.muted);
    out.push_str("Tab");
    sgr_reset(&mut out);
    let favorites = if state.favorites_only() {
        "\u{2605} Favorites only"
    } else {
        "\u{2606} All themes"
    };
    let favorites = format!("{favorites}  Ctrl+Shift+F");
    if text_cols(&favorites) + chip_col as usize + 6 <= cols as usize {
        cup(&mut out, 2, cols - text_cols(&favorites) as u16);
        sgr_fg(
            &mut out,
            if state.favorites_only() {
                colors.accent
            } else {
                colors.muted
            },
        );
        out.push_str(&favorites);
        sgr_reset(&mut out);
    }
    write_rule(&mut out, 3, cols, colors.rule);

    // Rows 4..: the list, as tall as the card allows — less the error band
    // while a save error shows.
    let footer = card_footer_lines(state, cols);
    let footer_row = rows.saturating_sub(footer.len() as u16);
    let error_rows = if state.commit_error().is_some() {
        ERROR_BAND_ROWS
    } else {
        0
    };
    let list_top = 4u16;
    let list_rows = footer_row
        .saturating_sub(1 + error_rows)
        .saturating_sub(list_top)
        .max(1);
    let offset = highlighted
        .saturating_sub(list_rows as usize / 2)
        .min(total.saturating_sub(list_rows as usize));
    let current = state.current_theme_name();
    if total == 0 {
        cup(&mut out, list_top, 2);
        sgr_fg(&mut out, colors.muted);
        let message = if state.filter().is_empty() {
            "No favorite themes yet. Ctrl+F stars one.".to_string()
        } else {
            format!("No themes match \u{201c}{}\u{201d}.", state.filter())
        };
        for (i, line) in wrap_cols(&message, list_width as usize - 2, 2)
            .iter()
            .enumerate()
        {
            cup(&mut out, list_top + i as u16, 2);
            out.push_str(line);
        }
        // SET-5: Enter has nothing to save here, and says so.
        for (i, line) in wrap_cols(
            "Backspace to edit the filter. Nothing to save until a theme is highlighted.",
            list_width as usize - 2,
            3,
        )
        .iter()
        .enumerate()
        {
            cup(&mut out, list_top + 3 + i as u16, 2);
            out.push_str(line);
        }
        sgr_reset(&mut out);
    }
    for i in 0..list_rows {
        let idx = offset + i as usize;
        let Some((name, positions)) = state.filtered_entry(idx) else {
            break;
        };
        let row = list_top + i;
        let selected = idx == highlighted;
        let is_current = name == current;
        let is_favorite = state.is_favorite(name);
        cup(&mut out, row, 0);
        if selected {
            sgr_bg(&mut out, colors.selected_bg);
            out.push_str(&" ".repeat(list_width as usize));
            cup(&mut out, row, 0);
            sgr_fg(&mut out, colors.accent);
            out.push('\u{258c}');
            sgr_reset_fg(&mut out);
        } else {
            out.push(' ');
        }
        out.push(' ');
        // Right side: "current" for the theme Esc returns to, and a star on
        // favorites, both kept clear of the name.
        let tag = match (is_current, is_favorite) {
            (true, true) => "current \u{2605}",
            (true, false) => CURRENT_THEME_NOTE,
            (false, true) => "\u{2605}",
            (false, false) => "",
        };
        let name_room = (list_width as usize)
            .saturating_sub(2)
            .saturating_sub(if tag.is_empty() {
                0
            } else {
                text_cols(tag) + 2
            });
        let shown = fit_cols(name, name_room);
        // Matched characters in the accent, like the palette's highlight.
        for (ci, ch) in shown.chars().enumerate() {
            let matched = positions.contains(&ci) && !state.filter().is_empty();
            if matched {
                // Bold as well as the accent: a previewed theme's accent can
                // sit close to the text color.
                out.push_str("\x1b[1m");
                sgr_fg(&mut out, colors.accent);
                out.push(ch);
                out.push_str("\x1b[22m");
                sgr_reset_fg(&mut out);
            } else {
                out.push(ch);
            }
        }
        if !tag.is_empty() {
            cup(&mut out, row, list_width - text_cols(tag) as u16 - 1);
            sgr_fg(
                &mut out,
                if is_favorite && !is_current {
                    colors.accent
                } else {
                    colors.muted
                },
            );
            out.push_str(tag);
        }
        sgr_reset(&mut out);
    }

    if show_sample
        && let Some(theme_def) = state.highlighted_theme_name().and_then(noa_theme::resolve)
    {
        write_theme_sample(
            &mut out,
            theme_def,
            sample_col,
            list_top,
            footer_row.saturating_sub(1 + error_rows),
            colors,
        );
    }

    write_rule(
        &mut out,
        footer_row.saturating_sub(1 + error_rows).max(list_top),
        cols,
        colors.rule,
    );
    if let Some(error) = state.commit_error() {
        write_error_band(&mut out, footer_row.saturating_sub(1), cols, error, colors);
    }
    write_card_footer(&mut out, footer_row, &footer, colors);
    out
}

/// The highlighted theme's sample: its 16 ANSI colors, the fg/bg/cursor/
/// selection swatches, a truecolor ramp, sample text and the contrast ratio,
/// in rows `top..bottom` from column `col`.
fn write_theme_sample(
    out: &mut String,
    theme_def: &noa_theme::ThemeDef,
    col: u16,
    top: u16,
    bottom: u16,
    colors: CardColors,
) {
    cup(out, top, col);
    sgr_fg(out, colors.muted);
    out.push_str(&fit_cols(theme_def.name, SAMPLE_COLS as usize));
    sgr_reset(out);
    let swatch_top = top + 1;
    // `sample_swatches` always pushes in the same fixed order (16 ANSI,
    // then fg/bg/cursor/selection, then one truecolor sample) — a semantic
    // swatch's position among just the non-ANSI entries (0..4) gives its
    // column slot directly, no separate counter needed.
    let mut semantic_slot = 0u16;
    for swatch in sample_swatches(theme_def) {
        match swatch {
            Swatch::Ansi(index, color) => {
                let row = swatch_top + u16::from(index) / 8;
                if row >= bottom {
                    continue;
                }
                cup(out, row, col + (u16::from(index) % 8) * 2);
                sgr_bg(out, color);
                out.push_str("  ");
                sgr_reset(out);
            }
            Swatch::Foreground(color)
            | Swatch::Background(color)
            | Swatch::Cursor(color)
            | Swatch::Selection(color) => {
                let slot = semantic_slot;
                semantic_slot += 1;
                if swatch_top + 2 >= bottom {
                    continue;
                }
                cup(out, swatch_top + 2, col + slot * 4);
                sgr_bg(out, color);
                out.push_str("   ");
                sgr_reset(out);
            }
            Swatch::Truecolor(_) => {
                if swatch_top + 3 >= bottom {
                    continue;
                }
                cup(out, swatch_top + 3, col);
                for step in 0..16u16 {
                    let t = f32::from(step) / 15.0;
                    let span = f32::from(0xe0_u8 - 0x20_u8);
                    let r = (0x20_u8 as f32 + t * span) as u8;
                    let b = (0xe0_u8 as f32 - t * span) as u8;
                    sgr_bg(out, Rgb::new(r, 0x60, b));
                    out.push(' ');
                }
                sgr_reset(out);
            }
        }
    }
    // R-33: representative sample text lines, below the truecolor ramp
    // (ux.md §7's "color chip → text-in-context" ordering).
    let text_top = swatch_top + 5;
    for (i, line) in sample_lines(theme_def).into_iter().enumerate() {
        let row = text_top + i as u16;
        if row >= bottom {
            break;
        }
        cup(out, row, col);
        sgr_bg(out, line.bg);
        let mut used = 0usize;
        for span in &line.spans {
            let room = (SAMPLE_COLS as usize).saturating_sub(used);
            let text = fit_cols(span.text, room);
            used += text_cols(&text);
            sgr_fg(out, span.fg);
            out.push_str(&text);
        }
        sgr_reset(out);
    }
    // R-27: contrast ratio, below the sample lines (ux.md §3's
    // "abstract → concrete → summary number" ordering ends here).
    let contrast_row = text_top + 4;
    if contrast_row < bottom {
        let (label, warn) = contrast_label(theme_def.default_fg, theme_def.default_bg);
        cup(out, contrast_row, col);
        sgr_fg(out, if warn { colors.danger } else { colors.muted });
        out.push_str(&fit_cols(&label, SAMPLE_COLS as usize));
        sgr_reset(out);
    }
}

/// Restore the default foreground, keeping any background (the selected
/// row's band) in place.
fn sgr_reset_fg(out: &mut String) {
    out.push_str("\x1b[39m");
}

/// Columns of the Settings card's setting-name column: the longest label
/// plus a two-column gap, so a value never touches its name.
fn settings_label_cols() -> usize {
    SettingsRowKind::ALL
        .iter()
        .map(|kind| text_cols(kind.label()))
        .max()
        .unwrap_or(0)
        + 2
}

/// The apply-timing tag's column count: the widest badge word.
const BADGE_COLS: usize = 9;

/// The "Settings" overlay: a search field, the rows (name, value, when the
/// change applies), the selected row's description and the key hints.
fn settings_rows_overlay_text(
    state: &ThemeSettings,
    cols: u16,
    rows: u16,
    colors: CardColors,
) -> String {
    let mut out = String::new();
    out.push_str("\x1b[?7l");
    write_card_title(&mut out, state, "Settings", cols, colors);

    // Row 1: the search field — always shown, so how to find a setting is
    // visible before anyone presses Tab.
    let search_active = state.settings_search_active();
    // Fix F3/C-5 (mandatory): the same brief post-Reset highlight AppKit
    // shows, propagated to the wgpu fallback so both surfaces carry the
    // misfire-detection cue.
    let reset_flash = state.reset_flash_active(std::time::Instant::now());
    cup(&mut out, 1, 0);
    sgr_fg(&mut out, colors.accent);
    out.push('/');
    sgr_reset(&mut out);
    out.push(' ');
    if search_active {
        out.push_str(&fit_cols(state.settings_filter(), cols as usize - 4));
        sgr_fg(&mut out, colors.accent);
        out.push('\u{258f}');
    } else {
        sgr_fg(&mut out, colors.muted);
        out.push_str(&fit_cols("Press Tab to search settings", cols as usize - 2));
    }
    sgr_reset(&mut out);
    write_rule(&mut out, 2, cols, colors.rule);

    // Bottom: a rule, two description lines, the error band while a save
    // error shows, the footer.
    let footer = card_footer_lines(state, cols);
    let footer_row = rows.saturating_sub(footer.len() as u16);
    let error_rows = if state.commit_error().is_some() {
        ERROR_BAND_ROWS
    } else {
        0
    };
    let description_rows = 2u16;
    let description_top = footer_row.saturating_sub(description_rows + error_rows);
    let bottom_rule = description_top.saturating_sub(1);
    let settings_top = 3u16;
    let visible_cap = bottom_rule.saturating_sub(settings_top).max(1);

    if search_active && state.settings_filtered_len() == 0 {
        cup(&mut out, settings_top + 1, 2);
        sgr_fg(&mut out, colors.muted);
        out.push_str(&fit_cols(
            &format!(
                "No settings match \u{201c}{}\u{201d}. Backspace to edit, Tab to show all, \
                 {FOOTER_KEY_BACKTAB} for Theme.",
                state.settings_filter()
            ),
            cols as usize - 2,
        ));
        sgr_reset(&mut out);
    } else {
        let items = state.settings_list();
        let highlight = state.settings_list_highlight(&items).unwrap_or(0);
        let window = settings_list_window(items.len(), highlight, visible_cap as usize);
        for (i, item) in items[window.offset..window.offset + window.shown]
            .iter()
            .enumerate()
        {
            let row = settings_top + i as u16;
            match *item {
                SettingsListItem::Heading(section) => {
                    cup(&mut out, row, 2);
                    sgr_fg(&mut out, colors.muted);
                    out.push_str(&fit_cols(section.label(), cols as usize - 4));
                    sgr_reset(&mut out);
                }
                SettingsListItem::Row(row_idx) => write_settings_row(
                    &mut out,
                    state,
                    row_idx,
                    window.offset + i == highlight,
                    row,
                    cols,
                    colors,
                    reset_flash,
                ),
            }
        }
        // Scroll cues when lines are off screen above or below.
        if window.more_above {
            cup(&mut out, settings_top, cols - 1);
            sgr_fg(&mut out, colors.muted);
            out.push('\u{2191}');
            sgr_reset(&mut out);
        }
        if window.more_below {
            cup(&mut out, settings_top + window.shown as u16 - 1, cols - 1);
            sgr_fg(&mut out, colors.muted);
            out.push('\u{2193}');
            sgr_reset(&mut out);
        }
    }

    write_rule(&mut out, bottom_rule, cols, colors.rule);
    // R-6: the highlighted row's description, wrapped rather than cut —
    // while searching, the search highlight's (none when nothing matches).
    let described = if search_active {
        state.settings_filtered_row_index(state.settings_highlighted_index())
    } else {
        Some(state.selected_row())
    };
    // A narrow card has no apply-timing column, so the selected row's
    // timing leads its description instead.
    let description = match described {
        Some(idx) if !settings_badge_column(cols) => {
            let kind = SettingsRowKind::ALL[idx];
            format!(
                "{} \u{b7} {}",
                state.liveness(kind).badge_text(),
                kind.description()
            )
        }
        Some(idx) => SettingsRowKind::ALL[idx].description().to_string(),
        None => String::new(),
    };
    sgr_fg(&mut out, colors.muted);
    for (i, line) in wrap_cols(&description, cols as usize, description_rows as usize)
        .iter()
        .enumerate()
    {
        cup(&mut out, description_top + i as u16, 0);
        out.push_str(line);
    }
    sgr_reset(&mut out);

    if let Some(error) = state.commit_error() {
        write_error_band(&mut out, footer_row.saturating_sub(1), cols, error, colors);
    }
    write_card_footer(&mut out, footer_row, &footer, colors);
    out
}

/// Whether a Settings card `cols` wide keeps the apply-timing column: below
/// 60 columns it gives way so values keep their room (SET-1).
fn settings_badge_column(cols: u16) -> bool {
    cols >= 60
}

/// One settings row (R-1/R-3/R-6): the setting's name, its value (with any
/// restart note, muted) and, right-aligned, when a change applies — the same
/// badge words as AppKit. The selected row sits on the selected-row band
/// behind an accent bar, like the command palette's.
#[allow(clippy::too_many_arguments)]
fn write_settings_row(
    out: &mut String,
    state: &ThemeSettings,
    row_idx: usize,
    selected: bool,
    row: u16,
    cols: u16,
    colors: CardColors,
    reset_flash: bool,
) {
    let kind = SettingsRowKind::ALL[row_idx];
    // Fix F3/C-5 (mandatory): mirrors AppKit's flash — while flashing, the
    // whole row's background is the accent and the text keeps the default
    // foreground, since neither the accent nor the muted tone is guaranteed
    // to contrast against an accent background.
    let flashing = selected && reset_flash;
    let band = if flashing {
        Some(colors.accent)
    } else {
        selected.then_some(colors.selected_bg)
    };
    let tint = |out: &mut String, color: Rgb| {
        if !flashing {
            sgr_fg(out, color);
        }
    };
    cup(out, row, 0);
    if let Some(band) = band {
        sgr_bg(out, band);
        out.push_str(&" ".repeat(cols as usize));
        cup(out, row, 0);
    }
    if selected {
        tint(out, colors.accent);
        out.push('\u{258c}');
        sgr_reset_fg(out);
    } else {
        out.push(' ');
    }
    out.push(' ');

    // SET-1: a narrow card shrinks the name column (names are cut before
    // values) and drops the apply-timing column.
    let badge_column = settings_badge_column(cols);
    let label_cols = settings_label_cols().min((cols as usize * 2 / 5).max(12));
    out.push_str(&fit_cols(kind.label(), label_cols - 1));
    out.push_str(
        &" ".repeat(label_cols.saturating_sub(text_cols(&fit_cols(kind.label(), label_cols - 1)))),
    );

    let editing = selected && !state.settings_search_active();
    let value = format_row_value(kind, &state.rows()[row_idx].draft, editing);
    // The note that matters most rides beside the value: a value Save
    // refuses (danger, SET-4), a row Glassmorphism sets (SET-10), then —
    // this card being the off-macOS renderer, where a macOS-only setting
    // has no effect — "(macOS only)", then the restart note.
    let (reason, reason_color) = if state.row_is_invalid(kind) {
        (INVALID_VALUE_NOTE, colors.danger)
    } else if state.row_is_glass_managed(kind) {
        (GLASS_MANAGED_NOTE, colors.muted)
    } else if kind.macos_only() {
        ("(macOS only)", colors.muted)
    } else {
        (
            state.restart_reason(kind).note().unwrap_or(""),
            colors.muted,
        )
    };
    // Two columns before the value carry SET-2's unsaved dot.
    let badge_cols = if badge_column { BADGE_COLS + 1 } else { 0 };
    let value_room = (cols as usize).saturating_sub(2 + label_cols + 2 + badge_cols + 2);
    if state.row_touched(kind) {
        out.push_str("\u{25cf} ");
    } else {
        out.push_str("  ");
    }
    if value.trim().is_empty() {
        tint(out, colors.muted);
        out.push_str(&fit_cols("Default", value_room));
        sgr_reset_fg(out);
    } else {
        // SET-9: a value being typed keeps its end (and the caret) in view.
        let value = if editing && value.ends_with('|') {
            fit_cols_head(&value, value_room)
        } else {
            fit_cols(&value, value_room)
        };
        let used = text_cols(&value);
        out.push_str(&value);
        // Short of room, a note keeps its first word whole ("invalid")
        // rather than a cut-off phrase.
        let room = value_room.saturating_sub(used + 1);
        let reason = if text_cols(reason) <= room {
            reason
        } else {
            reason.split(' ').next().unwrap_or(reason)
        };
        if !reason.is_empty() && text_cols(reason) <= room {
            out.push(' ');
            tint(out, reason_color);
            out.push_str(reason);
            sgr_reset_fg(out);
        }
    }

    if !badge_column {
        sgr_reset(out);
        return;
    }
    let liveness = state.liveness(kind);
    let badge = liveness.badge_text();
    // Two columns stay free at the right: a gap and the scroll cue's column.
    cup(out, row, cols.saturating_sub(text_cols(badge) as u16 + 2));
    tint(
        out,
        if liveness == Liveness::Live {
            colors.accent
        } else {
            colors.muted
        },
    );
    out.push_str(badge);
    sgr_reset(out); // also ends a band's `sgr_bg` so it never bleeds into the next `cup()`
}

/// One pane's scrollbar input: its rect and scroll state, captured while the
/// pane's `Terminal` lock was already held, and how prominently to draw it.
pub(in crate::app) struct ScrollThumb {
    pub(in crate::app) pane: PaneRectApp,
    pub(in crate::app) scroll: scrollbar::ScrollState,
    pub(in crate::app) emphasis: scrollbar::Emphasis,
}

/// Composite each pane's scrollbar along its right edge: a thin rounded
/// thumb, widened and laid over a faint track while the pointer is at that
/// edge or holds the thumb. State-driven, no timers: a pane is listed only
/// while scrolled back, hovered or dragged.
pub(in crate::app) fn draw_scrollbar_thumbs(
    gpu: &mut GpuState,
    surface_format: wgpu::TextureFormat,
    view: &wgpu::TextureView,
    surface_size: PixelSize,
    thumbs: &[ScrollThumb],
    scale: f32,
) {
    if thumbs.is_empty() {
        return;
    }
    ensure_card_pipeline(gpu, surface_format);
    let theme = active_theme(&gpu.theme, &gpu.preview_theme);
    let style = OverlayStyle::from_theme(theme);
    let (tint, least_opacity) =
        scrollbar::thumb_ink(rgb_from_rgba(style.muted_fg()), theme.default_bg);
    {
        let GpuState {
            device,
            queue,
            chrome_textures,
            ..
        } = gpu;
        if ensure_tint_texture(
            device,
            queue,
            &mut chrome_textures.scrollbar_tex,
            "noa-scrollbar-thumb",
            [tint.r, tint.g, tint.b, 255],
        ) {
            #[cfg(debug_assertions)]
            chrome_textures.record_rebuild();
        }
    }
    let (Some(card), Some((_, tint_view))) = (
        gpu.palette_card.as_ref(),
        gpu.chrome_textures.scrollbar_tex.as_ref(),
    ) else {
        return;
    };

    let draw_pill = |rect: PaneRectApp, opacity: f32| {
        let pill_style = CardStyle {
            background: [0.0; 4],
            border_color: [0.0; 4],
            focus_color: [0.0; 4],
            corner_radius: rect.w as f32 / 2.0,
            border_width: 0.0,
            focus_width: 0.0,
            focus_glow_width: 0.0,
        };
        card.pipeline.overlay_texture_cards_with_opacity(
            &gpu.device,
            &gpu.queue,
            view,
            surface_size,
            &pill_style,
            &[CardTexturePlacement {
                texture_view: tint_view,
                x: rect.x,
                y: rect.y,
                w: rect.w,
                h: rect.h,
                selected: false,
            }],
            opacity,
        );
    };
    for thumb in thumbs {
        if let Some(opacity) = thumb.emphasis.track_opacity()
            && let Some(track) = scrollbar::track(thumb.pane, scale)
        {
            draw_pill(track, opacity);
        }
        if let Some(rect) = scrollbar::thumb(thumb.pane, thumb.scroll, scale, thumb.emphasis) {
            draw_pill(rect, thumb.emphasis.thumb_opacity().max(least_opacity));
        }
    }
}

pub(in crate::app) fn draw_moving_divider(
    gpu: &mut GpuState,
    surface_format: wgpu::TextureFormat,
    view: &wgpu::TextureView,
    surface_size: PixelSize,
    line: PaneRectApp,
) {
    ensure_card_pipeline(gpu, surface_format);
    let ink = chrome().accent;
    let GpuState {
        device,
        queue,
        chrome_textures,
        ..
    } = gpu;
    if ensure_tint_texture(
        device,
        queue,
        &mut chrome_textures.moving_divider_tex,
        "noa-moving-divider",
        [ink.r, ink.g, ink.b, 255],
    ) {
        #[cfg(debug_assertions)]
        chrome_textures.record_rebuild();
    }
    if let (Some(card), Some((_, tint_view))) = (
        gpu.palette_card.as_ref(),
        gpu.chrome_textures.moving_divider_tex.as_ref(),
    ) {
        card.pipeline.overlay_texture_cards(
            &gpu.device,
            &gpu.queue,
            view,
            surface_size,
            &CardStyle {
                background: [0.0; 4],
                border_color: [0.0; 4],
                focus_color: [0.0; 4],
                corner_radius: 0.0,
                border_width: 0.0,
                focus_width: 0.0,
                focus_glow_width: 0.0,
            },
            &[CardTexturePlacement {
                texture_view: tint_view,
                x: line.x,
                y: line.y,
                w: line.w,
                h: line.h,
                selected: false,
            }],
        );
    }
}

/// Composite the `visual-bell` flash: a brief translucent white wash over the
/// whole window.
pub(in crate::app) fn draw_bell_flash(
    gpu: &mut GpuState,
    surface_format: wgpu::TextureFormat,
    view: &wgpu::TextureView,
    surface_size: PixelSize,
    // The part of the surface the flash washes; see `window_card_area`.
    area: PaneRectApp,
) {
    ensure_card_pipeline(gpu, surface_format);
    // A wash of the theme's own foreground: a fixed white one vanished on
    // light themes (1.00:1 on GitHub Light).
    let wash = active_theme(&gpu.theme, &gpu.preview_theme).default_fg;
    {
        let GpuState {
            device,
            queue,
            chrome_textures,
            ..
        } = gpu;
        if ensure_tint_texture(
            device,
            queue,
            &mut chrome_textures.bell_flash_tex,
            "noa-bell-flash",
            [wash.r, wash.g, wash.b, 56], // ~22% foreground wash
        ) {
            #[cfg(debug_assertions)]
            chrome_textures.record_rebuild();
        }
    }
    let (Some(card), Some((_, flash_view))) = (
        gpu.palette_card.as_ref(),
        gpu.chrome_textures.bell_flash_tex.as_ref(),
    ) else {
        return;
    };
    let flash_style = CardStyle {
        background: [0.0; 4],
        border_color: [0.0; 4],
        focus_color: [0.0; 4],
        corner_radius: 0.0,
        border_width: 0.0,
        focus_width: 0.0,
        focus_glow_width: 0.0,
    };
    card.pipeline.overlay_texture_cards(
        &gpu.device,
        &gpu.queue,
        view,
        surface_size,
        &flash_style,
        &[CardTexturePlacement {
            texture_view: flash_view,
            x: area.x,
            y: area.y,
            w: area.w,
            h: area.h,
            selected: false,
        }],
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme_settings::tests::settings_init;

    /// The rows `text` draws on a `cols` × `rows` card, as plain text.
    fn screen(text: &str, cols: u16, rows: u16) -> Vec<String> {
        let mut term = Terminal::new(GridSize::new(cols, rows));
        Stream::new().feed(text.as_bytes(), &mut term);
        FrameSnapshot::from_terminal(&mut term)
            .rows
            .iter()
            .map(|row| {
                row.cells
                    .iter()
                    .filter(|cell| !cell.attrs.contains(noa_core::CellAttrs::WIDE_SPACER))
                    .map(|cell| cell.ch)
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect()
    }

    // R-9: in a 40-column pane the card is 32 columns, too narrow for the
    // required hints on one row; they wrap whole instead of cutting what
    // Esc discards.
    #[test]
    fn a_40_column_pane_keeps_what_esc_discards_readable() {
        for pane_cols in [40, 38] {
            let (cols, rows) = theme_settings_card_grid(pane_cols, 24);
            let mut state = ThemeSettings::open(settings_init());
            state.adjust(1, std::time::Instant::now());
            let text = theme_settings_overlay_text(&state, cols, rows, card_colors(&Theme::new()));
            let lines = screen(&text, cols, rows);
            let footer = &lines[lines.len() - 2..];
            assert!(
                footer
                    .iter()
                    .any(|line| line.contains("Esc Discard 1 change")),
                "{footer:?}"
            );
            assert!(
                footer.iter().any(|line| line.contains("Save")),
                "{footer:?}"
            );
            assert!(
                footer.iter().all(|line| !line.contains('\u{2026}')),
                "{footer:?}"
            );
        }
    }

    #[test]
    fn hints_that_fit_stay_on_one_row() {
        let hints = [("Enter", "Save", false), ("Esc", "Cancel", false)];
        assert_eq!(footer_lines(&hints, 40), vec!["Enter Save   Esc Cancel"]);
        assert_eq!(
            footer_lines(&hints, 12),
            vec!["Enter Save".to_string(), "Esc Cancel".to_string()]
        );
    }
}
