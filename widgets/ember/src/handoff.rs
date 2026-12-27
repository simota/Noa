//! Explicit, immutable handoffs to Workflow's deferred start form.
//!
//! Opening a window is not evidence that a Workflow run was created. This
//! version intentionally does not invent a Workflow identity or track its run.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::model::{MAX_TEXT_BYTES, Run, RunKind, RunStatus, Scope, valid_id};
use crate::store;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreparedHandoff {
    pub path: PathBuf,
    pub repo: PathBuf,
    pub title: String,
    pub objective: String,
}

#[derive(Serialize)]
struct Handoff<'a> {
    schema_version: u32,
    origin_kind: &'static str,
    ember_run_id: &'a str,
    repo: &'a Path,
    title: &'a str,
    objective: &'a str,
    objective_digest: String,
}

fn repository(path: &Path) -> Result<PathBuf, String> {
    let mut command = Command::new("git");
    command
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-C",
        ])
        .arg(path)
        .args(["rev-parse", "--show-toplevel"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for (key, _) in std::env::vars_os() {
        if key.as_encoded_bytes().starts_with(b"GIT_") {
            command.env_remove(key);
        }
    }
    let mut child = command
        .spawn()
        .map_err(|_| "Gitリポジトリを確認できません")?;
    let output = child.stdout.take().ok_or("Gitの応答を取得できません")?;
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        output.take(4097).read_to_end(&mut bytes).map(|_| bytes)
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    // Git mostly answers in a few milliseconds: look often at first, then less.
    let mut pause = Duration::from_micros(500);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(pause);
                pause = (pause * 2).min(Duration::from_millis(25));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return Err("Gitリポジトリの確認を完了できませんでした".into());
            }
        }
    };
    let bytes = reader
        .join()
        .map_err(|_| "Gitの応答を確認できません")?
        .map_err(|_| "Gitの応答を読み取れません")?;
    if !status.success() || bytes.len() > 4096 {
        return Err("選択したプロジェクトはGitリポジトリではありません".into());
    }
    // Exactly one newline ends git's line; a path that itself ends in a
    // newline then holds a control character and is refused below, never
    // taken for its sibling without one (review 2 #4).
    let value =
        std::str::from_utf8(&bytes).map_err(|_| "プロジェクトのパスはUTF-8である必要があります")?;
    let value = value.strip_suffix('\n').unwrap_or(value);
    if value.chars().any(char::is_control) {
        return Err("プロジェクトのパスに制御文字があります".into());
    }
    std::fs::canonicalize(value).map_err(|_| "プロジェクトの保存先を確認できません".into())
}

/// What the service checked for a handoff that the run alone does not say.
#[derive(Clone, Debug, Default)]
pub struct Source {
    /// A change run's worktree, verified as the one Ember made and still
    /// registered (review 2 #10). Workflow is started on it.
    pub worktree: Option<PathBuf>,
    /// For a change a conversation delegated: what the user wrote in that
    /// conversation (`None` inside when it was deleted). The run's own
    /// objective was written by the agent.
    pub original: Option<Option<String>>,
}

