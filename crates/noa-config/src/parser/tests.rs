use std::fs;
use std::path::{Path, PathBuf};

use noa_core::{CursorAnimation, MetricModifier, Rgb, TerminalColor, UnfocusedCursorStyle};

use crate::{
    AlphaBlendingMode, BackgroundImageFit, BackgroundImagePosition, ClipboardAccess,
    CommandPaletteEntryConfig, ConfigOverrides, CursorShape, FontConfig, FontFeature,
    FontVariation, GlassLevel, KeybindConfig, MacosOptionAsAlt, MacosTitlebarStyle,
    PaletteOverride, QuickTerminalPosition, QuickTerminalScreen, QuickTerminalSize,
    QuickTerminalSizeDim, ScratchTerminalSize, ScrollbackPersist, SyntheticStyleMode,
    ThemeAppearancePair, ThemeSetting, WindowSaveState,
};

use super::*;

fn path() -> &'static Path {
    Path::new("/tmp/noa-test-config")
}

fn diagnostic_messages(diagnostics: &[Diagnostic]) -> Vec<&str> {
    diagnostics
        .iter()
        .map(|diagnostic| diagnostic.message.as_str())
        .collect()
}

#[test]
fn parse_directives_handles_ghostty_line_rules() {
    let directives = parse_directives(
        "\u{feff}window-width   =   120\r\n  # a comment\nfont-size = 14 # not a comment\nnot-a-directive\nwindow-height = \"30\"\n",
    );

    assert_eq!(
        directives,
        vec![
            Directive {
                line: 1,
                key: "window-width".to_string(),
                value: Some("120".to_string()),
                quoted: false,
            },
            Directive {
                line: 3,
                key: "font-size".to_string(),
                value: Some("14 # not a comment".to_string()),
                quoted: false,
            },
            Directive {
                line: 5,
                key: "window-height".to_string(),
                value: Some("30".to_string()),
                quoted: true,
            },
        ]
    );
}

#[test]
fn parse_directives_keeps_malformed_quotes_literal() {
    let directives =
        parse_directives("window-width = \"120\nfont-size = \"ab\"cd\"\nwindow-height = \"\"");

    assert_eq!(directives[0].value.as_deref(), Some("\"120"));
    assert_eq!(directives[1].value.as_deref(), Some("\"ab\"cd\""));
    assert_eq!(directives[2].value.as_deref(), Some(""));
}

#[test]
fn scalar_values_are_last_wins_and_empty_resets() {
    let (overrides, diagnostics) = parse_overrides(
        path(),
        "font-size = 14\nfont-size = 16\nwindow-width = 120\nwindow-height = 30\nwindow-height =",
    );

    assert_eq!(overrides.font_size, Some(16.0));
    assert_eq!(overrides.cols, None);
    assert_eq!(overrides.rows, None);
    assert_eq!(diagnostics.len(), 1);
    assert!(diagnostics[0].message.contains("window-width"));
    assert!(diagnostics[0].message.contains("window-height"));
}

#[test]
fn quoted_empty_numeric_value_is_invalid_not_reset() {
    let (overrides, diagnostics) = parse_overrides(path(), "window-width = \"\"");

    assert_eq!(overrides.cols, None);
    assert!(diagnostics.iter().any(|diagnostic| {
        diagnostic.message.contains("window-width") && diagnostic.message.contains("invalid")
    }));
}

#[test]
fn unknown_key_malformed_palette_and_missing_include_diagnostics_are_distinct() {
    let (_, unknown) = parse_overrides(path(), "bogus-key = x");
    let (_, palette) = parse_overrides(path(), "palette = not-a-valid-entry");
    let (_, config_file) = parse_overrides(
        path(),
        "config-file = /nonexistent/noa-config-tests/missing",
    );

    let messages = [
        unknown[0].message.as_str(),
        palette[0].message.as_str(),
        config_file[0].message.as_str(),
    ];
    assert_ne!(messages[0], messages[1]);
    assert_ne!(messages[0], messages[2]);
    assert_ne!(messages[1], messages[2]);
}

#[test]
fn palette_entries_parse_index_and_color() {
    let (overrides, diagnostics) =
        parse_overrides(path(), "palette = 0=#101010\npalette = 255=#eeeeee");

    assert!(diagnostics.is_empty());
    assert_eq!(
        overrides.palette,
        vec![
            PaletteOverride {
                index: 0,
                color: Rgb::new(0x10, 0x10, 0x10),
            },
            PaletteOverride {
                index: 255,
                color: Rgb::new(0xee, 0xee, 0xee),
            },
        ]
    );
}

#[test]
fn palette_entry_rejects_malformed_value() {
    let (overrides, diagnostics) = parse_overrides(path(), "palette = not-a-valid-entry");

    assert!(overrides.palette.is_empty());
    assert_eq!(diagnostics.len(), 1);
    assert!(diagnostics[0].message.contains("palette"));
}

#[test]
fn keybind_entries_are_retained_in_order() {
    let (overrides, diagnostics) = parse_overrides(
        path(),
        "keybind = cmd+i=prompt_surface_title\n\
         keybind = cmd+t=unbind\n\
         keybind = clear",
    );

    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(
        overrides.keybinds,
        vec![
            KeybindConfig::Bind {
                trigger: "cmd+i".to_string(),
                action: "prompt_surface_title".to_string(),
            },
            KeybindConfig::Unbind {
                trigger: "cmd+t".to_string(),
            },
            KeybindConfig::Clear,
        ]
    );
}

#[test]
fn keybind_rejects_malformed_values() {
    for source in ["keybind = cmd+t", "keybind = =tab.new"] {
        let (overrides, diagnostics) = parse_overrides(path(), source);

        assert!(overrides.keybinds.is_empty(), "{source:?}");
        assert_eq!(diagnostics.len(), 1, "{source:?}: {diagnostics:?}");
        assert!(diagnostics[0].message.contains("keybind"));
        assert!(diagnostics[0].message.contains("invalid value"));
    }
}

// AC-WP0-01: `font-family` and its per-style variants parse for real
// (no "not yet supported" diagnostic) and land in `FontConfig`; an
// empty value resets the list (see `empty_font_family_resets_the_stack`).
#[test]
fn font_family_and_style_variants_are_retained_for_real() {
    let (overrides, diagnostics) = parse_overrides(
        path(),
        "font-family = JetBrains Mono\n\
             font-family-bold = JetBrains Mono Bold\n\
             font-family-italic = JetBrains Mono Italic\n\
             font-family-bold-italic = JetBrains Mono Bold Italic",
    );

    assert!(diagnostics.is_empty());
    assert_eq!(overrides.font.families, vec!["JetBrains Mono".to_string()]);
    assert_eq!(
        overrides.font.families_bold,
        vec!["JetBrains Mono Bold".to_string()]
    );
    assert_eq!(
        overrides.font.families_italic,
        vec!["JetBrains Mono Italic".to_string()]
    );
    assert_eq!(
        overrides.font.families_bold_italic,
        vec!["JetBrains Mono Bold Italic".to_string()]
    );
}

// B06 (2026-09 audit, Ghostty parity): an empty `font-family = ` resets the
// accumulated list; a later directive starts the list over.
#[test]
fn empty_font_family_resets_the_stack() {
    let (overrides, diagnostics) =
        parse_overrides(path(), "font-family = A\nfont-family = B\nfont-family = ");
    assert!(diagnostics.is_empty());
    assert!(overrides.font.families.is_empty());

    let (overrides, diagnostics) =
        parse_overrides(path(), "font-family = A\nfont-family = \nfont-family = B");
    assert!(diagnostics.is_empty());
    assert_eq!(overrides.font.families, vec!["B".to_string()]);

    let (overrides, diagnostics) =
        parse_overrides(path(), "font-family-bold = X\nfont-family-bold = \"\"");
    assert!(diagnostics.is_empty());
    assert!(overrides.font.families_bold.is_empty());
}

#[test]
fn font_family_accumulates_a_stack_across_directives() {
    let (overrides, diagnostics) = parse_overrides(
        path(),
        "font-family = JetBrains Mono\nfont-family = Fira Code",
    );

    assert!(diagnostics.is_empty());
    assert_eq!(
        overrides.font.families,
        vec!["JetBrains Mono".to_string(), "Fira Code".to_string()]
    );
}

// B06 (Ghostty parity): a bare `key =` on every family variant is a silent
// list reset — no diagnostic, no entry.
#[test]
fn empty_font_family_value_is_a_silent_reset_for_every_variant() {
    for key in [
        "font-family",
        "font-family-bold",
        "font-family-italic",
        "font-family-bold-italic",
    ] {
        let (overrides, diagnostics) = parse_overrides(path(), &format!("{key} = X\n{key} ="));

        assert_eq!(overrides.font, FontConfig::default(), "{key}");
        assert!(diagnostics.is_empty(), "{key}: {diagnostics:?}");
    }
}

// AC-WP0-03: `font-feature`, `font-variation` (+ per-style variants), and
// `font-synthetic-style` parse and validate into `FontConfig`; malformed
// values yield a precise diagnostic.
#[test]
fn font_feature_parses_enabled_and_disabled_tags() {
    let (overrides, diagnostics) =
        parse_overrides(path(), "font-feature = calt\nfont-feature = -liga");

    assert!(diagnostics.is_empty());
    assert_eq!(
        overrides.font.features,
        vec![
            FontFeature {
                tag: *b"calt",
                enabled: true
            },
            FontFeature {
                tag: *b"liga",
                enabled: false
            },
        ]
    );
}

#[test]
fn malformed_font_feature_tag_produces_a_diagnostic() {
    for value in ["ca", "toolong", "-calt=1", "liga=x", "calt,,liga"] {
        let (overrides, diagnostics) = parse_overrides(path(), &format!("font-feature = {value}"));

        assert!(overrides.font.features.is_empty(), "{value:?}");
        assert_eq!(diagnostics.len(), 1, "{value:?}: {diagnostics:?}");
        assert!(diagnostics[0].message.contains("font-feature"));
    }
}

#[test]
fn font_variation_and_style_variants_parse_axis_value_pairs() {
    let (overrides, diagnostics) = parse_overrides(
        path(),
        "font-variation = wght=700\n\
             font-variation-bold = wght=800\n\
             font-variation-italic = slnt=-10\n\
             font-variation-bold-italic = wght=800",
    );

    assert!(diagnostics.is_empty());
    assert_eq!(
        overrides.font.variations,
        vec![FontVariation {
            tag: *b"wght",
            value: 700.0
        }]
    );
    assert_eq!(
        overrides.font.variations_bold,
        vec![FontVariation {
            tag: *b"wght",
            value: 800.0
        }]
    );
    assert_eq!(
        overrides.font.variations_italic,
        vec![FontVariation {
            tag: *b"slnt",
            value: -10.0
        }]
    );
    assert_eq!(
        overrides.font.variations_bold_italic,
        vec![FontVariation {
            tag: *b"wght",
            value: 800.0
        }]
    );
}

#[test]
fn font_variation_missing_value_produces_a_diagnostic() {
    for value in ["wght", "wght=", "toolong=700", "wght=not-a-number"] {
        let (overrides, diagnostics) =
            parse_overrides(path(), &format!("font-variation = {value}"));

        assert!(overrides.font.variations.is_empty(), "{value:?}");
        assert_eq!(diagnostics.len(), 1, "{value:?}: {diagnostics:?}");
        assert!(diagnostics[0].message.contains("font-variation"));
    }
}

#[test]
fn font_synthetic_style_accepts_all_documented_modes() {
    for (value, expected) in [
        ("true", SyntheticStyleMode::Both),
        ("false", SyntheticStyleMode::Neither),
        ("no-bold", SyntheticStyleMode::NoBold),
        ("no-italic", SyntheticStyleMode::NoItalic),
    ] {
        let (overrides, diagnostics) =
            parse_overrides(path(), &format!("font-synthetic-style = {value}"));

        assert!(diagnostics.is_empty(), "{value:?}: {diagnostics:?}");
        assert_eq!(overrides.font.synthetic_style, Some(expected));
    }
}

#[test]
fn font_synthetic_style_rejects_unknown_values() {
    let (overrides, diagnostics) = parse_overrides(path(), "font-synthetic-style = maybe");

    assert_eq!(overrides.font.synthetic_style, None);
    assert_eq!(diagnostics.len(), 1);
    assert!(diagnostics[0].message.contains("font-synthetic-style"));
    assert!(diagnostics[0].message.contains("maybe"));
}

// AC-WP0-04: `alpha-blending = linear` parses AND produces a fallback
// diagnostic; `alpha-blending = native` produces no diagnostic.
// `font-thicken` / `font-thicken-strength` are now consumed (glyph
// coverage dilation in noa-font), so they parse with no diagnostic.
#[test]
fn alpha_blending_native_is_real_with_no_diagnostic() {
    let (overrides, diagnostics) = parse_overrides(path(), "alpha-blending = native");

    assert!(diagnostics.is_empty());
    assert_eq!(
        overrides.font.alpha_blending,
        Some(AlphaBlendingMode::Native)
    );
}

#[test]
fn alpha_blending_linear_parses_with_no_diagnostic() {
    for (value, expected) in [
        ("linear", AlphaBlendingMode::Linear),
        ("linear-corrected", AlphaBlendingMode::LinearCorrected),
    ] {
        let (overrides, diagnostics) =
            parse_overrides(path(), &format!("alpha-blending = {value}"));

        assert_eq!(overrides.font.alpha_blending, Some(expected));
        assert!(diagnostics.is_empty(), "{value:?}: {diagnostics:?}");
    }
}

