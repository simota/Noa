//! Read-only review of the actual changes a T2 run left behind. The saved
//! stat is an execution receipt; this preview reads the worktree as it is
//! now, against the run's original base, without staging or applying it.

use std::ffi::{CString, OsStr};
use std::fs::{File, Metadata};
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path};
use std::time::Duration;

use super::{guard, worktree};
use crate::model::{Run, RunKind, Scope, valid_id};
use crate::store;

/// The response fits in the existing text preview and socket bounds. A
/// preview past a bound says what was omitted; it is never an applicable patch.
pub const MAX_PREVIEW_BYTES: usize = 512 * 1024;
const MAX_TRACKED_BYTES: usize = 256 * 1024;
const MAX_UNTRACKED_FILE_BYTES: usize = 64 * 1024;
const MAX_UNTRACKED_FILES: usize = 100;
const FOOTER_RESERVE: usize = 1024;
const TIMEOUT: Duration = Duration::from_secs(30);

/// Reviews only a run whose recorded worktree is still its own and whose
/// agent has ended. `store` is Ember's data directory, not a project path.
/// No state, index, branch, or file is changed by this operation.
pub fn preview(store: &Path, run: &Run) -> Result<String, String> {
    if run.kind != RunKind::Change || !run.status.terminal() {
        return Err("差分を確認できるのは終了済みの変更の依頼だけです".into());
    }
    if run.held {
        return Err("エージェントがまだ動いている可能性があります。ペインを閉じるか確認済みにしてから差分を開いてください".into());
    }
    let (Some(path), Some(base), Some(repository), Scope::Project { root }) = (
        run.worktree.as_deref(),
        run.worktree_base.as_deref(),
        run.repository.as_ref(),
        &run.scope,
    ) else {
        return Err(
            "この依頼には、エンバーが作った worktree と作成時のコミットの記録がありません".into(),
        );
    };
    if !valid_id(&run.id)
        || !matches!(base.len(), 40 | 64)
        || !base.bytes().all(|b| b.is_ascii_hexdigit())
        || !Path::new(&repository.top).is_absolute()
        || !Path::new(&repository.common_dir).is_absolute()
        || Path::new(&repository.subdir)
            .components()
            .any(|part| !matches!(part, Component::Normal(_) | Component::CurDir))
        || Path::new(&repository.top).join(&repository.subdir) != Path::new(root)
    {
        return Err("変更の依頼のリポジトリ・コミットの記録が不正です".into());
    }
    // Holding no-follow descriptors rejects links in any component, including
    // the store and the worktree itself. Verify their identities again below.
    let _store = store::directory(store, false)?;
    let store = store
        .canonicalize()
        .map_err(|e| format!("エンバーの保存先を確認できません: {e}"))?;
    let path = Path::new(path);
    if worktree::path_for(&store, repository, &run.id) != path {
        return Err("worktree の場所がこのエンバーの依頼の記録と一致しません".into());
    }
    let directory = store::directory(path, false)
        .map_err(|e| format!("worktree をリンクをたどらずに開けません: {e}"))?;
    let original = worktree::identify(Path::new(&repository.top))?;
    if original.top != repository.top || original.common_dir != repository.common_dir {
        return Err("元のリポジトリが依頼を受け付けた時と異なります".into());
    }
    worktree::verify_owned(path, repository)?;
    let current = worktree::identify(path)?;
    if Path::new(&current.top) != path || current.common_dir != repository.common_dir {
        return Err("worktree が記録したリポジトリを参照していません".into());
    }
    safe_repository(path)?;
    let config = guard::config_fingerprint(path)?;
    let head = git(path, &["rev-parse", "--verify", "HEAD^{commit}"])?;
    let object_type = git(path, &["cat-file", "-t", base])?;
    if object_type != b"commit\n" {
        return Err("作成時のコミットを確認できません".into());
    }

    let mut text = format!(
        "# 変更の差分\n\n依頼: {}\nworktree: {:?}\n比較元: {base}\n\n現在の worktree を作成時のコミットと比較しています。実行完了時の保存スナップショットではありません。表示するだけで適用・ステージ・コミットはしません。Git が無視するファイルは対象外です。\n",
        run.id, path
    );
    if guard::output_line(&head) != base {
        text.push_str(
            "\nHEAD は作成時のコミットから移動しています。コミットされた変更も含めて比較します。\n",
        );
    }
    text.push_str("\n## 追跡中のファイル（ステージ済み・未ステージの両方）\n\n");
    // The guard's runner disables hooks, fsmonitor, optional locks and
    // inherited Git environment. Explicit diff switches also ignore the
    // repository's external diff/textconv, colour and relative-path choices.
    let tracked = git(
        path,
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--no-relative",
            "--no-renames",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "--ignore-submodules=all",
            base,
            "--",
        ],
    )?;
    if tracked.is_empty() {
        text.push_str("追跡中のファイルに変更はありません。\n");
    } else {
        let tracked = String::from_utf8_lossy(&tracked);
        if matches!(tracked, std::borrow::Cow::Owned(_)) {
            text.push_str("UTF-8 以外のバイトを � に置き換えています。この表示は適用用パッチには使えません。\n\n");
        }
        let cut = prefix_at_boundary(&tracked, MAX_TRACKED_BYTES);
        text.push_str(&tracked[..cut]);
        if cut < tracked.len() {
            text.push_str("\n\n［追跡中の差分が 256 KiB を超えるため、以降を省略しました。完全な差分は worktree で確認してください。］\n");
        }
    }

    let untracked = git(path, &["ls-files", "--others", "--exclude-standard", "-z"])?;
    let count = untracked
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .count();
    text.push_str(&format!("\n## 未追跡のファイル（{count} 件）\n"));
    if count == 0 {
        text.push_str("\n未追跡のファイルはありません。\n");
    }
    let mut shown = 0;
    for raw in untracked
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .take(MAX_UNTRACKED_FILES)
    {
        let relative = Path::new(OsStr::from_bytes(raw));
        let header = untracked_header(relative)?;
        let content = read_untracked(path, relative)?;
        let available = MAX_PREVIEW_BYTES
            .saturating_sub(FOOTER_RESERVE)
            .saturating_sub(text.len());
        if header.len() + content.len() > available {
            break;
        }
        text.push_str(&header);
        text.push_str(&content);
        if !content.ends_with('\n') {
            text.push('\n');
        }
        shown += 1;
    }
    if shown < count {
        text.push_str(&format!(
            "\n［未追跡ファイルは {shown} / {count} 件を表示しました。表示は最大 {MAX_UNTRACKED_FILES} 件、全体で 512 KiB までです。残りは worktree で確認してください。］\n"
        ));
    }

    // A pane considered ended is not an OS lock: the user may still edit the
    // checkout. Do not return a preview for a changed identity/config/HEAD.
    safe_repository(path)?;
    if config != guard::config_fingerprint(path)?
        || head != git(path, &["rev-parse", "--verify", "HEAD^{commit}"])?
        || identity(&directory.metadata().map_err(|e| e.to_string())?)
            != identity(&std::fs::symlink_metadata(path).map_err(|e| e.to_string())?)
        || current != worktree::identify(path)?
    {
        return Err("差分を読んでいる間に worktree または Git の設定・HEAD が変わりました。もう一度開いてください".into());
    }
    worktree::verify_owned(path, repository)?;
    Ok(text)
}

