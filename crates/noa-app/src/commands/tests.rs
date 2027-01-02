use super::{
    AppCommand, CopyModeAction, FloatAction, FontSizeAction, KeyBinding, KeybindEngine,
    KeybindParseError, SearchAction, TerminalAction, ViewportScroll,
};
use crate::split_tree::Direction;
use noa_grid::CopyDirection;
use winit::keyboard::{Key, ModifiersState, NamedKey};

#[test]
fn stable_menu_ids_map_to_commands() {
    for command in [
        AppCommand::About,
        AppCommand::Preferences,
        AppCommand::Copy,
        AppCommand::Paste,
        AppCommand::SendSelectionToPane,
        AppCommand::ExportScrollback,
        AppCommand::PipeScrollbackToPager,
        AppCommand::Terminal(TerminalAction::Clear),
        AppCommand::Terminal(TerminalAction::ClearScrollback),
        AppCommand::Terminal(TerminalAction::SelectAll),
        AppCommand::FontSize(FontSizeAction::Increase),
        AppCommand::FontSize(FontSizeAction::Decrease),
        AppCommand::FontSize(FontSizeAction::Reset),
        AppCommand::Search(SearchAction::Find),
        AppCommand::Search(SearchAction::FindNext),
        AppCommand::Search(SearchAction::FindPrevious),
        AppCommand::Search(SearchAction::Clear),
        AppCommand::ScrollViewport(ViewportScroll::LineUp),
        AppCommand::ScrollViewport(ViewportScroll::LineDown),
        AppCommand::ScrollViewport(ViewportScroll::PageUp),
        AppCommand::ScrollViewport(ViewportScroll::PageDown),
        AppCommand::ScrollViewport(ViewportScroll::Top),
        AppCommand::ScrollViewport(ViewportScroll::Bottom),
        AppCommand::ScrollViewport(ViewportScroll::PrevPrompt),
        AppCommand::ScrollViewport(ViewportScroll::NextPrompt),
        AppCommand::NewTab,
        AppCommand::NewWindow,
        AppCommand::NewSplitLeft,
        AppCommand::NewSplitRight,
        AppCommand::NewSplitUp,
        AppCommand::NewSplitDown,
        AppCommand::FocusDirection(Direction::Left),
        AppCommand::FocusDirection(Direction::Right),
        AppCommand::FocusDirection(Direction::Up),
        AppCommand::FocusDirection(Direction::Down),
        AppCommand::ResizeSplit(Direction::Left),
        AppCommand::ResizeSplit(Direction::Right),
        AppCommand::ResizeSplit(Direction::Up),
        AppCommand::ResizeSplit(Direction::Down),
        AppCommand::EqualizeSplits,
        AppCommand::ToggleSplitZoom,
        AppCommand::ToggleTabOverview,
        AppCommand::ToggleFullscreen,
        AppCommand::CloseTab,
        AppCommand::NextTab,
        AppCommand::PrevTab,
        AppCommand::CloseWindow,
        AppCommand::Quit,
    ] {
        assert_eq!(AppCommand::from_menu_id(command.menu_id()), Some(command));
    }

    assert_eq!(
        AppCommand::from_menu_id(AppCommand::LEGACY_TOGGLE_TAB_OVERVIEW_MENU_ID),
        Some(AppCommand::ToggleTabOverview)
    );
    assert_eq!(AppCommand::from_menu_id("noa.app.unknown"), None);
}

// Asserts the macOS (Command-based) default chords.
#[cfg(target_os = "macos")]
#[test]
fn cmd_characters_map_only_supported_shortcuts() {
    assert_eq!(AppCommand::from_cmd_character("q"), Some(AppCommand::Quit));
    assert_eq!(AppCommand::from_cmd_character("Q"), Some(AppCommand::Quit));
    assert_eq!(
        AppCommand::from_cmd_character("w"),
        Some(AppCommand::CloseTab)
    );
    assert_eq!(
        AppCommand::from_cmd_character("t"),
        Some(AppCommand::NewTab)
    );
    assert_eq!(
        AppCommand::from_cmd_character("d"),
        Some(AppCommand::NewSplitRight)
    );
    assert_eq!(
        AppCommand::from_key(
            &Key::Character("D".into()),
            ModifiersState::SUPER | ModifiersState::SHIFT
        ),
        Some(AppCommand::NewSplitDown)
    );
    assert_eq!(
        AppCommand::from_cmd_character("1"),
        Some(AppCommand::SelectTab(1))
    );
    assert_eq!(
        AppCommand::from_cmd_character("9"),
        Some(AppCommand::SelectTab(9))
    );
    assert_eq!(AppCommand::from_cmd_character("c"), Some(AppCommand::Copy));
    assert_eq!(AppCommand::from_cmd_character("V"), Some(AppCommand::Paste));
    assert_eq!(
        AppCommand::from_key(
            &Key::Character("m".into()),
            ModifiersState::SUPER | ModifiersState::SHIFT
        ),
        Some(AppCommand::SendSelectionToPane)
    );
    assert_eq!(
        AppCommand::from_cmd_character("k"),
        Some(AppCommand::Terminal(TerminalAction::Clear))
    );
    assert_eq!(
        AppCommand::from_cmd_character("A"),
        Some(AppCommand::Terminal(TerminalAction::SelectAll))
    );
    assert_eq!(
        AppCommand::from_cmd_character("="),
        Some(AppCommand::FontSize(FontSizeAction::Increase))
    );
    assert_eq!(
        AppCommand::from_cmd_character("-"),
        Some(AppCommand::FontSize(FontSizeAction::Decrease))
    );
    assert_eq!(
        AppCommand::from_cmd_character("0"),
        Some(AppCommand::FontSize(FontSizeAction::Reset))
    );
    assert_eq!(
        AppCommand::from_cmd_character("f"),
        Some(AppCommand::Search(SearchAction::Find))
    );
    assert_eq!(
        AppCommand::from_cmd_character("g"),
        Some(AppCommand::Search(SearchAction::FindNext))
    );
    assert_eq!(
        AppCommand::from_key(
            &Key::Character("+".into()),
            ModifiersState::SUPER | ModifiersState::SHIFT
        ),
        Some(AppCommand::FontSize(FontSizeAction::Increase))
    );
    // Quick Terminal uses the system-wide `quick-terminal-hotkey` by default.
    // Keeping Cmd+grave out of the in-app defaults prevents one physical key
    // press from toggling twice when the app is already focused.
    assert_eq!(AppCommand::from_cmd_character("`"), None);
    assert_eq!(AppCommand::from_cmd_character(","), None);
}

