use HostFloatState::{Collapsed, Maximized, Normal};
use noa_ipc::layout::{FloatAction as HostFloatAction, PaneSide, SplitChild};
use noa_ipc::{ApplyLayoutParams, WireId};

use super::super::changes::Asked;
use super::*;
use crate::commands::FloatAction;
use crate::mirror_sync::ApplyError;
use crate::split_tree::{ChildSide, SplitRatio};

type Sent = Arc<Mutex<Vec<(ApplyLayoutParams, Asked)>>>;

struct Bench {
    device: MirroredDevice,
    desk: FakeDesk,
    sent: Sent,
}

impl Bench {
    fn showing(windows: Vec<WindowLayout>) -> Self {
        Self::with(WindowChoice::All, windows)
    }

    fn with(choice: WindowChoice, windows: Vec<WindowLayout>) -> Self {
        let sent = Sent::default();
        let mut device = device(FakeLink::down(), FIRST, choice);
        let orders = Arc::clone(&sent);
        device.send_to_host = Some(Box::new(move |_, params, asked| {
            orders.lock().push((params, asked));
        }));
        let mut desk = FakeDesk::default();
        device.hear(replaced(FIRST, windows), &mut desk);
        Self { device, desk, sent }
    }

    fn order(&mut self, from: HostPaneId, order: HostOrder) {
        let (tab, _) = self.desk.find(from);
        self.device.order(tab, from, order);
    }

    fn sent(&self) -> Vec<(ApplyLayoutParams, Asked)> {
        std::mem::take(&mut *self.sent.lock())
    }

    fn only_sent(&self) -> ApplyLayoutParams {
        let mut sent = self.sent();
        assert_eq!(sent.len(), 1, "{sent:?}");
        sent.remove(0).0
    }

    fn hear(&mut self, windows: Vec<WindowLayout>) {
        assert_eq!(self.device.hear(changed(windows), &mut self.desk), None);
    }

    fn answer(
        &mut self,
        asked: Asked,
        result: Result<LayoutApplied, ApplyError>,
    ) -> Option<String> {
        match self
            .device
            .answered(Answer { asked, result }, &mut self.desk)?
        {
            AfterAClose::Tell(notice) => Some(notice),
            AfterAClose::Ask(..) => panic!("nothing was closed"),
        }
    }

    fn answer_with_pane(&mut self, pane: HostPaneId) {
        let result = Ok(LayoutApplied {
            pane_id: Some(pane.into()),
            revision: 2,
        });
        assert_eq!(self.answer(Asked::Other { tab: 10 }, result), None);
    }

    fn focus(&mut self, pane: HostPaneId) {
        let (tab, local) = self.desk.find(pane);
        self.desk.tabs.get_mut(&tab).unwrap().focused = local;
        self.desk.person_is_in = Some(tab);
    }

    fn focused_beside(&self, pane: HostPaneId) -> HostPaneId {
        let tab = self.desk.tab_of(pane);
        remote_of(&tab.surfaces[&tab.focused]).identity.pane_id
    }

    fn order_float(&mut self, float: HostPaneId, action: FloatAction) -> Asked {
        self.order(float, HostOrder::Float(action));
        let (_, asked) = self.sent().remove(0);
        asked
    }

    fn float_command(
        &mut self,
        float: HostPaneId,
        action: FloatAction,
        (revision, after): (u64, Vec<WindowLayout>),
        answer_comes_first: bool,
    ) {
        let asked = self.order_float(float, action);
        if answer_comes_first {
            assert_eq!(self.answer(asked, applied(revision)), None);
            self.hear(after);
        } else {
            self.hear(after);
            assert_eq!(self.answer(asked, applied(revision)), None);
        }
    }

    fn drag_to(&mut self, ratio: f32) {
        self.drag_in_the_tab_of(1, ratio);
    }

    fn drag_in_the_tab_of(&mut self, pane: HostPaneId, ratio: f32) {
        let (tab, _) = self.desk.find(pane);
        let path = Vec::new();
        self.device.want_ratio(tab, SplitRatio { path, ratio });
    }

    fn press_resize(&mut self, pane: HostPaneId, direction: Direction) {
        let (tab, local) = self.desk.find(pane);
        self.device.step_ratio(tab, local, direction);
    }

    fn one_step_from_here(&self, pane: HostPaneId, direction: Direction) -> SplitTree {
        let (tab, local) = self.desk.find(pane);
        let mut tree = self.desk.tabs[&tab].tree.clone();
        resize_split(&mut tree, local, direction, SPLIT_RESIZE_STEP_PX);
        tree
    }

    fn sent_ratios_by_tab(&self) -> Vec<(HostTabId, f64)> {
        self.sent()
            .into_iter()
            .map(|(params, _)| match params.change {
                LayoutChange::SetRatio {
                    window_id, ratio, ..
                } => (window_id.0, ratio),
                other => panic!("{other:?} is no ratio"),
            })
            .collect()
    }

    fn sent_ratios(&self) -> Vec<(Option<u64>, f64)> {
        self.sent()
            .into_iter()
            .map(|(params, asked)| match params.change {
                LayoutChange::SetRatio { ratio, .. } => {
                    assert_eq!(asked, RATIO);
                    (params.expected_revision, ratio)
                }
                other => panic!("{other:?} is no ratio"),
            })
            .collect()
    }
}

const RATIO: Asked = Asked::Ratio { tab: 10 };

fn applied(revision: u64) -> Result<LayoutApplied, ApplyError> {
    Ok(LayoutApplied {
        pane_id: None,
        revision,
    })
}

fn split_at(ratio: f64, first: LayoutNode, second: LayoutNode) -> LayoutNode {
    LayoutNode::Split {
        first: Box::new(first),
        orientation: HostSplit::Horizontal,
        ratio,
        second: Box::new(second),
    }
}

