//! Analytics tab: fleet KPIs, phase time breakdown, aggregate output
//! throughput, per-agent/model comparison, and wait-time bottleneck ranking.

use std::collections::BTreeMap;

use noa_gpui_core::style::{
    AlignItems, FlexDirection, FlexWrap, JustifyContent, Rect as LayoutRect, Size as LayoutSize,
    auto, length, percent,
};
use noa_gpui_core::widgets::{
    Chart, ChartSeries, Container, ScrollView, TagStyle, Tone, Truncation,
};
use noa_gpui_core::{Role, Style, UiTree, WidgetId};
use noa_gpui_scene::Color;

use crate::chrome::tag::Tag;
use crate::chrome::text::{STRONG, Text};
use crate::fleet::{Phase, State, Status, Worker, minutes_text, one_line};

use super::graph::mark;
use super::list::time_text;
use super::style::{caption, fill_remaining, gap, ink, joined, phase_mark, spacer};
use super::{Mark, Registry};

/// Summary metrics computed over the currently filtered workers.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct FleetMetrics {
    pub(super) total: usize,
    pub(super) running: usize,
    pub(super) waiting: usize,
    pub(super) finished: usize,
    pub(super) error: usize,
    pub(super) quiet: usize,
    pub(super) total_minutes: f64,
    pub(super) waited_minutes: f64,
    pub(super) wait_ratio_pct: f64,
    pub(super) avg_took_minutes: Option<f64>,
    pub(super) results_count: usize,
    pub(super) phase_minutes: [(Phase, f64); 5],
    pub(super) throughput: Vec<f64>,
}

pub(super) fn compute_metrics(workers: &[&Worker]) -> FleetMetrics {
    let total = workers.len();
    let running = workers.iter().filter(|w| w.state == State::Running).count();
    let waiting = workers.iter().filter(|w| w.needs_attention()).count();
    let finished = workers
        .iter()
        .filter(|w| w.state == State::Finished)
        .count();
    let error = workers.iter().filter(|w| w.state == State::Error).count();
    let quiet = workers.iter().filter(|w| w.quiet).count();

    let mut phase_minutes = [
        (Phase::Running, 0.0),
        (Phase::Quiet, 0.0),
        (Phase::Permission, 0.0),
        (Phase::Input, 0.0),
        (Phase::Ended, 0.0),
    ];
    for worker in workers {
        for (phase, mins) in &mut phase_minutes {
            *mins += worker.minutes_where(|p| p == *phase);
        }
    }
    let total_minutes: f64 = phase_minutes.iter().map(|(_, m)| *m).sum();
    let waited_minutes: f64 = phase_minutes
        .iter()
        .filter(|(p, _)| p.waits_on_a_person())
        .map(|(_, m)| *m)
        .sum();
    let wait_ratio_pct = if total_minutes > 0.0 {
        (waited_minutes / total_minutes) * 100.0
    } else {
        0.0
    };

    let tooks: Vec<f64> = workers
        .iter()
        .filter(|w| w.state == State::Finished)
        .filter_map(|w| w.took_minutes)
        .collect();
    let avg_took_minutes =
        (!tooks.is_empty()).then(|| tooks.iter().sum::<f64>() / tooks.len() as f64);
    let results_count = workers.iter().filter(|w| w.has_result).count();

    let max_len = workers
        .iter()
        .map(|w| w.lines_per_tick.len())
        .max()
        .unwrap_or(0);
    let mut throughput = vec![0.0; max_len];
    for worker in workers {
        let offset = max_len.saturating_sub(worker.lines_per_tick.len());
        for (i, v) in worker.lines_per_tick.iter().enumerate() {
            throughput[offset + i] += *v;
        }
    }

    FleetMetrics {
        total,
        running,
        waiting,
        finished,
        error,
        quiet,
        total_minutes,
        waited_minutes,
        wait_ratio_pct,
        avg_took_minutes,
        results_count,
        phase_minutes,
        throughput,
    }
}

