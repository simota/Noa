//! Differential comparison against an external reference terminal.
//!
//! The fixture `## expect:` sections are blessed from noa's own output, so on
//! their own they only catch regressions, never a behavior noa got wrong from
//! the start. This module defines a canonical, terminal-neutral snapshot of
//! what a byte stream leaves behind — the visible cells and their rendition,
//! the cursor as reported by CPR, and every reply the stream itself provoked —
//! so the same input replayed in noa and in a reference terminal can be
//! compared line by line.
//!
//! Only facets a reference terminal can report are in the snapshot. The
//! reference implemented today is xterm (see [`crate::xterm`]), read through
//! its media-copy screen print (`CSI 0 i` with `printAttributes: 2`), which
//! lists each row's characters with full SGR (including 256-color and direct
//! color). That print cannot show the deferred-wrap latch, the exact width
//! of a cell, or erased-but-coloured trailing cells, so the comparison leaves
//! those out on both sides (see [`Snapshot::as_xterm_prints`]).
//!
//! The second reference is Ghostty's own VT core (see [`crate::ghostty`]),
//! which reports every cell of the active screen with resolved colours but
//! only DSR replies; [`Snapshot::as_ghostty_reports`] is its projection.

use noa_core::{CellAttrs, Color, GridSize};
use noa_grid::{Cell, Terminal};
use noa_vt::Stream;

/// Appended after the case input on both sides: CPR (where is the cursor)
/// then DSR 5 (operating status). The `CSI 0 n` reply to the second one marks
/// the end of every reply the input itself provoked.
pub const PROBE: &[u8] = b"\x1b[6n\x1b[5n";

/// A colour as both sides can name it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OColor {
    Default,
    Palette(u8),
    Rgb(u8, u8, u8),
}

impl OColor {
    fn from_noa(color: Color) -> Self {
        match color {
            Color::Default => OColor::Default,
            Color::Palette(n) => OColor::Palette(n),
            Color::Rgb(rgb) => OColor::Rgb(rgb.r, rgb.g, rgb.b),
        }
    }

    fn token(self) -> String {
        match self {
            OColor::Default => "default".into(),
            OColor::Palette(n) => n.to_string(),
            OColor::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
        }
    }
}

/// One cell's rendition. `flags` holds sorted attribute names; names a
/// reference cannot report (overline, curly underline, …) still appear on
/// the noa side, so a case that uses them shows up as a divergence instead
/// of silently comparing equal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OStyle {
    pub fg: OColor,
    pub bg: OColor,
    pub underline_color: Option<OColor>,
    pub flags: Vec<&'static str>,
}

impl Default for OStyle {
    fn default() -> Self {
        OStyle {
            fg: OColor::Default,
            bg: OColor::Default,
            underline_color: None,
            flags: Vec::new(),
        }
    }
}

impl OStyle {
    fn describe(&self) -> String {
        let mut parts = Vec::new();
        if self.fg != OColor::Default {
            parts.push(format!("fg={}", self.fg.token()));
        }
        if self.bg != OColor::Default {
            parts.push(format!("bg={}", self.bg.token()));
        }
        if let Some(ul) = self.underline_color {
            parts.push(format!("ul={}", ul.token()));
        }
        if !self.flags.is_empty() {
            parts.push(format!("attrs={}", self.flags.join("+")));
        }
        parts.join(" ")
    }

    fn set_flag(&mut self, name: &'static str) {
        if !self.flags.contains(&name) {
            self.flags.push(name);
            self.flags.sort_unstable();
        }
    }

    fn clear_flags(&mut self, names: &[&'static str]) {
        self.flags.retain(|flag| !names.contains(flag));
    }
}

/// One printed cell: its text (base scalar plus combining marks; a wide
/// cell appears once, its spacer not at all) and rendition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OCell {
    pub text: String,
    pub style: OStyle,
}

impl OCell {
    /// A cell the reference print omits when it is trailing: a space with no
    /// visible attribute flag. Its background is ignored because xterm drops
    /// erased (BCE) cells but noa cannot tell an erased cell from a written
    /// space.
    fn is_trimmable(&self) -> bool {
        self.text == " " && self.style.flags.is_empty()
    }
}

/// The canonical outcome of one byte stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    /// Rows of the active screen, top to bottom. [`Snapshot::from_noa`]
    /// keeps every cell; each reference's projection trims the trailing
    /// cells that reference cannot report.
    pub rows: Vec<Vec<OCell>>,
    /// The CPR reply to [`PROBE`], verbatim (`ESC [ row ; col R`). Under
    /// DECOM it is margin-relative on both sides, which is the point: it is
    /// the observable an application gets.
    pub cursor_report: Vec<u8>,
    /// Every reply the case input itself provoked, before the probe's.
    pub replies: Vec<u8>,
}

