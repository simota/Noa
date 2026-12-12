//! Shared chrome palette for noa's own UI surfaces (session sidebar, tab
//! overview). Both surfaces previously carried private near-duplicate color
//! tables; this module is the single source so the dot semantics, attention
//! treatment, and card face colors stay visually unified. GUI-agnostic (no
//! `winit`/`wgpu`): plain `Rgb` values plus a const converter to the straight
//! display-space RGBA the overview's non-sRGB surface expects.

use noa_config::GlassLevel;
use noa_core::Rgb;

/// Near-black navy backdrop behind every card (overview mockup: "暗色の背景").
pub const CHROME_BG: Rgb = Rgb::new(0x09, 0x0c, 0x15);
/// Card face — one step lighter than [`CHROME_BG`].
pub const CHROME_CARD: Rgb = Rgb::new(0x14, 0x17, 0x20);
/// The selected card's background — brighter still, paired with the accent ring.
pub const CHROME_CARD_SELECTED: Rgb = Rgb::new(0x1f, 0x25, 0x33);
/// Title-bar / pill band — distinguishable from the card face.
pub const CHROME_BAND: Rgb = Rgb::new(0x1e, 0x21, 0x2d);
/// Thin resting card border.
pub const CHROME_BORDER: Rgb = Rgb::new(0x4c, 0x51, 0x61);
/// Hairline seam between a chrome surface and the terminal panes — only a
/// hair lighter than [`CHROME_BG`] so the edge reads as a faint depth cue
/// rather than a drawn line competing with the card strokes.
pub const CHROME_DIVIDER: Rgb = Rgb::new(0x14, 0x18, 0x22);
/// Accent of the fallback dark palette: focus ring, selection, hover. The
/// brand orange; [`select_palette`] replaces it with the active theme's
/// [`noa_render::Theme::ui_accent`], so the chrome, the overlay
/// (palette/dialog) selection cues, and the pane focus indicator all read as
/// one hue.
pub const CHROME_ACCENT: Rgb = noa_render::BRAND_ACCENT;
/// Chrome pill face (overview search / hint bars, sidebar menu popup).
pub const CHROME_PILL: Rgb = Rgb::new(0x21, 0x23, 0x36);
/// Thin border around chrome pills.
pub const CHROME_PILL_BORDER: Rgb = Rgb::new(0x40, 0x46, 0x64);
/// Primary chrome text.
pub const CHROME_FG: Rgb = Rgb::new(0xd8, 0xdc, 0xe4);
/// Secondary/dim chrome text.
pub const CHROME_DIM_FG: Rgb = Rgb::new(0x8a, 0x90, 0x9c);

// Status-dot semantics shared by the sidebar cards and the overview title
// bands (FR-11/FR-16): blue = busy, green = idle, yellow = unread bell,
// red = pending attention (a program awaits the user's reply).
pub const CHROME_DOT_BLUE: Rgb = Rgb::new(0x4c, 0x9a, 0xff);
pub const CHROME_DOT_GREEN: Rgb = Rgb::new(0x46, 0xc4, 0x66);
pub const CHROME_DOT_YELLOW: Rgb = Rgb::new(0xe6, 0xb4, 0x50);
pub const CHROME_DOT_RED: Rgb = Rgb::new(0xff, 0x4d, 0x4d);

// Shared shape tokens for every rounded chrome/overlay card (logical px,
// scaled at draw time). Three radius steps — small transient chrome (menus,
// buttons), mid surfaces (overview tiles, pills), large elevated cards
// (sidebar cards, command palette) — and one ring-width scale so "hovered <
// selected < needs-attention" reads consistently across surfaces.
pub const RADIUS_SM: f32 = 6.0;
pub const RADIUS_MD: f32 = 8.0;
pub const RADIUS_LG: f32 = 10.0;
/// Thin accent border over a hovered (not selected) card.
pub const RING_HOVER: f32 = 1.5;
/// The selected/focused card's accent ring.
pub const RING_SELECTED: f32 = 2.0;
/// The red needs-attention ring — thicker than selection, paired with
/// [`GLOW_ATTENTION`], so a pending interaction request is unmissable.
pub const RING_ATTENTION: f32 = 2.5;
/// Outer glow radius accompanying [`RING_SELECTED`].
pub const GLOW_SELECTED: f32 = 8.0;
/// Outer glow radius accompanying [`RING_ATTENTION`].
pub const GLOW_ATTENTION: f32 = 12.0;

