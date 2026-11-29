//! Acceptance checks through the public service, with a recording backend.
//! No real agent, Noa server, model provider, or user repository is involved.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ember::backend::{Backend, BackendError, Completion, CompletionRequest, TurnOutcome};
use ember::model::{
    AgentKind, Command, ContextSnapshot, MAX_ATTACHMENT_BYTES, MAX_CONTEXT_BYTES, NoaStatus,
    Readiness, Run, RunKind, RunStatus, Scope, Settings, State,
};
use ember::reuse::ReuseMode;
use ember::service::Service;
use ember::store::Store;

const SHORT_REPORT: &str = "# 保存された成果物\n\n依頼に対応する報告。";

struct RecordingBackend {
    ready: AtomicBool,
    answer: Mutex<String>,
    requests: Mutex<Vec<CompletionRequest>>,
}

impl RecordingBackend {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            ready: AtomicBool::new(true),
            answer: Mutex::new(SHORT_REPORT.into()),
            requests: Mutex::new(Vec::new()),
        })
    }

    fn calls(&self) -> usize {
        self.requests.lock().unwrap().len()
    }

    fn last(&self) -> CompletionRequest {
        self.requests.lock().unwrap().last().unwrap().clone()
    }
}

impl Backend for RecordingBackend {
    fn complete(&self, request: &CompletionRequest, canceled: &AtomicBool) -> TurnOutcome {
        self.requests.lock().unwrap().push(request.clone());
        if canceled.load(Ordering::Acquire) {
            return Err(BackendError::Canceled).into();
        }
        Ok(Completion {
            text: self.answer.lock().unwrap().clone(),
            agent: request.plan.agent,
            setup: request.plan.setup.clone(),
            pane_id: Some(17),
            delegate: None,
        })
        .into()
    }

    fn readiness(&self) -> Readiness {
        if self.ready.load(Ordering::Acquire) {
            Readiness::ready()
        } else {
            Readiness {
                noa: NoaStatus::ServerOff,
                detail: None,
                agents: None,
            }
        }
    }
}

fn fixture() -> (tempfile::TempDir, PathBuf, Arc<RecordingBackend>, Service) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap().join("ember");
    let backend = RecordingBackend::new();
    let service = Service::open(root.clone(), backend.clone()).unwrap();
    (temp, root, backend, service)
}

fn start(
    service: &mut Service,
    receipt: &str,
    kind: RunKind,
    scope: Scope,
    objective: &str,
    attachments: Vec<String>,
) -> String {
    service
        .command(
            receipt,
            Command::StartRun {
                kind,
                objective: objective.into(),
                scope,
                attachments,
            },
        )
        .unwrap();
    service.view().state.runs.last().unwrap().id.clone()
}

fn run(service: &Service, id: &str) -> Run {
    service
        .view()
        .state
        .runs
        .into_iter()
        .find(|run| run.id == id)
        .unwrap()
}

