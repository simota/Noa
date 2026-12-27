//! A run edits an owned worktree; verification gets separate copies of its
//! exact commit, tracked delta and untracked files.

use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use crate::model::TargetSnapshot;

use super::fs;

const MAX_SNAPSHOT_BYTES: usize = 64 * 1024 * 1024;

/// Snapshot patches are machine input for `git apply` and evidence hashing.
/// Display preferences must not add ANSI escapes or change their path/hunk syntax.
fn diff(repo: &Path, args: &[&str], limit: usize) -> Result<Vec<u8>, String> {
    let mut options = vec![
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--binary",
        "--ignore-submodules=none",
        "--submodule=short",
        "--no-color",
        "--src-prefix=a/",
        "--dst-prefix=b/",
        "--output-indicator-new=+",
        "--output-indicator-old=-",
        "--output-indicator-context= ",
    ];
    options.extend_from_slice(args);
    command_with_limit(repo, &options, limit)
}

pub fn command(repo: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    command_with_limit(repo, args, MAX_SNAPSHOT_BYTES)
}

fn git(repo: &Path, args: &[&str]) -> Command {
    let mut command = Command::new("git");
    command
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-C",
        ])
        .arg(repo)
        .args(args);
    remove_git_environment(&mut command);
    command
}

pub fn remove_git_environment(command: &mut Command) {
    for (name, _) in std::env::vars_os() {
        if name.as_encoded_bytes().starts_with(b"GIT_") {
            command.env_remove(name);
        }
    }
}

fn command_with_limit(repo: &Path, args: &[&str], limit: usize) -> Result<Vec<u8>, String> {
    super::process::output_with_limit(
        &mut git(repo, args),
        std::time::Duration::from_secs(30),
        limit,
    )
    .map_err(|message| format!("git {}: {message}", args.first().copied().unwrap_or("")))
}

pub struct Outcome {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Outcome {
    pub fn message(&self) -> String {
        let stderr = self.stderr.trim();
        if stderr.is_empty() {
            self.stdout.trim().to_owned()
        } else {
            stderr.to_owned()
        }
    }
}

pub fn outcome(repo: &Path, args: &[&str]) -> Result<Outcome, String> {
    let name = args.first().copied().unwrap_or("");
    let captured = super::process::capture(
        &mut git(repo, args),
        std::time::Duration::from_secs(30),
        MAX_SNAPSHOT_BYTES,
    )
    .map_err(|message| format!("git {name}: {message}"))?;
    let code = captured
        .finished
        .and_then(|status| status.code())
        .ok_or_else(|| format!("git {name}: 応答が時間内に確認できません"))?;
    if captured.exceeded {
        return Err(format!("git {name}: 出力が読込上限を超えました"));
    }
    Ok(Outcome {
        code,
        stdout: String::from_utf8_lossy(&captured.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&captured.stderr).into_owned(),
    })
}

fn object_id(value: &str) -> Result<String, String> {
    let value = value.trim();
    if !(value.len() == 40 || value.len() == 64) || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("Gitのオブジェクト識別子が不正です: {value}"));
    }
    Ok(value.to_owned())
}

pub fn resolve_commit(repo: &Path, revision: &str) -> Result<Option<String>, String> {
    let revision = format!("{revision}^{{commit}}");
    let result = outcome(
        repo,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &revision,
        ],
    )?;
    match result.code {
        0 => object_id(&result.stdout).map(Some),
        1 => Ok(None),
        _ => Err(format!("git rev-parse: {}", result.message())),
    }
}

pub fn merge_head(repo: &Path) -> Result<Option<String>, String> {
    let result = outcome(repo, &["rev-parse", "--verify", "--quiet", "MERGE_HEAD"])?;
    match result.code {
        0 => object_id(&result.stdout).map(Some),
        1 => Ok(None),
        _ => Err(format!("git rev-parse: {}", result.message())),
    }
}

