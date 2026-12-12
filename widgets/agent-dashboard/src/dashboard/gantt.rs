//! Full-screen Timeline / Gantt tab: concurrency & human-wait congestion chart
//! synced above an expanded per-worker Gantt view with time scale selection.

use noa_gpui_core::style::{
    AlignItems, FlexDirection, FlexWrap, JustifyContent, Rect as LayoutRect, Size as LayoutSize,
    auto, length, percent,
};
use noa_gpui_core::widgets::{
    Chart, ChartSeries, Container, ControlSize, ScrollView, SegmentMode, SegmentedControl, Tone,
    Truncation,
};
use noa_gpui_core::{Role, Style, UiTree, WidgetId};
use noa_gpui_scene::Color;

use crate::chrome::controls::control_size;
use crate::chrome::text::{STRONG, Text};
use crate::fleet::{Grouping, Phase, Status, Worker, minutes_text, one_line};

use super::graph::mark;
use super::panel::group_header;
use super::style::{caption, fill_remaining, fixed_width, gap, ink, phase_mark, spacer};
use super::timeline::{LANE_SHARES, timeline_span};
use super::{Mark, Registry};

const CONCURRENCY_BUCKETS: usize = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum TimeScale {
    #[default]
    All,
    Hour,
    Quarter,
}

impl TimeScale {
    pub(super) const ALL: [TimeScale; 3] = [TimeScale::All, TimeScale::Hour, TimeScale::Quarter];

    pub(super) fn title(self) -> &'static str {
        match self {
            TimeScale::All => "全期間",
            TimeScale::Hour => "60 分",
            TimeScale::Quarter => "15 分",
        }
    }

    pub(super) fn window_minutes(self, full_span: f64) -> f64 {
        match self {
            TimeScale::All => full_span,
            TimeScale::Hour => 60.0,
            TimeScale::Quarter => 15.0,
        }
    }
}

/// Concurrency series over `CONCURRENCY_BUCKETS` time slices ending at "now".
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Concurrency {
    pub(super) running: Vec<f64>,
    pub(super) waiting: Vec<f64>,
    pub(super) peak_running: usize,
    pub(super) peak_waiting: usize,
}

/// Samples each worker's phase timeline across `CONCURRENCY_BUCKETS` points in
/// `[now - span, now]`.
pub(super) fn compute_concurrency(workers: &[&Worker], span: f64) -> Concurrency {
    let mut running = vec![0.0; CONCURRENCY_BUCKETS];
    let mut waiting = vec![0.0; CONCURRENCY_BUCKETS];
    if span <= 0.0 || workers.is_empty() {
        return Concurrency {
            running,
            waiting,
            peak_running: 0,
            peak_waiting: 0,
        };
    }
    let step = span / CONCURRENCY_BUCKETS as f64;
    for worker in workers {
        let total = worker.total_minutes();
        let start = span - total;
        for bucket in 0..CONCURRENCY_BUCKETS {
            let t = (bucket as f64 + 0.5) * step;
            if t < start {
                continue;
            }
            let offset = t - start;
            if let Some(phase) = phase_at(worker, offset) {
                match phase {
                    Phase::Running => running[bucket] += 1.0,
                    Phase::Permission | Phase::Input => waiting[bucket] += 1.0,
                    Phase::Quiet | Phase::Ended => {}
                }
            }
        }
    }
    let peak_running = running.iter().copied().fold(0.0_f64, f64::max) as usize;
    let peak_waiting = waiting.iter().copied().fold(0.0_f64, f64::max) as usize;
    Concurrency {
        running,
        waiting,
        peak_running,
        peak_waiting,
    }
}

fn phase_at(worker: &Worker, offset_from_start: f64) -> Option<Phase> {
    let mut cursor = 0.0;
    for (phase, mins) in &worker.phases {
        let dur = mins.max(0.0);
        if offset_from_start <= cursor + dur {
            return Some(*phase);
        }
        cursor += dur;
    }
    worker.phases.last().map(|(p, _)| *p)
}

