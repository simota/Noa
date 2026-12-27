//! A bounded subprocess for GitHub CLI. No command string is constructed.

use std::io::Read;
use std::os::fd::RawFd;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub fn output(command: &mut Command, timeout: Duration) -> Result<Vec<u8>, String> {
    output_with_limit(command, timeout, 1024 * 1024)
}

pub fn output_with_limit(
    command: &mut Command,
    timeout: Duration,
    limit: usize,
) -> Result<Vec<u8>, String> {
    let captured = capture(command, timeout, limit)?;
    match captured.finished {
        Some(status) if status.success() && !captured.exceeded => Ok(captured.stdout),
        Some(status) if status.success() => Err("コマンドの出力が読込上限を超えました".into()),
        Some(status) => Err(format!(
            "コマンドが終了コード {} で失敗しました。認証・接続・対象リポジトリを確認してください",
            status.code().unwrap_or(-1)
        )),
        None => {
            Err("コマンドの応答が時間内に確認できません。外部操作の結果を照合してください".into())
        }
    }
}

pub struct Captured {
    pub finished: Option<ExitStatus>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub exceeded: bool,
}

pub fn capture(command: &mut Command, timeout: Duration, limit: usize) -> Result<Captured, String> {
    use std::os::unix::process::CommandExt;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // SAFETY: setsid is async-signal-safe and touches no parent memory.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command
        .spawn()
        .map_err(|e| format!("コマンドを開始できません: {e}"))?;
    let stdout = child.stdout.take().ok_or("標準出力を取得できません")?;
    let stderr = child.stderr.take().ok_or("標準エラーを取得できません")?;
    fn read(mut reader: impl Read, limit: usize) -> (Vec<u8>, bool) {
        let mut result = Vec::new();
        let mut exceeded = false;
        let mut chunk = [0u8; 8192];
        while let Ok(n) = reader.read(&mut chunk) {
            if n == 0 {
                break;
            }
            if result.len().saturating_add(n) > limit {
                exceeded = true;
            }
            if result.len() < limit {
                result.extend_from_slice(&chunk[..n.min(limit - result.len())]);
            }
        }
        (result, exceeded)
    }
    let out = std::thread::spawn(move || read(stdout, limit));
    let err = std::thread::spawn(move || read(stderr, 1024 * 1024));
    let finished = match wait_group(&mut child, timeout, None) {
        Waited::Exited(status) => Some(status),
        Waited::TimedOut | Waited::Interrupted | Waited::Lost => None,
    };
    let (stdout, exceeded) = out.join().map_err(|_| "標準出力の読込が終了しました")?;
    let (stderr, _) = err.join().map_err(|_| "標準エラーの読込が終了しました")?;
    Ok(Captured {
        finished,
        stdout,
        stderr,
        exceeded,
    })
}

enum Waited {
    Exited(ExitStatus),
    TimedOut,
    Interrupted,
    Lost,
}

fn wait_group(child: &mut Child, timeout: Duration, interrupt: Option<&AtomicBool>) -> Waited {
    let start = Instant::now();
    // Most commands are a git call of a few milliseconds: look often at first,
    // then less, so that they do not wait out a whole interval each.
    let mut pause = Duration::from_micros(500);
    let waited = loop {
        let stop = match child.try_wait() {
            Ok(Some(status)) => break Waited::Exited(status),
            Err(_) => Waited::Lost,
            Ok(None) if interrupt.is_some_and(|flag| flag.load(Ordering::Acquire)) => {
                Waited::Interrupted
            }
            Ok(None) if start.elapsed() >= timeout => Waited::TimedOut,
            Ok(None) => {
                std::thread::sleep(pause);
                pause = (pause * 2).min(Duration::from_millis(20));
                continue;
            }
        };
        // SAFETY: the child was placed in its own process group.
        unsafe {
            libc::kill(-(child.id() as i32), libc::SIGKILL);
        }
        let _ = child.wait();
        break stop;
    };
    // A CLI or login rc file may leave a background child holding a pipe.
    // It belongs to the dedicated session created above, never the GUI's.
    unsafe {
        libc::kill(-(child.id() as i32), libc::SIGKILL);
    }
    waited
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    Exited(i32),
    Signaled,
    TimedOut,
    Interrupted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunError {
    NotStarted(String),
    Failed(String),
}

pub fn run_logged(
    mut command: Command,
    log: std::fs::File,
    timeout: Duration,
    inherited: RawFd,
    interrupt: &AtomicBool,
    started: impl FnOnce(u32) -> Result<(), String>,
) -> Result<Ended, RunError> {
    use std::os::unix::process::CommandExt;
    let error_log = log
        .try_clone()
        .map_err(|e| RunError::NotStarted(e.to_string()))?;
    command
        .stdin(Stdio::null())
        .stdout(log)
        .stderr(error_log)
        .process_group(0);
    unsafe {
        command.pre_exec(move || {
            if libc::fcntl(inherited, libc::F_SETFD, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let program = command.get_program().to_string_lossy().into_owned();
    let mut child = command
        .spawn()
        .map_err(|e| RunError::NotStarted(format!("{program} を開始できません: {e}")))?;
    if let Err(message) = started(child.id()) {
        let stop = AtomicBool::new(true);
        wait_group(&mut child, timeout, Some(&stop));
        return Err(RunError::Failed(message));
    }
    match wait_group(&mut child, timeout, Some(interrupt)) {
        Waited::Exited(status) => Ok(status.code().map_or(Ended::Signaled, Ended::Exited)),
        Waited::TimedOut => Ok(Ended::TimedOut),
        Waited::Interrupted => Ok(Ended::Interrupted),
        Waited::Lost => Err(RunError::Failed(format!(
            "{program} の終了を確認できません"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_timed_out_child_does_not_keep_the_result_pipe_open() {
        let started = Instant::now();
        let result = output(
            Command::new("/bin/sh").args(["-c", "sleep 30"]),
            Duration::from_millis(80),
        );
        assert!(result.is_err());
        assert!(started.elapsed() < Duration::from_secs(3));
    }
}
