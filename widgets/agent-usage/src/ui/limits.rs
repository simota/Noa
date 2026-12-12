//! The 制限 tab: the window that runs out first, one card per agent (fixed
//! order Claude Code, Codex, Antigravity) with a gauge per window, and the
//! limit history chart.

use noa_gpui_core::style::{Rect as LayoutRect, length};
use noa_gpui_core::widgets::{Chart, ChartSeries, Container, Tone};
use noa_gpui_core::{Paint, Role, Style, Theme, UiTree, WidgetId};

use agent_usage::history::Series;
use agent_usage::model::{
    Agent, Origin, Projection, Severity, SourceState, Unix, UsageSource, UsageWindow,
    binding_window, first_to_run_out, format,
};
use agent_usage::stats::types::{AgentFilter, Period};
use agent_usage::time::{Tz, local};

use super::charts::{Dot, Gauge, bin_series, history_bins};
use super::style::{
    self, agent_series, caption, cell, gap, heading, note, severity_ink, severity_tone,
};
use crate::chrome::series;
use crate::chrome::tag::Tag;
use crate::chrome::text::{self, Text};

const LABEL_W: f32 = 108.0;
const PERCENT_W: f32 = 48.0;
const RESET_W: f32 = 96.0;
/// A card's width before the row shares out what is left; under three of
/// these side by side, the cards wrap.
const CARD_BASIS: f32 = 360.0;
/// A history chart's width before two share a line; narrower, they stack.
const CHART_BASIS: f32 = 420.0;

/// The header of a card whose source has not answered yet.
pub const FETCHING: &str = "取得中…";

pub const NONE_RUNS_OUT: &str = "このペースで上限に達する枠はありません";

/// The headline's label.
pub const RUNS_OUT_FIRST: &str = "最初に上限に達する枠";

/// What the bar and its tick mean, once under the cards.
pub const GAUGE_KEY: &str =
    "バー = 使用量 · ▼ = リセットまでの期間の経過位置（バーが ▼ を越えるとペース超過）";

/// The column headings of a card's rows.
pub const USED_HEADING: &str = "使用";
pub const RESET_HEADING: &str = "リセット";

/// The state word of a source that failed with no value to show, and of
/// one that is not set up: both wait on a person.
pub const FAILED: &str = "取得失敗";
pub const UNCONFIGURED: &str = "未設定";

pub struct Input<'a> {
    /// By [`Agent::index`]; `None` until the source's first answer.
    pub sources: &'a [Option<UsageSource>],
    pub series: &'a [Series],
    pub range: (Unix, Unix),
    pub period: Period,
    pub filter: AgentFilter,
    pub now: Unix,
    pub tz: &'a dyn Tz,
}

/// Whether the agent filter shows `agent`.
pub fn shows(filter: AgentFilter, agent: Agent) -> bool {
    match filter {
        AgentFilter::All => true,
        AgentFilter::One(one) => one == agent,
    }
}

/// "Codex 7d 56% · このペースだと11/28(金)に上限", else
/// [`NONE_RUNS_OUT`]; nothing current: "現在値なし".
pub fn summary_text(sources: &[UsageSource], now: Unix, tz: &dyn Tz) -> String {
    if !sources.iter().any(|s| s.is_current(now)) {
        return "現在値なし".to_owned();
    }
    match binding_window(sources, now) {
        Some(p) => {
            let mut text = format!(
                "{} {} {}",
                p.agent.display(),
                p.window.label,
                format::percent(p.window.used_percent)
            );
            if let Some(ex) = format::exhaustion(p.window, p.observed, now, tz) {
                text.push_str(" · ");
                text.push_str(&ex);
            }
            text
        }
        None => NONE_RUNS_OUT.to_owned(),
    }
}

/// The window among `sources` with values that are not current that would
/// run out first at the pace they had when read.
fn stale_binding(sources: &[UsageSource], now: Unix) -> Option<Projection<'_>> {
    first_to_run_out(
        sources
            .iter()
            .filter(|s| !s.windows.is_empty() && !s.is_current(now))
            .flat_map(|s| s.projections(now)),
    )
}

