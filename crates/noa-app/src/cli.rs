//! `+action` CLI mode, mirroring `ghostty +<action>`: `Noa +list-themes`
//! runs a one-shot query, prints to stdout, and exits without starting the
//! GUI event loop.
//!
//! Argv classification is the pure [`parse_invocation`] function and each
//! action's output is a pure `-> String` builder, so the binary stays a thin
//! dispatcher and every output shape is unit-testable without spawning a
//! process (or a window).

use std::ffi::OsString;
use std::io::{IsTerminal, Write};

use crate::commands::KeybindEngine;

// The preview drives the terminal through Unix termios.
#[cfg(unix)]
mod theme_preview;

/// One-shot CLI actions (`Noa +<action>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CliAction {
    Version,
    ListThemes,
    ListKeybinds,
    ListFonts,
    ShowConfig,
    ExplainConfig,
    ListActions,
    Help,
    Ctl,
    Skills,
    Remote,
}

impl CliAction {
    /// Every action, in the order `+list-actions` presents them.
    pub const ALL: [CliAction; 11] = [
        CliAction::Version,
        CliAction::ListThemes,
        CliAction::ListKeybinds,
        CliAction::ListFonts,
        CliAction::ShowConfig,
        CliAction::ExplainConfig,
        CliAction::ListActions,
        CliAction::Help,
        CliAction::Ctl,
        CliAction::Skills,
        CliAction::Remote,
    ];

    /// The action name as typed after `+` on the command line.
    pub fn name(self) -> &'static str {
        match self {
            Self::Version => "version",
            Self::ListThemes => "list-themes",
            Self::ListKeybinds => "list-keybinds",
            Self::ListFonts => "list-fonts",
            Self::ShowConfig => "show-config",
            Self::ExplainConfig => "explain-config",
            Self::ListActions => "list-actions",
            Self::Help => "help",
            Self::Ctl => "ctl",
            Self::Skills => "skills",
            Self::Remote => "remote",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|action| action.name() == name)
    }

    fn summary(self) -> &'static str {
        match self {
            Self::Version => "Show version and build information.",
            Self::ListThemes => "Preview bundled themes, or list them (annotated light/dark).",
            Self::ListKeybinds => "List the effective keybindings (chord = action).",
            Self::ListFonts => "List system font families.",
            Self::ShowConfig => "Show the resolved effective configuration.",
            Self::ExplainConfig => "Explain one config option or keybind action.",
            Self::ListActions => "List available +actions.",
            Self::Help => "Alias for +list-actions.",
            Self::Ctl => "Drive worker panes from a script (see +ctl --help).",
            Self::Skills => "Install or update the built-in agent skills (see +skills --help).",
            Self::Remote => {
                "Join a hub and approve devices for remote control (see +remote --help)."
            }
        }
    }
}

/// How the process was invoked, decided purely from argv.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Invocation {
    /// No `+action` argument: launch the GUI (clap parses the flags).
    Gui,
    /// `argv[1]` named a known `+action`.
    Action(CliAction),
    /// `argv[1]` started with `+` but named no known action (the payload is
    /// the name without the `+`).
    Unknown(String),
}

/// Classify raw argv (`args[0]` is the program name). Only `argv[1]` can
/// select an action, matching Ghostty's `ghostty +<action>` shape; anything
/// else falls through to the GUI flag parser.
pub fn parse_invocation<S: AsRef<str>>(args: &[S]) -> Invocation {
    let Some(first) = args.get(1).map(AsRef::as_ref) else {
        return Invocation::Gui;
    };
    let Some(name) = first.strip_prefix('+') else {
        return Invocation::Gui;
    };
    match CliAction::from_name(name) {
        Some(action) => Invocation::Action(action),
        None => Invocation::Unknown(name.to_string()),
    }
}

