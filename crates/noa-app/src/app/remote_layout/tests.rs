use std::cell::Cell;

use super::super::floating::workers_closing_with;
use super::super::ipc::{BackendSource, SharedService};
use super::super::keyboard_owner::withdraw_close_question;
use super::super::remote_host::Snapshots;
use super::*;
use crate::events::RemoteHostEvent;
use crate::floating::{FloatLayout as FloatBounds, FloatMetrics, FloatSet};
use crate::ipc_bridge::{EventSink, IpcActionKind, IpcActionReply, IpcPendingTable};
use crate::remote_attach::device_tests::wait_until;
use crate::split_tree::{Point, extract_pane};
use noa_ipc::IpcBackend;

const FIRST: WindowGroupId = WindowGroupId(1);
const SECOND: WindowGroupId = WindowGroupId(2);
const BOUNDS: PaneRectApp = PaneRectApp::new(0, 0, 1001, 501);

fn window(id: u64) -> WindowId {
    WindowId::from(id)
}

fn pane(id: u64) -> PaneId {
    PaneId::new(id)
}

fn leaf(id: u64) -> SplitTree {
    SplitTree::leaf(pane(id))
}

fn beside(ratio: f32, first: SplitTree, second: SplitTree) -> SplitTree {
    SplitTree::split(SplitOrientation::Horizontal, ratio, first, second)
}

fn stacked(ratio: f32, first: SplitTree, second: SplitTree) -> SplitTree {
    SplitTree::split(SplitOrientation::Vertical, ratio, first, second)
}

#[derive(Clone)]
struct FakeTab {
    group: WindowGroupId,
    window: WindowId,
    place: usize,
    root: SplitTree,
    floats: Vec<Float>,
    grids: HashMap<PaneId, GridSize>,
    remote_panes: HashSet<PaneId>,
    title: String,
    auto_approves: bool,
    operated_by: Option<String>,
}

impl FakeTab {
    fn new(group: WindowGroupId, id: u64, root: SplitTree) -> Self {
        Self {
            group,
            window: window(id),
            place: 0,
            root,
            floats: Vec::new(),
            grids: HashMap::new(),
            remote_panes: HashSet::new(),
            title: format!("tab {id}"),
            auto_approves: false,
            operated_by: None,
        }
    }

    fn at(mut self, place: usize) -> Self {
        self.place = place;
        self
    }

    fn with_float(mut self, id: u64, anchor: FloatAnchor, change: impl FnOnce(&mut Float)) -> Self {
        let bounds = FloatBounds {
            tab: BOUNDS,
            window: BOUNDS,
            panes: &[],
            zoomed: None,
            pane_anchors_hidden: false,
        };
        let metrics = FloatMetrics {
            cell_w: 10,
            cell_h: 20,
            pad_w: 0,
            pad_h: 0,
            pad_left: 0,
        };
        let mut set = FloatSet::default();
        set.create(pane(id), pane(0), &bounds, metrics).unwrap();
        let mut float = set.floats()[0].clone();
        float.anchor = anchor;
        change(&mut float);
        self.floats.push(float);
        self
    }

    fn with_remote_pane(mut self, id: u64) -> Self {
        self.remote_panes.insert(pane(id));
        self
    }
}

impl LiveTab for &FakeTab {
    fn window(&self) -> WindowId {
        self.window
    }

    fn root(&self) -> &SplitTree {
        &self.root
    }

    fn floats(&self) -> &[Float] {
        &self.floats
    }

    fn attachable_grid(&self, pane: PaneId) -> Option<GridSize> {
        let grid = self.grids.get(&pane).copied();
        (!self.remote_panes.contains(&pane)).then(|| grid.unwrap_or(GridSize::new(80, 24)))
    }

    fn auto_approves(&self) -> bool {
        self.auto_approves
    }

    fn operated_by(&self) -> Option<String> {
        self.operated_by.clone()
    }

    fn applied_title(&self) -> &str {
        &self.title
    }

    fn title(&self) -> String {
        if self.title.is_empty() {
            "resolved".to_string()
        } else {
            self.title.clone()
        }
    }
}

fn ipc_id(_: WindowId, pane: PaneId) -> u64 {
    pane.get() + 100
}

fn refresh_with(
    layout: &mut RemoteLayout,
    tabs: &[FakeTab],
    pane_ids: impl Fn(WindowId, PaneId) -> u64,
) -> Option<Vec<WindowLayout>> {
    layout.refresh(
        tabs.iter().map(|tab| PlacedTab {
            group: tab.group,
            window: tab.window,
            place: tab.place,
        }),
        |id| tabs.iter().find(|tab| tab.window == id),
        pane_ids,
    )
}

fn refresh(layout: &mut RemoteLayout, tabs: &[FakeTab]) -> Option<Vec<WindowLayout>> {
    refresh_with(layout, tabs, ipc_id)
}

fn listed(tabs: &[FakeTab]) -> Vec<WindowLayout> {
    refresh(&mut RemoteLayout::default(), tabs).unwrap_or_default()
}

fn wire_pane(id: u64) -> LayoutNode {
    LayoutNode::Pane {
        cols: 80,
        pane_id: WireId(id + 100),
        rows: 24,
    }
}

fn assert_area(float: &FloatLayout, x: f64, y: f64, w: f64, h: f64) {
    for (got, expected) in [(float.x, x), (float.y, y), (float.w, w), (float.h, h)] {
        assert!((got - expected).abs() < 1e-6, "{float:?}");
    }
}

#[test]
fn a_nested_split_is_listed_with_its_ratios_grids_and_ipc_ids() {
    let mut tab = FakeTab::new(
        FIRST,
        10,
        beside(0.25, leaf(1), stacked(0.75, leaf(2), leaf(3))),
    );
    tab.grids.insert(pane(3), GridSize::new(33, 7));
    tab.auto_approves = true;

    let windows = listed(&[tab]);

    assert_eq!(
        windows,
        [WindowLayout {
            revision: 1,
            window_group_id: WireId(1),
            tabs: vec![TabLayout {
                auto_approve: true,
                floats: Vec::new(),
                operated_by: None,
                root: Some(LayoutNode::Split {
                    first: Box::new(wire_pane(1)),
                    orientation: WireOrientation::Horizontal,
                    ratio: 0.25,
                    second: Box::new(LayoutNode::Split {
                        first: Box::new(wire_pane(2)),
                        orientation: WireOrientation::Vertical,
                        ratio: 0.75,
                        second: Box::new(LayoutNode::Pane {
                            cols: 33,
                            pane_id: WireId(103),
                            rows: 7,
                        }),
                    }),
                }),
                title: "tab 10".to_string(),
                unlisted_splits: false,
                window_id: WireId(10),
            }],
        }]
    );
}

#[test]
fn a_float_is_listed_in_fractions_of_the_tab_whatever_it_is_anchored_to() {
    let place = |float: &mut Float| {
        float.origin = (0.5, 0.25);
        float.size = (0.5, 0.5);
    };
    let root = beside(0.25, leaf(1), stacked(0.5, leaf(2), leaf(3)));
    let tab = FakeTab::new(FIRST, 10, root)
        .with_float(4, FloatAnchor::Pane(pane(3)), place)
        .with_float(5, FloatAnchor::Tab, place)
        .with_float(6, FloatAnchor::Pane(pane(3)), |float| {
            place(float);
            float.state = FloatState::Maximized;
        })
        .with_float(7, FloatAnchor::Window, |float| {
            place(float);
            float.state = FloatState::Collapsed;
        });

    let windows = listed(&[tab]);
    let floats = &windows[0].tabs[0].floats;

    assert_area(&floats[0], 0.625, 0.625, 0.375, 0.25);
    assert_area(&floats[1], 0.5, 0.25, 0.5, 0.5);
    assert_area(&floats[2], 0.25, 0.5, 0.75, 0.5);
    assert_area(&floats[3], 0.5, 0.25, 0.5, 0.5);
    let states: Vec<_> = floats
        .iter()
        .map(|float| (float.pane_id.0, float.state))
        .collect();
    assert_eq!(
        states,
        [
            (104, WireFloatState::Normal),
            (105, WireFloatState::Normal),
            (106, WireFloatState::Maximized),
            (107, WireFloatState::Collapsed),
        ]
    );
}