fn two_panes(revision: u64, ratio: f64) -> Vec<WindowLayout> {
    let root = split_at(ratio, pane(1), pane(2));
    vec![window(1, revision, vec![tab(10, root)])]
}

fn pane_1_under(floats: &[(HostPaneId, HostFloatState)]) -> TabLayout {
    let float = |(pane, state): &(HostPaneId, HostFloatState)| FloatLayout {
        cols: 40,
        h: 0.5,
        pane_id: (*pane).into(),
        rows: 10,
        state: *state,
        w: 0.25,
        x: 0.125,
        y: 0.25,
    };
    TabLayout {
        floats: floats.iter().map(float).collect(),
        ..tab(10, pane(1))
    }
}

fn floats_over_1(revision: u64, floats: &[(HostPaneId, HostFloatState)]) -> Vec<WindowLayout> {
    vec![window(1, revision, vec![pane_1_under(floats)])]
}

#[test]
fn a_float_collapsed_and_opened_again_is_what_the_close_command_closes() {
    for answer_comes_first in [true, false] {
        let mut bench = Bench::showing(floats_over_1(1, &[(2, Normal)]));
        bench.focus(2);
        let mut toggle = |revision, state| {
            let after = (revision, floats_over_1(revision, &[(2, state)]));
            bench.float_command(2, FloatAction::ToggleCollapse, after, answer_comes_first);
            bench.focused_beside(1)
        };
        assert_eq!(toggle(2, Collapsed), 1);
        assert_eq!(toggle(3, Normal), 2);

        bench.device.close_pane(bench.focused_beside(1));
        assert_eq!(
            bench.only_sent().change,
            unconfirmed(CloseTarget::Pane(2)),
            "{answer_comes_first}"
        );
        bench.hear(floats_over_1(4, &[]));
        assert_eq!(bench.desk.shown(), [[[1]]]);
    }
}

#[test]
fn a_close_of_the_only_split_names_the_tab_only_without_a_float_over_it() {
    for (floats, target) in [
        (&[(2, Normal)][..], CloseTarget::Pane(1)),
        (&[(2, Collapsed)], CloseTarget::Pane(1)),
        (&[], CloseTarget::Tab(10)),
    ] {
        let mut bench = Bench::showing(floats_over_1(7, floats));
        bench.device.close_pane(1);
        let sent = bench.only_sent();
        assert_eq!(sent.change, unconfirmed(target));
        assert_eq!(
            sent.expected_revision,
            Some(7),
            "a float that came since is not closed along"
        );
    }
}

#[test]
fn every_float_command_leaves_the_focus_where_it_belongs() {
    use FloatAction as Do;
    let cases = [
        (Do::ToggleCollapse, Collapsed, 2, 1),
        (Do::ToggleCollapse, Collapsed, 3, 3),
        (Do::ToggleCollapse, Collapsed, 1, 1),
        (Do::ToggleCollapse, Normal, 1, 2),
        (Do::ToggleCollapse, Normal, 3, 2),
        (Do::ToggleMaximize, Maximized, 1, 2),
        (Do::ToggleMaximize, Normal, 2, 2),
        (Do::ToggleFocus, Normal, 1, 2),
        (Do::FocusNext, Normal, 1, 2),
        (Do::FocusPrevious, Normal, 3, 2),
        (Do::CycleAnchor, Normal, 1, 1),
        (Do::CycleAnchor, Normal, 2, 2),
    ];
    for action in Do::ALL {
        let is_tried = cases.iter().any(|(tried, ..)| *tried == action);
        assert!(is_tried || action == Do::New, "{action:?}");
    }
    for (action, state, before, after) in cases {
        for answer_comes_first in [true, false] {
            let mut bench = Bench::showing(floats_over_1(1, &[(2, Normal), (3, Normal)]));
            bench.focus(before);
            let layout = (2, floats_over_1(2, &[(2, state), (3, Normal)]));
            bench.float_command(2, action, layout, answer_comes_first);
            assert_eq!(bench.focused_beside(1), after, "{action:?} from {before}");
            bench.hear(floats_over_1(3, &[(2, Normal), (3, Normal)]));
            assert_eq!(bench.focused_beside(1), after, "{action:?} once only");
        }
    }

    let mut bench = Bench::showing(floats_over_1(1, &[(2, Collapsed)]));
    bench.focus(1);
    let opened = bench.order_float(2, Do::ToggleCollapse);
    let made = bench.order_float(1, Do::New);
    assert_eq!(bench.answer(opened, applied(2)), None);
    let result = Ok(LayoutApplied {
        pane_id: Some(4.into()),
        revision: 3,
    });
    assert_eq!(bench.answer(made, result), None);
    bench.hear(floats_over_1(3, &[(2, Normal), (4, Normal)]));
    assert_eq!(bench.focused_beside(1), 4, "the new float came last");
}

#[test]
fn a_new_float_takes_the_focus_only_from_a_person_who_is_still_in_its_tab() {
    let layout = |revision, floats: &[(HostPaneId, HostFloatState)]| {
        let tabs = vec![pane_1_under(floats), tab(20, pane(5))];
        vec![window(1, revision, tabs)]
    };
    for (goes_to, focus_over_1) in [(None, 2), (Some(5), 1)] {
        for answer_comes_first in [true, false] {
            let mut bench = Bench::showing(layout(1, &[]));
            bench.focus(1);
            let asked = bench.order_float(1, FloatAction::New);
            if let Some(pane) = goes_to {
                bench.focus(pane);
            }
            let person_is_in = bench.desk.person_is_in;
            let made = Ok(LayoutApplied {
                pane_id: Some(2.into()),
                revision: 2,
            });
            let shown = layout(2, &[(2, Normal)]);
            if answer_comes_first {
                assert_eq!(bench.answer(asked, made), None);
                bench.hear(shown);
            } else {
                bench.hear(shown);
                assert_eq!(bench.answer(asked, made), None);
            }
            assert_eq!(bench.focused_beside(1), focus_over_1, "{goes_to:?}");
            assert_eq!(bench.desk.focused_as_ordered, [], "no tab is raised");
            assert_eq!(bench.desk.person_is_in, person_is_in);

            bench.focus(1);
            bench.hear(layout(3, &[(2, Normal)]));
            assert_eq!(bench.focused_beside(1), 1, "once only");
        }
    }
}

