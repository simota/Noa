//! Acceptance tests for discovering, selecting and sharing a project.
//! Use the real demo analysis so a scope change must change the underlying
//! report, not just the labels in a legacy report-only test feed.

use std::collections::BTreeSet;

use agent_usage::model::Agent;
use agent_usage::stats::types::{Availability, Counts};
use noa_gpui_core::widgets::{Chart, Label};
use noa_gpui_core::{Modifiers, PointerButton, StyleSheet};
use noa_gpui_scene::{Point, Rect, Size};

use super::style::CellText;
use super::*;
use crate::chrome::tag::Tag;
use crate::demo;

struct Harness {
    screen: AgentUsage,
    text: TextStore,
    size: Size,
}

impl Harness {
    fn new(prefs: Prefs, store: Option<PrefsStore>) -> Self {
        let mut harness = Self {
            screen: AgentUsage::demo(
                Prefs {
                    tab: Tab::Stats,
                    ..prefs
                },
                store,
            ),
            text: TextStore::new(Default::default()),
            size: Size::new(1280.0, 860.0),
        };
        harness.prepare();
        harness
    }

    fn prepare(&mut self) {
        self.screen.prepare(self.size, &mut self.text);
    }

    fn dispatch(&mut self, event: Event) {
        self.screen.dispatch(event, &mut self.text);
        self.prepare();
    }

    fn key(&mut self, key: Key) {
        self.dispatch(Event::KeyDown {
            key,
            modifiers: Modifiers::default(),
        });
    }

    fn click(&mut self, id: WidgetId) {
        let rect = window_rect(&self.screen.tree, id);
        assert!(rect.width > 0.0 && rect.height > 0.0);
        let pos = Point::new(rect.x + rect.width / 2.0, rect.y + rect.height / 2.0);
        self.dispatch(Event::PointerMove { pos });
        self.dispatch(Event::PointerDown {
            pos,
            button: PointerButton::Primary,
        });
        self.dispatch(Event::PointerUp {
            pos,
            button: PointerButton::Primary,
        });
    }

    fn open(&mut self) {
        if !self.screen.explorer.open {
            self.click(self.screen.explorer.toggle);
        }
    }

    fn search(&mut self, query: &str) {
        self.open();
        self.screen
            .tree
            .set_focus(Some(self.screen.explorer.search));
        self.dispatch(Event::KeyDown {
            key: Key::Char('a'),
            modifiers: Modifiers {
                ctrl: true,
                command: true,
                ..Modifiers::default()
            },
        });
        if query.is_empty() {
            self.key(Key::Backspace);
        } else {
            self.dispatch(Event::Text(query.to_owned()));
        }
        assert_eq!(self.screen.explorer.query, query);
    }

    fn choose_segment(&mut self, id: WidgetId, target: usize) {
        let current = self
            .screen
            .tree
            .get::<SegmentedControl>(id)
            .unwrap()
            .selected()
            .iter()
            .position(|selected| *selected)
            .unwrap();
        self.screen.tree.set_focus(Some(id));
        for _ in 0..current.abs_diff(target) {
            self.key(if target > current {
                Key::ArrowRight
            } else {
                Key::ArrowLeft
            });
        }
        self.key(Key::Space);
    }

    fn visible_projects(&self) -> Vec<String> {
        self.screen
            .explorer
            .rows
            .iter()
            .map(|(_, name)| name.clone())
            .collect()
    }

    fn all_pages(&mut self) -> Vec<String> {
        for _ in 0..self.screen.explorer.page {
            self.click(self.screen.explorer.previous);
        }
        assert_eq!(self.screen.explorer.page, 0);
        let mut result = Vec::new();
        for _ in 0..=self.screen.projects.len() {
            result.extend(self.visible_projects());
            let page = self.screen.explorer.page;
            self.click(self.screen.explorer.next);
            if self.screen.explorer.page == page {
                return result;
            }
        }
        panic!("the project pager did not stop at the final page");
    }

