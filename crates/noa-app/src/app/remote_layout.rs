#[cfg(test)]
pub(super) mod tests;
pub(super) mod windowless;

use std::collections::BTreeSet;
use std::hash::{DefaultHasher, Hash, Hasher};

use noa_ipc::layout::{
    ClosingPane, ClosingPaneKind, FloatAction, FloatLayout, FloatState as WireFloatState,
    LayoutApplied, LayoutChange, LayoutNode, PaneSide, SplitChild,
    SplitOrientation as WireOrientation, TabLayout, WindowLayout,
};
use noa_ipc::{IpcError, WireId};

use super::keyboard_owner::move_sessions;
use super::*;
use crate::debounce::Throttle;
use crate::floating::{Float, FloatAnchor, FloatState, MAX_PER_ANCHOR};
use crate::ipc_bridge::IpcShared;
use crate::split_tree::{ChildSide, set_split_ratio};

const EVENT_INTERVAL: Duration = Duration::from_millis(50);

trait LiveTab {
    fn window(&self) -> WindowId;
    fn root(&self) -> &SplitTree;
    fn floats(&self) -> &[Float];
    fn attachable_grid(&self, pane: PaneId) -> Option<GridSize>;
    fn auto_approves(&self) -> bool;
    fn operated_by(&self) -> Option<String>;
    fn applied_title(&self) -> &str;
    fn title(&self) -> String;
}

struct HostTab<'a> {
    app: &'a App,
    window: WindowId,
    state: &'a WindowState,
}

impl<'a> HostTab<'a> {
    fn of(app: &'a App, window: WindowId) -> Option<Self> {
        let state = app.windows.get(&window)?;
        Some(Self { app, window, state })
    }
}

impl LiveTab for HostTab<'_> {
    fn window(&self) -> WindowId {
        self.window
    }

    fn root(&self) -> &SplitTree {
        &self.state.split_tree
    }

    fn floats(&self) -> &[Float] {
        self.state.floats.floats()
    }

    fn attachable_grid(&self, pane: PaneId) -> Option<GridSize> {
        let surface = self.state.surfaces.get(&pane)?;
        (!surface.is_remote()).then_some(surface.grid_size)
    }

    fn auto_approves(&self) -> bool {
        self.state.auto_approve_enabled.load(Ordering::Relaxed)
    }

    fn operated_by(&self) -> Option<String> {
        self.state
            .operating_side
            .operator()
            .map(ToString::to_string)
    }

    fn applied_title(&self) -> &str {
        &self.state.title
    }

    fn title(&self) -> String {
        if !self.state.title.is_empty() {
            return self.state.title.clone();
        }
        self.app
            .resolved_window_title(self.window, self.state.title_override.as_deref())
            .unwrap_or_default()
    }
}

#[derive(Clone, Copy)]
struct FloatShape {
    pane: PaneId,
    anchor: FloatAnchor,
    origin: (f64, f64),
    shown_origin: (f64, f64),
    size: (f64, f64),
    state: FloatState,
    fills_anchor: bool,
}

impl FloatShape {
    fn of(float: &Float) -> Self {
        Self {
            pane: float.id,
            anchor: float.anchor,
            origin: float.origin,
            shown_origin: float.shown_origin(),
            size: float.size,
            state: float.state,
            fills_anchor: float.state == FloatState::Maximized
                || (float.state == FloatState::Collapsed && float.maximized_before_collapse),
        }
    }

    fn area(&self, root: &SplitTree) -> Area {
        let anchor = match self.anchor {
            FloatAnchor::Pane(pane) => Area::WHOLE.of_pane(root, pane).unwrap_or(Area::WHOLE),
            FloatAnchor::Tab | FloatAnchor::Window => Area::WHOLE,
        };
        if self.fills_anchor {
            anchor
        } else {
            anchor.part(self.shown_origin, self.size)
        }
    }
}

