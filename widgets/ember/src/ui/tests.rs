use super::*;
use ember::client::ClientError;
use ember::model::{NoaStatus, Readiness, RunStatus};
use noa_gpui_core::Modifiers;
use noa_gpui_core::widgets::Button;
use noa_gpui_scene::Rect;

fn prepared(kind: &str) -> (EmberScreen, TextStore) {
    let mut screen = EmberScreen::demo(kind, None);
    let mut text = TextStore::new(Default::default());
    screen.prepare(Size::new(1120.0, 780.0), &mut text);
    (screen, text)
}

/// Optional fixture renders for a review; normal test runs write no images.
fn visual_snapshot(screen: &mut EmberScreen, text: &mut TextStore, name: &str, size: Size) {
    let Some(directory) = std::env::var_os("EMBER_UI_SNAPSHOT_DIR") else {
        return;
    };
    let directory = std::path::PathBuf::from(directory);
    std::fs::create_dir_all(&directory).unwrap();
    let mut renderer = noa_gpui_platform::Headless::software();
    renderer
        .render_screen(screen, text, (size.width as u32, size.height as u32), 2.0)
        .unwrap()
        .save_png(directory.join(format!(
            "{name}-{}x{}.png",
            size.width as u32, size.height as u32
        )))
        .unwrap();
}

#[test]
fn welcome_snapshot_draws_the_uploaded_avatar_at_both_sizes() {
    use noa_gpui_platform::Headless;
    use noa_gpui_scene::DrawCommand;

    let mut renderer = Headless::software();
    let avatar =
        Avatar::upload(|width, height, rgba| Some(renderer.create_image(width, height, rgba)))
            .unwrap();
    let mut screen = EmberScreen::demo("welcome", Some(avatar));
    let mut text = TextStore::new(Default::default());
    let snapshot = renderer
        .render_screen(&mut screen, &mut text, (720, 640), 2.0)
        .unwrap();
    let mut heights = Vec::new();
    for command in screen.display_list().commands() {
        if let DrawCommand::Image { rect, image } = command {
            assert_eq!(*image, avatar.image);
            heights.push(rect.height);
            let x = (2.0 * rect.x + rect.width) as u32;
            let y = (2.0 * rect.y + rect.height) as u32;
            assert_ne!(snapshot.pixel(x, y), snapshot.pixel(0, 0));
        }
    }
    assert_eq!(heights, [44.0, 52.0]);
}

fn bounds(screen: &EmberScreen, id: WidgetId) -> Rect {
    let origin = screen.tree.window_origin(id).unwrap();
    let layout = screen.tree.layout(id).unwrap();
    Rect::new(origin.x, origin.y, layout.rect.width, layout.rect.height)
}

#[test]
fn incoming_results_and_window_resizing_preserve_draft_selection_and_ime() {
    let (mut screen, mut text) = prepared("conversation");
    let input = screen.ids.composer;
    screen.set_area(input, "書きかけの相談\n次の行".into());
    screen.tree.set_focus(Some(input));
    screen
        .tree
        .update::<TextArea, _>(input, |area, cx| area.select(cx, 0..6));
    screen.dispatch(
        Event::Composition {
            text: "へんかん".into(),
            cursor: Some((0, 12)),
        },
        &mut text,
    );
    let before = screen.tree.get::<TextArea>(input).unwrap().selection();
    let mut view = screen.view.clone();
    view.state.revision += 1;
    view.state.runs[2].status = RunStatus::Completed;
    screen.receive(Update::View(view));
    screen.prepare(Size::new(720.0, 640.0), &mut text);
    let area = screen.tree.get::<TextArea>(input).unwrap();
    assert_eq!(area.text(), "書きかけの相談\n次の行");
    assert_eq!(area.selection(), before);
    assert_eq!(area.composition(), "へんかん");
    assert_eq!(screen.tree.focused(), Some(input));
    assert_eq!(screen.ids.composer, input);
    screen.dispatch(
        Event::KeyDown {
            key: Key::Enter,
            modifiers: Modifiers {
                command: true,
                ..Default::default()
            },
        },
        &mut text,
    );
    assert!(screen.pending.is_none(), "IME confirmation is not a send");
    assert_eq!(screen.area(input), "書きかけの相談\n次の行");
}

#[test]
fn page_switches_keep_each_editor_in_the_same_tree() {
    let (mut screen, mut text) = prepared("conversation");
    let ids = [
        screen.ids.composer,
        screen.ids.objective,
        screen.ids.memory_text,
        screen.ids.project_path,
    ];
    screen.set_area(ids[0], "相談の下書き".into());
    screen.set_area(ids[1], "依頼の下書き".into());
    screen.set_area(ids[2], "記憶の下書き".into());
    for page in Page::ALL {
        screen.act(Action::Page(page), &mut text).unwrap();
        screen.prepare(Size::new(720.0, 640.0), &mut text);
    }
    assert!(ids.iter().all(|id| screen.tree.contains(*id)));
    assert_eq!(screen.area(ids[0]), "相談の下書き");
    assert_eq!(screen.area(ids[1]), "依頼の下書き");
    assert_eq!(screen.area(ids[2]), "記憶の下書き");
}

#[test]
fn sharing_is_explicit_and_cannot_cross_a_changed_scope() {
    let (mut screen, mut text) = prepared("conversation");
    let scope = screen.scope.clone();
    let attachment = Attachment {
        path: "/workspace/Noa/design.md".into(),
        text: "選択した資料".into(),
        bytes: 18,
        ..Default::default()
    };
    screen.preview_pending = Some(PendingPreview {
        id: "shared-preview-1".into(),
        scope: scope.clone(),
        page: screen.page,
        run_id: None,
        invalidated: false,
    });
    screen.receive(Update::Attachment {
        request_id: "shared-preview-1".into(),
        scope: scope.clone(),
        result: Ok(attachment.clone()),
    });
    assert!(screen.attachments.is_empty(), "previewing is not sharing");
    assert!(matches!(screen.preview, Some(Preview::Attachment { .. })));
    screen.act(Action::SharePreview, &mut text).unwrap();
    assert_eq!(
        screen.attachment_paths(),
        std::slice::from_ref(&attachment.path)
    );
    screen.attachments.clear();
    screen.preview_pending = Some(PendingPreview {
        id: "shared-preview-2".into(),
        scope: scope.clone(),
        page: screen.page,
        run_id: None,
        invalidated: false,
    });
    screen.receive(Update::Attachment {
        request_id: "shared-preview-2".into(),
        scope,
        result: Ok(attachment),
    });
    screen.scope = Scope::Global;
    assert!(screen.act(Action::SharePreview, &mut text).is_err());
    assert!(screen.attachments.is_empty());
}

fn pending_draft(screen: &mut EmberScreen, id: &str, draft: &str) {
    screen.set_area(screen.ids.composer, draft.into());
    screen.pending = Some(Pending {
        id: id.into(),
        command: Command::Send {
            text: draft.into(),
            scope: screen.scope.clone(),
            attachments: vec![],
        },
        completion: Completion::Composer(draft.into(), vec![]),
        in_flight: true,
    });
}

#[test]
fn uncertain_receipts_keep_the_same_id_and_rejections_leave_the_input_editable() {
    let (mut screen, _text) = prepared("conversation");
    pending_draft(&mut screen, "request-1", "依頼したいこと");
    screen.receive(Update::Command {
        request_id: "request-1".into(),
        result: Err(ClientError {
            message: "応答を確認できません".into(),
            outcome_unknown: true,
        }),
    });
    let pending = screen.pending.as_ref().unwrap();
    assert_eq!(pending.id, "request-1");
    assert!(!pending.in_flight);
    assert_eq!(screen.area(screen.ids.composer), "依頼したいこと");
    screen.receive(Update::Command {
        request_id: "request-1".into(),
        result: Err(ClientError {
            message: "入力を確認してください".into(),
            outcome_unknown: false,
        }),
    });
    assert!(screen.pending.is_none());
    assert_eq!(screen.area(screen.ids.composer), "依頼したいこと");
}

#[test]
fn an_acceptance_does_not_discard_text_typed_after_sending() {
    let (mut screen, _text) = prepared("conversation");
    pending_draft(&mut screen, "request-2", "送信済みの文章");
    screen.set_area(screen.ids.composer, "次の相談を書いている".into());
    screen.receive(Update::Command {
        request_id: "request-2".into(),
        result: Ok(screen.view.clone()),
    });
    assert!(screen.pending.is_none());
    assert_eq!(screen.area(screen.ids.composer), "次の相談を書いている");
}

#[test]
fn remembering_a_message_preserves_its_project_and_requires_a_separate_save() {
    let (mut screen, mut text) = prepared("conversation");
    screen.scope = Scope::Global;
    let count = screen.view.state.memories.len();
    screen
        .act(Action::Remember("message-demo-user".into()), &mut text)
        .unwrap();
    assert_eq!(screen.page, Page::Memory);
    assert_eq!(screen.memory_scope, crate::demo::scope());
    assert_eq!(screen.view.state.memories.len(), count);
    assert!(screen.pending.is_none());
    assert!(
        screen.act(Action::SaveMemory, &mut text).is_err(),
        "the demo never persists"
    );
}

fn pick_agent(screen: &mut EmberScreen, agent: AgentKind) {
    let mut text = TextStore::new(Default::default());
    screen.act(Action::PickAgent(agent), &mut text).unwrap();
}

#[test]
fn a_saved_agent_is_shown_and_the_readiness_guidance_replaces_key_text() {
    let (mut screen, _text) = prepared("settings");
    let mut view = screen.view.clone();
    view.state.settings.agent = AgentKind::Codex;
    view.readiness = Readiness {
        noa: NoaStatus::ServerOff,
        detail: None,
        agents: None,
    };
    screen.demo = false;
    screen.receive(Update::View(view));
    assert_eq!(screen.picked_agent(), AgentKind::Codex);
    let shown = labels_below(&screen, screen.ids.backend_notice);
    assert!(shown.contains("server-enable = true"), "{shown}");
    let settings = labels_below(&screen, screen.ids.pages[Page::Settings.index()]);
    assert!(!settings.contains("キーチェーン"), "{settings}");
    assert!(!settings.contains("OPENAI_API_KEY"), "{settings}");
}

#[test]
fn editing_settings_survives_a_service_snapshot() {
    let (mut screen, _text) = prepared("settings");
    pick_agent(&mut screen, AgentKind::Codex);
    screen.settings_dirty = true;
    let mut view = screen.view.clone();
    view.state.settings.agent = AgentKind::Claude;
    screen.receive(Update::View(view));
    assert_eq!(screen.picked_agent(), AgentKind::Codex);
}

#[test]
fn a_settings_receipt_preserves_edits_made_while_waiting() {
    let (mut screen, _text) = prepared("settings");
    let saved = screen.view.state.settings.clone();
    screen.pending = Some(Pending {
        id: "settings-1".into(),
        command: Command::UpdateSettings {
            settings: saved.clone(),
        },
        completion: Completion::Settings(saved),
        in_flight: true,
    });
    pick_agent(&mut screen, AgentKind::Codex);
    screen.settings_dirty = true;
    screen.receive(Update::Command {
        request_id: "settings-1".into(),
        result: Ok(screen.view.clone()),
    });
    assert!(screen.settings_dirty);
    assert_eq!(screen.picked_agent(), AgentKind::Codex);
}

#[test]
fn the_startup_project_does_not_override_a_scope_already_chosen() {
    let (mut screen, _text) = prepared("conversation");
    screen.scope = Scope::Global;
    screen.scope_chosen = true;
    screen.receive(Update::Project {
        initial: true,
        result: Ok(crate::demo::scope()),
    });
    assert_eq!(screen.scope, Scope::Global);
    assert_eq!(screen.project, Some(crate::demo::scope()));
    screen.receive(Update::Project {
        initial: false,
        result: Ok(crate::demo::scope()),
    });
    assert_eq!(screen.scope, crate::demo::scope());
}

#[test]
fn a_memory_receipt_does_not_discard_a_new_scope_or_an_edited_draft() {
    let (mut screen, _text) = prepared("memory");
    let memory = screen.view.state.memories[1].clone();
    screen.edit_memory(memory.clone());
    screen.pending = Some(Pending {
        id: "memory-1".into(),
        command: Command::SaveMemory {
            id: Some(memory.id.clone()),
            expected_revision: Some(memory.revision),
            scope: memory.scope.clone(),
            text: memory.text.clone(),
        },
        completion: Completion::Memory {
            id: Some(memory.id.clone()),
            scope: memory.scope,
            text: memory.text,
        },
        in_flight: true,
    });
    screen.set_area(screen.ids.memory_text, "保存待ちの間に修正した文章".into());
    let mut view = screen.view.clone();
    view.state.memories[1].revision += 1;
    screen.receive(Update::Command {
        request_id: "memory-1".into(),
        result: Ok(view),
    });
    assert_eq!(
        screen.area(screen.ids.memory_text),
        "保存待ちの間に修正した文章"
    );
    assert_eq!(screen.memory_edit.as_deref(), Some(memory.id.as_str()));
    assert_eq!(screen.memory_revision, Some(memory.revision + 1));
}

#[test]
fn all_editors_fit_the_minimum_width_without_rebuilding() {
    let (mut screen, mut text) = prepared("conversation");
    for (page, id) in [
        (Page::Conversation, screen.ids.composer),
        (Page::Requests, screen.ids.objective),
        (Page::Memory, screen.ids.memory_text),
        (Page::Settings, screen.ids.project_path),
    ] {
        screen.act(Action::Page(page), &mut text).unwrap();
        if page == Page::Requests {
            screen.act(Action::NewRequest, &mut text).unwrap();
        }
        for size in [Size::new(720.0, 640.0), Size::new(1120.0, 780.0)] {
            screen.prepare(size, &mut text);
            let bounds = bounds(&screen, id);
            assert!(
                bounds.x >= -1.0
                    && bounds.width > 200.0
                    && bounds.x + bounds.width <= size.width + 1.0,
                "{page:?}: {bounds:?} in {size:?}"
            );
        }
    }
}

#[test]
fn a_long_project_path_cannot_push_the_composer_out_of_the_window() {
    let (mut screen, mut text) = prepared("conversation");
    let scope = Scope::Project {
        root: format!("/workspace/{}/project", "nested/".repeat(180)),
    };
    screen.scope = scope.clone();
    screen.project = Some(scope.clone());
    screen.memory_scope = scope;
    for (page, id) in [
        (Page::Conversation, screen.ids.composer),
        (Page::Memory, screen.ids.memory_text),
    ] {
        screen.act(Action::Page(page), &mut text).unwrap();
        screen.prepare(Size::new(720.0, 640.0), &mut text);
        let rect = bounds(&screen, id);
        assert!(
            rect.y >= 0.0 && rect.y + rect.height <= 640.0,
            "{page:?}: {rect:?}"
        );
    }
}

#[test]
fn offline_modes_have_no_execution_channel() {
    for kind in crate::demo::KINDS {
        let (mut screen, mut text) = prepared(kind);
        assert!(screen.feed.is_none());
        screen.set_area(screen.ids.composer, "送信しない".into());
        screen.set_area(screen.ids.objective, "実行しない".into());
        screen.set_field(screen.ids.attachment_path, "/not/read/by/the/demo".into());
        for action in [
            Action::Send,
            Action::Start,
            Action::PreviewFile,
            Action::Reconnect,
            Action::Export,
            Action::PrepareHandoff("run-demo-document".into()),
        ] {
            assert!(screen.act(action, &mut text).is_err());
            assert!(screen.pending.is_none());
        }
    }
}

#[test]
fn control_characters_are_visible_in_received_text() {
    assert_eq!(
        visible("a\u{001b}[31m\u{202e}b\n"),
        "a[U+001B][31m[U+202E]b\n"
    );
}

