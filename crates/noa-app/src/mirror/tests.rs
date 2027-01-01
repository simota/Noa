use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

use noa_ipc::layout::{
    FloatLayout, FloatState, LayoutChange, LayoutNode, SplitChild, SplitOrientation as HostSplit,
    TabLayout, WindowLayout,
};
use noa_ipc::push::QueuedNotification;
use noa_ipc::{Broadcaster, EventMask};

use super::{
    Changes, DeviceMirror, HiddenPane, HostPaneId, HostTabId, HostWindowId, LayoutFault,
    RefusedWindow, Step, TabPanes,
};
use crate::split_tree::{MAX_PANES_PER_TAB, PaneId, SplitOrientation, SplitTree, close_pane};

const INSTANCE: &str = "first start";
const FIRST_LOCAL: u64 = 10_000;

fn mirror() -> DeviceMirror {
    let next = AtomicU64::new(FIRST_LOCAL);
    DeviceMirror::new(INSTANCE, move || {
        PaneId::new(next.fetch_add(1, Ordering::Relaxed))
    })
}

fn pane(id: HostPaneId) -> LayoutNode {
    LayoutNode::Pane {
        cols: 80,
        pane_id: id.into(),
        rows: 24,
    }
}

fn split(ratio: f64, first: LayoutNode, second: LayoutNode) -> LayoutNode {
    LayoutNode::Split {
        first: Box::new(first),
        orientation: HostSplit::Horizontal,
        ratio,
        second: Box::new(second),
    }
}

fn float(id: HostPaneId) -> FloatLayout {
    FloatLayout {
        cols: 40,
        h: 0.5,
        pane_id: id.into(),
        rows: 10,
        state: FloatState::Normal,
        w: 0.25,
        x: 0.125,
        y: 0.75,
    }
}

fn tab(id: HostTabId, root: LayoutNode) -> TabLayout {
    TabLayout {
        auto_approve: false,
        floats: Vec::new(),
        operated_by: None,
        root: Some(root),
        title: format!("tab {id}"),
        window_id: id.into(),
    }
}

fn tab_with_float(id: HostTabId, root: LayoutNode, floating: HostPaneId) -> TabLayout {
    TabLayout {
        floats: vec![float(floating)],
        ..tab(id, root)
    }
}

fn window(id: HostWindowId, revision: u64, tabs: Vec<TabLayout>) -> WindowLayout {
    WindowLayout {
        revision,
        tabs,
        window_group_id: id.into(),
    }
}

fn root(tab: &TabLayout) -> &LayoutNode {
    tab.root.as_ref().expect("the tab shows a split")
}

fn node_panes(node: &LayoutNode) -> Vec<HostPaneId> {
    match node {
        LayoutNode::Pane { pane_id, .. } => vec![pane_id.0],
        LayoutNode::Split { first, second, .. } => [node_panes(first), node_panes(second)].concat(),
    }
}

fn all_panes(tab: &TabLayout) -> Vec<HostPaneId> {
    let mut panes = node_panes(root(tab));
    panes.extend(tab.floats.iter().map(|float| float.pane_id.0));
    panes
}

fn tree_panes(tree: &SplitTree) -> Vec<PaneId> {
    match tree {
        SplitTree::Leaf { pane } => vec![*pane],
        SplitTree::Split { first, second, .. } => [tree_panes(first), tree_panes(second)].concat(),
    }
}

fn map_tree(tree: &SplitTree, to: &impl Fn(PaneId) -> PaneId) -> SplitTree {
    match tree {
        SplitTree::Leaf { pane } => SplitTree::leaf(to(*pane)),
        SplitTree::Split {
            orientation,
            ratio,
            first,
            second,
        } => SplitTree::split(
            *orientation,
            *ratio,
            map_tree(first, to),
            map_tree(second, to),
        ),
    }
}

#[derive(Debug, PartialEq)]
struct TabPicture {
    tab: HostTabId,
    title: String,
    operated_by: Option<String>,
    tree_of_host_ids: SplitTree,
    float_filling_the_tab: Option<FloatState>,
    floats: Vec<(HostPaneId, FloatState, [f64; 4])>,
}

type Picture = BTreeMap<HostWindowId, Vec<TabPicture>>;

struct LocalTab {
    panes: TabPanes,
    title: Option<String>,
    operated_by: Option<String>,
}

#[derive(Default)]
struct LocalWindows {
    windows: BTreeMap<HostWindowId, Vec<HostTabId>>,
    tabs: BTreeMap<HostTabId, LocalTab>,
    attached: HashMap<PaneId, HostPaneId>,
    ever_attached: HashSet<PaneId>,
    kept_interim_places: usize,
}

impl LocalWindows {
    fn run(&mut self, steps: &[Step]) {
        for step in steps {
            self.apply(step);
            let placed: HashSet<PaneId> = self.placed().into_iter().collect();
            for local in self.attached.keys() {
                assert!(
                    placed.contains(local),
                    "{local:?} has no place after {step:?}"
                );
            }
            for tab in self.tabs.values() {
                let splits = tree_panes(&tab.panes.tree).len();
                assert!(splits <= MAX_PANES_PER_TAB, "{splits} splits: {step:?}");
            }
        }
        let placed = self.placed();
        assert_eq!(placed.len(), self.attached.len(), "one place for each pane");
        assert!(placed.iter().all(|local| self.attached.contains_key(local)));
        assert!(self.windows.values().all(|tabs| !tabs.is_empty()));
        let in_windows: Vec<HostTabId> = self.windows.values().flatten().copied().collect();
        assert_eq!(in_windows.len(), self.tabs.len());
        assert!(in_windows.iter().all(|tab| self.tabs.contains_key(tab)));
        let sets = steps.iter().filter_map(|step| match step {
            Step::SetPanes { tab, .. } => Some(*tab),
            _ => None,
        });
        let distinct: HashSet<HostTabId> = sets.clone().collect();
        self.kept_interim_places += sets.count() - distinct.len();
    }

    fn apply(&mut self, step: &Step) {
        match step {
            Step::OpenWindow { window } => {
                assert!(self.windows.insert(*window, Vec::new()).is_none());
            }
            Step::OpenTab {
                window,
                tab,
                index,
                panes,
            } => {
                self.windows.get_mut(window).unwrap().insert(*index, *tab);
                let opened = LocalTab {
                    panes: panes.clone(),
                    title: None,
                    operated_by: None,
                };
                assert!(self.tabs.insert(*tab, opened).is_none());
            }
            Step::MoveTab { tab, window, index } => {
                self.take_tab_out(*tab);
                self.windows.get_mut(window).unwrap().insert(*index, *tab);
            }
            Step::CloseTab { tab } => {
                self.take_tab_out(*tab);
                self.tabs.remove(tab).unwrap();
            }
            Step::CloseWindow { window } => {
                assert_eq!(self.windows.remove(window), Some(Vec::new()));
            }
            Step::SetPanes { tab, panes } => {
                self.tabs.get_mut(tab).unwrap().panes = panes.clone();
            }
            Step::SetTitle { tab, title } => {
                self.tabs.get_mut(tab).unwrap().title = Some(title.clone());
            }
            Step::SetOperator { tab, device } => {
                self.tabs.get_mut(tab).unwrap().operated_by = device.clone();
            }
            Step::AttachPane { pane, local } => {
                assert!(
                    self.ever_attached.insert(*local),
                    "{local:?} attached twice"
                );
                assert!(!self.attached.values().any(|attached| attached == pane));
                self.attached.insert(*local, *pane);
            }
            Step::DropPane { pane, local } => {
                assert_eq!(self.attached.remove(local), Some(*pane));
            }
        }
    }

