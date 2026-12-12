use std::fmt::Write as _;

use super::*;

const SIDEBAR_CARD_RULE_HEIGHT: f32 = 1.0;
const SIDEBAR_CARD_RULE_BORDER_MIX: f32 = 0.34;
const SIDEBAR_CARD_STATIC_FILL_OPACITY: f32 = 0.0;
const SIDEBAR_CARD_FILLED_OPACITY: f32 = 1.0;
const SIDEBAR_PROGRESS_HEIGHT: f32 = 3.0;
const SIDEBAR_PROGRESS_INSET_X: f32 = 5.0;

/// Filled portions of the bottom progress track. Determinate progress uses a
/// validated percentage; indeterminate progress uses a static three-segment
/// silhouette so it remains meaningful without a continuous animation loop.
fn progress_fill_rects(track: SidebarRect, kind: ProgressBarKind) -> Vec<SidebarRect> {
    if track.w == 0 || track.h == 0 {
        return Vec::new();
    }
    match kind {
        ProgressBarKind::Determinate(percent) => {
            let width = ((u64::from(track.w) * u64::from(percent) + 50) / 100) as u32;
            (width > 0)
                .then(|| SidebarRect::new(track.x, track.y, width.min(track.w), track.h))
                .into_iter()
                .collect()
        }
        ProgressBarKind::Indeterminate => {
            let unit = (track.w / 7).max(1);
            [0, 3, 6]
                .into_iter()
                .filter_map(|index| {
                    let x = track.x.saturating_add(index * unit);
                    let right = x.saturating_add(unit).min(track.right());
                    (right > x).then(|| SidebarRect::new(x, track.y, right - x, track.h))
                })
                .collect()
        }
    }
}

fn progress_track_rect(card: SidebarRect, scale: f32) -> SidebarRect {
    let inset = (SIDEBAR_PROGRESS_INSET_X * scale).round() as u32;
    let track_h = ((SIDEBAR_PROGRESS_HEIGHT * scale).round().max(1.0) as u32).min(card.h);
    SidebarRect::new(
        card.x.saturating_add(inset),
        card.bottom().saturating_sub(track_h),
        card.w.saturating_sub(inset.saturating_mul(2)),
        track_h,
    )
}

fn sidebar_model_has_progress(model: &SidebarDrawModel) -> bool {
    model.cards.iter().any(|card| card.progress_bar.is_some())
        || model
            .dragging
            .as_ref()
            .is_some_and(|card| card.progress_bar.is_some())
}

fn sidebar_card_fill_opacity(filled: bool) -> f32 {
    if filled {
        SIDEBAR_CARD_FILLED_OPACITY
    } else {
        SIDEBAR_CARD_STATIC_FILL_OPACITY
    }
}

/// Scale a chrome raster's clear alpha by the palette alpha of its surface
/// class.
///
/// The sidebar composites through `overlay_texture_cards`, which ignores
/// `CardStyle::background` entirely — `card.wgsl` takes its output alpha from
/// the sampled texture (`tex.a`). A surface is therefore exactly as
/// translucent as the alpha it was *rasterized* with, and a glass palette
/// only reaches the screen if it is applied here, at raster time. Opaque
/// palettes carry `1.0`, so every call is a no-op with `glassmorphism` off.
fn chrome_raster_alpha(base: f32, palette_alpha: f32) -> f32 {
    (base * palette_alpha).clamp(0.0, 1.0)
}

/// Resolve categorical status-rail geometry. Activity is deliberately broken
/// into three equal-looking segments so it cannot be mistaken for a 100%
/// progress bar; bell is a centered notch; attention is a solid rail.
fn status_rail_rects(card: SidebarRect, kind: StatusRailKind, rail_w: u32) -> Vec<SidebarRect> {
    let rail_w = rail_w.min(card.w);
    if rail_w == 0 || card.h == 0 {
        return Vec::new();
    }
    match kind {
        StatusRailKind::Attention => {
            vec![SidebarRect::new(card.x, card.y, rail_w, card.h)]
        }
        StatusRailKind::UnreadBell => {
            let notch_h = (card.h / 3).max(rail_w.saturating_mul(2)).min(card.h);
            vec![SidebarRect::new(
                card.x,
                card.y + (card.h - notch_h) / 2,
                rail_w,
                notch_h,
            )]
        }
        StatusRailKind::Activity => {
            // Fewer than three one-pixel segments plus two two-pixel gaps
            // cannot preserve the segmented silhouette; degrade to a rail.
            if card.h < 7 {
                return vec![SidebarRect::new(card.x, card.y, rail_w, card.h)];
            }
            let gap = rail_w.max(2).min(card.h / 4);
            let total_gap = gap.saturating_mul(2);
            if card.h <= total_gap {
                return vec![SidebarRect::new(card.x, card.y, rail_w, card.h)];
            }
            let usable = card.h - total_gap;
            let base_h = usable / 3;
            let remainder = usable % 3;
            let mut y = card.y;
            (0..3)
                .filter_map(|index| {
                    let h = base_h + u32::from(index < remainder);
                    let rect = (h > 0).then(|| SidebarRect::new(card.x, y, rail_w, h));
                    y = y.saturating_add(h).saturating_add(gap);
                    rect
                })
                .collect()
        }
    }
}

/// Rasterize one synthetic sidebar grid (background + positioned text/dots)
/// with the reused `Renderer` into `view`. `base_bg` supplies the clear RGB and
/// default cell background; `bg_opacity` scales that clear alpha (0.0 makes the
/// texture text-only, 1.0 keeps it fully opaque). The card composite shader
/// passes the sampled texture alpha through (`card.wgsl`), so callers decide
/// whether a scratch is a surface or just foreground content.
#[allow(clippy::too_many_arguments)]
fn rasterize_runs(
    renderer: &mut Renderer,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    font: &mut FontGrid,
    theme: &Theme,
    view: &wgpu::TextureView,
    size: PixelSize,
    grid: GridSize,
    base_bg: Rgb,
    bg_opacity: f32,
    runs: &[SidebarTextRun],
) {
    let mut term = Terminal::new(grid);
    term.set_base_colors(chrome().fg, base_bg, chrome().fg, theme.palette);
    let mut stream = Stream::new();
    // Autowrap off so a long cwd/preview clips at the right margin instead of
    // wrapping to the next row and shifting every run below it.
    stream.feed(b"\x1b[?7l", &mut term);
    let mut feed = String::new();
    for run in runs {
        feed.clear();
        // CUP is 1-based; position, optional bold, truecolor fg (+bg), write, reset.
        let _ = write!(feed, "\x1b[{};{}H", run.row + 1, run.col + 1);
        if run.bold {
            let _ = write!(feed, "\x1b[1m");
        }
        let _ = write!(feed, "\x1b[38;2;{};{};{}m", run.fg.r, run.fg.g, run.fg.b);
        if let Some(bg) = run.bg {
            let _ = write!(feed, "\x1b[48;2;{};{};{}m", bg.r, bg.g, bg.b);
        }
        let _ = write!(feed, "{}\x1b[0m", run.text);
        stream.feed(feed.as_bytes(), &mut term);
    }
    let mut snapshot = FrameSnapshot::from_terminal(&mut term);
    snapshot.cursor.visible = false;

    renderer.resize(size);
    renderer.rebuild_cells(&snapshot, font, theme);
    let mut clear_color = rgb_to_rgba(base_bg);
    clear_color[3] *= bg_opacity.clamp(0.0, 1.0);
    renderer.set_clear_color(clear_color);
    renderer.sync_atlas(device, queue, font);
    renderer.draw(device, queue, view);
}

