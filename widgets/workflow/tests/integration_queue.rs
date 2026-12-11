#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use serde_json::Value;
use workflow::adapters::{fs, git};
use workflow::engine::{Effect, Engine, Input};
use workflow::model::{Artifact, ArtifactKind, NodeKind, TargetSnapshot, WorkflowDefinition};

const BRANCH: &str = "factory/unit";

struct Fixture {
    _directory: tempfile::TempDir,
    base: PathBuf,
    repository: PathBuf,
    data: PathBuf,
    root: PathBuf,
}

#[derive(Clone, Copy)]
enum Saved {
    Approved,
    AwaitingApproval,
    Pending,
    WithoutApproval,
}

#[derive(Debug, PartialEq, Eq)]
struct Observed {
    queue: Option<Vec<u8>>,
    refs: String,
    head: String,
    status: String,
    merge_head: Option<String>,
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let base = directory.path().canonicalize().unwrap();
        let repository = base.join("repo");
        std::fs::create_dir(&repository).unwrap();
        let fixture_git = |args: &[&str]| git::command(&repository, args).unwrap();
        fixture_git(&["init", "-q", "--initial-branch=main"]);
        fixture_git(&["config", "user.name", "Integration Test"]);
        fixture_git(&["config", "user.email", "integration@example.invalid"]);
        fixture_git(&["config", "commit.gpgsign", "false"]);
        std::fs::write(repository.join("README.md"), "fixture\n").unwrap();
        fixture_git(&["add", "README.md"]);
        fixture_git(&["commit", "-qm", "fixture"]);
        fixture_git(&["checkout", "-q", "-b", BRANCH]);
        let data = if cfg!(target_os = "macos") {
            base.join("home")
        } else {
            base.join("data")
        };
        let data_dir = if cfg!(target_os = "macos") {
            data.join("Library/Application Support")
        } else {
            data.clone()
        };
        let root = data_dir
            .join("noa/workflows")
            .join(fs::hash(repository.as_os_str().as_encoded_bytes()));
        Self {
            _directory: directory,
            base,
            repository,
            data,
            root,
        }
    }

    fn git(&self, args: &[&str]) -> String {
        git::text(&self.repository, args).unwrap()
    }

    fn head(&self) -> String {
        git::head(&self.repository).unwrap()
    }

    fn branch_tip(&self) -> String {
        self.git(&["rev-parse", &format!("refs/heads/{BRANCH}")])
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_workflow-control"));
        command.current_dir(&self.repository);
        if cfg!(target_os = "macos") {
            command.env("HOME", &self.data);
        } else {
            command.env("XDG_DATA_HOME", &self.data);
        }
        command
    }

    fn commit_on(&self, branch: &str, file: &str, content: &str) -> String {
        self.git(&["checkout", "-q", branch]);
        std::fs::write(self.repository.join(file), content).unwrap();
        self.git(&["add", file]);
        self.git(&["commit", "-qm", &format!("change {file}")]);
        let tip = self.head();
        self.git(&["checkout", "-q", BRANCH]);
        tip
    }

    fn run_branch(&self, id: &str, file: &str, content: &str) -> TargetSnapshot {
        let base = self.git(&["rev-parse", "main"]);
        let branch = format!("noa-workflow/{id}");
        self.git(&["branch", &branch, &base]);
        TargetSnapshot {
            base_sha: base,
            head_sha: self.commit_on(&branch, file, content),
            dirty_digest: fs::hash(&[]),
        }
    }

    fn save_run(&self, id: &str, target: TargetSnapshot, saved: Saved) {
        let mut definition = WorkflowDefinition::standard();
        definition.nodes.retain(|node| match saved {
            Saved::WithoutApproval => {
                !matches!(node.kind, NodeKind::Approval | NodeKind::PullRequest)
            }
            _ => node.kind != NodeKind::PullRequest,
        });
        let kept: Vec<_> = definition
            .nodes
            .iter()
            .map(|node| node.id.clone())
            .collect();
        definition
            .edges
            .retain(|edge| kept.contains(&edge.from) && kept.contains(&edge.to));
        let mut engine = Engine::new(
            id.into(),
            definition,
            self.repository.clone(),
            format!("Objective for {id}"),
            target,
            1,
        )
        .unwrap();
        if !matches!(saved, Saved::Pending) {
            let mut effects: VecDeque<_> = engine.handle(Input::Start { now: 2 }).unwrap().into();
            while let Some(effect) = effects.pop_front() {
                let Effect::Execute {
                    node,
                    attempt,
                    target,
                    ..
                } = effect
                else {
                    continue;
                };
                let mut artifact = Artifact::new(node.kind.output_kind(), target.digest(), "done");
                if artifact.kind == ArtifactKind::Evidence {
                    artifact.data = serde_json::json!({"passed": true});
                }
                effects.extend(
                    engine
                        .handle(Input::Completed {
                            node_id: node.id.clone(),
                            attempt,
                            outputs: vec![artifact],
                            target: None,
                            now: 3,
                        })
                        .unwrap(),
                );
            }
        }
        if matches!(saved, Saved::Approved) {
            let digest = engine.approval_digest("approval").unwrap();
            let current_target = engine.run().target.clone();
            engine
                .handle(Input::Approve {
                    node_id: "approval".into(),
                    digest,
                    current_target,
                    now: 4,
                })
                .unwrap();
        }
        let run = engine.into_run();
        fs::write_json(&self.root.join("runs").join(id).join("run.json"), &run).unwrap();
    }

    fn approved_run(&self, id: &str, file: &str, content: &str) -> TargetSnapshot {
        let target = self.run_branch(id, file, content);
        self.save_run(id, target.clone(), Saved::Approved);
        target
    }

    fn enqueue(&self, id: &str) -> Output {
        self.command()
            .args(["enqueue", "--branch", BRANCH, "--run-id", id])
            .output()
            .unwrap()
    }

    fn integrate(&self, check: &[&str]) -> Output {
        self.command()
            .args(["integrate", "--branch", BRANCH, "--"])
            .args(check)
            .output()
            .unwrap()
    }

    fn queue_dir(&self) -> PathBuf {
        self.root
            .join("integration")
            .join(fs::hash(BRANCH.as_bytes()))
    }

    fn queue_bytes(&self) -> Option<Vec<u8>> {
        std::fs::read(self.queue_dir().join("queue.json")).ok()
    }

    fn observe(&self) -> Observed {
        Observed {
            queue: self.queue_bytes(),
            refs: self.git(&["for-each-ref", "--format=%(refname) %(objectname)"]),
            head: self.git(&["symbolic-ref", "-q", "HEAD"]),
            status: self.git(&["status", "--porcelain=v1"]),
            merge_head: git::merge_head(&self.repository).unwrap(),
        }
    }

    fn assert_clean_at(&self, head: &str) {
        assert_eq!(self.branch_tip(), head);
        assert_eq!(self.head(), head);
        assert_eq!(
            self.git(&["status", "--porcelain=v1", "--untracked-files=no"]),
            ""
        );
        assert_eq!(git::merge_head(&self.repository).unwrap(), None);
    }
}

