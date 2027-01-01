use std::collections::HashMap;
use std::fmt;
use std::ops::ControlFlow;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use crossbeam_channel::{Sender, TrySendError};
use noa_core::GridSize;
use noa_ipc::{Waker, Wakes};
use noa_remote::device::DeviceName;
use parking_lot::Mutex;

use super::{
    AttachFailure, AttachTransport, ConnectionFactory, ControlTransport, MirroredPane, PanesHere,
    RemoteConnectionCredentials, RemoteEndpoint, RemoteToken, TransportFailure,
    is_another_instance,
};

const DEVICE_PREFIX: &str = "device:";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RemotePlace {
    Address(RemoteEndpoint),
    Device(DeviceName),
}

impl RemotePlace {
    pub(crate) fn parse(text: &str) -> Result<Self, &'static str> {
        match text.strip_prefix(DEVICE_PREFIX) {
            Some(name) => name
                .parse()
                .map(Self::Device)
                .map_err(|_| "device name is invalid"),
            None => RemoteEndpoint::parse(text).map(Self::Address),
        }
    }
}

impl fmt::Display for RemotePlace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Address(endpoint) => match endpoint.authority().strip_prefix(DEVICE_PREFIX) {
                // RFC 4343: host names ignore case, so this still names the host `device`.
                Some(port) => write!(f, "DEVICE:{port}"),
                None => f.write_str(endpoint.authority()),
            },
            Self::Device(name) => write!(f, "{DEVICE_PREFIX}{name}"),
        }
    }
}

#[derive(Clone)]
pub struct LinkAccess {
    pub(crate) socket: PathBuf,
    pub(crate) token: RemoteToken,
}

impl LinkAccess {
    pub(crate) fn is_same_as(&self, other: &Self) -> bool {
        self.socket == other.socket && self.token.expose() == other.token.expose()
    }

    pub(crate) fn connect(
        &self,
        scopes: noa_ipc::ScopeSet,
    ) -> Result<noa_ipc::Client, noa_ipc::ClientError> {
        noa_ipc::Client::connect_unix(&self.socket, self.token.expose(), scopes)
    }

    pub(crate) fn connect_over(
        &self,
        stream: UnixStream,
        scopes: noa_ipc::ScopeSet,
    ) -> Result<noa_ipc::Client, noa_ipc::ClientError> {
        self.connect_over_within(stream, scopes, noa_ipc::CONTROL_REQUEST_TIMEOUT)
    }

    pub(crate) fn connect_over_within(
        &self,
        stream: UnixStream,
        scopes: noa_ipc::ScopeSet,
        timeout: Duration,
    ) -> Result<noa_ipc::Client, noa_ipc::ClientError> {
        let token = self.token.expose();
        noa_ipc::Client::connect_unix_over(stream, &self.socket, token, scopes, timeout)
    }
}

pub type LinkWake = Box<dyn Fn(Option<&LinkAccess>) -> ControlFlow<()> + Send>;

fn wake_channel_and_sleeper(wake: Sender<()>, sleeper: Weak<Waker>) -> LinkWake {
    Box::new(move |_| {
        if let Some(sleeper) = sleeper.upgrade() {
            sleeper.wake();
        }
        match wake.try_send(()) {
            Err(TrySendError::Disconnected(())) => ControlFlow::Break(()),
            Ok(()) | Err(TrySendError::Full(())) => ControlFlow::Continue(()),
        }
    })
}

pub trait DeviceLink: Send + Sync + 'static {
    fn access_if_up(&self) -> Option<LinkAccess>;

    fn wake_on_change(&self, wake: LinkWake);

    fn panes_here(&self) -> &PanesHere;
}

pub(crate) type DeviceLinks = HashMap<DeviceName, Arc<dyn DeviceLink>>;

#[derive(Clone)]
pub(crate) enum RemoteTarget {
    Address(RemoteConnectionCredentials),
    Device {
        device: DeviceName,
        link: Arc<dyn DeviceLink>,
        pane_id: u64,
    },
}

