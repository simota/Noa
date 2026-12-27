use super::*;
use noa_gpui_core::{Modifiers, Widget as _};

fn prepared(kind: &str) -> (WorkflowScreen, TextStore) {
    let mut screen = WorkflowScreen::demo(kind);
    let mut text = TextStore::new(Default::default());
    screen.prepare(Size::new(1280.0, 860.0), &mut text);
    (screen, text)
}

#[test]
fn minimum_zoom_keeps_connection_targets_and_accessible_stage_labels() {
    let (mut screen, mut text) = prepared("editor");
    screen.act(Action::Zoom(-1.0), &mut text).unwrap();
    screen.prepare(Size::new(1280.0, 860.0), &mut text);
    assert_eq!(screen.zoom, 0.5);
    let ports: Vec<_> = screen
        .actions
        .iter()
        .filter(|(_, action)| matches!(action, Action::Source(_) | Action::Connect(_)))
        .map(|(id, _)| *id)
        .collect();
    assert!(!ports.is_empty());
    for id in ports {
        let rect = screen.bounds(id).unwrap();
        assert!(rect.width >= 32.0 && rect.height >= 32.0, "{rect:?}");
    }
    assert_eq!(
        screen.canvas.as_ref().unwrap().cards.len(),
        screen.editor.definition.nodes.len()
    );
}

#[test]
fn inspector_connection_controls_keep_the_same_minimum_target_as_ports() {
    let (mut screen, mut text) = prepared("editor");
    screen
        .act(Action::Source("task".into()), &mut text)
        .unwrap();
    screen
        .act(Action::Select("plan".into()), &mut text)
        .unwrap();
    screen.prepare(Size::new(1280.0, 860.0), &mut text);
    let mut checked = [false; 3];
    for (id, action) in &screen.actions {
        let Some(button) = screen.tree.get::<Button>(*id) else {
            continue;
        };
        let index = match action {
            Action::Source(_) => 0,
            Action::Connect(_) => 1,
            Action::Disconnect(_, _) => 2,
            _ => continue,
        };
        checked[index] = true;
        let rect = screen.bounds(*id).unwrap();
        assert!(
            rect.width >= 32.0 && rect.height >= 32.0,
            "{}: {rect:?}",
            button.label()
        );
    }
    assert_eq!(checked, [true; 3]);
}

#[test]
fn presets_roundtrip_assignments_without_overwriting_graph_edits() {
    let (mut screen, mut text) = prepared("editor");
    screen
        .editor
        .definition
        .nodes
        .iter_mut()
        .find(|n| n.id == "review")
        .unwrap()
        .agent = AgentChoice {
        provider: "claude".into(),
        model: Some("opus".into()),
        effort: Some("high".into()),
    };
    screen.preset_name = "Review with Claude".into();
    screen.act(Action::SavePreset, &mut text).unwrap();
    screen
        .editor
        .definition
        .nodes
        .iter_mut()
        .find(|n| n.id == "review")
        .unwrap()
        .agent = AgentChoice::default();
    screen.editor.definition.name = "A different title".into();
    screen.act(Action::ApplyPreset(0), &mut text).unwrap();
    assert_eq!(
        screen
            .editor
            .definition
            .node("review")
            .unwrap()
            .agent
            .provider,
        "claude"
    );
    assert_eq!(screen.editor.definition.name, "A different title");
    assert!(screen.editor.dirty());
}

#[test]
fn saved_run_inspection_has_no_execution_channel() {
    let run = workflow::model::Run::demo();
    let mut screen = WorkflowScreen::saved(run.clone());
    let mut text = TextStore::new(Default::default());
    screen.prepare(Size::new(1280.0, 860.0), &mut text);
    assert!(screen.channel.is_none());
    assert!(!screen.view.can_control);
    assert!(screen.send(Intent::Resume).is_err());
    assert_eq!(screen.canvas.as_ref().unwrap().cards.len(), run.nodes.len());
    assert!(screen.inspector.is_some());
    assert!(screen.fields.is_empty());
    assert!(
        screen
            .actions
            .iter()
            .any(|(_, action)| matches!(action, Action::PreviewText(..)))
    );
    assert!(!screen.actions.iter().any(|(_, action)| matches!(
        action,
        Action::Start | Action::Resume | Action::Pause | Action::Cancel | Action::Approve(..)
    )));
    for (id, action) in &screen.actions {
        if matches!(
            action,
            Action::Tab(Tab::Build) | Action::Validate | Action::Save
        ) {
            assert!(!screen.tree.is_enabled(*id));
        }
    }
    assert!(screen.act(Action::Tab(Tab::Build), &mut text).is_err());
    assert!(screen.act(Action::Add(NodeKind::Plan), &mut text).is_err());
    assert!(
        screen
            .act(Action::Select(String::new()), &mut text)
            .is_err()
    );

    screen.act(Action::Tab(Tab::History), &mut text).unwrap();
    let stage = screen
        .actions
        .iter()
        .find_map(|(_, action)| match action {
            Action::Select(id) => Some(id.clone()),
            _ => None,
        })
        .unwrap();
    screen
        .act(Action::Select(stage.clone()), &mut text)
        .unwrap();
    assert!(screen.tab == Tab::Run);
    assert_eq!(screen.selected_run.as_deref(), Some(stage.as_str()));
    assert!(screen.canvas.is_some());
    screen
        .act(
            Action::PreviewText("保存済みの報告".into(), "検証結果".into()),
            &mut text,
        )
        .unwrap();
    assert_eq!(
        screen
            .tree
            .get::<TextView>(screen.tree.focused().unwrap())
            .unwrap()
            .text(),
        "検証結果"
    );
    screen.act(Action::ClosePreview, &mut text).unwrap();
    assert_eq!(screen.selected_run.as_deref(), Some(stage.as_str()));
    assert_eq!(screen.view.run, Some(run));
}

#[test]
fn an_unavailable_runner_still_shows_the_startup_error() {
    let mut screen = WorkflowScreen::unavailable(
        PathBuf::from("/example/Noa"),
        "保存先を読み取れません".into(),
    );
    let mut text = TextStore::new(Default::default());
    screen.prepare(Size::new(1280.0, 860.0), &mut text);
    assert!(!screen.is_saved_run());
    assert!(screen.canvas.is_none());
    assert!(screen.inspector.is_none());
    assert_eq!(
        screen.view.notice.as_deref(),
        Some("保存先を読み取れません")
    );
}

#[test]
fn the_saved_demo_uses_the_same_read_only_path_as_saved_runs() {
    let (mut screen, mut text) = prepared("saved");
    assert!(screen.is_saved_run());
    assert!(screen.canvas.is_some());
    assert!(screen.inspector.is_some());
    assert!(screen.act(Action::Start, &mut text).is_err());
    assert!(screen.act(Action::SavePreset, &mut text).is_err());
    assert!(screen.act(Action::Tab(Tab::Build), &mut text).is_err());
    assert!(screen.channel.is_none());
    assert!(!screen.view.can_control);
}

#[test]
fn historical_failed_evidence_is_readable_with_its_attempt_and_target() {
    use workflow::model::{Artifact, ArtifactKind, AttemptRecord};
    let temporary = tempfile::tempdir().unwrap();
    let path = std::fs::canonicalize(temporary.path())
        .unwrap()
        .join("old-report.json");
    let contents = "{\"passed\":false,\"summary\":\"以前の対象に対する不合格結果\"}";
    std::fs::write(&path, contents).unwrap();
    let hash = workflow::adapters::fs::hash(contents.as_bytes());
    let previous_target = "a".repeat(64);
    let mut artifact = Artifact::new(
        ArtifactKind::Evidence,
        previous_target.clone(),
        "過去の試行で検証に失敗しました",
    );
    artifact.path = Some(path.clone());
    artifact.data = serde_json::json!({"report_sha256": hash});
    let mut run = workflow::engine::demo_failed(100);
    let node = run.nodes.get_mut("verify").unwrap();
    node.attempt = 2;
    node.history.push(AttemptRecord {
        attempt: 1,
        state: NodeState::Failed,
        message: "修正前の不合格".into(),
        outputs: vec![artifact],
        target_digest: previous_target.clone(),
    });
    let mut screen = WorkflowScreen::saved(run.clone());
    let mut text = TextStore::new(Default::default());
    screen.prepare(Size::new(1280.0, 860.0), &mut text);
    let action = screen
        .actions
        .iter()
        .find_map(|(_, action)| match action {
            Action::Evidence(file, _, _) if file == &path => Some(action.clone()),
            _ => None,
        })
        .unwrap();
    screen.act(action, &mut text).unwrap();
    let (title, body) = screen.evidence_preview.as_ref().unwrap();
    assert!(title.contains("過去の試行 #1"));
    assert!(title.contains(&short(&previous_target)));
    assert_eq!(body, contents);
    assert_eq!(screen.view.run, Some(run));
    assert!(
        screen.view.run.as_ref().unwrap().nodes["verify"]
            .outputs
            .is_empty()
    );
}

#[test]
fn an_ember_handoff_prefills_a_form_without_resuming_an_existing_run() {
    let mut screen = WorkflowScreen::demo("approval");
    screen.view.deferred = true;
    let existing_run = screen.view.run.as_ref().unwrap().id.clone();
    let objective = "Review this Ember draft before starting".to_owned();
    let mut screen = screen.with_ember(objective.clone());
    let mut text = TextStore::new(Default::default());
    screen.prepare(Size::new(1280.0, 860.0), &mut text);
    assert!(screen.preparing_run && screen.view.deferred);
    assert!(!screen.start_pending && !screen.can_start_run());
    assert!(screen.origin_task.is_none());
    assert_eq!(screen.objective, objective);
    assert_eq!(screen.view.run.as_ref().unwrap().id, existing_run);
    assert!(screen.channel.is_none());

    screen.act(Action::SavedRun, &mut text).unwrap();
    assert!(!screen.preparing_run);
    let (button, return_to_draft) = screen
        .actions
        .iter()
        .find(|(_, action)| matches!(action, Action::Select(id) if id.is_empty()))
        .cloned()
        .expect("an Ember handoff offers a return to its draft beside an active run");
    assert!(screen.tree.is_enabled(button));
    screen.act(return_to_draft, &mut text).unwrap();
    assert!(screen.preparing_run && screen.view.deferred);
    assert!(!screen.start_pending && !screen.can_start_run());
    assert!(screen.origin_task.is_none());
    assert_eq!(screen.objective, objective);
    assert_eq!(screen.view.run.as_ref().unwrap().id, existing_run);
    let objective_field = screen
        .fields
        .iter()
        .find(|(_, field)| matches!(field, Field::Objective))
        .unwrap()
        .0;
    assert_eq!(
        screen.tree.get::<TextArea>(objective_field).unwrap().text(),
        objective
    );
}

