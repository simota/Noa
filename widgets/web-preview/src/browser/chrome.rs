use std::ffi::OsString;
use std::fs;
use std::io::{self, BufRead, BufReader, PipeReader, PipeWriter, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::json;

use super::find::{self, OVERRIDE_VARIABLE};
use super::guard::{self, BROWSER_OUTPUT, Group, Report};
use super::pipe::{Connection, PipeCdp};
use super::{BrowserProcess, Cdp, Launched, Launcher};
use crate::error::{Error, ErrorCode, Result};
use crate::limits::STOP_GRACE;
use crate::model::Viewport;
use crate::paths;
use crate::redact;

const FLAGS: &[&str] = &[
    "--headless=new",
    "--remote-debugging-pipe",
    "--no-first-run",
    "--no-default-browser-check",
    "--disable-breakpad",
    "--disable-extensions",
    "--disable-component-extensions-with-background-pages",
    "--disable-background-networking",
    "--disable-renderer-backgrounding",
    "--disable-sync",
    "--hide-scrollbars",
    "--mute-audio",
    "--use-mock-keychain",
    "--password-store=basic",
];
const FIRST_PAGE: &str = "about:blank";
const SETTINGS: &str = "settings.json";
const START_LIMIT: Duration = Duration::from_secs(15);
const PROFILE_RELEASE_LIMIT: Duration = Duration::from_secs(5);
const ORPHAN_LIMIT: Duration = Duration::from_secs(5);
const PREVIOUS_LIMIT: Duration = ORPHAN_LIMIT.saturating_add(PROFILE_RELEASE_LIMIT);
const STOP_LIMIT: Duration = Duration::from_secs(15);
const REPORT_DELAY: Duration = Duration::from_secs(1);
const STDERR_DELAY: Duration = Duration::from_millis(500);
const POLL: Duration = Duration::from_millis(20);
const STDERR_TAIL: usize = 4 * 1024;
const MAX_REASON_CHARS: usize = 300;

pub struct ChromeLauncher {
    guard: PathBuf,
    state: PathBuf,
    previous: Option<Arc<Progress>>,
}

impl ChromeLauncher {
    pub fn new(guard: PathBuf, state: PathBuf) -> Self {
        Self {
            guard,
            state,
            previous: None,
        }
    }

    fn wait_for_previous(&self, limit: Duration) -> Result<()> {
        match &self.previous {
            Some(previous) => previous
                .wait_for(limit, |ended| ended.finished.as_ref().map(drop))
                .ok_or_else(previous_still_runs),
            None => Ok(()),
        }
    }

    fn browser(&self, explicit: Option<&Path>) -> Result<PathBuf> {
        let env = std::env::var_os(OVERRIDE_VARIABLE);
        let saved = match (explicit, &env) {
            (None, None) => saved_browser(&self.state)?,
            _ => None,
        };
        let search = find::find(
            explicit,
            env.as_deref(),
            saved.as_deref(),
            &find::default_roots(),
        )?;
        search.browser.ok_or_else(|| {
            Error::new(
                ErrorCode::NoBrowser,
                format!("ブラウザが見つかりません\n{}", search.searched.join("\n")),
            )
        })
    }

    fn start(&self, browser: &Path, profile: &Path) -> io::Result<Started> {
        let (browser_input, input) = io::pipe()?;
        let (output, browser_output) = io::pipe()?;
        let browser_input = above_browser_numbers(browser_input.into())?;
        let browser_output = above_browser_numbers(browser_output.into())?;
        let (guard_lifetime, lifetime) = io::pipe()?;
        let (reports, guard_reports) = io::pipe()?;
        let (stderr, guard_stderr) = io::pipe()?;
        let ends = [browser_input.as_raw_fd(), browser_output.as_raw_fd()];
        let mut command = Command::new(&self.guard);
        command
            .arg(guard::COMMAND)
            .arg(profile)
            .args(ends.map(|end| end.to_string()))
            .arg(browser)
            .args(browser_arguments(profile))
            .stdin(guard_lifetime)
            .stdout(guard_reports)
            .stderr(guard_stderr)
            .process_group(0);
        // SAFETY: the closure only calls fcntl, which is async-signal-safe, on
        // descriptors that `browser_input` and `browser_output` keep open.
        unsafe { command.pre_exec(move || ends.into_iter().try_for_each(keep_at_exec)) };
        Ok(Started {
            guard: command.spawn()?,
            input,
            output,
            lifetime,
            reports,
            stderr,
        })
    }
}

fn previous_still_runs() -> Error {
    Error::new(ErrorCode::Conflict, "前のブラウザがまだ終了していません")
}

fn above_browser_numbers(fd: OwnedFd) -> io::Result<OwnedFd> {
    // SAFETY: fcntl accesses no memory of this process and returns a new descriptor or -1.
    unsafe {
        match libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, BROWSER_OUTPUT + 1) {
            -1 => Err(io::Error::last_os_error()),
            moved => Ok(OwnedFd::from_raw_fd(moved)),
        }
    }
}

