// Included in ui::tests, sharing its native event/fixture harness.

fn history_query(h: &mut Harness, value: &str) {
    let field = h.screen.start.history_query;
    h.screen.tree.set_focus(Some(field));
    h.screen.dispatch(
        Event::KeyDown {
            key: noa_gpui_core::Key::Char('a'),
            modifiers: noa_gpui_core::Modifiers {
                ctrl: true,
                command: true,
                ..Default::default()
            },
        },
        &mut h.text,
    );
    if value.is_empty() {
        press(&mut h.screen, &mut h.text, noa_gpui_core::Key::Backspace);
    } else {
        h.screen.dispatch(Event::Text(value.into()), &mut h.text);
    }
    h.screen.prepare(window(), &mut h.text);
}

fn history_state(h: &mut Harness, index: usize) {
    let popup = h.screen.start.history_state;
    h.screen.tree.set_focus(Some(popup));
    let current = h.screen.tree.get::<PopUpButton>(popup).unwrap().selected();
    let key = if current < index {
        noa_gpui_core::Key::ArrowDown
    } else {
        noa_gpui_core::Key::ArrowUp
    };
    for _ in 0..current.abs_diff(index) {
        press(&mut h.screen, &mut h.text, key);
    }
    h.screen.prepare(window(), &mut h.text);
}

fn open_history_count(screen: &Discussion) -> usize {
    screen
        .actions
        .iter()
        .filter(|(_, action)| matches!(action, Action::Open(_)))
        .count()
}

#[test]
fn history_search_combines_case_insensitive_terms_with_the_state_filter() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    h.deliver(None);
    let mut history = crate::demo::history();
    history.retain(|summary| summary.state.is_ok());
    history.truncate(2);
    history[0].state.as_mut().unwrap().topic = "SQLite の移行方針".into();
    history[0].state.as_mut().unwrap().closed = false;
    history[1].state.as_mut().unwrap().topic = "SQLite のコスト".into();
    history[1].state.as_mut().unwrap().closed = true;
    h.list(history.clone());
    assert_eq!(open_history_count(&h.screen), 2);
    history_query(&mut h, "  SQLITE  ");
    assert_eq!(open_history_count(&h.screen), 2);
    history_state(&mut h, 2);
    assert_eq!(open_history_count(&h.screen), 1);
    assert!(has_widget_for(
        &h.screen,
        &Action::Open(history[1].dir.clone())
    ));
    history_query(&mut h, "sqlite 移行");
    assert_eq!(open_history_count(&h.screen), 0);
    assert!(
        labels_under(&h.screen.tree, h.screen.start.history)
            .iter()
            .any(|s| s.contains("条件に一致する議論がありません"))
    );
    history_state(&mut h, 1);
    assert_eq!(open_history_count(&h.screen), 1);
    history_query(&mut h, history[0].id.as_str());
    assert_eq!(open_history_count(&h.screen), 1);
}

#[test]
fn history_refresh_preserves_search_focus_query_and_state_without_starting_agents() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    h.deliver(None);
    h.list(crate::demo::history());
    h.set_text(h.screen.start.topic, "まだ開始しない議題");
    history_state(&mut h, 2);
    history_query(&mut h, "SQLite");
    let query = h.screen.start.history_query;
    h.list(crate::demo::history());
    h.deliver(None);
    assert_eq!(h.screen.tree.focused(), Some(query));
    assert_eq!(
        h.screen
            .tree
            .get::<noa_gpui_core::widgets::TextField>(query)
            .unwrap()
            .text(),
        "SQLite"
    );
    assert_eq!(
        h.screen
            .tree
            .get::<PopUpButton>(h.screen.start.history_state)
            .unwrap()
            .selected(),
        2
    );
    press(&mut h.screen, &mut h.text, noa_gpui_core::Key::Enter);
    assert!(h.drain().is_empty());
}

#[test]
fn damaged_history_is_searchable_by_id_and_keeps_its_error_visible() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    h.deliver(None);
    let mut history = crate::demo::history();
    history.truncate(1);
    history[0].state = Err("破損したログ".into());
    h.list(history.clone());
    history_query(&mut h, history[0].id.as_str());
    assert!(
        labels_under(&h.screen.tree, h.screen.start.history)
            .iter()
            .any(|s| s.contains("破損したログ"))
    );
    assert_eq!(open_history_count(&h.screen), 0);
}

