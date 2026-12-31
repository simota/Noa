use super::SpawnCommand;
#[cfg(test)]
use super::keybind::KeybindEngine;
use crate::split_tree::Direction;
use noa_grid::CopyDirection;
#[cfg(test)]
use winit::keyboard::{Key, ModifiersState};

/// Commands handled by the application layer rather than the pty.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppCommand {
    About,
    Preferences,
    /// R-23: the pre-R-22 behavior of `Preferences` (open the raw config
    /// file in the user's external editor), kept reachable as its own
    /// command once `Preferences` itself is redirected to the GUI settings
    /// overlay (`open_config_file()`, same as before — no behavior change,
    /// just a new command identity so both are independently reachable).
    EditConfigFile,
    /// Ghostty's `open_config:new_window`: edit the config file with
    /// `$VISUAL` or `$EDITOR` in a new window (GTK only in Ghostty, so off
    /// macOS here; on macOS it opens the file like [`Self::EditConfigFile`]).
    EditConfigFileInNewWindow,
    ReloadConfig,
    Copy,
    Paste,
    /// Start the config-backed remote pane discovery/attach flow. The only
    /// connection-UX entry in v1; deliberately has no default keybinding or
    /// native menu item.
    AttachRemote,
    OpenRemoteDevices,
    SendSelectionToPane,
    ExportScrollback,
    PipeScrollbackToPager,
    /// Drop the record restored from a persisted snapshot, leaving the live
    /// session untouched (`scrollback-persist`).
    DiscardRestoredHistory,
    /// Write this pane's scrollback snapshot now instead of waiting for the
    /// next idle checkpoint (`scrollback-persist`).
    CheckpointScrollback,
    Terminal(TerminalAction),
    FontSize(FontSizeAction),
    Search(SearchAction),
    ScrollViewport(ViewportScroll),
    CopyMode(CopyModeAction),
    NewTab,
    NewWindow,
    NewSplitLeft,
    NewSplitRight,
    NewSplitUp,
    NewSplitDown,
    FocusDirection(Direction),
    ResizeSplit(Direction),
    EqualizeSplits,
    ToggleSplitZoom,
    ToggleTabOverview,
    ToggleFullscreen,
    CloseTab,
    SelectTab(usize),
    NextTab,
    PrevTab,
    /// Ghostty 1.4.0's `move_tab_to_new_window`: move the focused tab out of
    /// its window into a new one of its own. A lone tab already is its own
    /// window, so it does nothing then.
    MoveTabToNewWindow,
    /// Ghostty 1.4.0's `move_tab:N`: move the focused tab N places along its
    /// window's tab bar (negative: towards the start). macOS stops at the
    /// ends, as Ghostty's macOS app does; elsewhere it wraps around, as
    /// Ghostty's GTK app does.
    MoveTab(isize),
    /// Open the "Set Tab Title" prompt for the focused tab (tab-title
    /// REQ-TTL-1). No default chord — Ghostty ships `prompt_surface_title`
    /// unbound too — so it is reached via the palette and the Window menu.
    SetTabTitle,
    CloseWindow,
    Quit,
    ToggleCommandPalette,
    ToggleQuickTerminal,
    /// Toggle the scratch terminal popup (scratch-terminal R1): a single-
    /// instance, use-once-and-discard terminal centered on the focused
    /// window, spawned in the focused pane's cwd. Unlike
    /// [`Self::ToggleQuickTerminal`] this is an in-app-only chord — no global
    /// hotkey — but it does have a View-menu item (kaizen item 1), whose
    /// accelerator tracks the keybind engine's effective chord the same way
    /// [`Self::ToggleSidebar`]'s does.
    ToggleScratchTerminal,
    /// Floating panes (`docs/specs/floating-panes.md` REQ-018).
    Float(FloatAction),
    ToggleSecureKeyboardEntry,
    /// Hold every window's background opaque, or let `background-opacity`
    /// show again (Ghostty's `toggle_background_opacity`, macOS only).
    ToggleBackgroundOpacity,
    ToggleSidebar,
    ToggleAutoApprove,
    /// Show or hide Ember, the pane list in the macOS menu bar, for this
    /// session (`ember` sets the launch state).
    ToggleEmber,
    /// Start the agent dashboard (`widgets/agent-dashboard`) as a program of
    /// its own beside Noa.
    OpenAgentDashboard,
    /// Start the repo browser (`widgets/repo-browser`), the cross-worktree
    /// diff review window, as a program of its own beside Noa.
    OpenRepoBrowser,
    OpenWebPreview,
    OpenMobilePreview,
    /// Start the discussion (`widgets/discussion`), a moderated discussion
    /// between agents running in Noa's panes, as a program of its own beside
    /// Noa.
    OpenDiscussion,
    /// Start the competition (`widgets/competition`), a blind multi-agent
    /// competition with periodic peer reveals and artifact comparison, as a
    /// program of its own beside Noa.
    OpenCompetition,
    /// Start the review (`widgets/review`), a thorough multi-agent review
    /// of a diff, files or a document with blind reviews, cross-examination
    /// and a consolidated report, as a program of its own beside Noa.
    OpenReview,
    /// Start the verify (`widgets/verify`), a multi-agent verification of a
    /// change against acceptance criteria with isolated worktrees and
    /// recorded evidence, as a program of its own beside Noa.
    OpenVerify,
    /// Start the tasks widget (`widgets/tasks`), the repository's local
    /// tasks and GitHub issues in one task list with agent runs, as a program of
    /// its own beside Noa.
    OpenTasks,
    /// Start the scaffold widget (`widgets/scaffold`), the repository's
    /// development assets and registration gaps, as a program of its own
    /// beside Noa.
    OpenScaffold,
    /// Start the development workflow editor (`widgets/workflow`). This is
    /// separate from the agent board's read-only worker delegation graph.
    OpenWorkflow,
    /// Open Ember's persistent conversation and personal-agent requests.
    /// This does not change the menu-bar mascot's visibility.
    OpenEmber,
    /// Browse and preview this worktree's declarative widgets.
    OpenWidgetHost,
    /// Open the shared appearance, text-size and density preferences.
    OpenWidgetSettings,
    /// Start the agent usage window (`widgets/agent-usage`), the limits and
    /// log statistics of the coding agents, as a program of its own beside
    /// Noa.
    OpenAgentUsage,
    /// Open the "Theme" picker half of the split theme-settings overlay
    /// (theme-settings-ui R-1, later split into two overlays). Reachable
    /// only from the command palette — deliberately unbound in
    /// [`KeybindEngine::default`], so it carries no menu id either (mirrors
    /// `SelectTab`'s `menu_id() -> ""`).
    OpenThemePicker,
    /// Open the "Settings" rows half of the split theme-settings overlay.
    /// Reachable from the command palette like [`Self::OpenThemePicker`],
    /// plus (settings-panel-enrichment R-2) a native View-menu item —
    /// deliberately unbound (no accelerator), so it carries no keybind, only
    /// [`Self::OPEN_SETTINGS_MENU_ID`].
    OpenSettings,
    /// Open/close the process-monitor overlay (`docs/specs/panel-metrics-view.md`
    /// FR-1). Reachable only from the command palette — no default keybind
    /// (v1 scope: Open Questions), so it carries no menu id either (mirrors
    /// `SelectTab`'s `menu_id() -> ""`).
    ToggleProcessMonitor,
    NextNotification,
    /// Open the inline rename on the current session's sidebar card (SB-7),
    /// showing the sidebar first when it is hidden.
    RenameSession,
    /// Show the permission panel again after its close button hid it
    /// (PERM-4). macOS only, like the panel.
    ShowApprovalPanel,
    ComposePrompt,
    ReadOutput,
    /// `spawn:<command line>` (a Noa extension): run the command line in the
    /// background. Reachable from `keybind` and `command-palette-entry` only.
    Spawn(SpawnCommand),
}

