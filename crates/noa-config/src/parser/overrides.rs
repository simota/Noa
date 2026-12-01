use std::path::Path;

use crate::{
    ConfigOverrides, EnvEdit, FontConfig, KeybindConfig, LaunchCommand, LaunchOverrides,
    ShellIntegrationSetting, WorkingDirectory,
};

use super::command_palette_entry::parse_command_palette_entry;
use super::diagnostics::{
    invalid_value_diagnostic, unknown_key_diagnostic, window_pair_diagnostic,
};
use super::includes::{SourcedDirective, expand_directives};
use super::values::*;
use super::{Diagnostic, Directive};

pub fn parse_overrides(path: &Path, source: &str) -> (ConfigOverrides, Vec<Diagnostic>) {
    let (directives, mut diagnostics) = expand_directives(path, source);
    let (overrides, mut build_diagnostics) = build_overrides(&directives);
    diagnostics.append(&mut build_diagnostics);
    (overrides, diagnostics)
}

pub(crate) fn build_overrides(
    directives: &[SourcedDirective],
) -> (ConfigOverrides, Vec<Diagnostic>) {
    let mut cols = None;
    let mut rows = None;
    let mut font_size = None;
    let mut theme = None;
    let mut font = FontConfig::default();
    let mut palette = Vec::new();
    let mut clipboard_read = None;
    let mut clipboard_write = None;
    let mut clipboard_write_limit_bytes = None;
    let mut clipboard_paste_protection = None;
    let mut mouse_shift_capture = None;
    let mut copy_on_select = None;
    let mut right_click_action = None;
    let mut middle_click_action = None;
    let mut file_link_editor = None;
    let mut confirm_quit = None;
    let mut title_report = None;
    let mut link_osc8 = None;
    let mut scrollback_compression = None;
    let mut cursor_click_to_move = None;
    let mut vt_window_resize_allowed = None;
    let mut vt_xt_checksum_report = None;
    let mut vt_xt_checksum_extension = None;
    let mut window_padding_x = None;
    let mut window_padding_y = None;
    let mut window_padding_balance = None;
    let mut background = None;
    let mut foreground = None;
    let mut cursor_color = None;
    let mut selection_foreground = None;
    let mut selection_background = None;
    let mut minimum_contrast = None;
    let mut cursor_style = None;
    let mut cursor_style_blink = None;
    let mut cursor_stop_blinking_after_secs = None;
    let mut ember_idle_after_secs = None;
    let mut background_opacity = None;
    let mut background_blur_radius = None;
    let mut glassmorphism = None;
    let mut background_image = None;
    let mut background_image_opacity = None;
    let mut background_image_position = None;
    let mut background_image_fit = None;
    let mut background_image_repeat = None;
    let mut background_image_interval_secs = None;
    let mut scrollback_limit = None;
    let mut scrollback_limit_lines = None;
    let mut image_storage_limit = None;
    let mut abnormal_command_exit_runtime_ms = None;
    let mut window_save_state = None;
    let mut scrollback_persist = None;
    let mut scrollback_persist_limit = None;
    let mut scrollback_persist_total_limit = None;
    let mut scrollback_persist_max_age_days = None;
    let mut scrollback_persist_encrypt = None;
    let mut macos_option_as_alt = None;
    let mut macos_titlebar_style = None;
    let mut macos_non_native_fullscreen = None;
    let mut macos_titlebar_proxy_icon = None;
    let mut macos_applescript = None;
    let mut quick_terminal_hotkey = None;
    let mut quick_terminal_size = None;
    let mut quick_terminal_autohide = None;
    let mut quick_terminal_screen = None;
    let mut quick_terminal_position = None;
    let mut quick_terminal_animation_duration = None;
    let mut scratch_terminal_key = None;
    let mut scratch_terminal_size = None;
    let mut sidebar_enabled = None;
    let mut sidebar_width = None;
    let mut sidebar_font_size = None;
    let mut sidebar_hotkey = None;
    let mut sidebar_preview_lines = None;
    let mut resize_overlay = None;
    let mut visual_bell = None;
    let mut audible_bell = None;
    let mut audible_bell_when_unfocused = None;
    let mut audible_bell_dock_bounce = None;
    let mut auto_approve = None;
    let mut send_selection_send_enter = None;
    let mut ember = None;
    let mut keybinds = Vec::new();
    let mut command_palette_entries = Vec::new();
    let mut server_enable = None;
    let mut server_port = None;
    let mut server_bind = None;
    let mut server_token = None;
    let mut server_scopes = None;
    let mut client_remote = None;
    let mut client_token = None;
    let mut client_token_file = None;
    let mut launch = LaunchOverrides::default();
    let mut selection_word_chars = None;
    let mut diagnostics = Vec::new();
    let mut window_pair_path = std::path::PathBuf::new();

    for sourced in directives {
        let path = sourced.path.as_path();
        let directive = &sourced.directive;
        match directive.key.as_str() {
            "selection-word-chars" => {
                if let Some(value) = parse_launch_value(
                    path,
                    directive,
                    &mut diagnostics,
                    parse_selection_word_chars,
                ) {
                    selection_word_chars = Some(value);
                }
            }
            "command" => {
                if let Some(command) =
                    parse_launch_value(path, directive, &mut diagnostics, LaunchCommand::parse)
                {
                    launch.command = Some(command);
                }
            }
            "initial-command" => {
                if let Some(command) =
                    parse_launch_value(path, directive, &mut diagnostics, LaunchCommand::parse)
                {
                    launch.initial_command = Some(command);
                }
            }
            "working-directory" => {
                if let Some(dir) =
                    parse_launch_value(path, directive, &mut diagnostics, WorkingDirectory::parse)
                {
                    launch.working_directory = Some(dir);
                }
            }
            "window-inherit-working-directory" => {
                if let Some(inherit) = parse_bool_directive(path, directive, &mut diagnostics) {
                    launch.window_inherit_working_directory = Some(inherit);
                }
            }
            // Repeatable, applied in order: `env =` clears what earlier
            // directives (and lower config layers) set.
            "env" => match directive.value.as_deref() {
                None => launch.env.push(EnvEdit::Clear),
                Some(value) => match EnvEdit::parse(value) {
                    Some(edit) => launch.env.push(edit),
                    // The value may be a secret: name only the variable.
                    None => diagnostics.push(invalid_value_diagnostic(
                        path,
                        "env",
                        &match value.split_once('=') {
                            Some((key, _)) => format!("{}=<redacted>", key.trim()),
                            None => "<redacted>".to_string(),
                        },
                    )),
                },
            },
            "term" => {
                if let Some(term) =
                    parse_launch_value(path, directive, &mut diagnostics, crate::launch::parse_term)
                {
                    launch.term = Some(term);
                }
            }
            "shell-integration" => {
                if let Some(setting) = parse_launch_value(
                    path,
                    directive,
                    &mut diagnostics,
                    ShellIntegrationSetting::parse,
                ) {
                    launch.shell_integration = Some(setting);
                }
            }
            "window-width" => {
                window_pair_path = path.to_path_buf();
                cols = parse_u16(path, directive, &mut diagnostics);
            }
            "window-height" => {
                window_pair_path = path.to_path_buf();
                rows = parse_u16(path, directive, &mut diagnostics);
            }
            "font-size" => {
                font_size = parse_font_size(path, directive, &mut diagnostics);
            }
            // The last well-formed `theme` directive wins outright — a
            // single name after a pair (or a pair after a single name)
            // replaces it rather than leaving both set (B04).
            "theme" => {
                if let Some(setting) = parse_theme(path, directive, &mut diagnostics) {
                    theme = Some(setting);
                }
            }
            "font-family" => {
                parse_family(directive, &mut font.families);
            }
            "font-family-bold" => {
                parse_family(directive, &mut font.families_bold);
            }
            "font-family-italic" => {
                parse_family(directive, &mut font.families_italic);
            }
            "font-family-bold-italic" => {
                parse_family(directive, &mut font.families_bold_italic);
            }
            "font-feature" => {
                parse_font_feature(path, directive, &mut diagnostics, &mut font.features);
            }
            "font-variation" => {
                parse_font_variation(path, directive, &mut diagnostics, &mut font.variations);
            }
            "font-variation-bold" => {
                parse_font_variation(path, directive, &mut diagnostics, &mut font.variations_bold);
            }
            "font-variation-italic" => {
                parse_font_variation(
                    path,
                    directive,
                    &mut diagnostics,
                    &mut font.variations_italic,
                );
            }
            "font-variation-bold-italic" => {
                parse_font_variation(
                    path,
                    directive,
                    &mut diagnostics,
                    &mut font.variations_bold_italic,
                );
            }
            "font-synthetic-style" => {
                font.synthetic_style = parse_synthetic_style(path, directive, &mut diagnostics);
            }
            "alpha-blending" => {
                font.alpha_blending = parse_alpha_blending(path, directive, &mut diagnostics);
            }
            "font-thicken" => {
                font.thicken = parse_font_thicken(path, directive, &mut diagnostics);
            }
            "font-thicken-strength" => {
                font.thicken_strength =
                    parse_font_thicken_strength(path, directive, &mut diagnostics);
            }
            "clipboard-read" => {
                clipboard_read = parse_clipboard_access(path, directive, &mut diagnostics);
            }
            "clipboard-write" => {
                clipboard_write = parse_clipboard_access(path, directive, &mut diagnostics);
            }
            "clipboard-write-limit-bytes" => {
                clipboard_write_limit_bytes = parse_byte_limit(path, directive, &mut diagnostics);
            }
            "copy-on-select" => {
                use crate::CopyOnSelect;
                let value = directive.value.as_deref().unwrap_or("");
                copy_on_select = match value {
                    "none" => Some(CopyOnSelect::None),
                    "primary" => Some(CopyOnSelect::Primary),
                    "clipboard" => Some(CopyOnSelect::Clipboard),
                    "both" => Some(CopyOnSelect::Both),
                    // Ghostty's pre-1.4 booleans: `true` is the selection
                    // clipboard where one exists, else the system clipboard.
                    "true" if cfg!(any(target_os = "linux", target_os = "freebsd")) => {
                        Some(CopyOnSelect::Primary)
                    }
                    "true" => Some(CopyOnSelect::Clipboard),
                    "false" => Some(CopyOnSelect::None),
                    _ => {
                        diagnostics.push(invalid_value_diagnostic(path, &directive.key, value));
                        None
                    }
                };
            }
            "right-click-action" => {
                use crate::RightClickAction;
                let value = directive.value.as_deref().unwrap_or("");
                right_click_action = match value {
                    "context-menu" => Some(RightClickAction::ContextMenu),
                    "paste" => Some(RightClickAction::Paste),
                    "copy" => Some(RightClickAction::Copy),
                    "copy-or-paste" => Some(RightClickAction::CopyOrPaste),
                    "ignore" => Some(RightClickAction::Ignore),
                    _ => {
                        diagnostics.push(invalid_value_diagnostic(path, &directive.key, value));
                        None
                    }
                };
            }
            "middle-click-action" => {
                use crate::MiddleClickAction;
                let value = directive.value.as_deref().unwrap_or("");
                middle_click_action = match value {
                    "primary-paste" => Some(MiddleClickAction::PrimaryPaste),
                    "clipboard-paste" => Some(MiddleClickAction::ClipboardPaste),
                    "ignore" => Some(MiddleClickAction::Ignore),
                    _ => {
                        diagnostics.push(invalid_value_diagnostic(path, &directive.key, value));
                        None
                    }
                };
            }
            "mouse-shift-capture" => {
                use crate::MouseShiftCapture;
                let value = directive.value.as_deref().unwrap_or("");
                mouse_shift_capture = match value {
                    "false" => Some(MouseShiftCapture::False),
                    "true" => Some(MouseShiftCapture::True),
                    "always" => Some(MouseShiftCapture::Always),
                    "never" => Some(MouseShiftCapture::Never),
                    _ => {
                        diagnostics.push(invalid_value_diagnostic(path, &directive.key, value));
                        None
                    }
                };
            }
            "clipboard-paste-protection" => {
                clipboard_paste_protection =
                    parse_bool_directive(path, directive, &mut diagnostics);
            }
            "confirm-quit" => {
                confirm_quit = parse_bool_directive(path, directive, &mut diagnostics);
            }
            "title-report" => {
                title_report = parse_bool_directive(path, directive, &mut diagnostics);
            }
            "link-osc8" => {
                link_osc8 = parse_bool_directive(path, directive, &mut diagnostics);
            }
            "scrollback-compression" => {
                scrollback_compression = parse_bool_directive(path, directive, &mut diagnostics);
            }
            "cursor-click-to-move" => {
                cursor_click_to_move = parse_bool_directive(path, directive, &mut diagnostics);
            }
            "vt-window-resize-allowed" => {
                vt_window_resize_allowed = parse_bool_directive(path, directive, &mut diagnostics);
            }
            "vt-xt-checksum-report" => {
                vt_xt_checksum_report = parse_bool_directive(path, directive, &mut diagnostics);
            }
            "vt-xt-checksum-extension" => {
                vt_xt_checksum_extension =
                    parse_xt_checksum_extension(path, directive, &mut diagnostics);
            }
            "window-padding-x" => {
                window_padding_x = parse_non_negative_f32(path, directive, &mut diagnostics);
            }
            "window-padding-y" => {
                window_padding_y = parse_non_negative_f32(path, directive, &mut diagnostics);
            }
            "window-padding-balance" => {
                window_padding_balance =
                    parse_window_padding_balance(path, directive, &mut diagnostics);
            }
            "background" => {
                background = parse_color(path, directive, &mut diagnostics);
            }
            "foreground" => {
                foreground = parse_color(path, directive, &mut diagnostics);
            }
            "cursor-color" => {
                cursor_color = parse_color(path, directive, &mut diagnostics);
            }
            "selection-foreground" => {
                selection_foreground = parse_color(path, directive, &mut diagnostics);
            }
            "selection-background" => {
                selection_background = parse_color(path, directive, &mut diagnostics);
            }
            "minimum-contrast" => {
                minimum_contrast = parse_minimum_contrast(path, directive, &mut diagnostics);
            }
            "cursor-style" => {
                cursor_style = parse_cursor_style(path, directive, &mut diagnostics);
            }
            "cursor-style-blink" => {
                cursor_style_blink = parse_bool_directive(path, directive, &mut diagnostics);
            }
            "cursor-stop-blinking-after" => {
                cursor_stop_blinking_after_secs =
                    parse_cursor_stop_blinking_after(path, directive, &mut diagnostics);
            }
            "ember-idle-after" => {
                ember_idle_after_secs = parse_ember_idle_after(path, directive, &mut diagnostics);
            }
            "background-opacity" => {
                background_opacity = parse_opacity(path, directive, &mut diagnostics);
            }
            "background-blur-radius" => {
                background_blur_radius = parse_blur_radius(path, directive, &mut diagnostics);
            }
            "glassmorphism" => {
                glassmorphism = parse_glassmorphism(path, directive, &mut diagnostics);
            }
            "background-image" => {
                background_image = parse_background_image(directive);
            }
            "background-image-opacity" => {
                background_image_opacity = parse_opacity(path, directive, &mut diagnostics);
            }
            "background-image-position" => {
                background_image_position =
                    parse_background_image_position(path, directive, &mut diagnostics);
            }
            "background-image-fit" => {
                background_image_fit =
                    parse_background_image_fit(path, directive, &mut diagnostics);
            }
            "background-image-repeat" => {
                background_image_repeat = parse_bool_directive(path, directive, &mut diagnostics);
            }
            "background-image-interval" => {
                background_image_interval_secs =
                    parse_background_image_interval(path, directive, &mut diagnostics);
            }
            // Ghostty 1.4.0 renamed `scrollback-limit`; the old name still
            // sets the same value.
            "scrollback-limit-bytes" | "scrollback-limit" => {
                scrollback_limit = parse_byte_limit(path, directive, &mut diagnostics)
                    .map(|limit| limit.unwrap_or(usize::MAX));
            }
            "scrollback-limit-lines" => {
                scrollback_limit_lines = parse_byte_limit(path, directive, &mut diagnostics);
            }
            "image-storage-limit" => {
                image_storage_limit = parse_usize(path, directive, &mut diagnostics);
            }
            "abnormal-command-exit-runtime" => {
                abnormal_command_exit_runtime_ms = parse_u32(path, directive, &mut diagnostics);
            }
            "window-save-state" => {
                window_save_state = parse_window_save_state(path, directive, &mut diagnostics);
            }
            "scrollback-persist" => {
                scrollback_persist = parse_scrollback_persist(path, directive, &mut diagnostics);
            }
            "scrollback-persist-limit" => {
                scrollback_persist_limit = parse_usize(path, directive, &mut diagnostics);
            }
            "scrollback-persist-total-limit" => {
                scrollback_persist_total_limit = parse_usize(path, directive, &mut diagnostics);
            }
            "scrollback-persist-max-age-days" => {
                scrollback_persist_max_age_days = parse_u64(path, directive, &mut diagnostics);
            }
            "scrollback-persist-encrypt" => {
                scrollback_persist_encrypt =
                    parse_bool_directive(path, directive, &mut diagnostics);
            }
            "macos-option-as-alt" => {
                macos_option_as_alt = parse_macos_option_as_alt(path, directive, &mut diagnostics);
            }
            "macos-titlebar-style" => {
                macos_titlebar_style =
                    parse_macos_titlebar_style(path, directive, &mut diagnostics);
            }
            "macos-non-native-fullscreen" => {
                macos_non_native_fullscreen =
                    parse_bool_directive(path, directive, &mut diagnostics);
            }
            "macos-titlebar-proxy-icon" => {
                macos_titlebar_proxy_icon =
                    parse_macos_titlebar_proxy_icon(path, directive, &mut diagnostics);
            }
            "macos-applescript" => {
                macos_applescript = parse_bool_directive(path, directive, &mut diagnostics);
            }
            "quick-terminal-hotkey" => {
                // `none`/`off`/`false`/empty explicitly disable the hotkey,
                // normalized to the empty-string sentinel so it overrides the
                // built-in default through the `.or()` merge.
                quick_terminal_hotkey = Some(match directive.value.as_deref() {
                    None => String::new(),
                    Some(value) => match value.trim().to_ascii_lowercase().as_str() {
                        "" | "none" | "off" | "false" => String::new(),
                        _ => value.to_string(),
                    },
                });
            }
            "quick-terminal-size" => {
                quick_terminal_size = parse_quick_terminal_size(path, directive, &mut diagnostics);
            }
            "quick-terminal-autohide" => {
                quick_terminal_autohide = parse_bool_directive(path, directive, &mut diagnostics);
            }
            "quick-terminal-screen" => {
                quick_terminal_screen =
                    parse_quick_terminal_screen(path, directive, &mut diagnostics);
            }
            "quick-terminal-position" => {
                quick_terminal_position =
                    parse_quick_terminal_position(path, directive, &mut diagnostics);
            }
            "quick-terminal-animation-duration" => {
                quick_terminal_animation_duration =
                    parse_non_negative_f32(path, directive, &mut diagnostics);
            }
            "scratch-terminal-key" => {
                // Mirror `sidebar-hotkey`: the chord is stored verbatim for
                // the app-layer keybind engine to interpret; `none`/`off`/
                // `false`/empty normalize to the empty-string sentinel that
                // disables it.
                scratch_terminal_key = Some(match directive.value.as_deref() {
                    None => String::new(),
                    Some(value) => match value.trim().to_ascii_lowercase().as_str() {
                        "" | "none" | "off" | "false" => String::new(),
                        _ => value.to_string(),
                    },
                });
            }
            "scratch-terminal-size" => {
                scratch_terminal_size =
                    parse_scratch_terminal_size(path, directive, &mut diagnostics);
            }
            "sidebar-enabled" => {
                sidebar_enabled = parse_bool_directive(path, directive, &mut diagnostics);
            }
            "sidebar-width" => {
                sidebar_width = parse_sidebar_width(path, directive, &mut diagnostics);
            }
            "sidebar-font-size" => {
                sidebar_font_size = parse_sidebar_font_size(path, directive, &mut diagnostics);
            }
            "sidebar-hotkey" => {
                // Mirror `quick-terminal-hotkey`: the chord is stored verbatim
                // for the app-layer parser to interpret; `none`/`off`/`false`/
                // empty normalize to the empty-string sentinel that disables it.
                sidebar_hotkey = Some(match directive.value.as_deref() {
                    None => String::new(),
                    Some(value) => match value.trim().to_ascii_lowercase().as_str() {
                        "" | "none" | "off" | "false" => String::new(),
                        _ => value.to_string(),
                    },
                });
            }
            "sidebar-preview-lines" => {
                sidebar_preview_lines =
                    parse_sidebar_preview_lines(path, directive, &mut diagnostics);
            }
            "resize-overlay" => {
                resize_overlay = parse_resize_overlay(path, directive, &mut diagnostics);
            }
            "visual-bell" => {
                visual_bell = parse_bool_directive(path, directive, &mut diagnostics);
            }
            "audible-bell" => {
                audible_bell = parse_bool_directive(path, directive, &mut diagnostics);
            }
            "audible-bell-when-unfocused" => {
                audible_bell_when_unfocused =
                    parse_bool_directive(path, directive, &mut diagnostics);
            }
            "audible-bell-dock-bounce" => {
                audible_bell_dock_bounce = parse_bool_directive(path, directive, &mut diagnostics);
            }
            "file-link-editor" => {
                if let Some(value) = directive.value.as_deref() {
                    if let Some(editor) = crate::FileLinkEditor::parse(value) {
                        file_link_editor = Some(editor);
                    } else {
                        diagnostics.push(invalid_value_diagnostic(path, &directive.key, value));
                    }
                }
            }
            "auto-approve" => {
                auto_approve = parse_bool_directive(path, directive, &mut diagnostics);
            }
            "send-selection-send-enter" => {
                send_selection_send_enter = parse_bool_directive(path, directive, &mut diagnostics);
            }
            "ember" => {
                ember = parse_bool_directive(path, directive, &mut diagnostics);
            }
            "keybind" => {
                if let Some(keybind) = parse_keybind_config(path, directive, &mut diagnostics) {
                    keybinds.push(keybind);
                }
            }
            "command-palette-entry" => {
                if let Some(entry) = parse_command_palette_entry(path, directive, &mut diagnostics)
                {
                    command_palette_entries.push(entry);
                }
            }
            "palette" => {
                parse_palette_entry(path, directive, &mut diagnostics, &mut palette);
            }
            "server-enable" => {
                server_enable = parse_bool_directive(path, directive, &mut diagnostics);
            }
            "server-port" => {
                server_port = parse_u16(path, directive, &mut diagnostics);
            }
            "server-bind" => {
                server_bind = parse_ip_addr_string(path, directive, &mut diagnostics);
            }
            "server-token" => {
                server_token = directive.value.clone();
            }
            "server-scopes" => {
                server_scopes = directive.value.clone();
            }
            "client-remote" => {
                client_remote = directive.value.clone();
            }
            "client-token" => {
                client_token = directive.value.clone();
            }
            "client-token-file" => {
                client_token_file = directive.value.as_deref().map(std::path::PathBuf::from);
            }
            unknown => {
                diagnostics.push(unknown_key_diagnostic(path, unknown));
            }
        }
    }

    if cols.is_some() ^ rows.is_some() {
        diagnostics.push(window_pair_diagnostic(&window_pair_path));
        cols = None;
        rows = None;
    } else if let (Some(width), Some(height)) = (cols, rows) {
        cols = Some(width.max(10));
        rows = Some(height.max(4));
    }

    (
        ConfigOverrides {
            cols,
            rows,
            font_size,
            theme,
            font,
            palette,
            clipboard_read,
            clipboard_write,
            clipboard_write_limit_bytes,
            clipboard_paste_protection,
            mouse_shift_capture,
            copy_on_select,
            right_click_action,
            middle_click_action,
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
            selection_foreground,
            selection_background,
            minimum_contrast,
            cursor_style,
            cursor_style_blink,
            cursor_stop_blinking_after_secs,
            ember_idle_after_secs,
            background_opacity,
            background_blur_radius,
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
            sidebar_enabled,
            sidebar_width,
            sidebar_font_size,
            sidebar_hotkey,
            sidebar_preview_lines,
            resize_overlay,
            visual_bell,
            audible_bell,
            audible_bell_when_unfocused,
            audible_bell_dock_bounce,
            auto_approve,
            send_selection_send_enter,
            ember,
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
            launch,
            selection_word_chars,
        },
        diagnostics,
    )
}

