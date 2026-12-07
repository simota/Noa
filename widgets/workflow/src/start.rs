use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::adapters::fs;
use crate::command::{
    COMMAND_SCHEMA_VERSION, CommandError, CommandErrorCode, CommandReceipt, CommandRequest,
    MAX_COMMAND_BYTES,
};
use crate::model::{AgentChoice, WorkflowDefinition};
use crate::runner::{Intent, View};
use crate::tasks::TaskOrigin;

const MAX_OBJECTIVE_BYTES: u64 = 65_536;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ObjectiveSource {
    File(PathBuf),
    TaskHandoff(PathBuf),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartInputs {
    pub objective: ObjectiveSource,
    pub definition: Option<PathBuf>,
    pub max_effort: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Started {
    pub receipt: CommandReceipt,
    pub replayed: bool,
}

fn invalid(message: impl Into<String>) -> CommandError {
    CommandError::new(CommandErrorCode::InvalidRequest, message)
}

fn storage(message: impl Into<String>) -> CommandError {
    CommandError::new(CommandErrorCode::Storage, message)
}
pub fn parse_request(bytes: &[u8]) -> Result<CommandRequest, CommandError> {
    if bytes.len() > MAX_COMMAND_BYTES {
        return Err(invalid("要求ファイルが8MiBを超えています"));
    }
    let request: CommandRequest =
        serde_json::from_slice(bytes).map_err(|error| invalid(error.to_string()))?;
    request.digest()?;
    Ok(request)
}

pub fn read_request_file(path: &Path) -> Result<Option<CommandRequest>, CommandError> {
    let Some(bytes) = fs::read(path, MAX_COMMAND_BYTES as u64).map_err(invalid)? else {
        return Ok(None);
    };
    let request = parse_request(&bytes)?;
    if !matches!(request.intent, Intent::Start { .. }) {
        return Err(invalid("開始要求ファイルにはstartの操作が必要です"));
    }
    Ok(Some(request))
}

pub fn read_objective(
    source: &ObjectiveSource,
    repository: &Path,
) -> Result<(String, Option<TaskOrigin>), CommandError> {
    match source {
        ObjectiveSource::TaskHandoff(path) => crate::tasks::read_handoff(path, repository)
            .map(|(origin, objective)| (objective, Some(origin)))
            .map_err(invalid),
        ObjectiveSource::File(path) => {
            let bytes = fs::read(path, MAX_OBJECTIVE_BYTES)
                .map_err(invalid)?
                .ok_or_else(|| invalid("目的ファイルが見つかりません"))?;
            let objective = String::from_utf8(bytes)
                .map_err(|_| invalid("目的ファイルはUTF-8のテキストが必要です"))?;
            if objective.trim().is_empty() {
                return Err(invalid("目的ファイルが空です"));
            }
            Ok((objective, None))
        }
    }
}

pub fn read_definition(path: &Path) -> Result<WorkflowDefinition, CommandError> {
    let bytes = fs::read(path, MAX_COMMAND_BYTES as u64)
        .map_err(invalid)?
        .ok_or_else(|| invalid("定義ファイルが見つかりません"))?;
    let definition: WorkflowDefinition =
        serde_json::from_slice(&bytes).map_err(|error| invalid(error.to_string()))?;
    if let Some(issue) = definition.validate().into_iter().next() {
        return Err(invalid(format!("定義が不正です: {}", issue.message)));
    }
    Ok(definition)
}
pub fn check_max_effort(definition: &WorkflowDefinition, max: &str) -> Result<(), CommandError> {
    for node in definition
        .nodes
        .iter()
        .filter(|node| node.kind.uses_agent())
    {
        let agent = &node.agent;
        let ladder = AgentChoice::efforts(&agent.provider);
        let refuse = |reason: &str| invalid(format!("工程 {} は{reason}", node.id));
        if agent.provider == "auto" {
            return Err(refuse("エージェントがautoのためeffort上限を確認できません"));
        }
        let Some(cap) = ladder.iter().position(|effort| *effort == max) else {
            return Err(refuse(&format!(
                "{} のため effort 上限 {max:?} は使えません",
                agent.provider
            )));
        };
        let Some(effort) = agent.effort.as_deref() else {
            return Err(refuse("effortが指定されていません"));
        };
        if ladder
            .iter()
            .position(|candidate| *candidate == effort)
            .is_none_or(|rank| rank > cap)
        {
            return Err(refuse(&format!(
                "effort {effort} が上限 {max} を超えています"
            )));
        }
    }
    Ok(())
}

pub fn compose(
    view: &View,
    request_id: String,
    objective: String,
    origin_task: Option<TaskOrigin>,
    definition: Option<WorkflowDefinition>,
) -> CommandRequest {
    CommandRequest {
        schema_version: COMMAND_SCHEMA_VERSION,
        request_id,
        expected_version: view.version,
        expected_run_id: view.run.as_ref().map(|run| run.id.clone()),
        expected_planning_id: view.planning.as_ref().map(|planning| planning.id.clone()),
        intent: Intent::Start {
            objective,
            origin_task,
            definition,
        },
    }
}

pub fn request_id() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_millis());
    format!("start-{millis}-{}", std::process::id())
}
fn create_new_request_file(path: &Path, request: &CommandRequest) -> Result<bool, CommandError> {
    let bytes = serde_json::to_vec(request).map_err(|error| invalid(error.to_string()))?;
    publish_request_file(path, &bytes, |file, bytes| file.write_all(bytes))
}

