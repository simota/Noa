//! T2 worktrees (D9): each change run works in its own detached worktree,
//! made from the commit HEAD named when the run started, so the user's
//! checkout is never touched. The worktree lives in Ember's own data
//! directory, `<data>/worktrees/<repository key>/<run id>`, not under the
//! repository: Ember writes nothing into the user's checkout (no `.noa/`,
//! no ignore file), so nothing there can be resurrected or shadowed (review
//! 2 #5, #6; this supersedes the memo's `<repo>/.noa/ember/<run>`). Git
//! itself records the worktree in the repository's `.git/worktrees/`.
//!
//! A worktree is Ember's only once [`create`] made and verified it: the
//! parent directories are opened without following links and held while
//! git runs, and afterwards the new directory must be the one in that
//! parent, at the expected canonical path, registered with git, detached at
//! the base commit. The service persists the base commit only then, and
//! that record is what [`remove`] and the Workflow handoff require (review
//! 2 #3, #8).
//!
//! Git runs as the guard runs it (`guard::run_git`: no system or global
//! config, no hooks, no fsmonitor, no `GIT_*` of Ember's), and a repository
//! the guard refuses (a filter, partial clone/promisor setting or submodules)
//! is refused here too: checking out, diffing and removing compare file
//! contents, and missing objects can start remote helpers. Creation registers
//! an empty worktree first: `includeIf.gitdir` can enable a filter or promisor
//! remote only in that new directory, so its effective config is checked before
//! any files are checked out. A rejected registration is left at the reported
//! path without starting an agent. The check and git's own read of the
//! config are separate steps; an agent still running could change the
//! config between them, which is why a run whose agent may still run holds
//! its worktree (review 2 #7).

use std::ffi::CString;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::guard;
use crate::model::{ChangeSummary, MAX_STAT_BYTES, RepositoryId};

/// `git worktree add` checks out every file; a large repository takes a
/// while.
const ADD_TIMEOUT: Duration = Duration::from_secs(180);
const TIMEOUT: Duration = Duration::from_secs(30);
/// Under Ember's data directory.
pub const WORKTREES_DIR: &str = "worktrees";
const NOT_GIT: &str = "このプロジェクトは Git リポジトリではありません。変更の依頼は Git リポジトリのプロジェクトでのみ受け付けます";

/// The Git repository `root` is in: its checkout's top level and common
/// directory (canonical) and `root` relative to the top. A directory
/// outside Git is an error. Nothing is checked for safety here: a
/// conversation records this when it is accepted, so a delegated change
/// can be held to the same repository (review 2 #4).
pub fn identify(root: &Path) -> Result<RepositoryId, String> {
    if !root.is_dir() {
        return Err(format!("プロジェクト {} を確認できません", root.display()));
    }
    let top = match guard::git(root, &["rev-parse", "--show-toplevel"]) {
        Ok(top) => guard::output_line(&top),
        Err(guard::GitError::NotARepository) => return Err(NOT_GIT.into()),
        Err(guard::GitError::Failed(why)) => return Err(why),
    };
    let common = guard::git(
        root,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .map_err(guard::failed)?;
    let canonical = |path: &Path| {
        path.canonicalize()
            .map_err(|e| format!("リポジトリ {} を確認できません: {e}", path.display()))
    };
    let top = canonical(Path::new(&top))?;
    let common = canonical(Path::new(&guard::output_line(&common)))?;
    let here = canonical(root)?;
    let subdir = here
        .strip_prefix(&top)
        .map_err(|_| "プロジェクトがリポジトリの作業ツリーの外にあります".to_string())?;
    let text = |path: &Path| {
        path.to_str()
            .map(str::to_owned)
            .ok_or_else(|| "リポジトリのパスは UTF-8 である必要があります".to_string())
    };
    Ok(RepositoryId {
        top: text(&top)?,
        common_dir: text(&common)?,
        subdir: text(subdir)?,
    })
}

/// [`identify`], for a change: the repository must also be one the guard
/// would compare and a worktree may be made from (D5).
pub fn repository(root: &Path) -> Result<RepositoryId, String> {
    let id = identify(root)?;
    refuse(Path::new(&id.top), "変更の依頼を開始していません")?;
    Ok(id)
}

/// The guard's refusal of a repository whose check could start project code,
/// worded for what was not done.
fn refuse(dir: &Path, not_done: &str) -> Result<(), String> {
    guard::refuse_unsafe_repository(dir)
        .and_then(|()| guard::refuse_hidden_index_entries(dir))
        .map_err(|why| why.replace("読み取り専用の依頼を送っていません", not_done))
}

/// Where run `id`'s worktree goes: `<store>/worktrees/<key>/<id>`, where
/// the key names the repository (its common directory). `store` is Ember's
/// canonical data directory.
pub fn path_for(store: &Path, repo: &RepositoryId, id: &str) -> PathBuf {
    let key = crate::store::digest(repo.common_dir.as_bytes());
    store.join(WORKTREES_DIR).join(&key[..16]).join(id)
}

/// A worktree Ember made and verified.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Made {
    pub path: PathBuf,
    /// The commit it was made from.
    pub base: String,
    /// [`guard::config_fingerprint`] in the worktree once made: a change
    /// during the turn is found before the summary runs git again.
    pub config: String,
    /// Its registration's name under the repository's
    /// `<common dir>/worktrees/`, which the shared-area check leaves out.
    pub admin: String,
}

fn c_name(name: &std::ffi::OsStr) -> Result<CString, String> {
    CString::new(name.as_bytes()).map_err(|_| "worktree の名前が不正です".to_string())
}

/// `(dev, ino)` of an open descriptor.
fn identity_of(fd: &std::fs::File) -> Result<(u64, u64), String> {
    let meta = fd.metadata().map_err(|e| e.to_string())?;
    Ok((meta.dev(), meta.ino()))
}

