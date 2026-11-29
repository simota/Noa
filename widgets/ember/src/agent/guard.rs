//! Defense in depth for read-only turns: the project's state is recorded
//! before a T0/T1 turn and compared after it. codex has no read-only mode a
//! user's `.rules` cannot escape (memo "Probe results"), so a turn that
//! changed the project is never committed as a success. The check runs for
//! every agent.
//!
//! A Git project is compared by `HEAD`, `git status --porcelain=v2 -z
//! --untracked-files=all` and a content hash of every dirty or untracked
//! file. Any other directory is compared by a bounded listing of path, size
//! and modification time (the human's decision). Whatever could not be
//! compared in full (a bound, a read error, a special file, a file swapped
//! during the check) makes the comparison incomplete, which is never a
//! success.
//!
//! The check itself must not run project code or write to the repository:
//! git runs without system or global config, hooks, fsmonitor or optional
//! locks, and a repository whose own config defines a filter (clean/smudge
//! or a long-running process, which `git status` may start to compare a
//! dirty file) or that has submodules (whose own config `git status` would
//! read) is refused before any pane opens.

use std::collections::BTreeMap;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

/// How much one check may cover; past a bound the check is incomplete.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Entries a non-Git listing records.
    pub listing: usize,
    /// Dirty or untracked files whose contents are hashed.
    pub files: usize,
    /// Bytes hashed in all.
    pub bytes: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            listing: 20_000,
            files: 20_000,
            bytes: 1024 * 1024 * 1024,
        }
    }
}

/// How much `git status` output is read.
const MAX_STATUS_BYTES: usize = 8 * 1024 * 1024;
const GIT_TIMEOUT: Duration = Duration::from_secs(20);
/// Paths named in an error message.
const NAMED: usize = 12;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Kind {
    Git {
        top: PathBuf,
        head: Option<String>,
        /// Path → its status record.
        status: BTreeMap<String, String>,
        /// Path → content fingerprint.
        hashes: BTreeMap<String, String>,
    },
    Listing {
        root: PathBuf,
        /// Path → (type, size, mtime in ns).
        files: BTreeMap<String, (char, u64, i128)>,
    },
}

/// The project's state at one moment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    kind: Kind,
    limits: Limits,
    /// Why this snapshot does not cover everything.
    pub incomplete: Vec<String>,
}

/// What changed between two snapshots.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Diff {
    pub paths: Vec<String>,
    /// Why the comparison does not cover everything.
    pub incomplete: Vec<String>,
}

impl Snapshot {
    pub fn take(root: &Path) -> Result<Self, String> {
        Self::take_with(root, Limits::default())
    }

    pub fn take_with(root: &Path, limits: Limits) -> Result<Self, String> {
        if !root.is_dir() {
            return Err(format!("プロジェクト {} を確認できません", root.display()));
        }
        match git(root, &["rev-parse", "--show-toplevel"]) {
            Ok(top) => {
                let top = PathBuf::from(String::from_utf8_lossy(&top).trim_end_matches('\n'));
                refuse_unsafe_repository(&top)?;
                git_snapshot(&top, limits)
            }
            Err(GitError::NotARepository) => Ok(listing(root, limits)),
            Err(GitError::Failed(why)) => Err(why),
        }
    }

    /// Takes the state again and names what differs.
    pub fn diff(&self) -> Result<Diff, String> {
        let now = match &self.kind {
            Kind::Git { top, .. } => git_snapshot(top, self.limits)?,
            Kind::Listing { root, .. } => listing(root, self.limits),
        };
        Ok(compare(self, &now))
    }
}

impl Diff {
    pub fn clean(&self) -> bool {
        self.paths.is_empty() && self.incomplete.is_empty()
    }

    /// The 要確認 message for a turn whose project changed or could not be
    /// compared in full.
    pub fn message(&self, pane: Option<u64>) -> String {
        let pane = pane.map(|p| format!("ペイン {p} の")).unwrap_or_default();
        let incomplete = if self.incomplete.is_empty() {
            String::new()
        } else {
            format!(
                "完全には比較できませんでした（{}）。",
                self.incomplete.join("、")
            )
        };
        if self.paths.is_empty() {
            return format!(
                "要確認: {pane}読み取り専用の実行の前後で、プロジェクトの状態を{incomplete}変更がなかったことを確認できないため、返答は保存していません"
            );
        }
        let mut named: Vec<&str> = self.paths.iter().take(NAMED).map(String::as_str).collect();
        let more = self.paths.len().saturating_sub(NAMED);
        let rest = if more > 0 {
            named.push("…");
            format!("（ほか {more} 件）")
        } else {
            String::new()
        };
        format!(
            "要確認: {pane}読み取り専用の実行中にプロジェクトが変わりました: {}{rest}。{incomplete}エージェント以外（ご自身の編集など）による変更の可能性もあります。差分を確認してください。返答は保存していません",
            named.join(", ")
        )
    }
}

