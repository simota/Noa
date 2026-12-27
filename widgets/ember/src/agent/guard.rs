//! Defense in depth for read-only turns: the project's state is recorded
//! before a T0/T1 turn and compared after it. codex has no read-only mode a
//! user's `.rules` cannot escape (memo "Probe results"), so a turn that
//! changed the project is never committed as a success. The check runs for
//! every agent.
//!
//! A Git project is compared by `HEAD`, `git status --porcelain=v2 -z
//! --untracked-files=all`, a content hash and the permission bits of every
//! dirty or untracked file, and the Git files outside the status that change
//! what a later git command does ([`git_state`]); an untracked repository in
//! it is compared the same way, with its own status. Files the repository
//! ignores are not compared, but a project its repository ignores is listed
//! as well. Any other directory is compared by a bounded listing of path, size, modification time and
//! permission bits (the human's decision). Whatever could not be
//! compared in full (a bound, a read error, a special file, a file swapped
//! during the check) makes the comparison incomplete, which is never a
//! success.
//!
//! The check itself must not run project code or write to the repository:
//! git runs without system or global config, hooks, fsmonitor or optional
//! locks, and a repository whose own config defines a filter (clean/smudge
//! or a long-running process, which `git status` may start to compare a
//! dirty file), uses a partial clone/promisor remote (whose missing objects
//! can start a remote helper and write shared Git objects), or has submodules
//! (whose own config `git status` would read) is refused before any pane opens.
//! The comparison after the turn
//! checks again before it runs `git status`: a filter, or any other change
//! to the repository's config, added during the turn is 要確認 and nothing
//! else is run (review 2 #2). The config and the local branches and tags
//! are part of the snapshot, so a turn that changed the shared Git state
//! without touching a file is not clean either.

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
        /// [`config_fingerprint`] of the repository.
        config: String,
        /// Local branch or tag → the object it names.
        refs: BTreeMap<String, String>,
        /// Path → its status record.
        status: BTreeMap<String, String>,
        /// Path → content fingerprint.
        hashes: BTreeMap<String, String>,
        /// [`git_state`]: Git files outside the status that change what a
        /// later git command does in this checkout.
        state: BTreeMap<String, String>,
        /// A project inside `top` that the repository ignores, so `git
        /// status` shows nothing in it: it is listed as well (in `hashes`).
        scope: Option<PathBuf>,
    },
    Listing {
        root: PathBuf,
        /// Path → (type, size, mtime in ns, permission bits).
        files: BTreeMap<String, (char, u64, i128, u32)>,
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
                let top = PathBuf::from(output_line(&top));
                refuse_unsafe_repository(&top)?;
                // `git status` lists nothing in a directory its repository
                // ignores, so such a project is listed as well.
                let scope = ignored(root)?.then_some(root);
                git_snapshot(&top, limits, scope, 0, &mut Budget::new(limits))
            }
            Err(GitError::NotARepository) => Ok(listing(root, limits)),
            Err(GitError::Failed(why)) => Err(why),
        }
    }

    /// Whether the project is a Git repository (not a plain listing).
    pub fn is_git(&self) -> bool {
        matches!(self.kind, Kind::Git { .. })
    }

    /// Takes the state again and names what differs. A repository whose
    /// config changed since the snapshot (a filter added, say) is reported
    /// as changed without running `git status`, which could start it.
    pub fn diff(&self) -> Result<Diff, String> {
        let now = match &self.kind {
            Kind::Git {
                top, config, scope, ..
            } => {
                refuse_unsafe_repository(top)?;
                if config_fingerprint(top)? != *config {
                    return Ok(Diff {
                        paths: vec![CONFIG_CHANGED.into()],
                        incomplete: Vec::new(),
                    });
                }
                git_snapshot(
                    top,
                    self.limits,
                    scope.as_deref(),
                    0,
                    &mut Budget::new(self.limits),
                )?
            }
            Kind::Listing { root, .. } => listing(root, self.limits),
        };
        Ok(compare(self, &now))
    }
}

impl Diff {
    pub fn clean(&self) -> bool {
        self.paths.is_empty() && self.incomplete.is_empty()
    }

    /// The 要確認 message for a read-only turn whose project changed or
    /// could not be compared in full.
    pub fn message(&self, pane: Option<u64>) -> String {
        self.describe(pane, "読み取り専用の実行")
    }

    /// The same for a T2 turn: its agent may write only in Ember's
    /// worktree, so any change to the user's own checkout is 要確認.
    pub fn change_message(&self, pane: Option<u64>) -> String {
        self.describe(pane, "変更の実行（作業用 worktree の外）")
    }

    fn describe(&self, pane: Option<u64>, during: &str) -> String {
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
                "要確認: {pane}{during}の前後で、プロジェクトの状態を{incomplete}変更がなかったことを確認できないため、返答は保存していません"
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
            "要確認: {pane}{during}中にプロジェクトが変わりました: {}{rest}。{incomplete}エージェント以外（ご自身の編集など）による変更の可能性もあります。差分を確認してください。返答は保存していません",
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
                config: g1,
                refs: r1,
                status: s1,
                hashes: c1,
                state: t1,
                ..
            },
            Kind::Git {
                head: h2,
                config: g2,
                refs: r2,
                status: s2,
                hashes: c2,
                state: t2,
                ..
            },
        ) => {
            changed(s1, s2);
            changed(c1, c2);
            paths.sort();
            let mut state: Vec<String> = Vec::new();
            for key in t1.keys().chain(t2.keys().filter(|k| !t1.contains_key(*k))) {
                if t1.get(key) != t2.get(key) {
                    state.push(key.clone());
                }
            }
            state.sort();
            paths.splice(0..0, state);
            let mut shared: Vec<String> = Vec::new();
            if h1 != h2 {
                shared.push("HEAD".into());
            }
            if g1 != g2 {
                shared.push(CONFIG_CHANGED.into());
            }
            shared.extend(
                r1.keys()
                    .chain(r2.keys().filter(|k| !r1.contains_key(*k)))
                    .filter(|k| r1.get(*k) != r2.get(*k))
                    .cloned(),
            );
            shared.append(&mut paths);
            paths = shared;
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

/// How a config change is named among the changed paths.
const CONFIG_CHANGED: &str = "Git の設定";

/// One path or name git printed on a line: exactly one trailing newline is
/// the separator, so a name that itself ends in a newline is kept whole
/// (review 2 #4).
pub(super) fn output_line(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    text.strip_suffix('\n').unwrap_or(&text).to_owned()
}

/// A fingerprint of the configuration git sees in `dir` (the repository's
/// own config and what it includes; never system or global config), so a
/// change made during a turn is found before git runs again.
pub(super) fn config_fingerprint(dir: &Path) -> Result<String, String> {
    let list = git(dir, &["config", "--list", "--includes", "-z"]).map_err(failed)?;
    Ok(crate::store::digest(&list))
}

pub(super) enum GitError {
    NotARepository,
    Failed(String),
}

/// What one bounded git run ended with.
pub(super) struct GitOutput {
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: String,
}

/// Runs git bounded in time and output, reading only the repository's own
/// config (no system or global config, no `GIT_*` from the caller), with
/// hooks and fsmonitor off and no optional locks, so `git status` never
/// rewrites the index. The T2 worktree commands run the same way.
pub(super) fn run_git(dir: &Path, args: &[&str], timeout: Duration) -> Result<GitOutput, String> {
    let mut command = git_command(dir);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|e| format!("git を起動できません: {e}"))?;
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
    let deadline = Instant::now() + timeout;
    // Git mostly answers in a few milliseconds: look often at first, then less.
    let mut pause = Duration::from_micros(500);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(pause);
                pause = (pause * 2).min(Duration::from_millis(10));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("要確認: Git の処理が時間内に終わりませんでした".into());
            }
        }
    };
    let stdout = out
        .join()
        .ok()
        .and_then(Result::ok)
        .ok_or_else(|| "git の出力を読めません".to_owned())?;
    if stdout.len() > MAX_STATUS_BYTES {
        return Err("要確認: Git の出力が多すぎて記録できません".into());
    }
    let stderr = String::from_utf8_lossy(&err.join().unwrap_or_default()).into_owned();
    Ok(GitOutput {
        code: status.code(),
        stdout,
        stderr,
    })
}