/// Opens `name` beneath `parent` as a directory, never following a link.
fn open_beneath(parent: &std::fs::File, name: &CString) -> std::io::Result<std::fs::File> {
    // SAFETY: a single NUL-terminated component is opened beneath the held
    // directory; the returned descriptor is owned.
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: openat returned a new descriptor that nothing else owns.
    Ok(unsafe { std::fs::File::from_raw_fd(fd) })
}

/// Makes run `id`'s detached worktree at `path` (from [`path_for`]) from
/// the commit HEAD names now, and verifies it. A path that already exists
/// is refused: it is never reused or overwritten. Nothing is written into
/// the user's checkout, and nothing at all before HEAD names a commit.
pub fn create(repo: &RepositoryId, path: &Path) -> Result<Made, String> {
    let top = Path::new(&repo.top);
    refuse(top, "変更の依頼を開始していません")?;
    let head = guard::run_git(
        top,
        &["rev-parse", "--verify", "-q", "HEAD^{commit}"],
        TIMEOUT,
    )?;
    if head.code != Some(0) {
        return Err("リポジトリにコミットがないため、変更用の worktree を作れません".into());
    }
    let base = guard::output_line(&head.stdout);
    let (Some(parent_path), Some(name)) = (path.parent(), path.file_name()) else {
        return Err("worktree の場所が不正なため、変更を開始していません".into());
    };
    let name = c_name(name)?;
    // Every component is opened without following a link (created 0700
    // when missing), and the parent is held while git runs.
    let parent = crate::store::directory(parent_path, true)?;
    // SAFETY: geteuid has no arguments and does not access user memory.
    if parent.metadata().map_err(|e| e.to_string())?.uid() != unsafe { libc::geteuid() } {
        return Err("worktree の置き場所の所有者が現在のユーザーではありません".into());
    }
    match open_beneath(&parent, &name) {
        Err(e) if e.raw_os_error() == Some(libc::ENOENT) => {}
        _ => {
            return Err(format!(
                "{} が既にあります。以前の worktree を上書きしないため、変更を開始していません",
                path.display()
            ));
        }
    }
    let target = path
        .to_str()
        .ok_or("worktree の場所は UTF-8 である必要があります")?;
    let added = guard::run_git(
        top,
        &[
            "worktree",
            "add",
            "--detach",
            "--no-checkout",
            "--",
            target,
            &base,
        ],
        ADD_TIMEOUT,
    )?;
    if added.code != Some(0) {
        return Err(format!(
            "変更用の worktree を作れません（{}）",
            first_line(&added.stderr, "git worktree add が失敗しました")
        ));
    }
    let mut checkout_started = false;
    let initialized = (|| {
        verify_made(&parent, parent_path, &name, path, repo, &base)?;
        verify_owned(path, repo)?;
        // A conditional include can be inactive in the source checkout and
        // active in this worktree. Check here before reading file contents.
        refuse(path, "変更の依頼を開始していません")?;
        let config = guard::config_fingerprint(path)?;
        checkout_started = true;
        checkout(path, &base)?;
        verify_made(&parent, parent_path, &name, path, repo, &base)?;
        verify_owned(path, repo)?;
        refuse(path, "変更の依頼を開始していません")?;
        if guard::config_fingerprint(path)? != config {
            return Err(
                "worktree の展開中に Git の設定が変わったため、変更を開始していません".into(),
            );
        }
        let admin = admin_name(path, repo)?;
        Ok(Made {
            path: path.to_path_buf(),
            base,
            config,
            admin,
        })
    })();
    initialized.map_err(|why: String| {
        // Plain worktree remove treats an unpopulated index as dirty. Do not
        // force-remove a directory another process might have written to, or
        // prune unrelated registrations to hide a failed initialization.
        format!(
            "{why}。作成した worktree（{}）の登録を自動削除していません。{}エージェントは開始していません",
            path.display(),
            if checkout_started {
                "ファイルの展開が完了していない可能性があります。内容を確認してください。"
            } else {
                "ファイルは展開していません。"
            },
        )
    })
}

/// Populate the just-registered worktree. A one-tree merge into its empty
/// index aborts on unexpected files instead of overwriting another writer's
/// work, unlike read-tree --reset or reset --hard.
fn checkout(path: &Path, base: &str) -> Result<(), String> {
    let output = guard::run_git(
        path,
        &["read-tree", "--no-recurse-submodules", "-m", "-u", base],
        ADD_TIMEOUT,
    )?;
    if output.code == Some(0) {
        Ok(())
    } else {
        Err(format!(
            "作業用 worktree にファイルを展開できません（{}）",
            first_line(&output.stderr, "git read-tree が失敗しました")
        ))
    }
}

/// What [`create`] checks once git made the worktree: the new directory is
/// the one beneath the held parent, the parent is still at its path, the
/// path is canonical, and git registered exactly this path, detached at
/// `base`.
fn verify_made(
    parent: &std::fs::File,
    parent_path: &Path,
    name: &CString,
    path: &Path,
    repo: &RepositoryId,
    base: &str,
) -> Result<(), String> {
    let not_ours =
        |why: &str| format!("作った worktree を確認できないため、変更を開始していません（{why}）");
    let made = open_beneath(parent, name).map_err(|_| not_ours("想定の場所にありません"))?;
    let still = crate::store::directory(parent_path, false).map_err(|e| not_ours(&e))?;
    if identity_of(&still)? != identity_of(parent)? {
        return Err(not_ours("置き場所が作成中に置き換えられました"));
    }
    let canonical = path.canonicalize().map_err(|e| not_ours(&e.to_string()))?;
    let meta = std::fs::symlink_metadata(path).map_err(|e| not_ours(&e.to_string()))?;
    if canonical != path || (meta.dev(), meta.ino()) != identity_of(&made)? {
        return Err(not_ours("場所が一致しません"));
    }
    match registered(Path::new(&repo.top), path)? {
        Some(entry) if entry.detached && entry.head.as_deref() == Some(base) => Ok(()),
        Some(_) => Err(not_ours("作成時のコミットに detached ではありません")),
        None => Err(not_ours("Git に登録されていません")),
    }
}

