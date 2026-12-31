//! Command palette (`cmd+shift+p`) — the GUI-agnostic half. Mirrors
//! `search_prompt.rs`: pure state + pure logic with no winit/window/GPU
//! types, so it is unit-testable without a display. `App` owns a
//! [`crate::app::CommandPaletteSession`] wrapping [`CommandPalette`] and its
//! `KeyboardInput` handler drives it, then feeds a
//! `noa_render::CommandPaletteSnapshot` (titles + resolved keybind hints)
//! into the renderer overlay.
//!
//! The palette exposes the existing `AppCommand` registry — the roadmap's
//! "action registry" — as a searchable modal. It adds no new command source:
//! [`command_palette_entries`] is a filtered projection of the same enum the
//! menu bar and keybinds already dispatch.

use std::borrow::Cow;

use crate::commands::{
    AppCommand, CopyModeAction, FloatAction, FontSizeAction, KeybindEngine, SearchAction,
    TerminalAction, ViewportScroll,
};
use crate::search_prompt::{CaretMotion, Deletion, SearchPrompt};
use crate::session_store::SessionCardId;
use crate::split_tree::Direction;

/// Human-readable title for **every** `AppCommand` variant.
///
/// The `match` is deliberately exhaustive with no `_` wildcard (NFR-4): a
/// new `AppCommand` variant fails to compile here until it is titled, so the
/// palette can never silently render a blank entry. The inner `usize` fall
/// through on `SelectTab` is not an `AppCommand` wildcard — every tab index
/// 1..=9 has its own registry row, and 1..9 are the only ones ever
/// constructed.
pub(crate) fn command_palette_title(command: AppCommand) -> &'static str {
    match command {
        AppCommand::About => "About Noa",
        AppCommand::Preferences => "Open Preferences",
        AppCommand::EditConfigFile => "Edit Config File\u{2026}",
        AppCommand::EditConfigFileInNewWindow => "Open Config in New Terminal Window",
        AppCommand::ReloadConfig => "Reload Configuration",
        AppCommand::Copy => "Copy to Clipboard",
        AppCommand::Paste => "Paste from Clipboard",
        AppCommand::AttachRemote => "Attach Remote",
        AppCommand::OpenRemoteDevices => "Remote Devices\u{2026}",
        AppCommand::SendSelectionToPane => "Send Selection to Pane",
        AppCommand::ExportScrollback => "Export Scrollback to File",
        AppCommand::DiscardRestoredHistory => "Discard Restored History",
        AppCommand::CheckpointScrollback => "Checkpoint Scrollback Now",
        AppCommand::PipeScrollbackToPager => "Pipe Scrollback to Pager",
        AppCommand::Terminal(TerminalAction::Clear) => "Clear Screen",
        AppCommand::Terminal(TerminalAction::ClearScrollback) => "Clear Scrollback",
        AppCommand::Terminal(TerminalAction::SelectAll) => "Select All",
        AppCommand::FontSize(FontSizeAction::Increase) => "Increase Font Size",
        AppCommand::FontSize(FontSizeAction::Decrease) => "Decrease Font Size",
        AppCommand::FontSize(FontSizeAction::Reset) => "Reset Font Size",
        AppCommand::Search(SearchAction::Find) => "Find\u{2026}",
        AppCommand::Search(SearchAction::FindNext) => "Find Next",
        AppCommand::Search(SearchAction::FindPrevious) => "Find Previous",
        AppCommand::Search(SearchAction::Clear) => "Clear Search",
        AppCommand::ScrollViewport(ViewportScroll::LineUp) => "Scroll Up One Line",
        AppCommand::ScrollViewport(ViewportScroll::LineDown) => "Scroll Down One Line",
        AppCommand::ScrollViewport(ViewportScroll::PageUp) => "Scroll Up One Page",
        AppCommand::ScrollViewport(ViewportScroll::PageDown) => "Scroll Down One Page",
        AppCommand::ScrollViewport(ViewportScroll::Top) => "Scroll to Top",
        AppCommand::ScrollViewport(ViewportScroll::Bottom) => "Scroll to Bottom",
        AppCommand::ScrollViewport(ViewportScroll::PrevPrompt) => "Jump to Previous Prompt",
        AppCommand::ScrollViewport(ViewportScroll::NextPrompt) => "Jump to Next Prompt",
        AppCommand::CopyMode(crate::commands::CopyModeAction::CursorOnly) => "Enter Copy Mode",
        AppCommand::CopyMode(crate::commands::CopyModeAction::Extend(
            noa_grid::CopyDirection::Left,
        )) => "Select Left in Copy Mode",
        AppCommand::CopyMode(crate::commands::CopyModeAction::Extend(
            noa_grid::CopyDirection::Right,
        )) => "Select Right in Copy Mode",
        AppCommand::CopyMode(crate::commands::CopyModeAction::Extend(
            noa_grid::CopyDirection::Up,
        )) => "Select Up in Copy Mode",
        AppCommand::CopyMode(crate::commands::CopyModeAction::Extend(
            noa_grid::CopyDirection::Down,
        )) => "Select Down in Copy Mode",
        AppCommand::CopyMode(CopyModeAction::SelectLine) => "Select Line in Copy Mode",
        AppCommand::NewTab => "New Tab",
        AppCommand::NewWindow => "New Window",
        AppCommand::NewSplitLeft => "Add Pane Left",
        AppCommand::NewSplitRight => "Add Pane Right",
        AppCommand::NewSplitUp => "Add Pane Up",
        AppCommand::NewSplitDown => "Add Pane Down",
        AppCommand::FocusDirection(Direction::Left) => "Focus Split Left",
        AppCommand::FocusDirection(Direction::Right) => "Focus Split Right",
        AppCommand::FocusDirection(Direction::Up) => "Focus Split Up",
        AppCommand::FocusDirection(Direction::Down) => "Focus Split Down",
        AppCommand::ResizeSplit(Direction::Left) => "Resize Split Left",
        AppCommand::ResizeSplit(Direction::Right) => "Resize Split Right",
        AppCommand::ResizeSplit(Direction::Up) => "Resize Split Up",
        AppCommand::ResizeSplit(Direction::Down) => "Resize Split Down",
        AppCommand::EqualizeSplits => "Equalize Splits",
        AppCommand::ToggleSplitZoom => "Toggle Split Zoom",
        AppCommand::ToggleTabOverview => "Toggle Session Overview",
        AppCommand::ToggleFullscreen => "Toggle Full Screen",
        AppCommand::CloseTab => "Close Tab",
        AppCommand::SelectTab(index) => match index {
            1 => "Go to Tab 1",
            2 => "Go to Tab 2",
            3 => "Go to Tab 3",
            4 => "Go to Tab 4",
            5 => "Go to Tab 5",
            6 => "Go to Tab 6",
            7 => "Go to Tab 7",
            8 => "Go to Tab 8",
            9 => "Go to Tab 9",
            _ => "Go to Tab",
        },
        AppCommand::NextTab => "Next Tab",
        AppCommand::PrevTab => "Previous Tab",
        AppCommand::MoveTabToNewWindow => "Move Tab to New Window",
        AppCommand::MoveTab(amount) if amount < 0 => "Move Tab Left",
        AppCommand::MoveTab(_) => "Move Tab Right",
        AppCommand::SetTabTitle => "Set Tab Title\u{2026}",
        AppCommand::CloseWindow => "Close Window",
        AppCommand::Quit => "Quit Noa",
        AppCommand::ToggleCommandPalette => "Toggle Command Palette",
        AppCommand::ToggleQuickTerminal => "Toggle Quick Terminal",
        AppCommand::ToggleScratchTerminal => "Toggle Scratch Terminal",
        AppCommand::Float(FloatAction::New) => "New Floating Pane",
        AppCommand::Float(FloatAction::ToggleFocus) => "Toggle Floating Pane Focus",
        AppCommand::Float(FloatAction::FocusNext) => "Next Floating Pane",
        AppCommand::Float(FloatAction::FocusPrevious) => "Previous Floating Pane",
        AppCommand::Float(FloatAction::ToggleCollapse) => "Collapse or Expand Floating Pane",
        AppCommand::Float(FloatAction::ToggleMaximize) => "Maximize or Restore Floating Pane",
        AppCommand::Float(FloatAction::CycleAnchor) => "Change Floating Pane Anchor",
        AppCommand::ToggleSecureKeyboardEntry => "Toggle Secure Keyboard Entry",
        AppCommand::ToggleBackgroundOpacity => "Toggle Background Opacity",
        AppCommand::ToggleSidebar => "Toggle Sidebar",
        AppCommand::ToggleAutoApprove => "Toggle Auto Approve",
        AppCommand::ToggleEmber => "Toggle Ember in Menu Bar",
        AppCommand::OpenAgentDashboard => "Open Agent Dashboard",
        AppCommand::OpenRepoBrowser => "Open Repo Browser",
        AppCommand::OpenWebPreview => "Open Web Preview",
        AppCommand::OpenMobilePreview => "Open Mobile Preview",
        AppCommand::OpenDiscussion => "Open Discussion",
        AppCommand::OpenCompetition => "Open Competition",
        AppCommand::OpenReview => "Open Review",
        AppCommand::OpenVerify => "Open Verify",
        AppCommand::OpenTasks => "Open Tasks",
        AppCommand::OpenScaffold => "Open Scaffold",
        AppCommand::OpenWorkflow => "Open Workflow",
        AppCommand::OpenEmber => "Open Ember",
        AppCommand::OpenWidgetHost => "Repository Widgets…",
        AppCommand::OpenWidgetSettings => "Widget Appearance Settings…",
        AppCommand::OpenAgentUsage => "Open Agent Usage",
        // Deviation: the locked spec's literal label is Japanese
        // ("テーマ・設定を開く"), but every existing palette title is English
        // (this whole `match`) — following that established convention
        // instead of the spec's literal text. The combined overlay was
        // later split into two separately-openable overlays.
        AppCommand::OpenThemePicker => "Open Theme\u{2026}",
        AppCommand::OpenSettings => "Open Settings\u{2026}",
        AppCommand::ToggleProcessMonitor => "Open Process Monitor",
        AppCommand::NextNotification => "Go to Next Waiting or Unread Session",
        AppCommand::RenameSession => "Rename Session\u{2026}",
        AppCommand::ShowApprovalPanel => "Show Approval Panel",
        AppCommand::ComposePrompt => "Compose Prompt",
        AppCommand::ReadOutput => "Read Output Snapshot",
        AppCommand::Spawn(_) => "Run Command",
    }
}