pub fn is_ancestor(repo: &Path, ancestor: &str, descendant: &str) -> Result<bool, String> {
    let result = outcome(repo, &["merge-base", "--is-ancestor", ancestor, descendant])?;
    match result.code {
        0 => Ok(true),
        1 => Ok(false),
        _ => Err(format!("git merge-base: {}", result.message())),
    }
}

pub fn parents(repo: &Path, commit: &str) -> Result<Vec<String>, String> {
    text(repo, &["rev-list", "--parents", "-n", "1", commit, "--"])?
        .split_whitespace()
        .skip(1)
        .map(object_id)
        .collect()
}

pub fn symbolic_head(repo: &Path) -> Result<Option<String>, String> {
    let result = outcome(repo, &["symbolic-ref", "--quiet", "HEAD"])?;
    match result.code {
        0 => Ok(Some(result.stdout.trim_end_matches('\n').to_owned())),
        1 => Ok(None),
        _ => Err(format!("git symbolic-ref: {}", result.message())),
    }
}

pub fn origin_default_branch(repo: &Path) -> Result<Option<String>, String> {
    let result = outcome(
        repo,
        &["symbolic-ref", "--quiet", "refs/remotes/origin/HEAD"],
    )?;
    match result.code {
        0 => Ok(result
            .stdout
            .trim_end_matches('\n')
            .strip_prefix("refs/remotes/origin/")
            .map(str::to_owned)),
        1 => Ok(None),
        _ => Err(format!("git symbolic-ref: {}", result.message())),
    }
}

pub fn valid_branch_name(repo: &Path, name: &str) -> Result<bool, String> {
    let result = outcome(repo, &["check-ref-format", "--branch", name])?;
    Ok(result.code == 0 && result.stdout.trim_end_matches('\n') == name)
}

pub fn unmerged_paths(repo: &Path) -> Result<Vec<Vec<u8>>, String> {
    let names = command(
        repo,
        &[
            "diff",
            "--no-ext-diff",
            "--name-only",
            "--diff-filter=U",
            "-z",
        ],
    )?;
    Ok(names
        .split(|b| *b == 0)
        .filter(|name| !name.is_empty())
        .map(<[u8]>::to_vec)
        .collect())
}

pub fn has_tracked_changes(repo: &Path) -> Result<bool, String> {
    let status = command(
        repo,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=no",
            "--ignore-submodules=none",
        ],
    )?;
    Ok(!status.is_empty())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worktree {
    pub path: PathBuf,
    pub head: Option<String>,
    pub branch: Option<String>,
}

pub fn parse_worktrees(listing: &[u8]) -> Result<Vec<Worktree>, String> {
    let mut worktrees = Vec::new();
    let mut current: Option<Worktree> = None;
    for field in listing.split(|b| *b == 0) {
        if field.is_empty() {
            worktrees.extend(current.take());
            continue;
        }
        let (key, value) = match field.iter().position(|b| *b == b' ') {
            Some(space) => (&field[..space], &field[space + 1..]),
            None => (field, &field[field.len()..]),
        };
        let text = || String::from_utf8_lossy(value).into_owned();
        match (key, current.as_mut()) {
            (b"worktree", _) => {
                worktrees.extend(current.take());
                current = Some(Worktree {
                    path: PathBuf::from(std::ffi::OsStr::from_bytes(value)),
                    head: None,
                    branch: None,
                });
            }
            (b"HEAD", Some(worktree)) => worktree.head = Some(text()),
            (b"branch", Some(worktree)) => worktree.branch = Some(text()),
            (_, Some(_)) => {}
            (_, None) => return Err("worktree一覧の形式が不正です".into()),
        }
    }
    worktrees.extend(current);
    Ok(worktrees)
}

pub fn worktrees(repo: &Path) -> Result<Vec<Worktree>, String> {
    parse_worktrees(&command(repo, &["worktree", "list", "--porcelain", "-z"])?)
}