#[test]
fn font_thicken_parses_with_no_diagnostic() {
    let (overrides, diagnostics) = parse_overrides(path(), "font-thicken = true");

    assert_eq!(overrides.font.thicken, Some(true));
    assert!(diagnostics.is_empty(), "consumed key emits no diagnostic");
}

#[test]
fn font_thicken_strength_parses_with_no_diagnostic() {
    let (overrides, diagnostics) = parse_overrides(path(), "font-thicken-strength = 128");

    assert_eq!(overrides.font.thicken_strength, Some(128));
    assert!(diagnostics.is_empty(), "consumed key emits no diagnostic");
}

#[test]
fn clipboard_read_parses_each_mode() {
    for (value, expected) in [
        ("deny", ClipboardAccess::Deny),
        ("ask", ClipboardAccess::Ask),
        ("allow", ClipboardAccess::Allow),
    ] {
        let (overrides, diagnostics) =
            parse_overrides(path(), &format!("clipboard-read = {value}"));
        assert_eq!(overrides.clipboard_read, Some(expected), "{value:?}");
        assert!(diagnostics.is_empty(), "{value:?}: {diagnostics:?}");
    }
}

#[test]
fn clipboard_read_invalid_value_warns() {
    let (overrides, diagnostics) = parse_overrides(path(), "clipboard-read = maybe");

    assert_eq!(overrides.clipboard_read, None);
    assert_eq!(diagnostics.len(), 1);
    assert!(diagnostics[0].message.contains("clipboard-read"));
}

#[test]
fn scrollback_compression_defaults_on_and_parses_a_bool() {
    assert!(crate::StartupConfig::default().scrollback_compression);
    let (overrides, diagnostics) = parse_overrides(path(), "scrollback-compression = false");
    assert_eq!(overrides.scrollback_compression, Some(false));
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
}

#[test]
fn cursor_click_to_move_defaults_on_and_parses_a_bool() {
    assert!(crate::StartupConfig::default().cursor_click_to_move);
    let (overrides, diagnostics) = parse_overrides(path(), "cursor-click-to-move = false");
    assert_eq!(overrides.cursor_click_to_move, Some(false));
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
}

#[test]
fn vt_window_resize_allowed_defaults_off_and_parses_a_bool() {
    assert!(!crate::StartupConfig::default().vt_window_resize_allowed);
    let (overrides, diagnostics) = parse_overrides(path(), "vt-window-resize-allowed = true");
    assert_eq!(overrides.vt_window_resize_allowed, Some(true));
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
}

#[test]
fn vt_xt_checksum_report_defaults_off_and_parses_a_bool() {
    assert!(!crate::StartupConfig::default().vt_xt_checksum_report);
    let (overrides, diagnostics) = parse_overrides(path(), "vt-xt-checksum-report = true");
    assert_eq!(overrides.vt_xt_checksum_report, Some(true));
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
}

#[test]
fn vt_xt_checksum_extension_applies_flags_over_the_dec_default() {
    let dec = crate::XtChecksumExtension::default();
    assert_eq!(
        crate::StartupConfig::default().vt_xt_checksum_extension,
        dec
    );
    // esctest's `--xterm-checksum` setting (xterm's `checksumExtension: 23`).
    let (overrides, diagnostics) = parse_overrides(
        path(),
        "vt-xt-checksum-extension = no-negate, no-attributes,no-trim,full",
    );
    assert_eq!(
        overrides.vt_xt_checksum_extension,
        Some(crate::XtChecksumExtension {
            negate: false,
            attributes: false,
            trim: false,
            undrawn: false,
            full: true,
        })
    );
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(
        dec.to_config_string(),
        "negate,attributes,trim,no-undrawn,no-full"
    );
}

#[test]
fn vt_xt_checksum_extension_rejects_unknown_flags() {
    let (overrides, diagnostics) =
        parse_overrides(path(), "vt-xt-checksum-extension = negate,bogus");
    assert_eq!(overrides.vt_xt_checksum_extension, None);
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
}

#[test]
fn clipboard_write_parses_each_mode_and_defaults_to_allow() {
    assert_eq!(
        crate::StartupConfig::default().clipboard_write,
        ClipboardAccess::Allow
    );
    for (value, expected) in [
        ("deny", ClipboardAccess::Deny),
        ("ask", ClipboardAccess::Ask),
        ("allow", ClipboardAccess::Allow),
    ] {
        let (overrides, diagnostics) =
            parse_overrides(path(), &format!("clipboard-write = {value}"));
        assert_eq!(overrides.clipboard_write, Some(expected), "{value:?}");
        assert!(diagnostics.is_empty(), "{value:?}: {diagnostics:?}");
    }
}

#[test]
fn scrollback_limit_lines_takes_a_count_or_unlimited() {
    // Ghostty 1.4.0's default is `unlimited`.
    assert_eq!(crate::StartupConfig::default().scrollback_limit_lines, None);
    let (overrides, _) = parse_overrides(path(), "scrollback-limit-lines = 567");
    assert_eq!(overrides.scrollback_limit_lines, Some(Some(567)));
    let (overrides, _) = parse_overrides(path(), "scrollback-limit-lines = unlimited");
    assert_eq!(overrides.scrollback_limit_lines, Some(None));
    let (overrides, diagnostics) = parse_overrides(path(), "scrollback-limit-lines = lots");
    assert_eq!(overrides.scrollback_limit_lines, None);
    assert_eq!(diagnostics.len(), 1);
}

#[test]
fn clipboard_write_limit_bytes_takes_a_count_or_unlimited() {
    assert_eq!(
        crate::StartupConfig::default().clipboard_write_limit_bytes,
        Some(64 * 1024 * 1024)
    );
    let (overrides, _) = parse_overrides(path(), "clipboard-write-limit-bytes = 0");
    assert_eq!(overrides.clipboard_write_limit_bytes, Some(Some(0)));
    let (overrides, _) = parse_overrides(path(), "clipboard-write-limit-bytes = unlimited");
    assert_eq!(overrides.clipboard_write_limit_bytes, Some(None));
    let (overrides, diagnostics) = parse_overrides(path(), "clipboard-write-limit-bytes = lots");
    assert_eq!(overrides.clipboard_write_limit_bytes, None);
    assert_eq!(diagnostics.len(), 1);
}

#[test]
fn right_click_action_parses_ghostty_values() {
    use crate::RightClickAction;
    for (value, expected) in [
        ("context-menu", RightClickAction::ContextMenu),
        ("paste", RightClickAction::Paste),
        ("copy", RightClickAction::Copy),
        ("copy-or-paste", RightClickAction::CopyOrPaste),
        ("ignore", RightClickAction::Ignore),
    ] {
        let (overrides, diagnostics) =
            parse_overrides(path(), &format!("right-click-action = {value}"));
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        assert_eq!(overrides.right_click_action, Some(expected));
    }
    let (overrides, diagnostics) = parse_overrides(path(), "right-click-action = menu");
    assert_eq!(overrides.right_click_action, None);
    assert_eq!(diagnostics.len(), 1);
}

#[test]
fn middle_click_action_parses_ghostty_values() {
    use crate::MiddleClickAction;
    for (value, expected) in [
        ("primary-paste", MiddleClickAction::PrimaryPaste),
        ("clipboard-paste", MiddleClickAction::ClipboardPaste),
        ("ignore", MiddleClickAction::Ignore),
    ] {
        let (overrides, diagnostics) =
            parse_overrides(path(), &format!("middle-click-action = {value}"));
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        assert_eq!(overrides.middle_click_action, Some(expected));
    }
    let (overrides, diagnostics) = parse_overrides(path(), "middle-click-action = paste");
    assert_eq!(overrides.middle_click_action, None);
    assert_eq!(diagnostics.len(), 1);
}

#[test]
fn link_osc8_is_a_bool_defaulting_on() {
    assert!(crate::StartupConfig::default().link_osc8);
    let (overrides, diagnostics) = parse_overrides(path(), "link-osc8 = false");
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(overrides.link_osc8, Some(false));
}

#[test]
fn copy_on_select_parses_ghostty_values() {
    use crate::CopyOnSelect;
    let legacy_true = if cfg!(any(target_os = "linux", target_os = "freebsd")) {
        CopyOnSelect::Primary
    } else {
        CopyOnSelect::Clipboard
    };
    for (value, expected) in [
        ("none", CopyOnSelect::None),
        ("primary", CopyOnSelect::Primary),
        ("clipboard", CopyOnSelect::Clipboard),
        ("both", CopyOnSelect::Both),
        ("true", legacy_true),
        ("false", CopyOnSelect::None),
    ] {
        let (overrides, diagnostics) =
            parse_overrides(path(), &format!("copy-on-select = {value}"));
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        assert_eq!(overrides.copy_on_select, Some(expected));
    }
    let (overrides, diagnostics) = parse_overrides(path(), "copy-on-select = selection");
    assert_eq!(overrides.copy_on_select, None);
    assert_eq!(diagnostics.len(), 1);
}

#[test]
fn clipboard_paste_protection_parses_bool() {
    let (overrides, diagnostics) = parse_overrides(path(), "clipboard-paste-protection = false");

    assert_eq!(overrides.clipboard_paste_protection, Some(false));
    assert!(diagnostics.is_empty());
}

#[test]
fn file_link_editor_validates_fixed_editors_and_merges_overrides() {
    use crate::FileLinkEditor;
    let (base, diagnostics) = parse_overrides(path(), "file-link-editor = code");
    assert!(diagnostics.is_empty());
    let (higher, diagnostics) = parse_overrides(path(), "file-link-editor = zed");
    assert!(diagnostics.is_empty());
    let config = base.merge(higher).apply_to(crate::StartupConfig::default());
    assert_eq!(config.file_link_editor, FileLinkEditor::Zed);
    let (invalid, diagnostics) = parse_overrides(path(), "file-link-editor = sh -c bad");
    assert!(invalid.file_link_editor.is_none());
    assert!(!diagnostics.is_empty());
}

#[test]
fn confirm_quit_parses_bool() {
    let (overrides, diagnostics) = parse_overrides(path(), "confirm-quit = false");

    assert_eq!(overrides.confirm_quit, Some(false));
    assert!(diagnostics.is_empty());
}

#[test]
fn title_report_parses_bool() {
    let (overrides, diagnostics) = parse_overrides(path(), "title-report = true");

    assert_eq!(overrides.title_report, Some(true));
    assert!(diagnostics.is_empty());
}

#[test]
fn window_padding_parses_non_negative_floats() {
    let (overrides, diagnostics) =
        parse_overrides(path(), "window-padding-x = 8\nwindow-padding-y = 4.5");

    assert!(diagnostics.is_empty());
    assert_eq!(overrides.window_padding_x, Some(8.0));
    assert_eq!(overrides.window_padding_y, Some(4.5));
}

#[test]
fn window_padding_rejects_negative_and_non_numeric() {
    for source in ["window-padding-x = -1", "window-padding-y = wide"] {
        let (overrides, diagnostics) = parse_overrides(path(), source);

        assert_eq!(overrides.window_padding_x, None);
        assert_eq!(overrides.window_padding_y, None);
        assert_eq!(diagnostics.len(), 1, "{source:?}: {diagnostics:?}");
        assert!(diagnostics[0].message.contains("window-padding"));
    }
}

#[test]
fn window_padding_balance_parses_ghostty_values() {
    for (value, expected) in [
        ("false", noa_core::PaddingBalance::Off),
        ("true", noa_core::PaddingBalance::Capped),
        ("equal", noa_core::PaddingBalance::Equal),
    ] {
        let (overrides, diagnostics) =
            parse_overrides(path(), &format!("window-padding-balance = {value}"));

        assert!(diagnostics.is_empty(), "{value}: {diagnostics:?}");
        assert_eq!(overrides.window_padding_balance, Some(expected));
    }

    let (overrides, diagnostics) = parse_overrides(path(), "window-padding-balance = center");
    assert_eq!(overrides.window_padding_balance, None);
    assert_eq!(diagnostics.len(), 1);
}

#[test]
fn colors_parse_both_hex_forms_case_insensitively() {
    let (overrides, diagnostics) = parse_overrides(
        path(),
        "background = #1a2B3c\n\
             foreground = FFEEdd\n\
             cursor-color = #00FF00\n\
             selection-foreground = 010203\n\
             selection-background = #abcdef",
    );

    assert!(diagnostics.is_empty());
    assert_eq!(overrides.background, Some(Rgb::new(0x1a, 0x2b, 0x3c)));
    assert_eq!(overrides.foreground, Some(Rgb::new(0xff, 0xee, 0xdd)));
    assert_eq!(
        overrides.cursor_color,
        Some(TerminalColor::Rgb(Rgb::new(0x00, 0xff, 0x00)))
    );
    assert_eq!(overrides.selection_foreground, Some(Rgb::new(1, 2, 3)));
    assert_eq!(
        overrides.selection_background,
        Some(Rgb::new(0xab, 0xcd, 0xef))
    );
}

#[test]
fn cursor_colors_accept_ghostty_cell_keywords() {
    let (overrides, diagnostics) = parse_overrides(
        path(),
        "cursor-color = cell-foreground\n\
             cursor-text = cell-background\n\
             cursor-color-unfocused = DarkSlateGray",
    );

    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(overrides.cursor_color, Some(TerminalColor::CellForeground));
    assert_eq!(overrides.cursor_text, Some(TerminalColor::CellBackground));
    assert_eq!(
        overrides.cursor_color_unfocused,
        Some(TerminalColor::Rgb(Rgb::new(47, 79, 79)))
    );

    let (overrides, diagnostics) = parse_overrides(path(), "cursor-text = cell-fg");
    assert_eq!(overrides.cursor_text, None);
    assert_eq!(diagnostics.len(), 1);
}