/// The scope's directory `subdir` (relative to the repository's top) in
/// the worktree at `worktree`, canonical: where a T2 agent starts and what
/// `NOA_EMBER_WORKTREE` and codex's `-C` name. HEAD's tree decides what is
/// at `subdir` in the worktree, and a link it restores is followed by
/// anything that opens the path, so each link on the way, and the end,
/// must resolve inside the worktree; otherwise the agent would start
/// outside Ember's worktree with T2's permissions.
pub fn scope_dir(worktree: &Path, subdir: &str) -> Result<PathBuf, String> {
    let missing = || {
        format!(
            "選んだディレクトリ（{subdir}）が HEAD のコミットにないため、変更を開始していません"
        )
    };
    let outside = || {
        format!(
            "選んだディレクトリ（{subdir}）は HEAD のコミットではシンボリックリンクなどで作業用 worktree の外を指すため、変更を開始していません"
        )
    };
    let root = worktree.canonicalize().map_err(|e| {
        format!("作業用 worktree を確認できないため、変更を開始していません（{e}）")
    })?;
    let mut at = root.clone();
    for part in Path::new(subdir).components() {
        match part {
            std::path::Component::Normal(name) => at.push(name),
            std::path::Component::CurDir => continue,
            _ => return Err(outside()),
        }
        let meta = std::fs::symlink_metadata(&at).map_err(|_| missing())?;
        if meta.file_type().is_symlink() {
            let target = at.canonicalize().map_err(|_| missing())?;
            if !target.starts_with(&root) {
                return Err(outside());
            }
        }
    }
    let resolved = at.canonicalize().map_err(|_| missing())?;
    if !resolved.starts_with(&root) {
        return Err(outside());
    }
    if !resolved.is_dir() {
        return Err(missing());
    }
    Ok(resolved)
}

/// The name of the worktree at `path`'s registration, which must be
/// directly under `repo`'s `<common dir>/worktrees/`.
fn admin_name(path: &Path, repo: &RepositoryId) -> Result<String, String> {
    let dir = guard::git(path, &["rev-parse", "--path-format=absolute", "--git-dir"])
        .map_err(guard::failed)?;
    let dir = Path::new(&guard::output_line(&dir))
        .canonicalize()
        .map_err(|e| format!("worktree の登録を確認できません: {e}"))?;
    match dir.strip_prefix(Path::new(&repo.common_dir).join("worktrees")) {
        Ok(name) if name.components().count() == 1 => name
            .to_str()
            .map(str::to_owned)
            .ok_or_else(|| "worktree の登録名が UTF-8 ではありません".to_string()),
        _ => Err("worktree の登録がリポジトリの worktrees/ にありません".into()),
    }
}

/// One worktree as `git worktree list --porcelain` names it.
#[derive(Debug, PartialEq, Eq)]
struct Registered {
    head: Option<String>,
    detached: bool,
}

/// How the repository whose checkout is `top` registers the worktree at
/// `path`, if it does.
fn registered(top: &Path, path: &Path) -> Result<Option<Registered>, String> {
    let output = guard::run_git(top, &["worktree", "list", "--porcelain", "-z"], TIMEOUT)?;
    if output.code != Some(0) {
        return Err(format!(
            "Git の worktree の一覧を読めません（{}）",
            first_line(&output.stderr, "git worktree list が失敗しました")
        ));
    }
    let want = path.as_os_str().as_bytes();
    let mut current: Option<Registered> = None;
    let mut matched = false;
    for field in output.stdout.split(|b| *b == 0) {
        if field.is_empty() {
            if matched {
                return Ok(current);
            }
            current = None;
            continue;
        }
        if let Some(worktree) = field.strip_prefix(b"worktree ") {
            matched = worktree == want;
            current = Some(Registered {
                head: None,
                detached: false,
            });
        } else if let Some(entry) = current.as_mut() {
            if let Some(head) = field.strip_prefix(b"HEAD ") {
                entry.head = Some(String::from_utf8_lossy(head).into_owned());
            } else if field == b"detached" {
                entry.detached = true;
            }
        }
    }
    Ok(if matched { current } else { None })
}

fn first_line<'a>(text: &'a str, otherwise: &'a str) -> &'a str {
    text.lines()
        .next()
        .unwrap_or(otherwise)
        .trim_start_matches("fatal: ")
}

/// What the agent left in `made`, compared with the commit it was made
/// from (never with whatever HEAD is now): `git diff --stat <base>` (no
/// external diff, no textconv), the untracked files, whether HEAD moved and
/// how many commits it gained. A filter or any other config change made
/// meanwhile could run during the diff, so the summary is refused instead
/// (review 2 #2, #8).
pub fn summarize(made: &Made) -> ChangeSummary {
    let mut summary = ChangeSummary::default();
    let path = made.path.as_path();
    if let Err(why) = refuse(path, "差分を取っていません") {
        summary.error = Some(why);
        return summary;
    }
    match guard::config_fingerprint(path) {
        Ok(config) if config == made.config => {}
        Ok(_) => {
            summary.error = Some(
                "作業中に Git の設定が変わったため、差分を取っていません。設定を確認してください"
                    .into(),
            );
            return summary;
        }
        Err(why) => {
            summary.error = Some(why);
            return summary;
        }
    }
    let run = |args: &[&str]| -> Result<Vec<u8>, String> {
        let output = guard::run_git(path, args, TIMEOUT)?;
        if output.code == Some(0) {
            Ok(output.stdout)
        } else {
            Err(first_line(&output.stderr, "git が失敗しました").to_owned())
        }
    };
    match run(&["rev-parse", "--verify", "-q", "HEAD^{commit}"]) {
        Ok(head) => summary.head_moved = guard::output_line(&head) != made.base,
        Err(why) => {
            summary.error = Some(why);
            return summary;
        }
    }
    if summary.head_moved {
        let range = format!("{}..HEAD", made.base);
        match run(&["rev-list", "--count", &range]) {
            Ok(count) => {
                summary.commits = guard::output_line(&count).trim().parse().unwrap_or(0);
            }
            Err(why) => summary.error = Some(why),
        }
    }
    match run(&[
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--stat",
        &made.base,
        "--",
    ]) {
        Ok(stat) => {
            let mut stat = String::from_utf8_lossy(&stat).into_owned();
            if stat.len() > MAX_STAT_BYTES {
                // Keep the totals line, which comes last.
                let last = stat.lines().last().unwrap_or_default().to_owned();
                let mut cut = MAX_STAT_BYTES.saturating_sub(last.len() + 8);
                while !stat.is_char_boundary(cut) {
                    cut -= 1;
                }
                stat = format!("{}\n…\n{last}", &stat[..cut]);
            }
            summary.stat = stat;
        }
        Err(why) => {
            summary.error.get_or_insert(why);
        }
    }
    match run(&["ls-files", "--others", "--exclude-standard", "-z"]) {
        Ok(list) => {
            summary.untracked = list.split(|b| *b == 0).filter(|f| !f.is_empty()).count() as u64;
        }
        Err(why) => {
            summary.error.get_or_insert(why);
        }
    }
    summary
}