fn compare(before: &Snapshot, after: &Snapshot) -> Diff {
    let mut incomplete = before.incomplete.clone();
    for why in &after.incomplete {
        if !incomplete.contains(why) {
            incomplete.push(why.clone());
        }
    }
    let mut paths: Vec<String> = Vec::new();
    let mut changed = |a: &BTreeMap<String, String>, b: &BTreeMap<String, String>| {
        for key in a.keys().chain(b.keys()) {
            if a.get(key) != b.get(key) && !paths.contains(key) {
                paths.push(key.clone());
            }
        }
    };
    match (&before.kind, &after.kind) {
        (
            Kind::Git {
                head: h1,
                status: s1,
                hashes: c1,
                ..
            },
            Kind::Git {
                head: h2,
                status: s2,
                hashes: c2,
                ..
            },
        ) => {
            changed(s1, s2);
            changed(c1, c2);
            paths.sort();
            if h1 != h2 {
                paths.insert(0, "HEAD".into());
            }
        }
        (Kind::Listing { files: f1, .. }, Kind::Listing { files: f2, .. }) => {
            paths = f1
                .keys()
                .chain(f2.keys())
                .filter(|k| f1.get(*k) != f2.get(*k))
                .cloned()
                .collect();
            paths.sort();
            paths.dedup();
        }
        // A directory that became (or stopped being) a repository.
        _ => paths.push(".git".into()),
    }
    Diff { paths, incomplete }
}

enum GitError {
    NotARepository,
    Failed(String),
}

/// Runs git bounded in time and output, reading only the repository's own
/// config (no system or global config, no `GIT_*` from the caller), with
/// hooks and fsmonitor off and no optional locks, so `git status` never
/// rewrites the index.
fn git(dir: &Path, args: &[&str]) -> Result<Vec<u8>, GitError> {
    let mut command = Command::new("git");
    command
        .args([
            "--no-optional-locks",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-C",
        ])
        .arg(dir)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, _) in std::env::vars_os() {
        if key.as_encoded_bytes().starts_with(b"GIT_") {
            command.env_remove(key);
        }
    }
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0");
    let mut child = command
        .spawn()
        .map_err(|e| GitError::Failed(format!("git を起動できません: {e}")))?;
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    let out = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        (&mut stdout)
            .take(MAX_STATUS_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map(|_| bytes)
    });
    let err = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = (&mut stderr).take(4096).read_to_end(&mut bytes);
        bytes
    });
    let deadline = Instant::now() + GIT_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(GitError::Failed(
                    "要確認: プロジェクトの Git 状態を時間内に確認できませんでした".into(),
                ));
            }
        }
    };
    let bytes = out
        .join()
        .ok()
        .and_then(Result::ok)
        .ok_or_else(|| GitError::Failed("git の出力を読めません".into()))?;
    let stderr = err.join().unwrap_or_default();
    if !status.success() {
        let stderr = String::from_utf8_lossy(&stderr);
        if stderr.contains("not a git repository") {
            return Err(GitError::NotARepository);
        }
        // `git config --get-regexp` with no match.
        if args.first() == Some(&"config") && status.code() == Some(1) {
            return Ok(Vec::new());
        }
        return Err(GitError::Failed(format!(
            "プロジェクトの Git 状態を確認できません（{}）",
            stderr.lines().next().unwrap_or("git が失敗しました")
        )));
    }
    if bytes.len() > MAX_STATUS_BYTES {
        return Err(GitError::Failed(
            "要確認: プロジェクトの変更が多すぎて Git 状態を記録できません".into(),
        ));
    }
    Ok(bytes)
}

fn failed(error: GitError) -> String {
    match error {
        GitError::NotARepository => "プロジェクトが Git リポジトリではなくなりました".to_owned(),
        GitError::Failed(why) => why,
    }
}

