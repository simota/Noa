use std::fs::{self, DirBuilder, File};
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{Ipv4Addr, Shutdown, TcpListener};
use std::os::unix::fs::{DirBuilderExt, symlink};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use noa_remote::device::PublicKey;
use noa_remote::hub;
use noa_remote::ssh::{
    Client, DeviceKey, DeviceLink, ForceCommandEndingWithStdin, HubLink, InnerSshd, PrivateDir,
    Process, SshdSession, UserName,
};
use serde_json::Value;

const DEADLINE: Duration = Duration::from_secs(120);
const FORCED: &str = r#"printf 'forced %s' "$SSH_ORIGINAL_COMMAND""#;

fn until<T>(what: &str, mut ready: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + DEADLINE;
    loop {
        if let Some(value) = ready() {
            return value;
        }
        assert!(Instant::now() < deadline, "{what} took over {DEADLINE:?}");
        thread::sleep(Duration::from_millis(10));
    }
}

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        loop {
            let number = NEXT.fetch_add(1, Ordering::Relaxed);
            let name = format!(r#"n{}-{number} %h'$":"#, std::process::id());
            let path = std::env::temp_dir().join(name);
            match DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => panic!("cannot create {}: {error}", path.display()),
            }
        }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Device {
    name: &'static str,
    directory: PrivateDir,
    key: DeviceKey,
}

impl Device {
    fn new(root: &Path, name: &'static str) -> Self {
        Self::in_folder(&root.join(name), name)
    }

    fn in_folder(folder: &Path, name: &'static str) -> Self {
        let directory = PrivateDir::open(folder).unwrap();
        let key = DeviceKey::load_or_create(directory.path()).unwrap();
        Self {
            name,
            directory,
            key,
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.directory.path().join(name)
    }

    fn log(&self, name: &str) -> Stdio {
        File::create(self.path(name)).unwrap().into()
    }

    fn read_log(&self, name: &str) -> String {
        fs::read_to_string(self.path(name)).unwrap()
    }
}

struct Online {
    link: HubLink,
    master: Process,
    sshd: SshdSession,
}

struct Hub {
    home: PathBuf,
    key: DeviceKey,
}

impl Hub {
    fn new(root: &Path, devices: &[&Device]) -> Self {
        let directory = PrivateDir::open(&root.join("hub")).unwrap();
        let home = directory.path().to_owned();
        fs::create_dir(home.join(".ssh")).unwrap();
        let lines: String = devices
            .iter()
            .map(|device| {
                format!(
                    "restrict,command=\"noa-hub session --device {}\" {}\n",
                    device.name,
                    device.key.public()
                )
            })
            .collect();
        fs::write(home.join(".ssh/authorized_keys"), lines).unwrap();
        let key = DeviceKey::load_or_create(&home).unwrap();
        Self { home, key }
    }

