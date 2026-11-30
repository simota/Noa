//! `parity-oracle`: replay parity fixtures in noa and in a reference
//! terminal (xterm, or Ghostty's own VT core) and diff the outcomes. See
//! `tests/parity/README.md`.
//!
//! ```text
//! scripts/parity-oracle.sh                       # every fixture vs xterm
//! scripts/parity-oracle.sh --reference ghostty   # every fixture vs Ghostty
//! scripts/parity-oracle.sh fixtures/rep.txt -v   # some fixtures, show diffs
//! ```
//!
//! Exit status: 0 when every fixture matches the reference or diverges
//! exactly where its divergence section for that reference (`## divergence:`
//! for xterm, `## ghostty-divergence:` for Ghostty) says it does; 1 when a
//! fixture diverges undeclared, declares a divergence that no longer exists,
//! or the case could not run; 2 when the reference is unavailable.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use noa_parity::ghostty::Ghostty;
use noa_parity::oracle::{Snapshot, compare};
use noa_parity::{DivergenceKind, Fixture, xterm};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Reference {
    Xterm,
    Ghostty,
}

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
    let mut reference = Reference::Xterm;
    let mut ghostty_driver: Option<PathBuf> = None;
    let mut ghostty_wasm: Option<PathBuf> = None;
    let mut ghostty_label = String::from("Ghostty VT core (wasm)");
    let mut fuzz: Option<usize> = None;
    let mut seed: u64 = 1;
    let mut fuzz_len: usize = 12;
    let mut fuzz_out: Option<PathBuf> = None;
    let mut paths: Vec<PathBuf> = Vec::new();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "-v" | "--verbose" => verbose = true,
            "--reference" => {
                reference = match iter.next().map(String::as_str) {
                    Some("xterm") => Reference::Xterm,
                    Some("ghostty") => Reference::Ghostty,
                    _ => usage("--reference is `xterm` or `ghostty`"),
                }
            }
            "--ghostty-driver" => {
                ghostty_driver = Some(PathBuf::from(
                    iter.next()
                        .unwrap_or_else(|| usage("--ghostty-driver needs a path")),
                ))
            }
            "--ghostty-wasm" => {
                ghostty_wasm = Some(PathBuf::from(
                    iter.next()
                        .unwrap_or_else(|| usage("--ghostty-wasm needs a path")),
                ))
            }
            "--ghostty-label" => {
                ghostty_label = iter
                    .next()
                    .unwrap_or_else(|| usage("--ghostty-label needs a value"))
                    .clone()
            }
            "-j" | "--jobs" => {
                jobs = iter
                    .next()
                    .and_then(|n| n.parse().ok())
                    .filter(|&n| n > 0)
                    .unwrap_or_else(|| usage("--jobs needs a positive number"));
            }
            "--fuzz" => {
                fuzz = Some(
                    iter.next()
                        .and_then(|n| n.parse().ok())
                        .unwrap_or_else(|| usage("--fuzz needs a case count")),
                )
            }
            "--seed" => {
                seed = iter
                    .next()
                    .and_then(|n| n.parse().ok())
                    .unwrap_or_else(|| usage("--seed needs a number"))
            }
            "--fuzz-len" => {
                fuzz_len = iter
                    .next()
                    .and_then(|n| n.parse().ok())
                    .filter(|&n| n > 0)
                    .unwrap_or_else(|| usage("--fuzz-len needs a positive number"))
            }
            "--fuzz-out" => {
                fuzz_out = Some(PathBuf::from(
                    iter.next()
                        .unwrap_or_else(|| usage("--fuzz-out needs a directory")),
                ))
            }
            "-h" | "--help" => usage(""),
            other if other.starts_with('-') => usage(&format!("unknown flag `{other}`")),
            other => paths.push(PathBuf::from(other)),
        }
    }
    if paths.is_empty() {
        paths = all_fixtures();
    }
    if fuzz.is_some() && reference != Reference::Ghostty {
        usage("--fuzz needs --reference ghostty");
    }

    let (version, outcomes) = match reference {
        Reference::Xterm => run_xterm(&paths, jobs),
        Reference::Ghostty => {
            let Some(wasm) = ghostty_wasm else {
                eprintln!(
                    "parity-oracle: --reference ghostty needs --ghostty-wasm (scripts/parity-oracle.sh \
                     --reference ghostty fetches it); nothing was compared"
                );
                std::process::exit(2);
            };
            let driver = ghostty_driver.unwrap_or_else(|| {
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("ghostty/driver.mjs")
            });
            if let Some(count) = fuzz {
                run_fuzz(
                    &driver,
                    &wasm,
                    &ghostty_label,
                    (count, seed, fuzz_len),
                    fuzz_out.as_deref(),
                );
            }
            run_ghostty(&paths, &driver, &wasm, ghostty_label)
        }
    };
    report(reference, &version, &outcomes, verbose);
}

