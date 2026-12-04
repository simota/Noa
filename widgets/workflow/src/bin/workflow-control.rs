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

The repository defaults to the current directory. Status, submit and receipt
connect to an existing owner; they do not start a runner. Serve stays in the
foreground and opens saved work deferred, without automatically resuming it.
Ctrl-C or SIGTERM stops the controller, retaining its durable run and panes.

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
    if !matches!(name.as_str(), "serve" | "status" | "submit" | "receipt") {
        return Err(format!("不明な操作です: {name}"));
    }
    let mut repository = None;
    let mut file = None;
    let mut request_id = None;
    while let Some(argument) = args.next() {
        let (key, value) = match argument.split_once('=') {
            Some((key, value)) => (key.to_owned(), value.to_owned()),
            None => {
                if !matches!(argument.as_str(), "--repo" | "--file" | "--request-id") {
                    return Err(format!("不明な引数です: {argument}"));
                }
                let value = args
                    .next()
                    .ok_or_else(|| format!("{argument}の値が必要です"))?;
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
            _ => return Err(format!("不明な引数です: {key}")),
        };
        if slot.replace(value).is_some() {
            return Err(format!("{key}は一度だけ指定してください"));
        }
    }
    let operation = match name.as_str() {
        "serve" if file.is_none() && request_id.is_none() => Operation::Serve,
        "status" if file.is_none() && request_id.is_none() => Operation::Status,
        "submit" if request_id.is_none() => {
            Operation::Submit(PathBuf::from(file.ok_or("submitには--fileが必要です")?))
        }
        "receipt" if file.is_none() => {
            Operation::Receipt(request_id.ok_or("receiptには--request-idが必要です")?)
        }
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

fn execute(args: Args) -> Result<(), CommandError> {
    if args.operation == Operation::Help {
        print!("{HELP}");
        return Ok(());
    }
    if args.operation == Operation::Serve {
        return serve(args.repository);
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
        Operation::Help | Operation::Serve => unreachable!(),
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
    fn parser_rejects_duplicate_unknown_and_irrelevant_arguments() {
        for values in [
            vec!["status", "--repo", "/a", "--repo", "/b"],
            vec!["serve", "--file", "request.json"],
            vec!["submit"],
            vec!["receipt", "--request-id="],
            vec!["status", "--auto-approve"],
            vec!["start", "--repo", "/a"],
        ] {
            assert!(args(&values).is_err(), "{values:?}");
        }
    }
}