fn ended(service: &mut Service, id: &str) -> Run {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        service.tick();
        let current = run(service, id);
        if current.status.terminal() {
            return current;
        }
        assert!(Instant::now() < deadline, "run did not end: {current:?}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn completed(service: &mut Service, id: &str) -> Run {
    let current = ended(service, id);
    assert_eq!(current.status, RunStatus::Completed, "{current:?}");
    current
}

fn reuse(source: &str, mode: ReuseMode, kind: RunKind, scope: Scope) -> Command {
    Command::StartFromRun {
        source_run_id: source.into(),
        mode,
        kind,
        objective: "選択した内容を使って、次の文書を作成してください".into(),
        scope,
        attachments: Vec::new(),
    }
}

fn assert_refused_without_mutation(service: &mut Service, receipt: &str, intent: Command) {
    let before = service.export().unwrap();
    assert!(service.command(receipt, intent).is_err());
    // Includes the revision, IDs, messages, runs, and durable receipts.
    assert_eq!(service.export().unwrap(), before);
}

fn write_file(directory: &Path, name: &str, text: &str) -> String {
    let path = directory.join(name);
    std::fs::write(&path, text).unwrap();
    path.canonicalize().unwrap().to_str().unwrap().into()
}

#[test]
fn offline_draft_then_edited_request_uses_frozen_sources_and_current_preferences() {
    let (temp, root, backend, mut service) = fixture();
    service
        .command(
            "save-old-memory",
            Command::SaveMemory {
                id: None,
                expected_revision: None,
                scope: Scope::Global,
                text: "OLD_MEMORY_ONLY".into(),
            },
        )
        .unwrap();
    let source_file = write_file(temp.path(), "original.txt", "保存時の資料");
    let source_id = start(
        &mut service,
        "original-request",
        RunKind::Document,
        Scope::Global,
        "元の文書を作成する",
        vec![source_file.clone()],
    );
    let original = completed(&mut service, &source_id);
    assert!(
        original
            .context
            .input
            .as_ref()
            .unwrap()
            .contains("OLD_MEMORY_ONLY")
    );
    backend.ready.store(false, Ordering::Release);
    let before = service.export().unwrap();
    let draft = service
        .prepare_reuse(&source_id, ReuseMode::Request)
        .unwrap();
    let result = service
        .prepare_reuse(&source_id, ReuseMode::Result)
        .unwrap();
    assert_eq!(draft.objective, original.objective);
    assert_eq!(
        result.reference.unwrap().text,
        service.artifact(&source_id).unwrap()
    );
    assert_eq!(service.export().unwrap(), before);
    assert_eq!(backend.calls(), 1);
    std::fs::remove_file(&source_file).unwrap();

    let memory = service.view().state.memories[0].clone();
    service
        .command(
            "replace-memory",
            Command::SaveMemory {
                id: Some(memory.id),
                expected_revision: Some(memory.revision),
                scope: Scope::Global,
                text: "CURRENT_MEMORY_ONLY".into(),
            },
        )
        .unwrap();
    service
        .command(
            "choose-codex",
            Command::UpdateSettings {
                settings: Settings {
                    agent: AgentKind::Codex,
                    notifications: false,
                },
            },
        )
        .unwrap();
    let added = write_file(temp.path(), "additional.txt", "今回明示的に選んだ資料");
    let intent = Command::StartFromRun {
        source_run_id: source_id.clone(),
        mode: ReuseMode::Request,
        kind: RunKind::Research,
        objective: "編集後の指示で二つの資料を比較する".into(),
        scope: Scope::Global,
        attachments: vec![added],
    };
    assert_refused_without_mutation(&mut service, "offline-submit", intent.clone());
    backend.ready.store(true, Ordering::Release);
    let accepted = service.command("edited-request", intent.clone()).unwrap();
    let new = service.view().state.runs.last().unwrap().clone();
    assert_ne!(new.id, source_id);
    assert_eq!(new.agent, Some(AgentKind::Codex));
    assert_eq!(new.kind, RunKind::Research);
    assert_eq!(
        new.context.context_epoch,
        service.view().state.context_epoch
    );
    assert!(new.context.input.is_none());
    assert_eq!(new.context.attachments.len(), 2);
    assert_eq!(new.context.attachments[0].text, "保存時の資料");
    assert_eq!(new.origin.as_ref().unwrap().run_id, source_id);
    assert_eq!(new.origin.as_ref().unwrap().mode, ReuseMode::Request);
    assert_eq!(
        serde_json::to_value(run(&service, &source_id)).unwrap(),
        serde_json::to_value(original).unwrap()
    );

    completed(&mut service, &new.id);
    let sent = backend.last();
    assert_eq!(sent.plan.agent, AgentKind::Codex);
    let input: serde_json::Value = serde_json::from_str(&sent.input).unwrap();
    assert_eq!(input["objective"], "編集後の指示で二つの資料を比較する");
    assert_eq!(input["shared_sources"][0]["text"], "保存時の資料");
    assert_eq!(input["shared_sources"][1]["text"], "今回明示的に選んだ資料");
    assert!(sent.input.contains("CURRENT_MEMORY_ONLY"));
    assert!(!sent.input.contains("OLD_MEMORY_ONLY"));
    assert!(input["conversation"].as_array().unwrap().is_empty());
    service
        .command(
            "delete-original",
            Command::DeleteRun {
                run_id: source_id.clone(),
            },
        )
        .unwrap();
    drop(service);

    let mut restored = Service::open(root.clone(), backend.clone()).unwrap();
    let before = restored.export().unwrap();
    assert_eq!(
        restored.command("edited-request", intent).unwrap(),
        accepted
    );
    restored.tick();
    assert_eq!(restored.export().unwrap(), before);
    assert_eq!(backend.calls(), 2);
    let disk = Store::open(root).unwrap().load().unwrap();
    assert_eq!(disk.runs.len(), 1);
    assert_eq!(disk.runs[0].context.attachments[0].text, "保存時の資料");
    assert_eq!(disk.runs[0].origin.as_ref().unwrap().run_id, source_id);
}

#[test]
fn an_explicit_large_old_result_survives_history_limits_source_deletion_and_restart() {
    let (temp, root, backend, mut service) = fixture();
    let report = format!(
        "# 完全な報告\n{}\nEND_OF_SELECTED_REPORT",
        "r".repeat(120 * 1024)
    );
    *backend.answer.lock().unwrap() = report.clone();
    let original_file = write_file(
        temp.path(),
        "old-source.txt",
        "結果だけを選んだ時には共有しない",
    );
    let source_id = start(
        &mut service,
        "long-result",
        RunKind::Research,
        Scope::Global,
        "長い調査報告",
        vec![original_file.clone()],
    );
    completed(&mut service, &source_id);
    assert_eq!(service.artifact(&source_id).unwrap(), report);
    *backend.answer.lock().unwrap() = SHORT_REPORT.into();
    for index in 0..13 {
        let id = start(
            &mut service,
            &format!("later-{index}"),
            RunKind::Conversation,
            Scope::Global,
            "別の会話",
            Vec::new(),
        );
        completed(&mut service, &id);
    }
    std::fs::remove_file(original_file).unwrap();
    let draft = service
        .prepare_reuse(&source_id, ReuseMode::Result)
        .unwrap();
    assert!(draft.objective.is_empty());
    assert!(draft.attachments.is_empty());
    assert_eq!(draft.reference.unwrap().text, report);
    let intent = reuse(
        &source_id,
        ReuseMode::Result,
        RunKind::Document,
        Scope::Global,
    );
    let accepted = service.command("use-long-result", intent.clone()).unwrap();
    let new_id = service.view().state.runs.last().unwrap().id.clone();
    completed(&mut service, &new_id);
    let first_input: serde_json::Value = serde_json::from_str(&backend.last().input).unwrap();
    assert_eq!(first_input["conversation"].as_array().unwrap().len(), 12);
    assert_eq!(first_input["referenced_result"]["text"], report);
    assert!(
        first_input["conversation"]
            .as_array()
            .unwrap()
            .iter()
            .all(|pair| pair["run_id"] != source_id)
    );

    service
        .command("result-before-source-deletion", intent.clone())
        .unwrap();
    let independent_id = service.view().state.runs.last().unwrap().id.clone();
    service
        .command(
            "remove-selected-source",
            Command::DeleteRun {
                run_id: source_id.clone(),
            },
        )
        .unwrap();
    assert!(service.artifact(&source_id).is_err());
    Store::open(root.clone())
        .unwrap()
        .load()
        .unwrap()
        .validate()
        .unwrap();
    completed(&mut service, &independent_id);
    let sent = backend.last();
    let input: serde_json::Value = serde_json::from_str(&sent.input).unwrap();
    assert_eq!(input["referenced_result"]["text"], report);
    assert_eq!(input["referenced_result"]["run_id"], source_id);
    assert_eq!(
        input["referenced_result"]["digest"],
        ember::store::digest(report.as_bytes())
    );
    // Deletion invalidates automatic history. It must not remove the exact
    // result the person already selected for the new request.
    assert!(input["conversation"].as_array().unwrap().is_empty());
    assert!(input["shared_sources"].as_array().unwrap().is_empty());
    assert!(!sent.input.contains("結果だけを選んだ時には共有しない"));
    assert_eq!(service.artifact(&new_id).unwrap(), SHORT_REPORT);
    let calls = backend.calls();
    drop(service);

    let mut restored = Service::open(root, backend.clone()).unwrap();
    let before = restored.export().unwrap();
    assert_eq!(
        restored.command("use-long-result", intent).unwrap(),
        accepted
    );
    restored.tick();
    assert_eq!(restored.export().unwrap(), before);
    assert_eq!(backend.calls(), calls);
    assert_eq!(
        run(&restored, &new_id).context.reference.unwrap().text,
        report
    );
    assert_eq!(
        run(&restored, &independent_id)
            .context
            .reference
            .unwrap()
            .text,
        report
    );
}

#[test]
fn a_prepared_draft_cannot_bypass_scope_deletion_or_artifact_validation_at_submission() {
    let (temp, root, backend, mut service) = fixture();
    let source_id = start(
        &mut service,
        "source",
        RunKind::Document,
        Scope::Global,
        "元の文書",
        Vec::new(),
    );
    let source = completed(&mut service, &source_id);
    service
        .prepare_reuse(&source_id, ReuseMode::Result)
        .unwrap();
    let different_scope = Scope::Project {
        root: temp.path().canonicalize().unwrap().to_str().unwrap().into(),
    };
    assert_refused_without_mutation(
        &mut service,
        "wrong-scope",
        reuse(
            &source_id,
            ReuseMode::Result,
            RunKind::Document,
            different_scope,
        ),
    );
    let artifact = source.artifact.unwrap();
    std::fs::write(root.join(&artifact.path), "改変された成果物").unwrap();
    assert!(service.artifact(&source_id).is_err());
    assert_refused_without_mutation(
        &mut service,
        "changed-artifact",
        reuse(
            &source_id,
            ReuseMode::Result,
            RunKind::Document,
            Scope::Global,
        ),
    );
    std::fs::write(root.join(&artifact.path), SHORT_REPORT).unwrap();
    service
        .command(
            "delete-before-submit",
            Command::DeleteRun {
                run_id: source_id.clone(),
            },
        )
        .unwrap();
    for mode in [ReuseMode::Request, ReuseMode::Result] {
        assert_refused_without_mutation(
            &mut service,
            "deleted-source",
            reuse(&source_id, mode, RunKind::Document, Scope::Global),
        );
    }
    assert_eq!(backend.calls(), 1);
}

#[test]
fn an_unconfirmed_change_cannot_be_restarted_through_reuse() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let project = root.join("project");
    std::fs::create_dir(&project).unwrap();
    let scope = Scope::Project {
        root: project.to_str().unwrap().into(),
    };
    let store = Store::open(root.join("ember")).unwrap();
    store
        .commit(
            0,
            &State {
                revision: 1,
                next_id: 100,
                runs: vec![Run {
                    id: "held-run".into(),
                    kind: RunKind::Change,
                    objective: "確認の必要な変更".into(),
                    scope: scope.clone(),
                    context: ContextSnapshot {
                        scope: scope.clone(),
                        ..ContextSnapshot::default()
                    },
                    status: RunStatus::Uncertain,
                    held: true,
                    ..Run::default()
                }],
                ..State::default()
            },
        )
        .unwrap();
    let backend = RecordingBackend::new();
    let mut service = Service::open(store.root().into(), backend.clone()).unwrap();
    for mode in [ReuseMode::Request, ReuseMode::Result] {
        assert!(service.prepare_reuse("held-run", mode).is_err());
        assert_refused_without_mutation(
            &mut service,
            "held-submit",
            reuse("held-run", mode, RunKind::Document, scope.clone()),
        );
    }
    assert_eq!(backend.calls(), 0);
}