fn run_xterm(paths: &[PathBuf], jobs: usize) -> (String, Vec<Outcome>) {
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
                    let outcome = run_fixture(path, Reference::Xterm, |fx| {
                        xterm::run_case(&fx.input, fx.cols, fx.rows, &work, &child_exe)
                    });
                    outcomes.lock().expect("outcome lock").push((i, outcome));
                }
            });
        }
    });
    let _ = std::fs::remove_dir_all(&scratch);
    let mut outcomes = outcomes.into_inner().expect("outcome lock");
    outcomes.sort_by_key(|(i, _)| *i);
    (version, outcomes.into_iter().map(|(_, o)| o).collect())
}

fn run_ghostty(
    paths: &[PathBuf],
    driver: &Path,
    wasm: &Path,
    label: String,
) -> (String, Vec<Outcome>) {
    if !wasm.is_file() || !driver.is_file() {
        eprintln!(
            "parity-oracle: {} or {} is missing; nothing was compared",
            wasm.display(),
            driver.display()
        );
        std::process::exit(2);
    }
    let mut ghostty = Ghostty::start(driver, wasm).unwrap_or_else(|err| {
        eprintln!("parity-oracle: cannot start the Ghostty driver ({err}); nothing was compared");
        std::process::exit(2);
    });
    let outcomes = paths
        .iter()
        .map(|path| {
            run_fixture(path, Reference::Ghostty, |fx| {
                ghostty.run_case(&fx.input, fx.cols, fx.rows)
            })
        })
        .collect();
    (label, outcomes)
}

/// Generate `count` random cases, compare each with Ghostty, and print every
/// distinct shrunk divergence (also written as a fixture to `out`, when
/// given, for triage against xterm). Exits 1 when any case diverged.
fn run_fuzz(
    driver: &Path,
    wasm: &Path,
    label: &str,
    (count, seed, len): (usize, u64, usize),
    out: Option<&Path>,
) -> ! {
    use noa_parity::fuzz;
    if !wasm.is_file() || !driver.is_file() {
        eprintln!("parity-oracle: Ghostty wasm or driver missing; nothing was compared");
        std::process::exit(2);
    }
    let mut ghostty = Ghostty::start(driver, wasm).unwrap_or_else(|err| {
        eprintln!("parity-oracle: cannot start the Ghostty driver ({err}); nothing was compared");
        std::process::exit(2);
    });
    let mut reference = |input: &[u8], cols: u16, rows: u16| ghostty.run_case(input, cols, rows);
    let mut rng = fuzz::Rng::new(seed);
    let mut seen = std::collections::BTreeMap::<String, (usize, String)>::new();
    let mut errors = 0usize;
    for _ in 0..count {
        let case = fuzz::case(&mut rng, len);
        let described = fuzz::describe(&case);
        let shrunk = match fuzz::diverges(&case, &mut reference) {
            Ok(None) => continue,
            Ok(Some(_)) => fuzz::shrink(case, &mut reference),
            Err(err) => Err(err),
        };
        let shrunk = match shrunk {
            Ok(shrunk) => shrunk,
            Err(err) => {
                errors += 1;
                eprintln!("parity-oracle: fuzz case error: {err} (case {described})");
                continue;
            }
        };
        let key = fuzz::describe(&shrunk);
        let diff = match fuzz::diverges(&shrunk, &mut reference) {
            Ok(Some(diff)) => diff,
            _ => String::from("(no longer diverges when replayed)"),
        };
        if let Some(dir) = out
            && !seen.contains_key(&key)
        {
            let path = dir.join(format!("fuzz-{seed}-{:04}.txt", seen.len()));
            let written = std::fs::create_dir_all(dir)
                .and_then(|()| std::fs::write(&path, fuzz::fixture(&shrunk, seed)));
            if let Err(err) = written {
                eprintln!("parity-oracle: cannot write {}: {err}", path.display());
            }
        }
        seen.entry(key).or_insert((0, diff)).0 += 1;
    }
    println!("reference: {label}");
    for (case, (hits, diff)) in &seen {
        println!("DIVERGED x{hits}  {case}");
        for line in diff.lines() {
            println!("           {line}");
        }
    }
    println!(
        "{count} random cases (seed {seed}, {len} tokens): {} distinct shrunk divergences, {errors} errors",
        seen.len()
    );
    std::process::exit(if seen.is_empty() && errors == 0 { 0 } else { 1 });
}

