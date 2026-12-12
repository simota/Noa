//! The other ways to see the same tasks: リスト (one row per task),
//! タイムライン (the last two weeks: each task's runs as bars from start to
//! end, and when it was closed) and カレンダー (a month: what started and
//! what was closed or is due each day). Every row or item is pressed as a card is:
//! its id goes with the task in [`Built::rows`], and a press opens the
//! detail. Due dates remain separate from actual activity (see [`super::dates`]).

use noa_gpui_core::style::{
    Dimension, FlexDirection, Position, Rect as LayoutRect, Size as LayoutSize, auto, length,
    percent,
};
use noa_gpui_core::widgets::{
    Button, Container, ControlSize, Label, Pressable, ScrollView, SegmentMode, SegmentedControl,
    Tone, Truncation,
};
use noa_gpui_core::{Role, Style, UiTree, WidgetId};

use tasks::model::types::{AgentState, Liveness, Millis, ResultFact, RunView, Task, TaskRef};
use tasks::workspace::Workspace;

use super::columns::Card;
use super::dates::{self, Happened};
use super::style::{self, gap};
use super::surface::RowSurface;
use crate::chrome::look::tone_ink;
use crate::chrome::tag::Tag;
use crate::chrome::text::Text;

/// The days the timeline spans, ending today.
pub(super) const TIMELINE_DAYS: usize = 14;
/// The widest a timeline row's task label is, at 100 % text; it takes
/// [`LABEL_SHARE`] of a narrower row.
const LABEL_WIDTH: f32 = 240.0;
const LABEL_SHARE: f32 = 0.34;
/// The most items a calendar day lists before 「+N 件」.
const DAY_ITEMS: usize = 3;

/// How the timeline draws a run or a close: a word (in the legend, on the
/// row and in its accessible name) and a shape, so colour is never the
/// only cue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Mark {
    /// A filled bar in the accent.
    Running,
    /// A filled bar in the warning ink: the report waits to be read.
    Reported,
    /// An outlined bar: it ended and left nothing to read.
    Unreported,
    /// A dot in the success ink.
    Done,
}

impl Mark {
    pub const ALL: [Mark; 4] = [Mark::Running, Mark::Reported, Mark::Unreported, Mark::Done];

    pub fn word(self) -> &'static str {
        match self {
            Mark::Running => "実行中",
            Mark::Reported => "報告ありで終了",
            Mark::Unreported => "報告なしで終了",
            Mark::Done => "完了",
        }
    }

    /// A run's mark: running while its agent works, else by its report.
    fn of(view: &RunView) -> Mark {
        let working = match view.liveness {
            Liveness::Starting => true,
            Liveness::Alive { agent } => {
                !matches!(agent, Some(AgentState::Finished | AgentState::Error))
            }
            Liveness::Gone => false,
        };
        if working {
            Mark::Running
        } else if matches!(view.result, ResultFact::Written { .. }) {
            Mark::Reported
        } else {
            Mark::Unreported
        }
    }

    /// The mark itself, laid out by `style` (a dot ignores its width).
    fn insert(self, tree: &mut UiTree, parent: WidgetId, mut style: Style) -> WidgetId {
        let theme = tree.theme().clone();
        if self == Mark::Done {
            style.size = LayoutSize {
                width: length(10.0),
                height: length(10.0),
            };
        }
        let mark = match self {
            Mark::Running => Container::new(style).background(Role::Accent),
            Mark::Reported => Container::new(style).background(tone_ink(&theme, Tone::Warning)),
            Mark::Unreported => Container::new(style).border(1.5, Role::Muted),
            Mark::Done => Container::new(style).background(tone_ink(&theme, Tone::Success)),
        };
        let radius = if self == Mark::Done { 5.0 } else { 3.0 };
        tree.insert(Some(parent), mark.radius(radius))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum CalendarMode {
    Planned,
    Actual,
    #[default]
    Both,
}
impl CalendarMode {
    pub const ALL: [Self; 3] = [Self::Planned, Self::Actual, Self::Both];
    pub fn label(self) -> &'static str {
        match self {
            Self::Planned => "予定",
            Self::Actual => "実績",
            Self::Both => "両方",
        }
    }
    pub fn word(self) -> &'static str {
        match self {
            Self::Planned => "planned",
            Self::Actual => "actual",
            Self::Both => "both",
        }
    }
    pub fn from_word(word: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|m| m.word() == word)
            .unwrap_or_default()
    }
}