#[allow(clippy::too_many_arguments)]
fn draw_sidebar_progress(
    renderer: &mut Renderer,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    font: &mut FontGrid,
    theme: &Theme,
    pipeline: &CardPipeline,
    band_view: &wgpu::TextureView,
    band_size: PixelSize,
    progress_view: &wgpu::TextureView,
    card_w: u32,
    scale: f32,
    panel_bg: Rgb,
    card_rect: SidebarRect,
    progress: ProgressBar,
) {
    let track = progress_track_rect(card_rect, scale);
    if track.w == 0 || track.h == 0 {
        return;
    }
    let scratch_size = PixelSize {
        w: card_w.max(1),
        h: (SIDEBAR_PROGRESS_HEIGHT * scale).round().max(1.0) as u32,
    };
    let track_color = mix_rgb(panel_bg, chrome().divider, 0.58);
    rasterize_runs(
        renderer,
        device,
        queue,
        font,
        theme,
        progress_view,
        scratch_size,
        GridSize { cols: 1, rows: 1 },
        track_color,
        1.0,
        &[],
    );
    let style = |color: Rgb| CardStyle {
        background: rgb_to_rgba(color),
        border_color: [0.0; 4],
        focus_color: [0.0; 4],
        corner_radius: track.h as f32 / 2.0,
        border_width: 0.0,
        focus_width: 0.0,
        focus_glow_width: 0.0,
    };
    pipeline.overlay_texture_cards(
        device,
        queue,
        band_view,
        band_size,
        &style(track_color),
        &[CardTexturePlacement {
            texture_view: progress_view,
            x: track.x,
            y: track.y,
            w: track.w,
            h: track.h,
            selected: false,
        }],
    );
    rasterize_runs(
        renderer,
        device,
        queue,
        font,
        theme,
        progress_view,
        scratch_size,
        GridSize { cols: 1, rows: 1 },
        progress.color,
        1.0,
        &[],
    );
    let placements: Vec<_> = progress_fill_rects(track, progress.kind)
        .into_iter()
        .map(|rect| CardTexturePlacement {
            texture_view: progress_view,
            x: rect.x,
            y: rect.y,
            w: rect.w,
            h: rect.h,
            selected: false,
        })
        .collect();
    pipeline.overlay_texture_cards(
        device,
        queue,
        band_view,
        band_size,
        &style(progress.color),
        &placements,
    );
}

