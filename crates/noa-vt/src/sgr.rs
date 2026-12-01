//! SGR (Select Graphic Rendition) parameter decoding, including 256-color and
//! 24-bit truecolor in both semicolon (`38;2;r;g;b`) and colon
//! (`38:2::r:g:b`) forms.

use crate::csi::{Csi, MAX_PARAMS};
use noa_core::{Color, Rgb};

/// A decoded SGR attribute change.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SgrAttr {
    Reset,
    Bold,
    Faint,
    Italic,
    Underline,
    DoubleUnderline,
    CurlyUnderline,
    DottedUnderline,
    DashedUnderline,
    Blink,
    Inverse,
    Invisible,
    Strike,
    Overline,
    ResetBold,
    ResetItalic,
    ResetUnderline,
    ResetBlink,
    ResetInverse,
    ResetInvisible,
    ResetStrike,
    ResetOverline,
    Fg(Color),
    Bg(Color),
    UnderlineColor(Color),
    DefaultFg,
    DefaultBg,
    DefaultUnderlineColor,
}

/// Decode an SGR (`CSI … m`) sequence into a list of attribute changes.
/// An empty parameter list means `SGR 0` (reset).
pub fn parse_sgr(csi: &Csi) -> Vec<SgrAttr> {
    let mut out = Vec::new();
    parse_sgr_into(csi, &mut out);
    out
}

/// Same decoding as [`parse_sgr`], but fills a caller-owned buffer instead of
/// allocating one. `out` is cleared first; reusing the same `Vec` across
/// calls (as [`crate::Stream`] does) keeps the hot SGR path allocation-free
/// after warm-up.
pub fn parse_sgr_into(csi: &Csi, out: &mut Vec<SgrAttr>) {
    out.clear();
    let p = csi.params();
    // Fast path: a lone semicolon-form truecolor pen (`38;2;r;g;b` /
    // `48;2;r;g;b`) — the per-cell shape SGR-dense floods emit. Colon forms
    // need the general decoder because their subparameter group can end early.
    if let [code @ (38 | 48), 2, r, g, b] = *p
        && !csi.separator_is_colon(0)
        && !csi.separator_is_colon(1)
        && !csi.separator_is_colon(2)
        && !csi.separator_is_colon(3)
    {
        let color = Color::Rgb(Rgb::new(r as u8, g as u8, b as u8));
        out.push(if code == 38 {
            SgrAttr::Fg(color)
        } else {
            SgrAttr::Bg(color)
        });
        return;
    }
    if p.is_empty() {
        out.push(SgrAttr::Reset);
        return;
    }
    let mut i = 0;
    while i < p.len() {
        i = next_attr(csi, i, out);
    }
}

/// Decode the attribute that starts at parameter `i`, push it (unless it is
/// unknown or malformed) and return the index of the next attribute.
///
/// The grouping rules follow Ghostty v1.3.1's SGR parser, the parity target:
///
/// - Only 4, 38, 48 and 58 take colon sub-parameters. Any other code followed
///   by a colon is unknown, and its whole colon group is skipped (`1:2` sets
///   nothing; it is not bold + faint).
/// - `4:n` selects an underline style; an unknown style is a single
///   underline, and a colon after the style (`4:3:1`) makes the group
///   unknown.
/// - Direct colour needs at least five parameters. The semicolon form takes
///   exactly `38;2;r;g;b`. The colon form takes `38:2:r:g:b` or
///   `38:2:cs:r:g:b` (three or four colons after the `2`); any other colon
///   count makes the group unknown and skips it.
/// - Indexed colour (`38;5;n`, `38:5:n`, also mixed separators) needs three
///   parameters; with fewer, only the `38` is consumed.
fn next_attr(csi: &Csi, i: usize, out: &mut Vec<SgrAttr>) -> usize {
    let p = csi.params();
    let slice = &p[i..];
    let colon = csi.separator_is_colon(i);
    let mut next = i + 1;
    if colon && !matches!(slice[0], 4 | 38 | 48 | 58) {
        return skip_colon_group(csi, next);
    }
    let attr = match slice[0] {
        0 => SgrAttr::Reset,
        1 => SgrAttr::Bold,
        2 => SgrAttr::Faint,
        3 => SgrAttr::Italic,
        4 if colon => {
            if csi.separator_is_colon(next) {
                return skip_colon_group(csi, next);
            }
            next += 1;
            match slice.get(1).copied().unwrap_or(0) {
                0 => SgrAttr::ResetUnderline,
                2 => SgrAttr::DoubleUnderline,
                3 => SgrAttr::CurlyUnderline,
                4 => SgrAttr::DottedUnderline,
                5 => SgrAttr::DashedUnderline,
                _ => SgrAttr::Underline,
            }
        }
        4 => SgrAttr::Underline,
        5 | 6 => SgrAttr::Blink,
        7 => SgrAttr::Inverse,
        8 => SgrAttr::Invisible,
        9 => SgrAttr::Strike,
        21 => SgrAttr::DoubleUnderline,
        22 => SgrAttr::ResetBold,
        23 => SgrAttr::ResetItalic,
        24 => SgrAttr::ResetUnderline,
        25 => SgrAttr::ResetBlink,
        27 => SgrAttr::ResetInverse,
        28 => SgrAttr::ResetInvisible,
        29 => SgrAttr::ResetStrike,
        30..=37 => SgrAttr::Fg(Color::Palette((slice[0] - 30) as u8)),
        39 => SgrAttr::DefaultFg,
        40..=47 => SgrAttr::Bg(Color::Palette((slice[0] - 40) as u8)),
        49 => SgrAttr::DefaultBg,
        53 => SgrAttr::Overline,
        55 => SgrAttr::ResetOverline,
        59 => SgrAttr::DefaultUnderlineColor,
        90..=97 => SgrAttr::Fg(Color::Palette((slice[0] - 90 + 8) as u8)),
        100..=107 => SgrAttr::Bg(Color::Palette((slice[0] - 100 + 8) as u8)),
        code @ (38 | 48 | 58) => {
            let (color, after) = match slice.get(1).copied() {
                Some(2) => direct_color(csi, i, colon),
                Some(5) if slice.len() >= 3 => (Some(Color::Palette(slice[2] as u8)), i + 3),
                _ => (None, next),
            };
            if let Some(color) = color {
                out.push(match code {
                    38 => SgrAttr::Fg(color),
                    48 => SgrAttr::Bg(color),
                    _ => SgrAttr::UnderlineColor(color),
                });
            }
            return after;
        }
        _ => return next,
    };
    out.push(attr);
    next
}

