//! The worker list (dashboard-worker-list AC1–AC8): one row per worker
//! pane, what waits on a person first. A pane can be given more tasks: a
//! row counts panes, not tasks or jobs done.
//!
//! `rows` decides who is in a scope and in what order; `build` lays the
//! list out (its toolbar, then one fixed-height row per worker). The order
//! is decided only when the list is built: `Dashboard::refresh` updates a
//! row's time texts in place (`Pulse::RowTime`, `Pulse::RowFolded`) and
//! moves nothing, so a clock tick never reorders the rows.

use noa_gpui_core::style::{
    AlignItems, FlexDirection, Rect as LayoutRect, Size as LayoutSize, auto, length,
};
use noa_gpui_core::widgets::{
    Container, ControlSize, EmptyState, Label, SegmentMode, SegmentedControl, Tone, Truncation,
};
use noa_gpui_core::{Role, Style, Theme, UiTree, WidgetId};

use crate::chrome::controls::control_size;
use crate::chrome::destructive;
use crate::chrome::emphasis::{self, Emphasis};
use crate::chrome::look::{Look, state_mark};
use crate::chrome::tag::Tag;
use crate::chrome::text::Text;
use crate::fleet::{Fleet, Scope, Status, Worker, one_line};

use super::filter::Filter;
use super::pager::ListParts;
use super::panel::{card_list, indicator, mark_card};
use super::style::{fill_remaining, fixed_width, gap, joined, spacer};
use super::{Pulse, Registry, RowConfirm, View};

/// Every row's height at 100 % text, whatever its texts: 14 px and 12 px
/// lines in 8 px of padding above and below.
const ROW_HEIGHT: f32 = 60.0;
const ROW_GAP: f32 = 4.0;
const ROW_PADDING: f32 = 12.0;
const COLUMN_GAP: f32 = 12.0;
const STATUS_WIDTH: f32 = 112.0;
const META_WIDTH: f32 = 168.0;
const ACTION_WIDTH: f32 = 104.0;
const TASK_MIN_WIDTH: f32 = 280.0;
const FOLDED_STATUS_WIDTH: f32 = 76.0;
const FOLDED_ACTION_WIDTH: f32 = 88.0;
const PANEL_PADDING: f32 = 10.0;

pub(super) fn row_height() -> f32 {
    crate::appearance::font(ROW_HEIGHT)
}

/// The narrowest the list may be beside the drawer: a folded row's task at
/// its least and its button, in the panel. Narrower, the drawer takes the
/// list's place (`Dashboard::drawer_fit`).
pub(super) fn min_width() -> f32 {
    let font = crate::appearance::font;
    let space = crate::appearance::space;
    font(TASK_MIN_WIDTH)
        + font(FOLDED_ACTION_WIDTH)
        + space(COLUMN_GAP)
        + 2.0 * ROW_PADDING
        + 2.0 * space(PANEL_PADDING)
}

pub(super) fn folds(width: f32) -> bool {
    let font = crate::appearance::font;
    let columns = font(STATUS_WIDTH) + font(META_WIDTH) + font(ACTION_WIDTH);
    let gaps = crate::appearance::space(COLUMN_GAP) * 3.0 + 2.0 * ROW_PADDING;
    width < columns + gaps + font(TASK_MIN_WIDTH)
}

pub(super) fn status_look(status: Status) -> Look {
    let tone = match status {
        Status::Approval | Status::Input => Tone::Warning,
        Status::Failed => Tone::Critical,
        Status::Running | Status::Ended => Tone::Neutral,
    };
    Look::new(tone, status.title())
}

/// The qualifier of a worker whose pane is gone, rebuilt from its journal.
pub(super) const CLOSED_TAG: &str = "閉じた";
/// What a row says in place of a task never sent (never the label: the
/// label has its own column).
pub(super) const NO_TASK: &str = "作業内容未取得";
/// The action that ends a worker's pane, at rest and waiting for the press
/// that confirms it (the row's and the drawer's, and X).
pub(super) const END_PANE: &str = "ペインを終了";
pub(super) const END_PANE_ARMED: &str = "本当にペインを終了";
/// What takes a waiting close back, beside the row's armed button.
pub(super) const KEEP_PANE: &str = "取消";

