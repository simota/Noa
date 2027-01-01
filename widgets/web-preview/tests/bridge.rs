use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tempfile::TempDir;
use web_preview::paths;

const CONTROL: &str = env!("CARGO_BIN_EXE_web-preview-control");
const LONG: Duration = Duration::from_secs(60);
const SEVERAL_MIB: usize = 6 * 1024 * 1024;
const READER_PAUSE: Duration = Duration::from_secs(15);

struct Place {
    directory: TempDir,
    repo: PathBuf,
}

impl Place {
    fn new() -> Self {
        let directory = tempfile::tempdir_in("/tmp").unwrap();
        let repo = directory.path().canonicalize().unwrap().join("a repo");
        std::fs::create_dir(&repo).unwrap();
        Self { directory, repo }
    }

    fn listen(&self) -> UnixListener {
        // SAFETY: geteuid has no arguments and accesses no caller memory.
        let user = unsafe { libc::geteuid() };
        let base = self.directory.path().canonicalize().unwrap();
        let run = base.join(format!("noa-web-preview-{user}"));
        paths::private_dir(&run).unwrap();
        UnixListener::bind(run.join(format!("{}.sock", paths::key_of(&self.repo)))).unwrap()
    }

    fn isolated(&self, program: &str) -> Command {
        let home = self.directory.path().join("home");
        let mut command = Command::new(program);
        command
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("HOME", home)
            .env("NOA_WEB_PREVIEW_BROWSER", "/no/browser")
            .env("NOA_WEB_PREVIEW_RUNTIME_DIR", self.directory.path());
        command
    }

    fn bridge(&self, directory: &Path, state: &Path) -> Child {
        let mut argument = std::ffi::OsString::from("--dir=");
        argument.push(directory);
        self.isolated(CONTROL)
            .arg("bridge")
            .arg(argument)
            .env("NOA_WEB_PREVIEW_STATE_DIR", state)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    }

    fn joined(&self) -> (Child, BufReader<ChildStdout>, UnixStream) {
        self.joined_from(&self.repo)
    }

    fn joined_from(&self, directory: &Path) -> (Child, BufReader<ChildStdout>, UnixStream) {
        let listener = self.listen();
        let mut bridge = self.bridge(directory, &self.directory.path().join("state"));
        let (service, _) = listener.accept().unwrap();
        for limit in [UnixStream::set_read_timeout, UnixStream::set_write_timeout] {
            limit(&service, Some(LONG)).unwrap();
        }
        let mut output = BufReader::new(bridge.stdout.take().unwrap());
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        let greeting: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(greeting, json!({"version": 1, "identity": self.repo}));
        (bridge, output, service)
    }

    fn refusal(&self, directory: &Path, state: &Path) -> String {
        let output = self.bridge(directory, state).wait_with_output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        let printed = String::from_utf8(output.stdout).unwrap();
        assert_eq!(printed.lines().count(), 1, "{printed}");
        let printed: Value = serde_json::from_str(&printed).unwrap();
        assert_eq!(printed["version"], 1);
        assert_eq!(printed.as_object().unwrap().len(), 2);
        printed["error"].as_str().unwrap().to_owned()
    }
}

struct Process {
    pid: u32,
    parent: u32,
    command: String,
}

fn processes() -> Vec<Process> {
    let mut ps = Command::new("ps");
    let listed = ps
        .args(["-A", "-ww", "-o", "pid=,ppid=,command="])
        .output()
        .unwrap();
    let listed = String::from_utf8_lossy(&listed.stdout).into_owned();
    let process = |line: &str| {
        let (pid, rest) = line.trim_start().split_once(' ')?;
        let (parent, command) = rest.trim_start().split_once(' ')?;
        Some(Process {
            pid: pid.parse().ok()?,
            parent: parent.parse().ok()?,
            command: command.to_owned(),
        })
    };
    listed.lines().filter_map(process).collect()
}