/// The lines under the headline: what it leaves out. `shown` are the sources
/// the filter shows, `all` every source that answered. Windows are compared
/// by the absolute time each runs out, from when its value was read.
/// - A shown source with old values: the headline judges by the current ones
///   only, and an old value that would run out sooner is named.
/// - A filter that hides the window that runs out first overall names it.
pub fn summary_notes(
    shown: &[UsageSource],
    all: &[UsageSource],
    filter: AgentFilter,
    now: Unix,
    tz: &dyn Tz,
) -> Vec<String> {
    let mut notes = Vec::new();
    let current = binding_window(shown, now);
    let old: Vec<&str> = shown
        .iter()
        .filter(|s| !s.windows.is_empty() && !s.is_current(now))
        .map(|s| s.agent.display())
        .collect();
    if !old.is_empty() {
        let sooner =
            stale_binding(shown, now).filter(|p| current.is_none_or(|c| p.runs_out_before(&c)));
        notes.push(match sooner {
            Some(p) => format!(
                "取得できた値のみで判定。古い値の {} {} は、{}",
                p.agent.display(),
                p.window.label,
                format::exhaustion(p.window, p.observed, now, tz).unwrap_or_default()
            ),
            None => format!("取得できた値のみで判定（{} は古い値）", old.join("・")),
        });
    }
    if let AgentFilter::One(agent) = filter
        && let Some(p) = binding_window(all, now)
        && p.agent != agent
        && current.is_none_or(|c| p.runs_out_before(&c))
    {
        let mut text = format!(
            "絞り込み外の {} {} が先に上限に達します",
            p.agent.display(),
            p.window.label
        );
        if let Some(ex) = format::exhaustion(p.window, p.observed, now, tz) {
            text.push_str(&format!("（{ex}）"));
        }
        text.push_str(" · 「全体」で表示");
        notes.push(text);
    }
    notes
}

/// "ペース超過 +27% · このペースだと11/27(木)に上限" when the value read
/// at `observed` was over pace then.
pub fn pace_line(w: &UsageWindow, observed: Unix, now: Unix, tz: &dyn Tz) -> Option<String> {
    let mut text = format::over_pace(w, observed)?;
    if let Some(ex) = format::exhaustion(w, observed, now, tz) {
        text.push_str(" · ");
        text.push_str(&ex);
    }
    Some(text)
}

/// What assistive technology reads for a gauge: "Codex 7d 56% 使用、
/// リセット 11/28(土)、ペース超過 +16% · …".
pub fn gauge_name(agent: Agent, label: &str, used: f64, reset: &str, pace: Option<&str>) -> String {
    let mut name = format!(
        "{} {} {} 使用",
        agent.display(),
        label,
        format::percent(used)
    );
    if !reset.is_empty() {
        name.push_str(&format!("、{RESET_HEADING} {reset}"));
    }
    if let Some(pace) = pace {
        name.push('、');
        name.push_str(pace);
    }
    name
}

fn setup_hint(agent: Agent) -> &'static str {
    match agent {
        Agent::Claude => "Claude Code にログインすると表示されます（claude を起動してログイン）",
        Agent::Codex => "Codex CLI をインストールしてログインすると表示されます（codex login）",
        Agent::Agy => "Antigravity CLI (agy 1.1.11 以降) をインストールすると表示されます",
    }
}

pub const HISTORY_MIN_HEIGHT: f32 = 250.0;

fn width(points: f32) -> f32 {
    crate::appearance::font(points)
}

