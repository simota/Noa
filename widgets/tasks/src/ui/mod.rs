//! The Tasks screen: a header (title, repository, 新規, 再取得), the
//! alert bands (notice, GitHub failure), the filter line (layout, source,
//! label, text, count, order), the tasks in the chosen layout (the four
//! columns, a list, a timeline or a calendar: [`views`]), the side pane (a
//! task's detail, or a form), and the status bar (the demo, the GitHub
//! listing's age).
//!
//! The screen is source-agnostic: it renders a [`View`] and sends
//! [`Intent`]s to a [`Feed`] (`LiveFeed`, or `DemoFeed` for `--demo`), and
//! learns of their outcome from the next `View`'s `notice`.
//!
//! Keys, while no text field has focus: `v` next layout, `h`/`l` column
//! (the board), `j`/`k` card or row (and the arrows), `[`/`]` month (the
//! calendar), `Enter` detail, `n` 新規, `x` 実行, `d` 完了にする /
//! 再開 (local tasks), `r` 再取得, `/` filter, `o` GitHub で開く, `a`
//! 関連を追加, Escape closes the form, leaves the filter or closes the
//! detail. While a menu
//! (or another overlay) has focus, every key is the menu's.

pub mod auto;
pub mod columns;
pub mod dates;
pub mod detail;
pub mod forms;
mod organizer;
mod planning;
mod relations;
pub mod style;
mod surface;
pub mod task_plan;
pub mod views;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use noa_gpui_core::style::{FlexDirection, Rect as LayoutRect, length};
use noa_gpui_core::widgets::{
    Button, ButtonClicked, Container, ControlSize, Label, MenuChosen, MenuItem, PopUpButton,
    PullDownButton, ScrollView, SegmentMode, SegmentedControl, SelectionChanged, TextArea,
    TextChanged, TextField, TextSubmitted, Tone,
};
use noa_gpui_core::{
    Appearance, Event, Key, Message, Modifiers, Role, Style, Theme, UiTree, WidgetId,
};
use noa_gpui_platform::Screen;
use noa_gpui_scene::Size;
use noa_gpui_text::TextStore;

use tasks::auto_assign::AutoRecord;
use tasks::model::column::{Filter, column, matches};
use tasks::model::types::{
    AgentKind, Column, DONE_DAYS, GitHubView, Isolation, Millis, RunId, RunView, Source, State,
    Task, TaskRef,
};
use tasks::related::Related;
use tasks::task_links::SessionKind;
use tasks::timeline::Status;

use noa_ipc::timeline::Outcome;

use crate::chrome::emphasis::{self, Emphasis};
use crate::chrome::look::Look;
use crate::chrome::text::{self, Text};
use crate::chrome::{alert, header, status};
use columns::Card;
use forms::{Form, FormOutcome};
use style::{DETAIL_WIDTH, GUTTER, gap};
pub use views::Layout;

/// Everything the screen shows, as the feed last saw it.
#[derive(Debug, Clone, PartialEq)]
pub struct View {
    pub repo: PathBuf,
    /// The local tasks; the issues are `github.tasks`.
    pub tasks: Vec<Task>,
    pub runs: Vec<RunView>,
    pub github: GitHubView,
    /// The agents installed (`None` while that is still being asked).
    pub agents: Option<Vec<AgentKind>>,
    /// The outcome of the last intent, or anything else to tell the person.
    pub notice: Option<String>,
    pub now: Millis,
}

/// What the person asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Intent {
    Create {
        title: String,
        body: String,
        labels: Vec<String>,
    },
    /// Manual additions in a plan's project keep that project's grouping.
    CreateInProject {
        title: String,
        body: String,
        labels: Vec<String>,
        project: String,
    },
    /// Other header keys of the file are kept.
    Edit {
        id: String,
        title: String,
        body: String,
        labels: Vec<String>,
    },
    SetState {
        id: String,
        state: State,
    },
    Run {
        task: TaskRef,
        agent: AgentKind,
        isolation: Isolation,
        /// The 「自動で割り当て」 the form was filled from, when its pick
        /// was kept (`docs/specs/auto-assign.md` L1-7).
        auto: Option<AutoRecord>,
    },
    OpenPane(RunId),
    ClosePane(RunId),
    OpenWorktree(RunId),
    OpenUrl(String),
    Refresh,
    LoadDetail(u64),
    /// A linked Review or Verify session, in its own window.
    OpenSession {
        kind: SessionKind,
        session: String,
    },
    /// Open a start form on the exact version displayed, never start agents.
    CheckVersion {
        task: TaskRef,
        kind: SessionKind,
        run: RunId,
        commit: String,
    },
    OpenWorkflow(TaskRef),
    OpenWorkflowRun {
        task: TaskRef,
        run: String,
    },
    /// 関連を追加: what the person typed (a PR's URL or number).
    AddLink {
        task: TaskRef,
        input: String,
    },
    /// 外す: a PR link's id or a session's.
    RemoveLink {
        task: TaskRef,
        id: String,
    },
    /// 共有: the run's result on its board's timeline, with the outcome
    /// the person picked; `None` sends the staged share again (再試行).
    Share {
        run: RunId,
        outcome: Option<Outcome>,
    },
}

/// Where the screen's data comes from.
pub trait Feed {
    /// A new View when anything changed; never blocks.
    fn poll(&mut self) -> Option<View>;
    /// Personal planning state; demos and recording feeds keep it in memory.
    fn workspace_path(&self) -> Option<PathBuf> {
        None
    }
    /// Outcomes come back as View.notice.
    fn act(&mut self, intent: Intent);
    /// Each task's 関連成果, as of the last View `poll` gave (a feed that
    /// links nothing has none).
    fn related(&self) -> Option<&BTreeMap<TaskRef, Related>> {
        None
    }
    /// Where each shared run's Board Timeline post stands, as of the last
    /// View `poll` gave (`None`: this feed cannot share, so no 共有).
    fn timeline(&self) -> Option<&BTreeMap<RunId, Status>> {
        None
    }
    /// What wakes the screen from another thread (a planner's result
    /// arrives on one); without it the result shows at the next wake.
    fn waker(&self) -> Option<Arc<dyn Fn() + Send + Sync>> {
        None
    }
    /// How 「自動で割り当て」 plans instead of running the planner's CLI
    /// ([`auto::Hooks::system`]): the demo, which starts nothing, answers
    /// from its canned data. Asked once, when the screen is made.
    fn planner(&self) -> Option<Box<auto::PlanFn>> {
        None
    }
    /// Demo and tests replace the orchestrator without starting a real CLI.
    fn task_planner(&self) -> Option<Box<task_plan::PlanFn>> {
        None
    }
    fn presence(&self) -> Option<status::Presence> {
        None
    }
    /// The reply confirms a complete plan, keeping its preview available on
    /// failure. Reusing the same batch makes a failed save safe to retry.
    fn create_plan(
        &mut self,
        _batch: tasks::task_plan::Batch,
    ) -> std::sync::mpsc::Receiver<task_plan::SaveResult> {
        let (tx, rx) = std::sync::mpsc::channel();
        let _ = tx.send(Err("この表示では計画を保存できません".into()));
        rx
    }
}

/// The filter line's source choices, in order.
const SOURCES: [(&str, Option<Source>); 4] = [
    ("すべて", None),
    ("ローカル", Some(Source::Local)),
    ("GitHub", Some(Source::GitHub)),
    ("コード", Some(Source::Code)),
];
/// One choice of the compact 絞り込み menu.
#[derive(Debug, Clone, PartialEq, Eq)]
enum FilterChoice {
    Source(Option<Source>),
    Label(Option<String>),
}

/// The source filter's word, as its segment says it.
fn source_word(source: Option<Source>) -> &'static str {
    SOURCES
        .iter()
        .find(|(_, s)| *s == source)
        .map_or("すべて", |(word, _)| word)
}

/// Below this width (at 100 % text, scaled with it) the filter line
/// folds 取得元 and the label filter into one menu.
const COMPACT_BELOW: f32 = 560.0;

/// Below this width the sidebar becomes a menu and the detail takes the
/// window's width.
const NARROW_BELOW: f32 = 1120.0;

/// A board column narrower than this (at 100 % text, scaled with it) does
/// not hold its cards' words (「報告なしで終了」 is the longest state): with
/// the detail beside it, the detail takes the window's width instead.
const COLUMN_MIN: f32 = 125.0;

/// The label filter's first choice.
const ALL_LABELS: &str = "すべてのラベル";
const LABEL_FILTER: &str = "ラベルで絞り込み";
const NOTICE: &str = "お知らせ";
const GITHUB_FAILED: &str = "GitHub の取得に失敗";
const STATUS_SENTENCE: (f32, f32) = (0.0, 360.0);
const DAY_MS: Millis = 86_400_000;

enum SemanticFocus {
    Task(TaskRef),
    Detail(Intent),
    Control(organizer::ControlFocus),
}