#[test]
fn a_change_of_the_operating_side_is_an_event_under_the_same_revision() {
    let mut layout = RemoteLayout::default();
    let mut tab = FakeTab::new(FIRST, 10, leaf(1));
    refresh(&mut layout, std::slice::from_ref(&tab));
    let mut now = Instant::now();
    layout.take_events(true, now);

    for operator in [Some("office-mbp"), Some("laptop"), None] {
        tab.operated_by = operator.map(str::to_owned);
        refresh(&mut layout, std::slice::from_ref(&tab)).unwrap();
        now += EVENT_INTERVAL;
        let events = layout.take_events(true, now);

        assert_eq!(events.windows.len(), 1);
        assert_eq!(events.windows[0].revision, 1);
        assert_eq!(events.windows[0].tabs[0].operated_by.as_deref(), operator);
    }
}

#[test]
fn tabs_are_listed_in_tab_bar_order_within_their_window() {
    let windows = listed(&[
        FakeTab::new(FIRST, 10, leaf(1)).at(2),
        FakeTab::new(SECOND, 20, leaf(2)),
        FakeTab::new(FIRST, 11, leaf(3)).at(0),
        FakeTab::new(FIRST, 12, leaf(4)).at(1),
        FakeTab::new(SECOND, 21, leaf(5)),
    ]);

    let order: Vec<_> = windows
        .iter()
        .map(|window| {
            let tabs: Vec<_> = window.tabs.iter().map(|tab| tab.window_id.0).collect();
            (window.window_group_id.0, tabs)
        })
        .collect();
    assert_eq!(order, [(1, vec![11, 12, 10]), (2, vec![20, 21])]);
}

#[test]
fn a_pane_that_cannot_be_attached_is_left_out_with_what_it_alone_fills() {
    let mixed = beside(0.5, leaf(1), stacked(0.5, leaf(2), leaf(3)));
    let windows = listed(&[
        FakeTab::new(FIRST, 10, mixed).with_remote_pane(1),
        FakeTab::new(FIRST, 11, leaf(4)).with_remote_pane(4),
        FakeTab::new(SECOND, 20, leaf(5)).with_remote_pane(5),
    ]);

    assert_eq!(windows.len(), 1);
    assert_eq!(windows[0].tabs.len(), 1);
    assert_eq!(
        windows[0].tabs[0].root,
        Some(LayoutNode::Split {
            first: Box::new(wire_pane(2)),
            orientation: WireOrientation::Vertical,
            ratio: 0.5,
            second: Box::new(wire_pane(3)),
        })
    );
}

#[test]
fn an_unchanged_layout_is_neither_built_nor_published_again() {
    let mut layout = RemoteLayout::default();
    let tabs = [
        FakeTab::new(FIRST, 10, beside(0.5, leaf(1), leaf(2))).with_float(
            3,
            FloatAnchor::Tab,
            |_| {},
        ),
        FakeTab::new(SECOND, 20, leaf(4)),
    ];
    assert!(refresh(&mut layout, &tabs).is_some());
    let _ = layout.take_events(true, Instant::now());

    let again = refresh_with(&mut layout, &tabs, |_, _| panic!("a pane was listed again"));

    assert_eq!(again, None);
    assert!(!layout.has_news());
}

#[test]
fn every_change_of_structure_takes_the_next_revision() {
    let mut layout = RemoteLayout::default();
    let mut tabs = vec![FakeTab::new(FIRST, 10, beside(0.5, leaf(1), leaf(2)))];
    refresh(&mut layout, &tabs);
    let mut expected = 1;
    assert_eq!(layout.revision(1), Some(expected));

    type Change = fn(&mut Vec<FakeTab>);
    let changes: [(&str, Change); 9] = [
        ("ratio", |tabs| tabs[0].root = beside(0.6, leaf(1), leaf(2))),
        ("ratio back", |tabs| {
            tabs[0].root = beside(0.5, leaf(1), leaf(2))
        }),
        ("swap", |tabs| tabs[0].root = beside(0.5, leaf(2), leaf(1))),
        ("turn", |tabs| tabs[0].root = stacked(0.5, leaf(2), leaf(1))),
        ("new tab", |tabs| {
            tabs.push(FakeTab::new(FIRST, 11, leaf(3)).at(1))
        }),
        ("tab order", |tabs| tabs[0].place = 2),
        ("new float", |tabs| {
            tabs[0] = tabs[0].clone().with_float(4, FloatAnchor::Tab, |_| {})
        }),
        ("float place", |tabs| tabs[0].floats[0].origin.0 += 0.01),
        ("float state", |tabs| {
            tabs[0].floats[0].state = FloatState::Collapsed
        }),
    ];
    for (name, change) in changes {
        change(&mut tabs);
        assert!(refresh(&mut layout, &tabs).is_some(), "{name}");
        expected += 1;
        assert_eq!(layout.revision(1), Some(expected), "{name}");
    }
}

#[test]
fn grids_titles_and_auto_approval_go_out_under_the_same_revision() {
    let mut layout = RemoteLayout::default();
    let mut tabs = [FakeTab::new(FIRST, 10, leaf(1))];
    refresh(&mut layout, &tabs);

    let changes: [fn(&mut FakeTab); 3] = [
        |tab| {
            tab.grids.insert(pane(1), GridSize::new(100, 30));
        },
        |tab| tab.title = "build".to_string(),
        |tab| tab.auto_approves = true,
    ];
    for change in changes {
        let _ = layout.take_events(true, Instant::now());
        change(&mut tabs[0]);
        let windows = refresh(&mut layout, &tabs).expect("published");
        assert_eq!(windows[0].revision, 1);
        assert!(layout.has_news());
    }
}

#[test]
fn a_title_cleared_until_the_next_frame_is_listed_as_what_it_resolves_to() {
    let mut layout = RemoteLayout::default();
    let mut tabs = [FakeTab::new(FIRST, 10, leaf(1))];
    tabs[0].title = "resolved".to_string();
    refresh(&mut layout, &tabs);
    let _ = layout.take_events(true, Instant::now());

    tabs[0].title.clear();

    assert_eq!(refresh(&mut layout, &tabs), None);
    assert!(!layout.has_news());
}

#[test]
fn a_change_made_while_nobody_was_served_takes_a_new_revision() {
    let mut layout = RemoteLayout::default();
    refresh(&mut layout, &[FakeTab::new(FIRST, 10, leaf(1))]);
    let _ = layout.take_events(false, Instant::now());

    let changed = [FakeTab::new(FIRST, 10, beside(0.5, leaf(1), leaf(2)))];
    let windows = refresh(&mut layout, &changed).expect("published");

    assert_eq!(windows[0].revision, 2);
}

