//! Palette / theme resolution: `Color -> [f32; 4]` (straight,
//! non-premultiplied, sRGB-encoded 0..1 components). The renderer converts
//! these values to the target surface's output space immediately before
//! uploading clear colors and cell instances.
//!
//! Uses the shared xterm 256-color table (16 ANSI + 6x6x6 cube + 24 grayscale
//! ramp) plus a default foreground/background, mirroring Ghostty's default
//! theme.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};

use noa_core::{
    Color, DEFAULT_BG, DEFAULT_CURSOR, DEFAULT_FG, MetricModifier, Rgb, TerminalColor,
    UnfocusedCursorStyle, xterm_palette,
};
use noa_grid::TerminalColors;

pub const DEFAULT_MINIMUM_CONTRAST: f32 = 1.0;

/// Noa's single brand accent (`docs/mascot-profile.md`: the one warm
/// terminal-orange, "never a second accent"). The UI accent of every theme
/// whose cursor carries no usable hue of its own — the unset default
/// included — see [`Theme::ui_accent`].
pub const BRAND_ACCENT: Rgb = Rgb::new(0xe8, 0xa3, 0x3d);

/// WCAG floor (UI component / large text) every UI accent must clear against
/// the surfaces it is drawn on — enforced by [`accent_on`].
pub const UI_ACCENT_MIN_CONTRAST: f32 = 3.0;

/// WCAG AA floor for overlay *text* (hints, counters, headings, errors)
/// against every ground it is drawn on — enforced by [`text_on`].
pub const OVERLAY_TEXT_MIN_CONTRAST: f32 = 4.5;

/// A resolved terminal color theme: default fg/bg plus the 256-color palette.
///
/// `PartialEq` (WP4): every field is an integer `Rgb`, so value equality is
/// cheap and exact — used by the renderer's per-pane invalidation key to
/// detect a theme swap without needing a separate identity/id field.
#[derive(Clone, Debug, PartialEq)]
pub struct Theme {
    pub default_fg: Rgb,
    pub default_bg: Rgb,
    pub cursor: Rgb,
    pub selection_fg: Rgb,
    pub selection_bg: Rgb,
    pub search_fg: Rgb,
    pub search_bg: Rgb,
    pub active_search_fg: Rgb,
    pub active_search_bg: Rgb,
    /// WCAG contrast-ratio floor for rendered text/cursor colors. `1.0`
    /// leaves theme colors untouched; `21.0` is the theoretical maximum.
    pub minimum_contrast: f32,
    /// Index 0..=255: 16 ANSI + 6x6x6 color cube (16..=231) + grayscale ramp (232..=255).
    pub palette: [Rgb; 256],
    pub cursor_appearance: CursorAppearance,
}

/// The `cursor-*` and `adjust-cursor-*` config keys the renderer reads.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CursorAppearance {
    pub color: Option<TerminalColor>,
    pub text: Option<TerminalColor>,
    pub opacity: f32,
    pub thickness: Option<MetricModifier>,
    pub height: Option<MetricModifier>,
    pub unfocused_style: UnfocusedCursorStyle,
    pub unfocused_color: Option<TerminalColor>,
}

impl Default for CursorAppearance {
    fn default() -> Self {
        Self {
            color: None,
            text: None,
            opacity: 1.0,
            thickness: None,
            height: None,
            unfocused_style: UnfocusedCursorStyle::BlockHollow,
            unfocused_color: None,
        }
    }
}

impl Default for Theme {
    fn default() -> Self {
        Self::new()
    }
}

impl Theme {
    pub fn new() -> Self {
        Theme {
            default_fg: DEFAULT_FG,
            default_bg: DEFAULT_BG,
            cursor: DEFAULT_CURSOR,
            selection_fg: DEFAULT_BG,
            selection_bg: DEFAULT_FG,
            search_fg: Rgb::new(0x1b, 0x1b, 0x1b),
            search_bg: Rgb::new(0xff, 0xd7, 0x5f),
            active_search_fg: Rgb::new(0xff, 0xff, 0xff),
            active_search_bg: Rgb::new(0x00, 0x87, 0xaf),
            minimum_contrast: DEFAULT_MINIMUM_CONTRAST,
            palette: xterm_palette(),
            cursor_appearance: CursorAppearance::default(),
        }
    }

    /// Whether this theme's default background is light (perceived luminance
    /// above mid-gray). Drives the polarity of noa's own chrome surfaces
    /// (sidebar / tab overview) so a light terminal theme gets light chrome.
    pub fn is_light(&self) -> bool {
        let bg = self.default_bg;
        // Rec. 709 luma on the raw 8-bit channels — polarity only needs a
        // coarse split, not gamma-exact luminance.
        let luma = 0.2126 * f32::from(bg.r) + 0.7152 * f32::from(bg.g) + 0.0722 * f32::from(bg.b);
        luma > 127.5
    }