/// The bulk close's label (⇧X): how many of the 終了 list's open panes it
/// ends, at rest and waiting for its confirming press.
pub(super) fn end_ended_title(count: usize, armed: bool) -> String {
    if armed {
        format!("本当に {count} 件のペインを終了")
    } else {
        format!("完了したペインを終了（{count} 件）")
    }
}

/// The accessible name of the 取消 beside an armed bulk close.
pub(super) fn keep_ended_name(count: usize) -> String {
    format!("{count} 件のペインの終了を{KEEP_PANE}")
}

/// How the journal names a parent whose pane is gone (`live::journal`).
const CLOSED_PARENT: &str = "閉じた親";

/// The one thing a row's button does (AC8).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RowAction {
    /// An approval: focus the pane (nothing approves from here).
    OpenPane,
    /// An input: the drawer, with its send field focused.
    StartSend,
    /// The drawer.
    Detail,
    /// The drawer, with the result file read.
    Result,
}

impl RowAction {
    pub(super) fn of(worker: &Worker) -> Self {
        match worker.status() {
            Status::Approval => RowAction::OpenPane,
            Status::Input => RowAction::StartSend,
            Status::Failed | Status::Running => RowAction::Detail,
            Status::Ended if worker.result.is_some() => RowAction::Result,
            Status::Ended => RowAction::Detail,
        }
    }

    pub(super) fn title(self, status: Status) -> &'static str {
        match (self, status) {
            (RowAction::OpenPane, _) => "承認画面へ",
            (RowAction::StartSend, _) => "入力する",
            (RowAction::Result, _) => "結果を見る",
            (RowAction::Detail, Status::Failed) => "確認する",
            (RowAction::Detail, _) => "詳細",
        }
    }
}

/// The workers of `scope` the filter shows, in the list's order. 現在 and
/// 要対応: what needs attention first, by status (approval, input,
/// failure), the longest wait first, then the pane; then what runs, by its
/// parent group (in the order of `fleet.orchestrators`), the earliest
/// started first (unknown starts last), then the pane. 終了: the open
/// workers that ended, then the closed ones, each in the fleet's order
/// (closed ones come newest-ended first).
pub(super) fn rows<'a>(fleet: &'a Fleet, scope: Scope, filter: &Filter) -> Vec<&'a Worker> {
    let mut rows: Vec<&Worker> = fleet
        .workers
        .iter()
        .filter(|w| w.in_scope(scope) && filter.matches(w))
        .collect();
    let group = |w: &Worker| {
        let at = fleet
            .orchestrators
            .iter()
            .position(|o| o.name == w.orchestrator && o.pane == w.orchestrator_pane);
        at.unwrap_or(usize::MAX)
    };
    match scope {
        Scope::Current | Scope::Attention => rows.sort_by(|a, b| {
            let rank = a.status().rank().cmp(&b.status().rank());
            let order = if a.needs_attention() {
                b.wait_minutes.total_cmp(&a.wait_minutes)
            } else {
                let started = |w: &Worker| w.started_minutes.unwrap_or(f64::NEG_INFINITY);
                group(a)
                    .cmp(&group(b))
                    .then(started(b).total_cmp(&started(a)))
            };
            rank.then(order).then(a.pane.cmp(&b.pane))
        }),
        Scope::Ended => rows.sort_by_key(|w| w.is_closed()),
    }
    rows
}

/// How many workers the filter shows in each scope, in `Scope::ALL`
/// order: what the switch says, and the rows each view lays out.
pub(super) fn counts(fleet: &Fleet, filter: &Filter) -> [usize; 3] {
    Scope::ALL.map(|scope| {
        let shown = fleet.workers.iter().filter(|w| filter.matches(w));
        shown.filter(|w| w.in_scope(scope)).count()
    })
}