fn untracked_header(relative: &Path) -> Result<String, String> {
    if relative
        .components()
        .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err("Git が返した未追跡ファイルの場所が不正です".into());
    }
    // Debug formatting escapes newlines, controls and non-UTF-8 names:
    // a filename cannot masquerade as the next file's heading.
    Ok(format!("\n### {:?}\n\n", relative))
}

fn safe_repository(path: &Path) -> Result<(), String> {
    guard::refuse_unsafe_repository(path)
        .map_err(|why| why.replace("読み取り専用の依頼を送っていません", "差分を開いていません"))?;
    // A missing promisor object makes otherwise read-only commands such as
    // cat-file or diff fetch from a remote and write shared Git objects.
    // Refuse the setting's presence, including in included config, both
    // before object reads and during the final revalidation. This does not
    // depend on a recent Git version supporting --no-lazy-fetch.
    let promisor = guard::git(
        path,
        &[
            "config",
            "--includes",
            "--name-only",
            "--get-regexp",
            r"^(extensions\.partialclone|remote\..*\.promisor)$",
        ],
    )
    .map_err(guard::failed)?;
    if !promisor.is_empty() {
        return Err("このリポジトリには partial clone または promisor の設定があります。差分表示中の自動取得が共有 Git 領域へ書き込む可能性があるため、差分を開いていません。通常のクローンで確認してください".into());
    }
    Ok(())
}

