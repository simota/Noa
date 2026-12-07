use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use tasks::intake::{self, Cli, Config};

const HELP: &str = "\
Usage:
  tasks-intake run  --repo PATH --workflow-control PATH --max-per-day N [--max-effort E]
  tasks-intake list --repo PATH

Run queues the repository's ready local tasks labelled `factory` and starts
at most one of them as a Workflow run through `workflow-control start`, at
most N per local day. List prints the intake ledger. Output is one JSON
object. Exit codes: 0 success, 1 failure, 2 invalid arguments.
";

#[derive(Debug, PartialEq, Eq)]
enum Operation {
    Run {
        workflow_control: PathBuf,
        max_per_day: u32,
        max_effort: Option<String>,
    },
    List,
}

#[derive(Debug, PartialEq, Eq)]
struct Args {
    repo: PathBuf,
    operation: Operation,
}

fn parse(mut args: impl Iterator<Item = String>) -> Result<Args, String> {
    let name = args.next().ok_or("操作を指定してください")?;
    let mut repo = None;
    let mut workflow_control = None;
    let mut max_per_day = None;
    let mut max_effort = None;
    while let Some(argument) = args.next() {
        let (flag, inline) = match argument.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => {
                (flag.to_owned(), Some(value.to_owned()))
            }
            _ => (argument, None),
        };
        let slot = match flag.as_str() {
            "--repo" => &mut repo,
            "--workflow-control" => &mut workflow_control,
            "--max-per-day" => &mut max_per_day,
            "--max-effort" => &mut max_effort,
            _ => return Err(format!("不明な引数です: {flag}")),
        };
        let value = match inline {
            Some(value) => value,
            None => args.next().ok_or(format!("{flag} に値が必要です"))?,
        };
        if value.is_empty() || value.starts_with('-') {
            return Err(format!("{flag} の値が不正です"));
        }
        if slot.replace(value).is_some() {
            return Err(format!("{flag} が重複しています"));
        }
    }
    let repo = PathBuf::from(repo.ok_or("--repo が必要です")?);
    let operation = match name.as_str() {
        "run" => Operation::Run {
            workflow_control: PathBuf::from(
                workflow_control.ok_or("run には --workflow-control が必要です")?,
            ),
            max_per_day: max_per_day
                .ok_or("run には --max-per-day が必要です")?
                .parse()
                .map_err(|_| "--max-per-day は 0 以上の整数です")?,
            max_effort,
        },
        "list" if workflow_control.is_none() && max_per_day.is_none() && max_effort.is_none() => {
            Operation::List
        }
        "list" => return Err("list は --repo のみを受け付けます".into()),
        other => return Err(format!("不明な操作です: {other}")),
    };
    Ok(Args { repo, operation })
}

fn execute(args: Args) -> Result<serde_json::Value, String> {
    if !args.repo.is_dir() {
        return Err(format!(
            "{} はディレクトリではありません",
            args.repo.display()
        ));
    }
    let repo = tasks::worktree::toplevel(&args.repo)?;
    let root = tasks::store::default_root().ok_or("Tasks のデータフォルダが分かりません")?;
    match args.operation {
        Operation::List => {
            let entries = intake::list(&root, &repo)?;
            Ok(serde_json::json!({ "entries": entries }))
        }
        Operation::Run {
            workflow_control,
            max_per_day,
            max_effort,
        } => {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(|e| e.to_string())?
                .as_millis() as u64;
            let mut controller = Cli {
                program: workflow_control,
                repo: repo.clone(),
            };
            let outcome = intake::run(
                &Config {
                    root: &root,
                    repo: &repo,
                    now,
                    today: &intake::local_day,
                    max_per_day,
                    max_effort: max_effort.as_deref(),
                },
                &mut controller,
            )?;
            serde_json::to_value(outcome).map_err(|e| e.to_string())
        }
    }
}

fn main() {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        print!("{HELP}");
        return;
    }
    let args = match parse(args.into_iter()) {
        Ok(args) => args,
        Err(message) => {
            eprintln!("{message}\n\n{HELP}");
            std::process::exit(2);
        }
    };
    match execute(args) {
        Ok(output) => println!("{output}"),
        Err(message) => {
            println!("{}", serde_json::json!({ "error": message }));
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Result<Args, String> {
        parse(list.iter().map(|s| (*s).to_owned()))
    }

    #[test]
    fn parser_accepts_run_and_list() {
        assert_eq!(
            args(&[
                "run",
                "--repo",
                "/r",
                "--workflow-control=/bin/wfc",
                "--max-per-day",
                "2",
                "--max-effort",
                "high",
            ])
            .unwrap(),
            Args {
                repo: "/r".into(),
                operation: Operation::Run {
                    workflow_control: "/bin/wfc".into(),
                    max_per_day: 2,
                    max_effort: Some("high".into()),
                },
            }
        );
        assert_eq!(
            args(&["list", "--repo=/r"]).unwrap().operation,
            Operation::List
        );
        for refused in [
            &["run", "--repo", "/r", "--max-per-day", "1"][..],
            &["run", "--repo", "/r", "--workflow-control", "w"],
            &[
                "run",
                "--repo",
                "/r",
                "--workflow-control",
                "w",
                "--max-per-day",
                "-1",
            ],
            &["run", "--workflow-control", "w", "--max-per-day", "1"],
            &["list", "--repo", "/r", "--max-per-day", "1"],
            &["list", "--repo", "/r", "--repo", "/s"],
            &["list", "--repo"],
            &["list", "--repo", "/r", "--other", "x"],
            &["start", "--repo", "/r"],
            &[],
        ] {
            assert!(args(refused).is_err(), "{refused:?}");
        }
    }
}
