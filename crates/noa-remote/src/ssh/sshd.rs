use std::io::{self, Write};
use std::net::{Ipv4Addr, Shutdown, TcpListener, TcpStream};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, OnceLock};
use std::thread::{self, JoinHandle};

use super::files::PrivateDir;
use super::quote::{authorized_keys_path, config_word, plain, shell_word};
use super::{DeviceKey, Doing, Process, SSHD, SshError, UserName, output};
use crate::device::PublicKey;
use crate::wait::EndedByShutdown;

const KEYS_FILE: &str = "authorized_keys";
const CONFIG_FILE: &str = "sshd_config";
const MAX_SESSIONS: u32 = 64;

#[derive(Clone, Debug)]
pub struct ForceCommandEndingWithStdin {
    line: String,
    home: Option<String>,
}

impl ForceCommandEndingWithStdin {
    pub fn new(program: &Path, arguments: &[&str]) -> Result<Self, SshError> {
        if arguments
            .iter()
            .any(|argument| argument.contains(char::is_control))
        {
            return Err(SshError::InvalidForceCommand);
        }
        let words: Vec<String> = std::iter::once(plain(program)?)
            .chain(arguments.iter().copied())
            .map(shell_word)
            .collect();
        Ok(Self {
            line: words.join(" "),
            home: None,
        })
    }

    /// sshd_config(5), SetEnv: it overrides the default environment, which the login
    /// shell that runs the command gets too.
    pub fn in_home(mut self, home: &Path) -> Result<Self, SshError> {
        self.home = Some(plain(home)?.to_owned());
        Ok(self)
    }
}

#[derive(Clone, Debug)]
pub struct InnerSshd {
    config: PathBuf,
}

impl InnerSshd {
    pub(crate) fn check_program() -> Result<(), SshError> {
        if !Path::new(SSHD).exists() {
            return Err(SshError::NoSshd);
        }
        Ok(())
    }

    pub fn install(
        directory: &PrivateDir,
        key: &DeviceKey,
        approved: &[PublicKey],
        port: u16,
        command: &ForceCommandEndingWithStdin,
    ) -> Result<Self, SshError> {
        Self::check_program()?;
        let user = UserName::current()?;
        let path = |name| directory.path().join(name);
        let text = config(key.file(), &path(KEYS_FILE), &user, port, command)?;
        output(Command::new(SSHD).args(["-t", "-f", "/dev/stdin"]), &text)?;
        let keys: String = approved.iter().map(|key| format!("{key}\n")).collect();
        directory.write_new(&[(KEYS_FILE, &keys), (CONFIG_FILE, &text)])?;
        Ok(Self {
            config: path(CONFIG_FILE),
        })
    }

    pub fn serve(&self, stream: UnixStream) -> Result<SshdSession, SshError> {
        self.serve_with_log(stream, Stdio::null())
    }

    pub(crate) fn serve_with_log(
        &self,
        stream: UnixStream,
        log: impl Into<Stdio>,
    ) -> Result<SshdSession, SshError> {
        let doing = "cannot make a loopback socket pair";
        let (ours, theirs) = loopback_pair().doing(doing)?;
        let stdin = OwnedFd::from(theirs.try_clone().doing(doing)?);
        let process = Process::spawn(
            Command::new(SSHD)
                .args(["-i", "-e", "-f"])
                .arg(&self.config)
                .stdin(stdin)
                .stdout(OwnedFd::from(theirs))
                .stderr(log),
        )?;
        Ok(SshdSession {
            process,
            relay: Relay::start(ours, stream),
        })
    }
}