/// The full chrome color set as one value, so the sidebar and overview can
/// follow the terminal theme's light/dark polarity (a light theme gets light
/// chrome) instead of staying hardwired dark. [`CHROME_DARK`] reproduces the
/// individual `CHROME_*` constants above exactly.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ChromePalette {
    pub bg: Rgb,
    pub card: Rgb,
    pub card_selected: Rgb,
    pub band: Rgb,
    pub border: Rgb,
    pub divider: Rgb,
    pub accent: Rgb,
    pub pill: Rgb,
    pub pill_border: Rgb,
    pub fg: Rgb,
    pub dim_fg: Rgb,
    pub dot_blue: Rgb,
    pub dot_green: Rgb,
    pub dot_yellow: Rgb,
    pub dot_red: Rgb,
    /// Alpha for the chrome backdrop (sidebar panel fill, overview surface
    /// clear). `1.0` in both opaque palettes; below `1.0` only under
    /// [`glassify`] (`glassmorphism` on any level).
    pub backdrop_alpha: f32,
    /// Alpha for large chrome surfaces — sidebar/overview cards and title
    /// bands. `1.0` in both opaque palettes.
    pub surface_alpha: f32,
    /// Alpha for small transient chrome — search/hint pills, menu popups.
    /// Kept above [`Self::surface_alpha`] so short text on a pill stays
    /// legible against whatever shows through. `1.0` in both opaque palettes.
    pub pill_alpha: f32,
    /// Alpha for the shared overlay surfaces — command palette, search
    /// prompt, confirm dialogs — that this palette installs via
    /// [`swap_palette`]. `1.0` in both opaque palettes; carried *on* the
    /// palette (rather than derived by every installer from [`Self::is_glass`])
    /// so the palette stays the single source `swap_palette` reads from, the
    /// same reason every other alpha here lives on this struct instead of a
    /// second lookup keyed by level.
    pub overlay_alpha: f32,
}

impl ChromePalette {
    /// Whether this palette is a glass variant. Most alpha-aware call sites
    /// multiply unconditionally rather than branching on this; the ones that
    /// do branch are the two the multiply cannot express — the sidebar band's
    /// clear alpha (`0.0` opaque, `backdrop_alpha` glass: scaling `0.0` would
    /// stay `0.0`) and the blend state its composite pipeline is built with,
    /// which is fixed at pipeline creation.
    pub fn is_glass(&self) -> bool {
        self.surface_alpha < 1.0
    }

    /// Straight display-space RGBA for a backdrop fill.
    pub fn backdrop_rgba(&self, color: Rgb) -> [f32; 4] {
        with_alpha(color, self.backdrop_alpha)
    }

    /// Straight display-space RGBA for a card / band face.
    pub fn surface_rgba(&self, color: Rgb) -> [f32; 4] {
        with_alpha(color, self.surface_alpha)
    }

    /// Straight display-space RGBA for a pill / popup face.
    pub fn pill_rgba(&self, color: Rgb) -> [f32; 4] {
        with_alpha(color, self.pill_alpha)
    }
}

/// Backdrop alpha per on-level of `glassmorphism`. The chrome composites with
/// `CardPipeline::ALPHA_REPLACE`, so this *is* the final window alpha over
/// the chrome's area rather than a factor on top of `background-opacity` —
/// most of the blurred desktop reads straight through the panel. Level `1`
/// is already barely a tint, held together by its rim and its text — the
/// look, not a compromise on the way to it; `2`..`5` push further still,
/// matching `noa-config`'s window-opacity levels getting more aggressive too.
/// The top two stay deliberately above zero: at `0.0` the panel stops being
/// a plane at all and the sidebar reads as text floating on the desktop
/// rather than as glass laid over it, which is a different thing than more
/// transparency. `0.014` is about the least tint that still separates the
/// pane from what is behind it once the rim is doing the rest of the work.
fn glass_backdrop_alpha(level: GlassLevel) -> f32 {
    match level {
        GlassLevel::Off => 1.0,
        GlassLevel::One => 0.18,
        GlassLevel::Two => 0.12,
        GlassLevel::Three => 0.07,
        GlassLevel::Four => 0.040,
        GlassLevel::Five => 0.020,
    }
}
/// Card / band alpha per on-level of `glassmorphism`. Tracks
/// [`glass_backdrop_alpha`] a step lighter — a card sitting *on* the panel
/// only has to separate from it, not from the desktop.
fn glass_surface_alpha(level: GlassLevel) -> f32 {
    match level {
        GlassLevel::Off => 1.0,
        GlassLevel::One => 0.16,
        GlassLevel::Two => 0.10,
        GlassLevel::Three => 0.06,
        GlassLevel::Four => 0.034,
        GlassLevel::Five => 0.014,
    }
}
/// Pill / popup alpha per on-level of `glassmorphism` — deliberately the most
/// opaque of the three at every level; pills carry the smallest text. Its
/// ladder is the shallowest of the three for that reason: by level `5` the
/// backdrop has given up nine tenths of its opacity and the pill only three
/// quarters, because a search pill that faded in step would be unreadable
/// well before the panel behind it stopped being legible.
fn glass_pill_alpha(level: GlassLevel) -> f32 {
    match level {
        GlassLevel::Off => 1.0,
        GlassLevel::One => 0.34,
        GlassLevel::Two => 0.26,
        GlassLevel::Three => 0.18,
        GlassLevel::Four => 0.125,
        GlassLevel::Five => 0.085,
    }
}
/// Alpha for the shared overlay surfaces — command palette, search prompt,
/// confirm dialogs — per on-level of `glassmorphism`. Higher than the chrome
/// alphas above at every level because these cards float over the *terminal
/// grid* rather than over the desktop: they blend with running output, so
/// they keep more weight than the chrome faces above — enough that the text
/// under a dialog reads as texture behind glass rather than as competing
/// content.
fn glass_overlay_alpha(level: GlassLevel) -> f32 {
    match level {
        GlassLevel::Off => 1.0,
        GlassLevel::One => 0.68,
        GlassLevel::Two => 0.58,
        GlassLevel::Three => 0.48,
        GlassLevel::Four => 0.40,
        GlassLevel::Five => 0.32,
    }
}
/// How far the frosted rim pulls the border tokens toward [`ChromePalette::fg`],
/// per on-level of `glassmorphism`. A translucent face loses the
/// face-vs-backdrop luminance step that normally draws the card edge, so the
/// edge has to be carried by the stroke instead — and the more transparent
/// the face gets at a higher level, the more of that job the rim has to
/// inherit, so this climbs alongside the alphas above falling.
///
/// `Five` reaches `1.0`: the rim *is* [`ChromePalette::fg`], the same value
/// the pane's own text is drawn in. That is the ceiling in the literal
/// sense — there is nothing past "the edge is as present as the content" —
/// and it is why [`noa_config::GlassLevel`] stops at five. It is also what
/// keeps the top levels reading as glass rather than as absence: a face at
/// `0.014` contributes almost nothing, so every bit of the pane's geometry
/// has to come from a bright, fully-present edge.
fn glass_rim_mix(level: GlassLevel) -> f32 {
    match level {
        GlassLevel::Off => 0.0,
        GlassLevel::One => 0.70,
        GlassLevel::Two => 0.80,
        GlassLevel::Three => 0.88,
        GlassLevel::Four => 0.94,
        GlassLevel::Five => 1.00,
    }
}

