use std::collections::HashMap;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::net::{Ipv4Addr, Shutdown, TcpListener};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt, symlink};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use noa_remote::device::{DeviceName, PublicKey};
use noa_remote::host::{Host, HostHandle, Notice, Session, Sessions, Settings};
use noa_remote::hub;
use noa_remote::registry;
use noa_remote::ssh::{
    Client, DeviceKey, DeviceLink, ForceCommandEndingWithStdin, HubAddress, HubLink, InnerSshd,
    PrivateDir, Process, UserName,
};
use noa_remote::trust::{Access, Role, TrustStore};
use serde_json::{Value, json};

const DEADLINE: Duration = Duration::from_secs(120);
const REVOCATION_TIME: Duration = Duration::from_secs(2);
const NO_ROOM_FOR: Duration = Duration::from_secs(1);
/// OpenSSH `CHAN_TCP_WINDOW_DEFAULT`: one connection fills 2 MiB, and the two outer
/// connections of a route hold more than that.
const CONNECTIONS_THAT_FILL_A_ROUTE: usize = 8;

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
            let name = format!("t{}-{number} %h'", std::process::id());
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

struct Entrance {
    ending: Arc<AtomicBool>,
    serving: Option<JoinHandle<()>>,
}

impl Entrance {
    fn open(socket: &Path, sshd: InnerSshd) -> Self {
        let listener = UnixListener::bind(socket).unwrap();
        listener.set_nonblocking(true).unwrap();
        let ending = Arc::new(AtomicBool::new(false));
        let serving = thread::spawn({
            let ending = Arc::clone(&ending);
            move || {
                let mut sessions = Vec::new();
                while !ending.load(Ordering::Relaxed) {
                    if let Ok((stream, _)) = listener.accept() {
                        stream.set_nonblocking(false).unwrap();
                        sessions.push(sshd.serve(stream).unwrap());
                    }
                    sessions.retain_mut(|session| !session.has_ended().unwrap());
                    thread::sleep(Duration::from_millis(10));
                }
            }
        });
        Self {
            ending,
            serving: Some(serving),
        }
    }
}

impl Drop for Entrance {
    fn drop(&mut self) {
        self.ending.store(true, Ordering::Relaxed);
        if let Some(serving) = self.serving.take() {
            let _ = serving.join();
        }
    }
}

const REAL_HUB: &str = r#"
printf '%s\n' "$SSH_ORIGINAL_COMMAND" >> "$HOME/commands"
exec /bin/sh -c "$1"
"#;

const LISTING_HUB: &str = r#"
case "$SSH_ORIGINAL_COMMAND" in
    *list) cat "$HOME/devices"; cat; exit;;
esac
"#;

const NOA: &str = r#"#!/bin/sh
[ "$SSH_ORIGINAL_COMMAND" = stay ] && exec tail -f "$3"
[ "$SSH_ORIGINAL_COMMAND" = home ] && exec printf %s "$HOME"
printf '%s %s ' "$1" "$2"
cat "$3"
"#;

struct World {
    host_key: DeviceKey,
    viewer_key: DeviceKey,
    entrances: Vec<Entrance>,
    temp: TempDir,
}

impl World {
    fn new() -> Self {
        Self::with_hub(REAL_HUB)
    }

    fn with_hub(script: &str) -> Self {
        let mut world = Self::without_hub();
        let home = world.path("hub");
        let hub_key = DeviceKey::load_or_create(&home).unwrap();
        fs::write(
            world.path("known_hosts"),
            format!("hub.test {}\n", hub_key.public()),
        )
        .unwrap();
        let devices = [("home", &world.host_key), ("office", &world.viewer_key)];
        for (name, key) in devices {
            let enrolled = registry::Device {
                name: name.parse().unwrap(),
                key: key.public().clone(),
                user: UserName::current().unwrap(),
            };
            let executable = Path::new(env!("CARGO_BIN_EXE_noa-hub"));
            hub::enroll(&enrolled, executable, false, &home).unwrap();
        }
        let lines = fs::read_to_string(home.join(".ssh/authorized_keys")).unwrap();
        let forced_command = |key: &PublicKey| {
            let line = lines.lines().find(|line| line.ends_with(&key.to_string()));
            line.unwrap().split('"').nth(1).unwrap().to_owned()
        };
        fs::write(home.join("devices"), world.listed_after_many()).unwrap();
        let script_file = home.join("hub.sh");
        fs::write(&script_file, script).unwrap();
        world.entrances = devices
            .map(|(name, key)| {
                let session = [
                    &format!("HOME={}", home.display()),
                    "/bin/sh",
                    script_file.to_str().unwrap(),
                    &forced_command(key.public()),
                ];
                let sshd = InnerSshd::install(
                    &PrivateDir::open(&home.join(name)).unwrap(),
                    &hub_key,
                    &[key.public().clone()],
                    1,
                    &ForceCommandEndingWithStdin::new(Path::new("/usr/bin/env"), &session).unwrap(),
                )
                .unwrap();
                Entrance::open(&world.entrance(name), sshd)
            })
            .into();
        world
    }