fn completed_source() -> Session {
    let mut session = crate::demo::session();
    session.closed = true;
    session.workdir = Some(std::env::temp_dir());
    session.user_max_rounds = Some(7);
    session.max_rounds = Some(10);
    session.moderator.setup.model = Some("opus".into());
    session.moderator.setup.effort = Some("high".into());
    session.panelists[1].kind = session.panelists[0].kind;
    session.panelists[1].setup.model = Some("sonnet".into());
    session.rev += 1;
    session
}

#[test]
fn settings_reuse_waits_for_navigation_then_restores_models_panel_order_and_user_budget() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    let source = completed_source();
    h.deliver_with(
        Link::Stored(demo_dir(source.id.as_str())),
        Some(source.clone()),
    );
    open_tools(&mut h.screen, &mut h.text);
    let reuse = widget_for(&h.screen, &Action::ReuseSettings);
    click(&mut h.screen, &mut h.text, reuse);
    assert_eq!(h.drain(), vec![Command::NewDiscussion]);
    assert_eq!(*h.screen.session.as_ref().unwrap().as_ref(), source);
    h.deliver(None);
    let form = start::read(&h.screen.tree, &h.screen.start);
    assert_eq!(form.topic, source.topic);
    assert_eq!(
        form.workdir,
        source.workdir.as_ref().unwrap().display().to_string()
    );
    assert_eq!(
        form.max_rounds, 7,
        "the user's budget, not the moderator's extended one"
    );
    assert_eq!(form.moderator.setup, source.moderator.setup);
    assert_eq!(form.panel.len(), source.panelists.len());
    for (choice, participant) in form.panel.iter().zip(&source.panelists) {
        assert_eq!(choice.kind, participant.kind);
        assert_eq!(choice.setup, participant.setup);
    }
    assert!(h.screen.follow_up.is_none());
    assert_eq!(h.screen.tree.focused(), Some(h.screen.start.topic));
    assert!(h.drain().is_empty());
}

#[test]
fn follow_up_previews_a_frozen_result_and_starts_only_after_an_explicit_new_question() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    let source = completed_source();
    h.deliver(Some(source.clone()));
    open_tools(&mut h.screen, &mut h.text);
    let follow = widget_for(&h.screen, &Action::FollowUp);
    h.screen.tree.set_focus(Some(follow));
    press(&mut h.screen, &mut h.text, noa_gpui_core::Key::Space);
    assert_eq!(h.drain(), vec![Command::NewDiscussion]);
    h.deliver(None);
    assert_eq!(start::read(&h.screen.tree, &h.screen.start).topic, "");
    assert!(!h.screen.tree.is_hidden(h.screen.start.context));
    let context = h.screen.follow_up.clone().unwrap();
    assert_eq!(context.session_id, source.id);
    assert_eq!(context.source_rev, source.rev);
    h.screen.run(Action::ToggleContext, &mut h.text);
    assert!(
        labels_under(&h.screen.tree, h.screen.start.context).contains(&context.result_markdown)
    );
    h.screen.run(Action::Start, &mut h.text);
    assert!(
        h.drain().is_empty(),
        "blank follow-up question cannot start agents"
    );
    h.set_text(h.screen.start.topic, "移行コストを抑える方法を検討");
    h.screen.run(Action::Start, &mut h.text);
    assert!(
        matches!(h.drain().as_slice(), [Command::Start { topic, follow_up: Some(saved), auto: None, .. }]
        if topic == "移行コストを抑える方法を検討" && saved.as_ref() == &context)
    );
    assert_eq!(source.topic, context.source_topic);
}