fn success(output: Output) -> Value {
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let response: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        response["protocol_version"],
        workflow::service::PROTOCOL_VERSION
    );
    response
}

fn refused(output: Output, code: &str) -> Value {
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let response: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        response["protocol_version"],
        workflow::service::PROTOCOL_VERSION
    );
    assert_eq!(response["error"]["code"], code, "{response}");
    response
}

fn returned(response: &Value, reason: &str) {
    assert_eq!(response["outcome"], "returned", "{response}");
    assert_eq!(response["entry"]["state"], "returned", "{response}");
    assert_eq!(response["entry"]["reason"], reason, "{response}");
}

#[test]
fn a_passing_check_lands_one_merge_commit_of_the_old_head_and_the_tip() {
    let fixture = Fixture::new();
    let target = fixture.approved_run("run-green", "green.txt", "green\n");
    let before = fixture.head();

    let enqueued = success(fixture.enqueue("run-green"));
    assert_eq!(enqueued["replayed"], false);
    assert_eq!(enqueued["position"], 1);
    let entry = &enqueued["entry"];
    assert_eq!(entry["seq"], 1);
    assert_eq!(entry["run_id"], "run-green");
    assert_eq!(entry["source_branch"], "noa-workflow/run-green");
    assert_eq!(entry["tip_sha"], target.head_sha);
    assert_eq!(entry["base_sha"], target.base_sha);
    assert_eq!(entry["state"], "waiting");
    assert!(entry["enqueued_at"].as_u64().unwrap() > 0);

    let response = success(fixture.integrate(&["sh", "-c", "echo checked; test -f green.txt"]));
    assert_eq!(response["outcome"], "merged", "{response}");
    assert_eq!(response["waiting"], 0);
    let entry = &response["entry"];
    assert_eq!(entry["state"], "merged");
    assert_eq!(entry["already_merged"], false);
    assert_eq!(entry["head_before"], before);
    let merge = fixture.head();
    assert_eq!(entry["merge_commit"], merge);
    assert_eq!(fixture.branch_tip(), merge);
    assert_eq!(
        git::parents(&fixture.repository, &merge).unwrap(),
        [before, target.head_sha]
    );
    assert_eq!(
        fixture.git(&["log", "-1", "--format=%s"]),
        format!("Merge branch 'noa-workflow/run-green' into {BRANCH}")
    );
    assert_eq!(entry["check"]["exit_code"], 0);
    assert_eq!(
        entry["check"]["argv"],
        serde_json::json!(["sh", "-c", "echo checked; test -f green.txt"])
    );
    let log = PathBuf::from(entry["check"]["log"].as_str().unwrap());
    assert_eq!(log, fixture.queue_dir().join("1-run-green.check.log"));
    assert_eq!(std::fs::read_to_string(&log).unwrap(), "checked\n");
    fixture.assert_clean_at(&merge);

    let listed = success(
        fixture
            .command()
            .args(["queue", "--branch", BRANCH])
            .output()
            .unwrap(),
    );
    assert_eq!(listed["branch"], BRANCH);
    assert_eq!(listed["queue_dir"], serde_json::json!(fixture.queue_dir()));
    assert_eq!(listed["entries"], serde_json::json!([entry]));

    let idle = success(fixture.integrate(&["false"]));
    assert_eq!(idle["outcome"], "idle");
    assert!(idle["entry"].is_null());
    assert_eq!(idle["waiting"], 0);
    assert_eq!(fixture.head(), merge);
}