    fn without_hub() -> Self {
        let temp = TempDir::new();
        let key = |name| DeviceKey::load_or_create(&temp.0.join(name)).unwrap();
        let (host_key, viewer_key) = (key("home"), key("office"));
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o700)
            .open(temp.0.join("Noa"))
            .and_then(|mut noa| noa.write_all(NOA.as_bytes()))
            .unwrap();
        Self {
            host_key,
            viewer_key,
            entrances: Vec::new(),
            temp,
        }
    }

    fn listed_after_many(&self) -> String {
        let user = UserName::current().unwrap().to_string();
        let devices: Vec<Value> = (0..30)
            .map(|number| (format!("other-{number}"), dialer(number % 26).1))
            .chain([("home".to_owned(), self.host_key.public().to_string())])
            .map(|(name, key)| json!({ "device": name, "key": key, "user": user, "online": false }))
            .collect();
        json!({ "event": "devices", "devices": devices }).to_string() + "\n"
    }

    fn path(&self, name: &str) -> PathBuf {
        self.temp.0.join(name)
    }

    fn entrance(&self, device: &str) -> PathBuf {
        self.path("hub").join(format!("{device}.sock"))
    }

    fn address(&self, device: &str) -> HubAddress {
        let user = UserName::current().unwrap();
        let address: HubAddress = format!("{user}@hub.test").parse().unwrap();
        address.through(
            Command::new("/usr/bin/nc")
                .arg("-U")
                .arg(self.entrance(device)),
        )
    }

    fn hub_link(&self, device: &str, key: &DeviceKey, directory: &PrivateDir) -> HubLink {
        HubLink::new(
            &Client::new(key).unwrap(),
            &self.address(device),
            &self.path("known_hosts"),
            directory,
            "c",
        )
        .unwrap()
    }

    fn hub_has_run(&self, command: &str) -> usize {
        let commands = fs::read_to_string(self.path("hub/commands")).unwrap();
        let command = format!("noa-hub {command}");
        commands
            .lines()
            .filter(|line| line.starts_with(&command))
            .count()
    }

    fn trust(&self) -> TrustStore {
        TrustStore::new(self.path("home"))
    }

    fn approve(&self, viewer: &str, key: &PublicKey) {
        let name = viewer.parse().unwrap();
        if self.trust().request(Role::Viewer, &name, key).unwrap() != Access::Approved {
            let shown = key.fingerprint();
            self.trust().approve(Role::Viewer, &name, &shown).unwrap();
        }
    }

    fn approve_the_viewer(&self) {
        self.approve("office", self.viewer_key.public());
    }

    fn revoke_the_viewer(&self) {
        let approved = self.viewer_key.public().fingerprint();
        self.trust()
            .revoke(Role::Viewer, &office(), &approved)
            .unwrap();
    }

    fn start(&self) -> Hosting {
        self.start_with(false, |_| {})
    }

    fn start_with(&self, panics: bool, on_notice: impl FnMut(&Notice) + Send + 'static) -> Hosting {
        self.start_as("home", panics, on_notice)
    }

    fn start_as(
        &self,
        name: &str,
        panics: bool,
        mut on_notice: impl FnMut(&Notice) + Send + 'static,
    ) -> Hosting {
        let settings = Settings {
            hub: self.address("home"),
            name: name.parse().unwrap(),
            home: self.path("home"),
            known_hosts: self.path("known_hosts"),
            directory: self.path("home"),
            runtime: self.path("run"),
            program: self.path("Noa"),
        };
        let (opened, sessions) = mpsc::channel();
        let sessions_of_this_test = TestSessions {
            opened,
            alive: HashMap::new(),
            count: 0,
            panics,
        };
        let (notice, notices) = mpsc::channel();
        let handle = Host::start(settings, sessions_of_this_test, move |told| {
            notice.send(told.clone()).unwrap();
            on_notice(&told);
            assert!(!panics, "a notice panics");
        });
        Hosting {
            handle: Some(handle),
            notices,
            sessions,
        }
    }

    fn start_online(&self) -> Hosting {
        let host = self.start();
        host.tells(&[Notice::Connecting, Notice::Online]);
        host
    }

    fn viewer(&self) -> Viewer {
        let directory = PrivateDir::open(&self.path("office")).unwrap();
        let link = self.hub_link("office", &self.viewer_key, &directory);
        let master = link.start(Stdio::inherit()).unwrap();
        until("the viewer's master", || {
            link.is_up().unwrap().then_some(())
        });
        Viewer {
            host_key: self.host_key.public().clone(),
            directory,
            link,
            _master: master,
        }
    }

    fn signal_the_outer_master(&self, signal: &str) {
        let master = self.processes_of_the_host().into_iter().find(|process| {
            process.1.starts_with("/usr/bin/ssh ") && process.1.contains("ControlMaster=yes")
        });
        send_signal(signal, master.unwrap().0);
    }

    fn files_of_the_host(&self) -> Vec<String> {
        let mut names: Vec<_> = ["home", "run"]
            .iter()
            .flat_map(|directory| fs::read_dir(self.path(directory)).unwrap())
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn processes_of_the_host(&self) -> Vec<(u32, String)> {
        let marks = ["home", "run"].map(|directory| {
            let path = self.path(directory).into_os_string().into_string();
            path.unwrap()
        });
        let marks = marks
            .iter()
            .flat_map(|path| [path.clone(), path.replace('%', "%%")]);
        let marks: Vec<String> = marks.collect();
        let processes = processes();
        let mut pids = Vec::new();
        for (pid, parent, command) in &processes {
            if marks.iter().any(|mark| command.contains(mark)) {
                pids.push(*pid);
                let mut above = *parent;
                while above != std::process::id()
                    && let Some(process) = processes.iter().find(|process| process.0 == above)
                {
                    pids.push(above);
                    above = process.1;
                }
            }
        }
        processes
            .into_iter()
            .filter(|process| pids.contains(&process.0))
            .map(|(pid, _, command)| (pid, command))
            .collect()
    }
}