/// The description `command` is also searched by (Ghostty 1.4.0 searches
/// each entry's description after its title). Where Ghostty has the same
/// command, this is its description (`src/input/command.zig`).
pub(crate) fn command_palette_description(command: AppCommand) -> &'static str {
    match command {
        AppCommand::About => "Show the version of Noa.",
        AppCommand::Preferences | AppCommand::OpenSettings => "Open the settings.",
        AppCommand::EditConfigFile => "Open the config file with the OS's default editor.",
        AppCommand::EditConfigFileInNewWindow => {
            "Open the config file in a new window using $EDITOR or $VISUAL."
        }
        AppCommand::ReloadConfig => "Reload the config file.",
        AppCommand::Copy => "Copy the selected text to the clipboard.",
        AppCommand::Paste => "Paste the contents of the main clipboard.",
        AppCommand::AttachRemote => "Attach a pane to a session on a remote host.",
        AppCommand::OpenRemoteDevices => {
            "Compare fingerprints, then approve or revoke the devices of the remote hub."
        }
        AppCommand::SendSelectionToPane => "Send the selected text to another pane.",
        AppCommand::ExportScrollback => "Write the scrollback to a temporary file.",
        AppCommand::DiscardRestoredHistory => {
            "Drop the history restored from the last session, keeping the live terminal."
        }
        AppCommand::CheckpointScrollback => {
            "Save the scrollback now instead of waiting for the next checkpoint."
        }
        AppCommand::PipeScrollbackToPager => "Open the scrollback in a pager.",
        AppCommand::Terminal(TerminalAction::Clear) => "Clear the screen and scrollback.",
        AppCommand::Terminal(TerminalAction::ClearScrollback) => {
            "Clear the scrollback, keeping the screen."
        }
        AppCommand::Terminal(TerminalAction::SelectAll) => "Select all text on the screen.",
        AppCommand::FontSize(FontSizeAction::Increase) => "Increase the font size by 1 point.",
        AppCommand::FontSize(FontSizeAction::Decrease) => "Decrease the font size by 1 point.",
        AppCommand::FontSize(FontSizeAction::Reset) => "Reset the font size to the default.",
        AppCommand::Search(SearchAction::Find) => "Start a search if one isn't already active.",
        AppCommand::Search(SearchAction::FindNext) => "Navigate to the next search result, if any.",
        AppCommand::Search(SearchAction::FindPrevious) => {
            "Navigate to the previous search result, if any."
        }
        AppCommand::Search(SearchAction::Clear) => {
            "End the current search if any and hide any GUI elements."
        }
        AppCommand::ScrollViewport(ViewportScroll::LineUp) => "Scroll the screen up by a line.",
        AppCommand::ScrollViewport(ViewportScroll::LineDown) => "Scroll the screen down by a line.",
        AppCommand::ScrollViewport(ViewportScroll::PageUp) => "Scroll the screen up by a page.",
        AppCommand::ScrollViewport(ViewportScroll::PageDown) => "Scroll the screen down by a page.",
        AppCommand::ScrollViewport(ViewportScroll::Top) => "Scroll to the top of the screen.",
        AppCommand::ScrollViewport(ViewportScroll::Bottom) => "Scroll to the bottom of the screen.",
        AppCommand::ScrollViewport(ViewportScroll::PrevPrompt) => {
            "Scroll to the previous shell prompt."
        }
        AppCommand::ScrollViewport(ViewportScroll::NextPrompt) => {
            "Scroll to the next shell prompt."
        }
        AppCommand::CopyMode(CopyModeAction::CursorOnly) => {
            "Move a cursor over the terminal's text with the keyboard to select and copy."
        }
        AppCommand::CopyMode(CopyModeAction::Extend(_)) => {
            "Enter copy mode and extend the selection by one cell."
        }
        AppCommand::CopyMode(CopyModeAction::SelectLine) => {
            "Enter copy mode and select the cursor's whole line."
        }
        AppCommand::NewTab => "Open a new tab.",
        AppCommand::NewWindow => "Open a new window.",
        AppCommand::NewSplitLeft => "Split the terminal to the left.",
        AppCommand::NewSplitRight => "Split the terminal to the right.",
        AppCommand::NewSplitUp => "Split the terminal up.",
        AppCommand::NewSplitDown => "Split the terminal down.",
        AppCommand::FocusDirection(Direction::Left) => "Focus the split to the left, if it exists.",
        AppCommand::FocusDirection(Direction::Right) => {
            "Focus the split to the right, if it exists."
        }
        AppCommand::FocusDirection(Direction::Up) => "Focus the split above, if it exists.",
        AppCommand::FocusDirection(Direction::Down) => "Focus the split below, if it exists.",
        AppCommand::ResizeSplit(Direction::Left) => "Move the split's divider to the left.",
        AppCommand::ResizeSplit(Direction::Right) => "Move the split's divider to the right.",
        AppCommand::ResizeSplit(Direction::Up) => "Move the split's divider up.",
        AppCommand::ResizeSplit(Direction::Down) => "Move the split's divider down.",
        AppCommand::EqualizeSplits => "Equalize the size of all splits.",
        AppCommand::ToggleSplitZoom => "Toggle the zoom state of the current split.",
        AppCommand::ToggleTabOverview => "Toggle the session overview.",
        AppCommand::ToggleFullscreen => "Toggle the fullscreen state of the current window.",
        AppCommand::CloseTab => {
            "Close the current split (its session in the sidebar), or the tab when it has no splits."
        }
        AppCommand::SelectTab(_) => "Go to the tab at this position.",
        AppCommand::NextTab => "Go to the next tab.",
        AppCommand::PrevTab => "Go to the previous tab.",
        AppCommand::MoveTabToNewWindow => "Move the current tab to a new window.",
        AppCommand::MoveTab(amount) if amount < 0 => "Move the current tab to the left.",
        AppCommand::MoveTab(_) => "Move the current tab to the right.",
        AppCommand::SetTabTitle => "Prompt for a new title for the current tab.",
        AppCommand::CloseWindow => "Close the current window.",
        AppCommand::Quit => "Quit the application.",
        AppCommand::ToggleCommandPalette => "Toggle the command palette.",
        AppCommand::ToggleQuickTerminal => "Show or hide the quick terminal.",
        AppCommand::ToggleScratchTerminal => {
            "Show or hide a disposable terminal over the current window."
        }
        AppCommand::Float(FloatAction::New) => {
            "Open a terminal that floats over the focused split pane."
        }
        AppCommand::Float(FloatAction::ToggleFocus) => {
            "Move focus between the last floating pane and the split pane."
        }
        AppCommand::Float(FloatAction::FocusNext) => "Focus the next floating pane.",
        AppCommand::Float(FloatAction::FocusPrevious) => "Focus the previous floating pane.",
        AppCommand::Float(FloatAction::ToggleCollapse) => {
            "Collapse the floating pane to its title strip, or expand it."
        }
        AppCommand::Float(FloatAction::ToggleMaximize) => {
            "Fill the anchor with the floating pane, or restore it."
        }
        AppCommand::Float(FloatAction::CycleAnchor) => {
            "Attach the floating pane to its pane, tab or window in turn."
        }
        AppCommand::ToggleSecureKeyboardEntry => "Toggle secure input mode.",
        AppCommand::ToggleBackgroundOpacity => {
            "Toggle the background opacity of a window that started transparent."
        }
        AppCommand::ToggleSidebar => "Show or hide the session list beside the terminal.",
        AppCommand::ToggleAutoApprove => "Toggle agent CLI auto approval for the current tab.",
        AppCommand::ToggleEmber => "Show or hide Ember, the pane list in the menu bar.",
        AppCommand::OpenAgentDashboard => {
            "エージェント 状況 進捗 ダッシュボード. Show the agents working in Noa in a window of their own."
        }
        AppCommand::OpenRepoBrowser => {
            "リポジトリ ブランチ 作業ツリー 変更. Review each worktree's changed files and diffs next to its panes, in a window of their own."
        }
        AppCommand::OpenWebPreview => {
            "ウェブ プレビュー ブラウザ 表示確認 デザイン. Preview a web page, inspect its console, network and elements, and turn visual feedback into a prompt for an agent, in a window of its own."
        }
        AppCommand::OpenMobilePreview => {
            "モバイル シミュレーター エミュレーター アプリ. Show and operate an iOS simulator or an Android emulator, read its log, and turn visual feedback into a prompt for an agent, in a window of its own."
        }
        AppCommand::OpenDiscussion => {
            "議論 相談 ディスカッション. Hold a moderated discussion between agents running in Noa's panes, in a window of its own."
        }
        AppCommand::OpenCompetition => {
            "比較 コンペ コンペティション. Run a blind multi-agent competition with periodic peer reveals and artifact comparison, in a window of its own."
        }
        AppCommand::OpenReview => {
            "レビュー コードレビュー 指摘. Run a thorough multi-agent review of a diff, files or a document with blind reviews, cross-examination and a consolidated report, in a window of its own."
        }
        AppCommand::OpenVerify => {
            "検証 動作確認 証跡. Verify a change against acceptance criteria with several agents running checks in isolated worktrees, recorded evidence and a verdict, in a window of its own."
        }
        AppCommand::OpenTasks => {
            "タスク 仕事 期限 課題. Show the repository's local tasks and GitHub issues in one task list and run coding agents on them, in a window of its own."
        }
        AppCommand::OpenScaffold => {
            "準備 開発環境 足場 整備. Show the repository's development assets (checkers, runbooks, rules) and the registration gaps found in it, and hand a gap to an agent as a task, in a window of its own."
        }
        AppCommand::OpenWorkflow => {
            "ワークフロー 開発フロー 工程. Workflow editor: build and inspect a development cycle as connected steps, with execution states, verification and approval, in a window of its own."
        }
        AppCommand::OpenEmber => {
            "エンバー マイエージェント 相談 記憶 調査 文章. Continue a personal assistant conversation, follow requests and manage explicitly saved memories."
        }
        AppCommand::OpenAgentUsage => {
            "使用量 利用量 制限 残量. Show Claude Code, Codex and Antigravity usage limits and statistics in a window of its own."
        }
        AppCommand::OpenWidgetSettings => {
            "ウィジェット 表示設定 外観 テーマ 文字サイズ 密度. Choose system, light or dark appearance, text size and density for widgets."
        }
        AppCommand::OpenWidgetHost => {
            "ウィジェット カタログ プレビュー. Browse and preview the current worktree's shared widget definitions in a window of their own."
        }
        AppCommand::OpenThemePicker => "Choose a color theme.",
        AppCommand::ToggleProcessMonitor => "Show the processes running in each terminal.",
        AppCommand::NextNotification => {
            "Go to the session that waits on you (approval, question, failure, notification), most urgent first, then to an unread bell, then to a response that ended unseen."
        }
        AppCommand::RenameSession => {
            "Rename the current session's card in the sidebar. An empty name gives it back its automatic name."
        }
        AppCommand::ShowApprovalPanel => {
            "Show the panel of agents waiting for an approval again after closing it."
        }
        AppCommand::ComposePrompt => "Write a prompt for the current pane in an editor.",
        AppCommand::ReadOutput => "Read the selection or the latest output in a separate view.",
        AppCommand::Spawn(_) => "Run a command in the background.",
    }
}