    fn take_tab_out(&mut self, tab: HostTabId) {
        let tabs = self
            .windows
            .values_mut()
            .find(|tabs| tabs.contains(&tab))
            .unwrap();
        tabs.retain(|other| *other != tab);
    }

    fn placed(&self) -> Vec<PaneId> {
        self.tabs
            .values()
            .flat_map(|tab| {
                let mut panes = tree_panes(&tab.panes.tree);
                panes.extend(tab.panes.floats.iter().map(|float| float.pane));
                panes
            })
            .collect()
    }

    fn picture(&self) -> Picture {
        let host = |local: PaneId| self.attached[&local];
        self.windows
            .iter()
            .map(|(window, tabs)| {
                let tabs = tabs
                    .iter()
                    .map(|id| {
                        let tab = &self.tabs[id];
                        TabPicture {
                            tab: *id,
                            title: tab.title.clone().unwrap(),
                            operated_by: tab.operated_by.clone(),
                            tree_of_host_ids: map_tree(&tab.panes.tree, &|local| {
                                PaneId::new(host(local))
                            }),
                            float_filling_the_tab: tab.panes.float_filling_the_tab,
                            floats: tab
                                .panes
                                .floats
                                .iter()
                                .map(|float| {
                                    (
                                        host(float.pane),
                                        float.state,
                                        [float.x, float.y, float.w, float.h],
                                    )
                                })
                                .collect(),
                        }
                    })
                    .collect();
                (*window, tabs)
            })
            .collect()
    }

    fn trees(&self) -> BTreeMap<HostTabId, SplitTree> {
        self.picture()
            .into_values()
            .flatten()
            .map(|tab| (tab.tab, tab.tree_of_host_ids))
            .collect()
    }
}

fn whole_tree(node: &LayoutNode) -> SplitTree {
    match node {
        LayoutNode::Pane { pane_id, .. } => SplitTree::leaf(PaneId::new(pane_id.0)),
        LayoutNode::Split {
            first,
            orientation,
            ratio,
            second,
        } => SplitTree::split(
            match orientation {
                HostSplit::Horizontal => SplitOrientation::Horizontal,
                HostSplit::Vertical => SplitOrientation::Vertical,
            },
            *ratio as f32,
            whole_tree(first),
            whole_tree(second),
        ),
    }
}

fn has_visible_split(tab: &TabLayout, hidden: &BTreeSet<HostPaneId>) -> bool {
    node_panes(root(tab))
        .iter()
        .any(|pane| !hidden.contains(pane))
}

fn picture_without(windows: &[WindowLayout], hidden: &BTreeSet<HostPaneId>) -> Picture {
    let mut picture = Picture::new();
    for window in windows {
        let tabs: Vec<TabPicture> = window
            .tabs
            .iter()
            .filter_map(|tab| {
                let mut floats: Vec<_> = tab
                    .floats
                    .iter()
                    .filter(|float| !hidden.contains(&float.pane_id.0))
                    .map(|float| {
                        (
                            float.pane_id.0,
                            float.state,
                            [float.x, float.y, float.w, float.h],
                        )
                    })
                    .collect();
                let mut tree = whole_tree(root(tab));
                let mut float_filling_the_tab = None;
                if has_visible_split(tab, hidden) {
                    for pane in node_panes(root(tab)) {
                        if hidden.contains(&pane) {
                            close_pane(&mut tree, PaneId::new(pane));
                        }
                    }
                } else if floats.is_empty() {
                    return None;
                } else {
                    let (pane, state, _) = floats.remove(0);
                    tree = SplitTree::leaf(PaneId::new(pane));
                    float_filling_the_tab = Some(state);
                }
                Some(TabPicture {
                    tab: tab.window_id.0,
                    title: tab.title.clone(),
                    operated_by: tab.operated_by.clone(),
                    tree_of_host_ids: tree,
                    float_filling_the_tab,
                    floats,
                })
            })
            .collect();
        if !tabs.is_empty() {
            picture.insert(window.window_group_id.0, tabs);
        }
    }
    picture
}

struct Bench {
    mirror: DeviceMirror,
    local: LocalWindows,
}

impl Bench {
    fn showing(windows: Vec<WindowLayout>) -> Self {
        let mut bench = Self {
            mirror: mirror(),
            local: LocalWindows::default(),
        };
        bench.receive(windows, &[]);
        bench
    }

    fn receive(&mut self, windows: Vec<WindowLayout>, removed: &[HostWindowId]) -> Vec<Step> {
        let Changes { steps, refused } = self.mirror.receive(windows, removed);
        assert_eq!(refused, []);
        self.ran(steps)
    }

    fn replace(&mut self, windows: Vec<WindowLayout>, instance: &str) -> Vec<Step> {
        let Changes { steps, refused } = self.mirror.replace(windows, instance);
        assert_eq!(refused, []);
        self.ran(steps)
    }

    fn hide(&mut self, pane: HostPaneId) -> Vec<Step> {
        let steps = self.mirror.hide(pane);
        self.ran(steps)
    }

    fn reveal(&mut self, pane: HostPaneId) -> Vec<Step> {
        let steps = self.mirror.reveal(pane);
        self.ran(steps)
    }

    fn ran(&mut self, steps: Vec<Step>) -> Vec<Step> {
        self.local.run(&steps);
        steps
    }

    fn assert_shows(&self, windows: &[WindowLayout], hidden: &[HostPaneId]) {
        let hidden = hidden.iter().copied().collect();
        assert_eq!(self.local.picture(), picture_without(windows, &hidden));
    }

    fn hidden_panes(&self) -> Vec<HostPaneId> {
        self.mirror
            .hidden()
            .into_iter()
            .map(|hidden| hidden.pane)
            .collect()
    }
}

fn attaches_or_drops(steps: &[Step]) -> bool {
    steps
        .iter()
        .any(|step| matches!(step, Step::AttachPane { .. } | Step::DropPane { .. }))
}

fn leaf(local: u64) -> SplitTree {
    SplitTree::leaf(PaneId::new(local))
}

#[test]
fn the_first_layout_opens_everything_and_attaches_each_pane_at_its_place() {
    let mut mirror = mirror();
    let mut operated = tab(10, split(0.25, pane(1), pane(2)));
    operated.operated_by = Some("office-mbp".into());
    let changes = mirror.receive(vec![window(7, 1, vec![operated])], &[]);
    assert_eq!(
        changes,
        Changes {
            steps: vec![
                Step::OpenWindow { window: 7 },
                Step::OpenTab {
                    window: 7,
                    tab: 10,
                    index: 0,
                    panes: TabPanes {
                        float_filling_the_tab: None,
                        tree: SplitTree::split(
                            SplitOrientation::Horizontal,
                            0.25,
                            leaf(FIRST_LOCAL),
                            leaf(FIRST_LOCAL + 1),
                        ),
                        floats: Vec::new(),
                    },
                },
                Step::SetTitle {
                    tab: 10,
                    title: "tab 10".into(),
                },
                Step::SetOperator {
                    tab: 10,
                    device: Some("office-mbp".into()),
                },
                Step::AttachPane {
                    pane: 1,
                    local: PaneId::new(FIRST_LOCAL),
                },
                Step::AttachPane {
                    pane: 2,
                    local: PaneId::new(FIRST_LOCAL + 1),
                },
            ],
            refused: Vec::new(),
        }
    );
}