#[test]
fn a_task_handoff_keeps_its_form_separate_from_an_older_active_run() {
    let mut screen = WorkflowScreen::demo("approval");
    screen.view.deferred = true;
    let objective = "The newly selected task".to_owned();
    let origin = workflow::tasks::TaskOrigin {
        repo: screen.view.repository.clone(),
        task: "t-new".into(),
        task_key: "{\"local\":\"t-new\"}".into(),
        title: "A new task".into(),
        objective_digest: workflow::model::digest_bytes(objective.as_bytes()),
    };
    let mut screen = screen.with_task(origin.clone(), objective.clone());
    let mut text = TextStore::new(Default::default());
    screen.prepare(Size::new(1280.0, 860.0), &mut text);
    assert!(screen.preparing_run);
    assert!(!screen.can_start_run());
    let objective_field = screen
        .fields
        .iter()
        .find(|(_, field)| matches!(field, Field::Objective))
        .unwrap()
        .0;
    assert_eq!(
        screen.tree.get::<TextArea>(objective_field).unwrap().text(),
        objective
    );
    assert!(
        screen
            .actions
            .iter()
            .any(|(_, action)| matches!(action, Action::SavedRun))
    );

    // Asynchronous start failure does not replace this objective with the old run.
    screen.start_pending = true;
    let mut refused = screen.view.clone();
    refused.notice = Some("前の実行に判断待ちの工程があります".into());
    screen.receive(refused, &mut text);
    assert!(screen.preparing_run && !screen.start_pending);
    assert_eq!(screen.origin_task, Some(origin));
    assert_eq!(screen.objective, objective);

    screen.act(Action::SavedRun, &mut text).unwrap();
    assert!(!screen.preparing_run);
    assert!(
        !screen
            .fields
            .iter()
            .any(|(_, field)| matches!(field, Field::Objective))
    );
    screen
        .act(Action::Select(String::new()), &mut text)
        .unwrap();
    assert!(screen.preparing_run);
    assert_eq!(screen.objective, objective);
}

#[test]
fn run_navigation_opens_the_existing_run_and_preserves_the_handoff_draft() {
    for from_tasks in [true, false] {
        let mut screen = WorkflowScreen::demo("approval");
        screen.view.deferred = true;
        let previous = screen.view.run.clone();
        let objective = "次の依頼の工程を作成したい".to_owned();
        let origin = from_tasks.then(|| workflow::tasks::TaskOrigin {
            repo: screen.view.repository.clone(),
            task: "t-next".into(),
            task_key: "{\"local\":\"t-next\"}".into(),
            title: "次のタスク".into(),
            objective_digest: workflow::model::digest_bytes(objective.as_bytes()),
        });
        let mut screen = match origin.clone() {
            Some(origin) => screen.with_task(origin, objective.clone()),
            None => screen.with_ember(objective.clone()),
        };
        let mut text = TextStore::new(Default::default());
        screen.prepare(Size::new(1280.0, 860.0), &mut text);
        for action in [Action::Prepare, Action::Tab(Tab::Run)] {
            assert!(screen.tab == Tab::Plan && screen.preparing_run);
            screen.selected_run = Some("verify".into());
            screen.act(action, &mut text).unwrap();
            assert!(screen.tab == Tab::Run && !screen.preparing_run);
            // The stale selection is dropped; the stage waiting on the person
            // is selected for them, on the canvas and in the detail alike.
            assert_eq!(screen.selected_run.as_deref(), Some("approval"));
            assert!(screen.selection_followed);
            assert!(
                !screen
                    .fields
                    .iter()
                    .any(|(_, field)| matches!(field, Field::Objective))
            );
            assert_eq!(screen.view.run, previous);
            assert_eq!(screen.objective, objective);
            assert_eq!(screen.origin_task, origin);

            screen.act(Action::Tab(Tab::Plan), &mut text).unwrap();
            assert!(screen.preparing_run);
            let field = screen
                .fields
                .iter()
                .find(|(_, field)| matches!(field, Field::Objective))
                .unwrap()
                .0;
            assert_eq!(
                screen.tree.get::<TextArea>(field).unwrap().text(),
                objective
            );
            assert_eq!(screen.origin_task, origin);
        }
    }
}

fn type_title(screen: &mut WorkflowScreen, text: &mut TextStore, value: &str) -> WidgetId {
    let field = screen
        .fields
        .iter()
        .find(|(_, f)| matches!(f, Field::Title))
        .unwrap()
        .0;
    let len = screen.tree.get::<TextField>(field).unwrap().text().len();
    screen.tree.set_focus(Some(field));
    screen
        .tree
        .update::<TextField, _>(field, |f, cx| f.select(cx, 0..len));
    screen.dispatch(Event::Text(value.into()), text);
    field
}

#[test]
fn runtime_notifications_do_not_erase_a_focused_edit() {
    let (mut screen, mut text) = prepared("editor");
    let field = type_title(&mut screen, &mut text, "新しいタスク名");
    let mut view = screen.view.clone();
    view.version += 1;
    view.run = Some(workflow::engine::demo_waiting(now()));
    screen.receive(view, &mut text);
    assert_eq!(screen.tree.focused(), Some(field));
    assert_eq!(
        screen.tree.get::<TextField>(field).unwrap().text(),
        "新しいタスク名"
    );
    assert!(screen.form.dirty);
    screen.act(Action::Save, &mut text).unwrap();
    assert_eq!(
        screen.editor.definition.node("task").unwrap().title,
        "新しいタスク名"
    );
    assert_ne!(
        screen
            .view
            .run
            .as_ref()
            .unwrap()
            .definition
            .node("task")
            .unwrap()
            .title,
        "新しいタスク名"
    );
}

#[test]
fn narrow_layout_and_zoom_preserve_unapplied_form_values() {
    let (mut screen, mut text) = prepared("editor");
    type_title(&mut screen, &mut text, "保持する編集");
    screen.act(Action::Zoom(0.1), &mut text).unwrap();
    assert_eq!(screen.form.title, "保持する編集");
    assert!(screen.form.dirty);
    screen.prepare(Size::new(720.0, 600.0), &mut text);
    assert!(screen.narrow);
    screen.act(Action::Details, &mut text).unwrap();
    screen.prepare(Size::new(720.0, 600.0), &mut text);
    let title = screen
        .fields
        .iter()
        .find(|(_, f)| matches!(f, Field::Title))
        .unwrap()
        .0;
    assert_eq!(
        screen.tree.get::<TextField>(title).unwrap().text(),
        "保持する編集"
    );
    let bounds = screen.bounds(title).unwrap();
    assert!(
        bounds.x >= 0.0 && bounds.x + bounds.width <= 721.0,
        "{bounds:?}"
    );
}

#[test]
fn resizing_within_narrow_mode_keeps_the_inspector_inside_the_window() {
    let (mut screen, mut text) = prepared("editor");
    screen.prepare(Size::new(1000.0, 700.0), &mut text);
    screen.act(Action::Details, &mut text).unwrap();
    screen.prepare(Size::new(1000.0, 700.0), &mut text);
    let title = type_title(&mut screen, &mut text, "縮小しても保持する編集");
    let inspector = screen.inspector.unwrap();
    for width in [720.0, 980.0, 760.0] {
        screen.prepare(Size::new(width, 700.0), &mut text);
        assert_eq!(screen.inspector, Some(inspector));
        assert_eq!(screen.tree.focused(), Some(title));
        let bounds = screen.bounds(inspector).unwrap();
        assert!(
            bounds.x >= 0.0 && bounds.x + bounds.width <= width + 1.0,
            "{bounds:?}"
        );
    }
    assert_eq!(screen.form.title, "縮小しても保持する編集");
    assert!(screen.form.dirty);
}

#[test]
fn undo_discards_invalid_or_unchanged_input_before_earlier_graph_edits() {
    for invalid in [true, false] {
        let (mut screen, mut text) = prepared("editor");
        screen
            .editor
            .change(|definition| definition.nodes[0].position.x += 8.0);
        let graph = screen.editor.definition.clone();
        type_title(
            &mut screen,
            &mut text,
            if invalid { "" } else { "一時的な名前" },
        );
        if !invalid {
            type_title(&mut screen, &mut text, &graph.nodes[0].title);
        }
        assert!(screen.form.dirty);
        screen.act(Action::Undo, &mut text).unwrap();
        assert_eq!(screen.editor.definition, graph);
        assert_eq!(screen.form.title, graph.nodes[0].title);
        assert!(!screen.form.dirty);
        assert!(screen.editor.can_undo());
        assert!(!screen.editor.can_redo());
    }
}

#[test]
fn valid_unapplied_input_remains_redoable_after_undo() {
    let (mut screen, mut text) = prepared("editor");
    let before = screen.editor.definition.clone();
    type_title(&mut screen, &mut text, "やり直せる工程名");
    screen.act(Action::Undo, &mut text).unwrap();
    assert_eq!(screen.editor.definition, before);
    screen.act(Action::Redo, &mut text).unwrap();
    assert_eq!(screen.editor.definition.nodes[0].title, "やり直せる工程名");
}

#[test]
fn reloading_a_conflict_does_not_require_invalid_input_to_be_applied() {
    let (mut screen, mut text) = prepared("editor");
    screen.act(Action::Settings, &mut text).unwrap();
    screen.form.duration = "invalid".into();
    screen.form.dirty = true;
    let mut view = screen.view.clone();
    view.definition.name = "別のウィンドウで保存した名前".into();
    view.definition.revision += 1;
    view.version += 1;
    screen.receive(view.clone(), &mut text);
    assert!(screen.editor.conflict);
    screen.act(Action::Reload, &mut text).unwrap();
    assert_eq!(screen.editor.definition, view.definition);
    assert!(!screen.editor.conflict);
    assert!(!screen.form.dirty);
}

#[test]
fn asynchronously_saved_presets_appear_without_leaving_settings() {
    let (mut screen, mut text) = prepared("editor");
    screen.act(Action::Settings, &mut text).unwrap();
    let mut view = screen.view.clone();
    view.presets.push(AgentPreset::from_definition(
        "保存した担当構成".into(),
        &view.definition,
    ));
    screen.receive(view, &mut text);
    assert!(
        screen
            .actions
            .iter()
            .any(|(_, action)| matches!(action, Action::ApplyPreset(0)))
    );
}