#[test]
fn a_failing_check_returns_the_entry_and_leaves_the_branch_where_it_was() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new();
    fixture.approved_run("run-red", "red.txt", "red\n");
    let before = fixture.head();
    success(fixture.enqueue("run-red"));

    let response = success(fixture.integrate(&[
        "sh",
        "-c",
        "echo out; echo broken >&2; test -f red.txt && exit 3",
    ]));
    returned(&response, "check_failed");
    let entry = &response["entry"];
    assert_eq!(entry["check"]["exit_code"], 3);
    assert!(entry["merge_commit"].is_null());
    assert_eq!(entry["head_before"], before);
    assert!(entry["check"]["duration_ms"].is_u64());
    let log = PathBuf::from(entry["check"]["log"].as_str().unwrap());
    let text = std::fs::read_to_string(&log).unwrap();
    assert!(
        text.contains("out\n") && text.contains("broken\n"),
        "{text}"
    );
    assert_eq!(
        std::fs::metadata(&log).unwrap().permissions().mode() & 0o777,
        0o600
    );
    fixture.assert_clean_at(&before);
    assert!(!fixture.repository.join("red.txt").exists());
}

#[test]
fn a_conflicting_change_is_returned_with_its_paths_without_running_the_check() {
    let fixture = Fixture::new();
    fixture.approved_run("run-conflict", "README.md", "from the run\n");
    let before = fixture.commit_on(BRANCH, "README.md", "from the branch\n");
    success(fixture.enqueue("run-conflict"));
    let marker = fixture.base.join("check-ran");

    let response = success(fixture.integrate(&["touch", marker.to_str().unwrap()]));
    returned(&response, "conflict");
    assert_eq!(
        response["entry"]["conflicts"],
        serde_json::json!(["README.md"])
    );
    assert!(response["entry"]["check"].is_null());
    assert!(!marker.exists());
    fixture.assert_clean_at(&before);
    assert_eq!(
        std::fs::read_to_string(fixture.repository.join("README.md")).unwrap(),
        "from the branch\n"
    );
}

