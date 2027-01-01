//! The windows of other devices as ordinary windows
//! (`docs/specs/remote-control.md` §4.5, §5.1, §5.4).

mod changes;
mod panels;
#[cfg(test)]
mod tests;
pub(super) mod windowless;

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use noa_core::Rgb;
use noa_ipc::layout::{FloatState as HostFloatState, LayoutNode};
use noa_ipc::{ApplyLayoutParams, ClosingPane, LayoutApplied, LayoutChange, WindowLayout};
use noa_remote::device::DeviceName;

pub(super) use self::changes::HostOrder;
use self::changes::{
    Answer, Asked, Dividers, OnTheWay, SendToHost, focus_after_float,
    ordered_pane_takes_the_keyboard,
};
use super::remote_viewer::DeviceLease;
use super::*;
use crate::commands::FloatAction;
use crate::events::EventPort;
use crate::floating::{FloatSet, FloatState, HostFloat};
use crate::mirror::{
    Changes, ClosePlace, CloseTarget, DeviceMirror, HostPaneId, HostTabId, HostWindowId,
    MirrorFloat, RefusedWindow, Step, TabPanes,
};
use crate::mirror_sync::{ApplyError, HostPanel, MirrorEvent, MirrorSync};
use crate::remote_attach::{
    DeviceLink, Holder, ListedPane, MirroredPane, RemoteAttachState, RemotePaneIdentity,
    RemotePlace, RemoteTarget, ShownState,
};

const LARGEST_HOST_SIDE: u32 = 4096;
const LARGEST_HOST_GRID: u32 = 1024 * 1024;
const LONGEST_PROGRAM_NAME: usize = 32;
const NATIVE_TABS_OF_ONE_CLICK: Duration = Duration::from_millis(100);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Operator {
    ThisDevice,
    Host,
    Other(String),
}