/// A repository whose check could start project code, or could not cover
/// it, is refused before the turn.
fn refuse_unsafe_repository(top: &Path) -> Result<(), String> {
    let filters =
        git(top, &["config", "--includes", "--get-regexp", r"^filter\."]).map_err(failed)?;
    let filters = String::from_utf8_lossy(&filters);
    if let Some(first) = filters.lines().next() {
        let name = first.split_whitespace().next().unwrap_or(first);
        return Err(format!(
            "このリポジトリには Git のフィルター（{name}）が設定されています。変更の検査がフィルターのプログラムを起動しうるため、読み取り専用の依頼を送っていません。フィルターを外すか、Git 管理外のフォルダーで依頼してください"
        ));
    }
    if std::fs::symlink_metadata(top.join(".gitmodules")).is_ok() {
        return Err(
            "このリポジトリにはサブモジュールがあり、変更を完全には検査できないため、読み取り専用の依頼を送っていません"
                .into(),
        );
    }
    Ok(())
}

fn git_snapshot(top: &Path, limits: Limits) -> Result<Snapshot, String> {
    // An unborn branch has no HEAD.
    let head = git(top, &["rev-parse", "--verify", "-q", "HEAD"])
        .ok()
        .map(|b| String::from_utf8_lossy(&b).trim().to_owned());
    let raw = git(
        top,
        &[
            "status",
            "--porcelain=v2",
            "-z",
            "--untracked-files=all",
            "--ignore-submodules=all",
        ],
    )
    .map_err(failed)?;
    let status = parse_status(&raw);
    let mut hashes = BTreeMap::new();
    let mut incomplete = Vec::new();
    let mut budget = limits.bytes;
    for (i, path) in status.keys().enumerate() {
        if i >= limits.files {
            incomplete.push(format!("変更ファイルが {} 件を超えています", limits.files));
            break;
        }
        match fingerprint(&top.join(path), &mut budget) {
            Ok(print) => {
                hashes.insert(path.clone(), print);
            }
            Err(why) => {
                incomplete.push(format!("{path}: {why}"));
                if budget == 0 {
                    break;
                }
            }
        }
    }
    Ok(Snapshot {
        kind: Kind::Git {
            top: top.to_path_buf(),
            head,
            status,
            hashes,
        },
        limits,
        incomplete,
    })
}

/// Path → record, from `git status --porcelain=v2 -z`. A rename's record
/// carries its original path too.
fn parse_status(raw: &[u8]) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let mut fields = raw
        .split(|b| *b == 0)
        .filter(|f| !f.is_empty())
        .map(|f| String::from_utf8_lossy(f).into_owned());
    while let Some(record) = fields.next() {
        // Fields before the path: `1` has 8, `2` has 9, `u` has 10.
        let before_path = match record.as_bytes().first() {
            Some(b'1') => 8,
            Some(b'2') => 9,
            Some(b'u') => 10,
            Some(b'?' | b'!') => 1,
            _ => continue,
        };
        let Some(path) = record.splitn(before_path + 1, ' ').nth(before_path) else {
            continue;
        };
        let path = path.to_owned();
        let mut value = record.clone();
        if record.starts_with('2')
            && let Some(original) = fields.next()
        {
            value.push('\0');
            value.push_str(&original);
            map.entry(original)
                .or_insert_with(|| format!("renamed to {path}"));
        }
        map.insert(path, value);
    }
    map
}

/// The content hash of a regular file, read without following a link or
/// blocking on a FIFO, or what makes it uncomparable.
fn fingerprint(path: &Path, budget: &mut u64) -> Result<String, String> {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return Ok("missing".into());
    };
    let kind = meta.file_type();
    if kind.is_symlink() {
        return std::fs::read_link(path)
            .map(|t| format!("link:{}", t.display()))
            .map_err(|_| "リンク先を読めません".into());
    }
    if kind.is_dir() {
        return Ok("dir".into());
    }
    if !kind.is_file() {
        return Err("通常ファイルではありません".into());
    }
    if meta.len() > *budget {
        *budget = 0;
        return Err("検査する容量の上限を超えています".into());
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)
        .map_err(|_| "読めません".to_string())?;
    let opened = file.metadata().map_err(|_| "読めません".to_string())?;
    if !opened.is_file() || opened.dev() != meta.dev() || opened.ino() != meta.ino() {
        return Err("検査中に置き換えられました".into());
    }
    let mut hasher = Sha256::new();
    let read = std::io::copy(&mut (&file).take(*budget + 1), &mut hasher)
        .map_err(|_| "読めません".to_string())?;
    if read > *budget {
        *budget = 0;
        return Err("検査する容量の上限を超えています".into());
    }
    *budget -= read;
    Ok(format!("{:x}", hasher.finalize()))
}

