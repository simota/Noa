//! A pane of a mirror window: its size comes from the layout of the host, and
//! a lease that another device holds is taken over only when a person says so
//! (`docs/specs/remote-control.md` §5.2).

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use noa_core::GridSize;
use noa_grid::Terminal;
use noa_ipc::Waker;
use noa_remote::device::DeviceName;
use parking_lot::{Condvar, Mutex};

use super::{
    AttachFailure, ConnectionFactory, ControlTransport, DeviceLink, RemoteScrollbackSnapshot,
    TransportFailure,
};

const HOST_SAYS_THE_NEW_SIZE_WITHIN: Duration = Duration::from_millis(300);

#[derive(Default)]
pub(crate) struct MirroredPane {
    this_device: Option<DeviceName>,
    host_size: Mutex<Option<GridSize>>,
    host_size_changed: Condvar,
    has_a_new_size: AtomicBool,
    lease: Mutex<Lease>,
    colors: Mutex<Option<Arc<noa_ipc::PaneColors>>>,
    is_operated_here: AtomicBool,
    host_hands_asks_over: AtomicBool,
    sleeper: Mutex<Weak<Waker>>,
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

    pub(crate) fn set_colors(&self, colors: Arc<noa_ipc::PaneColors>) {
        *self.colors.lock() = Some(colors);
        self.wake();
    }

    pub(super) fn wake_on_news(&self, sleeper: &Arc<Waker>) {
        *self.sleeper.lock() = Arc::downgrade(sleeper);
    }

    fn wake(&self) {
        if let Some(sleeper) = self.sleeper.lock().upgrade() {
            sleeper.wake();
        }
    }

    pub(crate) fn resize_as_the_host_did(&self, terminal: &Mutex<Terminal>, size: GridSize) {
        let mut terminal = terminal.lock();
        terminal.resize(size);
        self.has_a_new_size.store(true, Ordering::Release);
        drop(terminal);
        self.wake();
    }

    pub(crate) fn takes_a_new_size(&self) -> bool {
        self.has_a_new_size.swap(false, Ordering::AcqRel)
    }

    pub(crate) fn set_operated_here(&self, is_operated_here: bool) {
        self.is_operated_here
            .store(is_operated_here, Ordering::Release);
    }

