//! A planning request produces an editable definition before a workflow run.
//! Its single Plan adapter uses the existing isolated worktree and receipt
//! protocol; the execution scheduler is never started for this request.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::adapters::{Adapters, Observation, fs};
use crate::engine::{Engine, validate_run};
use crate::model::{
    Artifact, ArtifactKind, MAX_EDGES, MAX_NODES, NodeKind, NodeState, Run, SCHEMA_VERSION,
    TargetSnapshot, WorkflowDefinition, valid_id,
};

const NODE: &str = "plan";
const ATTEMPT: u32 = 1;
const MAX_DEFINITION_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Planning {
    pub id: String,
    pub objective: String,
    pub base_definition: WorkflowDefinition,
    pub state: NodeState,
    pub message: String,
    pub definition: Option<WorkflowDefinition>,
    run: Run,
}

impl Planning {
    pub fn new(
        id: String,
        repository: PathBuf,
        objective: String,
        base_definition: WorkflowDefinition,
        target: TargetSnapshot,
        now: u64,
    ) -> Result<Self, String> {
        validate_source(&base_definition)?;
        if base_definition.limits.max_cost_microusd.is_some()
            && !base_definition.limits.allow_unknown_cost
        {
            return Err(
                "計画生成の費用は取得できないため、費用上限があると計画を作成できません。実行ポリシーの費用上限を空欄にしてから作成してください"
                    .into(),
            );
        }
        let mut definition = WorkflowDefinition::standard();
        definition.name = "Noaによるワークフローの計画".into();
        definition.limits = base_definition.limits.clone();
        let node = definition
            .nodes
            .iter_mut()
            .find(|node| node.id == NODE)
            .expect("standard workflow has a plan stage");
        if let Some(source) = base_definition
            .nodes
            .iter()
            .find(|node| node.kind == NodeKind::Plan)
        {
            node.agent = source.agent.clone();
            node.timeout_ms = source.timeout_ms;
        }
        node.title = "ワークフローを計画".into();
        node.max_retries = 0;
        node.instruction = brief(&base_definition)?;
        let run = Engine::new(
            id.clone(),
            definition,
            repository,
            objective.clone(),
            target,
            now,
        )
        .map_err(|error| error.to_string())?
        .into_run();
        Ok(Self {
            id,
            objective,
            base_definition,
            state: NodeState::Pending,
            message: "Noaに計画の作成を依頼しています".into(),
            definition: None,
            run,
        })
    }

    /// The caller persists this request before dispatching it. On reopening,
    /// use `poll` even for Pending so an unacknowledged spawn is not replayed.
    pub fn execute(&mut self, adapters: &mut Adapters) -> Result<(), String> {
        if self.state != NodeState::Pending {
            return Err("この計画作成はすでに依頼済みです。現在の結果を確認してください".into());
        }
        self.validate(&self.run.repository)?;
        let node = self
            .run
            .definition
            .node(NODE)
            .ok_or("計画担当の工程がありません")?
            .clone();
        let request = self.request_id();
        let mut input = Artifact::new(
            ArtifactKind::Task,
            self.run.target.digest(),
            self.objective.clone(),
        );
        input.data = serde_json::json!({"objective": self.objective});
        let observation = adapters.execute(
            &self.run,
            node,
            ATTEMPT,
            request,
            vec![input],
            self.run.target.clone(),
        );
        self.receive(observation);
        Ok(())
    }

    pub fn poll(&mut self, adapters: &mut Adapters, reconcile: bool) -> Result<(), String> {
        if !self.active() {
            return Ok(());
        }
        self.validate(&self.run.repository)?;
        // The adapter may not have persisted CancelIntent before a transient
        // receipt error. A saved cancellation must still stop that worker.
        if self.run.cancel_requested {
            return self.cancel(adapters);
        }
        let observation = adapters.observe(&self.id, NODE, ATTEMPT, reconcile);
        self.receive(observation);
        // A completed receipt can predate a crash before the Planning snapshot
        // was saved. Recover that result even when reopening after the deadline.
        if self.active() && self.expired() {
            self.run.limit_reason = Some("計画作成が時間の上限に達しました".into());
            return self.cancel(adapters);
        }
        Ok(())
    }

    pub fn cancel(&mut self, adapters: &mut Adapters) -> Result<(), String> {
        if !self.active() {
            return Ok(());
        }
        self.run.cancel_requested = true;
        let observation = adapters.cancel(&self.id, NODE, ATTEMPT);
        self.receive(observation);
        Ok(())
    }

