//! End-to-end statistics selections over synthetic logs, including the
//! attribution and calendar boundaries that presentation must not guess.

use std::sync::Arc;

use super::testutil::*;
use super::types::{AgentFilter, Availability, Counts, Period, StatsQuery};
use super::{Index, analyze, report, scan_once};
use crate::model::{Agent, Unix};
use crate::time::{FixedTz, Tz, parse_rfc3339};

fn at(value: &str) -> Unix {
    parse_rfc3339(value).unwrap()
}

fn now() -> Unix {
    at("2026-11-24T12:30:00Z")
}

fn query(period: Period, project: Option<&str>) -> StatsQuery {
    StatsQuery {
        period,
        agent: AgentFilter::All,
        project: project.map(str::to_owned),
    }
}

fn index(tree: &Tree) -> Index {
    let mut indexer = tree.indexer();
    indexer.pass(&mut |_| {});
    indexer.index().clone()
}

fn reply(ts: &str, id: &str, session: &str, project: &str, tokens: u64) -> String {
    serde_json::json!({
        "type": "assistant", "timestamp": ts, "sessionId": session,
        "cwd": project,
        "message": {
            "id": id, "model": "claude-opus-5-5",
            "content": [{"type": "tool_use", "id": format!("tool-{id}"),
                "name": "Skill", "input": {"skill": "coding-review"}}],
            "usage": {"output_tokens": tokens}
        }
    })
    .to_string()
}

#[test]
fn analysis_keeps_every_project_and_legacy_report_keeps_top_fifteen() {
    let tree = Tree::new();
    for i in 0..19 {
        write(
            &tree.claude_file(&format!("-p{i}"), "session.jsonl"),
            &jsonl(&[reply(
                "2026-11-24T10:00:00Z",
                &format!("m{i}"),
                &format!("s{i}"),
                &format!("/project/{i:02}"),
                100 - i,
            )]),
        );
    }
    let ix = index(&tree);
    let old = report(&ix, Period::Days7, AgentFilter::All, now(), &FixedTz(0));
    let analysis = analyze(&ix, &query(Period::Days7, None), now(), &FixedTz(0));
    assert_eq!(old.per_project.len(), 15);
    assert_eq!(old.other_projects, 4);
    assert_eq!(analysis.projects.len(), 19);
    assert_eq!(analysis.report.per_project, analysis.projects);
    assert_eq!(analysis.report.other_projects, 0);
    assert_eq!(old.total, analysis.report.total);
    assert_eq!(old.per_project, analysis.projects[..15]);
    let selected = analyze(
        &ix,
        &query(Period::Days7, Some("/project/18")),
        now(),
        &FixedTz(0),
    );
    assert_eq!(selected.report.total.c.tokens.total(), 82);
    assert_eq!(selected.projects, analysis.projects);
}

#[test]
fn project_selection_applies_to_every_attributable_measure() {
    let tree = Tree::new();
    write(
        &tree.claude_file("-p", "session.jsonl"),
        &jsonl(&[
            reply("2026-11-24T10:00:00Z", "a", "session", "/alpha", 7),
            reply("2026-11-24T10:02:00Z", "b", "session", "/alpha", 11),
            reply("2026-11-24T11:00:00Z", "c", "other", "/beta", 900),
        ]),
    );
    tree.copy_fixture("ctl/2026-11-23.jsonl");
    let ix = index(&tree);
    let a = analyze(
        &ix,
        &query(Period::Days7, Some("/alpha")),
        now(),
        &FixedTz(0),
    );
    let r = &a.report;
    assert_eq!(r.project.as_deref(), Some("/alpha"));
    assert_eq!(r.total.sessions, 1);
    assert_eq!(r.total.c.messages, 2);
    assert_eq!(r.total.c.tool_calls, 2);
    assert_eq!(r.total.c.skills, 2);
    assert_eq!(r.total.c.active_secs, 120);
    assert_eq!(r.total.c.tokens.total(), 18);
    assert_eq!(r.per_model.len(), 1);
    assert_eq!(r.per_model[0].counts.c.tokens.total(), 18);
    assert_eq!(r.days.iter().flat_map(|(_, d)| d).sum::<u64>(), 18);
    assert_eq!(r.cumulative.last().unwrap().1, [18, 0, 0]);
    assert_eq!(r.heatmap.iter().flatten().sum::<u64>(), 2);
    assert_eq!(r.skills.len(), 1);
    assert_eq!(
        (r.skills[0].uses, r.skills[0].sessions, r.skills[0].projects),
        (2, 1, 1)
    );
    assert!(
        r.tools.is_empty(),
        "named tools have no project attribution"
    );
    assert_eq!(
        r.total.workers, 0,
        "journal workers have no project attribution"
    );
    assert_eq!(r.per_project.len(), 1);
    assert_eq!(r.per_project[0].counts, r.total);
    let complete = &a.comparison.unwrap().current;
    assert_eq!(complete.total, r.total);
}