/// Japanese words `command` is also found by (PAL-2): the palette's titles
/// and descriptions are English, so without these a Japanese query found
/// only the widgets. Exhaustive like [`command_palette_title`], so a new
/// command fails to compile until it has its words.
pub(crate) fn command_palette_keywords_ja(command: AppCommand) -> &'static str {
    match command {
        AppCommand::About => "バージョン 情報 について",
        AppCommand::Preferences | AppCommand::OpenSettings => "設定 環境設定 オプション",
        AppCommand::EditConfigFile => "設定ファイル 編集 コンフィグ",
        AppCommand::EditConfigFileInNewWindow => "設定ファイル 編集 新しいウィンドウ エディタ",
        AppCommand::ReloadConfig => "設定 再読み込み リロード",
        AppCommand::Copy => "コピー クリップボード",
        AppCommand::Paste => "貼り付け ペースト クリップボード",
        AppCommand::AttachRemote => "リモート 接続 アタッチ",
        AppCommand::OpenRemoteDevices => "リモート 端末 許可",
        AppCommand::SendSelectionToPane => "選択 送る 送信 ペイン",
        AppCommand::ExportScrollback => "スクロールバック 書き出し 保存 履歴",
        AppCommand::DiscardRestoredHistory => "復元 履歴 破棄",
        AppCommand::CheckpointScrollback => "スクロールバック 保存 チェックポイント",
        AppCommand::PipeScrollbackToPager => "スクロールバック ページャ 履歴",
        AppCommand::Terminal(TerminalAction::Clear) => "画面 消去 クリア",
        AppCommand::Terminal(TerminalAction::ClearScrollback) => {
            "スクロールバック 消去 クリア 履歴"
        }
        AppCommand::Terminal(TerminalAction::SelectAll) => "すべて選択 全選択",
        AppCommand::FontSize(FontSizeAction::Increase) => "文字 拡大 フォント 大きく",
        AppCommand::FontSize(FontSizeAction::Decrease) => "文字 縮小 フォント 小さく",
        AppCommand::FontSize(FontSizeAction::Reset) => "文字 サイズ フォント 元に戻す",
        AppCommand::Search(SearchAction::Find) => "検索 探す",
        AppCommand::Search(SearchAction::FindNext) => "検索 次",
        AppCommand::Search(SearchAction::FindPrevious) => "検索 前",
        AppCommand::Search(SearchAction::Clear) => "検索 終了 クリア",
        AppCommand::ScrollViewport(ViewportScroll::LineUp) => "スクロール 上 1行",
        AppCommand::ScrollViewport(ViewportScroll::LineDown) => "スクロール 下 1行",
        AppCommand::ScrollViewport(ViewportScroll::PageUp) => "スクロール 上 ページ",
        AppCommand::ScrollViewport(ViewportScroll::PageDown) => "スクロール 下 ページ",
        AppCommand::ScrollViewport(ViewportScroll::Top) => "スクロール 先頭",
        AppCommand::ScrollViewport(ViewportScroll::Bottom) => "スクロール 末尾 最新",
        AppCommand::ScrollViewport(ViewportScroll::PrevPrompt) => "プロンプト 前 移動",
        AppCommand::ScrollViewport(ViewportScroll::NextPrompt) => "プロンプト 次 移動",
        AppCommand::CopyMode(CopyModeAction::CursorOnly) => "コピーモード 選択 キーボード",
        AppCommand::CopyMode(CopyModeAction::Extend(_)) => "コピーモード 選択 広げる",
        AppCommand::CopyMode(CopyModeAction::SelectLine) => "コピーモード 選択 行",
        AppCommand::NewTab => "タブ 新規 新しいタブ",
        AppCommand::NewWindow => "ウィンドウ 新規 新しいウィンドウ",
        AppCommand::NewSplitLeft => "分割 ペイン 左",
        AppCommand::NewSplitRight => "分割 ペイン 右",
        AppCommand::NewSplitUp => "分割 ペイン 上",
        AppCommand::NewSplitDown => "分割 ペイン 下",
        AppCommand::FocusDirection(Direction::Left) => "分割 ペイン 移動 左",
        AppCommand::FocusDirection(Direction::Right) => "分割 ペイン 移動 右",
        AppCommand::FocusDirection(Direction::Up) => "分割 ペイン 移動 上",
        AppCommand::FocusDirection(Direction::Down) => "分割 ペイン 移動 下",
        AppCommand::ResizeSplit(Direction::Left) => "分割 サイズ 変更 左",
        AppCommand::ResizeSplit(Direction::Right) => "分割 サイズ 変更 右",
        AppCommand::ResizeSplit(Direction::Up) => "分割 サイズ 変更 上",
        AppCommand::ResizeSplit(Direction::Down) => "分割 サイズ 変更 下",
        AppCommand::EqualizeSplits => "分割 均等 揃える",
        AppCommand::ToggleSplitZoom => "分割 ズーム 最大化",
        AppCommand::ToggleTabOverview => "一覧 オーバービュー セッション",
        AppCommand::ToggleFullscreen => "フルスクリーン 全画面",
        AppCommand::CloseTab => "タブ 閉じる ペイン セッション",
        AppCommand::SelectTab(_) => "タブ 移動 切り替え",
        AppCommand::NextTab => "タブ 次 切り替え",
        AppCommand::PrevTab => "タブ 前 切り替え",
        AppCommand::MoveTabToNewWindow => "タブ 新しいウィンドウ 移動",
        AppCommand::MoveTab(amount) if amount < 0 => "タブ 移動 左",
        AppCommand::MoveTab(_) => "タブ 移動 右",
        AppCommand::SetTabTitle => "タブ 名前 タイトル 変更",
        AppCommand::CloseWindow => "ウィンドウ 閉じる",
        AppCommand::Quit => "終了 アプリ",
        AppCommand::ToggleCommandPalette => "コマンドパレット",
        AppCommand::ToggleQuickTerminal => "クイックターミナル",
        AppCommand::ToggleScratchTerminal => "スクラッチ 使い捨て ターミナル",
        AppCommand::Float(FloatAction::New) => "フローティング 浮動 ペイン 新規",
        AppCommand::Float(FloatAction::ToggleFocus) => "フローティング 浮動 ペイン 移動",
        AppCommand::Float(FloatAction::FocusNext) => "フローティング 浮動 ペイン 次",
        AppCommand::Float(FloatAction::FocusPrevious) => "フローティング 浮動 ペイン 前",
        AppCommand::Float(FloatAction::ToggleCollapse) => "フローティング 浮動 ペイン 折りたたみ",
        AppCommand::Float(FloatAction::ToggleMaximize) => "フローティング 浮動 ペイン 最大化",
        AppCommand::Float(FloatAction::CycleAnchor) => "フローティング 浮動 ペイン 固定先",
        AppCommand::ToggleSecureKeyboardEntry => "セキュア 入力 キーボード",
        AppCommand::ToggleBackgroundOpacity => "背景 透明 不透明度",
        AppCommand::ToggleSidebar => "サイドバー セッション 一覧",
        AppCommand::ToggleAutoApprove => "自動承認 承認 許可 オートアプルーブ",
        AppCommand::ToggleEmber => "エンバー メニューバー",
        AppCommand::OpenAgentDashboard => "エージェント ダッシュボード 状況",
        AppCommand::OpenRepoBrowser => "リポジトリ ブランチ 変更",
        AppCommand::OpenWebPreview => "ウェブ プレビュー ブラウザ 表示確認 デザイン",
        AppCommand::OpenMobilePreview => "モバイル プレビュー シミュレーター エミュレーター",
        AppCommand::OpenDiscussion => "議論 相談",
        AppCommand::OpenCompetition => "比較 コンペ",
        AppCommand::OpenReview => "レビュー",
        AppCommand::OpenVerify => "検証 動作確認",
        AppCommand::OpenTasks => "タスク 課題",
        AppCommand::OpenScaffold => "準備 開発環境",
        AppCommand::OpenWorkflow => "ワークフロー",
        AppCommand::OpenEmber => "エンバー マイエージェント",
        AppCommand::OpenAgentUsage => "使用量 制限",
        AppCommand::OpenWidgetSettings => "ウィジェット 表示設定",
        AppCommand::OpenWidgetHost => "ウィジェット カタログ",
        AppCommand::OpenThemePicker => "テーマ 配色 色",
        AppCommand::ToggleProcessMonitor => "プロセス モニタ 実行中",
        AppCommand::NextNotification => {
            "承認待ち 入力待ち 失敗 通知 待ち 要対応 移動 応答終了 未読"
        }
        AppCommand::RenameSession => "セッション 名前 変更 名前を変更 サイドバー",
        AppCommand::ShowApprovalPanel => "承認待ち 承認 許可 パネル 表示",
        AppCommand::ComposePrompt => "プロンプト 作成 入力 エージェント",
        AppCommand::ReadOutput => "出力 読む 表示",
        AppCommand::Spawn(_) => "コマンド 実行 バックグラウンド",
    }
}

/// The commands the palette lists, in registry declaration order (also the
/// tie-break order for subsequence matches — v1 has no scoring).
///
/// Three variants are excluded (R-3): `ToggleCommandPalette` (self-reference,
/// like the overview's self-exclusion), `SelectTab(1..9)` (nine redundant
/// rows already reachable via `cmd+1..9`), and `Preferences` (dispatches to
/// the same GUI settings overlay as `OpenSettings`, so its row would be a
/// duplicate) — all kept in the title registry for completeness, cut only
/// from display.
pub(crate) fn command_palette_entries() -> &'static [AppCommand] {
    const ENTRIES: &[AppCommand] = &[
        AppCommand::About,
        AppCommand::EditConfigFile,
        // On macOS it would open the file the same way as the entry above.
        #[cfg(not(target_os = "macos"))]
        AppCommand::EditConfigFileInNewWindow,
        AppCommand::OpenThemePicker,
        AppCommand::OpenSettings,
        AppCommand::ToggleProcessMonitor,
        AppCommand::NextNotification,
        AppCommand::RenameSession,
        #[cfg(target_os = "macos")]
        AppCommand::ShowApprovalPanel,
        AppCommand::ComposePrompt,
        AppCommand::ReadOutput,
        AppCommand::ReloadConfig,
        AppCommand::Copy,
        AppCommand::Paste,
        AppCommand::AttachRemote,
        AppCommand::OpenRemoteDevices,
        AppCommand::SendSelectionToPane,
        AppCommand::ExportScrollback,
        AppCommand::DiscardRestoredHistory,
        AppCommand::CheckpointScrollback,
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
        AppCommand::CopyMode(CopyModeAction::CursorOnly),
        AppCommand::CopyMode(CopyModeAction::Extend(noa_grid::CopyDirection::Left)),
        AppCommand::CopyMode(CopyModeAction::Extend(noa_grid::CopyDirection::Right)),
        AppCommand::CopyMode(CopyModeAction::Extend(noa_grid::CopyDirection::Up)),
        AppCommand::CopyMode(CopyModeAction::Extend(noa_grid::CopyDirection::Down)),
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
        AppCommand::Float(FloatAction::New),
        AppCommand::Float(FloatAction::ToggleFocus),
        AppCommand::Float(FloatAction::FocusNext),
        AppCommand::Float(FloatAction::FocusPrevious),
        AppCommand::Float(FloatAction::ToggleCollapse),
        AppCommand::Float(FloatAction::ToggleMaximize),
        AppCommand::Float(FloatAction::CycleAnchor),
        AppCommand::ToggleTabOverview,
        AppCommand::ToggleFullscreen,
        AppCommand::ToggleQuickTerminal,
        AppCommand::ToggleScratchTerminal,
        AppCommand::ToggleSecureKeyboardEntry,
        // Like Ghostty, which implements it only on macOS.
        #[cfg(target_os = "macos")]
        AppCommand::ToggleBackgroundOpacity,
        AppCommand::ToggleSidebar,
        AppCommand::ToggleAutoApprove,
        AppCommand::ToggleEmber,
        AppCommand::OpenAgentDashboard,
        AppCommand::OpenRepoBrowser,
        AppCommand::OpenWebPreview,
        AppCommand::OpenMobilePreview,
        AppCommand::OpenDiscussion,
        AppCommand::OpenCompetition,
        AppCommand::OpenReview,
        AppCommand::OpenVerify,
        AppCommand::OpenTasks,
        AppCommand::OpenScaffold,
        AppCommand::OpenWorkflow,
        AppCommand::OpenEmber,
        AppCommand::OpenWidgetHost,
        AppCommand::OpenWidgetSettings,
        AppCommand::OpenAgentUsage,
        AppCommand::SetTabTitle,
        AppCommand::CloseTab,
        AppCommand::NextTab,
        AppCommand::PrevTab,
        AppCommand::MoveTab(-1),
        AppCommand::MoveTab(1),
        AppCommand::MoveTabToNewWindow,
        AppCommand::CloseWindow,
        AppCommand::Quit,
    ];
    ENTRIES
}