#[test]
fn a_pane_that_moves_to_another_tab_or_window_keeps_its_local_id() {
    let mut bench = Bench::showing(vec![
        window(
            1,
            1,
            vec![tab(10, split(0.5, pane(1), pane(2))), tab(11, pane(3))],
        ),
        window(2, 1, vec![tab(20, pane(4))]),
    ]);
    let local = bench.mirror.local_pane(1);

    let to_other_tab = window(
        1,
        2,
        vec![tab(10, pane(2)), tab(11, split(0.5, pane(3), pane(1)))],
    );
    let steps = bench.receive(vec![to_other_tab.clone()], &[]);
    assert!(!attaches_or_drops(&steps), "{steps:?}");
    bench.assert_shows(&[to_other_tab, window(2, 1, vec![tab(20, pane(4))])], &[]);

    let to_other_window = [
        window(1, 3, vec![tab(10, pane(2)), tab(11, pane(3))]),
        window(2, 2, vec![tab_with_float(20, pane(4), 1)]),
    ];
    let steps = bench.receive(to_other_window.to_vec(), &[]);
    assert!(!attaches_or_drops(&steps), "{steps:?}");
    bench.assert_shows(&to_other_window, &[]);
    assert_eq!(bench.mirror.local_pane(1), local);
}

#[test]
fn the_last_pane_of_a_tab_moves_before_its_tab_and_window_close() {
    let mut bench = Bench::showing(vec![
        window(1, 1, vec![tab(10, pane(1))]),
        window(2, 1, vec![tab(20, pane(2))]),
    ]);
    let merged = window(2, 2, vec![tab(20, split(0.5, pane(2), pane(1)))]);
    let steps = bench.receive(vec![merged.clone()], &[1]);
    assert!(!attaches_or_drops(&steps), "{steps:?}");
    bench.assert_shows(&[merged], &[]);
}

#[test]
fn tabs_that_trade_panes_never_leave_one_without_a_place() {
    let mut bench = Bench::showing(vec![window(
        1,
        1,
        vec![
            tab(10, pane(1)),
            tab_with_float(11, pane(2), 4),
            tab(12, pane(3)),
        ],
    )]);
    let traded = window(
        1,
        2,
        vec![
            tab(10, split(0.5, pane(2), pane(4))),
            tab(11, pane(3)),
            tab(12, pane(1)),
        ],
    );
    let steps = bench.receive(vec![traded.clone()], &[]);
    assert!(!attaches_or_drops(&steps), "{steps:?}");
    assert_eq!(bench.local.kept_interim_places, 1);
    bench.assert_shows(&[traded], &[]);
}

#[test]
fn tabs_that_trade_many_floats_never_exceed_the_splits_of_a_tab() {
    let crowded = |id, root| TabLayout {
        floats: (100..140).map(float).collect(),
        ..tab(id, root)
    };
    let nine = |first: u64| row(first..=first + 8);
    let mut bench = Bench::showing(vec![window(
        1,
        1,
        vec![crowded(10, nine(1)), tab(20, nine(11))],
    )]);
    let traded = window(1, 2, vec![tab(10, nine(11)), crowded(20, nine(1))]);
    let steps = bench.receive(vec![traded.clone()], &[]);
    assert!(!attaches_or_drops(&steps), "{steps:?}");
    assert_eq!(bench.local.kept_interim_places, 1);
    bench.assert_shows(&[traded], &[]);
}

#[test]
fn a_tab_that_moves_is_not_closed_and_the_others_stay_where_they_are() {
    let tabs = |ids: &[u64]| ids.iter().map(|id| tab(*id, pane(id + 100))).collect();
    let mut bench = Bench::showing(vec![window(1, 1, tabs(&[10, 11, 12, 13]))]);

    let steps = bench.receive(vec![window(1, 2, tabs(&[11, 12, 13, 10]))], &[]);
    let to_the_end = Step::MoveTab {
        tab: 10,
        window: 1,
        index: 3,
    };
    assert_eq!(steps, [to_the_end]);
    let steps = bench.receive(vec![window(1, 3, tabs(&[10, 11, 12, 13]))], &[]);
    let to_the_front = Step::MoveTab {
        tab: 10,
        window: 1,
        index: 0,
    };
    assert_eq!(steps, [to_the_front]);

    let own_window = vec![window(1, 4, tabs(&[10, 12, 13])), window(2, 1, tabs(&[11]))];
    assert_eq!(
        bench.receive(own_window.clone(), &[]),
        [
            Step::OpenWindow { window: 2 },
            Step::MoveTab {
                tab: 11,
                window: 2,
                index: 0,
            },
        ]
    );
    bench.assert_shows(&own_window, &[]);

    let steps = bench.receive(vec![window(1, 5, tabs(&[12, 13]))], &[]);
    assert!(
        !steps
            .iter()
            .any(|step| matches!(step, Step::MoveTab { .. })),
        "{steps:?}"
    );
}

#[test]
fn an_older_revision_is_ignored_and_the_same_one_changes_no_structure() {
    let held = window(1, 5, vec![tab(10, split(0.5, pane(1), pane(2)))]);
    let mut bench = Bench::showing(vec![held.clone()]);

    let older = window(1, 4, vec![tab(10, pane(1))]);
    assert_eq!(bench.receive(vec![older.clone()], &[]), []);
    assert_eq!(bench.replace(vec![older], INSTANCE), []);
    bench.assert_shows(&[held], &[]);

    let resized = |id| LayoutNode::Pane {
        cols: 132,
        pane_id: u64::into(id),
        rows: 50,
    };
    let mut renamed = tab(10, split(0.9, resized(2), resized(1)));
    renamed.title = "build".into();
    renamed.operated_by = Some("office-mbp".into());
    let steps = bench.receive(vec![window(1, 5, vec![renamed.clone()])], &[]);
    assert_eq!(
        steps,
        [
            Step::SetTitle {
                tab: 10,
                title: "build".into(),
            },
            Step::SetOperator {
                tab: 10,
                device: Some("office-mbp".into()),
            },
        ]
    );
    renamed.root = Some(split(0.5, resized(1), resized(2)));
    let expected = window(1, 5, vec![renamed.clone()]);
    assert_eq!(bench.mirror.windows().collect::<Vec<_>>(), [&expected]);

    renamed.operated_by = None;
    assert_eq!(
        bench.receive(vec![window(1, 5, vec![renamed])], &[]),
        [Step::SetOperator {
            tab: 10,
            device: None,
        }]
    );
}

#[test]
fn auto_approval_is_taken_over_under_the_same_revision() {
    let mut bench = Bench::showing(vec![window(1, 5, vec![tab(10, pane(1))])]);
    for on in [true, false] {
        let update = |on| {
            let switched = TabLayout {
                auto_approve: on,
                ..tab(10, pane(1))
            };
            window(1, 5, vec![switched])
        };
        assert_eq!(bench.receive(vec![update(on)], &[]), []);
        assert_eq!(bench.mirror.windows().collect::<Vec<_>>(), [&update(on)]);
        assert_eq!(bench.replace(vec![update(!on)], INSTANCE), []);
        assert_eq!(bench.mirror.windows().collect::<Vec<_>>(), [&update(!on)]);
    }
}

#[test]
fn a_hidden_pane_gives_its_space_to_the_sibling_until_it_is_revealed() {
    let host = [window(
        1,
        1,
        vec![
            tab(10, split(0.3, pane(1), split(0.6, pane(2), pane(3)))),
            tab(11, pane(4)),
        ],
    )];
    let mut bench = Bench::showing(host.to_vec());
    let local = bench.mirror.local_pane(2);

    bench.hide(2);
    bench.assert_shows(&host, &[2]);
    assert_eq!(bench.mirror.local_pane(2), None);
    bench.hide(1);
    bench.hide(3);
    assert_eq!(bench.local.windows[&1], [11]);
    bench.hide(4);
    assert_eq!(bench.local.picture(), Picture::new());
    assert_eq!(bench.hidden_panes(), [1, 2, 3, 4]);

    bench.reveal(2);
    bench.assert_shows(&host, &[1, 3, 4]);
    assert_ne!(bench.mirror.local_pane(2), local);
    bench.reveal(3);
    bench.reveal(1);
    bench.assert_shows(&host, &[4]);

    bench.hide(1);
    let steps = bench.mirror.reveal_window(1);
    bench.ran(steps);
    bench.assert_shows(&host, &[]);
    assert!(bench.hidden_panes().is_empty());
}