#[test]
fn a_float_takes_the_focus_when_its_command_is_done_and_the_person_is_still_there() {
    let collapsed = |revision| floats_over_1(revision, &[(2, Collapsed)]);
    let opened = |revision| floats_over_1(revision, &[(2, Normal)]);
    let bench = || {
        let mut bench = Bench::showing(collapsed(1));
        bench.focus(1);
        let asked = bench.order_float(2, FloatAction::ToggleCollapse);
        (bench, asked)
    };

    let (mut waits, asked) = bench();
    waits.answer(asked, applied(3));
    waits.hear(opened(2));
    assert_eq!(waits.focused_beside(1), 1, "an older layout is no answer");
    waits.hear(opened(3));
    assert_eq!(waits.focused_beside(1), 2);

    let (mut left, asked) = bench();
    left.desk.person_is_in = None;
    left.answer(asked, applied(2));
    left.hear(opened(2));
    left.desk.person_is_in = Some(left.desk.find(1).0);
    left.hear(opened(3));
    assert_eq!(left.focused_beside(1), 1);

    let (mut refused, asked) = bench();
    let message = "no".to_owned();
    let said = refused.answer(asked, Err(ApplyError::Refused { message }));
    assert!(said.is_some());
    refused.hear(opened(2));
    assert_eq!(refused.focused_beside(1), 1);

    let (mut gone, asked) = bench();
    gone.answer(asked, applied(2));
    gone.hear(floats_over_1(3, &[]));
    assert_eq!(gone.focused_beside(1), 1);
}

#[test]
fn a_host_that_cannot_swap_is_asked_nothing_else() {
    let mut bench = Bench::showing(two_panes(1, 0.5));
    bench.order(1, HostOrder::for_drop(2, PaneZone::Center));
    let (_, asked) = bench.sent().remove(0);
    let message = "invalid params: unknown variant `swapPanes`".to_owned();
    assert_eq!(
        bench.answer(asked, Err(ApplyError::Refused { message })),
        Some(
            "home-mini refused the change: invalid params: unknown variant `swapPanes`".to_owned()
        )
    );
    assert_eq!(bench.sent(), []);
    assert_eq!(bench.desk.shown(), [[[1, 2]]]);
}

#[test]
fn every_host_command_names_the_pane_or_the_tab_it_was_given_in() {
    let (from_pane_id, window_id) = (WireId(2), WireId(10));
    let mut bench = Bench::showing(vec![
        window(1, 7, vec![tab(10, split(pane(1), pane(2)))]),
        window(3, 1, vec![tab(30, pane(5))]),
    ]);
    let split = |side| LayoutChange::Split { from_pane_id, side };
    let float = |action| LayoutChange::Float {
        pane_id: from_pane_id,
        action,
    };
    for (order, change) in [
        (HostOrder::NewTab, LayoutChange::NewTab { from_pane_id }),
        (
            HostOrder::NewWindow,
            LayoutChange::NewWindow { from_pane_id },
        ),
        (HostOrder::Split(Direction::Left), split(PaneSide::Left)),
        (HostOrder::Split(Direction::Right), split(PaneSide::Right)),
        (HostOrder::Split(Direction::Up), split(PaneSide::Up)),
        (HostOrder::Split(Direction::Down), split(PaneSide::Down)),
        (
            HostOrder::EqualizeSplits,
            LayoutChange::Equalize { window_id },
        ),
        (
            HostOrder::MoveTab(-2),
            LayoutChange::MoveTab { window_id, by: -2 },
        ),
        (
            HostOrder::MoveTabToNewWindow,
            LayoutChange::MoveTabToNewWindow { window_id },
        ),
        (
            HostOrder::SetTitle(Some("build".to_owned())),
            LayoutChange::SetTitle {
                window_id,
                title: Some("build".to_owned()),
            },
        ),
        (
            HostOrder::SetTitle(None),
            LayoutChange::SetTitle {
                window_id,
                title: None,
            },
        ),
        (
            HostOrder::ToggleAutoApprove,
            LayoutChange::SetAutoApprove {
                window_id,
                on: true,
            },
        ),
        (
            HostOrder::Float(FloatAction::New),
            float(HostFloatAction::New),
        ),
        (
            HostOrder::Float(FloatAction::ToggleCollapse),
            float(HostFloatAction::ToggleCollapse),
        ),
        (
            HostOrder::Float(FloatAction::ToggleMaximize),
            float(HostFloatAction::ToggleMaximize),
        ),
        (
            HostOrder::Float(FloatAction::CycleAnchor),
            float(HostFloatAction::CycleAnchor),
        ),
        (
            HostOrder::MovePane {
                target: 5,
                edge: Direction::Up,
            },
            LayoutChange::MovePane {
                pane_id: from_pane_id,
                target_pane_id: 5.into(),
                edge: PaneSide::Up,
            },
        ),
        (
            HostOrder::SwapPanes { target: 1 },
            LayoutChange::SwapPanes {
                pane_id: from_pane_id,
                target_pane_id: 1.into(),
            },
        ),
    ] {
        bench.order(2, order);
        let sent = bench.only_sent();
        assert_eq!(sent.window_group_id, WireId(1));
        assert_eq!((sent.expected_revision, sent.change), (None, change));
    }
    assert_eq!(bench.desk.shown(), [[vec![1, 2]], [vec![5]]]);
}