fn ended(mut bridge: Child) -> ExitStatus {
    let deadline = Instant::now() + LONG;
    loop {
        if let Some(status) = bridge.try_wait().unwrap() {
            return status;
        }
        if Instant::now() >= deadline {
            bridge.kill().unwrap();
            panic!("the bridge outlived its side");
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn assert_runs_on(bridge: &mut Child, time: Duration) {
    let until = Instant::now() + time;
    loop {
        let status = bridge.try_wait().unwrap();
        assert!(status.is_none(), "the bridge ended early: {status:?}");
        if Instant::now() >= until {
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn several_mib(seed: usize) -> Vec<u8> {
    (0..SEVERAL_MIB)
        .map(|at| (at.wrapping_mul(31).wrapping_add(seed) >> 3) as u8)
        .collect()
}

#[test]
fn the_process_carries_bytes_both_ways_at_once_and_ends_with_its_input() {
    let place = Place::new();
    let (mut bridge, mut output, service) = place.joined();
    let (asked, answered) = (several_mib(1), several_mib(2));
    let mut input = bridge.stdin.take().unwrap();
    thread::scope(|scope| {
        scope.spawn(|| (&service).write_all(&answered).unwrap());
        scope.spawn(|| input.write_all(&asked).unwrap());
        scope.spawn(|| {
            let mut heard = vec![0; SEVERAL_MIB];
            (&service).read_exact(&mut heard).unwrap();
            assert!(heard == asked);
        });
        let mut heard = vec![0; SEVERAL_MIB];
        output.read_exact(&mut heard).unwrap();
        assert!(heard == answered);
    });
    drop(input);
    assert!(ended(bridge).success());
    assert_eq!((&service).read(&mut [0]).unwrap(), 0);
    assert_eq!(output.read(&mut [0]).unwrap(), 0);
}

#[test]
fn the_process_ends_with_the_service_although_its_input_is_open() {
    let place = Place::new();
    let (mut bridge, mut output, service) = place.joined();
    let input = bridge.stdin.take();
    (&service).write_all(b"last words").unwrap();
    drop(service);
    let mut heard = String::new();
    output.read_to_string(&mut heard).unwrap();
    assert_eq!(heard, "last words");
    assert!(ended(bridge).success());
    drop(input);
}

fn fill(mut service: &UnixStream, said: &[u8]) -> usize {
    service
        .set_write_timeout(Some(Duration::from_millis(200)))
        .unwrap();
    let mut sent = 0;
    while let Ok(written) = service.write(&said[sent..]) {
        sent += written;
    }
    assert!(sent < said.len());
    sent
}

#[test]
fn the_process_ends_with_its_input_although_nobody_read_what_an_ended_service_said() {
    let place = Place::new();
    let (mut bridge, output, service) = place.joined();
    fill(&service, &several_mib(3));
    drop(service);
    assert!(bridge.try_wait().unwrap().is_none());
    drop(bridge.stdin.take());
    assert!(ended(bridge).success());
    drop(output);
}

#[test]
fn a_reader_that_pauses_gets_all_that_the_service_said_before_it_ended() {
    let place = Place::new();
    let (mut bridge, mut output, service) = place.joined();
    let input = bridge.stdin.take();
    let said = several_mib(3);
    let sent = fill(&service, &said);
    drop(service);
    assert_runs_on(&mut bridge, READER_PAUSE);
    let mut heard = Vec::new();
    output.read_to_end(&mut heard).unwrap();
    assert!(heard == said[..sent], "{} of {sent} bytes", heard.len());
    assert!(ended(bridge).success());
    drop(input);
}

#[test]
fn a_slow_reader_gets_all_that_the_service_said_before_it_ended() {
    let place = Place::new();
    let (mut bridge, mut output, service) = place.joined();
    let input = bridge.stdin.take();
    let said = several_mib(3);
    let mut heard = Vec::<u8>::new();
    thread::scope(|scope| {
        scope.spawn(|| {
            (&service).write_all(&said).unwrap();
            drop(service);
        });
        let mut piece = [0; 777];
        loop {
            match output.read(&mut piece).unwrap() {
                0 => break,
                read => heard.extend(&piece[..read]),
            }
        }
    });
    assert!(heard == said, "{} bytes arrived", heard.len());
    assert!(ended(bridge).success());
    drop(input);
}

#[test]
fn the_process_ends_with_its_input_although_nobody_reads_its_output() {
    let place = Place::new();
    let (mut bridge, output, service) = place.joined();
    fill(&service, &several_mib(3));
    drop(bridge.stdin.take());
    assert!(ended(bridge).success());
    drop(output);
}

#[test]
fn the_first_line_names_the_top_of_the_worktree() {
    let place = Place::new();
    let mut git = place.isolated("git");
    for (name, _) in std::env::vars_os() {
        if name.as_encoded_bytes().starts_with(b"GIT_") {
            git.env_remove(name);
        }
    }
    let made = git.args(["init", "--quiet"]).arg(&place.repo).status();
    assert!(made.unwrap().success());
    let nested = place.repo.join("日本語 site");
    std::fs::create_dir(&nested).unwrap();
    let (mut bridge, _output, _service) = place.joined_from(&nested);
    drop(bridge.stdin.take());
    assert!(ended(bridge).success());
}

#[test]
fn a_directory_that_is_not_there_is_an_error_line() {
    let place = Place::new();
    let missing = place.repo.join("missing");
    let told = place.refusal(&missing, &place.directory.path().join("state"));
    assert!(told.contains("missing"), "{told}");
}

#[test]
fn a_service_that_cannot_start_is_an_error_line() {
    let place = Place::new();
    let no_directory = place.repo.join("file");
    std::fs::write(&no_directory, "").unwrap();
    let told = place.refusal(&place.repo, &no_directory);
    assert!(told.contains("開始できませんでした"), "{told}");
}

#[test]
fn a_service_is_no_descendant_of_the_connection_that_started_it() {
    let place = Place::new();
    let mut bridge = place.bridge(&place.repo, &place.directory.path().join("state"));
    let mut line = String::new();
    let mut output = BufReader::new(bridge.stdout.take().unwrap());
    output.read_line(&mut line).unwrap();
    let greeting: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(greeting, json!({"version": 1, "identity": place.repo}));

    let all = processes();
    let mut close = place.isolated(CONTROL);
    close.arg("close").arg("--repo").arg(&place.repo);
    assert!(close.status().unwrap().success());
    let started_by = bridge.id();
    assert!(ended(bridge).success());

    let served = format!("serve --repo={}", place.repo.display());
    let service = all.iter().find(|it| it.command.ends_with(&served)).unwrap();
    let mut above = Some(service);
    while let Some(process) = above {
        assert_ne!(process.parent, started_by, "{}", process.command);
        above = all.iter().find(|it| it.pid == process.parent);
    }
}