/// `38;2;r;g;b` and its colon forms, for the code at `i`. Returns the colour
/// (if well formed) and the index of the next attribute. A malformed group
/// yields no colour; one too short to hold a colour consumes only the code.
fn direct_color(csi: &Csi, i: usize, colon: bool) -> (Option<Color>, usize) {
    let p = csi.params();
    let slice = &p[i..];
    if slice.len() < 5 {
        return (None, i + 1);
    }
    let rgb = |at: usize| {
        Color::Rgb(Rgb::new(
            slice[at] as u8,
            slice[at + 1] as u8,
            slice[at + 2] as u8,
        ))
    };
    if !colon {
        return (Some(rgb(2)), i + 5);
    }
    match count_colons(csi, i + 1) {
        3 => (Some(rgb(2)), i + 5),
        4 => (Some(rgb(3)), i + 6),
        _ => (None, skip_colon_group(csi, i + 1)),
    }
}

/// How many colon separators follow one another from parameter `from` on.
fn count_colons(csi: &Csi, from: usize) -> usize {
    let len = csi.params().len();
    let mut count = 0;
    while from + count + 1 < len && csi.separator_is_colon(from + count) {
        count += 1;
    }
    count
}

/// Skip the rest of a colon group whose current parameter is `from`: past
/// every parameter joined to it by a colon, and the parameter itself.
fn skip_colon_group(csi: &Csi, from: usize) -> usize {
    from + count_colons(csi, from) + 1
}

/// Lex the *plain SGR* sequence at the head of `bytes` — `ESC [ params m`
/// with params consisting only of digits/`;`/`:` (no private marker, no
/// intermediates) and a parameter count within the DFA's cap — returning its
/// total byte length. This is exactly the style unit
/// [`crate::Handler::print_sgr_ascii_lines`] admits; anything else (including
/// sequences the per-byte DFA would still accept, like `CSI > … m`) returns
/// `None` so the caller falls back to the regular dispatch paths.
///
/// Acceptance must stay aligned with `Stream`'s whole-CSI lexer: a byte
/// string this function accepts must produce, through
/// [`parse_plain_sgr_unit`], the same attribute list the DFA path dispatches
/// for it.
#[inline]
pub fn scan_plain_sgr(bytes: &[u8]) -> Option<usize> {
    if bytes.len() < 3 || bytes[0] != 0x1b || bytes[1] != b'[' {
        return None;
    }
    let mut i = 2;
    // Parameter count mirrors the DFA: one param per separator plus the
    // trailing one; the DFA's param-overflow quirk (fold into the last
    // param) is deferred to the per-byte path, like `try_scan_csi`.
    let mut nparams = 1usize;
    loop {
        match *bytes.get(i)? {
            0x30..=0x39 => {}
            0x3a | 0x3b => {
                nparams += 1;
                if nparams > MAX_PARAMS {
                    return None;
                }
            }
            b'm' => return Some(i + 1),
            _ => return None,
        }
        i += 1;
    }
}

/// Decode one [`scan_plain_sgr`]-shaped unit (`ESC [ params m`) into
/// attribute changes, clearing `out` first (same contract as
/// [`parse_sgr_into`]). The parameter accumulation matches the per-byte
/// DFA's exactly (saturating values, a trailing separator opening no
/// parameter, empty list
/// for `ESC [ m`), so the resulting attrs are bit-identical to what the
/// regular dispatch path hands [`crate::Handler::set_attributes`].
pub fn parse_plain_sgr_unit(unit: &[u8], out: &mut Vec<SgrAttr>) {
    debug_assert_eq!(
        scan_plain_sgr(unit),
        Some(unit.len()),
        "not a plain SGR unit"
    );
    let mut params = crate::csi::Params::default();
    let mut sep_colon = crate::csi::Separators::default();
    let mut cur: u16 = 0;
    // Digits since the last separator: a trailing separator opens no
    // parameter (same rule as the DFA's dispatch).
    let mut digits = false;
    for &b in &unit[2..unit.len() - 1] {
        match b {
            0x30..=0x39 => {
                cur = cur.saturating_mul(10).saturating_add(u16::from(b - 0x30));
                digits = true;
            }
            _ => {
                // `scan_plain_sgr` admits only `:`/`;` here.
                params.push(cur);
                sep_colon.push(b == 0x3a);
                cur = 0;
                digits = false;
            }
        }
    }
    if digits {
        params.push(cur);
    }
    let csi = Csi::from_parts(
        params,
        sep_colon,
        crate::csi::Intermediates::default(),
        0,
        b'm',
    );
    parse_sgr_into(&csi, out);
}