#[test]
fn auto_approve_follows_the_host_and_is_toggled_from_what_it_says() {
    let mut bench = Bench::showing(vec![window(1, 1, vec![tab(10, pane(1))])]);
    let (here, _) = bench.desk.find(1);
    assert!(!bench.desk.auto_approves[&here]);
    let mut approving = tab(10, pane(1));
    approving.auto_approve = true;
    bench.hear(vec![window(1, 2, vec![approving])]);
    assert!(bench.desk.auto_approves[&here]);
    bench.order(1, HostOrder::ToggleAutoApprove);
    assert_eq!(
        bench.only_sent().change,
        LayoutChange::SetAutoApprove {
            window_id: 10.into(),
            on: false
        }
    );
}

#[test]
fn the_pane_that_answers_a_command_gets_the_focus_and_no_other() {
    let mut bench = Bench::showing(vec![window(1, 1, vec![tab(10, pane(1))])]);
    bench.order(1, HostOrder::NewTab);
    bench.hear(vec![window(1, 2, vec![tab(10, pane(1)), tab(11, pane(8))])]);
    assert_eq!(bench.desk.focused_as_ordered, []);
    bench.answer_with_pane(9);
    assert_eq!(bench.desk.focused_as_ordered, []);
    let three = || vec![tab(10, pane(1)), tab(11, pane(8)), tab(12, pane(9))];
    bench.hear(vec![window(1, 3, three())]);
    let answered = bench.desk.find(9);
    assert_eq!(bench.desk.focused_as_ordered, [answered]);

    bench.order(1, HostOrder::Split(Direction::Right));
    let mut tabs = three();
    tabs[0] = tab(10, split(pane(1), pane(7)));
    bench.hear(vec![window(1, 4, tabs.clone())]);
    assert_eq!(bench.desk.focused_as_ordered.len(), 1);
    bench.answer_with_pane(7);
    let split_off = bench.desk.find(7);
    assert_eq!(bench.desk.focused_as_ordered, [answered, split_off]);

    tabs.push(tab(13, pane(6)));
    bench.hear(vec![window(1, 5, tabs)]);
    assert_eq!(bench.desk.focused_as_ordered.len(), 2);
}

#[test]
fn a_pane_that_arrives_after_the_device_was_away_takes_no_focus() {
    let mut bench = Bench::showing(vec![window(1, 1, vec![tab(10, pane(1))])]);
    bench.order(1, HostOrder::NewTab);
    bench.answer_with_pane(9);
    let reason = AwayReason::LinkDown;
    bench
        .device
        .hear(MirrorEvent::Away { reason }, &mut bench.desk);
    bench.hear(vec![window(1, 2, vec![tab(10, pane(1)), tab(11, pane(9))])]);
    assert_eq!(bench.desk.focused_as_ordered, []);
}

#[test]
fn only_a_person_who_is_still_at_the_device_is_taken_to_the_new_pane() {
    let (home, studio): (DeviceName, DeviceName) =
        ("home-mini".parse().unwrap(), "studio".parse().unwrap());
    assert!(ordered_pane_takes_the_keyboard(Some(&home), false, &home));
    assert!(!ordered_pane_takes_the_keyboard(Some(&home), true, &home));
    assert!(!ordered_pane_takes_the_keyboard(
        Some(&studio),
        false,
        &home
    ));
    assert!(!ordered_pane_takes_the_keyboard(None, false, &home));
}

#[test]
fn a_window_that_a_command_makes_opens_even_if_one_window_was_chosen() {
    let first = |revision, tabs| window(1, revision, tabs);
    let both = || vec![tab(10, pane(1)), tab(11, pane(2))];
    for answer_comes_first in [true, false] {
        let mut bench = Bench::with(WindowChoice::One(1), vec![first(1, both())]);
        bench.order(1, HostOrder::NewWindow);
        bench.sent();
        let made = || vec![window(4, 1, vec![tab(40, pane(9))])];
        if answer_comes_first {
            bench.answer_with_pane(9);
            bench.hear(made());
        } else {
            bench.hear(made());
            assert_eq!(bench.desk.shown(), [[vec![1], vec![2]]]);
            bench.answer_with_pane(9);
        }
        assert_eq!(bench.desk.shown(), [vec![vec![1], vec![2]], vec![vec![9]]]);
        assert_eq!(bench.desk.focused_as_ordered, [bench.desk.find(9)]);
        bench.hear(vec![window(5, 1, vec![tab(50, pane(20))])]);
        assert_eq!(bench.desk.shown().len(), 2);
    }

    let mut bench = Bench::with(WindowChoice::One(1), vec![first(1, both())]);
    let terminal = bench.desk.surface(2).terminal.clone();
    bench.order(2, HostOrder::MoveTabToNewWindow);
    bench.hear(vec![
        first(2, vec![tab(10, pane(1))]),
        window(6, 1, vec![tab(11, pane(2))]),
    ]);
    assert_eq!(bench.desk.shown(), [[[1]], [[2]]]);
    assert!(Arc::ptr_eq(&bench.desk.surface(2).terminal, &terminal));
}

#[test]
fn every_window_ordered_in_a_row_opens_and_the_last_one_gets_the_focus() {
    let first = || window(1, 1, vec![tab(10, pane(1))]);
    let a = || window(4, 1, vec![tab(40, pane(8))]);
    let b = || window(5, 1, vec![tab(50, pane(9))]);
    for choice in [WindowChoice::All, WindowChoice::One(1)] {
        for layouts in [
            vec![vec![a()], vec![b()]],
            vec![vec![b()], vec![a()]],
            vec![vec![a(), b()]],
        ] {
            let mut bench = Bench::with(choice.clone(), vec![first()]);
            bench.order(1, HostOrder::NewWindow);
            bench.order(1, HostOrder::NewWindow);
            bench.answer_with_pane(8);
            bench.answer_with_pane(9);
            for layout in layouts {
                bench.hear(layout);
            }
            let mut shown = bench.desk.shown();
            shown.sort();
            assert_eq!(shown, [[[1]], [[8]], [[9]]], "{choice:?}");
            assert_eq!(bench.desk.focused_as_ordered, [bench.desk.find(9)]);
        }
    }
}

