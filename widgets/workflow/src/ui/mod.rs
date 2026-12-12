mod canvas;
mod editor;
mod evidence;
mod style;

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::path::PathBuf;

use noa_gpui_core::style::{AlignItems, FlexDirection, Size as LayoutSize, length};
use noa_gpui_core::widgets::{
    Button, ButtonClicked, Container, ControlSize, Label, MenuChosen, MenuItem, PopUpButton,
    PullDownButton, ScrollView, SegmentMode, SegmentedControl, SelectionChanged, TextArea,
    TextChanged, TextField, TextView, Tone,
};
use noa_gpui_core::{
    Event, Key, Length, Message, PointerButton, Role, Style, StylePatch, UiTree, WidgetId,
};
use noa_gpui_platform::Screen;
use noa_gpui_scene::{Point, Rect, Size};
use noa_gpui_text::TextStore;
use workflow::client::Channel;
use workflow::model::{AgentChoice, AgentPreset, NodeKind, NodeState, WorkflowDefinition};
use workflow::runner::{Connection, Intent, View};

use editor::Editor;

use crate::chrome::alert::{self, Alert};
use crate::chrome::controls::control_size;
use crate::chrome::destructive;
use crate::chrome::emphasis::{self, Emphasis};
use crate::chrome::header::{self, Header};
use crate::chrome::link;
use crate::chrome::look::{Look, state_mark};
use crate::chrome::status::{self, Presence, StatusBar};
use crate::chrome::tag::Tag;
use crate::chrome::text::Text;

const SCREEN_NAME: &str = "Workflow";
const STATUS_WIDTH: (f32, f32) = (0.0, 360.0);

struct Chrome {
    band: Header,
    state_tag: WidgetId,
    state_word: WidgetId,
    prepare: WidgetId,
    save: WidgetId,
    nav: WidgetId,
    views: WidgetId,
    /// Beside the view tabs: the canvas / detail switch of a narrow window.
    panes: WidgetId,
    toolbar: WidgetId,
}

fn insert_chrome(tree: &mut UiTree, root: WidgetId) -> Chrome {
    let band = header::header(tree, root, SCREEN_NAME);
    let state_tag = tree.insert(Some(band.tags), Tag::new(""));
    let state_word = tree.insert(Some(band.tags), Text::Note.label(""));
    let action =
        |label: &str| emphasis::button(label, Emphasis::Normal).control_size(ControlSize::Small);
    let prepare = tree.insert(Some(band.actions), action("新しい実行を準備"));
    let save = tree.insert(
        Some(band.actions),
        action("フローを保存").tooltip("編集したフローを保存します（⌘/Ctrl S）"),
    );
    let nav = tree.insert(
        Some(root),
        Container::wrapping_row(14.0, 6.0)
            .padding(crate::appearance::space(8.0))
            .align_items(AlignItems::CENTER)
            .background(Role::Surface),
    );
    let line = tree.insert(
        Some(nav),
        Container::row()
            .gap(crate::appearance::space(8.0))
            .align_items(AlignItems::CENTER),
    );
    let views = tree.insert(Some(line), Container::row());
    let panes = tree.insert(Some(line), Container::row());
    let toolbar = tree.insert(
        Some(nav),
        Container::wrapping_row(6.0, 6.0).align_items(AlignItems::CENTER),
    );
    Chrome {
        band,
        state_tag,
        state_word,
        prepare,
        save,
        nav,
        views,
        panes,
        toolbar,
    }
}

/// The type role of a line of text: Screen, Body, Body in muted ink, or Note.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Words {
    Title,
    Body,
    Explain,
    Note,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tab {
    Plan,
    Build,
    Run,
    History,
}

impl Tab {
    fn label(self) -> &'static str {
        match self {
            Tab::Plan => "依頼・計画",
            Tab::Build => "構築",
            Tab::Run => "実行",
            Tab::History => "履歴",
        }
    }
}

#[derive(Clone, PartialEq)]
enum Action {
    Tab(Tab),
    Prepare,
    Select(String),
    SavedRun,
    Settings,
    Add(NodeKind),
    Palette,
    Source(String),
    Connect(String),
    Disconnect(String, String),
    Delete(String),
    Undo,
    Redo,
    Arrange,
    Zoom(f32),
    Fit,
    Details,
    Apply,
    Save,
    Validate,
    Generate,
    ApplyPlanning(String),
    PreviewPlanning(String),
    CancelPlanning,
    FocusPlanning,
    ReconcilePlanning,
    Start,
    Pause,
    Resume,
    Cancel,
    Decline,
    KeepRunning,
    ConfirmCancel,
    Approve(String, String),
    Retry(String),
    Repair,
    Reconcile(String),
    Focus(String),
    Answer(AnswerTarget),
    Refresh,
    Reload,
    Evidence(PathBuf, String, String),
    PreviewText(String, String),
    ClosePreview,
    SavePreset,
    ApplyPreset(usize),
    OpenTask,
}

#[derive(Clone, PartialEq)]
struct AnswerTarget {
    run_id: String,
    node_id: String,
    attempt: u32,
    request_id: String,
    input_sequence: u64,
}

#[derive(Clone, PartialEq)]
enum Field {
    Title,
    Instruction,
    Timeout,
    Retries,
    Name,
    Duration,
    Parallel,
    Repairs,
    Cost,
    Objective,
    Provider,
    Model,
    Effort,
    PresetName,
    Answer(String),
}

#[derive(Default, Clone)]
struct Form {
    node: Option<String>,
    title: String,
    instruction: String,
    timeout: String,
    retries: String,
    name: String,
    duration: String,
    parallel: String,
    repairs: String,
    cost: String,
    agent: AgentChoice,
    dirty: bool,
}

/// The control that had keyboard focus, named by what it stands for rather
/// than by its widget, so the same control can take focus back once the part
/// of the window it lives in is built again.
#[derive(Clone, PartialEq)]
enum Focused {
    Views,
    Panes,
    /// The `n`th control, in build order, that triggers the action.
    Action(Action, usize),
    Menu(Vec<Action>),
    Field(Field, std::ops::Range<usize>),
}

struct Drag {
    node: String,
    pointer: Point,
    origin: workflow::model::Point,
    before: WorkflowDefinition,
}

pub(crate) struct WorkflowScreen {
    tree: UiTree,
    header: Chrome,
    status_bar: StatusBar,
    alert: Alert,
    problem: Option<(Look, String)>,
    view_tabs: Vec<Tab>,
    views: Option<WidgetId>,
    pane_switch: Option<WidgetId>,
    /// Pull-down menus and the action of each of their items.
    menus: Vec<(WidgetId, Vec<Action>)>,
    body: WidgetId,
    palette: WidgetId,
    canvas_host: Option<WidgetId>,
    canvas: Option<canvas::Canvas>,
    inspector: Option<WidgetId>,
    decision_dock: Option<(WidgetId, WidgetId)>,
    canvas_follow: bool,
    canvas_auto: Option<Point>,
    follow_pending: bool,
    showing_run: bool,
    actions: Vec<(WidgetId, Action)>,
    fields: Vec<(WidgetId, Field)>,
    origin_task: Option<workflow::tasks::TaskOrigin>,
    has_ember_draft: bool,
    preset_name: String,
    editor: Editor,
    view: View,
    channel: Option<Channel>,
    demo: bool,
    saved_sample: bool,
    tab: Tab,
    selected_run: Option<String>,
    /// The selection was made for the person (the stage that needs them), so a
    /// newer wait may replace it; their own choice is never replaced.
    selection_followed: bool,
    preparing_run: bool,
    start_pending: bool,
    generation_pending: bool,
    seen_plan: Option<String>,
    applied_plan: Option<String>,
    objective: String,
    answers: BTreeMap<String, String>,
    form: Form,
    notice: String,
    zoom: f32,
    narrow: bool,
    detail_only: bool,
    show_palette: bool,
    viewport: Size,
    built: bool,
    /// The appearance the window was last built for. The destructive buttons
    /// and the canvas's attention bars take fixed colours from the theme, so a
    /// change of appearance builds the window again.
    drawn_for: noa_gpui_core::Appearance,
    deferred_inspector: bool,
    drag: Option<Drag>,
    connecting: bool,
    confirm_cancel: bool,
    /// The control that opened the stop confirmation; focus returns to it.
    confirm_return: Option<(Action, bool)>,
    evidence_preview: Option<(String, String)>,
    /// Every command handed towards the runner, so a test can tell none was.
    #[cfg(test)]
    sent: Vec<Intent>,
}

/// Below this window width the canvas and the detail take turns: the canvas
/// keeps at least 732 points beside the detail pane, which grows with the text.
fn narrow_below() -> f32 {
    732.0 + crate::appearance::font(308.0)
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}
fn short(value: &str) -> String {
    value.chars().take(12).collect()
}
fn clipped(value: &str, count: usize) -> String {
    let mut chars = value.chars();
    let part: String = chars.by_ref().take(count).collect();
    if chars.next().is_some() {
        format!("{part}…")
    } else {
        part
    }
}

fn event_label(kind: &str) -> &str {
    match kind {
        "created" => "作成",
        "scheduled" => "予定",
        "started" => "開始",
        "observed" => "観測",
        "succeeded" => "完了",
        "failed" => "問題あり",
        "timeout" => "時間切れ",
        "retry" | "retry_scheduled" => "再試行",
        "retry_target" => "再試行の対象",
        "repair" => "修正",
        "paused" => "一時停止",
        "resumed" => "再開",
        "reconciling" => "照合",
        "cancel_requested" => "中断を要求",
        "canceled" => "中断",
        "approval_waiting" => "承認待ち",
        "approved" => "承認",
        "approval_invalidated" | "invalidated" => "無効化",
        "target_changed" => "対象の変更",
        "limit_reached" => "上限到達",
        "cost_observed" => "費用を取得",
        "cost_unknown" => "費用不明",
        other => other,
    }
}

/// Moving to another stage, pane, view or document drops the stop
/// confirmation: it is asked about what was on screen, and is not carried
/// to where the person went (where a button named for that place must act).
fn leaves_confirmation(action: &Action) -> bool {
    matches!(
        action,
        Action::Select(_)
            | Action::Details
            | Action::Tab(_)
            | Action::Prepare
            | Action::SavedRun
            | Action::Settings
            | Action::Validate
            | Action::Evidence(..)
            | Action::PreviewText(..)
            | Action::PreviewPlanning(_)
    )
}

fn same_question(previous: &View, current: &View, node_id: &str) -> bool {
    let (Some(previous), Some(current)) = (&previous.run, &current.run) else {
        return false;
    };
    let (Some(before), Some(after)) = (previous.nodes.get(node_id), current.nodes.get(node_id))
    else {
        return false;
    };
    previous.id == current.id
        && before.attempt == after.attempt
        && before.request_id == after.request_id
        && before.input_sequence.is_some()
        && before.input_sequence == after.input_sequence
        && before.state == NodeState::Waiting
        && after.state == NodeState::Waiting
        && before.message == after.message
}

impl WorkflowScreen {
    /// A draft from Ember uses the same explicit start form as a new task.
    /// There is no Tasks identity and no assumed connection to an Ember run.
    pub fn with_ember(mut self, objective: String) -> Self {
        self.has_ember_draft = true;
        self.objective = objective;
        self.preparing_run = true;
        self.selected_run = None;
        self.start_pending = false;
        self.tab = Tab::Plan;
        self.detail_only = true;
        self.view.notice = Some(
            "エンバーから引き継いだ下書きです。依頼を確認し、Noaに工程の作成を依頼できます。"
                .into(),
        );
        self
    }

    pub fn with_task(mut self, origin: workflow::tasks::TaskOrigin, objective: String) -> Self {
        self.origin_task = Some(origin);
        self.objective = objective;
        self.preparing_run = true;
        self.selected_run = None;
        self.start_pending = false;
        self.tab = Tab::Plan;
        self.detail_only = true;
        self
    }

    pub fn saved(run: workflow::model::Run) -> Self {
        let mut screen = Self::new(
            View {
                repository: run.repository.clone(),
                definition: run.definition.clone(),
                version: 0,
                run: Some(run),
                connection: Connection::Disconnected("保存済みの実行を閲覧中".into()),
                notice: None,
                can_control: false,
                deferred: false,
                presets: Vec::new(),
                planning: None,
            },
            None,
            false,
        );
        screen.tab = Tab::Run;
        screen.preparing_run = false;
        screen
    }
    pub fn demo(kind: &str) -> Self {
        if kind == "saved" {
            let mut screen = Self::saved(workflow::model::Run::demo());
            screen.saved_sample = true;
            screen.notice.clear();
            return screen;
        }
        let run = match kind {
            "approval" => Some(workflow::engine::demo_waiting(now())),
            "failed" => Some(workflow::engine::demo_failed(now())),
            _ => None,
        };
        let definition = run
            .as_ref()
            .map_or_else(WorkflowDefinition::standard, |r| r.definition.clone());
        let view = View {
            repository: PathBuf::from("/workspace/Noa"),
            definition,
            version: 1,
            run,
            connection: Connection::Connected,
            notice: None,
            can_control: true,
            deferred: false,
            presets: Vec::new(),
            planning: None,
        };
        let mut screen = Self::new(view, None, true);
        if kind == "editor" {
            screen.tab = Tab::Build;
        } else if kind == "planning" {
            screen.tab = Tab::Plan;
            screen.objective = "検索結果を絞り込めるようにしたい。既存の検索操作を保ち、フィルタの解除と空の結果も確認したい。".into();
        } else {
            screen.tab = Tab::Run;
            screen.selected_run = Some(
                if kind == "failed" {
                    "verify"
                } else {
                    "approval"
                }
                .into(),
            );
        }
        screen
    }

    pub fn live(repository: PathBuf, channel: Channel) -> Self {
        let view = channel.poll().unwrap_or(View {
            repository,
            definition: WorkflowDefinition::standard(),
            version: 0,
            run: None,
            connection: Connection::Connecting,
            notice: None,
            can_control: false,
            deferred: false,
            presets: Vec::new(),
            planning: None,
        });
        Self::new(view, Some(channel), false)
    }

    pub fn unavailable(repository: PathBuf, error: String) -> Self {
        Self::new(
            View {
                repository,
                definition: WorkflowDefinition::standard(),
                version: 0,
                run: None,
                connection: Connection::Disconnected(error.clone()),
                notice: Some(error),
                can_control: false,
                deferred: false,
                presets: Vec::new(),
                planning: None,
            },
            None,
            false,
        )
    }

    fn new(view: View, channel: Option<Channel>, demo: bool) -> Self {
        let mut tree = UiTree::new();
        crate::appearance::install(&mut tree, style::theme());
        let drawn_for = tree.theme().appearance;
        let root = tree.insert(
            None,
            Container::new(style::root()).background(Role::Background),
        );
        let header = insert_chrome(&mut tree, root);
        let (alert, _) = alert::alert(&mut tree, root);
        let palette = tree.insert(
            Some(root),
            Container::wrapping_row(8.0, 8.0)
                .padding(crate::appearance::space(10.0))
                .background(Role::SurfaceAlt),
        );
        let body = tree.insert(Some(root), Container::new(style::column()));
        let (status_bar, _) = status::status_bar(&mut tree, root, STATUS_WIDTH);
        let mut actions = vec![
            (header.save, Action::Save),
            (header.prepare, Action::Prepare),
        ];
        for kind in NodeKind::ALL {
            let button = tree.insert(
                Some(palette),
                emphasis::button(format!("＋ {}", kind.label()), Emphasis::Normal)
                    .control_size(ControlSize::Small),
            );
            actions.push((button, Action::Add(kind)));
        }
        tree.set_hidden(palette, true);
        let editor = Editor::new(view.definition.clone(), view.version);
        let notice = view.notice.clone().unwrap_or_default();
        let preparing_run =
            view.run.is_none() || view.planning.as_ref().is_some_and(|plan| plan.active());
        let objective = view
            .planning
            .as_ref()
            .map_or_else(String::new, |plan| plan.objective.clone());
        // Restored candidates remain available for an explicit review. Only a
        // newly arriving result may be adopted automatically by this window.
        let seen_plan = view
            .planning
            .as_ref()
            .and_then(|plan| (plan.state == NodeState::Succeeded).then(|| plan.id.clone()));
        let tab = if preparing_run { Tab::Plan } else { Tab::Build };
        Self {
            tree,
            header,
            status_bar,
            alert,
            problem: None,
            view_tabs: Vec::new(),
            views: None,
            pane_switch: None,
            menus: Vec::new(),
            body,
            palette,
            canvas_host: None,
            canvas: None,
            inspector: None,
            decision_dock: None,
            canvas_follow: true,
            canvas_auto: None,
            follow_pending: false,
            showing_run: false,
            actions,
            fields: Vec::new(),
            origin_task: None,
            has_ember_draft: false,
            preset_name: String::new(),
            editor,
            view,
            channel,
            demo,
            saved_sample: false,
            tab,
            selected_run: None,
            selection_followed: false,
            preparing_run,
            start_pending: false,
            generation_pending: false,
            seen_plan,
            applied_plan: None,
            objective,
            answers: BTreeMap::new(),
            form: Form::default(),
            notice,
            zoom: 0.9,
            narrow: false,
            detail_only: false,
            show_palette: false,
            viewport: Size::new(1280.0, 860.0),
            built: false,
            drawn_for,
            deferred_inspector: false,
            drag: None,
            connecting: false,
            confirm_cancel: false,
            confirm_return: None,
            evidence_preview: None,
            #[cfg(test)]
            sent: Vec::new(),
        }
    }