fn mtime(meta: &std::fs::Metadata) -> i128 {
    meta.mtime() as i128 * 1_000_000_000 + meta.mtime_nsec() as i128
}

/// A sorted, breadth-first listing that follows no symlinks and opens no
/// file, bounded at [`Limits::listing`] entries.
fn listing(root: &Path, limits: Limits) -> Snapshot {
    let mut files = BTreeMap::new();
    let mut incomplete = Vec::new();
    let mut queue = std::collections::VecDeque::from([PathBuf::new()]);
    'walk: while let Some(relative) = queue.pop_front() {
        let entries = match std::fs::read_dir(root.join(&relative)) {
            Ok(entries) => entries,
            Err(_) => {
                incomplete.push(format!("{} を読めません", relative.display()));
                continue;
            }
        };
        let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            if files.len() >= limits.listing {
                incomplete.push(format!(
                    "ファイル数が {} 件の上限を超えています",
                    limits.listing
                ));
                break 'walk;
            }
            let path = relative.join(entry.file_name());
            let Ok(meta) = entry.metadata() else {
                incomplete.push(format!("{} を読めません", path.display()));
                continue;
            };
            let kind = if meta.file_type().is_symlink() {
                'l'
            } else if meta.is_dir() {
                queue.push_back(path.clone());
                'd'
            } else if meta.is_file() {
                'f'
            } else {
                's'
            };
            let size = if kind == 'd' { 0 } else { meta.len() };
            files.insert(path.display().to_string(), (kind, size, mtime(&meta)));
        }
    }
    Snapshot {
        kind: Kind::Listing {
            root: root.to_path_buf(),
            files,
        },
        limits,
        incomplete,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git_in(dir: &Path, args: &[&str]) {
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

    fn repo() -> (tempfile::TempDir, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        git_in(&root, &["init", "-q", "--template="]);
        std::fs::write(root.join("tracked.txt"), "one").unwrap();
        git_in(&root, &["add", "tracked.txt"]);
        git_in(&root, &["commit", "-q", "-m", "init"]);
        (temp, root)
    }

    #[test]
    fn an_unchanged_repository_has_no_diff_and_the_check_writes_nothing() {
        let (_temp, root) = repo();
        std::fs::write(root.join("dirty.txt"), "already untracked").unwrap();
        let index = std::fs::read(root.join(".git/index")).unwrap();
        let before = Snapshot::take(&root).unwrap();
        assert!(before.incomplete.is_empty());
        let diff = before.diff().unwrap();
        assert!(diff.clean(), "{diff:?}");
        assert_eq!(std::fs::read(root.join(".git/index")).unwrap(), index);
    }

    #[test]
    fn edits_new_files_content_changes_and_commits_are_named() {
        let (_temp, root) = repo();
        std::fs::write(root.join("dirty.txt"), "first").unwrap();
        let before = Snapshot::take(&root).unwrap();
        std::fs::write(root.join("tracked.txt"), "two").unwrap();
        std::fs::create_dir(root.join("sub")).unwrap();
        std::fs::write(root.join("sub/new.txt"), "new").unwrap();
        // Untracked before and after: same status line, different content.
        std::fs::write(root.join("dirty.txt"), "second").unwrap();
        let diff = before.diff().unwrap();
        assert_eq!(diff.paths, ["dirty.txt", "sub/new.txt", "tracked.txt"]);

        let before = Snapshot::take(&root).unwrap();
        git_in(&root, &["add", "-A"]);
        git_in(&root, &["commit", "-q", "-m", "agent"]);
        let diff = before.diff().unwrap();
        assert_eq!(diff.paths[0], "HEAD");
        let message = diff.message(Some(104));
        assert!(message.starts_with("要確認"));
        assert!(message.contains("ペイン 104"));
        assert!(message.contains("tracked.txt"));
    }

    /// Review #3: past the file bound, the last file's content used to go
    /// unhashed and a change to it compared as clean.
    #[test]
    fn a_change_past_the_hashing_bound_is_never_clean() {
        let (_temp, root) = repo();
        for name in ["a.txt", "b.txt", "c.txt"] {
            std::fs::write(root.join(name), "x").unwrap();
        }
        let limits = Limits {
            files: 2,
            ..Limits::default()
        };
        let before = Snapshot::take_with(&root, limits).unwrap();
        assert!(!before.incomplete.is_empty());
        std::fs::write(root.join("c.txt"), "changed").unwrap();
        let diff = before.diff().unwrap();
        assert!(!diff.clean());
        assert!(diff.message(None).contains("完全には比較できません"));
        // A big file is hashed, not fingerprinted by size and mtime.
        let limits = Limits {
            bytes: 4,
            ..Limits::default()
        };
        std::fs::write(root.join("big.txt"), "0123456789").unwrap();
        assert!(
            !Snapshot::take_with(&root, limits)
                .unwrap()
                .incomplete
                .is_empty()
        );
    }

    /// Review #10: a tracked file replaced by a FIFO used to block the
    /// check on `File::open`.
    #[test]
    fn a_special_file_is_uncomparable_and_does_not_block() {
        let (_temp, root) = repo();
        std::fs::remove_file(root.join("tracked.txt")).unwrap();
        let fifo = std::ffi::CString::new(root.join("tracked.txt").display().to_string()).unwrap();
        // SAFETY: mkfifo only creates a FIFO at this NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        let started = Instant::now();
        let snapshot = Snapshot::take(&root).unwrap();
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(
            snapshot
                .incomplete
                .iter()
                .any(|w| w.contains("tracked.txt")),
            "{:?}",
            snapshot.incomplete
        );
    }

    /// Review #4: a configured filter would run project code during
    /// `git status`; the check refuses before running it.
    #[test]
    fn a_repository_with_a_filter_or_submodules_is_refused_without_running_it() {
        let (_temp, root) = repo();
        let marker = root.join("filter-ran");
        git_in(
            &root,
            &[
                "config",
                "filter.side.clean",
                &format!("touch '{}'; cat", marker.display()),
            ],
        );
        std::fs::write(root.join(".gitattributes"), "*.txt filter=side\n").unwrap();
        std::fs::write(root.join("tracked.txt"), "dirty").unwrap();
        let error = Snapshot::take(&root).unwrap_err();
        assert!(error.contains("filter.side.clean"), "{error}");
        assert!(!marker.exists(), "the filter must not run");

        let (_temp, root) = repo();
        std::fs::write(root.join(".gitmodules"), "").unwrap();
        assert!(
            Snapshot::take(&root)
                .unwrap_err()
                .contains("サブモジュール")
        );
    }

    #[test]
    fn a_plain_directory_is_compared_by_a_bounded_listing() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        std::fs::write(root.join("a.txt"), "a").unwrap();
        let before = Snapshot::take(&root).unwrap();
        assert!(before.diff().unwrap().clean());
        std::fs::write(root.join("b.txt"), "b").unwrap();
        std::fs::write(root.join("a.txt"), "longer").unwrap();
        let diff = before.diff().unwrap();
        assert_eq!(diff.paths, ["a.txt", "b.txt"]);
        assert!(Snapshot::take(&root.join("missing")).is_err());
        // Past the bound nothing is clean, and the message says why.
        let small = Limits {
            listing: 1,
            ..Limits::default()
        };
        let before = Snapshot::take_with(&root, small).unwrap();
        let diff = before.diff().unwrap();
        assert!(!diff.clean());
        assert!(
            diff.message(None).contains("上限を超えています"),
            "{}",
            diff.message(None)
        );
    }

    #[test]
    fn porcelain_records_map_to_their_paths() {
        let raw = b"1 .M N... 100644 100644 100644 abc abc a b.txt\x002 R. N... 100644 100644 100644 abc abc R100 new.txt\x00old.txt\x00? x y.txt\x00u UU N... 100644 100644 100644 100644 a b c conflict.txt\x00";
        let map = parse_status(raw);
        let keys: Vec<&str> = map.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            ["a b.txt", "conflict.txt", "new.txt", "old.txt", "x y.txt"]
        );
    }
}