// Asserts the macOS (Command-based) default chords.
#[cfg(target_os = "macos")]
#[test]
fn find_action_is_addressable_and_bound_to_cmd_f() {
    let command = AppCommand::Search(SearchAction::Find);

    assert_eq!(AppCommand::from_menu_id(command.menu_id()), Some(command));
    assert_eq!(
        AppCommand::from_action_name(&command.action_name()),
        Some(command)
    );
    assert_eq!(
        AppCommand::from_key(&Key::Character("f".into()), ModifiersState::SUPER),
        Some(command)
    );
    // cmd+shift+f is deliberately unbound (reserved, e.g. for a future
    // "find and replace" or case-sensitive toggle).
    assert_eq!(
        AppCommand::from_key(
            &Key::Character("F".into()),
            ModifiersState::SUPER | ModifiersState::SHIFT
        ),
        None
    );
}

#[test]
fn shift_arrows_map_to_directional_copy_mode_gestures() {
    assert_eq!(
        AppCommand::from_key(&Key::Named(NamedKey::ArrowLeft), ModifiersState::SHIFT),
        Some(AppCommand::CopyMode(CopyModeAction::Extend(
            CopyDirection::Left
        )))
    );
    assert_eq!(
        AppCommand::from_key(&Key::Named(NamedKey::ArrowRight), ModifiersState::SHIFT),
        Some(AppCommand::CopyMode(CopyModeAction::Extend(
            CopyDirection::Right
        )))
    );
    assert_eq!(
        AppCommand::from_key(&Key::Named(NamedKey::ArrowUp), ModifiersState::SHIFT),
        Some(AppCommand::CopyMode(CopyModeAction::Extend(
            CopyDirection::Up
        )))
    );
    assert_eq!(
        AppCommand::from_key(&Key::Named(NamedKey::ArrowDown), ModifiersState::SHIFT),
        Some(AppCommand::CopyMode(CopyModeAction::Extend(
            CopyDirection::Down
        )))
    );
    assert_eq!(
        AppCommand::from_key(&Key::Named(NamedKey::PageUp), ModifiersState::SHIFT),
        Some(AppCommand::ScrollViewport(ViewportScroll::PageUp))
    );
    assert_eq!(
        AppCommand::from_key(&Key::Named(NamedKey::PageDown), ModifiersState::SHIFT),
        Some(AppCommand::ScrollViewport(ViewportScroll::PageDown))
    );
    assert_eq!(
        AppCommand::from_key(&Key::Named(NamedKey::Home), ModifiersState::SHIFT),
        Some(AppCommand::ScrollViewport(ViewportScroll::Top))
    );
    assert_eq!(
        AppCommand::from_key(&Key::Named(NamedKey::End), ModifiersState::SHIFT),
        Some(AppCommand::ScrollViewport(ViewportScroll::Bottom))
    );
}

#[test]
fn move_tab_to_new_window_binds_by_its_ghostty_and_noa_names() {
    let (engine, diagnostics) = KeybindEngine::from_config(
        &[
            noa_config::KeybindConfig::Bind {
                trigger: "cmd+y".to_string(),
                action: "move_tab_to_new_window".to_string(),
            },
            noa_config::KeybindConfig::Bind {
                trigger: "cmd+shift+y".to_string(),
                action: "tab.move-to-new-window".to_string(),
            },
        ],
        None,
    );
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    for mods in [
        ModifiersState::SUPER,
        ModifiersState::SUPER | ModifiersState::SHIFT,
    ] {
        assert_eq!(
            engine.resolve(&Key::Character("y".into()), mods),
            Some(AppCommand::MoveTabToNewWindow)
        );
    }
}

#[test]
fn copy_mode_actions_are_configurable_and_directional_defaults_are_rebindable() {
    let (engine, diagnostics) = KeybindEngine::from_config(
        &[
            noa_config::KeybindConfig::Unbind {
                trigger: "shift+arrowright".to_string(),
            },
            noa_config::KeybindConfig::Bind {
                trigger: "cmd+y".to_string(),
                action: "copy_mode".to_string(),
            },
            noa_config::KeybindConfig::Bind {
                trigger: "cmd+shift+y".to_string(),
                action: "copy_mode:right".to_string(),
            },
            noa_config::KeybindConfig::Bind {
                trigger: "cmd+u".to_string(),
                action: "copy_mode:line".to_string(),
            },
        ],
        None,
    );
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(
        engine.resolve(&Key::Named(NamedKey::ArrowRight), ModifiersState::SHIFT),
        None
    );
    assert_eq!(
        engine.resolve(&Key::Character("y".into()), ModifiersState::SUPER),
        Some(AppCommand::CopyMode(CopyModeAction::CursorOnly))
    );
    assert_eq!(
        engine.resolve(&Key::Character("u".into()), ModifiersState::SUPER),
        Some(AppCommand::CopyMode(CopyModeAction::SelectLine))
    );
    assert_eq!(
        engine.resolve(
            &Key::Character("y".into()),
            ModifiersState::SUPER | ModifiersState::SHIFT
        ),
        Some(AppCommand::CopyMode(CopyModeAction::Extend(
            CopyDirection::Right
        )))
    );
}

// Asserts the macOS (Command-based) default chords.
#[cfg(target_os = "macos")]
#[test]
fn split_shortcuts_map_to_pane_commands() {
    let directions = [
        (NamedKey::ArrowLeft, Direction::Left),
        (NamedKey::ArrowRight, Direction::Right),
        (NamedKey::ArrowUp, Direction::Up),
        (NamedKey::ArrowDown, Direction::Down),
    ];
    for (key, direction) in directions {
        assert_eq!(
            AppCommand::from_key(
                &Key::Named(key),
                ModifiersState::SUPER | ModifiersState::CONTROL
            ),
            Some(AppCommand::FocusDirection(direction))
        );
        assert_eq!(
            AppCommand::from_key(
                &Key::Named(key),
                ModifiersState::SUPER | ModifiersState::ALT
            ),
            Some(AppCommand::FocusDirection(direction))
        );
        assert_eq!(
            AppCommand::from_key(
                &Key::Named(key),
                ModifiersState::SUPER | ModifiersState::CONTROL | ModifiersState::SHIFT
            ),
            Some(AppCommand::ResizeSplit(direction))
        );
    }
    assert_eq!(
        AppCommand::from_key(
            &Key::Character("=".into()),
            ModifiersState::SUPER | ModifiersState::CONTROL
        ),
        Some(AppCommand::EqualizeSplits)
    );
    assert_eq!(
        AppCommand::from_key(
            &Key::Named(NamedKey::Enter),
            ModifiersState::SUPER | ModifiersState::SHIFT
        ),
        Some(AppCommand::ToggleSplitZoom)
    );
    assert_eq!(
        AppCommand::from_key(
            &Key::Character("o".into()),
            ModifiersState::SUPER | ModifiersState::SHIFT
        ),
        Some(AppCommand::ToggleTabOverview)
    );
    assert_eq!(
        AppCommand::from_key(
            &Key::Character("f".into()),
            ModifiersState::SUPER | ModifiersState::CONTROL
        ),
        Some(AppCommand::ToggleFullscreen)
    );
}

