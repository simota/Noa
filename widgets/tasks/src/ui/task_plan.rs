//! The request and preview for an orchestrator-created task plan. A plan is
//! kept as one batch until the live feed confirms it was saved, so a retry
//! cannot silently create a second copy of its steps.

use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, TryRecvError};

use noa_gpui_core::style::FlexDirection;
use noa_gpui_core::widgets::{
    Button, ButtonClicked, Container, ControlSize, Label, PopUpButton, ScrollView, TextArea,
    TextChanged,
};
use noa_gpui_core::{Message, Role, Style, UiTree, WidgetId};

use tasks::auto_assign::{self, PlanError, Planner};
use tasks::model::types::{AgentKind, TaskRef};
use tasks::task_plan::{self, Batch, Job, Plan, Planning, Request};

use super::auto::{Env, Wake};
use super::forms::FormOutcome;
use super::style::{self, DETAIL_WIDTH, gap};

pub(crate) type PlanFn = dyn Fn(Job, Wake) -> Planning;
pub(crate) type SaveResult = Result<Vec<TaskRef>, String>;

pub(super) struct SavedPlan {
    pub batch: Batch,
    pub tasks: Vec<TaskRef>,
}

pub(super) struct Hooks {
    pub plan: Box<PlanFn>,
}

impl Hooks {
    pub fn system() -> Self {
        Self {
            plan: Box::new(task_plan::spawn),
        }
    }
}

#[derive(Clone, Copy)]
struct Ids {
    input: WidgetId,
    request_summary: WidgetId,
    edit_request: WidgetId,
    objective: WidgetId,
    planner: WidgetId,
    generate: WidgetId,
    stop: WidgetId,
    notice: WidgetId,
    preview: WidgetId,
    save: WidgetId,
    cancel: WidgetId,
}

struct Running {
    planner: Planner,
    planning: Planning,
    objective: String,
}

pub(super) struct PlanForm {
    planners: Vec<Planner>,
    running: Option<Running>,
    batch: Option<Batch>,
    saving: Option<Receiver<SaveResult>>,
    note: String,
    editing: bool,
    ids: Option<Ids>,
}

impl std::fmt::Debug for PlanForm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlanForm")
            .field("running", &self.running.is_some())
            .field("batch", &self.batch)
            .field("saving", &self.saving.is_some())
            .finish()
    }
}

impl PlanForm {
    pub fn new(agents: &[AgentKind]) -> Self {
        let installed: Vec<_> = agents.iter().map(|agent| agent.command()).collect();
        Self {
            planners: auto_assign::planners(&installed),
            running: None,
            batch: None,
            saving: None,
            note: String::new(),
            editing: true,
            ids: None,
        }
    }

