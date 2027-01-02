use std::io::Read;
use std::net::Ipv6Addr;
use std::num::NonZeroU16;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use super::files::{PrivateDir, check_control_path, check_socket_path, remove_stale_socket};
use super::quote::{client_path, config_word, forward_field, proxy_command};
use super::{DeviceKey, Doing, Process, SSH, SshError, UserName};
use crate::device::{DeviceName, PublicKey};
use crate::hub;

const COMMON_OPTIONS: [&str; 7] = [
    "IdentitiesOnly=yes",
    "IdentityAgent=none",
    "BatchMode=yes",
    "StrictHostKeyChecking=yes",
    "UpdateHostKeys=no",
    "ServerAliveInterval=5",
    "ServerAliveCountMax=3",
];
const KEYSTROKE_OPTION: &str = "ObscureKeystrokeTiming=no";
const KNOWN_HOSTS_FILE: &str = "known_hosts";
const ANSWER_TIME: Duration = Duration::from_secs(5);
const ANSWER_POLL: Duration = Duration::from_millis(5);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HubAddress {
    user: Option<UserName>,
    host: String,
    port: Option<u16>,
    proxy: Option<String>,
}

impl HubAddress {
    pub fn through(self, proxy: &Command) -> Self {
        Self {
            proxy: Some(proxy_command(proxy)),
            ..self
        }
    }
}

impl FromStr for HubAddress {
    type Err = SshError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let (user, rest) = match text.split_once('@') {
            Some((user, rest)) => {
                let user = user.parse().map_err(|_| SshError::InvalidHubAddress)?;
                (Some(user), rest)
            }
            None => (None, text),
        };
        parse_host(rest)
            .map(|(host, port)| Self {
                user,
                host,
                port,
                proxy: None,
            })
            .ok_or(SshError::InvalidHubAddress)
    }
}

fn parse_host(text: &str) -> Option<(String, Option<u16>)> {
    let (host, port) = match text.strip_prefix('[') {
        Some(rest) => {
            let (host, port) = rest.split_once(']')?;
            host.parse::<Ipv6Addr>().ok()?;
            let port = match port {
                "" => None,
                port => Some(port.strip_prefix(':')?),
            };
            (host, port)
        }
        None => {
            let (host, port) = match text.split_once(':') {
                Some((host, port)) => (host, Some(port)),
                None => (text, None),
            };
            let valid = |byte: u8| byte.is_ascii_alphanumeric() || b".-_".contains(&byte);
            if host.is_empty() || host.starts_with('-') || !host.bytes().all(valid) {
                return None;
            }
            (host, port)
        }
    };
    let port = match port {
        Some(digits) if digits.bytes().all(|byte| byte.is_ascii_digit()) => {
            Some(digits.parse().ok().filter(|port| *port != 0)?)
        }
        Some(_) => return None,
        None => None,
    };
    Some((host.to_owned(), port))
}

#[derive(Clone, Debug)]
pub struct Client {
    arguments: Vec<String>,
    stopping: Arc<AtomicBool>,
}