/// Children of `parent`, in order: the summary (its headline row first),
/// the row of cards (one per agent the filter shows, in `Agent::ALL` order),
/// the gauge key and the history card. Returns the history charts.
pub fn build(tree: &mut UiTree, parent: WidgetId, input: &Input) -> Vec<WidgetId> {
    let now = input.now;
    let answered: Vec<UsageSource> = input.sources.iter().flatten().cloned().collect();
    let shown: Vec<UsageSource> = answered
        .iter()
        .filter(|s| shows(input.filter, s.agent))
        .cloned()
        .collect();
    let summary = tree.insert(Some(parent), Container::new(style::column(4.0)));
    let headline = tree.insert(
        Some(summary),
        Container::new(Style {
            align_items: noa_gpui_core::style::AlignItems::BASELINE,
            ..style::wrap_row(10.0)
        }),
    );
    let label = match input.filter {
        AgentFilter::All => RUNS_OUT_FIRST.to_owned(),
        AgentFilter::One(agent) => format!("{RUNS_OUT_FIRST}（{}）", agent.display()),
    };
    tree.insert(Some(headline), Text::Note.label(label));
    tree.insert(
        Some(headline),
        Text::Body
            .label(summary_text(&shown, now, input.tz))
            .weight(text::STRONG)
            .wrap(true),
    );
    for line in summary_notes(&shown, &answered, input.filter, now, input.tz) {
        note(tree, summary, line);
    }
    // A source that has no value and needs a person (a failure, no setup)
    // is named here too: its card may be below the fold.
    let waiting: Vec<(Agent, &str, Tone)> = shown
        .iter()
        .filter(|s| s.windows.is_empty())
        .filter_map(|s| match s.aged_state(now) {
            SourceState::Error(_) => Some((s.agent, FAILED, Tone::Critical)),
            SourceState::Unconfigured => Some((s.agent, UNCONFIGURED, Tone::Warning)),
            _ => None,
        })
        .collect();
    if !waiting.is_empty() {
        let tags = tree.insert(Some(summary), Container::new(style::wrap_row(8.0)));
        tree.insert(Some(tags), Text::Note.label("値がありません"));
        for (agent, word, tone) in waiting {
            tree.insert(
                Some(tags),
                Tag::new(format!("{} {word}", agent.display())).tone(tone),
            );
        }
    }

    // Side by side where three fit, else wrapped two and one.
    let row = tree.insert(
        Some(parent),
        Container::new(Style {
            align_items: noa_gpui_core::style::AlignItems::START,
            ..style::wrap_row(style::GUTTER)
        }),
    );
    for agent in Agent::ALL.into_iter().filter(|a| shows(input.filter, *a)) {
        match answered.iter().find(|s| s.agent == agent) {
            Some(source) => card(tree, row, source, now, input.tz),
            None => fetching_card(tree, row, agent),
        };
    }
    note(tree, parent, GAUGE_KEY);
    history_card(tree, parent, input)
}

/// Why a stale card's values are old, from the source's own data: a window
/// that reset after they were read, or their age past `stale_after`. `None`
/// when neither holds (the source marked them stale; its notes say why).
pub fn stale_reason(s: &UsageSource, now: Unix) -> Option<String> {
    let last = s.last_updated?;
    let reset: Vec<&str> = s
        .windows
        .iter()
        .filter(|w| w.resets_at.is_some_and(|r| r <= now && last < r))
        .map(|w| w.label.as_str())
        .collect();
    if !reset.is_empty() {
        Some(format!("古い値: {} がリセット済み", reset.join("・")))
    } else if now - last > s.stale_after {
        Some(format!(
            "古い値: 取得から{}経過",
            style::duration((now - last) as u64)
        ))
    } else {
        None
    }
}

/// A card and its header row, which starts with the state mark and the
/// agent's name.
fn card_head(
    tree: &mut UiTree,
    parent: WidgetId,
    agent: Agent,
    tone: Tone,
    filled: bool,
) -> (WidgetId, WidgetId) {
    let card = style::card(
        tree,
        parent,
        Style {
            gap: gap(8.0),
            ..style::wrap_item(width(CARD_BASIS), 1.0)
        },
    );
    let header = tree.insert(Some(card), Container::new(style::row(8.0)));
    tree.insert(Some(header), Dot { tone, filled });
    // The name in its agent's series ink: the colour of its history lines.
    let ink = series::ink(tree.theme(), agent_series(agent));
    tree.insert(
        Some(header),
        Text::Body
            .label(agent.display())
            .weight(text::STRONG)
            .color(Paint::Fixed(ink)),
    );
    (card, header)
}

