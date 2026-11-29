//! Local git inspection for live worktrees discovered via `noa-ipc`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::model::{ChangedFile, CommitInfo, DiffMode};

#[derive(Debug, Clone)]
pub struct WorktreeGitInfo {
    pub repo_name: String,
    pub repo_root: String,
    pub worktree_root: String,
    pub branch: String,
    pub ahead: usize,
    pub behind: usize,
    pub files: Vec<ChangedFile>,
    pub note: Option<String>,
}

/// `git -C <cwd>` that never writes the index: `git status` would otherwise
/// refresh and write it back under `index.lock` (the optional lock), and
/// porcelain `git diff` does the same unless `diff.autoRefreshIndex` is off,
/// in a worktree someone else may be committing in; this browser only reads.
fn git_command(cwd: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.arg("--no-optional-locks")
        .args(["-c", "diff.autoRefreshIndex=false"])
        .arg("-C")
        .arg(cwd);
    cmd
}

fn run_git(cwd: &Path, args: &[&str]) -> Option<String> {
    let out = git_command(cwd).args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The most of a `git show` or `git diff` the diff view is given.
pub const DIFF_CAP: usize = 2 * 1024 * 1024;

/// [`run_git`] reading at most `cap` bytes of the output: a longer one is cut
/// at its last line break within `cap` and ends with a line saying so.
fn run_git_capped(cwd: &Path, args: &[&str], cap: usize) -> Option<String> {
    let bytes = run_git_bytes_capped(cwd, args, cap)?;
    if bytes.len() > cap {
        return Some(truncate_at_line(bytes, cap));
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// The output of `git <args>`, read up to `cap + 1` bytes: longer than `cap`
/// means it was cut. `None` when git failed (a cut output is not a failure).
fn run_git_bytes_capped(cwd: &Path, args: &[&str], cap: usize) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut child = git_command(cwd)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut bytes = Vec::new();
    let read = child
        .stdout
        .take()
        .map(|out| out.take(cap as u64 + 1).read_to_end(&mut bytes));
    // The pipe is closed by now, so a longer output ends with SIGPIPE.
    let status = child.wait().ok()?;
    read?.ok()?;
    if bytes.len() > cap {
        return Some(bytes);
    }
    status.success().then_some(bytes)
}

/// The first `cap` bytes of `bytes` up to the last line break among them,
/// followed by a line saying the rest was left out.
fn truncate_at_line(mut bytes: Vec<u8>, cap: usize) -> String {
    let cut = bytes[..cap.min(bytes.len())]
        .iter()
        .rposition(|&b| b == b'\n')
        .map_or(cap.min(bytes.len()), |i| i + 1);
    bytes.truncate(cut);
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(&format!(
        "(差分が {} MiB を超えたため、以降を省略しました)\n",
        cap / (1024 * 1024)
    ));
    text
}

fn canonical_or_raw(path: &Path) -> String {
    std::fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

#[cfg(test)]
thread_local! {
    /// How many times this thread called [`inspect_worktree`], for tests.
    pub(crate) static INSPECTIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub fn inspect_worktree(
    cwd: &str,
    mode: DiffMode,
    bases: &mut BaseRefs,
) -> Option<WorktreeGitInfo> {
    #[cfg(test)]
    INSPECTIONS.with(|n| n.set(n.get() + 1));
    let dir = Path::new(cwd);
    if !dir.is_dir() {
        return None;
    }
    let (toplevel, common_raw) = top_and_common_dir(dir)?;
    if toplevel.is_empty() {
        return None;
    }
    let common_raw = common_raw.unwrap_or_else(|| ".git".into());
    // A relative `--git-common-dir` is relative to the directory git ran in,
    // not to the worktree top level.
    let common_path = if Path::new(&common_raw).is_absolute() {
        PathBuf::from(&common_raw)
    } else {
        dir.join(&common_raw)
    };
    // The common dir identifies the repository. Only a `<repo>/.git` common
    // dir names its parent; a bare repo (`a.git`) or a submodule
    // (`.git/modules/<name>`) is its own root, so siblings never merge.
    let common = PathBuf::from(canonical_or_raw(&common_path));
    let (repo_root, repo_name) = if common.file_name().is_some_and(|n| n == ".git") {
        let root = common
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or(common.clone());
        let name = root.file_name().map(|n| n.to_string_lossy().into_owned());
        (root, name)
    } else {
        let name = common.file_name().map(|n| {
            let n = n.to_string_lossy();
            n.strip_suffix(".git").unwrap_or(&n).to_owned()
        });
        (common.clone(), name)
    };
    let repo_root = repo_root.to_string_lossy().into_owned();
    let repo_name = repo_name.unwrap_or_else(|| "repo".into());
    // Paths must be relative to the worktree root, whatever the pane's cwd
    // or `diff.relative` say, so run the listing commands from there.
    let top = Path::new(&toplevel);

    let mut notes = Vec::new();
    let status_out = run_git(
        top,
        &[
            "status",
            "--porcelain=v2",
            "--branch",
            "-z",
            "--untracked-files=all",
        ],
    );
    if status_out.is_none() {
        notes.push("Git の作業ツリー状態を取得できません".to_owned());
    }
    let PorcelainStatus {
        mut branch,
        ahead,
        behind,
        files: mut status_map,
    } = parse_porcelain_v2(status_out.as_deref().unwrap_or_default());
    if branch.is_empty() {
        branch = run_git(dir, &["rev-parse", "--abbrev-ref", "HEAD"])
            .map(|s| s.trim().to_owned())
            .unwrap_or_else(|| "HEAD".into());
    }

    // Resolve once per repository. Every worktree and every view uses
    // that commit even when its branch moves during this refresh.
    let range = if mode == DiffMode::VsMain {
        match bases.get(&repo_root, top) {
            Some(base) => match comparison_range(top, &base) {
                Ok(range) => Some(range),
                Err(error) => {
                    notes.push(error);
                    None
                }
            },
            None => {
                if let Some(error) = bases.by_repo.get(&repo_root).and_then(|c| c.error.clone()) {
                    notes.push(error);
                }
                None
            }
        }
    } else {
        None
    };
    let numstat = |args: &[&str]| {
        run_git(top, args)
            .map(|out| (HashMap::new(), parse_numstat(out.split('\0'))))
            .ok_or_else(|| "Git の差分一覧を取得できません".to_owned())
    };
    let changes = match mode {
        DiffMode::Unstaged => {
            numstat(&["diff", "--no-ext-diff", "--no-textconv", "--numstat", "-z"])
        }
        DiffMode::Staged => numstat(&[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--cached",
            "--numstat",
            "-z",
        ]),
        DiffMode::VsMain => match &range {
            Some(range) => vs_main_changes(top, range),
            None => Ok((HashMap::new(), HashMap::new())),
        },
    };
    let (statuses, mut stats) = match changes {
        Ok(changes) => changes,
        Err(error) => {
            notes.push(error);
            (HashMap::new(), HashMap::new())
        }
    };

    let mut files = Vec::new();
    match mode {
        DiffMode::VsMain => {
            for (path, (added, deleted)) in stats.drain() {
                let status = statuses.get(&path).map_or("M", String::as_str).to_owned();
                files.push(ChangedFile {
                    path,
                    status,
                    added,
                    deleted,
                    diff: String::new(),
                    conflict_worktrees: Vec::new(),
                });
            }
        }
        DiffMode::Staged | DiffMode::Unstaged => {
            for (path, code) in status_map.drain(..) {
                let want = match mode {
                    DiffMode::Staged => code.0 != '.' && code.0 != '?',
                    DiffMode::Unstaged => code.1 != '.' || code.0 == '?',
                    DiffMode::VsMain => true,
                };
                if !want {
                    continue;
                }
                let (added, deleted) = stats.remove(&path).unwrap_or((0, 0));
                let status = if code.0 == '?' {
                    "?".to_owned()
                } else if code.0 == 'U' {
                    "U".to_owned()
                } else if mode == DiffMode::Staged {
                    code.0.to_string()
                } else {
                    code.1.to_string()
                };
                files.push(ChangedFile {
                    path,
                    status,
                    added,
                    deleted,
                    diff: String::new(),
                    conflict_worktrees: Vec::new(),
                });
            }
        }
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));

    Some(WorktreeGitInfo {
        repo_name,
        repo_root,
        worktree_root: canonical_or_raw(Path::new(&toplevel)),
        branch,
        ahead,
        behind,
        files,
        note: (!notes.is_empty()).then(|| notes.join(" / ")),
    })
}

/// `git rev-parse --show-toplevel` and `--git-common-dir` (`None` if that
/// one fails) of `dir`, trimmed; `None` outside a work tree.
fn top_and_common_dir(dir: &Path) -> Option<(String, Option<String>)> {
    top_and_common_dir_with(|args| run_git(dir, args))
}

/// [`top_and_common_dir`] running git through `git`. One git asks for both;
/// whenever its answer is not exactly an absolute top level and a common
/// dir, one per line (it failed, or a path holds a line break), the two are
/// asked one at a time, so the result is always what those two calls give.
fn top_and_common_dir_with(
    git: impl Fn(&[&str]) -> Option<String>,
) -> Option<(String, Option<String>)> {
    if let Some(both) = git(&["rev-parse", "--show-toplevel", "--git-common-dir"]) {
        let lines: Vec<&str> = both
            .strip_suffix('\n')
            .unwrap_or(&both)
            .split('\n')
            .collect();
        if let [top, common] = lines[..]
            && Path::new(top.trim()).is_absolute()
            && !common.trim().is_empty()
        {
            return Some((top.trim().to_owned(), Some(common.trim().to_owned())));
        }
    }
    let top = git(&["rev-parse", "--show-toplevel"])?.trim().to_owned();
    let common = git(&["rev-parse", "--git-common-dir"]).map(|s| s.trim().to_owned());
    Some((top, common))
}

/// The reference the comparison, merge prediction and commit list use,
/// resolved to one immutable commit for this refresh.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaseRef {
    pub name: String,
    pub sha: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComparisonInfo {
    /// `None` means automatic main / master / origin/HEAD selection.
    pub requested: Option<String>,
    pub resolved: Option<BaseRef>,
    /// Fully qualified refs, so a branch and tag with the same short name
    /// can be selected without relying on Git's ambiguity precedence.
    pub choices: Vec<String>,
    pub error: Option<String>,
}

/// The chooser is bounded independently of a repository's number of refs;
/// `--base` can still select a ref not included in the chooser.
pub const COMPARISON_REF_CAP: usize = 512;
const COMPARISON_REF_BYTES: usize = 1024 * 1024;

/// The base of each repository, resolved at most once: one is made per
/// refresh, so every worktree of a repository compares against the same
/// commit and git runs once for it, not once per worktree and use.
#[derive(Debug, Default)]
pub struct BaseRefs {
    by_repo: HashMap<String, ComparisonInfo>,
    default: Option<String>,
    choices: HashMap<String, Option<String>>,
    /// How many times a base was resolved with git, for tests.
    #[cfg(test)]
    pub(crate) resolutions: usize,
}

impl BaseRefs {
    /// A repository override of `None` explicitly selects automatic mode;
    /// a repository absent from `choices` inherits `default`.
    pub fn with_choices(default: Option<&str>, choices: &HashMap<String, Option<String>>) -> Self {
        Self {
            default: default.map(str::to_owned),
            choices: choices.clone(),
            ..Self::default()
        }
    }

    /// The base of the repository at `repo_root`, resolved from `dir` (any
    /// of its worktrees) the first time it is asked for.
    pub fn get(&mut self, repo_root: &str, dir: &Path) -> Option<BaseRef> {
        if let Some(comparison) = self.by_repo.get(repo_root) {
            return comparison.resolved.clone();
        }
        #[cfg(test)]
        {
            self.resolutions += 1;
        }
        let requested = self
            .choices
            .get(repo_root)
            .cloned()
            .unwrap_or_else(|| self.default.clone());
        let resolved = match requested.as_deref() {
            Some(reference) => resolve_comparison_commit(dir, reference).map(|sha| BaseRef {
                name: reference.to_owned(),
                sha,
            }),
            None => resolve_base(dir).ok_or_else(|| {
                "比較元ブランチ (main / master / origin/HEAD) が見つかりません".to_owned()
            }),
        };
        let (resolved, mut error) = match resolved {
            Ok(base) => (Some(base), None),
            Err(error) => (None, Some(error)),
        };
        let choices = match comparison_refs(dir) {
            Ok(choices) => choices,
            Err(message) => {
                if error.is_none() {
                    error = Some(message);
                }
                Vec::new()
            }
        };
        self.by_repo.insert(
            repo_root.to_owned(),
            ComparisonInfo {
                requested,
                resolved: resolved.clone(),
                choices,
                error,
            },
        );
        resolved
    }

    pub fn comparisons(&self) -> HashMap<String, ComparisonInfo> {
        self.by_repo.clone()
    }
}

/// A repository-wide comparison must not depend on which worktree the
/// refresh happens to inspect first. Named branch expressions (`topic~1`,
/// `topic@{upstream}`) are shared; HEAD, checkout history and per-worktree
/// refs are not. Their fully qualified shared-branch names remain usable.
fn resolve_comparison_commit(dir: &Path, reference: &str) -> Result<String, String> {
    let first = reference
        .split(['~', '^', ':', '@'])
        .next()
        .unwrap_or_default();
    if first.is_empty()
        || matches!(
            first,
            "HEAD"
                | "ORIG_HEAD"
                | "FETCH_HEAD"
                | "MERGE_HEAD"
                | "REBASE_HEAD"
                | "REVERT_HEAD"
                | "CHERRY_PICK_HEAD"
                | "BISECT_HEAD"
                | "AUTO_MERGE"
                | "MERGE_AUTOSTASH"
                | "REBASE_AUTOSTASH"
        )
        || first.starts_with("worktrees/")
        || first.starts_with("main-worktree/")
        || (first.starts_with("refs/")
            && !["refs/heads/", "refs/remotes/", "refs/tags/"]
                .iter()
                .any(|prefix| first.starts_with(prefix)))
    {
        return Err(
            "HEAD・@ などワークツリーに依存する比較元は使えません。具体的なブランチ・タグ・SHA（または feature~1 など）を指定してください".to_owned(),
        );
    }
    resolve_commit(dir, reference)
}

/// Accept commit-ish revisions, but never options, multiple revisions or
/// ambiguous short names. `--verify` alone can still succeed after warning
/// about a branch/tag collision, so warnings also make this a failed choice.
fn resolve_commit(dir: &Path, reference: &str) -> Result<String, String> {
    if reference.trim().is_empty() || reference.chars().any(char::is_control) {
        return Err("比較元に有効なブランチ・タグ・コミットを指定してください".to_owned());
    }
    let out = git_command(dir)
        .args([
            "-c",
            "core.warnAmbiguousRefs=true",
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{reference}^{{commit}}"),
        ])
        .output()
        .map_err(|_| "比較元を解決する Git コマンドを実行できません".to_owned())?;
    if !out.status.success() {
        return Err(format!(
            "比較元をコミットとして解決できません: {reference}（不存在・曖昧な指定、または Git エラー）"
        ));
    }
    if !out.stderr.is_empty() {
        return Err(format!(
            "比較元の指定に曖昧さまたは警告があります: {reference}。refs/heads/…、refs/tags/… または完全な SHA を指定してください"
        ));
    }
    let sha = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if !is_object_id(&sha) {
        return Err(format!(
            "比較元が一つのコミットに解決されません: {reference}"
        ));
    }
    Ok(sha)
}

fn comparison_refs(dir: &Path) -> Result<Vec<String>, String> {
    let count = format!("--count={}", COMPARISON_REF_CAP + 1);
    let bytes = run_git_bytes_capped(
        dir,
        &[
            "for-each-ref",
            "--sort=refname",
            &count,
            "--format=%(refname)%00%(objecttype)%00%(*objecttype)",
            "refs/heads",
            "refs/remotes",
            "refs/tags",
        ],
        COMPARISON_REF_BYTES,
    )
    .ok_or_else(|| "比較元の候補一覧を取得できません".to_owned())?;
    Ok(parse_comparison_refs(dir, &bytes))
}

fn parse_comparison_refs(dir: &Path, bytes: &[u8]) -> Vec<String> {
    bytes[..bytes.len().min(COMPARISON_REF_BYTES)]
        .split_inclusive(|&byte| byte == b'\n')
        .filter_map(|line| {
            // A byte cap can stop inside a ref (or inside a UTF-8 code
            // point). Never turn that prefix into a different candidate.
            let line = line.strip_suffix(b"\n")?;
            let line = std::str::from_utf8(line).ok()?;
            let mut fields = line.split('\0');
            let name = fields.next()?;
            let kind = fields.next()?;
            let target = fields.next()?;
            (kind == "commit"
                || target == "commit"
                || (target == "tag" && resolve_commit(dir, name).is_ok()))
            .then(|| name.to_owned())
        })
        .take(COMPARISON_REF_CAP)
        .collect()
}

/// Both ends are immutable object IDs. A missing HEAD or merge base is a
/// failed comparison, never an empty set of changes.
fn comparison_range(dir: &Path, base: &BaseRef) -> Result<String, String> {
    if !is_object_id(&base.sha) {
        return Err("比較元のコミット ID が不正です".to_owned());
    }
    let head = resolve_commit(dir, "HEAD")
        .map_err(|_| "HEAD のコミットを取得できません（未コミットのリポジトリなど）".to_owned())?;
    let ancestor = run_git(dir, &["merge-base", &base.sha, &head]);
    if ancestor
        .as_deref()
        .is_none_or(|sha| !is_object_id(sha.trim()))
    {
        return Err(format!(
            "比較元 {} と HEAD の共通祖先を取得できません（無関係な履歴、浅い履歴、または Git エラー）",
            base.name
        ));
    }
    Ok(format!("{}...{head}", base.sha))
}

/// The local `main`, else the local `master`, else whatever `origin/HEAD`
/// points at.
fn resolve_base(dir: &Path) -> Option<BaseRef> {
    for name in ["main", "master"] {
        if let Ok(sha) = resolve_commit(dir, &format!("refs/heads/{name}")) {
            return Some(BaseRef {
                name: name.to_owned(),
                sha,
            });
        }
    }
    let reference = run_git(dir, &["symbolic-ref", "refs/remotes/origin/HEAD"])
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())?;
    let sha = resolve_commit(dir, &reference).ok()?;
    let name = reference
        .strip_prefix("refs/remotes/")
        .unwrap_or(&reference)
        .to_owned();
    Some(BaseRef { name, sha })
}

/// Every worktree of the repository `dir` is in, as canonical paths, from
/// `git worktree list --porcelain`. A bare entry has no checkout and a
/// prunable one has lost its directory, so neither is listed.
pub fn list_worktrees(dir: &str) -> Vec<String> {
    let out = run_git(Path::new(dir), &["worktree", "list", "--porcelain"]).unwrap_or_default();
    parse_worktree_list(&out)
        .into_iter()
        .map(|path| canonical_or_raw(Path::new(&path)))
        .collect()
}

/// Parses `git worktree list --porcelain`: blank-line separated records
/// whose first line is `worktree <path>`, followed by attribute lines such
/// as `bare` or `prunable <reason>`.
fn parse_worktree_list(text: &str) -> Vec<String> {
    let mut paths = Vec::new();
    for record in text.split("\n\n") {
        let mut path = None;
        let mut skip = false;
        for line in record.lines() {
            if let Some(p) = line.strip_prefix("worktree ") {
                path = Some(p.to_owned());
            } else if line == "bare" || line == "prunable" || line.starts_with("prunable ") {
                skip = true;
            }
        }
        if let Some(path) = path.filter(|_| !skip) {
            paths.push(path);
        }
    }
    paths
}

/// The paths that would conflict if a worktree's branch were merged into the
/// base, cached per worktree root and keyed by the two commits merged, so
/// `git merge-tree` only runs again when the base or HEAD moves.
#[derive(Debug, Default)]
pub struct MergePredictions {
    entries: HashMap<String, MergeEntry>,
    /// How many times `git merge-tree` ran, for tests.
    runs: usize,
}

#[derive(Debug)]
struct MergeEntry {
    base: String,
    head: String,
    /// What `git merge-tree` reported; `None` when it could not tell.
    outcome: Option<MergeOutcome>,
}

/// The result of one `git merge-tree --write-tree`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct MergeOutcome {
    /// The merged tree it wrote, conflict markers in the conflicted files.
    tree: String,
    /// The conflicted paths as shown ([`display_path`]); empty for a clean
    /// merge.
    conflicts: Vec<String>,
    /// The same paths as git named them, byte for byte.
    raw: Vec<Vec<u8>>,
}

impl MergePredictions {
    /// `Some(paths)` that conflict (empty when the merge is clean); `None`
    /// when there is nothing to predict (the worktree is on the base, or
    /// the repository has no base) or `git merge-tree` could not tell
    /// (git before 2.38, an error).
    pub fn predict(
        &mut self,
        worktree_root: &str,
        _branch: &str,
        base: Option<&BaseRef>,
    ) -> Option<Vec<String>> {
        let dir = Path::new(worktree_root);
        let Some(base) = base else {
            self.entries.remove(worktree_root);
            return None;
        };
        let Some(head_sha) = run_git(dir, &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"])
            .map(|s| s.trim().to_owned())
            .filter(|s| is_object_id(s))
        else {
            self.entries.remove(worktree_root);
            return None;
        };
        let base_sha = base.sha.clone();
        if head_sha == base_sha {
            self.entries.remove(worktree_root);
            return None;
        }
        if let Some(entry) = self.entries.get(worktree_root)
            && entry.base == base_sha
            && entry.head == head_sha
        {
            return entry.outcome.as_ref().map(|o| o.conflicts.clone());
        }
        self.runs += 1;
        let outcome = merge_tree(dir, &base_sha, &head_sha);
        let conflicts = outcome.as_ref().map(|o| o.conflicts.clone());
        self.entries.insert(
            worktree_root.to_owned(),
            MergeEntry {
                base: base_sha,
                head: head_sha,
                outcome,
            },
        );
        conflicts
    }

    /// The merged tree the last prediction for `worktree_root` wrote.
    pub fn tree(&self, worktree_root: &str) -> Option<&str> {
        let outcome = self.entries.get(worktree_root)?.outcome.as_ref()?;
        Some(outcome.tree.as_str())
    }

    /// The path git named that `shown` (one of the conflicted paths as
    /// [`display_path`] shows them) stands for, in `worktree_root`'s last
    /// prediction.
    pub fn raw_path(&self, worktree_root: &str, shown: &str) -> Option<Vec<u8>> {
        let outcome = self.entries.get(worktree_root)?.outcome.as_ref()?;
        let at = outcome.conflicts.iter().position(|p| p == shown)?;
        outcome.raw.get(at).cloned()
    }

    /// Drops the prediction for `worktree_root`, so the next one runs
    /// `git merge-tree` again (its tree object was pruned).
    pub fn forget(&mut self, worktree_root: &str) {
        self.entries.remove(worktree_root);
    }

    /// How many times `git merge-tree` ran.
    #[cfg(test)]
    pub(crate) fn runs(&self) -> usize {
        self.runs
    }

    /// Forgets the worktrees `keep` rejects (gone from the browser).
    pub fn retain(&mut self, keep: impl Fn(&str) -> bool) {
        self.entries.retain(|root, _| keep(root));
    }
}

/// Runs `git merge-tree --write-tree` (git >= 2.38) to merge `head` into
/// `base` without touching any worktree or ref. Exit status 1 means
/// conflicts, 0 a clean merge, anything else that git could not tell.
fn merge_tree(dir: &Path, base: &str, head: &str) -> Option<MergeOutcome> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "merge-tree",
            "--write-tree",
            "--name-only",
            "--no-messages",
            // NUL-separated, so paths are never C-quoted.
            "-z",
            base,
            head,
        ])
        .output()
        .ok()?;
    let clean = match out.status.code() {
        Some(0) => true,
        Some(1) => false,
        _ => return None,
    };
    // `<tree oid>\0` then, on a conflict, one `<path>\0` per conflicted file.
    // Paths are kept as bytes: a name need not be UTF-8.
    let mut fields = out.stdout.split(|&b| b == 0);
    let tree = std::str::from_utf8(fields.next()?).ok()?.trim().to_owned();
    if !is_object_id(&tree) {
        return None;
    }
    let raw: Vec<Vec<u8>> = if clean {
        Vec::new()
    } else {
        fields
            .take_while(|path| !path.is_empty())
            .map(<[u8]>::to_vec)
            .collect()
    };
    let conflicts = raw.iter().map(|p| display_path(p)).collect();
    Some(MergeOutcome {
        tree,
        conflicts,
        raw,
    })
}

