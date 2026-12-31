use std::ffi::CString;
use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::Shutdown;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt, symlink};
use std::os::unix::net::UnixStream;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const DEADLINE: Duration = Duration::from_secs(120);
const REVOKED_WITHIN: Duration = Duration::from_secs(2);
const USER: &str = "me";
const HUB: &str = env!("CARGO_BIN_EXE_noa-hub");
/// SHA-256 of the RFC 8709 blob of the key bytes 1 to 32, computed with Python's hashlib.
const KNOWN_KEY: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8g";
const KNOWN_FINGERPRINT: &str = "SHA256:mKqU+0K8OhKmA8bBQi9Rz0Q5l7/g160hIP+rJYSTNj4";

fn key(symbol: char) -> String {
    format!(
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI{}{symbol}",
        "A".repeat(42)
    )
}

fn base64(key: &str) -> &str {
    key.strip_prefix("ssh-ed25519 ").unwrap()
}

fn usual_key(device: &str) -> String {
    key(match device {
        "home" => 'B',
        "office" => 'C',
        "other" => 'D',
        _ => panic!("{device} has no usual key"),
    })
}

fn hub_path() -> String {
    let path = fs::canonicalize(HUB).unwrap();
    let path = path.to_str().unwrap();
    let plain = |c: char| c.is_ascii_alphanumeric() || "/._-".contains(c);
    if path.chars().all(plain) {
        path.to_owned()
    } else {
        format!("'{path}'")
    }
}

fn line(name: &str, key: &str) -> String {
    format!(
        "restrict,command=\"{} session --device {name} --key {} --user {USER}\" {key}",
        hub_path(),
        base64(key)
    )
}

fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path).unwrap().permissions().mode() & 0o7777
}

fn make_fifo(path: &Path) {
    let path = CString::new(path.as_os_str().as_bytes()).unwrap();
    // SAFETY: `path` is a C string for the whole call.
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
}

struct Home(PathBuf);

