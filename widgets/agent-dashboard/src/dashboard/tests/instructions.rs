//! From a recorded instruction to an editable draft: preparation never
//! sends, the text the person sees is the text sent, and stale targets or
//! incomplete records cannot silently supply an instruction.

use std::sync::mpsc::{Receiver, Sender};

use noa_gpui_core::clipboard::MemoryClipboard;
use noa_gpui_core::widgets::{TextArea, TextField};

use crate::instruction::{Completeness, Instruction, MAX_BYTES};
use crate::live::Unsent;

use super::*;

struct Rig {
    dashboard: Dashboard,
    text: TextStore,
    snapshots: Sender<Snapshot>,
    unsent: Sender<Unsent>,
    commands: Receiver<Command>,
}

impl Rig {
    fn new(body: &str, completeness: Completeness) -> Self {
        let mut fleet = fleet::canned();
        fleet.workers[0].instruction = Some(Instruction {
            text: body.to_owned(),
            recorded_at: Some(42),
            completeness,
        });
        Self::with_fleet(fleet)
    }

    fn with_fleet(fleet: Fleet) -> Self {
        let (channel, snapshots, _notices, unsent, commands) = Channel::detached_with_unsent();
        let mut dashboard = Dashboard::live(Grouping::Orchestrator, channel);
        dashboard
            .tree
            .set_clipboard(Box::new(MemoryClipboard::default()));
        let mut rig = Self {
            dashboard,
            text: TextStore::new(Default::default()),
            snapshots,
            unsent,
            commands,
        };
        rig.dashboard.prepare(window(), &mut rig.text);
        rig.snapshots.send(live(fleet, 0)).unwrap();
        rig.frame();
        if rig.dashboard.feed.fleet.worker(11).unwrap().is_closed() {
            rig.dashboard.set_scope(Scope::Ended, &mut rig.text);
        }
        rig.dashboard.set_detail(Some(11), &mut rig.text);
        rig.dashboard.prepare(window(), &mut rig.text);
        rig
    }

    fn frame(&mut self) {
        self.dashboard.before_frame(&mut self.text);
        self.dashboard.prepare(window(), &mut self.text);
    }

    fn reuse(&mut self) {
        self.dashboard.reuse_instruction(&mut self.text);
        self.dashboard.prepare(window(), &mut self.text);
    }

    fn field(&self) -> WidgetId {
        self.dashboard.registry.send_field.expect("send editor").0
    }

    fn visible(&self) -> &str {
        let field = self.field();
        if let Some(area) = self.dashboard.tree.get::<TextArea>(field) {
            area.text()
        } else {
            self.dashboard.tree.get::<TextField>(field).unwrap().text()
        }
    }

    fn command_enter(&mut self) {
        self.dashboard.dispatch(
            Event::KeyDown {
                key: Key::Enter,
                modifiers: Modifiers {
                    command: true,
                    ..Modifiers::default()
                },
            },
            &mut self.text,
        );
        self.dashboard.prepare(window(), &mut self.text);
    }

    fn assert_passive(&self) {
        let commands: Vec<_> = self.commands.try_iter().collect();
        assert!(
            commands
                .iter()
                .all(|command| matches!(command, Command::Watch(_))),
            "{commands:?}"
        );
    }

    fn sent(&self) -> Vec<Command> {
        self.commands
            .try_iter()
            .filter(|command| matches!(command, Command::Send { .. }))
            .collect()
    }
}

#[test]
fn reuse_only_prepares_a_focused_multiline_draft() {
    let body = "  元の依頼\n\n- API を維持する\n- 検証する\n  ";
    let mut rig = Rig::new(body, Completeness::Complete);
    rig.reuse();
    assert_eq!(
        rig.dashboard.drafts.get(&11).map(String::as_str),
        Some(body)
    );
    assert_eq!(rig.visible(), body);
    assert!(rig.dashboard.tree.get::<TextArea>(rig.field()).is_some());
    assert_eq!(rig.dashboard.tree.focused(), Some(rig.field()));
    assert_eq!(
        rig.dashboard
            .feed
            .fleet
            .worker(11)
            .unwrap()
            .instruction
            .as_ref()
            .unwrap()
            .text,
        body
    );
    rig.assert_passive();
}