#[test]
fn a_moved_pane_changes_both_windows_and_no_other() {
    let third = WindowGroupId(3);
    let mut layout = RemoteLayout::default();
    let start = Instant::now();
    refresh(
        &mut layout,
        &[
            FakeTab::new(FIRST, 10, beside(0.5, leaf(1), leaf(2))),
            FakeTab::new(SECOND, 20, leaf(3)),
            FakeTab::new(third, 30, leaf(4)),
        ],
    );
    let _ = layout.take_events(true, start);

    refresh(
        &mut layout,
        &[
            FakeTab::new(FIRST, 10, leaf(1)),
            FakeTab::new(SECOND, 20, beside(0.5, leaf(3), leaf(2))),
            FakeTab::new(third, 30, leaf(4)),
        ],
    );
    let events = layout.take_events(true, start + EVENT_INTERVAL);

    let sent: Vec<_> = events
        .windows
        .iter()
        .map(|window| (window.window_group_id.0, window.revision))
        .collect();
    assert_eq!(sent, [(1, 2), (2, 2)]);
    assert_eq!(layout.revision(3), Some(1));
}

#[test]
fn a_moved_pane_stays_attached_whichever_window_was_sent_last() {
    use crate::mirror::DeviceMirror;
    let whole = beside(0.5, leaf(1), leaf(2));
    let before = |title: &str, renamed: WindowGroupId| {
        let mut tabs = [
            FakeTab::new(FIRST, 10, whole.clone()),
            FakeTab::new(SECOND, 20, leaf(3)),
        ];
        let renamed = tabs.iter_mut().find(|tab| tab.group == renamed).unwrap();
        renamed.title = title.to_string();
        tabs
    };
    let moves = [
        [
            FakeTab::new(FIRST, 10, leaf(1)),
            FakeTab::new(SECOND, 20, beside(0.5, leaf(3), leaf(2))),
        ]
        .to_vec(),
        [FakeTab::new(
            SECOND,
            20,
            beside(0.5, leaf(3), whole.clone()),
        )]
        .to_vec(),
    ];
    for after in moves {
        for sent_last in [FIRST, SECOND] {
            let start = Instant::now();
            let mut layout = RemoteLayout::default();
            let mut mirror = DeviceMirror::new("start", PaneId::alloc);
            refresh(&mut layout, &before("first", sent_last));
            let events = layout.take_events(true, start);
            mirror.receive(events.windows, &events.closed);
            let local = [101, 102, 103].map(|pane| mirror.local_pane(pane));
            assert!(local.iter().all(Option::is_some));

            let renamed_at = start + EVENT_INTERVAL * 2;
            refresh(&mut layout, &before("renamed", sent_last));
            let events = layout.take_events(true, renamed_at);
            assert_eq!(events.windows.len(), 1);
            mirror.receive(events.windows, &events.closed);

            refresh(&mut layout, &after);
            let held = layout.take_events(true, renamed_at + EVENT_INTERVAL / 2);
            assert!(held.windows.is_empty() && held.closed.is_empty());
            let events =
                layout.take_events(false, held.next.expect("the move is still to be sent"));
            mirror.receive(events.windows, &events.closed);

            assert_eq!(
                [101, 102, 103].map(|pane| mirror.local_pane(pane)),
                local,
                "{sent_last:?} was sent last"
            );
            assert_eq!(mirror.windows().count(), after.len());
        }
    }
}

#[test]
fn a_window_listed_again_before_the_next_event_is_not_reported_closed() {
    let mut layout = RemoteLayout::default();
    let start = Instant::now();
    let shown = || FakeTab::new(FIRST, 10, leaf(1));
    refresh(&mut layout, &[shown()]);
    let _ = layout.take_events(true, start);

    refresh(&mut layout, &[shown().with_remote_pane(1)]);
    let held = layout.take_events(true, start);
    assert!(held.closed.is_empty());
    refresh(&mut layout, &[shown()]);
    let _ = layout.take_events(true, start);

    let events = layout.take_events(false, start + EVENT_INTERVAL);
    assert!(events.closed.is_empty());
    assert_eq!(events.windows.len(), 1);
}

#[test]
fn a_drag_sends_one_event_per_interval_and_always_the_last_state() {
    let mut layout = RemoteLayout::default();
    let start = Instant::now();
    refresh(
        &mut layout,
        &[FakeTab::new(FIRST, 10, beside(0.5, leaf(1), leaf(2)))],
    );
    let _ = layout.take_events(false, start);

    let mut sent = Vec::new();
    for step in 0..100_u32 {
        let now = start + Duration::from_millis(u64::from(step) * 3);
        let ratio = 0.2 + step as f32 * 0.005;
        refresh(
            &mut layout,
            &[FakeTab::new(FIRST, 10, beside(ratio, leaf(1), leaf(2)))],
        );
        let events = layout.take_events(true, now);
        sent.extend(events.windows.into_iter().map(|window| (now, window)));
        if step == 99 {
            let due = events.next.expect("the last state is still to be sent");
            assert!(
                layout
                    .take_events(false, due - Duration::from_millis(1))
                    .windows
                    .is_empty()
            );
            let last = layout.take_events(false, due);
            assert_eq!(last.next, None);
            sent.extend(last.windows.into_iter().map(|window| (due, window)));
        }
    }

    assert!(sent.len() > 2);
    for pair in sent.windows(2) {
        assert!(pair[1].0 - pair[0].0 >= EVENT_INTERVAL);
    }
    let (_, last) = sent.last().unwrap();
    assert_eq!(Some(last), layout.listed(1));
    assert_eq!(last.revision, 101);
    let Some(LayoutNode::Split { ratio, .. }) = last.tabs[0].root else {
        panic!("the tab is split");
    };
    assert_eq!(ratio, f64::from(0.2 + 99_f32 * 0.005));
}

#[test]
fn nothing_is_queued_for_a_subscriber_yet_to_come() {
    let mut layout = RemoteLayout::default();
    let start = Instant::now();
    refresh(&mut layout, &[FakeTab::new(FIRST, 10, leaf(1))]);
    refresh(&mut layout, &[FakeTab::new(SECOND, 20, leaf(2))]);

    let unheard = layout.take_events(false, start);
    assert!(unheard.windows.is_empty() && unheard.closed.is_empty());
    assert_eq!(unheard.next, None);

    let later = layout.take_events(true, start + EVENT_INTERVAL);
    assert!(later.windows.is_empty() && later.closed.is_empty());
}

#[test]
fn a_window_that_closes_or_loses_its_last_listed_pane_is_reported_once() {
    let mut layout = RemoteLayout::default();
    let start = Instant::now();
    let both = [
        FakeTab::new(FIRST, 10, beside(0.5, leaf(1), leaf(2))).with_remote_pane(2),
        FakeTab::new(SECOND, 20, leaf(3)),
    ];
    refresh(&mut layout, &both);
    let _ = layout.take_events(true, start);

    let left = [FakeTab::new(FIRST, 10, leaf(2)).with_remote_pane(2)];
    assert_eq!(refresh(&mut layout, &left), Some(Vec::new()));
    let events = layout.take_events(true, start + EVENT_INTERVAL);
    assert!(events.windows.is_empty());
    assert_eq!(events.closed, [1, 2]);

    assert_eq!(refresh(&mut layout, &left), None);
    assert!(!layout.has_news());
}

#[test]
fn a_change_is_refused_for_a_stale_revision_or_a_window_that_is_gone() {
    let mut layout = RemoteLayout::default();
    refresh(&mut layout, &[FakeTab::new(FIRST, 10, leaf(1))]);
    refresh(
        &mut layout,
        &[FakeTab::new(FIRST, 10, beside(0.5, leaf(1), leaf(2)))],
    );

    assert!(layout.check(1, None).is_ok());
    assert!(layout.check(1, Some(2)).is_ok());
    for stale in [1, 3] {
        assert!(matches!(
            layout.check(1, Some(stale)),
            Err(IpcError::StaleRevision { current: 2 })
        ));
    }
    assert!(matches!(
        layout.check(9, Some(2)),
        Err(IpcError::UnknownPane)
    ));
}

