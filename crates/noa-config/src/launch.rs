//! Launch settings: what a new pane runs, where it starts, and with which
//! environment — Ghostty's `command`, `initial-command`,
//! `working-directory`, `window-inherit-working-directory`, `env`, `term`
//! and `shell-integration` keys.
//!
//! The config crate only parses and resolves these into plain values; the
//! app maps them onto `noa_pty::PtyConfig` when it spawns a pane.

use std::path::{Path, PathBuf};

/// `TERM` for a pane's child when `term` is unset.
pub const DEFAULT_TERM: &str = "xterm-256color";

/// Longest accepted `term` value. terminfo names are short; this only
/// rejects pasted garbage.
const MAX_TERM_LEN: usize = 64;

/// Shells that accept `-l` for a login shell and that a bare `command =
/// NAME` means as "use this shell". Any other single program runs directly
/// with no extra arguments, since `-l` would be an option it does not know
/// (`command = tmux` must not become `tmux -l`).
const LOGIN_SHELLS: &[&str] = &[
    "sh", "bash", "zsh", "fish", "ksh", "mksh", "dash", "tcsh", "csh", "nu",
];

/// The program a pane runs (`command`, `initial-command`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchCommand {
    /// A shell program, by name or path: started as a login shell with
    /// shell integration chosen from its name, like the default shell.
    /// An unprefixed single word naming a known shell (`command = fish`).
    Shell(String),
    /// An unprefixed single word that is not a known shell
    /// (`command = tmux`): run as is, with no arguments added — unless
    /// `shell-integration` names a shell, which declares it a wrapper or
    /// renamed shell, and it is then started like [`Self::Shell`].
    Program(String),
    /// An argv run as given: no login flag, no shell integration, whatever
    /// `shell-integration` says. `direct:ARGS` (split on whitespace).
    Direct(Vec<String>),
    /// A command line run by `/bin/sh -c`. `shell:LINE`, or an unprefixed
    /// value with whitespace (`command = tmux new -A -s main`).
    ShellLine(String),
}

impl LaunchCommand {
    /// Parse a `command` / `initial-command` value. `None` for an empty
    /// value or an empty `direct:` / `shell:` body.
    pub fn parse(value: &str) -> Option<Self> {
        let value = value.trim();
        if value.is_empty() || value.contains('\0') {
            return None;
        }
        if let Some(rest) = value.strip_prefix("direct:") {
            let argv: Vec<String> = rest.split_whitespace().map(str::to_string).collect();
            return (!argv.is_empty()).then_some(Self::Direct(argv));
        }
        if let Some(rest) = value.strip_prefix("shell:") {
            let line = rest.trim();
            return (!line.is_empty()).then(|| Self::ShellLine(line.to_string()));
        }
        if value.split_whitespace().nth(1).is_some() {
            return Some(Self::ShellLine(value.to_string()));
        }
        if is_login_shell(value) {
            Some(Self::Shell(value.to_string()))
        } else {
            Some(Self::Program(value.to_string()))
        }
    }

    /// The value as written back to a config file; parses to `self`.
    pub fn config_value(&self) -> String {
        match self {
            Self::Shell(program) | Self::Program(program) => program.clone(),
            Self::Direct(argv) => format!("direct:{}", argv.join(" ")),
            Self::ShellLine(line) => format!("shell:{line}"),
        }
    }

    /// What to spawn, with `~/` in a program path expanded against `home`:
    /// `(shell, argv)`. A [`Self::Shell`] fills only `shell` (the child
    /// keeps its login flag and shell integration); the other forms fill
    /// only `argv`, which runs instead of any shell. A [`Self::Program`] is
    /// a shell only when `forced_integration` (`shell-integration = bash`,
    /// `zsh` or `fish`) says what kind of shell it is.
    pub fn spawn_parts(
        &self,
        home: Option<&Path>,
        forced_integration: bool,
    ) -> (Option<String>, Option<Vec<String>>) {
        match self {
            Self::Shell(program) => (Some(expand_home(program, home)), None),
            Self::Program(program) if forced_integration => {
                (Some(expand_home(program, home)), None)
            }
            Self::Program(program) => (None, Some(vec![expand_home(program, home)])),
            Self::Direct(argv) => {
                let mut argv = argv.clone();
                if let Some(program) = argv.first_mut() {
                    *program = expand_home(program, home);
                }
                (None, Some(argv))
            }
            Self::ShellLine(line) => (
                None,
                Some(vec!["/bin/sh".to_string(), "-c".to_string(), line.clone()]),
            ),
        }
    }
}

