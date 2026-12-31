mod connection;
mod directory;
mod viewer;

use std::any::Any;
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle, ThreadId};
use std::time::{Duration, Instant};

use crate::device::{DeviceName, PublicKey};
use crate::hub::{DialId, Event, ListedDevice};
use crate::reconnect::Backoff;
use crate::ssh::HubAddress;
use crate::trust::{Access, ApprovedDevice, Fingerprint, PendingDevice, Role, TrustStore};
use connection::{Connection, Master};
use viewer::Viewer;

const MAX_VIEWERS: usize = 8;
const CONNECT_TIME: Duration = Duration::from_secs(30);
const MASTER_POLL: Duration = Duration::from_millis(20);
const POLL: Duration = Duration::from_millis(500);
const IDLE_POLL: Duration = Duration::from_secs(5);
/// ssh_config(5), ServerAliveCountMax: with an interval of 5 s and a count of 3, the
/// master of a dead link ends when the fourth interval is over.
const DEAD_LINK_ENDS_WITHIN: Duration = Duration::from_secs(20);

pub struct Settings {
    pub hub: HubAddress,
    pub name: DeviceName,
    pub home: PathBuf,
    pub known_hosts: PathBuf,
    pub directory: PathBuf,
    pub runtime: PathBuf,
    pub program: PathBuf,
}

pub struct Session {
    pub port: u16,
    pub token: String,
    pub guard: Box<dyn Any + Send>,
}

pub trait Sessions: Send + 'static {
    fn open(&mut self, device: &DeviceName) -> io::Result<Session>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
    Connecting,
    Online,
    Waiting {
        error: String,
    },
    Replaced,
    Request {
        device: DeviceName,
        fingerprint: Fingerprint,
        key_changed: bool,
    },
    ViewerConnected(DeviceName),
    ViewerGone(DeviceName),
    ViewerFailed {
        device: DeviceName,
        error: String,
    },
}

pub struct Host;

impl Host {
    pub fn start(
        settings: Settings,
        sessions: impl Sessions,
        notices: impl FnMut(Notice) + Send + 'static,
    ) -> HostHandle {
        let (signal, signals) = mpsc::channel();
        let stopping = Arc::new(AtomicBool::new(false));
        let running = Running {
            trust: TrustStore::new(&settings.directory),
            settings,
            sessions,
            notices,
            signal: signal.clone(),
            signals,
            woken: None,
            asked: Vec::new(),
            stopping: Arc::clone(&stopping),
        };
        HostHandle {
            signal,
            stopping,
            thread: Some(thread::spawn(move || running.run())),
        }
    }
}