    pub(crate) fn serves_asks(&self) -> bool {
        self.is_operated_here.load(Ordering::Acquire)
            && self.host_hands_asks_over.load(Ordering::Acquire)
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

#[derive(Default)]
pub struct PanesHere(Mutex<HashMap<u64, Vec<Weak<PaneUse>>>>);

#[derive(Default)]
pub(super) struct PaneUse {
    has_the_lease: AtomicBool,
}

enum OtherUse {
    None,
    AsksForTheLease,
    HasTheLease,
}

impl PanesHere {
    pub(super) fn begin(&self, pane_id: u64) -> Arc<PaneUse> {
        let begun = Arc::<PaneUse>::default();
        let mut panes = self.0.lock();
        panes.retain(|_, uses| {
            uses.retain(|used| used.strong_count() > 0);
            !uses.is_empty()
        });
        panes
            .entry(pane_id)
            .or_default()
            .push(Arc::downgrade(&begun));
        begun
    }

    fn other_use(&self, pane_id: u64, mine: &Arc<PaneUse>) -> OtherUse {
        let panes = self.0.lock();
        let uses = panes.get(&pane_id).into_iter().flatten();
        let others = uses.filter_map(Weak::upgrade);
        let others = others.filter(|used| !Arc::ptr_eq(used, mine));
        others.fold(OtherUse::None, |found, other| {
            if other.has_the_lease.load(Ordering::Acquire) {
                OtherUse::HasTheLease
            } else if matches!(found, OtherUse::None) {
                OtherUse::AsksForTheLease
            } else {
                found
            }
        })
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
    pub(super) link: Option<Arc<dyn DeviceLink>>,
}

impl<F> AsMirrored<F> {
    fn control<C>(&self, control: C) -> MirroredControl<C> {
        MirroredControl {
            control,
            pane: self.pane.clone(),
            link: self.link.clone(),
            pane_use: Arc::default(),
            told_colors: None,
        }
    }
}

pub(super) struct MirroredControl<C> {
    control: C,
    pane: Option<Arc<MirroredPane>>,
    link: Option<Arc<dyn DeviceLink>>,
    pane_use: Arc<PaneUse>,
    told_colors: Option<Arc<noa_ipc::PaneColors>>,
}

impl<C: ControlTransport> MirroredControl<C> {
    fn reserve_here(
        &mut self,
        pane_id: u64,
        takes_over: bool,
    ) -> Result<C::Reservation, ReserveFailure> {
        if self.link.is_some() {
            self.control.reserve_with_history(pane_id, takes_over)
        } else {
            self.control.reserve(pane_id, takes_over)
        }
    }

    fn reserve_for_mirror(
        &mut self,
        pane: &MirroredPane,
        pane_id: u64,
    ) -> Result<C::Reservation, TransportFailure> {
        let takes_over = std::mem::take(&mut pane.lease.lock().takes_over);
        let holder = match self.reserve_here(pane_id, takes_over) {
            Ok(reservation) => return Ok(reservation),
            Err(ReserveFailure::Held {
                by,
                can_take_over: true,
            }) => Holder(by.and_then(|name| name.parse().ok())),
            Err(_) => return Err(TransportFailure),
        };
        if holder.0.is_some() && holder.0 == pane.this_device {
            let other_use = self.link.as_ref().map_or(OtherUse::None, |link| {
                link.panes_here().other_use(pane_id, &self.pane_use)
            });
            match other_use {
                OtherUse::None => {
                    return self
                        .reserve_here(pane_id, true)
                        .map_err(|_| TransportFailure);
                }
                OtherUse::AsksForTheLease => return Err(TransportFailure),
                OtherUse::HasTheLease => {}
            }
        }
        pane.lease.lock().found_held_by = Some(holder);
        Err(TransportFailure)
    }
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
        Ok(self.control(control))
    }

    fn connect_unix(
        &mut self,
        socket: &Path,
        token: &str,
        requested_scopes: noa_ipc::ScopeSet,
    ) -> Result<Self::Control, TransportFailure> {
        let control = self.factory.connect_unix(socket, token, requested_scopes)?;
        Ok(self.control(control))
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
        if let Some(link) = &self.link {
            self.pane_use = link.panes_here().begin(pane_id);
        }
        if let Some(pane) = &self.pane {
            pane.host_hands_asks_over.store(false, Ordering::Release);
            pane.has_a_new_size.store(false, Ordering::Release);
        }
        let reservation = match self.pane.clone() {
            Some(pane) => self.reserve_for_mirror(&pane, pane_id),
            None => self
                .reserve_here(pane_id, false)
                .map_err(|_| TransportFailure),
        }?;
        self.pane_use.has_the_lease.store(true, Ordering::Release);
        Ok(reservation)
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

    fn tell_colors(&mut self, pane_id: u64) -> Result<(), AttachFailure> {
        let Some(pane) = &self.pane else {
            return Ok(());
        };
        let colors = pane.colors.lock().clone();
        let news = colors.filter(|now| {
            let told = self.told_colors.as_ref();
            told.is_none_or(|told| !Arc::ptr_eq(told, now))
        });
        if let Some(colors) = news {
            let is_handed_over = self.control.take_asks(pane_id, &colors)?;
            pane.host_hands_asks_over
                .store(is_handed_over, Ordering::Release);
            self.told_colors = Some(colors);
        }
        Ok(())
    }

    fn is_mirrored(&self) -> bool {
        self.pane.is_some()
    }

    fn serves_asks(&self) -> bool {
        self.pane.as_ref().is_some_and(|pane| pane.serves_asks())
    }

    fn size_after_resize(&self, sent: GridSize) -> GridSize {
        let host_size = self.pane.as_ref().and_then(|pane| pane.host_size());
        host_size.unwrap_or(sent)
    }

    fn takes_a_new_size(&self) -> bool {
        self.pane
            .as_ref()
            .is_some_and(|pane| pane.takes_a_new_size())
    }

    fn get_scrollback(
        &mut self,
        pane_id: u64,
    ) -> Result<RemoteScrollbackSnapshot, TransportFailure> {
        self.control.get_scrollback(pane_id)
    }
}