#[test]
fn empty_changed_uncommitted_and_already_merged_runs_are_decided_without_a_merge() {
    let fixture = Fixture::new();
    let base = fixture.git(&["rev-parse", "main"]);
    fixture.git(&["branch", "noa-workflow/run-empty", &base]);
    fixture.save_run(
        "run-empty",
        TargetSnapshot {
            base_sha: base.clone(),
            head_sha: base.clone(),
            dirty_digest: fs::hash(&[]),
        },
        Saved::Approved,
    );
    fixture.approved_run("run-moved", "moved.txt", "first\n");
    let mut dirty = fixture.run_branch("run-dirty", "dirty.txt", "dirty\n");
    dirty.dirty_digest = fs::hash(b"uncommitted bytes");
    fixture.save_run("run-dirty", dirty, Saved::Approved);
    let merged = fixture.approved_run("run-merged", "merged.txt", "merged\n");
    for id in ["run-empty", "run-moved", "run-dirty", "run-merged"] {
        success(fixture.enqueue(id));
    }
    let moved_tip = fixture.commit_on("noa-workflow/run-moved", "moved.txt", "second\n");
    fixture.git(&[
        "merge",
        "-q",
        "--no-ff",
        "-m",
        "manual",
        "noa-workflow/run-merged",
    ]);
    let before = fixture.head();
    let marker = fixture.base.join("check-ran");
    let check = ["touch", marker.to_str().unwrap()];

    let response = success(fixture.integrate(&check));
    assert_eq!(response["entry"]["run_id"], "run-empty");
    returned(&response, "empty");
    assert_eq!(response["waiting"], 3);

    let response = success(fixture.integrate(&check));
    assert_eq!(response["entry"]["run_id"], "run-moved");
    returned(&response, "tip_changed");
    assert_eq!(response["entry"]["source_tip"], moved_tip);

    let response = success(fixture.integrate(&check));
    assert_eq!(response["entry"]["run_id"], "run-dirty");
    returned(&response, "uncommitted");

    let response = success(fixture.integrate(&check));
    assert_eq!(response["outcome"], "merged");
    assert_eq!(response["entry"]["run_id"], "run-merged");
    assert_eq!(response["entry"]["already_merged"], true);
    assert!(response["entry"]["merge_commit"].is_null());
    assert_eq!(response["waiting"], 0);
    assert!(git::is_ancestor(&fixture.repository, &merged.head_sha, &before).unwrap());

    assert!(!marker.exists());
    fixture.assert_clean_at(&before);
}

