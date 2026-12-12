//! The window: a header (tabs, period, agent, refresh) over the limits tab
//! (one card per agent, the binding-window summary, the limit history) and
//! the statistics tab (KPIs, charts, tables).
//!
//! Data reaches the screen through a [`Feed`]: [`LiveFeed`] over the limits
//! sources, the stats index and the history store (units A and B), or
//! [`DemoFeed`] over `demo.rs`. On every wake the screen drains the limits,
//! offers each fresh source to the history, and asks for a new report when
//! the index, the period or the filter changed.

pub mod charts;
pub mod explore;
pub mod limits;
pub mod prefs;
pub mod stats;
pub mod style;

use std::path::PathBuf;
use std::sync::Arc;

use noa_gpui_core::style::{FlexDirection, Rect as LayoutRect, Size as LayoutSize, length};
use noa_gpui_core::widgets::{
    Button, ButtonClicked, Chart, Container, ControlSize, Label, ScrollView, SegmentMode,
    SegmentedControl, SelectionChanged, TextField, Tone,
};
use noa_gpui_core::{
    Appearance, Event, Key, Message, Role, Style, Theme, UiTree, Widget, WidgetId,
};
use noa_gpui_platform::Screen;
use noa_gpui_scene::Size;
use noa_gpui_text::TextStore;

use agent_usage::history::{self, History, Series};
use agent_usage::limits::LimitsHandle;
use agent_usage::model::{Origin, SourceState, Unix, UsageSource};
use agent_usage::paths::{self, Roots};
use agent_usage::stats::types::{
    AgentFilter, KeyRow, Period, PeriodComparison, StatsAnalysis, StatsQuery, StatsReport,
};
use agent_usage::stats::{self as stats_index, Index, StatsHandle};
use agent_usage::time::{self, FixedTz, SystemTz, Tz};

use crate::chrome::status::{self, Presence, StatusBar};
use crate::chrome::text::Text;
use crate::chrome::{controls, header};
use prefs::{FILTERS, PERIODS, Prefs, PrefsStore, Tab, cycle};
use style::{GUTTER, fill, full, gap};

/// Seconds between the limit polls.
const POLL_SECS: i64 = 300;
/// Samples further apart than two polls break the history line.
const MAX_GAP: i64 = 2 * POLL_SECS;

/// Where the screen's data comes from.
pub trait Feed {
    /// Ask every limits source now and rescan the logs.
    fn refresh(&mut self);
    /// Limit updates since the last call.
    fn drain(&mut self) -> Vec<UsageSource>;
    /// A new report when the data changed since the last one, or `force`.
    fn report(
        &mut self,
        period: Period,
        filter: AgentFilter,
        now: Unix,
        tz: &dyn Tz,
        force: bool,
    ) -> Option<StatsReport>;
    /// The complete selection and its project catalog. Legacy/test feeds
    /// can still provide an unscoped report through `report`.
    fn analysis(
        &mut self,
        query: &StatsQuery,
        now: Unix,
        tz: &dyn Tz,
        force: bool,
    ) -> Option<StatsAnalysis> {
        self.report(query.period, query.agent, now, tz, force)
            .map(|report| StatsAnalysis {
                projects: report.per_project.clone(),
                report,
                comparison: None,
            })
    }
    /// The limit history over `range`, one series per window.
    fn limit_series(&self, range: (Unix, Unix)) -> Vec<Series>;
    /// Offers a source to the history store.
    fn offer(&mut self, source: &UsageSource, now: Unix);
    /// Whether this is the canned demo.
    fn is_demo(&self) -> bool {
        false
    }
}

/// The real sources (units A and B).
pub struct LiveFeed {
    limits: LimitsHandle,
    stats: StatsHandle,
    history: Option<History>,
    last_index: Option<Arc<Index>>,
    last_minute: Unix,
    history_failed: bool,
}

