//! `+action` CLI mode, mirroring `ghostty +<action>`: `Noa +list-themes`
//! runs a one-shot query, prints to stdout, and exits without starting the
//! GUI event loop.
//!
//! Argv classification is the pure [`parse_invocation`] function and each
//! action's output is a pure `-> String` builder, so the binary stays a thin
//! dispatcher and every output shape is unit-testable without spawning a
//! process (or a window).

use noa_config::{
    AlphaBlendingMode, ClipboardAccess, CursorShape, MacosOptionAsAlt, MacosTitlebarProxyIcon,
    MacosTitlebarStyle, StartupConfig, SyntheticStyleMode,
};
use noa_core::Rgb;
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
}

impl CliAction {
    /// Every action, in the order `+list-actions` presents them.
    pub const ALL: [CliAction; 9] = [
        CliAction::Version,
        CliAction::ListThemes,
        CliAction::ListKeybinds,
        CliAction::ListFonts,
        CliAction::ShowConfig,
        CliAction::ExplainConfig,
        CliAction::ListActions,
        CliAction::Help,
        CliAction::Ctl,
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
            page(&show_config_output(&config), no_pager);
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
        "Noa {}\nA faithful Rust clone of the Ghostty terminal emulator.\nbuild: {}-{} ({profile})\n",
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

/// The resolved effective configuration as `key = value` lines using the
/// config-file key names. Every key is printed (unset optionals render an
/// empty value, like Ghostty's `+show-config`); repeatable keys print one
/// line per entry, or a single empty line when the list is empty.
fn show_config_output(config: &StartupConfig) -> String {
    let mut out = String::new();
    push_line(&mut out, "window-width", &config.cols.to_string());
    push_line(&mut out, "window-height", &config.rows.to_string());
    push_line(&mut out, "font-size", &config.font_size.to_string());
    match &config.theme_appearance {
        Some(pair) => push_line(
            &mut out,
            "theme",
            &format!("light:{},dark:{}", pair.light, pair.dark),
        ),
        None => push_line(&mut out, "theme", config.theme.as_deref().unwrap_or("")),
    }

    push_family_lines(&mut out, "font-family", &config.font.families);
    push_family_lines(&mut out, "font-family-bold", &config.font.families_bold);
    push_family_lines(&mut out, "font-family-italic", &config.font.families_italic);
    push_family_lines(
        &mut out,
        "font-family-bold-italic",
        &config.font.families_bold_italic,
    );
    push_repeatable_lines(
        &mut out,
        "font-feature",
        config.font.features.iter().map(|feature| {
            let sign = if feature.enabled { "" } else { "-" };
            format!("{sign}{}", tag_str(feature.tag))
        }),
    );
    for (key, variations) in [
        ("font-variation", &config.font.variations),
        ("font-variation-bold", &config.font.variations_bold),
        ("font-variation-italic", &config.font.variations_italic),
        (
            "font-variation-bold-italic",
            &config.font.variations_bold_italic,
        ),
    ] {
        push_repeatable_lines(
            &mut out,
            key,
            variations
                .iter()
                .map(|variation| format!("{}={}", tag_str(variation.tag), variation.value)),
        );
    }
    push_line(
        &mut out,
        "font-synthetic-style",
        match config.font.synthetic_style {
            None => "",
            Some(SyntheticStyleMode::Both) => "true",
            Some(SyntheticStyleMode::Neither) => "false",
            Some(SyntheticStyleMode::NoBold) => "no-bold",
            Some(SyntheticStyleMode::NoItalic) => "no-italic",
        },
    );
    push_line(
        &mut out,
        "alpha-blending",
        match config.font.alpha_blending {
            None => "",
            Some(AlphaBlendingMode::Native) => "native",
            Some(AlphaBlendingMode::Linear) => "linear",
            Some(AlphaBlendingMode::LinearCorrected) => "linear-corrected",
        },
    );
    push_optional_line(&mut out, "font-thicken", config.font.thicken);
    push_optional_line(
        &mut out,
        "font-thicken-strength",
        config.font.thicken_strength,
    );

    push_line(
        &mut out,
        "clipboard-read",
        match config.clipboard_read {
            ClipboardAccess::Deny => "deny",
            ClipboardAccess::Ask => "ask",
            ClipboardAccess::Allow => "allow",
        },
    );
    push_line(
        &mut out,
        "clipboard-write",
        match config.clipboard_write {
            ClipboardAccess::Deny => "deny",
            ClipboardAccess::Ask => "ask",
            ClipboardAccess::Allow => "allow",
        },
    );
    push_line(
        &mut out,
        "clipboard-write-limit-bytes",
        &config
            .clipboard_write_limit_bytes
            .map_or_else(|| "unlimited".to_string(), |limit| limit.to_string()),
    );
    push_line(
        &mut out,
        "clipboard-paste-protection",
        &config.clipboard_paste_protection.to_string(),
    );
    push_line(&mut out, "confirm-quit", &config.confirm_quit.to_string());
    push_line(&mut out, "copy-on-select", config.copy_on_select.as_str());
    push_line(
        &mut out,
        "right-click-action",
        config.right_click_action.as_str(),
    );
    push_line(
        &mut out,
        "middle-click-action",
        config.middle_click_action.as_str(),
    );
    push_line(
        &mut out,
        "mouse-shift-capture",
        config.mouse_shift_capture.as_str(),
    );
    push_line(
        &mut out,
        "file-link-editor",
        config.file_link_editor.as_str(),
    );
    push_line(&mut out, "title-report", &config.title_report.to_string());
    push_line(&mut out, "link-osc8", &config.link_osc8.to_string());
    push_line(
        &mut out,
        "scrollback-compression",
        &config.scrollback_compression.to_string(),
    );
    push_line(
        &mut out,
        "cursor-click-to-move",
        &config.cursor_click_to_move.to_string(),
    );
    push_line(
        &mut out,
        "vt-window-resize-allowed",
        &config.vt_window_resize_allowed.to_string(),
    );
    push_line(
        &mut out,
        "vt-xt-checksum-report",
        &config.vt_xt_checksum_report.to_string(),
    );
    push_line(
        &mut out,
        "vt-xt-checksum-extension",
        &config.vt_xt_checksum_extension.to_config_string(),
    );
    push_optional_line(&mut out, "window-padding-x", config.window_padding_x);
    push_optional_line(&mut out, "window-padding-y", config.window_padding_y);
    push_line(
        &mut out,
        "window-padding-balance",
        match config.window_padding_balance {
            noa_core::PaddingBalance::Off => "false",
            noa_core::PaddingBalance::Capped => "true",
            noa_core::PaddingBalance::Equal => "equal",
        },
    );
    push_color_line(&mut out, "background", config.background);
    push_color_line(&mut out, "foreground", config.foreground);
    push_color_line(&mut out, "cursor-color", config.cursor_color);
    push_color_line(
        &mut out,
        "selection-foreground",
        config.selection_foreground,
    );
    push_color_line(
        &mut out,
        "selection-background",
        config.selection_background,
    );
    push_repeatable_lines(
        &mut out,
        "palette",
        config.palette.iter().map(|entry| {
            format!(
                "{}=#{:02x}{:02x}{:02x}",
                entry.index, entry.color.r, entry.color.g, entry.color.b
            )
        }),
    );
    push_line(
        &mut out,
        "minimum-contrast",
        &config.minimum_contrast.to_string(),
    );
    push_line(
        &mut out,
        "cursor-style",
        match config.cursor_style {
            None => "",
            Some(CursorShape::Block) => "block",
            Some(CursorShape::Bar) => "bar",
            Some(CursorShape::Underline) => "underline",
            Some(CursorShape::BlockHollow) => "block_hollow",
        },
    );
    push_optional_line(&mut out, "cursor-style-blink", config.cursor_style_blink);
    push_line(
        &mut out,
        "cursor-stop-blinking-after",
        &config.cursor_stop_blinking_after_secs.to_string(),
    );
    push_line(
        &mut out,
        "ember-idle-after",
        &config.ember_idle_after_secs.to_string(),
    );
    push_line(
        &mut out,
        "background-opacity",
        &config.background_opacity.to_string(),
    );
    push_line(
        &mut out,
        "background-blur-radius",
        &config.background_blur_radius.to_string(),
    );
    push_line(&mut out, "glassmorphism", &config.glassmorphism.to_string());
    push_line(
        &mut out,
        "scrollback-limit-bytes",
        &scrollback_limit_value(config.scrollback_limit),
    );
    push_line(
        &mut out,
        "scrollback-limit-lines",
        &config
            .scrollback_limit_lines
            .map_or_else(|| "unlimited".to_string(), |limit| limit.to_string()),
    );
    push_line(
        &mut out,
        "image-storage-limit",
        &config.image_storage_limit.to_string(),
    );
    push_line(
        &mut out,
        "abnormal-command-exit-runtime",
        &config.abnormal_command_exit_runtime_ms.to_string(),
    );
    push_line(
        &mut out,
        "window-save-state",
        match config.window_save_state {
            noa_config::WindowSaveState::Default => "default",
            noa_config::WindowSaveState::Never => "never",
            noa_config::WindowSaveState::Always => "always",
        },
    );
    push_line(
        &mut out,
        "scrollback-persist",
        match config.scrollback_persist {
            noa_config::ScrollbackPersist::Never => "never",
            noa_config::ScrollbackPersist::Tail => "tail",
        },
    );
    push_line(
        &mut out,
        "scrollback-persist-limit",
        &config.scrollback_persist_limit.to_string(),
    );
    push_line(
        &mut out,
        "scrollback-persist-total-limit",
        &config.scrollback_persist_total_limit.to_string(),
    );
    push_line(
        &mut out,
        "scrollback-persist-max-age-days",
        &config.scrollback_persist_max_age_days.to_string(),
    );
    push_line(
        &mut out,
        "scrollback-persist-encrypt",
        &config.scrollback_persist_encrypt.to_string(),
    );
    push_line(
        &mut out,
        "macos-option-as-alt",
        match config.macos_option_as_alt {
            MacosOptionAsAlt::None => "false",
            MacosOptionAsAlt::Left => "left",
            MacosOptionAsAlt::Right => "right",
            MacosOptionAsAlt::Both => "true",
        },
    );
    push_line(
        &mut out,
        "macos-titlebar-style",
        match config.macos_titlebar_style {
            MacosTitlebarStyle::Native => "native",
            MacosTitlebarStyle::Transparent => "transparent",
        },
    );
    push_line(
        &mut out,
        "macos-non-native-fullscreen",
        &config.macos_non_native_fullscreen.to_string(),
    );
    push_line(
        &mut out,
        "macos-titlebar-proxy-icon",
        match config.macos_titlebar_proxy_icon {
            MacosTitlebarProxyIcon::Visible => "visible",
            MacosTitlebarProxyIcon::Hidden => "hidden",
        },
    );
    push_line(
        &mut out,
        "quick-terminal-hotkey",
        config.quick_terminal_hotkey.as_deref().unwrap_or(""),
    );
    push_line(
        &mut out,
        "quick-terminal-size",
        &quick_terminal_size_value(config.quick_terminal_size),
    );
    push_line(
        &mut out,
        "quick-terminal-autohide",
        &config.quick_terminal_autohide.to_string(),
    );
    push_line(
        &mut out,
        "quick-terminal-screen",
        match config.quick_terminal_screen {
            noa_config::QuickTerminalScreen::Main => "main",
            noa_config::QuickTerminalScreen::Mouse => "mouse",
            noa_config::QuickTerminalScreen::MacosMenuBar => "macos-menu-bar",
        },
    );
    push_line(
        &mut out,
        "quick-terminal-position",
        match config.quick_terminal_position {
            noa_config::QuickTerminalPosition::Top => "top",
            noa_config::QuickTerminalPosition::Bottom => "bottom",
            noa_config::QuickTerminalPosition::Left => "left",
            noa_config::QuickTerminalPosition::Right => "right",
            noa_config::QuickTerminalPosition::Center => "center",
        },
    );
    push_line(
        &mut out,
        "quick-terminal-animation-duration",
        &config.quick_terminal_animation_duration.to_string(),
    );
    push_line(
        &mut out,
        "sidebar-enabled",
        &config.sidebar_enabled.to_string(),
    );
    push_line(&mut out, "sidebar-width", &config.sidebar_width.to_string());
    push_line(
        &mut out,
        "sidebar-font-size",
        &config.sidebar_font_size.to_string(),
    );
    push_line(
        &mut out,
        "sidebar-hotkey",
        config.sidebar_hotkey.as_deref().unwrap_or(""),
    );
    push_line(
        &mut out,
        "sidebar-preview-lines",
        &config.sidebar_preview_lines.to_string(),
    );
    push_line(&mut out, "visual-bell", &config.visual_bell.to_string());
    push_line(&mut out, "audible-bell", &config.audible_bell.to_string());
    push_line(
        &mut out,
        "audible-bell-when-unfocused",
        &config.audible_bell_when_unfocused.to_string(),
    );
    push_line(
        &mut out,
        "audible-bell-dock-bounce",
        &config.audible_bell_dock_bounce.to_string(),
    );
    push_line(&mut out, "auto-approve", &config.auto_approve.to_string());
    push_line(
        &mut out,
        "send-selection-send-enter",
        &config.send_selection_send_enter.to_string(),
    );
    push_line(&mut out, "ember", &config.ember.to_string());
    push_launch_lines(&mut out, &config.launch);
    push_line(
        &mut out,
        "selection-word-chars",
        config.selection_word_chars.as_deref().unwrap_or(""),
    );
    push_repeatable_lines(
        &mut out,
        "keybind",
        config.keybinds.iter().map(|keybind| keybind.config_value()),
    );
    push_repeatable_lines(
        &mut out,
        "command-palette-entry",
        config
            .command_palette_entries
            .iter()
            .map(|entry| entry.config_value()),
    );
    push_line(
        &mut out,
        "client-remote",
        config.client_remote.as_deref().unwrap_or(""),
    );
    push_line(
        &mut out,
        "client-token",
        config
            .client_token
            .as_ref()
            .map(|_| "<redacted>")
            .unwrap_or(""),
    );
    push_line(
        &mut out,
        "client-token-file",
        config
            .client_token_file
            .as_deref()
            .and_then(std::path::Path::to_str)
            .unwrap_or(""),
    );
    out
}

/// The launch keys. `env` is printed resolved (one line per variable that
/// panes get, in order), so earlier edits that a later one undid are gone.
fn push_launch_lines(out: &mut String, launch: &noa_config::LaunchConfig) {
    let command = |command: &Option<noa_config::LaunchCommand>| {
        command
            .as_ref()
            .map(noa_config::LaunchCommand::config_value)
            .unwrap_or_default()
    };
    push_line(out, "command", &command(&launch.command));
    push_line(out, "initial-command", &command(&launch.initial_command));
    push_line(
        out,
        "working-directory",
        &launch.working_directory.config_value(),
    );
    push_line(
        out,
        "window-inherit-working-directory",
        &launch.window_inherit_working_directory.to_string(),
    );
    push_repeatable_lines(
        out,
        "env",
        launch
            .resolved_env()
            .into_iter()
            .map(|(key, value)| format!("{key}={value}")),
    );
    push_line(out, "term", &launch.term);
    push_line(
        out,
        "shell-integration",
        launch.shell_integration.config_value(),
    );
}

fn push_line(out: &mut String, key: &str, value: &str) {
    out.push_str(key);
    out.push_str(" = ");
    out.push_str(value);
    out.push('\n');
}

/// Render one `quick-terminal-size` side back to Ghostty's `<n>%`/`<n>px`
/// syntax.
/// `scrollback-limit-bytes` as written to a config: `usize::MAX` is
/// `unlimited`.
pub(crate) fn scrollback_limit_value(bytes: usize) -> String {
    if bytes == usize::MAX {
        "unlimited".to_string()
    } else {
        bytes.to_string()
    }
}

fn quick_terminal_size_dim_value(dim: noa_config::QuickTerminalSizeDim) -> String {
    match dim {
        noa_config::QuickTerminalSizeDim::Percent(pct) => format!("{pct}%"),
        noa_config::QuickTerminalSizeDim::Pixels(px) => format!("{px}px"),
    }
}

/// Render `quick-terminal-size` back to Ghostty's `<primary>[,<secondary>]`
/// syntax.
fn quick_terminal_size_value(size: noa_config::QuickTerminalSize) -> String {
    let primary = size
        .primary
        .map(quick_terminal_size_dim_value)
        .unwrap_or_default();
    match size.secondary {
        Some(secondary) => format!("{primary},{}", quick_terminal_size_dim_value(secondary)),
        None => primary,
    }
}

fn push_optional_line<T: std::fmt::Display>(out: &mut String, key: &str, value: Option<T>) {
    match value {
        Some(value) => push_line(out, key, &value.to_string()),
        None => push_line(out, key, ""),
    }
}

fn push_color_line(out: &mut String, key: &str, color: Option<Rgb>) {
    match color {
        Some(color) => push_line(
            out,
            key,
            &format!("#{:02x}{:02x}{:02x}", color.r, color.g, color.b),
        ),
        None => push_line(out, key, ""),
    }
}

fn push_family_lines(out: &mut String, key: &str, families: &[String]) {
    push_repeatable_lines(out, key, families.iter().cloned());
}

fn push_repeatable_lines(
    out: &mut String,
    key: &str,
    values: impl ExactSizeIterator<Item = String>,
) {
    if values.len() == 0 {
        push_line(out, key, "");
        return;
    }
    for value in values {
        push_line(out, key, &value);
    }
}

/// OpenType tags are 4 ASCII bytes by construction (the config parser
/// validates them), so lossy conversion never actually loses anything.
fn tag_str(tag: [u8; 4]) -> String {
    String::from_utf8_lossy(&tag).into_owned()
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
    fn show_config_output_renders_defaults_as_key_value_lines() {
        let output = show_config_output(&StartupConfig::default());

        assert!(output.contains("window-width = 80\n"));
        assert!(output.contains("window-height = 24\n"));
        assert!(output.contains("font-size = 14\n"));
        assert!(output.contains("theme = \n"));
        assert!(output.contains("font-family = \n"));
        assert!(output.contains("clipboard-read = ask\n"));
        assert!(output.contains("clipboard-paste-protection = true\n"));
        assert!(output.contains("confirm-quit = true\n"));
        assert!(output.contains("title-report = false\n"));
        assert!(output.contains("minimum-contrast = 1\n"));
        assert!(output.contains("keybind = \n"));
        assert!(output.contains("background-opacity = 1\n"));
        assert!(output.contains("background-blur-radius = 0\n"));
        assert!(output.contains("window-save-state = default\n"));
        assert!(output.contains("macos-option-as-alt = false\n"));
        assert!(output.contains("macos-titlebar-style = native\n"));
        assert!(output.contains("macos-non-native-fullscreen = false\n"));
        assert!(output.contains("macos-titlebar-proxy-icon = visible\n"));
        assert!(output.contains(&format!(
            "quick-terminal-hotkey = {}\n",
            noa_config::DEFAULT_QUICK_TERMINAL_HOTKEY
        )));
        assert!(output.contains("quick-terminal-size = 40%\n"));
        assert!(output.contains("quick-terminal-screen = mouse\n"));
        assert!(output.contains("quick-terminal-position = top\n"));
        assert!(output.contains("quick-terminal-animation-duration = 0.2\n"));
        assert!(output.contains("sidebar-enabled = false\n"));
        assert!(output.contains("sidebar-width = 360\n"));
        assert!(output.contains("sidebar-font-size = 11.5\n"));
        assert!(output.contains("sidebar-hotkey = \n"));
        assert!(output.contains("sidebar-preview-lines = 5\n"));
        assert!(output.contains("visual-bell = false\n"));
        assert!(output.contains("audible-bell = false\n"));
        assert!(output.contains("audible-bell-when-unfocused = false\n"));
        assert!(output.contains("audible-bell-dock-bounce = false\n"));
        assert!(output.contains("auto-approve = false\n"));
        assert!(output.contains("send-selection-send-enter = false\n"));
        assert!(output.contains("ember = false\n"));
        assert!(output.contains("client-remote = \n"));
        assert!(output.contains("client-token = \n"));
        assert!(output.contains("client-token-file = \n"));
        assert!(
            output.lines().all(|line| line.contains(" = ")),
            "every line must be `key = value`"
        );
    }

    #[test]
    fn show_config_output_renders_launch_settings() {
        let defaults = show_config_output(&StartupConfig::default());
        for line in [
            "command = \n",
            "initial-command = \n",
            "working-directory = inherit\n",
            "window-inherit-working-directory = true\n",
            "term = xterm-256color\n",
            "shell-integration = detect\n",
        ] {
            assert!(defaults.contains(line), "{line:?} in {defaults}");
        }

        let (overrides, diagnostics) = noa_config::parse_overrides(
            std::path::Path::new("/tmp/noa-show-config"),
            "command = fish\ninitial-command = tmux new -A\nworking-directory = home\n\
             env = A=1\nenv = B=2\nenv = A=\nterm = xterm\nshell-integration = none\n",
        );
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        let output = show_config_output(&overrides.apply_to(StartupConfig::default()));
        for line in [
            "command = fish\n",
            "initial-command = shell:tmux new -A\n",
            "working-directory = home\n",
            "env = B=2\n",
            "term = xterm\n",
            "shell-integration = none\n",
        ] {
            assert!(output.contains(line), "{line:?} in {output}");
        }
        assert!(!output.contains("env = A="), "{output}");
    }

    #[test]
    fn show_config_output_redacts_client_token() {
        let config = StartupConfig {
            client_remote: Some("remote.example:61771".to_string()),
            client_token: Some("client-secret-literal".to_string()),
            client_token_file: Some(std::path::PathBuf::from("/tmp/client-token")),
            ..Default::default()
        };

        let output = show_config_output(&config);

        assert!(output.contains("client-remote = remote.example:61771\n"));
        assert!(output.contains("client-token = <redacted>\n"));
        assert!(output.contains("client-token-file = /tmp/client-token\n"));
        assert!(!output.contains("client-secret-literal"));
    }

    #[test]
    fn show_config_output_renders_set_values() {
        let config = StartupConfig {
            theme: Some("3024 Day".to_string()),
            background: Some(Rgb::new(0x10, 0x20, 0x30)),
            minimum_contrast: 3.0,
            cursor_style: Some(CursorShape::Bar),
            confirm_quit: false,
            macos_option_as_alt: MacosOptionAsAlt::Right,
            macos_titlebar_style: MacosTitlebarStyle::Transparent,
            macos_non_native_fullscreen: true,
            macos_titlebar_proxy_icon: MacosTitlebarProxyIcon::Hidden,
            quick_terminal_size: noa_config::QuickTerminalSize {
                primary: Some(noa_config::QuickTerminalSizeDim::Percent(50.0)),
                secondary: Some(noa_config::QuickTerminalSizeDim::Pixels(300)),
            },
            quick_terminal_screen: noa_config::QuickTerminalScreen::MacosMenuBar,
            quick_terminal_position: noa_config::QuickTerminalPosition::Left,
            quick_terminal_animation_duration: 0.0,
            sidebar_enabled: true,
            sidebar_width: 280.0,
            sidebar_font_size: 12.5,
            sidebar_hotkey: Some("cmd+shift+s".to_string()),
            sidebar_preview_lines: 4,
            visual_bell: true,
            audible_bell: true,
            audible_bell_when_unfocused: true,
            audible_bell_dock_bounce: true,
            auto_approve: true,
            send_selection_send_enter: true,
            font: noa_config::FontConfig {
                families: vec!["JetBrains Mono".to_string(), "Menlo".to_string()],
                features: vec![noa_config::FontFeature {
                    tag: *b"liga",
                    enabled: false,
                }],
                variations: vec![noa_config::FontVariation {
                    tag: *b"wght",
                    value: 700.0,
                }],
                ..Default::default()
            },
            ..Default::default()
        };

        let output = show_config_output(&config);

        assert!(output.contains("theme = 3024 Day\n"));
        assert!(output.contains("background = #102030\n"));
        assert!(output.contains("minimum-contrast = 3\n"));
        assert!(output.contains("cursor-style = bar\n"));
        assert!(output.contains("confirm-quit = false\n"));
        assert!(output.contains("macos-option-as-alt = right\n"));
        assert!(output.contains("macos-titlebar-style = transparent\n"));
        assert!(output.contains("macos-non-native-fullscreen = true\n"));
        assert!(output.contains("macos-titlebar-proxy-icon = hidden\n"));
        assert!(output.contains("quick-terminal-size = 50%,300px\n"));
        assert!(output.contains("quick-terminal-screen = macos-menu-bar\n"));
        assert!(output.contains("quick-terminal-position = left\n"));
        assert!(output.contains("quick-terminal-animation-duration = 0\n"));
        assert!(output.contains("sidebar-enabled = true\n"));
        assert!(output.contains("sidebar-width = 280\n"));
        assert!(output.contains("sidebar-font-size = 12.5\n"));
        assert!(output.contains("sidebar-hotkey = cmd+shift+s\n"));
        assert!(output.contains("sidebar-preview-lines = 4\n"));
        assert!(output.contains("visual-bell = true\n"));
        assert!(output.contains("audible-bell = true\n"));
        assert!(output.contains("audible-bell-when-unfocused = true\n"));
        assert!(output.contains("audible-bell-dock-bounce = true\n"));
        assert!(output.contains("auto-approve = true\n"));
        assert!(output.contains("send-selection-send-enter = true\n"));
        assert!(output.contains("font-family = JetBrains Mono\n"));
        assert!(output.contains("font-family = Menlo\n"));
        assert!(output.contains("font-feature = -liga\n"));
        assert!(output.contains("font-variation = wght=700\n"));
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
        let shown = show_config_output(&StartupConfig::default());
        let shown_keys = shown
            .lines()
            .filter_map(|line| line.split_once(" = "))
            .map(|(key, _)| key);
        // Keys `+show-config` leaves out, plus the unsupported ones.
        let other_keys = [
            "keybind",
            "background-image",
            "resize-overlay",
            "palette",
            "config-file",
        ];
        for key in shown_keys.chain(other_keys) {
            assert!(explain_option(key).is_some(), "{key}");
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
