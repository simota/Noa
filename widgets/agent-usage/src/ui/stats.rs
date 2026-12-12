//! The 統計 tab: KPIs for the selection, daily and cumulative tokens, the
//! per-model share, the hour × weekday heatmap, and tables per agent, model,
//! project, tool, skill and Noa worker. A value an agent cannot provide is
//! "—".

use noa_gpui_core::style::{FlexDirection, Size as LayoutSize, auto, length};
use noa_gpui_core::widgets::{
    Chart, ChartSeries, Container, Label, ScrollView, ScrollerStyle, Truncation,
};
use noa_gpui_core::{Role, Style, UiTree, WidgetId};
use noa_gpui_scene::Color;

use agent_usage::model::Agent;
use agent_usage::stats::types::{
    AgentFilter, Availability, Counts, Period, PeriodComparison, StatsReport,
};
use agent_usage::time::Tz;

use super::charts::{Heatmap, ShareBar, Swatch, WEEKDAYS_JA, fold_shares, heat_max};
use super::limits::{filter_label, period_label};
use super::style::{
    self, agent_mark, agent_series, caption, card, cell, count, cut_cell, duration, gap, heading,
    tokens, usd,
};
use super::style::{wrap_item, wrap_row};
use crate::chrome::text::Text;

pub const DASH: &str = "—";
const PROJECTS_SHOWN: usize = 15;
const LEGEND_NAME: f32 = 190.0;
const LEGEND_TOKENS: f32 = 80.0;
const LEGEND_PERCENT: f32 = 56.0;
/// A legend line: swatch, name, tokens and percent with the gaps between.
const SHARE_LEGEND: f32 = 10.0 + LEGEND_NAME + LEGEND_TOKENS + LEGEND_PERCENT + 3.0 * 8.0;
/// A card's padding and border on both sides.
const CARD_CHROME: f32 = 2.0 * 12.0 + 2.0;
/// The room a table's scroll view keeps for its bars (the legacy track).
const SCROLL_TRACK: f32 = 14.0;

