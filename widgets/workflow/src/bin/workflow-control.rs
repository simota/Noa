//! Trusted local control of the same Workflow runner used by native windows.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use workflow::client::Client;
use workflow::command::{CommandError, CommandErrorCode, CommandRequest, MAX_COMMAND_BYTES};
use workflow::metrics;
use workflow::model::{Attention, NodeState, Run};
use workflow::runner::Channel;
use workflow::service::{PROTOCOL_VERSION, Server};
use workflow::start::{ObjectiveSource, StartInputs};

const HELP: &str = "workflow-control — trusted local Workflow controller

Usage:
  workflow-control serve [--repo PATH]
  workflow-control status [--repo PATH]
  workflow-control submit [--repo PATH] --file REQUEST.json
  workflow-control submit [--repo PATH] --file -
  workflow-control start [--repo PATH] --request FILE
      (--objective-file FILE | --task-origin HANDOFF.json)
      [--definition FILE] [--max-effort EFFORT]
  workflow-control receipt [--repo PATH] --request-id ID
  workflow-control wait [--repo PATH] --run-id ID
      [--timeout-secs N] [--handled-waits KEY[,KEY...]]
  workflow-control run [--repo PATH] --run-id ID
  workflow-control paths [--repo PATH] [--run-id ID]
  workflow-control evidence [--repo PATH] --run-id ID
  workflow-control metrics [--repo PATH] [--json] [--compare BEFORE.json]
  workflow-control enqueue [--repo PATH] --branch BRANCH --run-id ID
      [--run-repo PATH]
  workflow-control integrate [--repo PATH] --branch BRANCH
      [--check-timeout-secs N] -- CMD [ARG...]
  workflow-control queue [--repo PATH] --branch BRANCH
  workflow-control close-boards [--repo PATH]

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
unreadable runs are listed as skipped. --compare adds the baseline summary
from an earlier metrics --json report and deltas from that baseline. None of
these starts or connects to a controller.

Wait blocks until the live run ID needs its follower, then prints its reason
with the run's state, each stage's state and the open waits: waiting (an approval or an agent's question
is open), ended (succeeded, failed or canceled), stalled (paused, uncertain,
or the controller holds the run deferred, open waits included: \"deferred\"
is true and a resume comes first), replaced (the controller's current
run is another one) or timeout (default 300 s). Every reason exits 0. A run
whose check failed while another stage still works has not ended. Each open
wait has a key; pass the keys of the waits you answered as --handled-waits so
they are not reported again before the agent consumes the answer.

Enqueue, integrate and queue keep one integration queue per local branch
BRANCH; none starts or connects to a controller. BRANCH must be a valid
branch name other than main, master and the branch the local
refs/remotes/origin/HEAD names; enqueue and integrate also need it to exist.
Enqueue appends a saved run that succeeded with its approval granted for its
current target; enqueuing a queued run again returns its entry with
\"replayed\": true. --run-repo names the worktree of this repository whose
controller saved the run, when that is not --repo. Integrate takes one entry (an interrupted one first, else
the oldest waiting), commits the merge of noa-workflow/<run-id> into BRANCH
as a candidate in the queue's own worktree and runs CMD there without a shell
(default timeout 3600 s). BRANCH moves to the candidate, by compare-and-swap,
only when CMD exits 0 and left the candidate's files unchanged; otherwise the
entry is returned with a reason. Outcomes merged, returned and idle all exit
0. Rerun integrate after an interruption. Queue lists the entries and creates
nothing.

Close-boards closes the boards the Workflow runs of this repository (all its
worktrees) opened in Noa and no agent is on any more, and prints their pane IDs
as \"closed\"; one that still holds an agent stays and is listed as \"in_use\".
It needs Noa, not a controller; a later run opens a board again.

Submit reads one versioned CommandRequest with an explicit request_id,
expected_version, expected_run_id and expected_planning_id. Approval still
requires the runner's exact approval digest. This endpoint is for the same
trusted OS user; it is not an external or multi-user gateway.

Start makes one Start durable before sending it. An existing --request FILE
must hold a start request and is submitted unchanged; the other options are
not read again and the output adds \"replayed\": true. Otherwise start reads
status, writes the new request to a temporary file beside FILE (mode 0600,
synced), publishes it whole by hard-linking it to FILE, and then submits it;
if FILE appeared meanwhile, that file is replayed. Rerun the same command after a lost reply or a
restart: it replays the same request ID. --definition runs that graph instead
of the saved draft, which stays unchanged. --task-origin reads a Tasks handoff
for this repository. --max-effort refuses, writing nothing, when an agent
stage of the graph to run is auto, has no effort, or exceeds EFFORT.

