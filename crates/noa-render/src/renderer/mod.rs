//! [`Renderer`] — owns GPU draw state, references the shared font atlas, and the
//! instance buffers; rebuilds them from a [`crate::FrameSnapshot`] and draws.

use std::borrow::Cow;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use noa_core::{CellAttrs, CellSize, Color, GridPadding, PaddingBalance, PixelSize};
use noa_font::{FontGrid, Metrics, ShapedGlyph};
use noa_grid::{Cell, CursorStyle, PLACEHOLDER, Row, SearchState, Selection, TerminalColors};
use unicode_width::UnicodeWidthChar;

use crate::background_image::{BackgroundImage, BackgroundImageLayer};
use crate::draw_plan::{
    DrawOp, OverlayGroup, PaneId, PaneRect, SplitZoomFx, build_draw_plan_at_scale,
    zoom_fx_pane_alpha, zoom_fx_uniform_layout,
};
use crate::image_layer::{ImageDraw, ImageLayer};
use crate::instance::{
    BlendMode, CellInstance, PaneUniformParams, Uniforms, populate_pane_uniform,
};
use crate::pipeline::CellPipeline;
use crate::segment::{RunPool, SegmentCell, ShapeRun, segment_row, segment_row_into};
use crate::snapshot::{
    CommandPaletteSnapshot, ConfirmDialogSnapshot, FrameSnapshot, HoverLink,
    ImagePlacementSnapshot, PaletteRow, SnapshotImage, ZoomBadge,
};
use crate::theme::{OverlayStyle, Theme, rgba};

mod instance_update;
use instance_update::InstanceChanges;

const DEFAULT_PANE_ID: PaneId = PaneId::new(0);
/// Pre-first-rebuild fallbacks only: both colors are re-derived from the
/// active theme every [`Renderer::rebuild_panes`] (divider = the overlay
/// border tone, focus = the theme's shared [`crate::theme::Theme::ui_accent`]).
const DIVIDER_RGBA: [u8; 4] = [82, 82, 82, 255];
const FOCUS_INDICATOR_RGBA: [u8; 4] = [0x14, 0xa2, 0xff, FOCUS_INDICATOR_ALPHA];
/// The focused-pane outline's opacity (~90%), kept independent of the accent
/// color so the theme-derived recompute preserves it.
const FOCUS_INDICATOR_ALPHA: u8 = 230;
const MAX_ATLAS_EVICTION_REBUILD_PASSES: usize = 4;
static RENDERER_CONSTRUCTION_COUNT: AtomicU64 = AtomicU64::new(0);

pub fn renderer_construction_count() -> u64 {
    RENDERER_CONSTRUCTION_COUNT.load(Ordering::Relaxed)
}

/// Paint the startup pre-first frame into `view`: the theme background clear
/// plus (when configured) the background image — everything the first real
/// frame draws below the still-empty grid. This lets `noa-app` show the first
/// window before fonts and the full [`Renderer`] exist without flashing
/// content that differs from the first real frame: the clear routes through
/// [`startup_clear_color`] (same sRGB handling + `background-opacity` alpha
/// as the cell pass) and the image through the same [`BackgroundImageLayer`]
/// draw the renderer uses.
///
/// The image pipeline/texture built here are throwaway (dropped on return);
/// the real renderer re-uploads its own copy moments later. That double
/// upload costs a few ms once at startup — irrelevant next to the ~60 ms of
/// font discovery this pre-paint stops the window from waiting on.
#[allow(clippy::too_many_arguments)]
pub fn paint_startup_frame(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    view: &wgpu::TextureView,
    format: wgpu::TextureFormat,
    viewport: PixelSize,
    theme: &Theme,
    background_opacity: f32,
    background_image: Option<BackgroundImage>,
) {
    let image_layer = background_image.map(|image| {
        let pipeline = crate::background_image::BackgroundImagePipeline::new(device, format);
        let mut layer = BackgroundImageLayer::new(std::sync::Arc::new(pipeline));
        layer.set_image(device, queue, Some(image));
        layer
    });
    let image_draws = image_layer
        .as_ref()
        .and_then(|layer| layer.build_draw(device, queue, viewport));
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("noa-startup-frame"),
    });
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("noa-startup-frame-pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(startup_clear_color(
                        theme,
                        format.is_srgb(),
                        background_opacity,
                    )),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        if let Some(layer) = &image_layer {
            layer.draw(&mut pass, image_draws.as_ref());
        }
    }
    queue.submit([encoder.finish()]);
}

/// One pane's immutable frame input.
pub struct PaneFrame<'a> {
    pub pane: PaneId,
    pub rect: PaneRect,
    pub snapshot: &'a FrameSnapshot,
}

struct PaneGpuState {
    uniform_buffer: wgpu::Buffer,
    /// What `uniform_buffer` holds, so a frame that doesn't change it (nearly
    /// all of them) skips the staging allocation `write_buffer` makes.
    uploaded_uniforms: Option<Uniforms>,
    bind_group: wgpu::BindGroup,
    /// Which atlas SET the bind group's texture views came from, alongside
    /// that set's texture generation. Both are needed: the generation catches
    /// a texture recreated within one set, the id catches a switch between
    /// sets (every set's generation starts at zero, so comparing generations
    /// alone would silently keep a bind group pointing at the old set).
    atlas_set_id: u64,
    atlas_texture_generation: u64,
    bind_group_rebuilds: u64,
}

struct PaneInstances {
    pane: PaneId,
    range: Range<u32>,
    /// Absolute instance index where this pane's background quads end and its
    /// glyph+decoration quads begin — the boundary between image band 0 and
    /// band 1 (design Step R).
    bg_end: u32,
    /// Absolute instance index where this pane's glyph+decoration quads end and
    /// its UI-overlay quads (search prompt / palette / dialog) begin — the
    /// boundary between image band 1 and band 2, and above which no image ever
    /// draws (UI overlays stay on top).
    text_end: u32,
    /// This pane's default background as a clear color, before
    /// `background-opacity`: what the frame would clear to were this pane
    /// the first (or only) one, as in the steady zoomed frame.
    clear_color: [f32; 4],
}

/// Fills the scissor rect with the pass's blend constant, replacing what is
/// there — the solid background of [`Renderer::set_backdrop_rect`].
fn backdrop_pipeline(device: &wgpu::Device, format: wgpu::TextureFormat) -> wgpu::RenderPipeline {
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("noa-backdrop-shader"),
        source: wgpu::ShaderSource::Wgsl(include_str!("../shaders/backdrop.wgsl").into()),
    });
    let replace_with_constant = wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::Constant,
        dst_factor: wgpu::BlendFactor::Zero,
        operation: wgpu::BlendOperation::Add,
    };
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("noa-backdrop-pipeline"),
        layout: None,
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            buffers: &[],
            compilation_options: Default::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_main"),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: Some(wgpu::BlendState {
                    color: replace_with_constant,
                    alpha: replace_with_constant,
                }),
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: Default::default(),
        }),
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    })
}

/// One pane's kitty-graphics inputs, retained across `rebuild_panes` →
/// `draw_panes` so the image quads can be resolved against the draw-time pane
/// rect (the snapshot itself is not kept past rebuild).
struct PaneImages {
    pane: PaneId,
    placements: Vec<ImagePlacementSnapshot>,
    images: Vec<SnapshotImage>,
}

/// Everything that must be identical between two frames for a pane's
/// per-row instance cache to stay valid (WP4, ADR-R4 / FM-11). Bundled into
/// one struct on purpose: any single field drifting must force a full rebuild.
/// The hot path compares fields manually in `key_fields_match` to avoid
/// cloning larger members on steady-state frames, so new fields added here
/// must also be added to that comparison.
///
/// `Row.dirty` (consumed via `FrameSnapshot::row_dirty`) only tracks CELL
/// mutations; every field here changes a row's *rendered* instances without
/// necessarily touching a cell, so a difference in any one of them forces
/// every row in the pane dirty for this rebuild. Cursor movement is handled
/// separately (see `PaneRenderCache::prev_cursor`) since it only dirties the
/// two affected rows, not the whole pane.
///
/// Atlas growth is deliberately NOT part of this key: `etagere`'s packing
/// never moves an already-packed rect, so growth changes the atlas texture
/// size but not any existing glyph's `atlas_pos`. A fresh atlas identity and
/// atlas eviction ARE part of the key: row cache entries hold concrete atlas
/// coordinates, and both a `FontGrid` replacement and eviction can make those
/// coordinates refer to different texture contents.
#[derive(Clone, PartialEq)]
struct FrameInvalidationKey {
    /// Session-absolute viewport base row (`FrameSnapshot::abs_row_base`), NOT
    /// the storage-index `row_base`: the latter repeats across equal push/evict
    /// counts, so keying on it would cache-hit stale history rows (the renderer
    /// reports history rows as never-dirty and relies on this key to catch a
    /// scroll). The absolute row is monotonic, so a scroll always changes it.
    abs_row_base: usize,
    /// Primary/alternate screen identity. DEC private modes can switch the
    /// backing screen without dirtying the newly active screen's rows.
    active_is_alt: bool,
    cols: u16,
    rows: u16,
    colors: TerminalColors,
    theme: Theme,
    selection: Option<Selection>,
    search: SearchState,
    cell_size: (f32, f32),
    /// Cmd+hover has no corresponding `Row::dirty` bit (it changes with the
    /// mouse/modifier state, not terminal output), so it rides the same
    /// full-pane-invalidation bundle as the other pane-wide triggers rather
    /// than tracking affected rows individually.
    hover_link: Option<HoverLink>,
    /// The restored-record row range (`FrameSnapshot::record_rows`). Like
    /// `hover_link`, this has no corresponding `Row::dirty` bit — it changes
    /// with the caller's own restore bookkeeping, not terminal output — so a
    /// change here also forces every row in the pane dirty rather than
    /// tracking affected rows individually.
    record_rows: Option<Range<usize>>,
    /// Identity of the [`FontGrid`] atlas pair. Unlike generation counters,
    /// this changes whenever a new FontGrid is constructed, even if the new
    /// atlas starts at the same generation and size as the old one.
    atlas_identity: u64,
    /// Monotonic [`FontGrid`] atlas-eviction epoch. A changed epoch means at
    /// least one cached glyph atlas coordinate may now refer to reclaimed
    /// space, so every row must regenerate its glyph instances.
    atlas_eviction_generation: u64,
}