/// A path git named, as the browser shows and keys it: a UTF-8 name as it
/// is, any other C-quoted the way git quotes it (`"a\377b"`), so that two
/// different names never read alike.
pub fn display_path(raw: &[u8]) -> String {
    if let Ok(name) = std::str::from_utf8(raw) {
        return name.to_owned();
    }
    let mut out = String::from('"');
    for chunk in raw.utf8_chunks() {
        for c in chunk.valid().chars() {
            match c {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                c if c.is_control() => {
                    let mut buf = [0; 4];
                    for b in c.encode_utf8(&mut buf).bytes() {
                        out.push_str(&format!("\\{b:03o}"));
                    }
                }
                c => out.push(c),
            }
        }
        for b in chunk.invalid() {
            out.push_str(&format!("\\{b:03o}"));
        }
    }
    out.push('"');
    out
}

/// Whether `s` is a full object id (SHA-1 or SHA-256), so it is never read
/// as an option or a revision expression.
fn is_object_id(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// `path` as the merged tree `tree` (from `git merge-tree --write-tree`)
/// holds it, conflict markers included, capped like a diff; a note instead
/// for a path the tree lacks, a binary file or a submodule. `None` when the
/// tree cannot be read (its object was pruned), so it is predicted again.
pub fn merge_preview(dir: &Path, tree: &str, raw_path: &[u8]) -> Option<String> {
    use std::os::unix::ffi::OsStrExt;
    if !is_object_id(tree) {
        return None;
    }
    let path = display_path(raw_path);
    // `ls-tree` takes the path, as git named it, as a literal pathspec
    // (never `<tree>:<path>` revision syntax), and fails when the tree
    // object is gone.
    let out = git_command(dir)
        .args([
            "--literal-pathspecs",
            "ls-tree",
            "-z",
            "--full-tree",
            tree,
            "--",
        ])
        .arg(std::ffi::OsStr::from_bytes(raw_path))
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    // `<mode> SP <type> SP <oid> TAB <path>`
    let entry = out
        .stdout
        .split(|&b| b == 0)
        .filter_map(|record| {
            let tab = record.iter().position(|&b| b == b'\t')?;
            (record[tab + 1..] == *raw_path).then(|| String::from_utf8_lossy(&record[..tab]))
        })
        .next()
        .map(|meta| meta.split(' ').map(str::to_owned).collect::<Vec<_>>());
    let Some([_mode, kind, oid]) = entry.as_deref() else {
        return Some(format!(
            "(マージ結果にこのパスはありません。削除と変更の衝突などで、どちらかの側が削除しています: {path})"
        ));
    };
    if *kind != "blob" || !is_object_id(oid) {
        return Some(format!(
            "(サブモジュールなどファイル以外のため表示できません: {path})"
        ));
    }
    let bytes = run_git_bytes_capped(dir, &["cat-file", "blob", oid], DIFF_CAP)?;
    if bytes.iter().take(8000).any(|&b| b == 0) {
        return Some(format!(
            "(バイナリファイルのため衝突マーカーを表示できません: {path})"
        ));
    }
    if bytes.len() > DIFF_CAP {
        return Some(truncate_at_line(bytes, DIFF_CAP));
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// At most this many commits are listed per worktree.
pub const COMMIT_CAP: usize = 50;

/// The commits on HEAD that the base branch lacks, newest first, capped at
/// [`COMMIT_CAP`]. Empty when HEAD is on the base.
pub fn branch_commits(dir: &Path, base: &str) -> Vec<CommitInfo> {
    let Ok(base) = resolve_commit(dir, base) else {
        return Vec::new();
    };
    let Ok(head) = resolve_commit(dir, "HEAD") else {
        return Vec::new();
    };
    let range = format!("{base}..{head}");
    // `\x1e` opens each record, `\x1f` separates its fields; the file names
    // `--name-only` prints after the header line are only counted.
    let limit = COMMIT_CAP.to_string();
    let out = run_git(
        dir,
        &[
            "-c",
            "log.showSignature=false",
            "log",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "-n",
            &limit,
            "--format=%x1e%H%x1f%h%x1f%an%x1f%ct%x1f%s",
            "--name-only",
            &range,
            "--",
        ],
    )
    .unwrap_or_default();
    parse_commit_log(&out)
}

fn parse_commit_log(text: &str) -> Vec<CommitInfo> {
    text.split('\x1e')
        .filter_map(|record| {
            let mut lines = record.lines();
            let mut fields = lines.next()?.splitn(5, '\x1f');
            let (sha, short, author, time, subject) = (
                fields.next()?,
                fields.next()?,
                fields.next()?,
                fields.next()?,
                fields.next()?,
            );
            Some(CommitInfo {
                sha: sha.to_owned(),
                short: short.to_owned(),
                subject: subject.to_owned(),
                author: author.to_owned(),
                time: time.parse().unwrap_or(0),
                files: lines.filter(|l| !l.is_empty()).count(),
                diff: String::new(),
            })
        })
        .collect()
}

/// Per-worktree memo of [`branch_commits`], so the periodic refresh re-reads
/// the log only when HEAD or the base branch moved.
#[derive(Default)]
pub struct CommitCache {
    /// worktree root -> ("<HEAD sha> <base sha>", its commits)
    entries: std::collections::HashMap<String, (String, Vec<CommitInfo>)>,
    /// How many times the log was actually read.
    #[cfg(test)]
    reads: usize,
}

impl CommitCache {
    /// The commits of `worktree_root` against `base` (none without one).
    pub fn commits(&mut self, worktree_root: &str, base: Option<&BaseRef>) -> Vec<CommitInfo> {
        let dir = Path::new(worktree_root);
        let head = run_git(dir, &["rev-parse", "--verify", "--quiet", "HEAD"])
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let Some((base, key)) = base
            .zip(head)
            .map(|(base, head)| (base, format!("{head} {}", base.sha)))
        else {
            self.entries.remove(worktree_root);
            return Vec::new();
        };
        if let Some((cached, commits)) = self.entries.get(worktree_root)
            && *cached == key
        {
            return commits.clone();
        }
        #[cfg(test)]
        {
            self.reads += 1;
        }
        let commits = branch_commits(dir, &base.sha);
        self.entries
            .insert(worktree_root.to_owned(), (key, commits.clone()));
        commits
    }
}

/// `git show` of one commit (header, message and patch), for the diff view.
pub fn commit_diff(cwd: &str, sha: &str) -> String {
    // The sha comes from our own listing; refuse anything else so it can
    // never be read as an option.
    if sha.is_empty() || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return format!("(不正なコミット指定: {sha})");
    }
    let args = [
        "-c",
        "log.showSignature=false",
        "show",
        "--format=fuller",
        "--patch",
        // `diff.noprefix` / `diff.mnemonicPrefix` would change the
        // `diff --git a/… b/…` lines the editor reads the file from.
        "--src-prefix=a/",
        "--dst-prefix=b/",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        sha,
        "--",
    ];
    match run_git_capped(Path::new(cwd), &args, DIFF_CAP) {
        Some(out) if !out.trim().is_empty() => out,
        _ => format!("(コミットを読めません: {sha})"),
    }
}

#[cfg(test)]
pub fn file_diff(cwd: &str, path: &str, mode: DiffMode) -> String {
    let base = (mode == DiffMode::VsMain)
        .then(|| resolve_base(Path::new(cwd)))
        .flatten();
    file_diff_with_base(cwd, path, mode, base.as_ref())
}

/// The file diff using the same resolved base as the worktree listing.
/// A missing explicit base never falls back to the repository's main.
pub fn file_diff_with_base(
    cwd: &str,
    path: &str,
    mode: DiffMode,
    base: Option<&BaseRef>,
) -> String {
    let dir = Path::new(cwd);
    let range = if mode == DiffMode::VsMain {
        let Some(base) = base else {
            return format!("(比較元を解決できないため差分を表示できません: {path})");
        };
        match comparison_range(dir, base) {
            Ok(range) => Some(range),
            Err(error) => return format!("({error}: {path})"),
        }
    } else {
        None
    };
    // Plain unified diff of exactly `path`: the path is a literal, not a
    // pathspec pattern, and no external diff tool or colour reformats it.
    let mut args: Vec<&str> = vec![
        "--literal-pathspecs",
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
    ];
    match mode {
        DiffMode::Unstaged => {}
        DiffMode::Staged => args.push("--cached"),
        DiffMode::VsMain => args.extend(range.as_deref()),
    }
    // A rename is only paired, and its edits shown, when both of its paths
    // are in the pathspec.
    let orig = (mode != DiffMode::Unstaged)
        .then(|| rename_source(dir, &args, path))
        .flatten();
    args.push("--");
    args.extend(orig.as_deref());
    args.push(path);
    let Some(out) = run_git_capped(dir, &args, DIFF_CAP) else {
        return format!("(Git の差分を取得できません: {path})");
    };
    if !out.trim().is_empty() {
        return out;
    }
    // Untracked file fallback: show contents as added lines.
    if mode == DiffMode::Unstaged {
        let full = dir.join(path);
        // A symlink's content is its target path (as git stores it), never
        // the file it points at, which may lie outside the repository.
        if let Ok(target) = std::fs::read_link(&full) {
            return format!(
                "new file mode 120000\n--- /dev/null\n+++ b/{path}\n@@ -0,0 +1 @@\n+{}\n",
                target.display()
            );
        }
        if let Some(preview) = read_preview(&full) {
            let lines: Vec<&str> = preview.lines().take(PREVIEW_LINES).collect();
            let mut buf = format!(
                "--- /dev/null\n+++ b/{path}\n@@ -0,0 +1,{} @@\n",
                lines.len()
            );
            for line in lines {
                buf.push('+');
                buf.push_str(line);
                buf.push('\n');
            }
            return buf;
        }
    }
    format!("(差分なし: {path})")
}

/// How much of an untracked file the preview shows: at most this many lines
/// of at most this many leading bytes, so a huge file is never read whole.
const PREVIEW_LINES: usize = 500;
const PREVIEW_BYTES: u64 = 64 * 1024;

/// The first [`PREVIEW_BYTES`] of `path` as text, or `None` if it cannot be
/// read (a directory, a missing file).
fn read_preview(path: &Path) -> Option<String> {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(PREVIEW_BYTES)
        .read_to_end(&mut bytes)
        .ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// The source path of `path` when the diff `args` (without pathspecs) pair
/// it as the destination of a rename or copy.
fn rename_source(dir: &Path, args: &[&str], path: &str) -> Option<String> {
    let mut status = args.to_vec();
    status.extend(["--name-status", "-z"]);
    let out = run_git(dir, &status)?;
    let mut entries = out.split('\0');
    while let Some(code) = entries.next() {
        if code.starts_with('R') || code.starts_with('C') {
            let (from, to) = (entries.next()?, entries.next()?);
            if to == path {
                return Some(from.to_owned());
            }
        } else {
            entries.next();
        }
    }
    None
}

struct PorcelainStatus {
    branch: String,
    ahead: usize,
    behind: usize,
    files: Vec<(String, (char, char))>,
}

/// Parses `git status --porcelain=v2 --branch -z` output. Paths are raw
/// (never C-quoted) in `-z` mode; a rename/copy record is followed by its
/// original path as a separate NUL-terminated entry.
fn parse_porcelain_v2(text: &str) -> PorcelainStatus {
    let mut branch = String::new();
    let mut ahead = 0;
    let mut behind = 0;
    let mut files = Vec::new();
    let mut entries = text.split('\0');
    while let Some(entry) = entries.next() {
        if let Some(rest) = entry.strip_prefix("# branch.head ") {
            branch = rest.trim().to_owned();
        } else if let Some(rest) = entry.strip_prefix("# branch.ab ") {
            for part in rest.split_whitespace() {
                if let Some(n) = part.strip_prefix('+') {
                    ahead = n.parse().unwrap_or(0);
                } else if let Some(n) = part.strip_prefix('-') {
                    behind = n.parse().unwrap_or(0);
                }
            }
        } else if entry.starts_with("1 ") || entry.starts_with("2 ") {
            // `1 XY sub mH mI mW hH hI path`
            // `2 XY sub mH mI mW hH hI Xscore path` + NUL + orig path
            let renamed = entry.starts_with("2 ");
            let fields = if renamed { 10 } else { 9 };
            let parts: Vec<&str> = entry.splitn(fields, ' ').collect();
            if renamed {
                entries.next();
            }
            if parts.len() == fields {
                let mut chars = parts[1].chars();
                let x = chars.next().unwrap_or('.');
                let y = chars.next().unwrap_or('.');
                files.push((parts[fields - 1].to_owned(), (x, y)));
            }
        } else if entry.starts_with("u ") {
            // `u XY sub m1 m2 m3 mW h1 h2 h3 path`: unmerged, shown in both modes.
            let parts: Vec<&str> = entry.splitn(11, ' ').collect();
            if parts.len() == 11 {
                files.push((parts[10].to_owned(), ('U', 'U')));
            }
        } else if let Some(path) = entry.strip_prefix("? ") {
            files.push((path.to_owned(), ('?', '?')));
        }
    }
    PorcelainStatus {
        branch,
        ahead,
        behind,
        files,
    }
}

/// Each file's status letter and line counts between `range`'s ends, from
/// one `git diff --raw --numstat -z`. When that fails or its records do not
/// pair up, the two gits main runs decide instead, `--numstat` for the
/// counts and `--name-status` for the letters, each failure read as no
/// output as there.
fn vs_main_changes(
    top: &Path,
    range: &str,
) -> Result<(HashMap<String, String>, HashMap<String, (usize, usize)>), String> {
    let mut failed = false;
    let changes = vs_main_changes_with(
        |args| {
            let out = run_git(top, args);
            // The combined query may fail on an older Git; successful
            // fallback queries still give a complete answer.
            if !args.contains(&"--raw") && out.is_none() {
                failed = true;
            }
            out
        },
        range,
    );
    if failed {
        Err("Git の比較差分一覧を取得できません".to_owned())
    } else {
        Ok(changes)
    }
}

/// [`vs_main_changes`] running git through `git`.
fn vs_main_changes_with(
    mut git: impl FnMut(&[&str]) -> Option<String>,
    range: &str,
) -> (HashMap<String, String>, HashMap<String, (usize, usize)>) {
    if let Some(out) = git(&[
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--raw",
        "--numstat",
        "-z",
        range,
    ]) {
        let (statuses, stats) = parse_raw_numstat(&out);
        let paired =
            statuses.len() == stats.len() && stats.keys().all(|p| statuses.contains_key(p));
        if paired && (out.is_empty() || !stats.is_empty()) {
            return (statuses, stats);
        }
    }
    let stats = parse_numstat(
        git(&[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--numstat",
            "-z",
            range,
        ])
        .unwrap_or_default()
        .split('\0'),
    );
    let statuses = parse_name_status(
        &git(&[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--name-status",
            "-z",
            range,
        ])
        .unwrap_or_default(),
    );
    (statuses, stats)
}

/// `git diff --name-status -z`: each file's status letter (`A`, `D`, `M`,
/// `R`, …) by its new path; a rename or copy carries old then new path.
fn parse_name_status(text: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let mut entries = text.split('\0');
    while let Some(code) = entries.next() {
        let Some(letter) = code.chars().next() else {
            continue;
        };
        if matches!(letter, 'R' | 'C') {
            entries.next();
        }
        if let Some(path) = entries.next() {
            map.insert(path.to_owned(), letter.to_string());
        }
    }
    map
}

/// Parses `git diff [--raw] --numstat -z`: each file's status letter (`A`,
/// `D`, `M`, `R`, …) from the `--raw` records, which come first, and its
/// added and deleted line counts from the numstat ones, both by new path.
fn parse_raw_numstat(text: &str) -> (HashMap<String, String>, HashMap<String, (usize, usize)>) {
    let mut statuses = HashMap::new();
    let mut entries = text.split('\0').peekable();
    // `:<modes> <oids> <status>` then the path, or the old and the new path
    // of a rename or copy, each its own entry.
    while let Some(raw) = entries.next_if(|entry| entry.starts_with(':')) {
        let Some(letter) = raw.rsplit(' ').next().and_then(|code| code.chars().next()) else {
            continue;
        };
        if matches!(letter, 'R' | 'C') {
            entries.next();
        }
        if let Some(path) = entries.next() {
            statuses.insert(path.to_owned(), letter.to_string());
        }
    }
    (statuses, parse_numstat(entries))
}

/// Parses `git diff --numstat -z` entries. A rename is `added\tdeleted\t`
/// followed by the old and new paths as separate entries; it is keyed by
/// the new path.
fn parse_numstat<'a>(
    mut entries: impl Iterator<Item = &'a str>,
) -> HashMap<String, (usize, usize)> {
    let mut map = HashMap::new();
    while let Some(entry) = entries.next() {
        let mut parts = entry.splitn(3, '\t');
        let (Some(a), Some(d), Some(p)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        let path = if p.is_empty() {
            entries.next();
            match entries.next() {
                Some(new) => new,
                None => continue,
            }
        } else {
            p
        };
        let added = a.parse().unwrap_or(0);
        let deleted = d.parse().unwrap_or(0);
        map.insert(path.to_owned(), (added, deleted));
    }
    map
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn parses_porcelain_v2_branch_and_files() {
        let sample = "# branch.oid 123456\0\
# branch.head feat/test\0\
# branch.ab +2 -1\0\
1 .M N... 100644 100644 100644 a b src/main.rs\0\
1 A. N... 000000 100644 100644 0 c src/new.rs\0\
? notes.txt\0\
2 R. N... 100644 100644 100644 a a R100 src/renamed name.rs\0src/orig.rs\0\
u UU N... 100644 100644 100644 100644 a b c src/conflict.rs\0";
        let parsed = parse_porcelain_v2(sample);
        assert_eq!(parsed.branch, "feat/test");
        assert_eq!(parsed.ahead, 2);
        assert_eq!(parsed.behind, 1);
        assert_eq!(parsed.files.len(), 5);
        assert_eq!(parsed.files[3], ("src/renamed name.rs".into(), ('R', '.')));
        assert_eq!(parsed.files[4], ("src/conflict.rs".into(), ('U', 'U')));
        assert_eq!(parsed.files[0], ("src/main.rs".into(), ('.', 'M')));
        assert_eq!(parsed.files[1], ("src/new.rs".into(), ('A', '.')));
        assert_eq!(parsed.files[2], ("notes.txt".into(), ('?', '?')));
    }

    #[test]
    fn vs_main_falls_back_to_numstat_and_name_status() {
        use std::cell::RefCell;
        const RAW: &str = "diff --no-ext-diff --no-textconv --raw --numstat -z b...HEAD";
        const NUMSTAT: &str = "diff --no-ext-diff --no-textconv --numstat -z b...HEAD";
        const NAMES: &str = "diff --no-ext-diff --no-textconv --name-status -z b...HEAD";
        let run = |answers: &[(&str, &str)]| {
            let asked = RefCell::new(Vec::new());
            let (statuses, stats) = vs_main_changes_with(
                |args| {
                    let args = args.join(" ");
                    let answer = answers
                        .iter()
                        .find(|(a, _)| *a == args)
                        .map(|(_, out)| (*out).to_owned());
                    asked.borrow_mut().push(args);
                    answer
                },
                "b...HEAD",
            );
            let mut statuses: Vec<_> = statuses.into_iter().collect();
            statuses.sort();
            let mut stats: Vec<_> = stats.into_iter().collect();
            stats.sort();
            (statuses, stats, asked.into_inner())
        };
        let s = |p: &str, l: &str| (p.to_owned(), l.to_owned());
        let n = |p: &str, a, d| (p.to_owned(), (a, d));

        // The combined git answers: nothing else runs.
        let raw = ":000000 100644 0 1 A\0a\0:100644 000000 1 0 D\0d\03\t0\ta\00\t2\td\0";
        let (statuses, stats, asked) = run(&[(RAW, raw)]);
        assert_eq!(statuses, [s("a", "A"), s("d", "D")]);
        assert_eq!(stats, [n("a", 3, 0), n("d", 0, 2)]);
        assert_eq!(asked, [RAW]);
        // An empty diff is an answer too.
        assert_eq!(run(&[(RAW, "")]).2, [RAW]);
        // It fails: main's two gits decide, a failed one reading as empty.
        let numstat = "3\t0\ta\00\t2\td\0";
        let (statuses, stats, asked) = run(&[(NUMSTAT, numstat), (NAMES, "A\0a\0D\0d\0")]);
        assert_eq!(statuses, [s("a", "A"), s("d", "D")]);
        assert_eq!(stats, [n("a", 3, 0), n("d", 0, 2)]);
        assert_eq!(asked, [RAW, NUMSTAT, NAMES]);
        let (statuses, stats, _) = run(&[(NUMSTAT, numstat)]);
        assert!(statuses.is_empty(), "every file then shows as M");
        assert_eq!(stats, [n("a", 3, 0), n("d", 0, 2)]);
        let (_, stats, _) = run(&[(NAMES, "A\0a\0")]);
        assert!(stats.is_empty());
        // Records that do not pair up, or an answer with no counts, are
        // asked again the old way.
        for odd in [
            ":000000 100644 0 1 A\0a\03\t0\ta\00\t2\td\0",
            "3\t0\ta\0",
            "junk",
        ] {
            let (_, stats, asked) = run(&[(RAW, odd), (NUMSTAT, numstat), (NAMES, "")]);
            assert_eq!(stats, [n("a", 3, 0), n("d", 0, 2)], "{odd:?}");
            assert_eq!(asked, [RAW, NUMSTAT, NAMES], "{odd:?}");
        }
    }

    #[test]
    fn raw_records_give_the_status_and_numstat_the_counts() {
        let sample = ":100644 100644 422c2b7 7be73ce M\0a\0\
:000000 100644 0000000 8ba3a16 A\0:colon\0\
:100644 100644 587be6b 587be6b R100\0old\0new\0\
:100644 100644 587be6b 587be6b C075\0src\0copy\0\
2\t1\ta\0-\t-\t:colon\00\t0\t\0old\0new\03\t0\t\0src\0copy\0";
        let (statuses, stats) = parse_raw_numstat(sample);
        let mut statuses: Vec<_> = statuses.into_iter().collect();
        statuses.sort();
        let s = |a: &str, b: &str| (a.to_owned(), b.to_owned());
        assert_eq!(
            statuses,
            vec![s(":colon", "A"), s("a", "M"), s("copy", "C"), s("new", "R")]
        );
        let mut stats: Vec<_> = stats.into_iter().collect();
        stats.sort();
        let n = |p: &str, a, d| (p.to_owned(), (a, d));
        assert_eq!(
            stats,
            vec![
                n(":colon", 0, 0),
                n("a", 2, 1),
                n("copy", 3, 0),
                n("new", 0, 0)
            ]
        );
        // Plain numstat has no raw records.
        let (statuses, stats) = parse_raw_numstat("1\t2\tx\0");
        assert!(statuses.is_empty());
        assert_eq!(stats.get("x"), Some(&(1, 2)));
    }

    // ── Regression tests against real temporary repositories ─────────────────

    pub(crate) struct TempRepo(pub PathBuf);

    impl Drop for TempRepo {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    pub(crate) fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success() || args.first() == Some(&"merge"),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    pub(crate) fn temp_repo(name: &str, branch: &str) -> TempRepo {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "repo-browser-{name}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q", "-b", branch]);
        git(&dir, &["config", "core.quotePath", "true"]);
        std::fs::write(dir.join("old.rs"), "fn a() {}\n").unwrap();
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-q", "-m", "init"]);
        TempRepo(dir)
    }

    fn cwd(repo: &TempRepo) -> &str {
        repo.0.to_str().unwrap()
    }

    /// The base a refresh would resolve for `dir` right now.
    fn base_of(dir: impl AsRef<Path>) -> Option<BaseRef> {
        resolve_base(dir.as_ref())
    }

    /// [`branch_commits`] against the current base; none without one.
    fn commits_of(dir: &Path) -> Vec<CommitInfo> {
        base_of(dir).map_or_else(Vec::new, |base| branch_commits(dir, &base.name))
    }

    #[test]
    fn the_base_is_resolved_once_per_repository_and_only_for_vs_main() {
        let repo = temp_repo("base-once", "main");
        let _cleanup = TempRepo(PathBuf::from(format!("{}-wt", repo.0.display())));
        let foo = add_worktree(&repo, "foo", "orch/foo");
        let mut bases = BaseRefs::default();
        for mode in [DiffMode::Unstaged, DiffMode::Staged] {
            inspect_worktree(cwd(&repo), mode, &mut bases).unwrap();
            inspect_worktree(foo.to_str().unwrap(), mode, &mut bases).unwrap();
        }
        assert_eq!(bases.resolutions, 0, "a working-tree mode needs no base");
        let main = inspect_worktree(cwd(&repo), DiffMode::VsMain, &mut bases).unwrap();
        let other = inspect_worktree(foo.to_str().unwrap(), DiffMode::VsMain, &mut bases).unwrap();
        assert_eq!(main.repo_root, other.repo_root);
        assert_eq!(bases.resolutions, 1);
        let base = bases.get(&main.repo_root, &foo);
        assert_eq!(base.as_ref().map(|b| b.name.as_str()), Some("main"));
        assert_eq!(bases.resolutions, 1);
    }

    #[test]
    fn reading_never_writes_the_index() {
        let repo = temp_repo("no-locks", "main");
        let index = repo.0.join(".git/index");
        // Same content, another mtime: `git status` refreshes the stat data
        // and writes the index back unless optional locks are off.
        std::fs::write(repo.0.join("old.rs"), "fn a() {}\n").unwrap();
        std::fs::File::options()
            .write(true)
            .open(repo.0.join("old.rs"))
            .unwrap()
            .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(3600))
            .unwrap();
        let before = std::fs::read(&index).unwrap();
        let status = [
            "status",
            "--porcelain=v2",
            "--branch",
            "-z",
            "--untracked-files=all",
        ];
        assert!(run_git(&repo.0, &status).is_some());
        assert_eq!(std::fs::read(&index).unwrap(), before, "index rewritten");
        // Porcelain `git diff` (numstat, the file diff) leaves it alone too.
        assert!(run_git(&repo.0, &["diff", "--numstat", "-z"]).is_some());
        assert!(run_git(&repo.0, &["diff", "--", "old.rs"]).is_some());
        assert_eq!(
            std::fs::read(&index).unwrap(),
            before,
            "index rewritten by diff"
        );
        // The same status without the flag does write it.
        git(&repo.0, &status);
        assert_ne!(std::fs::read(&index).unwrap(), before);
    }

    #[test]
    fn long_output_is_cut_at_a_line_break_with_a_note() {
        let text = truncate_at_line(b"one\ntwo\nthree\n".to_vec(), 9);
        assert_eq!(
            text,
            "one\ntwo\n(差分が 0 MiB を超えたため、以降を省略しました)\n"
        );
        // A first line longer than the cap is cut inside it.
        let text = truncate_at_line(b"abcdef".to_vec(), 3);
        assert!(text.starts_with("abc\n("), "{text}");
    }

    #[test]
    fn huge_commit_and_file_diffs_are_capped() {
        let repo = temp_repo("huge-diff", "main");
        git(&repo.0, &["checkout", "-q", "-b", "feature"]);
        let body: String = (0..400_000).map(|i| format!("line {i:08}\n")).collect();
        assert!(body.len() > DIFF_CAP + DIFF_CAP / 2);
        commit_file(&repo.0, "big.txt", &body);
        let check = |diff: &str| {
            assert!(diff.len() <= DIFF_CAP + 200, "{} bytes", diff.len());
            let mut lines = diff.lines().rev();
            assert!(
                lines.next().unwrap().contains("2 MiB を超えた"),
                "{}",
                &diff[diff.len() - 200..]
            );
            let last = lines.next().unwrap();
            assert!(
                last.len() == "+line 00000000".len() && last.starts_with("+line "),
                "{last}"
            );
        };
        let sha = commits_of(&repo.0)[0].sha.clone();
        check(&commit_diff(cwd(&repo), &sha));
        check(&file_diff(cwd(&repo), "big.txt", DiffMode::VsMain));
        // A diff under the cap is passed through whole.
        std::fs::write(
            repo.0.join("big.txt"),
            body.replace("line 00000003", "changed"),
        )
        .unwrap();
        let small = file_diff(cwd(&repo), "big.txt", DiffMode::Unstaged);
        assert!(
            small.contains("+changed") && !small.contains("MiB"),
            "{small}"
        );
    }

    #[test]
    fn staged_rename_uses_new_path_and_shows_diff() {
        let repo = temp_repo("rename", "main");
        git(&repo.0, &["mv", "old.rs", "new.rs"]);
        let info =
            inspect_worktree(cwd(&repo), DiffMode::Staged, &mut BaseRefs::default()).unwrap();
        let paths: Vec<&str> = info.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, vec!["new.rs"]);
        let diff = file_diff(cwd(&repo), "new.rs", DiffMode::Staged);
        assert!(!diff.starts_with("(差分なし"), "{diff}");
    }

    #[test]
    fn quoted_non_ascii_path_is_decoded() {
        let repo = temp_repo("quote", "main");
        std::fs::write(repo.0.join("日本語.txt"), "こんにちは\n").unwrap();
        std::fs::write(repo.0.join("old.rs"), "fn b() {}\n").unwrap();
        let info =
            inspect_worktree(cwd(&repo), DiffMode::Unstaged, &mut BaseRefs::default()).unwrap();
        let paths: Vec<&str> = info.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, vec!["old.rs", "日本語.txt"]);
        let diff = file_diff(cwd(&repo), "日本語.txt", DiffMode::Unstaged);
        assert!(diff.contains("+こんにちは"), "{diff}");
    }

    #[test]
    fn a_directory_outside_any_repository_is_not_a_worktree() {
        let dir = scratch_dir("not-a-repo");
        let mut bases = BaseRefs::default();
        assert!(inspect_worktree(cwd(&dir), DiffMode::Unstaged, &mut bases).is_none());
        let gone = dir.0.join("missing");
        assert!(inspect_worktree(gone.to_str().unwrap(), DiffMode::Unstaged, &mut bases).is_none());
        // A bare repository has no work tree to inspect.
        let seed = temp_repo("bare-seed", "main");
        let bare = dir.0.join("r.git");
        git(
            &dir.0,
            &["clone", "-q", "--bare", cwd(&seed), bare.to_str().unwrap()],
        );
        assert!(inspect_worktree(bare.to_str().unwrap(), DiffMode::Unstaged, &mut bases).is_none());
    }

    #[test]
    fn worktree_info_names_the_repository_and_canonical_roots() {
        let repo = temp_repo("names", "main");
        let _cleanup = TempRepo(PathBuf::from(format!("{}-wt", repo.0.display())));
        let foo = add_worktree(&repo, "foo", "orch/foo");
        std::fs::create_dir_all(foo.join("a b")).unwrap();
        let info = inspect_worktree(
            foo.join("a b").to_str().unwrap(),
            DiffMode::Unstaged,
            &mut BaseRefs::default(),
        )
        .unwrap();
        assert_eq!(info.repo_root, canonical_or_raw(&repo.0));
        assert_eq!(
            info.repo_name,
            repo.0.file_name().unwrap().to_string_lossy()
        );
        assert_eq!(info.worktree_root, canonical_or_raw(&foo));
        assert_eq!(info.branch, "orch/foo");
    }

    #[test]
    fn top_and_common_dir_falls_back_to_one_call_each() {
        use std::cell::RefCell;
        const BOTH: &str = "rev-parse --show-toplevel --git-common-dir";
        const TOP: &str = "rev-parse --show-toplevel";
        const COMMON: &str = "rev-parse --git-common-dir";
        // A fake git answering each argument list from `answers` (a missing
        // one fails), recording what was asked.
        let run = |answers: &[(&str, &str)]| {
            let asked = RefCell::new(Vec::new());
            let result = top_and_common_dir_with(|args| {
                let args = args.join(" ");
                let answer = answers
                    .iter()
                    .find(|(a, _)| *a == args)
                    .map(|(_, out)| (*out).to_owned());
                asked.borrow_mut().push(args);
                answer
            });
            (result, asked.into_inner())
        };
        let some =
            |top: &str, common: Option<&str>| Some((top.to_owned(), common.map(str::to_owned)));

        // The combined call answers: nothing else runs.
        let (result, asked) = run(&[(BOTH, "/w\n/r/.git\n")]);
        assert_eq!(result, some("/w", Some("/r/.git")));
        assert_eq!(asked, [BOTH]);
        // It fails: the two calls decide, each failure as main treats it.
        let (result, asked) = run(&[(TOP, "/w\n"), (COMMON, ".git\n")]);
        assert_eq!(result, some("/w", Some(".git")));
        assert_eq!(asked, [BOTH, TOP, COMMON]);
        assert_eq!(run(&[(TOP, "/w\n")]).0, some("/w", None));
        assert_eq!(run(&[(COMMON, ".git\n")]).0, None);
        // Unexpected answers (not two lines, no absolute top level, an empty
        // common dir) are asked again one at a time.
        for odd in ["/a\nb\n/r/.git\n", "x\n/r/.git\n", "/w\n\n", "/w\n"] {
            let (result, asked) = run(&[(BOTH, odd), (TOP, "/w\n"), (COMMON, "/r/.git\n")]);
            assert_eq!(result, some("/w", Some("/r/.git")), "{odd:?}");
            assert_eq!(asked, [BOTH, TOP, COMMON], "{odd:?}");
        }
    }

    #[test]
    fn a_worktree_whose_path_holds_a_line_break_is_inspected() {
        let root = scratch_dir("newline");
        let seed = temp_repo("newline-seed", "main");
        let odd = root.0.join("a\nb ");
        git(&root.0, &["clone", "-q", cwd(&seed), odd.to_str().unwrap()]);
        let info = inspect_worktree(
            odd.to_str().unwrap(),
            DiffMode::Unstaged,
            &mut BaseRefs::default(),
        )
        .unwrap();
        // `git rev-parse` output is trimmed, the top level's trailing space
        // with it, so the status cannot run there and lists nothing.
        assert_eq!(
            info.worktree_root,
            format!("{}/a\nb", canonical_or_raw(&root.0))
        );
        assert_eq!(info.repo_name, "a\nb ");
        assert_eq!(info.repo_root, canonical_or_raw(&odd));
        assert_eq!(info.branch, "main");
        assert!(info.files.is_empty());
    }

    #[test]
    fn repo_root_from_subdirectory_matches_toplevel() {
        let repo = temp_repo("subdir", "main");
        let sub = repo.0.join("a/b");
        std::fs::create_dir_all(&sub).unwrap();
        let top =
            inspect_worktree(cwd(&repo), DiffMode::Unstaged, &mut BaseRefs::default()).unwrap();
        let nested = inspect_worktree(
            sub.to_str().unwrap(),
            DiffMode::Unstaged,
            &mut BaseRefs::default(),
        )
        .unwrap();
        assert_eq!(nested.repo_root, top.repo_root);
        assert_eq!(nested.repo_root, canonical_or_raw(&repo.0));
    }

    #[test]
    fn untracked_directory_lists_its_files() {
        let repo = temp_repo("untracked", "main");
        std::fs::create_dir_all(repo.0.join("new-dir")).unwrap();
        std::fs::write(repo.0.join("new-dir/x.rs"), "fn x() {}\n").unwrap();
        let info =
            inspect_worktree(cwd(&repo), DiffMode::Unstaged, &mut BaseRefs::default()).unwrap();
        let paths: Vec<&str> = info.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, vec!["new-dir/x.rs"]);
        let diff = file_diff(cwd(&repo), "new-dir/x.rs", DiffMode::Unstaged);
        assert!(diff.contains("+fn x() {}"), "{diff}");
    }

    #[test]
    fn unmerged_conflict_file_is_listed() {
        let repo = temp_repo("unmerged", "main");
        git(&repo.0, &["checkout", "-q", "-b", "other"]);
        std::fs::write(repo.0.join("old.rs"), "fn other() {}\n").unwrap();
        git(&repo.0, &["commit", "-q", "-am", "other"]);
        git(&repo.0, &["checkout", "-q", "main"]);
        std::fs::write(repo.0.join("old.rs"), "fn mine() {}\n").unwrap();
        git(&repo.0, &["commit", "-q", "-am", "mine"]);
        git(&repo.0, &["merge", "-q", "other"]);
        for mode in [DiffMode::Unstaged, DiffMode::Staged] {
            let info = inspect_worktree(cwd(&repo), mode, &mut BaseRefs::default()).unwrap();
            let paths: Vec<&str> = info.files.iter().map(|f| f.path.as_str()).collect();
            assert_eq!(paths, vec!["old.rs"], "{mode:?}");
            assert_eq!(info.files[0].status, "U", "{mode:?}");
        }
    }

    #[test]
    fn vs_main_works_when_default_branch_is_master() {
        let repo = temp_repo("master", "master");
        git(&repo.0, &["checkout", "-q", "-b", "feature"]);
        std::fs::write(repo.0.join("old.rs"), "fn changed() {}\n").unwrap();
        git(&repo.0, &["commit", "-q", "-am", "change"]);
        let info =
            inspect_worktree(cwd(&repo), DiffMode::VsMain, &mut BaseRefs::default()).unwrap();
        let paths: Vec<&str> = info.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, vec!["old.rs"]);
        let diff = file_diff(cwd(&repo), "old.rs", DiffMode::VsMain);
        assert!(diff.contains("+fn changed() {}"), "{diff}");
    }

    #[test]
    fn vs_main_without_base_branch_says_so() {
        let repo = temp_repo("nobase", "trunk");
        let info =
            inspect_worktree(cwd(&repo), DiffMode::VsMain, &mut BaseRefs::default()).unwrap();
        assert!(info.files.is_empty());
        let note = info.note.expect("a note explaining the empty list");
        assert!(note.contains("比較元ブランチ"), "{note}");
        // A repo that has a base has no note.
        let repo = temp_repo("withbase", "main");
        assert_eq!(
            inspect_worktree(cwd(&repo), DiffMode::VsMain, &mut BaseRefs::default())
                .unwrap()
                .note,
            None
        );
    }

    fn scratch_dir(name: &str) -> TempRepo {
        let repo = temp_repo(name, "main");
        let _ = std::fs::remove_dir_all(&repo.0);
        std::fs::create_dir_all(&repo.0).unwrap();
        repo
    }

    #[test]
    fn bare_repos_in_one_directory_stay_separate() {
        let root = scratch_dir("bare");
        let mut roots = Vec::new();
        for name in ["a", "b"] {
            let seed = temp_repo(&format!("seed-{name}"), "main");
            let bare = root.0.join(format!("{name}.git"));
            git(
                &root.0,
                &["clone", "-q", "--bare", cwd(&seed), bare.to_str().unwrap()],
            );
            let wt = root.0.join(format!("{name}-wt"));
            git(
                &bare,
                &["worktree", "add", "-q", "-b", "w", wt.to_str().unwrap()],
            );
            let info = inspect_worktree(
                wt.to_str().unwrap(),
                DiffMode::Unstaged,
                &mut BaseRefs::default(),
            )
            .unwrap();
            assert_eq!(info.repo_name, name);
            roots.push(info.repo_root);
        }
        assert_ne!(roots[0], roots[1]);
    }

    #[test]
    fn submodules_stay_separate_repos() {
        let sup = temp_repo("super", "main");
        let mut roots = Vec::new();
        for name in ["s1", "s2"] {
            let seed = temp_repo(&format!("sub-{name}"), "main");
            git(
                &sup.0,
                &[
                    "-c",
                    "protocol.file.allow=always",
                    "submodule",
                    "add",
                    "-q",
                    cwd(&seed),
                    name,
                ],
            );
            let info = inspect_worktree(
                sup.0.join(name).to_str().unwrap(),
                DiffMode::Unstaged,
                &mut BaseRefs::default(),
            )
            .unwrap();
            assert_eq!(info.repo_name, name);
            roots.push(info.repo_root);
        }
        assert_ne!(roots[0], roots[1]);
    }

    #[test]
    fn diff_relative_config_does_not_change_paths() {
        let repo = temp_repo("relative", "main");
        git(&repo.0, &["config", "diff.relative", "true"]);
        std::fs::create_dir_all(repo.0.join("sub")).unwrap();
        std::fs::write(repo.0.join("sub/x.rs"), "fn x() {}\n").unwrap();
        git(&repo.0, &["add", "."]);
        git(&repo.0, &["commit", "-q", "-m", "sub"]);
        git(&repo.0, &["checkout", "-q", "-b", "feature"]);
        std::fs::write(repo.0.join("old.rs"), "fn changed() {}\n").unwrap();
        std::fs::write(repo.0.join("sub/x.rs"), "fn y() {}\n").unwrap();
        let sub = repo.0.join("sub");
        let info = inspect_worktree(
            sub.to_str().unwrap(),
            DiffMode::Unstaged,
            &mut BaseRefs::default(),
        )
        .unwrap();
        let got: Vec<(&str, usize)> = info
            .files
            .iter()
            .map(|f| (f.path.as_str(), f.added))
            .collect();
        assert_eq!(got, vec![("old.rs", 1), ("sub/x.rs", 1)]);
        git(&repo.0, &["commit", "-q", "-am", "change"]);
        let info = inspect_worktree(
            sub.to_str().unwrap(),
            DiffMode::VsMain,
            &mut BaseRefs::default(),
        )
        .unwrap();
        let paths: Vec<&str> = info.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, vec!["old.rs", "sub/x.rs"]);
        let diff = file_diff(&info.worktree_root, "old.rs", DiffMode::VsMain);
        assert!(diff.contains("+fn changed() {}"), "{diff}");
    }

    #[test]
    fn untracked_symlink_shows_the_link_not_its_target() {
        let repo = temp_repo("symlink", "main");
        let outside = scratch_dir("symlink-target");
        let secret = outside.0.join("secret.txt");
        std::fs::write(&secret, "TOP-SECRET\n").unwrap();
        std::os::unix::fs::symlink(&secret, repo.0.join("link")).unwrap();
        let diff = file_diff(cwd(&repo), "link", DiffMode::Unstaged);
        assert!(!diff.contains("TOP-SECRET"), "{diff}");
        assert!(diff.contains(&format!("+{}", secret.display())), "{diff}");
    }

    #[test]
    fn selected_path_is_matched_literally() {
        let repo = temp_repo("literal", "main");
        std::fs::write(repo.0.join("a[1].rs"), "one\n").unwrap();
        std::fs::write(repo.0.join("a1.rs"), "one\n").unwrap();
        git(&repo.0, &["add", "."]);
        git(&repo.0, &["commit", "-q", "-m", "files"]);
        std::fs::write(repo.0.join("a[1].rs"), "bracket\n").unwrap();
        std::fs::write(repo.0.join("a1.rs"), "plain\n").unwrap();
        git(&repo.0, &["add", "."]);
        for mode in [DiffMode::Staged, DiffMode::VsMain] {
            if mode == DiffMode::VsMain {
                git(&repo.0, &["checkout", "-q", "-b", "feature"]);
                git(&repo.0, &["commit", "-q", "-m", "change"]);
            }
            let diff = file_diff(cwd(&repo), "a[1].rs", mode);
            assert!(diff.contains("+bracket"), "{mode:?}: {diff}");
            assert!(!diff.contains("a1.rs"), "{mode:?}: {diff}");
        }
        std::fs::write(repo.0.join("a[1].rs"), "again\n").unwrap();
        std::fs::write(repo.0.join("a1.rs"), "again\n").unwrap();
        let diff = file_diff(cwd(&repo), "a[1].rs", DiffMode::Unstaged);
        assert!(diff.contains("+again"), "{diff}");
        assert!(!diff.contains("a1.rs"), "{diff}");
    }

    #[test]
    fn user_diff_config_does_not_reformat_the_body() {
        let repo = temp_repo("extdiff", "main");
        git(
            &repo.0,
            &["config", "diff.external", "sh -c 'echo EXTERNAL' --"],
        );
        git(&repo.0, &["config", "color.diff", "always"]);
        std::fs::write(repo.0.join("old.rs"), "fn b() {}\n").unwrap();
        let diff = file_diff(cwd(&repo), "old.rs", DiffMode::Unstaged);
        assert!(!diff.contains("EXTERNAL"), "{diff}");
        assert!(!diff.contains('\x1b'), "{diff:?}");
        assert!(diff.lines().any(|l| l == "+fn b() {}"), "{diff}");
    }

    #[test]
    fn edited_rename_diff_shows_the_edits_not_a_new_file() {
        let repo = temp_repo("rename-edit", "main");
        let body = "a\nb\nc\nd\ne\nf\ng\nh\n";
        std::fs::write(repo.0.join("old.rs"), body).unwrap();
        git(&repo.0, &["commit", "-q", "-am", "body"]);
        git(&repo.0, &["checkout", "-q", "-b", "feature"]);
        git(&repo.0, &["mv", "old.rs", "new.rs"]);
        std::fs::write(repo.0.join("new.rs"), body.replace("d\n", "D\n")).unwrap();
        git(&repo.0, &["add", "."]);
        let check = |diff: &str| {
            assert!(diff.contains("rename from old.rs"), "{diff}");
            assert!(diff.contains("-d\n") && diff.contains("+D\n"), "{diff}");
            assert!(!diff.contains("+a\n"), "{diff}");
        };
        check(&file_diff(cwd(&repo), "new.rs", DiffMode::Staged));
        git(&repo.0, &["commit", "-q", "-m", "rename"]);
        check(&file_diff(cwd(&repo), "new.rs", DiffMode::VsMain));
    }

    #[test]
    fn untracked_preview_reads_a_bounded_prefix() {
        let repo = temp_repo("big-untracked", "main");
        let line = "x".repeat(4 * 1024 * 1024);
        std::fs::write(repo.0.join("huge.log"), format!("{line}\nsecond\n")).unwrap();
        let diff = file_diff(cwd(&repo), "huge.log", DiffMode::Unstaged);
        assert!(diff.len() <= 80 * 1024, "{} bytes", diff.len());
        assert!(diff.starts_with("--- /dev/null"), "{}", &diff[..80]);
    }

    // ── Every worktree of a repository, and merge-conflict prediction ────────

    /// A worktree of `repo` on a new `branch`, at `<repo>-wt/<name>` the way
    /// orchestration workers lay theirs out.
    pub(crate) fn add_worktree(repo: &TempRepo, name: &str, branch: &str) -> PathBuf {
        let path = PathBuf::from(format!("{}-wt/{name}", repo.0.display()));
        git(
            &repo.0,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                branch,
                path.to_str().unwrap(),
            ],
        );
        path
    }

    pub(crate) fn commit_file(dir: &Path, file: &str, body: &str) {
        std::fs::write(dir.join(file), body).unwrap();
        git(dir, &["add", "."]);
        git(dir, &["commit", "-q", "-m", file]);
    }

    #[test]
    fn worktree_list_skips_bare_and_prunable_entries() {
        let text = "worktree /r.git\nbare\n\n\
                    worktree /r-wt/a\nHEAD 1\nbranch refs/heads/a\n\n\
                    worktree /r-wt/gone\nHEAD 2\ndetached\nprunable gitdir file points to non-existent location\n\n\
                    worktree /r-wt/locked\nHEAD 3\nbranch refs/heads/l\nlocked\n";
        assert_eq!(parse_worktree_list(text), vec!["/r-wt/a", "/r-wt/locked"]);
    }

    #[test]
    fn every_worktree_of_the_repo_is_listed() {
        let repo = temp_repo("wtlist", "main");
        let wt_root = PathBuf::from(format!("{}-wt", repo.0.display()));
        let _cleanup = TempRepo(wt_root);
        let foo = add_worktree(&repo, "foo", "orch/foo");
        let gone = add_worktree(&repo, "gone", "orch/gone");
        std::fs::remove_dir_all(&gone).unwrap();
        let listed = list_worktrees(cwd(&repo));
        assert_eq!(
            listed,
            vec![canonical_or_raw(&repo.0), canonical_or_raw(&foo)],
            "the removed worktree is prunable and left out"
        );
        // Listed the same way from inside the other worktree.
        assert_eq!(list_worktrees(foo.to_str().unwrap()), listed);
        let info = inspect_worktree(
            foo.to_str().unwrap(),
            DiffMode::Unstaged,
            &mut BaseRefs::default(),
        )
        .unwrap();
        assert_eq!(info.branch, "orch/foo");
        assert_eq!(info.worktree_root, listed[1]);
    }

    #[test]
    fn branch_conflicting_with_main_reports_the_paths() {
        let repo = temp_repo("merge-conflict", "main");
        let _cleanup = TempRepo(PathBuf::from(format!("{}-wt", repo.0.display())));
        let wt = add_worktree(&repo, "foo", "orch/foo");
        commit_file(&wt, "old.rs", "fn theirs() {}\n");
        commit_file(&wt, "only-here.rs", "fn new() {}\n");
        commit_file(&repo.0, "old.rs", "fn ours() {}\n");
        let mut predictions = MergePredictions::default();
        let root = canonical_or_raw(&wt);
        assert_eq!(
            predictions.predict(&root, "orch/foo", base_of(&root).as_ref()),
            Some(vec!["old.rs".to_owned()])
        );
        // The base worktree itself has nothing to predict.
        assert_eq!(
            predictions.predict(cwd(&repo), "main", base_of(cwd(&repo)).as_ref()),
            None
        );
    }

    #[test]
    fn clean_branch_is_reported_clean() {
        let repo = temp_repo("merge-clean", "main");
        let _cleanup = TempRepo(PathBuf::from(format!("{}-wt", repo.0.display())));
        let wt = add_worktree(&repo, "foo", "orch/foo");
        commit_file(&wt, "new.rs", "fn new() {}\n");
        commit_file(&repo.0, "old.rs", "fn moved_on() {}\n");
        let mut predictions = MergePredictions::default();
        assert_eq!(
            predictions.predict(
                &canonical_or_raw(&wt),
                "orch/foo",
                base_of(canonical_or_raw(&wt)).as_ref()
            ),
            Some(Vec::new())
        );
    }

    #[test]
    fn prediction_is_cached_until_a_commit_moves() {
        let repo = temp_repo("merge-cache", "main");
        let _cleanup = TempRepo(PathBuf::from(format!("{}-wt", repo.0.display())));
        let wt = add_worktree(&repo, "foo", "orch/foo");
        commit_file(&wt, "old.rs", "fn theirs() {}\n");
        let root = canonical_or_raw(&wt);
        let mut predictions = MergePredictions::default();
        let clean = predictions.predict(&root, "orch/foo", base_of(&root).as_ref());
        assert_eq!(clean, Some(Vec::new()));
        // Uncommitted edits move neither commit: still cached.
        std::fs::write(wt.join("old.rs"), "dirty\n").unwrap();
        assert_eq!(
            predictions.predict(&root, "orch/foo", base_of(&root).as_ref()),
            clean
        );
        assert_eq!(predictions.runs, 1);
        // The base moving (main commits a clashing change) recomputes it.
        commit_file(&repo.0, "old.rs", "fn ours() {}\n");
        assert_eq!(
            predictions.predict(&root, "orch/foo", base_of(&root).as_ref()),
            Some(vec!["old.rs".to_owned()])
        );
        assert_eq!(predictions.runs, 2);
        assert_eq!(
            predictions.predict(&root, "orch/foo", base_of(&root).as_ref()),
            Some(vec!["old.rs".to_owned()])
        );
        assert_eq!(predictions.runs, 2);
        // So does HEAD moving.
        git(&wt, &["checkout", "-q", "--", "old.rs"]);
        commit_file(&wt, "more.rs", "x\n");
        predictions.predict(&root, "orch/foo", base_of(&root).as_ref());
        assert_eq!(predictions.runs, 3);
    }

    #[test]
    fn an_unreadable_head_commit_is_not_predicted_or_cached() {
        let repo = temp_repo("merge-missing", "main");
        let _cleanup = TempRepo(PathBuf::from(format!("{}-wt", repo.0.display())));
        let wt = add_worktree(&repo, "foo", "orch/foo");
        commit_file(&wt, "old.rs", "fn theirs() {}\n");
        commit_file(&repo.0, "old.rs", "fn ours() {}\n");
        let root = canonical_or_raw(&wt);
        let out = Command::new("git")
            .arg("-C")
            .arg(&wt)
            .args(["rev-parse", "HEAD"])
            .output()
            .unwrap();
        let sha = String::from_utf8(out.stdout).unwrap().trim().to_owned();
        let object = repo.0.join(".git/objects").join(&sha[..2]).join(&sha[2..]);
        let aside = object.with_extension("aside");
        std::fs::rename(&object, &aside).unwrap();
        let mut predictions = MergePredictions::default();
        assert_eq!(
            predictions.predict(&root, "orch/foo", base_of(&root).as_ref()),
            None
        );
        // Once the object is back, the conflict shows: nothing was cached.
        std::fs::rename(&aside, &object).unwrap();
        assert_eq!(
            predictions.predict(&root, "orch/foo", base_of(&root).as_ref()),
            Some(vec!["old.rs".to_owned()])
        );
    }

    /// A repository whose `orch/foo` worktree conflicts with main on
    /// `old.rs` and adds `only-here.rs`, predicted once: (repo, worktree
    /// root, predictions).
    fn predicted_conflict(name: &str) -> (TempRepo, TempRepo, String, MergePredictions) {
        let repo = temp_repo(name, "main");
        let cleanup = TempRepo(PathBuf::from(format!("{}-wt", repo.0.display())));
        let wt = add_worktree(&repo, "foo", "orch/foo");
        commit_file(&wt, "old.rs", "fn theirs() {}\n");
        commit_file(&wt, "only-here.rs", "fn new() {}\n");
        commit_file(&repo.0, "old.rs", "fn ours() {}\n");
        let root = canonical_or_raw(&wt);
        let mut predictions = MergePredictions::default();
        assert_eq!(
            predictions.predict(&root, "orch/foo", base_of(&root).as_ref()),
            Some(vec!["old.rs".to_owned()])
        );
        (repo, cleanup, root, predictions)
    }

    fn porcelain_status(dir: &Path) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["status", "--porcelain"])
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap()
    }

    #[test]
    fn the_merged_tree_shows_the_conflict_markers_without_touching_the_worktree() {
        let (_repo, _wt, root, predictions) = predicted_conflict("merge-preview");
        let tree = predictions.tree(&root).unwrap().to_owned();
        assert!(is_object_id(&tree), "{tree}");
        let dir = Path::new(&root);
        let merged = merge_preview(dir, &tree, b"old.rs").unwrap();
        for part in [
            "<<<<<<< ",
            "fn ours() {}",
            "=======",
            "fn theirs() {}",
            ">>>>>>> ",
        ] {
            assert!(merged.contains(part), "{part} missing from {merged:?}");
        }
        // A file only the branch changed merges cleanly into the tree.
        assert_eq!(
            merge_preview(dir, &tree, b"only-here.rs").unwrap(),
            "fn new() {}\n"
        );
        let absent = merge_preview(dir, &tree, b"nowhere.rs").unwrap();
        assert!(absent.contains("ありません"), "{absent}");
        // Reading it is read-only.
        assert_eq!(porcelain_status(dir), "");
        // An id that is no object id is never handed to git.
        assert_eq!(merge_preview(dir, "--output=x", b"old.rs"), None);
        assert_eq!(merge_preview(dir, "HEAD", b"old.rs"), None);
    }

    #[test]
    fn a_pruned_merged_tree_reads_as_none_and_is_forgotten_on_request() {
        let (repo, _wt, root, mut predictions) = predicted_conflict("merge-pruned");
        let tree = predictions.tree(&root).unwrap().to_owned();
        let object = repo
            .0
            .join(".git/objects")
            .join(&tree[..2])
            .join(&tree[2..]);
        std::fs::remove_file(&object).unwrap();
        assert_eq!(merge_preview(Path::new(&root), &tree, b"old.rs"), None);
        predictions.forget(&root);
        assert_eq!(predictions.tree(&root), None);
        // Predicting again writes the same tree back.
        predictions.predict(&root, "orch/foo", base_of(&root).as_ref());
        assert_eq!(predictions.tree(&root), Some(tree.as_str()));
        assert!(merge_preview(Path::new(&root), &tree, b"old.rs").is_some());
        assert_eq!(predictions.runs, 2);
    }

    #[test]
    fn a_clean_merge_keeps_its_tree_too() {
        let repo = temp_repo("merge-clean-tree", "main");
        let _cleanup = TempRepo(PathBuf::from(format!("{}-wt", repo.0.display())));
        let wt = add_worktree(&repo, "foo", "orch/foo");
        commit_file(&wt, "new.rs", "fn new() {}\n");
        let root = canonical_or_raw(&wt);
        let mut predictions = MergePredictions::default();
        assert_eq!(
            predictions.predict(&root, "orch/foo", base_of(&root).as_ref()),
            Some(Vec::new())
        );
        let tree = predictions.tree(&root).unwrap();
        assert_eq!(
            merge_preview(Path::new(&root), tree, b"new.rs").unwrap(),
            "fn new() {}\n"
        );
    }

    /// Commits `body` at the path `raw` (any bytes) without the file on disk,
    /// which a file system such as APFS would refuse to name.
    fn commit_raw_path(dir: &Path, raw: &[u8], body: &str) {
        use std::io::Write;
        use std::os::unix::ffi::OsStrExt;
        let mut hash = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["hash-object", "-w", "--stdin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        hash.stdin
            .take()
            .unwrap()
            .write_all(body.as_bytes())
            .unwrap();
        let oid = String::from_utf8(hash.wait_with_output().unwrap().stdout).unwrap();
        let mut info = format!("100644,{},", oid.trim()).into_bytes();
        info.extend_from_slice(raw);
        let status = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["update-index", "--add", "--cacheinfo"])
            .arg(std::ffi::OsStr::from_bytes(&info))
            .status()
            .unwrap();
        assert!(status.success());
        git(dir, &["commit", "-q", "-m", "raw"]);
    }

    #[test]
    fn a_conflicted_name_that_is_not_utf8_is_read_as_git_named_it() {
        let repo = temp_repo("merge-raw-name", "main");
        let _cleanup = TempRepo(PathBuf::from(format!("{}-wt", repo.0.display())));
        let wt = add_worktree(&repo, "foo", "orch/foo");
        let raw = b"bad\xffname.rs";
        commit_raw_path(&wt, raw, "fn theirs() {}\n");
        commit_raw_path(&repo.0, raw, "fn ours() {}\n");
        // A UTF-8 name that the lossy reading of `raw` would turn into.
        commit_raw_path(&wt, "bad\u{fffd}name.rs".as_bytes(), "decoy\n");
        let root = canonical_or_raw(&wt);
        let mut predictions = MergePredictions::default();
        let conflicts = predictions
            .predict(&root, "orch/foo", base_of(&root).as_ref())
            .unwrap();
        assert_eq!(conflicts, vec![r#""bad\377name.rs""#]);
        assert_eq!(display_path(b"plain.rs"), "plain.rs");
        let back = predictions.raw_path(&root, &conflicts[0]).unwrap();
        assert_eq!(back, raw);
        let tree = predictions.tree(&root).unwrap();
        let merged = merge_preview(Path::new(&root), tree, &back).unwrap();
        assert!(
            merged.contains("fn ours() {}") && merged.contains("fn theirs() {}"),
            "{merged}"
        );
        assert!(!merged.contains("decoy"), "{merged}");
    }

    #[test]
    fn a_binary_conflict_is_a_note_and_a_huge_file_is_capped() {
        let repo = temp_repo("merge-binary", "main");
        let _cleanup = TempRepo(PathBuf::from(format!("{}-wt", repo.0.display())));
        let wt = add_worktree(&repo, "foo", "orch/foo");
        let commit_bytes = |dir: &Path, name: &str, bytes: &[u8]| {
            std::fs::write(dir.join(name), bytes).unwrap();
            git(dir, &["add", "."]);
            git(dir, &["commit", "-q", "-m", name]);
        };
        commit_bytes(&wt, "img.bin", b"\x00\x01theirs");
        commit_bytes(&repo.0, "img.bin", b"\x00\x02ours");
        // Larger than the cap on both sides, with a conflict at the top.
        let big = |side: &str| format!("{side}\n{}", "line\n".repeat(DIFF_CAP / 5 + 10));
        commit_bytes(&wt, "big.txt", big("theirs").as_bytes());
        commit_bytes(&repo.0, "big.txt", big("ours").as_bytes());
        let root = canonical_or_raw(&wt);
        let mut predictions = MergePredictions::default();
        let mut conflicts = predictions
            .predict(&root, "orch/foo", base_of(&root).as_ref())
            .unwrap();
        conflicts.sort();
        assert_eq!(conflicts, vec!["big.txt", "img.bin"]);
        let tree = predictions.tree(&root).unwrap();
        let binary = merge_preview(Path::new(&root), tree, b"img.bin").unwrap();
        assert!(binary.contains("バイナリ"), "{binary}");
        let capped = merge_preview(Path::new(&root), tree, b"big.txt").unwrap();
        assert!(capped.len() <= DIFF_CAP + 200, "{}", capped.len());
        assert!(capped.starts_with("<<<<<<< "), "{}", &capped[..40]);
        assert!(capped.trim_end().ends_with("以降を省略しました)"));
    }

    #[test]
    fn vs_main_marks_files_the_branch_deleted_or_added() {
        let repo = temp_repo("vs-main-status", "main");
        git(&repo.0, &["checkout", "-q", "-b", "feature"]);
        std::fs::remove_file(repo.0.join("old.rs")).unwrap();
        std::fs::write(repo.0.join("new.rs"), "n\n").unwrap();
        git(&repo.0, &["add", "-A"]);
        git(&repo.0, &["commit", "-q", "-m", "swap"]);
        let info =
            inspect_worktree(cwd(&repo), DiffMode::VsMain, &mut BaseRefs::default()).unwrap();
        let status = |p: &str| {
            info.files
                .iter()
                .find(|f| f.path == p)
                .map(|f| f.status.clone())
        };
        assert_eq!(status("old.rs").as_deref(), Some("D"), "{:?}", info.files);
        assert_eq!(status("new.rs").as_deref(), Some("A"), "{:?}", info.files);
    }

    #[test]
    fn vs_main_reports_every_kind_of_change() {
        let repo = temp_repo("vs-main-kinds", "main");
        // Renames are expected paired, whatever the user's config says.
        git(&repo.0, &["config", "diff.renames", "true"]);
        let lines: String = (0..20).map(|i| format!("line {i}\n")).collect();
        std::fs::write(repo.0.join("moved.rs"), &lines).unwrap();
        std::fs::write(repo.0.join("gone.rs"), "g\n").unwrap();
        std::fs::write(repo.0.join("bin.dat"), b"\x00\x01\x02").unwrap();
        git(&repo.0, &["add", "."]);
        git(&repo.0, &["commit", "-q", "-m", "base"]);
        git(&repo.0, &["checkout", "-q", "-b", "feature"]);
        git(&repo.0, &["mv", "moved.rs", ":renamed to.rs"]);
        std::fs::write(repo.0.join(":renamed to.rs"), lines.replace("line 3\n", "")).unwrap();
        std::fs::remove_file(repo.0.join("gone.rs")).unwrap();
        std::fs::write(repo.0.join("bin.dat"), b"\x00\x03").unwrap();
        std::fs::write(repo.0.join("old.rs"), "fn b() {}\nfn c() {}\n").unwrap();
        std::fs::write(repo.0.join("日本語 new.txt"), "a\nb\n").unwrap();
        git(&repo.0, &["add", "-A"]);
        git(&repo.0, &["commit", "-q", "-m", "change"]);
        let info =
            inspect_worktree(cwd(&repo), DiffMode::VsMain, &mut BaseRefs::default()).unwrap();
        let got: Vec<String> = info
            .files
            .iter()
            .map(|f| format!("{} {} +{}-{}", f.status, f.path, f.added, f.deleted))
            .collect();
        assert_eq!(
            got,
            vec![
                "R :renamed to.rs +0-1",
                "M bin.dat +0-0",
                "D gone.rs +0-1",
                "M old.rs +2-1",
                "A 日本語 new.txt +2-0",
            ]
        );
    }

    #[test]
    fn commit_diff_names_files_with_a_b_prefixes_whatever_the_config() {
        let repo = temp_repo("noprefix", "main");
        git(&repo.0, &["config", "diff.noprefix", "true"]);
        git(&repo.0, &["checkout", "-q", "-b", "feature"]);
        commit_msg_file(&repo, "x.rs", "x\n", "add x");
        let sha = run_git(&repo.0, &["rev-parse", "HEAD"]).unwrap();
        let show = commit_diff(cwd(&repo), sha.trim());
        assert!(
            show.lines().any(|l| l == "diff --git a/x.rs b/x.rs"),
            "{show}"
        );
    }

    fn commit_msg_file(repo: &TempRepo, name: &str, body: &str, msg: &str) {
        std::fs::write(repo.0.join(name), body).unwrap();
        git(&repo.0, &["add", "."]);
        git(&repo.0, &["commit", "-q", "-m", msg]);
    }

    #[test]
    fn branch_commits_lists_newest_first_with_file_counts() {
        let repo = temp_repo("commits", "main");
        git(&repo.0, &["checkout", "-q", "-b", "feature"]);
        commit_msg_file(&repo, "a.rs", "a\n", "first");
        std::fs::write(repo.0.join("b.rs"), "b\n").unwrap();
        std::fs::write(repo.0.join("old.rs"), "fn changed() {}\n").unwrap();
        git(&repo.0, &["add", "."]);
        git(&repo.0, &["commit", "-q", "-m", "second: two files"]);
        let commits = commits_of(&repo.0);
        let subjects: Vec<&str> = commits.iter().map(|c| c.subject.as_str()).collect();
        assert_eq!(subjects, vec!["second: two files", "first"]);
        assert_eq!(commits[0].files, 2);
        assert_eq!(commits[1].files, 1);
        assert_eq!(commits[0].author, "t");
        assert!(commits[0].sha.starts_with(&commits[0].short));
        assert!(commits[0].time >= commits[1].time && commits[1].time > 0);
    }

    #[test]
    fn branch_commits_is_empty_on_the_base_or_without_one() {
        let repo = temp_repo("on-base", "main");
        commit_msg_file(&repo, "a.rs", "a\n", "on main");
        assert!(commits_of(&repo.0).is_empty());
        let repo = temp_repo("no-base", "trunk");
        git(&repo.0, &["checkout", "-q", "-b", "feature"]);
        commit_msg_file(&repo, "a.rs", "a\n", "no base to compare");
        assert!(commits_of(&repo.0).is_empty());
    }

    #[test]
    fn branch_commits_is_capped() {
        let repo = temp_repo("cap", "main");
        git(&repo.0, &["checkout", "-q", "-b", "feature"]);
        for i in 0..COMMIT_CAP + 2 {
            git(
                &repo.0,
                &["commit", "-q", "--allow-empty", "-m", &format!("c{i}")],
            );
        }
        let commits = commits_of(&repo.0);
        assert_eq!(commits.len(), COMMIT_CAP);
        assert_eq!(commits[0].subject, format!("c{}", COMMIT_CAP + 1));
        assert_eq!(commits[0].files, 0);
    }

    #[test]
    fn commit_cache_rereads_only_when_head_or_base_moves() {
        let repo = temp_repo("cache", "main");
        git(&repo.0, &["checkout", "-q", "-b", "feature"]);
        commit_msg_file(&repo, "a.rs", "a\n", "one");
        let root = cwd(&repo);
        let mut cache = CommitCache::default();
        assert_eq!(cache.commits(root, base_of(root).as_ref()).len(), 1);
        assert_eq!(cache.commits(root, base_of(root).as_ref()).len(), 1);
        assert_eq!(cache.reads, 1);
        // An unstaged edit moves neither HEAD nor the base.
        std::fs::write(repo.0.join("a.rs"), "changed\n").unwrap();
        assert_eq!(cache.commits(root, base_of(root).as_ref()).len(), 1);
        assert_eq!(cache.reads, 1);
        git(&repo.0, &["commit", "-q", "-am", "two"]);
        assert_eq!(cache.commits(root, base_of(root).as_ref()).len(), 2);
        assert_eq!(cache.reads, 2);
        // The base moving (here: main gains a commit) changes the list too.
        git(&repo.0, &["checkout", "-q", "main"]);
        commit_msg_file(&repo, "m.rs", "m\n", "main moves");
        git(&repo.0, &["checkout", "-q", "feature"]);
        assert_eq!(cache.commits(root, base_of(root).as_ref()).len(), 2);
        assert_eq!(cache.reads, 3);
    }

    #[test]
    fn commit_diff_shows_the_fuller_header_and_patch() {
        let repo = temp_repo("show", "main");
        git(&repo.0, &["checkout", "-q", "-b", "feature"]);
        commit_msg_file(&repo, "a.rs", "fn shown() {}\n", "add shown");
        let commits = commits_of(&repo.0);
        let diff = commit_diff(cwd(&repo), &commits[0].sha);
        assert!(diff.contains("AuthorDate:"), "{diff}");
        assert!(diff.contains("add shown"), "{diff}");
        assert!(diff.lines().any(|l| l == "+fn shown() {}"), "{diff}");
        assert!(!diff.contains('\x1b'), "{diff:?}");
        assert!(commit_diff(cwd(&repo), "--output=x").starts_with("(不正なコミット指定"));
        assert!(commit_diff(cwd(&repo), "deadbeef").starts_with("(コミットを読めません"));
    }

    #[test]
    fn comparison_candidates_include_branches_remotes_and_commit_tags() {
        let repo = temp_repo("comparison-refs", "main");
        git(&repo.0, &["branch", "develop"]);
        git(
            &repo.0,
            &["update-ref", "refs/remotes/origin/develop", "HEAD"],
        );
        git(&repo.0, &["tag", "-a", "v1", "-m", "release"]);
        let blob = run_git(&repo.0, &["rev-parse", "HEAD:old.rs"]).unwrap();
        git(&repo.0, &["tag", "blob-only", blob.trim()]);
        let mut bases = BaseRefs::default();
        let root = canonical_or_raw(&repo.0);
        bases.get(&root, &repo.0).unwrap();
        let comparison = bases.comparisons().remove(&root).unwrap();
        assert_eq!(comparison.requested, None);
        assert_eq!(comparison.resolved.unwrap().name, "main");
        assert_eq!(comparison.error, None);
        assert_eq!(
            comparison.choices,
            [
                "refs/heads/develop",
                "refs/heads/main",
                "refs/remotes/origin/develop",
                "refs/tags/v1",
            ]
        );
    }

    #[test]
    fn custom_base_excludes_changes_already_in_the_chosen_branch() {
        let repo = temp_repo("custom-base", "main");
        git(&repo.0, &["checkout", "-q", "-b", "develop"]);
        commit_msg_file(&repo, "upstream.rs", "upstream\n", "upstream change");
        git(&repo.0, &["checkout", "-q", "-b", "feature"]);
        commit_msg_file(&repo, "feature.rs", "feature\n", "feature change");
        let automatic =
            inspect_worktree(cwd(&repo), DiffMode::VsMain, &mut BaseRefs::default()).unwrap();
        assert_eq!(automatic.files.len(), 2);
        let mut bases = BaseRefs::with_choices(Some("refs/heads/develop"), &HashMap::new());
        let custom = inspect_worktree(cwd(&repo), DiffMode::VsMain, &mut bases).unwrap();
        assert_eq!(custom.files.len(), 1);
        assert_eq!(custom.files[0].path, "feature.rs");
        assert_eq!(custom.note, None);
        let base = bases.get(&custom.repo_root, &repo.0).unwrap();
        let diff = file_diff_with_base(cwd(&repo), "feature.rs", DiffMode::VsMain, Some(&base));
        assert!(diff.contains("+feature\n"), "{diff}");
        let mut commits = CommitCache::default();
        let history = commits.commits(cwd(&repo), Some(&base));
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].subject, "feature change");
    }

    #[test]
    fn repository_choices_override_the_default_and_none_restores_auto() {
        let first = temp_repo("choice-first", "main");
        let second = temp_repo("choice-second", "main");
        for repo in [&first, &second] {
            git(&repo.0, &["branch", "develop"]);
            git(&repo.0, &["tag", "release"]);
        }
        let first_root = canonical_or_raw(&first.0);
        let second_root = canonical_or_raw(&second.0);
        let choices = HashMap::from([(second_root.clone(), None)]);
        let mut bases = BaseRefs::with_choices(Some("develop"), &choices);
        assert_eq!(bases.get(&first_root, &first.0).unwrap().name, "develop");
        assert_eq!(bases.get(&second_root, &second.0).unwrap().name, "main");
        let info = bases.comparisons();
        assert_eq!(info[&first_root].requested.as_deref(), Some("develop"));
        assert_eq!(info[&second_root].requested, None);

        let choices = HashMap::from([(second_root.clone(), Some("refs/tags/release".into()))]);
        let mut bases = BaseRefs::with_choices(Some("develop"), &choices);
        assert_eq!(bases.get(&first_root, &first.0).unwrap().name, "develop");
        assert_eq!(
            bases.get(&second_root, &second.0).unwrap().name,
            "refs/tags/release"
        );
    }

    #[test]
    fn an_invalid_explicit_base_never_falls_back_to_main() {
        let repo = temp_repo("invalid-base", "main");
        git(&repo.0, &["checkout", "-q", "-b", "feature"]);
        commit_msg_file(&repo, "feature.rs", "feature\n", "feature");
        for reference in ["missing", "--output=unexpected", "HEAD\nmain", " "] {
            let mut bases = BaseRefs::with_choices(Some(reference), &HashMap::new());
            let info = inspect_worktree(cwd(&repo), DiffMode::VsMain, &mut bases).unwrap();
            assert!(info.files.is_empty(), "{reference}");
            assert!(info.note.as_deref().unwrap().contains("比較元"));
            let comparison = bases.comparisons().remove(&info.repo_root).unwrap();
            assert_eq!(comparison.requested.as_deref(), Some(reference));
            assert_eq!(comparison.resolved, None);
            assert!(comparison.error.is_some());
            assert!(comparison.choices.contains(&"refs/heads/main".into()));
            let diff = file_diff_with_base(cwd(&repo), "feature.rs", DiffMode::VsMain, None);
            assert!(diff.contains("比較元を解決できない"), "{diff}");
        }
        assert!(!repo.0.join("unexpected").exists());
    }

    #[test]
    fn ambiguous_names_are_rejected_even_when_git_warnings_are_disabled() {
        let repo = temp_repo("ambiguous-base", "main");
        git(&repo.0, &["tag", "topic"]);
        commit_msg_file(&repo, "later.rs", "later\n", "later");
        git(&repo.0, &["branch", "topic"]);
        git(&repo.0, &["config", "core.warnAmbiguousRefs", "false"]);
        let error = resolve_commit(&repo.0, "topic").unwrap_err();
        assert!(error.contains("曖昧"), "{error}");
        let branch = resolve_commit(&repo.0, "refs/heads/topic").unwrap();
        let tag = resolve_commit(&repo.0, "refs/tags/topic").unwrap();
        assert_ne!(branch, tag);
        let mut bases = BaseRefs::with_choices(Some("topic"), &HashMap::new());
        let root = canonical_or_raw(&repo.0);
        assert!(bases.get(&root, &repo.0).is_none());
        assert!(bases.comparisons()[&root].error.is_some());
    }

    #[test]
    fn comparison_accepts_commit_expressions_and_tags_but_not_blobs() {
        let repo = temp_repo("comparison-expressions", "trunk");
        let original = resolve_commit(&repo.0, "HEAD").unwrap();
        git(&repo.0, &["tag", "-a", "release", "-m", "release"]);
        commit_msg_file(&repo, "later.rs", "later\n", "later");
        for reference in [original.as_str(), "trunk~1", "refs/tags/release"] {
            let mut bases = BaseRefs::with_choices(Some(reference), &HashMap::new());
            let info = inspect_worktree(cwd(&repo), DiffMode::VsMain, &mut bases).unwrap();
            assert_eq!(info.note, None, "{reference}");
            assert_eq!(info.files.len(), 1, "{reference}");
            assert_eq!(bases.get(&info.repo_root, &repo.0).unwrap().sha, original);
        }
        let blob = run_git(&repo.0, &["rev-parse", "HEAD:old.rs"]).unwrap();
        assert!(resolve_commit(&repo.0, blob.trim()).is_err());
        assert!(resolve_commit(&repo.0, "HEAD:old.rs").is_err());
    }

    #[test]
    fn worktree_relative_revisions_cannot_be_a_repository_wide_comparison() {
        let repo = temp_repo("relative-comparison", "main");
        let _cleanup = TempRepo(PathBuf::from(format!("{}-wt", repo.0.display())));
        let feature = add_worktree(&repo, "feature", "feature");
        commit_file(&feature, "new.rs", "new\n");
        for reference in [
            "HEAD",
            "HEAD~1",
            "HEAD^",
            "@",
            "@~1",
            "@{-1}",
            "@{upstream}",
            "ORIG_HEAD",
            "FETCH_HEAD",
            "MERGE_HEAD",
            "REBASE_HEAD",
            "REVERT_HEAD",
            "CHERRY_PICK_HEAD",
            "BISECT_HEAD",
            "AUTO_MERGE",
            "MERGE_AUTOSTASH",
            "refs/worktree/custom",
            "refs/bisect/good",
            "refs/rewritten/onto",
            "worktrees/feature/HEAD",
            "main-worktree/HEAD",
            ":/new",
        ] {
            for dir in [&repo.0, &feature] {
                let error = resolve_comparison_commit(dir, reference).unwrap_err();
                assert!(error.contains("ワークツリーに依存"), "{reference}: {error}");
            }
            let mut bases = BaseRefs::with_choices(Some(reference), &HashMap::new());
            let root = canonical_or_raw(&repo.0);
            assert!(bases.get(&root, &feature).is_none(), "{reference}");
            assert!(bases.get(&root, &repo.0).is_none(), "{reference}");
        }
        // The same commit is available through a branch expression or a
        // fully qualified shared ref, whichever worktree is inspected first.
        let expected = resolve_commit(&repo.0, "main").unwrap();
        assert_eq!(
            resolve_comparison_commit(&repo.0, "feature~1").unwrap(),
            expected
        );
        assert_eq!(
            resolve_comparison_commit(&feature, "feature~1").unwrap(),
            expected
        );
        git(&repo.0, &["branch", "ORIG_HEAD"]);
        assert_eq!(
            resolve_comparison_commit(&feature, "refs/heads/ORIG_HEAD").unwrap(),
            expected
        );
    }

    #[test]
    fn comparison_choices_are_bounded_but_an_omitted_ref_can_still_be_selected() {
        use std::io::Write;
        let repo = temp_repo("many-comparison-refs", "main");
        let sha = resolve_commit(&repo.0, "HEAD").unwrap();
        let mut child = Command::new("git")
            .arg("-C")
            .arg(&repo.0)
            .args(["update-ref", "--stdin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        for number in 0..COMPARISON_REF_CAP + 3 {
            writeln!(input, "update refs/heads/candidate-{number:04} {sha}").unwrap();
        }
        drop(input);
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let choices = comparison_refs(&repo.0).unwrap();
        assert_eq!(choices.len(), COMPARISON_REF_CAP);
        let omitted = format!("refs/heads/candidate-{:04}", COMPARISON_REF_CAP + 2);
        assert!(!choices.contains(&omitted));
        let mut bases = BaseRefs::with_choices(Some(&omitted), &HashMap::new());
        let selected = bases.get(cwd(&repo), &repo.0).unwrap();
        assert_eq!(selected.name, omitted);
        assert_eq!(selected.sha, sha);
    }

    #[test]
    fn comparison_choices_never_include_truncated_or_invalid_utf8_names() {
        let repo = temp_repo("bounded-ref-lines", "main");
        let complete = b"refs/heads/complete\0commit\0\n";
        let mut bytes = complete.to_vec();
        bytes.extend_from_slice(b"refs/heads/partial\0commit\0");
        assert_eq!(
            parse_comparison_refs(&repo.0, &bytes),
            ["refs/heads/complete"]
        );
        let mut bytes = complete.to_vec();
        bytes.extend_from_slice(b"refs/heads/invalid\xff\0commit\0\n");
        assert_eq!(
            parse_comparison_refs(&repo.0, &bytes),
            ["refs/heads/complete"]
        );
        let mut bytes = complete.to_vec();
        bytes.extend_from_slice(b"refs/heads/too-long-");
        bytes.resize(COMPARISON_REF_BYTES + 1, b'x');
        bytes.extend_from_slice(b"\0commit\0\n");
        assert_eq!(
            parse_comparison_refs(&repo.0, &bytes),
            ["refs/heads/complete"]
        );
    }

    #[test]
    fn every_comparison_uses_the_resolved_sha_after_the_named_branch_moves() {
        let repo = temp_repo("pinned-comparison", "main");
        git(&repo.0, &["branch", "develop"]);
        git(&repo.0, &["checkout", "-q", "-b", "feature"]);
        commit_msg_file(&repo, "feature.rs", "feature\n", "feature");
        let root = canonical_or_raw(&repo.0);
        let mut bases = BaseRefs::with_choices(Some("develop"), &HashMap::new());
        let base = bases.get(&root, &repo.0).unwrap();
        git(&repo.0, &["branch", "-f", "develop", "HEAD"]);
        let info = inspect_worktree(cwd(&repo), DiffMode::VsMain, &mut bases).unwrap();
        assert_eq!(info.files.len(), 1);
        assert_eq!(bases.get(&root, &repo.0).unwrap(), base);
        let diff = file_diff_with_base(cwd(&repo), "feature.rs", DiffMode::VsMain, Some(&base));
        assert!(diff.contains("+feature\n"), "{diff}");
        assert_eq!(
            CommitCache::default()
                .commits(cwd(&repo), Some(&base))
                .len(),
            1
        );
        let mut merges = MergePredictions::default();
        assert_eq!(
            merges.predict(cwd(&repo), "feature", Some(&base)),
            Some(vec![])
        );
        assert_eq!(merges.runs(), 1);
        let mut refreshed = BaseRefs::with_choices(Some("develop"), &HashMap::new());
        let new_base = refreshed.get(&root, &repo.0).unwrap();
        assert_ne!(new_base.sha, base.sha);
        assert!(
            inspect_worktree(cwd(&repo), DiffMode::VsMain, &mut refreshed)
                .unwrap()
                .files
                .is_empty()
        );
        assert_eq!(merges.predict(cwd(&repo), "feature", Some(&new_base)), None);
        assert!(merges.tree(cwd(&repo)).is_none());
    }

    #[test]
    fn unrelated_histories_and_unborn_head_are_explained_not_shown_as_clean() {
        let repo = temp_repo("unrelated-comparison", "main");
        git(&repo.0, &["checkout", "-q", "--orphan", "unrelated"]);
        git(
            &repo.0,
            &["commit", "-q", "--allow-empty", "-m", "unrelated root"],
        );
        git(&repo.0, &["checkout", "-q", "main"]);
        let mut bases = BaseRefs::with_choices(Some("unrelated"), &HashMap::new());
        let info = inspect_worktree(cwd(&repo), DiffMode::VsMain, &mut bases).unwrap();
        assert!(info.files.is_empty());
        assert!(info.note.as_deref().unwrap().contains("共通祖先"));
        let base = bases.get(&info.repo_root, &repo.0).unwrap();
        let diff = file_diff_with_base(cwd(&repo), "old.rs", DiffMode::VsMain, Some(&base));
        assert!(diff.contains("共通祖先"), "{diff}");

        git(
            &repo.0,
            &["checkout", "-q", "--orphan", "not-yet-committed"],
        );
        let info =
            inspect_worktree(cwd(&repo), DiffMode::VsMain, &mut BaseRefs::default()).unwrap();
        assert!(info.files.is_empty());
        assert!(info.note.as_deref().unwrap().contains("HEAD"));
    }

    #[test]
    fn a_failed_git_read_is_not_reported_as_a_clean_worktree() {
        let repo = temp_repo("failed-read", "main");
        std::fs::write(repo.0.join(".git/index"), "invalid index").unwrap();
        let info =
            inspect_worktree(cwd(&repo), DiffMode::Staged, &mut BaseRefs::default()).unwrap();
        assert!(info.note.as_deref().unwrap().contains("取得できません"));
        let diff = file_diff_with_base(cwd(&repo), "old.rs", DiffMode::Staged, None);
        assert!(diff.contains("Git の差分を取得できません"), "{diff}");
    }

    #[test]
    fn missing_comparison_or_head_discards_an_earlier_merge_prediction() {
        let repo = temp_repo("discard-prediction", "main");
        git(&repo.0, &["checkout", "-q", "-b", "feature"]);
        commit_msg_file(&repo, "feature.rs", "feature\n", "feature");
        let base = base_of(&repo.0).unwrap();
        let mut merges = MergePredictions::default();
        assert_eq!(
            merges.predict(cwd(&repo), "feature", Some(&base)),
            Some(vec![])
        );
        assert!(merges.tree(cwd(&repo)).is_some());
        assert_eq!(merges.predict(cwd(&repo), "feature", None), None);
        assert!(merges.tree(cwd(&repo)).is_none());
        merges.predict(cwd(&repo), "feature", Some(&base));
        assert!(merges.tree(cwd(&repo)).is_some());
        git(&repo.0, &["checkout", "-q", "--orphan", "unborn"]);
        assert_eq!(merges.predict(cwd(&repo), "unborn", Some(&base)), None);
        assert!(merges.tree(cwd(&repo)).is_none());
    }

    #[test]
    fn comparison_reads_preserve_refs_index_and_working_files() {
        let repo = temp_repo("comparison-read-only", "main");
        git(&repo.0, &["checkout", "-q", "-b", "feature"]);
        commit_msg_file(&repo, "feature.rs", "committed feature\n", "feature");
        std::fs::write(repo.0.join("old.rs"), "staged change\n").unwrap();
        git(&repo.0, &["add", "old.rs"]);
        std::fs::write(repo.0.join("old.rs"), "unstaged change\n").unwrap();
        std::fs::write(repo.0.join("untracked.rs"), "untracked change\n").unwrap();
        let state = || {
            (
                run_git(&repo.0, &["show-ref", "--head"]).unwrap(),
                [
                    ".git/HEAD",
                    ".git/index",
                    "old.rs",
                    "feature.rs",
                    "untracked.rs",
                ]
                .map(|path| std::fs::read(repo.0.join(path)).unwrap()),
            )
        };
        let before = state();
        let root = canonical_or_raw(&repo.0);
        let mut bases = BaseRefs::with_choices(Some("refs/heads/main"), &HashMap::new());
        let base = bases.get(&root, &repo.0).unwrap();
        for mode in DiffMode::ALL {
            let info = inspect_worktree(cwd(&repo), mode, &mut bases).unwrap();
            for file in info.files {
                let _ = file_diff_with_base(cwd(&repo), &file.path, mode, Some(&base));
            }
        }
        for commit in CommitCache::default().commits(cwd(&repo), Some(&base)) {
            let _ = commit_diff(cwd(&repo), &commit.sha);
        }
        assert!(
            MergePredictions::default()
                .predict(cwd(&repo), "feature", Some(&base))
                .is_some()
        );
        assert_eq!(state(), before, "review changed repository state");
    }

    #[test]
    fn diff_and_commit_previews_never_run_configured_text_converters() {
        let repo = temp_repo("no-textconv", "main");
        std::fs::write(repo.0.join(".gitattributes"), "old.rs diff=noa-preview\n").unwrap();
        git(&repo.0, &["add", ".gitattributes"]);
        git(&repo.0, &["commit", "-q", "-m", "attributes"]);
        std::fs::write(
            repo.0.join(".git/noa-textconv-test.sh"),
            "#!/bin/sh\necho invoked > .git/textconv-called\ncat \"$1\"\n",
        )
        .unwrap();
        git(
            &repo.0,
            &[
                "config",
                "diff.noa-preview.textconv",
                "sh .git/noa-textconv-test.sh",
            ],
        );
        git(&repo.0, &["checkout", "-q", "-b", "feature"]);
        std::fs::write(repo.0.join("old.rs"), "fn without_converter() {}\n").unwrap();
        for mode in DiffMode::ALL {
            if mode == DiffMode::Staged {
                git(&repo.0, &["add", "old.rs"]);
            } else if mode == DiffMode::VsMain {
                git(&repo.0, &["commit", "-q", "-m", "feature"]);
            }
            let info = inspect_worktree(cwd(&repo), mode, &mut BaseRefs::default()).unwrap();
            assert_eq!(info.note, None);
            let diff = file_diff(cwd(&repo), "old.rs", mode);
            assert!(
                diff.contains("+fn without_converter() {}"),
                "{mode:?}: {diff}"
            );
            assert!(!repo.0.join(".git/textconv-called").exists());
        }
        let sha = resolve_commit(&repo.0, "HEAD").unwrap();
        assert!(commit_diff(cwd(&repo), &sha).contains("+fn without_converter() {}"));
        assert_eq!(commits_of(&repo.0).len(), 1);
        assert!(!repo.0.join(".git/textconv-called").exists());
    }
}