/// The workers that need attention but the filter hides (AC7).
pub(super) fn outside_attention(fleet: &Fleet, filter: &Filter) -> usize {
    let attention = fleet.workers.iter().filter(|w| w.needs_attention());
    attention.filter(|w| !filter.matches(w)).count()
}

pub(super) fn outside_text(n: usize) -> String {
    format!("絞り込み外に要対応{n}件")
}

/// What a view of `scope` says with no row: the filter's 該当なし, or the
/// scope's own words.
pub(super) fn empty_text(scope: Scope, filtering: bool) -> &'static str {
    match scope {
        _ if filtering => "該当なし",
        Scope::Current => "作業中のワーカーはいません",
        Scope::Attention => "要対応はありません",
        Scope::Ended => "終了したワーカーはありません",
    }
}

/// The row's qualifiers under its status: 閉じた, 結果あり. A quiet
/// worker's 出力なし N 分 is its time (`time_text`), said once.
pub(super) fn qualifiers(worker: &Worker) -> String {
    let closed = if worker.is_closed() { CLOSED_TAG } else { "" };
    let result = if worker.has_result {
        "結果あり"
    } else {
        ""
    };
    joined(&[closed, result], " · ")
}

/// The row's wait or last update: 「待ち …」 for one waiting on a person,
/// 「失敗から …」 for a failure (nothing waits there, the time runs from
/// the failure), else what the feed says of its output (`since`); 「—」
/// when unknown.
pub(super) fn time_text(worker: &Worker) -> String {
    let since = one_line(&worker.since);
    match since.as_str() {
        "" => "—".to_owned(),
        _ if worker.needs_attention() && worker.status() == Status::Failed => {
            format!("失敗から {since}")
        }
        _ if worker.needs_attention() => format!("待ち {since}"),
        _ => since,
    }
}

/// The row's second line: the latest report, then the parent. A parent
/// whose pane is gone is named 閉じた親 already, and takes no 親 before it.
pub(super) fn report_text(fleet: &Fleet, worker: &Worker) -> String {
    let name = fleet.parent_name(worker);
    let parent = if name.starts_with(CLOSED_PARENT) {
        name
    } else {
        format!("親 {name}")
    };
    joined(&[&one_line(&worker.detail), &parent], " · ")
}

/// What a row, and assistive technology, names a worker by: its label, its
/// state with the qualifiers, its wait or last update, and its task.
pub(super) fn row_name(worker: &Worker) -> String {
    let task = match worker.task.as_str() {
        "" => NO_TASK.to_owned(),
        task => one_line(task),
    };
    let time = time_text(worker);
    let time = if time == "—" { String::new() } else { time };
    joined(
        &[
            &one_line(&worker.label),
            worker.status().title(),
            &qualifiers(worker),
            &time,
            &task,
        ],
        "、",
    )
}

/// What a row's button is named by: its worker, then what it does
/// (「fix-tests の承認画面へ」), as several rows' buttons say the same.
pub(super) fn action_name(worker: &Worker, action: RowAction) -> String {
    format!(
        "{} の{}",
        one_line(&worker.label),
        action.title(worker.status())
    )
}

pub(super) fn folded_text(fleet: &Fleet, worker: &Worker) -> String {
    let agent = joined(&[&one_line(&worker.kind), &one_line(&worker.label)], " ");
    let report = report_text(fleet, worker);
    joined(&[&agent, &qualifiers(worker), &report], " · ")
}

/// The switch's segment titles: 「現在 N」「要対応 N」「終了 N」.
pub(super) fn scope_titles(counts: [usize; 3]) -> [String; 3] {
    std::array::from_fn(|at| format!("{} {}", Scope::ALL[at].title(), counts[at]))
}

