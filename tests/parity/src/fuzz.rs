//! Differential fuzzing against the Ghostty reference.
//!
//! Hand-written fixtures cover the behaviors someone thought of. This module
//! generates random byte streams from a vocabulary of everyday VT controls
//! (cursor motion, erase/insert/delete, scroll regions, tabs, modes, SGR,
//! wide and combining text, alternate screen), runs each in noa and in
//! Ghostty's VT core, and shrinks every diverging case to a minimal token
//! sequence that still diverges, ready to become a fixture.
//!
//! The generator is a seeded xorshift, so `--seed` reproduces a run. Tokens
//! whose divergence is declared in a fixture are left out of the vocabulary
//! so they cannot mask new findings: DECSCA and DECSEL/DECSED (a `gap:`, noa
//! has no protected cells), DECSTR (an `extension:`, Ghostty v1.3.1 ignores
//! it) and TBC 0 (a `defect:`, Ghostty v1.3.1 toggles the stop instead of
//! clearing it). TBC 3 and HTS stay in.
//!
//! The reference is the released Ghostty v1.3.1 VT core, so a divergence is
//! a difference from that release. The parity target is that release; a
//! shrunk case (`--fuzz-out DIR`) becomes a fixture pinning what it does.

use crate::fixture::escape_input;
use crate::oracle::{Snapshot, compare};

/// Runs one input in the reference terminal: `(input, cols, rows)`.
pub type Reference<'a> = dyn FnMut(&[u8], u16, u16) -> Result<Snapshot, String> + 'a;

/// Deterministic xorshift64* generator.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed.max(1))
    }

    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    /// Uniform in `0..n` (`n > 0`).
    pub fn below(&mut self, n: u64) -> u64 {
        self.next_u64() % n
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len() as u64) as usize]
    }
}

/// One generated case: its tokens (each a complete control or text run) and
/// the grid size.
#[derive(Clone, Debug)]
pub struct Case {
    pub cols: u16,
    pub rows: u16,
    pub tokens: Vec<Vec<u8>>,
}

impl Case {
    pub fn bytes(&self) -> Vec<u8> {
        self.tokens.concat()
    }
}

fn param(rng: &mut Rng, max: u64) -> String {
    // Absent, 0 and 1 are the edge cases for most controls; weight them.
    match rng.below(6) {
        0 => String::new(),
        1 => "0".into(),
        2 => "1".into(),
        _ => (rng.below(max) + 1).to_string(),
    }
}

/// One random token.
pub fn token(rng: &mut Rng, cols: u16, rows: u16) -> Vec<u8> {
    let c = u64::from(cols) + 3;
    let r = u64::from(rows) + 3;
    let csi = |body: String| format!("\x1b[{body}").into_bytes();
    match rng.below(47) {
        0..=7 => {
            // Text run: ASCII, sometimes wide or with a combining mark.
            let len = rng.below(6) + 1;
            let mut s = String::new();
            for _ in 0..len {
                let ch = match rng.below(12) {
                    0 => *rng.pick(&['漢', '字', 'ア', '한']),
                    1 => '\u{301}',
                    _ => (b'A' + rng.below(26) as u8) as char,
                };
                s.push(ch);
            }
            s.into_bytes()
        }
        8 => rng
            .pick(&[&b"\r"[..], b"\n", b"\x08", b"\t", b"\x0b", b"\x0c"])
            .to_vec(),
        9 => b"\r\n".to_vec(),
        10 => {
            let f = *rng.pick(&['A', 'B', 'C', 'D', 'E', 'F', 'G', 'd', '`', 'a', 'e']);
            csi(format!("{}{f}", param(rng, c.max(r))))
        }
        11 | 12 => csi(format!("{};{}H", param(rng, r), param(rng, c))),
        13 => csi(format!("{}J", rng.pick(&["", "0", "1", "2"]))),
        14 => csi(format!("{}K", rng.pick(&["", "0", "1", "2"]))),
        15 => {
            let f = *rng.pick(&['@', 'P', 'X', 'L', 'M', 'S', 'T', 'b']);
            csi(format!("{}{f}", param(rng, c)))
        }
        16 => {
            let f = *rng.pick(&['I', 'Z']);
            csi(format!("{}{f}", param(rng, 4)))
        }
        17 => rng.pick(&[&b"\x1bH"[..], b"\x1b[3g"]).to_vec(),
        18 | 19 => csi(format!("{};{}r", param(rng, r), param(rng, r))),
        20 => csi(String::from("r")),
        21 => {
            let mode = *rng.pick(&["?6", "?7", "4", "?25"]);
            let set = *rng.pick(&['h', 'l']);
            csi(format!("{mode}{set}"))
        }
        22 => csi(format!("?{}h", rng.pick(&["1049", "47", "1047"]))),
        23 => csi(format!("?{}l", rng.pick(&["1049", "47", "1047"]))),
        24 => rng
            .pick(&[&b"\x1b7"[..], b"\x1b8", b"\x1b[s", b"\x1b[u"])
            .to_vec(),
        25 => rng.pick(&[&b"\x1bD"[..], b"\x1bM", b"\x1bE"]).to_vec(),
        26 => b"\x1b#8".to_vec(),
        27..=33 => {
            let n = rng.below(3) + 1;
            let parts: Vec<String> = (0..n).map(|_| sgr_part(rng)).collect();
            csi(format!("{}m", parts.join(";")))
        }
        34 => b"\x1b[m".to_vec(),
        35 => csi(format!("{}n", rng.pick(&["5", "6"]))),
        36 => csi(format!("?1048{}", rng.pick(&['h', 'l']))),
        37 => {
            // A full-width line to exercise the pending-wrap latch.
            let fill: String = (0..cols).map(|i| (b'a' + (i % 26) as u8) as char).collect();
            fill.into_bytes()
        }
        38 => csi(format!("{}`", param(rng, c))),
        39 => csi(format!("{}Z", param(rng, 3))),
        40 => csi(format!("?69{}", rng.pick(&['h', 'l']))),
        41 | 42 => csi(format!("{};{}s", param(rng, c), param(rng, c))),
        43 => csi(format!("?2027{}", rng.pick(&['h', 'l']))),
        44 => b"\x1bc".to_vec(),
        45 => csi(format!(
            "?{}{}",
            rng.pick(&["6", "7"]),
            rng.pick(&['h', 'l'])
        )),
        _ => {
            // Underline styles and colours, which the reference reports.
            let style = *rng.pick(&["4", "4:0", "4:1", "4:2", "4:3", "4:4", "4:5", "21", "24"]);
            match rng.below(3) {
                0 => csi(format!("{style}m")),
                1 => csi(format!("{style};58;5;{}m", rng.below(256))),
                _ => csi(format!(
                    "{style};58:2::{}:{}:{}m",
                    rng.below(256),
                    rng.below(256),
                    rng.below(256)
                )),
            }
        }
    }
}

