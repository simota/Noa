//! Maps the config's launch settings (`command`, `initial-command`,
//! `working-directory`, `env`, `term`, `shell-integration`) onto the
//! [`PtyConfig`] a local pane is spawned with.
//!
//! Kept free of `App` so the precedence rules are unit-testable: an
//! explicit request (CLI `-e`, a scripted spawn, a restored or inherited
//! directory) always wins over the config, and the config over Noa's
//! built-in defaults.

use std::path::Path;

use noa_config::{LaunchCommand, LaunchConfig};
use noa_core::GridSize;
use noa_pty::PtyConfig;

/// The parts of a pane spawn that come from the request rather than the
/// config.
#[derive(Debug, Default)]
pub(crate) struct PaneLaunchRequest {
    /// Run this instead of `command` (CLI `-e`, `initial-command`, a
    /// scripted spawn's argv).
    pub command: Option<LaunchCommand>,
    /// Start here instead of `working-directory` (a restored session, an
    /// inherited directory, a scripted spawn's cwd).
    pub cwd: Option<String>,
    /// Applied after the configured `env`, so the request wins.
    pub env: Vec<(String, String)>,
}

/// The [`PtyConfig`] for a local pane of `size`.
pub(crate) fn pane_pty_config(
    launch: &LaunchConfig,
    size: GridSize,
    request: PaneLaunchRequest,
    home: Option<&Path>,
) -> PtyConfig {
    let mut config = PtyConfig {
        size,
        term: launch.term.clone(),
        shell_integration: launch.shell_integration.enabled(),
        integration_shell: launch.shell_integration.forced_shell().map(str::to_string),
        ..PtyConfig::default()
    };
    if let Some(command) = request.command.as_ref().or(launch.command.as_ref()) {
        let forced = launch.shell_integration.forced_shell().is_some();
        let (shell, argv) = command.spawn_parts(home, forced);
        config.shell = shell;
        config.command = argv;
    }
    config.cwd = request
        .cwd
        .or_else(|| configured_working_directory(launch, home));
    config.env = launch.resolved_env();
    config.env.extend(request.env);
    config
}

/// `working-directory` resolved to a directory that exists. A missing one
/// is logged and the pane starts where Noa was started instead, rather
/// than failing to spawn at all.
fn configured_working_directory(launch: &LaunchConfig, home: Option<&Path>) -> Option<String> {
    let dir = launch.working_directory.resolve(home)?;
    if !dir.is_dir() {
        log::warn!(
            "config: working-directory {} is not a directory; starting in Noa's own directory",
            dir.display()
        );
        return None;
    }
    match dir.into_os_string().into_string() {
        Ok(dir) => Some(dir),
        Err(dir) => {
            log::warn!("config: working-directory {dir:?} is not UTF-8; ignored");
            None
        }
    }
}