    pub fn focus(&self, adapters: &mut Adapters) -> Result<(), String> {
        adapters.focus(&self.id, NODE, ATTEMPT)
    }

    pub fn active(&self) -> bool {
        self.state == NodeState::Pending || self.state.active()
    }

    pub fn autonomous(&self) -> bool {
        self.state == NodeState::Running
    }

    pub fn validate(&self, repository: &Path) -> Result<(), String> {
        validate_run(&self.run).map_err(|error| error.to_string())?;
        validate_source(&self.base_definition)?;
        if !valid_id(&self.id)
            || self.run.id != self.id
            || self.run.repository != repository
            || self.run.objective != self.objective
            || self.objective.trim().is_empty()
            || self.objective.len() > 65_536
            || self.run.definition.limits != self.base_definition.limits
            || self
                .run
                .definition
                .node(NODE)
                .is_none_or(|node| node.kind != NodeKind::Plan)
            || self.run.state != NodeState::Pending
            || self.run.origin_task.is_some()
            || self.run.nodes.values().any(|node| {
                node.state != NodeState::Pending || node.attempt != 0 || !node.outputs.is_empty()
            })
            || self.state == NodeState::Paused
            || (self.state == NodeState::Succeeded) != self.definition.is_some()
        {
            return Err("保存された計画作成の依頼・対象・状態が一致しません".into());
        }
        if let Some(definition) = &self.definition {
            validate_definition(definition)?;
            if definition.revision != self.base_definition.revision
                || definition.limits != self.base_definition.limits
            {
                return Err("計画の版または実行上限が元のフローと一致しません".into());
            }
        }
        Ok(())
    }

    fn request_id(&self) -> String {
        format!("{}-{NODE}-{ATTEMPT}", self.id)
    }

    fn expired(&self) -> bool {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |time| time.as_millis() as u64);
        let timeout = self
            .run
            .definition
            .node(NODE)
            .map_or(0, |node| node.timeout_ms)
            .min(self.run.definition.limits.max_duration_ms);
        now.saturating_sub(self.run.started_at) >= timeout
    }

    fn receive(&mut self, observation: Observation) {
        self.definition = None;
        match observation {
            Observation::Running { message, .. } => {
                self.state = NodeState::Running;
                self.message = message;
            }
            Observation::Waiting { message, .. } => {
                self.state = NodeState::Waiting;
                self.message = format!("{message}。計画担当を開いて確認してください");
            }
            Observation::Uncertain { message, .. } => {
                self.state = NodeState::Uncertain;
                self.message = message;
            }
            Observation::Failed { message, .. } => {
                self.state = NodeState::Failed;
                self.message = message;
            }
            Observation::Canceled => self.canceled(),
            Observation::Complete { outputs, target } => {
                if self.run.cancel_requested {
                    self.canceled();
                    return;
                }
                let candidate = if target
                    .as_ref()
                    .is_some_and(|target| target != &self.run.target)
                {
                    Err("計画作成中に対象の変更が報告されました".into())
                } else {
                    self.read_definition(&outputs)
                };
                match candidate {
                    Ok(definition) => {
                        self.state = NodeState::Succeeded;
                        self.message =
                            "全工程の計画を作成しました。内容を確認し、変更や工程の追加ができます"
                                .into();
                        self.definition = Some(definition);
                    }
                    Err(message) => {
                        self.state = NodeState::Failed;
                        self.message = format!("計画を取り込めませんでした: {message}");
                    }
                }
            }
        }
        if self.run.cancel_requested && self.active() {
            let reason = self
                .run
                .limit_reason
                .as_deref()
                .unwrap_or("計画作成を停止しています");
            self.message = format!("{reason}。停止完了を確認してください。{}", self.message);
        }
    }

    fn canceled(&mut self) {
        self.definition = None;
        if let Some(reason) = &self.run.limit_reason {
            self.state = NodeState::Failed;
            self.message = format!("{reason}。計画担当の停止を確認しました");
        } else {
            self.state = NodeState::Canceled;
            self.message = "計画作成を停止しました。編集中のフローは保持しています".into();
        }
    }

    fn read_definition(&self, outputs: &[Artifact]) -> Result<WorkflowDefinition, String> {
        if outputs.len() != 1 {
            return Err("計画の成果物は1件である必要があります".into());
        }
        let artifact = &outputs[0];
        let request_id = self.request_id();
        if artifact.kind != ArtifactKind::Plan
            || artifact.id != format!("{request_id}:result")
            || artifact.target_digest != self.run.target.digest()
            || artifact.data["request_id"].as_str() != Some(request_id.as_str())
            || artifact.data["source"].as_str() != Some("structured_agent_report")
            || artifact.data["passed"].as_bool() != Some(true)
        {
            return Err("計画の成果物が今回の依頼・対象と一致しません".into());
        }
        let report = artifact.path.as_ref().ok_or("計画の報告書がありません")?;
        if !report.is_absolute() || report.file_name().is_none_or(|name| name != "result.json") {
            return Err("計画の報告書の保存先が不正です".into());
        }
        let expected = report
            .parent()
            .ok_or("計画の保存先が不正です")?
            .join("workflow.json");
        let files = artifact.data["evidence"]
            .as_array()
            .ok_or("計画の証跡一覧がありません")?;
        let matching: Vec<_> = files
            .iter()
            .filter(|file| {
                file["path"]
                    .as_str()
                    .is_some_and(|path| Path::new(path) == expected)
            })
            .collect();
        if matching.len() != 1 {
            return Err("報告書と同じ場所のworkflow.jsonを証跡に1件含めてください".into());
        }
        let expected_hash = matching[0]["sha256"]
            .as_str()
            .ok_or("計画の証跡の識別子がありません")?;
        let bytes = fs::read(&expected, MAX_DEFINITION_BYTES)?.ok_or("計画の定義がありません")?;
        if fs::hash(&bytes) != expected_hash {
            return Err("計画の定義が受領時から変更されています".into());
        }
        let mut definition: WorkflowDefinition = serde_json::from_slice(&bytes)
            .map_err(|error| format!("計画のJSONが不正です: {error}"))?;
        // A generated proposal cannot relax the user's execution limits or
        // assign a store revision. Those remain properties of the source draft.
        definition.revision = self.base_definition.revision;
        definition.limits = self.base_definition.limits.clone();
        validate_definition(&definition)?;
        Ok(definition)
    }
}