/// Builds the list into `body`: a panel with the toolbar (the scope switch,
/// in 終了 the bulk close of `close_ended` (how many, whether armed), the
/// out-of-filter notice, the pager's indicator, 分析) and the rows of
/// `view.scope`.
pub(super) fn build(
    tree: &mut UiTree,
    body: WidgetId,
    fleet: &Fleet,
    view: &View,
    filter: &Filter,
    close_ended: Option<(usize, bool)>,
    reg: &mut Registry,
) {
    let folded = view.folded;
    let panel = tree.insert(
        Some(body),
        Container::new(Style {
            flex_direction: FlexDirection::Column,
            gap: gap(8.0),
            padding: LayoutRect::length(crate::appearance::space(PANEL_PADDING)),
            ..fill_remaining()
        })
        .background(Role::Surface)
        .border(1.0, Role::Separator)
        .radius(12.0),
    );
    let toolbar = tree.insert(
        Some(panel),
        Container::wrapping_row(10.0, 6.0)
            .align_items(AlignItems::CENTER)
            .gap(crate::appearance::space(10.0)),
    );
    let counts = counts(fleet, filter);
    let at = Scope::ALL
        .iter()
        .position(|s| *s == view.scope)
        .unwrap_or(0);
    let switch = tree.insert(
        Some(toolbar),
        SegmentedControl::new(scope_titles(counts), SegmentMode::SelectOne)
            .with_selected(&[at])
            .control_size(control_size(ControlSize::Small)),
    );
    reg.scope_control = Some(switch);
    if let Some((count, armed)) = close_ended {
        let id = tree.insert(
            Some(toolbar),
            destructive::button(end_ended_title(count, armed)).control_size(ControlSize::Small),
        );
        destructive::set_armed(tree, id, armed);
        reg.close_ended_button = Some((id, count));
        let cancel = tree.insert(
            Some(toolbar),
            emphasis::button(KEEP_PANE, Emphasis::Quiet).control_size(ControlSize::Small),
        );
        tree.set_accessible_label(cancel, keep_ended_name(count));
        tree.set_hidden(cancel, !armed);
        reg.close_ended_cancel = Some(cancel);
    }
    let outside = outside_attention(fleet, filter);
    if filter.active() && outside > 0 {
        let ink = Look::new(Tone::Warning, "").ink(tree.theme());
        let note = tree.insert(
            Some(toolbar),
            Text::Note
                .label(outside_text(outside))
                .weight(700)
                .color(ink),
        );
        reg.outside_note = Some(note);
        let clear = tree.insert(
            Some(toolbar),
            emphasis::button("絞り込みを解除", Emphasis::Normal).control_size(ControlSize::Small),
        );
        reg.clear_filter = Some(clear);
    }
    spacer(tree, toolbar);
    let indicator = indicator(tree, toolbar);
    reg.report_button = Some(tree.insert(
        Some(toolbar),
        emphasis::button("一覧を引継ぎ…", Emphasis::Normal).control_size(ControlSize::Small),
    ));
    reg.analysis_button = Some(tree.insert(
        Some(toolbar),
        emphasis::button("分析", Emphasis::Normal).control_size(ControlSize::Small),
    ));

    let list = card_list(tree, panel, ROW_GAP);
    let rows = rows(fleet, view.scope, filter);
    if rows.is_empty() {
        let mut state = EmptyState::new(empty_text(view.scope, filter.active())).width(480.0);
        if filter.active() {
            let query = one_line(&filter.query);
            state = state.message(format!("「{query}」に一致するワーカーはいません"));
            if reg.clear_filter.is_none() {
                state = state.action("絞り込みを解除");
            }
        }
        reg.clear_filter = reg.clear_filter.or(state.insert(tree, list).action);
    }
    reg.primary_fallback = rows
        .iter()
        .find(|worker| worker.needs_attention())
        .map(|worker| worker.pane);
    let items = rows
        .iter()
        .map(|worker| (row(tree, list, fleet, worker, folded, reg), worker.pane))
        .collect();
    reg.list = Some(ListParts {
        list,
        items,
        indicator,
    });
}

