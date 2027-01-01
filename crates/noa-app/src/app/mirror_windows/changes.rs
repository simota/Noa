//! What a person changes in a mirror window is ordered from its host and
//! shown when the layout of the host says so
//! (`docs/specs/remote-control.md` §5.1, §5.3).

use noa_ipc::layout::{FloatAction as HostFloatAction, PaneSide, SplitChild};
use noa_ipc::{ApplyLayoutParams, LayoutApplied, LayoutChange};

use super::*;
use crate::commands::{FloatAction, HostChange, MirrorRoute};
use crate::mirror::tab_panes;
use crate::mirror_sync::ApplyError;
use crate::split_tree::{ChildSide, SplitRatio, stepped_split_ratio};

const BETWEEN_TWO_RATIOS: Duration = Duration::from_millis(50);
const LONGEST_REASON_CHARS: usize = 160;

#[derive(Clone, Debug, PartialEq)]
pub(in crate::app) enum HostOrder {
    NewTab,
    NewWindow,
    Split(Direction),
    EqualizeSplits,
    MoveTab(isize),
    MoveTabToNewWindow,
    SetTitle(Option<String>),
    ToggleAutoApprove,
    Float(FloatAction),
    MovePane { target: HostPaneId, edge: Direction },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Asked {
    Ratio { tab: HostTabId },
    TabToNewWindow,
    Other,
}

pub(super) struct Answer {
    pub(super) asked: Asked,
    pub(super) result: Result<LayoutApplied, ApplyError>,
}

pub(super) type SendToHost = Box<dyn Fn(ApplyLayoutParams, Asked)>;

pub(super) fn orders_over(
    sync: MirrorSync,
    tell: impl Fn(Answer) + Clone + Send + 'static,
) -> SendToHost {
    Box::new(move |params, asked| {
        let tell = tell.clone();
        sync.apply(
            params.window_group_id.0,
            params.expected_revision,
            params.change,
            Box::new(move |result| tell(Answer { asked, result })),
        );
    })
}

#[derive(Default)]
pub(super) struct OnTheWay {
    pane: Option<HostPaneId>,
    tab: Option<HostTabId>,
}

impl OnTheWay {
    fn is_in(&self, window: &WindowLayout) -> bool {
        window.tabs.iter().any(|tab| {
            self.tab == Some(tab.window_id.0)
                || self.pane.is_some_and(|pane| tab_panes(tab).contains(&pane))
        })
    }
}

#[derive(Clone)]
struct Divider {
    tab: HostTabId,
    ratio: SplitRatio,
}

struct SentRatio {
    divider: Divider,
    window: HostWindowId,
    at: Instant,
    answered_revision: Option<u64>,
}

#[derive(Default)]
pub(super) struct Dividers {
    wanted: VecDeque<Divider>,
    sent: Option<SentRatio>,
}

impl Dividers {
    fn want(&mut self, divider: Divider) {
        self.wanted
            .retain(|wanted| wanted.tab != divider.tab || wanted.ratio.path != divider.ratio.path);
        self.wanted.push_back(divider);
    }

    pub(super) fn forget(&mut self, tab: HostTabId) {
        self.wanted.retain(|wanted| wanted.tab != tab);
    }
}

impl MirroredDevice {
    pub(in crate::app) fn order(&mut self, tab: WindowId, pane: HostPaneId, order: HostOrder) {
        let Some((window, id)) = self.host_place(tab) else {
            return;
        };
        let from_pane_id = pane.into();
        let window_id = id.into();
        let change = match order {
            HostOrder::NewTab => LayoutChange::NewTab { from_pane_id },
            HostOrder::NewWindow => LayoutChange::NewWindow { from_pane_id },
            HostOrder::Split(direction) => LayoutChange::Split {
                from_pane_id,
                side: pane_side(direction),
            },
            HostOrder::EqualizeSplits => LayoutChange::Equalize { window_id },
            HostOrder::MoveTab(amount) => LayoutChange::MoveTab {
                window_id,
                by: amount as i64,
            },
            HostOrder::MoveTabToNewWindow => LayoutChange::MoveTabToNewWindow { window_id },
            HostOrder::SetTitle(title) => LayoutChange::SetTitle { window_id, title },
            HostOrder::ToggleAutoApprove => LayoutChange::SetAutoApprove {
                window_id,
                on: !self.auto_approves(id),
            },
            HostOrder::Float(action) => LayoutChange::Float {
                pane_id: from_pane_id,
                action: host_float_action(action),
            },
            HostOrder::MovePane { target, edge } => LayoutChange::MovePane {
                pane_id: from_pane_id,
                target_pane_id: target.into(),
                edge: pane_side(edge),
            },
        };
        let asked = match change {
            LayoutChange::MoveTabToNewWindow { .. } => {
                self.on_the_way.tab = Some(id);
                Asked::TabToNewWindow
            }
            _ => Asked::Other,
        };
        let params = ApplyLayoutParams {
            window_group_id: window.into(),
            expected_revision: None,
            change,
        };
        self.send(params, asked);
    }