/// `git -C dir` with the guard's fixed options and environment, before the
/// command's own arguments.
fn git_command(dir: &Path) -> Command {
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
        .arg(dir);
    for (key, _) in std::env::vars_os() {
        if key.as_encoded_bytes().starts_with(b"GIT_") {
            command.env_remove(key);
        }
    }
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C");
    command
}

/// The excludes file git reads when no config names one:
/// `$XDG_CONFIG_HOME/git/ignore`, or `$HOME/.config/git/ignore` when that
/// variable is unset or empty.
fn default_excludes(
    xdg: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    match xdg.filter(|x| !x.is_empty()) {
        Some(xdg) => Some(PathBuf::from(xdg).join("git/ignore")),
        None => home
            .filter(|h| !h.is_empty())
            .map(|h| PathBuf::from(h).join(".config/git/ignore")),
    }
}

/// [`run_git`] for a command that must succeed, as the guard runs it.
pub(super) fn git(dir: &Path, args: &[&str]) -> Result<Vec<u8>, GitError> {
    let output = run_git(dir, args, GIT_TIMEOUT).map_err(|why| {
        GitError::Failed(if why.contains("時間内") {
            "要確認: プロジェクトの Git 状態を時間内に確認できませんでした".into()
        } else if why.contains("多すぎ") {
            "要確認: プロジェクトの変更が多すぎて Git 状態を記録できません".into()
        } else {
            why
        })
    })?;
    if output.code != Some(0) {
        if output.stderr.contains("not a git repository") {
            return Err(GitError::NotARepository);
        }
        // `git config --get-regexp` with no match.
        if args.first() == Some(&"config") && output.code == Some(1) {
            return Ok(Vec::new());
        }
        return Err(GitError::Failed(format!(
            "プロジェクトの Git 状態を確認できません（{}）",
            output.stderr.lines().next().unwrap_or("git が失敗しました")
        )));
    }
    Ok(output.stdout)
}

pub(super) fn failed(error: GitError) -> String {
    match error {
        GitError::NotARepository => "プロジェクトが Git リポジトリではなくなりました".to_owned(),
        GitError::Failed(why) => why,
    }
}

/// A repository whose check could start project code, or could not cover
/// it, is refused before the turn.
pub(super) fn refuse_unsafe_repository(top: &Path) -> Result<(), String> {
    let filters =
        git(top, &["config", "--includes", "--get-regexp", r"^filter\."]).map_err(failed)?;
    let filters = String::from_utf8_lossy(&filters);
    if let Some(first) = filters.lines().next() {
        let name = first.split_whitespace().next().unwrap_or(first);
        return Err(format!(
            "このリポジトリには Git のフィルター（{name}）が設定されています。変更の検査がフィルターのプログラムを起動しうるため、読み取り専用の依頼を送っていません。フィルターを外すか、Git 管理外のフォルダーで依頼してください"
        ));
    }
    // Object reads, status and worktree checkout can fetch missing objects
    // through repository-configured remote helpers. Keep this refusal shared
    // by snapshots, worktree creation/summary/removal and diff previews. Test
    // the setting's presence, including included config and dotted remote
    // names, without relying on newer Git's --no-lazy-fetch support.
    let promisor = git(
        top,
        &[
            "config",
            "--includes",
            "--name-only",
            "--get-regexp",
            r"^(extensions\.partialclone|remote\..*\.promisor)$",
        ],
    )
    .map_err(failed)?;
    if !promisor.is_empty() {
        return Err("このリポジトリには partial clone または promisor の設定があります。変更の検査がリモートの取得処理を起動し、共有 Git 領域へ書き込む可能性があるため、読み取り専用の依頼を送っていません。通常のクローンで確認してください".into());
    }
    if std::fs::symlink_metadata(top.join(".gitmodules")).is_ok() {
        return Err(
            "このリポジトリにはサブモジュールがあり、変更を完全には検査できないため、読み取り専用の依頼を送っていません"
                .into(),
        );
    }
    Ok(())
}

/// Index flags can hide modified tracked files from status and diff, and even
/// let a plain worktree remove delete them. Never clear the user's flags here.
pub(super) fn refuse_hidden_index_entries(top: &Path) -> Result<(), String> {
    let entries = git(top, &["ls-files", "--cached", "-v", "-z"]).map_err(failed)?;
    if entries.split(|b| *b == 0).any(|entry| {
        entry
            .first()
            .is_some_and(|tag| *tag == b'S' || tag.is_ascii_lowercase())
    }) {
        return Err("このリポジトリの追跡ファイルには assume-unchanged または skip-worktree が設定されています。Git が変更を報告しない可能性があるため、読み取り専用の依頼を送っていません。対象ファイルの設定と変更を確認してください".into());
    }
    Ok(())
}

/// How deep repositories nested in a project are followed, and how many.
const NESTED_DEPTH: u8 = 2;
const NESTED_REPOSITORIES: usize = 16;

/// What one snapshot may still spend, shared with the repositories nested
/// in it so the bounds hold for the whole comparison.
struct Budget {
    bytes: u64,
    files: usize,
    nested: usize,
}