#[test]
fn combined_attachment_and_context_budgets_fail_before_receipts_or_runs_are_accepted() {
    let (temp, _root, backend, mut service) = fixture();
    let large = "a".repeat(MAX_ATTACHMENT_BYTES);
    let a = write_file(temp.path(), "a.txt", &large);
    let b = write_file(temp.path(), "b.txt", &large);
    let extra = write_file(temp.path(), "extra.txt", "1");
    let source_id = start(
        &mut service,
        "full-attachments",
        RunKind::Document,
        Scope::Global,
        "二つの資料から文書作成",
        vec![a, b],
    );
    completed(&mut service, &source_id);
    let mut intent = reuse(
        &source_id,
        ReuseMode::Request,
        RunKind::Document,
        Scope::Global,
    );
    if let Command::StartFromRun { attachments, .. } = &mut intent {
        attachments.push(extra);
    }
    assert_refused_without_mutation(&mut service, "combined-files-too-large", intent);

    *backend.answer.lock().unwrap() = "r".repeat(MAX_CONTEXT_BYTES);
    let large_id = start(
        &mut service,
        "maximum-report",
        RunKind::Document,
        Scope::Global,
        "最大の成果物",
        Vec::new(),
    );
    completed(&mut service, &large_id);
    assert_eq!(
        service
            .prepare_reuse(&large_id, ReuseMode::Result)
            .unwrap()
            .reference
            .unwrap()
            .text
            .len(),
        MAX_CONTEXT_BYTES
    );
    assert_refused_without_mutation(
        &mut service,
        "combined-context-too-large",
        reuse(
            &large_id,
            ReuseMode::Result,
            RunKind::Document,
            Scope::Global,
        ),
    );
    assert_eq!(backend.calls(), 2);
}