fn validate_source(definition: &WorkflowDefinition) -> Result<(), String> {
    // Missing links or empty instructions are repairable planning input. These
    // checks only bound the data and keep it serializable for durable recovery.
    if definition.schema_version != SCHEMA_VERSION
        || definition.nodes.len() > MAX_NODES
        || definition.edges.len() > MAX_EDGES
        || definition.name.len() > 1024
        || definition.nodes.iter().any(|node| {
            node.id.len() > 96
                || node.title.len() > 1024
                || node.instruction.len() > 65_536
                || !node.position.x.is_finite()
                || !node.position.y.is_finite()
        })
        || definition
            .edges
            .iter()
            .any(|edge| edge.from.len() > 96 || edge.to.len() > 96)
        || serde_json::to_vec(definition)
            .map_err(|error| error.to_string())?
            .len()
            > 65_536
    {
        return Err("計画の元になるフローの形式・工程数・内容の長さを確認してください".into());
    }
    Ok(())
}

fn validate_definition(definition: &WorkflowDefinition) -> Result<(), String> {
    if let Some(issue) = definition.validate().first() {
        return Err(issue.message.clone());
    }
    if let Some(node) = definition
        .nodes
        .iter()
        .find(|node| node.instruction.trim().is_empty())
    {
        return Err(format!(
            "{}の指示が空です。すべての工程の内容を作成してください",
            node.title
        ));
    }
    Ok(())
}