    fn connect(&self, device: &Device) -> Online {
        let program = Path::new("/usr/bin/env");
        let home = format!("HOME={}", self.home.display());
        let session = [
            &home,
            env!("CARGO_BIN_EXE_noa-hub"),
            "session",
            "--device",
            device.name,
        ];
        let sshd = InnerSshd::install(
            &PrivateDir::open(&self.home.join(device.name)).unwrap(),
            &self.key,
            &[device.key.public().clone()],
            1,
            &ForceCommandEndingWithStdin::new(program, &session).unwrap(),
        )
        .unwrap_or_else(|error| panic!("{error}"));

        let known_hosts = device.path("hubs");
        let known = format!("[hub.test]:2222 {}\n", self.key.public());
        fs::write(&known_hosts, known).unwrap();
        let link = HubLink::new(
            &Client::new(&device.key).unwrap(),
            &format!("{}@hub.test:2222", UserName::current().unwrap())
                .parse()
                .unwrap(),
            &known_hosts,
            &device.directory,
            "c",
        )
        .unwrap();

        let entrance = PathBuf::from(format!("{}.sock", device.name));
        let listener = UnixListener::bind(self.home.join(&entrance)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let proxy = format!("ProxyCommand=/usr/bin/nc -U {}", entrance.display());
        let mut master = with_options(&link.master(), &["-o", &proxy]);
        master.current_dir(&self.home).stderr(device.log("hub.log"));
        let mut master = Process::spawn(&mut master).unwrap();
        let stream = until("a connection to the hub", || {
            assert!(
                !master.has_ended().unwrap(),
                "{}",
                device.read_log("hub.log")
            );
            listener.accept().ok()
        })
        .0;
        stream.set_nonblocking(false).unwrap();
        let sshd = sshd.serve(stream).unwrap();
        until("the hub's master", || {
            assert!(
                !master.has_ended().unwrap(),
                "{}",
                device.read_log("hub.log")
            );
            link.is_up().unwrap().then_some(())
        });
        Online { link, master, sshd }
    }
}

struct Chain {
    host: Device,
    viewer: Device,
    host_online: Online,
    viewer_online: Online,
    register: (Process, UnixStream),
    events: Receiver<Value>,
}

struct Accepted {
    session: Process,
    sshd: SshdSession,
}

struct Mirror {
    link: DeviceLink,
    master: Process,
    accepted: Accepted,
}

impl Chain {
    fn new(root: &Path) -> Self {
        let host = Device::new(root, "home");
        let viewer = Device::in_folder(&root.join(r"o\"), "office");
        let hub = Hub::new(root, &[&host, &viewer]);
        let host_online = hub.connect(&host);
        let viewer_online = hub.connect(&viewer);
        let register = host_online
            .link
            .open(&hub::Command::Register, host.log("register.log"))
            .unwrap();
        let events = json_lines(register.1.try_clone().unwrap());
        let chain = Self {
            host,
            viewer,
            host_online,
            viewer_online,
            register,
            events,
        };
        assert_eq!(chain.event()["event"], "registered");
        chain
    }

    fn event(&self) -> Value {
        self.events
            .recv_timeout(DEADLINE)
            .unwrap_or_else(|_| panic!("no event: {}", self.host.read_log("register.log")))
    }

    fn device_link(&self, host_key: &PublicKey) -> DeviceLink {
        DeviceLink::new(
            &self.viewer_online.link,
            &self.viewer.directory,
            &"home".parse().unwrap(),
            &UserName::current().unwrap(),
            host_key,
            "i",
        )
        .unwrap()
    }

    fn inner_sshd(&self, approved: &PublicKey, port: u16, script: &str) -> InnerSshd {
        InnerSshd::install(
            &self.host.directory,
            &self.host.key,
            std::slice::from_ref(approved),
            port,
            &ForceCommandEndingWithStdin::new(Path::new("/bin/sh"), &["-c", script]).unwrap(),
        )
        .unwrap_or_else(|error| panic!("{error}"))
    }

    fn accept(&self, sshd: &InnerSshd) -> Accepted {
        let dial = self.event();
        assert_eq!(dial["event"], "dial");
        assert_eq!(dial["from"], "office");
        let id = dial["id"].as_str().unwrap().parse().unwrap();
        let (session, stream) = self
            .host_online
            .link
            .open(&hub::Command::Accept(id), self.host.log("accept.log"))
            .unwrap();
        let sshd = sshd.serve(stream).unwrap();
        Accepted { session, sshd }
    }

    fn mirror(&self, sshd: &InnerSshd) -> Mirror {
        let link = self.device_link(self.host.key.public());
        let mut master = link.start(self.viewer.log("inner.log")).unwrap();
        let accepted = self.accept(sshd);
        until("the inner master", || {
            let log = || self.viewer.read_log("inner.log");
            assert!(!master.has_ended().unwrap(), "{}", log());
            link.is_up().unwrap().then_some(())
        });
        Mirror {
            link,
            master,
            accepted,
        }
    }

    fn refused(&self, link: &DeviceLink, sshd: &InnerSshd) -> String {
        let mut verbose = with_options(&link.master(), &["-v"]);
        verbose.stderr(self.viewer.log("inner.log"));
        let mut master = Process::spawn(&mut verbose).unwrap();
        let _accepted = self.accept(sshd);
        until("the end of a refused connection", || {
            assert!(!link.is_up().unwrap());
            master.has_ended().unwrap().then_some(())
        });
        self.viewer.read_log("inner.log")
    }

    fn inner_ssh(&self, arguments: &[&str]) -> Command {
        let control = self.viewer.path("i");
        let control = control.to_str().unwrap().replace('%', "%%");
        let mut ssh = Command::new("/usr/bin/ssh");
        ssh.args(["-F", "none", "-o", "ProxyCommand=false", "-S", &control])
            .args(arguments)
            .stdin(Stdio::null());
        ssh
    }
}

fn with_options(command: &Command, options: &[&str]) -> Command {
    let mut changed = Command::new(command.get_program());
    changed.args(options).args(command.get_args());
    for (name, value) in command.get_envs() {
        changed.env(name, value.unwrap());
    }
    changed.stdin(Stdio::null()).stdout(Stdio::null());
    changed
}

fn json_lines(stream: UnixStream) -> Receiver<Value> {
    let (event, events) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(stream).lines().map_while(Result::ok) {
            let _ = event.send(serde_json::from_str(&line).unwrap());
        }
    });
    events
}

fn echo_server() -> (u16, Receiver<()>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let (connected, connections): (Sender<()>, _) = mpsc::channel();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let stream = stream.unwrap();
            let _ = connected.send(());
            thread::spawn(move || {
                let _ = std::io::copy(&mut &stream, &mut &stream);
                let _ = stream.shutdown(Shutdown::Write);
            });
        }
    });
    (port, connections)
}