    pub fn insert(&mut self, tree: &mut UiTree, host: WidgetId) {
        let column = tree.insert(
            Some(host),
            ScrollView::new(Style {
                flex_direction: FlexDirection::Column,
                gap: gap(10.0),
                ..style::fill()
            }),
        );
        tree.insert(
            Some(column),
            Label::new("Noaに計画を依頼")
                .font_size(crate::appearance::font(15.0))
                .weight(crate::chrome::text::STRONG)
                .wrap(true),
        );
        let input = tree.insert(
            Some(column),
            Container::new(Style {
                flex_direction: FlexDirection::Column,
                flex_shrink: 0.0,
                gap: gap(8.0),
                ..Default::default()
            }),
        );
        tree.insert(
            Some(input),
            Label::new("やりたいことを伝えると、オーケストレーターが全工程の作業内容・完了条件・順序をまとめます。")
                .font_size(crate::appearance::font(12.0))
                .color(Role::Muted)
                .wrap(true),
        );
        let objective = tree.insert(
            Some(input),
            TextArea::new("何を実現したいですか？ 条件や希望もまとめて入力してください。")
                .width(DETAIL_WIDTH - 40.0)
                .min_lines(6),
        );
        tree.set_autosave_name(objective, "tasks/plan/request");
        tree.insert(
            Some(input),
            Label::new("計画を担当するエージェント")
                .font_size(crate::appearance::font(12.0))
                .color(Role::Muted),
        );
        let labels = if self.planners.is_empty() {
            vec!["利用できるエージェントがありません".to_owned()]
        } else {
            self.planners.iter().map(Planner::label).collect()
        };
        let planner = tree.insert(
            Some(input),
            PopUpButton::new(labels)
                .control_size(crate::chrome::controls::control_size(ControlSize::Small)),
        );
        tree.set_autosave_name(planner, "tasks/plan/planner");
        let generation = tree.insert(Some(input), Container::new(style::row(8.0)));
        let generate = tree.insert(Some(generation), Button::new("全工程を計画"));
        let stop = tree.insert(Some(generation), Button::new("計画を中止"));
        tree.set_autosave_name(generate, "tasks/plan/generate");
        tree.set_autosave_name(stop, "tasks/plan/stop");
        let request_summary = tree.insert(
            Some(column),
            Label::new("")
                .font_size(crate::appearance::font(12.0))
                .color(Role::Muted)
                .wrap(true)
                .max_lines(3),
        );
        let edit_request = tree.insert(
            Some(column),
            Button::new("依頼を編集・再計画").control_size(ControlSize::Small),
        );
        tree.set_autosave_name(edit_request, "tasks/plan/edit-request");
        let notice = tree.insert(
            Some(column),
            Label::new("")
                .font_size(crate::appearance::font(12.0))
                .wrap(true)
                .selectable(true),
        );
        let preview = tree.insert(
            Some(column),
            Label::new("")
                .font_size(crate::appearance::font(12.0))
                .wrap(true)
                .selectable(true),
        );
        tree.set_autosave_name(preview, "tasks/plan/preview");
        let footer = tree.insert(
            Some(host),
            Container::new(Style {
                flex_direction: FlexDirection::Column,
                flex_shrink: 0.0,
                gap: gap(8.0),
                ..Default::default()
            }),
        );
        tree.insert(
            Some(footer),
            Label::new("作成後は各工程の本文・優先度・依存関係を編集でき、工程も追加できます。作業は各タスクの「実行」から開始します。")
                .font_size(crate::appearance::font(12.0))
                .color(Role::Muted)
                .wrap(true),
        );
        let buttons = tree.insert(Some(footer), Container::new(style::row(8.0)));
        let save = tree.insert(Some(buttons), Button::new("工程を作成"));
        let cancel = tree.insert(Some(buttons), Button::new("閉じる (Esc)"));
        tree.set_autosave_name(save, "tasks/plan/save");
        self.ids = Some(Ids {
            input,
            request_summary,
            edit_request,
            objective,
            planner,
            generate,
            stop,
            notice,
            preview,
            save,
            cancel,
        });
        let hidden: Vec<_> = tree
            .ancestors(host)
            .filter(|id| tree.is_hidden(*id))
            .collect();
        for id in hidden {
            tree.set_hidden(id, false);
        }
        self.render(tree);
        tree.set_focus(Some(objective));
    }

    fn objective(&self, tree: &UiTree) -> String {
        self.ids
            .and_then(|ids| tree.get::<TextArea>(ids.objective))
            .map(|field| field.text().trim().to_owned())
            .unwrap_or_default()
    }