#[test]
fn copying_keeps_the_original_while_the_draft_uses_explicit_editing_normalization() {
    let body = "  元の依頼\r\n\tコード\r次の行\u{2029}最後\n  ";
    let expected = "  元の依頼\n    コード\n次の行\n最後\n  ";
    let mut rig = Rig::new(body, Completeness::Complete);
    rig.reuse();
    assert_eq!(rig.visible(), expected);
    assert_eq!(
        rig.dashboard.drafts.get(&11).map(String::as_str),
        Some(expected)
    );
    assert!(notice_of(&rig.dashboard).contains("空白4つ"));
    rig.dashboard.copy_instruction();
    assert_eq!(
        rig.dashboard.tree.clipboard().read_text().as_deref(),
        Some(body)
    );
    rig.assert_passive();
    rig.command_enter();
    assert_eq!(
        rig.sent(),
        [Command::Send {
            instance: INSTANCE.to_owned(),
            pane: 11,
            text: expected.to_owned(),
        }]
    );
}

#[test]
fn enter_adds_a_line_and_only_command_enter_sends_the_multiline_text() {
    let mut rig = Rig::new("first\nsecond", Completeness::Complete);
    rig.reuse();
    key(&mut rig.dashboard, &mut rig.text, Key::Enter);
    typed(&mut rig.dashboard, &mut rig.text, "third");
    assert_eq!(rig.visible(), "first\nsecond\nthird");
    assert_eq!(
        rig.dashboard.drafts.get(&11).map(String::as_str),
        Some("first\nsecond\nthird")
    );
    rig.assert_passive();
    rig.command_enter();
    assert_eq!(
        rig.sent(),
        [Command::Send {
            instance: INSTANCE.to_owned(),
            pane: 11,
            text: "first\nsecond\nthird".to_owned(),
        }]
    );
    assert!(!rig.dashboard.drafts.contains_key(&11));
    assert_eq!(rig.visible(), "");
}

#[test]
fn reuse_does_not_overwrite_an_existing_draft() {
    let mut rig = Rig::new("recorded\ninstruction", Completeness::Complete);
    rig.dashboard.start_send(11, &mut rig.text);
    typed(&mut rig.dashboard, &mut rig.text, "未送信の補足");
    rig.reuse();
    assert_eq!(rig.visible(), "未送信の補足");
    assert_eq!(
        rig.dashboard.drafts.get(&11).map(String::as_str),
        Some("未送信の補足")
    );
    assert!(!rig.dashboard.multiline.contains(&11));
    assert!(notice_of(&rig.dashboard).contains("既存の下書き"));
    assert_eq!(rig.dashboard.tree.focused(), Some(rig.field()));
    rig.assert_passive();
}

#[test]
fn unsafe_or_incomplete_records_remain_copyable_but_do_not_become_drafts() {
    for (body, completeness) in [
        ("truncated task", Completeness::Truncated),
        ("legacy task", Completeness::Unknown),
        ("task\x1b[201~keys", Completeness::Complete),
    ] {
        let mut rig = Rig::new(body, completeness);
        rig.reuse();
        assert!(!rig.dashboard.drafts.contains_key(&11));
        assert!(!rig.dashboard.multiline.contains(&11));
        assert!(notice_of(&rig.dashboard).contains("再利用しません"));
        rig.dashboard.copy_instruction();
        assert_eq!(
            rig.dashboard.tree.clipboard().read_text().as_deref(),
            Some(body)
        );
        rig.assert_passive();
    }
}

#[test]
fn closed_workers_and_approval_prompts_allow_copying_but_not_reuse() {
    for closed in [false, true] {
        let mut fleet = fleet::canned();
        let worker = &mut fleet.workers[0];
        worker.state = if closed {
            State::Finished
        } else {
            State::Permission
        };
        worker.closed_pane = closed.then_some(44);
        let body = worker.instruction.as_ref().unwrap().text.clone();
        let mut rig = Rig::with_fleet(fleet);
        rig.reuse();
        assert!(!rig.dashboard.drafts.contains_key(&11));
        assert!(rig.dashboard.registry.send_field.is_none());
        rig.dashboard.copy_instruction();
        assert_eq!(
            rig.dashboard.tree.clipboard().read_text().as_deref(),
            Some(body.as_str())
        );
        rig.assert_passive();
    }
}