#[test]
fn unknown_project_stays_empty_instead_of_showing_the_overview() {
    let tree = Tree::fixtures();
    let ix = index(&tree);
    for project in ["/not-recorded", "", "claude-opus-5-5"] {
        let a = analyze(
            &ix,
            &query(Period::Days7, Some(project)),
            now(),
            &FixedTz(0),
        );
        assert_eq!(a.report.project.as_deref(), Some(project));
        assert_eq!(a.report.total, Counts::empty());
        assert!(!a.projects.is_empty());
        assert!(a.report.per_project.is_empty());
        assert!(a.report.per_model.is_empty());
        assert!(a.report.skills.is_empty());
        assert!(
            a.report
                .per_agent
                .iter()
                .all(|(_, _, a)| matches!(a, Availability::Missing(_)))
        );
    }
}

#[test]
fn project_availability_preserves_agy_unknown_and_mixed_measurements() {
    let tree = Tree::fixtures();
    let ix = index(&tree);
    let selection = query(Period::Days7, Some("~/work/gamma"));
    let agy = analyze(&ix, &selection, now(), &FixedTz(0));
    assert!(agy.report.per_agent.iter().all(|(agent, _, availability)| {
        if *agent == Agent::Agy {
            *availability == Availability::NoTokens
        } else {
            matches!(availability, Availability::Missing(_))
        }
    }));
    assert!(!agy.report.per_project[0].measured);
    assert!(agy.report.per_project[0].unmeasured);
    assert_eq!(agy.report.total.cost_usd, None);
    write(
        &tree.claude_file("-gamma", "s.jsonl"),
        &jsonl(&[reply(
            "2026-11-24T10:00:00Z",
            "mixed",
            "claude",
            "/home/synthetic/work/gamma",
            4,
        )]),
    );
    let ix = index(&tree);
    let mixed = analyze(&ix, &selection, now(), &FixedTz(0));
    assert!(mixed.report.per_project[0].measured);
    assert!(mixed.report.per_project[0].unmeasured);
    assert_eq!(mixed.report.total.c.tokens.total(), 4);
    let only = StatsQuery {
        agent: AgentFilter::One(Agent::Claude),
        ..selection
    };
    let claude = analyze(&ix, &only, now(), &FixedTz(0));
    assert!(claude.report.per_project[0].measured);
    assert!(!claude.report.per_project[0].unmeasured);
}

#[test]
fn sessions_follow_project_activity_across_files_dates_and_cwd_changes() {
    let tree = Tree::new();
    write(
        &tree.claude_file("-p", "s.jsonl"),
        &jsonl(&[
            reply("2026-11-23T10:00:00Z", "old", "session", "/alpha", 7),
            reply("2026-11-24T10:00:00Z", "new", "session", "/beta", 11),
            reply("2026-11-24T10:10:00Z", "same-hour", "session", "/gamma", 13),
        ]),
    );
    write(
        &tree.claude_file("-p", "s/subagents/agent-one.jsonl"),
        &jsonl(&[reply("2026-11-24T10:05:00Z", "sub", "session", "/beta", 17)]),
    );
    let ix = index(&tree);
    for project in ["/beta", "/gamma"] {
        let a = analyze(
            &ix,
            &query(Period::Today, Some(project)),
            now(),
            &FixedTz(0),
        );
        assert_eq!(a.report.total.sessions, 1, "{project}");
        assert_eq!(a.report.per_project[0].counts.sessions, 1);
    }
    let old = analyze(
        &ix,
        &query(Period::Today, Some("/alpha")),
        now(),
        &FixedTz(0),
    );
    assert_eq!(old.report.total.sessions, 0);
    let all = analyze(&ix, &query(Period::Days7, None), now(), &FixedTz(0));
    assert_eq!(all.report.total.sessions, 1);
    assert_eq!(all.projects.len(), 3);
    assert!(all.projects.iter().all(|p| p.counts.sessions == 1));
    // Query-time work uses the derived project/hour map, never event history.
    let mut bare = ix.clone();
    for entry in bare.files.values_mut() {
        Arc::make_mut(entry).data.activity.clear();
    }
    assert_eq!(
        analyze(
            &bare,
            &query(Period::Days7, Some("/beta")),
            now(),
            &FixedTz(0)
        ),
        analyze(
            &ix,
            &query(Period::Days7, Some("/beta")),
            now(),
            &FixedTz(0)
        )
    );
}