fn sgr_part(rng: &mut Rng) -> String {
    match rng.below(10) {
        0 => rng
            .pick(&["0", "1", "2", "3", "4", "5", "7", "8", "9", "21"])
            .to_string(),
        1 => rng
            .pick(&["22", "23", "24", "25", "27", "28", "29", "39", "49"])
            .to_string(),
        2 | 3 => (30 + rng.below(8)).to_string(),
        4 | 5 => (40 + rng.below(8)).to_string(),
        6 => (90 + rng.below(8)).to_string(),
        7 => (100 + rng.below(8)).to_string(),
        8 => format!("38;5;{}", rng.below(256)),
        _ => format!(
            "48;2;{};{};{}",
            rng.below(256),
            rng.below(256),
            rng.below(256)
        ),
    }
}

/// A random case with `len` tokens on a small grid.
pub fn case(rng: &mut Rng, len: usize) -> Case {
    let cols = 4 + rng.below(9) as u16;
    let rows = 2 + rng.below(5) as u16;
    let tokens = (0..len).map(|_| token(rng, cols, rows)).collect();
    Case { cols, rows, tokens }
}

/// Run `case` on both sides; `Some(diff)` when they diverge under the
/// Ghostty projection.
pub fn diverges(case: &Case, reference: &mut Reference<'_>) -> Result<Option<String>, String> {
    let input = case.bytes();
    let noa = Snapshot::from_noa(&input, case.cols, case.rows)?;
    let theirs = reference(&input, case.cols, case.rows)?;
    Ok(compare(
        &noa.as_ghostty_reports(),
        &theirs.as_ghostty_reports(),
    ))
}

/// Shrink a diverging case: drop tokens (halves, then single tokens) while
/// it keeps diverging, until no single removal does.
pub fn shrink(mut case: Case, reference: &mut Reference<'_>) -> Result<Case, String> {
    let mut chunk = case.tokens.len().div_ceil(2).max(1);
    loop {
        let mut removed = false;
        let mut start = 0;
        while start < case.tokens.len() {
            let mut trial = case.clone();
            let end = (start + chunk).min(trial.tokens.len());
            trial.tokens.drain(start..end);
            if !trial.tokens.is_empty() && diverges(&trial, reference)?.is_some() {
                case = trial;
                removed = true;
            } else {
                start += chunk;
            }
        }
        if chunk == 1 && !removed {
            return Ok(case);
        }
        if !removed {
            chunk = (chunk / 2).max(1);
        }
    }
}

/// The case in fixture `## input:` syntax.
pub fn describe(case: &Case) -> String {
    format!(
        "{}x{}  {}",
        case.cols,
        case.rows,
        escape_input(&case.bytes())
    )
}

/// The case as a fixture file with an empty `## expect:` section, ready to
/// bless once its behavior is understood.
pub fn fixture(case: &Case, seed: u64) -> String {
    format!(
        "## cols: {}\n## rows: {}\n## mode: attrs\n## input:\n{}\n## expect:\n## why:\n\
         Shrunk divergence from `parity-oracle --reference ghostty --fuzz` (seed {seed}).\n",
        case.cols,
        case.rows,
        escape_input(&case.bytes())
    )
}