/// A palette entry: the command it runs and the title and description it is
/// listed and searched by — the registry's for a default entry, or a
/// `command-palette-entry`'s own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PaletteEntry {
    pub command: AppCommand,
    pub title: Cow<'static, str>,
    pub description: Cow<'static, str>,
    /// Further words the entry is found by, below title matches like the
    /// description: the registry's Japanese words for a default entry.
    pub keywords: Cow<'static, str>,
}

impl PaletteEntry {
    fn default_for(command: AppCommand) -> Self {
        Self {
            command,
            title: Cow::Borrowed(command_palette_title(command)),
            description: Cow::Borrowed(command_palette_description(command)),
            keywords: Cow::Borrowed(command_palette_keywords_ja(command)),
        }
    }
}

/// Appended to the title of a command that cannot run in the current
/// window, so Enter doing nothing is explained (PAL-3).
pub(crate) const UNAVAILABLE_SUFFIX: &str = " (unavailable here)";

/// The title a toggle carries while its state is `on`, so the row says what
/// Enter will change from (PAL-1). `None` for a command without one.
pub(crate) fn toggle_state_title(command: AppCommand, on: bool) -> Option<&'static str> {
    match (command, on) {
        (AppCommand::ToggleAutoApprove, false) => {
            Some("Toggle Auto Approve for This Tab (now off)")
        }
        (AppCommand::ToggleAutoApprove, true) => Some("Toggle Auto Approve for This Tab (now on)"),
        (AppCommand::ToggleSidebar, false) => Some("Toggle Sidebar (now hidden)"),
        (AppCommand::ToggleSidebar, true) => Some("Toggle Sidebar (now shown)"),
        _ => None,
    }
}

/// `entries` with each listed toggle's registry title replaced by its
/// [`toggle_state_title`]. An entry the config titled itself keeps its
/// title.
pub(crate) fn with_toggle_states(
    mut entries: Vec<PaletteEntry>,
    states: &[(AppCommand, bool)],
) -> Vec<PaletteEntry> {
    for entry in &mut entries {
        if entry.title != command_palette_title(entry.command) {
            continue;
        }
        if let Some(title) = states
            .iter()
            .find(|(command, _)| *command == entry.command)
            .and_then(|&(command, on)| toggle_state_title(command, on))
        {
            entry.title = Cow::Borrowed(title);
        }
    }
    entries
}

/// A session the palette can go to (SB-7): its card, the title it is listed
/// under (its name, agent and state, a waiting state first), and further
/// words it is found by (state words in English and Japanese, branch, cwd).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PaletteSession {
    pub card: SessionCardId,
    pub title: String,
    pub keywords: String,
}

/// The palette's entries when the config has no `command-palette-entry`.
pub(crate) fn default_palette_entries() -> Vec<PaletteEntry> {
    command_palette_entries()
        .iter()
        .map(|&command| PaletteEntry::default_for(command))
        .collect()
}

/// Apply the `command-palette-entry` directives in order over the defaults,
/// as Ghostty 1.4.0 does: an entry is appended, `clear` drops every entry so
/// far, and an empty value restores the defaults. An entry whose action Noa
/// has no command for is left out, with a diagnostic.
pub(crate) fn resolve_palette_entries(
    config: &[noa_config::CommandPaletteEntryConfig],
) -> (Vec<PaletteEntry>, Vec<String>) {
    let mut entries = default_palette_entries();
    let mut diagnostics = Vec::new();
    for directive in config {
        match directive {
            noa_config::CommandPaletteEntryConfig::Reset => entries = default_palette_entries(),
            noa_config::CommandPaletteEntryConfig::Clear => entries.clear(),
            noa_config::CommandPaletteEntryConfig::Entry {
                title,
                description,
                action,
            } => match crate::commands::command_from_keybind_action(action) {
                Some(command) => entries.push(PaletteEntry {
                    command,
                    title: Cow::Owned(title.clone()),
                    description: Cow::Owned(description.clone()),
                    keywords: Cow::Borrowed(""),
                }),
                None => diagnostics.push(format!(
                    "command-palette-entry `{title}`: unsupported action `{action}`; entry ignored"
                )),
            },
        }
    }
    (entries, diagnostics)
}

/// One scored fuzzy match of the query against an entry's title: the matched
/// entry's command and title, its rank `score` (higher sorts first), and the
/// char indices in the title that the query matched (`positions`, used to
/// highlight them, C).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PaletteMatch {
    pub command: AppCommand,
    pub title: Cow<'static, str>,
    pub score: i32,
    pub positions: Vec<usize>,
}

/// Rank every entry whose title matches `query` as a case-insensitive
/// subsequence, best-first (B), then, below them, every other entry whose
/// description matches as Ghostty 1.4.0 matches it ([`description_matches`]).
/// An empty query keeps every entry in declaration order (score 0, no
/// highlight). Ties keep declaration order via a *stable* sort (R-7), so
/// e.g. `Find\u{2026}` stays above `Find Next`. O(N) over the registry — one
/// pass, hand-written scoring (NFR-1).
pub(crate) fn command_palette_matches(entries: &[PaletteEntry], query: &str) -> Vec<PaletteMatch> {
    let mut matches: Vec<(bool, PaletteMatch)> = entries
        .iter()
        .filter_map(|entry| {
            if let Some((score, positions)) = fuzzy_match(query, &entry.title) {
                let found = PaletteMatch {
                    command: entry.command,
                    title: entry.title.clone(),
                    score,
                    positions,
                };
                return Some((true, found));
            }
            (description_matches(query, &entry.description)
                || keywords_match(query, &entry.keywords))
            .then(|| {
                let found = PaletteMatch {
                    command: entry.command,
                    title: entry.title.clone(),
                    score: 0,
                    positions: Vec::new(),
                };
                (false, found)
            })
        })
        .collect();
    // Stable: equal scores preserve the registry declaration order they were
    // collected in.
    matches.sort_by_key(|(by_title, found)| std::cmp::Reverse((*by_title, found.score)));
    matches.into_iter().map(|(_, found)| found).collect()
}

/// Whether `keywords` holds `query`, case-insensitively.
fn keywords_match(query: &str, keywords: &str) -> bool {
    !query.is_empty() && keywords.to_lowercase().contains(&query.to_lowercase())
}

/// Whether `description` matches `query` the way Ghostty 1.4.0 matches it
/// (`String.matchedIndices(for:)`): as a case-insensitive substring, or by
/// the initials of its words.
fn description_matches(query: &str, description: &str) -> bool {
    !query.is_empty()
        && (description.to_lowercase().contains(&query.to_lowercase())
            || initials_match(query, &description.chars().collect::<Vec<_>>()).is_some())
}

/// The positions of the words in `text` whose first letters spell `query`
/// in order, skipping words that don't (Ghostty 1.4.0's initials match:
/// "nt" finds "New Tab"). `None` when the words run out first.
fn initials_match(query: &str, text: &[char]) -> Option<Vec<usize>> {
    let mut query = query.chars().peekable();
    let mut positions = Vec::new();
    let word_starts = (0..text.len())
        .filter(|&i| !text[i].is_whitespace() && (i == 0 || text[i - 1].is_whitespace()));
    for start in word_starts {
        let Some(q) = query.peek() else {
            break;
        };
        if q.to_lowercase().eq(text[start].to_lowercase()) {
            positions.push(start);
            query.next();
        }
    }
    query.peek().is_none().then_some(positions)
}

/// Score `query` against `title` as a case-insensitive subsequence, returning
/// `(score, matched-char-positions)` or `None` when `query` is not a
/// subsequence of `title`. An empty query yields `(0, [])`. Ranking favors, in
/// descending weight: a prefix match, matches at word starts (after a space),
/// and contiguous runs — hand-rolled to avoid a `fuzzy-matcher`/`nucleo`
/// dependency (NFR-1). Greedy leftmost matching keeps it a single O(len) pass;
/// the initials of the title's words (Ghostty 1.4.0), when they spell
/// `query` and score higher, win over it — greedy matching can land inside a
/// word ("st" in "Select Tab").
pub(crate) fn fuzzy_match(query: &str, title: &str) -> Option<(i32, Vec<usize>)> {
    let title_chars: Vec<char> = title.chars().collect();
    let mut positions = Vec::new();
    let mut ti = 0usize;
    for q in query.chars() {
        loop {
            let t = *title_chars.get(ti)?;
            ti += 1;
            if q.eq_ignore_ascii_case(&t) {
                positions.push(ti - 1);
                break;
            }
        }
    }
    if positions.is_empty() {
        // Empty query: every entry matches with no highlight, no ranking.
        return Some((0, positions));
    }
    let mut best = (score_positions(&title_chars, &positions), positions);
    // Alternatives to the greedy leftmost walk, which can scatter a query
    // that the title also holds as one run ("split" → "Re[s]ize S[plit]"):
    // the initials of the title's words, and every contiguous occurrence.
    // The highest score wins; on a tie the earlier candidate stays.
    let candidates = initials_match(query, &title_chars)
        .into_iter()
        .chain(substring_matches(query, &title_chars));
    for candidate in candidates {
        let score = score_positions(&title_chars, &candidate);
        if score > best.0 {
            best = (score, candidate);
        }
    }
    Some(best)
}

/// The positions of every case-insensitive contiguous occurrence of `query`
/// in `title`.
fn substring_matches(query: &str, title: &[char]) -> Vec<Vec<usize>> {
    let query: Vec<char> = query.chars().collect();
    if query.is_empty() || query.len() > title.len() {
        return Vec::new();
    }
    (0..=title.len() - query.len())
        .filter(|&start| {
            query
                .iter()
                .zip(&title[start..])
                .all(|(q, t)| q.eq_ignore_ascii_case(t))
        })
        .map(|start| (start..start + query.len()).collect())
        .collect()
}

/// The rank of a match at `positions` in `title_chars`.
fn score_positions(title_chars: &[char], positions: &[usize]) -> i32 {
    let mut score = 0i32;
    for (k, &pos) in positions.iter().enumerate() {
        score += 1; // base weight per matched char
        let word_start = pos == 0 || title_chars[pos - 1] == ' ';
        if word_start {
            score += 8;
        }
        if k > 0 && positions[k - 1] + 1 == pos {
            score += 4; // contiguous with the previous match
        }
    }
    if positions[0] == 0 {
        score += 16; // whole query anchored at the title's front
    }
    score -= positions[0] as i32; // prefer an earlier first match
    score
}

/// The keybind hint shown for `command`, reverse-looked-up from the current
/// bindings (R-4). `None` when the command has no binding. The engine is the
/// single source of truth — no second keybind table.
pub(crate) fn command_palette_keybind(
    keybinds: &KeybindEngine,
    command: AppCommand,
) -> Option<String> {
    keybinds.chord_for(command)
}

/// The section a command belongs to (F). Only used to group the empty-query
/// view under muted headings; a non-empty query renders a flat ranked list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CommandCategory {
    /// The sessions the palette can go to; not a command section.
    Sessions,
    /// The primary flow: what waits on you, agent windows, auto approve.
    Agents,
    Application,
    Clipboard,
    View,
    Search,
    Scroll,
    Splits,
    Tabs,
    Window,
    Toggles,
}