impl Client {
    pub fn new(key: &DeviceKey) -> Result<Self, SshError> {
        let knows_keystroke_option = Command::new(SSH)
            .args(["-G", "-F", "none", "-o", KEYSTROKE_OPTION, "host"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .doing(format!("cannot run {SSH}"))?
            .success();
        Self::with_keystroke_option(key, knows_keystroke_option)
    }

    fn with_keystroke_option(key: &DeviceKey, known: bool) -> Result<Self, SshError> {
        let mut arguments = vec!["-F".to_owned(), "none".to_owned()];
        for option in COMMON_OPTIONS
            .into_iter()
            .chain(known.then_some(KEYSTROKE_OPTION))
        {
            push_option(&mut arguments, option);
        }
        let file = config_word(&client_path(key.file())?);
        push_option(&mut arguments, &format!("IdentityFile={file}"));
        Ok(Self {
            arguments,
            stopping: Arc::default(),
        })
    }

    pub(crate) fn asking_until(self, stopping: Arc<AtomicBool>) -> Self {
        Self { stopping, ..self }
    }
}

fn push_option(arguments: &mut Vec<String>, option: &str) {
    arguments.extend(["-o".to_owned(), option.to_owned()]);
}

#[derive(Debug)]
struct Link {
    arguments: Vec<String>,
    host: String,
    control: PathBuf,
    proxy: Option<String>,
    stopping: Arc<AtomicBool>,
}

impl Link {
    fn new(
        client: &Client,
        known_hosts: &Path,
        control: &Path,
        host: String,
    ) -> Result<Self, SshError> {
        check_control_path(control)?;
        let mut arguments = client.arguments.clone();
        let known_hosts = config_word(&client_path(known_hosts)?);
        push_option(&mut arguments, &format!("UserKnownHostsFile={known_hosts}"));
        arguments.extend(["-S".to_owned(), client_path(control)?, "-T".to_owned()]);
        Ok(Self {
            arguments,
            host,
            control: control.to_owned(),
            proxy: None,
            stopping: Arc::clone(&client.stopping),
        })
    }

    fn command(&self, arguments: &[&str]) -> Command {
        let mut command = Command::new(SSH);
        command
            .args(&self.arguments)
            .args(arguments)
            .args(["--", &self.host])
            .env("SHELL", "/bin/sh")
            .stdin(Stdio::null())
            .stdout(Stdio::null());
        command
    }

    fn master(&self) -> Command {
        let proxy = self.proxy.as_ref();
        let proxy = proxy.map(|proxy| format!("ProxyCommand={proxy}"));
        let mut options = vec!["-o", "ControlMaster=yes", "-N"];
        options.extend(proxy.iter().flat_map(|proxy| ["-o", proxy]));
        self.command(&options)
    }

    fn start(&self, stderr: Stdio) -> Result<Process, SshError> {
        remove_stale_socket(&self.control)?;
        Process::spawn(self.master().stderr(stderr))
    }

    fn control(&self, operation: &str) -> Command {
        self.command(&["-O", operation])
    }

    fn is_up(&self) -> Result<bool, SshError> {
        match self.ask(&mut self.control("check")) {
            Ok(()) => Ok(true),
            Err(SshError::Failed { .. } | SshError::NoAnswer(_)) => Ok(false),
            Err(error) => Err(error),
        }
    }

    fn stop(&self) -> Result<(), SshError> {
        self.ask(&mut self.control("exit"))
    }

    fn ask(&self, command: &mut Command) -> Result<(), SshError> {
        let (mut stderr, theirs) = UnixStream::pair().doing("cannot make a socket pair")?;
        stderr
            .set_nonblocking(true)
            .doing("cannot set up a socket pair")?;
        let mut process = Process::spawn(command.stderr(OwnedFd::from(theirs)))?;
        let deadline = Instant::now() + ANSWER_TIME;
        let status = loop {
            if let Some(status) = process.status()? {
                break status;
            }
            if Instant::now() >= deadline || self.stopping.load(Ordering::Relaxed) {
                return Err(SshError::NoAnswer(self.control.clone()));
            }
            thread::sleep(ANSWER_POLL);
        };
        if status.success() {
            return Ok(());
        }
        let mut message = Vec::new();
        let _ = stderr.read_to_end(&mut message);
        Err(SshError::Failed {
            program: SSH.to_owned(),
            message: String::from_utf8_lossy(&message).trim().to_owned(),
        })
    }
}

/// ssh_config(5), GlobalKnownHostsFile: the hub's host key is accepted from the user's
/// known hosts, which the caller names, and from the system's, as the person's own ssh
/// does.
#[derive(Debug)]
pub struct HubLink {
    client: Client,
    link: Link,
}

impl HubLink {
    pub fn new(
        client: &Client,
        address: &HubAddress,
        known_hosts: &Path,
        directory: &PrivateDir,
        control: &str,
    ) -> Result<Self, SshError> {
        let control = directory.socket(control)?;
        let mut link = Link::new(client, known_hosts, &control, address.host.clone())?;
        if let Some(user) = &address.user {
            link.arguments.extend(["-l".to_owned(), user.to_string()]);
        }
        if let Some(port) = address.port {
            link.arguments.extend(["-p".to_owned(), port.to_string()]);
        }
        link.proxy = address.proxy.clone();
        Ok(Self {
            client: client.clone(),
            link,
        })
    }

    pub fn master(&self) -> Command {
        self.link.master()
    }

    pub fn start(&self, stderr: Stdio) -> Result<Process, SshError> {
        self.link.start(stderr)
    }

    pub fn is_up(&self) -> Result<bool, SshError> {
        self.link.is_up()
    }

    pub fn stop(&self) -> Result<(), SshError> {
        self.link.stop()
    }

    /// ssh_config(5), ControlPath: without a master, ssh connects by itself. The
    /// ProxyCommand makes that connection fail.
    fn session(&self, command: &hub::Command) -> Command {
        let mut session =
            self.link
                .command(&["-o", "ControlMaster=no", "-o", "ProxyCommand=false"]);
        session.arg(hub_command(command));
        session
    }

    pub fn open(
        &self,
        command: &hub::Command,
        stderr: Stdio,
    ) -> Result<(Process, UnixStream), SshError> {
        open_session(&mut self.session(command), stderr)
    }
}

fn open_session(session: &mut Command, stderr: Stdio) -> Result<(Process, UnixStream), SshError> {
    let doing = "cannot make a socket pair";
    let (ours, theirs) = UnixStream::pair().doing(doing)?;
    let stdin = OwnedFd::from(theirs.try_clone().doing(doing)?);
    let process = Process::spawn(
        session
            .stdin(stdin)
            .stdout(OwnedFd::from(theirs))
            .stderr(stderr),
    )?;
    Ok((process, ours))
}

fn hub_command(command: &hub::Command) -> String {
    match command {
        hub::Command::Register => "noa-hub register".to_owned(),
        hub::Command::List => "noa-hub list".to_owned(),
        hub::Command::Accept(id) => format!("noa-hub accept {id}"),
        hub::Command::Dial(device) => format!("noa-hub dial {device}"),
    }
}

#[derive(Debug)]
pub struct DeviceLink {
    link: Link,
}

impl DeviceLink {
    pub fn new(
        hub: &HubLink,
        directory: &PrivateDir,
        device: &DeviceName,
        user: &UserName,
        approved: &PublicKey,
        control: &str,
    ) -> Result<Self, SshError> {
        let control = directory.socket(control)?;
        let alias = format!("noa-{device}");
        let known_hosts = directory.path().join(KNOWN_HOSTS_FILE);
        let mut link = Link::new(&hub.client, &known_hosts, &control, alias.clone())?;
        let dial = hub.session(&hub::Command::Dial(device.clone()));
        for option in [
            "GlobalKnownHostsFile=/dev/null".to_owned(),
            format!("HostKeyAlias={alias}"),
            format!("ProxyCommand={}", proxy_command(&dial)),
        ] {
            push_option(&mut link.arguments, &option);
        }
        link.arguments.extend(["-l".to_owned(), user.to_string()]);
        directory.write_new(&[(KNOWN_HOSTS_FILE, &format!("{alias} {approved}\n"))])?;
        Ok(Self { link })
    }

    pub fn master(&self) -> Command {
        self.link.master()
    }

    pub fn start(&self, stderr: Stdio) -> Result<Process, SshError> {
        self.link.start(stderr)
    }

    pub fn is_up(&self) -> Result<bool, SshError> {
        self.link.is_up()
    }

    pub fn stop(&self) -> Result<(), SshError> {
        self.link.stop()
    }

    /// ssh_config(5): the first obtained value is used, so these options come before the
    /// ProxyCommand of the master, and a session without a master never dials.
    fn session(&self, command: &str) -> Command {
        let base = self.link.command(&[]);
        let mut session = Command::new(SSH);
        session
            .args(["-o", "ControlMaster=no", "-o", "ProxyCommand=false"])
            .args(base.get_args())
            .arg(command)
            .env("SHELL", "/bin/sh");
        session
    }

    pub fn open(&self, command: &str, stderr: Stdio) -> Result<(Process, UnixStream), SshError> {
        open_session(&mut self.session(command), stderr)
    }

    pub fn forward(&self, directory: &PrivateDir, socket: &str, port: u16) -> Result<(), SshError> {
        let socket = directory.socket(socket)?;
        let mut command = self.forward_command(&socket, port)?;
        remove_stale_socket(&socket)?;
        self.link.ask(&mut command)
    }

    fn forward_command(&self, socket: &Path, port: u16) -> Result<Command, SshError> {
        check_socket_path(socket)?;
        let socket = forward_field(&client_path(socket)?);
        let forward = format!("{socket}:127.0.0.1:{port}");
        Ok(self.link.command(&["-O", "forward", "-L", &forward]))
    }

    pub fn forward_loopback(&self, local: u16, port: NonZeroU16) -> Result<(), SshError> {
        let opened = self
            .link
            .ask(&mut self.loopback_command("forward", local, port));
        if let Err(SshError::Failed { .. }) = &opened {
            let _ = self
                .link
                .ask(&mut self.loopback_command("cancel", local, port));
        }
        opened
    }

    fn loopback_command(&self, operation: &str, local: u16, port: NonZeroU16) -> Command {
        let [v4, v6] =
            ["127.0.0.1", "[::1]"].map(|address| format!("{address}:{local}:localhost:{port}"));
        self.link.command(&["-O", operation, "-L", &v4, "-L", &v6])
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixListener;

    use super::super::testing::{TempDir, printed};
    use super::*;

    const APPROVED: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8g";
    const ID: &str = "0123456789abcdef0123456789abcdef";

    struct Fixture {
        temp: TempDir,
        directory: PrivateDir,
        hub: HubLink,
    }

    impl Fixture {
        fn new(address: &str) -> Self {
            Self::with_client(address, |key| Client::with_keystroke_option(key, true))
        }

        fn with_client(
            address: &str,
            client: impl FnOnce(&DeviceKey) -> Result<Client, SshError>,
        ) -> Self {
            let temp = TempDir::new();
            let directory = PrivateDir::open(&temp.0.join("a %b")).unwrap();
            let key = DeviceKey::load_or_create(directory.path()).unwrap();
            let hub = HubLink::new(
                &client(&key).unwrap(),
                &address.parse().unwrap(),
                Path::new("/home/me/.ssh/known_hosts"),
                &directory,
                "hub",
            )
            .unwrap();
            Self {
                temp,
                directory,
                hub,
            }
        }

        fn device(&self) -> DeviceLink {
            self.device_in(&self.directory, APPROVED).unwrap()
        }

        fn device_in(
            &self,
            directory: &PrivateDir,
            approved: &str,
        ) -> Result<DeviceLink, SshError> {
            DeviceLink::new(
                &self.hub,
                directory,
                &"home-mini".parse().unwrap(),
                &"owner".parse().unwrap(),
                &approved.parse().unwrap(),
                "device",
            )
        }

        fn arguments(&self, command: &Command) -> Vec<String> {
            assert_eq!(command.get_program(), SSH);
            let temp = self.temp.0.to_str().unwrap();
            command
                .get_args()
                .map(|argument| argument.to_str().unwrap().replace(temp, "TEMP"))
                .collect()
        }
    }

    fn common(known_hosts: &str, control: &str) -> Vec<String> {
        let known_hosts = format!("UserKnownHostsFile=\"{known_hosts}\"");
        let mut arguments = vec!["-F", "none"];
        for option in [
            "IdentitiesOnly=yes",
            "IdentityAgent=none",
            "BatchMode=yes",
            "StrictHostKeyChecking=yes",
            "UpdateHostKeys=no",
            "ServerAliveInterval=5",
            "ServerAliveCountMax=3",
            "ObscureKeystrokeTiming=no",
            "IdentityFile=\"TEMP/a %%b/device_ed25519\"",
            &known_hosts,
        ] {
            arguments.extend(["-o", option]);
        }
        arguments.extend(["-S", control, "-T"]);
        arguments.into_iter().map(str::to_owned).collect()
    }

    fn with(mut arguments: Vec<String>, more: &[&str]) -> Vec<String> {
        arguments.extend(more.iter().map(|&argument| argument.to_owned()));
        arguments
    }

    #[test]
    fn the_hub_link_checks_the_users_known_hosts() {
        let fixture = Fixture::new("noa@hub.example:2222");
        let base = with(
            common("/home/me/.ssh/known_hosts", "TEMP/a %%b/hub"),
            &["-l", "noa", "-p", "2222"],
        );
        let master = fixture.arguments(&fixture.hub.master());
        let expected = ["-o", "ControlMaster=yes", "-N", "--", "hub.example"];
        assert_eq!(master, with(base.clone(), &expected));

        for operation in ["check", "exit"] {
            let control = fixture.arguments(&fixture.hub.link.control(operation));
            let expected = ["-O", operation, "--", "hub.example"];
            assert_eq!(control, with(base.clone(), &expected));
        }

        let dial = hub::Command::Dial("office".parse().unwrap());
        let session = fixture.arguments(&fixture.hub.session(&dial));
        let expected = [
            "-o",
            "ControlMaster=no",
            "-o",
            "ProxyCommand=false",
            "--",
            "hub.example",
            "noa-hub dial office",
        ];
        assert_eq!(session, with(base, &expected));
    }

    #[test]
    fn only_the_master_goes_through_the_proxy_of_the_hub() {
        let mut proxy = Command::new("/usr/bin/nc");
        proxy.args(["-U", "/a %b/it's"]);
        let mut fixture = Fixture::new("hub.example");
        let direct = fixture.arguments(&fixture.hub.master());
        let address: HubAddress = "hub.example".parse().unwrap();
        fixture.hub = HubLink::new(
            &fixture.hub.client,
            &address.through(&proxy),
            Path::new("/home/me/.ssh/known_hosts"),
            &fixture.directory,
            "hub",
        )
        .unwrap();
        let expected = r"ProxyCommand='/usr/bin/nc' '-U' '/a %%b/it'\''s'";
        let mut through = fixture.arguments(&fixture.hub.master());
        let options = through.len() - 4..through.len() - 2;
        assert_eq!(through.drain(options).collect::<Vec<_>>(), ["-o", expected]);
        assert_eq!(through, direct);
        let session = fixture.arguments(&fixture.hub.session(&hub::Command::List));
        assert!(!session.iter().any(|argument| argument == expected));
    }

    #[test]
    fn a_master_that_never_answers_counts_as_lost() {
        let fixture = Fixture::with_client("hub.example", Client::new);
        let device = fixture.device();
        let _hung: Vec<_> = ["hub", "device"]
            .map(|name| UnixListener::bind(fixture.directory.path().join(name)).unwrap())
            .into();
        let stop = || device.stop();
        let forward = || device.forward(&fixture.directory, "s", 1);
        let asks: [&(dyn Fn() -> Result<(), SshError> + Sync); 2] = [&stop, &forward];
        let started = Instant::now();
        thread::scope(|scope| {
            let hub = &fixture.hub;
            scope.spawn(move || assert!(!hub.is_up().unwrap()));
            for ask in asks {
                scope.spawn(move || {
                    let error = ask().unwrap_err();
                    assert!(matches!(error, SshError::NoAnswer(_)), "{error}");
                });
            }
        });
        assert!(started.elapsed() >= ANSWER_TIME);

        let directory = fixture.directory.path().to_str().unwrap();
        let asking = printed(Command::new("ps").args(["-A", "-ww", "-o", "command="]));
        let directory = directory.replace('%', "%%");
        let left = asking.lines().filter(|line| line.contains(&directory));
        assert_eq!(left.count(), 0, "ssh processes are left");
    }

    #[test]
    fn a_remote_hub_setting_reaches_ssh_as_it_is_written() {
        let fixture = Fixture::new("noa-admin_1.x+y@my_hub-2:65535");
        let expected = [
            "-l",
            "noa-admin_1.x+y",
            "-p",
            "65535",
            "-o",
            "ControlMaster=yes",
            "-N",
            "--",
            "my_hub-2",
        ];
        let master = fixture.arguments(&fixture.hub.master());
        assert!(master.ends_with(&expected.map(str::to_owned)), "{master:?}");
    }

    #[test]
    fn the_hub_reads_back_each_command() {
        for command in [
            hub::Command::Register,
            hub::Command::List,
            hub::Command::Accept(ID.parse().unwrap()),
            hub::Command::Dial("office".parse().unwrap()),
        ] {
            let text = hub_command(&command);
            assert_eq!(hub::Command::parse(&text), Some(command));
        }
    }

    #[test]
    fn the_device_link_goes_through_the_hub_and_knows_one_key() {
        let fixture = Fixture::new("hub.example");
        let device = fixture.device();
        let known_hosts = fixture.directory.path().join("known_hosts");
        assert_eq!(
            std::fs::read_to_string(known_hosts).unwrap(),
            format!("noa-home-mini {APPROVED}\n")
        );

        let dial: Vec<String> = with(
            common("/home/me/.ssh/known_hosts", "TEMP/a %%b/hub"),
            &[
                "-o",
                "ControlMaster=no",
                "-o",
                "ProxyCommand=false",
                "--",
                "hub.example",
                "noa-hub dial home-mini",
            ],
        )
        .iter()
        .map(|word| format!("'{}'", word.replace('%', "%%")))
        .collect();
        let proxy = format!("ProxyCommand='/usr/bin/ssh' {}", dial.join(" "));
        let base = with(
            common("TEMP/a %%b/known_hosts", "TEMP/a %%b/device"),
            &[
                "-o",
                "GlobalKnownHostsFile=/dev/null",
                "-o",
                "HostKeyAlias=noa-home-mini",
                "-o",
                &proxy,
                "-l",
                "owner",
            ],
        );
        let expected = ["-o", "ControlMaster=yes", "-N", "--", "noa-home-mini"];
        assert_eq!(
            fixture.arguments(&device.master()),
            with(base.clone(), &expected)
        );
        for operation in ["check", "exit"] {
            let expected = ["-O", operation, "--", "noa-home-mini"];
            assert_eq!(
                fixture.arguments(&device.link.control(operation)),
                with(base.clone(), &expected)
            );
        }

        let socket = fixture.directory.path().join("s:1");
        let forward = device.forward_command(&socket, 61771).unwrap();
        let expected = [
            "-O",
            "forward",
            "-L",
            r"TEMP/a %%b/s\:1:127.0.0.1:61771",
            "--",
            "noa-home-mini",
        ];
        assert_eq!(fixture.arguments(&forward), with(base.clone(), &expected));

        let port = NonZeroU16::new(3000).unwrap();
        for operation in ["forward", "cancel"] {
            let command = device.loopback_command(operation, 50_000, port);
            let expected = [
                "-O",
                operation,
                "-L",
                "127.0.0.1:50000:localhost:3000",
                "-L",
                "[::1]:50000:localhost:3000",
                "--",
                "noa-home-mini",
            ];
            assert_eq!(fixture.arguments(&command), with(base.clone(), &expected));
        }
    }

    #[test]
    fn a_session_on_the_device_link_never_dials_by_itself() {
        let fixture = Fixture::new("hub.example");
        let session = fixture.arguments(&fixture.device().session("hello"));
        assert_eq!(
            session[..4],
            ["-o", "ControlMaster=no", "-o", "ProxyCommand=false"]
        );
        assert!(session.ends_with(&["--", "noa-home-mini", "hello"].map(str::to_owned)));
    }

    #[test]
    fn a_later_link_does_not_change_the_key_of_an_earlier_one() {
        let fixture = Fixture::new("hub.example");
        let known_hosts = |link: &DeviceLink| {
            let given = link.link.arguments.iter().find_map(|argument| {
                let path = argument.strip_prefix("UserKnownHostsFile=\"")?;
                Some(path.strip_suffix('"')?.replace("%%", "%"))
            });
            std::fs::read_to_string(given.unwrap()).unwrap()
        };
        let other = APPROVED.replace("Hh8g", "Hh8h");
        let first = fixture.device();
        let error = fixture.device_in(&fixture.directory, &other).unwrap_err();
        assert!(matches!(error, SshError::Io { .. }), "{error}");
        assert_eq!(known_hosts(&first), format!("noa-home-mini {APPROVED}\n"));

        let directory = PrivateDir::open(&fixture.temp.0.join("second")).unwrap();
        let second = fixture.device_in(&directory, &other).unwrap();
        assert_eq!(known_hosts(&first), format!("noa-home-mini {APPROVED}\n"));
        assert_eq!(known_hosts(&second), format!("noa-home-mini {other}\n"));
    }

    #[test]
    fn the_keystroke_option_is_given_only_to_an_ssh_that_knows_it() {
        let temp = TempDir::new();
        let key = DeviceKey::load_or_create(&temp.0).unwrap();
        let given = |client: &Client| {
            client
                .arguments
                .iter()
                .any(|argument| argument == KEYSTROKE_OPTION)
        };
        assert!(!given(&Client::with_keystroke_option(&key, false).unwrap()));

        let read = printed(
            Command::new(SSH)
                .args(["-G", "-F", "none"])
                .args(Client::new(&key).unwrap().arguments)
                .arg("host"),
        );
        assert!(read.lines().any(|line| line == "hostname host"), "{read}");
    }

    #[test]
    fn a_socket_path_that_is_too_long_never_reaches_ssh() {
        let fixture = Fixture::new("hub");
        let long = "x".repeat(104);
        let directory = &fixture.directory;
        let error = fixture.device().forward(directory, &long, 1).unwrap_err();
        assert!(matches!(error, SshError::SocketPathTooLong { .. }));
        let address = "hub".parse().unwrap();
        let known_hosts = Path::new("/home/me/.ssh/known_hosts");
        let error =
            HubLink::new(&fixture.hub.client, &address, known_hosts, directory, &long).unwrap_err();
        assert!(matches!(error, SshError::SocketPathTooLong { .. }));
    }

    #[test]
    fn a_hub_address_is_a_host_with_an_optional_user_and_port() {
        let parts = |text: &str| {
            let address: HubAddress = text.parse().unwrap();
            let user = address.user.map(|user| user.to_string());
            (user, address.host, address.port)
        };
        let noa = Some("noa".to_owned());
        assert_eq!(parts("hub"), (None, "hub".into(), None));
        assert_eq!(parts("noa@hub"), (noa.clone(), "hub".into(), None));
        assert_eq!(
            parts("noa@203.0.113.7:443"),
            (noa, "203.0.113.7".into(), Some(443))
        );
        assert_eq!(parts("[::1]"), (None, "::1".into(), None));
        assert_eq!(parts("[::1]:22"), (None, "::1".into(), Some(22)));
        for bad in [
            "",
            "@hub",
            "noa@",
            "-oProxyCommand=id",
            "noa@-hub",
            "-x@hub",
            "hub:",
            "hub:0",
            "hub:+22",
            "hub:65536",
            "::1",
            "[::1",
            "[::1]22",
            "[hub]",
            "hub name",
            "hub;id",
            "ssh://hub",
            "a@b@hub",
        ] {
            assert!(bad.parse::<HubAddress>().is_err(), "{bad:?}");
        }
    }
}