/// The least a KPI card, and a wide card, asks for before the cards of its
/// row wrap onto the next line (at 100 % text).
const KPI_BASIS: f32 = 200.0;
const CARD_BASIS: f32 = 340.0;
/// How many workers the ranking lists before it counts the rest.
const RANKED: usize = 8;

/// Builds the full-body Analytics tab into `body`.
pub(super) fn build(
    tree: &mut UiTree,
    body: WidgetId,
    workers: &[&Worker],
    output_caption: &str,
    filtering: bool,
    reg: &mut Registry,
) {
    let scroll = tree.insert(
        Some(body),
        ScrollView::new(Style {
            flex_direction: FlexDirection::Column,
            gap: gap(12.0),
            ..fill_remaining()
        }),
    );

    if workers.is_empty() {
        let card = surface_card(tree, scroll, Style::default());
        let msg = if filtering {
            "絞り込み条件に一致するワーカーがありません"
        } else {
            "集計対象のワーカーがありません"
        };
        caption(tree, card, msg);
        return;
    }

    let metrics = compute_metrics(workers);

    // Row 1: 4 KPI cards in two pairs: four to a line, two and two where
    // the window is narrow, one to a line where it is narrower still.
    let kpi_row = card_row(tree, scroll);
    let pair_style = || Style {
        flex_direction: FlexDirection::Row,
        flex_wrap: FlexWrap::Wrap,
        align_items: AlignItems::STRETCH,
        gap: gap(12.0),
        flex_grow: 1.0,
        flex_shrink: 1.0,
        flex_basis: length(
            2.0 * crate::appearance::font(KPI_BASIS) + crate::appearance::space(12.0),
        ),
        min_size: LayoutSize {
            width: length(0.0),
            height: auto(),
        },
        ..Default::default()
    };
    let pairs = [
        tree.insert(Some(kpi_row), Container::new(pair_style())),
        tree.insert(Some(kpi_row), Container::new(pair_style())),
    ];
    let failed = (metrics.error > 0).then_some(Tone::Critical);
    let waiting = (metrics.waiting > 0).then_some(Tone::Warning);
    kpi_card(
        tree,
        pairs[0],
        Kpi {
            title: "フリート稼働状況",
            value: format!("{} 体", metrics.total),
            tone: None,
            parts: vec![
                (format!("実行中 {}", metrics.running), None),
                (format!("要対応 {}", metrics.waiting), waiting),
                (format!("完了 {}", metrics.finished), None),
                (format!("失敗 {}", metrics.error), failed),
            ],
        },
    );
    let wait_tone = if metrics.wait_ratio_pct >= 35.0 {
        Some(Tone::Critical)
    } else if metrics.wait_ratio_pct >= 15.0 {
        Some(Tone::Warning)
    } else {
        None
    };
    kpi_card(
        tree,
        pairs[0],
        Kpi {
            title: "人待ち率（ボトルネック指標）",
            value: format!("{:.1}%", metrics.wait_ratio_pct),
            tone: wait_tone,
            parts: vec![(
                format!(
                    "累計待ち {} / 延べ {}",
                    minutes_text(metrics.waited_minutes),
                    minutes_text(metrics.total_minutes)
                ),
                None,
            )],
        },
    );
    let avg_text = metrics
        .avg_took_minutes
        .map(minutes_text)
        .unwrap_or_else(|| "—".to_owned());
    kpi_card(
        tree,
        pairs[1],
        Kpi {
            title: "平均完了時間",
            value: avg_text,
            tone: None,
            parts: vec![(
                format!(
                    "完了 {} 件中 結果あり {} 件",
                    metrics.finished, metrics.results_count
                ),
                None,
            )],
        },
    );
    let recent_out: f64 = metrics.throughput.iter().copied().sum();
    kpi_card(
        tree,
        pairs[1],
        Kpi {
            title: "直近出力アクティビティ",
            value: format!("{recent_out:.0}"),
            tone: None,
            parts: vec![
                (format!("実行中 {} 体", metrics.running), None),
                (format!("出力なし {} 体", metrics.quiet), None),
            ],
        },
    );

    // Row 2: Phase time stacked bar + Aggregate throughput chart.
    let mid_row = card_row(tree, scroll);
    phase_breakdown_card(tree, mid_row, &metrics);
    throughput_card(tree, mid_row, &metrics, output_caption);

    // Row 3: Agent/Model comparison + Wait-time bottleneck ranking.
    let bottom_row = card_row(tree, scroll);
    agent_comparison_card(tree, bottom_row, workers);
    bottleneck_card(tree, bottom_row, workers, reg);
}