    pub(super) fn want_ratio(&mut self, tab: WindowId, ratio: SplitRatio) {
        if let Some((_, tab)) = self.host_place(tab) {
            self.dividers.want(Divider { tab, ratio });
        }
    }

    pub(super) fn step_ratio(&mut self, tab: WindowId, focused: PaneId, direction: Direction) {
        let Some((_, id)) = self.host_place(tab) else {
            return;
        };
        let mut tree = self.tabs[&id].shape.panes.tree.clone();
        let sent = self.dividers.sent.as_ref();
        let sent = sent.filter(|sent| !self.has_arrived(sent));
        let under_way = sent.map(|sent| &sent.divider);
        for divider in under_way.into_iter().chain(&self.dividers.wanted) {
            if divider.tab == id {
                divider.ratio.apply_to(&mut tree);
            }
        }
        if let Some(ratio) = stepped_split_ratio(&tree, focused, direction, SPLIT_RESIZE_STEP_PX) {
            self.dividers.want(Divider { tab: id, ratio });
        }
    }

    // docs/api/noa-server-protocol.md, noa.layout.apply: a `setRatio` that names
    // an older revision is refused, so the next one waits for the layout that the
    // one before it made.
    pub(super) fn send_due_ratio(&mut self, now: Instant) -> Option<Instant> {
        if let Some(sent) = &self.dividers.sent {
            if !self.has_arrived(sent) {
                return None;
            }
            let next = sent.at + BETWEEN_TWO_RATIOS;
            if now < next {
                return (!self.dividers.wanted.is_empty()).then_some(next);
            }
        }
        while let Some(divider) = self.dividers.wanted.pop_front() {
            let path: Vec<SplitChild> = divider.ratio.path.iter().map(split_child).collect();
            let tab = divider.tab;
            if let Some(params) = self.mirror.divider_change(tab, &path, divider.ratio.ratio) {
                self.dividers.sent = Some(SentRatio {
                    window: params.window_group_id.0,
                    divider,
                    at: now,
                    answered_revision: None,
                });
                self.send(params, Asked::Ratio { tab });
                break;
            }
        }
        None
    }

    fn has_arrived(&self, sent: &SentRatio) -> bool {
        sent.answered_revision.is_some_and(|answered| {
            self.mirror
                .windows()
                .find(|window| window.window_group_id.0 == sent.window)
                .is_none_or(|window| window.revision >= answered)
        })
    }

    pub(super) fn answered(&mut self, answer: Answer, desk: &mut impl Desk) -> Option<String> {
        let Answer { asked, result } = answer;
        if let Asked::Ratio { tab } = asked {
            let answered_revision = match &result {
                Ok(applied) => Some(applied.revision),
                Err(ApplyError::Stale { current }) => Some(*current),
                Err(_) => None,
            };
            match (&mut self.dividers.sent, answered_revision) {
                (Some(sent), Some(_)) => sent.answered_revision = answered_revision,
                (sent, _) => *sent = None,
            }
            if result.is_err() {
                self.dividers.wanted.clear();
                if let Some(here) = self.tabs.get(&tab) {
                    desk.stop_divider_drag(here.tab);
                }
            }
        }
        let applied = match result {
            Ok(applied) => applied,
            Err(error) => {
                if asked == Asked::TabToNewWindow {
                    self.on_the_way.tab = None;
                }
                return said_of(&self.device, error);
            }
        };
        let pane = applied.pane_id?;
        self.on_the_way.pane = Some(pane.0);
        let waiting = std::mem::take(&mut self.not_chosen).into_values().collect();
        let chosen = self.keep_the_chosen(waiting);
        let refused = (!chosen.is_empty())
            .then(|| self.mirror.receive(chosen, &[]))
            .and_then(|changes| self.show(changes, desk));
        self.focus_the_ordered_pane(desk);
        refused
    }