/// Whether `key` (a pane's previously-cached [`FrameInvalidationKey`]) still
/// matches `snap`'s pane-wide invalidation triggers — i.e. none of the
/// bundled fields in the doc comment above changed since `key` was recorded.
/// Shared between [`cell::update_pane_cache`]'s actual rebuild decision and
/// [`Renderer::pane_rebuild_would_be_full`]'s read-only prediction of it, so
/// the two can never drift apart.
fn frame_invalidation_key_matches(
    key: &FrameInvalidationKey,
    snap: &FrameSnapshot,
    theme: &Theme,
    cell_size: (f32, f32),
    atlas_identity: u64,
    atlas_eviction_generation: u64,
) -> bool {
    key.selection == snap.selection
        && frame_invalidation_key_matches_except_selection(
            key,
            snap,
            theme,
            cell_size,
            atlas_identity,
            atlas_eviction_generation,
        )
}

/// [`frame_invalidation_key_matches`] without the selection. A selection
/// change alone dirties only the rows whose selected span changed (see
/// `cell::update_pane_cache`), so it is not a pane-wide trigger by itself.
fn frame_invalidation_key_matches_except_selection(
    key: &FrameInvalidationKey,
    snap: &FrameSnapshot,
    theme: &Theme,
    cell_size: (f32, f32),
    atlas_identity: u64,
    atlas_eviction_generation: u64,
) -> bool {
    key.active_is_alt == snap.active_is_alt
        && key.cols == snap.cols
        && key.rows == snap.rows_n
        && key.cell_size == cell_size
        && key.atlas_identity == atlas_identity
        && key.atlas_eviction_generation == atlas_eviction_generation
        && key.hover_link == snap.hover_link
        && key.record_rows == snap.record_rows
        && key.colors == snap.colors
        && key.theme == *theme
        && key.search == snap.search
}

/// Whether a selection change from `key` (the cached frame, built at storage
/// row base `prev_row_base`) to `snap` can be handled by rebuilding only the
/// rows whose selected span changed: always when the selection is unchanged,
/// otherwise only when the storage row base is the same, so both selections
/// project onto the same visible rows. Shared by `cell::update_pane_cache`
/// and [`Renderer::pane_rebuild_would_be_full`], like
/// [`frame_invalidation_key_matches`].
fn selection_change_is_row_local(
    key: &FrameInvalidationKey,
    prev_row_base: Option<usize>,
    snap: &FrameSnapshot,
) -> bool {
    key.selection == snap.selection || prev_row_base == Some(snap.row_base)
}

/// Shell-cursor render state plus copy-mode presence and its projected cursor.
/// Presence is kept separately so an offscreen copy cursor still suppresses
/// and invalidates the shell cursor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CursorCacheKey {
    shell_x: u16,
    shell_y: u16,
    shell_visible: bool,
    shell_style: CursorStyle,
    focused: bool,
    blink_visible: bool,
    gliding: bool,
    copy_mode_active: bool,
    copy_cursor: Option<(u16, u16)>,
}

/// A pane's persisted per-row instance segments (WP4, REQ-PERF-2/3). Three
/// row-indexed vectors — NOT a per-row `[bg, glyph, deco]` grouping — so the
/// flatten step can reproduce the existing GLOBAL 3-pass order (all bg, then
/// all glyph, then all decoration) that a glyph descender overflowing into
/// the row below depends on for correct paint order (FM-12).
struct PaneRenderCache {
    bg: Vec<Vec<CellInstance>>,
    glyph: Vec<Vec<CellInstance>>,
    deco: Vec<Vec<CellInstance>>,
    flat: Vec<CellInstance>,
    overlays: Vec<CellInstance>,
    key: Option<FrameInvalidationKey>,
    /// Shell cursor state plus the optional projected copy cursor as of the
    /// last rebuild. Changes dirty exactly the affected rows instead of
    /// invalidating the full pane.
    prev_cursor: Option<CursorCacheKey>,
    /// `FrameSnapshot::row_base` as of the last rebuild. The scroll fast
    /// path requires it to have advanced by exactly `scroll_shift` (i.e. no
    /// scrollback eviction happened), because selection/search highlights
    /// are anchored in this storage-index space.
    prev_row_base: Option<usize>,
}

impl PaneRenderCache {
    fn empty() -> Self {
        PaneRenderCache {
            bg: Vec::new(),
            glyph: Vec::new(),
            deco: Vec::new(),
            flat: Vec::new(),
            overlays: Vec::new(),
            key: None,
            prev_cursor: None,
            prev_row_base: None,
        }
    }
}

