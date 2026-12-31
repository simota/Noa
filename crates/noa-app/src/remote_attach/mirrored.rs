//! A pane of a mirror window: its size comes from the layout of the host, and
//! a lease that another device holds is taken over only when a person says so
//! (`docs/specs/remote-control.md` §5.2).

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use noa_core::GridSize;
use noa_grid::Terminal;
use noa_remote::device::DeviceName;
use parking_lot::{Condvar, Mutex};

use super::{
    AttachFailure, ConnectionFactory, ControlTransport, RemoteScrollbackSnapshot, TransportFailure,
};

const HOST_SAYS_THE_NEW_SIZE_WITHIN: Duration = Duration::from_millis(300);

#[derive(Default)]
pub(crate) struct MirroredPane {
    this_device: Option<DeviceName>,
    host_size: Mutex<Option<GridSize>>,
    host_size_changed: Condvar,
    lease: Mutex<Lease>,
}

#[derive(Default)]
struct Lease {
    takes_over: bool,
    found_held_by: Option<Holder>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Holder(pub(crate) Option<DeviceName>);

impl std::fmt::Display for Holder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.0 {
            Some(device) => device.fmt(f),
            None => f.write_str("another device"),
        }
    }
}

impl Holder {
    pub(super) fn show_in(&self, terminal: &Mutex<Terminal>) {
        let name = match &self.0 {
            Some(device) => device.to_string(),
            None => "Another device".to_owned(),
        };
        let notice = format!("\x1bc{name} has this pane.\r\nPress a key to take it over.\r\n");
        noa_vt::Stream::new().feed(notice.as_bytes(), &mut *terminal.lock());
    }
}

impl MirroredPane {
    pub(crate) fn new(this_device: Option<DeviceName>) -> Self {
        Self {
            this_device,
            ..Self::default()
        }
    }

    pub(crate) fn host_size(&self) -> Option<GridSize> {
        *self.host_size.lock()
    }

    pub(crate) fn set_host_size(&self, size: Option<GridSize>) {
        *self.host_size.lock() = size;
        self.host_size_changed.notify_all();
    }

    pub(super) fn take_over_next(&self) {
        self.lease.lock().takes_over = true;
    }

    pub(super) fn take_holder(&self) -> Option<Holder> {
        self.lease.lock().found_held_by.take()
    }

    fn wait_for_the_host_to_say(&self, sent: GridSize) {
        let mut size = self.host_size.lock();
        self.host_size_changed.wait_while_for(
            &mut size,
            |size| size.is_some_and(|size| size != sent),
            HOST_SAYS_THE_NEW_SIZE_WITHIN,
        );
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ReserveFailure {
    Transport,
    Held {
        by: Option<String>,
        can_take_over: bool,
    },
}

impl From<TransportFailure> for ReserveFailure {
    fn from(_: TransportFailure) -> Self {
        Self::Transport
    }
}

impl From<noa_ipc::ClientError> for ReserveFailure {
    fn from(error: noa_ipc::ClientError) -> Self {
        match error {
            noa_ipc::ClientError::AttachHeld {
                holder,
                can_take_over,
            } => Self::Held {
                by: holder,
                can_take_over,
            },
            _ => Self::Transport,
        }
    }
}

#[derive(Clone)]
pub(super) struct AsMirrored<F> {
    pub(super) factory: F,
    pub(super) pane: Option<Arc<MirroredPane>>,
}

pub(super) struct MirroredControl<C> {
    control: C,
    pane: Option<Arc<MirroredPane>>,
}

impl<F: ConnectionFactory> ConnectionFactory for AsMirrored<F> {
    type Control = MirroredControl<F::Control>;

    fn connect(
        &mut self,
        control_url: &str,
        token: &str,
        requested_scopes: noa_ipc::ScopeSet,
    ) -> Result<Self::Control, TransportFailure> {
        let control = self.factory.connect(control_url, token, requested_scopes)?;
        Ok(MirroredControl {
            control,
            pane: self.pane.clone(),
        })
    }

    fn connect_unix(
        &mut self,
        socket: &Path,
        token: &str,
        requested_scopes: noa_ipc::ScopeSet,
    ) -> Result<Self::Control, TransportFailure> {
        let control = self.factory.connect_unix(socket, token, requested_scopes)?;
        Ok(MirroredControl {
            control,
            pane: self.pane.clone(),
        })
    }
}

impl<C: ControlTransport> ControlTransport for MirroredControl<C> {
    type Attach = C::Attach;
    type Reservation = C::Reservation;

    fn granted_scopes(&self) -> noa_ipc::ScopeSet {
        self.control.granted_scopes()
    }

    fn server_instance_id(&self) -> String {
        self.control.server_instance_id()
    }

    fn reserve_attach(&mut self, pane_id: u64) -> Result<Self::Reservation, TransportFailure> {
        let Some(pane) = &self.pane else {
            return self.control.reserve_attach(pane_id);
        };
        let takes_over = std::mem::take(&mut pane.lease.lock().takes_over);
        match self.control.reserve(pane_id, takes_over) {
            Ok(reservation) => Ok(reservation),
            Err(ReserveFailure::Held {
                by,
                can_take_over: true,
            }) => {
                let holder = Holder(by.and_then(|name| name.parse().ok()));
                if holder.0.is_some() && holder.0 == pane.this_device {
                    return self
                        .control
                        .reserve(pane_id, true)
                        .map_err(|_| TransportFailure);
                }
                pane.lease.lock().found_held_by = Some(holder);
                Err(TransportFailure)
            }
            Err(_) => Err(TransportFailure),
        }
    }

    fn open_reserved_attach(
        &mut self,
        pane_id: u64,
        reservation: &Self::Reservation,
    ) -> Result<Self::Attach, AttachFailure> {
        self.control.open_reserved_attach(pane_id, reservation)
    }

    fn detach(&mut self, pane_id: u64) -> Result<(), TransportFailure> {
        self.control.detach(pane_id)
    }

    fn resize_pane(&mut self, pane_id: u64, size: GridSize) -> Result<(), AttachFailure> {
        self.control.resize_pane(pane_id, size)?;
        if let Some(pane) = &self.pane {
            pane.wait_for_the_host_to_say(size);
        }
        Ok(())
    }

    fn size_after_resize(&self, sent: GridSize) -> GridSize {
        let host_size = self.pane.as_ref().and_then(|pane| pane.host_size());
        host_size.unwrap_or(sent)
    }

    fn get_scrollback(
        &mut self,
        pane_id: u64,
    ) -> Result<RemoteScrollbackSnapshot, TransportFailure> {
        self.control.get_scrollback(pane_id)
    }
}