/// Derive the frosted-glass variant of an opaque palette at `level`:
/// translucent faces plus a brightened rim so each surface still reads as a
/// distinct plane once the face alone no longer separates it from the
/// backdrop. Hues are untouched, so a glass palette keeps its light/dark
/// polarity. `GlassLevel::Off` returns `base` untouched — there is no glass
/// variant of "off".
pub fn glassify(base: ChromePalette, level: GlassLevel) -> ChromePalette {
    if !level.is_on() {
        return base;
    }
    let rim_mix = glass_rim_mix(level);
    ChromePalette {
        border: mix(base.border, base.fg, rim_mix),
        pill_border: mix(base.pill_border, base.fg, rim_mix),
        backdrop_alpha: glass_backdrop_alpha(level),
        surface_alpha: glass_surface_alpha(level),
        pill_alpha: glass_pill_alpha(level),
        overlay_alpha: glass_overlay_alpha(level),
        ..base
    }
}

/// Linear channel mix (`t` = 0 → `a`, 1 → `b`).
fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let ch = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t).round() as u8;
    Rgb::new(ch(a.r, b.r), ch(a.g, b.g), ch(a.b, b.b))
}

fn with_alpha(color: Rgb, alpha: f32) -> [f32; 4] {
    [
        color.r as f32 / 255.0,
        color.g as f32 / 255.0,
        color.b as f32 / 255.0,
        alpha,
    ]
}

/// The original dark chrome — byte-identical to the `CHROME_*` constants.
pub const CHROME_DARK: ChromePalette = ChromePalette {
    bg: CHROME_BG,
    card: CHROME_CARD,
    card_selected: CHROME_CARD_SELECTED,
    band: CHROME_BAND,
    border: CHROME_BORDER,
    divider: CHROME_DIVIDER,
    accent: CHROME_ACCENT,
    pill: CHROME_PILL,
    pill_border: CHROME_PILL_BORDER,
    fg: CHROME_FG,
    dim_fg: CHROME_DIM_FG,
    dot_blue: CHROME_DOT_BLUE,
    dot_green: CHROME_DOT_GREEN,
    dot_yellow: CHROME_DOT_YELLOW,
    dot_red: CHROME_DOT_RED,
    backdrop_alpha: 1.0,
    surface_alpha: 1.0,
    pill_alpha: 1.0,
    overlay_alpha: 1.0,
};

/// Light-polarity chrome for light terminal themes: the same relationships as
/// the dark set (backdrop < card < selected card, hairline seam, dim vs
/// primary text) mirrored around a light neutral, with the status-dot hues
/// darkened enough to keep ≥3:1 contrast against the light card face.
pub const CHROME_LIGHT: ChromePalette = ChromePalette {
    bg: Rgb::new(0xec, 0xee, 0xf4),
    card: Rgb::new(0xf7, 0xf8, 0xfb),
    card_selected: Rgb::new(0xe3, 0xeb, 0xf8),
    band: Rgb::new(0xe2, 0xe5, 0xee),
    border: Rgb::new(0xb8, 0xbf, 0xcf),
    divider: Rgb::new(0xdf, 0xe2, 0xec),
    // `CHROME_ACCENT` darkened to 3:1 against this palette's faces — what
    // `themed` yields for the brand accent (pinned by a test below).
    accent: Rgb::new(0xab, 0x7a, 0x2d),
    pill: Rgb::new(0xe8, 0xea, 0xf2),
    pill_border: Rgb::new(0xc2, 0xc8, 0xda),
    fg: Rgb::new(0x23, 0x29, 0x3a),
    dim_fg: Rgb::new(0x6a, 0x72, 0x84),
    dot_blue: Rgb::new(0x2f, 0x7f, 0xe0),
    dot_green: Rgb::new(0x2c, 0x9e, 0x50),
    dot_yellow: Rgb::new(0xb9, 0x8a, 0x1e),
    dot_red: Rgb::new(0xe0, 0x31, 0x31),
    backdrop_alpha: 1.0,
    surface_alpha: 1.0,
    pill_alpha: 1.0,
    overlay_alpha: 1.0,
};