/// The wgpu instanced-cell renderer. Windowing-agnostic: it receives an
/// already-created `Device`/`Queue`/surface format and never touches
/// `winit` or `wgpu::Surface`.
pub struct Renderer {
    cell: std::sync::Arc<CellPipeline>,
    image_layer: ImageLayer,
    /// Terminal background image (design: `background-image*`). Drawn once per
    /// frame in the lowest z band — below every pane's background quad, above
    /// the `LoadOp::Clear` color — spanning the whole surface. Empty until
    /// `noa-app` calls [`Renderer::set_background_image`].
    background_image_layer: BackgroundImageLayer,
    glyph_atlases: crate::SharedGlyphAtlases,
    pane_gpu: Vec<PaneGpuState>,
    instance_buffer: wgpu::Buffer,
    instance_capacity: usize,
    instances: Vec<CellInstance>,
    /// Changes accumulate until upload, even across multiple background
    /// rebuilds or atlas retries without an intervening draw.
    instance_changes: InstanceChanges,
    overlay_instances: Vec<CellInstance>,
    cell_instance_len: usize,
    pane_instances: Vec<PaneInstances>,
    /// Per-pane kitty-graphics inputs for the most recent `rebuild_panes`,
    /// resolved into image quads at draw time (parallel to `pane_layout`).
    pane_images: Vec<PaneImages>,
    pane_layout: Vec<(PaneId, PaneRect)>,
    /// `self.viewport` as of the `rebuild_panes` call that last populated
    /// `pane_layout`/`instances` — deliberately NOT the same as the live
    /// `viewport` field below, which `resize()` mutates unconditionally
    /// (including while occluded, before the cache catches up). See
    /// `cached_frame_matches_viewport`.
    pane_layout_viewport: PixelSize,
    /// The shared glyph atlas's identity + eviction generation as of the
    /// `rebuild_panes` call that last populated `pane_layout`/`instances`
    /// (the same pair `FrameInvalidationKey` uses). The atlas is shared
    /// across every window's renderer, so another window's background
    /// refresh can evict/reallocate it between this renderer's last rebuild
    /// and now; if it has, this renderer's cached instances may reference
    /// reclaimed atlas rectangles. See `cached_frame_matches_viewport`.
    pane_layout_atlas_identity: u64,
    pane_layout_atlas_generation: u64,
    /// `self.frame_unstable` as of the `rebuild_panes` call that last
    /// populated `pane_layout`/`instances`: that call could not fully
    /// stabilize against glyph-atlas evictions, so its instances may
    /// reference reallocated atlas rectangles. Normal rendering converges by
    /// requesting one more frame (`needs_follow_up_frame`); a background
    /// refresh while occluded has no such follow-up loop, so a cache built
    /// unstable must never be presented as-is by the reveal fast path. See
    /// `cached_frame_matches_viewport`.
    pane_layout_unstable: bool,
    divider_range: Range<u32>,
    focus_indicator_range: Range<u32>,
    viewport: PixelSize,
    cell_size: (f32, f32),
    grid_padding: GridPadding,
    /// `window-padding-balance`: each pane's grid is placed with
    /// `grid_padding` balanced around its own rect. Off for the chrome
    /// renderers, which set their padding per band.
    padding_balance: PaddingBalance,
    clear_color: [f32; 4],
    /// When set, only this rectangle gets the background `clear_color`; the
    /// rest of the surface is cleared fully transparent. See
    /// [`Renderer::set_backdrop_rect`].
    backdrop_rect: Option<PaneRect>,
    /// Built on the first frame that has a `backdrop_rect` or draws a
    /// [`DrawOp::ZoomUnderlay`].
    backdrop_pipeline: Option<wgpu::RenderPipeline>,
    /// The live split-zoom transition frame ([`Renderer::set_split_zoom_fx`]).
    split_zoom_fx: Option<SplitZoomFx>,
    /// Index of the pane bind group the window-pixel overlays (dividers,
    /// focus ring, overlay frames) draw with: one whose `pane_alpha` is 1,
    /// so they never fade with a split-zoom sibling. Set by `upload_uniforms`.
    pixel_overlay_gpu: usize,
    /// Split-divider fill, re-derived from the active theme each
    /// [`Renderer::rebuild_panes`] (the overlay border tone) so the hairline
    /// tracks light/dark themes instead of staying a fixed gray.
    divider_color: [u8; 4],
    /// Focused-pane outline: the shared UI accent at
    /// [`FOCUS_INDICATOR_ALPHA`], converted to the target's output space each
    /// [`Renderer::rebuild_panes`].
    focus_indicator_color: [u8; 4],
    /// Physical pixels per point of the window this renderer draws, so the
    /// focus ring and dividers keep their width in points.
    chrome_scale: f32,
    /// Overlay groups drawn above the split layout
    /// ([`Renderer::set_overlays`]).
    overlays: Vec<OverlayGroup>,
    /// Opaque default background for an overlay group's backdrop, re-derived
    /// each [`Renderer::rebuild_panes`]: a group must hide what is under it
    /// whatever `background-opacity` is.
    overlay_backdrop_color: [u8; 4],
    /// Per [`DrawOp::OverlayFrame`], in plan order: its backdrop and border
    /// instance ranges.
    overlay_frame_ranges: Vec<Range<u32>>,
    target_format: wgpu::TextureFormat,
    target_format_is_srgb: bool,
    /// Per-pane row-instance cache for dirty-row diffing (WP4), keyed by the
    /// pane's stable render-side identity so it survives split reordering
    /// across frames.
    pane_render_cache: HashMap<PaneId, PaneRenderCache>,
    /// Reused per-row build buffers shared by every pane rebuild.
    row_scratch: RowBuildScratch,
    /// Total rows regenerated across all panes in the most recent
    /// `rebuild_panes` call (AC-WP4-02).
    rows_rebuilt_last_frame: u64,
    /// The most recent `rebuild_panes` gave up stabilizing against atlas
    /// evictions (per-pane or cross-pane retry limit), so some drawn glyphs
    /// may show another glyph's pixels. The caller should schedule one more
    /// frame ([`Renderer::needs_follow_up_frame`]) instead of letting the
    /// corrupt frame sit until the next unrelated redraw.
    frame_unstable: bool,
    /// `background-opacity` (0.0..=1.0). Scales only the clear-color alpha,
    /// which is what shows through wherever the terminal's DEFAULT background
    /// is visible (default-bg cells emit no bg quad, and the window padding is
    /// filled by the clear too). Explicit-bg / selection / cursor quads keep
    /// their own alpha (1.0), so they stay opaque — Ghostty semantics.
    background_opacity: f32,
    /// `alpha-blending` coverage-blend mode (WP3), written into every pane
    /// uniform. `native`/`linear` differ only by the target's blend space
    /// (surface format, chosen in `noa-app`); `linear-corrected` additionally
    /// enables the glyph-coverage correction in `shaders/cell.wgsl`.
    blend_mode: BlendMode,
}