#[test]
fn a_tab_is_found_only_in_the_window_that_holds_it() {
    let mut layout = RemoteLayout::default();
    refresh(
        &mut layout,
        &[
            FakeTab::new(FIRST, 10, leaf(1)),
            FakeTab::new(SECOND, 20, leaf(2)),
        ],
    );

    assert_eq!(layout.tab(1, WireId(10)).unwrap(), window(10));
    for (group, tab) in [(1, 20), (1, 99), (9, 10)] {
        assert!(matches!(
            layout.tab(group, WireId(tab)),
            Err(IpcError::UnknownPane)
        ));
    }
}

#[test]
fn a_path_leads_to_the_split_the_listing_shows() {
    use SplitChild::{First, Second};
    let root = beside(
        0.5,
        leaf(1),
        stacked(0.5, leaf(2), beside(0.5, leaf(3), leaf(4))),
    );
    let whole = &FakeTab::new(FIRST, 10, root);
    assert_eq!(path_in_tree(&whole, &[]), Some(vec![]));
    assert_eq!(
        path_in_tree(&whole, &[Second, Second]),
        Some(vec![ChildSide::Second, ChildSide::Second])
    );
    assert_eq!(path_in_tree(&whole, &[First]), None);
    assert_eq!(path_in_tree(&whole, &[Second, Second, First]), None);

    let pruned = &whole.clone().with_remote_pane(1);
    assert_eq!(path_in_tree(&pruned, &[]), Some(vec![ChildSide::Second]));
    assert_eq!(
        path_in_tree(&pruned, &[Second]),
        Some(vec![ChildSide::Second, ChildSide::Second])
    );
}

#[test]
fn a_ratio_reaches_the_split_its_path_names_and_no_other() {
    let mut tree = beside(0.5, leaf(1), stacked(0.5, leaf(2), leaf(3)));

    let changed = set_split_ratio(&mut tree, BOUNDS, &[ChildSide::Second], 0.25);
    assert_eq!(changed, Some(true));
    assert_eq!(tree, beside(0.5, leaf(1), stacked(0.25, leaf(2), leaf(3))));

    let before = tree.clone();
    let equal = set_split_ratio(&mut tree, BOUNDS, &[ChildSide::Second], 0.25);
    let missing = set_split_ratio(&mut tree, BOUNDS, &[ChildSide::First], 0.25);
    assert_eq!((equal, missing), (Some(false), None));
    assert_eq!(tree, before);
}

#[test]
fn a_ratio_leaves_both_sides_the_smallest_pane() {
    for (asked, kept) in [(0.0, 0.001), (1.0, 0.999)] {
        let mut tree = beside(0.5, leaf(1), leaf(2));
        assert_eq!(set_split_ratio(&mut tree, BOUNDS, &[], asked), Some(true));
        assert_eq!(tree, beside(kept, leaf(1), leaf(2)));
        assert_eq!(set_split_ratio(&mut tree, BOUNDS, &[], asked), Some(false));
    }
}

#[test]
fn a_remote_change_keeps_the_focus_zoom_and_pointer_of_the_host() {
    let before = TabFocus {
        focused: pane(1),
        hovered: Some(pane(2)),
        zoomed: Some(pane(1)),
        zoom_anim: None,
    };

    assert_eq!(HostFocus::Stays.after_arrival(before, pane(3)), before);
    assert_eq!(
        HostFocus::Follows.after_arrival(before, pane(3)),
        TabFocus {
            focused: pane(3),
            hovered: Some(pane(3)),
            zoomed: None,
            zoom_anim: None,
        }
    );
}

#[test]
fn the_keyboard_follows_a_moved_pane_and_leaves_no_window_it_need_not() {
    let place = |tab, group| TabPlace {
        tab: window(tab),
        group,
    };
    let held = place(10, FIRST);
    for can_focus_a_window_behind in [true, false] {
        let follows_to = |now| held.keyboard_follows_pane(now, can_focus_a_window_behind);
        let only_if_possible = |tab| can_focus_a_window_behind.then_some(window(tab));

        assert_eq!(follows_to(place(10, FIRST)), None, "the pane did not move");
        assert_eq!(
            follows_to(place(11, FIRST)),
            Some(window(11)),
            "another tab of its window is selected"
        );
        assert_eq!(
            follows_to(place(10, SECOND)),
            only_if_possible(10),
            "its tab was detached"
        );
        assert_eq!(
            follows_to(place(20, SECOND)),
            only_if_possible(20),
            "it moved to a tab of another window"
        );
    }
}

#[test]
fn a_float_hidden_under_the_host_hands_focus_where_the_local_command_does() {
    use FloatState::{Collapsed, Normal};
    use HostFocus::{Follows, Stays};
    let (split, toggled, other) = (pane(1), pane(2), pane(3));
    for host in [Follows, Stays] {
        assert_eq!(
            host.after_float_toggle(toggled, Collapsed, toggled, true, split),
            Some(split),
            "the focused float collapsed"
        );
        assert_eq!(
            host.after_float_toggle(toggled, Collapsed, other, false, split),
            None,
            "another float collapsed"
        );
        assert_eq!(
            host.after_float_toggle(toggled, Normal, other, true, split),
            Some(toggled),
            "it opened over the focused one, which its board collapsed"
        );
    }
    assert_eq!(
        Follows.after_float_toggle(toggled, Normal, split, false, split),
        Some(toggled)
    );
    assert_eq!(
        Stays.after_float_toggle(toggled, Normal, split, false, split),
        None
    );
}

#[test]
fn a_change_answers_with_a_revision_also_when_its_window_is_listed_no_more() {
    let mut layout = RemoteLayout::default();
    let host_tab = || FakeTab::new(FIRST, 10, leaf(1));
    let mirror = || FakeTab::new(FIRST, 11, leaf(2)).with_remote_pane(2);
    refresh(&mut layout, &[host_tab(), mirror()]);
    let before = layout.check(1, None).unwrap();

    let detached = FakeTab::new(SECOND, 10, beside(0.5, leaf(1), leaf(3)));
    refresh(&mut layout, &[mirror(), detached]);
    refresh(&mut layout, &[mirror(), FakeTab::new(SECOND, 10, leaf(1))]);

    assert_eq!(layout.revision(1), None);
    assert_eq!(layout.revision_after(1, Some(2), before), 2);
    assert_eq!(layout.revision_after(1, None, before), before);
    assert_eq!(layout.revision_after(2, Some(1), before), 2);
}

#[test]
fn a_local_float_over_a_tab_that_mirrors_another_server_is_listed_without_a_split() {
    let mut layout = RemoteLayout::default();
    let place = |float: &mut Float| {
        float.origin = (0.5, 0.25);
        float.size = (0.25, 0.5);
    };
    let mirror = || FakeTab::new(FIRST, 10, leaf(1)).with_remote_pane(1);
    let mut tab = mirror().with_float(2, FloatAnchor::Tab, place);
    let only_float = |windows: Option<Vec<WindowLayout>>| {
        let tab = windows.expect("published")[0].tabs[0].clone();
        assert_eq!((tab.root, tab.floats.len()), (None, 1));
        tab.floats[0].clone()
    };

    let open = only_float(refresh(&mut layout, std::slice::from_ref(&tab)));
    assert_eq!((open.pane_id.0, open.state), (102, WireFloatState::Normal));
    assert_area(&open, 0.5, 0.25, 0.25, 0.5);
    assert_eq!(layout.tab(1, WireId(10)).unwrap(), window(10));
    assert_eq!(path_in_tree(&&tab, &[]), None);

    tab.floats[0].state = FloatState::Collapsed;
    let collapsed = only_float(refresh(&mut layout, &[tab]));
    assert_eq!(collapsed.state, WireFloatState::Collapsed);
    assert_eq!(layout.revision(1), Some(2));

    assert_eq!(refresh(&mut layout, &[mirror()]), Some(Vec::new()));
}