#[test]
fn revealing_a_window_leaves_the_hidden_panes_of_another() {
    let host = [
        window(1, 1, vec![tab(10, pane(1))]),
        window(2, 1, vec![tab(20, split(0.5, pane(2), pane(3)))]),
    ];
    let mut bench = Bench::showing(host.to_vec());
    bench.hide(1);
    bench.hide(2);
    let steps = bench.mirror.reveal_window(1);
    bench.ran(steps);
    bench.assert_shows(&host, &[2]);
}

#[test]
fn hiding_or_revealing_an_unknown_or_unchanged_pane_does_nothing() {
    let host = [window(1, 1, vec![tab(10, split(0.5, pane(1), pane(2)))])];
    let mut bench = Bench::showing(host.to_vec());
    assert_eq!(bench.hide(9), []);
    assert_eq!(bench.reveal(9), []);
    assert_eq!(bench.reveal(1), []);
    bench.hide(1);
    assert_eq!(bench.hide(1), []);

    let steps = bench.receive(vec![window(2, 1, vec![tab(20, pane(9))])], &[]);
    assert!(attaches_or_drops(&steps));
    assert_eq!(bench.hidden_panes(), [1]);
}

#[test]
fn hidden_panes_stay_hidden_until_the_host_closes_them_or_starts_again() {
    let mut bench = Bench::showing(vec![
        window(1, 1, vec![tab(10, split(0.5, pane(1), pane(2)))]),
        window(2, 1, vec![tab(20, pane(3))]),
    ]);
    bench.hide(1);

    let grown = window(
        1,
        2,
        vec![tab(10, split(0.5, split(0.5, pane(1), pane(4)), pane(2)))],
    );
    bench.receive(vec![grown.clone()], &[]);
    bench.assert_shows(&[grown, window(2, 1, vec![tab(20, pane(3))])], &[1]);

    let moved = [
        window(1, 3, vec![tab(10, split(0.5, pane(4), pane(2)))]),
        window(2, 2, vec![tab(20, split(0.5, pane(3), pane(1)))]),
    ];
    bench.receive(moved.to_vec(), &[]);
    bench.assert_shows(&moved, &[1]);
    assert_eq!(bench.replace(moved.to_vec(), INSTANCE), []);
    assert_eq!(bench.hidden_panes(), [1]);

    let closed = window(2, 3, vec![tab(20, pane(3))]);
    bench.receive(vec![closed], &[]);
    assert!(bench.hidden_panes().is_empty());
    bench.receive(vec![moved[1].clone()], &[]);
    let back = window(2, 4, moved[1].tabs.clone());
    bench.receive(vec![back.clone()], &[]);
    bench.assert_shows(&[moved[0].clone(), back.clone()], &[]);

    bench.hide(1);
    let locals = [2, 3, 4].map(|pane| bench.mirror.local_pane(pane));
    let restarted = [window(1, 1, moved[0].tabs.clone()), window(2, 1, back.tabs)];
    bench.replace(restarted.to_vec(), "second start");
    bench.assert_shows(&restarted, &[]);
    for (pane, local) in [2, 3, 4].into_iter().zip(locals) {
        assert_ne!(bench.mirror.local_pane(pane), local);
    }
}

#[test]
fn a_replacement_closes_the_windows_that_it_does_not_list() {
    let kept = window(1, 1, vec![tab(10, pane(1))]);
    let mut bench = Bench::showing(vec![kept.clone(), window(2, 1, vec![tab(20, pane(2))])]);
    bench.replace(vec![kept.clone()], INSTANCE);
    bench.assert_shows(&[kept], &[]);
}

#[test]
fn the_hidden_list_says_where_each_pane_is() {
    let mut bench = Bench::showing(vec![window(
        1,
        1,
        vec![
            tab(10, pane(1)),
            tab_with_float(11, split(0.5, pane(2), pane(3)), 4),
        ],
    )]);
    let listed = |pane, pane_index| HiddenPane {
        window: 1,
        tab: 11,
        tab_title: "tab 11".into(),
        tab_index: 1,
        pane,
        pane_index,
    };
    bench.hide(3);
    assert_eq!(bench.mirror.hidden(), [listed(3, 1)]);
    bench.hide(2);
    assert_eq!(
        bench.mirror.hidden(),
        [listed(2, 0), listed(3, 1), listed(4, 2)]
    );
}

#[test]
fn a_float_goes_and_comes_back_with_the_splits_below_it() {
    let host = [window(
        1,
        1,
        vec![tab_with_float(10, split(0.5, pane(1), pane(2)), 3)],
    )];
    let mut bench = Bench::showing(host.to_vec());
    bench.hide(3);
    bench.assert_shows(&host, &[3]);
    bench.reveal(3);
    bench.assert_shows(&host, &[]);

    bench.hide(1);
    bench.hide(2);
    assert_eq!(bench.local.picture(), Picture::new());
    bench.reveal(2);
    bench.assert_shows(&host, &[1]);

    bench.hide(2);
    bench.hide(3);
    bench.reveal(3);
    assert_eq!(bench.hidden_panes(), [1, 2]);
}

#[test]
fn a_float_that_is_revealed_alone_fills_its_tab_and_leaves_the_splits_hidden() {
    let mut boards = tab(10, split(0.5, pane(1), pane(2)));
    boards.floats = vec![float(3), float(4), float(5)];
    let host = [window(1, 1, vec![boards, tab(11, pane(6))])];
    let mut bench = Bench::showing(host.to_vec());
    for pane in [3, 1, 2] {
        bench.hide(pane);
    }
    assert_eq!(bench.hidden_panes(), [1, 2, 3, 4, 5]);

    bench.reveal(4);
    assert_eq!(bench.local.trees()[&10], leaf(4));
    assert_eq!(bench.hidden_panes(), [1, 2, 3, 5]);
    assert_eq!(bench.mirror.divider_change(10, &[], 0.5), None);
    bench.reveal(3);
    assert_eq!(bench.hidden_panes(), [1, 2, 5]);
    let local = bench.mirror.local_pane(4);

    let mut resized = host[0].clone();
    resized.revision = 2;
    resized.tabs[0].root = Some(split(0.7, pane(1), pane(2)));
    bench.receive(vec![resized.clone()], &[]);
    assert_eq!(bench.replace(vec![resized.clone()], INSTANCE), []);
    assert_eq!(bench.hidden_panes(), [1, 2, 5]);

    bench.reveal(2);
    bench.assert_shows(std::slice::from_ref(&resized), &[1]);
    assert_eq!(bench.mirror.local_pane(4), local);
    bench.hide(2);
    assert_eq!(bench.hidden_panes(), [1, 2, 3, 4, 5]);

    bench.reveal(5);
    bench.hide(5);
    assert_eq!(bench.local.windows[&1], [11]);
    bench.reveal(1);
    bench.assert_shows(&[resized], &[2, 5]);
}