#[test]
fn cursor_opacity_clamps_like_ghostty() {
    for (value, expected) in [("0.4", 0.4), ("-1", 0.0), ("3", 1.0)] {
        let (overrides, diagnostics) =
            parse_overrides(path(), &format!("cursor-opacity = {value}"));
        assert!(diagnostics.is_empty(), "{value}: {diagnostics:?}");
        assert_eq!(overrides.cursor_opacity, Some(expected));
    }
    let (overrides, diagnostics) = parse_overrides(path(), "cursor-opacity = half");
    assert_eq!(overrides.cursor_opacity, None);
    assert_eq!(diagnostics.len(), 1);
}

#[test]
fn adjust_cursor_metrics_parse_percent_and_pixels() {
    let (overrides, diagnostics) = parse_overrides(
        path(),
        "adjust-cursor-thickness = 3\n\
             adjust-cursor-height = -25%",
    );
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(
        overrides.adjust_cursor_thickness,
        Some(MetricModifier::Absolute(3))
    );
    assert_eq!(
        overrides.adjust_cursor_height,
        Some(MetricModifier::Percent(-25.0))
    );

    for bad in ["1.5", "thick", "%", "inf%"] {
        let (overrides, diagnostics) =
            parse_overrides(path(), &format!("adjust-cursor-height = {bad}"));
        assert_eq!(overrides.adjust_cursor_height, None, "{bad}");
        assert_eq!(diagnostics.len(), 1, "{bad}");
    }
}

#[test]
fn unfocused_cursor_style_and_animation_parse_keywords() {
    let (overrides, diagnostics) = parse_overrides(
        path(),
        "cursor-style-unfocused = none\n\
             cursor-animation = smooth",
    );
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(
        overrides.cursor_style_unfocused,
        Some(UnfocusedCursorStyle::Hidden)
    );
    assert_eq!(overrides.cursor_animation, Some(CursorAnimation::Smooth));

    let (overrides, diagnostics) = parse_overrides(path(), "cursor-animation = bounce");
    assert_eq!(overrides.cursor_animation, None);
    assert_eq!(diagnostics.len(), 1);
}

#[test]
fn minimum_contrast_accepts_wcag_ratio_range() {
    for (value, expected) in [("1", 1.0), ("1.1", 1.1), ("21", 21.0)] {
        let (overrides, diagnostics) =
            parse_overrides(path(), &format!("minimum-contrast = {value}"));

        assert!(diagnostics.is_empty(), "{value}: {diagnostics:?}");
        assert_eq!(overrides.minimum_contrast, Some(expected));
    }
}

#[test]
fn mouse_scroll_multiplier_parses_ghostty_forms() {
    let both = |precision, discrete| crate::MouseScrollMultiplier {
        precision,
        discrete,
    };
    for (source, expected) in [
        ("mouse-scroll-multiplier = 3", both(3.0, 3.0)),
        ("mouse-scroll-multiplier = precision:0.5", both(0.5, 3.0)),
        ("mouse-scroll-multiplier = discrete:5", both(1.0, 5.0)),
        (
            "mouse-scroll-multiplier = precision:0.1, discrete:3",
            both(0.1, 3.0),
        ),
        (
            "mouse-scroll-multiplier = discrete:4\nmouse-scroll-multiplier = precision:2",
            both(2.0, 4.0),
        ),
        ("mouse-scroll-multiplier = 0", both(0.01, 0.01)),
        (
            "mouse-scroll-multiplier = discrete:99999",
            both(1.0, 10_000.0),
        ),
    ] {
        let (overrides, diagnostics) = parse_overrides(path(), source);

        assert!(diagnostics.is_empty(), "{source}: {diagnostics:?}");
        assert_eq!(
            overrides.mouse_scroll_multiplier,
            Some(expected),
            "{source}"
        );
    }
}

#[test]
fn mouse_scroll_multiplier_rejects_malformed_values() {
    for value in [
        "fast",
        "nan",
        "precision",
        "precision:x",
        "lines:3",
        "discrete:2,",
    ] {
        let (overrides, diagnostics) =
            parse_overrides(path(), &format!("mouse-scroll-multiplier = {value}"));

        assert_eq!(overrides.mouse_scroll_multiplier, None, "{value}");
        assert_eq!(diagnostics.len(), 1, "{value}");
        assert!(diagnostics[0].message.contains("mouse-scroll-multiplier"));
    }
}

#[test]
fn scrollbar_accepts_system_and_never() {
    for (value, expected) in [
        ("system", crate::Scrollbar::System),
        ("never", crate::Scrollbar::Never),
    ] {
        let (overrides, diagnostics) = parse_overrides(path(), &format!("scrollbar = {value}"));

        assert!(diagnostics.is_empty(), "{value}: {diagnostics:?}");
        assert_eq!(overrides.scrollbar, Some(expected));
    }
    let (overrides, diagnostics) = parse_overrides(path(), "scrollbar = always");
    assert_eq!(overrides.scrollbar, None);
    assert_eq!(diagnostics.len(), 1);
}

#[test]
fn minimum_contrast_rejects_out_of_range_values() {
    for value in ["0.9", "22", "nan", "hard"] {
        let (overrides, diagnostics) =
            parse_overrides(path(), &format!("minimum-contrast = {value}"));

        assert_eq!(overrides.minimum_contrast, None, "{value}");
        assert_eq!(diagnostics.len(), 1, "{value}");
        assert!(diagnostics[0].message.contains("minimum-contrast"));
    }
}

#[test]
fn invalid_color_warns_and_falls_back() {
    for source in [
        "background = #12345",
        "foreground = #12345g",
        "cursor-color = ghostty",
        "selection-background = #1234567",
    ] {
        let (overrides, diagnostics) = parse_overrides(path(), source);

        assert_eq!(overrides.background, None);
        assert_eq!(overrides.foreground, None);
        assert_eq!(overrides.cursor_color, None);
        assert_eq!(overrides.selection_background, None);
        assert_eq!(diagnostics.len(), 1, "{source:?}: {diagnostics:?}");
        assert!(diagnostics[0].message.contains("invalid value"));
    }
}

#[test]
fn cursor_style_parses_each_shape() {
    for (value, expected) in [
        ("block", CursorShape::Block),
        ("bar", CursorShape::Bar),
        ("underline", CursorShape::Underline),
        ("block_hollow", CursorShape::BlockHollow),
    ] {
        let (overrides, diagnostics) = parse_overrides(path(), &format!("cursor-style = {value}"));

        assert_eq!(overrides.cursor_style, Some(expected), "{value:?}");
        assert!(diagnostics.is_empty(), "{value:?}: {diagnostics:?}");
    }
}

#[test]
fn cursor_style_rejects_unknown_shape() {
    let (overrides, diagnostics) = parse_overrides(path(), "cursor-style = beam");

    assert_eq!(overrides.cursor_style, None);
    assert_eq!(diagnostics.len(), 1);
    assert!(diagnostics[0].message.contains("cursor-style"));
    assert!(diagnostics[0].message.contains("beam"));
}

#[test]
fn cursor_style_blink_parses_bool() {
    let (overrides, diagnostics) = parse_overrides(path(), "cursor-style-blink = false");

    assert_eq!(overrides.cursor_style_blink, Some(false));
    assert!(diagnostics.is_empty());
}

#[test]
fn background_opacity_clamps_without_diagnostic() {
    for (value, expected) in [("0.5", 0.5), ("-0.2", 0.0), ("1.4", 1.0)] {
        let (overrides, diagnostics) =
            parse_overrides(path(), &format!("background-opacity = {value}"));

        assert_eq!(overrides.background_opacity, Some(expected), "{value:?}");
        assert!(diagnostics.is_empty(), "{value:?}: {diagnostics:?}");
    }
}

#[test]
fn background_opacity_rejects_non_numeric() {
    let (overrides, diagnostics) = parse_overrides(path(), "background-opacity = opaque");

    assert_eq!(overrides.background_opacity, None);
    assert_eq!(diagnostics.len(), 1);
    assert!(diagnostics[0].message.contains("background-opacity"));
}

#[test]
fn background_blur_radius_parses_int_bool_and_clamps() {
    for (value, expected) in [
        ("0", 0),
        ("20", 20),
        ("true", 20),
        ("false", 0),
        ("999", 64),
    ] {
        let (overrides, diagnostics) =
            parse_overrides(path(), &format!("background-blur-radius = {value}"));

        assert_eq!(
            overrides.background_blur_radius,
            Some(expected),
            "{value:?}"
        );
        assert!(diagnostics.is_empty(), "{value:?}: {diagnostics:?}");
    }
}

// `glassmorphism` is an opt-in appearance level: absent from the config it
// must stay `None` so the resolved default (`GlassLevel::Off`) wins. It
// accepts every legacy bool spelling for backward compatibility — an
// existing `glassmorphism = true` config must keep resolving to level `1`
// — plus the bare `2`/`3` level spellings, all case-insensitively.
#[test]
fn glassmorphism_parses_bool_and_defaults_to_unset() {
    let (absent, diagnostics) = parse_overrides(path(), "font-size = 13");
    assert_eq!(absent.glassmorphism, None);
    assert!(diagnostics.is_empty(), "{diagnostics:?}");

    for (value, expected) in [
        ("off", GlassLevel::Off),
        ("false", GlassLevel::Off),
        ("no", GlassLevel::Off),
        ("0", GlassLevel::Off),
        ("on", GlassLevel::One),
        ("true", GlassLevel::One),
        ("yes", GlassLevel::One),
        ("1", GlassLevel::One),
        ("2", GlassLevel::Two),
        ("3", GlassLevel::Three),
        ("4", GlassLevel::Four),
        ("5", GlassLevel::Five),
        // Case-insensitive.
        ("TRUE", GlassLevel::One),
        ("Off", GlassLevel::Off),
    ] {
        let (overrides, diagnostics) = parse_overrides(path(), &format!("glassmorphism = {value}"));
        assert_eq!(overrides.glassmorphism, Some(expected), "{value:?}");
        assert!(diagnostics.is_empty(), "{value:?}: {diagnostics:?}");
    }

    let (invalid, diagnostics) = parse_overrides(path(), "glassmorphism = frosted");
    assert_eq!(invalid.glassmorphism, None);
    assert_eq!(diagnostics.len(), 1);
    assert!(diagnostics[0].message.contains("glassmorphism"));

    let (invalid_level, diagnostics) = parse_overrides(path(), "glassmorphism = 6");
    assert_eq!(invalid_level.glassmorphism, None);
    assert_eq!(diagnostics.len(), 1);
    assert!(diagnostics[0].message.contains("glassmorphism"));
}

// `GlassLevel`'s `Display` is the only thing that writes this key back — the
// Settings panel's commit and undo, and the `noa --config` dump all go
// through it — and `parse_glassmorphism` is the only thing that reads it.
// They are two independent tables in two crates, so nothing but this test
// stops them drifting: a `Display` the parser rejects would make every panel
// save of the glass row write a value that the next load discards with a
// diagnostic, i.e. a setting that appears to save and never takes effect.
#[test]
fn every_glass_level_round_trips_through_its_own_display_spelling() {
    for level in GlassLevel::ALL {
        let (overrides, diagnostics) = parse_overrides(path(), &format!("glassmorphism = {level}"));
        assert_eq!(overrides.glassmorphism, Some(level), "{level:?}");
        assert!(diagnostics.is_empty(), "{level:?}: {diagnostics:?}");
    }
}

#[test]
fn background_blur_radius_rejects_non_integer() {
    let (overrides, diagnostics) = parse_overrides(path(), "background-blur-radius = blurry");

    assert_eq!(overrides.background_blur_radius, None);
    assert_eq!(diagnostics.len(), 1);
    assert!(diagnostics[0].message.contains("background-blur-radius"));
}

// AC-1: `background-image` parses to a path stored verbatim (`noa` is
// interpreted downstream); tilde expansion is also deferred to noa-app to keep
// this module IO-free.
#[test]
fn background_image_parses_path_verbatim() {
    let (overrides, diagnostics) = parse_overrides(path(), "background-image = /tmp/wall.png");
    assert!(diagnostics.is_empty());
    assert_eq!(
        overrides.background_image,
        Some(PathBuf::from("/tmp/wall.png"))
    );

    let (overrides, diagnostics) = parse_overrides(path(), "background-image = ~/pics/wall.png");
    assert!(diagnostics.is_empty());
    assert_eq!(
        overrides.background_image,
        Some(PathBuf::from("~/pics/wall.png"))
    );

    let (overrides, diagnostics) = parse_overrides(path(), "background-image = noa");
    assert!(diagnostics.is_empty());
    assert_eq!(overrides.background_image, Some(PathBuf::from("noa")));
}

#[test]
fn empty_background_image_disables_the_image() {
    let (overrides, diagnostics) = parse_overrides(path(), "background-image =");

    assert!(diagnostics.is_empty());
    assert_eq!(overrides.background_image, None);
}