#[test]
fn a_strip_dragged_low_opens_where_the_listing_says() {
    let bounds = FloatBounds {
        tab: BOUNDS,
        window: BOUNDS,
        panes: &[(pane(1), BOUNDS)],
        zoomed: None,
        pane_anchors_hidden: false,
    };
    let metrics = FloatMetrics {
        cell_w: 10,
        cell_h: 20,
        pad_w: 0,
        pad_h: 0,
        pad_left: 0,
    };
    let mut set = FloatSet::default();
    let id = pane(4);
    set.create(id, pane(1), &bounds, metrics).unwrap();
    let tab_of = |set: &FloatSet| FakeTab {
        floats: set.floats().to_vec(),
        ..FakeTab::new(FIRST, 10, leaf(1))
    };
    let place = |set: &FloatSet| listed(&[tab_of(set)])[0].tabs[0].floats[0].clone();
    let drawn_at = |set: &FloatSet| {
        let outer = set.placed(id, &bounds, metrics).unwrap().outer;
        f64::from(outer.y) / f64::from(BOUNDS.h)
    };
    let pixel = 1.0 / f64::from(BOUNDS.h);

    set.toggle_collapse(id);
    let start = Point::new(500, 100);
    let kind = crate::floating::FloatDragKind::Move;
    let drag = set.begin_drag(id, kind, start, &bounds, metrics).unwrap();
    set.drag_to(&drag, Point::new(500, 520), &bounds, metrics);
    let strip = place(&set);
    assert!(strip.y > 0.9, "{strip:?}");
    assert!((strip.y - drawn_at(&set)).abs() <= pixel);

    set.toggle_collapse(id);
    let opened = place(&set);
    assert_eq!(opened.state, WireFloatState::Normal);
    assert!(opened.y + opened.h <= 1.0 + 1e-9, "{opened:?}");
    assert!((opened.y - drawn_at(&set)).abs() <= pixel, "{opened:?}");
}

#[test]
fn a_listing_withdrawn_with_the_last_client_is_published_anew_under_its_revision() {
    let mut layout = RemoteLayout::default();
    let tabs = [FakeTab::new(FIRST, 10, leaf(1))];
    let first = refresh(&mut layout, &tabs);
    assert!(first.is_some());
    assert_eq!(refresh(&mut layout, &tabs), None);

    assert!(layout.withdraw());
    assert!(!layout.withdraw());

    assert_eq!(refresh(&mut layout, &tabs), first);
}

#[test]
fn a_tab_reaches_its_place_without_the_selected_one_leaving_the_bar() {
    let start = [1, 2, 3, 4, 5];
    for from in 0..start.len() {
        for to in 0..start.len() {
            for selected in start {
                let moved = start[from];
                let mut expected = start.to_vec();
                expected.remove(from);
                expected.insert(to, moved);

                let mut bar = start.to_vec();
                for step in unselected_tab_steps(&start, from, to, moved == selected) {
                    assert_ne!(step.tab, selected);
                    bar.retain(|tab| *tab != step.tab);
                    let beside = bar.iter().position(|tab| *tab == step.beside).unwrap();
                    bar.insert(beside + usize::from(step.after), step.tab);
                }
                assert_eq!(bar, expected, "{moved} to {to}, {selected} selected");
            }
        }
    }
}

fn backend_source(events: EventSink, pending: IpcPendingTable) -> BackendSource {
    BackendSource {
        shared: Arc::default(),
        pending,
        next_request: Arc::default(),
        timeline: SharedService::new(None),
        widgets: SharedService::new(None),
        clients: OpenSessions::new(events.clone()),
        events,
    }
}

struct HostState {
    tabs: Vec<FakeTab>,
    newest_id: u64,
    question: Option<ConfirmDialogSession>,
    programs: HashMap<PaneId, String>,
    parents: Vec<(PaneId, PaneId)>,
    asked: Vec<LayoutChange>,
}

impl ClosingHost for HostState {
    fn ordinary_tab_count(&self) -> usize {
        self.tabs.len()
    }

    fn panes_ending_with(&self, closes: Closes) -> Vec<ClosingPane> {
        let (Closes::Pane(window, _) | Closes::Tab(window)) = closes;
        let tab = self.tabs.iter().find(|tab| tab.window == window).unwrap();
        let mut floats = FloatSet::default();
        floats.adopt(tab.floats.clone());
        let mut panes = match closes {
            Closes::Pane(_, pane) => {
                let mut panes = floats.closing_with_pane(pane, false, false);
                panes.push(pane);
                panes
            }
            Closes::Tab(_) => {
                let mut panes = visible_pane_ids(&tab.root, None);
                panes.extend(floats.closing_with_tab(false));
                panes
            }
        };
        panes.extend(workers_closing_with(&panes, &self.parents));
        panes
            .into_iter()
            .map(|pane| ClosingPane {
                kind: if self.parents.iter().any(|(worker, _)| *worker == pane) {
                    ClosingPaneKind::Worker
                } else if split_tree::contains_pane(&tab.root, pane) {
                    ClosingPaneKind::Split
                } else {
                    ClosingPaneKind::Float
                },
                pane_id: ipc_id(window, pane).into(),
                program: self.programs.get(&pane).cloned(),
                running: self.programs.contains_key(&pane),
            })
            .collect()
    }
}

impl HostState {
    fn close(
        &mut self,
        closes: Closes,
        confirmed: bool,
        named: &[ClosingPane],
    ) -> Result<Option<PaneId>, IpcError> {
        close_from_afar(self, closes, confirmed.then_some(named), |host| {
            let ending: Vec<PaneId> = host
                .panes_ending_with(closes)
                .iter()
                .map(|pane| listed_pane(pane.pane_id.0))
                .collect();
            if let Closes::Tab(window) = closes {
                host.tabs.retain(|tab| tab.window != window);
            }
            for tab in &mut host.tabs {
                tab.floats.retain(|float| !ending.contains(&float.id));
                for pane in &ending {
                    extract_pane(&mut tab.root, *pane);
                }
            }
        })?;
        Ok(None)
    }

    fn next_id(&mut self) -> u64 {
        self.newest_id += 1;
        self.newest_id
    }

    fn tab_of(&mut self, pane: PaneId) -> Option<&mut FakeTab> {
        let mut tabs = self.tabs.iter_mut();
        tabs.find(|tab| split_tree::contains_pane(&tab.root, pane))
    }

    fn split(&mut self, target: PaneId, direction: Direction) -> Result<PaneId, IpcError> {
        let created = pane(self.next_id());
        let tab = self.tab_of(target).ok_or(IpcError::UnknownPane)?;
        let is_added = split_pane_in_direction(&mut tab.root, target, created, direction);
        is_added.then_some(created).ok_or_else(no_room_for_a_pane)
    }

