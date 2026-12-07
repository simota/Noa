//! Trusted local control of the same Workflow runner used by native windows.

use std::io::Read;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use workflow::client::Client;
use workflow::command::{CommandError, CommandErrorCode, CommandRequest, MAX_COMMAND_BYTES};
use workflow::runner::Channel;
use workflow::service::{PROTOCOL_VERSION, Server};

const HELP: &str = "workflow-control — trusted local Workflow controller

Usage:
  workflow-control serve [--repo PATH]
  workflow-control status [--repo PATH]
  workflow-control submit [--repo PATH] --file REQUEST.json
  workflow-control submit [--repo PATH] --file -
  workflow-control receipt [--repo PATH] --request-id ID
  workflow-control run [--repo PATH] --run-id ID
  workflow-control paths [--repo PATH] [--run-id ID]
  workflow-control evidence [--repo PATH] --run-id ID
  workflow-control metrics [--repo PATH] [--json]

The repository defaults to the current directory. Status, submit and receipt
connect to an existing owner; they do not start a runner. Serve stays in the
foreground and opens saved work deferred, without automatically resuming it.
Ctrl-C or SIGTERM stops the controller, retaining its durable run and panes.
Run reads a saved run by ID, including older runs, without starting or connecting
to a controller. Use status for the current live view.
Paths prints the repository's Workflow state root and, with --run-id, that
run's directory; it creates nothing. Evidence lists a saved run's evidence
bundles with absolute paths after checking every file's hash. Metrics
measures every saved run's lead time, rework, first-pass yield and approval
waits from its events, as an aligned table or, with --json, one JSON object;
unreadable runs are listed as skipped. None of these starts or connects to a
controller.

Submit reads one versioned CommandRequest with an explicit request_id,
expected_version, expected_run_id and expected_planning_id. Approval still
requires the runner's exact approval digest. This endpoint is for the same
trusted OS user; it is not an external or multi-user gateway.

Output is one JSON object. A lost acknowledgement is outcome_unknown: query
the original request ID, never automatically resend under a new ID. Receipt
status completed describes the command, not completion of its workflow run.
Exit codes: 0 success, 1 refused/unavailable, 2 invalid arguments, 3 outcome unknown.
";

#[derive(Debug, PartialEq, Eq)]
enum Operation {
    Serve,
    Status,
    Submit(PathBuf),
    Receipt(String),
    Run(String),
    Paths(Option<String>),
    Evidence(String),
    Metrics { json: bool },
    Help,
}

#[derive(Debug, PartialEq, Eq)]
struct Args {
    operation: Operation,
    repository: PathBuf,
}

fn parse(args: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut args = args.peekable();
    let name = args.next().unwrap_or_else(|| "help".into());
    if matches!(name.as_str(), "help" | "--help" | "-h") {
        return Ok(Args {
            operation: Operation::Help,
            repository: PathBuf::new(),
        });
    }
    if !matches!(
        name.as_str(),
        "serve" | "status" | "submit" | "receipt" | "run" | "paths" | "evidence" | "metrics"
    ) {
        return Err(format!("不明な操作です: {name}"));
    }
    let mut repository = None;
    let mut file = None;
    let mut request_id = None;
    let mut run_id = None;
    let mut json = false;
    while let Some(argument) = args.next() {
        if matches!(argument.as_str(), "--help" | "-h") {
            return Ok(Args {
                operation: Operation::Help,
                repository: PathBuf::new(),
            });
        }
        if argument == "--json" {
            if name != "metrics" {
                return Err("--jsonはmetricsだけで指定できます".into());
            }
            if std::mem::replace(&mut json, true) {
                return Err("--jsonは一度だけ指定してください".into());
            }
            continue;
        }
        let (key, value) = match argument.split_once('=') {
            Some((key, value)) => (key.to_owned(), value.to_owned()),
            None => {
                if !matches!(argument.as_str(), "--repo" | "--file" | "--request-id" | "--run-id") {
                    return Err(format!("不明な引数です: {argument}"));
                }
                let value = args
                    .next()
                    .ok_or_else(|| format!("{argument}の値が必要です"))?;
                if value.starts_with('-') && !(argument == "--file" && value == "-") {
                    return Err(format!("{argument}の値が必要です。-で始まる値は=で指定してください"));
                }
                (argument, value)
            }
        };
        if value.is_empty() {
            return Err(format!("{key}には空でない値が必要です"));
        }
        let slot = match key.as_str() {
            "--repo" => &mut repository,
            "--file" => &mut file,
            "--request-id" => &mut request_id,
            "--run-id" => &mut run_id,
            _ => return Err(format!("不明な引数です: {key}")),
        };
        if slot.replace(value).is_some() {
            return Err(format!("{key}は一度だけ指定してください"));
        }
    }
    let operation = match (name.as_str(), file, request_id, run_id) {
        ("serve", None, None, None) => Operation::Serve,
        ("status", None, None, None) => Operation::Status,
        ("submit", Some(file), None, None) => Operation::Submit(PathBuf::from(file)),
        ("submit", None, None, None) => return Err("submitには--fileが必要です".into()),
        ("receipt", None, Some(id), None) => Operation::Receipt(id),
        ("receipt", None, None, None) => return Err("receiptには--request-idが必要です".into()),
        ("run", None, None, Some(id)) => Operation::Run(id),
        ("run", None, None, None) => return Err("runには--run-idが必要です".into()),
        ("paths", None, None, id) => Operation::Paths(id),
        ("evidence", None, None, Some(id)) => Operation::Evidence(id),
        ("evidence", None, None, None) => return Err("evidenceには--run-idが必要です".into()),
        ("metrics", None, None, None) => Operation::Metrics { json },
        _ => return Err("操作に対応しない引数が含まれています".into()),
    };
    Ok(Args {
        operation,
        repository: match repository {
            Some(path) => PathBuf::from(path),
            None => std::env::current_dir().map_err(|error| error.to_string())?,
        },
    })
}