fn labels_below(screen: &EmberScreen, parent: WidgetId) -> String {
    let mut labels = String::new();
    if let Some(label) = screen.tree.get::<Label>(parent) {
        labels.push_str(label.text());
        labels.push('\n');
    }
    for child in screen.tree.children(parent) {
        labels.push_str(&labels_below(screen, *child));
    }
    labels
}

fn label_with_text(screen: &EmberScreen, parent: WidgetId, value: &str) -> Option<WidgetId> {
    if screen
        .tree
        .get::<Label>(parent)
        .is_some_and(|label| label.text() == value)
    {
        return Some(parent);
    }
    screen
        .tree
        .children(parent)
        .iter()
        .find_map(|child| label_with_text(screen, *child, value))
}

#[test]
fn long_bubbles_stay_in_the_reading_column_above_a_fixed_composer() {
    let (mut screen, mut text) = prepared("conversation");
    let mut view = screen.view.clone();
    view.state.messages[0].content = format!(
        "相談: {}",
        "長いメッセージも読みやすく折り返します。".repeat(20)
    );
    view.state.messages[1].content = format!(
        "回答: {}",
        "長いメッセージも読みやすく折り返します。".repeat(20)
    );
    let user_text = view.state.messages[0].content.clone();
    let assistant_text = view.state.messages[1].content.clone();
    screen.receive(Update::View(view));
    for size in [Size::new(720.0, 640.0), Size::new(1120.0, 780.0)] {
        screen.prepare(size, &mut text);
        let user = bounds(
            &screen,
            label_with_text(&screen, screen.ids.history, &user_text).unwrap(),
        );
        let assistant = bounds(
            &screen,
            label_with_text(&screen, screen.ids.history, &assistant_text).unwrap(),
        );
        for bubble in [user, assistant] {
            assert!(
                bubble.width > 200.0 && bubble.x >= 0.0 && bubble.x + bubble.width <= size.width,
                "{bubble:?} in {size:?}"
            );
        }
        assert!(
            user.x > assistant.x,
            "the user and Ember occupy opposite sides"
        );
        let history = bounds(&screen, screen.ids.history_scroll);
        let composer = bounds(&screen, screen.ids.composer);
        assert!(
            history.height > 100.0,
            "the conversation keeps a usable scroll area"
        );
        assert!(history.y + history.height <= composer.y + 1.0);
        assert!(composer.y + composer.height <= size.height);
    }
}

#[test]
fn the_header_names_ember_and_only_the_tab_marks_the_page() {
    let (mut screen, mut text) = prepared("conversation");
    let composer = screen.ids.composer;
    screen.set_area(composer, "戻ってから続きを書く".into());
    let tab = screen.ids.navigation_buttons[Page::Requests.index()];
    let action = screen
        .actions
        .iter()
        .find(|(id, _)| *id == tab)
        .expect("the activity tab is the way to activity")
        .1
        .clone();
    screen.act(action, &mut text).unwrap();
    assert_eq!(screen.page, Page::Requests);
    let selected: Vec<_> = screen
        .actions
        .iter()
        .filter(|(id, _)| {
            screen
                .tree
                .get::<Button>(*id)
                .is_some_and(|button| button.is_selected())
                && matches!(
                    screen.actions.iter().find(|(a, _)| a == id),
                    Some((_, Action::Page(_)))
                )
        })
        .map(|(id, _)| *id)
        .collect();
    assert_eq!(selected, [tab], "one place says where the person is");
    screen
        .act(Action::Page(Page::Conversation), &mut text)
        .unwrap();
    assert_eq!(screen.ids.composer, composer);
    assert_eq!(screen.area(composer), "戻ってから続きを書く");
    assert!(screen.pending.is_none());
}

#[test]
fn opening_a_running_requests_details_clears_a_previous_completed_filter() {
    let (mut screen, mut text) = prepared("conversation");
    screen.act(Action::Page(Page::Requests), &mut text).unwrap();
    screen
        .act(Action::FilterActivity(ActivityFilter::Completed), &mut text)
        .unwrap();
    screen
        .act(Action::Page(Page::Conversation), &mut text)
        .unwrap();
    let action = screen
        .actions
        .iter()
        .find(|(id, _)| {
            screen
                .tree
                .ancestors(*id)
                .any(|id| id == screen.ids.history)
                && screen
                    .tree
                    .get::<Button>(*id)
                    .is_some_and(|button| button.label() == "依頼の詳細")
        })
        .expect("the conversation provides an entry to request details")
        .1
        .clone();
    screen.act(action, &mut text).unwrap();
    assert_eq!(screen.page, Page::Requests);
    assert_eq!(screen.activity_filter, ActivityFilter::All);
    assert!(
        labels_below(&screen, screen.ids.request_list)
            .contains(&screen.view.state.runs[2].objective)
    );
}

#[test]
fn suggestions_prepare_the_matching_editor_without_submitting_work() {
    for (suggestion, page, kind) in [
        (Suggestion::Conversation, Page::Conversation, None),
        (Suggestion::Document, Page::Requests, Some(0)),
        (Suggestion::Research, Page::Requests, Some(1)),
    ] {
        let (mut screen, mut text) = prepared("conversation");
        let runs = screen.view.state.runs.len();
        screen.act(Action::Suggest(suggestion), &mut text).unwrap();
        assert_eq!(screen.page, page);
        let editor = if page == Page::Conversation {
            screen.ids.composer
        } else {
            screen.ids.objective
        };
        assert!(!screen.area(editor).trim().is_empty());
        assert_eq!(screen.tree.focused(), Some(editor));
        if let Some(kind) = kind {
            assert_eq!(
                screen
                    .tree
                    .get::<PopUpButton>(screen.ids.kind)
                    .unwrap()
                    .selected(),
                kind
            );
        }
        assert!(screen.pending.is_none());
        assert_eq!(screen.view.state.runs.len(), runs);
    }
}

#[test]
fn suggestions_do_not_replace_existing_drafts_or_retarget_their_request_kind() {
    let (mut screen, mut text) = prepared("conversation");
    screen.set_area(screen.ids.composer, "入力中の相談".into());
    screen.set_area(screen.ids.objective, "資料を根拠に比較する依頼".into());
    screen
        .tree
        .update::<PopUpButton, _>(screen.ids.kind, |picker, cx| picker.set_selected(cx, 1));
    for suggestion in [
        Suggestion::Conversation,
        Suggestion::Document,
        Suggestion::Research,
    ] {
        screen.act(Action::Suggest(suggestion), &mut text).unwrap();
        assert_eq!(screen.area(screen.ids.composer), "入力中の相談");
        assert_eq!(
            screen.area(screen.ids.objective),
            "資料を根拠に比較する依頼"
        );
        assert_eq!(
            screen
                .tree
                .get::<PopUpButton>(screen.ids.kind)
                .unwrap()
                .selected(),
            1
        );
        assert!(screen.pending.is_none());
    }
}

#[test]
fn a_suggestion_preserves_uncommitted_ime_text_in_an_empty_editor() {
    for (suggestion, page) in [
        (Suggestion::Conversation, Page::Conversation),
        (Suggestion::Document, Page::Requests),
    ] {
        let (mut screen, mut text) = prepared("conversation");
        screen.act(Action::Page(page), &mut text).unwrap();
        if page == Page::Requests {
            screen.act(Action::NewRequest, &mut text).unwrap();
        }
        screen.prepare(Size::new(720.0, 640.0), &mut text);
        let editor = if page == Page::Conversation {
            screen.ids.composer
        } else {
            screen.ids.objective
        };
        screen.tree.set_focus(Some(editor));
        screen.dispatch(
            Event::Composition {
                text: "へんかん".into(),
                cursor: Some((0, 12)),
            },
            &mut text,
        );
        assert!(screen.area(editor).is_empty());
        screen.act(Action::Suggest(suggestion), &mut text).unwrap();
        let area = screen.tree.get::<TextArea>(editor).unwrap();
        assert!(area.text().is_empty());
        assert_eq!(area.composition(), "へんかん");
        assert_eq!(screen.tree.focused(), Some(editor));
    }
}

#[test]
fn history_applies_its_sixty_message_limit_after_filtering_the_selected_scope() {
    let (mut screen, mut text) = prepared("conversation");
    let mut view = screen.view.clone();
    view.state.messages.clear();
    for index in 0..65 {
        for (prefix, scope) in [
            ("project", screen.scope.clone()),
            ("personal", Scope::Global),
        ] {
            view.state.messages.push(ember::model::Message {
                id: format!("{prefix}-{index}"),
                scope,
                content: format!("history:{prefix}-{index}:end"),
                created_at: 1_795_843_200_000 + index * 1_000,
                ..Default::default()
            });
        }
    }
    screen.receive(Update::View(view));
    screen.prepare(Size::new(720.0, 640.0), &mut text);
    let history = labels_below(&screen, screen.ids.history);
    for index in 0..65 {
        assert_eq!(
            history.contains(&format!("history:project-{index}:end")),
            index >= 5,
            "project message {index}"
        );
        assert!(!history.contains(&format!("history:personal-{index}:end")));
    }
}

#[test]
fn a_scope_without_messages_offers_suggestions_even_if_another_scope_has_history() {
    let (mut screen, mut text) = prepared("conversation");
    screen.scope = Scope::Global;
    screen.refresh_needed = true;
    screen.prepare(Size::new(720.0, 640.0), &mut text);
    for suggestion in [
        Suggestion::Conversation,
        Suggestion::Document,
        Suggestion::Research,
    ] {
        assert!(screen.actions.iter().any(|(id, action)| {
            *action == Action::Suggest(suggestion)
                && screen
                    .tree
                    .ancestors(*id)
                    .any(|id| id == screen.ids.history)
        }));
    }
    let history = labels_below(&screen, screen.ids.history);
    assert!(!history.contains(&screen.view.state.messages[0].content));
}

#[test]
fn activity_filters_combine_status_scope_and_archived_visibility() {
    let (mut screen, mut text) = prepared("requests");
    let statuses = [
        ("queued", RunStatus::Queued),
        ("running", RunStatus::Running),
        ("stopping", RunStatus::CancelRequested),
        ("completed", RunStatus::Completed),
        ("failed", RunStatus::Failed),
        ("uncertain", RunStatus::Uncertain),
        ("canceled", RunStatus::Canceled),
    ];
    let mut view = screen.view.clone();
    view.state.runs = statuses
        .iter()
        .map(|(name, status)| ember::model::Run {
            id: (*name).into(),
            kind: RunKind::Document,
            scope: screen.scope.clone(),
            objective: format!("request:{name}:end"),
            status: *status,
            ..Default::default()
        })
        .collect();
    let mut archived = view.state.runs[3].clone();
    archived.id = "archived".into();
    archived.objective = "request:archived:end".into();
    archived.archived = true;
    view.state.runs.push(archived);
    let mut other_scope = view.state.runs[3].clone();
    other_scope.id = "other-scope".into();
    other_scope.objective = "request:other-scope:end".into();
    other_scope.scope = Scope::Global;
    view.state.runs.push(other_scope);
    screen.receive(Update::View(view));

    for (filter, expected) in [
        (
            ActivityFilter::All,
            vec![
                "queued",
                "running",
                "stopping",
                "completed",
                "failed",
                "uncertain",
                "canceled",
            ],
        ),
        (
            ActivityFilter::Active,
            vec!["queued", "running", "stopping"],
        ),
        (ActivityFilter::Completed, vec!["completed"]),
        (ActivityFilter::NeedsAttention, vec!["failed", "uncertain"]),
    ] {
        screen
            .act(Action::FilterActivity(filter), &mut text)
            .unwrap();
        let labels = labels_below(&screen, screen.ids.request_list);
        for (name, _) in statuses {
            assert_eq!(
                labels.contains(&format!("request:{name}:end")),
                expected.contains(&name),
                "{filter:?}: {name}"
            );
        }
        assert!(!labels.contains("request:archived:end"));
        assert!(!labels.contains("request:other-scope:end"));
    }
    screen
        .act(Action::FilterActivity(ActivityFilter::Completed), &mut text)
        .unwrap();
    screen.act(Action::ShowArchived, &mut text).unwrap();
    let labels = labels_below(&screen, screen.ids.request_list);
    assert!(labels.contains("request:completed:end"));
    assert!(labels.contains("request:archived:end"));
    assert!(!labels.contains("request:other-scope:end"));
}