/// Clips a worker's phases to the trailing `window` minutes ending at "now".
fn clipped_phases(worker: &Worker, window: f64) -> Vec<(Phase, f64)> {
    let total = worker.total_minutes();
    let mut drop_before = (total - window).max(0.0);
    let mut out = Vec::new();
    for &(phase, mins) in &worker.phases {
        let dur = mins.max(0.0);
        if drop_before >= dur {
            drop_before -= dur;
            continue;
        }
        let kept = dur - drop_before;
        drop_before = 0.0;
        if kept > 0.0 {
            out.push((phase, kept));
        }
    }
    out
}

/// What a timeline lane's label column (its mark, label and kind) takes at
/// 100 % text, and its totals column: every lane gives them the same room,
/// so every track starts and ends at the same x and one time scale holds
/// across the lanes.
const LABEL_WIDTH: f32 = 190.0;
const STATS_WIDTH: f32 = 150.0;
/// The least a track keeps when the window is narrow: the columns beside it
/// give way first, the same in every lane.
const TRACK_MIN_WIDTH: f32 = 96.0;

/// The timeline tab's own controls (`Registry`): its time scale and its
/// grouping, which orders this tab's lanes only.
pub(super) struct Controls {
    pub(super) scale: WidgetId,
    pub(super) grouping: WidgetId,
}

/// Builds the full-body Timeline / Gantt tab into `body`: a toolbar (title,
/// scale, grouping, legend, span) that wraps rather than cut, the running
/// and waiting concurrency cards, then one lane per worker.
pub(super) fn build(
    tree: &mut UiTree,
    body: WidgetId,
    workers: &[&Worker],
    grouping: Grouping,
    scale: TimeScale,
    reg: &mut Registry,
) -> Controls {
    let theme = tree.theme().clone();
    let shell = tree.insert(
        Some(body),
        Container::new(Style {
            flex_direction: FlexDirection::Column,
            gap: gap(10.0),
            padding: LayoutRect::length(crate::appearance::space(12.0)),
            ..fill_remaining()
        })
        .background(Role::Surface)
        .border(1.0, Role::Separator)
        .radius(12.0),
    );

    let full_span = timeline_span(workers);
    let span = scale.window_minutes(full_span);

    let toolbar = tree.insert(
        Some(shell),
        Container::wrapping_row(12.0, 6.0)
            .align_items(AlignItems::CENTER)
            .gap(crate::appearance::space(12.0)),
    );
    tree.insert(Some(toolbar), Text::Heading.label("タイムライン・並列度"));
    let selected_idx = TimeScale::ALL.iter().position(|s| *s == scale).unwrap_or(0);
    let scale_control = tree.insert(
        Some(toolbar),
        SegmentedControl::new(TimeScale::ALL.map(TimeScale::title), SegmentMode::SelectOne)
            .with_selected(&[selected_idx])
            .control_size(control_size(ControlSize::Small)),
    );
    let group = tree.insert(
        Some(toolbar),
        Container::row()
            .align_items(AlignItems::CENTER)
            .gap(crate::appearance::space(6.0)),
    );
    caption(tree, group, "グループ");
    let at = Grouping::ALL
        .iter()
        .position(|g| *g == grouping)
        .unwrap_or(0);
    let grouping_control = tree.insert(
        Some(group),
        SegmentedControl::new(Grouping::ALL.map(Grouping::title), SegmentMode::SelectOne)
            .with_selected(&[at])
            .control_size(control_size(ControlSize::Small)),
    );
    let legend = tree.insert(
        Some(toolbar),
        Container::wrapping_row(10.0, 4.0).align_items(AlignItems::CENTER),
    );
    for phase in Phase::LEGEND {
        let item = tree.insert(
            Some(legend),
            Container::row()
                .align_items(AlignItems::CENTER)
                .gap(crate::appearance::space(4.0)),
        );
        swatch(tree, item, phase_mark(&theme, phase));
        caption(tree, item, phase.title());
    }
    let controls = Controls {
        scale: scale_control,
        grouping: grouping_control,
    };

    if workers.is_empty() {
        caption(tree, shell, "表示するワーカーがありません");
        return controls;
    }

    // The cards and the lanes scroll together: a short window reaches the
    // lanes past the cards.
    let content = tree.insert(
        Some(shell),
        ScrollView::new(Style {
            flex_direction: FlexDirection::Column,
            gap: gap(10.0),
            ..fill_remaining()
        }),
    );

    // Concurrency & congestion summary strip: side by side, or one above
    // the other where the window is narrow.
    let conc = compute_concurrency(workers, span);
    let chart_row = tree.insert(
        Some(content),
        Container::new(Style {
            flex_direction: FlexDirection::Row,
            flex_wrap: FlexWrap::Wrap,
            align_items: AlignItems::STRETCH,
            gap: gap(12.0),
            flex_shrink: 0.0,
            ..Default::default()
        }),
    );
    concurrency_card(
        tree,
        chart_row,
        Concurrent {
            title: "同時稼働数（実行中）",
            peak: conc.peak_running,
            values: conc.running,
            tone: Tone::Success,
            mark: phase_mark(&theme, Phase::Running),
            span,
        },
    );
    concurrency_card(
        tree,
        chart_row,
        Concurrent {
            title: "人待ち渋滞数（承認・入力待ち）",
            peak: conc.peak_waiting,
            values: conc.waiting,
            tone: Tone::Warning,
            mark: phase_mark(&theme, Phase::Input),
            span,
        },
    );

    let lanes = tree.insert(
        Some(content),
        Container::new(Style {
            flex_direction: FlexDirection::Column,
            gap: gap(6.0),
            flex_shrink: 0.0,
            ..Default::default()
        }),
    );
    axis_row(tree, lanes, span);

    for (name, group) in grouping.split(workers.iter().copied()) {
        if let Some(name) = name {
            group_header(tree, lanes, name, group.len());
        }
        for worker in group {
            gantt_row(tree, lanes, worker, span, reg);
        }
    }

    controls
}

