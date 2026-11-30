//! `parity-oracle`: replay parity fixtures in noa and in a reference
//! terminal (xterm) and diff the outcomes. See `tests/parity/README.md`.
//!
//! ```text
//! scripts/parity-oracle.sh                       # every fixture, headless
//! scripts/parity-oracle.sh fixtures/rep.txt -v   # some fixtures, show diffs
//! ```
//!
//! Exit status: 0 when every fixture matches the reference or diverges
//! exactly where its `## divergence:` section says it does; 1 when a fixture
//! diverges undeclared, declares a divergence that no longer exists, or the
//! case could not run; 2 when the reference terminal is unavailable.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use noa_parity::oracle::{Snapshot, compare};
use noa_parity::{DivergenceKind, Fixture, xterm};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Verdict {
    /// Same outcome as the reference.
    Match,
    /// Differs, and the fixture's `## divergence:` section says why.
    Declared,
    /// Differs with no declared reason: a parity bug or a missing note.
    Undeclared,
    /// Declares a divergence but now matches: the note is stale.
    Stale,
    /// The case could not be run or read.
    Error,
}

impl Verdict {
    fn label(self) -> &'static str {
        match self {
            Verdict::Match => "match",
            Verdict::Declared => "declared",
            Verdict::Undeclared => "DIVERGED",
            Verdict::Stale => "STALE",
            Verdict::Error => "ERROR",
        }
    }

    fn fails(self) -> bool {
        matches!(self, Verdict::Undeclared | Verdict::Stale | Verdict::Error)
    }
}

struct Outcome {
    name: String,
    verdict: Verdict,
    detail: String,
    /// The declared kind, for fixtures with a `## divergence:` section.
    kind: Option<DivergenceKind>,
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--xterm-child") {
        let (Some(input), Some(replies)) = (args.get(1), args.get(2)) else {
            eprintln!("usage: parity-oracle --xterm-child <input> <replies>");
            std::process::exit(2);
        };
        if let Err(err) = xterm::run_child(Path::new(input), Path::new(replies)) {
            eprintln!("parity-oracle child: {err}");
            std::process::exit(1);
        }
        return;
    }

    let mut verbose = false;
    let mut jobs = 4usize;
    let mut paths: Vec<PathBuf> = Vec::new();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "-v" | "--verbose" => verbose = true,
            "-j" | "--jobs" => {
                jobs = iter
                    .next()
                    .and_then(|n| n.parse().ok())
                    .filter(|&n| n > 0)
                    .unwrap_or_else(|| usage("--jobs needs a positive number"));
            }
            "-h" | "--help" => usage(""),
            other if other.starts_with('-') => usage(&format!("unknown flag `{other}`")),
            other => paths.push(PathBuf::from(other)),
        }
    }
    if paths.is_empty() {
        paths = all_fixtures();
    }

    let Some(version) = xterm::version() else {
        eprintln!("parity-oracle: xterm is not installed or not runnable; nothing was compared");
        std::process::exit(2);
    };
    if std::env::var_os("DISPLAY").is_none() {
        eprintln!(
            "parity-oracle: DISPLAY is not set; run scripts/parity-oracle.sh (starts Xvfb) \
             or set DISPLAY. Nothing was compared"
        );
        std::process::exit(2);
    }
    let child_exe = std::env::current_exe().unwrap_or_else(|err| {
        eprintln!("parity-oracle: cannot locate own executable: {err}");
        std::process::exit(2);
    });
    let scratch = xterm::scratch_root();

    let next = AtomicUsize::new(0);
    let outcomes: Mutex<Vec<(usize, Outcome)>> = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..jobs.min(paths.len()) {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::SeqCst);
                    let Some(path) = paths.get(i) else { break };
                    let work = scratch.join(i.to_string());
                    let outcome = run_fixture(path, &work, &child_exe);
                    outcomes.lock().expect("outcome lock").push((i, outcome));
                }
            });
        }
    });
    let _ = std::fs::remove_dir_all(&scratch);
    let mut outcomes = outcomes.into_inner().expect("outcome lock");
    outcomes.sort_by_key(|(i, _)| *i);

    println!("reference: {version}");
    let mut counts = [0usize; 5];
    for (_, outcome) in &outcomes {
        counts[outcome.verdict as usize] += 1;
        println!("{:>9}  {}", outcome.verdict.label(), outcome.name);
        if outcome.verdict.fails() || (verbose && !outcome.detail.is_empty()) {
            for line in outcome.detail.lines() {
                println!("           {line}");
            }
        }
    }
    println!(
        "{} fixtures: {} match, {} declared divergence, {} undeclared divergence, {} stale, {} error",
        outcomes.len(),
        counts[Verdict::Match as usize],
        counts[Verdict::Declared as usize],
        counts[Verdict::Undeclared as usize],
        counts[Verdict::Stale as usize],
        counts[Verdict::Error as usize],
    );
    let declared: Vec<String> = DivergenceKind::ALL
        .into_iter()
        .map(|kind| {
            let names: Vec<&str> = outcomes
                .iter()
                .filter(|(_, o)| o.verdict == Verdict::Declared && o.kind == Some(kind))
                .map(|(_, o)| o.name.as_str())
                .collect();
            format!(
                "{} {}{}",
                names.len(),
                kind.label(),
                if names.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", names.join(", "))
                }
            )
        })
        .collect();
    println!("declared divergences: {}", declared.join("; "));
    if outcomes.iter().any(|(_, o)| o.verdict.fails()) {
        std::process::exit(1);
    }
}

fn usage(err: &str) -> ! {
    if !err.is_empty() {
        eprintln!("parity-oracle: {err}");
    }
    eprintln!("usage: parity-oracle [-v] [-j N] [fixture.txt ...]");
    std::process::exit(2);
}

fn all_fixtures() -> Vec<PathBuf> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures");
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap_or_else(|err| {
            eprintln!("parity-oracle: cannot read {}: {err}", dir.display());
            std::process::exit(2);
        })
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "txt"))
        .collect();
    paths.sort();
    paths
}

fn run_fixture(path: &Path, work: &Path, child_exe: &Path) -> Outcome {
    let name = path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into(),
    );
    let error = |detail: String| Outcome {
        name: name.clone(),
        verdict: Verdict::Error,
        detail,
        kind: None,
    };
    let source = match std::fs::read_to_string(path) {
        Ok(source) => source,
        Err(err) => return error(format!("cannot read: {err}")),
    };
    let fx = match Fixture::parse(&source) {
        Ok(fx) => fx,
        Err(err) => return error(err),
    };
    let noa = match Snapshot::from_noa(&fx.input, fx.cols, fx.rows) {
        Ok(snapshot) => snapshot,
        Err(err) => return error(format!("noa: {err}")),
    };
    let reference = match xterm::run_case(&fx.input, fx.cols, fx.rows, work, child_exe) {
        Ok(snapshot) => snapshot,
        Err(err) => return error(format!("xterm: {err}")),
    };
    let diff = compare(&noa.as_xterm_prints(), &reference);
    let (verdict, detail) = match (diff, &fx.divergence) {
        (None, None) => (Verdict::Match, String::new()),
        (None, Some(note)) => (
            Verdict::Stale,
            format!("matches the reference now; drop the `## divergence:` section ({note})"),
        ),
        (Some(diff), None) => (Verdict::Undeclared, diff),
        (Some(diff), Some(note)) => (Verdict::Declared, format!("{note}\n{diff}")),
    };
    Outcome {
        name,
        verdict,
        detail,
        kind: fx
            .divergence
            .as_deref()
            .and_then(|note| DivergenceKind::of(note).ok()),
    }
}
