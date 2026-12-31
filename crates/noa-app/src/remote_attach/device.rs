use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use crossbeam_channel::Sender;
use noa_remote::device::DeviceName;

use super::{
    ConnectionFactory, RemoteConnectionCredentials, RemoteEndpoint, RemoteToken, TransportFailure,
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

pub(crate) struct LinkAccess {
    pub(crate) socket: PathBuf,
    pub(crate) token: RemoteToken,
}

pub(crate) trait DeviceLink: Send + Sync + 'static {
    fn access_if_up(&self) -> Option<LinkAccess>;

    fn wake_on_change(&self, wake: Sender<()>);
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
                access,
                pane_id: *pane_id,
            }),
        }
    }

    pub(super) fn wake_on_change(&self, wake: &Sender<()>) {
        if let Self::Device { link, .. } = self {
            link.wake_on_change(wake.clone());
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

pub(super) enum RemoteRoute {
    Address(RemoteConnectionCredentials),
    Device {
        device: DeviceName,
        access: LinkAccess,
        pane_id: u64,
    },
}

impl RemoteRoute {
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