/// A row of cards that wraps onto further lines rather than squeeze them.
fn card_row(tree: &mut UiTree, parent: WidgetId) -> WidgetId {
    tree.insert(
        Some(parent),
        Container::new(Style {
            flex_direction: FlexDirection::Row,
            flex_wrap: FlexWrap::Wrap,
            align_items: AlignItems::STRETCH,
            gap: gap(12.0),
            flex_shrink: 0.0,
            ..Default::default()
        }),
    )
}

/// A card's share of its row: at least `basis` at 100 % text, growing into
/// the rest.
fn card_share(basis: f32) -> Style {
    Style {
        flex_grow: 1.0,
        flex_shrink: 1.0,
        flex_basis: length(crate::appearance::font(basis)),
        min_size: LayoutSize {
            width: length(0.0),
            height: auto(),
        },
        ..Default::default()
    }
}

fn surface_card(tree: &mut UiTree, parent: WidgetId, extra: Style) -> WidgetId {
    tree.insert(
        Some(parent),
        Container::new(Style {
            flex_direction: FlexDirection::Column,
            gap: gap(8.0),
            padding: LayoutRect::length(crate::appearance::space(14.0)),
            ..extra
        })
        .background(Role::Surface)
        .border(1.0, Role::Separator)
        .radius(12.0),
    )
}

fn heading(tree: &mut UiTree, parent: WidgetId, text: &str) -> WidgetId {
    let slot = tree.insert(Some(parent), Container::new(fill_remaining()));
    tree.insert(
        Some(slot),
        Text::Heading.label(text).truncation(Truncation::Tail),
    );
    slot
}

/// One KPI: its title, its value (in `tone`'s ink when it is a warning in
/// itself), and the parts of its line below, each in its own tone: a count
/// of failures is critical, the total beside it is not.
struct Kpi {
    title: &'static str,
    value: String,
    tone: Option<Tone>,
    parts: Vec<(String, Option<Tone>)>,
}

fn kpi_card(tree: &mut UiTree, parent: WidgetId, kpi: Kpi) {
    let Kpi {
        title,
        value,
        tone,
        parts,
    } = kpi;
    let theme = tree.theme().clone();
    let card = surface_card(tree, parent, card_share(KPI_BASIS));
    let slot = tree.insert(Some(card), Container::new(fill_remaining()));
    tree.insert(
        Some(slot),
        Text::Note.label(title).truncation(Truncation::Tail),
    );
    tree.insert(
        Some(card),
        Text::Screen
            .label(value.clone())
            .font_size(crate::appearance::font(24.0))
            .color(ink_or_text(&theme, tone)),
    );
    let line = tree.insert(
        Some(card),
        Container::wrapping_row(8.0, 2.0).align_items(AlignItems::CENTER),
    );
    let mut said = vec![value];
    for (text, tone) in parts {
        let label = Text::Note.label(text.clone());
        let label = match tone {
            Some(tone) => label.color(ink(&theme, Some(tone))).weight(STRONG),
            None => label,
        };
        tree.insert(Some(line), label);
        said.push(text);
    }
    let said: Vec<&str> = said.iter().map(String::as_str).collect();
    tree.set_accessible_label(card, format!("{title}、{}", joined(&said, "、")));
}

/// The value's ink: the text colour, or `tone`'s where it says a warning.
fn ink_or_text(theme: &noa_gpui_core::Theme, tone: Option<Tone>) -> Color {
    match tone {
        Some(tone) => ink(theme, Some(tone)),
        None => theme.text,
    }
}