pub fn text(repo: &Path, args: &[&str]) -> Result<String, String> {
    String::from_utf8(command(repo, args)?)
        // Paths can end in whitespace, including a newline. Remove only the
        // record terminator emitted by Git, never bytes from the actual path.
        .map(|mut s| {
            if s.ends_with('\n') {
                s.pop();
            }
            s
        })
        .map_err(|_| "git の応答がUTF-8ではありません".into())
}

pub fn repository(path: &Path) -> Result<PathBuf, String> {
    let value = text(path, &["rev-parse", "--show-toplevel"])?;
    std::fs::canonicalize(value).map_err(|e| e.to_string())
}

pub fn common_dir(path: &Path) -> Result<PathBuf, String> {
    let dir = PathBuf::from(text(path, &["rev-parse", "--git-common-dir"])?);
    std::fs::canonicalize(if dir.is_absolute() {
        dir
    } else {
        path.join(dir)
    })
    .map_err(|e| e.to_string())
}

pub fn head(repo: &Path) -> Result<String, String> {
    let sha = text(repo, &["rev-parse", "--verify", "HEAD"])?;
    if !(sha.len() == 40 || sha.len() == 64) || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("HEADの識別子が不正です".into());
    }
    Ok(sha)
}

fn relative(name: &[u8]) -> Result<PathBuf, String> {
    let value = std::str::from_utf8(name)
        .map_err(|_| "UTF-8でないファイル名は現在のスナップショットに対応していません")?;
    let path = PathBuf::from(value);
    if path.is_absolute()
        || path
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err("スナップショットに相対パスでないファイルがあります".into());
    }
    Ok(path)
}

struct Capture {
    patch: Vec<u8>,
    untracked: Vec<(PathBuf, Vec<u8>, u32)>,
    digest: String,
}

fn capture(repo: &Path) -> Result<Capture, String> {
    if !command(repo, &["ls-files", "-z", "--", ".noa/workflow"])?.is_empty() {
        return Err(".noa/workflow は成果物用の予約領域です。追跡済みファイルがあるため対象を省略せず停止しました".into());
    }
    let patch = diff(
        repo,
        &["HEAD", "--", ".", ":(exclude).noa/workflow/**"],
        MAX_SNAPSHOT_BYTES,
    )?;
    if patch.len() > MAX_SNAPSHOT_BYTES {
        return Err("変更スナップショットが64 MiBを超えています".into());
    }
    let mut bytes = patch.clone();
    let names = command(repo, &["ls-files", "--others", "--exclude-standard", "-z"])?;
    let mut untracked = Vec::new();
    for name in names.split(|b| *b == 0).filter(|n| !n.is_empty()) {
        let path = relative(name)?;
        if path.starts_with(".noa/workflow") {
            continue;
        }
        // Untracked symlinks and nested repositories are refused, not
        // followed; name the entry so the person can resolve it.
        let content = fs::read(&repo.join(&path), MAX_SNAPSHOT_BYTES as u64)
            .map_err(|e| format!("未追跡の {} を対象に含められません: {e}", path.display()))?
            .ok_or_else(|| format!("スナップショット中に {} が消えました", path.display()))?;
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(repo.join(&path))
            .map_err(|e| e.to_string())?
            .permissions()
            .mode()
            & 0o777;
        bytes.extend_from_slice(&(name.len() as u64).to_le_bytes());
        bytes.extend_from_slice(name);
        bytes.extend_from_slice(&mode.to_le_bytes());
        bytes.extend_from_slice(&(content.len() as u64).to_le_bytes());
        bytes.extend_from_slice(&content);
        if bytes.len() > MAX_SNAPSHOT_BYTES {
            return Err("未追跡ファイルを含むスナップショットが64 MiBを超えています".into());
        }
        untracked.push((path, content, mode));
    }
    Ok(Capture {
        patch,
        untracked,
        digest: fs::hash(&bytes),
    })
}