impl LiveFeed {
    pub fn start(roots: Roots, wake: Arc<dyn Fn() + Send + Sync>) -> LiveFeed {
        let history = roots
            .own_dir
            .as_deref()
            .map(|own| History::open(paths::history_path(own)));
        LiveFeed {
            limits: agent_usage::limits::start(roots.clone(), wake.clone()),
            stats: stats_index::start(roots, wake),
            history,
            last_index: None,
            last_minute: 0,
            history_failed: false,
        }
    }
}

impl Feed for LiveFeed {
    fn refresh(&mut self) {
        self.limits.refresh();
        self.stats.rescan();
    }

    fn drain(&mut self) -> Vec<UsageSource> {
        self.limits.drain()
    }

    fn report(
        &mut self,
        period: Period,
        filter: AgentFilter,
        now: Unix,
        tz: &dyn Tz,
        force: bool,
    ) -> Option<StatsReport> {
        let index = self.stats.index();
        let same = self
            .last_index
            .as_ref()
            .is_some_and(|last| Arc::ptr_eq(last, &index));
        // A new minute moves "today" and the periods' ends.
        let minute = now / 60;
        if same && !force && minute == self.last_minute {
            return None;
        }
        self.last_minute = minute;
        let report = stats_index::report(&index, period, filter, now, tz);
        self.last_index = Some(index);
        Some(report)
    }

    fn limit_series(&self, range: (Unix, Unix)) -> Vec<Series> {
        match &self.history {
            Some(h) => history::series(h.samples(range.0), range, MAX_GAP),
            None => Vec::new(),
        }
    }

    fn analysis(
        &mut self,
        query: &StatsQuery,
        now: Unix,
        tz: &dyn Tz,
        force: bool,
    ) -> Option<StatsAnalysis> {
        let index = self.stats.index();
        let same = self
            .last_index
            .as_ref()
            .is_some_and(|last| Arc::ptr_eq(last, &index));
        if same && !force && now / 60 == self.last_minute {
            return None;
        }
        self.last_minute = now / 60;
        let analysis = stats_index::analyze(&index, query, now, tz);
        self.last_index = Some(index);
        Some(analysis)
    }

    fn offer(&mut self, source: &UsageSource, now: Unix) {
        let Some(history) = &mut self.history else {
            return;
        };
        if let Err(e) = history.offer(source, now)
            && !self.history_failed
        {
            // Once: the window works without a history file.
            eprintln!("agent-usage: limit history not written: {e}");
            self.history_failed = true;
        }
    }
}

/// The canned data of `--demo`.
#[derive(Default)]
pub struct DemoFeed {
    drained: bool,
}

impl Feed for DemoFeed {
    fn refresh(&mut self) {
        self.drained = false;
    }

    fn drain(&mut self) -> Vec<UsageSource> {
        if std::mem::replace(&mut self.drained, true) {
            Vec::new()
        } else {
            crate::demo::sources(crate::demo::now())
        }
    }

    fn report(
        &mut self,
        period: Period,
        filter: AgentFilter,
        now: Unix,
        tz: &dyn Tz,
        force: bool,
    ) -> Option<StatsReport> {
        force.then(|| crate::demo::report(period, filter, now, tz))
    }

    fn limit_series(&self, range: (Unix, Unix)) -> Vec<Series> {
        crate::demo::history(crate::demo::now())
            .into_iter()
            .map(|s| Series {
                label: s.label,
                points: s
                    .points
                    .into_iter()
                    .filter(|(t, _)| *t >= range.0 && *t <= range.1)
                    .collect(),
            })
            .collect()
    }

    fn analysis(
        &mut self,
        query: &StatsQuery,
        now: Unix,
        tz: &dyn Tz,
        force: bool,
    ) -> Option<StatsAnalysis> {
        force.then(|| {
            crate::demo::analysis(query.period, query.agent, query.project.as_deref(), now, tz)
        })
    }

    fn offer(&mut self, _source: &UsageSource, _now: Unix) {}

    fn is_demo(&self) -> bool {
        true
    }
}

/// The time the screen shows: the system's, or the demo's fixed clock.
pub struct Clock {
    fixed: Option<Unix>,
    tz: Box<dyn Tz>,
}