#[test]
fn full_instruction_lines_are_searchable_with_qualifiers_and_negation() {
    let mut worker = fleet::canned().workers.remove(0);
    worker.task = "summary".to_owned();
    worker.instruction = Some(Instruction {
        text: "summary\n\nOnlyInRecordedBody".to_owned(),
        recorded_at: None,
        completeness: Completeness::Complete,
    });
    assert!(filter::matches(&worker, "OnlyInRecordedBody"));
    assert!(filter::matches(
        &worker,
        "task:onlyinrecordedbody agent:claude"
    ));
    assert!(!filter::matches(&worker, "-task:onlyinrecordedbody"));
    assert!(!filter::matches(&worker, "label:OnlyInRecordedBody"));
    worker.instruction = None;
    assert!(!filter::matches(&worker, "task:OnlyInRecordedBody"));
}

#[test]
fn recorded_paragraph_breaks_are_safe_to_draw_without_altering_the_source() {
    let body = "A\u{2029}\u{5d0}\n\nB\u{2028}\u{5d0}\rC\t\u{5d0}\u{85}D\u{1c}\u{5d0}";
    for size in [Size::new(1100.0, 700.0), Size::new(1440.0, 900.0)] {
        let mut rig = Rig::new(body, Completeness::Complete);
        expand_drawer(&mut rig.dashboard, &mut rig.text);
        rig.dashboard.prepare(size, &mut rig.text);
        let root = rig.dashboard.registry.drawer.unwrap().0;
        let labels = labels_under(&rig.dashboard.tree, root);
        for label in &labels {
            assert!(
                !label
                    .chars()
                    .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')),
                "{size:?}: {label:?}"
            );
        }
        for line in body.lines().filter(|line| !line.is_empty()) {
            assert!(
                labels.contains(&drawer::one_line(line)),
                "{size:?}: {labels:?}"
            );
        }
        assert!(!frame_of(rig.dashboard.display_list(), &rig.text).is_empty());
        assert_eq!(
            rig.dashboard
                .feed
                .fleet
                .worker(11)
                .unwrap()
                .instruction
                .as_ref()
                .unwrap()
                .text,
            body
        );
        rig.dashboard.copy_instruction();
        assert_eq!(
            rig.dashboard.tree.clipboard().read_text().as_deref(),
            Some(body)
        );
        rig.assert_passive();
    }
}

#[test]
fn reconnecting_to_the_same_instance_keeps_a_multiline_draft_but_restart_drops_it() {
    let body = "task\n- keep the lines";
    let mut rig = Rig::new(body, Completeness::Complete);
    rig.reuse();
    let fleet = rig.dashboard.feed.fleet.clone();
    rig.snapshots
        .send(Snapshot {
            fleet: Fleet::default(),
            link: Link::Down("offline".to_owned()),
            synced_secs: 0,
            can_focus: false,
            can_input: false,
            safe_send: false,
            instance: None,
        })
        .unwrap();
    rig.frame();
    assert_eq!(
        rig.dashboard.drafts.get(&11).map(String::as_str),
        Some(body)
    );
    rig.command_enter();
    rig.assert_passive();
    rig.snapshots.send(live(fleet.clone(), 0)).unwrap();
    rig.frame();
    assert_eq!(rig.visible(), body);
    assert!(rig.dashboard.multiline.contains(&11));
    rig.snapshots
        .send(Snapshot {
            instance: Some("another-instance".to_owned()),
            ..live(fleet, 0)
        })
        .unwrap();
    rig.frame();
    assert!(rig.dashboard.drafts.is_empty());
    assert!(rig.dashboard.multiline.is_empty());
    rig.assert_passive();
}

#[test]
fn editing_a_multiline_draft_survives_worker_switches_and_structural_rebuilds() {
    let mut rig = Rig::new("first\nsecond", Completeness::Complete);
    rig.reuse();
    typed(&mut rig.dashboard, &mut rig.text, " edited");
    let expected = "first\nsecond edited";
    key(&mut rig.dashboard, &mut rig.text, Key::Escape);
    rig.dashboard.select(Some(12), &mut rig.text);
    rig.dashboard.select(Some(11), &mut rig.text);
    rig.dashboard.prepare(window(), &mut rig.text);
    assert_eq!(rig.visible(), expected);
    let mut fleet = rig.dashboard.feed.fleet.clone();
    fleet.workers[1].label.push_str(" changed");
    rig.snapshots.send(live(fleet, 0)).unwrap();
    rig.frame();
    assert_eq!(rig.visible(), expected);
    assert!(rig.dashboard.tree.get::<TextArea>(rig.field()).is_some());
    rig.assert_passive();
}