/// A row's column, `width` wide at 100 % text.
fn column(tree: &mut UiTree, row: WidgetId, width: f32) -> WidgetId {
    tree.insert(
        Some(row),
        Container::new(Style {
            flex_direction: FlexDirection::Column,
            gap: gap(2.0),
            min_size: LayoutSize {
                width: length(0.0),
                height: auto(),
            },
            ..fixed_width(crate::appearance::font(width))
        }),
    )
}

/// One line of a row's text, cut at its column's edge.
fn line(text: impl Into<String>, role: Text) -> Label {
    role.label(text).truncation(Truncation::Tail)
}

fn time_line(theme: &Theme, worker: &Worker) -> Label {
    let look = status_look(worker.status());
    let line = line(time_text(worker), Text::Note);
    if worker.needs_attention() {
        line.weight(700).color(look.ink(theme))
    } else {
        line
    }
}

/// One worker's row: 状態, 作業・最新の報告, エージェントと待ち／更新, 操作.
/// A focus group named by `row_name`, with the selection bar of a card; the
/// row registers itself for a click that selects it, its time texts for
/// `refresh`, and its button, which `Dashboard::paint_selection` fills on
/// the row it acts on.
fn row(
    tree: &mut UiTree,
    list: WidgetId,
    fleet: &Fleet,
    worker: &Worker,
    folded: bool,
    reg: &mut Registry,
) -> WidgetId {
    let pane = worker.pane;
    let status = worker.status();
    let theme = tree.theme().clone();
    let row = tree.insert(
        Some(list),
        Container::new(Style {
            flex_direction: FlexDirection::Row,
            align_items: AlignItems::CENTER,
            gap: gap(COLUMN_GAP),
            padding: LayoutRect {
                left: length(ROW_PADDING),
                right: length(ROW_PADDING),
                top: length(8.0),
                bottom: length(8.0),
            },
            size: LayoutSize {
                width: auto(),
                height: length(row_height()),
            },
            flex_shrink: 0.0,
            ..Default::default()
        })
        .background(Role::SurfaceAlt)
        .radius(8.0)
        .focus_group(true),
    );
    tree.set_accessible_label(row, row_name(worker));

    if folded {
        folded_columns(tree, row, &theme, fleet, worker, reg);
    } else {
        columns(tree, row, &theme, fleet, worker, reg);
    }

    let action = RowAction::of(worker);
    let action_width = if folded {
        FOLDED_ACTION_WIDTH
    } else {
        ACTION_WIDTH
    };
    let slot = tree.insert(
        Some(row),
        Container::new(Style {
            flex_direction: FlexDirection::Column,
            align_items: AlignItems::STRETCH,
            flex_shrink: 0.0,
            min_size: LayoutSize {
                width: length(crate::appearance::font(action_width)),
                height: auto(),
            },
            ..Default::default()
        }),
    );
    let button = tree.insert(
        Some(slot),
        emphasis::button(action.title(status), Emphasis::Normal).control_size(ControlSize::Small),
    );
    tree.set_accessible_label(button, action_name(worker, action));
    reg.row_actions.push((button, pane, action));
    if !worker.is_closed() {
        let pair = tree.insert(
            Some(slot),
            Container::row()
                .align_items(AlignItems::CENTER)
                .gap(crate::appearance::space(6.0)),
        );
        let confirm = tree.insert(
            Some(pair),
            destructive::button(END_PANE_ARMED).control_size(ControlSize::Small),
        );
        destructive::set_armed(tree, confirm, true);
        let label = one_line(&worker.label);
        tree.set_accessible_label(confirm, format!("{label} の{END_PANE_ARMED}"));
        let cancel = tree.insert(
            Some(pair),
            emphasis::button(KEEP_PANE, Emphasis::Quiet).control_size(ControlSize::Small),
        );
        tree.set_accessible_label(cancel, format!("{label} のペイン終了を{KEEP_PANE}"));
        tree.set_hidden(pair, true);
        reg.row_confirms.push(RowConfirm {
            pane,
            button,
            pair,
            confirm,
            cancel,
        });
    }
    reg.rows.push((row, pane));
    mark_card(tree, row, pane, reg);
    row
}

