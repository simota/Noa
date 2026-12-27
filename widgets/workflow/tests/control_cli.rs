//! Exercise the shipped CLI as a subprocess, including its JSON and exit-code
//! contract. No test starts an agent or requires a running Noa instance.

use std::process::Command;

fn cli() -> Command {
    Command::new(env!("CARGO_BIN_EXE_workflow-control"))
}

#[test]
fn subcommand_help_does_not_need_a_repository_or_controller() {
    let directory = tempfile::tempdir().unwrap();
    for operation in [
        "serve", "status", "submit", "start", "receipt", "run", "paths", "evidence", "metrics",
        "wait",
    ]
    .into_iter()
    .chain(["enqueue", "integrate", "queue"])
    {
        let output = cli()
            .current_dir(directory.path())
            .args([operation, "--help"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{operation}: {output:?}");
        assert!(output.stderr.is_empty());
        assert!(
            String::from_utf8(output.stdout)
                .unwrap()
                .contains("--run-id ID")
        );
    }
}

#[test]
fn invalid_arguments_use_stderr_and_exit_two() {
    for arguments in [
        vec!["status", "--repo", "--file=-"],
        vec!["run"],
        vec!["run", "--run-id", "first", "--run-id", "second"],
        vec!["receipt", "--run-id", "run-1"],
        vec!["evidence"],
        vec!["paths", "--request-id", "r"],
        vec!["start", "--objective-file", "objective.md"],
        vec!["start", "--request", "r.json"],
        vec![
            "start",
            "--request",
            "r.json",
            "--objective-file",
            "objective.md",
            "--task-origin",
            "handoff.json",
        ],
        vec!["submit", "--file", "x.json", "--max-effort", "low"],
        vec!["metrics", "--run-id", "run-1"],
        vec!["metrics", "--json", "--json"],
        vec!["metrics", "--compare"],
        vec!["metrics", "--compare=a", "--compare=b"],
        vec!["status", "--compare=before.json"],
        vec!["enqueue", "--run-id", "run-1"],
        vec!["enqueue", "--branch", "factory/unit"],
        vec!["integrate", "--branch", "factory/unit"],
        vec!["integrate", "--branch", "factory/unit", "--"],
        vec![
            "integrate",
            "--branch",
            "b",
            "--check-timeout-secs",
            "0",
            "--",
            "true",
        ],
        vec!["queue"],
        vec!["wait"],
        vec!["wait", "--run-id", "run-1", "--timeout-secs", "0"],
        vec!["wait", "--run-id", "run-1", "--file", "x.json"],
        vec!["status", "--handled-waits", "abc"],
        vec!["queue", "--branch", "factory/unit", "--run-repo", "/lane"],
        vec!["queue", "--branch", "factory/unit", "--", "true"],
        vec!["status", "--branch", "factory/unit"],
        vec![
            "start",
            "--request",
            "r.json",
            "--objective-file",
            "o.md",
            "--branch",
            "b",
        ],
        vec![
            "start",
            "--request",
            "r.json",
            "--objective-file",
            "o.md",
            "--check-timeout-secs",
            "5",
        ],
    ] {
        let output = cli().args(&arguments).output().unwrap();
        assert_eq!(output.status.code(), Some(2), "{arguments:?}: {output:?}");
        assert!(output.stdout.is_empty());
        assert!(!output.stderr.is_empty());
    }
}

#[test]
fn a_non_utf8_argument_is_an_argument_error() {
    use std::os::unix::ffi::OsStrExt;
    let invalid = std::ffi::OsStr::from_bytes(b"\xff");
    for arguments in [
        vec![std::ffi::OsStr::new("status"), invalid],
        vec![
            std::ffi::OsStr::new("integrate"),
            std::ffi::OsStr::new("--branch=factory/unit"),
            std::ffi::OsStr::new("--"),
            std::ffi::OsStr::new("cat"),
            invalid,
        ],
    ] {
        let output = cli().args(&arguments).output().unwrap();
        assert_eq!(output.status.code(), Some(2), "{arguments:?}: {output:?}");
        assert!(output.stdout.is_empty());
        assert!(String::from_utf8_lossy(&output.stderr).contains("UTF-8"));
    }
}

#[test]
fn invalid_run_ids_are_refused_before_the_repository_is_resolved() {
    let directory = tempfile::tempdir().unwrap();
    for operation in ["run", "paths", "evidence"] {
        let output = cli()
            .args([operation, "--repo"])
            .arg(directory.path())
            .args(["--run-id", "../outside"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{operation}: {output:?}");
        assert!(output.stderr.is_empty(), "{operation}: {output:?}");
        let response: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(response["error"]["code"], "invalid_request", "{operation}");
    }
}

#[test]
fn start_without_a_controller_writes_no_request_file() {
    let directory = tempfile::tempdir().unwrap();
    let base = directory.path().canonicalize().unwrap();
    let repository = base.join("repo");
    std::fs::create_dir(&repository).unwrap();
    workflow::adapters::git::command(&repository, &["init", "-q"]).unwrap();
    std::fs::write(base.join("objective.md"), "Build the unit\n").unwrap();
    let request = base.join("unit.start.1.json");
    let output = cli()
        .arg("start")
        .arg("--repo")
        .arg(&repository)
        .arg("--request")
        .arg(&request)
        .arg("--objective-file")
        .arg(base.join("objective.md"))
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let response: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(response["error"]["code"], "unavailable");
    assert_eq!(response["request_file"], serde_json::json!(request));
    assert!(!request.exists());
}

#[test]
fn metrics_rejects_invalid_baseline_files_with_exit_one() {
    let directory = tempfile::tempdir().unwrap();
    let base = directory.path().canonicalize().unwrap();
    let path = base.join("before.json");
    let check = |path: &std::path::Path, reason: &str| {
        let output = cli()
            .args(["metrics", "--compare"])
            .arg(path)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        let response: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(response["protocol_version"], 1);
        assert_eq!(response["error"]["code"], "invalid_request");
        let message = response["error"]["message"].as_str().unwrap();
        assert!(
            message.contains("--compare") && message.contains(reason),
            "{message}"
        );
        assert!(response.get("summary").is_none());
    };
    check(&path, "見つかりません");
    std::fs::write(&path, b"{truncated").unwrap();
    check(&path, "JSON");

    let report = serde_json::json!({
        "protocol_version": 1,
        "runs": [],
        "tasks": [],
        "skipped": [],
        "summary": {
            "run_count": 0,
            "first_pass_yield_rate": null,
            "median_lead_time_ms": null,
            "rework_count": 0,
            "median_approval_wait_ms": null
        }
    });
    for (field, value, reason) in [
        ("protocol_version", serde_json::json!(2), "protocol_version"),
        ("protocol_version", serde_json::json!("1"), "JSON"),
        ("extra", serde_json::json!(null), "unknown field"),
        ("runs", serde_json::json!([true]), "JSON"),
    ] {
        let mut invalid = report.clone();
        invalid[field] = value;
        std::fs::write(&path, invalid.to_string()).unwrap();
        check(&path, reason);
    }
    let mut invalid = report.clone();
    invalid["summary"]
        .as_object_mut()
        .unwrap()
        .remove("median_lead_time_ms");
    std::fs::write(&path, invalid.to_string()).unwrap();
    check(&path, "missing field");

    let mut invalid = report;
    invalid["summary"]["first_pass_yield_rate"] = serde_json::json!(1.5);
    std::fs::write(&path, invalid.to_string()).unwrap();
    check(&path, "first_pass_yield_rate");

    let link = base.join("link.json");
    std::os::unix::fs::symlink(&path, &link).unwrap();
    check(&link, "通常ファイル");
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(32 * 1024 * 1024 + 1)
        .unwrap();
    check(&path, "32 MiB");
}

// Linux's data-directory override isolates saved state per subprocess without
// changing the account's home directory or the test runner's environment.
#[cfg(target_os = "linux")]
mod saved_runs {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::path::PathBuf;
    use std::process::Output;

    use workflow::adapters::{fs, git};
    use workflow::bundle::{Attempt, read_bundles, write_bundle};
    use workflow::engine::Engine;
    use workflow::model::{Artifact, ArtifactKind, NodeKind, Run, WorkflowDefinition};
    use workflow::store::Store;

    struct Fixture {
        _directory: tempfile::TempDir,
        repository: PathBuf,
        data: PathBuf,
        root: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let directory = tempfile::tempdir().unwrap();
            let base = directory.path().canonicalize().unwrap();
            let repository = base.join("repo");
            std::fs::create_dir(&repository).unwrap();
            git::command(&repository, &["init", "-q"]).unwrap();
            git::command(&repository, &["config", "user.name", "Workflow CLI Test"]).unwrap();
            git::command(
                &repository,
                &["config", "user.email", "workflow-cli@example.invalid"],
            )
            .unwrap();
            std::fs::write(repository.join("README.md"), "fixture\n").unwrap();
            git::command(&repository, &["add", "README.md"]).unwrap();
            git::command(
                &repository,
                &["-c", "commit.gpgsign=false", "commit", "-qm", "fixture"],
            )
            .unwrap();
            std::fs::create_dir(repository.join("nested")).unwrap();
            let data = base.join("data");
            let root = data
                .join("noa/workflows")
                .join(fs::hash(repository.as_os_str().as_encoded_bytes()));
            Self {
                _directory: directory,
                repository,
                data,
                root,
            }
        }

        fn run(&self, id: &str) -> Run {
            let head = git::head(&self.repository).unwrap();
            Engine::new(
                id.into(),
                WorkflowDefinition::standard(),
                self.repository.clone(),
                format!("Saved objective for {id}"),
                git::snapshot(&self.repository, &head).unwrap(),
                1,
            )
            .unwrap()
            .into_run()
        }

        fn path(&self, id: &str) -> PathBuf {
            self.root.join("runs").join(id).join("run.json")
        }

        fn command(&self) -> Command {
            let mut command = cli();
            command
                .current_dir(self.repository.join("nested"))
                .env("XDG_DATA_HOME", &self.data);
            command
        }

        fn lookup(&self, id: &str) -> Output {
            self.command()
                .args(["run", "--run-id", id])
                .output()
                .unwrap()
        }
    }

    fn error(output: Output, code: &str) {
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        let response: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(
            response["protocol_version"],
            workflow::service::PROTOCOL_VERSION
        );
        assert_eq!(response["error"]["code"], code);
        assert!(response.get("run").is_none());
    }

    #[test]
    fn historical_run_is_read_without_starting_or_modifying_the_controller() {
        let fixture = Fixture::new();
        let old = fixture.run("run-older");
        fs::write_json(&fixture.path(&old.id), &old).unwrap();
        let current = fixture.run("run-current");
        Store::open(fixture.root.clone())
            .unwrap()
            .save(0, &current.definition, Some(&current))
            .unwrap();
        let snapshot = fixture.root.join("workflow.json");
        let before = std::fs::read(&snapshot).unwrap();
        let saved_before = std::fs::read(fixture.path(&old.id)).unwrap();

        let output = fixture.lookup(&old.id);
        assert!(output.status.success(), "{output:?}");
        assert!(output.stderr.is_empty());
        let response: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(
            response["protocol_version"],
            workflow::service::PROTOCOL_VERSION
        );
        assert_eq!(response["run"], serde_json::to_value(&old).unwrap());
        assert_eq!(std::fs::read(snapshot).unwrap(), before);
        assert_eq!(std::fs::read(fixture.path(&old.id)).unwrap(), saved_before);
        assert!(!fixture.root.join("runner.lock").exists());
    }

    #[test]
    fn missing_and_invalid_run_ids_do_not_create_saved_state() {
        let fixture = Fixture::new();
        error(fixture.lookup("../outside"), "invalid_request");
        error(fixture.lookup("run-missing"), "unavailable");
        assert!(!fixture.data.exists());
    }

    #[test]
    fn mismatched_corrupt_and_linked_snapshots_are_refused() {
        let fixture = Fixture::new();
        let run = fixture.run("run-saved");
        let path = fixture.path(&run.id);
        for (field, value) in [
            ("id", serde_json::json!("another-run")),
            (
                "repository",
                serde_json::json!(fixture.repository.join("other")),
            ),
            ("definition_digest", serde_json::json!("invalid")),
        ] {
            let mut invalid = serde_json::to_value(&run).unwrap();
            invalid[field] = value;
            fs::write_json(&path, &invalid).unwrap();
            error(fixture.lookup(&run.id), "unavailable");
        }
        std::fs::write(&path, b"{truncated").unwrap();
        error(fixture.lookup(&run.id), "unavailable");

        let outside = fixture.data.join("outside.json");
        fs::write_json(&outside, &run).unwrap();
        let outside_before = std::fs::read(&outside).unwrap();
        std::fs::remove_file(&path).unwrap();
        symlink(&outside, &path).unwrap();
        error(fixture.lookup(&run.id), "unavailable");
        assert_eq!(std::fs::read(outside).unwrap(), outside_before);
    }

    fn tree(path: &std::path::Path, files: &mut Vec<(PathBuf, Vec<u8>)>) {
        let mut entries: Vec<_> = std::fs::read_dir(path)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        entries.sort();
        for entry in entries {
            if entry.is_dir() {
                tree(&entry, files);
            } else {
                files.push((entry.clone(), std::fs::read(&entry).unwrap()));
            }
        }
    }

    fn snapshot(path: &std::path::Path) -> Vec<(PathBuf, Vec<u8>)> {
        let mut files = Vec::new();
        tree(path, &mut files);
        files
    }

    fn success(output: Output) -> serde_json::Value {
        assert!(output.status.success(), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        let response: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(
            response["protocol_version"],
            workflow::service::PROTOCOL_VERSION
        );
        response
    }

    #[test]
    fn paths_and_evidence_work_without_a_controller() {
        let fixture = Fixture::new();
        let paths = success(fixture.command().arg("paths").output().unwrap());
        assert_eq!(paths["state_root"], serde_json::json!(fixture.root));
        assert!(paths.get("run_dir").is_none());
        let paths = success(
            fixture
                .command()
                .args(["paths", "--run-id", "run-saved"])
                .output()
                .unwrap(),
        );
        let runs = fixture.root.join("runs");
        assert_eq!(paths["state_root"], serde_json::json!(fixture.root));
        assert_eq!(paths["run_dir"], serde_json::json!(runs.join("run-saved")));
        error(
            fixture
                .command()
                .args(["paths", "--run-id", "../outside"])
                .output()
                .unwrap(),
            "invalid_request",
        );
        error(
            fixture
                .command()
                .args(["evidence", "--run-id", "run-saved"])
                .output()
                .unwrap(),
            "unavailable",
        );
        assert!(!fixture.data.exists());

        let run = fixture.run("run-saved");
        fs::write_json(&fixture.path(&run.id), &run).unwrap();
        let empty = success(
            fixture
                .command()
                .args(["evidence", "--run-id", "run-saved"])
                .output()
                .unwrap(),
        );
        assert_eq!(empty["bundles"], serde_json::json!([]));

        let worktree = runs.join("run-saved/verify-1");
        let results = worktree.join(".noa/workflow/verify-1");
        fs::atomic_write(&results.join("result.json"), b"{\"passed\":true}").unwrap();
        fs::atomic_write(&results.join("request.md"), b"# verify\n").unwrap();
        fs::atomic_write(&results.join("test.log"), b"ok\n").unwrap();
        let mut report = Artifact::new(ArtifactKind::Evidence, "target", "verified");
        report.path = Some(results.join("result.json"));
        report.data = serde_json::json!({
            "passed": true,
            "report_sha256": fs::hash(b"{\"passed\":true}"),
            "evidence": [{
                "path": results.join("test.log"),
                "sha256": fs::hash(b"ok\n"),
                "criterion": "tests pass",
                "argv": ["cargo", "test"],
                "exit_code": 0,
                "source": "agent_report"
            }]
        });
        let attempt = Attempt {
            run_id: "run-saved",
            node_id: "verify",
            attempt: 1,
            kind: NodeKind::Verify,
        };
        write_bundle(&runs, &attempt, &results.join("request.md"), &report).unwrap();
        std::fs::remove_dir_all(&worktree).unwrap();
        let before = snapshot(&fixture.data);

        let evidence = success(
            fixture
                .command()
                .args(["evidence", "--run-id", "run-saved"])
                .output()
                .unwrap(),
        );
        assert_eq!(
            evidence["run_dir"],
            serde_json::json!(runs.join("run-saved"))
        );
        assert_eq!(
            evidence["bundles"],
            serde_json::to_value(read_bundles(&runs, "run-saved").unwrap()).unwrap()
        );
        let files = evidence["bundles"][0]["files"].as_array().unwrap();
        assert_eq!(files.len(), 3);
        for file in files {
            let path = PathBuf::from(file["path"].as_str().unwrap());
            assert!(
                path.starts_with(runs.join("run-saved/evidence/verify-1")),
                "{path:?}"
            );
            assert_eq!(
                fs::hash(&std::fs::read(&path).unwrap()),
                file["sha256"].as_str().unwrap()
            );
        }
        assert_eq!(snapshot(&fixture.data), before);
        assert!(!fixture.root.join("runner.lock").exists());
        assert!(!fixture.root.join("workflow.json").exists());
    }

    #[test]
    fn metrics_reads_saved_runs_without_a_controller() {
        let fixture = Fixture::new();
        let empty = success(
            fixture
                .command()
                .args(["metrics", "--json"])
                .output()
                .unwrap(),
        );
        assert_eq!(empty["runs"], serde_json::json!([]));
        assert_eq!(empty["skipped"], serde_json::json!([]));
        assert!(!fixture.data.exists());

        for id in ["run-first", "run-second"] {
            let run = fixture.run(id);
            fs::write_json(&fixture.path(id), &run).unwrap();
        }
        fs::atomic_write(&fixture.path("run-broken"), b"{truncated").unwrap();
        let before = snapshot(&fixture.data);

        let metrics = success(
            fixture
                .command()
                .args(["metrics", "--json"])
                .output()
                .unwrap(),
        );
        let mut keys: Vec<_> = metrics.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(
            keys,
            ["protocol_version", "runs", "skipped", "summary", "tasks"]
        );
        let ids: Vec<_> = metrics["runs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|run| run["run_id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["run-first", "run-second"]);
        let first = &metrics["runs"][0];
        assert_eq!(first["state"], "pending");
        assert!(first["task_key"].is_null());
        assert!(first["lead_time_ms"].is_null());
        assert!(first["first_pass_yield"].is_null());
        assert_eq!(first["rework_count"], 0);
        assert_eq!(first["approval_waits"], serde_json::json!([]));
        assert_eq!(first["approval_pending"], serde_json::json!([]));
        assert_eq!(
            metrics["tasks"],
            serde_json::json!([{
                "task_key": null,
                "run_ids": ["run-first", "run-second"],
                "lead_time_ms": null,
                "rework_count": 0,
                "first_pass_yield": null,
                "approval_wait_ms": 0,
            }])
        );
        assert_eq!(
            metrics["summary"],
            serde_json::json!({
                "run_count": 2,
                "first_pass_yield_rate": null,
                "median_lead_time_ms": null,
                "rework_count": 0,
                "median_approval_wait_ms": null,
            })
        );
        let skipped = metrics["skipped"].as_array().unwrap();
        assert_eq!(skipped.len(), 1);
        assert_eq!(
            skipped[0]["path"],
            serde_json::json!(fixture.path("run-broken"))
        );

        let table = fixture.command().arg("metrics").output().unwrap();
        assert!(table.status.success(), "{table:?}");
        assert!(table.stderr.is_empty(), "{table:?}");
        let text = String::from_utf8(table.stdout).unwrap();
        assert!(text.starts_with("RUN"), "{text}");
        assert!(
            text.contains("run-first") && text.contains("run-second"),
            "{text}"
        );
        assert!(text.contains("skipped: "), "{text}");

        assert_eq!(snapshot(&fixture.data), before);
        assert!(!fixture.root.join("runner.lock").exists());
        assert!(!fixture.root.join("workflow.json").exists());
    }
}

/// Two worktrees of one repository each get their own controller, so their
/// runs are active at the same time. The unknown-cost gate holds both runs
/// before any agent is dispatched.
mod lanes {
    use super::cli;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Output, Stdio};
    use std::time::{Duration, Instant};

    use workflow::adapters::git;
    use workflow::model::WorkflowDefinition;

    struct Serving(Child);

    impl Drop for Serving {
        fn drop(&mut self) {
            // SAFETY: the pid names this guard's own live child.
            unsafe { libc::kill(self.0.id() as libc::pid_t, libc::SIGTERM) };
            let _ = self.0.wait();
        }
    }

    struct Fixture {
        _directory: tempfile::TempDir,
        base: PathBuf,
        data: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let directory = tempfile::tempdir().unwrap();
            let base = directory.path().canonicalize().unwrap();
            let repository = base.join("repo");
            std::fs::create_dir(&repository).unwrap();
            let repo_git = |args: &[&str]| git::command(&repository, args).unwrap();
            repo_git(&["init", "-q", "--initial-branch=main"]);
            repo_git(&["config", "user.name", "Lane Test"]);
            repo_git(&["config", "user.email", "lane@example.invalid"]);
            repo_git(&["config", "commit.gpgsign", "false"]);
            std::fs::write(repository.join("README.md"), "fixture\n").unwrap();
            repo_git(&["add", "README.md"]);
            repo_git(&["commit", "-qm", "fixture"]);
            for lane in ["lane-a", "lane-b"] {
                let path = base.join(lane);
                repo_git(&["worktree", "add", "-q", "--detach", path.to_str().unwrap()]);
            }
            let mut definition = WorkflowDefinition::standard();
            definition.limits.max_cost_microusd = Some(1);
            definition.limits.allow_unknown_cost = false;
            for node in &mut definition.nodes {
                if node.kind.uses_agent() {
                    node.agent.provider = "codex".into();
                }
            }
            std::fs::write(
                base.join("definition.json"),
                serde_json::to_vec(&definition).unwrap(),
            )
            .unwrap();
            std::fs::write(base.join("objective.md"), "Build the unit\n").unwrap();
            Self {
                data: base.join("home"),
                base,
                _directory: directory,
            }
        }

        fn command(&self, lane: &str) -> Command {
            let mut command = cli();
            command.current_dir(self.base.join(lane));
            if cfg!(target_os = "macos") {
                command.env("HOME", &self.data);
            } else {
                command.env("XDG_DATA_HOME", &self.data);
            }
            command
        }

        fn json(&self, lane: &str, arguments: &[&str]) -> (Output, serde_json::Value) {
            let output = self.command(lane).args(arguments).output().unwrap();
            let value = serde_json::from_slice(&output.stdout).unwrap_or_default();
            (output, value)
        }

        fn serve(&self, lane: &str) -> Serving {
            let child = self
                .command(lane)
                .arg("serve")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let serving = Serving(child);
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                let (output, status) = self.json(lane, &["status"]);
                if output.status.success() {
                    assert_eq!(status["view"]["can_control"], true, "{status}");
                    return serving;
                }
                assert!(
                    Instant::now() < deadline,
                    "{lane} did not serve: {output:?}"
                );
                std::thread::sleep(Duration::from_millis(50));
            }
        }

        fn start(&self, lane: &str) -> String {
            let request = self.base.join(format!("{lane}.start.1.json"));
            let (output, started) = self.json(
                lane,
                &[
                    "start",
                    "--request",
                    request.to_str().unwrap(),
                    "--objective-file",
                    self.path("objective.md").to_str().unwrap(),
                    "--definition",
                    self.path("definition.json").to_str().unwrap(),
                ],
            );
            assert!(output.status.success(), "{output:?}");
            started["receipt"]["run_id"].as_str().unwrap().to_owned()
        }

        fn path(&self, name: &str) -> PathBuf {
            self.base.join(name)
        }
    }

    fn helper(fixture: &Fixture, arguments: &[&str]) -> Output {
        let mut command = Command::new("sh");
        command
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../skills/noa-workflow/scripts/wfc-helper.sh"
            ))
            .args(arguments)
            .env("WFC_BIN", env!("CARGO_BIN_EXE_workflow-control"))
            .stdin(Stdio::null());
        if cfg!(target_os = "macos") {
            command.env("HOME", &fixture.data);
        } else {
            command.env("XDG_DATA_HOME", &fixture.data);
        }
        command.output().unwrap()
    }

    fn serving(fixture: &Fixture, lane: &str) -> bool {
        fixture.json(lane, &["status"]).0.status.success()
    }

    #[test]
    fn stop_serve_stops_the_controller_it_started_and_no_other_process() {
        let fixture = Fixture::new();
        let lane_a = fixture.path("lane-a");
        let lane_b = fixture.path("lane-b");
        let other = Serving(
            fixture
                .command("lane-b")
                .args(["serve", "--repo", lane_b.to_str().unwrap()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let deadline = Instant::now() + Duration::from_secs(20);
        while !serving(&fixture, "lane-b") {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(50));
        }

        // A controller that ended left its record behind, and the process id
        // now belongs to another worktree's controller.
        let pid_file = state_root(&fixture, "lane-a").join("workflow-control.pid");
        std::fs::create_dir_all(pid_file.parent().unwrap()).unwrap();
        for record in [
            format!("{}\n", other.0.id()),
            format!("{}\n{}\n", other.0.id(), lane_a.display()),
        ] {
            std::fs::write(&pid_file, record).unwrap();
            let output = helper(
                &fixture,
                &["stop-serve", "--repo", lane_a.to_str().unwrap()],
            );
            assert!(output.status.success(), "{output:?}");
            std::thread::sleep(Duration::from_millis(300));
            assert!(serving(&fixture, "lane-b"), "{output:?}");
            assert!(!pid_file.exists());
        }

        let output = helper(
            &fixture,
            &["ensure-serve", "--repo", lane_a.to_str().unwrap()],
        );
        assert!(output.status.success(), "{output:?}");
        assert!(serving(&fixture, "lane-a"));
        let output = helper(
            &fixture,
            &["stop-serve", "--repo", lane_a.to_str().unwrap()],
        );
        assert!(output.status.success(), "{output:?}");
        let deadline = Instant::now() + Duration::from_secs(20);
        while serving(&fixture, "lane-a") {
            assert!(Instant::now() < deadline, "{output:?}");
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(serving(&fixture, "lane-b"));
    }

    #[test]
    fn metrics_compares_a_saved_json_report_without_changing_current_output() {
        let fixture = Fixture::new();
        let lane = "lane-a";
        let baseline = fixture.path("before.json");
        let (before, report) = fixture.json(lane, &["metrics", "--json"]);
        assert!(before.status.success(), "{before:?}");
        std::fs::write(&baseline, &before.stdout).unwrap();

        let serving = fixture.serve(lane);
        fixture.start(lane);
        drop(serving);

        let (plain, current) = fixture.json(lane, &["metrics", "--json"]);
        assert!(plain.status.success(), "{plain:?}");
        let compare = baseline.to_str().unwrap();
        let (output, mut compared) =
            fixture.json(lane, &["metrics", "--json", "--compare", compare]);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            compared.as_object_mut().unwrap().remove("compare").unwrap(),
            serde_json::json!({
                "baseline": report["summary"],
                "deltas": {
                    "run_count": 1,
                    "first_pass_yield_rate": null,
                    "median_lead_time_ms": null,
                    "rework_count": 0,
                    "median_approval_wait_ms": null,
                },
            }),
        );
        assert_eq!(compared, current);

        let plain = fixture.command(lane).arg("metrics").output().unwrap();
        let compared = fixture
            .command(lane)
            .args(["metrics", "--compare", compare])
            .output()
            .unwrap();
        assert!(plain.status.success(), "{plain:?}");
        assert!(compared.status.success(), "{compared:?}");
        assert!(compared.stderr.is_empty());
        let suffix = std::str::from_utf8(
            compared
                .stdout
                .strip_prefix(plain.stdout.as_slice())
                .unwrap(),
        )
        .unwrap();
        let mut rows = suffix.trim().lines();
        assert_eq!(
            rows.next().unwrap().split_whitespace().collect::<Vec<_>>(),
            ["METRIC", "CURRENT", "BASELINE", "DELTA"]
        );
        assert_eq!(
            rows.next().unwrap().split_whitespace().collect::<Vec<_>>(),
            ["Run", "count", "1", "0", "+1"]
        );
    }

    #[test]
    fn a_wait_timeout_no_clock_can_hold_is_an_argument_error() {
        let fixture = Fixture::new();
        let output = fixture
            .command("lane-a")
            .args(["wait", "--run-id", "run-1", "--timeout-secs"])
            .arg(u64::MAX.to_string())
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
    }

    #[test]
    fn an_untracked_file_in_a_lane_makes_the_target_of_its_run_dirty() {
        let fixture = Fixture::new();
        let _serving = fixture.serve("lane-a");
        std::fs::write(
            fixture.path("lane-a").join("check.log"),
            "left by a check\n",
        )
        .unwrap();
        fixture.start("lane-a");
        let (_, status) = fixture.json("lane-a", &["status"]);
        assert_ne!(
            status["view"]["run"]["target"]["dirty_digest"],
            workflow::adapters::fs::hash(&[]),
            "{status}"
        );
    }

    fn state_root(fixture: &Fixture, lane: &str) -> PathBuf {
        let (_, paths) = fixture.json(lane, &["paths"]);
        Path::new(paths["state_root"].as_str().unwrap()).to_owned()
    }

    #[test]
    fn two_worktrees_of_one_repository_hold_active_runs_at_the_same_time() {
        let fixture = Fixture::new();
        assert_ne!(
            state_root(&fixture, "lane-a"),
            state_root(&fixture, "lane-b")
        );
        let _serving = [fixture.serve("lane-a"), fixture.serve("lane-b")];
        let first = fixture.start("lane-a");
        let second = fixture.start("lane-b");

        for (lane, run_id, other) in [("lane-a", &first, &second), ("lane-b", &second, &first)] {
            let (output, called) =
                fixture.json(lane, &["wait", "--run-id", run_id, "--timeout-secs", "20"]);
            assert!(output.status.success(), "{output:?}");
            assert_eq!(called["reason"], "stalled", "{called}");
            assert_eq!(called["run_id"], run_id.as_str());
            assert_eq!(called["state"], "waiting", "{called}");
            assert_eq!(called["waiting"], serde_json::json!([]));
            assert!(called.get("view").is_none());

            let (_, status) = fixture.json(lane, &["status"]);
            assert_eq!(status["view"]["run"]["id"], run_id.as_str());
            if other != run_id {
                let (output, called) =
                    fixture.json(lane, &["wait", "--run-id", other, "--timeout-secs", "20"]);
                assert!(output.status.success(), "{output:?}");
                assert_eq!(called["reason"], "replaced", "{called}");
            }
        }
    }
}