/// Execute `action` with the arguments after it, writing its report to
/// stdout (and config diagnostics to stderr). Returns once the output is
/// printed; the caller exits. `+explain-config` exits with status 1 itself
/// when it has nothing to explain, as Ghostty does.
pub fn run_action<S: AsRef<str>>(action: CliAction, args: &[S]) -> anyhow::Result<()> {
    let no_pager = args.iter().any(|arg| arg.as_ref() == "--no-pager");
    match action {
        CliAction::Version => print!("{}", version_output()),
        CliAction::ListThemes => {
            // Ghostty: the preview needs a terminal; piped output, or
            // `--plain`, gets the plain list.
            let plain = args.iter().any(|arg| arg.as_ref() == "--plain");
            let interactive =
                !plain && std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
            #[cfg(unix)]
            if interactive {
                theme_preview::run()?;
                return Ok(());
            }
            #[cfg(not(unix))]
            let _ = interactive;
            print!("{}", list_themes_output());
        }
        CliAction::ListKeybinds => {
            let (config, diagnostics) =
                noa_config::load_startup_config(noa_config::ConfigOverrides::default())?;
            for diagnostic in diagnostics {
                eprintln!("{}", diagnostic.message);
            }
            let (mut keybinds, diagnostics) =
                KeybindEngine::from_config(&config.keybinds, config.sidebar_hotkey.as_deref());
            for diagnostic in diagnostics {
                eprintln!("config keybind: {diagnostic}");
            }
            for diagnostic in
                keybinds.apply_scratch_terminal_key(config.scratch_terminal_key.as_deref())
            {
                eprintln!("config keybind: {diagnostic}");
            }
            print!("{}", list_keybinds_output(&keybinds));
        }
        CliAction::ListFonts => {
            let families = noa_font::list_families()?;
            print!("{}", list_fonts_output(&families));
        }
        CliAction::ShowConfig => {
            let (config, diagnostics) =
                noa_config::load_startup_config(noa_config::ConfigOverrides::default())?;
            for diagnostic in diagnostics {
                eprintln!("{}", diagnostic.message);
            }
            page(&noa_config::show_config(&config), no_pager);
        }
        CliAction::ExplainConfig => match explain_config_output(args) {
            Ok(text) => page(&text, no_pager),
            Err(ExplainError::Usage) => {
                eprint!("{EXPLAIN_CONFIG_USAGE}");
                std::process::exit(1);
            }
            Err(ExplainError::Unknown(name)) => {
                page(&format!("Unknown: '{name}'.\n"), no_pager);
                std::process::exit(1);
            }
        },
        CliAction::ListActions | CliAction::Help => print!("{}", list_actions_output()),
        CliAction::Ctl => {
            let args: Vec<String> = args.iter().map(|arg| arg.as_ref().to_string()).collect();
            let code = crate::ctl::run(&args);
            if code != crate::ctl::EXIT_OK {
                std::process::exit(code);
            }
        }
        CliAction::Skills => {
            let args: Vec<String> = args.iter().map(|arg| arg.as_ref().to_string()).collect();
            let code = crate::skills::run(&args);
            if code != 0 {
                std::process::exit(code);
            }
        }
        CliAction::Remote => {
            let args: Vec<String> = args.iter().map(|arg| arg.as_ref().to_string()).collect();
            let code = crate::remote_cli::run(&args);
            if code != 0 {
                std::process::exit(code);
            }
        }
    }
    Ok(())
}

/// Ghostty 1.4.0's CLI pager (`cli/Pager.zig`): when stdout is a terminal and
/// paging is not turned off, `text` goes to the pager's stdin instead.
fn page(text: &str, no_pager: bool) {
    let command = if no_pager || !std::io::stdout().is_terminal() {
        None
    } else {
        pager_command(std::env::var_os("NOA_PAGER"), std::env::var_os("PAGER"))
    };
    // Like Ghostty, the value is one program name (no shell word splitting),
    // and a pager that cannot be started falls back to stdout.
    let child = command.and_then(|command| {
        std::process::Command::new(command)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .ok()
    });
    let Some(mut child) = child else {
        print!("{text}");
        return;
    };
    if let Some(mut stdin) = child.stdin.take() {
        // Quitting the pager early closes the pipe; the rest is dropped.
        let _ = stdin.write_all(text.as_bytes());
    }
    let _ = child.wait();
}

