//! Workspace interactions through the same keys and controls as the window.
//! These assertions concern state, focus and persisted values, not font metrics.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use noa_gpui_core::widgets::CommandPalette;
use noa_gpui_scene::Size;

use tasks::workspace::{self, Change, Priority, Sort, Workflow, Workspace};

use super::organizer::Action;
use super::*;
use crate::demo;

struct TestFeed {
    pending: Rc<RefCell<VecDeque<View>>>,
    sent: Rc<RefCell<Vec<Intent>>>,
    path: Option<PathBuf>,
}

impl Feed for TestFeed {
    fn poll(&mut self) -> Option<View> {
        self.pending.borrow_mut().pop_front()
    }

    fn act(&mut self, intent: Intent) {
        self.sent.borrow_mut().push(intent);
    }

    fn workspace_path(&self) -> Option<PathBuf> {
        self.path.clone()
    }
}

struct Harness {
    screen: Tasks,
    text: TextStore,
    pending: Rc<RefCell<VecDeque<View>>>,
    sent: Rc<RefCell<Vec<Intent>>>,
}

impl Harness {
    fn new(path: Option<PathBuf>) -> Self {
        let pending = Rc::new(RefCell::new(VecDeque::from([demo::view()])));
        let sent = Rc::new(RefCell::new(Vec::new()));
        let feed = TestFeed {
            pending: pending.clone(),
            sent: sent.clone(),
            path,
        };
        let mut screen = Tasks::new(Box::new(feed));
        screen.tree.set_reduce_motion(true);
        let mut text = TextStore::new(Default::default());
        screen.initialize_layout(None, &mut text);
        let mut harness = Self {
            screen,
            text,
            pending,
            sent,
        };
        harness.prepare();
        harness
    }

    fn prepare(&mut self) {
        self.screen
            .prepare(Size::new(1280.0, 860.0), &mut self.text);
        let now = self.screen.tree.now() + 1.0;
        self.screen.tree.animate(now, &mut self.text);
        for message in self.screen.tree.take_messages() {
            self.screen.handle(message, &mut self.text);
        }
        self.screen
            .prepare(Size::new(1280.0, 860.0), &mut self.text);
    }

    fn key(&mut self, key: Key) {
        self.screen.dispatch(
            Event::KeyDown {
                key,
                modifiers: Modifiers::default(),
            },
            &mut self.text,
        );
        self.prepare();
    }

    fn character(&mut self, c: char) {
        self.key(Key::Char(c));
        self.screen
            .dispatch(Event::Text(c.to_string()), &mut self.text);
        self.prepare();
    }

    fn command(&mut self, key: Key) {
        self.screen.dispatch(
            Event::KeyDown {
                key,
                modifiers: Modifiers {
                    ctrl: true,
                    command: true,
                    ..Default::default()
                },
            },
            &mut self.text,
        );
        self.prepare();
    }

    fn type_text(&mut self, value: &str) {
        self.screen
            .dispatch(Event::Text(value.into()), &mut self.text);
        self.prepare();
    }

    fn search(&mut self, value: &str) {
        self.screen.tree.set_focus(Some(self.screen.text));
        self.command(Key::Char('a'));
        self.type_text(value);
    }

    fn activate(&mut self, id: WidgetId) {
        self.screen.tree.set_focus(Some(id));
        assert_eq!(self.screen.tree.focused(), Some(id));
        self.key(Key::Space);
    }

    fn select_popup(&mut self, id: WidgetId, index: usize) {
        let selected = self.screen.tree.get::<PopUpButton>(id).unwrap().selected();
        self.activate(id);
        for _ in 0..selected.abs_diff(index) {
            self.key(if index < selected {
                Key::ArrowUp
            } else {
                Key::ArrowDown
            });
        }
        self.key(Key::Enter);
    }

    fn select_task(&mut self, id: &str) {
        assert!(self.screen.select(id, &mut self.text));
        self.screen.tree.set_focus(None);
        self.prepare();
    }

    fn navigate(&mut self, section: &str) {
        let id = self
            .screen
            .planning
            .nav_controls
            .buttons
            .iter()
            .find_map(|(id, action)| {
                matches!(action, Action::Navigate(key) if key == section).then_some(*id)
            })
            .expect("navigation entry");
        self.activate(id);
    }

    fn open_related(&mut self, task: &TaskRef) {
        let id = self
            .screen
            .planning
            .relation_controls
            .buttons
            .iter()
            .find_map(|(id, action)| {
                matches!(action, Action::OpenRelated(target) if target == task).then_some(*id)
            })
            .expect("related task button");
        self.activate(id);
    }

    fn return_from_related(&mut self) {
        let id = self
            .screen
            .planning
            .properties_controls
            .buttons
            .iter()
            .find_map(|(id, action)| matches!(action, Action::BackToTask).then_some(*id))
            .expect("return to original task button");
        self.activate(id);
    }

    fn save_button(&self) -> WidgetId {
        button_under(&self.screen.tree, self.screen.form_host, "保存")
    }