/// How the tasks are laid out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Layout {
    #[default]
    Board,
    List,
    Timeline,
    Calendar,
}

impl Layout {
    pub const ALL: [Layout; 4] = [
        Layout::Board,
        Layout::List,
        Layout::Timeline,
        Layout::Calendar,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Layout::Board => "実行ボード",
            Layout::List => "リスト",
            Layout::Timeline => "タイムライン",
            Layout::Calendar => "カレンダー",
        }
    }

    /// The `--layout` word.
    pub fn word(self) -> &'static str {
        match self {
            Layout::Board => "board",
            Layout::List => "list",
            Layout::Timeline => "timeline",
            Layout::Calendar => "calendar",
        }
    }

    pub fn from_word(word: &str) -> Option<Layout> {
        Layout::ALL.into_iter().find(|l| l.word() == word)
    }

    /// The next one, `v` cycling through them.
    pub fn next(self) -> Layout {
        let at = Layout::ALL.iter().position(|l| *l == self).unwrap_or(0);
        Layout::ALL[(at + 1) % Layout::ALL.len()]
    }
}

/// What a builder made: the scroll view (kept across a rebuild) and every
/// pressable row or item with its task, in the order shown.
pub(super) struct Built {
    pub scroll: WidgetId,
    pub rows: Vec<(WidgetId, TaskRef)>,
    /// The calendar's month buttons (previous, this month, next).
    pub months: Option<[WidgetId; 3]>,
    pub calendar_mode: Option<WidgetId>,
    pub days: Vec<(WidgetId, Millis)>,
    /// The calendar's 期限なし button, which shows or hides those tasks.
    pub undated: Option<WidgetId>,
    /// Today's cell, when the calendar shows this month.
    pub today: Option<WidgetId>,
}

fn scroll(tree: &mut UiTree, host: WidgetId, gap_px: f32) -> WidgetId {
    tree.insert(
        Some(host),
        ScrollView::new(Style {
            flex_direction: FlexDirection::Column,
            gap: gap(gap_px),
            ..style::fill()
        }),
    )
}

/// A growing box that may shrink below its content's width.
fn grow() -> Style {
    Style {
        flex_grow: 1.0,
        flex_shrink: 1.0,
        flex_basis: length(0.0),
        min_size: LayoutSize {
            width: length(0.0),
            height: auto(),
        },
        ..Default::default()
    }
}

fn row_frame(tree: &mut UiTree, parent: WidgetId, selected: bool) -> WidgetId {
    tree.insert(
        Some(parent),
        Container::new(Style {
            flex_shrink: 0.0,
            size: LayoutSize {
                width: percent(1.0),
                height: auto(),
            },
            ..Default::default()
        })
        .background(Role::Surface)
        .border(if selected { 0.0 } else { 1.0 }, Role::Separator)
        .radius(6.0)
        .clip(true),
    )
}

fn pressable_row(tree: &mut UiTree, frame: WidgetId, name: &str, selected: bool) -> WidgetId {
    tree.insert(
        Some(frame),
        RowSurface::new(Style {
            padding: LayoutRect {
                left: length(10.0),
                right: length(10.0),
                top: length(6.0),
                bottom: length(6.0),
            },
            size: LayoutSize {
                width: percent(1.0),
                height: auto(),
            },
            ..style::row(8.0)
        })
        .label(name)
        .tooltip(name)
        .selected(selected)
        .radius(6.0),
    )
}