/// Config-addressable copy-mode entry actions. `CursorOnly` implements the
/// unbound `copy_mode` action; the directional actions power the rebindable
/// direct gestures and extend immediately on entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyModeAction {
    CursorOnly,
    Extend(CopyDirection),
    /// Select the cursor's line; repeated in copy mode, one more line.
    SelectLine,
}

/// Floating-pane commands (`docs/specs/floating-panes.md` L2.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FloatAction {
    New,
    ToggleFocus,
    FocusNext,
    FocusPrevious,
    ToggleCollapse,
    ToggleMaximize,
    CycleAnchor,
}

impl FloatAction {
    pub(crate) const ALL: [Self; 7] = [
        Self::New,
        Self::ToggleFocus,
        Self::FocusNext,
        Self::FocusPrevious,
        Self::ToggleCollapse,
        Self::ToggleMaximize,
        Self::CycleAnchor,
    ];

    const fn action_name(self) -> &'static str {
        match self {
            Self::New => "float.new",
            Self::ToggleFocus => "float.toggle-focus",
            Self::FocusNext => "float.focus-next",
            Self::FocusPrevious => "float.focus-previous",
            Self::ToggleCollapse => "float.toggle-collapse",
            Self::ToggleMaximize => "float.toggle-maximize",
            Self::CycleAnchor => "float.cycle-anchor",
        }
    }
}

/// Terminal-state commands handled by noa instead of sending escape bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalAction {
    Clear,
    ClearScrollback,
    SelectAll,
}

/// Runtime font-size commands for the shared application font state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FontSizeAction {
    Increase,
    Decrease,
    Reset,
}

/// Search commands that can be triggered before a full search UI exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchAction {
    Find,
    FindNext,
    FindPrevious,
    Clear,
}

/// Local scrollback navigation that moves noa's viewport instead of the pty.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewportScroll {
    LineUp,
    LineDown,
    PageUp,
    PageDown,
    Top,
    Bottom,
    /// Jump to the nearest shell-integration prompt above the viewport top.
    PrevPrompt,
    /// Jump to the nearest shell-integration prompt below the viewport top.
    NextPrompt,
}