#[test]
fn clearing_follow_up_context_keeps_the_new_question_and_regular_new_sessions_do_not_inherit_it() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    h.deliver(Some(completed_source()));
    h.screen.run(Action::FollowUp, &mut h.text);
    h.drain();
    h.deliver(None);
    h.set_text(h.screen.start.topic, "別の問い");
    h.screen.run(Action::ClearContext, &mut h.text);
    assert!(h.screen.follow_up.is_none());
    assert_eq!(
        start::read(&h.screen.tree, &h.screen.start).topic,
        "別の問い"
    );
    assert!(h.screen.tree.is_hidden(h.screen.start.context));
    h.screen.run(Action::Start, &mut h.text);
    assert!(matches!(
        h.drain().as_slice(),
        [Command::Start {
            follow_up: None,
            ..
        }]
    ));
    h.deliver(Some(completed_source()));
    h.screen.run(Action::NewDiscussion, &mut h.text);
    h.drain();
    h.deliver(None);
    assert!(h.screen.follow_up.is_none());
    assert_eq!(start::read(&h.screen.tree, &h.screen.start).topic, "");
}

#[test]
fn reuse_fits_unavailable_agents_and_never_steals_a_running_discussion() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    h.deliver(Some(crate::demo::session()));
    h.screen.run(Action::FollowUp, &mut h.text);
    h.screen.run(Action::ReuseSettings, &mut h.text);
    assert!(h.drain().is_empty());
    assert!(!has_widget_for(&h.screen, &Action::FollowUp));
    h.deliver(Some(completed_source()));
    h.installed(Installed::Found(vec![AgentKind::Codex]));
    h.screen.run(Action::ReuseSettings, &mut h.text);
    h.drain();
    h.deliver(None);
    assert_eq!(panel_kinds(&h), [AgentKind::Codex]);
    assert!(
        h.screen
            .toasts
            .iter()
            .any(|s| s.contains("インストールされていないため除外"))
    );
}

#[test]
fn snapshots_do_not_offer_or_execute_session_reuse() {
    let mut screen = Discussion::of_stored(demo_dir("saved"), completed_source());
    let mut text = TextStore::new(Default::default());
    screen.prepare(window(), &mut text);
    screen.run(Action::ReuseSettings, &mut text);
    screen.run(Action::FollowUp, &mut text);
    assert!(screen.session.is_some());
    assert!(screen.pending_reuse.is_none());
    assert!(!has_widget_for(&screen, &Action::FollowUp));
    assert!(!has_widget_for(&screen, &Action::ReuseSettings));
}

#[test]
fn reused_round_budgets_above_fifty_are_preserved() {
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    let mut source = completed_source();
    source.user_max_rounds = Some(53);
    source.max_rounds = Some(53);
    h.deliver(Some(source));
    h.screen.run(Action::ReuseSettings, &mut h.text);
    h.drain();
    h.deliver(None);
    assert_eq!(start::read(&h.screen.tree, &h.screen.start).max_rounds, 53);
    h.screen.run(Action::Start, &mut h.text);
    assert!(matches!(
        h.drain().as_slice(),
        [Command::Start {
            max_rounds: Some(53),
            ..
        }]
    ));
}

struct HandoffRepo(std::path::PathBuf);

impl HandoffRepo {
    fn new() -> Self {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "noa-discussion-ui-tasks-{}-{}",
            std::process::id(),
            N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).unwrap();
        let output = std::process::Command::new("git")
            .args(["init", "--quiet"])
            .arg(&path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Self(path)
    }

    fn task_files(&self) -> Vec<std::path::PathBuf> {
        std::fs::read_dir(self.0.join(".noa/tasks"))
            .into_iter()
            .flatten()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|e| e == "md"))
            .collect()
    }
}

impl Drop for HandoffRepo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn wait_for_task(h: &mut Harness) {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(8);
    while h.screen.task_transfer.busy() && std::time::Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_millis(10));
        h.screen.prepare(window(), &mut h.text);
    }
    assert!(!h.screen.task_transfer.busy(), "task job did not finish");
}