impl RemoteTarget {
    pub(super) fn route(&self) -> Option<RemoteRoute> {
        match self {
            Self::Address(credentials) => Some(credentials.into()),
            Self::Device {
                device,
                link,
                pane_id,
            } => link.access_if_up().map(|access| RemoteRoute::Device {
                device: device.clone(),
                link: Arc::clone(link),
                access,
                pane_id: *pane_id,
            }),
        }
    }

    pub(super) fn wake_on_change(&self, wake: &Sender<()>, sleeper: &Arc<Waker>) {
        if let Self::Device { link, .. } = self {
            let sleeper = Arc::downgrade(sleeper);
            link.wake_on_change(wake_channel_and_sleeper(wake.clone(), sleeper));
        }
    }

    pub(super) fn shares_link_with(&self, other: &Self) -> bool {
        matches!(
            (self, other),
            (Self::Device { link, .. }, Self::Device { link: other, .. }) if Arc::ptr_eq(link, other)
        )
    }
}

impl From<RemoteConnectionCredentials> for RemoteTarget {
    fn from(credentials: RemoteConnectionCredentials) -> Self {
        Self::Address(credentials)
    }
}

pub(crate) struct ListedPane {
    pub(crate) target: RemoteTarget,
    pub(crate) server_instance: Option<String>,
    pub(crate) mirrored: Option<(GridSize, Arc<MirroredPane>)>,
}

impl From<RemoteTarget> for ListedPane {
    fn from(target: RemoteTarget) -> Self {
        Self {
            target,
            server_instance: None,
            mirrored: None,
        }
    }
}

impl From<RemoteConnectionCredentials> for ListedPane {
    fn from(credentials: RemoteConnectionCredentials) -> Self {
        RemoteTarget::from(credentials).into()
    }
}

pub(super) enum RemoteRoute {
    Address(RemoteConnectionCredentials),
    Device {
        device: DeviceName,
        link: Arc<dyn DeviceLink>,
        access: LinkAccess,
        pane_id: u64,
    },
}

impl RemoteRoute {
    pub(super) fn link(&self) -> Option<Arc<dyn DeviceLink>> {
        match self {
            Self::Address(_) => None,
            Self::Device { link, .. } => Some(Arc::clone(link)),
        }
    }

    pub(super) fn watch(&self) -> RouteWatch {
        match self {
            Self::Address(_) => RouteWatch::Fixed,
            Self::Device { link, access, .. } => RouteWatch::Link {
                link: Arc::clone(link),
                access: access.clone(),
            },
        }
    }

    pub(super) fn pane_id(&self) -> u64 {
        match self {
            Self::Address(credentials) => credentials.pane_id,
            Self::Device { pane_id, .. } => *pane_id,
        }
    }

    pub(super) fn place(&self) -> RemotePlace {
        match self {
            Self::Address(credentials) => RemotePlace::Address(credentials.endpoint.clone()),
            Self::Device { device, .. } => RemotePlace::Device(device.clone()),
        }
    }

    pub(super) fn connect<F: ConnectionFactory>(
        &self,
        factory: &mut F,
        scopes: noa_ipc::ScopeSet,
    ) -> Result<F::Control, TransportFailure> {
        match self {
            Self::Address(credentials) => factory.connect(
                &credentials.endpoint.control_url(),
                credentials.token.expose(),
                scopes,
            ),
            Self::Device { access, .. } => {
                factory.connect_unix(&access.socket, access.token.expose(), scopes)
            }
        }
    }
}

impl From<&RemoteConnectionCredentials> for RemoteRoute {
    fn from(credentials: &RemoteConnectionCredentials) -> Self {
        Self::Address(credentials.clone())
    }
}

pub(super) enum RouteWatch {
    Fixed,
    Link {
        link: Arc<dyn DeviceLink>,
        access: LinkAccess,
    },
}