#[test]
fn each_call_handles_one_entry_in_order_and_a_returned_one_does_not_block_the_next() {
    let fixture = Fixture::new();
    fixture.approved_run("run-first", "first.txt", "first\n");
    let second = fixture.approved_run("run-second", "second.txt", "second\n");
    assert_eq!(success(fixture.enqueue("run-first"))["position"], 1);
    assert_eq!(success(fixture.enqueue("run-second"))["position"], 2);
    let before = fixture.head();
    let check = ["test", "-f", "second.txt"];

    let response = success(fixture.integrate(&check));
    assert_eq!(response["entry"]["run_id"], "run-first");
    returned(&response, "check_failed");
    assert_eq!(response["waiting"], 1);
    fixture.assert_clean_at(&before);

    let response = success(fixture.integrate(&check));
    assert_eq!(response["entry"]["run_id"], "run-second");
    assert_eq!(response["entry"]["seq"], 2);
    assert_eq!(response["outcome"], "merged");
    assert_eq!(response["waiting"], 0);
    assert_eq!(
        git::parents(&fixture.repository, &fixture.head()).unwrap(),
        [before, second.head_sha]
    );
    assert!(!fixture.repository.join("first.txt").exists());
}

fn count(path: &Path) -> u32 {
    std::fs::read_to_string(path)
        .map(|text| text.trim().parse().unwrap())
        .unwrap_or(0)
}

const KILL_ON_FIRST_CHECK: &str = r#"n=$(( $(cat "$1" 2>/dev/null || echo 0) + 1 )); echo "$n" > "$1"; if [ "$n" -eq 1 ]; then kill -9 "$PPID"; fi; exit 0"#;

fn interrupted(fixture: &Fixture, counter: &Path) -> (String, TargetSnapshot) {
    let target = fixture.approved_run("run-killed", "killed.txt", "killed\n");
    success(fixture.enqueue("run-killed"));
    let before = fixture.head();
    let output = fixture.integrate(&[
        "sh",
        "-c",
        KILL_ON_FIRST_CHECK,
        "check",
        counter.to_str().unwrap(),
    ]);
    assert_eq!(output.status.code(), None, "{output:?}");
    assert_eq!(count(counter), 1);
    let listed = success(
        fixture
            .command()
            .args(["queue", "--branch", BRANCH])
            .output()
            .unwrap(),
    );
    assert_eq!(listed["entries"][0]["state"], "checking");
    assert_eq!(listed["entries"][0]["head_before"], before);
    assert_eq!(
        git::merge_head(&fixture.repository).unwrap(),
        Some(target.head_sha.clone())
    );
    assert_eq!(fixture.branch_tip(), before);
    (before, target)
}

#[test]
fn a_call_killed_during_its_check_is_resumed_by_rechecking_the_same_merge() {
    let fixture = Fixture::new();
    let counter = fixture.base.join("checks");
    let (before, target) = interrupted(&fixture, &counter);

    let response = success(fixture.integrate(&[
        "sh",
        "-c",
        KILL_ON_FIRST_CHECK,
        "check",
        counter.to_str().unwrap(),
    ]));
    assert_eq!(response["outcome"], "merged", "{response}");
    assert_eq!(count(&counter), 2);
    let merge = fixture.head();
    assert_eq!(response["entry"]["merge_commit"], merge);
    assert_eq!(
        git::parents(&fixture.repository, &merge).unwrap(),
        [before.clone(), target.head_sha]
    );
    assert_eq!(
        fixture.git(&["rev-list", "--count", &format!("{before}..{merge}")]),
        "2"
    );
    fixture.assert_clean_at(&merge);
}

#[test]
fn a_merge_committed_before_the_queue_was_saved_is_marked_merged_without_a_check() {
    let fixture = Fixture::new();
    let counter = fixture.base.join("checks");
    let (before, target) = interrupted(&fixture, &counter);
    fixture.git(&["commit", "--no-edit", "-q"]);
    let merge = fixture.head();

    let response = success(fixture.integrate(&["false"]));
    assert_eq!(response["outcome"], "merged", "{response}");
    assert_eq!(response["entry"]["merge_commit"], merge);
    assert_eq!(response["entry"]["already_merged"], false);
    assert_eq!(count(&counter), 1);
    assert_eq!(
        git::parents(&fixture.repository, &merge).unwrap(),
        [before, target.head_sha]
    );
    fixture.assert_clean_at(&merge);
}

