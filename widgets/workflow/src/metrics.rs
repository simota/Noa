use std::path::{Path, PathBuf};

use serde::{Deserialize, Deserializer, Serialize};

use crate::adapters::fs;
use crate::model::{Millis, NodeKind, NodeState, Run, RunEvent, RunState};
use crate::service::PROTOCOL_VERSION;

const MAX_RUN_BYTES: u64 = 32 * 1024 * 1024;
const MAX_BASELINE_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Skipped {
    pub path: PathBuf,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Report {
    pub runs: Vec<RunMetrics>,
    pub tasks: Vec<TaskMetrics>,
    pub summary: Summary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunMetrics {
    pub run_id: String,
    pub state: RunState,
    #[serde(deserialize_with = "required_nullable")]
    pub task_key: Option<String>,
    pub started_at: Millis,
    #[serde(deserialize_with = "required_nullable")]
    pub lead_time_ms: Option<u64>,
    pub rework_count: u32,
    #[serde(deserialize_with = "required_nullable")]
    pub first_pass_yield: Option<bool>,
    pub approval_waits: Vec<ApprovalWait>,
    pub approval_pending: Vec<ApprovalPending>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalWait {
    pub node_id: String,
    pub waiting_at: Millis,
    pub decided_at: Millis,
    pub decision: String,
    pub wait_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalPending {
    pub node_id: String,
    pub since: Millis,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskMetrics {
    #[serde(deserialize_with = "required_nullable")]
    pub task_key: Option<String>,
    pub run_ids: Vec<String>,
    #[serde(deserialize_with = "required_nullable")]
    pub lead_time_ms: Option<u64>,
    pub rework_count: u32,
    #[serde(deserialize_with = "required_nullable")]
    pub first_pass_yield: Option<bool>,
    pub approval_wait_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Summary {
    pub run_count: usize,
    #[serde(deserialize_with = "required_nullable")]
    pub first_pass_yield_rate: Option<f64>,
    #[serde(deserialize_with = "required_nullable")]
    pub median_lead_time_ms: Option<u64>,
    pub rework_count: u32,
    #[serde(deserialize_with = "required_nullable")]
    pub median_approval_wait_ms: Option<u64>,
}

fn required_nullable<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::deserialize(deserializer)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BaselineReport {
    protocol_version: u64,
    #[serde(rename = "runs")]
    _runs: Vec<RunMetrics>,
    #[serde(rename = "tasks")]
    _tasks: Vec<TaskMetrics>,
    summary: Summary,
    #[serde(rename = "skipped")]
    _skipped: Vec<Skipped>,
}

pub fn load_baseline(path: &Path) -> Result<Summary, String> {
    let bytes = fs::read(path, MAX_BASELINE_BYTES)
        .map_err(|error| format!("比較元は32 MiB以内の通常ファイルである必要があります: {error}"))?
        .ok_or("比較元ファイルが見つかりません")?;
    let baseline: BaselineReport = serde_json::from_slice(&bytes)
        .map_err(|error| format!("比較元のJSONが不正です: {error}"))?;
    if baseline.protocol_version != u64::from(PROTOCOL_VERSION) {
        return Err(format!(
            "比較元のprotocol_versionは{PROTOCOL_VERSION}が必要です: {}",
            baseline.protocol_version
        ));
    }
    if baseline
        .summary
        .first_pass_yield_rate
        .is_some_and(|rate| !(0.0..=1.0).contains(&rate))
    {
        return Err("比較元のfirst_pass_yield_rateは0から1の範囲が必要です".into());
    }
    Ok(baseline.summary)
}

#[derive(Debug, PartialEq, Serialize)]
pub struct Comparison {
    pub baseline: Summary,
    pub deltas: SummaryDeltas,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct SummaryDeltas {
    pub run_count: i128,
    pub first_pass_yield_rate: Option<f64>,
    pub median_lead_time_ms: Option<i128>,
    pub rework_count: i64,
    pub median_approval_wait_ms: Option<i128>,
}

impl Comparison {
    pub fn new(current: &Summary, baseline: Summary) -> Self {
        let time_delta = |after: Option<u64>, before: Option<u64>| {
            after
                .zip(before)
                .map(|(after, before)| i128::from(after) - i128::from(before))
        };
        let deltas = SummaryDeltas {
            run_count: current.run_count as i128 - baseline.run_count as i128,
            first_pass_yield_rate: current
                .first_pass_yield_rate
                .zip(baseline.first_pass_yield_rate)
                .map(|(after, before)| after - before),
            median_lead_time_ms: time_delta(
                current.median_lead_time_ms,
                baseline.median_lead_time_ms,
            ),
            rework_count: i64::from(current.rework_count) - i64::from(baseline.rework_count),
            median_approval_wait_ms: time_delta(
                current.median_approval_wait_ms,
                baseline.median_approval_wait_ms,
            ),
        };
        Self { baseline, deltas }
    }
}

pub fn load(root: &Path, repository: &Path) -> (Vec<Run>, Vec<Skipped>) {
    let runs = root.join("runs");
    let mut skipped = Vec::new();
    match std::fs::symlink_metadata(&runs) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => {
            skipped.push(Skipped {
                path: runs,
                reason: "実行の保存先が通常のディレクトリではありません".into(),
            });
            return (Vec::new(), skipped);
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return (Vec::new(), skipped);
        }
        Err(error) => {
            skipped.push(Skipped {
                path: runs,
                reason: error.to_string(),
            });
            return (Vec::new(), skipped);
        }
    }
    let entries = match std::fs::read_dir(&runs) {
        Ok(entries) => entries,
        Err(error) => {
            skipped.push(Skipped {
                path: runs,
                reason: error.to_string(),
            });
            return (Vec::new(), skipped);
        }
    };
    let mut paths = Vec::new();
    for entry in entries {
        match entry {
            Ok(entry) => paths.push(entry.path()),
            Err(error) => skipped.push(Skipped {
                path: runs.clone(),
                reason: error.to_string(),
            }),
        }
    }
    paths.sort();
    let mut loaded = Vec::new();
    for directory in paths {
        let path = directory.join("run.json");
        match read(&directory, &path, repository) {
            Ok(run) => loaded.push(run),
            Err(reason) => skipped.push(Skipped { path, reason }),
        }
    }
    loaded.sort_by(|a, b| (a.started_at, &a.id).cmp(&(b.started_at, &b.id)));
    (loaded, skipped)
}

fn read(directory: &Path, path: &Path, repository: &Path) -> Result<Run, String> {
    let id = directory
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|id| crate::model::valid_id(id))
        .ok_or("実行IDが不正です")?;
    let bytes = fs::read(path, MAX_RUN_BYTES)?.ok_or("run.jsonがありません")?;
    let run: Run = serde_json::from_slice(&bytes).map_err(|e| format!("実行を読めません: {e}"))?;
    if run.repository != repository || run.id != id {
        return Err("実行とリポジトリが一致しません".into());
    }
    crate::engine::validate_run(&run).map_err(|e| e.to_string())?;
    Ok(run)
}

pub fn compute(runs: &[Run]) -> Report {
    let mut ordered: Vec<&Run> = runs.iter().collect();
    ordered.sort_by(|a, b| (a.started_at, &a.id).cmp(&(b.started_at, &b.id)));
    let measured: Vec<(&Run, RunMetrics)> =
        ordered.iter().map(|run| (*run, measure(run))).collect();
    let mut tasks: Vec<TaskMetrics> = Vec::new();
    let mut members: Vec<Vec<&(&Run, RunMetrics)>> = Vec::new();
    for item in &measured {
        let key = &item.1.task_key;
        match tasks.iter().position(|task| &task.task_key == key) {
            Some(index) => members[index].push(item),
            None => {
                tasks.push(TaskMetrics {
                    task_key: key.clone(),
                    run_ids: Vec::new(),
                    lead_time_ms: None,
                    rework_count: 0,
                    first_pass_yield: None,
                    approval_wait_ms: 0,
                });
                members.push(vec![item]);
            }
        }
    }
    for (task, members) in tasks.iter_mut().zip(&members) {
        let (first, first_metrics) = members[0];
        let (last, _) = members[members.len() - 1];
        task.run_ids = members.iter().map(|(run, _)| run.id.clone()).collect();
        task.lead_time_ms =
            finished_at(last).map(|finished| finished.saturating_sub(first.started_at));
        task.rework_count = members.iter().map(|(_, m)| m.rework_count).sum();
        task.first_pass_yield = first_metrics.first_pass_yield;
        task.approval_wait_ms = members
            .iter()
            .flat_map(|(_, m)| &m.approval_waits)
            .map(|wait| wait.wait_ms)
            .sum();
    }
    let runs: Vec<RunMetrics> = measured.into_iter().map(|(_, metrics)| metrics).collect();
    let passed = runs
        .iter()
        .filter(|m| m.first_pass_yield == Some(true))
        .count();
    let judged = runs.iter().filter(|m| m.first_pass_yield.is_some()).count();
    let summary = Summary {
        run_count: runs.len(),
        first_pass_yield_rate: (judged > 0).then(|| passed as f64 / judged as f64),
        median_lead_time_ms: median(runs.iter().filter_map(|m| m.lead_time_ms).collect()),
        rework_count: runs.iter().map(|m| m.rework_count).sum(),
        median_approval_wait_ms: median(
            runs.iter()
                .flat_map(|m| &m.approval_waits)
                .map(|wait| wait.wait_ms)
                .collect(),
        ),
    };
    Report {
        runs,
        tasks,
        summary,
    }
}

fn terminal(state: RunState) -> bool {
    matches!(
        state,
        NodeState::Succeeded | NodeState::Failed | NodeState::Canceled
    )
}

fn finished_at(run: &Run) -> Option<Millis> {
    if terminal(run.state) {
        run.events.last().map(|event| event.at)
    } else {
        None
    }
}

fn measure(run: &Run) -> RunMetrics {
    let rework_count = rework(&run.events);
    let checks: Vec<_> = run
        .definition
        .nodes
        .iter()
        .filter(|node| matches!(node.kind, NodeKind::Review | NodeKind::Verify))
        .collect();
    let first_pass_yield = if !checks.iter().any(|node| node.kind == NodeKind::Review)
        || !checks.iter().any(|node| node.kind == NodeKind::Verify)
    {
        None
    } else if checks
        .iter()
        .all(|node| run.nodes[&node.id].state == NodeState::Succeeded)
    {
        Some(rework_count == 0)
    } else if terminal(run.state) {
        Some(false)
    } else {
        None
    };
    let (approval_waits, approval_pending) = approvals(&run.events);
    RunMetrics {
        run_id: run.id.clone(),
        state: run.state,
        task_key: run
            .origin_task
            .as_ref()
            .map(|origin| origin.task_key.clone()),
        started_at: run.started_at,
        lead_time_ms: finished_at(run).map(|finished| finished.saturating_sub(run.started_at)),
        rework_count,
        first_pass_yield,
        approval_waits,
        approval_pending,
    }
}

fn rework(events: &[RunEvent]) -> u32 {
    let mut count = 0;
    for (index, event) in events.iter().enumerate() {
        count += match event.kind.as_str() {
            "repair" | "retry" | "retry_scheduled" => 1,
            "retry_target" => {
                let paired = events.get(index + 1).is_some_and(|next| {
                    next.kind == "retry"
                        && next.seq == event.seq + 1
                        && next.node_id == event.node_id
                });
                u32::from(!paired)
            }
            _ => 0,
        };
    }
    count
}

fn approvals(events: &[RunEvent]) -> (Vec<ApprovalWait>, Vec<ApprovalPending>) {
    let mut waits = Vec::new();
    let mut pending = Vec::new();
    for (index, waiting) in events.iter().enumerate() {
        if waiting.kind != "approval_waiting" {
            continue;
        }
        let Some(node_id) = &waiting.node_id else {
            continue;
        };
        let closing = events[index + 1..].iter().find(|event| {
            event.node_id.as_ref() == Some(node_id)
                && matches!(
                    event.kind.as_str(),
                    "approved"
                        | "approval_invalidated"
                        | "invalidated"
                        | "canceled"
                        | "approval_waiting"
                )
        });
        match closing {
            Some(event) if matches!(event.kind.as_str(), "approved" | "approval_invalidated") => {
                waits.push(ApprovalWait {
                    node_id: node_id.clone(),
                    waiting_at: waiting.at,
                    decided_at: event.at,
                    decision: event.kind.clone(),
                    wait_ms: event.at.saturating_sub(waiting.at),
                });
            }
            _ => pending.push(ApprovalPending {
                node_id: node_id.clone(),
                since: waiting.at,
            }),
        }
    }
    (waits, pending)
}

fn median(mut values: Vec<u64>) -> Option<u64> {
    if values.is_empty() {
        return None;
    }
    values.sort_unstable();
    let middle = values.len() / 2;
    Some(if values.len().is_multiple_of(2) {
        values[middle - 1] + (values[middle] - values[middle - 1]) / 2
    } else {
        values[middle]
    })
}

pub fn table(report: &Report, skipped: &[Skipped]) -> String {
    let mut rows = vec![
        [
            "RUN", "STATE", "TASK", "LEAD", "REWORK", "FPY", "WAITS", "PENDING",
        ]
        .map(str::to_owned),
    ];
    for run in &report.runs {
        let waits: Vec<String> = run
            .approval_waits
            .iter()
            .map(|wait| duration(wait.wait_ms))
            .collect();
        rows.push([
            run.run_id.clone(),
            state(run.state),
            run.task_key.clone().unwrap_or_else(|| "-".into()),
            run.lead_time_ms.map_or_else(|| "-".into(), duration),
            run.rework_count.to_string(),
            yield_label(run.first_pass_yield),
            if waits.is_empty() {
                "-".into()
            } else {
                waits.join(",")
            },
            run.approval_pending.len().to_string(),
        ]);
    }
    let mut output = aligned_rows(&rows);
    let summary = &report.summary;
    output.push_str(&format!(
        "\nruns: {}  fpy: {}  median lead: {}  rework: {}  median approval wait: {}\n",
        summary.run_count,
        summary
            .first_pass_yield_rate
            .map_or_else(|| "-".into(), |rate| format!("{:.0}%", rate * 100.0)),
        summary
            .median_lead_time_ms
            .map_or_else(|| "-".into(), duration),
        summary.rework_count,
        summary
            .median_approval_wait_ms
            .map_or_else(|| "-".into(), duration),
    ));
    for item in skipped {
        output.push_str(&format!(
            "skipped: {}: {}\n",
            item.path.display(),
            item.reason
        ));
    }
    output
}

pub fn comparison_table(current: &Summary, comparison: &Comparison) -> String {
    let baseline = &comparison.baseline;
    let deltas = &comparison.deltas;
    let rate =
        |rate: Option<f64>| rate.map_or_else(|| "-".into(), |r| format!("{:.2}%", r * 100.0));
    let time = |ms: Option<u64>| ms.map_or_else(|| "-".into(), |ms| ms.to_string());
    let time_delta = |ms: Option<i128>| ms.map_or_else(|| "-".into(), |ms| format!("{ms:+}"));
    let rows = [
        ["METRIC", "CURRENT", "BASELINE", "DELTA"].map(str::to_owned),
        [
            "Run count".into(),
            current.run_count.to_string(),
            baseline.run_count.to_string(),
            format!("{:+}", deltas.run_count),
        ],
        [
            "First-pass yield".into(),
            rate(current.first_pass_yield_rate),
            rate(baseline.first_pass_yield_rate),
            deltas
                .first_pass_yield_rate
                .map_or_else(|| "-".into(), |r| format!("{:+.2} pp", r * 100.0)),
        ],
        [
            "Median lead (ms)".into(),
            time(current.median_lead_time_ms),
            time(baseline.median_lead_time_ms),
            time_delta(deltas.median_lead_time_ms),
        ],
        [
            "Rework count".into(),
            current.rework_count.to_string(),
            baseline.rework_count.to_string(),
            format!("{:+}", deltas.rework_count),
        ],
        [
            "Median approval wait (ms)".into(),
            time(current.median_approval_wait_ms),
            time(baseline.median_approval_wait_ms),
            time_delta(deltas.median_approval_wait_ms),
        ],
    ];
    format!("\n{}", aligned_rows(&rows))
}

fn aligned_rows<const N: usize>(rows: &[[String; N]]) -> String {
    let widths: [usize; N] = std::array::from_fn(|column| {
        rows.iter()
            .map(|row| row[column].chars().count())
            .max()
            .unwrap_or(0)
    });
    let mut output = String::new();
    for row in rows {
        let line: Vec<String> = row
            .iter()
            .zip(widths)
            .map(|(cell, width)| format!("{cell:<width$}"))
            .collect();
        output.push_str(line.join("  ").trim_end());
        output.push('\n');
    }
    output
}

fn state(state: RunState) -> String {
    serde_json::to_value(state)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn yield_label(value: Option<bool>) -> String {
    match value {
        Some(true) => "yes".into(),
        Some(false) => "no".into(),
        None => "-".into(),
    }
}

fn duration(ms: u64) -> String {
    let seconds = ms / 1000;
    if seconds < 60 {
        format!("{}.{}s", seconds, ms % 1000 / 100)
    } else if seconds < 3600 {
        format!("{}m{:02}s", seconds / 60, seconds % 60)
    } else {
        format!("{}h{:02}m", seconds / 3600, seconds % 3600 / 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{Engine, Input};
    use crate::model::{Artifact, ArtifactKind, TargetSnapshot, WorkflowDefinition, digest_bytes};
    use crate::tasks::TaskOrigin;

    const REPOSITORY: &str = "/example/repo";

    #[test]
    fn comparison_subtracts_every_field_with_signed_deltas() {
        let before = Summary {
            run_count: 3,
            first_pass_yield_rate: Some(0.5),
            median_lead_time_ms: Some(u64::MAX),
            rework_count: u32::MAX,
            median_approval_wait_ms: Some(0),
        };
        let after = Summary {
            run_count: 5,
            first_pass_yield_rate: Some(0.75),
            median_lead_time_ms: Some(0),
            rework_count: 0,
            median_approval_wait_ms: Some(u64::MAX),
        };
        let comparison = Comparison::new(&after, before.clone());
        assert_eq!(comparison.baseline, before);
        assert_eq!(
            comparison.deltas,
            SummaryDeltas {
                run_count: 2,
                first_pass_yield_rate: Some(0.25),
                median_lead_time_ms: Some(-i128::from(u64::MAX)),
                rework_count: -i64::from(u32::MAX),
                median_approval_wait_ms: Some(i128::from(u64::MAX)),
            }
        );
        let json = serde_json::to_string(&comparison).unwrap();
        assert!(json.contains("\"median_lead_time_ms\":-18446744073709551615"));
        assert!(json.contains("\"median_approval_wait_ms\":18446744073709551615"));
        assert!(comparison_table(&after, &comparison).contains("+25.00 pp"));
    }

    #[test]
    fn comparison_preserves_nulls_and_measured_zeroes() {
        let before = Summary {
            first_pass_yield_rate: Some(0.0),
            median_lead_time_ms: None,
            median_approval_wait_ms: Some(0),
            ..compute(&[]).summary
        };
        let after = Summary {
            first_pass_yield_rate: None,
            median_lead_time_ms: Some(0),
            ..before.clone()
        };
        let comparison = Comparison::new(&after, before);
        assert_eq!(
            serde_json::to_value(comparison.deltas).unwrap(),
            serde_json::json!({
                "run_count": 0,
                "first_pass_yield_rate": null,
                "median_lead_time_ms": null,
                "rework_count": 0,
                "median_approval_wait_ms": 0,
            })
        );
    }

    fn definition() -> WorkflowDefinition {
        let mut definition = WorkflowDefinition::standard();
        definition
            .nodes
            .retain(|node| node.kind != NodeKind::PullRequest);
        definition.edges.retain(|edge| edge.to != "pr");
        definition
    }

    fn target(head: &str) -> TargetSnapshot {
        TargetSnapshot {
            base_sha: "base".into(),
            head_sha: head.into(),
            dirty_digest: "clean".into(),
        }
    }

    fn started(id: &str, now: Millis, task: Option<&str>) -> Engine {
        let objective = "受け入れ条件を満たす変更を作成する";
        let mut run = Engine::new(
            id.into(),
            definition(),
            PathBuf::from(REPOSITORY),
            objective.into(),
            target("head"),
            now,
        )
        .unwrap()
        .into_run();
        run.origin_task = task.map(|task| TaskOrigin {
            repo: PathBuf::from(REPOSITORY),
            task: task.into(),
            task_key: format!("{{\"local\":\"{task}\"}}"),
            title: format!("Task {task}"),
            objective_digest: digest_bytes(objective.as_bytes()),
        });
        let mut engine = Engine::restore(run).unwrap();
        engine.handle(Input::Start { now }).unwrap();
        engine
    }

    fn complete(engine: &mut Engine, id: &str, now: Millis) {
        let run = engine.run();
        let kind = run.definition.node(id).unwrap().kind;
        let mut artifact = Artifact::new(
            kind.output_kind(),
            run.target.digest(),
            format!("{id} done"),
        );
        if artifact.kind == ArtifactKind::Evidence {
            artifact.data = serde_json::json!({"passed": true});
        }
        let attempt = run.nodes[id].attempt;
        engine
            .handle(Input::Completed {
                node_id: id.into(),
                attempt,
                outputs: vec![artifact],
                target: None,
                now,
            })
            .unwrap();
    }

    fn fail(engine: &mut Engine, id: &str, retryable: bool, now: Millis) {
        let attempt = engine.run().nodes[id].attempt;
        engine
            .handle(Input::Failed {
                node_id: id.into(),
                attempt,
                message: format!("{id} failed"),
                retryable,
                outputs: Vec::new(),
                now,
            })
            .unwrap();
    }

    fn reject(engine: &mut Engine, id: &str, now: Millis) {
        let run = engine.run();
        let attempt = run.nodes[id].attempt;
        let mut findings = Artifact::new(
            ArtifactKind::Evidence,
            run.target.digest(),
            format!("{id} failed"),
        );
        findings.data = serde_json::json!({"passed": false});
        engine
            .handle(Input::Failed {
                node_id: id.into(),
                attempt,
                message: findings.summary.clone(),
                retryable: false,
                outputs: vec![findings],
                now,
            })
            .unwrap();
    }

    fn approve(engine: &mut Engine, current: TargetSnapshot, now: Millis) {
        let digest = engine.approval_digest("approval").unwrap();
        engine
            .handle(Input::Approve {
                node_id: "approval".into(),
                digest,
                current_target: current,
                now,
            })
            .unwrap();
    }

    fn to_checks(engine: &mut Engine, now: Millis) {
        for (offset, id) in ["task", "plan", "implement"].into_iter().enumerate() {
            complete(engine, id, now + offset as Millis * 100);
        }
        assert_eq!(engine.run().nodes["verify"].state, NodeState::Running);
    }

    fn to_approval(engine: &mut Engine, now: Millis) {
        complete(engine, "review", now);
        complete(engine, "verify", now + 100);
        assert_eq!(engine.run().nodes["approval"].state, NodeState::Waiting);
    }

    fn single(run: &Run) -> RunMetrics {
        compute(std::slice::from_ref(run)).runs.remove(0)
    }

    fn kinds(run: &Run) -> Vec<&str> {
        run.events.iter().map(|event| event.kind.as_str()).collect()
    }

    #[test]
    fn clean_run_has_lead_time_and_first_pass_yield() {
        let mut engine = started("run-clean", 1_000, None);
        to_checks(&mut engine, 1_100);
        to_approval(&mut engine, 1_400);
        approve(&mut engine, target("head"), 2_000);
        let run = engine.run();
        assert_eq!(run.state, NodeState::Succeeded);
        let metrics = single(run);
        assert_eq!(run.events.last().unwrap().at, 2_000);
        assert_eq!(metrics.lead_time_ms, Some(1_000));
        assert_eq!(metrics.rework_count, 0);
        assert_eq!(metrics.first_pass_yield, Some(true));
        assert_eq!(metrics.approval_waits.len(), 1);
        assert_eq!(metrics.approval_waits[0].wait_ms, 500);
        assert!(metrics.approval_pending.is_empty());
    }

    #[test]
    fn repair_counts_as_rework_and_breaks_first_pass_yield() {
        let mut engine = started("run-repair", 0, None);
        to_checks(&mut engine, 100);
        complete(&mut engine, "review", 400);
        reject(&mut engine, "verify", 500);
        assert!(kinds(engine.run()).contains(&"repair"));
        assert_eq!(engine.run().repair_attempts, 1);
        complete(&mut engine, "implement", 600);
        to_approval(&mut engine, 700);
        approve(&mut engine, target("head"), 900);
        let metrics = single(engine.run());
        assert_eq!(engine.run().state, NodeState::Succeeded);
        assert_eq!(metrics.rework_count, 1);
        assert_eq!(metrics.first_pass_yield, Some(false));
        assert_eq!(metrics.lead_time_ms, Some(900));
    }

    #[test]
    fn retry_target_pairs_count_once() {
        let mut engine = started("run-retry", 0, None);
        complete(&mut engine, "task", 100);
        complete(&mut engine, "plan", 200);
        fail(&mut engine, "implement", false, 300);
        assert_eq!(engine.run().state, NodeState::Failed);
        engine
            .handle(Input::RetryAtTarget {
                node_id: "implement".into(),
                current_target: target("partial"),
                now: 400,
            })
            .unwrap();
        let events = &engine.run().events;
        let pair = &events[events.len() - 3..events.len() - 1];
        assert_eq!(
            pair.iter().map(|e| e.kind.as_str()).collect::<Vec<_>>(),
            ["retry_target", "retry"]
        );
        assert_eq!(single(engine.run()).rework_count, 1);

        complete(&mut engine, "implement", 500);
        to_approval(&mut engine, 600);
        approve(&mut engine, target("changed"), 800);
        assert_eq!(engine.run().nodes["approval"].state, NodeState::Failed);
        engine
            .handle(Input::RetryAtTarget {
                node_id: "approval".into(),
                current_target: target("changed"),
                now: 900,
            })
            .unwrap();
        let alone: Vec<_> = engine
            .run()
            .events
            .iter()
            .filter(|e| e.at == 900 && e.kind.starts_with("retry"))
            .map(|e| e.kind.as_str())
            .collect();
        assert_eq!(alone, ["retry_target"]);
        assert_eq!(single(engine.run()).rework_count, 2);
    }

    #[test]
    fn scheduled_retry_counts_as_rework() {
        let mut engine = started("run-transient", 0, None);
        to_checks(&mut engine, 100);
        fail(&mut engine, "review", true, 400);
        assert!(kinds(engine.run()).contains(&"retry_scheduled"));
        let retry_at = engine.run().nodes["review"].retry_at.unwrap();
        engine.handle(Input::Tick { now: retry_at }).unwrap();
        assert_eq!(engine.run().nodes["review"].state, NodeState::Running);
        complete(&mut engine, "review", retry_at + 100);
        complete(&mut engine, "verify", retry_at + 200);
        approve(&mut engine, target("head"), retry_at + 300);
        let metrics = single(engine.run());
        assert_eq!(engine.run().state, NodeState::Succeeded);
        assert_eq!(metrics.rework_count, 1);
        assert_eq!(metrics.first_pass_yield, Some(false));
    }

    #[test]
    fn approval_wait_pairs_waiting_with_the_decision() {
        let mut engine = started("run-approval", 0, None);
        to_checks(&mut engine, 100);
        to_approval(&mut engine, 400);
        approve(&mut engine, target("changed"), 1_500);
        assert!(kinds(engine.run()).contains(&"approval_invalidated"));
        engine
            .handle(Input::Retry {
                node_id: "approval".into(),
                now: 2_000,
            })
            .unwrap();
        approve(&mut engine, target("head"), 2_700);
        let metrics = single(engine.run());
        let waits: Vec<_> = metrics
            .approval_waits
            .iter()
            .map(|w| (w.decision.as_str(), w.waiting_at, w.decided_at, w.wait_ms))
            .collect();
        assert_eq!(
            waits,
            [
                ("approval_invalidated", 500, 1_500, 1_000),
                ("approved", 2_000, 2_700, 700),
            ]
        );
        assert!(metrics.approval_pending.is_empty());
        assert_eq!(
            compute(&[engine.run().clone()])
                .summary
                .median_approval_wait_ms,
            Some(850)
        );

        let mut open = started("run-open", 0, None);
        to_checks(&mut open, 100);
        to_approval(&mut open, 400);
        let metrics = single(open.run());
        assert!(metrics.approval_waits.is_empty());
        assert_eq!(
            metrics.approval_pending,
            [ApprovalPending {
                node_id: "approval".into(),
                since: 500,
            }]
        );
    }

    #[test]
    fn an_unfinished_run_has_no_lead_time() {
        let mut engine = started("run-open", 0, None);
        complete(&mut engine, "task", 100);
        assert_eq!(engine.run().state, NodeState::Running);
        let metrics = single(engine.run());
        assert_eq!(metrics.lead_time_ms, None);
        assert_eq!(metrics.first_pass_yield, None);
        let json = serde_json::to_value(&metrics).unwrap();
        assert!(json["lead_time_ms"].is_null());
        assert!(json["first_pass_yield"].is_null());
    }

    #[test]
    fn runs_group_by_origin_task() {
        let mut first = started("run-a", 100, Some("t-1"));
        complete(&mut first, "task", 200);
        complete(&mut first, "plan", 300);
        fail(&mut first, "implement", false, 400);
        assert_eq!(first.run().state, NodeState::Failed);

        let mut second = started("run-b", 1_000, Some("t-1"));
        to_checks(&mut second, 1_100);
        to_approval(&mut second, 1_400);
        approve(&mut second, target("head"), 1_600);

        let mut open = started("run-c", 1_200, Some("t-2"));
        complete(&mut open, "task", 1_300);
        let unowned = started("run-d", 50, None);

        let report = compute(&[
            open.run().clone(),
            second.run().clone(),
            unowned.run().clone(),
            first.run().clone(),
        ]);
        let key = |task: &str| Some(format!("{{\"local\":\"{task}\"}}"));
        assert_eq!(
            report.tasks,
            [
                TaskMetrics {
                    task_key: None,
                    run_ids: vec!["run-d".into()],
                    lead_time_ms: None,
                    rework_count: 0,
                    first_pass_yield: None,
                    approval_wait_ms: 0,
                },
                TaskMetrics {
                    task_key: key("t-1"),
                    run_ids: vec!["run-a".into(), "run-b".into()],
                    lead_time_ms: Some(1_500),
                    rework_count: 0,
                    first_pass_yield: Some(false),
                    approval_wait_ms: 100,
                },
                TaskMetrics {
                    task_key: key("t-2"),
                    run_ids: vec!["run-c".into()],
                    lead_time_ms: None,
                    rework_count: 0,
                    first_pass_yield: None,
                    approval_wait_ms: 0,
                },
            ]
        );
        assert_eq!(report.summary.run_count, 4);
        assert_eq!(report.summary.first_pass_yield_rate, Some(0.5));
        assert_eq!(report.summary.median_lead_time_ms, Some(450));
        let text = table(&report, &[]);
        assert!(text.lines().next().unwrap().starts_with("RUN"));
        assert!(text.contains("runs: 4  fpy: 50%"));
    }

    #[test]
    fn unreadable_runs_are_skipped_not_fatal() {
        let directory = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(directory.path()).unwrap();
        let root = base.join("state");
        let runs = root.join("runs");
        let repository = Path::new(REPOSITORY);
        let mut engine = started("run-good", 0, None);
        complete(&mut engine, "task", 100);
        fs::write_json(&runs.join("run-good/run.json"), engine.run()).unwrap();
        let other = started("run-other", 0, None);
        fs::write_json(&runs.join("run-renamed/run.json"), other.run()).unwrap();
        fs::atomic_write(&runs.join("run-corrupt/run.json"), b"{truncated").unwrap();
        let outside = base.join("outside.json");
        fs::write_json(&outside, other.run()).unwrap();
        std::fs::create_dir(runs.join("run-link")).unwrap();
        std::os::unix::fs::symlink(&outside, runs.join("run-link/run.json")).unwrap();
        std::fs::create_dir(runs.join("run-empty")).unwrap();

        let (loaded, skipped) = load(&root, repository);
        assert_eq!(
            loaded.iter().map(|run| run.id.as_str()).collect::<Vec<_>>(),
            ["run-good"]
        );
        let mut paths: Vec<_> = skipped.iter().map(|item| item.path.clone()).collect();
        paths.sort();
        assert_eq!(
            paths,
            ["run-corrupt", "run-empty", "run-link", "run-renamed"]
                .map(|id| runs.join(id).join("run.json"))
        );
        assert!(skipped.iter().all(|item| !item.reason.is_empty()));

        let (loaded, skipped) = load(&root, Path::new("/example/other"));
        assert!(loaded.is_empty());
        assert_eq!(skipped.len(), 5);

        let (loaded, skipped) = load(&base.join("missing"), repository);
        assert!(loaded.is_empty() && skipped.is_empty());
        assert!(!base.join("missing").exists());
    }

    #[test]
    fn a_linked_or_non_directory_runs_directory_is_refused() {
        let directory = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(directory.path()).unwrap();
        let root = base.join("state");
        let runs = root.join("runs");
        let repository = Path::new(REPOSITORY);
        let empty = base.join("empty");
        let populated = base.join("populated");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir(&empty).unwrap();
        let mut engine = started("run-good", 0, None);
        complete(&mut engine, "task", 100);
        fs::write_json(&populated.join("run-good/run.json"), engine.run()).unwrap();

        for target in [base.join("missing"), empty, populated] {
            std::os::unix::fs::symlink(&target, &runs).unwrap();
            let (loaded, skipped) = load(&root, repository);
            assert!(loaded.is_empty(), "{}", target.display());
            assert_eq!(
                skipped.iter().map(|item| &item.path).collect::<Vec<_>>(),
                [&runs],
                "{}",
                target.display()
            );
            assert!(!skipped[0].reason.is_empty());
            std::fs::remove_file(&runs).unwrap();
        }

        std::fs::write(&runs, b"").unwrap();
        let (loaded, skipped) = load(&root, repository);
        assert!(loaded.is_empty());
        assert_eq!(
            skipped.iter().map(|item| &item.path).collect::<Vec<_>>(),
            [&runs]
        );
        std::fs::remove_file(&runs).unwrap();

        let (loaded, skipped) = load(&root, repository);
        assert!(loaded.is_empty() && skipped.is_empty());
    }
}