/// `$NOA_PAGER` (Ghostty's `$GHOSTTY_PAGER`) > `$PAGER` > `less`. The first
/// variable that is set decides, and an empty value turns paging off.
fn pager_command(noa_pager: Option<OsString>, pager: Option<OsString>) -> Option<OsString> {
    match noa_pager.or(pager) {
        Some(command) if command.is_empty() => None,
        Some(command) => Some(command),
        None => Some(OsString::from("less")),
    }
}

const EXPLAIN_CONFIG_USAGE: &str = "Usage: Noa +explain-config <option>
       Noa +explain-config --option=<option>
       Noa +explain-config --keybind=<action>
";

/// The option reference `+explain-config` reads: `docs/CONFIGURATION.md`,
/// whose `| key | values | default | description |` rows are the one place
/// each option is documented (Ghostty generates the same text from its
/// `Config.zig` doc comments).
const CONFIGURATION_DOC: &str = include_str!("../../../docs/CONFIGURATION.md");

#[derive(Debug, PartialEq, Eq)]
enum ExplainError {
    Usage,
    Unknown(String),
}

/// Ghostty 1.4.0's `+explain-config`: `--option=NAME` explains a config
/// option, `--keybind=NAME` a keybind action, and a bare name tries the
/// option first, then the action. `--no-pager` is read by [`run_action`].
fn explain_config_output<S: AsRef<str>>(args: &[S]) -> Result<String, ExplainError> {
    let mut option = None;
    let mut keybind = None;
    let mut positional = None;
    for arg in args.iter().map(AsRef::as_ref) {
        if let Some(name) = arg.strip_prefix("--option=") {
            option = Some(name);
        } else if let Some(name) = arg.strip_prefix("--keybind=") {
            keybind = Some(name);
        } else if !arg.starts_with('-') {
            positional = Some(arg);
        }
    }
    let name = keybind
        .or(option)
        .or(positional)
        .ok_or(ExplainError::Usage)?;
    let text = if keybind.is_some() {
        explain_keybind(name)
    } else if option.is_some() {
        explain_option(name)
    } else {
        explain_option(name).or_else(|| explain_keybind(name))
    };
    text.ok_or_else(|| ExplainError::Unknown(name.to_string()))
}

fn explain_option(name: &str) -> Option<String> {
    let key = format!("`{name}`");
    CONFIGURATION_DOC.lines().find_map(|line| {
        let cells: Vec<&str> = line
            .strip_prefix("| ")?
            .strip_suffix(" |")?
            .split(" | ")
            .collect();
        match cells[..] {
            [row_key, values, default, description] if row_key == key => Some(format!(
                "{name}\n\n  Values:  {values}\n  Default: {default}\n\n{description}\n"
            )),
            _ => None,
        }
    })
}

fn explain_keybind(name: &str) -> Option<String> {
    let command = crate::commands::command_from_keybind_action(name)?;
    Some(format!(
        "{name}\n\n  Action:  {}\n\n{}\n",
        command.action_name(),
        crate::command_palette::command_palette_title(command)
    ))
}

/// The stderr report for an unrecognized `+action` (ends with a newline; the
/// caller prints it verbatim and exits with status 1).
pub fn unknown_action_message(name: &str) -> String {
    format!("Noa: unknown action: +{name}\n\n{}", list_actions_output())
}

fn version_output() -> String {
    let profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    format!(
        "Noa {}\nThe terminal for running coding agents in parallel\nbuild: {}-{} ({profile})\n",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::ARCH,
        std::env::consts::OS,
    )
}

/// One theme per line, in catalog order (the generated catalog is sorted by
/// name), annotated with a light/dark classification derived from the
/// theme's default background luminance.
fn list_themes_output() -> String {
    noa_theme::THEMES
        .iter()
        .map(|(name, theme)| format!("{name} ({})\n", theme_variant(theme)))
        .collect()
}

fn theme_variant(theme: &noa_theme::ThemeDef) -> &'static str {
    // Rec. 709 relative luminance of the default background: bright
    // backgrounds read as light themes, dark backgrounds as dark themes.
    let bg = theme.default_bg;
    let luma = 0.2126 * f32::from(bg.r) + 0.7152 * f32::from(bg.g) + 0.0722 * f32::from(bg.b);
    if luma >= 128.0 { "light" } else { "dark" }
}

