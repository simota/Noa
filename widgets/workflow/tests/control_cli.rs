//! Exercise the shipped CLI as a subprocess, including its JSON and exit-code
//! contract. No test starts an agent or requires a running Noa instance.

use std::process::Command;

fn cli() -> Command {
    Command::new(env!("CARGO_BIN_EXE_workflow-control"))
}

#[test]
fn subcommand_help_does_not_need_a_repository_or_controller() {
    let directory = tempfile::tempdir().unwrap();
    for operation in ["serve", "status", "submit", "receipt", "run"] {
        let output = cli()
            .current_dir(directory.path())
            .args([operation, "--help"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{operation}: {output:?}");
        assert!(output.stderr.is_empty());
        assert!(String::from_utf8(output.stdout).unwrap().contains("--run-id ID"));
    }
}

#[test]
fn invalid_arguments_use_stderr_and_exit_two() {
    for arguments in [
        vec!["status", "--repo", "--file=-"],
        vec!["run"],
        vec!["run", "--run-id", "first", "--run-id", "second"],
        vec!["receipt", "--run-id", "run-1"],
    ] {
        let output = cli().args(&arguments).output().unwrap();
        assert_eq!(output.status.code(), Some(2), "{arguments:?}: {output:?}");
        assert!(output.stdout.is_empty());
        assert!(!output.stderr.is_empty());
    }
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
    use workflow::engine::Engine;
    use workflow::model::{Run, WorkflowDefinition};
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
            self.command().args(["run", "--run-id", id]).output().unwrap()
        }
    }

    fn error(output: Output, code: &str) {
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        let response: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(response["protocol_version"], workflow::service::PROTOCOL_VERSION);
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
        assert_eq!(response["protocol_version"], workflow::service::PROTOCOL_VERSION);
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
            ("repository", serde_json::json!(fixture.repository.join("other"))),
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
}