fn swatch(tree: &mut UiTree, parent: WidgetId, color: Color) {
    let side = crate::appearance::font(10.0);
    tree.insert(
        Some(parent),
        Container::new(Style {
            flex_shrink: 0.0,
            ..Default::default()
        })
        .width(side)
        .height(side)
        .background(color)
        .radius(2.0),
    );
}

/// The lanes' time axis, laid out as a lane is so its ends meet the tracks':
/// how long ago the span starts, and now.
fn axis_row(tree: &mut UiTree, lanes: WidgetId, span: f64) {
    let row = tree.insert(
        Some(lanes),
        Container::new(Style {
            flex_direction: FlexDirection::Row,
            align_items: AlignItems::CENTER,
            gap: gap(10.0),
            padding: LayoutRect {
                left: length(LANE_PAD + 1.0),
                right: length(LANE_PAD + 1.0),
                top: length(0.0),
                bottom: length(0.0),
            },
            flex_shrink: 0.0,
            ..Default::default()
        }),
    );
    tree.insert(Some(row), Container::new(column(LABEL_WIDTH, 1.0)));
    let track = tree.insert(Some(row), Container::new(track_style()));
    caption(tree, track, format!("← {}前", minutes_text(span)));
    spacer(tree, track);
    caption(tree, track, "いま →");
    tree.insert(Some(row), Container::new(column(STATS_WIDTH, 1.0)));
}

/// A lane's track: what is left beside its columns, never under
/// `TRACK_MIN_WIDTH`.
fn track_style() -> Style {
    Style {
        flex_direction: FlexDirection::Row,
        align_items: AlignItems::CENTER,
        min_size: LayoutSize {
            width: length(crate::appearance::font(TRACK_MIN_WIDTH)),
            height: auto(),
        },
        flex_grow: 1.0,
        flex_basis: length(0.0),
        ..Default::default()
    }
}

/// A lane's padding at either end.
const LANE_PAD: f32 = 8.0;

/// One concurrency card: what it counts, its peak, its samples, and the
/// tone and mark its peak and line are drawn in.
struct Concurrent {
    title: &'static str,
    peak: usize,
    values: Vec<f64>,
    tone: Tone,
    mark: Color,
    span: f64,
}