impl Budget {
    fn new(limits: Limits) -> Self {
        Self {
            bytes: limits.bytes,
            files: 0,
            nested: 0,
        }
    }
}

fn git_snapshot(
    top: &Path,
    limits: Limits,
    scope: Option<&Path>,
    depth: u8,
    budget: &mut Budget,
) -> Result<Snapshot, String> {
    refuse_hidden_index_entries(top)?;
    // An unborn branch has no HEAD.
    let head = git(top, &["rev-parse", "--verify", "-q", "HEAD"])
        .ok()
        .map(|b| String::from_utf8_lossy(&b).trim().to_owned());
    let config = config_fingerprint(top)?;
    let refs = git(
        top,
        &[
            "for-each-ref",
            "--format=%(refname)%00%(objectname)",
            "refs/heads",
            "refs/tags",
        ],
    )
    .map_err(failed)?;
    let refs = String::from_utf8_lossy(&refs)
        .lines()
        .filter_map(|line| line.split_once('\0'))
        .map(|(name, object)| (name.to_owned(), object.to_owned()))
        .collect();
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
    for path in status.keys() {
        if budget.files >= limits.files {
            incomplete.push(format!("変更ファイルが {} 件を超えています", limits.files));
            break;
        }
        budget.files += 1;
        match fingerprint(&top.join(path), &mut budget.bytes) {
            // An untracked repository inside this one is a single
            // directory to `git status`: it is checked the same way, with
            // its own ignore rules.
            Ok(print) if print == "dir" && top.join(path).join(".git").exists() => {
                let base = path.trim_end_matches('/');
                budget.nested += 1;
                if depth >= NESTED_DEPTH || budget.nested > NESTED_REPOSITORIES {
                    incomplete.push(format!("{base}: 入れ子のリポジトリが多すぎるか深すぎます"));
                    continue;
                }
                let inner = top.join(base);
                hashes.insert(path.clone(), print);
                // Its status could start a filter/remote helper or read a
                // submodule's config: such a repository is not compared
                // inside, rather than refusing every turn.
                if refuse_unsafe_repository(&inner).is_err() {
                    continue;
                }
                match git_snapshot(&inner, limits, None, depth + 1, budget) {
                    Ok(snapshot) => {
                        incomplete
                            .extend(snapshot.incomplete.iter().map(|w| format!("{base}: {w}")));
                        for (key, value) in flatten(&snapshot) {
                            hashes.insert(format!("{base}/{key}"), value);
                        }
                    }
                    Err(why) => incomplete.push(format!("{base}: {why}")),
                }
            }
            Ok(print) if print == "missing" && path.contains('\u{FFFD}') => {
                incomplete.push(format!("{path}: 名前を読めません"));
            }
            Ok(print) => {
                hashes.insert(path.clone(), print);
            }
            Err(why) => {
                incomplete.push(format!("{path}: {why}"));
                if budget.bytes == 0 {
                    break;
                }
            }
        }
    }
    if let Some(scope) = scope {
        // Clones in it are listed without their `.git`, which a plain `git
        // status` there touches.
        let listed = listing_with(scope, limits, true);
        let base = scope
            .strip_prefix(top)
            .map(Path::to_path_buf)
            .unwrap_or_else(|_| scope.to_path_buf());
        incomplete.extend(listed.incomplete);
        if let Kind::Listing { files, .. } = listed.kind {
            for (name, (kind, size, mtime, mode)) in files {
                hashes.insert(
                    base.join(name).display().to_string(),
                    format!("{kind} {size} {mtime} {mode:o}"),
                );
            }
        }
    }
    let state = git_state(top, limits, &mut budget.bytes, &mut incomplete)?;
    Ok(Snapshot {
        kind: Kind::Git {
            top: top.to_path_buf(),
            head,
            config,
            refs,
            status,
            hashes,
            state,
            scope: scope.map(Path::to_path_buf),
        },
        limits,
        incomplete,
    })
}

/// A nested repository's snapshot as path → value entries, so the outer
/// comparison names what changed in it.
fn flatten(snapshot: &Snapshot) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    if let Kind::Git {
        head,
        config,
        refs,
        status,
        hashes,
        state,
        ..
    } = &snapshot.kind
    {
        // Each kind under its own leading `//`, which no relative path
        // git prints starts with, so no entry overwrites another.
        out.insert("//HEAD".into(), head.clone().unwrap_or_default());
        out.insert(format!("//{CONFIG_CHANGED}"), config.clone());
        out.extend(refs.iter().map(|(k, v)| (format!("//{k}"), v.clone())));
        out.extend(
            status
                .iter()
                .map(|(k, v)| (format!("//status/{k}"), v.clone())),
        );
        out.extend(hashes.iter().map(|(k, v)| (k.clone(), v.clone())));
        out.extend(
            state
                .iter()
                .map(|(k, v)| (format!("//state/{k}"), v.clone())),
        );
    }
    out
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
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok("missing".into()),
        Err(_) => return Err("読めません".into()),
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
    Ok(format!(
        "{:x} {:o}",
        hasher.finalize(),
        meta.mode() & 0o7777
    ))
}

fn mtime(meta: &std::fs::Metadata) -> i128 {
    meta.mtime() as i128 * 1_000_000_000 + meta.mtime_nsec() as i128
}

/// A sorted, breadth-first listing that follows no symlinks and opens no
/// file, bounded at [`Limits::listing`] entries.
fn listing(root: &Path, limits: Limits) -> Snapshot {
    listing_with(root, limits, false)
}