pub fn snapshot(repo: &Path, base_sha: &str) -> Result<TargetSnapshot, String> {
    let before = head(repo)?;
    let capture = capture(repo)?;
    if before != head(repo)? {
        return Err("対象のHEADが読込中に変わりました。もう一度確認してください".into());
    }
    Ok(TargetSnapshot {
        base_sha: base_sha.to_owned(),
        head_sha: before,
        dirty_digest: capture.digest,
    })
}

pub fn same_snapshot(repo: &Path, target: &TargetSnapshot) -> Result<(), String> {
    if snapshot(repo, &target.base_sha)? != *target {
        return Err(
            "対象の変更版が実行時と異なります。旧版の承認・検証結果は使用できません".into(),
        );
    }
    Ok(())
}

pub fn is_clean(target: &TargetSnapshot) -> bool {
    target.dirty_digest == fs::hash(&[])
}

/// This evidence is the committed change between fixed object IDs. Local
/// uncommitted bytes remain bound by the separate target snapshot digest.
pub fn committed_diff(repo: &Path, target: &TargetSnapshot) -> Result<Vec<u8>, String> {
    diff(
        repo,
        &[&target.base_sha, &target.head_sha, "--"],
        8 * 1024 * 1024,
    )
}

/// This function never removes an existing worktree or resets its files.
/// The caller must have durably reserved a unique path before calling it.
pub fn prepare(
    source: &Path,
    destination: &Path,
    branch: Option<&str>,
    target: &TargetSnapshot,
) -> Result<(), String> {
    same_snapshot(source, target)?;
    if destination.exists() {
        if common_dir(source)? != common_dir(destination)? {
            return Err("保存済みworktreeが別のリポジトリを指しています".into());
        }
        return same_snapshot(destination, target);
    }
    let parent = destination.parent().ok_or("worktreeの保存先が不正です")?;
    fs::plain_dirs(parent)?;
    let delta = capture(source)?;
    if delta.digest != target.dirty_digest {
        return Err("worktreeを準備する間に対象が変わりました".into());
    }
    let path = destination
        .to_str()
        .ok_or("worktreeパスはUTF-8である必要があります")?;
    match branch {
        Some(branch) => {
            command(
                source,
                &[
                    "worktree",
                    "add",
                    "-b",
                    branch,
                    "--",
                    path,
                    &target.head_sha,
                ],
            )?;
        }
        None => {
            command(
                source,
                &["worktree", "add", "--detach", "--", path, &target.head_sha],
            )?;
        }
    }
    if !delta.patch.is_empty() {
        let patch = parent.join(format!(
            ".{}.patch",
            destination
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("snapshot")
        ));
        fs::atomic_write(&patch, &delta.patch)?;
        // Capture hashes tracked changes separately from untracked files.
        // Update only this new worktree's index so additions, renames and
        // deletions keep the same classification when its snapshot is read.
        let result = command(
            destination,
            &[
                "apply",
                "--binary",
                "--index",
                "--",
                patch.to_str().ok_or("patchパスが不正です")?,
            ],
        );
        let _ = std::fs::remove_file(patch);
        result?;
    }
    for (name, content, mode) in delta.untracked {
        let output = destination.join(name);
        if output.exists() {
            return Err("未追跡ファイルがworktree内の既存ファイルと競合しました".into());
        }
        fs::atomic_write(&output, &content)?;
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&output, std::fs::Permissions::from_mode(mode))
            .map_err(|e| e.to_string())?;
    }
    same_snapshot(source, target)?;
    same_snapshot(destination, target)
}