fn git(repo: &Path, args: &[&str]) {
    let mut command = std::process::Command::new("git");
    for (key, _) in std::env::vars_os() {
        if key.as_encoded_bytes().starts_with(b"GIT_") {
            command.env_remove(key);
        }
    }
    let output = command
        .arg("-C")
        .arg(repo)
        .args([
            "-c",
            "user.name=Ember tests",
            "-c",
            "user.email=ember-tests@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn repository(path: &Path) -> Scope {
    std::fs::create_dir(path).unwrap();
    git(path, &["init", "-q"]);
    std::fs::write(path.join("README.md"), "# Test project\n").unwrap();
    git(path, &["add", "README.md"]);
    git(path, &["commit", "-qm", "initial"]);
    Scope::Project {
        root: path.canonicalize().unwrap().to_str().unwrap().into(),
    }
}

#[test]
fn repeated_changes_use_new_worktrees_and_their_report_keeps_project_identity() {
    let (temp, _root, backend, mut service) = fixture();
    let scope = repository(&temp.path().canonicalize().unwrap().join("project"));
    let source_id = start(
        &mut service,
        "first-change",
        RunKind::Change,
        scope.clone(),
        "変更を確認する",
        Vec::new(),
    );
    let original = completed(&mut service, &source_id);
    let first_target = backend.last().worktree.unwrap();
    let draft = service
        .prepare_reuse(&source_id, ReuseMode::Result)
        .unwrap();
    assert_eq!(draft.kind, RunKind::Document);
    service
        .command(
            "report-from-change",
            reuse(
                &source_id,
                ReuseMode::Result,
                RunKind::Document,
                scope.clone(),
            ),
        )
        .unwrap();
    let report = service.view().state.runs.last().unwrap().clone();
    assert_eq!(report.repository, original.repository);
    assert!(report.worktree.is_none());
    completed(&mut service, &report.id);
    assert!(backend.last().worktree.is_none());

    service
        .command(
            "change-again",
            reuse(&source_id, ReuseMode::Request, RunKind::Change, scope),
        )
        .unwrap();
    let second = service.view().state.runs.last().unwrap().clone();
    assert_ne!(second.id, original.id);
    assert_ne!(second.worktree, original.worktree);
    assert_eq!(second.repository, original.repository);
    assert!(second.worktree_base.is_none());
    completed(&mut service, &second.id);
    let second_target = backend.last().worktree.unwrap();
    assert_ne!(first_target.worktree, second_target.worktree);
    assert!(first_target.worktree.exists());
    assert!(second_target.worktree.exists());
    assert_eq!(
        serde_json::to_value(run(&service, &source_id)).unwrap(),
        serde_json::to_value(original).unwrap()
    );
}

#[test]
fn a_different_linked_repository_at_the_same_scope_is_refused_before_accept_and_dispatch() {
    let (temp, _root, backend, mut service) = fixture();
    let root = temp.path().canonicalize().unwrap();
    let project = root.join("project");
    let scope = repository(&project);
    let other = root.join("other");
    repository(&other);
    let source_id = start(
        &mut service,
        "project-report",
        RunKind::Document,
        scope.clone(),
        "このプロジェクトを調査する",
        Vec::new(),
    );
    let original = completed(&mut service, &source_id);
    assert!(original.repository.is_some());
    service
        .command(
            "queued-before-replacement",
            reuse(
                &source_id,
                ReuseMode::Request,
                RunKind::Research,
                scope.clone(),
            ),
        )
        .unwrap();
    let queued = service.view().state.runs.last().unwrap().id.clone();
    std::fs::rename(&project, root.join("old-project")).unwrap();
    git(
        &other,
        &[
            "worktree",
            "add",
            "--detach",
            project.to_str().unwrap(),
            "HEAD",
        ],
    );
    for (index, kind) in [
        RunKind::Conversation,
        RunKind::Research,
        RunKind::Document,
        RunKind::Change,
    ]
    .into_iter()
    .enumerate()
    {
        assert_refused_without_mutation(
            &mut service,
            &format!("new-repository-{index}"),
            reuse(&source_id, ReuseMode::Request, kind, scope.clone()),
        );
    }
    let refused = ended(&mut service, &queued);
    assert_ne!(refused.status, RunStatus::Completed);
    assert_ne!(refused.status, RunStatus::Canceled);
    assert_eq!(
        backend.calls(),
        1,
        "a queued request must not reach the replacement project"
    );
}