    pub(super) fn choose_windows_with_what_was_ordered(&mut self, windows: &[WindowLayout]) {
        let Chosen::Only(chosen) = &mut self.chosen else {
            return;
        };
        for window in windows {
            if self.on_the_way.is_in(window) && chosen.insert(window.window_group_id.0) {
                self.on_the_way.tab = None;
            }
        }
    }

    pub(super) fn focus_the_ordered_pane(&mut self, desk: &mut impl Desk) {
        let here = self.on_the_way.pane.and_then(|pane| {
            let local = self.mirror.local_pane(pane)?;
            Some((*self.tab_of_pane.get(&local)?, local))
        });
        if let Some((tab, pane)) = here {
            self.on_the_way.pane = None;
            desk.focus_ordered_pane(tab, pane);
        }
    }

    pub(super) fn expect_no_answer(&mut self) {
        self.on_the_way = OnTheWay::default();
        self.dividers.sent = None;
    }

    pub(super) fn forget_orders(&mut self) {
        self.on_the_way = OnTheWay::default();
        self.dividers = Dividers::default();
    }

    fn host_place(&self, tab: WindowId) -> Option<(HostWindowId, HostTabId)> {
        let (id, _) = self.tabs.iter().find(|(_, here)| here.tab == tab)?;
        let (window, _) = self.windows.iter().find(|(_, tabs)| tabs.contains(id))?;
        Some((*window, *id))
    }

    fn auto_approves(&self, tab: HostTabId) -> bool {
        self.auto_approvals()
            .into_iter()
            .any(|(id, on)| id == tab && on)
    }

    pub(super) fn auto_approvals(&self) -> Vec<(HostTabId, bool)> {
        self.mirror
            .windows()
            .flat_map(|window| {
                let id = window.window_group_id.0;
                window.tabs.iter().filter(move |tab| {
                    let tabs_here = self.windows.get(&id);
                    tabs_here.is_some_and(|tabs| tabs.contains(&tab.window_id.0))
                })
            })
            .map(|tab| (tab.window_id.0, tab.auto_approve))
            .collect()
    }

    pub(super) fn send(&self, params: ApplyLayoutParams, asked: Asked) {
        if let Some(send) = &self.send_to_host {
            send(params, asked);
        }
    }
}

fn said_of(device: &DeviceName, error: ApplyError) -> Option<String> {
    match error {
        ApplyError::Stale { .. } => Some(format!(
            "The windows of {device} changed meanwhile, so nothing was done. Try again."
        )),
        ApplyError::Refused { message } => {
            let reason: String = message
                .chars()
                .map(|char| if char.is_control() { ' ' } else { char })
                .take(LONGEST_REASON_CHARS)
                .collect();
            Some(format!("{device} refused the change: {reason}"))
        }
        ApplyError::Away => Some(format!("{device} is away. Nothing was changed.")),
        ApplyError::Unknown => Some(format!(
            "{device} did not answer. The change may or may not have been made."
        )),
        ApplyError::Superseded => None,
    }
}

pub(super) fn ordered_pane_takes_the_keyboard(
    focused_on: Option<&DeviceName>,
    an_overlay_has_it: bool,
    device: &DeviceName,
) -> bool {
    focused_on == Some(device) && !an_overlay_has_it
}

const fn pane_side(direction: Direction) -> PaneSide {
    match direction {
        Direction::Left => PaneSide::Left,
        Direction::Right => PaneSide::Right,
        Direction::Up => PaneSide::Up,
        Direction::Down => PaneSide::Down,
    }
}

const fn split_child(side: &ChildSide) -> SplitChild {
    match side {
        ChildSide::First => SplitChild::First,
        ChildSide::Second => SplitChild::Second,
    }
}

const fn host_float_action(action: FloatAction) -> HostFloatAction {
    match action {
        FloatAction::New => HostFloatAction::New,
        FloatAction::ToggleFocus => HostFloatAction::ToggleFocus,
        FloatAction::FocusNext => HostFloatAction::FocusNext,
        FloatAction::FocusPrevious => HostFloatAction::FocusPrevious,
        FloatAction::ToggleCollapse => HostFloatAction::ToggleCollapse,
        FloatAction::ToggleMaximize => HostFloatAction::ToggleMaximize,
        FloatAction::CycleAnchor => HostFloatAction::CycleAnchor,
    }
}

impl App {
    pub(in crate::app) fn route_in_mirror(&mut self, command: AppCommand) -> bool {
        let Some(window_id) = self.focused else {
            return false;
        };
        let Some(device) = self.mirror_device(window_id) else {
            return false;
        };
        match command.mirror_route() {
            MirrorRoute::Viewer | MirrorRoute::Input | MirrorRoute::ClosePane => false,
            MirrorRoute::Unavailable(only_there) => {
                let text = only_there.said_of(device);
                self.show_error_toast(text);
                true
            }
            MirrorRoute::Host(change) => {
                self.change_on_host(window_id, change);
                true
            }
        }
    }