impl Operator {
    fn of(operated_by: Option<&str>, this_device: Option<&DeviceName>) -> Self {
        match operated_by {
            None => Self::Host,
            Some(name) if this_device.is_some_and(|device| device.to_string() == name) => {
                Self::ThisDevice
            }
            Some(name) => Self::Other(name.to_owned()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct MirrorTab {
    pub(super) device: DeviceName,
    title: String,
    operator: Operator,
}

impl MirrorTab {
    pub(super) fn title_on_the_host(&self) -> &str {
        &self.title
    }

    fn tell_operator(&self, surfaces: &HashMap<PaneId, Surface>) {
        for pane in surfaces.values().filter_map(Surface::mirrored_pane) {
            pane.set_operated_here(self.operator == Operator::ThisDevice);
        }
    }

    pub(super) fn name(&self) -> String {
        match self.title.trim() {
            "" => self.device.to_string(),
            title => format!("{} · {title}", self.device),
        }
    }

    pub(super) fn window_title(&self, title_override: Option<&str>, shown: &ShownState) -> String {
        let name = match title_override {
            Some(title) => format!("{} · {title}", self.device),
            None => self.name(),
        };
        match &shown.state {
            RemoteAttachState::Reconnecting { .. } => {
                format!("{name} · Reconnecting {}", shown.attempt)
            }
            RemoteAttachState::Detached => format!("{name} · Detached"),
            RemoteAttachState::Held(holder) => format!("{name} · Held by {holder}"),
            RemoteAttachState::Connected => match &self.operator {
                Operator::ThisDevice => name,
                Operator::Host => format!("{name} · in use there"),
                Operator::Other(device) => format!("{name} · in use by {device}"),
            },
        }
    }
}

pub(super) fn group_a_tab_joins(
    wanted: GroupChoice<WindowGroupId>,
    device_of_the_group: Option<&DeviceName>,
    device_of_the_tab: Option<&DeviceName>,
) -> GroupChoice<WindowGroupId> {
    if device_of_the_group == device_of_the_tab {
        wanted
    } else {
        GroupChoice::Fresh
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum WindowChoice {
    All,
    One(HostWindowId),
}

enum Chosen {
    All,
    Only(BTreeSet<HostWindowId>),
}

impl Chosen {
    fn has(&self, window: HostWindowId) -> bool {
        match self {
            Self::All => true,
            Self::Only(windows) => windows.contains(&window),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Beside {
    After(WindowId),
    Before(WindowId),
}

struct Arrival {
    pane: PaneId,
    surface: Surface,
    from: Option<WindowId>,
}

trait Desk {
    fn new_pane(&mut self, identity: RemotePaneIdentity, mirrored: MirroredPane) -> Surface;
    fn open_tab(&mut self, tab: MirrorTab, sibling: Option<WindowId>) -> Option<WindowId>;
    fn place_tab(&mut self, tab: WindowId, beside: Beside);
    fn describe_tab(&mut self, tab: WindowId, now: MirrorTab);
    fn take_pane(&mut self, tab: WindowId, pane: PaneId) -> Option<Surface>;
    fn set_panes(&mut self, tab: WindowId, panes: &TabPanes, arrivals: Vec<Arrival>);
    fn carry_view(&mut self, from: WindowId, to: WindowId);
    fn follow_host_size(&mut self, tab: WindowId, pane: PaneId, size: Option<GridSize>);
    fn settle(&mut self, changed: &[WindowId]);
    fn attach_pane(&mut self, tab: WindowId, pane: PaneId, target: RemoteTarget, instance: &str);
    fn close_tab(&mut self, tab: WindowId);
    fn bring_to_front(&mut self, first_tabs: &[WindowId]);
    fn follow_auto_approve(&mut self, tab: WindowId, on: bool);
    fn describe_pane(&mut self, tab: WindowId, pane: PaneId, now: &HostPanel);
    fn focus_ordered_pane(&mut self, tab: WindowId, pane: PaneId);
    fn focus_after_float(&mut self, tab: WindowId, float: PaneId, action: FloatAction);
    fn stop_divider_drag(&mut self, tab: WindowId);
}

struct TabHere {
    tab: WindowId,
    shape: TabShape,
}

fn close_change(target: CloseTarget, agreed: Option<Vec<ClosingPane>>) -> LayoutChange {
    let confirmed = agreed.is_some();
    let named = agreed.unwrap_or_default();
    match target {
        CloseTarget::Pane(pane) => LayoutChange::ClosePane {
            pane_id: pane.into(),
            confirmed,
            named,
        },
        CloseTarget::Tab(tab) => LayoutChange::CloseTab {
            window_id: tab.into(),
            confirmed,
            named,
        },
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CloseQuestion {
    pub(super) window_id: WindowId,
    device: DeviceName,
    instance: String,
    target: CloseTarget,
    named: Vec<ClosingPane>,
}

#[derive(Debug, PartialEq, Eq)]
enum AfterAClose {
    Tell(String),
    Ask(String, CloseQuestion),
}

fn close_question_text(
    device: &DeviceName,
    target: CloseTarget,
    tab_title: &str,
    ending: &[ClosingPane],
) -> String {
    let question = match target {
        CloseTarget::Pane(closing) => {
            let is_own = |pane: &&ClosingPane| pane.pane_id.0 == closing;
            let running = ending.iter().filter(|pane| pane.running);
            let (own, others): (Vec<_>, Vec<_>) = running.partition(is_own);
            close_pane_confirm_message(own.len(), others.len())
        }
        CloseTarget::Tab(_) => {
            let running = ending.iter().filter(|pane| pane.running);
            let programs: Vec<Option<String>> = running
                .map(|pane| pane.program.as_deref().map(shown_program))
                .collect();
            close_tab_confirm_message(tab_title, &programs)
        }
    };
    format!("{device}: {question}")
}

fn shown_program(name: &str) -> String {
    name.chars()
        .filter(|c| !c.is_control())
        .take(LONGEST_PROGRAM_NAME)
        .collect()
}

struct TabShape {
    panes: TabPanes,
    title: String,
    operated_by: Option<String>,
}

pub(super) struct MirroredDevice {
    device: DeviceName,
    link: Arc<dyn DeviceLink>,
    send_to_host: Option<SendToHost>,
    run: u64,
    this_device: Option<DeviceName>,
    chosen: Chosen,
    not_chosen: BTreeMap<HostWindowId, WindowLayout>,
    instance: String,
    mirror: DeviceMirror,
    has_listing: bool,
    is_unsupported: bool,
    answers_the_person: bool,
    windows: BTreeMap<HostWindowId, Vec<HostTabId>>,
    tabs: BTreeMap<HostTabId, TabHere>,
    tab_of_pane: HashMap<PaneId, WindowId>,
    closing: BTreeSet<CloseTarget>,
    panels: HashMap<HostPaneId, HostPanel>,
    on_the_way: OnTheWay,
    dividers: Dividers,
}

impl MirroredDevice {
    fn new(
        device: DeviceName,
        link: Arc<dyn DeviceLink>,
        this_device: Option<DeviceName>,
        listed_by: String,
        choice: WindowChoice,
    ) -> Self {
        Self {
            device,
            link,
            send_to_host: None,
            run: 0,
            this_device,
            chosen: match choice {
                WindowChoice::All => Chosen::All,
                WindowChoice::One(window) => Chosen::Only(BTreeSet::from([window])),
            },
            not_chosen: BTreeMap::new(),
            mirror: DeviceMirror::new(listed_by.clone(), PaneId::alloc),
            instance: listed_by,
            has_listing: false,
            is_unsupported: false,
            answers_the_person: true,
            windows: BTreeMap::new(),
            tabs: BTreeMap::new(),
            tab_of_pane: HashMap::new(),
            closing: BTreeSet::new(),
            panels: HashMap::new(),
            on_the_way: OnTheWay::default(),
            dividers: Dividers::default(),
        }
    }

    fn hear(&mut self, event: MirrorEvent, desk: &mut impl Desk) -> Option<String> {
        self.is_unsupported = event == MirrorEvent::Unsupported;
        if matches!(event, MirrorEvent::Away { .. }) {
            self.forget_orders();
        }
        let device = &self.device;
        match event {
            MirrorEvent::Replaced { instance, windows } => {
                if self.instance != instance {
                    self.chosen = Chosen::All;
                    self.instance.clone_from(&instance);
                    self.closing.clear();
                    self.panels.clear();
                    self.forget_orders();
                }
                self.not_chosen.clear();
                let chosen = self.keep_the_chosen(windows);
                let changes = self.mirror.replace(chosen, &instance);
                self.forget_what_closed();
                self.has_listing = true;
                let refused = self.show(changes, desk);
                self.focus_the_ordered_pane(desk);
                if !std::mem::take(&mut self.answers_the_person) {
                    return None;
                }
                desk.bring_to_front(&self.first_tabs(&WindowChoice::All));
                let shows_nothing = !self.shows_a_tab();
                refused.or_else(|| {
                    shows_nothing.then(|| format!("{} has no such window open.", self.device))
                })
            }
            MirrorEvent::Changed { windows, removed } => {
                for window in &removed {
                    self.not_chosen.remove(window);
                }
                let chosen = self.keep_the_chosen(windows);
                let changes = self.mirror.receive(chosen, &removed);
                self.forget_what_closed();
                self.show(changes, desk);
                self.focus_the_ordered_pane(desk);
                None
            }
            MirrorEvent::Panels {
                panels,
                removed,
                are_all,
            } => {
                if are_all {
                    self.panels.clear();
                }
                self.panels.retain(|pane, _| !removed.contains(pane));
                self.panels
                    .extend(panels.into_iter().map(|panel| (panel.pane, panel)));
                self.describe_panes(desk);
                None
            }
            MirrorEvent::Away { .. } if self.has_listing => None,
            MirrorEvent::Away { .. } => Some(format!(
                "{device} is away. Its windows open when it is back."
            )),
            MirrorEvent::Unsupported => Some(format!(
                "The Noa on {device} cannot share its windows yet. Attach single panes instead."
            )),
        }
    }

    fn keep_the_chosen(&mut self, windows: Vec<WindowLayout>) -> Vec<WindowLayout> {
        self.choose_windows_with_what_was_ordered(&windows);
        let (chosen, others): (Vec<_>, Vec<_>) = windows
            .into_iter()
            .partition(|window| self.chosen.has(window.window_group_id.0));
        for window in others {
            self.not_chosen.insert(window.window_group_id.0, window);
        }
        chosen
    }

    fn open_again(&mut self, choice: &WindowChoice, desk: &mut impl Desk) {
        match (choice, &mut self.chosen) {
            (WindowChoice::All, chosen) => *chosen = Chosen::All,
            (WindowChoice::One(window), Chosen::Only(windows)) => {
                windows.insert(*window);
            }
            (WindowChoice::One(_), Chosen::All) => {}
        }
        if !self.has_listing {
            return;
        }
        let added = std::mem::take(&mut self.not_chosen).into_values().collect();
        let added = self.keep_the_chosen(added);
        let changes = self.mirror.receive(added, &[]);
        self.show(changes, desk);
        let to_reveal: Vec<HostWindowId> = match choice {
            WindowChoice::One(window) => vec![*window],
            WindowChoice::All => {
                let listed = self.mirror.windows().map(|window| window.window_group_id.0);
                listed
                    .filter(|window| !self.windows.contains_key(window))
                    .collect()
            }
        };
        for window in to_reveal {
            let steps = self.mirror.reveal_window(window);
            self.apply(steps, desk);
        }
        desk.bring_to_front(&self.first_tabs(choice));
    }

    fn first_tabs(&self, choice: &WindowChoice) -> Vec<WindowId> {
        self.windows
            .iter()
            .filter(|(window, _)| match choice {
                WindowChoice::All => true,
                WindowChoice::One(only) => only == *window,
            })
            .filter_map(|(_, tabs)| Some(self.tabs.get(tabs.first()?)?.tab))
            .collect()
    }

    fn host_tab(&self, tab: WindowId) -> Option<HostTabId> {
        let mut tabs = self.tabs.iter();
        tabs.find(|(_, here)| here.tab == tab).map(|(id, _)| *id)
    }

    fn end_display_of(&mut self, tabs: &[WindowId], desk: &mut impl Desk) {
        for tab in tabs {
            let place = self
                .host_tab(*tab)
                .and_then(|tab| self.mirror.place_of(CloseTarget::Tab(tab)));
            if let Some(place) = place {
                self.end_display(place.window, desk);
            }
        }
    }

    fn end_display(&mut self, window: HostWindowId, desk: &mut impl Desk) {
        let steps = self.mirror.hide_window(window);
        self.apply(steps, desk);
    }

    fn close_pane(&mut self, pane: HostPaneId) {
        if let Some(place) = self.mirror.target_of_closing(pane) {
            self.ask_to_close(&place, place.ends_its_tab.then_some(place.revision), None);
        }
    }

    fn close_tab(&mut self, tab: WindowId) {
        let place = self
            .host_tab(tab)
            .and_then(|tab| self.mirror.place_of(CloseTarget::Tab(tab)));
        if let Some(place) = place {
            self.ask_to_close(&place, None, None);
        }
    }

    fn close_as_agreed(&mut self, question: CloseQuestion) {
        if self.can_still_close(&question)
            && let Some(place) = self.mirror.place_of(question.target)
        {
            self.ask_to_close(&place, None, Some(question.named));
        }
    }

    fn can_still_close(&self, question: &CloseQuestion) -> bool {
        self.instance == question.instance && self.mirror.place_of(question.target).is_some()
    }

    fn ask_to_close(
        &mut self,
        place: &ClosePlace,
        expected_revision: Option<u64>,
        agreed: Option<Vec<ClosingPane>>,
    ) {
        if self.send_to_host.is_some() && self.closing.insert(place.target) {
            let params = ApplyLayoutParams {
                window_group_id: place.window.into(),
                expected_revision,
                change: close_change(place.target, agreed),
            };
            self.send(params, Asked::Close(place.target));
        }
    }

    fn forget_what_closed(&mut self) {
        self.closing
            .retain(|target| self.mirror.place_of(*target).is_some());
    }

    fn hear_close_answer(
        &mut self,
        target: CloseTarget,
        answer: Result<LayoutApplied, ApplyError>,
        desk: &mut impl Desk,
    ) -> Option<AfterAClose> {
        let refusal = answer.err()?;
        self.closing.remove(&target);
        let device = &self.device;
        let notice = match refusal {
            ApplyError::ProgramsRunning { panes } => {
                let place = self.mirror.place_of(target)?;
                let question = CloseQuestion {
                    window_id: self.tabs.get(&place.tab)?.tab,
                    device: device.clone(),
                    instance: self.instance.clone(),
                    target,
                    named: panes,
                };
                let text = close_question_text(device, target, &place.tab_title, &question.named);
                return Some(AfterAClose::Ask(text, question));
            }
            ApplyError::LastPane => {
                let notice = format!(
                    "The last pane of {device} stays open there. Only its window here is closed."
                );
                let place = self.mirror.place_of(target)?;
                self.end_display(place.window, desk);
                notice
            }
            ApplyError::Away => format!("{device} is away. Nothing was closed."),
            ApplyError::Unknown => {
                format!("{device} did not answer. What you closed may still close there.")
            }
            ApplyError::Stale { .. } | ApplyError::Superseded | ApplyError::HostStartedAgain => {
                format!("The windows of {device} changed. Close again if you still want to.")
            }
            ApplyError::Refused { message } => {
                self.mirror.place_of(target)?;
                format!("{device} did not close it: {message}")
            }
        };
        Some(AfterAClose::Tell(notice))
    }

    fn shows_a_tab(&self) -> bool {
        !self.tabs.is_empty()
    }

    fn is_over(&self) -> bool {
        (self.has_listing || self.is_unsupported) && !self.shows_a_tab()
    }

    fn show(&mut self, changes: Changes, desk: &mut impl Desk) -> Option<String> {
        self.apply(changes.steps, desk);
        let refused = changes.refused.into_iter().map(|refused| {
            let RefusedWindow { window, fault } = refused;
            format!("{}: window {window} cannot be shown: {fault}", self.device)
        });
        refused
            .inspect(|refused| log::warn!("{refused}"))
            .reduce(|first, _| first)
    }

    fn describe(&self, tab: &TabShape) -> MirrorTab {
        MirrorTab {
            device: self.device.clone(),
            title: tab.title.clone(),
            operator: Operator::of(tab.operated_by.as_deref(), self.this_device.as_ref()),
        }
    }

    fn host_sizes(&self) -> Vec<(WindowId, PaneId, Option<GridSize>)> {
        let mut sizes = Vec::new();
        for tab in self.mirror.windows().flat_map(|window| &window.tabs) {
            let operator = Operator::of(tab.operated_by.as_deref(), self.this_device.as_ref());
            let mut panes = Vec::new();
            if let Some(root) = &tab.root {
                split_pane_sizes(root, &mut panes);
            }
            panes.extend(
                tab.floats
                    .iter()
                    .map(|float| (float.pane_id.0, float.cols, float.rows)),
            );
            for (pane, cols, rows) in panes {
                let Some(local) = self.mirror.local_pane(pane) else {
                    continue;
                };
                let here = self.tabs.get(&tab.window_id.0).map(|here| here.tab);
                let Some(here) = here.filter(|here| self.tab_of_pane.get(&local) == Some(here))
                else {
                    continue;
                };
                let size = host_grid(cols, rows).filter(|_| operator != Operator::ThisDevice);
                sizes.push((here, local, size));
            }
        }
        sizes
    }

    fn describe_panes(&self, desk: &mut impl Desk) {
        for panel in self.panels.values() {
            let local = self.mirror.local_pane(panel.pane);
            if let Some(local) = local
                && let Some(tab) = self.tab_of_pane.get(&local)
            {
                desk.describe_pane(*tab, local, panel);
            }
        }
    }

    fn apply(&mut self, steps: Vec<Step>, desk: &mut impl Desk) {
        let arranges = !steps.is_empty();
        let mut batch = Batch::default();
        for step in &steps {
            if let Step::AttachPane { pane, local } = step {
                let identity = RemotePaneIdentity {
                    endpoint: RemotePlace::Device(self.device.clone()).to_string(),
                    pane_id: *pane,
                    cached_title: None,
                    server_instance: Some(self.instance.clone()),
                };
                let mirrored = MirroredPane::new(self.this_device.clone());
                batch
                    .new_panes
                    .insert(*local, desk.new_pane(identity, mirrored));
            }
        }
        for step in steps {
            self.take_step(step, &mut batch, desk);
        }
        for (tab, pane, size) in self.host_sizes() {
            desk.follow_host_size(tab, pane, size);
        }
        for (tab, on) in self.auto_approvals() {
            if let Some(here) = self.tabs.get(&tab) {
                desk.follow_auto_approve(here.tab, on);
            }
        }
        if !arranges {
            return;
        }
        batch.changed.sort_unstable();
        batch.changed.dedup();
        batch.changed.retain(|tab| !batch.closing.contains(tab));
        for (id, here) in &self.tabs {
            if batch.changed.contains(&here.tab) {
                self.describe_tab(*id, desk);
            }
        }
        desk.settle(&batch.changed);
        self.describe_panes(desk);
        for (pane, local) in batch.attaching {
            if let Some(tab) = self.tab_of_pane.get(&local) {
                let target = RemoteTarget::Device {
                    device: self.device.clone(),
                    link: Arc::clone(&self.link),
                    pane_id: pane,
                };
                desk.attach_pane(*tab, local, target, &self.instance);
            }
        }
        for tab in batch.closing {
            desk.close_tab(tab);
        }
    }

    fn take_step(&mut self, step: Step, batch: &mut Batch, desk: &mut impl Desk) {
        match step {
            Step::OpenWindow { window } => {
                self.windows.entry(window).or_default();
            }
            Step::OpenTab {
                window,
                tab,
                index,
                panes,
            } => {
                let shape = TabShape {
                    panes,
                    title: String::new(),
                    operated_by: None,
                };
                self.open_tab(window, index, tab, shape, batch, desk);
            }
            Step::MoveTab { tab, window, index } => {
                let stays_in_its_window = self
                    .windows
                    .get(&window)
                    .is_some_and(|tabs| tabs.contains(&tab));
                for tabs in self.windows.values_mut() {
                    tabs.retain(|other| *other != tab);
                }
                if stays_in_its_window {
                    self.place(window, index, tab, desk);
                } else if let Some(moved) = self.tabs.remove(&tab) {
                    let left = moved.tab;
                    if let Some(tab) = self.open_tab(window, index, tab, moved.shape, batch, desk) {
                        desk.carry_view(left, tab);
                    }
                    batch.closing.push(left);
                }
            }
            Step::CloseTab { tab } => {
                for tabs in self.windows.values_mut() {
                    tabs.retain(|other| *other != tab);
                }
                if let Some(closed) = self.tabs.remove(&tab) {
                    batch.closing.push(closed.tab);
                }
            }
            Step::CloseWindow { window } => {
                self.windows.remove(&window);
            }
            Step::SetPanes { tab, panes } => {
                if let Some(here) = self.tabs.get_mut(&tab) {
                    if !split_tree::same_splits_at_any_ratio(&here.shape.panes.tree, &panes.tree) {
                        self.dividers.forget_ratios(tab);
                    }
                    here.shape.panes.clone_from(&panes);
                    let tab = here.tab;
                    self.set_panes(tab, &panes, batch, desk);
                }
            }
            Step::SetTitle { tab, title } => {
                if let Some(here) = self.tabs.get_mut(&tab) {
                    here.shape.title = title;
                }
                self.describe_tab(tab, desk);
            }
            Step::SetOperator { tab, device } => {
                if let Some(here) = self.tabs.get_mut(&tab) {
                    here.shape.operated_by = device;
                }
                self.describe_tab(tab, desk);
            }
            Step::DropPane { local, .. } => {
                if let Some(tab) = self.tab_of_pane.remove(&local)
                    && let Some(mut surface) = desk.take_pane(tab, local)
                {
                    surface.shutdown();
                }
            }
            Step::AttachPane { pane, local } => batch.attaching.push((pane, local)),
        }
    }

    fn describe_tab(&self, tab: HostTabId, desk: &mut impl Desk) {
        if let Some(here) = self.tabs.get(&tab) {
            let now = self.describe(&here.shape);
            desk.describe_tab(here.tab, now);
        }
    }

    fn open_tab(
        &mut self,
        window: HostWindowId,
        index: usize,
        id: HostTabId,
        shape: TabShape,
        batch: &mut Batch,
        desk: &mut impl Desk,
    ) -> Option<WindowId> {
        let siblings = self.windows.entry(window).or_default();
        let sibling = siblings
            .iter()
            .find_map(|sibling| self.tabs.get(sibling))
            .map(|sibling| sibling.tab);
        let described = self.describe(&shape);
        let tab = desk.open_tab(described, sibling)?;
        let panes = shape.panes.clone();
        self.tabs.insert(id, TabHere { tab, shape });
        self.place(window, index, id, desk);
        self.set_panes(tab, &panes, batch, desk);
        Some(tab)
    }

    fn place(&mut self, window: HostWindowId, index: usize, tab: HostTabId, desk: &mut impl Desk) {
        let tabs = self.windows.entry(window).or_default();
        let index = index.min(tabs.len());
        let here = |tab: Option<&HostTabId>| Some(self.tabs.get(tab?)?.tab);
        let before = index.checked_sub(1).and_then(|index| here(tabs.get(index)));
        let beside = match before {
            Some(before) => Some(Beside::After(before)),
            None => here(tabs.get(index)).map(Beside::Before),
        };
        if let (Some(beside), Some(tab)) = (beside, here(Some(&tab))) {
            desk.place_tab(tab, beside);
        }
        tabs.insert(index, tab);
    }

    fn set_panes(
        &mut self,
        tab: WindowId,
        panes: &TabPanes,
        batch: &mut Batch,
        desk: &mut impl Desk,
    ) {
        let mut arrivals = Vec::new();
        for pane in panes.locals() {
            let from = self.tab_of_pane.get(&pane).copied();
            if from == Some(tab) {
                continue;
            }
            let surface = match from {
                Some(from) => {
                    batch.changed.push(from);
                    desk.take_pane(from, pane)
                }
                None => batch.new_panes.remove(&pane),
            };
            if let Some(surface) = surface {
                self.tab_of_pane.insert(pane, tab);
                arrivals.push(Arrival {
                    pane,
                    surface,
                    from,
                });
            }
        }
        desk.set_panes(tab, panes, arrivals);
        batch.changed.push(tab);
    }
}

#[derive(Default)]
struct Batch {
    new_panes: HashMap<PaneId, Surface>,
    changed: Vec<WindowId>,
    attaching: Vec<(HostPaneId, PaneId)>,
    closing: Vec<WindowId>,
}

fn split_pane_sizes(node: &LayoutNode, sizes: &mut Vec<(HostPaneId, u32, u32)>) {
    match node {
        LayoutNode::Pane {
            cols,
            pane_id,
            rows,
        } => sizes.push((pane_id.0, *cols, *rows)),
        LayoutNode::Split { first, second, .. } => {
            split_pane_sizes(first, sizes);
            split_pane_sizes(second, sizes);
        }
    }
}

fn host_grid(cols: u32, rows: u32) -> Option<GridSize> {
    let sides = 1..=LARGEST_HOST_SIDE;
    let fits = sides.contains(&cols)
        && sides.contains(&rows)
        && cols.saturating_mul(rows) <= LARGEST_HOST_GRID;
    fits.then(|| GridSize::new(cols as u16, rows as u16))
}

struct TabParts<'a> {
    tree: &'a mut SplitTree,
    floats: &'a mut FloatSet,
    surfaces: &'a mut HashMap<PaneId, Surface>,
    focused: &'a mut PaneId,
    return_pane: &'a mut PaneId,
    zoomed: Option<PaneId>,
}

struct Arranged {
    left_over: Vec<Surface>,
    zoomed: Option<PaneId>,
}

fn arrange(tab: TabParts<'_>, panes: &TabPanes, arrivals: Vec<Arrival>) -> Arranged {
    let mut left_tree = std::mem::replace(tab.tree, panes.tree.clone());
    let floats: Vec<HostFloat> = panes.floats.iter().map(host_float).collect();
    tab.floats.follow_host(&floats);
    for arrival in arrivals {
        tab.surfaces.insert(arrival.pane, arrival.surface);
    }
    let placed = panes.locals();
    let left_over = tab
        .surfaces
        .extract_if(|pane, _| !placed.contains(pane))
        .map(|(_, surface)| surface)
        .collect();
    let splits = visible_pane_ids(tab.tree, None);
    let first = splits[0];
    let neighbour = split_tree::extract_pane(&mut left_tree, *tab.focused).next_focus;
    let next_split = neighbour
        .into_iter()
        .chain([*tab.return_pane])
        .find(|pane| *pane != *tab.focused && splits.contains(pane))
        .unwrap_or(first);
    if !placed.contains(tab.focused) {
        *tab.focused = next_split;
    }
    if !splits.contains(tab.return_pane) {
        *tab.return_pane = next_split;
    }
    Arranged {
        left_over,
        zoomed: tab
            .zoomed
            .filter(|zoomed| splits.len() > 1 && splits.contains(zoomed)),
    }
}

fn host_float(float: &MirrorFloat) -> HostFloat {
    HostFloat {
        id: float.pane,
        origin: (float.x, float.y),
        size: (float.w, float.h),
        state: match float.state {
            HostFloatState::Normal => FloatState::Normal,
            HostFloatState::Collapsed => FloatState::Collapsed,
            HostFloatState::Maximized => FloatState::Maximized,
        },
    }
}

struct Heard {
    device: DeviceName,
    run: u64,
    news: News,
}

#[derive(Default)]
struct NativeCloses {
    asked: Vec<WindowId>,
    due: Option<Instant>,
}

impl NativeCloses {
    fn add(&mut self, tab: WindowId, now: Instant) {
        self.asked.push(tab);
        self.due.get_or_insert(now + NATIVE_TABS_OF_ONE_CLICK);
    }

    fn take_due(&mut self, now: Instant) -> Vec<WindowId> {
        if self.due.is_none_or(|due| now < due) {
            return Vec::new();
        }
        self.due = None;
        std::mem::take(&mut self.asked)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NoticePlace {
    Window,
    System,
}

impl NoticePlace {
    fn with(tabs: &[WindowId]) -> Self {
        if tabs.is_empty() {
            Self::System
        } else {
            Self::Window
        }
    }
}

fn closes_the_whole_window(asked: &[WindowId], tabs: &[WindowId]) -> bool {
    tabs.len() == 1 || tabs.iter().filter(|tab| asked.contains(tab)).count() > 1
}

enum News {
    Event(MirrorEvent),
    Answer(Answer),
}

#[derive(Default)]
pub(super) struct MirrorWindows {
    devices: HashMap<DeviceName, MirroredDevice>,
    heard: Arc<Mutex<VecDeque<Heard>>>,
    runs: u64,
    native_closes: NativeCloses,
}

impl MirrorWindows {
    fn keep_unless_over(&mut self, device: MirroredDevice) {
        if !device.is_over() {
            self.devices.insert(device.device.clone(), device);
        }
    }
}

struct AppDesk<'a> {
    app: &'a mut App,
    event_loop: &'a ActiveEventLoop,
    held: Option<HeldFocus>,
}

impl<'a> AppDesk<'a> {
    fn new(app: &'a mut App, event_loop: &'a ActiveEventLoop) -> Self {
        let held = app.held_focus();
        Self {
            app,
            event_loop,
            held,
        }
    }
}

impl Desk for AppDesk<'_> {
    fn new_pane(&mut self, identity: RemotePaneIdentity, mirrored: MirroredPane) -> Surface {
        let grid = GridSize::new(self.app.config.cols, self.app.config.rows);
        let rect = PaneRectApp::new(0, 0, 0, 0);
        let mut surface = self.app.detached_remote_surface(grid, rect, identity);
        lifecycle::apply_clipboard_policy(&mut surface.terminal.lock(), &self.app.config);
        if let Some(colors) = self.app.pane_colors() {
            mirrored.set_colors(colors);
        }
        surface.follow_a_host_pane(mirrored);
        surface
    }

    fn open_tab(&mut self, tab: MirrorTab, sibling: Option<WindowId>) -> Option<WindowId> {
        let device = tab.device.clone();
        self.app
            .spawn_mirror_tab_behind(self.event_loop, tab, sibling)
            .inspect_err(|error| log::warn!("{device}: a tab could not open: {error:#}"))
            .ok()
    }

    fn place_tab(&mut self, tab: WindowId, beside: Beside) {
        self.app.place_mirror_tab(tab, beside);
    }

    fn describe_tab(&mut self, tab: WindowId, now: MirrorTab) {
        if let Some(state) = self.app.windows.get_mut(&tab) {
            now.tell_operator(&state.surfaces);
            state.mirror = Some(now);
        }
        self.app.refresh_window_title(tab);
        self.app.request_sidebar_redraw();
    }

    fn take_pane(&mut self, tab: WindowId, pane: PaneId) -> Option<Surface> {
        self.app.let_go_of_leaving_pane(tab, pane);
        self.app
            .end_composition_of_leaving_pane(tab, pane, self.held.as_ref());
        let state = self.app.windows.get_mut(&tab)?;
        if state.mouse_capture_pane == Some(pane) {
            state.mouse_capture_pane = None;
        }
        state.surfaces.remove(&pane)
    }

    fn set_panes(&mut self, tab: WindowId, panes: &TabPanes, arrivals: Vec<Arrival>) {
        let bounds = self.app.window_pane_bounds(tab);
        let Some(state) = self.app.windows.get_mut(&tab) else {
            return;
        };
        let came: Vec<(PaneId, Option<WindowId>, Option<RemotePaneIdentity>)> = arrivals
            .iter()
            .map(|arrival| {
                let identity = match &arrival.surface.transport {
                    SurfaceTransport::Remote(remote) => Some(remote.identity.clone()),
                    SurfaceTransport::Local(_) => None,
                };
                (arrival.pane, arrival.from, identity)
            })
            .collect();
        let zoomed = state.zoomed;
        let drag = state
            .active_split_drag
            .take()
            .filter(|_| split_tree::same_splits_at_any_ratio(&state.split_tree, &panes.tree));
        let arranged = arrange(
            TabParts {
                tree: &mut state.split_tree,
                floats: &mut state.floats,
                surfaces: &mut state.surfaces,
                focused: &mut state.focused_pane,
                return_pane: &mut state.return_pane,
                zoomed,
            },
            panes,
            arrivals,
        );
        if arranged.zoomed != zoomed {
            state.set_zoom_instant(arranged.zoomed);
        }
        state.active_split_drag = drag.and_then(|drag| drag.in_tree(&state.split_tree, bounds));
        state.last_mouse_pane = state
            .last_mouse_pane
            .filter(|pane| state.surfaces.contains_key(pane));
        for (pane, _, _) in &came {
            state.renderer.invalidate_pane(render_pane_id(*pane));
        }
        let auto_approve = state.auto_approve_enabled.clone();
        for mut surface in arranged.left_over {
            surface.shutdown();
        }
        for (pane, from, identity) in came {
            match (from, identity) {
                (Some(from), _) => self.app.rekey_moved_pane(from, pane, tab, &auto_approve),
                (None, Some(identity)) => {
                    self.app.register_remote_session_card(tab, pane, &identity)
                }
                (None, None) => {}
            }
        }
    }

    fn carry_view(&mut self, from: WindowId, to: WindowId) {
        let Some((focused, return_pane, zoomed)) = self
            .app
            .windows
            .get(&from)
            .map(|state| (state.focused_pane, state.return_pane, state.zoomed))
        else {
            return;
        };
        if let Some(state) = self.app.windows.get_mut(&to) {
            if state.contains_pane(focused) {
                state.focused_pane = focused;
                state.return_pane = return_pane;
            }
            let zoomed = zoomed.filter(|pane| state.contains_pane(*pane));
            state.set_zoom_instant(zoomed);
        }
    }

    fn follow_host_size(&mut self, tab: WindowId, pane: PaneId, size: Option<GridSize>) {
        let changed = self
            .app
            .windows
            .get_mut(&tab)
            .and_then(|state| state.surfaces.get_mut(&pane))
            .is_some_and(|surface| surface.follow_host_size(size));
        if changed {
            self.app.end_copy_mode_for_pane(tab, pane);
            self.app.request_window_redraw(tab);
        }
    }

    fn settle(&mut self, changed: &[WindowId]) {
        for tab in changed {
            if let Some(state) = self.app.windows.get_mut(tab) {
                state.resize_throttle =
                    crate::debounce::Throttle::new(RESIZE_REFLOW_THROTTLE_INTERVAL);
            }
            self.app.relayout_and_resize_window(*tab);
            self.app.update_focused_ime_cursor_area(*tab);
            self.app.request_window_redraw(*tab);
        }
        if let Some(held) = self.held.take() {
            self.app.keep_held_focus(held);
        }
        self.app.mark_all_overview_tiles_dirty();
        self.app.request_overview_redraw();
        self.app.reconcile_session_store();
        self.app.request_sidebar_redraw();
    }

    fn attach_pane(&mut self, tab: WindowId, pane: PaneId, target: RemoteTarget, instance: &str) {
        self.app.attach_mirrored_pane(tab, pane, target, instance);
    }

    fn close_tab(&mut self, tab: WindowId) {
        let focus = self.app.focus_when_closing(tab);
        self.app.close_tab(self.event_loop, tab, focus);
    }

    fn bring_to_front(&mut self, first_tabs: &[WindowId]) {
        for tab in first_tabs.iter().rev() {
            let shown = self
                .app
                .group_tabs(*tab)
                .into_iter()
                .find(|tab| self.app.tab_is_in_front(*tab) == Some(true));
            let tab = shown.unwrap_or_else(|| self.app.front_tab(*tab));
            self.app.focus_tab(tab);
        }
    }

    fn follow_auto_approve(&mut self, tab: WindowId, on: bool) {
        let state = self.app.windows.get(&tab);
        if state.is_some_and(|state| state.auto_approve_enabled.load(Ordering::Relaxed) != on) {
            self.app.set_tab_auto_approve(tab, on);
        }
    }

    fn describe_pane(&mut self, tab: WindowId, pane: PaneId, now: &HostPanel) {
        self.app.show_host_panel(tab, pane, now);
    }

    fn focus_ordered_pane(&mut self, tab: WindowId, pane: PaneId) {
        let Some(device) = self.app.mirror_device(tab) else {
            return;
        };
        let focused = self.app.focused;
        let takes_the_keyboard = ordered_pane_takes_the_keyboard(
            focused.and_then(|focused| self.app.mirror_device(focused)),
            focused.is_some_and(|focused| self.app.overlay_has_the_keyboard(focused)),
            device,
        );
        if takes_the_keyboard {
            self.app.focus_pane(tab, pane);
            if focused != Some(tab) {
                self.app.raise_tab_without_activating(tab);
            }
        }
    }

    fn focus_after_float(&mut self, tab: WindowId, float: PaneId, action: FloatAction) {
        if self.app.focused != Some(tab) || self.app.overlay_has_the_keyboard(tab) {
            return;
        }
        let next = self.app.windows.get(&tab).and_then(|state| {
            let (focused, split_focus) = (state.focused_pane, state.split_focus());
            focus_after_float(action, float, &state.floats, focused, split_focus)
        });
        if let Some(next) = next {
            self.app.focus_pane(tab, next);
        }
    }

    fn stop_divider_drag(&mut self, tab: WindowId) {
        self.app.finish_active_split_drag(tab);
    }
}

impl App {
    pub(super) fn mirror_device(&self, window_id: WindowId) -> Option<&DeviceName> {
        let state = self.windows.get(&window_id)?;
        state.mirror.as_ref().map(|mirror| &mirror.device)
    }

    #[cfg(target_os = "macos")]
    pub(super) fn a_mirror_has_the_focus(&self) -> bool {
        self.focused
            .is_some_and(|window_id| self.mirror_device(window_id).is_some())
    }

    pub(super) fn mirror_device_of_group(&self, group: WindowGroupId) -> Option<&DeviceName> {
        self.windows
            .values()
            .filter(|state| state.group == group)
            .find_map(|state| state.mirror.as_ref().map(|mirror| &mirror.device))
    }

    fn pane_colors(&self) -> Option<Arc<noa_ipc::PaneColors>> {
        let theme = &self.gpu.as_ref()?.theme;
        let wire = |color: Rgb| (color.r, color.g, color.b);
        Some(Arc::new(noa_ipc::PaneColors {
            background: wire(theme.default_bg),
            cursor: wire(theme.cursor),
            foreground: wire(theme.default_fg),
            palette: Box::new(
                apply_palette_overrides(theme.palette, &self.config.palette).map(wire),
            ),
        }))
    }

    pub(super) fn tell_hosts_the_colors(&self) {
        let Some(colors) = self.pane_colors() else {
            return;
        };
        let surfaces = self
            .windows
            .values()
            .flat_map(|state| state.surfaces.values());
        for pane in surfaces.filter_map(Surface::mirrored_pane) {
            pane.set_colors(Arc::clone(&colors));
        }
    }

    pub(super) fn refuse_in_mirror(&mut self, window_id: WindowId) -> bool {
        let Some(device) = self.mirror_device(window_id) else {
            return false;
        };
        let text = format!("This cannot be done from here: the tabs and panes belong to {device}.");
        self.show_error_toast(text);
        true
    }

    fn group_tabs(&self, tab: WindowId) -> Vec<WindowId> {
        let Some(group) = self.windows.get(&tab).map(|state| state.group) else {
            return Vec::new();
        };
        ids_in_group(
            &self.window_order,
            |id| self.windows.get(&id).map(|state| state.group),
            group,
        )
    }

    #[cfg(target_os = "macos")]
    fn in_native_order(&self, tab: WindowId, mut tabs: Vec<WindowId>) -> Vec<WindowId> {
        if self.window_tab_hosting(tab) == Some(sidebar::TabHosting::Native) {
            tabs.sort_by_key(|id| self.native_tab_place(*id));
        }
        tabs
    }

    fn place_mirror_tab(&mut self, tab: WindowId, beside: Beside) {
        let tabs = self.group_tabs(tab);
        #[cfg(target_os = "macos")]
        let tabs = self.in_native_order(tab, tabs);
        let amount = steps_to(&tabs, tab, beside);
        if amount != 0 {
            self.move_tab(tab, amount, HostFocus::Stays);
        }
    }

    pub(super) fn open_windows_of(
        &mut self,
        event_loop: &ActiveEventLoop,
        lease: &Arc<DeviceLease>,
        listed_by: String,
        choice: WindowChoice,
    ) {
        let name = lease.name().clone();
        let mirrored = self.mirrors.devices.remove(&name);
        if let Some(mut device) = mirrored {
            device.open_again(&choice, &mut AppDesk::new(self, event_loop));
            self.mirrors.keep_unless_over(device);
            return;
        }
        let this_device = self
            .config
            .remote_name
            .as_ref()
            .and_then(|name| name.to_string().parse().ok());
        let link: Arc<dyn DeviceLink> = Arc::clone(lease) as _;
        let mut device = MirroredDevice::new(
            name.clone(),
            Arc::clone(&link),
            this_device,
            listed_by,
            choice,
        );
        self.mirrors.runs += 1;
        let run = self.mirrors.runs;
        let heard = Arc::clone(&self.mirrors.heard);
        let proxy = self.proxy.clone();
        let tell = move |news| {
            heard.lock().push_back(Heard {
                device: name.clone(),
                run,
                news,
            });
            let _ = proxy.send_event(UserEvent::MirrorHeard);
        };
        let tell_answer = tell.clone();
        let started = MirrorSync::start(link, move |event| tell(News::Event(event)));
        match started {
            Ok(sync) => {
                device.send_to_host = Some(changes::orders_over(sync, move |answer| {
                    tell_answer(News::Answer(answer));
                }));
                device.run = run;
                self.mirrors.devices.insert(device.device.clone(), device);
            }
            Err(error) => {
                self.show_error_toast(format!("The windows could not be opened: {error}"));
            }
        }
    }

    pub(super) fn on_mirror_heard(&mut self, event_loop: &ActiveEventLoop) {
        loop {
            let Some(heard) = self.mirrors.heard.lock().pop_front() else {
                return;
            };
            let Some(mut device) = self.mirrors.devices.remove(&heard.device) else {
                continue;
            };
            if device.run != heard.run {
                self.mirrors.keep_unless_over(device);
                continue;
            }
            let mut desk = AppDesk::new(self, event_loop);
            let next = match heard.news {
                News::Event(event) => device.hear(event, &mut desk).map(AfterAClose::Tell),
                News::Answer(answer) => device.answered(answer, &mut desk),
            };
            self.mirrors.keep_unless_over(device);
            self.withdraw_a_close_question_that_is_over();
            match next {
                Some(AfterAClose::Tell(notice)) => match NoticePlace::with(&self.window_order) {
                    NoticePlace::Window => self.show_error_toast(notice),
                    NoticePlace::System => {
                        crate::notification::post_notification(None, &notice);
                    }
                },
                Some(AfterAClose::Ask(text, question)) => {
                    self.ask_to_close_on_the_device(text, question)
                }
                None => {}
            }
        }
    }

    fn withdraw_a_close_question_that_is_over(&mut self) {
        let devices = &self.mirrors.devices;
        let over = self.confirm_dialog.take_if(|session| {
            matches!(&session.action, ConfirmAction::CloseOnDevice { question }
                if !devices
                    .get(&question.device)
                    .is_some_and(|device| device.can_still_close(question)))
        });
        if let Some(session) = over {
            self.request_window_redraw(session.window_id);
        }
    }

    pub(super) fn focus_when_closing(&self, tab: WindowId) -> HostFocus {
        if self.focused == Some(tab) {
            HostFocus::Follows
        } else {
            HostFocus::Stays
        }
    }

    pub(super) fn close_on_the_device(
        &mut self,
        window_id: WindowId,
        pane: Option<PaneId>,
    ) -> bool {
        let Some(name) = self.mirror_device(window_id).cloned() else {
            return false;
        };
        let Some(device) = self.mirrors.devices.get_mut(&name) else {
            return false;
        };
        let Some(pane) = pane else {
            device.close_tab(window_id);
            return true;
        };
        let surface = self
            .windows
            .get(&window_id)
            .and_then(|state| state.surfaces.get(&pane));
        if let Some(surface) = surface
            && let SurfaceTransport::Remote(remote) = &surface.transport
        {
            device.close_pane(remote.identity.pane_id);
        }
        true
    }

    pub(super) fn close_on_the_device_as_agreed(&mut self, question: CloseQuestion) {
        if let Some(device) = self.mirrors.devices.get_mut(&question.device) {
            device.close_as_agreed(question);
        }
    }

    pub(super) fn end_display_of_mirror(
        &mut self,
        event_loop: &ActiveEventLoop,
        tabs: &[WindowId],
    ) -> bool {
        let name = tabs.iter().find_map(|tab| self.mirror_device(*tab));
        let Some(mut device) = name
            .cloned()
            .and_then(|name| self.mirrors.devices.remove(&name))
        else {
            return false;
        };
        device.end_display_of(tabs, &mut AppDesk::new(self, event_loop));
        self.mirrors.keep_unless_over(device);
        true
    }

    pub(super) fn request_close_native_tab(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
    ) {
        if self.mirror_device(window_id).is_some() {
            self.mirrors.native_closes.add(window_id, Instant::now());
        } else {
            self.request_close_tab(event_loop, window_id);
        }
    }

    pub(super) fn tick_native_mirror_closes(
        &mut self,
        event_loop: &ActiveEventLoop,
    ) -> Option<Instant> {
        let mut asked = self.mirrors.native_closes.take_due(Instant::now());
        while let Some(tab) = asked.pop() {
            let tabs = self.group_tabs(tab);
            asked.push(tab);
            if closes_the_whole_window(&asked, &tabs) {
                self.request_close_window_of(event_loop, tab);
            } else {
                self.request_close_tab(event_loop, tab);
            }
            asked.retain(|other| *other != tab && !tabs.contains(other));
        }
        self.mirrors.native_closes.due
    }

    fn attach_mirrored_pane(
        &mut self,
        window_id: WindowId,
        pane_id: PaneId,
        target: RemoteTarget,
        instance: &str,
    ) {
        let overview_visible = Arc::clone(&self.overview_visible_gate);
        let proxy = self.proxy.clone();
        let Some(surface) = self
            .windows
            .get_mut(&window_id)
            .and_then(|state| state.surfaces.get_mut(&pane_id))
        else {
            return;
        };
        connect_to_host(
            surface,
            (window_id, pane_id),
            target,
            instance,
            overview_visible,
            proxy,
        );
    }

    pub(super) fn held_focused_pane(&self, window_id: WindowId) -> Option<(PaneId, Holder)> {
        let state = self.windows.get(&window_id)?;
        match &state.focused_surface()?.transport {
            SurfaceTransport::Remote(remote) => match &*remote.state.lock() {
                RemoteAttachState::Held(holder) => Some((state.focused_pane, holder.clone())),
                _ => None,
            },
            SurfaceTransport::Local(_) => None,
        }
    }

    pub(super) fn take_over_pane(&mut self, window_id: WindowId, pane_id: PaneId) {
        if let Some(window_id) = self.resolve_pane_window(window_id, pane_id)
            && let Some(state) = self.windows.get(&window_id)
            && let Some(surface) = state.surfaces.get(&pane_id)
            && let SurfaceTransport::Remote(remote) = &surface.transport
            && let Some(connection) = &remote.connection
        {
            connection.take_over();
            state.window.request_redraw();
        }
    }
}

fn connect_to_host(
    surface: &mut Surface,
    (window_id, pane_id): (WindowId, PaneId),
    target: RemoteTarget,
    instance: &str,
    overview_visible: Arc<AtomicBool>,
    proxy: impl EventPort,
) {
    let SurfaceTransport::Remote(remote) = &mut surface.transport else {
        return;
    };
    let Some(mirrored) = &remote.mirrored else {
        return;
    };
    let viewer_size = mirrored.viewer_size.unwrap_or(surface.grid_size);
    super::remote_ui::write_remote_status(&surface.terminal, "Connecting to remote pane…");
    let connection = crate::remote_attach::spawn_remote_connection(
        ListedPane {
            target,
            server_instance: Some(instance.to_owned()),
            mirrored: Some((viewer_size, Arc::clone(&mirrored.pane))),
        },
        Arc::clone(&surface.terminal),
        Arc::clone(&remote.state),
        Arc::clone(&remote.attempts_past_largest),
        crate::io_thread::OverviewPublish {
            slot: Arc::clone(&surface.overview_snapshot),
            visible: overview_visible,
        },
        proxy,
        window_id,
        pane_id,
    );
    match connection {
        Ok(connection) => remote.connection = Some(connection),
        Err(error) => {
            super::remote_ui::write_remote_status(
                &surface.terminal,
                "Failed to start remote connection.",
            );
            log::warn!("failed to start remote connection manager: {error}");
        }
    }
}

fn steps_to(tabs: &[WindowId], tab: WindowId, beside: Beside) -> isize {
    let Some(from) = tabs.iter().position(|id| *id == tab) else {
        return 0;
    };
    let others = tabs.iter().filter(|id| **id != tab);
    let to = match beside {
        Beside::After(before) => others
            .clone()
            .position(|id| *id == before)
            .map(|index| index + 1),
        Beside::Before(after) => others.clone().position(|id| *id == after),
    };
    to.map_or(0, |to| to as isize - from as isize)
}