/// Ensure `slot` holds a scratch render texture of exactly `size`/`format`,
/// reallocating only when either changes (reused frame-to-frame — F2).
/// Returns whether it actually (re)built the texture, so `ChromeTextures`
/// call sites can feed [`ChromeTextures::record_rebuild`] (NFR-2/AC-18).
#[must_use]
pub(super) fn ensure_scratch(
    slot: &mut Option<(PixelSize, wgpu::Texture, wgpu::TextureView)>,
    device: &wgpu::Device,
    size: PixelSize,
    format: wgpu::TextureFormat,
    label: &'static str,
) -> bool {
    let size = PixelSize {
        w: size.w.max(1),
        h: size.h.max(1),
    };
    let rebuilt = slot
        .as_ref()
        .is_none_or(|(s, t, _)| *s != size || t.format() != format);
    if rebuilt {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width: size.w,
                height: size.h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        *slot = Some((size, texture, view));
    }
    rebuilt
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SidebarFontCacheKey {
    atlas_identity: u64,
    mask_atlas_generation: u64,
    color_atlas_generation: u64,
    atlas_eviction_generation: u64,
}

impl SidebarFontCacheKey {
    fn from_font(font: &FontGrid) -> Self {
        Self {
            atlas_identity: font.atlas_identity(),
            mask_atlas_generation: font.mask_atlas_generation(),
            color_atlas_generation: font.color_atlas_generation(),
            atlas_eviction_generation: font.atlas_eviction_generation(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::app) struct SidebarRasterCacheKey {
    surface_format: wgpu::TextureFormat,
    padding: GridPadding,
    theme: Theme,
    chrome: crate::chrome::ChromePalette,
    font: SidebarFontCacheKey,
    model: SidebarDrawModel,
}

/// A [`SidebarRasterCacheKey`] over the current frame's inputs. Comparing this
/// costs nothing per hit; the model only gets cloned on the redraw that stores
/// it (sidebar redraws run per frame, nearly all of them hits).
#[derive(Clone, Copy, PartialEq)]
struct SidebarRasterInputs<'a> {
    surface_format: wgpu::TextureFormat,
    padding: GridPadding,
    theme: &'a Theme,
    chrome: crate::chrome::ChromePalette,
    font: SidebarFontCacheKey,
    model: &'a SidebarDrawModel,
}

impl SidebarRasterInputs<'_> {
    fn to_key(self) -> SidebarRasterCacheKey {
        SidebarRasterCacheKey {
            surface_format: self.surface_format,
            padding: self.padding,
            theme: self.theme.clone(),
            chrome: self.chrome,
            font: self.font,
            model: self.model.clone(),
        }
    }
}

impl SidebarRasterCacheKey {
    fn inputs(&self) -> SidebarRasterInputs<'_> {
        SidebarRasterInputs {
            surface_format: self.surface_format,
            padding: self.padding,
            theme: &self.theme,
            chrome: self.chrome,
            font: self.font,
            model: &self.model,
        }
    }
}

fn sidebar_cache_hit(
    previous: Option<&SidebarRasterCacheKey>,
    next: SidebarRasterInputs<'_>,
) -> bool {
    previous.is_some_and(|previous| previous.inputs() == next)
}

fn composite_sidebar_band_cache(
    gpu: &GpuState,
    view: &wgpu::TextureView,
    surface_size: PixelSize,
    model: &SidebarDrawModel,
) {
    let flat_style = CardStyle {
        background: chrome().backdrop_rgba(active_theme(&gpu.theme, &gpu.preview_theme).default_bg),
        border_color: [0.0; 4],
        focus_color: [0.0, 0.0, 0.0, 1.0],
        corner_radius: 0.0,
        border_width: 0.0,
        focus_width: 0.0,
        focus_glow_width: SEAM_SHADOW_WIDTH * model.scale,
    };
    let (Some(band_card), Some((_, _, band_view))) = (
        gpu.chrome_textures.sidebar_band_card.as_ref(),
        gpu.chrome_textures.sidebar_band.as_ref(),
    ) else {
        return;
    };
    band_card.pipeline.overlay_texture_cards(
        &gpu.device,
        &gpu.queue,
        view,
        surface_size,
        &flat_style,
        &[CardTexturePlacement {
            texture_view: band_view,
            x: 0,
            y: 0,
            w: model.inset,
            h: model.height,
            selected: true,
        }],
    );
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SidebarCardFrame {
    Resting,
    Selected,
    Attention,
}

/// The style every sidebar card composites with: the current card (a
/// `selected` placement) is outlined in the theme accent, held to the 3:1
/// non-text floor on every card ground ([`SidebarInk`]), at the shared
/// [`RING_SELECTED`](crate::chrome::RING_SELECTED) width. Its fill alone is
/// too close to the resting row to tell the current session apart.
fn sidebar_card_style(panel_bg: Rgb, scale: f32) -> CardStyle {
    CardStyle {
        background: chrome().surface_rgba(sidebar_card_bg(panel_bg)),
        border_color: [0.0; 4],
        focus_color: rgb_to_rgba(SidebarInk::on(panel_bg).ring),
        corner_radius: 0.0,
        border_width: 0.0,
        focus_width: (crate::chrome::RING_SELECTED * scale).round().max(1.0),
        focus_glow_width: 0.0,
    }
}

fn sidebar_card_frame(selected: bool, attention: bool) -> SidebarCardFrame {
    if selected {
        SidebarCardFrame::Selected
    } else if attention {
        SidebarCardFrame::Attention
    } else {
        SidebarCardFrame::Resting
    }
}

/// Rasterize the sidebar and composite it onto `view` at the window's left
/// inset via the reused card pipeline: a flat backdrop matching the terminal
/// theme's background (so the band reads as one surface with the panes), then
/// each fully-visible card as a square, borderless row with state carried by
/// its fill and status markers, then the optional `…` menu popup above them
/// all. Runs inline in `redraw` with the already-borrowed `gpu`, so the model
/// must be prebuilt (no `self` here).
///
/// The body is a straight-line sequence of self-contained overlay passes, each
/// factored into its own `draw_sidebar_*` helper so the draw order stays
/// legible; every helper stamps into the shared offscreen band texture and a
/// cache hit reuses that finished texture without touching any of them.
pub(in crate::app) fn draw_sidebar_band(
    gpu: &mut GpuState,
    surface_format: wgpu::TextureFormat,
    // Sidebar pixel size of the window being drawn into.
    sidebar_font_px: f32,
    padding: GridPadding,
    view: &wgpu::TextureView,
    surface_size: PixelSize,
    model: &SidebarDrawModel,
) {
    ensure_sidebar_pipelines(gpu, surface_format, padding, sidebar_font_px);
    let band_size = PixelSize {
        w: model.inset.max(1),
        h: model.height.max(1),
    };
    if !ensure_sidebar_band_texture(gpu, band_size, surface_format) {
        return;
    }

    let inputs = SidebarRasterInputs {
        surface_format,
        padding,
        theme: active_theme(&gpu.theme, &gpu.preview_theme),
        chrome: chrome(),
        font: SidebarFontCacheKey::from_font(gpu.sidebar_fonts.get(sidebar_font_px)),
        model,
    };
    if sidebar_cache_hit(
        gpu.chrome_textures.sidebar_raster_cache_key.as_ref(),
        inputs,
    ) {
        composite_sidebar_band_cache(gpu, view, surface_size, model);
        return;
    }
    // Before the draws below, which can grow the atlas: the stored generation
    // must be the one this frame started from.
    let next_cache_key = inputs.to_key();

    ensure_card_menu_scratch(gpu, model, surface_format);

    // Each pass stamps one overlay into the shared band texture, in draw order:
    // band text, seam hairline, toolbar `+`, cards (+ status rails), inter-row
    // rules, drag float/indicator, then the `…` menu popup above them all.
    draw_sidebar_band_runs(gpu, model, band_size, sidebar_font_px);
    draw_sidebar_divider(gpu, model, band_size, surface_format, sidebar_font_px);
    draw_sidebar_new_button(gpu, model, band_size, surface_format, sidebar_font_px);
    draw_sidebar_cards(gpu, model, band_size, surface_format, sidebar_font_px);
    draw_sidebar_rules(gpu, model, band_size, surface_format, sidebar_font_px);
    draw_sidebar_drag(gpu, model, band_size, surface_format, sidebar_font_px);
    draw_sidebar_menu(gpu, model, band_size, sidebar_font_px);

    gpu.chrome_textures.sidebar_raster_cache_key = Some(next_cache_key);
    composite_sidebar_band_cache(gpu, view, surface_size, model);
}

/// Lazily (re)build the reused band renderer + the two card pipelines for this
/// surface format. Each is rebuilt only when absent or when the format changed.
/// `sidebar_font_px` is the sidebar pixel size of the window being drawn
/// into. The shared renderer is rebound to that size's atlas set on every
/// call rather than having the size folded into the rebuild condition:
/// rebinding is idempotent, and a stale-key check is one more thing to forget
/// when a field is added. Without it, drawing a 1x window and then a 2x one
/// leaves the renderer on the first size's textures while `rasterize_runs`
/// syncs the second size's grid into them — the debug assertion in
/// `SharedGlyphAtlases::sync` in a debug build, silent cross-size corruption
/// in a release one.
fn ensure_sidebar_pipelines(
    gpu: &mut GpuState,
    surface_format: wgpu::TextureFormat,
    padding: GridPadding,
    sidebar_font_px: f32,
) {
    if gpu
        .chrome_textures
        .sidebar_renderer
        .as_ref()
        .is_none_or(|renderer| renderer.target_format() != surface_format)
    {
        let pipelines = gpu.pipelines.get(&gpu.device, surface_format);
        let sidebar_font_atlases = gpu.sidebar_font_atlases.get(
            &gpu.device,
            &gpu.queue,
            surface_format,
            gpu.sidebar_fonts.get(sidebar_font_px),
        );
        gpu.chrome_textures.sidebar_renderer = Renderer::with_pipelines(
            &gpu.device,
            &gpu.queue,
            &pipelines,
            &sidebar_font_atlases,
            gpu.sidebar_fonts.get_mut(sidebar_font_px),
            padding,
        )
        .ok();
        #[cfg(debug_assertions)]
        gpu.chrome_textures.record_rebuild();
    }

    // Follow this window's size, every call. See the note above.
    let atlases = gpu.sidebar_font_atlases.get(
        &gpu.device,
        &gpu.queue,
        surface_format,
        gpu.sidebar_fonts.get(sidebar_font_px),
    );
    if let Some(renderer) = gpu.chrome_textures.sidebar_renderer.as_mut() {
        renderer.rebind_glyph_atlases(&gpu.device, &atlases);
    }
    if gpu
        .chrome_textures
        .sidebar_card
        .as_ref()
        .is_none_or(|card| card.format != surface_format)
    {
        gpu.chrome_textures.sidebar_card = Some(OverviewChromeCardPipeline {
            format: surface_format,
            // Cards composite *into the band texture*, not onto the window,
            // so they never need to rewrite the window's alpha — this one
            // stays alpha-blending in both modes.
            glass: false,
            // Static sidebar cards now render as transparent text layers over a
            // seamless band; alpha blending preserves already-drawn chrome where
            // those layers have no fill.
            pipeline: CardPipeline::new(
                &gpu.device,
                surface_format,
                wgpu::BlendState::ALPHA_BLENDING,
            ),
        });
        #[cfg(debug_assertions)]
        gpu.chrome_textures.record_rebuild();
    }
    let band_glass = chrome().is_glass();
    if gpu
        .chrome_textures
        .sidebar_band_card
        .as_ref()
        .is_none_or(|card| card.format != surface_format || card.glass != band_glass)
    {
        gpu.chrome_textures.sidebar_band_card = Some(OverviewChromeCardPipeline {
            format: surface_format,
            glass: band_glass,
            // Opaque palette: the band backdrop is transparent outside its
            // text runs, and plain alpha blending leaves the pane pass's
            // clear color + background image untouched there, so the band
            // background is pixel-identical to the panes'.
            //
            // Glass palette: the band carries its own `backdrop_alpha` (see
            // `draw_sidebar_band_runs`) and has to *lower* the window alpha
            // the pane pass already wrote — blending can only drive alpha up
            // (`src + dst·(1-src)`), so the panel could never end up more
            // see-through than the panes it sits beside. `ALPHA_REPLACE`
            // writes the band's alpha instead of accumulating it. Safe here
            // because the band is a plain rectangle (`corner_radius = 0`), so
            // no coverage-faded corner can punch a hole in the window.
            pipeline: CardPipeline::new(
                &gpu.device,
                surface_format,
                if band_glass {
                    CardPipeline::ALPHA_REPLACE
                } else {
                    wgpu::BlendState::ALPHA_BLENDING
                },
            ),
        });
        #[cfg(debug_assertions)]
        gpu.chrome_textures.record_rebuild();
    }
}

/// Ensure the offscreen band texture matches `band_size`/`format` (dropping the
/// raster cache key on a realloc so the reused texture is repainted), then
/// report whether every pipeline + the band texture is present — the invariant
/// the rest of the draw path unwraps against.
#[must_use]
fn ensure_sidebar_band_texture(
    gpu: &mut GpuState,
    band_size: PixelSize,
    surface_format: wgpu::TextureFormat,
) -> bool {
    let sidebar_band_rebuilt = ensure_scratch(
        &mut gpu.chrome_textures.sidebar_band,
        &gpu.device,
        band_size,
        surface_format,
        "noa-sidebar-band",
    );
    if sidebar_band_rebuilt {
        #[cfg(debug_assertions)]
        gpu.chrome_textures.record_rebuild();
        gpu.chrome_textures.sidebar_raster_cache_key = None;
    }
    gpu.chrome_textures.sidebar_renderer.is_some()
        && gpu.chrome_textures.sidebar_card.is_some()
        && gpu.chrome_textures.sidebar_band_card.is_some()
        && gpu.chrome_textures.sidebar_band.is_some()
}

/// Ensure the per-card and `…` menu scratch textures exist for this frame's
/// model. Both are reused across cards/frames; sizing them here keeps the card
/// and menu passes free of allocation bookkeeping.
fn ensure_card_menu_scratch(
    gpu: &mut GpuState,
    model: &SidebarDrawModel,
    surface_format: wgpu::TextureFormat,
) {
    if !model.cards.is_empty()
        && ensure_scratch(
            &mut gpu.chrome_textures.sidebar_card_tex,
            &gpu.device,
            PixelSize {
                w: model.card_w,
                h: model.card_h,
            },
            surface_format,
            "noa-sidebar-card",
        )
    {
        #[cfg(debug_assertions)]
        gpu.chrome_textures.record_rebuild();
    }
    if let Some(menu) = &model.menu
        && ensure_scratch(
            &mut gpu.chrome_textures.sidebar_menu_tex,
            &gpu.device,
            PixelSize {
                w: menu.rect.w,
                h: menu.rect.h,
            },
            surface_format,
            "noa-sidebar-menu",
        )
    {
        #[cfg(debug_assertions)]
        gpu.chrome_textures.record_rebuild();
    }
}

/// Pass 1 — band text runs over a fully transparent base. The rest of the draw
/// path stamps every sidebar overlay into this same offscreen texture; a cache
/// hit reuses that finished texture instead.
fn draw_sidebar_band_runs(
    gpu: &mut GpuState,
    model: &SidebarDrawModel,
    band_size: PixelSize,
    sidebar_font_px: f32,
) {
    let theme = active_theme(&gpu.theme, &gpu.preview_theme);
    let base_bg = theme.default_bg;
    let (Some(renderer), Some((_, _, band_view))) = (
        gpu.chrome_textures.sidebar_renderer.as_mut(),
        gpu.chrome_textures.sidebar_band.as_ref(),
    ) else {
        return;
    };
    rasterize_runs(
        renderer,
        &gpu.device,
        &gpu.queue,
        gpu.sidebar_fonts.get_mut(sidebar_font_px),
        theme,
        band_view,
        band_size,
        model.grid,
        base_bg,
        // Opaque palette: a fully transparent backdrop, so the band shows the
        // pane pass's own pixels (clear color + background image) and the two
        // surfaces match exactly.
        //
        // Glass palette: the band is a pane of its own, tinted with the theme
        // background at `backdrop_alpha`. This is the only place that alpha
        // can enter the picture — the composite reads it from the sampled
        // texture (`card.wgsl`: `coverage * tex.a`) and ignores
        // `CardStyle::background` entirely — and it is paired with the
        // alpha-replacing blend selected in `ensure_sidebar_pipelines`, so
        // the sidebar ends up *more* see-through than the panes rather than
        // less.
        sidebar_band_backdrop_alpha(chrome()),
        &model.runs,
    );
}

/// The band's clear alpha: `0.0` under an opaque palette (show the panes'
/// own pixels), the palette's `backdrop_alpha` under a glass one (the band
/// becomes its own frosted pane). Not a multiplication — `0.0` scaled by any
/// alpha is still `0.0`, which is exactly how the glass backdrop went
/// missing before.
fn sidebar_band_backdrop_alpha(palette: crate::chrome::ChromePalette) -> f32 {
    if palette.is_glass() {
        palette.backdrop_alpha
    } else {
        0.0
    }
}

/// Pass 1b — hairline divider over the band's rightmost pixel(s): a solid
/// `chrome().divider` strip that gives the seam a crisp edge against the pane
/// background (the terminal keeps its own theme, so the two surfaces otherwise
/// meet as unrelated colors).
fn draw_sidebar_divider(
    gpu: &mut GpuState,
    model: &SidebarDrawModel,
    band_size: PixelSize,
    surface_format: wgpu::TextureFormat,
    sidebar_font_px: f32,
) {
    let hairline_w = (SEAM_HAIRLINE_WIDTH * model.scale).round().max(1.0) as u32;
    if SEAM_HAIRLINE_WIDTH <= 0.0 || model.inset <= hairline_w {
        return;
    }
    let divider_size = PixelSize {
        w: hairline_w,
        h: model.height,
    };
    if ensure_scratch(
        &mut gpu.chrome_textures.sidebar_divider_tex,
        &gpu.device,
        divider_size,
        surface_format,
        "noa-sidebar-divider",
    ) {
        #[cfg(debug_assertions)]
        gpu.chrome_textures.record_rebuild();
    }
    let theme = active_theme(&gpu.theme, &gpu.preview_theme);
    let (Some(renderer), Some((_, _, band_view)), Some(card), Some((_, _, divider_view))) = (
        gpu.chrome_textures.sidebar_renderer.as_mut(),
        gpu.chrome_textures.sidebar_band.as_ref(),
        gpu.chrome_textures.sidebar_card.as_ref(),
        gpu.chrome_textures.sidebar_divider_tex.as_ref(),
    ) else {
        return;
    };
    rasterize_runs(
        renderer,
        &gpu.device,
        &gpu.queue,
        gpu.sidebar_fonts.get_mut(sidebar_font_px),
        theme,
        divider_view,
        divider_size,
        GridSize { cols: 1, rows: 1 },
        chrome().divider,
        1.0,
        &[],
    );
    let divider_style = CardStyle {
        background: rgb_to_rgba(chrome().divider),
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
        band_view,
        band_size,
        &divider_style,
        &[CardTexturePlacement {
            texture_view: divider_view,
            x: model.inset - hairline_w,
            y: 0,
            w: hairline_w,
            h: model.height,
            selected: false,
        }],
    );
}

/// Pass 1c — toolbar `+` button: a borderless geometric `+` glyph — two centered
/// bars, drawn as solid rounded rects (pixel-placed rather than a font glyph,
/// which the coarse sidebar cell grid can't center in a tile this small). No
/// persistent frame; hover just lays a subtle borderless fill behind the `+`
/// and brightens the bars.
fn draw_sidebar_new_button(
    gpu: &mut GpuState,
    model: &SidebarDrawModel,
    band_size: PixelSize,
    surface_format: wgpu::TextureFormat,
    sidebar_font_px: f32,
) {
    if model.new_button.w == 0 || model.new_button.h == 0 {
        return;
    }
    let btn = model.new_button;
    let btn_size = PixelSize {
        w: btn.w.max(1),
        h: btn.h.max(1),
    };
    if ensure_scratch(
        &mut gpu.chrome_textures.sidebar_button_tex,
        &gpu.device,
        btn_size,
        surface_format,
        "noa-sidebar-button",
    ) {
        #[cfg(debug_assertions)]
        gpu.chrome_textures.record_rebuild();
    }
    let glyph = if model.new_button_hover {
        chrome().fg
    } else {
        chrome().dim_fg
    };
    let theme = active_theme(&gpu.theme, &gpu.preview_theme);
    let (Some(renderer), Some((_, _, band_view)), Some(card), Some((_, _, button_view))) = (
        gpu.chrome_textures.sidebar_renderer.as_mut(),
        gpu.chrome_textures.sidebar_band.as_ref(),
        gpu.chrome_textures.sidebar_card.as_ref(),
        gpu.chrome_textures.sidebar_button_tex.as_ref(),
    ) else {
        return;
    };
    let pipeline = &card.pipeline;

    // Hover only: a borderless rounded fill behind the `+` (no frame at rest).
    // Rendered into the reused button scratch, composited over the band.
    if model.new_button_hover {
        rasterize_runs(
            renderer,
            &gpu.device,
            &gpu.queue,
            gpu.sidebar_fonts.get_mut(sidebar_font_px),
            theme,
            button_view,
            btn_size,
            GridSize { cols: 1, rows: 1 },
            chrome().card,
            chrome_raster_alpha(model.background_opacity, chrome().surface_alpha),
            &[],
        );
        let palette = chrome();
        let button_style = CardStyle {
            background: palette.surface_rgba(palette.card),
            border_color: [0.0; 4],
            focus_color: [0.0; 4],
            corner_radius: TOOLBAR_BUTTON_RADIUS * model.scale,
            border_width: 0.0,
            focus_width: 0.0,
            focus_glow_width: 0.0,
        };
        pipeline.overlay_texture_cards(
            &gpu.device,
            &gpu.queue,
            band_view,
            band_size,
            &button_style,
            &[CardTexturePlacement {
                texture_view: button_view,
                x: btn.x,
                y: btn.y,
                w: btn.w,
                h: btn.h,
                selected: false,
            }],
        );
    }

    // The `+` glyph: refill the same scratch with the glyph color (the hover
    // fill composite above, if any, already submitted, so the reuse is safe)
    // and composite two thin rounded bars centered on the tile.
    let arm = (TOOLBAR_PLUS_ARM * model.scale).round().max(1.0) as u32;
    let thick = (TOOLBAR_PLUS_THICKNESS * model.scale).round().max(1.0) as u32;
    let cx = btn.x + btn.w / 2;
    let cy = btn.y + btn.h / 2;
    let hbar = SidebarRect::new(
        cx.saturating_sub(arm / 2),
        cy.saturating_sub(thick / 2),
        arm,
        thick,
    );
    let vbar = SidebarRect::new(
        cx.saturating_sub(thick / 2),
        cy.saturating_sub(arm / 2),
        thick,
        arm,
    );
    rasterize_runs(
        renderer,
        &gpu.device,
        &gpu.queue,
        gpu.sidebar_fonts.get_mut(sidebar_font_px),
        theme,
        button_view,
        btn_size,
        GridSize { cols: 1, rows: 1 },
        glyph,
        model.background_opacity,
        &[],
    );
    let bar_style = CardStyle {
        background: rgb_to_rgba(glyph),
        border_color: [0.0; 4],
        focus_color: [0.0; 4],
        corner_radius: (thick as f32 / 2.0).min(2.0 * model.scale),
        border_width: 0.0,
        focus_width: 0.0,
        focus_glow_width: 0.0,
    };
    pipeline.overlay_texture_cards(
        &gpu.device,
        &gpu.queue,
        band_view,
        band_size,
        &bar_style,
        &[
            CardTexturePlacement {
                texture_view: button_view,
                x: hbar.x,
                y: hbar.y,
                w: hbar.w,
                h: hbar.h,
                selected: false,
            },
            CardTexturePlacement {
                texture_view: button_view,
                x: vbar.x,
                y: vbar.y,
                w: vbar.w,
                h: vbar.h,
                selected: false,
            },
        ],
    );
}

/// Pass 2 — each fully-visible card as text-only content over the seamless
/// band, plus the categorical per-card status rail along
/// its left edge. Static card texture clears are transparent, so rows do not
/// create a separate rectangular surface; a bounded one-shot cue temporarily
/// makes its selected background opaque before this composite.
fn draw_sidebar_cards(
    gpu: &mut GpuState,
    model: &SidebarDrawModel,
    band_size: PixelSize,
    surface_format: wgpu::TextureFormat,
    sidebar_font_px: f32,
) {
    // The dragged card is removed from `model.cards`. Ensure its progress
    // scratch before the static-card early return so a one-card sidebar can
    // start reporting progress while that sole card is being dragged.
    let progress_h = (SIDEBAR_PROGRESS_HEIGHT * model.scale).round().max(1.0) as u32;
    let any_progress = sidebar_model_has_progress(model);
    if any_progress
        && ensure_scratch(
            &mut gpu.chrome_textures.sidebar_progress_tex,
            &gpu.device,
            PixelSize {
                w: model.card_w.max(1),
                h: progress_h,
            },
            surface_format,
            "noa-sidebar-progress",
        )
    {
        #[cfg(debug_assertions)]
        gpu.chrome_textures.record_rebuild();
    }

    if model.cards.is_empty() {
        return;
    }
    let panel_bg = active_theme(&gpu.theme, &gpu.preview_theme).default_bg;
    let card_style = sidebar_card_style(panel_bg, model.scale);

    // Every fully-visible card has the same height (`card_h`), so its status
    // rail uses one reusable solid-color scratch. Geometry varies by category.
    let rail_w = (2.0 * model.scale).round().max(1.0) as u32;
    let any_status_rail = model.cards.iter().any(|card| card.status_rail.is_some());
    if any_status_rail
        && model.card_h > 0
        && ensure_scratch(
            &mut gpu.chrome_textures.sidebar_accent_tex,
            &gpu.device,
            PixelSize {
                w: rail_w,
                h: model.card_h,
            },
            surface_format,
            "noa-sidebar-accent",
        )
    {
        #[cfg(debug_assertions)]
        gpu.chrome_textures.record_rebuild();
    }

    let theme = active_theme(&gpu.theme, &gpu.preview_theme);
    let (Some(renderer), Some((_, _, band_view)), Some(card_pipe), Some((_, _, card_view))) = (
        gpu.chrome_textures.sidebar_renderer.as_mut(),
        gpu.chrome_textures.sidebar_band.as_ref(),
        gpu.chrome_textures.sidebar_card.as_ref(),
        gpu.chrome_textures.sidebar_card_tex.as_ref(),
    ) else {
        return;
    };
    let pipeline = &card_pipe.pipeline;
    let accent_view = gpu
        .chrome_textures
        .sidebar_accent_tex
        .as_ref()
        .map(|t| &t.2);
    let progress_view = gpu
        .chrome_textures
        .sidebar_progress_tex
        .as_ref()
        .map(|t| &t.2);
    let card_size = PixelSize {
        w: model.card_w,
        h: model.card_h,
    };

    for card_draw in &model.cards {
        rasterize_runs(
            renderer,
            &gpu.device,
            &gpu.queue,
            gpu.sidebar_fonts.get_mut(sidebar_font_px),
            theme,
            card_view,
            card_size,
            card_draw.grid,
            card_draw.bg,
            sidebar_card_fill_opacity(card_draw.filled),
            &card_draw.runs,
        );
        // Only the current card is outlined. Attention keeps the flat row
        // treatment; its bold red word, indicator and solid rail carry the
        // urgency without a second outline competing with the current one.
        let selected = sidebar_card_frame(card_draw.selected, card_draw.attention)
            == SidebarCardFrame::Selected;
        pipeline.overlay_texture_cards_clipped(
            &gpu.device,
            &gpu.queue,
            band_view,
            band_size,
            &card_style,
            &[CardTexturePlacement {
                texture_view: card_view,
                x: card_draw.rect.x,
                y: card_draw.rect.y,
                w: card_draw.rect.w,
                h: card_draw.rect.h,
                selected,
            }],
            card_draw.src_uv,
            1.0,
        );

        // Shape and color both encode status, so the rail remains readable
        // without motion and is less dependent on color perception alone.
        if let Some(status_rail) = card_draw.status_rail {
            let rail_h = card_draw.rect.h;
            if rail_h > 0
                && let Some(accent_view) = accent_view
            {
                rasterize_runs(
                    renderer,
                    &gpu.device,
                    &gpu.queue,
                    gpu.sidebar_fonts.get_mut(sidebar_font_px),
                    theme,
                    accent_view,
                    PixelSize {
                        w: rail_w,
                        h: rail_h,
                    },
                    GridSize { cols: 1, rows: 1 },
                    status_rail.color,
                    1.0,
                    &[],
                );
                let accent_style = CardStyle {
                    background: rgb_to_rgba(status_rail.color),
                    border_color: [0.0; 4],
                    focus_color: [0.0; 4],
                    corner_radius: 0.0,
                    border_width: 0.0,
                    focus_width: 0.0,
                    focus_glow_width: 0.0,
                };
                let placements: Vec<_> =
                    status_rail_rects(card_draw.rect, status_rail.kind, rail_w)
                        .into_iter()
                        .map(|rect| CardTexturePlacement {
                            texture_view: accent_view,
                            x: rect.x,
                            y: rect.y,
                            w: rect.w,
                            h: rect.h,
                            selected: false,
                        })
                        .collect();
                pipeline.overlay_texture_cards(
                    &gpu.device,
                    &gpu.queue,
                    band_view,
                    band_size,
                    &accent_style,
                    &placements,
                );
            }
        }

        if let Some(progress) = card_draw.progress_bar
            && let Some(progress_view) = progress_view
        {
            draw_sidebar_progress(
                renderer,
                &gpu.device,
                &gpu.queue,
                gpu.sidebar_fonts.get_mut(sidebar_font_px),
                theme,
                pipeline,
                band_view,
                band_size,
                progress_view,
                model.card_w,
                model.scale,
                panel_bg,
                card_draw.rect,
                progress,
            );
        }
    }
}

/// Pass 2a — thin horizontal rules only at boundaries between adjacent flat rows.
/// This keeps the one-piece surface while making the cell breaks legible.
fn draw_sidebar_rules(
    gpu: &mut GpuState,
    model: &SidebarDrawModel,
    band_size: PixelSize,
    surface_format: wgpu::TextureFormat,
    sidebar_font_px: f32,
) {
    if model.cards.len() <= 1 {
        return;
    }
    let rule_h = (SIDEBAR_CARD_RULE_HEIGHT * model.scale).round().max(1.0) as u32;
    if ensure_scratch(
        &mut gpu.chrome_textures.sidebar_rule_tex,
        &gpu.device,
        PixelSize {
            w: model.card_w.max(1),
            h: rule_h,
        },
        surface_format,
        "noa-sidebar-card-rule",
    ) {
        #[cfg(debug_assertions)]
        gpu.chrome_textures.record_rebuild();
    }
    let panel_bg = active_theme(&gpu.theme, &gpu.preview_theme).default_bg;
    let rule_color = mix_rgb(
        sidebar_card_bg(panel_bg),
        chrome().border,
        SIDEBAR_CARD_RULE_BORDER_MIX,
    );
    let theme = active_theme(&gpu.theme, &gpu.preview_theme);
    let (Some(renderer), Some((_, _, band_view)), Some(card), Some((_, _, rule_view))) = (
        gpu.chrome_textures.sidebar_renderer.as_mut(),
        gpu.chrome_textures.sidebar_band.as_ref(),
        gpu.chrome_textures.sidebar_card.as_ref(),
        gpu.chrome_textures.sidebar_rule_tex.as_ref(),
    ) else {
        return;
    };
    rasterize_runs(
        renderer,
        &gpu.device,
        &gpu.queue,
        gpu.sidebar_fonts.get_mut(sidebar_font_px),
        theme,
        rule_view,
        PixelSize {
            w: model.card_w.max(1),
            h: rule_h,
        },
        GridSize { cols: 1, rows: 1 },
        rule_color,
        1.0,
        &[],
    );
    let rule_style = CardStyle {
        background: rgb_to_rgba(rule_color),
        border_color: [0.0; 4],
        focus_color: [0.0; 4],
        corner_radius: 0.0,
        border_width: 0.0,
        focus_width: 0.0,
        focus_glow_width: 0.0,
    };
    let rule_placements: Vec<_> = model
        .cards
        .windows(2)
        .filter_map(|pair| {
            let upper = &pair[0];
            let lower = &pair[1];
            if upper.rect.bottom() == lower.rect.y && upper.rect.w > 0 && upper.rect.h >= rule_h {
                Some(CardTexturePlacement {
                    texture_view: rule_view,
                    x: upper.rect.x,
                    y: lower.rect.y.saturating_sub(rule_h),
                    w: upper.rect.w,
                    h: rule_h,
                    selected: false,
                })
            } else {
                None
            }
        })
        .collect();
    if !rule_placements.is_empty() {
        card.pipeline.overlay_texture_cards(
            &gpu.device,
            &gpu.queue,
            band_view,
            band_size,
            &rule_style,
            &rule_placements,
        );
    }
}

/// Pass 2b — drag-reorder feedback: the accent drop-indicator line at the insertion
/// gap, then the floating dragged card composited above every static card.
fn draw_sidebar_drag(
    gpu: &mut GpuState,
    model: &SidebarDrawModel,
    band_size: PixelSize,
    surface_format: wgpu::TextureFormat,
    sidebar_font_px: f32,
) {
    if let Some(line) = &model.drop_indicator {
        if ensure_scratch(
            &mut gpu.chrome_textures.sidebar_drop_tex,
            &gpu.device,
            PixelSize {
                w: line.w.max(1),
                h: line.h.max(1),
            },
            surface_format,
            "noa-sidebar-drop",
        ) {
            #[cfg(debug_assertions)]
            gpu.chrome_textures.record_rebuild();
        }
        let theme = active_theme(&gpu.theme, &gpu.preview_theme);
        if let (Some(renderer), Some((_, _, band_view)), Some(card), Some((_, _, drop_view))) = (
            gpu.chrome_textures.sidebar_renderer.as_mut(),
            gpu.chrome_textures.sidebar_band.as_ref(),
            gpu.chrome_textures.sidebar_card.as_ref(),
            gpu.chrome_textures.sidebar_drop_tex.as_ref(),
        ) {
            rasterize_runs(
                renderer,
                &gpu.device,
                &gpu.queue,
                gpu.sidebar_fonts.get_mut(sidebar_font_px),
                theme,
                drop_view,
                PixelSize {
                    w: line.w.max(1),
                    h: line.h.max(1),
                },
                GridSize { cols: 1, rows: 1 },
                chrome().accent,
                1.0,
                &[],
            );
            let drop_style = CardStyle {
                background: rgb_to_rgba(chrome().accent),
                border_color: [0.0; 4],
                focus_color: [0.0; 4],
                corner_radius: (line.h as f32 / 2.0).min(3.0 * model.scale),
                border_width: 0.0,
                focus_width: 0.0,
                focus_glow_width: 0.0,
            };
            card.pipeline.overlay_texture_cards(
                &gpu.device,
                &gpu.queue,
                band_view,
                band_size,
                &drop_style,
                &[CardTexturePlacement {
                    texture_view: drop_view,
                    x: line.x,
                    y: line.y,
                    w: line.w,
                    h: line.h,
                    selected: false,
                }],
            );
        }
    }

    let Some(drag) = &model.dragging else {
        return;
    };
    let panel_bg = active_theme(&gpu.theme, &gpu.preview_theme).default_bg;
    let card_style = sidebar_card_style(panel_bg, model.scale);
    let theme = active_theme(&gpu.theme, &gpu.preview_theme);
    let progress_view = gpu
        .chrome_textures
        .sidebar_progress_tex
        .as_ref()
        .map(|texture| &texture.2);
    let (Some(renderer), Some((_, _, band_view)), Some(card), Some((_, _, card_view))) = (
        gpu.chrome_textures.sidebar_renderer.as_mut(),
        gpu.chrome_textures.sidebar_band.as_ref(),
        gpu.chrome_textures.sidebar_card.as_ref(),
        gpu.chrome_textures.sidebar_card_tex.as_ref(),
    ) else {
        return;
    };
    rasterize_runs(
        renderer,
        &gpu.device,
        &gpu.queue,
        gpu.sidebar_fonts.get_mut(sidebar_font_px),
        theme,
        card_view,
        PixelSize {
            w: model.card_w,
            h: model.card_h,
        },
        drag.grid,
        drag.bg,
        // The floating drag ghost is a card, so it frosts like one.
        chrome_raster_alpha(model.background_opacity, chrome().surface_alpha),
        &drag.runs,
    );
    card.pipeline.overlay_texture_cards(
        &gpu.device,
        &gpu.queue,
        band_view,
        band_size,
        &card_style,
        &[CardTexturePlacement {
            texture_view: card_view,
            x: drag.rect.x,
            y: drag.rect.y,
            w: drag.rect.w,
            h: drag.rect.h,
            selected: true,
        }],
    );
    if let Some(progress) = drag.progress_bar
        && let Some(progress_view) = progress_view
    {
        draw_sidebar_progress(
            renderer,
            &gpu.device,
            &gpu.queue,
            gpu.sidebar_fonts.get_mut(sidebar_font_px),
            theme,
            &card.pipeline,
            band_view,
            band_size,
            progress_view,
            model.card_w,
            model.scale,
            panel_bg,
            drag.rect,
            progress,
        );
    }
}

/// Pass 3 — the `…` menu popup, composited above the cards.
fn draw_sidebar_menu(
    gpu: &mut GpuState,
    model: &SidebarDrawModel,
    band_size: PixelSize,
    sidebar_font_px: f32,
) {
    let Some(menu) = &model.menu else {
        return;
    };
    let theme = active_theme(&gpu.theme, &gpu.preview_theme);
    let (Some(renderer), Some((_, _, band_view)), Some(card), Some((_, _, menu_view))) = (
        gpu.chrome_textures.sidebar_renderer.as_mut(),
        gpu.chrome_textures.sidebar_band.as_ref(),
        gpu.chrome_textures.sidebar_card.as_ref(),
        gpu.chrome_textures.sidebar_menu_tex.as_ref(),
    ) else {
        return;
    };
    rasterize_runs(
        renderer,
        &gpu.device,
        &gpu.queue,
        gpu.sidebar_fonts.get_mut(sidebar_font_px),
        theme,
        menu_view,
        PixelSize {
            w: menu.rect.w,
            h: menu.rect.h,
        },
        menu.grid,
        chrome().pill,
        // The one chrome surface that used to rasterize fully opaque: with a
        // glass palette installed, a solid menu popup was the only opaque
        // plane left on the sidebar.
        chrome_raster_alpha(1.0, chrome().pill_alpha),
        &menu.runs,
    );
    let palette = chrome();
    let menu_style = CardStyle {
        background: palette.pill_rgba(palette.pill),
        border_color: rgb_to_rgba(palette.border),
        focus_color: [0.0; 4],
        corner_radius: crate::chrome::RADIUS_SM * model.scale,
        border_width: 1.0 * model.scale,
        focus_width: 0.0,
        focus_glow_width: 0.0,
    };
    card.pipeline.overlay_texture_cards(
        &gpu.device,
        &gpu.queue,
        band_view,
        band_size,
        &menu_style,
        &[CardTexturePlacement {
            texture_view: menu_view,
            x: menu.rect.x,
            y: menu.rect.y,
            w: menu.rect.w,
            h: menu.rect.h,
            selected: false,
        }],
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use noa_core::Rgb;

    fn cache_model() -> SidebarDrawModel {
        SidebarDrawModel {
            inset: 240,
            height: 600,
            scale: 2.0,
            card_h: 120,
            card_w: 216,
            grid: GridSize { cols: 24, rows: 40 },
            runs: vec![SidebarTextRun::new(
                1,
                1,
                "sidebar".to_string(),
                Rgb::new(1, 2, 3),
            )],
            new_button: SidebarRect::new(200, 4, 28, 22),
            new_button_hover: false,
            cards: vec![SidebarCardDraw {
                rect: SidebarRect::new(8, 40, 216, 120),
                grid: GridSize { cols: 24, rows: 8 },
                bg: Rgb::new(10, 11, 12),
                filled: false,
                selected: true,
                attention: false,
                status_rail: None,
                progress_bar: None,
                runs: vec![SidebarTextRun::new(
                    1,
                    1,
                    "card".to_string(),
                    Rgb::new(4, 5, 6),
                )],
                src_uv: [0.0, 0.0, 1.0, 1.0],
            }],
            menu: None,
            dragging: None,
            drop_indicator: None,
            background_opacity: 0.85,
        }
    }

    fn cache_key(model: SidebarDrawModel) -> SidebarRasterCacheKey {
        SidebarRasterCacheKey {
            surface_format: wgpu::TextureFormat::Bgra8Unorm,
            padding: GridPadding::ZERO,
            theme: Theme::new(),
            chrome: crate::chrome::CHROME_DARK,
            font: SidebarFontCacheKey {
                atlas_identity: 1,
                mask_atlas_generation: 2,
                color_atlas_generation: 3,
                atlas_eviction_generation: 4,
            },
            model,
        }
    }

    /// The chrome palette `select_palette` installs for `theme`, built
    /// without touching the process-wide active palette.
    fn chrome_for(theme: &noa_render::Theme) -> crate::chrome::ChromePalette {
        let base = if theme.is_light() {
            crate::chrome::CHROME_LIGHT
        } else {
            crate::chrome::CHROME_DARK
        };
        crate::chrome::ChromePalette {
            accent: noa_render::accent_on(
                theme.ui_accent(),
                &[base.bg, base.card, base.card_selected, base.band, base.pill],
            ),
            ..base
        }
    }

    // SB-9: every sidebar ink — chrome text, status hues, agent brands and
    // project-icon tints — reads at 4.5:1 on every ground a card shows, and
    // the current card's outline clears the 3:1 non-text floor, in every
    // bundled theme, light and dark.
    #[test]
    fn every_bundled_theme_sidebar_ink_clears_the_contrast_floor() {
        for (name, _) in noa_theme::THEMES {
            let theme = crate::theme::resolve_theme(Some(name));
            let chrome = chrome_for(&theme);
            let ink = SidebarInk::derive(theme.default_bg, chrome);
            let grounds = sidebar_card_grounds(theme.default_bg, chrome);
            let text = [
                ("fg", ink.fg),
                ("dim", ink.dim),
                ("accent", ink.accent),
                ("blue", ink.blue),
                ("green", ink.green),
                ("yellow", ink.yellow),
                ("red", ink.red),
                ("claude", ink.claude),
                ("codex", ink.codex),
                ("agy", ink.agy),
                ("rust", ink.rust),
                ("node", ink.node),
                ("terraform", ink.terraform),
                ("go", ink.go),
                ("python", ink.python),
                ("git", ink.git),
            ];
            let worst = |color: Rgb| {
                grounds
                    .iter()
                    .map(|&ground| noa_render::contrast_ratio(color, ground))
                    .fold(f32::INFINITY, f32::min)
            };
            // Where no colour reaches the floor on every ground (a saturated
            // mid-tone background), the ink must be the best there is.
            let best = worst(Rgb::new(0, 0, 0)).max(worst(Rgb::new(0xff, 0xff, 0xff)));
            for (role, color) in text {
                let ratio = worst(color);
                assert!(
                    ratio >= 4.5 || ratio >= best - 0.01,
                    "{name}: {role} {ratio:.2} (best {best:.2})"
                );
            }
            let ratio = worst(ink.ring);
            assert!(ratio >= 3.0, "{name}: selection ring {ratio:.2}");
        }
    }

    // SB-1: the current card is outlined, nothing else is.
    #[test]
    fn the_current_card_carries_a_visible_outline() {
        let style = sidebar_card_style(Rgb::new(0x1e, 0x1e, 0x1e), 2.0);
        assert!(style.focus_width >= 1.0, "{}", style.focus_width);
        assert_eq!(style.focus_color[3], 1.0);
        assert_eq!(style.border_width, 0.0);
        assert_eq!(style.focus_glow_width, 0.0);
    }

    #[test]
    fn attention_frame_does_not_override_selected_sidebar_card() {
        assert_eq!(sidebar_card_frame(false, false), SidebarCardFrame::Resting);
        assert_eq!(sidebar_card_frame(false, true), SidebarCardFrame::Attention);
        assert_eq!(sidebar_card_frame(true, false), SidebarCardFrame::Selected);
        assert_eq!(sidebar_card_frame(true, true), SidebarCardFrame::Selected);
    }

    #[test]
    fn one_shot_card_fill_is_opaque_while_static_cards_remain_text_only() {
        assert_eq!(
            sidebar_card_fill_opacity(false),
            SIDEBAR_CARD_STATIC_FILL_OPACITY
        );
        assert_eq!(
            sidebar_card_fill_opacity(true),
            SIDEBAR_CARD_FILLED_OPACITY
        );
        assert_eq!(sidebar_card_fill_opacity(false), 0.0);
        assert_eq!(sidebar_card_fill_opacity(true), 1.0);
    }

    // The composite takes a surface's alpha from the texture it sampled
    // (`card.wgsl`: `coverage * tex.a`), never from `CardStyle::background` —
    // so the palette alpha has to be folded into the raster clear. Opaque
    // palettes must leave every raster exactly as it was.
    #[test]
    fn chrome_raster_alpha_is_a_no_op_under_an_opaque_palette() {
        for base in [0.0, 0.5, 0.85, 1.0] {
            assert_eq!(chrome_raster_alpha(base, 1.0), base);
        }
        let opaque = crate::chrome::CHROME_DARK;
        assert_eq!(chrome_raster_alpha(1.0, opaque.pill_alpha), 1.0);
        assert_eq!(chrome_raster_alpha(0.85, opaque.surface_alpha), 0.85);
    }

    #[test]
    fn chrome_raster_alpha_frosts_under_a_glass_palette() {
        let glass =
            crate::chrome::glassify(crate::chrome::CHROME_DARK, noa_config::GlassLevel::One);
        // The menu popup: opaque raster, frosted by the pill alpha.
        assert_eq!(chrome_raster_alpha(1.0, glass.pill_alpha), glass.pill_alpha);
        assert!(chrome_raster_alpha(1.0, glass.pill_alpha) < 1.0);
        // A window-opacity-scaled surface frosts on top of that scaling, and
        // the product can never leave the unit range.
        let scaled = chrome_raster_alpha(0.5, glass.surface_alpha);
        assert!(scaled < 0.5 && scaled > 0.0);
        assert_eq!(
            chrome_raster_alpha(2.0, glass.surface_alpha),
            1.0_f32.min(2.0 * glass.surface_alpha)
        );
        assert!(chrome_raster_alpha(10.0, glass.pill_alpha) <= 1.0);
    }

    // The band is the sidebar's own pane: transparent under an opaque
    // palette (so it shows the panes' pixels — clear color and background
    // image — and matches them exactly), its own frosted plane under a glass
    // one. A multiply can't express this: the opaque case is `0.0`, and
    // `0.0 * backdrop_alpha` is still `0.0` — which is how the glass backdrop
    // reached nothing at all before.
    #[test]
    fn sidebar_band_stays_pane_transparent_under_an_opaque_palette() {
        for opaque in [crate::chrome::CHROME_DARK, crate::chrome::CHROME_LIGHT] {
            assert_eq!(sidebar_band_backdrop_alpha(opaque), 0.0);
        }
    }

    #[test]
    fn sidebar_band_carries_the_backdrop_alpha_under_a_glass_palette() {
        for base in [crate::chrome::CHROME_DARK, crate::chrome::CHROME_LIGHT] {
            let glass = crate::chrome::glassify(base, noa_config::GlassLevel::One);
            let alpha = sidebar_band_backdrop_alpha(glass);
            assert_eq!(alpha, glass.backdrop_alpha);
            // Strictly between "invisible" and "opaque" — the band has to be
            // a real, tinted pane for the alpha-replacing composite to be
            // worth anything.
            assert!(alpha > 0.0 && alpha < 1.0, "alpha={alpha}");
        }
    }

    #[test]
    fn status_rail_geometry_distinguishes_activity_bell_and_attention() {
        let card = SidebarRect::new(8, 20, 216, 100);
        assert_eq!(
            status_rail_rects(card, StatusRailKind::Activity, 2),
            vec![
                SidebarRect::new(8, 20, 2, 32),
                SidebarRect::new(8, 54, 2, 32),
                SidebarRect::new(8, 88, 2, 32),
            ]
        );
        assert_eq!(
            status_rail_rects(card, StatusRailKind::UnreadBell, 2),
            vec![SidebarRect::new(8, 53, 2, 33)]
        );
        assert_eq!(
            status_rail_rects(card, StatusRailKind::Attention, 2),
            vec![SidebarRect::new(8, 20, 2, 100)]
        );
    }

    #[test]
    fn status_rail_geometry_handles_zero_and_tiny_cards() {
        assert!(
            status_rail_rects(SidebarRect::new(0, 0, 0, 10), StatusRailKind::Attention, 2)
                .is_empty()
        );
        assert_eq!(
            status_rail_rects(SidebarRect::new(0, 0, 5, 3), StatusRailKind::Activity, 2),
            vec![SidebarRect::new(0, 0, 2, 3)]
        );
    }

    #[test]
    fn progress_geometry_is_proportional_or_static_segmented() {
        let track = SidebarRect::new(5, 97, 70, 3);
        assert_eq!(
            progress_fill_rects(track, ProgressBarKind::Determinate(42)),
            vec![SidebarRect::new(5, 97, 29, 3)]
        );
        assert!(progress_fill_rects(track, ProgressBarKind::Determinate(0)).is_empty());
        assert_eq!(
            progress_fill_rects(track, ProgressBarKind::Indeterminate),
            vec![
                SidebarRect::new(5, 97, 10, 3),
                SidebarRect::new(35, 97, 10, 3),
                SidebarRect::new(65, 97, 10, 3),
            ]
        );
    }

    #[test]
    fn progress_track_stays_inside_a_short_clipped_card() {
        let card = SidebarRect::new(8, 40, 216, 1);
        assert_eq!(
            progress_track_rect(card, 1.0),
            SidebarRect::new(13, 40, 206, 1)
        );
    }

    #[test]
    fn dragged_progress_card_requires_progress_scratch() {
        let mut model = cache_model();
        let mut drag = model.cards.remove(0);
        drag.progress_bar = Some(ProgressBar {
            kind: ProgressBarKind::Determinate(50),
            color: Rgb::new(1, 2, 3),
        });
        model.dragging = Some(drag);

        assert!(sidebar_model_has_progress(&model));
    }

    #[test]
    fn identical_sidebar_raster_key_hits() {
        let key = cache_key(cache_model());
        let next = key.clone();

        assert!(sidebar_cache_hit(Some(&key), next.inputs()));
        assert!(!sidebar_cache_hit(None, next.inputs()));
    }

    #[test]
    fn sidebar_raster_key_misses_when_model_changes() {
        let model = cache_model();
        let previous = cache_key(model.clone());
        let mut changed_hover = model.clone();
        changed_hover.new_button_hover = true;
        let mut changed_flash = model.clone();
        changed_flash.cards[0].filled = true;
        let mut changed_text = model;
        changed_text.runs[0].text.push_str(" changed");

        assert!(!sidebar_cache_hit(
            Some(&previous),
            cache_key(changed_hover).inputs()
        ));
        assert!(!sidebar_cache_hit(
            Some(&previous),
            cache_key(changed_flash).inputs()
        ));
        assert!(!sidebar_cache_hit(
            Some(&previous),
            cache_key(changed_text).inputs()
        ));
    }

    #[test]
    fn sidebar_raster_key_misses_when_external_inputs_change() {
        let previous = cache_key(cache_model());
        let mut changed_theme = previous.clone();
        changed_theme.theme.default_bg = Rgb::new(9, 8, 7);
        let mut changed_font = previous.clone();
        changed_font.font.mask_atlas_generation += 1;

        assert!(!sidebar_cache_hit(Some(&previous), changed_theme.inputs()));
        assert!(!sidebar_cache_hit(Some(&previous), changed_font.inputs()));
    }
}
