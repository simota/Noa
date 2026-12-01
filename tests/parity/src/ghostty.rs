//! Ghostty's own VT core as a reference terminal for [`crate::oracle`].
//!
//! xterm is only a stand-in for Ghostty. This backend runs Ghostty's VT core
//! itself: the `@wterm/ghostty` npm package compiles the released Ghostty
//! v1.3.1 terminal source (`Terminal`, `Screen`, the stream parser) to
//! WebAssembly behind a small export layer. `ghostty/driver.mjs` loads that
//! wasm under Node and answers one case per request line;
//! `scripts/parity-oracle.sh --reference ghostty` fetches the pinned package,
//! checks its integrity and points this module at it. Nothing of Ghostty is
//! vendored, copied or linked into noa.
//!
//! What the API can report decides what is compared (see
//! [`Snapshot::as_ghostty_reports`]): every cell of the active screen with
//! its codepoints, width, resolved foreground/background RGB, eight style
//! flags, underline style and underline colour, plus the replies the core
//! writes back. Overline is not reported. The deferred-wrap latch is not
//! reported either; the cursor comes from the same CPR probe the xterm
//! backend uses.

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use crate::oracle::{OCell, OColor, OStyle, PROBE, SPACER, Snapshot, split_replies};

/// Default colours and the 16 base palette entries the driver configures.
/// Keep in lockstep with `ghostty/driver.mjs`. They are chosen to be
/// outside the 256-colour table, so a cube or grey colour never decodes as a
/// base palette entry or a default.
const FG_DEFAULT: (u8, u8, u8) = (0x0c, 0x0d, 0x0e);
const BG_DEFAULT: (u8, u8, u8) = (0x0e, 0x0d, 0x0c);
const PALETTE_BASE: (u8, u8) = (0x0a, 0x0b); // entry n is 0a0b(n+1)

/// The cell style bits as the export layer packs them. The underline bit is
/// left out: the underline style field says which underline a cell has.
const FLAGS: &[(u8, &str)] = &[
    (1, "bold"),
    (2, "faint"),
    (4, "italic"),
    (16, "blink"),
    (32, "inverse"),
    (64, "invisible"),
    (128, "strike"),
];

/// Ghostty's underline styles, by their enum value.
const UNDERLINES: &[&str] = &[
    "",
    "underline",
    "double-underline",
    "curly-underline",
    "dotted-underline",
    "dashed-underline",
];

/// A running driver process (one Node instance with the wasm loaded).
pub struct Ghostty {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Ghostty {
    /// Start `node <driver> <wasm>`.
    pub fn start(driver: &Path, wasm: &Path) -> Result<Ghostty, String> {
        let mut child = Command::new("node")
            .arg(driver)
            .arg(wasm)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| format!("spawn node {}: {e}", driver.display()))?;
        let stdin = child.stdin.take().ok_or("driver stdin unavailable")?;
        let stdout = BufReader::new(child.stdout.take().ok_or("driver stdout unavailable")?);
        Ok(Ghostty {
            child,
            stdin,
            stdout,
        })
    }

    /// Run one case (followed by [`PROBE`]) in a fresh Ghostty terminal.
    pub fn run_case(&mut self, input: &[u8], cols: u16, rows: u16) -> Result<Snapshot, String> {
        let mut bytes = input.to_vec();
        bytes.extend_from_slice(PROBE);
        let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        writeln!(self.stdin, "{cols} {rows} {hex}")
            .and_then(|()| self.stdin.flush())
            .map_err(|e| format!("write to driver: {e}"))?;
        let mut lines = Vec::new();
        loop {
            let mut line = String::new();
            let n = self
                .stdout
                .read_line(&mut line)
                .map_err(|e| format!("read from driver: {e}"))?;
            if n == 0 {
                return Err("driver exited mid-case".into());
            }
            let line = line.trim_end_matches('\n').to_string();
            if let Some(err) = line.strip_prefix("X ") {
                return Err(format!("driver: {err}"));
            }
            if line == "E" {
                break;
            }
            lines.push(line);
        }
        parse_case(&lines, cols, rows)
    }
}