// Menu identifiers are only consumed by the native macOS menu bar.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
impl AppCommand {
    pub(crate) const ABOUT_MENU_ID: &'static str = "noa.app.about";
    pub(crate) const PREFERENCES_MENU_ID: &'static str = "noa.app.preferences";
    pub(crate) const EDIT_CONFIG_FILE_MENU_ID: &'static str = "noa.app.edit-config-file";
    pub(crate) const OPEN_THEME_PICKER_MENU_ID: &'static str = "noa.app.open-theme-picker";
    pub(crate) const COPY_MENU_ID: &'static str = "noa.edit.copy";
    pub(crate) const PASTE_MENU_ID: &'static str = "noa.edit.paste";
    pub(crate) const SEND_SELECTION_TO_PANE_MENU_ID: &'static str =
        "noa.edit.send-selection-to-pane";
    pub(crate) const EXPORT_SCROLLBACK_MENU_ID: &'static str = "noa.file.export-scrollback";
    pub(crate) const PIPE_SCROLLBACK_TO_PAGER_MENU_ID: &'static str =
        "noa.file.pipe-scrollback-to-pager";
    pub(crate) const TERMINAL_SELECT_ALL_MENU_ID: &'static str = "noa.edit.select-all";
    pub(crate) const SEARCH_FIND_MENU_ID: &'static str = "noa.edit.find";
    pub(crate) const SEARCH_FIND_NEXT_MENU_ID: &'static str = "noa.edit.find-next";
    pub(crate) const SEARCH_FIND_PREVIOUS_MENU_ID: &'static str = "noa.edit.find-previous";
    pub(crate) const SEARCH_CLEAR_MENU_ID: &'static str = "noa.edit.clear-search";
    pub(crate) const TERMINAL_CLEAR_MENU_ID: &'static str = "noa.view.clear";
    pub(crate) const TERMINAL_CLEAR_SCROLLBACK_MENU_ID: &'static str = "noa.view.clear-scrollback";
    pub(crate) const FONT_SIZE_INCREASE_MENU_ID: &'static str = "noa.view.font-size-increase";
    pub(crate) const FONT_SIZE_DECREASE_MENU_ID: &'static str = "noa.view.font-size-decrease";
    pub(crate) const FONT_SIZE_RESET_MENU_ID: &'static str = "noa.view.font-size-reset";
    pub(crate) const SCROLL_LINE_UP_MENU_ID: &'static str = "noa.view.scroll-line-up";
    pub(crate) const SCROLL_LINE_DOWN_MENU_ID: &'static str = "noa.view.scroll-line-down";
    pub(crate) const SCROLL_PAGE_UP_MENU_ID: &'static str = "noa.view.scroll-page-up";
    pub(crate) const SCROLL_PAGE_DOWN_MENU_ID: &'static str = "noa.view.scroll-page-down";
    pub(crate) const SCROLL_TOP_MENU_ID: &'static str = "noa.view.scroll-top";
    pub(crate) const SCROLL_BOTTOM_MENU_ID: &'static str = "noa.view.scroll-bottom";
    pub(crate) const SCROLL_PREV_PROMPT_MENU_ID: &'static str = "noa.view.scroll-prev-prompt";
    pub(crate) const SCROLL_NEXT_PROMPT_MENU_ID: &'static str = "noa.view.scroll-next-prompt";
    pub(crate) const NEW_TAB_MENU_ID: &'static str = "noa.file.new-tab";
    pub(crate) const NEW_WINDOW_MENU_ID: &'static str = "noa.file.new-window";
    pub(crate) const NEW_SPLIT_LEFT_MENU_ID: &'static str = "noa.file.new-split-left";
    pub(crate) const NEW_SPLIT_RIGHT_MENU_ID: &'static str = "noa.file.new-split-right";
    pub(crate) const NEW_SPLIT_UP_MENU_ID: &'static str = "noa.file.new-split-up";
    pub(crate) const NEW_SPLIT_DOWN_MENU_ID: &'static str = "noa.file.new-split-down";
    pub(crate) const FOCUS_SPLIT_LEFT_MENU_ID: &'static str = "noa.split.focus-left";
    pub(crate) const FOCUS_SPLIT_RIGHT_MENU_ID: &'static str = "noa.split.focus-right";
    pub(crate) const FOCUS_SPLIT_UP_MENU_ID: &'static str = "noa.split.focus-up";
    pub(crate) const FOCUS_SPLIT_DOWN_MENU_ID: &'static str = "noa.split.focus-down";
    pub(crate) const RESIZE_SPLIT_LEFT_MENU_ID: &'static str = "noa.split.resize-left";
    pub(crate) const RESIZE_SPLIT_RIGHT_MENU_ID: &'static str = "noa.split.resize-right";
    pub(crate) const RESIZE_SPLIT_UP_MENU_ID: &'static str = "noa.split.resize-up";
    pub(crate) const RESIZE_SPLIT_DOWN_MENU_ID: &'static str = "noa.split.resize-down";
    pub(crate) const EQUALIZE_SPLITS_MENU_ID: &'static str = "noa.split.equalize";
    pub(crate) const TOGGLE_SPLIT_ZOOM_MENU_ID: &'static str = "noa.split.toggle-zoom";
    pub(crate) const TOGGLE_TAB_OVERVIEW_MENU_ID: &'static str = "noa.view.toggle-session-overview";
    pub(crate) const LEGACY_TOGGLE_TAB_OVERVIEW_MENU_ID: &'static str =
        "noa.view.toggle-tab-overview";
    pub(crate) const TOGGLE_FULLSCREEN_MENU_ID: &'static str = "noa.view.toggle-full-screen";
    pub(crate) const CLOSE_TAB_MENU_ID: &'static str = "noa.file.close-tab";
    pub(crate) const NEXT_TAB_MENU_ID: &'static str = "noa.window.next-tab";
    pub(crate) const PREV_TAB_MENU_ID: &'static str = "noa.window.previous-tab";
    pub(crate) const SET_TAB_TITLE_MENU_ID: &'static str = "noa.window.set-tab-title";
    pub(crate) const CLOSE_WINDOW_MENU_ID: &'static str = "noa.app.close-window";
    pub(crate) const QUIT_MENU_ID: &'static str = "noa.app.quit";
    pub(crate) const TOGGLE_COMMAND_PALETTE_MENU_ID: &'static str =
        "noa.view.toggle-command-palette";
    pub(crate) const TOGGLE_QUICK_TERMINAL_MENU_ID: &'static str = "noa.view.toggle-quick-terminal";
    pub(crate) const TOGGLE_SCRATCH_TERMINAL_MENU_ID: &'static str =
        "noa.view.toggle-scratch-terminal";
    pub(crate) const TOGGLE_SECURE_KEYBOARD_ENTRY_MENU_ID: &'static str =
        "noa.app.toggle-secure-keyboard-entry";
    pub(crate) const TOGGLE_SIDEBAR_MENU_ID: &'static str = "noa.view.toggle-sidebar";
    pub(crate) const TOGGLE_AUTO_APPROVE_MENU_ID: &'static str = "noa.view.toggle-auto-approve";
    pub(crate) const TOGGLE_EMBER_MENU_ID: &'static str = "noa.view.toggle-ember";
    pub(crate) const OPEN_AGENT_DASHBOARD_MENU_ID: &'static str = "noa.view.open-agent-dashboard";
    pub(crate) const OPEN_REPO_BROWSER_MENU_ID: &'static str = "noa.view.open-repo-browser";
    pub(crate) const OPEN_WEB_PREVIEW_MENU_ID: &'static str = "noa.view.open-web-preview";
    pub(crate) const OPEN_MOBILE_PREVIEW_MENU_ID: &'static str = "noa.view.open-mobile-preview";
    pub(crate) const OPEN_DISCUSSION_MENU_ID: &'static str = "noa.view.open-discussion";
    pub(crate) const OPEN_COMPETITION_MENU_ID: &'static str = "noa.view.open-competition";
    pub(crate) const OPEN_REVIEW_MENU_ID: &'static str = "noa.view.open-review";
    pub(crate) const OPEN_VERIFY_MENU_ID: &'static str = "noa.view.open-verify";
    pub(crate) const OPEN_TASKS_MENU_ID: &'static str = "noa.view.open-tasks";
    pub(crate) const OPEN_SCAFFOLD_MENU_ID: &'static str = "noa.view.open-scaffold";
    pub(crate) const OPEN_WORKFLOW_MENU_ID: &'static str = "noa.view.open-workflow";
    pub(crate) const OPEN_EMBER_MENU_ID: &'static str = "noa.view.open-ember";
    pub(crate) const OPEN_WIDGET_SETTINGS_MENU_ID: &'static str = "noa.view.widget-settings";
    pub(crate) const OPEN_WIDGET_HOST_MENU_ID: &'static str = "noa.view.open-widget-host";
    pub(crate) const OPEN_AGENT_USAGE_MENU_ID: &'static str = "noa.view.open-agent-usage";
    pub(crate) const OPEN_SETTINGS_MENU_ID: &'static str = "noa.view.open-settings";
    pub(crate) const OPEN_REMOTE_DEVICES_MENU_ID: &'static str = "noa.view.open-remote-devices";

