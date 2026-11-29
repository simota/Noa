//! Reviewable drafts made from a saved request or an explicitly chosen result.
//! Frozen sources are copied as data; preparing a draft neither reads their
//! original files again nor starts an agent.

use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::context::normalize_scope;
use crate::model::{
    Attachment, MAX_ATTACHMENT_BYTES, MAX_ATTACHMENTS, MAX_CONTEXT_BYTES, MAX_TEXT_BYTES, Run,
    RunKind, RunStatus, Scope, valid_id,
};
use crate::store::{self, Store};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReuseMode {
    Request,
    Result,
}

/// A historical relationship, retained even if the original run is deleted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunOrigin {
    pub run_id: String,
    pub mode: ReuseMode,
}

impl RunOrigin {
    pub fn validate(&self) -> Result<(), String> {
        if !valid_id(&self.run_id) {
            return Err("元の依頼の識別子が不正です".into());
        }
        Ok(())
    }
}

/// The exact result the person selected, separate from the next instruction.
/// This is an agent's report, not verified evidence or additional permission.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResultReference {
    pub run_id: String,
    pub kind: RunKind,
    pub objective: String,
    pub text: String,
    pub digest: String,
}

impl ResultReference {
    pub fn validate(&self) -> Result<(), String> {
        if !valid_id(&self.run_id)
            || self.objective.trim().is_empty()
            || self.objective.len() > MAX_TEXT_BYTES
            || self.text.trim().is_empty()
            || self.text.len() > MAX_CONTEXT_BYTES
        {
            return Err("参照する結果の識別子・内容・容量を確認してください".into());
        }
        if store::digest(self.text.as_bytes()) != self.digest {
            return Err("参照する結果が保存時から変更されています".into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreparedReuse {
    pub run_id: String,
    pub mode: ReuseMode,
    pub scope: Scope,
    pub kind: RunKind,
    pub objective: String,
    pub attachments: Vec<Attachment>,
    pub reference: Option<ResultReference>,
}

fn normalized_absolute(path: &str) -> bool {
    let original = Path::new(path);
    if path.len() > 4096 || path.contains('\0') || !original.is_absolute() {
        return false;
    }
    let mut rebuilt = PathBuf::new();
    for component in original.components() {
        match component {
            Component::RootDir | Component::Normal(_) => rebuilt.push(component.as_os_str()),
            _ => return false,
        }
    }
    // Path equality normalizes separators and `.`. Compare the actual strings
    // as well, so the stored path has only the canonical lexical components.
    rebuilt.as_os_str() == original.as_os_str()
}

/// Check frozen copies without following paths or requiring the source files
/// to still exist. Capture already checked symlinks; reuse preserves those
/// bytes even after the source file is edited, removed, or replaced by a link.
pub fn validate_attachments(attachments: &[Attachment], scope: &Scope) -> Result<(), String> {
    scope.validate()?;
    if let Scope::Project { root } = scope
        && !normalized_absolute(root)
    {
        return Err("保存されたプロジェクトのパスが不正です".into());
    }
    if attachments.len() > MAX_ATTACHMENTS {
        return Err("添付は8ファイルまでです".into());
    }
    let mut total = 0;
    for attachment in attachments {
        if !normalized_absolute(&attachment.path) {
            return Err("保存された資料のパスが不正です".into());
        }
        if let Scope::Project { root } = scope
            && (Path::new(&attachment.path) == Path::new(root)
                || !Path::new(&attachment.path).starts_with(root))
        {
            return Err("保存された資料が元のプロジェクトの外にあります".into());
        }
        if attachment.text.len() > MAX_ATTACHMENT_BYTES
            || attachment.text.contains('\0')
            || attachment.bytes != attachment.text.len() as u64
            || store::digest(attachment.text.as_bytes()) != attachment.digest
        {
            return Err("保存された資料の内容・容量・ハッシュが一致しません".into());
        }
        total += attachment.text.len();
        if total > MAX_CONTEXT_BYTES / 2 {
            return Err("添付合計は256 KiBまでです".into());
        }
    }
    Ok(())
}

pub fn prepare(store: &Store, run: &Run, mode: ReuseMode) -> Result<PreparedReuse, String> {
    if !run.status.terminal() {
        return Err("依頼が終わってから下書きを作成してください".into());
    }
    if run.held {
        return Err("変更の依頼はペインの状態を確認してから再利用してください".into());
    }
    if !valid_id(&run.id)
        || run.objective.trim().is_empty()
        || run.objective.len() > MAX_TEXT_BYTES
        || run.context.scope != run.scope
        || run
            .answer
            .as_ref()
            .is_some_and(|s| s.len() > MAX_CONTEXT_BYTES)
    {
        return Err("元の依頼の保存内容を確認できません".into());
    }
    if normalize_scope(&run.scope)? != run.scope {
        return Err("元のプロジェクトの場所が変わっています。依頼を作り直してください".into());
    }
    validate_attachments(&run.context.attachments, &run.scope)?;
    if let Some(reference) = &run.context.reference {
        reference.validate()?;
    }
    match (&run.context.input, &run.context.input_digest) {
        (None, None) => (),
        (Some(input), Some(digest))
            if input.len() <= MAX_CONTEXT_BYTES && store::digest(input.as_bytes()) == *digest => {}
        _ => return Err("元の依頼の文脈とハッシュが一致しません".into()),
    }
    match mode {
        ReuseMode::Request => Ok(PreparedReuse {
            run_id: run.id.clone(),
            mode,
            scope: run.scope.clone(),
            kind: run.kind,
            objective: run.objective.clone(),
            attachments: run.context.attachments.clone(),
            reference: run.context.reference.clone(),
        }),
        ReuseMode::Result => {
            if run.status != RunStatus::Completed {
                return Err("結果を使うには完了済みの依頼を選択してください".into());
            }
            let text = if let Some(artifact) = &run.artifact {
                if artifact.path != format!("artifacts/{}.md", run.id) {
                    return Err("元の依頼と成果物の保存先が一致しません".into());
                }
                store.artifact(artifact)?
            } else if run.kind == RunKind::Conversation {
                run.answer.clone().ok_or("参照できる回答がありません")?
            } else {
                return Err("参照できる成果物がありません".into());
            };
            let reference = ResultReference {
                run_id: run.id.clone(),
                kind: run.kind,
                objective: run.objective.clone(),
                digest: store::digest(text.as_bytes()),
                text,
            };
            reference.validate()?;
            Ok(PreparedReuse {
                run_id: run.id.clone(),
                mode,
                scope: run.scope.clone(),
                // A change's report does not carry its worktree. Further
                // edits need a separate explicit change request.
                kind: match run.kind {
                    RunKind::Change => RunKind::Document,
                    other => other,
                },
                objective: String::new(),
                attachments: Vec::new(),
                reference: Some(reference),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context;
    use crate::model::{ContextSnapshot, State};

    fn fixture() -> (tempfile::TempDir, Store, Run) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let store = Store::open(root.join("store")).unwrap();
        let run = Run {
            id: "run-1".into(),
            objective: "元の依頼を変更せずに保存する".into(),
            status: RunStatus::Completed,
            answer: Some("保存された回答".into()),
            ..Run::default()
        };
        (temp, store, run)
    }

    fn attachment(path: &str, text: &str) -> Attachment {
        Attachment {
            path: path.into(),
            text: text.into(),
            digest: store::digest(text.as_bytes()),
            bytes: text.len() as u64,
            captured_at: 123,
        }
    }

    #[test]
    fn request_draft_preserves_frozen_sources_after_edit_and_deletion() {
        let (temp, store, mut run) = fixture();
        let project = temp.path().canonicalize().unwrap().join("project");
        std::fs::create_dir(&project).unwrap();
        let source = project.join("資料.txt");
        std::fs::write(&source, "当時の資料").unwrap();
        run.scope = Scope::Project {
            root: project.to_str().unwrap().into(),
        };
        run.context = context::snapshot(&run.scope, &[source.to_str().unwrap().into()], 7).unwrap();
        let state = State {
            revision: 1,
            runs: vec![run],
            ..State::default()
        };
        store.commit(0, &state).unwrap();
        let saved = store.load().unwrap();
        let run = &saved.runs[0];
        let before = serde_json::to_value(run).unwrap();
        std::fs::write(&source, "新しい資料").unwrap();
        let edited = prepare(&store, run, ReuseMode::Request).unwrap();
        std::fs::remove_file(&source).unwrap();
        let deleted = prepare(&store, run, ReuseMode::Request).unwrap();
        let replacement = temp.path().join("private.txt");
        std::fs::write(&replacement, "再共有していない内容").unwrap();
        std::os::unix::fs::symlink(&replacement, &source).unwrap();
        let replaced = prepare(&store, run, ReuseMode::Request).unwrap();
        assert_eq!(edited.attachments[0].text, "当時の資料");
        assert_eq!(deleted.attachments[0].text, "当時の資料");
        assert_eq!(replaced.attachments[0].text, "当時の資料");
        assert_eq!(
            edited.attachments[0].captured_at,
            run.context.attachments[0].captured_at
        );
        assert_eq!(deleted.objective, run.objective);
        assert_eq!(deleted.scope, run.scope);
        assert_eq!(serde_json::to_value(run).unwrap(), before);
        assert_eq!(store.load().unwrap().revision, 1);
    }

    #[test]
    fn request_draft_keeps_an_explicit_reference_without_adding_history() {
        let (_temp, store, mut run) = fixture();
        run.context.reference = Some(ResultReference {
            run_id: "run-deleted".into(),
            kind: RunKind::Research,
            objective: "根拠を整理する".into(),
            text: "元の依頼が削除されても選んだ結果は残る".into(),
            digest: store::digest("元の依頼が削除されても選んだ結果は残る".as_bytes()),
        });
        let prepared = prepare(&store, &run, ReuseMode::Request).unwrap();
        assert_eq!(prepared.reference, run.context.reference);
        assert_eq!(prepared.mode, ReuseMode::Request);
        assert_eq!(prepared.kind, RunKind::Conversation);
    }

    #[test]
    fn result_draft_uses_full_verified_artifact_and_no_original_attachments() {
        let (_temp, store, mut run) = fixture();
        run.kind = RunKind::Research;
        run.answer = Some("表示用の短い回答".into());
        run.artifact = Some(
            store
                .write_artifact(&run.id, "完全な報告", "# 完全な報告\n\n根拠と結論")
                .unwrap(),
        );
        run.context
            .attachments
            .push(attachment("/old/source.txt", "共有した内容"));
        let prepared = prepare(&store, &run, ReuseMode::Result).unwrap();
        assert!(prepared.objective.is_empty());
        assert!(prepared.attachments.is_empty());
        assert_eq!(prepared.kind, RunKind::Research);
        let reference = prepared.reference.unwrap();
        assert_eq!(reference.run_id, run.id);
        assert_eq!(reference.objective, run.objective);
        assert_eq!(reference.text, "# 完全な報告\n\n根拠と結論");
        reference.validate().unwrap();
    }

    #[test]
    fn conversation_result_copies_the_answer_as_data() {
        let (_temp, store, run) = fixture();
        let prepared = prepare(&store, &run, ReuseMode::Result).unwrap();
        assert_eq!(prepared.kind, RunKind::Conversation);
        assert!(prepared.objective.is_empty());
        assert_eq!(prepared.reference.unwrap().text, run.answer.unwrap());
    }

    #[test]
    fn change_result_becomes_a_document_draft_without_reusing_a_worktree() {
        let (_temp, store, mut run) = fixture();
        run.kind = RunKind::Change;
        run.worktree = Some("/worktrees/0123456789abcdef/run-1".into());
        run.artifact = Some(store.write_artifact(&run.id, "変更", "変更報告").unwrap());
        let prepared = prepare(&store, &run, ReuseMode::Result).unwrap();
        assert_eq!(prepared.kind, RunKind::Document);
        assert_eq!(prepared.reference.unwrap().kind, RunKind::Change);
        let request = prepare(&store, &run, ReuseMode::Request).unwrap();
        assert_eq!(request.kind, RunKind::Change);
        let json = serde_json::to_value(request).unwrap();
        assert!(json.get("worktree").is_none());
    }

    #[test]
    fn pending_runs_and_unconfirmed_changes_do_not_make_reusable_drafts() {
        let (_temp, store, mut run) = fixture();
        for status in [
            RunStatus::Queued,
            RunStatus::Running,
            RunStatus::CancelRequested,
        ] {
            run.status = status;
            for mode in [ReuseMode::Request, ReuseMode::Result] {
                assert!(prepare(&store, &run, mode).is_err(), "{status:?} {mode:?}");
            }
        }
        run.kind = RunKind::Change;
        run.held = true;
        for status in [
            RunStatus::Uncertain,
            RunStatus::Failed,
            RunStatus::Completed,
        ] {
            run.status = status;
            for mode in [ReuseMode::Request, ReuseMode::Result] {
                assert!(prepare(&store, &run, mode).is_err(), "{status:?} {mode:?}");
            }
        }
    }

    #[test]
    fn finished_requests_can_be_edited_but_only_completed_results_are_referenced() {
        let (_temp, store, mut run) = fixture();
        for status in [RunStatus::Failed, RunStatus::Canceled, RunStatus::Uncertain] {
            run.status = status;
            assert!(
                prepare(&store, &run, ReuseMode::Request).is_ok(),
                "{status:?}"
            );
            assert!(
                prepare(&store, &run, ReuseMode::Result).is_err(),
                "{status:?}"
            );
        }
        run.status = RunStatus::Completed;
        run.answer = None;
        assert!(prepare(&store, &run, ReuseMode::Result).is_err());
        run.kind = RunKind::Document;
        run.answer = Some("成果物の代わりにはならない回答".into());
        assert!(prepare(&store, &run, ReuseMode::Result).is_err());
    }

    #[test]
    fn corrupt_missing_and_cross_run_artifacts_are_rejected_without_fallback() {
        let (_temp, store, mut run) = fixture();
        run.kind = RunKind::Document;
        let artifact = store
            .write_artifact(&run.id, "文書", "保存した本文")
            .unwrap();
        run.artifact = Some(artifact.clone());
        std::fs::write(store.root().join(&artifact.path), "変更された本文").unwrap();
        assert!(prepare(&store, &run, ReuseMode::Result).is_err());
        std::fs::remove_file(store.root().join(&artifact.path)).unwrap();
        assert!(prepare(&store, &run, ReuseMode::Result).is_err());
        run.artifact = Some(
            store
                .write_artifact("run-other", "別の文書", "別の結果")
                .unwrap(),
        );
        assert!(prepare(&store, &run, ReuseMode::Result).is_err());
    }

    #[test]
    fn a_symlinked_artifact_is_not_a_reusable_result() {
        let (temp, store, mut run) = fixture();
        let artifact = store
            .write_artifact(&run.id, "文書", "保存した本文")
            .unwrap();
        let outside = temp.path().join("outside.md");
        std::fs::write(&outside, "保存した本文").unwrap();
        std::fs::remove_file(store.root().join(&artifact.path)).unwrap();
        std::os::unix::fs::symlink(&outside, store.root().join(&artifact.path)).unwrap();
        run.artifact = Some(artifact);
        assert!(prepare(&store, &run, ReuseMode::Result).is_err());
    }

    #[test]
    fn changed_project_identity_and_mismatched_context_are_rejected() {
        let (temp, store, mut run) = fixture();
        let root = temp.path().canonicalize().unwrap();
        let project = root.join("project");
        let moved = root.join("moved");
        std::fs::create_dir(&project).unwrap();
        run.scope = Scope::Project {
            root: project.to_str().unwrap().into(),
        };
        run.context = ContextSnapshot {
            scope: run.scope.clone(),
            ..ContextSnapshot::default()
        };
        assert!(prepare(&store, &run, ReuseMode::Request).is_ok());
        run.context.scope = Scope::Global;
        assert!(prepare(&store, &run, ReuseMode::Request).is_err());
        run.context.scope = run.scope.clone();
        std::fs::rename(&project, &moved).unwrap();
        assert!(prepare(&store, &run, ReuseMode::Request).is_err());
        std::os::unix::fs::symlink(&moved, &project).unwrap();
        assert!(prepare(&store, &run, ReuseMode::Request).is_err());
    }

    #[test]
    fn frozen_sources_are_bounded_and_their_bytes_and_digests_are_checked() {
        let scope = Scope::Project {
            root: "/project".into(),
        };
        let source = attachment("/project/source.txt", "資料");
        validate_attachments(std::slice::from_ref(&source), &scope).unwrap();
        let mut invalid = source.clone();
        invalid.bytes += 1;
        assert!(validate_attachments(&[invalid], &scope).is_err());
        let mut invalid = source.clone();
        invalid.digest = store::digest(b"different");
        assert!(validate_attachments(&[invalid], &scope).is_err());
        assert!(validate_attachments(&vec![source.clone(); MAX_ATTACHMENTS + 1], &scope).is_err());
        let largest = attachment("/project/large.txt", &"a".repeat(MAX_ATTACHMENT_BYTES));
        assert!(validate_attachments(&[largest.clone(), largest.clone()], &scope).is_ok());
        assert!(validate_attachments(&[largest.clone(), largest, source], &scope).is_err());
        let over = attachment("/project/over.txt", &"a".repeat(MAX_ATTACHMENT_BYTES + 1));
        assert!(validate_attachments(&[over], &scope).is_err());
    }

    #[test]
    fn frozen_paths_cannot_escape_the_project_or_change_lexical_identity() {
        let scope = Scope::Project {
            root: "/project".into(),
        };
        for path in [
            "relative.txt",
            "/project-other/file",
            "/project/../outside",
            "/project/./file",
            "/project//file",
            "/project",
            "/project/file\0name",
        ] {
            assert!(
                validate_attachments(&[attachment(path, "text")], &scope).is_err(),
                "{path:?}"
            );
        }
        let over = format!("/project/{}", "x".repeat(4096));
        assert!(validate_attachments(&[attachment(&over, "text")], &scope).is_err());
        assert!(
            validate_attachments(&[attachment("/outside/file", "text")], &Scope::Global).is_ok()
        );
    }

    #[test]
    fn saved_context_corruption_is_rejected_before_a_draft_is_returned() {
        let (_temp, store, mut run) = fixture();
        run.context.input = Some("frozen input".into());
        run.context.input_digest = Some(store::digest(b"frozen input"));
        assert!(prepare(&store, &run, ReuseMode::Request).is_ok());
        run.context.input_digest = Some(store::digest(b"other input"));
        assert!(prepare(&store, &run, ReuseMode::Request).is_err());
        run.context.input = None;
        assert!(prepare(&store, &run, ReuseMode::Request).is_err());
        run.context.input_digest = None;
        run.objective = "x".repeat(MAX_TEXT_BYTES + 1);
        assert!(prepare(&store, &run, ReuseMode::Request).is_err());
        run.objective = " ".into();
        assert!(prepare(&store, &run, ReuseMode::Request).is_err());
    }

    #[test]
    fn result_reference_validation_rejects_invalid_ids_digests_and_bounds() {
        let valid = ResultReference {
            run_id: "run-1".into(),
            kind: RunKind::Document,
            objective: "文書を書く".into(),
            text: "回答".into(),
            digest: store::digest("回答".as_bytes()),
        };
        valid.validate().unwrap();
        let mut invalid = valid.clone();
        invalid.run_id = "../run-1".into();
        assert!(invalid.validate().is_err());
        invalid = valid.clone();
        invalid.digest = store::digest(b"different");
        assert!(invalid.validate().is_err());
        for text in [" \n".into(), "x".repeat(MAX_CONTEXT_BYTES + 1)] {
            invalid = valid.clone();
            invalid.digest = store::digest(text.as_bytes());
            invalid.text = text;
            assert!(invalid.validate().is_err());
        }
        invalid = valid.clone();
        invalid.objective = "x".repeat(MAX_TEXT_BYTES + 1);
        assert!(invalid.validate().is_err());
        let mut value = serde_json::to_value(valid).unwrap();
        value["permission"] = serde_json::json!("write");
        assert!(serde_json::from_value::<ResultReference>(value).is_err());
    }
}
