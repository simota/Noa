use std::collections::BTreeSet;

use super::*;
use crate::commands::SpawnCommand;

const ROUTES: &str = include_str!("../mirror_route.rs");
const COMMANDS: &str = include_str!("../command.rs");

fn every_route() -> Vec<(AppCommand, MirrorRoute)> {
    use AppCommand as C;
    use Direction::{Down, Left, Right, Up};
    use HostChange as H;
    use MirrorRoute::{ClosePane, Host, Input, Unavailable, Viewer};
    use OnlyThere::{Command, Program, SavedHistory, Screen};
    let spawn = SpawnCommand::new("make").unwrap();
    vec![
        (C::NewTab, Host(H::NewTab)),
        (C::NewWindow, Host(H::NewWindow)),
        (C::NewSplitLeft, Host(H::Split(Left))),
        (C::NewSplitRight, Host(H::Split(Right))),
        (C::NewSplitUp, Host(H::Split(Up))),
        (C::NewSplitDown, Host(H::Split(Down))),
        (C::ResizeSplit(Left), Host(H::ResizeSplit(Left))),
        (C::ResizeSplit(Right), Host(H::ResizeSplit(Right))),
        (C::ResizeSplit(Up), Host(H::ResizeSplit(Up))),
        (C::ResizeSplit(Down), Host(H::ResizeSplit(Down))),
        (C::EqualizeSplits, Host(H::EqualizeSplits)),
        (C::MoveTab(-3), Host(H::MoveTab(-3))),
        (C::MoveTabToNewWindow, Host(H::MoveTabToNewWindow)),
        (C::SetTabTitle, Host(H::SetTabTitle)),
        (C::ToggleAutoApprove, Host(H::ToggleAutoApprove)),
        (C::Float(FloatAction::New), Host(H::Float(FloatAction::New))),
        (
            C::Float(FloatAction::ToggleCollapse),
            Host(H::Float(FloatAction::ToggleCollapse)),
        ),
        (
            C::Float(FloatAction::ToggleMaximize),
            Host(H::Float(FloatAction::ToggleMaximize)),
        ),
        (
            C::Float(FloatAction::CycleAnchor),
            Host(H::Float(FloatAction::CycleAnchor)),
        ),
        (C::Float(FloatAction::ToggleFocus), Viewer),
        (C::Float(FloatAction::FocusNext), Viewer),
        (C::Float(FloatAction::FocusPrevious), Viewer),
        (C::CloseTab, ClosePane),
        (C::Paste, Input),
        (C::ComposePrompt, Input),
        (C::Spawn(spawn), Unavailable(Command)),
        (C::OpenAgentDashboard, Unavailable(Program)),
        (C::OpenRepoBrowser, Unavailable(Program)),
        (C::OpenWebPreview, Unavailable(Program)),
        (C::OpenMobilePreview, Unavailable(Program)),
        (C::OpenDiscussion, Unavailable(Program)),
        (C::OpenCompetition, Unavailable(Program)),
        (C::OpenReview, Unavailable(Program)),
        (C::OpenVerify, Unavailable(Program)),
        (C::OpenTasks, Unavailable(Program)),
        (C::OpenScaffold, Unavailable(Program)),
        (C::OpenWorkflow, Unavailable(Program)),
        (C::OpenEmber, Unavailable(Program)),
        (C::OpenWidgetHost, Unavailable(Program)),
        (C::OpenAgentUsage, Unavailable(Program)),
        (C::DiscardRestoredHistory, Unavailable(SavedHistory)),
        (C::CheckpointScrollback, Unavailable(SavedHistory)),
        (C::Terminal(TerminalAction::Clear), Unavailable(Screen)),
        (C::Terminal(TerminalAction::ClearScrollback), Viewer),
        (C::Terminal(TerminalAction::SelectAll), Viewer),
        (C::About, Viewer),
        (C::Preferences, Viewer),
        (C::EditConfigFile, Viewer),
        (C::EditConfigFileInNewWindow, Viewer),
        (C::ReloadConfig, Viewer),
        (C::Copy, Viewer),
        (C::AttachRemote, Viewer),
        (C::OpenRemoteDevices, Viewer),
        (C::SendSelectionToPane, Viewer),
        (C::ExportScrollback, Viewer),
        (C::PipeScrollbackToPager, Viewer),
        (C::FontSize(FontSizeAction::Increase), Viewer),
        (C::FontSize(FontSizeAction::Decrease), Viewer),
        (C::FontSize(FontSizeAction::Reset), Viewer),
        (C::Search(SearchAction::Find), Viewer),
        (C::Search(SearchAction::FindNext), Viewer),
        (C::Search(SearchAction::FindPrevious), Viewer),
        (C::Search(SearchAction::Clear), Viewer),
        (C::ScrollViewport(ViewportScroll::LineUp), Viewer),
        (C::ScrollViewport(ViewportScroll::LineDown), Viewer),
        (C::ScrollViewport(ViewportScroll::PageUp), Viewer),
        (C::ScrollViewport(ViewportScroll::PageDown), Viewer),
        (C::ScrollViewport(ViewportScroll::Top), Viewer),
        (C::ScrollViewport(ViewportScroll::Bottom), Viewer),
        (C::ScrollViewport(ViewportScroll::PrevPrompt), Viewer),
        (C::ScrollViewport(ViewportScroll::NextPrompt), Viewer),
        (C::CopyMode(CopyModeAction::CursorOnly), Viewer),
        (C::CopyMode(CopyModeAction::SelectLine), Viewer),
        (
            C::CopyMode(CopyModeAction::Extend(CopyDirection::Up)),
            Viewer,
        ),
        (C::FocusDirection(Left), Viewer),
        (C::ToggleSplitZoom, Viewer),
        (C::ToggleTabOverview, Viewer),
        (C::ToggleFullscreen, Viewer),
        (C::SelectTab(2), Viewer),
        (C::NextTab, Viewer),
        (C::PrevTab, Viewer),
        (C::CloseWindow, Viewer),
        (C::Quit, Viewer),
        (C::ToggleCommandPalette, Viewer),
        (C::ToggleQuickTerminal, Viewer),
        (C::ToggleScratchTerminal, Viewer),
        (C::ToggleSecureKeyboardEntry, Viewer),
        (C::ToggleBackgroundOpacity, Viewer),
        (C::ToggleSidebar, Viewer),
        (C::ToggleEmber, Viewer),
        (C::OpenWidgetSettings, Viewer),
        (C::OpenThemePicker, Viewer),
        (C::OpenSettings, Viewer),
        (C::ToggleProcessMonitor, Viewer),
        (C::NextNotification, Viewer),
        (C::RenameSession, Viewer),
        (C::ShowApprovalPanel, Viewer),
        (C::ReadOutput, Viewer),
    ]
}

