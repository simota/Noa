//! The windows of one remote device as local tabs
//! (`docs/specs/remote-control.md` §5.1, §5.4).

use std::cmp::Reverse;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use noa_ipc::layout::{
    ApplyLayoutParams, FloatLayout, FloatState, LayoutChange, LayoutNode, MAX_SPLIT_PATH_LEN,
    SplitChild, SplitOrientation as HostOrientation, TabLayout, WindowLayout,
};

use crate::split_tree::{MAX_PANES_PER_TAB, PaneId, SplitOrientation, SplitTree};

#[cfg(test)]
mod tests;

pub type HostWindowId = u64;
pub type HostTabId = u64;
pub type HostPaneId = u64;

#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    OpenWindow {
        window: HostWindowId,
    },
    OpenTab {
        window: HostWindowId,
        tab: HostTabId,
        index: usize,
        panes: TabPanes,
    },
    MoveTab {
        tab: HostTabId,
        window: HostWindowId,
        index: usize,
    },
    CloseTab {
        tab: HostTabId,
    },
    CloseWindow {
        window: HostWindowId,
    },
    SetPanes {
        tab: HostTabId,
        panes: TabPanes,
    },
    SetTitle {
        tab: HostTabId,
        title: String,
    },
    SetOperator {
        tab: HostTabId,
        device: Option<String>,
    },
    AttachPane {
        pane: HostPaneId,
        local: PaneId,
    },
    DropPane {
        pane: HostPaneId,
        local: PaneId,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct TabPanes {
    pub tree: SplitTree,
    pub float_filling_the_tab: Option<FloatState>,
    pub floats: Vec<MirrorFloat>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MirrorFloat {
    pub pane: PaneId,
    pub state: FloatState,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Changes {
    pub steps: Vec<Step>,
    pub refused: Vec<RefusedWindow>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefusedWindow {
    pub window: HostWindowId,
    pub fault: LayoutFault,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayoutFault {
    PaneTwice(HostPaneId),
    TabTwice(HostTabId),
    FractionOutOfRange(HostTabId),
    TreeTooDeep(HostTabId),
    TooManyPanes(HostTabId),
}

impl fmt::Display for LayoutFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PaneTwice(pane) => write!(f, "pane {pane} is in more than one place"),
            Self::TabTwice(tab) => write!(f, "tab {tab} is in more than one place"),
            Self::FractionOutOfRange(tab) => {
                write!(f, "tab {tab} has a ratio or a float outside 0 to 1")
            }
            Self::TreeTooDeep(tab) => {
                write!(f, "tab {tab} is split deeper than {MAX_SPLIT_PATH_LEN}")
            }
            Self::TooManyPanes(tab) => {
                write!(f, "tab {tab} is split into more than {MAX_PANES_PER_TAB}")
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HiddenPane {
    pub window: HostWindowId,
    pub tab: HostTabId,
    pub tab_title: String,
    pub tab_index: usize,
    pub pane: HostPaneId,
    pub pane_index: usize,
}

pub struct DeviceMirror {
    instance: String,
    windows: BTreeMap<HostWindowId, HeldWindow>,
    hidden: BTreeMap<HostPaneId, HiddenBy>,
    shown: Shown,
    allocate: Box<dyn FnMut() -> PaneId + Send>,
    batches: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HiddenBy {
    ItsOwnClose,
    TheLastSplitOfItsTab,
}

struct HeldWindow {
    layout: WindowLayout,
    arrived_in_batch: u64,
}

impl DeviceMirror {
    pub fn new(
        instance: impl Into<String>,
        allocate: impl FnMut() -> PaneId + Send + 'static,
    ) -> Self {
        Self {
            instance: instance.into(),
            windows: BTreeMap::new(),
            hidden: BTreeMap::new(),
            shown: Shown::default(),
            allocate: Box::new(allocate),
            batches: 0,
        }
    }

    pub fn receive(&mut self, layouts: Vec<WindowLayout>, removed: &[HostWindowId]) -> Changes {
        for window in removed {
            self.windows.remove(window);
        }
        let refused = self.hold(layouts);
        self.forget_closed_panes();
        Changes {
            steps: self.show(),
            refused,
        }
    }

    pub fn replace(&mut self, all: Vec<WindowLayout>, instance: &str) -> Changes {
        let mut steps = Vec::new();
        if self.instance != instance {
            self.instance = instance.to_owned();
            self.windows.clear();
            self.hidden.clear();
            steps = self.show();
        }
        let listed: BTreeSet<HostWindowId> =
            all.iter().map(|window| window.window_group_id.0).collect();
        self.windows.retain(|window, _| listed.contains(window));
        let refused = self.hold(all);
        self.forget_closed_panes();
        steps.extend(self.show());
        Changes { steps, refused }
    }

    pub fn hide(&mut self, pane: HostPaneId) -> Vec<Step> {
        if let Some((splits, floats)) = self.panes_beside(pane) {
            let shows_a_split = |mirror: &Self| {
                splits
                    .iter()
                    .any(|split| !mirror.hidden.contains_key(split))
            };
            let had_a_split = shows_a_split(self);
            self.hidden.insert(pane, HiddenBy::ItsOwnClose);
            if had_a_split && !shows_a_split(self) {
                for float in floats {
                    self.hidden
                        .entry(float)
                        .or_insert(HiddenBy::TheLastSplitOfItsTab);
                }
            }
        }
        self.show()
    }

    pub fn reveal(&mut self, pane: HostPaneId) -> Vec<Step> {
        let was_hidden = self.hidden.remove(&pane).is_some();
        if was_hidden
            && let Some((splits, floats)) = self.panes_beside(pane)
            && splits.contains(&pane)
        {
            for float in floats {
                if self.hidden.get(&float) == Some(&HiddenBy::TheLastSplitOfItsTab) {
                    self.hidden.remove(&float);
                }
            }
        }
        self.show()
    }

    pub fn reveal_window(&mut self, window: HostWindowId) -> Vec<Step> {
        let places = self.places();
        let revealed: Vec<HostPaneId> = self
            .placed_tabs(&places)
            .filter(|(owner, _, _)| *owner == window)
            .flat_map(|(_, _, tab)| {
                tab_panes(tab)
                    .into_iter()
                    .filter(|pane| places.holds(tab, *pane))
            })
            .collect();
        for pane in &revealed {
            self.hidden.remove(pane);
        }
        self.show()
    }

    pub fn hidden(&self) -> Vec<HiddenPane> {
        let places = self.places();
        let mut hidden = Vec::new();
        for (window, tab_index, tab) in self.placed_tabs(&places) {
            for (pane_index, pane) in tab_panes(tab).into_iter().enumerate() {
                if places.holds(tab, pane) && self.hidden.contains_key(&pane) {
                    hidden.push(HiddenPane {
                        window,
                        tab: tab.window_id.0,
                        tab_title: tab.title.clone(),
                        tab_index,
                        pane,
                        pane_index,
                    });
                }
            }
        }
        hidden
    }

    pub fn windows(&self) -> impl Iterator<Item = &WindowLayout> {
        self.windows.values().map(|held| &held.layout)
    }

    pub fn local_pane(&self, pane: HostPaneId) -> Option<PaneId> {
        self.shown.panes.get(&pane).copied()
    }

    pub fn divider_change(
        &self,
        tab: HostTabId,
        local_path: &[SplitChild],
        ratio: f32,
    ) -> Option<ApplyLayoutParams> {
        let places = self.places();
        let (window, _, layout) = self
            .placed_tabs(&places)
            .find(|(_, _, candidate)| candidate.window_id.0 == tab)?;
        let shows_any = |node: &LayoutNode| {
            split_panes([node])
                .into_iter()
                .any(|pane| places.holds(layout, pane) && !self.hidden.contains_key(&pane))
        };
        let mut local_steps = local_path.iter();
        let mut path = Vec::new();
        let mut node = layout.root.as_ref()?;
        loop {
            let LayoutNode::Split { first, second, .. } = node else {
                return None;
            };
            let child = match (shows_any(first), shows_any(second)) {
                (true, true) => match local_steps.next() {
                    Some(child) => *child,
                    None => break,
                },
                (true, false) => SplitChild::First,
                (false, true) => SplitChild::Second,
                (false, false) => return None,
            };
            path.push(child);
            node = match child {
                SplitChild::First => first,
                SplitChild::Second => second,
            };
        }
        Some(ApplyLayoutParams {
            window_group_id: window.into(),
            expected_revision: Some(self.windows[&window].layout.revision),
            change: LayoutChange::SetRatio {
                window_id: tab.into(),
                path,
                ratio: f64::from(ratio),
            },
        })
    }

    fn hold(&mut self, layouts: Vec<WindowLayout>) -> Vec<RefusedWindow> {
        self.batches += 1;
        let mut claims = Claims::default();
        let mut refused = Vec::new();
        for layout in layouts {
            let window = layout.window_group_id.0;
            let held = self.windows.get_mut(&window);
            if held
                .as_ref()
                .is_some_and(|held| layout.revision < held.layout.revision)
            {
                drop_without_recursion(layout);
                continue;
            }
            if let Err(fault) = claims.add(&layout) {
                refused.push(RefusedWindow { window, fault });
                drop_without_recursion(layout);
                continue;
            }
            match held {
                Some(held) if held.layout.revision == layout.revision => {
                    refresh(&mut held.layout, &layout);
                }
                _ => {
                    self.windows.insert(
                        window,
                        HeldWindow {
                            layout,
                            arrived_in_batch: self.batches,
                        },
                    );
                }
            }
        }
        refused
    }

    fn forget_closed_panes(&mut self) {
        let open: BTreeSet<HostPaneId> = self
            .windows()
            .flat_map(|window| &window.tabs)
            .flat_map(tab_panes)
            .collect();
        self.hidden.retain(|pane, _| open.contains(pane));
    }

    fn places(&self) -> Places {
        let mut newest_first: Vec<&HeldWindow> = self.windows.values().collect();
        newest_first.sort_by_key(|held| Reverse(held.arrived_in_batch));
        let mut places = Places::default();
        for held in newest_first {
            for tab in &held.layout.tabs {
                if let Entry::Vacant(entry) = places.window_of_tab.entry(tab.window_id.0) {
                    entry.insert(held.layout.window_group_id.0);
                    for pane in tab_panes(tab) {
                        places.tab_of_pane.entry(pane).or_insert(tab.window_id.0);
                    }
                }
            }
        }
        places
    }

    fn placed_tabs<'a>(
        &'a self,
        places: &'a Places,
    ) -> impl Iterator<Item = (HostWindowId, usize, &'a TabLayout)> {
        self.windows.iter().flat_map(move |(window, held)| {
            held.layout
                .tabs
                .iter()
                .enumerate()
                .filter(move |(_, tab)| places.window_of_tab[&tab.window_id.0] == *window)
                .map(move |(index, tab)| (*window, index, tab))
        })
    }

    fn panes_beside(&self, pane: HostPaneId) -> Option<(Vec<HostPaneId>, Vec<HostPaneId>)> {
        let places = self.places();
        let (_, _, tab) = self
            .placed_tabs(&places)
            .find(|(_, _, tab)| places.holds(tab, pane))?;
        let mut splits = split_panes(&tab.root);
        splits.retain(|split| places.holds(tab, *split));
        let mut floats: Vec<HostPaneId> = tab.floats.iter().map(|float| float.pane_id.0).collect();
        floats.retain(|float| places.holds(tab, *float));
        Some((splits, floats))
    }

    fn show(&mut self) -> Vec<Step> {
        let places = self.places();
        let mut next = Shown::default();
        for pane in places.tab_of_pane.keys() {
            if self.hidden.contains_key(pane) {
                continue;
            }
            let local = match self.shown.panes.get(pane) {
                Some(local) => *local,
                None => (self.allocate)(),
            };
            next.panes.insert(*pane, local);
        }
        for (window, _, tab) in self.placed_tabs(&places) {
            let local = |pane: HostPaneId| {
                next.panes
                    .get(&pane)
                    .copied()
                    .filter(|_| places.holds(tab, pane))
            };
            let mut floats: Vec<MirrorFloat> = tab
                .floats
                .iter()
                .filter_map(|float| Some(local_float(float, local(float.pane_id.0)?)))
                .collect();
            let tree = tab.root.as_ref().and_then(|root| local_tree(root, &local));
            let (tree, float_filling_the_tab) = match tree {
                Some(tree) => (tree, None),
                None if floats.is_empty() => continue,
                None => {
                    let float = floats.remove(0);
                    (SplitTree::leaf(float.pane), Some(float.state))
                }
            };
            next.tabs.insert(
                tab.window_id.0,
                ShownTab {
                    panes: TabPanes {
                        tree,
                        float_filling_the_tab,
                        floats,
                    },
                    title: tab.title.clone(),
                    operated_by: tab.operated_by.clone(),
                },
            );
            next.windows
                .entry(window)
                .or_default()
                .push(tab.window_id.0);
        }
        let steps = self.shown.steps_to(&next);
        self.shown = next;
        steps
    }
}

#[derive(Default)]
struct Places {
    window_of_tab: BTreeMap<HostTabId, HostWindowId>,
    tab_of_pane: BTreeMap<HostPaneId, HostTabId>,
}

impl Places {
    fn holds(&self, tab: &TabLayout, pane: HostPaneId) -> bool {
        self.tab_of_pane.get(&pane) == Some(&tab.window_id.0)
    }
}

#[derive(Default)]
struct Claims {
    window_of_tab: BTreeMap<HostTabId, HostWindowId>,
    window_of_pane: BTreeMap<HostPaneId, HostWindowId>,
}

impl Claims {
    fn add(&mut self, layout: &WindowLayout) -> Result<(), LayoutFault> {
        let window = layout.window_group_id.0;
        let claimed_by_other =
            |owner: Option<&HostWindowId>| owner.is_some_and(|owner| *owner != window);
        let mut tabs = BTreeSet::new();
        let mut panes = BTreeSet::new();
        for tab in &layout.tabs {
            let id = tab.window_id.0;
            check_fractions_and_size(tab)?;
            if !tabs.insert(id) || claimed_by_other(self.window_of_tab.get(&id)) {
                return Err(LayoutFault::TabTwice(id));
            }
            for pane in tab_panes(tab) {
                if !panes.insert(pane) || claimed_by_other(self.window_of_pane.get(&pane)) {
                    return Err(LayoutFault::PaneTwice(pane));
                }
            }
        }
        self.window_of_tab
            .extend(tabs.into_iter().map(|tab| (tab, window)));
        self.window_of_pane
            .extend(panes.into_iter().map(|pane| (pane, window)));
        Ok(())
    }
}

fn check_fractions_and_size(tab: &TabLayout) -> Result<(), LayoutFault> {
    let id = tab.window_id.0;
    let is_fraction = |value: &f64| (0.0..=1.0).contains(value);
    let mut panes = 0;
    let mut nodes: Vec<_> = tab.root.iter().map(|root| (root, 0)).collect();
    while let Some((node, depth)) = nodes.pop() {
        if depth > MAX_SPLIT_PATH_LEN {
            return Err(LayoutFault::TreeTooDeep(id));
        }
        match node {
            LayoutNode::Pane { .. } => panes += 1,
            LayoutNode::Split {
                first,
                ratio,
                second,
                ..
            } => {
                if !is_fraction(ratio) {
                    return Err(LayoutFault::FractionOutOfRange(id));
                }
                nodes.push((second, depth + 1));
                nodes.push((first, depth + 1));
            }
        }
    }
    if panes > MAX_PANES_PER_TAB {
        return Err(LayoutFault::TooManyPanes(id));
    }
    let floats_fit = tab
        .floats
        .iter()
        .all(|float| [float.x, float.y, float.w, float.h].iter().all(is_fraction));
    if !floats_fit {
        return Err(LayoutFault::FractionOutOfRange(id));
    }
    Ok(())
}

fn drop_without_recursion(layout: WindowLayout) {
    let mut nodes: Vec<LayoutNode> = layout.tabs.into_iter().filter_map(|tab| tab.root).collect();
    while let Some(node) = nodes.pop() {
        if let LayoutNode::Split { first, second, .. } = node {
            nodes.push(*first);
            nodes.push(*second);
        }
    }
}

fn refresh(held: &mut WindowLayout, update: &WindowLayout) {
    let mut sizes = BTreeMap::new();
    for tab in &update.tabs {
        for_each_split_pane(&tab.root, |pane, size| {
            sizes.insert(pane, size);
        });
        for float in &tab.floats {
            sizes.insert(float.pane_id.0, (float.cols, float.rows));
        }
    }
    for tab in &mut held.tabs {
        if let Some(new) = update
            .tabs
            .iter()
            .find(|new| new.window_id == tab.window_id)
        {
            tab.title.clone_from(&new.title);
            tab.operated_by.clone_from(&new.operated_by);
            tab.auto_approve = new.auto_approve;
        }
        if let Some(root) = &mut tab.root {
            resize_split_panes(root, &sizes);
        }
        for float in &mut tab.floats {
            if let Some(size) = sizes.get(&float.pane_id.0) {
                (float.cols, float.rows) = *size;
            }
        }
    }
}

fn resize_split_panes(node: &mut LayoutNode, sizes: &BTreeMap<HostPaneId, (u32, u32)>) {
    match node {
        LayoutNode::Pane {
            cols,
            pane_id,
            rows,
        } => {
            if let Some(size) = sizes.get(&pane_id.0) {
                (*cols, *rows) = *size;
            }
        }
        LayoutNode::Split { first, second, .. } => {
            resize_split_panes(first, sizes);
            resize_split_panes(second, sizes);
        }
    }
}

fn for_each_split_pane<'a>(
    root: impl IntoIterator<Item = &'a LayoutNode>,
    mut visit: impl FnMut(HostPaneId, (u32, u32)),
) {
    let mut nodes: Vec<_> = root.into_iter().collect();
    while let Some(node) = nodes.pop() {
        match node {
            LayoutNode::Pane {
                cols,
                pane_id,
                rows,
            } => visit(pane_id.0, (*cols, *rows)),
            LayoutNode::Split { first, second, .. } => {
                nodes.push(second);
                nodes.push(first);
            }
        }
    }
}

fn split_panes<'a>(root: impl IntoIterator<Item = &'a LayoutNode>) -> Vec<HostPaneId> {
    let mut panes = Vec::new();
    for_each_split_pane(root, |pane, _| panes.push(pane));
    panes
}

pub(crate) fn tab_panes(tab: &TabLayout) -> Vec<HostPaneId> {
    let mut panes = split_panes(&tab.root);
    panes.extend(tab.floats.iter().map(|float| float.pane_id.0));
    panes
}

fn local_tree(
    node: &LayoutNode,
    local: &impl Fn(HostPaneId) -> Option<PaneId>,
) -> Option<SplitTree> {
    match node {
        LayoutNode::Pane { pane_id, .. } => local(pane_id.0).map(SplitTree::leaf),
        LayoutNode::Split {
            first,
            orientation,
            ratio,
            second,
        } => match (local_tree(first, local), local_tree(second, local)) {
            (Some(first), Some(second)) => {
                let orientation = match orientation {
                    HostOrientation::Horizontal => SplitOrientation::Horizontal,
                    HostOrientation::Vertical => SplitOrientation::Vertical,
                };
                Some(SplitTree::split(orientation, *ratio as f32, first, second))
            }
            (first, second) => first.or(second),
        },
    }
}

impl MirrorFloat {
    fn over_the_whole_tab(pane: PaneId) -> Self {
        Self {
            pane,
            state: FloatState::Normal,
            x: 0.0,
            y: 0.0,
            w: 1.0,
            h: 1.0,
        }
    }
}

fn local_float(float: &FloatLayout, pane: PaneId) -> MirrorFloat {
    MirrorFloat {
        pane,
        state: float.state,
        x: float.x,
        y: float.y,
        w: float.w,
        h: float.h,
    }
}

#[derive(Default)]
struct Shown {
    windows: BTreeMap<HostWindowId, Vec<HostTabId>>,
    tabs: BTreeMap<HostTabId, ShownTab>,
    panes: BTreeMap<HostPaneId, PaneId>,
}

struct ShownTab {
    panes: TabPanes,
    title: String,
    operated_by: Option<String>,
}

impl Shown {
    fn steps_to(&self, next: &Shown) -> Vec<Step> {
        let mut steps = Vec::new();
        for (pane, local) in &self.panes {
            if !next.panes.contains_key(pane) {
                steps.push(Step::DropPane {
                    pane: *pane,
                    local: *local,
                });
            }
        }
        let mut order = self.windows.clone();
        self.bring_tabs_in(next, &mut order, &mut steps);
        self.set_panes_after_their_leavers_moved(next, &mut steps);
        for (window, tabs) in &mut order {
            tabs.retain(|tab| {
                let stays = next.tabs.contains_key(tab);
                if !stays {
                    steps.push(Step::CloseTab { tab: *tab });
                }
                stays
            });
            match next.windows.get(window) {
                Some(target) => reorder(*window, tabs, target, &mut steps),
                None => steps.push(Step::CloseWindow { window: *window }),
            }
        }
        for (id, tab) in &next.tabs {
            let old = self.tabs.get(id);
            if old.is_none_or(|old| old.title != tab.title) {
                steps.push(Step::SetTitle {
                    tab: *id,
                    title: tab.title.clone(),
                });
            }
            if old.and_then(|old| old.operated_by.as_ref()) != tab.operated_by.as_ref() {
                steps.push(Step::SetOperator {
                    tab: *id,
                    device: tab.operated_by.clone(),
                });
            }
        }
        for (pane, local) in &next.panes {
            if !self.panes.contains_key(pane) {
                steps.push(Step::AttachPane {
                    pane: *pane,
                    local: *local,
                });
            }
        }
        steps
    }

    fn bring_tabs_in(
        &self,
        next: &Shown,
        order: &mut BTreeMap<HostWindowId, Vec<HostTabId>>,
        steps: &mut Vec<Step>,
    ) {
        for (window, target) in &next.windows {
            if !order.contains_key(window) {
                steps.push(Step::OpenWindow { window: *window });
            }
            let mut tabs = order.remove(window).unwrap_or_default();
            let mut index = 0;
            for tab in target {
                if let Some(position) = tabs.iter().position(|present| present == tab) {
                    index = position + 1;
                    continue;
                }
                if self.tabs.contains_key(tab) {
                    for others in order.values_mut() {
                        others.retain(|other| other != tab);
                    }
                    steps.push(Step::MoveTab {
                        tab: *tab,
                        window: *window,
                        index,
                    });
                } else {
                    steps.push(Step::OpenTab {
                        window: *window,
                        tab: *tab,
                        index,
                        panes: next.tabs[tab].panes.clone(),
                    });
                }
                tabs.insert(index, *tab);
                index += 1;
            }
            order.insert(*window, tabs);
        }
    }

    fn set_panes_after_their_leavers_moved(&self, next: &Shown, steps: &mut Vec<Step>) {
        let home: BTreeMap<u64, HostTabId> = next
            .tabs
            .iter()
            .flat_map(|(id, tab)| {
                tab.panes
                    .locals()
                    .into_iter()
                    .map(|local| (local.get(), *id))
            })
            .collect();
        let mut unset: Vec<HostTabId> = next
            .tabs
            .iter()
            .filter(|(id, tab)| self.tabs.get(id).is_some_and(|old| old.panes != tab.panes))
            .map(|(id, _)| *id)
            .collect();
        let mut not_yet_home: BTreeSet<HostTabId> = unset.iter().copied().collect();
        while !unset.is_empty() {
            let leaving = |tab: HostTabId| -> Vec<PaneId> {
                self.tabs[&tab]
                    .panes
                    .locals()
                    .into_iter()
                    .filter(|local| {
                        home.get(&local.get())
                            .is_some_and(|home| *home != tab && not_yet_home.contains(home))
                    })
                    .collect()
            };
            let ready = unset.iter().position(|tab| leaving(*tab).is_empty());
            let tab = match ready {
                Some(position) => unset.remove(position),
                None => unset
                    .iter()
                    .copied()
                    .find(|tab| not_yet_home.contains(tab))
                    .expect("a tab only waits for a tab that is not set yet"),
            };
            let mut panes = next.tabs[&tab].panes.clone();
            panes.floats.extend(
                leaving(tab)
                    .into_iter()
                    .map(MirrorFloat::over_the_whole_tab),
            );
            steps.push(Step::SetPanes { tab, panes });
            not_yet_home.remove(&tab);
        }
    }
}

impl TabPanes {
    pub(crate) fn locals(&self) -> Vec<PaneId> {
        let mut locals: Vec<PaneId> = self.floats.iter().map(|float| float.pane).collect();
        let mut nodes = vec![&self.tree];
        while let Some(node) = nodes.pop() {
            match node {
                SplitTree::Leaf { pane } => locals.push(*pane),
                SplitTree::Split { first, second, .. } => {
                    nodes.push(second);
                    nodes.push(first);
                }
            }
        }
        locals
    }
}

fn reorder(
    window: HostWindowId,
    tabs: &mut Vec<HostTabId>,
    target: &[HostTabId],
    steps: &mut Vec<Step>,
) {
    for (position, wanted) in target.iter().enumerate() {
        let present = tabs[position];
        if present == *wanted {
            continue;
        }
        let moved_back = (tabs.get(position + 1) == Some(wanted))
            .then(|| target.iter().position(|tab| *tab == present))
            .flatten();
        let (tab, index) = match moved_back {
            Some(index) => (present, index),
            None => (*wanted, position),
        };
        tabs.retain(|other| *other != tab);
        tabs.insert(index, tab);
        steps.push(Step::MoveTab { tab, window, index });
    }
}