/// `StrictModes` refuses the keys file below a sticky directory that others can write
/// to, such as /tmp (sshd_config(5)). `PrivateDir` checks the parents instead.
fn config(
    host_key: &Path,
    authorized_keys: &Path,
    user: &UserName,
    port: u16,
    command: &ForceCommandEndingWithStdin,
) -> Result<String, SshError> {
    let host_key = config_word(plain(host_key)?);
    let authorized_keys = config_word(&authorized_keys_path(authorized_keys)?);
    let set_home = command.home.as_ref().map_or_else(String::new, |home| {
        format!("SetEnv {}\n", config_word(&format!("HOME={home}")))
    });
    let command = &command.line;
    Ok(format!(
        "HostKey {host_key}
AuthorizedKeysFile {authorized_keys}
StrictModes no
AllowUsers {user}
AuthenticationMethods publickey
PubkeyAuthentication yes
PasswordAuthentication no
KbdInteractiveAuthentication no
PermitTTY no
AllowAgentForwarding no
AllowStreamLocalForwarding no
AllowTcpForwarding local
PermitOpen 127.0.0.1:{port} localhost:*
PermitListen none
MaxSessions {MAX_SESSIONS}
PermitTunnel no
X11Forwarding no
PermitUserRC no
PermitUserEnvironment no
PidFile none
ClientAliveInterval 5
ClientAliveCountMax 3
{set_home}ForceCommand {command}
"
    ))
}

/// OpenSSH `auth_log` writes this line, at the default level, once a key has proved
/// itself. What the peer sends is escaped and never starts a line.
pub(crate) fn is_login(line: &[u8]) -> bool {
    line.starts_with(b"Accepted publickey for ")
}

fn loopback_pair() -> io::Result<(TcpStream, TcpStream)> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let ours = TcpStream::connect(listener.local_addr()?)?;
    let theirs = accept_from(&listener, &ours)?;
    ours.set_nodelay(true)?;
    theirs.set_nodelay(true)?;
    Ok((ours, theirs))
}

fn accept_from(listener: &TcpListener, ours: &TcpStream) -> io::Result<TcpStream> {
    let expected = ours.local_addr()?;
    loop {
        match listener.accept() {
            Ok((accepted, from)) if from == expected => return Ok(accepted),
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::ConnectionAborted => {}
            Err(error) => return Err(error),
        }
    }
}

pub(crate) struct Relay {
    loopback: Arc<TcpStream>,
    stream: Arc<UnixStream>,
    last_words: Arc<OnceLock<&'static [u8]>>,
    threads: Vec<JoinHandle<()>>,
}

