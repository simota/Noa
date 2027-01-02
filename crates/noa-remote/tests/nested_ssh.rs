use std::fs::{self, DirBuilder, File};
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, TcpListener};
use std::num::NonZeroU16;
use std::os::fd::OwnedFd;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use noa_remote::device::PublicKey;
use noa_remote::hub;
use noa_remote::registry;
use noa_remote::ssh::{
    Client, DeviceKey, DeviceLink, ForceCommandEndingWithStdin, HubLink, InnerSshd, PrivateDir,
    Process, SshError, SshdSession, UserName,
};
use serde_json::{Value, json};

const DEADLINE: Duration = Duration::from_secs(120);
const SILENT_PEER_GONE_WITHIN: Duration = Duration::from_secs(30);
const HUB: &str = env!("CARGO_BIN_EXE_noa-hub");
const FORCED: &str = r#"printf 'forced %s' "$SSH_ORIGINAL_COMMAND""#;

fn until<T>(what: &str, ready: impl FnMut() -> Option<T>) -> T {
    until_by(Instant::now() + DEADLINE, what, ready)
}

fn until_by<T>(deadline: Instant, what: &str, mut ready: impl FnMut() -> Option<T>) -> T {
    loop {
        let found = ready();
        assert!(Instant::now() < deadline, "{what} took too long");
        if let Some(value) = found {
            return value;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
#[should_panic(expected = "it took too long")]
fn a_success_after_the_deadline_is_too_late() {
    until_by(Instant::now(), "it", || Some(()));
}

struct Running {
    child: Child,
    stdout: UnixStream,
}

impl Running {
    fn start(mut command: Command) -> Self {
        let (stdout, theirs) = UnixStream::pair().unwrap();
        stdout.set_read_timeout(Some(DEADLINE)).unwrap();
        let child = command.stdout(OwnedFd::from(theirs)).spawn().unwrap();
        Self { child, stdout }
    }

    fn line(&self) -> String {
        let mut line = String::new();
        BufReader::new(&self.stdout).read_line(&mut line).unwrap();
        line
    }

    fn end(&mut self) -> ExitStatus {
        until("the end of a child", || self.child.try_wait().unwrap())
    }

    fn output(mut self) -> (String, ExitStatus) {
        let mut text = Vec::new();
        self.stdout.read_to_end(&mut text).unwrap();
        (String::from_utf8_lossy(&text).into_owned(), self.end())
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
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

    fn new_directory(&self) -> PrivateDir {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        PrivateDir::open(&self.path(&number.to_string())).unwrap()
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
    address: TcpListener,
}

impl Hub {
    fn new(root: &Path, devices: &[&Device]) -> Self {
        let directory = PrivateDir::open(&root.join("hub")).unwrap();
        let home = directory.path().to_owned();
        for device in devices {
            let enrolled = registry::Device {
                name: device.name.parse().unwrap(),
                key: device.key.public().clone(),
                user: UserName::current().unwrap(),
            };
            hub::enroll(&enrolled, Path::new(HUB), false, &home).unwrap();
        }
        let key = DeviceKey::load_or_create(&home).unwrap();
        let address = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        address.set_nonblocking(true).unwrap();
        Self { home, key, address }
    }

    fn was_called_directly(&self) -> bool {
        match self.address.accept() {
            Err(error) if error.kind() == ErrorKind::WouldBlock => false,
            called => {
                called.unwrap();
                true
            }
        }
    }

    fn forced_command(&self, key: &PublicKey) -> String {
        let keys = fs::read_to_string(self.home.join(".ssh/authorized_keys")).unwrap();
        let line = keys.lines().find(|line| line.ends_with(&key.to_string()));
        line.unwrap().split('"').nth(1).unwrap().to_owned()
    }

    fn request(&self, request: &Value) -> UnixStream {
        let stream = UnixStream::connect(self.home.join(".noa-hub/run/home.sock")).unwrap();
        stream.set_read_timeout(Some(DEADLINE)).unwrap();
        writeln!(&stream, "{request}").unwrap();
        stream
    }

    fn connect(&self, device: &Device) -> Online {
        let program = Path::new("/usr/bin/env");
        let home = format!("HOME={}", self.home.display());
        let command = self.forced_command(device.key.public());
        let session = [&home, "/bin/sh", "-c", &command];
        let sshd = InnerSshd::install(
            &PrivateDir::open(&self.home.join(device.name)).unwrap(),
            &self.key,
            &[device.key.public().clone()],
            1,
            &ForceCommandEndingWithStdin::new(program, &session).unwrap(),
        )
        .unwrap_or_else(|error| panic!("{error}"));

        let known_hosts = device.path("hubs");
        let port = self.address.local_addr().unwrap().port();
        let known = format!("[127.0.0.1]:{port} {}\n", self.key.public());
        fs::write(&known_hosts, known).unwrap();
        let link = HubLink::new(
            &Client::new(&device.key).unwrap(),
            &format!("{}@127.0.0.1:{port}", UserName::current().unwrap())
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
    hub: Hub,
}

struct Route {
    directory: PrivateDir,
    link: DeviceLink,
}

impl Route {
    fn ssh(&self, arguments: &[&str]) -> Command {
        let control = self.directory.path().join("i");
        let control = control.to_str().unwrap().replace('%', "%%");
        let mut ssh = Command::new("/usr/bin/ssh");
        ssh.args(["-F", "none", "-o", "ProxyCommand=false", "-S", &control])
            .args(arguments)
            .stdin(Stdio::null());
        ssh
    }
}

struct Accepted {
    session: Process,
    sshd: SshdSession,
}

struct Mirror {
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
            hub,
        };
        assert_eq!(chain.event()["event"], "registered");
        chain
    }

    fn event(&self) -> Value {
        self.events
            .recv_timeout(DEADLINE)
            .unwrap_or_else(|_| panic!("no event: {}", self.host.read_log("register.log")))
    }

    fn route(&self, host_key: &PublicKey) -> Route {
        let directory = self.viewer.new_directory();
        let link = DeviceLink::new(
            &self.viewer_online.link,
            &directory,
            &"home".parse().unwrap(),
            &UserName::current().unwrap(),
            host_key,
            "i",
        )
        .unwrap();
        Route { directory, link }
    }

    fn inner_sshd(&self, approved: &PublicKey, port: u16, script: &str) -> InnerSshd {
        InnerSshd::install(
            &self.host.new_directory(),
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

    fn take_a_seat(&self) -> Result<[UnixStream; 2], String> {
        let sessions = self.hub.home.join(".noa-hub/run/office.sessions");
        let from = json!({"device": "office", "epoch": fs::metadata(sessions).unwrap().len()});
        let key = self.viewer.key.public().to_string();
        let dial = self
            .hub
            .request(&json!({"request": "dial", "from": from, "key": key}));
        let id = self.event()["id"].clone();
        let accept = self.hub.request(&json!({"request": "accept", "id": id}));
        let mut line = String::new();
        BufReader::new(&accept).read_line(&mut line).unwrap();
        let reply: Value = serde_json::from_str(&line).unwrap();
        match reply["reason"].as_str() {
            Some(reason) => Err(reason.to_owned()),
            None => {
                assert_eq!(reply["reply"], "joined");
                Ok([dial, accept])
            }
        }
    }

    fn hub_processes(&self) -> Vec<(u32, String)> {
        let sshds = [&self.host_online, &self.viewer_online].map(|online| online.sshd.id());
        let mut processes = tree(&sshds);
        processes.retain(|(_, command)| command.starts_with(HUB));
        processes
    }

    fn mirror(&self, route: &Route, sshd: &InnerSshd) -> Mirror {
        let mut master = route.link.start(self.viewer.log("inner.log")).unwrap();
        let accepted = self.accept(sshd);
        until("the inner master", || {
            let log = || self.viewer.read_log("inner.log");
            assert!(!master.has_ended().unwrap(), "{}", log());
            route.link.is_up().unwrap().then_some(())
        });
        Mirror { master, accepted }
    }

    fn connects(&self, route: &Route, sshd: &InnerSshd) -> (bool, String) {
        let mut verbose = with_options(&route.link.master(), &["-v"]);
        verbose.stderr(self.viewer.log("inner.log"));
        let mut master = Process::spawn(&mut verbose).unwrap();
        let _accepted = self.accept(sshd);
        let connected = until("a connection or its end", || {
            if master.has_ended().unwrap() {
                return Some(false);
            }
            route.link.is_up().unwrap().then_some(true)
        });
        (connected, self.viewer.read_log("inner.log"))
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

struct EchoServer {
    port: u16,
    ending: Arc<AtomicBool>,
    accepting: Option<JoinHandle<()>>,
}

impl EchoServer {
    fn start() -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let ending = Arc::new(AtomicBool::new(false));
        let accepting = thread::spawn({
            let ending = Arc::clone(&ending);
            move || {
                let mut served = Vec::new();
                while !ending.load(Ordering::Relaxed) {
                    let Ok((stream, _)) = listener.accept() else {
                        thread::sleep(Duration::from_millis(10));
                        continue;
                    };
                    stream.set_nonblocking(false).unwrap();
                    let stream = Arc::new(stream);
                    let echo = thread::spawn({
                        let stream = Arc::clone(&stream);
                        move || {
                            let _ = std::io::copy(&mut &*stream, &mut &*stream);
                            let _ = stream.shutdown(Shutdown::Write);
                        }
                    });
                    served.push((stream, echo));
                }
                for (stream, echo) in served {
                    let _ = stream.shutdown(Shutdown::Both);
                    let _ = echo.join();
                }
            }
        });
        Self {
            port,
            ending,
            accepting: Some(accepting),
        }
    }
}

impl Drop for EchoServer {
    fn drop(&mut self) {
        self.ending.store(true, Ordering::Relaxed);
        if let Some(accepting) = self.accepting.take() {
            let _ = accepting.join();
        }
    }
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

fn processes() -> Vec<(u32, u32, String)> {
    let mut ps = Command::new("ps");
    ps.args(["-A", "-o", "pid=,ppid=,stat=,command="]);
    let (listed, status) = Running::start(ps).output();
    assert!(status.success(), "{listed}");
    listed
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
    let echo = EchoServer::start();
    let sshd = chain.inner_sshd(chain.viewer.key.public(), echo.port, FORCED);
    let route = chain.route(chain.host.key.public());
    let mut mirror = chain.mirror(&route, &sshd);
    let Route { directory, link } = &route;

    let sent: Vec<u8> = (0..1_000_000u32).map(|n| (n % 251) as u8).collect();
    let socket = directory.path().join("e");
    link.forward(directory, "e", echo.port).unwrap();
    assert!(echoed(&socket, &sent) == sent);

    let refused = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    refused.set_nonblocking(true).unwrap();
    let port = refused.local_addr().unwrap().port();
    link.forward(directory, "o", port).unwrap();
    assert_eq!(echoed(&directory.path().join("o"), b"refused"), b"");
    assert_eq!(refused.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    assert_eq!(echoed(&socket, b"still up"), b"still up");

    link.stop().unwrap();
    until("the end of a stopped master", || {
        mirror.master.has_ended().unwrap().then_some(())
    });
    assert!(!link.is_up().unwrap());
}

/// OpenSSH `channel_input_open_failure` and `reason2txt`: what the client writes when the
/// server does not permit the destination of a forward.
const NOT_PERMITTED: &str = "open failed: administratively prohibited";

#[test]
fn a_forward_reaches_localhost_and_no_other_host() {
    let temp = TempDir::new();
    let chain = Chain::new(&temp.0);
    let echo = EchoServer::start();
    let sshd = chain.inner_sshd(chain.viewer.key.public(), 1, FORCED);
    let route = chain.route(chain.host.key.public());
    let _mirror = chain.mirror(&route, &sshd);
    let refusals = || {
        let log = chain.viewer.read_log("inner.log");
        log.matches(NOT_PERMITTED).count()
    };
    let echo_through = |name: &str, destination: &str| {
        let local = chain.viewer.path(name);
        let socket = local.to_str().unwrap().replace('%', "%%");
        let socket = socket.replace('\\', r"\\").replace(':', r"\:");
        let forward = format!("{socket}:{destination}:{}", echo.port);
        let ssh = route.ssh(&["-O", "forward", "-L", &forward, "home"]);
        let (_, status) = Running::start(ssh).output();
        assert!(status.success(), "{destination}");
        echoed(&local, b"hello")
    };
    assert_eq!(echo_through("l", "localhost"), b"hello");
    assert_eq!(refusals(), 0);
    let others = ["192.0.2.1", "noa.invalid", "0.0.0.0", "127.0.0.1"];
    for (number, other) in others.into_iter().enumerate() {
        assert_eq!(echo_through(&format!("o{number}"), other), b"", "{other}");
        until("the refusal", || (refusals() == number + 1).then_some(()));
    }
}

#[test]
fn a_forward_that_cannot_have_both_addresses_keeps_neither() {
    let temp = TempDir::new();
    let chain = Chain::new(&temp.0);
    let sshd = chain.inner_sshd(chain.viewer.key.public(), 1, FORCED);
    let route = chain.route(chain.host.key.public());
    let _mirror = chain.mirror(&route, &sshd);
    let (v4, v6) = (
        IpAddr::from(Ipv4Addr::LOCALHOST),
        IpAddr::from(Ipv6Addr::LOCALHOST),
    );
    for (taken, other) in [(v4, v6), (v6, v4)] {
        let program = TcpListener::bind((taken, 0)).unwrap();
        let port = program.local_addr().unwrap().port();
        let host_port = NonZeroU16::new(1).unwrap();
        let error = route.link.forward_loopback(port, host_port).unwrap_err();
        assert!(matches!(error, SshError::Failed { .. }), "{error}");
        until("the other address", || {
            TcpListener::bind((other, port)).ok()
        });
    }
}

#[test]
fn a_link_comes_up_again_on_the_sockets_of_a_dropped_one() {
    let temp = TempDir::new();
    let chain = Chain::new(&temp.0);
    let echo = EchoServer::start();
    let sshd = chain.inner_sshd(chain.viewer.key.public(), echo.port, FORCED);
    let route = chain.route(chain.host.key.public());
    let socket = route.directory.path().join("e");
    for text in [b"first", b"again"] {
        let mirror = chain.mirror(&route, &sshd);
        route
            .link
            .forward(&route.directory, "e", echo.port)
            .unwrap();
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
    let route = chain.route(chain.host.key.public());
    for (approved, expected) in [(&stranger, false), (&chain.viewer, true)] {
        let sshd = chain.inner_sshd(approved.key.public(), 1, FORCED);
        let (connected, log) = chain.connects(&route, &sshd);
        assert_eq!(connected, expected, "{log}");
    }
}

/// RFC 4253, section 7.3: what a client sends after the key exchange, its user name and
/// key included, comes after this message.
const KEYS_TAKEN_INTO_USE: &str = "SSH2_MSG_NEWKEYS sent";

#[test]
fn a_host_with_another_key_is_refused_before_anything_is_sent() {
    let temp = TempDir::new();
    let chain = Chain::new(&temp.0);
    let other = Device::new(&temp.0, "other");
    let sshd = chain.inner_sshd(chain.viewer.key.public(), 1, FORCED);
    for (host, expected) in [(&other, false), (&chain.host, true)] {
        let (connected, log) = chain.connects(&chain.route(host.key.public()), &sshd);
        assert_eq!(connected, expected, "{log}");
        assert_eq!(log.contains(KEYS_TAKEN_INTO_USE), expected, "{log}");
    }
}

#[test]
fn every_inner_command_is_the_forced_one() {
    let temp = TempDir::new();
    let chain = Chain::new(&temp.0);
    let sshd = chain.inner_sshd(chain.viewer.key.public(), 1, FORCED);
    let route = chain.route(chain.host.key.public());
    let _mirror = chain.mirror(&route, &sshd);
    let run = |arguments: &[&str]| Running::start(route.ssh(arguments)).output();
    let (text, status) = run(&["-T", "home", "echo the viewer chose this"]);
    assert_eq!(text, "forced echo the viewer chose this");
    assert!(status.success());
    let (text, status) = run(&["-T", "home"]);
    assert_eq!(text, "forced ");
    assert!(status.success());
    let (text, status) = run(&["-s", "home", "sftp"]);
    assert_eq!(text, "");
    assert!(!status.success());
}

#[test]
fn a_session_on_the_hub_never_connects_without_the_master() {
    let temp = TempDir::new();
    let chain = Chain::new(&temp.0);
    drop(chain.viewer_online.master);
    let (mut session, mut stream) = chain
        .viewer_online
        .link
        .open(&hub::Command::List, chain.viewer.log("list.log"))
        .unwrap();
    until("the end of a session without a master", || {
        assert!(!chain.hub.was_called_directly());
        session.has_ended().unwrap().then_some(())
    });
    assert!(!chain.hub.was_called_directly());
    stream.set_nonblocking(true).unwrap();
    let received = until("the end of the stream", || match stream.read(&mut [0]) {
        Err(error) if error.kind() == ErrorKind::WouldBlock => None,
        read => Some(read.unwrap()),
    });
    assert_eq!(received, 0);
}

struct ForcedSession {
    viewer: Running,
    _stdin: ChildStdin,
    running: Vec<(u32, String)>,
}

fn session_reading_stdin_to_its_end(route: &Route, mirror: &Mirror) -> ForcedSession {
    let mut viewer = route.ssh(&["-T", "home"]);
    viewer.stdin(Stdio::piped());
    let mut viewer = Running::start(viewer);
    let stdin = viewer.child.stdin.take().unwrap();
    assert_eq!(viewer.line(), "started\n");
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
    let route = chain.route(chain.host.key.public());
    let mut mirror = chain.mirror(&route, &sshd);
    let mut session = session_reading_stdin_to_its_end(&route, &mirror);

    route.link.stop().unwrap();
    session.viewer.end();
    until("the end of the inner sshd", || {
        mirror.accepted.sshd.has_ended().unwrap().then_some(())
    });
    gone(&session.running);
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
fn a_viewer_that_dies_silently_frees_its_seat() {
    allow_many_open_files();
    let temp = TempDir::new();
    let chain = Chain::new(&temp.0);
    let register = chain.hub_processes();
    let sshd = chain.inner_sshd(chain.viewer.key.public(), 1, READS_STDIN_TO_ITS_END);
    let route = chain.route(chain.host.key.public());
    let mut mirror = chain.mirror(&route, &sshd);
    let mut relays = chain.hub_processes();
    relays.retain(|process| !register.contains(process));
    assert_eq!((register.len(), relays.len()), (1, 2));
    let mut session = session_reading_stdin_to_its_end(&route, &mirror);
    let _held: Vec<_> = (0..63).map(|_| chain.take_a_seat().unwrap()).collect();
    let refused = chain.take_a_seat().unwrap_err();
    assert!(refused.contains("too many streams"), "{refused}");
    assert!(!mirror.accepted.sshd.has_ended().unwrap());

    let deadline = Instant::now() + SILENT_PEER_GONE_WITHIN;
    let outer_ssh = chain.viewer_online.master.id();
    // SAFETY: kill takes two integers, and the child was not waited for.
    assert_eq!(
        unsafe { libc::kill(outer_ssh as libc::pid_t, libc::SIGKILL) },
        0
    );
    until_by(deadline, "the end of the inner sshd", || {
        mirror.accepted.sshd.has_ended().unwrap().then_some(())
    });
    gone_by(deadline, &relays);
    until_by(deadline, "the seat of the dead viewer", || {
        chain.take_a_seat().ok()
    });
    gone_by(deadline, &session.running);
    session.viewer.end();
}

#[test]
fn a_host_that_drops_first_ends_sshd_and_the_forced_command() {
    let temp = TempDir::new();
    let chain = Chain::new(&temp.0);
    let sshd = chain.inner_sshd(chain.viewer.key.public(), 1, READS_STDIN_TO_ITS_END);
    let route = chain.route(chain.host.key.public());
    let mirror = chain.mirror(&route, &sshd);
    let mut session = session_reading_stdin_to_its_end(&route, &mirror);

    drop(mirror.accepted.sshd);
    gone(&session.running);
    drop(mirror.master);
    session.viewer.end();
}

#[test]
fn dropping_the_handles_leaves_no_child() {
    let temp = TempDir::new();
    let chain = Chain::new(&temp.0);
    let script = "echo started; sleep 600; echo no";
    let sshd = chain.inner_sshd(chain.viewer.key.public(), 1, script);
    let route = chain.route(chain.host.key.public());
    let mirror = chain.mirror(&route, &sshd);

    let mut session = Running::start(route.ssh(&["-T", "home"]));
    assert_eq!(session.line(), "started\n");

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
    assert!(rest.iter().any(|(_, command)| command.starts_with(HUB)));
    drop((mirror.master, mirror.accepted.session, chain));
    gone(&rest);
    session.end();
}

fn gone(before: &[(u32, String)]) {
    gone_by(Instant::now() + DEADLINE, before);
}

fn gone_by(deadline: Instant, before: &[(u32, String)]) {
    assert!(!before.is_empty());
    until_by(deadline, "the end of every child", || {
        let now = processes();
        let left = |old: &(u32, String)| now.iter().any(|new| (new.0, &new.2) == (old.0, &old.1));
        (!before.iter().any(left)).then_some(())
    });
}
