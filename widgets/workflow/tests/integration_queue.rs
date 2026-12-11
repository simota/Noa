#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;
use workflow::adapters::{fs, git};
use workflow::engine::{Effect, Engine, Input};
use workflow::integration::{ENQUEUE_LIMIT_BYTES, EntryState, Queue};
use workflow::model::{Artifact, ArtifactKind, NodeKind, TargetSnapshot, WorkflowDefinition};

const BRANCH: &str = "factory/unit";

struct Fixture {
    _directory: tempfile::TempDir,
    base: PathBuf,
    repository: PathBuf,
    author: PathBuf,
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
        std::fs::write(repository.join(".gitignore"), "*.ignored\n").unwrap();
        fixture_git(&["add", "README.md", ".gitignore"]);
        fixture_git(&["commit", "-qm", "fixture"]);
        fixture_git(&["checkout", "-q", "-b", BRANCH]);
        let author = base.join("author");
        fixture_git(&[
            "worktree",
            "add",
            "-q",
            "--detach",
            author.to_str().unwrap(),
            "main",
        ]);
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
            author,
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
        let checked_out =
            git::symbolic_head(&self.repository).unwrap() == Some(format!("refs/heads/{branch}"));
        let place = if checked_out {
            &self.repository
        } else {
            &self.author
        };
        let place_git = |args: &[&str]| git::text(place, args).unwrap();
        if !checked_out {
            place_git(&["checkout", "-q", branch]);
        }
        std::fs::write(place.join(file), content).unwrap();
        place_git(&["add", "-f", file]);
        place_git(&["commit", "-qm", &format!("change {file}")]);
        let tip = git::head(place).unwrap();
        if !checked_out {
            place_git(&["checkout", "-q", "--detach"]);
        }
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
        self.save_run_of(&self.repository, id, target, saved);
    }

    fn state_root_of(&self, checkout: &Path) -> PathBuf {
        self.root
            .parent()
            .unwrap()
            .join(fs::hash(checkout.as_os_str().as_encoded_bytes()))
    }

    fn save_run_of(&self, checkout: &Path, id: &str, target: TargetSnapshot, saved: Saved) {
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
            checkout.to_owned(),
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
        fs::write_json(
            &self
                .state_root_of(checkout)
                .join("runs")
                .join(id)
                .join("run.json"),
            &run,
        )
        .unwrap();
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

    fn enqueue_saved_by(&self, checkout: &Path, id: &str) -> Output {
        self.command()
            .args(["enqueue", "--branch", BRANCH, "--run-id", id, "--run-repo"])
            .arg(checkout)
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

    fn listing(&self) -> Value {
        success(
            self.command()
                .args(["queue", "--branch", BRANCH])
                .output()
                .unwrap(),
        )
    }

    fn entry(&self) -> Value {
        self.listing()["entries"][0].clone()
    }

    fn queue_dir(&self) -> PathBuf {
        self.root
            .join("integration")
            .join(fs::hash(BRANCH.as_bytes()))
    }

    fn owned_worktree(&self) -> PathBuf {
        self.queue_dir().join("worktree")
    }

    fn queue_bytes(&self) -> Option<Vec<u8>> {
        std::fs::read(self.queue_dir().join("queue.json")).ok()
    }

    fn checkout_status(&self) -> String {
        self.git(&["status", "--porcelain=v1", "--ignored"])
    }

    fn observe(&self) -> Observed {
        Observed {
            queue: self.queue_bytes(),
            refs: self.git(&["for-each-ref", "--format=%(refname) %(objectname)"]),
            head: self.git(&["rev-parse", "HEAD"]),
            status: self.checkout_status(),
            merge_head: git::merge_head(&self.repository).unwrap(),
        }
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

fn message(response: &Value) -> &str {
    response["error"]["message"].as_str().unwrap()
}

fn returned(response: &Value, reason: &str) {
    assert_eq!(response["outcome"], "returned", "{response}");
    assert_eq!(response["entry"]["state"], "returned", "{response}");
    assert_eq!(response["entry"]["reason"], reason, "{response}");
}

fn alive(pid: &str) -> bool {
    Command::new("kill")
        .args(["-0", pid])
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success()
}

fn wait_until_dead(pid: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while alive(pid) {
        assert!(Instant::now() < deadline, "process {pid} is still running");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn wait_for_line(path: &Path) -> String {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(text) = std::fs::read_to_string(path)
            && text.ends_with('\n')
        {
            return text.trim().to_owned();
        }
        assert!(
            Instant::now() < deadline,
            "{} never appeared",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_passing_check_publishes_its_candidate_merge_of_the_old_tip_and_the_run() {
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
    assert_eq!(entry["attempt"], 0);
    assert!(entry["enqueued_at"].as_u64().unwrap() > 0);

    let check = [
        "sh",
        "-c",
        r#"test -z "${GIT_DIR+x}${GIT_WORK_TREE+x}${GIT_INDEX_FILE+x}" && pwd -P && test -f green.txt"#,
    ];
    let response = success(
        fixture
            .command()
            .env("GIT_DIR", fixture.base.join("elsewhere"))
            .env("GIT_WORK_TREE", fixture.base.join("elsewhere"))
            .env("GIT_INDEX_FILE", fixture.base.join("index"))
            .args(["integrate", "--branch", BRANCH, "--"])
            .args(check)
            .output()
            .unwrap(),
    );
    assert_eq!(response["outcome"], "merged", "{response}");
    assert_eq!(response["waiting"], 0);
    let entry = &response["entry"];
    assert_eq!(entry["state"], "merged");
    assert_eq!(entry["already_merged"], false);
    assert_eq!(entry["head_before"], before);
    assert_eq!(entry["attempt"], 1);
    let merge = fixture.branch_tip();
    assert_eq!(entry["merge_commit"], merge);
    assert_eq!(entry["candidate"], merge);
    assert_eq!(fixture.head(), merge);
    assert_eq!(
        git::parents(&fixture.repository, &merge).unwrap(),
        [before, target.head_sha]
    );
    assert_eq!(
        fixture.git(&["log", "-1", "--format=%s", &merge]),
        format!("Merge branch 'noa-workflow/run-green' into {BRANCH}")
    );
    assert_eq!(entry["check"]["exit_code"], 0);
    assert_eq!(entry["check"]["passed"], true);
    assert_eq!(entry["check"]["argv"], serde_json::json!(check));
    let log = PathBuf::from(entry["check"]["log"].as_str().unwrap());
    assert_eq!(log, fixture.queue_dir().join("1-run-green.check.1.log"));
    assert_eq!(
        std::fs::read_to_string(&log).unwrap().trim(),
        fixture
            .owned_worktree()
            .canonicalize()
            .unwrap()
            .to_str()
            .unwrap()
    );
    assert_eq!(fixture.checkout_status(), "");
    assert!(!fixture.queue_dir().join("check.pgid").exists());

    let listed = fixture.listing();
    assert_eq!(listed["branch"], BRANCH);
    assert_eq!(listed["queue_dir"], serde_json::json!(fixture.queue_dir()));
    assert_eq!(listed["entries"], serde_json::json!([entry]));

    let idle = success(fixture.integrate(&["false"]));
    assert_eq!(idle["outcome"], "idle");
    assert!(idle["entry"].is_null());
    assert_eq!(idle["waiting"], 0);
    assert_eq!(fixture.branch_tip(), merge);
}

#[test]
fn a_failing_check_returns_the_entry_and_leaves_the_branch_and_checkout_alone() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new();
    fixture.approved_run("run-red", "red.txt", "red\n");
    success(fixture.enqueue("run-red"));
    let before = fixture.observe();
    let tip = fixture.branch_tip();

    let response = success(fixture.integrate(&[
        "sh",
        "-c",
        "echo out; echo broken >&2; test -f red.txt && exit 3",
    ]));
    returned(&response, "check_failed");
    let entry = &response["entry"];
    assert_eq!(entry["check"]["exit_code"], 3);
    assert_eq!(entry["check"]["passed"], false);
    assert!(entry["merge_commit"].is_null());
    assert_eq!(entry["head_before"], tip);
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
    let after = fixture.observe();
    assert_eq!(after.refs, before.refs);
    assert_eq!(after.head, before.head);
    assert_eq!(after.status, before.status);
    assert_eq!(after.merge_head, None);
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
    assert_eq!(fixture.branch_tip(), before);
    assert_eq!(fixture.checkout_status(), "");
    assert_eq!(git::merge_head(&fixture.repository).unwrap(), None);
    assert_eq!(git::merge_head(&fixture.owned_worktree()).unwrap(), None);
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
    let before = fixture.branch_tip();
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
    assert_eq!(fixture.branch_tip(), before);
    assert!(!fixture.owned_worktree().exists());
}

#[test]
fn each_call_handles_one_entry_in_order_and_a_returned_one_does_not_block_the_next() {
    let fixture = Fixture::new();
    fixture.approved_run("run-first", "first.txt", "first\n");
    let second = fixture.approved_run("run-second", "second.txt", "second\n");
    assert_eq!(success(fixture.enqueue("run-first"))["position"], 1);
    assert_eq!(success(fixture.enqueue("run-second"))["position"], 2);
    let before = fixture.branch_tip();
    let check = ["test", "-f", "second.txt"];

    let response = success(fixture.integrate(&check));
    assert_eq!(response["entry"]["run_id"], "run-first");
    returned(&response, "check_failed");
    assert_eq!(response["waiting"], 1);
    assert_eq!(fixture.branch_tip(), before);
    let owned = fixture.owned_worktree();
    fixture.git(&["worktree", "remove", "--force", owned.to_str().unwrap()]);
    assert!(!owned.exists());

    let response = success(fixture.integrate(&check));
    assert_eq!(response["entry"]["run_id"], "run-second");
    assert_eq!(response["entry"]["seq"], 2);
    assert_eq!(response["outcome"], "merged");
    assert_eq!(response["waiting"], 0);
    assert_eq!(
        git::parents(&fixture.repository, &fixture.branch_tip()).unwrap(),
        [before, second.head_sha]
    );
    assert!(!fixture.repository.join("first.txt").exists());
    assert!(!fixture.owned_worktree().join("first.txt").exists());
}

#[test]
fn a_check_that_changes_the_candidate_is_returned_and_never_published() {
    let fixture = Fixture::new();
    fixture.approved_run("run-edits", "edits.txt", "edits\n");
    fixture.approved_run("run-commits", "commits.txt", "commits\n");
    success(fixture.enqueue("run-edits"));
    success(fixture.enqueue("run-commits"));
    let before = fixture.branch_tip();

    let response = success(fixture.integrate(&["sh", "-c", "echo fixed >> README.md"]));
    assert_eq!(response["entry"]["run_id"], "run-edits");
    returned(&response, "check_changed_tree");
    assert_eq!(response["entry"]["check"]["exit_code"], 0);
    assert_eq!(response["entry"]["check"]["passed"], false);
    assert_eq!(fixture.branch_tip(), before);

    let response = success(fixture.integrate(&[
        "git",
        "commit",
        "-q",
        "--allow-empty",
        "-m",
        "made by the check",
    ]));
    assert_eq!(response["entry"]["run_id"], "run-commits");
    returned(&response, "check_changed_tree");
    assert_eq!(fixture.branch_tip(), before);
    assert_eq!(fixture.checkout_status(), "");
}

fn count(path: &Path) -> u32 {
    std::fs::read_to_string(path)
        .map(|text| text.trim().parse().unwrap())
        .unwrap_or(0)
}

const KILL_ON_FIRST_CHECK: &str = r#"n=$(( $(cat "$1" 2>/dev/null || echo 0) + 1 )); echo "$n" > "$1"; echo $$ > "$2"; if [ "$n" -eq 1 ]; then kill -9 "$PPID"; fi; exit 0"#;

#[test]
fn a_call_killed_during_its_check_is_rebuilt_and_rechecked() {
    let fixture = Fixture::new();
    let target = fixture.approved_run("run-killed", "killed.txt", "killed\n");
    success(fixture.enqueue("run-killed"));
    let before = fixture.branch_tip();
    let counter = fixture.base.join("checks");
    let pid = fixture.base.join("check.pid");
    let check = [
        "sh",
        "-c",
        KILL_ON_FIRST_CHECK,
        "check",
        counter.to_str().unwrap(),
        pid.to_str().unwrap(),
    ];

    let output = fixture.integrate(&check);
    assert_eq!(output.status.code(), None, "{output:?}");
    assert_eq!(count(&counter), 1);
    wait_until_dead(&wait_for_line(&pid));
    std::fs::remove_file(&pid).unwrap();
    let entry = fixture.entry();
    assert_eq!(entry["state"], "checking");
    assert_eq!(entry["head_before"], before);
    assert!(entry["candidate"].is_string());
    assert!(entry["check"].is_null());
    assert_eq!(fixture.branch_tip(), before);

    let response = success(fixture.integrate(&check));
    assert_eq!(response["outcome"], "merged", "{response}");
    assert_eq!(count(&counter), 2);
    assert_eq!(response["entry"]["attempt"], 2);
    let merge = fixture.branch_tip();
    assert_eq!(response["entry"]["merge_commit"], merge);
    assert_eq!(
        git::parents(&fixture.repository, &merge).unwrap(),
        [before.clone(), target.head_sha]
    );
    assert_eq!(
        fixture.git(&["rev-list", "--count", &format!("{before}..{merge}")]),
        "2"
    );
    for attempt in [1, 2] {
        let log = format!("1-run-killed.check.{attempt}.log");
        assert!(fixture.queue_dir().join(log).exists());
    }
}

fn passed_but_unpublished(fixture: &Fixture) -> (String, String, PathBuf) {
    let target = fixture.approved_run("run-held", "held.txt", "from the run\n");
    success(fixture.enqueue("run-held"));
    let before = fixture.branch_tip();
    std::fs::write(fixture.repository.join("held.txt"), "local untracked\n").unwrap();
    let marker = fixture.base.join("check-ran");

    let response = refused(
        fixture.integrate(&["touch", marker.to_str().unwrap()]),
        "conflict",
    );
    assert!(message(&response).contains("公開だけ"), "{response}");
    assert!(marker.exists());
    std::fs::remove_file(&marker).unwrap();
    let entry = fixture.entry();
    assert_eq!(entry["state"], "checking");
    assert_eq!(entry["check"]["passed"], true);
    let candidate = entry["candidate"].as_str().unwrap().to_owned();
    assert_eq!(
        git::parents(&fixture.repository, &candidate).unwrap(),
        [before.clone(), target.head_sha]
    );
    assert_eq!(fixture.branch_tip(), before);
    assert_eq!(
        std::fs::read_to_string(fixture.repository.join("held.txt")).unwrap(),
        "local untracked\n"
    );
    std::fs::remove_file(fixture.repository.join("held.txt")).unwrap();
    (before, candidate, marker)
}

#[test]
fn a_passed_candidate_that_was_not_published_is_published_without_rerunning_the_check() {
    let fixture = Fixture::new();
    let (_, candidate, marker) = passed_but_unpublished(&fixture);

    let response = success(fixture.integrate(&["touch", marker.to_str().unwrap()]));
    assert_eq!(response["outcome"], "merged", "{response}");
    assert_eq!(response["entry"]["merge_commit"], candidate);
    assert!(!marker.exists());
    assert_eq!(fixture.branch_tip(), candidate);
    assert_eq!(fixture.head(), candidate);
    assert_eq!(
        std::fs::read_to_string(fixture.repository.join("held.txt")).unwrap(),
        "from the run\n"
    );
}

#[test]
fn a_published_candidate_whose_completion_was_not_saved_is_marked_merged_once() {
    let fixture = Fixture::new();
    let (_, candidate, marker) = passed_but_unpublished(&fixture);
    fixture.git(&["merge", "-q", "--ff-only", &candidate]);

    let response = success(fixture.integrate(&["touch", marker.to_str().unwrap()]));
    assert_eq!(response["outcome"], "merged", "{response}");
    assert_eq!(response["entry"]["merge_commit"], candidate);
    assert_eq!(response["entry"]["already_merged"], false);
    assert!(!marker.exists());
    assert_eq!(fixture.branch_tip(), candidate);
}

#[test]
fn a_branch_that_moved_past_the_published_candidate_records_that_candidate() {
    let fixture = Fixture::new();
    let (_, candidate, marker) = passed_but_unpublished(&fixture);
    fixture.git(&["merge", "-q", "--ff-only", &candidate]);
    let later = fixture.commit_on(BRANCH, "later.txt", "later\n");

    let response = success(fixture.integrate(&["touch", marker.to_str().unwrap()]));
    assert_eq!(response["outcome"], "merged", "{response}");
    assert_eq!(response["entry"]["merge_commit"], candidate);
    assert_eq!(response["entry"]["already_merged"], false);
    assert_eq!(response["entry"]["check"]["candidate"], candidate);
    assert!(!marker.exists());
    assert_eq!(fixture.branch_tip(), later);
}

#[test]
fn a_passed_candidate_that_no_longer_exists_is_rebuilt_and_checked_again() {
    let fixture = Fixture::new();
    let (before, _, marker) = passed_but_unpublished(&fixture);
    let path = fixture.queue_dir().join("queue.json");
    let mut queue: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let missing = "0123456789abcdef0123456789abcdef01234567";
    queue["entries"][0]["candidate"] = serde_json::json!(missing);
    queue["entries"][0]["check"]["candidate"] = serde_json::json!(missing);
    std::fs::write(&path, serde_json::to_vec(&queue).unwrap()).unwrap();
    assert_eq!(
        git::resolve_commit(&fixture.repository, missing).unwrap(),
        None
    );

    let response = success(fixture.integrate(&["touch", marker.to_str().unwrap()]));
    assert_eq!(response["outcome"], "merged", "{response}");
    assert!(marker.exists());
    let merge = fixture.branch_tip();
    assert_ne!(merge, missing);
    assert_eq!(response["entry"]["merge_commit"], merge);
    assert_eq!(response["entry"]["check"]["candidate"], merge);
    assert_eq!(
        git::parents(&fixture.repository, &merge).unwrap()[0],
        before
    );
}

#[test]
fn a_contradictory_passed_record_makes_the_queue_unavailable() {
    let fixture = Fixture::new();
    passed_but_unpublished(&fixture);
    let path = fixture.queue_dir().join("queue.json");
    let mut queue: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    queue["entries"][0]["check"]["exit_code"] = serde_json::json!(1);
    std::fs::write(&path, serde_json::to_vec(&queue).unwrap()).unwrap();
    let before = fixture.observe();

    refused(fixture.integrate(&["true"]), "unavailable");
    assert_eq!(fixture.observe(), before);
}

#[test]
fn autostash_cannot_carry_a_local_edit_through_the_publishing_fast_forward() {
    let fixture = Fixture::new();
    fixture.approved_run("run-readme", "README.md", "from the run\n");
    success(fixture.enqueue("run-readme"));
    fixture.git(&["config", "merge.autoStash", "true"]);
    fixture.git(&[
        "config",
        &format!("branch.{BRANCH}.mergeOptions"),
        "--squash",
    ]);
    std::fs::write(fixture.repository.join("README.md"), "local edit\n").unwrap();
    let before = fixture.observe();

    refused(fixture.integrate(&["true"]), "conflict");
    let after = fixture.observe();
    assert_eq!(after.refs, before.refs);
    assert_eq!(after.head, before.head);
    assert_eq!(after.status, before.status);
    assert_eq!(after.merge_head, None);
    assert_eq!(
        std::fs::read_to_string(fixture.repository.join("README.md")).unwrap(),
        "local edit\n"
    );
    assert_eq!(fixture.git(&["stash", "list"]), "");
    let entry = fixture.entry();
    assert_eq!(entry["state"], "checking");
    assert_eq!(entry["check"]["passed"], true);
    assert_eq!(entry["check"]["candidate"], entry["candidate"]);
}

#[test]
fn another_commit_with_the_same_parents_is_not_taken_for_the_checked_candidate() {
    let fixture = Fixture::new();
    let (before, candidate, marker) = passed_but_unpublished(&fixture);
    let parents = git::parents(&fixture.repository, &candidate).unwrap();
    let forged = fixture.git(&[
        "commit-tree",
        &format!("{before}^{{tree}}"),
        "-p",
        &parents[0],
        "-p",
        &parents[1],
        "-m",
        "same parents, other tree",
    ]);
    fixture.git(&["merge", "-q", "--ff-only", &forged]);

    let response = success(fixture.integrate(&["touch", marker.to_str().unwrap()]));
    assert_eq!(response["outcome"], "merged", "{response}");
    assert_ne!(response["entry"]["merge_commit"], forged);
    assert_ne!(response["entry"]["merge_commit"], candidate);
    assert!(response["entry"]["merge_commit"].is_null());
    assert_eq!(response["entry"]["already_merged"], true);
    assert!(!marker.exists());
    assert_eq!(fixture.branch_tip(), forged);
}

#[test]
fn the_users_checkout_files_are_never_touched_except_by_the_fast_forward() {
    let fixture = Fixture::new();
    fixture.approved_run("run-feature", "feature.txt", "feature\n");
    let ignored = fixture.run_branch("run-ignored", "cache.ignored", "from the run\n");
    fixture.save_run("run-ignored", ignored, Saved::Approved);
    success(fixture.enqueue("run-feature"));
    success(fixture.enqueue("run-ignored"));
    std::fs::write(fixture.repository.join("README.md"), "dirty tracked\n").unwrap();
    std::fs::write(fixture.repository.join("notes.txt"), "untracked\n").unwrap();
    std::fs::write(fixture.repository.join("local.ignored"), "ignored\n").unwrap();
    let files = |fixture: &Fixture| {
        ["README.md", "notes.txt", "local.ignored", "cache.ignored"]
            .map(|name| std::fs::read(fixture.repository.join(name)).ok())
    };
    let status = fixture.checkout_status();
    let contents = files(&fixture);

    let response = success(fixture.integrate(&["test", "-f", "feature.txt"]));
    assert_eq!(response["outcome"], "merged", "{response}");
    assert_eq!(fixture.head(), fixture.branch_tip());
    assert_eq!(fixture.checkout_status(), status);
    assert_eq!(files(&fixture), contents);
    assert_eq!(
        std::fs::read_to_string(fixture.repository.join("feature.txt")).unwrap(),
        "feature\n"
    );

    fixture.git(&["checkout", "-q", "main"]);
    std::fs::write(fixture.repository.join("cache.ignored"), "local ignored\n").unwrap();
    let status = fixture.checkout_status();
    let contents = files(&fixture);
    let head = fixture.head();
    let before = fixture.branch_tip();

    let response = success(fixture.integrate(&["test", "-f", "cache.ignored"]));
    assert_eq!(response["outcome"], "merged", "{response}");
    assert_ne!(fixture.branch_tip(), before);
    assert_eq!(fixture.head(), head);
    assert_eq!(fixture.checkout_status(), status);
    assert_eq!(files(&fixture), contents);
}

#[test]
fn an_ignored_file_in_the_way_of_the_fast_forward_stops_the_publish_without_loss() {
    let fixture = Fixture::new();
    let ignored = fixture.run_branch("run-ignored", "cache.ignored", "from the run\n");
    fixture.save_run("run-ignored", ignored, Saved::Approved);
    success(fixture.enqueue("run-ignored"));
    std::fs::write(fixture.repository.join("cache.ignored"), "local ignored\n").unwrap();
    let before = fixture.observe();

    refused(fixture.integrate(&["true"]), "conflict");
    let after = fixture.observe();
    assert_eq!(after.refs, before.refs);
    assert_eq!(after.head, before.head);
    assert_eq!(after.status, before.status);
    assert_eq!(
        std::fs::read_to_string(fixture.repository.join("cache.ignored")).unwrap(),
        "local ignored\n"
    );
    assert_eq!(fixture.entry()["check"]["passed"], true);
}

#[test]
fn a_branch_checked_out_nowhere_is_published_by_compare_and_swap() {
    let fixture = Fixture::new();
    let target = fixture.approved_run("run-ref", "ref.txt", "ref\n");
    success(fixture.enqueue("run-ref"));
    fixture.git(&["checkout", "-q", "main"]);
    let before = fixture.branch_tip();
    let head = fixture.head();

    let response = success(fixture.integrate(&["test", "-f", "ref.txt"]));
    assert_eq!(response["outcome"], "merged", "{response}");
    let merge = fixture.branch_tip();
    assert_eq!(
        git::parents(&fixture.repository, &merge).unwrap(),
        [before, target.head_sha]
    );
    assert_eq!(fixture.head(), head);
    assert_eq!(fixture.checkout_status(), "");
    let reflog = fixture.git(&[
        "reflog",
        "-1",
        "--format=%gs",
        &format!("refs/heads/{BRANCH}"),
    ]);
    assert!(
        reflog.contains("workflow-control integrate run-ref"),
        "{reflog}"
    );
}

#[test]
fn a_branch_moved_during_the_check_is_not_published_and_the_entry_waits() {
    let fixture = Fixture::new();
    let target = fixture.approved_run("run-race", "race.txt", "race\n");
    success(fixture.enqueue("run-race"));
    fixture.git(&["checkout", "-q", "main"]);
    let moved = fixture.commit_on(BRANCH, "elsewhere.txt", "moved\n");
    fixture.git(&["update-ref", &format!("refs/heads/{BRANCH}"), "main"]);
    let move_branch = format!(
        "git -C '{}' update-ref refs/heads/{BRANCH} {moved}",
        fixture.repository.display()
    );

    let response = refused(fixture.integrate(&["sh", "-c", &move_branch]), "conflict");
    assert!(message(&response).contains("移動"), "{response}");
    assert_eq!(fixture.branch_tip(), moved);
    let entry = fixture.entry();
    assert_eq!(entry["state"], "waiting");
    assert!(entry["candidate"].is_null());

    let response = success(fixture.integrate(&["true"]));
    assert_eq!(response["outcome"], "merged", "{response}");
    assert_eq!(
        git::parents(&fixture.repository, &fixture.branch_tip()).unwrap(),
        [moved, target.head_sha]
    );
}

#[test]
fn an_orphaned_check_keeps_the_lease_until_its_process_group_ends() {
    let fixture = Fixture::new();
    fixture.approved_run("run-orphan", "orphan.txt", "orphan\n");
    success(fixture.enqueue("run-orphan"));
    let pid = fixture.base.join("orphan.pid");
    let recorded = fixture.queue_dir().join("check.pgid");
    let orphan = format!(
        r#"echo $$ > '{}'; while [ ! -s '{}' ]; do sleep 0.05; done; kill -9 "$PPID"; exec sleep 60"#,
        pid.display(),
        recorded.display()
    );

    let output = fixture.integrate(&["sh", "-c", &orphan]);
    assert_eq!(output.status.code(), None, "{output:?}");
    let pgid = wait_for_line(&pid);
    assert!(alive(&pgid));
    assert_eq!(std::fs::read_to_string(&recorded).unwrap(), pgid);

    let response = refused(fixture.integrate(&["true"]), "conflict");
    assert!(
        message(&response).contains(&format!("記録された検査のプロセスグループ: {pgid}")),
        "{response}"
    );
    assert_eq!(fixture.entry()["state"], "checking");

    Command::new("kill")
        .args(["-9", "--", &format!("-{pgid}")])
        .status()
        .unwrap();
    wait_until_dead(&pgid);
    let response = success(fixture.integrate(&["true"]));
    assert_eq!(response["outcome"], "merged", "{response}");
}

#[test]
fn sigterm_during_the_check_kills_its_process_group_and_leaves_the_entry_checking() {
    let fixture = Fixture::new();
    fixture.approved_run("run-term", "term.txt", "term\n");
    success(fixture.enqueue("run-term"));
    let before = fixture.branch_tip();
    let pid = fixture.base.join("term.pid");
    let child = fixture
        .command()
        .args(["integrate", "--branch", BRANCH, "--", "sh", "-c"])
        .arg(format!("echo $$ > '{}'; exec sleep 60", pid.display()))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let check = wait_for_line(&pid);
    Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    let response = refused(child.wait_with_output().unwrap(), "unavailable");
    assert!(message(&response).contains("中断"), "{response}");
    wait_until_dead(&check);
    assert_eq!(fixture.entry()["state"], "checking");
    assert_eq!(fixture.branch_tip(), before);
    assert!(!fixture.queue_dir().join("check.pgid").exists());
}

#[test]
fn a_check_past_its_timeout_is_killed_with_its_process_group_and_returned() {
    let fixture = Fixture::new();
    fixture.approved_run("run-slow", "slow.txt", "slow\n");
    success(fixture.enqueue("run-slow"));
    let before = fixture.branch_tip();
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
    assert_eq!(fixture.branch_tip(), before);
    wait_until_dead(&wait_for_line(&pid_file));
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
    assert_eq!(fixture.listing()["entries"].as_array().unwrap().len(), 1);
}

#[test]
fn a_full_queue_refuses_enqueue_and_stays_readable() {
    let fixture = Fixture::new();
    let late = "run-late-arrival-with-a-longer-id";
    let target = fixture.approved_run(late, "late.txt", "late\n");
    let mut queue = Queue::new(fixture.repository.clone(), BRANCH.into());
    let filler = queue.append("run-0", &target, 1).unwrap();
    let per_entry = serde_json::to_vec_pretty(&filler).unwrap().len();
    for index in 1..(ENQUEUE_LIMIT_BYTES / per_entry) {
        queue.append(&format!("run-{index}"), &target, 1).unwrap();
    }
    for entry in &mut queue.entries {
        entry.state = EntryState::Returned;
    }
    let size = queue.encode(usize::MAX).unwrap().len();
    let keep = queue.entries.len() * ENQUEUE_LIMIT_BYTES / size;
    queue.entries.truncate(keep);
    while queue.encode(ENQUEUE_LIMIT_BYTES).is_err() {
        queue.entries.pop();
    }
    let mut index = queue.entries.len();
    while queue.encode(ENQUEUE_LIMIT_BYTES).is_ok() {
        queue.append(&format!("run-{index}"), &target, 1).unwrap();
        index += 1;
    }
    queue.entries.pop();
    for entry in &mut queue.entries {
        entry.state = EntryState::Returned;
    }
    fs::write_json(&fixture.queue_dir().join("queue.json"), &queue).unwrap();
    let before = fixture.queue_bytes().unwrap();
    assert!(before.len() <= ENQUEUE_LIMIT_BYTES);

    refused(fixture.enqueue(late), "storage");
    assert_eq!(fixture.queue_bytes().unwrap(), before);
    let idle = success(fixture.integrate(&["true"]));
    assert_eq!(idle["outcome"], "idle");
}

#[test]
fn refusals_leave_the_queue_branch_and_checkout_unchanged() {
    let fixture = Fixture::new();
    fixture.approved_run("run-held", "held.txt", "held\n");
    success(fixture.enqueue("run-held"));
    let marker = fixture.base.join("check-ran");
    let check = ["touch", marker.to_str().unwrap()];

    let lease =
        workflow::adapters::fs::Lease::try_acquire(&fixture.queue_dir().join("integrate.lock"))
            .unwrap()
            .unwrap();
    let before = fixture.observe();
    refused(fixture.integrate(&check), "conflict");
    assert_eq!(fixture.observe(), before);
    drop(lease);

    let foreign = fixture.owned_worktree();
    std::fs::create_dir_all(&foreign).unwrap();
    std::fs::write(foreign.join("keep.txt"), "not a worktree\n").unwrap();
    let refs = fixture.observe().refs;
    refused(fixture.integrate(&check), "conflict");
    assert_eq!(
        std::fs::read_to_string(foreign.join("keep.txt")).unwrap(),
        "not a worktree\n"
    );
    assert_eq!(fixture.observe().refs, refs);
    std::fs::remove_dir_all(&foreign).unwrap();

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
    let missing = success(
        fixture
            .command()
            .args(["queue", "--branch", "missing/branch"])
            .output()
            .unwrap(),
    );
    assert_eq!(missing["entries"], serde_json::json!([]));
    assert!(!marker.exists());

    let response = success(fixture.integrate(&["true"]));
    assert_eq!(response["outcome"], "merged");
}

#[test]
fn an_absent_queue_is_empty_and_a_foreign_or_broken_one_is_never_overwritten() {
    let fixture = Fixture::new();
    let listed = fixture.listing();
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

#[test]
fn a_run_saved_by_another_worktrees_controller_is_enqueued_only_when_named() {
    let fixture = Fixture::new();
    let target = fixture.run_branch("run-lane", "lane.txt", "lane\n");
    fixture.save_run_of(&fixture.author, "run-lane", target.clone(), Saved::Approved);

    refused(fixture.enqueue("run-lane"), "invalid_request");
    assert_eq!(fixture.queue_bytes(), None);

    let foreign = fixture.base.join("foreign");
    std::fs::create_dir(&foreign).unwrap();
    git::command(&foreign, &["init", "-q"]).unwrap();
    let response = refused(
        fixture.enqueue_saved_by(&foreign, "run-lane"),
        "invalid_request",
    );
    assert!(message(&response).contains("--run-repo"), "{response}");
    assert_eq!(fixture.queue_bytes(), None);

    let enqueued = success(fixture.enqueue_saved_by(&fixture.author, "run-lane"));
    assert_eq!(enqueued["replayed"], false);
    assert_eq!(enqueued["entry"]["tip_sha"], target.head_sha);
    let merged = success(fixture.integrate(&["test", "-f", "lane.txt"]));
    assert_eq!(merged["outcome"], "merged", "{merged}");
    assert_eq!(merged["entry"]["run_id"], "run-lane");
    assert_eq!(
        fixture.git(&["show", &format!("{BRANCH}:lane.txt")]),
        "lane"
    );
}