    fn select(&mut self, project: &str) {
        self.search(project);
        let id = self
            .screen
            .explorer
            .rows
            .iter()
            .find(|(_, name)| name == project)
            .unwrap()
            .0;
        self.click(id);
        assert_eq!(self.screen.prefs.project.as_deref(), Some(project));
    }

    fn labels(&self) -> Vec<String> {
        labels_under(&self.screen.tree, self.screen.stats_shell)
    }

    fn search_field(&self) -> &TextField {
        self.screen
            .tree
            .get::<TextField>(self.screen.explorer.search)
            .unwrap()
    }

    fn next_minute(&mut self) {
        self.screen.clock = Clock::fixed(self.screen.clock.now() + 60, demo::tz());
        self.screen.woken(&mut self.text);
        self.prepare();
    }
}

fn labels_under(tree: &UiTree, id: WidgetId) -> Vec<String> {
    let own = tree
        .get::<Label>(id)
        .map(|label| label.text().to_owned())
        .or_else(|| tree.get::<CellText>(id).map(|cell| cell.text().to_owned()))
        .or_else(|| tree.get::<Tag>(id).map(|tag| tag.text().to_owned()));
    own.into_iter()
        .chain(
            tree.children(id)
                .iter()
                .flat_map(|child| labels_under(tree, *child)),
        )
        .collect()
}

fn window_rect(tree: &UiTree, id: WidgetId) -> Rect {
    let origin = tree.window_origin(id).unwrap();
    let size = tree.layout(id).unwrap().rect;
    Rect::new(origin.x, origin.y, size.width, size.height)
}

struct RefusingClipboard;

impl noa_gpui_core::clipboard::Clipboard for RefusingClipboard {
    fn read_text(&mut self) -> Option<String> {
        Some("previous clipboard content".to_owned())
    }

    fn write_text(&mut self, _text: &str) {}
}

#[test]
fn all_eighteen_projects_are_reachable_in_five_row_pages_and_search() {
    let mut h = Harness::new(Prefs::default(), None);
    h.open();
    let mut visited = Vec::new();
    for (page, expected_len) in [5, 5, 5, 3].into_iter().enumerate() {
        assert_eq!(h.screen.explorer.page, page);
        assert_eq!(h.screen.explorer.rows.len(), expected_len);
        visited.extend(h.visible_projects());
        h.click(h.screen.explorer.next);
    }
    assert_eq!(h.screen.explorer.page, 3, "last page must not wrap");
    assert_eq!(visited.len(), 18);
    assert_eq!(
        visited.into_iter().collect::<BTreeSet<_>>(),
        demo::PROJECTS.map(str::to_owned).into_iter().collect()
    );
    h.search(" SIGMA ");
    assert_eq!(h.screen.explorer.page, 0);
    assert_eq!(h.visible_projects(), ["~/work/sigma"]);
    assert!(h.labels().iter().any(|s| s == "1件 / 全18件 · 1 / 1ページ"));
    h.search("no-such-project");
    assert!(h.visible_projects().is_empty());
    assert!(
        h.labels()
            .iter()
            .any(|s| s == "検索に一致するプロジェクトはありません")
    );
    h.search("");
    h.click(h.screen.explorer.previous);
    assert_eq!(h.screen.explorer.page, 0);
    assert_eq!(h.screen.explorer.rows.len(), 5);
}

#[test]
fn sorting_covers_every_page_and_retains_the_search_condition() {
    let mut h = Harness::new(Prefs::default(), None);
    h.open();
    h.choose_segment(h.screen.explorer.sort_control, 2);
    let by_name = h.all_pages();
    assert_eq!(by_name.len(), 18);
    assert!(by_name.windows(2).all(|pair| pair[0] < pair[1]));

    h.choose_segment(h.screen.explorer.sort_control, 1);
    assert_eq!(h.screen.explorer.page, 0);
    let by_turns = h.all_pages();
    let turns: Vec<u64> = by_turns
        .iter()
        .map(|name| {
            h.screen
                .projects
                .iter()
                .find(|row| row.key == *name)
                .unwrap()
                .counts
                .c
                .turns
        })
        .collect();
    assert_eq!(turns.len(), 18);
    assert!(turns.windows(2).all(|pair| pair[0] >= pair[1]));
    h.search("SIGMA");
    h.choose_segment(h.screen.explorer.sort_control, 2);
    assert_eq!(h.search_field().text(), "SIGMA");
    assert_eq!(h.visible_projects(), ["~/work/sigma"]);
}

