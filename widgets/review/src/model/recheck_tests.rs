use super::*;
use std::path::Path;

use serde_json::{Value, json};

use crate::engine::{Config, Engine, Input, Setup};
use crate::model::{brief, export, reduce, validate};
use crate::testkit::{self, Rig, blind, p};

fn previous() -> Session {
    let mut rig = Rig::new(1);
    rig.deliver();
    rig.reply(
        "claude",
        &blind(&[("1", "src/store.rs", 128, "high", "correctness")]),
    );
    rig.reply("codex", &blind(&[]));
    rig.reply("agy", &blind(&[]));
    rig.lead(&json!({
        "summary": "The write can lose data.",
        "ops": [add_finding()],
        "verdict": {"decision": "request_changes", "rationale": "Protect the log.", "must_fix": ["F1"]}
    }).to_string());
    assert!(rig.engine.session().closed);
    rig.engine.session().clone()
}

fn add_finding() -> Value {
    json!({
        "op":"add", "id":"F1", "from":["claude/1"],
        "claim":"A partial append loses data", "location":{"path":"src/store.rs", "line":128},
        "severity":"high", "category":"correctness", "confidence":"high",
        "status":"agreed", "rationale":"The write is not atomic.", "fix":"Write atomically."
    })
}

fn start(baseline: Recheck, max_rounds: u32) -> Rig {
    let panel = testkit::panel();
    let (engine, out) = Engine::create_in_with_recheck(
        SessionId::new("rev-2"),
        Setup {
            request: "Review the updated implementation.",
            target: testkit::target(),
            manifest: testkit::manifest(),
            workdir: None,
            max_rounds,
            round_cap: 10,
            lead: testkit::panel()[0].agent.clone(),
            panel: &panel,
        },
        Path::new("/data/reviews/rev-2"),
        Config::default(),
        20,
        None,
        Some(baseline),
    )
    .unwrap();
    let mut rig = Rig {
        engine,
        log: out.batches,
        now: 30,
    };
    rig.feed(Input::Start { now: 30 });
    rig
}

fn prepared(max_rounds: u32) -> Rig {
    let mut rig = start(Recheck::from_session(&previous()), max_rounds);
    rig.deliver();
    for part in ["claude", "codex", "agy"] {
        rig.reply(part, &blind(&[]));
    }
    rig
}

fn assessment(outcome: &str) -> Value {
    json!({
        "previous_id":"rev-1/F1", "outcome":outcome,
        "rationale":"The current snapshot was inspected.", "evidence":[], "current_findings":[]
    })
}

fn resolved() -> Value {
    let mut value = assessment("resolved");
    value["evidence"] = json!([{
        "location":{"path":"src/store.rs", "line":128, "end_line":134},
        "note":"The replacement is committed only after the whole write succeeds."
    }]);
    value
}

fn final_reply(rechecks: Vec<Value>) -> Value {
    json!({
        "summary":"The updated snapshot was checked.", "rechecks":rechecks,
        "verdict":{"decision":"approve", "rationale":"The previous must-fix was verified.", "must_fix":[]}
    })
}

fn problems(value: &Value, session: &Session) -> String {
    validate::parse_lead(&value.to_string(), session, 1)
        .unwrap_err()
        .to_string()
}

#[test]
fn a_baseline_is_owned_scoped_and_survives_creation_replay_without_the_old_log() {
    let mut old = previous();
    let baseline = Recheck::from_session(&old);
    assert_eq!(baseline.findings[0].id, "rev-1/F1");
    assert_eq!(
        baseline.findings[0].source_version,
        snapshot_version(&old.manifest)
    );
    assert!(baseline.findings[0].must_fix);
    old.findings[0].claim = "changed after capture".into();
    old.manifest.files.clear();
    let rig = start(baseline.clone(), 1);
    let replayed = reduce::replay(&rig.log).unwrap();
    assert_eq!(replayed.recheck.as_ref(), Some(&baseline));
    assert_ne!(baseline.findings[0].claim, old.findings[0].claim);
    assert!(!baseline.manifest.files.is_empty());
    let stored = serde_json::to_string(&replayed).unwrap();
    assert_eq!(serde_json::from_str::<Session>(&stored).unwrap(), replayed);
}