#[test]
fn preset_updates_wait_until_a_focused_settings_edit_can_be_preserved() {
    let (mut screen, mut text) = prepared("editor");
    screen.act(Action::Settings, &mut text).unwrap();
    let name = screen
        .fields
        .iter()
        .find(|(_, field)| matches!(field, Field::Name))
        .unwrap()
        .0;
    screen.tree.set_focus(Some(name));
    screen.dispatch(Event::Text("編集中".into()), &mut text);
    let draft = screen.form.name.clone();
    let mut view = screen.view.clone();
    view.presets.push(AgentPreset::from_definition(
        "新しい担当構成".into(),
        &view.definition,
    ));
    screen.receive(view, &mut text);
    assert_eq!(screen.tree.focused(), Some(name));
    assert!(screen.deferred_inspector);
    screen.tree.set_focus(None);
    screen.prepare(Size::new(1280.0, 860.0), &mut text);
    assert!(!screen.deferred_inspector);
    assert_eq!(screen.form.name, draft);
    assert!(screen.form.dirty);
    assert!(
        screen
            .actions
            .iter()
            .any(|(_, action)| matches!(action, Action::ApplyPreset(0)))
    );
}

#[test]
fn keyboard_movement_is_undoable_and_keeps_canvas_focus() {
    let (mut screen, mut text) = prepared("editor");
    let card = screen.canvas.as_ref().unwrap().cards[0].widget;
    screen.tree.set_focus(Some(card));
    let before = screen.editor.definition.clone();
    screen.dispatch(
        Event::KeyDown {
            key: Key::ArrowRight,
            modifiers: Modifiers::default(),
        },
        &mut text,
    );
    assert_eq!(
        screen.editor.definition.nodes[0].position.x,
        before.nodes[0].position.x + 8.0
    );
    let focus = screen.tree.focused().unwrap();
    assert!(
        screen
            .canvas
            .as_ref()
            .unwrap()
            .cards
            .iter()
            .any(|c| c.widget == focus)
    );
    screen.dispatch(
        Event::KeyDown {
            key: Key::Char('z'),
            modifiers: Modifiers {
                command: true,
                ..Default::default()
            },
        },
        &mut text,
    );
    assert_eq!(screen.editor.definition, before);
}

#[test]
fn drag_is_one_undo_operation_and_escape_cancels_it() {
    let (mut screen, mut text) = prepared("editor");
    let card = screen.canvas.as_ref().unwrap().cards[0].widget;
    let rect = screen.bounds(card).unwrap();
    let p = Point::new(rect.x + 40.0, rect.y + 30.0);
    let before = screen.editor.definition.clone();
    screen.dispatch(
        Event::PointerDown {
            pos: p,
            button: PointerButton::Primary,
        },
        &mut text,
    );
    screen.dispatch(
        Event::PointerMove {
            pos: Point::new(p.x + 90.0, p.y + 72.0),
        },
        &mut text,
    );
    assert_ne!(
        screen.editor.definition.nodes[0].position,
        before.nodes[0].position
    );
    screen.dispatch(
        Event::KeyDown {
            key: Key::Escape,
            modifiers: Modifiers::default(),
        },
        &mut text,
    );
    assert_eq!(screen.editor.definition, before);
    assert!(!screen.editor.can_undo());
    screen.prepare(Size::new(1280.0, 860.0), &mut text);
    screen.dispatch(
        Event::PointerDown {
            pos: p,
            button: PointerButton::Primary,
        },
        &mut text,
    );
    screen.dispatch(
        Event::PointerMove {
            pos: Point::new(p.x + 90.0, p.y + 72.0),
        },
        &mut text,
    );
    screen.dispatch(
        Event::PointerUp {
            pos: p,
            button: PointerButton::Primary,
        },
        &mut text,
    );
    screen.act(Action::Undo, &mut text).unwrap();
    assert_eq!(screen.editor.definition, before);
}

#[test]
fn approval_button_carries_the_evidence_digest_and_demo_cannot_publish() {
    let (mut screen, mut text) = prepared("approval");
    let action = screen
        .actions
        .iter()
        .find_map(|(_, a)| {
            if let Action::Approve(id, digest) = a {
                Some((id.clone(), digest.clone()))
            } else {
                None
            }
        })
        .unwrap();
    let expected = screen
        .view
        .run
        .as_ref()
        .unwrap()
        .nodes
        .get("approval")
        .unwrap()
        .approval_digest
        .clone()
        .unwrap();
    assert_eq!(action.1, expected);
    let before = screen.view.run.clone();
    assert!(
        screen
            .act(Action::Approve(action.0, action.1), &mut text)
            .is_err()
    );
    assert_eq!(screen.view.run, before);
}

#[test]
fn adopting_an_external_definition_refreshes_the_editor_controls() {
    let (mut screen, mut text) = prepared("editor");
    let mut view = screen.view.clone();
    view.definition.nodes[0].title = "外部で保存したタスク".into();
    view.definition.revision += 1;
    view.version += 1;
    screen.receive(view, &mut text);
    let title = screen
        .fields
        .iter()
        .find(|(_, f)| matches!(f, Field::Title))
        .unwrap()
        .0;
    assert_eq!(
        screen.tree.get::<TextField>(title).unwrap().text(),
        "外部で保存したタスク"
    );
    assert!(!screen.form.dirty);
    assert!(!screen.editor.dirty());
}

fn question_screen() -> (WorkflowScreen, TextStore) {
    use workflow::engine::{Engine, Input};
    use workflow::model::{Artifact, ArtifactKind, TargetSnapshot};
    let definition = WorkflowDefinition::standard();
    let target = TargetSnapshot {
        base_sha: "a".repeat(40),
        head_sha: "a".repeat(40),
        dirty_digest: "b".repeat(64),
    };
    let mut engine = Engine::new(
        "test-run".into(),
        definition,
        PathBuf::from("/workspace/project"),
        "目的と完了条件".into(),
        target.clone(),
        100,
    )
    .unwrap();
    engine.handle(Input::Start { now: 101 }).unwrap();
    engine
        .handle(Input::Completed {
            node_id: "task".into(),
            attempt: 1,
            outputs: vec![Artifact::new(ArtifactKind::Task, target.digest(), "目的")],
            target: None,
            now: 102,
        })
        .unwrap();
    engine
        .handle(Input::Waiting {
            node_id: "plan".into(),
            attempt: 1,
            input_sequence: Some(41),
            external_ref: Some("pane-plan".into()),
            message: "対象機能を選んでください".into(),
            now: 103,
        })
        .unwrap();
    let (mut screen, mut text) = prepared("editor");
    screen.view.run = Some(engine.run().clone());
    screen.tab = Tab::Run;
    screen.preparing_run = false;
    screen.selected_run = None;
    screen.build_body(&mut text);
    (screen, text)
}

fn answer_field(screen: &WorkflowScreen) -> WidgetId {
    screen
        .fields
        .iter()
        .find(|(_, field)| matches!(field, Field::Answer(id) if id == "plan"))
        .unwrap()
        .0
}

#[test]
fn automatically_displayed_question_keeps_the_answer_node_identity() {
    let (mut screen, mut text) = question_screen();
    let field = answer_field(&screen);
    screen.tree.set_focus(Some(field));
    screen.dispatch(Event::Text("ログイン画面です".into()), &mut text);
    assert_eq!(
        screen.answers.get("plan").map(String::as_str),
        Some("ログイン画面です")
    );
    assert_eq!(screen.selected_run.as_deref(), Some("plan"));
    assert!(screen.selection_followed);
    let action = screen
        .actions
        .iter()
        .find_map(|(_, action)| match action {
            Action::Answer(target) => Some(target.clone()),
            _ => None,
        })
        .unwrap();
    let run = screen.view.run.as_ref().unwrap();
    assert_eq!(action.run_id, run.id);
    assert_eq!(action.node_id, "plan");
    assert_eq!(action.attempt, run.nodes["plan"].attempt);
    assert_eq!(action.request_id, run.nodes["plan"].request_id);
    assert_eq!(
        Some(action.input_sequence),
        run.nodes["plan"].input_sequence
    );
}

#[test]
fn unrelated_runtime_updates_preserve_the_current_question_draft() {
    let (mut screen, mut text) = question_screen();
    let field = answer_field(&screen);
    screen.tree.set_focus(Some(field));
    screen.dispatch(Event::Text("入力中の回答".into()), &mut text);
    let mut view = screen.view.clone();
    view.run.as_mut().unwrap().updated_at += 1;
    screen.receive(view, &mut text);
    assert_eq!(screen.tree.focused(), Some(field));
    assert_eq!(
        screen.answers.get("plan").map(String::as_str),
        Some("入力中の回答")
    );
    assert_eq!(
        screen.tree.get::<TextArea>(field).unwrap().text(),
        "入力中の回答"
    );
}

#[test]
fn a_replaced_question_cannot_reuse_a_focused_answer_from_another_request() {
    for change in ["run", "attempt", "request", "question", "sequence", "state"] {
        let (mut screen, mut text) = question_screen();
        let field = answer_field(&screen);
        screen.tree.set_focus(Some(field));
        screen.dispatch(Event::Text("前の質問への回答".into()), &mut text);
        let mut view = screen.view.clone();
        let run = view.run.as_mut().unwrap();
        let node = run.nodes.get_mut("plan").unwrap();
        match change {
            "run" => run.id = "another-run".into(),
            "attempt" => node.attempt += 1,
            "request" => node.request_id = "another-request".into(),
            "question" => node.message = "変更後の質問".into(),
            "sequence" => node.input_sequence = Some(42),
            "state" => node.state = NodeState::Running,
            _ => unreachable!(),
        }
        screen.receive(view, &mut text);
        assert!(!screen.answers.contains_key("plan"), "{change}");
        assert!(!screen.tree.contains(field), "{change}");
        if change != "state" {
            assert!(
                screen
                    .tree
                    .get::<TextArea>(answer_field(&screen))
                    .unwrap()
                    .text()
                    .is_empty()
            );
        }
    }
}

#[test]
fn unversioned_input_requests_require_reconciliation_before_answering() {
    let (mut screen, mut text) = question_screen();
    let mut view = screen.view.clone();
    view.run
        .as_mut()
        .unwrap()
        .nodes
        .get_mut("plan")
        .unwrap()
        .input_sequence = None;
    screen.receive(view, &mut text);
    assert!(
        !screen
            .fields
            .iter()
            .any(|(_, field)| matches!(field, Field::Answer(_)))
    );
    assert!(
        !screen
            .actions
            .iter()
            .any(|(_, action)| matches!(action, Action::Answer(_)))
    );
    assert!(
        screen
            .actions
            .iter()
            .any(|(_, action)| matches!(action, Action::Reconcile(node) if node == "plan"))
    );
}