// Asserts the macOS (Command-based) default chords.
#[cfg(target_os = "macos")]
#[test]
fn new_window_binds_to_cmd_n_and_round_trips() {
    let command = AppCommand::NewWindow;
    assert_eq!(AppCommand::from_menu_id(command.menu_id()), Some(command));
    assert_eq!(
        AppCommand::from_action_name(&command.action_name()),
        Some(command)
    );
    assert_eq!(command.action_name(), "window.new");
    assert_eq!(
        AppCommand::from_cmd_character("n"),
        Some(AppCommand::NewWindow)
    );
    // cmd+n must not shadow cmd+t (New Tab) — they stay distinct.
    assert_eq!(
        AppCommand::from_cmd_character("t"),
        Some(AppCommand::NewTab)
    );
}

// Asserts the macOS (Command-based) default chords.
#[cfg(target_os = "macos")]
#[test]
fn close_window_binds_to_cmd_shift_w_distinct_from_close_tab() {
    // cmd+w closes the tab; cmd+shift+w closes the whole window.
    assert_eq!(
        AppCommand::from_cmd_character("w"),
        Some(AppCommand::CloseTab)
    );
    assert_eq!(
        AppCommand::from_key(
            &Key::Character("w".into()),
            ModifiersState::SUPER | ModifiersState::SHIFT
        ),
        Some(AppCommand::CloseWindow)
    );
}

// Asserts the macOS (Command-based) default chords.
#[cfg(target_os = "macos")]
#[test]
fn tab_cycle_shortcuts_use_cmd_shift_brackets() {
    assert_eq!(
        AppCommand::from_key(
            &Key::Character("]".into()),
            ModifiersState::SUPER | ModifiersState::SHIFT
        ),
        Some(AppCommand::NextTab)
    );
    assert_eq!(
        AppCommand::from_key(
            &Key::Character("}".into()),
            ModifiersState::SUPER | ModifiersState::SHIFT
        ),
        Some(AppCommand::NextTab)
    );
    assert_eq!(
        AppCommand::from_key(
            &Key::Character("[".into()),
            ModifiersState::SUPER | ModifiersState::SHIFT
        ),
        Some(AppCommand::PrevTab)
    );
    assert_eq!(
        AppCommand::from_key(
            &Key::Character("{".into()),
            ModifiersState::SUPER | ModifiersState::SHIFT
        ),
        Some(AppCommand::PrevTab)
    );
}

// Asserts the macOS (Command-based) default chords.
#[cfg(target_os = "macos")]
#[test]
fn command_palette_toggle_round_trips_and_binds_to_cmd_shift_p() {
    let command = AppCommand::ToggleCommandPalette;

    // AC-1: menu-id / action-name / keybind all round-trip.
    assert_eq!(AppCommand::from_menu_id(command.menu_id()), Some(command));
    assert_eq!(
        AppCommand::from_action_name(&command.action_name()),
        Some(command)
    );
    assert_eq!(command.action_name(), "command-palette.toggle");
    assert_eq!(
        AppCommand::from_key(
            &Key::Character("p".into()),
            ModifiersState::SUPER | ModifiersState::SHIFT
        ),
        Some(command)
    );
}

// Asserts the macOS (Command-based) default chords.
#[cfg(target_os = "macos")]
#[test]
fn command_palette_binding_does_not_shadow_existing_cmd_shift_shortcuts() {
    // AC-2: adding cmd+shift+p leaves the other cmd+shift+* bindings intact.
    let engine = KeybindEngine::default();
    let cmd_shift = ModifiersState::SUPER | ModifiersState::SHIFT;
    for (key, expected) in [
        ("o", AppCommand::ToggleTabOverview),
        ("d", AppCommand::NewSplitDown),
        ("g", AppCommand::Search(SearchAction::FindPrevious)),
        ("]", AppCommand::NextTab),
        ("[", AppCommand::PrevTab),
        ("s", AppCommand::ToggleSidebar),
    ] {
        assert_eq!(
            engine.resolve(&Key::Character(key.into()), cmd_shift),
            Some(expected),
            "cmd+shift+{key} must stay bound to {expected:?}"
        );
    }
    assert_eq!(
        engine.resolve(&Key::Character("p".into()), cmd_shift),
        Some(AppCommand::ToggleCommandPalette)
    );
    assert_eq!(
        engine.resolve(&Key::Character("m".into()), cmd_shift),
        Some(AppCommand::SendSelectionToPane)
    );
}

// Asserts the macOS (Command-based) default chords.
#[cfg(target_os = "macos")]
#[test]
fn chord_for_reverse_maps_bound_commands_and_reports_none_for_unbound() {
    // AC-5 (engine layer): chord text round-trips modifier order.
    let engine = KeybindEngine::default();
    assert_eq!(engine.chord_for(AppCommand::Copy).as_deref(), Some("cmd+c"));
    assert_eq!(
        engine
            .chord_for(AppCommand::ToggleCommandPalette)
            .as_deref(),
        Some("cmd+shift+p")
    );
    assert_eq!(
        engine.chord_for(AppCommand::ToggleSidebar).as_deref(),
        Some("cmd+shift+s")
    );
    assert_eq!(
        engine.chord_for(AppCommand::SendSelectionToPane).as_deref(),
        Some("cmd+shift+m")
    );
    assert_eq!(
        engine.chord_for(AppCommand::ToggleFullscreen).as_deref(),
        Some("cmd+ctrl+f")
    );
    assert_eq!(
        engine
            .chord_for(AppCommand::ScrollViewport(ViewportScroll::LineUp))
            .as_deref(),
        None
    );
    assert_eq!(
        engine
            .chord_for(AppCommand::CopyMode(CopyModeAction::Extend(
                CopyDirection::Up,
            )))
            .as_deref(),
        Some("shift+arrowup")
    );
    assert_eq!(
        engine
            .chord_for(AppCommand::FocusDirection(Direction::Left))
            .as_deref(),
        Some("cmd+ctrl+arrowleft")
    );
    assert_eq!(
        engine
            .chord_for(AppCommand::ResizeSplit(Direction::Right))
            .as_deref(),
        Some("cmd+ctrl+shift+arrowright")
    );
    assert_eq!(
        engine.chord_for(AppCommand::Terminal(TerminalAction::ClearScrollback)),
        None
    );
}