#[test]
fn snapshot_versions_distinguish_worktree_content_without_changing_head() {
    let mut manifest = testkit::manifest();
    let initial = snapshot_version(&manifest);
    assert!(initial.starts_with("2222222222@1-"));
    manifest.files.reverse();
    assert_eq!(
        snapshot_version(&manifest),
        initial,
        "file enumeration order is not a new version"
    );
    manifest.files[0].digest += 1;
    assert_ne!(
        snapshot_version(&manifest),
        initial,
        "unchanged HEAD can hold different working tree bytes"
    );
    let file_change = snapshot_version(&manifest);
    manifest.diff_digest = Some(100);
    assert_ne!(snapshot_version(&manifest), file_change);
    let diff_change = snapshot_version(&manifest);
    manifest.captured_at += 1;
    assert_ne!(
        snapshot_version(&manifest),
        diff_change,
        "a later capture has its own identity"
    );
    let mut legacy = serde_json::to_value(Recheck::from_session(&previous())).unwrap();
    legacy["findings"][0]
        .as_object_mut()
        .unwrap()
        .remove("source_version");
    assert!(
        serde_json::from_value::<Recheck>(legacy).unwrap().findings[0]
            .source_version
            .is_empty()
    );
}

#[test]
fn old_events_and_lead_replies_keep_their_shape_without_recheck_fields() {
    let rig = Rig::new(1);
    let encoded = serde_json::to_string(&rig.log).unwrap();
    assert!(!encoded.contains("recheck"));
    assert_eq!(reduce::replay(&rig.log).unwrap().recheck, None);
    let old = previous();
    let output = old.current_round().unwrap().outcome.as_ref().unwrap();
    let encoded = serde_json::to_string(output).unwrap();
    assert!(!encoded.contains("rechecks"));
    assert_eq!(
        serde_json::from_str::<super::super::types::LeadOutput>(&encoded).unwrap(),
        *output
    );
    let mut snapshot = serde_json::to_value(old).unwrap();
    snapshot.as_object_mut().unwrap().remove("recheck");
    assert_eq!(
        serde_json::from_value::<Session>(snapshot).unwrap().recheck,
        None
    );
}