/// The card of a source that has not answered yet: "取得中…". Only the
/// source can tell that it is unconfigured (L1-2.4), and a first answer can
/// take a while (a CLI starting, a request timing out).
fn fetching_card(tree: &mut UiTree, parent: WidgetId, agent: Agent) -> WidgetId {
    let (card, header) = card_head(tree, parent, agent, Tone::Neutral, false);
    style::spacer(tree, header);
    tree.insert(Some(header), Text::Note.label(FETCHING));
    card
}

fn card(tree: &mut UiTree, parent: WidgetId, s: &UsageSource, now: Unix, tz: &dyn Tz) -> WidgetId {
    let state = s.aged_state(now);
    let (tone, filled) = match &state {
        SourceState::Ok => (Tone::Success, true),
        SourceState::Stale { .. } => (Tone::Warning, false),
        SourceState::Error(_) => (Tone::Critical, true),
        SourceState::Unconfigured => (Tone::Neutral, false),
    };
    let (card, header) = card_head(tree, parent, s.agent, tone, filled);
    if let Some(plan) = &s.plan {
        tree.insert(
            Some(header),
            Tag::new(capitalised(plan)).tone(Tone::Neutral),
        );
    }
    match &state {
        SourceState::Error(_) => {
            tree.insert(Some(header), Tag::new(FAILED).tone(Tone::Critical));
        }
        SourceState::Unconfigured => {
            tree.insert(Some(header), Tag::new(UNCONFIGURED).tone(Tone::Warning));
        }
        SourceState::Ok | SourceState::Stale { .. } => {}
    }
    style::spacer(tree, header);

    let log = if s.origin == Origin::Log {
        "ログから · "
    } else {
        ""
    };
    // The lines under the header saying why the values are old or missing;
    // the source's notes are one of them for a stale card, else under the rows.
    let mut reasons: Vec<String> = Vec::new();
    let mut notes_shown = false;
    let age = match &state {
        SourceState::Ok => s
            .last_updated
            .map(|t| format!("{log}{}に取得", style::ago(t, now))),
        SourceState::Stale { since } => {
            reasons.extend(stale_reason(s, now));
            if !s.notes.is_empty() {
                reasons.push(s.notes.join(" · "));
                notes_shown = true;
            }
            if reasons.is_empty() {
                reasons.push("古い値: 最後に取得できた値です".to_owned());
            }
            Some(if log.is_empty() {
                format!("古い値 · {}", style::ago(*since, now))
            } else {
                format!("{log}{}", style::ago(*since, now))
            })
        }
        SourceState::Error(why) => {
            reasons.push(why.clone());
            s.last_updated
                .filter(|_| !s.windows.is_empty())
                .map(|t| format!("古い値 · {}", style::ago(t, now)))
        }
        SourceState::Unconfigured => None,
    };
    if let Some(age) = age {
        tree.insert(Some(header), Text::Note.label(age));
    }
    let has_rows = !s.windows.is_empty() || !s.buckets.is_empty() || s.spend.is_some();
    let reason_ink = if matches!(state, SourceState::Error(_)) && !has_rows {
        Paint::Fixed(crate::chrome::tag::tone_ink(tree.theme(), Tone::Critical))
    } else {
        Paint::Role(Role::Muted)
    };
    for reason in &reasons {
        tree.insert(
            Some(card),
            Text::Note
                .label(reason.clone())
                .color(reason_ink)
                .wrap(true),
        );
    }
    if state == SourceState::Unconfigured {
        note(tree, card, setup_hint(s.agent));
        return card;
    }
    if !has_rows && reasons.is_empty() {
        caption(tree, card, "取得した枠はありません");
    }
    if has_rows {
        column_headings(tree, card, !s.windows.is_empty());
    }

    // Values that are not current: muted text, gauges filled in the muted
    // colour (L1-2.4).
    let dimmed = state != SourceState::Ok;
    let row = Row {
        agent: s.agent,
        dimmed,
    };
    let bucket_rows = |tree: &mut UiTree, indent: f32| {
        for b in &s.buckets {
            row.gauge(tree, card, Value::plain(&b.label, indent, b.used_percent));
        }
    };
    // Scoped buckets go under the 7d row, else the last window; with no
    // window at all they are rows of their own.
    let weekly = s
        .windows
        .iter()
        .position(|w| w.label == "7d" || w.id.ends_with("7d"))
        .or(s.windows.len().checked_sub(1));
    // Pace and forecast are those the values had when read.
    let observed = s.observed_at(now);
    for (i, w) in s.windows.iter().enumerate() {
        let severity = w.severity(observed);
        let pace = pace_line(w, observed, now, tz);
        let reset = format::resets_in(w.resets_at, now, tz);
        row.gauge(
            tree,
            card,
            Value {
                label: &w.label,
                indent: 0.0,
                used: w.used_percent,
                tick: w.elapsed_fraction(observed),
                severity,
                reset: &reset,
                pace: pace.as_deref(),
            },
        );
        if let Some(line) = pace {
            sub_line(tree, card, line, (!dimmed).then_some(severity));
        }
        if Some(i) == weekly {
            bucket_rows(tree, 12.0);
        }
    }
    if weekly.is_none() {
        bucket_rows(tree, 0.0);
    }
    if let Some(spend) = &s.spend {
        row.gauge(
            tree,
            card,
            Value::plain(&spend.label, 0.0, spend.used_percent),
        );
        sub_line(tree, card, format!("使用額 {}", spend.detail), None);
    }
    if !notes_shown {
        // A first failure's source may also put its reason among the notes:
        // the reason is on the card once.
        for line in s.notes.iter().filter(|n| !reasons.contains(n)) {
            note(tree, card, line.clone());
        }
    }
    card
}