#[test]
fn viewport_scroll_shortcuts_require_shift_only() {
    assert_eq!(
        AppCommand::from_key(&Key::Named(NamedKey::PageUp), ModifiersState::empty()),
        None
    );
    assert_eq!(
        AppCommand::from_key(
            &Key::Named(NamedKey::PageUp),
            ModifiersState::SHIFT | ModifiersState::SUPER
        ),
        None
    );
    assert_eq!(
        AppCommand::from_key(&Key::Character("x".into()), ModifiersState::SHIFT),
        None
    );
}

#[test]
fn action_names_map_to_commands() {
    for command in [
        AppCommand::Copy,
        AppCommand::Paste,
        AppCommand::AttachRemote,
        AppCommand::OpenRemoteDevices,
        AppCommand::SendSelectionToPane,
        AppCommand::ExportScrollback,
        AppCommand::PipeScrollbackToPager,
        AppCommand::Terminal(TerminalAction::Clear),
        AppCommand::Terminal(TerminalAction::ClearScrollback),
        AppCommand::Terminal(TerminalAction::SelectAll),
        AppCommand::FontSize(FontSizeAction::Increase),
        AppCommand::FontSize(FontSizeAction::Decrease),
        AppCommand::FontSize(FontSizeAction::Reset),
        AppCommand::Search(SearchAction::Find),
        AppCommand::Search(SearchAction::FindNext),
        AppCommand::Search(SearchAction::FindPrevious),
        AppCommand::Search(SearchAction::Clear),
        AppCommand::ScrollViewport(ViewportScroll::PageUp),
        AppCommand::CopyMode(CopyModeAction::CursorOnly),
        AppCommand::CopyMode(CopyModeAction::Extend(CopyDirection::Left)),
        AppCommand::CopyMode(CopyModeAction::Extend(CopyDirection::Right)),
        AppCommand::CopyMode(CopyModeAction::Extend(CopyDirection::Up)),
        AppCommand::CopyMode(CopyModeAction::Extend(CopyDirection::Down)),
        AppCommand::CopyMode(CopyModeAction::SelectLine),
        AppCommand::NewTab,
        AppCommand::NewWindow,
        AppCommand::NewSplitLeft,
        AppCommand::NewSplitRight,
        AppCommand::NewSplitUp,
        AppCommand::NewSplitDown,
        AppCommand::FocusDirection(Direction::Left),
        AppCommand::FocusDirection(Direction::Right),
        AppCommand::FocusDirection(Direction::Up),
        AppCommand::FocusDirection(Direction::Down),
        AppCommand::ResizeSplit(Direction::Left),
        AppCommand::ResizeSplit(Direction::Right),
        AppCommand::ResizeSplit(Direction::Up),
        AppCommand::ResizeSplit(Direction::Down),
        AppCommand::EqualizeSplits,
        AppCommand::ToggleSplitZoom,
        AppCommand::ToggleTabOverview,
        AppCommand::ToggleFullscreen,
        AppCommand::CloseTab,
        AppCommand::SelectTab(3),
        AppCommand::NextTab,
        AppCommand::PrevTab,
        AppCommand::CloseWindow,
        AppCommand::Quit,
        AppCommand::OpenThemePicker,
        AppCommand::OpenSettings,
        AppCommand::ToggleProcessMonitor,
        AppCommand::ReloadConfig,
    ] {
        assert_eq!(
            AppCommand::from_action_name(&command.action_name()),
            Some(command)
        );
    }
    assert_eq!(
        AppCommand::ToggleTabOverview.action_name(),
        "session-overview.toggle"
    );
    assert_eq!(
        AppCommand::from_action_name("tab-overview.toggle"),
        Some(AppCommand::ToggleTabOverview)
    );
    // DEC-1: the pre-split combined overlay's id keeps parsing, aliased to
    // the theme-picker half (the old overlay opened focused on the picker).
    assert_eq!(AppCommand::OpenThemePicker.action_name(), "theme.open");
    assert_eq!(
        AppCommand::from_action_name("theme-settings.open"),
        Some(AppCommand::OpenThemePicker)
    );
    // The repo browser shipped as the repo theater in 0.9.10.
    assert_eq!(
        AppCommand::OpenRepoBrowser.action_name(),
        "repo-browser.open"
    );
    assert_eq!(
        AppCommand::from_action_name("repo-theater.open"),
        Some(AppCommand::OpenRepoBrowser)
    );
    assert_eq!(AppCommand::from_action_name("nope"), None);
}

#[test]
fn keybind_parser_accepts_config_style_chords() {
    let binding = KeyBinding::parse(
        "cmd+shift+g",
        AppCommand::Search(SearchAction::FindPrevious),
    )
    .expect("keybind should parse");
    let engine = KeybindEngine {
        bindings: vec![binding],
    };

    assert_eq!(
        engine.resolve(
            &Key::Character("g".into()),
            ModifiersState::SUPER | ModifiersState::SHIFT
        ),
        Some(AppCommand::Search(SearchAction::FindPrevious))
    );
    assert_eq!(
        engine.resolve(&Key::Character("g".into()), ModifiersState::SUPER),
        None
    );
}

#[test]
fn plus_alias_matches_logical_plus_key() {
    let binding = KeyBinding::parse(
        "cmd+shift+plus",
        AppCommand::FontSize(FontSizeAction::Increase),
    )
    .expect("plus alias should parse");
    let engine = KeybindEngine {
        bindings: vec![binding],
    };

    assert_eq!(
        engine.resolve(
            &Key::Character("+".into()),
            ModifiersState::SUPER | ModifiersState::SHIFT
        ),
        Some(AppCommand::FontSize(FontSizeAction::Increase))
    );
    assert_eq!(
        engine.resolve(&Key::Character("+".into()), ModifiersState::SUPER),
        None
    );
}

#[test]
fn keybind_parser_rejects_missing_or_unknown_key() {
    assert!(matches!(
        KeyBinding::parse("cmd+shift", AppCommand::Copy),
        Err(KeybindParseError::MissingKey)
    ));
    assert!(matches!(
        KeyBinding::parse("cmd+no-such-key", AppCommand::Copy),
        Err(KeybindParseError::UnknownKey(_))
    ));
}
// Asserts the macOS (Command-based) default chords.
#[cfg(target_os = "macos")]
#[test]
fn agent_workflow_actions_round_trip_and_next_notification_has_a_shortcut() {
    for (action, command) in [
        ("session.next-notification", AppCommand::NextNotification),
        ("session.rename", AppCommand::RenameSession),
        ("approval-panel.show", AppCommand::ShowApprovalPanel),
        ("agent.compose-prompt", AppCommand::ComposePrompt),
        ("terminal.read-output", AppCommand::ReadOutput),
    ] {
        assert_eq!(command.action_name(), action);
        assert_eq!(AppCommand::from_action_name(action), Some(command));
    }
    assert_eq!(
        KeybindEngine::default().resolve(
            &Key::Character("j".into()),
            ModifiersState::SUPER | ModifiersState::SHIFT
        ),
        Some(AppCommand::NextNotification)
    );
}