/// [`listing`], leaving out every `.git` when `skip_git`.
fn listing_with(root: &Path, limits: Limits, skip_git: bool) -> Snapshot {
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
        let mut entries: Vec<_> = match entries.collect::<Result<_, _>>() {
            Ok(entries) => entries,
            Err(_) => {
                incomplete.push(format!("{} を読めません", relative.display()));
                continue;
            }
        };
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            if files.len() >= limits.listing {
                incomplete.push(format!(
                    "ファイル数が {} 件の上限を超えています",
                    limits.listing
                ));
                break 'walk;
            }
            if skip_git && entry.file_name() == ".git" {
                continue;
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
            files.insert(
                path.display().to_string(),
                (kind, size, mtime(&meta), meta.mode() & 0o7777),
            );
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

/// The parts of a repository's common Git directory that every checkout
/// shares and that a T2 agent could change from its worktree without
/// touching a file the checkout guard sees (review 2 #1): the config and
/// `config.worktree`, the hooks, the refs and `packed-refs`, the worktree
/// registry and `info/`. Objects, logs and the main checkout's own `HEAD`
/// and index are not covered.
const SHARED: &[&str] = &[
    "config",
    "config.worktree",
    "hooks",
    "info",
    "packed-refs",
    "refs",
    "worktrees",
];

/// The shared Git area of a repository at one moment, recorded around a T2
/// turn: path → content fingerprint, bounded like the checkout guard and
/// incomplete past a bound or on anything it cannot read. Ember's own
/// worktree registration (`worktrees/<own>/`, which the agent's own work in
/// its worktree updates) is left out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SharedGit {
    common: PathBuf,
    own: String,
    limits: Limits,
    entries: BTreeMap<String, String>,
    /// Why this record does not cover everything.
    pub incomplete: Vec<String>,
}

impl SharedGit {
    /// Records `common` (a canonical common Git directory) leaving out the
    /// registration `worktrees/<own>`.
    pub fn take(common: &Path, own: &str) -> Self {
        Self::take_with(common, own, Limits::default())
    }

    pub fn take_with(common: &Path, own: &str, limits: Limits) -> Self {
        let (entries, incomplete) = shared_entries(common, own, limits);
        Self {
            common: common.to_path_buf(),
            own: own.to_owned(),
            limits,
            entries,
            incomplete,
        }
    }

    /// Records the area again and names what differs, as paths under the
    /// common directory's own name (`.git/config`).
    pub fn diff(&self) -> Diff {
        let (now, incomplete_now) = shared_entries(&self.common, &self.own, self.limits);
        let mut incomplete = self.incomplete.clone();
        for why in incomplete_now {
            if !incomplete.contains(&why) {
                incomplete.push(why);
            }
        }
        let name = self
            .common
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut paths: Vec<String> = self
            .entries
            .keys()
            .chain(now.keys().filter(|k| !self.entries.contains_key(*k)))
            .filter(|k| self.entries.get(*k) != now.get(*k))
            .map(|k| format!("{name}/{k}"))
            .collect();
        paths.sort();
        Diff { paths, incomplete }
    }
}

impl Diff {
    /// The 要確認 message for a T2 turn during which the repository's
    /// shared Git area changed or could not be compared in full.
    pub fn shared_message(&self) -> String {
        self.describe(None, "変更の実行（リポジトリの共有 Git 領域）")
    }
}

fn shared_entries(
    common: &Path,
    own: &str,
    limits: Limits,
) -> (BTreeMap<String, String>, Vec<String>) {
    let mut entries = BTreeMap::new();
    let mut incomplete = Vec::new();
    let mut budget = limits.bytes;
    let skip = PathBuf::from("worktrees").join(own);
    walk(
        common,
        SHARED,
        Some(&skip),
        limits,
        &mut budget,
        &mut entries,
        &mut incomplete,
    );
    (entries, incomplete)
}

/// Records `roots` under `base` (path relative to `base` → fingerprint),
/// following no symlink, leaving out `skip`, bounded like the checkout
/// guard. An absent root records nothing and shows as new if it appears.
fn walk(
    base: &Path,
    roots: &[&str],
    skip: Option<&Path>,
    limits: Limits,
    budget: &mut u64,
    entries: &mut BTreeMap<String, String>,
    incomplete: &mut Vec<String>,
) {
    let mut queue: std::collections::VecDeque<PathBuf> = roots.iter().map(PathBuf::from).collect();
    while let Some(relative) = queue.pop_front() {
        if Some(relative.as_path()) == skip {
            continue;
        }
        if entries.len() >= limits.listing {
            incomplete.push(format!(
                "Git 領域の項目が {} 件の上限を超えています",
                limits.listing
            ));
            break;
        }
        let path = base.join(&relative);
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        let key = relative.display().to_string();
        if meta.is_dir() {
            entries.insert(key.clone(), "dir".into());
            match std::fs::read_dir(&path).and_then(|c| c.collect::<Result<Vec<_>, _>>()) {
                Ok(children) => {
                    let mut children: Vec<_> = children
                        .iter()
                        .map(|e| relative.join(e.file_name()))
                        .collect();
                    children.sort();
                    queue.extend(children);
                }
                Err(_) => incomplete.push(format!("{key} を読めません")),
            }
            continue;
        }
        match fingerprint(&path, budget) {
            Ok(print) => {
                entries.insert(key, print);
            }
            Err(why) => {
                incomplete.push(format!("{key}: {why}"));
                if *budget == 0 {
                    break;
                }
            }
        }
    }
}

/// Files in the Git directories that change what a later git command does
/// in the checkout without changing `git status`: the hooks and `info/`
/// (`info/exclude` hides new files), the checkout's own `HEAD` (a branch
/// switch at the same commit), an operation left in progress (the next
/// commit becomes a merge) and the excludes file git reads. Keys are paths
/// as seen from the checkout (`.git/hooks/pre-commit`).
fn git_state(
    top: &Path,
    limits: Limits,
    budget: &mut u64,
    incomplete: &mut Vec<String>,
) -> Result<BTreeMap<String, String>, String> {
    let dir = |which: &str| -> Result<PathBuf, String> {
        let out = git(top, &["rev-parse", "--path-format=absolute", which]).map_err(failed)?;
        Ok(PathBuf::from(output_line(&out)))
    };
    let common = dir("--git-common-dir")?;
    let own = dir("--git-dir")?;
    let shown = |path: &Path| match path.strip_prefix(top) {
        Ok(relative) => relative.display().to_string(),
        Err(_) => path.display().to_string(),
    };
    let mut state = BTreeMap::new();
    for (base, roots) in [
        (&common, &["info"][..]),
        (
            &own,
            &[
                "HEAD",
                "MERGE_HEAD",
                "CHERRY_PICK_HEAD",
                "REVERT_HEAD",
                "BISECT_LOG",
                "rebase-merge",
                "rebase-apply",
                "sequencer",
            ][..],
        ),
    ] {
        let mut entries = BTreeMap::new();
        walk(base, roots, None, limits, budget, &mut entries, incomplete);
        let prefix = shown(base);
        state.extend(
            entries
                .into_iter()
                .map(|(key, print)| (format!("{prefix}/{key}"), print)),
        );
    }
    // A path set in the repository's own config (not the guard's own `-c`
    // options); relative to the top, as git reads it there.
    let configured = |key: &str| -> Result<Option<PathBuf>, String> {
        let out = git(
            top,
            &[
                "config",
                "--includes",
                "--show-scope",
                "--type=path",
                "-z",
                "--get-all",
                key,
            ],
        )
        .map_err(failed)?;
        Ok(out
            .split(|b| *b == 0)
            .collect::<Vec<_>>()
            .chunks(2)
            .filter_map(|pair| match pair {
                [scope, value] if *scope != b"command" => {
                    Some(top.join(String::from_utf8_lossy(value).as_ref()))
                }
                _ => None,
            })
            .next_back())
    };
    // The hooks git runs: `core.hooksPath` when the repository's own
    // config sets it (husky's `.husky/_`, which it ignores), else the
    // common directory's `hooks/`.
    let hooks = match configured("core.hooksPath")? {
        Some(path) => path,
        None => common.join("hooks"),
    };
    let label = shown(&hooks);
    hooks_state(&hooks, &label, limits, budget, &mut state, incomplete);
    let excludes = match configured("core.excludesFile")? {
        Some(path) => Some(path),
        None => default_excludes(
            std::env::var_os("XDG_CONFIG_HOME"),
            std::env::var_os("HOME"),
        ),
    };
    if let Some(excludes) = excludes {
        let key = format!("core.excludesFile ({})", excludes.display());
        // A link (a dotfile manager's) is compared with what it leads to,
        // which is what git reads.
        let print = fingerprint(&excludes, budget).and_then(|print| {
            if print.starts_with("link:") {
                // A link to nothing is a missing file, which git skips.
                match std::fs::canonicalize(&excludes) {
                    Ok(target) => Ok(format!("{print} {}", fingerprint(&target, budget)?)),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        Ok(format!("{print} missing"))
                    }
                    Err(_) => Err("リンク先を読めません".to_owned()),
                }
            } else {
                Ok(print)
            }
        });
        match print {
            Ok(print) => {
                state.insert(key, print);
            }
            Err(why) => incomplete.push(format!("{key}: {why}")),
        }
    }
    Ok(state)
}