#[test]
fn a_shown_float_outlasts_the_splits_that_the_host_opens_and_closes() {
    let one = [window(1, 1, vec![tab_with_float(10, pane(1), 3)])];
    let two = [window(
        1,
        2,
        vec![tab_with_float(10, split(0.5, pane(1), pane(2)), 3)],
    )];
    let one_again = [window(1, 3, one[0].tabs.clone())];

    for revealed_alone in [true, false] {
        for host_sends_each in [true, false] {
            let start = if revealed_alone { &one } else { &two };
            let mut bench = Bench::showing(start.to_vec());
            if revealed_alone {
                bench.hide(3);
            }
            bench.hide(1);
            if revealed_alone {
                bench.reveal(3);
            }
            let local = bench.mirror.local_pane(3);
            assert!(local.is_some());

            if host_sends_each {
                bench.receive(two.to_vec(), &[]);
                assert_eq!(bench.mirror.local_pane(3), local);
            }
            bench.receive(one_again.to_vec(), &[]);
            assert_eq!(bench.mirror.local_pane(3), local);
            assert_eq!(bench.local.trees()[&10], leaf(3));
            assert_eq!(bench.hidden_panes(), [1]);
        }
    }
}

#[test]
fn floats_that_went_with_the_last_split_stay_hidden_until_the_viewer_reveals_a_split() {
    let mut bench = Bench::showing(vec![window(1, 1, vec![tab_with_float(10, pane(1), 3)])]);
    bench.hide(1);
    let grown = [window(
        1,
        2,
        vec![tab_with_float(10, split(0.5, pane(1), pane(2)), 3)],
    )];
    bench.receive(grown.to_vec(), &[]);
    bench.assert_shows(&grown, &[1, 3]);
    bench.reveal(1);
    bench.assert_shows(&grown, &[]);
}

#[test]
fn revealing_a_shown_split_leaves_the_floats_that_went_with_another_hidden() {
    let mut bench = Bench::showing(vec![window(1, 1, vec![tab_with_float(10, pane(1), 3)])]);
    bench.hide(1);
    let grown = [window(
        1,
        2,
        vec![tab_with_float(10, split(0.5, pane(1), pane(2)), 3)],
    )];
    bench.receive(grown.to_vec(), &[]);

    assert_eq!(bench.reveal(2), []);
    assert_eq!(bench.hidden_panes(), [1, 3]);
    bench.reveal(1);
    bench.assert_shows(&grown, &[]);
}

#[test]
fn hiding_a_hidden_split_again_leaves_the_floats_as_they_are() {
    let mut bench = Bench::showing(vec![window(1, 1, vec![tab_with_float(10, pane(1), 3)])]);
    bench.hide(1);
    bench.reveal(3);
    assert_eq!(bench.hide(1), []);
    assert_eq!(bench.hidden_panes(), [1]);

    bench.reveal(1);
    bench.hide(1);
    let grown = [window(
        1,
        2,
        vec![tab_with_float(10, split(0.5, pane(1), pane(2)), 3)],
    )];
    bench.receive(grown.to_vec(), &[]);
    assert_eq!(bench.hide(1), []);
    assert_eq!(bench.hidden_panes(), [1, 3]);
    bench.reveal(1);
    bench.assert_shows(&grown, &[]);
}

#[test]
fn revealing_a_window_that_hides_nothing_does_nothing() {
    let mut bench = Bench::showing(vec![
        window(1, 1, vec![tab_with_float(10, pane(1), 3)]),
        window(2, 1, vec![tab_with_float(20, pane(2), 4)]),
    ]);
    bench.hide(1);
    for shown_or_unknown in [2, 9] {
        assert_eq!(bench.mirror.reveal_window(shown_or_unknown), []);
        assert_eq!(bench.hidden_panes(), [1, 3]);
    }
}

#[test]
fn a_tab_listed_without_a_split_shows_its_oldest_float() {
    let mut mirror = mirror();
    let mut only_floats = tab_with_float(10, pane(1), 2);
    only_floats.root = None;
    only_floats.floats.push(float(3));

    let opened = mirror.receive(vec![window(1, 1, vec![only_floats.clone()])], &[]);

    assert_eq!(opened.refused, []);
    let panes = opened.steps.iter().find_map(|step| match step {
        Step::OpenTab { panes, .. } => Some(panes),
        _ => None,
    });
    let panes = panes.expect("the tab opens");
    let local = |pane| mirror.local_pane(pane).unwrap();
    assert_eq!(panes.tree, SplitTree::leaf(local(2)));
    assert_eq!(panes.float_filling_the_tab, Some(FloatState::Normal));
    let over: Vec<_> = panes.floats.iter().map(|float| float.pane).collect();
    assert_eq!(over, [local(3)]);
    assert_eq!(mirror.divider_change(10, &[], 0.5), None);

    only_floats.title = "build".into();
    let renamed = mirror.receive(vec![window(1, 1, vec![only_floats])], &[]);
    let title = "build".to_string();
    assert_eq!(renamed.steps, [Step::SetTitle { tab: 10, title }]);

    mirror.hide(2);
    let closed = mirror.hide(3);
    assert!(closed.contains(&Step::CloseTab { tab: 10 }));
}

#[test]
fn a_float_that_fills_its_tab_follows_its_state_on_the_host() {
    let mut host = window(1, 1, vec![tab_with_float(10, pane(1), 3)]);
    let mut bench = Bench::showing(vec![host.clone()]);
    bench.hide(1);
    bench.reveal(3);
    let local = bench.mirror.local_pane(3);

    for state in [
        FloatState::Collapsed,
        FloatState::Maximized,
        FloatState::Normal,
    ] {
        host.revision += 1;
        host.tabs[0].floats[0].state = state;
        let steps = bench.receive(vec![host.clone()], &[]);
        assert!(!attaches_or_drops(&steps));
        bench.assert_shows(std::slice::from_ref(&host), &[1]);
        assert_eq!(bench.mirror.local_pane(3), local);
    }
}

#[test]
fn a_local_divider_names_the_split_in_the_tree_of_the_host() {
    use SplitChild::{First, Second};
    let root = split(
        0.5,
        split(0.5, pane(1), pane(2)),
        split(0.5, pane(3), split(0.5, pane(4), pane(5))),
    );
    let mut bench = Bench::showing(vec![window(1, 6, vec![tab(10, root)])]);
    let host_path = |bench: &Bench, local: &[SplitChild]| {
        let change = bench.mirror.divider_change(10, local, 0.25)?;
        assert_eq!(change.window_group_id.0, 1);
        assert_eq!(change.expected_revision, Some(6));
        let LayoutChange::SetRatio {
            window_id,
            path,
            ratio,
        } = change.change
        else {
            panic!("a divider sets a ratio");
        };
        assert_eq!((window_id.0, ratio), (10, 0.25));
        Some(path)
    };
    assert_eq!(host_path(&bench, &[]), Some(vec![]));
    assert_eq!(
        host_path(&bench, &[Second, Second]),
        Some(vec![Second, Second])
    );

    bench.hide(3);
    assert_eq!(host_path(&bench, &[First]), Some(vec![First]));
    assert_eq!(host_path(&bench, &[Second]), Some(vec![Second, Second]));
    assert_eq!(host_path(&bench, &[Second, Second]), None);

    bench.hide(1);
    assert_eq!(host_path(&bench, &[First]), None);
    bench.hide(2);
    assert_eq!(host_path(&bench, &[]), Some(vec![Second, Second]));
    bench.hide(5);
    assert_eq!(host_path(&bench, &[]), None);
    bench.hide(4);
    assert_eq!(host_path(&bench, &[]), None);
    assert_eq!(bench.mirror.divider_change(99, &[], 0.5), None);
}

#[test]
fn a_move_whose_windows_arrive_apart_keeps_the_pane() {
    let mut bench = Bench::showing(vec![
        window(1, 1, vec![tab(10, split(0.5, pane(1), pane(2)))]),
        window(2, 1, vec![tab(20, pane(3))]),
    ]);
    bench.hide(2);
    let target = window(
        2,
        2,
        vec![tab(20, split(0.5, pane(3), split(0.5, pane(1), pane(2))))],
    );
    let steps = bench.receive(vec![target.clone()], &[]);
    assert!(!attaches_or_drops(&steps), "{steps:?}");
    bench.assert_shows(std::slice::from_ref(&target), &[2]);

    let emptied = window(1, 2, vec![tab(10, pane(4))]);
    bench.receive(vec![emptied.clone()], &[]);
    bench.assert_shows(&[emptied, target], &[2]);
}