impl Home {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        loop {
            let number = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("na{}-{number}", std::process::id()));
            match fs::DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => panic!("cannot create {}: {error}", path.display()),
            }
        }
    }

    fn with_keys(text: impl AsRef<[u8]>) -> Self {
        let home = Self::new();
        fs::DirBuilder::new()
            .mode(0o700)
            .create(home.ssh())
            .unwrap();
        fs::write(home.keys_file(), text).unwrap();
        fs::set_permissions(home.keys_file(), fs::Permissions::from_mode(0o600)).unwrap();
        home
    }

    fn enrolled(devices: &[(&str, char)]) -> Self {
        let home = Self::new();
        for (name, symbol) in devices {
            home.enroll(name, &key(*symbol)).succeeds();
        }
        home
    }

    fn ssh(&self) -> PathBuf {
        self.0.join(".ssh")
    }

    fn keys_file(&self) -> PathBuf {
        self.ssh().join("authorized_keys")
    }

    fn keys(&self) -> String {
        fs::read_to_string(self.keys_file()).unwrap()
    }

    fn put_keys(&self, text: &str) {
        let new = self.ssh().join("new");
        fs::write(&new, text).unwrap();
        fs::set_permissions(&new, fs::Permissions::from_mode(0o600)).unwrap();
        fs::rename(new, self.keys_file()).unwrap();
    }

    fn command_of(&self, executable: &Path, arguments: &[&str]) -> Command {
        let mut hub = Command::new(executable);
        hub.args(arguments)
            .env("HOME", &self.0)
            .env_remove("SSH_ORIGINAL_COMMAND")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        hub
    }

    fn hub(&self, arguments: &[&str]) -> Ended {
        Ended(self.command_of(Path::new(HUB), arguments).output().unwrap())
    }

    #[track_caller]
    fn revoke_by(&self, deadline: Instant, name: &str) -> Ended {
        let mut revoke = self.command_of(Path::new(HUB), &["revoke", name]);
        let mut revoke = Unread(revoke.spawn().unwrap());
        let status = ends_before(&mut revoke.0, deadline);
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let pipes = (revoke.0.stdout.take(), revoke.0.stderr.take());
        pipes.0.unwrap().read_to_end(&mut stdout).unwrap();
        pipes.1.unwrap().read_to_end(&mut stderr).unwrap();
        Ended(Output {
            status,
            stdout,
            stderr,
        })
    }

    fn enroll(&self, name: &str, key: &str) -> Ended {
        self.enroll_with_user(name, key, USER)
    }

    fn enroll_with_user(&self, name: &str, key: &str, user: &str) -> Ended {
        self.hub(&["enroll", "--name", name, "--key", key, "--user", user])
    }

    fn replace(&self, name: &str, key: &str) -> Ended {
        self.hub(&[
            "enroll",
            "--name",
            name,
            "--key",
            key,
            "--user",
            USER,
            "--replace",
        ])
    }

    fn list_by_the_forced_command_of(&self, line: &str) -> Ended {
        let command = line.split('"').nth(1).unwrap();
        let mut shell = self.command_of(Path::new("/bin/sh"), &["-c", command]);
        shell.env("SSH_ORIGINAL_COMMAND", "noa-hub list");
        Ended(shell.output().unwrap())
    }

    fn session(&self, device: &str, command: &str) -> Session {
        Session::new(self.spawn_session(device, command))
    }

    fn spawn_session(&self, device: &str, command: &str) -> Child {
        let key = usual_key(device);
        let arguments = ["session", "--device", device, "--key", base64(&key)];
        let mut hub = self.command_of(Path::new(HUB), &arguments);
        hub.args(["--user", USER]);
        hub.env("SSH_ORIGINAL_COMMAND", command)
            .stdin(Stdio::piped());
        hub.spawn().unwrap()
    }

    fn request_by_hand(&self, request: &Value) -> UnixStream {
        let stream = UnixStream::connect(self.0.join(".noa-hub/run/home.sock")).unwrap();
        stream.set_read_timeout(Some(DEADLINE)).unwrap();
        writeln!(&stream, "{request}").unwrap();
        stream
    }

    fn joined_by_hand(&self, register: &Session, from: &str) -> [UnixStream; 2] {
        let sessions = self.0.join(format!(".noa-hub/run/{from}.sessions"));
        let peer = json!({"device": from, "epoch": fs::metadata(sessions).unwrap().len()});
        let dial =
            self.request_by_hand(&json!({"request": "dial", "from": peer, "key": usual_key(from)}));
        let id = register.event()["id"].clone();
        let accept = self.request_by_hand(&json!({"request": "accept", "id": id}));
        for stream in [&dial, &accept] {
            assert_eq!(reply(stream)["reply"], "joined");
        }
        [dial, accept]
    }

    fn register(&self, device: &str) -> Session {
        let register = self.session(device, "noa-hub register");
        assert_eq!(register.event(), json!({"event": "registered"}));
        register
    }

    fn joined(&self, register: &Session, from: &str, to: &str) -> (Session, Session) {
        let dial = self.session(from, &format!("noa-hub dial {to}"));
        let event = register.event();
        assert_eq!(event["from"], from);
        let id = event["id"].as_str().unwrap();
        let accept = self.session(to, &format!("noa-hub accept {id}"));
        let mut stream = (dial, accept);
        pass_a_line(&mut stream);
        stream
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Ended(Output);

impl Ended {
    #[track_caller]
    fn succeeds(self) -> Vec<u8> {
        let stderr = String::from_utf8_lossy(&self.0.stderr);
        assert_eq!(self.0.status.code(), Some(0), "{stderr}");
        assert_eq!(stderr, "");
        self.0.stdout
    }

    #[track_caller]
    fn fails(self, code: i32, reason: &str) {
        let stderr = String::from_utf8(self.0.stderr).unwrap();
        assert_eq!(self.0.status.code(), Some(code), "{stderr}");
        assert_eq!(self.0.stdout, b"");
        assert_eq!(stderr.lines().count(), 1, "{stderr}");
        assert!(stderr.contains(reason), "{stderr}");
    }
}

struct Unread(Child);

impl Drop for Unread {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[track_caller]
fn ends_within(child: &mut Child, time: Duration) -> ExitStatus {
    ends_before(child, Instant::now() + time)
}

#[track_caller]
fn ends_before(child: &mut Child, deadline: Instant) -> ExitStatus {
    until_by(deadline, "the end of a child", || child.try_wait().unwrap())
}

#[track_caller]
fn until_by<T>(deadline: Instant, what: &str, mut ready: impl FnMut() -> Option<T>) -> T {
    loop {
        let found = ready();
        assert!(Instant::now() < deadline, "{what} took too long");
        if let Some(value) = found {
            return value;
        }
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
#[should_panic(expected = "the end of a child took too long")]
fn an_end_seen_after_the_deadline_is_too_late() {
    let mut child = Command::new("true").spawn().unwrap();
    child.wait().unwrap();
    ends_before(&mut child, Instant::now());
}

struct Session {
    child: Child,
    stdin: ChildStdin,
    lines: Receiver<String>,
}

impl Session {
    fn new(mut child: Child) -> Self {
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (line, lines) = mpsc::channel();
        thread::spawn(move || {
            for text in BufReader::new(stdout).lines().map_while(Result::ok) {
                if line.send(text).is_err() {
                    return;
                }
            }
        });
        Self {
            child,
            stdin,
            lines,
        }
    }

    #[track_caller]
    fn line(&self) -> String {
        self.lines.recv_timeout(DEADLINE).expect("a line")
    }

    #[track_caller]
    fn event(&self) -> Value {
        serde_json::from_str(&self.line()).unwrap()
    }

    #[track_caller]
    fn ends_within(&mut self, time: Duration) -> ExitStatus {
        ends_within(&mut self.child, time)
    }

    #[track_caller]
    fn ends_refused(mut self) {
        assert_eq!(self.ends_within(DEADLINE).code(), Some(1));
        let mut stderr = String::new();
        let mut pipe = self.child.stderr.take().unwrap();
        pipe.read_to_string(&mut stderr).unwrap();
        assert!(stderr.contains("not registered"), "{stderr}");
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[track_caller]
fn pass_a_line((one, other): &mut (Session, Session)) {
    writeln!(one.stdin, "question").unwrap();
    assert_eq!(other.line(), "question");
    writeln!(other.stdin, "answer").unwrap();
    assert_eq!(one.line(), "answer");
}

fn copy_of_hub(home: &Home, directory: &str) -> PathBuf {
    let directory = home.0.join(directory);
    fs::create_dir(&directory).unwrap();
    let copy = directory.join("noa-hub");
    let copied = Command::new("cp").arg(HUB).arg(&copy).status().unwrap();
    assert!(copied.success());
    copy
}

#[test]
fn enroll_creates_a_private_directory_and_one_restricted_line() {
    let home = Home::new();
    home.enroll("home-mini", &format!("{} me@home", key('B')))
        .succeeds();
    assert_eq!(home.keys(), format!("{}\n", line("home-mini", &key('B'))));
    assert_eq!(mode(&home.ssh()), 0o700);
    assert_eq!(mode(&home.keys_file()), 0o600);
}

#[test]
fn the_written_line_is_a_key_line_with_the_expected_fingerprint() {
    let home = Home::new();
    let hub = copy_of_hub(&home, "a $dir; with spaces");
    let arguments = [
        "enroll", "--name", "home", "--key", KNOWN_KEY, "--user", USER,
    ];
    Ended(home.command_of(&hub, &arguments).output().unwrap()).succeeds();
    let text = home.keys();
    assert!(text.starts_with("restrict,command=\"'/"), "{text}");
    let listed = Command::new("ssh-keygen")
        .arg("-l")
        .arg("-f")
        .arg(home.keys_file())
        .output()
        .unwrap();
    let listed = String::from_utf8(listed.stdout).unwrap();
    let fields: Vec<&str> = listed.split_whitespace().collect();
    assert_eq!(listed.lines().count(), 1, "{listed}");
    assert_eq!(fields[..2], ["256", KNOWN_FINGERPRINT]);
    assert_eq!(fields.last(), Some(&"(ED25519)"));
}

#[test]
fn sh_runs_the_command_of_the_written_line() {
    let home = Home::new();
    let hub = copy_of_hub(&home, "a $dir; with spaces");
    let arguments = [
        "enroll", "--name", "home", "--key", KNOWN_KEY, "--user", USER,
    ];
    Ended(home.command_of(&hub, &arguments).output().unwrap()).succeeds();
    let listed = home.list_by_the_forced_command_of(&home.keys()).succeeds();
    let event: Value = serde_json::from_slice(&listed).unwrap();
    assert_eq!(event["devices"][0]["device"], "home");
}

#[test]
fn a_path_that_cannot_be_quoted_is_refused() {
    for directory in ["it's", "say \"x\"", "back\\slash", "new\nline"] {
        let home = Home::with_keys("kept");
        let hub = copy_of_hub(&home, directory);
        let arguments = [
            "enroll", "--name", "home", "--key", KNOWN_KEY, "--user", USER,
        ];
        Ended(home.command_of(&hub, &arguments).output().unwrap()).fails(1, "without quotes");
        assert_eq!(home.keys(), "kept");
    }
}

#[test]
fn the_same_name_and_key_again_changes_nothing() {
    let home = Home::enrolled(&[("home", 'B')]);
    let before = fs::metadata(home.keys_file()).unwrap();
    let text = home.keys();
    let register = home.register("home");
    home.enroll("home", &key('B')).succeeds();
    home.replace("home", &key('B')).succeeds();
    assert_eq!(home.keys(), text);
    assert_eq!(
        fs::metadata(home.keys_file()).unwrap().ino(),
        before.ino(),
        "the file was written again"
    );
    let devices = home.hub(&["devices"]).succeeds();
    let devices: Value = serde_json::from_slice(&devices).unwrap();
    assert_eq!(devices["devices"][0]["online"], true);
    drop(register);
}

#[test]
fn the_same_key_changes_the_user_without_replace_and_ends_no_session() {
    let home = Home::enrolled(&[("home", 'B'), ("office", 'C')]);
    let text = home.keys();
    let register = home.register("home");
    let list = home.session("office", "noa-hub list");
    assert_eq!(list.event()["devices"][0]["user"], USER);

    home.enroll_with_user("home", &key('B'), "other").succeeds();
    assert_eq!(
        home.keys(),
        text.replacen(&format!("--user {USER}"), "--user other", 1)
    );
    let listed = list.event();
    assert_eq!(listed["devices"][0]["user"], "other");
    assert_eq!(listed["devices"][0]["online"], true);
    assert_eq!(listed["devices"][1]["user"], USER);
    home.joined(&register, "office", "home");
}

#[test]
fn a_key_in_the_comment_of_another_line_is_no_conflict() {
    let theirs = format!(
        "no-pty,command=\"echo a b\" {} not {}\n",
        key('C'),
        key('B')
    );
    let home = Home::with_keys(&theirs);
    home.enroll("home", &key('B')).succeeds();
    assert_eq!(
        home.keys(),
        format!("{theirs}{}\n", line("home", &key('B')))
    );
    home.enroll("office", &key('C')).fails(1, "has this key");
}

#[test]
fn a_name_changes_its_key_only_with_replace() {
    let home = Home::with_keys("# mine");
    home.enroll("home", &key('B')).succeeds();
    home.enroll("office", &key('C')).succeeds();
    let text = home.keys();
    home.enroll("home", &key('D'))
        .fails(1, "registered with another key");
    assert_eq!(home.keys(), text);

    let mut old = home.register("home");
    let mut other = home.register("office");
    home.replace("home", &key('D')).succeeds();
    assert_eq!(
        home.keys(),
        text.replace(base64(&key('B')), base64(&key('D')))
    );
    assert_eq!(old.ends_within(DEADLINE).signal(), Some(libc::SIGKILL));
    assert!(other.child.try_wait().unwrap().is_none());
}

#[test]
fn a_connection_of_an_old_key_starts_no_session_under_the_name() {
    let home = Home::enrolled(&[("home", 'B')]);
    let old_line = home.keys();
    home.list_by_the_forced_command_of(&old_line).succeeds();

    home.replace("home", &key('C')).succeeds();
    let replaced_line = home.keys();
    home.list_by_the_forced_command_of(&old_line)
        .fails(1, "another key");
    home.list_by_the_forced_command_of(&replaced_line)
        .succeeds();

    home.hub(&["revoke", "home"]).succeeds();
    home.list_by_the_forced_command_of(&replaced_line)
        .fails(1, "not registered");
    home.enroll("home", &key('D')).succeeds();
    for line in [&old_line, &replaced_line] {
        home.list_by_the_forced_command_of(line)
            .fails(1, "another key");
    }
    home.list_by_the_forced_command_of(&home.keys()).succeeds();
}

#[test]
fn a_line_whose_two_keys_differ_is_no_device() {
    let mixed = line("home", &key('B')).replace(&key('B'), &key('C'));
    assert!(mixed.contains(base64(&key('B'))) && mixed.ends_with(&key('C')));
    let home = Home::with_keys(&mixed);
    home.list_by_the_forced_command_of(&mixed)
        .fails(1, "not registered");
    assert_eq!(
        home.hub(&["devices"]).succeeds(),
        b"{\"event\":\"devices\",\"devices\":[]}\n"
    );
    home.hub(&["revoke", "home"]).fails(1, "not registered");
    assert_eq!(home.keys(), mixed);
}

#[test]
fn a_key_of_any_other_line_is_refused_even_with_replace() {
    for text in [
        format!("{} me@laptop\n", key('B')),
        format!("no-pty,command=\"echo a b\"  {}", key('B')),
        format!("{}\n", line("office", &key('B'))),
        format!("{}\n{}\n", line("home", &key('B')), key('B')),
        format!("{}\n{}\n", line("home", &key('C')), key('B')),
    ] {
        let home = Home::with_keys(&text);
        home.enroll("home", &key('B')).fails(1, "has this key");
        home.replace("home", &key('B')).fails(1, "has this key");
        assert_eq!(home.keys(), text);
    }
}

#[test]
fn every_other_byte_survives() {
    let mut text = b"\n# caf\xe9 \xff\r\n\tssh-rsa AAAA= x\n\n\0odd line\nno newline".to_vec();
    for end in [&b""[..], b"\n"] {
        text.extend(end);
        let home = Home::with_keys(&text);
        let read = || fs::read(home.keys_file()).unwrap();
        home.enroll("home", &key('B')).succeeds();
        let with_home = read();
        assert!(with_home.starts_with(&text));
        home.enroll("office", &key('C')).succeeds();
        home.hub(&["revoke", "home"]).succeeds();
        home.enroll("home", &key('B')).succeeds();
        home.hub(&["revoke", "office"]).succeeds();
        assert_eq!(read(), with_home);
        home.hub(&["revoke", "home"]).succeeds();
        assert_eq!(read(), text);
        assert_eq!(mode(&home.keys_file()), 0o600);
        assert_eq!(fs::read_dir(home.ssh()).unwrap().count(), 1);
    }
}

#[test]
fn a_new_file_left_by_a_crash_is_replaced_and_never_followed() {
    let home = Home::with_keys("");
    let outside = home.0.join("outside");
    fs::write(&outside, "kept").unwrap();
    symlink(&outside, home.ssh().join("authorized_keys.noa-hub-new")).unwrap();
    home.enroll("home", &key('B')).succeeds();
    assert_eq!(fs::read(&outside).unwrap(), b"kept");
    assert_eq!(home.keys(), format!("{}\n", line("home", &key('B'))));
    assert!(fs::symlink_metadata(home.keys_file()).unwrap().is_file());
}

#[test]
fn a_file_with_the_name_of_a_new_file_is_kept() {
    let home = Home::with_keys("");
    let names =
        ["", "-0", "-1"].map(|end| home.ssh().join(format!("authorized_keys.noa-hub-new{end}")));
    for name in &names {
        fs::write(name, "theirs").unwrap();
    }
    home.enroll("home", &key('B')).succeeds();
    home.replace("home", &key('C')).succeeds();
    home.hub(&["revoke", "home"]).succeeds();
    for name in &names {
        assert_eq!(fs::read(name).unwrap(), b"theirs");
    }
    assert_eq!(fs::read_dir(home.ssh()).unwrap().count(), 1 + names.len());
}

#[test]
fn no_symlink_and_no_special_file_is_followed() {
    let home = Home::with_keys("kept");
    let outside = home.0.join("outside");
    fs::rename(home.keys_file(), &outside).unwrap();
    symlink(&outside, home.keys_file()).unwrap();
    let refuse = |reason: &str| {
        home.enroll("home", &key('B')).fails(1, reason);
        home.hub(&["revoke", "home"]).fails(1, reason);
    };
    refuse("regular file");
    assert_eq!(fs::read_link(home.keys_file()).unwrap(), outside);

    fs::remove_file(home.keys_file()).unwrap();
    make_fifo(&home.keys_file());
    refuse("regular file");
    fs::remove_file(home.keys_file()).unwrap();

    let real = home.0.join("real");
    fs::rename(home.ssh(), &real).unwrap();
    symlink(&real, home.ssh()).unwrap();
    refuse("not a symlink");
    assert_eq!(fs::read_dir(&real).unwrap().count(), 0);

    fs::remove_file(home.ssh()).unwrap();
    fs::create_dir(home.ssh()).unwrap();
    fs::set_permissions(home.ssh(), fs::Permissions::from_mode(0o770)).unwrap();
    refuse("writable by nobody else");
    assert_eq!(fs::read(&outside).unwrap(), b"kept");
}

#[test]
fn a_keys_file_that_others_can_write_is_refused_and_stays_as_it_is() {
    let text = format!("{}\n{}\n", key('D'), line("home", &key('B')));
    let home = Home::with_keys(&text);
    let set_mode = |mode| {
        fs::set_permissions(home.keys_file(), fs::Permissions::from_mode(mode)).unwrap();
    };
    for unsafe_mode in [0o660, 0o666, 0o620, 0o602] {
        set_mode(unsafe_mode);
        home.enroll("office", &key('C'))
            .fails(1, "writable by nobody else");
        home.hub(&["revoke", "home"])
            .fails(1, "writable by nobody else");
        assert_eq!(home.keys(), text);
        assert_eq!(mode(&home.keys_file()), unsafe_mode);
        assert_eq!(fs::read_dir(home.ssh()).unwrap().count(), 1);
    }
    set_mode(0o644);
    home.enroll("office", &key('C')).succeeds();
    home.hub(&["revoke", "home"]).succeeds();
}

#[test]
fn twenty_enrollments_at_once_all_land() {
    let home = Home::new();
    let devices: Vec<(String, String)> = ('A'..='T')
        .enumerate()
        .map(|(number, symbol)| (format!("device-{number}"), key(symbol)))
        .collect();
    let running: Vec<Child> = devices
        .iter()
        .map(|(name, key)| {
            home.command_of(Path::new(HUB), &["enroll", "--name", name, "--key", key])
                .args(["--user", USER])
                .spawn()
                .unwrap()
        })
        .collect();
    for enroll in running {
        Ended(enroll.wait_with_output().unwrap()).succeeds();
    }
    let text = home.keys();
    let mut found: Vec<&str> = text.lines().collect();
    let mut expected: Vec<String> = devices.iter().map(|(name, key)| line(name, key)).collect();
    found.sort_unstable();
    expected.sort_unstable();
    assert_eq!(found, expected);
}

#[test]
fn devices_prints_one_snapshot() {
    let home = Home::new();
    assert_eq!(
        home.hub(&["devices"]).succeeds(),
        b"{\"event\":\"devices\",\"devices\":[]}\n"
    );
    home.enroll_with_user("home", &key('B'), "First.Last")
        .succeeds();
    home.enroll_with_user("office", &key('C'), "_a+b-c")
        .succeeds();
    let _register = home.register("office");
    let snapshot = home.hub(&["devices"]).succeeds();
    assert_eq!(snapshot.iter().filter(|byte| **byte == b'\n').count(), 1);
    assert_eq!(
        serde_json::from_slice::<Value>(&snapshot).unwrap(),
        json!({"event": "devices", "devices": [
            {"device": "home", "key": key('B'), "user": "First.Last", "online": false},
            {"device": "office", "key": key('C'), "user": "_a+b-c", "online": true},
        ]})
    );
}

#[test]
fn revoke_ends_all_that_the_device_has_open_and_nothing_else() {
    let home = Home::enrolled(&[("home", 'B'), ("office", 'C'), ("other", 'D')]);
    let home_register = home.register("home");
    let mut office_register = home.register("office");
    let mut office_list = home.session("office", "noa-hub list");
    office_list.event();
    let (mut office_dial, mut home_accept) = home.joined(&home_register, "office", "home");
    let (mut home_dial, mut office_accept) = home.joined(&office_register, "home", "office");
    let mut others = home.joined(&home_register, "other", "home");
    let mut waiting = home.session("office", "noa-hub dial home");
    let waiting_id = home_register.event()["id"].as_str().unwrap().to_owned();

    let deadline = Instant::now() + REVOKED_WITHIN;
    home.revoke_by(deadline, "office").succeeds();
    for session in [
        &mut office_register,
        &mut office_list,
        &mut office_dial,
        &mut office_accept,
        &mut waiting,
    ] {
        let status = ends_before(&mut session.child, deadline);
        assert_eq!(status.signal(), Some(libc::SIGKILL));
    }
    for session in [&mut home_accept, &mut home_dial] {
        let status = ends_before(&mut session.child, deadline);
        assert_eq!(status.code(), Some(1));
    }
    let mut late = home.session("home", &format!("noa-hub accept {waiting_id}"));
    assert_eq!(late.ends_within(DEADLINE).code(), Some(1));

    pass_a_line(&mut others);
    let devices = home.hub(&["devices"]).succeeds();
    let devices: Value = serde_json::from_slice(&devices).unwrap();
    let names: Vec<&Value> = devices["devices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|device| &device["device"])
        .collect();
    assert_eq!(names, ["home", "other"]);
    for command in ["register", "dial home", "list"] {
        home.session("office", &format!("noa-hub {command}"))
            .ends_refused();
    }
}

fn flood(session: &mut Child) -> Receiver<()> {
    let mut stdin = session.stdin.take().unwrap();
    let (progress, written) = mpsc::channel();
    thread::spawn(move || {
        while stdin.write_all(&[0; 64 * 1024]).is_ok() {
            let _ = progress.send(());
        }
    });
    written
}

fn wait_until_stalled(written: &Receiver<()>) {
    let mut chunks = 0;
    while written.recv_timeout(Duration::from_secs(2)).is_ok() {
        chunks += 1;
        assert!(chunks < 1024, "nothing slows the writer");
    }
}

#[test]
fn revoke_ends_a_joined_stream_whose_output_nobody_reads() {
    for home_dials in [false, true] {
        for home_input in ["open", "stalled", "closed"] {
            let home = Home::enrolled(&[("home", 'B'), ("office", 'C'), ("other", 'D')]);
            let home_register = home.register("home");
            let office_register = home.register("office");
            let mut others = home.joined(&home_register, "other", "home");
            let (register, from, to) = if home_dials {
                (&office_register, "home", "office")
            } else {
                (&home_register, "office", "home")
            };
            let dial = home.spawn_session(from, &format!("noa-hub dial {to}"));
            let id = register.event()["id"].as_str().unwrap().to_owned();
            let accept = home.spawn_session(to, &format!("noa-hub accept {id}"));
            let (at_home, at_office) = if home_dials {
                (dial, accept)
            } else {
                (accept, dial)
            };
            let [mut at_home, mut at_office] = [at_home, at_office].map(Unread);
            if home_input == "closed" {
                drop(at_home.0.stdin.take());
                let mut answer = Vec::new();
                let mut stdout = at_office.0.stdout.take().unwrap();
                stdout.read_to_end(&mut answer).unwrap();
                assert_eq!(answer, b"");
            }
            wait_until_stalled(&flood(&mut at_office.0));
            if home_input == "stalled" {
                wait_until_stalled(&flood(&mut at_home.0));
            }

            let deadline = Instant::now() + REVOKED_WITHIN;
            home.revoke_by(deadline, "office").succeeds();
            let status = ends_before(&mut at_office.0, deadline);
            assert!(!status.success());
            let status = ends_before(&mut at_home.0, deadline);
            assert_eq!(status.code(), Some(1));
            pass_a_line(&mut others);
        }
    }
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

fn reply(stream: &UnixStream) -> Value {
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap()
}

fn wait_for_the_end_of(mut stream: &UnixStream) {
    let deadline = Instant::now() + DEADLINE;
    stream
        .set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    loop {
        match stream.read(&mut [0]) {
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                assert!(Instant::now() < deadline, "the stream does not end");
            }
            result => return assert_eq!(result.unwrap(), 0),
        }
    }
}

fn write_until_stalled(mut stream: &UnixStream) {
    stream.set_nonblocking(true).unwrap();
    let mut stalled_since = Instant::now();
    while stalled_since.elapsed() < Duration::from_millis(200) {
        match stream.write(&[0; 64 * 1024]) {
            Ok(_) => stalled_since = Instant::now(),
            Err(error) => assert_eq!(error.kind(), ErrorKind::WouldBlock),
        }
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn revoke_frees_the_seats_of_streams_that_stalled_after_a_half_close() {
    allow_many_open_files();
    let home = Home::enrolled(&[("home", 'B'), ("office", 'C'), ("other", 'D')]);
    let register = home.register("home");
    let streams: Vec<[UnixStream; 2]> = (0..64)
        .map(|_| {
            let [dial, accept] = home.joined_by_hand(&register, "office");
            accept.shutdown(Shutdown::Write).unwrap();
            wait_for_the_end_of(&dial);
            [dial, accept]
        })
        .collect();
    write_until_stalled(&streams[0][0]);
    let _waiting = home.session("other", "noa-hub dial home");
    let id = register.event()["id"].clone();
    let accept = || reply(&home.request_by_hand(&json!({"request": "accept", "id": id})));
    let refused = accept();
    assert!(
        refused["reason"]
            .as_str()
            .unwrap()
            .contains("too many streams")
    );

    let deadline = Instant::now() + REVOKED_WITHIN;
    home.revoke_by(deadline, "office").succeeds();
    let is_over = |[dial, _]: &[UnixStream; 2]| {
        dial.set_nonblocking(true).unwrap();
        let result = (&*dial).write(&[0]);
        result.is_err_and(|error| error.kind() == ErrorKind::BrokenPipe)
    };
    until_by(deadline, "the end of office's streams", || {
        streams.iter().all(is_over).then_some(())
    });
    until_by(deadline, "a free seat", || {
        (accept()["reply"] == "joined").then_some(())
    });
}

#[test]
fn revoke_frees_the_one_stalled_seat_among_those_of_another_device() {
    allow_many_open_files();
    for half_closed in [false, true] {
        let home = Home::enrolled(&[("home", 'B'), ("office", 'C'), ("other", 'D')]);
        let register = home.register("home");
        let held: Vec<[UnixStream; 2]> = (0..63)
            .map(|_| home.joined_by_hand(&register, "other"))
            .collect();
        let [dial, accept] = home.joined_by_hand(&register, "office");
        if half_closed {
            accept.shutdown(Shutdown::Write).unwrap();
            wait_for_the_end_of(&dial);
        }
        write_until_stalled(&dial);
        let _waiting = home.session("other", "noa-hub dial home");
        let id = register.event()["id"].clone();
        let take_the_seat =
            || reply(&home.request_by_hand(&json!({"request": "accept", "id": id})));
        let refused = take_the_seat();
        assert!(
            refused["reason"]
                .as_str()
                .unwrap()
                .contains("too many streams")
        );

        let deadline = Instant::now() + REVOKED_WITHIN;
        home.revoke_by(deadline, "office").succeeds();
        until_by(deadline, "the free seat", || {
            (take_the_seat()["reply"] == "joined").then_some(())
        });
        for [mut dial, mut accept] in held {
            dial.write_all(b"x").unwrap();
            let mut byte = [0];
            accept.read_exact(&mut byte).unwrap();
            assert_eq!(&byte, b"x");
        }
    }
}

#[test]
fn a_slow_reader_gets_all_that_was_sent_before_a_clean_end() {
    const LEN: usize = 92 * 1024;
    let home = Home::enrolled(&[("home", 'B'), ("office", 'C')]);
    let register = home.register("home");
    let mut dial = Unread(home.spawn_session("office", "noa-hub dial home"));
    let id = register.event()["id"].as_str().unwrap().to_owned();
    let mut accept = Unread(home.spawn_session("home", &format!("noa-hub accept {id}")));
    drop(accept.0.stdin.take());
    let mut answer = Vec::new();
    let mut stdout = dial.0.stdout.take().unwrap();
    stdout.read_to_end(&mut answer).unwrap();
    assert_eq!(answer, b"");
    let mut stdin = dial.0.stdin.take().unwrap();
    let writer = thread::spawn(move || stdin.write_all(&[7; LEN]).unwrap());
    let slow_until = Instant::now() + Duration::from_secs(2);
    while Instant::now() < slow_until {
        assert_eq!(accept.0.try_wait().unwrap(), None);
        thread::sleep(Duration::from_millis(5));
    }
    let mut bytes = Vec::new();
    let mut slow = accept.0.stdout.take().unwrap();
    slow.read_to_end(&mut bytes).unwrap();
    writer.join().unwrap();
    assert_eq!(ends_within(&mut dial.0, DEADLINE).code(), Some(0));
    assert!(bytes == [7; LEN], "{} bytes arrived", bytes.len());
    assert_eq!(ends_within(&mut accept.0, DEADLINE).code(), Some(0));
}

#[test]
fn revoke_frees_the_places_of_dials_that_wait_at_another_device() {
    let home = Home::enrolled(&[("home", 'B'), ("office", 'C'), ("other", 'D')]);
    let register = home.register("home");
    let mut waiting: Vec<Session> = (0..16)
        .map(|_| {
            let dial = home.session("office", "noa-hub dial home");
            assert_eq!(register.event()["from"], "office");
            dial
        })
        .collect();
    let mut one_too_many = home.session("other", "noa-hub dial home");
    assert_eq!(one_too_many.ends_within(DEADLINE).code(), Some(1));

    let deadline = Instant::now() + REVOKED_WITHIN;
    home.revoke_by(deadline, "office").succeeds();
    for dial in &mut waiting {
        ends_before(&mut dial.child, deadline);
    }
    home.joined(&register, "other", "home");
}

#[test]
fn a_new_key_is_written_only_after_the_sessions_of_the_old_one_ended() {
    let home = Home::enrolled(&[("home", 'B')]);
    let sessions = home.0.join(".noa-hub/run/home.sessions");
    let aside = home.0.join("aside");
    let block = || {
        fs::rename(&sessions, &aside).unwrap();
        fs::create_dir(&sessions).unwrap();
    };
    let unblock = || {
        fs::remove_dir(&sessions).unwrap();
        fs::rename(&aside, &sessions).unwrap();
    };
    let old_keys = home.keys();
    let mut old = home.session("home", "noa-hub list");
    old.event();

    block();
    home.replace("home", &key('C'))
        .fails(1, "cannot end the device's sessions");
    assert_eq!(home.keys(), old_keys);
    unblock();
    home.replace("home", &key('C')).succeeds();
    assert_eq!(old.ends_within(DEADLINE).signal(), Some(libc::SIGKILL));

    home.replace("home", &key('B')).succeeds();
    let mut old = home.session("home", "noa-hub list");
    old.event();
    block();
    home.hub(&["revoke", "home"])
        .fails(1, "cannot end the device's sessions");
    home.enroll("home", &key('C'))
        .fails(1, "cannot end the device's sessions");
    assert_eq!(home.keys(), "");
    unblock();
    home.enroll("home", &key('C')).succeeds();
    assert_eq!(old.ends_within(DEADLINE).signal(), Some(libc::SIGKILL));
}

#[test]
fn revoke_of_an_unknown_name_exits_1() {
    let home = Home::with_keys(format!("{}\n", key('B')));
    home.hub(&["revoke", "home"]).fails(1, "not registered");
    assert_eq!(home.keys(), format!("{}\n", key('B')));
}

#[test]
fn revoke_again_ends_sessions_that_an_interrupted_revoke_left() {
    let home = Home::enrolled(&[("home", 'B')]);
    let mut register = home.register("home");
    home.put_keys("");
    let deadline = Instant::now() + REVOKED_WITHIN;
    home.revoke_by(deadline, "home").fails(1, "not registered");
    let status = ends_before(&mut register.child, deadline);
    assert_eq!(status.signal(), Some(libc::SIGKILL));
}

#[test]
fn a_session_is_refused_when_its_line_goes_after_the_first_check() {
    let home = Home::enrolled(&[("home", 'B')]);
    let text = home.keys();
    let fifo = home.ssh().join("fifo");
    make_fifo(&fifo);
    fs::rename(&fifo, home.keys_file()).unwrap();
    let session = home.session("home", "noa-hub register");
    let mut first_read = fs::OpenOptions::new()
        .write(true)
        .open(home.keys_file())
        .unwrap();
    home.put_keys("");
    first_read.write_all(text.as_bytes()).unwrap();
    drop(first_read);
    session.ends_refused();
}

#[test]
fn revoke_ends_a_session_that_is_still_checking_its_line() {
    let home = Home::enrolled(&[("home", 'B')]);
    let text = home.keys();
    let fifos = ["first", "second"].map(|name| home.ssh().join(name));
    fifos.iter().for_each(|fifo| make_fifo(fifo));
    let open = || {
        fs::OpenOptions::new()
            .write(true)
            .open(home.keys_file())
            .unwrap()
    };
    fs::rename(&fifos[0], home.keys_file()).unwrap();
    let mut session = home.session("home", "noa-hub register");
    let mut first_read = open();
    fs::rename(&fifos[1], home.keys_file()).unwrap();
    first_read.write_all(text.as_bytes()).unwrap();
    drop(first_read);
    let _second_read = open();
    home.put_keys(&text);
    let deadline = Instant::now() + REVOKED_WITHIN;
    home.revoke_by(deadline, "home").succeeds();
    let status = ends_before(&mut session.child, deadline);
    assert_eq!(status.signal(), Some(libc::SIGKILL));
}

#[test]
fn wrong_arguments_exit_2_and_change_nothing() {
    let home = Home::new();
    let good = key('B');
    for arguments in [
        &[][..],
        &["enroll"],
        &["enroll", "--name", "home", "--user", USER],
        &["enroll", "--key", &good, "--user", USER],
        &["enroll", "--name", "home", "--user", USER, "--key"],
        &["enroll", "--name", "home", "--key", &good],
        &["enroll", "--name", "home", "--key", &good, "--user"],
        &[
            "enroll", "--name", "home", "--key", &good, "--user", USER, "more",
        ],
        &[
            "enroll", "--name", "a", "--name", "b", "--key", &good, "--user", USER,
        ],
        &[
            "enroll", "--name", "a", "--key", &good, "--user", USER, "--user", USER,
        ],
        &["revoke"],
        &["revoke", "home", "office"],
        &["devices", "home"],
    ] {
        home.hub(arguments).fails(2, "usage");
    }
    home.enroll("../home", &good).fails(2, "a device name is");
    home.enroll("home", "ssh-rsa AAAA")
        .fails(2, "a device key is");
    for user in [
        "-x", "", "a b", " a", "it's", "a\"b", "a;id", "$HOME", "a\nb",
    ] {
        home.enroll_with_user("home", &good, user)
            .fails(2, "a user name is");
    }
    home.hub(&["revoke", "../home"])
        .fails(2, "a device name is");
    assert_eq!(fs::read_dir(&home.0).unwrap().count(), 0);
}
