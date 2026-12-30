use std::io::{Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use super::unavailable;
use crate::error::{Error, ErrorCode, Result};

const MAX_OUTPUT: u64 = 64 * 1024 * 1024;
const MAX_REASON_CHARS: usize = 600;
const LOOK_INTERVAL: Duration = Duration::from_millis(5);

pub fn output(command: &mut Command, limit: Duration) -> Result<Vec<u8>> {
    output_given(command, &[], limit)
}

pub fn output_given(command: &mut Command, input: &[u8], limit: Duration) -> Result<Vec<u8>> {
    let name = Path::new(command.get_program())
        .file_name()
        .unwrap_or(command.get_program())
        .to_string_lossy()
        .into_owned();
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| unavailable(format!("{name} を実行できません: {error}")))?;
    let printed = collect(child.stdout.take());
    let complained = collect(child.stderr.take());
    let mut stdin = child.stdin.take();
    let input = input.to_owned();
    thread::spawn(move || stdin.as_mut().map(|stdin| stdin.write_all(&input)));

    let deadline = Instant::now() + limit;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => thread::sleep(LOOK_INTERVAL),
            Ok(None) => {
                stop(&mut child);
                return Err(Error::new(
                    ErrorCode::Timeout,
                    format!("{name} が {} 秒以内に終わりませんでした", limit.as_secs()),
                ));
            }
            Err(error) => return Err(unavailable(format!("{name}: {error}"))),
        }
    };
    let taken = |bytes: mpsc::Receiver<Vec<u8>>| {
        bytes
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| unavailable(format!("{name} の出力を読み切れませんでした")))
    };
    let printed = taken(printed)?;
    if !status.success() {
        let said = [taken(complained)?, printed].concat();
        let said = String::from_utf8_lossy(&said);
        let reason: String = said.trim().chars().take(MAX_REASON_CHARS).collect();
        return Err(unavailable(format!(
            "{name} が失敗しました（{status}）: {reason}"
        )));
    }
    if printed.len() as u64 > MAX_OUTPUT {
        return Err(Error::new(
            ErrorCode::TooLarge,
            format!("{name} の出力が大きすぎます"),
        ));
    }
    Ok(printed)
}

fn collect(stream: Option<impl Read + Send + 'static>) -> mpsc::Receiver<Vec<u8>> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut stream) = stream {
            let kept = stream.by_ref().take(MAX_OUTPUT + 1).read_to_end(&mut bytes);
            let _ = kept.and_then(|_| std::io::copy(&mut stream, &mut std::io::sink()));
        }
        let _ = sender.send(bytes);
    });
    receiver
}

fn stop(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shell(script: &str) -> Command {
        let mut shell = Command::new("/bin/sh");
        shell.args(["-c", script]);
        shell
    }

    const LIMIT: Duration = Duration::from_secs(20);

    #[test]
    fn a_tool_gets_its_input_and_gives_its_output() {
        let given = vec![b'x'; 300_000];
        let printed = output_given(&mut shell("cat"), &given, LIMIT).unwrap();
        assert_eq!(printed, given);
    }

    #[test]
    fn a_failure_carries_what_the_tool_said() {
        let error = output(&mut shell("echo no device >&2; exit 3"), LIMIT).unwrap_err();
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert!(error.message.contains("no device"), "{error}");
        let mut none = Command::new("/nowhere/simctl");
        assert!(
            output(&mut none, LIMIT)
                .unwrap_err()
                .message
                .contains("simctl")
        );
    }

    #[test]
    fn a_tool_that_hangs_is_stopped() {
        let started = Instant::now();
        let error = output(&mut shell("exec sleep 30"), Duration::from_millis(200)).unwrap_err();
        assert_eq!(error.code, ErrorCode::Timeout);
        assert!(started.elapsed() < Duration::from_secs(10));
    }
}
