//! `noa +show-config`: the resolved configuration written back as config
//! lines, one `key = value` line per key, in the config file's own syntax.
//!
//! The contract is that the output is itself a valid config: parsing it
//! resolves to the configuration it was printed from (secrets aside, which
//! print as `<redacted>`). `show::tests` checks that for every key in
//! [`crate::keys::KEYS`]. The values are written with the same spellings the
//! parser reads — [`ConfigKeyword::keyword`] for keyword values — so the
//! two cannot disagree.
//!
//! [`show_config`] destructures [`StartupConfig`] without `..`: a new field
//! does not compile until it is printed here, or named as derived.

use std::fmt::Write as _;
use std::path::Path;

use noa_core::{MetricModifier, Rgb, TerminalColor};

use crate::keyword::ConfigKeyword;
use crate::{
    FontConfig, LaunchConfig, QuickTerminalSize, QuickTerminalSizeDim, StartupConfig,
    ThemeAppearancePair,
};

/// What a secret prints as.
const REDACTED: &str = "<redacted>";

/// The resolved configuration as `key = value` lines, using the config-file
/// key names. Every key is printed; an unset optional prints an empty value
/// (like Ghostty's `+show-config`), and a repeatable key prints one line per
/// entry, or one empty line for an empty list. `server-token` and
/// `client-token` print as `<redacted>` when set.
///
/// Values are the effective ones: with `glassmorphism` on, the
/// `background-opacity` and `background-blur-radius` the level resolves to.
pub fn show_config(config: &StartupConfig) -> String {
    let StartupConfig {
        cols,
        rows,
        font_size,
        theme,
        theme_appearance,
        font,
        palette,
        clipboard_read,
        clipboard_write,
        clipboard_write_limit_bytes,
        clipboard_paste_protection,
        copy_on_select,
        right_click_action,
        middle_click_action,
        mouse_shift_capture,
        mouse_scroll_multiplier,
        scrollbar,
        file_link_editor,
        confirm_quit,
        title_report,
        link_osc8,
        scrollback_compression,
        cursor_click_to_move,
        vt_window_resize_allowed,
        vt_xt_checksum_report,
        vt_xt_checksum_extension,
        window_padding_x,
        window_padding_y,
        window_padding_balance,
        background,
        foreground,
        cursor_color,
        cursor_text,
        cursor_opacity,
        adjust_cursor_thickness,
        adjust_cursor_height,
        cursor_style_unfocused,
        cursor_color_unfocused,
        cursor_animation,
        selection_foreground,
        selection_background,
        minimum_contrast,
        cursor_style,
        cursor_style_blink,
        cursor_stop_blinking_after_secs,
        ember_idle_after_secs,
        background_opacity,
        background_blur_radius,
        // Derived: what `background-opacity` / `background-blur-radius` were
        // before `glassmorphism` took them over. Not keys of their own.
        configured_background_opacity: _,
        configured_background_blur_radius: _,
        glassmorphism,
        background_image,
        background_image_opacity,
        background_image_position,
        background_image_fit,
        background_image_repeat,
        background_image_interval_secs,
        scrollback_limit,
        scrollback_limit_lines,
        image_storage_limit,
        abnormal_command_exit_runtime_ms,
        window_save_state,
        scrollback_persist,
        scrollback_persist_limit,
        scrollback_persist_total_limit,
        scrollback_persist_max_age_days,
        scrollback_persist_encrypt,
        macos_option_as_alt,
        macos_titlebar_style,
        macos_non_native_fullscreen,
        macos_titlebar_proxy_icon,
        macos_applescript,
        quick_terminal_hotkey,
        quick_terminal_size,
        quick_terminal_autohide,
        quick_terminal_screen,
        quick_terminal_position,
        quick_terminal_animation_duration,
        scratch_terminal_key,
        scratch_terminal_size,
        tab_bar_position,
        sidebar_enabled,
        sidebar_width,
        sidebar_tab_height,
        sidebar_font_size,
        sidebar_hotkey,
        sidebar_preview_lines,
        resize_overlay,
        visual_bell,
        audible_bell,
        audible_bell_when_unfocused,
        audible_bell_dock_bounce,
        auto_approve,
        auto_approve_trust,
        send_selection_send_enter,
        ember,
        permission_panel,
        keybinds,
        command_palette_entries,
        server_enable,
        server_port,
        server_bind,
        server_token,
        server_scopes,
        client_remote,
        client_token,
        client_token_file,
        remote_hub,
        remote_name,
        remote_host,
        launch,
        selection_word_chars,
    } = config;

    let mut out = Lines::default();
    out.line("window-width", cols);
    out.line("window-height", rows);
    out.line("font-size", font_size);
    out.line(
        "theme",
        theme_value(theme.as_deref(), theme_appearance.as_ref()),
    );
    push_font(&mut out, font);
    out.line("clipboard-read", clipboard_read.keyword());
    out.line("clipboard-write", clipboard_write.keyword());
    out.line(
        "clipboard-write-limit-bytes",
        optional_limit_value(*clipboard_write_limit_bytes),
    );
    out.line("clipboard-paste-protection", clipboard_paste_protection);
    out.line("confirm-quit", confirm_quit);
    out.line("copy-on-select", copy_on_select.keyword());
    out.line("right-click-action", right_click_action.keyword());
    out.line("middle-click-action", middle_click_action.keyword());
    out.line("mouse-shift-capture", mouse_shift_capture.keyword());
    out.line(
        "mouse-scroll-multiplier",
        mouse_scroll_multiplier.config_value(),
    );
    out.line("scrollbar", scrollbar.keyword());
    out.line("file-link-editor", file_link_editor.keyword());
    out.line("title-report", title_report);
    out.line("link-osc8", link_osc8);
    out.line("scrollback-compression", scrollback_compression);
    out.line("cursor-click-to-move", cursor_click_to_move);
    out.line("vt-window-resize-allowed", vt_window_resize_allowed);
    out.line("vt-xt-checksum-report", vt_xt_checksum_report);
    out.line(
        "vt-xt-checksum-extension",
        vt_xt_checksum_extension.to_config_string(),
    );
    out.optional("window-padding-x", window_padding_x.as_ref());
    out.optional("window-padding-y", window_padding_y.as_ref());
    out.line("window-padding-balance", window_padding_balance.keyword());
    out.line("background", color_value(*background));
    out.line("foreground", color_value(*foreground));
    out.line("cursor-color", terminal_color_value(*cursor_color));
    out.line("cursor-text", terminal_color_value(*cursor_text));
    out.line("cursor-opacity", cursor_opacity);
    out.line(
        "adjust-cursor-thickness",
        metric_modifier_value(*adjust_cursor_thickness),
    );
    out.line(
        "adjust-cursor-height",
        metric_modifier_value(*adjust_cursor_height),
    );
    out.line("cursor-style-unfocused", cursor_style_unfocused.keyword());
    out.line(
        "cursor-color-unfocused",
        terminal_color_value(*cursor_color_unfocused),
    );
    out.line("cursor-animation", cursor_animation.keyword());
    out.line("selection-foreground", color_value(*selection_foreground));
    out.line("selection-background", color_value(*selection_background));
    out.repeated(
        "palette",
        palette
            .iter()
            .map(|entry| format!("{}={}", entry.index, color_hex(entry.color))),
    );
    out.line("minimum-contrast", minimum_contrast);
    out.line("cursor-style", cursor_style.map_or("", |s| s.keyword()));
    out.optional("cursor-style-blink", cursor_style_blink.as_ref());
    out.line(
        "cursor-stop-blinking-after",
        cursor_stop_blinking_after_secs,
    );
    out.line("ember-idle-after", ember_idle_after_secs);
    out.line("background-opacity", background_opacity);
    out.line("background-blur-radius", background_blur_radius);
    out.line("glassmorphism", glassmorphism);
    out.line(
        "background-image",
        background_image
            .as_deref()
            .map_or_else(String::new, path_value),
    );
    out.line("background-image-opacity", background_image_opacity);
    out.line(
        "background-image-position",
        background_image_position.keyword(),
    );
    out.line("background-image-fit", background_image_fit.keyword());
    out.line("background-image-repeat", background_image_repeat);
    out.line("background-image-interval", background_image_interval_secs);
    out.line(
        "scrollback-limit-bytes",
        scrollback_limit_config_value(*scrollback_limit),
    );
    out.line(
        "scrollback-limit-lines",
        optional_limit_value(*scrollback_limit_lines),
    );
    out.line("image-storage-limit", image_storage_limit);
    out.line(
        "abnormal-command-exit-runtime",
        abnormal_command_exit_runtime_ms,
    );
    out.line("window-save-state", window_save_state.keyword());
    out.line("scrollback-persist", scrollback_persist.keyword());
    out.line("scrollback-persist-limit", scrollback_persist_limit);
    out.line(
        "scrollback-persist-total-limit",
        scrollback_persist_total_limit,
    );
    out.line(
        "scrollback-persist-max-age-days",
        scrollback_persist_max_age_days,
    );
    out.line("scrollback-persist-encrypt", scrollback_persist_encrypt);
    out.line("macos-option-as-alt", macos_option_as_alt.keyword());
    out.line("macos-titlebar-style", macos_titlebar_style.keyword());
    out.line("macos-non-native-fullscreen", macos_non_native_fullscreen);
    out.line(
        "macos-titlebar-proxy-icon",
        macos_titlebar_proxy_icon.keyword(),
    );
    out.line("macos-applescript", macos_applescript);
    out.line(
        "quick-terminal-hotkey",
        quick_terminal_hotkey.as_deref().unwrap_or(""),
    );
    out.line(
        "quick-terminal-size",
        quick_terminal_size_value(*quick_terminal_size),
    );
    out.line("quick-terminal-autohide", quick_terminal_autohide);
    out.line("quick-terminal-screen", quick_terminal_screen.keyword());
    out.line("quick-terminal-position", quick_terminal_position.keyword());
    out.line(
        "quick-terminal-animation-duration",
        quick_terminal_animation_duration,
    );
    out.line(
        "scratch-terminal-key",
        scratch_terminal_key.as_deref().unwrap_or(""),
    );
    out.line(
        "scratch-terminal-size",
        format!(
            "{}x{}",
            scratch_terminal_size.cols, scratch_terminal_size.rows
        ),
    );
    out.line("tab-bar-position", tab_bar_position.keyword());
    out.line("sidebar-enabled", sidebar_enabled);
    out.line("sidebar-width", sidebar_width);
    out.line("sidebar-tab-height", sidebar_tab_height);
    out.line("sidebar-font-size", sidebar_font_size);
    out.line("sidebar-hotkey", sidebar_hotkey.as_deref().unwrap_or(""));
    out.line("sidebar-preview-lines", sidebar_preview_lines);
    out.line("resize-overlay", resize_overlay.keyword());
    out.line("visual-bell", visual_bell);
    out.line("audible-bell", audible_bell);
    out.line("audible-bell-when-unfocused", audible_bell_when_unfocused);
    out.line("audible-bell-dock-bounce", audible_bell_dock_bounce);
    out.line("auto-approve", auto_approve);
    out.line("auto-approve-trust", auto_approve_trust);
    out.line("send-selection-send-enter", send_selection_send_enter);
    out.line("ember", ember);
    out.line("permission-panel", permission_panel);
    push_launch(&mut out, launch);
    out.line(
        "selection-word-chars",
        selection_word_chars.as_deref().unwrap_or(""),
    );
    out.repeated("keybind", keybinds.iter().map(|k| k.config_value()));
    out.repeated(
        "command-palette-entry",
        command_palette_entries.iter().map(|e| e.config_value()),
    );
    out.line("server-enable", server_enable);
    out.line("server-port", server_port);
    out.line("server-bind", server_bind);
    out.line("server-token", redacted(server_token.as_deref()));
    out.line("server-scopes", server_scopes);
    out.line("client-remote", client_remote.as_deref().unwrap_or(""));
    out.line("client-token", redacted(client_token.as_deref()));
    out.line(
        "client-token-file",
        client_token_file
            .as_deref()
            .map_or_else(String::new, path_value),
    );
    out.optional("remote-hub", remote_hub.as_ref());
    out.line("remote-name", remote_name.as_deref().unwrap_or(""));
    out.line("remote-host", remote_host);
    out.0
}