fn phase_breakdown_card(tree: &mut UiTree, parent: WidgetId, metrics: &FleetMetrics) {
    let theme = tree.theme().clone();
    let card = surface_card(tree, parent, card_share(CARD_BASIS));
    let head = tree.insert(Some(card), Container::row());
    heading(tree, head, "フェーズ別 時間内訳（フリート合算）");
    let track = tree.insert(
        Some(card),
        Container::new(Style {
            flex_direction: FlexDirection::Row,
            size: LayoutSize {
                width: percent(1.0),
                height: length(crate::appearance::font(20.0)),
            },
            ..Default::default()
        })
        .background(Role::Background)
        .border(1.0, Role::Separator)
        .radius(6.0)
        .clip(true),
    );
    if metrics.total_minutes > 0.0 {
        let scale = 1000.0 / metrics.total_minutes;
        for (phase, mins) in metrics.phase_minutes {
            if mins <= 0.0 {
                continue;
            }
            tree.insert(
                Some(track),
                Container::new(Style {
                    flex_grow: (mins * scale) as f32,
                    flex_basis: length(0.0),
                    size: LayoutSize {
                        width: auto(),
                        height: percent(1.0),
                    },
                    ..Default::default()
                })
                .background(phase_mark(&theme, phase)),
            );
        }
    }
    let legend = tree.insert(
        Some(card),
        Container::wrapping_row(14.0, 6.0).align_items(AlignItems::CENTER),
    );
    for (phase, mins) in metrics.phase_minutes {
        let pct = if metrics.total_minutes > 0.0 {
            (mins / metrics.total_minutes) * 100.0
        } else {
            0.0
        };
        let item = tree.insert(
            Some(legend),
            Container::row()
                .align_items(AlignItems::CENTER)
                .gap(crate::appearance::space(6.0)),
        );
        let side = crate::appearance::font(10.0);
        tree.insert(
            Some(item),
            Container::row()
                .width(side)
                .height(side)
                .background(phase_mark(&theme, phase))
                .radius(2.0),
        );
        tree.insert(
            Some(item),
            Text::Note
                .label(format!(
                    "{} {} ({pct:.0}%)",
                    phase.title(),
                    minutes_text(mins)
                ))
                .color(Role::Text),
        );
    }
}

fn throughput_card(
    tree: &mut UiTree,
    parent: WidgetId,
    metrics: &FleetMetrics,
    output_caption: &str,
) {
    let theme = tree.theme().clone();
    let card = surface_card(tree, parent, card_share(CARD_BASIS));
    let head = tree.insert(
        Some(card),
        Container::wrapping_row(8.0, 2.0).align_items(AlignItems::CENTER),
    );
    tree.insert(Some(head), Text::Heading.label("フリート全体 出力推移"));
    caption(tree, head, output_caption);
    if metrics.throughput.is_empty() {
        caption(tree, card, "稼働中の出力データがありません");
    } else {
        tree.insert(
            Some(card),
            Chart::line(vec![String::new(); metrics.throughput.len()])
                .series(
                    ChartSeries::new("合算", metrics.throughput.clone())
                        .color(phase_mark(&theme, Phase::Running)),
                )
                .sparkline()
                .height(64.0),
        );
        let axis = tree.insert(Some(card), Container::row());
        caption(tree, axis, "古い");
        spacer(tree, axis);
        caption(tree, axis, "いま");
    }
}