fn echoed(socket: &Path, sent: &[u8]) -> Vec<u8> {
    let stream = UnixStream::connect(socket).unwrap();
    let sending = stream.try_clone().unwrap();
    let sent = sent.to_vec();
    thread::spawn(move || {
        let _ = (&sending).write_all(&sent);
        let _ = sending.shutdown(Shutdown::Write);
    });
    let (done, wait) = mpsc::channel();
    thread::spawn(move || {
        let mut received = Vec::new();
        let end = (&stream).read_to_end(&mut received);
        let _ = done.send((received, end));
    });
    let (received, end) = wait.recv_timeout(DEADLINE).unwrap();
    match end {
        Err(error) if error.kind() != ErrorKind::ConnectionReset => {
            panic!("no end of the echo: {error}")
        }
        _ => received,
    }
}

fn stdout(output: Output) -> String {
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

fn processes() -> Vec<(u32, u32, String)> {
    let output = Command::new("ps")
        .args(["-A", "-o", "pid=,ppid=,stat=,command="])
        .output()
        .unwrap();
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let pid = fields.next()?.parse().ok()?;
            let parent = fields.next()?.parse().ok()?;
            let state = fields.next()?;
            let command: Vec<&str> = fields.collect();
            (!state.starts_with('Z')).then(|| (pid, parent, command.join(" ")))
        })
        .collect()
}

fn tree(roots: &[u32]) -> Vec<(u32, String)> {
    let processes = processes();
    let mut pids = roots.to_vec();
    let mut next = 0;
    while let Some(&pid) = pids.get(next) {
        next += 1;
        let children = processes.iter().filter(|process| process.1 == pid);
        pids.extend(children.map(|process| process.0));
    }
    processes
        .into_iter()
        .filter(|process| pids.contains(&process.0))
        .map(|(pid, _, command)| (pid, command))
        .collect()
}