#[test]
fn a_stored_action_can_be_previewed_cancelled_and_saved_once_without_running_an_agent() {
    let repo = HandoffRepo::new();
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    let mut source = completed_source();
    source.workdir = Some(repo.0.clone());
    let action_text = source.minutes.actions[0].text.clone();
    h.deliver_with(Link::Stored(demo_dir("source")), Some(source.clone()));
    assert!(has_widget_for(&h.screen, &Action::PreviewTask(0)));
    h.screen.run(Action::PreviewTask(0), &mut h.text);
    wait_for_task(&mut h);
    assert!(has_widget_for(&h.screen, &Action::SaveTask));
    assert!(
        !repo.0.join(".noa").exists(),
        "preview must not create files"
    );
    let labels = labels_under(&h.screen.tree, h.screen.minutes_host).join("\n");
    assert!(labels.contains(&action_text));
    assert!(labels.contains(&repo.0.display().to_string()));
    assert!(
        !labels.contains("discussion-source:"),
        "private storage metadata is not a user decision"
    );
    h.screen.run(Action::CancelTask, &mut h.text);
    assert!(!h.screen.task_transfer.visible());
    assert!(!repo.0.join(".noa").exists());

    h.screen.run(Action::PreviewTask(0), &mut h.text);
    wait_for_task(&mut h);
    h.screen.run(Action::SaveTask, &mut h.text);
    h.screen.run(Action::SaveTask, &mut h.text); // double activation is ignored
    wait_for_task(&mut h);
    let files = repo.task_files();
    assert_eq!(files.len(), 1);
    assert!(
        std::fs::read_to_string(&files[0])
            .unwrap()
            .contains(&action_text)
    );
    assert!(has_widget_for(&h.screen, &Action::OpenTask));
    assert!(h.drain().is_empty(), "no Start/Implement command is sent");
    assert_eq!(*h.screen.session.as_ref().unwrap().as_ref(), source);

    let edited = format!(
        "{}\nUser note\n",
        std::fs::read_to_string(&files[0])
            .unwrap()
            .replace("state: open", "state: closed")
    );
    std::fs::write(&files[0], &edited).unwrap();
    h.screen.run(Action::CancelTask, &mut h.text);
    h.screen.run(Action::PreviewTask(0), &mut h.text);
    wait_for_task(&mut h);
    h.screen.run(Action::SaveTask, &mut h.text);
    wait_for_task(&mut h);
    assert_eq!(repo.task_files().len(), 1);
    assert_eq!(std::fs::read_to_string(&files[0]).unwrap(), edited);
    assert!(
        h.screen
            .toasts
            .iter()
            .any(|s| s.starts_with("作成済みのタスクを使用します"))
    );
}

#[test]
fn a_failed_task_preview_explains_the_problem_and_can_be_retried() {
    let repo = HandoffRepo::new();
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    let mut source = completed_source();
    source.workdir = None;
    h.deliver(Some(source.clone()));
    h.screen.run(Action::PreviewTask(0), &mut h.text);
    wait_for_task(&mut h);
    assert!(!has_widget_for(&h.screen, &Action::SaveTask));
    assert!(
        labels_under(&h.screen.tree, h.screen.minutes_host)
            .iter()
            .any(|s| s.contains("Git リポジトリ"))
    );
    source.workdir = Some(repo.0.clone());
    source.rev += 1;
    h.deliver(Some(source));
    h.screen.run(Action::PreviewTask(0), &mut h.text);
    wait_for_task(&mut h);
    assert!(has_widget_for(&h.screen, &Action::SaveTask));
    assert!(!repo.0.join(".noa").exists());
}

#[test]
fn a_task_preview_cannot_leak_into_another_discussion() {
    let repo = HandoffRepo::new();
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    let mut source = completed_source();
    source.workdir = Some(repo.0.clone());
    h.deliver(Some(source));
    h.screen.run(Action::PreviewTask(0), &mut h.text);
    h.deliver(None);
    wait_for_task(&mut h);
    assert!(!h.screen.task_transfer.visible());
    assert!(!has_widget_for(&h.screen, &Action::SaveTask));
    h.screen.run(Action::SaveTask, &mut h.text);
    assert!(!repo.0.join(".noa").exists());
}

#[test]
fn demo_and_snapshot_task_actions_never_write_files() {
    let repo = HandoffRepo::new();
    let mut source = completed_source();
    source.workdir = Some(repo.0.clone());
    let mut demo = Discussion::demo();
    demo.session = Some(Arc::new(source.clone()));
    let snapshot = Discussion::of_stored(demo_dir("saved"), source);
    for mut screen in [demo, snapshot] {
        let mut text = TextStore::new(Default::default());
        screen.prepare(window(), &mut text);
        screen.run(Action::PreviewTask(0), &mut text);
        screen.run(Action::SaveTask, &mut text);
        screen.run(Action::OpenTask, &mut text);
        assert!(!screen.task_transfer.busy());
        assert!(!screen.task_transfer.visible());
    }
    assert!(!repo.0.join(".noa").exists());
}

