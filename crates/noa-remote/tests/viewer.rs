use std::fs::{self, DirBuilder};
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, TcpListener, TcpStream};
use std::num::NonZeroU16;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use noa_remote::device::{DeviceName, PublicKey};
use noa_remote::hub;
use noa_remote::registry;
use noa_remote::session;
use noa_remote::ssh::{
    Client, DeviceKey, ForceCommandEndingWithStdin, HubAddress, HubLink, InnerSshd, PrivateDir,
    Process, SshdSession, UserName,
};
use noa_remote::trust::{Access, Role, TrustStore};
use noa_remote::viewer::{
    ConnectError, Connected, Link, Notice, Reason, Settings, Trust, Viewer, ViewerHandle,
};
use serde_json::Value;

const DEADLINE: Duration = Duration::from_secs(120);
const WAIT_FOR_APPROVAL: Duration = Duration::from_secs(30);
const WITHIN_THE_QUIT_OF_NOA: Duration = Duration::from_secs(2);
const HUB: &str = env!("CARGO_BIN_EXE_noa-hub");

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
            let path = std::env::temp_dir().join(format!("v'{}-{number}", std::process::id()));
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

struct Loop {
    ending: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Loop {
    fn start(mut turn: impl FnMut() + Send + 'static) -> Self {
        let ending = Arc::new(AtomicBool::new(false));
        let thread = thread::spawn({
            let ending = Arc::clone(&ending);
            move || {
                while !ending.load(Ordering::Relaxed) {
                    turn();
                    thread::sleep(Duration::from_millis(10));
                }
            }
        });
        Self {
            ending,
            thread: Some(thread),
        }
    }
}

impl Drop for Loop {
    fn drop(&mut self) {
        self.ending.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct World {
    entrances: Vec<Loop>,
    devices: Vec<(&'static str, DeviceKey)>,
    hub_key: DeviceKey,
    temp: TempDir,
}

impl World {
    fn new(hosts: &[&'static str]) -> Self {
        let mut world = Self::with_a_closed_hub(hosts);
        world.open_the_hub();
        world
    }

    fn with_a_closed_hub(hosts: &[&'static str]) -> Self {
        let temp = TempDir::new();
        let hub_key = DeviceKey::load_or_create(&temp.0.join("hub")).unwrap();
        fs::write(
            temp.0.join("known_hosts"),
            format!("hub.test {}\n", hub_key.public()),
        )
        .unwrap();
        let devices = std::iter::once("office")
            .chain(hosts.iter().copied())
            .map(|name| {
                let key = DeviceKey::load_or_create(&temp.0.join(name)).unwrap();
                let enrolled = registry::Device {
                    name: name.parse().unwrap(),
                    key: key.public().clone(),
                    user: UserName::current().unwrap(),
                };
                hub::enroll(&enrolled, Path::new(HUB), false, &temp.0.join("hub")).unwrap();
                (name, key)
            })
            .collect();
        Self {
            entrances: Vec::new(),
            devices,
            hub_key,
            temp,
        }
    }

    fn open_the_hub(&mut self) {
        self.open_the_hub_with(&[], str::to_owned);
    }

    fn open_a_hub_that_never_stops_listing(&mut self) {
        let device = |(name, key): &(&str, DeviceKey)| {
            serde_json::json!({
                "device": name,
                "key": key.public().to_string(),
                "user": UserName::current().unwrap().to_string(),
                "online": true,
            })
        };
        let devices: Vec<Value> = self.devices.iter().map(device).collect();
        let list = serde_json::json!({ "event": "devices", "devices": devices });
        self.open_the_hub_with(&[], |forced| {
            format!(
                "if [ \"$SSH_ORIGINAL_COMMAND\" = \"noa-hub list\" ]; \
                 then exec /usr/bin/yes '{list}'; else {forced}; fi"
            )
        });
    }

    fn open_a_hub_that_can_hold_its_list(&mut self) {
        let (hold, asked) = (self.path("hold"), self.path("asked"));
        self.open_the_hub_with(&[&hold, &asked], |forced| {
            format!(
                "if [ \"$SSH_ORIGINAL_COMMAND\" = \"noa-hub list\" ]; \
                 then while [ -e \"$1\" ]; do : > \"$2\"; /bin/sleep 0.05; done; fi; {forced}"
            )
        });
    }

    fn open_the_hub_with(&mut self, paths: &[&Path], script: impl Fn(&str) -> String) {
        let home = self.path("hub");
        let lines = fs::read_to_string(home.join(".ssh/authorized_keys")).unwrap();
        for (name, key) in &self.devices {
            let line = lines
                .lines()
                .find(|line| line.ends_with(&key.public().to_string()));
            let forced = line.unwrap().split('"').nth(1).unwrap();
            let home_variable = format!("HOME={}", home.display());
            let script = script(forced);
            let mut session = vec![&home_variable, "/bin/sh", "-c", &script, "sh"];
            session.extend(paths.iter().map(|path| path.to_str().unwrap()));
            let sshd = InnerSshd::install(
                &PrivateDir::open(&home.join(name)).unwrap(),
                &self.hub_key,
                &[key.public().clone()],
                1,
                &ForceCommandEndingWithStdin::new(Path::new("/usr/bin/env"), &session).unwrap(),
            )
            .unwrap();
            let listener = UnixListener::bind(self.entrance(name)).unwrap();
            listener.set_nonblocking(true).unwrap();
            let mut sessions: Vec<SshdSession> = Vec::new();
            self.entrances.push(Loop::start(move || {
                if let Ok((stream, _)) = listener.accept() {
                    stream.set_nonblocking(false).unwrap();
                    sessions.push(sshd.serve(stream).unwrap());
                }
                sessions.retain_mut(|session| !session.has_ended().unwrap());
            }));
        }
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
        let mut proxy = Command::new("/usr/bin/nc");
        address.through(proxy.arg("-U").arg(self.entrance(device)))
    }

    fn key(&self, device: &str) -> &DeviceKey {
        let found = self.devices.iter().find(|(name, _)| *name == device);
        &found.unwrap().1
    }

    fn approve(&self, host: &str, key: &PublicKey) {
        let store = TrustStore::new(self.path("office"));
        let host = name(host);
        if store.request(Role::Host, &host, key).unwrap() != Access::Approved {
            let shown = key.fingerprint();
            store.approve(Role::Host, &host, &shown).unwrap();
        }
    }

    fn approve_all(&self) {
        for (name, key) in &self.devices[1..] {
            self.approve(name, key.public());
        }
    }

    fn host(&self, name: &'static str, conduct: Conduct) -> SmallHost {
        SmallHost::start(self, name, self.key(name), conduct)
    }

    fn settings(&self) -> Settings {
        Settings {
            hub: self.address("office"),
            known_hosts: self.path("known_hosts"),
            directory: self.path("office"),
            runtime_directory: self.path("r"),
        }
    }

    fn view(&self) -> Viewing {
        let (notice, notices) = mpsc::channel();
        Viewing {
            handle: Viewer::start(self.settings(), move |told| {
                let _ = notice.send(told);
            }),
            notices,
        }
    }

    fn viewer_processes(&self) -> Vec<(u32, String)> {
        let mark = self.path("r").join("").to_str().unwrap().to_owned();
        let processes = processes();
        let mut pids: Vec<u32> = processes
            .iter()
            .filter(|process| process.2.contains(&mark))
            .map(|process| process.0)
            .collect();
        let mut next = 0;
        while let Some(&pid) = pids.get(next) {
            next += 1;
            for child in processes.iter().filter(|process| process.1 == pid) {
                if !pids.contains(&child.0) {
                    pids.push(child.0);
                }
            }
        }
        processes
            .into_iter()
            .filter(|process| pids.contains(&process.0))
            .map(|(pid, _, command)| (pid, command))
            .collect()
    }

    fn kill_the_master_of(&self, alias: &str) {
        self.signal_the_master_of(alias, "-KILL");
    }

    fn signal_the_master_of(&self, alias: &str, signal: &str) {
        let end = format!("-o ControlMaster=yes -N -- {alias}");
        let outer_end = format!("sock' -- {alias}");
        let masters: Vec<_> = self
            .viewer_processes()
            .into_iter()
            .filter(|(_, command)| {
                command.starts_with("/usr/bin/ssh ")
                    && (command.ends_with(&end) || command.ends_with(&outer_end))
            })
            .collect();
        let [(master, _)] = &masters[..] else {
            panic!("the masters of {alias} are {masters:?}");
        };
        send_signal(signal, *master);
    }
}

fn send_signal(signal: &str, pid: u32) {
    let sent = Command::new("/bin/kill")
        .args([signal, &pid.to_string()])
        .status();
    assert!(sent.unwrap().success());
}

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

fn name(text: &str) -> DeviceName {
    text.parse().unwrap()
}

#[derive(Clone, Copy, PartialEq)]
enum Conduct {
    Serves,
    LeavesDialsWaiting,
    AcceptsAndIsSilent,
}

struct Served {
    _accept: Process,
    _sshd: Option<SshdSession>,
    _silent: Option<UnixStream>,
}

struct SmallHost {
    dials: Arc<AtomicU32>,
    served: Arc<Mutex<Vec<Served>>>,
    _serving: Loop,
    _greeting: Loop,
}

impl SmallHost {
    fn start(world: &World, device: &'static str, key: &DeviceKey, conduct: Conduct) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let new_directory = |parent: &Path| {
            let number = NEXT.fetch_add(1, Ordering::Relaxed);
            PrivateDir::open(&parent.join(format!("h{number}"))).unwrap()
        };
        let directory = new_directory(&world.path(device));
        let link = HubLink::new(
            &Client::new(world.key(device)).unwrap(),
            &world.address(device),
            &world.path("known_hosts"),
            &directory,
            "c",
        )
        .unwrap();
        let master = link.start(Stdio::inherit()).unwrap();
        until("the host's master", || {
            let is_listening = directory.path().join("c").exists();
            (is_listening && link.is_up().unwrap()).then_some(())
        });
        let (register, stream) = link
            .open(&hub::Command::Register, Stdio::inherit())
            .unwrap();
        let events = json_lines(stream.try_clone().unwrap());
        assert_eq!(
            events.recv_timeout(DEADLINE).unwrap()["event"],
            "registered"
        );

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let greeting = Loop::start(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                stream.set_nonblocking(false).unwrap();
                let _ = stream.write_all(device.as_bytes());
            }
        });

        let dials = Arc::new(AtomicU32::new(0));
        let served = Arc::new(Mutex::new(Vec::new()));
        let approved = [world.key("office").public().clone()];
        let key = key.clone();
        let serving = Loop::start({
            let (dials, served) = (Arc::clone(&dials), Arc::clone(&served));
            move || {
                let _held = (&master, &register, &stream);
                let Ok(event) = events.try_recv() else {
                    return;
                };
                assert_eq!(
                    (&event["event"], &event["from"]),
                    (&"dial".into(), &"office".into())
                );
                let number = dials.fetch_add(1, Ordering::Relaxed);
                if conduct == Conduct::LeavesDialsWaiting {
                    return;
                }
                let id = event["id"].as_str().unwrap().parse().unwrap();
                let accept = hub::Command::Accept(id);
                let (accept, stream) = link.open(&accept, Stdio::inherit()).unwrap();
                let (sshd, silent) = if conduct == Conduct::AcceptsAndIsSilent {
                    (None, Some(stream))
                } else {
                    let token = format!("secret-{device}-{port}-{number}");
                    let hello = format!(r#"{{"port":{port},"token":"{token}","version":1}}"#);
                    let script = format!(
                        "case \"$SSH_ORIGINAL_COMMAND\" in \
                         hello) echo '{hello}'; exec cat;; \
                         'web-preview '*) echo \"$$ $SSH_ORIGINAL_COMMAND\"; exec cat;; \
                         esac"
                    );
                    let command =
                        ForceCommandEndingWithStdin::new(Path::new("/bin/sh"), &["-c", &script]);
                    let sshd = InnerSshd::install(
                        &new_directory(directory.path()),
                        &key,
                        &approved,
                        port,
                        &command.unwrap(),
                    );
                    (Some(sshd.unwrap().serve(stream).unwrap()), None)
                };
                served.lock().unwrap().push(Served {
                    _accept: accept,
                    _sshd: sshd,
                    _silent: silent,
                });
            }
        });
        Self {
            dials,
            served,
            _serving: serving,
            _greeting: greeting,
        }
    }

    fn dials(&self) -> u32 {
        self.dials.load(Ordering::Relaxed)
    }

    fn end_sessions(&self) {
        self.served.lock().unwrap().clear();
    }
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

struct Viewing {
    handle: ViewerHandle,
    notices: Receiver<Notice>,
}

impl Viewing {
    fn list(&self, count: usize) {
        until("the list of the hub", || {
            let devices = self.handle.devices().unwrap();
            (devices.len() == count && devices.iter().all(|device| device.online)).then_some(())
        });
    }

    fn reaches(&self, host: &str, what: &str, mut is_it: impl FnMut(&Link) -> bool) -> Link {
        let host = name(host);
        let deadline = Instant::now() + DEADLINE;
        let mut link = self.handle.link(&host);
        while !is_it(&link) {
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "{host} is not {what} but {link:?}");
            link = self.handle.wait_for_change(&host, &link, left);
        }
        link
    }

    fn is_down(&self, host: &str, reason: Reason) {
        let down = Link::Down(reason);
        self.reaches(host, &format!("{down:?}"), |link| *link == down);
    }

    fn is_up(&self, host: &str) -> Connected {
        match self.reaches(host, "up", |link| matches!(link, Link::Up(_))) {
            Link::Up(connected) => connected,
            Link::Down(reason) => panic!("{reason}"),
        }
    }

    fn is_up_anew(&self, host: &str, before: &Connected) -> Connected {
        let is_new = |link: &Link| matches!(link, Link::Up(now) if now.socket != before.socket);
        let Link::Up(now) = self.reaches(host, "up on a new path", is_new) else {
            panic!("{host} is down");
        };
        assert_ne!(now.token, before.token);
        assert!(!before.socket.exists());
        now
    }

    fn connect(&self, host: &str) -> Result<(), ConnectError> {
        self.handle.connect(&name(host))
    }

    fn forward(&self, host: &str, port: u16) -> Result<u16, Reason> {
        let port = NonZeroU16::new(port).unwrap();
        self.handle.forward(&name(host), port).wait()
    }
}

const V4: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
const V6: IpAddr = IpAddr::V6(Ipv6Addr::LOCALHOST);

fn listen_on_one_address(address: IpAddr) -> TcpListener {
    let other = if address == V4 { V6 } else { V4 };
    until("a port that is free on both addresses", || {
        let listener = TcpListener::bind((address, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let is_free = TcpListener::bind((other, port)).is_ok();
        listener.set_nonblocking(true).unwrap();
        is_free.then_some(listener)
    })
}

fn port_of(listener: &TcpListener) -> u16 {
    listener.local_addr().unwrap().port()
}

struct WebServer {
    port: u16,
    _serving: Loop,
}

impl WebServer {
    fn start(address: IpAddr, page: &'static str) -> Self {
        let listener = listen_on_one_address(address);
        let port = port_of(&listener);
        let serving = Loop::start(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                stream.set_nonblocking(false).unwrap();
                let _ = stream.write_all(page.as_bytes());
            }
        });
        Self {
            port,
            _serving: serving,
        }
    }
}

fn page(address: IpAddr, port: u16) -> Option<String> {
    let mut stream = TcpStream::connect((address, port)).ok()?;
    stream.set_read_timeout(Some(DEADLINE)).unwrap();
    let mut page = String::new();
    stream.read_to_string(&mut page).ok()?;
    Some(page)
}

fn is_taken(address: IpAddr, port: u16) -> bool {
    match TcpListener::bind((address, port)) {
        Ok(_) => false,
        Err(error) if error.kind() == ErrorKind::AddrInUse => true,
        Err(error) => panic!("{address}:{port}: {error}"),
    }
}

fn greeting(connected: &Connected) -> String {
    let stream = UnixStream::connect(&connected.socket).unwrap();
    stream.set_read_timeout(Some(DEADLINE)).unwrap();
    let mut greeting = String::new();
    (&stream).read_to_string(&mut greeting).unwrap();
    greeting
}

#[test]
fn two_hosts_are_reached_at_once_and_nothing_is_left_after_drop() {
    let world = World::new(&["home", "studio", "stuck"]);
    world.approve_all();
    let _home = world.host("home", Conduct::Serves);
    let _studio = world.host("studio", Conduct::Serves);
    let stuck = world.host("stuck", Conduct::AcceptsAndIsSilent);
    let left_by_a_dead_viewer = PrivateDir::open(&world.path("r/left")).unwrap();
    fs::write(left_by_a_dead_viewer.path().join("noa-viewer.lock"), "").unwrap();
    let viewing = world.view();
    viewing.list(3);
    for device in viewing.handle.devices().unwrap() {
        assert_eq!(device.trust, Trust::Trusted);
        let key = world.key(&device.name.to_string()).public();
        assert_eq!(device.fingerprint, key.fingerprint());
    }

    viewing.connect("stuck").unwrap();
    until("a dial of the stuck host", || {
        (stuck.dials() > 0).then_some(())
    });
    viewing.connect("home").unwrap();
    viewing.connect("studio").unwrap();
    let home = viewing.is_up("home");
    let studio = viewing.is_up("studio");
    assert_eq!(
        viewing.handle.link(&name("stuck")),
        Link::Down(Reason::Connecting)
    );
    assert_ne!(home.socket, studio.socket);
    assert!(home.token.reveal().starts_with("secret-home-"));
    assert!(studio.token.reveal().starts_with("secret-studio-"));
    assert_eq!(greeting(&home), "home");
    assert_eq!(greeting(&studio), "studio");

    assert!(!format!("{home:?}").contains("secret"));
    let running = world.viewer_processes();
    assert!(
        running
            .iter()
            .all(|(_, command)| !command.contains("secret"))
    );
    let of = |end: &str| running.iter().any(|(_, command)| command.ends_with(end));
    assert!(of("-- noa-home") && of("-- noa-studio") && of("-- noa-stuck"));

    let mut told: Vec<Notice> = Vec::new();
    until("the notice of a link", || {
        told.extend(viewing.notices.try_iter());
        told.contains(&Notice::LinkChanged(name("home")))
            .then_some(())
    });
    drop(viewing.handle);
    told.extend(viewing.notices.try_iter());
    assert!(told.contains(&Notice::LinkChanged(name("home"))));
    assert_eq!(viewing.notices.try_recv(), Err(TryRecvError::Disconnected));
    assert_eq!(fs::read_dir(world.path("r")).unwrap().count(), 0);
    until("the end of every process", || {
        let now = processes();
        let left = |old: &(u32, String)| now.iter().any(|new| (new.0, &new.2) == (old.0, &old.1));
        (!running.iter().any(left) && world.viewer_processes().is_empty()).then_some(())
    });
}

#[test]
fn a_host_that_is_not_trusted_or_has_another_key_is_never_dialled() {
    let world = World::new(&["home", "new", "other"]);
    world.approve("home", world.key("home").public());
    world.approve("other", world.key("new").public());
    let home = world.host("home", Conduct::Serves);
    let new = world.host("new", Conduct::Serves);
    let other = world.host("other", Conduct::Serves);
    let viewing = world.view();
    viewing.list(3);
    let trust = |host: &str| {
        let devices = viewing.handle.devices().unwrap();
        let found = devices.iter().find(|device| device.name == name(host));
        found.unwrap().trust
    };
    assert_eq!(trust("home"), Trust::Trusted);
    assert_eq!(trust("new"), Trust::Unknown);
    assert_eq!(trust("other"), Trust::KeyChanged);
    assert!(matches!(
        viewing.connect("new"),
        Err(ConnectError::NotTrusted(_))
    ));
    assert!(matches!(
        viewing.connect("other"),
        Err(ConnectError::KeyChanged(_))
    ));

    viewing.connect("home").unwrap();
    viewing.is_up("home");
    let approved = world.key("home").public().fingerprint();
    TrustStore::new(world.path("office"))
        .revoke(Role::Host, &name("home"), &approved)
        .unwrap();
    viewing.is_down("home", Reason::NotTrusted);
    assert_eq!(home.dials(), 1);
    assert_eq!((new.dials(), other.dials()), (0, 0));

    world.approve_all();
    viewing.connect("new").unwrap();
    assert_eq!(greeting(&viewing.is_up("new")), "new");
    assert_eq!(greeting(&viewing.is_up("home")), "home");
    assert_eq!(other.dials(), 0);
}

#[test]
fn a_host_that_answers_with_another_key_than_the_hub_lists_is_not_connected() {
    let world = World::new(&["home", "impostor"]);
    world.approve_all();
    let key = world.key("impostor");
    let _home = SmallHost::start(&world, "home", key, Conduct::Serves);
    let viewing = world.view();
    viewing.connect("home").unwrap();
    viewing.is_down("home", Reason::KeyChanged);
}

#[test]
fn a_link_comes_back_with_a_new_path_and_token_whatever_ended_it() {
    let world = World::new(&["home"]);
    world.approve_all();
    let host = world.host("home", Conduct::Serves);
    let viewing = world.view();
    viewing.connect("home").unwrap();
    let first = viewing.is_up("home");

    world.kill_the_master_of("noa-home");
    let second = viewing.is_up_anew("home", &first);
    assert_eq!(greeting(&second), "home");

    world.kill_the_master_of("hub.test");
    let third = viewing.is_up_anew("home", &second);
    assert_eq!(greeting(&third), "home");

    host.end_sessions();
    let fourth = viewing.is_up_anew("home", &third);
    assert_eq!(greeting(&fourth), "home");

    viewing.handle.wake();
    let fifth = viewing.is_up_anew("home", &fourth);
    assert_eq!(greeting(&fifth), "home");

    viewing.handle.disconnect(&name("home"));
    viewing.is_down("home", Reason::NotConnected);
    until("the end of the socket", || {
        (!fifth.socket.exists()).then_some(())
    });
    viewing.connect("home").unwrap();
    viewing.is_up_anew("home", &fifth);
}

#[test]
fn a_drop_does_not_wait_for_a_device_whose_master_never_answers() {
    let world = World::new(&["home"]);
    world.approve_all();
    let _host = world.host("home", Conduct::Serves);
    for _ in 0..5 {
        let viewing = world.view();
        viewing.connect("home").unwrap();
        viewing.is_up("home");
        world.signal_the_master_of("noa-home", "-STOP");
        let running = |end: &str| {
            let processes = world.viewer_processes();
            let found = processes.iter().find(|(_, command)| command.ends_with(end));
            found.map(|(pid, _)| *pid)
        };
        send_signal("-KILL", running("-- noa-home hello").unwrap());
        until("the question to the master", || {
            running("-O check -- noa-home")
        });
        let dropped = Instant::now();
        drop(viewing.handle);
        let took = dropped.elapsed();
        assert_eq!(world.viewer_processes(), []);
        assert!(took < WITHIN_THE_QUIT_OF_NOA, "a drop took {took:?}");
    }
}

#[test]
fn a_drop_does_not_wait_for_a_left_master_that_never_answers() {
    let world = World::with_a_closed_hub(&[]);
    for number in 0..5 {
        let left = PrivateDir::open(&world.path("r").join(format!("left{number}"))).unwrap();
        fs::write(left.path().join("noa-viewer.lock"), "").unwrap();
        let silent = UnixListener::bind(left.path().join("c")).unwrap();
        silent.set_nonblocking(true).unwrap();
        let viewing = world.view();
        let _asking = until("the question to the master", || silent.accept().ok());
        let dropped = Instant::now();
        drop(viewing.handle);
        let took = dropped.elapsed();
        assert_eq!(world.viewer_processes(), []);
        assert!(took < WITHIN_THE_QUIT_OF_NOA, "a drop took {took:?}");
    }
}

#[test]
fn a_hub_that_never_stops_listing_delays_neither_a_revocation_nor_the_end() {
    let mut world = World::with_a_closed_hub(&["home"]);
    world.approve_all();
    world.open_a_hub_that_never_stops_listing();
    let _host = world.host("home", Conduct::Serves);
    let viewing = world.view();
    let store = TrustStore::new(world.path("office"));
    let approved = world.key("home").public().fingerprint();
    let (step, steps) = mpsc::channel();
    thread::spawn(move || {
        viewing.connect("home").unwrap();
        viewing.is_up("home");
        store.revoke(Role::Host, &name("home"), &approved).unwrap();
        viewing.is_down("home", Reason::NotTrusted);
        step.send("revoked").unwrap();
        drop(viewing.handle);
        step.send("ended").unwrap();
    });
    assert_eq!(steps.recv_timeout(DEADLINE), Ok("revoked"));
    assert_eq!(steps.recv_timeout(DEADLINE), Ok("ended"));
    assert_eq!(fs::read_dir(world.path("r")).unwrap().count(), 0);
}

#[test]
fn a_wake_does_not_call_a_hub_that_answers_unreachable() {
    let mut world = World::with_a_closed_hub(&["home"]);
    world.approve_all();
    world.open_a_hub_that_can_hold_its_list();
    let viewing = world.view();
    viewing.connect("home").unwrap();
    viewing.is_down("home", Reason::Offline);

    fs::write(world.path("hold"), "").unwrap();
    viewing.handle.wake();
    let offline = Link::Down(Reason::Offline);
    let connecting = Link::Down(Reason::Connecting);
    let next = viewing.reaches("home", "changed", |link| *link != offline);
    assert_eq!(next, connecting);
    until("the next request for the list", || {
        world.path("asked").exists().then_some(())
    });
    assert_eq!(viewing.handle.link(&name("home")), connecting);

    fs::remove_file(world.path("hold")).unwrap();
    let next = viewing.reaches("home", "changed", |link| *link != connecting);
    assert_eq!(next, offline);
}

#[test]
fn a_notice_may_drop_the_handle_and_is_the_last_one() {
    let world = World::new(&["home"]);
    let shared: Arc<Mutex<Option<ViewerHandle>>> = Arc::default();
    let (call, calls) = mpsc::channel();
    let mut slot = shared.lock().unwrap();
    let handle = Viewer::start(world.settings(), {
        let shared = Arc::clone(&shared);
        move |_| {
            let handle = shared.lock().unwrap().take();
            let listed = handle.as_ref().map(|it| it.devices().unwrap().len());
            drop(handle);
            call.send(listed).unwrap();
        }
    });
    *slot = Some(handle);
    drop(slot);
    assert_eq!(calls.recv_timeout(DEADLINE), Ok(Some(1)));
    let after = calls.recv_timeout(DEADLINE);
    assert_eq!(after, Err(RecvTimeoutError::Disconnected));
    assert_eq!(fs::read_dir(world.path("r")).unwrap().count(), 0);
}

#[test]
fn a_host_that_comes_online_again_is_connected_without_the_wait() {
    let world = World::new(&["home"]);
    world.approve_all();
    let host = world.host("home", Conduct::LeavesDialsWaiting);
    let viewing = world.view();
    viewing.connect("home").unwrap();
    viewing.is_down("home", Reason::WaitingForApproval);
    let waiting_since = Instant::now();
    assert_eq!(host.dials(), 1);

    drop(host);
    viewing.is_down("home", Reason::Offline);
    let _host = world.host("home", Conduct::Serves);
    let connected = viewing.is_up("home");
    assert!(waiting_since.elapsed() < WAIT_FOR_APPROVAL);
    assert_eq!(greeting(&connected), "home");
}

#[test]
fn a_viewer_that_starts_without_its_hub_connects_when_the_hub_is_there() {
    let mut world = World::with_a_closed_hub(&["home"]);
    world.approve_all();
    let viewing = world.view();
    viewing.connect("home").unwrap();
    viewing.is_down("home", Reason::HubUnreachable);
    world.open_the_hub();
    let _host = world.host("home", Conduct::Serves);
    viewing.handle.wake();
    assert_eq!(greeting(&viewing.is_up("home")), "home");
}

#[test]
fn a_server_on_either_loopback_address_of_the_host_is_reached_by_both_here() {
    let world = World::new(&["home"]);
    world.approve_all();
    let _host = world.host("home", Conduct::Serves);
    let servers = [
        (WebServer::start(V4, "on 127.0.0.1"), "on 127.0.0.1"),
        (WebServer::start(V6, "on ::1"), "on ::1"),
    ];
    let viewing = world.view();
    viewing.connect("home").unwrap();
    let first = viewing.is_up("home");
    let forward = |server: &WebServer| viewing.forward("home", server.port).unwrap();
    let locals = servers.each_ref().map(|(server, _)| forward(server));
    let shows_both = || {
        for ((server, text), local) in servers.iter().zip(locals) {
            assert_ne!(local, server.port);
            for address in [V4, V6] {
                until("the page of the host", || {
                    (page(address, local)? == *text).then_some(())
                });
            }
            assert_eq!(forward(server), local);
        }
    };
    shows_both();

    world.kill_the_master_of("noa-home");
    viewing.is_up_anew("home", &first);
    shows_both();

    viewing.handle.disconnect(&name("home"));
    until("the end of every forward", || {
        let mut ends = locals.iter().flat_map(|&local| [(V4, local), (V6, local)]);
        (!ends.any(|(address, local)| is_taken(address, local))).then_some(())
    });
    assert_eq!(
        viewing.forward("home", servers[0].0.port),
        Err(Reason::NotConnected)
    );
}

#[test]
fn a_port_that_was_forwarded_is_not_told_once_its_connection_has_ended() {
    let world = World::new(&["home"]);
    world.approve_all();
    let _host = world.host("home", Conduct::Serves);
    let server = WebServer::start(V4, "of the host");
    let viewing = world.view();
    viewing.connect("home").unwrap();
    let first = viewing.is_up("home");
    let port = NonZeroU16::new(server.port).unwrap();
    let answered_but_not_read = || {
        let forwarding = viewing.handle.forward(&name("home"), port);
        (forwarding, viewing.forward("home", server.port).unwrap())
    };

    let (before_the_loss, local) = answered_but_not_read();
    world.kill_the_master_of("noa-home");
    viewing.is_up_anew("home", &first);
    assert_eq!(before_the_loss.wait(), Err(Reason::Lost));

    let (before_the_end, same_local) = answered_but_not_read();
    assert_eq!(same_local, local);
    viewing.handle.disconnect(&name("home"));
    let _programs = [V4, V6].map(|address| {
        until("the port for a program here", || {
            TcpListener::bind((address, local)).ok()
        })
    });
    assert_eq!(before_the_end.wait(), Err(Reason::Lost));
}

#[test]
fn a_forward_has_the_port_of_the_host_unless_a_program_here_has_it() {
    let world = World::new(&["home"]);
    world.approve_all();
    let _host = world.host("home", Conduct::Serves);
    let viewing = world.view();
    viewing.connect("home").unwrap();
    viewing.is_up("home");

    let port = until("a forward on the port of the host", || {
        let port = port_of(&listen_on_one_address(V4));
        (viewing.forward("home", port).unwrap() == port).then_some(port)
    });
    assert!(is_taken(V4, port) && is_taken(V6, port));

    for address in [V4, V6] {
        let program = listen_on_one_address(address);
        let port = port_of(&program);
        let local = viewing.forward("home", port).unwrap();
        assert_ne!(local, port);
        assert!(is_taken(V4, local) && is_taken(V6, local));
        let other = if address == V4 { V6 } else { V4 };
        until("the free address of the program's port", || {
            (!is_taken(other, port)).then_some(())
        });
        assert_eq!(program.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    }
}

struct Bridge {
    pid: u32,
    here: UnixStream,
    carrying: JoinHandle<Result<(), Reason>>,
}

impl Bridge {
    fn open(viewing: &Viewing, directory: &str) -> Self {
        let command = session::Command::WebPreview(directory.into());
        let session = viewing.handle.open(&name("home"), &command).unwrap();
        let (here, program) = UnixStream::pair().unwrap();
        here.set_read_timeout(Some(DEADLINE)).unwrap();
        here.set_write_timeout(Some(DEADLINE)).unwrap();
        let carrying = thread::spawn(move || session.carry(&program));
        let mut line = Vec::new();
        while !line.ends_with(b"\n") {
            let mut byte = [0];
            (&here).read_exact(&mut byte).unwrap();
            line.extend(byte);
        }
        let line = String::from_utf8(line).unwrap();
        let (pid, told) = line.trim_end().split_once(' ').unwrap();
        assert_eq!(session::Command::parse(told), Some(command));
        Self {
            pid: pid.parse().unwrap(),
            here,
            carrying,
        }
    }

    fn echoes(&self, kib: u32, seed: u8) {
        let sent: Vec<u8> = (0..kib * 1024)
            .map(|index| (index.wrapping_mul(2_654_435_761) >> 24) as u8 ^ seed)
            .collect();
        let mut returned = vec![0; sent.len()];
        thread::scope(|scope| {
            scope.spawn(|| (&self.here).write_all(&sent).unwrap());
            (&self.here).read_exact(&mut returned).unwrap();
        });
        assert!(returned == sent, "the bytes came back changed");
    }

    fn has_ended_there(&self) -> bool {
        processes().iter().all(|process| process.0 != self.pid)
    }

    fn ends(self) {
        let mut rest = Vec::new();
        (&self.here).read_to_end(&mut rest).unwrap();
        assert_eq!(rest, b"");
        assert_eq!(self.carrying.join().unwrap(), Ok(()));
    }
}

#[test]
fn bridges_to_the_host_run_side_by_side_over_one_dial_and_end_with_it() {
    let world = World::new(&["home"]);
    world.approve_all();
    let host = world.host("home", Conduct::Serves);
    let viewing = world.view();
    let command = session::Command::WebPreview("/".into());
    let refusal = |viewing: &Viewing| viewing.handle.open(&name("home"), &command).err();
    assert_eq!(refusal(&viewing), Some(Reason::NotConnected));
    viewing.connect("home").unwrap();
    let first = viewing.is_up("home");

    let one = Bridge::open(&viewing, "/repo with spaces/日本語");
    let other = Bridge::open(&viewing, "/it's; \"a\"\nb");
    thread::scope(|scope| {
        scope.spawn(|| one.echoes(3 * 1024, 1));
        scope.spawn(|| other.echoes(3 * 1024, 2));
    });

    let more: Vec<Bridge> = (0..10).map(|_| Bridge::open(&viewing, "/")).collect();
    for bridge in more {
        bridge.here.shutdown(Shutdown::Write).unwrap();
        until("the end of the bridge there", || {
            bridge.has_ended_there().then_some(())
        });
        bridge.ends();
    }
    other.echoes(64, 3);
    assert_eq!(host.dials(), 1);

    world.kill_the_master_of("noa-home");
    until("the end of both bridges there", || {
        (one.has_ended_there() && other.has_ended_there()).then_some(())
    });
    one.ends();
    other.ends();
    let second = viewing.is_up_anew("home", &first);
    let last = Bridge::open(&viewing, "/");
    last.echoes(64, 4);

    viewing.handle.disconnect(&name("home"));
    until("the end of the last bridge there", || {
        last.has_ended_there().then_some(())
    });
    last.ends();
    viewing.is_down("home", Reason::NotConnected);
    assert_eq!(refusal(&viewing), Some(Reason::NotConnected));
    until("the end of the socket", || {
        (!second.socket.exists()).then_some(())
    });
}