#[test]
fn every_tab_ordered_in_a_row_opens_and_the_last_one_gets_the_focus() {
    let mut bench = Bench::with(
        WindowChoice::One(1),
        vec![window(1, 1, vec![tab(10, pane(1))])],
    );
    bench.order(1, HostOrder::NewTab);
    bench.order(1, HostOrder::NewTab);
    bench.answer_with_pane(8);
    bench.answer_with_pane(9);
    let mut tabs = vec![tab(10, pane(1)), tab(11, pane(8))];
    bench.hear(vec![window(1, 2, tabs.clone())]);
    assert_eq!(bench.desk.focused_as_ordered, []);
    tabs.push(tab(12, pane(9)));
    bench.hear(vec![window(1, 3, tabs)]);
    assert_eq!(bench.desk.shown(), [[[1], [8], [9]]]);
    assert_eq!(bench.desk.focused_as_ordered, [bench.desk.find(9)]);

    bench.hear(vec![
        window(1, 4, vec![tab(10, pane(1)), tab(12, pane(9))]),
        window(6, 1, vec![tab(60, pane(8))]),
    ]);
    assert_eq!(
        bench.desk.shown(),
        [[[1], [9]]],
        "a pane that was shown once is waited for no more"
    );
}

#[test]
fn every_tab_sent_to_a_window_of_its_own_in_a_row_stays_shown() {
    let tabs = vec![tab(10, pane(1)), tab(11, pane(2)), tab(12, pane(3))];
    let refused = || {
        Err(ApplyError::Refused {
            message: "no".to_owned(),
        })
    };
    let mut bench = Bench::with(WindowChoice::One(1), vec![window(1, 1, tabs)]);
    for pane in [2, 3, 2] {
        bench.order(pane, HostOrder::MoveTabToNewWindow);
    }
    let asked: Vec<Asked> = bench.sent().into_iter().map(|(_, asked)| asked).collect();
    bench.answer(asked[0], applied(1));
    bench.answer(asked[1], applied(1));
    assert!(bench.answer(asked[2], refused()).is_some());
    bench.hear(vec![
        window(1, 2, vec![tab(10, pane(1)), tab(12, pane(3))]),
        window(6, 1, vec![tab(11, pane(2))]),
    ]);
    bench.hear(vec![
        window(1, 3, vec![tab(10, pane(1))]),
        window(7, 1, vec![tab(12, pane(3))]),
    ]);
    assert_eq!(bench.desk.shown(), [[[1]], [[2]], [[3]]]);

    let mut bench = Bench::with(
        WindowChoice::One(1),
        vec![window(1, 1, vec![tab(10, pane(1)), tab(11, pane(2))])],
    );
    bench.order(2, HostOrder::MoveTabToNewWindow);
    let (_, asked) = bench.sent().remove(0);
    assert!(bench.answer(asked, refused()).is_some());
    bench.hear(vec![
        window(1, 2, vec![tab(10, pane(1))]),
        window(6, 1, vec![tab(11, pane(2))]),
    ]);
    assert_eq!(bench.desk.shown(), [[[1]]]);
}

#[test]
fn a_drag_sends_one_ratio_at_a_time_at_most_every_50_ms_and_always_the_last() {
    let mut bench = Bench::showing(two_panes(1, 0.5));
    let start = Instant::now();
    let after = |millis| start + Duration::from_millis(millis);
    bench.drag_to(0.25);
    assert_eq!(bench.device.send_due_ratio(start), None);
    assert_eq!(bench.sent_ratios(), [(Some(1), 0.25)]);

    bench.drag_to(0.375);
    bench.drag_to(0.5);
    bench.device.send_due_ratio(after(200));
    assert_eq!(bench.sent_ratios(), [], "the first is not answered yet");
    assert_eq!(bench.answer(RATIO, applied(2)), None);
    bench.device.send_due_ratio(after(201));
    assert_eq!(bench.sent_ratios(), [], "its layout is not here yet");
    bench.hear(two_panes(2, 0.25));
    assert_eq!(bench.device.send_due_ratio(after(202)), None);
    assert_eq!(bench.sent_ratios(), [(Some(2), 0.5)]);

    bench.hear(two_panes(3, 0.5));
    assert_eq!(bench.answer(RATIO, applied(3)), None);
    bench.drag_to(0.625);
    bench.drag_to(0.75);
    assert_eq!(bench.device.send_due_ratio(after(210)), Some(after(252)));
    assert_eq!(bench.sent_ratios(), []);
    assert_eq!(bench.device.send_due_ratio(after(252)), None);
    assert_eq!(bench.sent_ratios(), [(Some(3), 0.75)]);
    bench.hear(two_panes(4, 0.75));
    bench.answer(RATIO, applied(4));
    assert_eq!(bench.device.send_due_ratio(after(900)), None);
    assert_eq!(bench.sent_ratios(), []);
    assert_eq!(bench.desk.stopped_drags, []);
}

#[test]
fn a_refused_or_stale_ratio_ends_the_drag_and_is_not_sent_again() {
    for (error, next_revision) in [
        (ApplyError::Stale { current: 4 }, 4),
        (
            ApplyError::Refused {
                message: "no".to_owned(),
            },
            1,
        ),
        (ApplyError::Away, 1),
    ] {
        let mut bench = Bench::showing(two_panes(1, 0.5));
        let start = Instant::now();
        let later = start + Duration::from_secs(1);
        bench.drag_to(0.25);
        bench.device.send_due_ratio(start);
        bench.drag_to(0.375);
        bench.sent();
        assert!(bench.answer(RATIO, Err(error)).is_some());
        assert_eq!(bench.desk.stopped_drags, [bench.desk.find(1).0]);
        bench.hear(two_panes(4, 0.5));
        assert_eq!(bench.device.send_due_ratio(later), None);
        assert_eq!(bench.sent_ratios(), []);

        bench.drag_to(0.625);
        bench.device.send_due_ratio(later);
        let (revision, ratio) = bench.sent_ratios()[0];
        assert!(revision >= Some(next_revision));
        assert_eq!(ratio, 0.625);
    }
}