#[test]
fn task_helper_arguments_preserve_spaces_and_shell_characters_as_literal_paths() {
    let repo = std::path::PathBuf::from("/repo/space ; $(touch should-not-run)");
    let link = discussion::task_handoff::TaskLink {
        repo: repo.clone(),
        id: "t-42".into(),
        path: repo.join(".noa/tasks/t-42.md"),
        created: true,
    };
    assert_eq!(
        tasks::task_args(&link),
        vec![
            std::ffi::OsString::from("--repo=/repo/space ; $(touch should-not-run)"),
            std::ffi::OsString::from("--select=t-42")
        ]
    );
}

/// Optionally retain the same rendered views used by the layout acceptance
/// test, so reviewers can inspect them without connecting real agents.
fn expansion_snapshot(h: &mut Harness, name: &str) {
    let Some(dir) = std::env::var_os("NOA_DISCUSSION_UI_SNAPSHOTS") else {
        return;
    };
    let path = std::path::PathBuf::from(dir).join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    h.screen.prepare(Size::new(1280.0, 800.0), &mut h.text);
    noa_gpui_platform::Headless::new_or_software()
        .render_screen(&mut h.screen, &mut h.text, (1280, 800), 1.0)
        .unwrap()
        .save_png(&path)
        .unwrap();
}

#[test]
fn expansion_previews_keep_controls_in_reach_at_the_minimum_window() {
    let repo = HandoffRepo::new();
    let (channel, feed) = test_channel();
    let mut h = Harness::new(channel, feed);
    let mut source = completed_source();
    source.workdir = Some(repo.0.clone());
    let mut parent = FollowUp::from_session(&source).unwrap();
    parent.session_id = discussion::model::types::SessionId::new("disc-earlier");
    parent.source_topic = "長い議題の背景。".repeat(400);
    source.follow_up = Some(parent);
    h.deliver(Some(source.clone()));
    open_tools(&mut h.screen, &mut h.text);
    let size = Size::new(MIN_WINDOW.0 as f32, MIN_WINDOW.1 as f32);
    h.screen.prepare(size, &mut h.text);
    let controls = subtree_of(&h.screen.tree, h.screen.tools_host);
    for (id, action) in &h.screen.actions {
        if controls.contains(id) {
            let [x, y, w, height] = rect(&h.screen.tree, *id);
            assert!(
                x >= 0.0 && y >= 0.0 && x + w <= size.width + 0.5 && y + height <= size.height,
                "{action:?} outside viewport"
            );
        }
    }
    expansion_snapshot(&mut h, "discussion-result.png");
    h.screen.run(Action::FollowUp, &mut h.text);
    h.drain();
    h.deliver(None);
    h.set_text(
        h.screen.start.topic,
        "読み取り性能の測定結果を踏まえて移行時期を検討する",
    );
    assert_eq!(h.screen.tree.focused(), Some(h.screen.start.topic));
    expansion_snapshot(&mut h, "discussion-follow-up.png");

    h.deliver_with(Link::Stored(demo_dir("saved")), Some(source));
    h.screen.run(Action::PreviewTask(0), &mut h.text);
    wait_for_task(&mut h);
    h.screen.prepare(size, &mut h.text);
    for action in [Action::SaveTask, Action::CancelTask] {
        let [x, y, w, height] = rect(&h.screen.tree, widget_for(&h.screen, &action));
        assert!(
            x >= 0.0 && y >= 0.0 && x + w <= size.width + 0.5 && y + height <= size.height,
            "{action:?} outside viewport"
        );
    }
    expansion_snapshot(&mut h, "discussion-task-preview.png");
    h.screen.run(Action::CancelTask, &mut h.text);
    h.deliver(None);
    h.list(crate::demo::history());
    history_query(&mut h, "sqlite");
    assert_eq!(open_history_count(&h.screen), 1);
    expansion_snapshot(&mut h, "discussion-history.png");
    assert!(
        !repo.0.join(".noa").exists(),
        "layout checks do not save tasks"
    );
}