fn keep_at_exec(fd: RawFd) -> io::Result<()> {
    // SAFETY: fcntl with F_SETFD accesses no memory of this process.
    match unsafe { libc::fcntl(fd, libc::F_SETFD, 0) } {
        -1 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

impl Launcher for ChromeLauncher {
    fn launch(&mut self, browser: Option<&Path>) -> Result<Launched> {
        self.wait_for_previous(PREVIOUS_LIMIT)?;
        delete_abandoned_profiles(&self.state)?;
        let browser = self.browser(browser)?;
        let failed = |error: io::Error| {
            Error::new(
                ErrorCode::Unavailable,
                format!("ブラウザを起動できません: {error}"),
            )
        };
        let profile = fresh_profile(&self.state, std::process::id())?;
        let started = match self.start(&browser, &profile) {
            Ok(started) => started,
            Err(error) => {
                guard::delete_if_free(&profile)?;
                return Err(failed(error));
            }
        };
        let mut cdp = PipeCdp::new(OwnedFd::from(started.input), OwnedFd::from(started.output))?;
        let progress = Arc::new(Progress::default());
        self.previous = Some(progress.clone());
        let stderr = Arc::new(Tail::default());
        let (tail, pipe) = (stderr.clone(), started.stderr);
        thread::spawn(move || tail.follow(pipe));
        let watch = Watch {
            guard: started.guard,
            profile,
            connection: cdp.connection(),
            progress: progress.clone(),
        };
        thread::spawn(move || watch.run(started.reports));
        let mut process = ChromeProcess {
            lifetime: Some(started.lifetime),
            connection: cdp.connection(),
            progress,
            stderr,
            reason: None,
        };
        let version = cdp.call(None, "Browser.getVersion", json!({}), START_LIMIT);
        match version {
            Ok(version) => Ok(Launched {
                product: version["product"].as_str().unwrap_or_default().to_owned(),
                cdp: Box::new(cdp),
                process: Box::new(process),
            }),
            Err(error) => Err(process.failed_start(error)),
        }
    }
}

struct Started {
    guard: Child,
    input: PipeWriter,
    output: PipeReader,
    lifetime: PipeWriter,
    reports: PipeReader,
    stderr: PipeReader,
}

fn browser_arguments(profile: &Path) -> Vec<OsString> {
    let mut data_dir = OsString::from("--user-data-dir=");
    data_dir.push(profile);
    let mut arguments: Vec<OsString> = FLAGS.iter().map(OsString::from).collect();
    let scale = format!("--force-device-scale-factor={}", Viewport::SCALE);
    arguments.extend([scale.into(), data_dir, FIRST_PAGE.into()]);
    arguments
}

fn saved_browser(state: &Path) -> Result<Option<PathBuf>> {
    #[derive(Deserialize)]
    struct Settings {
        browser: Option<PathBuf>,
    }
    let path = state.with_file_name(SETTINGS);
    let unreadable = |reason: String| {
        Error::new(
            ErrorCode::NoBrowser,
            format!("設定を読み取れません: {}: {reason}", path.display()),
        )
    };
    match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice::<Settings>(&bytes)
            .map(|settings| settings.browser)
            .map_err(|error| unreadable(error.to_string())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(unreadable(error.to_string())),
    }
}

fn delete_abandoned_profiles(state: &Path) -> Result<()> {
    if fs::symlink_metadata(state).is_err_and(|error| error.kind() == io::ErrorKind::NotFound) {
        return Ok(());
    }
    paths::private_dir(state)?;
    let profiles = guard::profiles_in(state).map_err(|error| {
        Error::new(
            ErrorCode::Storage,
            format!("ディレクトリを読み取れません: {}: {error}", state.display()),
        )
    })?;
    for profile in profiles {
        guard::delete_if_free(&profile)?;
    }
    Ok(())
}

fn fresh_profile(state: &Path, pid: u32) -> Result<PathBuf> {
    paths::private_dir(state)?;
    let profile = guard::profile_of(state, pid);
    let deadline = Instant::now() + PROFILE_RELEASE_LIMIT;
    while !guard::delete_if_free(&profile)? {
        if Instant::now() >= deadline {
            return Err(previous_still_runs());
        }
        thread::sleep(POLL);
    }
    paths::private_dir(&profile)?;
    Ok(profile)
}

#[derive(Default)]
struct Ended {
    exit: Option<String>,
    finished: Option<Result<()>>,
}

#[derive(Default)]
struct Progress {
    ended: Mutex<Ended>,
    changed: Condvar,
}

impl Progress {
    fn change(&self, change: impl FnOnce(&mut Ended)) {
        change(&mut lock(&self.ended));
        self.changed.notify_all();
    }

    fn wait_for<T>(&self, limit: Duration, look: impl Fn(&Ended) -> Option<T>) -> Option<T> {
        let ended = lock(&self.ended);
        let (ended, _) = self
            .changed
            .wait_timeout_while(ended, limit, |ended| look(ended).is_none())
            .unwrap_or_else(PoisonError::into_inner);
        look(&ended)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Watch {
    guard: Child,
    profile: PathBuf,
    connection: Arc<Connection>,
    progress: Arc<Progress>,
}

impl Watch {
    fn run(mut self, reports: PipeReader) {
        let mut group = None;
        for line in BufReader::new(reports).lines().map_while(io::Result::ok) {
            match serde_json::from_str(&line) {
                Ok(Report::Started { pid }) => group = Some(Group::led_by(pid)),
                Ok(Report::Exited { code, signal }) => {
                    let exit = match (code, signal) {
                        (Some(code), _) => format!("終了コード {code}"),
                        (None, Some(signal)) => format!("シグナル {signal}"),
                        (None, None) => "終了状態は不明".into(),
                    };
                    self.progress.change(|ended| ended.exit = Some(exit));
                }
                Err(_) => break,
            }
        }
        let finished = match self.guard.wait() {
            Ok(status) if status.success() => Ok(()),
            unsuccessful => {
                let status = unsuccessful
                    .map_or_else(|error| error.to_string(), |status| status.to_string());
                self.progress.change(|ended| {
                    ended
                        .exit
                        .get_or_insert_with(|| format!("監視プロセスの異常終了、{status}"));
                });
                self.end_without_guard(group)
            }
        };
        self.connection.close("ブラウザが終了しました");
        self.progress
            .change(|ended| ended.finished = Some(finished));
    }

    fn end_without_guard(&self, group: Option<Group>) -> Result<()> {
        self.connection
            .close("ブラウザの監視プロセスが終了しました");
        if let Some(group) = group
            && !group.is_gone_within(ORPHAN_LIMIT)
        {
            group.end();
        }
        guard::delete_if_free(&self.profile).map(drop)
    }
}

#[derive(Default)]
struct Kept {
    bytes: Vec<u8>,
    complete: bool,
}

#[derive(Default)]
struct Tail {
    kept: Mutex<Kept>,
    changed: Condvar,
}

impl Tail {
    fn follow(&self, mut stderr: impl Read) {
        let mut chunk = [0; STDERR_TAIL];
        loop {
            match stderr.read(&mut chunk) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Ok(0) | Err(_) => break,
                Ok(read) => {
                    let bytes = &mut lock(&self.kept).bytes;
                    bytes.extend_from_slice(&chunk[..read]);
                    let excess = bytes.len().saturating_sub(STDERR_TAIL);
                    bytes.drain(..excess);
                }
            }
        }
        lock(&self.kept).complete = true;
        self.changed.notify_all();
    }

    fn last_line(&self) -> Option<String> {
        let (kept, _) = self
            .changed
            .wait_timeout_while(lock(&self.kept), STDERR_DELAY, |kept| !kept.complete)
            .unwrap_or_else(PoisonError::into_inner);
        let text = String::from_utf8_lossy(&kept.bytes);
        let line = text.lines().rev().find(|line| !line.trim().is_empty())?;
        let printable: String = line.chars().filter(|char| !char.is_control()).collect();
        Some(redact::clip(printable.trim(), MAX_REASON_CHARS).0)
    }
}

struct ChromeProcess {
    lifetime: Option<PipeWriter>,
    connection: Arc<Connection>,
    progress: Arc<Progress>,
    stderr: Arc<Tail>,
    reason: Option<String>,
}

impl ChromeProcess {
    fn with_last_line(&self, reason: String) -> String {
        match self.stderr.last_line() {
            Some(line) => format!("{reason}: {line}"),
            None => reason,
        }
    }

    fn failed_start(&mut self, error: Error) -> Error {
        let stopped = self.stop();
        let exit = self
            .progress
            .wait_for(Duration::ZERO, |ended| ended.exit.clone());
        let cause = match exit {
            Some(exit) if error.code == ErrorCode::BrowserCrashed => exit,
            _ => error.message,
        };
        let mut message = self.with_last_line(format!("ブラウザを起動できません（{cause}）"));
        if let Err(left) = stopped {
            message.push_str(&format!("\n{left}"));
        }
        Error::new(error.code, message)
    }
}

impl BrowserProcess for ChromeProcess {
    fn exited(&mut self) -> Option<String> {
        if self.reason.is_none() {
            let patience = self.connection.closed_at().map_or(Duration::ZERO, |at| {
                REPORT_DELAY.saturating_sub(at.elapsed())
            });
            let exit = self
                .progress
                .wait_for(patience, |ended| ended.exit.clone())?;
            self.reason = Some(self.with_last_line(format!("ブラウザが終了しました（{exit}）")));
        }
        self.reason.clone()
    }

    fn stop(&mut self) -> Result<()> {
        let _ = self.connection.ask_to_quit();
        self.lifetime = None;
        let finished = |ended: &Ended| ended.finished.clone();
        let within_grace = self.progress.wait_for(STOP_GRACE, finished);
        self.connection.close("ブラウザを終了しました");
        within_grace
            .or_else(|| self.progress.wait_for(STOP_LIMIT, finished))
            .unwrap_or_else(|| {
                Err(Error::new(
                    ErrorCode::Timeout,
                    "ブラウザの終了を確認できません",
                ))
            })
    }
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;
    use crate::paths::Lease;
    use crate::testkit::scratch;

    fn names_in(directory: &Path) -> Vec<OsString> {
        let mut names: Vec<_> = fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn the_browser_gets_its_own_profile_and_keeps_its_sandbox() {
        let arguments = browser_arguments(Path::new("/state/profile-1"));
        for expected in [
            "--headless=new",
            "--remote-debugging-pipe",
            "--disable-extensions",
            "--disable-renderer-backgrounding",
            "--user-data-dir=/state/profile-1",
        ] {
            assert!(arguments.iter().any(|given| given == expected));
        }
        assert_eq!(arguments.last().unwrap(), "about:blank");
        assert!(!arguments.iter().any(|given| given == "--no-sandbox"));
    }

    #[test]
    fn the_browser_starts_with_the_one_device_scale() {
        let arguments = browser_arguments(Path::new("/state/profile-1"));
        let scales: Vec<&OsString> = arguments
            .iter()
            .filter(|given| given.to_string_lossy().contains("scale-factor"))
            .collect();
        assert_eq!(scales, ["--force-device-scale-factor=2"]);
        assert_eq!(Viewport::SCALE, 2);
    }

    #[test]
    fn the_saved_browser_lies_beside_the_state_of_the_sessions() {
        let base = scratch();
        let state = base.path().join("key");
        assert_eq!(saved_browser(&state), Ok(None));
        let settings = base.path().join(SETTINGS);
        fs::write(&settings, r#"{"browser":"/opt/chrome"}"#).unwrap();
        assert_eq!(saved_browser(&state), Ok(Some("/opt/chrome".into())));
        fs::write(&settings, "{}").unwrap();
        assert_eq!(saved_browser(&state), Ok(None));
        fs::write(&settings, "{").unwrap();
        assert_eq!(
            saved_browser(&state).unwrap_err().code,
            ErrorCode::NoBrowser
        );
    }

    #[test]
    fn a_fresh_profile_is_empty_and_the_abandoned_ones_are_gone() {
        let base = scratch();
        let state = base.path().join("key");
        for name in ["profile-1", "profile-2", "shots"] {
            fs::create_dir_all(state.join(name)).unwrap();
        }
        fs::write(state.join("profile-1/Cookies"), "old").unwrap();
        fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
        delete_abandoned_profiles(&state).unwrap();
        let profile = fresh_profile(&state, 1).unwrap();
        assert_eq!(profile, state.join("profile-1"));
        assert_eq!(fs::read_dir(&profile).unwrap().count(), 0);
        assert_eq!(names_in(&state), ["profile-1", "shots"]);
    }

    #[test]
    fn a_pipe_end_for_the_browser_never_has_a_number_of_the_browser() {
        let (mut reader, writer) = io::pipe().unwrap();
        let moved = above_browser_numbers(writer.into()).unwrap();
        assert!(moved.as_raw_fd() > BROWSER_OUTPUT);
        File::from(moved).write_all(b"x").unwrap();
        let mut said = Vec::new();
        reader.read_to_end(&mut said).unwrap();
        assert_eq!(said, b"x");
    }

    #[test]
    fn the_previous_browser_counts_until_its_cleanup_is_finished() {
        let mut launcher = ChromeLauncher::new("guard".into(), "state".into());
        assert_eq!(launcher.wait_for_previous(Duration::ZERO), Ok(()));
        let previous = Arc::new(Progress::default());
        launcher.previous = Some(previous.clone());
        previous.change(|ended| ended.exit = Some("signal 9".into()));
        let refused = launcher.wait_for_previous(Duration::ZERO).unwrap_err();
        assert_eq!(refused.code, ErrorCode::Conflict);
        previous.change(|ended| ended.finished = Some(Ok(())));
        assert_eq!(launcher.wait_for_previous(Duration::ZERO), Ok(()));
    }

    #[test]
    fn a_missing_guard_leaves_no_profile() {
        let base = scratch();
        let state = base.path().join("key");
        let browser = std::env::current_exe().unwrap();
        let mut launcher = ChromeLauncher::new(base.path().join("missing"), state.clone());
        let error = launcher.launch(Some(&browser)).err().unwrap();
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert_eq!(fs::read_dir(&state).unwrap().count(), 0);
    }

    #[test]
    fn a_missing_guard_is_unavailable_while_other_threads_open_and_close_files() {
        let base = scratch();
        let state = base.path().join("key");
        let browser = std::env::current_exe().unwrap();
        let is_over = AtomicBool::new(false);
        let outcomes: Vec<_> = thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    while !is_over.load(Ordering::Relaxed) {
                        drop(File::open("/dev/null"));
                    }
                });
            }
            let outcomes = (0..1_000)
                .map(|_| {
                    let guard = base.path().join("missing");
                    let launched = ChromeLauncher::new(guard, state.clone()).launch(Some(&browser));
                    let left = names_in(&state);
                    (launched.err().map(|error| error.code), left)
                })
                .collect();
            is_over.store(true, Ordering::Relaxed);
            outcomes
        });
        let wrong: Vec<_> = outcomes
            .into_iter()
            .filter(|outcome| *outcome != (Some(ErrorCode::Unavailable), Vec::new()))
            .collect();
        assert_eq!(wrong, []);
    }

    #[test]
    fn a_bad_browser_stops_the_launch_before_anything_is_written() {
        let base = scratch();
        let state = base.path().join("key");
        let mut launcher = ChromeLauncher::new(base.path().join("guard"), state.clone());
        let error = launcher.launch(Some(Path::new("chrome"))).err().unwrap();
        assert_eq!(error.code, ErrorCode::NoBrowser);
        assert!(!state.exists());
    }

    #[test]
    fn a_bad_browser_still_deletes_the_abandoned_profiles() {
        let base = scratch();
        let state = base.path().join("key");
        for name in ["profile-1", "profile-2"] {
            fs::create_dir_all(state.join(name)).unwrap();
            fs::write(state.join(name).join("Cookies"), "old").unwrap();
        }
        fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
        let _used = Lease::try_acquire(&state.join("profile-2.lock"))
            .unwrap()
            .unwrap();
        let mut launcher = ChromeLauncher::new(base.path().join("guard"), state.clone());
        let error = launcher.launch(Some(Path::new("chrome"))).err().unwrap();
        assert_eq!(error.code, ErrorCode::NoBrowser);
        assert_eq!(names_in(&state), ["profile-2", "profile-2.lock"]);
        assert!(state.join("profile-2/Cookies").exists());
    }

    #[test]
    fn only_the_end_of_stderr_is_kept_and_its_last_line_shown() {
        let tail = Tail::default();
        let mut said = vec![b'x'; 3 * STDERR_TAIL];
        said.extend_from_slice(b"\nfirst\n\x1b[31mlast \xff\n\n");
        tail.follow(said.as_slice());
        assert_eq!(lock(&tail.kept).bytes.len(), STDERR_TAIL);
        assert_eq!(tail.last_line().as_deref(), Some("[31mlast \u{fffd}"));
        let silent = Tail::default();
        silent.follow(io::empty());
        assert_eq!(silent.last_line(), None);
    }
}