impl Snapshot {
    /// Run `input` (followed by [`PROBE`]) through noa and capture the
    /// result.
    pub fn from_noa(input: &[u8], cols: u16, rows: u16) -> Result<Snapshot, String> {
        let mut term = Terminal::new(GridSize::new(cols, rows));
        let mut stream = Stream::new();
        stream.feed(input, &mut term);
        stream.feed(PROBE, &mut term);
        let written = term.take_pending_writes();
        let (replies, cursor_report) = split_replies(&written)?;
        let screen = term.active();
        let rows = screen.grid.iter().map(|row| noa_row(&row.cells)).collect();
        Ok(Snapshot {
            rows,
            cursor_report,
            replies,
        })
    }

    /// The snapshot as xterm's attributed print would show it. That print
    /// restates the rendition whenever it changes, except for one change it
    /// never emits: from a style with attribute flags but default colours
    /// back to a fully plain cell (`X ESC[1m Y ESC[0m Z` prints `Z` bold;
    /// observed with XTerm(390)). Applying the same encoding to noa's cells
    /// keeps the comparison symmetric: such a cell compares as "inherits
    /// the previous style" on both sides, so the print's blind spot can
    /// neither invent a divergence nor hide one in any other facet.
    ///
    /// Trailing spaces without attribute flags are dropped first: xterm's
    /// print omits erased (BCE) cells, and noa cannot tell an erased cell
    /// from a written space.
    pub fn as_xterm_prints(&self) -> Snapshot {
        let rows = self
            .rows
            .iter()
            .map(|row| {
                let mut row: Vec<OCell> = row
                    .iter()
                    .filter(|cell| cell.text != SPACER)
                    .cloned()
                    .collect();
                trim_row(&mut row);
                let mut last = OStyle::default();
                row.iter()
                    .map(|cell| {
                        let plain = cell.style == OStyle::default();
                        let flags_only = last.fg == OColor::Default
                            && last.bg == OColor::Default
                            && last.underline_color.is_none();
                        if !(plain && flags_only) {
                            last = cell.style.clone();
                        }
                        OCell {
                            text: cell.text.clone(),
                            style: last.clone(),
                        }
                    })
                    .collect()
            })
            .collect();
        Snapshot {
            rows,
            cursor_report: self.cursor_report.clone(),
            replies: self.replies.clone(),
        }
    }

    /// The snapshot as Ghostty's VT core (through the `ghostty-web` wasm
    /// API, see [`crate::ghostty`]) can report it. That API resolves every
    /// colour to RGB, keeps only eight style flags, and answers only DSR 5
    /// and 6, so the projection, applied to both sides, keeps exactly that:
    ///
    /// - an RGB colour equal to a 256-colour table entry (16–255) names that
    ///   entry, because the core reports the entry as its RGB value;
    /// - every underline style is `underline`; overline and the underline
    ///   colour are dropped;
    /// - only CPR and `CSI 0 n` replies are kept;
    /// - trailing blank cells are trimmed only when their style is fully
    ///   default: the core reports erased cells with their background, so
    ///   background colour erase *is* compared.
    pub fn as_ghostty_reports(&self) -> Snapshot {
        let rows = self
            .rows
            .iter()
            .map(|row| {
                let mut row: Vec<OCell> = row
                    .iter()
                    .map(|cell| OCell {
                        text: cell.text.clone(),
                        style: ghostty_style(&cell.style),
                    })
                    .collect();
                while row
                    .last()
                    .is_some_and(|cell| cell.text == " " && cell.style == OStyle::default())
                {
                    row.pop();
                }
                row
            })
            .collect();
        Snapshot {
            rows,
            cursor_report: self.cursor_report.clone(),
            replies: status_replies(&self.replies),
        }
    }

    /// Render the snapshot as stable, diffable lines: one line per row
    /// (`<row>: ` then `"text" {style}` runs), then the cursor report and
    /// the replies.
    pub fn render(&self) -> String {
        let mut lines = Vec::new();
        for (y, row) in self.rows.iter().enumerate() {
            let mut line = format!("{y}:");
            let mut i = 0;
            while i < row.len() {
                let style = &row[i].style;
                let mut text = String::new();
                while i < row.len() && row[i].style == *style {
                    text.push_str(&row[i].text);
                    i += 1;
                }
                line.push_str(&format!(" \"{}\"", escape(text.as_bytes())));
                let desc = style.describe();
                if !desc.is_empty() {
                    line.push_str(&format!("{{{desc}}}"));
                }
            }
            lines.push(line);
        }
        lines.push(format!("# cursor-report: {}", escape(&self.cursor_report)));
        lines.push(format!("# replies: {}", escape(&self.replies)));
        lines.join("\n")
    }
}