    fn change(&mut self, change: LayoutChange) -> Result<Option<PaneId>, IpcError> {
        self.asked.push(change.clone());
        match change {
            LayoutChange::ClosePane {
                pane_id,
                confirmed,
                named,
            } => {
                let pane = listed_pane(pane_id.0);
                let is_float = |tab: &FakeTab| tab.floats.iter().any(|float| float.id == pane);
                let mut tabs = self.tabs.iter();
                let tab = tabs
                    .find(|tab| is_float(tab) || split_tree::contains_pane(&tab.root, pane))
                    .ok_or(IpcError::UnknownPane)?;
                let splits = visible_pane_ids(&tab.root, None).len();
                let closes = Closes::for_pane(tab.window, pane, is_float(tab), splits);
                self.close(closes, confirmed, &named)
            }
            LayoutChange::CloseTab {
                window_id,
                confirmed,
                named,
            } => {
                let window = WindowId::from(window_id.0);
                if self.tabs.iter().all(|tab| tab.window != window) {
                    return Err(IpcError::UnknownPane);
                }
                self.close(Closes::Tab(window), confirmed, &named)
            }
            LayoutChange::Split { from_pane_id, side } => self
                .split(listed_pane(from_pane_id.0), direction_of(side))
                .map(Some),
            LayoutChange::MovePane {
                pane_id,
                target_pane_id,
                edge,
            } => {
                let (moved, target) = (listed_pane(pane_id.0), listed_pane(target_pane_id.0));
                let from = self.tab_of(moved).ok_or(IpcError::UnknownPane)?;
                extract_pane(&mut from.root, moved);
                let to = self.tab_of(target).ok_or(IpcError::UnknownPane)?;
                split_pane_in_direction(&mut to.root, target, moved, direction_of(edge));
                Ok(None)
            }
            LayoutChange::SwapPanes {
                pane_id,
                target_pane_id,
            } => {
                let (pane, target) = (listed_pane(pane_id.0), listed_pane(target_pane_id.0));
                let tab = self.tab_of(pane).ok_or(IpcError::UnknownPane)?;
                let is_swapped = split_tree::swap_pane(&mut tab.root, pane, target);
                is_swapped.then_some(None).ok_or(IpcError::UnknownPane)
            }
            _ => Err(IpcError::Unsupported("change")),
        }
    }

    fn carry_out(
        &mut self,
        action: IpcActionKind,
        layout: &mut RemoteLayout,
        publish: impl Fn(&[FakeTab], &mut RemoteLayout),
    ) -> Result<IpcActionReply, IpcError> {
        match action {
            IpcActionKind::NewTab { .. } => {
                let id = self.next_id();
                self.tabs.push(FakeTab::new(FIRST, id, leaf(id)));
                Ok(IpcActionReply::NewPane(ipc_id(window(id), pane(id))))
            }
            IpcActionKind::Split { pane, .. } => self
                .split(listed_pane(pane), Direction::Right)
                .map(|created| IpcActionReply::NewPane(ipc_id(window(0), created))),
            IpcActionKind::ApplyLayout {
                window_group,
                expected_revision,
                change,
            } => {
                publish(&self.tabs, layout);
                let before = layout.check(window_group, expected_revision)?;
                let created = self.change(change)?;
                publish(&self.tabs, layout);
                Ok(IpcActionReply::LayoutApplied(LayoutApplied {
                    pane_id: created.map(|pane| ipc_id(window(0), pane).into()),
                    revision: layout.revision_after(window_group, None, before),
                }))
            }
            _ => Err(IpcError::Unsupported("action")),
        }
    }
}

fn listed_pane(ipc_id: u64) -> PaneId {
    pane(ipc_id - 100)
}

pub(in crate::app) struct ServedHost {
    state: Arc<Mutex<HostState>>,
    backends: BackendSource,
    pub(in crate::app) broadcaster: noa_ipc::Broadcaster,
}

impl ServedHost {
    fn start(tabs: Vec<FakeTab>, question: Option<ConfirmDialogSession>) -> Self {
        let state = Arc::new(Mutex::new(HostState {
            tabs,
            newest_id: 50,
            question,
            programs: HashMap::new(),
            parents: Vec::new(),
            asked: Vec::new(),
        }));
        let (sender, heard) = crossbeam_channel::unbounded();
        let events: EventSink = Arc::new(move |event| sender.send(event).is_ok());
        let host = Self {
            state: Arc::clone(&state),
            backends: backend_source(events, Arc::default()),
            broadcaster: noa_ipc::Broadcaster::new(),
        };
        let shared = Arc::clone(&host.backends.shared);
        let pending = Arc::clone(&host.backends.pending);
        let clients = Arc::clone(&host.backends.clients.snapshots);
        let broadcaster = host.broadcaster.clone();
        std::thread::spawn(move || {
            act_as_the_ui_thread(&state, &heard, &shared, &pending, &clients, &broadcaster);
        });
        host
    }

    pub(in crate::app) fn with_two_windows() -> Self {
        let tabs = vec![
            FakeTab::new(FIRST, 10, beside(0.25, leaf(1), leaf(2))),
            FakeTab::new(SECOND, 20, stacked(0.75, leaf(3), leaf(4))),
        ];
        Self::start(tabs, None)
    }

    pub(in crate::app) fn with_one_pane_in_each_of_two_windows() -> Self {
        let tabs = vec![
            FakeTab::new(FIRST, 10, leaf(1)),
            FakeTab::new(SECOND, 20, leaf(2)),
        ];
        Self::start(tabs, None)
    }

    fn with_two_windows_whose_first_holds_two_panes() -> Self {
        let tabs = vec![
            FakeTab::new(FIRST, 10, beside(0.5, leaf(1), leaf(2))),
            FakeTab::new(SECOND, 20, leaf(3)),
        ];
        Self::start(tabs, None)
    }

    pub(in crate::app) fn with_panes_left_out_of_the_listing() -> Self {
        let beside_a_remote_pane =
            FakeTab::new(FIRST, 10, beside(0.5, leaf(1), leaf(2))).with_remote_pane(2);
        let floats_over_a_remote_pane = FakeTab::new(SECOND, 20, leaf(3))
            .with_remote_pane(3)
            .with_float(4, FloatAnchor::Tab, |_| {})
            .with_float(5, FloatAnchor::Tab, |_| {});
        Self::start(vec![beside_a_remote_pane, floats_over_a_remote_pane], None)
    }

    pub(in crate::app) fn run(&self, ipc_id: u64, program: &str) {
        let pane = listed_pane(ipc_id);
        let program = program.to_string();
        self.state.lock().programs.insert(pane, program);
    }

    pub(in crate::app) fn asked(&self) -> Vec<LayoutChange> {
        self.state.lock().asked.clone()
    }

    fn close_pane(&self, ipc_id: u64, agreed: Option<&[ClosingPane]>) -> Result<(), IpcError> {
        let change = LayoutChange::ClosePane {
            pane_id: WireId(ipc_id),
            confirmed: agreed.is_some(),
            named: agreed.unwrap_or_default().to_vec(),
        };
        self.close_in_its_window(change, |tab| {
            crate::mirror::tab_panes(tab).contains(&ipc_id)
        })
    }

    fn close_tab(&self, tab: u64, agreed: Option<&[ClosingPane]>) -> Result<(), IpcError> {
        let change = LayoutChange::CloseTab {
            window_id: WireId(tab),
            confirmed: agreed.is_some(),
            named: agreed.unwrap_or_default().to_vec(),
        };
        self.close_in_its_window(change, |listed| listed.window_id.0 == tab)
    }

    fn close_in_its_window(
        &self,
        change: LayoutChange,
        holds_it: impl Fn(&TabLayout) -> bool,
    ) -> Result<(), IpcError> {
        let backend = self.backend();
        let mut listed = None;
        wait_until("the listing", || {
            listed = backend.list_windows().ok();
            listed.is_some()
        });
        let listed = listed.unwrap();
        let window = listed
            .iter()
            .find(|window| window.tabs.iter().any(&holds_it));
        let group = window.expect("it is listed").window_group_id.0;
        backend.apply_layout(group, None, change).map(|_| ())
    }

