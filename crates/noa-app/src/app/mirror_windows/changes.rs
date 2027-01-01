//! What a person changes in a mirror window is ordered from its host and
//! shown when the layout of the host says so
//! (`docs/specs/remote-control.md` §5.1, §5.3).

use noa_ipc::WireId;
use noa_ipc::layout::{FloatAction as HostFloatAction, PaneSide, SplitChild};

use super::*;
use crate::commands::{HostChange, MirrorRoute};
use crate::mirror::tab_panes;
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
    SwapPanes { target: HostPaneId },
}

impl HostOrder {
    pub(super) const fn for_drop(target: HostPaneId, zone: PaneZone) -> Self {
        match zone {
            PaneZone::Center => Self::SwapPanes { target },
            PaneZone::Edge(edge) => Self::MovePane { target, edge },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Asked {
    Close(CloseTarget),
    Ratio {
        tab: HostTabId,
    },
    TabToNewWindow {
        tab: HostTabId,
    },
    Float {
        window: HostWindowId,
        tab: HostTabId,
        float: HostPaneId,
        action: FloatAction,
    },
    Other {
        tab: HostTabId,
    },
}

pub(super) struct Answer {
    pub(super) asked: Asked,
    pub(super) result: Result<LayoutApplied, ApplyError>,
}

pub(super) type SendToHost = Box<dyn Fn(&str, ApplyLayoutParams, Asked)>;

pub(super) fn orders_over(
    sync: MirrorSync,
    tell: impl Fn(Answer) + Clone + Send + 'static,
) -> SendToHost {
    Box::new(move |instance, params, asked| {
        let tell = tell.clone();
        sync.apply(
            instance,
            params.window_group_id.0,
            params.expected_revision,
            params.change,
            Box::new(move |result| tell(Answer { asked, result })),
        );
    })
}

#[derive(Default)]
pub(super) struct OnTheWay {
    panes: Vec<HostPaneId>,
    tabs: Vec<HostTabId>,
    to_focus: Vec<ToFocus>,
}

enum ToFocus {
    NewPane(HostPaneId),
    AfterFloat {
        window: HostWindowId,
        revision: u64,
        float: HostPaneId,
        action: FloatAction,
    },
}

enum Wish {
    Ratio(SplitRatio),
    Step {
        focused: PaneId,
        direction: Direction,
    },
}

impl Wish {
    fn ratio_in(&self, tree: &SplitTree) -> Option<SplitRatio> {
        match self {
            Self::Ratio(ratio) => Some(ratio.clone()),
            Self::Step { focused, direction } => {
                stepped_split_ratio(tree, *focused, *direction, SPLIT_RESIZE_STEP_PX)
            }
        }
    }
}

struct TabWish {
    tab: HostTabId,
    wish: Wish,
}

struct Divider {
    tab: HostTabId,
    ratio: SplitRatio,
}

struct SentRatio {
    window: HostWindowId,
    at: Instant,
    answered_revision: Option<u64>,
}

#[derive(Default)]
pub(super) struct Dividers {
    waiting: VecDeque<TabWish>,
    sent: Option<SentRatio>,
}

impl Dividers {
    fn forget(&mut self, tab: HostTabId) {
        self.waiting.retain(|waiting| waiting.tab != tab);
    }

    pub(super) fn forget_ratios(&mut self, tab: HostTabId) {
        self.waiting
            .retain(|waiting| waiting.tab != tab || matches!(waiting.wish, Wish::Step { .. }));
    }

    fn next_in(&mut self, tree_of: impl Fn(HostTabId) -> Option<SplitTree>) -> Option<Divider> {
        while let Some(TabWish { tab, wish }) = self.waiting.pop_front() {
            let Some(mut tree) = tree_of(tab) else {
                continue;
            };
            let Some(mut ratio) = wish.ratio_in(&tree) else {
                continue;
            };
            ratio.apply_to(&mut tree);
            while let Some(later) = self
                .waiting
                .front()
                .filter(|later| later.tab == tab)
                .and_then(|later| later.wish.ratio_in(&tree))
                .filter(|later| later.path == ratio.path)
            {
                ratio = later;
                ratio.apply_to(&mut tree);
                self.waiting.pop_front();
            }
            return Some(Divider { tab, ratio });
        }
        None
    }
}

impl MirroredDevice {
    pub(in crate::app) fn order(&mut self, tab: WindowId, pane: HostPaneId, order: HostOrder) {
        let Some((window, id)) = self.host_place(tab) else {
            return;
        };
        let from_pane_id = pane.into();
        let window_id = id.into();
        let asked = match order {
            HostOrder::MoveTabToNewWindow => {
                self.on_the_way.tabs.push(id);
                Asked::TabToNewWindow { tab: id }
            }
            HostOrder::Float(action) => Asked::Float {
                window,
                tab: id,
                float: pane,
                action,
            },
            _ => Asked::Other { tab: id },
        };
        let change = match order {
            HostOrder::NewTab => LayoutChange::NewTab { from_pane_id },
            HostOrder::NewWindow => LayoutChange::NewWindow { from_pane_id },
            HostOrder::Split(direction) => {
                self.dividers.forget(id);
                LayoutChange::Split {
                    from_pane_id,
                    side: pane_side(direction),
                }
            }
            HostOrder::EqualizeSplits => {
                self.dividers.forget(id);
                LayoutChange::Equalize { window_id }
            }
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
            HostOrder::MovePane { target, edge } => {
                for changed in self.host_tab_of(target).into_iter().chain([id]) {
                    self.dividers.forget(changed);
                }
                LayoutChange::MovePane {
                    pane_id: from_pane_id,
                    target_pane_id: target.into(),
                    edge: pane_side(edge),
                }
            }
            HostOrder::SwapPanes { target } => {
                self.dividers.forget(id);
                LayoutChange::SwapPanes {
                    pane_id: from_pane_id,
                    target_pane_id: target.into(),
                }
            }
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
            self.dividers.waiting.retain(|earlier| {
                let is_same_divider = matches!(
                    &earlier.wish,
                    Wish::Ratio(earlier) if earlier.path == ratio.path
                );
                earlier.tab != tab || !is_same_divider
            });
            let wish = Wish::Ratio(ratio);
            self.dividers.waiting.push_back(TabWish { tab, wish });
        }
    }

    pub(super) fn step_ratio(&mut self, tab: WindowId, focused: PaneId, direction: Direction) {
        if let Some((_, tab)) = self.host_place(tab) {
            let wish = Wish::Step { focused, direction };
            self.dividers.waiting.push_back(TabWish { tab, wish });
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
                return (!self.dividers.waiting.is_empty()).then_some(next);
            }
        }
        let tabs = &self.tabs;
        let tree_of = |tab| Some(tabs.get(&tab)?.shape.panes.tree.clone());
        while let Some(Divider { tab, ratio }) = self.dividers.next_in(tree_of) {
            let path: Vec<SplitChild> = ratio.path.iter().map(split_child).collect();
            if let Some(params) = self.mirror.divider_change(tab, &path, ratio.ratio) {
                self.dividers.sent = Some(SentRatio {
                    window: params.window_group_id.0,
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
        sent.answered_revision
            .is_some_and(|answered| self.shows_revision(sent.window, answered))
    }

    fn shows_revision(&self, window: HostWindowId, revision: u64) -> bool {
        self.mirror
            .windows()
            .find(|shown| shown.window_group_id.0 == window)
            .is_none_or(|shown| shown.revision >= revision)
    }

    pub(super) fn answered(&mut self, answer: Answer, desk: &mut impl Desk) -> Option<AfterAClose> {
        let Answer { asked, result } = answer;
        let tab = match asked {
            Asked::Close(target) => return self.hear_close_answer(target, result, desk),
            Asked::Ratio { tab }
            | Asked::TabToNewWindow { tab }
            | Asked::Float { tab, .. }
            | Asked::Other { tab } => tab,
        };
        if result.is_err() {
            self.dividers.forget(tab);
        }
        if let Asked::Ratio { .. } = asked {
            let answered_revision = match &result {
                Ok(applied) => Some(applied.revision),
                Err(ApplyError::Stale { current }) => Some(*current),
                Err(_) => None,
            };
            match (&mut self.dividers.sent, answered_revision) {
                (Some(sent), Some(_)) => sent.answered_revision = answered_revision,
                (sent, _) => *sent = None,
            }
            if result.is_err()
                && let Some(here) = self.tabs.get(&tab)
            {
                desk.stop_divider_drag(here.tab);
            }
        }
        let applied = match result {
            Ok(applied) => applied,
            Err(error) => {
                if let Asked::TabToNewWindow { .. } = asked {
                    let tabs = &mut self.on_the_way.tabs;
                    if let Some(at) = tabs.iter().position(|waiting| *waiting == tab) {
                        tabs.remove(at);
                    }
                }
                return said_of(&self.device, error).map(AfterAClose::Tell);
            }
        };
        let made = applied.pane_id.map(|WireId(pane)| pane);
        let to_focus = match asked {
            Asked::Float {
                window,
                float,
                action,
                ..
            } => Some(ToFocus::AfterFloat {
                window,
                revision: applied.revision,
                float: made.unwrap_or(float),
                action,
            }),
            _ => made.map(ToFocus::NewPane),
        };
        if made.is_some() {
            self.on_the_way.to_focus.clear();
        }
        self.on_the_way.to_focus.extend(to_focus);
        let Some(pane) = made else {
            self.focus_the_ordered_pane(desk);
            return None;
        };
        if self.mirror.local_pane(pane).is_none() {
            self.on_the_way.panes.push(pane);
        }
        let waiting = std::mem::take(&mut self.not_chosen).into_values().collect();
        let chosen = self.keep_the_chosen(waiting);
        let refused = (!chosen.is_empty())
            .then(|| self.mirror.receive(chosen, &[]))
            .and_then(|changes| self.show(changes, desk));
        self.focus_the_ordered_pane(desk);
        refused.map(AfterAClose::Tell)
    }

    pub(super) fn choose_windows_with_what_was_ordered(&mut self, windows: &[WindowLayout]) {
        let OnTheWay { panes, tabs, .. } = &mut self.on_the_way;
        for window in windows {
            let panes_here: Vec<HostPaneId> = window.tabs.iter().flat_map(tab_panes).collect();
            let has_tab = |id: &HostTabId| window.tabs.iter().any(|tab| tab.window_id.0 == *id);
            let was_ordered =
                panes.iter().any(|pane| panes_here.contains(pane)) || tabs.iter().any(has_tab);
            let is_new_here = match &mut self.chosen {
                Chosen::All => true,
                Chosen::Only(chosen) => was_ordered && chosen.insert(window.window_group_id.0),
            };
            panes.retain(|pane| !panes_here.contains(pane));
            if is_new_here {
                tabs.retain(|tab| !has_tab(tab));
            }
        }
    }

    pub(super) fn focus_the_ordered_pane(&mut self, desk: &mut impl Desk) {
        for waiting in std::mem::take(&mut self.on_the_way.to_focus) {
            match waiting {
                ToFocus::NewPane(pane) => match self.place_here(pane) {
                    Some((tab, pane)) => desk.focus_ordered_pane(tab, pane),
                    None => self.on_the_way.to_focus.push(waiting),
                },
                ToFocus::AfterFloat {
                    window,
                    revision,
                    float,
                    action,
                } => {
                    if !self.shows_revision(window, revision) {
                        self.on_the_way.to_focus.push(waiting);
                    } else if let Some((tab, float)) = self.place_here(float) {
                        desk.focus_after_float(tab, float, action);
                    }
                }
            }
        }
    }

    fn place_here(&self, pane: HostPaneId) -> Option<(WindowId, PaneId)> {
        let local = self.mirror.local_pane(pane)?;
        Some((*self.tab_of_pane.get(&local)?, local))
    }

    pub(super) fn forget_orders(&mut self) {
        self.on_the_way = OnTheWay::default();
        self.dividers = Dividers::default();
    }

    fn host_tab_of(&self, pane: HostPaneId) -> Option<HostTabId> {
        let mut tabs = self.mirror.windows().flat_map(|window| &window.tabs);
        let tab = tabs.find(|tab| tab_panes(tab).contains(&pane))?;
        Some(tab.window_id.0)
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
            send(&self.instance, params, asked);
        }
    }
}

fn said_of(device: &DeviceName, error: ApplyError) -> Option<String> {
    match error {
        ApplyError::Stale { .. } | ApplyError::HostStartedAgain => Some(format!(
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
        ApplyError::LastPane | ApplyError::ProgramsRunning { .. } => {
            Some(format!("{device} refused the change."))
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

pub(super) fn focus_after_float(
    action: FloatAction,
    float: PaneId,
    floats: &FloatSet,
    focused: PaneId,
    split_focus: PaneId,
) -> Option<PaneId> {
    let now = floats.get(float)?.state;
    match action {
        FloatAction::New
        | FloatAction::ToggleFocus
        | FloatAction::FocusNext
        | FloatAction::FocusPrevious
        | FloatAction::ToggleCollapse
        | FloatAction::ToggleMaximize => {
            HostFocus::Follows.after_float_toggle(float, now, focused, false, split_focus)
        }
        FloatAction::CycleAnchor => None,
    }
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
        zone: PaneZone,
    ) -> bool {
        if self.mirror_device(from) != self.mirror_device(to) {
            return self.refuse_in_mirror(from) || self.refuse_in_mirror(to);
        }
        match self.host_pane(to, target) {
            Some(target) => {
                self.order_from_host(from, Some(pane), HostOrder::for_drop(target, zone))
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
