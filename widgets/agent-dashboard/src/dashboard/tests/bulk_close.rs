//! ⇧X and the 終了 list's bulk close: the 終了 list's open rows under the
//! filter, closed after a second press (W-R1: never a failed pane shown in
//! 現在 or 要対応).

use std::sync::mpsc::{Receiver, Sender};

use noa_gpui_core::widgets::Button;

use super::*;

/// ⇧X as the platform sends it: Shift goes down, the key `x` with Shift
/// held and its text "X", then Shift comes up.
pub(super) fn shift_x(dashboard: &mut Dashboard, text: &mut TextStore) {
    let shift = Modifiers {
        shift: true,
        ..Modifiers::default()
    };
    dashboard.dispatch(Event::ModifiersChanged(shift), text);
    repeat_x(dashboard, text);
    dashboard.dispatch(Event::ModifiersChanged(Modifiers::default()), text);
    dashboard.prepare(window(), text);
}

/// What ⇧X held down sends again and again: the key and its text, with no
/// change of the modifiers in between.
fn repeat_x(dashboard: &mut Dashboard, text: &mut TextStore) {
    let modifiers = Modifiers {
        shift: true,
        ..Modifiers::default()
    };
    dashboard.dispatch(
        Event::KeyDown {
            key: Key::Char('x'),
            modifiers,
        },
        text,
    );
    dashboard.dispatch(Event::Text("X".into()), text);
    dashboard.prepare(window(), text);
}

fn filtered(dashboard: &mut Dashboard, text: &mut TextStore, query: &str) {
    typed(dashboard, text, "/");
    typed(dashboard, text, query);
    key(dashboard, text, Key::Enter);
}

fn live_canned() -> (Dashboard, TextStore, Sender<Snapshot>, Receiver<Command>) {
    let (channel, snapshots, _notices, commands) = Channel::detached();
    let mut dashboard = Dashboard::live(Grouping::Orchestrator, channel);
    let mut text = TextStore::new(Default::default());
    dashboard.prepare(window(), &mut text);
    snapshots.send(live(fleet::canned(), 0)).unwrap();
    dashboard.before_frame(&mut text);
    dashboard.prepare(window(), &mut text);
    (dashboard, text, snapshots, commands)
}

/// The panes of each `CloseMany` sent, and whether any single close was.
fn closed_many(commands: &Receiver<Command>) -> Vec<Vec<u64>> {
    commands
        .try_iter()
        .filter_map(|c| match c {
            Command::CloseMany { instance, targets } => {
                assert_eq!(instance, INSTANCE);
                // Each as the dashboard showed it (review #1).
                let canned = fleet::canned();
                for target in &targets {
                    if let Some(shown) = canned.worker(target.pane) {
                        assert_eq!((target.state, target.seq), (shown.state, shown.reports));
                    }
                }
                Some(targets.iter().map(|t| t.pane).collect())
            }
            Command::Close { .. } => panic!("a bulk close sends no single close"),
            _ => None,
        })
        .collect()
}

fn panes(dashboard: &Dashboard) -> Vec<u64> {
    dashboard
        .feed
        .fleet
        .workers
        .iter()
        .map(|w| w.pane)
        .collect()
}

#[test]
fn two_shift_x_close_the_ended_lists_open_rows_and_never_a_failed_pane() {
    let (mut demo, mut text) = laid_out(Grouping::Orchestrator);
    filtered(&mut demo, &mut text, "state:done");
    shift_x(&mut demo, &mut text);
    assert_eq!(panes(&demo).len(), 9, "the first press closes nothing");
    assert_eq!(demo.view.scope, Scope::Ended, "⇧X shows what it names");
    let asked = notice_of(&demo);
    assert!(asked.contains("2 件"), "{asked}");
    assert!(asked.contains("lint-pass、changelog"), "{asked}");
    shift_x(&mut demo, &mut text);
    assert_eq!(panes(&demo), [11, 12, 13, 14, 15, 16, 19]);
    assert_eq!(notice_of(&demo), "2 件のペインを終了しました");

    // With no filter there is nothing left in 終了 to close: the failed
    // e2e-smoke, shown in 現在 and 要対応, stays, as do the running, the
    // quiet and those waiting on a person.
    key(&mut demo, &mut text, Key::Escape);
    shift_x(&mut demo, &mut text);
    shift_x(&mut demo, &mut text);
    assert_eq!(panes(&demo), [11, 12, 13, 14, 15, 16, 19]);
    assert_eq!(notice_of(&demo), BULK_NONE);
}