#[test]
fn selecting_the_eighteenth_project_changes_kpis_and_survives_filter_changes() {
    let mut h = Harness::new(Prefs::default(), None);
    let overview = stats::kpis(&h.screen.report);
    let expected = h
        .screen
        .projects
        .iter()
        .find(|row| row.key == "~/work/sigma")
        .unwrap()
        .counts
        .clone();
    h.select("~/work/sigma");
    assert!(!h.screen.explorer.open);
    assert_eq!(h.screen.report.project.as_deref(), Some("~/work/sigma"));
    assert_eq!(h.screen.report.total.c, expected.c);
    assert_eq!(h.screen.report.total.sessions, expected.sessions);
    assert_eq!(h.screen.report.per_project.len(), 1);
    assert_ne!(stats::kpis(&h.screen.report), overview);
    assert!(
        h.labels()
            .iter()
            .any(|s| s == &style::count(expected.c.turns))
    );

    h.key(Key::Char('p'));
    h.key(Key::Char('a'));
    assert_eq!(h.screen.prefs.period, Period::Days30);
    assert_eq!(h.screen.prefs.agent, AgentFilter::One(Agent::Claude));
    assert_eq!(h.screen.prefs.project.as_deref(), Some("~/work/sigma"));
    let filtered = h
        .screen
        .projects
        .iter()
        .find(|row| row.key == "~/work/sigma")
        .unwrap();
    assert_eq!(h.screen.report.total.c, filtered.counts.c);
    assert_eq!(h.screen.report.total.sessions, filtered.counts.sessions);
    assert_eq!(h.screen.report.per_agent.len(), 1);
    assert_eq!(h.screen.report.per_agent[0].0, Agent::Claude);
}

#[test]
fn unknown_or_unrecorded_project_never_falls_back_to_overview() {
    for (project, agent) in [
        ("~/work/removed-project", AgentFilter::All),
        (demo::PROJECTS[0], AgentFilter::One(Agent::Agy)),
    ] {
        let h = Harness::new(
            Prefs {
                project: Some(project.to_owned()),
                agent,
                ..Prefs::default()
            },
            None,
        );
        assert_eq!(h.screen.report.project.as_deref(), Some(project));
        assert_eq!(h.screen.report.total.c.turns, 0);
        assert_eq!(h.screen.report.total.c.tokens.total(), 0);
        assert_eq!(h.screen.report.total.sessions, 0);
        assert!(h.screen.report.per_project.is_empty());
        assert!(!h.screen.projects.is_empty(), "the overview has other data");
        assert!(
            h.screen
                .report
                .per_agent
                .iter()
                .all(|(_, _, availability)| matches!(availability, Availability::Missing(_)))
        );
        assert!(
            stats::kpis(&h.screen.report)
                .iter()
                .all(|(_, value, _)| value == "—")
        );
        assert!(
            h.labels()
                .iter()
                .any(|s| s.contains("この期間・エージェントの記録がありません"))
        );
    }
}