fn is_login_shell(program: &str) -> bool {
    Path::new(program)
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| LOGIN_SHELLS.contains(&name))
}

/// Where a pane starts when nothing more specific (a restored session, an
/// inherited directory, a scripted spawn) names one (`working-directory`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum WorkingDirectory {
    /// The directory Noa itself was started in.
    #[default]
    Inherit,
    /// The user's home directory.
    Home,
    /// An absolute path, or one starting with `~/`.
    Path(String),
}

impl WorkingDirectory {
    pub fn parse(value: &str) -> Option<Self> {
        let value = value.trim();
        match value {
            "" => None,
            "inherit" => Some(Self::Inherit),
            "home" => Some(Self::Home),
            _ if value.contains('\0') => None,
            _ if value == "~" || value.starts_with("~/") || Path::new(value).is_absolute() => {
                Some(Self::Path(value.to_string()))
            }
            _ => None,
        }
    }

    pub fn config_value(&self) -> String {
        match self {
            Self::Inherit => "inherit".to_string(),
            Self::Home => "home".to_string(),
            Self::Path(path) => path.clone(),
        }
    }

    /// The directory this resolves to, `None` for [`Self::Inherit`] (or
    /// [`Self::Home`] / a `~` path without a known home directory). Whether
    /// it exists is the spawner's question.
    pub fn resolve(&self, home: Option<&Path>) -> Option<PathBuf> {
        match self {
            Self::Inherit => None,
            Self::Home => home.map(Path::to_path_buf),
            Self::Path(path) => {
                if path == "~" {
                    home.map(Path::to_path_buf)
                } else if let Some(rest) = path.strip_prefix("~/") {
                    home.map(|home| home.join(rest))
                } else {
                    Some(PathBuf::from(path))
                }
            }
        }
    }
}

/// One `env = ...` directive, applied in config order.
#[derive(Clone, PartialEq, Eq)]
pub enum EnvEdit {
    /// `env =`: drop every variable set so far.
    Clear,
    /// `env = KEY=VALUE`.
    Set { key: String, value: String },
    /// `env = KEY=`: drop `KEY` set by an earlier directive. Variables
    /// inherited from Noa's own environment are untouched.
    Remove { key: String },
}

impl std::fmt::Debug for EnvEdit {
    // Values can be tokens; Debug output (logs, `{:?}` of a config) shows
    // only the names.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Clear => f.write_str("Clear"),
            Self::Set { key, .. } => write!(f, "Set({key}=<redacted>)"),
            Self::Remove { key } => write!(f, "Remove({key})"),
        }
    }
}

impl EnvEdit {
    /// Parse a non-empty `env` value. An empty value is [`Self::Clear`],
    /// which the caller decides (the parser sees no value at all).
    pub fn parse(value: &str) -> Option<Self> {
        let (key, value) = value.split_once('=')?;
        let key = key.trim();
        if !is_valid_env_key(key) || value.contains('\0') {
            return None;
        }
        if value.is_empty() {
            return Some(Self::Remove {
                key: key.to_string(),
            });
        }
        Some(Self::Set {
            key: key.to_string(),
            value: value.to_string(),
        })
    }

    pub fn config_value(&self) -> String {
        match self {
            Self::Clear => String::new(),
            Self::Set { key, value } => format!("{key}={value}"),
            Self::Remove { key } => format!("{key}="),
        }
    }
}

/// POSIX-portable names only: letters, digits and `_`, not starting with a
/// digit. Anything else either cannot be exported by a shell or is a typo.
fn is_valid_env_key(key: &str) -> bool {
    let mut chars = key.chars();
    chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// `edits` applied in order: the variables a pane's child gets on top of
/// Noa's own environment, in first-set order, each name once.
pub fn resolve_env(edits: &[EnvEdit]) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = Vec::new();
    for edit in edits {
        match edit {
            EnvEdit::Clear => env.clear(),
            EnvEdit::Set { key, value } => match env.iter_mut().find(|(name, _)| name == key) {
                Some(entry) => entry.1 = value.clone(),
                None => env.push((key.clone(), value.clone())),
            },
            EnvEdit::Remove { key } => env.retain(|(name, _)| name != key),
        }
    }
    env
}

/// Validate a `term` value: printable ASCII without whitespace.
pub fn parse_term(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty()
        && value.len() <= MAX_TERM_LEN
        && value.bytes().all(|b| b.is_ascii_graphic()))
    .then(|| value.to_string())
}