    pub fn handle(
        &mut self,
        message: &Message,
        tree: &mut UiTree,
        env: &Env,
        hooks: &Hooks,
    ) -> FormOutcome {
        let Some(ids) = self.ids else {
            return FormOutcome::Pending;
        };
        if message.source == ids.objective && message.downcast_ref::<TextChanged>().is_some() {
            self.render(tree);
        }
        if message.downcast_ref::<ButtonClicked>().is_none() || self.saving.is_some() {
            return FormOutcome::Pending;
        }
        if message.source == ids.cancel {
            return FormOutcome::Cancel;
        }
        if message.source == ids.edit_request {
            self.editing = true;
            self.render(tree);
            tree.set_focus(Some(ids.objective));
        } else if message.source == ids.stop {
            self.cancel();
            self.note = "計画を中止しました。依頼内容を調整して再試行できます。".into();
            self.render(tree);
        } else if message.source == ids.generate && self.running.is_none() {
            let objective = self.objective(tree);
            let planner = tree
                .get::<PopUpButton>(ids.planner)
                .and_then(|menu| self.planners.get(menu.selected()))
                .copied();
            if let Some(planner) = planner.filter(|_| !objective.is_empty()) {
                let context = context(env.view);
                let job = Job {
                    planner,
                    shell: tasks::shell::login_shell(),
                    cwd: env.view.repo.clone(),
                    request: Request {
                        objective: objective.clone(),
                        context,
                    },
                };
                let wake = env.wake.clone();
                let planning = (hooks.plan)(
                    job,
                    Box::new(move || {
                        if let Some(wake) = &wake {
                            wake();
                        }
                    }),
                );
                self.running = Some(Running {
                    planner,
                    planning,
                    objective,
                });
                self.note.clear();
                let _ = self.poll(tree, (env.hooks.clock)());
                self.render(tree);
            }
        } else if message.source == ids.save
            && self.running.is_none()
            && let Some(batch) = &self.batch
            && batch.request == self.objective(tree)
        {
            return FormOutcome::SubmitPlan(batch.clone());
        }
        FormOutcome::Pending
    }

    /// A failed or stale result leaves the previous preview and request intact.
    pub fn poll(&mut self, tree: &mut UiTree, now: u64) -> Option<SavedPlan> {
        if let Some(saving) = &self.saving {
            let result = match saving.try_recv() {
                Ok(result) => result,
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Disconnected) => Err(
                    "保存処理との接続が切れました。再試行すると同じ工程の保存を確認します。".into(),
                ),
            };
            self.saving = None;
            match result {
                Ok(tasks) => {
                    return Some(SavedPlan {
                        batch: self.batch.take().expect("a saved plan has a batch"),
                        tasks,
                    });
                }
                Err(error) => {
                    self.note = format!(
                        "工程を作成できません: {error}。計画を保持しています。再試行できます。"
                    );
                    self.render(tree);
                }
            }
        }
        let result = match &self.running {
            Some(running) => match running.planning.rx.try_recv() {
                Ok(result) => result,
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Disconnected) => Err(PlanError::Spawn(
                    "計画処理との接続が切れました。もう一度お試しください".into(),
                )),
            },
            None => return None,
        };
        let running = self.running.take().expect("a running planner was polled");
        if running.objective != self.objective(tree) {
            self.note = "計画中に依頼内容が変更されたため、結果を反映しませんでした。「全工程を計画」で新しい依頼を送信してください。".into();
        } else {
            match result {
                Ok(plan) => {
                    self.batch = Some(Batch::new(plan, running.objective, now));
                    self.editing = false;
                    self.note =
                        "計画ができました。内容を確認して「工程を作成」を押してください。".into();
                }
                Err(error) => {
                    self.note = failure(&error, running.planner);
                }
            }
        }
        self.render(tree);
        if !self.editing
            && let Some(ids) = self.ids
        {
            tree.set_focus(Some(ids.save));
        }
        None
    }

    pub fn saving(&mut self, rx: Receiver<SaveResult>, tree: &mut UiTree) {
        self.saving = Some(rx);
        self.render(tree);
    }

    pub fn is_saving(&self) -> bool {
        self.saving.is_some()
    }

    fn cancel(&mut self) {
        if let Some(running) = self.running.take() {
            running.planning.cancel.store(true, Ordering::Relaxed);
        }
    }

    fn render(&self, tree: &mut UiTree) {
        let Some(ids) = self.ids else {
            return;
        };
        let saving = self.saving.is_some();
        let running = self.running.is_some();
        let objective = self.objective(tree);
        let stale = self
            .batch
            .as_ref()
            .is_some_and(|batch| batch.request != objective);
        tree.set_hidden(ids.input, !self.editing);
        tree.set_hidden(ids.request_summary, self.editing);
        tree.set_hidden(ids.edit_request, self.editing);
        tree.set_enabled(ids.edit_request, !saving);
        let request_summary = format!("依頼: {objective}");
        tree.update::<Label, _>(ids.request_summary, |label, cx| {
            label.set_text(cx, request_summary)
        });
        tree.set_enabled(ids.objective, !saving);
        tree.set_enabled(
            ids.planner,
            !saving && !running && !self.planners.is_empty(),
        );
        tree.set_enabled(
            ids.generate,
            !saving && !running && !objective.is_empty() && !self.planners.is_empty(),
        );
        tree.set_hidden(ids.stop, !running);
        tree.set_enabled(
            ids.save,
            !saving && !running && self.batch.is_some() && !stale,
        );
        tree.set_enabled(ids.cancel, !saving);
        let note = if saving {
            "工程を作成しています…".into()
        } else if let Some(running) = &self.running {
            format!("{} が全工程を計画しています…", running.planner.label())
        } else if self.planners.is_empty() {
            "計画には claude または codex が必要です。インストール後に、このフォームを開き直してください。".into()
        } else if stale {
            "依頼内容が変更されています。「全工程を計画」で計画を更新してください。".into()
        } else {
            self.note.clone()
        };
        tree.update::<Label, _>(ids.notice, |label, cx| label.set_text(cx, note));
        let preview = self
            .batch
            .as_ref()
            .map(|batch| preview(&batch.plan))
            .unwrap_or_default();
        tree.set_hidden(ids.preview, preview.is_empty());
        tree.update::<Label, _>(ids.preview, |label, cx| label.set_text(cx, preview));
    }
}