impl CommandCategory {
    /// The heading text shown above the category's entries.
    pub(crate) fn label(self) -> &'static str {
        match self {
            CommandCategory::Sessions => "Sessions",
            CommandCategory::Agents => "Agents",
            CommandCategory::Application => "Application",
            CommandCategory::Clipboard => "Clipboard",
            CommandCategory::View => "View",
            CommandCategory::Search => "Search",
            CommandCategory::Scroll => "Scroll",
            CommandCategory::Splits => "Splits",
            CommandCategory::Tabs => "Tabs",
            CommandCategory::Window => "Window",
            CommandCategory::Toggles => "Toggles",
        }
    }

    /// Command-section display order for the grouped (empty-query) view;
    /// the sessions, when there are any, come before all of them.
    pub(crate) const ORDER: [CommandCategory; 10] = [
        CommandCategory::Agents,
        CommandCategory::Application,
        CommandCategory::Clipboard,
        CommandCategory::View,
        CommandCategory::Search,
        CommandCategory::Scroll,
        CommandCategory::Splits,
        CommandCategory::Tabs,
        CommandCategory::Window,
        CommandCategory::Toggles,
    ];
}

/// The category a command groups under (F). Exhaustive with no `_` arm (like
/// [`command_palette_title`], NFR-4): a new `AppCommand` variant fails to
/// compile here until it is filed under a section.
pub(crate) fn command_category(command: AppCommand) -> CommandCategory {
    match command {
        AppCommand::About
        | AppCommand::Preferences
        | AppCommand::EditConfigFile
        | AppCommand::EditConfigFileInNewWindow
        | AppCommand::AttachRemote
        | AppCommand::OpenRemoteDevices
        | AppCommand::OpenThemePicker
        | AppCommand::OpenSettings
        | AppCommand::ReloadConfig
        | AppCommand::Spawn(_)
        | AppCommand::Quit => CommandCategory::Application,
        AppCommand::Copy
        | AppCommand::Paste
        | AppCommand::SendSelectionToPane
        | AppCommand::Terminal(TerminalAction::SelectAll) => CommandCategory::Clipboard,
        AppCommand::ExportScrollback
        | AppCommand::ReadOutput
        | AppCommand::PipeScrollbackToPager
        | AppCommand::DiscardRestoredHistory
        | AppCommand::CheckpointScrollback => CommandCategory::Scroll,
        AppCommand::Terminal(TerminalAction::Clear)
        | AppCommand::Terminal(TerminalAction::ClearScrollback)
        | AppCommand::FontSize(_)
        | AppCommand::ToggleFullscreen
        | AppCommand::ToggleProcessMonitor
        | AppCommand::OpenRepoBrowser
        | AppCommand::OpenWebPreview
        | AppCommand::OpenMobilePreview
        | AppCommand::OpenWidgetHost
        | AppCommand::OpenWidgetSettings => CommandCategory::View,
        AppCommand::NextNotification
        | AppCommand::ShowApprovalPanel
        | AppCommand::ComposePrompt
        | AppCommand::ToggleAutoApprove
        | AppCommand::OpenAgentDashboard
        | AppCommand::OpenDiscussion
        | AppCommand::OpenCompetition
        | AppCommand::OpenReview
        | AppCommand::OpenVerify
        | AppCommand::OpenTasks
        | AppCommand::OpenScaffold
        | AppCommand::OpenWorkflow
        | AppCommand::OpenEmber
        | AppCommand::OpenAgentUsage => CommandCategory::Agents,
        AppCommand::Search(_) => CommandCategory::Search,
        AppCommand::ScrollViewport(_) => CommandCategory::Scroll,
        AppCommand::CopyMode(_) => CommandCategory::Clipboard,
        AppCommand::NewSplitLeft
        | AppCommand::NewSplitRight
        | AppCommand::NewSplitUp
        | AppCommand::NewSplitDown
        | AppCommand::FocusDirection(_)
        | AppCommand::ResizeSplit(_)
        | AppCommand::EqualizeSplits
        | AppCommand::ToggleSplitZoom
        | AppCommand::Float(_) => CommandCategory::Splits,
        AppCommand::NewTab
        | AppCommand::SetTabTitle
        | AppCommand::RenameSession
        | AppCommand::CloseTab
        | AppCommand::NextTab
        | AppCommand::PrevTab
        | AppCommand::MoveTabToNewWindow
        | AppCommand::MoveTab(_)
        | AppCommand::SelectTab(_)
        | AppCommand::ToggleTabOverview => CommandCategory::Tabs,
        AppCommand::NewWindow | AppCommand::CloseWindow => CommandCategory::Window,
        AppCommand::ToggleCommandPalette
        | AppCommand::ToggleQuickTerminal
        | AppCommand::ToggleScratchTerminal
        | AppCommand::ToggleSecureKeyboardEntry
        | AppCommand::ToggleBackgroundOpacity
        | AppCommand::ToggleSidebar
        | AppCommand::ToggleEmber => CommandCategory::Toggles,
    }
}

/// Render a config-format chord (e.g. `"cmd+shift+]"`) as macOS-style key
/// symbols (e.g. `"\u{21e7}\u{2318}]"`, ⇧⌘]) for display only (E). Modifiers
/// are emitted in the macOS-standard order ⌃⌥⇧⌘ regardless of their order in
/// the chord, with no separators, followed by the key. Purely a display
/// transform — the config/parse round-trip (`KeyTrigger::Display`) is
/// untouched.
pub(crate) fn keybind_symbols(chord: &str) -> String {
    let mut ctrl = false;
    let mut alt = false;
    let mut shift = false;
    let mut cmd = false;
    let mut key = String::new();
    for token in chord.split('+').map(str::trim).filter(|t| !t.is_empty()) {
        match token.to_ascii_lowercase().as_str() {
            "cmd" | "command" | "super" | "meta" => cmd = true,
            "ctrl" | "control" => ctrl = true,
            "alt" | "option" => alt = true,
            "shift" => shift = true,
            other => key = keybind_key_symbol(other),
        }
    }
    if !cfg!(target_os = "macos") {
        return linux_keybind_label(ctrl, alt, shift, cmd, &key);
    }
    let mut out = String::new();
    if ctrl {
        out.push('\u{2303}'); // ⌃
    }
    if alt {
        out.push('\u{2325}'); // ⌥
    }
    if shift {
        out.push('\u{21e7}'); // ⇧
    }
    if cmd {
        out.push('\u{2318}'); // ⌘
    }
    out.push_str(&key);
    out
}

/// The GNOME/KDE convention for a shortcut label (`Ctrl+Shift+P`): the
/// macOS ⌃⌥⇧⌘ glyphs mean nothing on a PC keyboard.
fn linux_keybind_label(ctrl: bool, alt: bool, shift: bool, super_key: bool, key: &str) -> String {
    let key = if key == "\u{23ce}" { "Enter" } else { key };
    [
        (ctrl, "Ctrl"),
        (alt, "Alt"),
        (shift, "Shift"),
        (super_key, "Super"),
    ]
    .into_iter()
    .filter_map(|(held, label)| held.then_some(label))
    .chain(std::iter::once(key))
    .collect::<Vec<_>>()
    .join("+")
}

/// The display glyph/label for a chord's key token (E). A single character is
/// upper-cased; named tokens map to their macOS glyph or short label.
fn keybind_key_symbol(token: &str) -> String {
    match token {
        "arrowup" | "up" => "\u{2191}".to_string(),       // ↑
        "arrowdown" | "down" => "\u{2193}".to_string(),   // ↓
        "arrowleft" | "left" => "\u{2190}".to_string(),   // ←
        "arrowright" | "right" => "\u{2192}".to_string(), // →
        "pageup" => "PgUp".to_string(),
        "pagedown" => "PgDn".to_string(),
        "home" => "Home".to_string(),
        "end" => "End".to_string(),
        "enter" | "return" => "\u{23ce}".to_string(), // ⏎
        "plus" => "+".to_string(),
        other => {
            let mut chars = other.chars();
            match (chars.next(), chars.next()) {
                (Some(ch), None) => ch.to_ascii_uppercase().to_string(),
                _ => other.to_string(),
            }
        }
    }
}

/// One row of the palette's display list (F): either a non-selectable category
/// heading (empty-query grouped view) or a selectable command entry carrying
/// the char positions in its title that the current query matched (C).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PaletteItem {
    Header(CommandCategory),
    Entry {
        command: AppCommand,
        title: Cow<'static, str>,
        positions: Vec<usize>,
    },
    /// A session Enter goes to (SB-7).
    Session {
        card: SessionCardId,
        title: String,
        positions: Vec<usize>,
    },
}

impl PaletteItem {
    fn is_entry(&self) -> bool {
        !matches!(self, PaletteItem::Header(_))
    }
}

/// The pure editable state behind an open palette: the query buffer, the
/// current display list (`items`: headers + ranked entries), and the
/// highlighted row. Holds no window/pane binding of its own (that lives in the
/// `App`-side session), so its editing/navigation logic is unit-testable
/// without a display — mirroring [`crate::search_prompt::SearchPrompt`].
pub(crate) struct CommandPalette {
    entries: Vec<PaletteEntry>,
    /// The sessions listed above the commands, most urgent first.
    sessions: Vec<PaletteSession>,
    /// The query field: the same single-line editor as the search prompt,
    /// so caret movement and the Emacs-style chords behave identically in
    /// both overlays.
    query: SearchPrompt,
    items: Vec<PaletteItem>,
    /// Index into `items`, always pointing at an [`PaletteItem::Entry`] (never
    /// a header) while any entry exists.
    selected: usize,
}

impl CommandPalette {
    /// Open over `entries` with an empty query, every entry shown grouped by
    /// category, and the first entry highlighted.
    #[cfg(test)]
    pub(crate) fn open(entries: Vec<PaletteEntry>) -> Self {
        Self::open_with_sessions(entries, Vec::new())
    }

    /// Open over `entries` with `sessions` listed first: the empty query
    /// shows them under their own heading above the commands, and a query
    /// ranks them together with the commands.
    pub(crate) fn open_with_sessions(
        entries: Vec<PaletteEntry>,
        sessions: Vec<PaletteSession>,
    ) -> Self {
        let mut palette = CommandPalette {
            entries,
            sessions,
            query: SearchPrompt::open(String::new()),
            items: Vec::new(),
            selected: 0,
        };
        palette.refilter();
        palette
    }

    pub(crate) fn query(&self) -> &str {
        self.query.buffer()
    }

    /// The caret's position in [`Self::query`], in chars.
    pub(crate) fn caret(&self) -> usize {
        self.query.split_at_caret().0.chars().count()
    }

    /// Move the query's caret. Leaves the results and highlight alone.
    pub(crate) fn move_caret(&mut self, motion: CaretMotion) -> bool {
        self.query.move_caret(motion)
    }

    /// Apply a deletion around the caret; re-filters only when text was
    /// removed, so a no-op chord keeps the highlighted row.
    pub(crate) fn delete(&mut self, deletion: Deletion) -> bool {
        let changed = self.query.delete(deletion).is_some();
        if changed {
            self.refilter();
        }
        changed
    }

    /// The display list (headers + entries) for the current query.
    pub(crate) fn items(&self) -> &[PaletteItem] {
        &self.items
    }

    /// The highlighted row's index into [`Self::items`].
    pub(crate) fn selected(&self) -> usize {
        self.selected
    }

    /// The highlighted session, or `None` when the highlight is on a command
    /// or nothing.
    pub(crate) fn selected_session(&self) -> Option<SessionCardId> {
        match self.items.get(self.selected) {
            Some(PaletteItem::Session { card, .. }) => Some(*card),
            _ => None,
        }
    }

    /// The number of selectable entries (excludes headers) — backs the palette's
    /// `shown/total` counter (A).
    pub(crate) fn entry_count(&self) -> usize {
        self.items.iter().filter(|item| item.is_entry()).count()
    }