    pub(crate) fn menu_id(self) -> &'static str {
        match self {
            AppCommand::About => Self::ABOUT_MENU_ID,
            AppCommand::Preferences => Self::PREFERENCES_MENU_ID,
            AppCommand::EditConfigFile => Self::EDIT_CONFIG_FILE_MENU_ID,
            AppCommand::ReloadConfig => "",
            AppCommand::Copy => Self::COPY_MENU_ID,
            AppCommand::Paste => Self::PASTE_MENU_ID,
            AppCommand::AttachRemote => "",
            AppCommand::OpenRemoteDevices => Self::OPEN_REMOTE_DEVICES_MENU_ID,
            AppCommand::SendSelectionToPane => Self::SEND_SELECTION_TO_PANE_MENU_ID,
            AppCommand::ExportScrollback => Self::EXPORT_SCROLLBACK_MENU_ID,
            AppCommand::PipeScrollbackToPager => Self::PIPE_SCROLLBACK_TO_PAGER_MENU_ID,
            AppCommand::DiscardRestoredHistory | AppCommand::CheckpointScrollback => "",
            AppCommand::Terminal(TerminalAction::Clear) => Self::TERMINAL_CLEAR_MENU_ID,
            AppCommand::Terminal(TerminalAction::ClearScrollback) => {
                Self::TERMINAL_CLEAR_SCROLLBACK_MENU_ID
            }
            AppCommand::Terminal(TerminalAction::SelectAll) => Self::TERMINAL_SELECT_ALL_MENU_ID,
            AppCommand::FontSize(FontSizeAction::Increase) => Self::FONT_SIZE_INCREASE_MENU_ID,
            AppCommand::FontSize(FontSizeAction::Decrease) => Self::FONT_SIZE_DECREASE_MENU_ID,
            AppCommand::FontSize(FontSizeAction::Reset) => Self::FONT_SIZE_RESET_MENU_ID,
            AppCommand::Search(SearchAction::Find) => Self::SEARCH_FIND_MENU_ID,
            AppCommand::Search(SearchAction::FindNext) => Self::SEARCH_FIND_NEXT_MENU_ID,
            AppCommand::Search(SearchAction::FindPrevious) => Self::SEARCH_FIND_PREVIOUS_MENU_ID,
            AppCommand::Search(SearchAction::Clear) => Self::SEARCH_CLEAR_MENU_ID,
            AppCommand::ScrollViewport(ViewportScroll::LineUp) => Self::SCROLL_LINE_UP_MENU_ID,
            AppCommand::ScrollViewport(ViewportScroll::LineDown) => Self::SCROLL_LINE_DOWN_MENU_ID,
            AppCommand::ScrollViewport(ViewportScroll::PageUp) => Self::SCROLL_PAGE_UP_MENU_ID,
            AppCommand::ScrollViewport(ViewportScroll::PageDown) => Self::SCROLL_PAGE_DOWN_MENU_ID,
            AppCommand::ScrollViewport(ViewportScroll::Top) => Self::SCROLL_TOP_MENU_ID,
            AppCommand::ScrollViewport(ViewportScroll::Bottom) => Self::SCROLL_BOTTOM_MENU_ID,
            AppCommand::ScrollViewport(ViewportScroll::PrevPrompt) => {
                Self::SCROLL_PREV_PROMPT_MENU_ID
            }
            AppCommand::ScrollViewport(ViewportScroll::NextPrompt) => {
                Self::SCROLL_NEXT_PROMPT_MENU_ID
            }
            AppCommand::CopyMode(_) => "",
            AppCommand::NewTab => Self::NEW_TAB_MENU_ID,
            AppCommand::NewWindow => Self::NEW_WINDOW_MENU_ID,
            AppCommand::NewSplitLeft => Self::NEW_SPLIT_LEFT_MENU_ID,
            AppCommand::NewSplitRight => Self::NEW_SPLIT_RIGHT_MENU_ID,
            AppCommand::NewSplitUp => Self::NEW_SPLIT_UP_MENU_ID,
            AppCommand::NewSplitDown => Self::NEW_SPLIT_DOWN_MENU_ID,
            AppCommand::FocusDirection(Direction::Left) => Self::FOCUS_SPLIT_LEFT_MENU_ID,
            AppCommand::FocusDirection(Direction::Right) => Self::FOCUS_SPLIT_RIGHT_MENU_ID,
            AppCommand::FocusDirection(Direction::Up) => Self::FOCUS_SPLIT_UP_MENU_ID,
            AppCommand::FocusDirection(Direction::Down) => Self::FOCUS_SPLIT_DOWN_MENU_ID,
            AppCommand::ResizeSplit(Direction::Left) => Self::RESIZE_SPLIT_LEFT_MENU_ID,
            AppCommand::ResizeSplit(Direction::Right) => Self::RESIZE_SPLIT_RIGHT_MENU_ID,
            AppCommand::ResizeSplit(Direction::Up) => Self::RESIZE_SPLIT_UP_MENU_ID,
            AppCommand::ResizeSplit(Direction::Down) => Self::RESIZE_SPLIT_DOWN_MENU_ID,
            AppCommand::EqualizeSplits => Self::EQUALIZE_SPLITS_MENU_ID,
            AppCommand::ToggleSplitZoom => Self::TOGGLE_SPLIT_ZOOM_MENU_ID,
            AppCommand::ToggleTabOverview => Self::TOGGLE_TAB_OVERVIEW_MENU_ID,
            AppCommand::ToggleFullscreen => Self::TOGGLE_FULLSCREEN_MENU_ID,
            AppCommand::CloseTab => Self::CLOSE_TAB_MENU_ID,
            AppCommand::SelectTab(_) => "",
            AppCommand::OpenThemePicker => Self::OPEN_THEME_PICKER_MENU_ID,
            AppCommand::OpenSettings => Self::OPEN_SETTINGS_MENU_ID,
            AppCommand::ToggleProcessMonitor => "",
            AppCommand::NextNotification
            | AppCommand::RenameSession
            | AppCommand::ShowApprovalPanel => "",
            AppCommand::ComposePrompt | AppCommand::ReadOutput | AppCommand::Spawn(_) => "",
            AppCommand::NextTab => Self::NEXT_TAB_MENU_ID,
            AppCommand::PrevTab => Self::PREV_TAB_MENU_ID,
            AppCommand::MoveTabToNewWindow
            | AppCommand::MoveTab(_)
            | AppCommand::ToggleBackgroundOpacity
            | AppCommand::EditConfigFileInNewWindow => "",
            AppCommand::SetTabTitle => Self::SET_TAB_TITLE_MENU_ID,
            AppCommand::CloseWindow => Self::CLOSE_WINDOW_MENU_ID,
            AppCommand::Quit => Self::QUIT_MENU_ID,
            AppCommand::ToggleCommandPalette => Self::TOGGLE_COMMAND_PALETTE_MENU_ID,
            AppCommand::ToggleQuickTerminal => Self::TOGGLE_QUICK_TERMINAL_MENU_ID,
            AppCommand::ToggleScratchTerminal => Self::TOGGLE_SCRATCH_TERMINAL_MENU_ID,
            AppCommand::Float(_) => "",
            AppCommand::ToggleSecureKeyboardEntry => Self::TOGGLE_SECURE_KEYBOARD_ENTRY_MENU_ID,
            AppCommand::ToggleSidebar => Self::TOGGLE_SIDEBAR_MENU_ID,
            AppCommand::ToggleAutoApprove => Self::TOGGLE_AUTO_APPROVE_MENU_ID,
            AppCommand::ToggleEmber => Self::TOGGLE_EMBER_MENU_ID,
            AppCommand::OpenAgentDashboard => Self::OPEN_AGENT_DASHBOARD_MENU_ID,
            AppCommand::OpenRepoBrowser => Self::OPEN_REPO_BROWSER_MENU_ID,
            AppCommand::OpenWebPreview => Self::OPEN_WEB_PREVIEW_MENU_ID,
            AppCommand::OpenMobilePreview => Self::OPEN_MOBILE_PREVIEW_MENU_ID,
            AppCommand::OpenDiscussion => Self::OPEN_DISCUSSION_MENU_ID,
            AppCommand::OpenCompetition => Self::OPEN_COMPETITION_MENU_ID,
            AppCommand::OpenReview => Self::OPEN_REVIEW_MENU_ID,
            AppCommand::OpenVerify => Self::OPEN_VERIFY_MENU_ID,
            AppCommand::OpenTasks => Self::OPEN_TASKS_MENU_ID,
            AppCommand::OpenScaffold => Self::OPEN_SCAFFOLD_MENU_ID,
            AppCommand::OpenWorkflow => Self::OPEN_WORKFLOW_MENU_ID,
            AppCommand::OpenEmber => Self::OPEN_EMBER_MENU_ID,
            AppCommand::OpenWidgetHost => Self::OPEN_WIDGET_HOST_MENU_ID,
            AppCommand::OpenWidgetSettings => Self::OPEN_WIDGET_SETTINGS_MENU_ID,
            AppCommand::OpenAgentUsage => Self::OPEN_AGENT_USAGE_MENU_ID,
        }
    }

    pub(crate) fn from_menu_id(id: &str) -> Option<Self> {
        match id {
            Self::ABOUT_MENU_ID => Some(Self::About),
            Self::PREFERENCES_MENU_ID => Some(Self::Preferences),
            Self::EDIT_CONFIG_FILE_MENU_ID => Some(Self::EditConfigFile),
            Self::OPEN_THEME_PICKER_MENU_ID => Some(Self::OpenThemePicker),
            Self::COPY_MENU_ID => Some(Self::Copy),
            Self::PASTE_MENU_ID => Some(Self::Paste),
            Self::SEND_SELECTION_TO_PANE_MENU_ID => Some(Self::SendSelectionToPane),
            Self::EXPORT_SCROLLBACK_MENU_ID => Some(Self::ExportScrollback),
            Self::PIPE_SCROLLBACK_TO_PAGER_MENU_ID => Some(Self::PipeScrollbackToPager),
            Self::TERMINAL_CLEAR_MENU_ID => Some(Self::Terminal(TerminalAction::Clear)),
            Self::TERMINAL_CLEAR_SCROLLBACK_MENU_ID => {
                Some(Self::Terminal(TerminalAction::ClearScrollback))
            }
            Self::TERMINAL_SELECT_ALL_MENU_ID => Some(Self::Terminal(TerminalAction::SelectAll)),
            Self::FONT_SIZE_INCREASE_MENU_ID => Some(Self::FontSize(FontSizeAction::Increase)),
            Self::FONT_SIZE_DECREASE_MENU_ID => Some(Self::FontSize(FontSizeAction::Decrease)),
            Self::FONT_SIZE_RESET_MENU_ID => Some(Self::FontSize(FontSizeAction::Reset)),
            Self::SEARCH_FIND_MENU_ID => Some(Self::Search(SearchAction::Find)),
            Self::SEARCH_FIND_NEXT_MENU_ID => Some(Self::Search(SearchAction::FindNext)),
            Self::SEARCH_FIND_PREVIOUS_MENU_ID => Some(Self::Search(SearchAction::FindPrevious)),
            Self::SEARCH_CLEAR_MENU_ID => Some(Self::Search(SearchAction::Clear)),
            Self::SCROLL_LINE_UP_MENU_ID => Some(Self::ScrollViewport(ViewportScroll::LineUp)),
            Self::SCROLL_LINE_DOWN_MENU_ID => Some(Self::ScrollViewport(ViewportScroll::LineDown)),
            Self::SCROLL_PAGE_UP_MENU_ID => Some(Self::ScrollViewport(ViewportScroll::PageUp)),
            Self::SCROLL_PAGE_DOWN_MENU_ID => Some(Self::ScrollViewport(ViewportScroll::PageDown)),
            Self::SCROLL_TOP_MENU_ID => Some(Self::ScrollViewport(ViewportScroll::Top)),
            Self::SCROLL_BOTTOM_MENU_ID => Some(Self::ScrollViewport(ViewportScroll::Bottom)),
            Self::SCROLL_PREV_PROMPT_MENU_ID => {
                Some(Self::ScrollViewport(ViewportScroll::PrevPrompt))
            }
            Self::SCROLL_NEXT_PROMPT_MENU_ID => {
                Some(Self::ScrollViewport(ViewportScroll::NextPrompt))
            }
            Self::NEW_TAB_MENU_ID => Some(Self::NewTab),
            Self::NEW_WINDOW_MENU_ID => Some(Self::NewWindow),
            Self::NEW_SPLIT_LEFT_MENU_ID => Some(Self::NewSplitLeft),
            Self::NEW_SPLIT_RIGHT_MENU_ID => Some(Self::NewSplitRight),
            Self::NEW_SPLIT_UP_MENU_ID => Some(Self::NewSplitUp),
            Self::NEW_SPLIT_DOWN_MENU_ID => Some(Self::NewSplitDown),
            Self::FOCUS_SPLIT_LEFT_MENU_ID => Some(Self::FocusDirection(Direction::Left)),
            Self::FOCUS_SPLIT_RIGHT_MENU_ID => Some(Self::FocusDirection(Direction::Right)),
            Self::FOCUS_SPLIT_UP_MENU_ID => Some(Self::FocusDirection(Direction::Up)),
            Self::FOCUS_SPLIT_DOWN_MENU_ID => Some(Self::FocusDirection(Direction::Down)),
            Self::RESIZE_SPLIT_LEFT_MENU_ID => Some(Self::ResizeSplit(Direction::Left)),
            Self::RESIZE_SPLIT_RIGHT_MENU_ID => Some(Self::ResizeSplit(Direction::Right)),
            Self::RESIZE_SPLIT_UP_MENU_ID => Some(Self::ResizeSplit(Direction::Up)),
            Self::RESIZE_SPLIT_DOWN_MENU_ID => Some(Self::ResizeSplit(Direction::Down)),
            Self::EQUALIZE_SPLITS_MENU_ID => Some(Self::EqualizeSplits),
            Self::TOGGLE_SPLIT_ZOOM_MENU_ID => Some(Self::ToggleSplitZoom),
            Self::TOGGLE_TAB_OVERVIEW_MENU_ID | Self::LEGACY_TOGGLE_TAB_OVERVIEW_MENU_ID => {
                Some(Self::ToggleTabOverview)
            }
            Self::TOGGLE_FULLSCREEN_MENU_ID => Some(Self::ToggleFullscreen),
            Self::CLOSE_TAB_MENU_ID => Some(Self::CloseTab),
            Self::NEXT_TAB_MENU_ID => Some(Self::NextTab),
            Self::PREV_TAB_MENU_ID => Some(Self::PrevTab),
            Self::SET_TAB_TITLE_MENU_ID => Some(Self::SetTabTitle),
            Self::CLOSE_WINDOW_MENU_ID => Some(Self::CloseWindow),
            Self::QUIT_MENU_ID => Some(Self::Quit),
            Self::TOGGLE_COMMAND_PALETTE_MENU_ID => Some(Self::ToggleCommandPalette),
            Self::TOGGLE_QUICK_TERMINAL_MENU_ID => Some(Self::ToggleQuickTerminal),
            Self::TOGGLE_SCRATCH_TERMINAL_MENU_ID => Some(Self::ToggleScratchTerminal),
            Self::TOGGLE_SECURE_KEYBOARD_ENTRY_MENU_ID => Some(Self::ToggleSecureKeyboardEntry),
            Self::TOGGLE_SIDEBAR_MENU_ID => Some(Self::ToggleSidebar),
            Self::TOGGLE_AUTO_APPROVE_MENU_ID => Some(Self::ToggleAutoApprove),
            Self::TOGGLE_EMBER_MENU_ID => Some(Self::ToggleEmber),
            Self::OPEN_AGENT_DASHBOARD_MENU_ID => Some(Self::OpenAgentDashboard),
            Self::OPEN_REPO_BROWSER_MENU_ID => Some(Self::OpenRepoBrowser),
            Self::OPEN_WEB_PREVIEW_MENU_ID => Some(Self::OpenWebPreview),
            Self::OPEN_MOBILE_PREVIEW_MENU_ID => Some(Self::OpenMobilePreview),
            Self::OPEN_DISCUSSION_MENU_ID => Some(Self::OpenDiscussion),
            Self::OPEN_COMPETITION_MENU_ID => Some(Self::OpenCompetition),
            Self::OPEN_REVIEW_MENU_ID => Some(Self::OpenReview),
            Self::OPEN_VERIFY_MENU_ID => Some(Self::OpenVerify),
            Self::OPEN_TASKS_MENU_ID => Some(Self::OpenTasks),
            Self::OPEN_SCAFFOLD_MENU_ID => Some(Self::OpenScaffold),
            Self::OPEN_WORKFLOW_MENU_ID => Some(Self::OpenWorkflow),
            Self::OPEN_EMBER_MENU_ID => Some(Self::OpenEmber),
            Self::OPEN_WIDGET_HOST_MENU_ID => Some(Self::OpenWidgetHost),
            Self::OPEN_WIDGET_SETTINGS_MENU_ID => Some(Self::OpenWidgetSettings),
            Self::OPEN_AGENT_USAGE_MENU_ID => Some(Self::OpenAgentUsage),
            Self::OPEN_SETTINGS_MENU_ID => Some(Self::OpenSettings),
            Self::OPEN_REMOTE_DEVICES_MENU_ID => Some(Self::OpenRemoteDevices),
            _ => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn from_cmd_character(character: &str) -> Option<Self> {
        KeybindEngine::default().resolve(
            &Key::Character(character.to_ascii_lowercase().into()),
            ModifiersState::SUPER,
        )
    }

    #[cfg(test)]
    pub(crate) fn from_key(logical_key: &Key, mods: ModifiersState) -> Option<Self> {
        KeybindEngine::default().resolve(logical_key, mods)
    }

    /// Whether this acts on the split layout — the actions a focused
    /// floating pane ignores (floating-panes REQ-020).
    pub(crate) fn is_split_action(self) -> bool {
        self.action_name().starts_with("split.")
    }

    /// The action's name in Noa's own vocabulary, as `+list-keybinds` and
    /// the keybind diagnostics print it; [`Self::from_action_name`] reads
    /// it back.
    pub fn action_name(self) -> std::borrow::Cow<'static, str> {
        match self {
            Self::MoveTab(amount) if !matches!(amount, -1 | 1) => {
                format!("tab.move:{amount}").into()
            }
            Self::Spawn(command) => format!("spawn:{}", command.text()).into(),
            _ => self.fixed_action_name().into(),
        }
    }

    fn fixed_action_name(self) -> &'static str {
        match self {
            Self::About => "about",
            Self::Preferences => "preferences",
            Self::EditConfigFile => "preferences.edit-config-file",
            Self::EditConfigFileInNewWindow => "preferences.edit-config-file-in-new-window",
            Self::ReloadConfig => "config.reload",
            Self::Copy => "copy",
            Self::Paste => "paste",
            Self::AttachRemote => "remote.attach",
            Self::OpenRemoteDevices => "remote-devices.open",
            Self::SendSelectionToPane => "pane.send-selection",
            Self::ExportScrollback => "terminal.export-scrollback",
            Self::PipeScrollbackToPager => "terminal.pipe-scrollback-to-pager",
            Self::DiscardRestoredHistory => "scrollback.discard-restored",
            Self::CheckpointScrollback => "scrollback.checkpoint",
            Self::Terminal(TerminalAction::Clear) => "terminal.clear",
            Self::Terminal(TerminalAction::ClearScrollback) => "terminal.clear-scrollback",
            Self::Terminal(TerminalAction::SelectAll) => "terminal.select-all",
            Self::FontSize(FontSizeAction::Increase) => "font-size.increase",
            Self::FontSize(FontSizeAction::Decrease) => "font-size.decrease",
            Self::FontSize(FontSizeAction::Reset) => "font-size.reset",
            Self::Search(SearchAction::Find) => "search.find",
            Self::Search(SearchAction::FindNext) => "search.next",
            Self::Search(SearchAction::FindPrevious) => "search.previous",
            Self::Search(SearchAction::Clear) => "search.clear",
            Self::ScrollViewport(ViewportScroll::LineUp) => "scroll.line-up",
            Self::ScrollViewport(ViewportScroll::LineDown) => "scroll.line-down",
            Self::ScrollViewport(ViewportScroll::PageUp) => "scroll.page-up",
            Self::ScrollViewport(ViewportScroll::PageDown) => "scroll.page-down",
            Self::ScrollViewport(ViewportScroll::Top) => "scroll.top",
            Self::ScrollViewport(ViewportScroll::Bottom) => "scroll.bottom",
            Self::ScrollViewport(ViewportScroll::PrevPrompt) => "scroll.prev-prompt",
            Self::ScrollViewport(ViewportScroll::NextPrompt) => "scroll.next-prompt",
            Self::CopyMode(CopyModeAction::CursorOnly) => "copy-mode",
            Self::CopyMode(CopyModeAction::Extend(CopyDirection::Left)) => "copy-mode.left",
            Self::CopyMode(CopyModeAction::Extend(CopyDirection::Right)) => "copy-mode.right",
            Self::CopyMode(CopyModeAction::Extend(CopyDirection::Up)) => "copy-mode.up",
            Self::CopyMode(CopyModeAction::Extend(CopyDirection::Down)) => "copy-mode.down",
            Self::CopyMode(CopyModeAction::SelectLine) => "copy-mode.line",
            Self::NewTab => "tab.new",
            Self::NewWindow => "window.new",
            Self::NewSplitLeft => "split.new-left",
            Self::NewSplitRight => "split.new-right",
            Self::NewSplitUp => "split.new-up",
            Self::NewSplitDown => "split.new-down",
            Self::FocusDirection(Direction::Left) => "split.focus-left",
            Self::FocusDirection(Direction::Right) => "split.focus-right",
            Self::FocusDirection(Direction::Up) => "split.focus-up",
            Self::FocusDirection(Direction::Down) => "split.focus-down",
            Self::ResizeSplit(Direction::Left) => "split.resize-left",
            Self::ResizeSplit(Direction::Right) => "split.resize-right",
            Self::ResizeSplit(Direction::Up) => "split.resize-up",
            Self::ResizeSplit(Direction::Down) => "split.resize-down",
            Self::EqualizeSplits => "split.equalize",
            Self::ToggleSplitZoom => "split.toggle-zoom",
            Self::ToggleTabOverview => "session-overview.toggle",
            Self::ToggleFullscreen => "fullscreen.toggle",
            Self::CloseTab => "tab.close",
            Self::SelectTab(index) => match index {
                1 => "tab.select-1",
                2 => "tab.select-2",
                3 => "tab.select-3",
                4 => "tab.select-4",
                5 => "tab.select-5",
                6 => "tab.select-6",
                7 => "tab.select-7",
                8 => "tab.select-8",
                9 => "tab.select-9",
                _ => "tab.select",
            },
            Self::NextTab => "tab.next",
            Self::PrevTab => "tab.previous",
            Self::MoveTabToNewWindow => "tab.move-to-new-window",
            Self::MoveTab(-1) => "tab.move-left",
            Self::MoveTab(1) => "tab.move-right",
            // Any other amount is named in `action_name`.
            Self::MoveTab(_) => "tab.move",
            Self::SetTabTitle => "tab.set-title",
            Self::CloseWindow => "window.close",
            Self::Quit => "app.quit",
            Self::ToggleCommandPalette => "command-palette.toggle",
            Self::ToggleQuickTerminal => "quick-terminal.toggle",
            Self::ToggleScratchTerminal => "scratch-terminal.toggle",
            Self::Float(action) => action.action_name(),
            Self::ToggleSecureKeyboardEntry => "secure-keyboard-entry.toggle",
            Self::ToggleBackgroundOpacity => "background-opacity.toggle",
            Self::ToggleSidebar => "sidebar.toggle",
            Self::ToggleAutoApprove => "auto-approve.toggle",
            Self::ToggleEmber => "ember.toggle",
            Self::OpenAgentDashboard => "agent-dashboard.open",
            Self::OpenRepoBrowser => "repo-browser.open",
            Self::OpenWebPreview => "web-preview.open",
            Self::OpenMobilePreview => "mobile-preview.open",
            Self::OpenDiscussion => "discussion.open",
            Self::OpenCompetition => "competition.open",
            Self::OpenReview => "review.open",
            Self::OpenVerify => "verify.open",
            Self::OpenTasks => "tasks.open",
            Self::OpenScaffold => "scaffold.open",
            Self::OpenWorkflow => "workflow.open",
            Self::OpenEmber => "ember.open",
            Self::OpenWidgetHost => "widget-host.open",
            Self::OpenWidgetSettings => "widget-settings.open",
            Self::OpenAgentUsage => "agent-usage.open",
            Self::OpenThemePicker => "theme.open",
            Self::OpenSettings => "settings.open",
            Self::ToggleProcessMonitor => "process-monitor.toggle",
            Self::NextNotification => "session.next-notification",
            Self::RenameSession => "session.rename",
            Self::ShowApprovalPanel => "approval-panel.show",
            Self::ComposePrompt => "agent.compose-prompt",
            Self::ReadOutput => "terminal.read-output",
            // The command line is named in `action_name`.
            Self::Spawn(_) => "spawn",
        }
    }

    pub fn from_action_name(name: &str) -> Option<Self> {
        match name {
            "about" => Some(Self::About),
            "preferences" => Some(Self::Preferences),
            "preferences.edit-config-file" => Some(Self::EditConfigFile),
            "preferences.edit-config-file-in-new-window" => Some(Self::EditConfigFileInNewWindow),
            "config.reload" => Some(Self::ReloadConfig),
            "copy" => Some(Self::Copy),
            "paste" => Some(Self::Paste),
            "remote.attach" => Some(Self::AttachRemote),
            "remote-devices.open" => Some(Self::OpenRemoteDevices),
            "pane.send-selection" => Some(Self::SendSelectionToPane),
            "terminal.export-scrollback" => Some(Self::ExportScrollback),
            "scrollback.discard-restored" => Some(Self::DiscardRestoredHistory),
            "scrollback.checkpoint" => Some(Self::CheckpointScrollback),
            "terminal.pipe-scrollback-to-pager" => Some(Self::PipeScrollbackToPager),
            "terminal.clear" => Some(Self::Terminal(TerminalAction::Clear)),
            "terminal.clear-scrollback" => Some(Self::Terminal(TerminalAction::ClearScrollback)),
            "terminal.select-all" => Some(Self::Terminal(TerminalAction::SelectAll)),
            "font-size.increase" => Some(Self::FontSize(FontSizeAction::Increase)),
            "font-size.decrease" => Some(Self::FontSize(FontSizeAction::Decrease)),
            "font-size.reset" => Some(Self::FontSize(FontSizeAction::Reset)),
            "search.find" => Some(Self::Search(SearchAction::Find)),
            "search.next" => Some(Self::Search(SearchAction::FindNext)),
            "search.previous" => Some(Self::Search(SearchAction::FindPrevious)),
            "search.clear" => Some(Self::Search(SearchAction::Clear)),
            "scroll.line-up" => Some(Self::ScrollViewport(ViewportScroll::LineUp)),
            "scroll.line-down" => Some(Self::ScrollViewport(ViewportScroll::LineDown)),
            "scroll.page-up" => Some(Self::ScrollViewport(ViewportScroll::PageUp)),
            "scroll.page-down" => Some(Self::ScrollViewport(ViewportScroll::PageDown)),
            "scroll.top" => Some(Self::ScrollViewport(ViewportScroll::Top)),
            "scroll.bottom" => Some(Self::ScrollViewport(ViewportScroll::Bottom)),
            "scroll.prev-prompt" => Some(Self::ScrollViewport(ViewportScroll::PrevPrompt)),
            "scroll.next-prompt" => Some(Self::ScrollViewport(ViewportScroll::NextPrompt)),
            "copy-mode" => Some(Self::CopyMode(CopyModeAction::CursorOnly)),
            "copy-mode.left" => Some(Self::CopyMode(CopyModeAction::Extend(CopyDirection::Left))),
            "copy-mode.right" => Some(Self::CopyMode(CopyModeAction::Extend(CopyDirection::Right))),
            "copy-mode.up" => Some(Self::CopyMode(CopyModeAction::Extend(CopyDirection::Up))),
            "copy-mode.down" => Some(Self::CopyMode(CopyModeAction::Extend(CopyDirection::Down))),
            "copy-mode.line" => Some(Self::CopyMode(CopyModeAction::SelectLine)),
            "tab.new" => Some(Self::NewTab),
            "window.new" => Some(Self::NewWindow),
            "split.new-left" => Some(Self::NewSplitLeft),
            "split.new-right" => Some(Self::NewSplitRight),
            "split.new-up" => Some(Self::NewSplitUp),
            "split.new-down" => Some(Self::NewSplitDown),
            "split.focus-left" => Some(Self::FocusDirection(Direction::Left)),
            "split.focus-right" => Some(Self::FocusDirection(Direction::Right)),
            "split.focus-up" => Some(Self::FocusDirection(Direction::Up)),
            "split.focus-down" => Some(Self::FocusDirection(Direction::Down)),
            "split.resize-left" => Some(Self::ResizeSplit(Direction::Left)),
            "split.resize-right" => Some(Self::ResizeSplit(Direction::Right)),
            "split.resize-up" => Some(Self::ResizeSplit(Direction::Up)),
            "split.resize-down" => Some(Self::ResizeSplit(Direction::Down)),
            "split.equalize" => Some(Self::EqualizeSplits),
            "split.toggle-zoom" => Some(Self::ToggleSplitZoom),
            "session-overview.toggle" | "tab-overview.toggle" => Some(Self::ToggleTabOverview),
            "fullscreen.toggle" => Some(Self::ToggleFullscreen),
            "tab.close" => Some(Self::CloseTab),
            "tab.select-1" => Some(Self::SelectTab(1)),
            "tab.select-2" => Some(Self::SelectTab(2)),
            "tab.select-3" => Some(Self::SelectTab(3)),
            "tab.select-4" => Some(Self::SelectTab(4)),
            "tab.select-5" => Some(Self::SelectTab(5)),
            "tab.select-6" => Some(Self::SelectTab(6)),
            "tab.select-7" => Some(Self::SelectTab(7)),
            "tab.select-8" => Some(Self::SelectTab(8)),
            "tab.select-9" => Some(Self::SelectTab(9)),
            "tab.next" => Some(Self::NextTab),
            "tab.previous" => Some(Self::PrevTab),
            "tab.move-to-new-window" => Some(Self::MoveTabToNewWindow),
            "tab.move-left" => Some(Self::MoveTab(-1)),
            "tab.move-right" => Some(Self::MoveTab(1)),
            "tab.set-title" => Some(Self::SetTabTitle),
            "window.close" => Some(Self::CloseWindow),
            "app.quit" => Some(Self::Quit),
            "command-palette.toggle" => Some(Self::ToggleCommandPalette),
            "quick-terminal.toggle" => Some(Self::ToggleQuickTerminal),
            "scratch-terminal.toggle" => Some(Self::ToggleScratchTerminal),
            "secure-keyboard-entry.toggle" => Some(Self::ToggleSecureKeyboardEntry),
            "background-opacity.toggle" => Some(Self::ToggleBackgroundOpacity),
            "sidebar.toggle" => Some(Self::ToggleSidebar),
            "auto-approve.toggle" => Some(Self::ToggleAutoApprove),
            "ember.toggle" => Some(Self::ToggleEmber),
            "agent-dashboard.open" => Some(Self::OpenAgentDashboard),
            // `repo-theater.open` is the name 0.9.10 shipped it under.
            "repo-browser.open" | "repo-theater.open" => Some(Self::OpenRepoBrowser),
            "web-preview.open" => Some(Self::OpenWebPreview),
            "mobile-preview.open" => Some(Self::OpenMobilePreview),
            "discussion.open" => Some(Self::OpenDiscussion),
            "competition.open" => Some(Self::OpenCompetition),
            "review.open" => Some(Self::OpenReview),
            "verify.open" => Some(Self::OpenVerify),
            "tasks.open" => Some(Self::OpenTasks),
            "scaffold.open" => Some(Self::OpenScaffold),
            "workflow.open" => Some(Self::OpenWorkflow),
            "ember.open" => Some(Self::OpenEmber),
            "widget-host.open" => Some(Self::OpenWidgetHost),
            "widget-settings.open" => Some(Self::OpenWidgetSettings),
            "agent-usage.open" => Some(Self::OpenAgentUsage),
            "theme.open" | "theme-settings.open" => Some(Self::OpenThemePicker),
            "settings.open" => Some(Self::OpenSettings),
            "process-monitor.toggle" => Some(Self::ToggleProcessMonitor),
            "session.next-notification" => Some(Self::NextNotification),
            "session.rename" => Some(Self::RenameSession),
            "approval-panel.show" => Some(Self::ShowApprovalPanel),
            "agent.compose-prompt" => Some(Self::ComposePrompt),
            "terminal.read-output" => Some(Self::ReadOutput),
            _ => FloatAction::ALL
                .into_iter()
                .find(|action| action.action_name() == name)
                .map(Self::Float)
                .or_else(|| {
                    name.strip_prefix("tab.move:")
                        .and_then(|amount| amount.parse::<isize>().ok())
                        .map(Self::MoveTab)
                })
                .or_else(|| {
                    name.strip_prefix("spawn:")
                        .and_then(SpawnCommand::new)
                        .map(Self::Spawn)
                }),
        }
    }
}