impl Relay {
    fn start(loopback: TcpStream, stream: UnixStream) -> Self {
        let (loopback, stream) = (Arc::new(loopback), Arc::new(stream));
        let last_words = Arc::<OnceLock<&'static [u8]>>::default();
        let to_sshd = thread::spawn({
            let (loopback, stream) = (Arc::clone(&loopback), Arc::clone(&stream));
            move || {
                let _ = io::copy(&mut EndedByShutdown(&*stream), &mut &*loopback);
                let _ = loopback.shutdown(Shutdown::Write);
            }
        });
        let from_sshd = thread::spawn({
            let (loopback, stream) = (Arc::clone(&loopback), Arc::clone(&stream));
            let last_words = Arc::clone(&last_words);
            move || {
                let _ = io::copy(&mut EndedByShutdown(&*loopback), &mut &*stream);
                if let Some(last_words) = last_words.get() {
                    let _ = (&*stream).write_all(last_words);
                }
                close(&loopback, &stream);
            }
        });
        Self {
            loopback,
            stream,
            last_words,
            threads: vec![to_sshd, from_sshd],
        }
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        close(&self.loopback, &self.stream);
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

fn close(loopback: &TcpStream, stream: &UnixStream) {
    let _ = loopback.shutdown(Shutdown::Both);
    let _ = stream.shutdown(Shutdown::Both);
}

pub struct SshdSession {
    process: Process,
    relay: Relay,
}

impl SshdSession {
    pub fn id(&self) -> u32 {
        self.process.id()
    }

    pub fn has_ended(&mut self) -> Result<bool, SshError> {
        self.process.has_ended()
    }

    pub(crate) fn end_with(self, last_words: &'static [u8]) -> Relay {
        let Self { process, relay } = self;
        let _ = relay.last_words.set(last_words);
        drop(process);
        let _ = relay.loopback.shutdown(Shutdown::Both);
        relay
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::sync::mpsc;
    use std::time::Instant;

    use super::super::quote::percent;
    use super::super::testing::{DEADLINE, TempDir, printed};
    use super::*;

    fn install(temp: &TempDir) -> InnerSshd {
        let directory = PrivateDir::open(&temp.0.join(r#"a %h "b" 'c' $d #f"#)).unwrap();
        let key = DeviceKey::load_or_create(directory.path()).unwrap();
        let program = directory.path().join("no a");
        let command =
            ForceCommandEndingWithStdin::new(&program, &["+remote", r#"it's "$HOME" %h \ #"#])
                .unwrap()
                .in_home(directory.path())
                .unwrap();
        let approved = [key.public().clone()];
        InnerSshd::install(&directory, &key, &approved, 61771, &command)
            .unwrap_or_else(|error| panic!("{error}"))
    }

    #[test]
    fn sshd_reads_the_config_as_it_was_meant() {
        let temp = TempDir::new();
        let sshd = install(&temp);
        let read = |mode| printed(Command::new(SSHD).args([mode, "-f"]).arg(&sshd.config));
        assert_eq!(read("-t"), "");
        let printed = read("-T");
        let directory = sshd.config.parent().unwrap().to_str().unwrap();
        let user = UserName::current().unwrap();
        for expected in [
            format!("hostkey {directory}/device_ed25519"),
            format!("authorizedkeysfile {}/authorized_keys", percent(directory)),
            format!("allowusers {user}"),
            format!("setenv HOME={directory}"),
            format!(
                "forcecommand {} '+remote' {}",
                shell_word(&format!("{directory}/no a")),
                shell_word(r#"it's "$HOME" %h \ #"#)
            ),
            "authenticationmethods publickey".to_owned(),
            "pubkeyauthentication yes".to_owned(),
            "passwordauthentication no".to_owned(),
            "kbdinteractiveauthentication no".to_owned(),
            "permittty no".to_owned(),
            "allowagentforwarding no".to_owned(),
            "allowstreamlocalforwarding no".to_owned(),
            "allowtcpforwarding local".to_owned(),
            "permitopen 127.0.0.1:61771 localhost:*".to_owned(),
            "permitlisten none".to_owned(),
            "maxsessions 64".to_owned(),
            "permittunnel no".to_owned(),
            "x11forwarding no".to_owned(),
            "permituserrc no".to_owned(),
            "permituserenvironment no".to_owned(),
            "clientaliveinterval 5".to_owned(),
            "clientalivecountmax 3".to_owned(),
        ] {
            let found = printed.lines().any(|line| line == expected);
            assert!(found, "{expected:?} is not in {printed}");
        }
    }

    fn files(directory: &PrivateDir) -> Vec<(PathBuf, String)> {
        let mut files: Vec<_> = std::fs::read_dir(directory.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .map(|path| (path.clone(), std::fs::read_to_string(path).unwrap()))
            .collect();
        files.sort();
        files
    }

    #[test]
    fn installing_twice_in_one_directory_fails_and_changes_nothing() {
        let temp = TempDir::new();
        let key = DeviceKey::load_or_create(&temp.0.join("key")).unwrap();
        let command = ForceCommandEndingWithStdin::new(Path::new("/usr/bin/true"), &[]).unwrap();
        let directory = PrivateDir::open(&temp.0.join("first")).unwrap();
        let first = [key.public().clone()];
        InnerSshd::install(&directory, &key, &first, 1, &command).unwrap();
        let before = files(&directory);
        let expected = (
            directory.path().join("authorized_keys"),
            format!("{}\n", key.public()),
        );
        assert_eq!(before[0], expected);
        for (approved, port) in [(&first[..], 1), (&[], 1), (&first, 2)] {
            let error = InnerSshd::install(&directory, &key, approved, port, &command).unwrap_err();
            assert!(
                matches!(&error, SshError::Io { source, .. }
                    if source.kind() == io::ErrorKind::AlreadyExists),
                "{error}"
            );
            assert_eq!(files(&directory), before);
        }

        let other = PrivateDir::open(&temp.0.join("second")).unwrap();
        InnerSshd::install(&other, &key, &[], 1, &command).unwrap();
        assert_eq!(files(&other)[0].1, "");
        assert_eq!(files(&directory), before);
    }

    #[test]
    fn a_config_that_sshd_refuses_is_never_written() {
        let temp = TempDir::new();
        let key = DeviceKey::load_or_create(&temp.0.join("key")).unwrap();
        let command = ForceCommandEndingWithStdin::new(Path::new("/usr/bin/true"), &[]).unwrap();
        let directory = PrivateDir::open(&temp.0.join("sshd")).unwrap();
        let error = InnerSshd::install(&directory, &key, &[], 0, &command).unwrap_err();
        assert!(matches!(error, SshError::Failed { .. }), "{error}");
        assert_eq!(files(&directory), []);
    }

    #[test]
    fn a_forced_command_cannot_add_a_line_to_the_config() {
        for (program, argument) in [("/a", "b\nPermitTTY yes"), ("/a\nb", "c"), ("a", "b")] {
            assert!(ForceCommandEndingWithStdin::new(Path::new(program), &[argument]).is_err());
        }
        let command = ForceCommandEndingWithStdin::new(Path::new("/a"), &[]).unwrap();
        assert!(command.in_home(Path::new("/a\nPermitTTY yes")).is_err());
    }

    #[test]
    fn a_stranger_on_the_loopback_port_is_never_the_accepted_end() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let mut stranger = TcpStream::connect(address).unwrap();
        let ours = TcpStream::connect(address).unwrap();
        let theirs = accept_from(&listener, &ours).unwrap();
        assert_eq!(theirs.peer_addr().unwrap(), ours.local_addr().unwrap());
        stranger.set_read_timeout(Some(DEADLINE)).unwrap();
        assert_eq!(stranger.read(&mut [0]).unwrap(), 0);
    }

    #[test]
    fn a_relay_ends_while_its_peer_does_not_read() {
        let (loopback, mut sshd) = loopback_pair().unwrap();
        let (_peer, stream) = UnixStream::pair().unwrap();
        let relay = Relay::start(loopback, stream);
        sshd.set_nonblocking(true).unwrap();
        let stalled = loop {
            if let Err(error) = sshd.write(&[0; 64 * 1024]) {
                break error;
            }
        };
        assert_eq!(stalled.kind(), io::ErrorKind::WouldBlock);

        let (dropped, wait) = mpsc::channel();
        thread::spawn(move || {
            drop(relay);
            dropped.send(()).unwrap();
        });
        wait.recv_timeout(DEADLINE).unwrap();
    }

    #[test]
    fn dropping_a_session_is_an_end_of_file_for_the_peer() {
        let temp = TempDir::new();
        let (mut peer, stream) = UnixStream::pair().unwrap();
        let session = install(&temp).serve(stream).unwrap();
        peer.set_read_timeout(Some(DEADLINE)).unwrap();
        peer.set_write_timeout(Some(DEADLINE)).unwrap();
        let mut banner = [0; 4];
        peer.read_exact(&mut banner).unwrap();
        assert_eq!(&banner, b"SSH-");
        drop(session);
        peer.read_to_end(&mut Vec::new()).unwrap();
        let deadline = Instant::now() + DEADLINE;
        let error = loop {
            if let Err(error) = peer.write_all(b"x") {
                break error;
            }
            assert!(Instant::now() < deadline, "the stream is open");
            thread::yield_now();
        };
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
    }

    #[test]
    fn a_session_whose_peer_leaves_ends_by_itself() {
        let temp = TempDir::new();
        let (peer, stream) = UnixStream::pair().unwrap();
        let mut session = install(&temp).serve(stream).unwrap();
        drop(peer);
        let deadline = Instant::now() + DEADLINE;
        while !session.has_ended().unwrap() {
            assert!(Instant::now() < deadline, "sshd did not end");
            thread::yield_now();
        }
    }
}