#[test]
fn the_live_close_is_one_command_for_the_instance_shown() {
    let (mut dashboard, mut text, _snapshots, commands) = live_canned();
    shift_x(&mut dashboard, &mut text);
    assert!(closed_many(&commands).is_empty());
    shift_x(&mut dashboard, &mut text);
    assert_eq!(closed_many(&commands), [vec![17, 18]]);
    assert_eq!(notice_of(&dashboard), "2 件のペインを終了します");
}

/// W-R1: the button's count, the names its confirmation gives and the
/// panes sent are the 終了 list's open rows under the filter, all from one
/// list; the failed e2e-smoke, counted in 要対応, is left open.
#[test]
fn the_count_the_names_and_the_panes_sent_are_the_rows_the_list_shows() {
    let (mut dashboard, mut text, _snapshots, commands) = live_canned();
    let attention = |d: &Dashboard| crate::dashboard::list::counts(&d.feed.fleet, &d.filter)[1];
    let waiting = attention(&dashboard);
    key(&mut dashboard, &mut text, Key::Char('3'));
    dashboard.prepare(window(), &mut text);
    let shown: Vec<u64> = dashboard
        .registry
        .rows
        .iter()
        .map(|(_, pane)| *pane)
        .filter(|pane| !dashboard.feed.fleet.worker(*pane).unwrap().is_closed())
        .collect();
    let (button, count) = dashboard.close_ended_button.unwrap();
    assert_eq!(count, shown.len());
    let pos = center(&dashboard.tree, button);
    click(&mut dashboard, &mut text, pos);
    let asked = notice_of(&dashboard);
    for pane in &shown {
        let label = &dashboard.feed.fleet.worker(*pane).unwrap().label;
        assert!(asked.contains(label.as_str()), "{asked}");
    }
    assert!(!asked.contains("e2e-smoke"), "{asked}");
    let pos = center(&dashboard.tree, button);
    click(&mut dashboard, &mut text, pos);
    assert_eq!(closed_many(&commands), [shown]);
    assert!(dashboard.feed.fleet.worker(19).is_some());
    assert_eq!(attention(&dashboard), waiting, "要対応 keeps its count");
}

#[test]
fn the_confirmation_holds_only_for_the_next_action_and_its_notice() {
    // Another action in between.
    let (mut dashboard, mut text, _snapshots, commands) = live_canned();
    shift_x(&mut dashboard, &mut text);
    key(&mut dashboard, &mut text, Key::Char('j'));
    shift_x(&mut dashboard, &mut text);
    assert!(closed_many(&commands).is_empty(), "J in between");

    // Esc says it was cancelled.
    let (mut dashboard, mut text, _snapshots, commands) = live_canned();
    shift_x(&mut dashboard, &mut text);
    key(&mut dashboard, &mut text, Key::Escape);
    assert_eq!(notice_of(&dashboard), "まとめて終了を取り消しました");
    shift_x(&mut dashboard, &mut text);
    assert!(closed_many(&commands).is_empty(), "Esc in between");

    // The notice ended.
    let (mut dashboard, mut text, _snapshots, commands) = live_canned();
    shift_x(&mut dashboard, &mut text);
    dashboard.frame(
        Instant::now() + NOTICE_FOR + Duration::from_secs(1),
        &mut text,
    );
    shift_x(&mut dashboard, &mut text);
    assert!(closed_many(&commands).is_empty(), "after the notice");

    // X on one worker in between takes the bulk close back.
    let (mut dashboard, mut text, _snapshots, commands) = live_canned();
    shift_x(&mut dashboard, &mut text);
    dashboard.select(Some(17), &mut text);
    key(&mut dashboard, &mut text, Key::Char('x'));
    shift_x(&mut dashboard, &mut text);
    assert!(closed_many(&commands).is_empty(), "X in between");
    assert_eq!(dashboard.view.confirm_close, None);
}