#[test]
fn scoped_codex_children_count_one_root_and_keep_unknown_model_tokens() {
    let tree = Tree::new();
    let root = "00000000-0000-4000-8000-000000000001";
    let child = "00000000-0000-4000-8000-000000000002";
    let grandchild = "00000000-0000-4000-8000-000000000003";
    for (id, parent, project, tokens) in [
        (root, None, "/alpha", 1000),
        (child, Some(root), "/beta", 100),
        (grandchild, Some(child), "/beta", 200),
    ] {
        write(
            &tree.codex_file(&format!("rollout-2026-11-21T09-00-00-{id}.jsonl")),
            &jsonl(&[
                serde_json::json!({"type":"session_meta","timestamp":"2026-11-24T10:00:00Z",
                "payload":{"id":id,"parent_thread_id":parent,"cwd":project}})
                .to_string(),
                serde_json::json!({"type":"token_usage_record","timestamp":"2026-11-24T10:00:05Z",
                "payload":{"response_id":id,"usage":{"output_tokens":tokens}}})
                .to_string(),
            ]),
        );
    }
    let a = analyze(
        &index(&tree),
        &query(Period::Today, Some("/beta")),
        now(),
        &FixedTz(0),
    );
    assert_eq!(a.report.total.sessions, 1);
    assert_eq!(a.report.total.c.tokens.total(), 300);
    assert_eq!(a.report.total.unpriced_tokens, 300);
    assert_eq!(a.report.per_model.len(), 1);
    assert_eq!(a.report.per_model[0].model, "(unknown)");
    assert_eq!(a.report.per_model[0].counts.c.tokens.total(), 300);
}

#[test]
fn agy_session_without_events_is_still_scoped_to_its_recorded_project() {
    let tree = Tree::new();
    write(
        &tree.agy_history(),
        &jsonl(&[
            serde_json::json!({"timestamp":at("2026-11-24T10:00:00Z")*1000,
            "workspace":"/only-slash", "conversationId":"synthetic", "type":"slash_command"})
            .to_string(),
        ]),
    );
    let a = analyze(
        &index(&tree),
        &query(Period::Today, Some("/only-slash")),
        now(),
        &FixedTz(0),
    );
    assert_eq!(a.report.total.sessions, 1);
    assert_eq!(a.report.total.c.turns, 0);
    assert!(!a.report.per_project[0].measured);
    assert!(a.report.per_project[0].unmeasured);
}

#[test]
fn comparison_omits_the_live_hour_on_both_sides() {
    let tree = Tree::new();
    let log = tree.claude_file("-p", "s.jsonl");
    write(
        &log,
        &jsonl(&[
            reply("2026-11-23T11:15:00Z", "prev-done", "s", "/alpha", 7),
            reply("2026-11-23T12:15:00Z", "prev-part", "s", "/alpha", 700),
            reply("2026-11-24T11:15:00Z", "done", "s", "/alpha", 10),
            reply("2026-11-24T12:15:00Z", "live", "s", "/alpha", 1000),
        ]),
    );
    let a = analyze(
        &index(&tree),
        &query(Period::Today, Some("/alpha")),
        now(),
        &FixedTz(0),
    );
    assert_eq!(a.report.total.c.tokens.total(), 1010);
    let c = a.comparison.unwrap();
    assert_eq!(c.current.total.c.tokens.total(), 10);
    assert_eq!(c.previous.total.c.tokens.total(), 7);
    assert_eq!(
        c.current.range,
        (at("2026-11-24T00:00:00Z"), at("2026-11-24T11:59:59Z"))
    );
    assert_eq!(
        c.previous.range,
        (at("2026-11-23T00:00:00Z"), at("2026-11-23T11:59:59Z"))
    );
}