impl Drop for PlanForm {
    fn drop(&mut self) {
        self.cancel();
    }
}

fn context(view: &super::View) -> String {
    let mut context = format!(
        "Repository: {}\nExisting task titles:\n",
        view.repo.display()
    );
    for task in super::all_tasks(view).into_iter().take(100) {
        let state = match task.state {
            tasks::model::types::State::Open => "open",
            tasks::model::types::State::Closed => "closed",
        };
        context.push_str(&format!(
            "- {} [{state}]: {}\n",
            task.r#ref.badge(),
            task.title
        ));
    }
    context
}

fn preview(plan: &Plan) -> String {
    let mut preview = format!(
        "{}\n\n{}\n\n全 {} 工程\n",
        plan.project,
        plan.summary,
        plan.steps.len()
    );
    for (index, step) in plan.steps.iter().enumerate() {
        preview.push_str(&format!(
            "\n{}. {}\n優先度: {} · 見積もり: {}\n{}\n",
            index + 1,
            step.title,
            step.priority.label(),
            step.estimate,
            step.body
        ));
        if !step.labels.is_empty() {
            preview.push_str(&format!("ラベル: {}\n", step.labels.join("、")));
        }
        if !step.blocked_by.is_empty() {
            let dependencies: Vec<_> = step
                .blocked_by
                .iter()
                .map(|id| {
                    plan.steps
                        .iter()
                        .position(|candidate| &candidate.id == id)
                        .map_or_else(|| id.clone(), |index| format!("工程 {}", index + 1))
                })
                .collect();
            preview.push_str(&format!("先に完了する工程: {}\n", dependencies.join("、")));
        }
    }
    preview
}

