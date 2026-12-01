//! The fixture file format: `## cols:`/`## rows:`/`## mode:` headers plus
//! `## input:`, `## expect:`, and `## why:` sections. See `README.md`.

use crate::dump::DumpMode;

/// Why a fixture is allowed to differ from the reference terminal: the
/// first word of its `## divergence:` section.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DivergenceKind {
    /// `reference:` the reference terminal (xterm) itself differs from
    /// Ghostty here, and noa follows Ghostty.
    Reference,
    /// `gap:` noa lacks a behavior Ghostty has: known parity work.
    Gap,
    /// `unverified:` xterm differs and Ghostty's behavior has not been
    /// confirmed, so it is not known which side is right.
    Unverified,
    /// `harness:` (`## ghostty-divergence:` only) the Ghostty reference
    /// build or its API differs from the shipping Ghostty app here, so the
    /// difference says nothing about noa (say how that is known).
    Harness,
    /// `extension:` (`## ghostty-divergence:` only) Ghostty v1.3.1 ignores a
    /// standard control that noa implements (as xterm does), and noa keeps
    /// it deliberately (say how the reference shows it is ignored).
    Extension,
    /// `defect:` (`## ghostty-divergence:` only) Ghostty v1.3.1 contradicts
    /// the control's definition and its own handling of the related
    /// controls, and noa keeps the defined behavior (say what the defect
    /// is).
    Defect,
}

impl DivergenceKind {
    /// Kinds a `## divergence:` (xterm) note may declare.
    pub const ALL: [DivergenceKind; 3] = [
        DivergenceKind::Reference,
        DivergenceKind::Gap,
        DivergenceKind::Unverified,
    ];

    /// Kinds a `## ghostty-divergence:` note may declare: open parity work,
    /// a known limitation of the reference build, a control Ghostty ignores
    /// that noa keeps, or a Ghostty defect noa does not copy. There is no
    /// `unverified:`: the reference is a released Ghostty (v1.3.1), so what
    /// it does is what that release does.
    pub const GHOSTTY: [DivergenceKind; 4] = [
        DivergenceKind::Gap,
        DivergenceKind::Harness,
        DivergenceKind::Extension,
        DivergenceKind::Defect,
    ];

    pub fn label(self) -> &'static str {
        match self {
            DivergenceKind::Reference => "reference",
            DivergenceKind::Gap => "gap",
            DivergenceKind::Unverified => "unverified",
            DivergenceKind::Harness => "harness",
            DivergenceKind::Extension => "extension",
            DivergenceKind::Defect => "defect",
        }
    }

    /// The kind a `## ghostty-divergence:` note declares.
    pub fn of_ghostty(note: &str) -> Result<DivergenceKind, String> {
        DivergenceKind::GHOSTTY
            .into_iter()
            .find(|kind| kind.declared_by(note))
            .ok_or_else(|| {
                "`## ghostty-divergence:` must start with `gap:`, `harness:`, `extension:` or \
                 `defect:`"
                    .into()
            })
    }

    fn declared_by(self, note: &str) -> bool {
        note.strip_prefix(self.label())
            .is_some_and(|rest| rest.starts_with(':'))
    }

    /// The kind a `## divergence:` note declares with its leading
    /// `<kind>:` word.
    pub fn of(note: &str) -> Result<DivergenceKind, String> {
        DivergenceKind::ALL
            .into_iter()
            .find(|kind| kind.declared_by(note))
            .ok_or_else(|| {
                "`## divergence:` must start with `reference:`, `gap:` or `unverified:`".into()
            })
    }
}

/// One parsed fixture file.
pub struct Fixture {
    pub cols: u16,
    pub rows: u16,
    pub mode: DumpMode,
    /// The `## input:` section, unescaped to raw pty bytes.
    pub input: Vec<u8>,
    /// The `## expect:` section, verbatim (trailing blank lines stripped).
    /// Empty until the fixture is blessed.
    pub expect: String,
    /// The `## why:` section — what behavior the fixture pins, free text.
    pub why: String,
    /// The optional `## divergence:` section: why noa's result is known to
    /// differ from xterm, the oracle's default reference
    /// (`src/bin/parity-oracle.rs`). `None` means the fixture must match it.
    pub divergence: Option<String>,
    /// The optional `## ghostty-divergence:` section: the same for the
    /// Ghostty reference (`parity-oracle --reference ghostty`).
    pub ghostty_divergence: Option<String>,
}

