//! Which machine a command acts on while a mirror window has the focus
//! (`docs/specs/remote-control.md` §5.3).

use std::fmt::Display;

use noa_grid::CopyDirection;

use super::{
    AppCommand, CopyModeAction, FloatAction, FontSizeAction, SearchAction, TerminalAction,
    ViewportScroll,
};
use crate::split_tree::Direction;

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MirrorRoute {
    Viewer,
    Host(HostChange),
    Input,
    ClosePane,
    Unavailable(OnlyThere),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HostChange {
    NewTab,
    NewWindow,
    Split(Direction),
    ResizeSplit(Direction),
    EqualizeSplits,
    MoveTab(isize),
    MoveTabToNewWindow,
    SetTabTitle,
    Float(FloatAction),
    ToggleAutoApprove,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OnlyThere {
    Command,
    Program,
    SavedHistory,
    Screen,
}

impl OnlyThere {
    pub(crate) fn said_of(self, device: impl Display) -> String {
        match self {
            Self::Command => format!("This command runs on {device} only."),
            Self::Program => format!(
                "This program works with the files of {device}. It opens on that machine only."
            ),
            Self::SavedHistory => format!(
                "The saved history of this pane is on {device}. This works on that machine only."
            ),
            Self::Screen => format!(
                "The screen of this pane belongs to {device}. It is cleared on that machine only."
            ),
        }
    }
}

impl AppCommand {
    pub(crate) const fn works_in_a_mirror(self) -> bool {
        !matches!(self.mirror_route(), MirrorRoute::Unavailable(..))
    }

    pub(crate) const fn mirror_route(self) -> MirrorRoute {
        use HostChange as Change;
        use MirrorRoute::{ClosePane, Host, Input, Unavailable, Viewer};
        match self {
            Self::NewTab => Host(Change::NewTab),
            Self::NewWindow => Host(Change::NewWindow),
            Self::NewSplitLeft => Host(Change::Split(Direction::Left)),
            Self::NewSplitRight => Host(Change::Split(Direction::Right)),
            Self::NewSplitUp => Host(Change::Split(Direction::Up)),
            Self::NewSplitDown => Host(Change::Split(Direction::Down)),
            Self::ResizeSplit(
                direction @ (Direction::Left | Direction::Right | Direction::Up | Direction::Down),
            ) => Host(Change::ResizeSplit(direction)),
            Self::EqualizeSplits => Host(Change::EqualizeSplits),
            Self::MoveTab(amount) => Host(Change::MoveTab(amount)),
            Self::MoveTabToNewWindow => Host(Change::MoveTabToNewWindow),
            Self::SetTabTitle => Host(Change::SetTabTitle),
            Self::ToggleAutoApprove => Host(Change::ToggleAutoApprove),
            Self::Float(action) => match action {
                FloatAction::New
                | FloatAction::ToggleCollapse
                | FloatAction::ToggleMaximize
                | FloatAction::CycleAnchor => Host(Change::Float(action)),
                FloatAction::ToggleFocus | FloatAction::FocusNext | FloatAction::FocusPrevious => {
                    Viewer
                }
            },
            Self::CloseTab => ClosePane,
            Self::Paste | Self::ComposePrompt => Input,
            Self::Spawn(..) => Unavailable(OnlyThere::Command),
            Self::OpenAgentDashboard
            | Self::OpenRepoBrowser
            | Self::OpenMobilePreview
            | Self::OpenDiscussion
            | Self::OpenCompetition
            | Self::OpenReview
            | Self::OpenVerify
            | Self::OpenTasks
            | Self::OpenScaffold
            | Self::OpenWorkflow
            | Self::OpenEmber
            | Self::OpenWidgetHost
            | Self::OpenAgentUsage => Unavailable(OnlyThere::Program),
            Self::DiscardRestoredHistory | Self::CheckpointScrollback => {
                Unavailable(OnlyThere::SavedHistory)
            }
            Self::Terminal(action) => match action {
                TerminalAction::Clear => Unavailable(OnlyThere::Screen),
                TerminalAction::ClearScrollback | TerminalAction::SelectAll => Viewer,
            },
            Self::About
            | Self::Preferences
            | Self::EditConfigFile
            | Self::EditConfigFileInNewWindow
            | Self::ReloadConfig
            | Self::Copy
            | Self::AttachRemote
            | Self::OpenRemoteDevices
            | Self::SendSelectionToPane
            | Self::ExportScrollback
            | Self::PipeScrollbackToPager
            | Self::FontSize(
                FontSizeAction::Increase | FontSizeAction::Decrease | FontSizeAction::Reset,
            )
            | Self::Search(
                SearchAction::Find
                | SearchAction::FindNext
                | SearchAction::FindPrevious
                | SearchAction::Clear,
            )
            | Self::ScrollViewport(
                ViewportScroll::LineUp
                | ViewportScroll::LineDown
                | ViewportScroll::PageUp
                | ViewportScroll::PageDown
                | ViewportScroll::Top
                | ViewportScroll::Bottom
                | ViewportScroll::PrevPrompt
                | ViewportScroll::NextPrompt,
            )
            | Self::CopyMode(
                CopyModeAction::CursorOnly
                | CopyModeAction::SelectLine
                | CopyModeAction::Extend(
                    CopyDirection::Left
                    | CopyDirection::Right
                    | CopyDirection::Up
                    | CopyDirection::Down,
                ),
            )
            | Self::FocusDirection(
                Direction::Left | Direction::Right | Direction::Up | Direction::Down,
            )
            | Self::ToggleSplitZoom
            | Self::ToggleTabOverview
            | Self::ToggleFullscreen
            | Self::SelectTab(..)
            | Self::NextTab
            | Self::PrevTab
            | Self::CloseWindow
            | Self::Quit
            | Self::ToggleCommandPalette
            | Self::ToggleQuickTerminal
            | Self::ToggleScratchTerminal
            | Self::ToggleSecureKeyboardEntry
            | Self::ToggleBackgroundOpacity
            | Self::ToggleSidebar
            | Self::ToggleEmber
            | Self::OpenWidgetSettings
            | Self::OpenThemePicker
            | Self::OpenSettings
            | Self::ToggleProcessMonitor
            | Self::NextNotification
            | Self::RenameSession
            | Self::ShowApprovalPanel
            | Self::ReadOutput
            | Self::OpenWebPreview => Viewer,
        }
    }
}
