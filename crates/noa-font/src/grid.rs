//! `FontGrid`: the glyph cache tying discovery, rasterization and atlas
//! packing together behind a per-`char` cache.

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use etagere::AllocId;
use swash::FontRef;
use swash::scale::ScaleContext;
use unicode_properties::emoji::{EmojiStatus, UnicodeEmoji};
use unicode_width::UnicodeWidthChar;

use crate::atlas::Atlas;
use crate::boxdraw::{self, is_builtin_glyph};
use crate::face::{
    FontStack, FontStyle, Metrics, cascade_fallback_face, cjk_fallback_face_for, load_font_stack,
};
use crate::raster::{GlyphSynthesis, RasterFace, RasterizedGlyph, rasterize_with_variations};
use crate::shape::{self, FaceId, ShapeCell, ShapeRunEntry, ShapedGlyph, StyleKey};
use crate::{FontConfig, FontError, GlyphInfo, GlyphKey};

#[cfg(test)]
#[path = "test_font.rs"]
mod test_font;

/// Initial atlas dimensions. These are floors, not caps: the atlas grows on
/// demand (doubling — see `atlas.rs`) when glyph pressure exceeds them, up to
/// `MAX_ATLAS_DIM`. They start below a fixed 1024² because the GPU-side atlas
/// texture (`noa-render`) is committed eagerly at the atlas's current size the
/// moment the renderer initializes, while the CPU pixel buffer is only lazily
/// faulted (zero-page `vec![0u8; …]`). A fresh/idle terminal touches a small
/// mask working set and frequently *zero* color glyphs, so an eager 1024²
/// color texture is 4 MiB of committed GPU memory sitting unused. The mask
/// starts at 512² (an ASCII + box-drawing working set fits without a grow, so
/// bulk-ASCII throughput sees no extra reallocation) and the color atlas at
/// 256² (256 KiB); both grow back the moment a session's glyph set demands it.
const MASK_ATLAS_INIT_DIM: u32 = 512;
const COLOR_ATLAS_INIT_DIM: u32 = 256;
const MASK_BYTES_PER_PX: u32 = 1;
const COLOR_BYTES_PER_PX: u32 = 4;

/// Cap on the number of memoized shape runs (REQ-SHAPE-5). Past the cap,
/// `shape_run` evicts the least-recently-used entry before inserting a new
/// one (LRU), mirroring the glyph atlas's own eviction policy.
const SHAPE_CACHE_CAP: usize = 8192;
static NEXT_ATLAS_IDENTITY: AtomicU64 = AtomicU64::new(1);

fn next_atlas_identity() -> u64 {
    NEXT_ATLAS_IDENTITY.fetch_add(1, Ordering::Relaxed)
}

/// Precompute [`shape::config_digest`] for the four style combinations —
/// see `FontGrid::cfg_digests`.
fn cfg_digests(cfg: &FontConfig) -> [u64; 4] {
    let digest = |bold: bool, italic: bool| shape::config_digest(cfg, StyleKey { bold, italic });
    [
        digest(false, false),
        digest(true, false),
        digest(false, true),
        digest(true, true),
    ]
}

/// Which of the two atlases a packed glyph lives in — so eviction only frees
/// space from the atlas that is actually full.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum AtlasKind {
    Mask,
    Color,
}

/// Which cache map + key owns a packed atlas region, so eviction can drop the
/// now-stale [`GlyphInfo`] when it reclaims the region's space.
#[derive(Clone, Copy, Debug)]
enum SlotOwner {
    Char(GlyphKey),
    Shaped(ShapedGlyphKey),
}

/// One live atlas allocation, tracked for LRU eviction. `alloc` is the
/// etagere handle used to free the region; `last_used` is the access clock
/// stamp (smallest = least-recently-used).
struct AtlasSlot {
    kind: AtlasKind,
    alloc: AllocId,
    owner: SlotOwner,
    last_used: u64,
}

/// A cached glyph plus, when it occupies atlas space, the id of its
/// [`AtlasSlot`]. Zero-sized glyphs (nothing to draw) carry `slot: None`.
#[derive(Clone, Copy)]
struct Cached {
    info: GlyphInfo,
    slot: Option<u32>,
}

/// Cache key for the shaped-glyph raster path ([`FontGrid::raster_shaped`]):
/// a rasterized glyph identified by face + glyph id + style (style matters
/// because it selects both the variation coords and the synthetic-style
/// transform) + cluster scale + `span` (the cell width the glyph is fit to — see
/// [`FontGrid::raster_shaped`]'s doc comment; two source cells of different
/// width must never collide on the same cached, possibly fit-scaled, glyph).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct ShapedGlyphKey {
    face_id: FaceId,
    glyph_id: u16,
    style: StyleKey,
    span: u8,
    scale_bits: u32,
}

/// Multiply-rotate hasher for [`ShapedGlyphKey`], looked up per glyph of every
/// dirty row. Keys come from the fonts' own bounded glyph sets rather than
/// directly from terminal output, so this cache doesn't need SipHash's keying.
#[derive(Default)]
struct GlyphKeyHasher(u64);

impl GlyphKeyHasher {
    fn add(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

impl Hasher for GlyphKeyHasher {
    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.add(u64::from(byte));
        }
    }

    fn write_u8(&mut self, word: u8) {
        self.add(u64::from(word));
    }

    fn write_u16(&mut self, word: u16) {
        self.add(u64::from(word));
    }

    fn write_u32(&mut self, word: u32) {
        self.add(u64::from(word));
    }

    fn finish(&self) -> u64 {
        // The multiply leaves the low bits weak, and the table indexes by them.
        self.0.rotate_left(26)
    }
}

/// Owns the font bytes, a swash scale context, cell metrics, the two glyph
/// atlases (R8 mask + RGBA8 color) and the per-`char` glyph cache.
///
/// Two independent atlases (WP1, REQ-EMOJI-2/3): non-color glyphs pack into
/// the R8 `mask_atlas` as before; color-bitmap glyphs (emoji) pack into the
/// RGBA8 `color_atlas` and are sampled as passthrough by the renderer
/// (`GlyphInfo.color = true`). Each atlas tracks its own generation counter
/// so the renderer can sync them independently.
pub struct FontGrid {
    /// Owned font bytes; `FontRef` borrows from here (kept for its lifetime).
    font_stack: FontStack,
    ctx: ScaleContext,
    metrics: Metrics,
    mask_atlas: Atlas,
    color_atlas: Atlas,
    /// Stable identity for this pair of atlas buffers. Atlas generation values
    /// restart at zero when a `FontGrid` is rebuilt; renderers use this id to
    /// distinguish a brand-new empty atlas from an already-uploaded old one.
    atlas_identity: u64,
    cache: HashMap<GlyphKey, Cached>,
    px_size: f32,
    /// The config this grid was built with (WP0); `shape_run`/`raster_shaped`
    /// read features/variations/synthetic-style from here (WP2) so callers
    /// don't have to pass it on every call.
    font_cfg: FontConfig,
    /// Per-run shape cache (REQ-SHAPE-5): memoizes `shape_run` so an
    /// unchanged run doesn't re-invoke `rustybuzz` every frame. LRU-evicted
    /// at `SHAPE_CACHE_CAP` (`last_used` = access clock stamp).
    shape_cache: HashMap<u64, Vec<ShapeRunEntry>>,
    shape_plans: shape::ShapePlans,
    shape_cache_len: usize,
    shape_cache_hits: u64,
    /// [`shape::config_digest`] per style, precomputed once (the config is
    /// immutable for this grid's lifetime) so the shape_run hot path hashes
    /// no strings. Indexed `bold as usize | (italic as usize) << 1`.
    cfg_digests: [u64; 4],
    /// Cache for the shaped-glyph raster path, keyed by (face, glyph id,
    /// style) rather than by `char` (`cache` above stays the char-keyed path
    /// for `get_or_raster`).
    raster_shaped_cache: HashMap<ShapedGlyphKey, Cached, BuildHasherDefault<GlyphKeyHasher>>,
    /// Live atlas allocations for LRU eviction, indexed by slot id. When an
    /// atlas is full and cannot grow, the least-recently-used slot of the
    /// same [`AtlasKind`] is freed and its owning cache entry dropped.
    slots: Vec<Option<AtlasSlot>>,
    /// Vacant entries of `slots`, reused before it grows.
    free_slot_ids: Vec<u32>,
    /// Monotonic access clock; every cache read/insert stamps `last_used`.
    clock: u64,
    /// Monotonic counter bumped whenever an atlas slot is evicted. Renderer
    /// row caches hold concrete atlas coordinates, so eviction is a semantic
    /// invalidation even if the CPU atlas dimensions did not change.
    atlas_eviction_generation: u64,
    /// Codepoints the static stack could not map and neither the lazy curated
    /// CJK list ([`cjk_fallback_face_for`]) nor the macOS CoreText cascade
    /// ([`cascade_fallback_face`]) could resolve to a real font either. Cached
    /// so a genuinely-uncovered glyph is probed once, not on every
    /// segmentation pass, and never re-runs the (relatively costly) resolution.
    cascade_misses: HashSet<char>,
    /// Memoizes `resolve_glyph_for_style`'s successful `(font_index,
    /// glyph_id)` result per `(char, style)` (tab-switch reveal perf:
    /// `resolve_face_for_style` runs once per CELL, every row, on every full
    /// pane rebuild — segmentation needs the face boundary before the shape
    /// cache is ever consulted, so a warm shape cache does not save this
    /// work). Without this, every cell re-scans the whole font stack,
    /// reconstructing a `FontRef` and re-walking its cmap per candidate face,
    /// for a `(char, style)` mapping that is invariant for the grid's
    /// lifetime. Safe to cache permanently, never invalidated: a later
    /// dynamic-fallback face is only ever APPENDED to the stack
    /// (`try_dynamic_fallback`/`push_dynamic_fallback`), so it can never
    /// change which face an already-resolved `(char, style)` hit earlier in
    /// the stack. Only successful resolutions are cached, mirroring
    /// `cascade_misses`'s reciprocal permanent cache for failures.
    resolved_glyph_cache: HashMap<(char, StyleKey), (usize, u16)>,
    /// Presentation resolution is also on the per-cell segmentation path.
    resolved_presentation_cache: HashMap<(ShapeCell, bool), FaceId>,
    /// Direct table in front of `resolve_face_for_cluster` for lone ASCII, per
    /// [`style_index`]: most cells of most rows, and this path runs per cell. As
    /// with `resolved_glyph_cache`, only successful resolutions land here and
    /// they never go stale.
    ascii_faces: Box<[[Option<FaceId>; 128]; 4]>,
}

fn style_index(style: StyleKey) -> usize {
    style.bold as usize | (style.italic as usize) << 1
}

impl FontGrid {
    /// Discover a monospace system font and build a grid at `px_size` ppem.
    ///
    /// `font_cfg` carries the configured family stack, features, variations
    /// etc. (see [`FontConfig`]); WP0 threads it through the constructor so
    /// later WPs can consume it for real without re-breaking this signature.
    pub fn new(px_size: f32, font_cfg: FontConfig) -> Result<Self, FontError> {
        let font_stack = load_font_stack(&font_cfg)?;
        Self::with_stack(font_stack, px_size, font_cfg)
    }

    /// Build a grid from an already-discovered [`FontStack`]. System font
    /// discovery is the expensive part of [`FontGrid::new`] and the stack is
    /// `Send` (unlike the grid, whose shape cache is `Rc`-based), so callers
    /// can run [`load_font_stack`] on a worker thread and finish construction
    /// cheaply on their own thread. `font_cfg` must be the config the stack
    /// was discovered with.
    pub fn with_stack(
        font_stack: FontStack,
        px_size: f32,
        font_cfg: FontConfig,
    ) -> Result<Self, FontError> {
        let metrics = {
            let font = font_stack.primary().font_ref()?;
            Metrics::compute(font, px_size)
        };
        let style_cfg_digests = cfg_digests(&font_cfg);
        Ok(Self {
            font_stack,
            ctx: ScaleContext::new(),
            metrics,
            mask_atlas: Atlas::new(MASK_ATLAS_INIT_DIM, MASK_ATLAS_INIT_DIM, MASK_BYTES_PER_PX),
            color_atlas: Atlas::new(
                COLOR_ATLAS_INIT_DIM,
                COLOR_ATLAS_INIT_DIM,
                COLOR_BYTES_PER_PX,
            ),
            atlas_identity: next_atlas_identity(),
            cache: HashMap::new(),
            px_size,
            font_cfg,
            shape_cache: HashMap::new(),
            shape_plans: shape::ShapePlans::default(),
            shape_cache_len: 0,
            shape_cache_hits: 0,
            cfg_digests: style_cfg_digests,
            raster_shaped_cache: HashMap::default(),
            slots: Vec::new(),
            free_slot_ids: Vec::new(),
            clock: 0,
            atlas_eviction_generation: 0,
            cascade_misses: HashSet::new(),
            resolved_glyph_cache: HashMap::new(),
            resolved_presentation_cache: HashMap::new(),
            ascii_faces: Box::new([[None; 128]; 4]),
        })
    }