#[test]
fn the_store_reloads_baseline_and_assessments_without_the_parent_session_directory() {
    let mut rig = prepared(1);
    rig.lead(&final_reply(vec![resolved()]).to_string());
    let root = std::env::temp_dir().join(format!("noa-review-recheck-{}", std::process::id()));
    let dir = root.join("rev-2");
    std::fs::create_dir_all(&dir).unwrap();
    assert!(!root.join("rev-1").exists());
    let mut store = crate::store::Store::create(&dir, &rig.log[0]).unwrap();
    store.append_all(&rig.log[1..]).unwrap();
    drop(store);
    let (store, reloaded) = crate::store::Store::open(&dir).unwrap();
    assert_eq!(&reloaded, rig.engine.session());
    assert_eq!(compare(&reloaded).unwrap().count(Outcome::Resolved), 1);
    assert!(export::report_markdown(&reloaded).contains("rev-1/F1 [解消確認]"));
    drop(store);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn blind_reviewers_see_no_previous_findings_but_the_lead_and_cross_round_do() {
    let rig = prepared(2);
    let session = rig.engine.session();
    let path = Path::new("/data/reviews/rev-2");
    let blind = brief::reviewer_brief(session, &p("claude"), 1, path, path);
    assert!(!blind.body.contains("rev-1/F1"));
    assert!(!blind.body.contains("A partial append loses data"));
    let lead = brief::lead_brief(session, 1, path, path);
    assert!(lead.body.contains("rev-1/F1"));
    assert!(lead.body.contains("\"rechecks\""));
    assert!(lead.body.contains("Previous evidence:"));
    let cross = brief::reviewer_brief(session, &p("claude"), 2, path, path);
    assert!(cross.body.contains("rev-1/F1"));
    assert!(cross.body.contains("Only the lead writes rechecks"));
}

#[test]
fn a_verdict_requires_every_previous_id_exactly_once() {
    let rig = prepared(1);
    let session = rig.engine.session();
    assert!(problems(&final_reply(vec![]), session).contains("rechecks: missing rev-1/F1"));
    assert!(
        problems(&final_reply(vec![resolved(), resolved()]), session)
            .contains("duplicate previous finding")
    );
    let mut unknown = resolved();
    unknown["previous_id"] = json!("rev-1/F99");
    let error = problems(&final_reply(vec![unknown]), session);
    assert!(error.contains("unknown previous finding"));
    assert!(error.contains("missing rev-1/F1"));
    let mut empty = resolved();
    empty["rationale"] = json!("  \n ");
    assert!(problems(&final_reply(vec![empty]), session).contains("rationale is empty"));
    let mut field = resolved();
    field["evidence"][0]["location"]["unexpected"] = json!(true);
    assert!(problems(&final_reply(vec![field]), session).contains("unknown field"));
}

#[test]
fn resolved_requires_specific_evidence_in_the_current_snapshot() {
    let rig = prepared(1);
    let session = rig.engine.session();
    assert!(
        problems(&final_reply(vec![assessment("resolved")]), session)
            .contains("resolved requires evidence")
    );
    for (field, value, expected) in [
        ("path", json!("assets/logo.png"), "not a captured file"),
        ("path", json!("../outside.rs"), "must be relative"),
        ("line", json!(201), "past the end"),
        ("line", json!(0), "must be 1 or more"),
    ] {
        let mut item = resolved();
        item["evidence"][0]["location"][field] = value;
        assert!(
            problems(&final_reply(vec![item]), session).contains(expected),
            "{field}"
        );
    }
    let mut empty_note = resolved();
    empty_note["evidence"][0]["note"] = json!(" \n");
    assert!(problems(&final_reply(vec![empty_note]), session).contains("note is empty"));
    let mut no_line = resolved();
    no_line["evidence"][0]["location"] = json!({"path":"src/store.rs"});
    assert!(problems(&final_reply(vec![no_line]), session).contains("line is required"));
}

#[test]
fn narrowing_the_target_cannot_turn_missing_files_into_resolved_findings() {
    let rig = prepared(1);
    let mut session = rig.engine.session().clone();
    session
        .manifest
        .files
        .retain(|file| file.path != "src/store.rs");
    let mut item = resolved();
    item["evidence"][0]["location"] = json!({"path":"src/engine.rs", "line":10});
    assert!(problems(&final_reply(vec![item]), &session).contains("previous location is outside"));
    let mut different = rig.engine.session().clone();
    different.manifest.repo = Some("/another/repo".into());
    assert!(
        problems(&final_reply(vec![resolved()]), &different)
            .contains("original target is different")
    );
    let mut unrelated = resolved();
    unrelated["evidence"][0]["location"] = json!({"path":"src/engine.rs", "line":10});
    assert!(
        problems(&final_reply(vec![unrelated]), rig.engine.session())
            .contains("must cite the previous file")
    );
}

#[test]
fn a_captured_rename_or_deletion_can_supply_fix_evidence() {
    let rig = prepared(1);
    let mut session = rig.engine.session().clone();
    session.manifest.files[0].path = "src/new-store.rs".into();
    session.manifest.files[0].status = FileStatus::Renamed {
        from: "src/store.rs".into(),
    };
    let mut item = resolved();
    item["evidence"][0]["location"]["path"] = json!("src/new-store.rs");
    assert!(validate::parse_lead(&final_reply(vec![item]).to_string(), &session, 1).is_ok());
    session.manifest.files[0].path = "src/store.rs".into();
    session.manifest.files[0].status = FileStatus::Deleted;
    session.manifest.files[0].lines = 0;
    let mut item = resolved();
    item["evidence"][0]["location"] = json!({"path":"src/store.rs"});
    assert!(validate::parse_lead(&final_reply(vec![item]).to_string(), &session, 1).is_ok());
}

#[test]
fn unverified_and_out_of_scope_never_approve_a_previous_must_fix() {
    let rig = prepared(1);
    for outcome in ["unverified", "out_of_scope"] {
        let item = assessment(outcome);
        assert!(
            problems(&final_reply(vec![item.clone()]), rig.engine.session())
                .contains("approve requires previous must_fix")
        );
        let mut reply = final_reply(vec![item]);
        reply["verdict"]["decision"] = json!("reject");
        assert!(validate::parse_lead(&reply.to_string(), rig.engine.session(), 1).is_ok());
    }
}

#[test]
fn persists_must_link_current_findings_and_carry_mandatory_fixes_into_the_verdict() {
    let mut rig = start(Recheck::from_session(&previous()), 1);
    rig.deliver();
    rig.reply(
        "claude",
        &blind(&[("1", "src/store.rs", 128, "high", "correctness")]),
    );
    rig.reply("codex", &blind(&[]));
    rig.reply("agy", &blind(&[]));
    let mut item = assessment("persists");
    item["current_findings"] = json!(["F1"]);
    let mut reply = final_reply(vec![item]);
    reply["ops"] = json!([add_finding()]);
    reply["verdict"]["decision"] = json!("request_changes");
    reply["verdict"]["must_fix"] = json!(["F1"]);
    assert!(validate::parse_lead(&reply.to_string(), rig.engine.session(), 1).is_ok());
    let mut missing = reply.clone();
    missing["rechecks"][0]["current_findings"] = json!([]);
    assert!(
        problems(&missing, rig.engine.session())
            .contains("persists requires a live current finding")
    );
    let mut unknown = reply.clone();
    unknown["rechecks"][0]["current_findings"] = json!(["F99"]);
    assert!(problems(&unknown, rig.engine.session()).contains("F99 is not a live current finding"));
    let mut approve = reply.clone();
    approve["verdict"]["decision"] = json!("approve");
    approve["verdict"]["must_fix"] = json!([]);
    assert!(
        problems(&approve, rig.engine.session()).contains("approve requires previous must_fix")
    );
    assert!(
        problems(&approve, rig.engine.session())
            .contains("include F1, which carries previous must_fix")
    );
    let mut uncertain = reply.clone();
    uncertain["verdict"]["decision"] = json!("approve_with_fixes");
    uncertain["rechecks"][0] = assessment("unverified");
    assert!(
        problems(&uncertain, rig.engine.session())
            .contains("approve_with_fixes cannot leave previous must_fix")
    );
    rig.lead(&reply.to_string());
    let comparison = compare(rig.engine.session()).unwrap();
    assert_eq!(comparison.count(Outcome::Persists), 1);
    assert!(comparison.unlinked_findings.is_empty());
    let next = Recheck::from_session(rig.engine.session());
    assert_eq!(next.findings.len(), 1);
    assert_eq!(next.findings[0].id, "rev-2/F1");
    assert!(next.findings[0].must_fix);
}

#[test]
fn resolving_then_extending_requires_fresh_assessments_and_keeps_the_baseline_on_resume() {
    let mut rig = prepared(1);
    rig.lead(&final_reply(vec![resolved()]).to_string());
    assert!(rig.engine.session().closed);
    assert_eq!(
        compare(rig.engine.session())
            .unwrap()
            .count(Outcome::Resolved),
        1
    );
    let report = export::report_markdown(rig.engine.session());
    assert!(report.contains("## 前回指摘の確認"));
    assert!(report.contains("rev-1/F1 [解消確認]"));
    assert!(report.contains("src/store.rs:128"));
    let mut between = rig.engine.session().clone();
    reduce::apply(
        &mut between,
        &[reduce::Event::RoundsExtended {
            max_rounds: 2,
            at: 500,
        }],
    )
    .unwrap();
    assert_eq!(compare(&between).unwrap().count(Outcome::Resolved), 0);
    assert_eq!(compare(&between).unwrap().round, None);
    rig.feed(Input::UserExtend { by: 1, at: 500 });
    let session = reduce::replay(&rig.log).unwrap();
    let resumed = Engine::resume(
        session.clone(),
        Path::new("/data/reviews/rev-2"),
        Config::default(),
    );
    assert_eq!(resumed.session().recheck, session.recheck);
    assert_eq!(
        compare(resumed.session()).unwrap().count(Outcome::Resolved),
        0
    );
    assert!(export::report_markdown(resumed.session()).contains("今回のラウンドで未回答"));
}

#[test]
fn unresolved_ancestors_survive_repeated_review_without_colliding_with_current_ids() {
    let mut rig = prepared(1);
    let mut reply = final_reply(vec![assessment("unverified")]);
    reply["verdict"]["decision"] = json!("reject");
    rig.lead(&reply.to_string());
    let mut session = rig.engine.session().clone();
    let old = previous();
    session.findings.push(old.findings[0].clone());
    session.manifest.captured_at += 100;
    session.manifest.files[0].digest += 1;
    let next = Recheck::from_session(&session);
    assert_eq!(next.findings.len(), 2);
    assert!(next.finding("rev-1/F1").unwrap().must_fix);
    assert!(next.finding("rev-2/F1").is_some());
    assert_eq!(
        next.finding("rev-1/F1").unwrap().source_version,
        snapshot_version(&old.manifest)
    );
    assert_eq!(
        next.finding("rev-2/F1").unwrap().source_version,
        snapshot_version(&session.manifest)
    );
    assert_ne!(
        next.finding("rev-1/F1").unwrap().source_version,
        next.finding("rev-2/F1").unwrap().source_version
    );
    next.check(&SessionId::new("rev-3")).unwrap();
    session.id = SessionId::new("rev-3");
    session.recheck = Some(next);
    session.findings.clear();
    let third = Recheck::from_session(&session);
    assert_eq!(
        third.finding("rev-1/F1").unwrap().source_version,
        snapshot_version(&old.manifest)
    );
    assert!(export::report_markdown(&session).contains(&format!(
        "指摘の出典版: `{}`",
        snapshot_version(&old.manifest)
    )));
    let mut resolved_rig = prepared(1);
    resolved_rig.lead(&final_reply(vec![resolved()]).to_string());
    assert!(
        Recheck::from_session(resolved_rig.engine.session())
            .findings
            .is_empty()
    );
}

#[test]
fn replay_rejects_assessments_that_external_input_would_reject() {
    let rig = prepared(1);
    let reply = final_reply(vec![resolved()]);
    let mut output = validate::parse_lead(&reply.to_string(), rig.engine.session(), 1).unwrap();
    output.rechecks[0].evidence.clear();
    let mut session = rig.engine.session().clone();
    let err = reduce::apply(
        &mut session,
        &[reduce::Event::LeadAccepted { round: 1, output }],
    )
    .unwrap_err();
    assert!(err.to_string().contains("resolved requires evidence"));
}
