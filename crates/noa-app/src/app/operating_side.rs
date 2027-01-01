//! Which side operates a tab: the one that typed last
//! (`docs/specs/remote-control.md` §5.2, §6.2).

#[cfg(test)]
pub(super) mod tests;

use std::sync::Weak;

use noa_grid::AnswerColors;
use noa_ipc::IpcError;
use noa_remote::device::DeviceName;

use super::*;
use crate::ipc_bridge::IpcAttachPane;

#[derive(Clone, Debug)]
pub(crate) struct ViewerDevice {
    pub(crate) name: DeviceName,
    session: Weak<()>,
}

impl ViewerDevice {
    pub(crate) fn new(name: DeviceName, session: &Arc<()>) -> Self {
        Self {
            name,
            session: Arc::downgrade(session),
        }
    }

    pub(super) fn is_gone(&self) -> bool {
        self.session.strong_count() == 0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ViewerAct {
    Opened,
    Typed,
    TookOver,
    Wants(GridSize),
    TakesAsks(Arc<AnswerColors>),
}

pub(super) struct Hold {
    viewer: ViewerDevice,
    generation: u64,
    wants: Option<GridSize>,
    takes_asks: Option<Arc<AnswerColors>>,
}

struct Operator {
    device: DeviceName,
    settled: HashSet<PaneId>,
}

#[derive(Default)]
pub(super) struct OperatingSide {
    operator: Option<Operator>,
    holds: HashMap<PaneId, Hold>,
}

impl OperatingSide {
    pub(super) fn operator(&self) -> Option<&DeviceName> {
        self.operator.as_ref().map(|operator| &operator.device)
    }

    pub(super) fn asks_taken_on(&self, pane: PaneId) -> Option<&Arc<AnswerColors>> {
        let hold = self.holds.get(&pane)?;
        let operates = self.operator() == Some(&hold.viewer.name);
        hold.takes_asks.as_ref().filter(|_| operates)
    }

    pub(super) fn notice(&self) -> Option<String> {
        Some(format!("{} is operating this tab", self.operator()?))
    }

    pub(super) fn sizes(&mut self, places: &[(PaneId, GridSize)]) -> Vec<(PaneId, GridSize)> {
        let Some(Operator { device, settled }) = &mut self.operator else {
            return places.to_vec();
        };
        let wanted: HashMap<PaneId, GridSize> = self
            .holds
            .iter()
            .filter(|(_, hold)| hold.viewer.name == *device)
            .filter_map(|(pane, hold)| Some((*pane, hold.wants?)))
            .collect();
        let unsettled = places
            .iter()
            .copied()
            .filter(|(pane, _)| !wanted.contains_key(pane) && settled.insert(*pane));
        let mut sizes: Vec<_> = unsettled.collect();
        sizes.extend(wanted);
        sizes
    }

    fn hear(
        &mut self,
        pane: PaneId,
        viewer: &ViewerDevice,
        generation: u64,
        act: ViewerAct,
        panes: impl Iterator<Item = PaneId>,
    ) -> bool {
        let former = self.holds.remove(&pane);
        let (own, others): (Option<Hold>, Option<Hold>) = match former {
            Some(hold) if hold.viewer.name == viewer.name => (Some(hold), None),
            former => (None, former),
        };
        let mut hold = Hold {
            viewer: viewer.clone(),
            generation,
            wants: own.as_ref().and_then(|hold| hold.wants),
            takes_asks: own
                .filter(|hold| hold.generation == generation)
                .and_then(|hold| hold.takes_asks),
        };
        let begins = match &act {
            ViewerAct::Typed => true,
            ViewerAct::TookOver => others.is_some(),
            ViewerAct::Opened => false,
            ViewerAct::Wants(size) => {
                hold.wants = Some(*size);
                false
            }
            ViewerAct::TakesAsks(colors) => {
                hold.takes_asks = Some(Arc::clone(colors));
                false
            }
        };
        self.holds.insert(pane, hold);
        let let_go = others.is_some_and(|hold| self.let_go(pane, &hold));
        let begun = begins && self.hand_to(&viewer.name, panes);
        if begun && act == ViewerAct::TookOver {
            self.settle(pane);
        }
        self.end_without_a_hold() || let_go || begun
    }

    fn hand_to(&mut self, device: &DeviceName, panes: impl Iterator<Item = PaneId>) -> bool {
        if self.operator() == Some(device) {
            return false;
        }
        let settled = match self.operator.take() {
            None => panes.collect(),
            Some(former) => {
                let was_sized = |pane: &PaneId| {
                    self.holds.get(pane).is_some_and(|hold| {
                        hold.viewer.name == former.device && hold.wants.is_some()
                    })
                };
                let mut settled = former.settled;
                settled.retain(|pane| !was_sized(pane));
                settled
            }
        };
        self.operator = Some(Operator {
            device: device.clone(),
            settled,
        });
        true
    }

    fn settle(&mut self, pane: PaneId) {
        if let Some(operator) = &mut self.operator {
            operator.settled.insert(pane);
        }
    }

    fn let_go(&mut self, pane: PaneId, hold: &Hold) -> bool {
        match &mut self.operator {
            Some(operator) if operator.device == hold.viewer.name => {
                operator.settled.remove(&pane);
                true
            }
            _ => false,
        }
    }

    fn end_without_a_hold(&mut self) -> bool {
        let holds = &self.holds;
        self.operator
            .take_if(|operator| {
                holds
                    .values()
                    .all(|hold| hold.viewer.name != operator.device)
            })
            .is_some()
    }

    fn drop_holds(&mut self, is_over: impl Fn(PaneId, &Hold) -> bool) -> bool {
        let over: Vec<(PaneId, Hold)> = self
            .holds
            .extract_if(|pane, hold| is_over(*pane, hold))
            .collect();
        let mut let_go = false;
        for (pane, hold) in over {
            let_go |= self.let_go(pane, &hold);
        }
        self.end_without_a_hold() || let_go
    }

    pub(super) fn leave(&mut self, pane: PaneId, generation: u64) -> bool {
        self.drop_holds(|held, hold| held == pane && hold.generation <= generation)
    }

    pub(super) fn keep_live(&mut self, is_here: impl Fn(PaneId) -> bool) -> bool {
        if let Some(operator) = &mut self.operator {
            operator.settled.retain(|pane| is_here(*pane));
        }
        self.drop_holds(|pane, hold| !is_here(pane) || hold.viewer.is_gone())
    }

    fn take_back(&mut self) -> bool {
        self.operator.take().is_some()
    }

    pub(super) fn give_hold(&mut self, pane: PaneId) -> Option<Hold> {
        self.holds.remove(&pane)
    }

    pub(super) fn take_hold(&mut self, pane: PaneId, hold: Option<Hold>) {
        self.holds.extend(hold.map(|hold| (pane, hold)));
    }
}

pub(super) fn hear_viewer(
    side: &mut OperatingSide,
    surfaces: &mut HashMap<PaneId, Surface>,
    attach: &IpcAttachPane,
    pane: PaneId,
    (viewer, generation): (&ViewerDevice, u64),
    act: ViewerAct,
) -> Result<bool, IpcError> {
    attach.apply_to_terminal(generation, |_| ())?;
    if viewer.is_gone() {
        return Err(IpcError::PaneClosed);
    }
    let needs_places = side.hear(pane, viewer, generation, act, surfaces.keys().copied());
    if !needs_places {
        apply_pane_grid_resize(side, surfaces, &[]);
    }
    attach.note_heard(generation);
    Ok(needs_places)
}

impl App {
    pub(super) fn on_viewer_act(
        &mut self,
        pane: noa_ipc::PaneRef,
        viewer: &ViewerDevice,
        generation: u64,
        act: ViewerAct,
    ) -> Result<(), IpcError> {
        let (window_id, pane_id) = self.resolve_ipc_pane(pane)?;
        let attach = self.ipc_shared.lock().resolve_attach_pane(pane)?;
        let state = self
            .windows
            .get_mut(&window_id)
            .ok_or(IpcError::PaneClosed)?;
        let needs_places = hear_viewer(
            &mut state.operating_side,
            &mut state.surfaces,
            &attach,
            pane_id,
            (viewer, generation),
            act,
        )?;
        if needs_places {
            self.size_for_operating_side(window_id);
        } else {
            self.request_window_redraw(window_id);
        }
        Ok(())
    }

    pub(super) fn on_viewer_left(&mut self, pane: noa_ipc::PaneRef, generation: u64) {
        let Ok((window_id, pane_id)) = self.resolve_ipc_pane(pane) else {
            return;
        };
        let needs_places = self
            .windows
            .get_mut(&window_id)
            .is_some_and(|state| state.operating_side.leave(pane_id, generation));
        if needs_places {
            self.size_for_operating_side(window_id);
        }
    }

    pub(super) fn on_viewer_sessions_changed(&mut self) {
        let needs_places: Vec<WindowId> = self
            .windows
            .iter_mut()
            .filter_map(|(window_id, state)| {
                let surfaces = &state.surfaces;
                state
                    .operating_side
                    .keep_live(|pane| surfaces.contains_key(&pane))
                    .then_some(*window_id)
            })
            .collect();
        for window_id in needs_places {
            self.size_for_operating_side(window_id);
        }
    }

    pub(super) fn take_tab_back(&mut self, window_id: WindowId) -> bool {
        let took_back = self
            .windows
            .get_mut(&window_id)
            .is_some_and(|state| state.operating_side.take_back());
        if took_back {
            self.size_for_operating_side(window_id);
        }
        took_back
    }

    fn size_for_operating_side(&mut self, window_id: WindowId) {
        if let Some(state) = self.windows.get_mut(&window_id) {
            state.resize_throttle = crate::debounce::Throttle::new(RESIZE_REFLOW_THROTTLE_INTERVAL);
        }
        self.relayout_and_resize_window(window_id);
        self.publish_operators();
        self.update_focused_ime_cursor_area(window_id);
        self.request_window_redraw(window_id);
    }

    pub(super) fn publish_operators(&self) {
        let operators = self.windows.iter().filter_map(|(window_id, state)| {
            let operator = state.operating_side.operator()?;
            Some((u64::from(*window_id), operator.clone()))
        });
        self.ipc_shared.lock().operators = operators.collect();
    }
}