impl RouteWatch {
    pub(super) fn holds(&self) -> bool {
        match self {
            Self::Fixed => true,
            Self::Link { link, access } => link
                .access_if_up()
                .is_some_and(|now| now.is_same_as(access)),
        }
    }
}

pub(super) struct AttachOverRoute<'a, A> {
    pub(super) attach: &'a mut A,
    pub(super) route: &'a RouteWatch,
    pub(super) wakes: &'a Wakes,
}

impl<A> AttachOverRoute<'_, A> {
    fn attach_if_route_holds(&mut self) -> Result<&mut A, TransportFailure> {
        if self.route.holds() {
            Ok(self.attach)
        } else {
            Err(TransportFailure)
        }
    }
}

impl<A: AttachTransport> AttachTransport for AttachOverRoute<'_, A> {
    fn take_seed(&mut self) -> Vec<u8> {
        self.attach.take_seed()
    }

    fn send_raw(&mut self, bytes: &[u8]) -> Result<(), TransportFailure> {
        self.attach_if_route_holds()?.send_raw(bytes)
    }

    fn poll_raw(&mut self) -> Result<Option<Vec<u8>>, AttachFailure> {
        self.attach_if_route_holds()?.poll_raw()
    }

    fn poll_output(&mut self) -> Result<Option<noa_ipc::AttachOutput>, AttachFailure> {
        self.attach_if_route_holds()?.poll_output()
    }

    fn applied(&mut self, bytes: usize) -> Result<(), TransportFailure> {
        self.attach_if_route_holds()?.applied(bytes)
    }

    fn acknowledge(&mut self) -> Result<(), TransportFailure> {
        self.attach_if_route_holds()?.acknowledge()
    }

    fn bytes_until_acknowledgement(&self) -> usize {
        self.attach.bytes_until_acknowledgement()
    }

    fn ask_for_a_repaint(&mut self, unapplied_bytes: usize) -> Result<(), TransportFailure> {
        self.attach_if_route_holds()?
            .ask_for_a_repaint(unapplied_bytes)
    }

    fn received_output(&mut self) -> Result<Option<noa_ipc::AttachOutput>, AttachFailure> {
        self.attach_if_route_holds()?.received_output()
    }

    fn rest(&self, until: Option<Instant>) {
        if let Some(socket) = self.attach.socket_at_rest() {
            self.wakes.sleep(Some(socket), until);
        }
    }

    fn set_poll_timeout(&mut self, timeout: Duration) -> Result<(), TransportFailure> {
        self.attach.set_poll_timeout(timeout)
    }

    fn close(&mut self) -> Result<(), TransportFailure> {
        self.attach.close()
    }

    fn send_ping(&mut self) -> Result<(), TransportFailure> {
        self.attach_if_route_holds()?.send_ping()
    }

    fn take_pong(&mut self) -> bool {
        self.attach.take_pong()
    }
}

#[derive(Clone)]
pub(super) struct AttachedInstanceOnly<F> {
    pub(super) factory: F,
    pub(super) attached: Arc<Mutex<String>>,
}

impl<F: ConnectionFactory> AttachedInstanceOnly<F> {
    fn check(&self, control: F::Control) -> Result<F::Control, TransportFailure> {
        if is_another_instance(&self.attached.lock(), &control.server_instance_id()) {
            Err(TransportFailure)
        } else {
            Ok(control)
        }
    }
}

impl<F: ConnectionFactory> ConnectionFactory for AttachedInstanceOnly<F> {
    type Control = F::Control;

    fn connect(
        &mut self,
        control_url: &str,
        token: &str,
        requested_scopes: noa_ipc::ScopeSet,
    ) -> Result<Self::Control, TransportFailure> {
        let control = self.factory.connect(control_url, token, requested_scopes)?;
        self.check(control)
    }

    fn connect_unix(
        &mut self,
        socket: &Path,
        token: &str,
        requested_scopes: noa_ipc::ScopeSet,
    ) -> Result<Self::Control, TransportFailure> {
        let control = self.factory.connect_unix(socket, token, requested_scopes)?;
        self.check(control)
    }
}