impl Clock {
    pub fn live() -> Clock {
        Clock {
            fixed: None,
            tz: Box::new(SystemTz),
        }
    }

    pub fn fixed(now: Unix, tz: FixedTz) -> Clock {
        Clock {
            fixed: Some(now),
            tz: Box::new(tz),
        }
    }

    pub fn now(&self) -> Unix {
        self.fixed.unwrap_or_else(time::now)
    }

    pub fn tz(&self) -> &dyn Tz {
        self.tz.as_ref()
    }
}

pub const PERIOD_LABELS: [&str; 4] = ["今日", "7日", "30日", "全期間"];

/// The keys, shown under the view bar by キー操作 (?) or `?`.
pub const KEY_HELP: &str = "キー操作: 1 制限 · 2 統計 · T タブを切替 · P 期間を順に切替 · \
     A エージェントを順に切替 · R 更新 · / プロジェクトを選択（統計） · \
     Esc 選択パネル・この表示を閉じる · ? この表示を開閉";
pub const FILTER_LABELS: [&str; 4] = ["全体", "Claude", "Codex", "agy"];

pub struct AgentUsage {
    tree: UiTree,
    feed: Box<dyn Feed>,
    clock: Clock,
    prefs: Prefs,
    store: Option<PrefsStore>,
    prefs_failed: bool,
    /// The latest of each source, in `Agent::ALL` order; `None` until its first
    /// answer, which the card shows as being fetched.
    sources: [Option<UsageSource>; 3],
    report: StatsReport,
    projects: Vec<KeyRow>,
    comparison: Option<PeriodComparison>,
    explorer: explore::Explorer,
    tabs: WidgetId,
    period: WidgetId,
    agent: WidgetId,
    refresh: WidgetId,
    /// キー操作 (?) and the line of keys it shows.
    keys_button: WidgetId,
    key_help: WidgetId,
    header: header::Header,
    status: StatusBar,
    coverage: WidgetId,
    limits_host: WidgetId,
    /// The limit history's charts, one per window kind.
    history_charts: Vec<WidgetId>,
    /// The theme changed since the tab was built: its chart colours are
    /// picked for the theme, so it is built again.
    restyle: bool,
    stats_host: WidgetId,
    stats_shell: WidgetId,
    /// The minute the shown tab was built for (ages and "today" move).
    built_minute: Option<Unix>,
    /// Each source's state, aged, when the tab was built: a value going stale
    /// (its age or a reset) rebuilds the cards within the minute.
    built_states: Vec<Option<SourceState>>,
    /// The statistics tables' sideways scroll views, kept across rebuilds.
    stats_scrolls: stats::Scrolls,
    /// A key just ran a shortcut: the text the platform sends after the key
    /// is not typed (`/` would land in the project search it opened).
    swallow_text: bool,
}