Output is one JSON object. A lost acknowledgement is outcome_unknown: query
the original request ID, never automatically resend under a new ID. Receipt
status completed describes the command, not completion of its workflow run.
Exit codes: 0 success, 1 refused/unavailable, 2 invalid arguments, 3 outcome unknown.
";

const DEFAULT_WAIT_TIMEOUT_SECS: u64 = 300;
const WAIT_POLL: Duration = Duration::from_millis(500);

#[derive(Debug, PartialEq, Eq)]
enum Operation {
    Serve,
    Status,
    Submit(PathBuf),
    Start(PathBuf, StartInputs),
    Receipt(String),
    Wait(WaitArgs),
    Run(String),
    Paths(Option<String>),
    Evidence(String),
    Metrics {
        json: bool,
        compare: Option<PathBuf>,
    },
    Enqueue(EnqueueArgs),
    Integrate(IntegrateArgs),
    Queue {
        branch: String,
    },
    CloseBoards,
    Help,
}

#[derive(Debug, PartialEq, Eq)]
struct WaitArgs {
    run_id: String,
    timeout_secs: u64,
    handled_waits: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
struct EnqueueArgs {
    branch: String,
    run_id: String,
    run_repository: Option<PathBuf>,
}

#[derive(Debug, PartialEq, Eq)]
struct IntegrateArgs {
    branch: String,
    check_timeout_secs: u64,
    check: Vec<String>,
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
        "serve"
            | "status"
            | "submit"
            | "start"
            | "receipt"
            | "wait"
            | "run"
            | "paths"
            | "evidence"
            | "metrics"
            | "enqueue"
            | "integrate"
            | "queue"
            | "close-boards"
    ) {
        return Err(format!("不明な操作です: {name}"));
    }
    let mut repository = None;
    let mut file = None;
    let mut request_id = None;
    let mut run_id = None;
    let mut request = None;
    let mut objective_file = None;
    let mut task_origin = None;
    let mut definition = None;
    let mut max_effort = None;
    let mut branch = None;
    let mut check_timeout = None;
    let mut timeout = None;
    let mut handled_waits = None;
    let mut run_repository = None;
    let mut check = None;
    let mut json = false;
    let mut compare = None;
    while let Some(argument) = args.next() {
        if argument == "--" {
            if name != "integrate" {
                return Err("--はintegrateだけで指定できます".into());
            }
            check = Some(args.by_ref().collect::<Vec<_>>());
            break;
        }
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
                if !matches!(
                    argument.as_str(),
                    "--repo"
                        | "--file"
                        | "--request-id"
                        | "--run-id"
                        | "--request"
                        | "--objective-file"
                        | "--task-origin"
                        | "--definition"
                        | "--max-effort"
                        | "--branch"
                        | "--check-timeout-secs"
                        | "--timeout-secs"
                        | "--handled-waits"
                        | "--run-repo"
                        | "--compare"
                ) {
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
            "--request" => &mut request,
            "--objective-file" => &mut objective_file,
            "--task-origin" => &mut task_origin,
            "--definition" => &mut definition,
            "--max-effort" => &mut max_effort,
            "--branch" => &mut branch,
            "--check-timeout-secs" => &mut check_timeout,
            "--timeout-secs" => &mut timeout,
            "--handled-waits" => &mut handled_waits,
            "--run-repo" => &mut run_repository,
            "--compare" if name == "metrics" => &mut compare,
            "--compare" => return Err("--compareはmetricsだけで指定できます".into()),
            _ => return Err(format!("不明な引数です: {key}")),
        };
        if slot.replace(value).is_some() {
            return Err(format!("{key}は一度だけ指定してください"));
        }
    }
    if name == "wait" {
        if file.is_some()
            || request_id.is_some()
            || request.is_some()
            || objective_file.is_some()
            || task_origin.is_some()
            || definition.is_some()
            || max_effort.is_some()
            || branch.is_some()
            || check_timeout.is_some()
            || run_repository.is_some()
        {
            return Err("操作に対応しない引数が含まれています".into());
        }
        let timeout_secs = match timeout {
            Some(value) => value
                .parse::<u64>()
                .ok()
                .filter(|secs| *secs > 0 && deadline_after(*secs).is_some())
                .ok_or("--timeout-secsには1以上で期限を表せる整数秒が必要です")?,
            None => DEFAULT_WAIT_TIMEOUT_SECS,
        };
        return Ok(Args {
            operation: Operation::Wait(WaitArgs {
                run_id: run_id.ok_or("waitには--run-idが必要です")?,
                timeout_secs,
                handled_waits: handled_waits
                    .map(|keys| keys.split(',').map(str::to_owned).collect())
                    .unwrap_or_default(),
            }),
            repository: repository_or_current(repository)?,
        });
    }
    if timeout.is_some() || handled_waits.is_some() {
        return Err("操作に対応しない引数が含まれています".into());
    }
    if run_repository.is_some() && name != "enqueue" {
        return Err("--run-repoはenqueueだけで指定できます".into());
    }
    let start_options = request.is_some()
        || objective_file.is_some()
        || task_origin.is_some()
        || definition.is_some()
        || max_effort.is_some();
    if name == "start" {
        if file.is_some()
            || request_id.is_some()
            || run_id.is_some()
            || branch.is_some()
            || check_timeout.is_some()
        {
            return Err("操作に対応しない引数が含まれています".into());
        }
        let request = request.ok_or("startには--requestが必要です")?;
        let objective = match (objective_file, task_origin) {
            (Some(path), None) => ObjectiveSource::File(PathBuf::from(path)),
            (None, Some(path)) => ObjectiveSource::TaskHandoff(PathBuf::from(path)),
            _ => {
                return Err(
                    "startには--objective-fileか--task-originのどちらか一方が必要です".into(),
                );
            }
        };
        let operation = Operation::Start(
            PathBuf::from(request),
            StartInputs {
                objective,
                definition: definition.map(PathBuf::from),
                max_effort,
            },
        );
        return Ok(Args {
            operation,
            repository: repository_or_current(repository)?,
        });
    }
    if start_options {
        return Err("操作に対応しない引数が含まれています".into());
    }
    if matches!(name.as_str(), "enqueue" | "integrate" | "queue") {
        if file.is_some() || request_id.is_some() {
            return Err("操作に対応しない引数が含まれています".into());
        }
        let branch = branch.ok_or_else(|| format!("{name}には--branchが必要です"))?;
        let operation = match name.as_str() {
            "enqueue" => {
                if check_timeout.is_some() {
                    return Err("操作に対応しない引数が含まれています".into());
                }
                Operation::Enqueue(EnqueueArgs {
                    branch,
                    run_id: run_id.ok_or("enqueueには--run-idが必要です")?,
                    run_repository: run_repository.map(PathBuf::from),
                })
            }
            "integrate" => {
                if run_id.is_some() {
                    return Err("操作に対応しない引数が含まれています".into());
                }
                let check = check
                    .filter(|check| !check.is_empty())
                    .ok_or("integrateには -- の後に検査コマンドが必要です")?;
                let check_timeout_secs = match check_timeout {
                    Some(value) => value
                        .parse::<u64>()
                        .ok()
                        .filter(|secs| *secs > 0)
                        .ok_or("--check-timeout-secsには1以上の整数秒が必要です")?,
                    None => workflow::integration::DEFAULT_CHECK_TIMEOUT_SECS,
                };
                Operation::Integrate(IntegrateArgs {
                    branch,
                    check_timeout_secs,
                    check,
                })
            }
            _ => {
                if run_id.is_some() || check_timeout.is_some() {
                    return Err("操作に対応しない引数が含まれています".into());
                }
                Operation::Queue { branch }
            }
        };
        return Ok(Args {
            operation,
            repository: repository_or_current(repository)?,
        });
    }
    if branch.is_some() || check_timeout.is_some() {
        return Err("操作に対応しない引数が含まれています".into());
    }
    let operation = match (name.as_str(), file, request_id, run_id) {
        ("serve", None, None, None) => Operation::Serve,
        ("status", None, None, None) => Operation::Status,
        ("close-boards", None, None, None) => Operation::CloseBoards,
        ("submit", Some(file), None, None) => Operation::Submit(PathBuf::from(file)),
        ("submit", None, None, None) => return Err("submitには--fileが必要です".into()),
        ("receipt", None, Some(id), None) => Operation::Receipt(id),
        ("receipt", None, None, None) => return Err("receiptには--request-idが必要です".into()),
        ("run", None, None, Some(id)) => Operation::Run(id),
        ("run", None, None, None) => return Err("runには--run-idが必要です".into()),
        ("paths", None, None, id) => Operation::Paths(id),
        ("evidence", None, None, Some(id)) => Operation::Evidence(id),
        ("evidence", None, None, None) => return Err("evidenceには--run-idが必要です".into()),
        ("metrics", None, None, None) => Operation::Metrics {
            json,
            compare: compare.map(PathBuf::from),
        },
        _ => return Err("操作に対応しない引数が含まれています".into()),
    };
    Ok(Args {
        operation,
        repository: repository_or_current(repository)?,
    })
}