/// A live update between the presses changed which workers have ended:
/// the second press names the new ones instead of closing.
#[test]
fn other_ended_workers_at_the_second_press_are_named_again() {
    let (mut dashboard, mut text, snapshots, commands) = live_canned();
    shift_x(&mut dashboard, &mut text);
    let mut fleet = fleet::canned();
    fleet.workers.retain(|w| w.pane != 18);
    snapshots.send(live(fleet, 0)).unwrap();
    dashboard.before_frame(&mut text);
    shift_x(&mut dashboard, &mut text);
    assert!(closed_many(&commands).is_empty());
    assert!(
        notice_of(&dashboard).contains("1 件"),
        "{}",
        notice_of(&dashboard)
    );
    shift_x(&mut dashboard, &mut text);
    assert_eq!(closed_many(&commands), [vec![17]]);
}

#[test]
fn nothing_ended_in_the_filter_is_said_and_closes_nothing() {
    let (mut dashboard, mut text, _snapshots, commands) = live_canned();
    filtered(&mut dashboard, &mut text, "state:running");
    shift_x(&mut dashboard, &mut text);
    shift_x(&mut dashboard, &mut text);
    assert!(closed_many(&commands).is_empty());
    assert_eq!(notice_of(&dashboard), BULK_NONE);
}

/// D-03: the bulk close is the 終了 list's, not a worker's drawer's: it
/// acts on the list's open rows. Its first click puts the focus on 取消
/// beside it.
#[test]
fn the_ended_lists_button_closes_them_after_a_second_click() {
    let (mut dashboard, mut text, _snapshots, commands) = live_canned();
    assert!(dashboard.close_ended_button.is_none(), "not in 現在");
    dashboard.select(Some(11), &mut text);
    key(&mut dashboard, &mut text, Key::Space);
    assert!(dashboard.close_ended_button.is_none(), "not in the drawer");
    key(&mut dashboard, &mut text, Key::Escape);
    key(&mut dashboard, &mut text, Key::Char('3'));
    dashboard.prepare(window(), &mut text);
    let (button, count) = dashboard
        .close_ended_button
        .expect("the 終了 list offers it");
    assert_eq!(count, 2);
    let pos = center(&dashboard.tree, button);
    click(&mut dashboard, &mut text, pos);
    assert!(closed_many(&commands).is_empty());
    let (button, _) = dashboard.close_ended_button.unwrap();
    let cancel = dashboard.registry.close_ended_cancel.unwrap();
    assert!(!dashboard.tree.is_hidden(cancel));
    assert_eq!(dashboard.tree.focused(), Some(cancel));
    let armed = dashboard.tree.get::<Button>(button).unwrap();
    assert_eq!(armed.label(), "本当に 2 件のペインを終了");
    assert!(
        !armed.is_selected(),
        "armed reads as a warning, not a selection"
    );
    let critical = dashboard.tree.theme().critical.into();
    let fill = dashboard
        .tree
        .computed_style(button)
        .unwrap()
        .background_color;
    assert_eq!(fill, Some(critical));
    let pos = center(&dashboard.tree, button);
    click(&mut dashboard, &mut text, pos);
    assert_eq!(closed_many(&commands), [vec![17, 18]]);
    assert!(dashboard.close_ended.is_none(), "the send takes it");

    // A filter with none ended: no such button.
    filtered(&mut dashboard, &mut text, "state:running");
    assert!(dashboard.close_ended_button.is_none());
}

#[test]
fn a_down_link_or_no_control_scope_closes_nothing() {
    let (mut dashboard, mut text, snapshots, commands) = live_canned();
    let mut snapshot = live(fleet::canned(), 0);
    snapshot.can_focus = false;
    snapshots.send(snapshot).unwrap();
    dashboard.before_frame(&mut text);
    shift_x(&mut dashboard, &mut text);
    shift_x(&mut dashboard, &mut text);
    assert!(closed_many(&commands).is_empty());
    assert!(
        notice_of(&dashboard).contains("control"),
        "{}",
        notice_of(&dashboard)
    );
}