fn columns(
    tree: &mut UiTree,
    row: WidgetId,
    theme: &Theme,
    fleet: &Fleet,
    worker: &Worker,
    reg: &mut Registry,
) {
    let pane = worker.pane;
    let status = worker.status();
    let state = column(tree, row, STATUS_WIDTH);
    status_mark(tree, state, theme, status);
    let qualifiers = qualifiers(worker);
    if !qualifiers.is_empty() {
        tree.insert(Some(state), line(qualifiers, Text::Note));
    }

    let work = work_column(tree, row);
    tree.insert(Some(work), task_line(worker));
    tree.insert(Some(work), line(report_text(fleet, worker), Text::Note));

    let meta = column(tree, row, META_WIDTH);
    let agent = tree.insert(
        Some(meta),
        Container::new(Style {
            flex_direction: FlexDirection::Row,
            align_items: AlignItems::CENTER,
            gap: gap(6.0),
            min_size: LayoutSize {
                width: length(0.0),
                height: auto(),
            },
            ..Default::default()
        })
        .clip(true),
    );
    tree.insert(
        Some(agent),
        Tag::new(one_line(&worker.kind)).tone(Tone::Neutral),
    );
    let label_slot = tree.insert(Some(agent), Container::new(fill_remaining()));
    tree.insert(
        Some(label_slot),
        line(one_line(&worker.label), Text::Note).color(Role::Text),
    );
    let id = tree.insert(Some(meta), time_line(theme, worker));
    reg.pulses.push((id, Pulse::RowTime(pane)));
}

fn folded_columns(
    tree: &mut UiTree,
    row: WidgetId,
    theme: &Theme,
    fleet: &Fleet,
    worker: &Worker,
    reg: &mut Registry,
) {
    let pane = worker.pane;
    let work = work_column(tree, row);
    let first = tree.insert(Some(work), line_row());
    let status = tree.insert(
        Some(first),
        Container::new(fixed_width(crate::appearance::font(FOLDED_STATUS_WIDTH))),
    );
    status_mark(tree, status, theme, worker.status());
    let task = tree.insert(Some(first), Container::new(fill_remaining()));
    tree.insert(Some(task), task_line(worker));
    let second = tree.insert(Some(work), line_row());
    let id = tree.insert(Some(second), time_line(theme, worker));
    reg.pulses.push((id, Pulse::RowTime(pane)));
    let rest = tree.insert(Some(second), Container::new(fill_remaining()));
    let id = tree.insert(Some(rest), line(folded_text(fleet, worker), Text::Note));
    reg.pulses.push((id, Pulse::RowFolded(pane)));
}

/// A row's state: a tag in the warning or critical tone for one that waits
/// on a person, else the muted word (`state_mark`).
fn status_mark(tree: &mut UiTree, parent: WidgetId, theme: &Theme, status: Status) {
    let look = status_look(status);
    if look.needs_attention() {
        let slot = tree.insert(Some(parent), Container::row());
        state_mark(tree, slot, look);
    } else {
        tree.insert(
            Some(parent),
            look.text(theme, Text::Body).truncation(Truncation::Tail),
        );
    }
}

fn work_column(tree: &mut UiTree, row: WidgetId) -> WidgetId {
    tree.insert(
        Some(row),
        Container::new(Style {
            flex_direction: FlexDirection::Column,
            gap: gap(2.0),
            ..fill_remaining()
        }),
    )
}

fn line_row() -> Container {
    Container::new(Style {
        flex_direction: FlexDirection::Row,
        align_items: AlignItems::BASELINE,
        gap: gap(8.0),
        ..Default::default()
    })
}

fn task_line(worker: &Worker) -> Label {
    match worker.task.as_str() {
        "" => line(NO_TASK, Text::Body).color(Role::Muted),
        task => line(one_line(task), Text::Body),
    }
}
