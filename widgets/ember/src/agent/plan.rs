//! Task tiers (D4) and how each agent CLI is started for one (D8).
//!
//! The tier is a function of the run kind, resolved by the service: a brief
//! can never raise its own permissions, because the permissions are fixed
//! by the flags its pane was started with.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::kind::{AgentKind, AgentSetup};
use crate::model::RunKind;

/// The environment variable a pane's login shell finds Ember's writable
/// directory in. Store paths hold spaces (`Application Support`), so they
/// never enter the shell script itself: `"$NOA_EMBER_DIR"` is one word in
/// sh, bash, zsh, fish and csh alike.
pub const DIR_VAR: &str = "NOA_EMBER_DIR";

/// The environment variable a T2 pane finds its working directory in: the
/// scope's directory inside the run's worktree (D9, review 2 #9), for the
/// same reason as [`DIR_VAR`].
pub const WORKTREE_VAR: &str = "NOA_EMBER_WORKTREE";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tier {
    /// T0: the conversation. Read-only, light model, one long-lived pane per
    /// scope.
    #[default]
    Converse,
    /// T1: research and documents. Read-only, standard model, one
    /// disposable pane per run.
    Produce,
    /// T2: changes in a dedicated git worktree. Strong model, auto approval,
    /// one disposable pane per run on the change board.
    Change,
}

impl Tier {
    pub fn of(kind: RunKind) -> Self {
        match kind {
            RunKind::Conversation => Tier::Converse,
            RunKind::Research | RunKind::Document => Tier::Produce,
            RunKind::Change => Tier::Change,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Tier::Converse => "T0 会話",
            Tier::Produce => "T1 作成",
            Tier::Change => "T2 変更",
        }
    }

    /// How long Ember waits for a reply after the brief was submitted; a
    /// timeout makes the run uncertain and leaves the pane open.
    pub fn reply_timeout_ms(self) -> u64 {
        match self {
            Tier::Converse => 10 * 60_000,
            Tier::Produce => 30 * 60_000,
            Tier::Change => 60 * 60_000,
        }
    }
}

/// What one run executes on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    pub agent: AgentKind,
    pub setup: AgentSetup,
    pub tier: Tier,
}

impl Plan {
    pub fn resolve(agent: AgentKind, kind: RunKind) -> Self {
        let tier = Tier::of(kind);
        Self {
            agent,
            setup: setup(agent, tier),
            tier,
        }
    }
}

/// The tier → (model, effort) table (D4), chosen from
/// [`AgentKind::models`] / [`AgentKind::efforts`]: light for T0, standard
/// for T1, strong for T2.
// P5 (memo "Probe results"): every listed model started on all three CLIs.
const TABLE: [(AgentKind, [(&str, &str); 3]); 3] = [
    (
        AgentKind::Claude,
        [("haiku", "low"), ("sonnet", "medium"), ("opus", "high")],
    ),
    (
        AgentKind::Codex,
        [
            ("gpt-6-luna", "low"),
            ("gpt-6.1-terra", "medium"),
            ("gpt-6.2-sol", "high"),
        ],
    ),
    (
        AgentKind::Agy,
        [
            ("gemini-4-hydrogen-low", "low"),
            ("gemini-4-argon-medium", "medium"),
            ("gemini-4-neon-high", "high"),
        ],
    ),
];

pub fn setup(agent: AgentKind, tier: Tier) -> AgentSetup {
    let row = TABLE
        .iter()
        .find(|(kind, _)| *kind == agent)
        .map_or(TABLE[0].1, |(_, row)| *row);
    let (model, effort) = row[tier as usize];
    AgentSetup::new(model, effort)
}