pub fn branch(repo: &Path) -> Result<String, String> {
    let value = text(repo, &["symbolic-ref", "--quiet", "--short", "HEAD"])?;
    if !value.starts_with("noa-workflow/") {
        return Err("Workflowが作成したブランチだけを公開できます".into());
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worktree_listings_keep_paths_with_spaces_and_newlines() {
        let listing = b"worktree /repo\0HEAD 1111111111111111111111111111111111111111\0branch refs/heads/main\0\0worktree /state/a b\nc\0HEAD 2222222222222222222222222222222222222222\0detached\0\0";
        assert_eq!(
            parse_worktrees(listing).unwrap(),
            [
                Worktree {
                    path: PathBuf::from("/repo"),
                    head: Some("1111111111111111111111111111111111111111".into()),
                    branch: Some("refs/heads/main".into()),
                },
                Worktree {
                    path: PathBuf::from("/state/a b\nc"),
                    head: Some("2222222222222222222222222222222222222222".into()),
                    branch: None,
                },
            ]
        );
        assert!(parse_worktrees(b"HEAD 1111\0\0").is_err());
        let listing = b"worktree /state/\xffname\0HEAD 1111111111111111111111111111111111111111\0branch refs/heads/factory/unit\0\0";
        let parsed = parse_worktrees(listing).unwrap();
        assert_eq!(parsed[0].path.as_os_str().as_bytes(), b"/state/\xffname");
        assert_eq!(parsed[0].branch.as_deref(), Some("refs/heads/factory/unit"));
    }

    #[test]
    fn untracked_paths_cannot_escape_the_snapshot() {
        for name in [b"../secret".as_slice(), b"/secret", b"a/../b"] {
            assert!(relative(name).is_err());
        }
        assert_eq!(
            relative(b"src/main.rs").unwrap(),
            PathBuf::from("src/main.rs")
        );
    }

    #[test]
    fn a_refused_untracked_symlink_is_named_in_the_error() {
        let directory = tempfile::tempdir().unwrap();
        let repo = std::fs::canonicalize(directory.path()).unwrap();
        command(&repo, &["init", "-q"]).unwrap();
        command(&repo, &["config", "user.name", "Workflow Test"]).unwrap();
        command(&repo, &["config", "user.email", "workflow@example.invalid"]).unwrap();
        std::fs::write(repo.join("README.md"), "fixture\n").unwrap();
        command(&repo, &["add", "README.md"]).unwrap();
        command(&repo, &["commit", "-qm", "fixture"]).unwrap();
        std::os::unix::fs::symlink("README.md", repo.join("linked-notes")).unwrap();
        let error = snapshot(&repo, &head(&repo).unwrap()).unwrap_err();
        assert!(error.contains("linked-notes"), "{error}");
    }

    #[test]
    fn repository_paths_keep_trailing_whitespace_instead_of_selecting_a_sibling() {
        let directory = tempfile::tempdir().unwrap();
        let directory = std::fs::canonicalize(directory.path()).unwrap();
        for suffix in [" ", "\n"] {
            let source = directory.join(format!("source{suffix}"));
            let sibling = directory.join("source");
            let metadata = if suffix == "\n" {
                source.join(".git")
            } else {
                directory.join(format!("metadata{suffix}"))
            };
            std::fs::create_dir(&source).unwrap();
            std::fs::create_dir_all(&sibling).unwrap();
            command(&sibling, &["init", "-q"]).unwrap();
            if suffix == "\n" {
                command(&source, &["init", "-q"]).unwrap();
            } else {
                command(
                    &source,
                    &[
                        "init",
                        "-q",
                        "--separate-git-dir",
                        metadata.to_str().unwrap(),
                    ],
                )
                .unwrap();
            }

            assert_eq!(repository(&source).unwrap(), source);
            assert_eq!(common_dir(&source).unwrap(), metadata);
        }
    }

    #[test]
    fn display_preferences_cannot_change_snapshot_patches_or_committed_evidence() {
        let directory = tempfile::tempdir().unwrap();
        let directory = std::fs::canonicalize(directory.path()).unwrap();
        let source = directory.join("source");
        std::fs::create_dir(&source).unwrap();
        command(&source, &["init", "-q"]).unwrap();
        command(&source, &["config", "user.name", "Workflow Test"]).unwrap();
        command(
            &source,
            &["config", "user.email", "workflow@example.invalid"],
        )
        .unwrap();
        std::fs::write(source.join("tracked.txt"), "before\ncontext\n").unwrap();
        command(&source, &["add", "tracked.txt"]).unwrap();
        command(&source, &["commit", "-qm", "initial"]).unwrap();
        let base = head(&source).unwrap();
        std::fs::write(source.join("tracked.txt"), "committed\ncontext\n").unwrap();
        command(&source, &["commit", "-qam", "change"]).unwrap();
        std::fs::write(source.join("tracked.txt"), "uncommitted\ncontext\n").unwrap();
        let target = snapshot(&source, &base).unwrap();
        let evidence = committed_diff(&source, &target).unwrap();

        for (key, value) in [
            ("color.ui", "always"),
            ("diff.noprefix", "true"),
            ("diff.mnemonicprefix", "true"),
            ("diff.srcPrefix", "custom/old/"),
            ("diff.dstPrefix", "custom/new/"),
            ("diff.outputIndicatorNew", ">"),
            ("diff.outputIndicatorOld", "<"),
            ("diff.outputIndicatorContext", "_"),
        ] {
            command(&source, &["config", key, value]).unwrap();
        }
        assert_eq!(snapshot(&source, &base).unwrap(), target);
        assert_eq!(committed_diff(&source, &target).unwrap(), evidence);
        assert!(!evidence.contains(&0x1b));

        let isolated = directory.join("isolated");
        prepare(&source, &isolated, None, &target).unwrap();
        assert_eq!(snapshot(&isolated, &base).unwrap(), target);
        assert_eq!(
            std::fs::read(isolated.join("tracked.txt")).unwrap(),
            b"uncommitted\ncontext\n"
        );
    }

    #[test]
    fn submodule_preferences_cannot_hide_target_changes_or_rewrite_evidence() {
        let directory = tempfile::tempdir().unwrap();
        let source = std::fs::canonicalize(directory.path()).unwrap();
        let submodule = source.join("submodule");
        std::fs::create_dir(&submodule).unwrap();
        for repository in [&source, &submodule] {
            command(repository, &["init", "-q"]).unwrap();
            command(repository, &["config", "user.name", "Workflow Test"]).unwrap();
            command(
                repository,
                &["config", "user.email", "workflow@example.invalid"],
            )
            .unwrap();
        }
        std::fs::write(submodule.join("tracked.txt"), "before\n").unwrap();
        command(&submodule, &["add", "tracked.txt"]).unwrap();
        command(&submodule, &["commit", "-qm", "initial"]).unwrap();
        command(&source, &["add", "submodule"]).unwrap();
        command(&source, &["commit", "-qm", "add gitlink"]).unwrap();
        let base = head(&source).unwrap();
        let clean = snapshot(&source, &base).unwrap();
        command(&source, &["config", "diff.ignoreSubmodules", "all"]).unwrap();
        command(&source, &["config", "diff.submodule", "log"]).unwrap();

        std::fs::write(submodule.join("tracked.txt"), "changed\n").unwrap();
        let dirty = snapshot(&source, &base).unwrap();
        assert_ne!(dirty, clean);
        assert!(!is_clean(&dirty));
        command(&submodule, &["commit", "-qam", "change"]).unwrap();
        let updated = snapshot(&source, &base).unwrap();
        assert_ne!(updated, dirty);
        assert!(!is_clean(&updated));
        command(&source, &["add", "submodule"]).unwrap();
        command(&source, &["commit", "-qm", "update gitlink"]).unwrap();
        let target = snapshot(&source, &base).unwrap();
        let evidence = committed_diff(&source, &target).unwrap();
        let evidence = String::from_utf8(evidence).unwrap();
        assert!(evidence.starts_with("diff --git a/submodule b/submodule\n"));
        assert!(evidence.contains(&format!("+Subproject commit {}", head(&submodule).unwrap())));
    }

    #[test]
    fn isolated_snapshot_keeps_dirty_and_untracked_bytes_without_touching_source() {
        let directory = tempfile::tempdir().unwrap();
        let directory = std::fs::canonicalize(directory.path()).unwrap();
        let source = directory.join("source");
        std::fs::create_dir(&source).unwrap();
        command(&source, &["init", "-q"]).unwrap();
        command(&source, &["config", "user.name", "Workflow Test"]).unwrap();
        command(
            &source,
            &["config", "user.email", "workflow@example.invalid"],
        )
        .unwrap();
        std::fs::write(source.join("tracked.txt"), "initial\n").unwrap();
        command(&source, &["add", "tracked.txt"]).unwrap();
        command(&source, &["commit", "-qm", "initial"]).unwrap();
        let base = head(&source).unwrap();
        std::fs::write(source.join("tracked.txt"), "changed\n").unwrap();
        std::fs::write(source.join("untracked.txt"), "keep me\n").unwrap();
        std::fs::create_dir(source.join(".noa")).unwrap();
        std::fs::write(source.join(".noa/project-config.json"), "{\"keep\":true}\n").unwrap();
        // Canonical snapshots must not invoke configured diff transforms.
        command(&source, &["config", "diff.external", "/bin/false"]).unwrap();
        let target = snapshot(&source, &base).unwrap();
        let isolated = directory.join("isolated");
        prepare(&source, &isolated, Some("noa-workflow/test"), &target).unwrap();
        assert_eq!(snapshot(&isolated, &base).unwrap(), target);
        assert_eq!(
            std::fs::read_to_string(isolated.join("untracked.txt")).unwrap(),
            "keep me\n"
        );
        assert_eq!(
            std::fs::read_to_string(isolated.join(".noa/project-config.json")).unwrap(),
            "{\"keep\":true}\n"
        );
        std::fs::write(isolated.join("tracked.txt"), "isolated edit\n").unwrap();
        assert_eq!(
            std::fs::read_to_string(source.join("tracked.txt")).unwrap(),
            "changed\n"
        );
        assert!(same_snapshot(&isolated, &target).is_err());
        assert!(prepare(&source, &isolated, None, &target).is_err());
        std::fs::create_dir_all(source.join(".noa/workflow")).unwrap();
        std::fs::write(source.join(".noa/workflow/project-owned.txt"), "tracked\n").unwrap();
        command(&source, &["add", ".noa/workflow/project-owned.txt"]).unwrap();
        assert!(snapshot(&source, &base).is_err());
    }

    #[test]
    fn isolated_snapshot_keeps_staged_additions_renames_and_mixed_edits() {
        let directory = tempfile::tempdir().unwrap();
        let directory = std::fs::canonicalize(directory.path()).unwrap();
        let source = directory.join("source");
        std::fs::create_dir(&source).unwrap();
        command(&source, &["init", "-q"]).unwrap();
        command(&source, &["config", "user.name", "Workflow Test"]).unwrap();
        command(
            &source,
            &["config", "user.email", "workflow@example.invalid"],
        )
        .unwrap();
        std::fs::write(source.join("original.txt"), "rename me\n").unwrap();
        std::fs::write(source.join("tracked.txt"), "initial\n").unwrap();
        std::fs::write(source.join("removed.txt"), "remove me\n").unwrap();
        command(&source, &["add", "."]).unwrap();
        command(&source, &["commit", "-qm", "initial"]).unwrap();
        let base = head(&source).unwrap();

        command(&source, &["mv", "original.txt", "renamed.txt"]).unwrap();
        command(&source, &["rm", "removed.txt"]).unwrap();
        std::fs::write(source.join("added.txt"), "staged addition\n").unwrap();
        std::fs::write(source.join("tracked.txt"), "staged edit\n").unwrap();
        command(&source, &["add", "added.txt", "tracked.txt"]).unwrap();
        std::fs::write(source.join("added.txt"), "staged addition\nunstaged edit\n").unwrap();
        std::fs::write(source.join("tracked.txt"), "unstaged final edit\n").unwrap();
        std::fs::write(source.join("untracked.txt"), "keep untracked\n").unwrap();
        let staged = command(&source, &["ls-files", "--stage", "-z"]).unwrap();
        let status = command(&source, &["status", "--porcelain=v1", "-z"]).unwrap();
        let target = snapshot(&source, &base).unwrap();
        let isolated = directory.join("isolated");

        prepare(&source, &isolated, Some("noa-workflow/staged"), &target).unwrap();

        assert_eq!(snapshot(&isolated, &base).unwrap(), target);
        for (name, content) in [
            ("renamed.txt", "rename me\n"),
            ("added.txt", "staged addition\nunstaged edit\n"),
            ("tracked.txt", "unstaged final edit\n"),
            ("untracked.txt", "keep untracked\n"),
        ] {
            assert_eq!(
                std::fs::read_to_string(isolated.join(name)).unwrap(),
                content
            );
            assert_eq!(std::fs::read_to_string(source.join(name)).unwrap(), content);
        }
        for name in ["original.txt", "removed.txt"] {
            assert!(!isolated.join(name).exists());
            assert!(!source.join(name).exists());
        }
        assert_eq!(
            command(
                &isolated,
                &["ls-files", "--others", "--exclude-standard", "-z"]
            )
            .unwrap(),
            b"untracked.txt\0"
        );
        assert_eq!(
            command(&source, &["ls-files", "--stage", "-z"]).unwrap(),
            staged
        );
        assert_eq!(
            command(&source, &["status", "--porcelain=v1", "-z"]).unwrap(),
            status
        );
        assert_eq!(snapshot(&source, &base).unwrap(), target);
    }

    #[test]
    fn isolated_snapshot_keeps_a_staged_deletion_with_an_untracked_replacement() {
        let directory = tempfile::tempdir().unwrap();
        let directory = std::fs::canonicalize(directory.path()).unwrap();
        let source = directory.join("source");
        std::fs::create_dir(&source).unwrap();
        command(&source, &["init", "-q"]).unwrap();
        command(&source, &["config", "user.name", "Workflow Test"]).unwrap();
        command(
            &source,
            &["config", "user.email", "workflow@example.invalid"],
        )
        .unwrap();
        std::fs::write(source.join("replaced.txt"), "initial\n").unwrap();
        command(&source, &["add", "replaced.txt"]).unwrap();
        command(&source, &["commit", "-qm", "initial"]).unwrap();
        let base = head(&source).unwrap();
        command(&source, &["rm", "replaced.txt"]).unwrap();
        std::fs::write(source.join("replaced.txt"), "untracked replacement\n").unwrap();
        let staged = command(&source, &["ls-files", "--stage", "-z"]).unwrap();
        let status = command(&source, &["status", "--porcelain=v1", "-z"]).unwrap();
        let target = snapshot(&source, &base).unwrap();
        let isolated = directory.join("isolated");

        prepare(&source, &isolated, None, &target).unwrap();

        assert_eq!(snapshot(&isolated, &base).unwrap(), target);
        assert_eq!(
            command(
                &isolated,
                &["ls-files", "--others", "--exclude-standard", "-z"]
            )
            .unwrap(),
            b"replaced.txt\0"
        );
        for repository in [&source, &isolated] {
            assert_eq!(
                std::fs::read_to_string(repository.join("replaced.txt")).unwrap(),
                "untracked replacement\n"
            );
        }
        assert_eq!(
            command(&source, &["ls-files", "--stage", "-z"]).unwrap(),
            staged
        );
        assert_eq!(
            command(&source, &["status", "--porcelain=v1", "-z"]).unwrap(),
            status
        );
        assert_eq!(snapshot(&source, &base).unwrap(), target);
    }
}