// AC-2: `background-image-opacity` clamps like `background-opacity`.
#[test]
fn background_image_opacity_clamps_without_diagnostic() {
    for (value, expected) in [("0.5", 0.5), ("2.0", 1.0), ("-1", 0.0)] {
        let (overrides, diagnostics) =
            parse_overrides(path(), &format!("background-image-opacity = {value}"));
        assert_eq!(
            overrides.background_image_opacity,
            Some(expected),
            "{value:?}"
        );
        assert!(diagnostics.is_empty(), "{value:?}: {diagnostics:?}");
    }
    // Absent → default 1.0 through apply_to.
    assert_eq!(
        ConfigOverrides::default()
            .apply_to(crate::StartupConfig::default())
            .background_image_opacity,
        1.0
    );
}

// AC-3: each of the 9 position tokens parses; invalid → diagnostic;
// absent → center default.
#[test]
fn background_image_position_parses_nine_anchors() {
    for (value, expected) in [
        ("top-left", BackgroundImagePosition::TopLeft),
        ("top-center", BackgroundImagePosition::TopCenter),
        ("top-right", BackgroundImagePosition::TopRight),
        ("center-left", BackgroundImagePosition::CenterLeft),
        ("center", BackgroundImagePosition::Center),
        ("center-right", BackgroundImagePosition::CenterRight),
        ("bottom-left", BackgroundImagePosition::BottomLeft),
        ("bottom-center", BackgroundImagePosition::BottomCenter),
        ("bottom-right", BackgroundImagePosition::BottomRight),
    ] {
        let (overrides, diagnostics) =
            parse_overrides(path(), &format!("background-image-position = {value}"));
        assert_eq!(
            overrides.background_image_position,
            Some(expected),
            "{value:?}"
        );
        assert!(diagnostics.is_empty(), "{value:?}: {diagnostics:?}");
    }

    let (overrides, diagnostics) = parse_overrides(path(), "background-image-position = middle");
    assert_eq!(overrides.background_image_position, None);
    assert_eq!(diagnostics.len(), 1);
    assert!(diagnostics[0].message.contains("background-image-position"));

    assert_eq!(
        ConfigOverrides::default()
            .apply_to(crate::StartupConfig::default())
            .background_image_position,
        BackgroundImagePosition::Center
    );
}

// AC-4: each of none|contain|cover|stretch parses; invalid → diagnostic;
// absent → contain default.
#[test]
fn background_image_fit_parses_each_mode() {
    for (value, expected) in [
        ("none", BackgroundImageFit::None),
        ("contain", BackgroundImageFit::Contain),
        ("cover", BackgroundImageFit::Cover),
        ("stretch", BackgroundImageFit::Stretch),
    ] {
        let (overrides, diagnostics) =
            parse_overrides(path(), &format!("background-image-fit = {value}"));
        assert_eq!(overrides.background_image_fit, Some(expected), "{value:?}");
        assert!(diagnostics.is_empty(), "{value:?}: {diagnostics:?}");
    }

    let (overrides, diagnostics) = parse_overrides(path(), "background-image-fit = fill");
    assert_eq!(overrides.background_image_fit, None);
    assert_eq!(diagnostics.len(), 1);
    assert!(diagnostics[0].message.contains("background-image-fit"));

    assert_eq!(
        ConfigOverrides::default()
            .apply_to(crate::StartupConfig::default())
            .background_image_fit,
        BackgroundImageFit::Contain
    );
}

// AC-5: `background-image-repeat` parses bool; absent → false.
#[test]
fn background_image_repeat_parses_bool() {
    for (value, expected) in [("true", true), ("false", false)] {
        let (overrides, diagnostics) =
            parse_overrides(path(), &format!("background-image-repeat = {value}"));
        assert_eq!(
            overrides.background_image_repeat,
            Some(expected),
            "{value:?}"
        );
        assert!(diagnostics.is_empty(), "{value:?}: {diagnostics:?}");
    }
    assert!(
        !ConfigOverrides::default()
            .apply_to(crate::StartupConfig::default())
            .background_image_repeat
    );
}

#[test]
fn background_image_interval_parses_seconds_and_clamps_small_positive_values() {
    for (value, expected) in [("30", 30), ("10", 10), ("5", 5), ("1", 5)] {
        let (overrides, diagnostics) =
            parse_overrides(path(), &format!("background-image-interval = {value}"));

        assert_eq!(
            overrides.background_image_interval_secs,
            Some(expected),
            "{value:?}"
        );
        assert!(diagnostics.is_empty(), "{value:?}: {diagnostics:?}");
    }

    assert_eq!(
        ConfigOverrides::default()
            .apply_to(crate::StartupConfig::default())
            .background_image_interval_secs,
        crate::DEFAULT_BACKGROUND_IMAGE_INTERVAL_SECS
    );
}

#[test]
fn cursor_stop_blinking_after_parses_seconds_including_zero() {
    // `0` is a real value: never stop blinking (Ghostty-parity behavior).
    for (value, expected) in [("10", 10), ("0", 0), ("1", 1), ("900", 900)] {
        let (overrides, diagnostics) =
            parse_overrides(path(), &format!("cursor-stop-blinking-after = {value}"));

        assert_eq!(
            overrides.cursor_stop_blinking_after_secs,
            Some(expected),
            "{value:?}"
        );
        assert!(diagnostics.is_empty(), "{value:?}: {diagnostics:?}");
    }

    assert_eq!(
        ConfigOverrides::default()
            .apply_to(crate::StartupConfig::default())
            .cursor_stop_blinking_after_secs,
        crate::DEFAULT_CURSOR_STOP_BLINKING_AFTER_SECS
    );
}

#[test]
fn ember_idle_after_range_default_and_precedence() {
    assert!(is_known_key("ember-idle-after"));
    assert_eq!(crate::StartupConfig::default().ember_idle_after_secs, 0);
    for value in [0, 1, 60, 86_400] {
        let (overrides, diagnostics) =
            parse_overrides(path(), &format!("ember-idle-after = {value}"));
        assert!(diagnostics.is_empty());
        assert_eq!(overrides.ember_idle_after_secs, Some(value));
        assert_eq!(
            overrides
                .apply_to(crate::StartupConfig::default())
                .ember_idle_after_secs,
            value
        );
    }
    let (file, _) = parse_overrides(path(), "ember-idle-after = 30");
    let (cli, _) = parse_overrides(path(), "ember-idle-after = 0");
    assert_eq!(
        file.merge(cli)
            .apply_to(crate::StartupConfig::default())
            .ember_idle_after_secs,
        0
    );
}

#[test]
fn ember_idle_after_rejects_invalid_and_u64_max() {
    for value in [
        "-1",
        "1.5",
        "never",
        "",
        "86401",
        "18446744073709551615",
        "18446744073709551616",
    ] {
        let (overrides, diagnostics) =
            parse_overrides(path(), &format!("ember-idle-after = {value}"));
        assert_eq!(overrides.ember_idle_after_secs, None);
        assert_eq!(diagnostics.len(), 1);
        assert!(
            diagnostics[0]
                .message
                .contains("invalid value for `ember-idle-after`")
        );
        assert_eq!(
            overrides
                .apply_to(crate::StartupConfig::default())
                .ember_idle_after_secs,
            0
        );
    }
}

#[test]
fn cursor_stop_blinking_after_rejects_negative_and_non_integer_values() {
    for value in ["-1", "1.5", "never", ""] {
        let (overrides, diagnostics) =
            parse_overrides(path(), &format!("cursor-stop-blinking-after = {value}"));

        assert_eq!(overrides.cursor_stop_blinking_after_secs, None, "{value:?}");
        assert_eq!(diagnostics.len(), 1, "{value:?}: {diagnostics:?}");
        assert!(
            diagnostics[0]
                .message
                .contains("cursor-stop-blinking-after")
        );
        assert_eq!(
            overrides
                .apply_to(crate::StartupConfig::default())
                .cursor_stop_blinking_after_secs,
            crate::DEFAULT_CURSOR_STOP_BLINKING_AFTER_SECS,
            "{value:?}"
        );
    }
}

#[test]
fn background_image_interval_rejects_zero_negative_and_non_integer_values() {
    for value in ["0", "-1", "1.5", "fast"] {
        let (overrides, diagnostics) =
            parse_overrides(path(), &format!("background-image-interval = {value}"));

        assert_eq!(overrides.background_image_interval_secs, None, "{value:?}");
        assert_eq!(diagnostics.len(), 1, "{value:?}: {diagnostics:?}");
        assert!(diagnostics[0].message.contains("background-image-interval"));
        assert_eq!(
            overrides
                .apply_to(crate::StartupConfig::default())
                .background_image_interval_secs,
            crate::DEFAULT_BACKGROUND_IMAGE_INTERVAL_SECS,
            "{value:?}"
        );
    }
}

// AC-6 plus Noa's directory slideshow interval: background-image scalar keys
// are preserved by the one-shot import filter when present.
#[test]
fn background_image_keys_are_supported_scalar_keys_for_import() {
    for key in [
        "background-image",
        "background-image-opacity",
        "background-image-position",
        "background-image-fit",
        "background-image-repeat",
        "background-image-interval",
    ] {
        assert!(is_known_key(key), "{key}");
    }
}

#[test]
fn scrollback_limit_parses_byte_counts_including_zero() {
    for (value, expected) in [("10000000", 10_000_000), ("0", 0), ("512", 512)] {
        let (overrides, diagnostics) =
            parse_overrides(path(), &format!("scrollback-limit = {value}"));

        assert_eq!(overrides.scrollback_limit, Some(expected), "{value:?}");
        assert!(diagnostics.is_empty(), "{value:?}: {diagnostics:?}");
    }
}

#[test]
fn scrollback_limit_rejects_negative_and_non_numeric() {
    for value in ["-1", "lots", "1.5"] {
        let (overrides, diagnostics) =
            parse_overrides(path(), &format!("scrollback-limit = {value}"));

        assert_eq!(overrides.scrollback_limit, None, "{value:?}");
        assert_eq!(diagnostics.len(), 1, "{value:?}: {diagnostics:?}");
        assert!(diagnostics[0].message.contains("scrollback-limit"));
    }
}

#[test]
fn scrollback_limit_is_a_supported_scalar_key_for_import() {
    assert!(is_known_key("scrollback-limit"));
}

#[test]
fn image_storage_limit_parses_byte_counts_including_zero() {
    for (value, expected) in [("320000000", 320_000_000), ("0", 0), ("1024", 1024)] {
        let (overrides, diagnostics) =
            parse_overrides(path(), &format!("image-storage-limit = {value}"));

        assert_eq!(overrides.image_storage_limit, Some(expected), "{value:?}");
        assert!(diagnostics.is_empty(), "{value:?}: {diagnostics:?}");
    }
}

#[test]
fn image_storage_limit_rejects_non_numeric() {
    let (overrides, diagnostics) = parse_overrides(path(), "image-storage-limit = lots");
    assert_eq!(overrides.image_storage_limit, None);
    assert_eq!(diagnostics.len(), 1);
    assert!(diagnostics[0].message.contains("image-storage-limit"));
}

#[test]
fn image_storage_limit_is_a_supported_scalar_key_for_import() {
    assert!(is_known_key("image-storage-limit"));
}

#[test]
fn alpha_blending_is_a_supported_scalar_key_for_import() {
    assert!(is_known_key("alpha-blending"));
}

#[test]
fn window_save_state_parses_each_mode() {
    for (value, expected) in [
        ("default", WindowSaveState::Default),
        ("never", WindowSaveState::Never),
        ("always", WindowSaveState::Always),
    ] {
        let (overrides, diagnostics) =
            parse_overrides(path(), &format!("window-save-state = {value}"));
        assert_eq!(overrides.window_save_state, Some(expected), "{value:?}");
        assert!(diagnostics.is_empty(), "{value:?}: {diagnostics:?}");
    }
}

#[test]
fn window_save_state_rejects_unknown_value() {
    let (overrides, diagnostics) = parse_overrides(path(), "window-save-state = sometimes");

    assert_eq!(overrides.window_save_state, None);
    assert_eq!(diagnostics.len(), 1);
    assert!(diagnostics[0].message.contains("window-save-state"));
    assert!(diagnostics[0].message.contains("sometimes"));
}

#[test]
fn window_save_state_is_a_supported_scalar_key_for_import() {
    assert!(is_known_key("window-save-state"));
}

#[test]
fn scrollback_persist_parses_each_mode() {
    for (value, expected) in [
        ("never", ScrollbackPersist::Never),
        ("tail", ScrollbackPersist::Tail),
    ] {
        let (overrides, diagnostics) =
            parse_overrides(path(), &format!("scrollback-persist = {value}"));
        assert_eq!(overrides.scrollback_persist, Some(expected), "{value:?}");
        assert!(diagnostics.is_empty(), "{value:?}: {diagnostics:?}");
    }
}

#[test]
fn scrollback_persist_max_age_days_parses_zero_as_no_expiry() {
    let (overrides, diagnostics) = parse_overrides(path(), "scrollback-persist-max-age-days = 0");
    assert_eq!(overrides.scrollback_persist_max_age_days, Some(0));
    assert!(diagnostics.is_empty());
}

#[test]
fn scrollback_persist_max_age_days_rejects_a_unit_suffix() {
    // noa's config has no unit-suffix syntax anywhere; `7d` must diagnose
    // rather than silently parse as 7.
    let (overrides, diagnostics) = parse_overrides(path(), "scrollback-persist-max-age-days = 7d");
    assert_eq!(overrides.scrollback_persist_max_age_days, None);
    assert_eq!(diagnostics.len(), 1);
    assert!(
        diagnostics[0]
            .message
            .contains("scrollback-persist-max-age-days")
    );
}