const FILES_THAT_STAY: [&str; 3] = ["device_ed25519", "trust.json", "trust.lock"];

fn processes() -> Vec<(u32, u32, String)> {
    let listed = Command::new("ps")
        .args(["-A", "-ww", "-o", "pid=,ppid=,stat=,command="])
        .output()
        .unwrap();
    assert!(listed.status.success());
    String::from_utf8_lossy(&listed.stdout)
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

struct Opened {
    device: DeviceName,
    token: String,
    listener: TcpListener,
    alive: Weak<()>,
    ended: Receiver<Instant>,
}

impl Opened {
    fn port(&self) -> u16 {
        self.listener.local_addr().unwrap().port()
    }

    fn has_ended(&self) -> bool {
        self.alive.strong_count() == 0
    }
}

struct TestSessions {
    opened: Sender<Opened>,
    alive: HashMap<DeviceName, Weak<()>>,
    count: usize,
    panics: bool,
}

struct Guard {
    alive: Option<Arc<()>>,
    ended: Sender<Instant>,
    panics: bool,
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.alive = None;
        let _ = self.ended.send(Instant::now());
        assert!(!self.panics, "a guard panics");
    }
}

impl Sessions for TestSessions {
    fn open(&mut self, device: &DeviceName) -> io::Result<Session> {
        self.count += 1;
        assert!(!self.panics || self.count > 1, "the first session panics");
        let earlier = self.alive.get(device).map_or(0, Weak::strong_count);
        assert_eq!(earlier, 0, "{device} has a session");
        let alive = Arc::new(());
        self.alive.insert(device.clone(), Arc::downgrade(&alive));
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let token = format!("secret-{}-{port}", self.count);
        let (ended, end) = mpsc::channel();
        let opened = Opened {
            device: device.clone(),
            token: token.clone(),
            listener,
            alive: Arc::downgrade(&alive),
            ended: end,
        };
        self.opened.send(opened).unwrap();
        let guard = Guard {
            alive: Some(alive),
            ended,
            panics: self.panics,
        };
        Ok(Session {
            port,
            token,
            guard: Box::new(guard),
        })
    }
}

struct Hosting {
    handle: Option<HostHandle>,
    notices: Receiver<Notice>,
    sessions: Receiver<Opened>,
}

impl Hosting {
    fn notice(&self) -> Notice {
        self.notices.recv_timeout(DEADLINE).unwrap()
    }

    fn tells(&self, expected: &[Notice]) {
        for expected in expected {
            assert_eq!(self.notice(), *expected);
        }
    }

    fn tells_an_error(&self) -> String {
        match self.notice() {
            Notice::Waiting { error } => error,
            other => panic!("{other:?}"),
        }
    }

    fn wake(&self) {
        self.handle.as_ref().unwrap().wake();
    }

    fn session(&self) -> Opened {
        self.sessions.recv_timeout(DEADLINE).unwrap()
    }
}

struct Viewer {
    host_key: PublicKey,
    directory: PrivateDir,
    link: HubLink,
    _master: Process,
}

impl Viewer {
    fn dial(&self) -> Route {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let number = NEXT.fetch_add(1, Ordering::Relaxed).to_string();
        let directory = PrivateDir::open(&self.directory.path().join(number)).unwrap();
        let link = DeviceLink::new(
            &self.link,
            &directory,
            &"home".parse().unwrap(),
            &UserName::current().unwrap(),
            &self.host_key,
            "i",
        )
        .unwrap();
        let master = link.start(Stdio::null()).unwrap();
        Route {
            directory,
            link,
            master,
        }
    }

    fn connect(&self) -> Route {
        let mut route = self.dial();
        until("the inner master", || {
            assert!(!route.has_ended(), "the inner ssh ended");
            route.link.is_up().unwrap().then_some(())
        });
        route
    }
}

struct Route {
    directory: PrivateDir,
    link: DeviceLink,
    master: Process,
}

impl Route {
    fn has_ended(&mut self) -> bool {
        self.master.has_ended().unwrap()
    }

    fn command(&self, command: &str) -> Command {
        let control = self.directory.path().join("i");
        let mut ssh = Command::new("/usr/bin/ssh");
        ssh.args(["-F", "none", "-o", "ProxyCommand=false", "-S"])
            .arg(control.to_str().unwrap().replace('%', "%%"))
            .args(["-T", "home", command])
            .stdin(Stdio::null())
            .stdout(Stdio::null());
        ssh
    }

    fn reads_the_session_of(&self, opened: &Opened) {
        let mut command = self.command("echo the viewer chose this");
        let output = command.stdout(Stdio::piped()).output().unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        let contents = text.strip_prefix("+remote session ").expect(&text);
        assert_eq!(
            serde_json::from_str::<Value>(contents).unwrap(),
            json!({ "port": opened.port(), "token": opened.token, "version": 1 })
        );
    }