impl AgentUsage {
    /// `store` is where the view is saved (`None`: never read or written).
    pub fn new(feed: Box<dyn Feed>, clock: Clock, prefs: Prefs, store: Option<PrefsStore>) -> Self {
        let mut tree = UiTree::new();
        crate::appearance::install(&mut tree, Theme::for_appearance(Appearance::Dark));
        let root = tree.insert(
            None,
            Container::new(Style {
                flex_direction: FlexDirection::Column,
                size: full(),
                ..Default::default()
            })
            .background(Role::Background),
        );
        let header = header::header(&mut tree, root, TITLE);
        header::set_context(&mut tree, &header, CONTEXT);
        let keys_button = tree.insert(
            Some(header.actions),
            Button::new("キー操作 (?)").tooltip("キーボードで使える操作を表示します"),
        );
        let refresh = tree.insert(Some(header.actions), Button::new("更新 (R)"));
        let switches = tree.insert(
            Some(root),
            Container::new(Style {
                padding: LayoutRect {
                    left: length(GUTTER),
                    right: length(GUTTER),
                    top: length(crate::appearance::space(8.0)),
                    bottom: length(crate::appearance::space(8.0)),
                },
                align_items: noa_gpui_core::style::AlignItems::CENTER,
                ..style::wrap_row(10.0)
            })
            .background(Role::Surface),
        );
        let tabs = tree.insert(
            Some(switches),
            SegmentedControl::new(["制限", "統計"], SegmentMode::SelectOne)
                .control_size(controls::control_size(ControlSize::Regular))
                .with_selected(&[prefs.tab.index()]),
        );
        let period = tree.insert(
            Some(switches),
            SegmentedControl::new(PERIOD_LABELS, SegmentMode::SelectOne)
                .control_size(controls::control_size(ControlSize::Small))
                .with_selected(&[period_index(prefs.period)]),
        );
        let agent = tree.insert(
            Some(switches),
            SegmentedControl::new(FILTER_LABELS, SegmentMode::SelectOne)
                .control_size(controls::control_size(ControlSize::Small))
                .with_selected(&[filter_index(prefs.agent)]),
        );
        tree.set_accessible_label(tabs, "表示 (1 制限 / 2 統計 / T 切替)");
        tree.set_accessible_label(period, "期間 (P で順に切替)");
        tree.set_accessible_label(
            agent,
            "エージェントの絞り込み、制限と統計の両方に効きます (A で順に切替)",
        );
        let key_help = tree.insert(
            Some(root),
            Container::new(Style {
                padding: LayoutRect {
                    left: length(GUTTER),
                    right: length(GUTTER),
                    top: length(0.0),
                    bottom: length(crate::appearance::space(8.0)),
                },
                flex_shrink: 0.0,
                ..Default::default()
            })
            .background(Role::Surface),
        );
        tree.insert(Some(key_help), Text::Note.label(KEY_HELP).wrap(true));
        tree.set_hidden(key_help, true);
        tree.insert(
            Some(root),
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
        let body = tree.insert(Some(root), Container::new(fill()));
        let scroll_style = || Style {
            flex_direction: FlexDirection::Column,
            padding: LayoutRect::length(GUTTER),
            gap: gap(GUTTER),
            ..fill()
        };
        let limits_host = tree.insert(Some(body), ScrollView::new(scroll_style()));
        let stats_shell = tree.insert(Some(body), Container::new(fill()));
        let explorer = explore::Explorer::new(&mut tree, stats_shell);
        let stats_host = tree.insert(Some(stats_shell), ScrollView::new(scroll_style()));
        let (status, trailing) = status::status_bar(&mut tree, root, (0.0, 460.0));
        let coverage = tree.insert(Some(trailing), Text::Note.label(""));

        let now = clock.now();
        let mut screen = AgentUsage {
            tree,
            feed,
            clock,
            prefs,
            store,
            prefs_failed: false,
            sources: Default::default(),
            report: StatsReport::empty((now, now)),
            projects: Vec::new(),
            comparison: None,
            explorer,
            tabs,
            period,
            agent,
            refresh,
            keys_button,
            key_help,
            header,
            status,
            coverage,
            limits_host,
            history_charts: Vec::new(),
            restyle: false,
            stats_host,
            stats_shell,
            built_minute: None,
            built_states: Vec::new(),
            stats_scrolls: Vec::new(),
            swallow_text: false,
        };
        // Nothing is laid out yet: any store serves the first build.
        screen.poll(true, &mut TextStore::new(Default::default()));
        screen
    }

    /// The demo window: canned data at the demo's fixed clock.
    pub fn demo(prefs: Prefs, store: Option<PrefsStore>) -> Self {
        AgentUsage::new(
            Box::<DemoFeed>::default(),
            Clock::fixed(crate::demo::now(), crate::demo::tz()),
            prefs,
            store,
        )
    }

    /// Takes in what the feed has, then rebuilds what changed.
    fn poll(&mut self, force_report: bool, text: &mut TextStore) {
        let now = self.clock.now();
        let mut changed = force_report;
        for source in self.feed.drain() {
            if source.state == SourceState::Ok && source.origin == Origin::Live {
                self.feed.offer(&source, now);
            }
            let at = source.agent.index();
            self.sources[at] = Some(source);
            changed = true;
        }
        let query = self.query();
        if let Some(analysis) = self
            .feed
            .analysis(&query, now, self.clock.tz(), force_report)
        {
            self.report = analysis.report;
            self.projects = analysis.projects;
            self.comparison = analysis.comparison;
            changed = true;
        }
        let minute = now / 60;
        if changed
            || self.built_minute != Some(minute)
            || self.built_states != self.aged_states(now)
        {
            self.rebuild(text);
        }
    }

    fn aged_states(&self, now: Unix) -> Vec<Option<SourceState>> {
        self.sources
            .iter()
            .map(|s| s.as_ref().map(|s| s.aged_state(now)))
            .collect()
    }

    fn period_range(&self) -> (Unix, Unix) {
        let now = self.clock.now();
        let tz = self.clock.tz();
        let today = time::local(now, tz).date;
        let first = match self.prefs.period {
            Period::Today => today,
            Period::Days7 => time::add_days(today, -6),
            Period::Days30 => time::add_days(today, -29),
            // The history keeps 400 days.
            Period::All => time::add_days(today, -399),
        };
        let start = time::day_start(first, tz);
        // "All": from the first sample on record.
        if self.prefs.period == Period::All {
            let first_sample = self
                .feed
                .limit_series((start, now))
                .iter()
                .filter_map(|s| s.points.first().map(|p| p.0))
                .min();
            if let Some(t) = first_sample {
                return (time::day_start(time::local(t, tz).date, tz), now);
            }
        }
        (start, now)
    }

    /// `text` must be the store the tree was laid out with: removed widgets
    /// release their text layouts in it.
    fn rebuild(&mut self, text: &mut TextStore) {
        let now = self.clock.now();
        self.built_minute = Some(now / 60);
        self.built_states = self.aged_states(now);
        let shown = self.prefs.tab;
        self.tree.set_hidden(self.limits_host, shown != Tab::Limits);
        self.tree.set_hidden(self.stats_shell, shown != Tab::Stats);
        self.tree.set_hidden(self.stats_host, shown != Tab::Stats);
        let (presence, coverage) = self.status_text();
        status::show_status(&mut self.tree, &self.status, presence.as_ref(), "");
        self.tree
            .update::<Label, _>(self.coverage, |label, cx| label.set_text(cx, coverage));
        match shown {
            Tab::Limits => {
                clear(&mut self.tree, self.limits_host, text);
                let range = self.period_range();
                let series: Vec<Series> = self
                    .feed
                    .limit_series(range)
                    .into_iter()
                    .filter(|s| series_matches(&s.label, self.prefs.agent))
                    .collect();
                self.history_charts = limits::build(
                    &mut self.tree,
                    self.limits_host,
                    &limits::Input {
                        sources: &self.sources,
                        series: &series,
                        range,
                        period: self.prefs.period,
                        filter: self.prefs.agent,
                        now,
                        tz: self.clock.tz(),
                    },
                );
            }
            Tab::Stats => {
                self.explorer.update(
                    &mut self.tree,
                    text,
                    &self.projects,
                    self.prefs.project.as_deref(),
                );
                // The tables are rebuilt every minute: keep where each one
                // was scrolled sideways.
                let saved: Vec<(&str, String)> = self
                    .stats_scrolls
                    .iter()
                    .filter_map(|(name, id)| {
                        let view = self.tree.get::<ScrollView>(*id)?;
                        Some((*name, view.save_state()?))
                    })
                    .collect();
                clear(&mut self.tree, self.stats_host, text);
                self.stats_scrolls = stats::build(
                    &mut self.tree,
                    self.stats_host,
                    &self.report,
                    self.prefs.period,
                    self.prefs.agent,
                    self.comparison.as_ref(),
                    self.clock.tz(),
                );
                for (name, id) in &self.stats_scrolls {
                    if let Some((_, state)) = saved.iter().find(|(n, _)| n == name) {
                        self.tree
                            .update::<ScrollView, _>(*id, |view, cx| view.restore_state(cx, state));
                    }
                }
            }
        }
    }

    fn status_text(&self) -> (Option<Presence>, String) {
        let c = &self.report.coverage;
        let coverage = if c.running || c.files_done < c.files_total {
            format!("集計中 {} / {} ファイル", c.files_done, c.files_total)
        } else {
            format!("ログ {} ファイル", c.files_total)
        };
        if self.prefs_failed {
            let failed = Presence::new(
                "保存できません",
                Tone::Warning,
                "表示の切替を保存できません。",
            );
            (Some(failed), coverage)
        } else if self.feed.is_demo() {
            let demo = Presence::demo("サンプルの値です。CLI・ログ・認証情報は読みません。");
            (Some(demo), coverage)
        } else {
            (None, coverage)
        }
    }

    /// Grows the history charts into the height the limits tab leaves below
    /// its last card: each chart by all of it when they share a line, by an
    /// equal share when they are stacked; never under the minimum.
    fn fit_history(&mut self) -> bool {
        if self.prefs.tab != Tab::Limits || self.history_charts.is_empty() {
            return false;
        }
        let last = self.tree.children(self.limits_host).last().copied();
        let (Some(host), Some(last)) = (
            self.tree.layout(self.limits_host),
            last.and_then(|id| self.tree.layout(id)),
        ) else {
            return false;
        };
        let drawn: Option<Vec<(WidgetId, f32, f32)>> = self
            .history_charts
            .iter()
            .map(|id| {
                let y = self.tree.window_origin(*id)?.y;
                Some((*id, y, self.tree.layout(*id)?.rect.height))
            })
            .collect();
        let Some(drawn) = drawn else {
            return false;
        };
        let lines = {
            let mut ys: Vec<f32> = drawn.iter().map(|(_, y, _)| *y).collect();
            ys.sort_by(f32::total_cmp);
            ys.dedup_by(|a, b| (*a - *b).abs() < 1.0);
            ys.len().max(1)
        };
        let spare = host.rect.height - (last.rect.y + last.rect.height) - GUTTER;
        let mut changed = false;
        for (chart, _, height) in drawn {
            let wanted = (height + spare / lines as f32)
                .max(limits::HISTORY_MIN_HEIGHT)
                .floor();
            if (wanted - height).abs() < 1.0 {
                continue;
            }
            self.tree.update::<Chart, _>(chart, |chart, cx| {
                let sized = std::mem::replace(chart, Chart::line(Vec::new())).height(wanted);
                *chart = sized;
                cx.request_layout();
            });
            changed = true;
        }
        changed
    }

    fn set_prefs(&mut self, prefs: Prefs, text: &mut TextStore) {
        if prefs == self.prefs {
            return;
        }
        let report_changed = prefs.period != self.prefs.period
            || prefs.agent != self.prefs.agent
            || prefs.project != self.prefs.project;
        if let Some(store) = &mut self.store {
            self.prefs_failed = !store.save(&prefs);
        }
        let (tab, period, agent) = (
            prefs.tab.index(),
            period_index(prefs.period),
            filter_index(prefs.agent),
        );
        self.prefs = prefs;
        if report_changed {
            self.explorer.page = 0;
            self.explorer.notice(&mut self.tree, "");
        }
        let select = |tree: &mut UiTree, id: WidgetId, i: usize| {
            tree.update::<SegmentedControl, _>(id, |s, cx| {
                if s.selected().get(i) != Some(&true) {
                    s.set_selected(cx, &[i]);
                }
            });
        };
        select(&mut self.tree, self.tabs, tab);
        select(&mut self.tree, self.period, period);
        select(&mut self.tree, self.agent, agent);
        if report_changed {
            self.poll(true, text);
        } else {
            self.rebuild(text);
        }
    }

    pub fn press(&mut self, c: char, text: &mut TextStore) -> bool {
        let p = self.prefs.clone();
        match c {
            '1' => self.set_prefs(
                Prefs {
                    tab: Tab::Limits,
                    ..p
                },
                text,
            ),
            '2' => self.set_prefs(
                Prefs {
                    tab: Tab::Stats,
                    ..p
                },
                text,
            ),
            't' => self.set_prefs(
                Prefs {
                    tab: p.tab.other(),
                    ..p
                },
                text,
            ),
            'p' => self.set_prefs(
                Prefs {
                    period: cycle(&PERIODS, p.period),
                    ..p
                },
                text,
            ),
            'a' => self.set_prefs(
                Prefs {
                    agent: cycle(&FILTERS, p.agent),
                    ..p
                },
                text,
            ),
            'r' => self.refresh_all(text),
            '?' => self.show_keys(!self.keys_shown()),
            '/' if p.tab == Tab::Stats => self.explorer.set_open(&mut self.tree, true),
            _ => return false,
        }
        true
    }

    fn keys_shown(&self) -> bool {
        !self.tree.is_hidden(self.key_help)
    }

    /// Shows or hides the line of keys; キー操作 (?) is drawn pressed while
    /// it shows.
    fn show_keys(&mut self, shown: bool) {
        self.tree.set_hidden(self.key_help, !shown);
        self.tree
            .update::<Button, _>(self.keys_button, |b, cx| b.set_selected(cx, shown));
    }

    fn refresh_all(&mut self, text: &mut TextStore) {
        self.feed.refresh();
        self.poll(true, text);
    }

    fn query(&self) -> StatsQuery {
        StatsQuery {
            period: self.prefs.period,
            agent: self.prefs.agent,
            project: self.prefs.project.clone(),
        }
    }

    fn copy_report(&mut self, format: agent_usage::export::Format) {
        let analysis = StatsAnalysis {
            report: self.report.clone(),
            projects: Vec::new(),
            comparison: self.comparison.clone(),
        };
        let notice =
            match agent_usage::export::render(&analysis, &self.query(), self.clock.now(), format) {
                Ok(report) => {
                    self.tree.clipboard().write_text(&report);
                    if self.tree.clipboard().read_text().as_deref() == Some(report.as_str()) {
                        "選択中の条件・比較・欠測情報を含むレポートをコピーしました".to_owned()
                    } else {
                        "レポートをコピーできませんでした。もう一度お試しください".to_owned()
                    }
                }
                Err(error) => format!("レポートをコピーできませんでした: {error}"),
            };
        self.explorer.notice(&mut self.tree, notice);
    }
}

/// Whether a history series (labelled "Claude 5h", "Codex 7d", "agy …")
/// belongs to the agents the filter shows.
fn series_matches(label: &str, filter: AgentFilter) -> bool {
    match filter {
        AgentFilter::All => true,
        AgentFilter::One(agent) => {
            let lower = label.to_ascii_lowercase();
            lower.starts_with(agent.id())
                || lower.starts_with(&agent.display().to_ascii_lowercase())
        }
    }
}

/// The character a key press types for the shortcuts: the platform reports
/// the unshifted key, so ⇧/ is `?`; letters are taken in lower case.
fn typed(key: char, shift: bool) -> char {
    match key {
        '/' if shift => '?',
        c => c.to_ascii_lowercase(),
    }
}

fn period_index(period: Period) -> usize {
    PERIODS.iter().position(|p| *p == period).unwrap_or(0)
}

fn filter_index(filter: AgentFilter) -> usize {
    FILTERS.iter().position(|f| *f == filter).unwrap_or(0)
}

fn clear(tree: &mut UiTree, parent: WidgetId, text: &mut TextStore) {
    for child in tree.children(parent).to_vec() {
        tree.remove(child, text);
    }
}

const TITLE: &str = "Agent Usage";

const CONTEXT: &str = "この端末のエージェント";

impl Screen for AgentUsage {
    fn prepare(&mut self, viewport: Size, text: &mut TextStore) -> bool {
        if std::mem::take(&mut self.restyle) {
            self.rebuild(text);
        }
        let drawn = self.tree.prepare(viewport, text).is_some();
        let refit = header::fit(&mut self.tree, &self.header);
        if self.fit_history() || refit {
            self.tree.prepare(viewport, text);
            return true;
        }
        drawn
    }

