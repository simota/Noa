use super::*;
use crate::app::floating::{
    CloseScope, admit_heirs_across, pick_window_float_heir, window_floats_outlive_close,
};
use crate::floating::{FloatAnchor, FloatLayout, FloatMetrics, FloatSet, MAX_PER_ANCHOR};

const BOUNDS: PaneRectApp = PaneRectApp::new(0, 0, 1001, 501);

fn tab(id: u64) -> WindowId {
    WindowId::from(id)
}

fn pane(id: u64) -> PaneId {
    PaneId::new(id)
}

fn sessions(ids: &[u64]) -> HashSet<PaneId> {
    ids.iter().copied().map(pane).collect()
}

#[test]
fn a_question_is_asked_again_only_when_it_would_end_a_session_it_did_not_name() {
    let named = sessions(&[1, 2]);
    for (ended, asked_again) in [
        (sessions(&[1, 2]), false),
        (sessions(&[1]), false),
        (sessions(&[]), false),
        (sessions(&[1, 2, 3]), true),
        (sessions(&[1, 3]), true),
    ] {
        assert_eq!(
            ends_an_unnamed_session(&named, &ended),
            asked_again,
            "{ended:?}"
        );
    }
}

#[test]
fn a_float_whose_last_heir_left_the_window_is_not_ended_by_the_earlier_question() {
    let bounds = FloatLayout {
        tab: BOUNDS,
        window: BOUNDS,
        panes: &[(pane(10), BOUNDS)],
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
    let (split, float) = (pane(10), pane(11));
    let mut floats = FloatSet::default();
    floats.create(float, split, &bounds, metrics).unwrap();
    while floats.get(float).unwrap().anchor != FloatAnchor::Window {
        floats.cycle_anchor(float, &bounds, metrics).unwrap();
    }
    let ended_while_beside = |other_tabs: &[(WindowId, bool)]| -> HashSet<PaneId> {
        let has_heir = pick_window_float_heir(other_tabs).is_some();
        let survive = window_floats_outlive_close(CloseScope::Tab, has_heir);
        let closing = floats.closing_with_tab(survive);
        panes_closing_with_tab([(split, false), (float, true)], &closing)
            .into_iter()
            .collect()
    };

    let named = ended_while_beside(&[(tab(2), false)]);
    assert_eq!(named, sessions(&[10]));
    assert!(!ends_an_unnamed_session(
        &named,
        &ended_while_beside(&[(tab(2), true)])
    ));
    assert!(ends_an_unnamed_session(&named, &ended_while_beside(&[])));
}

#[test]
fn a_worker_whose_place_was_taken_is_not_ended_by_the_earlier_question() {
    let (board, worker) = (pane(10), pane(11));
    let orchestrator = (tab(2), pane(20));
    let ended_while_it_holds = |floats: usize| -> HashSet<PaneId> {
        let heirs = admit_heirs_across(vec![vec![(worker, orchestrator)]], |_| floats);
        [board, worker]
            .into_iter()
            .filter(|pane| heirs.iter().all(|(heir, _)| heir != pane))
            .collect()
    };

    let named = ended_while_it_holds(MAX_PER_ANCHOR - 1);
    assert_eq!(named, sessions(&[10]));
    assert!(ends_an_unnamed_session(
        &named,
        &ended_while_it_holds(MAX_PER_ANCHOR)
    ));
}

#[test]
fn every_question_that_closes_something_is_checked_for_what_it_would_end() {
    let (window_id, pane_id) = (tab(1), pane(10));
    let close_window = Review::CloseWindow {
        group: WindowGroupId(1),
    };
    let mut questions = vec![
        (
            ConfirmAction::ClosePane { window_id, pane_id },
            Closing::Pane { window_id, pane_id },
        ),
        (
            ConfirmAction::CloseTab { window_id },
            Closing::Tab { window_id },
        ),
        (
            ConfirmAction::CloseWindow {
                group: WindowGroupId(1),
            },
            Closing::Review(close_window),
        ),
        (ConfirmAction::Quit, Closing::Review(Review::Quit)),
    ];
    for review in [close_window, Review::Quit] {
        questions.push((
            ConfirmAction::ReviewWindows {
                review,
                tabs: vec![tab(1), tab(2)],
            },
            Closing::Review(review),
        ));
        questions.push((
            ConfirmAction::ReviewTab {
                review,
                tab: tab(1),
                rest: vec![tab(2)],
                accepted: Vec::new(),
            },
            Closing::Review(review),
        ));
    }
    for (action, closing) in questions {
        assert_eq!(Closing::of(&action), Some(closing));
    }

    let paste = ConfirmAction::Paste {
        window_id,
        pane_id,
        text: "ls\n".to_string(),
        then_enter: false,
    };
    assert_eq!(Closing::of(&paste), None);
}