fn repository_or_current(repository: Option<String>) -> Result<PathBuf, String> {
    match repository {
        Some(path) => Ok(PathBuf::from(path)),
        None => std::env::current_dir().map_err(|error| error.to_string()),
    }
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
    workflow::start::parse_request(&bytes)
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

struct Failure {
    error: CommandError,
    request_file: Option<PathBuf>,
}

impl From<CommandError> for Failure {
    fn from(error: CommandError) -> Self {
        Self {
            error,
            request_file: None,
        }
    }
}

fn start(repository: PathBuf, request_file: &Path, inputs: &StartInputs) -> Result<(), Failure> {
    let request_file = if request_file.is_absolute() {
        request_file.to_owned()
    } else {
        std::env::current_dir()
            .map_err(|error| invalid_request(error.to_string()))?
            .join(request_file)
    };
    let failure = |error| Failure {
        error,
        request_file: Some(request_file.clone()),
    };
    let client = Client::new(&repository).map_err(|message| failure(unavailable(message)))?;
    let started = workflow::start::start(
        &repository,
        &request_file,
        inputs,
        || client.status(),
        |request| client.submit(request),
    )
    .map_err(failure)?;
    println!(
        "{}",
        serde_json::json!({
            "protocol_version": PROTOCOL_VERSION,
            "receipt": started.receipt,
            "request_file": request_file,
            "replayed": started.replayed,
        })
    );
    Ok(())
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
    if args.operation == Operation::CloseBoards {
        let cleanup =
            workflow::runner::close_unused_boards(&args.repository).map_err(unavailable)?;
        println!(
            "{}",
            serde_json::json!({
                "protocol_version": PROTOCOL_VERSION,
                "closed": cleanup.closed,
                "in_use": cleanup.in_use,
            })
        );
        return Ok(());
    }
    match &args.operation {
        Operation::Enqueue(EnqueueArgs {
            branch,
            run_id,
            run_repository,
        }) => {
            let enqueued = workflow::integration::enqueue(
                &args.repository,
                branch,
                run_id,
                run_repository.as_deref(),
            )?;
            println!(
                "{}",
                serde_json::json!({
                    "protocol_version": PROTOCOL_VERSION,
                    "entry": enqueued.entry,
                    "replayed": enqueued.replayed,
                    "position": enqueued.position,
                })
            );
            return Ok(());
        }
        Operation::Integrate(IntegrateArgs {
            branch,
            check_timeout_secs,
            check,
        }) => {
            install_signals().map_err(unavailable)?;
            let integrated = workflow::integration::integrate(
                &args.repository,
                branch,
                Duration::from_secs(*check_timeout_secs),
                check,
                &STOP,
            )?;
            println!(
                "{}",
                serde_json::json!({
                    "protocol_version": PROTOCOL_VERSION,
                    "outcome": integrated.outcome,
                    "entry": integrated.entry,
                    "waiting": integrated.waiting,
                })
            );
            return Ok(());
        }
        Operation::Queue { branch } => {
            let listing = workflow::integration::list(&args.repository, branch)?;
            println!(
                "{}",
                serde_json::json!({
                    "protocol_version": PROTOCOL_VERSION,
                    "branch": listing.branch,
                    "queue_dir": listing.queue_dir,
                    "entries": listing.entries,
                })
            );
            return Ok(());
        }
        _ => {}
    }
    if let Operation::Metrics { json, compare } = args.operation {
        let baseline = compare
            .as_deref()
            .map(|path| {
                metrics::load_baseline(path).map_err(|error| {
                    invalid_request(format!("--compare {}: {error}", path.display()))
                })
            })
            .transpose()?;
        let repository =
            workflow::adapters::git::repository(&args.repository).map_err(unavailable)?;
        let state_root = workflow::bundle::state_root(&repository).map_err(unavailable)?;
        let (runs, skipped) = metrics::load(&state_root, &repository);
        let report = metrics::compute(&runs);
        let comparison =
            baseline.map(|baseline| metrics::Comparison::new(&report.summary, baseline));
        if json {
            let output = serde_json::json!({
                "protocol_version": PROTOCOL_VERSION,
                "runs": report.runs,
                "tasks": report.tasks,
                "summary": report.summary,
                "skipped": skipped,
            });
            if let Some(compare) = comparison {
                #[derive(serde::Serialize)]
                struct ComparedReport {
                    #[serde(flatten)]
                    report: serde_json::Value,
                    compare: metrics::Comparison,
                }
                let output = serde_json::to_string(&ComparedReport {
                    report: output,
                    compare,
                })
                .map_err(|error| unavailable(error.to_string()))?;
                println!("{output}");
            } else {
                println!("{output}");
            }
        } else {
            print!("{}", metrics::table(&report, &skipped));
            if let Some(comparison) = comparison {
                print!(
                    "{}",
                    metrics::comparison_table(&report.summary, &comparison)
                );
            }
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
        Operation::Wait(wait) => follow(&client, &wait)?,
        Operation::Help
        | Operation::Serve
        | Operation::Start(..)
        | Operation::Run(_)
        | Operation::Paths(_)
        | Operation::Evidence(_)
        | Operation::Metrics { .. }
        | Operation::Enqueue(_)
        | Operation::Integrate(_)
        | Operation::Queue { .. }
        | Operation::CloseBoards => unreachable!(),
    };
    println!("{output}");
    Ok(())
}

fn deadline_after(secs: u64) -> Option<Instant> {
    Instant::now().checked_add(Duration::from_secs(secs))
}

/// The reason a follower of `wait.run_id` is called now, with only what it
/// needs to decide its next command; `status` has the whole view.
fn called(
    run: Option<&Run>,
    deferred: bool,
    version: u64,
    wait: &WaitArgs,
    timed_out: bool,
) -> Option<serde_json::Value> {
    let run = run.filter(|run| run.id == wait.run_id);
    let reason = match run {
        None => "replaced",
        Some(run) => match run.attention(&wait.handled_waits) {
            Some(Attention::Ended) => "ended",
            // A deferred controller refuses approvals and answers until it
            // gets a resume, so its open waits cannot be cleared yet.
            _ if deferred => "stalled",
            Some(Attention::Waiting) => "waiting",
            Some(Attention::Stalled) => "stalled",
            None if timed_out => "timeout",
            None => return None,
        },
    };
    let waiting: Vec<_> = run
        .into_iter()
        .flat_map(|run| run.nodes.values())
        .filter(|node| node.state == NodeState::Waiting)
        .map(|node| {
            serde_json::json!({
                "node_id": node.node_id,
                "key": node.wait_key(),
                "attempt": node.attempt,
                "kind": if node.approval_digest.is_some() { "approval" } else { "input" },
                "input_sequence": node.input_sequence,
                "message": node.message,
            })
        })
        .collect();
    Some(serde_json::json!({
        "protocol_version": PROTOCOL_VERSION,
        "reason": reason,
        "run_id": wait.run_id,
        "version": version,
        "deferred": deferred,
        "state": run.map(|run| run.state),
        "nodes": run.map(|run| {
            run.nodes
                .values()
                .map(|node| (node.node_id.clone(), node.state))
                .collect::<std::collections::BTreeMap<_, _>>()
        }),
        "open_waits": run.map(Run::open_waits).unwrap_or_default(),
        "waiting": waiting,
    }))
}

fn follow(client: &Client, wait: &WaitArgs) -> Result<serde_json::Value, CommandError> {
    valid_run_id(&wait.run_id)?;
    let deadline = deadline_after(wait.timeout_secs)
        .ok_or_else(|| invalid_request("待ち時間の期限を表せません".into()))?;
    loop {
        let view = client.status()?;
        let timed_out = Instant::now() >= deadline;
        if let Some(output) = called(
            view.run.as_ref(),
            view.deferred,
            view.version,
            wait,
            timed_out,
        ) {
            return Ok(output);
        }
        std::thread::sleep(WAIT_POLL);
    }
}

fn arguments() -> Result<Vec<String>, String> {
    std::env::args_os()
        .skip(1)
        .map(|argument| {
            argument.into_string().map_err(|argument| {
                format!("UTF-8でない引数は指定できません: {}", argument.display())
            })
        })
        .collect()
}

fn main() {
    let args = match arguments().and_then(|arguments| parse(arguments.into_iter())) {
        Ok(args) => args,
        Err(message) => {
            eprintln!("{message}\n\n{HELP}");
            std::process::exit(2);
        }
    };
    let result = match args.operation {
        Operation::Start(request_file, inputs) => start(args.repository, &request_file, &inputs),
        operation => execute(Args {
            operation,
            repository: args.repository,
        })
        .map_err(Failure::from),
    };
    if let Err(Failure {
        error,
        request_file,
    }) = result
    {
        let exit = if error.code == CommandErrorCode::OutcomeUnknown {
            3
        } else {
            1
        };
        let mut output =
            serde_json::json!({ "protocol_version": PROTOCOL_VERSION, "error": error });
        if let Some(request_file) = request_file {
            output["request_file"] = serde_json::json!(request_file);
        }
        println!("{output}");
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
            "serve", "status", "submit", "start", "receipt", "run", "paths", "evidence", "metrics",
        ] {
            assert_eq!(args(&[operation, "--help"]).unwrap().operation, Operation::Help);
        }
        for operation in ["enqueue", "integrate", "queue", "close-boards"] {
            assert_eq!(
                args(&[operation, "--help"]).unwrap().operation,
                Operation::Help
            );
        }
    }

    #[test]
    fn close_boards_takes_only_a_repository() {
        let parsed = args(&["close-boards", "--repo=/a repo"]).unwrap();
        assert_eq!(parsed.repository, PathBuf::from("/a repo"));
        assert_eq!(parsed.operation, Operation::CloseBoards);
        assert!(args(&["close-boards", "--run-id=run-1"]).is_err());
    }

    #[test]
    fn parser_requires_request_and_one_objective_source() {
        let parsed = args(&[
            "start",
            "--repo=/a repo",
            "--request",
            "unit.start.1.json",
            "--objective-file",
            "objective.md",
            "--definition=definition.json",
            "--max-effort",
            "medium",
        ])
        .unwrap();
        assert_eq!(parsed.repository, PathBuf::from("/a repo"));
        assert_eq!(
            parsed.operation,
            Operation::Start(
                PathBuf::from("unit.start.1.json"),
                StartInputs {
                    objective: ObjectiveSource::File(PathBuf::from("objective.md")),
                    definition: Some(PathBuf::from("definition.json")),
                    max_effort: Some("medium".into()),
                }
            )
        );
        assert_eq!(
            args(&["start", "--task-origin", "handoff.json", "--request=r.json"])
                .unwrap()
                .operation,
            Operation::Start(
                PathBuf::from("r.json"),
                StartInputs {
                    objective: ObjectiveSource::TaskHandoff(PathBuf::from("handoff.json")),
                    definition: None,
                    max_effort: None,
                }
            )
        );
        for values in [
            vec!["start"],
            vec!["start", "--objective-file", "o.md"],
            vec!["start", "--task-origin", "h.json", "--definition", "d.json"],
            vec!["start", "--request", "r.json"],
            vec!["start", "--request", "r.json", "--max-effort", "low"],
            vec![
                "start",
                "--request",
                "r.json",
                "--objective-file",
                "o.md",
                "--task-origin",
                "h.json",
            ],
            vec![
                "start",
                "--request",
                "r.json",
                "--request",
                "s.json",
                "--objective-file",
                "o.md",
            ],
            vec!["start", "--request=", "--objective-file", "o.md"],
            vec!["start", "--request", "--objective-file", "o.md"],
            vec![
                "start",
                "--request",
                "r.json",
                "--objective-file",
                "o.md",
                "--file",
                "x.json",
            ],
            vec![
                "start",
                "--request",
                "r.json",
                "--objective-file",
                "o.md",
                "--run-id",
                "run-1",
            ],
            vec!["submit", "--file", "x.json", "--request", "r.json"],
            vec!["status", "--objective-file", "o.md"],
            vec!["run", "--run-id", "run-1", "--max-effort", "low"],
        ] {
            assert!(args(&values).is_err(), "{values:?}");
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
    fn parser_accepts_wait_and_a_run_saved_by_another_worktree() {
        assert_eq!(
            args(&["wait", "--run-id", "run-1"]).unwrap().operation,
            Operation::Wait(WaitArgs {
                run_id: "run-1".into(),
                timeout_secs: DEFAULT_WAIT_TIMEOUT_SECS,
                handled_waits: Vec::new(),
            })
        );
        assert_eq!(
            args(&[
                "wait",
                "--run-id=run-1",
                "--timeout-secs",
                "30",
                "--handled-waits",
                "abc,def"
            ])
            .unwrap()
            .operation,
            Operation::Wait(WaitArgs {
                run_id: "run-1".into(),
                timeout_secs: 30,
                handled_waits: vec!["abc".into(), "def".into()],
            })
        );
        assert!(args(&["wait"]).is_err());
        assert!(args(&["wait", "--run-id", "run-1", "--timeout-secs", "0"]).is_err());
        assert!(args(&["wait", "--run-id", "run-1", "--branch", "factory/x"]).is_err());
        assert!(args(&["status", "--timeout-secs", "3"]).is_err());
        assert!(args(&["status", "--handled-waits", "abc"]).is_err());
        assert_eq!(
            args(&[
                "enqueue",
                "--branch",
                "factory/x",
                "--run-id",
                "run-1",
                "--run-repo",
                "/lane"
            ])
            .unwrap()
            .operation,
            Operation::Enqueue(EnqueueArgs {
                branch: "factory/x".into(),
                run_id: "run-1".into(),
                run_repository: Some(PathBuf::from("/lane")),
            })
        );
        assert!(
            args(&[
                "queue",
                "--branch",
                "factory/x",
                "--run-repo",
                "/lane"
            ])
            .is_err()
        );
    }

    #[test]
    fn a_follower_is_called_with_the_reason_and_the_open_waits_only() {
        let run = Run::demo();
        let wait = |handled: Vec<String>| WaitArgs {
            run_id: run.id.clone(),
            timeout_secs: 1,
            handled_waits: handled,
        };
        let output = called(Some(&run), false, 7, &wait(Vec::new()), false).unwrap();
        assert_eq!(output["reason"], "waiting");
        assert_eq!(output["version"], 7);
        assert_eq!(output["open_waits"], serde_json::json!(run.open_waits()));
        assert_eq!(output["waiting"][0]["key"], run.open_waits()[0]);
        assert_eq!(output["waiting"].as_array().unwrap().len(), 1);
        assert_eq!(output["waiting"][0]["kind"], "approval");
        assert_eq!(output["nodes"]["approval"], "waiting");
        assert!(output.get("view").is_none());

        let handled = wait(run.open_waits());
        assert_eq!(called(Some(&run), false, 7, &handled, false), None);
        let late = called(Some(&run), false, 7, &handled, true).unwrap();
        assert_eq!(late["reason"], "timeout");
        let held = called(Some(&run), true, 7, &handled, false).unwrap();
        assert_eq!(held["reason"], "stalled");

        let other = WaitArgs {
            run_id: "run-other".into(),
            timeout_secs: 1,
            handled_waits: Vec::new(),
        };
        for current in [Some(&run), None] {
            let output = called(current, false, 7, &other, false).unwrap();
            assert_eq!(output["reason"], "replaced");
            assert_eq!(output["state"], serde_json::Value::Null);
        }
    }

    #[test]
    fn a_deferred_controller_stalls_a_run_with_open_waits_until_it_is_resumed() {
        let run = Run::demo();
        let wait = WaitArgs {
            run_id: run.id.clone(),
            timeout_secs: 1,
            handled_waits: Vec::new(),
        };
        let held = called(Some(&run), true, 7, &wait, false).unwrap();
        assert_eq!(held["reason"], "stalled", "{held}");
        assert_eq!(held["deferred"], true);
        assert_eq!(held["waiting"].as_array().unwrap().len(), 1);
        let live = called(Some(&run), false, 7, &wait, false).unwrap();
        assert_eq!(live["reason"], "waiting");
        assert_eq!(live["deferred"], false);

        let mut ended = run.clone();
        ended.state = NodeState::Succeeded;
        for node in ended.nodes.values_mut() {
            node.state = NodeState::Succeeded;
        }
        let output = called(Some(&ended), true, 7, &wait, false).unwrap();
        assert_eq!(output["reason"], "ended");
    }

    #[test]
    fn parser_accepts_metrics() {
        let parsed = args(&["metrics", "--repo", "/a repo"]).unwrap();
        assert_eq!(parsed.repository, PathBuf::from("/a repo"));
        assert_eq!(
            parsed.operation,
            Operation::Metrics {
                json: false,
                compare: None
            }
        );
        assert_eq!(
            args(&["metrics", "--json", "--repo=/r"]).unwrap().operation,
            Operation::Metrics {
                json: true,
                compare: None
            }
        );
        for flags in [
            vec!["metrics", "--json", "--compare", "before report.json"],
            vec!["metrics", "--compare=before report.json", "--json"],
        ] {
            assert_eq!(
                args(&flags).unwrap().operation,
                Operation::Metrics {
                    json: true,
                    compare: Some("before report.json".into()),
                }
            );
        }
        for values in [
            vec!["metrics", "--run-id", "run-1"],
            vec!["metrics", "--json", "--run-id=run-1"],
            vec!["metrics", "--file", "request.json"],
            vec!["metrics", "--json", "--file=-"],
            vec!["metrics", "--request-id", "r"],
            vec!["metrics", "--json", "--json"],
            vec!["metrics", "--json=true"],
            vec!["metrics", "--repo", "--json"],
            vec!["metrics", "--compare"],
            vec!["metrics", "--compare="],
            vec!["metrics", "--compare=a", "--compare=b"],
            vec!["wait", "--run-id", "run-1", "--compare=before.json"],
            vec!["status", "--compare", "before.json"],
            vec!["status", "--json"],
            vec!["run", "--run-id", "run-1", "--json"],
        ] {
            assert!(args(&values).is_err(), "{values:?}");
        }
    }

    #[test]
    fn parser_accepts_the_integration_queue_operations() {
        let parsed = args(&[
            "enqueue",
            "--repo=/r",
            "--branch",
            "factory/unit",
            "--run-id=run-1",
        ])
        .unwrap();
        assert_eq!(parsed.repository, PathBuf::from("/r"));
        assert_eq!(
            parsed.operation,
            Operation::Enqueue(EnqueueArgs {
                branch: "factory/unit".into(),
                run_id: "run-1".into(),
                run_repository: None,
            })
        );
        assert_eq!(
            args(&["queue", "--branch=factory/unit"]).unwrap().operation,
            Operation::Queue {
                branch: "factory/unit".into()
            }
        );
        assert_eq!(
            args(&[
                "integrate",
                "--branch",
                "factory/unit",
                "--",
                "cargo",
                "test",
                "--help",
                "--",
                "-q",
            ])
            .unwrap()
            .operation,
            Operation::Integrate(IntegrateArgs {
                branch: "factory/unit".into(),
                check_timeout_secs: 3600,
                check: ["cargo", "test", "--help", "--", "-q"]
                    .map(String::from)
                    .to_vec(),
            })
        );
        assert_eq!(
            args(&[
                "integrate",
                "--check-timeout-secs=5",
                "--branch=factory/unit",
                "--",
                "true",
            ])
            .unwrap()
            .operation,
            Operation::Integrate(IntegrateArgs {
                branch: "factory/unit".into(),
                check_timeout_secs: 5,
                check: vec!["true".into()],
            })
        );
        for values in [
            vec!["enqueue", "--run-id", "run-1"],
            vec!["enqueue", "--branch", "factory/unit"],
            vec![
                "enqueue",
                "--branch",
                "b",
                "--run-id",
                "r",
                "--check-timeout-secs",
                "5",
            ],
            vec!["enqueue", "--branch", "b", "--run-id", "r", "--", "true"],
            vec!["integrate", "--branch", "b"],
            vec!["integrate", "--branch", "b", "--"],
            vec!["integrate", "--", "true"],
            vec!["integrate", "--branch", "b", "--run-id", "r", "--", "true"],
            vec![
                "integrate",
                "--branch",
                "b",
                "--check-timeout-secs",
                "0",
                "--",
                "true",
            ],
            vec![
                "integrate",
                "--branch",
                "b",
                "--check-timeout-secs=x",
                "--",
                "true",
            ],
            vec!["integrate", "--branch", "b", "--file", "f", "--", "true"],
            vec!["integrate", "--branch", "b", "--json", "--", "true"],
            vec!["integrate", "--branch", "b", "--branch", "c", "--", "true"],
            vec!["integrate", "--branch=", "--", "true"],
            vec!["integrate", "--branch", "-b", "--", "true"],
            vec!["queue"],
            vec!["queue", "--branch", "b", "--run-id", "r"],
            vec!["queue", "--branch", "b", "--", "true"],
            vec!["status", "--branch", "b"],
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
                "--check-timeout-secs=5",
            ],
            vec![
                "start",
                "--request",
                "r.json",
                "--objective-file",
                "o.md",
                "--",
                "true",
            ],
            vec!["run", "--run-id", "r", "--check-timeout-secs", "5"],
            vec!["status", "--", "true"],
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