    fn set_system_appearance(&mut self, appearance: noa_gpui_core::Appearance) {
        let before = self.tree.theme().appearance;
        crate::appearance::system(&mut self.tree, appearance);
        self.restyle |= self.tree.theme().appearance != before;
    }
    fn tree(&self) -> &UiTree {
        &self.tree
    }

    fn tree_mut(&mut self) -> &mut UiTree {
        &mut self.tree
    }

    fn woken(&mut self, text: &mut TextStore) {
        self.poll(false, text);
    }

    fn dispatch(&mut self, event: Event, text: &mut TextStore) {
        match &event {
            Event::Text(_) if std::mem::take(&mut self.swallow_text) => return,
            Event::ModifiersChanged(_) => {}
            _ => self.swallow_text = false,
        }
        if let Event::KeyDown {
            key: Key::Escape, ..
        } = &event
            && self.prefs.tab == Tab::Stats
            && self.explorer.open
            && self
                .tree
                .get::<TextField>(self.explorer.search)
                .is_none_or(|field| field.composition().is_empty())
        {
            self.explorer.set_open(&mut self.tree, false);
            return;
        }
        if let Event::KeyDown {
            key: Key::Escape, ..
        } = &event
            && self.keys_shown()
        {
            self.show_keys(false);
            return;
        }
        if let Event::KeyDown {
            key: Key::Char(c),
            modifiers,
        } = &event
            && !(modifiers.ctrl || modifiers.alt || modifiers.meta || modifiers.command)
            && self.tree.focused() != Some(self.explorer.search)
            && self.press(typed(*c, modifiers.shift), text)
        {
            self.swallow_text = true;
            return;
        }
        // Buttons in the pinned toolkit activate with Space. Also accept
        // Enter on the focused button, including project results.
        let event = match event {
            Event::KeyDown {
                key: Key::Enter,
                modifiers,
            } if !(modifiers.ctrl || modifiers.alt || modifiers.meta || modifiers.command)
                && self.tree.focused().is_some_and(|id| {
                    self.tree.is_enabled(id) && self.tree.get::<Button>(id).is_some()
                }) =>
            {
                Event::KeyDown {
                    key: Key::Space,
                    modifiers,
                }
            }
            event => event,
        };
        self.tree.dispatch(event, text);
        for message in self.tree.take_messages() {
            self.handle(message, text);
        }
    }