    /// Build a grid whose glyph atlases are pinned to a tiny, non-growing
    /// `dim` x `dim` size. This is public only so renderer tests in this
    /// workspace can force atlas eviction deterministically.
    #[doc(hidden)]
    pub fn new_with_capped_atlas_for_tests(
        px_size: f32,
        font_cfg: FontConfig,
        dim: u32,
    ) -> Result<Self, FontError> {
        let font_stack = load_font_stack(&font_cfg)?;
        let metrics = {
            let font = font_stack.primary().font_ref()?;
            Metrics::compute(font, px_size)
        };
        let style_cfg_digests = cfg_digests(&font_cfg);
        Ok(Self {
            font_stack,
            ctx: ScaleContext::new(),
            metrics,
            mask_atlas: Atlas::with_max_dim(dim, dim, MASK_BYTES_PER_PX, dim),
            color_atlas: Atlas::with_max_dim(dim, dim, COLOR_BYTES_PER_PX, dim),
            atlas_identity: next_atlas_identity(),
            cache: HashMap::new(),
            px_size,
            font_cfg,
            shape_cache: HashMap::new(),
            shape_plans: shape::ShapePlans::default(),
            shape_cache_len: 0,
            shape_cache_hits: 0,
            cfg_digests: style_cfg_digests,
            raster_shaped_cache: HashMap::default(),
            slots: Vec::new(),
            free_slot_ids: Vec::new(),
            clock: 0,
            atlas_eviction_generation: 0,
            cascade_misses: HashSet::new(),
            resolved_glyph_cache: HashMap::new(),
            resolved_presentation_cache: HashMap::new(),
            ascii_faces: Box::new([[None; 128]; 4]),
        })
    }

    /// Look up a glyph, rasterizing and packing it into the appropriate atlas
    /// (mask or color) on a miss.
    ///
    /// If the atlas cannot grow enough to fit a glyph, the returned zero-sized
    /// rect is not cached so a future larger atlas can make the glyph visible.
    pub fn get_or_raster(&mut self, ch: char) -> GlyphInfo {
        let key = GlyphKey { ch };
        if let Some(cached) = self.cache.get(&key).copied() {
            self.touch(cached.slot);
            return cached.info;
        }

        // Box-drawing / block / Powerline codepoints are drawn by noa itself at
        // exact cell dimensions (so lines join across cells) rather than looked
        // up in a font — see the `boxdraw` module.
        if is_builtin_glyph(ch) {
            let glyph = builtin_rasterized(ch, &self.metrics);
            return self.store_and_cache(&glyph, SlotOwner::Char(key));
        }

        let (font_index, glyph_id) = self.resolve_glyph(ch);

        // Borrow only `font_stack` data so `self.ctx` stays mutably borrowable.
        // Bytes were validated in `new`, so parsing here cannot fail.
        let font_data = &self.font_stack.faces()[font_index];
        let font = FontRef::from_index(&font_data.bytes, font_data.index)
            .expect("font bytes validated at construction");
        let synthesis = GlyphSynthesis {
            embolden: false,
            shear: false,
            thicken: self.font_cfg.thicken,
            thicken_strength: self.font_cfg.thicken_strength,
        };
        // DEC-1: deliberate deviation from Ghostty. Ghostty fits only its
        // generated Nerd Font/Powerline icon codepoints to the cell span and
        // lets every other glyph overflow. noa instead offers every glyph its
        // allotted span as `fit_width`, so a fallback-font glyph whose natural
        // advance overshoots the cell (e.g. `①` and other East-Asian-Ambiguous
        // symbols some macOS fallback fonts size ~2 cells wide) is downscaled
        // to fit instead of overlapping its neighbor. `rasterize_with_variations`
        // only shrinks when `advance > fit * 1.1`, so glyphs that already fit
        // (ordinary Latin, in-width CJK) are untouched — same natural raster.
        let fit_width = Some(f32::from(span_for_char(ch)) * self.metrics.cell_w);
        let glyph = rasterize_with_variations(
            &mut self.ctx,
            RasterFace {
                font,
                scaler_id: scaler_id(font_index),
            },
            glyph_id,
            self.px_size,
            &[],
            synthesis,
            fit_width,
        );

        let glyph = self.fit_color_to_cell(
            font_index,
            glyph_id,
            StyleKey::default(),
            span_for_char(ch),
            glyph,
        );

        self.store_and_cache(&glyph, SlotOwner::Char(key))
    }

    /// Resolve which face in the font stack a codepoint maps to (the first
    /// face whose cmap contains it). Used for render-side run segmentation
    /// (REQ-SHAPE-6) and internally by [`FontGrid::shape_run`] to pick which
    /// face to shape a run against — a run is guaranteed single-face by the
    /// caller (segmentation breaks at face boundaries).
    ///
    /// Takes `&mut self` because a codepoint the curated stack cannot map may
    /// pull a system fallback face into the stack on demand (macOS CoreText
    /// cascade — see [`FontGrid::resolve_glyph_for_style`]).
    pub fn resolve_face(&mut self, ch: char) -> FaceId {
        self.resolve_face_for_style(ch, StyleKey::default())
    }

    /// Resolve a codepoint using the style-specific face stack. Native
    /// bold/italic faces are tried first when available; otherwise the regular
    /// face stays first and synthetic style remains eligible during raster.
    pub fn resolve_face_for_style(&mut self, ch: char, style: StyleKey) -> FaceId {
        self.resolve_face_for_cluster(ch, &[], style)
    }

    /// Resolve presentation for the whole cell, so VS16/keycaps do not get
    /// trapped in a primary font that only covers the monochrome base.
    pub fn resolve_face_for_cluster(
        &mut self,
        ch: char,
        combining: &[char],
        style: StyleKey,
    ) -> FaceId {
        if ch.is_ascii() && combining.is_empty() {
            let (styles, code) = (style_index(style), ch as usize);
            if let Some(face) = self.ascii_faces[styles][code] {
                return face;
            }
            let face = self.resolve_face_uncached(ch, combining, style);
            if self.resolved_glyph_cache.contains_key(&(ch, style)) {
                self.ascii_faces[styles][code] = Some(face);
            }
            return face;
        }
        self.resolve_face_uncached(ch, combining, style)
    }

    fn resolve_face_uncached(&mut self, ch: char, combining: &[char], style: StyleKey) -> FaceId {
        if is_builtin_glyph(ch) {
            return FaceId::BUILTIN;
        }
        let selector = combining
            .iter()
            .find(|&&c| matches!(c, '\u{fe0e}' | '\u{fe0f}'));
        let wants_color = match selector {
            Some('\u{fe0e}') => false,
            Some('\u{fe0f}') => true,
            _ => {
                matches!(
                    ch.emoji_status(),
                    EmojiStatus::EmojiPresentation
                        | EmojiStatus::EmojiPresentationAndModifierBase
                        | EmojiStatus::EmojiPresentationAndEmojiComponent
                        | EmojiStatus::EmojiPresentationAndModifierAndEmojiComponent
                ) || (matches!(ch, '#' | '*' | '0'..='9') && combining.contains(&'\u{20e3}'))
            }
        };
        let presentation = (wants_color || selector == Some(&'\u{fe0e}')).then(|| {
            (
                ShapeCell {
                    ch,
                    combining: combining.to_vec(),
                    style,
                },
                wants_color,
            )
        });
        if let Some(key) = presentation.as_ref() {
            if let Some(&face) = self.resolved_presentation_cache.get(key) {
                return face;
            }
            let font_style = FontStyle::from_bold_italic(style.bold, style.italic);
            let candidates = self.font_stack.face_indices_for_style(font_style).to_vec();
            for index in candidates {
                if self.face_matches_presentation(index, &key.0, wants_color) {
                    let face = FaceId(index as u16);
                    self.cache_presentation(key.clone(), face);
                    return face;
                }
            }
        }
        let (index, glyph) = self.resolve_glyph_for_style(ch, style);
        let face = FaceId(index as u16);
        if glyph != 0
            && let Some(key) = presentation
        {
            self.cache_presentation(key, face);
        }
        face
    }

    fn cache_presentation(&mut self, key: (ShapeCell, bool), face: FaceId) {
        // Cluster text has more combinations than base codepoints; keep the
        // memoized presentation choices within the same budget as shape runs.
        if self.resolved_presentation_cache.len() >= SHAPE_CACHE_CAP {
            self.resolved_presentation_cache.clear();
        }
        self.resolved_presentation_cache.insert(key, face);
    }

    fn face_matches_presentation(&mut self, index: usize, cell: &ShapeCell, color: bool) -> bool {
        let data = &self.font_stack.faces()[index];
        let font = data.font_ref().expect("validated font");
        if font.charmap().map(cell.ch) == 0 {
            return false;
        }
        // Missing color tables can rule color out, but their presence says
        // nothing about this glyph. Mixed faces need the actual shaped output.
        if font.color_strikes().next().is_none() && font.color_palettes().next().is_none() {
            return !color;
        }
        let coords = shape::variation_coords_for(&self.font_cfg, cell.style);
        let cfg_digest = self.cfg_digest_for(cell.style);
        let glyphs = shape::shape_with_rustybuzz(
            self.font_stack.hb_face(index, &coords),
            FaceId(index as u16),
            self.px_size,
            std::slice::from_ref(cell),
            (&self.font_cfg, cfg_digest),
            &mut self.shape_plans,
        );
        let font = self.font_stack.faces()[index]
            .font_ref()
            .expect("validated font");
        let style = FontStyle::from_bold_italic(cell.style.bold, cell.style.italic);
        let synthesis = synthesis_for(
            &self.font_cfg,
            cell.style,
            self.font_stack.is_native_style_face(index, style),
        );
        let mut visible = false;
        for glyph in glyphs {
            if glyph.glyph_id == 0 {
                return false;
            }
            let raster = rasterize_with_variations(
                &mut self.ctx,
                RasterFace {
                    font,
                    scaler_id: scaler_id(index),
                },
                glyph.glyph_id,
                self.px_size,
                &coords,
                synthesis,
                None,
            );
            if raster.width == 0 || raster.height == 0 {
                continue;
            }
            if raster.color != color {
                return false;
            }
            visible = true;
        }
        visible
    }

    fn resolve_glyph(&mut self, ch: char) -> (usize, u16) {
        if is_builtin_glyph(ch) {
            return self.resolve_glyph_for_style(ch, StyleKey::default());
        }
        let index = self.resolve_face(ch).0 as usize;
        let font = self.font_stack.faces()[index]
            .font_ref()
            .expect("validated font");
        (index, font.charmap().map(ch))
    }

    fn resolve_glyph_for_style(&mut self, ch: char, style: StyleKey) -> (usize, u16) {
        let cache_key = (ch, style);
        if let Some(&hit) = self.resolved_glyph_cache.get(&cache_key) {
            return hit;
        }
        let font_style = FontStyle::from_bold_italic(style.bold, style.italic);
        if let Some(hit) = self.lookup_glyph_in_stack(ch, font_style) {
            self.resolved_glyph_cache.insert(cache_key, hit);
            return hit;
        }
        // The curated stack (primary + emoji/Nerd fallbacks, plus any face an
        // earlier dynamic-fallback hit already pulled in) has no glyph for
        // `ch`. Pull in a fallback lazily (curated CJK list first, then the
        // macOS system cascade) once, then retry the lookup.
        if self.try_dynamic_fallback(ch)
            && let Some(hit) = self.lookup_glyph_in_stack(ch, font_style)
        {
            self.resolved_glyph_cache.insert(cache_key, hit);
            return hit;
        }
        (0, 0)
    }

    /// First face in `font_style`'s stack whose cmap contains `ch`, if any.
    fn lookup_glyph_in_stack(&self, ch: char, font_style: FontStyle) -> Option<(usize, u16)> {
        for &font_index in self.font_stack.face_indices_for_style(font_style) {
            let font_data = &self.font_stack.faces()[font_index];
            let font = FontRef::from_index(&font_data.bytes, font_data.index)
                .expect("font bytes validated at construction");
            let glyph_id = font.charmap().map(ch);
            if glyph_id != 0 {
                return Some((font_index, glyph_id));
            }
        }
        None
    }