/// Text of the cell behind a wide character. The snapshot keeps it so the
/// Ghostty comparison sees each character's width (a one-column and a
/// two-column `漢` would otherwise render the same); it takes its lead's
/// style, so only the width is compared. xterm's print shows no widths, so
/// [`Snapshot::as_xterm_prints`] drops it.
pub const SPACER: &str = "\0";

fn noa_row(cells: &[Cell]) -> Vec<OCell> {
    let mut row: Vec<OCell> = Vec::with_capacity(cells.len());
    for cell in cells {
        let spacer = cell.attrs.contains(CellAttrs::WIDE_SPACER);
        let style = match row.last() {
            Some(lead) if spacer => lead.style.clone(),
            _ => noa_style(cell),
        };
        let text = if spacer { SPACER.into() } else { cell.text() };
        row.push(OCell { text, style });
    }
    row
}

fn ghostty_style(style: &OStyle) -> OStyle {
    let mut flags: Vec<&'static str> = style
        .flags
        .iter()
        .filter_map(|&flag| match flag {
            "overline" => None,
            "double-underline" | "curly-underline" | "dotted-underline" | "dashed-underline" => {
                Some("underline")
            }
            other => Some(other),
        })
        .collect();
    flags.sort_unstable();
    flags.dedup();
    OStyle {
        fg: indexed_if_table(style.fg),
        bg: indexed_if_table(style.bg),
        underline_color: None,
        flags,
    }
}

/// `Rgb` equal to an entry of the fixed part (16–255) of the 256-colour
/// table becomes that entry. The first such index wins; the table has no
/// duplicate RGB values in that range.
fn indexed_if_table(color: OColor) -> OColor {
    match color {
        OColor::Rgb(r, g, b) => (16..=255u8)
            .find(|&n| xterm_256(n) == (r, g, b))
            .map_or(color, OColor::Palette),
        other => other,
    }
}

/// The xterm 256-colour table for indices 16–255: a 6×6×6 cube with
/// levels 0, 95, 135, 175, 215, 255, then 24 greys 8, 18, … 238. Ghostty
/// uses the same default table.
pub fn xterm_256(n: u8) -> (u8, u8, u8) {
    const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
    match n {
        16..=231 => {
            let i = n - 16;
            (
                LEVELS[(i / 36) as usize],
                LEVELS[(i / 6 % 6) as usize],
                LEVELS[(i % 6) as usize],
            )
        }
        232..=255 => {
            let v = 8 + 10 * (n - 232);
            (v, v, v)
        }
        _ => panic!("xterm_256 covers 16-255, got {n}"),
    }
}

/// Keep only the replies the Ghostty wasm API produces: CPR
/// (`CSI row ; col R`) and operating status (`CSI 0 n`).
fn status_replies(replies: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut rest = replies;
    while !rest.is_empty() {
        let len = reply_len(rest);
        let (reply, tail) = rest.split_at(len);
        if is_cpr(reply) || reply == b"\x1b[0n" {
            out.extend_from_slice(reply);
        }
        rest = tail;
    }
    out
}

/// Length of the reply at the start of `bytes`: a CSI sequence through its
/// final byte, a string sequence (DCS/OSC/APC) through ST or BEL, or one
/// byte when it starts with anything else.
fn reply_len(bytes: &[u8]) -> usize {
    match bytes {
        [0x1b, b'[', rest @ ..] => rest
            .iter()
            .position(|b| (0x40..=0x7e).contains(b))
            .map_or(bytes.len(), |at| at + 3),
        [0x1b, b'P' | b']' | b'_' | b'^', rest @ ..] => {
            let mut i = 0;
            while i < rest.len() {
                if rest[i] == 0x07 {
                    return i + 3;
                }
                if rest[i] == 0x1b && rest.get(i + 1) == Some(&b'\\') {
                    return i + 4;
                }
                i += 1;
            }
            bytes.len()
        }
        [0x1b, _, ..] => 2,
        _ => 1,
    }
}

fn trim_row(row: &mut Vec<OCell>) {
    while row.last().is_some_and(OCell::is_trimmable) {
        row.pop();
    }
}