/// The headings over a card's rows: "使用" over the percentages and, when
/// the card has windows, "リセット" over their resets.
fn column_headings(tree: &mut UiTree, card: WidgetId, resets: bool) {
    let row = tree.insert(Some(card), Container::new(style::row(8.0)));
    cell(tree, row, width(LABEL_W), false, Text::Note.label(""));
    style::spacer(tree, row);
    cell(
        tree,
        row,
        width(PERCENT_W),
        true,
        Text::Note.label(USED_HEADING),
    );
    cell(
        tree,
        row,
        width(RESET_W),
        true,
        Text::Note.label(if resets { RESET_HEADING } else { "" }),
    );
}

/// The rows of one card.
struct Row {
    agent: Agent,
    dimmed: bool,
}

/// One window, bucket or spend.
struct Value<'a> {
    label: &'a str,
    /// Points the label is indented by (a scoped bucket).
    indent: f32,
    used: f64,
    tick: Option<f64>,
    severity: Severity,
    /// The reset column's text; empty without a reset.
    reset: &'a str,
    pace: Option<&'a str>,
}

impl<'a> Value<'a> {
    /// A bucket or spend: no tick, reset or pace.
    fn plain(label: &'a str, indent: f32, used: f64) -> Value<'a> {
        Value {
            label,
            indent,
            used,
            tick: None,
            severity: Severity::from_used(used),
            reset: "",
            pace: None,
        }
    }
}

impl Row {
    /// One value's row: label, gauge, percent and reset.
    fn gauge(&self, tree: &mut UiTree, parent: WidgetId, value: Value) {
        let Value {
            label,
            indent,
            used,
            tick,
            severity,
            reset,
            pace,
        } = value;
        let row = tree.insert(Some(parent), Container::new(style::row(8.0)));
        let ink = if indent > 0.0 || self.dimmed {
            Role::Muted
        } else {
            Role::Text
        };
        let name = Text::Body.label(label.to_owned()).color(ink);
        if indent > 0.0 {
            let host = tree.insert(
                Some(row),
                Container::new(Style {
                    padding: LayoutRect {
                        left: length(indent),
                        right: length(0.0),
                        top: length(0.0),
                        bottom: length(0.0),
                    },
                    ..Default::default()
                }),
            );
            cell(tree, host, width(LABEL_W) - indent, false, name);
        } else {
            cell(tree, row, width(LABEL_W), false, name);
        }
        tree.insert(
            Some(row),
            Gauge {
                used,
                tick,
                severity,
                dimmed: self.dimmed,
                name: gauge_name(self.agent, label, used, reset, pace),
            },
        );
        cell(
            tree,
            row,
            width(PERCENT_W),
            true,
            Text::Body
                .label(format::percent(used))
                .weight(text::STRONG)
                .color(if self.dimmed { Role::Muted } else { Role::Text }),
        );
        cell(
            tree,
            row,
            width(RESET_W),
            true,
            Text::Note.label(reset.to_owned()),
        );
    }
}

/// A line under a row, lined up with the gauge: in the severity's ink, or
/// muted.
fn sub_line(tree: &mut UiTree, parent: WidgetId, text: String, severity: Option<Severity>) {
    let host = tree.insert(
        Some(parent),
        Container::new(Style {
            padding: LayoutRect {
                left: length(width(LABEL_W) + crate::appearance::space(8.0)),
                right: length(0.0),
                top: length(0.0),
                bottom: length(0.0),
            },
            margin: LayoutRect {
                left: length(0.0),
                right: length(0.0),
                top: length(-4.0),
                bottom: length(0.0),
            },
            flex_shrink: 0.0,
            ..Default::default()
        }),
    );
    let ink = match severity {
        Some(s) => Paint::Fixed(severity_ink(tree.theme(), s)),
        None => Paint::Role(Role::Muted),
    };
    let label = Text::Note.label(text).color(ink).wrap(true);
    let label = if severity.is_some_and(|s| severity_tone(s) != Tone::Accent) {
        label.weight(text::STRONG)
    } else {
        label
    };
    tree.insert(Some(host), label);
}

/// "max" → "Max".
fn capitalised(plan: &str) -> String {
    let mut chars = plan.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// Which window a history series follows: its last word ("5h", "7d").
pub fn window_kind(label: &str) -> &str {
    label.rsplit(' ').next().unwrap_or(label)
}

/// A history chart's title for a window kind.
pub fn kind_title(kind: &str) -> String {
    match kind {
        "5h" => "5時間枠".to_owned(),
        "7d" => "7日枠".to_owned(),
        other => format!("{other} 枠"),
    }
}

/// The agent a history series ("Claude 5h", "Codex 7d", "agy Gemini 5h")
/// belongs to.
pub fn series_agent(label: &str) -> Agent {
    let lower = label.to_ascii_lowercase();
    Agent::ALL
        .into_iter()
        .find(|a| lower.starts_with(a.id()) || lower.starts_with(&a.display().to_ascii_lowercase()))
        .unwrap_or(Agent::Agy)
}

/// The series colour index of each of `labels`, which share one chart (see
/// [`style::distinct_hues`]).
pub fn series_hues(labels: &[&str]) -> Vec<usize> {
    let owners: Vec<usize> = labels
        .iter()
        .map(|l| agent_series(series_agent(l)))
        .collect();
    style::distinct_hues(&owners)
}

pub fn period_label(period: Period) -> &'static str {
    match period {
        Period::Today => "今日",
        Period::Days7 => "7日",
        Period::Days30 => "30日",
        Period::All => "全期間",
    }
}

pub fn filter_label(filter: AgentFilter) -> &'static str {
    match filter {
        AgentFilter::All => "全体",
        AgentFilter::One(a) => match a {
            Agent::Claude => "Claude",
            Agent::Codex => "Codex",
            Agent::Agy => "agy",
        },
    }
}