#[test]
fn project_selection_roundtrips_and_clear_keeps_period_and_agent() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("view.json");
    let mut h = Harness::new(
        Prefs {
            period: Period::Days30,
            agent: AgentFilter::One(Agent::Codex),
            ..Prefs::default()
        },
        Some(PrefsStore::at(path.clone())),
    );
    h.select("~/work/sigma");
    let saved = PrefsStore::at(path.clone()).load();
    assert_eq!(saved, h.screen.prefs);
    let mut reopened = Harness::new(saved, Some(PrefsStore::at(path.clone())));
    assert_eq!(
        reopened.screen.report.project.as_deref(),
        Some("~/work/sigma")
    );
    assert_eq!(reopened.screen.report.total, h.screen.report.total);
    reopened.click(reopened.screen.explorer.clear);
    assert_eq!(reopened.screen.prefs.project, None);
    assert_eq!(reopened.screen.prefs.period, Period::Days30);
    assert_eq!(reopened.screen.prefs.agent, AgentFilter::One(Agent::Codex));
    assert_eq!(PrefsStore::at(path).load(), reopened.screen.prefs);
    assert_eq!(reopened.screen.report.per_project.len(), 18);
}

#[test]
fn clipboard_exports_contain_only_the_selected_project_and_filter() {
    let mut h = Harness::new(
        Prefs {
            period: Period::Days30,
            agent: AgentFilter::One(Agent::Claude),
            ..Prefs::default()
        },
        None,
    );
    h.select("~/work/sigma");
    h.click(h.screen.explorer.json);
    let json = h.screen.tree.clipboard().read_text().unwrap();
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(value["selection"]["project"], "~/work/sigma");
    assert_eq!(value["selection"]["period"], "30d");
    assert_eq!(value["selection"]["agent"], "claude");
    assert_eq!(
        value["report"]["totals"]["turns"]["value"].as_u64(),
        Some(h.screen.report.total.c.turns)
    );
    assert_eq!(value["report"]["per_project"].as_array().unwrap().len(), 1);
    for report in [
        &value["report"],
        &value["comparison"]["current"],
        &value["comparison"]["previous"],
    ] {
        assert_eq!(report["project"], "~/work/sigma");
        assert_eq!(report["per_agent"].as_array().unwrap().len(), 1);
        assert_eq!(report["per_agent"][0]["agent"], "claude");
    }
    h.click(h.screen.explorer.csv);
    let csv = h.screen.tree.clipboard().read_text().unwrap();
    assert!(csv.starts_with("section,scope,agent,project,name,metric,value,status,"));
    assert!(csv.contains("comparison_current"));
    assert!(csv.contains("comparison_previous"));
    for exported in [&json, &csv] {
        assert!(exported.contains("~/work/sigma"));
        for other in demo::PROJECTS
            .iter()
            .filter(|name| **name != "~/work/sigma")
        {
            assert!(!exported.contains(*other), "leaked project {other}");
        }
    }
    assert!(
        h.labels()
            .iter()
            .any(|s| s.contains("レポートをコピーしました"))
    );
    h.screen.tree.set_clipboard(Box::new(RefusingClipboard));
    h.click(h.screen.explorer.json);
    assert_eq!(
        h.screen.tree.clipboard().read_text().as_deref(),
        Some("previous clipboard content")
    );
    let labels = h.labels();
    assert!(labels.iter().any(|s| s.contains("コピーできませんでした")));
    assert!(
        !labels
            .iter()
            .any(|s| s.contains("レポートをコピーしました"))
    );
}

#[test]
fn text_and_ime_input_do_not_trigger_global_shortcuts_or_submit_preedit() {
    let mut h = Harness::new(Prefs::default(), None);
    h.open();
    let before = h.screen.prefs.clone();
    let report_widgets = h.screen.tree.children(h.screen.stats_host).to_vec();
    for character in "part12/".chars() {
        h.key(Key::Char(character));
        h.dispatch(Event::Text(character.to_string()));
    }
    assert_eq!(h.screen.prefs, before);
    assert_eq!(h.search_field().text(), "part12/");
    assert_eq!(h.screen.tree.children(h.screen.stats_host), report_widgets);

    h.search("work");
    h.dispatch(Event::Composition {
        text: "へんかん".into(),
        cursor: Some((0, 12)),
    });
    h.key(Key::Enter);
    h.key(Key::Escape);
    assert!(h.screen.explorer.open);
    assert_eq!(h.screen.tree.focused(), Some(h.screen.explorer.search));
    assert_eq!(h.search_field().composition(), "へんかん");
    assert_eq!(h.search_field().text(), "work");
    h.dispatch(Event::Text("変換".into()));
    assert_eq!(h.search_field().text(), "work変換");
    assert_eq!(h.screen.explorer.query, "work変換");
    assert!(h.search_field().composition().is_empty());
    assert_eq!(h.screen.prefs, before);
}