/// The chrome polarity chosen from the resolved terminal theme, set at
/// GPU/theme init (before any chrome surface draws) and swappable afterward
/// so a runtime theme change (theme-settings-ui R-13) can replace it in
/// place. `parking_lot::RwLock` (not `std::sync::RwLock`) so callers never
/// have to reason about lock poisoning, matching the rest of the crate.
static ACTIVE_PALETTE: parking_lot::RwLock<Option<ChromePalette>> = parking_lot::RwLock::new(None);

/// `base` with its accent replaced by `theme`'s UI accent, clamped to
/// [`noa_render::UI_ACCENT_MIN_CONTRAST`] against every opaque face the
/// accent is drawn on (rings on the backdrop and cards, text on bands/pills).
fn themed(base: ChromePalette, theme: &noa_render::Theme) -> ChromePalette {
    ChromePalette {
        accent: noa_render::accent_on(
            theme.ui_accent(),
            &[base.bg, base.card, base.card_selected, base.band, base.pill],
        ),
        ..base
    }
}

/// Select light or dark chrome from the terminal theme's polarity, carrying
/// the theme's own UI accent. The first
/// call initializes the active palette; every later call (a theme-settings
/// confirm swapping in a newly resolved theme, or a second window reusing
/// the shared GPU) now replaces it rather than no-op'ing — see
/// [`swap_palette`] to install an already-built [`ChromePalette`] directly.
/// `level` installs the [`glassify`]'d variant of the chosen polarity at that
/// level; [`GlassLevel::Off`] installs the byte-identical opaque palette this
/// function has always installed, so the default path is unchanged.
pub fn select_palette(theme: &noa_render::Theme, level: GlassLevel) {
    swap_palette(palette_for(theme, level));
}

/// The palette [`select_palette`] installs for `theme` at `level`, without
/// installing it: what contrast tests check the chrome's inks against.
pub fn palette_for(theme: &noa_render::Theme, level: GlassLevel) -> ChromePalette {
    let base = if theme.is_light() {
        CHROME_LIGHT
    } else {
        CHROME_DARK
    };
    glassify(themed(base, theme), level)
}

/// Replace the active chrome palette in place (theme-settings-ui R-13's
/// chrome swap). Every reader observes the new value on its next [`palette`]
/// call; no GPU/renderer state lives here, so this alone never needs a
/// texture rebuild (that is [`super::state::ChromeTextures::reset`]'s job).
pub fn swap_palette(new: ChromePalette) {
    // The overlay surfaces (command palette, prompts, dialogs) are painted
    // from `noa_render::OverlayStyle`, not from this palette, but they are
    // the same UI language and must frost together — so the one place that
    // installs a palette also installs their alpha. Doing it here rather
    // than at each `select_palette` call site means no path can install a
    // glass palette and leave the overlays opaque. Read off the palette
    // itself (not re-derived from `is_glass()`) so the palette stays the
    // single source of truth for every alpha, level-aware ones included.
    noa_render::set_overlay_surface_alpha(new.overlay_alpha);
    *ACTIVE_PALETTE.write() = Some(new);
}

/// The active chrome palette (dark until [`select_palette`]/[`swap_palette`]
/// runs), returned by value.
///
/// **Deadlock hazard**: this copies the palette out and drops the read guard
/// before returning specifically so no caller can be tempted to hold onto a
/// `&ChromePalette` across another call into this module — `ChromePalette`
/// is `Copy`, so there is never a reason to borrow it instead of copying it.
/// A caller that held the old `&'static` reference across a nested
/// `palette()` call would have deadlocked the instant `palette()` started
/// taking a lock; returning an owned copy makes that class of bug
/// unrepresentable.
pub fn palette() -> ChromePalette {
    ACTIVE_PALETTE.read().unwrap_or(CHROME_DARK)
}

/// The overlay cards' danger ink (a failed save, a low-contrast warning) in
/// `theme`, the theme the card is drawn in — a previewed one included, not
/// the committed chrome palette: its ANSI red raised to the text floor on
/// both grounds such text sits on, the card face and the selected-row band.
pub fn overlay_danger(theme: &noa_render::Theme, style: &noa_render::OverlayStyle) -> Rgb {
    let opaque = |[r, g, b, _]: [f32; 4]| {
        Rgb::new(
            (r * 255.0).round() as u8,
            (g * 255.0).round() as u8,
            (b * 255.0).round() as u8,
        )
    };
    readable_on(
        theme.palette[1],
        &[opaque(style.surface_bg()), opaque(style.selected_bg())],
        TEXT_MIN_CONTRAST,
    )
}