fn brief(base: &WorkflowDefinition) -> Result<String, String> {
    let mut example = WorkflowDefinition::standard();
    example.revision = base.revision;
    example.limits = base.limits.clone();
    for node in &mut example.nodes {
        node.instruction = format!(
            "{}。依頼に応じた具体的な作業・成果物・完了条件を記載する。",
            node.kind.description()
        );
    }
    let example = serde_json::to_string_pretty(&example).map_err(|error| error.to_string())?;
    let source = serde_json::to_string_pretty(base).map_err(|error| error.to_string())?;
    let prompt = format!(
        "You are Noa's workflow orchestrator. Your task is to PLAN the complete workflow for the objective, not execute its implementation. Read the repository and its AGENTS.md instructions. Work only on planning outputs; do not modify project files, commit, publish, create PRs, or launch the workflow.\n\nCreate a usable, fully populated workflow, with a clear Japanese name and titles, task-specific instructions for EVERY stage, useful deliverables, acceptance criteria, review perspectives, and concrete verification steps. The person can edit or add stages after planning. Keep instructions in Japanese unless the objective asks otherwise. A generic empty template is not a complete plan.\n\nWrite plan.md and a complete UTF-8 workflow.json beside the result.json specified below. Write files atomically. Include BOTH plan.md and workflow.json in result.json.files using those exact relative paths. Set passed=true only when the entire definition is complete. The report's identity fields and schema remain exactly as specified in Required result below.\n\nworkflow.json MUST contain one WorkflowDefinition object, without Markdown fences or an extra wrapper. Use exactly the fields and enum names in the following complete example; no unknown fields. Every instruction must be nonempty and specific to the objective. Keep schema_version=1 and the supplied revision and limits. Use only auto/codex/claude/agy agent providers; model and effort are optional. Do not choose model/effort for auto, or agents for trigger/approval/pull_request. Preserve explicit agent assignments of retained stage IDs from the source draft.\n\nGraph rules: at most 64 nodes and 256 edges; exactly one trigger and exactly one implement. All nodes must be reachable from trigger. No cycles, self-links, duplicate links or missing nodes. Node IDs use only ASCII letters, digits, '-' and '_' (1-96 bytes). Output types: trigger=task, plan=plan, implement=change, review/verify=evidence, approval=approval, pull_request=pull_request. Required inputs (exactly one of each named type): plan takes task, implement takes plan, review and verify take change, approval takes change plus evidence from at least one review AND one verify, pull_request takes approval. Additional reviews/verifications may run in parallel from implement. Multiple implement stages and review-to-review links are unsupported. Never remove an approval gate before publication. Preserve a source draft's omission of pull_request when publication is not requested. Use finite positions, positive timeouts at most 86400000 ms, retries from 0 to 5.\n\n## Complete output example\n```json\n{example}\n```\n\n## Source draft to adapt to the objective\n```json\n{source}\n```\n"
    );
    if prompt.len() > 65_536 {
        return Err(
            "計画に渡すフローの内容が長すぎます。工程の指示を短くして再度依頼してください".into(),
        );
    }
    Ok(prompt)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn planning(repository: &Path) -> Planning {
        Planning::new(
            "planning-1".into(),
            repository.into(),
            "認証フォームに入力検証を追加し、既存の挙動を維持する".into(),
            WorkflowDefinition::standard(),
            TargetSnapshot {
                base_sha: "base".into(),
                head_sha: "base".into(),
                dirty_digest: "clean".into(),
            },
            u64::MAX,
        )
        .unwrap()
    }

    fn proposal() -> WorkflowDefinition {
        let mut definition = WorkflowDefinition::standard();
        for node in &mut definition.nodes {
            node.instruction =
                format!("{}: 認証フォームの入力検証と完了条件を確認する", node.title);
        }
        definition
    }

    fn artifact(root: &Path, planning: &Planning, definition: &WorkflowDefinition) -> Artifact {
        let path = root.join("workflow.json");
        let bytes = serde_json::to_vec(definition).unwrap();
        fs::atomic_write(&path, &bytes).unwrap();
        let mut artifact = Artifact::new(
            ArtifactKind::Plan,
            planning.run.target.digest(),
            "計画を作成",
        );
        artifact.id = format!("{}:result", planning.request_id());
        artifact.path = Some(root.join("result.json"));
        artifact.data = serde_json::json!({
            "request_id": planning.request_id(),
            "source": "structured_agent_report",
            "passed": true,
            "evidence": [{"path": path, "sha256": fs::hash(&bytes)}]
        });
        artifact
    }

    #[test]
    fn complete_plan_populates_the_draft_without_starting_a_run_or_changing_limits() {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let mut planning = planning(&root);
        let mut definition = proposal();
        definition.revision = 999;
        definition.limits.max_parallel_nodes = 8;
        let result = artifact(&root, &planning, &definition);
        planning.receive(Observation::Complete {
            outputs: vec![result],
            target: None,
        });
        assert_eq!(planning.state, NodeState::Succeeded);
        let accepted = planning.definition.as_ref().unwrap();
        assert_eq!(accepted.revision, planning.base_definition.revision);
        assert_eq!(accepted.limits, planning.base_definition.limits);
        assert!(
            accepted
                .nodes
                .iter()
                .all(|node| !node.instruction.is_empty())
        );
        assert!(
            planning
                .run
                .nodes
                .values()
                .all(|node| node.state == NodeState::Pending)
        );
        assert!(!planning.active());
        planning.validate(&root).unwrap();
        let restored: Planning =
            serde_json::from_slice(&serde_json::to_vec(&planning).unwrap()).unwrap();
        restored.validate(&root).unwrap();
        assert_eq!(restored, planning);
    }

    #[test]
    fn incomplete_invalid_and_changed_proposals_preserve_the_source_draft() {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        for failure in [
            "empty",
            "graph",
            "changed",
            "identity",
            "duplicate",
            "nested",
        ] {
            let mut planning = planning(&root);
            let original = planning.base_definition.clone();
            let mut definition = proposal();
            match failure {
                "empty" => definition.nodes[0].instruction.clear(),
                "graph" => definition.edges.clear(),
                _ => {}
            }
            let mut result = artifact(&root, &planning, &definition);
            match failure {
                "changed" => fs::atomic_write(&root.join("workflow.json"), b"{}").unwrap(),
                "identity" => result.data["request_id"] = "previous-request".into(),
                "duplicate" => {
                    let entry = result.data["evidence"][0].clone();
                    result.data["evidence"].as_array_mut().unwrap().push(entry);
                }
                "nested" => {
                    result.data["evidence"][0]["path"] =
                        serde_json::json!(root.join("nested/workflow.json"))
                }
                _ => {}
            }
            planning.receive(Observation::Complete {
                outputs: vec![result],
                target: None,
            });
            assert_eq!(planning.state, NodeState::Failed, "{failure}");
            assert!(planning.definition.is_none(), "{failure}");
            assert_eq!(planning.base_definition, original, "{failure}");
            planning.validate(&root).unwrap();
        }
    }

    #[test]
    fn interrupted_planning_is_observed_without_launching_an_agent() {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let mut planning = planning(&root);
        let mut adapters = Adapters::new(root.clone(), root.join("runs")).unwrap();
        planning.poll(&mut adapters, true).unwrap();
        assert_eq!(planning.state, NodeState::Uncertain);
        assert!(planning.active());
        assert!(!planning.autonomous());
        assert!(!adapters.connected());
        assert!(!root.join("runs/planning-1").exists());
        planning.cancel(&mut adapters).unwrap();
        assert_eq!(planning.state, NodeState::Canceled);
        assert!(planning.definition.is_none());
    }

    #[test]
    fn expired_planning_stops_through_the_adapter_without_restarting() {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let mut planning = planning(&root);
        planning.run.started_at = 0;
        let mut adapters = Adapters::new(root.clone(), root.join("runs")).unwrap();
        planning.poll(&mut adapters, true).unwrap();
        assert_eq!(planning.state, NodeState::Failed);
        assert!(planning.run.cancel_requested);
        assert!(planning.message.contains("時間の上限"));
        assert!(planning.definition.is_none());
        assert!(!adapters.connected());
        planning.validate(&root).unwrap();
    }

    #[test]
    fn restored_cancellation_finishes_when_no_adapter_receipt_was_written() {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let mut planning = planning(&root);
        planning.run.cancel_requested = true;
        planning.state = NodeState::Uncertain;
        let mut restored: Planning =
            serde_json::from_slice(&serde_json::to_vec(&planning).unwrap()).unwrap();
        let mut adapters = Adapters::new(root.clone(), root.join("runs")).unwrap();
        restored.poll(&mut adapters, true).unwrap();
        assert_eq!(restored.state, NodeState::Canceled);
        assert!(!restored.active());
        assert!(restored.definition.is_none());
        assert!(!adapters.connected());
        assert!(!root.join("runs/planning-1").exists());
    }

    #[test]
    fn a_completed_adapter_receipt_is_recovered_after_the_planning_deadline() {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let mut planning = planning(&root);
        planning.state = NodeState::Running;
        planning.run.started_at = 0;
        let run_root = root.join("runs").join(&planning.id);
        let worktree = run_root.join("plan-1");
        let output = worktree.join(".noa/workflow/plan-1");
        let mut result = artifact(&output, &planning, &proposal());
        let report = output.join("result.json");
        let bytes = b"{\"accepted\":true}";
        fs::atomic_write(&report, bytes).unwrap();
        result.data["report_sha256"] = fs::hash(bytes).into();
        // This is the durable adapter state at the crash boundary: the worker
        // has stopped and its evidence was accepted, but Planning still runs.
        let receipt = serde_json::json!({
            "schema_version": 1,
            "run_id": planning.id,
            "node": planning.run.definition.node(NODE).unwrap(),
            "attempt": ATTEMPT,
            "request_id": planning.request_id(),
            "objective": planning.objective,
            "target": planning.run.target,
            "source": root,
            "repository_common": root,
            "worktree": worktree,
            "report": report,
            "agent": "codex",
            "label": format!("wf:{}:{NODE}:{ATTEMPT}", planning.id),
            "phase": "complete",
            "pane_id": null,
            "board_id": null,
            "server_instance": null,
            "prepared_pr": null,
            "outputs": [result],
            "result_target": null,
            "report_digest": fs::hash(bytes),
            "failure": null,
            "worker_stopped": true,
            "awaiting_publication": false,
            "finish_blocked": null,
            "prepare_publication": false
        });
        fs::write_json(&run_root.join("jobs/plan-1/receipt.json"), &receipt).unwrap();
        let mut adapters = Adapters::new(root.clone(), root.join("runs")).unwrap();
        planning.poll(&mut adapters, true).unwrap();
        assert_eq!(planning.state, NodeState::Succeeded);
        assert_eq!(planning.definition.as_ref(), Some(&proposal()));
        assert!(!planning.run.cancel_requested);
        assert!(!adapters.connected());
        planning.validate(&root).unwrap();
    }

    #[test]
    fn unfinished_graphs_are_planning_input_but_oversized_or_nonfinite_data_is_not() {
        let mut base = WorkflowDefinition::standard();
        base.edges.clear();
        let create = |base: WorkflowDefinition| {
            Planning::new(
                "planning-incomplete".into(),
                PathBuf::from("/repository"),
                "工程を作成する".into(),
                base,
                TargetSnapshot {
                    base_sha: "base".into(),
                    head_sha: "base".into(),
                    dirty_digest: "clean".into(),
                },
                1,
            )
        };
        assert!(create(base.clone()).is_ok());
        base.nodes[0].position.x = f32::INFINITY;
        assert!(create(base.clone()).is_err());
        base.nodes[0].position.x = 0.0;
        base.nodes[0].instruction = "x".repeat(65_537);
        assert!(create(base).is_err());
    }

    #[test]
    fn waiting_and_cancellation_never_turn_into_an_unreviewed_candidate() {
        let mut planning = planning(Path::new("/repository"));
        planning.receive(Observation::Waiting {
            external_ref: None,
            message: "確認が必要".into(),
            input_sequence: Some(1),
        });
        assert!(planning.active());
        assert!(!planning.autonomous());
        planning.run.cancel_requested = true;
        planning.receive(Observation::Complete {
            outputs: Vec::new(),
            target: None,
        });
        assert_eq!(planning.state, NodeState::Canceled);
        assert!(planning.definition.is_none());
        planning.validate(Path::new("/repository")).unwrap();
    }

    #[test]
    fn planning_preserves_the_selected_planner_and_restores_only_its_own_repository() {
        let mut planning = planning(Path::new("/repository"));
        planning
            .base_definition
            .nodes
            .iter_mut()
            .find(|node| node.kind == NodeKind::Plan)
            .unwrap()
            .agent = crate::model::AgentChoice {
            provider: "claude".into(),
            model: Some("sonnet".into()),
            effort: Some("high".into()),
        };
        let next = Planning::new(
            "planning-2".into(),
            PathBuf::from("/repository"),
            planning.objective.clone(),
            planning.base_definition.clone(),
            planning.run.target.clone(),
            1,
        )
        .unwrap();
        assert_eq!(
            next.run.definition.node(NODE).unwrap().agent.provider,
            "claude"
        );
        assert!(next.validate(Path::new("/another-repository")).is_err());
        let prompt = &next.run.definition.node(NODE).unwrap().instruction;
        assert!(prompt.contains("workflow.json"));
        assert!(prompt.contains("exactly one trigger and exactly one implement"));
        assert!(prompt.contains("EVERY stage"));
        assert!(prompt.contains("Do not") || prompt.contains("do not"));
    }
}