/// Ghostty's GTK default chords: Ctrl+Shift app commands, Alt+digit tabs,
/// Ctrl+Alt+arrow split focus — and plain Ctrl chords left to the shell.
#[cfg(not(target_os = "macos"))]
#[test]
fn linux_defaults_follow_ghostty_gtk_chords() {
    let engine = KeybindEngine::default();
    let ctrl_shift = ModifiersState::CONTROL | ModifiersState::SHIFT;
    let ch = |c: &str| Key::Character(c.into());

    assert_eq!(engine.resolve(&ch("C"), ctrl_shift), Some(AppCommand::Copy));
    assert_eq!(
        engine.resolve(&ch("V"), ctrl_shift),
        Some(AppCommand::Paste)
    );
    assert_eq!(
        engine.resolve(&ch("T"), ctrl_shift),
        Some(AppCommand::NewTab)
    );
    assert_eq!(
        engine.resolve(&ch("N"), ctrl_shift),
        Some(AppCommand::NewWindow)
    );
    assert_eq!(
        engine.resolve(&ch("W"), ctrl_shift),
        Some(AppCommand::CloseTab)
    );
    assert_eq!(
        engine.resolve(&ch("P"), ctrl_shift),
        Some(AppCommand::ToggleCommandPalette)
    );
    assert_eq!(
        engine.resolve(&ch("L"), ctrl_shift),
        Some(AppCommand::ToggleTabOverview)
    );
    assert_eq!(
        engine.resolve(&ch("O"), ctrl_shift),
        Some(AppCommand::NewSplitRight)
    );
    assert_eq!(
        engine.resolve(&ch("3"), ModifiersState::ALT),
        Some(AppCommand::SelectTab(3))
    );
    assert_eq!(
        engine.resolve(&Key::Named(NamedKey::PageDown), ModifiersState::CONTROL),
        Some(AppCommand::NextTab)
    );
    assert_eq!(
        engine.resolve(
            &Key::Named(NamedKey::ArrowLeft),
            ModifiersState::CONTROL | ModifiersState::ALT
        ),
        Some(AppCommand::FocusDirection(Direction::Left))
    );
    assert_eq!(
        engine.resolve(&Key::Named(NamedKey::F4), ModifiersState::ALT),
        Some(AppCommand::CloseWindow)
    );
    assert_eq!(
        engine.resolve(&ch("="), ModifiersState::CONTROL),
        Some(AppCommand::FontSize(FontSizeAction::Increase))
    );
    // The shifted keysym X11/Wayland report for ctrl+shift+, still reloads.
    assert_eq!(
        engine.resolve(&ch("<"), ctrl_shift),
        Some(AppCommand::ReloadConfig)
    );

    // Plain Ctrl+letter is the shell's (^C, ^V, ^T, ^W …).
    for letter in ["c", "v", "t", "w", "n", "p", "f"] {
        assert_eq!(engine.resolve(&ch(letter), ModifiersState::CONTROL), None);
    }
    // Super is left to the desktop for everything but split resizing.
    for (chord, _) in engine.list() {
        assert!(
            !chord.starts_with("super+") || chord.starts_with("super+ctrl+shift+"),
            "{chord} would collide with desktop Super shortcuts"
        );
    }
}

#[cfg(not(target_os = "macos"))]
#[test]
fn linux_scratch_terminal_default_does_not_shadow_new_tab() {
    let mut engine = KeybindEngine::default();
    let diagnostics =
        engine.apply_scratch_terminal_key(Some(noa_config::DEFAULT_SCRATCH_TERMINAL_KEY));
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    let ctrl_shift = ModifiersState::CONTROL | ModifiersState::SHIFT;
    assert_eq!(
        engine.resolve(&Key::Character("T".into()), ctrl_shift),
        Some(AppCommand::NewTab)
    );
    assert_eq!(
        engine.resolve(&Key::Character("D".into()), ctrl_shift),
        Some(AppCommand::ToggleScratchTerminal)
    );
}

#[cfg(not(target_os = "macos"))]
#[test]
fn linux_default_engine_binds_quick_terminal_in_app() {
    let engine = KeybindEngine::default();
    assert_eq!(
        engine.resolve(
            &Key::Character("B".into()),
            ModifiersState::CONTROL | ModifiersState::SHIFT
        ),
        Some(AppCommand::ToggleQuickTerminal)
    );
}

#[test]
fn function_and_editing_keys_parse_and_round_trip() {
    for chord in ["alt+f4", "f11", "shift+insert", "ctrl+delete", "backspace"] {
        let binding = KeyBinding::parse(chord, AppCommand::ToggleFullscreen)
            .unwrap_or_else(|err| panic!("{chord}: {err:?}"));
        let (engine, diagnostics) = KeybindEngine::from_config_test(&[
            noa_config::KeybindConfig::Clear,
            noa_config::KeybindConfig::Bind {
                trigger: chord.to_string(),
                action: "toggle_fullscreen".to_string(),
            },
        ]);
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        assert_eq!(engine.bindings, vec![binding]);
    }
    assert!(KeyBinding::parse("f13", AppCommand::ToggleFullscreen).is_err());
    assert!(KeyBinding::parse("f0", AppCommand::ToggleFullscreen).is_err());
    let engine = KeybindEngine {
        bindings: vec![KeyBinding::parse("f11", AppCommand::ToggleFullscreen).unwrap()],
    };
    assert_eq!(
        engine.resolve(&Key::Named(NamedKey::F11), ModifiersState::empty()),
        Some(AppCommand::ToggleFullscreen)
    );
    assert_eq!(
        engine.resolve(&Key::Named(NamedKey::F12), ModifiersState::empty()),
        None
    );
    assert_eq!(
        engine.chord_for(AppCommand::ToggleFullscreen).as_deref(),
        Some("f11")
    );
}

/// Ghostty 1.4.0's macOS defaults: cmd+arrow_up/down and
/// cmd+shift+arrow_up/down run `jump_to_prompt`, through the keybinds.
#[cfg(target_os = "macos")]
#[test]
fn macos_cmd_arrows_jump_to_prompts() {
    let engine = KeybindEngine::default();
    for mods in [
        ModifiersState::SUPER,
        ModifiersState::SUPER | ModifiersState::SHIFT,
    ] {
        assert_eq!(
            engine.resolve(&Key::Named(NamedKey::ArrowUp), mods),
            Some(AppCommand::ScrollViewport(ViewportScroll::PrevPrompt))
        );
        assert_eq!(
            engine.resolve(&Key::Named(NamedKey::ArrowDown), mods),
            Some(AppCommand::ScrollViewport(ViewportScroll::NextPrompt))
        );
    }
}