/// Convert a chrome `Rgb` to straight display-space RGBA. The overview and
/// sidebar surfaces use non-sRGB formats (`Bgra8Unorm`), so the components
/// are a plain `/255` with no gamma re-encode.
pub const fn rgba(color: Rgb) -> [f32; 4] {
    [
        color.r as f32 / 255.0,
        color.g as f32 / 255.0,
        color.b as f32 / 255.0,
        1.0,
    ]
}

/// WCAG floor for chrome text (state words, labels) on its own ground.
pub const TEXT_MIN_CONTRAST: f32 = 4.5;
/// WCAG floor for chrome marks that are not text (scrollbar thumb, rings).
pub const MARK_MIN_CONTRAST: f32 = 3.0;

/// `fg` as it is when it reaches `minimum` (a WCAG contrast ratio) against
/// every one of `grounds`, else moved toward black or white, whichever gets
/// there with the smaller change; where neither does, the better of the
/// two. The app's one contrast clamp for chrome ink drawn on theme-derived
/// grounds, whose colour is only known once the terminal theme is: the
/// sidebar, the overview, the overlay cards' danger ink and the board all
/// take their floors from it.
pub fn readable_on(fg: Rgb, grounds: &[Rgb], minimum: f32) -> Rgb {
    let worst = |color: Rgb| {
        grounds
            .iter()
            .map(|&ground| noa_render::contrast_ratio(color, ground))
            .fold(f32::INFINITY, f32::min)
    };
    if worst(fg) >= minimum {
        return fg;
    }
    // The least blend toward `pole` that reaches the floor (`1.0`, the pole
    // itself, when none does).
    let toward = |pole: Rgb| {
        if worst(pole) < minimum {
            return (pole, 1.0);
        }
        let (mut lo, mut hi) = (0.0f32, 1.0f32);
        for _ in 0..12 {
            let mid = (lo + hi) / 2.0;
            if worst(noa_render::blend(fg, pole, mid)) >= minimum {
                hi = mid;
            } else {
                lo = mid;
            }
        }
        (noa_render::blend(fg, pole, hi), hi)
    };
    let (dark, dark_by) = toward(Rgb::new(0, 0, 0));
    let (light, light_by) = toward(Rgb::new(0xff, 0xff, 0xff));
    match (worst(dark) >= minimum, worst(light) >= minimum) {
        (true, true) if dark_by <= light_by => dark,
        (true, true) | (false, true) => light,
        (true, false) => dark,
        (false, false) if worst(dark) >= worst(light) => dark,
        (false, false) => light,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgba_maps_channels_to_unit_range() {
        assert_eq!(rgba(Rgb::new(0, 0, 0)), [0.0, 0.0, 0.0, 1.0]);
        assert_eq!(rgba(Rgb::new(255, 255, 255)), [1.0, 1.0, 1.0, 1.0]);
        let mid = rgba(CHROME_ACCENT);
        assert!((mid[0] - 0xe8 as f32 / 255.0).abs() < f32::EPSILON);
        assert_eq!(mid[3], 1.0);
    }

    // This module is shared by GUI-agnostic pure modules; keep it free of
    // windowing/GPU imports (same rule as sidebar.rs / session_store.rs).
    #[test]
    fn chrome_is_gui_agnostic() {
        let source = include_str!("chrome.rs");
        for forbidden in [
            ["use ", "winit"].concat(),
            ["use ", "wgpu"].concat(),
            ["winit", "::"].concat(),
            ["wgpu", "::"].concat(),
        ] {
            assert!(
                !source.contains(&forbidden),
                "chrome.rs must not reference `{forbidden}`"
            );
        }
    }

    // `ACTIVE_PALETTE` is a shared process-wide static; cargo runs tests in
    // parallel by default, so any test that swaps it must serialize against
    // every other such test or their swap+assert sequences interleave and
    // become flaky.
    static PALETTE_TEST_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

    /// The unset default theme: dark, hueless cursor -> brand accent.
    fn dark_theme() -> noa_render::Theme {
        noa_render::Theme::new()
    }

    /// The default theme with its polarity flipped (cursor still hueless).
    fn light_theme() -> noa_render::Theme {
        let mut theme = noa_render::Theme::new();
        std::mem::swap(&mut theme.default_fg, &mut theme.default_bg);
        theme
    }

    // P-008: `theme = Noa` locks the chrome accent to the brand orange, the
    // same value as its cursor.
    #[test]
    fn noa_theme_chrome_accent_is_the_brand_orange() {
        let noa = crate::theme::resolve_theme(Some("Noa"));
        assert_eq!(themed(CHROME_DARK, &noa).accent, Rgb::new(0xe8, 0xa3, 0x3d));
        assert_eq!(
            noa_render::OverlayStyle::from_theme(&noa).accent(),
            rgba(Rgb::new(0xe8, 0xa3, 0x3d))
        );
    }

    // P-008: across the whole bundled catalog the accent clears 3:1 against
    // every chrome face it is drawn on, the overlay card face, and the
    // terminal background the pane focus ring sits on.
    #[test]
    fn every_bundled_theme_accent_clears_the_contrast_floor() {
        let floor = noa_render::UI_ACCENT_MIN_CONTRAST;
        assert_eq!(noa_theme::THEMES.len(), 575);
        for (name, _) in noa_theme::THEMES {
            let theme = crate::theme::resolve_theme(Some(name));
            let base = if theme.is_light() {
                CHROME_LIGHT
            } else {
                CHROME_DARK
            };
            let chrome = themed(base, &theme);
            for face in [
                chrome.bg,
                chrome.card,
                chrome.card_selected,
                chrome.band,
                chrome.pill,
            ] {
                let ratio = noa_render::contrast_ratio(chrome.accent, face);
                assert!(ratio >= floor, "{name}: chrome accent {ratio}");
            }
            // The overlay accent is also held on the selected band (R-8);
            // `every_bundled_theme_overlay_text_clears_the_text_floor` checks
            // it there.
            let overlay_face = noa_render::blend(theme.default_bg, theme.default_fg, 0.08);
            let [r, g, b, _] = noa_render::OverlayStyle::from_theme(&theme).accent();
            let overlay_accent = Rgb::new(
                (r * 255.0).round() as u8,
                (g * 255.0).round() as u8,
                (b * 255.0).round() as u8,
            );
            let ratio = noa_render::contrast_ratio(overlay_accent, overlay_face);
            assert!(ratio >= floor, "{name}: overlay accent {ratio}");
            let focus = noa_render::accent_on(theme.ui_accent(), &[theme.default_bg]);
            let ratio = noa_render::contrast_ratio(focus, theme.default_bg);
            assert!(ratio >= floor, "{name}: focus ring {ratio}");
        }
    }

    // X-1/SET-7/R-8: across the whole bundled catalog, the overlay cards'
    // text (full and muted) and danger ink clear the 4.5:1 text floor on
    // both grounds they are drawn on (card face and selected-row band, which
    // is also the search prompt's and copy-mode badge's ground), and the
    // accent bar drawn along that band clears 3:1 on it, light and dark
    // themes alike — and the danger ink follows the theme it is drawn in.
    // The band itself gives way where no ink could clear both grounds, so
    // the floor holds on every theme (Blue Dolphin and Grass were capped).
    #[test]
    fn every_bundled_theme_overlay_text_clears_the_text_floor() {
        let floor = noa_render::OVERLAY_TEXT_MIN_CONTRAST;
        let opaque = |[r, g, b, _]: [f32; 4]| {
            Rgb::new(
                (r * 255.0).round() as u8,
                (g * 255.0).round() as u8,
                (b * 255.0).round() as u8,
            )
        };
        let (mut light_seen, mut dark_seen) = (false, false);
        for (name, _) in noa_theme::THEMES {
            let theme = crate::theme::resolve_theme(Some(name));
            light_seen |= theme.is_light();
            dark_seen |= !theme.is_light();
            let style = noa_render::OverlayStyle::from_theme(&theme);
            let grounds = [opaque(style.surface_bg()), opaque(style.selected_bg())];
            let worst = |ink: Rgb| {
                grounds
                    .iter()
                    .map(|&ground| noa_render::contrast_ratio(ink, ground))
                    .fold(f32::MAX, f32::min)
            };
            let text = worst(opaque(style.surface_fg()));
            assert!(text >= floor, "{name}: text {text}");
            let muted = worst(opaque(style.muted_fg()));
            assert!(muted >= floor, "{name}: muted text {muted}");
            let danger = worst(overlay_danger(&theme, &style));
            assert!(danger >= floor, "{name}: danger text {danger}");
            let bar = worst(opaque(style.accent()));
            assert!(
                bar >= noa_render::UI_ACCENT_MIN_CONTRAST,
                "{name}: accent bar {bar}"
            );
        }
        assert!(light_seen && dark_seen);
        let light = crate::theme::resolve_theme(Some("GitHub Light Default"));
        let dark = crate::theme::resolve_theme(Some("iTerm2 Solarized Dark"));
        assert_ne!(
            overlay_danger(&light, &noa_render::OverlayStyle::from_theme(&light)),
            overlay_danger(&dark, &noa_render::OverlayStyle::from_theme(&dark)),
        );
    }

    #[test]
    fn light_palette_accent_is_the_clamped_brand_accent() {
        assert_eq!(
            themed(CHROME_LIGHT, &light_theme()).accent,
            CHROME_LIGHT.accent
        );
    }

    // AC-9: swapping the active palette is visible to the next read, with no
    // `GpuState`/GPU involved at all.
    #[test]
    fn swap_palette_is_visible_to_next_read() {
        let _guard = PALETTE_TEST_LOCK.lock();
        swap_palette(CHROME_DARK);
        assert_eq!(palette(), CHROME_DARK);
        swap_palette(CHROME_LIGHT);
        assert_eq!(palette(), CHROME_LIGHT);
        // Leave the shared static in its default polarity for any other test
        // in this process that reads it via `palette()`.
        swap_palette(CHROME_DARK);
    }

    // The whole point of the default-off contract: `glassmorphism = off`
    // must install exactly the palette that existed before the level did, so
    // every alpha-aware call site multiplies by 1.0 and every color is
    // untouched. A regression here is a silent visual/perf change for users
    // who never opted in.
    #[test]
    fn opaque_palettes_are_fully_opaque_and_unmodified() {
        for base in [CHROME_DARK, CHROME_LIGHT] {
            assert_eq!(base.backdrop_alpha, 1.0);
            assert_eq!(base.surface_alpha, 1.0);
            assert_eq!(base.pill_alpha, 1.0);
            assert_eq!(base.overlay_alpha, 1.0);
            assert!(!base.is_glass());
            assert_eq!(base.surface_rgba(base.card), rgba(base.card));
            assert_eq!(base.backdrop_rgba(base.bg), rgba(base.bg));
            assert_eq!(base.pill_rgba(base.pill), rgba(base.pill));
        }
    }

    #[test]
    fn select_palette_off_installs_the_opaque_palette() {
        let _guard = PALETTE_TEST_LOCK.lock();
        select_palette(&dark_theme(), GlassLevel::Off);
        assert_eq!(palette(), CHROME_DARK);
        select_palette(&light_theme(), GlassLevel::Off);
        assert_eq!(palette(), CHROME_LIGHT);
        swap_palette(CHROME_DARK);
    }

    #[test]
    fn select_palette_on_installs_the_glass_palette() {
        let _guard = PALETTE_TEST_LOCK.lock();
        select_palette(&dark_theme(), GlassLevel::One);
        let dark_glass = palette();
        assert_eq!(dark_glass, glassify(CHROME_DARK, GlassLevel::One));
        assert!(dark_glass.is_glass());
        select_palette(&light_theme(), GlassLevel::One);
        assert_eq!(palette(), glassify(CHROME_LIGHT, GlassLevel::One));
        swap_palette(CHROME_DARK);
    }

    // `glassify` at `Off` is a documented no-op — there is no glass variant
    // of "off", so every alpha-aware call site downstream of a
    // `select_palette(_, GlassLevel::Off)` behaves exactly as it did before
    // levels existed.
    #[test]
    fn glassify_at_off_is_a_no_op() {
        for base in [CHROME_DARK, CHROME_LIGHT] {
            assert_eq!(glassify(base, GlassLevel::Off), base);
        }
    }

    // Glass changes alpha and the rim, never the face hues — so a glass
    // palette keeps its light/dark polarity and every hue-derived cue (status
    // dots, accent ring, text) stays exactly where the opaque palette put it,
    // at every on-level.
    #[test]
    fn glassify_preserves_hues_and_only_lightens_the_rim() {
        for base in [CHROME_DARK, CHROME_LIGHT] {
            for level in GlassLevel::ON_LEVELS {
                let glass = glassify(base, level);
                assert_eq!(glass.bg, base.bg);
                assert_eq!(glass.card, base.card);
                assert_eq!(glass.card_selected, base.card_selected);
                assert_eq!(glass.band, base.band);
                assert_eq!(glass.accent, base.accent);
                assert_eq!(glass.fg, base.fg);
                assert_eq!(glass.dim_fg, base.dim_fg);
                assert_eq!(glass.dot_red, base.dot_red);
                assert_ne!(glass.border, base.border, "{level:?}");
                assert_ne!(glass.pill_border, base.pill_border, "{level:?}");
                assert!(glass.backdrop_alpha < 1.0);
                assert!(glass.surface_alpha < 1.0);
                // Pills carry the smallest text, so they stay the most
                // opaque of the three chrome alphas at every level.
                assert!(glass.pill_alpha > glass.surface_alpha);
            }
        }
    }

    // Level `1` must remain byte-identical to `glassmorphism = true`'s
    // original (pre-level) look — an existing config must not change
    // appearance just because the key grew levels.
    #[test]
    fn level_one_matches_todays_constants() {
        for base in [CHROME_DARK, CHROME_LIGHT] {
            let glass = glassify(base, GlassLevel::One);
            assert_eq!(glass.backdrop_alpha, 0.18);
            assert_eq!(glass.surface_alpha, 0.16);
            assert_eq!(glass.pill_alpha, 0.34);
            assert_eq!(glass.overlay_alpha, 0.68);
        }
    }

    // Each level strictly more transparent than the last (alphas fall, rim
    // mix rises to carry more of the edge) — the 5-step ladder is an actual
    // ladder, not five names for one look.
    #[test]
    fn glass_alphas_strictly_decrease_and_rim_mix_strictly_increases_by_level() {
        for base in [CHROME_DARK, CHROME_LIGHT] {
            let ladder: Vec<_> = GlassLevel::ON_LEVELS
                .iter()
                .map(|&level| glassify(base, level))
                .collect();

            for pair in ladder.windows(2) {
                let (lower, higher) = (pair[0], pair[1]);
                assert!(lower.backdrop_alpha > higher.backdrop_alpha);
                assert!(lower.surface_alpha > higher.surface_alpha);
                assert!(lower.pill_alpha > higher.pill_alpha);
                assert!(lower.overlay_alpha > higher.overlay_alpha);

                // The rim mix isn't a public field — it is baked into
                // `border`/`pill_border` at `glassify` time — so measure it
                // where it lands rather than re-reading the table `glassify`
                // itself reads. Asserting on `glass_rim_mix()` directly would
                // hold by construction for *any* `glassify`, including one
                // that pinned every level to the same rim, which is precisely
                // the regression this ladder exists to catch.
                assert!(
                    rim_distance(base, higher) > rim_distance(base, lower),
                    "the rim must travel further toward fg at each level"
                );
            }

            let top = ladder.last().copied().expect("ON_LEVELS is non-empty");
            assert!(
                top.backdrop_alpha > 0.0 && top.surface_alpha > 0.0,
                "the most transparent level must still be a pane, not absence"
            );
        }
    }

    /// How far `glass`'s rim has been pulled from the opaque palette's border
    /// toward its foreground, as a plain channel-sum distance. Measured on
    /// `glassify`'s actual output — see its caller for why the private table
    /// is deliberately not consulted here.
    fn rim_distance(base: ChromePalette, glass: ChromePalette) -> i32 {
        let channel = |a: u8, b: u8| (a as i32 - b as i32).abs();
        channel(glass.border.r, base.border.r)
            + channel(glass.border.g, base.border.g)
            + channel(glass.border.b, base.border.b)
    }

    // The overlay surfaces frost with the chrome, from the same install:
    // a glass palette installs the overlay alpha, and the opaque palettes
    // put it back to 1.0 so turning `glassmorphism` off leaves no
    // half-translucent command palette behind.
    #[test]
    fn swapping_a_palette_installs_the_matching_overlay_alpha() {
        let _guard = PALETTE_TEST_LOCK.lock();
        swap_palette(glassify(CHROME_DARK, GlassLevel::One));
        assert_eq!(
            noa_render::overlay_surface_alpha(),
            glass_overlay_alpha(GlassLevel::One)
        );

        swap_palette(CHROME_DARK);
        assert_eq!(noa_render::overlay_surface_alpha(), 1.0);

        select_palette(&light_theme(), GlassLevel::One);
        assert_eq!(
            noa_render::overlay_surface_alpha(),
            glass_overlay_alpha(GlassLevel::One)
        );
        select_palette(&light_theme(), GlassLevel::Off);
        assert_eq!(noa_render::overlay_surface_alpha(), 1.0);
        swap_palette(CHROME_DARK);
    }

    // The overlay cards float over the terminal grid rather than over the
    // desktop, so they must keep more weight than the chrome surfaces that
    // sit directly on the blurred background — while still being glass, at
    // every on-level.
    #[test]
    fn overlay_alpha_stays_above_the_chrome_surface_alphas() {
        let _guard = PALETTE_TEST_LOCK.lock();
        for level in GlassLevel::ON_LEVELS {
            swap_palette(glassify(CHROME_DARK, level));
            let glass = palette();
            let overlay = noa_render::overlay_surface_alpha();
            assert!(
                overlay > glass.pill_alpha,
                "level={level:?} overlay={overlay}"
            );
            assert!(overlay < 1.0, "level={level:?} overlay={overlay}");
        }
        swap_palette(CHROME_DARK);
    }

    #[test]
    fn glass_alphas_reach_the_rgba_helpers() {
        let glass = glassify(CHROME_DARK, GlassLevel::One);
        assert_eq!(glass.surface_rgba(glass.card)[3], glass.surface_alpha);
        assert_eq!(glass.backdrop_rgba(glass.bg)[3], glass.backdrop_alpha);
        assert_eq!(glass.pill_rgba(glass.pill)[3], glass.pill_alpha);
        // RGB is untouched by the alpha helpers.
        assert_eq!(glass.surface_rgba(glass.card)[..3], rgba(glass.card)[..3]);
    }

    // Deadlock regression: `palette()` must copy the value out and drop its
    // read guard before returning, so a caller can safely call `palette()`
    // again from inside a closure that already "holds" a previous read
    // (i.e. holds the copied value, not a guard). Before this change,
    // `palette()` returned `&'static ChromePalette` borrowed from the lock;
    // a swappable lock behind that same signature would have deadlocked here
    // the moment `swap_palette` needed exclusive access while a read guard
    // was still alive across the nested call.
    #[test]
    fn nested_read_does_not_deadlock() {
        let _guard = PALETTE_TEST_LOCK.lock();
        swap_palette(CHROME_DARK);
        let outer = palette();
        // `outer` is an owned copy, not a guard, so this nested read (and a
        // concurrent write, if one raced in) cannot block on `outer`.
        let inner = palette();
        assert_eq!(outer, inner);
        swap_palette(CHROME_LIGHT);
        assert_eq!(palette(), CHROME_LIGHT);
        swap_palette(CHROME_DARK);
    }
}
