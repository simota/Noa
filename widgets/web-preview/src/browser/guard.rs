use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::fd::{AsFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::process::{CommandExt, ExitStatusExt, parent_id};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::mpsc::{Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::error::{Error, ErrorCode, Result};
use crate::limits::STOP_GRACE;
use crate::paths::{self, Lease};

pub(super) const COMMAND: &str = "guard";
pub(super) const BROWSER_INPUT: RawFd = 3;
pub(super) const BROWSER_OUTPUT: RawFd = 4;
const LIFETIME: RawFd = 0;
const REPORTS: RawFd = 1;

const PROFILE_PREFIX: &str = "profile-";
const ENVIRONMENT: &[&str] = &["HOME", "PATH", "TMPDIR", "LANG", "LC_ALL", "USER"];
const POLL: Duration = Duration::from_millis(10);
const DELETE_LIMIT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub(super) enum Report {
    Started {
        pid: u32,
    },
    Exited {
        #[serde(skip_serializing_if = "Option::is_none")]
        code: Option<i32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        signal: Option<i32>,
    },
}

pub fn run(args: Vec<OsString>) -> ExitCode {
    match supervise(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let _ = writeln!(io::stderr(), "{error}");
            ExitCode::from(error.exit_code())
        }
    }
}

fn supervise(args: Vec<OsString>) -> Result<()> {
    let mut args = args.into_iter();
    let (Some(profile), Some(input), Some(output), Some(browser)) = (
        args.next().map(PathBuf::from),
        args.next().as_deref().and_then(handed_number),
        args.next().as_deref().and_then(handed_number),
        args.next(),
    ) else {
        return Err(not_for_people());
    };
    let pipes = [LIFETIME, REPORTS, input, output];
    if input == output
        || !pipes.into_iter().all(is_pipe)
        || !profile.file_name().is_some_and(names_profile)
    {
        return Err(not_for_people());
    }
    for (handed, wanted) in [(input, BROWSER_INPUT), (output, BROWSER_OUTPUT)] {
        renumber(handed, wanted).map_err(|error| {
            Error::new(
                ErrorCode::Unavailable,
                format!("ブラウザへのパイプを用意できません: {error}"),
            )
        })?;
    }
    let ending = EndingSignals::block()?;
    paths::private_dir(&profile)?;
    let lease = Lease::try_acquire(&lock_of(&profile))?.ok_or_else(|| {
        Error::new(
            ErrorCode::Conflict,
            format!("プロファイルは使用中です: {}", profile.display()),
        )
    })?;
    let attended = start(&browser, args).map(|browser| attend(browser, ending));
    delete_profile(&profile, lease)?;
    attended
}

fn not_for_people() -> Error {
    Error::new(
        ErrorCode::InvalidRequest,
        "guard は web-preview-control serve だけが起動します",
    )
}

fn handed_number(argument: &OsStr) -> Option<RawFd> {
    let number = argument.to_str()?.parse().ok()?;
    (number > BROWSER_OUTPUT).then_some(number)
}

fn renumber(handed: RawFd, wanted: RawFd) -> io::Result<()> {
    // SAFETY: `supervise` found an open pipe at `handed`, which nothing else in this process owns,
    // and dup2 accesses no memory of this process.
    let (_closed_at_the_end, moved) =
        unsafe { (OwnedFd::from_raw_fd(handed), libc::dup2(handed, wanted)) };
    if moved == wanted {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn is_pipe(fd: RawFd) -> bool {
    // SAFETY: a zeroed stat is a valid out-parameter, and fstat refuses a closed descriptor.
    unsafe {
        let mut stat: libc::stat = std::mem::zeroed();
        libc::fstat(fd, &mut stat) == 0 && stat.st_mode & libc::S_IFMT == libc::S_IFIFO
    }
}

fn start(browser: &OsStr, args: impl Iterator<Item = OsString>) -> Result<Child> {
    let failed = |error: io::Error| {
        Error::new(
            ErrorCode::BrowserCrashed,
            format!("{}: {error}", Path::new(browser).display()),
        )
    };
    let reports = File::from(io::stdout().as_fd().try_clone_to_owned().map_err(failed)?);
    let guard = std::process::id();
    let mut command = Command::new(browser);
    command
        .args(args)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .process_group(0);
    for name in ENVIRONMENT {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    // SAFETY: sigemptyset, sigprocmask and the write and getppid of `hand_over` are
    // async-signal-safe, and nothing here allocates unless the start has failed.
    unsafe {
        command.pre_exec(move || {
            let mut none: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut none);
            match libc::sigprocmask(libc::SIG_SETMASK, &none, std::ptr::null_mut()) {
                0 => hand_over(&reports, guard),
                _ => Err(io::Error::last_os_error()),
            }
        });
    }
    let started = keep_inherited_descriptors_from_children().and_then(|()| command.spawn());
    for fd in [BROWSER_INPUT, BROWSER_OUTPUT] {
        // SAFETY: `supervise` put a pipe here, and nothing else in this process owns it.
        drop(unsafe { OwnedFd::from_raw_fd(fd) });
    }
    started.map_err(failed)
}

fn keep_inherited_descriptors_from_children() -> io::Result<()> {
    for entry in fs::read_dir("/dev/fd")? {
        let name = entry?.file_name();
        let Some(fd) = handed_number(&name) else {
            continue;
        };
        // SAFETY: fcntl with F_SETFD accesses no memory of this process and closes nothing.
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

fn hand_over(mut reports: &File, guard: u32) -> io::Result<()> {
    let pid = std::process::id();
    let mut line = [0; 64];
    let mut rest = line.as_mut_slice();
    serde_json::to_writer(&mut rest, &Report::Started { pid })?;
    rest.write_all(b"\n")?;
    let unused = rest.len();
    reports.write_all(&line[..line.len() - unused])?;
    if parent_id() == guard {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(libc::ESRCH))
    }
}

enum Ending {
    Asked,
    Exited,
}

fn attend(mut browser: Child, signals: EndingSignals) {
    let pid = browser.id();
    let group = Group::led_by(pid);
    let (tell, told) = channel();
    let owner_gone = tell.clone();
    thread::spawn(move || {
        let _ = io::copy(&mut io::stdin(), &mut io::sink());
        let _ = owner_gone.send(Ending::Asked);
    });
    let asked = tell.clone();
    thread::spawn(move || signals.forward(&asked));
    thread::spawn(move || {
        wait_unreaped(pid);
        let _ = tell.send(Ending::Exited);
    });
    if let Ok(Ending::Asked) = told.recv() {
        let deadline = Instant::now() + STOP_GRACE;
        while let Ok(Ending::Asked) =
            told.recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {}
    }
    group.signal(libc::SIGKILL);
    if let Ok(status) = browser.wait() {
        report(Report::Exited {
            code: status.code(),
            signal: status.signal(),
        });
    }
    group.end();
}

fn report(report: Report) {
    let line = serde_json::json!(report);
    let _ = writeln!(io::stdout(), "{line}");
}

fn wait_unreaped(pid: u32) {
    loop {
        // SAFETY: a zeroed siginfo is a valid out-parameter; WNOWAIT leaves the child waitable.
        let waited = unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            libc::waitid(
                libc::P_PID,
                pid as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOWAIT,
            )
        };
        if waited == 0 || io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            return;
        }
    }
}

struct EndingSignals(libc::sigset_t);

impl EndingSignals {
    fn block() -> Result<Self> {
        // SAFETY: `set` is initialised by sigemptyset before it is read; no other thread runs yet.
        let (set, blocked) = unsafe {
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            for signal in [libc::SIGINT, libc::SIGHUP, libc::SIGTERM] {
                libc::sigaddset(&mut set, signal);
            }
            let blocked = libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
            (set, blocked)
        };
        if blocked == 0 {
            return Ok(Self(set));
        }
        Err(Error::new(
            ErrorCode::Unavailable,
            format!(
                "シグナルを設定できません: {}",
                io::Error::from_raw_os_error(blocked)
            ),
        ))
    }

    fn forward(&self, asked: &Sender<Ending>) {
        let mut signal = 0;
        // SAFETY: the set is initialised and blocked in every thread; `signal` outlives the call.
        while unsafe { libc::sigwait(&self.0, &mut signal) } == 0 {
            if signal == libc::SIGTERM && asked.send(Ending::Asked).is_err() {
                return;
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Group(libc::pid_t);

impl Group {
    pub(super) fn led_by(pid: u32) -> Self {
        Self(pid as libc::pid_t)
    }

    fn signal(self, signal: libc::c_int) -> bool {
        // SAFETY: killpg accesses no memory of this process.
        let sent = unsafe { libc::killpg(self.0, signal) } == 0;
        sent || io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
    }

    pub(super) fn is_gone_within(self, limit: Duration) -> bool {
        let deadline = Instant::now() + limit;
        while self.signal(0) {
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(POLL);
        }
        true
    }

    pub(super) fn end(self) {
        while self.signal(libc::SIGKILL) {
            thread::sleep(POLL);
        }
    }
}

pub(super) fn profile_of(session: &Path, pid: u32) -> PathBuf {
    session.join(format!("{PROFILE_PREFIX}{pid}"))
}

fn names_profile(name: &OsStr) -> bool {
    name.to_str()
        .and_then(|name| name.strip_prefix(PROFILE_PREFIX))
        .is_some_and(|pid| !pid.is_empty() && pid.bytes().all(|byte| byte.is_ascii_digit()))
}

fn lock_of(profile: &Path) -> PathBuf {
    profile.with_extension("lock")
}

pub(super) fn profiles_in(session: &Path) -> io::Result<Vec<PathBuf>> {
    let mut profiles = Vec::new();
    for entry in fs::read_dir(session)? {
        let path = entry?.path();
        let profile = match path.extension() {
            Some(extension) if extension == "lock" => path.with_extension(""),
            _ => path,
        };
        if profile.file_name().is_some_and(names_profile) {
            profiles.push(profile);
        }
    }
    profiles.sort();
    profiles.dedup();
    Ok(profiles)
}

pub(super) fn delete_if_free(profile: &Path) -> Result<bool> {
    match Lease::try_acquire(&lock_of(profile))? {
        Some(lease) => delete_profile(profile, lease).map(|()| true),
        None => Ok(false),
    }
}

fn delete_profile(profile: &Path, lease: Lease) -> Result<()> {
    let deadline = Instant::now() + DELETE_LIMIT;
    let deleted = loop {
        let removed = fs::remove_dir_all(profile);
        if fs::symlink_metadata(profile).is_err() {
            break Ok(());
        }
        if Instant::now() >= deadline {
            break Err(removed
                .err()
                .unwrap_or_else(|| io::ErrorKind::AlreadyExists.into()));
        }
        thread::sleep(POLL);
    };
    let result = deleted
        .and_then(|()| fs::remove_file(lock_of(profile)))
        .map_err(|error| {
            Error::new(
                ErrorCode::Storage,
                format!(
                    "プロファイルを削除できません: {}: {error}",
                    profile.display()
                ),
            )
        });
    drop(lease);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::scratch;

    #[test]
    fn a_report_is_one_json_line_that_reads_back() {
        for (report, line) in [
            (Report::Started { pid: 7 }, r#"{"event":"started","pid":7}"#),
            (
                Report::Exited {
                    code: Some(3),
                    signal: None,
                },
                r#"{"code":3,"event":"exited"}"#,
            ),
            (
                Report::Exited {
                    code: None,
                    signal: Some(9),
                },
                r#"{"event":"exited","signal":9}"#,
            ),
        ] {
            assert_eq!(serde_json::json!(report).to_string(), line);
            assert_eq!(serde_json::from_str::<Report>(line).unwrap(), report);
        }
    }

    #[test]
    fn only_a_free_profile_is_deleted_with_its_lock() {
        let session = scratch();
        let used = profile_of(session.path(), 1);
        let abandoned = profile_of(session.path(), 2);
        for profile in [&used, &abandoned] {
            fs::create_dir_all(profile.join("Default/Cache")).unwrap();
            fs::write(profile.join("Default/Cookies"), "x").unwrap();
        }
        let lease = Lease::try_acquire(&lock_of(&used)).unwrap().unwrap();
        assert_eq!(delete_if_free(&used), Ok(false));
        assert_eq!(delete_if_free(&abandoned), Ok(true));
        assert!(used.join("Default/Cookies").exists());
        assert!(!abandoned.exists() && !lock_of(&abandoned).exists());
        drop(lease);
        assert_eq!(delete_if_free(&used), Ok(true));
        assert_eq!(fs::read_dir(session.path()).unwrap().count(), 0);
    }

    #[test]
    fn only_profiles_and_their_locks_are_listed() {
        let session = scratch();
        for name in ["profile-1", "shots", "profile-", "profile-x", "profile-1x"] {
            fs::create_dir(session.path().join(name)).unwrap();
        }
        for name in ["profile-1.lock", "profile-22.lock", "session.lock"] {
            fs::write(session.path().join(name), "").unwrap();
        }
        assert_eq!(
            profiles_in(session.path()).unwrap(),
            [
                profile_of(session.path(), 1),
                profile_of(session.path(), 22)
            ]
        );
    }
}