pub struct HostHandle {
    signal: Sender<Signal>,
    stopping: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl HostHandle {
    pub fn wake(&self) {
        let _ = self.signal.send(Signal::Wake);
    }
}

impl Drop for HostHandle {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Relaxed);
        let _ = self.signal.send(Signal::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

enum Signal {
    Stop,
    Wake,
    HubSpoke,
    ViewerLoggedIn(ThreadId),
    ViewerEnded(ThreadId),
}

enum End {
    Stopped,
    Replaced,
    Lost { error: String, online: Duration },
}

struct Running<S, N> {
    settings: Settings,
    trust: TrustStore,
    sessions: S,
    notices: N,
    signal: Sender<Signal>,
    signals: Receiver<Signal>,
    woken: Option<Instant>,
    asked: Vec<PendingDevice>,
    stopping: Arc<AtomicBool>,
}

impl<S: Sessions, N: FnMut(Notice)> Running<S, N> {
    fn run(mut self) {
        let mut backoff = Backoff::new();
        loop {
            self.tell(Notice::Connecting);
            let goes_on = match self.connect() {
                End::Stopped => false,
                End::Replaced => {
                    self.woken = None;
                    self.tell(Notice::Replaced);
                    self.wait(None)
                }
                End::Lost { error, online } => {
                    self.tell(Notice::Waiting { error });
                    self.wait(Some(Instant::now() + backoff.wait_after(online)))
                }
            };
            if !goes_on {
                return;
            }
        }
    }

    fn wait(&mut self, deadline: Option<Instant>) -> bool {
        while self.woken.take().is_none() {
            let signal = match deadline {
                None => self.signals.recv().map_err(RecvTimeoutError::from),
                Some(deadline) => self.signals.recv_timeout(until(deadline)),
            };
            match signal {
                Ok(Signal::Wake) | Err(RecvTimeoutError::Timeout) => break,
                Ok(Signal::Stop) | Err(RecvTimeoutError::Disconnected) => return false,
                Ok(Signal::HubSpoke | Signal::ViewerLoggedIn(_) | Signal::ViewerEnded(_)) => {}
            }
        }
        true
    }

    fn connect(&mut self) -> End {
        let mut connection = match Connection::start(&self.settings, &self.stopping) {
            Ok(connection) => connection,
            Err(error) => {
                return End::Lost {
                    error: error.to_string(),
                    online: Duration::ZERO,
                };
            }
        };
        let mut viewers = Vec::new();
        let end = self.serve(&mut connection, &mut viewers);
        if !matches!(end, End::Stopped) {
            self.end_viewers(&mut viewers, |_| true);
        }
        end
    }

    fn serve(&mut self, connection: &mut Connection, viewers: &mut Vec<Viewer>) -> End {
        let connecting_until = Instant::now() + CONNECT_TIME;
        let mut online_since: Option<Instant> = None;
        let mut next_check = Instant::now();
        let error = loop {
            if Instant::now() >= next_check {
                match connection.check() {
                    Ok(Master::Answered) => {
                        self.woken
                            .take_if(|woken| woken.elapsed() >= DEAD_LINK_ENDS_WITHIN);
                    }
                    Ok(Master::Runs) => {}
                    Err(error) => break connection.explain(&error),
                }
                if let Err(error) = connection.ask_for_the_name_when_up(&self.signal) {
                    break error.to_string();
                }
                next_check = Instant::now()
                    + match online_since {
                        Some(_) => IDLE_POLL,
                        None if connection.is_asking() => POLL,
                        None => MASTER_POLL,
                    };
            }
            if online_since.is_none() && Instant::now() >= connecting_until {
                break "the hub did not answer in time".to_owned();
            }
            match self.signals.recv_timeout(until(next_check)) {
                Err(RecvTimeoutError::Timeout) => continue,
                Ok(Signal::Wake) => {
                    self.woken = Some(Instant::now());
                    continue;
                }
                Ok(Signal::Stop) | Err(RecvTimeoutError::Disconnected) => return End::Stopped,
                Ok(Signal::ViewerLoggedIn(id)) => {
                    if let Some(viewer) = viewers.iter_mut().find(|viewer| viewer.id == id) {
                        viewer.is_told = true;
                        self.tell(Notice::ViewerConnected(viewer.name.clone()));
                    }
                    continue;
                }
                Ok(Signal::ViewerEnded(id)) => {
                    self.end_viewers(viewers, |viewer| viewer.id == id);
                    continue;
                }
                Ok(Signal::HubSpoke) => {}
            }
            match connection.event() {
                Some(Ok(Event::Devices { devices })) if !connection.is_registering() => {
                    let registered = check_name(&devices, connection.key.public(), &self.settings)
                        .and_then(|()| {
                            connection
                                .register(&self.signal)
                                .map_err(|error| error.to_string())
                        });
                    if let Err(error) = registered {
                        break error;
                    }
                }
                Some(Ok(Event::Registered))
                    if connection.is_registering() && online_since.is_none() =>
                {
                    online_since = Some(Instant::now());
                    connection.is_online();
                    self.tell(Notice::Online);
                }
                Some(Ok(Event::Dial { id, from, key })) if online_since.is_some() => {
                    let device = ApprovedDevice { name: from, key };
                    self.dial(connection, viewers, id, device);
                }
                Some(Ok(Event::Replaced)) => return End::Replaced,
                Some(Ok(_)) | None => {}
                Some(Err(error)) => break connection.explain(&error),
            }
        };
        End::Lost {
            error,
            online: online_since.map_or(Duration::ZERO, |since| since.elapsed()),
        }
    }

    fn dial(
        &mut self,
        connection: &Connection,
        viewers: &mut Vec<Viewer>,
        id: DialId,
        device: ApprovedDevice,
    ) {
        let ApprovedDevice { name, key } = &device;
        let name = name.clone();
        let accepted = match self.trust.request(Role::Viewer, &name, key) {
            Ok(Access::Approved) => {
                self.end_viewers(viewers, |viewer| viewer.name == name);
                let served = viewers.iter().filter(|viewer| viewer.is_served()).count();
                self.accept(connection, served, id, device)
            }
            Ok(access) => return self.tell_request(&device, access),
            Err(error) => Err(error.to_string()),
        };
        match accepted {
            Ok(viewer) => viewers.push(viewer),
            Err(error) => self.tell(Notice::ViewerFailed {
                device: name,
                error,
            }),
        }
    }

    fn accept(
        &mut self,
        connection: &Connection,
        served: usize,
        id: DialId,
        device: ApprovedDevice,
    ) -> Result<Viewer, String> {
        if served >= MAX_VIEWERS {
            return Err(format!("{MAX_VIEWERS} viewers are connected"));
        }
        let session = catch_unwind(AssertUnwindSafe(|| self.sessions.open(&device.name)))
            .unwrap_or_else(|_| Err(io::Error::other("it panicked")))
            .map_err(|error| format!("cannot open a session: {error}"))?;
        let signals = self.signal.clone();
        Viewer::accept(connection, &self.settings, signals, id, device, session)
            .map_err(|error| error.to_string())
    }

    fn tell_request(&mut self, device: &ApprovedDevice, access: Access) {
        let pending = match self.trust.list() {
            Ok(listing) => listing.pending,
            Err(error) => {
                return self.tell(Notice::ViewerFailed {
                    device: device.name.clone(),
                    error: error.to_string(),
                });
            }
        };
        self.asked.retain(|asked| pending.contains(asked));
        let request = pending.into_iter().find(|pending| {
            pending.role == Role::Viewer && pending.name == device.name && pending.key == device.key
        });
        if let Some(request) = request
            && !self.asked.contains(&request)
        {
            self.tell(Notice::Request {
                device: request.name.clone(),
                fingerprint: request.key.fingerprint(),
                key_changed: access == Access::KeyChanged || request.previously_approved.is_some(),
            });
            self.asked.push(request);
        }
    }

    fn end_viewers(&mut self, viewers: &mut Vec<Viewer>, ends: impl FnMut(&mut Viewer) -> bool) {
        let ended: Vec<Viewer> = viewers.extract_if(.., ends).collect();
        for mut viewer in ended {
            let logged_in = viewer.end();
            if logged_in && !viewer.is_told {
                self.tell(Notice::ViewerConnected(viewer.name.clone()));
            }
            if logged_in {
                self.tell(Notice::ViewerGone(viewer.name.clone()));
            }
        }
    }

    fn tell(&mut self, notice: Notice) {
        let notices = &mut self.notices;
        let _ = catch_unwind(AssertUnwindSafe(|| notices(notice)));
    }
}

fn check_name(
    devices: &[ListedDevice],
    key: &PublicKey,
    settings: &Settings,
) -> Result<(), String> {
    let name = &settings.name;
    match devices.iter().find(|listed| listed.key == *key) {
        Some(listed) if listed.device == *name => Ok(()),
        Some(listed) => Err(format!(
            "the hub has this device's key as {}, not as {name}",
            listed.device
        )),
        None => Err("the hub does not list this device's key".to_owned()),
    }
}

fn until(deadline: Instant) -> Duration {
    deadline.saturating_duration_since(Instant::now())
}