impl Drop for Ghostty {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Decode one case's `R …` row lines and `P …` reply line.
pub fn parse_case(lines: &[String], cols: u16, rows: u16) -> Result<Snapshot, String> {
    let mut screen = Vec::new();
    let mut written: Option<Vec<u8>> = None;
    let mut cursor = None;
    let mut wraps = None;
    for line in lines {
        if let Some(cells) = line.strip_prefix("R ") {
            screen.push(parse_row(cells, cols)?);
        } else if let Some(pos) = line.strip_prefix("C ") {
            let mut parts = pos.split(' ').map(str::parse::<u16>);
            match (parts.next(), parts.next(), parts.next()) {
                (Some(Ok(row)), Some(Ok(col)), None) => cursor = Some((row, col)),
                _ => return Err(format!("bad cursor line `{line}`")),
            }
        } else if let Some(flags) = line.strip_prefix("W ") {
            // Bit 0 of each digit: the row wrapped into the next one.
            let parsed: Option<Vec<bool>> = flags
                .chars()
                .map(|c| c.to_digit(10).map(|d| d & 1 == 1))
                .collect();
            wraps = Some(parsed.ok_or_else(|| format!("bad wrap line `{line}`"))?);
        } else if let Some(hex) = line.strip_prefix("P") {
            written = Some(unhex(hex.trim())?);
        } else {
            return Err(format!("unexpected driver line `{line}`"));
        }
    }
    if screen.len() != rows as usize {
        return Err(format!(
            "driver sent {} rows, expected {rows}",
            screen.len()
        ));
    }
    let written = written.ok_or("driver sent no reply line")?;
    let (replies, cursor_report) = split_replies(&written)?;
    Ok(Snapshot {
        rows: screen,
        cursor_report,
        replies,
        cursor: Some(cursor.ok_or("driver sent no cursor line")?),
        wraps: Some(wraps.ok_or("driver sent no wrap line")?),
    })
}

fn parse_row(cells: &str, cols: u16) -> Result<Vec<OCell>, String> {
    let fields: Vec<&str> = cells.split(' ').collect();
    if fields.len() != cols as usize {
        return Err(format!(
            "driver row has {} cells, expected {cols}",
            fields.len()
        ));
    }
    let mut row = Vec::new();
    let mut after_wide = false;
    for field in fields {
        let parts: Vec<&str> = field.split('/').collect();
        let [cps, fg, bg, flags, width, underline, underline_color] = parts[..] else {
            return Err(format!("bad driver cell `{field}`"));
        };
        let width: u8 = width
            .parse()
            .map_err(|_| format!("bad width in `{field}`"))?;
        // Width 0 is either the spacer behind a wide character, kept as a
        // `SPACER` cell in its lead's style exactly as noa's snapshot keeps
        // its own (so a width disagreement shows), or the spacer head a wide
        // character leaves in the last column when it wraps, which (like
        // noa's WIDE_PAD cell) is a blank in the pen's colours.
        let spacer_tail = width == 0 && after_wide;
        after_wide = width == 2;
        if spacer_tail {
            let style = row
                .last()
                .map_or_else(OStyle::default, |lead: &OCell| lead.style.clone());
            row.push(OCell {
                text: SPACER.into(),
                style,
            });
            continue;
        }
        let mut text = String::new();
        for cp in cps.split('+') {
            let cp =
                u32::from_str_radix(cp, 16).map_err(|_| format!("bad codepoint in `{field}`"))?;
            // 0 is a never-written cell; it reads as a blank like noa's.
            let c = if cp == 0 {
                ' '
            } else {
                char::from_u32(cp).ok_or_else(|| format!("invalid scalar in `{field}`"))?
            };
            text.push(c);
        }
        let bits: u8 = flags
            .parse()
            .map_err(|_| format!("bad flags in `{field}`"))?;
        let mut names: Vec<&'static str> = FLAGS
            .iter()
            .filter(|(bit, _)| bits & bit != 0)
            .map(|(_, name)| *name)
            .collect();
        let underline: usize = underline
            .parse()
            .map_err(|_| format!("bad underline style in `{field}`"))?;
        match UNDERLINES.get(underline) {
            Some(&"") => {}
            Some(name) => names.push(name),
            None => return Err(format!("unknown underline style in `{field}`")),
        }
        names.sort_unstable();
        let underline_color = match underline_color {
            "-" => None,
            hex => Some(decode_color(hex, FG_DEFAULT)?),
        };
        row.push(OCell {
            text,
            style: OStyle {
                fg: decode_color(fg, FG_DEFAULT)?,
                bg: decode_color(bg, BG_DEFAULT)?,
                underline_color,
                flags: names,
            },
        });
    }
    Ok(row)
}

/// Map a resolved `rrggbb` back to what the stream asked for: the default
/// sentinel, a base palette sentinel, a 256-colour table entry, or RGB.
fn decode_color(hex: &str, default: (u8, u8, u8)) -> Result<OColor, String> {
    if hex == "-" {
        return Ok(OColor::Default);
    }
    let bytes = unhex(hex)?;
    let [r, g, b] = bytes[..] else {
        return Err(format!("bad colour `{hex}`"));
    };
    if (r, g, b) == default {
        return Ok(OColor::Default);
    }
    if (r, g) == PALETTE_BASE && (1..=16).contains(&b) {
        return Ok(OColor::Palette(b - 1));
    }
    if let Some(n) = (16..=255u8).find(|&n| crate::oracle::xterm_256(n) == (r, g, b)) {
        return Ok(OColor::Palette(n));
    }
    Ok(OColor::Rgb(r, g, b))
}

fn unhex(hex: &str) -> Result<Vec<u8>, String> {
    if !hex.len().is_multiple_of(2) {
        return Err(format!("odd-length hex `{hex}`"));
    }
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).map_err(|_| format!("bad hex `{hex}`")))
        .collect()
}
