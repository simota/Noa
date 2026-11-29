//! The headless command exports without a native window or agent CLI.

use std::fs;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// A small RFC 4180 reader for validating embedded quotes, commas and newlines.
fn csv_rows(text: &str) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut cell = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                chars.next();
                cell.push('"');
            }
            '"' => quoted = !quoted,
            ',' if !quoted => row.push(std::mem::take(&mut cell)),
            '\r' if !quoted && chars.peek() == Some(&'\n') => {
                chars.next();
                row.push(std::mem::take(&mut cell));
                rows.push(std::mem::take(&mut row));
            }
            c => cell.push(c),
        }
    }
    assert!(!quoted);
    assert!(row.is_empty() && cell.is_empty());
    rows
}

fn run(dir: &Path, arguments: &[&str]) -> Output {
    // File-backed capture avoids pipe capacity influencing the timeout, even
    // for full exports. The process is killed if a GUI or credential FIFO
    // unexpectedly blocks a command that should be entirely headless.
    let stdout = dir.join("test-stdout");
    let stderr = dir.join("test-stderr");
    let mut child = Command::new(env!("CARGO_BIN_EXE_agent-usage"))
        .args(arguments)
        .env("HOME", dir)
        .env("XDG_DATA_HOME", dir.join("data"))
        .env("CLAUDE_CONFIG_DIR", dir.join(".claude"))
        .env("CODEX_HOME", dir.join(".codex"))
        .env("PATH", dir.join("bin"))
        .env("NOA_EXPORT_TEST_MARKER", dir.join("cli-was-started"))
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .stdout(Stdio::from(fs::File::create(&stdout).unwrap()))
        .stderr(Stdio::from(fs::File::create(&stderr).unwrap()))
        .spawn()
        .unwrap();
    let until = Instant::now() + Duration::from_secs(15);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= until {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("headless export did not finish: {arguments:?}");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    Output {
        status,
        stdout: fs::read(stdout).unwrap(),
        stderr: fs::read(stderr).unwrap(),
    }
}

#[test]
fn demo_cli_exports_pure_json_and_csv_without_gui_state() {
    let dir = tempfile::tempdir().unwrap();
    let out = run(dir.path(), &["--demo", "--export=-", "--agent=agy"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let document: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(document["selection"]["period"], "7d");
    assert_eq!(document["selection"]["agent"], "agy");
    assert!(document["report"]["totals"]["tokens_total"]["value"].is_null());
    assert!(!dir.path().join("data").exists());
    let out = run(
        dir.path(),
        &["--demo", "--export=-", "--format=csv", "--period=all"],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let rows = csv_rows(std::str::from_utf8(&out.stdout).unwrap());
    assert!(
        rows.iter()
            .any(|r| r[0] == "metadata" && r[5] == "period" && r[6] == "all")
    );
    assert!(
        rows.iter()
            .any(|r| r[0] == "metadata" && r[5] == "comparison_available" && r[6] == "false")
    );
}

#[test]
fn cli_rejects_conflicting_flags_and_existing_file() {
    let dir = tempfile::tempdir().unwrap();
    for flag in [
        "--prefs=x.json",
        "--snapshot=x.png",
        "--size=800x600",
        "--tab=stats",
    ] {
        let out = run(dir.path(), &["--demo", "--export=-", flag]);
        assert!(!out.status.success(), "{flag}");
        assert!(out.stdout.is_empty());
    }
    let file = dir.path().join("report.json");
    fs::write(&file, "keep").unwrap();
    let out = run(
        dir.path(),
        &["--demo", &format!("--export={}", file.display())],
    );
    assert!(!out.status.success());
    assert_eq!(fs::read_to_string(file).unwrap(), "keep");
}

#[test]
fn live_export_scopes_synthetic_logs_without_credentials_clis_or_prompt_text() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let projects = root.join(".claude/projects");
    fs::create_dir_all(&projects).unwrap();
    fs::create_dir_all(root.join("bin")).unwrap();
    for (name, tokens) in [("alpha", 123), ("beta", 999)] {
        let project = projects.join(format!("-{name}"));
        fs::create_dir(&project).unwrap();
        let line = json!({
            "type": "assistant",
            "timestamp": "2020-01-01T00:15:00Z",
            "sessionId": name,
            "cwd": root.join("work").join(name),
            "message": {
                "id": format!("message-{name}"),
                "model": "claude-opus-5-5",
                "content": [{"type": "text", "text": "PRIVATE_PROMPT_CONTENT"}],
                "usage": {"input_tokens": tokens, "output_tokens": 0},
            },
        });
        fs::write(project.join(format!("{name}.jsonl")), format!("{line}\n")).unwrap();
    }
    let credentials = root.join(".claude/.credentials.json");
    #[cfg(unix)]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::PermissionsExt;
        let name = CString::new(credentials.as_os_str().as_bytes()).unwrap();
        // With no writer, reading this FIFO would block until run()'s timeout.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        for cli in ["claude", "codex", "agy", "curl"] {
            let path = root.join("bin").join(cli);
            fs::write(
                &path,
                "#!/bin/sh\nprintf invoked >> \"$NOA_EXPORT_TEST_MARKER\"\nexit 1\n",
            )
            .unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
    }
    #[cfg(not(unix))]
    fs::write(&credentials, "PRIVATE_CREDENTIAL_CONTENT").unwrap();
    let out = run(
        root,
        &[
            "--export=-",
            "--period=all",
            "--agent=claude",
            "--project=~/work/alpha",
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let document: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(document["selection"]["project"], "~/work/alpha");
    assert_eq!(document["report"]["totals"]["tokens_total"]["value"], 123);
    assert_eq!(
        document["report"]["per_project"].as_array().unwrap().len(),
        1
    );
    let text = std::str::from_utf8(&out.stdout).unwrap();
    assert!(!text.contains("~/work/beta"));
    assert!(!text.contains("PRIVATE_PROMPT_CONTENT"));
    assert!(!text.contains("PRIVATE_CREDENTIAL_CONTENT"));
    assert!(!root.join("cli-was-started").exists());
    assert!(!root.join("data/noa/agent-usage/limits.jsonl").exists());
    assert!(!root.join("data/noa/agent-usage/view.json").exists());
}