/// `selection-word-chars`: the value's characters, as written (quote the
/// value to include a space). Capped, and free of control characters.
fn parse_selection_word_chars(value: &str) -> Option<String> {
    (value.chars().count() <= 256 && !value.chars().any(char::is_control))
        .then(|| value.to_string())
}

/// A launch key's value through `parse`; an empty value leaves the key
/// unset (like the other scalar keys), an unparsable one diagnoses.
fn parse_launch_value<T>(
    path: &Path,
    directive: &Directive,
    diagnostics: &mut Vec<Diagnostic>,
    parse: impl FnOnce(&str) -> Option<T>,
) -> Option<T> {
    let value = directive.value.as_deref()?;
    let parsed = parse(value);
    if parsed.is_none() {
        diagnostics.push(invalid_value_diagnostic(path, &directive.key, value));
    }
    parsed
}

fn parse_keybind_config(
    path: &Path,
    directive: &Directive,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<KeybindConfig> {
    let Some(value) = directive.value.as_deref().map(str::trim) else {
        diagnostics.push(invalid_value_diagnostic(path, &directive.key, ""));
        return None;
    };
    if value.eq_ignore_ascii_case("clear") {
        return Some(KeybindConfig::Clear);
    }

    let Some((trigger, action)) = value.split_once('=') else {
        diagnostics.push(invalid_value_diagnostic(path, &directive.key, value));
        return None;
    };
    let trigger = trigger.trim();
    let action = action.trim();
    if trigger.is_empty() || action.is_empty() {
        diagnostics.push(invalid_value_diagnostic(path, &directive.key, value));
        return None;
    }
    if action.eq_ignore_ascii_case("unbind") {
        return Some(KeybindConfig::Unbind {
            trigger: trigger.to_string(),
        });
    }
    Some(KeybindConfig::Bind {
        trigger: trigger.to_string(),
        action: action.to_string(),
    })
}

pub(crate) fn is_supported_scalar_key(key: &str) -> bool {
    matches!(
        key,
        "window-width"
            | "window-height"
            | "font-size"
            | "theme"
            | "clipboard-read"
            | "clipboard-write"
            | "clipboard-write-limit-bytes"
            | "clipboard-paste-protection"
            | "copy-on-select"
            | "right-click-action"
            | "middle-click-action"
            | "file-link-editor"
            | "confirm-quit"
            | "title-report"
            | "link-osc8"
            | "scrollback-compression"
            | "cursor-click-to-move"
            | "vt-window-resize-allowed"
            | "vt-xt-checksum-report"
            | "vt-xt-checksum-extension"
            | "window-padding-x"
            | "window-padding-y"
            | "window-padding-balance"
            | "background"
            | "foreground"
            | "cursor-color"
            | "selection-foreground"
            | "selection-background"
            | "minimum-contrast"
            | "cursor-style"
            | "cursor-style-blink"
            | "cursor-stop-blinking-after"
            | "ember-idle-after"
            | "alpha-blending"
            | "background-opacity"
            | "background-blur-radius"
            | "glassmorphism"
            | "background-image"
            | "background-image-opacity"
            | "background-image-position"
            | "background-image-fit"
            | "background-image-repeat"
            | "background-image-interval"
            | "scrollback-limit-bytes"
            | "scrollback-limit"
            | "scrollback-limit-lines"
            | "image-storage-limit"
            | "abnormal-command-exit-runtime"
            | "window-save-state"
            | "scrollback-persist"
            | "scrollback-persist-limit"
            | "scrollback-persist-total-limit"
            | "scrollback-persist-max-age-days"
            | "scrollback-persist-encrypt"
            | "macos-option-as-alt"
            | "macos-titlebar-style"
            | "macos-non-native-fullscreen"
            | "macos-titlebar-proxy-icon"
            | "macos-applescript"
            | "quick-terminal-hotkey"
            | "quick-terminal-size"
            | "quick-terminal-autohide"
            | "quick-terminal-screen"
            | "quick-terminal-position"
            | "quick-terminal-animation-duration"
            | "scratch-terminal-key"
            | "scratch-terminal-size"
            | "sidebar-enabled"
            | "sidebar-width"
            | "sidebar-font-size"
            | "sidebar-hotkey"
            | "sidebar-preview-lines"
            | "resize-overlay"
            | "visual-bell"
            | "audible-bell"
            | "audible-bell-when-unfocused"
            | "audible-bell-dock-bounce"
            | "auto-approve"
            | "send-selection-send-enter"
            | "ember"
            | "command"
            | "initial-command"
            | "working-directory"
            | "window-inherit-working-directory"
            | "term"
            | "shell-integration"
            | "selection-word-chars"
    )
}