impl Fixture {
    /// Parse a fixture file. Errors carry a 1-based line number.
    pub fn parse(source: &str) -> Result<Fixture, String> {
        enum Section {
            Preamble,
            Input,
            Expect,
            Why,
            Divergence,
            GhosttyDivergence,
        }
        let mut section = Section::Preamble;
        let mut cols: Option<u16> = None;
        let mut rows: Option<u16> = None;
        let mut mode: Option<DumpMode> = None;
        let mut input: Vec<u8> = Vec::new();
        let mut saw_input = false;
        let mut saw_expect = false;
        let mut expect_lines: Vec<&str> = Vec::new();
        let mut why_lines: Vec<&str> = Vec::new();
        let mut divergence_lines: Option<Vec<&str>> = None;
        let mut ghostty_lines: Option<Vec<&str>> = None;

        for (idx, line) in source.lines().enumerate() {
            let lineno = idx + 1;
            if let Some(marker) = line.strip_prefix("## ") {
                if let Some(value) = marker.strip_prefix("cols:") {
                    cols = Some(parse_dim(value, lineno, "cols")?);
                } else if let Some(value) = marker.strip_prefix("rows:") {
                    rows = Some(parse_dim(value, lineno, "rows")?);
                } else if let Some(value) = marker.strip_prefix("mode:") {
                    mode = Some(match value.trim() {
                        "text" => DumpMode::Text,
                        "attrs" => DumpMode::Attrs,
                        other => {
                            return Err(format!("line {lineno}: unknown mode `{other}`"));
                        }
                    });
                } else if marker == "input:" {
                    section = Section::Input;
                    saw_input = true;
                } else if marker == "expect:" {
                    section = Section::Expect;
                    saw_expect = true;
                } else if marker == "why:" {
                    section = Section::Why;
                } else if marker == "divergence:" {
                    section = Section::Divergence;
                    divergence_lines.get_or_insert_with(Vec::new);
                } else if marker == "ghostty-divergence:" {
                    section = Section::GhosttyDivergence;
                    ghostty_lines.get_or_insert_with(Vec::new);
                } else {
                    return Err(format!("line {lineno}: unknown marker `## {marker}`"));
                }
                continue;
            }
            match section {
                Section::Preamble => {
                    if !line.trim().is_empty() {
                        return Err(format!("line {lineno}: content outside any section"));
                    }
                }
                Section::Input => {
                    let bytes = unescape(line).map_err(|err| format!("line {lineno}: {err}"))?;
                    input.extend(bytes);
                }
                Section::Expect => expect_lines.push(line),
                Section::Why => why_lines.push(line),
                Section::Divergence => divergence_lines
                    .as_mut()
                    .expect("set when the section opens")
                    .push(line),
                Section::GhosttyDivergence => ghostty_lines
                    .as_mut()
                    .expect("set when the section opens")
                    .push(line),
            }
        }

        // Both dump modes end with the `# cursor:` line, so trailing blank
        // lines in the expect section can only be cosmetic — drop them.
        while expect_lines.last().is_some_and(|l| l.trim().is_empty()) {
            expect_lines.pop();
        }

        let cols = cols.ok_or("missing `## cols:` header")?;
        let rows = rows.ok_or("missing `## rows:` header")?;
        let mode = mode.ok_or("missing `## mode:` header")?;
        if !saw_input {
            return Err("missing `## input:` section".into());
        }
        if !saw_expect {
            return Err("missing `## expect:` section".into());
        }
        if why_lines.iter().all(|l| l.trim().is_empty()) {
            return Err("missing or empty `## why:` section".into());
        }
        let divergence = note_of(divergence_lines, "divergence", DivergenceKind::of)?;
        let ghostty_divergence = note_of(
            ghostty_lines,
            "ghostty-divergence",
            DivergenceKind::of_ghostty,
        )?;
        Ok(Fixture {
            cols,
            rows,
            mode,
            input,
            expect: expect_lines.join("\n"),
            why: why_lines.join("\n"),
            divergence,
            ghostty_divergence,
        })
    }
}

