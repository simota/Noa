//! Factory intake: `docs/specs/software-factory-now.md`, unit U2.

use std::collections::{BTreeMap, HashSet};
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

use crate::fsx;
use crate::local;
use crate::model::types::{Millis, ResultFact, RunView, Task, TaskRef};
use crate::readiness::TaskGraph;
use crate::runs;
use crate::store;
use crate::workflow_links;
use crate::workspace::{self, Workspace};

pub const LABEL: &str = "factory";
const DIR: &str = "factory-intake";
const LEDGER_FILE: &str = "ledger.json";
const REQUESTS_DIR: &str = "requests";
const LEDGER_VERSION: u32 = 1;
const LEDGER_MAX_BYTES: u64 = 16 << 20;
const GH_CACHE_MAX_BYTES: u64 = 32 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryState {
    Queued,
    Submitted,
    Started,
    Withdrawn,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub task: String,
    pub title: String,
    pub queued_at: Millis,
    pub state: EntryState,
    pub handoff: Option<PathBuf>,
    pub request: Option<PathBuf>,
    pub run_id: Option<String>,
    pub started_day: Option<String>,
    pub attempts: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ledger {
    pub schema_version: u32,
    pub entries: BTreeMap<String, Entry>,
}

impl Default for Ledger {
    fn default() -> Self {
        Self {
            schema_version: LEDGER_VERSION,
            entries: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Listed {
    pub task_key: String,
    #[serde(flatten)]
    pub entry: Entry,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Budget {
    pub day: String,
    pub used: u32,
    pub max: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Outcome {
    pub queue: Vec<Listed>,
    pub recovered: Option<Listed>,
    pub started: Option<Listed>,
    pub budget: Budget,
    pub reason: Option<Reason>,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    SubmittedUnresolved,
    BudgetReached,
    WorkflowBusy,
    StatusUnavailable,
    QueueEmpty,
    StartRefused,
    StartUnresolved,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartOutcome {
    Started { run_id: String },
    Refused(String),
    Unknown(String),
    Unavailable(String),
}

pub trait Controller {
    fn busy(&mut self) -> Result<bool, String>;
    fn received(&mut self, request: &Path) -> Result<bool, String>;
    fn start(&mut self, request: &Path, handoff: &Path, max_effort: Option<&str>) -> StartOutcome;
}

pub struct Config<'a> {
    pub root: &'a Path,
    pub repo: &'a Path,
    pub now: Millis,
    pub today: &'a dyn Fn(Millis) -> String,
    pub max_per_day: u32,
    pub max_effort: Option<&'a str>,
}

pub fn directory(root: &Path, repo: &Path) -> PathBuf {
    root.join(store::repo_key(repo)).join(DIR)
}

pub fn ledger_path(root: &Path, repo: &Path) -> PathBuf {
    directory(root, repo).join(LEDGER_FILE)
}

pub fn local_day(at: Millis) -> String {
    let secs = (at / 1000) as libc::time_t;
    // SAFETY: localtime_r writes only the tm it is given.
    let tm = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&secs, &mut tm);
        tm
    };
    format!(
        "{:04}-{:02}-{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday
    )
}

pub fn read_ledger(root: &Path, repo: &Path) -> Result<Ledger, String> {
    let path = ledger_path(root, repo);
    let file = match fsx::open_read(root, &path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Ledger::default()),
        Err(e) => return Err(format!("{} を読めません: {e}", path.display())),
    };
    let (bytes, over) = fsx::read_capped(file, LEDGER_MAX_BYTES)
        .map_err(|e| format!("{} を読めません: {e}", path.display()))?;
    if over {
        return Err(format!("{} が 16 MiB を超えています", path.display()));
    }
    let ledger: Ledger = serde_json::from_slice(&bytes)
        .map_err(|e| format!("{} の形式が不正です: {e}", path.display()))?;
    if ledger.schema_version != LEDGER_VERSION {
        return Err(format!(
            "{} の版 {} には対応していません",
            path.display(),
            ledger.schema_version
        ));
    }
    Ok(ledger)
}

fn write_ledger(root: &Path, repo: &Path, ledger: &Ledger) -> Result<(), String> {
    let path = ledger_path(root, repo);
    let bytes = serde_json::to_vec_pretty(ledger).map_err(|e| e.to_string())?;
    fsx::write_replace(root, &path, &bytes)
        .map_err(|e| format!("{} を書けません: {e}", path.display()))
}

pub fn list(root: &Path, repo: &Path) -> Result<Vec<Listed>, String> {
    let ledger = read_ledger(root, repo)?;
    let mut listed: Vec<Listed> = ledger
        .entries
        .into_iter()
        .map(|(task_key, entry)| Listed { task_key, entry })
        .collect();
    listed.sort_by(|a, b| queue_order(&a.entry, &b.entry));
    Ok(listed)
}

fn queue_order(a: &Entry, b: &Entry) -> std::cmp::Ordering {
    a.queued_at
        .cmp(&b.queued_at)
        .then_with(|| a.task.cmp(&b.task))
}

struct Facts {
    tasks: Vec<Task>,
    unreadable: HashSet<String>,
    runs: Vec<RunView>,
    workspace: workspace::WorkspaceData,
    workflow_results: HashSet<String>,
}

impl Facts {
    fn load(root: &Path, repo: &Path, now: Millis) -> Result<Facts, String> {
        let key = store::repo_key(repo);
        let dir = local::tasks_dir(repo);
        match fsx::check_no_links(repo, &dir).and_then(|()| std::fs::read_dir(&dir)) {
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("{} を読めません: {e}", dir.display())),
        }
        let mut tasks = local::Scan::new(repo.to_owned())
            .poll(now)
            .unwrap_or_default();
        let unreadable = tasks
            .iter()
            .filter(|task| task.problem.is_some())
            .map(|task| workspace::task_key(&task.r#ref))
            .collect();
        tasks.extend(read_gh_cache(root, &store::gh_cache(root, &key)));
        let workspace = Workspace::open(root.join(&key).join(workspace::FILE_NAME))?
            .data()
            .clone();
        let log = store::runs_log(root, &key);
        let runs = runs::replay(&log)
            .map_err(|e| format!("{} を読めません: {e}", log.display()))?
            .iter()
            .map(|run| runs::view(run, &[], ResultFact::Missing, None, now))
            .collect();
        let workflow_results = workflow_links::scan(root, repo)
            .into_values()
            .flatten()
            .map(|result| result.task_key)
            .collect();
        Ok(Facts {
            tasks,
            unreadable,
            runs,
            workspace,
            workflow_results,
        })
    }

    fn candidates(&self) -> BTreeMap<String, &Task> {
        let graph = TaskGraph::new(&self.tasks, &self.runs, &self.workspace);
        self.tasks
            .iter()
            .filter(|task| matches!(task.r#ref, TaskRef::Local(_)))
            .filter(|task| task.labels.iter().any(|label| label == LABEL))
            .filter(|task| graph.is_ready(task))
            .filter(|task| {
                graph
                    .last(&task.r#ref)
                    .is_none_or(|run| run.run.closed.is_some())
            })
            .map(|task| (workspace::task_key(&task.r#ref), task))
            .filter(|(key, _)| !self.workflow_results.contains(key))
            .collect()
    }
}

fn read_gh_cache(root: &Path, path: &Path) -> Vec<Task> {
    #[derive(Deserialize)]
    struct Listing {
        tasks: Vec<Task>,
    }
    let Ok(file) = fsx::open_read(root, path) else {
        return Vec::new();
    };
    match fsx::read_capped(file, GH_CACHE_MAX_BYTES) {
        Ok((bytes, false)) => serde_json::from_slice::<Listing>(&bytes)
            .map(|listing| listing.tasks)
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

fn next_request(dir: &Path, ledger: &Ledger) -> Result<PathBuf, String> {
    let number = |name: &str| {
        name.strip_suffix(".refused.json")
            .or_else(|| name.strip_suffix(".json"))
            .and_then(|n| n.parse::<u64>().ok())
    };
    let mut last = 0;
    for entry in
        std::fs::read_dir(dir).map_err(|e| format!("{} を読めません: {e}", dir.display()))?
    {
        let entry = entry.map_err(|e| e.to_string())?;
        if let Some(n) = entry.file_name().to_str().and_then(number) {
            last = last.max(n);
        }
    }
    for entry in ledger.entries.values() {
        if let Some(n) = entry
            .request
            .as_deref()
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
            .and_then(number)
        {
            last = last.max(n);
        }
    }
    Ok(dir.join(format!("{}.json", last + 1)))
}

fn keep_refused(request: &Path) -> Result<(), String> {
    let Some(stem) = request.file_stem().and_then(|s| s.to_str()) else {
        return Ok(());
    };
    match std::fs::rename(
        request,
        request.with_file_name(format!("{stem}.refused.json")),
    ) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("{} を退避できません: {e}", request.display())),
    }
}

fn settle(entry: &mut Entry, outcome: &StartOutcome, today: &str) -> Result<bool, String> {
    match outcome {
        StartOutcome::Started { run_id } => {
            entry.state = EntryState::Started;
            entry.run_id = Some(run_id.clone());
            entry.started_day = Some(today.to_owned());
            Ok(true)
        }
        StartOutcome::Refused(_) => {
            if let Some(request) = &entry.request {
                keep_refused(request)?;
            }
            requeue(entry);
            Ok(false)
        }
        StartOutcome::Unknown(_) | StartOutcome::Unavailable(_) => Ok(false),
    }
}

fn requeue(entry: &mut Entry) {
    entry.request = None;
    entry.handoff = None;
    entry.state = EntryState::Queued;
}

fn detail(outcome: &StartOutcome) -> Option<String> {
    match outcome {
        StartOutcome::Started { .. } => None,
        StartOutcome::Refused(message)
        | StartOutcome::Unknown(message)
        | StartOutcome::Unavailable(message) => Some(message.clone()),
    }
}

pub fn run(config: &Config<'_>, controller: &mut dyn Controller) -> Result<Outcome, String> {
    let Config {
        root,
        repo,
        now,
        today,
        max_per_day,
        max_effort,
    } = *config;
    let dir = directory(root, repo);
    std::fs::create_dir_all(root)
        .and_then(|()| fsx::create_dirs(root, &dir.join(REQUESTS_DIR)))
        .map_err(|e| format!("{} を作れません: {e}", dir.display()))?;
    let _lock = runs::lock(&ledger_path(root, repo))
        .map_err(|e| format!("取込みの台帳をロックできません: {e}"))?;
    let mut ledger = read_ledger(root, repo)?;
    let day = today(now);

    let facts = Facts::load(root, repo, now)?;
    let candidates = facts.candidates();
    for (key, task) in &candidates {
        ledger.entries.entry(key.clone()).or_insert_with(|| Entry {
            task: workflow_links::select(&task.r#ref).unwrap_or_default(),
            title: task.title.clone(),
            queued_at: now,
            state: EntryState::Queued,
            handoff: None,
            request: None,
            run_id: None,
            started_day: None,
            attempts: 0,
        });
    }

    let mut outcome = Outcome {
        queue: Vec::new(),
        recovered: None,
        started: None,
        budget: Budget {
            day: day.clone(),
            used: 0,
            max: max_per_day,
        },
        reason: None,
        detail: None,
    };

    let submitted: Vec<String> = ordered(&ledger, EntryState::Submitted);
    for key in submitted {
        let within_budget = used(&ledger, &day) < max_per_day;
        let entry = ledger
            .entries
            .get_mut(&key)
            .expect("listed from the ledger");
        let (Some(request), Some(handoff)) = (entry.request.clone(), entry.handoff.clone()) else {
            requeue(entry);
            continue;
        };
        if !request
            .try_exists()
            .map_err(|e| format!("{} を確かめられません: {e}", request.display()))?
        {
            requeue(entry);
            continue;
        }
        match controller.received(&request) {
            Ok(true) => {}
            Ok(false) if within_budget && candidates.contains_key(&key) => {}
            Ok(false) => {
                outcome.reason = Some(Reason::SubmittedUnresolved);
                outcome.detail = Some(format!(
                    "{} は Workflow の受付が確認できず、上限か準備完了の条件を満たさないため送り直しません",
                    request.display()
                ));
                continue;
            }
            Err(message) => {
                outcome.reason = Some(Reason::SubmittedUnresolved);
                outcome.detail = Some(message);
                continue;
            }
        }
        let result = controller.start(&request, &handoff, max_effort);
        if settle(entry, &result, &day)? {
            outcome.recovered = Some(Listed {
                task_key: key.clone(),
                entry: entry.clone(),
            });
        } else if entry.state == EntryState::Submitted {
            outcome.reason = Some(Reason::SubmittedUnresolved);
            outcome.detail = detail(&result);
        }
    }
    write_ledger(root, repo, &ledger)?;

    if outcome.reason.is_none() {
        outcome.budget.used = used(&ledger, &day);
        if outcome.budget.used >= max_per_day {
            outcome.reason = Some(Reason::BudgetReached);
        }
    }
    if outcome.reason.is_none() {
        match controller.busy() {
            Ok(true) => outcome.reason = Some(Reason::WorkflowBusy),
            Ok(false) => {}
            Err(message) => {
                outcome.reason = Some(Reason::StatusUnavailable);
                outcome.detail = Some(message);
            }
        }
    }
    if outcome.reason.is_none() {
        outcome.reason = Some(Reason::QueueEmpty);
        for key in ordered(&ledger, EntryState::Queued) {
            if facts.unreadable.contains(&key) {
                continue;
            }
            let Some(task) = candidates.get(&key) else {
                ledger.entries.get_mut(&key).expect("queued").state = EntryState::Withdrawn;
                continue;
            };
            let handoff = workflow_links::handoff(root, repo, task, now)?;
            let request = next_request(&dir.join(REQUESTS_DIR), &ledger)?;
            let entry = ledger.entries.get_mut(&key).expect("queued");
            entry.title = task.title.clone();
            entry.state = EntryState::Submitted;
            entry.handoff = Some(handoff.clone());
            entry.request = Some(request.clone());
            entry.attempts += 1;
            write_ledger(root, repo, &ledger)?;
            let result = controller.start(&request, &handoff, max_effort);
            let entry = ledger.entries.get_mut(&key).expect("submitted");
            if settle(entry, &result, &day)? {
                outcome.reason = None;
                outcome.started = Some(Listed {
                    task_key: key,
                    entry: entry.clone(),
                });
            } else {
                outcome.reason = Some(match result {
                    StartOutcome::Refused(_) => Reason::StartRefused,
                    _ => Reason::StartUnresolved,
                });
                outcome.detail = detail(&result);
            }
            break;
        }
        write_ledger(root, repo, &ledger)?;
    }

    outcome.budget.used = used(&ledger, &day);
    outcome.queue = ordered(&ledger, EntryState::Submitted)
        .into_iter()
        .chain(ordered(&ledger, EntryState::Queued))
        .map(|key| Listed {
            entry: ledger.entries[&key].clone(),
            task_key: key,
        })
        .collect();
    Ok(outcome)
}

fn ordered(ledger: &Ledger, state: EntryState) -> Vec<String> {
    let mut keys: Vec<&String> = ledger
        .entries
        .iter()
        .filter(|(_, entry)| entry.state == state)
        .map(|(key, _)| key)
        .collect();
    keys.sort_by(|a, b| queue_order(&ledger.entries[*a], &ledger.entries[*b]));
    keys.into_iter().cloned().collect()
}

fn used(ledger: &Ledger, day: &str) -> u32 {
    ledger
        .entries
        .values()
        .filter(|e| e.state == EntryState::Started && e.started_day.as_deref() == Some(day))
        .count() as u32
}

pub struct Cli {
    pub program: PathBuf,
    pub repo: PathBuf,
}

impl Cli {
    fn call(&self, args: &[&OsStr]) -> Result<(Option<i32>, serde_json::Value), String> {
        let output = Command::new(&self.program)
            .args(args)
            .arg("--repo")
            .arg(&self.repo)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("{} を起動できません: {e}", self.program.display()))?;
        let value = serde_json::from_slice(&output.stdout).map_err(|e| {
            format!(
                "workflow-control の出力を読めません ({e}): {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )
        })?;
        Ok((output.status.code(), value))
    }
}

impl Controller for Cli {
    fn busy(&mut self) -> Result<bool, String> {
        let (code, value) = self.call(&["status".as_ref()])?;
        if code != Some(0) {
            return Err(error_message(&value));
        }
        Ok(view_is_busy(&value["view"]))
    }

    fn received(&mut self, request: &Path) -> Result<bool, String> {
        let bytes = std::fs::read(request)
            .map_err(|e| format!("{} を読めません: {e}", request.display()))?;
        let id = serde_json::from_slice::<serde_json::Value>(&bytes)
            .ok()
            .and_then(|value| value["request_id"].as_str().map(str::to_owned))
            .ok_or_else(|| format!("{} に request_id がありません", request.display()))?;
        let (code, value) =
            self.call(&["receipt".as_ref(), "--request-id".as_ref(), id.as_ref()])?;
        if code != Some(0) {
            return Err(error_message(&value));
        }
        Ok(!value["receipt"].is_null())
    }

    fn start(&mut self, request: &Path, handoff: &Path, max_effort: Option<&str>) -> StartOutcome {
        let mut args: Vec<&OsStr> = vec![
            "start".as_ref(),
            "--request".as_ref(),
            request.as_os_str(),
            "--task-origin".as_ref(),
            handoff.as_os_str(),
        ];
        if let Some(effort) = max_effort {
            args.extend([OsStr::new("--max-effort"), OsStr::new(effort)]);
        }
        match self.call(&args) {
            Ok((code, value)) => classify_start(code, &value),
            Err(message) => StartOutcome::Unavailable(message),
        }
    }
}

// `NodeState::active`, widgets/workflow/src/model.rs:694.
pub fn view_is_busy(view: &serde_json::Value) -> bool {
    view["run"]["nodes"].as_object().is_some_and(|nodes| {
        nodes.values().any(|node| {
            matches!(
                node["state"].as_str(),
                Some("running" | "waiting" | "uncertain")
            )
        })
    })
}

fn error_message(value: &serde_json::Value) -> String {
    let error = &value["error"];
    format!(
        "{}: {}",
        error["code"].as_str().unwrap_or("unknown"),
        error["message"].as_str().unwrap_or_default()
    )
}

// Exit codes 0/1/3 and outputs of `workflow-control start`,
// docs/specs/software-factory-now.md unit U1.
pub fn classify_start(code: Option<i32>, value: &serde_json::Value) -> StartOutcome {
    let receipt = |receipt: &serde_json::Value| match receipt["status"].as_str() {
        Some("completed") => match receipt["run_id"].as_str() {
            Some(run_id) => StartOutcome::Started {
                run_id: run_id.to_owned(),
            },
            None => StartOutcome::Unknown("受付済みの応答に実行 ID がありません".into()),
        },
        Some("rejected") => {
            StartOutcome::Refused(receipt["message"].as_str().unwrap_or("rejected").to_owned())
        }
        status => StartOutcome::Unknown(format!("receipt status {}", status.unwrap_or("none"))),
    };
    match code {
        Some(0) => receipt(&value["receipt"]),
        Some(3) => StartOutcome::Unknown(error_message(value)),
        _ => {
            let error = &value["error"];
            if error["receipt"]["status"].as_str() == Some("rejected") {
                return StartOutcome::Refused(error_message(value));
            }
            match error["code"].as_str() {
                Some("conflict" | "invalid_request") => StartOutcome::Refused(error_message(value)),
                Some("outcome_unknown") => StartOutcome::Unknown(error_message(value)),
                _ => StartOutcome::Unavailable(error_message(value)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::types::{AgentKind, RunEvent, RunId, Source};
    use crate::testkit::TempDir;
    use crate::workspace::{TaskMeta, Workflow, WorkspaceData};
    use std::collections::{HashMap, VecDeque};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    const DAY: Millis = 86_400_000;
    const NOW: Millis = 10 * DAY + 1_000;

    fn day(at: Millis) -> String {
        format!("2026-12-{:02}", at / DAY)
    }

    struct Rig {
        _tmp: TempDir,
        root: PathBuf,
        repo: PathBuf,
    }

    impl Rig {
        fn new(name: &str) -> Rig {
            let tmp = TempDir::new(name);
            let root = tmp.path().join("data");
            let repo = tmp.path().join("repo");
            std::fs::create_dir_all(local::tasks_dir(&repo)).unwrap();
            std::fs::create_dir_all(&root).unwrap();
            Rig {
                _tmp: tmp,
                root,
                repo,
            }
        }

        fn task(&self, id: &str, title: &str, state: &str, labels: &str) {
            std::fs::write(
                local::tasks_dir(&self.repo).join(format!("{id}.md")),
                format!(
                    "---\ntitle: {title}\nstate: {state}\nlabels: {labels}\n---\n{title} body\n"
                ),
            )
            .unwrap();
        }

        fn key_dir(&self) -> PathBuf {
            self.root.join(store::repo_key(&self.repo))
        }

        fn workspace(&self, tasks: &[(&str, TaskMeta)]) {
            let data = WorkspaceData {
                tasks: tasks
                    .iter()
                    .map(|(id, meta)| (local_key(id), meta.clone()))
                    .collect(),
                ..WorkspaceData::default()
            };
            std::fs::create_dir_all(self.key_dir()).unwrap();
            std::fs::write(
                self.key_dir().join(workspace::FILE_NAME),
                serde_json::to_vec(&data).unwrap(),
            )
            .unwrap();
        }

        fn intake(&self, now: Millis, max: u32, controller: &mut dyn Controller) -> Outcome {
            run(
                &Config {
                    root: &self.root,
                    repo: &self.repo,
                    now,
                    today: &day,
                    max_per_day: max,
                    max_effort: None,
                },
                controller,
            )
            .unwrap()
        }

        fn ledger(&self) -> Ledger {
            read_ledger(&self.root, &self.repo).unwrap()
        }

        fn requests(&self) -> PathBuf {
            directory(&self.root, &self.repo).join(REQUESTS_DIR)
        }
    }

    fn local_key(id: &str) -> String {
        workspace::task_key(&TaskRef::Local(id.into()))
    }

    fn queued(outcome: &Outcome) -> Vec<&str> {
        outcome
            .queue
            .iter()
            .map(|l| l.entry.task.as_str())
            .collect()
    }

    #[derive(Clone, Copy, Debug)]
    enum Mode {
        Complete,
        LoseReply,
        Refuse,
        Unavailable,
        PublishOnly,
    }

    #[derive(Default)]
    struct Shared {
        modes: VecDeque<Mode>,
        calls: usize,
        seen: Vec<(PathBuf, Vec<u8>)>,
        handoffs: Vec<Vec<u8>>,
        runs: HashMap<String, String>,
        busy: bool,
        busy_after_start: bool,
        delay: Duration,
    }

    #[derive(Clone, Default)]
    struct Fake(Arc<Mutex<Shared>>);

    impl Fake {
        fn with(modes: &[Mode]) -> Fake {
            let fake = Fake::default();
            fake.0.lock().unwrap().modes = modes.iter().copied().collect();
            fake
        }

        fn state(&self) -> std::sync::MutexGuard<'_, Shared> {
            self.0.lock().unwrap()
        }
    }

    impl Controller for Fake {
        fn busy(&mut self) -> Result<bool, String> {
            Ok(self.state().busy)
        }

        fn received(&mut self, request: &Path) -> Result<bool, String> {
            let bytes = std::fs::read(request).unwrap();
            let id = serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()["request_id"]
                .as_str()
                .unwrap()
                .to_owned();
            Ok(self.state().runs.contains_key(&id))
        }

        fn start(&mut self, request: &Path, handoff: &Path, _: Option<&str>) -> StartOutcome {
            let delay = self.state().delay;
            std::thread::sleep(delay);
            let mut state = self.state();
            state.calls += 1;
            let mode = state.modes.pop_front().unwrap_or(Mode::Complete);
            if matches!(mode, Mode::Unavailable) {
                return StartOutcome::Unavailable("unavailable: not published".into());
            }
            if !request.exists() {
                let id = format!("start-{}", state.calls);
                std::fs::write(request, format!("{{\"request_id\":\"{id}\"}}")).unwrap();
            }
            let bytes = std::fs::read(request).unwrap();
            state.seen.push((request.to_owned(), bytes.clone()));
            state.handoffs.push(std::fs::read(handoff).unwrap());
            let id = serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()["request_id"]
                .as_str()
                .unwrap()
                .to_owned();
            if matches!(mode, Mode::PublishOnly) {
                return StartOutcome::Unavailable("unavailable: published, not sent".into());
            }
            if matches!(mode, Mode::Refuse) && !state.runs.contains_key(&id) {
                return StartOutcome::Refused("conflict: refused".into());
            }
            let next = format!("run-{}", state.runs.len() + 1);
            let run_id = state.runs.entry(id).or_insert(next).clone();
            if state.busy_after_start {
                state.busy = true;
            }
            match mode {
                Mode::LoseReply => StartOutcome::Unknown("outcome_unknown: lost".into()),
                _ => StartOutcome::Started { run_id },
            }
        }
    }

    #[test]
    fn only_ready_local_factory_tasks_are_queued() {
        let rig = Rig::new("intake-ready");
        rig.task("t-1", "Ready", "open", "factory");
        rig.task("t-2", "Closed", "closed", "factory");
        rig.task("t-3", "Canceled", "open", "factory, bug");
        rig.task("t-4", "Done in plan", "open", "factory");
        rig.task("t-5", "Unlabelled", "open", "bug");
        rig.task("t-6", "Other case", "open", "Factory");
        rig.task("t-7", "Backlog", "open", "bug, factory");
        let meta = |workflow| TaskMeta {
            workflow: Some(workflow),
            ..TaskMeta::default()
        };
        rig.workspace(&[
            ("t-3", meta(Workflow::Canceled)),
            ("t-4", meta(Workflow::Done)),
            ("t-7", meta(Workflow::Backlog)),
        ]);
        let mut issue = crate::testkit::labelled(crate::testkit::issue(9, "Issue"), &[LABEL]);
        issue.body = Some("body".into());
        std::fs::write(
            store::gh_cache(&rig.root, &store::repo_key(&rig.repo)),
            serde_json::to_vec(&serde_json::json!({
                "repo": crate::testkit::REPO, "tasks": [issue], "fetched": 1
            }))
            .unwrap(),
        )
        .unwrap();
        let mut fake = Fake::default();
        fake.state().busy = true;
        let outcome = rig.intake(NOW, 5, &mut fake);
        assert_eq!(queued(&outcome), ["t-1", "t-7"]);
        assert_eq!(outcome.reason, Some(Reason::WorkflowBusy));
        assert_eq!(fake.state().calls, 0);
        let keys: Vec<String> = rig.ledger().entries.into_keys().collect();
        assert_eq!(keys, [local_key("t-1"), local_key("t-7")]);

        let mut facts = Facts::load(&rig.root, &rig.repo, NOW).unwrap();
        assert!(
            facts
                .tasks
                .iter()
                .any(|t| t.r#ref.source() == Source::GitHub)
        );
        let mut marker = crate::testkit::labelled(crate::testkit::local("x", "Marker"), &[LABEL]);
        marker.r#ref = TaskRef::Code {
            path: "src/main.rs".into(),
            key: "k".into(),
        };
        facts.tasks.push(marker);
        let candidates: Vec<String> = facts.candidates().into_keys().collect();
        assert_eq!(candidates, [local_key("t-1"), local_key("t-7")]);
    }

    #[test]
    fn unresolved_prerequisite_keeps_a_task_out() {
        let rig = Rig::new("intake-prereq");
        rig.task("t-1", "Needs t-0", "open", "factory");
        rig.task("t-2", "Needs an issue", "open", "factory");
        let blocked = |key: String| TaskMeta {
            blocked_by: vec![key],
            ..TaskMeta::default()
        };
        let issue_key = workspace::task_key(&TaskRef::GitHub {
            repo: crate::testkit::REPO.into(),
            number: 4,
        });
        rig.workspace(&[
            ("t-1", blocked(local_key("t-0"))),
            ("t-2", blocked(issue_key)),
        ]);
        let mut fake = Fake::default();
        fake.state().busy = true;

        let outcome = rig.intake(NOW, 5, &mut fake);
        assert!(outcome.queue.is_empty(), "unloaded prerequisites");

        rig.task("t-0", "Prerequisite", "open", "");
        let outcome = rig.intake(NOW + 1, 5, &mut fake);
        assert!(outcome.queue.is_empty(), "an open prerequisite");

        rig.task("t-0", "Prerequisite", "closed", "");
        let outcome = rig.intake(NOW + 2, 5, &mut fake);
        assert_eq!(queued(&outcome), ["t-1"], "the issue stays unloaded");
    }

    #[test]
    fn budget_caps_starts_per_local_day() {
        let rig = Rig::new("intake-budget");
        rig.task("t-1", "First", "open", "factory");
        rig.task("t-2", "Second", "open", "factory");
        let mut fake = Fake::default();

        let first = rig.intake(NOW, 1, &mut fake);
        assert_eq!(first.started.as_ref().unwrap().entry.task, "t-1");
        assert_eq!(
            first.budget,
            Budget {
                day: day(NOW),
                used: 1,
                max: 1
            }
        );
        let again = rig.intake(NOW + 60_000, 1, &mut fake);
        assert_eq!(again.started, None);
        assert_eq!(again.reason, Some(Reason::BudgetReached));
        assert_eq!(queued(&again), ["t-2"]);
        assert_eq!(fake.state().calls, 1);

        let next_day = rig.intake(NOW + DAY, 1, &mut fake);
        let started = next_day.started.unwrap();
        assert_eq!(started.entry.task, "t-2");
        assert_eq!(started.entry.started_day, Some(day(NOW + DAY)));
        assert_eq!(next_day.budget.used, 1);
        assert_eq!(fake.state().runs.len(), 2);
    }

    #[test]
    fn submitted_entry_is_replayed_after_restart() {
        let rig = Rig::new("intake-replay");
        rig.task("t-1", "Lost reply", "open", "factory");
        let mut fake = Fake::with(&[Mode::LoseReply, Mode::Complete]);

        let first = rig.intake(NOW, 1, &mut fake);
        assert_eq!(first.reason, Some(Reason::StartUnresolved));
        let entry = &rig.ledger().entries[&local_key("t-1")];
        assert_eq!(entry.state, EntryState::Submitted);
        let request = entry.request.clone().unwrap();
        assert_eq!(request, rig.requests().join("1.json"));

        let second = rig.intake(NOW + 1, 1, &mut fake);
        let recovered = second.recovered.unwrap();
        assert_eq!(recovered.entry.state, EntryState::Started);
        assert_eq!(recovered.entry.run_id.as_deref(), Some("run-1"));
        assert_eq!(recovered.entry.attempts, 1);
        assert_eq!(second.started, None);

        let state = fake.state();
        assert_eq!(state.seen.len(), 2);
        assert_eq!(state.seen[0], state.seen[1]);
        assert_eq!(state.seen[0].0, request);
        assert_eq!(state.runs.len(), 1);
    }

    #[test]
    fn unpublished_request_is_requeued_under_the_budget() {
        let rig = Rig::new("intake-unpublished-budget");
        rig.task("t-1", "Started today", "open", "factory");
        rig.task("t-2", "Never published", "open", "factory");
        let mut fake = Fake::with(&[Mode::Complete, Mode::Unavailable]);

        rig.intake(NOW, 2, &mut fake);
        let second = rig.intake(NOW + 1, 2, &mut fake);
        assert_eq!(second.reason, Some(Reason::StartUnresolved));
        let entry = &rig.ledger().entries[&local_key("t-2")];
        assert_eq!(entry.state, EntryState::Submitted);
        assert!(!entry.request.as_ref().unwrap().exists());

        let third = rig.intake(NOW + 2, 1, &mut fake);
        assert_eq!(third.reason, Some(Reason::BudgetReached));
        assert_eq!(third.recovered, None);
        assert_eq!(third.started, None);
        assert_eq!(third.budget.used, 1);
        assert_eq!(queued(&third), ["t-2"]);
        let entry = &rig.ledger().entries[&local_key("t-2")];
        assert_eq!(entry.state, EntryState::Queued);
        assert_eq!(entry.request, None);
        assert_eq!(entry.handoff, None);
        assert_eq!(fake.state().calls, 2);
    }

    #[test]
    fn unpublished_request_of_an_ineligible_task_is_not_started() {
        let rig = Rig::new("intake-unpublished-ineligible");
        rig.task("t-1", "Closed after the failure", "open", "factory");
        let mut fake = Fake::with(&[Mode::Unavailable]);

        let first = rig.intake(NOW, 5, &mut fake);
        assert_eq!(first.reason, Some(Reason::StartUnresolved));
        assert_eq!(
            rig.ledger().entries[&local_key("t-1")].state,
            EntryState::Submitted
        );

        rig.task("t-1", "Closed after the failure", "closed", "factory");
        let second = rig.intake(NOW + 1, 5, &mut fake);
        assert_eq!(second.reason, Some(Reason::QueueEmpty));
        assert_eq!(second.recovered, None);
        assert_eq!(second.started, None);
        assert_eq!(
            rig.ledger().entries[&local_key("t-1")].state,
            EntryState::Withdrawn
        );
        assert_eq!(fake.state().calls, 1);
    }

    #[test]
    fn a_published_request_never_received_waits_for_readiness_and_budget() {
        let rig = Rig::new("intake-published-unsent");
        rig.task("t-1", "Interrupted after publishing", "open", "factory");
        let mut fake = Fake::with(&[Mode::PublishOnly]);

        let first = rig.intake(NOW, 5, &mut fake);
        assert_eq!(first.reason, Some(Reason::StartUnresolved));
        let entry = &rig.ledger().entries[&local_key("t-1")];
        assert_eq!(entry.state, EntryState::Submitted);
        assert!(entry.request.as_ref().unwrap().is_file());

        let over_budget = rig.intake(NOW + 1, 0, &mut fake);
        assert_eq!(over_budget.recovered, None);
        assert_eq!(over_budget.started, None);
        assert_eq!(over_budget.reason, Some(Reason::SubmittedUnresolved));
        assert!(fake.state().runs.is_empty());

        rig.task("t-1", "Interrupted after publishing", "closed", "factory");
        let closed = rig.intake(NOW + 2, 5, &mut fake);
        assert_eq!(closed.recovered, None);
        assert_eq!(closed.started, None);
        assert_eq!(closed.reason, Some(Reason::SubmittedUnresolved));
        assert!(fake.state().runs.is_empty());
        let entry = &rig.ledger().entries[&local_key("t-1")];
        assert_eq!(entry.state, EntryState::Submitted);
        assert_eq!(entry.request, Some(rig.requests().join("1.json")));
        assert!(rig.requests().join("1.json").is_file());
        assert_eq!(fake.state().calls, 1);
    }

    #[test]
    fn a_request_still_queued_in_workflow_is_sent_again_not_replaced() {
        let rig = Rig::new("intake-queued-in-workflow");
        rig.task("t-1", "Accepted after the timeout", "open", "factory");
        let mut fake = Fake::with(&[Mode::PublishOnly]);

        let first = rig.intake(NOW, 5, &mut fake);
        assert_eq!(first.reason, Some(Reason::StartUnresolved));

        let second = rig.intake(NOW + 1, 5, &mut fake);
        let recovered = second.recovered.unwrap();
        assert_eq!(recovered.entry.state, EntryState::Started);
        assert_eq!(recovered.entry.request, Some(rig.requests().join("1.json")));
        assert_eq!(second.started, None);
        assert!(!rig.requests().join("1.refused.json").exists());
        assert!(!rig.requests().join("2.json").exists());
        assert_eq!(fake.state().runs.len(), 1);
    }

    #[test]
    fn refused_start_requeues_with_a_new_request() {
        let rig = Rig::new("intake-refused");
        rig.task("t-1", "Refused once", "open", "factory");
        let mut fake = Fake::with(&[Mode::Refuse, Mode::Complete]);

        let first = rig.intake(NOW, 3, &mut fake);
        assert_eq!(first.reason, Some(Reason::StartRefused));
        assert_eq!(queued(&first), ["t-1"]);
        let entry = &rig.ledger().entries[&local_key("t-1")];
        assert_eq!(entry.state, EntryState::Queued);
        assert_eq!(entry.request, None);
        assert!(rig.requests().join("1.refused.json").is_file());
        assert!(!rig.requests().join("1.json").exists());

        let second = rig.intake(NOW + 1, 3, &mut fake);
        let started = second.started.unwrap();
        assert_eq!(started.entry.request, Some(rig.requests().join("2.json")));
        assert_eq!(started.entry.attempts, 2);
        assert!(rig.requests().join("1.refused.json").is_file());
        let state = fake.state();
        assert_ne!(state.seen[0].1, state.seen[1].1);
        assert_eq!(state.runs.len(), 1);
    }

    #[test]
    fn a_task_with_a_workflow_result_is_never_queued() {
        let rig = Rig::new("intake-result");
        rig.task("t-1", "Run from the window", "open", "factory");
        rig.task("t-2", "Queued first", "open", "factory");
        let mut fake = Fake::default();
        fake.state().busy = true;
        assert_eq!(queued(&rig.intake(NOW, 5, &mut fake)), ["t-1", "t-2"]);

        let result = |task: &str| workflow_links::ResultLink {
            schema_version: 1,
            repo: rig.repo.clone(),
            task: task.into(),
            task_key: local_key(task),
            run_id: format!("run-{task}"),
            title: task.into(),
            state: "running".into(),
            target_digest: None,
            definition_digest: "d".into(),
            summary: String::new(),
            pr_url: None,
            updated_at: 1,
            source: "workflow_agent_reports".into(),
        };
        let dir = workflow_links::directory(&rig.root, &rig.repo);
        std::fs::create_dir_all(&dir).unwrap();
        for task in ["t-1", "t-3"] {
            std::fs::write(
                dir.join(format!("run-{task}.json")),
                serde_json::to_vec(&result(task)).unwrap(),
            )
            .unwrap();
        }
        rig.task("t-3", "Started elsewhere", "open", "factory");
        fake.state().busy = false;

        let outcome = rig.intake(NOW + 1, 5, &mut fake);
        assert_eq!(outcome.started.unwrap().entry.task, "t-2");
        let ledger = rig.ledger();
        assert_eq!(
            ledger.entries[&local_key("t-1")].state,
            EntryState::Withdrawn
        );
        assert!(!ledger.entries.contains_key(&local_key("t-3")));
        let handoffs = &fake.state().handoffs;
        assert_eq!(handoffs.len(), 1);
    }

    #[test]
    fn a_queued_task_whose_file_cannot_be_read_stays_queued() {
        let rig = Rig::new("intake-unreadable-file");
        rig.task("t-1", "Saved mid-edit", "open", "factory");
        let mut fake = Fake::default();
        fake.state().busy = true;
        assert_eq!(queued(&rig.intake(NOW, 5, &mut fake)), ["t-1"]);

        std::fs::write(
            local::tasks_dir(&rig.repo).join("t-1.md"),
            "---\nstate: open\n",
        )
        .unwrap();
        fake.state().busy = false;
        let second = rig.intake(NOW + 1, 5, &mut fake);
        assert_eq!(second.started, None);
        assert_eq!(queued(&second), ["t-1"]);
        assert_eq!(
            rig.ledger().entries[&local_key("t-1")].state,
            EntryState::Queued
        );

        rig.task("t-1", "Saved mid-edit", "open", "factory");
        let third = rig.intake(NOW + 2, 5, &mut fake);
        assert_eq!(third.started.unwrap().entry.task, "t-1");
    }

    #[test]
    fn an_unreadable_tasks_folder_leaves_the_queue_untouched() {
        use std::os::unix::fs::PermissionsExt;
        let rig = Rig::new("intake-unreadable-folder");
        rig.task("t-1", "Waiting", "open", "factory");
        let mut fake = Fake::default();
        fake.state().busy = true;
        assert_eq!(queued(&rig.intake(NOW, 5, &mut fake)), ["t-1"]);

        let dir = local::tasks_dir(&rig.repo);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o000)).unwrap();
        fake.state().busy = false;
        let config = Config {
            root: &rig.root,
            repo: &rig.repo,
            now: NOW + 1,
            today: &day,
            max_per_day: 5,
            max_effort: None,
        };
        let failed = run(&config, &mut fake);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(failed.is_err(), "{failed:?}");
        assert_eq!(
            rig.ledger().entries[&local_key("t-1")].state,
            EntryState::Queued
        );

        let third = rig.intake(NOW + 2, 5, &mut fake);
        assert_eq!(third.started.unwrap().entry.task, "t-1");
    }

    #[test]
    fn outcome_unknown_blocks_new_starts() {
        let rig = Rig::new("intake-unknown");
        rig.task("t-1", "Unknown", "open", "factory");
        rig.task("t-2", "Waiting", "open", "factory");
        let mut fake = Fake::with(&[Mode::LoseReply, Mode::LoseReply, Mode::LoseReply]);

        rig.intake(NOW, 5, &mut fake);
        for at in 1..=2 {
            let outcome = rig.intake(NOW + at, 5, &mut fake);
            assert_eq!(outcome.reason, Some(Reason::SubmittedUnresolved));
            assert_eq!(outcome.started, None);
            assert_eq!(queued(&outcome), ["t-1", "t-2"]);
        }
        let ledger = rig.ledger();
        assert_eq!(
            ledger.entries[&local_key("t-1")].state,
            EntryState::Submitted
        );
        assert_eq!(ledger.entries[&local_key("t-2")].state, EntryState::Queued);
        let state = fake.state();
        assert_eq!(state.calls, 3);
        assert!(state.seen.iter().all(|(path, _)| path == &state.seen[0].0));
    }

    #[test]
    fn handoff_reuses_the_tasks_workflow_identity() {
        let rig = Rig::new("intake-handoff");
        rig.task("t-1", "Same identity", "open", "factory");
        let mut fake = Fake::default();
        let outcome = rig.intake(NOW, 1, &mut fake);
        let passed: serde_json::Value = serde_json::from_slice(&fake.state().handoffs[0]).unwrap();

        let task = local::Scan::new(rig.repo.clone())
            .poll(NOW)
            .unwrap()
            .remove(0);
        let reference = workflow_links::handoff(&rig.root, &rig.repo, &task, NOW).unwrap();
        let expected: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&reference).unwrap()).unwrap();
        assert_eq!(passed, expected);
        assert_eq!(passed["task"], "t-1");
        assert_eq!(passed["task_key"], local_key("t-1"));
        assert_eq!(
            passed["objective"],
            "# Same identity\n\nSame identity body\n"
        );
        let handoff = outcome.started.unwrap().entry.handoff.unwrap();
        assert_eq!(handoff.parent(), reference.parent());
    }

    #[test]
    fn a_task_with_an_open_tasks_run_is_not_started() {
        let rig = Rig::new("intake-open-run");
        rig.task("t-1", "Agent running", "open", "factory");
        rig.workspace(&[(
            "t-1",
            TaskMeta {
                workflow: Some(Workflow::Todo),
                ..TaskMeta::default()
            },
        )]);
        let log = store::runs_log(&rig.root, &store::repo_key(&rig.repo));
        let run = RunId::new("run-1");
        runs::append(
            &log,
            &RunEvent::RunStarted {
                run: run.clone(),
                task: TaskRef::Local("t-1".into()),
                agent: AgentKind::Claude,
                workdir: rig.repo.clone(),
                branch: None,
                label: runs::label(&run),
                at: 1_000,
                auto: None,
            },
        )
        .unwrap();
        let mut fake = Fake::default();

        let outcome = rig.intake(NOW, 5, &mut fake);
        assert_eq!(outcome.reason, Some(Reason::QueueEmpty));
        assert_eq!(fake.state().calls, 0);

        runs::append(&log, &RunEvent::RunClosed { run, at: 2_000 }).unwrap();
        let outcome = rig.intake(NOW + 1, 5, &mut fake);
        assert_eq!(outcome.started.unwrap().entry.task, "t-1");
    }

    #[test]
    fn concurrent_intakes_serialize_on_the_ledger_lock() {
        let rig = Arc::new(Rig::new("intake-concurrent"));
        rig.task("t-1", "Once", "open", "factory");
        let fake = Fake::default();
        {
            let mut state = fake.state();
            state.delay = Duration::from_millis(200);
            state.busy_after_start = true;
        }
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let threads: Vec<_> = (0..2)
            .map(|_| {
                let (rig, mut fake, barrier) = (rig.clone(), fake.clone(), barrier.clone());
                std::thread::spawn(move || {
                    barrier.wait();
                    rig.intake(NOW, 5, &mut fake)
                })
            })
            .collect();
        let outcomes: Vec<Outcome> = threads.into_iter().map(|t| t.join().unwrap()).collect();
        assert_eq!(outcomes.iter().filter(|o| o.started.is_some()).count(), 1);
        assert!(
            outcomes
                .iter()
                .any(|o| o.reason == Some(Reason::WorkflowBusy))
        );
        let state = fake.state();
        assert_eq!(state.calls, 1);
        assert_eq!(state.runs.len(), 1);
    }

    #[test]
    fn start_output_is_classified_by_the_u1_contract() {
        let json = |text: &str| serde_json::from_str::<serde_json::Value>(text).unwrap();
        assert_eq!(
            classify_start(
                Some(0),
                &json(r#"{"receipt":{"status":"completed","run_id":"run-9"},"replayed":true}"#)
            ),
            StartOutcome::Started {
                run_id: "run-9".into()
            }
        );
        assert!(matches!(
            classify_start(
                Some(0),
                &json(r#"{"receipt":{"status":"rejected","run_id":null}}"#)
            ),
            StartOutcome::Refused(_)
        ));
        assert!(matches!(
            classify_start(Some(0), &json(r#"{"receipt":{"status":"dispatching"}}"#)),
            StartOutcome::Unknown(_)
        ));
        for code in ["conflict", "invalid_request"] {
            let value = json(&format!(r#"{{"error":{{"code":"{code}","message":"m"}}}}"#));
            assert!(matches!(
                classify_start(Some(1), &value),
                StartOutcome::Refused(_)
            ));
        }
        assert!(matches!(
            classify_start(
                Some(3),
                &json(r#"{"error":{"code":"outcome_unknown","message":"m"}}"#)
            ),
            StartOutcome::Unknown(_)
        ));
        for code in ["unavailable", "not_controller", "storage"] {
            let value = json(&format!(r#"{{"error":{{"code":"{code}","message":"m"}}}}"#));
            assert!(matches!(
                classify_start(Some(1), &value),
                StartOutcome::Unavailable(_)
            ));
        }
        assert!(view_is_busy(&json(
            r#"{"run":{"nodes":{"a":{"state":"succeeded"},"b":{"state":"waiting"}}}}"#
        )));
        assert!(!view_is_busy(&json(
            r#"{"run":{"nodes":{"a":{"state":"succeeded"},"b":{"state":"failed"}}}}"#
        )));
        assert!(!view_is_busy(&json(r#"{"run":null}"#)));
    }
}