/// Ghostty 1.4.0's GTK defaults moved `jump_to_prompt` from
/// ctrl+shift+page_up/page_down to ctrl+shift+arrow_up/arrow_down.
#[cfg(not(target_os = "macos"))]
#[test]
fn linux_ctrl_shift_arrows_jump_to_prompts() {
    let engine = KeybindEngine::default();
    let ctrl_shift = ModifiersState::CONTROL | ModifiersState::SHIFT;
    assert_eq!(
        engine.resolve(&Key::Named(NamedKey::ArrowUp), ctrl_shift),
        Some(AppCommand::ScrollViewport(ViewportScroll::PrevPrompt))
    );
    assert_eq!(
        engine.resolve(&Key::Named(NamedKey::ArrowDown), ctrl_shift),
        Some(AppCommand::ScrollViewport(ViewportScroll::NextPrompt))
    );
}

/// Ghostty 1.4.0's GTK defaults: ctrl+shift+page_up/page_down move the tab.
#[cfg(not(target_os = "macos"))]
#[test]
fn linux_ctrl_shift_page_keys_move_the_tab() {
    let engine = KeybindEngine::default();
    let ctrl_shift = ModifiersState::CONTROL | ModifiersState::SHIFT;
    assert_eq!(
        engine.resolve(&Key::Named(NamedKey::PageUp), ctrl_shift),
        Some(AppCommand::MoveTab(-1))
    );
    assert_eq!(
        engine.resolve(&Key::Named(NamedKey::PageDown), ctrl_shift),
        Some(AppCommand::MoveTab(1))
    );
}

/// Ghostty 1.4.0's macOS app binds no key to `move_tab`.
#[cfg(target_os = "macos")]
#[test]
fn macos_binds_no_key_to_move_tab() {
    let engine = KeybindEngine::default();
    assert_eq!(engine.chord_for(AppCommand::MoveTab(-1)), None);
    assert_eq!(engine.chord_for(AppCommand::MoveTab(1)), None);
}

/// `move_tab:N` takes any offset, as Ghostty's `move_tab: isize` does, and
/// Noa's own names cover the palette's two moves.
#[test]
fn move_tab_action_names_are_accepted() {
    for (action, amount) in [("move_tab:-1", -1), ("move_tab:1", 1), ("move_tab:3", 3)] {
        assert_eq!(
            super::command_from_keybind_action(action),
            Some(AppCommand::MoveTab(amount)),
            "{action}"
        );
    }
    assert_eq!(super::command_from_keybind_action("move_tab:left"), None);
    assert_eq!(
        AppCommand::from_action_name("tab.move-left"),
        Some(AppCommand::MoveTab(-1))
    );
    assert_eq!(AppCommand::MoveTab(1).action_name(), "tab.move-right");
    // Any other amount keeps its amount in the name `+list-keybinds` prints,
    // so the line can be written back into a config.
    for amount in [-2, 0, 3, isize::MIN] {
        let command = AppCommand::MoveTab(amount);
        assert_eq!(command.action_name(), format!("tab.move:{amount}"));
        assert_eq!(
            AppCommand::from_action_name(&command.action_name()),
            Some(command)
        );
    }
}

/// The Ghostty action names for prompt jumps and scrolling, including the
/// ones Ghostty 1.4.0's release notes give to restore 1.3's cmd+arrow.
#[test]
fn ghostty_prompt_and_scroll_action_names_are_accepted() {
    for (action, scroll) in [
        ("jump_to_prompt:-1", ViewportScroll::PrevPrompt),
        ("jump_to_prompt:1", ViewportScroll::NextPrompt),
        ("scroll_to_top", ViewportScroll::Top),
        ("scroll_to_bottom", ViewportScroll::Bottom),
        ("scroll_page_up", ViewportScroll::PageUp),
        ("scroll_page_down", ViewportScroll::PageDown),
    ] {
        assert_eq!(
            super::command_from_keybind_action(action),
            Some(AppCommand::ScrollViewport(scroll)),
            "{action}"
        );
    }
    assert_eq!(super::command_from_keybind_action("jump_to_prompt:2"), None);
}

/// The config line Ghostty 1.4.0's release notes give to keep 1.3's
/// cmd+arrow_up, in Ghostty's spelling.
#[test]
fn ghostty_key_names_with_underscores_parse() {
    let binding = KeyBinding::parse(
        "cmd+arrow_up",
        AppCommand::ScrollViewport(ViewportScroll::Top),
    )
    .unwrap();
    assert_eq!(
        binding,
        KeyBinding::parse(
            "cmd+arrowup",
            AppCommand::ScrollViewport(ViewportScroll::Top)
        )
        .unwrap()
    );
    assert!(KeyBinding::parse("ctrl+shift+page_down", AppCommand::NextTab).is_ok());
}

/// Ghostty's `toggle_background_opacity` binds by its own name and by Noa's.
#[test]
fn toggle_background_opacity_action_names_are_accepted() {
    assert_eq!(
        super::command_from_keybind_action("toggle_background_opacity"),
        Some(AppCommand::ToggleBackgroundOpacity)
    );
    assert_eq!(
        AppCommand::ToggleBackgroundOpacity.action_name(),
        "background-opacity.toggle"
    );
    assert_eq!(
        AppCommand::from_action_name("background-opacity.toggle"),
        Some(AppCommand::ToggleBackgroundOpacity)
    );
}

/// Ghostty 1.4.0's `open_config` takes `os_open` (the default) or
/// `new_window`.
#[test]
fn open_config_action_names_are_accepted() {
    for (action, command) in [
        ("open_config", AppCommand::EditConfigFile),
        ("open_config:os_open", AppCommand::EditConfigFile),
        (
            "open_config:new_window",
            AppCommand::EditConfigFileInNewWindow,
        ),
    ] {
        assert_eq!(
            super::command_from_keybind_action(action),
            Some(command),
            "{action}"
        );
    }
    assert_eq!(super::command_from_keybind_action("open_config:tab"), None);
    assert_eq!(
        AppCommand::from_action_name(&AppCommand::EditConfigFileInNewWindow.action_name()),
        Some(AppCommand::EditConfigFileInNewWindow)
    );
}