#[test]
fn terminal_result_is_kept_until_a_new_run_is_explicitly_requested() {
    let (mut screen, mut text) = prepared("failed");
    screen.selected_run = None;
    screen.build_body(&mut text);
    assert!(
        screen
            .actions
            .iter()
            .any(|(_, a)| matches!(a,Action::Retry(id) if id=="verify"))
    );
    assert!(
        !screen
            .actions
            .iter()
            .any(|(_, a)| matches!(a, Action::Start))
    );
    screen
        .act(Action::Select(String::new()), &mut text)
        .unwrap();
    assert!(
        screen
            .actions
            .iter()
            .any(|(_, a)| matches!(a, Action::Start))
    );
}

#[test]
fn escape_dismisses_the_stop_confirmation_without_canceling_the_run() {
    let (mut screen, mut text) = prepared("approval");
    let before = screen.view.run.clone();
    screen.act(Action::Cancel, &mut text).unwrap();
    assert!(
        screen
            .actions
            .iter()
            .any(|(_, a)| matches!(a, Action::ConfirmCancel))
    );
    screen.dispatch(
        Event::KeyDown {
            key: Key::Escape,
            modifiers: Modifiers::default(),
        },
        &mut text,
    );
    assert!(
        !screen
            .actions
            .iter()
            .any(|(_, a)| matches!(a, Action::ConfirmCancel))
    );
    assert_eq!(screen.view.run, before);
}

#[test]
fn background_updates_do_not_replace_an_open_evidence_preview() {
    let (mut screen, mut text) = prepared("approval");
    screen
        .act(
            Action::PreviewText("公開するPR本文".into(), "Reviewed changes".into()),
            &mut text,
        )
        .unwrap();
    let evidence = screen.tree.focused().unwrap();
    let mut view = screen.view.clone();
    view.run.as_mut().unwrap().updated_at += 1;
    screen.receive(view, &mut text);
    assert_eq!(screen.tree.focused(), Some(evidence));
    assert_eq!(
        screen.tree.get::<TextView>(evidence).unwrap().text(),
        "Reviewed changes"
    );
}

fn generated_plan(screen: &WorkflowScreen, id: &str) -> workflow::planning::Planning {
    let mut plan = workflow::planning::Planning::new(
        id.into(),
        screen.view.repository.clone(),
        screen.objective.clone(),
        screen.editor.definition.clone(),
        workflow::model::TargetSnapshot {
            base_sha: "a".repeat(40),
            head_sha: "a".repeat(40),
            dirty_digest: "b".repeat(64),
        },
        now(),
    )
    .unwrap();
    let mut definition = plan.base_definition.clone();
    definition.name = "検索フィルタを追加する計画".into();
    for node in &mut definition.nodes {
        node.instruction = format!(
            "{}: 検索フィルタの目的と完了条件を確認する",
            node.kind.label()
        );
    }
    plan.state = NodeState::Succeeded;
    plan.message = "工程と各工程への指示を作成しました".into();
    plan.definition = Some(definition);
    plan
}

#[test]
fn planning_entry_gives_the_request_the_full_width_and_demo_never_dispatches() {
    let (mut screen, mut text) = prepared("planning");
    assert!(screen.tab == Tab::Plan);
    assert!(screen.canvas.is_none());
    for size in [Size::new(1280.0, 860.0), Size::new(720.0, 600.0)] {
        screen.prepare(size, &mut text);
        let objective = screen
            .fields
            .iter()
            .find(|(_, field)| matches!(field, Field::Objective))
            .unwrap()
            .0;
        let bounds = screen.bounds(objective).unwrap();
        assert!(bounds.width > size.width / 2.0, "{bounds:?}");
        assert!(bounds.x >= 0.0 && bounds.x + bounds.width <= size.width);
        let generate = screen
            .actions
            .iter()
            .find(|(_, action)| matches!(action, Action::Generate))
            .unwrap()
            .0;
        assert!(!screen.tree.is_enabled(generate));
        assert!(screen.act(Action::Generate, &mut text).is_err());
        assert!(!screen.generation_pending);
        assert!(screen.view.planning.is_none());
    }
}

#[test]
fn generated_stages_are_one_undoable_edit_and_notifications_do_not_reapply_them() {
    let (mut screen, mut text) = prepared("planning");
    let before = screen.editor.definition.clone();
    let plan = generated_plan(&screen, "plan-test");
    let generated = plan.definition.clone().unwrap();
    let mut view = screen.view.clone();
    view.planning = Some(plan);
    screen.receive(view.clone(), &mut text);
    assert_eq!(screen.editor.definition, generated);
    assert_eq!(
        screen.view.definition, before,
        "the saved definition is unchanged"
    );
    assert!(screen.tab == Tab::Build);
    assert!(screen.editor.dirty());
    assert!(screen.view.run.is_none());

    screen.act(Action::Undo, &mut text).unwrap();
    assert_eq!(screen.editor.definition, before);
    screen.receive(view, &mut text);
    assert_eq!(
        screen.editor.definition, before,
        "a repeated result cannot defeat Undo"
    );
    screen.act(Action::Redo, &mut text).unwrap();
    assert_eq!(screen.editor.definition, generated);
    screen
        .act(Action::Add(NodeKind::Review), &mut text)
        .unwrap();
    assert_eq!(
        screen.editor.definition.nodes.len(),
        generated.nodes.len() + 1
    );
    screen.act(Action::Undo, &mut text).unwrap();
    screen.act(Action::Undo, &mut text).unwrap();
    screen
        .editor
        .change(|definition| definition.name = "元に戻して追加編集".into());
    assert!(!screen.editor.can_redo());
    let edited = screen.editor.definition.clone();
    screen.act(Action::Tab(Tab::Plan), &mut text).unwrap();
    let (button, apply) = screen
        .actions
        .iter()
        .find(|(_, action)| matches!(action, Action::ApplyPlanning(id) if id == "plan-test"))
        .cloned()
        .expect("Undo and later edits keep the original candidate available");
    assert!(screen.tree.is_enabled(button));
    screen.act(apply, &mut text).unwrap();
    assert_eq!(screen.editor.definition, generated);
    screen.act(Action::Undo, &mut text).unwrap();
    assert_eq!(screen.editor.definition, edited);
}

#[test]
fn a_generated_plan_preserves_a_focused_form_until_explicit_application() {
    let (mut screen, mut text) = prepared("editor");
    screen.objective = "検索フィルタを追加する".into();
    let plan = generated_plan(&screen, "plan-form");
    let original = screen.editor.definition.clone();
    let field = type_title(&mut screen, &mut text, "編集中のタスク名");
    let mut view = screen.view.clone();
    view.planning = Some(plan);
    screen.receive(view.clone(), &mut text);
    assert_eq!(screen.tree.focused(), Some(field));
    assert_eq!(screen.form.title, "編集中のタスク名");
    assert!(screen.form.dirty);
    assert_eq!(screen.editor.definition, original);

    screen.tree.set_focus(None);
    screen.receive(view, &mut text);
    assert_eq!(screen.editor.definition, original);
    screen
        .act(Action::ApplyPlanning("plan-form".into()), &mut text)
        .unwrap();
    assert_eq!(screen.editor.definition.name, "検索フィルタを追加する計画");
    screen.act(Action::Undo, &mut text).unwrap();
    assert_eq!(
        screen.editor.definition.node("task").unwrap().title,
        "編集中のタスク名"
    );
}

#[test]
fn editing_the_request_or_graph_keeps_the_generated_plan_as_a_separate_candidate() {
    for edit_objective in [true, false] {
        let (mut screen, mut text) = prepared("planning");
        let plan = generated_plan(&screen, "plan-changed");
        let requested = plan.objective.clone();
        if edit_objective {
            screen.objective = "検索に加えて並び替えも変更したい".into();
        } else {
            screen
                .editor
                .change(|definition| definition.nodes[0].title = "編集した工程".into());
        }
        let objective = screen.objective.clone();
        let before = screen.editor.definition.clone();
        let mut view = screen.view.clone();
        view.planning = Some(plan);
        screen.receive(view, &mut text);
        assert_eq!(screen.editor.definition, before);
        assert_eq!(screen.objective, objective);
        assert!(
            screen
                .planning_preview("plan-changed")
                .unwrap()
                .contains(&requested)
        );
        screen
            .act(Action::ApplyPlanning("plan-changed".into()), &mut text)
            .unwrap();
        assert_eq!(
            screen.objective, objective,
            "explicit application keeps the edited request"
        );
        screen.act(Action::Undo, &mut text).unwrap();
        assert_eq!(screen.editor.definition, before);
    }
}

#[test]
fn a_focused_request_keeps_its_field_and_selection_when_a_plan_arrives() {
    let (mut screen, mut text) = prepared("planning");
    let plan = generated_plan(&screen, "plan-focused");
    let field = screen
        .fields
        .iter()
        .find(|(_, field)| matches!(field, Field::Objective))
        .unwrap()
        .0;
    screen.tree.set_focus(Some(field));
    let before = screen.editor.definition.clone();
    let mut view = screen.view.clone();
    view.planning = Some(plan);
    screen.receive(view.clone(), &mut text);
    assert_eq!(screen.tree.focused(), Some(field));
    assert_eq!(screen.editor.definition, before);
    assert!(screen.deferred_inspector);
    screen.tree.set_focus(None);
    screen.prepare(Size::new(1280.0, 860.0), &mut text);
    screen.receive(view, &mut text);
    assert_eq!(screen.editor.definition, before);
    assert!(
        screen
            .actions
            .iter()
            .any(|(_, action)| matches!(action, Action::ApplyPlanning(id) if id == "plan-focused"))
    );
}

#[test]
fn planning_locks_start_and_observers_cannot_dispatch_or_apply_candidates() {
    let (mut screen, mut text) = prepared("planning");
    let mut plan = generated_plan(&screen, "plan-observer");
    plan.state = NodeState::Pending;
    plan.definition = None;
    screen.view.planning = Some(plan.clone());
    assert!(screen.planning_busy());
    assert!(!screen.can_start_run());
    assert!(screen.act(Action::Start, &mut text).is_err());
    screen.view.planning = None;
    screen.generation_pending = true;
    assert!(!screen.can_start_run());
    screen.generation_pending = false;

    let plan = generated_plan(&screen, "plan-ready");
    let before = screen.editor.definition.clone();
    let mut view = screen.view.clone();
    view.can_control = false;
    view.planning = Some(plan);
    screen.receive(view, &mut text);
    assert_eq!(screen.editor.definition, before);
    for action in [
        Action::Generate,
        Action::ApplyPlanning("plan-ready".into()),
        Action::CancelPlanning,
        Action::FocusPlanning,
        Action::ReconcilePlanning,
    ] {
        assert!(screen.act(action, &mut text).is_err());
    }
    assert_eq!(screen.editor.definition, before);
}