#[test]
fn scrollback_persist_keys_are_supported_scalar_keys_for_import() {
    for key in [
        "scrollback-persist",
        "scrollback-persist-limit",
        "scrollback-persist-total-limit",
        "scrollback-persist-max-age-days",
    ] {
        assert!(is_known_key(key), "{key}");
    }
}

#[test]
fn macos_option_as_alt_parses_modes() {
    for (value, expected) in [
        ("false", MacosOptionAsAlt::None),
        ("none", MacosOptionAsAlt::None),
        ("true", MacosOptionAsAlt::Both),
        ("both", MacosOptionAsAlt::Both),
        ("left", MacosOptionAsAlt::Left),
        ("only-left", MacosOptionAsAlt::Left),
        ("right", MacosOptionAsAlt::Right),
        ("only-right", MacosOptionAsAlt::Right),
    ] {
        let (overrides, diagnostics) =
            parse_overrides(path(), &format!("macos-option-as-alt = {value}"));
        assert_eq!(overrides.macos_option_as_alt, Some(expected), "{value:?}");
        assert!(diagnostics.is_empty(), "{value:?}: {diagnostics:?}");
    }
}

#[test]
fn macos_option_as_alt_rejects_unknown_value() {
    let (overrides, diagnostics) = parse_overrides(path(), "macos-option-as-alt = maybe");

    assert_eq!(overrides.macos_option_as_alt, None);
    assert_eq!(diagnostics.len(), 1);
    assert!(diagnostics[0].message.contains("macos-option-as-alt"));
    assert!(diagnostics[0].message.contains("maybe"));
}

#[test]
fn macos_titlebar_style_parses_modes() {
    for (value, expected) in [
        ("native", MacosTitlebarStyle::Native),
        ("tabs", MacosTitlebarStyle::Native),
        ("transparent", MacosTitlebarStyle::Transparent),
    ] {
        let (overrides, diagnostics) =
            parse_overrides(path(), &format!("macos-titlebar-style = {value}"));
        assert_eq!(overrides.macos_titlebar_style, Some(expected), "{value:?}");
        assert!(diagnostics.is_empty(), "{value:?}: {diagnostics:?}");
    }
}

#[test]
fn macos_titlebar_style_rejects_unknown_value() {
    let (overrides, diagnostics) = parse_overrides(path(), "macos-titlebar-style = glass");

    assert_eq!(overrides.macos_titlebar_style, None);
    assert_eq!(diagnostics.len(), 1);
    assert!(diagnostics[0].message.contains("macos-titlebar-style"));
    assert!(diagnostics[0].message.contains("glass"));
}

#[test]
fn macos_non_native_fullscreen_parses_bool() {
    for (value, expected) in [("true", true), ("false", false)] {
        let (overrides, diagnostics) =
            parse_overrides(path(), &format!("macos-non-native-fullscreen = {value}"));

        assert_eq!(
            overrides.macos_non_native_fullscreen,
            Some(expected),
            "{value:?}"
        );
        assert!(diagnostics.is_empty(), "{value:?}: {diagnostics:?}");
    }
}

#[test]
fn macos_non_native_fullscreen_rejects_unknown_value() {
    let (overrides, diagnostics) = parse_overrides(path(), "macos-non-native-fullscreen = maybe");

    assert_eq!(overrides.macos_non_native_fullscreen, None);
    assert_eq!(diagnostics.len(), 1);
    assert!(
        diagnostics[0]
            .message
            .contains("macos-non-native-fullscreen")
    );
    assert!(diagnostics[0].message.contains("maybe"));
}

#[test]
fn macos_native_keys_are_supported_scalar_keys_for_import() {
    assert!(is_known_key("macos-option-as-alt"));
    assert!(is_known_key("macos-titlebar-style"));
    assert!(is_known_key("macos-non-native-fullscreen"));
}

#[test]
fn quick_terminal_hotkey_is_retained_verbatim() {
    let (overrides, diagnostics) = parse_overrides(path(), "quick-terminal-hotkey = cmd+grave");

    assert!(diagnostics.is_empty());
    assert_eq!(
        overrides.quick_terminal_hotkey.as_deref(),
        Some("cmd+grave")
    );
}

#[test]
fn quick_terminal_hotkey_none_disables_via_empty_sentinel() {
    // `none` (and empty) normalize to the empty-string sentinel so they
    // override the built-in default hotkey through the `.or()` merge.
    for input in [
        "quick-terminal-hotkey = none",
        "quick-terminal-hotkey = off",
        "quick-terminal-hotkey =",
    ] {
        let (overrides, diagnostics) = parse_overrides(path(), input);
        assert!(
            diagnostics.is_empty(),
            "unexpected diagnostics for {input:?}"
        );
        assert_eq!(
            overrides.quick_terminal_hotkey.as_deref(),
            Some(""),
            "{input:?} should disable via empty sentinel"
        );
    }
}

#[test]
fn quick_terminal_size_parses_percent_pixels_and_pair() {
    let (overrides, diagnostics) = parse_overrides(path(), "quick-terminal-size = 40%");
    assert!(diagnostics.is_empty());
    assert_eq!(
        overrides.quick_terminal_size,
        Some(QuickTerminalSize {
            primary: Some(QuickTerminalSizeDim::Percent(40.0)),
            secondary: None,
        })
    );

    let (overrides, diagnostics) = parse_overrides(path(), "quick-terminal-size = 400px");
    assert!(diagnostics.is_empty());
    assert_eq!(
        overrides.quick_terminal_size,
        Some(QuickTerminalSize {
            primary: Some(QuickTerminalSizeDim::Pixels(400)),
            secondary: None,
        })
    );

    let (overrides, diagnostics) = parse_overrides(path(), "quick-terminal-size = 40%,300px");
    assert!(diagnostics.is_empty());
    assert_eq!(
        overrides.quick_terminal_size,
        Some(QuickTerminalSize {
            primary: Some(QuickTerminalSizeDim::Percent(40.0)),
            secondary: Some(QuickTerminalSizeDim::Pixels(300)),
        })
    );
}

#[test]
fn quick_terminal_size_accepts_legacy_bare_fraction() {
    let (overrides, diagnostics) = parse_overrides(path(), "quick-terminal-size = 0.4");

    assert!(diagnostics.is_empty());
    assert_eq!(
        overrides.quick_terminal_size,
        Some(QuickTerminalSize {
            primary: Some(QuickTerminalSizeDim::Percent(40.0)),
            secondary: None,
        })
    );
}

#[test]
fn quick_terminal_size_rejects_invalid_values() {
    for value in ["-5%", "abc", "0%", "0px", "2.0", "-0.5", "tall"] {
        let (overrides, diagnostics) =
            parse_overrides(path(), &format!("quick-terminal-size = {value}"));

        assert_eq!(overrides.quick_terminal_size, None, "{value:?}");
        assert_eq!(diagnostics.len(), 1, "{value:?}: {diagnostics:?}");
        assert!(diagnostics[0].message.contains("quick-terminal-size"));
    }
}

#[test]
fn scratch_terminal_size_parses_cols_x_rows() {
    let (overrides, diagnostics) = parse_overrides(path(), "scratch-terminal-size = 120x40");

    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(
        overrides.scratch_terminal_size,
        Some(ScratchTerminalSize {
            cols: 120,
            rows: 40,
        })
    );
}

#[test]
fn scratch_terminal_size_rejects_invalid_values() {
    for value in ["abc", "100", "0x25", "100x0", "100x", "x25", "100xabc"] {
        let (overrides, diagnostics) =
            parse_overrides(path(), &format!("scratch-terminal-size = {value}"));

        assert_eq!(overrides.scratch_terminal_size, None, "{value:?}");
        assert_eq!(diagnostics.len(), 1, "{value:?}: {diagnostics:?}");
        assert!(diagnostics[0].message.contains("scratch-terminal-size"));
    }
}

#[test]
fn scratch_terminal_key_normalizes_disable_sentinels() {
    for disabled in ["", "none", "off", "false", "None", "OFF"] {
        let (overrides, diagnostics) =
            parse_overrides(path(), &format!("scratch-terminal-key = {disabled}"));
        assert!(diagnostics.is_empty(), "{disabled:?}: {diagnostics:?}");
        assert_eq!(overrides.scratch_terminal_key.as_deref(), Some(""));
    }

    let (overrides, diagnostics) = parse_overrides(path(), "scratch-terminal-key = cmd+shift+u");
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(
        overrides.scratch_terminal_key.as_deref(),
        Some("cmd+shift+u")
    );
}

#[test]
fn scratch_terminal_keys_are_supported_scalar_keys_for_import() {
    assert!(is_known_key("scratch-terminal-key"));
    assert!(is_known_key("scratch-terminal-size"));
}

#[test]
fn quick_terminal_autohide_parses_bool() {
    let (overrides, diagnostics) = parse_overrides(path(), "quick-terminal-autohide = false");

    assert_eq!(overrides.quick_terminal_autohide, Some(false));
    assert!(diagnostics.is_empty());
}

#[test]
fn quick_terminal_screen_parses_modes() {
    for (value, expected) in [
        ("main", QuickTerminalScreen::Main),
        ("mouse", QuickTerminalScreen::Mouse),
        ("macos-menu-bar", QuickTerminalScreen::MacosMenuBar),
    ] {
        let (overrides, diagnostics) =
            parse_overrides(path(), &format!("quick-terminal-screen = {value}"));
        assert_eq!(overrides.quick_terminal_screen, Some(expected), "{value:?}");
        assert!(diagnostics.is_empty(), "{value:?}: {diagnostics:?}");
    }
}

#[test]
fn quick_terminal_screen_rejects_unknown_value() {
    let (overrides, diagnostics) = parse_overrides(path(), "quick-terminal-screen = external");

    assert_eq!(overrides.quick_terminal_screen, None);
    assert_eq!(diagnostics.len(), 1);
    assert!(diagnostics[0].message.contains("quick-terminal-screen"));
    assert!(diagnostics[0].message.contains("external"));
}

#[test]
fn quick_terminal_screen_defaults_to_mouse_via_apply_to() {
    let resolved = ConfigOverrides::default().apply_to(crate::StartupConfig::default());
    assert_eq!(resolved.quick_terminal_screen, QuickTerminalScreen::Mouse);
}

#[test]
fn quick_terminal_position_parses_modes() {
    for (value, expected) in [
        ("top", QuickTerminalPosition::Top),
        ("bottom", QuickTerminalPosition::Bottom),
        ("left", QuickTerminalPosition::Left),
        ("right", QuickTerminalPosition::Right),
        ("center", QuickTerminalPosition::Center),
    ] {
        let (overrides, diagnostics) =
            parse_overrides(path(), &format!("quick-terminal-position = {value}"));
        assert_eq!(
            overrides.quick_terminal_position,
            Some(expected),
            "{value:?}"
        );
        assert!(diagnostics.is_empty(), "{value:?}: {diagnostics:?}");
    }
}

#[test]
fn quick_terminal_position_rejects_unknown_value() {
    let (overrides, diagnostics) = parse_overrides(path(), "quick-terminal-position = diagonal");

    assert_eq!(overrides.quick_terminal_position, None);
    assert_eq!(diagnostics.len(), 1);
    assert!(diagnostics[0].message.contains("quick-terminal-position"));
    assert!(diagnostics[0].message.contains("diagonal"));
}

#[test]
fn quick_terminal_position_defaults_to_top_via_apply_to() {
    let resolved = ConfigOverrides::default().apply_to(crate::StartupConfig::default());
    assert_eq!(resolved.quick_terminal_position, QuickTerminalPosition::Top);
}

#[test]
fn quick_terminal_keys_are_supported_scalar_keys_for_import() {
    assert!(is_known_key("quick-terminal-hotkey"));
    assert!(is_known_key("quick-terminal-size"));
    assert!(is_known_key("quick-terminal-autohide"));
    assert!(is_known_key("quick-terminal-screen"));
    assert!(is_known_key("quick-terminal-position"));
    assert!(is_known_key("quick-terminal-animation-duration"));
}

#[test]
fn quick_terminal_animation_duration_parses_non_negative_seconds() {
    let (overrides, diagnostics) =
        parse_overrides(path(), "quick-terminal-animation-duration = 0.5");

    assert_eq!(overrides.quick_terminal_animation_duration, Some(0.5));
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
}

#[test]
fn quick_terminal_animation_duration_accepts_zero_to_disable_animation() {
    let (overrides, diagnostics) = parse_overrides(path(), "quick-terminal-animation-duration = 0");

    assert_eq!(overrides.quick_terminal_animation_duration, Some(0.0));
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
}

#[test]
fn quick_terminal_animation_duration_rejects_negative_and_non_numeric() {
    for value in ["-0.1", "fast"] {
        let (overrides, diagnostics) = parse_overrides(
            path(),
            &format!("quick-terminal-animation-duration = {value}"),
        );

        assert_eq!(
            overrides.quick_terminal_animation_duration, None,
            "{value:?}"
        );
        assert_eq!(diagnostics.len(), 1, "{value:?}");
        assert!(
            diagnostics[0]
                .message
                .contains("quick-terminal-animation-duration")
        );
    }
}

#[test]
fn quick_terminal_animation_duration_defaults_via_apply_to() {
    let resolved = ConfigOverrides::default().apply_to(crate::StartupConfig::default());
    assert_eq!(
        resolved.quick_terminal_animation_duration,
        crate::DEFAULT_QUICK_TERMINAL_ANIMATION_DURATION
    );
}

