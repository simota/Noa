use super::command::{
    AppCommand, CopyModeAction, FloatAction, FontSizeAction, SearchAction, TerminalAction,
    ViewportScroll,
};
use super::key_token::{KeyTrigger, KeybindParseError};
use crate::split_tree::Direction;
use noa_config::KeybindConfig;
use noa_grid::CopyDirection;
use winit::keyboard::{Key, ModifiersState};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct KeyBinding {
    trigger: KeyTrigger,
    command: AppCommand,
}

impl KeyBinding {
    pub(crate) fn parse(trigger: &str, command: AppCommand) -> Result<Self, KeybindParseError> {
        Ok(Self {
            trigger: KeyTrigger::parse(trigger)?,
            command,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct KeybindEngine {
    pub(super) bindings: Vec<KeyBinding>,
}

impl Default for KeybindEngine {
    fn default() -> Self {
        let bindings = default_specs()
            .into_iter()
            .map(|(trigger, command)| {
                KeyBinding::parse(trigger, command).expect("default keybind should parse")
            })
            .collect();
        Self { bindings }
    }
}

/// The macOS default chords: Ghostty's macOS set (Command-based), plus noa's
/// own additions.
#[cfg(target_os = "macos")]
fn default_specs() -> Vec<(&'static str, AppCommand)> {
    vec![
        ("cmd+q", AppCommand::Quit),
        ("cmd+t", AppCommand::NewTab),
        ("cmd+n", AppCommand::NewWindow),
        ("cmd+d", AppCommand::NewSplitRight),
        ("cmd+shift+d", AppCommand::NewSplitDown),
        ("cmd+w", AppCommand::CloseTab),
        ("cmd+shift+w", AppCommand::CloseWindow),
        ("cmd+1", AppCommand::SelectTab(1)),
        ("cmd+2", AppCommand::SelectTab(2)),
        ("cmd+3", AppCommand::SelectTab(3)),
        ("cmd+4", AppCommand::SelectTab(4)),
        ("cmd+5", AppCommand::SelectTab(5)),
        ("cmd+6", AppCommand::SelectTab(6)),
        ("cmd+7", AppCommand::SelectTab(7)),
        ("cmd+8", AppCommand::SelectTab(8)),
        ("cmd+9", AppCommand::SelectTab(9)),
        ("cmd+shift+]", AppCommand::NextTab),
        ("cmd+shift+[", AppCommand::PrevTab),
        ("cmd+c", AppCommand::Copy),
        ("cmd+v", AppCommand::Paste),
        ("cmd+shift+m", AppCommand::SendSelectionToPane),
        ("cmd+shift+j", AppCommand::NextNotification),
        ("cmd+k", AppCommand::Terminal(TerminalAction::Clear)),
        ("cmd+a", AppCommand::Terminal(TerminalAction::SelectAll)),
        ("cmd+=", AppCommand::FontSize(FontSizeAction::Increase)),
        (
            "cmd+shift+plus",
            AppCommand::FontSize(FontSizeAction::Increase),
        ),
        ("cmd+-", AppCommand::FontSize(FontSizeAction::Decrease)),
        ("cmd+0", AppCommand::FontSize(FontSizeAction::Reset)),
        ("cmd+f", AppCommand::Search(SearchAction::Find)),
        ("cmd+g", AppCommand::Search(SearchAction::FindNext)),
        (
            "cmd+shift+g",
            AppCommand::Search(SearchAction::FindPrevious),
        ),
        (
            "shift+arrowleft",
            AppCommand::CopyMode(CopyModeAction::Extend(CopyDirection::Left)),
        ),
        (
            "shift+arrowright",
            AppCommand::CopyMode(CopyModeAction::Extend(CopyDirection::Right)),
        ),
        (
            "shift+arrowup",
            AppCommand::CopyMode(CopyModeAction::Extend(CopyDirection::Up)),
        ),
        (
            "shift+arrowdown",
            AppCommand::CopyMode(CopyModeAction::Extend(CopyDirection::Down)),
        ),
        (
            "shift+pageup",
            AppCommand::ScrollViewport(ViewportScroll::PageUp),
        ),
        (
            "shift+pagedown",
            AppCommand::ScrollViewport(ViewportScroll::PageDown),
        ),
        (
            "shift+home",
            AppCommand::ScrollViewport(ViewportScroll::Top),
        ),
        (
            "shift+end",
            AppCommand::ScrollViewport(ViewportScroll::Bottom),
        ),
        (
            "cmd+arrowup",
            AppCommand::ScrollViewport(ViewportScroll::PrevPrompt),
        ),
        (
            "cmd+arrowdown",
            AppCommand::ScrollViewport(ViewportScroll::NextPrompt),
        ),
        (
            "cmd+shift+arrowup",
            AppCommand::ScrollViewport(ViewportScroll::PrevPrompt),
        ),
        (
            "cmd+shift+arrowdown",
            AppCommand::ScrollViewport(ViewportScroll::NextPrompt),
        ),
        (
            "cmd+ctrl+arrowleft",
            AppCommand::FocusDirection(Direction::Left),
        ),
        (
            "cmd+ctrl+arrowright",
            AppCommand::FocusDirection(Direction::Right),
        ),
        (
            "cmd+ctrl+arrowup",
            AppCommand::FocusDirection(Direction::Up),
        ),
        (
            "cmd+ctrl+arrowdown",
            AppCommand::FocusDirection(Direction::Down),
        ),
        (
            "cmd+alt+arrowleft",
            AppCommand::FocusDirection(Direction::Left),
        ),
        (
            "cmd+alt+arrowright",
            AppCommand::FocusDirection(Direction::Right),
        ),
        ("cmd+alt+arrowup", AppCommand::FocusDirection(Direction::Up)),
        (
            "cmd+alt+arrowdown",
            AppCommand::FocusDirection(Direction::Down),
        ),
        (
            "cmd+ctrl+shift+arrowleft",
            AppCommand::ResizeSplit(Direction::Left),
        ),
        (
            "cmd+ctrl+shift+arrowright",
            AppCommand::ResizeSplit(Direction::Right),
        ),
        (
            "cmd+ctrl+shift+arrowup",
            AppCommand::ResizeSplit(Direction::Up),
        ),
        (
            "cmd+ctrl+shift+arrowdown",
            AppCommand::ResizeSplit(Direction::Down),
        ),
        ("cmd+ctrl+=", AppCommand::EqualizeSplits),
        ("cmd+shift+enter", AppCommand::ToggleSplitZoom),
        ("cmd+shift+o", AppCommand::ToggleTabOverview),
        ("cmd+ctrl+f", AppCommand::ToggleFullscreen),
        ("cmd+shift+p", AppCommand::ToggleCommandPalette),
        ("cmd+shift+s", AppCommand::ToggleSidebar),
        // R-24: default chord for the theme picker half of the split
        // overlay (verified unused in this list before adding it).
        ("cmd+shift+,", AppCommand::OpenThemePicker),
        // scratch-terminal R1: default chord for the scratch terminal
        // popup (verified unused in this list before adding it).
        ("cmd+shift+t", AppCommand::ToggleScratchTerminal),
        // floating-panes REQ-018 (verified unused in this list; cmd+shift+f
        // stays reserved).
        ("cmd+shift+y", AppCommand::Float(FloatAction::New)),
        ("cmd+shift+i", AppCommand::Float(FloatAction::ToggleFocus)),
    ]
}

/// The Linux default chords, following Ghostty's GTK defaults: Ctrl+Shift for
/// app commands (plain Ctrl chords belong to the shell), Alt+digit for tab
/// selection, Ctrl+Alt+arrow for split focus. Super stays free for the
/// desktop. Shifted symbols are listed under their shifted character too
/// (`ctrl+shift+<` beside `ctrl+shift+,`): X11/Wayland report the shifted
/// keysym, which the chord's base character would not match.
#[cfg(not(target_os = "macos"))]
fn default_specs() -> Vec<(&'static str, AppCommand)> {
    vec![
        ("ctrl+shift+q", AppCommand::Quit),
        ("ctrl+shift+t", AppCommand::NewTab),
        ("ctrl+shift+n", AppCommand::NewWindow),
        ("ctrl+shift+o", AppCommand::NewSplitRight),
        ("ctrl+shift+e", AppCommand::NewSplitDown),
        ("ctrl+shift+w", AppCommand::CloseTab),
        ("alt+f4", AppCommand::CloseWindow),
        ("alt+1", AppCommand::SelectTab(1)),
        ("alt+2", AppCommand::SelectTab(2)),
        ("alt+3", AppCommand::SelectTab(3)),
        ("alt+4", AppCommand::SelectTab(4)),
        ("alt+5", AppCommand::SelectTab(5)),
        ("alt+6", AppCommand::SelectTab(6)),
        ("alt+7", AppCommand::SelectTab(7)),
        ("alt+8", AppCommand::SelectTab(8)),
        ("alt+9", AppCommand::SelectTab(9)),
        ("ctrl+pagedown", AppCommand::NextTab),
        ("ctrl+pageup", AppCommand::PrevTab),
        ("ctrl+tab", AppCommand::NextTab),
        ("ctrl+shift+tab", AppCommand::PrevTab),
        ("ctrl+shift+c", AppCommand::Copy),
        ("ctrl+shift+v", AppCommand::Paste),
        ("ctrl+insert", AppCommand::Copy),
        ("shift+insert", AppCommand::Paste),
        ("ctrl+shift+m", AppCommand::SendSelectionToPane),
        ("ctrl+shift+j", AppCommand::NextNotification),
        ("ctrl+shift+k", AppCommand::Terminal(TerminalAction::Clear)),
        (
            "ctrl+shift+a",
            AppCommand::Terminal(TerminalAction::SelectAll),
        ),
        ("ctrl+=", AppCommand::FontSize(FontSizeAction::Increase)),
        ("ctrl+plus", AppCommand::FontSize(FontSizeAction::Increase)),
        (
            "ctrl+shift+plus",
            AppCommand::FontSize(FontSizeAction::Increase),
        ),
        ("ctrl+-", AppCommand::FontSize(FontSizeAction::Decrease)),
        ("ctrl+0", AppCommand::FontSize(FontSizeAction::Reset)),
        ("ctrl+shift+f", AppCommand::Search(SearchAction::Find)),
        ("ctrl+shift+g", AppCommand::Search(SearchAction::FindNext)),
        (
            "ctrl+shift+h",
            AppCommand::Search(SearchAction::FindPrevious),
        ),
        (
            "shift+arrowleft",
            AppCommand::CopyMode(CopyModeAction::Extend(CopyDirection::Left)),
        ),
        (
            "shift+arrowright",
            AppCommand::CopyMode(CopyModeAction::Extend(CopyDirection::Right)),
        ),
        (
            "shift+arrowup",
            AppCommand::CopyMode(CopyModeAction::Extend(CopyDirection::Up)),
        ),
        (
            "shift+arrowdown",
            AppCommand::CopyMode(CopyModeAction::Extend(CopyDirection::Down)),
        ),
        (
            "shift+pageup",
            AppCommand::ScrollViewport(ViewportScroll::PageUp),
        ),
        (
            "shift+pagedown",
            AppCommand::ScrollViewport(ViewportScroll::PageDown),
        ),
        (
            "shift+home",
            AppCommand::ScrollViewport(ViewportScroll::Top),
        ),
        (
            "shift+end",
            AppCommand::ScrollViewport(ViewportScroll::Bottom),
        ),
        // Ghostty 1.4.0 moved `jump_to_prompt` here from ctrl+shift+page_up/
        // page_down, which now move the tab.
        ("ctrl+shift+pageup", AppCommand::MoveTab(-1)),
        ("ctrl+shift+pagedown", AppCommand::MoveTab(1)),
        (
            "ctrl+shift+arrowup",
            AppCommand::ScrollViewport(ViewportScroll::PrevPrompt),
        ),
        (
            "ctrl+shift+arrowdown",
            AppCommand::ScrollViewport(ViewportScroll::NextPrompt),
        ),
        (
            "ctrl+alt+arrowleft",
            AppCommand::FocusDirection(Direction::Left),
        ),
        (
            "ctrl+alt+arrowright",
            AppCommand::FocusDirection(Direction::Right),
        ),
        (
            "ctrl+alt+arrowup",
            AppCommand::FocusDirection(Direction::Up),
        ),
        (
            "ctrl+alt+arrowdown",
            AppCommand::FocusDirection(Direction::Down),
        ),
        (
            "super+ctrl+shift+arrowleft",
            AppCommand::ResizeSplit(Direction::Left),
        ),
        (
            "super+ctrl+shift+arrowright",
            AppCommand::ResizeSplit(Direction::Right),
        ),
        (
            "super+ctrl+shift+arrowup",
            AppCommand::ResizeSplit(Direction::Up),
        ),
        (
            "super+ctrl+shift+arrowdown",
            AppCommand::ResizeSplit(Direction::Down),
        ),
        ("super+ctrl+shift+plus", AppCommand::EqualizeSplits),
        ("ctrl+shift+enter", AppCommand::ToggleSplitZoom),
        ("ctrl+enter", AppCommand::ToggleFullscreen),
        ("ctrl+shift+p", AppCommand::ToggleCommandPalette),
        ("ctrl+shift+s", AppCommand::ToggleSidebar),
        // Not `ctrl+shift+o` as macOS's `cmd+shift+o` would map: that is
        // Split Right here.
        ("ctrl+shift+l", AppCommand::ToggleTabOverview),
        ("ctrl+,", AppCommand::Preferences),
        ("ctrl+shift+,", AppCommand::ReloadConfig),
        ("ctrl+shift+<", AppCommand::ReloadConfig),
        // Not `ctrl+shift+t` as on macOS (that is New Tab here); see
        // `noa_config::DEFAULT_SCRATCH_TERMINAL_KEY`.
        ("ctrl+shift+d", AppCommand::ToggleScratchTerminal),
        // In-app only: there is no global-hotkey backend off macOS (see
        // `noa_config::DEFAULT_QUICK_TERMINAL_HOTKEY`).
        ("ctrl+shift+b", AppCommand::ToggleQuickTerminal),
        // floating-panes REQ-018.
        ("ctrl+shift+y", AppCommand::Float(FloatAction::New)),
        ("ctrl+shift+i", AppCommand::Float(FloatAction::ToggleFocus)),
    ]
}

impl KeybindEngine {
    pub(crate) fn from_config(
        configs: &[KeybindConfig],
        sidebar_hotkey: Option<&str>,
    ) -> (Self, Vec<String>) {
        let mut engine = Self::default();
        let mut diagnostics = Vec::new();

        // `sidebar-hotkey` rebinds `ToggleSidebar` as a plain in-app chord —
        // it is deliberately NOT a system-wide hotkey (a global grab would
        // steal the chord, e.g. ⇧⌘S "Save As…", from every other app).
        // Applied before the `keybind` entries so explicit keybinds still
        // win; the empty sentinel (`none`) keeps the default binding, since
        // it only ever disabled the former global registration.
        if let Some(spec) = sidebar_hotkey
            && !spec.trim().is_empty()
        {
            match KeyTrigger::parse(spec) {
                // Reject chords already serving another command — the fixed
                // native-menu key equivalents mirror these defaults, and
                // AppKit dispatches menu accelerators before winit sees the
                // keypress, so silently stealing e.g. cmd+t would leave the
                // "New Tab" menu item winning over the sidebar anyway.
                // `cmd+,` is reserved menu-side only (Preferences has no
                // engine binding).
                Ok(trigger) => {
                    let conflict = engine
                        .bindings
                        .iter()
                        .find(|binding| {
                            binding.trigger.overlaps(&trigger)
                                && binding.command != AppCommand::ToggleSidebar
                        })
                        .map(|binding| binding.command.action_name())
                        .or_else(|| {
                            let preferences =
                                KeyTrigger::parse("cmd+,").expect("reserved chord should parse");
                            trigger
                                .overlaps(&preferences)
                                .then_some("preferences (app menu)".into())
                        });
                    if let Some(taken_by) = conflict {
                        diagnostics.push(format!(
                            "sidebar-hotkey `{spec}` conflicts with `{taken_by}`; value ignored"
                        ));
                    } else {
                        engine
                            .bindings
                            .retain(|binding| binding.command != AppCommand::ToggleSidebar);
                        engine.bindings.push(KeyBinding {
                            trigger,
                            command: AppCommand::ToggleSidebar,
                        });
                    }
                }
                Err(error) => diagnostics.push(format!(
                    "invalid sidebar-hotkey `{spec}`: {error}; value ignored"
                )),
            }
        }

        for config in configs {
            match config {
                KeybindConfig::Clear => engine.bindings.clear(),
                KeybindConfig::Unbind { trigger } => match KeyTrigger::parse(trigger) {
                    Ok(trigger) => engine.remove_trigger(&trigger),
                    Err(error) => diagnostics.push(format!(
                        "invalid keybind `{}`: {error}; value ignored",
                        config.config_value()
                    )),
                },
                KeybindConfig::Bind { trigger, action } => {
                    let Some(command) = command_from_keybind_action(action) else {
                        diagnostics.push(format!(
                            "unknown keybind action `{action}` in `{}`; value ignored",
                            config.config_value()
                        ));
                        continue;
                    };
                    let trigger = match KeyTrigger::parse(trigger) {
                        Ok(trigger) => trigger,
                        Err(error) => {
                            diagnostics.push(format!(
                                "invalid keybind `{}`: {error}; value ignored",
                                config.config_value()
                            ));
                            continue;
                        }
                    };
                    engine.remove_trigger(&trigger);
                    engine.bindings.push(KeyBinding { trigger, command });
                }
            }
        }

        (engine, diagnostics)
    }

    /// [`Self::from_config`] without a `sidebar-hotkey` override, for tests
    /// exercising only the `keybind` entries.
    #[cfg(test)]
    pub(crate) fn from_config_test(configs: &[KeybindConfig]) -> (Self, Vec<String>) {
        Self::from_config(configs, None)
    }

    pub(crate) fn resolve(&self, logical_key: &Key, mods: ModifiersState) -> Option<AppCommand> {
        self.bindings
            .iter()
            .find(|binding| binding.trigger.matches(logical_key, mods))
            .map(|binding| binding.command)
    }

    /// The chord text (e.g. `"cmd+shift+p"`) of the first binding for
    /// `command`, or `None` when it is unbound. Reverse of [`Self::resolve`],
    /// used for the command palette's keybind hints (R-4) — the engine stays
    /// the single source of truth rather than a duplicated hint table.
    /// "First" is deterministic: bindings keep their `default()` order.
    pub(crate) fn chord_for(&self, command: AppCommand) -> Option<String> {
        self.bindings
            .iter()
            .find(|binding| binding.command == command)
            .map(|binding| binding.trigger.to_string())
    }

    /// `(chord, action-name)` pairs for every binding, in `default()` order.
    /// Backs the `+list-keybinds` CLI action (cli.rs); like
    /// [`Self::chord_for`], the engine stays the single source of truth for
    /// the effective binding set.
    pub(crate) fn list(&self) -> Vec<(String, std::borrow::Cow<'static, str>)> {
        self.bindings
            .iter()
            .map(|binding| (binding.trigger.to_string(), binding.command.action_name()))
            .collect()
    }

    /// Apply `scratch-terminal-key` (scratch-terminal R1): rebind
    /// `ToggleScratchTerminal` to `spec`, mirroring `sidebar-hotkey`'s
    /// in-app-only override (not a global hotkey — see
    /// `App::install_global_hotkey_if_needed`, which never touches this
    /// command). `None` leaves the default `cmd+shift+t` binding untouched;
    /// an empty/`none`/`off`/`false` sentinel (already normalized by
    /// `noa-config`) disables the command entirely; an unparseable or
    /// already-taken chord is diagnosed and the existing binding is kept —
    /// except (fix 4) when `spec` is exactly the built-in default chord
    /// (`noa-config`'s `scratch_terminal_key` field defaults to
    /// `Some(DEFAULT_SCRATCH_TERMINAL_KEY)` even when the user never set
    /// `scratch-terminal-key` at all, so this call runs on every
    /// startup/reload regardless): losing that unrequested default to the
    /// user's own explicit `keybind` entry is expected, not misconfiguration,
    /// so it yields silently instead of diagnosing every time.
    pub(crate) fn apply_scratch_terminal_key(&mut self, spec: Option<&str>) -> Vec<String> {
        let mut diagnostics = Vec::new();
        let Some(spec) = spec else {
            return diagnostics;
        };
        if spec.trim().is_empty() {
            self.bindings
                .retain(|binding| binding.command != AppCommand::ToggleScratchTerminal);
            return diagnostics;
        }
        match KeyTrigger::parse(spec) {
            Ok(trigger) => {
                let conflict = self
                    .bindings
                    .iter()
                    .find(|binding| {
                        binding.trigger.overlaps(&trigger)
                            && binding.command != AppCommand::ToggleScratchTerminal
                    })
                    .map(|binding| binding.command.action_name());
                if let Some(taken_by) = conflict {
                    if spec != noa_config::DEFAULT_SCRATCH_TERMINAL_KEY {
                        diagnostics.push(format!(
                            "scratch-terminal-key `{spec}` conflicts with `{taken_by}`; value ignored"
                        ));
                    }
                } else {
                    self.bindings
                        .retain(|binding| binding.command != AppCommand::ToggleScratchTerminal);
                    self.remove_trigger(&trigger);
                    self.bindings.push(KeyBinding {
                        trigger,
                        command: AppCommand::ToggleScratchTerminal,
                    });
                }
            }
            Err(error) => diagnostics.push(format!(
                "invalid scratch-terminal-key `{spec}`: {error}; value ignored"
            )),
        }
        diagnostics
    }

    /// Remove every binding whose trigger can match the same keypress as
    /// `trigger` (`KeyTrigger::overlaps`, not `==`): resolve() returns the
    /// first match, so leaving a merely structurally-different overlapping
    /// binding alive would shadow whatever the caller binds next.
    fn remove_trigger(&mut self, trigger: &KeyTrigger) {
        self.bindings
            .retain(|binding| !binding.trigger.overlaps(trigger));
    }
}

/// Whether `spec` parses as a valid keybind chord (`KeyTrigger::parse`),
/// without normalizing the empty/`none`/`off`/`false` disable sentinel
/// (callers that accept a sentinel check that themselves — see
/// `apply_scratch_terminal_key`). Exposed for the Settings panel's
/// `ScratchTerminalKey` row (kaizen item 3), which needs to validate
/// free-typed chord text the same way `noa-config`'s parser and this
/// module's own `apply_scratch_terminal_key` do, without duplicating the
/// trigger grammar in `theme_settings`.
pub(crate) fn is_valid_keybind_chord(spec: &str) -> bool {
    KeyTrigger::parse(spec).is_ok()
}

/// The closed `perform action` set for the AppleScript bridge (applescript
/// R-8/L2): only these action names are accepted; everything else yields
/// `errAEEventNotHandled`. Reuses [`AppCommand`] variants (no new commands),
/// deliberately narrower than the keybind vocabulary so scripting cannot reach
/// commands outside the ratified table.
pub(crate) fn command_from_applescript_action(action: &str) -> Option<AppCommand> {
    match action {
        "new_tab" => Some(AppCommand::NewTab),
        "new_window" => Some(AppCommand::NewWindow),
        "new_split:right" => Some(AppCommand::NewSplitRight),
        "new_split:left" => Some(AppCommand::NewSplitLeft),
        "new_split:up" => Some(AppCommand::NewSplitUp),
        "new_split:down" => Some(AppCommand::NewSplitDown),
        "close_tab" => Some(AppCommand::CloseTab),
        "close_window" => Some(AppCommand::CloseWindow),
        "next_tab" => Some(AppCommand::NextTab),
        "previous_tab" => Some(AppCommand::PrevTab),
        "toggle_fullscreen" => Some(AppCommand::ToggleFullscreen),
        "copy_to_clipboard" => Some(AppCommand::Copy),
        "paste_from_clipboard" => Some(AppCommand::Paste),
        "reload_config" => Some(AppCommand::ReloadConfig),
        "quit" => Some(AppCommand::Quit),
        _ => action
            .strip_prefix("goto_tab:")
            .and_then(|index| index.parse::<usize>().ok())
            .filter(|index| (1..=9).contains(index))
            .map(AppCommand::SelectTab),
    }
}

pub(crate) fn command_from_keybind_action(action: &str) -> Option<AppCommand> {
    let action = action.trim();
    AppCommand::from_action_name(action)
        .or_else(|| AppCommand::from_action_name(&action.replace('_', "-")))
        .or_else(|| ghostty_action_alias(action))
}

fn ghostty_action_alias(action: &str) -> Option<AppCommand> {
    match action {
        "new_tab" => Some(AppCommand::NewTab),
        "new_window" => Some(AppCommand::NewWindow),
        "close_tab" | "close_surface" => Some(AppCommand::CloseTab),
        "move_tab_to_new_window" => Some(AppCommand::MoveTabToNewWindow),
        "close_window" => Some(AppCommand::CloseWindow),
        "quit" => Some(AppCommand::Quit),
        "copy_to_clipboard" => Some(AppCommand::Copy),
        "paste_from_clipboard" => Some(AppCommand::Paste),
        "send_selection_to_pane" => Some(AppCommand::SendSelectionToPane),
        "clear_screen" | "clear_terminal" => Some(AppCommand::Terminal(TerminalAction::Clear)),
        "select_all" => Some(AppCommand::Terminal(TerminalAction::SelectAll)),
        "increase_font_size" => Some(AppCommand::FontSize(FontSizeAction::Increase)),
        "decrease_font_size" => Some(AppCommand::FontSize(FontSizeAction::Decrease)),
        "reset_font_size" => Some(AppCommand::FontSize(FontSizeAction::Reset)),
        "find" => Some(AppCommand::Search(SearchAction::Find)),
        "find_next" => Some(AppCommand::Search(SearchAction::FindNext)),
        "find_previous" => Some(AppCommand::Search(SearchAction::FindPrevious)),
        "jump_to_prompt:-1" => Some(AppCommand::ScrollViewport(ViewportScroll::PrevPrompt)),
        "jump_to_prompt:1" => Some(AppCommand::ScrollViewport(ViewportScroll::NextPrompt)),
        "scroll_to_top" => Some(AppCommand::ScrollViewport(ViewportScroll::Top)),
        "scroll_to_bottom" => Some(AppCommand::ScrollViewport(ViewportScroll::Bottom)),
        "scroll_page_up" => Some(AppCommand::ScrollViewport(ViewportScroll::PageUp)),
        "scroll_page_down" => Some(AppCommand::ScrollViewport(ViewportScroll::PageDown)),
        "copy_mode" => Some(AppCommand::CopyMode(CopyModeAction::CursorOnly)),
        "copy_mode:left" | "copy_mode_extend_left" => Some(AppCommand::CopyMode(
            CopyModeAction::Extend(CopyDirection::Left),
        )),
        "copy_mode:right" | "copy_mode_extend_right" => Some(AppCommand::CopyMode(
            CopyModeAction::Extend(CopyDirection::Right),
        )),
        "copy_mode:up" | "copy_mode_extend_up" => Some(AppCommand::CopyMode(
            CopyModeAction::Extend(CopyDirection::Up),
        )),
        "copy_mode:down" | "copy_mode_extend_down" => Some(AppCommand::CopyMode(
            CopyModeAction::Extend(CopyDirection::Down),
        )),
        "copy_mode:line" => Some(AppCommand::CopyMode(CopyModeAction::SelectLine)),
        "new_split:left" => Some(AppCommand::NewSplitLeft),
        "new_split:right" => Some(AppCommand::NewSplitRight),
        "new_split:up" => Some(AppCommand::NewSplitUp),
        "new_split:down" => Some(AppCommand::NewSplitDown),
        "focus_split:left" | "goto_split:left" => Some(AppCommand::FocusDirection(Direction::Left)),
        "focus_split:right" | "goto_split:right" => {
            Some(AppCommand::FocusDirection(Direction::Right))
        }
        "focus_split:up" | "goto_split:up" => Some(AppCommand::FocusDirection(Direction::Up)),
        "focus_split:down" | "goto_split:down" => Some(AppCommand::FocusDirection(Direction::Down)),
        "resize_split:left" => Some(AppCommand::ResizeSplit(Direction::Left)),
        "resize_split:right" => Some(AppCommand::ResizeSplit(Direction::Right)),
        "resize_split:up" => Some(AppCommand::ResizeSplit(Direction::Up)),
        "resize_split:down" => Some(AppCommand::ResizeSplit(Direction::Down)),
        "equalize_splits" => Some(AppCommand::EqualizeSplits),
        "toggle_split_zoom" => Some(AppCommand::ToggleSplitZoom),
        "toggle_tab_overview" | "toggle_session_overview" => Some(AppCommand::ToggleTabOverview),
        "toggle_fullscreen" => Some(AppCommand::ToggleFullscreen),
        "next_tab" => Some(AppCommand::NextTab),
        "previous_tab" | "prev_tab" => Some(AppCommand::PrevTab),
        "prompt_surface_title" | "set_tab_title" => Some(AppCommand::SetTabTitle),
        "toggle_command_palette" => Some(AppCommand::ToggleCommandPalette),
        "toggle_quick_terminal" => Some(AppCommand::ToggleQuickTerminal),
        "toggle_scratch_terminal" => Some(AppCommand::ToggleScratchTerminal),
        "toggle_secure_keyboard_entry" => Some(AppCommand::ToggleSecureKeyboardEntry),
        "toggle_background_opacity" => Some(AppCommand::ToggleBackgroundOpacity),
        "open_config" | "open_config:os_open" => Some(AppCommand::EditConfigFile),
        "open_config:new_window" => Some(AppCommand::EditConfigFileInNewWindow),
        "toggle_sidebar" => Some(AppCommand::ToggleSidebar),
        "toggle_auto_approve" => Some(AppCommand::ToggleAutoApprove),
        "toggle_ember" => Some(AppCommand::ToggleEmber),
        // Legacy: the combined overlay's Ghostty-style action name. Kept as
        // an alias for `OpenThemePicker` (the theme-picker half) so existing
        // user keybind configs keep working after the split (DEC-1).
        "open_theme_settings" | "open_theme" => Some(AppCommand::OpenThemePicker),
        "open_settings" => Some(AppCommand::OpenSettings),
        _ => action
            .strip_prefix("goto_tab:")
            .and_then(|index| index.parse::<usize>().ok())
            .filter(|index| (1..=9).contains(index))
            .map(AppCommand::SelectTab)
            .or_else(|| {
                action
                    .strip_prefix("move_tab:")
                    .and_then(|amount| amount.parse::<isize>().ok())
                    .map(AppCommand::MoveTab)
            }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use winit::keyboard::{Key, ModifiersState};

    /// floating-panes TC-027 (a): the float defaults share a chord with no
    /// other default binding.
    #[test]
    fn tc_027_float_default_chords_clash_with_no_other_default() {
        let engine = KeybindEngine::default();
        let floats: Vec<&KeyBinding> = engine
            .bindings
            .iter()
            .filter(|binding| matches!(binding.command, AppCommand::Float(_)))
            .collect();
        assert_eq!(floats.len(), 2);
        for float in floats {
            let clashes: Vec<AppCommand> = engine
                .bindings
                .iter()
                .filter(|other| other.command != float.command)
                .filter(|other| other.trigger.overlaps(&float.trigger))
                .map(|other| other.command)
                .collect();
            assert!(
                clashes.is_empty(),
                "{:?} clashes with {clashes:?}",
                float.command
            );
        }
    }

    // Asserts the macOS (Command-based) default chords.
    #[cfg(target_os = "macos")]
    #[test]
    fn configured_keybinds_override_unbind_and_clear_in_order() {
        let (engine, diagnostics) = KeybindEngine::from_config_test(&[
            KeybindConfig::Bind {
                trigger: "cmd+t".to_string(),
                action: "new_window".to_string(),
            },
            KeybindConfig::Unbind {
                trigger: "cmd+w".to_string(),
            },
            KeybindConfig::Bind {
                trigger: "cmd+i".to_string(),
                action: "prompt_surface_title".to_string(),
            },
        ]);
        assert!(diagnostics.is_empty(), "{diagnostics:?}");

        assert_eq!(
            engine.resolve(&Key::Character("t".into()), ModifiersState::SUPER),
            Some(AppCommand::NewWindow)
        );
        assert_eq!(
            engine.resolve(&Key::Character("w".into()), ModifiersState::SUPER),
            None
        );
        assert_eq!(
            engine.resolve(&Key::Character("i".into()), ModifiersState::SUPER),
            Some(AppCommand::SetTabTitle)
        );

        let (engine, diagnostics) = KeybindEngine::from_config_test(&[
            KeybindConfig::Clear,
            KeybindConfig::Bind {
                trigger: "cmd+i".to_string(),
                action: "tab.set-title".to_string(),
            },
        ]);
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        assert_eq!(
            engine.resolve(&Key::Character("t".into()), ModifiersState::SUPER),
            None
        );
        assert_eq!(
            engine.list(),
            vec![("cmd+i".to_string(), AppCommand::SetTabTitle.action_name())]
        );
    }

    // Asserts the macOS (Command-based) default chords.
    #[cfg(target_os = "macos")]
    #[test]
    fn invalid_configured_keybinds_do_not_remove_existing_bindings() {
        let (engine, diagnostics) = KeybindEngine::from_config_test(&[
            KeybindConfig::Bind {
                trigger: "cmd+t".to_string(),
                action: "no.such.action".to_string(),
            },
            KeybindConfig::Bind {
                trigger: "cmd+not-a-key".to_string(),
                action: "window.new".to_string(),
            },
            KeybindConfig::Unbind {
                trigger: "cmd+not-a-key".to_string(),
            },
        ]);

        assert_eq!(diagnostics.len(), 3, "{diagnostics:?}");
        assert_eq!(
            engine.resolve(&Key::Character("t".into()), ModifiersState::SUPER),
            Some(AppCommand::NewTab)
        );
    }

    // Asserts the macOS (Command-based) default chords.
    #[cfg(target_os = "macos")]
    #[test]
    fn grave_aliases_bind_quick_terminal() {
        for trigger in ["cmd+grave", "cmd+backtick", "cmd+`"] {
            let (engine, diagnostics) = KeybindEngine::from_config_test(&[
                KeybindConfig::Clear,
                KeybindConfig::Bind {
                    trigger: trigger.to_string(),
                    action: "quick-terminal.toggle".to_string(),
                },
            ]);

            assert!(diagnostics.is_empty(), "{trigger}: {diagnostics:?}");
            assert_eq!(
                engine.resolve(&Key::Character("`".into()), ModifiersState::SUPER),
                Some(AppCommand::ToggleQuickTerminal),
                "{trigger} should bind Cmd+`"
            );
            assert_eq!(
                engine.list(),
                vec![(
                    "cmd+grave".to_string(),
                    AppCommand::ToggleQuickTerminal.action_name()
                )]
            );
        }
    }

    // AC-33 (R-24): the default engine resolves `cmd+shift+,` to
    // `OpenThemePicker`.
    // Asserts the macOS (Command-based) default chords.
    #[cfg(target_os = "macos")]
    #[test]
    fn default_engine_binds_cmd_shift_comma_to_open_theme_picker() {
        let engine = KeybindEngine::default();
        assert_eq!(
            engine.resolve(
                &Key::Character(",".into()),
                ModifiersState::SUPER | ModifiersState::SHIFT
            ),
            Some(AppCommand::OpenThemePicker)
        );
    }

    // DEC-1: a config keybind still using the pre-split combined overlay's
    // action name (Ghostty-style `open_theme_settings`, or its dotted
    // `theme-settings.open` id) keeps binding — to the theme-picker half,
    // since that's what the old combined overlay opened focused on.
    #[test]
    fn legacy_combined_overlay_action_names_alias_to_open_theme_picker() {
        for action in ["open_theme_settings", "theme-settings.open"] {
            let (engine, diagnostics) = KeybindEngine::from_config_test(&[
                KeybindConfig::Clear,
                KeybindConfig::Bind {
                    trigger: "cmd+shift+t".to_string(),
                    action: action.to_string(),
                },
            ]);
            assert!(diagnostics.is_empty(), "{action}: {diagnostics:?}");
            assert_eq!(
                engine.resolve(
                    &Key::Character("t".into()),
                    ModifiersState::SUPER | ModifiersState::SHIFT
                ),
                Some(AppCommand::OpenThemePicker),
                "{action} should still bind"
            );
        }
    }

    // `sidebar-hotkey` is an in-app rebind of `ToggleSidebar`, not a global
    // hotkey: the configured chord resolves, the default `cmd+shift+s` stops
    // resolving, and explicit `keybind` entries still win over it.
    #[test]
    fn sidebar_hotkey_rebinds_toggle_sidebar() {
        let (engine, diagnostics) = KeybindEngine::from_config(&[], Some("cmd+alt+b"));
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        assert_eq!(
            engine.resolve(
                &Key::Character("b".into()),
                ModifiersState::SUPER | ModifiersState::ALT
            ),
            Some(AppCommand::ToggleSidebar)
        );
        assert_eq!(
            engine.resolve(
                &Key::Character("s".into()),
                ModifiersState::SUPER | ModifiersState::SHIFT
            ),
            None
        );

        // Explicit keybind entries apply after (and thus override) the
        // sidebar-hotkey rebind.
        let (engine, diagnostics) = KeybindEngine::from_config(
            &[KeybindConfig::Bind {
                trigger: "cmd+alt+b".to_string(),
                action: "window.new".to_string(),
            }],
            Some("cmd+alt+b"),
        );
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        assert_eq!(
            engine.resolve(
                &Key::Character("b".into()),
                ModifiersState::SUPER | ModifiersState::ALT
            ),
            Some(AppCommand::NewWindow)
        );
    }

    // Chords written in the global-hotkey syntax (`macos_hotkey::parse_hotkey`
    // aliases: semicolon/backslash/tab/space/escape/JIS keys …) stay valid
    // now that sidebar-hotkey parses through KeyTrigger — a pre-existing
    // config value must keep replacing the default chord.
    #[test]
    fn sidebar_hotkey_accepts_global_hotkey_chord_aliases() {
        for spec in [
            "cmd+semicolon",
            "cmd+backslash",
            "cmd+tab",
            "cmd+space",
            "cmd+escape",
            "cmd+jis-yen",
            "cmd+intl-ro",
        ] {
            let (engine, diagnostics) = KeybindEngine::from_config(&[], Some(spec));
            assert!(diagnostics.is_empty(), "{spec}: {diagnostics:?}");
            // The default chord is replaced, and the engine reports an
            // effective ToggleSidebar chord (what the menu accelerator uses).
            assert_eq!(
                engine.resolve(
                    &Key::Character("s".into()),
                    ModifiersState::SUPER | ModifiersState::SHIFT
                ),
                None,
                "{spec}"
            );
            assert!(
                engine.chord_for(AppCommand::ToggleSidebar).is_some(),
                "{spec}"
            );
        }

        let (engine, diagnostics) = KeybindEngine::from_config(&[], Some("cmd+semicolon"));
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        assert_eq!(
            engine.resolve(&Key::Character(";".into()), ModifiersState::SUPER),
            Some(AppCommand::ToggleSidebar)
        );
    }

    // A sidebar-hotkey chord already serving another command is rejected
    // (diagnosed, defaults kept): the fixed native-menu accelerators mirror
    // those defaults and AppKit dispatches them before winit, so the other
    // command's menu item would win over the sidebar anyway.
    // Asserts the macOS (Command-based) default chords.
    #[cfg(target_os = "macos")]
    #[test]
    fn sidebar_hotkey_conflicting_with_another_binding_is_rejected() {
        for spec in ["cmd+t", "cmd+,"] {
            let (engine, diagnostics) = KeybindEngine::from_config(&[], Some(spec));
            assert_eq!(diagnostics.len(), 1, "{spec}: {diagnostics:?}");
            assert!(diagnostics[0].contains("conflicts with"), "{diagnostics:?}");
            // Both the stolen chord's owner and the sidebar default survive.
            assert_eq!(
                engine.resolve(
                    &Key::Character("s".into()),
                    ModifiersState::SUPER | ModifiersState::SHIFT
                ),
                Some(AppCommand::ToggleSidebar),
                "{spec}"
            );
        }
        let (engine, _) = KeybindEngine::from_config(&[], Some("cmd+t"));
        assert_eq!(
            engine.resolve(&Key::Character("t".into()), ModifiersState::SUPER),
            Some(AppCommand::NewTab)
        );
    }

    // `cmd+backslash` keeps matching every logical key the retired global
    // hotkey covered physically: ANSI `\`, JIS Yen (`¥`), and JIS Ro (`_`).
    #[test]
    fn sidebar_hotkey_backslash_matches_jis_key_variants() {
        let (engine, diagnostics) = KeybindEngine::from_config(&[], Some("cmd+backslash"));
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        for logical in ["\\", "¥", "_"] {
            assert_eq!(
                engine.resolve(&Key::Character(logical.into()), ModifiersState::SUPER),
                Some(AppCommand::ToggleSidebar),
                "{logical}"
            );
        }
    }

    // Conflict detection and dedup use the runtime match relation
    // (`KeyTrigger::overlaps`), not structural equality: a chord that only
    // *matches* an existing default (cmd+shift+{ vs cmd+shift+[) is still a
    // conflict, and a later explicit keybind on a JIS alternate (`cmd+jis-yen`
    // vs an earlier `cmd+backslash`) still removes the binding it would
    // otherwise shadow.
    // Asserts the macOS (Command-based) default chords.
    #[cfg(target_os = "macos")]
    #[test]
    fn trigger_overlap_governs_conflicts_and_overrides() {
        // cmd+shift+{ would always lose to the default cmd+shift+[ (PrevTab)
        // at resolve time, so it is rejected like a structural conflict.
        for spec in ["cmd+shift+{", "cmd+shift+}"] {
            let (engine, diagnostics) = KeybindEngine::from_config(&[], Some(spec));
            assert_eq!(diagnostics.len(), 1, "{spec}: {diagnostics:?}");
            assert!(diagnostics[0].contains("conflicts with"), "{diagnostics:?}");
            assert_eq!(
                engine.resolve(
                    &Key::Character("s".into()),
                    ModifiersState::SUPER | ModifiersState::SHIFT
                ),
                Some(AppCommand::ToggleSidebar),
                "{spec}"
            );
        }

        // A later explicit keybind on cmd+jis-yen replaces the earlier
        // overlapping cmd+backslash sidebar binding (explicit entries win).
        let (engine, diagnostics) = KeybindEngine::from_config(
            &[KeybindConfig::Bind {
                trigger: "cmd+jis-yen".to_string(),
                action: "window.new".to_string(),
            }],
            Some("cmd+backslash"),
        );
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        assert_eq!(
            engine.resolve(&Key::Character("¥".into()), ModifiersState::SUPER),
            Some(AppCommand::NewWindow)
        );
        // The whole overlapping backslash binding is gone (dedup and runtime
        // matching share one equivalence — no partial physical-candidate
        // split), so the ANSI key no longer resolves to the sidebar either.
        assert_eq!(
            engine.resolve(&Key::Character("\\".into()), ModifiersState::SUPER),
            None
        );
    }

    // Regression guard for the "勝手にSearchモード" bug: a focus transition
    // (native-tab close on ⌘W) can eat the Cmd-up event, leaving the app's
    // stored modifiers stuck holding SUPER. The fix resets them to empty on
    // focus loss. This locks the resolution semantics that reset relies on —
    // a plain `f` under the reset (empty) modifiers must NOT resolve to
    // Search/Find, while a live SUPER still does.
    // Asserts the macOS (Command-based) default chords.
    #[cfg(target_os = "macos")]
    #[test]
    fn plain_f_with_reset_modifiers_does_not_resolve_to_find() {
        let engine = KeybindEngine::default();
        assert_eq!(
            engine.resolve(&Key::Character("f".into()), ModifiersState::empty()),
            None,
            "plain f with reset (empty) modifiers must not trigger Search/Find"
        );
        assert_eq!(
            engine.resolve(&Key::Character("f".into()), ModifiersState::SUPER),
            Some(AppCommand::Search(SearchAction::Find)),
            "cmd+f with live SUPER must still trigger Search/Find"
        );
    }

    // scratch-terminal R1: the default engine binds `cmd+shift+t` to
    // `ToggleScratchTerminal` out of the box.
    // Asserts the macOS (Command-based) default chords.
    #[cfg(target_os = "macos")]
    #[test]
    fn default_engine_binds_cmd_shift_t_to_toggle_scratch_terminal() {
        let engine = KeybindEngine::default();
        assert_eq!(
            engine.resolve(
                &Key::Character("t".into()),
                ModifiersState::SUPER | ModifiersState::SHIFT
            ),
            Some(AppCommand::ToggleScratchTerminal)
        );
    }

    // AC-2: `scratch-terminal-key = ""` (already normalized by noa-config to
    // the empty sentinel) disables the command outright — no chord resolves
    // to it, so the key falls through to the pty.
    #[test]
    fn scratch_terminal_key_empty_sentinel_disables_command() {
        let mut engine = KeybindEngine::default();
        let diagnostics = engine.apply_scratch_terminal_key(Some(""));
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        assert_eq!(
            engine.resolve(
                &Key::Character("t".into()),
                ModifiersState::SUPER | ModifiersState::SHIFT
            ),
            None
        );
    }

    // A configured chord replaces the default one-for-one: the new chord
    // resolves, the old default stops resolving, and re-applying the same
    // spec is idempotent (no duplicate bindings).
    #[test]
    fn scratch_terminal_key_rebinds_to_configured_chord() {
        let mut engine = KeybindEngine::default();
        let diagnostics = engine.apply_scratch_terminal_key(Some("cmd+shift+u"));
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        assert_eq!(
            engine.resolve(
                &Key::Character("u".into()),
                ModifiersState::SUPER | ModifiersState::SHIFT
            ),
            Some(AppCommand::ToggleScratchTerminal)
        );
        assert_eq!(
            engine.resolve(
                &Key::Character("t".into()),
                ModifiersState::SUPER | ModifiersState::SHIFT
            ),
            None
        );

        let diagnostics = engine.apply_scratch_terminal_key(Some("cmd+shift+u"));
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        assert_eq!(
            engine
                .bindings
                .iter()
                .filter(|b| b.command == AppCommand::ToggleScratchTerminal)
                .count(),
            1
        );
    }

    // A chord already serving another command is rejected (diagnosed,
    // default kept) — same policy as `sidebar-hotkey`.
    // Asserts the macOS (Command-based) default chords.
    #[cfg(target_os = "macos")]
    #[test]
    fn scratch_terminal_key_conflicting_with_another_binding_is_rejected() {
        let mut engine = KeybindEngine::default();
        let diagnostics = engine.apply_scratch_terminal_key(Some("cmd+w"));
        assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
        assert!(diagnostics[0].contains("conflicts with"), "{diagnostics:?}");
        assert_eq!(
            engine.resolve(
                &Key::Character("t".into()),
                ModifiersState::SUPER | ModifiersState::SHIFT
            ),
            Some(AppCommand::ToggleScratchTerminal)
        );
    }

    // Fix 4: the *unrequested* default chord (`scratch_terminal_key` resolves
    // to `Some(DEFAULT_SCRATCH_TERMINAL_KEY)` even when the user never set
    // `scratch-terminal-key`) losing to the user's own explicit `keybind`
    // entry must not warn on every startup/reload.
    #[test]
    fn scratch_terminal_key_default_conflicting_with_explicit_keybind_yields_silently() {
        let (mut engine, diagnostics) = KeybindEngine::from_config_test(&[KeybindConfig::Bind {
            trigger: "cmd+shift+t".to_string(),
            action: "window.new".to_string(),
        }]);
        assert!(diagnostics.is_empty(), "{diagnostics:?}");

        let diagnostics =
            engine.apply_scratch_terminal_key(Some(noa_config::DEFAULT_SCRATCH_TERMINAL_KEY));
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        assert_eq!(
            engine.resolve(
                &Key::Character("t".into()),
                ModifiersState::SUPER | ModifiersState::SHIFT
            ),
            Some(AppCommand::NewWindow),
            "the user's explicit rebind must win over the unrequested default"
        );
    }

    // `None` (no config override) leaves the default binding untouched.
    // Asserts the macOS (Command-based) default chords.
    #[cfg(target_os = "macos")]
    #[test]
    fn scratch_terminal_key_none_keeps_default_binding() {
        let mut engine = KeybindEngine::default();
        let diagnostics = engine.apply_scratch_terminal_key(None);
        assert!(diagnostics.is_empty());
        assert_eq!(
            engine.resolve(
                &Key::Character("t".into()),
                ModifiersState::SUPER | ModifiersState::SHIFT
            ),
            Some(AppCommand::ToggleScratchTerminal)
        );
    }

    // The empty sentinel (`sidebar-hotkey = none`) keeps the default
    // `cmd+shift+s` binding; an unparseable chord is diagnosed and ignored.
    // Asserts the macOS (Command-based) default chords.
    #[cfg(target_os = "macos")]
    #[test]
    fn sidebar_hotkey_empty_or_invalid_keeps_default_binding() {
        for spec in ["", "cmd+not-a-key"] {
            let (engine, diagnostics) = KeybindEngine::from_config(&[], Some(spec));
            assert_eq!(diagnostics.len(), usize::from(!spec.is_empty()), "{spec}");
            assert_eq!(
                engine.resolve(
                    &Key::Character("s".into()),
                    ModifiersState::SUPER | ModifiersState::SHIFT
                ),
                Some(AppCommand::ToggleSidebar),
                "{spec}"
            );
        }
    }
}