#[test]
fn ime_composition_defers_a_structural_rebuild_and_never_submits_the_draft() {
    let mut rig = Rig::new("task\n", Completeness::Complete);
    rig.reuse();
    rig.dashboard.dispatch(
        Event::Composition {
            text: "けんさ".to_owned(),
            cursor: None,
        },
        &mut rig.text,
    );
    let field = rig.field();
    assert!(
        !rig.dashboard
            .tree
            .get::<TextArea>(field)
            .unwrap()
            .composition()
            .is_empty()
    );
    let mut fleet = rig.dashboard.feed.fleet.clone();
    fleet.workers[1].label = "after composition".to_owned();
    rig.snapshots.send(live(fleet, 0)).unwrap();
    rig.frame();
    assert_eq!(rig.field(), field);
    assert!(rig.dashboard.pending.is_some());
    rig.command_enter();
    rig.assert_passive();
    rig.dashboard.dispatch(
        Event::Composition {
            text: String::new(),
            cursor: None,
        },
        &mut rig.text,
    );
    typed(&mut rig.dashboard, &mut rig.text, "検査");
    rig.frame();
    assert!(rig.dashboard.pending.is_none());
    assert_eq!(
        rig.dashboard.feed.fleet.worker(12).unwrap().label,
        "after composition"
    );
    assert!(rig.visible().contains("検査"));
    assert_eq!(
        rig.dashboard.drafts.get(&11).map(String::as_str),
        Some(rig.visible())
    );
    rig.assert_passive();
}

#[test]
fn a_refused_multiline_send_returns_as_an_editable_draft() {
    let body = "task\n- exact body\n";
    let mut rig = Rig::new(body, Completeness::Complete);
    rig.reuse();
    rig.command_enter();
    assert_eq!(rig.sent().len(), 1);
    rig.unsent
        .send(Unsent {
            instance: INSTANCE.to_owned(),
            pane: 11,
            text: body.to_owned(),
        })
        .unwrap();
    rig.frame();
    assert_eq!(rig.visible(), body);
    assert_eq!(
        rig.dashboard.drafts.get(&11).map(String::as_str),
        Some(body)
    );
    assert!(rig.dashboard.tree.get::<TextArea>(rig.field()).is_some());
    rig.assert_passive();
}

#[test]
fn scope_and_server_safety_guards_keep_the_prepared_multiline_draft() {
    for (can_input, safe_send) in [(false, true), (true, false)] {
        let mut rig = Rig::new("task\n- step", Completeness::Complete);
        rig.reuse();
        rig.snapshots
            .send(Snapshot {
                can_input,
                safe_send,
                ..live(rig.dashboard.feed.fleet.clone(), 0)
            })
            .unwrap();
        rig.frame();
        rig.dashboard.start_send(11, &mut rig.text);
        rig.command_enter();
        assert_eq!(
            rig.dashboard.drafts.get(&11).map(String::as_str),
            Some("task\n- step")
        );
        rig.assert_passive();
    }
}

#[test]
fn clipboard_paste_normalization_keeps_the_visible_editor_and_payload_identical() {
    let mut rig = Rig::new("base\n", Completeness::Complete);
    rig.reuse();
    rig.dashboard
        .tree
        .clipboard()
        .write_text("\tline\r\nnext\u{2028}last");
    rig.dashboard.dispatch(
        Event::KeyDown {
            key: Key::Char('v'),
            modifiers: Modifiers {
                command: true,
                ..Modifiers::default()
            },
        },
        &mut rig.text,
    );
    rig.dashboard.prepare(window(), &mut rig.text);
    let expected = "base\n    line\nnext\nlast";
    assert_eq!(rig.visible(), expected);
    assert_eq!(
        rig.dashboard.drafts.get(&11).map(String::as_str),
        Some(expected)
    );
    rig.command_enter();
    assert_eq!(
        rig.sent(),
        [Command::Send {
            instance: INSTANCE.to_owned(),
            pane: 11,
            text: expected.to_owned(),
        }]
    );
}

#[test]
fn a_paste_shortcut_during_ime_composition_keeps_the_uncommitted_text() {
    let mut rig = Rig::new("task\n", Completeness::Complete);
    rig.reuse();
    rig.dashboard.tree.clipboard().write_text("clipboard text");
    rig.dashboard.dispatch(
        Event::Composition {
            text: "けんさ".to_owned(),
            cursor: None,
        },
        &mut rig.text,
    );
    rig.dashboard.dispatch(
        Event::KeyDown {
            key: Key::Char('v'),
            modifiers: Modifiers {
                command: true,
                ..Modifiers::default()
            },
        },
        &mut rig.text,
    );
    rig.dashboard.prepare(window(), &mut rig.text);
    assert_eq!(
        rig.dashboard
            .tree
            .get::<TextArea>(rig.field())
            .unwrap()
            .composition(),
        "けんさ"
    );
    assert_eq!(rig.visible(), "task\n");
    assert_eq!(
        rig.dashboard.drafts.get(&11).map(String::as_str),
        Some("task\n")
    );
    typed(&mut rig.dashboard, &mut rig.text, "検査");
    assert_eq!(rig.visible(), "task\n検査");
    rig.assert_passive();
}