/// The hooks at `path` under `label`: a directory's contents, followed
/// through a link (git runs what it leads to), or for anything else
/// (`/dev/null` turns hooks off) only what it is.
fn hooks_state(
    path: &Path,
    label: &str,
    limits: Limits,
    budget: &mut u64,
    state: &mut BTreeMap<String, String>,
    incomplete: &mut Vec<String>,
) {
    let kind = |meta: &std::fs::Metadata| format!("{:?} {:o}", meta.file_type(), meta.mode());
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        state.insert(label.to_owned(), "missing".into());
        return;
    };
    let dir = if meta.file_type().is_symlink() {
        let target = std::fs::read_link(path)
            .map(|t| t.display().to_string())
            .unwrap_or_default();
        state.insert(label.to_owned(), format!("link:{target}"));
        match std::fs::canonicalize(path) {
            Ok(resolved) => match std::fs::metadata(&resolved) {
                Ok(meta) if meta.is_dir() => resolved,
                Ok(meta) => {
                    state.insert(format!("{label} →"), kind(&meta));
                    return;
                }
                Err(_) => return,
            },
            Err(_) => {
                state.insert(format!("{label} →"), "missing".into());
                return;
            }
        }
    } else if meta.is_dir() {
        path.to_path_buf()
    } else {
        state.insert(label.to_owned(), kind(&meta));
        return;
    };
    let mut entries = BTreeMap::new();
    walk(&dir, &[""], None, limits, budget, &mut entries, incomplete);
    state.extend(
        entries
            .into_iter()
            .filter(|(key, _)| !key.is_empty())
            .map(|(key, print)| (format!("{label}/{key}"), print)),
    );
}