/// One `chord = action` line per effective binding.
fn list_keybinds_output(keybinds: &KeybindEngine) -> String {
    keybinds
        .list()
        .into_iter()
        .map(|(chord, action)| format!("{chord} = {action}\n"))
        .collect()
}

fn list_fonts_output(families: &[String]) -> String {
    families
        .iter()
        .map(|family| format!("{family}\n"))
        .collect()
}

fn list_actions_output() -> String {
    let mut out = String::from("Available actions:\n");
    for action in CliAction::ALL {
        out.push_str(&format!("  +{:<13}  {}\n", action.name(), action.summary()));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::AppCommand;

    #[test]
    fn plus_argv1_selects_each_known_action() {
        for action in CliAction::ALL {
            let argv1 = format!("+{}", action.name());
            assert_eq!(
                parse_invocation(&["Noa", argv1.as_str()]),
                Invocation::Action(action),
                "{argv1} should parse"
            );
        }
    }

    #[test]
    fn non_plus_argv_launches_the_gui() {
        assert_eq!(parse_invocation(&["Noa"]), Invocation::Gui);
        assert_eq!(
            parse_invocation(&["Noa", "--cols", "100", "--rows", "30"]),
            Invocation::Gui
        );
        assert_eq!(
            parse_invocation(&["Noa", "--import-ghostty-config"]),
            Invocation::Gui
        );
        // A `+` later in argv is not an action selector.
        assert_eq!(parse_invocation(&["Noa", "--cols", "+1"]), Invocation::Gui);
    }

    #[test]
    fn unknown_plus_action_is_reported_by_name() {
        assert_eq!(
            parse_invocation(&["Noa", "+bogus"]),
            Invocation::Unknown("bogus".to_string())
        );
        assert_eq!(
            parse_invocation(&["Noa", "+"]),
            Invocation::Unknown(String::new())
        );
    }

    #[test]
    fn action_names_round_trip() {
        for action in CliAction::ALL {
            assert_eq!(CliAction::from_name(action.name()), Some(action));
        }
        assert_eq!(CliAction::from_name("bogus"), None);
    }

    #[test]
    fn version_output_names_the_binary_and_version() {
        let output = version_output();

        assert!(output.starts_with(&format!("Noa {}\n", env!("CARGO_PKG_VERSION"))));
        assert!(output.contains("build: "));
        assert!(output.ends_with('\n'));
    }

    #[test]
    fn list_themes_output_is_sorted_annotated_and_complete() {
        let output = list_themes_output();
        let lines: Vec<&str> = output.lines().collect();

        assert_eq!(lines.len(), noa_theme::THEMES.len());
        assert!(
            lines
                .iter()
                .all(|line| line.ends_with(" (light)") || line.ends_with(" (dark)")),
            "every theme line must carry a light/dark annotation"
        );
        let names: Vec<&str> = lines
            .iter()
            .map(|line| line.rsplit_once(" (").expect("annotated line").0)
            .collect();
        assert!(
            names.windows(2).all(|pair| pair[0] < pair[1]),
            "theme names must be strictly sorted"
        );
        assert!(output.contains("3024 Day (light)"));
        assert!(output.contains("3024 Night (dark)"));
    }

    #[test]
    fn list_keybinds_output_matches_the_default_engine() {
        let keybinds = KeybindEngine::default();
        let output = list_keybinds_output(&keybinds);

        // Ghostty's per-platform defaults: Command-based on macOS, the GTK
        // Ctrl+Shift family elsewhere.
        let expected: &[&str] = if cfg!(target_os = "macos") {
            &[
                "cmd+t = tab.new\n",
                "cmd+ctrl+arrowleft = split.focus-left\n",
                "cmd+ctrl+shift+arrowright = split.resize-right\n",
                "cmd+shift+p = command-palette.toggle\n",
            ]
        } else {
            &[
                "ctrl+shift+t = tab.new\n",
                "ctrl+alt+arrowleft = split.focus-left\n",
                "super+ctrl+shift+arrowright = split.resize-right\n",
                "ctrl+shift+p = command-palette.toggle\n",
            ]
        };
        assert!(!output.is_empty());
        for line in expected {
            assert!(output.contains(line), "missing default {line:?}");
        }
        assert!(!output.contains("cmd+grave = quick-terminal.toggle\n"));
        // Every line is `chord = action` where the action name round-trips
        // through the command registry.
        for line in output.lines() {
            let (_, action) = line.split_once(" = ").expect("chord = action shape");
            assert!(
                AppCommand::from_action_name(action).is_some(),
                "{action} must be a registered action name"
            );
        }
        assert_eq!(output.lines().count(), keybinds.list().len());
    }

    // Asserts the macOS (Command-based) default chords.
    #[cfg(target_os = "macos")]
    #[test]
    fn list_keybinds_output_uses_the_supplied_effective_engine() {
        let (keybinds, diagnostics) = KeybindEngine::from_config_test(&[
            noa_config::KeybindConfig::Unbind {
                trigger: "cmd+t".to_string(),
            },
            noa_config::KeybindConfig::Bind {
                trigger: "cmd+i".to_string(),
                action: "prompt_surface_title".to_string(),
            },
        ]);
        assert!(diagnostics.is_empty(), "{diagnostics:?}");

        let output = list_keybinds_output(&keybinds);

        assert!(!output.contains("cmd+t = tab.new\n"));
        assert!(output.contains("cmd+i = tab.set-title\n"));
    }

    #[test]
    fn list_fonts_output_is_one_family_per_line() {
        let families = vec!["Menlo".to_string(), "Monaco".to_string()];

        assert_eq!(list_fonts_output(&families), "Menlo\nMonaco\n");
        assert_eq!(list_fonts_output(&[]), "");
    }

    #[test]
    fn explain_config_finds_options_then_keybind_actions() {
        let option = explain_config_output(&["font-size"]).unwrap();
        assert!(option.starts_with("font-size\n"), "{option}");
        assert!(option.contains("Default: `14`"), "{option}");

        let action = explain_config_output(&["copy_to_clipboard"]).unwrap();
        assert!(action.contains("Copy to Clipboard"), "{action}");

        // The flags pin the lookup to one kind, so a name of the other kind
        // is unknown.
        assert_eq!(
            explain_config_output(&["--keybind=font-size"]),
            Err(ExplainError::Unknown("font-size".to_string()))
        );
        assert_eq!(
            explain_config_output(&["--option=copy_to_clipboard", "--no-pager"]),
            Err(ExplainError::Unknown("copy_to_clipboard".to_string()))
        );
        assert_eq!(explain_config_output::<&str>(&[]), Err(ExplainError::Usage));
    }

    #[test]
    fn pager_command_prefers_noa_pager_then_pager_then_less() {
        let some = |value: &str| Some(OsString::from(value));
        assert_eq!(pager_command(some("most"), some("more")), some("most"));
        assert_eq!(pager_command(None, some("more")), some("more"));
        assert_eq!(pager_command(None, None), some("less"));
        // An empty value disables paging, even with `$PAGER` set.
        assert_eq!(pager_command(some(""), some("more")), None);
        assert_eq!(pager_command(None, some("")), None);
    }

    #[test]
    fn explain_config_documents_every_key_noa_accepts() {
        // `noa_config::KEYS` is every key the parser accepts; each needs a
        // row in docs/CONFIGURATION.md, which `+explain-config` prints.
        for spec in noa_config::KEYS {
            assert!(explain_option(spec.name).is_some(), "{}", spec.name);
        }
    }

    #[test]
    fn list_actions_output_names_every_action() {
        let output = list_actions_output();

        for action in CliAction::ALL {
            assert!(
                output.contains(&format!("+{}", action.name())),
                "+{} must be listed",
                action.name()
            );
        }
    }

    #[test]
    fn unknown_action_message_names_the_action_and_lists_alternatives() {
        let message = unknown_action_message("bogus");

        assert!(message.contains("unknown action: +bogus"));
        assert!(message.contains("+list-themes"));
        assert!(message.ends_with('\n'));
    }
}