/// floating-panes TC-027 (a): only `float.new` and `float.toggle-focus` have
/// default chords, the same letters on every platform, and `cmd+shift+f`
/// stays reserved.
#[test]
fn tc_027_float_defaults_bind_two_actions_and_leave_cmd_shift_f_free() {
    let engine = KeybindEngine::default();
    let app_mods = if cfg!(target_os = "macos") {
        ModifiersState::SUPER | ModifiersState::SHIFT
    } else {
        ModifiersState::CONTROL | ModifiersState::SHIFT
    };
    assert_eq!(
        engine.resolve(&Key::Character("Y".into()), app_mods),
        Some(AppCommand::Float(FloatAction::New))
    );
    assert_eq!(
        engine.resolve(&Key::Character("I".into()), app_mods),
        Some(AppCommand::Float(FloatAction::ToggleFocus))
    );
    let bound: Vec<FloatAction> = FloatAction::ALL
        .into_iter()
        .filter(|action| engine.chord_for(AppCommand::Float(*action)).is_some())
        .collect();
    assert_eq!(bound, [FloatAction::New, FloatAction::ToggleFocus]);
    #[cfg(target_os = "macos")]
    assert_eq!(
        engine.resolve(
            &Key::Character("F".into()),
            ModifiersState::SUPER | ModifiersState::SHIFT
        ),
        None
    );
}

/// floating-panes TC-027 (b): every float action is nameable in `keybind =`.
#[test]
fn tc_027_every_float_action_is_bindable_by_name() {
    let configs: Vec<noa_config::KeybindConfig> = FloatAction::ALL
        .into_iter()
        .enumerate()
        .map(|(index, action)| noa_config::KeybindConfig::Bind {
            trigger: format!("cmd+alt+{}", index + 1),
            action: AppCommand::Float(action).action_name().into_owned(),
        })
        .collect();
    let (engine, diagnostics) = KeybindEngine::from_config(&configs, None);
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    for (index, action) in FloatAction::ALL.into_iter().enumerate() {
        assert_eq!(
            engine.resolve(
                &Key::Character((index + 1).to_string().into()),
                ModifiersState::SUPER | ModifiersState::ALT
            ),
            Some(AppCommand::Float(action))
        );
        assert_eq!(
            AppCommand::from_action_name(&AppCommand::Float(action).action_name()),
            Some(AppCommand::Float(action))
        );
    }
}

/// floating-panes TC-028: the actions a focused float ignores are exactly
/// the split-layout ones, enumerated from the palette's command list.
#[test]
fn tc_028_split_actions_are_exactly_the_split_layout_commands() {
    let split: Vec<AppCommand> = crate::command_palette::command_palette_entries()
        .iter()
        .copied()
        .filter(|command| command.is_split_action())
        .collect();
    let mut expected = vec![
        AppCommand::NewSplitLeft,
        AppCommand::NewSplitRight,
        AppCommand::NewSplitUp,
        AppCommand::NewSplitDown,
    ];
    for make in [AppCommand::FocusDirection, AppCommand::ResizeSplit] {
        expected.extend(
            [
                Direction::Left,
                Direction::Right,
                Direction::Up,
                Direction::Down,
            ]
            .map(make),
        );
    }
    expected.extend([AppCommand::EqualizeSplits, AppCommand::ToggleSplitZoom]);
    assert_eq!(split, expected);
    assert!(
        FloatAction::ALL
            .into_iter()
            .all(|action| !AppCommand::Float(action).is_split_action())
    );
}