// AC-15a: `sidebar-enabled`/`sidebar-width` parse; the default width (360)
// and preview line count (3) are applied when the keys are absent.
#[test]
fn sidebar_enabled_and_width_parse_and_default() {
    let (overrides, diagnostics) = parse_overrides(
        path(),
        "sidebar-enabled = true\nsidebar-width = 300\nsidebar-preview-lines = 4\nauto-approve = true",
    );

    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(overrides.sidebar_enabled, Some(true));
    assert_eq!(overrides.sidebar_width, Some(300.0));
    assert_eq!(overrides.sidebar_preview_lines, Some(4));
    assert_eq!(overrides.auto_approve, Some(true));

    // Absent width falls back to the default via `apply_to`.
    let resolved = ConfigOverrides::default().apply_to(crate::StartupConfig::default());
    assert!(resolved.auto_approve_trust);
    let (overrides, diagnostics) = parse_overrides(path(), "auto-approve-trust = false");
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert!(
        !overrides
            .apply_to(crate::StartupConfig::default())
            .auto_approve_trust
    );
    assert!(!resolved.sidebar_enabled);
    assert_eq!(resolved.sidebar_width, crate::DEFAULT_SIDEBAR_WIDTH);
    assert_eq!(resolved.sidebar_width, 360.0);
    assert_eq!(
        resolved.sidebar_preview_lines,
        crate::DEFAULT_SIDEBAR_PREVIEW_LINES
    );
    assert_eq!(resolved.sidebar_preview_lines, 5);
}

#[test]
fn tab_bar_position_parses_defaults_to_top_and_rejects_others() {
    use crate::TabBarPosition;
    let (overrides, diagnostics) = parse_overrides(path(), "tab-bar-position = sidebar");
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    let resolved = overrides.apply_to(crate::StartupConfig::default());
    assert_eq!(resolved.tab_bar_position, TabBarPosition::Sidebar);
    assert_eq!(
        crate::StartupConfig::default().tab_bar_position,
        TabBarPosition::Top
    );

    let (overrides, diagnostics) = parse_overrides(path(), "tab-bar-position = left");
    assert_eq!(overrides.tab_bar_position, None);
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert!(diagnostics[0].message.contains("tab-bar-position"));
}

#[test]
fn sidebar_width_rejects_invalid_and_out_of_range() {
    for value in ["-1", "wide", "100", "700"] {
        let (overrides, diagnostics) = parse_overrides(path(), &format!("sidebar-width = {value}"));

        assert_eq!(overrides.sidebar_width, None, "{value:?}");
        assert_eq!(diagnostics.len(), 1, "{value:?}: {diagnostics:?}");
        assert!(diagnostics[0].message.contains("sidebar-width"));
    }
}

#[test]
fn sidebar_width_accepts_boundary_values() {
    for value in ["200", "600"] {
        let (overrides, diagnostics) = parse_overrides(path(), &format!("sidebar-width = {value}"));

        assert!(diagnostics.is_empty(), "{value:?}: {diagnostics:?}");
        assert_eq!(
            overrides.sidebar_width,
            Some(value.parse().unwrap()),
            "{value:?}"
        );
    }
}

#[test]
fn sidebar_tab_height_parses_and_defaults() {
    let (overrides, diagnostics) = parse_overrides(path(), "sidebar-tab-height = 44");
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(overrides.sidebar_tab_height, Some(44.0));
    let resolved = overrides.apply_to(crate::StartupConfig::default());
    assert_eq!(resolved.sidebar_tab_height, 44.0);

    let resolved = ConfigOverrides::default().apply_to(crate::StartupConfig::default());
    assert_eq!(
        resolved.sidebar_tab_height,
        crate::DEFAULT_SIDEBAR_TAB_HEIGHT
    );
    assert_eq!(resolved.sidebar_tab_height, 30.0);
}

#[test]
fn sidebar_tab_height_rejects_invalid_and_out_of_range() {
    for value in ["-1", "tall", "10", "90", "NaN"] {
        let (overrides, diagnostics) =
            parse_overrides(path(), &format!("sidebar-tab-height = {value}"));

        assert_eq!(overrides.sidebar_tab_height, None, "{value:?}");
        assert_eq!(diagnostics.len(), 1, "{value:?}: {diagnostics:?}");
        assert!(diagnostics[0].message.contains("sidebar-tab-height"));
    }
}

#[test]
fn sidebar_tab_height_accepts_boundary_values() {
    for value in ["20", "80"] {
        let (overrides, diagnostics) =
            parse_overrides(path(), &format!("sidebar-tab-height = {value}"));

        assert!(diagnostics.is_empty(), "{value:?}: {diagnostics:?}");
        assert_eq!(
            overrides.sidebar_tab_height,
            Some(value.parse().unwrap()),
            "{value:?}"
        );
    }
}

#[test]
fn sidebar_font_size_rejects_invalid_and_out_of_range() {
    for value in ["-1", "big", "7", "21"] {
        let (overrides, diagnostics) =
            parse_overrides(path(), &format!("sidebar-font-size = {value}"));

        assert_eq!(overrides.sidebar_font_size, None, "{value:?}");
        assert_eq!(diagnostics.len(), 1, "{value:?}: {diagnostics:?}");
        assert!(diagnostics[0].message.contains("sidebar-font-size"));
    }
}

#[test]
fn sidebar_font_size_accepts_boundary_values() {
    for value in ["8", "20", "11.5"] {
        let (overrides, diagnostics) =
            parse_overrides(path(), &format!("sidebar-font-size = {value}"));

        assert!(diagnostics.is_empty(), "{value:?}: {diagnostics:?}");
        assert_eq!(
            overrides.sidebar_font_size,
            Some(value.parse().unwrap()),
            "{value:?}"
        );
    }
}

#[test]
fn sidebar_preview_lines_rejects_negative_non_numeric_and_too_large() {
    for value in ["-1", "many", "21"] {
        let (overrides, diagnostics) =
            parse_overrides(path(), &format!("sidebar-preview-lines = {value}"));

        assert_eq!(overrides.sidebar_preview_lines, None, "{value:?}");
        assert_eq!(diagnostics.len(), 1, "{value:?}: {diagnostics:?}");
        assert!(diagnostics[0].message.contains("sidebar-preview-lines"));
    }
}

// AC-15b: a valid chord is accepted verbatim through the same path as
// `quick-terminal-hotkey`; `none`/empty normalize to the disabled sentinel.
// Chord *semantics* are validated by the app-layer `parse_hotkey` at
// registration (noa-config cannot depend on noa-app), matching how
// `quick-terminal-hotkey` defers validation.
#[test]
fn sidebar_hotkey_is_retained_verbatim() {
    let (overrides, diagnostics) = parse_overrides(path(), "sidebar-hotkey = cmd+shift+s");

    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(overrides.sidebar_hotkey.as_deref(), Some("cmd+shift+s"));
}

#[test]
fn sidebar_hotkey_none_disables_via_empty_sentinel() {
    for input in [
        "sidebar-hotkey = none",
        "sidebar-hotkey = off",
        "sidebar-hotkey =",
    ] {
        let (overrides, diagnostics) = parse_overrides(path(), input);
        assert!(
            diagnostics.is_empty(),
            "unexpected diagnostics for {input:?}"
        );
        assert_eq!(
            overrides.sidebar_hotkey.as_deref(),
            Some(""),
            "{input:?} should disable via empty sentinel"
        );
    }
}

#[test]
fn sidebar_keys_are_supported_scalar_keys_for_import() {
    assert!(is_known_key("sidebar-enabled"));
    assert!(is_known_key("sidebar-width"));
    assert!(is_known_key("sidebar-tab-height"));
    assert!(is_known_key("sidebar-font-size"));
    assert!(is_known_key("sidebar-hotkey"));
    assert!(is_known_key("sidebar-preview-lines"));
    assert!(is_known_key("auto-approve"));
    assert!(is_known_key("confirm-quit"));
}

#[test]
fn bell_keys_parse_and_are_supported_scalar_keys_for_import() {
    let (overrides, diagnostics) = parse_overrides(
        path(),
        "visual-bell = true\n\
         audible-bell = true\n\
         audible-bell-when-unfocused = true\n\
         audible-bell-dock-bounce = true",
    );

    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(overrides.visual_bell, Some(true));
    assert_eq!(overrides.audible_bell, Some(true));
    assert_eq!(overrides.audible_bell_when_unfocused, Some(true));
    assert_eq!(overrides.audible_bell_dock_bounce, Some(true));
    for key in [
        "visual-bell",
        "audible-bell",
        "audible-bell-when-unfocused",
        "audible-bell-dock-bounce",
    ] {
        assert!(is_known_key(key), "{key}");
    }
}

#[test]
fn send_selection_send_enter_parses_and_is_supported_scalar_key_for_import() {
    let (overrides, diagnostics) = parse_overrides(path(), "send-selection-send-enter = true");

    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(overrides.send_selection_send_enter, Some(true));
    assert!(is_known_key("send-selection-send-enter"));
}

#[test]
fn ember_parses_and_is_supported_scalar_key_for_import() {
    let (overrides, diagnostics) = parse_overrides(path(), "ember = true");

    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(overrides.ember, Some(true));
    assert!(is_known_key("ember"));
}

#[test]
fn invalid_values_warn_and_fall_back() {
    let (overrides, diagnostics) = parse_overrides(path(), "font-size = not-a-number");

    assert_eq!(overrides.font_size, None);
    assert_eq!(diagnostics.len(), 1);
    let message = &diagnostics[0].message;
    assert!(message.contains("/tmp/noa-test-config"));
    assert!(message.contains("font-size"));
    assert!(message.contains("not-a-number"));
}

#[test]
fn theme_accepts_unquoted_and_quoted_names() {
    for source in ["theme = 3024 Day", "theme = \"3024 Day\""] {
        let (overrides, diagnostics) = parse_overrides(path(), source);

        assert!(diagnostics.is_empty());
        assert_eq!(
            overrides.theme,
            Some(ThemeSetting::Single("3024 Day".to_string()))
        );
    }
}

#[test]
fn theme_pair_syntax_parses_both_names() {
    let (overrides, diagnostics) = parse_overrides(path(), "theme = light:Foo,dark:Bar");

    assert_eq!(
        overrides.theme,
        Some(ThemeSetting::Pair(ThemeAppearancePair {
            light: "Foo".to_string(),
            dark: "Bar".to_string(),
        }))
    );
    assert!(diagnostics.is_empty());
}

#[test]
fn theme_pair_syntax_accepts_dark_before_light() {
    let (overrides, diagnostics) = parse_overrides(path(), "theme = dark:Bar,light:Foo");

    assert_eq!(
        overrides.theme,
        Some(ThemeSetting::Pair(ThemeAppearancePair {
            light: "Foo".to_string(),
            dark: "Bar".to_string(),
        }))
    );
    assert!(diagnostics.is_empty());
}

// B04 (2026-09 audit): a later `theme` directive replaces an earlier one
// outright, in both directions — a single name must not leave a stale pair
// behind (the app prefers the pair when both are set).
#[test]
fn later_single_theme_replaces_an_earlier_pair() {
    let (overrides, diagnostics) = parse_overrides(
        path(),
        "theme = light:LightA,dark:DarkB
theme = SingleC",
    );

    assert!(diagnostics.is_empty());
    assert_eq!(
        overrides.theme,
        Some(ThemeSetting::Single("SingleC".to_string()))
    );
}

#[test]
fn later_pair_theme_replaces_an_earlier_single() {
    let (overrides, diagnostics) = parse_overrides(
        path(),
        "theme = SingleC
theme = light:LightA,dark:DarkB",
    );

    assert!(diagnostics.is_empty());
    assert_eq!(
        overrides.theme,
        Some(ThemeSetting::Pair(ThemeAppearancePair {
            light: "LightA".to_string(),
            dark: "DarkB".to_string(),
        }))
    );
}

#[test]
fn theme_pair_syntax_warns_on_a_missing_side() {
    let (overrides, diagnostics) = parse_overrides(path(), "theme = light:Foo,light:Bar");

    assert_eq!(overrides.theme, None);
    assert_eq!(diagnostics.len(), 1);
    let message = &diagnostics[0].message;
    assert!(message.contains("light:"));
    assert!(message.contains("dark:"));
    assert!(!message.contains("unsupported key"));
    assert!(!message.contains("invalid value"));
}

#[test]
fn window_size_requires_pairs_and_clamps_lower_bounds() {
    let (width_only, width_only_diagnostics) = parse_overrides(path(), "window-width = 120");
    assert_eq!(width_only.cols, None);
    assert_eq!(width_only.rows, None);
    assert_eq!(width_only_diagnostics.len(), 1);

    let (height_only, height_only_diagnostics) = parse_overrides(path(), "window-height = 30");
    assert_eq!(height_only.cols, None);
    assert_eq!(height_only.rows, None);
    assert_eq!(height_only_diagnostics.len(), 1);

    let (clamped, diagnostics) = parse_overrides(path(), "window-width = 9\nwindow-height = 2");
    assert!(diagnostics.is_empty());
    assert_eq!(clamped.cols, Some(10));
    assert_eq!(clamped.rows, Some(4));
}

#[test]
fn invalid_window_value_flows_to_pair_missing_rule() {
    let (overrides, diagnostics) =
        parse_overrides(path(), "window-width = abc\nwindow-height = 30");
    let messages = diagnostic_messages(&diagnostics);

    assert_eq!(overrides.cols, None);
    assert_eq!(overrides.rows, None);
    assert!(messages.iter().any(|message| message.contains("abc")));
    assert!(
        messages
            .iter()
            .any(|message| message.contains("must be set together"))
    );
}