fn badge(tree: &mut UiTree, parent: WidgetId, task: &Task) {
    tree.insert(
        Some(parent),
        Tag::new(task.r#ref.badge()).tone(style::source_tone(task.r#ref.source())),
    );
}

fn title(tree: &mut UiTree, parent: WidgetId, task: &Task, size: f32) {
    let host = tree.insert(Some(parent), Container::new(grow()));
    tree.insert(
        Some(host),
        Label::new(task.title.clone())
            .font_size(crate::appearance::font(size))
            .max_lines(1),
    );
}

/// The narrowest a bar is drawn, of the track's width: a run of minutes
/// over two weeks is still a mark.
const MIN_BAR: f32 = 0.006;

/// A run's bar from `start` to `end` (0-1 along the track): its left edge
/// and width, at least [`MIN_BAR`] wide (also when `end` is before
/// `start`) and inside the track (a run started just now ends at its
/// right edge).
fn bar(start: f32, end: f32) -> (f32, f32) {
    let width = (end - start).clamp(MIN_BAR, 1.0);
    (start.clamp(0.0, 1.0 - width), width)
}

/// Where `at` sits across `from`..`to`, 0-1.
fn fraction(at: Millis, from: Millis, to: Millis) -> f32 {
    // A reversed range is an empty one at `from`.
    let to = to.max(from);
    let span = to.saturating_sub(from).max(1) as f64;
    (at.clamp(from, to).saturating_sub(from) as f64 / span) as f32
}

fn placed(left: f32, top: f32, width: Dimension, height: f32) -> Style {
    Style {
        position: Position::Absolute,
        inset: LayoutRect {
            left: percent(left),
            top: length(top),
            right: auto(),
            bottom: auto(),
        },
        size: LayoutSize {
            width,
            height: length(height),
        },
        ..Default::default()
    }
}

/// The label column of a timeline row and of the axis above the rows:
/// [`LABEL_SHARE`] of the row, at most [`LABEL_WIDTH`] (scaled).
fn label_column() -> Style {
    Style {
        flex_direction: FlexDirection::Column,
        gap: gap(2.0),
        flex_grow: 0.0,
        flex_shrink: 0.0,
        flex_basis: percent(LABEL_SHARE),
        max_size: LayoutSize {
            width: length(crate::appearance::font(LABEL_WIDTH)),
            height: auto(),
        },
        min_size: LayoutSize {
            width: length(0.0),
            height: auto(),
        },
        ..Default::default()
    }
}

/// How many days apart the axis dates are so none touches the next in a
/// track about `track_width` wide.
pub(super) fn axis_step(track_width: f32) -> usize {
    let per_day = track_width / (TIMELINE_DAYS - 1) as f32;
    let label = crate::appearance::font(12.0) * 4.0;
    [1, 2, 3, 4, 7]
        .into_iter()
        .find(|step| per_day * *step as f32 >= label)
        .unwrap_or(TIMELINE_DAYS)
}

/// How the axis names its days in a track about `track_width` wide at
/// `now`: [`axis_step`] days apart, today's date ending at the track's
/// right edge (today began less than a date's width before it, early in
/// the day), and the date before it left out when the two would touch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Axis {
    pub step: usize,
    pub crowded: bool,
}

pub(super) fn axis(track_width: f32, now: Millis) -> Axis {
    let step = axis_step(track_width);
    let days = dates::last_days(now, TIMELINE_DAYS);
    let (from, to) = (days[0], now.max(days[0] + 1));
    // A date ("12/31") is at most two and a half of its ems wide, and two
    // dates start at least four apart, as `axis_step` spaces them.
    let em = crate::appearance::font(12.0);
    let crowded = days.len().checked_sub(1 + step).is_some_and(|before| {
        let starts = fraction(days[before], from, to) * track_width;
        starts + 4.0 * em > track_width - 2.5 * em
    });
    Axis { step, crowded }
}

/// The days the axis names, `step` apart counted back from today, so the
/// last one (today) is always named and never crowded by the one before.
fn axis_days(days: usize, step: usize) -> impl Iterator<Item = usize> {
    (0..days).filter(move |i| (days - 1 - i) % step.max(1) == 0)
}