#[test]
fn keyboard_navigation_can_open_find_select_and_dismiss_a_project() {
    let mut h = Harness::new(Prefs::default(), None);
    h.key(Key::Char('/'));
    assert_eq!(h.screen.tree.focused(), Some(h.screen.explorer.search));
    h.search("sigma");
    h.key(Key::Tab);
    assert_eq!(
        h.screen.tree.focused(),
        Some(h.screen.explorer.sort_control)
    );
    h.key(Key::Escape);
    assert!(!h.screen.explorer.open);
    assert_eq!(h.screen.tree.focused(), Some(h.screen.explorer.toggle));
    h.key(Key::Char('/'));
    assert_eq!(h.search_field().text(), "sigma");
    h.key(Key::Enter);
    assert_eq!(h.screen.tree.focused(), Some(h.screen.explorer.rows[0].0));
    assert_eq!(h.screen.prefs.project, None);
    h.key(Key::Enter);
    assert_eq!(h.screen.prefs.project.as_deref(), Some("~/work/sigma"));
    assert!(!h.screen.explorer.open);
    assert_eq!(h.screen.tree.focused(), Some(h.screen.explorer.toggle));
}

#[test]
fn minute_refresh_preserves_search_focus_selection_and_composition() {
    let mut h = Harness::new(Prefs::default(), None);
    h.search("work");
    let search = h.screen.explorer.search;
    h.screen
        .tree
        .update::<TextField, _>(search, |field, cx| field.select(cx, 1..3));
    h.dispatch(Event::Composition {
        text: "へんかん".into(),
        cursor: Some((0, 12)),
    });
    let caret = h.search_field().caret();
    h.next_minute();
    assert_eq!(h.screen.explorer.search, search);
    assert_eq!(h.screen.tree.focused(), Some(search));
    assert_eq!(h.search_field().text(), "work");
    assert_eq!(h.search_field().selection(), 1..3);
    assert_eq!(h.search_field().caret(), caret);
    assert_eq!(h.search_field().composition(), "へんかん");
    h.dispatch(Event::Text("変換".into()));
    assert_eq!(h.search_field().text(), "w変換k");
    assert_eq!(h.screen.explorer.query, "w変換k");
}

#[test]
fn focused_result_keeps_its_project_identity_through_a_report_rebuild() {
    let mut h = Harness::new(Prefs::default(), None);
    h.search("sigma");
    h.key(Key::Enter);
    assert_eq!(h.screen.tree.focused(), Some(h.screen.explorer.rows[0].0));
    h.next_minute();
    assert_eq!(h.visible_projects(), ["~/work/sigma"]);
    assert_eq!(h.screen.tree.focused(), Some(h.screen.explorer.rows[0].0));
    h.key(Key::Space);
    assert_eq!(h.screen.report.project.as_deref(), Some("~/work/sigma"));
    assert!(!h.screen.explorer.open);
}