fn publish_request_file(
    path: &Path,
    bytes: &[u8],
    write: impl FnOnce(&mut File, &[u8]) -> std::io::Result<()>,
) -> Result<bool, CommandError> {
    let failed = |error: std::io::Error| storage(format!("{}: {error}", path.display()));
    let name = path
        .file_name()
        .ok_or_else(|| invalid("要求ファイル名が不正です"))?;
    let parent = match path.parent() {
        Some(parent) if parent.as_os_str().is_empty() => Path::new("."),
        Some(parent) => parent,
        None => return Err(invalid("要求ファイルの保存先が不正です")),
    };
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let mut temp_name = std::ffi::OsString::from(".");
    temp_name.push(name);
    temp_name.push(format!(".{}.{nanos}.tmp", std::process::id()));
    let temp = parent.join(temp_name);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&temp)
        .map_err(failed)?;
    let published = write(&mut file, bytes)
        .and_then(|()| file.sync_all())
        .and_then(|()| match std::fs::hard_link(&temp, path) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => Ok(false),
            Err(error) => Err(error),
        });
    let removed = std::fs::remove_file(&temp);
    let published = published.map_err(failed)?;
    removed
        .and_then(|()| File::open(parent)?.sync_all())
        .map_err(failed)?;
    Ok(published)
}
pub fn start(
    repository: &Path,
    request_file: &Path,
    inputs: &StartInputs,
    status: impl FnOnce() -> Result<View, CommandError>,
    submit: impl FnOnce(CommandRequest) -> Result<CommandReceipt, CommandError>,
) -> Result<Started, CommandError> {
    if let Some(request) = read_request_file(request_file)? {
        return Ok(Started {
            receipt: submit(request)?,
            replayed: true,
        });
    }
    let (objective, origin_task) = read_objective(&inputs.objective, repository)?;
    let definition = inputs
        .definition
        .as_deref()
        .map(read_definition)
        .transpose()?;
    let view = status()?;
    if let Some(max) = &inputs.max_effort {
        check_max_effort(definition.as_ref().unwrap_or(&view.definition), max)?;
    }
    let request = compose(&view, request_id(), objective, origin_task, definition);
    request.digest()?;
    if !create_new_request_file(request_file, &request)? {
        let request = read_request_file(request_file)?
            .ok_or_else(|| storage("作成済みの要求ファイルを読めません"))?;
        return Ok(Started {
            receipt: submit(request)?,
            replayed: true,
        });
    }
    Ok(Started {
        receipt: submit(request)?,
        replayed: false,
    })
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::os::unix::fs::PermissionsExt;

    use super::*;
    use crate::adapters::git;
    use crate::model::NodeKind;
    use crate::runner::Connection;

    fn view(repository: &Path, definition: WorkflowDefinition) -> View {
        View {
            repository: repository.to_owned(),
            definition,
            version: 5,
            run: None,
            connection: Connection::Connected,
            notice: None,
            can_control: true,
            deferred: true,
            presets: Vec::new(),
            planning: None,
        }
    }

    fn agents(provider: &str, effort: Option<&str>) -> WorkflowDefinition {
        let mut definition = WorkflowDefinition::standard();
        for node in &mut definition.nodes {
            if node.kind.uses_agent() {
                node.agent.provider = provider.into();
                node.agent.effort = effort.map(str::to_owned);
            }
        }
        definition
    }

    fn git_repository(base: &Path, name: &str) -> PathBuf {
        let repository = base.join(name);
        std::fs::create_dir(&repository).unwrap();
        git::command(&repository, &["init", "-q"]).unwrap();
        git::repository(&repository).unwrap()
    }

    fn objective_inputs(directory: &Path) -> StartInputs {
        let path = directory.join("objective.md");
        std::fs::write(&path, "Build the unit\n").unwrap();
        StartInputs {
            objective: ObjectiveSource::File(path),
            definition: None,
            max_effort: None,
        }
    }

    fn receipt(request: &CommandRequest) -> CommandReceipt {
        let mut receipt = CommandReceipt::new(request, request.digest().unwrap(), 1);
        receipt.status = crate::command::CommandStatus::Completed;
        receipt.version = 6;
        receipt
    }

    fn no_status() -> Result<View, CommandError> {
        panic!("a replay must not read status")
    }

    #[test]
    fn existing_request_file_is_replayed_unchanged() {
        let directory = tempfile::tempdir().unwrap();
        let base = directory.path().canonicalize().unwrap();
        let request = compose(
            &view(&base, agents("codex", Some("high"))),
            "start-1-2".into(),
            "Saved objective".into(),
            None,
            Some(agents("claude", Some("low"))),
        );
        let file = base.join("unit.start.1.json");
        let bytes = serde_json::to_vec(&request).unwrap();
        std::fs::write(&file, &bytes).unwrap();
        let inputs = StartInputs {
            objective: ObjectiveSource::File(base.join("missing-objective.md")),
            definition: Some(base.join("missing-definition.json")),
            max_effort: Some("not-an-effort".into()),
        };
        let submitted = RefCell::new(None);
        let started = start(&base, &file, &inputs, no_status, |request| {
            let receipt = receipt(&request);
            submitted.replace(Some(request));
            Ok(receipt)
        })
        .unwrap();
        assert!(started.replayed);
        let submitted = submitted.into_inner().unwrap();
        assert_eq!(serde_json::to_vec(&submitted).unwrap(), bytes);
        assert_eq!(submitted.request_id, "start-1-2");
        assert_eq!(started.receipt.request_id, "start-1-2");
        assert_eq!(std::fs::read(&file).unwrap(), bytes);

        let mut other = request;
        other.intent = Intent::Pause;
        std::fs::write(&file, serde_json::to_vec(&other).unwrap()).unwrap();
        let error = start(&base, &file, &inputs, no_status, |_| -> Result<_, _> {
            panic!("a non-start request file must not be submitted")
        })
        .unwrap_err();
        assert_eq!(error.code, CommandErrorCode::InvalidRequest);
    }

    #[test]
    fn request_file_is_written_before_submission() {
        let directory = tempfile::tempdir().unwrap();
        let base = directory.path().canonicalize().unwrap();
        let inputs = objective_inputs(&base);
        let file = base.join("spec.start.1.json");
        let observed = RefCell::new(None);
        let error = start(
            &base,
            &file,
            &inputs,
            || Ok(view(&base, agents("codex", Some("high")))),
            |request| {
                let metadata = std::fs::symlink_metadata(&file).unwrap();
                assert!(metadata.is_file());
                assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
                let saved = std::fs::read(&file).unwrap();
                assert_eq!(saved, serde_json::to_vec(&request).unwrap());
                observed.replace(Some(saved));
                Err(CommandError::new(
                    CommandErrorCode::OutcomeUnknown,
                    "reply lost",
                ))
            },
        )
        .unwrap_err();
        assert_eq!(error.code, CommandErrorCode::OutcomeUnknown);
        let saved = observed.into_inner().unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), saved);
        let request: CommandRequest = serde_json::from_slice(&saved).unwrap();
        assert_eq!(request.expected_version, 5);
        assert!(request.request_id.starts_with("start-"));
        let Intent::Start {
            objective,
            origin_task,
            definition,
        } = &request.intent
        else {
            panic!("expected a start intent");
        };
        assert_eq!(objective, "Build the unit\n");
        assert!(origin_task.is_none() && definition.is_none());

        let replayed = start(&base, &file, &inputs, no_status, |request| {
            Ok(receipt(&request))
        })
        .unwrap();
        assert!(replayed.replayed);
        assert_eq!(replayed.receipt.request_id, request.request_id);
    }

    fn entries(directory: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_partial_request_is_never_visible_and_a_failed_write_leaves_nothing() {
        let directory = tempfile::tempdir().unwrap();
        let base = directory.path().canonicalize().unwrap();
        let file = base.join("unit.start.1.json");
        let request = compose(
            &view(&base, agents("codex", Some("high"))),
            "start-1-2".into(),
            "Saved objective".into(),
            None,
            None,
        );
        let bytes = serde_json::to_vec(&request).unwrap();
        let error = publish_request_file(&file, &bytes, |out, bytes| {
            out.write_all(&bytes[..bytes.len() / 2])?;
            out.sync_all()?;
            assert!(read_request_file(&file).unwrap().is_none());
            Err(std::io::Error::other("disk full"))
        })
        .unwrap_err();
        assert_eq!(error.code, CommandErrorCode::Storage);
        assert!(std::fs::symlink_metadata(&file).is_err());
        assert!(entries(&base).is_empty(), "{:?}", entries(&base));

        let mut winner = request.clone();
        winner.request_id = "start-1-3".into();
        let published = publish_request_file(&file, &bytes, |out, bytes| {
            assert!(create_new_request_file(&file, &winner).unwrap());
            out.write_all(bytes)
        })
        .unwrap();
        assert!(!published);
        assert_eq!(
            std::fs::read(&file).unwrap(),
            serde_json::to_vec(&winner).unwrap()
        );
        assert_eq!(entries(&base), ["unit.start.1.json"]);
        let metadata = std::fs::symlink_metadata(&file).unwrap();
        assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
    }

    #[test]
    fn a_request_published_by_a_concurrent_caller_is_replayed() {
        let directory = tempfile::tempdir().unwrap();
        let base = directory.path().canonicalize().unwrap();
        let inputs = objective_inputs(&base);
        let file = base.join("unit.start.1.json");
        let winner = compose(
            &view(&base, agents("codex", Some("high"))),
            "start-1-9".into(),
            "Concurrent objective".into(),
            None,
            None,
        );
        let submitted = RefCell::new(None);
        let started = start(
            &base,
            &file,
            &inputs,
            || {
                assert!(create_new_request_file(&file, &winner).unwrap());
                Ok(view(&base, agents("codex", Some("high"))))
            },
            |request| {
                let receipt = receipt(&request);
                submitted.replace(Some(request));
                Ok(receipt)
            },
        )
        .unwrap();
        assert!(started.replayed);
        assert_eq!(
            serde_json::to_vec(&submitted.into_inner().unwrap()).unwrap(),
            serde_json::to_vec(&winner).unwrap()
        );
        assert_eq!(entries(&base), ["objective.md", "unit.start.1.json"]);
    }

    #[test]
    fn task_origin_handoff_fills_origin_and_objective() {
        let directory = tempfile::tempdir().unwrap();
        let base = directory.path().canonicalize().unwrap();
        let repository = git_repository(&base, "repo");
        let other = git_repository(&base, "other");
        let handoff = base.join("handoff.json");
        std::fs::write(
            &handoff,
            serde_json::to_vec(&serde_json::json!({
                "schema_version": 1,
                "repo": repository,
                "task": "t-7",
                "task_key": "{\"local\":\"t-7\"}",
                "title": "Factory task",
                "objective": "Ship the task\nwith its criteria",
            }))
            .unwrap(),
        )
        .unwrap();
        let expected = crate::tasks::read_handoff(&handoff, &repository).unwrap();
        let inputs = StartInputs {
            objective: ObjectiveSource::TaskHandoff(handoff),
            definition: None,
            max_effort: None,
        };
        let file = base.join("task.start.1.json");
        let submitted = RefCell::new(None);
        start(
            &repository,
            &file,
            &inputs,
            || Ok(view(&repository, agents("codex", Some("high")))),
            |request| {
                let receipt = receipt(&request);
                submitted.replace(Some(request));
                Ok(receipt)
            },
        )
        .unwrap();
        let Intent::Start {
            objective,
            origin_task,
            ..
        } = submitted.into_inner().unwrap().intent
        else {
            panic!("expected a start intent");
        };
        assert_eq!(origin_task, Some(expected.0));
        assert_eq!(objective, expected.1);

        let refused = base.join("other.start.1.json");
        let error = start(&other, &refused, &inputs, no_status, |_| -> Result<_, _> {
            panic!("a handoff for another repository must not be submitted")
        })
        .unwrap_err();
        assert_eq!(error.code, CommandErrorCode::InvalidRequest);
        assert!(!refused.exists());
    }

    #[test]
    fn max_effort_caps_every_agent_stage() {
        for (effort, max) in [("medium", "medium"), ("low", "medium"), ("high", "max")] {
            check_max_effort(&agents("claude", Some(effort)), max).unwrap();
        }
        check_max_effort(&agents("codex", Some("xhigh")), "ultra").unwrap();
        for (definition, max) in [
            (agents("claude", Some("high")), "medium"),
            (agents("codex", Some("ultra")), "max"),
            (agents("claude", None), "max"),
            (agents("auto", None), "max"),
            (agents("claude", Some("low")), "ultra"),
            (agents("claude", Some("low")), "unknown"),
        ] {
            assert_eq!(
                check_max_effort(&definition, max).unwrap_err().code,
                CommandErrorCode::InvalidRequest,
                "{max}"
            );
        }
        let mut mixed = agents("claude", Some("low"));
        let verify = mixed
            .nodes
            .iter_mut()
            .find(|node| node.kind == NodeKind::Verify)
            .unwrap();
        verify.agent.effort = Some("xhigh".into());
        assert!(check_max_effort(&mixed, "high").is_err());

        let directory = tempfile::tempdir().unwrap();
        let base = directory.path().canonicalize().unwrap();
        let definition = base.join("definition.json");
        std::fs::write(&definition, serde_json::to_vec(&mixed).unwrap()).unwrap();
        let mut inputs = objective_inputs(&base);
        inputs.max_effort = Some("high".into());
        let file = base.join("capped.start.1.json");
        let saved_view = || Ok(view(&base, agents("claude", Some("low"))));
        let never = |_| -> Result<CommandReceipt, CommandError> {
            panic!("a refused effort must not be submitted")
        };
        inputs.definition = Some(definition);
        let error = start(&base, &file, &inputs, saved_view, never).unwrap_err();
        assert_eq!(error.code, CommandErrorCode::InvalidRequest);
        assert!(!file.exists());

        inputs.definition = None;
        let error = start(
            &base,
            &file,
            &inputs,
            || Ok(view(&base, agents("auto", None))),
            never,
        )
        .unwrap_err();
        assert_eq!(error.code, CommandErrorCode::InvalidRequest);
        assert!(!file.exists());
        let started = start(&base, &file, &inputs, saved_view, |request| {
            Ok(receipt(&request))
        })
        .unwrap();
        assert!(!started.replayed);
        assert!(file.exists());
    }
}