    pub(in crate::app) fn open_panes(&self) -> Vec<u64> {
        let state = self.state.lock();
        let panes = state.tabs.iter().flat_map(|tab| {
            let floats = tab.floats.iter().map(|float| float.id);
            let splits = visible_pane_ids(&tab.root, None);
            splits
                .into_iter()
                .chain(floats)
                .map(|pane| ipc_id(tab.window, pane))
        });
        panes.collect()
    }

    pub(in crate::app) fn backend(&self) -> Arc<dyn IpcBackend> {
        Arc::new(self.backends.backend())
    }

    pub(in crate::app) fn listed(&self) -> Vec<WindowLayout> {
        self.backends.backend().list_windows().unwrap()
    }

    pub(in crate::app) fn trees(&self) -> Vec<(u64, SplitTree)> {
        let state = self.state.lock();
        let in_ipc_ids = |tab: &FakeTab| {
            let tree = with_panes(&tab.root, &|pane| PaneId::new(ipc_id(tab.window, pane)));
            (u64::from(tab.window), tree)
        };
        state.tabs.iter().map(in_ipc_ids).collect()
    }
}

pub(in crate::app) fn with_panes(tree: &SplitTree, name: &impl Fn(PaneId) -> PaneId) -> SplitTree {
    match tree {
        SplitTree::Leaf { pane } => SplitTree::leaf(name(*pane)),
        SplitTree::Split {
            orientation,
            ratio,
            first,
            second,
        } => SplitTree::split(
            *orientation,
            *ratio,
            with_panes(first, name),
            with_panes(second, name),
        ),
    }
}

fn act_as_the_ui_thread(
    state: &Mutex<HostState>,
    heard: &crossbeam_channel::Receiver<UserEvent>,
    shared: &Mutex<IpcShared>,
    pending: &IpcPendingTable,
    clients: &Snapshots,
    broadcaster: &noa_ipc::Broadcaster,
) {
    let mut layout = RemoteLayout::default();
    let publish = |tabs: &[FakeTab], layout: &mut RemoteLayout| {
        let listing = refresh(layout, tabs);
        layout.publish(listing, shared, broadcaster)
    };
    loop {
        let due = publish(&state.lock().tabs, &mut layout);
        let event = match due {
            Some(due) => heard.recv_deadline(due),
            None => heard.recv().map_err(Into::into),
        };
        match event {
            Ok(UserEvent::IpcAction { request_id }) => {
                let Some(asked) = pending.lock().remove(&request_id) else {
                    continue;
                };
                let mut state = state.lock();
                let result = state.carry_out(asked.action, &mut layout, |tabs, layout| {
                    publish(tabs, layout);
                });
                withdraw_close_question(&mut state.question, &result);
                drop(state);
                let _ = asked.reply.send(result);
            }
            Ok(UserEvent::RemoteHost(RemoteHostEvent::SessionsChanged)) => clients.publish(|| {
                publish(&state.lock().tabs, &mut layout);
            }),
            Ok(event) => panic!("{event:?} is nothing a client asks for"),
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => return,
        }
    }
}

#[test]
fn an_applied_change_takes_a_close_question_away_and_a_new_tab_or_split_leaves_it() {
    let question = ConfirmDialogSession {
        window_id: window(10),
        message: "Close it?".to_string(),
        hint: String::new(),
        action: ConfirmAction::CloseTab {
            window_id: window(10),
        },
        armed_at: None,
    };
    let host = ServedHost::start(vec![FakeTab::new(FIRST, 10, leaf(1))], Some(question));
    let message = || {
        let state = host.state.lock();
        let question = state.question.as_ref();
        question.map(|question| question.message.clone())
    };
    let unchanged = Some("Close it?".to_string());

    host.backend().new_tab(None).unwrap();
    assert_eq!(message(), unchanged);
    let right = noa_ipc::SplitDirection::Horizontal;
    host.backend().split(101, right).unwrap();
    assert_eq!(message(), unchanged);
    let split = LayoutChange::Split {
        from_pane_id: WireId(101),
        side: PaneSide::Down,
    };
    let stale = host.backend().apply_layout(1, Some(99), split.clone());
    assert!(matches!(stale, Err(IpcError::StaleRevision { .. })));
    assert_eq!(message(), unchanged);
    host.backend().apply_layout(1, None, split).unwrap();
    assert_eq!(message(), None);
}

#[test]
fn a_listing_never_asks_the_ui_thread() {
    let source = backend_source(
        Arc::new(|event| panic!("{event:?} reached the UI thread")),
        Arc::default(),
    );
    let windows = listed(&[FakeTab::new(FIRST, 10, leaf(1))]);
    let backend = source.backend();
    assert!(matches!(backend.list_windows(), Err(IpcError::NotReady(_))));

    source.shared.lock().windows = Some(Arc::new(windows.clone()));

    assert_eq!(backend.list_windows().unwrap(), windows);
    assert!(
        backend
            .capabilities()
            .contains(&noa_ipc::CAPABILITY_REMOTE_WINDOWS_V1)
    );
}

#[test]
fn a_change_takes_the_pending_action_path_and_returns_what_the_ui_thread_answers() {
    let pending = IpcPendingTable::default();
    let answered = pending.clone();
    let source = backend_source(
        Arc::new(move |event| {
            let UserEvent::IpcAction { request_id } = event else {
                panic!("{event:?} is no pending action");
            };
            let asked = answered.lock().remove(&request_id).unwrap();
            let IpcActionKind::ApplyLayout {
                window_group: 1,
                expected_revision: Some(7),
                change: LayoutChange::Equalize { window_id },
            } = asked.action
            else {
                panic!("another action was asked for");
            };
            let applied = LayoutApplied {
                pane_id: Some(window_id),
                revision: 8,
            };
            let reply = Ok(IpcActionReply::LayoutApplied(applied));
            asked.reply.send(reply).is_ok()
        }),
        pending,
    );
    let change = LayoutChange::Equalize {
        window_id: WireId(10),
    };

    let applied = source.backend().apply_layout(1, Some(7), change).unwrap();

    assert_eq!((applied.pane_id, applied.revision), (Some(WireId(10)), 8));
}

#[test]
fn a_pane_is_named_by_one_id_on_every_refresh() {
    let mut registry = crate::ipc_bridge::IpcRegistry::default();
    let listed_before = registry.mint(10, 1);
    let registry = Mutex::new(registry);
    let asked = Cell::new(0);

    let windows = refresh_with(
        &mut RemoteLayout::default(),
        &[FakeTab::new(FIRST, 10, leaf(1))],
        |window, pane| {
            asked.set(asked.get() + 1);
            registry.lock().mint(u64::from(window), pane.get())
        },
    )
    .unwrap();

    assert_eq!(asked.get(), 1);
    let Some(LayoutNode::Pane { pane_id, .. }) = windows[0].tabs[0].root else {
        panic!("the tab holds one pane");
    };
    assert_eq!(pane_id.0, listed_before);
}

fn named(result: Result<(), IpcError>) -> Vec<(ClosingPaneKind, u64, Option<String>)> {
    let Err(IpcError::ProgramsRunning { panes }) = result else {
        panic!("the close was {result:?}");
    };
    panes
        .into_iter()
        .map(|pane| (pane.kind, pane.pane_id.0, pane.program))
        .collect()
}

fn ending(result: Result<(), IpcError>) -> Vec<ClosingPane> {
    match result {
        Err(IpcError::ProgramsRunning { panes }) => panes,
        other => panic!("the close was {other:?}"),
    }
}

#[test]
fn two_closes_in_a_row_leave_the_last_pane_of_the_host_open() {
    let in_one_tab = ServedHost::start(
        vec![FakeTab::new(FIRST, 10, beside(0.5, leaf(1), leaf(2)))],
        None,
    );
    let in_two_windows = ServedHost::with_one_pane_in_each_of_two_windows();
    for host in [in_one_tab, in_two_windows] {
        host.close_pane(101, None).unwrap();
        let last = host.close_pane(102, None);
        assert!(matches!(last, Err(IpcError::LastPane)), "{last:?}");
        assert_eq!(host.open_panes(), [102]);
    }
}