/// Checks that `path` is still the worktree Ember made for `repo`: it
/// exists at its canonical path, belongs to the recorded repository, and
/// its own Git registration points back to it. Used before Workflow handoff
/// and diff previews; a stale entry in `worktree list` is not ownership.
pub fn verify_owned(path: &Path, repo: &RepositoryId) -> Result<(), String> {
    let canonical = path
        .canonicalize()
        .map_err(|_| format!("作業用 worktree {} がありません", path.display()))?;
    if canonical != path {
        return Err("作業用 worktree の場所が記録と一致しません".into());
    }
    let original = identify(Path::new(&repo.top))?;
    if original.top != repo.top || original.common_dir != repo.common_dir {
        return Err("元のリポジトリが作成時と異なります".into());
    }
    let current = identify(path)?;
    if Path::new(&current.top) != path || current.common_dir != repo.common_dir {
        return Err("作業用 worktree が記録したリポジトリを参照していません".into());
    }
    // A copied .git file can still select a sibling worktree's index/HEAD
    // in the same repository. Check the selected administration directory's
    // backlink too; Git also supports links relative to that directory.
    let admin = Path::new(&repo.common_dir)
        .join("worktrees")
        .join(admin_name(path, repo)?);
    let backlink = crate::store::read(&admin.join("gitdir"), 4096)?
        .ok_or("作業用 worktree の登録先を確認できません")?;
    let backlink = admin
        .join(guard::output_line(&backlink))
        .canonicalize()
        .map_err(|_| "作業用 worktree の登録先を確認できません")?;
    if backlink != path.join(".git") {
        return Err("作業用 worktree が別の worktree の登録を参照しています".into());
    }
    match registered(Path::new(&repo.top), path)? {
        Some(_) => Ok(()),
        None => Err("作業用 worktree が Git に登録されていません".into()),
    }
}