/// A divergence section's note, checked to declare an allowed kind.
fn note_of(
    lines: Option<Vec<&str>>,
    marker: &str,
    kind_of: fn(&str) -> Result<DivergenceKind, String>,
) -> Result<Option<String>, String> {
    match lines {
        Some(lines) if lines.iter().all(|l| l.trim().is_empty()) => {
            Err(format!("empty `## {marker}:` section"))
        }
        Some(lines) => {
            let note = lines.join("\n").trim().to_string();
            kind_of(&note)?;
            Ok(Some(note))
        }
        None => Ok(None),
    }
}

fn parse_dim(value: &str, lineno: usize, key: &str) -> Result<u16, String> {
    let value: u16 = value
        .trim()
        .parse()
        .map_err(|_| format!("line {lineno}: bad {key} value `{}`", value.trim()))?;
    if value == 0 {
        return Err(format!("line {lineno}: {key} must be > 0"));
    }
    Ok(value)
}

/// Decode one `## input:` line to raw bytes.
///
/// Escapes: `\e` (ESC), `\r`, `\n`, `\t`, `\\`, `\xNN` (one raw byte from two
/// hex digits). Everything else is literal UTF-8. The line's trailing newline
/// is never part of the input — encode line breaks explicitly.
pub fn unescape(line: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut chars = line.chars();
    let mut buf = [0u8; 4];
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            continue;
        }
        match chars.next() {
            Some('e') => out.push(0x1b),
            Some('r') => out.push(b'\r'),
            Some('n') => out.push(b'\n'),
            Some('t') => out.push(b'\t'),
            Some('\\') => out.push(b'\\'),
            Some('x') => {
                let hi = hex_digit(chars.next())?;
                let lo = hex_digit(chars.next())?;
                out.push(hi * 16 + lo);
            }
            Some(other) => return Err(format!("unknown escape `\\{other}`")),
            None => return Err("dangling `\\` at end of input line".into()),
        }
    }
    Ok(out)
}

fn hex_digit(c: Option<char>) -> Result<u8, String> {
    c.and_then(|c| c.to_digit(16))
        .map(|d| d as u8)
        .ok_or_else(|| "`\\x` needs two hex digits".into())
}

/// Rewrite the `## expect:` section of `source` with `actual`, leaving every
/// other byte of the file untouched (the bless workflow).
pub fn bless(source: &str, actual: &str) -> Result<String, String> {
    let lines: Vec<&str> = source.lines().collect();
    let start = lines
        .iter()
        .position(|l| *l == "## expect:")
        .ok_or("no `## expect:` marker to bless")?;
    let end = lines[start + 1..]
        .iter()
        .position(|l| l.starts_with("## "))
        .map_or(lines.len(), |offset| start + 1 + offset);

    let mut out: Vec<&str> = Vec::with_capacity(lines.len());
    out.extend_from_slice(&lines[..=start]);
    out.extend(actual.lines());
    out.extend_from_slice(&lines[end..]);
    let mut text = out.join("\n");
    text.push('\n');
    Ok(text)
}

/// Encode raw bytes as one `## input:` line (the inverse of [`unescape`]):
/// ESC, CR, LF, TAB and backslash by name, other controls and bytes that
/// are not valid UTF-8 as `\xNN`, everything else as literal UTF-8.
pub fn escape_input(bytes: &[u8]) -> String {
    let mut out = String::new();
    for chunk in bytes.utf8_chunks() {
        for c in chunk.valid().chars() {
            match c {
                '\x1b' => out.push_str("\\e"),
                '\r' => out.push_str("\\r"),
                '\n' => out.push_str("\\n"),
                '\t' => out.push_str("\\t"),
                '\\' => out.push_str("\\\\"),
                c if (c as u32) < 0x20 || c == '\x7f' => {
                    out.push_str(&format!("\\x{:02x}", c as u32))
                }
                // C1 controls as their UTF-8 bytes, so they decode back to
                // the same two bytes rather than to one raw byte.
                c if ('\u{80}'..='\u{9f}').contains(&c) => {
                    for b in c.encode_utf8(&mut [0; 4]).bytes() {
                        out.push_str(&format!("\\x{b:02x}"));
                    }
                }
                c => out.push(c),
            }
        }
        for b in chunk.invalid() {
            out.push_str(&format!("\\x{b:02x}"));
        }
    }
    out
}