#[test]
fn failed_conversations_remain_reviewable_after_a_newer_success() {
    let (mut screen, mut text) = prepared("requests");
    let statuses = [
        ("failed", RunStatus::Failed),
        ("uncertain", RunStatus::Uncertain),
        ("queued", RunStatus::Queued),
        ("running", RunStatus::Running),
        ("stopping", RunStatus::CancelRequested),
        ("canceled", RunStatus::Canceled),
        ("newer-success", RunStatus::Completed),
    ];
    let mut view = screen.view.clone();
    view.state.messages.clear();
    view.state.runs = statuses
        .iter()
        .map(|(name, status)| ember::model::Run {
            id: (*name).into(),
            kind: RunKind::Conversation,
            scope: screen.scope.clone(),
            objective: format!("conversation:{name}:end"),
            status: *status,
            error: matches!(status, RunStatus::Failed | RunStatus::Uncertain)
                .then(|| format!("reason:{name}:end")),
            ..Default::default()
        })
        .collect();
    view.focusable_runs = vec!["failed".into()];
    view.state.messages.push(ember::model::Message {
        id: "message-failed".into(),
        scope: screen.scope.clone(),
        run_id: "failed".into(),
        content: "conversation:failed:end".into(),
        ..Default::default()
    });
    screen.receive(Update::View(view));

    for filter in [ActivityFilter::All, ActivityFilter::NeedsAttention] {
        screen
            .act(Action::FilterActivity(filter), &mut text)
            .unwrap();
        let cards = visible_text(&screen, screen.ids.request_list);
        for (name, status) in statuses {
            assert_eq!(
                cards.contains(&format!("conversation:{name}:end")),
                matches!(status, RunStatus::Failed | RunStatus::Uncertain),
                "{filter:?}: {name}: {cards}"
            );
        }
        assert!(cards.contains("reason:failed:end"), "{cards}");
        assert!(cards.contains("reason:uncertain:end"), "{cards}");
        assert!(cards.contains("自動では同じ処理をやり直しません"));
        for (id, expected) in screen.ids.activity_filters.into_iter().zip([
            "すべて 2",
            "進行中 0",
            "完了 0",
            "要確認 2",
        ]) {
            assert_eq!(screen.tree.get::<Button>(id).unwrap().label(), expected);
        }
        let focusable: Vec<_> = screen
            .actions
            .iter()
            .filter(|(id, _)| {
                screen
                    .tree
                    .ancestors(*id)
                    .any(|parent| parent == screen.ids.request_list)
            })
            .filter_map(|(_, action)| match action {
                Action::FocusRun(id) => Some(id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(focusable, ["failed"]);
    }

    let pane = screen
        .actions
        .iter()
        .find(|(_, action)| *action == Action::FocusRun("failed".into()))
        .unwrap()
        .0;
    for size in [Size::new(720.0, 640.0), Size::new(1120.0, 780.0)] {
        screen.tree.set_focus(None);
        screen.tree.set_focus(Some(pane));
        assert_eq!(screen.tree.focused(), Some(pane));
        visual_snapshot(&mut screen, &mut text, "conversation-attention", size);
    }

    let mut view = screen.view.clone();
    view.focusable_runs.clear();
    screen.receive(Update::View(view));
    screen.prepare(Size::new(720.0, 640.0), &mut text);
    assert!(!visible_text(&screen, screen.ids.request_list).contains("ペインを開く"));
    assert!(labels_below(&screen, screen.ids.request_list).contains("reason:failed:end"));
}

#[test]
fn conversation_attention_respects_scope_archive_search_and_empty_states() {
    let (mut screen, mut text) = prepared("requests");
    let mut view = screen.view.clone();
    view.state.messages.clear();
    view.state.runs = ["current", "archived", "other-scope"]
        .map(|name| ember::model::Run {
            id: name.into(),
            kind: RunKind::Conversation,
            scope: if name == "other-scope" {
                Scope::Global
            } else {
                screen.scope.clone()
            },
            objective: format!("conversation:{name}:end"),
            status: RunStatus::Uncertain,
            error: Some(format!("reason:{name}:end")),
            archived: name == "archived",
            ..Default::default()
        })
        .into();
    screen.receive(Update::View(view));
    screen
        .act(
            Action::FilterActivity(ActivityFilter::NeedsAttention),
            &mut text,
        )
        .unwrap();
    let cards = labels_below(&screen, screen.ids.request_list);
    assert!(cards.contains("conversation:current:end"));
    assert!(!cards.contains("conversation:archived:end"));
    assert!(!cards.contains("conversation:other-scope:end"));
    assert!(labels_below(&screen, screen.ids.activity_summary).contains("1件"));

    screen.act(Action::ShowArchived, &mut text).unwrap();
    let cards = labels_below(&screen, screen.ids.request_list);
    assert!(cards.contains("conversation:current:end"));
    assert!(cards.contains("conversation:archived:end"));
    assert!(!cards.contains("conversation:other-scope:end"));
    assert!(labels_below(&screen, screen.ids.activity_summary).contains("2件"));

    screen.set_field(screen.ids.activity_search, "reason:archived:end".into());
    screen.act(Action::SearchActivity, &mut text).unwrap();
    let cards = labels_below(&screen, screen.ids.request_list);
    assert!(cards.contains("conversation:archived:end"));
    assert!(!cards.contains("conversation:current:end"));
    assert!(labels_below(&screen, screen.ids.activity_summary).contains("1件"));

    screen.act(Action::ShowArchived, &mut text).unwrap();
    let cards = labels_below(&screen, screen.ids.request_list);
    assert!(cards.contains("検索に一致する依頼はありません"), "{cards}");
    assert!(labels_below(&screen, screen.ids.activity_summary).contains("0件"));

    screen.act(Action::ClearActivitySearch, &mut text).unwrap();
    for filter in [ActivityFilter::Active, ActivityFilter::Completed] {
        screen
            .act(Action::FilterActivity(filter), &mut text)
            .unwrap();
        let cards = labels_below(&screen, screen.ids.request_list);
        assert!(cards.contains("この状態の依頼はありません"), "{cards}");
    }
}

#[test]
fn activity_reuse_keeps_focus_after_conversation_history_refreshes() {
    let (mut screen, mut text) = prepared("requests");
    screen.demo = false;
    let mut view = screen.view.clone();
    view.state.runs = vec![ember::model::Run {
        id: "failed-conversation".into(),
        scope: screen.scope.clone(),
        kind: RunKind::Conversation,
        status: RunStatus::Failed,
        objective: "確認したい会話".into(),
        ..Default::default()
    }];
    view.state.messages = vec![ember::model::Message {
        id: "failed-message".into(),
        run_id: "failed-conversation".into(),
        scope: screen.scope.clone(),
        content: "確認したい会話".into(),
        ..Default::default()
    }];
    screen.receive(Update::View(view));
    screen.prepare(Size::new(720.0, 640.0), &mut text);
    let action = Action::PrepareReuse("failed-conversation".into(), ReuseMode::Request);
    let activity_control = screen
        .actions
        .iter()
        .find(|(id, candidate)| {
            *candidate == action
                && screen
                    .tree
                    .ancestors(*id)
                    .any(|parent| parent == screen.ids.request_list)
        })
        .unwrap()
        .0;
    screen.tree.set_focus(Some(activity_control));
    assert_eq!(screen.tree.focused(), Some(activity_control));

    let mut view = screen.view.clone();
    view.state.revision += 1;
    screen.receive(Update::View(view));
    screen.prepare(Size::new(720.0, 640.0), &mut text);
    let focused = screen
        .tree
        .focused()
        .expect("the reuse control stays focused");
    assert!(
        screen
            .tree
            .ancestors(focused)
            .any(|parent| parent == screen.ids.request_list),
        "the hidden conversation has the same action but is not the focused page"
    );
    assert!(
        screen
            .actions
            .iter()
            .any(|(id, candidate)| *id == focused && *candidate == action)
    );
}

#[test]
fn live_activity_changes_leave_the_request_draft_and_ime_in_place() {
    let (mut screen, mut text) = prepared("requests");
    let objective = screen.ids.objective;
    screen.act(Action::NewRequest, &mut text).unwrap();
    screen.set_area(objective, "次に任せる依頼".into());
    screen.tree.set_focus(Some(objective));
    screen.dispatch(
        Event::Composition {
            text: "つづき".into(),
            cursor: Some((0, 9)),
        },
        &mut text,
    );
    screen
        .act(Action::FilterActivity(ActivityFilter::Active), &mut text)
        .unwrap();
    let mut view = screen.view.clone();
    let objective_text = view.state.runs[2].objective.clone();
    view.state.runs[2].status = RunStatus::Completed;
    screen.receive(Update::View(view));
    screen.prepare(Size::new(720.0, 640.0), &mut text);
    assert!(!labels_below(&screen, screen.ids.request_list).contains(&objective_text));
    let area = screen.tree.get::<TextArea>(objective).unwrap();
    assert_eq!(area.text(), "次に任せる依頼");
    assert_eq!(area.composition(), "つづき");
    assert_eq!(screen.tree.focused(), Some(objective));
}

#[test]
fn recent_active_requests_do_not_hide_the_latest_completed_artifact() {
    let (mut screen, mut text) = prepared("conversation");
    let mut view = screen.view.clone();
    let completed = view.state.runs[1].clone();
    let running = view.state.runs[2].clone();
    view.state.runs = vec![completed.clone()];
    for index in 0..4 {
        let mut run = running.clone();
        run.id = format!("running-{index}");
        run.created_at += index * 1_000;
        run.updated_at += index * 1_000;
        view.state.runs.push(run);
    }
    screen.receive(Update::View(view));
    screen.prepare(Size::new(1120.0, 780.0), &mut text);
    assert!(
        screen.actions.iter().any(|(id, action)| {
            *action == Action::Artifact(completed.id.clone())
                && screen
                    .tree
                    .ancestors(*id)
                    .any(|id| id == screen.ids.history)
        }),
        "a ready artifact stays reachable from the conversation while other work runs"
    );
}

// ---- the agent picker, tiers, Change entry, Change cards and pane actions ----

fn visible_text(screen: &EmberScreen, id: WidgetId) -> String {
    fn walk(screen: &EmberScreen, id: WidgetId, out: &mut String) {
        if screen.tree.is_hidden(id) {
            return;
        }
        if let Some(label) = screen.tree.get::<Label>(id) {
            out.push_str(label.text());
            out.push('\n');
        }
        if let Some(button) = screen.tree.get::<Button>(id) {
            out.push_str(button.label());
            out.push('\n');
        }
        for child in screen.tree.children(id) {
            walk(screen, *child, out);
        }
    }
    let mut out = String::new();
    walk(screen, id, &mut out);
    out
}

fn button_with_label(screen: &EmberScreen, title: &str) -> Option<WidgetId> {
    screen.actions.iter().map(|(id, _)| *id).find(|id| {
        !screen.tree.is_hidden(*id)
            && screen
                .tree
                .get::<Button>(*id)
                .is_some_and(|button| button.label() == title)
    })
}

#[test]
fn an_agent_that_is_not_installed_is_disabled_with_its_reason() {
    let (mut screen, mut text) = prepared("settings");
    // The demo has claude and codex; agy is missing.
    for (index, kind) in AgentKind::ALL.into_iter().enumerate() {
        let installed = kind != AgentKind::Agy;
        assert_eq!(
            screen.tree.is_enabled(screen.ids.agents[index]),
            installed,
            "{kind:?}"
        );
    }
    let notes = labels_below(&screen, screen.ids.pages[Page::Settings.index()]);
    assert!(notes.contains("claude: 利用できます。"), "{notes}");
    assert!(
        notes.contains("agy: 見つかりません。インストールしてログインすると選べます。"),
        "{notes}"
    );
    let error = screen
        .act(Action::PickAgent(AgentKind::Agy), &mut text)
        .unwrap_err();
    assert!(error.contains("agy"), "{error}");
    assert!(!screen.settings_dirty, "a refused pick changes nothing");
    assert_eq!(screen.picked_agent(), AgentKind::Claude);
    screen
        .act(Action::PickAgent(AgentKind::Codex), &mut text)
        .unwrap();
    assert!(screen.settings_dirty);
    assert_eq!(screen.picked_agent(), AgentKind::Codex);
    let selected: Vec<bool> = screen
        .ids
        .agents
        .iter()
        .map(|id| screen.tree.get::<Button>(*id).unwrap().is_selected())
        .collect();
    assert_eq!(selected, [false, true, false]);
}

#[test]
fn an_agent_whose_installation_is_unknown_stays_choosable() {
    let (mut screen, mut text) = prepared("settings");
    let mut view = screen.view.clone();
    view.readiness.agents = None;
    screen.receive(Update::View(view));
    assert!(
        screen
            .ids
            .agents
            .iter()
            .all(|id| screen.tree.is_enabled(*id))
    );
    screen
        .act(Action::PickAgent(AgentKind::Agy), &mut text)
        .unwrap();
    let notes = labels_below(&screen, screen.ids.pages[Page::Settings.index()]);
    assert!(
        notes.contains("インストールは確認できていません"),
        "{notes}"
    );
}

#[test]
fn settings_say_what_each_tier_may_do() {
    let (screen, _text) = prepared("settings");
    let page = labels_below(&screen, screen.ids.pages[Page::Settings.index()]);
    assert!(page.contains("会話: 読み取りのみ"), "{page}");
    assert!(page.contains("調査・文書: 読み取りのみ"), "{page}");
    assert!(page.contains("変更: 専用の worktree"), "{page}");
    assert!(!page.contains("OpenAI"), "{page}");
    assert!(!page.contains("API キー"), "{page}");
}

#[test]
fn the_header_shows_the_selected_agent_not_a_model() {
    let (mut screen, _text) = prepared("conversation");
    screen.demo = false;
    screen.connected = true;
    let mut view = screen.view.clone();
    view.state.settings.agent = AgentKind::Codex;
    view.state.runs.clear();
    screen.receive(Update::View(view));
    let status = label_text(&screen, screen.ids.status);
    assert!(status.starts_with("codex · "), "{status}");
}

fn label_text(screen: &EmberScreen, id: WidgetId) -> String {
    screen.tree.get::<Label>(id).unwrap().text().to_owned()
}

#[test]
fn the_change_entry_needs_a_git_project_scope() {
    let (mut screen, mut text) = prepared("welcome");
    let entry = button_with_label(&screen, "変更を依頼").expect("the empty state offers it");
    assert!(
        screen.tree.is_enabled(entry),
        "the demo scope is a Git project"
    );

    screen.scope = Scope::Global;
    screen.refresh_needed = true;
    screen.prepare(Size::new(1120.0, 780.0), &mut text);
    let entry = button_with_label(&screen, "変更を依頼").unwrap();
    assert!(
        !screen.tree.is_enabled(entry),
        "a personal scope has no repository"
    );
    assert!(
        visible_text(&screen, screen.ids.history).contains("Git のプロジェクトを選ぶと使えます")
    );
    assert!(
        screen
            .act(Action::Suggest(Suggestion::Change), &mut text)
            .is_err()
    );
    assert!(screen.area(screen.ids.objective).is_empty());
}

#[test]
fn a_project_outside_git_does_not_enable_the_change_entry() {
    let dir = tempfile::tempdir().unwrap();
    let plain = Scope::Project {
        root: dir.path().to_str().unwrap().into(),
    };
    let (mut screen, mut text) = prepared("conversation");
    screen.demo = false;
    screen.scope = plain;
    screen.refresh_needed = true;
    screen.prepare(Size::new(1120.0, 780.0), &mut text);
    assert!(!screen.git.1);
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    std::fs::write(dir.path().join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    screen
        .act(Action::Page(Page::Conversation), &mut text)
        .unwrap();
    assert!(screen.git.1, "re-checked when a page is opened");
    let sub = dir.path().join("sub");
    std::fs::create_dir(&sub).unwrap();
    screen.scope = Scope::Project {
        root: sub.to_str().unwrap().into(),
    };
    screen.prepare(Size::new(1120.0, 780.0), &mut text);
    assert!(screen.git.1, "a subdirectory of a repository counts");
}

#[test]
fn the_change_entry_opens_a_draft_and_sends_a_change_run() {
    let (mut screen, mut text) = prepared("conversation");
    screen
        .act(Action::Suggest(Suggestion::Change), &mut text)
        .unwrap();
    assert_eq!(screen.page, Page::Requests);
    assert_eq!(screen.selected_kind(), RunKind::Change);
    assert!(screen.area(screen.ids.objective).contains("worktree"));
    assert!(screen.pending.is_none(), "a draft is not a request");
    screen.set_area(screen.ids.objective, "ctl に --json を足す".into());
    let (command, _) = screen.start_command().unwrap();
    match command {
        Command::StartRun {
            kind,
            objective,
            scope,
            ..
        } => {
            assert_eq!(kind, RunKind::Change);
            assert_eq!(objective, "ctl に --json を足す");
            assert_eq!(scope, crate::demo::scope());
        }
        other => panic!("{other:?}"),
    }
    screen.prepare(Size::new(720.0, 640.0), &mut text);
    assert!(label_text(&screen, screen.ids.form_note).contains("専用の worktree"));
    // Outside a Git project the form refuses it before anything is sent.
    screen.scope = Scope::Global;
    screen.prepare(Size::new(720.0, 640.0), &mut text);
    assert_eq!(screen.start_command().err().as_deref(), Some(NOT_GIT));
    assert!(!screen.tree.is_enabled(screen.ids.start));
    assert!(label_text(&screen, screen.ids.form_note).contains("Git"));
}

#[test]
fn the_service_refusal_reason_reaches_the_notice_and_keeps_the_draft() {
    let (mut screen, _text) = prepared("conversation");
    screen.demo = false;
    screen.set_area(screen.ids.objective, "変更したい".into());
    pending_draft(&mut screen, "change-1", "変更したい");
    let reason = "この範囲では前の変更の依頼 run-3 がまだ終わっていません。";
    screen.receive(Update::Command {
        request_id: "change-1".into(),
        result: Err(ClientError {
            message: reason.into(),
            outcome_unknown: false,
        }),
    });
    assert!(screen.pending.is_none());
    assert_eq!(screen.notice, reason);
    assert_eq!(screen.area(screen.ids.objective), "変更したい");
    assert!(label_text(&screen, screen.ids.status_bar.notice).contains(reason));
}

#[test]
fn a_completed_change_shows_its_worktree_diff_and_handoff() {
    let (mut screen, mut text) = prepared("change");
    let cards = visible_text(&screen, screen.ids.request_list);
    assert!(cards.contains("完了\n変更"), "{cards}");
    assert!(cards.contains("claude · opus · high"), "{cards}");
    assert!(
        cards.contains("専用の worktree で作業 · …/ember/worktrees/3f9a1c/run-demo-change"),
        "{cards}"
    );
    assert!(
        cards.contains("3 files changed, 44 insertions(+), 4 deletions(-)"),
        "{cards}"
    );
    assert!(cards.contains("未追跡 1 件"), "{cards}");
    assert!(cards.contains("crates/noa-app/src/ctl.rs"), "{cards}");
    assert!(cards.contains("Workflow に引き継ぐ"), "{cards}");
    assert!(
        !cards.contains("エンバーが開始"),
        "the user started this one: {cards}"
    );
    assert!(!cards.contains("ペインを開く"), "{cards}");
    // The same card is among the conversation's recent cards.
    screen
        .act(Action::Page(Page::Conversation), &mut text)
        .unwrap();
    screen.prepare(Size::new(1120.0, 780.0), &mut text);
    let history = visible_text(&screen, screen.ids.history);
    assert!(history.contains("Workflow に引き継ぐ"), "{history}");
}

#[test]
fn a_delegated_change_says_who_started_it_and_links_the_message() {
    let (mut screen, mut text) = prepared("delegated");
    let history = visible_text(&screen, screen.ids.history);
    assert!(history.contains("エンバーが開始"), "{history}");
    assert!(history.contains("専用の worktree で作業"), "{history}");
    assert!(
        history.contains("ペインを開く"),
        "running and focusable: {history}"
    );
    assert!(
        !history.contains("Workflow に引き継ぐ"),
        "not completed: {history}"
    );
    let link = button_with_label(&screen, "開始した会話を見る").expect("the origin message");
    let action = screen
        .actions
        .iter()
        .find(|(id, _)| *id == link)
        .unwrap()
        .1
        .clone();
    assert_eq!(action, Action::ReadMessage("message-demo-assistant".into()));
    screen.act(action, &mut text).unwrap();
    assert!(matches!(screen.preview, Some(Preview::Text)));
}

#[test]
fn a_worktree_note_is_shown_on_the_card() {
    let (mut screen, mut text) = prepared("change");
    let mut view = screen.view.clone();
    let run = view.state.runs.last_mut().unwrap();
    run.worktree_note =
        Some("git が worktree の削除を断りました: 未コミットの変更があります".into());
    screen.receive(Update::View(view));
    screen.prepare(Size::new(1120.0, 780.0), &mut text);
    let cards = visible_text(&screen, screen.ids.request_list);
    assert!(
        cards.contains("worktree: git が worktree の削除を断りました"),
        "{cards}"
    );
}

#[test]
fn a_run_that_needs_attention_offers_its_pane_only_when_the_service_does() {
    let (mut screen, mut text) = prepared("attention");
    let pane = button_with_label(&screen, "ペインを開く").expect("focusable");
    let action = screen
        .actions
        .iter()
        .find(|(id, _)| *id == pane)
        .unwrap()
        .1
        .clone();
    assert_eq!(action, Action::FocusRun("run-demo-attention".into()));
    assert!(screen.tree.is_enabled(pane));
    // In the demo nothing is sent, and the reason is shown.
    assert!(screen.act(action, &mut text).is_err());

    let mut view = screen.view.clone();
    view.focusable_runs.clear();
    screen.receive(Update::View(view));
    screen.prepare(Size::new(1120.0, 780.0), &mut text);
    assert!(button_with_label(&screen, "ペインを開く").is_none());
}

#[test]
fn a_refused_focus_shows_the_error_text() {
    let (mut screen, _text) = prepared("attention");
    screen.receive(Update::Focus(Err("ペインはもう開いていません".into())));
    assert_eq!(
        screen.notice,
        "ペインを開けません: ペインはもう開いていません"
    );
    assert!(
        label_text(&screen, screen.ids.status_bar.notice).contains("ペインはもう開いていません")
    );
    screen.receive(Update::Focus(Ok(())));
    assert_eq!(screen.notice, "ペインを前面に出しました");
}

/// Every visible widget lies inside its parent horizontally, and no two
/// visible siblings overlap. A scroll view's content may extend below it.
fn assert_laid_out(screen: &EmberScreen, id: WidgetId, size: Size, context: &str) {
    laid_out(screen, id, size, context, false);
}

fn laid_out(screen: &EmberScreen, id: WidgetId, size: Size, context: &str, in_scroll: bool) {
    if screen.tree.is_hidden(id) {
        return;
    }
    let parent = bounds(screen, id);
    let scrolls = screen
        .tree
        .get::<noa_gpui_core::widgets::ScrollView>(id)
        .is_some();
    let children: Vec<WidgetId> = screen
        .tree
        .children(id)
        .iter()
        .copied()
        .filter(|child| !screen.tree.is_hidden(*child) && screen.tree.layout(*child).is_some())
        .collect();
    let rects: Vec<Rect> = children
        .iter()
        .map(|child| bounds(screen, *child))
        .collect();
    for (index, rect) in rects.iter().enumerate() {
        assert!(
            rect.x >= parent.x - 1.0 && rect.x + rect.width <= parent.x + parent.width + 1.0,
            "{context}: child {rect:?} leaves its parent {parent:?} (size {size:?})"
        );
        if !in_scroll && !scrolls {
            assert!(
                rect.y >= parent.y - 1.0 && rect.y + rect.height <= parent.y + parent.height + 1.0,
                "{context}: child {rect:?} leaves its parent {parent:?} vertically"
            );
        }
        for other in &rects[index + 1..] {
            let across =
                rect.x.max(other.x) < (rect.x + rect.width).min(other.x + other.width) - 1.0;
            let down =
                rect.y.max(other.y) < (rect.y + rect.height).min(other.y + other.height) - 1.0;
            assert!(!(across && down), "{context}: {rect:?} overlaps {other:?}");
        }
    }
    for child in children {
        laid_out(screen, child, size, context, in_scroll || scrolls);
    }
}

#[test]
fn the_new_pages_lay_out_without_overlap_at_both_sizes() {
    for (kind, pages) in [
        ("settings", vec![Page::Settings]),
        ("change", vec![Page::Requests, Page::Conversation]),
        ("delegated", vec![Page::Conversation, Page::Requests]),
        ("attention", vec![Page::Requests, Page::Conversation]),
        ("welcome", vec![Page::Conversation]),
    ] {
        for size in [Size::new(1120.0, 780.0), Size::new(720.0, 640.0)] {
            let (mut screen, mut text) = prepared(kind);
            for page in &pages {
                screen.act(Action::Page(*page), &mut text).unwrap();
                screen.prepare(size, &mut text);
                let root = screen.ids.shell;
                assert_laid_out(&screen, root, size, &format!("{kind}/{page:?}"));
                let window = bounds(&screen, root);
                assert!(
                    window.x + window.width <= size.width + 1.0,
                    "{kind}/{page:?}: {window:?} in {size:?}"
                );
            }
        }
    }
}

#[test]
fn a_long_change_card_wraps_instead_of_clipping() {
    let (mut screen, mut text) = prepared("change");
    let mut view = screen.view.clone();
    let run = view.state.runs.last_mut().unwrap();
    run.objective = "長い目的です。".repeat(60);
    run.worktree = Some(format!(
        "/workspace/{}/ember/worktrees/3f9a1c/run-demo-change",
        "deep/".repeat(40)
    ));
    run.change.as_mut().unwrap().stat = (0..12)
        .map(|n| {
            format!(
                " crates/noa-app/src/very/long/{}/file-{n}.rs | 3 +++\n",
                "dir".repeat(30)
            )
        })
        .collect::<String>()
        + " 12 files changed, 36 insertions(+)\n";
    screen.receive(Update::View(view));
    for size in [Size::new(1120.0, 780.0), Size::new(720.0, 640.0)] {
        screen.prepare(size, &mut text);
        assert_laid_out(&screen, screen.ids.shell, size, "long change card");
        let cards = visible_text(&screen, screen.ids.request_list);
        assert!(cards.contains("ほか 7 ファイル"), "{cards}");
        assert!(
            cards.contains("…/ember/worktrees/3f9a1c/run-demo-change") || cards.contains("…/deep"),
            "{cards}"
        );
    }
}

// ---- round 3: delegation outcome, held runs, commits ----

#[test]
fn a_delegation_is_shown_beside_the_message_not_in_its_text() {
    let (mut screen, mut text) = prepared("delegated");
    let history = visible_text(&screen, screen.ids.history);
    assert!(
        history.contains("エンバーが変更の依頼 run-demo-change を開始しました"),
        "{history}"
    );
    assert!(
        history.contains("…/ember/worktrees/3f9a1c/run-demo-change"),
        "{history}"
    );
    assert!(
        !screen.view.state.messages[1]
            .content
            .contains("開始しました"),
        "the reply text carries no note"
    );
    let mut view = screen.view.clone();
    view.state.runs[0].delegation = Some(ember::model::Delegation::Refused {
        reason: "この範囲では前の変更が終わっていません".into(),
    });
    screen.receive(Update::View(view));
    screen.prepare(Size::new(720.0, 640.0), &mut text);
    let history = visible_text(&screen, screen.ids.history);
    assert!(
        history.contains(
            "エンバーは変更の依頼を開始していません: この範囲では前の変更が終わっていません"
        ),
        "{history}"
    );
}

#[test]
fn a_held_change_says_so_and_can_be_confirmed_but_not_deleted() {
    let (mut screen, mut text) = prepared("attention");
    let cards = visible_text(&screen, screen.ids.request_list);
    assert!(
        cards.contains("エージェントのペインがまだ動いている可能性があります"),
        "{cards}"
    );
    assert!(cards.contains("コミット 2 件"), "{cards}");
    assert!(cards.contains("完了とせず要確認にしています"), "{cards}");
    let resolve = button_with_label(&screen, "確認済みにする").expect("a held, ended run");
    let action = screen
        .actions
        .iter()
        .find(|(id, _)| *id == resolve)
        .unwrap()
        .1
        .clone();
    assert_eq!(action, Action::ResolveChange("run-demo-held".into()));
    // The held run's delete button is disabled; the other run's is not
    // (disabled only by the demo, so compare the two).
    let deletes: Vec<(String, WidgetId)> = screen
        .actions
        .iter()
        .filter_map(|(id, action)| match action {
            Action::DeleteRun(run) => Some((run.clone(), *id)),
            _ => None,
        })
        .collect();
    assert!(deletes.iter().any(|(run, _)| run == "run-demo-held"));
    screen.demo = false;
    screen.connected = true;
    screen.sync_chrome();
    for (run, id) in deletes {
        assert_eq!(screen.tree.is_enabled(id), run != "run-demo-held", "{run}");
    }
    // Resolving is a command to the service, and not available while a
    // previous command is pending.
    assert!(screen.tree.is_enabled(resolve));
    let _ = &mut text;
}

#[test]
fn a_service_refusal_for_a_held_run_is_readable() {
    let (mut screen, _text) = prepared("attention");
    screen.demo = false;
    pending_draft(&mut screen, "delete-held", "x");
    let reason = "変更のエージェントのペインが残っていて、まだ動いている可能性があります。ペインを閉じるか、確認済みにしてから操作してください";
    screen.receive(Update::Command {
        request_id: "delete-held".into(),
        result: Err(ClientError {
            message: reason.into(),
            outcome_unknown: false,
        }),
    });
    assert!(
        label_text(&screen, screen.ids.status_bar.notice)
            .contains("確認済みにしてから操作してください")
    );
}

// ---- saved work discovery and explicit reuse ----

#[test]
fn older_history_pages_are_reachable_and_do_not_shift_when_a_reply_arrives() {
    let (mut screen, mut text) = prepared("conversation");
    screen.view.state.messages = (0..130)
        .map(|index| ember::model::Message {
            id: format!("history-{index}"),
            scope: screen.scope.clone(),
            content: format!("history:{index}:end"),
            ..Default::default()
        })
        .collect();
    screen.refresh_needed = true;
    screen.prepare(Size::new(720.0, 640.0), &mut text);
    assert!(labels_below(&screen, screen.ids.history).contains("history:129:end"));
    assert!(!labels_below(&screen, screen.ids.history).contains("history:69:end"));
    screen.act(Action::OlderHistory, &mut text).unwrap();
    let before = labels_below(&screen, screen.ids.history);
    assert!(before.contains("history:10:end") && before.contains("history:69:end"));
    assert!(!before.contains("history:70:end"));
    let mut view = screen.view.clone();
    view.state.messages.push(ember::model::Message {
        id: "history-new".into(),
        scope: screen.scope.clone(),
        content: "新しく届いた回答".into(),
        ..Default::default()
    });
    screen.receive(Update::View(view));
    screen.prepare(Size::new(720.0, 640.0), &mut text);
    assert_eq!(labels_below(&screen, screen.ids.history), before);
    screen.act(Action::OlderHistory, &mut text).unwrap();
    let oldest = labels_below(&screen, screen.ids.history);
    assert!(oldest.contains("history:0:end") && oldest.contains("history:9:end"));
    assert!(!oldest.contains("history:10:end"));
    screen.act(Action::NewerHistory, &mut text).unwrap();
    assert!(labels_below(&screen, screen.ids.history).contains("history:69:end"));
    screen.act(Action::LatestHistory, &mut text).unwrap();
    assert!(labels_below(&screen, screen.ids.history).contains("新しく届いた回答"));
}

#[test]
fn history_search_finds_old_unicode_text_only_in_the_selected_scope() {
    let (mut screen, mut text) = prepared("conversation");
    screen.view.state.messages = (0..130)
        .map(|index| ember::model::Message {
            id: format!("message-{index}"),
            scope: screen.scope.clone(),
            content: if index == 0 {
                "日本語 PLAN の根拠".into()
            } else {
                format!("新しい相談 {index}")
            },
            ..Default::default()
        })
        .collect();
    screen.view.state.messages.push(ember::model::Message {
        id: "other-scope".into(),
        scope: Scope::Global,
        content: "日本語 plan 個人の秘密".into(),
        ..Default::default()
    });
    screen.set_area(screen.ids.composer, "送信していない下書き".into());
    screen.set_field(screen.ids.history_search, "  日本語 pLaN  ".into());
    screen.act(Action::SearchHistory, &mut text).unwrap();
    let found = labels_below(&screen, screen.ids.history);
    assert!(found.contains("日本語 PLAN の根拠"));
    assert!(!found.contains("個人の秘密") && !found.contains("新しい相談"));
    assert_eq!(screen.area(screen.ids.composer), "送信していない下書き");
    visual_snapshot(
        &mut screen,
        &mut text,
        "history-search",
        Size::new(1120.0, 780.0),
    );
    screen.set_field(screen.ids.history_search, "見つからない語".into());
    screen.act(Action::SearchHistory, &mut text).unwrap();
    assert!(labels_below(&screen, screen.ids.history).contains("一致する会話はありません"));
    screen.act(Action::ClearHistorySearch, &mut text).unwrap();
    assert!(labels_below(&screen, screen.ids.history).contains("新しい相談 129"));
    assert!(screen.history_query.is_empty());
}

#[test]
fn activity_search_combines_full_results_errors_titles_and_existing_filters() {
    let (mut screen, mut text) = prepared("requests");
    screen.view.state.runs = [
        ("answer", RunStatus::Completed),
        ("error", RunStatus::Failed),
        ("title", RunStatus::Completed),
        ("objective", RunStatus::Completed),
        ("archived", RunStatus::Completed),
        ("other", RunStatus::Completed),
    ]
    .into_iter()
    .map(|(id, status)| ember::model::Run {
        id: id.into(),
        kind: RunKind::Document,
        scope: if id == "other" {
            Scope::Global
        } else {
            screen.scope.clone()
        },
        objective: if id == "objective" {
            "依頼 objective 設定 TOKEN".into()
        } else {
            format!("依頼 {id}")
        },
        answer: (id == "answer" || id == "archived" || id == "other")
            .then(|| "設定 token の説明".into()),
        error: (id == "error").then(|| "設定 TOKEN に失敗".into()),
        artifact: (id == "title").then(|| ember::model::Artifact {
            title: "設定 Token のまとめ".into(),
            ..Default::default()
        }),
        archived: id == "archived",
        status,
        ..Default::default()
    })
    .collect();
    screen.set_field(screen.ids.activity_search, "設定 tOkEn".into());
    screen.act(Action::SearchActivity, &mut text).unwrap();
    let found = labels_below(&screen, screen.ids.request_list);
    for id in ["answer", "error", "title", "objective"] {
        assert!(found.contains(&format!("依頼 {id}")), "{id}: {found}");
    }
    assert!(!found.contains("依頼 archived") && !found.contains("依頼 other"));
    screen
        .act(
            Action::FilterActivity(ActivityFilter::NeedsAttention),
            &mut text,
        )
        .unwrap();
    let found = labels_below(&screen, screen.ids.request_list);
    assert!(found.contains("依頼 error") && !found.contains("依頼 answer"));
    screen
        .act(Action::FilterActivity(ActivityFilter::All), &mut text)
        .unwrap();
    screen.act(Action::ShowArchived, &mut text).unwrap();
    assert!(labels_below(&screen, screen.ids.request_list).contains("依頼 archived"));
    assert!(!labels_below(&screen, screen.ids.request_list).contains("依頼 other"));
    let mut updated = screen.view.clone();
    updated.state.revision += 1;
    updated.state.runs[0].answer = Some("検索語を含まなくなった結果".into());
    screen.receive(Update::View(updated));
    screen.prepare(Size::new(720.0, 640.0), &mut text);
    assert!(
        !labels_below(&screen, screen.ids.request_list).contains("依頼 answer"),
        "updated results refresh the search cache"
    );
}

#[test]
fn searches_preserve_ime_and_reset_when_the_scope_changes() {
    let (mut screen, mut text) = prepared("conversation");
    screen.set_field(screen.ids.history_search, "以前の語".into());
    screen.act(Action::SearchHistory, &mut text).unwrap();
    screen.tree.set_focus(Some(screen.ids.history_search));
    screen.dispatch(
        Event::Composition {
            text: "へんかん".into(),
            cursor: Some((0, 12)),
        },
        &mut text,
    );
    assert!(screen.act(Action::SearchHistory, &mut text).is_err());
    assert_eq!(screen.history_query, "以前の語");
    assert_eq!(
        screen
            .tree
            .get::<TextField>(screen.ids.history_search)
            .unwrap()
            .composition(),
        "へんかん"
    );
    screen.set_area(screen.ids.composer, "維持する下書き".into());
    screen.activity_query = "project-only".into();
    screen.history_anchor = Some("old-page".into());
    screen.scope = Scope::Global;
    screen.sync_chrome();
    assert!(screen.history_query.is_empty() && screen.activity_query.is_empty());
    assert!(screen.history_anchor.is_none());
    assert!(screen.field(screen.ids.history_search).is_empty());
    assert_eq!(screen.area(screen.ids.composer), "維持する下書き");
}

fn prepared_reuse(screen: &EmberScreen, kind: RunKind, mode: ReuseMode) -> PreparedReuse {
    let body = "検証済みの保存成果物の全文";
    PreparedReuse {
        run_id: "run-source".into(),
        mode,
        scope: screen.scope.clone(),
        kind,
        objective: if mode == ReuseMode::Request {
            "元の依頼の目的".into()
        } else {
            String::new()
        },
        attachments: if mode == ReuseMode::Request {
            vec![Attachment {
                path: "/workspace/Noa/source.md".into(),
                text: "当時の資料".into(),
                bytes: "当時の資料".len() as u64,
                digest: ember::store::digest("当時の資料".as_bytes()),
                captured_at: 1,
            }]
        } else {
            Vec::new()
        },
        reference: (mode == ReuseMode::Result).then(|| ember::reuse::ResultReference {
            run_id: "run-source".into(),
            kind,
            objective: "元の依頼の目的".into(),
            text: body.into(),
            digest: ember::store::digest(body.as_bytes()),
        }),
    }
}

fn await_reuse(screen: &mut EmberScreen, draft: &PreparedReuse) -> String {
    let id = ember::client::request_id();
    screen.reuse_pending = Some(reuse::PendingReuse {
        id: id.clone(),
        run_id: draft.run_id.clone(),
        mode: draft.mode,
        scope: screen.scope.clone(),
        target: if draft.kind == RunKind::Conversation {
            Page::Conversation
        } else {
            Page::Requests
        },
        opened_from: screen.page,
        selected_kind: screen.selected_kind(),
    });
    id
}

#[test]
fn request_reuse_is_an_editable_draft_with_frozen_inputs_and_an_explicit_send() {
    let (mut screen, mut text) = prepared("requests");
    let before = screen.view.state.runs.len();
    let draft = prepared_reuse(&screen, RunKind::Research, ReuseMode::Request);
    let id = await_reuse(&mut screen, &draft);
    screen.receive(Update::Reuse {
        request_id: id,
        result: Ok(draft),
    });
    assert_eq!(screen.page, Page::Requests);
    assert_eq!(screen.area(screen.ids.objective), "元の依頼の目的");
    assert_eq!(screen.selected_kind(), RunKind::Research);
    assert!(screen.pending.is_none());
    assert_eq!(screen.view.state.runs.len(), before);
    assert!(
        screen.attachments.is_empty(),
        "frozen sources are not re-read by path"
    );
    screen.set_area(screen.ids.objective, "編集した次の依頼".into());
    let (command, _) = screen.start_command().unwrap();
    assert!(
        matches!(command, Command::StartFromRun { source_run_id, mode: ReuseMode::Request, kind: RunKind::Research, objective, attachments, .. } if source_run_id == "run-source" && objective == "編集した次の依頼" && attachments.is_empty())
    );
    screen
        .act(Action::ReviewReuse(Page::Requests), &mut text)
        .unwrap();
    let shown = screen
        .tree
        .get::<TextView>(screen.ids.preview_body)
        .unwrap()
        .text();
    assert!(shown.contains("当時の資料") && shown.contains("元の依頼の目的"));
    screen.act(Action::ClosePreview, &mut text).unwrap();
    screen
        .act(Action::ClearReuse(Page::Requests), &mut text)
        .unwrap();
    assert_eq!(screen.area(screen.ids.objective), "編集した次の依頼");
    assert!(matches!(
        screen.start_command().unwrap().0,
        Command::StartRun { .. }
    ));
}

#[test]
fn result_reuse_requires_new_instructions_and_keeps_conversation_and_request_drafts_separate() {
    let (mut screen, _text) = prepared("conversation");
    let draft = prepared_reuse(&screen, RunKind::Conversation, ReuseMode::Result);
    let id = await_reuse(&mut screen, &draft);
    screen.receive(Update::Reuse {
        request_id: id,
        result: Ok(draft),
    });
    assert!(screen.area(screen.ids.composer).is_empty());
    assert_eq!(
        screen.reuse_drafts[0]
            .as_ref()
            .unwrap()
            .reference
            .as_ref()
            .unwrap()
            .text,
        "検証済みの保存成果物の全文"
    );
    screen.set_area(screen.ids.composer, "この結果を詳しく説明して".into());
    let request = prepared_reuse(&screen, RunKind::Document, ReuseMode::Result);
    let id = await_reuse(&mut screen, &request);
    screen.receive(Update::Reuse {
        request_id: id,
        result: Ok(request),
    });
    assert_eq!(screen.page, Page::Requests);
    assert!(
        screen.start_command().is_err(),
        "additional instructions are required"
    );
    assert_eq!(screen.area(screen.ids.composer), "この結果を詳しく説明して");
    assert!(screen.reuse_drafts[0].is_some() && screen.reuse_drafts[1].is_some());
    screen.set_area(screen.ids.objective, "成果物を短くまとめて".into());
    assert!(matches!(
        screen.start_command().unwrap().0,
        Command::StartFromRun {
            mode: ReuseMode::Result,
            ..
        }
    ));
}

#[test]
fn a_prepared_reply_never_overwrites_text_ime_or_newly_selected_sources() {
    for changed in ["text", "ime", "attachment", "page", "kind"] {
        let (mut screen, mut text) = prepared("requests");
        let draft = prepared_reuse(&screen, RunKind::Document, ReuseMode::Request);
        let id = await_reuse(&mut screen, &draft);
        match changed {
            "text" => screen.set_area(screen.ids.objective, "準備中に書いた目的".into()),
            "ime" => {
                screen.act(Action::NewRequest, &mut text).unwrap();
                screen.tree.set_focus(Some(screen.ids.objective));
                screen.dispatch(
                    Event::Composition {
                        text: "へんかん".into(),
                        cursor: Some((0, 12)),
                    },
                    &mut text,
                );
            }
            "attachment" => screen.attachments.push(Attachment {
                path: "/workspace/Noa/new.md".into(),
                ..Default::default()
            }),
            "page" => screen.page = Page::Memory,
            "kind" => {
                screen
                    .tree
                    .update::<PopUpButton, _>(screen.ids.kind, |picker, cx| {
                        picker.set_selected(cx, 1)
                    });
            }
            _ => unreachable!(),
        }
        screen.receive(Update::Reuse {
            request_id: id,
            result: Ok(draft),
        });
        assert!(screen.reuse_drafts[1].is_none(), "{changed}");
        assert!(screen.pending.is_none(), "{changed}");
        assert!(
            screen.notice.contains("置き換えていません"),
            "{changed}: {}",
            screen.notice
        );
        if changed == "text" {
            assert_eq!(screen.area(screen.ids.objective), "準備中に書いた目的");
        }
        if changed == "ime" {
            assert!(screen.composing(screen.ids.objective));
        }
        if changed == "attachment" {
            assert_eq!(screen.attachments.len(), 1);
        }
    }
}

#[test]
fn scope_switch_invalidates_preparation_and_existing_reuse_cannot_cross_scopes() {
    let (mut screen, _text) = prepared("requests");
    let scope = screen.scope.clone();
    let draft = prepared_reuse(&screen, RunKind::Document, ReuseMode::Request);
    let id = await_reuse(&mut screen, &draft);
    screen.scope = Scope::Global;
    screen.sync_chrome();
    screen.scope = scope.clone();
    screen.sync_chrome();
    screen.receive(Update::Reuse {
        request_id: id,
        result: Ok(draft.clone()),
    });
    assert!(
        screen.reuse_drafts[1].is_none(),
        "returning to the scope cannot revive a stale async result"
    );
    let id = await_reuse(&mut screen, &draft);
    screen.receive(Update::Reuse {
        request_id: id,
        result: Ok(draft),
    });
    screen.scope = Scope::Global;
    screen.sync_chrome();
    assert!(
        screen
            .start_command()
            .err()
            .unwrap()
            .contains("元の依頼の範囲")
    );
    assert_eq!(screen.area(screen.ids.objective), "元の依頼の目的");
    screen.scope = scope;
    screen.sync_chrome();
    assert!(screen.start_command().is_ok());
}

#[test]
fn accepting_reused_work_preserves_later_edits_and_deleted_source_drafts() {
    let (mut screen, _text) = prepared("requests");
    let draft = prepared_reuse(&screen, RunKind::Document, ReuseMode::Request);
    let id = await_reuse(&mut screen, &draft);
    screen.receive(Update::Reuse {
        request_id: id,
        result: Ok(draft),
    });
    let (command, completion) = screen.start_command().unwrap();
    screen.pending = Some(Pending {
        id: "new-request".into(),
        command,
        completion,
        in_flight: true,
    });
    screen.set_area(screen.ids.objective, "受付後も書いている次の目的".into());
    screen.receive(Update::Command {
        request_id: "new-request".into(),
        result: Ok(screen.view.clone()),
    });
    assert_eq!(
        screen.area(screen.ids.objective),
        "受付後も書いている次の目的"
    );
    assert!(screen.reuse_drafts[1].is_some());
    let mut view = screen.view.clone();
    view.state.runs.clear();
    screen.receive(Update::View(view));
    assert_eq!(
        screen.area(screen.ids.objective),
        "受付後も書いている次の目的"
    );
    assert!(
        screen.reuse_drafts[1].is_some(),
        "service updates do not erase an editable draft"
    );
}

#[test]
fn accepting_reused_work_preserves_a_kind_changed_while_the_receipt_was_pending() {
    let (mut screen, _text) = prepared("requests");
    let draft = prepared_reuse(&screen, RunKind::Research, ReuseMode::Request);
    let id = await_reuse(&mut screen, &draft);
    screen.receive(Update::Reuse {
        request_id: id,
        result: Ok(draft),
    });
    screen.attachments.push(Attachment {
        path: "/workspace/Noa/new-source.md".into(),
        ..Default::default()
    });
    let (command, completion) = screen.start_command().unwrap();
    screen.pending = Some(Pending {
        id: "kind-change".into(),
        command,
        completion,
        in_flight: true,
    });
    screen
        .tree
        .update::<PopUpButton, _>(screen.ids.kind, |picker, cx| picker.set_selected(cx, 0));
    screen.receive(Update::Command {
        request_id: "kind-change".into(),
        result: Ok(screen.view.clone()),
    });
    assert_eq!(screen.selected_kind(), RunKind::Document);
    assert_eq!(screen.area(screen.ids.objective), "元の依頼の目的");
    assert!(screen.reuse_drafts[1].is_some());
    assert_eq!(screen.attachment_paths(), ["/workspace/Noa/new-source.md"]);
    assert!(matches!(
        screen.start_command().unwrap().0,
        Command::StartFromRun {
            kind: RunKind::Document,
            ..
        }
    ));
}

#[test]
fn new_controls_fit_both_sizes_with_search_and_reuse_visible() {
    for page in [Page::Conversation, Page::Requests] {
        for size in [Size::new(1120.0, 780.0), Size::new(720.0, 640.0)] {
            let (mut screen, mut text) = prepared("change");
            screen.page = page;
            let draft = prepared_reuse(
                &screen,
                if page == Page::Conversation {
                    RunKind::Conversation
                } else {
                    RunKind::Document
                },
                ReuseMode::Result,
            );
            let id = await_reuse(&mut screen, &draft);
            screen.receive(Update::Reuse {
                request_id: id,
                result: Ok(draft),
            });
            let editor = if page == Page::Conversation {
                screen.ids.composer
            } else {
                screen.ids.objective
            };
            screen.set_area(
                editor,
                "この結果を踏まえて、初めて読む人にも分かる手順書を作ってください。".into(),
            );
            screen.prepare(size, &mut text);
            assert_laid_out(&screen, screen.ids.shell, size, "search/reuse controls");
            visual_snapshot(
                &mut screen,
                &mut text,
                if page == Page::Conversation {
                    "conversation-reuse"
                } else {
                    "request-reuse"
                },
                size,
            );
        }
    }
}

#[test]
fn an_empty_git_directory_is_not_a_repository_but_a_worktree_gitfile_is_recognized() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join(".git");
    std::fs::create_dir(&marker).unwrap();
    let (mut screen, mut text) = prepared("conversation");
    screen.demo = false;
    screen.scope = Scope::Project {
        root: dir.path().to_str().unwrap().into(),
    };
    screen
        .act(Action::Page(Page::Conversation), &mut text)
        .unwrap();
    assert!(!screen.git.1, "an empty marker cannot enable changes");
    std::fs::remove_dir(&marker).unwrap();
    std::fs::write(&marker, "gitdir: /project/.git/worktrees/feature\n").unwrap();
    screen
        .act(Action::Page(Page::Conversation), &mut text)
        .unwrap();
    assert!(
        screen.git.1,
        "gitfiles remain an inexpensive hint; the service verifies ownership"
    );
}

fn pending_diff(screen: &mut EmberScreen) {
    screen.view.state.runs.push(ember::model::Run {
        id: "run-source".into(),
        kind: RunKind::Change,
        scope: screen.scope.clone(),
        status: RunStatus::Completed,
        ..Default::default()
    });
    screen.diff_pending = Some(PendingDiff {
        id: "diff-request".into(),
        run_id: "run-source".into(),
        scope: screen.scope.clone(),
        page: screen.page,
        invalidated: false,
    });
}

#[test]
fn a_late_diff_cannot_replace_a_new_scope_page_or_another_preview() {
    for changed in ["scope", "page", "preview"] {
        let (mut screen, mut text) = prepared("change");
        pending_diff(&mut screen);
        match changed {
            "scope" => {
                let scope = screen.scope.clone();
                screen.scope = Scope::Global;
                screen.sync_chrome();
                screen.scope = scope;
                screen.sync_chrome();
            }
            "page" => {
                screen.act(Action::Page(Page::Memory), &mut text).unwrap();
                screen.act(Action::Page(Page::Requests), &mut text).unwrap();
            }
            "preview" => screen.open_text("別の内容".into(), "利用者が開いた資料".into(), ""),
            _ => unreachable!(),
        }
        screen.receive(Update::ChangePreview {
            request_id: "diff-request".into(),
            result: Ok("古い差分".into()),
        });
        assert!(screen.diff_pending.is_none());
        assert!(
            !screen
                .tree
                .get::<TextView>(screen.ids.preview_body)
                .unwrap()
                .text()
                .contains("古い差分"),
            "{changed}"
        );
        if changed == "preview" {
            assert_eq!(
                screen
                    .tree
                    .get::<TextView>(screen.ids.preview_body)
                    .unwrap()
                    .text(),
                "利用者が開いた資料"
            );
        }
    }
}

#[test]
fn waiting_for_a_diff_leaves_cancel_reconnect_and_send_controls_available() {
    let (mut screen, mut text) = prepared("requests");
    screen.demo = false;
    screen.connected = true;
    screen.view.readiness = Readiness::ready();
    screen.set_area(screen.ids.composer, "別の相談".into());
    screen.set_area(screen.ids.objective, "別の文書を作る".into());
    // A conversation already in progress legitimately replaces Send with Stop.
    screen
        .view
        .state
        .runs
        .retain(|run| run.kind != RunKind::Conversation);
    pending_diff(&mut screen);
    screen.refresh_needed = true;
    screen.prepare(Size::new(1120.0, 780.0), &mut text);
    assert!(screen.pending.is_none());
    assert!(screen.tree.is_enabled(screen.ids.send));
    assert!(screen.tree.is_enabled(screen.ids.start));
    for (id, action) in &screen.actions {
        if matches!(action, Action::Cancel(_) | Action::Reconnect) {
            assert!(screen.tree.is_enabled(*id), "{action:?}");
        }
    }
    assert!(screen.start_command().is_ok());
    let diff = concat!(
        "# 変更の差分（表示確認用のサンプル）\n\n",
        "## 追跡中のファイル（ステージ済み・未ステージの両方）\n\n",
        "diff --git a/widgets/ember/src/conversation/history/search/presentation/results.rs b/widgets/ember/src/conversation/history/search/presentation/results.rs\n",
        "--- a/widgets/ember/src/conversation/history/search/presentation/results.rs\n",
        "+++ b/widgets/ember/src/conversation/history/search/presentation/results.rs\n",
        "@@ -1,3 +1,4 @@\n",
        " fn page_size() -> usize {\n",
        "-    30\n",
        "+    // Preserve a predictable page size while browsing saved replies.\n",
        "+    60\n",
        " }\n\n",
        "## 未追跡のファイル（1 件）\n\n",
        "### \"docs/ember-history.md\"\n\n",
        "# 保存した会話を探す\n\n",
        "検索語を入力し、古い会話も同じ画面から開けます。\n",
        "資料の確認と、新しい依頼の送信は別の操作です。\n",
    );
    screen.receive(Update::ChangePreview {
        request_id: "diff-request".into(),
        result: Ok(diff.into()),
    });
    assert!(matches!(screen.preview, Some(Preview::Text)));
    assert_eq!(
        screen
            .tree
            .get::<TextView>(screen.ids.preview_body)
            .unwrap()
            .text(),
        diff
    );
    visual_snapshot(
        &mut screen,
        &mut text,
        "diff-preview",
        Size::new(1120.0, 780.0),
    );
}

#[test]
fn reuse_preview_and_summary_describe_the_selected_kind_in_both_directions() {
    for (source, mode, selected) in [
        (RunKind::Change, ReuseMode::Request, RunKind::Document),
        (RunKind::Change, ReuseMode::Request, RunKind::Research),
        (RunKind::Document, ReuseMode::Result, RunKind::Change),
    ] {
        let (mut screen, mut text) = prepared("change");
        let draft = prepared_reuse(&screen, source, mode);
        let id = await_reuse(&mut screen, &draft);
        screen.receive(Update::Reuse {
            request_id: id,
            result: Ok(draft),
        });
        screen
            .tree
            .update::<PopUpButton, _>(screen.ids.kind, |picker, cx| {
                picker.set_selected(
                    cx,
                    match selected {
                        RunKind::Document => 0,
                        RunKind::Research => 1,
                        RunKind::Change => 2,
                        RunKind::Conversation => unreachable!(),
                    },
                )
            });
        screen.set_area(screen.ids.objective, "今回選んだ種類で進める".into());
        screen.sync_chrome();
        assert!(
            matches!(screen.start_command().unwrap().0, Command::StartFromRun { kind, .. } if kind == selected)
        );
        let summary = label_text(&screen, screen.ids.reuse_labels[1]);
        assert_eq!(
            summary.contains("新しい worktree を作成"),
            selected == RunKind::Change
        );
        screen
            .act(Action::ReviewReuse(Page::Requests), &mut text)
            .unwrap();
        let body = screen
            .tree
            .get::<TextView>(screen.ids.preview_body)
            .unwrap()
            .text();
        assert!(body.contains(&format!("元の依頼の種類: {}", source.label())));
        assert!(body.contains(&format!("今回の依頼の種類: {}", selected.label())));
        assert_eq!(
            body.contains("送信すると現在の HEAD から新しい作業用 worktree を作ります"),
            selected == RunKind::Change
        );
    }
}

fn preview_fixture() -> (EmberScreen, TextStore, std::sync::mpsc::Receiver<Job>) {
    let (mut screen, text) = prepared("requests");
    let (feed, jobs) = Feed::fixture();
    screen.feed = Some(feed);
    screen.demo = false;
    screen.connected = true;
    screen.view.state.runs.push(ember::model::Run {
        id: "preview-source".into(),
        kind: RunKind::Document,
        scope: screen.scope.clone(),
        status: RunStatus::Completed,
        objective: "保存された文書".into(),
        answer: Some("保存された本文".into()),
        artifact: Some(ember::model::Artifact {
            path: "artifacts/preview-source.md".into(),
            title: "保存された文書".into(),
            digest: String::new(),
        }),
        ..Default::default()
    });
    screen.set_field(
        screen.ids.attachment_path,
        "/workspace/Noa/source.txt".into(),
    );
    (screen, text, jobs)
}

fn request_preview(screen: &mut EmberScreen, text: &mut TextStore, kind: &str) {
    let action = match kind {
        "artifact" => Action::Artifact("preview-source".into()),
        "export" => Action::Export,
        "attachment" => Action::PreviewFile,
        "handoff" => Action::PrepareHandoff("preview-source".into()),
        _ => panic!("unknown preview kind"),
    };
    screen.act(action, text).unwrap();
}

fn preview_update(job: Job, result: Result<String, String>) -> Update {
    match job {
        Job::Artifact {
            request_id, title, ..
        } => Update::Text {
            request_id,
            title,
            result,
        },
        Job::Export { request_id } => Update::Text {
            request_id,
            title: "保存データ".into(),
            result,
        },
        Job::PreviewFile {
            request_id,
            path,
            scope,
        } => Update::Attachment {
            request_id,
            scope,
            result: result.map(|text| Attachment {
                path,
                bytes: text.len() as u64,
                digest: ember::store::digest(text.as_bytes()),
                text,
                captured_at: 1,
            }),
        },
        Job::PrepareHandoff { request_id, .. } => Update::Handoff {
            request_id,
            result: result.map(|objective| feed::HandoffPreview {
                path: PathBuf::from("/ember/handoffs/preview-source.json"),
                title: "引継ぎ".into(),
                objective,
                repo: PathBuf::from("/workspace/Noa"),
            }),
        },
        _ => panic!("not a preview job"),
    }
}

#[test]
fn delayed_previews_do_not_replace_navigation_or_a_newer_preview() {
    for kind in ["artifact", "export", "attachment", "handoff"] {
        for changed in [
            "scope",
            "page",
            "project_request",
            "preview",
            "confirmation",
        ] {
            let (mut screen, mut text, jobs) = preview_fixture();
            request_preview(&mut screen, &mut text, kind);
            let job = jobs.try_recv().unwrap();
            match changed {
                "scope" => {
                    let previous = screen.scope.clone();
                    screen.scope = Scope::Global;
                    screen.sync_chrome();
                    screen.scope = previous;
                    screen.sync_chrome();
                }
                "page" => {
                    screen.act(Action::Page(Page::Memory), &mut text).unwrap();
                    screen.act(Action::Page(Page::Requests), &mut text).unwrap();
                }
                "project_request" => {
                    screen.set_field(screen.ids.project_path, "/next/project".into());
                    screen.act(Action::ApplyProject, &mut text).unwrap();
                }
                "preview" => {
                    screen.open_text("新しく開いた内容".into(), "保持するプレビュー".into(), "")
                }
                "confirmation" => {
                    screen.act(Action::ClearConversation, &mut text).unwrap();
                }
                _ => unreachable!(),
            }
            let before = screen
                .tree
                .get::<TextView>(screen.ids.preview_body)
                .unwrap()
                .text()
                .to_owned();
            screen.receive(preview_update(job, Ok("遅れて届いた内容".into())));
            assert_eq!(
                screen
                    .tree
                    .get::<TextView>(screen.ids.preview_body)
                    .unwrap()
                    .text(),
                before,
                "{kind}: {changed}"
            );
            if changed == "confirmation" {
                assert!(matches!(screen.preview, Some(Preview::Confirm(..))));
            } else if changed == "preview" {
                assert!(matches!(screen.preview, Some(Preview::Text)));
            } else {
                assert!(screen.preview.is_none(), "{kind}: {changed}");
            }
        }
    }
}

#[test]
fn delayed_preview_errors_do_not_replace_current_notices() {
    for kind in ["artifact", "export", "attachment", "handoff"] {
        let (mut screen, mut text, jobs) = preview_fixture();
        request_preview(&mut screen, &mut text, kind);
        let job = jobs.try_recv().unwrap();
        screen.act(Action::Page(Page::Settings), &mut text).unwrap();
        screen.notice = "現在の操作の案内".into();
        screen.receive(preview_update(job, Err("古い読込エラー".into())));
        assert_eq!(screen.notice, "現在の操作の案内", "{kind}");
        assert!(screen.preview.is_none());
    }
}

#[test]
fn a_preview_of_a_deleted_source_is_not_displayed() {
    for kind in ["artifact", "handoff"] {
        let (mut screen, mut text, jobs) = preview_fixture();
        request_preview(&mut screen, &mut text, kind);
        let job = jobs.try_recv().unwrap();
        let mut view = screen.view.clone();
        view.state.runs.retain(|run| run.id != "preview-source");
        screen.receive(Update::View(view));
        screen.receive(preview_update(job, Ok("削除済みの内容".into())));
        assert!(screen.preview.is_none(), "{kind}");
    }
}

#[test]
fn the_current_preview_request_still_opens_its_result() {
    for kind in ["artifact", "export", "attachment", "handoff"] {
        let (mut screen, mut text, jobs) = preview_fixture();
        request_preview(&mut screen, &mut text, kind);
        screen.receive(preview_update(
            jobs.try_recv().unwrap(),
            Ok("現在の内容".into()),
        ));
        assert_eq!(
            screen
                .tree
                .get::<TextView>(screen.ids.preview_body)
                .unwrap()
                .text(),
            "現在の内容",
            "{kind}"
        );
        assert!(screen.preview.is_some());
    }
}

#[test]
fn clearing_conversation_confirms_all_removed_data_in_the_selected_scope() {
    let (mut screen, mut text) = prepared("requests");
    screen.act(Action::ClearConversation, &mut text).unwrap();
    let body = screen
        .tree
        .get::<TextView>(screen.ids.preview_body)
        .unwrap()
        .text();
    assert!(body.contains(&scope_description(&screen.scope)));
    for removed in ["会話", "依頼", "成果物", "引継ぎ", "worktree"] {
        assert!(body.contains(removed), "missing deletion target: {removed}");
    }
    assert!(body.contains("記憶"));
    assert!(matches!(
        screen.preview,
        Some(Preview::Confirm(Command::ClearConversation { .. }, _))
    ));
}

#[test]
fn a_retried_memory_receipt_does_not_adopt_an_unseen_external_revision() {
    for reloaded in [false, true] {
        let (mut screen, _text) = prepared("memory");
        let memory = screen.view.state.memories[1].clone();
        screen.edit_memory(memory.clone());
        screen.pending = Some(Pending {
            id: "retried-memory-save".into(),
            command: Command::SaveMemory {
                id: Some(memory.id.clone()),
                expected_revision: Some(memory.revision),
                scope: memory.scope.clone(),
                text: memory.text.clone(),
            },
            completion: Completion::Memory {
                id: Some(memory.id.clone()),
                scope: memory.scope.clone(),
                text: memory.text.clone(),
            },
            in_flight: true,
        });
        // Our save reached revision +1, but its acknowledgement was lost.
        // Another window saved revision +2 before we retried the same receipt.
        let mut view = screen.view.clone();
        view.state.memories[1].revision = memory.revision + 2;
        view.state.memories[1].text = "別の画面で保存した文章".into();
        if reloaded {
            screen.edit_memory(view.state.memories[1].clone());
        }
        screen.set_area(screen.ids.memory_text, "保存待ちの間の新しい下書き".into());
        screen.receive(Update::Command {
            request_id: "retried-memory-save".into(),
            result: Ok(view),
        });
        assert_eq!(
            screen.area(screen.ids.memory_text),
            "保存待ちの間の新しい下書き"
        );
        assert_eq!(screen.memory_edit.as_deref(), Some(memory.id.as_str()));
        assert_eq!(
            screen.memory_revision,
            Some(memory.revision + if reloaded { 2 } else { 1 }),
            "the next save must detect an external revision unless the editor explicitly loaded it"
        );
    }
}

#[test]
fn current_preview_failures_are_visible_and_release_the_worker_slot() {
    for kind in ["artifact", "export", "attachment", "handoff"] {
        let (mut screen, mut text, jobs) = preview_fixture();
        request_preview(&mut screen, &mut text, kind);
        screen.receive(preview_update(
            jobs.try_recv().unwrap(),
            Err("今回の読込エラー".into()),
        ));
        assert_eq!(screen.notice, "今回の読込エラー", "{kind}");
        assert!(screen.preview_pending.is_none());
        assert!(screen.preview.is_none());
    }
}

#[test]
fn preview_reads_remain_bounded_until_an_invalidated_worker_replies() {
    let (mut screen, mut text, jobs) = preview_fixture();
    request_preview(&mut screen, &mut text, "artifact");
    let first = jobs.try_recv().unwrap();
    screen.act(Action::Page(Page::Settings), &mut text).unwrap();
    assert!(screen.act(Action::Export, &mut text).is_err());
    assert!(
        jobs.try_recv().is_err(),
        "navigation must not queue another read"
    );
    screen.receive(preview_update(first, Ok("以前の内容".into())));
    assert!(screen.preview_pending.is_none());
    request_preview(&mut screen, &mut text, "export");
    screen.receive(preview_update(
        jobs.try_recv().unwrap(),
        Ok("最新の内容".into()),
    ));
    assert_eq!(
        screen
            .tree
            .get::<TextView>(screen.ids.preview_body)
            .unwrap()
            .text(),
        "最新の内容"
    );
}

#[test]
fn an_older_preview_response_cannot_consume_the_current_request() {
    for failed in [false, true] {
        let (mut screen, mut text, jobs) = preview_fixture();
        request_preview(&mut screen, &mut text, "artifact");
        let old_id = screen.preview_pending.as_ref().unwrap().id.clone();
        screen.receive(preview_update(
            jobs.try_recv().unwrap(),
            Ok("最初の内容".into()),
        ));
        screen.act(Action::ClosePreview, &mut text).unwrap();
        request_preview(&mut screen, &mut text, "export");
        let current_id = screen.preview_pending.as_ref().unwrap().id.clone();
        screen.notice = "現在の読込を待機中".into();
        screen.receive(Update::Text {
            request_id: old_id,
            title: "古い結果".into(),
            result: if failed {
                Err("古いエラー".into())
            } else {
                Ok("古い内容".into())
            },
        });
        assert_eq!(screen.preview_pending.as_ref().unwrap().id, current_id);
        assert_eq!(screen.notice, "現在の読込を待機中");
        assert!(screen.preview.is_none());
        screen.receive(preview_update(
            jobs.try_recv().unwrap(),
            Ok("最新の内容".into()),
        ));
        assert_eq!(
            screen
                .tree
                .get::<TextView>(screen.ids.preview_body)
                .unwrap()
                .text(),
            "最新の内容"
        );
    }
}

#[test]
fn diff_and_other_preview_responses_respect_the_latest_selection_in_either_order() {
    for latest in ["artifact", "diff"] {
        for newest_first in [false, true] {
            let (mut screen, mut text, jobs) = preview_fixture();
            pending_diff(&mut screen);
            let (ordinary, diff) = if latest == "artifact" {
                request_preview(&mut screen, &mut text, "artifact");
                (
                    preview_update(jobs.try_recv().unwrap(), Ok("最新の内容".into())),
                    Update::ChangePreview {
                        request_id: "diff-request".into(),
                        result: Ok("以前の内容".into()),
                    },
                )
            } else {
                screen.diff_pending = None;
                request_preview(&mut screen, &mut text, "artifact");
                let ordinary = preview_update(jobs.try_recv().unwrap(), Ok("以前の内容".into()));
                screen
                    .act(Action::ChangePreview("run-source".into()), &mut text)
                    .unwrap();
                let Job::ChangePreview { request_id, .. } = jobs.try_recv().unwrap() else {
                    panic!("expected a diff request");
                };
                (
                    ordinary,
                    Update::ChangePreview {
                        request_id,
                        result: Ok("最新の内容".into()),
                    },
                )
            };
            let (older, newer) = if latest == "artifact" {
                (diff, ordinary)
            } else {
                (ordinary, diff)
            };
            if newest_first {
                screen.receive(newer);
                screen.receive(older);
            } else {
                screen.receive(older);
                screen.receive(newer);
            }
            assert_eq!(
                screen
                    .tree
                    .get::<TextView>(screen.ids.preview_body)
                    .unwrap()
                    .text(),
                "最新の内容",
                "latest {latest}, newest_first {newest_first}"
            );
            assert!(screen.preview_pending.is_none());
            assert!(screen.diff_pending.is_none());
        }
    }
}

#[test]
fn the_clear_confirmation_keeps_the_scope_and_delete_controls_at_both_sizes() {
    let (mut screen, mut text) = prepared("requests");
    screen.act(Action::ClearConversation, &mut text).unwrap();
    for size in [Size::new(1120.0, 780.0), Size::new(720.0, 640.0)] {
        screen.prepare(size, &mut text);
        let confirm = bounds(&screen, screen.ids.preview_confirm);
        assert!(confirm.x >= 0.0 && confirm.y >= 0.0);
        assert!(confirm.x + confirm.width <= size.width);
        assert!(confirm.y + confirm.height <= size.height);
        let body = screen
            .tree
            .get::<TextView>(screen.ids.preview_body)
            .unwrap()
            .text();
        assert!(body.contains(&scope_description(&screen.scope)));
        visual_snapshot(
            &mut screen,
            &mut text,
            "clear-conversation-confirmation",
            size,
        );
    }
}

#[test]
fn ordinary_receipts_preserve_drafts_after_a_scope_change() {
    for page in [Page::Conversation, Page::Requests] {
        let (mut screen, mut text, jobs) = preview_fixture();
        screen.page = page;
        let editor = if page == Page::Conversation {
            screen.ids.composer
        } else {
            screen.ids.objective
        };
        screen.set_area(editor, "Keep this draft".into());
        let attachment = Attachment {
            path: "/workspace/Noa/source.txt".into(),
            ..Default::default()
        };
        screen.attachments.push(attachment.clone());
        let action = if page == Page::Conversation {
            Action::Send
        } else {
            Action::Start
        };
        screen.act(action, &mut text).unwrap();
        let Job::Command { request_id, .. } = jobs.try_recv().unwrap() else {
            panic!("expected a command");
        };

        screen.scope = Scope::Global;
        screen.sync_chrome();
        // The user selects the same source for the new scope while the old
        // command's receipt is still in flight.
        screen.attachments = vec![attachment];
        screen.receive(Update::Command {
            request_id,
            result: Ok(screen.view.clone()),
        });
        assert!(screen.pending.is_none());
        assert_eq!(screen.area(editor), "Keep this draft", "{page:?}");
        assert_eq!(screen.attachment_paths(), ["/workspace/Noa/source.txt"]);
    }
}

#[test]
fn an_ordinary_receipt_preserves_a_new_request_kind_and_its_sources() {
    let (mut screen, mut text, jobs) = preview_fixture();
    screen.set_area(screen.ids.objective, "Keep this draft".into());
    screen.attachments.push(Attachment {
        path: "/workspace/Noa/source.txt".into(),
        ..Default::default()
    });
    assert_eq!(screen.selected_kind(), RunKind::Document);
    screen.act(Action::Start, &mut text).unwrap();
    let Job::Command { request_id, .. } = jobs.try_recv().unwrap() else {
        panic!("expected a command");
    };
    screen
        .tree
        .update::<PopUpButton, _>(screen.ids.kind, |picker, cx| picker.set_selected(cx, 1));
    screen.receive(Update::Command {
        request_id,
        result: Ok(screen.view.clone()),
    });
    assert!(screen.pending.is_none());
    assert_eq!(screen.selected_kind(), RunKind::Research);
    assert_eq!(screen.area(screen.ids.objective), "Keep this draft");
    assert_eq!(screen.attachment_paths(), ["/workspace/Noa/source.txt"]);
}

#[test]
fn ordinary_receipts_clear_unchanged_drafts_and_sources() {
    for page in [Page::Conversation, Page::Requests] {
        let (mut screen, mut text, jobs) = preview_fixture();
        screen.page = page;
        let editor = if page == Page::Conversation {
            screen.ids.composer
        } else {
            screen.ids.objective
        };
        screen.set_area(editor, "Accepted draft".into());
        screen.attachments.push(Attachment {
            path: "/workspace/Noa/source.txt".into(),
            ..Default::default()
        });
        let action = if page == Page::Conversation {
            Action::Send
        } else {
            Action::Start
        };
        screen.act(action, &mut text).unwrap();
        let Job::Command { request_id, .. } = jobs.try_recv().unwrap() else {
            panic!("expected a command");
        };
        screen.receive(Update::Command {
            request_id,
            result: Ok(screen.view.clone()),
        });
        assert!(screen.pending.is_none());
        assert!(screen.area(editor).is_empty(), "{page:?}");
        assert!(screen.attachments.is_empty(), "{page:?}");
    }
}

fn row_note(screen: &EmberScreen, button: WidgetId) -> String {
    let row = screen.tree.parent(button).unwrap();
    screen
        .tree
        .children(row)
        .iter()
        .filter(|id| !screen.tree.is_hidden(**id))
        .filter_map(|id| screen.tree.get::<Label>(*id))
        .map(|label| label.text().to_owned())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn a_disabled_action_says_why_beside_it_and_the_reason_goes_when_it_can_run() {
    let (mut screen, mut text) = prepared("conversation");
    let stop = button_with_label(&screen, "停止").expect("the running request has a stop button");
    assert!(!screen.tree.is_enabled(stop));
    assert!(row_note(&screen, stop).contains("デモ表示では実行できません"));
    let send = screen.ids.send;
    assert!(row_note(&screen, send).contains("デモ表示では実行できません"));

    screen.demo = false;
    screen.connected = false;
    screen.prepare(Size::new(1120.0, 780.0), &mut text);
    let stop = button_with_label(&screen, "停止").unwrap();
    assert!(!screen.tree.is_enabled(stop));
    assert!(
        row_note(&screen, stop).contains("エンバーのサービスに接続していないため"),
        "a live window without its service names that link"
    );

    screen.connected = true;
    screen.prepare(Size::new(1120.0, 780.0), &mut text);
    let stop = button_with_label(&screen, "停止").unwrap();
    assert!(screen.tree.is_enabled(stop));
    assert!(
        !row_note(&screen, stop).contains("ため"),
        "{}",
        row_note(&screen, stop)
    );
}

#[test]
fn a_held_run_says_why_it_cannot_be_deleted() {
    let (mut screen, mut text) = prepared("attention");
    screen.demo = false;
    screen.connected = true;
    screen.act(Action::Page(Page::Requests), &mut text).unwrap();
    screen.prepare(Size::new(1120.0, 780.0), &mut text);
    let held = screen
        .view
        .state
        .runs
        .iter()
        .find(|run| run.held && run.status.terminal())
        .map(|run| run.id.clone())
        .expect("the attention demo has a held run");
    let delete = screen
        .actions
        .iter()
        .find(|(_, action)| *action == Action::DeleteRun(held.clone()))
        .map(|(id, _)| *id)
        .expect("a terminal held run offers delete");
    assert!(!screen.tree.is_enabled(delete));
    assert!(row_note(&screen, delete).contains("削除できません"));
}

#[test]
fn the_pager_shows_only_when_there_is_another_page() {
    let (mut screen, mut text) = prepared("conversation");
    for id in [
        screen.ids.history_older,
        screen.ids.history_newer,
        screen.ids.history_latest,
    ] {
        assert!(screen.tree.is_hidden(id));
    }
    screen.view.state.messages = (0..130)
        .map(|index| ember::model::Message {
            id: format!("history-{index}"),
            scope: screen.scope.clone(),
            content: format!("history:{index}:end"),
            ..Default::default()
        })
        .collect();
    screen.refresh_needed = true;
    screen.prepare(Size::new(1120.0, 780.0), &mut text);
    assert!(!screen.tree.is_hidden(screen.ids.history_older));
    assert!(screen.tree.is_enabled(screen.ids.history_older));
    assert!(!screen.tree.is_enabled(screen.ids.history_newer));
}

#[test]
fn runs_that_need_a_person_carry_a_tag_and_the_footer_names_the_link() {
    let (mut screen, mut text) = prepared("error");
    screen.act(Action::Page(Page::Requests), &mut text).unwrap();
    screen.prepare(Size::new(1120.0, 780.0), &mut text);
    fn tags(screen: &EmberScreen, id: WidgetId, out: &mut Vec<String>) {
        if let Some(tag) = screen.tree.get::<crate::chrome::tag::Tag>(id) {
            out.push(tag.text().to_owned());
        }
        for child in screen.tree.children(id) {
            tags(screen, *child, out);
        }
    }
    let mut found = Vec::new();
    tags(&screen, screen.ids.request_list, &mut found);
    let waiting: Vec<String> = screen
        .view
        .state
        .runs
        .iter()
        .rev()
        .filter(|run| matches!(run.status, RunStatus::Failed | RunStatus::Uncertain))
        .map(|run| run.status.label().to_owned())
        .collect();
    assert!(!waiting.is_empty());
    assert_eq!(found, waiting, "the tag names the state itself");

    let badge = |screen: &EmberScreen| {
        (!screen.tree.is_hidden(screen.ids.status_bar.badge)).then(|| {
            screen
                .tree
                .get::<crate::chrome::tag::Tag>(screen.ids.status_bar.badge)
                .unwrap()
                .text()
                .to_owned()
        })
    };
    assert_eq!(badge(&screen).as_deref(), Some("デモ"));
    assert!(!label_text(&screen, screen.ids.status).contains("デモ"));
    screen.demo = false;
    screen.connected = false;
    screen.view.notice = None;
    screen.prepare(Size::new(1120.0, 780.0), &mut text);
    assert_eq!(badge(&screen).as_deref(), Some("未接続"));
    let notice = label_text(&screen, screen.ids.status_bar.notice);
    assert!(notice.contains("エンバーのサービス"), "{notice}");
    assert!(notice.contains("再接続"), "{notice}");
    screen.connected = true;
    screen.prepare(Size::new(1120.0, 780.0), &mut text);
    assert_eq!(badge(&screen), None);
}

#[test]
fn prepare_settles_when_nothing_changes() {
    let kinds = [
        "welcome",
        "conversation",
        "requests",
        "memory",
        "settings",
        "error",
        "change",
        "delegated",
        "attention",
    ];
    let sizes = [Size::new(1280.0, 800.0), Size::new(720.0, 640.0)];
    for kind in kinds {
        for page in [None].into_iter().chain(Page::ALL.map(Some)) {
            for size in sizes {
                let mut screen = EmberScreen::demo(kind, None);
                let mut text = TextStore::new(Default::default());
                if let Some(page) = page {
                    screen.act(Action::Page(page), &mut text).unwrap();
                }
                let mut changed = 0;
                while screen.prepare(size, &mut text) {
                    changed += 1;
                    assert!(changed < 5, "{kind} {page:?} {size:?} never settles");
                }
                assert!(
                    !screen.tree.wants_animation_frame(),
                    "{kind} {page:?} {size:?}"
                );
                assert!(!screen.prepare(size, &mut text));
            }
        }
    }
}

/// Whether all of `id` is drawn inside the window and every scroll view around it.
fn wholly_visible(screen: &EmberScreen, id: WidgetId) -> bool {
    let (Some(drawn), Some(whole)) = (screen.tree.visible_rect(id), screen.tree.window_rect(id))
    else {
        return false;
    };
    (drawn.width - whole.width).abs() < 0.5 && (drawn.height - whole.height).abs() < 0.5
}

#[test]
fn a_run_that_waits_on_a_person_shows_its_state_and_next_step_in_the_smallest_window() {
    let size = Size::new(720.0, 640.0);
    for kind in ["attention", "error"] {
        let (mut screen, mut text) = prepared(kind);
        screen.act(Action::Page(Page::Requests), &mut text).unwrap();
        screen.prepare(size, &mut text);
        let run = screen
            .view
            .state
            .runs
            .iter()
            .rev()
            .find(|run| {
                screen.activity_run_matches(run, ActivityFilter::All)
                    && matches!(run.status, RunStatus::Failed | RunStatus::Uncertain)
            })
            .expect("the demo has a run that needs a person")
            .clone();
        let mut tags = Vec::new();
        fn find_tags(screen: &EmberScreen, id: WidgetId, out: &mut Vec<WidgetId>) {
            if screen.tree.get::<crate::chrome::tag::Tag>(id).is_some() {
                out.push(id);
            }
            for child in screen.tree.children(id) {
                find_tags(screen, *child, out);
            }
        }
        find_tags(&screen, screen.ids.request_list, &mut tags);
        let tag = tags[0];
        assert_eq!(
            screen
                .tree
                .get::<crate::chrome::tag::Tag>(tag)
                .unwrap()
                .text(),
            run.status.label()
        );
        assert!(wholly_visible(&screen, tag), "{kind}: the state tag");
        let next = screen
            .actions
            .iter()
            .find(|(id, action)| {
                !screen.hidden(*id)
                    && matches!(action,
                        Action::ResolveChange(id) | Action::FocusRun(id)
                        | Action::PrepareReuse(id, _) if *id == run.id)
            })
            .map(|(id, _)| *id)
            .expect("the run offers its next step");
        assert!(wholly_visible(&screen, next), "{kind}: its next step");
        assert!(
            screen.tree.accessible_label(next).is_some_and(|name| {
                let subject = run
                    .artifact
                    .as_ref()
                    .map_or(run.objective.as_str(), |artifact| artifact.title.as_str());
                name.contains(&subject.chars().take(20).collect::<String>())
            }),
            "{kind}: the button names its run"
        );
        assert_laid_out(&screen, screen.ids.shell, size, kind);
    }
}

#[test]
fn the_request_form_opens_on_request_keeps_a_draft_and_closes_after_sending() {
    let (mut screen, mut text) = prepared("requests");
    screen.act(Action::Page(Page::Requests), &mut text).unwrap();
    assert!(
        screen.hidden(screen.ids.objective),
        "closed while the list has runs"
    );
    assert!(!screen.hidden(screen.ids.new_request));
    screen.act(Action::NewRequest, &mut text).unwrap();
    assert!(!screen.hidden(screen.ids.objective));
    assert_eq!(screen.tree.focused(), Some(screen.ids.objective));
    screen.set_area(screen.ids.objective, "下書き".into());
    screen.act(Action::CloseRequestForm, &mut text).unwrap();
    assert!(
        !screen.hidden(screen.ids.objective),
        "a draft keeps the form open"
    );
    assert!(screen.hidden(screen.ids.close_request));
    screen.demo = false;
    screen.connected = true;
    screen.pending = Some(Pending {
        id: "start-1".into(),
        command: Command::StartRun {
            kind: screen.selected_kind(),
            objective: "下書き".into(),
            scope: screen.scope.clone(),
            attachments: vec![],
        },
        completion: Completion::Objective("下書き".into(), vec![]),
        in_flight: true,
    });
    let view = screen.view.clone();
    screen.receive(Update::Command {
        request_id: "start-1".into(),
        result: Ok(view),
    });
    screen.prepare(Size::new(720.0, 640.0), &mut text);
    assert!(
        screen.hidden(screen.ids.objective),
        "sent: the list shows again"
    );

    let (mut screen, mut text) = prepared("welcome");
    screen.act(Action::Page(Page::Requests), &mut text).unwrap();
    assert!(
        !screen.hidden(screen.ids.objective),
        "with nothing to list, the form is the page"
    );
}

#[test]
fn deleting_a_memory_is_confirmed_and_escape_returns_to_its_button() {
    let (mut screen, mut text) = prepared("memory");
    screen.demo = false;
    screen.connected = true;
    screen.prepare(Size::new(720.0, 640.0), &mut text);
    let memory = screen.view.state.memories[0].clone();
    let delete = screen
        .actions
        .iter()
        .find(|(_, action)| *action == Action::DeleteMemory(memory.id.clone()))
        .map(|(id, _)| *id)
        .unwrap();
    assert!(
        screen
            .tree
            .accessible_label(delete)
            .is_some_and(|name| name.contains(&memory.text))
    );
    screen.tree.set_focus(Some(delete));
    screen
        .act(Action::DeleteMemory(memory.id.clone()), &mut text)
        .unwrap();
    assert!(
        screen.pending.is_none(),
        "nothing is deleted before the confirmation"
    );
    assert!(matches!(
        screen.preview,
        Some(Preview::Confirm(Command::DeleteMemory { .. }, _))
    ));
    screen.prepare(Size::new(720.0, 640.0), &mut text);
    use noa_gpui_core::Widget;
    let confirm = screen
        .tree
        .get::<Button>(screen.ids.preview_confirm)
        .unwrap();
    assert_eq!(confirm.label(), "記憶を削除");
    assert!(confirm.key_equivalent().is_none(), "never bound to Return");
    assert_eq!(screen.tree.focused(), Some(screen.ids.preview_back));
    screen.dispatch(
        Event::KeyDown {
            key: Key::Escape,
            modifiers: Modifiers::default(),
        },
        &mut text,
    );
    assert!(screen.preview.is_none());
    assert_eq!(screen.tree.focused(), Some(delete));
    assert!(screen.pending.is_none());
}

#[test]
fn command_f_opens_the_search_and_escape_clears_and_closes_it() {
    let (mut screen, mut text) = prepared("requests");
    screen.act(Action::Page(Page::Requests), &mut text).unwrap();
    assert!(screen.hidden(screen.ids.activity_search));
    let key = |key, command| Event::KeyDown {
        key,
        modifiers: Modifiers {
            command,
            ..Default::default()
        },
    };
    screen.dispatch(key(Key::Char('f'), true), &mut text);
    assert!(!screen.hidden(screen.ids.activity_search));
    assert_eq!(screen.tree.focused(), Some(screen.ids.activity_search));
    screen.set_field(screen.ids.activity_search, "設計".into());
    screen.dispatch(key(Key::Enter, false), &mut text);
    assert_eq!(screen.activity_query, "設計");
    screen.dispatch(key(Key::Escape, false), &mut text);
    assert!(screen.activity_query.is_empty());
    assert!(screen.hidden(screen.ids.activity_search));
    assert_eq!(
        screen.tree.focused(),
        Some(screen.ids.activity_search_toggle)
    );
}

#[test]
fn the_settings_save_says_why_it_cannot_be_pressed() {
    let (mut screen, mut text) = prepared("settings");
    screen.demo = false;
    screen.connected = true;
    screen.prepare(Size::new(720.0, 640.0), &mut text);
    assert!(!screen.tree.is_enabled(screen.ids.settings_save));
    assert!(row_note(&screen, screen.ids.settings_save).contains("変更はありません"));
    pick_agent(&mut screen, AgentKind::Codex);
    screen.prepare(Size::new(720.0, 640.0), &mut text);
    assert!(screen.tree.is_enabled(screen.ids.settings_save));
    assert!(row_note(&screen, screen.ids.settings_save).is_empty());
    let mut saved = screen.view.state.settings.clone();
    saved.agent = AgentKind::Codex;
    screen.pending = Some(Pending {
        id: "settings-1".into(),
        command: Command::UpdateSettings {
            settings: saved.clone(),
        },
        completion: Completion::Settings(saved.clone()),
        in_flight: true,
    });
    let mut view = screen.view.clone();
    view.state.settings = saved;
    screen.receive(Update::Command {
        request_id: "settings-1".into(),
        result: Ok(view),
    });
    screen.prepare(Size::new(720.0, 640.0), &mut text);
    assert!(row_note(&screen, screen.ids.settings_save).contains("保存しました"));
}

#[test]
fn the_welcome_is_read_from_its_top_in_a_short_window() {
    let (mut screen, mut text) = prepared("welcome");
    let size = Size::new(720.0, 640.0);
    while screen.prepare(size, &mut text) {}
    let greeting = label_with_text(&screen, screen.ids.history, "今日は、何を進めましょう。")
        .expect("the welcome greets");
    assert!(wholly_visible(&screen, greeting));
    assert_eq!(
        screen
            .tree
            .get::<ScrollView>(screen.ids.history_scroll)
            .unwrap()
            .offset(),
        0.0
    );
}

fn tab_title(screen: &EmberScreen, page: Page) -> String {
    let tab = screen.ids.navigation_buttons[page.index()];
    screen.tree.get::<Button>(tab).unwrap().label().to_owned()
}

fn hidden_attention(screen: &EmberScreen) -> Option<String> {
    (!screen.hidden(screen.ids.activity_hidden)).then(|| {
        screen
            .tree
            .get::<crate::chrome::tag::Tag>(screen.ids.activity_hidden_tag)
            .unwrap()
            .text()
            .to_owned()
    })
}

#[test]
fn a_search_does_not_hide_the_attention_count_and_one_press_shows_what_it_hides() {
    let (mut screen, mut text) = prepared("attention");
    let size = Size::new(720.0, 640.0);
    let waiting: Vec<String> = screen
        .view
        .state
        .runs
        .iter()
        .filter(|run| ActivityFilter::NeedsAttention.matches(run.status))
        .map(|run| run.objective.clone())
        .collect();
    assert_eq!(waiting.len(), 2);
    assert_eq!(
        tab_title(&screen, Page::Requests),
        "アクティビティ · 要確認 2"
    );
    assert_eq!(hidden_attention(&screen), None);

    screen.set_field(screen.ids.activity_search, "zzzz".into());
    screen.act(Action::SearchActivity, &mut text).unwrap();
    screen
        .act(Action::Page(Page::Conversation), &mut text)
        .unwrap();
    assert_eq!(
        tab_title(&screen, Page::Requests),
        "アクティビティ · 要確認 2",
        "a search on another page does not hide work waiting on the person"
    );
    screen.act(Action::Page(Page::Requests), &mut text).unwrap();
    while screen.prepare(size, &mut text) {}
    assert_eq!(hidden_attention(&screen).as_deref(), Some("要確認 2件"));
    assert!(wholly_visible(&screen, screen.ids.activity_show_attention));

    // A search that finds one of them says only the other is hidden.
    screen.set_field(screen.ids.activity_search, "ctl の help".into());
    screen.act(Action::SearchActivity, &mut text).unwrap();
    assert_eq!(hidden_attention(&screen).as_deref(), Some("要確認 1件"));
    assert_eq!(
        tab_title(&screen, Page::Requests),
        "アクティビティ · 要確認 2"
    );

    screen.act(Action::ShowAttention, &mut text).unwrap();
    assert!(screen.activity_query.is_empty());
    assert_eq!(screen.activity_filter, ActivityFilter::NeedsAttention);
    assert!(screen.hidden(screen.ids.activity_search_row));
    assert_eq!(hidden_attention(&screen), None);
    let cards = labels_below(&screen, screen.ids.request_list);
    for objective in &waiting {
        assert!(cards.contains(objective.as_str()), "{objective}: {cards}");
    }
    assert_eq!(
        screen.tree.focused(),
        Some(screen.ids.activity_filters[3]),
        "focus lands on the 要確認 filter it switched to"
    );
}

fn preview_text(screen: &EmberScreen) -> String {
    screen
        .tree
        .get::<TextView>(screen.ids.preview_body)
        .unwrap()
        .text()
        .to_owned()
}

fn confirm_name(screen: &EmberScreen) -> String {
    screen
        .tree
        .accessible_label(screen.ids.preview_confirm)
        .unwrap_or_default()
        .to_owned()
}

#[test]
fn a_delete_confirmation_names_what_it_deletes_in_its_body_and_its_button() {
    let (mut screen, mut text, _jobs) = preview_fixture();
    let size = Size::new(720.0, 640.0);
    let mut twin = screen.view.state.runs.last().unwrap().clone();
    twin.id = "preview-twin".into();
    screen.view.state.runs.push(twin);

    // Two runs read 「保存された文書」: the short id tells them apart.
    screen
        .act(Action::DeleteRun("preview-source".into()), &mut text)
        .unwrap();
    screen.prepare(size, &mut text);
    let body = preview_text(&screen);
    assert!(
        body.contains("「保存された文書」(preview-source)"),
        "{body}"
    );
    assert!(!body.contains("preview-twin"), "{body}");
    let name = confirm_name(&screen);
    assert!(name.starts_with("依頼と成果物を削除"), "{name}");
    assert!(
        name.contains("「保存された文書」(preview-source)"),
        "{name}"
    );
    for size in [size, Size::new(1280.0, 800.0)] {
        visual_snapshot(&mut screen, &mut text, "delete-run-confirmation", size);
    }
    screen.act(Action::ClosePreview, &mut text).unwrap();

    // A title of its own needs no id.
    screen
        .view
        .state
        .runs
        .retain(|run| run.id != "preview-twin");
    screen
        .act(Action::DeleteRun("preview-source".into()), &mut text)
        .unwrap();
    screen.prepare(size, &mut text);
    assert!(preview_text(&screen).contains("対象: 「保存された文書」\n"));
    assert_eq!(
        confirm_name(&screen),
        "依頼と成果物を削除: 「保存された文書」"
    );
    screen.act(Action::ClosePreview, &mut text).unwrap();

    let memory = screen.view.state.memories[0].clone();
    screen
        .act(Action::DeleteMemory(memory.id.clone()), &mut text)
        .unwrap();
    screen.prepare(size, &mut text);
    let name = confirm_name(&screen);
    assert!(name.starts_with("記憶を削除: 「"), "{name}");
    assert!(name.contains(&memory.text), "{name}");
    assert!(
        !name.contains(&memory.id),
        "a memory of its own needs no id"
    );
    screen.act(Action::ClosePreview, &mut text).unwrap();

    screen.act(Action::ClearConversation, &mut text).unwrap();
    screen.prepare(size, &mut text);
    assert_eq!(
        confirm_name(&screen),
        format!("会話と依頼を削除: {}", scope_description(&screen.scope))
    );
}

#[test]
fn a_held_space_or_return_never_confirms_and_leaving_drops_the_confirmation() {
    let (mut screen, mut text, jobs) = preview_fixture();
    let size = Size::new(720.0, 640.0);
    screen.refresh_needed = true;
    screen.prepare(size, &mut text);
    let key = |key| Event::KeyDown {
        key,
        modifiers: Modifiers::default(),
    };
    let delete = screen
        .actions
        .iter()
        .find(|(_, action)| *action == Action::DeleteRun("preview-source".into()))
        .map(|(id, _)| *id)
        .unwrap();
    screen.tree.set_focus(Some(delete));
    // Space held down repeats its key-down: it arms, then cancels, never confirms.
    for press in 0..9 {
        screen.dispatch(key(Key::Space), &mut text);
        screen.prepare(size, &mut text);
        if press % 2 == 0 {
            assert!(matches!(screen.preview, Some(Preview::Confirm(..))));
            assert_eq!(screen.tree.focused(), Some(screen.ids.preview_back));
        } else {
            assert!(screen.preview.is_none());
            assert_eq!(screen.tree.focused(), Some(delete));
        }
    }
    assert!(jobs.try_recv().is_err(), "a held Space sends nothing");

    // Return does not confirm, even on the confirming button.
    screen.tree.set_focus(Some(screen.ids.preview_confirm));
    screen.dispatch(key(Key::Enter), &mut text);
    assert!(matches!(screen.preview, Some(Preview::Confirm(..))));
    assert!(jobs.try_recv().is_err(), "Return sends nothing");

    // Another tab, another scope, or a target that is gone drops it.
    screen.act(Action::Page(Page::Memory), &mut text).unwrap();
    assert!(screen.preview.is_none());
    screen.act(Action::Page(Page::Requests), &mut text).unwrap();
    screen
        .act(Action::DeleteRun("preview-source".into()), &mut text)
        .unwrap();
    screen.select_scope(0);
    assert!(screen.preview.is_none(), "a scope change drops it");
    screen.select_scope(1);
    screen
        .act(Action::DeleteRun("preview-source".into()), &mut text)
        .unwrap();
    let mut view = screen.view.clone();
    view.state.runs.retain(|run| run.id != "preview-source");
    screen.receive(Update::View(view.clone()));
    assert!(screen.preview.is_none(), "the target went away");
    assert!(jobs.try_recv().is_err());

    // One press sends exactly the named run, and the confirmation is used up.
    screen.receive(Update::View({
        let mut view = view;
        view.state.runs = screen.view.state.runs.clone();
        view.state.runs.push(ember::model::Run {
            id: "preview-source".into(),
            kind: RunKind::Document,
            scope: screen.scope.clone(),
            status: RunStatus::Completed,
            objective: "保存された文書".into(),
            ..Default::default()
        });
        view
    }));
    screen
        .act(Action::DeleteRun("preview-source".into()), &mut text)
        .unwrap();
    screen.act(Action::Confirm, &mut text).unwrap();
    match jobs.try_recv() {
        Ok(Job::Command {
            intent: Command::DeleteRun { run_id },
            ..
        }) => assert_eq!(run_id, "preview-source"),
        _ => panic!("the confirmed deletion is sent"),
    }
    assert!(screen.preview.is_none());
    screen.act(Action::Confirm, &mut text).unwrap();
    assert!(
        jobs.try_recv().is_err(),
        "a second press sends nothing more"
    );
}
