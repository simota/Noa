//! Shared state types owned by the `app` module.
//!
//! Keeping these containers separate from `app.rs` leaves the main file focused
//! on app construction, rendering, and lifecycle methods while preserving the
//! existing sibling-module access pattern.

use std::cell::RefCell;
use std::path::PathBuf;

use super::*;

/// App-wide GPU and glyph state shared by every tab/window.
pub(super) struct GpuState {
    pub(super) instance: wgpu::Instance,
    pub(super) adapter: wgpu::Adapter,
    pub(super) device: wgpu::Device,
    pub(super) queue: wgpu::Queue,
    /// Format-keyed shared pipeline sets: every `Renderer` (tab, quick
    /// terminal, sidebar band, palette, overview labels) draws with the same
    /// three pipelines per format, so each is compiled once and cloned out.
    pub(super) pipelines: noa_render::PipelineCache,
    /// Format-keyed shared atlas textures for the app-wide terminal font.
    pub(super) font_atlases: noa_render::GlyphAtlasCache,
    /// Every live terminal grid, keyed by pixel size (see `font_cache`).
    /// Windows look theirs up by their own scale factor, so windows on
    /// displays with different scale factors are each crisp, and windows
    /// sharing a scale share one grid.
    pub(super) fonts: super::font_cache::FontGridMap,
    /// Dedicated, smaller font for the session sidebar (mockup-dense typography,
    /// [`SIDEBAR_FONT_POINT_SIZE`]), sized independently of the terminal font
    /// and rebuilt on a scale change alongside `font`.
    /// Every live sidebar/UI grid; same contract as `fonts`.
    pub(super) sidebar_fonts: super::font_cache::FontGridMap,
    /// Format-keyed shared atlas textures for the dedicated sidebar/UI font.
    pub(super) sidebar_font_atlases: noa_render::GlyphAtlasCache,
    pub(super) theme: Theme,
    /// The theme-settings-ui live-preview override (R-6): when `Some`, every
    /// draw-path theme read must go through [`active_theme`] instead of
    /// `theme` directly, so a picker highlight change is visible without
    /// mutating `theme` itself (Esc discards the preview for free). Written
    /// by `App::sync_theme_settings_preview` as the overlay's theme-list
    /// highlight moves, and cleared on close/commit.
    pub(super) preview_theme: Option<Theme>,
    /// The chrome-color-baked GPU resources (sidebar band/cards/tints), grouped
    /// so a runtime theme swap (theme-settings-ui R-13) can invalidate all of
    /// them in one call — see [`ChromeTextures::reset`].
    pub(super) chrome_textures: ChromeTextures,
    /// Single reused `Renderer` that rasterizes the open command palette's block
    /// (query + list) as terminal cells into `chrome_textures.palette_scratch`,
    /// then composited as one rounded card (H). Built lazily for the first
    /// window's format. Not theme-color-baked itself (it draws whatever the
    /// current theme/`OverlayStyle` says each frame), so it lives outside
    /// [`ChromeTextures`] — only the scratch texture it draws into does.
    pub(super) palette_renderer: Option<Renderer>,
    /// Rounded-card pipeline reused to composite the rasterized palette block as
    /// a single rounded card (rounded corners + border + drop shadow, H).
    pub(super) palette_card: Option<OverviewChromeCardPipeline>,
    pub(super) idle_ember_card: Option<OverviewChromeCardPipeline>,
    pub(super) idle_ember_texture: Option<(
        PixelSize,
        wgpu::TextureFormat,
        wgpu::Texture,
        wgpu::TextureView,
    )>,
    pub(super) idle_ember_pixels: Vec<u8>,
    pub(super) idle_ember_pose: Option<crate::idle_ember::Pose>,
    /// The interior pixel padding the current `palette_renderer` was built
    /// with; the renderer is rebuilt when this drifts (font size change).
    pub(super) palette_padding: noa_core::GridPadding,
    /// The terminal pixel size the current `palette_renderer` was built for.
    /// Modal cards rasterize terminal cells, so the shared renderer must be
    /// rebuilt when it is asked to draw into a window of a different scale —
    /// otherwise the card carries another window's glyph size and atlas.
    pub(super) palette_font_px: f32,
    /// 1x1 translucent-black texture drawn as a full-pane card behind the
    /// palette; the modal scrim dimming the pane underneath.
    pub(super) palette_scrim: Option<(wgpu::Texture, wgpu::TextureView)>,
    /// 1x1 fully transparent texture, the source for the modal card's
    /// drop-shadow pass. The shadow pass exists only for the glow *outside*
    /// the card shape, and `card.wgsl` returns that glow before it samples
    /// the source at all — so a transparent source makes the pass contribute
    /// nothing inside the card, leaving the fill to the single pass that
    /// carries it (see `sidebar::palette::composite_modal_card`).
    pub(super) palette_shadow_source: Option<(wgpu::Texture, wgpu::TextureView)>,
}

/// The single chokepoint every draw-path theme read must go through
/// (theme-settings-ui R-6): the live-preview theme while one is active,
/// otherwise the committed theme. `Theme::resolve_with_colors` and
/// `OverlayStyle::from_theme` are called on this function's output, not on
/// `GpuState::theme` directly, so a preview swap is visible everywhere those
/// are used without touching any `Terminal`'s `TerminalColors` (AC-1/AC-2).
///
/// Takes the two fields by reference rather than `&GpuState` (an
/// `impl GpuState` method, as one might expect) because most draw call
/// sites resolve the theme in the same expression as an `&mut` borrow of a
/// sibling `GpuState` field (`font`, `chrome_textures`, ...); a `&self`
/// method would borrow the whole struct and break the disjoint field
/// borrows those call sites already rely on. Called as
/// `active_theme(&gpu.theme, &gpu.preview_theme)`.
pub(super) fn active_theme<'a>(theme: &'a Theme, preview_theme: &'a Option<Theme>) -> &'a Theme {
    preview_theme.as_ref().unwrap_or(theme)
}

/// The chrome-color-baked GPU resources that a runtime theme change
/// invalidates in one shot (theme-settings-ui R-13): each is lazily
/// (re)built by the existing draw path the first time it is used after
/// being `None`, so [`reset`](Self::reset) alone is enough to force every
/// one of them to pick up the newly swapped [`crate::chrome`] palette /
/// theme on the next redraw. No GPU device is needed to construct or reset
/// this struct — only the lazy-init draw path (unchanged by this type)
/// touches the device.
#[derive(Default)]
pub(super) struct ChromeTextures {
    /// Single reused `Renderer` that rasterizes the whole sidebar band as
    /// synthetic terminal cells (Omen T3: one renderer for every card, never
    /// per-card). Built lazily for the first window's surface format.
    pub(super) sidebar_renderer: Option<Renderer>,
    /// Rounded-card pipeline reused while composing the cached sidebar band:
    /// card/menu/button/divider scratch textures are stamped into the offscreen
    /// band texture with straight RGBA replacement, then that one band texture
    /// is composited onto the window surface below.
    pub(super) sidebar_card: Option<OverviewChromeCardPipeline>,
    /// Alpha-blending variant used only for the band backdrop composite: the
    /// band texture is transparent outside its text runs, so blending lets the
    /// pane pass's clear color + background image show through untouched (the
    /// band background is literally the panes' background), while the replace
    /// pipeline above stays in charge of cards/menu/divider whose translucency
    /// must settle to `background-opacity` exactly.
    pub(super) sidebar_band_card: Option<OverviewChromeCardPipeline>,
    /// The final sidebar band texture, cached with its size so it is reused
    /// frame-to-frame and only reallocated when the band dimensions change (a
    /// window resize or sidebar-width change). On a sidebar raster-cache hit,
    /// this already contains the band, cards, menu, divider, and toolbar.
    pub(super) sidebar_band: Option<(PixelSize, wgpu::Texture, wgpu::TextureView)>,
    /// The exact input key that produced [`sidebar_band`](Self::sidebar_band).
    /// When the next redraw sees the same key and the texture still exists, it
    /// skips every synthetic-terminal raster pass and only composites the
    /// cached band texture onto the window surface.
    pub(super) sidebar_raster_cache_key: Option<super::sidebar::SidebarRasterCacheKey>,
    /// Reused scratch texture for one rounded session card (inset x card
    /// height): each visible card is rendered into it then composited as a
    /// rounded card in turn, so a single texture serves every card without a
    /// per-card allocation (Omen T3: still one renderer, one card texture).
    pub(super) sidebar_card_tex: Option<(PixelSize, wgpu::Texture, wgpu::TextureView)>,
    /// Reused scratch texture for the open card `...` menu popup, composited above
    /// the cards so a rounded card can never hide it.
    pub(super) sidebar_menu_tex: Option<(PixelSize, wgpu::Texture, wgpu::TextureView)>,
    /// Reused scratch texture for the toolbar `+` button tile, composited as a
    /// small rounded chrome card with a border (and an accent ring on hover).
    /// Refilled with the glyph color to also composite the two `+` bars.
    pub(super) sidebar_button_tex: Option<(PixelSize, wgpu::Texture, wgpu::TextureView)>,
    /// Reused scratch texture for the hairline divider at the sidebar/pane
    /// edge; the soft shadow comes from the band glow.
    pub(super) sidebar_divider_tex: Option<(PixelSize, wgpu::Texture, wgpu::TextureView)>,
    /// Reused scratch texture for the drag-reorder drop-indicator line: a solid
    /// `CHROME_ACCENT` strip composited at the insertion gap during an active
    /// card drag.
    pub(super) sidebar_drop_tex: Option<(PixelSize, wgpu::Texture, wgpu::TextureView)>,
    /// Reused scratch texture for the categorical per-card status rail,
    /// composited along a card's left edge and refilled with each state color.
    pub(super) sidebar_accent_tex: Option<(PixelSize, wgpu::Texture, wgpu::TextureView)>,
    /// Reused solid-color scratch for the actual `OSC 9;4` progress track and
    /// fill drawn along the bottom of session cards.
    pub(super) sidebar_progress_tex: Option<(PixelSize, wgpu::Texture, wgpu::TextureView)>,
    /// Reused scratch texture for subtle horizontal rules between flat sidebar
    /// card rows.
    pub(super) sidebar_rule_tex: Option<(PixelSize, wgpu::Texture, wgpu::TextureView)>,
    /// The palette block texture, cached with its size so it is reused
    /// frame-to-frame and only reallocated when the block dimensions change.
    pub(super) palette_scratch: Option<(PixelSize, wgpu::Texture, wgpu::TextureView)>,
    /// The non-macOS in-window tab bar strip, cached like `palette_scratch`.
    pub(super) tab_bar_scratch: Option<(PixelSize, wgpu::Texture, wgpu::TextureView)>,
    /// The non-macOS right-click menu card, cached like `palette_scratch`.
    pub(super) context_menu_scratch: Option<(PixelSize, wgpu::Texture, wgpu::TextureView)>,
    /// 1x1 opaque theme-tinted texture for pane scrollbars; each thumb and
    /// track takes its opacity when drawn.
    pub(super) scrollbar_tex: Option<(wgpu::Texture, wgpu::TextureView)>,
    pub(super) moving_divider_tex: Option<(wgpu::Texture, wgpu::TextureView)>,
    /// 1x1 translucent-white texture for the `visual-bell` full-window flash.
    pub(super) bell_flash_tex: Option<(wgpu::Texture, wgpu::TextureView)>,
    /// Debug-only instrumentation for NFR-2 (no rebuild while scrubbing the
    /// theme list; exactly one batch of rebuilds on confirm): incremented by
    /// [`record_rebuild`](Self::record_rebuild) at each lazy-init call site
    /// when that site actually (re)builds its GPU resource. Absent in release
    /// builds — it exists only to be asserted on in tests/manual checks.
    #[cfg(debug_assertions)]
    rebuild_count: std::sync::atomic::AtomicUsize,
}

impl ChromeTextures {
    /// Drop every chrome-baked GPU resource back to `None`. The next redraw's
    /// existing lazy-init checks (`is_none()`/`is_none_or(...)`) then rebuild
    /// each one from the (by then already-swapped) theme/chrome palette —
    /// this method itself never touches a `wgpu::Device` and needs none to
    /// run, so it is unit-testable without a GPU (AC-20).
    ///
    /// Called once per successful theme-settings commit
    /// (`App::commit_theme_settings`, R-12/R-13), after the config write and
    /// the chrome palette swap, and never during picker scrubbing (NFR-2) —
    /// nothing in the pure `theme_settings` module holds a reference to this
    /// type at all, so a highlight change has no way to reach it.
    pub(super) fn reset(&mut self) {
        self.sidebar_renderer = None;
        self.sidebar_card = None;
        self.sidebar_band_card = None;
        self.sidebar_band = None;
        self.sidebar_raster_cache_key = None;
        self.sidebar_card_tex = None;
        self.sidebar_menu_tex = None;
        self.sidebar_button_tex = None;
        self.sidebar_divider_tex = None;
        self.sidebar_drop_tex = None;
        self.sidebar_accent_tex = None;
        self.sidebar_progress_tex = None;
        self.sidebar_rule_tex = None;
        self.palette_scratch = None;
        self.tab_bar_scratch = None;
        self.context_menu_scratch = None;
        self.scrollbar_tex = None;
        self.moving_divider_tex = None;
        self.bell_flash_tex = None;
        // `rebuild_count` is deliberately left untouched — it counts total
        // lazy-init rebuilds across the process lifetime (AC-18 asserts it
        // stays flat during scrubbing and rises by one batch per confirm),
        // not "rebuilds since the last reset".
    }

