use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::Shutdown;
use std::os::fd::OwnedFd;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt, symlink};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const DEADLINE: Duration = Duration::from_secs(120);

fn key(device: &str) -> String {
    let symbol = device.chars().next().unwrap();
    format!(
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI{}{symbol}",
        "A".repeat(42)
    )
}

fn base64(device: &str) -> String {
    key(device).split_off("ssh-ed25519 ".len())
}

fn user(device: &str) -> String {
    format!("{device}.user")
}

fn within<T: Send + 'static>(what: &str, work: impl FnOnce() -> T + Send + 'static) -> T {
    let (done, wait) = mpsc::channel();
    thread::spawn(move || done.send(work()));
    wait.recv_timeout(DEADLINE)
        .unwrap_or_else(|_| panic!("{what} took more than {DEADLINE:?}"))
}

struct Home(PathBuf);

impl Home {
    fn new(devices: &[&str]) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let home = Self::create_in(&std::env::temp_dir(), &NEXT);
        fs::create_dir(home.0.join(".ssh")).unwrap();
        home.authorize(devices);
        home
    }

    fn create_in(parent: &Path, next: &AtomicU32) -> Self {
        loop {
            let number = next.fetch_add(1, Ordering::Relaxed);
            let path = parent.join(format!("nh{}-{number}", std::process::id()));
            match fs::DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => panic!("cannot create {}: {error}", path.display()),
            }
        }
    }

    fn authorize(&self, devices: &[&str]) {
        let lines: String = devices
            .iter()
            .map(|device| {
                format!(
                    "restrict,command=\"noa-hub session --device {device} --key {} --user {}\" {} {device}\n",
                    base64(device),
                    user(device),
                    key(device)
                )
            })
            .collect();
        let new = self.0.join(".ssh/new");
        fs::write(&new, lines).unwrap();
        fs::rename(new, self.0.join(".ssh/authorized_keys")).unwrap();
    }

    fn run_dir(&self) -> PathBuf {
        self.0.join(".noa-hub/run")
    }

    fn command(&self, device: &str, command: &str) -> Command {
        let mut hub = Command::new(env!("CARGO_BIN_EXE_noa-hub"));
        hub.args(["session", "--device", device, "--key", &base64(device)])
            .args(["--user", &user(device)])
            .env("HOME", &self.0)
            .env("SSH_ORIGINAL_COMMAND", command)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        hub
    }

    fn start(&self, device: &str, command: &str) -> Session {
        Session(self.command(device, command).spawn().unwrap())
    }

    fn events(&self, device: &str, command: &str) -> EventSession {
        let mut session = self.start(device, command);
        let stdout = session.stdout();
        let (event, events) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let _ = event.send(serde_json::from_str(&line.unwrap()).unwrap());
            }
        });
        EventSession { session, events }
    }

    fn register(&self, device: &str) -> EventSession {
        let register = self.events(device, "noa-hub register");
        assert_eq!(register.next(), json!({"event": "registered"}));
        register
    }

    fn joined(&self, register: &EventSession, from: &str, to: &str) -> (Session, Session) {
        let dial = self.start(from, &format!("noa-hub dial {to}"));
        let accept = self.start(to, &format!("noa-hub accept {}", register.dial_id(from)));
        (dial, accept)
    }

    fn connect(&self, device: &str) -> UnixStream {
        let stream = UnixStream::connect(self.run_dir().join(format!("{device}.sock"))).unwrap();
        stream.set_read_timeout(Some(DEADLINE)).unwrap();
        stream
    }

    fn dial_by_hand(&self, from: &str, to: &str) -> UnixStream {
        let stream = self.connect(to);
        let from_peer = json!({"device": from, "epoch": 0});
        let request = json!({"request": "dial", "from": from_peer, "key": key(from)});
        writeln!(&stream, "{request}").unwrap();
        stream
    }

    fn accept_by_hand(&self, device: &str, id: &str) -> UnixStream {
        let stream = self.connect(device);
        let request = json!({"request": "accept", "id": id});
        writeln!(&stream, "{request}").unwrap();
        stream
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Session(Child);

struct Ended {
    status: ExitStatus,
    stdout: Vec<u8>,
    stderr: String,
}

impl Session {
    fn stdin(&mut self) -> ChildStdin {
        self.0.stdin.take().unwrap()
    }

    fn stdout(&mut self) -> ChildStdout {
        self.0.stdout.take().unwrap()
    }

    fn wait(&mut self) -> ExitStatus {
        let deadline = Instant::now() + DEADLINE;
        loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                return status;
            }
            assert!(Instant::now() < deadline, "the session did not end");
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn ended(mut self) -> Ended {
        let status = self.wait();
        let mut stdout = Vec::new();
        if let Some(mut pipe) = self.0.stdout.take() {
            pipe.read_to_end(&mut stdout).unwrap();
        }
        let mut stderr = String::new();
        let mut pipe = self.0.stderr.take().unwrap();
        pipe.read_to_string(&mut stderr).unwrap();
        Ended {
            status,
            stdout,
            stderr,
        }
    }

    #[track_caller]
    fn fails(self, code: i32, reason: &str) {
        let ended = self.ended();
        assert_eq!(ended.status.code(), Some(code), "{}", ended.stderr);
        assert_eq!(ended.stdout, b"");
        assert_eq!(ended.stderr.lines().count(), 1, "{}", ended.stderr);
        assert!(ended.stderr.contains(reason), "{}", ended.stderr);
    }

    fn signal(&self, signal: libc::c_int) {
        // SAFETY: the child was not waited for, so its id is still its own.
        assert_eq!(unsafe { libc::kill(self.0.id() as libc::pid_t, signal) }, 0);
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct EventSession {
    session: Session,
    events: Receiver<Value>,
}

impl EventSession {
    fn next(&self) -> Value {
        self.events.recv_timeout(DEADLINE).expect("an event")
    }

    fn dial_id(&self, from: &str) -> String {
        let event = self.next();
        assert_eq!(event["event"], "dial");
        assert_eq!(event["from"], from);
        assert_eq!(event["key"], key(from));
        event["id"].as_str().unwrap().to_owned()
    }

    fn close(mut self) {
        drop(self.session.stdin());
        assert!(self.session.wait().success());
        assert!(self.events.recv_timeout(DEADLINE).is_err());
    }
}

fn reply(stream: &UnixStream) -> Value {
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap()
}

fn noise(seed: u64, len: usize) -> Vec<u8> {
    let mut state = seed;
    let mut bytes = Vec::with_capacity(len + 8);
    while bytes.len() < len {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        bytes.extend(state.to_le_bytes());
    }
    bytes.truncate(len);
    bytes
}

fn read_exactly(mut pipe: ChildStdout, len: usize) -> (ChildStdout, Vec<u8>) {
    within("reading the stream", move || {
        let mut bytes = vec![0; len];
        pipe.read_exact(&mut bytes).unwrap();
        (pipe, bytes)
    })
}

fn read_to_end(mut pipe: ChildStdout) -> Vec<u8> {
    within("reading to the end of the stream", move || {
        let mut bytes = Vec::new();
        pipe.read_to_end(&mut bytes).unwrap();
        bytes
    })
}

#[test]
fn a_test_home_is_never_a_directory_that_was_there_before() {
    let parent = Home::new(&[]);
    let taken = |number: u32| parent.0.join(format!("nh{}-{number}", std::process::id()));
    fs::create_dir(taken(0)).unwrap();
    fs::write(taken(0).join("theirs"), "kept").unwrap();
    symlink(taken(0), taken(1)).unwrap();
    let home = Home::create_in(&parent.0, &AtomicU32::new(0));
    assert_eq!(home.0, taken(2));
    drop(home);
    assert!(!taken(2).exists());
    assert_eq!(fs::read(taken(1).join("theirs")).unwrap(), b"kept");
}

#[test]
fn twenty_mib_pass_both_ways_at_once() {
    const LEN: usize = 20 * 1024 * 1024;
    let home = Home::new(&["home", "office"]);
    let register = home.register("home");
    let (mut dial, mut accept) = home.joined(&register, "office", "home");
    let writers = [(dial.stdin(), 1), (accept.stdin(), 2)]
        .map(|(mut pipe, seed)| thread::spawn(move || pipe.write_all(&noise(seed, LEN)).unwrap()));
    let readers = [(dial.stdout(), 2), (accept.stdout(), 1)]
        .map(|(pipe, seed)| thread::spawn(move || read_to_end(pipe) == noise(seed, LEN)));
    for reader in readers {
        assert!(reader.join().unwrap(), "the bytes changed on the way");
    }
    for writer in writers {
        writer.join().unwrap();
    }
    for session in [dial, accept] {
        let ended = session.ended();
        assert!(ended.status.success());
        assert_eq!(ended.stderr, "");
    }
    register.close();
}

#[test]
fn a_half_close_leaves_the_other_direction_open() {
    let home = Home::new(&["home", "office"]);
    let register = home.register("home");
    for dialer_first in [true, false] {
        let (dial, accept) = home.joined(&register, "office", "home");
        let (mut first, mut second) = if dialer_first {
            (dial, accept)
        } else {
            (accept, dial)
        };
        first.stdin().write_all(b"question").unwrap();
        assert_eq!(read_to_end(second.stdout()), b"question");
        second.stdin().write_all(b"answer").unwrap();
        assert_eq!(read_to_end(first.stdout()), b"answer");
        assert!(first.wait().success());
        assert!(second.wait().success());
    }
}

#[test]
fn a_half_close_reaches_a_socket_that_is_both_stdin_and_stdout() {
    let home = Home::new(&["home", "office"]);
    let register = home.register("home");
    let (caller, stdio) = UnixStream::pair().unwrap();
    let mut dial = Session(
        home.command("office", "noa-hub dial home")
            .stdin(OwnedFd::from(stdio.try_clone().unwrap()))
            .stdout(OwnedFd::from(stdio))
            .spawn()
            .unwrap(),
    );
    let id = register.dial_id("office");
    let mut accept = home.start("home", &format!("noa-hub accept {id}"));
    accept.stdin().write_all(b"answer").unwrap();
    caller.set_read_timeout(Some(DEADLINE)).unwrap();
    let mut answer = Vec::new();
    (&caller).read_to_end(&mut answer).unwrap();
    assert_eq!(answer, b"answer");
    (&caller).write_all(b"late").unwrap();
    caller.shutdown(Shutdown::Write).unwrap();
    assert_eq!(read_to_end(accept.stdout()), b"late");
    assert!(dial.wait().success());
    assert!(accept.wait().success());
}

#[test]
fn a_stalled_stream_delays_neither_another_nor_the_events() {
    let home = Home::new(&["home", "office"]);
    let register = home.register("home");
    let (mut stalled, _unread) = home.joined(&register, "office", "home");
    let mut pipe = stalled.stdin();
    let (progress, written) = mpsc::channel();
    thread::spawn(move || {
        let chunk = [0; 64 * 1024];
        while pipe.write_all(&chunk).is_ok() {
            let _ = progress.send(chunk.len());
        }
    });
    let mut total = 0;
    while let Ok(len) = written.recv_timeout(Duration::from_secs(2)) {
        total += len;
        assert!(total < 64 * 1024 * 1024, "nothing slows the writer");
    }
    let (mut dial, mut accept) = home.joined(&register, "office", "home");
    let mut stdin = dial.stdin();
    stdin.write_all(b"ping").unwrap();
    let (_, bytes) = read_exactly(accept.stdout(), 4);
    assert_eq!(bytes, b"ping");
}

#[test]
fn a_peer_that_dies_ends_a_stream_that_is_being_written() {
    let home = Home::new(&["home", "office"]);
    let register = home.register("home");
    let (mut dial, mut accept) = home.joined(&register, "office", "home");
    let mut stdin = accept.stdin();
    stdin.write_all(b"x").unwrap();
    let _open = read_exactly(dial.stdout(), 1);
    dial.signal(libc::SIGKILL);
    dial.wait();
    within("the write to the dead peer", move || {
        while stdin.write_all(&[0; 64 * 1024]).is_ok() {}
    });
    assert_eq!(read_to_end(accept.stdout()), b"");
    assert_eq!(accept.wait().code(), Some(1));
}

#[test]
fn a_broken_stdout_ends_the_stream_while_stdin_is_still_open() {
    let home = Home::new(&["home", "office"]);
    let register = home.register("home");
    for dialer_breaks in [true, false] {
        let (dial, accept) = home.joined(&register, "office", "home");
        let (mut broken, mut sender) = if dialer_breaks {
            (dial, accept)
        } else {
            (accept, dial)
        };
        let _open = broken.stdin();
        drop(broken.stdout());
        let mut stdin = sender.stdin();
        within("the write to the side with no reader", move || {
            while stdin.write_all(&[0; 64 * 1024]).is_ok() {}
        });
        broken.fails(1, "the stream broke");
        sender.fails(1, "the stream broke");
    }
}

#[test]
fn a_dial_to_an_offline_device_exits_3() {
    let home = Home::new(&["home", "office"]);
    let dial = |target: &str| home.start("office", &format!("noa-hub dial {target}"));
    dial("home").fails(3, "home is offline");
    dial("nobody").fails(3, "nobody is offline");
    let register = home.register("home");
    register.session.signal(libc::SIGKILL);
    drop(register);
    assert!(home.run_dir().join("home.sock").exists());
    dial("home").fails(3, "home is offline");
}

#[test]
fn a_dial_whose_register_ends_first_exits_3() {
    let home = Home::new(&["home", "office"]);
    let register = home.register("home");
    let dial = home.start("office", "noa-hub dial home");
    register.dial_id("office");
    register.close();
    dial.fails(3, "home is offline");
}

#[test]
fn an_accept_takes_only_a_dial_that_waits_at_its_own_register() {
    let home = Home::new(&["home", "office", "other"]);
    let register = home.register("home");
    let _other = home.register("other");
    let mut dial = home.start("office", "noa-hub dial home");
    let id = register.dial_id("office");
    let accept = |device: &str, id: &str| home.start(device, &format!("noa-hub accept {id}"));
    accept("home", &"0".repeat(32)).fails(1, "no such dial");
    accept("other", &id).fails(1, "no such dial");
    accept("office", &id).fails(3, "office is offline");

    let mut accepted = accept("home", &id);
    accepted.stdin().write_all(b"yours").unwrap();
    assert_eq!(read_to_end(dial.stdout()), b"yours");
    accept("home", &id).fails(1, "no such dial");
}

#[test]
fn a_second_register_replaces_the_first() {
    let home = Home::new(&["home", "office"]);
    let mut first = home.register("home");
    let second = home.register("home");
    assert_eq!(first.next(), json!({"event": "replaced"}));
    assert!(first.session.wait().success());
    let (mut dial, mut accept) = home.joined(&second, "office", "home");
    accept.stdin().write_all(b"second").unwrap();
    assert_eq!(read_to_end(dial.stdout()), b"second");
}

#[test]
fn a_register_gives_up_when_the_running_one_does_not_give_way() {
    let home = Home::new(&["home"]);
    let first = home.register("home");
    first.session.signal(libc::SIGSTOP);
    home.start("home", "noa-hub register")
        .fails(1, "did not give way");
}

#[test]
fn a_register_starts_after_the_first_was_killed() {
    let home = Home::new(&["home", "office"]);
    let mut first = home.register("home");
    first.session.signal(libc::SIGKILL);
    first.session.wait();
    let second = home.register("home");
    let _dial = home.start("office", "noa-hub dial home");
    second.dial_id("office");
}

#[test]
fn a_register_keeps_a_file_that_stands_in_the_place_of_its_socket() {
    let home = Home::new(&["home"]);
    let mut register = home.register("home");
    let socket = home.run_dir().join("home.sock");
    fs::remove_file(&socket).unwrap();
    fs::write(&socket, "kept").unwrap();
    drop(register.session.stdin());
    register.session.fails(1, "is not a socket");
    assert_eq!(fs::read(&socket).unwrap(), b"kept");
    home.start("home", "noa-hub register")
        .fails(1, "is not a socket");
    assert_eq!(fs::read(&socket).unwrap(), b"kept");
}

#[test]
fn list_shows_who_is_online_and_each_change() {
    let home = Home::new(&["home", "office"]);
    let devices = |online: &[(&str, bool)]| {
        let devices: Vec<Value> = online
            .iter()
            .map(|(device, online)| {
                json!({
                    "device": device,
                    "key": key(device),
                    "user": user(device),
                    "online": online,
                })
            })
            .collect();
        json!({"event": "devices", "devices": devices})
    };
    let list = home.events("office", "noa-hub list");
    assert_eq!(list.next(), devices(&[("home", false), ("office", false)]));
    let register = home.register("home");
    assert_eq!(list.next(), devices(&[("home", true), ("office", false)]));
    let other_list = home.events("home", "noa-hub list");
    assert_eq!(
        other_list.next(),
        devices(&[("home", true), ("office", false)])
    );
    register.close();
    assert_eq!(list.next(), devices(&[("home", false), ("office", false)]));
    home.authorize(&["office"]);
    assert_eq!(list.next(), devices(&[("office", false)]));
    list.close();
}

#[test]
fn list_answers_a_caller_whose_stdin_is_already_closed() {
    let home = Home::new(&["home"]);
    let mut command = home.command("home", "noa-hub list");
    let ended = Session(command.stdin(Stdio::null()).spawn().unwrap()).ended();
    assert!(ended.status.success());
    let event: Value = serde_json::from_slice(&ended.stdout).unwrap();
    assert_eq!(event["devices"][0]["device"], "home");
}

#[test]
fn any_other_command_exits_2_and_runs_nothing() {
    let home = Home::new(&["home"]);
    for command in [
        "",
        "sh",
        "noa-hub",
        "noa-hub register; id",
        "noa-hub register && id",
        "noa-hub  register",
        " noa-hub register",
        "noa-hub register ",
        "noa-hub register\nid",
        "noa-hub register --device other",
        "noa-hub list all",
        "noa-hub dial",
        "noa-hub dial home extra",
        "noa-hub dial ../home",
        "noa-hub accept",
        "noa-hub accept 12",
    ] {
        home.start("home", command).fails(2, "refused");
    }
    let mut no_command = home.command("home", "");
    no_command.env_remove("SSH_ORIGINAL_COMMAND");
    Session(no_command.spawn().unwrap()).fails(2, "refused");
    let key = base64("home");
    for arguments in [
        &["session"][..],
        &["session", "--device", "home"],
        &["session", "--device", "home", "--key", &key],
        &["session", "--device", "home", "--key", &key, "--user"],
        &["session", "--device", "home", "--key", &key, "--user", "-x"],
        &[
            "session", "--device", "home", "--key", "AAAA", "--user", "me",
        ],
        &["session", "--device", "../x", "--key", &key, "--user", "me"],
        &[
            "session", "--device", "home", "--key", &key, "--user", "me", "more",
        ],
        &["register"],
    ] {
        let mut hub = Command::new(env!("CARGO_BIN_EXE_noa-hub"));
        hub.args(arguments)
            .env("HOME", &home.0)
            .env("SSH_ORIGINAL_COMMAND", "noa-hub list")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        Session(hub.spawn().unwrap()).fails(2, "usage");
    }
    assert!(!home.0.join(".noa-hub").exists());
}

#[test]
fn a_device_missing_from_the_registry_is_refused() {
    let home = Home::new(&["home"]);
    for command in [
        "noa-hub register".to_owned(),
        "noa-hub dial home".to_owned(),
        format!("noa-hub accept {}", "0".repeat(32)),
        "noa-hub list".to_owned(),
    ] {
        home.start("stranger", &command).fails(1, "not registered");
    }
    fs::remove_file(home.0.join(".ssh/authorized_keys")).unwrap();
    home.start("home", "noa-hub list")
        .fails(1, "not registered");
    assert!(!home.0.join(".noa-hub").exists());
}

#[test]
fn the_run_directory_must_be_private_and_no_symlink() {
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    let home = Home::new(&["home"]);
    home.register("home").close();
    assert_eq!(mode(&home.0.join(".noa-hub")), 0o700);
    assert_eq!(mode(&home.run_dir()), 0o700);

    fs::set_permissions(home.run_dir(), fs::Permissions::from_mode(0o750)).unwrap();
    home.start("home", "noa-hub register")
        .fails(1, "mode 0700 and not a symlink");

    fs::remove_dir_all(home.run_dir()).unwrap();
    let elsewhere = home.0.join("elsewhere");
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&elsewhere)
        .unwrap();
    symlink(&elsewhere, home.run_dir()).unwrap();
    home.start("home", "noa-hub register")
        .fails(1, "mode 0700 and not a symlink");
    assert_eq!(fs::read_dir(elsewhere).unwrap().count(), 0);
}

#[test]
fn a_bad_header_is_refused_and_delays_nobody() {
    let home = Home::new(&["home", "office"]);
    let register = home.register("home");
    let silent = home.connect("home");
    let long = home.connect("home");
    (&long).write_all(&[b'x'; 4096]).unwrap();
    assert_eq!(reply(&long)["reply"], "refused");
    let _dial = home.dial_by_hand("office", "home");
    register.dial_id("office");
    assert_eq!(reply(&silent)["reply"], "refused");
}

#[test]
fn sixteen_dials_wait_and_free_their_places_when_nobody_accepts() {
    let home = Home::new(&["home", "office"]);
    let register = home.register("home");
    let patient = home.start("office", "noa-hub dial home");
    register.dial_id("office");
    let waiting: Vec<UnixStream> = (0..15)
        .map(|_| {
            let dial = home.dial_by_hand("office", "home");
            register.dial_id("office");
            dial
        })
        .collect();
    home.start("office", "noa-hub dial home")
        .fails(1, "too many dials");
    patient.fails(1, "did not accept in time");
    for dial in waiting {
        assert_eq!(reply(&dial)["reply"], "refused");
    }
    let (mut dial, mut accept) = home.joined(&register, "office", "home");
    accept.stdin().write_all(b"free").unwrap();
    assert_eq!(read_to_end(dial.stdout()), b"free");
}

fn allow_many_open_files() {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `limit` is a valid rlimit for both calls.
    unsafe {
        assert_eq!(libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit), 0);
        limit.rlim_cur = limit.rlim_cur.max(limit.rlim_max.min(1024));
        assert_eq!(libc::setrlimit(libc::RLIMIT_NOFILE, &limit), 0);
    }
}

#[test]
fn sixty_four_streams_are_joined_at_once() {
    allow_many_open_files();
    let home = Home::new(&["home", "office"]);
    let register = home.register("home");
    let mut joined: Vec<(UnixStream, UnixStream)> = (0..64)
        .map(|_| {
            let dial = home.dial_by_hand("office", "home");
            let accept = home.accept_by_hand("home", &register.dial_id("office"));
            assert_eq!(reply(&dial)["reply"], "joined");
            assert_eq!(reply(&accept)["reply"], "joined");
            (dial, accept)
        })
        .collect();
    let dial = home.dial_by_hand("office", "home");
    let id = register.dial_id("office");
    let refused = reply(&home.accept_by_hand("home", &id));
    assert!(
        refused["reason"]
            .as_str()
            .unwrap()
            .contains("too many streams")
    );
    joined.pop();
    let deadline = Instant::now() + Duration::from_secs(10);
    while reply(&home.accept_by_hand("home", &id))["reply"] != "joined" {
        assert!(Instant::now() < deadline, "the freed place stays taken");
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(reply(&dial)["reply"], "joined");
}