fn git(path: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    // A replacement ref must not silently change the run's recorded base.
    let mut options = vec!["--no-replace-objects", "-c", "core.quotePath=true"];
    options.extend_from_slice(args);
    let output = guard::run_git(path, &options, TIMEOUT)?;
    if output.code != Some(0) {
        return Err(format!(
            "差分を取得できません: {}",
            output.stderr.lines().next().unwrap_or("Git が失敗しました")
        ));
    }
    Ok(output.stdout)
}

fn prefix_at_boundary(value: &str, bound: usize) -> usize {
    let mut end = value.len().min(bound);
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    end
}

fn identity(meta: &Metadata) -> (u64, u64) {
    (meta.dev(), meta.ino())
}

fn version(meta: &Metadata) -> (u64, u64, u64, i64, i64, i64, i64) {
    (
        meta.dev(),
        meta.ino(),
        meta.len(),
        meta.mtime(),
        meta.mtime_nsec(),
        meta.ctime(),
        meta.ctime_nsec(),
    )
}

/// A fresh read, beneath no-follow directories, without blocking on a FIFO.
/// Files that cannot be faithfully shown are named with an omission reason.
fn read_untracked(root: &Path, relative: &Path) -> Result<String, String> {
    let path = root.join(relative);
    let parent = path.parent().ok_or("未追跡ファイルの場所が不正です")?;
    let directory = store::directory(parent, false)
        .map_err(|e| format!("未追跡ファイル {:?} の親を開けません: {e}", relative))?;
    let name = CString::new(path.file_name().ok_or("ファイル名がありません")?.as_bytes())
        .map_err(|_| "ファイル名が不正です")?;
    // SAFETY: the single name is NUL terminated, the parent descriptor is
    // held, and openat returns an owned descriptor without following links.
    let fd = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
        )
    };
    if fd < 0 {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ELOOP) {
            return Ok(
                "［シンボリックリンクのため本文を表示していません。リンク先は読みません。］\n"
                    .into(),
            );
        }
        return Err(format!(
            "未追跡ファイル {:?} を読めません: {error}",
            relative
        ));
    }
    // SAFETY: openat returned a descriptor owned only by this File.
    let mut file = unsafe { File::from_raw_fd(fd) };
    let before = file.metadata().map_err(|e| e.to_string())?;
    if !before.is_file() {
        return Ok("［通常のファイルではないため本文を表示していません。］\n".into());
    }
    if before.nlink() > 1 {
        return Ok("［ハードリンクのため本文を表示していません。］\n".into());
    }
    if before.len() > MAX_UNTRACKED_FILE_BYTES as u64 {
        return Ok(format!(
            "［{} bytes。1 ファイルの表示上限 64 KiB を超えるため、本文を省略しました。］\n",
            before.len()
        ));
    }
    let mut bytes = Vec::new();
    (&mut file)
        .take(MAX_UNTRACKED_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("未追跡ファイル {:?} を読めません: {e}", relative))?;
    let after = file.metadata().map_err(|e| e.to_string())?;
    let still = std::fs::symlink_metadata(&path)
        .map_err(|e| format!("未追跡ファイル {:?} を再確認できません: {e}", relative))?;
    if version(&before) != version(&after)
        || version(&after) != version(&still)
        || bytes.len() != after.len() as usize
        || bytes.len() > MAX_UNTRACKED_FILE_BYTES
    {
        return Err(format!(
            "未追跡ファイル {:?} が読込中に変わりました。もう一度差分を開いてください",
            relative
        ));
    }
    if bytes.contains(&0) {
        return Ok("［バイナリファイルのため本文を表示していません。］\n".into());
    }
    match String::from_utf8(bytes) {
        Ok(text) if text.is_empty() => Ok("［空のファイル］\n".into()),
        Ok(text) => Ok(text),
        Err(_) => Ok("［UTF-8 ではないファイルのため本文を表示していません。］\n".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::worktree::tests::{git_in, repo, store};
    use crate::model::RunStatus;

    fn setup() -> (
        tempfile::TempDir,
        tempfile::TempDir,
        std::path::PathBuf,
        Run,
    ) {
        let (repo_temp, top) = repo();
        let (store_temp, store) = store();
        let repository = worktree::repository(&top).unwrap();
        let path = worktree::path_for(&store, &repository, "run-1");
        let made = worktree::create(&repository, &path).unwrap();
        let run = Run {
            id: "run-1".into(),
            kind: RunKind::Change,
            status: RunStatus::Completed,
            scope: Scope::Project {
                root: top.display().to_string(),
            },
            repository: Some(repository),
            worktree: Some(path.display().to_string()),
            worktree_base: Some(made.base),
            ..Run::default()
        };
        (repo_temp, store_temp, store, run)
    }

    #[test]
    fn reviews_tracked_staged_and_new_files_without_writing_git_state() {
        let (_repo, _store, store, run) = setup();
        let path = Path::new(run.worktree.as_deref().unwrap());
        std::fs::write(path.join("tracked.txt"), "one\ntwo\n").unwrap();
        std::fs::write(path.join("staged.txt"), "staged content\n").unwrap();
        git_in(path, &["add", "staged.txt"]);
        std::fs::write(path.join("new.txt"), "new content\n").unwrap();
        let index = git(
            path,
            &["rev-parse", "--path-format=absolute", "--git-path", "index"],
        )
        .unwrap();
        let index = guard::output_line(&index);
        let index_before = std::fs::read(&index).unwrap();
        let modified = std::fs::metadata(&index).unwrap().modified().unwrap();
        let config = guard::config_fingerprint(path).unwrap();
        let text = preview(&store, &run).unwrap();
        assert!(text.contains("+two"), "{text}");
        assert!(text.contains("+staged content"), "{text}");
        assert!(text.contains("new.txt") && text.contains("new content"));
        assert!(text.contains("未追跡のファイル（1 件）"));
        assert_eq!(std::fs::read(&index).unwrap(), index_before);
        assert_eq!(
            std::fs::metadata(&index).unwrap().modified().unwrap(),
            modified
        );
        assert_eq!(guard::config_fingerprint(path).unwrap(), config);
        let original = Path::new(&run.repository.as_ref().unwrap().top);
        assert_eq!(
            std::fs::read_to_string(original.join("tracked.txt")).unwrap(),
            "one\n"
        );
        assert!(
            git(original, &["status", "--porcelain"])
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn review_still_compares_with_the_original_base_after_a_commit() {
        let (_repo, _store, store, mut run) = setup();
        let path = Path::new(run.worktree.as_deref().unwrap());
        std::fs::write(path.join("tracked.txt"), "one\ncommitted\n").unwrap();
        git_in(path, &["add", "tracked.txt"]);
        git_in(path, &["commit", "-qm", "agent commit"]);
        std::fs::write(path.join("tracked.txt"), "one\ncommitted\npending\n").unwrap();
        run.status = RunStatus::Uncertain;
        let text = preview(&store, &run).unwrap();
        assert!(text.contains("+committed") && text.contains("+pending"));
        assert!(text.contains("HEAD は作成時のコミットから移動"));
        assert_eq!(run.status, RunStatus::Uncertain);
    }

    #[test]
    fn refuses_running_held_unowned_or_mismatched_worktrees() {
        let (_repo, _store, store, run) = setup();
        for status in [
            RunStatus::Queued,
            RunStatus::Running,
            RunStatus::CancelRequested,
        ] {
            let mut wrong = run.clone();
            wrong.status = status;
            assert!(preview(&store, &wrong).is_err());
        }
        let mut wrong = run.clone();
        wrong.held = true;
        assert!(
            preview(&store, &wrong)
                .unwrap_err()
                .contains("まだ動いている")
        );
        wrong = run.clone();
        wrong.worktree_base = None;
        assert!(preview(&store, &wrong).is_err());
        wrong = run.clone();
        wrong.worktree_base = Some("--output=elsewhere".into());
        assert!(preview(&store, &wrong).is_err());
        wrong = run.clone();
        wrong.id = "run-2".into();
        assert!(preview(&store, &wrong).unwrap_err().contains("場所"));
        wrong = run.clone();
        wrong
            .repository
            .as_mut()
            .unwrap()
            .common_dir
            .push_str("-other");
        assert!(preview(&store, &wrong).is_err());
        wrong = run.clone();
        wrong.kind = RunKind::Research;
        assert!(preview(&store, &wrong).is_err());
    }

    #[test]
    fn refuses_a_symlinked_worktree_or_a_git_pointer_to_another_repository() {
        let (_repo, _store, store, run) = setup();
        let path = Path::new(run.worktree.as_deref().unwrap());
        let moved = path.with_extension("old");
        std::fs::rename(path, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, path).unwrap();
        assert!(preview(&store, &run).is_err());
        std::fs::remove_file(path).unwrap();
        std::fs::rename(&moved, path).unwrap();
        let (_other, other) = repo();
        std::fs::write(
            path.join(".git"),
            format!("gitdir: {}\n", other.join(".git").display()),
        )
        .unwrap();
        assert!(
            preview(&store, &run)
                .unwrap_err()
                .contains("参照していません")
        );
    }

    #[test]
    fn ignores_external_diff_and_textconv_and_refuses_filters() {
        let (_repo, _store, store, run) = setup();
        let path = Path::new(run.worktree.as_deref().unwrap());
        let marker = store.join("must-not-run");
        let program = format!("touch '{}'", marker.display());
        git_in(path, &["config", "diff.external", &program]);
        git_in(path, &["config", "diff.tracked.textconv", &program]);
        std::fs::write(path.join(".gitattributes"), "tracked.txt diff=tracked\n").unwrap();
        std::fs::write(path.join("tracked.txt"), "changed\n").unwrap();
        let text = preview(&store, &run).unwrap();
        assert!(text.contains("-one") && text.contains("+changed"));
        assert!(!marker.exists());
        git_in(path, &["config", "filter.unsafe.clean", &program]);
        std::fs::write(path.join(".gitattributes"), "tracked.txt filter=unsafe\n").unwrap();
        assert!(
            preview(&store, &run)
                .unwrap_err()
                .contains("filter.unsafe.clean")
        );
        assert!(!marker.exists());
    }

    #[test]
    fn refuses_partial_clone_and_promisor_settings_including_included_config() {
        let (_repo, _store, store, run) = setup();
        let path = Path::new(run.worktree.as_deref().unwrap());
        for (key, value) in [
            ("extensions.partialClone", "origin"),
            ("remote.origin.promisor", "true"),
            ("remote.with.dots.promisor", "false"),
        ] {
            git_in(path, &["config", key, value]);
            assert!(
                preview(&store, &run)
                    .unwrap_err()
                    .contains("partial clone または promisor"),
                "{key} must be refused before reading objects"
            );
            git_in(path, &["config", "--unset", key]);
        }
        let included = store.join("promisor.conf");
        std::fs::write(&included, "[remote \"origin\"]\n\tpromisor = false\n").unwrap();
        git_in(
            path,
            &["config", "include.path", included.to_str().unwrap()],
        );
        assert!(
            preview(&store, &run)
                .unwrap_err()
                .contains("partial clone または promisor")
        );
    }

    #[test]
    fn a_promisor_preview_does_not_fetch_missing_objects_or_write_packs() {
        let (_repo, _store, store, run) = setup();
        let path = Path::new(run.worktree.as_deref().unwrap());
        let repository = run.repository.as_ref().unwrap();
        let origin = store.join("origin.git");
        // The remote is a separate local copy, so this test has no network
        // dependency and removing our blob cannot remove the remote's copy.
        git(
            &store,
            &[
                "clone",
                "--bare",
                "--no-hardlinks",
                &repository.top,
                origin.to_str().unwrap(),
            ],
        )
        .unwrap();
        let blob = guard::output_line(&git(path, &["rev-parse", "HEAD:tracked.txt"]).unwrap());
        let objects = Path::new(&repository.common_dir).join("objects");
        let missing = objects.join(&blob[..2]).join(&blob[2..]);
        std::fs::remove_file(&missing).unwrap();
        std::fs::write(path.join("tracked.txt"), "changed\n").unwrap();
        git_in(
            path,
            &["config", "remote.origin.url", origin.to_str().unwrap()],
        );
        git_in(path, &["config", "remote.origin.promisor", "true"]);
        let packs = || {
            let mut entries: Vec<_> = std::fs::read_dir(objects.join("pack"))
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect();
            entries.sort();
            entries
        };
        let before = packs();
        assert!(
            preview(&store, &run)
                .unwrap_err()
                .contains("partial clone または promisor")
        );
        assert_eq!(packs(), before, "a preview must not fetch or write packs");
        assert!(!missing.exists());

        // Prove the fixture would really fetch without the preview gate.
        // Only this explicit test command may populate the local cache.
        let unguarded = git(
            path,
            &[
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                run.worktree_base.as_deref().unwrap(),
                "--",
            ],
        )
        .unwrap();
        let unguarded = String::from_utf8(unguarded).unwrap();
        assert!(unguarded.contains("-one") && unguarded.contains("+changed"));
        assert_ne!(
            packs(),
            before,
            "the control diff must fetch the missing blob"
        );
    }

    #[test]
    fn names_omitted_binary_large_linked_and_non_utf8_new_files() {
        let (_repo, _store, store, run) = setup();
        let path = Path::new(run.worktree.as_deref().unwrap());
        std::fs::write(path.join("binary.dat"), [0, 1, 2]).unwrap();
        std::fs::write(path.join("other-encoding.txt"), [0xff, 0xfe]).unwrap();
        std::fs::write(
            path.join("large.txt"),
            vec![b'x'; MAX_UNTRACKED_FILE_BYTES + 1],
        )
        .unwrap();
        std::fs::write(store.join("outside.txt"), "outside-secret").unwrap();
        std::os::unix::fs::symlink(store.join("outside.txt"), path.join("link.txt")).unwrap();
        std::fs::hard_link(store.join("outside.txt"), path.join("hard.txt")).unwrap();
        let text = preview(&store, &run).unwrap();
        for label in [
            "バイナリ",
            "UTF-8 ではない",
            "64 KiB",
            "シンボリックリンク",
            "ハードリンク",
        ] {
            assert!(text.contains(label), "missing {label}: {text}");
        }
        assert!(!text.contains("outside-secret"));
        assert!(text.contains("未追跡のファイル（5 件）"));
    }

    #[test]
    fn unusual_filenames_are_quoted_and_are_not_git_arguments() {
        let (_repo, _store, store, run) = setup();
        let path = Path::new(run.worktree.as_deref().unwrap());
        std::fs::write(path.join("--output=elsewhere"), "option-looking filename").unwrap();
        std::fs::write(path.join("a\nheading.txt"), "newline filename").unwrap();
        std::fs::write(path.join("日本語.txt"), "non-ASCII filename").unwrap();
        let text = preview(&store, &run).unwrap();
        assert!(text.contains("\n### \"--output=elsewhere\"\n\n"));
        assert!(text.contains("option-looking filename"));
        assert!(text.contains("\n### \"a\\nheading.txt\"\n\n"));
        assert!(text.contains("newline filename"));
        assert!(text.contains("\n### \"日本語.txt\"\n\n"));
        assert!(text.contains("non-ASCII filename"));
        assert_eq!(text.matches("\n### ").count(), 3);
        assert!(!path.join("elsewhere").exists());
    }

    #[test]
    fn non_utf8_untracked_names_are_quoted_and_cannot_escape_the_worktree() {
        // Some filesystems reject non-UTF-8 filenames before the preview can
        // run. Exercise the same path validation and heading formatter from
        // raw Git bytes without requiring such a name on disk.
        let relative = Path::new(OsStr::from_bytes(b"nested/not-utf8-\xff\nheading.txt"));
        assert_eq!(
            untracked_header(relative).unwrap(),
            "\n### \"nested/not-utf8-\\xFF\\nheading.txt\"\n\n"
        );
        for raw in [
            b"/not-utf8-\xff.txt".as_slice(),
            b"../not-utf8-\xff.txt".as_slice(),
            b"nested/../../not-utf8-\xff.txt".as_slice(),
        ] {
            let relative = Path::new(OsStr::from_bytes(raw));
            assert!(
                untracked_header(relative).is_err(),
                "must refuse a path outside the worktree: {relative:?}"
            );
        }
    }

    #[test]
    fn bounds_large_diffs_and_new_file_lists_with_an_explicit_notice() {
        let (_repo, _store, store, run) = setup();
        let path = Path::new(run.worktree.as_deref().unwrap());
        std::fs::write(path.join("tracked.txt"), "大きい変更\n".repeat(40_000)).unwrap();
        for i in 0..MAX_UNTRACKED_FILES + 1 {
            std::fs::write(path.join(format!("new-{i:03}.txt")), "new\n").unwrap();
        }
        let text = preview(&store, &run).unwrap();
        assert!(text.len() <= MAX_PREVIEW_BYTES);
        assert!(text.contains("256 KiB を超える"));
        assert!(text.contains("100 / 101 件"));
        assert!(!text.contains("### \"new-100.txt\""));
    }

    #[test]
    fn a_clean_worktree_says_both_kinds_of_changes_are_empty() {
        let (_repo, _store, store, run) = setup();
        let text = preview(&store, &run).unwrap();
        assert!(text.contains("追跡中のファイルに変更はありません"));
        assert!(text.contains("未追跡のファイルはありません"));
    }
}