/// Removes the worktree Ember made at `path` from `base`, with a plain `git
/// worktree remove` (never `--force`), only while the repository is still
/// `repo`, git registers this path, and its HEAD is still `base`: a moved
/// HEAD holds commits nothing else may point to, so it is kept (review 2
/// #8). Git refuses while the worktree holds modified or untracked files.
/// Every refusal is returned for the run to keep. A worktree that is
/// already gone counts as removed.
pub fn remove(path: &Path, base: &str, repo: &RepositoryId) -> Result<(), String> {
    if std::fs::symlink_metadata(path).is_err() {
        return Ok(());
    }
    let top = Path::new(&repo.top);
    let now = identify(top)?;
    if now.top != repo.top || now.common_dir != repo.common_dir {
        return Err("リポジトリが作成時と異なるため worktree を削除していません".into());
    }
    // Git compares file contents before removing: no filter may be set.
    refuse(top, "worktree を削除していません")?;
    match registered(top, path)? {
        None => {
            return Err("Git に登録された worktree と一致しないため削除していません".into());
        }
        Some(entry) if entry.head.as_deref() != Some(base) => {
            return Err("worktree の HEAD が作成時のコミットから移動しています。コミットされた成果を失わないよう削除していません".into());
        }
        Some(_) => {}
    }
    // An unregistered directory has no worktree index to inspect.
    refuse(path, "worktree を削除していません")?;
    let target = path.to_str().ok_or("worktree の場所が不正です")?;
    let output = guard::run_git(top, &["worktree", "remove", "--", target], TIMEOUT)?;
    if output.code == Some(0) {
        Ok(())
    } else {
        Err(format!(
            "git が worktree の削除を拒否しました（{}）",
            first_line(&output.stderr, "git worktree remove が失敗しました")
        ))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::process::{Command, Stdio};

    pub(crate) fn git_in(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .arg("-C")
            .arg(dir)
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    fn git_out(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    /// A repository with one commit, in a fresh directory.
    pub(crate) fn repo() -> (tempfile::TempDir, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        git_in(&root, &["init", "-q", "--template="]);
        std::fs::write(root.join("tracked.txt"), "one\n").unwrap();
        git_in(&root, &["add", "tracked.txt"]);
        git_in(&root, &["commit", "-q", "-m", "init"]);
        (temp, root)
    }

    /// Ember's data directory, canonical.
    pub(crate) fn store() -> (tempfile::TempDir, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        (temp, root)
    }

    /// A local promisor remote whose upload-pack records a fetch. No network
    /// is involved, and the remote has its own copies of the loose objects.
    pub(crate) fn promisor_remote(top: &Path, outside: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;

        let origin = outside.join("origin.git");
        git_in(
            outside,
            &[
                "clone",
                "--bare",
                "--no-hardlinks",
                top.to_str().unwrap(),
                origin.to_str().unwrap(),
            ],
        );
        let program = outside.join("upload-pack");
        std::fs::write(
            &program,
            "#!/bin/sh\n: > \"${0%/*}/fetch-ran\"\nexec git upload-pack \"$@\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
        let quoted = format!("'{}'", program.to_str().unwrap().replace('\'', "'\\''"));
        for (key, value) in [
            ("remote.origin.url", origin.to_str().unwrap()),
            ("remote.origin.promisor", "true"),
            ("remote.origin.uploadpack", quoted.as_str()),
        ] {
            git_in(top, &["config", key, value]);
        }
        outside.join("fetch-ran")
    }

    fn made(top: &Path, store: &Path, id: &str) -> Made {
        let repo = repository(top).unwrap();
        create(&repo, &path_for(store, &repo, id)).unwrap()
    }

    /// Review 2 #5/#6: the worktree goes in Ember's store, detached at
    /// HEAD; nothing is written into the user's checkout, ignored or not.
    #[test]
    fn a_worktree_is_made_in_embers_store_detached_and_summarized() {
        let (_temp, top) = repo();
        let (_s, store) = store();
        let repo = repository(&top).unwrap();
        let path = path_for(&store, &repo, "run-7");
        assert!(path.starts_with(store.join(WORKTREES_DIR)));
        let made = create(&repo, &path).unwrap();
        assert_eq!(made.path, path);
        assert_eq!(made.base, git_out(&top, &["rev-parse", "HEAD"]).trim());
        assert!(top.join(".git/worktrees").join(&made.admin).is_dir());
        assert_eq!(
            std::fs::read_to_string(path.join("tracked.txt")).unwrap(),
            "one\n"
        );
        assert!(!top.join(".noa").exists());
        assert!(git_out(&top, &["status", "--porcelain", "--ignored"]).is_empty());
        assert_eq!(git_out(&top, &["branch", "--list"]).lines().count(), 1);

        assert_eq!(summarize(&made), ChangeSummary::default());
        std::fs::write(path.join("tracked.txt"), "one\ntwo\n").unwrap();
        std::fs::write(path.join("new.txt"), "new").unwrap();
        let summary = summarize(&made);
        assert!(summary.stat.contains("tracked.txt"), "{summary:?}");
        assert!(summary.stat.contains("1 file changed"), "{summary:?}");
        assert_eq!(summary.untracked, 1);
        assert!(!summary.head_moved);
        assert!(summary.headline().contains("未追跡 1 件"));
        // The path is never reused.
        assert!(create(&repo, &path).unwrap_err().contains("既にあります"));
    }

    #[test]
    fn non_git_filtered_and_commitless_projects_are_refused_before_any_write() {
        let plain = tempfile::tempdir().unwrap();
        assert!(
            repository(plain.path())
                .unwrap_err()
                .contains("Git リポジトリではありません")
        );

        let (_temp, top) = repo();
        git_in(&top, &["config", "filter.side.clean", "cat"]);
        assert!(repository(&top).unwrap_err().contains("filter.side.clean"));

        // Review 2 #6: no commit is found before anything is written.
        let empty = tempfile::tempdir().unwrap();
        let empty = empty.path().canonicalize().unwrap();
        git_in(&empty, &["init", "-q", "--template="]);
        let (_s, store) = store();
        let repo = repository(&empty).unwrap();
        let error = create(&repo, &path_for(&store, &repo, "run-1")).unwrap_err();
        assert!(error.contains("コミットがない"), "{error}");
        assert!(!store.join(WORKTREES_DIR).exists());
        assert_eq!(
            std::fs::read_dir(&empty).unwrap().count(),
            1,
            "only .git: nothing was written into the checkout"
        );
    }

    #[test]
    fn a_promisor_worktree_is_refused_before_fetching_or_creating_files() {
        let (_temp, top) = repo();
        let (_s, store) = store();
        let repo = repository(&top).unwrap();
        let marker = promisor_remote(&top, &store);
        let blob = git_out(&top, &["rev-parse", "HEAD:tracked.txt"]);
        let blob = blob.trim();
        let missing = top.join(".git/objects").join(&blob[..2]).join(&blob[2..]);
        std::fs::remove_file(&missing).unwrap();
        let target = path_for(&store, &repo, "run-1");

        let result = create(&repo, &target);
        assert!(
            !marker.exists(),
            "worktree creation must not run a remote helper"
        );
        assert!(
            result
                .unwrap_err()
                .contains("partial clone または promisor")
        );
        assert!(!target.exists());
        assert!(!store.join(WORKTREES_DIR).exists());
        assert!(!missing.exists());
        assert_eq!(git_out(&top, &["worktree", "list"]).lines().count(), 1);

        // Prove that this exact checkout would fetch without the refusal.
        let output = guard::run_git(
            &top,
            &[
                "worktree",
                "add",
                "--detach",
                "--",
                target.to_str().unwrap(),
                "HEAD",
            ],
            ADD_TIMEOUT,
        )
        .unwrap();
        assert_eq!(output.code, Some(0), "{}", output.stderr);
        assert!(marker.exists());
        assert!(target.join("tracked.txt").is_file());
    }

    #[test]
    fn a_promisor_setting_blocks_summary_and_removal_without_fetching() {
        let (_temp, top) = repo();
        let (_s, store) = store();
        let repo = repository(&top).unwrap();
        let made = made(&top, &store, "run-1");
        let marker = promisor_remote(&top, &store);
        let summary = summarize(&made);
        let removal = remove(&made.path, &made.base, &repo);

        assert!(
            !marker.exists(),
            "summary and removal must not run a remote helper"
        );
        assert!(
            summary
                .error
                .unwrap()
                .contains("partial clone または promisor")
        );
        assert!(
            removal
                .unwrap_err()
                .contains("partial clone または promisor")
        );
        assert!(made.path.join("tracked.txt").is_file());
        assert!(registered(&top, &made.path).unwrap().is_some());
    }

    #[test]
    fn a_conditional_promisor_is_refused_before_the_new_worktree_checks_out() {
        let (_temp, top) = repo();
        let (_s, store) = store();
        let repo = repository(&top).unwrap();
        let marker = promisor_remote(&top, &store);
        let included = store.join("worktree-only.conf");
        for key in [
            "remote.origin.url",
            "remote.origin.promisor",
            "remote.origin.uploadpack",
        ] {
            let value = git_out(&top, &["config", "--get", key]);
            git_in(
                &top,
                &[
                    "config",
                    "--file",
                    included.to_str().unwrap(),
                    key,
                    value.trim_end(),
                ],
            );
        }
        git_in(&top, &["config", "--remove-section", "remote.origin"]);
        git_in(
            &top,
            &[
                "config",
                &format!("includeIf.gitdir:{}/worktrees/.path", repo.common_dir),
                included.to_str().unwrap(),
            ],
        );
        // The source's effective config is safe; only the new worktree's
        // administration directory activates the promisor remote.
        repository(&top).unwrap();
        let blob = git_out(&top, &["rev-parse", "HEAD:tracked.txt"]);
        let blob = blob.trim();
        let missing = top.join(".git/objects").join(&blob[..2]).join(&blob[2..]);
        std::fs::remove_file(&missing).unwrap();
        let target = path_for(&store, &repo, "run-conditional");

        let result = create(&repo, &target);
        assert!(
            !marker.exists(),
            "conditional config must not start a remote helper during checkout"
        );
        let error = result.unwrap_err();
        assert!(error.contains("partial clone または promisor"));
        assert!(error.contains(target.to_str().unwrap()));
        assert!(error.contains("登録を自動削除していません"));
        assert!(error.contains("ファイルは展開していません"));
        assert!(error.contains("エージェントは開始していません"));
        assert_eq!(std::fs::read_dir(&target).unwrap().count(), 1);
        assert!(target.join(".git").is_file());
        assert!(!target.join("tracked.txt").exists());
        assert!(!missing.exists());
        assert_eq!(
            std::fs::read_dir(top.join(".git/objects/pack"))
                .unwrap()
                .count(),
            0
        );
        assert!(registered(&top, &target).unwrap().is_some());
    }

    #[test]
    fn a_conditional_filter_is_refused_before_the_new_worktree_checks_out() {
        let (_temp, top) = repo();
        std::fs::write(top.join(".gitattributes"), "*.txt filter=side\n").unwrap();
        git_in(&top, &["add", ".gitattributes"]);
        git_in(&top, &["commit", "-q", "-m", "attributes"]);
        let (_s, store) = store();
        let repo = repository(&top).unwrap();
        let included = store.join("worktree-only.conf");
        let marker = store.join("filter-ran");
        let command = format!(
            "touch '{}'; cat",
            marker.to_str().unwrap().replace('\'', "'\\''")
        );
        git_in(
            &top,
            &[
                "config",
                "--file",
                included.to_str().unwrap(),
                "filter.side.smudge",
                &command,
            ],
        );
        git_in(
            &top,
            &[
                "config",
                &format!("includeIf.gitdir:{}/worktrees/.path", repo.common_dir),
                included.to_str().unwrap(),
            ],
        );
        repository(&top).unwrap();
        let target = path_for(&store, &repo, "run-conditional");

        let result = create(&repo, &target);
        assert!(
            !marker.exists(),
            "conditional config must not start a filter during checkout"
        );
        let error = result.unwrap_err();
        assert!(error.contains("filter.side.smudge"));
        assert!(error.contains("ファイルは展開していません"));
        assert_eq!(std::fs::read_dir(&target).unwrap().count(), 1);
        assert!(target.join(".git").is_file());
        assert!(!target.join("tracked.txt").exists());
        assert!(registered(&top, &target).unwrap().is_some());
    }

    #[test]
    fn initial_checkout_keeps_files_created_after_registration() {
        let (_temp, top) = repo();
        let (_s, store) = store();
        let repo = repository(&top).unwrap();
        let target = path_for(&store, &repo, "run-1");
        let base = git_out(&top, &["rev-parse", "HEAD"]);
        let base = base.trim();
        git_in(
            &top,
            &[
                "worktree",
                "add",
                "--detach",
                "--no-checkout",
                "--",
                target.to_str().unwrap(),
                base,
            ],
        );
        std::fs::write(target.join("tracked.txt"), "another writer's work\n").unwrap();
        assert!(checkout(&target, base).is_err());
        assert_eq!(
            std::fs::read_to_string(target.join("tracked.txt")).unwrap(),
            "another writer's work\n"
        );
        assert!(registered(&top, &target).unwrap().is_some());
        assert_eq!(git_out(&target, &["rev-parse", "HEAD"]).trim(), base);
    }

    /// Review 2 #5: a link in the worktree's parent is never followed.
    #[test]
    fn a_link_in_the_parent_is_refused_and_nothing_lands_elsewhere() {
        let (_temp, top) = repo();
        let (_s, store) = store();
        let elsewhere = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), store.join(WORKTREES_DIR)).unwrap();
        let repo = repository(&top).unwrap();
        assert!(create(&repo, &path_for(&store, &repo, "run-1")).is_err());
        assert_eq!(std::fs::read_dir(elsewhere.path()).unwrap().count(), 0);
        assert_eq!(git_out(&top, &["worktree", "list"]).lines().count(), 1);
    }

    /// Review 2 #4: exactly one newline separates git's output, so a
    /// repository whose name ends in a newline is not taken for a sibling
    /// without it.
    #[test]
    fn a_repository_whose_name_ends_in_a_newline_is_not_confused() {
        let parent = tempfile::tempdir().unwrap();
        let parent = parent.path().canonicalize().unwrap();
        let with = parent.join("repo\n");
        let without = parent.join("repo");
        std::fs::create_dir(&with).unwrap();
        std::fs::create_dir(&without).unwrap();
        git_in(&with, &["init", "-q", "--template="]);
        let id = identify(&with).unwrap();
        assert_eq!(Path::new(&id.top), with);
        assert_eq!(id.subdir, "");
        assert!(identify(&without).is_err());
    }

    #[test]
    fn a_subdirectory_is_recorded_relative_to_the_top() {
        let (_temp, top) = repo();
        std::fs::create_dir_all(top.join("packages/a")).unwrap();
        let id = identify(&top.join("packages/a")).unwrap();
        assert_eq!(Path::new(&id.top), top);
        assert_eq!(id.subdir, "packages/a");
        assert_eq!(Path::new(&id.common_dir), top.join(".git"));
    }

    /// A directory in the user's checkout that HEAD records as a link to
    /// elsewhere is a link in the worktree: the scope's directory there is
    /// refused, whether the link is the directory or one on its way, while
    /// a link that stays inside the worktree resolves to its target.
    #[test]
    fn a_scope_directory_through_a_committed_link_out_of_the_worktree_is_refused() {
        let (_temp, top) = repo();
        let elsewhere = tempfile::tempdir().unwrap();
        std::fs::create_dir(elsewhere.path().join("deep")).unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), top.join("sub")).unwrap();
        std::fs::create_dir(top.join("real")).unwrap();
        std::fs::write(top.join("real/file.txt"), "x").unwrap();
        std::os::unix::fs::symlink("real", top.join("inner")).unwrap();
        git_in(&top, &["add", "sub", "real", "inner"]);
        git_in(&top, &["commit", "-q", "-m", "links"]);
        // The user's checkout has real directories where HEAD has links.
        for name in ["sub", "inner"] {
            std::fs::remove_file(top.join(name)).unwrap();
            std::fs::create_dir_all(top.join(name).join("deep")).unwrap();
        }
        let (_s, store) = store();
        let made = made(&top, &store, "run-1");
        assert!(made.path.join("sub").is_dir(), "the link is followed");
        for subdir in ["sub", "sub/deep", "./sub"] {
            let error = scope_dir(&made.path, subdir).unwrap_err();
            assert!(error.contains("シンボリックリンク"), "{subdir}: {error}");
        }
        assert_eq!(scope_dir(&made.path, "").unwrap(), made.path);
        assert_eq!(
            scope_dir(&made.path, "real").unwrap(),
            made.path.join("real")
        );
        assert_eq!(
            scope_dir(&made.path, "inner").unwrap(),
            made.path.join("real")
        );
        assert!(
            scope_dir(&made.path, "missing")
                .unwrap_err()
                .contains("HEAD のコミットにない")
        );
        assert!(
            scope_dir(&made.path, "../x")
                .unwrap_err()
                .contains("シンボリックリンク")
        );
    }

    /// Review 2 #8: the summary compares with the base commit, so a commit
    /// the agent made is counted and its files still show.
    #[test]
    fn a_commit_in_the_worktree_is_counted_against_the_base() {
        let (_temp, top) = repo();
        let (_s, store) = store();
        let made = made(&top, &store, "run-1");
        std::fs::write(made.path.join("tracked.txt"), "committed\n").unwrap();
        git_in(&made.path, &["commit", "-q", "-am", "agent"]);
        let summary = summarize(&made);
        assert!(summary.head_moved, "{summary:?}");
        assert_eq!(summary.commits, 1);
        assert!(summary.stat.contains("tracked.txt"), "{summary:?}");
        assert!(summary.headline().contains("コミット 1 件"), "{summary:?}");
    }

    /// Review 2 #2: a filter (or any config change) added during the turn
    /// is found before the summary or the removal runs git over the files.
    #[test]
    fn a_filter_added_during_the_turn_never_runs() {
        let (_temp, top) = repo();
        let (_s, store) = store();
        let repo = repository(&top).unwrap();
        let made = made(&top, &store, "run-1");
        let marker = store.join("filter-ran");
        std::fs::write(made.path.join(".gitattributes"), "*.txt filter=side\n").unwrap();
        std::fs::write(made.path.join("tracked.txt"), "dirty").unwrap();
        git_in(
            &top,
            &[
                "config",
                "filter.side.clean",
                &format!("touch '{}'; cat", marker.display()),
            ],
        );
        let summary = summarize(&made);
        assert!(summary.error.is_some(), "{summary:?}");
        let error = remove(&made.path, &made.base, &repo).unwrap_err();
        assert!(error.contains("filter.side.clean"), "{error}");
        assert!(!marker.exists(), "the filter must not run");
        assert!(made.path.exists());

        // Any other config change stops the summary too.
        git_in(&top, &["config", "--unset", "filter.side.clean"]);
        git_in(&top, &["config", "core.pager", "less"]);
        assert!(summarize(&made).error.unwrap().contains("設定が変わった"));
    }

    /// The guard compares the user's checkout: making a worktree in Ember's
    /// store and editing in it leave it clean; an edit in the checkout does
    /// not.
    #[test]
    fn the_guard_ignores_embers_worktree_but_not_the_checkout() {
        let (_temp, top) = repo();
        let (_s, store) = store();
        std::fs::write(top.join("dirty.txt"), "user's own work").unwrap();
        let before = guard::Snapshot::take(&top).unwrap();
        let made = made(&top, &store, "run-1");
        std::fs::write(made.path.join("tracked.txt"), "agent edit").unwrap();
        std::fs::write(made.path.join("agent-new.txt"), "agent file").unwrap();
        let diff = before.diff().unwrap();
        assert!(diff.clean(), "{diff:?}");
        std::fs::write(top.join("tracked.txt"), "outside the worktree").unwrap();
        let diff = before.diff().unwrap();
        assert_eq!(diff.paths, ["tracked.txt"]);
        assert!(diff.change_message(Some(5)).contains("worktree の外"));
    }

    #[test]
    fn owned_worktree_verification_rejects_a_different_repository() {
        let (_first, top) = repo();
        let (_second, other_top) = repo();
        let (_s, store) = store();
        let repo = repository(&top).unwrap();
        let owned = made(&top, &store, "run-1");
        let other = made(&other_top, &store, "run-2");
        verify_owned(&owned.path, &repo).unwrap();

        std::fs::copy(other.path.join(".git"), owned.path.join(".git")).unwrap();
        // Registration in the original repository and the checkout path
        // survive, even though Git now uses the other repository's index/HEAD.
        assert!(registered(&top, &owned.path).unwrap().is_some());
        let current = identify(&owned.path).unwrap();
        assert_eq!(Path::new(&current.top), owned.path);
        assert_ne!(current.common_dir, repo.common_dir);
        assert!(verify_owned(&owned.path, &repo).is_err());
        assert!(owned.path.join("tracked.txt").is_file());
        assert!(other.path.join("tracked.txt").is_file());
    }

    #[test]
    fn owned_worktree_verification_rejects_a_sibling_registration() {
        let (_temp, top) = repo();
        let (_s, store) = store();
        let repo = repository(&top).unwrap();
        let owned = made(&top, &store, "run-1");
        let sibling = made(&top, &store, "run-2");
        verify_owned(&owned.path, &repo).unwrap();

        std::fs::copy(sibling.path.join(".git"), owned.path.join(".git")).unwrap();
        assert!(registered(&top, &owned.path).unwrap().is_some());
        let current = identify(&owned.path).unwrap();
        assert_eq!(Path::new(&current.top), owned.path);
        assert_eq!(current.common_dir, repo.common_dir);
        assert!(verify_owned(&owned.path, &repo).is_err());
        assert!(owned.path.join("tracked.txt").is_file());
        assert!(sibling.path.join("tracked.txt").is_file());
    }

    #[test]
    fn owned_worktree_verification_accepts_a_linked_source_checkout() {
        let (_temp, top) = repo();
        let (_s, store) = store();
        let source = made(&top, &store, "run-source");
        let repo = repository(&source.path).unwrap();
        let owned = create(&repo, &path_for(&store, &repo, "run-next")).unwrap();
        verify_owned(&owned.path, &repo).unwrap();
    }

    /// Removal is plain, needs git's registration and an unmoved HEAD, and
    /// keeps anything git or those checks refuse.
    #[test]
    fn removal_is_plain_and_keeps_dirty_moved_or_unregistered_worktrees() {
        let (_temp, top) = repo();
        let (_s, store) = store();
        let repo = repository(&top).unwrap();
        let clean = made(&top, &store, "run-1");
        remove(&clean.path, &clean.base, &repo).unwrap();
        assert!(!clean.path.exists());
        // Already gone counts as removed.
        remove(&clean.path, &clean.base, &repo).unwrap();

        let dirty = made(&top, &store, "run-2");
        std::fs::write(dirty.path.join("tracked.txt"), "edited").unwrap();
        let error = remove(&dirty.path, &dirty.base, &repo).unwrap_err();
        assert!(error.contains("拒否"), "{error}");
        assert_eq!(
            std::fs::read_to_string(dirty.path.join("tracked.txt")).unwrap(),
            "edited"
        );

        // Review 2 #8: a clean worktree whose HEAD moved holds commits.
        let moved = made(&top, &store, "run-3");
        std::fs::write(moved.path.join("tracked.txt"), "committed").unwrap();
        git_in(&moved.path, &["commit", "-q", "-am", "agent"]);
        let error = remove(&moved.path, &moved.base, &repo).unwrap_err();
        assert!(error.contains("HEAD"), "{error}");
        assert!(moved.path.join("tracked.txt").exists());

        // Review 2 #3: a directory git does not register is never removed.
        let stranger = path_for(&store, &repo, "run-4");
        std::fs::create_dir_all(&stranger).unwrap();
        std::fs::write(stranger.join("keep.txt"), "someone's").unwrap();
        let error = remove(&stranger, &moved.base, &repo).unwrap_err();
        assert!(error.contains("登録"), "{error}");
        assert!(stranger.join("keep.txt").exists());
        assert!(verify_owned(&stranger, &repo).is_err());
        verify_owned(&dirty.path, &repo).unwrap();
    }

    #[test]
    fn hidden_index_entries_block_worktree_creation() {
        for flag in ["--assume-unchanged", "--skip-worktree"] {
            let (_temp, top) = repo();
            let (_s, store) = store();
            let repository = repository(&top).unwrap();
            git_in(&top, &["update-index", flag, "tracked.txt"]);
            let path = path_for(&store, &repository, "blocked");
            assert!(create(&repository, &path).is_err());
            assert!(!path.exists());
        }
    }

    #[test]
    fn hidden_index_entries_block_change_summaries() {
        for flag in ["--assume-unchanged", "--skip-worktree"] {
            let (_temp, top) = repo();
            let (_s, store) = store();
            let made = made(&top, &store, "run-1");
            git_in(&made.path, &["update-index", flag, "tracked.txt"]);
            std::fs::write(made.path.join("tracked.txt"), "hidden edit").unwrap();
            assert!(
                summarize(&made).error.is_some(),
                "{flag} hid a change summary"
            );
        }
    }

    #[test]
    fn removal_keeps_worktrees_with_hidden_index_changes() {
        for flag in ["--assume-unchanged", "--skip-worktree"] {
            let (_temp, top) = repo();
            let (_s, store) = store();
            let repository = repository(&top).unwrap();
            let made = made(&top, &store, "run-1");
            git_in(&made.path, &["update-index", flag, "tracked.txt"]);
            std::fs::write(made.path.join("tracked.txt"), "hidden edit").unwrap();
            let index_path = top.join(".git/worktrees").join(&made.admin).join("index");
            let index = std::fs::read(&index_path).unwrap();
            assert!(
                remove(&made.path, &made.base, &repository).is_err(),
                "{flag} allowed an edited worktree to be deleted"
            );
            assert_eq!(
                std::fs::read_to_string(made.path.join("tracked.txt")).unwrap(),
                "hidden edit"
            );
            assert_eq!(std::fs::read(&index_path).unwrap(), index);
        }
    }
}