#[test]
fn minimum_width_and_large_text_keep_exploration_controls_accessible() {
    for scale in [1.0, 1.6] {
        let mut h = Harness::new(
            Prefs {
                project: Some(demo::PROJECTS[1].to_owned()),
                ..Prefs::default()
            },
            None,
        );
        h.size = Size::new(720.0, 640.0);
        // The supported appearance presets stop at 1.5. Stress the scalable
        // controls at 1.6 without changing process-wide appearance settings.
        // GPUI 0.2.1 segments intentionally ignore CSS font-size.
        h.screen.tree.set_stylesheet(
            StyleSheet::parse(&format!(
                "Button, TextField {{ font-size: {}px; }}",
                14.0 * scale
            ))
            .unwrap(),
        );
        h.prepare();
        h.open();
        let mut controls = vec![
            h.screen.tabs,
            h.screen.period,
            h.screen.agent,
            h.screen.refresh,
            h.screen.explorer.toggle,
            h.screen.explorer.clear,
            h.screen.explorer.json,
            h.screen.explorer.csv,
            h.screen.explorer.search,
            h.screen.explorer.sort_control,
            h.screen.explorer.previous,
            h.screen.explorer.next,
        ];
        controls.extend(h.screen.explorer.rows.iter().map(|(id, _)| *id));
        let rectangles: Vec<_> = controls
            .into_iter()
            .map(|id| {
                assert!(!h.screen.tree.is_hidden(id));
                (id, window_rect(&h.screen.tree, id))
            })
            .collect();
        for (index, (id, rect)) in rectangles.iter().enumerate() {
            assert!(rect.width > 0.0 && rect.height > 0.0, "{id:?}: {rect:?}");
            assert!(
                rect.x >= -0.5
                    && rect.y >= -0.5
                    && rect.x + rect.width <= h.size.width + 0.5
                    && rect.y + rect.height <= h.size.height + 0.5,
                "scale {scale}, offscreen {id:?}: {rect:?}"
            );
            for (other_id, other) in &rectangles[index + 1..] {
                let overlap_x =
                    (rect.x + rect.width).min(other.x + other.width) - rect.x.max(other.x);
                let overlap_y =
                    (rect.y + rect.height).min(other.y + other.height) - rect.y.max(other.y);
                assert!(
                    overlap_x <= 0.5 || overlap_y <= 0.5,
                    "scale {scale}, overlapping controls {id:?} and {other_id:?}"
                );
            }
        }
    }
}

#[test]
fn comparison_shows_exact_elapsed_ranges_and_handles_a_zero_baseline() {
    let mut h = Harness::new(
        Prefs {
            period: Period::Today,
            ..Prefs::default()
        },
        None,
    );
    let labels = h.labels().join("\n");
    assert!(labels.contains("今回: 2026/11/24 00:00 → 2026/11/24 12:00 未満"));
    assert!(labels.contains("前回: 2026/11/23 00:00 → 2026/11/23 12:00 未満"));
    assert!(labels.contains("完了したUTC時間帯"));

    let mut comparison = h.screen.comparison.clone().unwrap();
    for (report, value) in [(&mut comparison.current, 10), (&mut comparison.previous, 0)] {
        let mut counts = Counts::empty();
        counts.c.tokens.input = value;
        counts.c.turns = value;
        counts.sessions = value;
        report.total = counts.clone();
        report.per_agent = vec![(Agent::Claude, counts, Availability::Full)];
    }
    h.screen.comparison = Some(comparison.clone());
    h.screen.rebuild(&mut h.text);
    h.prepare();
    let labels = h.labels();
    assert!(labels.iter().any(|s| s == "+10 · 前期間は0"));
    assert!(
        !labels
            .iter()
            .any(|s| s.contains("NaN") || s.contains("inf%"))
    );

    comparison.previous.total.c.tokens.input = 20;
    comparison.previous.total.c.turns = 20;
    comparison.previous.total.sessions = 20;
    h.screen.comparison = Some(comparison);
    h.screen.rebuild(&mut h.text);
    h.prepare();
    assert!(h.labels().iter().any(|s| s == "-10 (-50.0%)"));

    h.choose_segment(h.screen.period, 3);
    assert!(h.screen.comparison.is_none());
    assert!(
        h.labels()
            .iter()
            .any(|s| s.contains("全期間には比較期間がありません"))
    );
}