// D8 after probes P1-P3 (memo "Probe results", 2026-11-29). Every path
// comes in through the pane's environment, never the script text:
// `"$NOA_EMBER_DIR"` is the writable directory (the run directory for T1,
// the parent `runs/` for a T0 pane, which outlives any one run).
//
// claude: `--restricted` keeps a user's `sandbox.autoAllowBashIfSandboxed`
// from granting Bash, and file-write rules are `Edit(//<absolute path>)`:
// the directory is absolute, so `/` + `$NOA_EMBER_DIR` is `//Users/…`.
const CLAUDE_READ_ONLY: &[&str] = &[
    "--restricted",
    "--permission-mode",
    "dontAsk",
    "--allowed-tools",
    "Read",
    "Glob",
    "Grep",
    "\"Edit(/$NOA_EMBER_DIR/**)\"",
    "--add-dir",
    "\"$NOA_EMBER_DIR\"",
];
// codex has no read-only form a user's `.rules` cannot escape; the human
// decided to run it this way and to guard the project instead (see
// `super::guard`). The two `-c` keep `/tmp` and `$TMPDIR` out of the
// writable roots. Its cwd is the writable directory; it reads the project
// by absolute path.
const CODEX_READ_ONLY: &[&str] = &[
    "-C",
    "\"$NOA_EMBER_DIR\"",
    "-s",
    "workspace-write",
    "-a",
    "never",
    "-c",
    "sandbox_workspace_write.exclude_slash_tmp=true",
    "-c",
    "sandbox_workspace_write.exclude_tmpdir_env_var=true",
];
// agy: plan mode plus explicit permissions, as JSON built by
// [`agy_settings`] and passed in [`AGY_SETTINGS_VAR`]. Whether `--settings`
// merges with or replaces the user's own lists is unverified (memo).
const AGY_READ_ONLY: &[&str] = &[
    "--mode",
    "plan",
    "--settings",
    "\"$NOA_EMBER_AGY_SETTINGS\"",
];

/// The environment variable agy's `--settings` JSON reaches the script in.
pub const AGY_SETTINGS_VAR: &str = "NOA_EMBER_AGY_SETTINGS";

// D8, T2 (change). The pane starts in the scope's directory of the run's
// worktree; `$NOA_EMBER_DIR` is the run's reply area (`work/t2/<run>/`),
// outside it.
//
// LIMITATION (review 2 #1, the human's decision): these flags are the only
// bound on where a T2 agent writes; there is no OS sandbox, and auto mode
// (agy's was probed writing outside its workspace) or a user's own
// permission rules may write anywhere. Ember detects, it does not prevent:
// the user's checkout is compared by the guard, and the repository's
// shared Git area (config, hooks, refs, packed-refs, the worktree registry
// except Ember's own entry, info/) is compared around every turn
// (`guard::SharedGit`); either changing is 要確認. Writes anywhere else
// outside the repository (the user's home, other projects, global Git
// config) are NOT detected.
//
// claude: NOT PROBED. The memo's probes did not cover `--permission-mode
// auto` ("Not probed: claude --permission-mode auto and codex for T2").
// `--add-dir` is not in D8's list: the reply area is outside the worktree,
// and without it the reply write would ask.
const CLAUDE_CHANGE: &[&str] = &[
    "--permission-mode",
    "auto",
    "--add-dir",
    "\"$NOA_EMBER_DIR\"",
];
// codex: NOT PROBED for T2 either. D8's form plus the two `-c` that keep
// `/tmp` and `$TMPDIR` out of the writable roots, as for T0/T1.
const CODEX_CHANGE: &[&str] = &[
    "-C",
    "\"$NOA_EMBER_WORKTREE\"",
    "-s",
    "workspace-write",
    "-a",
    "never",
    "-c",
    "sandbox_workspace_write.exclude_slash_tmp=true",
    "-c",
    "sandbox_workspace_write.exclude_tmpdir_env_var=true",
    "--add-dir",
    "\"$NOA_EMBER_DIR\"",
];
// agy: probed (memo): `--mode auto` asked nothing for edits, shell or
// writes outside the workspace; `git commit` failed in its sandbox.
const AGY_CHANGE: &[&str] = &["--mode", "auto"];

/// The permission words for `agent` on `tier`, as shell-script fragments.
pub fn permission_flags(agent: AgentKind, tier: Tier) -> &'static [&'static str] {
    match (tier, agent) {
        (Tier::Converse | Tier::Produce, AgentKind::Claude) => CLAUDE_READ_ONLY,
        (Tier::Converse | Tier::Produce, AgentKind::Codex) => CODEX_READ_ONLY,
        (Tier::Converse | Tier::Produce, AgentKind::Agy) => AGY_READ_ONLY,
        (Tier::Change, AgentKind::Claude) => CLAUDE_CHANGE,
        (Tier::Change, AgentKind::Codex) => CODEX_CHANGE,
        (Tier::Change, AgentKind::Agy) => AGY_CHANGE,
    }
}