/// Review #5: a rebuild while a bulk close waits (a worker came, the ended
/// ones are the same) keeps the list's button saying what its next click
/// does.
#[test]
fn a_rebuild_keeps_the_armed_button_armed() {
    let (mut dashboard, mut text, snapshots, commands) = live_canned();
    key(&mut dashboard, &mut text, Key::Char('3'));
    dashboard.prepare(window(), &mut text);
    let (button, _) = dashboard.close_ended_button.unwrap();
    let pos = center(&dashboard.tree, button);
    click(&mut dashboard, &mut text, pos);
    let mut fleet = fleet::canned();
    let mut newcomer = fleet.workers[0].clone();
    newcomer.pane = 30;
    newcomer.label = "newcomer".into();
    fleet.workers.push(newcomer);
    snapshots.send(live(fleet, 0)).unwrap();
    dashboard.before_frame(&mut text);
    dashboard.prepare(window(), &mut text);
    let (button, _) = dashboard.close_ended_button.expect("still offered");
    let armed = dashboard.tree.get::<Button>(button).unwrap();
    assert_eq!(armed.label(), "本当に 2 件のペインを終了");
    assert!(closed_many(&commands).is_empty());

    // Other ended workers since: the button asks again.
    let mut fleet = fleet::canned();
    fleet.workers.retain(|w| w.pane != 18);
    snapshots.send(live(fleet, 0)).unwrap();
    dashboard.before_frame(&mut text);
    dashboard.prepare(window(), &mut text);
    let (button, _) = dashboard.close_ended_button.unwrap();
    let label = dashboard
        .tree
        .get::<Button>(button)
        .unwrap()
        .label()
        .to_owned();
    assert_eq!(label, "完了したペインを終了（1 件）");
}

/// Review #15: a link that went down after the workers were shown: two
/// presses close nothing and say why.
#[test]
fn a_bulk_close_while_the_link_is_down_closes_nothing() {
    let (mut dashboard, mut text, snapshots, commands) = live_canned();
    snapshots
        .send(Snapshot {
            fleet: Fleet::default(),
            link: Link::Down("gone".into()),
            synced_secs: 0,
            can_focus: false,
            can_input: false,
            safe_send: false,
            instance: None,
        })
        .unwrap();
    dashboard.before_frame(&mut text);
    dashboard.prepare(window(), &mut text);
    assert!(
        dashboard.feed.fleet.worker(17).is_some(),
        "the workers stay shown"
    );
    shift_x(&mut dashboard, &mut text);
    shift_x(&mut dashboard, &mut text);
    assert!(closed_many(&commands).is_empty());
    assert_eq!(
        notice_of(&dashboard),
        "ペインを終了できません: Noa に接続していません"
    );
}

/// Review #2: holding ⇧X down (key repeat) never confirms: the platform
/// marks no repeat, so a second press counts only after Shift came up.
#[test]
fn holding_shift_x_down_closes_nothing() {
    let (mut dashboard, mut text, _snapshots, commands) = live_canned();
    let shift = Modifiers {
        shift: true,
        ..Modifiers::default()
    };
    dashboard.dispatch(Event::ModifiersChanged(shift), &mut text);
    for _ in 0..20 {
        repeat_x(&mut dashboard, &mut text);
    }
    assert!(closed_many(&commands).is_empty());
    assert!(dashboard.close_ended.is_some(), "still waiting for a press");
    // Shift up, then a press: that one confirms.
    dashboard.dispatch(Event::ModifiersChanged(Modifiers::default()), &mut text);
    shift_x(&mut dashboard, &mut text);
    assert_eq!(closed_many(&commands), [vec![17, 18]]);
}