fn concurrency_card(tree: &mut UiTree, parent: WidgetId, card: Concurrent) {
    let Concurrent {
        title,
        peak,
        values,
        tone,
        mark,
        span,
    } = card;
    let theme = tree.theme().clone();
    let card = tree.insert(
        Some(parent),
        Container::new(Style {
            flex_direction: FlexDirection::Column,
            gap: gap(6.0),
            padding: LayoutRect {
                left: length(12.0),
                right: length(12.0),
                top: length(8.0),
                bottom: length(8.0),
            },
            flex_grow: 1.0,
            flex_shrink: 1.0,
            flex_basis: length(crate::appearance::font(CARD_BASIS)),
            min_size: LayoutSize {
                width: length(0.0),
                height: auto(),
            },
            ..Default::default()
        })
        .background(Role::SurfaceAlt)
        .border(1.0, Role::Separator)
        .radius(8.0),
    );
    let head = tree.insert(
        Some(card),
        Container::row()
            .align_items(AlignItems::CENTER)
            .gap(crate::appearance::space(8.0)),
    );
    swatch(tree, head, mark);
    let slot = tree.insert(Some(head), Container::new(fill_remaining()));
    tree.insert(
        Some(slot),
        Text::Note.label(title).truncation(Truncation::Tail),
    );
    let peak_text = format!("最大 {peak} 体");
    let peak_label = tree.insert(
        Some(head),
        Text::Body
            .label(peak_text.clone())
            .weight(STRONG)
            .color(ink(&theme, Some(tone))),
    );
    tree.set_accessible_label(peak_label, format!("{title} {peak_text}"));
    tree.insert(
        Some(card),
        Chart::line(vec![String::new(); values.len()])
            .series(ChartSeries::new(title, values).color(mark))
            .sparkline()
            .height(44.0),
    );
    let axis = tree.insert(Some(card), Container::row());
    caption(tree, axis, format!("{}前", minutes_text(span)));
    spacer(tree, axis);
    caption(tree, axis, "いま");
}

/// The least a concurrency card asks for before the two stack.
const CARD_BASIS: f32 = 200.0;

/// What a lane's totals say: how long the worker ran in the window's
/// span, and how long it waited on a person in all — in the warning ink
/// only while it waits now.
fn lane_stats(worker: &Worker) -> (String, Option<String>) {
    let waited = worker.minutes_where(Phase::waits_on_a_person);
    let wait = (waited > 0.0).then(|| format!("累計待ち {}", minutes_text(waited)));
    (minutes_text(worker.total_minutes()), wait)
}

/// What a lane is named by for assistive technology: the worker, its state,
/// its run time and waits, and how its time went phase by phase.
pub(super) fn lane_name(worker: &Worker) -> String {
    let (total, wait) = lane_stats(worker);
    let phases = worker
        .phases
        .iter()
        .filter(|(_, minutes)| *minutes > 0.0)
        .map(|(phase, minutes)| format!("{} {}", phase.title(), minutes_text(*minutes)))
        .collect::<Vec<_>>()
        .join(" → ");
    let parts = [
        one_line(&worker.label),
        worker.status().title().to_owned(),
        format!("計 {total}"),
        wait.unwrap_or_default(),
        phases,
    ];
    parts
        .iter()
        .filter(|p| !p.is_empty())
        .cloned()
        .collect::<Vec<_>>()
        .join("、")
}