type Columns = [(&'static str, f32)];

const AGENT_COLUMNS: [(&str, f32); 14] = [
    ("エージェント", 104.0),
    ("セッション", 68.0),
    ("ターン", 60.0),
    ("メッセージ", 72.0),
    ("ツール", 60.0),
    ("稼働時間", 84.0),
    ("総トークン", 84.0),
    ("入力", 70.0),
    ("出力", 70.0),
    ("キャッシュ読取", 92.0),
    ("キャッシュ書込", 92.0),
    ("推論", 64.0),
    ("推定コスト", 220.0),
    ("ワーカー", 60.0),
];
const MODEL_COLUMNS: [(&str, f32); 10] = [
    ("エージェント", 110.0),
    ("モデル", 190.0),
    ("入力", 84.0),
    ("出力", 84.0),
    ("キャッシュ読取", 104.0),
    ("キャッシュ書込", 104.0),
    ("推論", 80.0),
    ("合計", 90.0),
    ("メッセージ", 84.0),
    ("推定コスト", 220.0),
];
const PROJECT_COLUMNS: [(&str, f32); 6] = [
    ("プロジェクト", 220.0),
    ("セッション", 72.0),
    ("ターン", 66.0),
    ("スキル", 56.0),
    ("トークン", 86.0),
    // Keep both unpriced-token and agy exclusions visible in the same cell.
    ("推定コスト", 340.0),
];
const TOOL_COLUMNS: [(&str, f32); 2] = [("ツール", 150.0), ("回数", 70.0)];
const SKILL_COLUMNS: [(&str, f32); 6] = [
    ("スキル", 170.0),
    ("エージェント", 96.0),
    ("回数", 56.0),
    ("セッション", 72.0),
    ("プロジェクト", 80.0),
    ("最終使用", 92.0),
];
const WORKER_COLUMNS: [(&str, f32); 2] = [("エージェント", 130.0), ("起動数", 70.0)];

/// The tables' horizontal scroll views, by a name that survives a rebuild.
pub type Scrolls = Vec<(&'static str, WidgetId)>;

/// Whether the selection has anything with token counts (agy alone has none,
/// an agent whose logs are missing has none either).
pub fn tokens_known(report: &StatsReport) -> bool {
    report.per_agent.is_empty()
        || report
            .per_agent
            .iter()
            .any(|(_, _, a)| *a == Availability::Full)
}

/// Whether any selected agent's logs were read: sessions, turns and active
/// time come from them. Noa workers come from the ctl journals instead and
/// are known either way.
pub fn logs_known(report: &StatsReport) -> bool {
    report.per_agent.is_empty()
        || report
            .per_agent
            .iter()
            .any(|(_, _, a)| !matches!(a, Availability::Missing(_)))
}

/// Whether the selection has an agent whose logs record skill uses: the
/// agents with token counts (agy records neither).
pub fn skills_known(report: &StatsReport) -> bool {
    tokens_known(report)
}

fn has_tokens(a: &Availability) -> bool {
    *a == Availability::Full
}

/// Why the selection has no `what` ("トークン", "ツール呼び出し"): agy does
/// not record it, a missing log says why.
pub fn unavailable_reason(report: &StatsReport, what: &str) -> String {
    let parts: Vec<String> = report
        .per_agent
        .iter()
        .filter_map(|(agent, _, a)| match a {
            Availability::Full => None,
            Availability::NoTokens => Some(format!("agy は{what}を記録しません")),
            Availability::Missing(why) => Some(format!("{}: {why}", agent.display())),
        })
        .collect();
    parts.join(" · ")
}

/// "$612.40", "$612.40 · 一部未計上 (1.2M tokens)", "— · 未計上 (1.2M
/// tokens)" when nothing of it is priced, or "—" (L1-3.5).
pub fn cost_text(c: &Counts, known: bool) -> String {
    match (known, c.cost_usd) {
        (true, None) if c.unpriced_tokens > 0 => {
            format!("{DASH} · 未計上 ({} tokens)", tokens(c.unpriced_tokens))
        }
        (false, _) | (true, None) => DASH.to_owned(),
        (true, Some(v)) if c.unpriced_tokens > 0 => format!(
            "{} · 一部未計上 ({} tokens)",
            usd(v),
            tokens(c.unpriced_tokens)
        ),
        (true, Some(v)) => usd(v),
    }
}

fn or_dash(known: bool, text: String) -> String {
    if known { text } else { DASH.to_owned() }
}

/// (title, value, detail) of each KPI card.
pub fn kpis(report: &StatsReport) -> Vec<(&'static str, String, String)> {
    let t = &report.total;
    let l = logs_known(report);
    let k = tokens_known(report);
    let tk = &t.c.tokens;
    let mut cost_detail = match (k, t.cost_usd) {
        (true, Some(_)) if t.unpriced_tokens > 0 => {
            format!("API換算\n一部未計上 ({} tokens)", tokens(t.unpriced_tokens))
        }
        (true, None) if t.unpriced_tokens > 0 => {
            format!("API換算\n未計上 {} tokens", tokens(t.unpriced_tokens))
        }
        _ => "API換算".to_owned(),
    };
    if report
        .per_agent
        .iter()
        .any(|(_, _, a)| *a == Availability::NoTokens)
    {
        cost_detail.push_str("\nagy分は不明");
    }
    vec![
        ("セッション", or_dash(l, count(t.sessions)), String::new()),
        ("ターン", or_dash(l, count(t.c.turns)), String::new()),
        ("メッセージ", or_dash(k, count(t.c.messages)), String::new()),
        (
            "ツール呼び出し",
            or_dash(k, count(t.c.tool_calls)),
            String::new(),
        ),
        (
            "稼働時間",
            or_dash(l, duration(t.c.active_secs)),
            String::new(),
        ),
        (
            "総トークン",
            or_dash(k, tokens(tk.total())),
            if k {
                format!(
                    "入力 {} · 出力 {} · 推論 {}\nキャッシュ読取 {} · キャッシュ書込 {}",
                    tokens(tk.input),
                    tokens(tk.output),
                    tokens(tk.reasoning),
                    tokens(tk.cache_read),
                    tokens(tk.cache_write)
                )
            } else {
                unavailable_reason(report, "トークン")
            },
        ),
        (
            "推定コスト",
            match (k, t.cost_usd) {
                (true, Some(v)) => usd(v),
                _ => DASH.to_owned(),
            },
            cost_detail,
        ),
    ]
}

/// The per-agent table's rows.
pub fn agent_rows(report: &StatsReport) -> Vec<Vec<String>> {
    report
        .per_agent
        .iter()
        .map(|(agent, c, a)| {
            let missing = matches!(a, Availability::Missing(_));
            let k = has_tokens(a);
            let tk = &c.c.tokens;
            let any = |v: String| if missing { DASH.to_owned() } else { v };
            vec![
                agent.display().to_owned(),
                any(count(c.sessions)),
                any(count(c.c.turns)),
                or_dash(k, count(c.c.messages)),
                or_dash(k, count(c.c.tool_calls)),
                any(duration(c.c.active_secs)),
                or_dash(k, tokens(tk.total())),
                or_dash(k, tokens(tk.input)),
                or_dash(k, tokens(tk.output)),
                or_dash(k, tokens(tk.cache_read)),
                or_dash(k, tokens(tk.cache_write)),
                or_dash(k, tokens(tk.reasoning)),
                cost_text(c, k),
                // From the ctl journals, not the logs.
                or_dash(report.project.is_none(), count(c.workers)),
            ]
        })
        .collect()
}

/// Builds the tab under `parent` and returns the tables' scroll views.
/// Everything is reachable at the window's minimum width: rows of cards wrap,
/// and a table wider than its card scrolls sideways.
pub fn build(
    tree: &mut UiTree,
    parent: WidgetId,
    report: &StatsReport,
    period: Period,
    filter: AgentFilter,
    comparison: Option<&PeriodComparison>,
    tz: &dyn Tz,
) -> Scrolls {
    let mut scrolls = Scrolls::new();
    let head = tree.insert(Some(parent), Container::new(style::row(10.0)));
    heading(
        tree,
        head,
        format!("{} · {}", period_label(period), filter_label(filter)),
    );
    let c = &report.coverage;
    if c.lines_bad + c.lines_skipped > 0 {
        caption(
            tree,
            head,
            format!(
                "読めなかった行 {} · 大きすぎて飛ばした行 {}",
                count(c.lines_bad),
                count(c.lines_skipped)
            ),
        );
    }

    kpi_row(tree, parent, report);
    super::explore::comparison(tree, parent, comparison, period, tz);

    let charts = tree.insert(Some(parent), Container::new(stretch_row()));
    daily_card(tree, charts, report, period, filter);
    cumulative_card(tree, charts, report, filter);

    let second = tree.insert(Some(parent), Container::new(wrap_row(style::GUTTER)));
    share_card(tree, second, report);
    heatmap_card(tree, second, report);

    agent_table(tree, parent, report, &mut scrolls);
    model_table(tree, parent, report, &mut scrolls);
    let last = tree.insert(Some(parent), Container::new(wrap_row(style::GUTTER)));
    project_table(tree, last, report, &mut scrolls);
    tools_table(tree, last, report, &mut scrolls);
    skills_table(tree, last, report, &mut scrolls);
    workers_table(tree, last, report, &mut scrolls);
    scrolls
}

fn stretch_row() -> Style {
    Style {
        flex_direction: FlexDirection::Row,
        gap: gap(style::GUTTER),
        flex_shrink: 0.0,
        ..Default::default()
    }
}

fn flex(grow: f32) -> Style {
    Style {
        flex_grow: grow,
        flex_shrink: 1.0,
        flex_basis: length(0.0),
        min_size: LayoutSize {
            width: length(0.0),
            height: length(0.0),
        },
        ..Default::default()
    }
}

/// The width a KPI card asks for before the row shares out the rest.
fn kpi_basis(title: &str) -> f32 {
    crate::appearance::font(match title {
        "総トークン" => 290.0,
        "推定コスト" => 200.0,
        "稼働時間" => 150.0,
        _ => 110.0,
    })
}

fn kpi_grow(title: &str) -> f32 {
    match title {
        "総トークン" => 2.6,
        "推定コスト" => 1.8,
        _ => 1.0,
    }
}

fn kpi(tree: &mut UiTree, parent: WidgetId, title: &str, value: &str, detail: &str) {
    caption(tree, parent, title);
    tree.insert(
        Some(parent),
        Label::new(value.to_owned())
            .font_size(crate::appearance::font(20.0))
            .weight(crate::chrome::text::STRONG)
            .wrap(true),
    );
    for text in detail.lines() {
        tree.insert(
            Some(parent),
            Label::new(text.to_owned())
                .font_size(Text::Note.size())
                .color(Role::Muted)
                .wrap(true),
        );
    }
}

/// The counts in one card, then a card each for tokens and cost.
fn kpi_row(tree: &mut UiTree, parent: WidgetId, report: &StatsReport) {
    let all = kpis(report);
    let counts = card(tree, parent, Style::default());
    let line = tree.insert(Some(counts), Container::new(wrap_row(style::GUTTER)));
    for (title, value, detail) in &all[..5] {
        let cell = tree.insert(
            Some(line),
            Container::new(Style {
                flex_direction: FlexDirection::Column,
                gap: gap(4.0),
                ..wrap_item(kpi_basis(title), kpi_grow(title))
            }),
        );
        kpi(tree, cell, title, value, detail);
    }
    let amounts = tree.insert(Some(parent), Container::new(wrap_row(style::GUTTER)));
    for (title, value, detail) in &all[5..] {
        let c = card(
            tree,
            amounts,
            Style {
                gap: gap(4.0),
                ..wrap_item(kpi_basis(title), kpi_grow(title))
            },
        );
        kpi(tree, c, title, value, detail);
    }
}

fn token_series(
    theme: &noa_gpui_core::Theme,
    rows: &[(String, [u64; 3])],
    filter: AgentFilter,
    report: &StatsReport,
) -> (Vec<String>, Vec<ChartSeries>) {
    let labels = rows.iter().map(|(l, _)| l.clone()).collect();
    let series = [Agent::Claude, Agent::Codex]
        .into_iter()
        .filter(|a| {
            filter.matches(*a)
                && report.per_agent.iter().any(|(agent, _, availability)| {
                    agent == a && *availability == Availability::Full
                })
        })
        .map(|a| {
            ChartSeries::new(
                a.display(),
                rows.iter().map(|(_, v)| v[a.index()] as f64).collect(),
            )
            .color(agent_mark(theme, a))
        })
        .collect();
    (labels, series)
}

fn no_tokens(tree: &mut UiTree, card: WidgetId, report: &StatsReport) -> bool {
    if report.days.is_empty() {
        caption(tree, card, "この期間の記録はありません");
        return true;
    }
    if !tokens_known(report) {
        token_note(tree, card, unavailable_reason(report, "トークン"));
        return true;
    }
    false
}

fn token_axis(v: f64) -> String {
    tokens(v.max(0.0) as u64)
}

fn daily_card(
    tree: &mut UiTree,
    parent: WidgetId,
    report: &StatsReport,
    period: Period,
    filter: AgentFilter,
) {
    let c = card(tree, parent, flex(1.0));
    // B labels "all" longer than 92 days by ISO week (L1-4.1).
    let unit = match period {
        Period::Today => "時間別",
        Period::All if report.range.1 - report.range.0 > 92 * 86_400 => "週別",
        _ => "日別",
    };
    heading(tree, c, format!("{unit}トークン"));
    if no_tokens(tree, c, report) {
        return;
    }
    let (labels, series) = token_series(&tree.theme().clone(), &report.days, filter, report);
    let mut chart = Chart::bar(labels)
        .stacked(true)
        .format(token_axis)
        .height(220.0);
    for s in series {
        chart = chart.series(s);
    }
    tree.insert(Some(c), chart);
    missing_series_note(tree, c, report);
}

fn cumulative_card(tree: &mut UiTree, parent: WidgetId, report: &StatsReport, filter: AgentFilter) {
    let c = card(tree, parent, flex(1.0));
    heading(tree, c, "累積トレンド");
    if no_tokens(tree, c, report) {
        return;
    }
    let (labels, series) = token_series(&tree.theme().clone(), &report.cumulative, filter, report);
    let mut chart = Chart::line(labels).format(token_axis).height(220.0);
    for s in series {
        chart = chart.series(s);
    }
    tree.insert(Some(c), chart);
    missing_series_note(tree, c, report);
}

fn missing_series_note(tree: &mut UiTree, parent: WidgetId, report: &StatsReport) {
    let reason = unavailable_reason(report, "トークン");
    if !reason.is_empty() {
        token_note(tree, parent, format!("表示していない系列: {reason}"));
    }
}

fn token_note(tree: &mut UiTree, parent: WidgetId, text: impl Into<String>) {
    tree.insert(
        Some(parent),
        Label::new(text.into())
            .font_size(Text::Note.size())
            .color(Role::Muted)
            .wrap(true),
    );
}

fn share_card(tree: &mut UiTree, parent: WidgetId, report: &StatsReport) {
    let c = card(
        tree,
        parent,
        Style {
            gap: gap(10.0),
            ..wrap_item(column_width(SHARE_LEGEND) + CARD_CHROME, 3.0)
        },
    );
    heading(tree, c, "モデル別シェア");
    let mut rows: Vec<(String, u64, Agent)> = report
        .per_model
        .iter()
        .map(|r| (r.model.clone(), r.counts.c.tokens.total(), r.agent))
        .filter(|(_, t, _)| *t > 0)
        .collect();
    rows.sort_by_key(|r| std::cmp::Reverse(r.1));
    let folded = fold_shares(
        &rows
            .iter()
            .map(|(m, t, _)| (m.clone(), *t))
            .collect::<Vec<_>>(),
    );
    if folded.is_empty() {
        caption(tree, c, "トークンの記録がありません");
        return;
    }
    let total: u64 = folded.iter().map(|(_, t)| t).sum();
    // Each model its own hue, its agent's first; "その他" muted.
    let agents: Vec<Option<Agent>> = folded
        .iter()
        .map(|(name, _)| rows.iter().find(|(m, _, _)| m == name).map(|r| r.2))
        .collect();
    let owned: Vec<usize> = agents.iter().flatten().map(|a| agent_series(*a)).collect();
    let mut hues = style::distinct_hues(&owned).into_iter();
    let theme = tree.theme().clone();
    let parts: Vec<(String, u64, Color)> = folded
        .iter()
        .zip(&agents)
        .map(|((name, t), agent)| {
            let color = match agent {
                Some(_) => crate::chrome::series::mark(&theme, hues.next().unwrap_or(0)),
                None => theme.muted,
            };
            (name.clone(), *t, color)
        })
        .collect();
    tree.insert(
        Some(c),
        ShareBar {
            parts: parts.clone(),
        },
    );
    let legend = tree.insert(Some(c), Container::new(style::column(4.0)));
    for (name, t, color) in parts {
        let row = tree.insert(Some(legend), Container::new(style::row(8.0)));
        tree.insert(Some(row), Swatch(color));
        cell(
            tree,
            row,
            column_width(LEGEND_NAME),
            false,
            Label::new(name).font_size(crate::appearance::font(12.0)),
        );
        cell(
            tree,
            row,
            column_width(LEGEND_TOKENS),
            true,
            Label::new(tokens(t))
                .font_size(crate::appearance::font(12.0))
                .color(Role::Muted),
        );
        cell(
            tree,
            row,
            column_width(LEGEND_PERCENT),
            true,
            Label::new(format!("{:.1}%", t as f64 * 100.0 / total as f64))
                .font_size(crate::appearance::font(12.0))
                .weight(600),
        );
    }
}

fn heatmap_card(tree: &mut UiTree, parent: WidgetId, report: &StatsReport) {
    let c = card(
        tree,
        parent,
        Style {
            gap: gap(8.0),
            ..wrap_item(Heatmap::width() + CARD_CHROME, 1.0)
        },
    );
    let head = tree.insert(Some(c), Container::new(style::row(10.0)));
    heading(tree, head, "時間帯ヒートマップ");
    let max = heat_max(&report.heatmap);
    let at = report
        .heatmap
        .iter()
        .enumerate()
        .flat_map(|(d, row)| row.iter().enumerate().map(move |(h, v)| (d, h, *v)))
        .find(|(_, _, v)| *v == max && max > 0);
    let text = match at {
        Some((d, h, _)) => format!(
            "ターン+メッセージ · 最大 {} ({} {}時)",
            count(max),
            WEEKDAYS_JA[d],
            h
        ),
        None => "ターン+メッセージ · 記録なし".to_owned(),
    };
    caption(tree, head, text);
    tree.insert(Some(c), Heatmap::new(report.heatmap, tree.theme().accent));
}

/// The style of a card holding a table of `columns` in a wrapping row.
fn table_item(columns: &Columns, grow: f32) -> Style {
    wrap_item(table_width(columns) + SCROLL_TRACK + CARD_CHROME, grow)
}

/// The space between two columns of a table.
const COLUMN_GAP: f32 = 12.0;

/// A column's width at the text scale.
fn column_width(points: f32) -> f32 {
    crate::appearance::font(points)
}

/// A table's width: its columns at the text scale and the gaps between them.
fn table_width(columns: &Columns) -> f32 {
    let cells: f32 = columns.iter().map(|c| column_width(c.1)).sum();
    cells + crate::appearance::space(COLUMN_GAP) * columns.len().saturating_sub(1) as f32
}

/// A table of fixed-width columns in a view that scrolls sideways when the
/// card is narrower; the first `left` columns hold names, at the start and
/// cut where `cut` says when longer than their column, the others numbers,
/// at the end. Returns the scroll view.
fn table(
    tree: &mut UiTree,
    parent: WidgetId,
    columns: &Columns,
    left: usize,
    cut: Truncation,
    rows: &[Vec<String>],
) -> WidgetId {
    let width = table_width(columns);
    // Vertical too, with nothing to scroll that way: a plain wheel then
    // passes on to the page instead of turning sideways.
    let scroll = tree.insert(
        Some(parent),
        ScrollView::new(Style {
            flex_direction: FlexDirection::Column,
            flex_shrink: 0.0,
            ..Default::default()
        })
        .horizontal(true)
        .scroller_style(ScrollerStyle::Legacy),
    );
    let body = tree.insert(
        Some(scroll),
        Container::new(Style {
            flex_direction: FlexDirection::Column,
            gap: gap(6.0),
            flex_shrink: 0.0,
            size: LayoutSize {
                width: length(width),
                height: auto(),
            },
            ..Default::default()
        }),
    );
    let header = tree.insert(Some(body), Container::new(style::row(COLUMN_GAP)));
    for (i, (title, w)) in columns.iter().enumerate() {
        cell(
            tree,
            header,
            column_width(*w),
            i >= left,
            Label::new(*title)
                .font_size(Text::Note.size())
                .color(Role::Muted),
        );
    }
    for (r, row) in rows.iter().enumerate() {
        let line = tree.insert(
            Some(body),
            Container::new(Style {
                padding: noa_gpui_core::style::Rect {
                    left: length(0.0),
                    right: length(0.0),
                    top: length(3.0),
                    bottom: length(3.0),
                },
                ..style::row(COLUMN_GAP)
            })
            .background(if r % 2 == 0 {
                Role::SurfaceAlt
            } else {
                Role::Surface
            })
            .radius(4.0),
        );
        for (i, ((_, w), text)) in columns.iter().zip(row).enumerate() {
            cut_cell(
                tree,
                line,
                column_width(*w),
                i >= left,
                Label::new(text.clone())
                    .font_size(crate::appearance::font(12.0))
                    .weight(if i == 0 { 600 } else { 400 }),
                if i < left { cut } else { Truncation::Tail },
            );
        }
    }
    scroll
}

fn agent_table(tree: &mut UiTree, parent: WidgetId, report: &StatsReport, scrolls: &mut Scrolls) {
    let c = card(tree, parent, Style::default());
    heading(tree, c, "エージェント別");
    if report.per_agent.is_empty() {
        caption(tree, c, "この期間の記録はありません");
        return;
    }
    scrolls.push((
        "agents",
        table(
            tree,
            c,
            &AGENT_COLUMNS,
            1,
            Truncation::Tail,
            &agent_rows(report),
        ),
    ));
    for (agent, _, a) in &report.per_agent {
        if let Availability::Missing(why) = a {
            caption(tree, c, format!("{}: {why}", agent.display()));
        }
    }
}

fn model_table(tree: &mut UiTree, parent: WidgetId, report: &StatsReport, scrolls: &mut Scrolls) {
    let c = card(tree, parent, Style::default());
    heading(tree, c, "モデル別");
    if report.per_model.is_empty() {
        caption(tree, c, "モデルの記録がありません");
        return;
    }
    let rows: Vec<Vec<String>> = report
        .per_model
        .iter()
        .map(|r| {
            let t = &r.counts.c.tokens;
            vec![
                r.agent.display().to_owned(),
                r.model.clone(),
                tokens(t.input),
                tokens(t.output),
                tokens(t.cache_read),
                tokens(t.cache_write),
                tokens(t.reasoning),
                tokens(t.total()),
                count(r.counts.c.messages),
                cost_text(&r.counts, true),
            ]
        })
        .collect();
    scrolls.push((
        "models",
        table(tree, c, &MODEL_COLUMNS, 2, Truncation::Tail, &rows),
    ));
}

/// The project table's rows: name, sessions, turns, skill uses, tokens and
/// the cost, which says what it leaves out (L1-3.5).
pub fn project_rows(report: &StatsReport) -> Vec<Vec<String>> {
    report
        .per_project
        .iter()
        .take(PROJECTS_SHOWN)
        .map(|r| {
            // Per row: an agy-only project has no measured zero to show,
            // and a project agy also worked in has only a part counted.
            let measured = |text: String| match (r.measured, r.unmeasured) {
                (false, _) => DASH.to_owned(),
                (true, true) => format!("{text} (一部)"),
                (true, false) => text,
            };
            vec![
                r.key.clone(),
                count(r.counts.sessions),
                count(r.counts.c.turns),
                measured(count(r.counts.c.skills)),
                measured(tokens(r.counts.c.tokens.total())),
                {
                    let text = cost_text(&r.counts, r.measured);
                    if r.measured && r.unmeasured {
                        format!("{text} · agy分は不明")
                    } else {
                        text
                    }
                },
            ]
        })
        .collect()
}

fn project_table(tree: &mut UiTree, parent: WidgetId, report: &StatsReport, scrolls: &mut Scrolls) {
    let c = card(tree, parent, table_item(&PROJECT_COLUMNS, 2.2));
    heading(tree, c, "プロジェクト別 (トークン上位)");
    if report.per_project.is_empty() {
        caption(tree, c, "プロジェクトの記録がありません");
        return;
    }
    // Cut in the middle, a path keeps its start and its end.
    scrolls.push((
        "projects",
        table(
            tree,
            c,
            &PROJECT_COLUMNS,
            1,
            Truncation::Middle,
            &project_rows(report),
        ),
    ));
    let rest =
        report.other_projects + report.per_project.len().saturating_sub(PROJECTS_SHOWN) as u64;
    if rest > 0 {
        caption(
            tree,
            c,
            format!(
                "その他 {}件 · 上の「プロジェクトを選択」で全件を検索",
                count(rest)
            ),
        );
    }
}

fn tools_table(tree: &mut UiTree, parent: WidgetId, report: &StatsReport, scrolls: &mut Scrolls) {
    let c = card(tree, parent, table_item(&TOOL_COLUMNS, 1.0));
    heading(tree, c, "ツール上位");
    if report.project.is_some() {
        tree.insert(Some(c), Label::new("プロジェクト別のツール内訳は記録されていません。呼び出し総数は上の集計で確認できます。")
            .font_size(Text::Note.size()).color(Role::Muted).wrap(true));
        return;
    }
    if report.tools.is_empty() {
        let text = if tokens_known(report) {
            "ツール呼び出しの記録がありません".to_owned()
        } else {
            unavailable_reason(report, "ツール呼び出し")
        };
        tree.insert(
            Some(c),
            Label::new(text)
                .font_size(Text::Note.size())
                .color(Role::Muted)
                .wrap(true),
        );
        return;
    }
    let rows: Vec<Vec<String>> = report
        .tools
        .iter()
        .take(PROJECTS_SHOWN)
        .map(|(name, n)| vec![name.clone(), count(*n)])
        .collect();
    // Cut in the middle, an MCP tool ("mcp__<server>__<tool>") keeps the
    // start of its server and the end of its name.
    scrolls.push((
        "tools",
        table(tree, c, &TOOL_COLUMNS, 1, Truncation::Middle, &rows),
    ));
}

/// The skill table's rows: skill, agent, uses, sessions, projects and the
/// last use, most used first.
pub fn skill_rows(report: &StatsReport) -> Vec<Vec<String>> {
    report
        .skills
        .iter()
        .take(PROJECTS_SHOWN)
        .map(|r| {
            vec![
                r.skill.clone(),
                r.agent.display().to_owned(),
                count(r.uses),
                count(r.sessions),
                count(r.projects),
                r.last_label.clone(),
            ]
        })
        .collect()
}

fn skills_table(tree: &mut UiTree, parent: WidgetId, report: &StatsReport, scrolls: &mut Scrolls) {
    let c = card(tree, parent, table_item(&SKILL_COLUMNS, 1.6));
    heading(tree, c, "スキル");
    // agy records no skill use: say so beside what the others have.
    let reason = unavailable_reason(report, "スキル使用");
    if report.skills.is_empty() {
        // None recorded is not none recordable: keep the reason beside it.
        let text = match (skills_known(report), reason.is_empty()) {
            (true, true) => "スキル使用の記録がありません".to_owned(),
            (true, false) => format!("スキル使用の記録がありません · {reason}"),
            (false, _) => reason,
        };
        tree.insert(
            Some(c),
            Label::new(text)
                .font_size(Text::Note.size())
                .color(Role::Muted)
                .wrap(true),
        );
        return;
    }
    // Cut in the middle, a plugin's skill ("<plugin>:<skill>") keeps the
    // start of its plugin and the end of its name.
    scrolls.push((
        "skills",
        table(
            tree,
            c,
            &SKILL_COLUMNS,
            2,
            Truncation::Middle,
            &skill_rows(report),
        ),
    ));
    let rest = report.skills.len().saturating_sub(PROJECTS_SHOWN) as u64;
    if rest > 0 {
        caption(tree, c, format!("その他 {}件", count(rest)));
    }
    if !reason.is_empty() {
        caption(tree, c, reason);
    }
}

fn workers_table(tree: &mut UiTree, parent: WidgetId, report: &StatsReport, scrolls: &mut Scrolls) {
    let c = card(tree, parent, table_item(&WORKER_COLUMNS, 1.0));
    heading(tree, c, "Noa ワーカー");
    if report.project.is_some() {
        tree.insert(Some(c), Label::new("プロジェクト別の起動数はジャーナルから関連付けられません。全プロジェクトで確認できます。")
            .font_size(Text::Note.size()).color(Role::Muted).wrap(true));
        return;
    }
    if report.per_agent.is_empty() {
        caption(tree, c, "この期間の起動はありません");
        return;
    }
    let rows: Vec<Vec<String>> = report
        .per_agent
        .iter()
        .map(|(agent, c, _)| vec![agent.display().to_owned(), count(c.workers)])
        .collect();
    scrolls.push((
        "workers",
        table(tree, c, &WORKER_COLUMNS, 1, Truncation::Tail, &rows),
    ));
    caption(tree, c, "ctl ジャーナルの spawn から");
}