/// `shell-integration`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ShellIntegrationSetting {
    /// Pick the integration from the shell's name (zsh, bash and fish).
    #[default]
    Detect,
    /// No integration: the shell starts exactly as configured.
    None,
    /// Use this shell's integration whatever the program is called (a
    /// wrapper script, or a shell installed under another name).
    Bash,
    Zsh,
    Fish,
}

impl ShellIntegrationSetting {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "detect" => Some(Self::Detect),
            "none" => Some(Self::None),
            "bash" => Some(Self::Bash),
            "zsh" => Some(Self::Zsh),
            "fish" => Some(Self::Fish),
            _ => None,
        }
    }

    pub fn config_value(self) -> &'static str {
        match self {
            Self::Detect => "detect",
            Self::None => "none",
            Self::Bash => "bash",
            Self::Zsh => "zsh",
            Self::Fish => "fish",
        }
    }

    /// Whether any integration is injected.
    pub fn enabled(self) -> bool {
        self != Self::None
    }

    /// The shell name to choose the integration by instead of the spawned
    /// program's, for a forced setting.
    pub fn forced_shell(self) -> Option<&'static str> {
        match self {
            Self::Bash => Some("bash"),
            Self::Zsh => Some("zsh"),
            Self::Fish => Some("fish"),
            Self::Detect | Self::None => None,
        }
    }
}

/// Resolved launch settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchConfig {
    /// `command`: what every new pane runs. `None`: the user's shell.
    pub command: Option<LaunchCommand>,
    /// `initial-command`: what only the first pane Noa starts runs, before
    /// falling back to [`Self::command`]. The CLI `-e` takes precedence.
    pub initial_command: Option<LaunchCommand>,
    /// `working-directory`.
    pub working_directory: WorkingDirectory,
    /// `window-inherit-working-directory`: a new tab, window or split starts
    /// in the focused pane's directory. Off: it starts in
    /// [`Self::working_directory`].
    pub window_inherit_working_directory: bool,
    /// `env`, in config order; see [`resolve_env`].
    pub env: Vec<EnvEdit>,
    /// `term`: `TERM` for the child.
    pub term: String,
    /// `shell-integration`.
    pub shell_integration: ShellIntegrationSetting,
}

impl Default for LaunchConfig {
    fn default() -> Self {
        Self {
            command: None,
            initial_command: None,
            working_directory: WorkingDirectory::Inherit,
            window_inherit_working_directory: true,
            env: Vec::new(),
            term: DEFAULT_TERM.to_string(),
            shell_integration: ShellIntegrationSetting::Detect,
        }
    }
}

impl LaunchConfig {
    /// The variables `env` resolves to.
    pub fn resolved_env(&self) -> Vec<(String, String)> {
        resolve_env(&self.env)
    }
}

/// Launch settings from one config layer; unset fields defer to lower
/// layers. `env` edits accumulate across layers, lowest first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchOverrides {
    pub command: Option<LaunchCommand>,
    pub initial_command: Option<LaunchCommand>,
    pub working_directory: Option<WorkingDirectory>,
    pub window_inherit_working_directory: Option<bool>,
    pub env: Vec<EnvEdit>,
    pub term: Option<String>,
    pub shell_integration: Option<ShellIntegrationSetting>,
}

impl LaunchOverrides {
    pub fn merge(self, higher_priority: Self) -> Self {
        let mut env = self.env;
        env.extend(higher_priority.env);
        Self {
            command: higher_priority.command.or(self.command),
            initial_command: higher_priority.initial_command.or(self.initial_command),
            working_directory: higher_priority.working_directory.or(self.working_directory),
            window_inherit_working_directory: higher_priority
                .window_inherit_working_directory
                .or(self.window_inherit_working_directory),
            env,
            term: higher_priority.term.or(self.term),
            shell_integration: higher_priority.shell_integration.or(self.shell_integration),
        }
    }

    pub fn apply_to(self, base: LaunchConfig) -> LaunchConfig {
        let mut env = base.env;
        env.extend(self.env);
        LaunchConfig {
            command: self.command.or(base.command),
            initial_command: self.initial_command.or(base.initial_command),
            working_directory: self.working_directory.unwrap_or(base.working_directory),
            window_inherit_working_directory: self
                .window_inherit_working_directory
                .unwrap_or(base.window_inherit_working_directory),
            env,
            term: self.term.unwrap_or(base.term),
            shell_integration: self.shell_integration.unwrap_or(base.shell_integration),
        }
    }
}