#[test]
fn restored_candidates_require_review_and_stale_apply_buttons_cannot_replace_edits() {
    let (screen, _) = prepared("planning");
    let mut view = screen.view.clone();
    view.planning = Some(generated_plan(&screen, "plan-restored"));
    let mut screen = WorkflowScreen::new(view.clone(), None, true);
    let mut text = TextStore::new(Default::default());
    screen.prepare(Size::new(1280.0, 860.0), &mut text);
    assert_eq!(screen.objective, view.planning.as_ref().unwrap().objective);
    screen.receive(view, &mut text);
    assert!(!screen.editor.dirty());
    assert!(
        screen.actions.iter().any(
            |(_, action)| matches!(action, Action::ApplyPlanning(id) if id == "plan-restored")
        )
    );
    assert!(
        screen
            .act(Action::ApplyPlanning("plan-older".into()), &mut text)
            .is_err()
    );
    assert!(!screen.editor.dirty());
}

#[test]
fn applying_a_node_form_keeps_generated_values_the_user_did_not_edit() {
    let (mut screen, _text) = prepared("editor");
    let id = screen
        .form
        .node
        .clone()
        .expect("the editor demo selects a stage");
    let long_title = "生成された長い工程名".repeat(12);
    for (timeout_ms, title) in [(150_000, "生成された工程".to_owned()), (45_000, long_title)]
    {
        screen.editor.change(|d| {
            let node = d.nodes.iter_mut().find(|n| n.id == id).unwrap();
            node.timeout_ms = timeout_ms;
            node.title = title.clone();
        });
        // What the inspector shows for this stage, with one field edited.
        screen.form.timeout = (timeout_ms / 60_000).to_string();
        screen.form.title = title.clone();
        screen.form.instruction = "編集した指示".into();
        screen.form.dirty = true;
        screen.apply_form().unwrap();
        let node = screen.editor.definition.node(&id).unwrap();
        assert_eq!(node.timeout_ms, timeout_ms);
        assert_eq!(node.title, title);
        assert_eq!(node.instruction, "編集した指示");
    }
    // An edited value is still checked against the form's bounds.
    screen.form.timeout = "2000".into();
    screen.form.dirty = true;
    assert!(screen.apply_form().is_err());
}

#[test]
fn run_controls_the_engine_would_refuse_are_not_offered() {
    let (mut screen, _text) = prepared("approval");
    let approve = Action::Approve("approval".into(), String::new());
    let retry = Action::Retry("review".into());
    assert!(screen.run_refusal(&approve).is_none());
    assert!(screen.run_refusal(&Action::Repair).is_none());
    let run = screen.view.run.as_mut().unwrap();
    run.pause_requested = true;
    assert!(screen.run_refusal(&approve).is_some());
    assert!(screen.run_refusal(&retry).is_none());
    let run = screen.view.run.as_mut().unwrap();
    run.repair_attempts = run.definition.limits.max_repair_attempts;
    assert!(screen.run_refusal(&Action::Repair).is_some());
    // Another worker can still report: the engine refuses any retry.
    let run = screen.view.run.as_mut().unwrap();
    run.nodes.get_mut("verify").unwrap().state = NodeState::Running;
    assert!(screen.run_refusal(&retry).is_some());
    let run = screen.view.run.as_mut().unwrap();
    run.nodes.get_mut("verify").unwrap().state = NodeState::Succeeded;
    // A PR failure whose publication may have begun is never retried.
    let pr = Action::Retry("pr".into());
    let run = screen.view.run.as_mut().unwrap();
    run.nodes.get_mut("pr").unwrap().retryable = false;
    assert!(screen.run_refusal(&pr).is_some());
    let run = screen.view.run.as_mut().unwrap();
    run.nodes.get_mut("pr").unwrap().retryable = true;
    assert!(screen.run_refusal(&pr).is_none());
    let run = screen.view.run.as_mut().unwrap();
    run.cancel_requested = true;
    assert!(screen.run_refusal(&retry).is_some());
}

fn click(screen: &mut WorkflowScreen, text: &mut TextStore, at: Point) {
    for event in [
        Event::PointerDown {
            pos: at,
            button: PointerButton::Primary,
        },
        Event::PointerUp {
            pos: at,
            button: PointerButton::Primary,
        },
    ] {
        screen.dispatch(event, text);
    }
}

fn descends(screen: &WorkflowScreen, id: WidgetId, ancestor: WidgetId) -> bool {
    let mut at = Some(id);
    while let Some(current) = at {
        if current == ancestor {
            return true;
        }
        at = screen.tree.parent(current);
    }
    false
}

fn label_texts(screen: &WorkflowScreen, root: WidgetId) -> Vec<String> {
    let mut texts = Vec::new();
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if let Some(label) = screen.tree.get::<Label>(id) {
            texts.push(label.text().to_string());
        }
        stack.extend(screen.tree.children(id).iter().copied());
    }
    texts
}

#[test]
fn the_view_switch_changes_views_and_a_saved_run_offers_only_its_own_views() {
    let (mut screen, mut text) = prepared("editor");
    assert_eq!(
        screen.view_tabs,
        [Tab::Plan, Tab::Build, Tab::Run, Tab::History]
    );
    let views = screen.views.unwrap();
    let bounds = screen.bounds(views).unwrap();
    click(
        &mut screen,
        &mut text,
        Point::new(
            bounds.x + bounds.width - 4.0,
            bounds.y + bounds.height / 2.0,
        ),
    );
    assert!(screen.tab == Tab::History);
    screen.prepare(Size::new(1280.0, 860.0), &mut text);
    let bounds = screen.bounds(screen.views.unwrap()).unwrap();
    click(
        &mut screen,
        &mut text,
        Point::new(bounds.x + 4.0, bounds.y + bounds.height / 2.0),
    );
    assert!(screen.tab == Tab::Plan && screen.preparing_run);

    let (saved, _) = prepared("saved");
    assert_eq!(saved.view_tabs, [Tab::Run, Tab::History]);
}

#[test]
fn the_window_names_itself_after_its_menu_entry_and_shows_the_flow_as_context() {
    let (mut screen, mut text) = prepared("editor");
    screen.editor.definition.name = "検索の改善".into();
    screen.status();
    screen.prepare(Size::new(1280.0, 860.0), &mut text);
    let texts = label_texts(&screen, screen.tree.root().unwrap());
    assert!(texts.iter().any(|t| t == "Workflow"));
    assert!(
        texts
            .iter()
            .any(|t| t.contains("検索の改善") && t.contains("未保存"))
    );
    assert!(
        !texts
            .iter()
            .any(|t| t.contains("N O A") || t.contains("NODE"))
    );
}

#[test]
fn demo_and_connection_states_are_named_once_in_the_status_bar() {
    let presence = |screen: &WorkflowScreen| {
        screen
            .tree
            .get::<Tag>(screen.status_bar.badge)
            .unwrap()
            .text()
            .to_string()
    };
    for kind in ["planning", "editor", "approval", "failed", "saved"] {
        let (screen, _) = prepared(kind);
        assert_eq!(presence(&screen), "デモ", "{kind}");
        let texts = label_texts(&screen, screen.tree.root().unwrap());
        assert!(!texts.iter().any(|t| t.contains("接続済み")), "{kind}");
    }
    let mut screen = WorkflowScreen::saved(workflow::model::Run::demo());
    let mut text = TextStore::new(Default::default());
    screen.prepare(Size::new(1280.0, 860.0), &mut text);
    assert_eq!(presence(&screen), "閲覧専用");
    let mut screen = WorkflowScreen::unavailable(
        PathBuf::from("/example/Noa"),
        "保存先を読み取れません".into(),
    );
    screen.prepare(Size::new(1280.0, 860.0), &mut text);
    assert_eq!(presence(&screen), "Noa 未接続");
    assert!(screen.tree.is_hidden(screen.header.nav));
    assert!(screen.tree.is_hidden(screen.header.save));
}

#[test]
fn a_lost_link_is_named_before_waiting_for_control() {
    let repository = PathBuf::from("/nonexistent/noa-workflow-presence");
    let channel = Channel::open(repository.clone(), || {}).unwrap();
    let mut screen = WorkflowScreen::live(repository, channel);
    let mut text = TextStore::new(Default::default());
    screen.prepare(Size::new(1280.0, 860.0), &mut text);
    let cases = [
        (
            Connection::Disconnected("ソケットが閉じました".into()),
            false,
            false,
            "Noa 未接続",
        ),
        (
            Connection::Disconnected("ソケットが閉じました".into()),
            true,
            true,
            "Noa 未接続",
        ),
        (Connection::Connected, false, false, "監視中"),
        (Connection::Connected, true, true, "開始待ち"),
        (Connection::Connected, true, false, "Noa 接続中"),
        (Connection::Connecting, true, false, "Noa に接続中…"),
    ];
    for (connection, can_control, deferred, word) in cases {
        screen.view.connection = connection.clone();
        screen.view.can_control = can_control;
        screen.view.deferred = deferred;
        screen.status();
        let badge = screen.tree.get::<Tag>(screen.status_bar.badge).unwrap();
        assert_eq!(
            badge.text(),
            word,
            "{connection:?} {can_control} {deferred}"
        );
    }
}

#[test]
fn a_blocked_new_run_explains_the_previous_run_before_the_request_form() {
    let mut screen = WorkflowScreen::demo("approval");
    screen.view.deferred = true;
    let mut screen = screen.with_ember("次の依頼".into());
    let mut text = TextStore::new(Default::default());
    screen.prepare(Size::new(1280.0, 860.0), &mut text);
    let position = |screen: &WorkflowScreen, wanted: &dyn Fn(WidgetId) -> bool| {
        let host = screen.inspector.unwrap();
        screen.tree.children(host).iter().position(|id| wanted(*id))
    };
    let previous = position(&screen, &|id| {
        screen
            .actions
            .iter()
            .any(|(widget, action)| *widget == id && matches!(action, Action::SavedRun))
    })
    .unwrap();
    let objective = position(&screen, &|id| {
        screen
            .fields
            .iter()
            .any(|(widget, field)| *widget == id && matches!(field, Field::Objective))
    })
    .unwrap();
    assert!(previous < objective);
}

#[test]
fn history_names_engine_events_in_japanese() {
    let (mut screen, mut text) = prepared("approval");
    screen.act(Action::Tab(Tab::History), &mut text).unwrap();
    let kinds: Vec<_> = screen
        .view
        .run
        .as_ref()
        .unwrap()
        .events
        .iter()
        .map(|event| event.kind.clone())
        .collect();
    assert!(!kinds.is_empty());
    let texts = label_texts(&screen, screen.body);
    for kind in kinds {
        assert!(
            !texts.iter().any(|t| t.contains(&kind)),
            "{kind} is shown untranslated"
        );
    }
}