#[test]
fn a_tab_that_moves_keeps_its_panes_when_its_new_window_changes_before_it_is_sent() {
    let broadcaster = Broadcaster::new();
    let (connection, queue) = broadcaster.register_connection();
    broadcaster
        .add_subscription(connection, EventMask::LAYOUT, None)
        .unwrap();
    let mut bench = Bench {
        mirror: mirror(),
        local: LocalWindows::default(),
    };
    let receive_queued = |bench: &mut Bench| -> Vec<Step> {
        let mut steps = Vec::new();
        for item in queue.drain() {
            let QueuedNotification::Layout {
                windows,
                removed_window_group_ids,
                ..
            } = item
            else {
                panic!("only layouts are sent");
            };
            steps.extend(bench.receive(windows, &removed_window_group_ids));
        }
        steps
    };
    let moving = tab(10, split(0.5, pane(1), pane(2)));
    let before = vec![
        window(1, 1, vec![moving.clone(), tab(11, pane(3))]),
        window(2, 1, vec![tab(20, pane(4))]),
    ];
    broadcaster.broadcast_layout(before, Vec::new());
    receive_queued(&mut bench);
    bench.hide(2);
    let local = bench.mirror.local_pane(1);

    let left = window(1, 2, vec![tab(11, pane(3))]);
    let mut joined = window(2, 2, vec![tab(20, pane(4)), moving]);
    broadcaster.broadcast_layout(vec![left.clone(), joined.clone()], Vec::new());
    joined.tabs[0].title = "renamed".into();
    broadcaster.broadcast_layout(vec![joined.clone()], Vec::new());

    let steps = receive_queued(&mut bench);
    assert!(!attaches_or_drops(&steps), "{steps:?}");
    assert_eq!(bench.mirror.local_pane(1), local);
    bench.assert_shows(&[left, joined], &[2]);
}

#[test]
fn a_tab_whose_new_window_arrives_first_moves_there() {
    let mut bench = Bench::showing(vec![window(
        1,
        1,
        vec![tab(10, split(0.5, pane(1), pane(2))), tab(11, pane(3))],
    )]);
    let target = window(2, 1, vec![tab(10, pane(1))]);
    bench.receive(vec![target.clone()], &[]);
    bench.assert_shows(&[window(1, 1, vec![tab(11, pane(3))]), target], &[]);
}

fn comb(depth: usize) -> LayoutNode {
    (1..=depth as u64).fold(pane(1_000), |tree, id| split(0.5, tree, pane(1_000 + id)))
}

fn row(panes: std::ops::RangeInclusive<u64>) -> LayoutNode {
    panes
        .map(pane)
        .reduce(|row, next| split(0.5, row, next))
        .unwrap()
}

#[test]
fn a_bad_window_is_refused_whole_and_the_others_go_on() {
    let float_at = |x| TabLayout {
        floats: vec![FloatLayout { x, ..float(51) }],
        ..tab(50, pane(50))
    };
    let cases = [
        (
            vec![tab(50, split(0.5, pane(50), pane(50)))],
            LayoutFault::PaneTwice(50),
        ),
        (
            vec![tab_with_float(50, pane(50), 50)],
            LayoutFault::PaneTwice(50),
        ),
        (
            vec![tab(50, pane(50)), tab(51, pane(50))],
            LayoutFault::PaneTwice(50),
        ),
        (vec![tab(50, pane(1))], LayoutFault::PaneTwice(1)),
        (
            vec![tab(50, pane(50)), tab(50, pane(51))],
            LayoutFault::TabTwice(50),
        ),
        (vec![tab(10, pane(50))], LayoutFault::TabTwice(10)),
        (
            vec![tab(50, split(1.5, pane(50), pane(51)))],
            LayoutFault::FractionOutOfRange(50),
        ),
        (
            vec![tab(50, split(-0.1, pane(50), pane(51)))],
            LayoutFault::FractionOutOfRange(50),
        ),
        (
            vec![tab(50, split(f64::NAN, pane(50), pane(51)))],
            LayoutFault::FractionOutOfRange(50),
        ),
        (vec![float_at(1.1)], LayoutFault::FractionOutOfRange(50)),
        (
            vec![float_at(f64::INFINITY)],
            LayoutFault::FractionOutOfRange(50),
        ),
        (vec![tab(50, row(50..=59))], LayoutFault::TooManyPanes(50)),
        (vec![tab(50, comb(32))], LayoutFault::TooManyPanes(50)),
        (vec![tab(50, comb(33))], LayoutFault::TreeTooDeep(50)),
        (vec![tab(50, comb(200_000))], LayoutFault::TreeTooDeep(50)),
    ];
    for (tabs, fault) in cases {
        let good = [
            window(1, 1, vec![tab(10, pane(1))]),
            window(3, 1, vec![tab(30, row(31..=39))]),
        ];
        let mut mirror = mirror();
        let mut local = LocalWindows::default();
        let changes = mirror.receive(
            vec![good[0].clone(), window(2, 1, tabs), good[1].clone()],
            &[],
        );
        assert_eq!(changes.refused, [RefusedWindow { window: 2, fault }]);
        assert!(!fault.to_string().is_empty());
        local.run(&changes.steps);
        assert_eq!(local.picture(), picture_without(&good, &BTreeSet::new()));
    }
}

#[test]
fn a_refused_update_leaves_the_window_as_it_was() {
    let held = [
        window(1, 1, vec![tab(10, split(0.5, pane(1), pane(2)))]),
        window(2, 1, vec![tab(20, pane(3))]),
    ];
    let mut bench = Bench::showing(held.to_vec());
    bench.hide(2);
    let twice = window(1, 2, vec![tab(10, split(0.5, pane(1), pane(1)))]);
    for changes in [
        bench.mirror.receive(vec![twice.clone()], &[]),
        bench.mirror.replace(vec![twice, held[1].clone()], INSTANCE),
    ] {
        assert_eq!(changes.steps, []);
        assert_eq!(changes.refused.len(), 1);
    }
    bench.assert_shows(&held, &[2]);

    let deep_but_older = window(1, 0, vec![tab(10, comb(200_000))]);
    assert_eq!(
        bench.mirror.receive(vec![deep_but_older], &[]),
        Changes::default()
    );
}

struct Dice(u64);

impl Dice {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound as u64) as usize
    }

    fn one_in(&mut self, chances: usize) -> bool {
        self.below(chances) == 0
    }

    fn fraction(&mut self) -> f64 {
        self.below(1_001) as f64 / 1_000.0
    }

    fn tree(&mut self, panes: &[HostPaneId]) -> LayoutNode {
        if let [only] = panes {
            return LayoutNode::Pane {
                cols: 20 + self.below(200) as u32,
                pane_id: (*only).into(),
                rows: 5 + self.below(80) as u32,
            };
        }
        let (first, second) = panes.split_at(1 + self.below(panes.len() - 1));
        LayoutNode::Split {
            first: Box::new(self.tree(first)),
            orientation: if self.one_in(2) {
                HostSplit::Horizontal
            } else {
                HostSplit::Vertical
            },
            ratio: self.fraction(),
            second: Box::new(self.tree(second)),
        }
    }

    fn float(&mut self, pane: HostPaneId) -> FloatLayout {
        FloatLayout {
            cols: 20 + self.below(100) as u32,
            h: self.fraction(),
            pane_id: pane.into(),
            rows: 3 + self.below(40) as u32,
            state: [
                FloatState::Normal,
                FloatState::Collapsed,
                FloatState::Maximized,
            ][self.below(3)],
            w: self.fraction(),
            x: self.fraction(),
            y: self.fraction(),
        }
    }
}