#[test]
fn an_echo_comes_back_through_both_layers_and_only_from_the_permitted_port() {
    let temp = TempDir::new();
    let chain = Chain::new(&temp.0);
    let (port, _connections) = echo_server();
    let (other_port, other_connections) = echo_server();
    let sshd = chain.inner_sshd(chain.viewer.key.public(), port, FORCED);
    let mirror = chain.mirror(&sshd);

    let sent: Vec<u8> = (0..1_000_000u32).map(|n| (n % 251) as u8).collect();
    let directory = &chain.viewer.directory;
    let socket = chain.viewer.path("e");
    mirror.link.forward(directory, "e", port).unwrap();
    assert!(echoed(&socket, &sent) == sent);

    let other = chain.viewer.path("o");
    mirror.link.forward(directory, "o", other_port).unwrap();
    assert_eq!(echoed(&other, b"refused"), b"");
    assert!(other_connections.try_recv().is_err());
    assert_eq!(echoed(&socket, b"still up"), b"still up");

    let mut master = mirror.master;
    mirror.link.stop().unwrap();
    until("the end of a stopped master", || {
        master.has_ended().unwrap().then_some(())
    });
    assert!(!mirror.link.is_up().unwrap());
}

#[test]
fn a_link_comes_up_again_on_the_sockets_of_a_dropped_one() {
    let temp = TempDir::new();
    let chain = Chain::new(&temp.0);
    let (port, _connections) = echo_server();
    let sshd = chain.inner_sshd(chain.viewer.key.public(), port, FORCED);
    let socket = chain.viewer.path("e");
    for text in [b"first", b"again"] {
        let mirror = chain.mirror(&sshd);
        let directory = &chain.viewer.directory;
        mirror.link.forward(directory, "e", port).unwrap();
        assert_eq!(echoed(&socket, text), text);
        drop(mirror);
        assert!(socket.exists());
    }
}

#[test]
fn a_key_that_is_not_approved_is_refused() {
    let temp = TempDir::new();
    let chain = Chain::new(&temp.0);
    let stranger = Device::new(&temp.0, "stranger");
    let sshd = chain.inner_sshd(stranger.key.public(), 1, FORCED);
    let log = chain.refused(&chain.device_link(chain.host.key.public()), &sshd);
    assert!(log.contains("Offering public key"), "{log}");
    assert!(log.contains("Permission denied (publickey)"), "{log}");
}

#[test]
fn an_install_that_fails_leaves_the_running_one_as_it_was() {
    let temp = TempDir::new();
    let chain = Chain::new(&temp.0);
    let stranger = Device::new(&temp.0, "stranger");
    let install = |approved: &Device, port| {
        InnerSshd::install(
            &chain.host.directory,
            &chain.host.key,
            &[approved.key.public().clone()],
            port,
            &ForceCommandEndingWithStdin::new(Path::new("/usr/bin/true"), &[]).unwrap(),
        )
    };
    let sshd = install(&chain.viewer, 1).unwrap();
    assert!(install(&stranger, 0).is_err());
    drop(chain.mirror(&sshd));

    let sshd = install(&stranger, 1).unwrap();
    assert!(install(&chain.viewer, 0).is_err());
    let log = chain.refused(&chain.device_link(chain.host.key.public()), &sshd);
    assert!(log.contains("Permission denied (publickey)"), "{log}");
}

#[cfg(target_os = "macos")]
struct Locked(PathBuf);

#[cfg(target_os = "macos")]
impl Locked {
    fn new(path: PathBuf) -> Self {
        Self::change("uchg", &path);
        Self(path)
    }

    fn change(flag: &str, path: &Path) {
        let mut chflags = Command::new("/usr/bin/chflags");
        assert!(chflags.arg(flag).arg(path).status().unwrap().success());
    }
}

#[cfg(target_os = "macos")]
impl Drop for Locked {
    fn drop(&mut self) {
        Self::change("nouchg", &self.0);
    }
}