fn expand_home(program: &str, home: Option<&Path>) -> String {
    match (program.strip_prefix("~/"), home) {
        (Some(rest), Some(home)) => home.join(rest).to_string_lossy().into_owned(),
        _ => program.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bare_shell_name_or_path_is_a_login_shell() {
        assert_eq!(
            LaunchCommand::parse("fish"),
            Some(LaunchCommand::Shell("fish".into()))
        );
        assert_eq!(
            LaunchCommand::parse("/opt/homebrew/bin/zsh"),
            Some(LaunchCommand::Shell("/opt/homebrew/bin/zsh".into()))
        );
        assert_eq!(
            LaunchCommand::parse("~/bin/nu"),
            Some(LaunchCommand::Shell("~/bin/nu".into()))
        );
    }

    #[test]
    fn a_bare_non_shell_program_runs_directly_without_a_login_flag() {
        assert_eq!(
            LaunchCommand::parse("tmux"),
            Some(LaunchCommand::Program("tmux".into()))
        );
    }

    #[test]
    fn a_value_with_arguments_runs_through_sh() {
        let command = LaunchCommand::parse("tmux new -A -s main").unwrap();
        assert_eq!(
            command,
            LaunchCommand::ShellLine("tmux new -A -s main".into())
        );
        assert_eq!(
            command.spawn_parts(None, false),
            (
                None,
                Some(vec![
                    "/bin/sh".into(),
                    "-c".into(),
                    "tmux new -A -s main".into()
                ])
            )
        );
    }

    #[test]
    fn prefixes_choose_the_form_explicitly() {
        assert_eq!(
            LaunchCommand::parse("direct:/usr/bin/env  python3 -q"),
            Some(LaunchCommand::Direct(vec![
                "/usr/bin/env".into(),
                "python3".into(),
                "-q".into()
            ]))
        );
        assert_eq!(
            LaunchCommand::parse("shell:fish"),
            Some(LaunchCommand::ShellLine("fish".into()))
        );
        assert_eq!(LaunchCommand::parse("direct:   "), None);
        assert_eq!(LaunchCommand::parse("shell:"), None);
        assert_eq!(LaunchCommand::parse("   "), None);
    }

    #[test]
    fn config_values_round_trip() {
        for value in ["fish", "tmux", "direct:a b c", "shell:echo hi; exec zsh"] {
            let command = LaunchCommand::parse(value).unwrap();
            assert_eq!(LaunchCommand::parse(&command.config_value()), Some(command));
        }
        let spaced = LaunchCommand::parse("tmux new -A").unwrap();
        assert_eq!(LaunchCommand::parse(&spaced.config_value()), Some(spaced));
    }

    #[test]
    fn spawn_parts_expand_home_in_the_program_only() {
        let home = Path::new("/home/u");
        assert_eq!(
            LaunchCommand::Shell("~/bin/fish".into()).spawn_parts(Some(home), false),
            (Some("/home/u/bin/fish".into()), None)
        );
        assert_eq!(
            LaunchCommand::Direct(vec!["~/bin/tool".into(), "~/x".into()])
                .spawn_parts(Some(home), true),
            (None, Some(vec!["/home/u/bin/tool".into(), "~/x".into()]))
        );
        assert_eq!(
            LaunchCommand::Shell("~/bin/fish".into()).spawn_parts(None, false),
            (Some("~/bin/fish".into()), None)
        );
        // A wrapper is a shell only once `shell-integration` names its kind.
        let wrapper = LaunchCommand::parse("~/bin/my-shell").unwrap();
        assert_eq!(
            wrapper.spawn_parts(Some(home), false),
            (None, Some(vec!["/home/u/bin/my-shell".into()]))
        );
        assert_eq!(
            wrapper.spawn_parts(Some(home), true),
            (Some("/home/u/bin/my-shell".into()), None)
        );
    }

    #[test]
    fn working_directory_accepts_keywords_and_absolute_or_home_paths() {
        assert_eq!(
            WorkingDirectory::parse("home"),
            Some(WorkingDirectory::Home)
        );
        assert_eq!(
            WorkingDirectory::parse("inherit"),
            Some(WorkingDirectory::Inherit)
        );
        assert_eq!(
            WorkingDirectory::parse("/srv/code"),
            Some(WorkingDirectory::Path("/srv/code".into()))
        );
        assert_eq!(
            WorkingDirectory::parse("~/code"),
            Some(WorkingDirectory::Path("~/code".into()))
        );
        // Relative to what? Noa's own cwd differs between a Finder launch
        // and a shell launch, so a relative path is refused.
        assert_eq!(WorkingDirectory::parse("code"), None);
        assert_eq!(WorkingDirectory::parse(""), None);
    }

    #[test]
    fn working_directory_resolves_against_home() {
        let home = Path::new("/home/u");
        assert_eq!(WorkingDirectory::Inherit.resolve(Some(home)), None);
        assert_eq!(
            WorkingDirectory::Home.resolve(Some(home)),
            Some(PathBuf::from("/home/u"))
        );
        assert_eq!(
            WorkingDirectory::Path("~/code".into()).resolve(Some(home)),
            Some(PathBuf::from("/home/u/code"))
        );
        assert_eq!(
            WorkingDirectory::Path("~".into()).resolve(Some(home)),
            Some(PathBuf::from("/home/u"))
        );
        assert_eq!(WorkingDirectory::Path("~/code".into()).resolve(None), None);
        assert_eq!(
            WorkingDirectory::Path("/srv".into()).resolve(None),
            Some(PathBuf::from("/srv"))
        );
    }

    #[test]
    fn env_edits_set_replace_remove_and_clear_in_order() {
        let edits = [
            EnvEdit::parse("A=1").unwrap(),
            EnvEdit::parse("B=two words").unwrap(),
            EnvEdit::parse("A=3").unwrap(),
        ];
        assert_eq!(
            resolve_env(&edits),
            vec![
                ("A".to_string(), "3".to_string()),
                ("B".to_string(), "two words".to_string())
            ]
        );

        let mut edits = edits.to_vec();
        edits.push(EnvEdit::parse("A=").unwrap());
        assert_eq!(
            resolve_env(&edits),
            vec![("B".to_string(), "two words".to_string())]
        );

        edits.push(EnvEdit::Clear);
        edits.push(EnvEdit::parse("C=x=y").unwrap());
        assert_eq!(
            resolve_env(&edits),
            vec![("C".to_string(), "x=y".to_string())]
        );
    }

    #[test]
    fn env_rejects_malformed_names() {
        for value in ["noequals", "=1", "1A=x", "A B=x", "A-B=x", "A=\0"] {
            assert_eq!(EnvEdit::parse(value), None, "{value:?}");
        }
        assert!(EnvEdit::parse("_A1=x").is_some());
    }

    #[test]
    fn env_debug_never_prints_values() {
        let edit = EnvEdit::parse("API_TOKEN=secret").unwrap();
        let text = format!("{edit:?}");
        assert!(text.contains("API_TOKEN"));
        assert!(!text.contains("secret"));
    }

    #[test]
    fn term_rejects_whitespace_and_control_characters() {
        assert_eq!(parse_term(" xterm-ghostty "), Some("xterm-ghostty".into()));
        assert_eq!(parse_term("xterm 256color"), None);
        assert_eq!(parse_term("xterm\x1b"), None);
        assert_eq!(parse_term(""), None);
        assert_eq!(parse_term(&"x".repeat(65)), None);
    }

    #[test]
    fn shell_integration_values() {
        assert_eq!(
            ShellIntegrationSetting::parse("none"),
            Some(ShellIntegrationSetting::None)
        );
        assert!(!ShellIntegrationSetting::None.enabled());
        assert_eq!(ShellIntegrationSetting::Detect.forced_shell(), None);
        assert_eq!(ShellIntegrationSetting::Fish.forced_shell(), Some("fish"));
        // Ghostty also integrates elvish and nushell; Noa ships no scripts
        // for them, so the value is refused rather than silently ignored.
        assert_eq!(ShellIntegrationSetting::parse("elvish"), None);
        assert_eq!(ShellIntegrationSetting::parse("nushell"), None);
    }

    #[test]
    fn higher_layers_win_and_env_edits_accumulate() {
        let lower = LaunchOverrides {
            command: Some(LaunchCommand::Shell("bash".into())),
            term: Some("xterm".into()),
            env: vec![EnvEdit::parse("A=1").unwrap()],
            ..Default::default()
        };
        let higher = LaunchOverrides {
            command: Some(LaunchCommand::Shell("fish".into())),
            env: vec![EnvEdit::parse("B=2").unwrap()],
            ..Default::default()
        };
        let resolved = lower.merge(higher).apply_to(LaunchConfig::default());
        assert_eq!(resolved.command, Some(LaunchCommand::Shell("fish".into())));
        assert_eq!(resolved.term, "xterm");
        assert!(resolved.window_inherit_working_directory);
        assert_eq!(
            resolved.resolved_env(),
            vec![
                ("A".to_string(), "1".to_string()),
                ("B".to_string(), "2".to_string())
            ]
        );
    }
}