const NOA_FLAGS: &[(CellAttrs, &str)] = &[
    (CellAttrs::BOLD, "bold"),
    (CellAttrs::FAINT, "faint"),
    (CellAttrs::ITALIC, "italic"),
    (CellAttrs::UNDERLINE, "underline"),
    (CellAttrs::BLINK, "blink"),
    (CellAttrs::INVERSE, "inverse"),
    (CellAttrs::INVISIBLE, "invisible"),
    (CellAttrs::STRIKETHROUGH, "strike"),
    (CellAttrs::OVERLINE, "overline"),
    (CellAttrs::DOUBLE_UNDERLINE, "double-underline"),
    (CellAttrs::CURLY_UNDERLINE, "curly-underline"),
    (CellAttrs::DOTTED_UNDERLINE, "dotted-underline"),
    (CellAttrs::DASHED_UNDERLINE, "dashed-underline"),
];

fn noa_style(cell: &Cell) -> OStyle {
    let mut style = OStyle {
        fg: OColor::from_noa(cell.fg),
        bg: OColor::from_noa(cell.bg),
        underline_color: cell.underline_color.map(OColor::from_noa),
        flags: Vec::new(),
    };
    for (attr, name) in NOA_FLAGS {
        if cell.attrs.contains(*attr) {
            style.set_flag(name);
        }
    }
    style
}

/// Split everything a terminal wrote back into (replies to the case input,
/// the probe's CPR). The stream must end with the probe's replies: a CPR
/// and then `CSI 0 n`.
pub fn split_replies(written: &[u8]) -> Result<(Vec<u8>, Vec<u8>), String> {
    let body = written
        .strip_suffix(b"\x1b[0n")
        .ok_or_else(|| format!("no DSR 5 reply at the end of `{}`", escape(written)))?;
    let cpr_start = body
        .iter()
        .rposition(|&b| b == 0x1b)
        .filter(|&at| is_cpr(&body[at..]))
        .ok_or_else(|| format!("no CPR before the DSR 5 reply in `{}`", escape(written)))?;
    Ok((body[..cpr_start].to_vec(), body[cpr_start..].to_vec()))
}

fn is_cpr(bytes: &[u8]) -> bool {
    let Some(inner) = bytes
        .strip_prefix(b"\x1b[")
        .and_then(|rest| rest.strip_suffix(b"R"))
    else {
        return false;
    };
    let mut parts = inner.split(|&b| b == b';');
    let row = parts.next();
    let col = parts.next();
    parts.next().is_none()
        && [row, col]
            .iter()
            .all(|part| part.is_some_and(|p| !p.is_empty() && p.iter().all(u8::is_ascii_digit)))
}

/// Parse xterm's attributed screen print (`printAttributes: 2`): one line
/// per row (each ends `\r\n`), an optional `ESC # 5` line-size prefix, and
/// SGR sequences that always restate the full rendition from `0`.
pub fn parse_xterm_print(print: &[u8]) -> Result<Vec<Vec<OCell>>, String> {
    let text = String::from_utf8_lossy(print);
    let mut rows = Vec::new();
    for raw in text.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        rows.push(parse_print_line(line)?);
    }
    // The print ends with a line terminator, so the split leaves one empty
    // element after the last row.
    if rows.last().is_some_and(Vec::is_empty) && text.ends_with('\n') {
        rows.pop();
    }
    Ok(rows)
}

fn parse_print_line(line: &str) -> Result<Vec<OCell>, String> {
    let mut cells: Vec<OCell> = Vec::new();
    let mut style = OStyle::default();
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.next() {
                // DECSWL/DECDWL/DECDHL line-size marker.
                Some('#') => {
                    chars.next();
                }
                Some('[') => {
                    let mut params = String::new();
                    loop {
                        match chars.next() {
                            Some('m') => break,
                            Some(p) if p.is_ascii_digit() || p == ';' || p == ':' => {
                                params.push(p);
                            }
                            other => {
                                return Err(format!(
                                    "unexpected {other:?} in print SGR `{params}` of `{}`",
                                    escape(line.as_bytes())
                                ));
                            }
                        }
                    }
                    apply_sgr(&mut style, &params)?;
                }
                other => {
                    return Err(format!(
                        "unexpected escape {other:?} in print line `{}`",
                        escape(line.as_bytes())
                    ));
                }
            }
            continue;
        }
        if is_combining_mark(c)
            && let Some(last) = cells.last_mut()
        {
            last.text.push(c);
            continue;
        }
        cells.push(OCell {
            text: c.to_string(),
            style: style.clone(),
        });
    }
    trim_row(&mut cells);
    Ok(cells)
}