fn read_request(path: PathBuf) -> Result<CommandRequest, CommandError> {
    let invalid = |message: String| CommandError::new(CommandErrorCode::InvalidRequest, message);
    let bytes = if path == std::path::Path::new("-") {
        let mut bytes = Vec::new();
        std::io::stdin()
            .take((MAX_COMMAND_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|error| invalid(error.to_string()))?;
        bytes
    } else {
        let path = if path.is_absolute() {
            path
        } else {
            std::env::current_dir()
                .map_err(|error| invalid(error.to_string()))?
                .join(path)
        };
        workflow::adapters::fs::read(&path, MAX_COMMAND_BYTES as u64)
            .map_err(invalid)?
            .ok_or_else(|| invalid("要求ファイルが見つかりません".into()))?
    };
    if bytes.len() > MAX_COMMAND_BYTES {
        return Err(invalid("要求ファイルが8MiBを超えています".into()));
    }
    let request: CommandRequest =
        serde_json::from_slice(&bytes).map_err(|error| invalid(error.to_string()))?;
    request.digest()?;
    Ok(request)
}

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn stop_requested(_signal: libc::c_int) {
    STOP.store(true, Ordering::Release);
}

fn install_signals() -> Result<(), String> {
    // SAFETY: sigaction is a C POD structure; the handler only stores to a
    // lock-free atomic flag and performs no allocation or filesystem work.
    let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
    action.sa_sigaction = stop_requested as *const () as usize;
    action.sa_flags = 0;
    // SAFETY: the initialized mask and action remain valid during both calls.
    unsafe {
        libc::sigemptyset(&mut action.sa_mask);
        if libc::sigaction(libc::SIGINT, &action, std::ptr::null_mut()) != 0
            || libc::sigaction(libc::SIGTERM, &action, std::ptr::null_mut()) != 0
        {
            return Err(std::io::Error::last_os_error().to_string());
        }
    }
    Ok(())
}

fn serve(repository: PathBuf) -> Result<(), CommandError> {
    let unavailable = |message| CommandError::new(CommandErrorCode::Unavailable, message);
    install_signals().map_err(unavailable)?;
    let channel = Channel::open_deferred(repository, || {}).map_err(unavailable)?;
    let server = Server::start(channel.clone()).map_err(unavailable)?;
    println!(
        "{}",
        serde_json::json!({
            "protocol_version": PROTOCOL_VERSION,
            "status": "listening",
            "socket": server.socket(),
            "view": channel.snapshot(),
        })
    );
    while !STOP.load(Ordering::Acquire) {
        std::thread::sleep(Duration::from_millis(100));
    }
    server.stop().map_err(unavailable)?;
    // Deliberately detach the scheduler rather than request Cancel or Resume.
    // A later owner opens deferred and reconciles the saved run explicitly.
    drop(channel);
    Ok(())
}

fn unavailable(message: String) -> CommandError {
    CommandError::new(CommandErrorCode::Unavailable, message)
}

fn invalid_request(message: String) -> CommandError {
    CommandError::new(CommandErrorCode::InvalidRequest, message)
}

fn valid_run_id(run_id: &str) -> Result<(), CommandError> {
    if workflow::model::valid_id(run_id) {
        Ok(())
    } else {
        Err(invalid_request("実行IDが不正です".into()))
    }
}

fn execute(args: Args) -> Result<(), CommandError> {
    if args.operation == Operation::Help {
        print!("{HELP}");
        return Ok(());
    }
    if args.operation == Operation::Serve {
        return serve(args.repository);
    }
    if let Operation::Run(run_id) = &args.operation {
        if !workflow::model::valid_id(run_id) {
            return Err(CommandError::new(
                CommandErrorCode::InvalidRequest,
                "実行IDが不正です",
            ));
        }
        let run = workflow::runner::read_run(&args.repository, run_id)
            .map_err(|message| CommandError::new(CommandErrorCode::Unavailable, message))?;
        println!(
            "{}",
            serde_json::json!({ "protocol_version": PROTOCOL_VERSION, "run": run })
        );
        return Ok(());
    }
    if let Operation::Paths(run_id) = &args.operation {
        if let Some(run_id) = run_id {
            valid_run_id(run_id)?;
        }
        let state_root = workflow::bundle::state_root(&args.repository).map_err(unavailable)?;
        let mut output = serde_json::json!({
            "protocol_version": PROTOCOL_VERSION,
            "state_root": state_root,
        });
        if let Some(run_id) = run_id {
            output["run_dir"] = serde_json::json!(
                workflow::bundle::run_dir(&state_root.join("runs"), run_id)
                    .map_err(invalid_request)?
            );
        }
        println!("{output}");
        return Ok(());
    }
    if let Operation::Evidence(run_id) = &args.operation {
        valid_run_id(run_id)?;
        workflow::runner::read_run(&args.repository, run_id).map_err(unavailable)?;
        let runs = workflow::bundle::state_root(&args.repository)
            .map_err(unavailable)?
            .join("runs");
        let bundles = workflow::bundle::read_bundles(&runs, run_id).map_err(unavailable)?;
        println!(
            "{}",
            serde_json::json!({
                "protocol_version": PROTOCOL_VERSION,
                "run_dir": workflow::bundle::run_dir(&runs, run_id).map_err(invalid_request)?,
                "bundles": bundles,
            })
        );
        return Ok(());
    }
    if let Operation::Metrics { json } = args.operation {
        let repository =
            workflow::adapters::git::repository(&args.repository).map_err(unavailable)?;
        let state_root = workflow::bundle::state_root(&repository).map_err(unavailable)?;
        let (runs, skipped) = workflow::metrics::load(&state_root, &repository);
        let report = workflow::metrics::compute(&runs);
        if json {
            println!(
                "{}",
                serde_json::json!({
                    "protocol_version": PROTOCOL_VERSION,
                    "runs": report.runs,
                    "tasks": report.tasks,
                    "summary": report.summary,
                    "skipped": skipped,
                })
            );
        } else {
            print!("{}", workflow::metrics::table(&report, &skipped));
        }
        return Ok(());
    }
    let client = Client::new(args.repository)
        .map_err(|message| CommandError::new(CommandErrorCode::Unavailable, message))?;
    let output = match args.operation {
        Operation::Status => {
            serde_json::json!({ "protocol_version": PROTOCOL_VERSION, "view": client.status()? })
        }
        Operation::Submit(path) => {
            let receipt = client.submit(read_request(path)?)?;
            serde_json::json!({ "protocol_version": PROTOCOL_VERSION, "receipt": receipt })
        }
        Operation::Receipt(request_id) => serde_json::json!({
            "protocol_version": PROTOCOL_VERSION,
            "request_id": request_id,
            "receipt": client.receipt(&request_id)?,
        }),
        Operation::Help
        | Operation::Serve
        | Operation::Run(_)
        | Operation::Paths(_)
        | Operation::Evidence(_)
        | Operation::Metrics { .. } => unreachable!(),
    };
    println!("{output}");
    Ok(())
}

fn main() {
    let args = match parse(std::env::args().skip(1)) {
        Ok(args) => args,
        Err(message) => {
            eprintln!("{message}\n\n{HELP}");
            std::process::exit(2);
        }
    };
    if let Err(error) = execute(args) {
        let exit = if error.code == CommandErrorCode::OutcomeUnknown {
            3
        } else {
            1
        };
        println!(
            "{}",
            serde_json::json!({ "protocol_version": PROTOCOL_VERSION, "error": error })
        );
        std::process::exit(exit);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(values: &[&str]) -> Result<Args, String> {
        parse(values.iter().map(|value| (*value).to_owned()))
    }

    #[test]
    fn parser_accepts_explicit_repo_and_file_without_reinterpreting_contents() {
        let parsed = args(&["submit", "--repo=/a repo", "--file", "-"]).unwrap();
        assert_eq!(parsed.repository, PathBuf::from("/a repo"));
        assert_eq!(parsed.operation, Operation::Submit(PathBuf::from("-")));
    }

    #[test]
    fn parser_accepts_saved_run_lookup_and_subcommand_help() {
        let parsed = args(&["run", "--run-id=run-123", "--repo", "/a repo"]).unwrap();
        assert_eq!(parsed.repository, PathBuf::from("/a repo"));
        assert_eq!(parsed.operation, Operation::Run("run-123".into()));
        for operation in [
            "serve", "status", "submit", "receipt", "run", "paths", "evidence", "metrics",
        ] {
            assert_eq!(args(&[operation, "--help"]).unwrap().operation, Operation::Help);
        }
    }

    #[test]
    fn parser_accepts_paths_and_evidence() {
        let parsed = args(&["paths", "--repo", "/a repo"]).unwrap();
        assert_eq!(parsed.repository, PathBuf::from("/a repo"));
        assert_eq!(parsed.operation, Operation::Paths(None));
        assert_eq!(
            args(&["paths", "--run-id=run-1"]).unwrap().operation,
            Operation::Paths(Some("run-1".into()))
        );
        assert_eq!(
            args(&["evidence", "--run-id", "run-1", "--repo=/r"])
                .unwrap()
                .operation,
            Operation::Evidence("run-1".into())
        );
        for values in [
            vec!["evidence"],
            vec!["evidence", "--repo", "/r"],
            vec!["evidence", "--run-id="],
            vec!["evidence", "--run-id", "a", "--run-id", "b"],
            vec!["evidence", "--run-id", "a", "--request-id", "r"],
            vec!["paths", "--file", "request.json"],
            vec!["paths", "--run-id", "--repo=/r"],
        ] {
            assert!(args(&values).is_err(), "{values:?}");
        }
    }

    #[test]
    fn parser_accepts_metrics() {
        let parsed = args(&["metrics", "--repo", "/a repo"]).unwrap();
        assert_eq!(parsed.repository, PathBuf::from("/a repo"));
        assert_eq!(parsed.operation, Operation::Metrics { json: false });
        assert_eq!(
            args(&["metrics", "--json", "--repo=/r"]).unwrap().operation,
            Operation::Metrics { json: true }
        );
        for values in [
            vec!["metrics", "--run-id", "run-1"],
            vec!["metrics", "--json", "--run-id=run-1"],
            vec!["metrics", "--file", "request.json"],
            vec!["metrics", "--json", "--file=-"],
            vec!["metrics", "--request-id", "r"],
            vec!["metrics", "--json", "--json"],
            vec!["metrics", "--json=true"],
            vec!["metrics", "--repo", "--json"],
            vec!["status", "--json"],
            vec!["run", "--run-id", "run-1", "--json"],
        ] {
            assert!(args(&values).is_err(), "{values:?}");
        }
    }

    #[test]
    fn option_values_cannot_consume_another_flag() {
        for values in [
            vec!["status", "--repo", "--file=-"],
            vec!["submit", "--file", "--repo", "/repo"],
            vec!["receipt", "--request-id", "--help"],
            vec!["run", "--run-id", "--repo=/repo"],
            vec!["status", "--repo", "-"],
        ] {
            assert!(args(&values).is_err(), "{values:?}");
        }
        let parsed = args(&["submit", "--file=-request.json"]).unwrap();
        assert_eq!(parsed.operation, Operation::Submit(PathBuf::from("-request.json")));
    }

    #[test]
    fn parser_rejects_duplicate_unknown_and_irrelevant_arguments() {
        for values in [
            vec!["status", "--repo", "/a", "--repo", "/b"],
            vec!["serve", "--file", "request.json"],
            vec!["submit"],
            vec!["receipt", "--request-id="],
            vec!["status", "--auto-approve"],
            vec!["start", "--repo", "/a"],
            vec!["run"],
            vec!["run", "--run-id="],
            vec!["run", "--run-id", "a", "--run-id", "b"],
            vec!["run", "--request-id", "a"],
            vec!["run", "--run-id", "a", "--file", "request.json"],
            vec!["status", "--run-id", "a"],
        ] {
            assert!(args(&values).is_err(), "{values:?}");
        }
    }
}