#[cfg(target_os = "macos")]
#[test]
fn an_install_that_cannot_replace_the_config_leaves_its_approved_keys() {
    let temp = TempDir::new();
    let chain = Chain::new(&temp.0);
    let stranger = Device::new(&temp.0, "stranger");
    let install = |approved: &Device, port| {
        InnerSshd::install(
            &chain.host.directory,
            &chain.host.key,
            &[approved.key.public().clone()],
            port,
            &ForceCommandEndingWithStdin::new(Path::new("/usr/bin/true"), &[]).unwrap(),
        )
    };
    let sshd = install(&chain.viewer, 1).unwrap();
    let locked = Locked::new(chain.host.path("sshd_config"));
    let error = install(&stranger, 2).unwrap_err();
    assert!(
        matches!(error, noa_remote::ssh::SshError::Io { .. }),
        "{error}"
    );
    drop(chain.mirror(&sshd));
    drop(locked);

    let sshd = install(&stranger, 1).unwrap();
    let _locked = Locked::new(chain.host.path("sshd_config"));
    let error = install(&chain.viewer, 2).unwrap_err();
    assert!(
        matches!(error, noa_remote::ssh::SshError::Io { .. }),
        "{error}"
    );
    let log = chain.refused(&chain.device_link(chain.host.key.public()), &sshd);
    assert!(log.contains("Permission denied (publickey)"), "{log}");
}

#[test]
fn a_known_key_in_a_file_that_is_not_ours_alone_is_never_used() {
    let temp = TempDir::new();
    let chain = Chain::new(&temp.0);
    let expected = Device::new(&temp.0, "expected");
    let outside = temp.0.join("outside");
    let know = |key: &PublicKey| fs::write(&outside, format!("noa-home {key}\n")).unwrap();
    know(expected.key.public());
    symlink(&outside, chain.viewer.path("home.known_hosts")).unwrap();
    let link = chain.device_link(expected.key.public());
    know(chain.host.key.public());
    let sshd = chain.inner_sshd(chain.viewer.key.public(), 1, FORCED);
    let log = chain.refused(&link, &sshd);
    assert!(log.contains("Host key verification failed"), "{log}");
}

#[test]
fn a_host_with_another_key_is_refused_before_anything_is_sent() {
    let temp = TempDir::new();
    let chain = Chain::new(&temp.0);
    let expected = Device::new(&temp.0, "expected");
    let sshd = chain.inner_sshd(chain.viewer.key.public(), 1, FORCED);
    let link = chain.device_link(expected.key.public());
    let _later = chain.device_link(chain.host.key.public());
    let log = chain.refused(&link, &sshd);
    assert!(log.contains("Host key verification failed"), "{log}");
    assert!(!log.contains("Offering public key"), "{log}");
    assert!(!log.contains("Authentications that can continue"), "{log}");
}

#[test]
fn every_inner_command_is_the_forced_one() {
    let temp = TempDir::new();
    let chain = Chain::new(&temp.0);
    let sshd = chain.inner_sshd(chain.viewer.key.public(), 1, FORCED);
    let _mirror = chain.mirror(&sshd);
    let touched = chain.host.path("touched");
    let asked = format!("touch '{}'", touched.file_name().unwrap().display());
    let run = |arguments: &[&str]| stdout(chain.inner_ssh(arguments).output().unwrap());
    assert_eq!(run(&["-T", "home", &asked]), format!("forced {asked}"));
    assert_eq!(run(&["-T", "home"]), "forced ");
    let subsystem = chain.inner_ssh(&["-s", "home", "sftp"]).output().unwrap();
    assert!(!subsystem.status.success(), "{subsystem:?}");
}

#[test]
fn a_session_on_the_hub_never_connects_without_the_master() {
    let temp = TempDir::new();
    let chain = Chain::new(&temp.0);
    drop(chain.viewer_online.master);
    let (mut session, _stream) = chain
        .viewer_online
        .link
        .open(&hub::Command::List, chain.viewer.log("list.log"))
        .unwrap();
    until("the end of a session without a master", || {
        session.has_ended().unwrap().then_some(())
    });
    let log = chain.viewer.read_log("list.log");
    assert!(log.contains("Connection closed"), "{log}");
}