/// The scalars noa attaches to the previous cell instead of advancing.
/// xterm prints them right after their base (with `precompose: false`).
fn is_combining_mark(c: char) -> bool {
    matches!(c as u32,
        0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF
        | 0xFE20..=0xFE2F | 0x200D | 0xFE00..=0xFE0F)
}

/// Apply one print SGR (`params` without `ESC [` and `m`). xterm's print
/// separates sub-parameters of 38/48 with `:` (`38:5:n`, `38:2::r:g:b`).
fn apply_sgr(style: &mut OStyle, params: &str) -> Result<(), String> {
    let groups: Vec<&str> = if params.is_empty() {
        vec!["0"]
    } else {
        params.split(';').collect()
    };
    for group in groups {
        let subs: Vec<&str> = group.split(':').collect();
        let code: u16 = subs[0]
            .parse()
            .map_err(|_| format!("bad SGR group `{group}` in `{params}`"))?;
        match code {
            0 => *style = OStyle::default(),
            1 => style.set_flag("bold"),
            2 => style.set_flag("faint"),
            3 => style.set_flag("italic"),
            4 => style.set_flag("underline"),
            5 => style.set_flag("blink"),
            7 => style.set_flag("inverse"),
            8 => style.set_flag("invisible"),
            9 => style.set_flag("strike"),
            21 => style.set_flag("double-underline"),
            22 => style.clear_flags(&["bold", "faint"]),
            23 => style.clear_flags(&["italic"]),
            24 => style.clear_flags(&["underline", "double-underline"]),
            25 => style.clear_flags(&["blink"]),
            27 => style.clear_flags(&["inverse"]),
            28 => style.clear_flags(&["invisible"]),
            29 => style.clear_flags(&["strike"]),
            30..=37 => style.fg = OColor::Palette((code - 30) as u8),
            39 => style.fg = OColor::Default,
            40..=47 => style.bg = OColor::Palette((code - 40) as u8),
            49 => style.bg = OColor::Default,
            90..=97 => style.fg = OColor::Palette((code - 90 + 8) as u8),
            100..=107 => style.bg = OColor::Palette((code - 100 + 8) as u8),
            38 | 48 => {
                let color = extended_color(&subs)
                    .ok_or_else(|| format!("bad extended colour `{group}` in `{params}`"))?;
                if code == 38 {
                    style.fg = color;
                } else {
                    style.bg = color;
                }
            }
            other => return Err(format!("unhandled print SGR {other} in `{params}`")),
        }
    }
    Ok(())
}

fn extended_color(subs: &[&str]) -> Option<OColor> {
    let num = |s: &str| s.parse::<u8>().ok();
    match subs.get(1).copied()? {
        "5" => Some(OColor::Palette(num(subs.get(2)?)?)),
        // `38:2:<colourspace>:r:g:b`; xterm leaves the colourspace empty.
        "2" => {
            let rgb = if subs.len() >= 6 {
                &subs[3..6]
            } else {
                subs.get(2..5)?
            };
            Some(OColor::Rgb(num(rgb[0])?, num(rgb[1])?, num(rgb[2])?))
        }
        _ => None,
    }
}

/// Printable rendering of reply bytes and cell text: `\e` for ESC, `\xNN`
/// for other controls, `\\` and `\"` escaped.
pub fn escape(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut out = String::new();
    for c in text.chars() {
        match c {
            '\x1b' => out.push_str("\\e"),
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            c if (c as u32) < 0x20 || c == '\x7f' => out.push_str(&format!("\\x{:02x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// Line-paired comparison of two rendered snapshots; `None` when equal.
pub fn compare(noa: &Snapshot, reference: &Snapshot) -> Option<String> {
    let ours = noa.render();
    let theirs = reference.render();
    if ours == theirs {
        return None;
    }
    let ours: Vec<&str> = ours.lines().collect();
    let theirs: Vec<&str> = theirs.lines().collect();
    let mut out = vec!["--- reference".to_string(), "+++ noa".to_string()];
    for i in 0..ours.len().max(theirs.len()) {
        let (r, n) = (theirs.get(i), ours.get(i));
        if r == n {
            out.push(format!("  {}", r.expect("index bounded by max")));
            continue;
        }
        if let Some(line) = r {
            out.push(format!("- {line}"));
        }
        if let Some(line) = n {
            out.push(format!("+ {line}"));
        }
    }
    Some(out.join("\n"))
}