    /// Resolve a cell color to an RGBA tuple, `0..=1` per channel.
    ///
    /// `is_fg` picks the default-color fallback (foreground vs background);
    /// palette/rgb colors resolve identically regardless of slot.
    pub fn resolve(&self, c: Color, is_fg: bool) -> [f32; 4] {
        let rgb = match c {
            Color::Default => {
                if is_fg {
                    self.default_fg
                } else {
                    self.default_bg
                }
            }
            Color::Palette(idx) => self.palette[idx as usize],
            Color::Rgb(rgb) => rgb,
        };
        rgba(rgb)
    }

    pub fn resolve_with_colors(&self, c: Color, is_fg: bool, colors: &TerminalColors) -> [f32; 4] {
        rgba(self.resolve_rgb_with_colors(c, is_fg, colors))
    }

    pub fn default_bg_with_colors(&self, colors: &TerminalColors) -> [f32; 4] {
        rgba(colors.default_bg().unwrap_or(self.default_bg))
    }

    pub fn cursor_with_colors(&self, colors: &TerminalColors) -> [f32; 4] {
        rgba(colors.cursor().unwrap_or(self.cursor))
    }

    pub fn selection_fg(&self) -> [f32; 4] {
        rgba(self.selection_fg)
    }

    pub fn selection_bg(&self) -> [f32; 4] {
        rgba(self.selection_bg)
    }

    pub fn search_fg(&self) -> [f32; 4] {
        rgba(self.search_fg)
    }

    pub fn search_bg(&self) -> [f32; 4] {
        rgba(self.search_bg)
    }

    pub fn active_search_fg(&self) -> [f32; 4] {
        rgba(self.active_search_fg)
    }

    pub fn active_search_bg(&self) -> [f32; 4] {
        rgba(self.active_search_bg)
    }

    pub(crate) fn resolve_rgb_with_colors(
        &self,
        c: Color,
        is_fg: bool,
        colors: &TerminalColors,
    ) -> Rgb {
        match c {
            Color::Default => {
                if is_fg {
                    colors.default_fg().unwrap_or(self.default_fg)
                } else {
                    colors.default_bg().unwrap_or(self.default_bg)
                }
            }
            Color::Palette(idx) => colors.palette(idx).unwrap_or(self.palette[idx as usize]),
            Color::Rgb(rgb) => rgb,
        }
    }

    pub(crate) fn contrast_adjusted_fg(&self, fg: Rgb, bg: Rgb) -> Rgb {
        ensure_minimum_contrast(fg, bg, self.minimum_contrast)
    }

    /// Whether [`Self::contrast_adjusted_fg`] can return anything but `fg`:
    /// false exactly when `ensure_minimum_contrast` takes its `minimum <= 1`
    /// early return (the default), so callers may skip it.
    pub(crate) fn contrast_floor_active(&self) -> bool {
        let floor = self.minimum_contrast.clamp(1.0, 21.0);
        floor > 1.0 || floor.is_nan()
    }

    /// Left-gutter accent for a restored-record row range
    /// (`FrameSnapshot::record_rows` — scrollback rehydrated from a
    /// persisted snapshot rather than live pty output, `scrollback-persist`
    /// spec §5). A 50/50 blend of this theme's own selection and
    /// active-search highlight backgrounds rather than a hardcoded hue:
    /// both already have to read clearly against `default_bg` in every
    /// theme to do their own job, so mixing them yields a third accent that
    /// inherits the same light/dark-theme visibility guarantee for free —
    /// the same derivation `OverlayStyle` uses for its own accent colors.
    /// A method rather than a stored field: `Theme` is built via an
    /// exhaustive struct literal in `noa-app`, so a new required field would
    /// have to be threaded through there too.
    pub fn record_gutter(&self) -> Rgb {
        blend(self.selection_bg, self.active_search_bg, 0.5)
    }

    /// The one accent shared by every noa-owned UI surface under this theme:
    /// the chrome (sidebar / tab overview) focus rings, the overlay (palette
    /// / dialog) selection cues, and the split-pane focus indicator. A single
    /// source so the "focused / selected" hue reads identically everywhere
    /// *and* matches the terminal it frames.
    ///
    /// The theme's cursor color when that is a real accent hue, otherwise
    /// [`BRAND_ACCENT`] — so `theme = Noa` (cursor `#E8A33D`) and the unset
    /// default (cursor = foreground gray) both resolve to the brand orange.
    /// Unclamped: draw sites pass it through [`accent_on`] with the surfaces
    /// they actually paint over.
    pub fn ui_accent(&self) -> Rgb {
        if is_accent_hue(self.cursor) {
            self.cursor
        } else {
            BRAND_ACCENT
        }
    }
}