struct ForcedSession {
    viewer: Child,
    _stdin: ChildStdin,
    running: Vec<(u32, String)>,
}

fn session_reading_stdin_to_its_end(chain: &Chain, mirror: &Mirror) -> ForcedSession {
    let mut viewer = chain.inner_ssh(&["-T", "home"]);
    viewer.stdin(Stdio::piped()).stdout(Stdio::piped());
    let mut viewer = viewer.spawn().unwrap();
    let stdin = viewer.stdin.take().unwrap();
    let mut line = String::new();
    BufReader::new(viewer.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert_eq!(line, "started\n");
    let running = until("the forced command", || {
        let inner = tree(&[mirror.accepted.sshd.id()]);
        inner
            .iter()
            .any(|(_, command)| command == "cat")
            .then_some(inner)
    });
    ForcedSession {
        viewer,
        _stdin: stdin,
        running,
    }
}

const READS_STDIN_TO_ITS_END: &str = "echo started; cat; exit 0";

#[test]
fn a_viewer_that_leaves_first_ends_sshd_and_the_forced_command() {
    let temp = TempDir::new();
    let chain = Chain::new(&temp.0);
    let sshd = chain.inner_sshd(chain.viewer.key.public(), 1, READS_STDIN_TO_ITS_END);
    let mut mirror = chain.mirror(&sshd);
    let mut session = session_reading_stdin_to_its_end(&chain, &mirror);

    mirror.link.stop().unwrap();
    session.viewer.wait().unwrap();
    until("the end of the inner sshd", || {
        mirror.accepted.sshd.has_ended().unwrap().then_some(())
    });
    gone(&session.running);
}

#[test]
fn a_host_that_drops_first_ends_sshd_and_the_forced_command() {
    let temp = TempDir::new();
    let chain = Chain::new(&temp.0);
    let sshd = chain.inner_sshd(chain.viewer.key.public(), 1, READS_STDIN_TO_ITS_END);
    let mirror = chain.mirror(&sshd);
    let mut session = session_reading_stdin_to_its_end(&chain, &mirror);

    drop(mirror.accepted.sshd);
    gone(&session.running);
    drop(mirror.master);
    session.viewer.wait().unwrap();
}

#[test]
fn dropping_the_handles_leaves_no_child() {
    let temp = TempDir::new();
    let chain = Chain::new(&temp.0);
    let script = "echo started; sleep 600; echo no";
    let sshd = chain.inner_sshd(chain.viewer.key.public(), 1, script);
    let mirror = chain.mirror(&sshd);

    let mut session = chain.inner_ssh(&["-T", "home"]);
    session.stdout(Stdio::piped());
    let mut session = session.spawn().unwrap();
    let mut line = String::new();
    BufReader::new(session.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert_eq!(line, "started\n");

    let running = until("the forced command", || {
        let inner = tree(&[mirror.accepted.sshd.id()]);
        inner
            .iter()
            .any(|(_, command)| command == "sleep 600")
            .then_some(inner)
    });
    let sshd = mirror.accepted.sshd;
    drop(sshd);
    gone(&running);

    let rest = tree(&[
        mirror.master.id(),
        mirror.accepted.session.id(),
        chain.register.0.id(),
        chain.host_online.master.id(),
        chain.host_online.sshd.id(),
        chain.viewer_online.master.id(),
        chain.viewer_online.sshd.id(),
    ]);
    let hub = env!("CARGO_BIN_EXE_noa-hub");
    assert!(rest.iter().any(|(_, command)| command.starts_with(hub)));
    drop((mirror.master, mirror.accepted.session, chain));
    gone(&rest);
    session.wait().unwrap();
}

fn gone(before: &[(u32, String)]) {
    assert!(!before.is_empty());
    until("the end of every child", || {
        let now = processes();
        let left = |old: &(u32, String)| now.iter().any(|new| (new.0, &new.2) == (old.0, &old.1));
        (!before.iter().any(left)).then_some(())
    });
}