#[test]
fn a_check_past_its_timeout_is_killed_with_its_process_group_and_returned() {
    let fixture = Fixture::new();
    fixture.approved_run("run-slow", "slow.txt", "slow\n");
    success(fixture.enqueue("run-slow"));
    let before = fixture.head();
    let pid_file = fixture.base.join("sleeper.pid");
    let started = Instant::now();
    let response = success(
        fixture
            .command()
            .args([
                "integrate",
                "--branch",
                BRANCH,
                "--check-timeout-secs",
                "1",
                "--",
                "sh",
                "-c",
                r#"sleep 60 & echo $! > "$1"; wait"#,
                "check",
                pid_file.to_str().unwrap(),
            ])
            .output()
            .unwrap(),
    );
    assert!(started.elapsed() < Duration::from_secs(30));
    returned(&response, "check_timeout");
    assert!(response["entry"]["check"]["exit_code"].is_null());
    assert!(response["entry"]["check"]["duration_ms"].as_u64().unwrap() >= 1000);
    fixture.assert_clean_at(&before);
    let sleeper = std::fs::read_to_string(&pid_file).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while Command::new("kill")
        .args(["-0", sleeper.trim()])
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap()
        .success()
    {
        assert!(
            Instant::now() < deadline,
            "the check's child is still running"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn enqueue_admits_only_approved_succeeded_runs_and_replays_a_queued_one() {
    let fixture = Fixture::new();
    for (id, saved) in [
        ("run-pending", Saved::Pending),
        ("run-waiting", Saved::AwaitingApproval),
        ("run-unapproved", Saved::WithoutApproval),
    ] {
        let target = fixture.run_branch(id, &format!("{id}.txt"), "x\n");
        fixture.save_run(id, target, saved);
    }
    for id in [
        "run-pending",
        "run-waiting",
        "run-unapproved",
        "run-unknown",
    ] {
        refused(fixture.enqueue(id), "invalid_request");
        assert_eq!(fixture.queue_bytes(), None, "{id}");
    }
    refused(fixture.enqueue("../outside"), "invalid_request");

    fixture.approved_run("run-approved", "approved.txt", "approved\n");
    let first = success(fixture.enqueue("run-approved"));
    let saved = fixture.queue_bytes().unwrap();
    let replay = success(fixture.enqueue("run-approved"));
    assert_eq!(replay["replayed"], true);
    assert_eq!(replay["entry"], first["entry"]);
    assert_eq!(replay["position"], 1);
    assert_eq!(fixture.queue_bytes().unwrap(), saved);

    success(fixture.integrate(&["true"]));
    let finished = success(fixture.enqueue("run-approved"));
    assert_eq!(finished["replayed"], true);
    assert_eq!(finished["entry"]["state"], "merged");
    assert_eq!(finished["position"], 0);
    let listed = success(
        fixture
            .command()
            .args(["queue", "--branch", BRANCH])
            .output()
            .unwrap(),
    );
    assert_eq!(listed["entries"].as_array().unwrap().len(), 1);
}

#[test]
fn refusals_leave_the_queue_branch_and_checkout_unchanged() {
    let fixture = Fixture::new();
    fixture.approved_run("run-held", "held.txt", "held\n");
    success(fixture.enqueue("run-held"));
    let marker = fixture.base.join("check-ran");
    let check = ["touch", marker.to_str().unwrap()];

    fixture.git(&["checkout", "-q", "main"]);
    let before = fixture.observe();
    refused(fixture.integrate(&check), "conflict");
    assert_eq!(fixture.observe(), before);
    fixture.git(&["checkout", "-q", BRANCH]);

    std::fs::write(fixture.repository.join("README.md"), "edited\n").unwrap();
    let before = fixture.observe();
    refused(fixture.integrate(&check), "conflict");
    assert_eq!(fixture.observe(), before);
    fixture.git(&["checkout", "-q", "--", "README.md"]);

    fixture.git(&["branch", "foreign", "main"]);
    fixture.commit_on("foreign", "foreign.txt", "foreign\n");
    fixture.git(&["merge", "-q", "--no-ff", "--no-commit", "foreign"]);
    let before = fixture.observe();
    assert!(before.merge_head.is_some());
    refused(fixture.integrate(&check), "conflict");
    assert_eq!(fixture.observe(), before);
    fixture.git(&["merge", "--abort"]);

    let lease =
        workflow::adapters::fs::Lease::try_acquire(&fixture.queue_dir().join("integrate.lock"))
            .unwrap()
            .unwrap();
    let before = fixture.observe();
    refused(fixture.integrate(&check), "conflict");
    assert_eq!(fixture.observe(), before);
    drop(lease);

    fixture.git(&[
        "symbolic-ref",
        "refs/remotes/origin/HEAD",
        "refs/remotes/origin/trunk",
    ]);
    fixture.git(&["branch", "trunk", "main"]);
    let before = fixture.observe();
    for branch in ["main", "master", "trunk", "a..b", "missing/branch"] {
        let mut outputs = vec![
            fixture
                .command()
                .args(["enqueue", "--branch", branch, "--run-id", "run-held"])
                .output()
                .unwrap(),
            fixture
                .command()
                .args(["integrate", "--branch", branch, "--", "true"])
                .output()
                .unwrap(),
        ];
        if branch != "missing/branch" {
            outputs.push(
                fixture
                    .command()
                    .args(["queue", "--branch", branch])
                    .output()
                    .unwrap(),
            );
        }
        for output in outputs {
            refused(output, "invalid_request");
        }
        assert_eq!(fixture.observe(), before, "{branch}");
    }
    assert!(!marker.exists());

    let response = success(fixture.integrate(&["true"]));
    assert_eq!(response["outcome"], "merged");
}

#[test]
fn an_absent_queue_is_empty_and_a_foreign_or_broken_one_is_never_overwritten() {
    let fixture = Fixture::new();
    let listed = success(
        fixture
            .command()
            .args(["queue", "--branch", BRANCH])
            .output()
            .unwrap(),
    );
    assert_eq!(listed["entries"], serde_json::json!([]));
    assert_eq!(listed["queue_dir"], serde_json::json!(fixture.queue_dir()));
    assert!(!fixture.data.exists());
    let idle = success(fixture.integrate(&["true"]));
    assert_eq!(idle["outcome"], "idle");
    assert!(!fixture.data.exists());

    fixture.approved_run("run-guarded", "guarded.txt", "guarded\n");
    success(fixture.enqueue("run-guarded"));
    let path = fixture.queue_dir().join("queue.json");
    let valid: Value = serde_json::from_slice(&fixture.queue_bytes().unwrap()).unwrap();
    let mut other_branch = valid.clone();
    other_branch["branch"] = serde_json::json!("factory/other");
    let mut other_repository = valid.clone();
    other_repository["repository"] = serde_json::json!(fixture.base.join("other"));
    let mut unknown = valid;
    unknown["note"] = serde_json::json!("extra");
    for damaged in [
        serde_json::to_vec(&other_branch).unwrap(),
        serde_json::to_vec(&other_repository).unwrap(),
        serde_json::to_vec(&unknown).unwrap(),
        b"{truncated".to_vec(),
    ] {
        std::fs::write(&path, &damaged).unwrap();
        let before = fixture.observe();
        refused(fixture.enqueue("run-guarded"), "unavailable");
        refused(fixture.integrate(&["true"]), "unavailable");
        refused(
            fixture
                .command()
                .args(["queue", "--branch", BRANCH])
                .output()
                .unwrap(),
            "unavailable",
        );
        assert_eq!(fixture.observe(), before);
    }
}