    fn label(&mut self, parent: WidgetId, text: impl Into<String>, words: Words) -> WidgetId {
        let label = match words {
            Words::Title => Text::Screen.label(text),
            Words::Body => Text::Body.label(text),
            Words::Explain => Text::Body.label(text).color(Role::Muted),
            Words::Note => Text::Note.label(text),
        };
        self.tree.insert(Some(parent), label.wrap(true))
    }
    fn button(&mut self, parent: WidgetId, title: impl Into<String>, action: Action) -> WidgetId {
        let id = self.tree.insert(
            Some(parent),
            emphasis::button(title, Emphasis::Normal).control_size(ControlSize::Small),
        );
        if matches!(
            action,
            Action::Source(_) | Action::Connect(_) | Action::Disconnect(_, _)
        ) {
            // Inspector alternatives must be as easy to target as canvas ports.
            // Keep a minimum rather than a fixed height so enlarged text can grow.
            let mut patch = StylePatch::default();
            patch.min_width = Some(Length::Px(style::MIN_CONNECTION_TARGET));
            patch.min_height = Some(Length::Px(style::MIN_CONNECTION_TARGET));
            self.tree.set_inline_style(id, patch);
        }
        self.actions.push((id, action));
        id
    }
    fn state_row(&mut self, parent: WidgetId, subject: Option<String>, look: Look) {
        let row = self.tree.insert(
            Some(parent),
            Container::row()
                .gap(crate::appearance::space(8.0))
                .align_items(AlignItems::CENTER),
        );
        if let Some(subject) = subject {
            self.tree.insert(Some(row), Text::Body.label(subject));
        }
        state_mark(&mut self.tree, row, look);
    }
    fn section(&mut self, parent: WidgetId, title: &str) {
        self.tree.insert(Some(parent), Text::Heading.label(title));
    }

