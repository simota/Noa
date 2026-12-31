mod connection;
mod directory;
mod viewer;

use std::any::Any;
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::device::DeviceName;
use crate::hub::{DialId, Event};
use crate::reconnect::Backoff;
use crate::ssh::HubAddress;
use crate::trust::{Access, ApprovedDevice, Fingerprint, PendingDevice, Role, TrustStore};
use connection::Connection;
use viewer::Viewer;

const MAX_VIEWERS: usize = 8;
const CONNECT_TIME: Duration = Duration::from_secs(30);
const MASTER_POLL: Duration = Duration::from_millis(20);
const VIEWER_POLL: Duration = Duration::from_millis(500);
const IDLE_POLL: Duration = Duration::from_secs(5);

pub struct Settings {
    pub hub: HubAddress,
    pub known_hosts: PathBuf,
    pub directory: PathBuf,
    pub program: PathBuf,
}

pub struct Session {
    pub port: u16,
    pub token: String,
    pub guard: Box<dyn Any>,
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
        let running = Running {
            trust: TrustStore::new(&settings.directory),
            settings,
            sessions,
            notices,
            signal: signal.clone(),
            signals,
            woken: false,
            asked: Vec::new(),
        };
        HostHandle {
            signal,
            thread: Some(thread::spawn(move || running.run())),
        }
    }
}

pub struct HostHandle {
    signal: Sender<Signal>,
    thread: Option<JoinHandle<()>>,
}

impl HostHandle {
    pub fn wake(&self) {
        let _ = self.signal.send(Signal::Wake);
    }
}

impl Drop for HostHandle {
    fn drop(&mut self) {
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
    woken: bool,
    asked: Vec<PendingDevice>,
}

impl<S: Sessions, N: FnMut(Notice)> Running<S, N> {
    fn run(mut self) {
        let mut backoff = Backoff::new();
        loop {
            self.tell(Notice::Connecting);
            let goes_on = match self.connect() {
                End::Stopped => false,
                End::Replaced => {
                    self.woken = false;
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
        while !std::mem::take(&mut self.woken) {
            let signal = match deadline {
                None => self.signals.recv().map_err(RecvTimeoutError::from),
                Some(deadline) => self.signals.recv_timeout(until(deadline)),
            };
            match signal {
                Ok(Signal::Wake) | Err(RecvTimeoutError::Timeout) => break,
                Ok(Signal::Stop) | Err(RecvTimeoutError::Disconnected) => return false,
                Ok(Signal::HubSpoke) => {}
            }
        }
        true
    }

    fn connect(&mut self) -> End {
        let mut connection = match Connection::start(&self.settings) {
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
                if let Err(error) = connection.check() {
                    break connection.explain(&error);
                }
                if let Err(error) = connection.register_when_up(&self.signal) {
                    break error.to_string();
                }
                self.check_viewers(viewers);
                next_check = Instant::now()
                    + match online_since {
                        Some(_) if viewers.is_empty() => IDLE_POLL,
                        None if !connection.is_registering() => MASTER_POLL,
                        _ => VIEWER_POLL,
                    };
            }
            if online_since.is_none() && Instant::now() >= connecting_until {
                break "the hub did not answer in time".to_owned();
            }
            match self.signals.recv_timeout(until(next_check)) {
                Err(RecvTimeoutError::Timeout) => continue,
                Ok(Signal::Wake) => {
                    self.woken = true;
                    continue;
                }
                Ok(Signal::Stop) | Err(RecvTimeoutError::Disconnected) => return End::Stopped,
                Ok(Signal::HubSpoke) => {}
            }
            match connection.event() {
                Some(Ok(Event::Registered)) if online_since.is_none() => {
                    online_since = Some(Instant::now());
                    connection.is_online();
                    self.tell(Notice::Online);
                }
                Some(Ok(Event::Dial { id, from, key })) if online_since.is_some() => {
                    let device = ApprovedDevice { name: from, key };
                    self.dial(connection, viewers, id, device);
                    next_check = Instant::now();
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
                self.end_viewers(viewers, |viewer| viewer.device.name == name);
                self.check_viewers(viewers);
                self.accept(connection, viewers.len(), id, device)
            }
            Ok(access) => return self.tell_request(&device, access),
            Err(error) => Err(error.to_string()),
        };
        self.tell(match accepted {
            Ok(viewer) => {
                viewers.push(viewer);
                Notice::ViewerConnected(name)
            }
            Err(error) => Notice::ViewerFailed {
                device: name,
                error,
            },
        });
    }

    fn accept(
        &mut self,
        connection: &Connection,
        connected: usize,
        id: DialId,
        device: ApprovedDevice,
    ) -> Result<Viewer, String> {
        if connected >= MAX_VIEWERS {
            return Err(format!("{MAX_VIEWERS} viewers are connected"));
        }
        let session = catch_unwind(AssertUnwindSafe(|| self.sessions.open(&device.name)))
            .unwrap_or_else(|_| Err(io::Error::other("it panicked")))
            .map_err(|error| format!("cannot open a session: {error}"))?;
        Viewer::accept(connection, &self.settings.program, id, device, session)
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

    fn check_viewers(&mut self, viewers: &mut Vec<Viewer>) {
        if viewers.is_empty() {
            return;
        }
        let approved = self
            .trust
            .list()
            .map_or_else(|_| Vec::new(), |listing| listing.viewers);
        self.end_viewers(viewers, |viewer| {
            !approved.contains(&viewer.device) || viewer.has_ended()
        });
    }

    fn end_viewers(&mut self, viewers: &mut Vec<Viewer>, ends: impl FnMut(&mut Viewer) -> bool) {
        let ended: Vec<Viewer> = viewers.extract_if(.., ends).collect();
        for viewer in ended {
            let name = viewer.device.name.clone();
            drop(viewer);
            self.tell(Notice::ViewerGone(name));
        }
    }

    fn tell(&mut self, notice: Notice) {
        let notices = &mut self.notices;
        let _ = catch_unwind(AssertUnwindSafe(|| notices(notice)));
    }
}

fn until(deadline: Instant) -> Duration {
    deadline.saturating_duration_since(Instant::now())
}