    fn forward(&self, name: &str, port: u16) -> UnixStream {
        self.link.forward(&self.directory, name, port).unwrap();
        let stream = UnixStream::connect(self.directory.path().join(name)).unwrap();
        stream.set_read_timeout(Some(DEADLINE)).unwrap();
        stream
    }

    fn talks_to(&self, opened: &Opened, then: Then) -> Traffic {
        let mut near = self.forward("s", opened.port());
        let (far, _) = until("the session's connection", || opened.listener.accept().ok());
        far.set_nonblocking(false).unwrap();
        thread::spawn(move || io::copy(&mut &far, &mut &far));
        near.write_all(b"x").unwrap();
        near.read_exact(&mut [0]).unwrap();
        if then == Then::KeepsTyping {
            let mut typing = near.try_clone().unwrap();
            thread::spawn(move || {
                while typing.write_all(b"x").is_ok() {
                    thread::sleep(Duration::from_millis(10));
                }
            });
        }
        Traffic::read_from(vec![near])
    }

    fn is_filled_by(&self, opened: &Opened) -> Vec<UnixStream> {
        let (near, far): (Vec<_>, Vec<_>) = (0..CONNECTIONS_THAT_FILL_A_ROUTE)
            .map(|number| {
                let near = self.forward(&format!("s{number}"), opened.port());
                let accepted = || opened.listener.accept().ok();
                let (far, _) = until("the session's connection", accepted);
                far.set_nonblocking(false).unwrap();
                far.set_write_timeout(Some(NO_ROOM_FOR)).unwrap();
                (near, far)
            })
            .unzip();
        self.signal("-STOP");
        let full = far.into_iter().map(|mut far| {
            let (full, is_full) = mpsc::channel();
            thread::spawn(move || {
                loop {
                    match far.write(&[b'x'; 64 * 1024]) {
                        Ok(_) => {}
                        Err(error) if error.kind() == ErrorKind::WouldBlock => {
                            let _ = full.send(());
                        }
                        Err(_) => return,
                    }
                }
            });
            is_full
        });
        for is_full in full.collect::<Vec<_>>() {
            is_full.recv_timeout(DEADLINE).unwrap();
        }
        near
    }

