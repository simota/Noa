use std::ffi::OsString;
use std::fmt;
use std::fs::OpenOptions;
use std::io::{self, BufRead, IsTerminal, Read, Write};
use std::num::NonZeroU16;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, bail};
use noa_config::{RemoteHub, RemoteName};
use noa_remote::device::{DeviceName, InvalidDeviceName};
use noa_remote::session::Command as SessionCommand;
use noa_remote::ssh::{DeviceKey, UserName};
use noa_remote::trust::{
    ApprovedDevice, Fingerprint, InvalidFingerprint, Listing, PendingDevice, Role, TrustError,
    TrustStore,
};
use serde::{Deserialize, Serialize};

use crate::helper_program;

const EXIT_OK: i32 = 0;
const EXIT_ERROR: i32 = 1;
const EXIT_USAGE: i32 = 2;

const HUB_OUTPUT_LIMIT: u64 = 64 * 1024;

const USAGE: &str = "Usage: Noa +remote <command>

Commands:
  join [USER@]HOST[:PORT] --name NAME [--noa-hub PATH]
      Register this device on the hub through your own ssh login, and print the
      config lines to add. PATH is where noa-hub is on the hub, when its PATH
      does not have it.
  devices [--json]
      Show this device's name and fingerprint (its key is made when there is
      none), the approved viewers and hosts, and the requests that wait
  approve viewer|host NAME [--fingerprint SHA256:...]
      Approve a waiting request after you compared its fingerprint with the one
      `Noa +remote devices` shows on that device. --fingerprint answers without
      a question when it is equal
  revoke viewer|host NAME
      Take an approval back
  dismiss viewer|host NAME
      Drop a waiting request
  session FILE
      Used by Noa itself: do what a connected viewer asks for

A viewer operates this Noa. A host is a Noa that this one operates.
";

#[derive(Debug, PartialEq, Eq)]
enum Request {
    Help,
    Join(Join),
    Devices {
        json: bool,
    },
    Approve {
        role: Role,
        name: DeviceName,
        fingerprint: Option<Fingerprint>,
    },
    Revoke {
        role: Role,
        name: DeviceName,
    },
    Dismiss {
        role: Role,
        name: DeviceName,
    },
    Session(PathBuf),
}

#[derive(Debug, PartialEq, Eq)]
struct Join {
    hub: RemoteHub,
    name: DeviceName,
    noa_hub: ShellProgram,
}

pub(crate) fn run(args: &[String]) -> i32 {
    let request = match parse(args) {
        Ok(request) => request,
        Err(message) => {
            eprintln!("Noa +remote: {message}\n\n{USAGE}");
            return EXIT_USAGE;
        }
    };
    let terminal = Terminal {
        is_interactive: io::stdin().is_terminal() && io::stdout().is_terminal(),
        input: &mut io::stdin().lock(),
        out: &mut io::stdout().lock(),
    };
    let asked = std::env::var("SSH_ORIGINAL_COMMAND").ok();
    match execute(request, noa_config::remote_dir(), asked, terminal) {
        Ok(()) => EXIT_OK,
        Err(error) => {
            eprintln!("Noa +remote: {error:#}");
            EXIT_ERROR
        }
    }
}

struct Terminal<'a> {
    is_interactive: bool,
    input: &'a mut dyn BufRead,
    out: &'a mut dyn Write,
}

fn execute(
    request: Request,
    directory: Option<PathBuf>,
    asked: Option<String>,
    terminal: Terminal,
) -> anyhow::Result<()> {
    let directory = || directory.context("no data directory");
    let Terminal {
        is_interactive,
        input,
        out,
    } = terminal;
    match request {
        Request::Help => out.write_all(USAGE.as_bytes())?,
        Request::Join(request) => {
            let config = noa_config::default_config_path().context("no config directory")?;
            let joined = join(&request, &directory()?, &["ssh".into()])?;
            out.write_all(joined.text(&config).as_bytes())?;
        }
        Request::Devices { json } => {
            let (config, diagnostics) =
                noa_config::load_startup_config(noa_config::ConfigOverrides::default())?;
            for diagnostic in diagnostics {
                eprintln!("{}", diagnostic.message);
            }
            let devices = Devices::read(&directory()?, config.remote_name, unix_now_ms())?;
            let text = if json {
                devices.json()?
            } else {
                devices.text()
            };
            out.write_all(text.as_bytes())?;
        }
        Request::Approve {
            role,
            name,
            fingerprint,
        } => {
            let store = TrustStore::new(directory()?);
            let waiting = Waiting::find(&store, role, &name)?;
            match fingerprint {
                Some(fingerprint) => waiting.check(&fingerprint)?,
                None if is_interactive => waiting.ask(unix_now_ms(), input, out)?,
                None => return Err(waiting.no_terminal()),
            }
            waiting.approve(&store)?;
            writeln!(out, "Approved the {role} {name}.")?;
        }
        Request::Revoke { role, name } => {
            let store = TrustStore::new(directory()?);
            let approved = approved_fingerprint(&store, role, &name)?;
            store.revoke(role, &name, &approved)?;
            writeln!(out, "Revoked the {role} {name}.")?;
        }
        Request::Dismiss { role, name } => {
            TrustStore::new(directory()?).dismiss(role, &name)?;
            writeln!(out, "Dismissed the request of the {role} {name}.")?;
        }
        Request::Session(file) => match asked.as_deref().and_then(SessionCommand::parse) {
            Some(SessionCommand::Hello) => session(&file, input, out)?,
            Some(SessionCommand::WebPreview(directory)) => {
                become_bridge(helper_program::web_preview_control(), &directory, out)?;
            }
            None => bail!("this Noa has no such session"),
        },
    }
    Ok(())
}

fn parse(args: &[String]) -> Result<Request, String> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    if args.iter().any(|arg| matches!(*arg, "-h" | "--help")) {
        return Ok(Request::Help);
    }
    let (command, rest) = args.split_first().ok_or("a command is required")?;
    match *command {
        "join" => {
            let rest = Arguments::parse(rest, &["--name", "--noa-hub"])?;
            let name = rest.option("--name").ok_or("join needs --name NAME")?;
            let noa_hub = rest.option("--noa-hub").unwrap_or("noa-hub");
            let [hub] = rest.positional("join needs one [USER@]HOST[:PORT]")?;
            Ok(Request::Join(Join {
                hub: RemoteHub::parse(hub)
                    .ok_or("the hub is [USER@]HOST[:PORT], with an IPv6 address in brackets")?,
                name: device_name(name)?,
                noa_hub: ShellProgram::new(noa_hub)?,
            }))
        }
        "devices" => match rest {
            [] => Ok(Request::Devices { json: false }),
            ["--json"] => Ok(Request::Devices { json: true }),
            _ => Err("devices takes only --json".to_owned()),
        },
        "approve" => {
            let rest = Arguments::parse(rest, &["--fingerprint"])?;
            let fingerprint = rest
                .option("--fingerprint")
                .map(|text| {
                    text.parse()
                        .map_err(|error: InvalidFingerprint| error.to_string())
                })
                .transpose()?;
            let (role, name) = rest.device("approve")?;
            Ok(Request::Approve {
                role,
                name,
                fingerprint,
            })
        }
        "revoke" => {
            let (role, name) = Arguments::parse(rest, &[])?.device("revoke")?;
            Ok(Request::Revoke { role, name })
        }
        "dismiss" => {
            let (role, name) = Arguments::parse(rest, &[])?.device("dismiss")?;
            Ok(Request::Dismiss { role, name })
        }
        "session" => {
            let [file] = Arguments::parse(rest, &[])?.positional("session needs one FILE")?;
            Ok(Request::Session(file.into()))
        }
        other => Err(format!("unknown command: {other}")),
    }
}