fn names(debug: &str) -> Vec<String> {
    debug
        .split(|char: char| !char.is_alphanumeric())
        .filter(|name| name.starts_with(char::is_uppercase))
        .map(str::to_owned)
        .collect()
}

fn variants_of(name: &str) -> BTreeSet<String> {
    let body = &COMMANDS[COMMANDS.find(&format!("pub enum {name} {{")).expect(name)..];
    let body = &body[..body.find("\n}\n").expect(name)];
    body.lines()
        .skip(1)
        .filter(|line| line.starts_with("    ") && !line.trim().starts_with(['/', '#']))
        .filter_map(|line| names(line).into_iter().next())
        .collect()
}

#[test]
fn every_command_goes_to_the_machine_it_belongs_to() {
    let routes = every_route();
    for (command, route) in &routes {
        assert_eq!(command.mirror_route(), *route, "{command:?}");
        let works = !matches!(route, MirrorRoute::Unavailable(..));
        assert_eq!(command.works_in_a_mirror(), works, "{command:?}");
    }
    let listed: Vec<Vec<String>> = routes
        .iter()
        .map(|(command, _)| names(&format!("{command:?}")))
        .collect();
    let commands: BTreeSet<String> = listed.iter().map(|names| names[0].clone()).collect();
    assert_eq!(commands, variants_of("AppCommand"));
    for (command, inner) in [
        ("Float", "FloatAction"),
        ("Terminal", "TerminalAction"),
        ("FontSize", "FontSizeAction"),
        ("Search", "SearchAction"),
        ("ScrollViewport", "ViewportScroll"),
        ("CopyMode", "CopyModeAction"),
    ] {
        let actions: BTreeSet<String> = listed
            .iter()
            .filter(|names| names[0] == command)
            .map(|names| names[1].clone())
            .collect();
        assert_eq!(actions, variants_of(inner), "{inner}");
    }
}

#[test]
fn a_new_command_or_action_does_not_compile_until_it_is_sorted() {
    let body = &ROUTES[ROUTES.find("const fn mirror_route(").unwrap()..];
    let body = &body[..body.find("\n    }\n").unwrap()];
    let words = || body.split(|char: char| !(char.is_alphanumeric() || char == '_'));
    assert!(words().all(|word| word != "_"));
    let open: Vec<&str> = body
        .lines()
        .filter(|line| line.contains(".."))
        .map(|line| line.trim().trim_start_matches("| "))
        .collect();
    assert_eq!(
        open,
        [
            "Self::Spawn(..) => Unavailable(OnlyThere::Command),",
            "Self::SelectTab(..)"
        ]
    );
    let catches_all = |arm: &str| {
        let pattern = arm.split("=>").next().unwrap_or_default().trim();
        arm.contains("=>") && !pattern.is_empty() && pattern.chars().all(char::is_lowercase)
    };
    assert!(!body.lines().any(catches_all));
}

#[test]
fn a_command_that_cannot_run_here_says_where_it_can() {
    for (only_there, text) in [
        (OnlyThere::Command, "This command runs on home-mini only."),
        (
            OnlyThere::Program,
            "This program works with the files of home-mini. It opens on that machine only.",
        ),
        (
            OnlyThere::SavedHistory,
            "The saved history of this pane is on home-mini. This works on that machine only.",
        ),
        (
            OnlyThere::Screen,
            "The screen of this pane belongs to home-mini. It is cleared on that machine only.",
        ),
    ] {
        assert_eq!(only_there.said_of("home-mini"), text);
    }
}