    fn signal(&self, signal: &str) {
        send_signal(signal, self.master.id());
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Then {
    KeepsTyping,
    IsSilent,
}

struct Traffic(Receiver<Instant>);

impl Traffic {
    fn read_from(near: Vec<UnixStream>) -> Self {
        let (ended, end) = mpsc::channel();
        thread::spawn(move || {
            for mut near in near {
                let _ = io::copy(&mut near, &mut io::sink());
            }
            let _ = ended.send(Instant::now());
        });
        Self(end)
    }
}

fn a_revocation_ends_in_time(
    world: &World,
    opened: &Opened,
    traffic_after_the_session: impl FnOnce() -> Traffic,
) {
    let deadline = Instant::now() + REVOCATION_TIME;
    world.revoke_the_viewer();
    let ends_in_time = |what: &str, end: &Receiver<Instant>| {
        let ended = end.recv_timeout(deadline.saturating_duration_since(Instant::now()));
        let ended = ended.unwrap_or_else(|_| panic!("the {what} did not end in time"));
        let late = ended.saturating_duration_since(deadline);
        assert_eq!(late, Duration::ZERO, "the {what} ended late");
    };
    ends_in_time("session", &opened.ended);
    ends_in_time("traffic", &traffic_after_the_session().0);
}

fn send_signal(signal: &str, pid: u32) {
    let sent = Command::new("/bin/kill")
        .args([signal, &pid.to_string()])
        .status();
    assert!(sent.unwrap().success());
}

fn office() -> DeviceName {
    "office".parse().unwrap()
}

#[test]
fn an_approved_viewer_reaches_its_session_and_a_drop_leaves_nothing() {
    let world = World::new();
    world.approve_the_viewer();
    let mut host = world.start_online();
    let viewer = world.viewer();
    let route = viewer.connect();
    host.tells(&[Notice::ViewerConnected(office())]);
    let opened = host.session();
    assert_eq!(opened.device, office());
    route.reads_the_session_of(&opened);

    let mut sent = route.forward("s", opened.port());
    let (mut received, _) = until("the session's connection", || opened.listener.accept().ok());
    received.set_nonblocking(false).unwrap();
    received.write_all(b"hello").unwrap();
    let mut greeting = [0; 5];
    sent.read_exact(&mut greeting).unwrap();
    assert_eq!(&greeting, b"hello");

    let other = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    other.set_nonblocking(true).unwrap();
    let mut refused = route.forward("o", other.local_addr().unwrap().port());
    let _ = refused.read_to_end(&mut Vec::new());
    assert_eq!(other.accept().unwrap_err().kind(), ErrorKind::WouldBlock);

    let made: Vec<_> = fs::read_dir(world.path("run"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(made.len(), 2, "one for the connection, one for the session");
    for directory in &made {
        let mode = fs::metadata(directory).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }
    let mut files = made.iter().map(|directory| directory.join("session.json"));
    let file = files.find(|file| file.exists()).unwrap();
    let mode = fs::metadata(file).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);

    let _staying = Process::spawn(&mut route.command("stay")).unwrap();
    let running = until("the forced command", || {
        let running = world.processes_of_the_host();
        let runs = |name: &str| running.iter().any(|(_, command)| command.starts_with(name));
        (runs("tail -f ") && runs("sshd") && runs("/usr/bin/ssh ")).then_some(running)
    });
    let shown = processes();
    assert!(
        !shown
            .iter()
            .any(|process| process.2.contains(&opened.token))
    );

    host.handle = None;
    assert!(opened.has_ended());
    assert_eq!(host.notices.try_recv(), Err(TryRecvError::Disconnected));
    assert_eq!(world.files_of_the_host(), FILES_THAT_STAY);
    until("the end of every process of the host", || {
        let now = processes();
        let left = |old: &(u32, String)| now.iter().any(|new| (new.0, &new.2) == (old.0, &old.1));
        (!running.iter().any(left) && world.processes_of_the_host().is_empty()).then_some(())
    });
}

#[test]
fn an_unapproved_viewer_is_told_of_once_and_never_accepted() {
    a_refused_viewer_is_told_of_once(&World::new(), false);
}

#[test]
fn a_viewer_with_a_changed_key_is_told_of_once_and_never_accepted() {
    let world = World::new();
    world.approve("office", world.host_key.public());
    a_refused_viewer_is_told_of_once(&world, true);
}

fn a_refused_viewer_is_told_of_once(world: &World, key_changed: bool) {
    let host = world.start_online();
    let viewer = world.viewer();
    let refused = [viewer.dial(), viewer.dial()];
    host.tells(&[Notice::Request {
        device: office(),
        fingerprint: world.viewer_key.public().fingerprint(),
        key_changed,
    }]);
    until("both dials", || {
        (world.hub_has_run("dial home") == 2).then_some(())
    });
    for mut route in refused {
        until("the end of a dial that nobody accepts", || {
            route.has_ended().then_some(())
        });
    }
    assert_eq!(world.hub_has_run("accept"), 0);

    world.approve_the_viewer();
    let route = viewer.connect();
    host.tells(&[Notice::ViewerConnected(office())]);
    route.reads_the_session_of(&host.session());
    assert_eq!(world.hub_has_run("accept"), 1);
    assert!(host.sessions.try_recv().is_err());
}

#[test]
fn each_revoked_viewer_that_types_is_gone_within_two_seconds() {
    each_revoked_viewer_is_gone_within_two_seconds(Then::KeepsTyping);
}

#[test]
fn each_revoked_viewer_that_is_silent_is_gone_within_two_seconds() {
    each_revoked_viewer_is_gone_within_two_seconds(Then::IsSilent);
}

fn each_revoked_viewer_is_gone_within_two_seconds(then: Then) {
    let world = World::new();
    let host = world.start_online();
    let viewer = world.viewer();
    for _ in 0..5 {
        world.approve_the_viewer();
        let mut route = viewer.connect();
        host.tells(&[Notice::ViewerConnected(office())]);
        let opened = host.session();
        let traffic = route.talks_to(&opened, then);
        a_revocation_ends_in_time(&world, &opened, || traffic);
        host.tells(&[Notice::ViewerGone(office())]);
        until("the end of the viewer's ssh", || {
            route.has_ended().then_some(())
        });
    }
}

#[test]
fn a_revoked_viewer_that_types_is_gone_within_two_seconds_while_a_notice_is_held() {
    a_revoked_viewer_is_gone_within_two_seconds_while_a_notice_is_held(Then::KeepsTyping);
}

#[test]
fn a_revoked_viewer_that_is_silent_is_gone_within_two_seconds_while_a_notice_is_held() {
    a_revoked_viewer_is_gone_within_two_seconds_while_a_notice_is_held(Then::IsSilent);
}

fn a_revoked_viewer_is_gone_within_two_seconds_while_a_notice_is_held(then: Then) {
    let world = World::new();
    world.approve_the_viewer();
    let (release, held) = mpsc::channel::<()>();
    let host = world.start_with(false, move |notice| {
        if matches!(notice, Notice::ViewerConnected(_)) {
            let _ = held.recv();
        }
    });
    let release = release;
    host.tells(&[Notice::Connecting, Notice::Online]);
    let viewer = world.viewer();
    let mut route = viewer.connect();
    host.tells(&[Notice::ViewerConnected(office())]);
    let opened = host.session();
    let traffic = route.talks_to(&opened, then);
    a_revocation_ends_in_time(&world, &opened, || traffic);
    until("the end of the viewer's ssh", || {
        route.has_ended().then_some(())
    });
    assert_eq!(host.notices.try_recv(), Err(TryRecvError::Empty));
    drop(release);
    host.tells(&[Notice::ViewerGone(office())]);
}

#[test]
fn a_revoked_viewer_that_reads_on_after_its_route_was_full_is_gone_within_two_seconds() {
    let world = World::new();
    world.approve_the_viewer();
    let host = world.start_online();
    let viewer = world.viewer();
    let mut route = viewer.connect();
    host.tells(&[Notice::ViewerConnected(office())]);
    let opened = host.session();
    let unread = route.is_filled_by(&opened);
    a_revocation_ends_in_time(&world, &opened, || {
        route.signal("-CONT");
        Traffic::read_from(unread)
    });
    host.tells(&[Notice::ViewerGone(office())]);
    until("the end of the viewer's ssh", || {
        route.has_ended().then_some(())
    });
}

#[test]
fn a_hung_outer_ssh_is_replaced() {
    let world = World::new();
    let host = world.start_online();
    world.signal_the_outer_master("-STOP");
    assert_eq!(host.tells_an_error(), "the ssh master does not answer");
    host.tells(&[Notice::Connecting, Notice::Online]);
}

#[test]
fn a_killed_outer_ssh_comes_back_and_serves_again() {
    let world = World::new();
    world.approve_the_viewer();
    let host = world.start_online();
    let viewer = world.viewer();
    let _lost = viewer.connect();
    host.tells(&[Notice::ViewerConnected(office())]);
    let opened = host.session();

    world.signal_the_outer_master("-KILL");

    host.tells(&[Notice::ViewerGone(office())]);
    assert!(opened.has_ended());
    assert_ne!(host.tells_an_error(), "");
    host.tells(&[Notice::Connecting, Notice::Online]);
    let route = viewer.connect();
    host.tells(&[Notice::ViewerConnected(office())]);
    route.reads_the_session_of(&host.session());
}

#[test]
fn a_session_runs_in_the_home_of_the_settings() {
    let world = World::new();
    world.approve_the_viewer();
    let _host = world.start_online();
    let viewer = world.viewer();
    let route = viewer.connect();
    let told = route.command("home").stdout(Stdio::piped()).output();
    let home = String::from_utf8(told.unwrap().stdout).unwrap();
    assert_eq!(PathBuf::from(home), world.path("home"));
}

#[test]
fn a_second_dial_of_a_device_replaces_its_session() {
    let world = World::new();
    world.approve_the_viewer();
    let host = world.start_online();
    let viewer = world.viewer();
    let mut first = viewer.connect();
    host.tells(&[Notice::ViewerConnected(office())]);
    let replaced = host.session();
    let second = viewer.connect();
    host.tells(&[
        Notice::ViewerGone(office()),
        Notice::ViewerConnected(office()),
    ]);
    assert!(replaced.has_ended());
    until("the end of the first ssh", || {
        first.has_ended().then_some(())
    });
    second.reads_the_session_of(&host.session());
}

#[test]
fn a_viewer_that_dials_again_right_after_its_login_is_told_of_once_a_session() {
    let world = World::new();
    world.approve_the_viewer();
    let host = world.start_online();
    let viewer = world.viewer();
    let mut routes = Vec::new();
    for _ in 0..5 {
        let route = viewer.connect();
        route.reads_the_session_of(&host.session());
        routes.push(route);
    }
    host.tells(&[Notice::ViewerConnected(office())]);
    for _ in 1..routes.len() {
        host.tells(&[
            Notice::ViewerGone(office()),
            Notice::ViewerConnected(office()),
        ]);
    }
    world.revoke_the_viewer();
    host.tells(&[Notice::ViewerGone(office())]);
}

#[test]
fn a_replaced_host_stays_away_until_it_is_woken() {
    let world = World::new();
    let host = world.start_online();
    host.wake();
    let directory = PrivateDir::open(&world.path("rival")).unwrap();
    let link = world.hub_link("home", &world.host_key, &directory);
    let _master = link.start(Stdio::null()).unwrap();
    until("the rival's master", || link.is_up().unwrap().then_some(()));
    let _rival = link.open(&hub::Command::Register, Stdio::null()).unwrap();
    host.tells(&[Notice::Replaced]);
    assert_eq!(
        host.notices.recv_timeout(Duration::from_secs(3)),
        Err(RecvTimeoutError::Timeout)
    );
    assert_eq!(world.hub_has_run("register"), 2);
    assert_eq!(world.files_of_the_host(), ["device_ed25519"]);
    host.wake();
    host.tells(&[Notice::Connecting, Notice::Online]);
}

#[test]
fn a_host_does_not_register_under_another_name_than_its_own() {
    let world = World::new();
    let misnamed = world.start_as("home-mni", false, |_| {});
    for _ in 0..2 {
        misnamed.tells(&[Notice::Connecting]);
        assert_eq!(
            misnamed.tells_an_error(),
            "the hub has this device's key as home, not as home-mni"
        );
    }
    assert_eq!(world.hub_has_run("register"), 0);
    drop(misnamed);
    let _host = world.start_online();
    assert_eq!(world.hub_has_run("register"), 1);
}

#[test]
fn a_wake_ends_every_wait() {
    let world = World::without_hub();
    let host = world.start();
    let started = Instant::now();
    let without_a_wake = Duration::from_secs(1 + 2 + 4 + 8 + 16 + 30 + 30 + 30);
    for _ in 0..8 {
        host.tells(&[Notice::Connecting]);
        assert_ne!(host.tells_an_error(), "");
        host.wake();
    }
    host.tells(&[Notice::Connecting]);
    assert!(started.elapsed() < without_a_wake);
}

struct Answers {
    counted: Receiver<()>,
    ending: Arc<AtomicBool>,
    counting: Option<JoinHandle<()>>,
}

impl Answers {
    fn of(control: &Path) -> Self {
        let master = control.with_file_name("master");
        fs::rename(control, &master).unwrap();
        let listener = UnixListener::bind(control).unwrap();
        listener.set_nonblocking(true).unwrap();
        let ending = Arc::new(AtomicBool::new(false));
        let (answered, counted) = mpsc::channel();
        let counting = thread::spawn({
            let ending = Arc::clone(&ending);
            move || {
                while !ending.load(Ordering::Relaxed) {
                    let Ok((asking, _)) = listener.accept() else {
                        thread::sleep(Duration::from_millis(10));
                        continue;
                    };
                    asking.set_nonblocking(false).unwrap();
                    let Ok(master) = UnixStream::connect(&master) else {
                        return;
                    };
                    thread::scope(|scope| {
                        scope.spawn(|| {
                            let _ = io::copy(&mut &master, &mut &asking);
                            let _ = asking.shutdown(Shutdown::Both);
                        });
                        let _ = io::copy(&mut &asking, &mut &master);
                        let _ = master.shutdown(Shutdown::Both);
                    });
                    let _ = answered.send(());
                }
            }
        });
        Self {
            counted,
            ending,
            counting: Some(counting),
        }
    }
}

impl Drop for Answers {
    fn drop(&mut self) {
        self.ending.store(true, Ordering::Relaxed);
        if let Some(counting) = self.counting.take() {
            let _ = counting.join();
        }
    }
}

#[test]
fn a_wake_is_used_up_once_the_link_has_proved_good() {
    let world = World::new();
    let (tell, told) = mpsc::channel();
    let host = world.start_with(false, move |notice| {
        let _ = tell.send((notice.clone(), Instant::now()));
    });
    host.tells(&[Notice::Connecting, Notice::Online]);
    let run = fs::read_dir(world.path("run")).unwrap().next().unwrap();
    let answers = Answers::of(&run.unwrap().path().join("c"));
    host.wake();
    for _ in 0..2 {
        answers.counted.recv_timeout(DEADLINE).unwrap();
    }
    world.signal_the_outer_master("-KILL");
    assert_ne!(host.tells_an_error(), "");
    host.tells(&[Notice::Connecting, Notice::Online]);
    let told: Vec<_> = told.try_iter().collect();
    let [
        _,
        _,
        (Notice::Waiting { .. }, lost),
        (Notice::Connecting, again),
        ..,
    ] = &told[..]
    else {
        panic!("{told:?}");
    };
    assert!(*again - *lost >= Duration::from_secs(1), "{told:?}");
}

#[test]
fn a_line_that_is_no_event_ends_the_connection() {
    let key = World::without_hub().viewer_key.public().to_string();
    let id = "0".repeat(32);
    let dial = |id: &str, from: &str, key: &str| {
        json!({ "event": "dial", "id": id, "from": from, "key": key }).to_string()
    };
    let no_event = "the hub sent a line that is no event";
    for (line, error) in [
        ("x".repeat(5000), "the hub sent a line that is too long"),
        (dial("../../x", "office", &key), no_event),
        (dial(&id, "../office", &key), no_event),
        (dial(&id, "office", "ssh-ed25519 AAAA"), no_event),
    ] {
        let world = World::with_hub(&format!(
            "{LISTING_HUB}printf '%s\\n' '{{\"event\":\"registered\"}}' '{line}'; cat"
        ));
        let host = world.start_online();
        assert_eq!(host.tells_an_error(), error);
        host.tells(&[Notice::Connecting, Notice::Online]);
    }
}

const DIALING_HUB: &str = r#"
case "$SSH_ORIGINAL_COMMAND" in
    *register) echo '{"event":"registered"}'; cat "$HOME/dials"; cat;;
    *) cat > /dev/null;;
esac
"#;

fn hub_that_dials(from: &[(String, String)]) -> World {
    let dials: Vec<String> = from
        .iter()
        .enumerate()
        .map(|(number, (name, key))| {
            let id = format!("{number:032x}");
            json!({ "event": "dial", "id": id, "from": name, "key": key }).to_string()
        })
        .collect();
    let world = World::with_hub(&format!("{LISTING_HUB}{DIALING_HUB}"));
    fs::write(world.path("hub/dials"), dials.join("\n") + "\n").unwrap();
    for (name, key) in from {
        world.approve(name, &key.parse().unwrap());
    }
    world
}

fn dialer(number: u8) -> (String, String) {
    let last = char::from(b'A' + number);
    let key = format!(
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI{}{last}",
        "A".repeat(42)
    );
    (format!("v{number}"), key)
}

#[test]
fn a_flood_of_dials_has_one_session_a_device_eight_in_all_and_no_viewer() {
    let mut dials = vec![dialer(0); 20];
    dials.extend((1..9).map(dialer));
    let world = hub_that_dials(&dials);
    let host = world.start_online();
    let name = |number: usize| -> DeviceName { format!("v{number}").parse().unwrap() };
    host.tells(&[Notice::ViewerFailed {
        device: name(8),
        error: "8 viewers are connected".to_owned(),
    }]);
    let opened: Vec<Opened> = host.sessions.try_iter().collect();
    assert_eq!(opened.len(), 27);
    assert_eq!(
        opened.iter().filter(|opened| !opened.has_ended()).count(),
        8
    );
}

#[test]
fn a_panic_in_the_sessions_or_the_notices_does_not_stop_the_host() {
    let world = hub_that_dials(&vec![dialer(0); 3]);
    let mut host = world.start_with(true, |_| {});
    let name: DeviceName = "v0".parse().unwrap();
    host.tells(&[
        Notice::Connecting,
        Notice::Online,
        Notice::ViewerFailed {
            device: name,
            error: "cannot open a session: it panicked".to_owned(),
        },
    ]);
    let opened = [host.session(), host.session()];
    host.handle = None;
    assert!(opened.iter().all(Opened::has_ended));
    assert_eq!(host.notices.try_recv(), Err(TryRecvError::Disconnected));
    assert_eq!(world.files_of_the_host(), FILES_THAT_STAY);
}

#[test]
fn what_a_killed_noa_left_behind_is_ended_and_removed() {
    let world = World::new();
    let left = world.path("run").join("left");
    let directory = PrivateDir::open(&left).unwrap();
    fs::write(left.join("owner"), "noa-remote host\n").unwrap();
    let unrelated = world.path("run").join("unrelated");
    PrivateDir::open(&unrelated).unwrap();
    fs::write(unrelated.join("owner"), "me").unwrap();
    let link = world.hub_link("home", &world.host_key, &directory);
    let mut orphan = link.start(Stdio::null()).unwrap();
    until("the orphan", || link.is_up().unwrap().then_some(()));

    let _host = world.start_online();
    until("the end of the orphan", || {
        orphan.has_ended().unwrap().then_some(())
    });
    assert!(!left.exists());
    assert_eq!(fs::read_to_string(unrelated.join("owner")).unwrap(), "me");
}

#[test]
fn a_drop_does_not_wait_for_an_ssh_master_that_never_answers() {
    let world = World::without_hub();
    let in_time = (0..5).any(|number| {
        let left = world.path("run").join(format!("left-{number}"));
        PrivateDir::open(&left).unwrap();
        fs::write(left.join("owner"), "noa-remote host\n").unwrap();
        let silent = UnixListener::bind(left.join("c")).unwrap();
        silent.set_nonblocking(true).unwrap();
        let host = world.start();
        let _asking = until("the question to the master", || silent.accept().ok());
        let dropped = Instant::now();
        drop(host);
        assert!(!left.exists());
        dropped.elapsed() < Duration::from_secs(2)
    });
    assert!(in_time, "five drops took 2 s or more");
}

#[test]
fn a_long_home_path_does_not_stop_the_host() {
    let mut world = World::new();
    let long = world.path("home").join("x".repeat(100));
    world.host_key = DeviceKey::load_or_create(&long).unwrap();
    let settings = Settings {
        hub: world.address("home"),
        name: "home".parse().unwrap(),
        home: world.path("home"),
        known_hosts: world.path("known_hosts"),
        directory: long,
        runtime: world.path("run"),
        program: world.path("Noa"),
    };
    let (notice, notices) = mpsc::channel();
    let (opened, _sessions) = mpsc::channel();
    let sessions = TestSessions {
        opened,
        alive: HashMap::new(),
        count: 0,
        panics: false,
    };
    let _host = Host::start(settings, sessions, move |told| {
        let _ = notice.send(told);
    });
    assert_eq!(notices.recv_timeout(DEADLINE), Ok(Notice::Connecting));
    match notices.recv_timeout(DEADLINE).unwrap() {
        Notice::Waiting { error } => {
            assert!(error.contains("Permission denied"), "{error}");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_marker_that_is_no_file_of_a_host_neither_stops_the_start_nor_counts() {
    const MARK: &str = "noa-remote host\n";
    let world = World::without_hub();
    let left = |number: u32| {
        let path = world.path("run").join(format!("left-{number}"));
        PrivateDir::open(&path).unwrap();
        path.join("owner")
    };
    let [ours, fifo, link, long, in_use] = [0, 1, 2, 3, 4].map(left);
    fs::write(&ours, MARK).unwrap();
    let made = Command::new("/usr/bin/mkfifo")
        .args([&fifo, &in_use])
        .status();
    assert!(made.unwrap().success());
    fs::write(world.path("mark"), MARK).unwrap();
    symlink(world.path("mark"), &link).unwrap();
    fs::write(&long, format!("{MARK}more")).unwrap();
    let mut reader = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&in_use)
        .unwrap();
    fs::write(&in_use, format!("{MARK}more")).unwrap();

    let host = world.start();
    host.tells(&[Notice::Connecting]);
    let told = host.notices.recv_timeout(DEADLINE);
    let end_of_file_for_a_blocked_reader = OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&fifo);
    assert!(matches!(told, Ok(Notice::Waiting { .. })), "{told:?}");
    drop(end_of_file_for_a_blocked_reader);
    assert!(!ours.parent().unwrap().exists());
    for kept in [fifo, link, long, in_use] {
        assert!(fs::symlink_metadata(&kept).is_ok(), "{}", kept.display());
    }
    let mut unread = String::new();
    reader.read_to_string(&mut unread).unwrap();
    assert_eq!(unread, format!("{MARK}more"));
}
