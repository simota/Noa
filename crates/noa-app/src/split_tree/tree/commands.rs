use crate::AppCommand;

use super::types::PaneId;

/// Ordered IME-side operations required when focus moves between panes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImeOp {
    CommitPreedit(PaneId),
    RetargetIme(PaneId),
}

/// Build the app-shell IME operation sequence for moving pane focus.
pub fn focus_switch_plan(losing: PaneId, winning: PaneId) -> Vec<ImeOp> {
    vec![ImeOp::CommitPreedit(losing), ImeOp::RetargetIme(winning)]
}

/// Resolve pane-scoped app commands to the currently focused pane.
pub fn resolve_pane_command_target(
    command: AppCommand,
    focused_pane: Option<PaneId>,
) -> Option<PaneId> {
    match command {
        AppCommand::Copy
        | AppCommand::ComposePrompt
        | AppCommand::ReadOutput
        | AppCommand::Paste
        | AppCommand::SendSelectionToPane
        | AppCommand::ExportScrollback
        | AppCommand::DiscardRestoredHistory
        | AppCommand::CheckpointScrollback
        | AppCommand::PipeScrollbackToPager
        | AppCommand::Terminal(_)
        | AppCommand::FontSize(_)
        | AppCommand::Search(_)
        | AppCommand::ScrollViewport(_)
        | AppCommand::CopyMode(_)
        | AppCommand::NewSplitLeft
        | AppCommand::NewSplitRight
        | AppCommand::NewSplitUp
        | AppCommand::NewSplitDown
        | AppCommand::FocusDirection(_)
        | AppCommand::ResizeSplit(_)
        | AppCommand::EqualizeSplits
        | AppCommand::ToggleSplitZoom
        | AppCommand::CloseTab => focused_pane,
        AppCommand::About
        | AppCommand::Preferences
        | AppCommand::EditConfigFile
        | AppCommand::EditConfigFileInNewWindow
        | AppCommand::ReloadConfig
        | AppCommand::NewTab
        | AppCommand::NewWindow
        | AppCommand::AttachRemote
        | AppCommand::OpenRemoteDevices
        | AppCommand::ToggleTabOverview
        | AppCommand::ToggleCommandPalette
        | AppCommand::OpenThemePicker
        | AppCommand::OpenSettings
        | AppCommand::ToggleProcessMonitor
        | AppCommand::NextNotification
        | AppCommand::RenameSession
        | AppCommand::ShowApprovalPanel
        | AppCommand::ToggleFullscreen
        | AppCommand::Float(_)
        | AppCommand::ToggleQuickTerminal
        | AppCommand::ToggleScratchTerminal
        | AppCommand::ToggleSecureKeyboardEntry
        | AppCommand::ToggleBackgroundOpacity
        | AppCommand::ToggleEmber
        | AppCommand::OpenAgentDashboard
        | AppCommand::OpenRepoBrowser
        | AppCommand::OpenWebPreview
        | AppCommand::OpenMobilePreview
        | AppCommand::OpenDiscussion
        | AppCommand::OpenCompetition
        | AppCommand::OpenReview
        | AppCommand::OpenVerify
        | AppCommand::OpenTasks
        | AppCommand::OpenScaffold
        | AppCommand::OpenWorkflow
        | AppCommand::OpenEmber
        | AppCommand::OpenWidgetHost
        | AppCommand::OpenWidgetSettings
        | AppCommand::OpenAgentUsage
        | AppCommand::Spawn(_)
        | AppCommand::ToggleSidebar
        | AppCommand::ToggleAutoApprove
        | AppCommand::SelectTab(_)
        | AppCommand::NextTab
        | AppCommand::PrevTab
        | AppCommand::MoveTabToNewWindow
        | AppCommand::MoveTab(_)
        // Tab-scoped, not pane-scoped: the prompt names the native tab.
        | AppCommand::SetTabTitle
        | AppCommand::CloseWindow
        | AppCommand::Quit => None,
    }
}