    fn handle(&mut self, message: Message, text: &mut TextStore) {
        if self.prefs.tab == Tab::Stats
            && let Some(action) = self.explorer.handle(
                &mut self.tree,
                &message,
                text,
                &self.projects,
                self.prefs.project.as_deref(),
            )
        {
            match action {
                explore::Action::Select(project) => {
                    let prefs = Prefs {
                        project,
                        ..self.prefs.clone()
                    };
                    self.set_prefs(prefs, text);
                }
                explore::Action::Copy(format) => self.copy_report(format),
            }
            return;
        }
        let p = self.prefs.clone();
        if let Some(SelectionChanged(i)) = message.downcast_ref::<SelectionChanged>() {
            let i = *i;
            if message.source == self.tabs {
                let tab = if i == 0 { Tab::Limits } else { Tab::Stats };
                self.set_prefs(Prefs { tab, ..p }, text);
            } else if message.source == self.period
                && let Some(period) = PERIODS.get(i)
            {
                self.set_prefs(
                    Prefs {
                        period: *period,
                        ..p
                    },
                    text,
                );
            } else if message.source == self.agent
                && let Some(agent) = FILTERS.get(i)
            {
                self.set_prefs(Prefs { agent: *agent, ..p }, text);
            }
        } else if message.source == self.refresh
            && message.downcast_ref::<ButtonClicked>().is_some()
        {
            self.refresh_all(text);
        } else if message.source == self.keys_button
            && message.downcast_ref::<ButtonClicked>().is_some()
        {
            self.show_keys(!self.keys_shown());
        }
    }
}

/// The prefs file: `--prefs`, else `<data dir>/noa/agent-usage/view.json`.
pub fn default_prefs_path() -> Option<PathBuf> {
    Roots::system().own_dir.map(|own| paths::prefs_path(&own))
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[path = "exploration_tests.rs"]
mod exploration_tests;