/// Whether the repository around `root` ignores it.
fn ignored(root: &Path) -> Result<bool, String> {
    let output = run_git(root, &["check-ignore", "-q", "."], GIT_TIMEOUT)?;
    match output.code {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(format!(
            "プロジェクトの Git 状態を確認できません（{}）",
            output.stderr.lines().next().unwrap_or("git が失敗しました")
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Without Git's automatic maintenance: a commit starts it in the
    /// background, where it prunes the worktree entries a test made by hand.
    fn git_in(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(["-c", "maintenance.auto=false", "-c", "gc.auto=0"])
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
    fn partial_clone_and_promisor_settings_are_refused_before_a_snapshot() {
        let (_temp, root) = repo();
        for (key, value) in [
            ("extensions.partialClone", "origin"),
            ("remote.origin.promisor", "true"),
            ("remote.with.dots.promisor", "false"),
        ] {
            git_in(&root, &["config", key, value]);
            assert!(
                Snapshot::take(&root)
                    .unwrap_err()
                    .contains("partial clone または promisor"),
                "{key} must be refused before reading objects"
            );
            git_in(&root, &["config", "--unset", key]);
        }
        let outside = tempfile::tempdir().unwrap();
        let included = outside.path().join("promisor.conf");
        std::fs::write(&included, "[remote \"with.dots\"]\n\tpromisor = false\n").unwrap();
        git_in(
            &root,
            &["config", "include.path", included.to_str().unwrap()],
        );
        assert!(
            Snapshot::take(&root)
                .unwrap_err()
                .contains("partial clone または promisor")
        );
        git_in(&root, &["config", "--unset", "include.path"]);
        assert!(Snapshot::take(&root).unwrap().diff().unwrap().clean());
    }

    #[test]
    fn a_nested_promisor_repository_never_fetches_while_the_guard_runs() {
        let (_temp, root) = repo();
        let nested = root.join("nested");
        std::fs::create_dir(&nested).unwrap();
        git_in(&nested, &["init", "-q", "--template="]);
        std::fs::write(nested.join("tracked.txt"), "one\n").unwrap();
        git_in(&nested, &["add", "tracked.txt"]);
        git_in(&nested, &["commit", "-q", "-m", "init"]);
        let outside = tempfile::tempdir().unwrap();
        let outside = outside.path().canonicalize().unwrap();
        let marker = crate::agent::worktree::tests::promisor_remote(&nested, &outside);
        let tree = output_line(&git(&nested, &["rev-parse", "HEAD^{tree}"]).ok().unwrap());
        let missing = nested
            .join(".git/objects")
            .join(&tree[..2])
            .join(&tree[2..]);
        std::fs::remove_file(&missing).unwrap();

        let snapshot = Snapshot::take(&root).unwrap();
        assert!(
            !marker.exists(),
            "a nested repository must not start a remote helper"
        );
        assert!(snapshot.diff().unwrap().clean());
        assert!(
            !marker.exists(),
            "the comparison must not start a remote helper"
        );
        assert!(!missing.exists());

        // Match the existing exclusion of nested repositories whose config
        // cannot be safely inspected. The explicit command below proves the
        // fixture would fetch if the guard descended into this repository.
        assert!(snapshot.incomplete.is_empty(), "{:?}", snapshot.incomplete);
        let output = run_git(
            &nested,
            &[
                "status",
                "--porcelain=v2",
                "-z",
                "--untracked-files=all",
                "--ignore-submodules=all",
            ],
            GIT_TIMEOUT,
        )
        .unwrap();
        assert_eq!(output.code, Some(0), "{}", output.stderr);
        assert!(marker.exists());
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

    /// Review 2 #1: the shared Git area's config, hooks, refs, info and
    /// other worktree registrations are compared; Ember's own registration
    /// is not; past a bound the record is incomplete.
    #[test]
    fn the_shared_git_area_names_what_changed_except_embers_own_entry() {
        let (_temp, root) = repo();
        let common = root.join(".git");
        std::fs::create_dir_all(common.join("worktrees/run-1")).unwrap();
        std::fs::write(common.join("worktrees/run-1/HEAD"), "a").unwrap();
        let before = SharedGit::take(&common, "run-1");
        assert!(before.incomplete.is_empty(), "{:?}", before.incomplete);
        assert!(before.diff().clean());
        // Ember's own registration changes with the agent's work.
        std::fs::write(common.join("worktrees/run-1/HEAD"), "b").unwrap();
        std::fs::write(common.join("worktrees/run-1/index"), "i").unwrap();
        assert!(before.diff().clean(), "{:?}", before.diff());
        git_in(&root, &["config", "core.pager", "less"]);
        std::fs::create_dir_all(common.join("hooks")).unwrap();
        std::fs::write(common.join("hooks/pre-commit"), "#!/bin/sh\n").unwrap();
        git_in(&root, &["branch", "side"]);
        std::fs::create_dir_all(common.join("info")).unwrap();
        std::fs::write(common.join("info/exclude"), "*\n").unwrap();
        std::fs::create_dir_all(common.join("worktrees/other")).unwrap();
        let diff = before.diff();
        for path in [
            ".git/config",
            ".git/hooks/pre-commit",
            ".git/refs/heads/side",
            ".git/info/exclude",
            ".git/worktrees/other",
        ] {
            assert!(diff.paths.iter().any(|p| p == path), "{path}: {diff:?}");
        }
        assert!(!diff.paths.iter().any(|p| p.contains("run-1")), "{diff:?}");
        assert!(diff.shared_message().starts_with("要確認"));
        let tight = Limits {
            listing: 2,
            ..Limits::default()
        };
        assert!(
            !SharedGit::take_with(&common, "run-1", tight)
                .incomplete
                .is_empty()
        );
    }

    /// Review 2 #2: a filter added during the turn is found before the
    /// comparison runs `git status`, which would start it; any other config
    /// change is named without running status either.
    #[test]
    fn a_filter_or_config_added_during_the_turn_is_found_before_status_runs() {
        let (_temp, root) = repo();
        let before = Snapshot::take(&root).unwrap();
        let marker = root.join("filter-ran");
        std::fs::write(root.join(".gitattributes"), "*.txt filter=side\n").unwrap();
        std::fs::write(root.join("tracked.txt"), "dirty").unwrap();
        git_in(
            &root,
            &[
                "config",
                "filter.side.clean",
                &format!("touch '{}'; cat", marker.display()),
            ],
        );
        let error = before.diff().unwrap_err();
        assert!(error.contains("filter.side.clean"), "{error}");
        assert!(!marker.exists(), "the filter must not run");

        let (_temp, root) = repo();
        let before = Snapshot::take(&root).unwrap();
        git_in(&root, &["config", "core.pager", "less"]);
        assert_eq!(before.diff().unwrap().paths, [CONFIG_CHANGED]);
    }

    /// A read-only turn could install a hook, hide a new file through
    /// `info/exclude`, switch branches at the same commit or leave a merge
    /// in progress without changing `git status`.
    #[test]
    fn git_state_outside_the_status_is_compared_in_read_only_turns() {
        let (_temp, root) = repo();
        let before = Snapshot::take(&root).unwrap();
        std::fs::create_dir_all(root.join(".git/hooks")).unwrap();
        std::fs::write(root.join(".git/hooks/pre-commit"), "#!/bin/sh\n").unwrap();
        let diff = before.diff().unwrap();
        assert!(
            diff.paths.iter().any(|p| p == ".git/hooks/pre-commit"),
            "{diff:?}"
        );

        let (_temp, root) = repo();
        let before = Snapshot::take(&root).unwrap();
        std::fs::create_dir_all(root.join(".git/info")).unwrap();
        std::fs::write(root.join(".git/info/exclude"), "hidden\n").unwrap();
        std::fs::write(root.join("hidden"), "x").unwrap();
        assert!(!before.diff().unwrap().clean());

        let (_temp, root) = repo();
        let before = Snapshot::take(&root).unwrap();
        git_in(&root, &["checkout", "-q", "-b", "other"]);
        let diff = before.diff().unwrap();
        assert!(diff.paths.iter().any(|p| p == ".git/HEAD"), "{diff:?}");

        let (_temp, root) = repo();
        let before = Snapshot::take(&root).unwrap();
        let head = git(&root, &["rev-parse", "HEAD"]).ok().unwrap();
        std::fs::write(root.join(".git/MERGE_HEAD"), head).unwrap();
        let diff = before.diff().unwrap();
        assert!(
            diff.paths.iter().any(|p| p == ".git/MERGE_HEAD"),
            "{diff:?}"
        );
    }

    /// Making an existing hook executable changes no content.
    #[test]
    fn a_mode_change_is_a_change() {
        use std::os::unix::fs::PermissionsExt;
        let (_temp, root) = repo();
        std::fs::create_dir_all(root.join(".git/hooks")).unwrap();
        let hook = root.join(".git/hooks/pre-commit");
        std::fs::write(&hook, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o644)).unwrap();
        let before = Snapshot::take(&root).unwrap();
        let shared = SharedGit::take(&root.join(".git"), "none");
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!before.diff().unwrap().clean());
        assert!(!shared.diff().clean());

        let temp = tempfile::tempdir().unwrap();
        let plain = temp.path().canonicalize().unwrap();
        std::fs::write(plain.join("run.sh"), "x").unwrap();
        std::fs::set_permissions(plain.join("run.sh"), std::fs::Permissions::from_mode(0o644))
            .unwrap();
        let before = Snapshot::take(&plain).unwrap();
        std::fs::set_permissions(plain.join("run.sh"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        assert!(!before.diff().unwrap().clean());
    }

    /// The excludes file git reads decides which new files `git status`
    /// shows; editing it hid a new file.
    #[test]
    fn the_excludes_file_is_part_of_the_snapshot() {
        let (_temp, root) = repo();
        let outside = tempfile::tempdir().unwrap();
        let excludes = outside.path().join("ignore");
        std::fs::write(&excludes, "").unwrap();
        git_in(
            &root,
            &[
                "config",
                "core.excludesFile",
                &excludes.display().to_string(),
            ],
        );
        let before = Snapshot::take(&root).unwrap();
        std::fs::write(&excludes, "hidden\n").unwrap();
        std::fs::write(root.join("hidden"), "x").unwrap();
        assert!(!before.diff().unwrap().clean());

        assert_eq!(
            default_excludes(Some("/x".into()), Some("/home/u".into())),
            Some(PathBuf::from("/x/git/ignore"))
        );
        assert_eq!(
            default_excludes(Some("".into()), Some("/home/u".into())),
            Some(PathBuf::from("/home/u/.config/git/ignore"))
        );
        assert_eq!(default_excludes(None, None), None);
    }

    /// `git status` shows an untracked repository inside the project as one
    /// directory, so a file written inside it changed nothing it compared.
    /// It is checked with its own status, a bounded depth deep.
    #[test]
    fn a_nested_repository_is_compared_by_its_own_status() {
        let (_temp, root) = repo();
        let nested = root.join("nested");
        std::fs::create_dir(&nested).unwrap();
        git_in(&nested, &["init", "-q", "--template="]);
        std::fs::write(nested.join("f"), "one").unwrap();
        let before = Snapshot::take(&root).unwrap();
        assert!(before.incomplete.is_empty(), "{:?}", before.incomplete);
        assert!(before.diff().unwrap().clean());
        std::fs::write(nested.join("g"), "new").unwrap();
        let diff = before.diff().unwrap();
        assert!(diff.paths.iter().any(|p| p == "nested/g"), "{diff:?}");
        // Repositories nested past the bound are not followed: incomplete.
        let mut deep = nested.clone();
        for name in ["one", "two"] {
            deep = deep.join(name);
            std::fs::create_dir(&deep).unwrap();
            git_in(&deep, &["init", "-q", "--template="]);
        }
        std::fs::write(deep.join("f"), "x").unwrap();
        assert!(!Snapshot::take(&root).unwrap().incomplete.is_empty());
    }

    /// A project inside a repository that ignores it showed nothing in
    /// `git status`, so every write in it compared clean.
    #[test]
    fn a_project_its_repository_ignores_is_compared_by_a_listing() {
        let (_temp, root) = repo();
        std::fs::write(root.join(".gitignore"), "/proj/\n").unwrap();
        let project = root.join("proj");
        std::fs::create_dir(&project).unwrap();
        std::fs::write(project.join("a"), "a").unwrap();
        let before = Snapshot::take(&project).unwrap();
        std::fs::write(project.join("b"), "b").unwrap();
        assert!(!before.diff().unwrap().clean());
    }

    /// A hooks directory the repository's config names (husky ignores its
    /// own) runs hooks too; a relative excludes file is read from the top;
    /// a linked one is compared by what it leads to.
    #[test]
    fn configured_hooks_and_excludes_files_are_compared_where_git_reads_them() {
        let (_temp, root) = repo();
        std::fs::write(root.join(".gitignore"), ".husky/_/\n").unwrap();
        std::fs::create_dir_all(root.join(".husky/_")).unwrap();
        git_in(&root, &["config", "core.hooksPath", ".husky/_"]);
        let before = Snapshot::take(&root).unwrap();
        assert!(before.incomplete.is_empty(), "{:?}", before.incomplete);
        std::fs::write(root.join(".husky/_/pre-commit"), "#!/bin/sh\n").unwrap();
        assert!(!before.diff().unwrap().clean());

        let (_temp, root) = repo();
        std::fs::write(root.join("local-ignore"), "").unwrap();
        git_in(&root, &["config", "core.excludesFile", "local-ignore"]);
        git_in(&root, &["add", "local-ignore"]);
        git_in(&root, &["commit", "-q", "-m", "ignore"]);
        let before = Snapshot::take(&root).unwrap();
        // Status shows the edit too; the point is the file is found at all.
        std::fs::write(root.join("local-ignore"), "hidden\n").unwrap();
        std::fs::write(root.join("hidden"), "x").unwrap();
        assert!(!before.diff().unwrap().clean());

        let (_temp, root) = repo();
        let outside = tempfile::tempdir().unwrap();
        let real = outside.path().join("real-ignore");
        let link = outside.path().join("ignore");
        std::fs::write(&real, "").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        git_in(
            &root,
            &["config", "core.excludesFile", &link.display().to_string()],
        );
        let before = Snapshot::take(&root).unwrap();
        std::fs::write(&real, "hidden\n").unwrap();
        std::fs::write(root.join("hidden"), "x").unwrap();
        assert!(!before.diff().unwrap().clean());
    }

    /// Running `git status` in a nested repository (a shell prompt does)
    /// touches its `.git` directory; that alone is not a change.
    #[test]
    fn git_status_in_a_nested_repository_is_not_a_change() {
        let (_temp, root) = repo();
        let nested = root.join("nested");
        std::fs::create_dir(&nested).unwrap();
        git_in(&nested, &["init", "-q", "--template="]);
        std::fs::write(nested.join(".gitignore"), "target/\n").unwrap();
        std::fs::create_dir(nested.join("target")).unwrap();
        std::fs::write(nested.join("target/out"), "1").unwrap();
        let before = Snapshot::take(&root).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        git_in(&nested, &["status"]);
        std::fs::write(nested.join("target/out"), "2").unwrap();
        let diff = before.diff().unwrap();
        assert!(diff.clean(), "{diff:?}");
    }

    /// A project its repository ignores keeps the repository's own checks.
    #[test]
    fn an_ignored_project_keeps_its_repositorys_checks() {
        let (_temp, root) = repo();
        std::fs::write(root.join(".gitignore"), "/proj/\n").unwrap();
        let project = root.join("proj");
        std::fs::create_dir(&project).unwrap();
        let before = Snapshot::take(&project).unwrap();
        assert!(before.is_git());
        git_in(&root, &["branch", "side"]);
        let diff = before.diff().unwrap();
        assert!(
            diff.paths.iter().any(|p| p == "refs/heads/side"),
            "{diff:?}"
        );
    }

    /// Nested repositories spend the same file bound as the project.
    #[test]
    fn nested_repositories_share_the_bounds() {
        let (_temp, root) = repo();
        for name in ["a", "b"] {
            let nested = root.join(name);
            std::fs::create_dir(&nested).unwrap();
            git_in(&nested, &["init", "-q", "--template="]);
            std::fs::write(nested.join("one"), "1").unwrap();
            std::fs::write(nested.join("two"), "2").unwrap();
        }
        let limits = Limits {
            files: 4,
            ..Limits::default()
        };
        let snapshot = Snapshot::take_with(&root, limits).unwrap();
        assert!(!snapshot.incomplete.is_empty());
        assert!(Snapshot::take(&root).unwrap().incomplete.is_empty());
    }

    /// Staging an unchanged file in a nested repository changes its status
    /// record only.
    #[test]
    fn staging_in_a_nested_repository_is_a_change() {
        let (_temp, root) = repo();
        let nested = root.join("nested");
        std::fs::create_dir(&nested).unwrap();
        git_in(&nested, &["init", "-q", "--template="]);
        std::fs::write(nested.join("f"), "one").unwrap();
        git_in(&nested, &["add", "f"]);
        git_in(&nested, &["commit", "-q", "-m", "f"]);
        std::fs::write(nested.join("f"), "two").unwrap();
        let before = Snapshot::take(&root).unwrap();
        git_in(&nested, &["add", "f"]);
        assert!(!before.diff().unwrap().clean());
    }

    /// A nested clone whose own status could run project code is not
    /// compared inside, and does not refuse every turn.
    #[test]
    fn a_nested_repository_with_submodules_does_not_refuse_the_turn() {
        let (_temp, root) = repo();
        let nested = root.join("nested");
        std::fs::create_dir(&nested).unwrap();
        git_in(&nested, &["init", "-q", "--template="]);
        std::fs::write(nested.join(".gitmodules"), "").unwrap();
        let snapshot = Snapshot::take(&root).unwrap();
        assert!(snapshot.incomplete.is_empty(), "{:?}", snapshot.incomplete);
    }

    /// A hooks path that is not a directory (it turns hooks off) and an
    /// excludes link to nothing are recorded, not uncomparable.
    #[test]
    fn a_hooks_path_that_is_no_directory_and_a_dangling_excludes_link_are_recorded() {
        let (_temp, root) = repo();
        let fifo = root.join(".git/no-hooks");
        let name = std::ffi::CString::new(fifo.display().to_string()).unwrap();
        // SAFETY: mkfifo only creates a FIFO at this NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        git_in(
            &root,
            &["config", "core.hooksPath", &fifo.display().to_string()],
        );
        let outside = tempfile::tempdir().unwrap();
        let link = outside.path().join("ignore");
        std::os::unix::fs::symlink(outside.path().join("gone"), &link).unwrap();
        git_in(
            &root,
            &["config", "core.excludesFile", &link.display().to_string()],
        );
        let snapshot = Snapshot::take(&root).unwrap();
        assert!(snapshot.incomplete.is_empty(), "{:?}", snapshot.incomplete);
        assert!(snapshot.diff().unwrap().clean());
    }

    /// In a project its repository ignores, `git status` in a clone touches
    /// only that clone's `.git`.
    #[test]
    fn git_status_in_a_clone_inside_an_ignored_project_is_not_a_change() {
        let (_temp, root) = repo();
        std::fs::write(root.join(".gitignore"), "/proj/\n").unwrap();
        let clone = root.join("proj/clone");
        std::fs::create_dir_all(&clone).unwrap();
        git_in(&clone, &["init", "-q", "--template="]);
        let before = Snapshot::take(&root.join("proj")).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        git_in(&clone, &["status"]);
        let diff = before.diff().unwrap();
        assert!(diff.clean(), "{diff:?}");
    }

    /// A hooks directory reached through a link runs the hooks of what it
    /// leads to: those are compared, for `core.hooksPath` and `.git/hooks`.
    #[test]
    fn hooks_behind_a_link_are_compared() {
        let (_temp, root) = repo();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("hooks");
        std::fs::create_dir(&target).unwrap();
        let link = root.join(".git/linked-hooks");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        git_in(
            &root,
            &["config", "core.hooksPath", &link.display().to_string()],
        );
        let before = Snapshot::take(&root).unwrap();
        std::fs::write(target.join("pre-commit"), "#!/bin/sh\n").unwrap();
        assert!(!before.diff().unwrap().clean());

        let (_temp, root) = repo();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("hooks");
        std::fs::create_dir(&target).unwrap();
        let _ = std::fs::remove_dir_all(root.join(".git/hooks"));
        std::os::unix::fs::symlink(&target, root.join(".git/hooks")).unwrap();
        let before = Snapshot::take(&root).unwrap();
        std::fs::write(target.join("pre-commit"), "#!/bin/sh\n").unwrap();
        assert!(!before.diff().unwrap().clean());
    }

    /// Git's messages follow the locale, and the guard reads one of them.
    #[test]
    fn git_runs_in_the_c_locale() {
        let command = git_command(Path::new("/"));
        assert!(
            command
                .get_envs()
                .any(|(k, v)| k == "LC_ALL" && v == Some(std::ffi::OsStr::new("C")))
        );
    }

    #[test]
    fn one_newline_ends_a_line_of_git_output() {
        assert_eq!(output_line(b"/a/repo\n"), "/a/repo");
        assert_eq!(output_line(b"/a/repo\n\n"), "/a/repo\n");
        assert_eq!(output_line(b"/a/repo"), "/a/repo");
    }

    #[test]
    fn hidden_index_entries_are_refused_before_a_turn() {
        for flag in ["--assume-unchanged", "--skip-worktree"] {
            let (_temp, root) = repo();
            git_in(&root, &["update-index", flag, "tracked.txt"]);
            let index = std::fs::read(root.join(".git/index")).unwrap();
            let error = Snapshot::take(&root).unwrap_err();
            assert!(
                error.contains("assume-unchanged") && error.contains("skip-worktree"),
                "{error}"
            );
            assert_eq!(std::fs::read(root.join(".git/index")).unwrap(), index);
        }
    }

    #[test]
    fn hidden_index_entries_added_during_a_turn_are_never_clean() {
        for flag in ["--assume-unchanged", "--skip-worktree"] {
            let (_temp, root) = repo();
            let before = Snapshot::take(&root).unwrap();
            git_in(&root, &["update-index", flag, "tracked.txt"]);
            std::fs::write(root.join("tracked.txt"), "hidden edit").unwrap();
            assert!(before.diff().is_err(), "{flag} hid a project edit");
        }
    }

    #[test]
    fn hidden_index_entries_in_nested_repositories_make_the_check_incomplete() {
        for flag in ["--assume-unchanged", "--skip-worktree"] {
            let (_temp, root) = repo();
            let nested = root.join("nested");
            std::fs::create_dir(&nested).unwrap();
            git_in(&nested, &["init", "-q", "--template="]);
            std::fs::write(nested.join("tracked.txt"), "one").unwrap();
            git_in(&nested, &["add", "tracked.txt"]);
            git_in(&nested, &["commit", "-q", "-m", "init"]);
            let before = Snapshot::take(&root).unwrap();
            assert!(before.incomplete.is_empty());
            git_in(&nested, &["update-index", flag, "tracked.txt"]);
            std::fs::write(nested.join("tracked.txt"), "hidden edit").unwrap();
            let diff = before.diff().unwrap();
            assert!(!diff.clean(), "{flag} hid a nested project edit");
            assert!(diff.incomplete.iter().any(|why| why.contains("nested")));
            assert!(!Snapshot::take(&root).unwrap().incomplete.is_empty());
        }
    }
}