    fn change_on_host(&mut self, window_id: WindowId, change: HostChange) {
        let order = match change {
            HostChange::NewTab => HostOrder::NewTab,
            HostChange::NewWindow => HostOrder::NewWindow,
            HostChange::Split(direction) => HostOrder::Split(direction),
            HostChange::EqualizeSplits => HostOrder::EqualizeSplits,
            HostChange::MoveTab(amount) => HostOrder::MoveTab(amount),
            HostChange::MoveTabToNewWindow => HostOrder::MoveTabToNewWindow,
            HostChange::ToggleAutoApprove => HostOrder::ToggleAutoApprove,
            HostChange::Float(action) => return self.handle_float_action(window_id, action),
            HostChange::SetTabTitle => return self.open_tab_title_prompt(),
            HostChange::ResizeSplit(direction) => {
                if let Some(pane) = self.windows.get(&window_id).map(|state| state.focused_pane)
                    && let Some(device) = self.mirrored_device_mut(window_id)
                {
                    device.step_ratio(window_id, pane, direction);
                }
                return;
            }
        };
        self.order_from_host(window_id, None, order);
    }

    pub(in crate::app) fn order_from_host(
        &mut self,
        window_id: WindowId,
        pane: Option<PaneId>,
        order: HostOrder,
    ) -> bool {
        if self.mirror_device(window_id).is_none() {
            return false;
        }
        let pane = pane.or_else(|| Some(self.windows.get(&window_id)?.focused_pane));
        if let Some(pane) = pane.and_then(|pane| self.host_pane(window_id, pane))
            && let Some(device) = self.mirrored_device_mut(window_id)
        {
            device.order(window_id, pane, order);
        }
        true
    }

    pub(in crate::app) fn title_on_the_host(&self, window_id: WindowId) -> Option<String> {
        let mirror = self.windows.get(&window_id)?.mirror.as_ref()?;
        Some(mirror.title_on_the_host().to_owned())
    }

    pub(in crate::app) fn set_title_on_host(&mut self, window_id: WindowId, title: &str) -> bool {
        let title = (!title.is_empty()).then(|| title.to_owned());
        self.order_from_host(window_id, None, HostOrder::SetTitle(title))
    }

    pub(in crate::app) fn move_pane_on_host(
        &mut self,
        (from, pane): (WindowId, PaneId),
        (to, target): (WindowId, PaneId),
        edge: Direction,
    ) -> bool {
        if self.mirror_device(from) != self.mirror_device(to) {
            return self.refuse_in_mirror(from) || self.refuse_in_mirror(to);
        }
        match self.host_pane(to, target) {
            Some(target) => {
                self.order_from_host(from, Some(pane), HostOrder::MovePane { target, edge })
            }
            None => self.mirror_device(from).is_some(),
        }
    }

    pub(in crate::app) fn want_ratio_on_host(&mut self, window_id: WindowId, ratio: SplitRatio) {
        if let Some(device) = self.mirrored_device_mut(window_id) {
            device.want_ratio(window_id, ratio);
        }
    }

    pub(in crate::app) fn tick_mirror_dividers(&mut self) -> Option<Instant> {
        let now = Instant::now();
        self.mirrors
            .devices
            .values_mut()
            .filter_map(|device| device.send_due_ratio(now))
            .min()
    }

    fn host_pane(&self, window_id: WindowId, pane: PaneId) -> Option<HostPaneId> {
        let surface = self.windows.get(&window_id)?.surfaces.get(&pane)?;
        match &surface.transport {
            SurfaceTransport::Remote(remote) => Some(remote.identity.pane_id),
            SurfaceTransport::Local(_) => None,
        }
    }

    fn mirrored_device_mut(&mut self, window_id: WindowId) -> Option<&mut MirroredDevice> {
        let name = self.mirror_device(window_id)?.clone();
        self.mirrors.devices.get_mut(&name)
    }
}
