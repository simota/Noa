//! Program Resume Protocol (rev 0.6, OSC 7577): a program in a pane tells
//! the terminal the command that brings it back, and session restore runs
//! that command in the restored pane.

use std::sync::OnceLock;

use noa_grid::{ProgramResumeAction, ProgramResumeReport};
use sha2::{Digest, Sha256};

/// Program Resume Protocol rev 0.6: "The window SHOULD be 60 seconds."
/// A report whose `time` is further than this from the clock is ignored.
const TIME_WINDOW_SECS: u64 = 60;

/// The longest line typed into a restored shell. It arrives before the
/// shell reads, while the tty is still line-buffered, and macOS keeps at
/// most 1024 bytes of such a line (`MAX_CANON`) and drops its newline.
const RESUME_LINE_MAX: usize = 1000;

const TOKEN_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// The token every pane's child gets in `OSC7577_TOKEN`: random, and new
/// each time Noa starts.
pub(crate) fn token() -> &'static str {
    static TOKEN: OnceLock<String> = OnceLock::new();
    TOKEN.get_or_init(|| {
        (0..32)
            .map(|_| char::from(TOKEN_ALPHABET[usize::from(rand::random::<u8>() & 63)]))
            .collect()
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ResumeCommand {
    pub(crate) pid: u32,
    /// The owner's start time (seconds), so a later process that reuses
    /// `pid` is not taken for it.
    pub(crate) owner_start: u64,
    pub(crate) argv: Vec<String>,
    pub(crate) cwd: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ResumeUpdate {
    Set(ResumeCommand),
    Clear { pid: u32 },
}

/// The report's update when its MAC is `SHA-256(signed ":" token)` and its
/// time lies within [`TIME_WINDOW_SECS`] of `now_secs`.
pub(crate) fn authenticate(
    report: ProgramResumeReport,
    token: &str,
    now_secs: u64,
) -> Option<ResumeUpdate> {
    if report.time.abs_diff(now_secs) > TIME_WINDOW_SECS {
        return None;
    }
    let mut hasher = Sha256::new();
    hasher.update(report.signed.as_bytes());
    hasher.update(b":");
    hasher.update(token.as_bytes());
    let expected: String = hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let differing = expected
        .bytes()
        .zip(report.mac.bytes())
        .fold(0u8, |acc, (a, b)| acc | (a ^ b));
    if differing != 0 {
        return None;
    }
    Some(match report.action {
        ProgramResumeAction::Set { argv, cwd } => ResumeUpdate::Set(ResumeCommand {
            pid: report.pid,
            owner_start: 0,
            argv,
            cwd,
        }),
        ProgramResumeAction::Clear => ResumeUpdate::Clear { pid: report.pid },
    })
}

/// The pane's record after `update`: a `clear` removes only the record its
/// own process set.
pub(crate) fn apply(current: Option<ResumeCommand>, update: ResumeUpdate) -> Option<ResumeCommand> {
    match update {
        ResumeUpdate::Set(command) => Some(command),
        ResumeUpdate::Clear { pid } => current.filter(|command| command.pid != pid),
    }
}

/// The pane's record after `reports`, each authenticated and applied in
/// turn. One that fails authentication changes nothing, and so does a
/// command whose process `owner_start` does not place in the pane.
pub(crate) fn apply_reports(
    mut current: Option<ResumeCommand>,
    reports: Vec<ProgramResumeReport>,
    token: &str,
    now_secs: u64,
    owner_start: impl Fn(u32) -> Option<u64>,
) -> Option<ResumeCommand> {
    for report in reports {
        let update = match authenticate(report, token, now_secs) {
            Some(ResumeUpdate::Set(mut command)) => match owner_start(command.pid) {
                Some(start) => {
                    command.owner_start = start;
                    ResumeUpdate::Set(command)
                }
                None => {
                    log::debug!("program resume: dropped a report from outside the pane");
                    continue;
                }
            },
            Some(clear) => clear,
            None => {
                log::debug!("program resume: dropped a report that failed authentication");
                continue;
            }
        };
        current = apply(current, update);
    }
    current
}

/// `pid`'s start time when it is the pane's child `pane_child` or runs
/// under it.
pub(crate) fn owner_start_in_pane(
    procs: &[noa_pty::ProcRecord],
    pid: u32,
    pane_child: u32,
) -> Option<u64> {
    let find = |pid: u32| {
        procs
            .iter()
            .find(|record| u32::try_from(record.pid) == Ok(pid))
    };
    let owner = find(pid)?;
    let mut current = owner;
    for _ in 0..procs.len() {
        if u32::try_from(current.pid) == Ok(pane_child) {
            return Some(owner.start_tvsec);
        }
        current = find(current.ppid)?;
    }
    None
}

/// Whether the process that set a record still runs: the same pid with the
/// same start time. One that has exited left its program, so there is
/// nothing to resume.
pub(crate) fn owner_still_runs(procs: &[noa_pty::ProcRecord], command: &ResumeCommand) -> bool {
    procs.iter().any(|record| {
        u32::try_from(record.pid) == Ok(command.pid) && record.start_tvsec == command.owner_start
    })
}

pub(crate) fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// The line typed into a restored pane's shell: the command as argv words,
/// after a `cd` when the program ran somewhere else than the pane's shell.
/// `None` when the program's directory no longer exists (Program Resume
/// Protocol rev 0.6: such a record SHOULD NOT be resumed), or when the line
/// is longer than [`RESUME_LINE_MAX`].
pub(crate) fn command_line(
    argv: &[String],
    cwd: Option<&str>,
    pane_cwd: Option<&str>,
) -> Option<String> {
    let words = argv
        .iter()
        .enumerate()
        .map(|(index, word)| shell_word(word, index == 0))
        .collect::<Vec<_>>()
        .join(" ");
    let line = match cwd {
        Some(cwd) if !std::path::Path::new(cwd).is_dir() => return None,
        Some(cwd) if Some(cwd) != pane_cwd => {
            format!("cd {} && {words}", shell_word(cwd, false))
        }
        _ => words,
    };
    (line.len() <= RESUME_LINE_MAX).then_some(line)
}

/// `word` as one literal shell word. The program is always quoted, so a
/// name that is a reserved word (`if`, zsh's `time`) or looks like an
/// assignment (`A=1`) still runs as a command; any word with `=` is quoted
/// against zsh's `=cmd` expansion.
fn shell_word(word: &str, program: bool) -> String {
    let plain = !word.is_empty()
        && word.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'-' | b'_' | b'.' | b'/' | b':' | b'@' | b'%' | b'+' | b','
                )
        });
    if plain && !program {
        return word.to_string();
    }
    format!("'{}'", word.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signed_report(signed: &str, token: &str, time: u64) -> ProgramResumeReport {
        let mut hasher = Sha256::new();
        hasher.update(format!("{signed}:{token}").as_bytes());
        let mac = hasher
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        ProgramResumeReport {
            signed: signed.to_string(),
            mac,
            pid: 42,
            time,
            action: ProgramResumeAction::Set {
                argv: vec!["claude".to_string()],
                cwd: None,
            },
        }
    }

    const TOKEN: &str = "abcdefghijklmnopqrstuv";

    #[test]
    fn a_report_signed_with_the_token_in_time_is_accepted() {
        let report = signed_report("pid=42:time=1000:argv=Y2xhdWRl", TOKEN, 1000);
        assert_eq!(
            authenticate(report, TOKEN, 1060),
            Some(ResumeUpdate::Set(ResumeCommand {
                pid: 42,
                owner_start: 0,
                argv: vec!["claude".to_string()],
                cwd: None,
            }))
        );
    }

    #[test]
    fn a_report_signed_with_another_token_is_refused() {
        let report = signed_report(
            "pid=42:time=1000:argv=Y2xhdWRl",
            "another-token-0123456789",
            1000,
        );
        assert_eq!(authenticate(report, TOKEN, 1000), None);
    }

    #[test]
    fn a_report_whose_signed_text_was_altered_is_refused() {
        let mut report = signed_report("pid=42:time=1000:argv=Y2xhdWRl", TOKEN, 1000);
        report.signed = "pid=42:time=1000:argv=cm0=".to_string();
        assert_eq!(authenticate(report, TOKEN, 1000), None);
    }

    #[test]
    fn a_report_outside_the_time_window_is_refused() {
        let report = signed_report("pid=42:time=1000:argv=Y2xhdWRl", TOKEN, 1000);
        assert_eq!(authenticate(report.clone(), TOKEN, 1061), None);
        assert_eq!(authenticate(report, TOKEN, 939), None);
    }

    #[test]
    fn a_report_from_the_claude_code_hook_authenticates_through_the_terminal() {
        let hook_output = b"\x1b]777;noa-resume;pid=4411:time=1795543200:argv=Y2xhdWRl,LS1yZXN1bWU=,YmZkYTkzODktOGIxOC00ODY3LTg5Y2YtNDhiMDEwOWQyYjgy:cwd=L1VzZXJzL21lL3Byb2plY3Q=:mac=282cad482cba29d9c5e72d36f096a4990c84eba92fb48641ad0c2d541149a2e4\x1b\\";
        let mut terminal = noa_grid::Terminal::new(noa_core::GridSize::new(80, 24));
        noa_vt::Stream::new().feed(hook_output, &mut terminal);
        let report = terminal
            .take_pending_program_resumes()
            .pop()
            .expect("the terminal parses the report");
        assert_eq!(
            authenticate(report, TOKEN, 1_795_543_200),
            Some(ResumeUpdate::Set(ResumeCommand {
                pid: 4411,
                owner_start: 0,
                argv: vec![
                    "claude".to_string(),
                    "--resume".to_string(),
                    "bfda9389-8b18-4867-89cf-48b0109d2b82".to_string(),
                ],
                cwd: Some("/Users/me/project".to_string()),
            }))
        );
    }

    #[test]
    fn the_claude_code_hooks_session_end_report_drops_its_record() {
        let hook_output = b"\x1b]777;noa-resume;pid=4411:time=1795543200:clear=1:mac=c12882dc4d05dc2b51e793fac092981c222b20d04f48b6702ef00cd5c9898456\x1b\\";
        let mut terminal = noa_grid::Terminal::new(noa_core::GridSize::new(80, 24));
        noa_vt::Stream::new().feed(hook_output, &mut terminal);
        let record = ResumeCommand {
            pid: 4411,
            owner_start: 1,
            argv: vec!["claude".to_string()],
            cwd: None,
        };
        let reports = terminal.take_pending_program_resumes();
        assert_eq!(reports.len(), 1);
        assert_eq!(
            apply_reports(Some(record), reports, TOKEN, 1_795_543_200, |_| None),
            None
        );
    }

    #[test]
    fn the_token_has_the_protocols_length_and_alphabet() {
        let token = token();
        assert!((22..=64).contains(&token.len()));
        assert!(token.bytes().all(|b| TOKEN_ALPHABET.contains(&b)));
        assert_eq!(token, super::token());
    }

    #[test]
    fn a_forged_or_foreign_report_after_a_valid_one_in_a_batch_keeps_the_record() {
        let set = signed_report("pid=42:time=1000:argv=Y2xhdWRl", TOKEN, 1000);
        let mut forged = signed_report(
            "pid=42:time=1000:argv=cm0=",
            "another-token-0123456789",
            1000,
        );
        forged.action = ProgramResumeAction::Clear;
        let mut foreign_clear = signed_report("pid=7:time=1000:clear=1", TOKEN, 1000);
        foreign_clear.pid = 7;
        foreign_clear.action = ProgramResumeAction::Clear;
        let record = apply_reports(None, vec![set, forged, foreign_clear], TOKEN, 1000, |_| {
            Some(1)
        });
        assert_eq!(record.map(|record| record.pid), Some(42));
    }

    #[test]
    fn a_clear_removes_only_the_record_of_its_own_process() {
        let record = ResumeCommand {
            pid: 42,
            owner_start: 0,
            argv: vec!["claude".to_string()],
            cwd: None,
        };
        assert_eq!(
            apply(Some(record.clone()), ResumeUpdate::Clear { pid: 7 }),
            Some(record.clone())
        );
        assert_eq!(apply(Some(record), ResumeUpdate::Clear { pid: 42 }), None);
    }

    fn proc(pid: i32, ppid: u32, start_tvsec: u64) -> noa_pty::ProcRecord {
        noa_pty::ProcRecord {
            pid,
            ppid,
            pgid: ppid,
            start_tvsec,
        }
    }

    #[test]
    fn a_live_process_outside_the_pane_does_not_keep_a_record() {
        let procs = [
            proc(1, 0, 1),
            proc(100, 1, 10),
            proc(200, 100, 20),
            proc(300, 1, 30),
        ];
        assert_eq!(owner_start_in_pane(&procs, 300, 100), None);
        assert_eq!(owner_start_in_pane(&procs, 200, 100), Some(20));
        assert_eq!(owner_start_in_pane(&procs, 100, 100), Some(10));
        let report = signed_report("pid=300:time=1000:argv=Y2xhdWRl", TOKEN, 1000);
        let mut report = report;
        report.pid = 300;
        let record = apply_reports(None, vec![report], TOKEN, 1000, |pid| {
            owner_start_in_pane(&procs, pid, 100)
        });
        assert_eq!(record, None);
    }

    #[test]
    fn a_process_that_reuses_the_owners_pid_does_not_keep_the_record() {
        let record = ResumeCommand {
            pid: 200,
            owner_start: 20,
            argv: vec!["claude".to_string()],
            cwd: None,
        };
        assert!(owner_still_runs(&[proc(200, 100, 20)], &record));
        assert!(!owner_still_runs(&[proc(200, 1, 99)], &record));
        assert!(!owner_still_runs(&[], &record));
    }

    #[test]
    fn the_process_table_places_a_child_under_its_parent() {
        let mut child = std::process::Command::new("sleep")
            .arg("5")
            .spawn()
            .unwrap();
        let snapshot = noa_pty::ProcSnapshot::capture();
        let start = owner_start_in_pane(&snapshot.procs, child.id(), std::process::id());
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(start.is_some(), "{} processes listed", snapshot.procs.len());
    }

    /// What a shell that starts reading a second after spawn receives of a
    /// line typed into its pty at once, as session restore types it.
    fn line_received_by_a_starting_shell(line: &str) -> String {
        let pty = noa_pty::Pty::spawn(noa_pty::PtyConfig {
            command: Some(vec![
                "/bin/sh".to_string(),
                "-c".to_string(),
                "sleep 1; IFS= read -r line; printf 'GOT[%s]\\n' \"$line\"".to_string(),
            ]),
            ..noa_pty::PtyConfig::default()
        })
        .expect("spawn");
        let writer = pty.writer();
        writer.write(format!("{line}\r").as_bytes()).expect("write");
        writer.flush().expect("flush");
        let mut collected = Vec::new();
        loop {
            match pty
                .event_rx()
                .recv_timeout(std::time::Duration::from_secs(5))
            {
                Ok(noa_pty::PtyEvent::Data(chunk)) => collected.extend_from_slice(&chunk),
                Ok(noa_pty::PtyEvent::Exit(_)) | Err(_) => break,
                Ok(noa_pty::PtyEvent::Error(err)) => panic!("pty error: {err}"),
            }
        }
        let text = String::from_utf8_lossy(&collected).into_owned();
        let start = text.rfind("GOT[").map(|at| at + 4).unwrap_or(text.len());
        let end = text[start..]
            .find("]\r\n")
            .map_or(text.len(), |at| start + at);
        text[start..end].to_string()
    }

    #[test]
    fn a_resume_line_reaches_a_starting_shell_whole_or_is_not_typed() {
        let longest = RESUME_LINE_MAX - "'prog' ".len();
        for length in [64, longest, longest + 1, 1500] {
            let argv = vec!["prog".to_string(), "a".repeat(length)];
            if let Some(line) = command_line(&argv, None, None) {
                assert_eq!(line_received_by_a_starting_shell(&line), line, "{length}");
            }
        }
        let longest_argv = vec!["prog".to_string(), "a".repeat(longest)];
        assert!(command_line(&longest_argv, None, None).is_some());
    }

    fn run_in_sh(argv: &[&str]) -> std::process::Output {
        let argv: Vec<String> = argv.iter().map(|word| word.to_string()).collect();
        let line = command_line(&argv, None, None).unwrap();
        std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(line)
            .output()
            .unwrap()
    }

    #[test]
    fn a_reserved_word_as_program_runs_as_a_command_not_as_shell_syntax() {
        let reserved = run_in_sh(&["if", "true"]);
        assert_eq!(reserved.status.code(), Some(127), "{reserved:?}");
    }

    #[test]
    fn an_assignment_shaped_program_runs_as_a_command_not_as_an_assignment() {
        let assigned = run_in_sh(&["NOA_RESUME_TEST=1", "printf", "ran"]);
        assert_eq!(assigned.status.code(), Some(127), "{assigned:?}");
        assert!(assigned.stdout.is_empty(), "{assigned:?}");
    }

    #[test]
    fn a_word_with_an_equals_sign_is_quoted() {
        let argv = vec!["prog".to_string(), "=x".to_string()];
        let line = command_line(&argv, None, None).unwrap();
        assert!(line.ends_with(" '=x'"), "{line}");
    }

    #[test]
    fn the_command_line_quotes_each_word_and_enters_the_programs_directory() {
        let argv = vec![
            "claude".to_string(),
            "--resume".to_string(),
            "it's".to_string(),
        ];
        let dir = std::env::temp_dir();
        let dir = dir.to_str().unwrap();
        assert_eq!(
            command_line(&argv, Some(dir), Some(dir)).as_deref(),
            Some("'claude' --resume 'it'\\''s'")
        );
        assert_eq!(
            command_line(&argv, Some(dir), Some("/")),
            Some(format!(
                "cd {} && 'claude' --resume 'it'\\''s'",
                crate::clipboard::shell_escape(dir)
            ))
        );
        assert_eq!(
            command_line(&argv, None, Some("/")).as_deref(),
            Some("'claude' --resume 'it'\\''s'")
        );
        assert_eq!(
            command_line(&argv, Some("/no/such/directory/noa"), None),
            None
        );
    }
}