/// agy's permissions for a read-only turn: read the project, write only the
/// reply directory; no commands, no writes to the project. agy 1.5.25 asks
/// before reading some files inside its own workspace (`.git/HEAD`) unless
/// the project is allowed explicitly.
pub fn agy_settings(writable: &Path, project: Option<&Path>) -> String {
    let mut allow = vec![format!("write_file({})", writable.display())];
    let mut deny = vec!["command(*)".to_owned()];
    if let Some(project) = project {
        allow.push(format!("read_file({})", project.display()));
        deny.push(format!("write_file({})", project.display()));
    }
    serde_json::json!({
        "permissions": {
            "allow": allow,
            "deny": deny,
        }
    })
    .to_string()
}

/// The login shell: `$SHELL` when it is an absolute path, else `/bin/zsh`.
pub fn login_shell() -> String {
    std::env::var("SHELL")
        .ok()
        .filter(|shell| shell.starts_with('/'))
        .unwrap_or_else(|| "/bin/zsh".to_owned())
}

/// How one pane is started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Launch {
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>,
}

/// The pane for `plan`: the agent started through the user's login shell,
/// so it finds `claude`/`codex`/`agy` on the PATH the user's shell sets up
/// (Noa started from Finder has a bare one), then `exec`ed so the agent is
/// the pane's foreground program. `writable` is the reply area; a T0/T1
/// agent may write only there. `project` is the scope's project, if any.
/// A T2 agent starts in `worktree`, the scope's directory inside the run's
/// worktree (required for T2, ignored otherwise), and may write there and
/// in the reply area.
pub fn launch(
    plan: &Plan,
    writable: &Path,
    project: Option<&Path>,
    worktree: Option<&Path>,
) -> Result<Launch, String> {
    plan.setup.check(plan.agent)?;
    let words = permission_flags(plan.agent, plan.tier);
    if !writable.is_absolute() || project.is_some_and(|p| !p.is_absolute()) {
        return Err("エージェントの作業ディレクトリは絶対パスで指定してください".into());
    }
    if plan.tier == Tier::Change {
        let worktree = worktree
            .filter(|w| w.is_absolute())
            .ok_or("変更の依頼には作業用 worktree の絶対パスが必要です")?;
        let script = std::iter::once(format!("exec {}", plan.agent.command()))
            .chain(plan.agent.flags(&plan.setup))
            .chain(words.iter().map(|s| (*s).to_owned()))
            .collect::<Vec<_>>()
            .join(" ");
        return Ok(Launch {
            argv: vec![login_shell(), "-l".into(), "-i".into(), "-c".into(), script],
            cwd: worktree.to_path_buf(),
            env: vec![
                (DIR_VAR.to_owned(), writable.display().to_string()),
                (WORKTREE_VAR.to_owned(), worktree.display().to_string()),
            ],
        });
    }
    let script = std::iter::once(format!("exec {}", plan.agent.command()))
        .chain(plan.agent.flags(&plan.setup))
        .chain(words.iter().map(|s| (*s).to_owned()))
        .collect::<Vec<_>>()
        .join(" ");
    let mut env = vec![(DIR_VAR.to_owned(), writable.display().to_string())];
    if plan.agent == AgentKind::Agy {
        env.push((AGY_SETTINGS_VAR.to_owned(), agy_settings(writable, project)));
    }
    let cwd = match plan.agent {
        AgentKind::Codex => writable.to_path_buf(),
        AgentKind::Claude | AgentKind::Agy => project.unwrap_or(writable).to_path_buf(),
    };
    Ok(Launch {
        argv: vec![login_shell(), "-l".into(), "-i".into(), "-c".into(), script],
        cwd,
        env,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiers_follow_the_run_kind_and_the_table_uses_listed_names() {
        assert_eq!(Tier::of(RunKind::Conversation), Tier::Converse);
        assert_eq!(Tier::of(RunKind::Research), Tier::Produce);
        assert_eq!(Tier::of(RunKind::Document), Tier::Produce);
        assert_eq!(Tier::of(RunKind::Change), Tier::Change);
        for agent in AgentKind::ALL {
            for tier in [Tier::Converse, Tier::Produce, Tier::Change] {
                let setup = setup(agent, tier);
                assert!(agent.models().contains(&setup.model.as_deref().unwrap()));
                assert!(agent.efforts().contains(&setup.effort.as_deref().unwrap()));
                setup.check(agent).unwrap();
            }
        }
        assert_eq!(
            Plan::resolve(AgentKind::Claude, RunKind::Conversation).setup,
            AgentSetup::new("haiku", "low")
        );
        assert_eq!(
            Plan::resolve(AgentKind::Codex, RunKind::Document).setup,
            AgentSetup::new("gpt-6.1-terra", "medium")
        );
        assert_eq!(
            Plan::resolve(AgentKind::Agy, RunKind::Change).setup,
            AgentSetup::new("gemini-4-neon-high", "high")
        );
    }

    fn script(agent: AgentKind, kind: RunKind) -> String {
        launch(
            &Plan::resolve(agent, kind),
            Path::new("/data/runs"),
            Some(Path::new("/work/p")),
            Some(Path::new("/data/worktrees/0123456789abcdef/run-1/sub")),
        )
        .unwrap()
        .argv[4]
            .clone()
    }

    #[test]
    fn change_flags_follow_d8_and_start_in_the_worktree() {
        assert_eq!(
            script(AgentKind::Claude, RunKind::Change),
            "exec claude --model opus --effort high --permission-mode auto --add-dir \"$NOA_EMBER_DIR\""
        );
        assert_eq!(
            script(AgentKind::Codex, RunKind::Change),
            "exec codex -m gpt-6.2-sol -c model_reasoning_effort=high -C \"$NOA_EMBER_WORKTREE\" -s workspace-write -a never -c sandbox_workspace_write.exclude_slash_tmp=true -c sandbox_workspace_write.exclude_tmpdir_env_var=true --add-dir \"$NOA_EMBER_DIR\""
        );
        assert_eq!(
            script(AgentKind::Agy, RunKind::Change),
            "exec agy --model gemini-4-neon-high --effort high --mode auto"
        );
        let worktree = Path::new("/data/worktrees/0123456789abcdef/run-1/sub");
        for agent in AgentKind::ALL {
            let at = launch(
                &Plan::resolve(agent, RunKind::Change),
                Path::new("/data/work/t2/run-1"),
                Some(Path::new("/work/p")),
                Some(worktree),
            )
            .unwrap();
            assert_eq!(at.cwd, worktree);
            assert_eq!(
                at.env,
                [
                    (DIR_VAR.to_owned(), "/data/work/t2/run-1".to_owned()),
                    (WORKTREE_VAR.to_owned(), worktree.display().to_string()),
                ]
            );
            // Without a worktree there is no change run.
            assert!(
                launch(
                    &Plan::resolve(agent, RunKind::Change),
                    Path::new("/data"),
                    Some(Path::new("/work/p")),
                    None
                )
                .is_err()
            );
        }
    }

    #[test]
    fn read_only_flags_are_the_probed_ones() {
        assert_eq!(
            script(AgentKind::Claude, RunKind::Conversation),
            "exec claude --model haiku --effort low --restricted --permission-mode dontAsk --allowed-tools Read Glob Grep \"Edit(/$NOA_EMBER_DIR/**)\" --add-dir \"$NOA_EMBER_DIR\""
        );
        assert_eq!(
            script(AgentKind::Codex, RunKind::Research),
            "exec codex -m gpt-6.1-terra -c model_reasoning_effort=medium -C \"$NOA_EMBER_DIR\" -s workspace-write -a never -c sandbox_workspace_write.exclude_slash_tmp=true -c sandbox_workspace_write.exclude_tmpdir_env_var=true"
        );
        assert_eq!(
            script(AgentKind::Agy, RunKind::Document),
            "exec agy --model gemini-4-argon-medium --effort medium --mode plan --settings \"$NOA_EMBER_AGY_SETTINGS\""
        );
        // A setup that would splice shell syntax into the script is refused.
        let mut plan = Plan::resolve(AgentKind::Claude, RunKind::Conversation);
        plan.setup.model = Some("haiku;rm".into());
        assert!(launch(&plan, Path::new("/data"), None, None).is_err());
        assert!(
            launch(
                &Plan::resolve(AgentKind::Claude, RunKind::Document),
                Path::new("rel"),
                None,
                None
            )
            .is_err()
        );
    }

    #[test]
    fn each_cli_starts_in_its_directory_with_its_environment() {
        let dir = Path::new("/data/runs/run-1");
        let project = Path::new("/work/p");
        let at = |agent| {
            launch(
                &Plan::resolve(agent, RunKind::Document),
                dir,
                Some(project),
                None,
            )
            .unwrap()
        };
        assert_eq!(at(AgentKind::Claude).cwd, project);
        assert_eq!(at(AgentKind::Agy).cwd, project);
        assert_eq!(at(AgentKind::Codex).cwd, dir);
        assert_eq!(
            at(AgentKind::Codex).env,
            [(DIR_VAR.to_owned(), "/data/runs/run-1".to_owned())]
        );
        let global = launch(
            &Plan::resolve(AgentKind::Claude, RunKind::Document),
            dir,
            None,
            None,
        )
        .unwrap();
        assert_eq!(global.cwd, dir);
        let settings: serde_json::Value =
            serde_json::from_str(&at(AgentKind::Agy).env[1].1).unwrap();
        assert_eq!(
            settings,
            serde_json::json!({"permissions": {
                "allow": ["write_file(/data/runs/run-1)", "read_file(/work/p)"],
                "deny": ["command(*)", "write_file(/work/p)"],
            }})
        );
        let settings: serde_json::Value = serde_json::from_str(&agy_settings(dir, None)).unwrap();
        assert_eq!(
            settings["permissions"]["deny"],
            serde_json::json!(["command(*)"])
        );
        assert_eq!(
            settings["permissions"]["allow"],
            serde_json::json!(["write_file(/data/runs/run-1)"])
        );
    }

    /// The words the agent receives once a real shell expands the script,
    /// with paths that hold spaces, quotes and JSON.
    fn expanded(shell: &str, agent: AgentKind) -> Vec<String> {
        let dir = Path::new("/data/Application Support/it's \"q\"/runs");
        let project = Path::new("/work/my $HOME project");
        let launch = launch(
            &Plan::resolve(agent, RunKind::Document),
            dir,
            Some(project),
            None,
        )
        .unwrap();
        let script =
            launch.argv[4].replacen(&format!("exec {}", agent.command()), "printf '%s\\n'", 1);
        let out = std::process::Command::new(shell)
            .args(["-c", &script])
            .envs(launch.env.iter().cloned())
            .output()
            .unwrap();
        assert!(out.status.success(), "{shell}: {out:?}");
        String::from_utf8(out.stdout)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn paths_and_json_reach_the_agent_as_single_words() {
        let dir = "/data/Application Support/it's \"q\"/runs";
        for shell in ["/bin/sh", "/bin/zsh", "/bin/bash"] {
            if !Path::new(shell).exists() {
                continue;
            }
            let claude = expanded(shell, AgentKind::Claude);
            assert!(
                claude.contains(&format!("Edit(/{dir}/**)")),
                "{shell}: {claude:?}"
            );
            assert!(claude[claude.len() - 1] == dir, "{shell}: {claude:?}");
            assert!(claude.iter().any(|w| w.starts_with("Edit(//data/")));
            let codex = expanded(shell, AgentKind::Codex);
            assert_eq!(
                codex[codex.iter().position(|w| w == "-C").unwrap() + 1],
                dir
            );
            let agy = expanded(shell, AgentKind::Agy);
            let json = &agy[agy.iter().position(|w| w == "--settings").unwrap() + 1];
            let value: serde_json::Value = serde_json::from_str(json).unwrap();
            assert_eq!(
                value["permissions"]["allow"][0],
                format!("write_file({dir})")
            );
            assert_eq!(
                value["permissions"]["deny"][1],
                "write_file(/work/my $HOME project)"
            );
            // T2: the worktree and the reply area, each one word.
            let worktree = Path::new("/data/my $HOME store/worktrees/0123456789abcdef/run-1");
            let change = launch(
                &Plan::resolve(AgentKind::Codex, RunKind::Change),
                Path::new(dir),
                Some(Path::new("/work/my $HOME project")),
                Some(worktree),
            )
            .unwrap();
            let script = change.argv[4].replacen("exec codex", "printf '%s\\n'", 1);
            let out = std::process::Command::new(shell)
                .args(["-c", &script])
                .envs(change.env.iter().cloned())
                .output()
                .unwrap();
            let words: Vec<String> = String::from_utf8(out.stdout)
                .unwrap()
                .lines()
                .map(str::to_owned)
                .collect();
            let at = |flag: &str| words[words.iter().position(|w| w == flag).unwrap() + 1].clone();
            assert_eq!(at("-C"), worktree.display().to_string(), "{shell}");
            assert_eq!(at("--add-dir"), dir, "{shell}");
        }
    }
}