#[test]
fn clean_project_comparisons_distinguish_new_activity_and_a_measured_decline_to_zero() {
    for (ts, current_tokens, previous_tokens) in [
        ("2026-11-24T11:00:00Z", 7, 0),
        ("2026-11-23T11:00:00Z", 0, 7),
    ] {
        let tree = Tree::new();
        write(
            &tree.claude_file("-p", "s.jsonl"),
            &jsonl(&[reply(ts, "message", "session", "/alpha", 7)]),
        );
        let a = analyze(
            &index(&tree),
            &query(Period::Today, Some("/alpha")),
            now(),
            &FixedTz(0),
        );
        // The ordinary empty view keeps its lack of selected activity clear.
        if current_tokens == 0 {
            assert!(
                a.report
                    .per_agent
                    .iter()
                    .all(|(_, _, a)| matches!(a, Availability::Missing(_)))
            );
        }
        let c = a.comparison.unwrap();
        assert_eq!(c.current.total.c.tokens.total(), current_tokens);
        assert_eq!(c.previous.total.c.tokens.total(), previous_tokens);
        for report in [&c.current, &c.previous] {
            assert_eq!(report.per_agent[0].2, Availability::Full);
            assert!(report.total.cost_usd.is_some());
            assert!(
                report.per_agent[1..]
                    .iter()
                    .all(|(_, _, a)| matches!(a, Availability::Missing(_)))
            );
        }
        let empty = if current_tokens == 0 {
            &c.current
        } else {
            &c.previous
        };
        assert_eq!(empty.total.cost_usd, Some(0.0));
        assert_eq!(empty.total.sessions, 0);
    }
}

#[test]
fn zero_baseline_never_makes_agy_tokens_known_or_fills_a_damaged_index() {
    let tree = Tree::new();
    write(
        &tree.agy_history(),
        &jsonl(&[
            serde_json::json!({"timestamp":at("2026-11-24T10:00:00Z")*1000,
            "workspace":"/agy", "conversationId":"synthetic"})
            .to_string(),
        ]),
    );
    let agy = analyze(
        &index(&tree),
        &query(Period::Today, Some("/agy")),
        now(),
        &FixedTz(0),
    );
    let c = agy.comparison.unwrap();
    for report in [&c.current, &c.previous] {
        assert_eq!(
            report.per_agent[Agent::Agy.index()].2,
            Availability::NoTokens
        );
        assert!(
            !report
                .per_agent
                .iter()
                .any(|(_, _, a)| *a == Availability::Full)
        );
        assert_eq!(report.total.cost_usd, None);
    }
    write(
        &tree.claude_file("-p", "s.jsonl"),
        &jsonl(&[reply("2026-11-24T10:00:00Z", "m", "s", "/alpha", 7)]),
    );
    let clean = index(&tree);
    for scenario in 0..4 {
        let mut ix = clean.clone();
        match scenario {
            0 => ix.coverage.running = true,
            1 => ix.coverage.files_done = 0,
            2 => ix.coverage.lines_bad = 1,
            _ => ix.coverage.lines_skipped = 1,
        }
        let a = analyze(
            &ix,
            &query(Period::Today, Some("/alpha")),
            now(),
            &FixedTz(0),
        );
        let c = a.comparison.unwrap();
        assert_eq!(c.current.per_agent[0].2, Availability::Full);
        assert!(
            matches!(c.previous.per_agent[0].2, Availability::Missing(_)),
            "scenario {scenario}"
        );
        assert_eq!(c.previous.total.cost_usd, None);
    }
}

#[test]
fn comparisons_shift_the_same_local_calendar_span_and_skip_empty_spans() {
    let ix = Index::default();
    let tz = FixedTz(9 * 3600);
    for (period, current, previous, previous_end) in [
        (
            Period::Today,
            "2026-11-24T00:00:00+09:00",
            "2026-11-23T00:00:00+09:00",
            "2026-11-23T20:59:59+09:00",
        ),
        (
            Period::Days7,
            "2026-11-18T00:00:00+09:00",
            "2026-11-11T00:00:00+09:00",
            "2026-11-17T20:59:59+09:00",
        ),
        (
            Period::Days30,
            "2026-10-26T00:00:00+09:00",
            "2026-09-26T00:00:00+09:00",
            "2026-10-25T20:59:59+09:00",
        ),
    ] {
        let c = analyze(&ix, &query(period, None), now(), &tz)
            .comparison
            .unwrap();
        assert_eq!(
            c.current.range,
            (at(current), at("2026-11-24T20:59:59+09:00"))
        );
        assert_eq!(c.previous.range, (at(previous), at(previous_end)));
    }
    assert!(
        analyze(&ix, &query(Period::All, None), now(), &tz)
            .comparison
            .is_none()
    );
    assert!(
        analyze(
            &ix,
            &query(Period::Today, None),
            at("2026-11-24T00:30:00+09:00"),
            &tz
        )
        .comparison
        .is_none()
    );
    assert!(
        analyze(
            &ix,
            &query(Period::Today, None),
            at("2026-11-24T01:00:00+09:00"),
            &tz
        )
        .comparison
        .is_some()
    );
}