impl Renderer {
    /// Build the renderer, uploading the font atlas as it currently stands.
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        format: wgpu::TextureFormat,
        font: &mut FontGrid,
        grid_padding: GridPadding,
    ) -> anyhow::Result<Renderer> {
        let pipelines = crate::SharedPipelines::new(device, format);
        let glyph_atlases = crate::SharedGlyphAtlases::new(device, queue, format, font);
        Self::with_pipelines(
            device,
            queue,
            &pipelines,
            &glyph_atlases,
            font,
            grid_padding,
        )
    }

    /// Build a `Renderer` around existing shared GPU resources, skipping
    /// shader module + pipeline construction and sharing glyph atlas textures.
    /// Every construction site with more than one `Renderer` per format should
    /// come through here (via [`crate::PipelineCache`] and
    /// [`crate::GlyphAtlasCache`]); [`Renderer::new`] is the build-them-fresh
    /// convenience for tests and one-off renderers.
    pub fn with_pipelines(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        pipelines: &crate::SharedPipelines,
        glyph_atlases: &crate::SharedGlyphAtlases,
        font: &mut FontGrid,
        grid_padding: GridPadding,
    ) -> anyhow::Result<Renderer> {
        RENDERER_CONSTRUCTION_COUNT.fetch_add(1, Ordering::Relaxed);
        let format = pipelines.format();
        let cell = pipelines.cell.clone();
        let image_layer = ImageLayer::new(pipelines.image.clone());
        let background_image_layer = BackgroundImageLayer::new(pipelines.background_image.clone());
        glyph_atlases.sync(device, queue, font);

        let instance_capacity = 4096;
        let instance_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("noa-instance-buffer"),
            size: (instance_capacity * std::mem::size_of::<CellInstance>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let metrics = font.metrics();

        Ok(Renderer {
            cell,
            image_layer,
            background_image_layer,
            glyph_atlases: glyph_atlases.clone(),
            pane_gpu: Vec::new(),
            instance_buffer,
            instance_capacity,
            instances: Vec::new(),
            instance_changes: InstanceChanges::default(),
            overlay_instances: Vec::new(),
            cell_instance_len: 0,
            pane_instances: Vec::new(),
            pane_images: Vec::new(),
            pane_layout: Vec::new(),
            pane_layout_viewport: PixelSize { w: 0, h: 0 },
            pane_layout_atlas_identity: 0,
            pane_layout_atlas_generation: 0,
            pane_layout_unstable: false,
            divider_range: 0..0,
            focus_indicator_range: 0..0,
            viewport: PixelSize { w: 0, h: 0 },
            cell_size: (metrics.cell_w, metrics.cell_h),
            grid_padding,
            padding_balance: PaddingBalance::Off,
            clear_color: [0.0, 0.0, 0.0, 1.0],
            backdrop_rect: None,
            backdrop_pipeline: None,
            split_zoom_fx: None,
            pixel_overlay_gpu: 0,
            divider_color: DIVIDER_RGBA,
            focus_indicator_color: FOCUS_INDICATOR_RGBA,
            chrome_scale: 1.0,
            overlays: Vec::new(),
            overlay_backdrop_color: [0, 0, 0, 255],
            overlay_frame_ranges: Vec::new(),
            target_format: format,
            target_format_is_srgb: format.is_srgb(),
            pane_render_cache: HashMap::new(),
            row_scratch: RowBuildScratch::default(),
            rows_rebuilt_last_frame: 0,
            frame_unstable: false,
            background_opacity: 1.0,
            blend_mode: BlendMode::Native,
        })
    }

    /// Set `background-opacity` (0.0..=1.0). A startup-time setting: `noa-app`
    /// calls this once right after construction, before the first frame, so no
    /// per-frame cache invalidation is needed (opacity feeds only the clear
    /// color, which `rebuild_panes` recomputes every frame anyway). Values are
    /// clamped into range.
    pub fn set_background_opacity(&mut self, opacity: f32) {
        self.background_opacity = opacity.clamp(0.0, 1.0);
    }

    /// Set the `alpha-blending` coverage-blend mode (WP3). A startup-time
    /// setting: `noa-app` calls this once right after construction (after it
    /// has already selected the matching sRGB/non-sRGB surface format), before
    /// the first frame. The mode feeds every pane uniform, which
    /// `rebuild_panes`/`upload_uniforms` repopulates each frame, so no cache
    /// invalidation is needed. Maps `noa_font::AlphaBlending` onto the shader's
    /// [`BlendMode`] encoding.
    pub fn set_alpha_blending(&mut self, mode: noa_font::AlphaBlending) {
        self.blend_mode = match mode {
            noa_font::AlphaBlending::Native => BlendMode::Native,
            noa_font::AlphaBlending::Linear => BlendMode::Linear,
            noa_font::AlphaBlending::LinearCorrected => BlendMode::LinearCorrected,
        };
    }

    /// Set (or clear) the terminal background image. A startup-time setting:
    /// `noa-app` decodes the PNG once and calls this right after construction,
    /// per surface. The texture is uploaded here; placement (fit/position/
    /// repeat) is resolved against the surface size every frame in
    /// [`Renderer::draw_panes`], so no per-frame invalidation or resize hook is
    /// needed. `None` disables the image. The image quad's alpha is scaled only
    /// by `background-image-opacity`, never by `background-opacity`, matching
    /// Ghostty (spec NFR-3 / AC-9).
    pub fn set_background_image(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        image: Option<BackgroundImage>,
    ) {
        self.background_image_layer.set_image(device, queue, image);
    }

    /// Set a two-image background transition. The textures are uploaded once
    /// when the transition begins; subsequent animation frames update only the
    /// fade progress via [`Renderer::set_background_image_transition_progress`].
    pub fn set_background_image_transition(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        previous: Option<BackgroundImage>,
        current: Option<BackgroundImage>,
        progress: f32,
    ) {
        self.background_image_layer
            .set_transition_images(device, queue, previous, current, progress);
    }

    /// Update the alpha coefficients for an already-uploaded background-image
    /// transition. This does not upload image textures.
    pub fn set_background_image_transition_progress(&mut self, progress: f32) {
        self.background_image_layer
            .set_transition_progress(progress);
    }

    /// Whether a background image is currently set (test/introspection).
    pub fn has_background_image(&self) -> bool {
        self.background_image_layer.has_image()
    }

    /// Update the known viewport size (called on `WindowEvent::Resized`).
    pub fn resize(&mut self, px: PixelSize) {
        self.viewport = px;
    }

    /// Replace the grid padding (grid origin inset) used by subsequent draws.
    /// The Session Overview reuses one label `Renderer` across chrome bands of
    /// different heights and re-centers its single text row per band this way,
    /// instead of rebuilding the renderer per band.
    pub fn set_grid_padding(&mut self, padding: GridPadding) {
        self.grid_padding = padding;
    }

    /// Replace how subsequent draws balance the grid padding in each pane.
    pub fn set_padding_balance(&mut self, balance: PaddingBalance) {
        self.padding_balance = balance;
    }

    /// The padding `rect`'s grid is drawn with.
    fn pane_grid_padding(&self, rect: PaneRect) -> GridPadding {
        let (w, h) = self.cell_size;
        self.grid_padding.balanced(
            rect.w as f32,
            rect.h as f32,
            CellSize { w, h },
            self.padding_balance,
        )
    }

    /// Force the background clear color used by the next [`Renderer::draw`],
    /// overriding the value [`Renderer::rebuild_cells`] derives from the
    /// snapshot's default background. Call this **after** `rebuild_cells`
    /// (which resets `clear_color`) — the Session Overview uses it to paint a
    /// title-bar tile in a distinct band color while its glyphs still draw
    /// over that band, since cells matching the default background emit no
    /// background quad and so inherit the clear color.
    pub fn set_clear_color(&mut self, color: [f32; 4]) {
        self.clear_color = color;
    }

    /// Confine the background to `rect` (surface pixels): the rest of the
    /// surface is left fully transparent, for a window that shows the
    /// desktop around a smaller panel. `None` (the default) fills the whole
    /// surface.
    /// Set the overlay groups for the following draws. Each group's panes
    /// must also be in the layout given to [`Renderer::rebuild_panes`].
    pub fn set_overlays(&mut self, overlays: Vec<OverlayGroup>) {
        self.overlays = overlays;
    }

    pub fn set_backdrop_rect(&mut self, rect: Option<PaneRect>) {
        self.backdrop_rect = rect;
    }

    /// Set the split-zoom transition frame for the following draws: `Some`
    /// while a transition is live, `None` otherwise. The transition pane is
    /// drawn last, cut to `clip` over a restored base and with its grid
    /// anchored at `content_origin`; every other split pane draws at
    /// `sibling_alpha`, without its kitty images while below 1. Ignored for
    /// a frame whose split layout does not hold the pane.
    pub fn set_split_zoom_fx(&mut self, fx: Option<SplitZoomFx>) {
        self.split_zoom_fx = fx;
    }

    /// Mask atlas generation this renderer has uploaded.
    pub fn mask_atlas_seen_generation(&self) -> u64 {
        self.glyph_atlases.mask_seen_generation()
    }

    /// Color atlas generation this renderer has uploaded.
    pub fn color_atlas_seen_generation(&self) -> u64 {
        self.glyph_atlases.color_seen_generation()
    }

    /// Mask atlas identity this renderer's shared atlas has uploaded.
    pub fn mask_atlas_seen_identity(&self) -> u64 {
        self.glyph_atlases.mask_seen_identity()
    }

    /// Color atlas identity this renderer's shared atlas has uploaded.
    pub fn color_atlas_seen_identity(&self) -> u64 {
        self.glyph_atlases.color_seen_identity()
    }

    pub fn target_format(&self) -> wgpu::TextureFormat {
        self.target_format
    }

    /// Per-pane bind-group rebuild counters, exposed for headless pipeline
    /// tests that assert atlas reallocation refreshes every pane binding.
    pub fn pane_bind_group_rebuild_counts(&self) -> Vec<u64> {
        self.pane_gpu
            .iter()
            .map(|pane| pane.bind_group_rebuilds)
            .collect()
    }

    /// Total rows regenerated across all panes in the most recent
    /// `rebuild_panes` (or `rebuild_cells`) call — 0 when every visible
    /// row's cached instances were reused unchanged (AC-WP4-02).
    pub fn rows_rebuilt_last_frame(&self) -> u64 {
        self.rows_rebuilt_last_frame
    }

    /// Whether this renderer already holds a built pane layout + instance
    /// list matching `viewport` and `expected_panes` — i.e. a previous
    /// `rebuild_panes` (possibly during a background cache refresh while
    /// occluded) produced something safe to present as-is. Used by the
    /// tab-switch-stall reveal fast path: `false` means that frame must fall
    /// back to a normal full rebuild instead of drawing a stale,
    /// wrongly-sized, wrong-glyph, or stale-split layout. Independent ways
    /// this can be `false`:
    /// - never rendered (`pane_layout` empty);
    /// - resized since the cache was last built — checked against BOTH the
    ///   live `viewport` (in case the caller's `viewport` argument is itself
    ///   stale) and `pane_layout_viewport` (what the cache was actually
    ///   built against; `resize()` mutates the live field unconditionally,
    ///   including while occluded, well before any rebuild follows — e.g. a
    ///   macOS tab group resizing every member window together);
    /// - the shared glyph atlas moved since the cache was last built — it is
    ///   shared across every window's renderer, so another window's
    ///   background refresh can evict/reallocate it in between, which would
    ///   leave this renderer's cached instances referencing reclaimed atlas
    ///   rectangles;
    /// - `expected_panes` (the CURRENT split layout's `(PaneId, PaneRect)`
    ///   set, in the exact form the caller would pass to `rebuild_panes`)
    ///   no longer matches `pane_layout` — a split added/closed or a pane
    ///   closed (e.g. via IPC or a pty exit) while occluded, which changes
    ///   nothing about viewport or atlas but must still fall back, or the
    ///   reveal frame would present closed/stale panes;
    /// - the cached frame never stabilized against glyph-atlas evictions
    ///   (`pane_layout_unstable`) — normal rendering converges via
    ///   `needs_follow_up_frame`, but a background refresh has no such
    ///   follow-up loop, so an unstable cache must never be presented as-is.
    pub fn cached_frame_matches_viewport(
        &self,
        viewport: PixelSize,
        font: &FontGrid,
        expected_panes: &[(PaneId, PaneRect)],
    ) -> bool {
        !self.pane_layout.is_empty()
            && self.viewport == viewport
            && self.pane_layout_viewport == viewport
            && self.pane_layout_atlas_identity == font.atlas_identity()
            && self.pane_layout_atlas_generation == font.atlas_eviction_generation()
            && !self.pane_layout_unstable
            && self.pane_layout == expected_panes
    }

    /// Force `pane`'s NEXT `rebuild_panes` call to fully rebuild every
    /// visible row, regardless of `FrameSnapshot::row_dirty` — bypassing the
    /// per-row cache-key reuse entirely, not just the reveal fast-path guard
    /// above. A full rebuild reads every row straight from that call's fresh
    /// `FrameSnapshot` (which always reflects the terminal's actual current
    /// content; only `row_dirty` — which per-row reuse trusts — can be
    /// stale), so this restores correctness regardless of how the terminal's
    /// dirty bits got out of sync with what this cache has already applied.
    ///
    /// Used when a pane's captured-but-never-applied snapshot (`noa-app`'s
    /// `Surface::pending_reveal_snapshot`) is about to be discarded — e.g. a
    /// window re-occludes before its guaranteed catch-up redraw ran (kaizen
    /// cycle 5): that snapshot's read already consumed the terminal's row
    /// damage, so a later rebuild trusting `row_dirty` would see those rows
    /// as clean and never re-derive them, even though this cache never
    /// actually applied that content. A no-op if `pane` has no cache entry
    /// yet (its first rebuild is already full).
    /// Point this renderer at a different set of shared glyph atlases.
    ///
    /// Needed because a window's glyph atlases are chosen by the pixel size it
    /// rasterizes at, and a window's scale factor can change while it lives —
    /// but `glyph_atlases` is otherwise fixed at construction and window
    /// renderers are never rebuilt.
    ///
    /// Everything derived from the old set is dropped: pane bind groups hold
    /// its texture views, and per-row instance caches hold concrete atlas
    /// coordinates that mean something different in the new set's textures.
    /// The bind-group refresh below is only correct because staleness is
    /// tracked by `(atlas_set_id, texture_generation)` — a fresh set starts its
    /// generation at zero, so a generation-only comparison would match the old
    /// set's zero and skip the rebuild, leaving the pane sampling the atlas of
    /// a different pixel size.
    ///
    /// A no-op when already bound to this set, so callers may call it every
    /// frame.
    pub fn rebind_glyph_atlases(
        &mut self,
        device: &wgpu::Device,
        atlases: &crate::SharedGlyphAtlases,
    ) {
        debug_assert_eq!(
            atlases.format(),
            self.glyph_atlases.format(),
            "glyph atlases must match the format this renderer's pipelines were built for"
        );
        if atlases.id() == self.glyph_atlases.id() {
            return;
        }
        self.glyph_atlases = atlases.clone();
        for cache in self.pane_render_cache.values_mut() {
            cache.key = None;
        }
        self.refresh_stale_pane_bind_groups(device);
    }

    pub fn invalidate_pane(&mut self, pane: PaneId) {
        if let Some(cache) = self.pane_render_cache.get_mut(&pane) {
            cache.key = None;
        }
    }

    /// Read-only prediction of whether rebuilding `pane` against `snap` right
    /// now would hit `cell::update_pane_cache`'s FULL-rebuild path (every
    /// visible row) rather than its incremental one (only dirty rows, or the
    /// scroll-shift translation) — without doing any of that work or
    /// mutating any cache state. Mirrors that function's `full` decision
    /// exactly (same shared `frame_invalidation_key_matches`), so the two can
    /// never disagree.
    ///
    /// Used to bound the tab-switch-stall background refresh's per-invocation
    /// cost (kaizen cycle 6, finding P1): a hidden tab that scrolled more than
    /// one viewport since its cache was last built can never hit the
    /// scroll-shift fast path, so refreshing it now would always be a full,
    /// synchronous, main-thread rebuild (measured 38–93ms) — and that work is
    /// wasted anyway, since the eventual reveal's catch-up frame will be a
    /// full rebuild regardless of whether this background refresh ran. The
    /// caller skips refreshing (and, per its own dirty-set policy, does not
    /// keep retrying) any pane this returns `true` for.
    pub fn pane_rebuild_would_be_full(
        &self,
        pane: PaneId,
        snap: &FrameSnapshot,
        font: &FontGrid,
        theme: &Theme,
    ) -> bool {
        let Some(cache) = self.pane_render_cache.get(&pane) else {
            // No cache entry yet: this pane's first-ever rebuild is always
            // full (mirrors `cell::update_pane_cache`'s `cache.bg.len() !=
            // rows` check against a fresh, empty cache).
            return true;
        };
        let rows = snap.rows.len();
        if cache.bg.len() != rows {
            return true;
        }
        let cell_size = (font.metrics().cell_w, font.metrics().cell_h);
        let atlas_identity = font.atlas_identity();
        let atlas_gen = font.atlas_eviction_generation();
        if snap.scroll_shift > 0 {
            let scroll_path_applies = snap.scroll_shift < rows
                && cache
                    .prev_row_base
                    .is_some_and(|base| base + snap.scroll_shift == snap.row_base)
                && cache.key.as_ref().is_some_and(|key| {
                    key.abs_row_base + snap.scroll_shift == snap.abs_row_base
                        && frame_invalidation_key_matches(
                            key,
                            snap,
                            theme,
                            cell_size,
                            atlas_identity,
                            atlas_gen,
                        )
                });
            return !scroll_path_applies;
        }
        !cache.key.as_ref().is_some_and(|key| {
            key.abs_row_base == snap.abs_row_base
                && frame_invalidation_key_matches_except_selection(
                    key,
                    snap,
                    theme,
                    cell_size,
                    atlas_identity,
                    atlas_gen,
                )
                && selection_change_is_row_local(key, cache.prev_row_base, snap)
        })
    }

    /// `true` when the most recent `rebuild_panes` could not stabilize
    /// against glyph-atlas evictions, so the frame just built may draw some
    /// glyphs with another glyph's pixels. The caller should request one
    /// more redraw so the display converges instead of sticking on the
    /// corrupt frame until the next unrelated repaint.
    pub fn needs_follow_up_frame(&self) -> bool {
        self.frame_unstable
    }

    /// Rebuild the CPU instance list from a snapshot, re-rastering any glyphs
    /// not yet in the atlas and re-uploading the atlas texture if it grew.
    pub fn rebuild_cells(&mut self, snap: &FrameSnapshot, font: &mut FontGrid, theme: &Theme) {
        let panes = [PaneFrame {
            pane: DEFAULT_PANE_ID,
            rect: self.full_viewport_rect(),
            snapshot: snap,
        }];
        self.rebuild_panes(&panes, font, theme);
    }

    /// Rebuild the CPU instance list for all visible panes in one frame.
    ///
    /// The caller should rebuild every pane first, then call [`Renderer::sync_atlas`]
    /// once before drawing so all panes observe the same atlas mutation point.
    ///
    /// WP4 (REQ-PERF-2/3): each pane keeps a [`PaneRenderCache`] of its
    /// per-row bg/glyph/decoration instance segments across frames. A row is
    /// only regenerated when `FrameSnapshot::row_dirty` says it changed, the
    /// cursor moved into or out of it, or a pane-wide invalidation trigger
    /// fired (see [`FrameInvalidationKey`]) — an unchanged row costs zero
    /// instance-rebuild work. The final instance list is still flattened in
    /// the exact bg-then-glyph-then-decoration GLOBAL order the shader relies
    /// on (FM-12): a glyph descender overflowing into the row below must
    /// blend over that row's background, which only holds if every row's bg
    /// instance precedes every row's glyph instance across the whole pane.
    pub fn rebuild_panes(&mut self, panes: &[PaneFrame<'_>], font: &mut FontGrid, theme: &Theme) {
        let mut first_clear_color = None;
        let mut rows_rebuilt_total: u64 = 0;
        self.frame_unstable = false;
        // Cross-pane eviction guard: `update_pane_cache` only stabilizes each
        // pane against evictions caused by its OWN rebuild. A later pane's
        // rasterization can still evict atlas rectangles that an
        // earlier-rebuilt pane's instances already reference, and nothing
        // requests another frame — so the stale coordinates would stay on
        // screen until the next unrelated redraw. Detect that here and redo
        // the whole layout against the settled epoch.
        for cross_pane_pass in 0..MAX_ATLAS_EVICTION_REBUILD_PASSES {
            let mut instance_end = 0usize;
            self.pane_images.clear();
            self.pane_layout.clear();
            self.divider_range = 0..0;
            // A later pass rebuilds everything, so only the final pass's
            // stability matters.
            self.frame_unstable = false;

            first_clear_color = None;
            rows_rebuilt_total = 0;
            let eviction_before = font.atlas_eviction_generation();
            for (pane_index, pane) in panes.iter().enumerate() {
                let start = instance_end as u32;
                let cache = self
                    .pane_render_cache
                    .entry(pane.pane)
                    .or_insert_with(PaneRenderCache::empty);
                let PaneRebuild {
                    clear_color,
                    cell_size,
                    rows_rebuilt,
                    cells_changed,
                    bg_len,
                    text_len,
                    stable,
                } = update_pane_cache(
                    cache,
                    pane.snapshot,
                    font,
                    theme,
                    self.target_format_is_srgb,
                    &mut self.row_scratch,
                );
                rows_rebuilt_total += rows_rebuilt;
                if !stable {
                    self.frame_unstable = true;
                }
                first_clear_color.get_or_insert(clear_color);
                self.cell_size = cell_size;
                let same_range = self.pane_instances.get(pane_index).is_some_and(|previous| {
                    previous.pane == pane.pane
                        && previous.range.start == start
                        && previous.text_end == start + text_len
                });
                if cells_changed || !same_range {
                    self.instance_changes
                        .patch(&mut self.instances, instance_end, &cache.flat);
                }
                instance_end += cache.flat.len();
                self.instance_changes
                    .patch(&mut self.instances, instance_end, &cache.overlays);
                instance_end += cache.overlays.len();
                let end = instance_end as u32;
                let pane_instances = PaneInstances {
                    pane: pane.pane,
                    range: start..end,
                    bg_end: start + bg_len,
                    text_end: start + text_len,
                    clear_color,
                };
                if let Some(previous) = self.pane_instances.get_mut(pane_index) {
                    *previous = pane_instances;
                } else {
                    self.pane_instances.push(pane_instances);
                }
                if !pane.snapshot.image_placements.is_empty() {
                    self.pane_images.push(PaneImages {
                        pane: pane.pane,
                        placements: pane.snapshot.image_placements.clone(),
                        images: pane.snapshot.images.clone(),
                    });
                }
                self.pane_layout.push((pane.pane, pane.rect));
            }
            self.instances.truncate(instance_end);
            self.pane_instances.truncate(panes.len());

            // A single pane is already internally stabilized by
            // `update_pane_cache`'s own retry loop; only multi-pane layouts
            // can leave an earlier pane stale.
            if panes.len() <= 1 || font.atlas_eviction_generation() == eviction_before {
                break;
            }
            if cross_pane_pass + 1 == MAX_ATLAS_EVICTION_REBUILD_PASSES {
                log::warn!(
                    "glyph atlas kept evicting across {MAX_ATLAS_EVICTION_REBUILD_PASSES} cross-pane rebuild passes; some panes may reference stale atlas rectangles for one frame"
                );
                self.frame_unstable = true;
                break;
            }
            // Every pane rebuilt before the eviction may reference reclaimed
            // atlas rectangles; drop all keys so the next pass rebuilds
            // against the settled epoch.
            for cache in self.pane_render_cache.values_mut() {
                cache.key = None;
            }
        }

        // Drop caches for panes that are no longer visible (split closed) so
        // this map doesn't grow unbounded over a long session.
        self.pane_render_cache
            .retain(|id, _| panes.iter().any(|pane| pane.pane == *id));

        if let Some(clear_color) = first_clear_color {
            self.clear_color = apply_background_opacity(clear_color, self.background_opacity);
            let opaque = to_u8_color(clear_color);
            self.overlay_backdrop_color = [opaque[0], opaque[1], opaque[2], 255];
        }
        // Theme-derived overlay colors for the divider / focus-indicator
        // instances emitted later in `prepare_overlay_instances` (which has no
        // theme access of its own).
        self.divider_color = to_u8_color(surface_output_rgba(
            crate::theme::overlay_border(theme),
            self.target_format_is_srgb,
        ));
        let accent = to_u8_color(surface_output_rgba(
            rgba(crate::theme::accent_on(
                theme.ui_accent(),
                &[theme.default_bg],
            )),
            self.target_format_is_srgb,
        ));
        self.focus_indicator_color = [accent[0], accent[1], accent[2], FOCUS_INDICATOR_ALPHA];
        self.cell_instance_len = self.instances.len();
        self.rows_rebuilt_last_frame = rows_rebuilt_total;
        // The viewport + shared-atlas state `pane_layout` was actually built
        // against, for `cached_frame_matches_viewport`'s guard: `self.viewport`
        // is mutated unconditionally by `resize()` (including for windows
        // resized while occluded, before their pane cache catches up), and
        // the glyph atlas is shared across every window's renderer, so both
        // must be pinned here rather than re-read live at guard-check time.
        self.pane_layout_viewport = self.viewport;
        self.pane_layout_atlas_identity = font.atlas_identity();
        self.pane_layout_atlas_generation = font.atlas_eviction_generation();
        // `self.frame_unstable` reflects the FINAL cross-pane pass's
        // stability (see the loop above), so this is exactly this call's
        // settled outcome, not a stale value from an earlier pass.
        self.pane_layout_unstable = self.frame_unstable;
    }

    /// Draw the current instance list into `view`, uploading updated GPU
    /// state (uniforms, atlas, instance buffer) first.
    pub fn draw(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, view: &wgpu::TextureView) {
        let layout = [(DEFAULT_PANE_ID, self.full_viewport_rect())];
        self.draw_panes(device, queue, view, &layout, None, None, false);
    }

    /// Draw the layout most recently supplied to [`Renderer::rebuild_panes`].
    /// `force_ring` (scratch-terminal kaizen item 4) draws the accent focus
    /// ring around the sole pane even for a single-pane layout — the app
    /// layer passes `true` only for the scratch terminal popup's window.
    pub fn draw_rebuilt_panes(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        view: &wgpu::TextureView,
        focused: Option<PaneId>,
        zoomed: Option<PaneId>,
        force_ring: bool,
    ) {
        let layout = self.pane_layout.clone();
        self.draw_panes(device, queue, view, &layout, focused, zoomed, force_ring);
    }

    /// The display scale (physical pixels per point) of the window drawn
    /// into: the focus ring and dividers are sized in points from it.
    pub fn set_chrome_scale(&mut self, scale: f32) {
        self.chrome_scale = scale;
    }

    /// Draw a split-pane layout into `view` using the pure draw-plan order.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_panes(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        view: &wgpu::TextureView,
        layout: &[(PaneId, PaneRect)],
        focused: Option<PaneId>,
        zoomed: Option<PaneId>,
        force_ring: bool,
    ) {
        // A transition applies only while its pane is a split pane of this
        // layout; otherwise the frame is the plain plan, unfaded.
        let fx = self.split_zoom_fx.filter(|fx| {
            layout.iter().any(|(pane, _)| *pane == fx.pane)
                && !self
                    .overlays
                    .iter()
                    .any(|group| group.panes.contains(&fx.pane))
        });
        let plan = build_draw_plan_at_scale(
            layout,
            &self.overlays,
            focused,
            zoomed,
            force_ring,
            fx.map(|fx| (fx.pane, fx.clip)),
            self.chrome_scale,
        );
        // Uniforms and kitty images see the transition pane at its content
        // origin; the plan keeps the real rect, which bounds the scissor.
        let uniform_layout: Cow<'_, [(PaneId, PaneRect)]> = match &fx {
            Some(fx) => Cow::Owned(zoom_fx_uniform_layout(layout, fx)),
            None => Cow::Borrowed(layout),
        };
        self.ensure_pane_gpu_count(device, layout.len());
        self.upload_uniforms(queue, &uniform_layout, fx.as_ref());
        self.prepare_overlay_instances(&plan);
        self.upload_instances(device, queue);
        let image_draws = self.build_frame_image_draws(device, queue, &uniform_layout);
        let base = FrameBase::resolve(self.backdrop_rect, self.viewport);
        let backdrop = base.backdrop();
        // Background image: one quad below everything, resolved against the
        // area the background covers — the backdrop when there is one, the
        // whole viewport otherwise (recomputes on resize — spec AC-13/14).
        // A tiling `repeat` is still one quad (Repeat sampler), so this is O(1).
        let bg_image_area = backdrop.map_or(self.viewport, |rect| PixelSize {
            w: rect.w,
            h: rect.h,
        });
        let bg_image_draw = self
            .background_image_layer
            .build_draw(device, queue, bg_image_area);

        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("noa-frame-encoder"),
        });

        let to_wgpu = |[r, g, b, a]: [f32; 4]| wgpu::Color {
            r: f64::from(r),
            g: f64::from(g),
            b: f64::from(b),
            a: f64::from(a),
        };
        let background = to_wgpu(self.clear_color);
        // The underlay sits behind the transition pane's default-background
        // cells, so it takes that pane's own background, as the steady
        // zoomed frame (where the pane is alone) clears to; the frame's base
        // keeps the first pane's.
        let underlay_background = fx
            .and_then(|fx| self.pane_instances.iter().find(|e| e.pane == fx.pane))
            .map_or(background, |entry| {
                to_wgpu(apply_background_opacity(
                    entry.clear_color,
                    self.background_opacity,
                ))
            });
        let needs_backdrop_pipeline = self.backdrop_rect.is_some()
            || plan
                .iter()
                .any(|op| matches!(op, DrawOp::ZoomUnderlay { .. }));
        if needs_backdrop_pipeline && self.backdrop_pipeline.is_none() {
            self.backdrop_pipeline = Some(backdrop_pipeline(device, self.target_format));
        }

        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("noa-cell-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(if base.clears_transparent() {
                            wgpu::Color::TRANSPARENT
                        } else {
                            background
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });

            // The scissor set here also confines the background image below
            // to the backdrop; every pane op sets its own afterwards.
            if let (Some(rect), Some(pipeline)) = (backdrop, self.backdrop_pipeline.as_ref()) {
                pass.set_scissor_rect(rect.x, rect.y, rect.w, rect.h);
                pass.set_pipeline(pipeline);
                pass.set_blend_constant(background);
                pass.draw(0..3, 0..1);
                // The background image was resolved in the backdrop's own
                // coordinates; this maps them onto it.
                pass.set_viewport(
                    rect.x as f32,
                    rect.y as f32,
                    rect.w as f32,
                    rect.h as f32,
                    0.0,
                    1.0,
                );
            }

            // Draw the terminal background image first, spanning the whole
            // surface (default full-framebuffer scissor), so it sits below every
            // pane's background quad and above the clear color. Independent of
            // the per-pane kitty `BelowBackground` band.
            self.background_image_layer
                .draw(&mut pass, bg_image_draw.as_ref());
            if backdrop.is_some() {
                pass.set_viewport(
                    0.0,
                    0.0,
                    self.viewport.w as f32,
                    self.viewport.h as f32,
                    0.0,
                    1.0,
                );
            }

            let mut overlay_frames = self.overlay_frame_ranges.iter();
            for op in &plan {
                match op {
                    DrawOp::Clear => {}
                    DrawOp::ZoomUnderlay { rect } => {
                        let Some(pipeline) = self.backdrop_pipeline.as_ref() else {
                            continue;
                        };
                        self.draw_zoom_underlay(
                            &mut pass,
                            pipeline,
                            *rect,
                            base,
                            underlay_background,
                            bg_image_draw.as_ref(),
                        );
                    }
                    DrawOp::OverlayFrame { .. } => {
                        if let Some(range) = overlay_frames.next() {
                            self.draw_pixel_overlay_range(&mut pass, range.clone());
                        }
                    }
                    DrawOp::PaneCells {
                        pane,
                        scissor,
                        bind_group_index,
                    } => {
                        let Some(entry) = self.pane_instances.iter().find(|e| e.pane == *pane)
                        else {
                            continue;
                        };
                        if scissor.w == 0 || scissor.h == 0 {
                            continue;
                        }
                        let Some(gpu) = self.pane_gpu.get(*bind_group_index) else {
                            continue;
                        };
                        let range = entry.range.clone();
                        let (bg_end, text_end) = (entry.bg_end, entry.text_end);
                        pass.set_scissor_rect(scissor.x, scissor.y, scissor.w, scissor.h);

                        // Interleave the pane's image quads with its cell passes
                        // in three z bands (design Step R): band 0 under the
                        // background, band 1 between background and text, band 2
                        // over text but under the UI overlays. A fading pane
                        // skips them: the image pipeline has no pane alpha.
                        let opaque = zoom_fx_pane_alpha(fx.as_ref(), &self.overlays, *pane) >= 1.0;
                        let bands = image_draws
                            .iter()
                            .find(|(id, _)| id == pane && opaque)
                            .map(|(_, b)| b);
                        if let Some(b) = bands {
                            self.image_layer.draw_band(&mut pass, &b[0]);
                        }
                        self.draw_cell_range(&mut pass, &gpu.bind_group, range.start..bg_end);
                        if let Some(b) = bands {
                            self.image_layer.draw_band(&mut pass, &b[1]);
                        }
                        self.draw_cell_range(&mut pass, &gpu.bind_group, bg_end..text_end);
                        if let Some(b) = bands {
                            self.image_layer.draw_band(&mut pass, &b[2]);
                        }
                        self.draw_cell_range(&mut pass, &gpu.bind_group, text_end..range.end);
                    }
                    DrawOp::Dividers { .. } => {
                        self.draw_pixel_overlay_range(&mut pass, self.divider_range.clone());
                    }
                    DrawOp::FocusIndicator { .. } => {
                        self.draw_pixel_overlay_range(
                            &mut pass,
                            self.focus_indicator_range.clone(),
                        );
                    }
                }
            }
        }

        queue.submit(Some(encoder.finish()));
    }

    /// [`DrawOp::ZoomUnderlay`]: put back over `rect` what the frame's base
    /// drew there before any pane, replacing what siblings drew since. The
    /// steps come from the same [`FrameBase`] the base was drawn from (see
    /// [`FrameBase::underlay_steps`]), except that `background` is the
    /// transition pane's own default background rather than the frame's;
    /// the background image is redrawn with the viewport the base used.
    /// Ends with the full viewport set.
    fn draw_zoom_underlay(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        pipeline: &wgpu::RenderPipeline,
        rect: PaneRect,
        base: FrameBase,
        background: wgpu::Color,
        bg_image_draw: Option<&crate::background_image::BgImageDraws>,
    ) {
        if rect.w == 0 || rect.h == 0 {
            return;
        }
        let steps = base.underlay_steps(rect);
        pass.set_pipeline(pipeline);
        pass.set_scissor_rect(rect.x, rect.y, rect.w, rect.h);
        pass.set_blend_constant(if steps.clear_transparent {
            wgpu::Color::TRANSPARENT
        } else {
            background
        });
        pass.draw(0..3, 0..1);
        if let Some(fill) = steps.fill {
            pass.set_scissor_rect(fill.x, fill.y, fill.w, fill.h);
            pass.set_blend_constant(background);
            pass.draw(0..3, 0..1);
        }
        let Some(image) = steps.image_scissor else {
            return;
        };
        pass.set_scissor_rect(image.x, image.y, image.w, image.h);
        let backdrop = base.backdrop();
        if let Some(backdrop) = backdrop {
            pass.set_viewport(
                backdrop.x as f32,
                backdrop.y as f32,
                backdrop.w as f32,
                backdrop.h as f32,
                0.0,
                1.0,
            );
        }
        self.background_image_layer.draw(pass, bg_image_draw);
        if backdrop.is_some() {
            pass.set_viewport(
                0.0,
                0.0,
                self.viewport.w as f32,
                self.viewport.h as f32,
                0.0,
                1.0,
            );
        }
    }

    /// Draw one contiguous cell-instance subrange for a pane. A no-op for an
    /// empty range; sets the cell pipeline + instance buffer each time so it is
    /// safe to call after an image band switched the bound pipeline.
    fn draw_cell_range(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        bind_group: &wgpu::BindGroup,
        range: Range<u32>,
    ) {
        if range.is_empty() {
            return;
        }
        pass.set_pipeline(&self.cell.pipeline);
        pass.set_vertex_buffer(0, self.instance_buffer.slice(..));
        pass.set_bind_group(0, bind_group, &[]);
        pass.draw(0..6, range);
    }

    /// Upload this frame's images and build every pane's per-band image draw
    /// resources, returned paired with each pane id. Empty when no pane carries
    /// a kitty-graphics placement, so the common (image-free) path allocates
    /// nothing.
    fn build_frame_image_draws(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        layout: &[(PaneId, PaneRect)],
    ) -> Vec<(PaneId, [Vec<ImageDraw>; 3])> {
        if self.pane_images.is_empty() {
            return Vec::new();
        }
        self.image_layer.begin_frame();
        for pane_img in &self.pane_images {
            self.image_layer
                .upload_pane_images(device, queue, pane_img.pane, &pane_img.images);
        }
        let mut out = Vec::with_capacity(self.pane_images.len());
        for pane_img in &self.pane_images {
            let Some((_, rect)) = layout.iter().find(|(id, _)| *id == pane_img.pane) else {
                continue;
            };
            let draws = self.image_layer.build_pane_draws(
                device,
                queue,
                pane_img.pane,
                &pane_img.placements,
                &pane_img.images,
                *rect,
                self.pane_grid_padding(*rect),
                self.cell_size,
                self.viewport,
            );
            out.push((pane_img.pane, draws));
        }
        self.image_layer.evict();
        out
    }

    /// Re-upload either/both shared atlas textures if `font`'s mask or color
    /// atlas grew or changed since the last upload. Call this before
    /// [`Renderer::draw`] each frame (from `noa-app`, while still holding
    /// `font` mutably for `rebuild_cells`).
    ///
    /// The upload is shared across all renderers using the same
    /// [`crate::SharedGlyphAtlases`]. If either texture/view is recreated,
    /// this renderer refreshes any already-created pane bind groups; renderers
    /// that did not call `sync_atlas` still perform the same generation check
    /// in [`Renderer::draw_panes`] before drawing.
    pub fn sync_atlas(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, font: &mut FontGrid) {
        self.glyph_atlases.sync(device, queue, font);
        self.refresh_stale_pane_bind_groups(device);
    }

    fn full_viewport_rect(&self) -> PaneRect {
        PaneRect::new(0, 0, self.viewport.w, self.viewport.h)
    }

    fn ensure_pane_gpu_count(&mut self, device: &wgpu::Device, count: usize) {
        let atlas_views = self.glyph_atlases.views();
        while self.pane_gpu.len() < count {
            let uniform_buffer = self.cell.make_uniform_buffer(device);
            let bind_group = self.cell.make_bind_group(
                device,
                &uniform_buffer,
                atlas_views.mask.as_ref(),
                atlas_views.color.as_ref(),
            );
            self.pane_gpu.push(PaneGpuState {
                uniform_buffer,
                uploaded_uniforms: None,
                bind_group,
                atlas_set_id: atlas_views.atlas_id,
                atlas_texture_generation: atlas_views.texture_generation,
                bind_group_rebuilds: 1,
            });
        }
        self.refresh_stale_pane_bind_groups_with_views(device, &atlas_views);
    }

    /// Rebuild every stale pane bind group against the current mask + color
    /// atlas views. Called from both `sync_atlas` and `draw_panes`, so a
    /// renderer that did not perform the shared upload still refreshes before
    /// using a bind group that points at an old texture view.
    fn refresh_stale_pane_bind_groups(&mut self, device: &wgpu::Device) {
        let atlas_views = self.glyph_atlases.views();
        self.refresh_stale_pane_bind_groups_with_views(device, &atlas_views);
    }

    fn refresh_stale_pane_bind_groups_with_views(
        &mut self,
        device: &wgpu::Device,
        atlas_views: &crate::shared::SharedGlyphAtlasViews,
    ) {
        for pane in &mut self.pane_gpu {
            if pane.atlas_set_id == atlas_views.atlas_id
                && pane.atlas_texture_generation == atlas_views.texture_generation
            {
                continue;
            }
            pane.bind_group = self.cell.make_bind_group(
                device,
                &pane.uniform_buffer,
                atlas_views.mask.as_ref(),
                atlas_views.color.as_ref(),
            );
            pane.atlas_set_id = atlas_views.atlas_id;
            pane.atlas_texture_generation = atlas_views.texture_generation;
            pane.bind_group_rebuilds = pane.bind_group_rebuilds.saturating_add(1);
        }
    }

    fn upload_instances(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) {
        let mut fresh_buffer = false;
        if self.instances.len() > self.instance_capacity {
            self.instance_capacity = (self.instances.len() * 2).max(self.instance_capacity * 2);
            self.instance_buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("noa-instance-buffer"),
                size: (self.instance_capacity * std::mem::size_of::<CellInstance>()) as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            fresh_buffer = true;
        }
        if self.instances.is_empty() {
            self.instance_changes.clear();
            return;
        }
        if fresh_buffer {
            queue.write_buffer(
                &self.instance_buffer,
                0,
                bytemuck::cast_slice(&self.instances),
            );
            self.instance_changes.clear();
            return;
        }
        for range in self.instance_changes.take(self.instances.len()) {
            queue.write_buffer(
                &self.instance_buffer,
                (range.start * std::mem::size_of::<CellInstance>()) as u64,
                bytemuck::cast_slice(&self.instances[range]),
            );
        }
    }

    fn upload_uniforms(
        &mut self,
        queue: &wgpu::Queue,
        layout: &[(PaneId, PaneRect)],
        fx: Option<&SplitZoomFx>,
    ) {
        let (cell_w, cell_h) = self.cell_size;
        self.pixel_overlay_gpu = 0;
        let mut pixel_overlay_found = false;
        for (index, (pane, rect)) in layout.iter().enumerate() {
            if index >= self.pane_gpu.len() {
                continue;
            }
            let pane_alpha = zoom_fx_pane_alpha(fx, &self.overlays, *pane);
            if pane_alpha >= 1.0 && !pixel_overlay_found {
                self.pixel_overlay_gpu = index;
                pixel_overlay_found = true;
            }
            let uniforms = populate_pane_uniform(PaneUniformParams {
                pane_rect: *rect,
                window_size: self.viewport,
                grid_padding: self.pane_grid_padding(*rect),
                cell_size: CellSize {
                    w: cell_w,
                    h: cell_h,
                },
                bg_color: self.clear_color,
                blend_mode: self.blend_mode,
                pane_alpha,
            });
            let gpu = &mut self.pane_gpu[index];
            let unchanged = gpu.uploaded_uniforms.as_ref().is_some_and(|uploaded| {
                bytemuck::bytes_of(uploaded) == bytemuck::bytes_of(&uniforms)
            });
            if !unchanged {
                queue.write_buffer(&gpu.uniform_buffer, 0, bytemuck::bytes_of(&uniforms));
                gpu.uploaded_uniforms = Some(uniforms);
            }
        }
    }

    fn prepare_overlay_instances(&mut self, plan: &[DrawOp]) {
        let instances = &mut self.overlay_instances;
        instances.clear();
        self.divider_range = 0..0;
        self.focus_indicator_range = 0..0;
        self.overlay_frame_ranges.clear();

        for op in plan {
            match op {
                DrawOp::OverlayFrame {
                    backdrop,
                    header,
                    border,
                    focused,
                } => {
                    let start = (self.cell_instance_len + instances.len()) as u32;
                    instances.push(pixel_overlay_instance(
                        *backdrop,
                        self.overlay_backdrop_color,
                    ));
                    if let Some((rect, color)) = header {
                        let color = to_u8_color(surface_output_rgba(
                            rgba(*color),
                            self.target_format_is_srgb,
                        ));
                        instances.push(pixel_overlay_instance(
                            *rect,
                            [color[0], color[1], color[2], 255],
                        ));
                    }
                    let border_color = if *focused {
                        self.focus_indicator_color
                    } else {
                        self.divider_color
                    };
                    for rect in border {
                        instances.push(pixel_overlay_instance(*rect, border_color));
                    }
                    let end = (self.cell_instance_len + instances.len()) as u32;
                    self.overlay_frame_ranges.push(start..end);
                }
                DrawOp::Dividers { rects } => {
                    let start = (self.cell_instance_len + instances.len()) as u32;
                    for rect in rects {
                        instances.push(pixel_overlay_instance(*rect, self.divider_color));
                    }
                    let end = (self.cell_instance_len + instances.len()) as u32;
                    self.divider_range = start..end;
                }
                DrawOp::FocusIndicator { rects, .. } => {
                    let start = (self.cell_instance_len + instances.len()) as u32;
                    for rect in rects {
                        instances.push(pixel_overlay_instance(*rect, self.focus_indicator_color));
                    }
                    let end = (self.cell_instance_len + instances.len()) as u32;
                    self.focus_indicator_range = start..end;
                }
                DrawOp::Clear | DrawOp::PaneCells { .. } | DrawOp::ZoomUnderlay { .. } => {}
            }
        }
        self.instance_changes
            .patch(&mut self.instances, self.cell_instance_len, instances);
        self.instances
            .truncate(self.cell_instance_len + instances.len());
    }

    /// Draw a window-absolute overlay subrange (dividers / focus indicator).
    /// Sets the cell pipeline + instance buffer each time so it is safe to call
    /// after an image band switched the bound pipeline, and so it never relies
    /// on a prior `DrawOp` having left the cell pipeline bound (the pane may have
    /// emitted zero cell instances, or the last band drawn was an image band).
    fn draw_pixel_overlay_range(&self, pass: &mut wgpu::RenderPass<'_>, range: Range<u32>) {
        if range.is_empty() || self.viewport.w == 0 || self.viewport.h == 0 {
            return;
        }
        let Some(gpu) = self.pane_gpu.get(self.pixel_overlay_gpu) else {
            return;
        };
        pass.set_pipeline(&self.cell.pipeline);
        pass.set_vertex_buffer(0, self.instance_buffer.slice(..));
        pass.set_scissor_rect(0, 0, self.viewport.w, self.viewport.h);
        pass.set_bind_group(0, &gpu.bind_group, &[]);
        pass.draw(0..6, range);
    }

    /// Lifetime count of image-texture uploads, exposed for the headless test
    /// asserting an epoch bump forces a re-upload (and a repeat frame does not).
    pub fn image_texture_upload_count(&self) -> u64 {
        self.image_layer.upload_count()
    }

    /// Test-only window into the built instance list (AC-WP4-03, FM-16):
    /// lets unit tests compare the per-row-patched output against a full
    /// rebuild's output without needing a full draw/readback round trip.
    #[cfg(test)]
    fn instances_for_test(&self) -> &[CellInstance] {
        &self.instances
    }

    /// Test-only accessor for the cell/overlay instance boundary (FM-16).
    #[cfg(test)]
    fn cell_instance_len_for_test(&self) -> usize {
        self.cell_instance_len
    }
}