/// Whether `c` can serve as a UI accent: chromatic enough to read as a hue
/// rather than a gray, and not red — red is reserved for the needs-attention
/// ring/dot, so a red-cursor theme must not make "selected" look like
/// "attention".
fn is_accent_hue(c: Rgb) -> bool {
    let (r, g, b) = (i32::from(c.r), i32::from(c.g), i32::from(c.b));
    let max = r.max(g).max(b);
    let chroma = max - r.min(g).min(b);
    if chroma < 48 {
        return false;
    }
    // Red sector = hue within 15 degrees of 0: red is the max channel and
    // the other two differ by under a quarter of the chroma.
    !(max == r && (g - b).abs() * 4 < chroma)
}

/// `accent` nudged toward black or white until it clears
/// [`UI_ACCENT_MIN_CONTRAST`] against every one of `surfaces`; returned
/// unchanged when it already does.
pub fn accent_on(accent: Rgb, surfaces: &[Rgb]) -> Rgb {
    let mut out = accent;
    // Two passes: a fix for a later surface moves the color in the same
    // direction for same-polarity surfaces, but re-check the earlier ones.
    for _ in 0..2 {
        for &surface in surfaces {
            out = ensure_minimum_contrast(out, surface, UI_ACCENT_MIN_CONTRAST);
        }
    }
    out
}

/// `fg` moved the least distance toward black or white that clears
/// [`OVERLAY_TEXT_MIN_CONTRAST`] against every one of `grounds` at once;
/// returned unchanged when it already does. Unlike [`accent_on`], the
/// direction is chosen for all grounds together: on a mid-tone ground a
/// per-ground fix can pull one way for the face and the other way for the
/// selected band and satisfy neither. When neither direction reaches the
/// floor on every ground, the endpoint with the better worst case wins.
pub fn text_on(fg: Rgb, grounds: &[Rgb]) -> Rgb {
    const STEPS: u16 = 32;
    let worst = |color: Rgb| {
        grounds
            .iter()
            .map(|&ground| contrast_ratio(color, ground))
            .fold(f32::MAX, f32::min)
    };
    if worst(fg) >= OVERLAY_TEXT_MIN_CONTRAST {
        return fg;
    }
    let toward = |endpoint: Rgb| {
        (1..=STEPS)
            .map(|step| blend(fg, endpoint, f32::from(step) / f32::from(STEPS)))
            .find(|&color| worst(color) >= OVERLAY_TEXT_MIN_CONTRAST)
    };
    let black = Rgb::new(0, 0, 0);
    let white = Rgb::new(255, 255, 255);
    match (toward(black), toward(white)) {
        (Some(dark), Some(light)) => {
            if rgb_distance_sq(fg, dark) <= rgb_distance_sq(fg, light) {
                dark
            } else {
                light
            }
        }
        (Some(dark), None) => dark,
        (None, Some(light)) => light,
        (None, None) => {
            if worst(black) >= worst(white) {
                black
            } else {
                white
            }
        }
    }
}

/// The highlighted row's ground: `surface_bg` tinted 20% toward `accent`,
/// or, where some ink could then not clear [`OVERLAY_TEXT_MIN_CONTRAST`] on
/// both the band and the card face (a mid-tone accent on a mid-tone card),
/// the strongest lighter tint at which black or white still does. Every
/// single ground has an ink at 4.5:1, so the untinted face always ends it.
fn selected_band(surface_bg: Rgb, accent: Rgb) -> Rgb {
    const TINT_PERCENT: [u8; 11] = [20, 18, 16, 14, 12, 10, 8, 6, 4, 2, 0];
    let black = Rgb::new(0, 0, 0);
    let white = Rgb::new(255, 255, 255);
    let reachable = |band: Rgb| {
        [black, white].into_iter().any(|ink| {
            contrast_ratio(ink, band) >= OVERLAY_TEXT_MIN_CONTRAST
                && contrast_ratio(ink, surface_bg) >= OVERLAY_TEXT_MIN_CONTRAST
        })
    };
    TINT_PERCENT
        .into_iter()
        .map(|percent| blend(surface_bg, accent, f32::from(percent) / 100.0))
        .find(|&band| reachable(band))
        .unwrap_or(surface_bg)
}

/// The divider colour [`OverlayStyle::border`] gives for `theme`, without
/// deriving the rest of the style: the renderer reads it every frame.
pub(crate) fn overlay_border(theme: &Theme) -> [f32; 4] {
    rgba(blend(theme.default_fg, theme.default_bg, 0.70))
}

pub(crate) fn rgba(rgb: Rgb) -> [f32; 4] {
    [
        rgb.r as f32 / 255.0,
        rgb.g as f32 / 255.0,
        rgb.b as f32 / 255.0,
        1.0,
    ]
}

/// Component-wise linear blend of two colors: `t == 0.0` returns `a`, `t ==
/// 1.0` returns `b`, values between interpolate each 8-bit channel and round
/// to nearest. `t` is clamped to `0.0..=1.0`. The result never leaves the
/// `[min, max]` range of the two endpoints, so no channel clamp is needed.
pub fn blend(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let t = t.clamp(0.0, 1.0);
    let lerp = |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * t).round() as u8;
    Rgb::new(lerp(a.r, b.r), lerp(a.g, b.g), lerp(a.b, b.b))
}