/// タイムライン: the last [`TIMELINE_DAYS`] days. A row per task that ran
/// or was closed in them, newest activity first: each run a bar from its
/// start to its end (now while it runs; a run that left no end, a short
/// mark), and a dot where the task was closed. Each row also says its
/// last run's state in words, and names every mark in its accessible name.
pub(super) fn timeline(
    tree: &mut UiTree,
    host: WidgetId,
    cards: &[Card<'_>],
    runs: &[RunView],
    selected: Option<&TaskRef>,
    (now, axis): (Millis, Axis),
) -> Built {
    let days = dates::last_days(now, TIMELINE_DAYS);
    let (from, to) = (days[0], now.max(days[0] + 1));

    let legend = tree.insert(Some(host), Container::wrapping_row(12.0, 4.0));
    for mark in Mark::ALL {
        let item = tree.insert(Some(legend), Container::new(style::row(4.0)));
        mark.insert(
            tree,
            item,
            Style {
                size: LayoutSize {
                    width: length(16.0),
                    height: length(10.0),
                },
                flex_shrink: 0.0,
                ..Default::default()
            },
        );
        tree.insert(Some(item), Text::Note.label(mark.word()));
    }

    let head = tree.insert(
        Some(host),
        Container::new(Style {
            padding: LayoutRect {
                left: length(10.0),
                right: length(10.0),
                top: length(0.0),
                bottom: length(0.0),
            },
            size: LayoutSize {
                width: percent(1.0),
                height: auto(),
            },
            ..style::row(8.0)
        }),
    );
    tree.insert(Some(head), Container::new(label_column()));
    let axis_host = tree.insert(Some(head), Container::new(grow()));
    let axis_host = tree.insert(
        Some(axis_host),
        Container::new(Style {
            position: Position::Relative,
            size: LayoutSize {
                width: percent(1.0),
                height: length(Text::Note.size() * 1.4),
            },
            ..Default::default()
        }),
    );
    let Axis { step, crowded } = axis;
    let today = days.len() - 1;
    for i in axis_days(days.len(), step) {
        if crowded && i + step == today {
            continue;
        }
        let height = Text::Note.size() * 1.4;
        let mut at = placed(fraction(days[i], from, to), 0.0, auto(), height);
        if i == today {
            at.inset.left = auto();
            at.inset.right = length(0.0);
        }
        let at = tree.insert(Some(axis_host), Container::new(at));
        tree.insert(Some(at), Text::Note.label(dates::month_day(days[i])));
    }

    let scroll = scroll(tree, host, 4.0);
    let mut rows = Vec::new();
    let mut shown = 0;
    for card in cards {
        let task = card.task;
        let task_runs: Vec<&RunView> = runs
            .iter()
            .filter(|v| v.run.task == task.r#ref)
            .filter(|v| {
                v.run.started <= to && dates::run_end(v, now).unwrap_or(v.run.started) >= from
            })
            .collect();
        let closed = dates::closed_at(task).filter(|at| (from..=to).contains(at));
        if task_runs.is_empty() && closed.is_none() {
            continue;
        }
        shown += 1;
        let mut said: Vec<String> = task_runs
            .iter()
            .map(|v| {
                format!(
                    "{} {} 開始 · {}",
                    v.run.agent.command(),
                    dates::month_day_time(v.run.started),
                    tasks::workspace::agent_status(Some(v))
                )
            })
            .collect();
        if let Some(at) = closed {
            said.push(format!("{} {}", dates::month_day(at), Mark::Done.word()));
        }
        let name = format!("{} {}: {}", task.r#ref.badge(), task.title, said.join("、"));
        let is_selected = selected == Some(&task.r#ref);
        let frame = row_frame(tree, scroll, is_selected);
        let row = pressable_row(tree, frame, &name, is_selected);
        let label = tree.insert(Some(row), Container::new(label_column()));
        let line = tree.insert(Some(label), Container::new(style::row(6.0)));
        badge(tree, line, task);
        title(tree, line, task, 12.0);
        let last = task_runs.iter().max_by_key(|v| v.run.started);
        let state = match (last, closed) {
            (Some(v), _) => format!(
                "{} · {}",
                v.run.agent.command(),
                tasks::workspace::agent_status(Some(v))
            ),
            (None, Some(at)) => format!("{} {}", dates::month_day(at), Mark::Done.word()),
            (None, None) => String::new(),
        };
        tree.insert(
            Some(label),
            Text::Note.label(state).truncation(Truncation::Tail),
        );
        let lane = tree.insert(Some(row), Container::new(grow()));
        let track = tree.insert(
            Some(lane),
            Container::new(Style {
                position: Position::Relative,
                size: LayoutSize {
                    width: percent(1.0),
                    height: length(16.0),
                },
                ..Default::default()
            })
            .background(Role::SurfaceAlt)
            .radius(4.0),
        );
        for v in task_runs {
            let start = fraction(v.run.started, from, to);
            let end = dates::run_end(v, now).map_or(start, |e| fraction(e, from, to));
            let (left, width) = bar(start, end);
            Mark::of(v).insert(tree, track, placed(left, 3.0, percent(width), 10.0));
        }
        if let Some(at) = closed {
            Mark::Done.insert(
                tree,
                track,
                placed(fraction(at, from, to), 3.0, length(10.0), 10.0),
            );
        }
        rows.push((row, task.r#ref.clone()));
    }
    if shown == 0 {
        tree.insert(
            Some(scroll),
            Label::new(format!("この {TIMELINE_DAYS} 日間に実行も完了もありません"))
                .color(Role::Muted),
        );
    }
    Built {
        scroll,
        rows,
        months: None,
        calendar_mode: None,
        days: Vec::new(),
        undated: None,
        today: None,
    }
}

/// What of the calendar is shown: the month (from this one), its mode,
/// the day opened in full, whether the undated tasks are listed, and the
/// selected task.
pub(super) struct Shown<'a> {
    pub month: i32,
    pub now: Millis,
    pub mode: CalendarMode,
    pub expanded: Option<Millis>,
    pub undated_open: bool,
    pub selected: Option<&'a TaskRef>,
}

const WEEKDAYS: [&str; 7] = ["日", "月", "火", "水", "木", "金", "土"];

/// カレンダー: the month `month` months from this one, six weeks from
/// Sunday; deadlines and actual activity can be shown separately or together.
/// Days show at most [`DAY_ITEMS`], with a control to open the whole day's list.
/// The open tasks with no due date are one button in the heading, listed
/// above the month while [`Shown::undated_open`].
pub(super) fn calendar(
    tree: &mut UiTree,
    host: WidgetId,
    tasks: &[&Task],
    runs: &[RunView],
    workspace: &Workspace,
    shown: Shown<'_>,
) -> Built {
    let Shown {
        month,
        now,
        mode,
        expanded,
        undated_open,
        selected,
    } = shown;
    let (year, m) = dates::month_from(now, month);
    let grid = dates::month_grid(year, m);
    let mut happened = if mode == CalendarMode::Planned {
        Vec::new()
    } else {
        dates::happened(tasks, runs, grid[0], dates::next_midnight(grid[41]))
    };
    let mut undated = Vec::new();
    if mode != CalendarMode::Actual {
        for task in tasks {
            let meta = workspace.meta(&task.r#ref);
            let last = runs
                .iter()
                .filter(|r| r.run.task == task.r#ref)
                .max_by_key(|r| r.run.started);
            if let Some(item) = dates::deadline(task, last, &meta, now) {
                happened.push(item);
            } else if !tasks::workspace::effective_workflow(task, last, &meta).is_finished() {
                undated.push(*task);
            }
        }
    }
    happened.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.task().cmp(b.1.task())));

    let head = tree.insert(
        Some(host),
        Container::new(Style {
            flex_wrap: noa_gpui_core::style::FlexWrap::Wrap,
            ..style::row(8.0)
        }),
    );
    tree.insert(
        Some(head),
        Label::new(format!("{year}年{m}月"))
            .font_size(crate::appearance::font(15.0))
            .weight(crate::chrome::text::STRONG),
    );
    style::spacer(tree, head);
    let mode_control = tree.insert(
        Some(head),
        SegmentedControl::new(
            CalendarMode::ALL.map(CalendarMode::label),
            SegmentMode::SelectOne,
        )
        .control_size(crate::chrome::controls::control_size(ControlSize::Small))
        .with_selected(&[CalendarMode::ALL
            .iter()
            .position(|m| *m == mode)
            .unwrap_or(2)]),
    );
    tree.set_accessible_label(mode_control, "カレンダーに表示するもの");
    let undated_button = (!undated.is_empty()).then(|| {
        let label = format!("期限なし {} 件", undated.len());
        let id = tree.insert(
            Some(head),
            Button::new(&label)
                .control_size(ControlSize::Small)
                .selected(undated_open)
                .tooltip("期限のない未完了のタスクを月の上に表示します"),
        );
        let action = if undated_open { "隠す" } else { "表示" };
        tree.set_accessible_label(
            id,
            format!("期限のない未完了のタスク {} 件を{action}", undated.len()),
        );
        id
    });
    let month_button = |tree: &mut UiTree, label: &str, name: &str| {
        let id = tree.insert(
            Some(head),
            Button::new(label)
                .control_size(ControlSize::Small)
                .tooltip(name),
        );
        tree.set_accessible_label(id, name);
        id
    };
    let prev = month_button(tree, "◀ 前の月", "前の月 ([)");
    let this = month_button(tree, "今月", "今月");
    let next = month_button(tree, "次の月 ▶", "次の月 (])");

    let names = tree.insert(Some(host), Container::new(style::row(6.0)));
    for name in WEEKDAYS {
        let cell = tree.insert(Some(names), Container::new(grow()));
        tree.insert(Some(cell), Text::Note.label(name));
    }

    let scroll = scroll(tree, host, 6.0);
    let mut rows = Vec::new();
    let mut days = Vec::new();
    let mut today_cell = None;
    let title_of = |r: &TaskRef| {
        tasks
            .iter()
            .find(|t| &t.r#ref == r)
            .map_or_else(|| r.badge(), |t| t.title.clone())
    };
    if undated_open {
        tree.insert(
            Some(scroll),
            Text::Heading.label(format!("期限なし · {} 件", undated.len())),
        );
        let list = tree.insert(Some(scroll), Container::wrapping_row(6.0, 6.0));
        for task in &undated {
            let button = tree.insert(
                Some(list),
                Button::new(format!("{} {}", task.r#ref.badge(), task.title))
                    .control_size(ControlSize::Small)
                    .selected(selected == Some(&task.r#ref)),
            );
            rows.push((button, task.r#ref.clone()));
        }
    }
    if let Some(day) = expanded.filter(|d| grid.contains(d)) {
        tree.insert(
            Some(scroll),
            Label::new(format!("{} のすべての予定・実績", dates::month_day(day)))
                .font_size(crate::appearance::font(13.0))
                .weight(crate::chrome::text::STRONG),
        );
        for (_, item) in happened
            .iter()
            .filter(|(at, _)| (day..dates::next_midnight(day)).contains(at))
        {
            let prefix = match item {
                Happened::Due { overdue: true, .. } => "期限超過",
                Happened::Due { .. } => "期限",
                Happened::RunStarted { .. } => "実行",
                Happened::Closed { .. } => "完了",
            };
            let button = tree.insert(
                Some(scroll),
                Button::new(format!("{prefix} · {}", title_of(item.task())))
                    .control_size(ControlSize::Small)
                    .selected(selected == Some(item.task())),
            );
            rows.push((button, item.task().clone()));
        }
    }
    for week in grid.chunks(7) {
        let line = tree.insert(
            Some(scroll),
            Container::new(Style {
                flex_shrink: 0.0,
                ..style::row(6.0)
            }),
        );
        for &day in week {
            let next_day = dates::next_midnight(day);
            let in_month = dates::day_of(day).month == m;
            let today = dates::same_day(day, now);
            let cell = tree.insert(
                Some(line),
                Container::new(Style {
                    flex_direction: FlexDirection::Column,
                    gap: gap(3.0),
                    padding: LayoutRect::length(crate::appearance::space(6.0)),
                    min_size: LayoutSize {
                        width: length(0.0),
                        height: length(92.0),
                    },
                    align_self: Some(noa_gpui_core::style::AlignItems::STRETCH),
                    ..grow()
                })
                .background(if in_month {
                    Role::Surface
                } else {
                    Role::SurfaceAlt
                })
                .border(
                    if today { 2.0 } else { 1.0 },
                    if today { Role::Accent } else { Role::Separator },
                )
                .radius(6.0)
                .clip(true),
            );
            if today {
                today_cell = Some(cell);
            }
            tree.insert(
                Some(cell),
                Label::new(dates::day_of(day).day.to_string())
                    .font_size(crate::appearance::font(12.0))
                    .weight(if today {
                        crate::chrome::text::STRONG
                    } else {
                        400
                    })
                    .color(if in_month { Role::Text } else { Role::Muted }),
            );
            let items: Vec<&(Millis, Happened)> = happened
                .iter()
                .filter(|(at, _)| (day..next_day).contains(at))
                .collect();
            for (_, item) in items.iter().take(DAY_ITEMS) {
                let theme = tree.theme().clone();
                let (mark, said, color) = match item {
                    Happened::RunStarted { agent, .. } => (
                        format!("▶ {agent}"),
                        format!("{agent} が実行"),
                        tone_ink(&theme, Tone::Accent),
                    ),
                    Happened::Closed { .. } => (
                        "✓".to_owned(),
                        "完了".to_owned(),
                        tone_ink(&theme, Tone::Success),
                    ),
                    Happened::Due { overdue: true, .. } => (
                        "期限超過".to_owned(),
                        "期限超過".to_owned(),
                        tone_ink(&theme, Tone::Critical),
                    ),
                    Happened::Due { .. } => (
                        "期限".to_owned(),
                        "期限".to_owned(),
                        tone_ink(&theme, Tone::Warning),
                    ),
                };
                let name = format!(
                    "{} {said}: {}",
                    dates::month_day(day),
                    title_of(item.task())
                );
                let pressed = tree.insert(
                    Some(cell),
                    Pressable::new(Style {
                        size: LayoutSize {
                            width: percent(1.0),
                            height: auto(),
                        },
                        ..style::row(4.0)
                    })
                    .label(&name)
                    .tooltip(&name)
                    .selected(selected == Some(item.task()))
                    .radius(4.0),
                );
                tree.insert(
                    Some(pressed),
                    Text::Note
                        .label(mark)
                        .weight(crate::chrome::text::STRONG)
                        .color(color),
                );
                let host = tree.insert(Some(pressed), Container::new(grow()));
                tree.insert(
                    Some(host),
                    Label::new(title_of(item.task()))
                        .font_size(crate::appearance::font(12.0))
                        .max_lines(1),
                );
                rows.push((pressed, item.task().clone()));
            }
            if items.len() > DAY_ITEMS {
                let rest = items.len() - DAY_ITEMS;
                let more = tree.insert(
                    Some(cell),
                    Button::new(format!("+{rest} 件を表示")).control_size(ControlSize::Small),
                );
                tree.set_accessible_label(
                    more,
                    format!("{} の残り {rest} 件を表示", dates::month_day(day)),
                );
                days.push((more, day));
            }
        }
    }
    Built {
        scroll,
        rows,
        months: Some([prev, this, next]),
        calendar_mode: Some(mode_control),
        days,
        undated: undated_button,
        today: today_cell,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fraction_stays_in_the_track_whatever_the_range() {
        assert_eq!(fraction(150, 100, 200), 0.5);
        assert_eq!(fraction(100, 100, 200), 0.0);
        assert_eq!(fraction(200, 100, 200), 1.0);
        // Outside the range: clamped to its ends.
        assert_eq!(fraction(0, 100, 200), 0.0);
        assert_eq!(fraction(u64::MAX, 100, 200), 1.0);
        // An empty or reversed range (from >= to): no NaN, no panic.
        for (at, from, to) in [
            (100, 100, 100),
            (5, 100, 50),
            (0, 0, 0),
            (1, 0, 1),
            (2, 0, 1),
        ] {
            let f = fraction(at, from, to);
            assert!((0.0..=1.0).contains(&f), "{at} {from} {to}: {f}");
        }
    }

    #[test]
    fn a_bar_is_at_least_the_minimum_and_inside_the_track() {
        // A long run: as it is.
        assert_eq!(bar(0.25, 0.75), (0.25, 0.5));
        assert_eq!(bar(0.0, 1.0), (0.0, 1.0));
        // No length, or an end before its start: the minimum, where it began.
        assert_eq!(bar(0.5, 0.5), (0.5, MIN_BAR));
        assert_eq!(bar(0.5, 0.494), (0.5, MIN_BAR));
        assert_eq!(bar(0.5, -0.494), (0.5, MIN_BAR));
        // Started just now, at the right edge: moved in to stay visible.
        let (left, width) = bar(1.0, 1.0);
        assert_eq!(width, MIN_BAR);
        assert!(left + width <= 1.0 + f32::EPSILON && left >= 0.0);
        // Wider than the track can never be.
        assert_eq!(bar(-0.5, 1.5), (0.0, 1.0));
    }
}