struct Host {
    windows: Vec<WindowLayout>,
    next_id: u64,
    starts: u64,
}

impl Host {
    fn new() -> Self {
        Self {
            windows: Vec::new(),
            next_id: 0,
            starts: 1,
        }
    }

    fn instance(&self) -> String {
        format!("start {}", self.starts)
    }

    fn restart(&mut self) {
        self.windows.clear();
        self.next_id = 0;
        self.starts += 1;
    }

    fn id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn new_tab(&mut self, dice: &mut Dice) -> TabLayout {
        let panes: Vec<HostPaneId> = (0..1 + dice.below(4)).map(|_| self.id()).collect();
        let id = self.id();
        tab(id, dice.tree(&panes))
    }

    fn random_tab(&self, dice: &mut Dice) -> Option<(usize, usize)> {
        let window = (!self.windows.is_empty()).then(|| dice.below(self.windows.len()))?;
        Some((window, dice.below(self.windows[window].tabs.len())))
    }

    fn any_pane(&self, dice: &mut Dice) -> Option<HostPaneId> {
        let (window, tab) = self.random_tab(dice)?;
        let panes = all_panes(&self.windows[window].tabs[tab]);
        Some(panes[dice.below(panes.len())])
    }

    fn tabs(&self) -> impl Iterator<Item = &TabLayout> {
        self.windows.iter().flat_map(|window| &window.tabs)
    }

    fn tab_of(&self, pane: HostPaneId) -> &TabLayout {
        self.tabs()
            .find(|tab| all_panes(tab).contains(&pane))
            .unwrap()
    }

    fn take_split_pane(&mut self, dice: &mut Dice) -> Option<HostPaneId> {
        let (window, index) = self.random_tab(dice)?;
        let mut panes = node_panes(root(&self.windows[window].tabs[index]));
        let taken = panes.remove(dice.below(panes.len()));
        if panes.is_empty() {
            self.windows[window].tabs.remove(index);
            self.windows.retain(|window| !window.tabs.is_empty());
        } else {
            self.windows[window].tabs[index].root = Some(dice.tree(&panes));
        }
        Some(taken)
    }

    fn put_split_pane(&mut self, pane: HostPaneId, dice: &mut Dice) {
        let room = self
            .random_tab(dice)
            .filter(|(window, tab)| node_panes(root(&self.windows[*window].tabs[*tab])).len() < 9);
        let Some((window, index)) = room else {
            let id = self.id();
            self.put_tab(tab(id, dice.tree(&[pane])), dice);
            return;
        };
        let mut panes = node_panes(root(&self.windows[window].tabs[index]));
        panes.insert(dice.below(panes.len() + 1), pane);
        self.windows[window].tabs[index].root = Some(dice.tree(&panes));
    }

    fn put_tab(&mut self, tab: TabLayout, dice: &mut Dice) {
        if self.windows.is_empty() || (self.windows.len() < 4 && dice.one_in(3)) {
            let id = self.id();
            self.windows.push(window(id, 1, vec![tab]));
            return;
        }
        let window = dice.below(self.windows.len());
        let tabs = &mut self.windows[window].tabs;
        tabs.insert(dice.below(tabs.len() + 1), tab);
    }

    fn change_something(&mut self, dice: &mut Dice) {
        let panes = self.tabs().map(|tab| all_panes(tab).len()).sum::<usize>();
        match dice.below(10) {
            0 if panes < 30 => {
                let tab = self.new_tab(dice);
                self.put_tab(tab, dice);
            }
            1 if panes < 30 => {
                let pane = self.id();
                self.put_split_pane(pane, dice);
            }
            2 => {
                self.take_split_pane(dice);
            }
            3 | 4 => {
                if let Some(pane) = self.take_split_pane(dice) {
                    self.put_split_pane(pane, dice);
                }
            }
            5 => {
                if let Some((window, index)) = self.random_tab(dice) {
                    let moved = self.windows[window].tabs.remove(index);
                    self.windows.retain(|window| !window.tabs.is_empty());
                    self.put_tab(moved, dice);
                }
            }
            6 => {
                let (Some(a), Some(b)) = (self.random_tab(dice), self.random_tab(dice)) else {
                    return;
                };
                let first = node_panes(root(&self.windows[a.0].tabs[a.1]));
                let second = node_panes(root(&self.windows[b.0].tabs[b.1]));
                self.windows[a.0].tabs[a.1].root = Some(dice.tree(&second));
                self.windows[b.0].tabs[b.1].root = Some(dice.tree(&first));
            }
            7 => {
                let Some((window, index)) = self.random_tab(dice) else {
                    return;
                };
                let floats = self.windows[window].tabs[index].floats.len();
                if floats > 0 && dice.one_in(2) {
                    let float = self.windows[window].tabs[index]
                        .floats
                        .remove(dice.below(floats));
                    if dice.one_in(2) {
                        self.put_split_pane(float.pane_id.0, dice);
                    }
                } else {
                    let float = dice.float(self.next_id + 1);
                    self.next_id += 1;
                    self.windows[window].tabs[index].floats.push(float);
                }
            }
            8 => {
                let mut floats: Vec<&mut FloatLayout> = self
                    .windows
                    .iter_mut()
                    .flat_map(|window| &mut window.tabs)
                    .flat_map(|tab| &mut tab.floats)
                    .collect();
                if !floats.is_empty() {
                    let float = dice.below(floats.len());
                    floats[float].state = dice.float(0).state;
                }
            }
            _ => {
                let Some((window, index)) = self.random_tab(dice) else {
                    return;
                };
                let tab = &mut self.windows[window].tabs[index];
                tab.title = format!("title {}", dice.below(100));
                tab.operated_by = dice.one_in(2).then(|| "office-mbp".to_string());
                tab.root
                    .iter_mut()
                    .for_each(|root| change_sizes(root, dice));
            }
        }
    }

    fn number_changes_since(&mut self, before: &[WindowLayout]) -> Vec<WindowLayout> {
        let mut changed = Vec::new();
        for window in &mut self.windows {
            let old = before
                .iter()
                .find(|old| old.window_group_id == window.window_group_id);
            if old.is_some_and(|old| structure(old) != structure(window)) {
                window.revision += 1;
            }
            if old != Some(window) {
                changed.push(window.clone());
            }
        }
        changed
    }
}

fn change_sizes(node: &mut LayoutNode, dice: &mut Dice) {
    match node {
        LayoutNode::Pane { cols, rows, .. } => {
            *cols = 20 + dice.below(200) as u32;
            *rows = 5 + dice.below(80) as u32;
        }
        LayoutNode::Split { first, second, .. } => {
            change_sizes(first, dice);
            change_sizes(second, dice);
        }
    }
}

fn structure(window: &WindowLayout) -> Vec<(HostTabId, SplitTree, Vec<FloatLayout>)> {
    window
        .tabs
        .iter()
        .map(|tab| (tab.window_id.0, whole_tree(root(tab)), tab.floats.clone()))
        .collect()
}

fn host_node<'a>(root: &'a LayoutNode, path: &[SplitChild]) -> &'a LayoutNode {
    path.iter().fold(root, |node, child| match (node, child) {
        (LayoutNode::Split { first, .. }, SplitChild::First) => first,
        (LayoutNode::Split { second, .. }, SplitChild::Second) => second,
        (LayoutNode::Pane { .. }, _) => panic!("{path:?} leaves the tree of the host"),
    })
}