fn agent_comparison_card(tree: &mut UiTree, parent: WidgetId, workers: &[&Worker]) {
    let theme = tree.theme().clone();
    let card = surface_card(tree, parent, card_share(CARD_BASIS));
    let head = tree.insert(Some(card), Container::row());
    heading(tree, head, "エージェント・モデル別 内訳");
    let mut by_key: BTreeMap<String, (usize, usize, usize, f64, f64)> = BTreeMap::new();
    for worker in workers {
        let key = if worker.is_agent() {
            format!("{} / {}", one_line(&worker.kind), worker.model_line())
        } else {
            one_line(&worker.kind)
        };
        let entry = by_key.entry(key).or_insert((0, 0, 0, 0.0, 0.0));
        entry.0 += 1;
        if worker.state == State::Finished {
            entry.1 += 1;
        }
        if worker.state == State::Error {
            entry.2 += 1;
        }
        entry.3 += worker.total_minutes();
        entry.4 += worker.minutes_where(Phase::waits_on_a_person);
    }
    let max_total = by_key
        .values()
        .map(|(_, _, _, total, _)| *total)
        .fold(0.0_f64, f64::max)
        .max(1.0);
    for (name, (count, done, err, total_min, wait_min)) in by_key {
        let row = tree.insert(
            Some(card),
            Container::column().gap(crate::appearance::space(4.0)),
        );
        // The name keeps a line of its own where the counts do not fit
        // beside it: two models never read the same for being cut.
        let top = tree.insert(
            Some(row),
            Container::wrapping_row(8.0, 2.0).align_items(AlignItems::CENTER),
        );
        let name_slot = tree.insert(
            Some(top),
            Container::new(Style {
                flex_grow: 1.0,
                flex_shrink: 1.0,
                flex_basis: length(crate::appearance::font(NAME_BASIS)),
                min_size: LayoutSize {
                    width: length(0.0),
                    height: auto(),
                },
                ..Default::default()
            }),
        );
        tree.insert(
            Some(name_slot),
            Text::Body
                .label(name.clone())
                .weight(STRONG)
                .truncation(Truncation::Tail),
        );
        let counts = tree.insert(
            Some(top),
            Container::row()
                .align_items(AlignItems::CENTER)
                .gap(crate::appearance::space(6.0)),
        );
        tree.insert(
            Some(counts),
            Tag::styled(format!("{count} 体"), TagStyle::Outlined),
        );
        if done > 0 {
            tree.insert(
                Some(counts),
                Tag::new(format!("完了 {done}")).tone(Tone::Success),
            );
        }
        if err > 0 {
            tree.insert(
                Some(counts),
                Tag::new(format!("失敗 {err}")).tone(Tone::Critical),
            );
        }
        let times = format!(
            "計 {} / 累計待ち {}",
            minutes_text(total_min),
            minutes_text(wait_min)
        );
        caption(tree, counts, times.clone());
        tree.set_accessible_label(
            row,
            joined(
                &[
                    &name,
                    &format!("{count} 体"),
                    &(done > 0)
                        .then(|| format!("完了 {done}"))
                        .unwrap_or_default(),
                    &(err > 0).then(|| format!("失敗 {err}")).unwrap_or_default(),
                    &times,
                ],
                "、",
            ),
        );

        let bar = tree.insert(
            Some(row),
            Container::new(Style {
                flex_direction: FlexDirection::Row,
                size: LayoutSize {
                    width: percent(1.0),
                    height: length(8.0),
                },
                ..Default::default()
            })
            .background(Role::Background)
            .radius(4.0)
            .clip(true),
        );
        let work_min = (total_min - wait_min).max(0.0);
        let rest_min = (max_total - total_min).max(0.0);
        for (mins, color) in [
            (work_min, phase_mark(&theme, Phase::Running)),
            (wait_min, phase_mark(&theme, Phase::Permission)),
            (rest_min, Color::TRANSPARENT),
        ] {
            if mins <= 0.0 {
                continue;
            }
            tree.insert(
                Some(bar),
                Container::new(Style {
                    flex_grow: (mins / max_total * 1000.0) as f32,
                    flex_basis: length(0.0),
                    size: LayoutSize {
                        width: auto(),
                        height: percent(1.0),
                    },
                    ..Default::default()
                })
                .background(color),
            );
        }
    }
}

/// The least an agent / model name keeps beside its counts.
const NAME_BASIS: f32 = 180.0;

/// Why a worker is in the ranking, in its order: waiting on a person now,
/// failed, quiet, then having waited before; the time is said as the list
/// says it (待ち N, 失敗から N, 出力なし N) or 累計待ち N.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Rank {
    Waiting,
    Failed,
    Quiet,
    Waited,
}