fn canvas_position(screen: &WorkflowScreen) -> Point {
    screen
        .tree
        .get::<ScrollView>(screen.canvas_host.unwrap())
        .unwrap()
        .scroll_position()
}

fn card_is_visible(screen: &WorkflowScreen, node: &str) -> bool {
    let host = screen.bounds(screen.canvas_host.unwrap()).unwrap();
    let card = screen
        .canvas
        .as_ref()
        .unwrap()
        .cards
        .iter()
        .find(|card| card.id == node)
        .unwrap()
        .widget;
    let card = screen.bounds(card).unwrap();
    card.y >= host.y - 1.0
        && card.y + card.height <= host.y + host.height + 1.0
        && card.x >= host.x - 1.0
        && card.x + card.width <= host.x + host.width + 1.0
}

#[test]
fn the_decision_stays_visible_below_scrolling_evidence() {
    for size in [Size::new(1280.0, 800.0), Size::new(720.0, 640.0)] {
        let mut screen = WorkflowScreen::demo("approval");
        let mut text = TextStore::new(Default::default());
        screen.prepare(size, &mut text);
        if screen.narrow {
            screen.act(Action::Details, &mut text).unwrap();
            screen.prepare(size, &mut text);
        }
        let approve = screen
            .actions
            .iter()
            .find(|(_, action)| matches!(action, Action::Approve(..)))
            .unwrap()
            .0;
        let (dock, decision) = screen.decision_dock.unwrap();
        assert!(!screen.tree.is_hidden(dock));
        assert!(descends(&screen, approve, decision));
        let bounds = screen.bounds(approve).unwrap();
        assert!(
            bounds.y >= 0.0 && bounds.y + bounds.height <= size.height,
            "{size:?}: {bounds:?}"
        );
        // What will be published is read before the decision to publish it.
        let publication = action_id(&screen, |a| matches!(a, Action::PreviewText(..))).unwrap();
        assert!(screen.bounds(publication).unwrap().y < bounds.y, "{size:?}");
    }
    let (screen, _) = prepared("editor");
    assert!(screen.tree.is_hidden(screen.decision_dock.unwrap().0));
}

#[test]
fn a_narrow_run_view_scrolls_to_the_stage_that_needs_a_person() {
    let size = Size::new(720.0, 640.0);
    let mut screen = WorkflowScreen::demo("approval");
    let mut text = TextStore::new(Default::default());
    screen.prepare(size, &mut text);
    screen.prepare(size, &mut text);
    assert!(card_is_visible(&screen, "approval"));
    assert!(canvas_position(&screen).y > 0.0);

    screen.act(Action::Tab(Tab::History), &mut text).unwrap();
    screen.prepare(size, &mut text);
    screen.act(Action::Tab(Tab::Run), &mut text).unwrap();
    screen.prepare(size, &mut text);
    screen.prepare(size, &mut text);
    assert!(card_is_visible(&screen, "approval"));
}

#[test]
fn a_state_change_follows_the_new_wait_until_a_wheel_or_scrollbar_moves_the_canvas() {
    let size = Size::new(720.0, 640.0);
    let mut screen = WorkflowScreen::demo("failed");
    let mut text = TextStore::new(Default::default());
    screen.prepare(size, &mut text);
    screen.prepare(size, &mut text);
    let before = canvas_position(&screen);

    let mut waiting = screen.view.clone();
    let run = waiting.run.as_mut().unwrap();
    run.nodes.get_mut("verify").unwrap().state = NodeState::Succeeded;
    run.nodes.get_mut("approval").unwrap().state = NodeState::Waiting;
    screen.selected_run = None;
    screen.receive(waiting.clone(), &mut text);
    screen.prepare(size, &mut text);
    screen.prepare(size, &mut text);
    assert!(card_is_visible(&screen, "approval"));
    assert!(canvas_position(&screen).y > before.y);

    let host = screen.bounds(screen.canvas_host.unwrap()).unwrap();
    screen.dispatch(
        Event::Wheel {
            pos: Point::new(host.x + 40.0, host.y + 40.0),
            delta: Point::new(0.0, -40.0),
            glide: false,
        },
        &mut text,
    );
    assert!(!screen.canvas_follow);

    let mut screen = WorkflowScreen::demo("failed");
    screen.prepare(size, &mut text);
    screen.prepare(size, &mut text);
    let mut approval_waits = screen.view.clone();
    let run = approval_waits.run.as_mut().unwrap();
    run.nodes.get_mut("verify").unwrap().state = NodeState::Succeeded;
    run.nodes.get_mut("approval").unwrap().state = NodeState::Waiting;
    screen.selected_run = None;
    screen.receive(approval_waits.clone(), &mut text);
    screen.prepare(size, &mut text);
    screen.prepare(size, &mut text);
    let moved = Point::new(0.0, 12.0);
    screen
        .tree
        .update::<ScrollView, _>(screen.canvas_host.unwrap(), |scroll, cx| {
            scroll.set_scroll_position(cx, moved)
        });
    screen.prepare(size, &mut text);
    let run = approval_waits.run.as_mut().unwrap();
    run.nodes.get_mut("approval").unwrap().message = "別の判断を待っています".into();
    screen.receive(approval_waits, &mut text);
    screen.prepare(size, &mut text);
    screen.prepare(size, &mut text);
    assert_eq!(canvas_position(&screen), moved);
    assert!(!screen.canvas_follow);
}

#[test]
fn a_refused_action_and_a_save_conflict_are_told_whole_in_the_alert_band() {
    let size = Size::new(720.0, 640.0);
    let (mut screen, mut text) = prepared("planning");
    screen.prepare(size, &mut text);
    let band_text = |screen: &WorkflowScreen| {
        (!screen.tree.is_hidden(screen.alert.band)).then(|| {
            screen
                .tree
                .get::<Label>(screen.alert.body)
                .unwrap()
                .text()
                .to_string()
        })
    };
    assert_eq!(band_text(&screen), None);

    screen.objective.clear();
    screen.do_action(Action::Generate, &mut text);
    screen.prepare(size, &mut text);
    let refusal = band_text(&screen).unwrap();
    assert!(refusal.contains("依頼を入力"), "{refusal}");
    let band = screen.bounds(screen.alert.band).unwrap();
    assert!(band.width <= size.width && band.height > 0.0);

    screen.do_action(Action::Tab(Tab::Build), &mut text);
    screen.prepare(size, &mut text);
    assert_eq!(band_text(&screen), None);

    screen.editor.conflict = true;
    screen.status();
    screen.prepare(size, &mut text);
    assert!(band_text(&screen).unwrap().contains("保存済みの内容に戻す"));
}

/// Every screen settles in every tab, size and opened part. One test per screen,
/// so that they share the CPUs.
mod prepare_settles_when_nothing_changes {
    use super::settles;

    #[test]
    fn planning() {
        settles("planning");
    }

    #[test]
    fn editor() {
        settles("editor");
    }

    #[test]
    fn approval() {
        settles("approval");
    }

    #[test]
    fn failed() {
        settles("failed");
    }

    #[test]
    fn saved() {
        settles("saved");
    }

    #[test]
    fn saved_run() {
        settles("saved run");
    }
}

fn settles(kind: &str) {
    let sizes = [Size::new(1280.0, 860.0), Size::new(720.0, 640.0)];
    let tabs = [Tab::Plan, Tab::Build, Tab::Run, Tab::History];
    let opened = ["none", "selected", "details", "preview"];
    for tab in tabs {
        for size in sizes {
            for open in opened {
                let mut screen = if kind == "saved run" {
                    WorkflowScreen::saved(workflow::model::Run::demo())
                } else {
                    WorkflowScreen::demo(kind)
                };
                let mut text = TextStore::new(Default::default());
                screen.prepare(size, &mut text);
                if screen.is_saved_run() && matches!(tab, Tab::Plan | Tab::Build) {
                    continue;
                }
                screen.act(Action::Tab(tab), &mut text).unwrap();
                let node = screen.editor.definition.nodes[0].id.clone();
                match open {
                    "selected" => screen.act(Action::Select(node), &mut text).unwrap(),
                    "details" => {
                        screen.act(Action::Select(node), &mut text).unwrap();
                        screen.act(Action::Details, &mut text).unwrap();
                    }
                    "preview" => screen
                        .act(
                            Action::PreviewText("PR本文".into(), "本文".repeat(400)),
                            &mut text,
                        )
                        .unwrap(),
                    _ => {}
                }
                let mut changed = 0;
                while screen.prepare(size, &mut text) {
                    changed += 1;
                    assert!(changed < 5, "{kind} {tab:?} {open} {size:?} never settles");
                }
                assert!(
                    !screen.tree.wants_animation_frame(),
                    "{kind} {tab:?} {open} {size:?} keeps animating"
                );
                assert!(
                    !screen.prepare(size, &mut text),
                    "{kind} {tab:?} {open} {size:?}"
                );
            }
        }
    }
}

#[test]
fn cards_keep_their_full_layout_at_every_text_scale() {
    for text_scale in [1.0, 1.15, 1.3, 1.5] {
        let layout = canvas::card_layout(0.9, text_scale, false);
        assert!(!layout.overview, "{text_scale}");
        assert!(layout.detail_size >= 12.0 * text_scale);
        let editing = canvas::card_layout(0.9, text_scale, true);
        assert!(!editing.overview, "{text_scale}");
        let overview = canvas::card_layout(0.5, text_scale, true);
        assert!(overview.overview);
        assert!(
            overview.pad_x >= style::MIN_CONNECTION_TARGET / 2.0 + 4.0,
            "text clears the input port"
        );
    }
}

#[test]
fn connections_tell_handed_over_from_pending_by_shape_in_both_appearances() {
    let (screen, _) = prepared("failed");
    let run = screen.view.run.as_ref().unwrap();
    let wires = canvas::wires(&run.definition, Some(run), 800.0);
    let strokes: Vec<_> = run
        .definition
        .edges
        .iter()
        .zip(&wires)
        .map(|(edge, wire)| (edge.from.as_str(), edge.to.as_str(), wire.stroke))
        .collect();
    assert!(strokes.contains(&("task", "plan", canvas::Stroke::Solid)));
    assert!(strokes.contains(&("verify", "approval", canvas::Stroke::Dotted)));
    assert!(strokes.contains(&("implement", "approval", canvas::Stroke::Dashed)));
    let editing = canvas::wires(&run.definition, None, 800.0);
    assert!(
        editing
            .iter()
            .all(|wire| wire.stroke != canvas::Stroke::Dotted)
    );
    for appearance in [
        noa_gpui_core::Appearance::Light,
        noa_gpui_core::Appearance::Dark,
    ] {
        let theme = noa_gpui_core::Theme::for_appearance(appearance);
        let ink = noa_gpui_core::theme::over(theme.muted, theme.background);
        let ratio = noa_gpui_core::theme::contrast(ink, theme.background);
        assert!(
            ratio >= noa_gpui_core::theme::MARK_CONTRAST,
            "{appearance:?}: {ratio:.2}"
        );
    }
}