/// What a frame draws before any pane, decided once per frame from the
/// backdrop rect and the target size. The base clear, the backdrop fill, the
/// background image and every [`DrawOp::ZoomUnderlay`] all follow this one
/// decision, so an underlay restores exactly the base's pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FrameBase {
    /// No backdrop rect: the whole target is cleared to the background and
    /// the background image spans it.
    Opaque,
    /// A backdrop rect, clipped to the target: transparent clear, then the
    /// background fill and image confined to this rect.
    Backdrop(PaneRect),
    /// A backdrop rect lying entirely outside the target: transparent clear,
    /// no fill; the background image spans the whole target.
    Transparent,
}

/// How [`DrawOp::ZoomUnderlay`] replays a [`FrameBase`] over one rect.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct UnderlaySteps {
    /// The rect is first overwritten with transparent (`true`) or with the
    /// background color (`false`), as the base clear did.
    clear_transparent: bool,
    /// Then the background fill over this part of it (the backdrop's share).
    fill: Option<PaneRect>,
    /// Then the background image, scissored to this part of it.
    image_scissor: Option<PaneRect>,
}

impl FrameBase {
    fn resolve(backdrop_rect: Option<PaneRect>, viewport: PixelSize) -> Self {
        let Some(rect) = backdrop_rect else {
            return Self::Opaque;
        };
        let w = rect.w.min(viewport.w.saturating_sub(rect.x));
        let h = rect.h.min(viewport.h.saturating_sub(rect.y));
        if w > 0 && h > 0 {
            Self::Backdrop(PaneRect::new(rect.x, rect.y, w, h))
        } else {
            Self::Transparent
        }
    }