impl PartialEq for FloatShape {
    fn eq(&self, other: &Self) -> bool {
        (self.pane, self.anchor, self.state, self.fills_anchor)
            == (other.pane, other.anchor, other.state, other.fills_anchor)
            && (self.origin, self.shown_origin, self.size)
                == (other.origin, other.shown_origin, other.size)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Area {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

impl Area {
    const WHOLE: Self = Self {
        x: 0.0,
        y: 0.0,
        w: 1.0,
        h: 1.0,
    };

    fn part(self, origin: (f64, f64), size: (f64, f64)) -> Self {
        Self {
            x: self.x + origin.0 * self.w,
            y: self.y + origin.1 * self.h,
            w: size.0 * self.w,
            h: size.1 * self.h,
        }
    }

    fn of_pane(self, tree: &SplitTree, pane: PaneId) -> Option<Self> {
        match tree {
            SplitTree::Leaf { pane: leaf } => (*leaf == pane).then_some(self),
            SplitTree::Split {
                orientation,
                ratio,
                first,
                second,
            } => {
                let ratio = f64::from(*ratio);
                let (first_area, second_area) = match orientation {
                    SplitOrientation::Horizontal => (
                        self.part((0.0, 0.0), (ratio, 1.0)),
                        self.part((ratio, 0.0), (1.0 - ratio, 1.0)),
                    ),
                    SplitOrientation::Vertical => (
                        self.part((0.0, 0.0), (1.0, ratio)),
                        self.part((0.0, ratio), (1.0, 1.0 - ratio)),
                    ),
                };
                first_area
                    .of_pane(first, pane)
                    .or_else(|| second_area.of_pane(second, pane))
            }
        }
    }
}

struct TabShape {
    window: WindowId,
    root: SplitTree,
    floats: Vec<FloatShape>,
}

impl TabShape {
    fn of(tab: &impl LiveTab) -> Self {
        Self {
            window: tab.window(),
            root: tab.root().clone(),
            floats: tab.floats().iter().map(FloatShape::of).collect(),
        }
    }

    fn is_still(&self, tab: &impl LiveTab) -> bool {
        self.window == tab.window()
            && self.root == *tab.root()
            && self
                .floats
                .iter()
                .copied()
                .eq(tab.floats().iter().map(FloatShape::of))
    }
}

fn hash_facts(tab: &impl LiveTab, hasher: &mut DefaultHasher) {
    fn hash_grids(tab: &impl LiveTab, tree: &SplitTree, hasher: &mut DefaultHasher) {
        match tree {
            SplitTree::Leaf { pane } => hash_grid(tab, *pane, hasher),
            SplitTree::Split { first, second, .. } => {
                hash_grids(tab, first, hasher);
                hash_grids(tab, second, hasher);
            }
        }
    }
    fn hash_grid(tab: &impl LiveTab, pane: PaneId, hasher: &mut DefaultHasher) {
        tab.attachable_grid(pane)
            .map(|grid| (grid.cols, grid.rows))
            .hash(hasher);
    }
    tab.applied_title().hash(hasher);
    tab.auto_approves().hash(hasher);
    tab.operated_by().hash(hasher);
    hash_grids(tab, tab.root(), hasher);
    for float in tab.floats() {
        hash_grid(tab, float.id, hasher);
    }
}

fn wire_tab(tab: &impl LiveTab, pane_ids: &impl Fn(WindowId, PaneId) -> u64) -> Option<TabLayout> {
    let wire_id = |pane| WireId(pane_ids(tab.window(), pane));
    let floats: Vec<_> = tab
        .floats()
        .iter()
        .map(FloatShape::of)
        .filter_map(|float| {
            let grid = tab.attachable_grid(float.pane)?;
            let area = float.area(tab.root());
            Some(FloatLayout {
                cols: grid.cols.into(),
                rows: grid.rows.into(),
                pane_id: wire_id(float.pane),
                state: match float.state {
                    FloatState::Normal => WireFloatState::Normal,
                    FloatState::Collapsed => WireFloatState::Collapsed,
                    FloatState::Maximized => WireFloatState::Maximized,
                },
                x: area.x,
                y: area.y,
                w: area.w,
                h: area.h,
            })
        })
        .collect();
    let root = wire_node(tab, tab.root(), &wire_id);
    if root.is_none() && floats.is_empty() {
        return None;
    }
    Some(TabLayout {
        auto_approve: tab.auto_approves(),
        floats,
        operated_by: tab.operated_by(),
        root,
        title: tab.title(),
        unlisted_splits: !every_split_is_listed(tab, tab.root()),
        window_id: u64::from(tab.window()).into(),
    })
}

fn wire_node(
    tab: &impl LiveTab,
    tree: &SplitTree,
    wire_id: &impl Fn(PaneId) -> WireId,
) -> Option<LayoutNode> {
    match tree {
        SplitTree::Leaf { pane } => tab.attachable_grid(*pane).map(|grid| LayoutNode::Pane {
            cols: grid.cols.into(),
            pane_id: wire_id(*pane),
            rows: grid.rows.into(),
        }),
        SplitTree::Split {
            orientation,
            ratio,
            first,
            second,
        } => match (
            wire_node(tab, first, wire_id),
            wire_node(tab, second, wire_id),
        ) {
            (Some(first), Some(second)) => Some(LayoutNode::Split {
                first: Box::new(first),
                orientation: match orientation {
                    SplitOrientation::Horizontal => WireOrientation::Horizontal,
                    SplitOrientation::Vertical => WireOrientation::Vertical,
                },
                ratio: f64::from(*ratio),
                second: Box::new(second),
            }),
            (first, second) => first.or(second),
        },
    }
}

fn every_split_is_listed(tab: &impl LiveTab, tree: &SplitTree) -> bool {
    match tree {
        SplitTree::Leaf { pane } => tab.attachable_grid(*pane).is_some(),
        SplitTree::Split { first, second, .. } => {
            every_split_is_listed(tab, first) && every_split_is_listed(tab, second)
        }
    }
}

fn path_in_tree(tab: &impl LiveTab, listed_path: &[SplitChild]) -> Option<Vec<ChildSide>> {
    fn is_listed(tab: &impl LiveTab, tree: &SplitTree) -> bool {
        match tree {
            SplitTree::Leaf { pane } => tab.attachable_grid(*pane).is_some(),
            SplitTree::Split { first, second, .. } => {
                is_listed(tab, first) || is_listed(tab, second)
            }
        }
    }
    let mut steps = listed_path.iter();
    let mut path = Vec::new();
    let mut node = tab.root();
    loop {
        let SplitTree::Split { first, second, .. } = node else {
            return None;
        };
        let side = match (is_listed(tab, first), is_listed(tab, second)) {
            (true, true) => match steps.next() {
                Some(SplitChild::First) => ChildSide::First,
                Some(SplitChild::Second) => ChildSide::Second,
                None => return Some(path),
            },
            (true, false) => ChildSide::First,
            (false, _) => ChildSide::Second,
        };
        path.push(side);
        node = match side {
            ChildSide::First => first,
            ChildSide::Second => second,
        };
    }
}

#[derive(Clone, Copy)]
struct PlacedTab {
    group: WindowGroupId,
    window: WindowId,
    place: usize,
}

struct OrderedTab {
    group_rank: usize,
    index: usize,
    tab: PlacedTab,
}

struct WindowTrack {
    group: WindowGroupId,
    revision: u64,
    tabs: Vec<TabShape>,
    facts: u64,
    listed: Option<WindowLayout>,
    unsent: bool,
    is_queued: bool,
}

impl WindowTrack {
    fn new(group: WindowGroupId) -> Self {
        Self {
            group,
            revision: 0,
            tabs: Vec::new(),
            facts: 0,
            listed: None,
            unsent: false,
            is_queued: false,
        }
    }

    fn refresh<T: LiveTab>(
        &mut self,
        tabs: &[OrderedTab],
        live: &impl Fn(WindowId) -> Option<T>,
        pane_ids: &impl Fn(WindowId, PaneId) -> u64,
    ) -> bool {
        let live_tabs = || tabs.iter().filter_map(|placed| live(placed.tab.window));
        let is_still = self.tabs.len() == tabs.len()
            && self
                .tabs
                .iter()
                .zip(live_tabs())
                .all(|(known, tab)| known.is_still(&tab));
        if !is_still {
            self.tabs = live_tabs().map(|tab| TabShape::of(&tab)).collect();
            self.revision += 1;
        }
        let mut hasher = DefaultHasher::new();
        live_tabs().for_each(|tab| hash_facts(&tab, &mut hasher));
        let facts = hasher.finish();
        if is_still && facts == self.facts {
            return false;
        }
        self.facts = facts;
        let tabs: Vec<_> = live_tabs()
            .filter_map(|tab| wire_tab(&tab, pane_ids))
            .collect();
        let listed = (!tabs.is_empty()).then(|| WindowLayout {
            revision: self.revision,
            tabs,
            window_group_id: self.group.0.into(),
        });
        if listed == self.listed {
            return false;
        }
        self.unsent = listed.is_some();
        self.listed = listed;
        true
    }
}

#[derive(Default)]
struct LayoutEvents {
    windows: Vec<WindowLayout>,
    closed: Vec<u64>,
    next: Option<Instant>,
}

pub(super) struct RemoteLayout {
    order: Vec<OrderedTab>,
    windows: Vec<WindowTrack>,
    closed: Vec<u64>,
    queued_closed: BTreeSet<u64>,
    events: Throttle<()>,
    is_published: bool,
}

impl Default for RemoteLayout {
    fn default() -> Self {
        Self {
            order: Vec::new(),
            windows: Vec::new(),
            closed: Vec::new(),
            queued_closed: BTreeSet::new(),
            events: Throttle::new(EVENT_INTERVAL),
            is_published: false,
        }
    }
}

impl RemoteLayout {
    fn refresh<T: LiveTab>(
        &mut self,
        tabs: impl Iterator<Item = PlacedTab>,
        live: impl Fn(WindowId) -> Option<T>,
        pane_ids: impl Fn(WindowId, PaneId) -> u64,
    ) -> Option<Vec<WindowLayout>> {
        self.order.clear();
        for (index, tab) in tabs.enumerate() {
            let first_of_group = self.order.iter().find(|known| known.tab.group == tab.group);
            let group_rank = first_of_group.map_or(index, |known| known.group_rank);
            self.order.push(OrderedTab {
                group_rank,
                index,
                tab,
            });
        }
        self.order
            .sort_unstable_by_key(|ordered| (ordered.group_rank, ordered.tab.place, ordered.index));

        let mut changed = !std::mem::replace(&mut self.is_published, true);
        let mut live_windows = 0;
        for tabs in self.order.chunk_by(|a, b| a.tab.group == b.tab.group) {
            let group = tabs[0].tab.group;
            let known = &mut self.windows[live_windows..];
            match known.iter().position(|window| window.group == group) {
                Some(0) => {}
                Some(ahead) => {
                    known[..=ahead].rotate_right(1);
                    changed = true;
                }
                None => self.windows.insert(live_windows, WindowTrack::new(group)),
            }
            let window = &mut self.windows[live_windows];
            let was_listed = window.listed.is_some();
            if window.refresh(tabs, &live, &pane_ids) {
                changed = true;
                if was_listed && window.listed.is_none() {
                    self.closed.push(group.0);
                }
            }
            live_windows += 1;
        }
        for gone in self.windows.drain(live_windows..) {
            if gone.listed.is_some() {
                self.closed.push(gone.group.0);
                changed = true;
            }
        }
        changed.then(|| {
            self.windows
                .iter()
                .filter_map(|window| window.listed.clone())
                .collect()
        })
    }

    fn withdraw(&mut self) -> bool {
        std::mem::take(&mut self.is_published)
    }

    fn has_news(&self) -> bool {
        !self.closed.is_empty() || self.windows.iter().any(|window| window.unsent)
    }

    fn take_events(&mut self, has_subscribers: bool, now: Instant) -> LayoutEvents {
        let has_new = has_subscribers && self.has_news();
        let closed = std::mem::take(&mut self.closed);
        if has_subscribers {
            self.queued_closed.extend(closed);
        }
        for window in &mut self.windows {
            window.is_queued |= std::mem::take(&mut window.unsent) && has_subscribers;
        }
        let due = if has_new {
            self.events.submit((), now)
        } else {
            self.events.poll(now)
        };
        let mut events = LayoutEvents {
            next: self.events.next_deadline(),
            ..LayoutEvents::default()
        };
        if due.is_some() {
            for window in &mut self.windows {
                if std::mem::take(&mut window.is_queued) {
                    events.windows.extend(window.listed.clone());
                }
            }
            events.closed = std::mem::take(&mut self.queued_closed)
                .into_iter()
                .filter(|&group| self.listed(group).is_none())
                .collect();
        }
        events
    }

    fn publish(
        &mut self,
        listing: Option<Vec<WindowLayout>>,
        shared: &Mutex<IpcShared>,
        broadcaster: &noa_ipc::Broadcaster,
    ) -> Option<Instant> {
        if let Some(windows) = listing {
            shared.lock().windows = Some(Arc::new(windows));
        }
        let has_subscribers = self.has_news() && broadcaster.has_layout_subscribers();
        let events = self.take_events(has_subscribers, Instant::now());
        if !(events.windows.is_empty() && events.closed.is_empty()) {
            broadcaster.broadcast_layout(events.windows, events.closed);
        }
        events.next
    }

    fn listed(&self, group: u64) -> Option<&WindowLayout> {
        self.windows
            .iter()
            .find(|window| window.group.0 == group)?
            .listed
            .as_ref()
    }

    fn revision(&self, group: u64) -> Option<u64> {
        self.listed(group).map(|window| window.revision)
    }

    fn revision_after(&self, group: u64, moved_to: Option<u64>, before: u64) -> u64 {
        self.revision(group)
            .or_else(|| self.revision(moved_to?))
            .unwrap_or(before)
    }

    fn check(&self, group: u64, expected_revision: Option<u64>) -> Result<u64, IpcError> {
        let current = self.revision(group).ok_or(IpcError::UnknownPane)?;
        match expected_revision {
            Some(expected) if expected != current => Err(IpcError::StaleRevision { current }),
            _ => Ok(current),
        }
    }

    fn tab(&self, group: u64, window: WireId) -> Result<WindowId, IpcError> {
        self.listed(group)
            .filter(|listed| listed.tabs.iter().any(|tab| tab.window_id == window))
            .map(|_| WindowId::from(window.0))
            .ok_or(IpcError::UnknownPane)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Closes {
    Pane(WindowId, PaneId),
    Tab(WindowId),
}

impl Closes {
    fn for_pane(window: WindowId, pane: PaneId, is_float: bool, splits: usize) -> Self {
        if close_targets_pane(is_float, splits) {
            Self::Pane(window, pane)
        } else {
            Self::Tab(window)
        }
    }
}

trait ClosingHost {
    fn ordinary_tab_count(&self) -> usize;
    fn panes_ending_with(&self, closes: Closes) -> Vec<ClosingPane>;
}

fn close_from_afar<H: ClosingHost>(
    host: &mut H,
    closes: Closes,
    confirmed: Option<&[ClosingPane]>,
    carry_out: impl FnOnce(&mut H),
) -> Result<(), IpcError> {
    if matches!(closes, Closes::Tab(_)) && host.ordinary_tab_count() <= 1 {
        return Err(IpcError::LastPane);
    }
    let panes = host.panes_ending_with(closes);
    let is_agreed = match confirmed {
        Some(named) => panes
            .iter()
            .all(|pane| named.iter().any(|known| known.pane_id == pane.pane_id)),
        None => !panes.iter().any(|pane| pane.running),
    };
    if !is_agreed {
        return Err(IpcError::ProgramsRunning { panes });
    }
    carry_out(host);
    Ok(())
}

fn direction_of(side: PaneSide) -> Direction {
    match side {
        PaneSide::Left => Direction::Left,
        PaneSide::Right => Direction::Right,
        PaneSide::Up => Direction::Up,
        PaneSide::Down => Direction::Down,
    }
}

fn no_room_for_a_pane() -> IpcError {
    IpcError::LimitReached(format!(
        "no room for another pane there; a tab holds {MAX_PANES_PER_TAB}, a row or column {}",
        split_tree::MAX_PANES_PER_AXIS
    ))
}

fn no_room_for_a_float() -> IpcError {
    IpcError::LimitReached(format!(
        "no room for another floating pane there; an anchor holds {MAX_PER_ANCHOR}"
    ))
}

impl App {
    pub(super) fn sync_remote_layout(&mut self) -> Option<Instant> {
        if !self.ipc_backends.clients.any() {
            if self.remote_layout.withdraw() {
                self.ipc_shared.lock().windows = None;
            }
            return None;
        }
        self.refresh_remote_layout()
    }

    fn refresh_remote_layout(&mut self) -> Option<Instant> {
        let mut layout = std::mem::take(&mut self.remote_layout);
        let listing = layout.refresh(
            self.ordinary_tabs(),
            |window| HostTab::of(self, window),
            |window, pane| self.mint_ipc_pane(window, pane),
        );
        let next = layout.publish(listing, &self.ipc_shared, &self.ipc_broadcaster);
        self.remote_layout = layout;
        next
    }

    fn ordinary_tabs(&self) -> impl Iterator<Item = PlacedTab> {
        self.window_order.iter().filter_map(|&window| {
            let group = self.windows.get(&window)?.group;
            #[cfg(target_os = "macos")]
            let place = match self.group_tab_hosting(group) {
                sidebar::TabHosting::Native => self.native_tab_place(window),
                sidebar::TabHosting::Shared => 0,
            };
            #[cfg(not(target_os = "macos"))]
            let place = 0;
            Some(PlacedTab {
                group,
                window,
                place,
            })
        })
    }

    pub(super) fn apply_remote_layout(
        &mut self,
        event_loop: &ActiveEventLoop,
        group: u64,
        expected_revision: Option<u64>,
        change: LayoutChange,
    ) -> Result<LayoutApplied, IpcError> {
        self.refresh_remote_layout();
        let before = self.remote_layout.check(group, expected_revision)?;
        let moved_pane = match &change {
            LayoutChange::MovePane { pane_id, .. } => Some(pane_id.0),
            _ => None,
        };
        let moved_tab = match &change {
            LayoutChange::MoveTabToNewWindow { window_id } => Some(WindowId::from(window_id.0)),
            _ => None,
        };
        let created = self.change_layout(event_loop, group, change)?;
        let pane_id = created.map(|(window, pane)| WireId::from(self.mint_ipc_pane(window, pane)));
        self.publish_ipc_snapshots();
        let moved_to = moved_tab
            .or_else(|| Some(self.resolve_ipc_pane(moved_pane?).ok()?.0))
            .and_then(|window| Some(self.windows.get(&window)?.group.0));
        let revision = self.remote_layout.revision_after(group, moved_to, before);
        Ok(LayoutApplied { pane_id, revision })
    }

    fn change_layout(
        &mut self,
        event_loop: &ActiveEventLoop,
        group: u64,
        change: LayoutChange,
    ) -> Result<Option<(WindowId, PaneId)>, IpcError> {
        match change {
            LayoutChange::SetRatio {
                window_id,
                path,
                ratio,
            } => {
                self.set_ratio_remotely(self.remote_layout.tab(group, window_id)?, &path, ratio)?
            }
            LayoutChange::Equalize { window_id } => {
                let window = self.remote_layout.tab(group, window_id)?;
                let is_equal = self.windows.get(&window).is_none_or(|state| {
                    let mut equal = state.split_tree.clone();
                    equalize(&mut equal);
                    equal == state.split_tree
                });
                if !is_equal {
                    self.equalize_splits(window);
                }
            }
            LayoutChange::MoveTab { window_id, by } => {
                let window = self.remote_layout.tab(group, window_id)?;
                self.move_tab(window, by as isize, HostFocus::Stays);
            }
            LayoutChange::MoveTabToNewWindow { window_id } => {
                let window = self.remote_layout.tab(group, window_id)?;
                move_sessions(self, &[window], |app| {
                    app.move_tab_to_new_window(event_loop, window, HostFocus::Stays);
                    Ok(())
                })?;
                let group_of = |id| self.windows.get(&id).map(|state| state.group.0);
                let has_siblings = self
                    .window_order
                    .iter()
                    .any(|id| *id != window && group_of(*id) == Some(group));
                if has_siblings && group_of(window) == Some(group) {
                    return Err(IpcError::Internal("the tab could not move".to_string()));
                }
            }
            LayoutChange::MovePane {
                pane_id,
                target_pane_id,
                edge,
            } => {
                let (from, to) = (pane_id, target_pane_id);
                self.move_pane_remotely(event_loop, group, from, to, edge)?
            }
            LayoutChange::SwapPanes {
                pane_id,
                target_pane_id,
            } => self.swap_panes_remotely(group, pane_id, target_pane_id)?,
            LayoutChange::SetTitle { window_id, title } => {
                let window = self.remote_layout.tab(group, window_id)?;
                let title: String = title
                    .iter()
                    .flat_map(|title| title.chars())
                    .filter(|c| !c.is_control())
                    .collect();
                self.set_tab_title(window, &title);
                self.refresh_window_title(window);
            }
            LayoutChange::SetAutoApprove { window_id, on } => {
                let window = self.remote_layout.tab(group, window_id)?;
                if HostTab::of(self, window).is_some_and(|tab| tab.auto_approves() != on) {
                    self.set_tab_auto_approve(window, on);
                }
            }
            LayoutChange::Float { pane_id, action } => {
                return self.float_remotely(self.pane_in_group(group, pane_id)?, action);
            }
            LayoutChange::NewTab { from_pane_id } => {
                let from = self.pane_in_group(group, from_pane_id)?;
                let group = GroupChoice::Existing(WindowGroupId(group));
                return self.open_tab_remotely(event_loop, group, from).map(Some);
            }
            LayoutChange::NewWindow { from_pane_id } => {
                let from = self.pane_in_group(group, from_pane_id)?;
                return self
                    .open_tab_remotely(event_loop, GroupChoice::Fresh, from)
                    .map(Some);
            }
            LayoutChange::Split { from_pane_id, side } => {
                let (window, pane) = self.split_pane_in_group(group, from_pane_id)?;
                let direction = direction_of(side);
                let has_room = self
                    .windows
                    .get(&window)
                    .is_some_and(|state| split_ops::can_split_pane(state, pane, direction));
                if !has_room {
                    return Err(no_room_for_a_pane());
                }
                let created = self
                    .split_pane(window, pane, direction, HostFocus::Stays)
                    .ok_or_else(|| IpcError::Internal("failed to spawn a pane".to_string()))?;
                return Ok(Some((window, created)));
            }
            LayoutChange::ClosePane {
                pane_id,
                confirmed,
                named,
            } => {
                let (window, pane) = self.pane_in_group(group, pane_id)?;
                let state = self
                    .windows
                    .get(&window)
                    .filter(|state| {
                        let surface = state.surfaces.get(&pane);
                        surface.is_some_and(|surface| !surface.is_remote())
                    })
                    .ok_or(IpcError::UnknownPane)?;
                let closes =
                    Closes::for_pane(window, pane, state.is_float(pane), state.pane_count());
                self.close_remotely(event_loop, closes, confirmed.then_some(&named))?;
            }
            LayoutChange::CloseTab {
                window_id,
                confirmed,
                named,
            } => {
                let closes = Closes::Tab(self.remote_layout.tab(group, window_id)?);
                self.close_remotely(event_loop, closes, confirmed.then_some(&named))?;
            }
        }
        Ok(None)
    }

    fn close_remotely(
        &mut self,
        event_loop: &ActiveEventLoop,
        closes: Closes,
        confirmed: Option<&Vec<ClosingPane>>,
    ) -> Result<(), IpcError> {
        let confirmed = confirmed.map(Vec::as_slice);
        close_from_afar(self, closes, confirmed, |app| match closes {
            Closes::Pane(window, pane) => {
                app.close_pane(event_loop, window, pane, HostFocus::Stays);
            }
            Closes::Tab(window) => {
                app.close_tab(event_loop, window, app.focus_when_closing(window));
            }
        })
    }

    fn pane_in_group(&self, group: u64, pane: WireId) -> Result<(WindowId, PaneId), IpcError> {
        let (window, pane) = self.resolve_ipc_pane(pane.0)?;
        self.windows
            .get(&window)
            .filter(|state| state.group.0 == group)
            .map(|_| (window, pane))
            .ok_or(IpcError::UnknownPane)
    }

    fn split_pane_in_group(
        &self,
        group: u64,
        pane: WireId,
    ) -> Result<(WindowId, PaneId), IpcError> {
        let found = self.pane_in_group(group, pane)?;
        self.require_split_pane(found)?;
        Ok(found)
    }

    fn require_split_pane(&self, (window, pane): (WindowId, PaneId)) -> Result<(), IpcError> {
        if self
            .windows
            .get(&window)
            .is_some_and(|state| state.is_float(pane))
        {
            return Err(IpcError::InvalidParams(
                "a floating pane is in no split".to_string(),
            ));
        }
        Ok(())
    }

    fn set_ratio_remotely(
        &mut self,
        window: WindowId,
        listed_path: &[SplitChild],
        ratio: f64,
    ) -> Result<(), IpcError> {
        let bounds = self.window_pane_bounds(window);
        let path = HostTab::of(self, window).and_then(|tab| path_in_tree(&tab, listed_path));
        let changed = path
            .and_then(|path| {
                let tree = &mut self.windows.get_mut(&window)?.split_tree;
                set_split_ratio(tree, bounds, &path, ratio as f32)
            })
            .ok_or_else(|| IpcError::InvalidParams("path does not lead to a split".to_string()))?;
        if changed {
            self.relayout_and_resize_window(window);
            self.update_focused_ime_cursor_area(window);
            self.request_window_redraw(window);
            self.persist_session();
        }
        Ok(())
    }

    fn move_pane_remotely(
        &mut self,
        event_loop: &ActiveEventLoop,
        group: u64,
        pane: WireId,
        target: WireId,
        edge: PaneSide,
    ) -> Result<(), IpcError> {
        let (source_window, pane) = self.split_pane_in_group(group, pane)?;
        let (target_window, target) = self.resolve_ipc_pane(target.0)?;
        if !self.window_order.contains(&target_window) {
            return Err(IpcError::UnknownPane);
        }
        self.require_split_pane((target_window, target))?;
        if pane == target {
            return Err(IpcError::InvalidParams(
                "a pane cannot move beside itself".to_string(),
            ));
        }
        let direction = direction_of(edge);
        move_sessions(self, &[source_window, target_window], |app| {
            let moved = if source_window == target_window {
                app.commit_pane_move(source_window, pane, target, direction, HostFocus::Stays)
            } else {
                app.move_pane_to_tab_at(
                    event_loop,
                    source_window,
                    pane,
                    target_window,
                    DestPlacement::Insert(target, direction),
                    HostFocus::Stays,
                )
            };
            moved.then_some(()).ok_or_else(no_room_for_a_pane)
        })
    }

    fn swap_panes_remotely(
        &mut self,
        group: u64,
        pane: WireId,
        target: WireId,
    ) -> Result<(), IpcError> {
        let (window, pane) = self.split_pane_in_group(group, pane)?;
        let (target_window, target) = self.resolve_ipc_pane(target.0)?;
        if window != target_window || pane == target {
            return Err(IpcError::InvalidParams(
                "only two panes of one tab can swap".to_string(),
            ));
        }
        self.require_split_pane((target_window, target))?;
        move_sessions(self, &[window], |app| {
            app.commit_pane_swap(window, pane, target, HostFocus::Stays)
                .then_some(())
                .ok_or_else(|| IpcError::Internal("the panes could not swap".to_string()))
        })
    }

    fn open_tab_remotely(
        &mut self,
        event_loop: &ActiveEventLoop,
        group: GroupChoice<WindowGroupId>,
        from: (WindowId, PaneId),
    ) -> Result<(WindowId, PaneId), IpcError> {
        self.spawn_tab_behind(event_loop, group, from)
            .ok()
            .and_then(|window| Some((window, self.windows.get(&window)?.focused_pane)))
            .ok_or_else(|| IpcError::Internal("failed to spawn a tab".to_string()))
    }

    fn float_remotely(
        &mut self,
        (window, pane): (WindowId, PaneId),
        action: FloatAction,
    ) -> Result<Option<(WindowId, PaneId)>, IpcError> {
        let Some(geometry) = self.window_float_geometry(window) else {
            return Err(IpcError::NotReady("the window is not ready".to_string()));
        };
        let Some(state) = self.windows.get(&window) else {
            return Err(IpcError::UnknownPane);
        };
        let float = state.floats.get(pane);
        let target = || {
            let named = float.map(|float| float.id);
            state
                .floats
                .action_target(named, &geometry.layout(), geometry.metrics)
        };
        match action {
            FloatAction::New => {
                let anchor =
                    ipc::float_host(pane, float.map(|float| float.anchor), state.split_focus());
                if state.floats.count_on(FloatAnchor::Pane(anchor)) >= MAX_PER_ANCHOR {
                    return Err(no_room_for_a_float());
                }
                let created = self
                    .create_float(
                        window,
                        anchor,
                        floating::Stow::No,
                        floating::float_ipc_exposure(),
                    )
                    .map_err(|reason| {
                        log::warn!("remote layout: the float could not open: {reason}");
                        IpcError::Internal("the float could not open".to_string())
                    })?;
                self.after_float_change(window);
                return Ok(Some((window, created)));
            }
            FloatAction::ToggleFocus => {
                let leaves_its_board = float
                    .is_some_and(|float| float.is_stowed() && float.state != FloatState::Collapsed);
                if leaves_its_board {
                    self.toggle_float_collapse(window, pane, HostFocus::Stays);
                }
            }
            FloatAction::FocusNext | FloatAction::FocusPrevious => {}
            FloatAction::ToggleCollapse => {
                if let Some(target) = target() {
                    self.toggle_float_collapse(window, target, HostFocus::Stays);
                }
            }
            FloatAction::ToggleMaximize => {
                if let Some(target) = target() {
                    self.toggle_float_maximize(window, target);
                }
            }
            FloatAction::CycleAnchor => {
                if let Some(target) = target() {
                    self.try_cycle_float_anchor(window, target)
                        .map_err(|_| no_room_for_a_float())?;
                }
            }
        }
        Ok(None)
    }
}

impl ClosingHost for App {
    fn ordinary_tab_count(&self) -> usize {
        self.window_order.len()
    }

    fn panes_ending_with(&self, closes: Closes) -> Vec<ClosingPane> {
        let mut panes = match closes {
            Closes::Pane(window, pane) => {
                let mut panes = self.floats_closing_with_pane(window, pane);
                panes.push((window, pane));
                panes
            }
            Closes::Tab(window) => self.panes_closing_with_tab(window, floating::CloseScope::Tab),
        };
        panes.sort_unstable_by_key(|(_, pane)| pane.get());
        panes
            .into_iter()
            .filter_map(|(window, pane)| {
                let state = self.windows.get(&window)?;
                let surface = state.surfaces.get(&pane)?;
                let works_for_another = surface
                    .orchestration
                    .as_ref()
                    .is_some_and(|orchestration| orchestration.parent.is_some());
                let running = surface_has_running_program(surface);
                Some(ClosingPane {
                    kind: match (state.is_float(pane), works_for_another) {
                        (false, _) => ClosingPaneKind::Split,
                        (true, false) => ClosingPaneKind::Float,
                        (true, true) => ClosingPaneKind::Worker,
                    },
                    pane_id: self.mint_ipc_pane(window, pane).into(),
                    program: running.then(|| self.program_name(window, pane)).flatten(),
                    running,
                })
            })
            .collect()
    }
}