    fn set_property(&mut self, name: &str, value: &str) -> WidgetId {
        let id = field_under(&self.screen.tree, self.screen.form_host, name);
        self.screen
            .tree
            .update::<TextField, _>(id, |field, cx| field.set_text(cx, value));
        id
    }
}

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let seq = NEXT.fetch_add(1, Ordering::Relaxed);
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "noa-tasks-planning-ui-{}-{stamp}-{seq}",
            std::process::id()
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn file(&self) -> PathBuf {
        self.0.join(workspace::FILE_NAME)
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn local(id: &str) -> TaskRef {
    TaskRef::Local(id.into())
}

fn descendants(tree: &UiTree, id: WidgetId) -> Vec<WidgetId> {
    std::iter::once(id)
        .chain(
            tree.children(id)
                .iter()
                .flat_map(|child| descendants(tree, *child)),
        )
        .collect()
}

fn button_under(tree: &UiTree, host: WidgetId, label: &str) -> WidgetId {
    descendants(tree, host)
        .into_iter()
        .find(|id| {
            tree.get::<Button>(*id)
                .is_some_and(|button| button.label() == label)
        })
        .expect("button with label")
}

fn field_under(tree: &UiTree, host: WidgetId, label: &str) -> WidgetId {
    for parent in descendants(tree, host) {
        for children in tree.children(parent).windows(2) {
            if tree
                .get::<Label>(children[0])
                .is_some_and(|heading| heading.text() == label)
                && tree.get::<TextField>(children[1]).is_some()
            {
                return children[1];
            }
        }
    }
    panic!("field headed {label}");
}

fn popups_under(tree: &UiTree, host: WidgetId) -> Vec<WidgetId> {
    descendants(tree, host)
        .into_iter()
        .filter(|id| tree.get::<PopUpButton>(*id).is_some())
        .collect()
}

fn visible(screen: &Tasks) -> BTreeSet<TaskRef> {
    screen.cards.iter().map(|(_, task)| task.clone()).collect()
}

fn planning_fixture() -> Harness {
    let mut h = Harness::new(None);
    h.screen
        .view
        .tasks
        .retain(|task| [local("t-1"), local("t-2"), local("t-4")].contains(&task.r#ref));
    h.screen
        .view
        .github
        .tasks
        .retain(|task| matches!(task.r#ref, TaskRef::GitHub { number: 12, .. }));
    h.screen.view.runs.clear();
    h.screen.view.now = dates::midnight(2026, 11, 29) + 12 * 60 * 60 * 1000;
    h.screen.view.tasks.iter_mut().for_each(|task| {
        task.title = match &task.r#ref {
            TaskRef::Local(id) if id == "t-1" => "設定まわりの改善計画",
            TaskRef::Local(id) if id == "t-2" => "設定の保存処理を実装する",
            _ => "現状調査と受け入れ条件を整理",
        }
        .into();
    });
    let issue = h.screen.view.github.tasks[0].r#ref.clone();
    h.screen.view.github.tasks[0].title = "設定変更の仕様を確認する".into();
    let now = h.screen.view.now;
    for (task, changes) in [
        (
            local("t-1"),
            vec![
                Change::Due("2026-11-29".into()),
                Change::Project("設定の改善".into()),
            ],
        ),
        (
            local("t-2"),
            vec![
                Change::Parent(Some(workspace::task_key(&local("t-1")))),
                Change::BlockedBy(vec![
                    workspace::task_key(&local("t-4")),
                    workspace::task_key(&issue),
                ]),
                Change::Due("2026-11-30".into()),
                Change::Priority(Priority::High),
                Change::Project("設定の改善".into()),
            ],
        ),
        (
            local("t-4"),
            vec![
                Change::Parent(Some(workspace::task_key(&local("t-1")))),
                Change::Due("2026-11-28".into()),
            ],
        ),
        (
            issue,
            vec![
                Change::Parent(Some(workspace::task_key(&local("t-1")))),
                Change::Due("2026-11-28".into()),
            ],
        ),
    ] {
        h.screen
            .planning
            .workspace
            .apply(&[task], &changes, now)
            .unwrap();
    }
    h.screen.rebuild(&mut h.text);
    h.prepare();
    h
}

#[test]
fn next_work_views_and_search_resolve_dependencies_outside_the_source_filter() {
    let mut h = planning_fixture();
    h.navigate("blocked");
    assert_eq!(visible(&h.screen), BTreeSet::from([local("t-2")]));
    h.navigate("ready");
    assert!(visible(&h.screen).contains(&local("t-1")));
    assert!(!visible(&h.screen).contains(&local("t-2")));
    assert!(!visible(&h.screen).contains(&local("t-4")));
    h.screen.filter.source = Some(Source::Local);
    h.search("is:ready has:dependencies");
    assert!(visible(&h.screen).is_empty());
    let issue = h.screen.view.github.tasks[0].r#ref.clone();
    h.screen
        .planning
        .workspace
        .apply(
            std::slice::from_ref(&issue),
            &[Change::Workflow(Some(Workflow::Done))],
            h.screen.view.now,
        )
        .unwrap();
    h.screen.rebuild(&mut h.text);
    assert_eq!(visible(&h.screen), BTreeSet::from([local("t-2")]));
    h.navigate("blocked");
    assert!(visible(&h.screen).is_empty());
    h.screen
        .planning
        .workspace
        .apply(
            &[issue],
            &[Change::Workflow(Some(Workflow::Todo))],
            h.screen.view.now,
        )
        .unwrap();
    h.screen.rebuild(&mut h.text);
    assert_eq!(visible(&h.screen), BTreeSet::from([local("t-2")]));
}

#[test]
fn relationship_buttons_open_filtered_out_tasks_and_restore_the_original_view() {
    let mut h = planning_fixture();
    h.navigate("blocked");
    h.screen.filter.source = Some(Source::Local);
    h.search("保存処理");
    h.screen.tree.set_focus(None);
    h.screen.select_ref(&local("t-2"));
    h.screen.open_detail(local("t-2"), &mut h.text);
    h.prepare();
    let issue = h.screen.view.github.tasks[0].r#ref.clone();
    let button = h
        .screen
        .planning
        .relation_controls
        .buttons
        .iter()
        .find_map(|(id, action)| {
            matches!(action, Action::OpenRelated(task) if task == &issue).then_some(*id)
        })
        .unwrap();
    h.activate(button);
    assert_eq!(h.screen.detail, Some(issue.clone()));
    assert_eq!(h.screen.selected, Some(issue));
    assert_eq!(h.screen.planning.section, "all");
    assert!(h.screen.filter.text.is_empty());
    let back = h
        .screen
        .planning
        .properties_controls
        .buttons
        .iter()
        .find_map(|(id, action)| matches!(action, Action::BackToTask).then_some(*id))
        .unwrap();
    h.activate(back);
    assert_eq!(h.screen.detail, Some(local("t-2")));
    assert_eq!(h.screen.planning.section, "blocked");
    assert_eq!(h.screen.filter.text, "保存処理");
    assert_eq!(h.screen.filter.source, Some(Source::Local));
    assert_eq!(visible(&h.screen), BTreeSet::from([local("t-2")]));
    assert!(h.screen.planning.relation_trail.is_empty());
    assert!(
        h.sent
            .borrow()
            .iter()
            .all(|intent| matches!(intent, Intent::LoadDetail(_)))
    );
}

#[test]
fn returning_after_dependencies_finish_clears_detail_and_keyboard_target() {
    for layout in [Layout::List, Layout::Board] {
        let mut h = planning_fixture();
        // A second waiting task exposes the board's normal first-card fallback.
        h.screen
            .planning
            .workspace
            .apply(
                &[local("t-1")],
                &[Change::BlockedBy(vec![workspace::task_key(&local(
                    "t-missing",
                ))])],
                h.screen.view.now,
            )
            .unwrap();
        h.navigate("blocked");
        h.screen.set_layout(layout, &mut h.text);
        h.screen.select_ref(&local("t-2"));
        h.screen.open_detail(local("t-2"), &mut h.text);
        h.prepare();
        let prerequisite = h.screen.view.github.tasks[0].r#ref.clone();
        h.open_related(&prerequisite);
        h.screen
            .planning
            .workspace
            .apply(
                &[prerequisite],
                &[Change::Workflow(Some(Workflow::Done))],
                h.screen.view.now,
            )
            .unwrap();
        h.screen.rebuild(&mut h.text);
        h.prepare();
        h.return_from_related();
        assert_eq!(h.screen.layout, layout);
        assert_eq!(h.screen.planning.section, "blocked");
        assert_eq!(visible(&h.screen), BTreeSet::from([local("t-1")]));
        assert!(h.screen.detail.is_none());
        assert!(h.screen.selected.is_none());
        assert!(
            h.screen
                .own_notice
                .as_deref()
                .is_some_and(|notice| notice.contains("表示条件から外れました"))
        );

        // Neither repeated shortcuts nor a content refresh may pick another task.
        h.screen.tree.set_focus(None);
        h.key(Key::Char('d'));
        h.key(Key::Char('x'));
        let mut refreshed = h.screen.view.clone();
        refreshed.tasks[0].title.push_str(" 更新");
        h.pending.borrow_mut().push_back(refreshed);
        h.screen.woken(&mut h.text);
        h.prepare();
        h.key(Key::Char('d'));
        assert!(h.screen.detail.is_none());
        assert!(h.screen.selected.is_none());
        assert!(h.screen.form.is_none());
        assert!(
            h.sent
                .borrow()
                .iter()
                .all(|intent| matches!(intent, Intent::LoadDetail(_)))
        );

        // Deliberate keyboard selection resumes the usual shortcuts.
        h.key(Key::Char('j'));
        assert_eq!(h.screen.selected, Some(local("t-1")));
        h.key(Key::Char('d'));
        assert!(h.sent.borrow().iter().any(|intent| {
            matches!(intent, Intent::SetState { id, state: State::Closed } if id == "t-1")
        }));
    }
}

#[test]
fn returning_to_a_deleted_source_clears_detail_without_selecting_a_replacement() {
    let mut h = planning_fixture();
    h.screen.set_layout(Layout::Board, &mut h.text);
    h.screen.select_ref(&local("t-2"));
    h.screen.open_detail(local("t-2"), &mut h.text);
    h.prepare();
    let prerequisite = h.screen.view.github.tasks[0].r#ref.clone();
    h.open_related(&prerequisite);
    h.screen
        .view
        .tasks
        .retain(|task| task.r#ref != local("t-2"));
    h.screen.rebuild(&mut h.text);
    h.prepare();
    h.return_from_related();
    assert_eq!(h.screen.layout, Layout::Board);
    assert!(h.screen.detail.is_none());
    assert!(h.screen.selected.is_none());
    assert!(
        h.screen
            .own_notice
            .as_deref()
            .is_some_and(|notice| notice.contains("取得できなくなりました"))
    );
    h.screen.tree.set_focus(None);
    h.key(Key::Char('d'));
    assert!(
        h.sent
            .borrow()
            .iter()
            .all(|intent| matches!(intent, Intent::LoadDetail(_)))
    );
    h.navigate("all");
    assert!(h.screen.selected.is_some());
}

#[test]
fn relation_detour_restores_each_board_column_scroll_position() {
    let mut h = Harness::new(None);
    // Real, independently scrollable columns: todo, running, review and done.
    for (column, original) in ["t-1", "t-2", "t-3", "t-4"].into_iter().enumerate() {
        let template = h.screen.task(&local(original)).unwrap().clone();
        let last = h.screen.last_run(&template.r#ref).cloned();
        for index in 0..16 {
            let id = format!("t-scroll-{column}-{index}");
            let mut task = template.clone();
            task.r#ref = local(&id);
            h.screen.view.tasks.push(task);
            if let Some(mut run) = last.clone() {
                run.run.task = local(&id);
                run.run.run = tasks::model::types::RunId::new(format!("run-{id}"));
                h.screen.view.runs.push(run);
            }
        }
    }
    h.screen
        .planning
        .workspace
        .apply(
            &[local("t-1")],
            &[Change::Parent(Some(workspace::task_key(&local("t-4"))))],
            h.screen.view.now,
        )
        .unwrap();
    h.screen.set_layout(Layout::Board, &mut h.text);
    h.screen.select_ref(&local("t-1"));
    h.screen.open_detail(local("t-1"), &mut h.text);
    h.screen.tree.set_focus(None);
    h.prepare();
    let scrolls = h.screen.column_scrolls.unwrap();
    for (index, id) in scrolls.into_iter().enumerate() {
        set_scroll_position(
            &mut h.screen.tree,
            id,
            noa_gpui_scene::Point::new(0.0, 60.0 * (index + 1) as f32),
        );
    }
    h.prepare();
    let before = scrolls.map(|id| scroll_position(&h.screen.tree, id));
    assert!(before.iter().all(|position| position.y > 0.0));
    h.open_related(&local("t-4"));
    assert_eq!(h.screen.layout, Layout::List);
    h.return_from_related();
    assert_eq!(h.screen.layout, Layout::Board);
    assert_eq!(h.screen.selected, Some(local("t-1")));
    assert_eq!(h.screen.detail, Some(local("t-1")));
    let after = h
        .screen
        .column_scrolls
        .unwrap()
        .map(|id| scroll_position(&h.screen.tree, id));
    assert_eq!(after, before);
}

#[test]
fn relation_detour_keeps_calendar_mode_and_escape_returns_before_closing_detail() {
    let mut h = planning_fixture();
    h.screen.calendar_mode = views::CalendarMode::Planned;
    h.screen.set_layout(Layout::Calendar, &mut h.text);
    h.screen.open_detail(local("t-2"), &mut h.text);
    let parent = h
        .screen
        .planning
        .relation_controls
        .buttons
        .iter()
        .find_map(|(id, action)| {
            matches!(action, Action::OpenRelated(task) if task == &local("t-1")).then_some(*id)
        })
        .unwrap();
    h.activate(parent);
    assert_eq!(h.screen.layout, Layout::List);
    assert_eq!(h.screen.detail, Some(local("t-1")));
    h.screen.tree.set_focus(None);
    h.key(Key::Escape);
    assert_eq!(h.screen.layout, Layout::Calendar);
    assert_eq!(h.screen.calendar_mode, views::CalendarMode::Planned);
    assert_eq!(h.screen.detail, Some(local("t-2")));
}

#[test]
fn deadline_navigation_rolls_over_at_local_midnight_and_keeps_completed_tasks_out() {
    let mut h = planning_fixture();
    h.navigate("due_today");
    assert_eq!(visible(&h.screen), BTreeSet::from([local("t-1")]));
    h.navigate("overdue");
    assert_eq!(
        visible(&h.screen),
        BTreeSet::from([h.screen.view.github.tasks[0].r#ref.clone()])
    );
    h.navigate("due_today");
    let mut next_day = h.screen.view.clone();
    next_day.now = dates::next_midnight(next_day.now);
    h.pending.borrow_mut().push_back(next_day);
    h.screen.woken(&mut h.text);
    assert_eq!(visible(&h.screen), BTreeSet::from([local("t-2")]));
    h.navigate("overdue");
    assert!(visible(&h.screen).contains(&local("t-1")));
    assert!(!visible(&h.screen).contains(&local("t-4")));
}

#[test]
fn due_sort_is_available_from_the_toolbar_and_persisted_in_saved_views() {
    let mut h = planning_fixture();
    let sort = popups_under(&h.screen.tree, h.screen.planning.toolbar_host)[0];
    h.select_popup(
        sort,
        Sort::ALL
            .iter()
            .position(|sort| *sort == Sort::Due)
            .unwrap(),
    );
    let order: Vec<_> = h
        .screen
        .cards
        .iter()
        .map(|(_, task)| task.clone())
        .collect();
    assert_eq!(order[2..], [local("t-1"), local("t-2")]);
    assert_eq!(
        h.screen.planning.workspace.data().preferences.sort,
        Sort::Due
    );
    h.search("is:ready due:<=2026-11-29");
    assert_eq!(visible(&h.screen).len(), 2);
    assert!(visible(&h.screen).contains(&local("t-1")));
}

#[test]
fn planning_relationships_render_in_wide_and_compact_windows() {
    fn capture(h: &mut Harness, path: &std::path::Path, size: (u32, u32)) {
        h.screen
            .prepare(Size::new(size.0 as f32, size.1 as f32), &mut h.text);
        noa_gpui_platform::Headless::new_or_software()
            .render_screen(&mut h.screen, &mut h.text, size, 2.0)
            .unwrap()
            .save_png(path)
            .unwrap();
    }
    let mut h = planning_fixture();
    h.screen
        .planning
        .workspace
        .apply(
            &[local("t-missing")],
            &[
                Change::Parent(Some(workspace::task_key(&local("t-1")))),
                Change::Workflow(Some(Workflow::Done)),
            ],
            h.screen.view.now,
        )
        .unwrap();
    h.select_task("t-1");
    let labels: Vec<_> = descendants(&h.screen.tree, h.screen.detail_host)
        .into_iter()
        .filter_map(|id| {
            h.screen
                .tree
                .get::<Label>(id)
                .map(|label| label.text().to_owned())
        })
        .collect();
    assert!(
        labels
            .iter()
            .any(|label| label.contains("完了 1 / 全 4 件") && label.contains("未取得 1"))
    );
    let captures = std::env::var_os("NOA_TASKS_CAPTURE_DIR").map(PathBuf::from);
    if let Some(path) = &captures {
        std::fs::create_dir_all(path).unwrap();
    }
    for (width, height) in [(1280, 860), (720, 600)] {
        let size = Size::new(width as f32, height as f32);
        h.screen.prepare(size, &mut h.text);
        assert!(!h.screen.tree.is_hidden(h.screen.side));
        for (id, _) in &h.screen.planning.relation_controls.buttons {
            let bounds = h.screen.tree.layout(*id).unwrap().rect;
            let parent = h.screen.tree.parent(*id).unwrap();
            let row = h.screen.tree.layout(parent).unwrap().rect;
            assert!(row.width <= width as f32 + 1.0);
            assert!(bounds.right() <= row.width + 1.0);
        }
        if let Some(path) = &captures {
            capture(
                &mut h,
                &path.join(format!("relationships-{width}.png")),
                (width, height),
            );
        }
    }
    if let Some(path) = &captures {
        h.screen.prepare(Size::new(1280.0, 860.0), &mut h.text);
        h.navigate("blocked");
        h.screen.open_detail(local("t-2"), &mut h.text);
        capture(&mut h, &path.join("dependencies-1280.png"), (1280, 860));
    }
}

#[test]
fn calendar_modes_keep_deadlines_separate_from_actual_activity() {
    let mut h = Harness::new(None);
    let today = dates::day_of(h.screen.view.now);
    let due = format!("{:04}-{:02}-{:02}", today.year, today.month, today.day);
    h.screen
        .planning
        .workspace
        .apply(&[local("t-1")], &[Change::Due(due)], h.screen.view.now)
        .unwrap();
    h.screen.calendar_mode = views::CalendarMode::Planned;
    h.screen.set_layout(Layout::Calendar, &mut h.text);
    assert!(visible(&h.screen).contains(&local("t-1")));
    let labels: Vec<_> = descendants(&h.screen.tree, h.screen.columns_host)
        .into_iter()
        .filter_map(|id| {
            h.screen
                .tree
                .get::<Label>(id)
                .map(|label| label.text().to_owned())
        })
        .collect();
    assert!(labels.iter().any(|label| label == "期限"));
    assert!(!labels.iter().any(|label| label.starts_with("▶ ")));
    h.screen.calendar_mode = views::CalendarMode::Actual;
    h.screen.rebuild(&mut h.text);
    assert!(!visible(&h.screen).contains(&local("t-1")));
    let labels: Vec<_> = descendants(&h.screen.tree, h.screen.columns_host)
        .into_iter()
        .filter_map(|id| {
            h.screen
                .tree
                .get::<Label>(id)
                .map(|label| label.text().to_owned())
        })
        .collect();
    assert!(labels.iter().any(|label| label.starts_with("▶ ")));
    assert!(!labels.iter().any(|label| label == "期限"));
    h.screen.calendar_mode = views::CalendarMode::Both;
    h.screen.rebuild(&mut h.text);
    assert!(visible(&h.screen).contains(&local("t-1")));
    h.screen.open_detail(local("t-1"), &mut h.text);
    assert_eq!(h.screen.detail, Some(local("t-1")));
}

#[test]
fn narrow_window_switches_between_navigation_list_and_detail_without_changing_layout() {
    let mut h = Harness::new(None);
    h.screen.set_layout(Layout::List, &mut h.text);
    let size = Size::new(720.0, 600.0);
    h.screen.prepare(size, &mut h.text);
    assert!(h.screen.narrow);
    assert!(h.screen.tree.is_hidden(h.screen.planning.nav_host));
    assert!(!h.screen.tree.is_hidden(h.screen.columns_host));
    h.screen.toggle_sidebar();
    h.screen.prepare(size, &mut h.text);
    assert!(!h.screen.tree.is_hidden(h.screen.planning.nav_host));
    assert!(h.screen.tree.is_hidden(h.screen.columns_host));
    h.screen.open_detail(local("t-1"), &mut h.text);
    h.screen.prepare(size, &mut h.text);
    assert!(h.screen.tree.is_hidden(h.screen.planning.nav_host));
    assert!(h.screen.tree.is_hidden(h.screen.columns_host));
    assert!(!h.screen.tree.is_hidden(h.screen.side));
    assert_eq!(h.screen.tree.focused(), Some(h.screen.back_button));
    assert_eq!(h.screen.layout, Layout::List);
    h.screen.dispatch(
        Event::KeyDown {
            key: Key::Escape,
            modifiers: Modifiers::default(),
        },
        &mut h.text,
    );
    h.screen.prepare(size, &mut h.text);
    assert!(!h.screen.tree.is_hidden(h.screen.columns_host));
    assert!(h.screen.tree.is_hidden(h.screen.side));
    assert_eq!(h.screen.layout, Layout::List);
}

#[test]
fn a_clock_tick_keeps_rows_and_focus_but_a_content_refresh_restores_the_same_task() {
    let mut h = Harness::new(None);
    h.screen.set_layout(Layout::List, &mut h.text);
    let task = local("t-1");
    let card = h.screen.cards.iter().find(|(_, r)| r == &task).unwrap().0;
    h.screen.tree.set_focus(Some(card));
    let mut view = h.screen.view.clone();
    view.now += 60_000;
    h.pending.borrow_mut().push_back(view.clone());
    h.screen.woken(&mut h.text);
    assert_eq!(h.screen.tree.focused(), Some(card));
    assert_eq!(
        h.screen.cards.iter().find(|(_, r)| r == &task).unwrap().0,
        card
    );
    view.tasks
        .iter_mut()
        .find(|t| t.r#ref == task)
        .unwrap()
        .title = "updated title".into();
    h.pending.borrow_mut().push_back(view);
    h.screen.woken(&mut h.text);
    let replacement = h.screen.cards.iter().find(|(_, r)| r == &task).unwrap().0;
    assert_ne!(replacement, card);
    assert_eq!(h.screen.tree.focused(), Some(replacement));
}

#[test]
fn command_palette_works_while_search_has_focus_and_executes_its_choice() {
    let mut h = Harness::new(None);
    h.search("config");
    h.command(Key::Char('k'));
    let id = h.screen.tree.focused().unwrap();
    assert!(h.screen.tree.get::<CommandPalette>(id).is_some());
    h.type_text("新規タスク");
    let palette = h.screen.tree.get::<CommandPalette>(id).unwrap();
    assert_eq!(palette.query_text(), "新規タスク");
    assert_eq!(
        palette.commands()[palette.highlighted().unwrap()].title(),
        "新規タスク"
    );
    h.key(Key::Enter);
    assert!(h.screen.form.is_some());
    assert!(!h.screen.planning.form_open());
    assert_eq!(h.screen.filter.text, "config");
    assert!(h.screen.tree.overlays().next().is_none());
    assert!(h.sent.borrow().is_empty());
}

#[test]
fn space_and_row_toggle_select_tasks_for_one_bulk_change_and_one_undo() {
    let mut h = Harness::new(None);
    h.select_task("t-1");
    h.key(Key::Space);
    assert_eq!(h.screen.planning.checked, BTreeSet::from([local("t-1")]));
    let toggle = h
        .screen
        .planning
        .row_controls
        .buttons
        .iter()
        .find_map(|(id, action)| {
            matches!(action, Action::ToggleSelection(task) if *task == local("t-2")).then_some(*id)
        })
        .unwrap();
    h.activate(toggle);
    let expected = BTreeSet::from([local("t-1"), local("t-2")]);
    assert_eq!(h.screen.planning.checked, expected);
    assert_eq!(h.screen.detail, Some(local("t-1")));
    let status = popups_under(&h.screen.tree, h.screen.planning.toolbar_host)[0];
    h.screen.tree.set_focus(Some(status));
    h.key(Key::ArrowDown);
    for task in &expected {
        assert_eq!(
            h.screen.planning.workspace.meta(task).workflow,
            Some(Workflow::Backlog)
        );
    }
    assert_eq!(
        h.screen.planning.workspace.meta(&local("t-3")).workflow,
        None
    );
    assert_eq!(h.screen.planning.checked, expected);
    h.screen.tree.set_focus(None);
    h.command(Key::Char('z'));
    for task in &expected {
        assert_eq!(h.screen.planning.workspace.meta(task).workflow, None);
    }
    assert!(!h.screen.planning.workspace.can_undo());
    assert!(h.sent.borrow().is_empty());
}

#[test]
fn select_all_and_existing_checks_stay_with_the_tasks_rendered_by_each_layout() {
    let mut h = Harness::new(None);
    let all = visible(&h.screen);
    for layout in [Layout::Board, Layout::Timeline, Layout::Calendar] {
        h.screen.set_layout(Layout::List, &mut h.text);
        h.screen.tree.set_focus(None);
        h.command(Key::Char('a'));
        assert_eq!(h.screen.planning.checked, all);

        h.screen.set_layout(layout, &mut h.text);
        h.prepare();
        let shown = visible(&h.screen);
        assert!(!shown.is_empty(), "{layout:?} has selectable tasks");
        assert!(
            shown.len() < all.len(),
            "{layout:?} excludes undated or old tasks"
        );
        assert_eq!(
            h.screen.planning.checked, shown,
            "{layout:?} prunes old checks"
        );
        h.screen.tree.set_focus(None);
        h.command(Key::Char('a'));
        assert_eq!(
            h.screen.planning.checked, shown,
            "{layout:?} selects only rendered tasks"
        );
    }
}

#[test]
fn an_inline_priority_change_updates_only_its_row_and_does_not_open_detail() {
    let mut h = Harness::new(None);
    h.select_task("t-1");
    let open = h
        .screen
        .cards
        .iter()
        .find(|(_, task)| *task == local("t-2"))
        .unwrap()
        .0;
    let row = h.screen.tree.parent(open).unwrap();
    let frame = h.screen.tree.parent(row).unwrap();
    let priority = popups_under(&h.screen.tree, frame)[1];
    h.screen.tree.set_focus(Some(priority));
    h.key(Key::ArrowDown);
    assert_eq!(
        h.screen.planning.workspace.meta(&local("t-2")).priority,
        Priority::Urgent
    );
    assert_eq!(
        h.screen.planning.workspace.meta(&local("t-1")).priority,
        Priority::None
    );
    assert_eq!(h.screen.detail, Some(local("t-1")));
    assert!(h.screen.planning.checked.is_empty());
}

#[test]
fn metadata_search_prunes_bulk_selection_and_typing_does_not_run_shortcuts() {
    let mut h = Harness::new(None);
    h.screen
        .planning
        .workspace
        .apply(
            &[local("t-1")],
            &[
                Change::Project("改善".into()),
                Change::Priority(Priority::High),
            ],
            demo::NOW,
        )
        .unwrap();
    h.screen.tree.set_focus(None);
    h.command(Key::Char('a'));
    assert!(h.screen.planning.checked.len() > 1);
    h.search("project:改善 priority:high");
    let expected = BTreeSet::from([local("t-1")]);
    assert_eq!(visible(&h.screen), expected);
    assert_eq!(h.screen.planning.checked, expected);
    h.search("csp");
    h.character('c');
    h.character('s');
    h.character('p');
    assert_eq!(h.screen.filter.text, "cspcsp");
    assert!(h.screen.form.is_none());
    assert!(!h.screen.planning.form_open());
    assert!(h.screen.tree.overlays().next().is_none());
    assert!(h.screen.planning.checked.is_empty());
    assert!(h.sent.borrow().is_empty());
}

#[test]
fn rejected_properties_and_live_refresh_keep_the_draft_until_a_valid_save() {
    let mut h = Harness::new(None);
    h.select_task("t-1");
    h.character('e');
    let project = h.set_property("プロジェクト", "入力中のプロジェクト");
    let due = h.set_property("期限", "2026-02-30");
    h.activate(h.save_button());
    assert!(h.screen.planning.property_form.is_some());
    assert!(
        h.screen
            .planning
            .workspace
            .meta(&local("t-1"))
            .project
            .is_empty()
    );
    assert!(
        h.screen
            .own_notice
            .as_deref()
            .is_some_and(|notice| notice.contains("期限"))
    );
    let mut refreshed = demo::view();
    refreshed.tasks[0].title = "取得元で更新されたタイトル".into();
    h.pending.borrow_mut().push_back(refreshed);
    h.screen.woken(&mut h.text);
    h.prepare();
    assert_eq!(
        h.screen.tree.get::<TextField>(project).unwrap().text(),
        "入力中のプロジェクト"
    );
    assert_eq!(
        h.screen.tree.get::<TextField>(due).unwrap().text(),
        "2026-02-30"
    );
    h.set_property("期限", "2026-12-01");
    h.activate(h.save_button());
    assert!(!h.screen.planning.form_open());
    let meta = h.screen.planning.workspace.meta(&local("t-1"));
    assert_eq!(meta.project, "入力中のプロジェクト");
    assert_eq!(meta.due, "2026-12-01");
    assert!(h.sent.borrow().is_empty());
}

#[test]
fn a_refreshed_external_edit_is_not_overwritten_by_an_open_property_draft() {
    let dir = TestDirectory::new();
    let mut h = Harness::new(Some(dir.file()));
    h.select_task("t-1");
    h.character('e');
    let project = h.set_property("プロジェクト", "自分の編集中の値");
    let mut other = Workspace::open(dir.file()).unwrap();
    other
        .apply(
            &[local("t-1")],
            &[Change::Project("別の画面の編集".into())],
            demo::NOW,
        )
        .unwrap();
    h.screen.woken(&mut h.text);
    h.activate(h.save_button());
    assert!(h.screen.planning.property_form.is_some());
    assert_eq!(
        h.screen.tree.get::<TextField>(project).unwrap().text(),
        "自分の編集中の値"
    );
    assert_eq!(
        h.screen.planning.workspace.meta(&local("t-1")).project,
        "別の画面の編集"
    );
    assert_eq!(
        Workspace::open(dir.file())
            .unwrap()
            .meta(&local("t-1"))
            .project,
        "別の画面の編集"
    );
}

#[test]
fn run_submission_rechecks_external_completion_or_dependencies_and_keeps_choices() {
    for (changes, notice) in [
        (
            vec![Change::Workflow(Some(Workflow::Done))],
            "完了・キャンセル",
        ),
        (
            vec![Change::BlockedBy(vec![workspace::task_key(&local("t-2"))])],
            "先に完了するタスク",
        ),
    ] {
        let dir = TestDirectory::new();
        let mut h = Harness::new(Some(dir.file()));
        h.select_task("t-1");
        h.character('x');
        assert!(h.screen.form.is_some());
        let controls: Vec<_> = descendants(&h.screen.tree, h.screen.form_host)
            .into_iter()
            .filter(|id| h.screen.tree.get::<SegmentedControl>(*id).is_some())
            .collect();
        assert_eq!(controls.len(), 2);
        for id in &controls {
            h.screen.tree.set_focus(Some(*id));
            h.key(Key::ArrowRight);
            h.key(Key::Space);
            assert!(
                h.screen
                    .tree
                    .get::<SegmentedControl>(*id)
                    .unwrap()
                    .selected()[1]
            );
        }

        let mut other = Workspace::open(dir.file()).unwrap();
        other.apply(&[local("t-1")], &changes, demo::NOW).unwrap();
        // No poll between the external write and submit: the submit guard
        // itself must reload and check the new workflow or dependencies.
        let stale = h.screen.planning.workspace.meta(&local("t-1"));
        assert_eq!(stale.workflow, None);
        assert!(stale.blocked_by.is_empty());
        let submit = button_under(&h.screen.tree, h.screen.form_host, "実行");
        h.activate(submit);
        assert!(h.sent.borrow().is_empty(), "a blocked run sends no intent");
        assert!(h.screen.form.is_some(), "the run draft stays open");
        assert!(
            h.screen
                .own_notice
                .as_deref()
                .is_some_and(|text| text.contains(notice))
        );
        for id in controls {
            assert!(
                h.screen
                    .tree
                    .get::<SegmentedControl>(id)
                    .unwrap()
                    .selected()[1]
            );
        }
        assert_eq!(
            h.screen.planning.workspace.meta(&local("t-1")),
            other.meta(&local("t-1"))
        );
    }
}

#[test]
fn saved_view_restores_source_label_query_sort_layout_and_survives_reopening() {
    let dir = TestDirectory::new();
    let mut h = Harness::new(Some(dir.file()));
    h.screen.tree.set_focus(Some(h.screen.source));
    h.key(Key::ArrowRight);
    h.key(Key::ArrowRight);
    h.key(Key::Space);
    assert_eq!(h.screen.filter.source, Some(Source::GitHub));
    let label = h
        .screen
        .label_choices
        .iter()
        .position(|label| label == "enhancement")
        .unwrap()
        + 1;
    h.select_popup(h.screen.label_popup, label);
    h.search("state:todo");
    let sort = popups_under(&h.screen.tree, h.screen.planning.toolbar_host)[0];
    h.select_popup(
        sort,
        Sort::ALL
            .iter()
            .position(|sort| *sort == Sort::Title)
            .unwrap(),
    );
    h.screen.tree.set_focus(Some(h.screen.layout_control));
    h.key(Key::ArrowLeft);
    h.key(Key::Space);
    assert_eq!(h.screen.layout, Layout::Board);
    let expected = visible(&h.screen);
    assert!(!expected.is_empty());
    let save = h
        .screen
        .planning
        .nav_controls
        .buttons
        .iter()
        .find_map(|(id, action)| matches!(action, Action::SaveView).then_some(*id))
        .unwrap();
    h.activate(save);
    let name = h.screen.tree.focused().expect("view name receives focus");
    assert!(h.screen.tree.get::<TextField>(name).is_some());
    h.type_text("GitHub の未着手");
    h.activate(h.save_button());
    let saved = h
        .screen
        .planning
        .workspace
        .data()
        .views
        .last()
        .unwrap()
        .clone();
    assert_eq!(saved.query, "state:todo");
    assert_eq!(saved.source.as_deref(), Some("github"));
    assert_eq!(saved.label.as_deref(), Some("enhancement"));
    assert_eq!(saved.sort, Sort::Title);
    assert_eq!(saved.layout, "board");

    h.search("config");
    h.screen.tree.set_focus(Some(h.screen.source));
    h.key(Key::ArrowLeft);
    h.key(Key::ArrowLeft);
    h.key(Key::Space);
    h.select_popup(h.screen.label_popup, 0);
    h.screen.set_layout(Layout::List, &mut h.text);
    h.navigate(&format!("saved:{}", saved.id));
    assert_restored(&h, &expected);

    let reopened = Harness::new(Some(dir.file()));
    assert_eq!(
        reopened.screen.planning.section,
        format!("saved:{}", saved.id)
    );
    assert_restored(&reopened, &expected);
}

fn assert_restored(h: &Harness, expected: &BTreeSet<TaskRef>) {
    assert_eq!(h.screen.filter.text, "state:todo");
    assert_eq!(
        h.screen
            .tree
            .get::<TextField>(h.screen.text)
            .unwrap()
            .text(),
        "state:todo"
    );
    assert_eq!(h.screen.filter.source, Some(Source::GitHub));
    assert!(
        h.screen
            .tree
            .get::<SegmentedControl>(h.screen.source)
            .unwrap()
            .selected()[2]
    );
    assert_eq!(h.screen.filter.label.as_deref(), Some("enhancement"));
    let at = h
        .screen
        .tree
        .get::<PopUpButton>(h.screen.label_popup)
        .unwrap()
        .selected();
    assert_eq!(h.screen.label_choices[at - 1], "enhancement");
    assert_eq!(h.screen.planning.sort, Sort::Title);
    assert_eq!(h.screen.layout, Layout::Board);
    assert!(
        h.screen
            .tree
            .get::<SegmentedControl>(h.screen.layout_control)
            .unwrap()
            .selected()[0]
    );
    assert_eq!(&visible(&h.screen), expected);
}