#[test]
fn parse_overrides_is_deterministic() {
    let source =
        "bogus-key = x\nfont-size = 15\nwindow-width = 120\nwindow-height = 30\ntheme = Foo";

    assert_eq!(
        parse_overrides(path(), source),
        parse_overrides(path(), source)
    );
}

#[test]
fn parser_module_stays_io_free_outside_includes() {
    // `includes.rs` is the deliberate exception: `config-file` recursively
    // reads other files by design, so it alone may touch `std::fs`/`dirs`.
    let source = [
        include_str!("../parser.rs"),
        include_str!("diagnostics.rs"),
        include_str!("directives.rs"),
        include_str!("overrides.rs"),
        include_str!("values.rs"),
    ]
    .join("\n");
    for forbidden in [
        ["std::", "fs"].concat(),
        ["std::", "env"].concat(),
        ["dirs", "::"].concat(),
    ] {
        assert!(!source.contains(&forbidden), "{forbidden}");
    }
}

#[test]
fn config_file_include_splices_directives_at_the_include_point() {
    let dir = unique_temp_dir("config-file-splice");
    fs::create_dir_all(&dir).unwrap();
    let main_path = dir.join("config");
    let included_path = dir.join("extra");
    fs::write(&included_path, "font-size = 22\ntheme = Included").unwrap();
    fs::write(
        &main_path,
        format!(
            "font-size = 11\nconfig-file = {}\nfont-size = 33",
            included_path.display()
        ),
    )
    .unwrap();

    let source = fs::read_to_string(&main_path).unwrap();
    let (overrides, diagnostics) = parse_overrides(&main_path, &source);

    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    // Last-wins, in the spliced order: 11, then the included file's 22,
    // then the trailing 33 — so 33 wins.
    assert_eq!(overrides.font_size, Some(33.0));
    assert_eq!(
        overrides.theme,
        Some(ThemeSetting::Single("Included".to_string()))
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn config_file_include_resolves_relative_paths_against_the_including_file() {
    let dir = unique_temp_dir("config-file-relative");
    let sub_dir = dir.join("sub");
    fs::create_dir_all(&sub_dir).unwrap();
    let main_path = dir.join("config");
    fs::write(sub_dir.join("extra"), "font-size = 44").unwrap();
    fs::write(&main_path, "config-file = sub/extra").unwrap();

    let source = fs::read_to_string(&main_path).unwrap();
    let (overrides, diagnostics) = parse_overrides(&main_path, &source);

    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(overrides.font_size, Some(44.0));
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn config_file_include_missing_required_file_warns() {
    let dir = unique_temp_dir("config-file-missing");
    fs::create_dir_all(&dir).unwrap();
    let main_path = dir.join("config");
    fs::write(&main_path, "config-file = does-not-exist").unwrap();

    let source = fs::read_to_string(&main_path).unwrap();
    let (overrides, diagnostics) = parse_overrides(&main_path, &source);

    assert_eq!(overrides.font_size, None);
    assert_eq!(diagnostics.len(), 1);
    assert!(diagnostics[0].message.contains("config-file"));
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn config_file_include_optional_prefix_silences_a_missing_file() {
    let dir = unique_temp_dir("config-file-optional");
    fs::create_dir_all(&dir).unwrap();
    let main_path = dir.join("config");
    fs::write(&main_path, "config-file = ?does-not-exist\nfont-size = 12").unwrap();

    let source = fs::read_to_string(&main_path).unwrap();
    let (overrides, diagnostics) = parse_overrides(&main_path, &source);

    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(overrides.font_size, Some(12.0));
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn config_file_include_detects_a_direct_cycle() {
    let dir = unique_temp_dir("config-file-cycle");
    fs::create_dir_all(&dir).unwrap();
    let a_path = dir.join("a");
    let b_path = dir.join("b");
    fs::write(&a_path, format!("config-file = {}", b_path.display())).unwrap();
    fs::write(
        &b_path,
        format!("config-file = {}\nfont-size = 9", a_path.display()),
    )
    .unwrap();

    let source = fs::read_to_string(&a_path).unwrap();
    let (overrides, diagnostics) = parse_overrides(&a_path, &source);

    assert_eq!(overrides.font_size, Some(9.0));
    assert_eq!(diagnostics.len(), 1);
    assert!(diagnostics[0].message.contains("cycle"));
    fs::remove_dir_all(&dir).unwrap();
}

/// Cycle detection keys on the canonical path, so the including file is
/// caught however an include spells it: `./`, a `..` detour or a symlink.
#[cfg(unix)]
#[test]
fn config_file_include_detects_cycles_through_other_spellings() {
    let dir = unique_temp_dir("config-file-cycle-spelling");
    let sub_dir = dir.join("sub");
    fs::create_dir_all(&sub_dir).unwrap();
    let main_path = dir.join("config");
    std::os::unix::fs::symlink(&main_path, dir.join("alias")).unwrap();
    fs::write(
        sub_dir.join("child"),
        "config-file = ../config\nfont-size = 7",
    )
    .unwrap();
    fs::write(
        &main_path,
        "config-file = ./config\nconfig-file = alias\nconfig-file = sub/../config\n\
         config-file = sub/child\nfont-size = 5",
    )
    .unwrap();

    let source = fs::read_to_string(&main_path).unwrap();
    let (overrides, diagnostics) = parse_overrides(&main_path, &source);

    assert_eq!(overrides.font_size, Some(5.0));
    let messages: Vec<_> = diagnostics.iter().map(|d| d.message.as_str()).collect();
    assert_eq!(messages.len(), 4, "{messages:?}");
    assert!(messages.iter().all(|m| m.contains("cycle")), "{messages:?}");
    fs::remove_dir_all(&dir).unwrap();
}

/// A top-level path with no file behind it (the source came from elsewhere)
/// still keys the cycle check, by its own spelling.
#[test]
fn config_file_include_detects_a_cycle_back_to_an_unreadable_top_level_path() {
    let dir = unique_temp_dir("config-file-cycle-absent");
    fs::create_dir_all(&dir).unwrap();
    let main_path = dir.join("not-on-disk");

    let (overrides, diagnostics) =
        parse_overrides(&main_path, "config-file = not-on-disk\nfont-size = 6");

    assert_eq!(overrides.font_size, Some(6.0));
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert!(diagnostics[0].message.contains("cycle"));
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn config_file_include_caps_total_included_files() {
    // Regression (Critical DoS): the visited set only blocks a file from
    // including one of its own ancestors, so a broad fan-out (or DAG) of
    // includes re-expands work unbounded — the config-include "billion laughs".
    // A monotonic total-includes cap must refuse work past the limit so parsing
    // terminates instead of hanging the terminal at launch/reload.
    let dir = unique_temp_dir("config-file-fanout");
    fs::create_dir_all(&dir).unwrap();
    let n = 300; // exceeds MAX_INCLUDED_FILES (256)
    let mut main = String::new();
    for i in 0..n {
        let child = dir.join(format!("child-{i}"));
        fs::write(&child, "").unwrap();
        main.push_str(&format!("config-file = {}\n", child.display()));
    }
    let main_path = dir.join("config");
    fs::write(&main_path, &main).unwrap();

    let source = fs::read_to_string(&main_path).unwrap();
    let (_overrides, diagnostics) = parse_overrides(&main_path, &source);

    // Includes past the cap are refused with a diagnostic rather than expanded.
    assert!(
        diagnostics
            .iter()
            .any(|d| d.message.contains("maximum number of included files")),
        "expected a total-includes cap diagnostic, got {diagnostics:?}"
    );
    fs::remove_dir_all(&dir).unwrap();
}

fn unique_temp_dir(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "noa-config-parser-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

#[test]
fn included_file_paths_lists_transitive_and_missing_optional_includes() {
    let dir = unique_temp_dir("config-file-paths");
    fs::create_dir_all(&dir).unwrap();
    let main_path = dir.join("config");
    let child = dir.join("child");
    let grandchild = dir.join("grandchild");
    fs::write(&grandchild, "font-size = 9").unwrap();
    fs::write(&child, "config-file = grandchild").unwrap();
    fs::write(&main_path, "config-file = child\nconfig-file = ?absent").unwrap();

    let paths = crate::config_include_paths(&main_path);

    assert_eq!(
        paths,
        vec![child.clone(), grandchild.clone(), dir.join("absent")]
    );
    fs::remove_dir_all(&dir).unwrap();
}

/// AC-01 acceptance (expected values from the AC text): range 0..=86400,
/// default 0, invalid / out-of-range values get the same diagnostic class as
/// `cursor-stop-blinking-after`.
#[test]
fn acceptance_ac01_ember_idle_after_range_default_and_diagnostic_class() {
    assert_eq!(crate::StartupConfig::default().ember_idle_after_secs, 0);
    assert_eq!(
        ConfigOverrides::default()
            .apply_to(crate::StartupConfig::default())
            .ember_idle_after_secs,
        0
    );
    for (value, expected) in [("0", 0u64), ("1", 1), ("86400", 86_400)] {
        let (overrides, diagnostics) =
            parse_overrides(path(), &format!("ember-idle-after = {value}"));
        assert!(diagnostics.is_empty(), "{value:?}: {diagnostics:?}");
        assert_eq!(overrides.ember_idle_after_secs, Some(expected), "{value:?}");
    }

    let cursor_class = |value: &str| {
        let (_, diagnostics) =
            parse_overrides(path(), &format!("cursor-stop-blinking-after = {value}"));
        assert_eq!(diagnostics.len(), 1, "{value:?}: {diagnostics:?}");
        diagnostics[0]
            .message
            .replace("cursor-stop-blinking-after", "ember-idle-after")
    };
    let max = u64::MAX.to_string();
    for value in ["86401", "-1", "abc", max.as_str()] {
        let (overrides, diagnostics) =
            parse_overrides(path(), &format!("ember-idle-after = {value}"));
        assert_eq!(overrides.ember_idle_after_secs, None, "{value:?}");
        assert_eq!(diagnostics.len(), 1, "{value:?}: {diagnostics:?}");
        assert_eq!(
            overrides
                .apply_to(crate::StartupConfig::default())
                .ember_idle_after_secs,
            0,
            "{value:?}"
        );
        // Same class: identical wording to cursor-stop-blinking-after's invalid
        // diagnostic for a value that key rejects ("abc"), modulo key and value.
        let expected = cursor_class("abc").replace("abc", value);
        assert_eq!(diagnostics[0].message, expected, "{value:?}");
    }
}

#[test]
fn abnormal_command_exit_runtime_parses_milliseconds() {
    let (overrides, diagnostics) = parse_overrides(path(), "abnormal-command-exit-runtime = 500");
    assert_eq!(overrides.abnormal_command_exit_runtime_ms, Some(500));
    assert!(diagnostics.is_empty(), "{diagnostics:?}");

    let (overrides, diagnostics) = parse_overrides(path(), "abnormal-command-exit-runtime = -1");
    assert_eq!(overrides.abnormal_command_exit_runtime_ms, None);
    assert_eq!(diagnostics.len(), 1);
}

fn palette_entry(title: &str, description: &str, action: &str) -> CommandPaletteEntryConfig {
    CommandPaletteEntryConfig::Entry {
        title: title.to_string(),
        description: description.to_string(),
        action: action.to_string(),
    }
}

/// The examples from Ghostty 1.4.0's `command-palette-entry` docs.
#[test]
fn command_palette_entry_parses_ghostty_fields() {
    let (overrides, diagnostics) = parse_overrides(
        path(),
        "command-palette-entry = title:Reset Font Style, action:csi:0m\n\
         command-palette-entry = title:Focus Split: Right,description:\"Focus the split to the right, if it exists.\",action:goto_split:right\n\
         command-palette-entry = title:\"Ghostty\",description:\"Add a little Ghostty to your terminal.\",action:\"text:\\xf0\\x9f\\x91\\xbb\"",
    );

    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(
        overrides.command_palette_entries,
        vec![
            palette_entry("Reset Font Style", "", "csi:0m"),
            palette_entry(
                "Focus Split: Right",
                "Focus the split to the right, if it exists.",
                "goto_split:right"
            ),
            palette_entry(
                "Ghostty",
                "Add a little Ghostty to your terminal.",
                "text:\u{1f47b}"
            ),
        ]
    );
}

/// The `spawn:` examples in docs/CONFIGURATION.md: a quoted action keeps its
/// commas, and `\"` inside the quotes is a literal quote.
#[test]
fn command_palette_entry_keeps_a_quoted_spawn_command_line() {
    let (overrides, diagnostics) = parse_overrides(
        path(),
        "command-palette-entry = title:\"Agent Dashboard\",action:\"spawn:~/bin/agent-dashboard --ports=8080,8081\"\n\
         command-palette-entry = title:Say,action:\"spawn:say \\\"a, b\\\"\"",
    );

    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(
        overrides.command_palette_entries,
        vec![
            palette_entry(
                "Agent Dashboard",
                "",
                "spawn:~/bin/agent-dashboard --ports=8080,8081"
            ),
            palette_entry("Say", "", "spawn:say \"a, b\""),
        ]
    );
}

#[test]
fn command_palette_entry_clear_and_empty_keep_their_order() {
    let (overrides, diagnostics) = parse_overrides(
        path(),
        "command-palette-entry = clear\n\
         command-palette-entry = title:New Tab,action:new_tab\n\
         command-palette-entry =\n\
         command-palette-entry = \"\"",
    );

    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(
        overrides.command_palette_entries,
        vec![
            CommandPaletteEntryConfig::Clear,
            palette_entry("New Tab", "", "new_tab"),
            CommandPaletteEntryConfig::Reset,
            CommandPaletteEntryConfig::Reset,
        ]
    );
}

#[test]
fn command_palette_entry_rejects_what_ghostty_rejects() {
    for value in [
        "action:new_tab",
        "title:New Tab",
        "title:New Tab,action:new_tab,icon:tab",
        "title New Tab,action:new_tab",
        "title:\"New Tab,action:new_tab",
        "title:\"bad \\q escape\",action:new_tab",
        "title:\"open \\u{41\",action:new_tab",
        "title:\"signed \\u{+41}\",action:new_tab",
        "title:\"signed \\x+f\",action:new_tab",
    ] {
        let (overrides, diagnostics) =
            parse_overrides(path(), &format!("command-palette-entry = {value}"));

        assert!(overrides.command_palette_entries.is_empty(), "{value}");
        assert_eq!(diagnostics.len(), 1, "{value}: {diagnostics:?}");
    }
}

/// What `+show-config` prints for an entry parses back to the same entry.
#[test]
fn command_palette_entry_config_value_reads_back() {
    let entry = palette_entry("Say \"hi\", then\0 \\ wave\n", "tab\there", "new_tab");
    let (overrides, diagnostics) = parse_overrides(
        path(),
        &format!("command-palette-entry = {}", entry.config_value()),
    );

    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(overrides.command_palette_entries, vec![entry]);
}

// Ghostty's launch keys: what a pane runs, where, and with which env.
#[test]
fn launch_keys_parse_into_launch_overrides() {
    use crate::{EnvEdit, LaunchCommand, ShellIntegrationSetting, WorkingDirectory};

    let (overrides, diagnostics) = parse_overrides(
        path(),
        "command = /opt/homebrew/bin/fish\n\
         initial-command = tmux new -A -s main\n\
         working-directory = ~/code\n\
         window-inherit-working-directory = false\n\
         env = EDITOR=nvim\n\
         env = \"GREETING=hello world\"\n\
         env = EDITOR=\n\
         term = xterm-ghostty\n\
         shell-integration = none\n",
    );

    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    let launch = overrides.launch;
    assert_eq!(
        launch.command,
        Some(LaunchCommand::Shell("/opt/homebrew/bin/fish".into()))
    );
    assert_eq!(
        launch.initial_command,
        Some(LaunchCommand::ShellLine("tmux new -A -s main".into()))
    );
    assert_eq!(
        launch.working_directory,
        Some(WorkingDirectory::Path("~/code".into()))
    );
    assert_eq!(launch.window_inherit_working_directory, Some(false));
    assert_eq!(
        launch.env,
        vec![
            EnvEdit::Set {
                key: "EDITOR".into(),
                value: "nvim".into()
            },
            EnvEdit::Set {
                key: "GREETING".into(),
                value: "hello world".into()
            },
            EnvEdit::Remove {
                key: "EDITOR".into()
            },
        ]
    );
    assert_eq!(launch.term.as_deref(), Some("xterm-ghostty"));
    assert_eq!(
        launch.shell_integration,
        Some(ShellIntegrationSetting::None)
    );
}

#[test]
fn launch_keys_diagnose_invalid_values_and_keep_the_previous_one() {
    let (overrides, diagnostics) = parse_overrides(
        path(),
        "command = zsh\n\
         command = direct:\n\
         working-directory = relative/dir\n\
         env = NOT A VAR\n\
         term = xterm 256\n\
         shell-integration = elvish\n\
         window-inherit-working-directory = maybe\n",
    );

    assert_eq!(diagnostics.len(), 6, "{diagnostics:?}");
    for key in [
        "`command`",
        "`working-directory`",
        "`env`",
        "`term`",
        "`shell-integration`",
        "`window-inherit-working-directory`",
    ] {
        assert!(
            diagnostics.iter().any(|d| d.message.contains(key)),
            "{key}: {diagnostics:?}"
        );
    }
    assert_eq!(
        overrides.launch.command,
        Some(crate::LaunchCommand::Shell("zsh".into()))
    );
    assert_eq!(overrides.launch.working_directory, None);
    assert!(overrides.launch.env.is_empty());
}

#[test]
fn empty_env_clears_earlier_layers_too() {
    let (lower, _) = parse_overrides(path(), "env = A=1\nenv = B=2\n");
    let (higher, diagnostics) = parse_overrides(path(), "env =\nenv = C=3\n");
    assert!(diagnostics.is_empty(), "{diagnostics:?}");

    let config = lower
        .merge(higher)
        .apply_to(crate::StartupConfig::default());
    assert_eq!(
        config.launch.resolved_env(),
        vec![("C".to_string(), "3".to_string())]
    );
}

#[test]
fn launch_keys_are_kept_by_the_ghostty_import() {
    for key in [
        "command",
        "initial-command",
        "working-directory",
        "window-inherit-working-directory",
        "term",
        "shell-integration",
    ] {
        assert!(is_known_key(key), "{key}");
    }
    let (output, stats) = crate::build_import_output(&[
        "command = fish\nenv = EDITOR=nvim\nworking-directory = home\n".to_string(),
    ]);
    assert_eq!(stats.commented_out, 0, "{output}");
    assert!(output.contains("env = EDITOR=nvim"), "{output}");
}

#[test]
fn selection_word_chars_keeps_the_value_as_written() {
    let (overrides, diagnostics) = parse_overrides(path(), "selection-word-chars = \" \t/;:=\"\n");
    // A literal tab is a control character: refused.
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(overrides.selection_word_chars, None);

    let (overrides, diagnostics) = parse_overrides(path(), "selection-word-chars = \" /;:=\"\n");
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(overrides.selection_word_chars.as_deref(), Some(" /;:="));
    assert!(is_known_key("selection-word-chars"));
}

// An `env` value may be a secret: a diagnostic names the variable only.
#[test]
fn invalid_env_diagnostics_never_print_the_value() {
    let (_, diagnostics) = parse_overrides(path(), "env = API-TOKEN=hunter2\nenv = hunter3\n");
    assert_eq!(diagnostics.len(), 2, "{diagnostics:?}");
    assert!(diagnostics[0].message.contains("API-TOKEN=<redacted>"));
    for diagnostic in &diagnostics {
        assert!(!diagnostic.message.contains("hunter"), "{diagnostic:?}");
    }
}

// R-3: an empty value resets a list key to its default (Ghostty: "for
// list-type keys it clears the accumulated list"), with no diagnostic.
#[test]
fn empty_value_resets_list_keys() {
    let (overrides, diagnostics) = parse_overrides(
        path(),
        "keybind = clear\nkeybind = cmd+t=new_tab\nkeybind =\n\
         palette = 1=#ff0000\npalette =\n\
         font-feature = -calt\nfont-feature =\n\
         font-variation = wght=500\nfont-variation =\n",
    );
    assert_eq!(diagnostics, vec![]);
    assert!(overrides.keybinds.is_empty());
    assert!(overrides.palette.is_empty());
    assert!(overrides.font.features.is_empty());
    assert!(overrides.font.variations.is_empty());
}

// R-3 / R-8: an empty value resets `theme` and the launch keys too, rather
// than leaving the earlier value in place.
#[test]
fn empty_value_resets_theme_and_launch_keys() {
    let (overrides, diagnostics) = parse_overrides(
        path(),
        "theme = Dracula\ntheme =\ncommand = tmux\ncommand =\n\
         initial-command = htop\ninitial-command =\nworking-directory = home\n\
         working-directory =\nterm = xterm\nterm =\nshell-integration = none\n\
         shell-integration =\nselection-word-chars = abc\nselection-word-chars =\n\
         window-inherit-working-directory = false\nwindow-inherit-working-directory =\n",
    );
    assert_eq!(diagnostics, vec![]);
    assert_eq!(overrides.theme, None);
    assert_eq!(overrides.launch.command, None);
    assert_eq!(overrides.launch.initial_command, None);
    assert_eq!(overrides.launch.working_directory, None);
    assert_eq!(overrides.launch.term, None);
    assert_eq!(overrides.launch.shell_integration, None);
    assert_eq!(overrides.launch.window_inherit_working_directory, None);
    assert_eq!(overrides.selection_word_chars, None);
}

// Ghostty takes `font-feature` as a comma-separated HarfBuzz feature list.
#[test]
fn font_feature_takes_a_harfbuzz_style_list() {
    let (overrides, diagnostics) = parse_overrides(
        path(),
        "font-feature = -calt, +liga, dlig=1, ss01=0, zero on, onum off\n",
    );
    assert_eq!(diagnostics, vec![]);
    let got: Vec<(&[u8], bool)> = overrides
        .font
        .features
        .iter()
        .map(|f| (&f.tag[..], f.enabled))
        .collect();
    assert_eq!(
        got,
        vec![
            (&b"calt"[..], false),
            (&b"liga"[..], true),
            (&b"dlig"[..], true),
            (&b"ss01"[..], false),
            (&b"zero"[..], true),
            (&b"onum"[..], false),
        ]
    );
}

// Ghostty config colours: `#RGB` doubles each digit, and X11 names work.
#[test]
fn colors_take_short_hex_and_x11_names() {
    let (overrides, diagnostics) = parse_overrides(
        path(),
        "background = black\nforeground = #fff\ncursor-color = DarkSlateGray\npalette = 1=red\npalette = 2 = #123\n",
    );
    assert_eq!(diagnostics, vec![]);
    assert_eq!(overrides.background, Some(Rgb::new(0, 0, 0)));
    assert_eq!(overrides.foreground, Some(Rgb::new(0xff, 0xff, 0xff)));
    assert_eq!(
        overrides.cursor_color,
        Some(TerminalColor::Rgb(Rgb::new(47, 79, 79)))
    );
    assert_eq!(overrides.palette[0].color, Rgb::new(255, 0, 0));
    assert_eq!(overrides.palette[1].color, Rgb::new(0x11, 0x22, 0x33));
}

// Whitespace after `light:` / `dark:` and around a variation's `=` is not
// part of the value.
#[test]
fn theme_pair_and_variation_ignore_spaces_around_separators() {
    let (overrides, diagnostics) = parse_overrides(
        path(),
        "theme = light: Alpha, dark: Beta\nfont-variation = wght = 700\n",
    );
    assert_eq!(diagnostics, vec![]);
    match overrides.theme {
        Some(ThemeSetting::Pair(pair)) => {
            assert_eq!(pair.light, "Alpha");
            assert_eq!(pair.dark, "Beta");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(overrides.font.variations[0].value, 700.0);
}

// Ghostty: quote a `config-file` path whose name starts with `?` to include
// it as a required file; unquoted, the `?` marks the include optional.
#[test]
fn quoted_question_mark_path_is_a_required_literal_include() {
    let dir = unique_temp_dir("config-file-quoted-question");
    fs::create_dir_all(&dir).unwrap();
    let main_path = dir.join("config");
    fs::write(dir.join("?odd"), "font-size = 21").unwrap();
    fs::write(&main_path, "config-file = \"?odd\"").unwrap();
    let (overrides, diagnostics) = crate::load_overrides_from_path(&main_path).unwrap();
    assert_eq!(diagnostics, vec![]);
    assert_eq!(overrides.font_size, Some(21.0));

    fs::remove_file(dir.join("?odd")).unwrap();
    let (_, diagnostics) = crate::load_overrides_from_path(&main_path).unwrap();
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert!(diagnostics[0].message.contains("could not be read"));

    // Unquoted, `?odd` is the optional include of `odd`.
    fs::write(&main_path, "config-file = ?odd").unwrap();
    let (_, diagnostics) = crate::load_overrides_from_path(&main_path).unwrap();
    assert_eq!(diagnostics, vec![]);
    fs::remove_dir_all(&dir).unwrap();
}

/// Whether `--import-ghostty-config` keeps `key` (every key in
/// `crate::keys::KEYS` but `config-file`).
fn is_known_key(key: &str) -> bool {
    key != "config-file" && crate::keys::lookup(key).is_some()
}

/// R-3: an empty value resets a key without a diagnostic. These four keys
/// used to read the empty value as the literal `""` and report it invalid.
#[test]
fn empty_value_resets_keyword_keys_without_a_diagnostic() {
    let (overrides, diagnostics) = parse_overrides(
        Path::new("/tmp/noa-empty-keyword"),
        "copy-on-select = both\ncopy-on-select =\n\
         right-click-action = paste\nright-click-action =\n\
         middle-click-action = ignore\nmiddle-click-action =\n\
         mouse-shift-capture = always\nmouse-shift-capture =\n",
    );
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(overrides.copy_on_select, None);
    assert_eq!(overrides.right_click_action, None);
    assert_eq!(overrides.middle_click_action, None);
    assert_eq!(overrides.mouse_shift_capture, None);
}

/// `file-link-editor` resets like every other key: an empty value (R-3) or
/// an invalid one (⚠B, "using default") after a valid one resolves to the
/// default. It used to keep the earlier value in both cases.
#[test]
fn file_link_editor_resets_on_an_empty_or_invalid_later_line() {
    for (later, diagnostics_expected) in [("", 0), ("sh -c bad", 1)] {
        let (overrides, diagnostics) = parse_overrides(
            Path::new("/tmp/noa-file-link-editor"),
            &format!("file-link-editor = code\nfile-link-editor = {later}\n"),
        );
        assert_eq!(diagnostics.len(), diagnostics_expected, "{later:?}");
        assert_eq!(overrides.file_link_editor, None, "{later:?}");
    }
}