/// The workers the ranking lists, in its order, each with why and what it
/// says of its time: those with nothing to rank (running, never waiting)
/// are left out.
pub(super) fn ranked<'a>(workers: &[&'a Worker]) -> Vec<(&'a Worker, Rank, String)> {
    let mut ranked: Vec<(&Worker, Rank, f64, String)> = workers
        .iter()
        .copied()
        .filter_map(|w| {
            let waited = w.minutes_where(Phase::waits_on_a_person);
            let rank = match w.status() {
                Status::Approval | Status::Input => Rank::Waiting,
                Status::Failed if w.needs_attention() => Rank::Failed,
                Status::Running if w.quiet => Rank::Quiet,
                _ if waited > 0.0 => Rank::Waited,
                _ => return None,
            };
            let (minutes, said) = match rank {
                Rank::Waited => (waited, format!("累計待ち {}", minutes_text(waited))),
                _ => (w.wait_minutes, time_text(w)),
            };
            Some((w, rank, minutes, said))
        })
        .collect();
    ranked.sort_by(|(a, ar, am, _), (b, br, bm, _)| {
        ar.cmp(br).then(bm.total_cmp(am)).then(a.pane.cmp(&b.pane))
    });
    ranked
        .into_iter()
        .map(|(w, rank, _, said)| (w, rank, said))
        .collect()
}

fn bottleneck_card(tree: &mut UiTree, parent: WidgetId, workers: &[&Worker], reg: &mut Registry) {
    let theme = tree.theme().clone();
    let card = surface_card(tree, parent, card_share(CARD_BASIS));
    let head = tree.insert(Some(card), Container::row());
    heading(tree, head, "人待ち・停滞ランキング（クリックで選択）");

    let ranked = ranked(workers);
    if ranked.is_empty() {
        caption(tree, card, "待ち・停滞しているワーカーはありません");
    }
    let rest = ranked.len().saturating_sub(RANKED);
    for (worker, rank, said) in ranked.into_iter().take(RANKED) {
        let (symbol, color) = mark(&theme, worker);
        let row = tree.insert(
            Some(card),
            Container::new(Style {
                flex_direction: FlexDirection::Row,
                align_items: AlignItems::CENTER,
                justify_content: JustifyContent::SPACE_BETWEEN,
                gap: gap(8.0),
                padding: LayoutRect {
                    left: length(8.0),
                    right: length(8.0),
                    top: length(6.0),
                    bottom: length(6.0),
                },
                ..Default::default()
            })
            .background(Role::SurfaceAlt)
            .border(1.0, Role::Separator)
            .radius(6.0)
            .focus_group(true),
        );
        tree.set_accessible_label(
            row,
            joined(
                &[&one_line(&worker.label), worker.status().title(), &said],
                "、",
            ),
        );
        reg.marks
            .push((row, worker.pane, Mark::Node { normal: color }));
        tree.insert(
            Some(row),
            Text::Body.label(symbol).weight(STRONG).color(color),
        );
        let name_slot = tree.insert(Some(row), Container::new(fill_remaining()));
        tree.insert(
            Some(name_slot),
            Text::Body
                .label(one_line(&worker.label))
                .weight(STRONG)
                .truncation(Truncation::Tail),
        );
        let kind = tree.insert(
            Some(row),
            Container::new(Style {
                flex_shrink: 4.0,
                min_size: LayoutSize {
                    width: length(0.0),
                    height: auto(),
                },
                ..Default::default()
            }),
        );
        tree.insert(
            Some(kind),
            Text::Note
                .label(one_line(&worker.kind))
                .truncation(Truncation::Tail),
        );
        let tone = match rank {
            Rank::Waiting => Some(Tone::Warning),
            Rank::Failed => Some(Tone::Critical),
            Rank::Quiet | Rank::Waited => None,
        };
        let label = Text::Note.label(said).color(ink(&theme, tone));
        tree.insert(
            Some(row),
            if tone.is_some() {
                label.weight(STRONG)
            } else {
                label
            },
        );
    }
    if rest > 0 {
        caption(tree, card, format!("他 {rest} 件"));
    }
}
