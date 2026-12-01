use std::path::{Path, PathBuf};

use noa_core::{PaddingBalance, Rgb};

use crate::{
    AlphaBlendingMode, BackgroundImageFit, BackgroundImagePosition, ClipboardAccess, CursorShape,
    FontFeature, FontVariation, GlassLevel, MAX_SIDEBAR_FONT_SIZE, MAX_SIDEBAR_PREVIEW_LINES,
    MAX_SIDEBAR_WIDTH, MIN_BACKGROUND_IMAGE_INTERVAL_SECS, MIN_SIDEBAR_FONT_SIZE,
    MIN_SIDEBAR_WIDTH, MacosOptionAsAlt, MacosTitlebarProxyIcon, MacosTitlebarStyle,
    PaletteOverride, QuickTerminalPosition, QuickTerminalScreen, QuickTerminalSize,
    QuickTerminalSizeDim, ResizeOverlay, ScratchTerminalSize, ScrollbackPersist,
    SyntheticStyleMode, ThemeAppearancePair, ThemeSetting, WindowSaveState, XtChecksumExtension,
};

use super::diagnostics::*;
use super::{Diagnostic, Directive};

pub(super) fn parse_u16(
    path: &Path,
    directive: &Directive,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<u16> {
    let value = directive.value.as_deref()?;
    let Ok(parsed) = value.parse::<i64>() else {
        diagnostics.push(invalid_value_diagnostic(path, &directive.key, value));
        return None;
    };
    let Ok(parsed) = u16::try_from(parsed) else {
        diagnostics.push(invalid_value_diagnostic(path, &directive.key, value));
        return None;
    };
    Some(parsed)
}

/// Parse and validate an IP address directive (`server-bind`), returning the
/// original string (not a re-serialized form) on success so hand-edited
/// config values round-trip verbatim.
pub(super) fn parse_ip_addr_string(
    path: &Path,
    directive: &Directive,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<String> {
    let value = directive.value.as_deref()?;
    if value.parse::<std::net::IpAddr>().is_err() {
        diagnostics.push(invalid_value_diagnostic(path, &directive.key, value));
        return None;
    }
    Some(value.to_string())
}

/// Parse a non-negative integer byte count (`scrollback-limit`). `0` is valid
/// and disables scrollback; a negative or non-numeric value diagnoses.
pub(super) fn parse_usize(
    path: &Path,
    directive: &Directive,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<usize> {
    let value = directive.value.as_deref()?;
    match value.parse::<usize>() {
        Ok(parsed) => Some(parsed),
        Err(_) => {
            diagnostics.push(invalid_value_diagnostic(path, &directive.key, value));
            None
        }
    }
}

pub(super) fn parse_font_size(
    path: &Path,
    directive: &Directive,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<f32> {
    let value = directive.value.as_deref()?;
    let Ok(parsed) = value.parse::<f32>() else {
        diagnostics.push(invalid_value_diagnostic(path, &directive.key, value));
        return None;
    };
    if !parsed.is_finite() || parsed <= 0.0 {
        diagnostics.push(invalid_value_diagnostic(path, &directive.key, value));
        return None;
    }
    Some(parsed)
}

/// Parses one `theme` directive into a [`ThemeSetting`]. `None` covers both
/// "key absent" and "malformed pair" (a diagnostic is pushed for the latter).
pub(super) fn parse_theme(
    path: &Path,
    directive: &Directive,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<ThemeSetting> {
    let value = directive.value.as_deref()?;
    if value.starts_with("light:") || value.starts_with("dark:") {
        return match parse_theme_pair(value) {
            Some(pair) => Some(ThemeSetting::Pair(pair)),
            None => {
                diagnostics.push(theme_pair_diagnostic(path));
                None
            }
        };
    }
    Some(ThemeSetting::Single(value.to_string()))
}

/// Parse `light:NAME,dark:NAME` (either order, both required, comma-
/// separated) into a [`ThemeAppearancePair`].
fn parse_theme_pair(value: &str) -> Option<ThemeAppearancePair> {
    let mut light = None;
    let mut dark = None;
    for part in value.split(',') {
        let part = part.trim();
        // Space after the colon is not part of the name: `light: A`.
        if let Some(name) = part.strip_prefix("light:").map(str::trim) {
            if name.is_empty() {
                return None;
            }
            light = Some(name.to_string());
        } else if let Some(name) = part.strip_prefix("dark:").map(str::trim) {
            if name.is_empty() {
                return None;
            }
            dark = Some(name.to_string());
        } else {
            return None;
        }
    }
    Some(ThemeAppearancePair {
        light: light?,
        dark: dark?,
    })
}

/// Ghostty parity: an empty value (`font-family = `) resets the list so a
/// later directive can start over from the default. The settings panel's
/// "reset" writes exactly this line (B06, 2026-09 audit).
pub(super) fn parse_family(directive: &Directive, target: &mut Vec<String>) {
    match directive.value.as_deref() {
        Some(value) if !value.is_empty() => target.push(value.to_string()),
        _ => target.clear(),
    }
}

pub(super) fn parse_font_feature(
    path: &Path,
    directive: &Directive,
    diagnostics: &mut Vec<Diagnostic>,
    target: &mut Vec<FontFeature>,
) {
    // An empty value resets the list (R-3).
    let Some(value) = directive.value.as_deref() else {
        target.clear();
        return;
    };
    // Ghostty takes a comma-separated list in HarfBuzz feature syntax:
    // `tag`, `+tag`, `-tag`, `tag=0`/`tag=1` (any other number enables it),
    // and `tag on`/`tag off`. A malformed entry rejects the whole value.
    let mut parsed = Vec::new();
    for entry in value.split(',').map(str::trim) {
        let Some(feature) = parse_one_font_feature(entry) else {
            diagnostics.push(invalid_font_feature_diagnostic(path, value));
            return;
        };
        parsed.push(feature);
    }
    target.extend(parsed);
}

fn parse_one_font_feature(entry: &str) -> Option<FontFeature> {
    let (sign, rest) = match entry.as_bytes().first()? {
        b'-' => (Some(false), &entry[1..]),
        b'+' => (Some(true), &entry[1..]),
        _ => (None, entry),
    };
    let (tag_str, setting) = match rest.find(['=', ' ']) {
        Some(at) => (
            &rest[..at],
            Some(rest[at..].trim_start_matches([' ', '=']).trim()),
        ),
        None => (rest, None),
    };
    let tag = ascii_tag4(tag_str)?;
    let enabled = match (sign, setting) {
        (Some(enabled), None) => enabled,
        (None, None) => true,
        (None, Some("on")) => true,
        (None, Some("off")) => false,
        (None, Some(number)) => number.parse::<u32>().ok()? != 0,
        (Some(_), Some(_)) => return None,
    };
    Some(FontFeature { tag, enabled })
}

pub(super) fn parse_font_variation(
    path: &Path,
    directive: &Directive,
    diagnostics: &mut Vec<Diagnostic>,
    target: &mut Vec<FontVariation>,
) {
    // An empty value resets the list (R-3).
    let Some(value) = directive.value.as_deref() else {
        target.clear();
        return;
    };
    let Some((axis, value_str)) = value
        .split_once('=')
        .map(|(axis, value)| (axis.trim(), value.trim()))
    else {
        diagnostics.push(invalid_font_variation_diagnostic(
            path,
            &directive.key,
            value,
        ));
        return;
    };
    let (Some(tag), Ok(parsed)) = (ascii_tag4(axis), value_str.parse::<f32>()) else {
        diagnostics.push(invalid_font_variation_diagnostic(
            path,
            &directive.key,
            value,
        ));
        return;
    };
    if !parsed.is_finite() {
        diagnostics.push(invalid_font_variation_diagnostic(
            path,
            &directive.key,
            value,
        ));
        return;
    }
    target.push(FontVariation { tag, value: parsed });
}

/// Parse a 4-ASCII-char OpenType tag (feature tag or variation axis).
fn ascii_tag4(tag_str: &str) -> Option<[u8; 4]> {
    let bytes = tag_str.as_bytes();
    if bytes.len() != 4 || !tag_str.is_ascii() {
        return None;
    }
    Some([bytes[0], bytes[1], bytes[2], bytes[3]])
}

pub(super) fn parse_synthetic_style(
    path: &Path,
    directive: &Directive,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<SyntheticStyleMode> {
    let value = directive.value.as_deref()?;
    match value {
        "true" => Some(SyntheticStyleMode::Both),
        "false" => Some(SyntheticStyleMode::Neither),
        "no-bold" => Some(SyntheticStyleMode::NoBold),
        "no-italic" => Some(SyntheticStyleMode::NoItalic),
        other => {
            diagnostics.push(invalid_value_diagnostic(path, &directive.key, other));
            None
        }
    }
}

pub(super) fn parse_alpha_blending(
    path: &Path,
    directive: &Directive,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<AlphaBlendingMode> {
    let value = directive.value.as_deref()?;
    match value {
        "native" => Some(AlphaBlendingMode::Native),
        "linear" => Some(AlphaBlendingMode::Linear),
        "linear-corrected" => Some(AlphaBlendingMode::LinearCorrected),
        other => {
            diagnostics.push(invalid_value_diagnostic(path, &directive.key, other));
            None
        }
    }
}

pub(super) fn parse_window_padding_balance(
    path: &Path,
    directive: &Directive,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<PaddingBalance> {
    let value = directive.value.as_deref()?;
    match value {
        "false" => Some(PaddingBalance::Off),
        "true" => Some(PaddingBalance::Capped),
        "equal" => Some(PaddingBalance::Equal),
        other => {
            diagnostics.push(invalid_value_diagnostic(path, &directive.key, other));
            None
        }
    }
}

pub(super) fn parse_font_thicken(
    path: &Path,
    directive: &Directive,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<bool> {
    let value = directive.value.as_deref()?;
    let parsed = match value {
        "true" => true,
        "false" => false,
        other => {
            diagnostics.push(invalid_value_diagnostic(path, &directive.key, other));
            return None;
        }
    };
    Some(parsed)
}

pub(super) fn parse_font_thicken_strength(
    path: &Path,
    directive: &Directive,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<u8> {
    let value = directive.value.as_deref()?;
    let Ok(parsed) = value.parse::<u8>() else {
        diagnostics.push(invalid_value_diagnostic(path, &directive.key, value));
        return None;
    };
    Some(parsed)
}

pub(super) fn parse_clipboard_access(
    path: &Path,
    directive: &Directive,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<ClipboardAccess> {
    let value = directive.value.as_deref()?;
    match value {
        "deny" | "false" => Some(ClipboardAccess::Deny),
        "ask" => Some(ClipboardAccess::Ask),
        "allow" | "true" => Some(ClipboardAccess::Allow),
        other => {
            diagnostics.push(invalid_value_diagnostic(path, &directive.key, other));
            None
        }
    }
}

pub(super) fn parse_bool_directive(
    path: &Path,
    directive: &Directive,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<bool> {
    let value = directive.value.as_deref()?;
    match value {
        "true" => Some(true),
        "false" => Some(false),
        other => {
            diagnostics.push(invalid_value_diagnostic(path, &directive.key, other));
            None
        }
    }
}

/// `glassmorphism`: a 6-step level, not a plain bool, but still has to accept
/// every spelling `glassmorphism = true`/`false` configs already use
/// (backward compatibility is a hard requirement — an existing `= true`
/// config must keep resolving to level `1`, byte-identical to before this
/// key grew levels). Case-insensitive, matching the rest of this file's
/// sentinel-normalizing keys (`quick-terminal-hotkey`, `sidebar-hotkey`).
pub(super) fn parse_glassmorphism(
    path: &Path,
    directive: &Directive,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<GlassLevel> {
    let value = directive.value.as_deref()?;
    match value.trim().to_ascii_lowercase().as_str() {
        "off" | "false" | "no" | "0" => Some(GlassLevel::Off),
        "on" | "true" | "yes" | "1" => Some(GlassLevel::One),
        "2" => Some(GlassLevel::Two),
        "3" => Some(GlassLevel::Three),
        "4" => Some(GlassLevel::Four),
        "5" => Some(GlassLevel::Five),
        _ => {
            diagnostics.push(invalid_value_diagnostic(path, &directive.key, value));
            None
        }
    }
}

pub(super) fn parse_non_negative_f32(
    path: &Path,
    directive: &Directive,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<f32> {
    let value = directive.value.as_deref()?;
    let Ok(parsed) = value.parse::<f32>() else {
        diagnostics.push(invalid_value_diagnostic(path, &directive.key, value));
        return None;
    };
    if !parsed.is_finite() || parsed < 0.0 {
        diagnostics.push(invalid_value_diagnostic(path, &directive.key, value));
        return None;
    }
    Some(parsed)
}

/// Parse `sidebar-width`: the session sidebar's width in points, bounded to
/// [`MIN_SIDEBAR_WIDTH`, `MAX_SIDEBAR_WIDTH`] so the sidebar never shrinks
/// past usable content or crowds out the terminal viewport.
pub(super) fn parse_sidebar_width(
    path: &Path,
    directive: &Directive,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<f32> {
    let value = directive.value.as_deref()?;
    let Ok(parsed) = value.parse::<f32>() else {
        diagnostics.push(invalid_value_diagnostic(path, &directive.key, value));
        return None;
    };
    if !parsed.is_finite() || !(MIN_SIDEBAR_WIDTH..=MAX_SIDEBAR_WIDTH).contains(&parsed) {
        diagnostics.push(invalid_value_diagnostic(path, &directive.key, value));
        return None;
    }
    Some(parsed)
}

/// Parse `sidebar-font-size`: the session sidebar's own font size in points,
/// bounded to [`MIN_SIDEBAR_FONT_SIZE`, `MAX_SIDEBAR_FONT_SIZE`] — independent
/// of the terminal grid's `font-size`.
pub(super) fn parse_sidebar_font_size(
    path: &Path,
    directive: &Directive,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<f32> {
    let value = directive.value.as_deref()?;
    let Ok(parsed) = value.parse::<f32>() else {
        diagnostics.push(invalid_value_diagnostic(path, &directive.key, value));
        return None;
    };
    if !parsed.is_finite() || !(MIN_SIDEBAR_FONT_SIZE..=MAX_SIDEBAR_FONT_SIZE).contains(&parsed) {
        diagnostics.push(invalid_value_diagnostic(path, &directive.key, value));
        return None;
    }
    Some(parsed)
}

/// Clamp an `f32` to `0.0..=1.0`. Ghostty clamps out-of-range values without
/// complaint, so only an unparseable value produces a diagnostic.
pub(super) fn parse_opacity(
    path: &Path,
    directive: &Directive,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<f32> {
    let value = directive.value.as_deref()?;
    let Ok(parsed) = value.parse::<f32>() else {
        diagnostics.push(invalid_value_diagnostic(path, &directive.key, value));
        return None;
    };
    if !parsed.is_finite() {
        diagnostics.push(invalid_value_diagnostic(path, &directive.key, value));
        return None;
    }
    Some(parsed.clamp(0.0, 1.0))
}

/// Parse `minimum-contrast`: a WCAG contrast ratio from 1.0 through 21.0.
/// Unlike opacity/quick-terminal-size, Ghostty documents this as a bounded
/// ratio rather than a clamped percentage, so invalid values diagnose and fall
/// back to the default.
pub(super) fn parse_minimum_contrast(
    path: &Path,
    directive: &Directive,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<f32> {
    let value = directive.value.as_deref()?;
    let Ok(parsed) = value.parse::<f32>() else {
        diagnostics.push(invalid_value_diagnostic(path, &directive.key, value));
        return None;
    };
    if !parsed.is_finite() || !(1.0..=21.0).contains(&parsed) {
        diagnostics.push(invalid_value_diagnostic(path, &directive.key, value));
        return None;
    }
    Some(parsed)
}

/// Maximum `background-blur-radius`. Beyond this the CGS blur stops looking
/// different and just costs compositor time.
const MAX_BLUR_RADIUS: u16 = 64;
/// Ghostty maps the boolean `true` form of `background-blur-radius` to 20.
const DEFAULT_BLUR_RADIUS: u16 = 20;

/// Parse `background-blur-radius`: a non-negative integer, or the boolean
/// shorthand Ghostty also accepts (`true` = 20, `false` = 0). Out-of-range
/// integers clamp to `0..=MAX_BLUR_RADIUS`; only an unparseable value produces
/// a diagnostic.
pub(super) fn parse_blur_radius(
    path: &Path,
    directive: &Directive,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<u16> {
    let value = directive.value.as_deref()?;
    match value {
        "true" => Some(DEFAULT_BLUR_RADIUS),
        "false" => Some(0),
        _ => match value.parse::<u32>() {
            Ok(parsed) => Some(parsed.min(u32::from(MAX_BLUR_RADIUS)) as u16),
            Err(_) => {
                diagnostics.push(invalid_value_diagnostic(path, &directive.key, value));
                None
            }
        },
    }
}

/// Parse `background-image`: a filesystem path to a PNG, stored verbatim. Path
/// resolution (leading `~` expansion) and decode happen downstream in `noa-app`
/// — this module stays IO-free (no `dirs`/`fs`/`env`). Missing/undecodable
/// files surface a diagnostic there and disable the image, so an empty value is
/// the only thing that resets the key here.
pub(super) fn parse_background_image(directive: &Directive) -> Option<PathBuf> {
    let value = directive.value.as_deref()?;
    Some(PathBuf::from(value))
}

pub(super) fn parse_background_image_position(
    path: &Path,
    directive: &Directive,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<BackgroundImagePosition> {
    let value = directive.value.as_deref()?;
    match value {
        "top-left" => Some(BackgroundImagePosition::TopLeft),
        "top-center" => Some(BackgroundImagePosition::TopCenter),
        "top-right" => Some(BackgroundImagePosition::TopRight),
        "center-left" => Some(BackgroundImagePosition::CenterLeft),
        "center" => Some(BackgroundImagePosition::Center),
        "center-right" => Some(BackgroundImagePosition::CenterRight),
        "bottom-left" => Some(BackgroundImagePosition::BottomLeft),
        "bottom-center" => Some(BackgroundImagePosition::BottomCenter),
        "bottom-right" => Some(BackgroundImagePosition::BottomRight),
        other => {
            diagnostics.push(invalid_value_diagnostic(path, &directive.key, other));
            None
        }
    }
}

pub(super) fn parse_background_image_fit(
    path: &Path,
    directive: &Directive,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<BackgroundImageFit> {
    let value = directive.value.as_deref()?;
    match value {
        "none" => Some(BackgroundImageFit::None),
        "contain" => Some(BackgroundImageFit::Contain),
        "cover" => Some(BackgroundImageFit::Cover),
        "stretch" => Some(BackgroundImageFit::Stretch),
        other => {
            diagnostics.push(invalid_value_diagnostic(path, &directive.key, other));
            None
        }
    }
}

/// Parse `background-image-interval`: positive integer seconds for Noa's
/// directory-backed background-image slideshow. Values below the minimum clamp
/// upward; zero, negative, and non-integers diagnose and fall back to default.
pub(super) fn parse_background_image_interval(
    path: &Path,
    directive: &Directive,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<u64> {
    let Some(value) = directive.value.as_deref() else {
        diagnostics.push(invalid_value_diagnostic(path, &directive.key, ""));
        return None;
    };
    let Ok(parsed) = value.parse::<i64>() else {
        diagnostics.push(invalid_value_diagnostic(path, &directive.key, value));
        return None;
    };
    if parsed <= 0 {
        diagnostics.push(invalid_value_diagnostic(path, &directive.key, value));
        return None;
    }
    Some((parsed as u64).max(MIN_BACKGROUND_IMAGE_INTERVAL_SECS))
}

/// Parse `cursor-stop-blinking-after`: non-negative integer seconds of
/// focused-surface inactivity before a blinking cursor settles solid. `0` is
/// a real value ("never stop", Ghostty-parity behavior); negative and
/// non-integer values diagnose and fall back to the default.
pub(super) fn parse_cursor_stop_blinking_after(
    path: &Path,
    directive: &Directive,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<u64> {
    let Some(value) = directive.value.as_deref() else {
        diagnostics.push(invalid_value_diagnostic(path, &directive.key, ""));
        return None;
    };
    match value.parse::<u64>() {
        Ok(parsed) => Some(parsed),
        Err(_) => {
            diagnostics.push(invalid_value_diagnostic(path, &directive.key, value));
            None
        }
    }
}

pub(super) fn parse_ember_idle_after(
    path: &Path,
    directive: &Directive,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<u64> {
    let value = directive.value.as_deref().unwrap_or("");
    match value.parse::<u64>() {
        Ok(seconds) if seconds <= 86_400 => Some(seconds),
        _ => {
            diagnostics.push(invalid_value_diagnostic(path, &directive.key, value));
            None
        }
    }
}

/// Parse one `quick-terminal-size` side: a percentage (`40%`) or a pixel
/// count in AppKit points (`400px`). `None` for anything else, including a
/// non-positive magnitude.
fn parse_quick_terminal_size_dim(text: &str) -> Option<QuickTerminalSizeDim> {
    if let Some(percent) = text.strip_suffix('%') {
        let pct = percent.trim().parse::<f32>().ok()?;
        return (pct.is_finite() && pct > 0.0).then_some(QuickTerminalSizeDim::Percent(pct));
    }
    if let Some(pixels) = text.strip_suffix("px") {
        let px = pixels.trim().parse::<u32>().ok()?;
        return (px > 0).then_some(QuickTerminalSizeDim::Pixels(px));
    }
    None
}

/// Parse `quick-terminal-size`: Ghostty's `<primary>[,<secondary>]` format,
/// each side a percentage (`40%`) or a pixel count (`400px`, AppKit points —
/// `noa-app` scales these to physical px at use). For noa back-compat, a bare
/// fraction in `(0.0, 1.0]` — the pre-Ghostty-parity noa format, e.g. `0.4`
/// — is accepted as `primary = Percent(value * 100)` with no secondary side.
/// Unparseable values, non-positive magnitudes, and out-of-range bare
/// fractions all diagnose.
pub(super) fn parse_quick_terminal_size(
    path: &Path,
    directive: &Directive,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<QuickTerminalSize> {
    let value = directive.value.as_deref()?;

    // Ghostty's format always carries a `%`/`px` unit or a `,` side
    // separator, so a bare number never collides with it.
    if !value.contains(['%', ',']) && !value.contains("px") {
        return match value.parse::<f32>() {
            Ok(fraction) if fraction.is_finite() && fraction > 0.0 && fraction <= 1.0 => {
                Some(QuickTerminalSize {
                    primary: Some(QuickTerminalSizeDim::Percent(fraction * 100.0)),
                    secondary: None,
                })
            }
            _ => {
                diagnostics.push(invalid_value_diagnostic(path, &directive.key, value));
                None
            }
        };
    }

    let mut sides = value.splitn(2, ',').map(str::trim);
    let Some(primary) = sides.next().and_then(parse_quick_terminal_size_dim) else {
        diagnostics.push(invalid_value_diagnostic(path, &directive.key, value));
        return None;
    };
    let secondary = match sides.next() {
        Some(text) => {
            let Some(dim) = parse_quick_terminal_size_dim(text) else {
                diagnostics.push(invalid_value_diagnostic(path, &directive.key, value));
                return None;
            };
            Some(dim)
        }
        None => None,
    };
    Some(QuickTerminalSize {
        primary: Some(primary),
        secondary,
    })
}

/// Parse `scratch-terminal-size`: `<cols>x<rows>` in terminal cells (e.g.
/// `100x25`). Both sides must be positive integers; anything else diagnoses.
pub(super) fn parse_scratch_terminal_size(
    path: &Path,
    directive: &Directive,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<ScratchTerminalSize> {
    let value = directive.value.as_deref()?;
    let Some((cols, rows)) = value.split_once(['x', 'X']) else {
        diagnostics.push(invalid_value_diagnostic(path, &directive.key, value));
        return None;
    };
    let parsed = cols
        .trim()
        .parse::<u16>()
        .ok()
        .zip(rows.trim().parse::<u16>().ok())
        .filter(|(cols, rows)| *cols > 0 && *rows > 0);
    match parsed {
        Some((cols, rows)) => Some(ScratchTerminalSize { cols, rows }),
        None => {
            diagnostics.push(invalid_value_diagnostic(path, &directive.key, value));
            None
        }
    }
}

/// Parse `sidebar-preview-lines`: the number of trailing output rows shown on
/// each sidebar card. `0` disables preview rows; larger values are bounded so a
/// config typo cannot create enormous cards.
pub(super) fn parse_sidebar_preview_lines(
    path: &Path,
    directive: &Directive,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<usize> {
    let value = directive.value.as_deref()?;
    let Ok(parsed) = value.parse::<usize>() else {
        diagnostics.push(invalid_value_diagnostic(path, &directive.key, value));
        return None;
    };
    if parsed > MAX_SIDEBAR_PREVIEW_LINES {
        diagnostics.push(invalid_value_diagnostic(path, &directive.key, value));
        return None;
    }
    Some(parsed)
}

/// Parse a colour: `#RRGGBB`, `RRGGBB`, `#RGB` or `RGB` hex (a short form
/// doubles each digit, `#fff` is `ffffff`), or an X11 colour name, as
/// Ghostty's config colours take them.
pub(super) fn parse_color(
    path: &Path,
    directive: &Directive,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<Rgb> {
    let value = directive.value.as_deref()?;
    match color_from_str(value) {
        Some(rgb) => Some(rgb),
        None => {
            diagnostics.push(invalid_value_diagnostic(path, &directive.key, value));
            None
        }
    }
}

/// Parse one `palette = N=#rrggbb` directive (index `0..=255`, hex color)
/// and push it onto `target`. Repeatable; a later same-index entry shadows
/// an earlier one when the palette is applied (last wins, in file order).
pub(super) fn parse_palette_entry(
    path: &Path,
    directive: &Directive,
    diagnostics: &mut Vec<Diagnostic>,
    target: &mut Vec<PaletteOverride>,
) {
    // An empty value resets the list (R-3).
    let Some(value) = directive.value.as_deref() else {
        target.clear();
        return;
    };
    let Some((index_str, color_str)) = value.split_once('=') else {
        diagnostics.push(invalid_value_diagnostic(path, &directive.key, value));
        return;
    };
    let (Ok(index), Some(color)) = (
        index_str.trim().parse::<u8>(),
        color_from_str(color_str.trim()),
    ) else {
        diagnostics.push(invalid_value_diagnostic(path, &directive.key, value));
        return;
    };
    target.push(PaletteOverride { index, color });
}

fn color_from_str(value: &str) -> Option<Rgb> {
    rgb_from_hex(value).or_else(|| noa_core::x11_color(value))
}

fn rgb_from_hex(value: &str) -> Option<Rgb> {
    let hex = value.strip_prefix('#').unwrap_or(value);
    if hex.len() == 3 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        let digit = |i: usize| u8::from_str_radix(&hex[i..=i], 16).ok().map(|d| d * 0x11);
        return Some(Rgb::new(digit(0)?, digit(1)?, digit(2)?));
    }
    if hex.len() != 6 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some(Rgb::new(r, g, b))
}

pub(super) fn parse_cursor_style(
    path: &Path,
    directive: &Directive,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<CursorShape> {
    let value = directive.value.as_deref()?;
    match value {
        "block" => Some(CursorShape::Block),
        "bar" => Some(CursorShape::Bar),
        "underline" => Some(CursorShape::Underline),
        "block_hollow" => Some(CursorShape::BlockHollow),
        other => {
            diagnostics.push(invalid_value_diagnostic(path, &directive.key, other));
            None
        }
    }
}

pub(super) fn parse_window_save_state(
    path: &Path,
    directive: &Directive,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<WindowSaveState> {
    let value = directive.value.as_deref()?;
    match value {
        "default" => Some(WindowSaveState::Default),
        "never" => Some(WindowSaveState::Never),
        "always" => Some(WindowSaveState::Always),
        other => {
            diagnostics.push(invalid_value_diagnostic(path, &directive.key, other));
            None
        }
    }
}

pub(super) fn parse_scrollback_persist(
    path: &Path,
    directive: &Directive,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<ScrollbackPersist> {
    let value = directive.value.as_deref()?;
    match value {
        "never" => Some(ScrollbackPersist::Never),
        "tail" => Some(ScrollbackPersist::Tail),
        other => {
            diagnostics.push(invalid_value_diagnostic(path, &directive.key, other));
            None
        }
    }
}

/// Parse a non-negative day count (`scrollback-persist-max-age-days`). `0` is
/// valid and disables expiry. Matches the crate's plain-integer convention for
/// time-valued keys (`cursor-stop-blinking-after`, `background-image-interval`)
/// — there is no unit-suffix syntax anywhere in noa's config.
/// A byte count, or `unlimited` (`Some(None)`), as Ghostty's `Limit` values.
pub(super) fn parse_byte_limit(
    path: &Path,
    directive: &Directive,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<Option<usize>> {
    let value = directive.value.as_deref()?;
    if value == "unlimited" {
        return Some(None);
    }
    match value.parse::<usize>() {
        Ok(parsed) => Some(Some(parsed)),
        Err(_) => {
            diagnostics.push(invalid_value_diagnostic(path, &directive.key, value));
            None
        }
    }
}

pub(super) fn parse_u64(
    path: &Path,
    directive: &Directive,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<u64> {
    let value = directive.value.as_deref()?;
    match value.parse::<u64>() {
        Ok(parsed) => Some(parsed),
        Err(_) => {
            diagnostics.push(invalid_value_diagnostic(path, &directive.key, value));
            None
        }
    }
}

pub(super) fn parse_u32(
    path: &Path,
    directive: &Directive,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<u32> {
    let value = directive.value.as_deref()?;
    match value.parse::<u32>() {
        Ok(parsed) => Some(parsed),
        Err(_) => {
            diagnostics.push(invalid_value_diagnostic(path, &directive.key, value));
            None
        }
    }
}

pub(super) fn parse_resize_overlay(
    path: &Path,
    directive: &Directive,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<ResizeOverlay> {
    let value = directive.value.as_deref()?;
    match value {
        "after-first" => Some(ResizeOverlay::AfterFirst),
        "always" => Some(ResizeOverlay::Always),
        "never" => Some(ResizeOverlay::Never),
        other => {
            diagnostics.push(invalid_value_diagnostic(path, &directive.key, other));
            None
        }
    }
}

pub(super) fn parse_xt_checksum_extension(
    path: &Path,
    directive: &Directive,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<XtChecksumExtension> {
    let value = directive.value.as_deref()?;
    let parsed = XtChecksumExtension::parse(value);
    if parsed.is_none() {
        diagnostics.push(invalid_value_diagnostic(path, &directive.key, value));
    }
    parsed
}

pub(super) fn parse_macos_option_as_alt(
    path: &Path,
    directive: &Directive,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<MacosOptionAsAlt> {
    let value = directive.value.as_deref()?;
    match value {
        "false" | "none" => Some(MacosOptionAsAlt::None),
        "true" | "both" => Some(MacosOptionAsAlt::Both),
        "left" | "only-left" => Some(MacosOptionAsAlt::Left),
        "right" | "only-right" => Some(MacosOptionAsAlt::Right),
        other => {
            diagnostics.push(invalid_value_diagnostic(path, &directive.key, other));
            None
        }
    }
}

pub(super) fn parse_macos_titlebar_style(
    path: &Path,
    directive: &Directive,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<MacosTitlebarStyle> {
    let value = directive.value.as_deref()?;
    match value {
        "native" | "tabs" => Some(MacosTitlebarStyle::Native),
        "transparent" => Some(MacosTitlebarStyle::Transparent),
        other => {
            diagnostics.push(invalid_value_diagnostic(path, &directive.key, other));
            None
        }
    }
}

pub(super) fn parse_macos_titlebar_proxy_icon(
    path: &Path,
    directive: &Directive,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<MacosTitlebarProxyIcon> {
    let value = directive.value.as_deref()?;
    match value {
        "visible" | "true" => Some(MacosTitlebarProxyIcon::Visible),
        "hidden" | "false" => Some(MacosTitlebarProxyIcon::Hidden),
        other => {
            diagnostics.push(invalid_value_diagnostic(path, &directive.key, other));
            None
        }
    }
}

pub(super) fn parse_quick_terminal_screen(
    path: &Path,
    directive: &Directive,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<QuickTerminalScreen> {
    let value = directive.value.as_deref()?;
    match value {
        "main" => Some(QuickTerminalScreen::Main),
        "mouse" => Some(QuickTerminalScreen::Mouse),
        "macos-menu-bar" => Some(QuickTerminalScreen::MacosMenuBar),
        other => {
            diagnostics.push(invalid_value_diagnostic(path, &directive.key, other));
            None
        }
    }
}

pub(super) fn parse_quick_terminal_position(
    path: &Path,
    directive: &Directive,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<QuickTerminalPosition> {
    let value = directive.value.as_deref()?;
    match value {
        "top" => Some(QuickTerminalPosition::Top),
        "bottom" => Some(QuickTerminalPosition::Bottom),
        "left" => Some(QuickTerminalPosition::Left),
        "right" => Some(QuickTerminalPosition::Right),
        "center" => Some(QuickTerminalPosition::Center),
        other => {
            diagnostics.push(invalid_value_diagnostic(path, &directive.key, other));
            None
        }
    }
}