#[test]
fn spawn_takes_the_command_line_after_the_colon_verbatim() {
    let spawn = |action| match super::command_from_keybind_action(action) {
        Some(AppCommand::Spawn(command)) => Some(command.text().to_string()),
        other => {
            assert_eq!(other, None, "{action}");
            None
        }
    };
    assert_eq!(
        spawn("spawn:open -a Calculator").as_deref(),
        Some("open -a Calculator")
    );
    assert_eq!(spawn("  spawn:  htop \t").as_deref(), Some("htop"));
    assert_eq!(
        spawn(r#"spawn:env A=1 printf '%s' "x,y:z""#).as_deref(),
        Some(r#"env A=1 printf '%s' "x,y:z""#)
    );
    assert_eq!(spawn("spawn:"), None);
    assert_eq!(spawn("spawn:   "), None);
}

#[test]
fn spawn_action_name_round_trips() {
    let text = r#"~/bin/tool --flag=a,b "c:d""#;
    let command = AppCommand::from_action_name(&format!("spawn:{text}")).unwrap();
    assert_eq!(command.action_name(), format!("spawn:{text}"));
    assert_eq!(
        AppCommand::from_action_name(&command.action_name()),
        Some(command)
    );
}

#[test]
fn spawn_interns_each_distinct_command_line_once() {
    let first = super::SpawnCommand::new("spawn-test interned").unwrap();
    assert_eq!(
        super::SpawnCommand::new(" spawn-test interned "),
        Some(first)
    );
    assert_ne!(super::SpawnCommand::new("spawn-test other"), Some(first));
    fn assert_copy<T: Copy>() {}
    assert_copy::<AppCommand>();
}

#[test]
fn a_spawn_keybind_loads_from_config() {
    let configs = [noa_config::KeybindConfig::Bind {
        trigger: "cmd+alt+d".to_string(),
        action: "spawn:open -a Calculator".to_string(),
    }];
    let (engine, diagnostics) = KeybindEngine::from_config(&configs, None);
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    let resolved = engine.resolve(
        &Key::Character("d".into()),
        ModifiersState::SUPER | ModifiersState::ALT,
    );
    let Some(AppCommand::Spawn(command)) = resolved else {
        panic!("{resolved:?}");
    };
    assert_eq!(&*command.text(), "open -a Calculator");
}

/// AppleScript `perform action` must not run arbitrary command lines.
#[test]
fn applescript_actions_do_not_include_spawn() {
    for action in ["spawn:open -a Calculator", "spawn:true", "spawn"] {
        assert_eq!(
            super::command_from_applescript_action(action),
            None,
            "{action}"
        );
    }
    assert_eq!(
        super::command_from_applescript_action("new_tab"),
        Some(AppCommand::NewTab)
    );
}

#[test]
fn agent_usage_open_round_trips() {
    let command = AppCommand::OpenAgentUsage;
    assert_eq!(command.action_name(), "agent-usage.open");
    assert_eq!(
        AppCommand::from_action_name("agent-usage.open"),
        Some(command)
    );
    assert_eq!(command.menu_id(), "noa.view.open-agent-usage");
    assert_eq!(AppCommand::from_menu_id(command.menu_id()), Some(command));
    assert_eq!(
        crate::command_palette::command_palette_title(command),
        "Open Agent Usage"
    );
    assert_eq!(
        crate::command_palette::command_category(command),
        crate::command_palette::CommandCategory::Agents
    );
}

#[test]
fn the_review_widget_is_addressable_by_action_and_menu_id() {
    let command = AppCommand::OpenReview;
    assert_eq!(command.action_name(), "review.open");
    assert_eq!(AppCommand::from_action_name("review.open"), Some(command));
    assert_eq!(command.menu_id(), "noa.view.open-review");
    assert_eq!(AppCommand::from_menu_id(command.menu_id()), Some(command));
    assert_eq!(
        crate::command_palette::command_palette_title(command),
        "Open Review"
    );
    assert_eq!(
        crate::command_palette::command_category(command),
        crate::command_palette::CommandCategory::Agents
    );
}

#[test]
fn ac28_the_tasks_widget_is_addressable_by_action_and_menu_id() {
    let command = AppCommand::OpenTasks;
    assert_eq!(command.action_name(), "tasks.open");
    assert_eq!(AppCommand::from_action_name("tasks.open"), Some(command));
    assert_eq!(command.menu_id(), "noa.view.open-tasks");
    assert_eq!(AppCommand::from_menu_id(command.menu_id()), Some(command));
    assert_eq!(
        crate::command_palette::command_palette_title(command),
        "Open Tasks"
    );
    assert_eq!(
        crate::command_palette::command_category(command),
        crate::command_palette::CommandCategory::Agents
    );
}

#[test]
fn remote_devices_is_addressable_by_action_and_menu_id_and_has_no_key() {
    let command = AppCommand::OpenRemoteDevices;
    assert_eq!(command.action_name(), "remote-devices.open");
    assert_eq!(
        AppCommand::from_action_name("remote-devices.open"),
        Some(command)
    );
    assert_eq!(AppCommand::from_menu_id(command.menu_id()), Some(command));
    assert_eq!(
        crate::command_palette::command_palette_title(command),
        "Remote Devices\u{2026}"
    );
    assert_eq!(KeybindEngine::default().chord_for(command), None);
}

#[test]
fn scaffold_is_addressable_by_action_and_menu_id() {
    let command = AppCommand::OpenScaffold;
    assert_eq!(command.action_name(), "scaffold.open");
    assert_eq!(AppCommand::from_action_name("scaffold.open"), Some(command));
    assert_eq!(command.menu_id(), "noa.view.open-scaffold");
    assert_eq!(AppCommand::from_menu_id(command.menu_id()), Some(command));
    assert_eq!(
        crate::command_palette::command_palette_title(command),
        "Open Scaffold"
    );
    assert_eq!(
        crate::command_palette::command_category(command),
        crate::command_palette::CommandCategory::Agents
    );
}

#[test]
fn workflow_is_addressable_by_action_and_menu_id() {
    let command = AppCommand::OpenWorkflow;
    assert_eq!(command.action_name(), "workflow.open");
    assert_eq!(AppCommand::from_action_name("workflow.open"), Some(command));
    assert_eq!(command.menu_id(), "noa.view.open-workflow");
    assert_eq!(AppCommand::from_menu_id(command.menu_id()), Some(command));
    assert_eq!(
        crate::command_palette::command_palette_title(command),
        "Open Workflow"
    );
    assert_eq!(
        crate::command_palette::command_category(command),
        crate::command_palette::CommandCategory::Agents
    );
}

#[test]
fn ember_is_addressable_without_changing_the_mascot_toggle() {
    let command = AppCommand::OpenEmber;
    assert_eq!(command.action_name(), "ember.open");
    assert_eq!(AppCommand::from_action_name("ember.open"), Some(command));
    assert_eq!(command.menu_id(), "noa.view.open-ember");
    assert_eq!(AppCommand::from_menu_id(command.menu_id()), Some(command));
    assert_eq!(
        crate::command_palette::command_palette_title(command),
        "Open Ember"
    );
    assert_eq!(
        crate::command_palette::command_category(command),
        crate::command_palette::CommandCategory::Agents
    );
    assert_eq!(
        AppCommand::from_action_name("ember.toggle"),
        Some(AppCommand::ToggleEmber)
    );
    assert_ne!(command.menu_id(), AppCommand::ToggleEmber.menu_id());
}

#[test]
fn widget_host_is_addressable_by_action_and_menu_id() {
    let command = AppCommand::OpenWidgetHost;
    assert_eq!(command.action_name(), "widget-host.open");
    assert_eq!(
        AppCommand::from_action_name("widget-host.open"),
        Some(command)
    );
    assert_eq!(command.menu_id(), "noa.view.open-widget-host");
    assert_eq!(AppCommand::from_menu_id(command.menu_id()), Some(command));
    assert_eq!(
        crate::command_palette::command_palette_title(command),
        "Repository Widgets…"
    );
    assert_eq!(
        crate::command_palette::command_category(command),
        crate::command_palette::CommandCategory::View
    );
}

#[test]
fn mobile_preview_is_addressable_by_action_and_menu_id() {
    let command = AppCommand::OpenMobilePreview;
    assert_eq!(command.action_name(), "mobile-preview.open");
    assert_eq!(
        AppCommand::from_action_name("mobile-preview.open"),
        Some(command)
    );
    assert_eq!(command.menu_id(), "noa.view.open-mobile-preview");
    assert_eq!(AppCommand::from_menu_id(command.menu_id()), Some(command));
    assert_eq!(
        crate::command_palette::command_palette_title(command),
        "Open Mobile Preview"
    );
    assert_eq!(
        crate::command_palette::command_category(command),
        crate::command_palette::CommandCategory::View
    );
}

#[test]
fn web_preview_is_addressable_by_action_and_menu_id() {
    let command = AppCommand::OpenWebPreview;
    assert_eq!(command.action_name(), "web-preview.open");
    assert_eq!(
        AppCommand::from_action_name("web-preview.open"),
        Some(command)
    );
    assert_eq!(command.menu_id(), "noa.view.open-web-preview");
    assert_eq!(AppCommand::from_menu_id(command.menu_id()), Some(command));
    assert_eq!(
        crate::command_palette::command_palette_title(command),
        "Open Web Preview"
    );
    assert_eq!(
        crate::command_palette::command_category(command),
        crate::command_palette::CommandCategory::View
    );
}

#[test]
fn the_verify_widget_is_addressable_by_action_and_menu_id() {
    let command = AppCommand::OpenVerify;
    assert_eq!(command.action_name(), "verify.open");
    assert_eq!(AppCommand::from_action_name("verify.open"), Some(command));
    assert_eq!(command.menu_id(), "noa.view.open-verify");
    assert_eq!(AppCommand::from_menu_id(command.menu_id()), Some(command));
    assert_eq!(
        crate::command_palette::command_palette_title(command),
        "Open Verify"
    );
    assert_eq!(
        crate::command_palette::command_category(command),
        crate::command_palette::CommandCategory::Agents
    );
}