pub fn prepare(root: &Path, run: &Run, source: &Source) -> Result<PreparedHandoff, String> {
    if run.status != RunStatus::Completed || !valid_id(&run.id) {
        return Err("完了済みの依頼を選択してください".into());
    }
    let Scope::Project { root: project } = &run.scope else {
        return Err("Workflowに引き継ぐにはプロジェクトを選択して依頼してください".into());
    };
    let answer = run.answer.as_deref().ok_or("引き継ぐ結果がありません")?;
    // The user's words and an agent's are never presented as the same.
    let request = match &source.original {
        None => format!("## ユーザーの依頼\n{}", run.objective),
        Some(original) => format!(
            "## ユーザーの依頼（会話での元の発言）\n{}\n\n## エージェントが書いた変更の指示\n{}",
            original
                .as_deref()
                .unwrap_or("（元の発言は削除されています）"),
            run.objective
        ),
    };
    let (repo, objective) = if run.kind == RunKind::Change {
        // D9: a change run's work is in its worktree; Workflow starts on
        // that worktree, never on the user's checkout with a copy of the
        // text alone.
        let worktree = source
            .worktree
            .as_deref()
            .ok_or("この変更の依頼には、エンバーが作った作業用 worktree がありません")?;
        let repo = repository(worktree)?;
        if repo != worktree {
            return Err("作業用 worktree を Workflow の対象として確認できません".into());
        }
        let base = run.worktree_base.as_deref().unwrap_or("?");
        let diff = run
            .change
            .as_ref()
            .map(|c| {
                let stat = if c.stat.trim().is_empty() {
                    "（追跡中のファイルの変更なし）".to_owned()
                } else {
                    c.stat.trim_end().to_owned()
                };
                format!("{}\n\n```\n{stat}\n```", c.headline())
            })
            .unwrap_or_else(|| "差分の記録はありません".into());
        let objective = format!(
            "エンバーから引き継いだ変更\n\n{request}\n\n## 作業用 worktree\n{}\n\nエンバーのエージェントがこの worktree（コミット {base} から作った detached checkout）に変更を残しています。エージェントの作業後、HEAD は作成時のコミットのままで、変更は未コミットでした。push の有無は確認していません。\n\n## 差分の概要\n{diff}\n\n## エージェントの報告\n{}\n\n開始前に worktree の差分を確認してください。報告は未検証です。",
            worktree.display(),
            answer
        );
        (repo, objective)
    } else {
        let objective = format!(
            "エンバーから引き継いだ依頼\n\n{request}\n\n## 参考となる回答\n{}\n\n開始前に目的と対象リポジトリを確認してください。参考となる回答は未検証の下書きです。",
            answer
        );
        (repository(Path::new(project))?, objective)
    };
    if objective.len() > MAX_TEXT_BYTES {
        return Err("引き継ぐ内容が64KiBを超えています。要約した依頼を作成してください".into());
    }
    let title: String = run
        .objective
        .lines()
        .next()
        .unwrap_or("エンバーの依頼")
        .chars()
        .filter(|c| !c.is_control())
        .take(100)
        .collect();
    let handoff = Handoff {
        schema_version: 1,
        origin_kind: "ember",
        ember_run_id: &run.id,
        repo: &repo,
        title: &title,
        objective: &objective,
        objective_digest: store::digest(objective.as_bytes()),
    };
    let bytes = serde_json::to_vec(&handoff).map_err(|e| e.to_string())?;
    let hash = store::digest(&bytes);
    let directory = root.join("handoffs");
    store::private_directory(&directory)?;
    let path = directory.join(format!("{}-{hash}.json", run.id));
    match store::read(&path, 128 * 1024)? {
        Some(existing) if existing != bytes => {
            return Err("保存済みの引き継ぎ内容が一致しません".into());
        }
        Some(_) => (),
        None => store::atomic_write(&path, &bytes)?,
    }
    Ok(PreparedHandoff {
        path,
        repo,
        title,
        objective,
    })
}

/// Resolve a bundled helper or a known development build; never a shell string.
pub fn open(prepared: &PreparedHandoff) -> Result<(), String> {
    validate_prepared(prepared)?;
    let executable = std::env::current_exe().map_err(|e| e.to_string())?;
    let parent = executable
        .parent()
        .ok_or("Workflowの実行ファイルが見つかりません")?;
    let mut candidates = vec![parent.join("Noa Workflow"), parent.join("workflow")];
    for ancestor in parent.ancestors() {
        if ancestor.file_name().is_some_and(|n| n == "widgets") {
            candidates.push(ancestor.join("workflow/target/debug/workflow"));
            candidates.push(ancestor.join("workflow/target/release/workflow"));
            break;
        }
    }
    let program = candidates
        .into_iter()
        .find(|p| p.is_file())
        .ok_or("WorkflowをビルドするかNoaの配布版から開いてください")?;
    launch(&program, prepared)
}

fn validate_prepared(prepared: &PreparedHandoff) -> Result<(), String> {
    let bytes = store::read(&prepared.path, 128 * 1024)?
        .ok_or("引き継ぎが削除されています。依頼を選び直してください")?;
    let value: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|_| "引き継ぎ内容を確認できません")?;
    if value["schema_version"] != 1
        || value["origin_kind"] != "ember"
        || value["repo"] != serde_json::to_value(&prepared.repo).map_err(|e| e.to_string())?
        || value["title"] != prepared.title
        || value["objective"] != prepared.objective
        || value["objective_digest"] != store::digest(prepared.objective.as_bytes())
    {
        return Err(
            "引き継ぎ内容がプレビューから変更されています。もう一度準備してください".into(),
        );
    }
    Ok(())
}