#[test]
fn a_waiting_ratio_is_dropped_when_the_host_has_split_the_tab_otherwise() {
    let mut bench = Bench::showing(two_panes(1, 0.5));
    let start = Instant::now();
    bench.drag_to(0.25);
    bench.device.send_due_ratio(start);
    bench.drag_to(0.375);
    bench.sent();
    let root = split(pane(3), split(pane(1), pane(2)));
    bench.hear(vec![window(1, 3, vec![tab(10, root)])]);
    bench.answer(RATIO, applied(2));
    bench.device.send_due_ratio(start + Duration::from_secs(1));
    assert_eq!(bench.sent_ratios(), []);
}

#[test]
fn a_later_change_of_the_splits_drops_the_ratio_that_still_waits() {
    let layout = |revision, ratio| {
        vec![window(
            1,
            revision,
            vec![
                tab(10, split_at(ratio, pane(1), pane(2))),
                tab(20, split_at(0.5, pane(3), pane(4))),
            ],
        )]
    };
    let beside = |target| HostOrder::MovePane {
        target,
        edge: Direction::Up,
    };
    for (from, order, ratios_left) in [
        (1, HostOrder::EqualizeSplits, vec![(20, 0.75)]),
        (1, HostOrder::Split(Direction::Right), vec![(20, 0.75)]),
        (1, beside(2), vec![(20, 0.75)]),
        (1, beside(4), vec![]),
        (3, beside(2), vec![]),
        (1, HostOrder::SwapPanes { target: 2 }, vec![(20, 0.75)]),
        (1, HostOrder::SetTitle(None), vec![(10, 0.375), (20, 0.75)]),
    ] {
        let mut bench = Bench::showing(layout(1, 0.5));
        let start = Instant::now();
        bench.drag_to(0.25);
        bench.device.send_due_ratio(start);
        bench.answer(RATIO, applied(2));
        bench.hear(layout(2, 0.25));
        bench.drag_to(0.375);
        bench.drag_in_the_tab_of(3, 0.75);
        bench.device.send_due_ratio(start);
        assert_eq!(bench.sent_ratios(), [(Some(1), 0.25)]);

        bench.order(from, order.clone());
        bench.sent();
        bench.hear(layout(3, 0.5));
        let mut sent = Vec::new();
        for round in 1..4 {
            bench
                .device
                .send_due_ratio(start + Duration::from_secs(round));
            for ratio in bench.sent_ratios_by_tab() {
                sent.push(ratio);
                bench.answer(Asked::Ratio { tab: ratio.0 }, applied(3));
            }
        }
        assert_eq!(sent, ratios_left, "{order:?}");
    }
}

#[test]
fn a_refused_ratio_leaves_the_waiting_ratio_of_another_tab_alone() {
    let layout = |revision| {
        let root = |one, other| split(pane(one), pane(other));
        vec![window(
            1,
            revision,
            vec![tab(10, root(1, 2)), tab(20, root(3, 4))],
        )]
    };
    for error in [
        ApplyError::Stale { current: 2 },
        ApplyError::Refused {
            message: "no".to_owned(),
        },
    ] {
        let mut bench = Bench::showing(layout(1));
        let start = Instant::now();
        bench.drag_to(0.25);
        bench.device.send_due_ratio(start);
        bench.sent();
        bench.drag_in_the_tab_of(3, 0.75);
        bench.drag_to(0.375);
        assert!(bench.answer(RATIO, Err(error)).is_some());
        assert_eq!(bench.desk.stopped_drags, [bench.desk.find(1).0]);
        bench.hear(layout(2));
        bench.device.send_due_ratio(start + Duration::from_secs(1));
        assert_eq!(bench.sent_ratios_by_tab(), [(20, 0.75)]);
        bench.answer(Asked::Ratio { tab: 20 }, applied(2));
        bench.device.send_due_ratio(start + Duration::from_secs(2));
        assert_eq!(bench.sent_ratios_by_tab(), []);
    }
}

#[test]
fn any_refused_change_drops_the_waiting_ratios_of_its_own_tab_only() {
    let layout = |revision, ratio| {
        vec![window(
            1,
            revision,
            vec![
                tab(10, split_at(ratio, pane(1), pane(2))),
                tab(20, split(pane(3), pane(4))),
            ],
        )]
    };
    let beside_2 = HostOrder::MovePane {
        target: 2,
        edge: Direction::Up,
    };
    for order in [
        HostOrder::MoveTabToNewWindow,
        HostOrder::MoveTab(1),
        HostOrder::NewTab,
        HostOrder::NewWindow,
        HostOrder::SetTitle(None),
        HostOrder::ToggleAutoApprove,
        HostOrder::Float(FloatAction::New),
        HostOrder::Split(Direction::Right),
        HostOrder::EqualizeSplits,
        beside_2,
        HostOrder::SwapPanes { target: 2 },
    ] {
        let mut bench = Bench::showing(layout(1, 0.5));
        let start = Instant::now();
        bench.drag_to(0.25);
        bench.device.send_due_ratio(start);
        bench.answer(RATIO, applied(2));
        bench.hear(layout(2, 0.25));
        bench.sent();

        bench.order(1, order.clone());
        let (_, asked) = bench.sent().remove(0);
        bench.drag_to(0.375);
        bench.drag_in_the_tab_of(3, 0.75);
        bench.device.send_due_ratio(start);
        assert_eq!(bench.sent_ratios_by_tab(), [], "{order:?}");
        let message = "its search has the keyboard".to_owned();
        let refused = Err(ApplyError::Refused { message });
        assert!(bench.answer(asked, refused).is_some());

        bench.device.send_due_ratio(start + Duration::from_secs(1));
        assert_eq!(bench.sent_ratios_by_tab(), [(20, 0.75)], "{order:?}");
        bench.answer(Asked::Ratio { tab: 20 }, applied(2));
        bench.device.send_due_ratio(start + Duration::from_secs(2));
        assert_eq!(bench.sent_ratios_by_tab(), [], "{order:?}");
    }
}

