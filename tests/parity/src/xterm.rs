//! xterm as a reference terminal for [`crate::oracle`].
//!
//! Each case runs in a fresh `xterm` on the X display named by `DISPLAY`
//! (`scripts/parity-oracle.sh` starts a headless Xvfb for it). xterm runs
//! this same binary in child mode ([`run_child`]) as its program; the child
//! writes the case bytes and the [`PROBE`](crate::oracle::PROBE) to the tty,
//! records every reply, then asks xterm to print its screen with
//! media copy (`CSI 0 i`). xterm pipes that print to `printerCommand`, which
//! lands it in a file the parent reads after xterm exits.
//!
//! xterm resources are pinned so the comparison does not depend on the
//! user's X resources: UTF-8, no precomposition (so combining marks are
//! printed as written), no bold-as-bright colour mapping, attributed print
//! with colours.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::oracle::{PROBE, Snapshot, parse_xterm_print, split_replies};

/// How long one case may take before it is reported as hung (a case that
/// leaves the parser inside an unterminated sequence swallows the probe).
const CASE_TIMEOUT: Duration = Duration::from_secs(20);

/// `xterm -version`, e.g. `XTerm(390)`; `None` when xterm is not runnable.
pub fn version() -> Option<String> {
    let out = Command::new("xterm").arg("-version").output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Run one case in xterm and capture its [`Snapshot`]. `work` is a private
/// scratch directory for this case.
pub fn run_case(
    input: &[u8],
    cols: u16,
    rows: u16,
    work: &Path,
    child_exe: &Path,
) -> Result<Snapshot, String> {
    std::fs::create_dir_all(work).map_err(|e| format!("mkdir {}: {e}", work.display()))?;
    let input_path = work.join("input.bin");
    let replies_path = work.join("replies.bin");
    let print_path = work.join("print.txt");
    let print_tmp = work.join("print.tmp");
    for path in [&replies_path, &print_path, &print_tmp] {
        let _ = std::fs::remove_file(path);
    }
    std::fs::write(&input_path, input).map_err(|e| format!("write input: {e}"))?;

    // xterm hands printerCommand to `sh -c`; write to a temp name and
    // rename so the parent never reads a half-written print.
    let printer = format!(
        "XTerm*printerCommand: cat > {} && mv {} {}",
        sh_quote(&print_tmp),
        sh_quote(&print_tmp),
        sh_quote(&print_path)
    );
    let mut child = Command::new("xterm")
        .args(["-u8", "+sb", "-fa", "Monospace", "-fs", "10"])
        .arg("-geometry")
        .arg(format!("{cols}x{rows}"))
        .args(["-xrm", "XTerm*printAttributes: 2"])
        .args(["-xrm", "XTerm*precompose: false"])
        // Otherwise bold + colours 0-7 are reported (DECRQSS) as 90-97.
        .args(["-xrm", "XTerm*boldColors: false"])
        .args(["-xrm", "XTerm*utf8: 1"])
        .args(["-xrm", "XTerm*allowWindowOps: false"])
        .args(["-xrm", &printer])
        .arg("-e")
        .arg(child_exe)
        .arg("--xterm-child")
        .arg(&input_path)
        .arg(&replies_path)
        .env("LANG", "C.UTF-8")
        .env("LC_ALL", "C.UTF-8")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("spawn xterm: {e}"))?;

    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|e| format!("wait xterm: {e}"))? {
            break status;
        }
        if started.elapsed() > CASE_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            return Err("xterm case timed out (unterminated sequence in the input?)".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let mut stderr = String::new();
    if let Some(mut err) = child.stderr.take() {
        let _ = err.read_to_string(&mut stderr);
    }
    if !status.success() {
        return Err(format!("xterm exited with {status}: {}", stderr.trim()));
    }

    // The print pipe is closed when xterm exits; the rename follows it.
    let print = wait_for_file(&print_path, Duration::from_secs(5))
        .ok_or_else(|| format!("xterm produced no screen print: {}", stderr.trim()))?;
    let written = std::fs::read(&replies_path)
        .map_err(|e| format!("child wrote no replies ({e}): {}", stderr.trim()))?;
    let (replies, cursor_report) = split_replies(&written)?;
    let mut screen = parse_xterm_print(&print)?;
    screen.resize(rows as usize, Vec::new());
    Ok(Snapshot {
        rows: screen,
        cursor_report,
        replies,
        cursor: None,
        wraps: None,
    })
}

fn wait_for_file(path: &Path, timeout: Duration) -> Option<Vec<u8>> {
    let started = Instant::now();
    loop {
        if let Ok(bytes) = std::fs::read(path) {
            return Some(bytes);
        }
        if started.elapsed() > timeout {
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn sh_quote(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', "'\\''"))
}

/// Child mode, running as xterm's program on its tty: write the case and
/// the probe, collect replies up to the probe's `CSI 0 n`, store them, then
/// print the screen and wait for one more DSR 5 round trip so xterm has
/// handled the print before the program exits.
pub fn run_child(input_path: &Path, replies_path: &Path) -> Result<(), String> {
    let input = std::fs::read(input_path).map_err(|e| format!("read input: {e}"))?;
    // Raw mode: no echo, no CR/NL translation of what xterm sends back.
    let stty = Command::new("stty")
        .args(["raw", "-echo"])
        .stdin(Stdio::inherit())
        .status()
        .map_err(|e| format!("stty: {e}"))?;
    if !stty.success() {
        return Err("stty raw failed".into());
    }

    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin();
        let mut buf = [0u8; 4096];
        loop {
            match stdin.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if tx.send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });

    let mut stdout = std::io::stdout();
    let mut send = |bytes: &[u8]| -> Result<(), String> {
        stdout
            .write_all(bytes)
            .and_then(|()| stdout.flush())
            .map_err(|e| format!("write tty: {e}"))
    };
    send(&input)?;
    send(PROBE)?;
    let replies = read_until_status(&rx)?;
    std::fs::write(replies_path, &replies).map_err(|e| format!("write replies: {e}"))?;

    // DECPEX (`?19`) set: print the full screen, not just the scroll
    // region (xterm's default extent).
    send(b"\x1b[?19h\x1b[0i\x1b[5n")?;
    read_until_status(&rx)?;
    Ok(())
}

/// Collect tty input until it ends with `CSI 0 n` and nothing more arrives
/// for a moment (the case itself may have sent a DSR 5 of its own).
fn read_until_status(rx: &mpsc::Receiver<Vec<u8>>) -> Result<Vec<u8>, String> {
    let mut got = Vec::new();
    let deadline = Instant::now() + CASE_TIMEOUT;
    loop {
        let wait = if got.ends_with(b"\x1b[0n") {
            Duration::from_millis(150)
        } else {
            deadline.saturating_duration_since(Instant::now())
        };
        match rx.recv_timeout(wait) {
            Ok(chunk) => got.extend(chunk),
            Err(_) if got.ends_with(b"\x1b[0n") => return Ok(got),
            Err(_) => return Err(format!("no DSR 5 reply; got {:?}", got)),
        }
    }
}

/// A unique scratch directory for one oracle run.
pub fn scratch_root() -> PathBuf {
    std::env::temp_dir().join(format!("noa-parity-oracle-{}", std::process::id()))
}