pub struct Tasks {
    tree: UiTree,
    feed: Box<dyn Feed>,
    view: View,
    filter: Filter,
    /// The column the selection is in, in [`Column::ALL`] order.
    sel_col: usize,
    selected: Option<TaskRef>,
    /// The selection the current layout does not show (an undated task on
    /// the calendar, an old done one on the board): said in
    /// [`Tasks::selection_note`] and selected again by the first layout
    /// that shows it.
    offscreen: Option<TaskRef>,
    selection_note: WidgetId,
    selection_note_text: WidgetId,
    show_in_list: WidgetId,
    /// The task whose detail the side pane shows.
    detail: Option<TaskRef>,
    /// A `--select` not listed yet, opened once a View lists it; dropped
    /// at the person's first key or press.
    select_later: Option<String>,
    form: Option<Form>,
    /// What the screen itself has to say (a refused 実行), until the next
    /// key or press, or a new notice from the feed.
    own_notice: Option<String>,
    /// A key taken as a shortcut, whose text event is dropped.
    swallow: Option<char>,
    header: header::Header,
    new_button: WidgetId,
    plan_button: WidgetId,
    refresh_button: WidgetId,
    /// その他: the command palette, the sidebar, the keys' help.
    more_menu: WidgetId,
    source: WidgetId,
    source_label: WidgetId,
    label_host: WidgetId,
    /// Where 取得元 and the label filter fold into one 絞り込み menu
    /// while the window is [`Tasks::compact`], and that menu's choices.
    filter_menu_host: WidgetId,
    filter_menu: Option<(WidgetId, Vec<FilterChoice>)>,
    /// The filter line is too narrow for its text at this scale: the
    /// filters are one menu.
    compact: bool,
    label_popup: WidgetId,
    /// The label filter's choices after [`ALL_LABELS`].
    label_choices: Vec<String>,
    text: WidgetId,
    notice_alert: alert::Alert,
    gh_alert: alert::Alert,
    gh_status: WidgetId,
    columns_host: WidgetId,
    side: WidgetId,
    detail_host: WidgetId,
    form_host: WidgetId,
    columns: [WidgetId; 4],
    /// Each column's cards' scroll view, once built: its position is kept
    /// across a rebuild.
    column_scrolls: Option<[WidgetId; 4]>,
    /// The detail's scroll view and whose detail it shows: its position is
    /// kept while the same task's detail is rebuilt.
    detail_scroll: Option<(TaskRef, WidgetId)>,
    cards: Vec<(WidgetId, TaskRef)>,
    detail_actions: Vec<(WidgetId, Intent)>,
    /// The run whose 「エージェントを終了」/「ペインを閉じる」 was pressed once:
    /// the next press on it closes the pane (and is consumed), anything
    /// else disarms it.
    armed_close: Option<RunId>,
    /// Its 「取り消す」, which has the focus once it is armed.
    close_cancel: Option<WidgetId>,
    layout: Layout,
    layout_control: WidgetId,
    /// The calendar's month, from this one.
    month: i32,
    /// The calendar's 前の月 / 今月 / 次の月.
    month_buttons: Option<[WidgetId; 3]>,
    calendar_mode: views::CalendarMode,
    calendar_control: Option<WidgetId>,
    calendar_day: Option<Millis>,
    calendar_days: Vec<(WidgetId, Millis)>,
    /// Whether the calendar lists its open tasks with no due date, and
    /// the button that does.
    calendar_undated: bool,
    undated_button: Option<WidgetId>,
    /// The window's width at the last layout: the timeline spaces its
    /// dates by it ([`views::axis_step`]).
    viewport_width: f32,
    /// What to scroll into view once it is laid out (today's week).
    reveal: Option<WidgetId>,
    /// The list's, timeline's or calendar's scroll view and which it is
    /// (the calendar's month with it): its position is kept across a
    /// rebuild of the same one.
    layout_scroll: Option<((Layout, i32), WidgetId)>,
    /// How 実行's 「自動で割り当て」 starts a planner, and its clock.
    auto_hooks: auto::Hooks,
    task_plan_hooks: task_plan::Hooks,
    planning: planning::Planning,
    narrow: bool,
    narrow_sidebar_open: bool,
    back_button: WidgetId,
    last_related: Option<BTreeMap<TaskRef, Related>>,
    last_timeline: Option<BTreeMap<RunId, Status>>,
    deferred_rebuild: bool,
}

impl Tasks {
    pub fn new(feed: Box<dyn Feed>) -> Tasks {
        let mut auto_hooks = auto::Hooks::system();
        if let Some(plan) = feed.planner() {
            auto_hooks.plan = plan;
        }
        let mut task_plan_hooks = task_plan::Hooks::system();
        if let Some(plan) = feed.task_planner() {
            task_plan_hooks.plan = plan;
        }
        let mut tree = UiTree::new();
        crate::appearance::install(&mut tree, Theme::for_appearance(Appearance::Dark));
        let root = tree.insert(
            None,
            Container::new(Style {
                flex_direction: FlexDirection::Column,
                size: style::full(),
                ..Default::default()
            })
            .background(Role::Background),
        );

        let header = header::header(&mut tree, root, "Tasks");
        let placeholder = header.context;
        let mut action = |label: &str, name: &str| {
            let id = tree.insert(
                Some(header.actions),
                emphasis::button(label, Emphasis::Normal)
                    .control_size(ControlSize::Small)
                    .tooltip(name),
            );
            tree.set_accessible_label(id, name);
            id
        };
        let plan_button = action("Noaに計画を依頼", "Noaに計画を依頼");
        let new_button = action("新規", "新規タスク (C)");
        let refresh_button = action("再取得", "GitHub とローカルのタスクを再取得 (R)");
        let more_menu = tree.insert(Some(header.actions), more_menu(true));
        tree.set_accessible_label(more_menu, MORE_NAME);
        let (notice_alert, _) = alert::alert(&mut tree, root);
        let (gh_alert, _) = alert::alert(&mut tree, root);
        style::hairline(&mut tree, root);

        let filters = style::bar(&mut tree, root, 10.0);
        let layout_control = tree.insert(
            Some(filters),
            SegmentedControl::new(Layout::ALL.map(Layout::label), SegmentMode::SelectOne)
                .control_size(crate::chrome::controls::control_size(ControlSize::Small))
                .with_selected(&[0]),
        );
        tree.set_accessible_label(layout_control, "表示形式 (V)");
        let source_label = tree.insert(Some(filters), Text::Note.label("取得元"));
        let source = tree.insert(
            Some(filters),
            SegmentedControl::new(SOURCES.map(|(label, _)| label), SegmentMode::SelectOne)
                .control_size(crate::chrome::controls::control_size(ControlSize::Small))
                .with_selected(&[0]),
        );
        tree.set_accessible_label(source, "取得元");
        let label_host = tree.insert(Some(filters), Container::new(style::row(0.0)));
        let label_popup = tree.insert(
            Some(label_host),
            PopUpButton::new([ALL_LABELS])
                .control_size(crate::chrome::controls::control_size(ControlSize::Small)),
        );
        tree.set_accessible_label(label_popup, LABEL_FILTER);
        let filter_menu_host = tree.insert(Some(filters), Container::new(style::row(0.0)));
        tree.set_hidden(filter_menu_host, true);
        let text = tree.insert(
            Some(filters),
            TextField::new("タイトル・本文・属性を検索", crate::appearance::font(240.0)),
        );
        tree.set_accessible_label(text, "タスクを検索 (/)");
        let toolbar_host = tree.insert(
            Some(filters),
            Container::new(Style {
                flex_grow: 1.0,
                flex_shrink: 1.0,
                min_size: noa_gpui_core::style::Size {
                    width: length(0.0),
                    height: noa_gpui_core::style::auto(),
                },
                ..style::row(8.0)
            }),
        );
        style::hairline(&mut tree, root);
        let selection_note = style::bar(&mut tree, root, 8.0);
        let selection_note_text = tree.insert(
            Some(selection_note),
            Container::new(Style {
                flex_grow: 1.0,
                flex_shrink: 1.0,
                min_size: noa_gpui_core::style::Size {
                    width: length(0.0),
                    height: noa_gpui_core::style::auto(),
                },
                ..Default::default()
            }),
        );
        let show_in_list = tree.insert(
            Some(selection_note),
            Button::new("リストで表示").control_size(ControlSize::Small),
        );
        tree.set_hidden(selection_note, true);

        let body = tree.insert(
            Some(root),
            Container::new(Style {
                flex_direction: FlexDirection::Row,
                padding: LayoutRect::length(GUTTER),
                gap: gap(GUTTER),
                ..style::fill()
            }),
        );
        let nav_host = tree.insert(
            Some(body),
            Container::new(Style {
                size: noa_gpui_core::style::Size {
                    width: length(crate::appearance::font(180.0)),
                    height: noa_gpui_core::style::percent(1.0),
                },
                flex_shrink: 0.0,
                ..Default::default()
            })
            .background(Role::Surface)
            .radius(8.0),
        );
        let columns_host = tree.insert(
            Some(body),
            Container::new(Style {
                flex_direction: FlexDirection::Row,
                gap: gap(12.0),
                ..style::fill()
            }),
        );
        let side = tree.insert(
            Some(body),
            Container::new(Style {
                flex_direction: FlexDirection::Column,
                flex_shrink: 0.0,
                size: noa_gpui_core::style::Size {
                    width: length(DETAIL_WIDTH),
                    height: noa_gpui_core::style::percent(1.0),
                },
                padding: LayoutRect::length(crate::appearance::space(12.0)),
                gap: gap(8.0),
                ..Default::default()
            })
            .background(Role::Surface)
            .border(1.0, Role::Separator)
            .radius(10.0)
            .clip(true),
        );
        let back_button = tree.insert(
            Some(side),
            Button::new("一覧へ戻る")
                .control_size(ControlSize::Small)
                .tooltip("一覧へ戻る (Esc)"),
        );
        tree.set_accessible_label(back_button, "一覧へ戻る (Esc)");
        let properties_host = tree.insert(
            Some(side),
            Container::new(Style {
                flex_direction: FlexDirection::Column,
                flex_shrink: 0.0,
                gap: gap(6.0),
                ..Default::default()
            }),
        );
        let detail_host = tree.insert(Some(side), Container::new(style::fill()));
        let form_host = tree.insert(Some(side), Container::new(style::fill()));

        let (status, trailing) = status::status_bar(&mut tree, root, STATUS_SENTENCE);
        status::show_status(&mut tree, &status, feed.presence().as_ref(), "");
        tree.insert(
            Some(trailing),
            Text::Note.label("GitHub").weight(text::STRONG),
        );
        let gh_status = tree.insert(Some(trailing), Text::Note.label(""));

        let planning =
            planning::Planning::new(feed.as_ref(), nav_host, properties_host, toolbar_host);
        let mut screen = Tasks {
            tree,
            feed,
            view: View {
                repo: PathBuf::new(),
                tasks: Vec::new(),
                runs: Vec::new(),
                github: GitHubView::default(),
                agents: None,
                notice: None,
                now: 0,
            },
            filter: Filter::default(),
            sel_col: 0,
            selected: None,
            offscreen: None,
            selection_note,
            selection_note_text,
            show_in_list,
            detail: None,
            select_later: None,
            form: None,
            own_notice: None,
            swallow: None,
            header,
            new_button,
            plan_button,
            refresh_button,
            more_menu,
            source,
            source_label,
            label_host,
            filter_menu_host,
            filter_menu: None,
            compact: false,
            label_popup,
            label_choices: Vec::new(),
            text,
            notice_alert,
            gh_alert,
            gh_status,
            columns_host,
            side,
            detail_host,
            form_host,
            columns: [placeholder; 4],
            column_scrolls: None,
            detail_scroll: None,
            cards: Vec::new(),
            detail_actions: Vec::new(),
            armed_close: None,
            close_cancel: None,
            layout: Layout::Board,
            layout_control,
            month: 0,
            month_buttons: None,
            calendar_mode: views::CalendarMode::Both,
            calendar_control: None,
            calendar_day: None,
            calendar_days: Vec::new(),
            calendar_undated: false,
            undated_button: None,
            viewport_width: 1280.0,
            reveal: None,
            layout_scroll: None,
            auto_hooks,
            task_plan_hooks,
            planning,
            narrow: false,
            narrow_sidebar_open: false,
            back_button,
            last_related: None,
            last_timeline: None,
            deferred_rebuild: false,
        };
        // Nothing is laid out yet: any store serves the first build.
        let mut text = TextStore::new(Default::default());
        if let Some(view) = screen.feed.poll() {
            screen.view = view;
        }
        screen.rebuild(&mut text);
        screen
    }