    /// Record one lazy-init rebuild (debug builds only). Call this exactly
    /// where an existing lazy-init call site observes its guard condition
    /// true and is about to (re)build the GPU resource — never on the common
    /// path where the resource is already valid and reused as-is. Scrubbing
    /// the theme list never hits a rebuild path (nothing invalidates these
    /// slots), so the counter only moves after a [`reset`](Self::reset).
    #[cfg(debug_assertions)]
    pub(super) fn record_rebuild(&self) {
        self.rebuild_count
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    /// Total lazy-init rebuilds observed so far (debug builds only). Not yet
    /// read outside tests — the GUI-integrated AC-18 scrub/confirm assertion
    /// lands with the increment that wires the live theme-settings overlay.
    #[cfg(debug_assertions)]
    #[allow(dead_code)]
    pub(super) fn rebuild_count(&self) -> usize {
        self.rebuild_count
            .load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// Identifies one logical window, i.e. one AppKit tab group. Every native tab
/// ([`WindowState`]) carries the id of the window it belongs to; tabs sharing an
/// id are tabbed together on macOS, while a fresh id starts a separate native
/// window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct WindowGroupId(pub(super) u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HostFocus {
    Follows,
    Stays,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct TabFocus {
    pub(super) focused: PaneId,
    pub(super) hovered: Option<PaneId>,
    pub(super) zoomed: Option<PaneId>,
    pub(super) zoom_anim: Option<split_tree::SplitZoomAnim>,
}

impl HostFocus {
    pub(super) fn after_arrival(self, before: TabFocus, arrived: PaneId) -> TabFocus {
        match self {
            Self::Follows => TabFocus {
                focused: arrived,
                hovered: Some(arrived),
                zoomed: None,
                zoom_anim: None,
            },
            Self::Stays => before,
        }
    }

    pub(super) fn after_pane_close(
        self,
        focused: PaneId,
        closed: PaneId,
        next_split: PaneId,
    ) -> PaneId {
        if self == Self::Stays && focused != closed {
            focused
        } else {
            next_split
        }
    }

    pub(super) fn after_float_toggle(
        self,
        toggled: PaneId,
        now: crate::floating::FloatState,
        focused: PaneId,
        focused_is_collapsed: bool,
        split_focus: PaneId,
    ) -> Option<PaneId> {
        if now == crate::floating::FloatState::Collapsed {
            (focused == toggled).then_some(split_focus)
        } else {
            (self == Self::Follows || focused_is_collapsed).then_some(toggled)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct TabPlace {
    pub(super) tab: WindowId,
    pub(super) group: WindowGroupId,
}

impl TabPlace {
    pub(super) fn keyboard_follows_pane(
        self,
        pane_is_now_in: Self,
        can_focus_a_window_behind: bool,
    ) -> Option<WindowId> {
        let stays_in_its_window = pane_is_now_in.group == self.group;
        (pane_is_now_in != self && (stays_in_its_window || can_focus_a_window_behind))
            .then_some(pane_is_now_in.tab)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HeldBy {
    Pane(PaneId),
    Overlay,
}

impl HeldBy {
    pub(super) fn is_now_in(
        self,
        was_in: WindowId,
        tab_of: impl FnOnce(PaneId) -> Option<WindowId>,
    ) -> Option<WindowId> {
        match self {
            Self::Pane(pane) => tab_of(pane),
            Self::Overlay => Some(was_in),
        }
    }
}

pub(super) struct HeldFocus {
    pane: PaneId,
    by: HeldBy,
    place: TabPlace,
    #[cfg(target_os = "macos")]
    window: Arc<Window>,
}

impl App {
    pub(super) fn held_focus(&self) -> Option<HeldFocus> {
        let tab = self.focused?;
        let state = self.windows.get(&tab)?;
        Some(HeldFocus {
            pane: state.focused_pane,
            by: if self.overlay_has_the_keyboard(tab) {
                HeldBy::Overlay
            } else {
                HeldBy::Pane(state.focused_pane)
            },
            place: TabPlace {
                tab,
                group: state.group,
            },
            #[cfg(target_os = "macos")]
            window: state.window.clone(),
        })
    }

    pub(super) fn end_composition_of_leaving_pane(
        &mut self,
        tab: WindowId,
        pane: PaneId,
        held: Option<&HeldFocus>,
    ) {
        let an_overlay_composes = held.is_some_and(|held| held.by == HeldBy::Overlay);
        let Some(state) = self.windows.get_mut(&tab) else {
            return;
        };
        if state.focused_pane == pane {
            let losing_preedit = state.end_pane_preedit(pane);
            if !(an_overlay_composes || state.background_tab) {
                split_ops::reset_ime_for_focus_switch(&state.window, losing_preedit);
            }
        }
    }

    pub(super) fn keep_held_focus(&mut self, held: HeldFocus) {
        let tab_of = |pane| {
            let mut tabs = self.windows.iter();
            let (tab, _) = tabs.find(|(_, state)| state.surfaces.contains_key(&pane))?;
            Some(*tab)
        };
        let follows_to = held.by.is_now_in(held.place.tab, tab_of).and_then(|tab| {
            let group = self.windows.get(&tab)?.group;
            held.place
                .keyboard_follows_pane(TabPlace { tab, group }, cfg!(target_os = "macos"))
        });
        let Some(tab) = follows_to else {
            return;
        };
        self.focus_pane(tab, held.pane);
        if self
            .windows
            .get(&tab)
            .is_some_and(|state| state.background_tab)
        {
            self.activate_tab(tab);
        }
        self.focused = Some(tab);
        #[cfg(target_os = "macos")]
        if let Some(state) = self.windows.get(&tab) {
            crate::macos_window::hand_keyboard_over_in_place(&held.window, &state.window);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TabOpening {
    Front,
    Behind { beside: WindowId },
}

/// Whether a spawned tab joins the focused window or opens a new one; the only
/// difference between `New Tab` (`cmd+t`) and `New Window` (`cmd+n`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SpawnTarget {
    /// Join the focused window's tab group (a fresh group if nothing is
    /// focused, e.g. the very first tab at startup).
    CurrentWindow,
    /// Always start a fresh tab group / native window.
    NewWindow,
}

/// State for one native tab. On macOS, each tab is an NSWindow in the same
/// AppKit tab group; winit still reports them as distinct `WindowId`s.
pub(super) struct WindowState {
    pub(super) window: Arc<Window>,
    /// The pixel size this window rasterizes glyphs at
    /// (`point_size * scale_factor`). The key into `GpuState::fonts` and,
    /// through `noa_render::GlyphAtlasCache`, into its glyph atlas set.
    /// Updated on a scale change and on a runtime font-size change.
    pub(super) font_px: f32,
    /// The logical window (AppKit tab group) this tab belongs to.
    pub(super) mirror: Option<mirror_windows::MirrorTab>,
    pub(super) group: WindowGroupId,
    /// This tab's stable AppleScript id (agent-automation L2.1), allocated
    /// from `macos_applescript::alloc_tab_id` — or pre-allocated by the AE
    /// handler for a scripted `new tab`/`new window`.
    pub(super) tab_id: u64,
    /// This tab's panes in the accessibility tree (agent-automation
    /// REQ-014), kept in line with the split layout by
    /// `App::sync_accessibility`.
    pub(super) ax: crate::macos_accessibility::WindowAx,
    pub(super) surface: Arc<wgpu::Surface<'static>>,
    pub(super) surface_config: wgpu::SurfaceConfiguration,
    pub(super) renderer: Renderer,
    pub(super) split_tree: SplitTree,
    /// The logical split zoom: changes at toggle time, before any
    /// transition finishes. Written only by `toggle_split_zoom` and
    /// [`WindowState::set_zoom_instant`].
    pub(super) zoomed: Option<PaneId>,
    /// The in-flight split zoom transition, if any
    /// (`docs/specs/split-zoom-animation.md`). Read through
    /// [`WindowState::live_split_zoom_anim`], which drops a tween whose pane
    /// left the tree; cleared by `tick_split_zoom_anims` once it ends.
    pub(super) split_zoom_anim: Option<split_tree::SplitZoomAnim>,
    pub(super) focused_pane: PaneId,
    /// The split pane that last held focus: where focus returns when a float
    /// closes, collapses or hides (floating-panes "復帰先ペイン"). Equals
    /// `focused_pane` unless a float has focus.
    pub(super) return_pane: PaneId,
    /// This tab's floats. Their `Surface`s live in `surfaces` beside the
    /// split panes'; `split_tree` never names them.
    pub(super) floats: crate::floating::FloatSet,
    pub(super) float_drag: Option<crate::floating::FloatDrag>,
    /// Each visible float's title strip, rendered as a one-row terminal.
    pub(super) float_strips: HashMap<PaneId, super::floating::FloatStrip>,
    /// The last title-strip press, for double-click detection.
    pub(super) float_strip_click: Option<(PaneId, Instant)>,
    /// A float's strip, button or edge took the left press whose release is
    /// still to come.
    pub(super) float_press_consumed: bool,
    pub(super) surfaces: HashMap<PaneId, Surface>,
    pub(super) last_mouse_pane: Option<PaneId>,
    /// The modal last seen owning this window's typing (`None`: the
    /// focused pane); see `App::sync_ime_input_target`.
    #[cfg(target_os = "macos")]
    pub(super) ime_target: Option<ModalImeTarget>,
    /// The pane that received the live left-button press. Motion and the
    /// matching release route to it even when the pointer has crossed into a
    /// sibling split (xterm/Ghostty grab semantics); `None` outside a press.
    pub(super) mouse_capture_pane: Option<PaneId>,
    pub(super) last_mouse_point: Option<split_tree::Point>,
    /// Raw physical pointer position from the most recent `CursorMoved`.
    /// Kept alongside `last_mouse_point`/`last_mouse_pane` for handlers that
    /// need the exact pixel position rather than an already-hit-tested grid
    /// cell — the Quick Look force-click gesture (`TouchpadPressure`) carries
    /// no position of its own.
    pub(super) last_mouse_physical_position: Option<PhysicalPosition<f64>>,
    pub(super) active_split_drag: Option<SplitResizeDrag>,
    /// The scrollbar the pointer is over, and the thumb it holds.
    pub(super) scrollbar: scrollbar::Pointer,
    /// Modifier state tracked by winit for this native window's view.
    pub(super) modifiers: ModifiersState,
    pub(super) key_modifiers: input::KeyModifierState,
    pub(super) occluded: bool,
    /// Off macOS, set while this tab sits behind a sibling in a shared OS
    /// window (see `linux_tabs`). Such a tab is also `occluded`, but it does
    /// not own the shared surface, so it must never (re)configure it.
    pub(super) background_tab: bool,
    /// Whether this window was *created* with `with_transparent(true)`.
    /// AppKit fixes a window's opacity at creation — a window built opaque
    /// can never become see-through in place, and one built transparent
    /// stays capable of it — so this, not the current effective
    /// `background-opacity`, is what decides whether a transparency change
    /// can preview live (R-11's gate, `ThemeSettings::opaque_at_startup`).
    /// Recomputing it from the live opacity would misreport both directions:
    /// a `glassmorphism` on-level arriving by config reload lowers the
    /// opacity without making an opaque window transparent, and turning it
    /// back off raises the opacity in a window that is still perfectly
    /// capable of transparency.
    pub(super) created_transparent: bool,
    pub(super) title: String,
    /// Whether the label last pushed for this tab carried the zoom mark
    /// (`zoom_tab_title`). `title` stays the raw resolved title; this mirror
    /// is what `refresh_window_title` compares `zoomed.is_some()` against.
    pub(super) title_zoom_mark: bool,
    /// Whether the label last pushed for this tab carried
    /// [`super::helpers::WAIT_TAB_MARK`] (a pane waits on the person).
    pub(super) title_wait_mark: bool,
    /// A user-set tab title (tab-title REQ-TTL-2/5). While `Some`, it masks
    /// the shell-driven title on the native tab label and overview tile;
    /// `Terminal.title` keeps tracking OSC 0/2 underneath so clearing the
    /// override reveals the *latest* shell title.
    pub(super) title_override: Option<String>,
    /// The last raw `Terminal.cwd` observed for the focused pane, used as the
    /// titlebar proxy icon's diff-cache key (REQ-PXI-4). Deliberately the raw
    /// cwd, not the config-gated resolved path: keying on the raw value means
    /// a config-only `visible`/`hidden` toggle with no cwd change never
    /// re-triggers the native setter (REQ-PXI-6 — see `render.rs`).
    pub(super) proxy_icon_cwd: Option<String>,
    /// The last `TouchpadPressure` stage seen for this window (REQ-QLK-1), so
    /// only the transition *into* stage 2 fires Quick Look — repeated
    /// pressure samples already at stage 2 must not retrigger it.
    pub(super) last_touchpad_stage: i64,
    /// Per-tab opt-in for agent CLI prompt auto approval. Split panes in the
    /// same native tab share this flag with their io threads.
    pub(super) auto_approve_enabled: Arc<AtomicBool>,
    /// This tab's shared redraw-floor clock (`RedrawFloor`), handed to every
    /// pane's io thread it spawns so an N-pane split earns at most one
    /// floored redraw wake per floor window instead of one per pane. Its
    /// interval is refreshed from the window's monitor refresh rate on
    /// creation and on monitor changes.
    pub(super) redraw_floor: crate::io_thread::RedrawFloor,
    /// Vertical scroll offset (px) of the sidebar card list (FR-15), clamped to
    /// `[0, content_h - viewport_h]` when consumed by the layout.
    pub(super) sidebar_scroll: u32,
    /// Whether the pointer is currently over the toolbar `+` button, driving its
    /// hover style (brighter fill + accent ring) and the pointer cursor icon.
    pub(super) sidebar_button_hover: bool,
    /// The card the pointer is currently over, driving its hover style (a
    /// lifted face + a visible `…` glyph). `None` while no card is hovered or
    /// a drag-reorder is active.
    pub(super) sidebar_card_hover: Option<SessionCardId>,
    /// The card whose `...` menu popup is open in this window (FR-7), or `None`.
    pub(super) sidebar_menu: Option<SessionCardId>,
    /// An in-flight sidebar card drag-reorder, or `None`.
    pub(super) sidebar_drag: Option<SidebarDrag>,
    /// Set when a left press was consumed by Cmd+click-to-open, so only the
    /// matching release is swallowed.
    pub(super) link_click_in_flight: bool,
    /// File paths currently being dragged over the window. `winit` emits
    /// multi-file drops as one event per path, so this lets us paste the
    /// hovered batch once instead of duplicating paths on drop.
    pub(super) file_drop: FileDropState,
    /// Leading+trailing throttle for this window's grid reflow + pty winsize
    /// (item 1). A continuous drag-resize relayouts on every cell-width
    /// boundary; without this, each would run `Terminal::resize`'s two-pass
    /// scrollback reflow under the terminal lock, freezing both the main and io
    /// threads on deep scrollback. The first size applies live; the rest
    /// coalesce to ~one per interval, and the final size always lands via
    /// `App::tick_resize_throttle`. Only the reflow + winsize are throttled —
    /// pane rects and pixel metrics stay live (see `apply_pane_layout_live`).
    pub(super) resize_throttle: crate::debounce::Throttle<Vec<(PaneId, GridSize)>>,
    pub(super) operating_side: operating_side::OperatingSide,
    /// The focused pane's last laid-out grid size, for the resize-overlay
    /// change check (`resize-overlay = after-first` skips the first layout).
    pub(super) last_grid: Option<(PaneId, (u16, u16))>,
    /// The inner sizes `CSI 8 t` requested that the window system has not
    /// acknowledged with `Resized` yet, oldest first. Only filled off macOS,
    /// where the resize is asynchronous (see `acknowledge_window_resize`).
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub(super) vt_resize_pending: Vec<PhysicalSize<u32>>,
    /// The single transient-toast slot (R-31/ADR-5): the `cols × rows`
    /// resize overlay and the theme-settings-v2 commit Undo toast share
    /// this one slot, tagged by [`ToastKind`] — a new toast of either kind
    /// always replaces whatever was showing (spec's documented edge case:
    /// "a newer toast replaces an older one").
    pub(super) resize_overlay: Option<Toast>,
    /// `visual-bell`: the full-window flash stays up until this instant.
    pub(super) bell_flash_until: Option<Instant>,
    /// Last-synced native (AppKit) overlay model hashes — palette, theme
    /// settings, confirm dialog, toast. Plain data on every platform; only
    /// the macOS redraw path feeds it.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(super) native_overlays: crate::macos_overlay::NativeOverlayCache,
    /// The `(theme bg, opacity bits)` last applied via
    /// `set_window_background_color`, so `redraw` only touches the NSWindow
    /// when the value actually changes. Re-setting it every frame is not
    /// free: each `setBackgroundColor:` dirties the window's backdrop layer,
    /// dragging a full AppKit layout + CA commit into every cursor-blink
    /// frame (measured as the largest single main-thread idle cost).
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(super) applied_window_bg: Option<(noa_core::Rgb, u32)>,
    /// Last time this window's pane cache was refreshed while occluded (tab
    /// switch stall fix). `None` means no background refresh has run yet
    /// since this window last became occluded — the throttle in
    /// `background_refresh_decision` treats that as immediately due.
    pub(super) bg_refresh_last: Option<Instant>,
    /// Set on `WindowEvent::Occluded(false)`; consumed by the very next
    /// `redraw()` call, which presents whatever the renderer already has
    /// cached (possibly refreshed in the background while occluded, up to
    /// `BG_REFRESH_INTERVAL` stale) instead of forcing a full pane-cache
    /// rebuild synchronously on the reveal frame. That redraw always requests
    /// a follow-up frame to catch the cache up.
    pub(super) reveal_fast_path_pending: bool,
}

/// How long the `cols × rows` resize toast stays up after the last grid
/// change (Ghostty's `resize-overlay-duration` default).
pub(super) const RESIZE_OVERLAY_DURATION: Duration = Duration::from_millis(750);

/// Coalescing interval for the grid-reflow throttle (`WindowState::
/// resize_throttle`). At most one scrollback reflow + pty winsize per this
/// window during a continuous drag-resize; the leading and trailing edges
/// still fire. Chosen in the ~75-90ms band: short enough that live-resize feel
/// stays close to Ghostty's, long enough to keep a deep-scrollback reflow from
/// running on every cell-width boundary.
pub(super) const RESIZE_REFLOW_THROTTLE_INTERVAL: Duration = Duration::from_millis(80);

/// Trailing-edge debounce gap for the native-tab-title re-assert
/// (`App::native_tab_title_flush_deadline`, reviewer P2 round 2): unlike
/// [`RESIZE_REFLOW_THROTTLE_INTERVAL`] (a periodic *throttle* that still
/// fires mid-drag), this is a pure *debounce* — every relayout pushes the
/// deadline back, so a continuous divider drag (whose `Resized` events land
/// well under this gap apart) coalesces to exactly one all-window AppKit
/// pass after the drag goes quiet. Reuses the same 150ms window as
/// `theme_settings::FONT_SIZE_DEBOUNCE_WINDOW`, the existing precedent in
/// this codebase for "wait for quiet, then fire once".
#[cfg(target_os = "macos")]
pub(super) const NATIVE_TAB_TITLE_FLUSH_DEBOUNCE: Duration = Duration::from_millis(150);

/// How long the R-31 commit-Undo toast stays up. Deliberately longer than
/// [`RESIZE_OVERLAY_DURATION`]'s 750ms: a resize toast is purely
/// informational and can afford to be brief even during a rapid drag, but
/// an Undo toast asks for a one-time decision (read → decide → press ⌘Z),
/// which needs real time (ux.md §6's proposed 6s, macOS's own
/// Mail-style-undo-toast convention).
pub(super) const UNDO_TOAST_DURATION: Duration = Duration::from_secs(6);

/// R-31/ADR-5: the transient-toast slot's contents — text, expiry, and
/// which of the two toasts it is.
pub(super) struct Toast {
    pub(super) text: String,
    pub(super) until: Instant,
    pub(super) kind: ToastKind,
}

pub(super) enum ToastKind {
    Resize,
    Undo(noa_config::ConfigUndo),
    Notice,
    /// Something failed (OVL-1): drawn in the danger tone behind a "⚠" and
    /// announced to VoiceOver, never as a neutral pill.
    Error,
}

impl ToastKind {
    /// How the toast is drawn and whether it is spoken: the resize readout
    /// updates every drag frame, so only the others are announced.
    pub(super) fn tone(&self) -> crate::macos_overlay::ToastTone {
        match self {
            ToastKind::Resize => crate::macos_overlay::ToastTone::Readout,
            ToastKind::Undo(_) | ToastKind::Notice => crate::macos_overlay::ToastTone::Notice,
            ToastKind::Error => crate::macos_overlay::ToastTone::Error,
        }
    }
}

/// How long the `visual-bell` flash stays up.
pub(super) const BELL_FLASH_DURATION: Duration = Duration::from_millis(150);

/// How often visible sidebars re-sort their cards by update recency
/// (`SessionStore::refresh_auto_order`). Coarse on purpose: the order snapshot
/// only moves on this cadence, so cards never shuffle under the pointer on
/// every output tick.
pub(super) const SIDEBAR_AUTOSORT_INTERVAL: Duration = Duration::from_secs(5);

/// An in-flight sidebar card drag-reorder (FR: card reordering). Recorded on a
/// left-press over a card; the drag only becomes `active` once the pointer
/// moves past a threshold, so a press-then-release without movement stays a
/// plain card-select click.
#[derive(Clone, Copy, Debug)]
pub(super) struct SidebarDrag {
    /// The card being dragged.
    pub(super) card: SessionCardId,
    /// Pointer y at press (physical px), to measure the drag threshold.
    pub(super) start_y: i64,
    /// Offset (physical px) from the card's top to the grab point, so the
    /// floating card follows the cursor without jumping.
    pub(super) grab_dy: i64,
    /// Latest pointer y (physical px), updated on cursor-moved.
    pub(super) current_y: i64,
    /// True once the pointer moved past the threshold; distinguishes a drag
    /// from a click.
    pub(super) active: bool,
}

/// Whether a drag (the Tab Overview's layout-minimap pane drag,
/// [`OverviewPaneDrag`]) has crossed its start threshold yet: a press-then-
/// release without crossing it is a plain click (FR-1/AC-2), never a drag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PaneDragPhase {
    Pending,
    Active,
}

#[derive(Default)]
pub(super) struct FileDropState {
    hovered_paths: Vec<PathBuf>,
    suppressed_dropped_paths: Vec<PathBuf>,
}

impl FileDropState {
    pub(super) fn hover(&mut self, path: PathBuf) {
        if !self.hovered_paths.contains(&path) {
            self.hovered_paths.push(path);
        }
    }

    pub(super) fn cancel_hover(&mut self) {
        self.hovered_paths.clear();
        self.suppressed_dropped_paths.clear();
    }

    pub(super) fn dropped_paths(&mut self, path: PathBuf) -> Option<Vec<PathBuf>> {
        if let Some(index) = self
            .suppressed_dropped_paths
            .iter()
            .position(|suppressed| suppressed == &path)
        {
            self.suppressed_dropped_paths.remove(index);
            return None;
        }

        if self.hovered_paths.is_empty() {
            self.suppressed_dropped_paths.clear();
            return Some(vec![path]);
        }

        let mut paths = std::mem::take(&mut self.hovered_paths);
        if !paths.contains(&path) {
            paths.push(path.clone());
        }
        self.suppressed_dropped_paths = paths
            .iter()
            .filter(|dropped_path| *dropped_path != &path)
            .cloned()
            .collect();
        Some(paths)
    }
}

/// State for the in-window Session Overview overlay. The Overview no longer
/// owns a dedicated window: it renders into the hosting terminal window's
/// surface (the window that was focused when it was toggled on), and that
/// window's input is routed to the Overview keymap while it is visible.
pub(super) struct OverviewWindowState {
    /// The terminal window hosting the overlay. Must be a key of
    /// `App::windows`; closing the host tears the overlay down with it.
    pub(super) host: WindowId,
    pub(super) last_cursor_point: Option<split_tree::Point>,
    /// Shared scratch + per-tile textures (REQ-NF-3), sized for every live
    /// mirror tile and every title-only placeholder tile (REQ-OV-10).
    pub(super) thumbnails: Option<OverviewThumbnailResources>,
    /// Single small `Renderer` dedicated to drawing placeholder-row title text.
    pub(super) label_renderer: Option<Renderer>,
    /// Rounded-card shader reused for overview chrome overlays.
    pub(super) chrome_card: Option<OverviewChromeCardPipeline>,
    /// The currently selected tile (REQ-OV-14): a page-local index into the
    /// current page's tile slice (`App::overview_page_view`, v3 paging) —
    /// not the unpaged full source-tile order.
    pub(super) selected: usize,
    /// The current page (v3 paging, REQ-OV-18): a 0-indexed page over
    /// `App::overview_source_tile_ids()`, clamped against its length by
    /// `App::overview_page_view` on every read rather than written back here.
    pub(super) page: usize,
    /// Accumulated wheel/trackpad delta not yet large enough to flip a page
    /// (v3 paging, REQ-OV-18); see `page_after_wheel`.
    pub(super) wheel_accum: f32,
    /// The tile index currently under the mouse cursor, for hover feedback.
    pub(super) hovered: Option<usize>,
    /// Whether the selected tile is zoomed (Tab toggles).
    pub(super) zoomed: bool,
    /// The in-flight zoom transition, if any (`zoomed` is the target state).
    pub(super) zoom_anim: Option<OverviewZoomAnim>,
    /// The live "Search sessions" filter query (REQ-OV-16).
    pub(super) search_query: String,
    /// Last-rendered search pill (REQ-OV-16), keyed by the query text and the
    /// pill's own rect so a hover-only redraw (query and window size both
    /// unchanged) reuses the texture instead of re-rasterizing it.
    pub(super) search_pill_cache: Option<(OverviewPillKey, OverviewChromeTexture)>,
    /// Last-rendered hint bar (REQ-OV-17), keyed by the live tile count (the
    /// `⌘1-N` range it displays) and its rect.
    pub(super) hint_pill_cache: Option<(OverviewPillKey, OverviewChromeTexture)>,
    /// Memoized `App::overview_source_tile_ids()` (REQ-OV-16): that call runs
    /// on every redraw including pure hover repaints, and with a live search
    /// query it reformats and clones every tab title to filter. `RefCell`
    /// because the memo must stay behind `&self` — several read-only call
    /// sites (e.g. `overview_close_target_at_last_cursor`) call it without a
    /// mutable borrow.
    pub(super) source_tile_ids_cache: RefCell<Option<OverviewSourceTileIdsCache>>,
    /// An in-flight pane drag started from a tile (overview D&D). Recorded on
    /// a left-press over a tile's body, promoted to [`PaneDragPhase::Active`]
    /// once the pointer crosses the DPR-scaled threshold; a below-threshold
    /// release is a plain tile click. `None` whenever no drag is in flight.
    pub(super) pane_drag: Option<OverviewPaneDrag>,
}

/// An in-flight overview pane drag (overview D&D), isomorphic to the
/// main-view [`PaneDrag`]. Overview tiles are now tab-unit (U1): a tile
/// reproduces its tab's internal split layout, so a press resolves to a
/// *specific pane* inside that tab ([`OverviewTileId`] carries both
/// `window_id` and `pane_id`). A release resolves against the pane under the
/// pointer and its 60/40 zone (`session_overview::resolve_overview_drop`):
/// an in-tab center/edge drop swaps/splits within the tab, a cross-tab drop
/// moves the pane into another tab (of any window group) at the target pane's
/// edge, an empty-space drop detaches it into a new tab or window, and a
/// self/no-op/no-target release cancels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct OverviewPaneDrag {
    /// The pane the press landed on — the pane being moved (and its tab).
    pub(super) source: OverviewTileId,
    /// Pointer position at press (physical px), for the drag threshold.
    pub(super) start_point: split_tree::Point,
    /// Latest pointer position (physical px), updated on cursor-moved — drives
    /// the floating chip while [`PaneDragPhase::Active`].
    pub(super) current_point: split_tree::Point,
    pub(super) phase: PaneDragPhase,
}

/// Cache key shared by the search and hint pills: both are small ANSI text
/// rasters keyed by "what text/count they show" plus the rect they're sized
/// for (a host-window resize must not stretch a stale-resolution texture
/// indefinitely). `query`/`live_tile_count` are read by only one pill each,
/// but folding them into one key type keeps the two cache slots symmetric —
/// harmless over-invalidation (e.g. the hint pill's key also shifts when the
/// query changes) is preferable to a subtler per-field mismatch bug.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct OverviewPillKey {
    pub(super) query: String,
    pub(super) live_tile_count: usize,
    /// The current page (v3 paging, REQ-OV-19): folded into the key so a
    /// page flip — which changes the hint bar's "Page p/N" segment even when
    /// `query`/`live_tile_count`/`rect` are unchanged — invalidates the
    /// cached pill texture.
    pub(super) page: usize,
    pub(super) rect: PaneRectApp,
    /// The pill face color the cached texture was rasterized with, as raw
    /// `f32` bits (this key is `Eq`, and bit equality is exactly the
    /// "same color" test wanted here). Folded in because the chrome palette
    /// is swappable at runtime — a theme polarity flip or a `glassmorphism`
    /// toggle changes this color, and neither `query`/`count`/`page`/`rect`
    /// nor `ChromeTextures::reset` (which owns only the sidebar's textures)
    /// would otherwise invalidate the pill, leaving an opaque pill on a
    /// frosted surface until the window happened to resize.
    pub(super) chrome_pill: [u32; 4],
}

/// The unfiltered TAB order and focused pane per tab that
/// `overview_source_tab_ids` last observed, the query it was filtered with,
/// and the resulting (possibly filtered) order — see
/// `overview_source_tab_ids_cache_hit` for the hit/miss rule. Keyed by tab
/// (`WindowId`) since Overview tiles are tab-unit (U1).
pub(super) struct OverviewSourceTileIdsCache {
    pub(super) unfiltered: Vec<WindowId>,
    pub(super) focused_panes: Vec<(WindowId, PaneId)>,
    pub(super) query: String,
    pub(super) result: Vec<WindowId>,
}

/// One in-flight quick-look zoom transition on the overview's selected tile.
#[derive(Clone, Copy, Debug)]
pub(super) struct OverviewZoomAnim {
    pub(super) tween: crate::anim::Tween,
    /// `true` while expanding toward the zoomed rect, `false` collapsing back.
    pub(super) expanding: bool,
}

pub(super) struct OverviewChromeCardPipeline {
    pub(super) format: wgpu::TextureFormat,
    /// Whether `pipeline` was built with the glass (alpha-replacing) blend.
    /// A pipeline's blend state is fixed at creation, so this is part of the
    /// cache key: a `glassmorphism` toggle has to rebuild, and keying on it
    /// explicitly means the rebuild does not depend on
    /// `ChromeTextures::reset` happening to run on that path.
    pub(super) glass: bool,
    pub(super) pipeline: CardPipeline,
}

/// `view` is the one `TextureView` created for the backing texture (which it
/// keeps alive on its own — `wgpu::TextureView` holds its own `Texture`
/// clone internally) and cloned out on every read (`wgpu::TextureView` is
/// `Eq`/`Hash` by resource identity) — callers must reuse this clone rather
/// than calling `create_view` again, or `CardPipeline`'s per-view bind-group
/// pool cache-misses on every frame.
#[derive(Clone)]
pub(super) struct OverviewChromeTexture {
    pub(super) view: wgpu::TextureView,
    pub(super) rect: PaneRectApp,
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct OverviewTileRenderState {
    pub(super) dirty: bool,
    pub(super) last_render_at: Option<Instant>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct OverviewTileId {
    pub(super) window_id: WindowId,
    pub(super) pane_id: PaneId,
}

impl OverviewTileId {
    pub(super) const fn new(window_id: WindowId, pane_id: PaneId) -> Self {
        Self { window_id, pane_id }
    }
}

/// An open search prompt (Cmd+F), scoped to the window/pane it was opened for.
pub(super) struct SearchPromptSession {
    pub(super) window_id: WindowId,
    pub(super) pane_id: PaneId,
    pub(super) prompt: SearchPrompt,
    /// `pane_id`'s selection when the prompt opened. Copy takes only a
    /// selection made since then over the query.
    pub(super) selection_at_open: Option<noa_grid::Selection>,
}

/// A keyboard copy-mode session bound to the focused surface at activation.
pub(super) struct CopyModeSession {
    pub(super) window_id: WindowId,
    pub(super) pane_id: PaneId,
    pub(super) terminal: Arc<Mutex<Terminal>>,
    pub(super) state: noa_grid::CopyModeState,
}

/// An open command palette (`cmd+shift+p`), bound to the window it was opened
/// from. Only one exists at a time app-wide (`App::toggle_command_palette`).
pub(super) struct CommandPaletteSession {
    pub(super) window_id: WindowId,
    pub(super) palette: CommandPalette,
    /// When the palette opened, driving its brief fade-in
    /// ([`crate::anim::DUR_FAST`]).
    pub(super) opened_at: Instant,
}

/// An open theme-settings overlay (theme-settings-ui R-1), bound to the
/// window it was opened from. A single app-wide overlay, mirroring
/// [`CommandPaletteSession`].
pub(super) struct ThemeSettingsSession {
    pub(super) window_id: WindowId,
    /// `Arc`-shared (R-4): `App::redraw` snapshots this out with
    /// `Arc::clone` (a refcount bump, not a deep copy of the catalog-sized
    /// `filtered` list); the input-handling mutation sites go through
    /// `Arc::make_mut`. The render path must never store its clone back into
    /// `self` across event-loop turns (Atlas invariant, code-review gate) —
    /// doing so would silently re-enable deep copies via `make_mut` forks.
    pub(super) state: std::sync::Arc<crate::theme_settings::ThemeSettings>,
    /// When the overlay opened, driving the same brief fade-in the command
    /// palette uses ([`crate::anim::DUR_FAST`]).
    pub(super) opened_at: Instant,
}

/// An open process-monitor overlay (panel-metrics-view FR-1), bound to the
/// window it was opened from. A single app-wide overlay, mirroring
/// [`ThemeSettingsSession`]/[`CommandPaletteSession`] — mutually exclusive
/// with both (R-3, `App::active_overlay`).
pub(super) struct ProcessMonitorSession {
    pub(super) window_id: WindowId,
    pub(super) state: crate::process_monitor::ProcessMonitor,
    /// When the overlay opened, driving the same brief fade-in the palette /
    /// theme-settings overlays use ([`crate::anim::DUR_FAST`]).
    pub(super) opened_at: Instant,
}

#[cfg(test)]
mod theme_settings_session_tests {
    use super::ThemeSettingsSession;
    use crate::theme_settings::{ThemeSettings, ThemeSettingsInit, ThemeSettingsMode};
    use std::time::Instant;
    use winit::window::WindowId;

    fn init() -> ThemeSettingsInit {
        ThemeSettingsInit {
            mode: ThemeSettingsMode::Settings,
            current_theme: "3024 Day".to_string(),
            font_size: 14.0,
            cursor_style: noa_config::CursorShape::Block,
            background_opacity: 1.0,
            background_blur_radius: 0,
            configured_background_opacity: 1.0,
            configured_background_blur_radius: 0,
            window_created_transparent: false,
            background_image: String::new(),
            background_image_opacity: 1.0,
            background_image_position: noa_config::BackgroundImagePosition::Center,
            background_image_fit: noa_config::BackgroundImageFit::Contain,
            background_image_repeat: false,
            background_image_interval_secs: noa_config::DEFAULT_BACKGROUND_IMAGE_INTERVAL_SECS,
            ember_idle_after_secs: 0,
            window_padding_x: 2.0,
            window_padding_y: 2.0,
            macos_titlebar_style: noa_config::MacosTitlebarStyle::Native,
            sidebar_preview_lines: noa_config::DEFAULT_SIDEBAR_PREVIEW_LINES,
            sidebar_width: noa_config::DEFAULT_SIDEBAR_WIDTH,
            sidebar_tab_height: noa_config::DEFAULT_SIDEBAR_TAB_HEIGHT,
            sidebar_font_size: noa_config::DEFAULT_SIDEBAR_FONT_SIZE,
            tab_bar_position: noa_config::TabBarPosition::Top,
            quick_terminal_size: 0.4,
            glassmorphism: noa_config::GlassLevel::Off,
            confirm_quit: true,
            send_selection_send_enter: false,
            file_link_editor: noa_config::FileLinkEditor::Default,
            font_family: "Menlo".to_string(),
            available_font_families: Vec::new(),
            scrollback_limit: noa_config::DEFAULT_SCROLLBACK_LIMIT,
            cursor_style_blink: None,
            cursor_color: String::new(),
            cursor_text: String::new(),
            cursor_opacity: 1.0,
            cursor_style_unfocused: noa_core::UnfocusedCursorStyle::BlockHollow,
            cursor_color_unfocused: String::new(),
            cursor_animation: noa_core::CursorAnimation::None,
            minimum_contrast: noa_config::DEFAULT_MINIMUM_CONTRAST,
            macos_option_as_alt: noa_config::MacosOptionAsAlt::None,
            server_enable: false,
            server_port: noa_config::DEFAULT_SERVER_PORT,
            server_bind: noa_config::DEFAULT_SERVER_BIND.to_string(),
            server_scopes: "read".to_string(),
            server_status: "Stopped".to_string(),
            scratch_terminal_key: "cmd+shift+t".to_string(),
            scratch_terminal_size: (100, 25),
            scrollback_persist: noa_config::ScrollbackPersist::default(),
            theme_pair: None,
            carryover: None,
            favorites: std::sync::Arc::new(std::collections::HashSet::new()),
            favorites_epoch: 0,
        }
    }

    fn session() -> ThemeSettingsSession {
        ThemeSettingsSession {
            window_id: WindowId::from(1u64),
            state: std::sync::Arc::new(ThemeSettings::open(init())),
            opened_at: Instant::now(),
        }
    }

    // AC-9/AC-24 (R-4/NFR-1): two redraw-path snapshots (`Arc::clone`, what
    // `App::redraw` does at `render.rs`'s `theme_settings_card` line) taken
    // with no mutation in between point at the same allocation — proof no
    // deep clone happens on the read-only render path.
    #[test]
    fn consecutive_redraw_snapshots_share_the_same_allocation() {
        let session = session();

        let snapshot_a = std::sync::Arc::clone(&session.state);
        let snapshot_b = std::sync::Arc::clone(&session.state);

        assert!(std::sync::Arc::ptr_eq(&snapshot_a, &snapshot_b));
    }

    // AC-10 (pure-state half — the "existing behavior unchanged" half of
    // this claim is the untouched `theme_settings::tests` suite staying
    // green, R-8): once a render-path snapshot is dropped, `Arc::make_mut`
    // still forks/mutates correctly and the result is observable through
    // `session.state` exactly as a direct `&mut ThemeSettings` call would
    // produce.
    #[test]
    fn mutation_after_snapshot_drop_applies_correctly() {
        let mut session = session();
        {
            let _redraw_snapshot = std::sync::Arc::clone(&session.state);
        } // dropped: refcount back to 1 before the mutation below

        let before = session.state.selected_row();
        std::sync::Arc::make_mut(&mut session.state).move_down();

        assert_eq!(session.state.selected_row(), before + 1);
    }

    // AC-11 companion: a still-live snapshot (as if the render path had
    // wrongly stored its clone back into `self` across a turn, the Atlas
    // invariant this type's field doc warns against) forces `make_mut` to
    // fork — the mutation still applies correctly to the *new* allocation,
    // but the snapshot's pointer no longer matches, which is exactly the
    // deep-copy regression this test would catch if that invariant were
    // ever violated.
    #[test]
    fn mutation_while_a_snapshot_is_still_held_forks_the_allocation() {
        let mut session = session();
        let held_snapshot = std::sync::Arc::clone(&session.state);

        std::sync::Arc::make_mut(&mut session.state).move_down();

        assert!(
            !std::sync::Arc::ptr_eq(&held_snapshot, &session.state),
            "make_mut must fork rather than mutate through a still-shared Arc"
        );
        assert_eq!(session.state.selected_row(), 1);
        assert_eq!(
            held_snapshot.selected_row(),
            0,
            "the held snapshot is untouched"
        );
    }

    // Radar edge case: the three tests above each prove a single fork in
    // isolation. This chains two fork cycles back to back and checks every
    // generation's snapshot stays frozen at its own value — independence
    // must hold across a sequence of mutations, not just once.
    #[test]
    fn sequential_snapshot_and_mutation_cycles_stay_independent() {
        let mut session = session();

        let snap_0 = std::sync::Arc::clone(&session.state); // selected_row = 0
        std::sync::Arc::make_mut(&mut session.state).move_down(); // forks: selected_row = 1
        let snap_1 = std::sync::Arc::clone(&session.state);
        std::sync::Arc::make_mut(&mut session.state).move_down(); // forks again: selected_row = 2

        assert_eq!(
            snap_0.selected_row(),
            0,
            "first-generation snapshot stays frozen"
        );
        assert_eq!(
            snap_1.selected_row(),
            1,
            "second-generation snapshot stays frozen"
        );
        assert_eq!(
            session.state.selected_row(),
            2,
            "live state keeps advancing"
        );
        assert!(!std::sync::Arc::ptr_eq(&snap_0, &snap_1));
        assert!(!std::sync::Arc::ptr_eq(&snap_1, &session.state));
    }
}

#[derive(Clone)]
pub(super) struct SendSelectionTarget {
    pub(super) window_id: WindowId,
    pub(super) pane_id: PaneId,
    pub(super) label: String,
}

/// A modal picker for explicitly sending the focused pane's selected text to
/// another pane. The payload is captured at open time so cancellation is a
/// pure state drop and later selection edits cannot race the send.
pub(super) struct SendSelectionPickerSession {
    pub(super) window_id: WindowId,
    pub(super) source_pane: PaneId,
    pub(super) selected_text: String,
    pub(super) targets: Vec<SendSelectionTarget>,
    pub(super) selected: usize,
    pub(super) opened_at: Instant,
}

impl SendSelectionPickerSession {
    pub(super) fn move_up(&mut self) {
        self.selected = self.selected.saturating_sub(1);
    }

    pub(super) fn move_down(&mut self) {
        if self.selected + 1 < self.targets.len() {
            self.selected += 1;
        }
    }
}

/// An open inline rename on a sidebar card (FR-7 Rename). Modal for its
/// window's keyboard while it is open.
pub(super) struct SidebarRenameSession {
    pub(super) window_id: WindowId,
    pub(super) card: SessionCardId,
    pub(super) buffer: String,
}

/// An open "Set Tab Title" prompt (tab-title REQ-TTL-1), bound to the tab it
/// was opened for. Modal for its window's keyboard while it is open.
pub(super) struct TabTitlePromptSession {
    pub(super) window_id: WindowId,
    pub(super) buffer: String,
}

/// The modal layer owning a window's IME composition (see
/// `App::modal_ime_target`), in `KeyboardInput` routing priority order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ModalImeTarget {
    ConfirmDialog,
    RemoteUi,
    TabTitlePrompt,
    SearchPrompt,
    CommandPalette,
    ThemeSettings,
    SidebarRename,
}

/// Live IME composition text owned by a modal in one window. The owner is
/// tracked so a stale composition from a closed native tab cannot swallow
/// keyboard input delivered to another tab.
pub(super) struct ModalPreedit {
    pub(super) window_id: WindowId,
    pub(super) text: String,
}

/// An open confirmation dialog (paste protection, or a program reading or
/// writing the clipboard), bound to the window it was raised from.
pub(super) struct ConfirmDialogSession {
    pub(super) window_id: WindowId,
    pub(super) message: String,
    pub(super) hint: String,
    pub(super) action: ConfirmAction,
    /// Keys arriving before this instant are swallowed. Set for dialogs that
    /// terminal output can raise (OSC 52 reads), so an Enter the user was
    /// already typing for the shell cannot answer a prompt they never saw.
    pub(super) armed_at: Option<Instant>,
}

/// OSC 5522 reply packets a helper thread is feeding to one pane's pty.
#[derive(Default)]
pub(super) struct KittyReplyQueue {
    pub(super) packets: std::collections::VecDeque<Vec<u8>>,
    /// Total length of `packets`.
    pub(super) queued_bytes: usize,
    /// A helper thread is draining `packets`; new replies queue behind it.
    pub(super) draining: bool,
}

/// The deferred side effect a [`ConfirmDialogSession`] runs on confirmation.
pub(super) enum ConfirmAction {
    /// Continue a previously gated non-loopback remote discovery. The token
    /// is deliberately not stored in the dialog; it is cloned from config
    /// only when the confirmed background worker starts.
    AttachRemote {
        window_id: WindowId,
        endpoint: crate::remote_attach::RemoteEndpoint,
    },
    /// Reconnect one restored remote surface after the same non-loopback
    /// warning used by discovery. The token remains config-owned and is only
    /// cloned when the confirmed connection manager starts.
    RetryDetachedRemote {
        window_id: WindowId,
        pane_id: PaneId,
        endpoint: crate::remote_attach::RemoteEndpoint,
    },
    TakeOverRemote {
        window_id: WindowId,
        pane_id: PaneId,
    },
    /// Paste raw (unencoded) text to the pane's pty. Encoding (bracketed or
    /// raw) happens at confirm time, not dialog-open time, so a bracketed-
    /// paste mode change while the dialog is open can't produce a stale
    /// encoding.
    Paste {
        window_id: WindowId,
        pane_id: PaneId,
        text: String,
        /// Follow the paste with an Enter (`\r`) write — the send-selection
        /// picker's `send-selection-send-enter` behavior, deferred with the
        /// paste itself.
        then_enter: bool,
    },
    /// Fulfill an OSC 52 clipboard read: read the clipboard now and write the
    /// base64 reply to the pane's pty.
    ClipboardRead {
        window_id: WindowId,
        pane_id: PaneId,
        target: String,
    },
    /// Answer an OSC 5522 read with the data already read for the prompt.
    KittyClipboardRead {
        window_id: WindowId,
        pane_id: PaneId,
        read: noa_grid::kitty_clipboard::KittyClipboardRead,
        listing: Vec<String>,
        data: Vec<Option<Vec<u8>>>,
    },
    /// Apply a committed OSC 5522 write.
    KittyClipboardWrite {
        window_id: WindowId,
        pane_id: PaneId,
        write: noa_grid::kitty_clipboard::KittyClipboardWrite,
    },
    /// Apply an OSC 52 write under `clipboard-write = ask`.
    ClipboardWrite { text: String },
    /// Close one split pane, discarding its PTY.
    ClosePane {
        window_id: WindowId,
        pane_id: PaneId,
    },
    /// Close one native tab/session, discarding every pane in it.
    CloseTab { window_id: WindowId },
    CloseOnDevice {
        question: mirror_windows::CloseQuestion,
    },
    /// Close every tab in one logical window group.
    CloseWindow { group: WindowGroupId },
    /// Quit the app, discarding every live session.
    Quit,
    /// Several tabs run programs: review them one by one (confirm), end
    /// them all now (`T`), or cancel. Ghostty 1.4.0's "Review Windows".
    ReviewWindows { review: Review, tabs: Vec<WindowId> },
    /// One step of the review: accept `tab` (confirm) and go on to `rest`,
    /// or cancel the rest. Closing a window closes an accepted tab at once;
    /// quitting keeps it, so the session saved at exit still has it.
    ReviewTab {
        review: Review,
        tab: WindowId,
        rest: Vec<WindowId>,
        /// Tabs this review already accepted (kept open while quitting).
        accepted: Vec<WindowId>,
    },
}

/// What a "Review Windows" pass is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Review {
    Quit,
    CloseWindow { group: WindowGroupId },
}

/// A pane spawned by an orchestrator over IPC (agent-orchestration D2/D5).
/// `parent` is the orchestrator's IPC pane id; IPC ids are never reused, so
/// a closed parent can never be confused with a later pane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Orchestration {
    pub(super) parent: Option<u64>,
    pub(super) label: Option<String>,
    /// The directory the pane was spawned in, when the request named a
    /// usable one: `Panel.cwd` until shell integration reports its own.
    pub(super) cwd: Option<String>,
}

/// What an IPC spawn started a pane with (`Panel.spawn`, finding U9): set
/// only for a spawn that named a command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct IpcSpawn {
    pub(super) argv: Vec<String>,
    /// Unix time in seconds.
    pub(super) started_at: u64,
}

/// Terminal-owned state for one split leaf. `split_tree` leaves store the
/// `PaneId`; this map owns the corresponding live surface payload.
pub(super) struct Surface {
    pub(super) terminal: Arc<Mutex<Terminal>>,
    pub(super) transport: SurfaceTransport,
    pub(super) grid_size: GridSize,
    pub(super) mouse_selection: MouseSelectionState,
    /// The in-progress drag's anchor pinned to content: its storage
    /// coordinate plus the eviction count when captured, so scrolling output
    /// (or scrollback eviction) during the drag can't re-anchor the
    /// selection. `None` outside a single-click drag.
    pub(super) selection_anchor: Option<(noa_grid::SelectionPoint, usize)>,
    pub(super) last_mouse_cell: Option<Point>,
    /// The DEC 1016 (SGR-pixels) position matching `last_mouse_cell`: kept
    /// and cleared with it, so a captured drag released outside the window
    /// still reports where the pointer last was.
    pub(super) last_mouse_pixel: Option<crate::mouse::MousePos>,
    pub(super) pressed_mouse_buttons: crate::mouse::PressedButtons,
    /// The fraction of a row the wheel has turned past the last whole row
    /// (see `mouse_wheel_viewport_scroll`).
    pub(super) wheel_pending_rows: f32,
    pub(super) ime_state: input::ImeState,
    pub(super) last_output_at: Instant,
    pub(super) auto_approve_guards: Arc<Mutex<crate::auto_approve::AutoApproveInputGuards>>,
    pub(super) rect: PaneRectApp,
    /// The Cmd+hover underline target for this pane, recomputed on every
    /// `CursorMoved`/`ModifiersChanged` (`App::sync_hover_link`) and fed into
    /// `FrameSnapshot::hover_link` at redraw.
    pub(super) hover_link: Option<HoverLink>,
    pub(super) host_links: super::host_links::HostLinks,
    /// The Session Overview mirror's read-only publish slot (Fix B, REQ-NF-6).
    pub(super) overview_snapshot: Arc<Mutex<Option<Arc<FrameSnapshot>>>>,
    /// Key of this pane's persisted scrollback snapshot, when
    /// `scrollback-persist` is on. Minted once and then stable for the pane's
    /// life so checkpoints overwrite one file rather than littering the
    /// directory, and so a restored pane keeps writing to the file it was
    /// restored from. `None` while persistence is off.
    pub(super) scrollback_key: Option<String>,
    /// Session-absolute rows this pane restored from a snapshot — the record
    /// region, drawn with a gutter so restored history is not mistaken for
    /// live output. Shrinks as scrollback eviction eats into it and is cleared
    /// once the whole region has scrolled out.
    pub(super) record_rows: Option<std::ops::Range<usize>>,
    /// Session-absolute row of the synthetic annotation this pane was restored
    /// with — the record separator, or the Stage 0 "not saved" notice. Excluded
    /// from capture: it is chrome the app wrote, and re-capturing it would
    /// leave one more behind in the history on every relaunch.
    pub(super) annotation_row: Option<usize>,
    /// The key this pane was restored *from*, still on disk.
    ///
    /// Restoring mints a fresh key rather than adopting the saved one (two noa
    /// instances restoring the same session would otherwise share a file), so
    /// the old snapshot becomes redundant the moment this pane's own capture
    /// lands. It is deleted then rather than at restore, so a crash in between
    /// still has a record to come back to, and rather than at the next launch's
    /// orphan sweep, so a plaintext copy does not outlive its usefulness.
    pub(super) superseded_scrollback_key: Option<String>,
    /// The command a program in this pane reported (Program Resume
    /// Protocol) to bring it back, which session restore runs.
    pub(super) program_resume: Option<crate::program_resume::ResumeCommand>,
    /// The terminal's coordinate generation when `record_rows`/`annotation_row`
    /// were computed.
    ///
    /// Both are session-absolute row indices, and a column-count reflow or a
    /// scrollback clear renumbers that space wholesale — the terminal bumps its
    /// generation exactly when that happens, and deliberately does *not* bump it
    /// for ordinary eviction (which preserves numbering). Comparing against it
    /// is therefore the complete staleness test: without it the gutter paints
    /// over live rows, capture's `skip_row` deletes a real row from the record,
    /// and `Discard restored history` drops live history off the front.
    pub(super) record_generation: u64,
    /// Whether this pane produced output since its last checkpoint. Keeps the
    /// idle checkpoint from re-encoding panes that have not changed.
    pub(super) scrollback_dirty: bool,
    /// Previous frame's snapshot rows + viewport identity, handed back after
    /// each redraw so `FrameSnapshot::from_terminal_recycle` can reuse row/cell
    /// allocations and skip clean-row copies when the viewport is unchanged.
    pub(super) snapshot_recycle: noa_render::FrameSnapshotRecycle,
    drawn_dimmed: bool,
    asks_handed_over: Option<Arc<crate::io_thread::TakenAsks>>,
    /// Mirrors `Terminal::has_kitty_animation` without needing the terminal
    /// lock to read it: cloned once from `Terminal::kitty_animation_flag` at
    /// surface creation, kept in sync by `noa-grid` on every Kitty graphics
    /// command and animation tick. Lets the idle-animation timer
    /// (`tick_kitty_animations`) skip locking panes with nothing running.
    pub(super) kitty_animation_flag: Arc<AtomicBool>,
    /// Cursor blink-relevant state captured under the terminal lock `redraw`
    /// already takes per visible pane, so `tick_cursor_blink`'s per-wake gate
    /// (`focused_cursor_wants_blink`) can read it without a second, dedicated
    /// terminal lock on every timer wake — same no-lock-on-poll pattern as
    /// `kitty_animation_flag` above. One redraw stale at worst: any change
    /// that flips blink eligibility (style, visibility, viewport scroll) is
    /// itself driven by a pty write or user action that already requests a
    /// redraw, so the cache catches up on the very next frame.
    pub(super) cursor_blink_state: CursorBlinkState,
    pub(super) cursor_glide: super::cursor_glide::CursorGlide,
    /// This pane's last real (non-suppressed) `FrameSnapshot`, kept so
    /// `redraw` can keep presenting it while synchronized output (DECSET
    /// 2026) holds the terminal mid-update instead of reading a torn one.
    /// `None` before this pane's first frame, or whenever it has never been
    /// captured while synchronized output was active — see
    /// `sync_output_snapshot_decision` in `render.rs`.
    pub(super) held_snapshot: Option<HeldSnapshot>,
    /// Set for one frame when the tab-switch-stall reveal fast path presents
    /// this pane without rebuilding (`render.rs`'s `reveal_fast_path`
    /// branch): the fresh snapshot that frame captured (and so already
    /// consumed the terminal's row damage for), carried forward so the
    /// guaranteed follow-up redraw rebuilds against it directly instead of
    /// re-reading the terminal and finding the damage already cleared
    /// (kaizen cycle 3, finding P1-1). Consumed (`take`n) by the very next
    /// redraw of this pane, fast path or not.
    pub(super) pending_reveal_snapshot: Option<FrameSnapshot>,
    /// The pty child's pid and slave tty path, captured at spawn for the
    /// AppleScript `pid`/`tty` properties (agent-automation REQ-001). `None`
    /// for remote panes or when the platform reports nothing.
    pub(super) child_pid: Option<u32>,
    pub(super) tty_name: Option<String>,
    /// The pty's foreground-process probe, for checks that must see the
    /// process in front right now (`noa.sendText` `refuseShell`). `None` for
    /// remote panes.
    pub(super) foreground_probe: Option<noa_pty::ForegroundProcessProbe>,
    /// AppleScript `name override` of this terminal: replaces its title,
    /// and so its tab's while it is focused and the tab has no title of its
    /// own (Ghostty's surface title override).
    pub(super) title_override: Option<String>,
    /// AppleScript `wait after command` (agent-automation REQ-005): keep the
    /// pane open after its process exits, until the next key press.
    pub(super) wait_after_command: bool,
    /// The process exited and the pane was held open (`wait_after_command`
    /// or an abnormal exit); the next key press closes it.
    pub(super) exited: bool,
    /// How the held-open pane's child exited, for `Panel.exit`
    /// (agent-orchestration D1). Set together with `exited`.
    pub(super) exit_status: Option<crate::events::ChildExit>,
    /// The child's `NOA_SURFACE_ID`, for `Panel.surfaceId` (agent-orchestration
    /// D1). `None` for remote panes.
    pub(super) surface_id: Option<String>,
    /// Who spawned this pane over IPC and under what label
    /// (agent-orchestration D2/D5).
    pub(super) orchestration: Option<Orchestration>,
    /// Live role chrome, learned only after a successful orchestration spawn.
    /// Kept until this pane closes; session restore starts with no role.
    pub(super) orchestration_chrome: Option<super::orchestration_chrome::PaneChrome>,
    /// The command an IPC spawn ran in this pane, if it named one.
    pub(super) ipc_spawn: Option<IpcSpawn>,
    /// The pty child's argv, for the child-exited notice. `None` for remote
    /// panes.
    pub(super) child_command: Option<String>,
    /// The pty child is a shell (no `command` argv replaced it), so a line
    /// typed into it runs as a command.
    pub(super) runs_shell: bool,
    /// The bar along the pane's bottom edge after its child exited (macOS).
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(super) child_exited: Option<super::child_exited::ChildExitedMessage>,
    /// Where the last scripted `send mouse position` put this pane's pointer,
    /// in points relative to the pane's top-left — so it survives the pane
    /// moving or resizing — restored before a scripted button or wheel event
    /// when the window's pointer has since moved elsewhere.
    pub(super) script_pointer: Option<(f64, f64)>,
    /// `script_pointer` is newer than any real pointer motion over this
    /// pane, so a scripted button or wheel event lands there rather than at
    /// the real pointer; real motion over the pane clears it.
    pub(super) script_pointer_live: bool,
    /// The cell and DEC 1016 pixel of the last pointer motion delivered to
    /// this pane by either the real pointer or a script — the position the
    /// terminal last saw, which motion reports are deduplicated against.
    /// Equal to `last_mouse_cell`/`last_mouse_pixel` until a scripted event
    /// moves it; those then go back to the real pointer's.
    pub(super) reported_cell: Option<Point>,
    pub(super) reported_pixel: Option<crate::mouse::MousePos>,
}

/// Transport-specific ownership for a pane. Keeping this explicit prevents a
/// detached remote pane from being mistaken for a local pane whose io thread
/// happens to be absent.
pub(super) enum SurfaceTransport {
    Local(LocalSurfaceTransport),
    Remote(RemoteSurfaceTransport),
}

pub(super) type PtyResize = Box<dyn Fn(GridSize) -> noa_pty::Result<()> + Send>;

pub(super) struct LocalSurfaceTransport {
    pub(super) pty_input_tx: crate::io_thread::PtyInputQueue,
    /// Main-thread handle to the PTY writer thread. Keyboard/paste/IME input
    /// is written here directly (after reserving on `pty_input_tx`), skipping
    /// the io thread's output-batch loop so a keystroke never waits out a
    /// large pty-output batch (input-latency fix). The writer channel is MPSC:
    /// the io thread's own DSR/DA replies share it, and independent-producer
    /// interleaving is acceptable (same model as a separated termio writer).
    pub(super) pty_writer: PtyWriter,
    /// Shared with this pane's io thread: incremented when the writer thread
    /// completes an input's real PTY write (`EchoStampedInput`'s Drop), so
    /// the echo batch bypasses the redraw floor. A generation counter rather
    /// than a bool: the io thread consumes only the generation it observed at
    /// redraw-decision time, so an input landing between its load and consume
    /// is never lost — and advancing at the real write (not queue time) keeps
    /// output parsed before the write from consuming the debt. See
    /// `io_thread::spawn`'s `input_echo_served`.
    pub(super) input_echo_seq: Arc<AtomicU64>,
    pub(super) auto_approve_feedback_tx: Sender<crate::io_thread::AutoApproveFeedback>,
    pub(super) resize_pty: PtyResize,
    pub(super) io_thread: Option<crate::io_thread::IoThreadHandle>,
    /// The shared cell backing this pane's io thread's `Redraw`/`PtyExit`/
    /// `Clipboard{Write,Read}`/`Notify`/`AutoApprove` event targets and its
    /// `SessionCardId` (pane-dnd L2(e)). Seeded with this pane's spawn-time
    /// window id; a cross-tab move (`App::move_pane_to_tab_at`) stores the
    /// destination window id here so every subsequent event from this pane's
    /// io thread — without a respawn — targets the tab it now lives in.
    pub(super) io_window_id: Arc<AtomicU64>,
    /// P2-1: the swappable holder backing this pane's io thread's
    /// auto-approve enable check (`AutoApprovePublish::enabled`). Seeded at
    /// spawn with the source tab's `Arc<AtomicBool>`; a cross-tab move
    /// (`App::move_pane_to_tab_at`) swaps in the destination tab's flag here —
    /// including future toggles, since the io thread re-reads through this
    /// holder on every batch rather than a value baked in once at spawn.
    pub(super) auto_approve_flag: Arc<Mutex<Arc<AtomicBool>>>,
    /// P2-4: the swappable holder backing this pane's io thread's redraw
    /// pacing clock (`RedrawFloorHandle`). Seeded at spawn with the source
    /// tab's shared `RedrawFloor`; a cross-tab move re-points it at the
    /// destination tab's clock so the pane coalesces redraws with its new
    /// tab-mates and keeps tracking that tab's monitor-refresh-derived
    /// interval, rather than an orphaned clock nothing else still writes to.
    pub(super) redraw_floor: crate::io_thread::RedrawFloorHandle,
}

pub(super) struct RemoteSurfaceTransport {
    pub(super) identity: crate::remote_attach::RemotePaneIdentity,
    pub(super) state: Arc<Mutex<crate::remote_attach::RemoteAttachState>>,
    pub(super) attempts_past_largest: Arc<AtomicU64>,
    pub(super) connection: Option<crate::remote_attach::RemoteConnectionHandle>,
    pub(super) card_seq: u64,
    pub(super) mirrored: Option<MirroredSize>,
    pub(super) panel: Option<Box<crate::mirror_sync::HostPanel>>,
    pub(super) outbox: Option<Box<host_transfers::Outbox>>,
}

pub(super) struct MirroredSize {
    pub(super) pane: Arc<crate::remote_attach::MirroredPane>,
    pub(super) viewer_size: Option<GridSize>,
}

impl RemoteSurfaceTransport {
    pub(super) fn detached(identity: crate::remote_attach::RemotePaneIdentity) -> Self {
        Self {
            outbox: identity.is_device().then(Default::default),
            identity,
            state: Arc::new(Mutex::new(
                crate::remote_attach::RemoteAttachState::Detached,
            )),
            attempts_past_largest: Arc::default(),
            connection: None,
            card_seq: 1,
            mirrored: None,
            panel: None,
        }
    }

    pub(super) fn server_instance(&self) -> Option<String> {
        if !self.identity.is_device() {
            return None;
        }
        self.connection
            .as_ref()
            .and_then(crate::remote_attach::RemoteConnectionHandle::attached_instance)
            .or_else(|| self.identity.server_instance.clone())
            .filter(|instance| !instance.is_empty())
    }

    pub(super) fn shown_state(&self) -> crate::remote_attach::ShownState {
        let past_largest = self.attempts_past_largest.load(Ordering::Acquire);
        crate::remote_attach::ShownState::new(&self.state.lock(), past_largest)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Dimming {
    pub(super) is_dimmed: bool,
    pub(super) has_changed: bool,
}

impl Dimming {
    pub(super) fn apply_to(self, snapshot: &mut FrameSnapshot) {
        if !self.is_dimmed {
            return;
        }
        let blank = noa_grid::Cell::default();
        for row in Arc::make_mut(&mut snapshot.rows) {
            for cell in row.cells.iter_mut().filter(|cell| **cell != blank) {
                cell.attrs.insert(noa_core::CellAttrs::FAINT);
            }
        }
    }
}

/// See `Surface::held_snapshot`.
pub(super) struct HeldSnapshot {
    pub(super) snapshot: FrameSnapshot,
    /// When `snapshot` was captured — the reuse decision's grace-period
    /// clock, shared with the io thread's own
    /// `io_thread::SYNCHRONIZED_OUTPUT_MAX_SUPPRESSION` cap.
    pub(super) captured_at: Instant,
}

/// See `Surface::cursor_blink_state`.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct CursorBlinkState {
    pub(super) visible: bool,
    pub(super) style: CursorStyle,
    pub(super) at_live_viewport: bool,
}

impl WindowState {
    /// Change the zoom with no transition: every implicit zoom change (close,
    /// new split, cross-tab move, re-zoom on focus, drag swap/move, float
    /// reveal). A tween in flight is dropped; the caller's relayout then
    /// sizes grids by the logical zoom alone.
    pub(super) fn set_zoom_instant(&mut self, zoomed: Option<PaneId>) {
        self.zoomed = zoomed;
        self.split_zoom_anim = None;
    }

    pub(super) fn settle_focus(&mut self, focus: HostFocus, arrived: PaneId) {
        let before = TabFocus {
            focused: self.focused_pane,
            hovered: self.last_mouse_pane,
            zoomed: self.zoomed,
            zoom_anim: self.split_zoom_anim,
        };
        let next = focus.after_arrival(before, arrived);
        if next.focused != before.focused {
            // End the old pane's composition, so its preedit isn't left
            // drawn there.
            let losing_preedit = self.end_pane_preedit(before.focused);
            split_ops::reset_ime_for_focus_switch(&self.window, losing_preedit);
        }
        self.focused_pane = next.focused;
        self.last_mouse_pane = next.hovered;
        self.zoomed = next.zoomed;
        self.split_zoom_anim = next.zoom_anim;
    }

    /// The split zoom tween, if one is in flight for a pane still in the tree.
    pub(super) fn live_split_zoom_anim(&self) -> Option<split_tree::SplitZoomAnim> {
        split_tree::live_split_zoom_anim(&self.split_tree, self.split_zoom_anim)
    }

    /// The pane whose grid fills the pane area: the logical zoom, or the
    /// pane still shrinking back from it (its grid is resized once, when the
    /// tween ends).
    pub(super) fn grid_zoomed(&self) -> Option<PaneId> {
        split_tree::grid_zoomed(self.zoomed, self.live_split_zoom_anim())
    }

    /// The zoom the plain draw path uses: `None` while a tween is in flight
    /// (every split pane draws; the renderer clips and fades), else the
    /// logical zoom.
    pub(super) fn draw_zoomed(&self) -> Option<PaneId> {
        split_tree::draw_zoomed(self.zoomed, self.live_split_zoom_anim())
    }

    pub(super) fn shutdown(&mut self) {
        shutdown_pane_io_threads(self.surfaces.values_mut());
    }

    pub(super) fn focused_surface(&self) -> Option<&Surface> {
        self.surfaces.get(&self.focused_pane)
    }

    pub(super) fn focused_surface_mut(&mut self) -> Option<&mut Surface> {
        self.surfaces.get_mut(&self.focused_pane)
    }

    /// End `pane`'s IME composition on our side as it loses the typing: its
    /// preedit stops drawing and stops swallowing keys. The `Ime::Disabled`
    /// an IME reset sends goes to the new input target, not to `pane`.
    /// Returns whether `pane` was composing.
    pub(super) fn end_pane_preedit(&mut self, pane: PaneId) -> bool {
        let Some(surface) = self.surfaces.get_mut(&pane) else {
            return false;
        };
        if !surface.ime_state.preedit_active() {
            return false;
        }
        surface.ime_state.commit_preedit();
        surface.auto_approve_guards.lock().ime_preedit_active = false;
        true
    }

    /// Split panes in this tab. Floats share `surfaces` but are not counted
    /// (floating-panes REQ-019).
    pub(super) fn pane_count(&self) -> usize {
        self.surfaces.len() - self.floats.floats().len()
    }

    pub(super) fn is_float(&self, pane_id: PaneId) -> bool {
        self.floats.contains(pane_id)
    }

    /// The focused split pane: `focused_pane`, or the return pane while a
    /// float has focus.
    pub(super) fn split_focus(&self) -> PaneId {
        if self.is_float(self.focused_pane) {
            self.return_pane
        } else {
            self.focused_pane
        }
    }

    pub(super) fn contains_pane(&self, pane_id: PaneId) -> bool {
        self.surfaces.contains_key(&pane_id)
    }
}

impl Surface {
    pub(super) fn new(
        terminal: Arc<Mutex<Terminal>>,
        transport: SurfaceTransport,
        grid_size: GridSize,
        rect: PaneRectApp,
        auto_approve_guards: Arc<Mutex<crate::auto_approve::AutoApproveInputGuards>>,
        overview_snapshot: Arc<Mutex<Option<Arc<FrameSnapshot>>>>,
        kitty_animation_flag: Arc<AtomicBool>,
    ) -> Self {
        Self {
            terminal,
            transport,
            grid_size,
            mouse_selection: MouseSelectionState::default(),
            selection_anchor: None,
            last_mouse_cell: None,
            last_mouse_pixel: None,
            pressed_mouse_buttons: crate::mouse::PressedButtons::default(),
            wheel_pending_rows: 0.0,
            ime_state: input::ImeState::default(),
            last_output_at: Instant::now(),
            auto_approve_guards,
            rect,
            hover_link: None,
            host_links: Default::default(),
            overview_snapshot,
            scrollback_key: None,
            record_rows: None,
            annotation_row: None,
            superseded_scrollback_key: None,
            program_resume: None,
            record_generation: 0,
            scrollback_dirty: false,
            snapshot_recycle: noa_render::FrameSnapshotRecycle::default(),
            drawn_dimmed: false,
            asks_handed_over: None,
            kitty_animation_flag,
            cursor_blink_state: CursorBlinkState::default(),
            cursor_glide: Default::default(),
            held_snapshot: None,
            pending_reveal_snapshot: None,
            child_pid: None,
            tty_name: None,
            foreground_probe: None,
            title_override: None,
            wait_after_command: false,
            exited: false,
            exit_status: None,
            surface_id: None,
            orchestration: None,
            orchestration_chrome: None,
            ipc_spawn: None,
            child_command: None,
            runs_shell: false,
            child_exited: None,
            script_pointer: None,
            script_pointer_live: false,
            reported_cell: None,
            reported_pixel: None,
        }
    }

    pub(super) fn shutdown(&mut self) {
        match &mut self.transport {
            SurfaceTransport::Local(local) => {
                if let Some(io_thread) = local.io_thread.take() {
                    io_thread.shutdown_and_join();
                }
            }
            SurfaceTransport::Remote(remote) => {
                self.host_links = Default::default();
                if let Some(connection) = remote.connection.take() {
                    connection.shutdown_and_join();
                }
                if let Some(outbox) = &mut remote.outbox {
                    outbox.stop();
                }
            }
        }
    }

    pub(super) fn hand_over_asks(&mut self, to: Option<&Arc<crate::io_thread::TakenAsks>>) {
        let is_unchanged = match (&self.asks_handed_over, to) {
            (Some(before), Some(now)) => Arc::ptr_eq(before, now),
            (before, now) => before.is_none() && now.is_none(),
        };
        if is_unchanged {
            return;
        }
        self.asks_handed_over = to.cloned();
        let mut terminal = self.terminal.lock();
        if let Some(asks) = to {
            asks.hand_over(&mut terminal);
        } else {
            terminal.set_serves_clipboard(true);
            terminal.set_answer_colors(None);
        }
    }

    pub(super) fn posts_notices(&self) -> bool {
        match &self.transport {
            SurfaceTransport::Local(_) => self.asks_handed_over.is_none(),
            SurfaceTransport::Remote(remote) => remote
                .mirrored
                .as_ref()
                .is_none_or(|mirrored| mirrored.pane.serves_asks()),
        }
    }

    pub(super) fn is_read_at_the_host(&self) -> bool {
        let is_listed_as_read = self.host_panel().is_some_and(|panel| !panel.attention);
        is_listed_as_read && !self.posts_notices()
    }

    pub(super) fn queue_input(&self, bytes: Box<[u8]>) -> crate::io_thread::QueueInputResult {
        match &self.transport {
            // Reserve against the pane's shared byte budget, then write
            // straight to the PTY writer thread — bypassing the io thread's
            // output-batch loop so a keystroke isn't stuck behind a large
            // pty-output batch. The reservation travels with the bytes and is
            // released after the real write, preserving the overflow-cap
            // accounting `PtyInputQueue::queue` would apply.
            SurfaceTransport::Local(local) => match local.pty_input_tx.reserve(bytes) {
                Some(reserved) => {
                    // The echo-repaint generation advances when the writer
                    // thread completes the real PTY write (the wrapper's
                    // Drop), not here: output the io thread was already
                    // parsing predates this input and must not consume the
                    // echo debt.
                    let stamped = crate::io_thread::EchoStampedInput::new(
                        reserved,
                        local.input_echo_seq.clone(),
                    );
                    match local.pty_writer.write_reserved(stamped) {
                        Ok(()) => crate::io_thread::QueueInputResult::Queued,
                        Err(_) => crate::io_thread::QueueInputResult::Disconnected,
                    }
                }
                None => crate::io_thread::QueueInputResult::Dropped,
            },
            SurfaceTransport::Remote(remote) => {
                if remote
                    .connection
                    .as_ref()
                    .is_some_and(|connection| connection.send_input(bytes.into_vec()))
                {
                    crate::io_thread::QueueInputResult::Queued
                } else {
                    crate::io_thread::QueueInputResult::Disconnected
                }
            }
        }
    }

    pub(super) fn follow_a_host_pane(&mut self, mirrored: crate::remote_attach::MirroredPane) {
        if let SurfaceTransport::Remote(remote) = &mut self.transport {
            remote.mirrored = Some(MirroredSize {
                pane: Arc::new(mirrored),
                viewer_size: None,
            });
            self.terminal.lock().set_keeps_view_on_resize(true);
        }
    }

    pub(super) fn mirrored_pane(&self) -> Option<&Arc<crate::remote_attach::MirroredPane>> {
        match &self.transport {
            SurfaceTransport::Local(_) => None,
            SurfaceTransport::Remote(remote) => Some(&remote.mirrored.as_ref()?.pane),
        }
    }

    /// The grid a pane laid out for `viewer_size` shows. A pane of a mirror
    /// window sends that size to its host, and shows the host's own while
    /// another side operates the tab (`docs/specs/remote-control.md` §5.2).
    pub(super) fn grid_for(&mut self, viewer_size: GridSize) -> GridSize {
        let SurfaceTransport::Remote(remote) = &mut self.transport else {
            return viewer_size;
        };
        let Some(mirrored) = &mut remote.mirrored else {
            return viewer_size;
        };
        if mirrored.viewer_size.replace(viewer_size) != Some(viewer_size)
            && let Some(connection) = &remote.connection
        {
            connection.resize(viewer_size);
        }
        mirrored.pane.host_size().unwrap_or(viewer_size)
    }

    /// Whether the next frame shows the last picture of a remote pane that is
    /// away (`docs/specs/remote-control.md` §4.5).
    pub(super) fn update_dimming(&mut self) -> Dimming {
        use crate::remote_attach::RemoteAttachState::{Detached, Reconnecting};
        let is_dimmed = match &self.transport {
            SurfaceTransport::Remote(remote) => {
                matches!(*remote.state.lock(), Reconnecting { .. } | Detached)
            }
            SurfaceTransport::Local(_) => false,
        };
        let has_changed = std::mem::replace(&mut self.drawn_dimmed, is_dimmed) != is_dimmed;
        if has_changed {
            self.snapshot_recycle = Default::default();
        }
        Dimming {
            is_dimmed,
            has_changed,
        }
    }

    pub(super) fn follow_host_size(&mut self, host_size: Option<GridSize>) -> bool {
        let SurfaceTransport::Remote(remote) = &self.transport else {
            return false;
        };
        let Some(mirrored) = &remote.mirrored else {
            return false;
        };
        let grid = host_size.or(mirrored.viewer_size).unwrap_or(self.grid_size);
        let changes = self.grid_size != grid;
        if changes {
            self.grid_size = grid;
            mirrored.pane.resize_as_the_host_did(&self.terminal, grid);
        }
        mirrored.pane.set_host_size(host_size);
        changes
    }

    pub(super) fn host_panel(&self) -> Option<&crate::mirror_sync::HostPanel> {
        match &self.transport {
            SurfaceTransport::Local(_) => None,
            SurfaceTransport::Remote(remote) => remote.panel.as_deref(),
        }
    }

    pub(super) fn is_unlisted_remote(&self) -> bool {
        self.is_remote() && self.host_panel().is_none()
    }

    pub(super) fn home_of_its_directory<'a>(&self, home_here: Option<&'a str>) -> Option<&'a str> {
        home_here.filter(|_| !self.is_remote())
    }

    pub(super) fn is_remote(&self) -> bool {
        matches!(self.transport, SurfaceTransport::Remote(_))
    }

    pub(super) fn mirrored_from(&self) -> Option<noa_remote::device::DeviceName> {
        match &self.transport {
            SurfaceTransport::Remote(remote) => remote.identity.device(),
            SurfaceTransport::Local(_) => None,
        }
    }
}

/// DECSCUSR `Blinking*` cursor styles toggle visibility on this interval while
/// focused and displayable.
pub(super) const CURSOR_BLINK_INTERVAL: Duration = Duration::from_millis(600);

/// One-shot emphasis when a card first enters attention state. The persistent
/// indicator/rail carries the state after this short, non-repeating cue.
pub(super) const ATTENTION_FLASH_DURATION: Duration = Duration::from_millis(150);
pub(super) const PROGRESS_SUCCESS_FLASH_DURATION: Duration = Duration::from_millis(300);
pub(super) const PROGRESS_ERROR_FLASH_DURATION: Duration = Duration::from_millis(200);

/// Card styling for the Session Overview composite (REQ-OV-12/14). A function
/// (not a const) because the chrome colors follow the terminal theme's
/// polarity, selected at startup, and the radius/ring widths follow the host
/// window's scale factor via `metrics`.
pub(super) fn overview_card_style(metrics: OverviewMetrics) -> CardStyle {
    CardStyle {
        background: overview_bg_color(),
        border_color: overview_border_color(),
        focus_color: overview_focus_ring_color(),
        corner_radius: metrics.card_corner_radius,
        border_width: metrics.card_border_width,
        focus_width: metrics.card_focus_width,
        focus_glow_width: metrics.card_focus_glow_width,
    }
}

/// Attention styling for an Overview tile with a pending interaction request.
pub(super) fn overview_attention_card_style(
    metrics: OverviewMetrics,
    emphasized: bool,
) -> CardStyle {
    CardStyle {
        focus_color: crate::chrome::rgba(crate::chrome::palette().dot_red),
        focus_width: crate::chrome::RING_ATTENTION * metrics.scale(),
        focus_glow_width: if emphasized {
            crate::chrome::GLOW_ATTENTION * metrics.scale()
        } else {
            0.0
        },
        ..overview_card_style(metrics)
    }
}

/// Arrival-only attention cue for a tile whose blue selection/hover affordance
/// must remain authoritative. It keeps the interaction ring color and width,
/// and strengthens only its glow for the bounded attention flash.
pub(super) fn overview_attention_arrival_card_style(
    metrics: OverviewMetrics,
    selected: bool,
) -> CardStyle {
    CardStyle {
        focus_width: if selected {
            metrics.card_focus_width
        } else {
            crate::chrome::RING_HOVER * metrics.scale()
        },
        focus_glow_width: crate::chrome::GLOW_ATTENTION * metrics.scale(),
        ..overview_card_style(metrics)
    }
}

/// Rounded styling for Overview chrome pills (search and shortcut hint).
pub(super) fn overview_chrome_card_style(metrics: OverviewMetrics) -> CardStyle {
    CardStyle {
        background: overview_bg_color(),
        border_color: overview_chrome_border_color(),
        focus_color: overview_chrome_border_color(),
        corner_radius: metrics.card_corner_radius,
        border_width: 1.0 * metrics.scale(),
        focus_width: 1.0 * metrics.scale(),
        focus_glow_width: 0.0,
    }
}

#[cfg(test)]
mod file_drop_tests {
    use super::FileDropState;
    use std::path::PathBuf;

    #[test]
    fn dropped_path_without_hover_pastes_that_path() {
        let mut state = FileDropState::default();
        assert_eq!(
            state.dropped_paths(PathBuf::from("/tmp/a.txt")),
            Some(vec![PathBuf::from("/tmp/a.txt")])
        );
    }

    #[test]
    fn hovered_multi_file_drop_pastes_batch_once() {
        let mut state = FileDropState::default();
        state.hover(PathBuf::from("/tmp/a.txt"));
        state.hover(PathBuf::from("/tmp/b.txt"));

        assert_eq!(
            state.dropped_paths(PathBuf::from("/tmp/a.txt")),
            Some(vec![
                PathBuf::from("/tmp/a.txt"),
                PathBuf::from("/tmp/b.txt")
            ])
        );
        assert_eq!(state.dropped_paths(PathBuf::from("/tmp/b.txt")), None);
    }

    #[test]
    fn suppressed_drop_events_are_matched_by_path() {
        let mut state = FileDropState::default();
        state.hover(PathBuf::from("/tmp/a.txt"));
        state.hover(PathBuf::from("/tmp/b.txt"));

        assert!(state.dropped_paths(PathBuf::from("/tmp/a.txt")).is_some());
        assert_eq!(
            state.dropped_paths(PathBuf::from("/tmp/c.txt")),
            Some(vec![PathBuf::from("/tmp/c.txt")])
        );
    }

    #[test]
    fn hover_cancel_clears_batch_state() {
        let mut state = FileDropState::default();
        state.hover(PathBuf::from("/tmp/a.txt"));
        state.cancel_hover();

        assert_eq!(
            state.dropped_paths(PathBuf::from("/tmp/b.txt")),
            Some(vec![PathBuf::from("/tmp/b.txt")])
        );
    }
}

#[cfg(test)]
mod chrome_textures_tests {
    use super::ChromeTextures;

    // AC-20: `ChromeTextures::reset()` needs no GPU device. Every field is
    // `None` from `Default`; several field types (`wgpu::Texture`, `Renderer`,
    // `OverviewChromeCardPipeline`) cannot be constructed as `Some(..)`
    // without a device at all, so there is no device-free way to drive a
    // `Some -> None` transition — the meaningful, GPU-free contract this test
    // proves is the type-level guarantee that `reset()` compiles against
    // every field and leaves the whole struct in its all-`None` `Default`
    // shape (the real `Some -> None` path is exercised by the existing draw
    // code, which is unchanged by this refactor).
    #[test]
    fn reset_leaves_every_field_none() {
        let mut textures = ChromeTextures::default();
        textures.reset();

        assert!(textures.sidebar_renderer.is_none());
        assert!(textures.sidebar_card.is_none());
        assert!(textures.sidebar_band_card.is_none());
        assert!(textures.sidebar_band.is_none());
        assert!(textures.sidebar_raster_cache_key.is_none());
        assert!(textures.sidebar_card_tex.is_none());
        assert!(textures.sidebar_menu_tex.is_none());
        assert!(textures.sidebar_button_tex.is_none());
        assert!(textures.sidebar_divider_tex.is_none());
        assert!(textures.sidebar_drop_tex.is_none());
        assert!(textures.sidebar_accent_tex.is_none());
        assert!(textures.sidebar_progress_tex.is_none());
        assert!(textures.sidebar_rule_tex.is_none());
        assert!(textures.palette_scratch.is_none());
        assert!(textures.tab_bar_scratch.is_none());
        assert!(textures.context_menu_scratch.is_none());
        assert!(textures.scrollbar_tex.is_none());
        assert!(textures.moving_divider_tex.is_none());
        assert!(textures.bell_flash_tex.is_none());
    }

    // NFR-2/AC-18 instrumentation: `reset()` invalidates resources but is not
    // itself a rebuild, so it must never clear the rebuild counter — the
    // eventual GUI-integrated AC-18 check relies on the counter being
    // cumulative across the reset that a theme confirm triggers.
    // The counter only exists in debug builds (`record_rebuild` is
    // `cfg(debug_assertions)`), so the test is too.
    #[cfg(debug_assertions)]
    #[test]
    fn reset_does_not_clear_rebuild_count() {
        let mut textures = ChromeTextures::default();
        textures.record_rebuild();
        textures.record_rebuild();
        assert_eq!(textures.rebuild_count(), 2);

        textures.reset();

        assert_eq!(
            textures.rebuild_count(),
            2,
            "reset() must not clear rebuild instrumentation"
        );
    }

    // AC-18/NFR-2: scrubbing the theme list (arbitrarily many highlight
    // changes) has no way to reach `ChromeTextures` at all — the pure
    // `theme_settings` module holds no reference to this type — so the
    // counter cannot move during a scrub by construction. A commit calls
    // `reset()` exactly once (`App::commit_theme_settings`); `reset()`
    // itself is not a rebuild (asserted above), so the counter only climbs
    // once the next redraw's lazy-init actually rebuilds each resource —
    // simulated here as one batch of rebuilds following the reset.
    #[cfg(debug_assertions)]
    #[test]
    fn scrub_never_rebuilds_and_one_commit_reset_precedes_the_next_rebuild_batch() {
        let mut textures = ChromeTextures::default();
        // "10+ highlight changes": nothing to call here at all — there is no
        // `ChromeTextures` method a theme-picker scrub could reach. The
        // counter starting and staying at 0 through this comment is the
        // scrub-side half of the assertion.
        assert_eq!(textures.rebuild_count(), 0);

        // One theme-settings commit: exactly one `reset()` call.
        textures.reset();
        assert_eq!(textures.rebuild_count(), 0, "reset alone is not a rebuild");

        // The next redraw's lazy-init rebuilds each now-`None` resource —
        // one batch, driving the counter from the commit, not the scrub.
        textures.record_rebuild();
        assert_eq!(textures.rebuild_count(), 1);
    }
}

#[cfg(test)]
mod active_theme_tests {
    use super::active_theme;
    use noa_core::{Color, GridSize};
    use noa_grid::{Terminal, TerminalColors};
    use noa_render::{OverlayStyle, Theme};

    // AC-1 (R-6): with `preview_theme = Some(other_theme)`, `active_theme`'s
    // output — fed through the same resolvers the draw path uses
    // (`resolve_with_colors`, `OverlayStyle::from_theme`) — matches the OTHER
    // theme's values, not the base `gpu.theme`'s, for every one of the four
    // color families R-6 calls out.
    #[test]
    fn active_theme_prefers_preview_over_base_theme() {
        let base = Theme::default();
        let preview = crate::theme::resolve_theme(Some("Afterglow"));
        assert_ne!(
            base.default_fg, preview.default_fg,
            "fixture themes must actually differ for this test to prove anything"
        );

        let preview_theme = Some(preview.clone());
        let resolved = active_theme(&base, &preview_theme);
        let colors = TerminalColors::default();

        // (a) body default fg/bg
        assert_eq!(
            resolved.resolve_with_colors(Color::Default, true, &colors),
            preview.resolve_with_colors(Color::Default, true, &colors)
        );
        assert_eq!(
            resolved.resolve_with_colors(Color::Default, false, &colors),
            preview.resolve_with_colors(Color::Default, false, &colors)
        );
        // (b) selection colors
        assert_eq!(resolved.selection_fg(), preview.selection_fg());
        assert_eq!(resolved.selection_bg(), preview.selection_bg());
        // (c) search-highlight colors
        assert_eq!(resolved.search_fg(), preview.search_fg());
        assert_eq!(resolved.search_bg(), preview.search_bg());
        // (d) OverlayStyle-derived colors
        assert_eq!(
            OverlayStyle::from_theme(resolved),
            OverlayStyle::from_theme(&preview)
        );
    }

    // `preview_theme = None` (the default / no-preview state) must resolve to
    // the base theme unchanged — behavior stays identical to before this
    // seam existed.
    #[test]
    fn active_theme_falls_back_to_base_theme_when_no_preview() {
        let base = crate::theme::resolve_theme(Some("Afterglow"));
        let resolved = active_theme(&base, &None);
        assert_eq!(*resolved, base);
    }

    // AC-2 (R-6): flipping `preview_theme` must never touch any `Terminal`'s
    // `TerminalColors` — the preview seam (`active_theme`) is a pure,
    // free-standing resolver over two `&Theme`-shaped values with no
    // reference to `Terminal`/`TerminalColors` in its signature, so there is
    // structurally no code path from one to the other. This test pins that
    // down concretely: a real `Terminal`'s colors are untouched across a
    // preview set-then-clear cycle.
    #[test]
    fn preview_theme_never_touches_terminal_colors() {
        let terminal = Terminal::new(GridSize::new(80, 24));
        let before = terminal.colors.clone();

        let base = Theme::default();
        let mut preview_theme: Option<Theme> = None;
        let _ = active_theme(&base, &preview_theme);

        preview_theme = Some(crate::theme::resolve_theme(Some("Afterglow")));
        let _ = active_theme(&base, &preview_theme);

        preview_theme = None;
        let _ = active_theme(&base, &preview_theme);

        assert_eq!(
            terminal.colors, before,
            "preview_theme changes must not mutate any Terminal's TerminalColors"
        );
    }
}