/// The chart's category labels for the history bins: the clock time within
/// one day ("9:05", or "9時" for whole hours), the date and time over several
/// days ("11/18 9:30"), the date alone for whole-day bins.
pub fn bin_labels(bins: &[Unix], tz: &dyn Tz) -> Vec<String> {
    let step = match bins {
        [a, b, ..] => b - a,
        _ => 3600,
    };
    let one_day = match (bins.first(), bins.last()) {
        (Some(a), Some(b)) => local(*a, tz).date == local(*b, tz).date,
        _ => true,
    };
    bins.iter()
        .map(|t| {
            let l = local(*t, tz);
            let date = format!("{}/{}", l.date.month, l.date.day);
            let minute = (t + i64::from(tz.offset_secs(*t))).rem_euclid(3600) / 60;
            let clock = if step % 3600 == 0 {
                format!("{}時", l.hour)
            } else {
                format!("{}:{minute:02}", l.hour)
            };
            if step >= 86_400 {
                date
            } else if one_day {
                clock
            } else {
                format!("{date} {clock}")
            }
        })
        .collect()
}

/// The limit history: one chart per window kind (5h, then 7d, then any
/// other), side by side where two fit. The window is the chart, the agent the
/// line's colour and its name in the legend.
fn history_card(tree: &mut UiTree, parent: WidgetId, input: &Input) -> Vec<WidgetId> {
    let card = style::card(tree, parent, Style::default());
    let head = tree.insert(Some(card), Container::new(style::wrap_row(10.0)));
    heading(tree, head, "制限の推移");
    caption(
        tree,
        head,
        format!(
            "{} · {} · 使用率 (%) · 凡例をクリックで線の表示を切替",
            period_label(input.period),
            filter_label(input.filter)
        ),
    );
    let drawn: Vec<&Series> = input
        .series
        .iter()
        .filter(|s| s.points.iter().any(|(_, v)| v.is_finite()))
        .collect();
    if drawn.is_empty() {
        caption(
            tree,
            card,
            "記録された値はまだありません（取得できた値を limits.jsonl に記録します）",
        );
        return Vec::new();
    }
    let mut kinds: Vec<&str> = Vec::new();
    for s in &drawn {
        let kind = window_kind(&s.label);
        if !kinds.contains(&kind) {
            kinds.push(kind);
        }
    }
    let rank = |k: &str| match k {
        "5h" => 0,
        "7d" => 1,
        _ => 2,
    };
    kinds.sort_by_key(|k| rank(k));
    let bins = history_bins(input.range);
    let labels = bin_labels(&bins, input.tz);
    let theme: Theme = tree.theme().clone();
    let charts_row = tree.insert(
        Some(card),
        Container::new(Style {
            align_items: noa_gpui_core::style::AlignItems::START,
            ..style::wrap_row(style::GUTTER)
        }),
    );
    let mut charts = Vec::new();
    for kind in kinds {
        let of_kind: Vec<&&Series> = drawn
            .iter()
            .filter(|s| window_kind(&s.label) == kind)
            .collect();
        let names: Vec<&str> = of_kind.iter().map(|s| s.label.as_str()).collect();
        let hues = series_hues(&names);
        let column = tree.insert(
            Some(charts_row),
            Container::new(Style {
                flex_direction: noa_gpui_core::style::FlexDirection::Column,
                gap: gap(4.0),
                ..style::wrap_item(width(CHART_BASIS), 1.0)
            }),
        );
        heading(tree, column, kind_title(kind));
        let mut chart = Chart::line(labels.clone())
            .range(0.0, 100.0)
            .format(|v| format!("{v:.0}%"))
            .height(HISTORY_MIN_HEIGHT);
        for (s, hue) in of_kind.iter().zip(hues) {
            chart = chart.series(
                ChartSeries::new(
                    s.label.clone(),
                    bin_series(s, &bins, input.range.1, super::MAX_GAP),
                )
                .color(series::mark(&theme, hue)),
            );
        }
        let id = tree.insert(Some(column), chart);
        tree.set_accessible_label(id, format!("制限の推移 {}", kind_title(kind)));
        charts.push(id);
    }
    charts
}
