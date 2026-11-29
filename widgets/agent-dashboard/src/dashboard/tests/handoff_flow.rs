//! The report uses the captured worker selection and bytes throughout
//! preview, copy and save. Its modal must not operate the panes below it.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender};

use noa_gpui_core::access_id;
use noa_gpui_core::accesskit::Action as Access;
use noa_gpui_platform::{FileDialogResult, Screen};

use super::*;

struct Temp(PathBuf);

impl Temp {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "noa-dashboard-handoff-ui-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

fn live_canned() -> (Dashboard, TextStore, Sender<Snapshot>, Receiver<Command>) {
    let (channel, snapshots, _notices, commands) = Channel::detached();
    let mut dashboard = Dashboard::live(Grouping::Orchestrator, channel);
    let mut text = TextStore::new(Default::default());
    let mut fleet = fleet::canned();
    // Fixtures never read the paths of the demonstration's imagined worktrees.
    for worker in &mut fleet.workers {
        worker.result = None;
    }
    snapshots.send(live(fleet, 0)).unwrap();
    dashboard.before_frame(&mut text);
    dashboard.prepare(window(), &mut text);
    commands.try_iter().for_each(drop);
    (dashboard, text, snapshots, commands)
}

fn wait_for_report(dashboard: &mut Dashboard, text: &mut TextStore) {
    let deadline = Instant::now() + Duration::from_secs(1);
    while dashboard.report_pending.is_some() && Instant::now() < deadline {
        dashboard.poll_report(text);
        if dashboard.report_pending.is_some() {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    dashboard.prepare(window(), text);
    assert!(dashboard.report_pending.is_none(), "capture did not finish");
    assert!(dashboard.report.is_some(), "capture produced no report");
    assert!(dashboard.report_parts.is_some(), "preview did not open");
}

fn open_frozen(dashboard: &mut Dashboard, text: &mut TextStore, markdown: &str) {
    dashboard.report = Some(report::Frozen {
        markdown: markdown.to_owned(),
        captured_at: 1_700_000_000,
        workers: 1,
    });
    dashboard.open_report();
    dashboard.prepare(window(), text);
}

fn activate(dashboard: &mut Dashboard, text: &mut TextStore, button: WidgetId) {
    hardening::assistive(dashboard, text, access_id(button).0, Access::Click);
}

#[test]
fn the_drawer_handoff_captures_one_worker_without_sending_to_noa() {
    let (mut dashboard, mut text, _snapshots, commands) = live_canned();
    dashboard.set_detail(Some(11), &mut text);
    dashboard.prepare(window(), &mut text);
    commands.try_iter().for_each(drop);
    let button = dashboard.registry.handoff_button.expect("drawer handoff");
    activate(&mut dashboard, &mut text, button);
    wait_for_report(&mut dashboard, &mut text);
    let report = dashboard.report.as_ref().unwrap();
    assert_eq!(report.workers, 1);
    assert!(report.markdown.contains("ペイン ID: 11\n"));
    assert!(!report.markdown.contains("ペイン ID: 12\n"));
    assert!(
        commands
            .try_iter()
            .all(|command| matches!(command, Command::Watch(_)))
    );
}

#[test]
fn list_handoff_uses_the_scope_and_filter_including_rows_on_other_pages() {
    let (mut dashboard, mut text, snapshots, _commands) = live_canned();
    let mut fleet = fleet::canned();
    let mut base = fleet.workers[0].clone();
    base.result = None;
    base.state = State::Running;
    base.closed_pane = None;
    base.attention = false;
    fleet.workers = (0..35)
        .map(|i| {
            let mut worker = base.clone();
            worker.pane = 100 + i;
            worker.label = format!("batch-{i:02}");
            worker
        })
        .collect();
    let mut ended = base.clone();
    ended.pane = 900;
    ended.label = "batch-ended".into();
    ended.state = State::Finished;
    fleet.workers.push(ended);
    let mut outside = base;
    outside.pane = 901;
    outside.label = "outside-filter".into();
    fleet.workers.push(outside);
    snapshots.send(live(fleet, 0)).unwrap();
    dashboard.before_frame(&mut text);
    dashboard.set_filter("label:batch".into(), "label:batch".len(), &mut text);
    dashboard.prepare(window(), &mut text);
    assert_eq!(dashboard.order().len(), 35);
    assert!(
        visible_rows(&dashboard).len() < 35,
        "fixture must use several pages"
    );
    let button = dashboard.registry.report_button.expect("list report");
    activate(&mut dashboard, &mut text, button);
    wait_for_report(&mut dashboard, &mut text);
    let report = dashboard.report.as_ref().unwrap();
    assert_eq!(report.workers, 35);
    for pane in 100..135 {
        assert!(
            report.markdown.contains(&format!("ペイン ID: {pane}\n")),
            "missing {pane}"
        );
    }
    for pane in [900, 901] {
        assert!(!report.markdown.contains(&format!("ペイン ID: {pane}\n")));
    }
    assert!(report.markdown.contains("label:batch"));
}

#[test]
fn live_updates_do_not_replace_the_frozen_preview_or_copied_text() {
    let (mut dashboard, mut text, snapshots, _commands) = live_canned();
    dashboard.request_report(Some(11), &mut text);
    wait_for_report(&mut dashboard, &mut text);
    let frozen = dashboard.report.as_ref().unwrap().markdown.clone();
    let mut changed = fleet::canned();
    changed.workers[0].label = "later-worker-label".into();
    changed.workers[0].detail = "a newer result was reported".into();
    snapshots.send(live(changed, 1)).unwrap();
    dashboard.before_frame(&mut text);
    dashboard.prepare(window(), &mut text);
    assert_eq!(dashboard.report.as_ref().unwrap().markdown, frozen);
    let copy = dashboard.report_parts.as_ref().unwrap().copy;
    activate(&mut dashboard, &mut text, copy);
    assert_eq!(dashboard.tree.clipboard().read_text(), Some(frozen));
}

#[test]
fn live_rebuilds_and_resizing_keep_the_readers_place_in_the_frozen_preview() {
    let (mut dashboard, mut text, snapshots, _commands) = live_canned();
    open_frozen(&mut dashboard, &mut text, &"captured line\n".repeat(1000));
    let scroll = dashboard.report_parts.as_ref().unwrap().scroll;
    dashboard.tree.update::<ScrollView, _>(scroll, |view, cx| {
        view.set_scroll_position(cx, Point::new(0.0, 180.0));
    });
    let copy = dashboard.report_parts.as_ref().unwrap().copy;
    dashboard.tree.set_focus(Some(copy));
    dashboard.prepare(window(), &mut text);
    let before = dashboard
        .tree
        .get::<ScrollView>(scroll)
        .unwrap()
        .scroll_position();
    assert!(before.y > 0.0, "the fixture must be scrolled");
    let mut changed = fleet::canned();
    changed.workers[0].detail = "a new live report".into();
    snapshots.send(live(changed, 1)).unwrap();
    dashboard.before_frame(&mut text);
    dashboard.prepare(window(), &mut text);
    let after_rebuild = dashboard.report_parts.as_ref().unwrap().scroll;
    let position = dashboard
        .tree
        .get::<ScrollView>(after_rebuild)
        .unwrap()
        .scroll_position();
    assert!(
        (position.y - before.y).abs() <= 0.5,
        "live update moved {before:?} to {position:?}"
    );
    assert_eq!(
        dashboard.tree.focused(),
        Some(dashboard.report_parts.as_ref().unwrap().copy),
        "live update lost the Copy button's keyboard focus"
    );
    dashboard.prepare(Size::new(1100.0, 700.0), &mut text);
    let after_resize = dashboard.report_parts.as_ref().unwrap().scroll;
    let position = dashboard
        .tree
        .get::<ScrollView>(after_resize)
        .unwrap()
        .scroll_position();
    assert!(
        (position.y - before.y).abs() <= 0.5,
        "resize moved {before:?} to {position:?}"
    );
    assert_eq!(
        dashboard.tree.focused(),
        Some(dashboard.report_parts.as_ref().unwrap().copy),
        "resize lost the Copy button's keyboard focus"
    );
}

#[test]
fn preview_limits_never_limit_the_copy_or_the_saved_document() {
    let dir = Temp::new();
    let (mut dashboard, mut text) = laid_out(Grouping::Orchestrator);
    let document = format!(
        "# report\n{}\nFINAL-CAPTURED-LINE\n",
        "long line\n".repeat(5000)
    );
    open_frozen(&mut dashboard, &mut text, &document);
    let copy = dashboard.report_parts.as_ref().unwrap().copy;
    activate(&mut dashboard, &mut text, copy);
    assert_eq!(
        dashboard.tree.clipboard().read_text(),
        Some(document.clone())
    );
    let save = dashboard.report_parts.as_ref().unwrap().save;
    activate(&mut dashboard, &mut text, save);
    let dialogs = dashboard.take_file_dialogs();
    assert_eq!(dialogs.len(), 1);
    assert!(dialogs[0].save);
    assert!(dialogs[0].file_name.ends_with(".md"));
    let path = dir.0.join("report.md");
    dashboard.file_dialog_finished(FileDialogResult::Saved(path.clone()), &mut text);
    assert_eq!(std::fs::read_to_string(path).unwrap(), document);
}

#[test]
fn a_save_panel_keeps_its_original_text_after_the_preview_changes() {
    let dir = Temp::new();
    let (mut dashboard, mut text) = laid_out(Grouping::Orchestrator);
    open_frozen(&mut dashboard, &mut text, "first frozen report\n");
    dashboard.save_report();
    assert_eq!(dashboard.take_file_dialogs().len(), 1);
    dashboard.close_report(&mut text);
    open_frozen(&mut dashboard, &mut text, "different report\n");
    let path = dir.0.join("original.md");
    dashboard.file_dialog_finished(FileDialogResult::Saved(path.clone()), &mut text);
    assert_eq!(
        std::fs::read_to_string(path).unwrap(),
        "first frozen report\n"
    );
    assert_eq!(
        dashboard.report.as_ref().unwrap().markdown,
        "different report\n"
    );
}

#[test]
fn a_cancelled_save_keeps_the_preview_without_writing_a_file() {
    let dir = Temp::new();
    let (mut dashboard, mut text) = laid_out(Grouping::Orchestrator);
    open_frozen(&mut dashboard, &mut text, "retained report");
    dashboard.save_report();
    assert_eq!(dashboard.take_file_dialogs().len(), 1);
    dashboard.file_dialog_finished(FileDialogResult::Cancelled, &mut text);
    assert!(dashboard.report_save.is_none());
    assert!(dashboard.report_parts.is_some());
    assert_eq!(
        dashboard.report.as_ref().unwrap().markdown,
        "retained report"
    );
    assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 0);
}

#[test]
fn an_existing_save_target_is_preserved_and_the_preview_can_be_saved_elsewhere() {
    let dir = Temp::new();
    let existing = dir.0.join("existing.md");
    std::fs::write(&existing, "keep this document").unwrap();
    let (mut dashboard, mut text) = laid_out(Grouping::Orchestrator);
    open_frozen(&mut dashboard, &mut text, "new frozen report");
    dashboard.save_report();
    dashboard.take_file_dialogs();
    dashboard.file_dialog_finished(FileDialogResult::Saved(existing.clone()), &mut text);
    assert_eq!(
        std::fs::read_to_string(existing).unwrap(),
        "keep this document"
    );
    assert!(dashboard.report_save.is_none());
    assert!(dashboard.report_parts.is_some());
    assert!(
        !notice_of(&dashboard).is_empty(),
        "the refusal needs feedback"
    );
    let status = dashboard.report_parts.as_ref().unwrap().status;
    assert!(
        !dashboard
            .tree
            .get::<Label>(status)
            .unwrap()
            .text()
            .is_empty(),
        "the refusal must be readable inside the modal"
    );
    dashboard.save_report();
    assert_eq!(dashboard.take_file_dialogs().len(), 1);
    let new_path = dir.0.join("new.md");
    dashboard.file_dialog_finished(FileDialogResult::Saved(new_path.clone()), &mut text);
    assert_eq!(
        std::fs::read_to_string(new_path).unwrap(),
        "new frozen report"
    );
}

#[test]
fn the_modal_blocks_browse_keys_pointer_and_assistive_actions_below_it() {
    let (mut dashboard, mut text, _snapshots, commands) = live_canned();
    dashboard.select(Some(12), &mut text);
    dashboard.set_detail(Some(12), &mut text);
    dashboard.prepare(window(), &mut text);
    let top = rows_of(&dashboard)[0];
    let row_action = row_button(&dashboard, top);
    let row_pos = center(&dashboard.tree, row_action);
    let drawer_action = dashboard.registry.open_buttons[0].0;
    let scope = dashboard.view.scope;
    let selected = dashboard.view.selected;
    let query = dashboard.filter.query.clone();
    commands.try_iter().for_each(drop);
    open_frozen(&mut dashboard, &mut text, "frozen report");
    for character in ['j', '3', 's', 'x', '/'] {
        stroke(&mut dashboard, &mut text, character);
    }
    click(&mut dashboard, &mut text, row_pos);
    activate(&mut dashboard, &mut text, row_action);
    activate(&mut dashboard, &mut text, drawer_action);
    assert!(dashboard.report_parts.is_some());
    assert_eq!(dashboard.view.scope, scope);
    assert_eq!(dashboard.view.selected, selected);
    assert_eq!(dashboard.filter.query, query);
    assert!(
        commands
            .try_iter()
            .all(|command| matches!(command, Command::Watch(_)))
    );
    key(&mut dashboard, &mut text, Key::Escape);
    assert!(dashboard.report_parts.is_none());
    assert!(dashboard.report_shielded.is_empty());
    assert!(dashboard.tree.is_enabled(row_action));
    assert!(dashboard.tree.is_enabled(drawer_action));
}

#[test]
fn a_save_request_cannot_queue_two_panels_for_one_frozen_report() {
    let (mut dashboard, mut text) = laid_out(Grouping::Orchestrator);
    open_frozen(&mut dashboard, &mut text, "frozen report");
    dashboard.save_report();
    dashboard.save_report();
    assert_eq!(dashboard.take_file_dialogs().len(), 1);
    assert_eq!(dashboard.report_save.as_deref(), Some("frozen report"));
}

#[test]
fn preview_and_footer_fit_the_supported_small_and_common_windows() {
    for size in [Size::new(1100.0, 700.0), Size::new(1440.0, 900.0)] {
        let mut dashboard = Dashboard::new(Grouping::Orchestrator);
        let mut text = TextStore::new(Default::default());
        dashboard.prepare(size, &mut text);
        dashboard.report = Some(report::Frozen {
            markdown: "line\n".repeat(1000),
            captured_at: 1,
            workers: 50,
        });
        dashboard.open_report();
        dashboard.prepare(size, &mut text);
        let parts = dashboard.report_parts.as_ref().unwrap();
        for id in [parts.root, parts.copy, parts.save, parts.close] {
            let r = rect(&dashboard.tree, id);
            assert!(
                r[0] >= -0.5
                    && r[1] >= -0.5
                    && r[0] + r[2] <= size.width + 0.5
                    && r[1] + r[3] <= size.height + 0.5,
                "{size:?}: {id:?} at {r:?} leaves the window"
            );
        }
    }
}