#[test]
fn a_ratio_that_waits_when_the_device_goes_away_is_not_sent_when_it_is_back() {
    let mut bench = Bench::showing(two_panes(1, 0.5));
    let start = Instant::now();
    bench.drag_to(0.25);
    bench.device.send_due_ratio(start);
    bench.sent();
    bench.drag_to(0.375);
    let reason = AwayReason::LinkDown;
    bench
        .device
        .hear(MirrorEvent::Away { reason }, &mut bench.desk);
    bench
        .device
        .hear(replaced(FIRST, two_panes(1, 0.5)), &mut bench.desk);
    bench.device.send_due_ratio(start + Duration::from_secs(1));
    assert_eq!(bench.sent_ratios(), []);
}

#[test]
fn a_resize_key_after_a_stale_answer_starts_from_the_newest_tree() {
    let as_before = |revision| two_panes(revision, 0.75);
    let split_since = |revision| {
        let root = split_at(0.75, pane(1), split(pane(2), pane(3)));
        vec![window(1, revision, vec![tab(10, root)])]
    };
    for newest in [as_before(4), split_since(4)] {
        for key_comes_first in [true, false] {
            let mut bench = Bench::showing(two_panes(1, 0.5));
            let start = Instant::now();
            bench.drag_to(0.25);
            bench.device.send_due_ratio(start);
            bench.sent();
            let stale = Err(ApplyError::Stale { current: 4 });
            assert!(bench.answer(RATIO, stale).is_some());
            let later = start + Duration::from_secs(1);
            if key_comes_first {
                bench.press_resize(1, Direction::Right);
                bench.device.send_due_ratio(later);
                assert_eq!(bench.sent_ratios(), [], "the newest tree is not here yet");
                bench.hear(newest.clone());
            } else {
                bench.hear(newest.clone());
                bench.press_resize(1, Direction::Right);
            }
            let SplitTree::Split { ratio, .. } = bench.one_step_from_here(1, Direction::Right)
            else {
                panic!("the tab is split");
            };
            assert!(ratio > 0.75);
            bench.device.send_due_ratio(later);
            assert_eq!(bench.sent_ratios(), [(Some(4), f64::from(ratio))]);
        }
    }
}

#[test]
fn a_held_resize_key_steps_as_far_as_in_a_local_tab_whatever_is_under_way() {
    let mut bench = Bench::showing(vec![window(
        1,
        1,
        vec![tab(10, split(pane(1), split(pane(2), pane(3))))],
    )]);
    let start = Instant::now();
    let (here, second) = bench.desk.find(2);
    let (_, third) = bench.desk.find(3);
    let mut local = bench.desk.tabs[&here].tree.clone();
    let mut press = |bench: &mut Bench, pane, direction| {
        bench.device.step_ratio(here, pane, direction);
        resize_split(&mut local, pane, direction, SPLIT_RESIZE_STEP_PX);
        match &local {
            SplitTree::Split { second, .. } => match &**second {
                SplitTree::Split { ratio, .. } => f64::from(*ratio),
                SplitTree::Leaf { .. } => panic!("the second half is split"),
            },
            SplitTree::Leaf { .. } => panic!("the tab is split"),
        }
    };
    for round in 0..3_u32 {
        press(&mut bench, second, Direction::Right);
        let expected = press(&mut bench, second, Direction::Right);
        let now = start + Duration::from_secs(u64::from(round));
        bench.device.send_due_ratio(now);
        let sent = bench.only_sent();
        let LayoutChange::SetRatio { path, ratio, .. } = sent.change else {
            panic!("a step sets a ratio");
        };
        assert_eq!((path, ratio), (vec![SplitChild::Second], expected));
        press(&mut bench, second, Direction::Right);
        press(&mut bench, third, Direction::Left);
        let revision = u64::from(round) + 2;
        bench.answer(RATIO, applied(revision));
        let root = split(pane(1), split_at(ratio, pane(2), pane(3)));
        bench.hear(vec![window(1, revision, vec![tab(10, root)])]);
    }
    bench.device.send_due_ratio(start + Duration::from_secs(9));
    bench.sent();
    let (_, first) = bench.desk.find(1);
    bench.device.step_ratio(here, first, Direction::Down);
    bench.device.send_due_ratio(start + Duration::from_secs(10));
    assert_eq!(bench.sent(), []);
}

#[test]
fn the_last_ratio_of_each_divider_is_sent_when_two_are_dragged_in_turn() {
    use ChildSide::Second;
    let layout = |revision, outer, inner| {
        let root = split_at(outer, pane(1), split_at(inner, pane(2), pane(3)));
        vec![window(1, revision, vec![tab(10, root)])]
    };
    let mut bench = Bench::showing(layout(1, 0.5, 0.5));
    let (here, _) = bench.desk.find(1);
    let start = Instant::now();
    let after = |seconds| start + Duration::from_secs(seconds);
    let drag = |bench: &mut Bench, path: &[ChildSide], ratio| {
        let path = path.to_vec();
        bench.device.want_ratio(here, SplitRatio { path, ratio });
    };
    drag(&mut bench, &[], 0.25);
    bench.device.send_due_ratio(start);
    drag(&mut bench, &[], 0.375);
    drag(&mut bench, &[Second], 0.625);
    drag(&mut bench, &[Second], 0.75);
    assert_eq!(bench.sent_ratios(), [(Some(1), 0.25)]);
    bench.answer(RATIO, applied(2));
    bench.hear(layout(2, 0.25, 0.5));
    bench.device.send_due_ratio(after(1));
    assert_eq!(bench.sent_ratios(), [(Some(2), 0.375)]);
    bench.answer(RATIO, applied(3));
    bench.hear(layout(3, 0.375, 0.5));
    bench.device.send_due_ratio(after(2));
    assert_eq!(bench.sent_ratios(), [(Some(3), 0.75)]);
}