    fn evidence_buttons(
        &mut self,
        host: WidgetId,
        artifact: &workflow::model::Artifact,
        context: Option<&str>,
    ) {
        if let (Some(path), Some(hash)) = (
            &artifact.path,
            artifact.data.get("report_sha256").and_then(|v| v.as_str()),
        ) {
            let read = self.button(
                host,
                "構造化された報告を読む",
                Action::Evidence(
                    path.clone(),
                    hash.into(),
                    context
                        .map_or_else(|| "報告書".into(), |context| format!("{context} · 報告書")),
                ),
            );
            if let Some(context) = context {
                self.tree
                    .set_accessible_label(read, format!("{context} の構造化された報告を読む"));
            }
        }
        if let Some(files) = artifact.data.get("evidence").and_then(|v| v.as_array()) {
            for file in files {
                let (Some(path), Some(hash)) = (
                    file.get("path").and_then(|v| v.as_str()),
                    file.get("sha256").and_then(|v| v.as_str()),
                ) else {
                    continue;
                };
                let label = file
                    .get("criterion")
                    .and_then(|v| v.as_str())
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        PathBuf::from(path)
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .to_string()
                    });
                let label =
                    if file.get("source").and_then(|v| v.as_str()) == Some("captured_git_diff") {
                        "開始時からのcommit差分".to_string()
                    } else {
                        label
                    };
                if let Some(exit) = file.get("exit_code").and_then(|v| v.as_i64()) {
                    self.label(
                        host,
                        format!("終了コード {exit} · {}", clipped(&label, 80)),
                        Words::Note,
                    );
                }
                let read = self.button(
                    host,
                    format!("根拠を読む · {}", clipped(&label, 22)),
                    Action::Evidence(
                        PathBuf::from(path),
                        hash.into(),
                        context.map_or_else(
                            || label.clone(),
                            |context| format!("{context} · {label}"),
                        ),
                    ),
                );
                self.tree.set_accessible_label(
                    read,
                    context.map_or_else(
                        || format!("根拠を読む: {label}"),
                        |context| format!("{context} の根拠を読む: {label}"),
                    ),
                );
            }
        }
    }
    fn input(&mut self, parent: WidgetId, label: &str, value: String, field: Field) -> WidgetId {
        self.label(parent, label, Words::Note);
        let id = self
            .tree
            .insert(Some(parent), TextField::new(label, style::FILL_WIDTH));
        self.tree
            .update::<TextField, _>(id, |f, cx| f.set_text(cx, value));
        self.tree.set_accessible_label(id, label);
        self.fields.push((id, field));
        id
    }
    fn short_input(&mut self, parent: WidgetId, label: &str, value: String, field: Field) {
        self.label(parent, label, Words::Note);
        let id = self.tree.insert(
            Some(parent),
            TextField::new(label, crate::appearance::font(125.0)),
        );
        self.tree
            .update::<TextField, _>(id, |f, cx| f.set_text(cx, value));
        self.tree.set_accessible_label(id, label);
        self.fields.push((id, field));
    }
    fn area(
        &mut self,
        parent: WidgetId,
        label: &str,
        value: String,
        field: Field,
        lines: u32,
    ) -> WidgetId {
        self.label(parent, label, Words::Note);
        let id = self
            .tree
            .insert(Some(parent), TextArea::new(label).min_lines(lines));
        self.tree
            .update::<TextArea, _>(id, |f, cx| f.set_text(cx, value));
        self.tree.set_accessible_label(id, label);
        self.fields.push((id, field));
        id
    }
    fn clear(&mut self, parent: WidgetId, text: &mut TextStore) {
        for child in self.tree.children(parent).to_vec() {
            self.tree.remove(child, text);
        }
        self.actions.retain(|(id, _)| self.tree.contains(*id));
        self.fields.retain(|(id, _)| self.tree.contains(*id));
        self.menus.retain(|(id, _)| self.tree.contains(*id));
    }

    fn presence(&self) -> Presence {
        if self.saved_sample {
            return Presence::demo("保存済み実行のサンプル。閲覧専用で実処理は行いません");
        }
        if self.demo {
            return Presence::demo("実エージェントの起動・PR作成は行いません");
        }
        if self.is_saved_run() {
            return crate::chrome::readonly::read_only(
                "エージェントの起動や結果の再利用は行いません",
            );
        }
        match &self.view.connection {
            Connection::Disconnected(reason) => link::disconnected(reason.clone()),
            _ if !self.view.can_control && self.channel.is_some() => Presence::new(
                "監視中",
                Tone::Warning,
                "実行サービスの操作権を待っています。変更操作はできません",
            ),
            _ if self.view.deferred => Presence::new(
                "開始待ち",
                Tone::Neutral,
                "保存済みの実行は自動再開しません",
            ),
            Connection::Connected => link::connected(""),
            Connection::Connecting => link::connecting(""),
        }
    }

    fn available_tabs(&self) -> Vec<Tab> {
        if self.is_saved_run() {
            vec![Tab::Run, Tab::History]
        } else {
            vec![Tab::Plan, Tab::Build, Tab::Run, Tab::History]
        }
    }

    fn sync_views(&mut self, text: &mut TextStore) {
        let tabs = self.available_tabs();
        if self.views.is_none() || tabs != self.view_tabs {
            let labels: Vec<_> = tabs.iter().map(|tab| tab.label()).collect();
            let selected = tabs.iter().position(|tab| *tab == self.tab).unwrap_or(0);
            for child in self.tree.children(self.header.views).to_vec() {
                self.tree.remove(child, text);
            }
            let views = self.tree.insert(
                Some(self.header.views),
                SegmentedControl::new(labels, SegmentMode::SelectOne)
                    .control_size(control_size(ControlSize::Regular))
                    .with_selected(&[selected]),
            );
            self.tree.set_accessible_label(views, "表示");
            self.views = Some(views);
            self.view_tabs = tabs;
        }
    }

    fn show_state(&mut self, look: Look) {
        let attention = look.needs_attention();
        self.tree
            .update::<Tag, _>(self.header.state_tag, |tag, cx| {
                tag.set_text(cx, look.label.clone());
                tag.set_tone(cx, look.tone);
            });
        let ink = look.ink(self.tree.theme());
        self.tree
            .update::<Label, _>(self.header.state_word, |label, cx| {
                label.set_text(cx, look.label);
                label.set_color(cx, ink);
            });
        self.tree.set_hidden(self.header.state_tag, !attention);
        self.tree.set_hidden(self.header.state_word, attention);
    }

    fn prepare_opens_run(&self) -> bool {
        self.is_saved_run() || !self.can_start_run() && !self.planning_busy()
    }

    fn status(&mut self) {
        let read_only = self.is_saved_run();
        let repo = self
            .view
            .repository
            .file_name()
            .unwrap_or_default()
            .to_string_lossy();
        let changed = self.editor.dirty() || self.form.dirty;
        let context = format!(
            "{repo} · {}{}",
            self.editor.definition.name,
            if changed {
                " · 未保存の変更あり"
            } else {
                ""
            }
        );
        header::set_context(&mut self.tree, &self.header.band, &context);
        let look = if self.cannot_open() {
            Look::new(Tone::Critical, "開けません")
        } else if self.planning_busy() {
            Look::new(Tone::Neutral, "Noaが工程を作成中")
        } else if self.preparing_run {
            Look::new(Tone::Neutral, "新しい実行の準備")
        } else {
            self.view
                .run
                .as_ref()
                .map_or(Look::new(Tone::Neutral, "実行なし"), |run| {
                    style::state_look(run.state)
                })
        };
        self.show_state(look);
        let validation = self.editor.definition.validate();
        let default = if read_only {
            "保存済みの実行を閲覧しています · 工程を選ぶと成果物と根拠を確認できます".into()
        } else if let Some(source) = &self.editor.source {
            format!("接続元: {source}  ·  接続先の入力ポートを選択  ·  Escで解除")
        } else if !validation.is_empty() {
            format!(
                "実行前に修正が必要: {}件  ·  {}",
                validation.len(),
                validation[0].message
            )
        } else if self.tab == Tab::Plan && self.view.planning.is_none() {
            "依頼を入力してNoaに工程の作成を依頼できます。作成後も工程の変更・追加ができます。"
                .into()
        } else if changed {
            "未保存の編集があります · ⌘/Ctrl S で保存 · 実行中のフローには影響しません".into()
        } else if self.tab == Tab::Run {
            "工程を選ぶと、進行状況・成果物・根拠を確認できます".into()
        } else if self.tab == Tab::History && self.view.run.is_some() {
            "記録の「工程を見る」で、その工程の詳細へ移動します".into()
        } else if self.demo {
            "編集操作を試せます · ポートをつないで構築 · ノードをドラッグ · 矢印キーで移動 · ⌘/Ctrl Zで戻す".into()
        } else {
            "保存済み · ポートをつないで構築 · ノードをドラッグ · 矢印キーで移動 · ⌘/Ctrl Zで戻す"
                .into()
        };
        let footer = if self.notice.is_empty() {
            default
        } else {
            self.notice.clone()
        };
        let presence = self.presence();
        status::show_status(&mut self.tree, &self.status_bar, Some(&presence), &footer);
        let alert = self.problem.clone().or_else(|| {
            self.editor.conflict.then(|| {
                (
                    Look::new(Tone::Warning, "保存競合"),
                    "別の場所で保存された内容と競合しました。編集中のドラフトは保持しています。フロー設定の「保存済みの内容に戻す」で、保存済みの内容を確認できます。".to_string(),
                )
            })
        });
        alert::show_alert(
            &mut self.tree,
            &self.alert,
            alert
                .as_ref()
                .map(|(look, body)| (look.clone(), body.as_str())),
        );
        self.tree.set_enabled(
            self.header.save,
            (self.demo || self.channel.is_some())
                && self.view.can_control
                && changed
                && !self.editor.conflict
                && self.editor.pending_save.is_none(),
        );
        let cannot_open = self.cannot_open();
        // Saving has a subject only while the flow has unsaved edits; the
        // context names that state ("未保存の変更あり") beside the title.
        let saving = changed || self.editor.pending_save.is_some();
        self.tree
            .set_hidden(self.header.save, read_only || cannot_open || !saving);
        self.tree.set_hidden(self.header.nav, cannot_open);
        let opens_run = self.prepare_opens_run();
        self.tree
            .update::<Button, _>(self.header.prepare, |button, cx| {
                button.set_label(
                    cx,
                    if opens_run {
                        "実行を表示"
                    } else {
                        "新しい実行を準備"
                    },
                )
            });
        let already_there = if opens_run {
            self.tab == Tab::Run && !self.preparing_run
        } else {
            self.tab == Tab::Plan
        };
        self.tree
            .set_hidden(self.header.prepare, already_there || cannot_open);
        if let Some(views) = self.views
            && let Some(index) = self.view_tabs.iter().position(|tab| *tab == self.tab)
        {
            self.tree
                .update::<SegmentedControl, _>(views, |control, cx| {
                    control.set_selected(cx, &[index])
                });
        }
        for (id, action) in &self.actions {
            match action {
                Action::Validate => self.tree.set_enabled(*id, !read_only),
                Action::Undo => self
                    .tree
                    .set_enabled(*id, self.editor.can_undo() || self.form.dirty),
                Action::Redo => self
                    .tree
                    .set_enabled(*id, self.editor.can_redo() && !self.form.dirty),
                Action::Start => self.tree.set_enabled(
                    *id,
                    !self.demo
                        && self.channel.is_some()
                        && self.view.can_control
                        && self.can_start_run()
                        && !self.start_pending
                        && self.editor.pending_save.is_none()
                        && !self.objective.trim().is_empty()
                        && !changed
                        && !self.editor.conflict
                        && self.editor.definition.validate().is_empty(),
                ),
                Action::Generate => self.tree.set_enabled(*id, self.can_generate()),
                Action::ApplyPlanning(plan_id) => self.tree.set_enabled(
                    *id,
                    !read_only
                        && self.view.can_control
                        && !self.planning_busy()
                        && !self.editor.conflict
                        && self.editor.pending_save.is_none()
                        && self.view.planning.as_ref().is_some_and(|plan| {
                            plan.id == *plan_id
                                && plan.state == NodeState::Succeeded
                                && plan.definition.is_some()
                        }),
                ),
                Action::CancelPlanning | Action::FocusPlanning | Action::ReconcilePlanning => {
                    self.tree.set_enabled(
                        *id,
                        !self.demo
                            && self.channel.is_some()
                            && self.view.can_control
                            && self
                                .view
                                .planning
                                .as_ref()
                                .is_some_and(|plan| plan.active()),
                    );
                }
                Action::SavePreset => self.tree.set_enabled(
                    *id,
                    self.demo || (self.channel.is_some() && self.view.can_control),
                ),
                Action::Resume => self.tree.set_enabled(
                    *id,
                    !self.demo && self.channel.is_some() && self.view.can_control,
                ),
                Action::Pause
                | Action::Cancel
                | Action::Decline
                | Action::ConfirmCancel
                | Action::Approve(..)
                | Action::Retry(_)
                | Action::Repair
                | Action::Reconcile(_)
                | Action::Focus(_)
                | Action::Answer(_) => self.tree.set_enabled(*id, self.refusal(action).is_none()),
                _ => {}
            }
        }
        self.tree
            .set_hidden(self.palette, !self.show_palette || self.tab != Tab::Build);
    }

    fn divider(&mut self, parent: WidgetId) {
        self.tree.insert(
            Some(parent),
            Container::new(Style {
                size: LayoutSize {
                    width: length(1.0),
                    height: length(crate::appearance::font(18.0)),
                },
                ..Default::default()
            })
            .background(Role::Separator),
        );
    }

    fn quiet_button(
        &mut self,
        parent: WidgetId,
        title: impl Into<String>,
        action: Action,
    ) -> WidgetId {
        let id = self.tree.insert(
            Some(parent),
            emphasis::button(title, Emphasis::Quiet).control_size(ControlSize::Small),
        );
        self.actions.push((id, action));
        id
    }

    fn primary_button(
        &mut self,
        parent: WidgetId,
        title: impl Into<String>,
        action: Action,
    ) -> WidgetId {
        let id = self
            .tree
            .insert(Some(parent), emphasis::button(title, Emphasis::Primary));
        self.actions.push((id, action));
        id
    }

    fn zoom_buttons(&mut self, toolbar: WidgetId) {
        for (title, action, name) in [
            ("−", Action::Zoom(-0.1), "縮小"),
            ("＋", Action::Zoom(0.1), "拡大"),
            ("全体", Action::Fit, "全体を表示"),
        ] {
            let id = self.tree.insert(
                Some(toolbar),
                emphasis::button(title, Emphasis::Quiet)
                    .control_size(ControlSize::Small)
                    .tooltip(format!("キャンバスを{name}")),
            );
            self.tree
                .set_accessible_label(id, format!("キャンバスを{name}"));
            self.actions.push((id, action));
            if name == "縮小" {
                let percent = self
                    .tree
                    .insert(Some(toolbar), Text::Note.label(self.zoom_text()));
                self.tree
                    .set_accessible_label(percent, format!("表示倍率 {}", self.zoom_text()));
            }
        }
    }

    /// A narrow window's zoom: one menu titled with the current zoom.
    fn zoom_menu(&mut self, toolbar: WidgetId) {
        let items = vec![
            (
                MenuItem::new("縮小").enabled(self.zoom > 0.5),
                Action::Zoom(-0.1),
            ),
            (
                MenuItem::new("拡大").enabled(self.zoom < 1.5),
                Action::Zoom(0.1),
            ),
            (MenuItem::new("全体を表示"), Action::Fit),
        ];
        let (items, actions): (Vec<_>, Vec<_>) = items.into_iter().unzip();
        let menu = self.tree.insert(
            Some(toolbar),
            PullDownButton::new(format!("表示 {}", self.zoom_text()), items)
                .control_size(control_size(ControlSize::Small)),
        );
        self.tree
            .set_accessible_label(menu, format!("キャンバスの表示倍率 {}", self.zoom_text()));
        self.menus.push((menu, actions));
    }

    fn zoom_text(&self) -> String {
        format!("{}%", (self.zoom * 100.0).round() as u32)
    }

    /// What has keyboard focus now, if it is a control this screen builds.
    fn focused_control(&self) -> Option<Focused> {
        let id = self.tree.focused()?;
        if Some(id) == self.views {
            return Some(Focused::Views);
        }
        if Some(id) == self.pane_switch {
            return Some(Focused::Panes);
        }
        if let Some(index) = self.actions.iter().position(|(widget, _)| *widget == id) {
            let action = &self.actions[index].1;
            let nth = self.actions[..index]
                .iter()
                .filter(|(_, other)| other == action)
                .count();
            return Some(Focused::Action(action.clone(), nth));
        }
        if let Some((_, actions)) = self.menus.iter().find(|(widget, _)| *widget == id) {
            return Some(Focused::Menu(actions.clone()));
        }
        let (_, field) = self.fields.iter().find(|(widget, _)| *widget == id)?;
        let selection = self
            .tree
            .get::<TextField>(id)
            .map(TextField::selection)
            .or_else(|| self.tree.get::<TextArea>(id).map(TextArea::selection))
            .unwrap_or(0..0);
        Some(Focused::Field(field.clone(), selection))
    }

    /// Gives focus back to the control that had it, when building lost it.
    /// Focus a build placed on purpose (a confirmation's cancel) is kept.
    fn refocus(&mut self, before: Option<Focused>) {
        if self.tree.focused().is_some() {
            return;
        }
        let id = match before {
            None => None,
            Some(Focused::Views) => self.views,
            Some(Focused::Panes) => self.pane_switch,
            Some(Focused::Action(action, nth)) => self
                .actions
                .iter()
                .filter(|(_, other)| *other == action)
                .nth(nth)
                .map(|(id, _)| *id),
            Some(Focused::Menu(actions)) => self
                .menus
                .iter()
                .find(|(_, other)| *other == actions)
                .map(|(id, _)| *id),
            Some(Focused::Field(field, selection)) => {
                let id = self
                    .fields
                    .iter()
                    .find(|(_, other)| *other == field)
                    .map(|(id, _)| *id);
                if let Some(id) = id {
                    if self.tree.get::<TextField>(id).is_some() {
                        self.tree
                            .update::<TextField, _>(id, |f, cx| f.select(cx, selection));
                    } else if self.tree.get::<TextArea>(id).is_some() {
                        self.tree
                            .update::<TextArea, _>(id, |f, cx| f.select(cx, selection));
                    }
                }
                id
            }
        };
        if let Some(id) = id {
            self.tree.set_focus(Some(id));
        }
    }

    /// Builds the view bar's tools and the body again. The control that had
    /// focus keeps it: the pane switch after switching panes, the zoom after
    /// choosing a zoom.
    fn build_body(&mut self, text: &mut TextStore) {
        let focused = self.focused_control();
        self.build_body_parts(text);
        self.refocus(focused);
    }

    fn build_body_parts(&mut self, text: &mut TextStore) {
        self.sync_views(text);
        self.clear(self.header.toolbar, text);
        self.clear(self.header.panes, text);
        self.pane_switch = None;
        self.clear(self.body, text);
        self.canvas_host = None;
        self.canvas = None;
        self.inspector = None;
        self.decision_dock = None;
        if let Some((title, body)) = self.evidence_preview.clone() {
            let bar = self.tree.insert(
                Some(self.body),
                Container::row()
                    .padding(crate::appearance::space(16.0))
                    .gap(crate::appearance::space(16.0))
                    .align_items(AlignItems::CENTER),
            );
            self.button(bar, "← ワークフローへ戻る", Action::ClosePreview);
            self.label(bar, title, Words::Title);
            let pane = self.tree.insert(
                Some(self.body),
                Container::new(style::column()).padding(crate::appearance::space(20.0)),
            );
            self.label(
                pane,
                "読み取り専用 · 内容を選択してコピーできます",
                Words::Note,
            );
            let view = self.tree.insert(
                Some(pane),
                TextView::new(400.0).fill_height().read_only(true),
            );
            self.tree
                .update::<TextView, _>(view, |v, cx| v.set_text(cx, body));
            self.tree.set_accessible_label(view, "成果物と検証ログ");
            self.tree.set_focus(Some(view));
            self.status();
            return;
        }
        if self.cannot_open() {
            let content = self.tree.insert(
                Some(self.body),
                Container::column()
                    .padding(crate::appearance::space(32.0))
                    .gap(crate::appearance::space(16.0)),
            );
            self.label(content, "ワークフローを開けませんでした", Words::Title);
            self.label(
                content,
                self.view
                    .notice
                    .clone()
                    .unwrap_or_else(|| "実行サービスに接続できません".into()),
                Words::Explain,
            );
            self.label(content,"保存済みのデータは上書きしていません。原因を解消して、NoaからOpen Workflowをもう一度開いてください。",Words::Explain);
            self.status();
            return;
        }
        if self.tab == Tab::History {
            self.build_history();
            self.status();
            return;
        }
        if self.tab == Tab::Plan {
            let scroll = self.tree.insert(
                Some(self.body),
                ScrollView::new(style::fill()).vertical(true),
            );
            self.tree.set_autosave_name(scroll, "workflow/planning");
            let content = self
                .tree
                .insert(Some(scroll), Container::new(style::pane(24.0, 12.0)));
            self.inspector = Some(content);
            self.build_inspector(text);
            self.status();
            return;
        }
        let toolbar = self.header.toolbar;
        if self.tab == Tab::Build {
            self.button(toolbar, "＋ 工程", Action::Palette);
            self.button(toolbar, "フロー設定", Action::Settings);
            self.divider(toolbar);
            self.button(toolbar, "元に戻す", Action::Undo);
            self.button(toolbar, "やり直す", Action::Redo);
            self.button(toolbar, "整列", Action::Arrange);
            let validate = self.tree.insert(
                Some(toolbar),
                emphasis::button("フローを検査", Emphasis::Normal)
                    .control_size(ControlSize::Small)
                    .tooltip("型・接続・到達性・承認条件・上限を確認します"),
            );
            self.actions.push((validate, Action::Validate));
            self.divider(toolbar);
        } else if !self.is_saved_run() {
            self.button(toolbar, "再接続", Action::Refresh);
            if let Some(run) = &self.view.run {
                let state = run.state;
                if self.view.deferred {
                    if !self.preparing_run
                        && !run.cancel_requested
                        && !matches!(state, NodeState::Succeeded | NodeState::Canceled)
                    {
                        self.button(toolbar, "以前の実行を再開", Action::Resume);
                    }
                } else if matches!(state, NodeState::Paused) && run.limit_reason.is_none() {
                    self.button(toolbar, "再開", Action::Resume);
                } else if matches!(state, NodeState::Running | NodeState::Waiting) {
                    self.button(toolbar, "一時停止", Action::Pause);
                }
                if !self.view.deferred
                    && !matches!(state, NodeState::Succeeded | NodeState::Canceled)
                {
                    let stop = self.tree.insert(
                        Some(toolbar),
                        destructive::button("実行を中断…").control_size(ControlSize::Small),
                    );
                    destructive::set_armed(&mut self.tree, stop, false);
                    self.tree
                        .set_accessible_label(stop, "この実行を中断する（確認があります）");
                    self.actions.push((stop, Action::Cancel));
                }
            }
            self.divider(toolbar);
        } else {
            self.divider(toolbar);
        }
        if self.narrow {
            let panes = self.tree.insert(
                Some(self.header.panes),
                SegmentedControl::new(["キャンバス", "詳細"], SegmentMode::SelectOne)
                    .control_size(control_size(ControlSize::Regular))
                    .with_selected(&[usize::from(self.detail_only)]),
            );
            self.tree.set_accessible_label(panes, "表示する領域");
            self.pane_switch = Some(panes);
        }
        if !self.narrow {
            self.zoom_buttons(toolbar);
        } else if !self.detail_only {
            self.zoom_menu(toolbar);
        }
        let row = self.tree.insert(
            Some(self.body),
            Container::new(Style {
                flex_direction: FlexDirection::Row,
                gap: LayoutSize {
                    width: length(1.0),
                    height: length(0.0),
                },
                ..style::fill()
            }),
        );
        if !self.narrow || !self.detail_only {
            let column = self.tree.insert(
                Some(row),
                Container::new(Style {
                    flex_direction: FlexDirection::Column,
                    ..style::fill()
                }),
            );
            let host = self.tree.insert(
                Some(column),
                ScrollView::new(style::fill())
                    .horizontal(true)
                    .vertical(true),
            );
            self.tree.set_autosave_name(host, "workflow/canvas");
            self.canvas_host = Some(host);
            self.build_canvas(text);
            if self.narrow {
                self.decision_strip(column);
            }
            let legend = self.legend();
            if !legend.is_empty() {
                let line = self.tree.insert(
                    Some(column),
                    Container::row().padding(crate::appearance::space(8.0)),
                );
                self.label(line, legend, Words::Note);
            }
        }
        if !self.narrow || self.detail_only {
            let pane = self.tree.insert(
                Some(row),
                Container::new(Style {
                    flex_direction: FlexDirection::Column,
                    flex_grow: if self.narrow { 1.0 } else { 0.0 },
                    flex_shrink: if self.narrow { 1.0 } else { 0.0 },
                    flex_basis: if self.narrow {
                        length(0.0)
                    } else {
                        noa_gpui_core::style::auto()
                    },
                    size: LayoutSize {
                        width: if self.narrow {
                            noa_gpui_core::style::auto()
                        } else {
                            length(crate::appearance::font(308.0))
                        },
                        height: noa_gpui_core::style::auto(),
                    },
                    min_size: LayoutSize {
                        width: length(0.0),
                        height: length(0.0),
                    },
                    ..Default::default()
                })
                .background(Role::Surface),
            );
            let scroll = self
                .tree
                .insert(Some(pane), ScrollView::new(style::fill()).vertical(true));
            self.tree.set_autosave_name(scroll, "workflow/inspector");
            let content = self
                .tree
                .insert(Some(scroll), Container::new(style::pane(18.0, 10.0)));
            let dock = self.tree.insert(Some(pane), Container::column());
            self.divider_line(dock);
            let decision = self.tree.insert(
                Some(dock),
                Container::column()
                    .padding(crate::appearance::space(18.0))
                    .gap(crate::appearance::space(8.0)),
            );
            self.inspector = Some(content);
            self.decision_dock = Some((dock, decision));
            self.build_inspector(text);
        }
        let showing_run = self.tab == Tab::Run && !self.preparing_run && self.view.run.is_some();
        if showing_run && !self.showing_run {
            self.follow_attention(true);
        }
        self.showing_run = showing_run;
        self.status();
    }

    /// A narrow window shows the canvas or the detail. While the canvas is
    /// shown, the stage waiting on the person and the way to its decision stay
    /// in one line below it.
    fn decision_strip(&mut self, column: WidgetId) {
        if self.tab != Tab::Run || self.preparing_run {
            return;
        }
        let Some(id) = self.attention_node() else {
            return;
        };
        let Some(run) = self.view.run.as_ref() else {
            return;
        };
        let (Some(node), Some(state)) = (run.definition.node(&id), run.nodes.get(&id)) else {
            return;
        };
        let title = node.title.clone();
        let look = style::state_look(state.state);
        let next = match (state.state, node.kind) {
            _ if self.is_saved_run() => "工程の詳細と根拠を見る",
            (NodeState::Waiting, NodeKind::Approval) => "根拠を確認して承認へ",
            (NodeState::Waiting, _) => "質問を読んで回答へ",
            (NodeState::Failed, _) => "問題の内容と再試行へ",
            _ => "外部処理の状態を確認へ",
        };
        let strip = self.tree.insert(
            Some(column),
            Container::wrapping_row(10.0, 6.0)
                .padding(crate::appearance::space(10.0))
                .align_items(AlignItems::CENTER)
                .background(Role::Surface),
        );
        state_mark(&mut self.tree, strip, look);
        self.tree
            .insert(Some(strip), Text::Body.label(title.clone()));
        let open = self.primary_button(strip, format!("{next} →"), Action::Select(id));
        self.tree
            .set_accessible_label(open, format!("{title}: {next}（詳細を開きます）"));
    }

    fn shown_definition(&self) -> &WorkflowDefinition {
        if self.tab == Tab::Build || self.preparing_run {
            &self.editor.definition
        } else {
            self.view
                .run
                .as_ref()
                .map_or(&self.editor.definition, |r| &r.definition)
        }
    }

    fn legend(&self) -> String {
        let mut parts = Vec::new();
        if self.tab == Tab::Build {
            parts.push("● 出力 → ○ 入力 でつなぐ");
        } else if self.view.run.is_some() && !self.preparing_run {
            parts.push("実線: 受け渡し済み  ·  点線: 未着手");
        }
        let definition = self.shown_definition();
        if definition
            .edges
            .iter()
            .any(|edge| canvas::is_direct_change(definition, edge))
        {
            parts.push("破線: 実装の変更を承認へ直接渡す接続");
        }
        parts.join("  ·  ")
    }

    /// Selects the stage that needs a person when nothing is selected, so the
    /// canvas and the detail always show the same stage as selected.
    fn adopt_attention(&mut self) {
        if self.tab != Tab::Run || self.preparing_run {
            return;
        }
        if self.selected_run.is_some() && !self.selection_followed {
            return;
        }
        if let Some(id) = self.attention_node() {
            self.selected_run = Some(id);
            self.selection_followed = true;
        }
    }

    fn build_canvas(&mut self, text: &mut TextStore) {
        self.adopt_attention();
        let Some(host) = self.canvas_host else {
            return;
        };
        let focus = self.tree.focused().and_then(|id| {
            self.actions
                .iter()
                .find(|(widget, a)| {
                    *widget == id
                        && matches!(
                            a,
                            Action::Select(_) | Action::Source(_) | Action::Connect(_)
                        )
                })
                .map(|(_, a)| a.clone())
        });
        self.clear(host, text);
        let definition = if self.tab == Tab::Build || self.preparing_run {
            &self.editor.definition
        } else {
            self.view
                .run
                .as_ref()
                .map_or(&self.editor.definition, |r| &r.definition)
        };
        let selected = if self.tab == Tab::Build {
            self.editor.selected.as_deref()
        } else {
            self.selected_run.as_deref()
        };
        let run = if self.tab == Tab::Build || self.preparing_run {
            None
        } else {
            self.view.run.as_ref()
        };
        let canvas = canvas::insert(
            &mut self.tree,
            host,
            canvas::Options {
                definition,
                run,
                selected,
                source: self.editor.source.as_deref(),
                zoom: self.zoom,
                text_scale: crate::appearance::font(1.0),
                editable: self.tab == Tab::Build,
                flagged: &if self.tab == Tab::Build {
                    definition
                        .validate()
                        .into_iter()
                        .filter_map(|issue| issue.node_id)
                        .collect()
                } else {
                    Vec::new()
                },
            },
            &mut self.actions,
        );
        if let Some(focus) = focus
            && let Some((id, _)) = self.actions.iter().find(|(_, a)| *a == focus)
        {
            self.tree.set_focus(Some(*id));
        }
        self.canvas = Some(canvas);
    }

    fn build_inspector(&mut self, text: &mut TextStore) {
        let Some(host) = self.inspector else {
            return;
        };
        self.clear(host, text);
        if let Some((_, decision)) = self.decision_dock {
            self.clear(decision, text);
        }
        self.deferred_inspector = false;
        if self.tab == Tab::Build {
            self.build_edit_inspector(host);
        } else {
            self.build_run_inspector(host);
        }
        if let Some((dock, decision)) = self.decision_dock {
            let empty = self.tree.children(decision).is_empty();
            self.tree.set_hidden(dock, empty);
        }
    }

    fn follow_attention(&mut self, entering: bool) {
        if entering {
            self.canvas_follow = true;
            self.canvas_auto = None;
        }
        if self.canvas_follow {
            self.follow_pending = true;
        }
    }

    fn attention_node(&self) -> Option<String> {
        let run = self.view.run.as_ref()?;
        let needs_person = |id: &str| {
            run.nodes.get(id).is_some_and(|node| {
                matches!(
                    node.state,
                    NodeState::Waiting | NodeState::Failed | NodeState::Uncertain
                )
            })
        };
        self.selected_run
            .clone()
            .filter(|id| needs_person(id))
            .or_else(|| {
                run.definition
                    .nodes
                    .iter()
                    .find(|node| needs_person(&node.id))
                    .map(|node| node.id.clone())
            })
    }

    fn scroll_to_attention(&mut self) -> bool {
        self.follow_pending = false;
        if self.tab != Tab::Run || self.preparing_run {
            return false;
        }
        let (Some(host), Some(id)) = (self.canvas_host, self.attention_node()) else {
            return false;
        };
        let (Some(view), Some(current)) = (
            self.bounds(host),
            self.tree
                .get::<ScrollView>(host)
                .map(ScrollView::scroll_position),
        ) else {
            return false;
        };
        if self.canvas_auto.is_some_and(|auto| {
            (auto.x - current.x).abs() > 1.0 || (auto.y - current.y).abs() > 1.0
        }) {
            self.canvas_follow = false;
            return false;
        }
        let Some(run) = self.view.run.as_ref() else {
            return false;
        };
        let Some(node) = run.definition.node(&id) else {
            return false;
        };
        let (w, h) = canvas::extent(&run.definition);
        let scale = self.canvas_scale();
        let card = Rect::new(
            node.position.x * scale,
            node.position.y * scale,
            canvas::CARD_W * scale,
            canvas::CARD_H * scale,
        );
        let max_x = (w * scale - view.width).max(0.0);
        let max_y = (h * scale - view.height).max(0.0);
        let mut target = current;
        if card.x < current.x || card.x + card.width > current.x + view.width {
            target.x = (card.x - 24.0).clamp(0.0, max_x);
        }
        if card.y < current.y || card.y + card.height > current.y + view.height {
            target.y = (card.y - (view.height - card.height) / 2.0).clamp(0.0, max_y);
        }
        self.canvas_auto = Some(target);
        if target == current {
            return false;
        }
        self.tree
            .update::<ScrollView, _>(host, |scroll, cx| scroll.set_scroll_position(cx, target));
        true
    }

    /// Canvas units to window points: the person's zoom times the text scale.
    fn canvas_scale(&self) -> f32 {
        self.zoom * crate::appearance::font(1.0)
    }

    fn decision_host(&self, fallback: WidgetId) -> WidgetId {
        self.decision_dock
            .map_or(fallback, |(_, decision)| decision)
    }

    fn divider_line(&mut self, parent: WidgetId) {
        self.tree.insert(
            Some(parent),
            Container::new(Style {
                size: LayoutSize {
                    width: noa_gpui_core::style::percent(1.0),
                    height: length(1.0),
                },
                flex_shrink: 0.0,
                ..Default::default()
            })
            .background(Role::Separator),
        );
    }

    fn build_edit_inspector(&mut self, host: WidgetId) {
        let node = self
            .editor
            .selected
            .as_ref()
            .and_then(|id| self.editor.definition.node(id))
            .cloned();
        if let Some(node) = node {
            self.section(host, "工程設定");
            self.label(host, node.kind.label(), Words::Title);
            self.label(host, node.kind.description(), Words::Note);
            if !self.form.dirty || self.form.node.as_deref() != Some(&node.id) {
                self.form = Form {
                    node: Some(node.id.clone()),
                    title: node.title.clone(),
                    instruction: node.instruction.clone(),
                    timeout: (node.timeout_ms / 60_000).to_string(),
                    retries: node.max_retries.to_string(),
                    agent: node.agent.clone(),
                    ..Default::default()
                };
            }
            self.input(host, "名前", self.form.title.clone(), Field::Title);
            if node.kind.uses_agent() {
                self.label(host, "担当エージェント", Words::Note);
                let selected = AgentChoice::PROVIDERS
                    .iter()
                    .position(|p| *p == self.form.agent.provider)
                    .unwrap_or(0);
                let provider = self.tree.insert(
                    Some(host),
                    PopUpButton::new(AgentChoice::PROVIDERS)
                        .control_size(crate::chrome::controls::control_size(
                            noa_gpui_core::widgets::ControlSize::Regular,
                        ))
                        .selected_index(selected),
                );
                self.tree.set_accessible_label(provider, "担当エージェント");
                self.fields.push((provider, Field::Provider));
                self.input(
                    host,
                    "モデル（空欄はCLIの既定）",
                    self.form.agent.model.clone().unwrap_or_default(),
                    Field::Model,
                );
                self.label(host, "推論の強さ（effort）", Words::Note);
                let levels = AgentChoice::efforts(&self.form.agent.provider);
                let selected = self
                    .form
                    .agent
                    .effort
                    .as_deref()
                    .and_then(|value| levels.iter().position(|v| *v == value))
                    .map_or(0, |i| i + 1);
                let effort = self.tree.insert(
                    Some(host),
                    PopUpButton::new(std::iter::once("CLIの既定").chain(levels.iter().copied()))
                        .control_size(crate::chrome::controls::control_size(
                            noa_gpui_core::widgets::ControlSize::Regular,
                        ))
                        .selected_index(selected),
                );
                self.tree.set_accessible_label(effort, "推論の強さ");
                self.fields.push((effort, Field::Effort));
                self.label(host, "autoは開始時に一度だけ検出します。開始後の担当・モデル・effortは再試行でも固定されます。", Words::Note);
            }
            self.area(
                host,
                "工程への指示",
                self.form.instruction.clone(),
                Field::Instruction,
                4,
            );
            let limits = self
                .tree
                .insert(Some(host), Container::wrapping_row(10.0, 8.0));
            let timeout = self.tree.insert(Some(limits), Container::column().gap(4.0));
            self.short_input(
                timeout,
                "タイムアウト（分）",
                self.form.timeout.clone(),
                Field::Timeout,
            );
            let retries = self.tree.insert(Some(limits), Container::column().gap(4.0));
            self.short_input(
                retries,
                "再試行の上限",
                self.form.retries.clone(),
                Field::Retries,
            );
            self.button(host, "設定を適用", Action::Apply);
            self.section(host, "接続");
            let edges: Vec<_> = self
                .editor
                .definition
                .edges
                .iter()
                .filter(|e| e.from == node.id || e.to == node.id)
                .cloned()
                .collect();
            if edges.is_empty() {
                self.label(host, "接続がありません", Words::Note);
            }
            for edge in edges {
                let from = self
                    .editor
                    .definition
                    .node(&edge.from)
                    .map_or_else(|| edge.from.clone(), |n| n.title.clone());
                let to = self
                    .editor
                    .definition
                    .node(&edge.to)
                    .map_or_else(|| edge.to.clone(), |n| n.title.clone());
                self.label(
                    host,
                    format!("{from} → {to}\n受け渡し: {}", edge.artifact.label()),
                    Words::Note,
                );
                let disconnect = self.button(
                    host,
                    "この接続を解除",
                    Action::Disconnect(edge.from.clone(), edge.to.clone()),
                );
                self.tree
                    .set_accessible_label(disconnect, format!("{from} → {to} の接続を解除"));
            }
            if node.kind != NodeKind::PullRequest {
                let source = self.button(host, "この工程から接続", Action::Source(node.id.clone()));
                self.tree
                    .set_accessible_label(source, format!("{} から接続を始める", node.title));
            }
            if let Some(source) = self.editor.source.clone()
                && source != node.id
            {
                self.button(
                    host,
                    format!("{source} → この工程"),
                    Action::Connect(node.id.clone()),
                );
            }
            let delete = self.button(host, "工程を削除", Action::Delete(node.id));
            self.tree.set_accessible_label(
                delete,
                format!("{} を削除（元に戻すで復元できます）", node.title),
            );
        } else {
            self.section(host, "実行ポリシー");
            self.label(host, "自律性に境界を", Words::Title);
            let d = &self.editor.definition;
            if !self.form.dirty || self.form.node.is_some() {
                self.form = Form {
                    name: d.name.clone(),
                    duration: (d.limits.max_duration_ms / 60_000).to_string(),
                    parallel: d.limits.max_parallel_nodes.to_string(),
                    repairs: d.limits.max_repair_attempts.to_string(),
                    cost: d
                        .limits
                        .max_cost_microusd
                        .map_or_else(String::new, |v| format!("{:.6}", v as f64 / 1_000_000.0)),
                    ..Default::default()
                };
            }
            self.input(host, "ワークフロー名", self.form.name.clone(), Field::Name);
            self.input(
                host,
                "実行時間の上限（分）",
                self.form.duration.clone(),
                Field::Duration,
            );
            self.input(
                host,
                "同時実行する工程数",
                self.form.parallel.clone(),
                Field::Parallel,
            );
            self.input(
                host,
                "修正サイクルの上限",
                self.form.repairs.clone(),
                Field::Repairs,
            );
            self.input(
                host,
                "費用上限（USD、空欄は未設定）",
                self.form.cost.clone(),
                Field::Cost,
            );
            self.label(host,"費用が取得できないエージェントでは上限を保証できません。上限を設定すると、費用不明の状態では開始を保留します。",Words::Note);
            self.button(host, "設定を適用", Action::Apply);
            self.section(host, "検査結果");
            let issues = self.editor.definition.validate();
            if issues.is_empty() {
                self.state_row(
                    host,
                    None,
                    Look::new(Tone::Success, "✓ 接続と実行条件を確認済み"),
                );
            } else {
                self.state_row(
                    host,
                    None,
                    Look::new(
                        Tone::Critical,
                        format!("! 実行前に修正が必要: {}件", issues.len()),
                    ),
                );
            }
            for issue in issues {
                let subject = issue.node_id.map_or_else(
                    || "全体".to_string(),
                    |id| {
                        self.editor
                            .definition
                            .node(&id)
                            .map_or(id.clone(), |node| node.title.clone())
                    },
                );
                self.label(host, format!("{subject}: {}", issue.message), Words::Body);
            }
            if self.editor.conflict {
                self.button(host, "保存済みの内容に戻す", Action::Reload);
            }
            self.section(host, "担当構成のプリセット");
            self.input(
                host,
                "構成名（同じ名前で更新）",
                self.preset_name.clone(),
                Field::PresetName,
            );
            self.button(host, "現在の担当構成を保存", Action::SavePreset);
            for (index, preset) in self.view.presets.clone().iter().enumerate() {
                self.button(
                    host,
                    format!("読み込む · {}", preset.name),
                    Action::ApplyPreset(index),
                );
            }
            self.label(host, "計画・実装・レビュー・検証の担当設定だけを保存します。読み込み後はフローを保存して適用してください。", Words::Note);
            self.label(
                host,
                "編集内容は保存後の新しい実行に使われます。実行中の定義と承認対象は固定されます。",
                Words::Note,
            );
        }
    }

    fn cannot_open(&self) -> bool {
        self.channel.is_none() && !self.demo && !self.is_saved_run()
    }

    fn is_saved_run(&self) -> bool {
        self.channel.is_none() && !self.demo && self.view.run.is_some()
    }

    fn planning_busy(&self) -> bool {
        self.generation_pending
            || self
                .view
                .planning
                .as_ref()
                .is_some_and(|plan| plan.active())
    }

    /// Why the request cannot be handed to Noa now (an empty request aside), or
    /// None when it can.
    fn generate_refusal(&self) -> Option<&'static str> {
        if self.demo {
            Some("デモではエージェントを起動しないため、工程の作成と実行の開始はできません。")
        } else if self.channel.is_none() {
            Some("実行サービスに接続していないため、工程の作成を依頼できません。")
        } else if !self.view.can_control {
            Some("別の実行サービスを監視中です。操作権が移るまで依頼できません。")
        } else if self.planning_busy() {
            Some("Noaが工程を作成しています。完了または中止を待ってください。")
        } else if !self.can_start_run() {
            Some("以前の実行が終わっていないため、新しい工程の作成は依頼できません。")
        } else if self.start_pending {
            Some("実行の開始を確定しています。")
        } else if self.editor.conflict || self.editor.pending_save.is_some() {
            Some("保存の確定と保存競合の解消を待っています。")
        } else {
            None
        }
    }

    /// The request field is read as it is typed; the rest only change with a rebuild.
    fn can_generate(&self) -> bool {
        self.generate_refusal().is_none() && !self.objective.trim().is_empty()
    }

    /// The engine refuses these on a paused or canceling run, and a repair
    /// once its budget is spent: disable them, and say why, rather than offer
    /// a refusal.
    fn run_refusal(&self, action: &Action) -> Option<String> {
        let run = self.view.run.as_ref()?;
        let kind = |id: &str| run.definition.node(id).map(|node| node.kind);
        let refused = |reason: &str| Some(reason.to_owned());
        match action {
            Action::Approve(..) if run.cancel_requested => {
                refused("中断を要求した実行は承認できません。")
            }
            Action::Approve(..) if run.pause_requested => {
                refused("一時停止中は承認できません。再開してから承認してください。")
            }
            Action::Retry(_) | Action::Repair if run.cancel_requested => {
                refused("中断を要求した実行は再試行・修正できません。")
            }
            // A retry waits until no other worker can still report.
            Action::Retry(_)
                if run.nodes.values().any(|node| {
                    node.state.active() && kind(&node.node_id) != Some(NodeKind::Approval)
                }) =>
            {
                refused("動作中の工程があります。終了または照合を待ってから再試行してください。")
            }
            Action::Retry(id)
                if kind(id) == Some(NodeKind::PullRequest)
                    && !run.nodes.get(id).is_some_and(|node| node.retryable) =>
            {
                refused(
                    "PR操作が始まっていた可能性があります。未実行を確認してから再試行してください。",
                )
            }
            Action::Repair if run.repair_attempts >= run.definition.limits.max_repair_attempts => {
                Some(format!(
                    "修正の上限（{}回）に達しました。成果と未解決事項を確認してください。",
                    run.definition.limits.max_repair_attempts
                ))
            }
            _ => None,
        }
    }

    /// Why `action` on the run cannot be taken now, or None when it can.
    fn refusal(&self, action: &Action) -> Option<String> {
        if matches!(action, Action::Cancel | Action::Decline) {
            // These only open the confirmation, which names any refusal of the stop.
            return self
                .view
                .run
                .as_ref()
                .is_some_and(|run| run.cancel_requested)
                .then(|| "中断を要求済みです。外部処理の終了を待っています。".into());
        }
        if self.demo {
            return Some(
                match action {
                    Action::Approve(..) => "デモでは承認・PR作成を行いません。",
                    Action::Retry(_) | Action::Repair => "デモでは再試行・修正を行いません。",
                    Action::Answer(_) => "デモでは回答を送りません。",
                    _ => "デモでは実行を操作しません。",
                }
                .into(),
            );
        }
        if self.channel.is_none() {
            return Some("実行サービスに接続していないため操作できません。".into());
        }
        if !self.view.can_control {
            return Some("別の実行サービスを監視中です。操作権が移るまで操作できません。".into());
        }
        if self.view.deferred {
            return Some(
                "保存済みの実行を閲覧中です。「以前の実行を再開」で再開すると操作できます。".into(),
            );
        }
        self.run_refusal(action)
    }

    fn can_start_run(&self) -> bool {
        !self.is_saved_run()
            && !self.planning_busy()
            && self.view.run.as_ref().is_none_or(|r| {
                !r.nodes.values().any(|n| n.state.active())
                    && r.state != NodeState::Running
                    && (r.state != NodeState::Paused || r.limit_reason.is_some())
            })
    }

    fn build_planning_status(&mut self, host: WidgetId, apply_primary: bool) {
        if self.generation_pending {
            self.label(host, "Noaに計画の作成を依頼しています…", Words::Body);
        }
        let Some(plan) = self.view.planning.clone() else {
            return;
        };
        self.section(host, "Noaの計画");
        let state = match plan.state {
            NodeState::Pending | NodeState::Running => "工程と指示を作成しています",
            NodeState::Waiting => "Noaから確認の依頼があります",
            NodeState::Uncertain => "計画作成の状態を確認してください",
            NodeState::Succeeded => "工程の計画ができました",
            NodeState::Failed => "計画を作成できませんでした",
            NodeState::Paused => "計画作成を一時停止しています",
            NodeState::Canceled => "計画作成を中止しました",
        };
        self.label(host, state, Words::Title);
        self.label(host, &plan.message, Words::Explain);
        if self.objective != plan.objective {
            self.label(
                host,
                format!(
                    "{}: {}",
                    if plan.active() {
                        "作成中の依頼"
                    } else {
                        "生成時の依頼"
                    },
                    clipped(&plan.objective, 240),
                ),
                Words::Body,
            );
        }
        if plan.active() {
            self.button(host, "Noaのオーケストレーターを開く", Action::FocusPlanning);
            self.button(host, "計画作成の状態を照合", Action::ReconcilePlanning);
            self.button(host, "計画作成を中止", Action::CancelPlanning);
        }
        if let Some(definition) = &plan.definition {
            self.label(
                host,
                format!(
                    "{} · {}工程 / {}接続",
                    definition.name,
                    definition.nodes.len(),
                    definition.edges.len(),
                ),
                Words::Body,
            );
            self.button(
                host,
                "生成した計画を見る",
                Action::PreviewPlanning(plan.id.clone()),
            );
            let applied = self.applied_plan.as_deref() == Some(&plan.id);
            if !applied {
                self.label(
                    host,
                    "生成した計画を確認して、現在の工程に適用できます。適用前の工程は「元に戻す」で復元できます。",
                    Words::Note,
                );
                if self.objective != plan.objective {
                    self.label(
                        host,
                        "依頼は生成時から変更されています。適用しても編集した依頼を保ちます。生成時の依頼と比較し、必要な工程を調整してください。",
                        Words::Note,
                    );
                }
            } else if self.editor.matches(definition) && !self.form.dirty {
                self.label(
                    host,
                    "計画を工程に反映しました。各工程の指示や担当、接続を編集し、必要な工程を追加できます。",
                    Words::Note,
                );
            } else {
                self.label(
                    host,
                    "現在の工程には生成結果からの変更があります。生成した計画をもう一度適用することもできます。",
                    Words::Note,
                );
            }
            let title = if applied {
                "生成した計画を再適用"
            } else {
                "生成した計画を適用"
            };
            if apply_primary && !applied {
                self.primary_button(host, title, Action::ApplyPlanning(plan.id));
            } else {
                self.button(host, title, Action::ApplyPlanning(plan.id));
            }
        }
    }

    fn build_previous_run(
        &mut self,
        host: WidgetId,
        previous: &workflow::model::Run,
        can_start: bool,
    ) {
        self.section(host, "以前の実行");
        self.label(
            host,
            format!("{} · {}", previous.id, previous.state.label()),
            Words::Body,
        );
        self.label(host, clipped(&previous.objective, 240), Words::Note);
        self.label(
                host,
                if can_start {
                    "このタスクは未開始です。新しい実行を開始すると、以前の実行は履歴に残ります。"
                } else if previous.state == NodeState::Paused
                    && !previous.nodes.values().any(|n| n.state.active())
                {
                    "このタスクは未開始です。以前の実行が一時停止中のため、再開するか中断してから新しい実行を開始してください。"
                } else {
                    "このタスクは未開始です。以前の実行に動作中・判断待ちの工程があるため、新しい実行は開始できません。"
                },
                Words::Note,
            );
        if can_start {
            self.button(host, "以前の実行を表示", Action::SavedRun);
        } else {
            self.primary_button(host, "以前の実行を表示", Action::SavedRun);
        }
    }

    fn build_run_inspector(&mut self, host: WidgetId) {
        if self.confirm_cancel {
            self.section(host, "中断の確認");
            self.label(host, "この実行を中断しますか？", Words::Title);
            self.label(host,"中断した実行は再開できません。動作中の工程には中断を要求し、外部処理の終了を確認するまで中断済みとは扱いません。成果物と履歴は残ります。",Words::Note);
            if let Some(run) = &self.view.run
                && run.nodes.values().any(|node| {
                    node.state == NodeState::Waiting
                        && run.definition.node(&node.node_id).map(|n| n.kind)
                            == Some(NodeKind::Approval)
                })
            {
                self.label(
                    host,
                    "判断待ちの承認は行われず、PRは作成されません。",
                    Words::Note,
                );
            }
            let row = self.decision_row(host);
            let stop = self
                .tree
                .insert(Some(row), destructive::button("この実行を中断"));
            destructive::set_armed(&mut self.tree, stop, true);
            self.actions.push((stop, Action::ConfirmCancel));
            let keep = self.button(row, "実行に戻る", Action::KeepRunning);
            self.tree.set_focus(Some(keep));
            self.refusals(host, &[Action::ConfirmCancel]);
            return;
        }
        let run = self.view.run.clone();
        let can_start = self.can_start_run();
        if self.preparing_run || run.is_none() {
            let blocked = run.is_some() && !can_start;
            let start_ready = !self.demo
                && self.channel.is_some()
                && can_start
                && !self.start_pending
                && !self.editor.dirty()
                && !self.form.dirty
                && self.editor.definition.validate().is_empty();
            let candidate = self.view.planning.as_ref().is_some_and(|plan| {
                plan.state == NodeState::Succeeded
                    && plan.definition.is_some()
                    && self.applied_plan.as_deref() != Some(&plan.id)
            });
            if blocked && let Some(previous) = &run {
                self.state_row(
                    host,
                    None,
                    Look::new(
                        Tone::Warning,
                        "! 以前の実行が終わっていないため、新しい実行は開始できません",
                    ),
                );
                self.build_previous_run(host, previous, can_start);
            }
            self.label(host, "依頼から工程を作成", Words::Title);
            if let Some(origin) = self.origin_task.clone() {
                self.label(
                    host,
                    format!("元タスク: {} · {}", origin.task, origin.title),
                    Words::Body,
                );
                self.button(host, "Tasksで元タスクを開く", Action::OpenTask);
            }
            self.label(host,"達成したいことを伝えると、Noaのオーケストレーターが必要な工程、各工程の指示、接続をまとめて作成します。生成後も細かな変更や工程の追加ができます。",Words::Explain);
            self.area(
                host,
                "達成したいこと・完了条件",
                self.objective.clone(),
                Field::Objective,
                7,
            );
            let refusal = self.generate_refusal();
            if start_ready || candidate || blocked || refusal.is_some() {
                self.button(host, "Noaに工程を作成してもらう", Action::Generate);
            } else {
                self.primary_button(host, "Noaに工程を作成してもらう", Action::Generate);
            }
            if let Some(reason) = refusal {
                self.label(host, reason, Words::Note);
            }
            self.label(host, "ここでは計画を作成します。工程を確認して保存し、「このフローで開始」を押すと実行が始まります。", Words::Note);
            self.build_planning_status(host, !start_ready);
            self.section(host, "工程の確認と実行");
            self.button(host, "工程を確認・編集", Action::Tab(Tab::Build));
            self.label(host, "手動で工程を調整して開始することもできます。実行時は独立した作業領域で作業し、PR作成の前に変更と検証結果を確認できます。", Words::Note);
            let start = if start_ready {
                self.primary_button(host, "このフローで開始", Action::Start)
            } else {
                self.button(host, "このフローで開始", Action::Start)
            };
            self.tree.set_enabled(start, start_ready);
            if self.editor.dirty() || self.form.dirty {
                self.label(host, "先に編集内容を保存してください。", Words::Note);
            }
            if !blocked && let Some(previous) = &run {
                self.build_previous_run(host, previous, can_start);
            }
            if let Connection::Disconnected(message) = &self.view.connection {
                self.label(host, message.clone(), Words::Note);
            }
            return;
        }
        let Some(run) = run else {
            return;
        };
        if let Some(reason) = &run.limit_reason {
            self.state_row(host, None, Look::new(Tone::Critical, "! 上限に達しました"));
            self.label(host, reason, Words::Body);
        }
        if self.view.deferred {
            self.label(host, "保存済みの実行を閲覧しています。このウィンドウからは自動再開しません。「以前の実行を再開」を押すと、この保存済みの工程が動作します。", Words::Note);
        }
        if self.origin_task.is_some() || self.has_ember_draft {
            self.button(
                host,
                if self.has_ember_draft {
                    "エンバーの開始フォームへ"
                } else {
                    "引継ぎタスクの開始フォームへ"
                },
                Action::Select(String::new()),
            );
        }
        if let Some(origin) = &run.origin_task {
            self.label(
                host,
                format!("元タスク: {} · {}", origin.task, origin.title),
                Words::Body,
            );
            self.button(host, "Tasksで元タスクを開く", Action::OpenTask);
        }
        self.adopt_attention();
        match self.selected_run.clone() {
            Some(id) => self.build_node_detail(host, &run, id),
            None => {
                self.label(host, &run.objective, Words::Note);
                self.label(
                    host,
                    "工程を選ぶと、進行状況と成果物を確認できます。",
                    Words::Note,
                );
            }
        }
        self.section(host, "実行の詳細");
        self.label(
            host,
            format!(
                "{}\n対象 {}  ·  定義 r{}",
                run.id,
                short(&run.target.head_sha),
                run.definition.revision
            ),
            Words::Note,
        );
        self.label(
            host,
            format!(
                "修正 {}/{}  ·  費用 {}",
                run.repair_attempts,
                run.definition.limits.max_repair_attempts,
                run.cost_microusd.map_or_else(
                    || "未取得".into(),
                    |c| format!("${:.3}", c as f64 / 1_000_000.0)
                )
            ),
            Words::Note,
        );
        for node in &run.definition.nodes {
            if node.kind.uses_agent() {
                self.label(
                    host,
                    format!("{}: {}", node.title, node.agent.label()),
                    Words::Note,
                );
            }
        }
        self.label(host, "結果の出所: Workflow の構造化エージェント報告。Review/Verify ウィジェットのセッションとは別の実行です。", Words::Note);
    }

    fn build_node_detail(&mut self, host: WidgetId, run: &workflow::model::Run, id: String) {
        let (Some(node), Some(state)) = (run.definition.node(&id), run.nodes.get(&id)) else {
            return;
        };
        self.section(host, "選択中の工程");
        self.label(host, &node.title, Words::Title);
        let look = style::state_look(state.state);
        self.state_row(
            host,
            None,
            Look::new(
                look.tone,
                format!("{} · 試行 {}", look.label, state.attempt),
            ),
        );
        self.label(host, &state.message, Words::Note);
        if node.kind == NodeKind::Approval && state.state == NodeState::Waiting {
            self.build_approval(host, run, &id);
        } else if state.state == NodeState::Waiting && !self.is_saved_run() {
            if let Some(input_sequence) = state.input_sequence {
                let dock = self.decision_host(host);
                self.label(
                    dock,
                    format!("回答先: {} · 試行 {}", node.title, state.attempt),
                    Words::Note,
                );
                self.area(
                    dock,
                    "エージェントへの回答",
                    self.answers.get(&id).cloned().unwrap_or_default(),
                    Field::Answer(id.clone()),
                    4,
                );
                let answer = Action::Answer(AnswerTarget {
                    run_id: run.id.clone(),
                    node_id: id.clone(),
                    attempt: state.attempt,
                    request_id: state.request_id.clone(),
                    input_sequence,
                });
                let row = self.decision_row(dock);
                self.decision_button(row, "回答を送る", answer.clone(), true);
                self.refusals(dock, &[answer]);
            } else {
                self.label(
                    host,
                    "回答する前に、外部処理の状態を照合して最新の入力要求を確認してください。",
                    Words::Note,
                );
            }
        }
        if state.state == NodeState::Failed && !self.is_saved_run() {
            let dock = self.decision_host(host);
            self.label(
                dock,
                format!("対象: {} · 試行 {}", node.title, state.attempt),
                Words::Note,
            );
            let row = self.decision_row(dock);
            let retry = Action::Retry(id.clone());
            self.decision_button(row, "この工程を再試行", retry.clone(), true);
            let mut offered = vec![retry];
            if matches!(node.kind, NodeKind::Review | NodeKind::Verify) {
                self.decision_button(row, "根拠を渡して修正", Action::Repair, false);
                offered.push(Action::Repair);
            }
            self.refusals(dock, &offered);
        }
        if !self.is_saved_run()
            && node.kind != NodeKind::Approval
            && matches!(
                state.state,
                NodeState::Uncertain | NodeState::Running | NodeState::Waiting
            )
        {
            self.button(host, "外部処理の状態を照合", Action::Reconcile(id.clone()));
        }
        if state.external_ref.is_some() && !self.is_saved_run() {
            self.button(host, "エージェントの詳細を表示", Action::Focus(id.clone()));
        }
        if !state.outputs.is_empty() {
            self.section(host, "成果物");
            for artifact in &state.outputs {
                self.label(host, artifact.kind.label(), Words::Body);
                self.label(host, clipped(&artifact.summary, 3000), Words::Note);
                self.evidence_buttons(host, artifact, Some(&node.title));
                if let Some(path) = &artifact.path {
                    let field = self.tree.insert(
                        Some(host),
                        TextField::new("成果物パス", style::FILL_WIDTH).read_only(true),
                    );
                    self.tree.update::<TextField, _>(field, |f, cx| {
                        f.set_text(cx, path.display().to_string())
                    });
                    self.tree
                        .set_accessible_label(field, "成果物パス（コピー可能）");
                }
                if !artifact.data.is_null() {
                    self.label(
                        host,
                        clipped(
                            &serde_json::to_string_pretty(&artifact.data).unwrap_or_default(),
                            5000,
                        ),
                        Words::Note,
                    );
                }
            }
        }
        if !state.history.is_empty() {
            self.section(host, "過去の試行");
            for previous in state.history.iter().rev() {
                let context = format!(
                    "過去の試行 #{} · 対象 {}",
                    previous.attempt,
                    short(&previous.target_digest)
                );
                self.label(
                    host,
                    format!(
                        "{context}\n{} · {}",
                        previous.state.label(),
                        previous.message
                    ),
                    Words::Note,
                );
                for artifact in &previous.outputs {
                    self.label(
                        host,
                        format!("過去の成果物 · {}", artifact.kind.label()),
                        Words::Note,
                    );
                    self.label(host, clipped(&artifact.summary, 3000), Words::Note);
                    self.evidence_buttons(host, artifact, Some(&context));
                }
            }
        }
    }

    /// The approval: the evidence first (implementation, review, verification),
    /// then what will be published and the exact version approved; the decision
    /// itself stays in the dock below.
    fn build_approval(&mut self, host: WidgetId, run: &workflow::model::Run, id: &str) {
        self.section(host, "この変更の根拠");
        let mut publications = Vec::new();
        for candidate in &run.definition.nodes {
            if !matches!(
                candidate.kind,
                NodeKind::Implement | NodeKind::Review | NodeKind::Verify
            ) {
                continue;
            }
            let Some(result) = run.nodes.get(&candidate.id) else {
                continue;
            };
            self.state_row(
                host,
                Some(candidate.title.clone()),
                style::state_look(result.state),
            );
            for output in &result.outputs {
                self.label(host, clipped(&output.summary, 700), Words::Note);
                self.evidence_buttons(host, output, Some(&candidate.title));
                if let Some(publication) = output.data.get("publication") {
                    publications.push(publication.clone());
                }
            }
        }
        for publication in publications {
            let text = |key: &str, missing: &'static str| {
                publication
                    .get(key)
                    .and_then(|v| v.as_str())
                    .unwrap_or(missing)
                    .to_owned()
            };
            self.section(host, "公開内容");
            self.label(host, text("title", "PRタイトル未確定"), Words::Body);
            self.label(
                host,
                format!(
                    "公開先: {}\n{} → {}",
                    text("repository", "未確定"),
                    text("branch", "未確定"),
                    text("base", "未確定")
                ),
                Words::Note,
            );
            self.label(
                host,
                clipped(&text("body", "PR本文未確定"), 400),
                Words::Note,
            );
            if let Some(body) = publication.get("body").and_then(|v| v.as_str()) {
                self.button(
                    host,
                    "公開するPR本文を読む",
                    Action::PreviewText("公開するPR本文".into(), body.into()),
                );
            }
        }
        let publishes = run
            .definition
            .nodes
            .iter()
            .any(|n| n.kind == NodeKind::PullRequest);
        let digest = run.target.digest();
        self.section(host, "承認対象");
        self.label(
            host,
            if publishes {
                "承認後、この対象版からブランチを公開してPRを作成します。変更が加わった場合、この承認は利用できません。"
            } else {
                "この対象版と検証結果を承認します。変更が加わった場合、この承認は利用できません。"
            },
            Words::Note,
        );
        let field = self.tree.insert(
            Some(host),
            TextField::new("承認対象", style::FILL_WIDTH).read_only(true),
        );
        self.tree
            .update::<TextField, _>(field, |f, cx| f.set_text(cx, digest.clone()));
        self.tree
            .set_accessible_label(field, "承認対象のダイジェスト（コピー可能）");
        self.label(
            host,
            "承認しない場合は、実行を中断して依頼や工程を見直し、新しい実行を準備します。承認するまでPRは作成されません。",
            Words::Note,
        );
        let Some(approval_digest) = run
            .nodes
            .get(id)
            .and_then(|state| state.approval_digest.clone())
            .filter(|_| !self.is_saved_run())
        else {
            return;
        };
        let dock = self.decision_host(host);
        self.section(dock, "承認の判断");
        self.label(dock, format!("対象版 {}", short(&digest)), Words::Note);
        let row = self.decision_row(dock);
        let approve = Action::Approve(id.to_owned(), approval_digest);
        self.decision_button(
            row,
            if publishes {
                "この変更を承認してPR作成"
            } else {
                "この変更を承認"
            },
            approve.clone(),
            true,
        );
        let decline = self.tree.insert(
            Some(row),
            destructive::button("承認せず実行を中断…").control_size(ControlSize::Small),
        );
        destructive::set_armed(&mut self.tree, decline, false);
        self.tree.set_accessible_label(
            decline,
            format!(
                "{} を承認せず、この実行を中断する（確認があります）",
                run.id
            ),
        );
        self.actions.push((decline, Action::Decline));
        self.refusals(dock, &[approve, Action::Decline]);
    }

    fn decision_row(&mut self, dock: WidgetId) -> WidgetId {
        self.tree.insert(
            Some(dock),
            Container::wrapping_row(8.0, 8.0).align_items(AlignItems::CENTER),
        )
    }

    /// A decision's button: filled only when it is the region's primary action
    /// and can be taken now, so a refused decision never looks pressable.
    fn decision_button(
        &mut self,
        row: WidgetId,
        title: &str,
        action: Action,
        primary: bool,
    ) -> WidgetId {
        let emphasis = if primary && self.refusal(&action).is_none() {
            Emphasis::Primary
        } else {
            Emphasis::Normal
        };
        let id = self
            .tree
            .insert(Some(row), emphasis::button(title, emphasis));
        self.actions.push((id, action));
        id
    }

    /// Why each refused decision cannot be taken now, beside the decision.
    fn refusals(&mut self, dock: WidgetId, actions: &[Action]) {
        let mut reasons: Vec<String> = Vec::new();
        for action in actions {
            if let Some(reason) = self.refusal(action)
                && !reasons.contains(&reason)
            {
                reasons.push(reason);
            }
        }
        for reason in reasons {
            self.label(dock, reason, Words::Note);
        }
    }

    fn build_history(&mut self) {
        let scroll = self.tree.insert(
            Some(self.body),
            ScrollView::new(style::fill()).vertical(true),
        );
        // Like the other panes, the record keeps its place when built again.
        self.tree.set_autosave_name(scroll, "workflow/history");
        let content = self
            .tree
            .insert(Some(scroll), Container::new(style::pane(24.0, 12.0)));
        self.section(content, "この実行の記録");
        let Some(run) = self.view.run.clone() else {
            self.label(
                content,
                "実行すると、判断・成果物・復旧の経緯がここに残ります。",
                Words::Explain,
            );
            return;
        };
        self.label(content, &run.objective, Words::Title);
        self.label(
            content,
            format!(
                "{}  ·  定義 {}  ·  対象 {}",
                run.id,
                short(&run.definition_digest),
                short(&run.target.digest())
            ),
            Words::Note,
        );
        for event in run.events.iter().rev().take(500) {
            let row = self.tree.insert(
                Some(content),
                Container::column()
                    .padding(crate::appearance::space(14.0))
                    .gap(crate::appearance::space(6.0))
                    .background(Role::Surface)
                    .radius(8.0),
            );
            let elapsed = event.at.saturating_sub(run.started_at) / 1000;
            let node = event
                .node_id
                .as_ref()
                .and_then(|id| run.definition.node(id))
                .map_or("実行全体", |n| n.title.as_str());
            self.label(
                row,
                format!(
                    "#{:03}   +{}:{:02}   {}   ·   {}",
                    event.seq,
                    elapsed / 60,
                    elapsed % 60,
                    node,
                    event_label(&event.kind)
                ),
                Words::Note,
            );
            self.label(row, &event.message, Words::Body);
            if let Some(id) = &event.node_id {
                let line = self.tree.insert(Some(row), Container::row());
                let open = self.quiet_button(line, "工程を見る →", Action::Select(id.clone()));
                self.tree
                    .set_accessible_label(open, format!("#{:03} {node} の工程を見る", event.seq));
            }
        }
        if run.events.len() > 500 {
            self.label(
                content,
                "最新500件を表示しています。全記録は保存済みの実行データに保持されています。",
                Words::Note,
            );
        }
    }

    fn apply_form(&mut self) -> Result<(), String> {
        if !self.form.dirty {
            return Ok(());
        }
        if let Some(id) = self.form.node.clone() {
            let current = self.editor.definition.node(&id).cloned();
            // A generated plan may use any millisecond timeout and a longer
            // title than this form offers. Keep values the user did not edit
            // instead of rounding or rejecting them.
            let timeout_ms = match current
                .as_ref()
                .filter(|node| self.form.timeout.trim() == (node.timeout_ms / 60_000).to_string())
            {
                Some(node) => node.timeout_ms,
                None => {
                    let minutes = self
                        .form
                        .timeout
                        .trim()
                        .parse::<u64>()
                        .map_err(|_| "タイムアウトは整数の分数で指定してください")?;
                    if !(1..=1440).contains(&minutes) {
                        return Err("タイムアウトは1〜1440分で指定してください".into());
                    }
                    minutes * 60_000
                }
            };
            let retries = self
                .form
                .retries
                .trim()
                .parse::<u8>()
                .map_err(|_| "再試行の上限は0〜5で指定してください")?;
            if retries > 5 {
                return Err("再試行は0〜5回で指定してください".into());
            }
            let title = self.form.title.trim().to_string();
            let unchanged_title = current.as_ref().is_some_and(|node| node.title == title);
            if title.is_empty() || (!unchanged_title && title.chars().count() > 100) {
                return Err("工程名は1〜100文字で指定してください".into());
            }
            let instruction = self.form.instruction.clone();
            let agent = self.form.agent.clone();
            agent.validate()?;
            self.editor.change(|d| {
                if let Some(node) = d.nodes.iter_mut().find(|n| n.id == id) {
                    node.title = title;
                    node.instruction = instruction;
                    node.timeout_ms = timeout_ms;
                    node.max_retries = retries;
                    node.agent = agent;
                }
            });
        } else {
            let duration = self
                .form
                .duration
                .trim()
                .parse::<u64>()
                .map_err(|_| "実行時間は整数の分数で指定してください")?;
            let parallel = self
                .form
                .parallel
                .trim()
                .parse::<u8>()
                .map_err(|_| "並行数は1〜8で指定してください")?;
            let repairs = self
                .form
                .repairs
                .trim()
                .parse::<u8>()
                .map_err(|_| "修正回数は0〜10で指定してください")?;
            if !(1..=1440).contains(&duration) || !(1..=8).contains(&parallel) || repairs > 10 {
                return Err(
                    "実行時間は1〜1440分、並行数は1〜8、修正は0〜10回で指定してください".into(),
                );
            }
            let cost = if self.form.cost.trim().is_empty() {
                None
            } else {
                let cost = self
                    .form
                    .cost
                    .trim()
                    .parse::<f64>()
                    .map_err(|_| "費用はUSDの数値で指定してください")?;
                if !cost.is_finite() || cost <= 0.0 || cost > 1_000_000.0 {
                    return Err("費用上限が不正です".into());
                }
                Some((cost * 1_000_000.0).round() as u64)
            };
            let name = self.form.name.trim().to_string();
            if name.is_empty() || name.chars().count() > 100 {
                return Err("ワークフロー名は1〜100文字で指定してください".into());
            }
            self.editor.change(|d| {
                d.name = name;
                d.limits.max_duration_ms = duration * 60_000;
                d.limits.max_parallel_nodes = parallel;
                d.limits.max_repair_attempts = repairs;
                d.limits.max_cost_microusd = cost;
                d.limits.allow_unknown_cost = cost.is_none();
            });
        }
        self.form.dirty = false;
        Ok(())
    }

    fn send(&mut self, intent: Intent) -> Result<(), String> {
        #[cfg(test)]
        self.sent.push(intent.clone());
        if !self.view.can_control && !matches!(intent, Intent::Refresh) {
            return Err(
                "別の実行サービスを監視中です。操作権が移るまで変更操作はできません。".into(),
            );
        }
        let channel = self.channel.as_ref().ok_or(if self.demo {
            "表示サンプルでは実処理を実行しません"
        } else {
            "実行サービスを開けませんでした。保存先や起動エラーを確認して開き直してください"
        })?;
        channel.act_at(&self.view, intent)?;
        self.notice = "操作を受け付けました。実行サービスからの確定を待っています。".into();
        Ok(())
    }

    fn apply_planning(&mut self, id: &str) -> Result<(), String> {
        if !self.view.can_control || self.is_saved_run() {
            return Err("閲覧中のウィンドウでは計画を適用できません".into());
        }
        if self.planning_busy() || self.editor.pending_save.is_some() || self.editor.conflict {
            return Err("計画の作成・保存が完了し、保存競合を解消してから適用してください".into());
        }
        let plan = self
            .view
            .planning
            .as_ref()
            .filter(|plan| plan.id == id && plan.state == NodeState::Succeeded)
            .ok_or("生成した計画が更新されました。最新の計画を確認してください")?;
        let definition = plan.definition.clone().ok_or("生成した工程がありません")?;
        if !definition.validate().is_empty()
            || definition
                .nodes
                .iter()
                .any(|node| node.instruction.trim().is_empty())
        {
            return Err("生成した工程の内容を確認できません。計画を作成し直してください".into());
        }
        let count = definition.nodes.len();
        self.editor.replace(definition);
        self.form = Form::default();
        self.applied_plan = Some(id.to_owned());
        self.seen_plan = Some(id.to_owned());
        self.preparing_run = true;
        self.selected_run = None;
        self.tab = Tab::Build;
        self.detail_only = false;
        self.notice = format!(
            "Noaが作成した{count}工程を反映しました。指示や工程を調整して保存できます。「元に戻す」で適用前に戻せます。"
        );
        Ok(())
    }

    fn planning_preview(&self, id: &str) -> Result<String, String> {
        let plan = self
            .view
            .planning
            .as_ref()
            .filter(|plan| plan.id == id)
            .ok_or("生成した計画が更新されました。最新の計画を確認してください")?;
        let definition = plan.definition.as_ref().ok_or("生成した工程がありません")?;
        let mut body = format!("{}\n\n生成時の依頼\n{}\n", definition.name, plan.objective);
        for node in &definition.nodes {
            body.push_str(&format!(
                "\n{} / {}\n{}\n",
                node.title,
                node.kind.label(),
                node.instruction,
            ));
        }
        body.push_str("\n工程間の接続\n");
        for edge in &definition.edges {
            let from = definition
                .node(&edge.from)
                .map_or(edge.from.as_str(), |node| node.title.as_str());
            let to = definition
                .node(&edge.to)
                .map_or(edge.to.as_str(), |node| node.title.as_str());
            body.push_str(&format!("{from} → {to} / {}\n", edge.artifact.label()));
        }
        Ok(body)
    }

    fn act(&mut self, action: Action, text: &mut TextStore) -> Result<(), String> {
        if self.is_saved_run()
            && !matches!(
                &action,
                Action::Tab(Tab::Run | Tab::History)
                    | Action::Prepare
                    | Action::SavedRun
                    | Action::Zoom(_)
                    | Action::Fit
                    | Action::Details
                    | Action::Evidence(..)
                    | Action::PreviewText(..)
                    | Action::ClosePreview
                    | Action::OpenTask
            )
            && !matches!(&action, Action::Select(id) if !id.is_empty())
        {
            return Err(
                "保存済みの実行は読み取り専用です。工程と履歴を選んで確認できます。".into(),
            );
        }
        if !matches!(
            action,
            Action::Source(_)
                | Action::Connect(_)
                | Action::Zoom(_)
                | Action::Fit
                | Action::Refresh
                | Action::Cancel
                | Action::Decline
                | Action::KeepRunning
                | Action::ConfirmCancel
                | Action::Approve(..)
                | Action::Retry(_)
                | Action::Reconcile(_)
                | Action::Focus(_)
                | Action::Answer(_)
                | Action::Pause
                | Action::Resume
                | Action::Repair
                | Action::Undo
                | Action::Reload
                | Action::CancelPlanning
                | Action::FocusPlanning
                | Action::ReconcilePlanning
                | Action::PreviewPlanning(_)
        ) {
            self.apply_form()?;
        }
        self.notice.clear();
        self.problem = None;
        if leaves_confirmation(&action) {
            self.drop_confirmation();
        }
        match action {
            Action::Prepare => {
                if self.is_saved_run() || !self.can_start_run() && !self.planning_busy() {
                    self.tab = Tab::Run;
                    self.preparing_run = false;
                } else {
                    self.tab = Tab::Plan;
                    self.preparing_run = true;
                }
                self.selected_run = None;
                self.evidence_preview = None;
                self.build_body(text);
            }
            Action::SavePreset => {
                let preset = AgentPreset::from_definition(
                    self.preset_name.trim().to_owned(),
                    &self.editor.definition,
                );
                preset.validate()?;
                if self.demo {
                    if let Some(existing) =
                        self.view.presets.iter_mut().find(|p| p.name == preset.name)
                    {
                        *existing = preset;
                    } else {
                        self.view.presets.push(preset);
                    }
                    self.notice = "サンプル内で担当構成を保存しました".into();
                    self.build_inspector(text);
                } else {
                    self.send(Intent::SavePreset(preset))?;
                }
            }
            Action::ApplyPreset(index) => {
                let preset = self
                    .view
                    .presets
                    .get(index)
                    .cloned()
                    .ok_or("担当構成が見つかりません")?;
                preset.validate()?;
                let mut next = self.editor.definition.clone();
                preset.apply(&mut next)?;
                self.editor.change(|definition| *definition = next);
                self.form = Form::default();
                self.build_body(text);
                self.notice = format!(
                    "{} を読み込みました。保存後の新しい実行に適用されます。",
                    preset.name
                );
            }
            Action::OpenTask => {
                let origin = if self.preparing_run {
                    self.origin_task.as_ref()
                } else {
                    self.view.run.as_ref().and_then(|r| r.origin_task.as_ref())
                }
                .ok_or("元タスクの参照がありません")?;
                if self.demo {
                    self.notice = "サンプルではTasksを起動しません".into();
                } else {
                    workflow::tasks::open_origin(origin)?;
                }
            }
            Action::Tab(tab) => {
                self.evidence_preview = None;
                self.tab = tab;
                if tab == Tab::Plan {
                    self.preparing_run = true;
                    self.selected_run = None;
                } else if tab == Tab::Run && self.view.run.is_some() {
                    self.preparing_run = false;
                    self.selected_run = None;
                }
                self.build_body(text);
            }
            Action::SavedRun => {
                self.preparing_run = false;
                self.selected_run = None;
                self.tab = Tab::Run;
                self.build_body(text);
            }
            Action::Select(id) => {
                if self.tab == Tab::Run && self.preparing_run && !id.is_empty() {
                    self.tab = Tab::Build;
                    self.editor.selected = Some(id);
                    self.build_body(text);
                    return Ok(());
                }
                if self.tab == Tab::Build {
                    self.editor.selected = Some(id);
                } else {
                    self.preparing_run = id.is_empty();
                    self.selected_run = if id.is_empty() { None } else { Some(id) };
                    self.selection_followed = false;
                    if self.preparing_run {
                        self.tab = Tab::Plan;
                        self.build_body(text);
                        return Ok(());
                    } else if self.tab == Tab::History {
                        self.tab = Tab::Run;
                        self.build_body(text);
                    }
                }
                if self.narrow {
                    let opening = !self.detail_only;
                    self.detail_only = true;
                    self.build_body(text);
                    if opening {
                        self.focus_detail();
                    }
                } else {
                    self.build_canvas(text);
                    self.build_inspector(text);
                }
            }
            Action::Settings => {
                self.editor.selected = None;
                if self.narrow {
                    self.detail_only = true;
                    self.build_body(text);
                } else {
                    self.build_canvas(text);
                    self.build_inspector(text);
                }
            }
            Action::Add(kind) => {
                self.editor.add(kind)?;
                self.show_palette = false;
                self.build_canvas(text);
                self.build_inspector(text);
            }
            Action::Palette => {
                self.show_palette = !self.show_palette;
            }
            Action::Source(id) => {
                self.editor.source = Some(id);
                self.build_canvas(text);
            }
            Action::Connect(to) => {
                let from = self
                    .editor
                    .source
                    .clone()
                    .ok_or("先に接続元の出力ポートを選んでください")?;
                self.editor.connect(&from, &to)?;
                self.build_canvas(text);
                self.build_inspector(text);
            }
            Action::Disconnect(from, to) => {
                self.editor
                    .change(|d| d.edges.retain(|e| e.from != from || e.to != to));
                self.build_canvas(text);
                self.build_inspector(text);
            }
            Action::Delete(id) => {
                self.editor.remove(&id);
                self.build_canvas(text);
                self.build_inspector(text);
            }
            Action::Undo => {
                if self.form.dirty {
                    let before = self.editor.definition.clone();
                    if self.apply_form().is_ok() && self.editor.definition != before {
                        self.editor.undo();
                    }
                    // Invalid or unchanged input is still the latest edit to
                    // undo; do not consume an earlier graph operation for it.
                    self.form = Form::default();
                } else {
                    self.editor.undo();
                }
                self.build_canvas(text);
                self.build_inspector(text);
            }
            Action::Redo => {
                self.editor.redo();
                self.build_canvas(text);
                self.build_inspector(text);
            }
            Action::Arrange => {
                self.editor.arrange();
                self.build_canvas(text);
            }
            Action::Zoom(delta) => {
                self.zoom = (self.zoom + delta).clamp(0.5, 1.5);
                self.build_body(text);
            }
            Action::Fit => {
                let definition = if self.tab == Tab::Build {
                    &self.editor.definition
                } else {
                    self.view
                        .run
                        .as_ref()
                        .map_or(&self.editor.definition, |r| &r.definition)
                };
                let (w, h) = canvas::extent(definition);
                let area = self.canvas_host.and_then(|host| self.bounds(host)).map_or(
                    Size::new(self.viewport.width, self.viewport.height - 150.0),
                    |rect| Size::new(rect.width, rect.height),
                );
                let text_scale = crate::appearance::font(1.0);
                self.zoom = ((area.width - 24.0) / (w * text_scale))
                    .min((area.height - 24.0) / (h * text_scale))
                    .clamp(0.5, 1.5);
                self.build_body(text);
                if let Some(host) = self.canvas_host {
                    self.tree.update::<ScrollView, _>(host, |scroll, cx| {
                        scroll.set_scroll_position(cx, Point::new(0.0, 0.0))
                    });
                }
            }
            Action::Details => {
                self.detail_only = !self.detail_only;
                self.build_body(text);
            }
            Action::Apply => {
                self.build_canvas(text);
                self.notice = "工程設定を反映しました。保存すると次の実行で使えます。".into();
            }
            Action::Save => {
                if !self.editor.dirty() {
                    self.notice = "保存済みです。".into();
                } else if self.demo {
                    self.editor.saved = self.editor.definition.clone();
                    self.notice =
                        "サンプル内で保存しました。ファイルや実リポジトリは変更していません。"
                            .into();
                } else {
                    let (definition, expected_version) = self.editor.begin_save()?;
                    if let Err(error) = self.send(Intent::Save {
                        definition,
                        expected_version,
                    }) {
                        self.editor.reject_save();
                        return Err(error);
                    }
                }
            }
            Action::Validate => {
                self.editor.selected = None;
                self.tab = Tab::Build;
                self.detail_only = self.narrow;
                self.build_body(text);
                self.notice = if self.editor.definition.validate().is_empty() {
                    "✓ 型・接続・到達性・承認条件・上限を確認しました。".into()
                } else {
                    format!(
                        "{}件の修正が必要です。詳細に理由を表示しています。",
                        self.editor.definition.validate().len()
                    )
                };
            }
            Action::Start => {
                if self.start_pending || !self.can_start_run() {
                    return Err("以前の実行を確認するか、開始の確定を待ってください".into());
                }
                if self.editor.dirty() {
                    return Err("実行する前に編集内容を保存してください".into());
                }
                if self.editor.pending_save.is_some() || self.editor.conflict {
                    return Err("保存が確定し、保存競合を解消してから開始してください".into());
                }
                if self.objective.trim().is_empty() {
                    return Err("達成したいことと完了条件を入力してください".into());
                }
                self.send(Intent::Start {
                    objective: self.objective.clone(),
                    origin_task: self.origin_task.clone().map(|mut origin| {
                        origin.objective_digest =
                            workflow::model::digest_bytes(self.objective.as_bytes());
                        origin
                    }),
                    definition: None,
                })?;
                self.start_pending = true;
            }
            Action::Generate => {
                if !self.can_generate() {
                    return Err(
                        "依頼を入力し、前の実行・計画作成・保存の状態を確認してください".into(),
                    );
                }
                self.send(Intent::Generate {
                    objective: self.objective.clone(),
                    definition: self.editor.definition.clone(),
                    expected_version: self.editor.version,
                })?;
                self.generation_pending = true;
                self.preparing_run = true;
                self.tab = Tab::Plan;
                self.build_body(text);
            }
            Action::ApplyPlanning(id) => {
                self.apply_planning(&id)?;
                self.build_body(text);
            }
            Action::PreviewPlanning(id) => {
                self.evidence_preview =
                    Some(("Noaが生成した計画".into(), self.planning_preview(&id)?));
                self.build_body(text);
            }
            Action::CancelPlanning => self.send(Intent::CancelPlanning)?,
            Action::FocusPlanning => self.send(Intent::FocusPlanning)?,
            Action::ReconcilePlanning => self.send(Intent::ReconcilePlanning)?,
            Action::Pause => self.send(Intent::Pause)?,
            Action::Resume => self.send(Intent::Resume)?,
            Action::Cancel | Action::Decline => {
                if !self.confirm_cancel {
                    self.confirm_return = Some((action, self.detail_only));
                }
                self.confirm_cancel = true;
                if self.narrow {
                    self.detail_only = true;
                    self.build_body(text);
                } else {
                    self.build_inspector(text);
                }
            }
            Action::KeepRunning => self.close_confirmation(text),
            Action::ConfirmCancel => {
                self.send(Intent::Cancel)?;
                self.close_confirmation(text);
            }
            Action::Approve(node_id, digest) => self.send(Intent::Approve { node_id, digest })?,
            Action::Retry(node_id) => self.send(Intent::Retry { node_id })?,
            Action::Repair => self.send(Intent::Repair)?,
            Action::Reconcile(node_id) => self.send(Intent::Reconcile { node_id })?,
            Action::Focus(node_id) => self.send(Intent::Focus { node_id })?,
            Action::Answer(target) => {
                let answer = self
                    .answers
                    .get(&target.node_id)
                    .cloned()
                    .unwrap_or_default();
                if answer.trim().is_empty() {
                    return Err("回答を入力してください".into());
                }
                self.send(Intent::Answer {
                    run_id: target.run_id,
                    node_id: target.node_id,
                    attempt: target.attempt,
                    request_id: target.request_id,
                    input_sequence: target.input_sequence,
                    answer,
                })?;
            }
            Action::Refresh => self.send(Intent::Refresh)?,
            Action::Reload => {
                self.editor = Editor::new(self.view.definition.clone(), self.view.version);
                self.form = Form::default();
                self.build_body(text);
            }
            Action::Evidence(path, digest, title) => {
                self.evidence_preview = Some((title, evidence::preview(&path, &digest)?));
                self.build_body(text);
            }
            Action::PreviewText(title, body) => {
                self.evidence_preview = Some((title, clipped(&body, 120_000)));
                self.build_body(text);
            }
            Action::ClosePreview => {
                self.evidence_preview = None;
                self.build_body(text);
            }
        }
        self.status();
        Ok(())
    }

    /// Puts focus where reading the detail starts: its first control, then the
    /// decision below it.
    fn focus_detail(&mut self) {
        let roots = [
            self.inspector,
            self.decision_dock.map(|(_, decision)| decision),
        ];
        let mut pending: Vec<WidgetId> = roots.into_iter().flatten().rev().collect();
        while let Some(id) = pending.pop() {
            if self.actions.iter().any(|(action, _)| *action == id) && self.tree.is_enabled(id) {
                self.tree.set_focus(Some(id));
                return;
            }
            pending.extend(self.tree.children(id).iter().rev().copied());
        }
    }

    /// Forgets the stop confirmation without building anything: the caller
    /// shows what the person moved to.
    fn drop_confirmation(&mut self) {
        self.confirm_cancel = false;
        self.confirm_return = None;
    }

    fn close_confirmation(&mut self, text: &mut TextStore) {
        self.confirm_cancel = false;
        let origin = self.confirm_return.take();
        if self.narrow {
            if let Some((_, detail_only)) = &origin {
                self.detail_only = *detail_only;
            }
            self.build_body(text);
        } else {
            self.build_inspector(text);
        }
        if let Some(id) = origin.and_then(|(origin, _)| {
            self.actions
                .iter()
                .find(|(_, action)| *action == origin)
                .map(|(id, _)| *id)
        }) {
            self.tree.set_focus(Some(id));
        }
    }

    fn do_action(&mut self, action: Action, text: &mut TextStore) {
        if let Err(message) = self.act(action, text) {
            self.problem = Some((Look::new(Tone::Critical, "実行できませんでした"), message));
        }
        self.status();
    }

    fn receive(&mut self, view: View, text: &mut TextStore) {
        let planning_changed = self.view.planning != view.planning;
        let plan_replaced = self.view.planning.as_ref().map(|plan| &plan.id)
            != view.planning.as_ref().map(|plan| &plan.id);
        let generation_refused = self.generation_pending && !plan_replaced && view.notice.is_some();
        if self.generation_pending && (plan_replaced || view.notice.is_some()) {
            self.generation_pending = false;
        }
        let question_replaced = self.tree.focused().is_some_and(|focused| {
            self.fields.iter().any(|(id, field)| {
                *id == focused
                    && matches!(field, Field::Answer(node_id) if !same_question(&self.view, &view, node_id))
            })
        });
        self.answers
            .retain(|node_id, _| same_question(&self.view, &view, node_id));
        let before = self.editor.definition.clone();
        self.editor
            .receive(&view.definition, view.version, self.form.dirty);
        let save_refused = view.notice.as_ref().is_some_and(|notice| {
            [
                "表示後に",
                "保存",
                "状態を保存",
                "ワークフローを保存",
                "別の処理が",
            ]
            .iter()
            .any(|prefix| notice.starts_with(prefix))
        });
        if save_refused {
            self.editor.reject_save();
        }
        let refused = save_refused
            || generation_refused
            || self.start_pending && view.notice.is_some()
            || matches!(view.connection, Connection::Disconnected(_));
        if let Some(notice) = view.notice.clone().filter(|_| refused) {
            self.problem = Some((
                Look::new(Tone::Critical, "受け付けられませんでした"),
                notice,
            ));
            self.notice.clear();
        } else if let Some(notice) = &view.notice {
            self.notice = notice.clone();
        } else if self.notice.starts_with("操作を受け付けました") {
            self.notice.clear();
        }
        let changed = self.view.run != view.run || self.view.deferred != view.deferred;
        let presets_changed = self.view.presets != view.presets;
        let run_replaced =
            view.run.as_ref().map(|run| &run.id) != self.view.run.as_ref().map(|run| &run.id);
        // The stop confirmation asks about the run on screen: it goes when that
        // run is replaced, has ended, or is already being stopped.
        let stoppable = view.run.as_ref().is_some_and(|run| {
            !run.cancel_requested
                && !matches!(run.state, NodeState::Succeeded | NodeState::Canceled)
        });
        if run_replaced || !stoppable {
            self.drop_confirmation();
        }
        if run_replaced {
            self.selected_run = None;
        }
        if self.start_pending {
            if run_replaced {
                self.start_pending = false;
                self.preparing_run = false;
                self.tab = Tab::Run;
            } else if view.notice.is_some() {
                // A rejected start keeps the task objective visible for correction.
                self.start_pending = false;
            }
        }
        self.view = view;
        let candidate = self.view.planning.as_ref().filter(|plan| {
            plan.state == NodeState::Succeeded
                && plan.definition.is_some()
                && self.seen_plan.as_deref() != Some(plan.id.as_str())
        });
        let mut plan_applied = false;
        if let Some(plan) = candidate {
            let id = plan.id.clone();
            let can_adopt = self.preparing_run
                && self.tab != Tab::History
                && self.evidence_preview.is_none()
                && self.view.can_control
                && !self.generation_pending
                && !self.form.dirty
                && !self.text_focused()
                && self.drag.is_none()
                && self.editor.pending_save.is_none()
                && !self.editor.conflict
                && self.editor.matches(&plan.base_definition)
                && self.objective == plan.objective;
            // Decide once per result. A later notification must never replace
            // an edit just because its field has since lost keyboard focus.
            self.seen_plan = Some(id.clone());
            if can_adopt {
                match self.apply_planning(&id) {
                    Ok(()) => plan_applied = true,
                    Err(message) => self.notice = message,
                }
            } else {
                self.notice = "Noaの計画ができました。編集中の内容は保持しています。「依頼・計画」で確認して適用できます。".into();
            }
        }
        if plan_applied && self.built {
            self.build_body(text);
            self.status();
            return;
        }
        let mut adopted = self.editor.definition.clone();
        adopted.revision = before.revision;
        if adopted != before
            && self.built
            && self.tab == Tab::Build
            && self.evidence_preview.is_none()
        {
            self.build_canvas(text);
            self.build_inspector(text);
        } else if presets_changed
            && self.built
            && self.tab == Tab::Build
            && self.editor.selected.is_none()
            && self.evidence_preview.is_none()
        {
            if self.text_focused() {
                self.deferred_inspector = true;
            } else {
                self.build_inspector(text);
            }
        }
        if (changed || planning_changed) && self.built && self.evidence_preview.is_none() {
            if self.tab == Tab::History {
                self.build_body(text);
            } else if matches!(self.tab, Tab::Plan | Tab::Run) {
                self.build_canvas(text);
                if self.text_focused() && !question_replaced {
                    self.deferred_inspector = true;
                } else {
                    self.build_body(text);
                }
                if changed && self.tab == Tab::Run {
                    self.follow_attention(false);
                }
            }
        }
        self.status();
    }

    fn text_focused(&self) -> bool {
        self.tree.focused().is_some_and(|id| {
            self.tree.get::<TextField>(id).is_some() || self.tree.get::<TextArea>(id).is_some()
        })
    }

    /// Whether the focused field holds text an input method is still composing,
    /// which building the field again would lose.
    fn composing(&self) -> bool {
        self.tree.focused().is_some_and(|id| {
            self.tree
                .get::<TextField>(id)
                .is_some_and(|f| !f.composition().is_empty())
                || self
                    .tree
                    .get::<TextArea>(id)
                    .is_some_and(|f| !f.composition().is_empty())
        })
    }

    fn bounds(&self, id: WidgetId) -> Option<Rect> {
        let origin = self.tree.window_origin(id)?;
        let layout = self.tree.layout(id)?;
        Some(Rect::new(
            origin.x,
            origin.y,
            layout.rect.width,
            layout.rect.height,
        ))
    }
    fn hit(&self, id: WidgetId, p: Point) -> bool {
        self.bounds(id).is_some_and(|r| {
            p.x >= r.x && p.x <= r.x + r.width && p.y >= r.y && p.y <= r.y + r.height
        })
    }
    fn on_canvas(&self, p: Point) -> bool {
        self.canvas_host.is_some_and(|id| self.hit(id, p))
    }

    fn pointer(&mut self, event: &Event, text: &mut TextStore) -> bool {
        if self.tab != Tab::Build {
            return false;
        }
        match event {
            Event::PointerDown {
                pos,
                button: PointerButton::Primary,
            } if self.on_canvas(*pos) => {
                if let Some(source) = self.actions.iter().find_map(|(id, a)| {
                    if self.hit(*id, *pos) {
                        if let Action::Source(from) = a {
                            Some(from.clone())
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                }) {
                    self.editor.source = Some(source);
                    self.connecting = true;
                    self.build_canvas(text);
                    self.status();
                    return true;
                }
                if self
                    .actions
                    .iter()
                    .any(|(id, a)| matches!(a, Action::Connect(_)) && self.hit(*id, *pos))
                {
                    return false;
                }
                let node = self.canvas.as_ref().and_then(|c| {
                    c.cards
                        .iter()
                        .find(|c| self.hit(c.widget, *pos))
                        .map(|c| c.id.clone())
                });
                if let Some(id) = node {
                    if let Err(e) = self.apply_form() {
                        self.notice = e;
                        self.status();
                        return true;
                    }
                    if let Some(node) = self.editor.definition.node(&id) {
                        self.drag = Some(Drag {
                            node: id.clone(),
                            pointer: *pos,
                            origin: node.position,
                            before: self.editor.definition.clone(),
                        });
                    }
                    self.editor.selected = Some(id.clone());
                    self.build_canvas(text);
                    self.build_inspector(text);
                    if let Some(card) = self
                        .canvas
                        .as_ref()
                        .and_then(|c| c.cards.iter().find(|c| c.id == id))
                    {
                        self.tree.set_focus(Some(card.widget));
                    }
                    self.status();
                    return true;
                }
            }
            Event::PointerMove { pos } => {
                if let Some(drag) = &self.drag {
                    let scale = self.canvas_scale();
                    let delta = Point::new(
                        (pos.x - drag.pointer.x) / scale,
                        (pos.y - drag.pointer.y) / scale,
                    );
                    if let Some(node) = self
                        .editor
                        .definition
                        .nodes
                        .iter_mut()
                        .find(|n| n.id == drag.node)
                    {
                        node.position = workflow::model::Point {
                            x: ((drag.origin.x + delta.x) / 8.0).round().clamp(2.0, 1000.0) * 8.0,
                            y: ((drag.origin.y + delta.y) / 8.0).round().clamp(2.0, 1000.0) * 8.0,
                        };
                    }
                    self.build_canvas(text);
                    self.status();
                    return true;
                }
                if self.connecting {
                    return true;
                }
            }
            Event::PointerUp {
                pos,
                button: PointerButton::Primary,
            } => {
                if let Some(drag) = self.drag.take() {
                    self.editor.record(drag.before);
                    self.status();
                    return true;
                }
                if self.connecting {
                    self.connecting = false;
                    if self.on_canvas(*pos)
                        && let Some(to) = self.actions.iter().find_map(|(id, a)| {
                            if self.hit(*id, *pos) {
                                if let Action::Connect(to) = a {
                                    Some(to.clone())
                                } else {
                                    None
                                }
                            } else {
                                None
                            }
                        })
                    {
                        self.do_action(Action::Connect(to), text);
                    }
                    self.status();
                    return true;
                }
            }
            Event::PointerLeave => {
                if let Some(drag) = self.drag.take() {
                    self.editor.record(drag.before);
                    self.status();
                }
                self.connecting = false;
            }
            _ => {}
        }
        false
    }
}

impl Screen for WorkflowScreen {
    /// A changed appearance is drawn on the next [`Screen::prepare`].
    fn set_system_appearance(&mut self, appearance: noa_gpui_core::Appearance) {
        crate::appearance::system(&mut self.tree, appearance);
    }
    fn tree(&self) -> &UiTree {
        &self.tree
    }
    fn tree_mut(&mut self) -> &mut UiTree {
        &mut self.tree
    }
    fn prepare(&mut self, viewport: Size, text: &mut TextStore) -> bool {
        self.viewport = viewport;
        let narrow = viewport.width < narrow_below();
        let appearance = self.tree.theme().appearance;
        if !self.built || self.narrow != narrow {
            self.narrow = narrow;
            self.built = true;
            self.drawn_for = appearance;
            self.build_body(text);
        } else if appearance != self.drawn_for && !self.composing() {
            // Colours fixed for the old appearance are drawn again. The
            // selection, drafts and scroll positions live outside the widgets,
            // and the focused control takes focus back.
            self.drawn_for = appearance;
            if self.evidence_preview.is_some() {
                // Nothing in the reader has a fixed colour; it keeps its place.
                self.status();
            } else {
                self.build_body(text);
            }
        }
        if self.deferred_inspector && !self.text_focused() {
            self.build_inspector(text);
            // The decisions just built are enabled only when they can be taken.
            self.status();
        }
        let mut changed = self.tree.prepare(viewport, text).is_some();
        let refit = header::fit(&mut self.tree, &self.header.band);
        let scrolled = self.follow_pending && self.scroll_to_attention();
        if refit || scrolled {
            changed |= self.tree.prepare(viewport, text).is_some();
        }
        changed
    }
    fn woken(&mut self, text: &mut TextStore) {
        if let Some(view) = self.channel.as_ref().and_then(Channel::poll) {
            self.receive(view, text);
        }
    }
    fn dispatch(&mut self, event: Event, text: &mut TextStore) {
        if let Event::Wheel { pos, .. } = &event
            && self.on_canvas(*pos)
        {
            self.canvas_follow = false;
        }
        if self.pointer(&event, text) {
            return;
        }
        if let Event::KeyDown { key, modifiers } = &event {
            if *key == Key::Escape && !self.text_focused() {
                if self.evidence_preview.is_some() {
                    self.evidence_preview = None;
                    self.build_body(text);
                    return;
                }
                if let Some(drag) = self.drag.take() {
                    self.editor.definition = drag.before;
                }
                self.editor.source = None;
                self.connecting = false;
                if self.confirm_cancel {
                    self.close_confirmation(text);
                }
                self.build_canvas(text);
                self.status();
                return;
            }
            if modifiers.command {
                if *key == Key::Char('s') {
                    self.do_action(Action::Save, text);
                    return;
                }
                if !self.text_focused() && self.tab == Tab::Build && *key == Key::Char('z') {
                    self.do_action(
                        if modifiers.shift {
                            Action::Redo
                        } else {
                            Action::Undo
                        },
                        text,
                    );
                    return;
                }
            }
            if self.tab == Tab::Build && !self.text_focused() {
                let selected = self.tree.focused().and_then(|id| {
                    self.canvas
                        .as_ref()?
                        .cards
                        .iter()
                        .find(|c| c.widget == id)
                        .map(|c| c.id.clone())
                });
                if let Some(id) = selected {
                    let step = if modifiers.shift { 40.0 } else { 8.0 };
                    let delta = match key {
                        Key::ArrowLeft => Some((-step, 0.0)),
                        Key::ArrowRight => Some((step, 0.0)),
                        Key::ArrowUp => Some((0.0, -step)),
                        Key::ArrowDown => Some((0.0, step)),
                        _ => None,
                    };
                    if let Some((x, y)) = delta {
                        self.editor.change(|d| {
                            if let Some(n) = d.nodes.iter_mut().find(|n| n.id == id) {
                                n.position.x = (n.position.x + x).clamp(16.0, 8000.0);
                                n.position.y = (n.position.y + y).clamp(16.0, 8000.0);
                            }
                        });
                        self.build_canvas(text);
                        self.status();
                        return;
                    }
                    if matches!(key, Key::Delete | Key::Backspace) {
                        self.do_action(Action::Delete(id), text);
                        return;
                    }
                }
            }
        }
        self.tree.dispatch(event, text);
        for message in self.tree.take_messages() {
            self.handle(message, text);
        }
    }
    fn handle(&mut self, message: Message, text: &mut TextStore) {
        if let Some(MenuChosen(index)) = message.downcast_ref::<MenuChosen>() {
            if let Some(action) = self
                .menus
                .iter()
                .find(|(id, _)| *id == message.source)
                .and_then(|(_, actions)| actions.get(*index).cloned())
            {
                self.do_action(action, text);
            }
        } else if let Some(SelectionChanged(index)) = message.downcast_ref::<SelectionChanged>()
            && Some(message.source) == self.pane_switch
        {
            if (*index == 1) != self.detail_only {
                self.do_action(Action::Details, text);
            }
        } else if let Some(SelectionChanged(index)) = message.downcast_ref::<SelectionChanged>()
            && Some(message.source) == self.views
        {
            if let Some(tab) = self.view_tabs.get(*index).copied() {
                self.do_action(Action::Tab(tab), text);
            }
        } else if message.downcast_ref::<SelectionChanged>().is_some() {
            if let Some(field) = self
                .fields
                .iter()
                .find(|(id, _)| *id == message.source)
                .map(|(_, f)| f.clone())
            {
                let selected = self
                    .tree
                    .get::<PopUpButton>(message.source)
                    .map_or(0, PopUpButton::selected);
                match field {
                    Field::Provider => {
                        self.form.agent = AgentChoice {
                            provider: AgentChoice::PROVIDERS
                                .get(selected)
                                .unwrap_or(&"auto")
                                .to_string(),
                            model: None,
                            effort: None,
                        };
                        self.form.dirty = true;
                        self.build_inspector(text);
                    }
                    Field::Effort => {
                        self.form.agent.effort = selected
                            .checked_sub(1)
                            .and_then(|i| AgentChoice::efforts(&self.form.agent.provider).get(i))
                            .map(|s| s.to_string());
                        self.form.dirty = true;
                    }
                    _ => {}
                }
                self.status();
            }
        } else if message.downcast_ref::<TextChanged>().is_some() {
            if let Some(field) = self
                .fields
                .iter()
                .find(|(id, _)| *id == message.source)
                .map(|(_, field)| field.clone())
            {
                let value = self
                    .tree
                    .get::<TextField>(message.source)
                    .map(|f| f.text().to_string())
                    .or_else(|| {
                        self.tree
                            .get::<TextArea>(message.source)
                            .map(|f| f.text().to_string())
                    })
                    .unwrap_or_default();
                match field {
                    Field::Model => {
                        self.form.agent.model =
                            (!value.trim().is_empty()).then(|| value.trim().to_owned());
                        self.form.dirty = true;
                    }
                    Field::PresetName => self.preset_name = value,
                    Field::Provider | Field::Effort => {}
                    Field::Objective => self.objective = value,
                    Field::Answer(node_id) => {
                        self.answers.insert(node_id, value);
                    }
                    Field::Title => {
                        self.form.title = value;
                        self.form.dirty = true;
                    }
                    Field::Instruction => {
                        self.form.instruction = value;
                        self.form.dirty = true;
                    }
                    Field::Timeout => {
                        self.form.timeout = value;
                        self.form.dirty = true;
                    }
                    Field::Retries => {
                        self.form.retries = value;
                        self.form.dirty = true;
                    }
                    Field::Name => {
                        self.form.name = value;
                        self.form.dirty = true;
                    }
                    Field::Duration => {
                        self.form.duration = value;
                        self.form.dirty = true;
                    }
                    Field::Parallel => {
                        self.form.parallel = value;
                        self.form.dirty = true;
                    }
                    Field::Repairs => {
                        self.form.repairs = value;
                        self.form.dirty = true;
                    }
                    Field::Cost => {
                        self.form.cost = value;
                        self.form.dirty = true;
                    }
                }
                self.notice.clear();
                self.problem = None;
                self.status();
            }
        } else if message.downcast_ref::<ButtonClicked>().is_some()
            && let Some(action) = self
                .actions
                .iter()
                .find(|(id, _)| *id == message.source)
                .map(|(_, a)| a.clone())
        {
            self.do_action(action, text);
        }
    }
}
