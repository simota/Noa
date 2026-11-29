//! A fresh review of the files nobody reported covering. The old review
//! remains a record of its own immutable snapshot; this selection never
//! changes its coverage or claims that its gaps have been resolved.

use std::path::{Component, Path};

use crate::model::export;
use crate::model::types::{Session, Target, TargetKind};

/// Select only captured, unreviewed files for a new review, keeping the
/// person's base/head settings. Paths stay structured: joining and parsing
/// them as lines would change a filename containing a newline.
pub fn unreviewed_target(session: &Session) -> Result<Target, String> {
    let paths = export::unreviewed_files(session);
    if paths.is_empty() {
        return Err("追加レビューする未レビューのファイルはありません".into());
    }
    let mut target = session.target.clone();
    if target.kind == TargetKind::Document {
        // document.md is the snapshot's name, not a file in the person's
        // working directory. Preserve the actual source or typed text.
        return Ok(target);
    }
    for path in &paths {
        if path.is_empty()
            || path.contains('\0')
            || Path::new(path)
                .components()
                .any(|part| !matches!(part, Component::Normal(_)))
        {
            return Err(format!(
                "未レビューのパス {path:?} は対象フォルダ内のファイルを指していません"
            ));
        }
    }
    // Git filenames are relative to its top level, and Files filenames to
    // the captured root. The original path may have named a subdirectory
    // or a symlink; the manifest records the root the capture actually used.
    let root = session
        .manifest
        .repo
        .as_ref()
        .or(target.path.as_ref())
        .filter(|root| root.is_absolute())
        .ok_or("追加レビューする対象フォルダを特定できません")?;
    target.path = Some(root.clone());
    target.paths = paths
        .into_iter()
        .map(|path| match target.kind {
            // A manifest filename is data, never a glob or exclusion
            // pathspec (including names starting with a colon).
            TargetKind::Git => format!(":(top,literal){path}"),
            TargetKind::Files => path.to_owned(),
            TargetKind::Document => unreachable!(),
        })
        .collect();
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::types::{Coverage, FileStatus, Head, PartId};
    use crate::testkit;

    fn session() -> Session {
        testkit::Rig::new(3).engine.session().clone()
    }

    #[test]
    fn only_files_no_reviewer_covered_are_selected_without_changing_the_review() {
        let mut session = session();
        session.coverage.insert(
            PartId::new("claude"),
            Coverage {
                reviewed: vec!["src/store.rs".into()],
                skipped: vec![("src/engine.rs".into(), "time limit".into())],
            },
        );
        let before = session.clone();
        let target = unreviewed_target(&session).unwrap();
        assert_eq!(target.paths, [":(top,literal)src/engine.rs"]);
        assert_eq!(target.base, before.target.base);
        assert_eq!(target.head, before.target.head);
        assert_eq!(session, before);
    }

    #[test]
    fn directory_coverage_and_omitted_files_never_produce_an_empty_unfiltered_review() {
        let mut session = session();
        session.coverage.insert(
            PartId::new("codex"),
            Coverage {
                reviewed: vec!["src/".into()],
                skipped: Vec::new(),
            },
        );
        assert!(unreviewed_target(&session).is_err());
        session.manifest.files.clear();
        assert!(!session.manifest.omitted.is_empty());
        assert!(unreviewed_target(&session).is_err());
    }

    #[test]
    fn git_keeps_deleted_and_literal_filenames_and_the_original_range_settings() {
        let mut session = session();
        let template = session.manifest.files[0].clone();
        let names = [
            "deleted.rs",
            " a,b\n[c]*?.rs ",
            ":(exclude)other",
            "a\\b.rs",
        ];
        session.manifest.files = names
            .iter()
            .map(|path| {
                let mut file = template.clone();
                file.path = (*path).into();
                file
            })
            .collect();
        session.manifest.files[0].status = FileStatus::Deleted;
        session.target.path = Some("/repo/subdir".into());
        session.target.paths = vec!["**/*.rs".into()];
        for head in [Head::Worktree, Head::Ref("feature".into())] {
            session.target.head = head.clone();
            session.target.base = None;
            let target = unreviewed_target(&session).unwrap();
            assert_eq!(target.path, Some("/repo".into()));
            assert_eq!(target.base, None, "automatic base remains automatic");
            assert_eq!(target.head, head);
            assert_eq!(
                target.paths,
                names.map(|path| format!(":(top,literal){path}"))
            );
        }
    }

    #[test]
    fn files_use_the_captured_root_and_preserve_literal_paths() {
        let mut session = session();
        session.target.kind = TargetKind::Files;
        session.target.path = Some("/alias".into());
        session.manifest.repo = Some("/repo/nested".into());
        session.manifest.files[0].path = " a,b\n[one]*.rs ".into();
        let target = unreviewed_target(&session).unwrap();
        assert_eq!(target.path, Some("/repo/nested".into()));
        assert_eq!(target.paths, [" a,b\n[one]*.rs ", "src/engine.rs"]);
    }

    #[test]
    fn a_document_keeps_its_source_text_file_and_working_directory() {
        let mut session = session();
        session.target.kind = TargetKind::Document;
        session.target.path = Some("/docs/plan.md".into());
        session.target.text = Some("# The plan\n".into());
        session.target.workdir = Some("/context".into());
        session.target.paths.clear();
        session.manifest.repo = None;
        session.manifest.files.truncate(1);
        session.manifest.files[0].path = "document.md".into();
        assert_eq!(unreviewed_target(&session).unwrap(), session.target);
    }

    #[test]
    fn unsafe_manifest_paths_or_an_unknown_root_refuse_the_follow_up() {
        let mut session = session();
        for path in ["", "/outside.rs", "../outside.rs", "a/../b", "a\0b"] {
            session.manifest.files[0].path = path.into();
            assert!(unreviewed_target(&session).is_err(), "{path:?}");
        }
        session.manifest.files[0].path = "safe.rs".into();
        session.manifest.repo = None;
        session.target.path = None;
        assert!(unreviewed_target(&session).is_err());
        session.target.path = Some("relative".into());
        assert!(unreviewed_target(&session).is_err());
        session.target.path = Some("/repo".into());
        assert!(unreviewed_target(&session).is_ok());
    }
}