/// `scrollback-limit-bytes` as written to a config: `usize::MAX` is
/// `unlimited`.
pub fn scrollback_limit_config_value(bytes: usize) -> String {
    optional_limit_value((bytes != usize::MAX).then_some(bytes))
}

#[derive(Default)]
struct Lines(String);

impl Lines {
    fn line(&mut self, key: &str, value: impl std::fmt::Display) {
        let _ = writeln!(self.0, "{key} = {value}");
    }

    fn optional<T: std::fmt::Display>(&mut self, key: &str, value: Option<&T>) {
        match value {
            Some(value) => self.line(key, value),
            None => self.line(key, ""),
        }
    }

    /// One line per entry, or one empty line (the list reset) for none.
    fn repeated(&mut self, key: &str, values: impl Iterator<Item = String>) {
        let mut any = false;
        for value in values {
            self.line(key, value);
            any = true;
        }
        if !any {
            self.line(key, "");
        }
    }
}

fn push_font(out: &mut Lines, font: &FontConfig) {
    let FontConfig {
        families,
        families_bold,
        families_italic,
        families_bold_italic,
        features,
        variations,
        variations_bold,
        variations_italic,
        variations_bold_italic,
        synthetic_style,
        alpha_blending,
        thicken,
        thicken_strength,
    } = font;
    out.repeated("font-family", families.iter().cloned());
    out.repeated("font-family-bold", families_bold.iter().cloned());
    out.repeated("font-family-italic", families_italic.iter().cloned());
    out.repeated(
        "font-family-bold-italic",
        families_bold_italic.iter().cloned(),
    );
    out.repeated(
        "font-feature",
        features.iter().map(|feature| {
            let sign = if feature.enabled { "" } else { "-" };
            format!("{sign}{}", tag_str(feature.tag))
        }),
    );
    for (key, variations) in [
        ("font-variation", variations),
        ("font-variation-bold", variations_bold),
        ("font-variation-italic", variations_italic),
        ("font-variation-bold-italic", variations_bold_italic),
    ] {
        out.repeated(
            key,
            variations
                .iter()
                .map(|variation| format!("{}={}", tag_str(variation.tag), variation.value)),
        );
    }
    out.line(
        "font-synthetic-style",
        synthetic_style.map_or("", |s| s.keyword()),
    );
    out.line("alpha-blending", alpha_blending.map_or("", |a| a.keyword()));
    out.optional("font-thicken", thicken.as_ref());
    out.optional("font-thicken-strength", thicken_strength.as_ref());
}