fn failure(error: &PlanError, planner: Planner) -> String {
    let reason = match error {
        PlanError::NoPlanner => "計画に使えるエージェントがありません".into(),
        PlanError::Cancelled => "計画を中止しました".into(),
        PlanError::Timeout(seconds) => format!("{seconds} 秒以内に計画が返りませんでした"),
        PlanError::Invalid(detail) => format!("計画の内容が不正です: {detail}"),
        other => other.message(&planner.label()),
    };
    format!("{reason}。依頼内容を保持しています。再試行できます。")
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::mpsc::{self, Sender};

    use noa_gpui_core::{Event, Key, Modifiers};
    use noa_gpui_platform::{Headless, Screen};
    use noa_gpui_scene::Size;
    use noa_gpui_text::TextStore;

    use tasks::auto_assign::Cancel;
    use tasks::workspace::{Change, Priority, task_key};

    use super::super::{Feed, Form, Intent, Layout, Tasks, View};
    use super::*;
    use crate::demo;

    #[derive(Default)]
    struct Calls {
        requests: Vec<(Planner, Request)>,
        generated: Vec<Sender<Result<Plan, PlanError>>>,
        cancelled: Vec<Cancel>,
        batches: Vec<Batch>,
        saved: Vec<Sender<SaveResult>>,
        intents: Vec<Intent>,
    }

    struct TestFeed {
        view: Option<View>,
        calls: Rc<RefCell<Calls>>,
    }

    impl Feed for TestFeed {
        fn poll(&mut self) -> Option<View> {
            self.view.take()
        }

        fn act(&mut self, intent: Intent) {
            self.calls.borrow_mut().intents.push(intent);
        }

        fn task_planner(&self) -> Option<Box<PlanFn>> {
            let calls = self.calls.clone();
            Some(Box::new(move |job, _wake| {
                let (tx, rx) = mpsc::channel();
                let cancel = Cancel::default();
                let mut calls = calls.borrow_mut();
                calls.requests.push((job.planner, job.request));
                calls.generated.push(tx);
                calls.cancelled.push(cancel.clone());
                Planning { rx, cancel }
            }))
        }

        fn create_plan(&mut self, batch: Batch) -> Receiver<SaveResult> {
            let (tx, rx) = mpsc::channel();
            let mut calls = self.calls.borrow_mut();
            calls.batches.push(batch);
            calls.saved.push(tx);
            rx
        }
    }

    struct Harness {
        screen: Tasks,
        text: TextStore,
        calls: Rc<RefCell<Calls>>,
    }

    impl Harness {
        fn new(view: View) -> Self {
            let calls = Rc::new(RefCell::new(Calls::default()));
            Self::with(
                Box::new(TestFeed {
                    view: Some(view),
                    calls: calls.clone(),
                }),
                calls,
            )
        }

        fn with(feed: Box<dyn Feed>, calls: Rc<RefCell<Calls>>) -> Self {
            let mut screen = Tasks::new(feed);
            screen.tree.set_reduce_motion(true);
            let mut text = TextStore::new(Default::default());
            screen.initialize_layout(None, &mut text);
            let mut harness = Self {
                screen,
                text,
                calls,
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

        fn id(&self, name: &str) -> WidgetId {
            fn find(tree: &UiTree, id: WidgetId, name: &str) -> Option<WidgetId> {
                if tree.autosave_name(id) == Some(name) {
                    return Some(id);
                }
                tree.children(id)
                    .iter()
                    .find_map(|id| find(tree, *id, name))
            }
            find(
                &self.screen.tree,
                self.screen.form_host,
                &format!("tasks/plan/{name}"),
            )
            .unwrap_or_else(|| panic!("missing plan control: {name}"))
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

        fn activate(&mut self, id: WidgetId) {
            if !self.screen.tree.is_enabled(id) {
                return;
            }
            self.screen.tree.set_focus(Some(id));
            self.key(Key::Space);
        }

        fn click(&mut self, name: &str) {
            self.activate(self.id(name));
        }

        fn open(&mut self) {
            self.activate(self.screen.plan_button);
        }

        fn request(&mut self, value: &str) {
            let id = self.id("request");
            self.screen.tree.set_focus(Some(id));
            self.screen.dispatch(
                Event::KeyDown {
                    key: Key::Char('a'),
                    modifiers: Modifiers {
                        ctrl: true,
                        command: true,
                        ..Default::default()
                    },
                },
                &mut self.text,
            );
            self.screen
                .dispatch(Event::Text(value.into()), &mut self.text);
            self.prepare();
        }

        fn request_text(&self) -> &str {
            self.screen
                .tree
                .get::<TextArea>(self.id("request"))
                .unwrap()
                .text()
        }

        fn wake(&mut self) {
            self.screen.woken(&mut self.text);
            self.prepare();
        }

        fn snapshot(&mut self, name: &str) {
            let Some(path) = std::env::var_os("NOA_TASK_PLAN_SNAPSHOTS") else {
                return;
            };
            let path = std::path::PathBuf::from(path);
            std::fs::create_dir_all(&path).unwrap();
            let mut renderer = Headless::new_or_software();
            for width in [1280, 720] {
                renderer
                    .render_screen(&mut self.screen, &mut self.text, (width, 860), 2.0)
                    .unwrap()
                    .save_png(&path.join(format!("{name}-{width}.png")))
                    .unwrap();
            }
            self.prepare();
        }
    }

    fn sample_plan() -> Plan {
        demo::canned_task_plan(Job {
            planner: auto_assign::PLANNERS[0],
            shell: "/unused".into(),
            cwd: "/unused".into(),
            request: Request {
                objective: "検索を追加".into(),
                context: String::new(),
            },
        })
        .rx
        .recv()
        .unwrap()
        .unwrap()
    }

    #[test]
    fn task_plan_demo_creates_editable_steps_and_relationships_without_a_cli() {
        let mut h = Harness::with(Box::<demo::DemoFeed>::default(), Rc::default());
        let before = h.screen.view.tasks.len();
        h.open();
        h.request("タスクに検索機能を追加して、動作も確認したい");
        h.snapshot("request");
        h.click("generate");
        assert_eq!(
            h.screen.view.tasks.len(),
            before,
            "a preview creates no tasks"
        );
        let preview = h.screen.tree.get::<Label>(h.id("preview")).unwrap().text();
        assert!(preview.contains("全 3 工程") && preview.contains("先に完了する工程: 工程 1"));
        h.snapshot("preview");
        h.click("edit-request");
        assert_eq!(
            h.request_text(),
            "タスクに検索機能を追加して、動作も確認したい"
        );
        h.click("generate");
        h.click("save");
        assert!(h.screen.form.is_none());
        assert_eq!(h.screen.view.tasks.len(), before + 3);
        assert_eq!(h.screen.layout, Layout::List);
        assert_eq!(h.screen.planning.section, "project:Noaの計画デモ");
        let steps: Vec<_> = h.screen.view.tasks[before..].to_vec();
        let first = h.screen.planning.workspace.meta(&steps[0].r#ref);
        let second = h.screen.planning.workspace.meta(&steps[1].r#ref);
        assert_eq!(first.priority, Priority::High);
        assert_eq!(second.blocked_by, [task_key(&steps[0].r#ref)]);
        h.screen
            .planning
            .workspace
            .apply(
                &[steps[0].r#ref.clone()],
                &[Change::Priority(Priority::Low)],
                42,
            )
            .unwrap();
        assert_eq!(
            h.screen.planning.workspace.meta(&steps[0].r#ref).priority,
            Priority::Low
        );
        let TaskRef::Local(id) = &steps[0].r#ref else {
            panic!("local step")
        };
        h.screen.open_form(Form::edit(id, &steps[0]), &mut h.text);
        assert!(
            h.screen.form.is_some(),
            "generated content uses the normal editor"
        );
        h.screen.close_form(&mut h.text);
        h.screen.open_form(Form::new_task(), &mut h.text);
        assert!(h.screen.form.is_some(), "manual additions remain available");
    }

    #[test]
    fn task_plan_stale_answer_is_discarded_and_close_cancels_the_planner() {
        let mut h = Harness::new(demo::view());
        h.open();
        h.request("最初の依頼");
        h.click("generate");
        h.request("変更した依頼");
        h.calls.borrow().generated[0]
            .send(Ok(sample_plan()))
            .unwrap();
        h.wake();
        assert_eq!(h.request_text(), "変更した依頼");
        assert!(!h.screen.tree.is_enabled(h.id("save")));
        assert!(h.screen.tree.is_hidden(h.id("preview")));
        h.click("generate");
        h.key(Key::Escape);
        assert!(h.screen.form.is_none());
        assert!(h.calls.borrow().cancelled[1].load(Ordering::Relaxed));
        assert!(
            h.calls.borrow().generated[1]
                .send(Ok(sample_plan()))
                .is_err()
        );
    }

    #[test]
    fn task_plan_failed_generation_keeps_the_request_and_can_retry_with_another_agent() {
        let mut h = Harness::new(demo::view());
        h.open();
        h.request("ログイン画面を改善したい");
        h.click("generate");
        h.calls.borrow().generated[0]
            .send(Err(PlanError::Timeout(120)))
            .unwrap();
        h.wake();
        assert_eq!(h.request_text(), "ログイン画面を改善したい");
        h.click("planner");
        h.key(Key::ArrowDown);
        h.key(Key::Enter);
        h.click("generate");
        assert_eq!(h.calls.borrow().requests[1].0.agent, "codex");
        assert_eq!(
            h.calls.borrow().requests[1].1.objective,
            "ログイン画面を改善したい"
        );
        assert!(h.calls.borrow().requests[1].1.context.contains("[open]"));
        h.click("stop");
        assert!(h.calls.borrow().cancelled[1].load(Ordering::Relaxed));
        assert_eq!(h.request_text(), "ログイン画面を改善したい");
    }

    #[test]
    fn task_plan_save_is_single_flight_and_failure_retries_the_same_batch() {
        let mut h = Harness::new(demo::view());
        h.open();
        h.request("検索を追加");
        h.click("generate");
        h.calls.borrow().generated[0]
            .send(Ok(sample_plan()))
            .unwrap();
        h.wake();
        h.click("save");
        h.click("save");
        h.key(Key::Escape);
        h.screen.open_form(Form::new_task(), &mut h.text);
        assert_eq!(h.calls.borrow().batches.len(), 1);
        assert_eq!(h.request_text(), "検索を追加");
        assert!(h.screen.form.is_some());
        h.calls.borrow().saved[0]
            .send(Err("競合を検出".into()))
            .unwrap();
        h.wake();
        assert!(h.screen.tree.is_enabled(h.id("save")));
        h.click("save");
        assert_eq!(h.calls.borrow().batches[0], h.calls.borrow().batches[1]);
        let refs = h.calls.borrow().batches[1].task_refs();
        h.calls.borrow().saved[1].send(Ok(refs)).unwrap();
        h.wake();
        assert!(h.screen.form.is_none());
        assert!(
            h.calls.borrow().intents.is_empty(),
            "planning never launches work"
        );
    }

    #[test]
    fn task_plan_requires_an_objective_and_an_installed_planner() {
        let mut h = Harness::new(demo::view());
        h.open();
        h.click("generate");
        assert!(h.calls.borrow().requests.is_empty());
        h.request("  \n  ");
        assert!(!h.screen.tree.is_enabled(h.id("generate")));
        let mut view = demo::view();
        view.agents = Some(vec![AgentKind::Agy]);
        let mut h = Harness::new(view);
        h.open();
        h.request("タスクを計画");
        h.click("generate");
        assert!(h.calls.borrow().requests.is_empty());
    }

    #[test]
    fn task_plan_is_available_from_the_empty_list_and_command_palette() {
        let mut view = demo::view();
        view.tasks.clear();
        view.github.tasks.clear();
        let mut h = Harness::new(view);
        let empty_action = h
            .screen
            .planning
            .row_controls
            .buttons
            .iter()
            .find_map(|(id, action)| {
                matches!(action, super::super::organizer::Action::Plan).then_some(*id)
            })
            .expect("planning is the empty list's action");
        h.activate(empty_action);
        assert!(h.screen.form.is_some());
        h.key(Key::Escape);
        h.activate(h.screen.planning.palette_button);
        h.screen
            .dispatch(Event::Text("Noaに計画".into()), &mut h.text);
        h.key(Key::Enter);
        assert!(h.screen.form.is_some());
        assert_eq!(h.request_text(), "");
    }
}