/// WCAG contrast ratio between two sRGB colors (`1.0..=21.0`).
pub fn contrast_ratio(a: Rgb, b: Rgb) -> f32 {
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    let (lighter, darker) = if la >= lb { (la, lb) } else { (lb, la) };
    (lighter + 0.05) / (darker + 0.05)
}

/// Return a foreground color adjusted toward black or white until it reaches
/// `minimum` contrast against `bg`, preserving the original color when it
/// already passes. If a very high target is physically impossible for that
/// background, use the better endpoint.
#[inline]
pub fn ensure_minimum_contrast(fg: Rgb, bg: Rgb, minimum: f32) -> Rgb {
    let minimum = minimum.clamp(1.0, 21.0);
    if minimum <= 1.0 {
        return fg;
    }
    raise_to_minimum_contrast(fg, bg, minimum)
}

/// The search behind [`ensure_minimum_contrast`] once a floor above 1 is
/// set. Kept out of line so the default floor's early return stays a
/// compare in the renderer's per-cell loop.
#[inline(never)]
fn raise_to_minimum_contrast(fg: Rgb, bg: Rgb, minimum: f32) -> Rgb {
    if contrast_ratio(fg, bg) >= minimum {
        return fg;
    }

    let black = Rgb::new(0, 0, 0);
    let white = Rgb::new(255, 255, 255);
    let dark = contrast_candidate(fg, bg, black, minimum);
    let light = contrast_candidate(fg, bg, white, minimum);
    let dark_ratio = contrast_ratio(dark, bg);
    let light_ratio = contrast_ratio(light, bg);
    let dark_ok = dark_ratio >= minimum;
    let light_ok = light_ratio >= minimum;

    match (dark_ok, light_ok) {
        (true, true) => {
            if rgb_distance_sq(fg, dark) <= rgb_distance_sq(fg, light) {
                dark
            } else {
                light
            }
        }
        (true, false) => dark,
        (false, true) => light,
        (false, false) => {
            if dark_ratio >= light_ratio {
                dark
            } else {
                light
            }
        }
    }
}