    /// Opens the detail of the task `id` names (`t-…`, or `#N` for an
    /// issue); whether there is one.
    pub fn select(&mut self, id: &str, text: &mut TextStore) -> bool {
        let Some(task) = self.all_tasks().into_iter().find(|t| names(&t.r#ref, id)) else {
            return false;
        };
        let r = task.r#ref.clone();
        self.planning.relation_trail.clear();
        self.filter = Filter::default();
        self.planning.section = "all".into();
        self.planning.checked.clear();
        self.sync_filter_controls();
        self.rebuild(text);
        self.select_ref(&r);
        self.open_detail(r, text);
        true
    }

    /// Shows the tasks in `layout` (`v`, the layout control, `--layout`).
    pub fn set_layout(&mut self, layout: Layout, text: &mut TextStore) {
        self.layout = layout;
        self.mark_preferences_dirty();
        self.persist_preferences();
        let at = Layout::ALL.iter().position(|l| *l == layout).unwrap_or(0);
        self.tree
            .update::<SegmentedControl, _>(self.layout_control, |c, cx| c.set_selected(cx, &[at]));
        self.rebuild(text);
    }

    /// `--select` in the live window: opens task `id`'s detail now, or
    /// once a later View lists it (issues and the first scan arrive after
    /// the window opens).
    pub fn select_when_listed(&mut self, id: &str, text: &mut TextStore) {
        if !self.select(id, text) {
            self.select_later = Some(id.to_owned());
        }
    }

    // ------------------------------------------------------------ the view

    fn all_tasks(&self) -> Vec<&Task> {
        all_tasks(&self.view)
    }

    fn last_run(&self, r: &TaskRef) -> Option<&RunView> {
        last_run(&self.view, r)
    }

    fn column_refs(&self) -> [Vec<TaskRef>; 4] {
        self.planning_lists()
            .map(|list| list.iter().map(|c| c.task.r#ref.clone()).collect())
    }

    fn task(&self, r: &TaskRef) -> Option<&Task> {
        self.all_tasks().into_iter().find(|t| &t.r#ref == r)
    }

    fn selected_task(&self) -> Option<&Task> {
        self.selected.as_ref().and_then(|r| self.task(r))
    }

    // ------------------------------------------------------------ building

    /// `text` must be the store the tree was laid out with: removed widgets
    /// release their text layouts in it.
    fn rebuild(&mut self, text: &mut TextStore) {
        let focused = self.remember_focus();
        self.last_related = self.feed.related().cloned();
        self.last_timeline = self.feed.timeline().cloned();
        self.keep_selection();
        self.show_notice();
        let repo = self.view.repo.display().to_string();
        header::set_context(&mut self.tree, &self.header, &repo);
        let (status, failure) = github_header(&self.view.github, self.view.now);
        self.tree
            .update::<Label, _>(self.gh_status, |l, cx| l.set_text(cx, status));
        let failed = (!failure.is_empty())
            .then(|| (Look::new(Tone::Critical, GITHUB_FAILED), failure.as_str()));
        alert::show_alert(&mut self.tree, &self.gh_alert, failed);
        self.rebuild_labels(text);
        self.rebuild_filter_menu(text);

        if self.layout != Layout::Board {
            self.rebuild_layout(text);
            self.show_selection_note(text);
            self.rebuild_planning(text);
            self.rebuild_detail(text);
            self.restore_focus(focused);
            return;
        }
        self.month_buttons = None;
        self.calendar_control = None;
        self.calendar_days.clear();
        self.planning.row_controls = organizer::Controls::default();
        // A rebuild (a new View each minute, a key) keeps where the reader
        // was in each column.
        let kept = self
            .column_scrolls
            .map(|ids| ids.map(|id| scroll_position(&self.tree, id)));
        clear(&mut self.tree, self.columns_host, text);
        let view = self.view.clone();
        let refs = self.column_refs();
        let tasks: std::collections::BTreeMap<_, _> = all_tasks(&view)
            .into_iter()
            .map(|task| (task.r#ref.clone(), task))
            .collect();
        let lists: [Vec<Card<'_>>; 4] = refs.map(|refs| {
            refs.into_iter()
                .filter_map(|r| {
                    tasks.get(&r).copied().map(|task| Card {
                        task,
                        last: last_run(&view, &r),
                    })
                })
                .collect()
        });
        let older_done =
            self.planning_cards(false).len() - lists.iter().map(Vec::len).sum::<usize>();
        let built = columns::build(
            &mut self.tree,
            self.columns_host,
            &lists,
            self.selected.as_ref(),
            older_done,
            self.view.now,
        );
        self.columns = built.columns;
        self.cards = built.cards;
        if let Some(kept) = kept {
            for (id, at) in built.scrolls.into_iter().zip(kept) {
                set_scroll_position(&mut self.tree, id, at);
            }
        }
        self.column_scrolls = Some(built.scrolls);
        self.show_selection_note(text);
        self.rebuild_planning(text);
        self.rebuild_detail(text);
        self.restore_focus(focused);
    }

    /// The list, timeline or calendar in place of the columns.
    fn rebuild_layout(&mut self, text: &mut TextStore) {
        self.planning.row_controls = organizer::Controls::default();
        let which = (self.layout, self.month);
        let kept = self
            .layout_scroll
            .take()
            .filter(|(w, _)| *w == which)
            .map(|(_, id)| scroll_position(&self.tree, id));
        clear(&mut self.tree, self.columns_host, text);
        let pane = self.tree.insert(
            Some(self.columns_host),
            Container::new(Style {
                flex_direction: FlexDirection::Column,
                gap: gap(8.0),
                ..style::fill()
            }),
        );
        let view = self.view.clone();
        let refs: Vec<_> = self
            .planning_cards(false)
            .into_iter()
            .map(|c| c.task.r#ref.clone())
            .collect();
        let tasks: std::collections::BTreeMap<_, _> = all_tasks(&view)
            .into_iter()
            .map(|task| (task.r#ref.clone(), task))
            .collect();
        let cards: Vec<_> = refs
            .iter()
            .filter_map(|r| {
                tasks.get(r).copied().map(|task| Card {
                    task,
                    last: last_run(&view, r),
                })
            })
            .collect();
        let now = self.view.now;
        let step = self.timeline_step();
        let built = match self.layout {
            Layout::List => {
                let graph = tasks::readiness::TaskGraph::new(
                    all_tasks(&view),
                    &view.runs,
                    self.planning.workspace.data(),
                );
                let rows: Vec<_> = cards
                    .iter()
                    .map(|c| organizer::Row {
                        task: c.task,
                        last: c.last,
                        meta: self.planning.workspace.meta(&c.task.r#ref),
                        ready: graph.is_ready(c.task),
                        unresolved: graph.blockers(&c.task.r#ref).len(),
                    })
                    .collect();
                let stacked =
                    self.detail.is_some() || self.form.is_some() || self.planning.form_open();
                let built = organizer::list(
                    &mut self.tree,
                    pane,
                    &rows,
                    (
                        self.selected.as_ref().or(self.offscreen.as_ref()),
                        &self.planning.checked,
                    ),
                    stacked,
                    now,
                );
                self.planning.row_controls = built.controls;
                views::Built {
                    scroll: built.scroll,
                    rows: built.rows,
                    months: None,
                    calendar_mode: None,
                    days: Vec::new(),
                    undated: None,
                    today: None,
                }
            }
            Layout::Timeline => views::timeline(
                &mut self.tree,
                pane,
                &cards,
                &self.view.runs,
                self.selected.as_ref().or(self.offscreen.as_ref()),
                (now, step),
            ),
            Layout::Calendar | Layout::Board => {
                let tasks: Vec<&Task> = cards.iter().map(|c| c.task).collect();
                views::calendar(
                    &mut self.tree,
                    pane,
                    &tasks,
                    &self.view.runs,
                    &self.planning.workspace,
                    views::Shown {
                        month: self.month,
                        now,
                        mode: self.calendar_mode,
                        expanded: self.calendar_day,
                        undated_open: self.calendar_undated,
                        selected: self.selected.as_ref().or(self.offscreen.as_ref()),
                    },
                )
            }
        };
        self.undated_button = built.undated;
        // A month shown afresh opens on today's week (also when it is
        // built again before its first layout).
        if kept.is_none() || self.reveal.is_some() {
            self.reveal = built.today;
        }
        if let Some(at) = kept {
            set_scroll_position(&mut self.tree, built.scroll, at);
        }
        self.layout_scroll = Some((which, built.scroll));
        self.month_buttons = built.months;
        self.calendar_control = built.calendar_mode;
        self.calendar_days = built.days;
        self.columns = [pane; 4];
        self.column_scrolls = None;
        self.cards = built.rows;
        self.place_selection();
    }

    /// A task this layout does not show (the timeline's and the calendar's
    /// are dated, the board leaves old done ones to the list) is not what
    /// a shortcut acts on: it is kept aside and said, and selected again
    /// once a layout shows it.
    fn place_selection(&mut self) {
        if let Some(r) = self.selected.clone().filter(|r| !self.shows(r)) {
            self.selected = None;
            self.offscreen = Some(r);
        }
        if self.selected.is_some() {
            self.offscreen = None;
        }
        if let Some(r) = self.offscreen.clone() {
            if self.shows(&r) {
                self.offscreen = None;
                self.selected = Some(r);
            } else if self.task(&r).is_none() {
                self.offscreen = None;
            }
        }
    }

    /// The line under the filters that says which selected task this
    /// layout leaves out, with the way to it.
    fn show_selection_note(&mut self, text: &mut TextStore) {
        clear(&mut self.tree, self.selection_note_text, text);
        let task = self
            .offscreen
            .as_ref()
            .and_then(|r| self.task(r))
            .map(|t| (t.r#ref.badge(), t.title.clone()));
        if let Some((id, title)) = &task {
            let sentence = format!("選択中の {id}「{title}」はこの表示にありません");
            self.tree.insert(
                Some(self.selection_note_text),
                Text::Note
                    .label(sentence.clone())
                    .truncation(noa_gpui_core::widgets::Truncation::Tail),
            );
            self.tree
                .set_accessible_label(self.show_in_list, format!("{id}「{title}」をリストで表示"));
        }
        self.tree
            .set_hidden(self.show_in_list, self.layout == Layout::List);
        self.tree.set_hidden(self.selection_note, task.is_none());
    }

    /// How many days apart the timeline names its dates in this window:
    /// its track is what the label column, the sidebar and the detail
    /// leave of the window.
    fn timeline_step(&self) -> usize {
        let mut width = self.viewport_width - 2.0 * GUTTER - 20.0;
        if !self.tree.is_hidden(self.planning.nav_host) && !self.narrow {
            width -= crate::appearance::font(180.0) + GUTTER;
        }
        if !self.tree.is_hidden(self.side) && !self.narrow {
            width -= DETAIL_WIDTH + GUTTER;
        }
        let label = (width * 0.34).min(crate::appearance::font(240.0));
        views::axis_step(width - label - 8.0)
    }

    /// Whether the board's columns, beside the open detail in a window
    /// `width` wide, are narrower than their cards' words need
    /// ([`COLUMN_MIN`]).
    fn squeezed(&self, width: f32) -> bool {
        let detail = self.detail.as_ref().is_some_and(|r| self.task(r).is_some())
            || self.form.is_some()
            || self.planning.form_open();
        if self.layout != Layout::Board || !detail {
            return false;
        }
        let space = crate::appearance::space;
        let mut columns = width - 2.0 * GUTTER - DETAIL_WIDTH - space(GUTTER);
        if !self.planning.sidebar_hidden {
            columns -= crate::appearance::font(180.0) + space(GUTTER);
        }
        let column = (columns - 3.0 * space(12.0)) / Column::ALL.len() as f32;
        column < crate::appearance::font(COLUMN_MIN)
    }

    /// The screen's own notice, else the feed's.
    fn show_notice(&mut self) {
        let notice = self
            .own_notice
            .clone()
            .or_else(|| self.view.notice.clone())
            .or_else(|| self.planning.notice.clone())
            .unwrap_or_default();
        let shown =
            (!notice.is_empty()).then(|| (Look::new(Tone::Neutral, NOTICE), notice.as_str()));
        alert::show_alert(&mut self.tree, &self.notice_alert, shown);
    }

    /// The label filter's choices, from the tasks' labels; rebuilt only
    /// when they changed.
    fn rebuild_labels(&mut self, text: &mut TextStore) {
        let labels: BTreeSet<String> = self
            .all_tasks()
            .iter()
            .flat_map(|t| t.labels.iter().cloned())
            .chain(self.filter.label.clone())
            .collect();
        let labels: Vec<String> = labels.into_iter().collect();
        if labels == self.label_choices {
            let at = self
                .filter
                .label
                .as_ref()
                .and_then(|label| labels.iter().position(|value| value == label))
                .map_or(0, |i| i + 1);
            self.tree
                .update::<PopUpButton, _>(self.label_popup, |control, cx| {
                    control.set_selected(cx, at)
                });
            return;
        }
        let at = self
            .filter
            .label
            .as_ref()
            .and_then(|l| labels.iter().position(|c| c == l))
            .map_or(0, |i| i + 1);
        clear(&mut self.tree, self.label_host, text);
        self.label_popup = self.tree.insert(
            Some(self.label_host),
            PopUpButton::new(std::iter::once(ALL_LABELS.to_owned()).chain(labels.iter().cloned()))
                .control_size(crate::chrome::controls::control_size(ControlSize::Small))
                .selected_index(at),
        );
        self.tree
            .set_accessible_label(self.label_popup, LABEL_FILTER);
        self.label_choices = labels;
    }

    /// In a compact window: 取得元 and the label filter as one menu whose
    /// title says what is filtered; else the segmented control and the
    /// label menu.
    fn rebuild_filter_menu(&mut self, text: &mut TextStore) {
        for id in [self.source_label, self.source, self.label_host] {
            self.tree.set_hidden(id, self.compact);
        }
        self.tree.set_hidden(self.filter_menu_host, !self.compact);
        let focused = self
            .filter_menu
            .as_ref()
            .is_some_and(|(id, _)| self.tree.focused() == Some(*id));
        clear(&mut self.tree, self.filter_menu_host, text);
        self.filter_menu = None;
        if !self.compact {
            return;
        }
        let mut choices: Vec<FilterChoice> = SOURCES
            .iter()
            .map(|(_, source)| FilterChoice::Source(*source))
            .collect();
        choices.push(FilterChoice::Label(None));
        choices.extend(
            self.label_choices
                .iter()
                .map(|label| FilterChoice::Label(Some(label.clone()))),
        );
        let items = choices
            .iter()
            .map(|choice| {
                let (label, on) = match choice {
                    FilterChoice::Source(source) => (
                        format!("取得元: {}", source_word(*source)),
                        self.filter.source == *source,
                    ),
                    FilterChoice::Label(label) => (
                        format!("ラベル: {}", label.as_deref().unwrap_or(ALL_LABELS)),
                        self.filter.label == *label,
                    ),
                };
                MenuItem::new(label).checked(on)
            })
            .collect();
        let active: Vec<String> = self
            .filter
            .source
            .map(|s| source_word(Some(s)).to_owned())
            .into_iter()
            .chain(self.filter.label.clone())
            .collect();
        let title = if active.is_empty() {
            "絞り込み".to_owned()
        } else {
            format!("絞り込み: {}", active.join(" · "))
        };
        let menu = self.tree.insert(
            Some(self.filter_menu_host),
            PullDownButton::new(&title, items)
                .control_size(crate::chrome::controls::control_size(ControlSize::Small)),
        );
        self.tree
            .set_accessible_label(menu, format!("取得元とラベルで{title}"));
        if focused {
            self.tree.set_focus(Some(menu));
        }
        self.filter_menu = Some((menu, choices));
    }

    /// A choice of the compact 絞り込み menu, as the segment or the label
    /// menu would make it.
    fn choose_filter(&mut self, choice: FilterChoice, text: &mut TextStore) {
        match choice {
            FilterChoice::Source(source) => self.filter.source = source,
            FilterChoice::Label(label) => self.filter.label = label,
        }
        self.sync_filter_controls();
        self.mark_preferences_dirty();
        self.rebuild(text);
    }

    fn rebuild_detail(&mut self, text: &mut TextStore) {
        self.rebuild_properties(text);
        // The same task's detail rebuilt keeps its position; another's starts
        // at the top.
        let kept = self
            .detail_scroll
            .take()
            .filter(|(r, _)| self.detail.as_ref() == Some(r))
            .map(|(_, id)| scroll_position(&self.tree, id));
        clear(&mut self.tree, self.detail_host, text);
        self.detail_actions.clear();
        self.close_cancel = None;
        self.planning.relation_controls = organizer::Controls::default();
        let shown = self.form.is_none()
            && !self.planning.form_open()
            && self.detail.as_ref().is_some_and(|r| self.task(r).is_some());
        if shown && let Some(r) = self.detail.clone() {
            let task = self.task(&r).cloned();
            if let Some(task) = task {
                let relationships = relations::Summary::new(&self.task_graph(), &task);
                let mut runs: Vec<&RunView> =
                    self.view.runs.iter().filter(|v| v.run.task == r).collect();
                runs.sort_by(|a, b| b.run.started.cmp(&a.run.started));
                // Armed only while its run can still be closed from here.
                if self.armed_close.as_ref().is_some_and(|armed| {
                    !runs
                        .iter()
                        .any(|v| &v.run.run == armed && v.run.closed.is_none())
                }) {
                    self.armed_close = None;
                }
                let loaded = match &r {
                    TaskRef::GitHub { number, .. } => self.view.github.details.get(number),
                    TaskRef::Local(_) | TaskRef::Code { .. } => None,
                };
                let related = self.feed.related().and_then(|all| all.get(&r));
                let built = detail::insert(
                    &mut self.tree,
                    self.detail_host,
                    &task,
                    (&runs, self.feed.timeline(), self.armed_close.as_ref()),
                    loaded,
                    detail::DetailLinks {
                        artifacts: related,
                        tasks: &relationships,
                    },
                    self.view.now,
                );
                self.detail_actions = built.actions;
                self.planning.relation_controls = built.relations;
                self.close_cancel = built.cancel_close;
                if let Some(&scroll) = self.tree.children(self.detail_host).first() {
                    if let Some(at) = kept {
                        set_scroll_position(&mut self.tree, scroll, at);
                    }
                    self.detail_scroll = Some((r, scroll));
                }
            }
        }
        self.tree.set_hidden(self.detail_host, !shown);
        self.tree.set_hidden(
            self.form_host,
            self.form.is_none() && !self.planning.form_open(),
        );
        self.tree.set_hidden(
            self.side,
            !shown && self.form.is_none() && !self.planning.form_open(),
        );
        self.apply_responsive();
    }

    /// Keeps the selection on a card that is shown: the same task when it
    /// still is, else the first card of the selected column.
    fn keep_selection(&mut self) {
        // After returning to a task that left the view, wait for an explicit
        // selection. A later refresh or shortcut must not select a substitute.
        if self.selected.is_some() {
            self.planning.preserve_empty_selection = false;
        } else if self.planning.preserve_empty_selection {
            return;
        }
        // The list, timeline and calendar keep a selection only while one
        // of their rows shows it: checked once their rows are built.
        if self.layout != Layout::Board {
            return;
        }
        let lists = self.column_refs();
        let column_of = |r: &TaskRef| lists.iter().position(|l| l.contains(r));
        if let Some(r) = self.selected.take().or_else(|| self.offscreen.take()) {
            match column_of(&r) {
                Some(col) => {
                    self.sel_col = col;
                    self.selected = Some(r);
                }
                None if self.task(&r).is_some() => self.offscreen = Some(r),
                None => {}
            }
        }
        if self.selected.is_none() && self.offscreen.is_none() {
            self.selected = lists[self.sel_col].first().cloned();
        }
    }

    fn select_ref(&mut self, r: &TaskRef) {
        if self.layout != Layout::Board {
            if self.shows(r) {
                self.selected = Some(r.clone());
            }
            return;
        }
        if let Some(col) = self.column_refs().iter().position(|l| l.contains(r)) {
            self.sel_col = col;
            self.selected = Some(r.clone());
        }
    }

    /// Puts the focus back on task `r`'s row or card, where a closed
    /// detail was opened from.
    fn focus_row(&mut self, r: &TaskRef) {
        if let Some((id, _)) = self.cards.iter().find(|(_, x)| x == r) {
            self.tree.set_focus(Some(*id));
        }
    }

    /// Whether a row or card on screen shows task `r`.
    fn shows(&self, r: &TaskRef) -> bool {
        self.cards.iter().any(|(_, x)| x == r)
    }

    // ------------------------------------------------------------ actions

    fn act(&mut self, intent: Intent) {
        let intent = match (intent, self.planning.section.strip_prefix("project:")) {
            (
                Intent::Create {
                    title,
                    body,
                    labels,
                },
                Some(project),
            ) => Intent::CreateInProject {
                title,
                body,
                labels,
                project: project.to_owned(),
            },
            (intent, _) => intent,
        };
        self.record_source_change(&intent);
        self.feed.act(intent);
    }

    /// Loads an issue's detail unless it is loaded: a failed load is tried
    /// again.
    fn open_detail(&mut self, r: TaskRef, text: &mut TextStore) {
        self.narrow_sidebar_open = false;
        self.armed_close = None;
        if let TaskRef::GitHub { number, .. } = &r
            && !matches!(self.view.github.details.get(number), Some(Ok(_)))
        {
            self.act(Intent::LoadDetail(*number));
        }
        self.detail = Some(r);
        self.rebuild(text);
        if self.narrow {
            self.tree.set_focus(Some(self.back_button));
        }
    }

    fn open_form(&mut self, mut form: Form, text: &mut TextStore) {
        if self.form.as_ref().is_some_and(|form| !form.can_close()) {
            return;
        }
        self.narrow_sidebar_open = false;
        if self.planning.form_open() {
            self.close_planning_form(text);
        }
        clear(&mut self.tree, self.form_host, text);
        form.insert(&mut self.tree, self.form_host);
        self.form = Some(form);
        self.rebuild_detail(text);
    }

    fn close_form(&mut self, text: &mut TextStore) {
        if self.form.as_ref().is_some_and(|form| !form.can_close()) {
            return;
        }
        self.form = None;
        clear(&mut self.tree, self.form_host, text);
        self.rebuild_detail(text);
    }

    fn open_task_plan(&mut self, text: &mut TextStore) {
        match &self.view.agents {
            Some(agents) => self.open_form(Form::task_plan(agents), text),
            None => {
                self.own_notice = Some(
                    "計画に使えるエージェントを確認しています。少し待ってから開いてください".into(),
                );
                self.show_notice();
            }
        }
    }

    fn finish_task_plan(&mut self, saved: task_plan::SavedPlan, text: &mut TextStore) {
        self.close_form(text);
        let tasks = saved.tasks;
        let reloaded = if self.feed.workspace_path().is_none() {
            tasks::task_plan::apply_metadata(&mut self.planning.workspace, &saved.batch, &tasks)
        } else {
            self.planning.workspace.reload()
        };
        self.filter = Filter::default();
        self.planning.section = if reloaded.is_ok() {
            format!("project:{}", saved.batch.plan.project)
        } else {
            "all".into()
        };
        self.planning.checked.clear();
        self.planning.sort = tasks::workspace::Sort::Manual;
        self.detail = None;
        self.sync_filter_controls();
        self.set_layout(Layout::List, text);
        if let Some(task) = tasks.first() {
            self.select_ref(task);
        }
        self.own_notice = Some(match reloaded {
            Ok(_) => format!(
                "{} 工程を作成しました。各工程の編集・追加ができます",
                tasks.len()
            ),
            Err(error) => format!(
                "{} 工程を作成しました。計画属性を再取得できません: {error}",
                tasks.len()
            ),
        });
        self.rebuild(text);
    }

    /// 実行 on the selected task: the form, unless it is running or no
    /// agent is known.
    fn run_form(&mut self, task: &Task, text: &mut TextStore) {
        if let Some(why) = self.blocked_reason(&task.r#ref) {
            self.own_notice = Some(why);
            self.show_notice();
            return;
        }
        // The rule the detail's 実行 button and the run itself follow.
        if let Err(why) = tasks::runs::may_start(task, self.last_run(&task.r#ref)) {
            self.own_notice = Some(why);
            self.rebuild(text);
            return;
        }
        match self.view.agents.clone() {
            None => {
                self.own_notice = Some("インストール済みのエージェントを確認しています".to_owned());
                self.rebuild(text);
            }
            Some(agents) if agents.is_empty() => {
                self.own_notice = Some("起動できるエージェントが見つかりません".to_owned());
                self.rebuild(text);
            }
            Some(agents) => self.open_form(Form::run(task, &agents), text),
        }
    }

    /// A shortcut; whether it was one.
    fn press(&mut self, key: &Key, text: &mut TextStore) -> bool {
        if self.planning_key(key, text) {
            return true;
        }
        if self.layout != Layout::Board
            && let Some(taken) = self.press_in_layout(key, text)
        {
            return taken;
        }
        let lists = self.column_refs();
        let at = self
            .selected
            .as_ref()
            .and_then(|r| lists[self.sel_col].iter().position(|x| x == r));
        let taken = match key {
            Key::Char('v') => {
                self.set_layout(self.layout.next(), text);
                return true;
            }
            Key::Char('h') | Key::ArrowLeft => {
                self.move_column(-1, at, &lists);
                true
            }
            Key::Char('l') | Key::ArrowRight => {
                self.move_column(1, at, &lists);
                true
            }
            Key::Char('j') | Key::ArrowDown => {
                let list = &lists[self.sel_col];
                if let Some(next) = at
                    .map_or(Some(0), |i| Some(i + 1))
                    .filter(|i| *i < list.len())
                {
                    self.selected = Some(list[next].clone());
                }
                true
            }
            Key::Char('k') | Key::ArrowUp => {
                let list = &lists[self.sel_col];
                if let Some(i) = at.and_then(|i| i.checked_sub(1)) {
                    self.selected = Some(list[i].clone());
                }
                true
            }
            Key::Enter => match self.selected.clone() {
                Some(r) => {
                    self.open_detail(r, text);
                    true
                }
                None => false,
            },
            Key::Char('n') => {
                self.open_form(Form::new_task(), text);
                true
            }
            Key::Char('x') => {
                if let Some(task) = self.selected_task().cloned() {
                    self.run_form(&task, text);
                }
                true
            }
            Key::Char('d') => {
                if let Some(Task {
                    r#ref: TaskRef::Local(id),
                    state,
                    ..
                }) = self.selected_task()
                {
                    let state = match state {
                        State::Open => State::Closed,
                        State::Closed => State::Open,
                    };
                    let id = id.clone();
                    self.act(Intent::SetState { id, state });
                }
                true
            }
            Key::Char('r') => {
                self.act(Intent::Refresh);
                true
            }
            Key::Char('a') => {
                if let Some(task) = self.selected.clone() {
                    self.open_form(Form::add_link(task), text);
                }
                true
            }
            Key::Char('/') => {
                self.tree.set_focus(Some(self.text));
                true
            }
            Key::Char('o') => {
                if let Some(Task {
                    r#ref: TaskRef::GitHub { .. },
                    url: Some(url),
                    ..
                }) = self.selected_task()
                {
                    let url = url.clone();
                    self.act(Intent::OpenUrl(url));
                }
                true
            }
            _ => false,
        };
        if taken {
            self.rebuild(text);
            // Moving the selection brings its card into view: focusing it
            // makes its column scroll to it (a card's focus leaves keys
            // shortcuts).
            let moved = matches!(
                key,
                Key::Char('h' | 'j' | 'k' | 'l')
                    | Key::ArrowLeft
                    | Key::ArrowRight
                    | Key::ArrowUp
                    | Key::ArrowDown
            );
            if moved
                && let Some(card) = self
                    .selected
                    .as_ref()
                    .and_then(|r| self.cards.iter().find(|(_, x)| x == r).map(|(id, _)| *id))
            {
                self.tree.set_focus(Some(card));
            }
        }
        taken
    }

    /// The keys the list, timeline and calendar take their own way:
    /// `j`/`k` along what is shown, top to bottom; `h`/`l` nothing; `[`/`]`
    /// the calendar's month. `None`: as on the board.
    fn press_in_layout(&mut self, key: &Key, text: &mut TextStore) -> Option<bool> {
        let order: Vec<TaskRef> = {
            let mut seen = BTreeSet::new();
            self.cards
                .iter()
                .filter(|(_, r)| seen.insert(r.clone()))
                .map(|(_, r)| r.clone())
                .collect()
        };
        let at = self
            .selected
            .as_ref()
            .and_then(|r| order.iter().position(|x| x == r));
        let step = match key {
            Key::Char('j') | Key::ArrowDown => 1,
            Key::Char('k') | Key::ArrowUp => -1,
            Key::Char('h' | 'l') | Key::ArrowLeft | Key::ArrowRight => return Some(true),
            Key::Char('[') | Key::Char(']') if self.layout == Layout::Calendar => {
                self.month += if *key == Key::Char('[') { -1 } else { 1 };
                self.rebuild(text);
                return Some(true);
            }
            _ => return None,
        };
        let next = match at {
            None if step > 0 => Some(0),
            None => None,
            Some(i) => i.checked_add_signed(step),
        }
        .filter(|i| *i < order.len());
        if let Some(next) = next {
            self.selected = Some(order[next].clone());
        }
        self.rebuild(text);
        if let Some(row) = self
            .selected
            .as_ref()
            .and_then(|r| self.cards.iter().find(|(_, x)| x == r).map(|(id, _)| *id))
        {
            self.tree.set_focus(Some(row));
        }
        Some(true)
    }

    fn move_column(&mut self, by: isize, at: Option<usize>, lists: &[Vec<TaskRef>; 4]) {
        let col = self
            .sel_col
            .saturating_add_signed(by)
            .min(Column::ALL.len() - 1);
        self.sel_col = col;
        let list = &lists[col];
        self.selected = if list.is_empty() {
            None
        } else {
            Some(list[at.unwrap_or(0).min(list.len() - 1)].clone())
        };
    }

    /// Escape: closes the form, else leaves the filter, else closes the
    /// detail.
    fn escape(&mut self, text: &mut TextStore) -> bool {
        if self.cancel_close(text) {
            return true;
        }
        if self.planning.form_open() {
            self.close_planning_form(text);
            return true;
        }
        if self.form.is_some() {
            self.close_form(text);
        } else if self.tree.focused() == Some(self.text) {
            self.tree.set_focus(None);
        } else if self.detail.is_some() && !self.planning.relation_trail.is_empty() {
            self.back_to_related_task(text);
        } else if let Some(closed) = self.detail.take() {
            self.rebuild(text);
            self.focus_row(&closed);
        } else {
            return false;
        }
        true
    }

    /// Whether keys go to a text input: one has focus, or a form is open.
    fn typing(&self) -> bool {
        self.form.is_some()
            || self.planning.form_open()
            || self.tree.focused().is_some_and(|id| {
                self.tree.get::<TextField>(id).is_some() || self.tree.get::<TextArea>(id).is_some()
            })
    }

    /// Whether the focus is in an overlay (an open menu takes it): its keys,
    /// Escape included, are the overlay's.
    fn in_overlay(&self) -> bool {
        self.tree.focused().is_some_and(|focus| {
            let overlays: Vec<WidgetId> = self.tree.overlays().collect();
            self.tree.ancestors(focus).any(|id| overlays.contains(&id))
        })
    }
}

/// The local tasks, then the issues (a ref listed twice once).
fn all_tasks(view: &View) -> Vec<&Task> {
    let mut seen = BTreeSet::new();
    view.tasks
        .iter()
        .chain(&view.github.tasks)
        .filter(|t| seen.insert(&t.r#ref))
        .collect()
}

/// The last run started on `r`.
fn last_run<'a>(view: &'a View, r: &TaskRef) -> Option<&'a RunView> {
    view.runs
        .iter()
        .filter(|v| &v.run.task == r)
        .max_by_key(|v| v.run.started)
}

/// Whether `id` (`t-…`, `#N`, a marker's `path`, or `code:<key>:<path>`:
/// the key holds no `:`, so the first one after `code:` ends it) names `r`.
fn names(r: &TaskRef, id: &str) -> bool {
    match r {
        TaskRef::Local(local) => local == id,
        TaskRef::Code { path, key } => match id
            .strip_prefix("code:")
            .and_then(|rest| rest.split_once(':'))
        {
            Some((k, p)) => k == key && p == path,
            None => path == id,
        },
        TaskRef::GitHub { number, .. } => id
            .strip_prefix('#')
            .is_some_and(|n| n.parse() == Ok(*number)),
    }
}

/// The GitHub header's status (`owner/name · n 分前の取得`, `取得中`) and
/// the last refresh's failure (empty when none).
fn github_header(gh: &GitHubView, now: Millis) -> (String, String) {
    let mut parts: Vec<String> = gh.repo.iter().cloned().collect();
    if gh.refreshing {
        parts.push("取得中".to_owned());
    } else if let Some(fetched) = gh.fetched {
        parts.push(format!(
            "{} 分前の取得",
            now.saturating_sub(fetched) / 60_000
        ));
    }
    let status = if parts.is_empty() {
        "未取得".to_owned()
    } else {
        parts.join(" · ")
    };
    let failure = gh.failure.as_ref().map(|f| f.reason()).unwrap_or_default();
    (status, failure)
}

fn clear(tree: &mut UiTree, parent: WidgetId, text: &mut TextStore) {
    for child in tree.children(parent).to_vec() {
        tree.remove(child, text);
    }
}

impl Screen for Tasks {
    fn set_system_appearance(&mut self, appearance: noa_gpui_core::Appearance) {
        let before = self.tree.theme().appearance;
        crate::appearance::system(&mut self.tree, appearance);
        // State inks (the calendar's marks, the timeline's bars) are made
        // for a theme: drawn again for the new one.
        if self.tree.theme().appearance != before {
            self.deferred_rebuild = true;
        }
    }

    fn tree(&self) -> &UiTree {
        &self.tree
    }

    fn tree_mut(&mut self) -> &mut UiTree {
        &mut self.tree
    }

    fn prepare(&mut self, viewport: Size, text: &mut TextStore) -> bool {
        let step = self.timeline_step();
        self.viewport_width = viewport.width;
        if self.layout == Layout::Timeline && self.timeline_step() != step {
            self.deferred_rebuild = true;
        }
        let compact = viewport.width < crate::appearance::font(COMPACT_BELOW);
        if compact != self.compact {
            self.compact = compact;
            self.deferred_rebuild = true;
        }
        let narrow = viewport.width < NARROW_BELOW || self.squeezed(viewport.width);
        let to_narrow = narrow && !self.narrow;
        let on_card = self
            .tree
            .focused()
            .is_some_and(|id| self.cards.iter().any(|(card, _)| *card == id));
        if narrow != self.narrow {
            self.narrow = narrow;
            self.narrow_sidebar_open = false;
            self.apply_responsive();
            self.show_more_menu(text);
            self.deferred_rebuild = true;
        }
        if self.deferred_rebuild && !self.in_overlay() {
            self.deferred_rebuild = false;
            self.rebuild(text);
        }
        // The columns gave way to the detail: the focus leaves their
        // hidden card for the detail's 一覧へ戻る.
        if to_narrow && on_card && self.tree.is_hidden(self.columns_host) {
            self.tree.set_focus(Some(self.back_button));
        }
        let mut laid = self.tree.prepare(viewport, text).is_some();
        if header::fit(&mut self.tree, &self.header) {
            laid |= self.tree.prepare(viewport, text).is_some();
        }
        if let Some(id) = self.reveal.take()
            && let Some((_, scroll)) = self.layout_scroll
            && let (Some(cell), Some(view)) =
                (self.tree.window_rect(id), self.tree.window_rect(scroll))
        {
            // Its week at the top, unless that is already in view.
            let at = scroll_position(&self.tree, scroll);
            if cell.y + cell.height > view.y + view.height {
                let top = at.y + cell.y - view.y;
                set_scroll_position(
                    &mut self.tree,
                    scroll,
                    noa_gpui_scene::Point::new(at.x, top),
                );
                laid |= self.tree.prepare(viewport, text).is_some();
            }
        }
        laid
    }

    fn woken(&mut self, text: &mut TextStore) {
        self.persist_preferences();
        match self.planning.workspace.reload() {
            Ok(true) if self.in_overlay() => self.deferred_rebuild = true,
            Ok(true) => self.rebuild(text),
            Ok(false) => {}
            Err(error) => {
                self.planning.notice = Some(error);
                self.show_notice();
            }
        }
        if let Some(form) = &mut self.form {
            form.poll_auto(&mut self.tree, (self.auto_hooks.clock)());
        }
        let saved_plan = self
            .form
            .as_mut()
            .and_then(|form| form.poll_plan(&mut self.tree, (self.auto_hooks.clock)()));
        if let Some(view) = self.feed.poll() {
            let only_clock = View {
                now: self.view.now,
                ..view.clone()
            } == self.view
                && dates::same_day(view.now, self.view.now)
                && self.last_related.as_ref() == self.feed.related()
                && self.last_timeline.as_ref() == self.feed.timeline();
            // A new notice from the feed is newer than the screen's own.
            if view.notice.is_some() && view.notice != self.view.notice {
                self.own_notice = None;
            }
            self.view = view;
            self.sync_source_changes();
            let same_members = self.layout != Layout::Board || {
                let expected: BTreeSet<_> = self.column_refs().into_iter().flatten().collect();
                let shown: BTreeSet<_> = self.cards.iter().map(|(_, r)| r.clone()).collect();
                expected == shown
            };
            if only_clock && same_members && self.layout != Layout::Timeline {
                let (status, _) = github_header(&self.view.github, self.view.now);
                self.tree
                    .update::<Label, _>(self.gh_status, |label, cx| label.set_text(cx, status));
                style::refresh_ages(&mut self.tree, self.columns_host, self.view.now);
                style::refresh_ages(&mut self.tree, self.detail_host, self.view.now);
            } else if self.in_overlay() {
                self.deferred_rebuild = true;
            } else {
                self.rebuild(text);
            }
            if let Some(id) = self.select_later.take()
                && !self.select(&id, text)
            {
                self.select_later = Some(id);
            }
        }
        if let Some(tasks) = saved_plan {
            self.finish_task_plan(tasks, text);
        }
    }

    fn dispatch(&mut self, event: Event, text: &mut TextStore) {
        let swallow = self.swallow.take();
        // The screen's own notice lasts until the next key or press.
        if matches!(event, Event::KeyDown { .. } | Event::PointerDown { .. }) {
            self.select_later = None;
        }
        if matches!(event, Event::KeyDown { .. } | Event::PointerDown { .. })
            && self.own_notice.take().is_some()
        {
            self.show_notice();
        }
        match &event {
            // The text a shortcut's key types is not typed anywhere.
            Event::Text(typed)
                if swallow.is_some_and(|c| typed.to_lowercase() == c.to_string()) =>
            {
                return;
            }
            Event::KeyDown { .. } if self.in_overlay() => {}
            Event::KeyDown { key, modifiers }
                if (modifiers.command || modifiers.meta || modifiers.ctrl)
                    && !modifiers.alt
                    && self.planning_command_key(key, text) =>
            {
                self.disarm_close(text);
                return;
            }
            Event::KeyDown {
                key: Key::Escape, ..
            } if self.escape(text) => return,
            Event::KeyDown { key, modifiers }
                if !shortcut_modifiers(key, modifiers) || self.typing() => {}
            Event::KeyDown { key, .. } => {
                // Enter and the arrows are the focused control's (a source
                // segment, the label menu), unless a card or nothing has
                // focus.
                let free = self
                    .tree
                    .focused()
                    .is_none_or(|id| self.cards.iter().any(|(card, _)| *card == id));
                let letter = matches!(key, Key::Char(_));
                if (letter || free) && self.press(key, text) {
                    self.disarm_close(text);
                    if let Key::Char(c) = key {
                        self.swallow = Some(*c);
                    }
                    return;
                }
            }
            _ => {}
        }
        self.tree.dispatch(event, text);
        for message in self.tree.take_messages() {
            self.handle(message, text);
        }
    }

    fn handle(&mut self, message: Message, text: &mut TextStore) {
        let confirming = self.armed_close.as_ref().is_some_and(|run| {
            self.detail_actions.iter().any(|(id, intent)| {
                *id == message.source && *intent == Intent::ClosePane(run.clone())
            })
        });
        // 「取り消す」: disarmed, and the focus goes back to the button it
        // came from.
        if self.close_cancel == Some(message.source)
            && message.downcast_ref::<ButtonClicked>().is_some()
        {
            self.cancel_close(text);
            return;
        }
        // Disarmed by any other control; redrawn after it acts, so its own
        // widget is still the one the message names.
        if !confirming && self.armed_close.take().is_some() {
            self.deferred_rebuild = true;
        }
        if self.planning_message(&message, text) {
            return;
        }
        if let Some(form) = &mut self.form {
            let env = auto::Env {
                hooks: &self.auto_hooks,
                wake: self.feed.waker(),
                view: &self.view,
            };
            match form.handle(&message, &mut self.tree, &env, &self.task_plan_hooks) {
                FormOutcome::Pending => {}
                FormOutcome::Cancel => {
                    self.close_form(text);
                    return;
                }
                FormOutcome::Submit(intent) => {
                    if let Intent::Run { task, .. } = &intent {
                        if let Err(error) = self.planning.workspace.reload() {
                            self.own_notice = Some(error);
                            self.show_notice();
                            return;
                        }
                        if let Some(why) = self.blocked_reason(task) {
                            self.own_notice = Some(why);
                            self.show_notice();
                            return;
                        }
                    }
                    self.close_form(text);
                    self.act(intent);
                    return;
                }
                FormOutcome::SubmitPlan(batch) => {
                    let rx = self.feed.create_plan(batch);
                    if let Some(form) = &mut self.form {
                        form.saving_plan(rx, &mut self.tree);
                    }
                    self.woken(text);
                    return;
                }
            }
        }
        let source = message.source;
        if let Some(MenuChosen(i)) = message.downcast_ref::<MenuChosen>()
            && let Some((menu, choices)) = &self.filter_menu
            && source == *menu
        {
            if let Some(choice) = choices.get(*i).cloned() {
                self.choose_filter(choice, text);
            }
            return;
        }
        if let Some(MenuChosen(i)) = message.downcast_ref::<MenuChosen>()
            && source == self.more_menu
        {
            match MORE.get(*i).map(|(_, command)| *command) {
                Some(More::Commands) => self.open_commands(None),
                Some(More::Sidebar) => self.toggle_sidebar(text),
                Some(More::Help) => self.show_help(),
                None => {}
            }
            return;
        }
        if let Some(SelectionChanged(i)) = message.downcast_ref::<SelectionChanged>() {
            if Some(source) == self.calendar_control {
                if let Some(mode) = views::CalendarMode::ALL.get(*i) {
                    self.calendar_mode = *mode;
                    self.mark_preferences_dirty();
                    self.rebuild(text);
                }
            } else if source == self.layout_control {
                if let Some(layout) = Layout::ALL.get(*i) {
                    self.set_layout(*layout, text);
                }
            } else if source == self.source {
                self.filter.source = SOURCES.get(*i).and_then(|(_, s)| *s);
                self.mark_preferences_dirty();
                self.rebuild(text);
            } else if source == self.label_popup {
                self.filter.label = i
                    .checked_sub(1)
                    .and_then(|i| self.label_choices.get(i).cloned());
                self.mark_preferences_dirty();
                self.rebuild(text);
            }
        } else if let Some(TextChanged(typed)) = message.downcast_ref::<TextChanged>() {
            if source == self.text {
                self.filter.text = typed.clone();
                self.mark_preferences_dirty();
                self.rebuild(text);
            }
        } else if message.downcast_ref::<TextSubmitted>().is_some() {
            if source == self.text {
                self.persist_preferences();
                self.tree.set_focus(None);
            }
        } else if message.downcast_ref::<ButtonClicked>().is_some() {
            if source == self.back_button {
                if self.form.as_ref().is_some_and(|form| !form.can_close()) {
                    return;
                }
                if self.form.is_none()
                    && !self.planning.form_open()
                    && !self.planning.relation_trail.is_empty()
                {
                    self.back_to_related_task(text);
                    return;
                }
                self.form = None;
                self.close_planning_form(text);
                let closed = self.detail.take();
                clear(&mut self.tree, self.form_host, text);
                self.rebuild(text);
                if let Some(closed) = closed {
                    self.focus_row(&closed);
                }
            } else if Some(source) == self.undated_button {
                self.calendar_undated = !self.calendar_undated;
                self.rebuild(text);
            } else if source == self.show_in_list {
                self.set_layout(Layout::List, text);
            } else if source == self.new_button {
                self.open_form(Form::new_task(), text);
            } else if source == self.plan_button {
                self.open_task_plan(text);
            } else if source == self.refresh_button {
                self.act(Intent::Refresh);
            } else if let Some((_, day)) = self.calendar_days.iter().find(|(id, _)| *id == source) {
                self.calendar_day = (self.calendar_day != Some(*day)).then_some(*day);
                self.rebuild(text);
                if let Some((_, scroll)) = self.layout_scroll {
                    set_scroll_position(
                        &mut self.tree,
                        scroll,
                        noa_gpui_scene::Point::new(0.0, 0.0),
                    );
                }
            } else if let Some(at) = self
                .month_buttons
                .and_then(|ids| ids.iter().position(|id| *id == source))
            {
                self.month = match at {
                    0 => self.month - 1,
                    1 => 0,
                    _ => self.month + 1,
                };
                self.rebuild(text);
            } else if let Some((_, r)) = self.cards.iter().find(|(id, _)| *id == source).cloned() {
                self.planning.relation_trail.clear();
                self.select_ref(&r);
                self.open_detail(r, text);
            } else if let Some((_, intent)) = self
                .detail_actions
                .iter()
                .find(|(id, _)| *id == source)
                .cloned()
            {
                self.detail_action(intent, text);
            }
        }
    }
}

impl Tasks {
    fn toggle_sidebar(&mut self, text: &mut TextStore) {
        if self.narrow {
            self.narrow_sidebar_open = !self.narrow_sidebar_open;
        } else {
            self.planning.sidebar_hidden = !self.planning.sidebar_hidden;
        }
        self.apply_responsive();
        self.show_more_menu(text);
    }

    /// Whether the smart lists' sidebar is shown in this window's width.
    fn sidebar_shown(&self) -> bool {
        if self.narrow {
            self.narrow_sidebar_open
        } else {
            !self.planning.sidebar_hidden
        }
    }

    /// その他 again, its sidebar item saying what it will do now, in the
    /// same place; the focus stays on it.
    fn show_more_menu(&mut self, text: &mut TextStore) {
        let focused = self.tree.focused() == Some(self.more_menu);
        self.tree.remove(self.more_menu, text);
        self.more_menu = self
            .tree
            .insert(Some(self.header.actions), more_menu(self.sidebar_shown()));
        self.tree.set_accessible_label(self.more_menu, MORE_NAME);
        if focused {
            self.tree.set_focus(Some(self.more_menu));
        }
    }

    fn apply_responsive(&mut self) {
        let detail = self.detail.as_ref().is_some_and(|r| self.task(r).is_some())
            || self.form.is_some()
            || self.planning.form_open();
        let sidebar = if self.narrow {
            self.narrow_sidebar_open
        } else {
            !self.planning.sidebar_hidden
        };
        self.tree.set_hidden(self.planning.nav_host, !sidebar);
        self.tree
            .set_hidden(self.columns_host, self.narrow && (detail || sidebar));
        self.tree
            .set_hidden(self.side, !detail || (self.narrow && sidebar));
        self.tree.set_hidden(self.back_button, !self.narrow);
        let narrow = self.narrow;
        self.tree.update::<Container, _>(self.side, |c, cx| {
            c.set_style(
                cx,
                Style {
                    flex_direction: FlexDirection::Column,
                    flex_shrink: 0.0,
                    flex_grow: if narrow { 1.0 } else { 0.0 },
                    flex_basis: if narrow {
                        length(0.0)
                    } else {
                        noa_gpui_core::style::auto()
                    },
                    min_size: noa_gpui_core::style::Size {
                        width: length(0.0),
                        height: length(0.0),
                    },
                    size: noa_gpui_core::style::Size {
                        width: if narrow {
                            noa_gpui_core::style::percent(1.0)
                        } else {
                            length(DETAIL_WIDTH)
                        },
                        height: noa_gpui_core::style::percent(1.0),
                    },
                    padding: LayoutRect::length(crate::appearance::space(12.0)),
                    gap: gap(8.0),
                    ..Default::default()
                },
            )
        });
        self.tree
            .update::<Container, _>(self.planning.nav_host, |c, cx| {
                c.set_style(
                    cx,
                    Style {
                        flex_shrink: 0.0,
                        flex_grow: if narrow { 1.0 } else { 0.0 },
                        size: noa_gpui_core::style::Size {
                            width: if narrow {
                                noa_gpui_core::style::percent(1.0)
                            } else {
                                length(crate::appearance::font(180.0))
                            },
                            height: noa_gpui_core::style::percent(1.0),
                        },
                        ..Default::default()
                    },
                )
            });
    }

    fn remember_focus(&self) -> Option<SemanticFocus> {
        let id = self.tree.focused()?;
        if let Some((_, task)) = self.cards.iter().find(|(w, _)| *w == id) {
            return Some(SemanticFocus::Task(task.clone()));
        }
        if let Some((_, action)) = self.detail_actions.iter().find(|(w, _)| *w == id) {
            return Some(SemanticFocus::Detail(action.clone()));
        }
        [
            &self.planning.nav_controls,
            &self.planning.row_controls,
            &self.planning.properties_controls,
            &self.planning.relation_controls,
        ]
        .into_iter()
        .find_map(|c| c.remember_focus(id))
        .map(SemanticFocus::Control)
    }

    fn restore_focus(&mut self, focus: Option<SemanticFocus>) {
        let Some(focus) = focus else {
            return;
        };
        let id = match focus {
            SemanticFocus::Task(task) => self
                .cards
                .iter()
                .find(|(_, t)| t == &task)
                .map(|(id, _)| *id),
            SemanticFocus::Detail(action) => self
                .detail_actions
                .iter()
                .find(|(_, a)| a == &action)
                .map(|(id, _)| *id),
            SemanticFocus::Control(control) => [
                &self.planning.nav_controls,
                &self.planning.row_controls,
                &self.planning.properties_controls,
                &self.planning.relation_controls,
            ]
            .into_iter()
            .find_map(|c| c.restore_focus(&control)),
        };
        self.tree.set_focus(id);
    }

    /// 「取り消す」 or Escape while a close is armed: disarmed, and the focus
    /// goes back to the button it came from; whether one was armed.
    fn cancel_close(&mut self, text: &mut TextStore) -> bool {
        let Some(run) = self.armed_close.take() else {
            return false;
        };
        self.rebuild(text);
        let close = Intent::ClosePane(run);
        let back = self
            .detail_actions
            .iter()
            .find(|(_, intent)| *intent == close)
            .map(|(id, _)| *id);
        if back.is_some() {
            self.tree.set_focus(back);
        }
        true
    }

    /// A shortcut moved the selection, the layout or the filter (or did
    /// anything else): an armed close is dropped with it.
    fn disarm_close(&mut self, text: &mut TextStore) {
        if self.armed_close.take().is_some() {
            self.rebuild(text);
        }
    }

    /// A detail button: 編集, 実行 and 関連を追加 open their form, the rest
    /// are sent.
    fn detail_action(&mut self, intent: Intent, text: &mut TextStore) {
        match intent {
            Intent::AddLink { task, .. } => self.open_form(Form::add_link(task), text),
            Intent::Edit { id, .. } => {
                if let Some(task) = self.task(&TaskRef::Local(id.clone())).cloned() {
                    self.open_form(Form::edit(&id, &task), text);
                }
            }
            Intent::Run { task, .. } => {
                if let Some(task) = self.task(&task).cloned() {
                    self.run_form(&task, text);
                }
            }
            // The second press: sent once, and the armed state is spent
            // with it.
            Intent::ClosePane(run) if self.armed_close.as_ref() == Some(&run) => {
                self.armed_close = None;
                self.act(Intent::ClosePane(run));
                self.rebuild(text);
            }
            // The first press arms it and moves the focus to 「取り消す」:
            // the next Space of a held key cancels instead of confirming.
            Intent::ClosePane(run) => {
                self.armed_close = Some(run);
                self.rebuild(text);
                if self.close_cancel.is_some() {
                    self.tree.set_focus(self.close_cancel);
                }
            }
            other => self.act(other),
        }
    }
}

/// What その他 offers, in order.
#[derive(Clone, Copy)]
enum More {
    Commands,
    Sidebar,
    Help,
}

const MORE: [(&str, More); 3] = [
    ("コマンドを検索…", More::Commands),
    ("サイドバー", More::Sidebar),
    ("キー操作と検索のヘルプ", More::Help),
];
const MORE_NAME: &str = "その他の操作";

/// The header's その他 menu; its sidebar item says whether it shows or
/// hides the sidebar (`shown`: it is shown now).
fn more_menu(shown: bool) -> PullDownButton {
    let items = MORE
        .iter()
        .map(|(label, command)| match command {
            More::Commands => MenuItem::new(*label).shortcut("⌘K"),
            More::Sidebar => MenuItem::new(if shown {
                "サイドバーを隠す"
            } else {
                "サイドバーを表示"
            })
            .shortcut("⌘B"),
            More::Help => MenuItem::new(*label).shortcut("?"),
        })
        .collect();
    PullDownButton::new("その他", items)
        .control_size(crate::chrome::controls::control_size(ControlSize::Small))
}

/// Shortcuts are plain keys; Shift is allowed on letters and `?` for
/// help, but Shift + `/` must not also trigger the search shortcut.
fn shortcut_modifiers(key: &Key, m: &Modifiers) -> bool {
    let shifted_symbol = m.shift && matches!(key, Key::Char(c) if !c.is_alphabetic() && *c != '?');
    !(m.ctrl || m.alt || m.meta || m.command || shifted_symbol)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod planning_tests;

/// Where the scroll view `id` is scrolled to; the top when it is gone.
fn scroll_position(tree: &UiTree, id: WidgetId) -> noa_gpui_scene::Point {
    tree.get::<ScrollView>(id)
        .map(ScrollView::scroll_position)
        .unwrap_or_default()
}

fn set_scroll_position(tree: &mut UiTree, id: WidgetId, at: noa_gpui_scene::Point) {
    tree.update::<ScrollView, _>(id, |s, cx| s.set_scroll_position(cx, at));
}

#[cfg(test)]
mod links_tests {
    //! The task-links parts of the screen (`docs/specs/task-links.md`):
    //! `--select=code:<key>:<path>` and the `a` key.

    use std::cell::RefCell;
    use std::rc::Rc;

    use noa_gpui_scene::Size;
    use tasks::task_links::{self, TaskKey};

    use super::*;
    use crate::demo;

    struct Recorder {
        view: Option<View>,
        sent: Rc<RefCell<Vec<Intent>>>,
    }

    impl Feed for Recorder {
        fn poll(&mut self) -> Option<View> {
            self.view.take()
        }

        fn act(&mut self, intent: Intent) {
            self.sent.borrow_mut().push(intent);
        }
    }

    fn window() -> Size {
        Size::new(1280.0, 860.0)
    }

    fn screen_on(view: View) -> (Tasks, Rc<RefCell<Vec<Intent>>>, TextStore) {
        let sent = Rc::new(RefCell::new(Vec::new()));
        let mut screen = Tasks::new(Box::new(Recorder {
            view: Some(view),
            sent: sent.clone(),
        }));
        let mut text = TextStore::new(Default::default());
        screen.prepare(window(), &mut text);
        (screen, sent, text)
    }

    fn key(screen: &mut Tasks, text: &mut TextStore, key: Key) {
        screen.dispatch(
            Event::KeyDown {
                key,
                modifiers: Modifiers::default(),
            },
            text,
        );
        if let Key::Char(c) = key {
            screen.dispatch(Event::Text(c.to_string()), text);
        }
        screen.prepare(window(), text);
    }

    /// `--select=code:<key>:<path>` (what Review and Verify pass for a
    /// marker task) selects that marker, also when a marker in another file
    /// has the same key.
    #[test]
    fn links_ac5_select_code_key_path_names_one_marker_among_files_sharing_its_key() {
        let mut view = demo::view();
        view.tasks.extend(tasks::code::parse(
            b"src/a.rs\x007\x00    // TODO: same words\nsrc/b:c.rs\x007\x00    // TODO: same words\n",
            |_| demo::NOW,
        ));
        let markers: Vec<TaskRef> = view
            .tasks
            .iter()
            .map(|t| t.r#ref.clone())
            .filter(|r| matches!(r, TaskRef::Code { path, .. } if path.starts_with("src/")))
            .collect();
        let [a, b] = &markers[..] else {
            panic!("{markers:?}");
        };
        let (TaskRef::Code { key: ka, .. }, TaskRef::Code { key: kb, .. }) = (a, b) else {
            unreachable!()
        };
        assert_eq!(ka, kb, "the same marker text in two files shares its key");
        let (mut screen, _, mut text) = screen_on(view);
        for marker in [a, b] {
            let arg =
                task_links::select_arg(&TaskKey(serde_json::to_value(marker).unwrap())).unwrap();
            assert!(arg.starts_with("code:"), "{arg}");
            assert!(screen.select(&arg, &mut text), "{arg}");
            assert_eq!(screen.detail.as_ref(), Some(marker), "{arg}");
        }
        // The path still names a marker; a key with another path does not.
        assert!(screen.select("src/a.rs", &mut text));
        assert_eq!(screen.detail.as_ref(), Some(a));
        assert!(!screen.select(&format!("code:{ka}:src/c.rs"), &mut text));
        assert!(!screen.select("code:nope:src/a.rs", &mut text));
    }

    /// `a` opens 関連を追加 for the selected task; an empty field does not
    /// submit; Return submits `AddLink` with what was typed.
    #[test]
    fn links_ac6_the_a_key_opens_add_link_and_submits_what_was_typed() {
        let (mut screen, log, mut text) = screen_on(demo::view());
        let t1 = TaskRef::Local("t-1".into());
        screen.select_ref(&t1);
        key(&mut screen, &mut text, Key::Char('a'));
        assert!(screen.form.is_some(), "the form is open");
        key(&mut screen, &mut text, Key::Enter);
        assert!(screen.form.is_some(), "empty: not submitted");
        assert!(log.borrow().is_empty());
        screen.dispatch(Event::Text("#45".into()), &mut text);
        key(&mut screen, &mut text, Key::Enter);
        assert!(screen.form.is_none(), "closed on submit");
        assert_eq!(
            *log.borrow(),
            [Intent::AddLink {
                task: t1,
                input: "#45".into(),
            }]
        );
    }
}