    /// The highlighted command, or `None` when no entry is highlighted (an
    /// empty result set), so Enter is a no-op rather than an invalid index.
    pub(crate) fn selected_command(&self) -> Option<AppCommand> {
        match self.items.get(self.selected) {
            Some(PaletteItem::Entry { command, .. }) => Some(*command),
            _ => None,
        }
    }

    /// Insert a keypress's resolved text at the caret (control characters
    /// dropped, as in the search prompt), then re-filter and reset the
    /// highlight to the top (R-7).
    pub(crate) fn push_text(&mut self, text: &str) {
        if self.query.push_text(text).is_some() {
            self.refilter();
        }
    }

    /// Delete the character before the caret (Backspace), re-filter, reset
    /// the highlight (R-7).
    pub(crate) fn backspace(&mut self) {
        self.delete(Deletion::Backward);
    }

    /// Move the highlight to the previous entry, skipping headers, clamped at
    /// the first entry (no wrap, R-8).
    pub(crate) fn move_up(&mut self) {
        if let Some(prev) = self.items[..self.selected.min(self.items.len())]
            .iter()
            .rposition(PaletteItem::is_entry)
        {
            self.selected = prev;
        }
    }

    /// Move the highlight to the next entry, skipping headers, clamped at the
    /// last entry (no wrap, R-8). A no-op on an empty list.
    pub(crate) fn move_down(&mut self) {
        let from = self.selected + 1;
        if let Some(rel) = self
            .items
            .get(from..)
            .and_then(|rest| rest.iter().position(PaletteItem::is_entry))
        {
            self.selected = from + rel;
        }
    }

    /// Rebuild `items` from the query and point `selected` at the first entry.
    /// An empty query groups every entry under category headings (F); a
    /// non-empty query renders a flat, ranked, header-less list (B).
    fn refilter(&mut self) {
        let query = self.query.buffer();
        self.items = if query.is_empty() {
            let mut items = Vec::new();
            if !self.sessions.is_empty() {
                items.push(PaletteItem::Header(CommandCategory::Sessions));
                items.extend(self.sessions.iter().map(|session| PaletteItem::Session {
                    card: session.card,
                    title: session.title.clone(),
                    positions: Vec::new(),
                }));
            }
            items.extend(build_grouped_items(&self.entries));
            items
        } else {
            let sessions = session_matches(&self.sessions, query);
            let commands = command_palette_matches(&self.entries, query)
                .into_iter()
                .map(|m| {
                    let rank = (!m.positions.is_empty(), m.score);
                    let item = PaletteItem::Entry {
                        command: m.command,
                        title: m.title,
                        positions: m.positions,
                    };
                    (rank, item)
                });
            let mut ranked: Vec<_> = sessions.into_iter().chain(commands).collect();
            // Stable: a session stays above a command it ties with.
            ranked.sort_by_key(|(rank, _)| std::cmp::Reverse(*rank));
            ranked.into_iter().map(|(_, item)| item).collect()
        };
        self.selected = self
            .items
            .iter()
            .position(PaletteItem::is_entry)
            .unwrap_or(0);
    }
}

/// Every session `query` finds, with its rank: a title match by its fuzzy
/// score, then a keyword match below every title match (as a command's
/// description is).
fn session_matches(sessions: &[PaletteSession], query: &str) -> Vec<((bool, i32), PaletteItem)> {
    sessions
        .iter()
        .filter_map(|session| {
            let (rank, positions) = match fuzzy_match(query, &session.title) {
                Some((score, positions)) => ((true, score), positions),
                None if keywords_match(query, &session.keywords) => ((false, 0), Vec::new()),
                None => return None,
            };
            let item = PaletteItem::Session {
                card: session.card,
                title: session.title.clone(),
                positions,
            };
            Some((rank, item))
        })
        .collect()
}