fn contrast_candidate(fg: Rgb, bg: Rgb, endpoint: Rgb, minimum: f32) -> Rgb {
    if contrast_ratio(endpoint, bg) < minimum {
        return endpoint;
    }

    let mut lo = 0.0;
    let mut hi = 1.0;
    for _ in 0..10 {
        let mid = (lo + hi) * 0.5;
        let candidate = blend(fg, endpoint, mid);
        if contrast_ratio(candidate, bg) >= minimum {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    blend(fg, endpoint, hi)
}

fn relative_luminance(c: Rgb) -> f32 {
    // `minimum-contrast` checks every inked cell and its adjustment search
    // runs dozens of these, so the per-channel `powf` is tabled once: a channel
    // is a `u8`, and each entry is the same formula's exact `f32`.
    static LINEAR: OnceLock<[f32; 256]> = OnceLock::new();
    let lin = LINEAR.get_or_init(|| {
        std::array::from_fn(|v| {
            let v = v as f32 / 255.0;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        })
    });
    0.2126 * lin[usize::from(c.r)] + 0.7152 * lin[usize::from(c.g)] + 0.0722 * lin[usize::from(c.b)]
}

fn rgb_distance_sq(a: Rgb, b: Rgb) -> i32 {
    let dr = i32::from(a.r) - i32::from(b.r);
    let dg = i32::from(a.g) - i32::from(b.g);
    let db = i32::from(a.b) - i32::from(b.b);
    dr * dr + dg * dg + db * db
}

/// A modal-overlay surface palette derived from a [`Theme`]'s own default
/// fg/bg (plus its selection colors). The confirm dialog, command palette,
/// and search prompt all paint from this one style so they share a single
/// visual language. Because every color interpolates between the theme's own
/// foreground and background, the result tracks the theme's light/dark
/// polarity automatically — a light theme yields a light elevated surface, a
/// dark theme a dark one, with no per-theme tuning.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OverlayStyle {
    surface_bg: Rgb,
    surface_fg: Rgb,
    muted_fg: Rgb,
    border: Rgb,
    accent_bg: Rgb,
    accent_fg: Rgb,
    accent: Rgb,
    selected_bg: Rgb,
}

/// Alpha applied to overlay *surface fills* (card face, highlighted row) —
/// `1.0` normally, below it under `glassmorphism`, so the navigation surfaces
/// (command palette, search prompt, confirm dialogs) read as frosted panes
/// like the sidebar and tab overview rather than as the one opaque element
/// left on screen. Stored as `f32` bits: a process-wide display token set
/// once per palette install, read on every overlay build.
///
/// Text, borders, and accents deliberately stay opaque — the alpha is a
/// property of the *surface*, and translucent glyphs would cost legibility
/// for no glass gain.
static OVERLAY_SURFACE_ALPHA: AtomicU32 = AtomicU32::new(1.0_f32.to_bits());

/// Install the overlay surface alpha (see [`OVERLAY_SURFACE_ALPHA`]). Called
/// from the same place the chrome palette is installed, so the two never
/// disagree about whether this session is frosted.
pub fn set_overlay_surface_alpha(alpha: f32) {
    OVERLAY_SURFACE_ALPHA.store(alpha.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
}

/// The active overlay surface alpha.
pub fn overlay_surface_alpha() -> f32 {
    f32::from_bits(OVERLAY_SURFACE_ALPHA.load(Ordering::Relaxed))
}

fn rgba_surface(color: Rgb) -> [f32; 4] {
    let [r, g, b, _] = rgba(color);
    [r, g, b, overlay_surface_alpha()]
}

impl OverlayStyle {
    /// Derive the overlay palette from `theme`:
    /// - `surface_bg` = 8% of the way from the terminal bg toward its fg — an
    ///   "elevated" surface just distinct from the terminal background;
    /// - `selected_bg` = `surface_bg` tinted 20% toward the accent, less on
    ///   the few themes where that leaves no ink able to clear
    ///   [`OVERLAY_TEXT_MIN_CONTRAST`] on both grounds (see
    ///   `selected_band`);
    /// - `surface_fg` = the theme's default foreground, and `muted_fg` = 45%
    ///   from fg toward bg (hints, counters), each raised to
    ///   [`OVERLAY_TEXT_MIN_CONTRAST`] against both `surface_bg` and
    ///   `selected_bg`, the two grounds overlay text is drawn on (the search
    ///   prompt and copy-mode band sit on `selected_bg`);
    /// - `accent` = the theme's UI accent at [`UI_ACCENT_MIN_CONTRAST`] on
    ///   both grounds, as the band's underline is drawn on `selected_bg`;
    /// - `border` = 70% from fg toward bg — a low-contrast (~30% fg) outline;
    /// - `accent_bg`/`accent_fg` = the theme's selection colors (selected row).
    pub fn from_theme(theme: &Theme) -> Self {
        let fg = theme.default_fg;
        let bg = theme.default_bg;
        let surface_bg = blend(bg, fg, 0.08);
        // The vivid accent (highlighted-row bar, query-match highlight):
        // the theme's shared UI accent, legible on the card face.
        let accent = accent_on(theme.ui_accent(), &[surface_bg]);
        // The highlighted row: the elevated surface tinted toward the
        // accent so the selection reads as an accent-family highlight
        // (with the 2px bar) without the heavy full-accent fill (D).
        let selected_bg = selected_band(surface_bg, accent);
        let accent = accent_on(accent, &[surface_bg, selected_bg]);
        OverlayStyle {
            surface_bg,
            surface_fg: text_on(fg, &[surface_bg, selected_bg]),
            muted_fg: text_on(blend(fg, bg, 0.45), &[surface_bg, selected_bg]),
            border: blend(fg, bg, 0.70),
            accent_bg: theme.selection_bg,
            accent_fg: theme.selection_fg,
            accent,
            selected_bg,
        }
    }

    pub fn surface_bg(&self) -> [f32; 4] {
        rgba_surface(self.surface_bg)
    }

    pub fn surface_fg(&self) -> [f32; 4] {
        rgba(self.surface_fg)
    }

    pub fn muted_fg(&self) -> [f32; 4] {
        rgba(self.muted_fg)
    }

    pub fn border(&self) -> [f32; 4] {
        rgba(self.border)
    }

    pub fn accent_bg(&self) -> [f32; 4] {
        rgba(self.accent_bg)
    }

    pub fn accent_fg(&self) -> [f32; 4] {
        rgba(self.accent_fg)
    }

    /// The vivid accent for the palette's selected-row bar and query-match
    /// highlight (C/D).
    pub fn accent(&self) -> [f32; 4] {
        rgba(self.accent)
    }

    /// The highlighted palette row's background — a step brighter than
    /// `surface_bg` (D). Carries the same surface alpha: it is painted *over*
    /// the card face, so an opaque row inside a frosted card would read as a
    /// solid bar floating on glass.
    pub fn selected_bg(&self) -> [f32; 4] {
        rgba_surface(self.selected_bg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ansi_colors_correct() {
        let theme = Theme::new();
        assert_eq!(theme.palette[1], Rgb::new(0xcd, 0x00, 0x00)); // red
        assert_eq!(theme.palette[2], Rgb::new(0x00, 0xcd, 0x00)); // green
        assert_eq!(theme.palette[15], Rgb::new(0xff, 0xff, 0xff)); // bright white
    }

    #[test]
    fn cube_endpoints_correct() {
        let theme = Theme::new();
        // 16 = (0,0,0) corner of the cube.
        assert_eq!(theme.palette[16], Rgb::new(0, 0, 0));
        // 231 = (5,5,5) corner of the cube -> (255,255,255).
        assert_eq!(theme.palette[231], Rgb::new(0xff, 0xff, 0xff));
    }

    #[test]
    fn grayscale_ramp_correct() {
        let theme = Theme::new();
        assert_eq!(theme.palette[232], Rgb::new(8, 8, 8));
        assert_eq!(theme.palette[255], Rgb::new(238, 238, 238));
    }

    #[test]
    fn resolve_default_and_rgb() {
        let theme = Theme::new();
        assert_eq!(
            theme.resolve(Color::Default, true),
            [
                theme.default_fg.r as f32 / 255.0,
                theme.default_fg.g as f32 / 255.0,
                theme.default_fg.b as f32 / 255.0,
                1.0,
            ]
        );
        let rgb = Rgb::new(10, 20, 30);
        assert_eq!(
            theme.resolve(Color::Rgb(rgb), false),
            [10.0 / 255.0, 20.0 / 255.0, 30.0 / 255.0, 1.0]
        );
    }

    #[test]
    fn resolve_uses_terminal_color_overrides() {
        let theme = Theme::new();
        let mut colors = TerminalColors::default();
        colors.set_palette(1, Rgb::new(1, 2, 3));
        colors.set_default_fg(Rgb::new(4, 5, 6));
        colors.set_default_bg(Rgb::new(7, 8, 9));
        colors.set_cursor(Rgb::new(10, 11, 12));

        assert_eq!(
            theme.resolve_with_colors(Color::Palette(1), true, &colors),
            [1.0 / 255.0, 2.0 / 255.0, 3.0 / 255.0, 1.0]
        );
        assert_eq!(
            theme.resolve_with_colors(Color::Default, true, &colors),
            [4.0 / 255.0, 5.0 / 255.0, 6.0 / 255.0, 1.0]
        );
        assert_eq!(
            theme.default_bg_with_colors(&colors),
            [7.0 / 255.0, 8.0 / 255.0, 9.0 / 255.0, 1.0]
        );
        assert_eq!(
            theme.cursor_with_colors(&colors),
            [10.0 / 255.0, 11.0 / 255.0, 12.0 / 255.0, 1.0]
        );
    }

    #[test]
    fn selection_colors_are_theme_defined() {
        let theme = Theme::new();

        assert_eq!(theme.selection_fg(), theme.resolve(Color::Default, false));
        assert_eq!(theme.selection_bg(), theme.resolve(Color::Default, true));
    }

    #[test]
    fn search_colors_are_theme_defined() {
        let theme = Theme::new();

        assert_eq!(theme.search_bg(), rgba(theme.search_bg));
        assert_eq!(theme.active_search_bg(), rgba(theme.active_search_bg));
    }

    #[test]
    fn blend_endpoints_and_midpoint() {
        let a = Rgb::new(0, 0, 0);
        let b = Rgb::new(200, 100, 40);
        // Endpoints return the inputs exactly.
        assert_eq!(blend(a, b, 0.0), a);
        assert_eq!(blend(a, b, 1.0), b);
        // Midpoint is the rounded component-wise mean.
        assert_eq!(blend(a, b, 0.5), Rgb::new(100, 50, 20));
        // Out-of-range t clamps to the endpoints.
        assert_eq!(blend(a, b, -1.0), a);
        assert_eq!(blend(a, b, 2.0), b);
    }

    /// The straight-line WCAG luminance (a `powf` per channel), kept as the
    /// reference the production path must reproduce bit for bit.
    fn reference_relative_luminance(c: Rgb) -> f32 {
        let lin = |v: u8| {
            let v = f32::from(v) / 255.0;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b)
    }

    #[test]
    fn relative_luminance_is_bit_identical_to_the_powf_formula() {
        for v in 0..=255u8 {
            for other in [0u8, 1, 10, 11, 127, 128, 254, 255] {
                for c in [
                    Rgb::new(v, other, other),
                    Rgb::new(other, v, other),
                    Rgb::new(other, other, v),
                    Rgb::new(v, v, v),
                ] {
                    assert_eq!(
                        relative_luminance(c).to_bits(),
                        reference_relative_luminance(c).to_bits(),
                        "{c:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn ensure_minimum_contrast_matches_the_powf_formula_path() {
        fn reference_ratio(a: Rgb, b: Rgb) -> f32 {
            let (la, lb) = (
                reference_relative_luminance(a),
                reference_relative_luminance(b),
            );
            let (lighter, darker) = if la >= lb { (la, lb) } else { (lb, la) };
            (lighter + 0.05) / (darker + 0.05)
        }
        fn reference_candidate(fg: Rgb, bg: Rgb, endpoint: Rgb, minimum: f32) -> Rgb {
            if reference_ratio(endpoint, bg) < minimum {
                return endpoint;
            }
            let (mut lo, mut hi) = (0.0, 1.0);
            for _ in 0..10 {
                let mid = (lo + hi) * 0.5;
                if reference_ratio(blend(fg, endpoint, mid), bg) >= minimum {
                    hi = mid;
                } else {
                    lo = mid;
                }
            }
            blend(fg, endpoint, hi)
        }
        fn reference(fg: Rgb, bg: Rgb, minimum: f32) -> Rgb {
            let minimum = minimum.clamp(1.0, 21.0);
            if minimum <= 1.0 || reference_ratio(fg, bg) >= minimum {
                return fg;
            }
            let (black, white) = (Rgb::new(0, 0, 0), Rgb::new(255, 255, 255));
            let dark = reference_candidate(fg, bg, black, minimum);
            let light = reference_candidate(fg, bg, white, minimum);
            let (dark_ratio, light_ratio) = (reference_ratio(dark, bg), reference_ratio(light, bg));
            match (dark_ratio >= minimum, light_ratio >= minimum) {
                (true, true) => {
                    if rgb_distance_sq(fg, dark) <= rgb_distance_sq(fg, light) {
                        dark
                    } else {
                        light
                    }
                }
                (true, false) => dark,
                (false, true) => light,
                (false, false) => {
                    if dark_ratio >= light_ratio {
                        dark
                    } else {
                        light
                    }
                }
            }
        }

        let steps = [0u8, 1, 0x22, 0x55, 0x77, 0x80, 0xaa, 0xcd, 0xee, 0xfe, 0xff];
        let mut colors = Vec::new();
        for &r in &steps {
            for &g in &steps {
                for &b in &steps {
                    colors.push(Rgb::new(r, g, b));
                }
            }
        }
        let backgrounds = [
            Rgb::new(0, 0, 0),
            Rgb::new(0xff, 0xff, 0xff),
            Rgb::new(0x1b, 0x1d, 0x21),
            Rgb::new(0x77, 0x77, 0x77),
            Rgb::new(0xf7, 0xf7, 0xf7),
            Rgb::new(0x00, 0x00, 0xee),
        ];
        for &bg in &backgrounds {
            for &fg in &colors {
                for minimum in [0.5, 1.0, 1.1, 3.0, 4.5, 7.0, 15.0, 21.0, 30.0] {
                    assert_eq!(
                        ensure_minimum_contrast(fg, bg, minimum),
                        reference(fg, bg, minimum),
                        "fg={fg:?} bg={bg:?} minimum={minimum}"
                    );
                }
            }
        }
    }

    #[test]
    fn contrast_ratio_matches_wcag_endpoints() {
        assert!((contrast_ratio(Rgb::new(0, 0, 0), Rgb::new(255, 255, 255)) - 21.0).abs() < 0.01);
        assert!(
            (contrast_ratio(Rgb::new(0x77, 0x77, 0x77), Rgb::new(0x77, 0x77, 0x77)) - 1.0).abs()
                < 0.01
        );
    }

    /// The renderer skips `contrast_adjusted_fg` when the floor is inactive,
    /// so "inactive" must mean exactly "the adjustment returns `fg` for every
    /// pair": the default 1, anything clamped to 1, and not NaN.
    #[test]
    fn contrast_floor_is_inactive_exactly_when_the_adjustment_is_the_identity() {
        let low = Rgb::new(0x30, 0x30, 0x30);
        let bg = Rgb::new(0x20, 0x20, 0x20);
        for floor in [f32::NEG_INFINITY, -5.0, 0.0, 0.5, 1.0] {
            let theme = Theme {
                minimum_contrast: floor,
                ..Theme::default()
            };
            assert!(!theme.contrast_floor_active(), "{floor}");
            for fg in [low, bg, Rgb::new(0xff, 0, 0)] {
                assert_eq!(theme.contrast_adjusted_fg(fg, bg), fg, "{floor}");
            }
        }
        for floor in [1.0001, 3.0, 21.0, 50.0, f32::INFINITY, f32::NAN] {
            let theme = Theme {
                minimum_contrast: floor,
                ..Theme::default()
            };
            assert!(theme.contrast_floor_active(), "{floor}");
            // fg == bg has ratio 1, below every active floor.
            assert_ne!(theme.contrast_adjusted_fg(bg, bg), bg, "{floor}");
        }
    }

    #[test]
    fn ensure_minimum_contrast_preserves_or_adjusts_foreground() {
        let bg = Rgb::new(0, 0, 0);
        let readable = Rgb::new(0xd0, 0xd0, 0xd0);
        assert_eq!(ensure_minimum_contrast(readable, bg, 4.5), readable);

        let low = Rgb::new(0x22, 0x22, 0x22);
        let adjusted = ensure_minimum_contrast(low, bg, 4.5);
        assert_ne!(adjusted, low);
        assert!(
            contrast_ratio(adjusted, bg) >= 4.5,
            "adjusted={adjusted:?} ratio={}",
            contrast_ratio(adjusted, bg)
        );

        assert_eq!(
            ensure_minimum_contrast(low, bg, 1.0),
            low,
            "1.0 disables adjustment"
        );
    }

    #[test]
    fn overlay_style_tracks_theme_polarity() {
        // Dark theme (default): surface is lighter than bg, border sits low
        // contrast between fg and bg.
        let theme = Theme::new();
        let style = OverlayStyle::from_theme(&theme);
        assert_eq!(
            style.surface_bg,
            blend(theme.default_bg, theme.default_fg, 0.08)
        );
        assert_eq!(style.surface_fg, theme.default_fg);
        assert_eq!(
            style.muted_fg,
            text_on(
                blend(theme.default_fg, theme.default_bg, 0.45),
                &[style.surface_bg, style.selected_bg]
            )
        );
        assert_eq!(
            style.border,
            blend(theme.default_fg, theme.default_bg, 0.70)
        );
        assert_eq!(style.accent_bg, theme.selection_bg);
        assert_eq!(style.accent_fg, theme.selection_fg);

        // A light theme (swapped fg/bg) yields a surface that is DARKER than
        // its background — the construction adapts without special-casing.
        let mut light = Theme::new();
        light.default_fg = Rgb::new(0x20, 0x20, 0x20);
        light.default_bg = Rgb::new(0xf7, 0xf7, 0xf7);
        let light_style = OverlayStyle::from_theme(&light);
        assert!(light_style.surface_bg.r < light.default_bg.r);
        assert!(light_style.muted_fg.r > light.default_fg.r);
    }

    #[test]
    fn ui_accent_follows_a_chromatic_cursor_else_the_brand() {
        // Unset default: the cursor is the foreground gray, not a hue.
        assert_eq!(Theme::new().ui_accent(), BRAND_ACCENT);

        let mut theme = Theme::new();
        theme.cursor = Rgb::new(0x7a, 0x9c, 0xc6);
        assert_eq!(theme.ui_accent(), theme.cursor);

        // Red is the attention hue — never the selection accent.
        theme.cursor = Rgb::new(0xff, 0x4d, 0x4d);
        assert_eq!(theme.ui_accent(), BRAND_ACCENT);
    }

    #[test]
    fn accent_on_clears_the_floor_and_keeps_passing_colors() {
        let dark = Rgb::new(0x1b, 0x1d, 0x21);
        assert_eq!(accent_on(BRAND_ACCENT, &[dark]), BRAND_ACCENT);

        let light = [Rgb::new(0xf7, 0xf7, 0xf7), Rgb::new(0xe2, 0xe5, 0xee)];
        let adjusted = accent_on(BRAND_ACCENT, &light);
        assert_ne!(adjusted, BRAND_ACCENT);
        for surface in light {
            assert!(contrast_ratio(adjusted, surface) >= UI_ACCENT_MIN_CONTRAST);
        }
    }

    // `OVERLAY_SURFACE_ALPHA` is a process-wide static and cargo runs tests
    // in parallel, so any test that installs a value must serialize against
    // every other one that reads it.
    static OVERLAY_ALPHA_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    // Glassmorphism frosts the overlay *surfaces* only: the card face and the
    // highlighted row carry the installed alpha, while text, borders, and the
    // accent stay fully opaque (translucent glyphs would cost legibility for
    // no glass gain). RGB is never touched by the alpha.
    #[test]
    fn overlay_surface_alpha_reaches_only_the_surface_fills() {
        let _guard = OVERLAY_ALPHA_TEST_LOCK.lock().unwrap();
        let style = OverlayStyle::from_theme(&Theme::new());
        assert_eq!(style.surface_bg()[3], 1.0);

        set_overlay_surface_alpha(0.82);
        assert_eq!(overlay_surface_alpha(), 0.82);
        assert_eq!(style.surface_bg()[3], 0.82);
        assert_eq!(style.selected_bg()[3], 0.82);
        assert_eq!(style.surface_bg()[..3], rgba(style.surface_bg)[..3]);
        for opaque in [
            style.surface_fg(),
            style.muted_fg(),
            style.border(),
            style.accent(),
            style.accent_bg(),
            style.accent_fg(),
        ] {
            assert_eq!(opaque[3], 1.0);
        }

        // Restore the default for every other test in this process.
        set_overlay_surface_alpha(1.0);
        assert_eq!(style.surface_bg()[3], 1.0);
    }

    #[test]
    fn overlay_surface_alpha_clamps_to_the_unit_range() {
        let _guard = OVERLAY_ALPHA_TEST_LOCK.lock().unwrap();
        set_overlay_surface_alpha(2.5);
        assert_eq!(overlay_surface_alpha(), 1.0);
        set_overlay_surface_alpha(-1.0);
        assert_eq!(overlay_surface_alpha(), 0.0);
        set_overlay_surface_alpha(1.0);
    }
}
