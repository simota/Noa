//! Planning relationships inside the task detail's scroll area. Missing
//! source tasks stay visible as unresolved references, never as completed
//! work or a navigation button that cannot open its destination.

use noa_gpui_core::style::{AlignItems, FlexDirection, Size as LayoutSize, auto, length};
use noa_gpui_core::widgets::{Button, Container, ControlSize, Label, Tag, Tone};
use noa_gpui_core::{Role, Style, UiTree, WidgetId};
use noa_gpui_scene::Color;

use tasks::model::types::Task;
use tasks::readiness::{Relation, TaskGraph};
use tasks::workspace::Workflow;

use super::organizer::{Action, Controls};
use super::style;

#[derive(Debug, Default)]
pub(super) struct Summary {
    pub parent: Option<Relation>,
    pub children: Vec<Relation>,
    pub dependencies: Vec<Relation>,
    pub dependents: Vec<Relation>,
    pub blocked_reason: Option<String>,
    pub ready: bool,
}

impl Summary {
    pub fn new(graph: &TaskGraph<'_>, task: &Task) -> Self {
        Self {
            parent: graph.parent(&task.r#ref),
            children: graph.children(&task.r#ref),
            dependencies: graph.dependencies(&task.r#ref),
            dependents: graph.dependents(&task.r#ref),
            blocked_reason: graph.blocked_reason(&task.r#ref),
            ready: graph.is_ready(task),
        }
    }

    fn has_relations(&self) -> bool {
        self.parent.is_some()
            || !self.children.is_empty()
            || !self.dependencies.is_empty()
            || !self.dependents.is_empty()
    }
}

/// Titles wrap independently of each keyboard-accessible button, so a
/// long title cannot push the action outside a narrow detail pane.
pub(super) fn insert(tree: &mut UiTree, host: WidgetId, summary: &Summary) -> Controls {
    let mut controls = Controls::default();
    if !summary.has_relations() {
        readiness(tree, host, summary);
        return controls;
    }

    heading(tree, host, "タスクのつながり");
    readiness(tree, host, summary);
    if !summary.dependencies.is_empty() {
        heading(
            tree,
            host,
            &format!("先行タスク {}", summary.dependencies.len()),
        );
        if summary.dependencies.iter().all(|item| item.satisfied) {
            tree.insert(Some(host), Tag::new("前提を確認済み").tone(Tone::Success));
        }
        for item in &summary.dependencies {
            relation(tree, host, item, "先行タスク", &mut controls);
        }
    }
    if !summary.dependents.is_empty() {
        heading(
            tree,
            host,
            &format!("後続タスク {}", summary.dependents.len()),
        );
        for item in &summary.dependents {
            relation(tree, host, item, "後続タスク", &mut controls);
        }
    }
    if let Some(parent) = &summary.parent {
        heading(tree, host, "親タスク");
        relation(tree, host, parent, "親タスク", &mut controls);
    }
    if !summary.children.is_empty() {
        heading(tree, host, &format!("子タスク {}", summary.children.len()));
        muted(tree, host, child_progress(&summary.children));
        for item in &summary.children {
            relation(tree, host, item, "子タスク", &mut controls);
        }
    }
    if summary
        .parent
        .iter()
        .chain(&summary.children)
        .chain(&summary.dependencies)
        .chain(&summary.dependents)
        .any(|item| item.task.is_none())
    {
        muted(
            tree,
            host,
            "未取得のタスクは開けず、完了にも数えません。情報源を更新するか、プロパティで関係を見直してください。",
        );
    }
    controls
}

fn readiness(tree: &mut UiTree, host: WidgetId, summary: &Summary) {
    if summary.ready {
        tree.insert(Some(host), Tag::new("着手可能").tone(Tone::Success));
    } else if let Some(reason) = &summary.blocked_reason {
        tree.insert(
            Some(host),
            Label::new(reason)
                .font_size(crate::appearance::font(12.0))
                .wrap(true)
                .color(Color::hex(0xff9f0a)),
        );
    }
}

/// Resolving a dependency may include a canceled task. Progress only
/// calls an available Done task completed, keeping those facts apart.
fn child_progress(children: &[Relation]) -> String {
    let mut done = 0;
    let mut canceled = 0;
    let mut unfinished = 0;
    let mut unavailable = 0;
    let mut unreadable = 0;
    for child in children {
        if child.problem.is_some() {
            unreadable += 1;
            continue;
        }
        match (&child.task, child.workflow) {
            (None, _) | (_, None) => unavailable += 1,
            (_, Some(Workflow::Done)) => done += 1,
            (_, Some(Workflow::Canceled)) => canceled += 1,
            _ => unfinished += 1,
        }
    }
    let mut progress = format!(
        "完了 {done} / 全 {} 件 · 未完了 {unfinished} · キャンセル {canceled} · 未取得 {unavailable}",
        children.len()
    );
    if unreadable > 0 {
        progress.push_str(&format!(" · 読込不可 {unreadable}"));
    }
    progress
}

fn relation(
    tree: &mut UiTree,
    host: WidgetId,
    item: &Relation,
    kind: &str,
    controls: &mut Controls,
) {
    let row = tree.insert(
        Some(host),
        Container::new(Style {
            align_items: AlignItems::START,
            ..style::row(8.0)
        }),
    );
    let description = tree.insert(
        Some(row),
        Container::new(Style {
            flex_direction: FlexDirection::Column,
            flex_grow: 1.0,
            flex_shrink: 1.0,
            flex_basis: length(0.0),
            min_size: LayoutSize {
                width: length(0.0),
                height: auto(),
            },
            gap: style::gap(3.0),
            ..Default::default()
        }),
    );
    tree.insert(
        Some(description),
        Label::new(&item.label)
            .font_size(crate::appearance::font(12.0))
            .wrap(true),
    );
    let (state, tone) = match item.workflow.filter(|_| item.task.is_some()) {
        Some(Workflow::Done) => ("完了", Tone::Success),
        Some(Workflow::Canceled) => ("キャンセル", Tone::Neutral),
        Some(workflow) => (
            workflow.label(),
            if workflow == Workflow::InProgress {
                Tone::Accent
            } else {
                Tone::Neutral
            },
        ),
        None if item.problem.is_some() => ("読込不可", Tone::Warning),
        None => ("未取得", Tone::Warning),
    };
    let state_row = tree.insert(Some(description), Container::wrapping_row(4.0, 4.0));
    tree.insert(Some(state_row), Tag::new(state).tone(tone));
    if let Some(problem) = &item.problem {
        muted(
            tree,
            description,
            format!("{problem}。情報源を確認してください。完了や前提の充足には数えません。"),
        );
    }
    if let Some(task) = &item.task {
        let action = format!("{kind}「{}」を開く", item.label);
        let button = tree.insert(
            Some(row),
            Button::new("開く")
                .control_size(ControlSize::Small)
                .tooltip(&action),
        );
        tree.set_accessible_label(button, action);
        controls
            .buttons
            .push((button, Action::OpenRelated(task.clone())));
    }
}

fn heading(tree: &mut UiTree, host: WidgetId, value: &str) {
    tree.insert(
        Some(host),
        Label::new(value)
            .font_size(crate::appearance::font(12.0))
            .weight(700)
            .color(Role::Muted)
            .wrap(true),
    );
}

fn muted(tree: &mut UiTree, host: WidgetId, value: impl Into<String>) {
    tree.insert(
        Some(host),
        Label::new(value)
            .font_size(crate::appearance::font(11.0))
            .wrap(true)
            .color(Role::Muted),
    );
}

#[cfg(test)]
mod tests {
    use noa_gpui_core::{Event, Key, Modifiers};
    use noa_gpui_scene::Size;
    use noa_gpui_text::TextStore;

    use tasks::model::types::{State, TaskRef};
    use tasks::workspace::{self, WorkspaceData};

    use super::*;

    fn task(id: &str, title: &str) -> Task {
        Task {
            r#ref: TaskRef::Local(id.into()),
            title: title.into(),
            body: Some(String::new()),
            state: State::Open,
            labels: Vec::new(),
            updated: 1,
            url: None,
            closed: None,
            problem: None,
        }
    }

    fn texts(tree: &UiTree, id: WidgetId, values: &mut Vec<String>) {
        if let Some(label) = tree.get::<Label>(id) {
            values.push(label.text().into());
        }
        if let Some(tag) = tree.get::<Tag>(id) {
            values.push(tag.text().into());
        }
        for child in tree.children(id) {
            texts(tree, *child, values);
        }
    }

    #[test]
    fn progress_separates_canceled_and_missing_children_from_completed_work() {
        let parent = task("t-parent", "全体の作業");
        let done = task("t-done", "完了した作業");
        let canceled = task("t-canceled", "不要になった作業");
        let open = task("t-open", "これからの作業");
        let missing = task("t-missing", "現在取得していない作業");
        let mut data = WorkspaceData::default();
        for (child, workflow) in [
            (&done, Workflow::Done),
            (&canceled, Workflow::Canceled),
            (&open, Workflow::Todo),
            (&missing, Workflow::Done),
        ] {
            let meta = data
                .tasks
                .entry(workspace::task_key(&child.r#ref))
                .or_default();
            meta.parent = Some(workspace::task_key(&parent.r#ref));
            meta.workflow = Some(workflow);
        }
        let graph = TaskGraph::new([&parent, &done, &canceled, &open], &[], &data);
        let summary = Summary::new(&graph, &parent);
        assert_eq!(
            child_progress(&summary.children),
            "完了 1 / 全 4 件 · 未完了 1 · キャンセル 1 · 未取得 1"
        );
        let mut tree = UiTree::new();
        let host = tree.insert(None, Container::new(style::fill()));
        let controls = insert(&mut tree, host, &summary);
        assert_eq!(controls.buttons.len(), 3);
        assert!(controls.buttons.iter().all(|(_, action)| {
            matches!(action, Action::OpenRelated(task) if task != &missing.r#ref)
        }));
        let mut labels = Vec::new();
        texts(&tree, host, &mut labels);
        assert!(
            labels
                .iter()
                .any(|value| value.contains("プロパティで関係"))
        );
    }

    #[test]
    fn resolved_dependencies_show_their_actual_states_and_unlock_readiness() {
        let next = task("t-next", "次の作業");
        let prior = task("t-prior", "中止した前提作業");
        let mut data = WorkspaceData::default();
        data.tasks
            .entry(workspace::task_key(&next.r#ref))
            .or_default()
            .blocked_by = vec![workspace::task_key(&prior.r#ref)];
        data.tasks
            .entry(workspace::task_key(&prior.r#ref))
            .or_default()
            .workflow = Some(Workflow::Canceled);
        let graph = TaskGraph::new([&next, &prior], &[], &data);
        let summary = Summary::new(&graph, &next);
        let mut tree = UiTree::new();
        let host = tree.insert(None, Container::new(style::fill()));
        insert(&mut tree, host, &summary);
        let mut labels = Vec::new();
        texts(&tree, host, &mut labels);
        assert!(labels.contains(&"前提を確認済み".into()));
        assert!(labels.contains(&"キャンセル".into()));
        assert!(labels.contains(&"着手可能".into()));
        assert!(!labels.contains(&"完了".into()));
    }

    #[test]
    fn unreadable_children_show_the_problem_and_keep_a_diagnostic_link() {
        let parent = task("t-parent", "全体の作業");
        let mut child = task("t-child", "読み込めない子タスク");
        child.problem = Some("先頭の区切りがありません".into());
        let mut data = WorkspaceData::default();
        let meta = data
            .tasks
            .entry(workspace::task_key(&child.r#ref))
            .or_default();
        meta.parent = Some(workspace::task_key(&parent.r#ref));
        meta.workflow = Some(Workflow::Done);
        let graph = TaskGraph::new([&parent, &child], &[], &data);
        let summary = Summary::new(&graph, &parent);
        assert_eq!(
            child_progress(&summary.children),
            "完了 0 / 全 1 件 · 未完了 0 · キャンセル 0 · 未取得 0 · 読込不可 1"
        );
        let mut tree = UiTree::new();
        let host = tree.insert(None, Container::new(style::fill()));
        let controls = insert(&mut tree, host, &summary);
        assert_eq!(controls.buttons.len(), 1);
        assert_eq!(controls.buttons[0].1, Action::OpenRelated(child.r#ref));
        let mut labels = Vec::new();
        texts(&tree, host, &mut labels);
        assert!(labels.contains(&"読込不可".into()));
        assert!(
            labels
                .iter()
                .any(|value| value.contains("先頭の区切りがありません"))
        );
        assert!(!labels.contains(&"完了".into()));
    }

    #[test]
    fn a_long_relation_wraps_and_its_button_works_from_the_keyboard() {
        let next = task("t-next", "次の作業");
        let prior = task("t-prior", &"長い先行タスクの日本語タイトル ".repeat(20));
        let mut data = WorkspaceData::default();
        data.tasks
            .entry(workspace::task_key(&next.r#ref))
            .or_default()
            .blocked_by = vec![workspace::task_key(&prior.r#ref)];
        let graph = TaskGraph::new([&next, &prior], &[], &data);
        let summary = Summary::new(&graph, &next);
        let mut tree = UiTree::new();
        let host = tree.insert(None, Container::new(style::fill()));
        let controls = insert(&mut tree, host, &summary);
        let mut text = TextStore::new(Default::default());
        tree.prepare(Size::new(300.0, 1200.0), &mut text);
        let button = controls.buttons[0].0;
        let row = tree.parent(button).unwrap();
        let button_bounds = tree.layout(button).unwrap().rect;
        let row_bounds = tree.layout(row).unwrap().rect;
        assert!(row_bounds.width <= 301.0);
        assert!(button_bounds.right() <= row_bounds.width + 1.0);
        tree.set_focus(Some(button));
        assert_eq!(tree.focused(), Some(button));
        tree.dispatch(
            Event::KeyDown {
                key: Key::Space,
                modifiers: Modifiers::default(),
            },
            &mut text,
        );
        let actions: Vec<_> = tree
            .take_messages()
            .iter()
            .filter_map(|message| controls.action(&tree, message))
            .collect();
        assert_eq!(actions, [Action::OpenRelated(prior.r#ref)]);
    }
}