fn gantt_row(tree: &mut UiTree, lanes: WidgetId, worker: &Worker, span: f64, reg: &mut Registry) {
    let theme = tree.theme().clone();
    let (symbol, color) = mark(&theme, worker);
    let row = tree.insert(
        Some(lanes),
        Container::new(Style {
            flex_direction: FlexDirection::Row,
            align_items: AlignItems::CENTER,
            gap: gap(10.0),
            padding: LayoutRect {
                left: length(LANE_PAD),
                right: length(LANE_PAD),
                top: length(5.0),
                bottom: length(5.0),
            },
            flex_shrink: 0.0,
            ..Default::default()
        })
        .background(Role::SurfaceAlt)
        .border(1.0, Role::Separator)
        .radius(6.0)
        .focus_group(true),
    );
    tree.set_accessible_label(row, lane_name(worker));
    reg.marks.push((row, worker.pane, Mark::Lane));

    let label = tree.insert(Some(row), Container::new(column(LABEL_WIDTH, 1.0)));
    let head = tree.insert(
        Some(label),
        Container::row()
            .align_items(AlignItems::CENTER)
            .gap(crate::appearance::space(6.0)),
    );
    let symbol_slot = tree.insert(
        Some(head),
        Container::new(fixed_width(crate::appearance::font(SYMBOL_WIDTH)))
            .align_items(AlignItems::CENTER),
    );
    tree.insert(
        Some(symbol_slot),
        Text::Body.label(symbol).weight(STRONG).color(color),
    );
    let name = tree.insert(Some(head), Container::new(shrinking(1.0)));
    tree.insert(
        Some(name),
        Text::Body
            .label(one_line(&worker.label))
            .weight(STRONG)
            .truncation(Truncation::Tail),
    );
    let kind = tree.insert(Some(head), Container::new(shrinking(4.0)));
    tree.insert(
        Some(kind),
        Text::Note
            .label(one_line(&worker.kind))
            .truncation(Truncation::Tail),
    );

    let track = tree.insert(
        Some(row),
        Container::new(Style {
            size: LayoutSize {
                width: auto(),
                height: length(crate::appearance::font(18.0)),
            },
            ..track_style()
        })
        .background(Role::Background)
        .border(1.0, Role::Separator)
        .radius(4.0)
        .clip(true),
    );
    let phases = clipped_phases(worker, span);
    let shown_total: f64 = phases.iter().map(|(_, m)| *m).sum();
    let scale = if span > 0.0 { LANE_SHARES / span } else { 0.0 };
    let segment = |minutes: f64| Style {
        flex_grow: (minutes * scale) as f32,
        flex_basis: length(0.0),
        size: LayoutSize {
            width: auto(),
            height: percent(1.0),
        },
        ..Default::default()
    };
    let before = (span - shown_total).max(0.0);
    if before > 0.0 {
        tree.insert(Some(track), Container::new(segment(before)));
    }
    for (phase, minutes) in phases {
        tree.insert(
            Some(track),
            Container::new(segment(minutes)).background(phase_mark(&theme, phase)),
        );
    }

    let (total, wait) = lane_stats(worker);
    let stats = tree.insert(
        Some(row),
        Container::new(Style {
            justify_content: JustifyContent::END,
            align_items: AlignItems::CENTER,
            gap: gap(6.0),
            ..column(STATS_WIDTH, 1.0)
        }),
    );
    let total_slot = tree.insert(Some(stats), Container::new(shrinking(0.0)));
    caption(tree, total_slot, total);
    if let Some(wait) = wait {
        let waits_now = matches!(worker.status(), Status::Approval | Status::Input);
        let tone = waits_now.then_some(Tone::Warning);
        let slot = tree.insert(Some(stats), Container::new(shrinking(1.0)));
        let label = Text::Note
            .label(wait)
            .color(ink(&theme, tone))
            .truncation(Truncation::Tail);
        tree.insert(
            Some(slot),
            if waits_now {
                label.weight(STRONG)
            } else {
                label
            },
        );
    }
}

/// The room a lane's symbol takes at 100 % text: the same in every lane.
const SYMBOL_WIDTH: f32 = 14.0;

/// A lane column `width` wide at 100 % text that gives way by `shrink`
/// (the same in every lane), its content cut rather than drawn past it.
fn column(width: f32, shrink: f32) -> Style {
    Style {
        flex_direction: FlexDirection::Row,
        flex_grow: 0.0,
        flex_shrink: shrink,
        flex_basis: length(crate::appearance::font(width)),
        min_size: LayoutSize {
            width: length(0.0),
            height: auto(),
        },
        ..Default::default()
    }
}

/// A slot that gives way by `shrink` and holds a label cut at its edge.
fn shrinking(shrink: f32) -> Style {
    Style {
        flex_shrink: shrink,
        min_size: LayoutSize {
            width: length(0.0),
            height: auto(),
        },
        ..Default::default()
    }
}
