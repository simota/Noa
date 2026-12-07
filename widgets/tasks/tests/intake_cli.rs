use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;

struct Temp(PathBuf);

impl Temp {
    fn new(name: &str) -> Temp {
        let path = std::env::temp_dir().join(format!(
            "noa-tasks-intake-cli-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Temp(path.canonicalize().unwrap())
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn cli() -> Command {
    Command::new(env!("CARGO_BIN_EXE_tasks-intake"))
}

fn git_init(dir: &std::path::Path) {
    let status = Command::new("git")
        .args(["init", "-q"])
        .arg(dir)
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
fn invalid_arguments_exit_2_before_anything_is_read() {
    for arguments in [
        vec![],
        vec!["run", "--repo", "/r"],
        vec![
            "run",
            "--repo",
            "/r",
            "--workflow-control",
            "w",
            "--max-per-day",
            "x",
        ],
        vec!["list"],
        vec!["list", "--repo", "/r", "--max-effort", "low"],
        vec!["queue", "--repo", "/r"],
    ] {
        let output = cli().args(&arguments).output().unwrap();
        assert_eq!(output.status.code(), Some(2), "{arguments:?}: {output:?}");
        assert!(output.stdout.is_empty());
        assert!(!output.stderr.is_empty());
    }
}

const FAKE: &str = r#"#!/bin/sh
op="$1"
shift
case "$op" in
status)
  echo '{"protocol_version":1,"view":{"run":null}}'
  ;;
start)
  while [ $# -gt 0 ]; do
    case "$1" in
    --request) request="$2"; shift ;;
    esac
    shift
  done
  echo "call $request" >> "$FAKE_LOG"
  if [ -f "$request" ]; then
    id=$(sed 's/.*"request_id":"\([^"]*\)".*/\1/' "$request")
    echo "replay $id" >> "$FAKE_LOG"
    echo "{\"protocol_version\":1,\"receipt\":{\"status\":\"completed\",\"run_id\":\"run-$id\"},\"request_file\":\"$request\",\"replayed\":true}"
  else
    id="start-$$"
    printf '{"request_id":"%s"}' "$id" > "$request"
    echo "start $id" >> "$FAKE_LOG"
    echo '{"protocol_version":1,"error":{"code":"outcome_unknown","message":"lost","receipt":null}}'
    exit 3
  fi
  ;;
receipt)
  id="$2"
  echo "receipt $id" >> "$FAKE_LOG"
  if grep -qx "start $id" "$FAKE_LOG"; then
    echo "{\"protocol_version\":1,\"request_id\":\"$id\",\"receipt\":{\"status\":\"completed\",\"run_id\":\"run-$id\"}}"
  else
    echo "{\"protocol_version\":1,\"request_id\":\"$id\",\"receipt\":null}"
  fi
  ;;
*)
  exit 2
  ;;
esac
"#;

#[test]
fn restart_never_starts_a_task_twice() {
    let temp = Temp::new("restart");
    let repo = temp.0.join("repo");
    let tasks = repo.join(".noa/tasks");
    std::fs::create_dir_all(&tasks).unwrap();
    git_init(&repo);
    std::fs::write(
        tasks.join("t-1.md"),
        "---\ntitle: Once\nlabels: factory\n---\nDo it once.\n",
    )
    .unwrap();
    let fake = temp.0.join("workflow-control");
    std::fs::write(&fake, FAKE).unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let log = temp.0.join("fake.log");
    let data = temp.0.join("data");
    let home = temp.0.join("home");

    let intake = || {
        let output = cli()
            .args(["run", "--repo"])
            .arg(&repo)
            .arg("--workflow-control")
            .arg(&fake)
            .args(["--max-per-day", "5"])
            .env("XDG_DATA_HOME", &data)
            .env("HOME", &home)
            .env("FAKE_LOG", &log)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()
    };

    let first = intake();
    assert_eq!(first["reason"], "start_unresolved");
    assert_eq!(first["queue"][0]["state"], "submitted");
    let second = intake();
    assert_eq!(second["recovered"]["state"], "started");
    assert_eq!(second["reason"], "queue_empty");
    let third = intake();
    assert!(third["started"].is_null() && third["recovered"].is_null());
    assert_eq!(third["queue"], serde_json::json!([]));

    let log = std::fs::read_to_string(&log).unwrap();
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(lines.iter().filter(|l| l.starts_with("start ")).count(), 1);
    let calls: Vec<&&str> = lines.iter().filter(|l| l.starts_with("call ")).collect();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0], calls[1]);

    let listed = cli()
        .args(["list", "--repo"])
        .arg(&repo)
        .env("XDG_DATA_HOME", &data)
        .env("HOME", &home)
        .output()
        .unwrap();
    assert_eq!(listed.status.code(), Some(0), "{listed:?}");
    let listed: serde_json::Value = serde_json::from_slice(&listed.stdout).unwrap();
    assert_eq!(listed["entries"][0]["state"], "started");
    assert_eq!(listed["entries"][0]["attempts"], 1);

    let from_subdirectory = cli()
        .args(["list", "--repo"])
        .arg(&tasks)
        .env("XDG_DATA_HOME", &data)
        .env("HOME", &home)
        .output()
        .unwrap();
    assert_eq!(
        from_subdirectory.status.code(),
        Some(0),
        "{from_subdirectory:?}"
    );
    let from_subdirectory: serde_json::Value =
        serde_json::from_slice(&from_subdirectory.stdout).unwrap();
    assert_eq!(from_subdirectory, listed);
}

#[test]
fn a_repo_outside_a_work_tree_is_refused() {
    let temp = Temp::new("not-a-repo");
    let plain = temp.0.join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    let file = temp.0.join("file");
    std::fs::write(&file, "").unwrap();
    let data = temp.0.join("data");
    for repo in [&plain, &file] {
        for arguments in [
            vec!["list"],
            vec!["run", "--workflow-control", "/w", "--max-per-day", "1"],
        ] {
            let output = cli()
                .args(&arguments)
                .arg("--repo")
                .arg(repo)
                .env("XDG_DATA_HOME", &data)
                .env("HOME", temp.0.join("home"))
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(1), "{repo:?} {output:?}");
            let error: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            assert!(error["error"].is_string(), "{error}");
        }
    }
    assert!(!data.exists());
}