    /// Pull a fallback face covering `ch` into the stack on demand: the curated
    /// CJK priority list first ([`cjk_fallback_face_for`] — lazily mapping only
    /// the one CJK font that covers `ch`, in the same priority order the eager
    /// stack used), then the macOS CoreText system cascade
    /// ([`cascade_fallback_face`]) for anything CJK doesn't cover. Returns
    /// whether a new face was added (so the caller retries the lookup).
    /// Negative results are cached in `cascade_misses` so a genuinely uncovered
    /// codepoint is resolved once, not on every segmentation pass.
    fn try_dynamic_fallback(&mut self, ch: char) -> bool {
        if self.cascade_misses.contains(&ch) {
            return false;
        }
        // `FaceId` is a u16 index into the stack, with `u16::MAX` reserved for
        // `FaceId::BUILTIN`; never let the stack grow past what it can address.
        if self.font_stack.faces().len() >= u16::MAX as usize - 1 {
            self.cascade_misses.insert(ch);
            return false;
        }
        // Both resolvers guarantee the returned face maps `ch`, so the caller's
        // retry is guaranteed to find it.
        match cjk_fallback_face_for(ch).or_else(|| cascade_fallback_face(ch)) {
            Some(face) => {
                self.font_stack.push_dynamic_fallback(face);
                true
            }
            None => {
                self.cascade_misses.insert(ch);
                false
            }
        }
    }

    #[cfg(test)]
    fn has_glyph(&mut self, ch: char) -> bool {
        self.resolve_glyph(ch).1 != 0
    }

    /// The variation-axis coordinates for `style`, read from this grid's
    /// `FontConfig`. Shared by [`FontGrid::shape_run`] and
    /// [`FontGrid::raster_shaped`] (D1 invariant — see
    /// `docs/specs/rendering-improvements.md` WP2) so rustybuzz and swash
    /// can never independently derive/convert variation coords and drift
    /// apart.
    pub fn variation_coords(&self, style: StyleKey) -> Vec<(u32, f32)> {
        shape::variation_coords_for(&self.font_cfg, style)
    }

    /// Shape one already-segmented, single-face-resolvable run (segmentation
    /// happens render-side, before calling this — a run is guaranteed
    /// single-face by the caller). Internally memoized (REQ-SHAPE-5): an
    /// unchanged run on a later call is a cache hit and returns a clone of
    /// the cached `Rc` (refcount bump only, no glyph list deep copy) and
    /// does not re-invoke `rustybuzz`.
    pub fn shape_run(&mut self, cells: &[ShapeCell]) -> Rc<[ShapedGlyph]> {
        let Some(first) = cells.first() else {
            return Rc::from([]);
        };
        let style = first.style;
        let cfg_digest = self.cfg_digest_for(style);
        let hash = shape::shape_run_hash(cells, style, cfg_digest);
        let now = self.tick();
        if let Some(bucket) = self.shape_cache.get_mut(&hash)
            && let Some(entry) = bucket.iter_mut().find(|entry| {
                entry.style == style
                    && entry.cfg_digest == cfg_digest
                    && shape::run_matches(&entry.text, cells)
            })
        {
            entry.last_used = now;
            self.shape_cache_hits += 1;
            return Rc::clone(&entry.glyphs);
        }

        // Builtin runs (box-drawing/block/Powerline) bypass rustybuzz entirely:
        // one glyph per cell, anchored 1:1, its codepoint carried in `glyph_id`
        // (all builtin codepoints fit in `u16`) for `raster_shaped` to draw.
        // Segmentation guarantees the whole run is builtin (all cells share
        // `FaceId::BUILTIN`).
        if self.resolve_face_for_cluster(first.ch, &first.combining, style) == FaceId::BUILTIN {
            let x_advance = self.metrics.cell_w.round() as i32;
            let glyphs: Vec<ShapedGlyph> = cells
                .iter()
                .enumerate()
                .map(|(idx, cell)| ShapedGlyph {
                    glyph_id: cell.ch as u16,
                    face_id: FaceId::BUILTIN,
                    x_advance,
                    x_offset: 0,
                    y_offset: 0,
                    cluster: idx as u32,
                })
                .collect();
            return self.insert_shape_run(hash, cells, style, cfg_digest, glyphs, now);
        }

        let face_id = self.resolve_face_for_cluster(first.ch, &first.combining, style);
        let variation_coords = self.variation_coords(style);
        let glyphs = shape::shape_with_rustybuzz(
            self.font_stack
                .hb_face(face_id.0 as usize, &variation_coords),
            face_id,
            self.px_size,
            cells,
            (&self.font_cfg, cfg_digest),
            &mut self.shape_plans,
        );

        self.insert_shape_run(hash, cells, style, cfg_digest, glyphs, now)
    }

    fn cfg_digest_for(&self, style: StyleKey) -> u64 {
        self.cfg_digests[style_index(style)]
    }

    /// Insert a shaped run into the memo cache (owned key text is built here,
    /// on the miss path only), enforcing the LRU cap. `glyphs` is converted
    /// to an `Rc` once, here, at the miss path; the same `Rc` is stored in
    /// the cache entry and returned to the caller, so the first caller after
    /// a miss gets the glyph list for free (no extra clone).
    fn insert_shape_run(
        &mut self,
        hash: u64,
        cells: &[ShapeCell],
        style: StyleKey,
        cfg_digest: u64,
        glyphs: Vec<ShapedGlyph>,
        now: u64,
    ) -> Rc<[ShapedGlyph]> {
        if self.shape_cache_len >= SHAPE_CACHE_CAP {
            self.evict_lru_shape_runs();
        }
        let text = cells
            .iter()
            .map(|cell| (cell.ch, cell.combining.clone()))
            .collect();
        let glyphs: Rc<[ShapedGlyph]> = Rc::from(glyphs);
        self.shape_cache
            .entry(hash)
            .or_default()
            .push(ShapeRunEntry {
                text,
                style,
                cfg_digest,
                glyphs: Rc::clone(&glyphs),
                last_used: now,
            });
        self.shape_cache_len += 1;
        glyphs
    }

    /// Number of `shape_run` calls served from the shape cache (REQ-SHAPE-5
    /// / AC-WP2-05).
    pub fn shape_cache_hits(&self) -> u64 {
        self.shape_cache_hits
    }

    /// Raster by (face, glyph_id) — the shaped-glyph raster path, used
    /// instead of the char-keyed [`FontGrid::get_or_raster`] for any cell
    /// that went through [`FontGrid::shape_run`]. Applies the SAME
    /// variation coordinates `shape_run` used for shaping this style (D1,
    /// via [`FontGrid::variation_coords`]) and, when the resolved face lacks
    /// the requested native style, a synthetic-style transform gated by
    /// `FontConfig.synthetic_style` (REQ-SHAPE-7).
    ///
    /// `span` is the source cell's width in grid columns (1 or 2, per
    /// `unicode-width` — the same measure `noa-grid`'s `print_width` uses).
    /// When the resolved face is a Nerd Font fallback (icon/Powerline
    /// glyphs), an advance overshooting `span * cell_w` gets downscaled and
    /// centered rather than bleeding into the neighbor cell; ordinary text
    /// glyphs are never fit this way and rasterize at natural size (see
    /// `raster::rasterize_with_variations`'s doc comment and
    /// `FontStack::is_icon_fallback_face`).
    pub fn raster_shaped(
        &mut self,
        face_id: FaceId,
        glyph_id: u16,
        style: StyleKey,
        span: u8,
    ) -> GlyphInfo {
        self.raster_shaped_scaled(face_id, glyph_id, style, span, 1.0)
    }

    /// Rasterize at a shared cluster scale so multiple advancing glyphs fit
    /// their combined cell footprint without losing their relative positions.
    pub fn raster_shaped_scaled(
        &mut self,
        face_id: FaceId,
        glyph_id: u16,
        style: StyleKey,
        span: u8,
        scale: f32,
    ) -> GlyphInfo {
        let scale = if scale.is_finite() {
            scale.clamp(0.01, 1.0)
        } else {
            1.0
        };
        let key = ShapedGlyphKey {
            face_id,
            glyph_id,
            style,
            span,
            scale_bits: scale.to_bits(),
        };
        if let Some(cached) = self.raster_shaped_cache.get(&key).copied() {
            self.touch(cached.slot);
            return cached.info;
        }

        // Builtin sentinel face: `glyph_id` is a codepoint, not a font glyph —
        // synthesise the mask procedurally (see the `boxdraw` module) and pack
        // it into the R8 mask atlas like any other coverage glyph.
        if face_id == FaceId::BUILTIN {
            let ch =
                char::from_u32(glyph_id as u32).expect("builtin glyph_id is a valid codepoint");
            let glyph = builtin_rasterized(ch, &self.metrics);
            return self.store_and_cache(&glyph, SlotOwner::Shaped(key));
        }

        let font_data = &self.font_stack.faces()[face_id.0 as usize];
        let font = FontRef::from_index(&font_data.bytes, font_data.index)
            .expect("font bytes validated at construction");
        let variation_coords = shape::variation_coords_for(&self.font_cfg, style);
        let font_style = FontStyle::from_bold_italic(style.bold, style.italic);
        let synthesis = synthesis_for(
            &self.font_cfg,
            style,
            self.font_stack
                .is_native_style_face(face_id.0 as usize, font_style),
        );
        // DEC-1: deliberate deviation from Ghostty — see the matching comment
        // in `get_or_raster`. Every glyph is offered its allotted span, so an
        // oversized fallback glyph is downscaled to fit rather than overflowing
        // its neighbor; in-width glyphs (advance <= fit * 1.1) are untouched.
        let fit_width = Some(f32::from(span) * self.metrics.cell_w);
        let glyph = rasterize_with_variations(
            &mut self.ctx,
            RasterFace {
                font,
                scaler_id: scaler_id(face_id.0 as usize),
            },
            glyph_id,
            self.px_size * scale,
            &variation_coords,
            synthesis,
            fit_width,
        );

        let glyph = self.fit_color_to_cell_at_size(
            face_id.0 as usize,
            glyph_id,
            style,
            span,
            glyph,
            self.px_size * scale,
        );

        self.store_and_cache(&glyph, SlotOwner::Shaped(key))
    }

    fn fit_color_to_cell(
        &mut self,
        face_index: usize,
        glyph_id: u16,
        style: StyleKey,
        span: u8,
        glyph: RasterizedGlyph,
    ) -> RasterizedGlyph {
        self.fit_color_to_cell_at_size(face_index, glyph_id, style, span, glyph, self.px_size)
    }

    #[allow(clippy::too_many_arguments)]
    fn fit_color_to_cell_at_size(
        &mut self,
        face_index: usize,
        glyph_id: u16,
        style: StyleKey,
        span: u8,
        mut glyph: RasterizedGlyph,
        px_size: f32,
    ) -> RasterizedGlyph {
        if !glyph.color || glyph.width == 0 || glyph.height == 0 {
            return glyph;
        }
        let width = (self.metrics.cell_w * f32::from(span)).floor().max(1.0);
        let height = self.metrics.cell_h.floor().max(1.0);
        let scale = (width / glyph.width as f32)
            .min(height / glyph.height as f32)
            .min(1.0);
        if scale < 1.0 {
            // Swash resamples bitmap strikes at the requested ppem. Fit the
            // ink bounds, including for a one-cell compatibility footprint.
            let font = self.font_stack.faces()[face_index]
                .font_ref()
                .expect("validated font");
            let coords = self.variation_coords(style);
            glyph = rasterize_with_variations(
                &mut self.ctx,
                RasterFace {
                    font,
                    scaler_id: scaler_id(face_index),
                },
                glyph_id,
                px_size * scale,
                &coords,
                GlyphSynthesis::default(),
                None,
            );
        }
        glyph.bearing_x = ((width - glyph.width as f32) / 2.0).floor() as i32;
        let baseline = self.metrics.ascent.round();
        let top =
            (baseline - glyph.bearing_y as f32).clamp(0.0, (height - glyph.height as f32).max(0.0));
        glyph.bearing_y = (baseline - top) as i32;
        glyph
    }

    /// Cell / face metrics at the configured size.
    /// The pixels-per-em this grid was built at. Every glyph in its atlases
    /// was hinted and rasterized for this size, so a caller keeping several
    /// grids alive needs it to key them.
    pub fn px_size(&self) -> f32 {
        self.px_size
    }

    pub fn metrics(&self) -> Metrics {
        self.metrics
    }

    /// Borrow the R8 mask atlas pixel buffer.
    pub fn mask_atlas_data(&self) -> &[u8] {
        self.mask_atlas.data()
    }

    /// Mask atlas dimensions `(width, height)`.
    pub fn mask_atlas_size(&self) -> (u32, u32) {
        self.mask_atlas.size()
    }

    /// Monotonic mask atlas mutation generation.
    pub fn mask_atlas_generation(&self) -> u64 {
        self.mask_atlas.generation()
    }

    /// Borrow the RGBA8 color atlas pixel buffer.
    pub fn color_atlas_data(&self) -> &[u8] {
        self.color_atlas.data()
    }

    /// Color atlas dimensions `(width, height)`.
    pub fn color_atlas_size(&self) -> (u32, u32) {
        self.color_atlas.size()
    }

    /// Monotonic color atlas mutation generation.
    pub fn color_atlas_generation(&self) -> u64 {
        self.color_atlas.generation()
    }