/// The 終了 list, laid out, with its bulk close armed by a click.
fn armed_by_click() -> (Dashboard, TextStore, Sender<Snapshot>, Receiver<Command>) {
    let (mut dashboard, mut text, snapshots, commands) = live_canned();
    key(&mut dashboard, &mut text, Key::Char('3'));
    dashboard.prepare(window(), &mut text);
    let (button, _) = dashboard.close_ended_button.unwrap();
    let pos = center(&dashboard.tree, button);
    click(&mut dashboard, &mut text, pos);
    assert!(dashboard.close_ended.is_some());
    (dashboard, text, snapshots, commands)
}

/// Space held on the focused button: the first press arms it and moves
/// the focus to 取消, so the repeats take it back and arm it in turn —
/// none confirms.
#[test]
fn holding_space_on_the_button_closes_nothing() {
    let (mut dashboard, mut text, _snapshots, commands) = live_canned();
    key(&mut dashboard, &mut text, Key::Char('3'));
    dashboard.prepare(window(), &mut text);
    let (button, _) = dashboard.close_ended_button.unwrap();
    dashboard.tree.set_focus(Some(button));
    for _ in 0..21 {
        key(&mut dashboard, &mut text, Key::Space);
    }
    assert!(closed_many(&commands).is_empty());
}

/// Return never confirms: on the armed button it only says what does.
#[test]
fn return_on_the_armed_button_closes_nothing() {
    let (mut dashboard, mut text, _snapshots, commands) = armed_by_click();
    let (button, _) = dashboard.close_ended_button.unwrap();
    dashboard.tree.set_focus(Some(button));
    key(&mut dashboard, &mut text, Key::Enter);
    assert!(closed_many(&commands).is_empty());
    assert!(dashboard.close_ended.is_some(), "still waiting");
    assert_eq!(notice_of(&dashboard), RETURN_NEVER_CLOSES);
    // Space on 取消 takes it back, and the focus returns to the button.
    let cancel = dashboard.registry.close_ended_cancel.unwrap();
    dashboard.tree.set_focus(Some(cancel));
    key(&mut dashboard, &mut text, Key::Space);
    assert!(dashboard.close_ended.is_none());
    assert_eq!(notice_of(&dashboard), BULK_KEPT);
    let (button, _) = dashboard.close_ended_button.unwrap();
    assert_eq!(dashboard.tree.focused(), Some(button));
    assert!(closed_many(&commands).is_empty());
}

/// ⇧X arms with the focus on 取消, so a Space after it takes the close
/// back.
#[test]
fn shift_x_puts_the_focus_on_cancel() {
    let (mut dashboard, mut text, _snapshots, commands) = live_canned();
    shift_x(&mut dashboard, &mut text);
    let cancel = dashboard.registry.close_ended_cancel.unwrap();
    assert_eq!(dashboard.tree.focused(), Some(cancel));
    key(&mut dashboard, &mut text, Key::Space);
    assert!(dashboard.close_ended.is_none());
    assert!(closed_many(&commands).is_empty());
}

/// A changed filter, selection or drawer drops the armed close: the next
/// press names the panes again instead of closing them.
#[test]
fn a_change_of_filter_selection_or_pane_drops_the_armed_close() {
    // The filter, even one that names the same panes.
    let (mut dashboard, mut text, _snapshots, commands) = armed_by_click();
    typed(&mut dashboard, &mut text, "/");
    typed(&mut dashboard, &mut text, "l");
    assert!(dashboard.close_ended.is_none(), "filter");

    // The selection.
    let (mut dashboard, mut text, _snapshots, commands2) = armed_by_click();
    key(&mut dashboard, &mut text, Key::Char('j'));
    assert!(dashboard.close_ended.is_none(), "selection");

    // A row's drawer.
    let (mut dashboard, mut text, _snapshots, commands3) = armed_by_click();
    let row = dashboard.registry.row_actions[0].0;
    let pos = center(&dashboard.tree, row);
    click(&mut dashboard, &mut text, pos);
    assert!(dashboard.close_ended.is_none(), "pane");

    for commands in [commands, commands2, commands3] {
        assert!(closed_many(&commands).is_empty());
    }
}