    /// The visible backdrop the fill and the background image are confined to.
    fn backdrop(self) -> Option<PaneRect> {
        match self {
            Self::Backdrop(rect) => Some(rect),
            Self::Opaque | Self::Transparent => None,
        }
    }

    /// Whether the frame clears to transparent rather than the background.
    fn clears_transparent(self) -> bool {
        !matches!(self, Self::Opaque)
    }

    fn underlay_steps(self, rect: PaneRect) -> UnderlaySteps {
        let non_empty = |r: PaneRect| (r.w > 0 && r.h > 0).then_some(r);
        match self {
            Self::Opaque => UnderlaySteps {
                clear_transparent: false,
                fill: None,
                image_scissor: non_empty(rect),
            },
            Self::Backdrop(backdrop) => {
                let inside = non_empty(rect.intersect(backdrop));
                UnderlaySteps {
                    clear_transparent: true,
                    fill: inside,
                    image_scissor: inside,
                }
            }
            Self::Transparent => UnderlaySteps {
                clear_transparent: true,
                fill: None,
                image_scissor: non_empty(rect),
            },
        }
    }
}

mod cell;
mod color;
mod cursor;
mod overlay;
#[cfg(test)]
mod tests;

use cell::*;
use color::*;
use cursor::*;
use overlay::*;
pub use overlay::{
    ConfirmDialogLayout, PaletteLayout, command_palette_layout, command_palette_legend,
    confirm_dialog_layout, search_prompt_caret_col,
};
pub use overlay::{copy_mode_badge_inks, copy_mode_badge_text, zoom_badge_text};