struct Arguments<'a> {
    options: Vec<(&'a str, &'a str)>,
    positional: Vec<&'a str>,
}

impl<'a> Arguments<'a> {
    fn parse(args: &[&'a str], known: &[&str]) -> Result<Self, String> {
        let mut parsed = Self {
            options: Vec::new(),
            positional: Vec::new(),
        };
        let mut args = args.iter().copied();
        while let Some(arg) = args.next() {
            if !arg.starts_with('-') {
                parsed.positional.push(arg);
                continue;
            }
            if !known.contains(&arg) {
                return Err(format!("unknown option: {arg}"));
            }
            if parsed.options.iter().any(|(option, _)| *option == arg) {
                return Err(format!("{arg} is given twice"));
            }
            let value = args.next().ok_or_else(|| format!("{arg} needs a value"))?;
            parsed.options.push((arg, value));
        }
        Ok(parsed)
    }

    fn option(&self, name: &str) -> Option<&'a str> {
        let (_, value) = self.options.iter().find(|(option, _)| *option == name)?;
        Some(value)
    }

    fn positional<const N: usize>(self, needed: &str) -> Result<[&'a str; N], String> {
        self.positional.try_into().map_err(|_| needed.to_owned())
    }

    fn device(self, command: &str) -> Result<(Role, DeviceName), String> {
        let needed = format!("{command} needs viewer or host, and one NAME");
        let [role, name] = self.positional(&needed)?;
        let role = match role {
            "viewer" => Role::Viewer,
            "host" => Role::Host,
            _ => return Err(needed),
        };
        Ok((role, device_name(name)?))
    }
}

fn device_name(text: &str) -> Result<DeviceName, String> {
    text.parse()
        .map_err(|error: InvalidDeviceName| format!("{text:?}: {error}"))
}

#[derive(Debug, PartialEq, Eq)]
struct ShellProgram(String);