#[test]
fn half_hour_timezone_keeps_documented_hour_overlap_and_complete_cutoff() {
    let tree = Tree::new();
    write(
        &tree.claude_file("-p", "s.jsonl"),
        &jsonl(&[
            // The 18:00 UTC bucket overlaps local midnight (18:30 UTC). Its
            // complete bucket is retained, as in the original overview contract.
            reply("2026-11-23T18:10:00Z", "overlap", "s", "/alpha", 7),
            reply("2026-11-24T01:15:00Z", "live", "s", "/alpha", 100),
        ]),
    );
    let tz = FixedTz(5 * 3600 + 1800);
    let a = analyze(
        &index(&tree),
        &query(Period::Today, None),
        at("2026-11-24T01:45:00Z"),
        &tz,
    );
    assert_eq!(a.report.total.c.tokens.total(), 107);
    let c = a.comparison.unwrap();
    assert_eq!(
        c.current.range,
        (at("2026-11-23T18:30:00Z"), at("2026-11-24T00:59:59Z"))
    );
    assert_eq!(c.current.total.c.tokens.total(), 7);
    assert_eq!(
        c.previous.range,
        (at("2026-11-22T18:30:00Z"), at("2026-11-23T00:59:59Z"))
    );
}

#[test]
fn comparison_resolves_calendar_days_across_dst_and_repeated_hours() {
    struct FallBack;
    impl Tz for FallBack {
        fn offset_secs(&self, ts: Unix) -> i32 {
            if ts < at("2026-11-01T06:00:00Z") {
                -4 * 3600
            } else {
                -5 * 3600
            }
        }
    }
    let ix = Index::default();
    let c = analyze(
        &ix,
        &query(Period::Today, None),
        at("2026-11-02T12:30:00Z"),
        &FallBack,
    )
    .comparison
    .unwrap();
    assert_eq!(
        c.current.range,
        (at("2026-11-02T05:00:00Z"), at("2026-11-02T11:59:59Z"))
    );
    assert_eq!(
        c.previous.range,
        (at("2026-11-01T04:00:00Z"), at("2026-11-01T11:59:59Z"))
    );
    // 01:00 on the previous day occurs twice; use its first occurrence.
    let repeated = analyze(
        &ix,
        &query(Period::Today, None),
        at("2026-11-02T06:30:00Z"),
        &FallBack,
    )
    .comparison
    .unwrap();
    assert_eq!(repeated.previous.range.1, at("2026-11-01T04:59:59Z"));

    struct SpringForward;
    impl Tz for SpringForward {
        fn offset_secs(&self, ts: Unix) -> i32 {
            if ts < at("2026-03-08T07:00:00Z") {
                -5 * 3600
            } else {
                -4 * 3600
            }
        }
    }
    // 02:00 on the previous day does not exist; stop at the clock jump.
    let skipped = analyze(
        &ix,
        &query(Period::Today, None),
        at("2026-03-09T06:30:00Z"),
        &SpringForward,
    )
    .comparison
    .unwrap();
    assert_eq!(
        skipped.previous.range,
        (at("2026-03-08T05:00:00Z"), at("2026-03-08T06:59:59Z"))
    );
}

#[test]
fn one_shot_scan_reads_sources_without_mutating_them_and_reuses_its_cache() {
    let tree = Tree::fixtures();
    let before = snapshot_tree(&tree.root);
    let first = scan_once(tree.roots());
    assert!(!first.coverage().running);
    assert_eq!(first.coverage().files_done, first.coverage().files_total);
    let a = analyze(&first, &query(Period::Days30, None), now(), &FixedTz(0));
    assert_eq!(
        a.report.total.c.tokens.total(),
        CLAUDE_FIXTURE_TOKENS + CODEX_FIXTURE_TOKENS
    );
    let second = scan_once(tree.roots());
    assert_eq!(
        analyze(&second, &query(Period::Days30, None), now(), &FixedTz(0)),
        a
    );
    let project = a.projects.first().unwrap().key.as_str();
    let selected = query(Period::Days30, Some(project));
    assert_eq!(
        analyze(&first, &selected, now(), &FixedTz(0)),
        analyze(&second, &selected, now(), &FixedTz(0)),
        "project session maps and comparisons are derived identically from the saved index"
    );
    let after = snapshot_tree(&tree.root);
    let own = tree.own.strip_prefix(&tree.root).unwrap();
    for (path, state) in &after {
        if !path.starts_with(own) {
            assert_eq!(before.get(path), Some(state), "{}", path.display());
        }
    }
}