fn action_id(screen: &WorkflowScreen, wanted: impl Fn(&Action) -> bool) -> Option<WidgetId> {
    screen
        .actions
        .iter()
        .find(|(_, action)| wanted(action))
        .map(|(id, _)| *id)
}

#[test]
fn the_approval_offers_a_named_way_not_to_approve_behind_a_confirmation() {
    let (mut screen, mut text) = prepared("approval");
    let decline = action_id(&screen, |a| matches!(a, Action::Decline)).unwrap();
    let (_, decision) = screen.decision_dock.unwrap();
    assert!(descends(&screen, decline, decision));
    let button = screen.tree.get::<Button>(decline).unwrap();
    assert!(button.label().contains("承認せず"));
    assert!(button.key_equivalent().is_none());
    let before = screen.view.run.clone();
    screen.act(Action::Decline, &mut text).unwrap();
    let stop = action_id(&screen, |a| matches!(a, Action::ConfirmCancel)).unwrap();
    let stop = screen.tree.get::<Button>(stop).unwrap();
    assert!(stop.key_equivalent().is_none() && !stop.is_selected());
    let keep = action_id(&screen, |a| matches!(a, Action::KeepRunning)).unwrap();
    assert_eq!(screen.tree.focused(), Some(keep));
    screen.act(Action::KeepRunning, &mut text).unwrap();
    assert_eq!(screen.view.run, before);
    let decline = action_id(&screen, |a| matches!(a, Action::Decline)).unwrap();
    assert_eq!(screen.tree.focused(), Some(decline));
}

#[test]
fn a_refused_decision_is_not_filled_and_says_why_beside_it() {
    let (screen, _) = prepared("approval");
    let approve = action_id(&screen, |a| matches!(a, Action::Approve(..))).unwrap();
    assert!(!screen.tree.is_enabled(approve));
    assert!(
        screen
            .tree
            .get::<Button>(approve)
            .unwrap()
            .key_equivalent()
            .is_none()
    );
    let (_, decision) = screen.decision_dock.unwrap();
    assert!(
        label_texts(&screen, decision)
            .iter()
            .any(|text| text == "デモでは承認・PR作成を行いません。")
    );
}

#[test]
fn the_stage_shown_for_the_person_is_selected_on_the_canvas_too() {
    let (screen, _) = prepared("saved");
    assert_eq!(screen.selected_run.as_deref(), Some("approval"));
    let card = screen
        .canvas
        .as_ref()
        .unwrap()
        .cards
        .iter()
        .find(|card| card.id == "approval")
        .unwrap()
        .widget;
    let card = screen
        .tree
        .get::<noa_gpui_core::widgets::Pressable>(card)
        .unwrap();
    assert!(card.label_text().ends_with("選択中"));
}

#[test]
fn review_and_verification_come_before_what_will_be_published() {
    let (screen, _) = prepared("approval");
    fn in_order(screen: &WorkflowScreen, id: WidgetId, texts: &mut Vec<String>) {
        if let Some(label) = screen.tree.get::<Label>(id) {
            texts.push(label.text().to_string());
        }
        for &child in screen.tree.children(id) {
            in_order(screen, child, texts);
        }
    }
    let mut texts = Vec::new();
    in_order(&screen, screen.inspector.unwrap(), &mut texts);
    let at = |wanted: &str| texts.iter().position(|text| text == wanted);
    let publication = at("公開内容").unwrap();
    for stage in ["実装", "レビュー", "検証"] {
        assert!(at(stage).unwrap() < publication, "{stage}: {texts:?}");
    }
}

#[test]
fn a_narrow_canvas_keeps_the_waiting_decision_one_click_away() {
    let size = Size::new(720.0, 640.0);
    for (kind, node) in [("approval", "approval"), ("failed", "verify")] {
        let mut screen = WorkflowScreen::demo(kind);
        let mut text = TextStore::new(Default::default());
        screen.prepare(size, &mut text);
        assert!(screen.narrow && !screen.detail_only);
        let open = screen
            .actions
            .iter()
            .find(|(id, a)| {
                matches!(a, Action::Select(selected) if selected == node)
                    && screen.tree.get::<Button>(*id).is_some()
            })
            .map(|(id, _)| *id)
            .unwrap_or_else(|| panic!("{kind}: no way to the decision"));
        let bounds = screen.bounds(open).unwrap();
        assert!(
            bounds.y >= 0.0 && bounds.y + bounds.height <= size.height,
            "{kind}: {bounds:?}"
        );
        click(
            &mut screen,
            &mut text,
            Point::new(bounds.x + 4.0, bounds.y + bounds.height / 2.0),
        );
        screen.prepare(size, &mut text);
        assert!(screen.detail_only, "{kind}");
        let decision = action_id(&screen, |a| {
            matches!(a, Action::Approve(..) | Action::Retry(_))
        })
        .unwrap();
        let decision = screen.bounds(decision).unwrap();
        assert!(
            decision.y + decision.height <= size.height,
            "{kind}: {decision:?}"
        );
    }
}

#[test]
fn a_narrow_window_switches_panes_beside_the_view_tabs() {
    let size = Size::new(720.0, 640.0);
    let mut screen = WorkflowScreen::demo("editor");
    let mut text = TextStore::new(Default::default());
    screen.prepare(size, &mut text);
    let tabs = screen.bounds(screen.views.unwrap()).unwrap();
    let panes = screen.bounds(screen.pane_switch.unwrap()).unwrap();
    assert!((tabs.y + tabs.height / 2.0 - panes.y - panes.height / 2.0).abs() < 2.0);
    assert!(panes.x + panes.width <= size.width);
    assert!(!screen.tree.is_hidden(screen.header.band.title));
    click(
        &mut screen,
        &mut text,
        Point::new(panes.x + panes.width - 8.0, panes.y + panes.height / 2.0),
    );
    screen.prepare(size, &mut text);
    assert!(screen.detail_only);
    screen.prepare(Size::new(1280.0, 800.0), &mut text);
    assert!(!screen.narrow && screen.pane_switch.is_none());
}

#[test]
fn opening_a_waiting_stage_from_the_narrow_canvas_moves_focus_into_its_detail() {
    let size = Size::new(720.0, 640.0);
    let (mut screen, mut text) = prepared("approval");
    screen.prepare(size, &mut text);
    screen
        .act(Action::Select("approval".into()), &mut text)
        .unwrap();
    screen.prepare(size, &mut text);
    let focused = screen.tree.focused().expect("focus moved into the detail");
    let pane = screen.tree.parent(screen.inspector.unwrap()).unwrap();
    let pane = screen.tree.parent(pane).unwrap();
    assert!(descends(&screen, focused, pane));
}

#[test]
fn flow_settings_leave_no_stage_drawn_as_selected() {
    let (mut screen, mut text) = prepared("editor");
    screen.act(Action::Settings, &mut text).unwrap();
    for card in &screen.canvas.as_ref().unwrap().cards {
        let card = screen
            .tree
            .get::<noa_gpui_core::widgets::Pressable>(card.widget)
            .unwrap();
        assert!(
            !card.label_text().ends_with("選択中"),
            "{}",
            card.label_text()
        );
    }
}

fn press(screen: &mut WorkflowScreen, text: &mut TextStore, keys: &[Key]) {
    for key in keys {
        screen.dispatch(
            Event::KeyDown {
                key: *key,
                modifiers: Modifiers::default(),
            },
            text,
        );
    }
}

#[test]
fn switching_panes_from_the_keyboard_keeps_focus_on_the_switch() {
    let size = Size::new(720.0, 640.0);
    let (mut screen, mut text) = prepared("approval");
    screen.prepare(size, &mut text);
    assert!(screen.narrow && !screen.detail_only);
    screen.tree.set_focus(screen.pane_switch);
    press(&mut screen, &mut text, &[Key::ArrowRight, Key::Space]);
    screen.prepare(size, &mut text);
    assert!(screen.detail_only);
    assert!(screen.pane_switch.is_some());
    assert_eq!(screen.tree.focused(), screen.pane_switch);
    press(&mut screen, &mut text, &[Key::ArrowLeft, Key::Space]);
    screen.prepare(size, &mut text);
    assert!(!screen.detail_only);
    assert_eq!(screen.tree.focused(), screen.pane_switch);
}

#[test]
fn choosing_a_zoom_keeps_focus_on_the_zoom_control() {
    let narrow = Size::new(720.0, 640.0);
    let (mut screen, mut text) = prepared("approval");
    screen.prepare(narrow, &mut text);
    let menu = screen.menus[0].0;
    screen.tree.set_focus(Some(menu));
    let before = screen.zoom;
    press(
        &mut screen,
        &mut text,
        &[Key::Space, Key::ArrowDown, Key::ArrowDown, Key::Enter],
    );
    screen.prepare(narrow, &mut text);
    assert_ne!(screen.zoom, before, "a zoom was chosen");
    let menu = screen.menus[0].0;
    assert_eq!(screen.tree.focused(), Some(menu));

    let wide = Size::new(1280.0, 800.0);
    let (mut screen, mut text) = prepared("approval");
    screen.prepare(wide, &mut text);
    let larger = action_id(&screen, |a| *a == Action::Zoom(0.1)).unwrap();
    screen.tree.set_focus(Some(larger));
    press(&mut screen, &mut text, &[Key::Space]);
    screen.prepare(wide, &mut text);
    assert!((screen.zoom - 1.0).abs() < 0.001);
    let larger = action_id(&screen, |a| *a == Action::Zoom(0.1)).unwrap();
    assert_eq!(screen.tree.focused(), Some(larger));
}

fn asks_to_stop(screen: &WorkflowScreen) -> bool {
    action_id(screen, |a| matches!(a, Action::ConfirmCancel)).is_some()
}

