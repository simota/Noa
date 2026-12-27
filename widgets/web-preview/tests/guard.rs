use std::fs;
use std::io::{self, BufRead, BufReader, PipeReader, PipeWriter, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tempfile::TempDir;
use web_preview::browser::chrome::ChromeLauncher;
use web_preview::browser::{CdpSignal, Launched, Launcher};
use web_preview::error::ErrorCode;
use web_preview::paths::{Lease, private_dir};

const CONTROL: &str = env!("CARGO_BIN_EXE_web-preview-control");
const HOST_STATE: &str = "NOA_WEB_PREVIEW_TEST_HOST_STATE";
const GONE_LIMIT: Duration = Duration::from_secs(8);
const LONG: Duration = Duration::from_secs(30);
const WITH_A_CHILD: &str = r#"
sleep 300 &
echo "$PPID $$ $!" > "$HERE/pids.new"
mv "$HERE/pids.new" "$HERE/pids"
"#;
const ANSWER_VERSION: &str = r#"
IFS= read -r -d '' request <&3
printf '{"id":1,"result":{"product":"Script/1.0"}}\0' >&4
"#;

fn script(directory: &Path, body: &str) -> PathBuf {
    let path = directory.join("browser");
    let here = directory.display();
    fs::write(&path, format!("#!/bin/bash\nHERE='{here}'\n{body}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn wait_until(limit: Duration, what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + limit;
    while !done() {
        assert!(Instant::now() < deadline, "not within {limit:?}: {what}");
        thread::sleep(Duration::from_millis(20));
    }
}

fn signal(pid: i32, signal: i32) -> bool {
    // SAFETY: kill accesses no memory of this process; every pid is one a test started.
    unsafe { libc::kill(pid, signal) == 0 }
}

fn pids(directory: &Path) -> [i32; 3] {
    let file = directory.join("pids");
    wait_until(LONG, "the script has started", || file.exists());
    let text = fs::read_to_string(file).unwrap();
    let pids: Vec<i32> = text
        .split_whitespace()
        .map(|pid| pid.parse().unwrap())
        .collect();
    pids.try_into().unwrap()
}

fn assert_gone(pids: &[i32], profile: &Path) {
    wait_until(GONE_LIMIT, "the processes and the profile are gone", || {
        !pids.iter().any(|pid| signal(*pid, 0))
            && !profile.exists()
            && !profile.with_extension("lock").exists()
    });
}

fn above_low_numbers(fd: impl Into<OwnedFd>) -> OwnedFd {
    let fd = fd.into();
    // SAFETY: fcntl accesses no memory of this process; the assertion keeps -1 out.
    unsafe {
        let moved = libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 5);
        assert!(moved >= 5);
        OwnedFd::from_raw_fd(moved)
    }
}

fn no_other_test_forks() -> MutexGuard<'static, ()> {
    static FORKING: Mutex<()> = Mutex::new(());
    FORKING.lock().unwrap_or_else(PoisonError::into_inner)
}

fn fill(pipe: &mut PipeWriter) -> usize {
    let set_flags = |flags: libc::c_int| {
        // SAFETY: fcntl with F_SETFL accesses no memory of this process.
        assert_eq!(
            unsafe { libc::fcntl(pipe.as_raw_fd(), libc::F_SETFL, flags) },
            0
        );
    };
    set_flags(libc::O_NONBLOCK);
    let filled = std::iter::repeat_with(|| (&*pipe).write(b" "))
        .take_while(Result::is_ok)
        .count();
    set_flags(0);
    filled
}

fn child_of(parent: u32) -> Option<i32> {
    let _alone = no_other_test_forks();
    let found = Command::new("pgrep")
        .args(["-P", &parent.to_string()])
        .output()
        .unwrap();
    String::from_utf8(found.stdout).unwrap().trim().parse().ok()
}

const INHERITED_BY_THE_GUARD: i32 = 200;

struct Guarded {
    directory: TempDir,
    profile: PathBuf,
    guard: Child,
    lifetime: PipeWriter,
    reports: BufReader<PipeReader>,
    to_browser: PipeWriter,
    from_browser: PipeReader,
}

impl Guarded {
    fn start(body: &str) -> Guarded {
        Guarded::reporting_to(io::pipe().unwrap(), body)
    }

    fn reporting_to((reports, guard_reports): (PipeReader, PipeWriter), body: &str) -> Guarded {
        let _alone = no_other_test_forks();
        let directory = tempfile::tempdir().unwrap();
        let browser = script(directory.path(), body);
        let profile = directory.path().join("profile-1");
        private_dir(&profile).unwrap();
        fs::write(profile.join("Cookies"), "x").unwrap();
        let (guard_lifetime, lifetime) = io::pipe().unwrap();
        let (browser_input, to_browser) = io::pipe().unwrap();
        let (from_browser, browser_output) = io::pipe().unwrap();
        let browser_input = above_low_numbers(browser_input);
        let browser_output = above_low_numbers(browser_output);
        let ends = [browser_input.as_raw_fd(), browser_output.as_raw_fd()];
        let unrelated = fs::File::open("/dev/null").unwrap();
        let mut command = Command::new(CONTROL);
        command
            .arg("guard")
            .arg(&profile)
            .args(ends.map(|end| end.to_string()))
            .arg(&browser)
            .env("NOA_SECRET", "secret")
            .stdin(guard_lifetime)
            .stdout(guard_reports);
        // SAFETY: fcntl and dup2 are async-signal-safe, and the pipes and the file stay open
        // until the spawn returns.
        unsafe {
            command.pre_exec(move || {
                if libc::dup2(unrelated.as_raw_fd(), INHERITED_BY_THE_GUARD) == -1 {
                    return Err(io::Error::last_os_error());
                }
                for end in ends {
                    if libc::fcntl(end, libc::F_SETFD, 0) == -1 {
                        return Err(io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
        Guarded {
            guard: command.spawn().unwrap(),
            directory,
            profile,
            lifetime,
            reports: BufReader::new(reports),
            to_browser,
            from_browser,
        }
    }

    fn report(&mut self) -> Value {
        let mut line = String::new();
        self.reports.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }
}

#[test]
fn killing_the_holder_of_the_lifetime_pipe_ends_everything() {
    let mut guarded = Guarded::start(&format!("trap '' TERM\n{WITH_A_CHILD}\nwait"));
    let [guard, browser, child] = pids(guarded.directory.path());
    assert_eq!(guard as u32, guarded.guard.id());
    assert_eq!(
        guarded.report(),
        json!({"event": "started", "pid": browser})
    );
    let alone = no_other_test_forks();
    let mut holder = Command::new("/bin/sleep")
        .arg("300")
        .stdout(guarded.lifetime)
        .spawn()
        .unwrap();
    drop(alone);
    thread::sleep(Duration::from_millis(300));
    assert!(signal(browser, 0) && signal(child, 0));
    holder.kill().unwrap();
    holder.wait().unwrap();
    assert_gone(&[browser, child], &guarded.profile);
    assert!(guarded.guard.wait().unwrap().success());
    drop((guarded.to_browser, guarded.from_browser));
}

#[test]
fn a_guard_killed_before_its_report_is_out_starts_no_browser() {
    let (mut reports, mut guard_reports) = io::pipe().unwrap();
    let filled = fill(&mut guard_reports);
    let mut guarded = Guarded::reporting_to(
        (reports.try_clone().unwrap(), guard_reports),
        &format!("trap '' TERM\n{WITH_A_CHILD}\nwait"),
    );
    let mut browser = None;
    wait_until(LONG, "the guard has a child", || {
        browser = child_of(guarded.guard.id());
        browser.is_some()
    });
    let browser = browser.unwrap();
    thread::sleep(Duration::from_millis(300));
    guarded.guard.kill().unwrap();
    guarded.guard.wait().unwrap();
    reports.read_exact(&mut vec![0; filled]).unwrap();
    assert_eq!(
        guarded.report(),
        json!({"event": "started", "pid": browser})
    );
    wait_until(GONE_LIMIT, "the browser is gone", || !signal(browser, 0));
    assert!(!guarded.directory.path().join("pids").exists());
}

#[test]
fn the_exit_report_carries_the_code_and_the_rest_of_the_group_ends() {
    let mut guarded = Guarded::start(&format!(
        "{WITH_A_CHILD}\ntrap 'exit 7' TERM\nkill -TERM $$\nexit 1"
    ));
    let [_, browser, child] = pids(guarded.directory.path());
    assert_eq!(guarded.report()["event"], "started");
    assert_eq!(guarded.report(), json!({"event": "exited", "code": 7}));
    assert_gone(&[browser, child], &guarded.profile);
    assert!(guarded.guard.wait().unwrap().success());
}

#[test]
fn the_browser_reads_fd_3_and_writes_fd_4_until_it_exits() {
    let mut guarded = Guarded::start(
        r#"IFS= read -r -d '' message <&3
        printf '%s|%s|%s\0' "$message" "${NOA_SECRET-unset}" "${PATH:+path}" >&4"#,
    );
    guarded.to_browser.write_all(b"hello\0").unwrap();
    let mut answer = Vec::new();
    guarded.from_browser.read_to_end(&mut answer).unwrap();
    assert_eq!(answer, b"hello|unset|path\0");
    assert!(guarded.guard.wait().unwrap().success());
}

const LIST_DESCRIPTORS: &str = r#"
found=
for fd in {0..254}; do
    [ -e /dev/fd/$fd ] && found="$found$fd "
done
echo "$found" > "$HERE/descriptors"
"#;

fn descriptors(directory: &Path) -> String {
    fs::read_to_string(directory.join("descriptors")).unwrap()
}

#[test]
fn the_browser_has_no_descriptor_besides_its_standard_ones_and_the_two_pipes() {
    let mut guarded = Guarded::start(LIST_DESCRIPTORS);
    assert!(guarded.guard.wait().unwrap().success());
    assert_eq!(descriptors(guarded.directory.path()), "0 1 2 3 4 \n");

    let directory = tempfile::tempdir().unwrap();
    let mut launched = launch(
        directory.path(),
        &format!("{LIST_DESCRIPTORS}\n{ANSWER_VERSION}"),
    )
    .unwrap();
    launched.process.stop().unwrap();
    assert_eq!(descriptors(directory.path()), "0 1 2 3 4 \n");
}

#[test]
fn only_sigterm_ends_the_guard_early() {
    let mut guarded = Guarded::start(&format!("trap '' TERM\n{WITH_A_CHILD}\nwait"));
    let [guard, browser, child] = pids(guarded.directory.path());
    let lock = guarded.profile.with_extension("lock");
    assert!(Lease::try_acquire(&lock).unwrap().is_none());
    assert!(signal(guard, libc::SIGINT) && signal(guard, libc::SIGHUP));
    thread::sleep(Duration::from_millis(500));
    assert_eq!(guarded.guard.try_wait().unwrap(), None);
    assert!(signal(browser, 0) && signal(child, 0));
    assert!(signal(guard, libc::SIGTERM));
    assert_gone(&[browser, child], &guarded.profile);
    assert_eq!(guarded.report()["event"], "started");
    assert_eq!(guarded.report(), json!({"event": "exited", "signal": 9}));
    assert!(guarded.guard.wait().unwrap().success());
}

#[test]
fn a_guard_without_its_pipes_starts_and_deletes_nothing() {
    let directory = tempfile::tempdir().unwrap();
    let browser = script(directory.path(), "touch \"$HERE/started\"");
    let profile = directory.path().join("profile-1");
    private_dir(&profile).unwrap();
    let (profile_name, browser) = (profile.to_str().unwrap(), browser.to_str().unwrap());
    for arguments in [
        vec![],
        vec![profile_name, browser],
        vec![profile_name, "200", "201", browser],
        vec![profile_name, "0", "1", browser],
        vec![profile_name, "-1", "x", browser],
    ] {
        let _alone = no_other_test_forks();
        let output = Command::new(CONTROL)
            .arg("guard")
            .args(arguments)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(!output.stderr.is_empty());
    }
    assert!(profile.exists());
    assert!(!directory.path().join("started").exists());
}

fn launch(directory: &Path, body: &str) -> web_preview::error::Result<Launched> {
    let browser = script(directory, body);
    let _alone = no_other_test_forks();
    ChromeLauncher::new(CONTROL.into(), directory.join("state")).launch(Some(&browser))
}

fn profile_of(directory: &Path, pid: u32) -> PathBuf {
    directory.join(format!("state/profile-{pid}"))
}

#[test]
fn stop_waits_until_a_stubborn_browser_and_its_profile_are_gone() {
    let directory = tempfile::tempdir().unwrap();
    let mut launched = launch(
        directory.path(),
        &format!("trap '' TERM\n{WITH_A_CHILD}\n{ANSWER_VERSION}\nwait"),
    )
    .unwrap();
    assert_eq!(launched.product, "Script/1.0");
    assert_eq!(launched.process.exited(), None);
    let pids = pids(directory.path());
    let profile = profile_of(directory.path(), std::process::id());
    assert!(profile.exists());
    launched.process.stop().unwrap();
    assert!(!pids.iter().any(|pid| signal(*pid, 0)));
    assert!(!profile.exists());
    launched.process.stop().unwrap();
}

#[test]
fn a_crash_names_the_exit_and_the_last_line_of_stderr() {
    let directory = tempfile::tempdir().unwrap();
    let mut launched = launch(
        directory.path(),
        &format!("{ANSWER_VERSION}\necho first >&2\necho cause >&2\nexit 9"),
    )
    .unwrap();
    assert!(matches!(
        launched.cdp.next(LONG),
        Some(CdpSignal::Closed { .. })
    ));
    assert_eq!(
        launched.process.exited().as_deref(),
        Some("ブラウザが終了しました（終了コード 9）: cause")
    );
    let again = launch(directory.path(), ANSWER_VERSION).unwrap();
    assert_eq!(again.product, "Script/1.0");
}

#[test]
fn a_browser_that_does_not_start_is_an_error_with_its_cause() {
    let directory = tempfile::tempdir().unwrap();
    let error = launch(directory.path(), "echo 'no display' >&2\nexit 3")
        .err()
        .unwrap();
    assert_eq!(error.code, ErrorCode::BrowserCrashed);
    assert_eq!(
        error.message,
        "ブラウザを起動できません（終了コード 3）: no display"
    );
    assert!(!profile_of(directory.path(), std::process::id()).exists());

    let not_a_program = directory.path().join("browser");
    fs::write(&not_a_program, "#!/nonexistent/interpreter\n").unwrap();
    let _alone = no_other_test_forks();
    let error = ChromeLauncher::new(CONTROL.into(), directory.path().join("state"))
        .launch(Some(&not_a_program))
        .err()
        .unwrap();
    assert_eq!(error.code, ErrorCode::BrowserCrashed);
    assert!(error.message.contains("No such file"), "{error}");
    assert!(!profile_of(directory.path(), std::process::id()).exists());
}

#[test]
fn killing_the_guard_ends_the_browser_and_its_profile() {
    let directory = tempfile::tempdir().unwrap();
    let mut launched = launch(
        directory.path(),
        &format!("trap '' TERM\n{WITH_A_CHILD}\n{ANSWER_VERSION}\nwait"),
    )
    .unwrap();
    let [guard, browser, child] = pids(directory.path());
    assert!(signal(guard, libc::SIGKILL));
    assert!(matches!(
        launched.cdp.next(LONG),
        Some(CdpSignal::Closed { .. })
    ));
    let reason = launched.process.exited().unwrap();
    assert!(reason.contains("監視プロセス"), "{reason}");
    assert_gone(
        &[guard, browser, child],
        &profile_of(directory.path(), std::process::id()),
    );
    launched.process.stop().unwrap();
}

#[test]
fn a_restart_after_the_guard_was_killed_waits_until_the_old_browser_is_gone() {
    let directory = tempfile::tempdir().unwrap();
    let browser = script(
        directory.path(),
        &format!(
            r#"if mkdir "$HERE/first" 2>/dev/null; then
            trap '' TERM
            {WITH_A_CHILD}
            {ANSWER_VERSION}
            wait
            exit
            fi
            read -r _ old < "$HERE/pids"
            kill -0 $old 2>/dev/null && found=overlap || found=alone
            IFS= read -r -d '' request <&3
            printf '{{"id":1,"result":{{"product":"%s"}}}}\0' "$found" >&4"#
        ),
    );
    let _alone = no_other_test_forks();
    let mut launcher = ChromeLauncher::new(CONTROL.into(), directory.path().join("state"));
    let mut first = launcher.launch(Some(&browser)).unwrap();
    let [guard, ..] = pids(directory.path());
    assert!(signal(guard, libc::SIGKILL));
    assert!(matches!(
        first.cdp.next(LONG),
        Some(CdpSignal::Closed { .. })
    ));
    assert!(first.process.exited().is_some());
    drop(first);
    let second = launcher.launch(Some(&browser)).unwrap();
    assert_eq!(second.product, "alone");
}

#[test]
fn killing_the_host_ends_the_browser_and_its_profile() {
    if let Some(directory) = std::env::var_os(HOST_STATE) {
        let _launched = launch(
            Path::new(&directory),
            &format!("trap '' TERM\n{WITH_A_CHILD}\n{ANSWER_VERSION}\nwait"),
        )
        .unwrap();
        thread::sleep(LONG);
        return;
    }
    let directory = tempfile::tempdir().unwrap();
    let alone = no_other_test_forks();
    let mut host = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "killing_the_host_ends_the_browser_and_its_profile",
        ])
        .env(HOST_STATE, directory.path())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    drop(alone);
    let pids = pids(directory.path());
    let profile = profile_of(directory.path(), host.id());
    assert!(profile.exists());
    host.kill().unwrap();
    host.wait().unwrap();
    assert_gone(&pids, &profile);
}