#[test]
fn a_confirmation_never_closes_the_last_pane_or_tab() {
    let tab = FakeTab::new(FIRST, 10, leaf(1)).with_float(3, FloatAnchor::Tab, |_| {});
    let host = ServedHost::start(vec![tab], None);
    host.run(101, "cargo");
    for agreed in [None, Some(&[][..])] {
        let last = host.close_pane(101, agreed);
        assert!(matches!(last, Err(IpcError::LastPane)), "{last:?}");
        let last = host.close_tab(10, agreed);
        assert!(matches!(last, Err(IpcError::LastPane)), "{last:?}");
    }
    assert_eq!(host.open_panes(), [101, 103]);
    host.close_pane(103, None).unwrap();
    assert_eq!(host.open_panes(), [101]);
}

#[test]
fn a_tab_of_splits_is_the_last_of_the_host_as_a_whole() {
    let tab = FakeTab::new(FIRST, 10, beside(0.5, leaf(1), leaf(2)));
    let host = ServedHost::start(vec![tab], None);
    let last = host.close_tab(10, None);
    assert!(matches!(last, Err(IpcError::LastPane)), "{last:?}");
    assert_eq!(host.open_panes(), [101, 102]);
}

#[test]
fn a_close_names_the_floats_and_workers_that_go_with_a_pane() {
    let tab = FakeTab::new(FIRST, 10, beside(0.5, leaf(1), leaf(2)))
        .with_float(3, FloatAnchor::Pane(pane(1)), |_| {})
        .with_float(4, FloatAnchor::Pane(pane(2)), |_| {});
    let host = ServedHost::start(vec![tab], None);
    host.state.lock().parents = vec![(pane(4), pane(3))];
    host.run(104, "claude");

    let refused = named(host.close_pane(101, None));
    assert_eq!(
        refused,
        [
            (ClosingPaneKind::Float, 103, None),
            (ClosingPaneKind::Split, 101, None),
            (ClosingPaneKind::Worker, 104, Some("claude".to_string())),
        ]
    );
    assert_eq!(host.open_panes(), [101, 102, 103, 104]);

    let agreed = ending(host.close_pane(101, None));
    host.close_pane(101, Some(&agreed)).unwrap();
    assert_eq!(host.open_panes(), [102]);
}

#[test]
fn a_confirmation_closes_no_more_than_the_question_named() {
    let host = ServedHost::with_two_windows_whose_first_holds_two_panes();
    host.run(101, "cargo");
    let first = ending(host.close_tab(10, None));
    assert_eq!(first.len(), 2);

    let split = LayoutChange::Split {
        from_pane_id: WireId(102),
        side: PaneSide::Down,
    };
    let created = host.backend().apply_layout(1, None, split).unwrap();
    let second = ending(host.close_tab(10, Some(&first)));
    assert_eq!(second.len(), 3);
    assert!(
        second
            .iter()
            .any(|pane| Some(pane.pane_id) == created.pane_id)
    );
    assert_eq!(host.open_panes().len(), 4);

    host.close_tab(10, Some(&second)).unwrap();
    assert_eq!(host.open_panes(), [103]);
}

#[test]
fn a_worker_that_came_since_the_question_is_asked_about() {
    let tab = FakeTab::new(FIRST, 10, beside(0.5, leaf(1), leaf(2)))
        .with_float(3, FloatAnchor::Pane(pane(1)), |_| {})
        .with_float(4, FloatAnchor::Pane(pane(2)), |_| {});
    let host = ServedHost::start(vec![tab], None);
    host.run(101, "cargo");
    let first = ending(host.close_pane(101, None));
    assert_eq!(first.len(), 2);

    host.state.lock().parents = vec![(pane(4), pane(3))];
    let second = ending(host.close_pane(101, Some(&first)));
    assert_eq!(second.len(), 3);
    assert_eq!(host.open_panes(), [101, 102, 103, 104]);
    host.close_pane(101, Some(&second)).unwrap();
    assert_eq!(host.open_panes(), [102]);
}

#[test]
fn fewer_panes_than_the_question_named_close_without_another_one() {
    let host = ServedHost::with_two_windows_whose_first_holds_two_panes();
    host.run(101, "cargo");
    let asked = ending(host.close_tab(10, None));
    assert_eq!(asked.len(), 2);
    host.close_pane(102, None).unwrap();
    host.close_tab(10, Some(&asked)).unwrap();
    assert_eq!(host.open_panes(), [103]);
}

#[test]
fn an_agreement_is_about_the_panes_and_not_about_what_runs_in_them() {
    let host = ServedHost::with_two_windows_whose_first_holds_two_panes();
    host.run(101, "cargo");
    let asked = ending(host.close_tab(10, None));
    host.run(101, "vim");
    host.run(102, "claude");
    host.close_tab(10, Some(&asked)).unwrap();
    assert_eq!(host.open_panes(), [103]);
}

#[test]
fn a_remote_close_leaves_the_keyboard_of_the_host_where_it_was() {
    let (focused, closed, beside_it) = (pane(1), pane(2), pane(3));
    let mut tree = beside(0.5, leaf(1), beside(0.5, leaf(2), leaf(3)));
    let outcome = split_tree::close_pane_with_zoom(&mut tree, closed, Some(focused));
    assert_eq!(outcome.zoomed, Some(focused));
    let next = outcome.close_outcome.next_focus.unwrap();
    assert_eq!(next, beside_it);
    let stays = HostFocus::Stays;
    assert_eq!(stays.after_pane_close(focused, closed, next), focused);
    assert_eq!(stays.after_pane_close(closed, closed, next), next);
    let follows = HostFocus::Follows;
    assert_eq!(follows.after_pane_close(focused, closed, next), next);
}

#[test]
fn a_pane_beside_one_the_listing_leaves_out_closes_alone() {
    let host = ServedHost::with_panes_left_out_of_the_listing();
    let mut tabs = Vec::new();
    wait_until("the listing", || {
        let listed = host.backend().list_windows();
        tabs = listed
            .into_iter()
            .flatten()
            .flat_map(|it| it.tabs)
            .collect();
        !tabs.is_empty()
    });
    assert!(tabs.iter().all(|tab| tab.unlisted_splits));
    host.close_pane(101, None).unwrap();
    host.close_pane(104, None).unwrap();
    assert_eq!(host.open_panes(), [102, 103, 105]);
}

#[test]
fn a_remote_close_takes_the_functions_of_a_local_one_and_asks_nothing_at_the_host() {
    let source = include_str!("../remote_layout.rs");
    let body = &source[source.find("fn close_remotely(").unwrap()..];
    let body = &body[..body.find("\n    }\n").unwrap()];
    assert!(body.contains("app.close_pane(event_loop, window, pane, HostFocus::Stays)"));
    assert!(body.contains("app.close_tab(event_loop, window,"));
    assert!(!body.contains("request_close"));
}

#[test]
fn a_remote_swap_waits_for_the_keyboard_of_the_host_as_a_move_does_and_leaves_its_focus() {
    let source = include_str!("../remote_layout.rs");
    let body = &source[source.find("fn swap_panes_remotely(").unwrap()..];
    let body = &body[..body.find("\n    }\n").unwrap()];
    let busy = body.find("move_sessions(self, &[window], |app|").unwrap();
    let swap = body.find("app.commit_pane_swap(window, pane, target, HostFocus::Stays)");
    assert!(busy < swap.unwrap());
}