fn report(reference: Reference, version: &str, outcomes: &[Outcome], verbose: bool) {
    println!("reference: {version}");
    let mut counts = [0usize; 5];
    for outcome in outcomes {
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
    let kinds: &[DivergenceKind] = match reference {
        Reference::Xterm => &DivergenceKind::ALL,
        Reference::Ghostty => &DivergenceKind::GHOSTTY,
    };
    let declared: Vec<String> = kinds
        .iter()
        .map(|&kind| {
            let names: Vec<&str> = outcomes
                .iter()
                .filter(|o| o.verdict == Verdict::Declared && o.kind == Some(kind))
                .map(|o| o.name.as_str())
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
    if outcomes.iter().any(|o| o.verdict.fails()) {
        std::process::exit(1);
    }
}

fn usage(err: &str) -> ! {
    if !err.is_empty() {
        eprintln!("parity-oracle: {err}");
    }
    eprintln!(
        "usage: parity-oracle [-v] [-j N] [--reference xterm|ghostty] \
         [--ghostty-wasm PATH] [--ghostty-driver PATH] [--ghostty-label TEXT] \
         [--fuzz N [--seed S] [--fuzz-len L]] [fixture.txt ...]"
    );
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

fn run_fixture(
    path: &Path,
    reference: Reference,
    run_reference: impl FnOnce(&Fixture) -> Result<Snapshot, String>,
) -> Outcome {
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
    let (diff, declared, kind) = match reference {
        Reference::Xterm => {
            let theirs = match run_reference(&fx) {
                Ok(snapshot) => snapshot,
                Err(err) => return error(format!("xterm: {err}")),
            };
            let kind = fx
                .divergence
                .as_deref()
                .and_then(|n| DivergenceKind::of(n).ok());
            (
                compare(&noa.as_xterm_prints(), &theirs),
                &fx.divergence,
                kind,
            )
        }
        Reference::Ghostty => {
            let theirs = match run_reference(&fx) {
                Ok(snapshot) => snapshot,
                Err(err) => return error(format!("ghostty: {err}")),
            };
            let kind = fx
                .ghostty_divergence
                .as_deref()
                .and_then(|n| DivergenceKind::of_ghostty(n).ok());
            (
                compare(&noa.as_ghostty_reports(), &theirs.as_ghostty_reports()),
                &fx.ghostty_divergence,
                kind,
            )
        }
    };
    let (verdict, detail) = match (diff, declared) {
        (None, None) => (Verdict::Match, String::new()),
        (None, Some(note)) => (
            Verdict::Stale,
            format!("matches the reference now; drop the divergence section ({note})"),
        ),
        (Some(diff), None) => (Verdict::Undeclared, diff),
        (Some(diff), Some(note)) => (Verdict::Declared, format!("{note}\n{diff}")),
    };
    Outcome {
        name,
        verdict,
        detail,
        kind,
    }
}
