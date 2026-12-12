//! `noa-render` — wgpu instanced-cell renderer (GPU-facing, but NOT
//! windowing: it receives an already-created [`wgpu::Device`] / [`wgpu::Queue`]
//! / surface texture format from `noa-app`, and never creates a
//! [`wgpu::Surface`] or touches `winit`).
//!
//! Ghostty analog: `renderer/generic.zig` + `Metal.zig`.

mod background_image;
mod blit;
mod draw_plan;
mod image_layer;
mod instance;
mod pipeline;
mod renderer;
mod segment;
mod shared;
mod snapshot;
mod theme;

pub use background_image::{
    BackgroundImage, BackgroundImageFit, BackgroundImagePlacement, BackgroundImagePosition,
    background_image_dest_rect, background_image_placement,
};
pub use blit::{
    BlitPipeline, CardPipeline, CardStyle, CardTexturePlacement, CardTilePlacement,
    OverviewThumbnailResources,
};
pub use draw_plan::{
    DrawOp, OverlayGroup, PaneId, PaneRect, SplitZoomFx, build_draw_plan, build_draw_plan_at_scale,
    build_draw_plan_with_overlays, build_draw_plan_with_zoom_fx,
};
pub use image_layer::{ImageBand, Z_BG_THRESHOLD, classify_band, resolve_image_quad};
pub use instance::{BlendMode, CellInstance, PaneUniformParams, Uniforms, populate_pane_uniform};
pub use renderer::{
    ConfirmDialogLayout, PaletteLayout, PaneFrame, Renderer, command_palette_layout,
    command_palette_legend, confirm_dialog_layout, paint_startup_frame,
    renderer_construction_count, search_prompt_caret_col,
};
pub use renderer::{copy_mode_badge_inks, copy_mode_badge_text, zoom_badge_text};
pub use shared::{GlyphAtlasCache, PipelineCache, SharedGlyphAtlases, SharedPipelines};
pub use snapshot::{
    CommandPaletteSnapshot, ConfirmDialogSnapshot, FrameSnapshot, FrameSnapshotRecycle, HoverLink,
    ImagePlacementSnapshot, PaletteRow, Preedit, SnapshotImage, ZoomBadge,
};
pub use theme::ensure_minimum_contrast;
pub use theme::{
    BRAND_ACCENT, CursorAppearance, OVERLAY_TEXT_MIN_CONTRAST, OverlayStyle, Theme,
    UI_ACCENT_MIN_CONTRAST, accent_on, blend, contrast_ratio, overlay_surface_alpha,
    set_overlay_surface_alpha, text_on,
};