    /// Identity of this pair of atlas buffers. Unlike atlas generations, this
    /// changes whenever a new `FontGrid` is constructed.
    pub fn atlas_identity(&self) -> u64 {
        self.atlas_identity
    }

    /// Monotonic generation bumped whenever a glyph atlas slot is evicted.
    pub fn atlas_eviction_generation(&self) -> u64 {
        self.atlas_eviction_generation
    }

    /// Advance the access clock and return the new stamp.
    fn tick(&mut self) -> u64 {
        self.clock = self.clock.wrapping_add(1);
        self.clock
    }

    /// Refresh a cached glyph's recency on a cache hit so a live glyph is not
    /// evicted out from under an on-screen cell.
    fn touch(&mut self, slot: Option<u32>) {
        let now = self.tick();
        if let Some(id) = slot
            && let Some(Some(s)) = self.slots.get_mut(id as usize)
        {
            s.last_used = now;
        }
    }

    fn atlas_mut(&mut self, kind: AtlasKind) -> &mut Atlas {
        match kind {
            AtlasKind::Mask => &mut self.mask_atlas,
            AtlasKind::Color => &mut self.color_atlas,
        }
    }

    /// Insert a freshly cached glyph into the map named by its owner.
    fn insert_cached(&mut self, owner: SlotOwner, cached: Cached) {
        match owner {
            SlotOwner::Char(key) => {
                self.cache.insert(key, cached);
            }
            SlotOwner::Shaped(key) => {
                self.raster_shaped_cache.insert(key, cached);
            }
        }
    }

    /// Free the least-recently-used slot of `kind`, returning its space to the
    /// atlas and dropping its owning cache entry. Returns `false` when no slot
    /// of that kind exists (nothing left to evict).
    fn evict_one(&mut self, kind: AtlasKind) -> bool {
        let victim = self
            .slots
            .iter()
            .enumerate()
            .filter_map(|(id, slot)| Some((id, slot.as_ref()?)))
            .filter(|(_, s)| s.kind == kind)
            .min_by_key(|(_, s)| s.last_used)
            .map(|(id, _)| id);
        let Some(id) = victim else {
            return false;
        };
        let slot = self.slots[id].take().expect("victim id came from slots");
        self.free_slot_ids.push(id as u32);
        self.atlas_mut(kind).deallocate(slot.alloc);
        match slot.owner {
            SlotOwner::Char(key) => {
                self.cache.remove(&key);
            }
            SlotOwner::Shaped(key) => {
                self.raster_shaped_cache.remove(&key);
            }
        }
        self.atlas_eviction_generation = self.atlas_eviction_generation.wrapping_add(1);
        true
    }

    /// Evict the least-recently-used eighth of the memoized shape runs (LRU
    /// cap enforcement). Finding the oldest walks every entry, which on a text
    /// flood (a miss per new row) cost half of each miss when it ran one entry
    /// at a time.
    fn evict_lru_shape_runs(&mut self) {
        let mut stamps: Vec<u64> = self
            .shape_cache
            .values()
            .flatten()
            .map(|entry| entry.last_used)
            .collect();
        let evict = (stamps.len() / 8).max(1);
        let (_, &mut newest_evicted, _) = stamps.select_nth_unstable(evict - 1);
        self.shape_cache.retain(|_, bucket| {
            bucket.retain(|entry| entry.last_used > newest_evicted);
            !bucket.is_empty()
        });
        self.shape_cache_len = self.shape_cache.values().map(Vec::len).sum();
    }

    /// Pack a rasterized glyph into the appropriate atlas and cache the result
    /// under `owner`. On a full atlas that cannot grow, evicts least-recently-
    /// used glyphs of the same [`AtlasKind`] and retries; only if nothing can
    /// be evicted is the glyph dropped uncached (so a later frame can retry).
    fn store_and_cache(&mut self, glyph: &RasterizedGlyph, owner: SlotOwner) -> GlyphInfo {
        // Nothing to pack (space, control chars): cache the empty info so the
        // miss isn't repeated, but it holds no atlas slot.
        if glyph.width == 0 || glyph.height == 0 {
            let info = glyph_info(glyph, [0, 0], [0, 0]);
            self.insert_cached(owner, Cached { info, slot: None });
            return info;
        }

        let kind = if glyph.color {
            AtlasKind::Color
        } else {
            AtlasKind::Mask
        };
        let reservation = loop {
            if let Some(r) = self.atlas_mut(kind).reserve_and_blit_growing(
                glyph.width,
                glyph.height,
                &glyph.bitmap,
            ) {
                break Some(r);
            }
            if !self.evict_one(kind) {
                break None;
            }
        };

        match reservation {
            Some(r) => {
                let last_used = self.tick();
                let slot = Some(AtlasSlot {
                    kind,
                    alloc: r.alloc,
                    owner,
                    last_used,
                });
                let slot_id = match self.free_slot_ids.pop() {
                    Some(id) => {
                        self.slots[id as usize] = slot;
                        id
                    }
                    None => {
                        self.slots.push(slot);
                        (self.slots.len() - 1) as u32
                    }
                };
                let info = glyph_info(glyph, [r.x, r.y], [glyph.width as u16, glyph.height as u16]);
                self.insert_cached(
                    owner,
                    Cached {
                        info,
                        slot: Some(slot_id),
                    },
                );
                info
            }
            None => {
                log::warn!("glyph atlas full and nothing to evict; not caching glyph {owner:?}");
                glyph_info(glyph, [0, 0], [0, 0])
            }
        }
    }
}

#[cfg(test)]
impl FontGrid {
    /// Build a grid whose glyph atlases are pinned to a tiny, non-growing
    /// `dim`×`dim` so a handful of glyphs fills them — forcing the eviction
    /// path deterministically without a multi-megabyte allocation.
    fn new_with_capped_atlas(
        px_size: f32,
        font_cfg: FontConfig,
        dim: u32,
    ) -> Result<Self, FontError> {
        Self::new_with_capped_atlas_for_tests(px_size, font_cfg, dim)
    }

    fn slot_count(&self) -> usize {
        self.slots.iter().flatten().count()
    }

    fn slot_is_live(&self, id: u32) -> bool {
        matches!(self.slots.get(id as usize), Some(Some(_)))
    }

    fn is_char_cached(&self, ch: char) -> bool {
        self.cache.contains_key(&GlyphKey { ch })
    }

    fn primary_has_glyph(&self, ch: char) -> bool {
        let Ok(font) = self.font_stack.primary().font_ref() else {
            return false;
        };
        font.charmap().map(ch) != 0
    }

    /// The slot registry and the cache maps must never drift: every slot's
    /// owner must still point back at it, and every cached glyph holding a
    /// slot id must reference a live slot.
    fn assert_slot_cache_consistent(&self) {
        for (id, slot) in self.slots.iter().enumerate() {
            let Some(slot) = slot else {
                continue;
            };
            let id = id as u32;
            match slot.owner {
                SlotOwner::Char(key) => assert_eq!(
                    self.cache.get(&key).and_then(|c| c.slot),
                    Some(id),
                    "slot {id} owner char {key:?} does not point back at it"
                ),
                SlotOwner::Shaped(key) => assert_eq!(
                    self.raster_shaped_cache.get(&key).and_then(|c| c.slot),
                    Some(id),
                    "slot {id} owner shaped {key:?} does not point back at it"
                ),
            }
        }
        for cached in self.cache.values() {
            if let Some(id) = cached.slot {
                assert!(self.slot_is_live(id), "cache references dead slot {id}");
            }
        }
        for cached in self.raster_shaped_cache.values() {
            if let Some(id) = cached.slot {
                assert!(
                    self.slot_is_live(id),
                    "raster_shaped cache references dead slot {id}"
                );
            }
        }
    }
}

/// A codepoint's grid width in columns (1 or 2), matching `noa-grid`'s
/// `Screen::print_width` exactly — this is the span a glyph for `ch` is fit
/// to (see [`FontGrid::get_or_raster`] / [`FontGrid::raster_shaped`]).
fn span_for_char(ch: char) -> u8 {
    ch.width().unwrap_or(1).min(2) as u8
}

/// Decide the synthetic-style transform for `style` under `font_cfg`
/// (REQ-SHAPE-7): bold/italic synthesis is only attempted when the run
/// actually requests that style AND the config toggle for it is on. Pulled
/// out as a standalone function so the decision is unit-testable without
/// rasterizing a real glyph.
fn synthesis_for(
    font_cfg: &FontConfig,
    style: StyleKey,
    native_style_face: bool,
) -> GlyphSynthesis {
    GlyphSynthesis {
        embolden: style.bold && font_cfg.synthetic_style.bold && !native_style_face,
        shear: style.italic && font_cfg.synthetic_style.italic && !native_style_face,
        thicken: font_cfg.thicken,
        thicken_strength: font_cfg.thicken_strength,
    }
}

/// Rasterize a built-in glyph (box-drawing/block/Powerline) into a
/// [`RasterizedGlyph`] positioned flush to the cell origin.
///
/// The mask fills the whole `ceil(cell_w) x ceil(cell_h)` cell box, so it is
/// placed with `bearing_x = 0` and `bearing_y = ascent`: the renderer's
/// `glyph_cell_bearing` maps that to a cell-top-left offset of `[0, 0]`, and
/// neighbouring cells' lines therefore stay collinear.
fn builtin_rasterized(ch: char, metrics: &Metrics) -> RasterizedGlyph {
    let g = boxdraw::draw_builtin(ch, metrics);
    RasterizedGlyph {
        bitmap: g.coverage,
        width: g.width,
        height: g.height,
        bearing_x: 0,
        bearing_y: metrics.ascent.round() as i32,
        advance: metrics.cell_w,
        color: false,
    }
}

/// The id `FontGrid::ctx` knows face `face_index` by. swash keys its scaler
/// and hinting caches by font identity, and the `CacheKey` a fresh `FontRef`
/// carries is new on every call — so without this every glyph re-ran its
/// face's hinting programs. A face index names one face for the grid's whole
/// life (the stack only appends), which is exactly `ctx`'s life; the second
/// word keeps it apart from swash's own `[key, u64::MAX]` ids.
fn scaler_id(face_index: usize) -> Option<[u64; 2]> {
    Some([face_index as u64, 0])
}