#[test]
fn an_unavailable_text_clipboard_does_not_delete_the_selected_draft() {
    let body = "task\n- keep the selected text";
    let mut rig = Rig::new(body, Completeness::Complete);
    rig.reuse();
    let field = rig.field();
    rig.dashboard.tree.update::<TextArea, _>(field, |area, cx| {
        area.select(cx, 0..body.len());
    });
    assert_eq!(rig.dashboard.tree.clipboard().read_text(), None);
    rig.dashboard.dispatch(
        Event::KeyDown {
            key: Key::Char('v'),
            modifiers: Modifiers {
                command: true,
                ..Modifiers::default()
            },
        },
        &mut rig.text,
    );
    rig.dashboard.prepare(window(), &mut rig.text);
    assert_eq!(rig.visible(), body);
    assert_eq!(
        rig.dashboard
            .tree
            .get::<TextArea>(field)
            .unwrap()
            .selection(),
        0..body.len()
    );
    assert_eq!(
        rig.dashboard.drafts.get(&11).map(String::as_str),
        Some(body)
    );
    rig.assert_passive();
}

#[test]
fn a_ready_handoff_waits_for_ime_commit_in_the_filter_or_multiline_draft() {
    for in_filter in [false, true] {
        let mut rig = Rig::new("task\n", Completeness::Complete);
        rig.reuse();
        let field = if in_filter {
            rig.dashboard.header.filter_field
        } else {
            rig.field()
        };
        rig.dashboard.tree.set_focus(Some(field));
        rig.dashboard.dispatch(
            Event::Composition {
                text: "けんさ".to_owned(),
                cursor: None,
            },
            &mut rig.text,
        );
        // Deliver exactly the result of a completed background capture,
        // without timing a worker thread against the IME events.
        let (sender, receiver) = std::sync::mpsc::channel();
        let frozen = report::Frozen {
            markdown: "captured before the IME commit".to_owned(),
            captured_at: 42,
            workers: 1,
        };
        sender.send(frozen.clone()).unwrap();
        rig.dashboard.report_pending = Some(receiver);
        rig.frame();
        assert!(rig.dashboard.report_pending.is_some());
        assert!(rig.dashboard.report_parts.is_none());
        assert!(rig.dashboard.report.is_none());
        assert_eq!(rig.dashboard.tree.focused(), Some(field));
        let composition = if in_filter {
            rig.dashboard
                .tree
                .get::<TextField>(field)
                .unwrap()
                .composition()
        } else {
            rig.dashboard
                .tree
                .get::<TextArea>(field)
                .unwrap()
                .composition()
        };
        assert_eq!(composition, "けんさ");
        typed(&mut rig.dashboard, &mut rig.text, "検査");
        rig.frame();
        assert!(rig.dashboard.report_pending.is_none());
        assert!(rig.dashboard.report_parts.is_some());
        assert_eq!(rig.dashboard.report.as_ref(), Some(&frozen));
        if in_filter {
            assert_eq!(rig.dashboard.filter.query, "検査");
        } else {
            assert_eq!(
                rig.dashboard.drafts.get(&11).map(String::as_str),
                Some("task\n検査")
            );
        }
        rig.assert_passive();
    }
}

#[test]
fn an_oversize_multiline_draft_is_kept_without_sending() {
    let mut rig = Rig::new("task", Completeness::Complete);
    rig.reuse();
    // The send boundary is independent of whether the draft came from
    // typing, paste, or a message returned undelivered by the feed.
    let too_large = "x".repeat(MAX_BYTES + 1);
    rig.dashboard.drafts.insert(11, too_large.clone());
    rig.dashboard.submit_send(11, &mut rig.text);
    assert_eq!(rig.dashboard.drafts.get(&11), Some(&too_large));
    assert!(notice_of(&rig.dashboard).contains("64 KiB"));
    rig.assert_passive();
}
