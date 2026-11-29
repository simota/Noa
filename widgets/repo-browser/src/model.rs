use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DiffMode {
    #[default]
    Unstaged,
    Staged,
    VsMain,
}

impl DiffMode {
    pub const ALL: [DiffMode; 3] = [DiffMode::Unstaged, DiffMode::Staged, DiffMode::VsMain];

    pub fn label(self) -> &'static str {
        match self {
            DiffMode::Unstaged => "Unstaged",
            DiffMode::Staged => "Staged",
            DiffMode::VsMain => "vs main",
        }
    }

    pub fn from_index(idx: usize) -> Self {
        Self::ALL.get(idx).copied().unwrap_or(DiffMode::Unstaged)
    }
}

/// A coding agent CLI the browser can start in a worktree with the review
/// prompt as its first prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentKind {
    Claude,
    Codex,
    Agy,
}

impl AgentKind {
    pub const ALL: [AgentKind; 3] = [AgentKind::Claude, AgentKind::Codex, AgentKind::Agy];

    /// The command that starts it, also its name in the UI.
    pub fn command(self) -> &'static str {
        match self {
            AgentKind::Claude => "claude",
            AgentKind::Codex => "codex",
            AgentKind::Agy => "agy",
        }
    }

    /// How the launch script execs it with the prompt in `$p` as its first
    /// prompt, so that a prompt never reads as one of its options or
    /// subcommands: Claude Code and Codex take it after `--`;
    /// Antigravity's `-i` (`--prompt-interactive`) takes the next argument as
    /// its value only when it is no option, so it is joined with `=`.
    pub fn exec_args(self) -> &'static str {
        match self {
            AgentKind::Claude => "claude -- \"$p\"",
            AgentKind::Codex => "codex -- \"$p\"",
            AgentKind::Agy => "agy \"--prompt-interactive=$p\"",
        }
    }

    /// The bytes of the argument [`exec_args`](Self::exec_args) execs the
    /// agent with for `prompt`, without its NUL.
    pub fn prompt_arg_len(self, prompt: &str) -> usize {
        let joined = match self {
            AgentKind::Agy => "--prompt-interactive=".len(),
            AgentKind::Claude | AgentKind::Codex => 0,
        };
        joined + self.prompt_text(prompt).len()
    }

    /// `prompt` as the agent is given it. Claude Code still runs a
    /// subcommand named by its prompt after `--` (`claude -- doctor`), so a
    /// one-word prompt gets a trailing line break, which no command name has.
    pub fn prompt_text(self, prompt: &str) -> String {
        let mut text = prompt.to_owned();
        if self == AgentKind::Claude && !text.contains(char::is_whitespace) {
            text.push('\n');
        }
        text
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AgentActivity {
    #[default]
    None,
    Running,
    Waiting,
    Done,
}

impl AgentActivity {
    pub fn badge(self) -> &'static str {
        match self {
            AgentActivity::None => "",
            AgentActivity::Running => "稼働中",
            AgentActivity::Waiting => "承認待ち",
            AgentActivity::Done => "完了",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneSummary {
    pub pane_id: u64,
    pub name: String,
    pub label: Option<String>,
    pub process: Option<String>,
    pub activity: AgentActivity,
    pub busy: bool,
    pub attention: bool,
    pub terminal_tail: String,
}

impl PaneSummary {
    /// The pane's process name when it is a plain shell (`/bin/zsh` and a
    /// login shell's `-zsh` included).
    pub fn plain_shell(&self) -> Option<&str> {
        let process = self.process.as_deref()?;
        let name = process.rsplit('/').next()?.trim_start_matches('-');
        noa_ipc::is_plain_shell(name).then_some(name)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedFile {
    pub path: String,
    pub status: String,
    pub added: usize,
    pub deleted: usize,
    pub diff: String,
    pub conflict_worktrees: Vec<String>,
}

/// One commit of a worktree's branch beyond its base branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitInfo {
    pub sha: String,
    pub short: String,
    pub subject: String,
    pub author: String,
    /// Author-independent commit time, seconds since the Unix epoch.
    pub time: i64,
    /// Files the commit changes.
    pub files: usize,
    /// The full `git show` text when it is already known (demo data); empty
    /// for live commits, whose diff is loaded on demand.
    pub diff: String,
}

impl CommitInfo {
    /// "a1b2c3d 件名" — the commit's one-line title.
    pub fn title(&self) -> String {
        format!("{} {}", self.short, self.subject)
    }

    /// "作者 · 3時間前 · 4 files" — the line under the title.
    pub fn detail(&self, now: i64) -> String {
        format!(
            "{} · {} · {} files",
            self.author,
            relative_age(self.time, now),
            self.files
        )
    }
}

/// How long before `now` a commit made at `time` was, in Japanese ("3時間前").
pub fn relative_age(time: i64, now: i64) -> String {
    let secs = now - time;
    if secs < 60 {
        return "たった今".into();
    }
    let (n, unit) = match secs {
        s if s < 3600 => (s / 60, "分"),
        s if s < 86_400 => (s / 3600, "時間"),
        s if s < 86_400 * 30 => (s / 86_400, "日"),
        s if s < 86_400 * 365 => (s / (86_400 * 30), "か月"),
        s => (s / (86_400 * 365), "年"),
    };
    format!("{n}{unit}前")
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Worktree {
    pub name: String,
    pub cwd: String,
    pub branch: String,
    pub ahead: usize,
    pub behind: usize,
    /// Empty for a worktree no Noa pane is in: one listed by
    /// `git worktree list` whose pane was closed.
    pub panes: Vec<PaneSummary>,
    pub files: Vec<ChangedFile>,
    /// Paths `git merge-tree` predicts would conflict when this branch is
    /// merged into the base; empty when clean or unknown.
    pub merge_conflicts: Vec<String>,
    /// Commits on HEAD that the base branch lacks, newest first.
    pub commits: Vec<CommitInfo>,
    /// Why `files` may be empty for a reason other than "no changes".
    pub note: Option<String>,
}

impl Worktree {
    pub fn primary_pane(&self) -> Option<&PaneSummary> {
        self.panes
            .iter()
            .find(|p| p.attention)
            .or_else(|| {
                self.panes
                    .iter()
                    .find(|p| p.activity == AgentActivity::Running)
            })
            .or_else(|| self.panes.first())
    }

    pub fn has_pane(&self) -> bool {
        !self.panes.is_empty()
    }

    pub fn is_merge_conflict(&self, path: &str) -> bool {
        self.merge_conflicts.iter().any(|p| p == path)
    }

    pub fn has_conflict(&self) -> bool {
        self.files.iter().any(|f| !f.conflict_worktrees.is_empty())
    }

    pub fn activity(&self) -> AgentActivity {
        if self
            .panes
            .iter()
            .any(|p| p.attention || p.activity == AgentActivity::Waiting)
        {
            AgentActivity::Waiting
        } else if self
            .panes
            .iter()
            .any(|p| p.busy || p.activity == AgentActivity::Running)
        {
            AgentActivity::Running
        } else if self.panes.iter().any(|p| p.activity == AgentActivity::Done) {
            AgentActivity::Done
        } else {
            AgentActivity::None
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repo {
    pub name: String,
    pub root: String,
    pub worktrees: Vec<Worktree>,
}

impl Repo {
    pub fn total_files(&self) -> usize {
        self.worktrees.iter().map(|w| w.files.len()).sum()
    }

    pub fn conflict_count(&self) -> usize {
        self.worktrees
            .iter()
            .flat_map(|w| w.files.iter())
            .filter(|f| !f.conflict_worktrees.is_empty())
            .count()
    }

    pub fn merge_conflict_count(&self) -> usize {
        self.worktrees.iter().map(|w| w.merge_conflicts.len()).sum()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RepoData {
    pub repos: Vec<Repo>,
}

impl RepoData {
    /// Marks files that are modified in more than one worktree of the same repo.
    pub fn compute_conflicts(&mut self) {
        for repo in &mut self.repos {
            // Worktrees are told apart by cwd: branch names are not unique
            // (two detached HEADs are both "(detached)").
            let mut editors: HashMap<String, Vec<(String, String)>> = HashMap::new();
            for wt in &repo.worktrees {
                let mut seen = HashSet::new();
                for f in &wt.files {
                    if seen.insert(f.path.clone()) {
                        editors
                            .entry(f.path.clone())
                            .or_default()
                            .push((wt.cwd.clone(), wt.branch.clone()));
                    }
                }
            }
            for wt in &mut repo.worktrees {
                for f in &mut wt.files {
                    if let Some(editors) = editors.get(&f.path) {
                        f.conflict_worktrees = editors
                            .iter()
                            .filter(|(cwd, _)| cwd.as_str() != wt.cwd.as_str())
                            .map(|(_, branch)| branch.clone())
                            .collect();
                    } else {
                        f.conflict_worktrees.clear();
                    }
                }
            }
        }
    }

    pub fn totals(&self) -> (usize, usize, usize, usize) {
        let repos = self.repos.len();
        let worktrees: usize = self.repos.iter().map(|r| r.worktrees.len()).sum();
        let files: usize = self.repos.iter().map(Repo::total_files).sum();
        let conflicts: usize = self.repos.iter().map(Repo::conflict_count).sum();
        (repos, worktrees, files, conflicts)
    }

    /// Predicted merge-conflict paths, summed over every worktree.
    pub fn merge_conflict_count(&self) -> usize {
        self.repos.iter().map(Repo::merge_conflict_count).sum()
    }

    /// Filter repos/worktrees/files according to active token strings.
    pub fn filtered(&self, tokens: &[String]) -> RepoData {
        if tokens.is_empty() {
            return self.clone();
        }
        let mut file_filters = Vec::new();
        let mut worktree_tokens = Vec::new();
        for token in tokens {
            if let Some(filter) = FileFilter::parse(token) {
                file_filters.push(filter);
            } else {
                worktree_tokens.push(token.as_str());
            }
        }
        let mut repos = Vec::new();
        for repo in &self.repos {
            let mut worktrees = Vec::new();
            for wt in &repo.worktrees {
                if !worktree_matches(repo, wt, &worktree_tokens) {
                    continue;
                }
                let mut cloned_wt = wt.clone();
                if !file_filters.is_empty() {
                    cloned_wt
                        .files
                        .retain(|file| file_filters.iter().all(|filter| filter.matches(file)));
                    if cloned_wt.files.is_empty() {
                        continue;
                    }
                }
                worktrees.push(cloned_wt);
            }
            if !worktrees.is_empty() {
                repos.push(Repo {
                    name: repo.name.clone(),
                    root: repo.root.clone(),
                    worktrees,
                });
            }
        }
        RepoData { repos }
    }
}

enum FileFilter {
    Path { query: String, exclude: bool },
    Status { code: String, exclude: bool },
    Conflict,
    Invalid,
}

impl FileFilter {
    fn parse(raw: &str) -> Option<Self> {
        let token = raw.trim();
        if token.eq_ignore_ascii_case("conflict") {
            return Some(Self::Conflict);
        }
        let (exclude, token) = token
            .strip_prefix('-')
            .map_or((false, token), |token| (true, token));
        let (key, value) = token.split_once(':')?;
        let value = value.trim();
        if key.eq_ignore_ascii_case("path") {
            Some(if value.is_empty() {
                Self::Invalid
            } else {
                Self::Path {
                    query: value.to_lowercase(),
                    exclude,
                }
            })
        } else if key.eq_ignore_ascii_case("status") {
            let code = value.to_ascii_uppercase();
            Some(
                if matches!(code.as_str(), "A" | "M" | "D" | "R" | "C" | "T" | "U" | "?") {
                    Self::Status { code, exclude }
                } else {
                    Self::Invalid
                },
            )
        } else {
            None
        }
    }

    fn matches(&self, file: &ChangedFile) -> bool {
        match self {
            Self::Path { query, exclude } => file.path.to_lowercase().contains(query) != *exclude,
            Self::Status { code, exclude } => file.status.eq_ignore_ascii_case(code) != *exclude,
            Self::Conflict => !file.conflict_worktrees.is_empty(),
            // A malformed exclusion must not turn a failed match into "show all".
            Self::Invalid => false,
        }
    }
}

fn worktree_matches(repo: &Repo, wt: &Worktree, tokens: &[&str]) -> bool {
    for raw in tokens {
        let t = raw.trim().to_ascii_lowercase();
        if t.is_empty() {
            continue;
        }
        let matched = match t.as_str() {
            "dirty" => !wt.files.is_empty(),
            "merge-conflict" => !wt.merge_conflicts.is_empty(),
            "no-pane" => !wt.has_pane(),
            "agent:running" => wt.activity() == AgentActivity::Running,
            "agent:waiting" => wt.activity() == AgentActivity::Waiting,
            "agent:done" => wt.activity() == AgentActivity::Done,
            _ => {
                if let Some(branch) = t.strip_prefix("branch:") {
                    wt.branch.to_ascii_lowercase().contains(branch)
                } else if let Some(repo_q) = t.strip_prefix("repo:") {
                    repo.name.to_ascii_lowercase().contains(repo_q)
                } else {
                    repo.name.to_ascii_lowercase().contains(&t)
                        || wt.branch.to_ascii_lowercase().contains(&t)
                        || wt.name.to_ascii_lowercase().contains(&t)
                        || wt
                            .files
                            .iter()
                            .any(|f| f.path.to_ascii_lowercase().contains(&t))
                }
            }
        };
        if !matched {
            return false;
        }
    }
    true
}

/// Group panels by repository key and worktree cwd in deterministic order.
pub fn group_repos(entries: Vec<(String, String, Worktree)>) -> RepoData {
    let mut by_repo: BTreeMap<String, (String, Vec<Worktree>)> = BTreeMap::new();
    for (repo_name, repo_root, wt) in entries {
        let entry = by_repo
            .entry(repo_root.clone())
            .or_insert_with(|| (repo_name, Vec::new()));
        entry.1.push(wt);
    }
    let repos = by_repo
        .into_iter()
        .map(|(root, (name, mut worktrees))| {
            worktrees.sort_by(|a, b| a.branch.cmp(&b.branch).then(a.cwd.cmp(&b.cwd)));
            Repo {
                name,
                root,
                worktrees,
            }
        })
        .collect();
    let mut data = RepoData { repos };
    data.compute_conflicts();
    data
}

pub fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

fn demo_commit(sha: &str, subject: &str, age_secs: i64, files: usize, body: &str) -> CommitInfo {
    let time = now_secs() - age_secs;
    let short = &sha[..7];
    CommitInfo {
        sha: sha.into(),
        short: short.into(),
        subject: subject.into(),
        author: "worker".into(),
        time,
        files,
        diff: format!(
            "commit {sha}\n\
             Author:     worker <worker@example.com>\n\
             AuthorDate: {subject_date}\n\
             Commit:     worker <worker@example.com>\n\
             CommitDate: {subject_date}\n\
             \n    {subject}\n\n{body}",
            subject_date = "Sun Nov 22 14:02:11 2026 +0900",
        ),
    }
}

fn demo_commits_subs() -> Vec<CommitInfo> {
    vec![
        demo_commit(
            "c3d4e5f60718293a4b5c6d7e8f9012345678abcd",
            "feat(ipc): drop removed panes from subscriber deltas",
            25 * 60,
            2,
            "diff --git a/crates/noa-ipc/src/push.rs b/crates/noa-ipc/src/push.rs\n\
             index 41a9e12..8b2c091 100644\n\
             --- a/crates/noa-ipc/src/push.rs\n\
             +++ b/crates/noa-ipc/src/push.rs\n\
             @@ -112,9 +112,12 @@ impl Broadcaster {\n\
              pub fn broadcast_state_delta(\n\
                  &self,\n\
             -    changed: Vec<Panel>,\n\
             +    changed: Vec<ChangedPanel>,\n\
             +    removed: Vec<u64>,\n\
              ) {\n\
                  let guard = self.inner.lock();\n\
             +    guard.drop_removed(&removed);\n\
             diff --git a/crates/noa-ipc/src/protocol.rs b/crates/noa-ipc/src/protocol.rs\n\
             --- a/crates/noa-ipc/src/protocol.rs\n\
             +++ b/crates/noa-ipc/src/protocol.rs\n\
             @@ -640,6 +640,8 @@ pub struct StateChangedParams {\n\
              pub panels: Vec<Panel>,\n\
             +#[serde(default, skip_serializing_if = \"Vec::is_empty\")]\n\
             +pub removed_pane_ids: Vec<WireId>,\n\
              pub dropped: bool,\n",
        ),
        demo_commit(
            "b2c3d4e5f60718293a4b5c6d7e8f9012345678ab",
            "test(ipc): cover FieldMask filtering",
            2 * 3600,
            1,
            "diff --git a/crates/noa-ipc/tests/push.rs b/crates/noa-ipc/tests/push.rs\n\
             new file mode 100644\n\
             --- /dev/null\n\
             +++ b/crates/noa-ipc/tests/push.rs\n\
             @@ -0,0 +1,6 @@\n\
             +#[test]\n\
             +fn field_mask_hides_unsubscribed_fields() {\n\
             +    let mask = FieldMask::parse(\"name,cwd\").unwrap();\n\
             +    assert!(mask.allows(\"cwd\"));\n\
             +    assert!(!mask.allows(\"preview\"));\n\
             +}\n",
        ),
        demo_commit(
            "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678",
            "feat(ipc): add FieldMask to subscriptions",
            5 * 3600,
            3,
            "diff --git a/crates/noa-ipc/src/mask.rs b/crates/noa-ipc/src/mask.rs\n\
             new file mode 100644\n\
             --- /dev/null\n\
             +++ b/crates/noa-ipc/src/mask.rs\n\
             @@ -0,0 +1,5 @@\n\
             +pub struct FieldMask(HashSet<String>);\n\
             +impl FieldMask {\n\
             +    pub fn allows(&self, field: &str) -> bool {\n\
             +        self.0.is_empty() || self.0.contains(field)\n\
             +    }\n",
        ),
    ]
}

fn demo_commits_reconnect() -> Vec<CommitInfo> {
    vec![demo_commit(
        "d4e5f60718293a4b5c6d7e8f9012345678abcdef",
        "fix(ipc): reconnect with backoff after a dropped link",
        50 * 60,
        2,
        "diff --git a/crates/noa-ipc/src/client.rs b/crates/noa-ipc/src/client.rs\n\
         --- a/crates/noa-ipc/src/client.rs\n\
         +++ b/crates/noa-ipc/src/client.rs\n\
         @@ -288,6 +288,9 @@ impl Client {\n\
         +    pub fn reconnect_with_backoff(&mut self) -> Result<(), ClientError> {\n\
         +        self.reset_pending();\n\
         +        self.handshake()\n\
         +    }\n",
    )]
}

fn demo_commits_gpui() -> Vec<CommitInfo> {
    vec![
        demo_commit(
            "e5f60718293a4b5c6d7e8f9012345678abcdef01",
            "feat(log-view): colour diff lines by prefix",
            3 * 86_400,
            1,
            "diff --git a/crates/ui-core/src/widgets/log_view.rs b/crates/ui-core/src/widgets/log_view.rs\n\
             new file mode 100644\n\
             --- /dev/null\n\
             +++ b/crates/ui-core/src/widgets/log_view.rs\n\
             @@ -0,0 +1,4 @@\n\
             +pub fn highlight_diff_line(line: &str) -> Option<Color> {\n\
             +    if line.starts_with('+') { Some(Color::rgb(0.25, 0.82, 0.45)) } else { None }\n\
             +}\n",
        ),
        demo_commit(
            "f60718293a4b5c6d7e8f9012345678abcdef0123",
            "chore: scaffold the diff-highlight widget",
            4 * 86_400,
            2,
            "diff --git a/crates/ui-core/src/widgets/mod.rs b/crates/ui-core/src/widgets/mod.rs\n\
             --- a/crates/ui-core/src/widgets/mod.rs\n\
             +++ b/crates/ui-core/src/widgets/mod.rs\n\
             @@ -10,3 +10,4 @@\n\
              pub mod label;\n\
             +pub mod log_view;\n\
              pub mod panel;\n",
        ),
    ]
}

pub fn demo_data(mode: DiffMode) -> RepoData {
    let suffix = match mode {
        DiffMode::Unstaged => "",
        DiffMode::Staged => " [staged]",
        DiffMode::VsMain => " [vs main]",
    };

    let mut data = RepoData {
        repos: vec![
            Repo {
                name: "Noa".into(),
                root: "/Users/simota/repos/github.com/Noa".into(),
                worktrees: vec![
                    Worktree {
                        name: "feat/pane-subscriptions".into(),
                        cwd: "/Users/simota/repos/github.com/Noa-wt-subs".into(),
                        branch: "feat/pane-subscriptions".into(),
                        ahead: 3,
                        behind: 2,
                        note: None,
                        // main also reworked the broadcaster since this branched.
                        merge_conflicts: vec!["crates/noa-ipc/src/push.rs".into()],
                        panes: vec![
                            PaneSummary {
                                pane_id: 12,
                                name: "claude · subs".into(),
                                label: Some("worker-subs".into()),
                                process: Some("claude".into()),
                                activity: AgentActivity::Running,
                                busy: true,
                                attention: false,
                                terminal_tail:
                                    "\x1b[1;36m● Claude Code\x1b[0m  feat/pane-subscriptions\r\n\
                                \x1b[32m✓\x1b[0m cargo test -p noa-ipc (42 passed)\r\n\
                                \x1b[33m→\x1b[0m Editing crates/noa-ipc/src/push.rs\r\n\
                                  Adding FieldMask filter for state_changed...\r\n\
                                \x1b[90m[14:22:08] waiting for clippy check\x1b[0m\r\n"
                                        .into(),
                            },
                            PaneSummary {
                                pane_id: 13,
                                name: "zsh · subs".into(),
                                label: None,
                                process: Some("zsh".into()),
                                activity: AgentActivity::None,
                                busy: false,
                                attention: false,
                                terminal_tail:
                                    "\x1b[32msimota@subs\x1b[0m % cargo test -p noa-ipc\r\n\
                                test result: ok. 42 passed; 0 failed\r\n"
                                        .into(),
                            },
                        ],
                        commits: demo_commits_subs(),
                        files: vec![
                            ChangedFile {
                                path: "crates/noa-ipc/src/push.rs".into(),
                                status: "M".into(),
                                added: 28,
                                deleted: 6,
                                diff: format!(
                                    "diff --git a/crates/noa-ipc/src/push.rs b/crates/noa-ipc/src/push.rs{suffix}\n\
                                     index 41a9e12..8b2c091 100644\n\
                                     --- a/crates/noa-ipc/src/push.rs\n\
                                     +++ b/crates/noa-ipc/src/push.rs\n\
                                     @@ -112,9 +112,18 @@ impl Broadcaster {{\n\
                                      pub fn broadcast_state_delta(\n\
                                          &self,\n\
                                     -    changed: Vec<Panel>,\n\
                                     +    changed: Vec<ChangedPanel>,\n\
                                     +    removed: Vec<u64>,\n\
                                      ) {{\n\
                                          let guard = self.inner.lock();\n\
                                     -    for sub in guard.subscribers.values() {{\n\
                                     -        sub.enqueue_panels(&changed);\n\
                                     +    for conn in guard.connections.values() {{\n\
                                     +        let panels = conn.filter_panels(&changed);\n\
                                     +        let removed_ids = conn.filter_removed(&removed);\n\
                                     +        if !panels.is_empty() || !removed_ids.is_empty() {{\n\
                                     +            conn.enqueue_delta(panels, removed_ids);\n\
                                     +        }}\n\
                                          }}\n\
                                      }}\n"
                                ),
                                conflict_worktrees: Vec::new(),
                            },
                            ChangedFile {
                                path: "crates/noa-ipc/src/protocol.rs".into(),
                                status: "M".into(),
                                added: 14,
                                deleted: 2,
                                diff: format!(
                                    "diff --git a/crates/noa-ipc/src/protocol.rs b/crates/noa-ipc/src/protocol.rs{suffix}\n\
                                     --- a/crates/noa-ipc/src/protocol.rs\n\
                                     +++ b/crates/noa-ipc/src/protocol.rs\n\
                                     @@ -640,6 +640,12 @@ pub struct StateChangedParams {{\n\
                                      pub panels: Vec<Panel>,\n\
                                     +#[serde(default, skip_serializing_if = \"Vec::is_empty\")]\n\
                                     +pub removed_pane_ids: Vec<WireId>,\n\
                                      #[serde(default, skip_serializing_if = \"std::ops::Not::not\")]\n\
                                      pub dropped: bool,\n"
                                ),
                                conflict_worktrees: Vec::new(),
                            },
                        ],
                    },
                    Worktree {
                        name: "fix/ipc-reconnect".into(),
                        cwd: "/Users/simota/repos/github.com/Noa-wt-reconnect".into(),
                        branch: "fix/ipc-reconnect".into(),
                        ahead: 1,
                        behind: 1,
                        note: None,
                        merge_conflicts: Vec::new(),
                        panes: vec![PaneSummary {
                            pane_id: 19,
                            name: "codex · reconnect".into(),
                            label: Some("worker-reconnect".into()),
                            process: Some("codex".into()),
                            activity: AgentActivity::Waiting,
                            busy: false,
                            attention: true,
                            terminal_tail: "\x1b[1;33m▲ Codex\x1b[0m  fix/ipc-reconnect\r\n\
                                Modified crates/noa-ipc/src/protocol.rs\r\n\
                                \x1b[33m? Approve running `cargo test -p noa-ipc`? [y/N]\x1b[0m\r\n"
                                .into(),
                        }],
                        commits: demo_commits_reconnect(),
                        files: vec![
                            ChangedFile {
                                path: "crates/noa-ipc/src/protocol.rs".into(),
                                status: "M".into(),
                                added: 9,
                                deleted: 3,
                                diff: format!(
                                    "diff --git a/crates/noa-ipc/src/protocol.rs b/crates/noa-ipc/src/protocol.rs{suffix}\n\
                                     --- a/crates/noa-ipc/src/protocol.rs\n\
                                     +++ b/crates/noa-ipc/src/protocol.rs\n\
                                     @@ -14,7 +14,9 @@\n\
                                     -pub const PROTOCOL_VERSION: u64 = 3;\n\
                                     +pub const PROTOCOL_VERSION: u64 = 3;\n\
                                     +/// Heartbeat interval advertised during hello handshake.\n\
                                     +pub const HEARTBEAT_MS: u64 = 5_000;\n"
                                ),
                                conflict_worktrees: Vec::new(),
                            },
                            ChangedFile {
                                path: "crates/noa-ipc/src/client.rs".into(),
                                status: "M".into(),
                                added: 19,
                                deleted: 4,
                                diff: format!(
                                    "diff --git a/crates/noa-ipc/src/client.rs b/crates/noa-ipc/src/client.rs{suffix}\n\
                                     --- a/crates/noa-ipc/src/client.rs\n\
                                     +++ b/crates/noa-ipc/src/client.rs\n\
                                     @@ -288,6 +288,15 @@ impl Client {{\n\
                                     +    pub fn reconnect_with_backoff(&mut self) -> Result<(), ClientError> {{\n\
                                     +        self.reset_pending();\n\
                                     +        self.handshake()\n\
                                     +    }}\n"
                                ),
                                conflict_worktrees: Vec::new(),
                            },
                        ],
                    },
                    // An orchestration worker's worktree whose pane was
                    // closed: listed by `git worktree list`, waiting for review.
                    Worktree {
                        name: "orch/ipc-docs".into(),
                        cwd: "/Users/simota/repos/github.com/Noa-wt/ipc-docs".into(),
                        branch: "orch/ipc-docs".into(),
                        ahead: 2,
                        behind: 1,
                        note: None,
                        merge_conflicts: Vec::new(),
                        commits: Vec::new(),
                        panes: Vec::new(),
                        files: vec![ChangedFile {
                            path: "docs/specs/noa-server.md".into(),
                            status: "M".into(),
                            added: 4,
                            deleted: 0,
                            diff: format!(
                                "diff --git a/docs/specs/noa-server.md b/docs/specs/noa-server.md{suffix}\n\
                                 --- a/docs/specs/noa-server.md\n\
                                 +++ b/docs/specs/noa-server.md\n\
                                 @@ -52,1 +52,5 @@\n\
                                  ## Notifications\n\
                                 +\n\
                                 +`state_changed` carries `removedPaneIds` for panes that\n\
                                 +closed since the last delta, filtered by the\n\
                                 +subscription's pane set.\n"
                            ),
                            conflict_worktrees: Vec::new(),
                        }],
                    },
                    Worktree {
                        name: "main".into(),
                        cwd: "/Users/simota/repos/github.com/Noa".into(),
                        branch: "main".into(),
                        ahead: 0,
                        behind: 0,
                        note: None,
                        merge_conflicts: Vec::new(),
                        panes: vec![PaneSummary {
                            pane_id: 3,
                            name: "zsh · Noa".into(),
                            label: None,
                            process: Some("zsh".into()),
                            activity: AgentActivity::None,
                            busy: false,
                            attention: false,
                            terminal_tail: "\x1b[32msimota@Noa\x1b[0m % git status -sb\r\n\
                                ## main...origin/main\r\n\
                                 M docs/FEATURES.md\r\n"
                                .into(),
                        }],
                        commits: Vec::new(),
                        files: vec![ChangedFile {
                            path: "docs/FEATURES.md".into(),
                            status: "M".into(),
                            added: 6,
                            deleted: 1,
                            diff: format!(
                                "diff --git a/docs/FEATURES.md b/docs/FEATURES.md{suffix}\n\
                                 --- a/docs/FEATURES.md\n\
                                 +++ b/docs/FEATURES.md\n\
                                 @@ -118,3 +118,8 @@\n\
                                  - `widgets/agent-dashboard`: agent fleet operations dashboard\n\
                                 +- `widgets/repo-browser`: cross-worktree browser & live diff review\n"
                            ),
                            conflict_worktrees: Vec::new(),
                        }],
                    },
                ],
            },
            Repo {
                name: "noa-gpui".into(),
                root: "/Users/simota/repos/github.com/noa-gpui".into(),
                worktrees: vec![Worktree {
                    name: "feat/diff-highlight".into(),
                    cwd: "/Users/simota/repos/github.com/noa-gpui".into(),
                    branch: "feat/diff-highlight".into(),
                    ahead: 2,
                    behind: 0,
                    note: None,
                    merge_conflicts: Vec::new(),
                    panes: vec![PaneSummary {
                        pane_id: 27,
                        name: "agy · gpui".into(),
                        label: Some("worker-gpui".into()),
                        process: Some("agy".into()),
                        activity: AgentActivity::Done,
                        busy: false,
                        attention: false,
                        terminal_tail: "\x1b[1;35m◆ agy\x1b[0m  feat/diff-highlight\r\n\
                            \x1b[32m✓\x1b[0m cargo test --workspace (184 passed, 0 failed)\r\n\
                            Ready for review.\r\n"
                            .into(),
                    }],
                    commits: demo_commits_gpui(),
                    files: vec![ChangedFile {
                        path: "crates/ui-core/src/widgets/log_view.rs".into(),
                        status: "A".into(),
                        added: 34,
                        deleted: 0,
                        diff: format!(
                            "diff --git a/crates/ui-core/src/widgets/log_view.rs b/crates/ui-core/src/widgets/log_view.rs{suffix}\n\
                             new file mode 100644\n\
                             --- /dev/null\n\
                             +++ b/crates/ui-core/src/widgets/log_view.rs\n\
                             @@ -0,0 +1,12 @@\n\
                             +pub fn highlight_diff_line(line: &str) -> Option<Color> {{\n\
                             +    if line.starts_with('+') && !line.starts_with(\"+++\") {{\n\
                             +        Some(Color::rgb(0.25, 0.82, 0.45))\n\
                             +    }} else if line.starts_with('-') && !line.starts_with(\"---\") {{\n\
                             +        Some(Color::rgb(0.95, 0.38, 0.38))\n\
                             +    }} else {{\n\
                             +        None\n\
                             +    }}\n\
                             +}}\n"
                        ),
                        conflict_worktrees: Vec::new(),
                    }],
                }],
            },
        ],
    };
    data.compute_conflicts();
    data
}

/// The predicted merge result of each demo merge conflict, as
/// (worktree cwd, path, text with conflict markers).
pub fn demo_merge_previews() -> Vec<(String, String, String)> {
    vec![(
        "/Users/simota/repos/github.com/Noa-wt-subs".into(),
        "crates/noa-ipc/src/push.rs".into(),
        "use crate::protocol::{ChangedPanel, Panel};\n\
         \n\
         impl Broadcaster {\n\
         \x20   pub fn broadcast_state_delta(\n\
         \x20       &self,\n\
         <<<<<<< main\n\
         \x20       changed: Vec<Panel>,\n\
         \x20       seq: u64,\n\
         =======\n\
         \x20       changed: Vec<ChangedPanel>,\n\
         \x20       removed: Vec<u64>,\n\
         >>>>>>> feat/pane-subscriptions\n\
         \x20   ) {\n\
         \x20       let guard = self.inner.lock();\n\
         <<<<<<< main\n\
         \x20       for sub in guard.subscribers.values() {\n\
         \x20           sub.enqueue_panels(&changed, seq);\n\
         =======\n\
         \x20       for conn in guard.connections.values() {\n\
         \x20           let panels = conn.filter_panels(&changed);\n\
         \x20           let removed_ids = conn.filter_removed(&removed);\n\
         \x20           if !panels.is_empty() || !removed_ids.is_empty() {\n\
         \x20               conn.enqueue_delta(panels, removed_ids);\n\
         \x20           }\n\
         >>>>>>> feat/pane-subscriptions\n\
         \x20       }\n\
         \x20   }\n\
         }\n"
        .into(),
    )]
}

#[cfg(test)]
mod tests {
    #[test]
    fn plain_shells_are_told_from_agents() {
        let pane = |process: Option<&str>| super::PaneSummary {
            pane_id: 1,
            name: "x".into(),
            label: None,
            process: process.map(str::to_owned),
            activity: super::AgentActivity::None,
            busy: false,
            attention: false,
            terminal_tail: String::new(),
        };
        for shell in [
            "sh", "bash", "zsh", "fish", "dash", "ksh", "tcsh", "csh", "nu", "pwsh",
        ] {
            assert_eq!(pane(Some(shell)).plain_shell(), Some(shell));
        }
        assert_eq!(pane(Some("-zsh")).plain_shell(), Some("zsh"));
        assert_eq!(pane(Some("/bin/bash")).plain_shell(), Some("bash"));
        for other in [
            Some("claude"),
            Some("codex"),
            Some("vim"),
            Some("zshx"),
            None,
        ] {
            assert_eq!(pane(other).plain_shell(), None, "{other:?}");
        }
    }

    use super::*;

    #[test]
    fn detached_worktrees_editing_same_file_conflict() {
        let file = |path: &str| ChangedFile {
            path: path.into(),
            status: "M".into(),
            added: 1,
            deleted: 0,
            diff: String::new(),
            conflict_worktrees: Vec::new(),
        };
        let wt = |cwd: &str| Worktree {
            name: "(detached)".into(),
            cwd: cwd.into(),
            branch: "(detached)".into(),
            ahead: 0,
            behind: 0,
            note: None,
            merge_conflicts: Vec::new(),
            panes: Vec::new(),
            commits: Vec::new(),
            files: vec![file("src/lib.rs")],
        };
        let mut data = RepoData {
            repos: vec![Repo {
                name: "r".into(),
                root: "/r".into(),
                worktrees: vec![wt("/r/a"), wt("/r/b")],
            }],
        };
        data.compute_conflicts();
        for wt in &data.repos[0].worktrees {
            assert_eq!(wt.files[0].conflict_worktrees.len(), 1, "{}", wt.cwd);
        }
        assert_eq!(data.totals().3, 2);
    }

    #[test]
    fn demo_data_marks_cross_worktree_conflict() {
        let data = demo_data(DiffMode::Unstaged);
        let noa = &data.repos[0];
        let subs_proto = noa.worktrees[0]
            .files
            .iter()
            .find(|f| f.path == "crates/noa-ipc/src/protocol.rs")
            .unwrap();
        assert_eq!(subs_proto.conflict_worktrees, vec!["fix/ipc-reconnect"]);
        let (_, _, _, conflicts) = data.totals();
        assert_eq!(conflicts, 2);
    }

    #[test]
    fn token_filter_narrows_by_conflict_and_agent() {
        let data = demo_data(DiffMode::Unstaged);
        let only_conflict = data.filtered(&["conflict".into()]);
        assert_eq!(only_conflict.repos.len(), 1);
        assert_eq!(only_conflict.repos[0].worktrees.len(), 2);
        for wt in &only_conflict.repos[0].worktrees {
            assert_eq!(wt.files.len(), 1);
            assert_eq!(wt.files[0].path, "crates/noa-ipc/src/protocol.rs");
        }

        let only_waiting = data.filtered(&["agent:waiting".into()]);
        assert_eq!(only_waiting.repos.len(), 1);
        assert_eq!(only_waiting.repos[0].worktrees.len(), 1);
        assert_eq!(
            only_waiting.repos[0].worktrees[0].branch,
            "fix/ipc-reconnect"
        );
    }

    fn filter_data(files: &[(&str, &str)]) -> RepoData {
        RepoData {
            repos: vec![Repo {
                name: "Noa".into(),
                root: "/repo".into(),
                worktrees: vec![Worktree {
                    name: "review".into(),
                    cwd: "/repo/review".into(),
                    branch: "feature/input".into(),
                    files: files
                        .iter()
                        .map(|(path, status)| ChangedFile {
                            path: (*path).into(),
                            status: (*status).into(),
                            added: 1,
                            deleted: 2,
                            diff: "unchanged preview".into(),
                            conflict_worktrees: Vec::new(),
                        })
                        .collect(),
                    ..Default::default()
                }],
            }],
        }
    }

    fn filter_paths(data: &RepoData, tokens: &[&str]) -> Vec<String> {
        data.filtered(&tokens.iter().map(|t| (*t).into()).collect::<Vec<_>>())
            .repos
            .iter()
            .flat_map(|r| &r.worktrees)
            .flat_map(|w| &w.files)
            .map(|f| f.path.clone())
            .collect()
    }

    #[test]
    fn path_filter_keeps_only_matching_files_case_insensitively() {
        let data = filter_data(&[("src/Input.rs", "M"), ("tests/input.rs", "A")]);
        let filtered = data.filtered(&["PATH:SRC/".into()]);
        assert_eq!(filtered.totals(), (1, 1, 1, 0));
        assert_eq!(
            filtered.repos[0].worktrees[0].files,
            data.repos[0].worktrees[0].files[..1]
        );
        assert_eq!(data.totals().2, 2, "filtering must not discard source data");
    }

    #[test]
    fn path_filter_handles_unicode_and_literal_metacharacters() {
        let data = filter_data(&[
            ("src/Ångström.rs", "R"),
            ("docs/日本語.md", "M"),
            ("assets/[draft].svg", "?"),
            ("assets/d.svg", "?"),
        ]);
        assert_eq!(filter_paths(&data, &["path:ÅNGSTRÖM"]), ["src/Ångström.rs"]);
        assert_eq!(filter_paths(&data, &["path:日本語"]), ["docs/日本語.md"]);
        assert_eq!(
            filter_paths(&data, &["path:[draft]"]),
            ["assets/[draft].svg"]
        );
        assert!(filter_paths(&data, &["path:*.svg"]).is_empty());
    }

    #[test]
    fn status_filter_supports_each_git_change_kind() {
        let data = filter_data(&[
            ("added", "A"),
            ("modified", "M"),
            ("deleted", "D"),
            ("renamed", "R"),
            ("copied", "C"),
            ("type-changed", "T"),
            ("unmerged", "U"),
            ("untracked", "?"),
        ]);
        for file in &data.repos[0].worktrees[0].files {
            let token = format!("STATUS:{}", file.status.to_ascii_lowercase());
            assert_eq!(
                filter_paths(&data, &[&token]),
                [file.path.as_str()],
                "{token}"
            );
        }
    }

    #[test]
    fn file_conditions_must_match_the_same_file() {
        let data = filter_data(&[("src/Input.rs", "M"), ("tests/input.rs", "A")]);
        assert!(filter_paths(&data, &["path:src/", "status:A"]).is_empty());
        assert!(filter_paths(&data, &["path:src/", "path:tests/"]).is_empty());
        assert!(filter_paths(&data, &["status:A", "status:M"]).is_empty());
        assert_eq!(
            filter_paths(&data, &["path:INPUT", "path:src/", "status:m"]),
            ["src/Input.rs"]
        );
    }

    #[test]
    fn exclusion_filters_combine_with_positive_file_conditions() {
        let data = filter_data(&[
            ("src/input.rs", "M"),
            ("src/input_test.rs", "A"),
            ("src/old_input.rs", "D"),
            ("docs/input.md", "M"),
        ]);
        let tokens = ["path:src/", "-PATH:_TEST", "-STATUS:d"];
        assert_eq!(filter_paths(&data, &tokens), ["src/input.rs"]);
        let reversed: Vec<&str> = tokens.into_iter().rev().collect();
        assert_eq!(filter_paths(&data, &reversed), ["src/input.rs"]);
        assert_eq!(
            filter_paths(&data, &["-status:m"]),
            ["src/input_test.rs", "src/old_input.rs"]
        );
        assert!(filter_paths(&data, &["path:src/", "-path:SRC/"]).is_empty());
    }

    #[test]
    fn malformed_file_conditions_do_not_reveal_all_files() {
        let data = filter_data(&[("src/input.rs", "M")]);
        for token in [
            "path:",
            "path:   ",
            "-path:",
            "-path:   ",
            "status:",
            "status:Z",
            "status:MM",
            "status:M|A",
            "status:modified",
            "-status:",
            "-status:z",
            "-status:m|a",
            "-status:*",
            "STATUS:日",
        ] {
            assert!(filter_paths(&data, &[token]).is_empty(), "{token:?}");
        }
    }

    #[test]
    fn file_filters_compose_with_repository_and_branch_conditions() {
        let mut data = filter_data(&[("src/input.rs", "M"), ("tests/input.rs", "A")]);
        let mut other_repo = data.repos[0].clone();
        other_repo.name = "Other".into();
        other_repo.root = "/other".into();
        other_repo.worktrees[0].cwd = "/other/review".into();
        data.repos.push(other_repo);
        let mut other_branch = data.repos[0].worktrees[0].clone();
        other_branch.cwd = "/repo/fix".into();
        other_branch.branch = "fix/input".into();
        data.repos[0].worktrees.push(other_branch);
        let filtered = data.filtered(
            &[
                "repo:noa",
                "branch:feature/",
                "dirty",
                "path:src/",
                "status:M",
            ]
            .map(str::to_owned),
        );
        assert_eq!(filtered.totals(), (1, 1, 1, 0));
        assert_eq!(filtered.repos[0].root, "/repo");
        assert_eq!(filtered.repos[0].worktrees[0].cwd, "/repo/review");
        assert_eq!(filtered.repos[0].worktrees[0].files[0].path, "src/input.rs");
    }

    #[test]
    fn clean_worktrees_survive_only_worktree_conditions() {
        let mut data = filter_data(&[("src/input.rs", "M")]);
        data.repos[0].worktrees.push(Worktree {
            cwd: "/repo/main".into(),
            branch: "main".into(),
            ..Default::default()
        });
        assert_eq!(data.filtered(&["repo:noa".into()]).totals().1, 2);
        assert_eq!(data.filtered(&["no-pane".into()]).totals().1, 2);
        assert_eq!(data.filtered(&["-status:D".into()]).totals().1, 1);
        assert_eq!(data.filtered(&["-path:tests/".into()]).totals().1, 1);
        assert!(data.filtered(&["path:absent".into()]).repos.is_empty());
        assert!(data.filtered(&["-path:src/".into()]).repos.is_empty());
    }

    #[test]
    fn unqualified_search_still_keeps_the_whole_matching_worktree() {
        let data = filter_data(&[("src/input.rs", "M"), ("docs/guide.md", "A")]);
        assert_eq!(
            filter_paths(&data, &["input.rs"]),
            ["src/input.rs", "docs/guide.md"]
        );
        assert_eq!(
            filter_paths(&data, &["input.rs", "status:A"]),
            ["docs/guide.md"]
        );
        assert_eq!(data.filtered(&[]), data);
        assert_eq!(data.filtered(&[" ".into()]), data);
    }

    #[test]
    fn conflict_filters_intersect_on_the_file_without_losing_hidden_conflicts() {
        let data = demo_data(DiffMode::Unstaged);
        let filtered = data
            .filtered(&["branch:subscriptions", "conflict", "path:protocol.rs"].map(str::to_owned));
        assert_eq!(filtered.totals(), (1, 1, 1, 1));
        assert_eq!(
            filtered.repos[0].worktrees[0].files[0].conflict_worktrees,
            ["fix/ipc-reconnect"]
        );
        assert!(filter_paths(&data, &["conflict", "path:push.rs"]).is_empty());
        assert_eq!(data.totals().3, 2);
    }

    #[test]
    fn merge_prediction_filter_stays_at_worktree_scope() {
        let data = demo_data(DiffMode::Unstaged);
        let filtered = data.filtered(&["merge-conflict".into(), "path:protocol.rs".into()]);
        assert_eq!(filtered.totals().2, 1);
        assert_eq!(
            filtered.repos[0].worktrees[0].files[0].path,
            "crates/noa-ipc/src/protocol.rs"
        );
        assert_eq!(
            filtered.repos[0].worktrees[0].merge_conflicts,
            ["crates/noa-ipc/src/push.rs"]
        );
    }

    #[test]
    fn no_pane_and_merge_conflict_tokens_pick_their_worktrees() {
        let data = demo_data(DiffMode::Unstaged);
        let no_pane = data.filtered(&["no-pane".into()]);
        let branches: Vec<&str> = no_pane
            .repos
            .iter()
            .flat_map(|r| &r.worktrees)
            .map(|w| w.branch.as_str())
            .collect();
        assert_eq!(branches, vec!["orch/ipc-docs"]);

        let merge = data.filtered(&["Merge-Conflict".into()]);
        assert_eq!(merge.repos.len(), 1);
        let wts = &merge.repos[0].worktrees;
        assert_eq!(wts.len(), 1);
        assert_eq!(wts[0].branch, "feat/pane-subscriptions");
        // The token picks worktrees; their file lists are left whole.
        assert_eq!(wts[0].files.len(), 2);
        assert_eq!(data.merge_conflict_count(), 1);
        assert_eq!(merge.merge_conflict_count(), 1);

        assert!(
            data.filtered(&["no-pane".into(), "merge-conflict".into()])
                .repos
                .is_empty()
        );
    }
}