fn launch(program: &Path, prepared: &PreparedHandoff) -> Result<(), String> {
    let mut child = Command::new(program)
        .arg(format!("--repo={}", prepared.repo.display()))
        .arg(format!("--ember-origin={}", prepared.path.display()))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Workflowを開けません: {e}"))?;
    // A missing/old helper often exits immediately. A still-running process is
    // only a launch request, not confirmation that a window or run exists.
    let deadline = Instant::now() + Duration::from_millis(400);
    loop {
        match child.try_wait() {
            Ok(Some(status)) if !status.success() => {
                return Err("Workflowを起動できませんでした。最新版をビルドし、引き継ぎ内容を準備し直してください".into());
            }
            Ok(Some(_)) => return Ok(()),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(25)),
            Ok(None) => break,
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("Workflowの起動を確認できません: {error}"));
            }
        }
    }
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handoff_is_an_immutable_repo_scoped_draft() {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .arg(&root)
                .status()
                .unwrap()
                .success()
        );
        let mut run = Run {
            id: "run-1".into(),
            scope: Scope::Project {
                root: root.to_string_lossy().into_owned(),
            },
            objective: "入力を検証する".into(),
            answer: Some("境界条件をテストする。".into()),
            status: RunStatus::Completed,
            ..Run::default()
        };
        let a = prepare(&root.join("store"), &run, &Source::default()).unwrap();
        let b = prepare(&root.join("store"), &run, &Source::default()).unwrap();
        assert_eq!(a.path, b.path);
        let value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&a.path).unwrap()).unwrap();
        assert_eq!(value["origin_kind"], "ember");
        assert_eq!(value["repo"], root.to_string_lossy().as_ref());
        assert!(value.get("task_key").is_none());
        assert!(value.get("workflow_run_id").is_none());
        assert_eq!(
            value["objective_digest"],
            store::digest(a.objective.as_bytes())
        );
        validate_prepared(&a).unwrap();
        std::fs::remove_file(&a.path).unwrap();
        assert!(validate_prepared(&a).is_err());
        run.scope = Scope::Global;
        assert!(prepare(&root.join("store"), &run, &Source::default()).is_err());
        run.status = RunStatus::Running;
        assert!(prepare(&root.join("store"), &run, &Source::default()).is_err());
    }

    /// D9 + review 2 #10: a completed change run is handed over on its
    /// worktree (Workflow's repository is the worktree, where the
    /// uncommitted changes are), with the diff, and the user's words apart
    /// from the agent's; the draft keeps the digest checks.
    #[test]
    fn a_change_run_hands_over_its_worktree_and_diff() {
        let (_temp, top) = crate::agent::worktree::tests::repo();
        let (_s, store) = crate::agent::worktree::tests::store();
        let repository = crate::agent::worktree::repository(&top).unwrap();
        let made = crate::agent::worktree::create(
            &repository,
            &crate::agent::worktree::path_for(&store, &repository, "run-2"),
        )
        .unwrap();
        std::fs::write(made.path.join("tracked.txt"), "edited\n").unwrap();
        let mut run = Run {
            id: "run-2".into(),
            kind: RunKind::Change,
            scope: Scope::Project {
                root: top.to_string_lossy().into_owned(),
            },
            objective: "入力の検証を足す".into(),
            answer: Some("validate() を追加した。".into()),
            status: RunStatus::Completed,
            worktree: Some(made.path.to_string_lossy().into_owned()),
            worktree_base: Some(made.base.clone()),
            repository: Some(repository),
            change: Some(crate::model::ChangeSummary {
                stat: " src/lib.rs | 4 ++++\n 1 file changed, 4 insertions(+)\n".into(),
                untracked: 2,
                ..Default::default()
            }),
            ..Run::default()
        };
        let source = Source {
            worktree: Some(made.path.clone()),
            original: Some(Some("入力チェックを入れて".into())),
        };
        let prepared = prepare(&store, &run, &source).unwrap();
        assert_eq!(prepared.repo, made.path, "Workflow opens the worktree");
        let objective = &prepared.objective;
        assert!(objective.contains(&made.path.to_string_lossy().into_owned()));
        assert!(objective.contains("1 file changed, 4 insertions(+)"));
        assert!(objective.contains("未追跡 2 件"));
        assert!(objective.contains("validate() を追加した。"));
        assert!(objective.contains(&made.base));
        assert!(objective.contains("## ユーザーの依頼（会話での元の発言）\n入力チェックを入れて"));
        assert!(objective.contains("## エージェントが書いた変更の指示\n入力の検証を足す"));
        assert!(!objective.contains("コミット・プッシュはしていません"));
        validate_prepared(&prepared).unwrap();
        // The draft is still checked against its digest.
        let mut changed = prepared.clone();
        changed.objective.push('x');
        assert!(validate_prepared(&changed).is_err());
        // A change the user started is the user's request.
        let own = prepare(
            &store,
            &run,
            &Source {
                original: None,
                ..source.clone()
            },
        )
        .unwrap();
        assert!(
            own.objective
                .contains("## ユーザーの依頼\n入力の検証を足す")
        );
        assert!(!own.objective.contains("エージェントが書いた"));
        // Without the verified worktree, nothing is handed over.
        assert!(prepare(&store, &run, &Source::default()).is_err());
        run.worktree = None;
        assert!(prepare(&store, &run, &Source::default()).is_err());
    }

    #[test]
    fn a_helper_that_rejects_the_handoff_reports_failure() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let program = root.join("old-workflow");
        std::fs::write(&program, "#!/bin/sh\nexit 1\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
        let draft = PreparedHandoff {
            path: root.join("draft.json"),
            repo: root,
            title: "draft".into(),
            objective: "draft".into(),
        };
        assert!(launch(&program, &draft).is_err());
    }
}