/// The command the first pane runs: the CLI `-e` argv, else
/// `initial-command`. Later panes run `command` (or the shell).
pub(crate) fn initial_launch_command(
    cli_command: Option<&[String]>,
    launch: &LaunchConfig,
) -> Option<LaunchCommand> {
    match cli_command.filter(|argv| !argv.is_empty()) {
        Some(argv) => Some(LaunchCommand::Direct(argv.to_vec())),
        None => launch.initial_command.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use noa_config::{EnvEdit, ShellIntegrationSetting, WorkingDirectory};

    fn size() -> GridSize {
        GridSize::new(80, 24)
    }

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("noa-launch-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn defaults_spawn_exactly_what_the_built_in_default_does() {
        let config = pane_pty_config(
            &LaunchConfig::default(),
            size(),
            PaneLaunchRequest::default(),
            None,
        );
        assert_eq!(
            config,
            PtyConfig {
                size: size(),
                ..PtyConfig::default()
            }
        );
    }

    #[test]
    fn a_configured_shell_keeps_login_and_integration() {
        let launch = LaunchConfig {
            command: Some(LaunchCommand::Shell("~/bin/fish".into())),
            ..LaunchConfig::default()
        };
        let config = pane_pty_config(
            &launch,
            size(),
            PaneLaunchRequest::default(),
            Some(Path::new("/home/u")),
        );
        assert_eq!(config.shell.as_deref(), Some("/home/u/bin/fish"));
        assert_eq!(config.command, None);
        assert!(config.login);
        assert!(config.shell_integration);
    }

    #[test]
    fn a_configured_command_line_runs_instead_of_the_shell() {
        let launch = LaunchConfig {
            command: LaunchCommand::parse("tmux new -A -s main"),
            ..LaunchConfig::default()
        };
        let config = pane_pty_config(&launch, size(), PaneLaunchRequest::default(), None);
        assert_eq!(config.shell, None);
        assert_eq!(
            config.command,
            Some(vec![
                "/bin/sh".into(),
                "-c".into(),
                "tmux new -A -s main".into()
            ])
        );
    }

    #[test]
    fn a_requested_command_wins_over_the_configured_one() {
        let launch = LaunchConfig {
            command: Some(LaunchCommand::Shell("fish".into())),
            ..LaunchConfig::default()
        };
        let request = PaneLaunchRequest {
            command: Some(LaunchCommand::Direct(vec!["htop".into()])),
            ..PaneLaunchRequest::default()
        };
        let config = pane_pty_config(&launch, size(), request, None);
        assert_eq!(config.shell, None);
        assert_eq!(config.command, Some(vec!["htop".to_string()]));
    }

    #[test]
    fn working_directory_applies_only_without_a_requested_cwd() {
        let dir = temp_dir("wd");
        let launch = LaunchConfig {
            working_directory: WorkingDirectory::Path(dir.to_string_lossy().into_owned()),
            ..LaunchConfig::default()
        };
        let configured = pane_pty_config(&launch, size(), PaneLaunchRequest::default(), None);
        assert_eq!(
            configured.cwd.as_deref(),
            Some(dir.to_string_lossy().as_ref())
        );

        let request = PaneLaunchRequest {
            cwd: Some("/".into()),
            ..PaneLaunchRequest::default()
        };
        let requested = pane_pty_config(&launch, size(), request, None);
        assert_eq!(requested.cwd.as_deref(), Some("/"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn working_directory_home_and_missing_directories() {
        let home = temp_dir("home");
        let launch = LaunchConfig {
            working_directory: WorkingDirectory::Home,
            ..LaunchConfig::default()
        };
        let config = pane_pty_config(&launch, size(), PaneLaunchRequest::default(), Some(&home));
        assert_eq!(config.cwd.as_deref(), Some(home.to_string_lossy().as_ref()));

        // A directory that does not exist falls back to inheriting rather
        // than failing the spawn.
        let launch = LaunchConfig {
            working_directory: WorkingDirectory::Path("~/no-such-dir".into()),
            ..LaunchConfig::default()
        };
        let config = pane_pty_config(&launch, size(), PaneLaunchRequest::default(), Some(&home));
        assert_eq!(config.cwd, None);
        let _ = std::fs::remove_dir_all(home);
    }

    #[test]
    fn configured_env_comes_first_so_a_requested_env_wins() {
        let launch = LaunchConfig {
            env: vec![
                EnvEdit::parse("EDITOR=nvim").unwrap(),
                EnvEdit::parse("A=1").unwrap(),
            ],
            ..LaunchConfig::default()
        };
        let request = PaneLaunchRequest {
            env: vec![("A".into(), "2".into())],
            ..PaneLaunchRequest::default()
        };
        let config = pane_pty_config(&launch, size(), request, None);
        assert_eq!(
            config.env,
            vec![
                ("EDITOR".to_string(), "nvim".to_string()),
                ("A".to_string(), "1".to_string()),
                ("A".to_string(), "2".to_string()),
            ]
        );
    }

    // `shell-integration = bash` declares an unprefixed wrapper a shell, so
    // it gets the integration; `direct:` still opts out.
    #[test]
    fn forced_integration_makes_a_wrapper_a_shell() {
        let launch = LaunchConfig {
            command: LaunchCommand::parse("/opt/bin/my-shell"),
            shell_integration: ShellIntegrationSetting::Bash,
            ..LaunchConfig::default()
        };
        let config = pane_pty_config(&launch, size(), PaneLaunchRequest::default(), None);
        assert_eq!(config.shell.as_deref(), Some("/opt/bin/my-shell"));
        assert_eq!(config.command, None);
        assert_eq!(config.integration_shell.as_deref(), Some("bash"));

        let launch = LaunchConfig {
            command: LaunchCommand::parse("direct:/opt/bin/my-shell"),
            ..launch
        };
        let config = pane_pty_config(&launch, size(), PaneLaunchRequest::default(), None);
        assert_eq!(config.command, Some(vec!["/opt/bin/my-shell".to_string()]));

        let launch = LaunchConfig {
            command: LaunchCommand::parse("tmux"),
            ..LaunchConfig::default()
        };
        let config = pane_pty_config(&launch, size(), PaneLaunchRequest::default(), None);
        assert_eq!(config.command, Some(vec!["tmux".to_string()]));
    }

    #[test]
    fn term_and_shell_integration_settings() {
        let launch = LaunchConfig {
            term: "xterm-ghostty".into(),
            shell_integration: ShellIntegrationSetting::None,
            ..LaunchConfig::default()
        };
        let config = pane_pty_config(&launch, size(), PaneLaunchRequest::default(), None);
        assert_eq!(config.term, "xterm-ghostty");
        assert!(!config.shell_integration);
        assert_eq!(config.integration_shell, None);

        let launch = LaunchConfig {
            shell_integration: ShellIntegrationSetting::Zsh,
            ..LaunchConfig::default()
        };
        let config = pane_pty_config(&launch, size(), PaneLaunchRequest::default(), None);
        assert!(config.shell_integration);
        assert_eq!(config.integration_shell.as_deref(), Some("zsh"));
    }

    #[test]
    fn the_cli_command_wins_over_initial_command() {
        let launch = LaunchConfig {
            initial_command: Some(LaunchCommand::Shell("fish".into())),
            ..LaunchConfig::default()
        };
        let argv = vec!["htop".to_string()];
        assert_eq!(
            initial_launch_command(Some(&argv), &launch),
            Some(LaunchCommand::Direct(argv.clone()))
        );
        assert_eq!(
            initial_launch_command(None, &launch),
            Some(LaunchCommand::Shell("fish".into()))
        );
        assert_eq!(
            initial_launch_command(Some(&[]), &launch),
            Some(LaunchCommand::Shell("fish".into()))
        );
        assert_eq!(initial_launch_command(None, &LaunchConfig::default()), None);
    }

    /// Output of a real child spawned from `config`, until it exits.
    fn run_to_exit(config: PtyConfig) -> String {
        let pty = noa_pty::Pty::spawn(config).expect("spawn");
        let mut out = Vec::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            match pty
                .event_rx()
                .recv_timeout(std::time::Duration::from_millis(200))
            {
                Ok(noa_pty::PtyEvent::Data(chunk)) => out.extend_from_slice(&chunk),
                Ok(noa_pty::PtyEvent::Exit(_)) | Ok(noa_pty::PtyEvent::Error(_)) => break,
                Err(_) => {}
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    // Acceptance: a config's `command`, `env`, `term` and
    // `working-directory` reach a real child through a pty.
    #[test]
    fn a_spawned_child_sees_the_configured_launch() {
        let dir = temp_dir("e2e");
        let (overrides, diagnostics) = noa_config::parse_overrides(
            Path::new("/tmp/noa-launch-e2e"),
            &format!(
                "command = shell:printf '<%s|%s|%s|%s>' \"$TERM\" \"$EDITOR\" \"${{GONE-unset}}\" \"$(pwd -P)\"\n\
                 working-directory = {}\n\
                 env = EDITOR=nvim\nenv = GONE=x\nenv = GONE=\n\
                 term = xterm\n",
                dir.display()
            ),
        );
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        let launch = overrides
            .apply_to(noa_config::StartupConfig::default())
            .launch;
        let config = pane_pty_config(&launch, size(), PaneLaunchRequest::default(), None);

        let output = run_to_exit(config);
        let real_dir = std::fs::canonicalize(&dir).unwrap();
        assert!(
            output.contains(&format!("<xterm|nvim|unset|{}>", real_dir.display())),
            "{output:?}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    // Acceptance: `initial-command` runs in the first pane only; the next
    // pane runs `command`.
    #[test]
    fn initial_command_then_command() {
        let launch = LaunchConfig {
            command: LaunchCommand::parse("direct:/bin/echo later"),
            initial_command: LaunchCommand::parse("shell:echo first"),
            ..LaunchConfig::default()
        };
        let mut slot = initial_launch_command(None, &launch);
        let first = pane_pty_config(
            &launch,
            size(),
            PaneLaunchRequest {
                command: slot.take(),
                ..PaneLaunchRequest::default()
            },
            None,
        );
        let second = pane_pty_config(
            &launch,
            size(),
            PaneLaunchRequest {
                command: slot.take(),
                ..PaneLaunchRequest::default()
            },
            None,
        );
        assert!(run_to_exit(first).contains("first"));
        assert!(run_to_exit(second).contains("later"));
    }
}