/// The launch keys. `env` is printed resolved (one line per variable that
/// panes get, in order), so earlier edits that a later one undid are gone.
fn push_launch(out: &mut Lines, launch: &LaunchConfig) {
    let LaunchConfig {
        command,
        initial_command,
        working_directory,
        window_inherit_working_directory,
        env: _,
        term,
        shell_integration,
    } = launch;
    let command_value = |command: &Option<crate::LaunchCommand>| {
        command
            .as_ref()
            .map(crate::LaunchCommand::config_value)
            .unwrap_or_default()
    };
    out.line("command", command_value(command));
    out.line("initial-command", command_value(initial_command));
    out.line("working-directory", working_directory.config_value());
    out.line(
        "window-inherit-working-directory",
        window_inherit_working_directory,
    );
    out.repeated(
        "env",
        launch
            .resolved_env()
            .into_iter()
            .map(|(key, value)| format!("{key}={value}")),
    );
    out.line("term", term);
    out.line("shell-integration", shell_integration.config_value());
}

fn theme_value(theme: Option<&str>, pair: Option<&ThemeAppearancePair>) -> String {
    match pair {
        Some(pair) => format!("light:{},dark:{}", pair.light, pair.dark),
        None => theme.unwrap_or("").to_string(),
    }
}

/// A byte or line limit: `None` is `unlimited`.
fn optional_limit_value(limit: Option<usize>) -> String {
    limit.map_or_else(|| "unlimited".to_string(), |limit| limit.to_string())
}