#[test]
fn token_charts_omit_missing_sources_but_keep_recorded_zero_series() {
    fn series(tree: &UiTree, id: WidgetId) -> Vec<Vec<(String, Vec<f64>)>> {
        tree.get::<Chart>(id)
            .map(|chart| {
                chart
                    .series_list()
                    .iter()
                    .map(|s| (s.name.clone(), s.values.clone()))
                    .collect()
            })
            .into_iter()
            .chain(
                tree.children(id)
                    .iter()
                    .flat_map(|child| series(tree, *child)),
            )
            .collect()
    }
    fn notes(tree: &UiTree, id: WidgetId) -> Vec<WidgetId> {
        tree.get::<Label>(id)
            .filter(|label| label.text().starts_with("表示していない系列:"))
            .map(|_| id)
            .into_iter()
            .chain(
                tree.children(id)
                    .iter()
                    .flat_map(|child| notes(tree, *child)),
            )
            .collect()
    }
    let mut h = Harness::new(Prefs::default(), None);
    h.size = Size::new(960.0, 640.0);
    h.screen.report.project = Some("~/work/alpha".into());
    for (agent, _, availability) in &mut h.screen.report.per_agent {
        if *agent == Agent::Codex {
            *availability =
                Availability::Missing("no activity for this project in the selected period".into());
        }
    }
    for (_, values) in h
        .screen
        .report
        .days
        .iter_mut()
        .chain(&mut h.screen.report.cumulative)
    {
        values[Agent::Codex.index()] = 0;
    }
    h.screen.rebuild(&mut h.text);
    h.prepare();
    let charts = series(&h.screen.tree, h.screen.stats_host);
    assert_eq!(charts.len(), 2);
    assert!(
        charts
            .iter()
            .all(|chart| chart.len() == 1 && chart[0].0 == Agent::Claude.display())
    );
    assert!(
        h.labels()
            .iter()
            .any(|label| label.contains("表示していない系列: Codex: no activity for this project"))
    );
    let notices = notes(&h.screen.tree, h.screen.stats_host);
    assert_eq!(notices.len(), 2);
    for note in notices {
        let rect = window_rect(&h.screen.tree, note);
        let card = window_rect(&h.screen.tree, h.screen.tree.parent(note).unwrap());
        assert!(
            rect.height > 22.0,
            "a long missing-data explanation must wrap: {rect:?}"
        );
        assert!(rect.x >= card.x && rect.right() <= card.right() + 0.5);
    }

    for (agent, _, availability) in &mut h.screen.report.per_agent {
        if *agent == Agent::Codex {
            *availability = Availability::Full;
        }
    }
    h.screen.rebuild(&mut h.text);
    h.prepare();
    let charts = series(&h.screen.tree, h.screen.stats_host);
    assert!(charts.iter().all(|chart| {
        chart.len() == 2
            && chart.iter().any(|(name, values)| {
                name == Agent::Codex.display() && values.iter().all(|value| *value == 0.0)
            })
    }));
}

#[test]
fn the_notice_line_takes_no_room_until_it_has_something_to_say() {
    let mut h = Harness::new(Prefs::default(), None);
    let notice = h.screen.explorer.notice;
    assert!(h.screen.tree.is_hidden(notice));
    h.click(h.screen.explorer.json);
    assert!(!h.screen.tree.is_hidden(notice));
    h.screen.press('p', &mut h.text);
    assert!(
        h.screen.tree.is_hidden(notice),
        "a new selection clears the notice"
    );
}

#[test]
fn the_slash_that_opens_the_project_search_is_not_typed_into_it() {
    let mut h = Harness::new(Prefs::default(), None);
    // The platform sends the key, then the text it types.
    h.key(Key::Char('/'));
    h.dispatch(Event::Text("/".into()));
    assert!(h.screen.explorer.open);
    assert_eq!(h.screen.tree.focused(), Some(h.screen.explorer.search));
    assert_eq!(h.search_field().text(), "");
    // What is typed next lands in the search.
    h.key(Key::Char('a'));
    h.dispatch(Event::Text("a".into()));
    assert_eq!(h.search_field().text(), "a");
}