#[test]
fn moving_to_another_stage_or_pane_drops_the_stop_confirmation() {
    let narrow = Size::new(720.0, 640.0);
    let (mut screen, mut text) = prepared("approval");
    screen.prepare(narrow, &mut text);
    screen.act(Action::Cancel, &mut text).unwrap();
    screen.prepare(narrow, &mut text);
    assert!(asks_to_stop(&screen) && screen.detail_only);
    // Back to the canvas, then the strip's way to the waiting approval: the
    // button goes where it says, not to the confirmation left behind.
    screen.act(Action::Details, &mut text).unwrap();
    screen.prepare(narrow, &mut text);
    assert!(!screen.confirm_cancel);
    screen
        .act(Action::Select("approval".into()), &mut text)
        .unwrap();
    screen.prepare(narrow, &mut text);
    assert!(!asks_to_stop(&screen));
    assert!(action_id(&screen, |a| matches!(a, Action::Approve(..))).is_some());

    let wide = Size::new(1280.0, 800.0);
    let (mut screen, mut text) = prepared("approval");
    screen.prepare(wide, &mut text);
    screen.act(Action::Cancel, &mut text).unwrap();
    assert!(asks_to_stop(&screen));
    screen
        .act(Action::Select("review".into()), &mut text)
        .unwrap();
    assert!(!asks_to_stop(&screen));
    assert_eq!(screen.selected_run.as_deref(), Some("review"));
}

#[test]
fn the_stop_confirmation_goes_once_the_run_ends_or_is_already_stopping() {
    for change in ["stopping", "canceled", "succeeded", "replaced"] {
        let (mut screen, mut text) = prepared("approval");
        screen.act(Action::Cancel, &mut text).unwrap();
        assert!(asks_to_stop(&screen));
        let mut view = screen.view.clone();
        let run = view.run.as_mut().unwrap();
        match change {
            "stopping" => run.cancel_requested = true,
            "canceled" => run.state = NodeState::Canceled,
            "succeeded" => run.state = NodeState::Succeeded,
            "replaced" => run.id = "another-run".into(),
            _ => unreachable!(),
        }
        screen.receive(view, &mut text);
        assert!(!asks_to_stop(&screen), "{change}");
    }
}

/// Opens the stop confirmation the way a person does and presses Return.
fn return_while_asking_to_stop(screen: &mut WorkflowScreen, text: &mut TextStore, size: Size) {
    screen.prepare(size, text);
    let stop = action_id(screen, |a| matches!(a, Action::Cancel)).unwrap();
    screen.tree.set_focus(Some(stop));
    press(screen, text, &[Key::Space]);
    screen.prepare(size, text);
    assert!(asks_to_stop(screen));
    let keep = action_id(screen, |a| matches!(a, Action::KeepRunning)).unwrap();
    assert_eq!(screen.tree.focused(), Some(keep), "the cancel has focus");
    for (id, _) in &screen.actions {
        if let Some(button) = screen.tree.get::<Button>(*id) {
            assert!(
                button.key_equivalent().is_none(),
                "{} answers a key while the confirmation asks",
                button.label()
            );
        }
    }
    press(screen, text, &[Key::Enter]);
    screen.prepare(size, text);
    assert!(screen.sent.is_empty(), "{:?}", screen.sent);
    assert!(screen.problem.is_none());
}

#[test]
fn return_sends_nothing_while_the_stop_confirmation_asks() {
    for size in [Size::new(1280.0, 800.0), Size::new(720.0, 640.0)] {
        let (mut screen, mut text) = prepared("approval");
        return_while_asking_to_stop(&mut screen, &mut text, size);
        // Space on the focused cancel is what answers; it stops nothing.
        let keep = action_id(&screen, |a| matches!(a, Action::KeepRunning));
        if keep.is_some() {
            screen.tree.set_focus(keep);
            press(&mut screen, &mut text, &[Key::Space]);
        }
        assert!(!screen.confirm_cancel);
        assert!(screen.sent.is_empty(), "{:?}", screen.sent);
        let stop = action_id(&screen, |a| matches!(a, Action::Cancel)).unwrap();
        assert_eq!(screen.tree.focused(), Some(stop), "{size:?}");
    }

    // With an answer drafted for a waiting question.
    let (mut screen, mut text) = question_screen();
    let field = answer_field(&screen);
    screen.tree.set_focus(Some(field));
    screen.dispatch(Event::Text("送らない下書き".into()), &mut text);
    return_while_asking_to_stop(&mut screen, &mut text, Size::new(1280.0, 800.0));
    screen.act(Action::KeepRunning, &mut text).unwrap();
    assert_eq!(
        screen
            .tree
            .get::<TextArea>(answer_field(&screen))
            .unwrap()
            .text(),
        "送らない下書き"
    );

    // While the run is paused, with 再開 in the toolbar.
    let (mut screen, mut text) = prepared("approval");
    let run = screen.view.run.as_mut().unwrap();
    run.state = NodeState::Paused;
    run.pause_requested = true;
    screen.build_body(&mut text);
    assert!(action_id(&screen, |a| matches!(a, Action::Resume)).is_some());
    return_while_asking_to_stop(&mut screen, &mut text, Size::new(1280.0, 800.0));
}

#[test]
fn a_detail_built_after_typing_offers_only_decisions_that_can_be_taken() {
    let (mut screen, mut text) = question_screen();
    let answer =
        |screen: &WorkflowScreen| action_id(screen, |a| matches!(a, Action::Answer(_))).unwrap();
    assert!(
        !screen.tree.is_enabled(answer(&screen)),
        "a demo never answers"
    );
    let field = answer_field(&screen);
    screen.tree.set_focus(Some(field));
    screen.dispatch(Event::Text("入力中".into()), &mut text);
    let mut view = screen.view.clone();
    view.run.as_mut().unwrap().updated_at += 1;
    screen.receive(view, &mut text);
    assert!(screen.deferred_inspector, "the detail waits for the typing");
    screen.tree.set_focus(None);
    screen.prepare(Size::new(1280.0, 860.0), &mut text);
    assert!(!screen.deferred_inspector);
    assert!(!screen.tree.is_enabled(answer(&screen)));
}

/// Every text a person reads in the window: labels, tags and button titles.
fn shown_words(screen: &WorkflowScreen) -> Vec<String> {
    let mut words = label_texts(screen, screen.tree.root().unwrap());
    let mut stack = vec![screen.tree.root().unwrap()];
    while let Some(id) = stack.pop() {
        if let Some(button) = screen.tree.get::<Button>(id) {
            words.push(button.label().to_string());
        }
        if let Some(tag) = screen.tree.get::<Tag>(id) {
            words.push(tag.text().to_string());
        }
        stack.extend(screen.tree.children(id).iter().copied());
    }
    words
}

#[test]
fn a_canceled_and_a_failed_run_are_each_named_with_one_word() {
    // 中断 is the state of a canceled run (and 一時停止 a paused one): asking
    // to cancel, refusing after it and its history all say 中断.
    let (mut screen, mut text) = prepared("approval");
    screen.act(Action::Cancel, &mut text).unwrap();
    let mut words = shown_words(&screen);
    screen.act(Action::KeepRunning, &mut text).unwrap();
    screen.view.run.as_mut().unwrap().cancel_requested = true;
    screen.build_body(&mut text);
    words.extend(shown_words(&screen));
    screen.act(Action::Tab(Tab::History), &mut text).unwrap();
    words.extend(shown_words(&screen));
    assert!(words.iter().any(|w| w.contains("中断")));
    for word in &words {
        assert!(!word.replace("一時停止", "").contains("停止"), "{word}");
    }
    // A failed stage is 問題あり wherever the window names it.
    let (mut screen, mut text) = prepared("failed");
    screen.prepare(Size::new(720.0, 640.0), &mut text);
    let mut words = shown_words(&screen);
    screen.act(Action::Tab(Tab::History), &mut text).unwrap();
    words.extend(shown_words(&screen));
    assert!(words.iter().any(|w| w.contains("問題")));
    assert!(!words.iter().any(|w| w.contains("失敗")), "{words:?}");
}

/// Switches the window to the other appearance, as the system would.
fn flip_appearance(screen: &mut WorkflowScreen) {
    use noa_gpui_core::Appearance;
    let next = match screen.tree.theme().appearance {
        Appearance::Light => Appearance::Dark,
        Appearance::Dark => Appearance::Light,
    };
    let theme = screen.tree.theme().clone().with_appearance(next);
    screen.tree.set_theme(theme);
}

#[test]
fn a_change_of_appearance_redraws_fixed_colours_and_keeps_the_person_s_place() {
    let size = Size::new(1280.0, 800.0);
    let (mut screen, mut text) = prepared("approval");
    screen
        .act(Action::Select("approval".into()), &mut text)
        .unwrap();
    screen.prepare(size, &mut text);
    let scroll = screen.tree.parent(screen.inspector.unwrap()).unwrap();
    screen.tree.update::<ScrollView, _>(scroll, |s, cx| {
        s.set_scroll_position(cx, Point::new(0.0, 80.0))
    });
    screen.prepare(size, &mut text);
    let scrolled = screen
        .tree
        .get::<ScrollView>(scroll)
        .unwrap()
        .scroll_position();
    assert!(scrolled.y > 0.0);
    let decline = action_id(&screen, |a| matches!(a, Action::Decline)).unwrap();
    screen.tree.set_focus(Some(decline));
    let ink = |screen: &WorkflowScreen, id| screen.tree.computed_style(id).unwrap().color.clone();
    let before = ink(&screen, decline);

    flip_appearance(&mut screen);
    screen.prepare(size, &mut text);
    screen.prepare(size, &mut text);

    let critical = crate::chrome::look::tone_ink(screen.tree.theme(), Tone::Critical);
    for wanted in [Action::Decline, Action::Cancel] {
        let id = action_id(&screen, |a| *a == wanted).unwrap();
        assert_eq!(ink(&screen, id), Some(critical.into()));
    }
    assert_ne!(
        ink(
            &screen,
            action_id(&screen, |a| matches!(a, Action::Decline)).unwrap()
        ),
        before
    );
    let decline = action_id(&screen, |a| matches!(a, Action::Decline)).unwrap();
    assert_eq!(screen.tree.focused(), Some(decline));
    assert_eq!(screen.selected_run.as_deref(), Some("approval"));
    let scroll = screen.tree.parent(screen.inspector.unwrap()).unwrap();
    assert_eq!(
        screen
            .tree
            .get::<ScrollView>(scroll)
            .unwrap()
            .scroll_position(),
        scrolled
    );

    // A drafted answer keeps its text, its focus and what was selected in it.
    let (mut screen, mut text) = question_screen();
    let field = answer_field(&screen);
    screen.tree.set_focus(Some(field));
    screen.dispatch(Event::Text("draft answer".into()), &mut text);
    screen
        .tree
        .update::<TextArea, _>(field, |f, cx| f.select(cx, 0..5));
    flip_appearance(&mut screen);
    screen.prepare(size, &mut text);
    let field = answer_field(&screen);
    assert_eq!(screen.tree.focused(), Some(field));
    let area = screen.tree.get::<TextArea>(field).unwrap();
    assert_eq!(area.text(), "draft answer");
    assert_eq!(area.selection(), 0..5);
}