fn color_hex(color: Rgb) -> String {
    format!("#{:02x}{:02x}{:02x}", color.r, color.g, color.b)
}

fn color_value(color: Option<Rgb>) -> String {
    color.map(color_hex).unwrap_or_default()
}

fn terminal_color_value(color: Option<TerminalColor>) -> String {
    color.map(terminal_color_config_value).unwrap_or_default()
}

/// A `cursor-color`-style value as the config spells it; the inverse of
/// [`crate::terminal_color_from_str`].
pub fn terminal_color_config_value(color: TerminalColor) -> String {
    match color {
        TerminalColor::Rgb(rgb) => color_hex(rgb),
        TerminalColor::CellForeground => "cell-foreground".to_string(),
        TerminalColor::CellBackground => "cell-background".to_string(),
    }
}

fn metric_modifier_value(modifier: Option<MetricModifier>) -> String {
    match modifier {
        None => String::new(),
        Some(MetricModifier::Percent(percent)) => format!("{percent}%"),
        Some(MetricModifier::Absolute(delta)) => delta.to_string(),
    }
}

fn redacted(secret: Option<&str>) -> &'static str {
    if secret.is_some() { REDACTED } else { "" }
}

/// Paths are stored as written (after `~` expansion); a path that is not
/// UTF-8 cannot be written back exactly, so it prints lossily.
fn path_value(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn quick_terminal_size_dim_value(dim: QuickTerminalSizeDim) -> String {
    match dim {
        QuickTerminalSizeDim::Percent(pct) => format!("{pct}%"),
        QuickTerminalSizeDim::Pixels(px) => format!("{px}px"),
    }
}

/// `quick-terminal-size` in Ghostty's `<primary>[,<secondary>]` syntax.
fn quick_terminal_size_value(size: QuickTerminalSize) -> String {
    let primary = size
        .primary
        .map(quick_terminal_size_dim_value)
        .unwrap_or_default();
    match size.secondary {
        Some(secondary) => format!("{primary},{}", quick_terminal_size_dim_value(secondary)),
        None => primary,
    }
}

/// OpenType tags are 4 ASCII bytes by construction (the config parser
/// validates them), so the lossy conversion never loses anything.
fn tag_str(tag: [u8; 4]) -> String {
    String::from_utf8_lossy(&tag).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::{KEYS, KeyKind};
    use crate::{
        CommandPaletteEntryConfig, CursorShape, Diagnostic, EnvEdit, MacosOptionAsAlt,
        MacosTitlebarProxyIcon, MacosTitlebarStyle, parse_overrides,
    };

    /// A value other than the default for every key in [`KEYS`], as config
    /// text. `window-width` and `window-height` are only read as a pair.
    const SAMPLES: &[(&str, &str)] = &[
        ("abnormal-command-exit-runtime", "500"),
        ("adjust-cursor-height", "-20%"),
        ("adjust-cursor-thickness", "2"),
        ("alpha-blending", "linear-corrected"),
        ("audible-bell", "true"),
        ("audible-bell-dock-bounce", "true"),
        ("audible-bell-when-unfocused", "true"),
        ("auto-approve", "true"),
        ("auto-approve-trust", "false"),
        ("background", "#102030"),
        ("background-blur-radius", "20"),
        ("background-image", "/tmp/noa background.png"),
        ("background-image-fit", "cover"),
        ("background-image-interval", "60"),
        ("background-image-opacity", "0.5"),
        ("background-image-position", "top-left"),
        ("background-image-repeat", "true"),
        ("background-opacity", "0.75"),
        ("client-remote", "remote.example:61771"),
        ("client-token", "client-secret"),
        ("client-token-file", "/tmp/noa-client-token"),
        ("clipboard-paste-protection", "false"),
        ("clipboard-read", "allow"),
        ("clipboard-write", "deny"),
        ("clipboard-write-limit-bytes", "unlimited"),
        ("command", "fish"),
        (
            "command-palette-entry",
            "title:Hi,description:There,action:new_tab",
        ),
        ("config-file", "?/nonexistent/noa-sample-include"),
        ("confirm-quit", "false"),
        ("copy-on-select", "both"),
        ("cursor-animation", "smooth"),
        ("cursor-click-to-move", "false"),
        ("cursor-color", "#abcdef"),
        ("cursor-color-unfocused", "cell-foreground"),
        ("cursor-opacity", "0.5"),
        ("cursor-stop-blinking-after", "3"),
        ("cursor-style", "block_hollow"),
        ("cursor-style-blink", "false"),
        ("cursor-style-unfocused", "bar"),
        ("cursor-text", "cell-background"),
        ("ember", "true"),
        ("ember-idle-after", "60"),
        ("env", "A=1 2"),
        ("file-link-editor", "zed"),
        ("font-family", "Menlo"),
        ("font-family-bold", "Menlo Bold"),
        ("font-family-bold-italic", "Menlo Bold Italic"),
        ("font-family-italic", "Menlo Italic"),
        ("font-feature", "-calt, liga"),
        ("font-size", "15.5"),
        ("font-synthetic-style", "no-bold"),
        ("font-thicken", "false"),
        ("font-thicken-strength", "100"),
        ("font-variation", "wght=500"),
        ("font-variation-bold", "wght=700"),
        ("font-variation-bold-italic", "wght=800"),
        ("font-variation-italic", "slnt=-10.5"),
        ("foreground", "red"),
        ("glassmorphism", "2"),
        ("image-storage-limit", "1000"),
        ("initial-command", "tmux new -A"),
        ("keybind", "cmd+k=clear_screen"),
        ("link-osc8", "false"),
        ("macos-applescript", "false"),
        ("macos-non-native-fullscreen", "true"),
        ("macos-option-as-alt", "left"),
        ("macos-titlebar-proxy-icon", "hidden"),
        ("macos-titlebar-style", "transparent"),
        ("middle-click-action", "ignore"),
        ("minimum-contrast", "4.5"),
        ("mouse-scroll-multiplier", "precision:0.5,discrete:5"),
        ("mouse-shift-capture", "always"),
        ("palette", "3=#010203"),
        ("permission-panel", "true"),
        ("quick-terminal-animation-duration", "0.5"),
        ("quick-terminal-autohide", "false"),
        ("quick-terminal-hotkey", "cmd+shift+grave"),
        ("quick-terminal-position", "left"),
        ("quick-terminal-screen", "main"),
        ("quick-terminal-size", "50%,300px"),
        ("remote-host", "true"),
        ("remote-hub", "noa@[2001:db8::1]:22"),
        ("remote-name", "home-mini"),
        ("resize-overlay", "never"),
        ("right-click-action", "copy-or-paste"),
        ("scratch-terminal-key", "cmd+shift+y"),
        ("scratch-terminal-size", "80x20"),
        ("scrollback-compression", "false"),
        ("scrollback-limit-bytes", "unlimited"),
        ("scrollback-limit-lines", "1000"),
        ("scrollback-persist", "tail"),
        ("scrollback-persist-encrypt", "true"),
        ("scrollback-persist-limit", "2048"),
        ("scrollback-persist-max-age-days", "3"),
        ("scrollback-persist-total-limit", "4096"),
        ("scrollbar", "never"),
        ("selection-background", "#00ff00"),
        ("selection-foreground", "#ff0000"),
        ("selection-word-chars", "ab:"),
        ("send-selection-send-enter", "true"),
        ("server-bind", "0.0.0.0"),
        ("server-enable", "true"),
        ("server-port", "1234"),
        ("server-scopes", "read,control"),
        ("server-token", "server-secret"),
        ("shell-integration", "zsh"),
        ("sidebar-enabled", "true"),
        ("sidebar-font-size", "12"),
        ("sidebar-hotkey", "cmd+shift+e"),
        ("sidebar-preview-lines", "2"),
        ("sidebar-tab-height", "40"),
        ("sidebar-width", "300"),
        ("tab-bar-position", "sidebar"),
        ("term", "xterm"),
        ("theme", "light:3024 Day,dark:3024 Night"),
        ("title-report", "true"),
        ("visual-bell", "true"),
        ("vt-window-resize-allowed", "true"),
        ("vt-xt-checksum-extension", "no-negate,full"),
        ("vt-xt-checksum-report", "true"),
        ("window-height", "30\nwindow-width = 100"),
        ("window-inherit-working-directory", "false"),
        ("window-padding-balance", "equal"),
        ("window-padding-x", "4"),
        ("window-padding-y", "6.5"),
        ("window-save-state", "never"),
        ("window-width", "100\nwindow-height = 30"),
        ("working-directory", "home"),
    ];

    /// Keys whose value `+show-config` does not print.
    const SECRETS: &[&str] = &["client-token", "server-token"];

    /// Keys that `+show-config` cannot print, with the reason.
    const NOT_SHOWN: &[(&str, &str)] = &[(
        "config-file",
        "includes are spliced in while parsing; the resolved config has no trace of them",
    )];

    /// Config text → resolved config, as a launch resolves it (without
    /// reading `client-token-file`, which names a file that need not exist).
    fn resolve(text: &str) -> (StartupConfig, Vec<Diagnostic>) {
        let (overrides, diagnostics) =
            parse_overrides(std::path::Path::new("/tmp/noa-show-config-test"), text);
        let mut config = overrides.apply_to(StartupConfig::default());
        crate::apply_glassmorphism_defaults(&mut config);
        (config, diagnostics)
    }

    /// The parts of a config that differ in spelling only: an empty list
    /// prints as one reset line (`env =`, `command-palette-entry =`), which
    /// reads back as a reset entry; `sidebar-hotkey =` reads back as the
    /// "keep the default chord" sentinel, which is what unset means too;
    /// and with `glassmorphism` on, the opacity and blur radius the level
    /// takes over are what `+show-config` prints (see [`show_config`]).
    fn normalized(mut config: StartupConfig) -> StartupConfig {
        if config.command_palette_entries.first() == Some(&CommandPaletteEntryConfig::Reset) {
            config.command_palette_entries.remove(0);
        }
        let env = config.launch.resolved_env();
        config.launch.env = env
            .into_iter()
            .map(|(key, value)| EnvEdit::Set { key, value })
            .collect();
        if config.sidebar_hotkey.as_deref() == Some("") {
            config.sidebar_hotkey = None;
        }
        if config.glassmorphism.is_on() {
            config.configured_background_opacity = config.background_opacity;
            config.configured_background_blur_radius = config.background_blur_radius;
        }
        config
    }

    fn shown_keys(text: &str) -> Vec<&str> {
        let mut keys: Vec<&str> = text
            .lines()
            .map(|line| line.split_once(" = ").expect("`key = value`").0)
            .collect();
        keys.dedup();
        keys
    }

    #[test]
    fn every_key_has_a_sample_and_a_parser_arm() {
        let sampled: Vec<&str> = SAMPLES.iter().map(|(key, _)| *key).collect();
        let keys: Vec<&str> = KEYS.iter().map(|spec| spec.name).collect();
        assert_eq!(sampled, keys, "SAMPLES lists exactly KEYS, in order");
        for (key, value) in SAMPLES {
            // A key without a parser arm panics in the parser (debug).
            let (_, diagnostics) = resolve(&format!("{key} = {value}\n"));
            assert!(diagnostics.is_empty(), "{key}: {diagnostics:?}");
            let (_, diagnostics) = resolve(&format!("{key} =\n"));
            assert!(
                diagnostics
                    .iter()
                    .all(|d| !d.message.contains("unsupported key")),
                "{key}: {diagnostics:?}"
            );
        }
    }

    #[test]
    fn show_config_prints_every_key_once_in_one_block() {
        let shown = show_config(&StartupConfig::default());
        let mut printed = shown_keys(&shown);
        let count = printed.len();
        printed.sort_unstable();
        printed.dedup();
        assert_eq!(printed.len(), count, "a key's lines are not together");
        let expected: Vec<&str> = KEYS
            .iter()
            .map(|spec| spec.name)
            .filter(|key| NOT_SHOWN.iter().all(|(hidden, _)| hidden != key))
            .collect();
        assert_eq!(printed, expected);
    }

    #[test]
    fn show_config_reads_back_as_the_same_config_for_every_key() {
        for (key, value) in SAMPLES {
            if NOT_SHOWN.iter().any(|(hidden, _)| hidden == key) {
                continue;
            }
            let (config, _) = resolve(&format!("{key} = {value}\n"));
            assert!(
                normalized(config.clone()) != normalized(resolve("").0),
                "{key}: the sample must differ from the default"
            );
            let shown = show_config(&config);
            let (read_back, diagnostics) = resolve(&shown);
            assert!(diagnostics.is_empty(), "{key}: {diagnostics:?}\n{shown}");
            if SECRETS.contains(key) {
                assert!(shown.contains(&format!("{key} = <redacted>\n")), "{key}");
                assert!(!shown.contains(value), "{key}: the secret is printed");
                continue;
            }
            assert!(
                normalized(read_back) == normalized(config),
                "{key} = {value} does not read back from:\n{}",
                shown
                    .lines()
                    .filter(|line| line.starts_with(&format!("{key} =")))
                    .collect::<Vec<_>>()
                    .join("\n")
            );
        }
    }

    #[test]
    fn show_config_reads_back_with_every_key_set_together() {
        let text: String = SAMPLES
            .iter()
            .filter(|(key, _)| !SECRETS.contains(key) && *key != "config-file")
            .map(|(key, value)| format!("{key} = {value}\n"))
            .collect();
        let (config, diagnostics) = resolve(&text);
        assert!(
            diagnostics
                .iter()
                .all(|d| !d.message.contains("unsupported"))
        );
        let (read_back, _) = resolve(&show_config(&config));
        assert!(normalized(read_back) == normalized(config));
    }

    #[test]
    fn default_config_reads_back() {
        let default = resolve("").0;
        let (read_back, diagnostics) = resolve(&show_config(&default));
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        assert!(normalized(read_back) == normalized(default));
    }

    #[test]
    fn repeatable_keys_print_one_line_per_entry() {
        let (config, _) =
            resolve("font-family = A\nfont-family = B\npalette = 1=#ff0000\npalette = 2=#00ff00\n");
        let shown = show_config(&config);
        for line in [
            "font-family = A\n",
            "font-family = B\n",
            "palette = 1=#ff0000\n",
            "palette = 2=#00ff00\n",
            "keybind = \n",
        ] {
            assert!(shown.contains(line), "{line:?} in {shown}");
        }
        for spec in KEYS.iter().filter(|spec| spec.kind == KeyKind::Repeatable) {
            assert!(
                crate::keys::is_repeatable(spec.name),
                "{}: repeatable",
                spec.name
            );
        }
    }

    #[test]
    fn show_config_renders_defaults_as_key_value_lines() {
        let output = show_config(&StartupConfig::default());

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
            crate::DEFAULT_QUICK_TERMINAL_HOTKEY
        )));
        assert!(output.contains("quick-terminal-size = 40%\n"));
        assert!(output.contains("quick-terminal-screen = mouse\n"));
        assert!(output.contains("quick-terminal-position = top\n"));
        assert!(output.contains("quick-terminal-animation-duration = 0.2\n"));
        assert!(output.contains("tab-bar-position = top\n"));
        assert!(output.contains("sidebar-enabled = false\n"));
        assert!(output.contains("sidebar-width = 360\n"));
        assert!(output.contains("sidebar-tab-height = 30\n"));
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
        assert!(output.contains("remote-hub = \n"));
        assert!(output.contains("remote-name = \n"));
        assert!(output.contains("remote-host = false\n"));
        assert!(
            output.lines().all(|line| line.contains(" = ")),
            "every line must be `key = value`"
        );
    }

    #[test]
    fn show_config_renders_launch_settings() {
        let defaults = show_config(&StartupConfig::default());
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

        let (overrides, diagnostics) = crate::parse_overrides(
            std::path::Path::new("/tmp/noa-show-config"),
            "command = fish\ninitial-command = tmux new -A\nworking-directory = home\n\
             env = A=1\nenv = B=2\nenv = A=\nterm = xterm\nshell-integration = none\n",
        );
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        let output = show_config(&overrides.apply_to(StartupConfig::default()));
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
    fn show_config_redacts_client_token() {
        let config = StartupConfig {
            client_remote: Some("remote.example:61771".to_string()),
            client_token: Some("client-secret-literal".to_string()),
            client_token_file: Some(std::path::PathBuf::from("/tmp/client-token")),
            ..Default::default()
        };

        let output = show_config(&config);

        assert!(output.contains("client-remote = remote.example:61771\n"));
        assert!(output.contains("client-token = <redacted>\n"));
        assert!(output.contains("client-token-file = /tmp/client-token\n"));
        assert!(!output.contains("client-secret-literal"));
    }

    #[test]
    fn show_config_renders_remote_keys() {
        for hub in ["hub.example", "noa@hub.example:443", "noa@[2001:db8::1]:22"] {
            let (config, diagnostics) = resolve(&format!(
                "remote-hub = {hub}\nremote-name = home-mini\nremote-host = true\n"
            ));
            assert!(diagnostics.is_empty(), "{diagnostics:?}");
            let output = show_config(&config);
            assert!(output.contains(&format!("remote-hub = {hub}\n")));
            assert!(output.contains("remote-name = home-mini\n"));
            assert!(output.contains("remote-host = true\n"));
        }
    }

    #[test]
    fn show_config_renders_set_values() {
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
            quick_terminal_size: crate::QuickTerminalSize {
                primary: Some(crate::QuickTerminalSizeDim::Percent(50.0)),
                secondary: Some(crate::QuickTerminalSizeDim::Pixels(300)),
            },
            quick_terminal_screen: crate::QuickTerminalScreen::MacosMenuBar,
            quick_terminal_position: crate::QuickTerminalPosition::Left,
            quick_terminal_animation_duration: 0.0,
            sidebar_enabled: true,
            sidebar_width: 280.0,
            sidebar_tab_height: 44.0,
            sidebar_font_size: 12.5,
            sidebar_hotkey: Some("cmd+shift+s".to_string()),
            sidebar_preview_lines: 4,
            visual_bell: true,
            audible_bell: true,
            audible_bell_when_unfocused: true,
            audible_bell_dock_bounce: true,
            auto_approve: true,
            auto_approve_trust: false,
            send_selection_send_enter: true,
            font: crate::FontConfig {
                families: vec!["JetBrains Mono".to_string(), "Menlo".to_string()],
                features: vec![crate::FontFeature {
                    tag: *b"liga",
                    enabled: false,
                }],
                variations: vec![crate::FontVariation {
                    tag: *b"wght",
                    value: 700.0,
                }],
                ..Default::default()
            },
            ..Default::default()
        };

        let output = show_config(&config);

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
        assert!(output.contains("sidebar-tab-height = 44\n"));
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
}