#[test]
fn a_person_reads_why_nothing_changed() {
    let mut bench = Bench::showing(two_panes(1, 0.5));
    let said = |bench: &mut Bench, error| bench.answer(Asked::Other { tab: 10 }, Err(error));
    for (error, text) in [
        (
            ApplyError::Stale { current: 9 },
            Some("The windows of home-mini changed meanwhile, so nothing was done. Try again."),
        ),
        (
            ApplyError::Refused {
                message: "the tab is\nfull".to_owned(),
            },
            Some("home-mini refused the change: the tab is full"),
        ),
        (
            ApplyError::Away,
            Some("home-mini is away. Nothing was changed."),
        ),
        (
            ApplyError::Unknown,
            Some("home-mini did not answer. The change may or may not have been made."),
        ),
        (ApplyError::Superseded, None),
    ] {
        assert_eq!(said(&mut bench, error).as_deref(), text);
    }
    let message = "x".repeat(5000);
    let long = said(&mut bench, ApplyError::Refused { message }).unwrap();
    assert!(long.len() < 250);
    assert_eq!(bench.sent(), []);
    assert_eq!(bench.desk.shown(), [[[1, 2]]]);
}

#[test]
fn a_refusal_is_drawn_over_the_session_overview() {
    let source = include_str!("../../overview/render.rs");
    let in_function = |name: &str| {
        let body = &source[source.find(name).expect(name)..];
        &body[..body.find("\n    }\n").expect(name)]
    };
    let frame = in_function("fn present_overview_frame(");
    let notice = frame.find("sidebar::draw_toast_card(").unwrap();
    assert!(frame.rfind("overlay_texture_cards").unwrap() < notice);
    assert!(notice < frame.find("gpu.queue.present(frame)").unwrap());
    let native = in_function("fn redraw_overview(");
    assert!(native.contains("self.sync_toast_over_overview();"));
}

#[test]
fn the_route_is_applied_before_any_command_runs_and_only_in_a_mirror() {
    let source = include_str!("../../commands.rs");
    let body = &source[source.find("fn handle_app_command(").unwrap()..];
    let body = &body[..body.find("\n    }\n").unwrap()];
    let routed = body.find("self.route_in_mirror(command)").unwrap();
    assert!(routed < body.find("        match command {").unwrap());
    assert_eq!(source.matches("route_in_mirror(").count(), 1);

    let source = include_str!("../changes.rs");
    let in_function = |name: &str| {
        let body = &source[source.find(name).expect(name)..];
        &body[..body.find("\n    }\n").expect(name)]
    };
    let route = in_function("fn route_in_mirror(");
    let is_local = route.find("self.mirror_device(window_id) else").unwrap();
    assert!(is_local < route.find("command.mirror_route()").unwrap());
    let order = in_function("fn order_from_host(");
    let is_local = order.find("self.mirror_device(window_id).is_none()");
    assert!(is_local.unwrap() < order.find("device.order(").unwrap());
    let disabled = include_str!("../../commands.rs");
    assert!(
        disabled
            .contains("!command.works_in_a_mirror() && self.mirror_device(window_id).is_some()")
    );
}

#[test]
fn a_split_ordered_over_the_connection_opens_and_gets_the_focus() {
    let broadcaster = Broadcaster::new();
    let machine = Arc::new_cyclic(|machine: &std::sync::Weak<Machine>| {
        let (machine, broadcaster) = (machine.clone(), broadcaster.clone());
        Machine {
            windows: Mutex::new(vec![window(1, 1, vec![tab(10, pane(1))])]),
            on_apply: Some(Box::new(move |change| match change {
                LayoutChange::Split {
                    from_pane_id: WireId(1),
                    side: PaneSide::Right,
                } => {
                    let now = vec![window(1, 2, vec![tab(10, split(pane(1), pane(2)))])];
                    machine.upgrade().unwrap().windows.lock().clone_from(&now);
                    broadcaster.broadcast_layout(now, Vec::new());
                    Ok(LayoutApplied {
                        pane_id: Some(WireId(2)),
                        revision: 2,
                    })
                }
                other => Err(IpcError::InvalidParams(format!("{other:?}"))),
            })),
            ..Machine::default()
        }
    });
    let server = ForwardedServer::start_as(
        noa_ipc::server::server_instance_id(),
        machine,
        broadcaster,
        "mw-order",
        "token-a",
    );
    let link = FakeLink::up(server.socket.to_str().unwrap(), "token-a");
    let mut session = Session::start(link.clone());
    session.follow_until("the window", |desk| !desk.tabs.is_empty());
    let (here, _) = session.desk.find(1);

    session
        .device
        .order(here, 1, HostOrder::Split(Direction::Right));
    session.follow_until("the new pane", |desk| !desk.focused_as_ordered.is_empty());
    assert_eq!(session.desk.shown(), [[[1, 2]]]);
    assert_eq!(session.desk.focused_as_ordered, [session.desk.find(2)]);
    assert!(session.notices.is_empty(), "{:?}", session.notices);

    session.device.order(here, 1, HostOrder::EqualizeSplits);
    wait_until("the refusal", || {
        session.follow_until("any news", |_| true);
        !session.notices.is_empty()
    });
    assert!(session.notices[0].starts_with("home-mini refused the change: "));

    link.go_down();
    session.notices.clear();
    wait_until("the loss", || {
        session.device.order(here, 1, HostOrder::NewTab);
        session.follow_until("any news", |_| true);
        let away = "home-mini is away. Nothing was changed.";
        session.notices.iter().any(|notice| notice == away)
    });
    assert_eq!(session.desk.shown(), [[[1, 2]]]);
}