/// Build a [`GlyphInfo`] from a rasterized glyph and its packed atlas
/// placement (`[0, 0]`/`[0, 0]` when there is nothing to draw).
fn glyph_info(glyph: &RasterizedGlyph, atlas_pos: [u16; 2], atlas_size: [u16; 2]) -> GlyphInfo {
    GlyphInfo {
        atlas_pos,
        atlas_size,
        bearing: [glyph.bearing_x as i16, glyph.bearing_y as i16],
        advance: glyph.advance,
        color: glyph.color,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::face::nerd_font_fallback_candidate_has_glyph;
    use crate::{FontFeature, FontVariation, SyntheticStyle};

    /// Every mask glyph the grid packs is byte-identical to the same glyph
    /// rasterized through a brand-new `ScaleContext`, whatever was rasterized
    /// before it: faces, styles and sizes interleave, so any state the grid's
    /// long-lived context carries between glyphs would show here.
    #[test]
    fn packed_masks_match_a_cold_scale_context() {
        let mut grid = FontGrid::new(14.0, FontConfig::default()).expect("system font");
        let (atlas_w, _) = grid.mask_atlas_size();
        let text: Vec<char> = "Ag@~é①日本語한 fn main() -> != WM".chars().collect();
        let mut checked = 0;
        for round in 0..2 {
            for scale in [1.0, 0.75] {
                for (bold, italic) in [(false, false), (true, false), (false, true), (true, true)] {
                    let style = StyleKey { bold, italic };
                    let cells: Vec<ShapeCell> = text
                        .iter()
                        .map(|&ch| ShapeCell {
                            ch,
                            combining: Vec::new(),
                            style,
                        })
                        .collect();
                    for glyph in grid.shape_run(&cells).iter() {
                        if glyph.face_id == FaceId::BUILTIN {
                            continue;
                        }
                        let span = span_for_char(text[glyph.cluster as usize]);
                        let info = grid.raster_shaped_scaled(
                            glyph.face_id,
                            glyph.glyph_id,
                            style,
                            span,
                            scale,
                        );
                        let face = glyph.face_id.0 as usize;
                        let font_style = FontStyle::from_bold_italic(bold, italic);
                        let cold = rasterize_with_variations(
                            &mut ScaleContext::new(),
                            grid.font_stack.faces()[face].font_ref().unwrap().into(),
                            glyph.glyph_id,
                            grid.px_size * scale,
                            &shape::variation_coords_for(&grid.font_cfg, style),
                            synthesis_for(
                                &grid.font_cfg,
                                style,
                                grid.font_stack.is_native_style_face(face, font_style),
                            ),
                            Some(f32::from(span) * grid.metrics.cell_w),
                        );
                        if info.color || cold.color {
                            continue;
                        }
                        let [x, y] = info.atlas_pos.map(usize::from);
                        let [w, h] = info.atlas_size.map(usize::from);
                        let atlas = grid.mask_atlas_data();
                        let packed: Vec<u8> = (y..y + h)
                            .flat_map(|row| {
                                let start = row * atlas_w as usize + x;
                                atlas[start..start + w].iter().copied()
                            })
                            .collect();
                        assert_eq!(
                            (
                                w as u32,
                                h as u32,
                                info.bearing,
                                info.advance.to_bits(),
                                packed
                            ),
                            (
                                cold.width,
                                cold.height,
                                [cold.bearing_x as i16, cold.bearing_y as i16],
                                cold.advance.to_bits(),
                                cold.bitmap
                            ),
                            "round={round} scale={scale} style={style:?} glyph={glyph:?}"
                        );
                        checked += 1;
                    }
                }
            }
            // Second round: every glyph is now a cache hit, so drop them to
            // rasterize again after the context has seen everything.
            grid.raster_shaped_cache.clear();
        }
        assert!(checked > 0, "no mask glyph was compared");
    }

    /// Eviction takes runs oldest-first in a batch: what was used recently
    /// survives crossing the cap, and the cache never exceeds it.
    #[test]
    fn ascii_face_table_agrees_with_the_full_resolution() {
        let mut grid = FontGrid::new(14.0, FontConfig::default()).expect("system font");
        for bold in [false, true] {
            for italic in [false, true] {
                let style = StyleKey { bold, italic };
                for code in 0u8..128 {
                    let ch = char::from(code);
                    let uncached = grid.resolve_face_uncached(ch, &[], style);
                    assert_eq!(grid.resolve_face_for_cluster(ch, &[], style), uncached);
                    assert_eq!(grid.resolve_face_for_cluster(ch, &[], style), uncached);
                }
            }
        }
    }

    #[test]
    fn shape_cache_evicts_least_recently_used_runs_at_the_cap() {
        let mut grid = FontGrid::new(14.0, FontConfig::default()).expect("system font");
        let run = |i: usize| -> Vec<ShapeCell> {
            format!("{i:06}")
                .chars()
                .map(|ch| ShapeCell {
                    ch,
                    combining: Vec::new(),
                    style: StyleKey::default(),
                })
                .collect()
        };
        for i in 0..SHAPE_CACHE_CAP {
            grid.shape_run(&run(i));
        }
        assert_eq!(grid.shape_cache_len, SHAPE_CACHE_CAP);

        let touched = run(0);
        let hits = grid.shape_cache_hits();
        grid.shape_run(&touched);
        assert_eq!(grid.shape_cache_hits(), hits + 1);

        grid.shape_run(&run(SHAPE_CACHE_CAP));
        assert!(grid.shape_cache_len <= SHAPE_CACHE_CAP);
        assert!(grid.shape_cache_len > SHAPE_CACHE_CAP / 2);

        let hits = grid.shape_cache_hits();
        grid.shape_run(&touched);
        grid.shape_run(&run(SHAPE_CACHE_CAP - 1));
        assert_eq!(grid.shape_cache_hits(), hits + 2, "recent runs survive");
        grid.shape_run(&run(1));
        assert_eq!(grid.shape_cache_hits(), hits + 2, "the oldest run went");
    }

    #[test]
    fn mixed_color_faces_resolve_the_requested_glyph_presentation() {
        let stack = crate::face::FontStack::new(
            test_font::mixed_color_face(&['☀']),
            None,
            None,
            None,
            vec![
                test_font::mixed_color_face(&['❤', '☀']),
                test_font::mixed_color_face(&[]),
            ],
        );
        let mut grid = FontGrid::with_stack(stack, 28.0, FontConfig::default()).unwrap();
        let style = StyleKey::default();
        // Both first faces have color strikes, but the primary heart is an outline.
        for (ch, selector, expected, color) in [
            ('❤', '\u{fe0f}', 1, true),
            ('❤', '\u{fe0e}', 0, false),
            ('☀', '\u{fe0f}', 0, true),
            ('☀', '\u{fe0e}', 2, false),
            ('❤', '\u{fe0f}', 1, true),
        ] {
            let face = grid.resolve_face_for_cluster(ch, &[selector], style);
            assert_eq!(face, FaceId(expected), "{ch}{selector}");
            let glyphs = grid.shape_run(&[ShapeCell {
                ch,
                combining: vec![selector],
                style,
            }]);
            let visible: Vec<_> = glyphs
                .iter()
                .map(|g| grid.raster_shaped(g.face_id, g.glyph_id, style, 2))
                .filter(|g| g.atlas_size != [0, 0])
                .collect();
            assert!(!visible.is_empty());
            assert!(visible.iter().all(|g| g.color == color), "{ch}{selector}");
        }
    }

    #[test]
    fn presentation_cache_distinguishes_clusters_with_the_same_base() {
        let stack = crate::face::FontStack::new(
            test_font::mixed_color_face(&['❤']),
            None,
            None,
            None,
            vec![test_font::mixed_color_face(&['❤', '☀'])],
        );
        let mut grid = FontGrid::with_stack(stack, 28.0, FontConfig::default()).unwrap();
        for (marks, expected) in [(vec![], 0), (vec!['🏽'], 1), (vec![], 0), (vec!['🏽'], 1)] {
            assert_eq!(
                grid.resolve_face_for_cluster('👍', &marks, StyleKey::default()),
                FaceId(expected)
            );
        }
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn text_default_wide_symbols_keep_configured_primary_face() {
        let cfg = FontConfig {
            families: vec!["Hiragino Sans".into()],
            ..FontConfig::default()
        };
        let mut grid = FontGrid::new(28.0, cfg).unwrap();
        let style = StyleKey::default();
        for ch in ['㊗', '㊙', '〰'] {
            assert!(grid.primary_has_glyph(ch), "primary must cover {ch}");
            for marks in [vec![], vec!['\u{fe0f}'], vec![], vec!['\u{fe0e}']] {
                let face = grid.resolve_face_for_cluster(ch, &marks, style);
                if marks == ['\u{fe0f}'] {
                    assert_ne!(face, FaceId(0), "{ch}+VS16 should use the color fallback");
                } else {
                    assert_eq!(
                        face,
                        FaceId(0),
                        "{ch} with {marks:?} must keep the configured text face"
                    );
                }
            }
        }
        for ch in ['✅', '⚡', '😀'] {
            let face = grid.resolve_face_for_cluster(ch, &[], style);
            let glyphs = grid.shape_run(&[ShapeCell {
                ch,
                combining: vec![],
                style,
            }]);
            assert!(!glyphs.is_empty());
            assert!(
                grid.raster_shaped(face, glyphs[0].glyph_id, style, 2).color,
                "{ch} should keep default emoji presentation"
            );
        }
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn emoji_presentation_sequences_shape_as_color_glyphs() {
        let mut grid = FontGrid::new(28.0, FontConfig::default()).unwrap();
        for text in ["❤️", "⚠️", "☀️", "🛠️", "1️⃣", "👩‍💻", "👍🏽", "🇯🇵"]
        {
            let mut chars = text.chars();
            let cells = [ShapeCell {
                ch: chars.next().unwrap(),
                combining: chars.collect(),
                style: StyleKey::default(),
            }];
            let glyphs = grid.shape_run(&cells);
            let visible: Vec<_> = glyphs
                .iter()
                .map(|g| grid.raster_shaped(g.face_id, g.glyph_id, cells[0].style, 2))
                .filter(|r| r.atlas_size != [0, 0])
                .collect();
            assert_eq!(
                visible.len(),
                1,
                "{text}: expected one composed glyph: {glyphs:?}"
            );
            assert!(
                visible[0].color,
                "{text}: emoji presentation must select a color face"
            );
        }
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn color_emoji_fits_allocated_cells() {
        for px in [12.0, 20.0, 28.0, 40.0] {
            let mut grid = FontGrid::new(px, FontConfig::default()).unwrap();
            for ch in ['😀', '🚀', '✅', '⚠', '🛠', '❤'] {
                let glyphs = grid.shape_run(&[ShapeCell {
                    ch,
                    combining: vec!['\u{fe0f}'],
                    style: StyleKey::default(),
                }]);
                for span in [1, 2] {
                    for glyph in glyphs.iter() {
                        let r = grid.raster_shaped(
                            glyph.face_id,
                            glyph.glyph_id,
                            StyleKey::default(),
                            span,
                        );
                        if !r.color {
                            continue;
                        }
                        let m = grid.metrics();
                        assert!(
                            r.bearing[0] >= 0
                                && f32::from(r.bearing[0]) + f32::from(r.atlas_size[0])
                                    <= m.cell_w * f32::from(span),
                            "{ch} at {px}px/span {span}: {r:?}, metrics {m:?}"
                        );
                        let top = m.ascent.round() - f32::from(r.bearing[1]);
                        assert!(
                            top >= 0.0 && top + f32::from(r.atlas_size[1]) <= m.cell_h,
                            "{ch} at {px}px: {r:?}, metrics {m:?}"
                        );
                    }
                }
            }
        }
    }

    const NERD_FONT_HOME_PUA: char = '\u{F015}';

    #[test]
    fn new_and_raster() {
        let mut grid = match FontGrid::new(14.0, FontConfig::default()) {
            Ok(g) => g,
            Err(e) => {
                // No system font in this environment; skip rather than fail.
                eprintln!("skipping: no system monospace font available: {e}");
                return;
            }
        };

        let m = grid.metrics();
        assert!(m.cell_w > 0.0, "cell_w must be positive, got {}", m.cell_w);
        assert!(m.cell_h > 0.0, "cell_h must be positive, got {}", m.cell_h);

        let info = grid.get_or_raster('M');
        assert!(
            info.atlas_size[0] > 0 && info.atlas_size[1] > 0,
            "'M' should rasterize to a non-empty atlas region: {:?}",
            info.atlas_size
        );
        let generation = grid.mask_atlas_generation();
        assert!(generation > 0, "rastering 'M' should advance the atlas");

        // Cache hit: same info, no new dirty.
        let info2 = grid.get_or_raster('M');
        assert_eq!(info.atlas_pos, info2.atlas_pos);
        assert_eq!(grid.mask_atlas_generation(), generation);
    }

    /// Regression (DEC-1 — deliberate deviation from Ghostty for readability;
    /// inverts the earlier
    /// `narrow_fallback_glyph_renders_at_natural_size_and_is_not_fit_to_its_cell_span`
    /// pin, which asserted the opposite parity behavior): noa fits every glyph
    /// to its allotted cell span. `①` (a circled digit some macOS fallback
    /// fonts size ~2 cells wide, though noa assigns it a single-cell
    /// East-Asian-Ambiguous width) must therefore be downscaled so its
    /// rasterized width lands within its one-cell span (plus the 10% shrink
    /// tolerance), rather than overflowing into its neighbor.
    #[test]
    fn oversized_fallback_glyph_is_fit_to_its_single_cell_span() {
        let mut grid = match FontGrid::new(14.0, FontConfig::default()) {
            Ok(g) => g,
            Err(e) => {
                eprintln!("skipping: no system monospace font available: {e}");
                return;
            }
        };
        const CIRCLED_ONE: char = '①';
        if !grid.has_glyph(CIRCLED_ONE) {
            eprintln!("skipping: no installed font can render U+2460");
            return;
        }

        let (font_index, glyph_id) = grid.resolve_glyph(CIRCLED_ONE);
        let font_data = &grid.font_stack.faces()[font_index];
        let font = font_data.font_ref().expect("resolved face must parse");
        let natural = rasterize_with_variations(
            &mut ScaleContext::new(),
            font.into(),
            glyph_id,
            grid.px_size,
            &[],
            GlyphSynthesis::default(),
            None,
        );

        // '①' occupies a single cell (East-Asian-Ambiguous width in noa).
        let span_px = grid.metrics.cell_w;
        let info = grid.get_or_raster(CIRCLED_ONE);
        assert!(
            info.atlas_size[0] > 0 && info.atlas_size[1] > 0,
            "'①' should rasterize to a non-empty atlas region: {:?}",
            info.atlas_size
        );

        // Only meaningful when this environment's fallback glyph actually
        // overshoots the cell; otherwise the natural raster already fits and
        // there is nothing to constrain.
        if natural.width as f32 > span_px * 1.1 {
            assert!(
                (info.atlas_size[0] as f32) <= span_px * 1.1,
                "'①' overflows its single-cell span ({:.1}px) and must be fit-to-cell \
                 (DEC-1): natural width {}px, fitted atlas width {}px",
                span_px,
                natural.width,
                info.atlas_size[0]
            );
            assert!(
                u32::from(info.atlas_size[0]) < natural.width,
                "'①' should be downscaled below its natural width: natural {}px, got {}px",
                natural.width,
                info.atlas_size[0]
            );
        }
    }

    /// A CJK codepoint absent from the (CJK-free) startup stack is resolved
    /// lazily: the first lookup pulls in exactly one fallback face, and the
    /// second is served from the now-populated stack without growing it again
    /// or re-running resolution.
    #[test]
    fn cjk_glyph_is_resolved_lazily_then_cached() {
        let mut grid = match FontGrid::new(14.0, FontConfig::default()) {
            Ok(g) => g,
            Err(e) => {
                eprintln!("skipping: no system monospace font available: {e}");
                return;
            }
        };
        // Precondition for a meaningful test: the startup stack must not
        // already cover the kanji (otherwise there is nothing to lazily pull).
        if grid
            .lookup_glyph_in_stack('日', FontStyle::Regular)
            .is_some()
        {
            eprintln!("skipping: this environment's startup stack already covers kanji");
            return;
        }

        let faces_before = grid.font_stack.faces().len();
        let (face_index, glyph_id) = grid.resolve_glyph('日');
        if glyph_id == 0 {
            eprintln!("skipping: no CJK-capable font installed to resolve U+65E5");
            return;
        }
        assert_eq!(
            grid.font_stack.faces().len(),
            faces_before + 1,
            "a CJK miss must lazily pull in exactly one fallback face"
        );
        assert!(
            grid.font_stack.is_fallback_face(face_index),
            "the kanji must resolve to a dynamically-added fallback face, not the primary"
        );

        // Second lookup: same face + glyph, and the stack does not grow again
        // (served from the populated stack, no re-resolution).
        let (face_index2, glyph_id2) = grid.resolve_glyph('日');
        assert_eq!((face_index, glyph_id), (face_index2, glyph_id2));
        assert_eq!(
            grid.font_stack.faces().len(),
            faces_before + 1,
            "a cached CJK lookup must not pull in another fallback face"
        );
    }

    /// The non-CJK path is unaffected: plain ASCII stays on the primary face
    /// (index 0) and never pulls a fallback into the stack.
    #[test]
    fn ascii_resolution_stays_on_primary_and_adds_no_fallback() {
        let mut grid = match FontGrid::new(14.0, FontConfig::default()) {
            Ok(g) => g,
            Err(e) => {
                eprintln!("skipping: no system monospace font available: {e}");
                return;
            }
        };
        let faces_before = grid.font_stack.faces().len();

        let (face_index, glyph_id) = grid.resolve_glyph('A');
        assert_eq!(face_index, 0, "ASCII 'A' must resolve to the primary face");
        assert_ne!(glyph_id, 0, "the primary face must cover ASCII 'A'");
        assert_eq!(
            grid.font_stack.faces().len(),
            faces_before,
            "resolving ASCII must not pull any fallback face into the stack"
        );
    }

    #[test]
    fn japanese_glyph_uses_fallback_face_when_available() {
        let mut grid = match FontGrid::new(14.0, FontConfig::default()) {
            Ok(g) => g,
            Err(e) => {
                eprintln!("skipping: no system monospace font available: {e}");
                return;
            }
        };
        if !grid.has_glyph('日') {
            eprintln!("skipping: no installed font can render Japanese");
            return;
        }

        let info = grid.get_or_raster('日');

        assert!(
            info.atlas_size[0] > 0 && info.atlas_size[1] > 0,
            "'日' should rasterize to a non-empty atlas region: {:?}",
            info.atlas_size
        );
        assert!(grid.mask_atlas_generation() > 0);
    }

    #[test]
    fn emoji_glyph_rasterizes_into_color_atlas_not_mask_atlas() {
        let mut grid = match FontGrid::new(14.0, FontConfig::default()) {
            Ok(g) => g,
            Err(e) => {
                eprintln!("skipping: no system monospace font available: {e}");
                return;
            }
        };
        if !grid.has_glyph('\u{1F600}') {
            eprintln!("skipping: no installed font can render emoji");
            return;
        }

        let mask_generation_before = grid.mask_atlas_generation();
        let color_generation_before = grid.color_atlas_generation();

        let info = grid.get_or_raster('\u{1F600}');

        assert!(
            info.atlas_size[0] > 0 && info.atlas_size[1] > 0,
            "emoji should rasterize to a non-empty atlas region: {:?}",
            info.atlas_size
        );
        assert!(info.color, "emoji glyph must be flagged as a color glyph");
        assert!(
            grid.color_atlas_generation() > color_generation_before,
            "emoji glyph must be packed into the color atlas"
        );
        assert_eq!(
            grid.mask_atlas_generation(),
            mask_generation_before,
            "emoji glyph must not touch the mask atlas"
        );

        // The color atlas byte buffer is RGBA8 (4 bytes/px) sized.
        let (cw, ch) = grid.color_atlas_size();
        assert_eq!(grid.color_atlas_data().len(), cw as usize * ch as usize * 4);
    }

    #[test]
    fn nerd_font_pua_fallback_rasterizes_into_mask_atlas() {
        let mut grid = match FontGrid::new(14.0, FontConfig::default()) {
            Ok(g) => g,
            Err(e) => {
                eprintln!("skipping: no system monospace font available: {e}");
                return;
            }
        };
        if !nerd_font_fallback_candidate_has_glyph(NERD_FONT_HOME_PUA) {
            eprintln!("skipping: no installed Nerd Font candidate can render U+F015");
            return;
        }
        if grid.primary_has_glyph(NERD_FONT_HOME_PUA) {
            eprintln!("skipping: primary font already renders U+F015");
            return;
        }

        let pua_face = grid.resolve_face(NERD_FONT_HOME_PUA);
        assert_ne!(
            pua_face,
            FaceId(0),
            "U+F015 should resolve to a fallback face when the primary font lacks it"
        );

        let mask_generation_before = grid.mask_atlas_generation();
        let color_generation_before = grid.color_atlas_generation();

        let info = grid.get_or_raster(NERD_FONT_HOME_PUA);

        assert!(
            info.atlas_size[0] > 0 && info.atlas_size[1] > 0,
            "Nerd Font PUA glyph should rasterize to a non-empty atlas region: {:?}",
            info.atlas_size
        );
        assert!(!info.color, "Nerd Font PUA glyph should use the mask atlas");
        assert!(
            grid.mask_atlas_generation() > mask_generation_before,
            "Nerd Font PUA glyph must be packed into the mask atlas"
        );
        assert_eq!(
            grid.color_atlas_generation(),
            color_generation_before,
            "Nerd Font PUA glyph must not touch the color atlas"
        );
    }

    /// U+23F5 `⏵` (BLACK MEDIUM RIGHT-POINTING TRIANGLE — the glyph Claude
    /// Code's "auto mode" indicator uses) is absent from the primary
    /// monospace font AND from the curated Nerd Font / CJK fallback stack, but
    /// the macOS system cascade resolves it (to STIX Two Math). Without the
    /// dynamic cascade fallback this rendered as tofu; the regression asserts
    /// it now resolves to a real face + glyph and packs into the mask atlas.
    #[test]
    fn system_cascade_fallback_resolves_glyph_outside_curated_stack() {
        const AUTO_MODE_ARROW: char = '\u{23F5}'; // ⏵

        let mut grid = match FontGrid::new(14.0, FontConfig::default()) {
            Ok(g) => g,
            Err(e) => {
                eprintln!("skipping: no system monospace font available: {e}");
                return;
            }
        };
        if grid.primary_has_glyph(AUTO_MODE_ARROW) {
            eprintln!("skipping: primary font already renders U+23F5");
            return;
        }
        if !grid.has_glyph(AUTO_MODE_ARROW) {
            // No system font (or no CoreText cascade off macOS) covers it here.
            eprintln!("skipping: system cascade cannot resolve U+23F5 in this environment");
            return;
        }

        let face = grid.resolve_face(AUTO_MODE_ARROW);
        assert_ne!(
            face,
            FaceId(0),
            "U+23F5 must resolve to a dynamically-added cascade face, not the primary/tofu face"
        );

        let mask_generation_before = grid.mask_atlas_generation();
        let info = grid.get_or_raster(AUTO_MODE_ARROW);
        assert!(
            info.atlas_size[0] > 0 && info.atlas_size[1] > 0,
            "cascade-resolved glyph should rasterize to a non-empty atlas region: {:?}",
            info.atlas_size
        );
        assert!(
            grid.mask_atlas_generation() > mask_generation_before,
            "cascade-resolved glyph must pack into the mask atlas"
        );
    }

    #[test]
    fn atlas_growth_keeps_glyphs_visible_after_initial_atlas_is_exceeded() {
        let mut grid = match FontGrid::new(220.0, FontConfig::default()) {
            Ok(g) => g,
            Err(e) => {
                eprintln!("skipping: no system monospace font available: {e}");
                return;
            }
        };
        let initial_size = grid.mask_atlas_size();
        let mut rastered = 0;

        for ch in large_visible_glyph_set() {
            if !grid.has_glyph(ch) {
                continue;
            }

            let info = grid.get_or_raster(ch);
            assert!(
                info.atlas_size[0] > 0 && info.atlas_size[1] > 0,
                "{ch:?} should stay visible after atlas pressure: {:?}",
                info.atlas_size
            );
            rastered += 1;

            if grid.mask_atlas_size() != initial_size {
                return;
            }
        }

        panic!(
            "test did not raster enough glyphs to exceed initial atlas {initial_size:?}; rastered {rastered}"
        );
    }

    fn large_visible_glyph_set() -> impl Iterator<Item = char> {
        ('!'..='~')
            .chain('\u{00A1}'..='\u{00AC}')
            .chain('\u{00AE}'..='\u{017F}')
            .chain('\u{0370}'..='\u{03FF}')
            .chain('\u{0400}'..='\u{04FF}')
            .chain('\u{3041}'..='\u{3096}')
            .chain('\u{30A1}'..='\u{30FA}')
            .chain('\u{4E00}'..='\u{4E80}')
    }

    /// Atlas eviction: flooding a tiny non-growing atlas evicts
    /// least-recently-used glyphs (bounding the live slot set) while a
    /// repeatedly-touched "hot" glyph survives, and the slot registry stays
    /// consistent with the cache maps throughout.
    #[test]
    fn atlas_eviction_evicts_lru_and_keeps_hot_glyph_consistent() {
        let mut grid = match FontGrid::new_with_capped_atlas(14.0, FontConfig::default(), 40) {
            Ok(g) => g,
            Err(e) => {
                eprintln!("skipping: no system monospace font available: {e}");
                return;
            }
        };

        let hot = 'A';
        let cold = 'B';
        assert!(grid.has_glyph(hot) && grid.has_glyph(cold));
        grid.get_or_raster(hot);
        grid.get_or_raster(cold);

        // Flood the tiny atlas, keeping `hot` most-recently-used each round so
        // it is never the eviction victim.
        let mut flooded = 0;
        for ch in 'C'..='~' {
            if !grid.has_glyph(ch) {
                continue;
            }
            grid.get_or_raster(hot);
            grid.get_or_raster(ch);
            flooded += 1;
        }
        assert!(
            flooded > 40,
            "test needs to raster more distinct glyphs than the tiny atlas holds; got {flooded}"
        );

        assert!(grid.slot_count() > 0, "at least one glyph must be packed");
        assert!(
            grid.slot_count() < 40,
            "eviction must bound the live slot set well below the {flooded} rastered glyphs, got {}",
            grid.slot_count()
        );
        assert!(
            grid.is_char_cached(hot),
            "the repeatedly-touched hot glyph must survive LRU eviction"
        );
        assert!(
            !grid.is_char_cached(cold),
            "an early, untouched glyph must have been evicted under atlas pressure"
        );
        assert!(
            grid.atlas_eviction_generation() > 0,
            "atlas eviction must advance the renderer-visible eviction generation"
        );
        grid.assert_slot_cache_consistent();
    }

    // ---- WP2: shaping + ligatures + shape cache -----------------------

    fn shape_cell(ch: char) -> ShapeCell {
        ShapeCell {
            ch,
            combining: Vec::new(),
            style: StyleKey::default(),
        }
    }

    macro_rules! skip_if_no_font {
        ($e:expr) => {
            match $e {
                Ok(g) => g,
                Err(e) => {
                    eprintln!("skipping: no system monospace font available: {e}");
                    return;
                }
            }
        };
    }

    /// AC-WP2-01 [noa-font half]: a hand-built shaped output where a
    /// ligature's glyph is anchored at the cluster-start cell is exercised
    /// end-to-end via `shape_run` on `!=` with ligature features force-on;
    /// this environment may not have a ligature-capable font installed, so
    /// the strict "fewer glyphs than chars" assertion is best-effort (the
    /// renderer-level test in `noa-render` covers the "no duplicate glyph"
    /// consumer contract deterministically, without depending on any
    /// installed font's ligature table).
    #[test]
    fn ligature_cluster_maps_to_start_cell_when_font_supports_it() {
        let mut cfg = FontConfig::default();
        cfg.features.push(FontFeature {
            tag: *b"calt",
            enabled: true,
        });
        cfg.features.push(FontFeature {
            tag: *b"liga",
            enabled: true,
        });
        let mut grid = skip_if_no_font!(FontGrid::new(24.0, cfg));

        let cells = vec![shape_cell('!'), shape_cell('=')];
        let glyphs = grid.shape_run(&cells);

        if glyphs.len() < cells.len() {
            let start_glyphs: Vec<_> = glyphs.iter().filter(|g| g.cluster == 0).collect();
            let covered_glyphs: Vec<_> = glyphs.iter().filter(|g| g.cluster == 1).collect();
            assert_eq!(
                start_glyphs.len(),
                1,
                "the ligature must be exactly one glyph anchored at the cluster-start cell"
            );
            assert!(
                covered_glyphs.is_empty(),
                "the covered (non-start) cell must not get its own glyph (no duplicate draw)"
            );
        } else {
            eprintln!(
                "skipping strict ligature assertion: installed font has no \"!=\" calt/liga rule"
            );
        }
    }

    /// AC-WP2-02: `liga`/`calt`/`dlig` are OFF by default; `font-feature =
    /// calt` re-enables them. The feature-list mechanism itself is proven
    /// font-independently in `shape::tests`; here we exercise the same
    /// claim through the real `shape_run` entry point.
    #[test]
    fn ligatures_default_off_through_shape_run() {
        let mut grid = skip_if_no_font!(FontGrid::new(24.0, FontConfig::default()));
        let cells = vec![shape_cell('!'), shape_cell('=')];
        let glyphs = grid.shape_run(&cells);
        assert_eq!(
            glyphs.len(),
            cells.len(),
            "ligature features must default OFF (REQ-SHAPE-2): \"!=\" must shape as 2 glyphs"
        );
    }

    /// AC-WP2-03: `rustybuzz` and `swash` must receive identical variation
    /// coords for a given `font-variation` config so a shaped glyph's
    /// advance matches its rasterized glyph's advance (no drift). This
    /// environment's installed font may not be a variable font (coords are
    /// then a harmless no-op on both sides), but the assertion is still a
    /// real regression guard: a real drift bug (wrong px scale, or shaping
    /// against a different face than rasterizing) would show up as a
    /// mismatch here regardless of variable-font support.
    #[test]
    fn shaped_advance_and_rasterized_advance_do_not_drift() {
        let mut cfg = FontConfig::default();
        cfg.variations.push(FontVariation {
            tag: *b"wght",
            value: 700.0,
        });
        let mut grid = skip_if_no_font!(FontGrid::new(24.0, cfg));

        let style = StyleKey::default();
        let cells = vec![shape_cell('M')];
        let shaped = grid.shape_run(&cells);
        let glyph = shaped
            .first()
            .expect("shaping 'M' must yield at least one glyph");

        let raster = grid.raster_shaped(glyph.face_id, glyph.glyph_id, style, 1);
        let raster_advance = raster.advance.round() as i32;

        assert!(
            (glyph.x_advance - raster_advance).abs() <= 1,
            "shaped x_advance ({}) and rasterized advance ({}) must not drift \
             (D1 identical-coords invariant)",
            glyph.x_advance,
            raster_advance
        );
    }

    /// AC-WP2-04: a combining mark + base in one cell shapes as an attached
    /// cluster — base and every combining-mark glyph share the source
    /// cell's cluster index (the renderer then positions each by its own
    /// shaped offset, never by an independent per-char pen bearing — see
    /// the `noa-render` glyph-emission test for that half).
    #[test]
    fn combining_mark_and_base_share_the_cells_cluster() {
        let mut grid = skip_if_no_font!(FontGrid::new(24.0, FontConfig::default()));
        let cells = vec![ShapeCell {
            ch: 'e',
            combining: vec!['\u{301}'], // COMBINING ACUTE ACCENT
            style: StyleKey::default(),
        }];

        let glyphs = grid.shape_run(&cells);
        assert!(
            !glyphs.is_empty(),
            "shaping a base+combining cell must yield at least the base glyph"
        );
        assert!(
            glyphs.iter().all(|g| g.cluster == 0),
            "base + every combining-mark glyph must share the source cell's cluster index: {glyphs:?}"
        );
    }

    /// AC-WP2-05: an unchanged run on a second call is a cache hit and does
    /// not re-invoke `rustybuzz`.
    #[test]
    fn shape_run_caches_unchanged_run_and_counts_hits() {
        let mut grid = skip_if_no_font!(FontGrid::new(24.0, FontConfig::default()));
        let cells = vec![shape_cell('a'), shape_cell('b')];

        assert_eq!(grid.shape_cache_hits(), 0);
        let first = grid.shape_run(&cells);
        assert_eq!(
            grid.shape_cache_hits(),
            0,
            "the first shape_run call must be a cache miss"
        );

        let second = grid.shape_run(&cells);
        assert_eq!(
            grid.shape_cache_hits(),
            1,
            "an unchanged run on the next call must be a cache hit"
        );
        assert_eq!(first, second);

        // A run with different text must NOT hit the cache.
        let different = vec![shape_cell('a'), shape_cell('c')];
        grid.shape_run(&different);
        assert_eq!(
            grid.shape_cache_hits(),
            1,
            "a run with different text must be a fresh cache miss"
        );
    }

    /// AC-WP2-07: `font-synthetic-style` gates faux-bold/faux-italic
    /// synthesis per style, including disabling it (`no-bold`).
    #[test]
    fn synthetic_style_decision_respects_config_toggle_per_style() {
        // Decoupled from thicken (its own global toggle): pin it off here so
        // the literals below stay focused on embolden/shear gating.
        let mut cfg = FontConfig {
            synthetic_style: SyntheticStyle {
                bold: true,
                italic: false,
            },
            thicken: false,
            thicken_strength: 0,
            ..Default::default()
        };

        assert_eq!(
            synthesis_for(
                &cfg,
                StyleKey {
                    bold: true,
                    italic: false
                },
                false,
            ),
            GlyphSynthesis {
                embolden: true,
                shear: false,
                thicken: false,
                thicken_strength: 0,
            }
        );
        assert_eq!(
            synthesis_for(
                &cfg,
                StyleKey {
                    bold: false,
                    italic: true
                },
                false,
            ),
            GlyphSynthesis {
                embolden: false,
                shear: false,
                thicken: false,
                thicken_strength: 0,
            },
            "italic synthesis must stay off when synthetic_style.italic is false"
        );
        assert_eq!(
            synthesis_for(
                &cfg,
                StyleKey {
                    bold: false,
                    italic: false
                },
                false,
            ),
            GlyphSynthesis::default(),
            "a plain (non-bold, non-italic) style must never synthesize anything"
        );

        cfg.synthetic_style = SyntheticStyle {
            bold: false,
            italic: false,
        }; // `no-bold`
        assert_eq!(
            synthesis_for(
                &cfg,
                StyleKey {
                    bold: true,
                    italic: false
                },
                false,
            ),
            GlyphSynthesis {
                embolden: false,
                shear: false,
                thicken: false,
                thicken_strength: 0,
            },
            "font-synthetic-style = no-bold must disable bold synthesis even for a bold style"
        );
    }

    #[test]
    fn synthetic_style_is_suppressed_for_native_style_faces() {
        let cfg = FontConfig {
            synthetic_style: SyntheticStyle {
                bold: true,
                italic: true,
            },
            thicken: false,
            thicken_strength: 0,
            ..Default::default()
        };

        assert_eq!(
            synthesis_for(
                &cfg,
                StyleKey {
                    bold: true,
                    italic: true,
                },
                true,
            ),
            GlyphSynthesis {
                embolden: false,
                shear: false,
                thicken: false,
                thicken_strength: 0,
            },
            "native bold-italic faces must not get faux embolden/shear on top"
        );
    }

    /// Regression (Scout RCA): `raster_shaped` decides the synthetic-style
    /// transform from `FontStack::is_native_style_face` alone, which only
    /// answers "does this face have its own native bold/italic variant?" —
    /// it cannot distinguish that from "this face is a SHARED fallback (CJK
    /// / emoji / Nerd Font, installed once and reused for every style) that
    /// must never be synthetically slanted, no matter which style resolved
    /// it". A codepoint that only a fallback face covers (U+FF09 `）` here)
    /// must render identically regardless of the requested style; italic
    /// styling on it must not add a faux shear.
    #[test]
    fn fallback_face_never_gets_synthetic_shear() {
        const FULLWIDTH_RPAREN: char = '\u{FF09}'; // '）'

        let mut grid = skip_if_no_font!(FontGrid::new(24.0, FontConfig::default()));

        if grid.primary_has_glyph(FULLWIDTH_RPAREN) {
            eprintln!("skipping: primary font itself renders U+FF09; no fallback face involved");
            return;
        }
        if !grid.has_glyph(FULLWIDTH_RPAREN) {
            eprintln!("skipping: no installed font can render U+FF09");
            return;
        }

        let upright_style = StyleKey::default();
        let italic_style = StyleKey {
            bold: false,
            italic: true,
        };

        let (font_index, glyph_id) = grid.resolve_glyph_for_style(FULLWIDTH_RPAREN, italic_style);
        let italic_face = FaceId(font_index as u16);
        assert_ne!(
            italic_face,
            FaceId(0),
            "U+FF09 must resolve to a fallback face, not the primary family, in this environment"
        );

        // This is exactly what `raster_shaped` computes internally — assert
        // the decision directly so the failure message shows the wrong
        // synthesis outcome, not just a pixel-level side effect of it.
        let is_native = grid
            .font_stack
            .is_native_style_face(font_index, FontStyle::Italic);
        let synthesis = synthesis_for(&grid.font_cfg, italic_style, is_native);
        assert!(
            !synthesis.shear,
            "a shared fallback face must never get synthetic italic shear, but synthesis_for \
             returned shear=true (native_style_face={is_native}, font_cfg.synthetic_style.italic={})",
            grid.font_cfg.synthetic_style.italic
        );

        // Cross-check against the real raster path: a fallback face must
        // render upright regardless of style, so bearing/atlas size must not
        // shift between the upright and italic requests for the same glyph.
        let upright = grid.raster_shaped(italic_face, glyph_id, upright_style, 2);
        let italic = grid.raster_shaped(italic_face, glyph_id, italic_style, 2);
        assert_eq!(
            (upright.bearing, upright.atlas_size),
            (italic.bearing, italic.atlas_size),
            "a shared fallback face must not shift ink between upright and italic \
             rasterization: upright {:?}/{:?}, italic {:?}/{:?}",
            upright.bearing,
            upright.atlas_size,
            italic.bearing,
            italic.atlas_size
        );
    }

    /// Same defect on the bold axis: `synthesis_for` gates faux-embolden
    /// through the identical `native_style_face` parameter, so a fallback
    /// face resolved under a bold style is just as exposed to unwanted
    /// synthesis as the italic case above.
    #[test]
    fn fallback_face_never_gets_synthetic_embolden() {
        const FULLWIDTH_RPAREN: char = '\u{FF09}'; // '）'

        let mut grid = skip_if_no_font!(FontGrid::new(24.0, FontConfig::default()));

        if grid.primary_has_glyph(FULLWIDTH_RPAREN) {
            eprintln!("skipping: primary font itself renders U+FF09; no fallback face involved");
            return;
        }
        if !grid.has_glyph(FULLWIDTH_RPAREN) {
            eprintln!("skipping: no installed font can render U+FF09");
            return;
        }

        let bold_style = StyleKey {
            bold: true,
            italic: false,
        };

        let (font_index, _glyph_id) = grid.resolve_glyph_for_style(FULLWIDTH_RPAREN, bold_style);
        let bold_face = FaceId(font_index as u16);
        assert_ne!(
            bold_face,
            FaceId(0),
            "U+FF09 must resolve to a fallback face, not the primary family, in this environment"
        );

        let is_native = grid
            .font_stack
            .is_native_style_face(font_index, FontStyle::Bold);
        let synthesis = synthesis_for(&grid.font_cfg, bold_style, is_native);
        assert!(
            !synthesis.embolden,
            "a shared fallback face must never get synthetic embolden, but synthesis_for \
             returned embolden=true (native_style_face={is_native}, font_cfg.synthetic_style.bold={})",
            grid.font_cfg.synthetic_style.bold
        );
    }

    /// Guard rail in the OTHER direction: when the PRIMARY face genuinely
    /// lacks a native italic variant (so `resolve_glyph_for_style` falls
    /// back to the regular primary face itself, i.e. face index 0), synthetic
    /// italic must still be applied — the fix for the fallback-face defect
    /// above must not overcorrect and suppress this legitimate case. Whether
    /// the primary face has its own native italic is machine-dependent (it
    /// depends on which fonts are installed), so this test skips itself
    /// rather than asserting on a config it can't control.
    #[test]
    fn primary_face_without_native_italic_still_gets_synthetic_shear() {
        let mut grid = skip_if_no_font!(FontGrid::new(24.0, FontConfig::default()));

        let italic_style = StyleKey {
            bold: false,
            italic: true,
        };
        let (font_index, _glyph_id) = grid.resolve_glyph_for_style('A', italic_style);
        if font_index != 0 {
            eprintln!(
                "skipping: this environment's primary font has a distinct native italic face; \
                 cannot portably exercise the \"no native italic\" synthesis path"
            );
            return;
        }

        let is_native = grid
            .font_stack
            .is_native_style_face(font_index, FontStyle::Italic);
        assert!(
            !is_native,
            "sanity check: resolving italic 'A' to face index 0 should mean there is no \
             distinct native italic face"
        );
        let synthesis = synthesis_for(&grid.font_cfg, italic_style, is_native);
        assert!(
            synthesis.shear,
            "primary face lacking a native italic must still get synthetic italic shear \
             when font_cfg.synthetic_style.italic is on"
        );
    }

    /// Regression (DEC-1 — deliberate deviation from Ghostty; replaces the
    /// earlier `ordinary_text_glyph_is_not_shrunk_to_fit_its_span` pin that
    /// asserted the opposite): fit-to-cell is offered to every glyph, but the
    /// downscale only fires when a glyph's advance overshoots its span by more
    /// than 10%. An ordinary glyph whose natural raster already fits its cell
    /// (`M` at span=1 — Latin, well within a monospace advance) must therefore
    /// be left at its natural size, byte-for-byte, not shrunk. This guards the
    /// "in-width glyphs unchanged" half of the deviation.
    #[test]
    fn in_width_glyph_is_not_shrunk_by_fit_to_cell() {
        const LETTER_M: char = 'M';

        let mut grid = skip_if_no_font!(FontGrid::new(24.0, FontConfig::default()));
        if !grid.has_glyph(LETTER_M) {
            eprintln!("skipping: no installed font can render 'M'");
            return;
        }

        let style = StyleKey::default();
        let (font_index, glyph_id) = grid.resolve_glyph_for_style(LETTER_M, style);
        let face_id = FaceId(font_index as u16);

        // The natural (un-fitted) raster: same rasterizer `raster_shaped` uses,
        // but with `fit_width: None` so the downscale branch cannot trigger.
        let font_data = &grid.font_stack.faces()[font_index];
        let font = font_data.font_ref().expect("resolved face must parse");
        let natural = rasterize_with_variations(
            &mut ScaleContext::new(),
            font.into(),
            glyph_id,
            grid.px_size,
            &[],
            GlyphSynthesis::default(),
            None,
        );

        // Precondition: 'M' must genuinely fit its single cell in this font;
        // otherwise there is nothing to prove about the no-shrink path.
        assert!(
            natural.width as f32 <= grid.metrics.cell_w * 1.1,
            "test precondition: 'M' should fit a single cell ({:.1}px), natural width {}px",
            grid.metrics.cell_w,
            natural.width
        );

        // span=1 with fit-to-cell now enabled for all glyphs.
        let fitted = grid.raster_shaped(face_id, glyph_id, style, 1);

        assert_eq!(
            (natural.width, natural.height),
            (fitted.atlas_size[0] as u32, fitted.atlas_size[1] as u32),
            "an in-width glyph must keep its natural raster — fit-to-cell only shrinks glyphs \
             that overshoot their span by >10% (DEC-1): natural {}x{}, span=1-fitted {:?}",
            natural.width,
            natural.height,
            fitted.atlas_size
        );
    }

    /// Regression (DEC-1): a wide CJK glyph that fits its 2-cell span must also
    /// be left unshrunk. Complements `in_width_glyph_is_not_shrunk_by_fit_to_cell`
    /// (span=1, Latin) with the span=2 wide-cell case, confirming the no-shrink
    /// path holds regardless of span width.
    #[test]
    fn in_width_wide_cjk_glyph_is_not_shrunk_by_fit_to_cell() {
        const KANJI: char = '日'; // wide (span 2)

        let mut grid = skip_if_no_font!(FontGrid::new(24.0, FontConfig::default()));
        if !grid.has_glyph(KANJI) {
            eprintln!("skipping: no installed font can render U+65E5");
            return;
        }

        let style = StyleKey::default();
        let (font_index, glyph_id) = grid.resolve_glyph_for_style(KANJI, style);
        let face_id = FaceId(font_index as u16);

        let font_data = &grid.font_stack.faces()[font_index];
        let font = font_data.font_ref().expect("resolved face must parse");
        let natural = rasterize_with_variations(
            &mut ScaleContext::new(),
            font.into(),
            glyph_id,
            grid.px_size,
            &[],
            GlyphSynthesis::default(),
            None,
        );

        // Precondition: '日' fits its 2-cell span in this font.
        assert!(
            natural.width as f32 <= grid.metrics.cell_w * 2.0 * 1.1,
            "test precondition: '日' should fit a 2-cell span ({:.1}px), natural width {}px",
            grid.metrics.cell_w * 2.0,
            natural.width
        );

        let fitted = grid.raster_shaped(face_id, glyph_id, style, 2);

        assert_eq!(
            (natural.width, natural.height),
            (fitted.atlas_size[0] as u32, fitted.atlas_size[1] as u32),
            "an in-width wide glyph must keep its natural raster (DEC-1): natural {}x{}, \
             span=2-fitted {:?}",
            natural.width,
            natural.height,
            fitted.atlas_size
        );
    }

    /// Regression (Scout RCA, verified against Ghostty upstream): on macOS,
    /// Menlo genuinely ships a distinct Italic style file, and Ghostty
    /// renders italic text with that real face — never a synthetic shear
    /// over Menlo Regular. `font-kit` 0.14.3's CoreText backend misreports
    /// `Font::properties()` identically for every static Menlo face, so
    /// `face::handle_supports_style`'s italic check rejects the real Menlo
    /// Italic handle and `load_font_stack` never registers a
    /// `native_italic_face` for it. noa then falls back to Menlo Regular
    /// plus a synthetic shear, producing italic glyphs shaped differently
    /// from Ghostty's real italic Menlo (see the companion
    /// `primary_face_without_native_italic_still_gets_synthetic_shear` guard
    /// test above, which currently runs its body — not its skip branch —
    /// precisely because of this detection bug).
    #[cfg(target_os = "macos")]
    #[test]
    fn default_config_menlo_resolves_a_native_italic_face() {
        let mut grid = skip_if_no_font!(FontGrid::new(24.0, FontConfig::default()));

        let italic_style = StyleKey {
            bold: false,
            italic: true,
        };
        let (font_index, _glyph_id) = grid.resolve_glyph_for_style('A', italic_style);
        let is_native = grid
            .font_stack
            .is_native_style_face(font_index, FontStyle::Italic);
        let synthesis = synthesis_for(&grid.font_cfg, italic_style, is_native);

        assert!(
            !synthesis.shear,
            "default config (Menlo on macOS) must resolve 'A' under italic style to a \
             genuine native italic face, not synthesize shear over the regular face \
             (font_index={font_index}, native_style_face={is_native})"
        );
    }

    /// AC-WP2-06 support: `resolve_face` distinguishes a Latin-only face
    /// from whatever face a CJK codepoint resolves to, when a CJK-capable
    /// fallback is installed (the full row-segmentation assertion lives in
    /// `noa-render`, which calls this same method).
    #[test]
    fn resolve_face_distinguishes_latin_and_cjk_when_fallback_available() {
        let mut grid = skip_if_no_font!(FontGrid::new(24.0, FontConfig::default()));
        if !grid.has_glyph('日') {
            eprintln!("skipping: no installed font can render Japanese");
            return;
        }
        let latin_face = grid.resolve_face('A');
        let cjk_face = grid.resolve_face('日');
        assert_ne!(
            latin_face, cjk_face,
            "a CJK codepoint should resolve to a different face than plain Latin ASCII \
             when a CJK fallback face is installed"
        );
    }

    /// A set of visible codepoints any macOS system monospace font is expected
    /// to cover: printable ASCII plus the Latin-1 accented letters. Rasterizing
    /// all of them at a large pixel size is enough distinct ink to overflow the
    /// small initial atlas and force the on-demand growth path.
    fn atlas_pressure_chars() -> Vec<char> {
        ('!'..='~').chain('\u{00C0}'..='\u{00FF}').collect()
    }

    /// Assert a rasterized glyph sits fully inside the atlas that currently
    /// backs it — the invariant the renderer's UV mapping relies on. A zero
    /// sized region means "nothing to draw" (unmapped/space) and is not packed.
    fn assert_glyph_in_bounds(grid: &FontGrid, info: GlyphInfo) {
        if info.atlas_size == [0, 0] {
            return;
        }
        let (w, h) = if info.color {
            grid.color_atlas_size()
        } else {
            grid.mask_atlas_size()
        };
        let right = info.atlas_pos[0] as u32 + info.atlas_size[0] as u32;
        let bottom = info.atlas_pos[1] as u32 + info.atlas_size[1] as u32;
        assert!(
            right <= w && bottom <= h,
            "glyph at {:?}+{:?} escapes its {:?} atlas of size {:?}",
            info.atlas_pos,
            info.atlas_size,
            if info.color { "color" } else { "mask" },
            (w, h)
        );
    }

    /// Copy the mask-atlas ink covered by `info` (row-major, 1 byte/px).
    fn copy_mask_glyph_ink(grid: &FontGrid, info: GlyphInfo) -> Vec<u8> {
        let (w, _h) = grid.mask_atlas_size();
        let data = grid.mask_atlas_data();
        let mut out =
            Vec::with_capacity((info.atlas_size[0] as usize) * (info.atlas_size[1] as usize));
        for row in 0..info.atlas_size[1] as usize {
            let y = info.atlas_pos[1] as usize + row;
            let start = y * w as usize + info.atlas_pos[0] as usize;
            out.extend_from_slice(&data[start..start + info.atlas_size[0] as usize]);
        }
        out
    }

    /// Regression for the reduced initial atlas dimensions (mask/color now start
    /// well below the historic fixed 1024²): a warmup workload that exceeds the
    /// initial size must drive the atlas growth path — via the real production
    /// `FontGrid::new` init, not the capped-for-tests constructor — rather than
    /// panicking or handing back out-of-bounds placements. Every packed glyph
    /// stays inside its backing atlas the whole way through the grow.
    #[test]
    fn small_initial_atlas_grows_under_glyph_pressure_and_keeps_placements_in_bounds() {
        // A large pixel size makes each glyph big enough that the printable
        // ASCII + Latin-1 working set overflows the small initial atlas and
        // forces at least one growth, without coupling to the exact init dims.
        let mut grid = skip_if_no_font!(FontGrid::new(128.0, FontConfig::default()));
        let initial = grid.mask_atlas_size();

        for ch in atlas_pressure_chars() {
            let info = grid.get_or_raster(ch);
            assert_glyph_in_bounds(&grid, info);
        }

        let grown = grid.mask_atlas_size();
        assert!(
            grown.0 > initial.0 || grown.1 > initial.1,
            "glyph pressure should grow the mask atlas beyond its initial {initial:?}, got {grown:?}"
        );
    }

    /// Regression: a glyph packed before an atlas growth must keep both its
    /// atlas position and its pixels across the reallocation — that is what
    /// keeps a cached `GlyphInfo`'s UVs pointing at the right ink after the
    /// smaller initial atlas grows. Exercises the production init path so the
    /// reduced initial dims are what actually forces the grow.
    #[test]
    fn cached_glyph_survives_atlas_growth_at_stable_position() {
        let mut grid = skip_if_no_font!(FontGrid::new(128.0, FontConfig::default()));

        let anchor = grid.get_or_raster('A');
        if anchor.atlas_size == [0, 0] {
            eprintln!("skipping: installed font did not rasterize 'A'");
            return;
        }
        assert!(!anchor.color, "ASCII 'A' must live in the R8 mask atlas");
        let ink_before = copy_mask_glyph_ink(&grid, anchor);
        let size_before = grid.mask_atlas_size();

        for ch in atlas_pressure_chars() {
            if ch != 'A' {
                grid.get_or_raster(ch);
            }
        }
        assert_ne!(
            grid.mask_atlas_size(),
            size_before,
            "test needs the atlas to actually grow to exercise pixel preservation"
        );

        let anchor_after = grid.get_or_raster('A');
        assert_eq!(
            anchor_after.atlas_pos, anchor.atlas_pos,
            "a cached glyph must keep its atlas position across growth"
        );
        assert_eq!(anchor_after.atlas_size, anchor.atlas_size);
        assert_glyph_in_bounds(&grid, anchor_after);
        assert_eq!(
            copy_mask_glyph_ink(&grid, anchor_after),
            ink_before,
            "glyph pixels must survive the atlas grow's row-by-row copy"
        );
    }
}