fn shown_in(tree: &SplitTree) -> Vec<HostPaneId> {
    tree_panes(tree).into_iter().map(PaneId::get).collect()
}

fn assert_dividers_translate(
    mirror: &DeviceMirror,
    host_tab: &TabLayout,
    shown: &[HostPaneId],
    local: &SplitTree,
    local_path: &mut Vec<SplitChild>,
) {
    let change = mirror.divider_change(host_tab.window_id.0, local_path, 0.5);
    let SplitTree::Split { first, second, .. } = local else {
        assert_eq!(change, None);
        return;
    };
    let Some(LayoutChange::SetRatio { path, .. }) = change.map(|change| change.change) else {
        panic!("{local_path:?} has no divider on the host");
    };
    let LayoutNode::Split {
        first: host_first,
        second: host_second,
        ..
    } = host_node(root(host_tab), &path)
    else {
        panic!("{path:?} is not a split of the host");
    };
    for (host_side, local_side) in [(host_first, first), (host_second, second)] {
        let mut panes = node_panes(host_side);
        panes.retain(|pane| shown.contains(pane));
        assert_eq!(panes, shown_in(local_side));
    }
    for (child, side) in [(SplitChild::First, first), (SplitChild::Second, second)] {
        local_path.push(child);
        assert_dividers_translate(mirror, host_tab, shown, side, local_path);
        local_path.pop();
    }
}

#[derive(Default)]
struct Viewer {
    closed: BTreeSet<HostPaneId>,
    went_with_the_last_split: BTreeSet<HostPaneId>,
}

impl Viewer {
    fn hidden(&self) -> BTreeSet<HostPaneId> {
        &self.closed | &self.went_with_the_last_split
    }

    fn hide(&mut self, pane: HostPaneId, tab: &TabLayout) {
        let had_a_split = has_visible_split(tab, &self.hidden());
        self.went_with_the_last_split.remove(&pane);
        self.closed.insert(pane);
        if had_a_split && !has_visible_split(tab, &self.hidden()) {
            let floats = tab.floats.iter().map(|float| float.pane_id.0);
            self.went_with_the_last_split
                .extend(floats.filter(|float| !self.closed.contains(float)));
        }
    }

    fn reveal(&mut self, pane: HostPaneId, tab: &TabLayout) {
        let was_hidden = self.hidden().contains(&pane);
        self.closed.remove(&pane);
        self.went_with_the_last_split.remove(&pane);
        if was_hidden && node_panes(root(tab)).contains(&pane) {
            for float in &tab.floats {
                self.went_with_the_last_split.remove(&float.pane_id.0);
            }
        }
    }

    fn retain(&mut self, keep: impl Fn(&HostPaneId) -> bool) {
        self.closed.retain(&keep);
        self.went_with_the_last_split.retain(&keep);
    }
}

#[test]
fn random_layouts_hides_and_reveals_leave_the_local_windows_equal_to_the_host() {
    const BATCHES: usize = 6_000;
    let mut dice = Dice(0x6d69_7272_6f72);
    let mut host = Host::new();
    let mut viewer = Viewer::default();
    let mut batches_with_a_float_filling_a_tab = 0;
    let mut bench = Bench {
        mirror: DeviceMirror::new(host.instance(), {
            let next = AtomicU64::new(FIRST_LOCAL);
            move || PaneId::new(next.fetch_add(1, Ordering::Relaxed))
        }),
        local: LocalWindows::default(),
    };
    let mut most_panes = 0;

    for batch in 0..BATCHES {
        match dice.below(10) {
            0..=4 => {
                let before = host.windows.clone();
                for _ in 0..1 + dice.below(5) {
                    host.change_something(&mut dice);
                }
                let changed = host.number_changes_since(&before);
                let gone: Vec<HostWindowId> = before
                    .iter()
                    .map(|window| window.window_group_id.0)
                    .filter(|id| {
                        host.windows
                            .iter()
                            .all(|kept| kept.window_group_id.0 != *id)
                    })
                    .collect();
                if dice.one_in(4) {
                    bench.replace(host.windows.clone(), &host.instance());
                } else {
                    bench.receive(changed, &gone);
                }
                let superseded: Vec<WindowLayout> = before
                    .into_iter()
                    .filter(|old| {
                        host.windows.iter().any(|new| {
                            new.window_group_id == old.window_group_id
                                && new.revision > old.revision
                        })
                    })
                    .collect();
                assert_eq!(bench.receive(superseded, &[]), []);
            }
            5 => {
                let with_floats: Vec<&TabLayout> =
                    host.tabs().filter(|tab| !tab.floats.is_empty()).collect();
                if !with_floats.is_empty() {
                    let tab = with_floats[dice.below(with_floats.len())];
                    for pane in node_panes(root(tab)) {
                        viewer.hide(pane, tab);
                        bench.hide(pane);
                    }
                    let float = tab.floats[dice.below(tab.floats.len())].pane_id.0;
                    viewer.reveal(float, tab);
                    bench.reveal(float);
                }
            }
            6..=7 => {
                if let Some(pane) = host.any_pane(&mut dice) {
                    viewer.hide(pane, host.tab_of(pane));
                    bench.hide(pane);
                }
            }
            8 => {
                if dice.one_in(3) {
                    if let Some((index, _)) = host.random_tab(&mut dice) {
                        let window = &host.windows[index];
                        let revealed: Vec<HostPaneId> =
                            window.tabs.iter().flat_map(all_panes).collect();
                        viewer.retain(|pane| !revealed.contains(pane));
                        let steps = bench.mirror.reveal_window(window.window_group_id.0);
                        bench.ran(steps);
                    }
                } else if let Some(pane) = host.any_pane(&mut dice) {
                    viewer.reveal(pane, host.tab_of(pane));
                    bench.reveal(pane);
                }
            }
            _ => {
                if dice.one_in(20) {
                    host.restart();
                    viewer = Viewer::default();
                    host.change_something(&mut dice);
                }
                bench.replace(host.windows.clone(), &host.instance());
            }
        }

        let open: BTreeSet<HostPaneId> = host.tabs().flat_map(all_panes).collect();
        most_panes = most_panes.max(open.len());
        viewer.retain(|pane| open.contains(pane));
        let hidden = viewer.hidden();
        let picture = bench.local.picture();
        assert_eq!(
            picture,
            picture_without(&host.windows, &hidden),
            "batch {batch}"
        );
        batches_with_a_float_filling_a_tab += usize::from(
            picture
                .values()
                .flatten()
                .any(|tab| tab.float_filling_the_tab.is_some()),
        );
        let mut held: Vec<WindowLayout> = bench.mirror.windows().cloned().collect();
        let mut expected = host.windows.clone();
        held.sort_by_key(|window| window.window_group_id.0);
        expected.sort_by_key(|window| window.window_group_id.0);
        assert_eq!(held, expected, "batch {batch}");

        let shown: BTreeSet<HostPaneId> = bench.local.attached.values().copied().collect();
        assert_eq!(
            shown,
            open.difference(&hidden).copied().collect(),
            "batch {batch}"
        );
        assert_eq!(
            bench.hidden_panes().into_iter().collect::<BTreeSet<_>>(),
            hidden,
            "batch {batch}"
        );
        let trees = bench.local.trees();
        for tab in host.tabs() {
            if let Some(tree) = trees.get(&tab.window_id.0) {
                let shown = shown_in(tree);
                assert_dividers_translate(&bench.mirror, tab, &shown, tree, &mut Vec::new());
            }
        }
    }
    assert!(host.starts > 1);
    assert!(most_panes >= 20, "{most_panes}");
    assert!(bench.local.kept_interim_places > 10);
    assert!(batches_with_a_float_filling_a_tab > 100);
}