/// Build the grouped empty-query display list: each non-empty category's
/// heading (in [`CommandCategory::ORDER`]) followed by its entries in registry
/// declaration order (F).
fn build_grouped_items(entries: &[PaletteEntry]) -> Vec<PaletteItem> {
    let mut items = Vec::new();
    for category in CommandCategory::ORDER {
        let mut pushed_header = false;
        for entry in entries {
            if command_category(entry.command) != category {
                continue;
            }
            if !pushed_header {
                items.push(PaletteItem::Header(category));
                pushed_header = true;
            }
            items.push(PaletteItem::Entry {
                command: entry.command,
                title: entry.title.clone(),
                positions: Vec::new(),
            });
        }
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every `AppCommand` variant, including the display-excluded ones, so
    /// the title-registry completeness assertion (AC-3) covers the whole
    /// enum — not just what the palette lists.
    fn all_commands() -> Vec<AppCommand> {
        let mut commands = vec![
            AppCommand::About,
            AppCommand::Preferences,
            AppCommand::EditConfigFile,
            AppCommand::EditConfigFileInNewWindow,
            AppCommand::OpenThemePicker,
            AppCommand::OpenSettings,
            AppCommand::ToggleProcessMonitor,
            AppCommand::ReloadConfig,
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
            AppCommand::ScrollViewport(ViewportScroll::LineUp),
            AppCommand::ScrollViewport(ViewportScroll::LineDown),
            AppCommand::ScrollViewport(ViewportScroll::PageUp),
            AppCommand::ScrollViewport(ViewportScroll::PageDown),
            AppCommand::ScrollViewport(ViewportScroll::Top),
            AppCommand::ScrollViewport(ViewportScroll::Bottom),
            AppCommand::ScrollViewport(ViewportScroll::PrevPrompt),
            AppCommand::ScrollViewport(ViewportScroll::NextPrompt),
            AppCommand::CopyMode(CopyModeAction::CursorOnly),
            AppCommand::CopyMode(CopyModeAction::Extend(noa_grid::CopyDirection::Left)),
            AppCommand::CopyMode(CopyModeAction::Extend(noa_grid::CopyDirection::Right)),
            AppCommand::CopyMode(CopyModeAction::Extend(noa_grid::CopyDirection::Up)),
            AppCommand::CopyMode(CopyModeAction::Extend(noa_grid::CopyDirection::Down)),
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
            AppCommand::NextTab,
            AppCommand::PrevTab,
            AppCommand::MoveTabToNewWindow,
            AppCommand::MoveTab(-1),
            AppCommand::MoveTab(1),
            AppCommand::SetTabTitle,
            AppCommand::CloseWindow,
            AppCommand::Quit,
            AppCommand::ToggleCommandPalette,
            AppCommand::ToggleQuickTerminal,
            AppCommand::ToggleSecureKeyboardEntry,
            AppCommand::ToggleBackgroundOpacity,
            AppCommand::ToggleSidebar,
            AppCommand::ToggleAutoApprove,
            AppCommand::ToggleEmber,
            AppCommand::OpenAgentDashboard,
            AppCommand::OpenRepoBrowser,
            AppCommand::OpenWebPreview,
            AppCommand::OpenMobilePreview,
            AppCommand::OpenDiscussion,
            AppCommand::OpenCompetition,
            AppCommand::OpenReview,
            AppCommand::OpenVerify,
            AppCommand::OpenTasks,
            AppCommand::OpenScaffold,
            AppCommand::OpenWorkflow,
            AppCommand::OpenEmber,
            AppCommand::OpenWidgetHost,
            AppCommand::OpenWidgetSettings,
            AppCommand::OpenAgentUsage,
        ];
        commands.extend((1..=9).map(AppCommand::SelectTab));
        commands
    }

    #[test]
    fn agent_usage_is_found_by_the_name_of_each_agent_it_shows() {
        for query in ["Claude Code", "Codex", "Antigravity"] {
            let found: Vec<AppCommand> = command_palette_matches(&default_palette_entries(), query)
                .iter()
                .map(|m| m.command)
                .collect();
            assert!(found.contains(&AppCommand::OpenAgentUsage), "{query}");
        }
    }

    #[test]
    fn workflow_editor_is_found_by_its_title_and_description() {
        for query in ["Open Workflow", "Workflow editor"] {
            let found: Vec<AppCommand> = command_palette_matches(&default_palette_entries(), query)
                .iter()
                .map(|m| m.command)
                .collect();
            assert!(found.contains(&AppCommand::OpenWorkflow), "{query}");
        }
    }

    #[test]
    fn every_command_has_a_non_empty_title() {
        // AC-3 / NFR-4: the registry is exhaustive over the enum. (The `match`
        // in `command_palette_title` has no `_` AppCommand arm, so a new
        // variant would fail to compile before this test could even run.)
        for command in all_commands() {
            assert!(
                !command_palette_title(command).is_empty(),
                "missing title for {command:?}"
            );
        }
    }

    #[test]
    fn attach_remote_is_registered_exactly_once() {
        assert_eq!(
            command_palette_entries()
                .iter()
                .filter(|command| **command == AppCommand::AttachRemote)
                .count(),
            1
        );
        assert_eq!(
            command_palette_title(AppCommand::AttachRemote),
            "Attach Remote"
        );
    }

    #[test]
    fn entries_exclude_self_and_select_tab_but_keep_everything_else() {
        // AC-4.
        let entries = command_palette_entries();
        assert!(!entries.contains(&AppCommand::ToggleCommandPalette));
        assert!(!entries.contains(&AppCommand::Preferences));
        for index in 1..=9 {
            assert!(!entries.contains(&AppCommand::SelectTab(index)));
        }
        for command in all_commands() {
            let excluded = matches!(
                command,
                AppCommand::ToggleCommandPalette
                    | AppCommand::SelectTab(_)
                    | AppCommand::Preferences
            ) || (!cfg!(target_os = "macos")
                && command == AppCommand::ToggleBackgroundOpacity)
                || (cfg!(target_os = "macos") && command == AppCommand::EditConfigFileInNewWindow);
            assert_eq!(
                entries.contains(&command),
                !excluded,
                "unexpected membership for {command:?}"
            );
        }
    }

    #[test]
    fn entries_follow_registry_declaration_order() {
        // AC-4: order matches the registry (About first, Quit last here).
        let entries = command_palette_entries();
        assert_eq!(entries.first(), Some(&AppCommand::About));
        assert_eq!(entries.last(), Some(&AppCommand::Quit));
        let new_tab = entries.iter().position(|c| *c == AppCommand::NewTab);
        let split_left = entries.iter().position(|c| *c == AppCommand::NewSplitLeft);
        let split_right = entries.iter().position(|c| *c == AppCommand::NewSplitRight);
        assert!(new_tab < split_left, "NewTab precedes NewSplitLeft");
        assert!(
            split_left < split_right,
            "Add Pane Left precedes Add Pane Right"
        );
    }

    #[test]
    fn copy_mode_actions_are_listed_and_cursor_only_is_searchable() {
        let copy_mode_commands = [
            AppCommand::CopyMode(CopyModeAction::CursorOnly),
            AppCommand::CopyMode(CopyModeAction::Extend(noa_grid::CopyDirection::Left)),
            AppCommand::CopyMode(CopyModeAction::Extend(noa_grid::CopyDirection::Right)),
            AppCommand::CopyMode(CopyModeAction::Extend(noa_grid::CopyDirection::Up)),
            AppCommand::CopyMode(CopyModeAction::Extend(noa_grid::CopyDirection::Down)),
            AppCommand::CopyMode(CopyModeAction::SelectLine),
        ];
        for command in copy_mode_commands {
            assert!(command_palette_entries().contains(&command));
        }

        let mut palette = CommandPalette::open(default_palette_entries());
        palette.push_text("enter copy mode");
        assert_eq!(
            palette.selected_command(),
            Some(AppCommand::CopyMode(CopyModeAction::CursorOnly))
        );
    }

    #[test]
    fn matches_are_case_insensitive_non_contiguous_subsequences() {
        let commands: Vec<AppCommand> = command_palette_matches(&default_palette_entries(), "add")
            .into_iter()
            .map(|m| m.command)
            .collect();
        // "add" keeps the pane-addition commands in declaration order.
        assert!(commands.contains(&AppCommand::NewSplitLeft));
        assert!(commands.contains(&AppCommand::NewSplitRight));
        assert!(commands.contains(&AppCommand::NewSplitUp));
        assert!(commands.contains(&AppCommand::NewSplitDown));
        assert!(!commands.contains(&AppCommand::Copy));

        // Equal-scoring prefix matches keep registry order across pane-addition commands.
        let left = commands.iter().position(|c| *c == AppCommand::NewSplitLeft);
        let right = commands
            .iter()
            .position(|c| *c == AppCommand::NewSplitRight);
        let up = commands.iter().position(|c| *c == AppCommand::NewSplitUp);
        let down = commands.iter().position(|c| *c == AppCommand::NewSplitDown);
        assert!(left < right);
        assert!(right < up);
        assert!(up < down);

        // Case-insensitive: "QUIT" matches "Quit Noa".
        let quit: Vec<AppCommand> = command_palette_matches(&default_palette_entries(), "QUIT")
            .into_iter()
            .map(|m| m.command)
            .collect();
        assert!(quit.contains(&AppCommand::Quit));
        assert!(!quit.contains(&AppCommand::Copy));
    }

    #[test]
    fn typing_refilters_and_resets_the_highlight() {
        // AC-8 / AC-9.
        let mut palette = CommandPalette::open(default_palette_entries());
        // Empty query is the grouped view: every entry is shown plus one
        // heading per non-empty category.
        assert_eq!(palette.entry_count(), command_palette_entries().len());
        // The highlight lands on the first *entry*, which sits just after the
        // first category heading (never on a header).
        assert!(matches!(
            palette.items()[palette.selected()],
            PaletteItem::Entry { .. }
        ));

        palette.push_text("new");
        assert_eq!(palette.query(), "new");
        assert!(palette.selected_command().is_some());
        assert!(
            palette
                .items()
                .iter()
                .all(|item| matches!(item, PaletteItem::Entry { .. })),
            "a non-empty query renders a flat, header-less list"
        );

        palette.backspace();
        assert_eq!(palette.query(), "ne");
    }

    #[test]
    fn navigation_clamps_without_wrapping() {
        // AC-10: drive a small, known three-entry list.
        let mut palette = CommandPalette::open(default_palette_entries());
        palette.query = SearchPrompt::open("x".to_string());
        palette.items = vec![
            PaletteItem::Entry {
                command: AppCommand::NewTab,
                title: command_palette_title(AppCommand::NewTab).into(),
                positions: Vec::new(),
            },
            PaletteItem::Entry {
                command: AppCommand::NewSplitRight,
                title: command_palette_title(AppCommand::NewSplitRight).into(),
                positions: Vec::new(),
            },
            PaletteItem::Entry {
                command: AppCommand::NewSplitDown,
                title: command_palette_title(AppCommand::NewSplitDown).into(),
                positions: Vec::new(),
            },
        ];
        palette.selected = 0;
        palette.move_down();
        palette.move_down();
        palette.move_down();
        assert_eq!(palette.selected(), 2, "clamps at the last row, no wrap");
        palette.move_up();
        palette.move_up();
        palette.move_up();
        assert_eq!(palette.selected(), 0, "clamps at the top, no wrap");
    }

    #[test]
    fn navigation_skips_category_headers() {
        // F: up/down land only on entries, never on the muted headings.
        let mut palette = CommandPalette::open(default_palette_entries());
        assert!(palette.query().is_empty(), "grouped view under test");
        // Walk the whole list top-to-bottom; the highlight must always sit on
        // an entry after each move.
        for _ in 0..palette.items().len() {
            assert!(
                matches!(
                    palette.items()[palette.selected()],
                    PaletteItem::Entry { .. }
                ),
                "selection never rests on a header"
            );
            palette.move_down();
        }
        // And back up.
        for _ in 0..palette.items().len() {
            assert!(matches!(
                palette.items()[palette.selected()],
                PaletteItem::Entry { .. }
            ));
            palette.move_up();
        }
    }

    #[test]
    fn find_ranks_the_exact_command_above_its_neighbors() {
        // B: typing "find" puts `Find…` above `Find Next`.
        let matches = command_palette_matches(&default_palette_entries(), "find");
        let find = matches
            .iter()
            .position(|m| m.command == AppCommand::Search(SearchAction::Find));
        let find_next = matches
            .iter()
            .position(|m| m.command == AppCommand::Search(SearchAction::FindNext));
        assert!(find < find_next, "Find… ranks above Find Next");
        assert_eq!(
            matches.first().map(|m| m.command),
            find.map(|_| AppCommand::Search(SearchAction::Find))
        );
    }

    #[test]
    fn fuzzy_match_reports_positions_and_prefix_beats_scatter() {
        // B/C: a prefix, contiguous match outranks a scattered subsequence, and
        // the reported positions are the matched char indices.
        let (prefix_score, positions) = fuzzy_match("add", "Add Pane Right").unwrap();
        assert_eq!(positions, vec![0, 1, 2]);
        let (scatter_score, _) = fuzzy_match("split", "Toggle Split Zoom").unwrap();
        assert!(prefix_score > scatter_score);
        assert!(fuzzy_match("zzz", "Add Pane Right").is_none());
        // Empty query: matches with no highlight.
        assert_eq!(fuzzy_match("", "anything"), Some((0, vec![])));
    }

    #[test]
    fn a_query_the_title_holds_as_one_run_highlights_that_run() {
        // "split" is contiguous in "Resize Split Left": the highlight is the
        // word, not "Re[s]ize S[plit]" from a greedy leftmost walk.
        let (_, positions) = fuzzy_match("split", "Resize Split Left").unwrap();
        assert_eq!(positions, vec![7, 8, 9, 10, 11]);
        // Initials still win where they are the better reading.
        let (_, positions) = fuzzy_match("nt", "New Tab").unwrap();
        assert_eq!(positions, vec![0, 4]);
    }

    #[test]
    fn the_query_is_edited_at_its_caret() {
        let mut palette = CommandPalette::open(default_palette_entries());
        palette.push_text("tab");
        palette.move_caret(CaretMotion::Start);
        palette.push_text("new ");
        assert_eq!(palette.query(), "new tab");
        assert_eq!(palette.caret(), 4);
        assert_eq!(palette.selected_command(), Some(AppCommand::NewTab));
        // A deletion that removes nothing keeps the highlighted row.
        palette.move_down();
        let highlighted = palette.selected();
        palette.move_caret(CaretMotion::End);
        assert!(!palette.delete(Deletion::ToEnd));
        assert_eq!(palette.selected(), highlighted);
        assert!(palette.delete(Deletion::WordBackward));
        assert_eq!(palette.query(), "new ");
        assert!(palette.delete(Deletion::ToStart));
        assert_eq!(palette.query(), "");
    }

    #[test]
    fn category_assignment_is_stable_for_representative_commands() {
        // F: a handful of representative bindings land in the expected section.
        assert_eq!(
            command_category(AppCommand::About),
            CommandCategory::Application
        );
        assert_eq!(
            command_category(AppCommand::Copy),
            CommandCategory::Clipboard
        );
        assert_eq!(
            command_category(AppCommand::FontSize(FontSizeAction::Increase)),
            CommandCategory::View
        );
        assert_eq!(
            command_category(AppCommand::NewSplitRight),
            CommandCategory::Splits
        );
        assert_eq!(command_category(AppCommand::NewTab), CommandCategory::Tabs);
        assert_eq!(
            command_category(AppCommand::NewWindow),
            CommandCategory::Window
        );
        // Grouped view: headers appear in ORDER and precede their entries;
        // the agent commands lead (PAL-6).
        let items = build_grouped_items(&default_palette_entries());
        assert!(matches!(
            items.first(),
            Some(PaletteItem::Header(CommandCategory::Agents))
        ));
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn keybind_symbols_render_pc_labels_off_macos() {
        assert_eq!(keybind_symbols("ctrl+shift+p"), "Ctrl+Shift+P");
        assert_eq!(
            keybind_symbols("shift+super+ctrl+alt+k"),
            "Ctrl+Alt+Shift+Super+K"
        );
        assert_eq!(keybind_symbols("ctrl+plus"), "Ctrl++");
        assert_eq!(keybind_symbols("ctrl+shift+enter"), "Ctrl+Shift+Enter");
        assert_eq!(keybind_symbols("ctrl+pageup"), "Ctrl+PgUp");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn keybind_symbols_render_macos_glyphs_in_canonical_order() {
        // E: modifiers reorder to ⌃⌥⇧⌘ and keys map to their symbols.
        assert_eq!(keybind_symbols("cmd+shift+]"), "\u{21e7}\u{2318}]");
        assert_eq!(keybind_symbols("cmd+c"), "\u{2318}C");
        assert_eq!(keybind_symbols("cmd+plus"), "\u{2318}+");
        assert_eq!(keybind_symbols("cmd+arrowup"), "\u{2318}\u{2191}");
        assert_eq!(
            keybind_symbols("shift+cmd+ctrl+alt+k"),
            "\u{2303}\u{2325}\u{21e7}\u{2318}K"
        );
        assert_eq!(keybind_symbols("pageup"), "PgUp");
        assert_eq!(keybind_symbols("cmd+enter"), "\u{2318}\u{23ce}");
    }

    #[test]
    fn enter_on_an_empty_result_set_has_no_command() {
        // AC-13: no valid index, so no dispatch and no panic.
        let mut palette = CommandPalette::open(default_palette_entries());
        palette.push_text("zzzzzz");
        assert_eq!(palette.entry_count(), 0);
        assert_eq!(palette.selected_command(), None);
    }

    // Asserts the macOS (Command-based) default chords.
    #[cfg(target_os = "macos")]
    #[test]
    fn keybind_hints_reverse_lookup_from_the_engine() {
        // AC-5.
        let engine = KeybindEngine::default();
        assert_eq!(
            command_palette_keybind(&engine, AppCommand::Copy).as_deref(),
            Some("cmd+c")
        );
        assert_eq!(
            command_palette_keybind(&engine, AppCommand::NewTab).as_deref(),
            Some("cmd+t")
        );
        assert_eq!(
            command_palette_keybind(&engine, AppCommand::Search(SearchAction::Find)).as_deref(),
            Some("cmd+f")
        );
        assert_eq!(
            command_palette_keybind(&engine, AppCommand::Quit).as_deref(),
            Some("cmd+q")
        );
        assert_eq!(
            command_palette_keybind(
                &engine,
                AppCommand::Terminal(TerminalAction::ClearScrollback)
            ),
            None
        );
    }

    #[test]
    fn initials_win_over_a_greedy_match_inside_a_word() {
        // Greedy matching takes the `t` of "Select"; the initials take "Tab".
        let (_, positions) = fuzzy_match("st", "Select Tab").unwrap();
        assert_eq!(positions, vec![0, 7]);
        assert_eq!(
            initials_match("nt", &"New Tab".chars().collect::<Vec<_>>()),
            Some(vec![0, 4])
        );
        assert_eq!(
            initials_match("nx", &"New Tab".chars().collect::<Vec<_>>()),
            None
        );
    }

    #[test]
    fn descriptions_match_below_every_title_match_without_highlight() {
        let matches = command_palette_matches(&default_palette_entries(), "prompt");
        let at = |command| matches.iter().position(|m| m.command == command).unwrap();
        let by_description = at(AppCommand::SetTabTitle);
        assert!(at(AppCommand::ComposePrompt) < by_description);
        assert!(at(AppCommand::ScrollViewport(ViewportScroll::NextPrompt)) < by_description);
        assert!(matches[by_description].positions.is_empty());

        // A description matches by substring or initials, never as a scattered subsequence.
        assert!(description_matches(
            "divider",
            "Move the split's divider up."
        ));
        assert!(description_matches("mtsd", "Move the split's divider up."));
        assert!(!description_matches("mvdr", "Move the split's divider up."));
        let divider = command_palette_matches(&default_palette_entries(), "divider");
        assert_eq!(divider.len(), 4);
        assert_eq!(divider[0].command, AppCommand::ResizeSplit(Direction::Left));
    }

    #[test]
    fn every_command_has_a_description() {
        for command in all_commands() {
            assert!(
                !command_palette_description(command).is_empty(),
                "{command:?}"
            );
        }
    }

    fn custom(
        title: &str,
        description: &str,
        action: &str,
    ) -> noa_config::CommandPaletteEntryConfig {
        noa_config::CommandPaletteEntryConfig::Entry {
            title: title.to_string(),
            description: description.to_string(),
            action: action.to_string(),
        }
    }

    #[test]
    fn a_custom_entry_is_appended_to_the_defaults_under_its_own_title() {
        let (entries, diagnostics) =
            resolve_palette_entries(&[custom("Split Right", "Side by side.", "new_split:right")]);

        assert!(diagnostics.is_empty());
        assert_eq!(entries.len(), command_palette_entries().len() + 1);
        assert_eq!(
            entries.last(),
            Some(&PaletteEntry {
                command: AppCommand::NewSplitRight,
                title: "Split Right".into(),
                description: "Side by side.".into(),
                keywords: "".into(),
            })
        );

        let mut palette = CommandPalette::open(entries);
        palette.push_text("side by");
        assert_eq!(palette.selected_command(), Some(AppCommand::NewSplitRight));
        assert!(matches!(
            palette.items().first(),
            Some(PaletteItem::Entry { title, .. }) if title == "Split Right"
        ));
    }

    /// Ghostty 1.4.0: `clear` drops the defaults too, and an empty value
    /// brings them back.
    #[test]
    fn clear_drops_every_entry_so_far_and_reset_restores_the_defaults() {
        let (entries, _) = resolve_palette_entries(&[
            noa_config::CommandPaletteEntryConfig::Clear,
            custom("New Tab", "", "new_tab"),
        ]);
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.command)
                .collect::<Vec<_>>(),
            vec![AppCommand::NewTab]
        );

        let (entries, _) = resolve_palette_entries(&[
            noa_config::CommandPaletteEntryConfig::Clear,
            noa_config::CommandPaletteEntryConfig::Reset,
        ]);
        assert_eq!(entries, default_palette_entries());

        let palette = CommandPalette::open(Vec::new());
        assert_eq!(palette.entry_count(), 0);
        assert_eq!(palette.selected_command(), None);
    }

    #[test]
    fn a_spawn_entry_is_appended_under_its_own_title() {
        let action = "spawn:~/bin/agent-dashboard --port=1,2";
        let (entries, diagnostics) =
            resolve_palette_entries(&[custom("Agent Dashboard", "", action)]);

        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        let entry = entries.last().unwrap();
        assert_eq!(entry.title, "Agent Dashboard");
        let AppCommand::Spawn(command) = entry.command else {
            panic!("{:?}", entry.command);
        };
        assert_eq!(&*command.text(), "~/bin/agent-dashboard --port=1,2");
    }

    #[test]
    fn an_empty_spawn_entry_is_left_out_with_a_diagnostic() {
        let (entries, diagnostics) = resolve_palette_entries(&[custom("Nothing", "", "spawn: ")]);

        assert_eq!(entries, default_palette_entries());
        assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    }

    #[test]
    fn an_entry_noa_has_no_command_for_is_left_out_with_a_diagnostic() {
        let (entries, diagnostics) =
            resolve_palette_entries(&[custom("Reset Font Style", "", "csi:0m")]);

        assert_eq!(entries, default_palette_entries());
        assert_eq!(diagnostics.len(), 1);
        assert!(diagnostics[0].contains("csi:0m"), "{diagnostics:?}");
    }
}

#[cfg(test)]
mod session_and_state_tests {
    use super::*;
    use crate::session_store::SessionWindowId;
    use crate::split_tree::PaneId;

    fn session(pane: u64, title: &str, keywords: &str) -> PaletteSession {
        PaletteSession {
            card: SessionCardId::new(SessionWindowId(1), PaneId::new(pane)),
            title: title.to_string(),
            keywords: keywords.to_string(),
        }
    }

    // PAL-1/SB-7: a query for the waiting state finds the waiting session
    // above the auto-approve toggle, and Enter on it names the session.
    #[test]
    fn approve_finds_the_waiting_session_before_the_auto_approve_toggle() {
        let entries = with_toggle_states(
            default_palette_entries(),
            &[(AppCommand::ToggleAutoApprove, false)],
        );
        let waiting = session(
            7,
            "approval needed \u{2014} noa (Claude Code)",
            "承認待ち approve",
        );
        let mut palette = CommandPalette::open_with_sessions(entries, vec![waiting.clone()]);
        palette.push_text("approve");
        assert_eq!(palette.selected_session(), Some(waiting.card));
        assert_eq!(palette.selected_command(), None);
        palette.move_down();
        assert!(palette.items().iter().any(|item| matches!(
            item,
            PaletteItem::Entry { command: AppCommand::ToggleAutoApprove, title, .. }
                if title == "Toggle Auto Approve for This Tab (now off)"
        )));
    }

    #[test]
    fn a_japanese_state_word_finds_the_session() {
        let mut palette = CommandPalette::open_with_sessions(
            default_palette_entries(),
            vec![session(
                3,
                "reply needed \u{2014} api (Codex)",
                "入力待ち 質問",
            )],
        );
        palette.push_text("入力待ち");
        assert_eq!(palette.selected_session(), Some(session(3, "", "").card));
    }

    // SB-7: the empty query lists the sessions first, under their own
    // heading, then the agent commands (PAL-6).
    #[test]
    fn the_empty_query_lists_sessions_then_agent_commands() {
        let palette = CommandPalette::open_with_sessions(
            default_palette_entries(),
            vec![session(1, "a", ""), session(2, "b", "")],
        );
        let items = palette.items();
        assert!(matches!(
            items[0],
            PaletteItem::Header(CommandCategory::Sessions)
        ));
        assert!(matches!(items[1], PaletteItem::Session { .. }));
        assert!(matches!(items[2], PaletteItem::Session { .. }));
        assert!(matches!(
            items[3],
            PaletteItem::Header(CommandCategory::Agents)
        ));
        assert!(matches!(
            items[4],
            PaletteItem::Entry {
                command: AppCommand::NextNotification,
                ..
            }
        ));
        assert_eq!(palette.selected(), 1);
    }

    #[test]
    fn toggle_titles_say_the_current_state_and_custom_titles_stay() {
        let entries = with_toggle_states(
            default_palette_entries(),
            &[
                (AppCommand::ToggleAutoApprove, true),
                (AppCommand::ToggleSidebar, false),
            ],
        );
        let title = |command| {
            entries
                .iter()
                .find(|entry| entry.command == command)
                .map(|entry| entry.title.to_string())
        };
        assert_eq!(
            title(AppCommand::ToggleAutoApprove).as_deref(),
            Some("Toggle Auto Approve for This Tab (now on)")
        );
        assert_eq!(
            title(AppCommand::ToggleSidebar).as_deref(),
            Some("Toggle Sidebar (now hidden)")
        );
        let custom = PaletteEntry {
            command: AppCommand::ToggleSidebar,
            title: "Sessions".into(),
            description: "".into(),
            keywords: "".into(),
        };
        let kept = with_toggle_states(vec![custom], &[(AppCommand::ToggleSidebar, true)]);
        assert_eq!(kept[0].title, "Sessions");
    }

    // PAL-2: every listed command can be found in Japanese.
    #[test]
    fn every_command_has_japanese_words_that_find_it() {
        let entries = default_palette_entries();
        for entry in &entries {
            let first = entry.keywords.split_whitespace().next();
            let Some(word) = first else {
                panic!("{} has no Japanese words", entry.title);
            };
            assert!(
                command_palette_matches(&entries, word)
                    .iter()
                    .any(|found| found.command == entry.command),
                "{word} does not find {}",
                entry.title
            );
        }
        for (query, expected) in [
            ("タブ", AppCommand::NewTab),
            ("分割", AppCommand::NewSplitRight),
            ("検索", AppCommand::Search(SearchAction::Find)),
            ("サイドバー", AppCommand::ToggleSidebar),
            ("承認待ち", AppCommand::NextNotification),
            ("リモート", AppCommand::OpenRemoteDevices),
            ("端末", AppCommand::OpenRemoteDevices),
            ("許可", AppCommand::OpenRemoteDevices),
        ] {
            assert!(
                command_palette_matches(&entries, query)
                    .iter()
                    .any(|found| found.command == expected),
                "{query}"
            );
        }
    }
}

#[cfg(test)]
mod widget_discovery_tests {
    use super::*;
    #[test]
    fn purposes_find_widgets_in_japanese() {
        for (query, expected) in [
            ("準備", AppCommand::OpenScaffold),
            ("タスク", AppCommand::OpenTasks),
            ("レビュー", AppCommand::OpenReview),
            ("検証", AppCommand::OpenVerify),
            ("使用量", AppCommand::OpenAgentUsage),
            ("ワークフロー", AppCommand::OpenWorkflow),
            ("エンバー", AppCommand::OpenEmber),
            ("マイエージェント", AppCommand::OpenEmber),
            ("相談", AppCommand::OpenEmber),
            ("記憶", AppCommand::OpenEmber),
            ("表示設定", AppCommand::OpenWidgetSettings),
        ] {
            assert!(
                command_palette_matches(&default_palette_entries(), query)
                    .iter()
                    .any(|m| m.command == expected),
                "{query}"
            );
        }
    }
    #[test]
    fn web_preview_is_found_by_each_of_its_japanese_words() {
        for query in ["プレビュー", "ウェブ", "ブラウザ", "表示確認", "デザイン"]
        {
            assert!(
                command_palette_matches(&default_palette_entries(), query)
                    .iter()
                    .any(|m| m.command == AppCommand::OpenWebPreview),
                "{query}"
            );
        }
    }
    #[test]
    fn mobile_preview_is_found_by_each_of_its_japanese_words() {
        for query in ["モバイル", "プレビュー", "シミュレーター", "エミュレーター"]
        {
            assert!(
                command_palette_matches(&default_palette_entries(), query)
                    .iter()
                    .any(|m| m.command == AppCommand::OpenMobilePreview),
                "{query}"
            );
        }
    }
    #[test]
    fn widget_settings_is_addressable() {
        let command = AppCommand::OpenWidgetSettings;
        assert_eq!(
            AppCommand::from_action_name(&command.action_name()),
            Some(command)
        );
        assert_eq!(AppCommand::from_menu_id(command.menu_id()), Some(command));
    }
}