impl fmt::Display for ShellProgram {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl ShellProgram {
    fn new(path: &str) -> Result<Self, String> {
        let unquotable = |c: char| c.is_control() || "'\"\\".contains(c);
        if matches!(path, "" | "~/") || path.contains(unquotable) {
            return Err(
                "--noa-hub needs a path without quotes, backslashes and control characters"
                    .to_owned(),
            );
        }
        Ok(Self(shell_word(path)))
    }
}

fn shell_word(text: &str) -> String {
    let home = if text.starts_with("~/") { "~/" } else { "" };
    let rest = &text[home.len()..];
    let plain = |c: char| c.is_ascii_alphanumeric() || "/._-".contains(c);
    if rest.chars().all(plain) {
        return text.to_owned();
    }
    format!("{home}'{rest}'")
}

#[derive(Debug)]
struct Joined {
    hub: RemoteHub,
    name: DeviceName,
    fingerprint: Fingerprint,
    proxy: Option<String>,
}

impl Joined {
    fn text(&self, config: &Path) -> String {
        let Self {
            hub,
            name,
            fingerprint,
            proxy,
        } = self;
        let mut text = format!(
            "This device is registered on the hub.
  Name:        {name}
  Fingerprint: {fingerprint}

Add these lines to {}:
  remote-hub = {hub}
  remote-name = {name}
",
            config.display()
        );
        if let Some(proxy) = proxy {
            text += &format!(
                "
Your ssh config reaches the hub with `{proxy}`. Noa's own connection does
not use it: {hub} has to be reachable directly.
"
            );
        }
        text
    }
}

fn join(request: &Join, directory: &Path, ssh: &[OsString]) -> anyhow::Result<Joined> {
    let key = DeviceKey::load_or_create(directory)?;
    let (key_word, user) = (shell_word(&key.public().to_string()), UserName::current()?);
    let Join { hub, name, noa_hub } = request;
    let command = format!("{noa_hub} enroll --name {name} --key {key_word} --user {user}");
    let (hub, proxy) = ssh_route(ssh_to(ssh, &["-G", "-T"], hub, &command), hub)?;
    enroll(ssh_to(ssh, &[], &request.hub, &command), request, &command)?;
    Ok(Joined {
        hub,
        name: request.name.clone(),
        fingerprint: key.public().fingerprint(),
        proxy,
    })
}

fn ssh_to(ssh: &[OsString], options: &[&str], hub: &RemoteHub, command: &str) -> Command {
    let mut ssh_command = Command::new(&ssh[0]);
    ssh_command.args(&ssh[1..]).args(options);
    if let Some(port) = hub.port() {
        ssh_command.args(["-p", &port.to_string()]);
    }
    let user = hub.user().map(|user| format!("{user}@"));
    ssh_command.arg(user.unwrap_or_default() + hub.host());
    ssh_command.args(["--", command]);
    ssh_command
}

fn ssh_route(mut ssh: Command, hub: &RemoteHub) -> anyhow::Result<(RemoteHub, Option<String>)> {
    let output = ssh
        .stdin(Stdio::null())
        .stderr(Stdio::inherit())
        .output()
        .context("cannot run ssh")?;
    if !output.status.success() {
        bail!("ssh cannot read its configuration for {hub}");
    }
    let output = String::from_utf8_lossy(&output.stdout);
    let value = |key: &str| {
        output
            .lines()
            .filter_map(|line| line.split_once(' '))
            .find_map(|(found, value)| (found == key).then_some(value))
            .with_context(|| format!("ssh -G names no {key} for {hub}"))
    };
    let (user, host, port) = (value("user")?, value("hostname")?, value("port")?);
    let address = if host.contains(':') {
        format!("{user}@[{host}]:{port}")
    } else {
        format!("{user}@{host}:{port}")
    };
    let address = address.strip_suffix(":22").unwrap_or(&address);
    let route = RemoteHub::parse(address).with_context(|| {
        format!("your ssh config makes {address:?} of the hub, and remote-hub cannot hold that")
    })?;
    let proxy = output.lines().find_map(|line| match line.split_once(' ')? {
        ("proxyjump", _) => Some(line.to_owned()),
        ("proxycommand", _) => Some("proxycommand".to_owned()),
        _ => None,
    });
    Ok((route, proxy))
}

fn enroll(mut ssh: Command, request: &Join, command: &str) -> anyhow::Result<()> {
    let Join { hub, name, noa_hub } = request;
    let mut ssh = ssh
        .stdout(Stdio::piped())
        .spawn()
        .context("cannot run ssh")?;
    if let Some(output) = ssh.stdout.take() {
        io::copy(&mut output.take(HUB_OUTPUT_LIMIT), &mut io::sink())?;
    }
    match ssh.wait()?.code() {
        Some(0) => Ok(()),
        Some(1) => bail!(
            "noa-hub on {hub} did not register {name}. Its reason is above.
  - When {name} belongs to another key, choose another --name. When it is an old key
    of this device, run `noa-hub revoke {name}` on the hub, then join again.
  - When this device is registered under an earlier name, run `noa-hub revoke` with
    that name on the hub, then join again. Its key may be there only once.
To register it on the hub itself, run this there:
  {command}"
        ),
        Some(2) => bail!(
            "noa-hub on {hub} does not know this request: install the noa-hub of version {} there",
            env!("CARGO_PKG_VERSION")
        ),
        Some(126 | 127) => bail!(
            "{hub} cannot run {noa_hub}: install noa-hub there, or name its path with --noa-hub PATH"
        ),
        _ => bail!(
            "ssh could not log in to {hub}, or the connection broke before noa-hub answered.
The message of ssh is above. When plain ssh logs in from this directory, join again"
        ),
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Devices {
    name: Option<String>,
    fingerprint: Fingerprint,
    viewers: Vec<Approved>,
    hosts: Vec<Approved>,
    pending: Vec<Pending>,
}

#[derive(Debug, Serialize)]
struct Approved {
    name: DeviceName,
    fingerprint: Fingerprint,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Pending {
    role: Role,
    name: DeviceName,
    fingerprint: Fingerprint,
    previously_approved: Option<Fingerprint>,
    requested_at_unix_ms: u64,
    age_seconds: u64,
}

impl Devices {
    fn read(directory: &Path, name: Option<RemoteName>, now_ms: u64) -> anyhow::Result<Self> {
        let key = DeviceKey::load_or_create(directory)?;
        let listing = TrustStore::new(directory).list()?;
        let approved = |devices: Vec<ApprovedDevice>| {
            devices
                .into_iter()
                .map(|device| Approved {
                    fingerprint: device.key.fingerprint(),
                    name: device.name,
                })
                .collect()
        };
        Ok(Self {
            name: name.map(|name| name.to_string()),
            fingerprint: key.public().fingerprint(),
            viewers: approved(listing.viewers),
            hosts: approved(listing.hosts),
            pending: listing
                .pending
                .into_iter()
                .map(|request| Pending {
                    fingerprint: request.key.fingerprint(),
                    age_seconds: age_seconds(&request, now_ms),
                    role: request.role,
                    name: request.name,
                    previously_approved: request.previously_approved,
                    requested_at_unix_ms: request.requested_at_unix_ms,
                })
                .collect(),
        })
    }

    fn json(&self) -> serde_json::Result<String> {
        Ok(serde_json::to_string(self)? + "\n")
    }

    fn text(&self) -> String {
        let name = self.name.as_deref().unwrap_or("not set (remote-name)");
        let mut text = format!(
            "This device\n  Name:        {name}\n  Fingerprint: {}\n",
            self.fingerprint
        );
        for (title, devices) in [
            ("Approved viewers", &self.viewers),
            ("Approved hosts", &self.hosts),
        ] {
            let devices = devices
                .iter()
                .map(|device| format!("{}  {}", device.name, device.fingerprint));
            text += &section(title, devices);
        }
        let pending = self.pending.iter().map(|request| {
            let Pending {
                role,
                name,
                fingerprint,
                ..
            } = request;
            let age = age(request.age_seconds);
            let changed = match &request.previously_approved {
                Some(old) => format!("\n    changed key, approved before: {old}"),
                None => String::new(),
            };
            format!("{role} {name}  {fingerprint}  {age}{changed}")
        });
        text + &section("Waiting for approval", pending)
    }
}

fn section(title: &str, lines: impl Iterator<Item = String>) -> String {
    let lines: String = lines.map(|line| format!("  {line}\n")).collect();
    let lines = if lines.is_empty() { "  none\n" } else { &lines };
    format!("\n{title}\n{lines}")
}

pub(crate) fn age_seconds(request: &PendingDevice, now_ms: u64) -> u64 {
    now_ms.saturating_sub(request.requested_at_unix_ms) / 1000
}

pub(crate) fn age(seconds: u64) -> String {
    match seconds {
        0..60 => format!("{seconds}s ago"),
        60..3600 => format!("{}m ago", seconds / 60),
        3600..86400 => format!("{}h ago", seconds / 3600),
        _ => format!("{}d ago", seconds / 86400),
    }
}

pub(crate) fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64)
}

fn approved_fingerprint(
    store: &TrustStore,
    role: Role,
    name: &DeviceName,
) -> Result<Fingerprint, TrustError> {
    let Listing { viewers, hosts, .. } = store.list()?;
    let approved = match role {
        Role::Viewer => viewers,
        Role::Host => hosts,
    };
    approved
        .iter()
        .find(|device| device.name == *name)
        .map(|device| device.key.fingerprint())
        .ok_or_else(|| TrustError::NotApproved {
            role,
            name: name.clone(),
        })
}

struct Waiting {
    request: PendingDevice,
    fingerprint: Fingerprint,
}

impl Waiting {
    fn find(store: &TrustStore, role: Role, name: &DeviceName) -> anyhow::Result<Self> {
        let request = store
            .list()?
            .pending
            .into_iter()
            .find(|request| request.role == role && request.name == *name)
            .ok_or_else(|| TrustError::NotPending {
                role,
                name: name.clone(),
            })?;
        Ok(Self {
            fingerprint: request.key.fingerprint(),
            request,
        })
    }

    fn check(&self, given: &Fingerprint) -> anyhow::Result<()> {
        if *given != self.fingerprint {
            let PendingDevice { role, name, .. } = &self.request;
            bail!(
                "the {role} {name} asks with {}, not with {given}: nothing is approved",
                self.fingerprint
            );
        }
        Ok(())
    }

    fn ask(&self, now_ms: u64, input: &mut dyn BufRead, out: &mut dyn Write) -> anyhow::Result<()> {
        let PendingDevice { role, name, .. } = &self.request;
        let age = age(age_seconds(&self.request, now_ms));
        let asked = &self.fingerprint;
        writeln!(
            out,
            "The {role} {name} asked {age} with this key:\n  {asked}"
        )?;
        let mut compared = "it".to_owned();
        if let Some(old) = &self.request.previously_approved {
            writeln!(out, "Its key changed. Approved before:\n  {old}")?;
            compared = format!("the new fingerprint, {asked}, not the old one,");
        }
        writeln!(
            out,
            "Compare {compared} with the fingerprint that `Noa +remote devices` shows on {name}."
        )?;
        write!(out, "Type yes when they are equal: ")?;
        out.flush()?;
        let mut answer = String::new();
        input.read_line(&mut answer)?;
        if answer.trim() != "yes" {
            bail!("the answer is not yes: nothing is approved");
        }
        Ok(())
    }

    fn no_terminal(&self) -> anyhow::Error {
        let PendingDevice { role, name, .. } = &self.request;
        anyhow::anyhow!(
            "there is no terminal to ask on: nothing is approved. Compare the fingerprint that \
             `Noa +remote devices` shows here and on {name}, then give it: \
             Noa +remote approve {role} {name} --fingerprint SHA256:..."
        )
    }

    fn approve(&self, store: &TrustStore) -> Result<(), TrustError> {
        store.approve(self.request.role, &self.request.name, &self.fingerprint)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionFile {
    port: NonZeroU16,
    token: String,
    version: u32,
}

fn session(file: &Path, input: &mut dyn Read, out: &mut dyn Write) -> anyhow::Result<()> {
    let session = read_session_file(file)?;
    writeln!(out, "{}", serde_json::to_string(&session)?)?;
    out.flush()?;
    io::copy(input, &mut io::sink())?;
    Ok(())
}

fn become_bridge(
    control: Result<PathBuf, String>,
    directory: &Path,
    out: &mut dyn Write,
) -> anyhow::Result<()> {
    let problem = match control {
        Ok(control) => {
            let error = helper_program::bridge_command(&control, directory).exec();
            format!("cannot run {}: {error}", control.display())
        }
        Err(problem) => problem,
    };
    out.write_all(&helper_program::bridge_refusal(&problem))?;
    out.flush()?;
    Ok(())
}

fn read_session_file(path: &Path) -> anyhow::Result<SessionFile> {
    let shown = path.display();
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .with_context(|| format!("cannot open {shown}"))?;
    let found = file
        .metadata()
        .with_context(|| format!("cannot inspect {shown}"))?;
    // SAFETY: geteuid takes no arguments and always succeeds.
    let user = unsafe { libc::geteuid() };
    if !found.is_file() || found.uid() != user || found.mode() & 0o7777 != 0o600 {
        bail!("{shown} must be a regular file of this user with mode 0600");
    }
    let mut text = String::new();
    file.read_to_string(&mut text)
        .with_context(|| format!("cannot read {shown}"))?;
    let line = text.strip_suffix('\n').unwrap_or(&text);
    let is_one_object = line.trim_start().starts_with('{') && !line.contains('\n');
    serde_json::from_str(line)
        .ok()
        .filter(|session: &SessionFile| is_one_object && !session.token.is_empty())
        .with_context(|| format!("{shown} is not the session file of a remote connection"))
}

#[cfg(test)]
mod tests {
    use std::env;
    use std::fs::{self, Permissions};
    use std::io::BufReader;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::os::unix::net::UnixStream;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    use noa_remote::{device::PublicKey, trust::Access};

    use super::*;

    const DEADLINE: Duration = Duration::from_secs(120);
    const KEY: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8g";
    /// Printed by `ssh-keygen -lf` for `KEY`.
    const FINGERPRINT: &str = "SHA256:mKqU+0K8OhKmA8bBQi9Rz0Q5l7/g160hIP+rJYSTNj4";
    const OTHER_KEY: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIIzn5xo5TsdRcSIzwXFsC4M8HMM8jcvBOkp06kaTHpZO";
    /// Printed by `ssh-keygen -lf` for `OTHER_KEY`.
    const OTHER_FINGERPRINT: &str = "SHA256:AT3U6F37IodF3pJaQqaoawaFWtfaRL5NkVzR+Yif0sM";
    const SESSION: &str = r#"{"port":61771,"token":"t0ken","version":1}"#;

    const TEMPORARY_HOME: &str = "nrc-";

    struct Fixture {
        root: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let name = format!("{TEMPORARY_HOME}{:016x}", rand::random::<u64>());
            let path = env::temp_dir().join(name);
            fs::create_dir(&path).unwrap();
            fs::set_permissions(&path, Permissions::from_mode(0o700)).unwrap();
            Self { root: path }
        }

        fn directory(&self) -> PathBuf {
            self.root.join("remote")
        }

        fn store(&self) -> TrustStore {
            TrustStore::new(self.directory())
        }

        fn asks(&self, role: Role, name: &str, key: &str) {
            let access = self
                .store()
                .request(role, &name.parse().unwrap(), &key.parse().unwrap())
                .unwrap();
            assert_ne!(access, Access::Approved);
        }

        fn run(&self, line: &str, answer: Option<&str>) -> (Result<(), String>, String) {
            self.run_asked(line, answer, Some("hello"))
        }

        fn run_asked(
            &self,
            line: &str,
            answer: Option<&str>,
            asked: Option<&str>,
        ) -> (Result<(), String>, String) {
            let mut out = Vec::new();
            let terminal = Terminal {
                is_interactive: answer.is_some(),
                input: &mut answer.unwrap_or("yes\n").as_bytes(),
                out: &mut out,
            };
            let asked = asked.map(str::to_owned);
            let result = execute(
                parsed(line).unwrap(),
                Some(self.directory()),
                asked,
                terminal,
            );
            (
                result.map_err(|error| format!("{error:#}")),
                String::from_utf8(out).unwrap(),
            )
        }

        fn succeeds(&self, line: &str) -> String {
            let (result, out) = self.run(line, None);
            result.unwrap();
            out
        }

        fn fails(&self, line: &str) -> String {
            let (result, out) = self.run(line, None);
            assert_eq!(out, "");
            result.unwrap_err()
        }

        fn approved_viewers(&self) -> Vec<String> {
            let viewers = self.store().list().unwrap().viewers;
            viewers
                .iter()
                .map(|device| format!("{} {}", device.name, device.key.fingerprint()))
                .collect()
        }

        fn ssh(&self, resolved: &str, enroll: &str) -> Vec<OsString> {
            let script = self.root.join("ssh");
            let log = self.root.join("log");
            let text = format!(
                "#!/bin/sh
                printf '<%s>' \"$@\" >>'{}'; echo >>'{0}'
                case \" $* \" in
                *' -G '*) printf '{resolved}';;
                *) printf '\\033]0;hub\\007'; {enroll};;
                esac",
                log.display()
            );
            fs::write(&script, text).unwrap();
            vec!["/bin/sh".into(), script.into()]
        }

        fn joins(&self, line: &str, ssh: &[OsString]) -> Result<Joined, String> {
            let Ok(Request::Join(request)) = parsed(line) else {
                panic!("{line} is no join");
            };
            join(&request, &self.directory(), ssh).map_err(|error| format!("{error:#}"))
        }

        fn ssh_log(&self) -> Vec<String> {
            let log = fs::read_to_string(self.root.join("log")).unwrap();
            log.lines().map(str::to_owned).collect()
        }

        fn session_file(&self, text: &str) -> PathBuf {
            let file = self.root.join("session");
            fs::write(&file, text).unwrap();
            fs::set_permissions(&file, Permissions::from_mode(0o600)).unwrap();
            file
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn parsed(line: &str) -> Result<Request, String> {
        let args: Vec<String> = line.split_whitespace().map(str::to_owned).collect();
        parse(&args)
    }

    #[test]
    fn each_command_parses() {
        let name = || "office".parse().unwrap();
        assert_eq!(
            parsed("join noa@hub:2222 --name office"),
            Ok(Request::Join(Join {
                hub: RemoteHub::parse("noa@hub:2222").unwrap(),
                name: name(),
                noa_hub: ShellProgram("noa-hub".into()),
            }))
        );
        assert_eq!(parsed("devices"), Ok(Request::Devices { json: false }));
        assert_eq!(
            parsed("devices --json"),
            Ok(Request::Devices { json: true })
        );
        assert_eq!(
            parsed(&format!(
                "approve --fingerprint {FINGERPRINT} viewer office"
            )),
            Ok(Request::Approve {
                role: Role::Viewer,
                name: name(),
                fingerprint: Some(FINGERPRINT.parse().unwrap()),
            })
        );
        assert_eq!(
            parsed("revoke host office"),
            Ok(Request::Revoke {
                role: Role::Host,
                name: name()
            })
        );
        assert_eq!(
            parsed("dismiss viewer office"),
            Ok(Request::Dismiss {
                role: Role::Viewer,
                name: name()
            })
        );
        assert_eq!(parsed("session /a/b"), Ok(Request::Session("/a/b".into())));
        assert_eq!(parsed("join --help"), Ok(Request::Help));
    }

    #[test]
    fn a_wrong_argument_is_named() {
        for (line, message) in [
            ("", "a command is required"),
            ("enroll", "unknown command: enroll"),
            ("join hub", "join needs --name NAME"),
            ("join --name a", "join needs one [USER@]HOST[:PORT]"),
            ("join hub other --name a", "join needs one [USER@]HOST"),
            ("join hub --name", "--name needs a value"),
            ("join hub --name a --name b", "--name is given twice"),
            ("join hub --name Home", "\"Home\": a device name is 1 to 32"),
            ("join hub:0 --name a", "the hub is [USER@]HOST[:PORT]"),
            ("join -oProxyCommand=id --name a", "unknown option: -oProxy"),
            ("join hub --name a --noa-hub it's", "--noa-hub needs a path"),
            ("devices --yaml", "devices takes only --json"),
            ("approve viewer", "approve needs viewer or host"),
            ("approve guest office", "approve needs viewer or host"),
            ("approve viewer a --fingerprint x", "a fingerprint is"),
            ("approve viewer a --yes", "unknown option: --yes"),
            ("revoke viewer ../a", "\"../a\": a device name is"),
            ("revoke office", "revoke needs viewer or host"),
            ("dismiss host a b", "dismiss needs viewer or host"),
            ("session", "session needs one FILE"),
        ] {
            let error = parsed(line).unwrap_err();
            assert!(error.starts_with(message), "{line:?}: {error}");
        }
    }

    #[test]
    fn the_path_of_noa_hub_is_one_word_for_the_shell_of_the_hub() {
        for (path, word) in [
            ("/opt/noa/bin/noa-hub", "/opt/noa/bin/noa-hub"),
            ("~/bin/noa-hub", "~/bin/noa-hub"),
            ("~/my tools/noa-hub", "~/'my tools/noa-hub'"),
            ("/a;id $(id)", "'/a;id $(id)'"),
            ("~root/x", "'~root/x'"),
        ] {
            assert_eq!(ShellProgram::new(path).unwrap().to_string(), word);
        }
        for bad in ["", "~/", "a'b", "a\"b", "a\\b", "a\nb"] {
            assert!(ShellProgram::new(bad).is_err(), "{bad:?}");
        }
    }

    const HUB: &str = "NOA_TEST_JOIN_HUB";

    fn is_executable(path: &Path) -> bool {
        fs::metadata(path)
            .is_ok_and(|found| found.is_file() && found.permissions().mode() & 0o100 != 0)
    }

    fn hub_for_the_child_of_a_test(var: impl Fn(&str) -> Option<OsString>) -> Option<String> {
        let hub = var(HUB)?.into_string().ok()?;
        let home = var("HOME")?;
        let root = Path::new(&home);
        let is_temporary = root.starts_with(env::temp_dir())
            && root.file_name()?.to_str()?.starts_with(TEMPORARY_HOME);
        let is_only_home = ["XDG_DATA_HOME", "XDG_CONFIG_HOME"]
            .iter()
            .all(|name| var(name).as_ref() == Some(&home));
        let path: Vec<PathBuf> = env::split_paths(&var("PATH")?).collect();
        let finds_only_the_stand_in = matches!(&path[..], [only]
            if only.starts_with(root) && is_executable(&only.join("ssh")));
        (is_temporary && is_only_home && finds_only_the_stand_in).then_some(hub)
    }

    #[test]
    fn a_hub_set_from_outside_does_not_make_a_test_the_child() {
        let fixture = Fixture::new();
        let root = &fixture.root;
        let (bin, outside) = (root.join("bin"), root.join("outside"));
        for directory in [&bin, &outside] {
            fs::create_dir(directory).unwrap();
        }
        let ssh = bin.join("ssh");
        fs::write(&ssh, "").unwrap();
        fs::set_permissions(&ssh, Permissions::from_mode(0o755)).unwrap();
        let path = |directories: &[&Path]| env::join_paths(directories).unwrap();
        let complete = [
            (HUB, OsString::from("me@myhub:22")),
            ("HOME", root.into()),
            ("XDG_DATA_HOME", root.into()),
            ("XDG_CONFIG_HOME", root.into()),
            ("PATH", path(&[&bin])),
        ];
        let hub_with = |changed: &str, value: Option<OsString>| {
            hub_for_the_child_of_a_test(|name| {
                if name == changed {
                    return value.clone();
                }
                let (_, value) = complete.iter().find(|(known, _)| *known == name)?;
                Some(value.clone())
            })
        };
        assert_eq!(hub_with("", None).as_deref(), Some("me@myhub:22"));
        for (name, _) in &complete {
            assert_eq!(hub_with(name, None), None, "{name}");
        }
        for name in ["HOME", "XDG_DATA_HOME", "XDG_CONFIG_HOME"] {
            assert_eq!(hub_with(name, Some(outside.clone().into())), None, "{name}");
        }
        let system = Path::new("/usr/bin");
        for directories in [
            &[&*outside][..],
            &[system],
            &[&bin, system],
            &[system, &bin],
        ] {
            let changed = hub_with("PATH", Some(path(directories)));
            assert_eq!(changed, None, "{directories:?}");
        }
        fs::set_permissions(&ssh, Permissions::from_mode(0o644)).unwrap();
        assert_eq!(hub_with("", None), None);
    }

    #[test]
    fn join_runs_the_ssh_on_path_once_as_the_person_would() {
        if let Some(hub) = hub_for_the_child_of_a_test(|name| env::var_os(name)) {
            let line = format!("join|{hub}|--name|home|--noa-hub|~/my $(id)/noa-hub");
            let args: Vec<String> = line.split('|').map(str::to_owned).collect();
            return assert_eq!(run(&args), EXIT_OK);
        }
        let fixture = Fixture::new();
        let root = &fixture.root;
        fixture.ssh(
            "user noa\\nhostname hub.example\\nport 2222\\n",
            "/bin/cat keys/login >&2; shift 4; exec /bin/sh -c \"$*\"",
        );
        let hub = format!("#!/bin/sh\nprintf '<%s>' \"$@\" ${HUB} \"$(/bin/cat)\" >&2");
        fs::write(root.join("noa-hub"), hub).unwrap();
        let bin = root.join("my $(id)");
        fs::create_dir(&bin).unwrap();
        // execve(2), ETXTBSY: this process may not write a program that it runs.
        let mut install = Command::new("install");
        install.args(["-m", "755", "ssh", "noa-hub", "my $(id)"]);
        assert!(install.current_dir(root).status().unwrap().success());
        let project = root.join("project");
        fs::create_dir_all(project.join("keys")).unwrap();
        fs::write(project.join("keys/login"), "typed").unwrap();
        let output = Command::new(env::current_exe().unwrap())
            .args(["--exact", "--nocapture"])
            .arg("remote_cli::tests::join_runs_the_ssh_on_path_once_as_the_person_would")
            .current_dir(&project)
            .env("PATH", &bin)
            .envs(["HOME", "XDG_DATA_HOME", "XDG_CONFIG_HOME"].map(|name| (name, root)))
            .env(HUB, "me@myhub:22")
            .stdin(fs::File::open(project.join("keys/login")).unwrap())
            .output()
            .unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(output.status.success(), "{stdout}{stderr}");
        let log = fixture.ssh_log();
        let key = log[1].split('\'').nth(3).unwrap();
        let user = UserName::current().unwrap();
        assert_eq!(log.len(), 2);
        assert_eq!(log[0], format!("<-G><-T>{}", log[1]));
        let line = format!("enroll --name home --key '{key}' --user {user}>");
        let line = format!("<-p><22><me@myhub><--><~/'my $(id)/noa-hub' {line}");
        assert_eq!(log[1], line);
        let words = format!("<--name><home><--key><{key}><--user><{user}><me@myhub:22><typed>");
        assert!(
            stderr.contains(&format!("typed<enroll>{words}")),
            "{stderr}"
        );
        let fingerprint = key.parse::<PublicKey>().unwrap().fingerprint();
        assert!(stdout.contains(&fingerprint.to_string()), "{stdout}");
        assert!(stdout.contains("= noa@hub.example:2222\n"), "{stdout}");
        assert!(!stdout.contains('\x1b'), "{stdout:?}");
    }

    #[test]
    fn join_names_a_proxy_that_its_own_connection_does_not_use() {
        let fixture = Fixture::new();
        let joined = |route: &str| {
            let resolved = format!("user noa\\nhostname hub.example\\nport 2222\\n{route}");
            let ssh = fixture.ssh(&resolved, "exit 0");
            let joined = fixture.joins("join myhub --name home", &ssh).unwrap();
            joined.text(Path::new("/me/config"))
        };
        let key = DeviceKey::load_or_create(&fixture.directory()).unwrap();
        let direct = format!(
            "This device is registered on the hub.
  Name:        home
  Fingerprint: {}

Add these lines to /me/config:
  remote-hub = noa@hub.example:2222
  remote-name = home
",
            key.public().fingerprint()
        );
        assert_eq!(joined(""), direct);
        for (route, proxy) in [
            ("proxyjump bastion\\n", "proxyjump bastion"),
            ("proxycommand dial --token SECRET\\n", "proxycommand"),
        ] {
            let text = format!(
                "{direct}
Your ssh config reaches the hub with `{proxy}`. Noa's own connection does
not use it: noa@hub.example:2222 has to be reachable directly.
"
            );
            assert_eq!(joined(route), text);
        }
    }

    #[test]
    fn join_prints_a_hub_address_that_the_config_accepts() {
        for (resolved, address) in [
            ("user me\\nhostname hub\\nport 22\\n", "me@hub"),
            (
                "port 443\\nuser me\\nhostname 2001:db8::1\\n",
                "me@[2001:db8::1]:443",
            ),
        ] {
            let fixture = Fixture::new();
            let ssh = fixture.ssh(resolved, "exit 0");
            let joined = fixture.joins("join hub --name home", &ssh).unwrap();
            assert_eq!(joined.hub.to_string(), address);
        }
        let fixture = Fixture::new();
        let ssh = fixture.ssh("user a b\\nhostname hub\\nport 22\\n", "exit 0");
        let error = fixture.joins("join hub --name home", &ssh).unwrap_err();
        assert!(error.contains("remote-hub cannot hold that"), "{error}");
        assert_eq!(fixture.ssh_log().len(), 1);
    }

    #[test]
    fn a_failed_join_says_what_to_do_and_repeats_nothing_of_the_hub() {
        for (enroll, texts) in [
            ("exit 255", &["ssh could not log in to noa@hub"][..]),
            ("exit 255", &["broke before noa-hub answered"]),
            (
                "exit 1",
                &[
                    "did not register home",
                    "choose another --name",
                    "`noa-hub revoke home`",
                    "noa-hub enroll --name home --key 'ssh-ed25519 ",
                ],
            ),
            ("exit 2", &["install the noa-hub of version"]),
            ("exit 127", &["cannot run noa-hub", "--noa-hub PATH"]),
            ("exec cat /dev/zero", &["broke before noa-hub answered"]),
        ] {
            let fixture = Fixture::new();
            let ssh = fixture.ssh("user noa\\nhostname hub\\nport 22\\n", enroll);
            let error = fixture.joins("join noa@hub --name home", &ssh).unwrap_err();
            for text in texts {
                assert!(error.contains(text), "{enroll}: {error}");
            }
            assert!(!error.contains('\x1b'), "{error:?}");
        }
    }

    #[test]
    fn devices_shows_this_device_and_every_list() {
        let fixture = Fixture::new();
        let directory = fixture.directory();
        let own = DeviceKey::load_or_create(&directory).unwrap();
        let own = own.public().fingerprint();
        let empty = Devices::read(&directory, None, 0).unwrap();
        assert_eq!(
            empty.text(),
            format!(
                "This device
  Name:        not set (remote-name)
  Fingerprint: {own}

Approved viewers
  none

Approved hosts
  none

Waiting for approval
  none
"
            )
        );

        for (role, name) in [(Role::Viewer, "office"), (Role::Host, "home")] {
            fixture.asks(role, name, KEY);
            let name = name.parse().unwrap();
            let print = FINGERPRINT.parse().unwrap();
            fixture.store().approve(role, &name, &print).unwrap();
        }
        fixture.asks(Role::Viewer, "office", OTHER_KEY);
        fixture.asks(Role::Host, "studio", KEY);
        let asked: Vec<u64> = fixture
            .store()
            .list()
            .unwrap()
            .pending
            .iter()
            .map(|request| request.requested_at_unix_ms)
            .collect();
        let now = asked[1] + 180_000;
        let first_age = (now - asked[0]) / 1000;
        let devices = Devices::read(&directory, RemoteName::parse("mini"), now).unwrap();
        assert_eq!(
            devices.text(),
            format!(
                "This device
  Name:        mini
  Fingerprint: {own}

Approved viewers
  office  {FINGERPRINT}

Approved hosts
  home  {FINGERPRINT}

Waiting for approval
  viewer office  {OTHER_FINGERPRINT}  {}
    changed key, approved before: {FINGERPRINT}
  host studio  {FINGERPRINT}  3m ago
",
                age(first_age)
            )
        );
        let json = devices.json().unwrap();
        assert_eq!(json.lines().count(), 1);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&json).unwrap(),
            serde_json::json!({
                "name": "mini",
                "fingerprint": own,
                "viewers": [{"name": "office", "fingerprint": FINGERPRINT}],
                "hosts": [{"name": "home", "fingerprint": FINGERPRINT}],
                "pending": [
                    {
                        "role": "viewer",
                        "name": "office",
                        "fingerprint": OTHER_FINGERPRINT,
                        "previouslyApproved": FINGERPRINT,
                        "requestedAtUnixMs": asked[0],
                        "ageSeconds": first_age,
                    },
                    {
                        "role": "host",
                        "name": "studio",
                        "fingerprint": FINGERPRINT,
                        "previouslyApproved": null,
                        "requestedAtUnixMs": asked[1],
                        "ageSeconds": 180,
                    },
                ],
            })
        );
    }

    #[test]
    fn an_age_has_one_unit() {
        for (seconds, text) in [
            (0, "0s ago"),
            (59, "59s ago"),
            (60, "1m ago"),
            (3599, "59m ago"),
            (3600, "1h ago"),
            (86_399, "23h ago"),
            (86_400, "1d ago"),
        ] {
            assert_eq!(age(seconds), text);
        }
    }

    #[test]
    fn only_the_fingerprint_that_waits_approves_without_a_question() {
        let fixture = Fixture::new();
        fixture.asks(Role::Viewer, "office", KEY);
        let wrong = format!("approve viewer office --fingerprint {OTHER_FINGERPRINT}");
        assert_eq!(
            fixture.fails(&wrong),
            format!(
                "the viewer office asks with {FINGERPRINT}, not with {OTHER_FINGERPRINT}: nothing is approved"
            )
        );
        assert_eq!(fixture.approved_viewers(), [""; 0]);
        let right = format!("approve viewer office --fingerprint {FINGERPRINT}");
        assert_eq!(fixture.succeeds(&right), "Approved the viewer office.\n");
        assert_eq!(
            fixture.approved_viewers(),
            [format!("office {FINGERPRINT}")]
        );
        assert_eq!(
            fixture.fails(&right),
            "no viewer named office is waiting for approval"
        );
    }

    #[test]
    fn approve_asks_and_takes_only_yes() {
        let fixture = Fixture::new();
        fixture.asks(Role::Viewer, "office", KEY);
        for answer in ["", "\n", "y\n", "no\n", "YES\n"] {
            let (result, _) = fixture.run("approve viewer office", Some(answer));
            assert_eq!(
                result,
                Err("the answer is not yes: nothing is approved".to_owned())
            );
            assert_eq!(fixture.approved_viewers(), [""; 0]);
        }
        let (result, out) = fixture.run("approve viewer office", Some("yes\n"));
        result.unwrap();
        assert!(out.contains(&format!("\n  {FINGERPRINT}\n")), "{out}");
        assert!(!out.contains("changed"), "{out}");
        assert!(out.ends_with("Approved the viewer office.\n"), "{out}");
        assert_eq!(
            fixture.approved_viewers(),
            [format!("office {FINGERPRINT}")]
        );

        fixture.asks(Role::Viewer, "office", OTHER_KEY);
        let (_, out) = fixture.run("approve viewer office", Some("no\n"));
        let changed = format!("Its key changed. Approved before:\n  {FINGERPRINT}\n");
        assert!(out.contains(&changed), "{out}");
        let new = format!("Compare the new fingerprint, {OTHER_FINGERPRINT}, not the old one,");
        assert!(out.contains(&new), "{out}");
    }

    #[test]
    fn approve_without_a_terminal_needs_the_fingerprint() {
        let fixture = Fixture::new();
        fixture.asks(Role::Viewer, "office", KEY);
        let error = fixture.fails("approve viewer office");
        assert!(error.contains("no terminal"), "{error}");
        assert!(error.contains("--fingerprint SHA256:"), "{error}");
        assert_eq!(fixture.approved_viewers(), [""; 0]);
    }

    #[test]
    fn a_key_that_changes_during_the_question_is_not_approved() {
        let fixture = Fixture::new();
        fixture.asks(Role::Viewer, "office", KEY);
        let store = fixture.store();
        let waiting = Waiting::find(&store, Role::Viewer, &"office".parse().unwrap()).unwrap();
        fixture.asks(Role::Viewer, "office", OTHER_KEY);
        assert!(matches!(
            waiting.approve(&store),
            Err(TrustError::OtherFingerprint { .. })
        ));
        assert_eq!(fixture.approved_viewers(), [""; 0]);
    }

    #[test]
    fn a_key_that_is_approved_after_revoke_read_the_old_one_stays() {
        let fixture = Fixture::new();
        let office = "office".parse().unwrap();
        let approve = |key: &str, fingerprint: &str| {
            fixture.asks(Role::Viewer, "office", key);
            fixture.succeeds(&format!(
                "approve viewer office --fingerprint {fingerprint}"
            ));
        };
        approve(KEY, FINGERPRINT);
        let store = fixture.store();
        let read = approved_fingerprint(&store, Role::Viewer, &office).unwrap();
        assert_eq!(read.to_string(), FINGERPRINT);
        approve(OTHER_KEY, OTHER_FINGERPRINT);
        assert!(matches!(
            store.revoke(Role::Viewer, &office, &read),
            Err(TrustError::ApprovedWithOtherKey { .. })
        ));
        assert_eq!(
            fixture.approved_viewers(),
            [format!("office {OTHER_FINGERPRINT}")]
        );
    }

    #[test]
    fn revoke_and_dismiss_say_what_they_did() {
        let fixture = Fixture::new();
        fixture.asks(Role::Viewer, "office", KEY);
        fixture.succeeds(&format!(
            "approve viewer office --fingerprint {FINGERPRINT}"
        ));
        assert_eq!(
            fixture.fails("revoke host office"),
            "no host named office is approved"
        );
        assert_eq!(
            fixture.succeeds("revoke viewer office"),
            "Revoked the viewer office.\n"
        );
        assert_eq!(fixture.approved_viewers(), [""; 0]);
        fixture.asks(Role::Host, "home", KEY);
        assert_eq!(
            fixture.succeeds("dismiss host home"),
            "Dismissed the request of the host home.\n"
        );
        assert_eq!(
            fixture.fails("dismiss host home"),
            "no host named home is waiting for approval"
        );
    }

    #[test]
    fn a_session_prints_its_line_and_ends_with_its_input() {
        let fixture = Fixture::new();
        let file = fixture.session_file(&format!("{SESSION}\n"));
        let (mut stdin, mut input) = UnixStream::pair().unwrap();
        let (stdout, mut out) = UnixStream::pair().unwrap();
        stdout.set_read_timeout(Some(DEADLINE)).unwrap();
        let (ended, end) = mpsc::channel();
        thread::spawn(move || {
            let result = session(&file, &mut input, &mut out);
            ended.send(result.map_err(|error| error.to_string()))
        });
        let mut stdout = BufReader::new(stdout);
        let mut printed = String::new();
        stdout.read_line(&mut printed).unwrap();
        assert_eq!(printed, format!("{SESSION}\n"));
        stdin.write_all(b"ignored\n").unwrap();
        assert!(matches!(end.try_recv(), Err(mpsc::TryRecvError::Empty)));
        drop(stdin);
        assert_eq!(end.recv_timeout(DEADLINE).unwrap(), Ok(()));
        printed.clear();
        stdout.read_to_string(&mut printed).unwrap();
        assert_eq!(printed, "");
    }

    #[test]
    fn a_session_file_that_others_could_reach_is_refused() {
        let fixture = Fixture::new();
        let file = fixture.session_file(SESSION);
        let refused = |path: &Path| fixture.fails(&format!("session {}", path.display()));
        for mode in [0o640, 0o604, 0o644, 0o400, 0o700] {
            fs::set_permissions(&file, Permissions::from_mode(mode)).unwrap();
            let error = refused(&file);
            assert!(error.contains("with mode 0600"), "{mode:o}: {error}");
        }
        fs::set_permissions(&file, Permissions::from_mode(0o600)).unwrap();
        let link = fixture.root.join("link");
        symlink(&file, &link).unwrap();
        assert!(refused(&link).starts_with("cannot open"));
        assert!(refused(&fixture.root).contains("must be a regular file"));
        assert!(refused(&fixture.root.join("none")).starts_with("cannot open"));
    }

    #[test]
    fn a_session_file_of_another_shape_is_refused_without_its_token() {
        let fixture = Fixture::new();
        for text in [
            "",
            "t0ken",
            "[]",
            r#"[61771,"t0ken",1]"#,
            r#" [61771,"t0ken",1]"#,
            r#"{"port":61771,"token":"t0ken"}"#,
            r#"{"port":0,"token":"t0ken","version":1}"#,
            r#"{"port":65536,"token":"t0ken","version":1}"#,
            r#"{"port":"t0ken","token":"t0ken","version":1}"#,
            r#"{"port":61771,"token":"","version":1}"#,
            r#"{"port":61771,"token":"t0ken","version":1,"more":1}"#,
            "{\"port\":61771,\n\"token\":\"t0ken\",\"version\":1}",
            &format!("{SESSION}\n{SESSION}\n"),
            &format!("{SESSION}\n\n"),
        ] {
            let file = fixture.session_file(text);
            let error = fixture.fails(&format!("session {}", file.display()));
            assert!(error.contains("is not the session file"), "{error}");
            assert!(!error.contains("t0ken"), "{error}");
        }
    }

    #[test]
    fn a_session_does_only_what_it_knows_and_refuses_the_rest_in_one_line() {
        let fixture = Fixture::new();
        let line = format!("session {}", fixture.session_file(SESSION).display());
        let (result, out) = fixture.run_asked(&line, None, Some("hello"));
        assert_eq!((result, out), (Ok(()), format!("{SESSION}\n")));
        let mark = fixture.root.join("mark");
        let touch = format!("touch {}", mark.display());
        for asked in [
            None,
            Some(""),
            Some("id"),
            Some("hello;id"),
            Some("hello\nid"),
            Some("web-preview"),
            Some("web-preview /tmp"),
            Some("web-preview 'L3RtcA'"),
            Some("web-preview \"L3RtcA\""),
            Some("web-preview cmVsYXRpdmU"),
            Some(&format!("web-preview L3RtcA; {touch}")),
            Some(&format!("web-preview L3RtcA\n{touch}")),
            Some(&format!("web-preview $({touch})")),
            Some(&format!("web-preview `{touch}`")),
        ] {
            let (result, out) = fixture.run_asked(&line, None, asked);
            assert_eq!(out, "", "{asked:?}");
            let refusal = result.unwrap_err();
            assert_eq!(refusal, "this Noa has no such session", "{asked:?}");
        }
        assert!(!mark.exists());
    }

    #[test]
    fn a_host_without_the_web_preview_says_so_where_the_bridge_would_speak() {
        if let Some((control, directory)) = bridge_for_the_child_of_a_test() {
            let mut out = fs::File::create(control.with_file_name("told")).unwrap();
            return become_bridge(Ok(control), &directory, &mut out).unwrap();
        }
        let fixture = Fixture::new();
        fs::write(fixture.root.join("web-preview-control"), "").unwrap();
        let mut not_found = Vec::new();
        let problem = Err("it is not \"here\"".to_owned());
        become_bridge(problem, Path::new("/"), &mut not_found).unwrap();
        let this_test = "a_host_without_the_web_preview_says_so_where_the_bridge_would_speak";
        let child = Command::new(env::current_exe().unwrap())
            .args(["--exact", &format!("remote_cli::tests::{this_test}")])
            .env("HOME", &fixture.root)
            .env(BRIDGE, "/")
            .output()
            .unwrap();
        assert!(child.status.success());
        let not_runnable = fs::read(fixture.root.join("told")).unwrap();
        for (out, expected) in [
            (not_found, "it is not \"here\""),
            (not_runnable, "cannot run "),
        ] {
            let line = String::from_utf8(out).unwrap();
            assert_eq!(line.matches('\n').count(), 1, "{line}");
            let told: serde_json::Value = serde_json::from_str(&line).unwrap();
            assert_eq!(told["version"], 1);
            let error = told["error"].as_str().unwrap();
            assert!(error.starts_with(expected), "{error}");
        }
    }

    const BRIDGE: &str = "NOA_TEST_BRIDGE_DIRECTORY";

    fn bridge_for_the_child_of_a_test() -> Option<(PathBuf, PathBuf)> {
        let directory = PathBuf::from(env::var_os(BRIDGE)?);
        let root = PathBuf::from(env::var_os("HOME")?);
        let is_temporary = root.starts_with(env::temp_dir())
            && root.file_name()?.to_str()?.starts_with(TEMPORARY_HOME);
        is_temporary.then(|| (root.join("web-preview-control"), directory))
    }

    #[test]
    fn a_session_becomes_the_bridge_of_its_directory() {
        if let Some((control, directory)) = bridge_for_the_child_of_a_test() {
            become_bridge(Ok(control), &directory, &mut io::stdout()).unwrap();
            panic!("the bridge was not run");
        }
        let fixture = Fixture::new();
        let source = fixture.root.join("source");
        fs::write(
            &source,
            "#!/bin/sh\nprintf '\\n%s|' $$ \"$#\" \"$@\" end; exec cat",
        )
        .unwrap();
        // execve(2), ETXTBSY: this process may not write a program that it runs.
        let mut install = Command::new("install");
        install.args(["-m", "755", "source", "web-preview-control"]);
        assert!(
            install
                .current_dir(&fixture.root)
                .status()
                .unwrap()
                .success()
        );
        for directory in ["/repo with spaces/日本語", "/it's; $(id) \"`id`\" \\"] {
            let mut child = Command::new(env::current_exe().unwrap())
                .args(["--exact", "--nocapture"])
                .arg("remote_cli::tests::a_session_becomes_the_bridge_of_its_directory")
                .env("HOME", &fixture.root)
                .env(BRIDGE, directory)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let pid = child.id();
            let sent: Vec<u8> = (0..=255).cycle().take(256 * 1024).collect();
            let mut stdin = child.stdin.take().unwrap();
            let sending = thread::spawn({
                let sent = sent.clone();
                move || stdin.write_all(&sent).unwrap()
            });
            let output = child.wait_with_output().unwrap();
            sending.join().unwrap();
            assert!(output.status.success());
            let mut expected =
                format!("\n{pid}|\n2|\nbridge|\n--dir={directory}|\nend|").into_bytes();
            expected.extend(&sent);
            assert!(output.stdout.ends_with(&expected), "{directory}");
        }
    }
}
