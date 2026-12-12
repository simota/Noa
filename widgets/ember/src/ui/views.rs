use noa_gpui_core::style::{
    AlignItems, FlexDirection, FlexWrap, JustifyContent, Rect as LayoutRect, Size as LayoutSize,
    auto, length, percent,
};
use noa_gpui_core::widgets::{
    Button, Checkbox, Container, ControlSize, PopUpButton, ScrollView, TextArea, TextField,
    TextView, Tone, Truncation,
};
use noa_gpui_core::{Length, Role, Style, StylePatch, UiTree, WidgetId};
use noa_gpui_text::TextStore;

use super::avatar::Avatar;
use super::{
    Action, ActivityFilter, EmberScreen, Ids, NOT_GIT, Page, Preview, Suggestion, artifact_title,
    excerpt, runcard, scope_description, style, visible,
};
use crate::chrome::emphasis::{self, Emphasis};
use crate::chrome::status::{self, Presence};
use crate::chrome::text::Text;
use ember::model::{AgentKind, Run, RunKind, RunStatus, Scope};

fn space(value: f32) -> f32 {
    crate::appearance::space(value)
}

const DEMO_BLOCKED: &str = "デモ表示では実行できません";
const OFFLINE: &str = "エンバーのサービスに接続していないため実行できません";
const BUSY: &str = "前の操作の完了を待っています";
const NO_BACKEND: &str = "エージェントを使える状態にしてください（設定を確認）";
const HELD: &str = "エージェントが動作中の可能性があるため削除できません";
const PREVIEWING: &str = "プレビューの準備が終わるまで待ってください";
const REUSING: &str = "再利用の準備が終わるまで待ってください";
const DIFFING: &str = "差分を読み込んでいます";
const CHANGE_NEEDS_GIT: &str = "「変更を依頼」は、Git のプロジェクトを選ぶと使えます。";
const NO_CHANGES: &str = "変更はありません";
const SAVED: &str = "保存しました";
const READING_WIDTH: f32 = 780.0;

pub(super) enum Gate {
    Untouched,
    Open,
    Blocked(&'static str),
}

/// What Ember lets the agent do, per task tier (memo D4/D8/D9).
const TIER_LINES: [&str; 5] = [
    "会話: 読み取りのみ。プロジェクトのファイルは変更できず、変更を検出すると要確認にします。",
    "調査・文書: 読み取りのみ。成果物はエンバーの保存領域に書き出します。",
    "変更: 専用の worktree で編集します。OS のサンドボックスでは囲っていません。リポジトリの作業ツリーと共有 Git 領域（設定・フック・参照・worktree 一覧）は前後で確認し、変わっていれば要確認にします。リポジトリの外への書き込みは防げず、検出もしません。",
    "変更の開始: 会話から確認なしで始まることがあります。上限はリポジトリごとに未完了の変更1件です。",
    "開発の続き: 完了した変更は Workflow に引き継げます。",
];

pub(super) fn shell_style(_narrow: bool) -> Style {
    Style {
        flex_direction: FlexDirection::Column,
        ..style::fill()
    }
}

pub(super) fn navigation_style(narrow: bool) -> Style {
    Style {
        flex_direction: FlexDirection::Row,
        flex_wrap: FlexWrap::Wrap,
        justify_content: JustifyContent::CENTER,
        align_items: AlignItems::CENTER,
        flex_shrink: 0.0,
        gap: LayoutSize {
            width: length(space(if narrow { 4.0 } else { 8.0 })),
            height: length(space(4.0)),
        },
        padding: LayoutRect {
            left: length(space(8.0)),
            right: length(space(8.0)),
            top: length(space(2.0)),
            bottom: length(space(6.0)),
        },
        ..Default::default()
    }
}

/// Text in one of the shared type roles, wrapping in its column.
pub(super) fn label(
    tree: &mut UiTree,
    parent: WidgetId,
    value: impl Into<String>,
    role: Text,
) -> WidgetId {
    tree.insert(Some(parent), role.label(value).wrap(true))
}

/// Body text a person reads past: an empty list's guidance, the welcome line.
pub(super) fn muted(tree: &mut UiTree, parent: WidgetId, value: impl Into<String>) -> WidgetId {
    tree.insert(
        Some(parent),
        Text::Body.label(value).color(Role::Muted).wrap(true),
    )
}

/// A column that shrinks below its content's width, so the one-line labels in it
/// truncate instead of pushing their neighbours out of the window.
fn shrinking(tree: &mut UiTree, parent: WidgetId, grow: f32, align: AlignItems) -> WidgetId {
    tree.insert(
        Some(parent),
        Container::new(Style {
            flex_direction: FlexDirection::Column,
            align_items: align,
            flex_grow: grow,
            flex_shrink: 1.0,
            min_size: LayoutSize {
                width: length(0.0),
                height: auto(),
            },
            gap: LayoutSize {
                width: length(0.0),
                height: length(space(2.0)),
            },
            ..Default::default()
        }),
    )
}

/// One line of text that is cut with an ellipsis where its column ends; the whole
/// text stays in its accessible name.
fn one_line(
    tree: &mut UiTree,
    parent: WidgetId,
    value: &str,
    role: Text,
    cut: Truncation,
) -> WidgetId {
    let id = tree.insert(Some(parent), role.label(value).truncation(cut));
    tree.set_accessible_label(id, value);
    id
}

pub(super) fn button(
    tree: &mut UiTree,
    parent: WidgetId,
    title: &str,
    action: Action,
    actions: &mut Vec<(WidgetId, Action)>,
) -> WidgetId {
    styled_button(tree, parent, title, Emphasis::Normal, action, actions)
}

pub(super) fn quiet_button(
    tree: &mut UiTree,
    parent: WidgetId,
    title: &str,
    action: Action,
    actions: &mut Vec<(WidgetId, Action)>,
) -> WidgetId {
    styled_button(tree, parent, title, Emphasis::Quiet, action, actions)
}

pub(super) fn primary_button(
    tree: &mut UiTree,
    parent: WidgetId,
    title: &str,
    action: Action,
    actions: &mut Vec<(WidgetId, Action)>,
) -> WidgetId {
    let id = styled_button(tree, parent, title, Emphasis::Primary, action, actions);
    style::pill(tree, id, true);
    id
}

fn styled_button(
    tree: &mut UiTree,
    parent: WidgetId,
    title: &str,
    emphasis: Emphasis,
    action: Action,
    actions: &mut Vec<(WidgetId, Action)>,
) -> WidgetId {
    let id = tree.insert(
        Some(parent),
        emphasis::button(title, emphasis).control_size(ControlSize::Regular),
    );
    style::pill(tree, id, false);
    actions.push((id, action));
    id
}

fn rule(tree: &mut UiTree, parent: WidgetId) {
    let id = tree.insert(
        Some(parent),
        Container::new(Style {
            size: LayoutSize {
                width: auto(),
                height: length(1.0),
            },
            flex_shrink: 0.0,
            ..Default::default()
        })
        .background(Role::Separator),
    );
    style::reading_width(tree, id, READING_WIDTH);
}

fn column(tree: &mut UiTree, parent: WidgetId, padding: f32) -> WidgetId {
    let id = tree.insert(
        Some(parent),
        Container::column().padding(space(padding)).gap(space(10.0)),
    );
    style::wide(tree, id);
    id
}

/// A page's fixed band above its scrolling content: tight above and below, so the
/// content keeps the height a short window has.
fn band(tree: &mut UiTree, parent: WidgetId) -> WidgetId {
    let id = tree.insert(
        Some(parent),
        Container::new(Style {
            flex_direction: FlexDirection::Column,
            flex_shrink: 0.0,
            gap: LayoutSize {
                width: length(0.0),
                height: length(space(6.0)),
            },
            padding: LayoutRect {
                left: length(space(16.0)),
                right: length(space(16.0)),
                top: length(space(6.0)),
                bottom: length(space(8.0)),
            },
            ..Default::default()
        }),
    );
    style::reading_width(tree, id, READING_WIDTH);
    id
}

pub(super) fn row(tree: &mut UiTree, parent: WidgetId) -> WidgetId {
    tree.insert(
        Some(parent),
        Container::wrapping_row(space(8.0), space(6.0)).align_items(AlignItems::CENTER),
    )
}

fn spacer(tree: &mut UiTree, parent: WidgetId) {
    tree.insert(Some(parent), Container::row().grow(1.0));
}

fn input(tree: &mut UiTree, parent: WidgetId, name: &str) -> WidgetId {
    let id = tree.insert(Some(parent), TextField::new(name, 0.0));
    style::wide(tree, id);
    tree.set_accessible_label(id, name);
    id
}

fn search_patch() -> StylePatch {
    let mut patch = StylePatch::default();
    patch.flex_grow = Some(1.0);
    patch.min_width = Some(Length::Px(180.0));
    patch.max_width = Some(Length::Percent(1.0));
    patch
}

/// The search row a toggle opens: the field, then search and clear.
fn search_controls(
    tree: &mut UiTree,
    parent: WidgetId,
    name: &str,
    search: Action,
    clear: Action,
    actions: &mut Vec<(WidgetId, Action)>,
) -> (WidgetId, WidgetId) {
    let controls = row(tree, parent);
    let field = tree.insert(Some(controls), TextField::new(name, 220.0));
    tree.set_inline_style(field, search_patch());
    tree.set_accessible_label(field, name);
    let go = button(tree, controls, "検索", search, actions);
    tree.set_accessible_label(go, format!("{name} (Return)"));
    let clear = button(tree, controls, "解除", clear, actions);
    tree.set_accessible_label(clear, "検索を解除して閉じる (Esc)");
    (controls, field)
}

fn reuse_controls(
    tree: &mut UiTree,
    parent: WidgetId,
    page: Page,
    actions: &mut Vec<(WidgetId, Action)>,
) -> (WidgetId, WidgetId) {
    let panel = tree.insert(Some(parent), Container::column().gap(space(4.0)));
    let label = tree.insert(Some(panel), Text::Note.label("").wrap(true).max_lines(2));
    let controls = row(tree, panel);
    button(
        tree,
        controls,
        "参照内容を確認",
        Action::ReviewReuse(page),
        actions,
    );
    button(
        tree,
        controls,
        "利用を解除",
        Action::ClearReuse(page),
        actions,
    );
    (panel, label)
}

/// A multi-line editor in a box of `lines` text lines at the saved text scale.
fn area(tree: &mut UiTree, parent: WidgetId, name: &str, lines: u32) -> WidgetId {
    let height = crate::appearance::font(14.0) * 1.45 * lines as f32 + space(12.0);
    let scroller = tree.insert(
        Some(parent),
        ScrollView::new(Style {
            size: LayoutSize {
                width: auto(),
                height: length(height),
            },
            min_size: LayoutSize {
                width: length(0.0),
                height: length(height),
            },
            flex_shrink: 0.0,
            ..Default::default()
        })
        .vertical(true),
    );
    let id = tree.insert(Some(scroller), TextArea::new(name).min_lines(lines));
    style::wide(tree, id);
    tree.set_accessible_label(id, name);
    id
}

/// A card that sets a form apart from the list below it.
fn form_card(tree: &mut UiTree, parent: WidgetId) -> WidgetId {
    let id = tree.insert(
        Some(parent),
        Container::column()
            .padding(space(14.0))
            .gap(space(8.0))
            .background(Role::Surface)
            .border(1.0, Role::Separator)
            .radius(18.0),
    );
    style::wide(tree, id);
    id
}

pub(super) fn build(tree: &mut UiTree, avatar: Option<Avatar>) -> (Ids, Vec<(WidgetId, Action)>) {
    let mut actions = Vec::new();
    let root = tree.insert(
        None,
        Container::new(style::root()).background(Role::Background),
    );
    // Header band: who (Ember and the agent it runs on), then the scope every page reads.
    let top = tree.insert(
        Some(root),
        Container::new(Style {
            flex_direction: FlexDirection::Row,
            align_items: AlignItems::CENTER,
            flex_shrink: 0.0,
            gap: LayoutSize {
                width: length(space(10.0)),
                height: length(0.0),
            },
            padding: LayoutRect {
                left: length(space(16.0)),
                right: length(space(16.0)),
                top: length(space(8.0)),
                bottom: length(space(4.0)),
            },
            size: LayoutSize {
                width: percent(1.0),
                height: auto(),
            },
            ..Default::default()
        }),
    );
    style::avatar(tree, top, 44.0, avatar);
    let brand = shrinking(tree, top, 1.0, AlignItems::START);
    one_line(tree, brand, "エンバー", Text::Screen, Truncation::Tail);
    let status = one_line(tree, brand, "接続中…", Text::Note, Truncation::Tail);
    let scope_box = shrinking(tree, top, 0.0, AlignItems::END);
    let scope = tree.insert(
        Some(scope_box),
        PopUpButton::new(["個人の会話", "プロジェクト"])
            .control_size(crate::chrome::controls::control_size(ControlSize::Small)),
    );
    tree.set_accessible_label(scope, "会話と依頼の参照範囲");
    let scope_label = one_line(
        tree,
        scope_box,
        "すべての会話（個人）",
        Text::Note,
        Truncation::Middle,
    );
    let shell = tree.insert(Some(root), Container::new(shell_style(false)));
    let navigation = tree.insert(Some(shell), Container::new(navigation_style(false)));
    let navigation_buttons = Page::ALL.map(|page| {
        let id = quiet_button(
            tree,
            navigation,
            page.label(),
            Action::Page(page),
            &mut actions,
        );
        tree.set_accessible_label(id, format!("{}を表示", page.label()));
        id
    });
    let content = tree.insert(Some(shell), Container::new(style::column()));
    let pages = Page::ALL.map(|_| tree.insert(Some(content), Container::new(style::column())));

    let conversation = pages[Page::Conversation.index()];
    let history_header = band(tree, conversation);
    let history_navigation = row(tree, history_header);
    let history_summary = label(tree, history_navigation, "", Text::Note);
    let history_older = button(
        tree,
        history_navigation,
        "前の60件",
        Action::OlderHistory,
        &mut actions,
    );
    let history_newer = button(
        tree,
        history_navigation,
        "次の60件",
        Action::NewerHistory,
        &mut actions,
    );
    let history_latest = button(
        tree,
        history_navigation,
        "最新へ",
        Action::LatestHistory,
        &mut actions,
    );
    spacer(tree, history_navigation);
    let history_search_toggle = quiet_button(
        tree,
        history_navigation,
        "会話を検索",
        Action::OpenSearch(Page::Conversation),
        &mut actions,
    );
    tree.set_accessible_label(history_search_toggle, "この範囲の会話を検索 (⌘F)");
    let (history_search_row, history_search) = search_controls(
        tree,
        history_header,
        "この範囲の全会話を検索",
        Action::SearchHistory,
        Action::ClearHistorySearch,
        &mut actions,
    );
    rule(tree, conversation);
    let history_scroll = tree.insert(
        Some(conversation),
        ScrollView::new(style::fill())
            .vertical(true)
            .follows_end(true),
    );
    let history = column(tree, history_scroll, 24.0);
    let compose = column(tree, conversation, 10.0);
    style::reading_width(tree, compose, READING_WIDTH);
    let compose_card = tree.insert(
        Some(compose),
        Container::column()
            .padding(space(12.0))
            .gap(space(6.0))
            .background(Role::Surface)
            .border(1.0, Role::Separator)
            .radius(24.0),
    );
    let (conversation_reuse, conversation_reuse_label) =
        reuse_controls(tree, compose_card, Page::Conversation, &mut actions);
    let composer = area(tree, compose_card, "エンバーにメッセージ…", 2);
    let mut composer_style = StylePatch::default();
    composer_style.width = Some(Length::Percent(1.0));
    composer_style.min_width = Some(Length::Px(0.0));
    composer_style.max_width = Some(Length::Percent(1.0));
    composer_style.border_width = Some(0.0);
    composer_style.background_color = Some(Role::Surface.into());
    composer_style.border_radius = Some(12.0);
    tree.set_inline_style(composer, composer_style.clone());
    let compose_actions = row(tree, compose_card);
    button(
        tree,
        compose_actions,
        "＋ 資料を添える",
        Action::Attachments,
        &mut actions,
    );
    let change = button(
        tree,
        compose_actions,
        "変更を依頼",
        Action::Suggest(Suggestion::Change),
        &mut actions,
    );
    tree.set_accessible_label(change, "専用の worktree での変更を依頼する下書きを開く");
    label(
        tree,
        compose_actions,
        if cfg!(target_os = "macos") {
            "⌘ Enter で送信"
        } else {
            "Ctrl Enter で送信"
        },
        Text::Note,
    );
    spacer(tree, compose_actions);
    let send = primary_button(tree, compose_actions, "↑ 送信", Action::Send, &mut actions);
    tree.set_accessible_label(send, "メッセージを送信");
    let stop = button(
        tree,
        compose_actions,
        "応答を停止",
        Action::StopConversation,
        &mut actions,
    );

    let requests = pages[Page::Requests.index()];
    let request_header = band(tree, requests);
    let header_row = row(tree, request_header);
    label(tree, header_row, "アクティビティ", Text::Screen);
    let activity_summary = label(tree, header_row, "任せた仕事と、届いた成果物。", Text::Note);
    let filters = row(tree, request_header);
    let activity_filters = ActivityFilter::ALL.map(|filter| {
        quiet_button(
            tree,
            filters,
            filter.label(),
            Action::FilterActivity(filter),
            &mut actions,
        )
    });
    spacer(tree, filters);
    let archive_toggle = quiet_button(
        tree,
        filters,
        "保管済みも表示",
        Action::ShowArchived,
        &mut actions,
    );
    let activity_search_toggle = quiet_button(
        tree,
        filters,
        "依頼を検索",
        Action::OpenSearch(Page::Requests),
        &mut actions,
    );
    tree.set_accessible_label(
        activity_search_toggle,
        "依頼・結果・エラー・成果物名を検索 (⌘F)",
    );
    let new_request = button(
        tree,
        filters,
        "＋ 新しい依頼",
        Action::NewRequest,
        &mut actions,
    );
    tree.set_accessible_label(new_request, "新しい依頼の入力欄を開く");
    let (activity_search_row, activity_search) = search_controls(
        tree,
        request_header,
        "依頼・結果・エラー・成果物名を検索",
        Action::SearchActivity,
        Action::ClearActivitySearch,
        &mut actions,
    );
    let activity_hidden = row(tree, request_header);
    let activity_hidden_tag = tree.insert(
        Some(activity_hidden),
        crate::chrome::tag::Tag::new("").tone(Tone::Warning),
    );
    label(
        tree,
        activity_hidden,
        "の依頼が検索に一致せず、一覧に出ていません。",
        Text::Note,
    );
    let activity_show_attention = button(
        tree,
        activity_hidden,
        "検索を解除して要確認を表示",
        Action::ShowAttention,
        &mut actions,
    );
    tree.set_hidden(activity_hidden, true);
    let request_scroll = tree.insert(
        Some(requests),
        ScrollView::new(style::fill()).vertical(true),
    );
    let request_body = column(tree, request_scroll, 16.0);
    let request_frame = column(tree, request_body, 0.0);
    style::reading_width(tree, request_frame, READING_WIDTH);
    let request_card = form_card(tree, request_frame);
    let kind_row = row(tree, request_card);
    label(tree, kind_row, "新しい依頼", Text::Heading);
    let kind = tree.insert(
        Some(kind_row),
        PopUpButton::new(["文書の作成", "選択資料の調査", "変更（専用の worktree）"])
            .control_size(crate::chrome::controls::control_size(ControlSize::Small)),
    );
    tree.set_accessible_label(kind, "依頼の種類");
    spacer(tree, kind_row);
    let close_request = quiet_button(
        tree,
        kind_row,
        "閉じる",
        Action::CloseRequestForm,
        &mut actions,
    );
    tree.set_accessible_label(close_request, "新しい依頼の入力欄を閉じる");
    let (request_reuse, request_reuse_label) =
        reuse_controls(tree, request_card, Page::Requests, &mut actions);
    let objective = area(
        tree,
        request_card,
        "目的と、どんな成果物がほしいかを入力",
        3,
    );
    let request_buttons = row(tree, request_card);
    button(
        tree,
        request_buttons,
        "資料を添える",
        Action::Attachments,
        &mut actions,
    );
    let start = primary_button(
        tree,
        request_buttons,
        "この内容を任せる",
        Action::Start,
        &mut actions,
    );
    let form_note = label(tree, request_card, "", Text::Note);
    let request_list = column(tree, request_body, 0.0);
    style::reading_width(tree, request_list, READING_WIDTH);

    let memory = pages[Page::Memory.index()];
    let memory_heading = band(tree, memory);
    let memory_title = row(tree, memory_heading);
    label(tree, memory_title, "記憶", Text::Screen);
    label(
        tree,
        memory_title,
        "自分で保存した内容だけを使います。現在の範囲で使える記憶を表示しています。",
        Text::Note,
    );
    let memory_scroll = tree.insert(Some(memory), ScrollView::new(style::fill()).vertical(true));
    let memory_body = column(tree, memory_scroll, 16.0);
    let memory_frame = column(tree, memory_body, 0.0);
    style::reading_width(tree, memory_frame, READING_WIDTH);
    let memory_form = form_card(tree, memory_frame);
    let memory_row = row(tree, memory_form);
    label(tree, memory_row, "保存内容と範囲", Text::Heading);
    let memory_scope = tree.insert(
        Some(memory_row),
        PopUpButton::new(["すべての会話", "プロジェクト限定"])
            .control_size(crate::chrome::controls::control_size(ControlSize::Small)),
    );
    tree.set_accessible_label(memory_scope, "記憶を使う範囲");
    let memory_scope_label = tree.insert(
        Some(memory_form),
        Text::Note.label("").wrap(true).max_lines(2),
    );
    let memory_text = area(tree, memory_form, "覚えておいてほしいことを入力", 3);
    let memory_buttons = row(tree, memory_form);
    let memory_save = primary_button(
        tree,
        memory_buttons,
        "記憶に保存",
        Action::SaveMemory,
        &mut actions,
    );
    button(
        tree,
        memory_buttons,
        "入力をクリア",
        Action::NewMemory,
        &mut actions,
    );
    let memory_list = column(tree, memory_body, 0.0);
    style::reading_width(tree, memory_list, READING_WIDTH);

    let settings = pages[Page::Settings.index()];
    let settings_scroll = tree.insert(
        Some(settings),
        ScrollView::new(style::fill()).vertical(true),
    );
    let settings_body = column(tree, settings_scroll, 22.0);
    style::reading_width(tree, settings_body, READING_WIDTH);
    label(tree, settings_body, "設定", Text::Screen);
    let backend_notice = label(
        tree,
        settings_body,
        "接続設定を確認しています。",
        Text::Note,
    );
    label(tree, settings_body, "エージェント", Text::Heading);
    let agent_row = row(tree, settings_body);
    let agents = AgentKind::ALL.map(|kind| {
        let id = button(
            tree,
            agent_row,
            kind.command(),
            Action::PickAgent(kind),
            &mut actions,
        );
        tree.set_accessible_label(
            id,
            format!("{} を応答するエージェントにする", kind.command()),
        );
        id
    });
    let agent_notes = AgentKind::ALL.map(|_| label(tree, settings_body, "", Text::Note));
    let responsibilities = tree.insert(
        Some(settings_body),
        Container::column()
            .padding(space(14.0))
            .gap(space(7.0))
            .background(Role::Surface)
            .radius(8.0),
    );
    label(
        tree,
        responsibilities,
        "エージェントにさせること",
        Text::Heading,
    );
    for line in TIER_LINES {
        label(tree, responsibilities, line, Text::Note);
    }
    label(
        tree,
        settings_body,
        "モデルと思考量は、依頼の種類に合わせてエンバーが選びます。",
        Text::Note,
    );
    let notifications = tree.insert(
        Some(settings_body),
        Checkbox::new("依頼の完了・失敗を知らせる"),
    );
    let settings_actions = row(tree, settings_body);
    let settings_save = primary_button(
        tree,
        settings_actions,
        "エージェントと通知を保存",
        Action::SaveSettings,
        &mut actions,
    );
    label(tree, settings_body, "参照するプロジェクト", Text::Heading);
    let project_path = input(tree, settings_body, "プロジェクトのフォルダーのパス");
    let project_actions = row(tree, settings_body);
    button(
        tree,
        project_actions,
        "このプロジェクトを選ぶ",
        Action::ApplyProject,
        &mut actions,
    );
    label(
        tree,
        settings_body,
        "選ぶだけでは送信しません。依頼を実行すると、エージェントはこのプロジェクト内のファイルを読み取れます。添付する資料は内容を確認してから選べます。",
        Text::Note,
    );
    let connection = tree.insert(
        Some(settings_body),
        Container::column()
            .padding(space(14.0))
            .gap(space(8.0))
            .background(Role::Surface)
            .radius(8.0),
    );
    label(tree, connection, "接続設定", Text::Heading);
    let reconnect_row = row(tree, connection);
    button(
        tree,
        reconnect_row,
        "再接続",
        Action::Reconnect,
        &mut actions,
    );
    label(
        tree,
        connection,
        "エンバーは選んだエージェントを Noa のペイン（エンバーのボード）で動かします。各エージェントにはログインしておいてください。",
        Text::Note,
    );
    label(
        tree,
        connection,
        format!(
            "Noa の設定ファイルに次の2行が必要です。追加後は Noa を再起動して再接続してください。\n{}",
            ember::model::SERVER_CONFIG_LINES
        ),
        Text::Note,
    );
    label(
        tree,
        settings_body,
        "Noa終了・端末スリープ・接続断の後は実行状態を確認します。確認できない結果を完了扱いにしません。",
        Text::Note,
    );
    let data_actions = row(tree, settings_body);
    button(
        tree,
        data_actions,
        "保存データを表示",
        Action::Export,
        &mut actions,
    );
    button(
        tree,
        data_actions,
        "この範囲の会話と依頼を削除…",
        Action::ClearConversation,
        &mut actions,
    );

    let preview_page = tree.insert(
        Some(content),
        Container::new(style::column())
            .padding(space(18.0))
            .gap(space(12.0)),
    );
    let preview_row = row(tree, preview_page);
    let preview_back = button(
        tree,
        preview_row,
        "戻る",
        Action::ClosePreview,
        &mut actions,
    );
    tree.set_accessible_label(preview_back, "プレビューを閉じて戻る (Esc)");
    let preview_title = label(tree, preview_row, "", Text::Screen);
    let preview_note = label(tree, preview_page, "", Text::Note);
    let preview_body = tree.insert(
        Some(preview_page),
        TextView::new(400.0).fill_height().read_only(true),
    );
    style::wide(tree, preview_body);
    tree.set_accessible_label(preview_body, "資料と成果物の内容");
    let preview_actions = row(tree, preview_page);
    let preview_share = button(
        tree,
        preview_actions,
        "この内容を共有",
        Action::SharePreview,
        &mut actions,
    );
    let preview_open = button(
        tree,
        preview_actions,
        "Workflowの開始画面を開く",
        Action::OpenHandoff,
        &mut actions,
    );
    let preview_confirm = tree.insert(
        Some(preview_actions),
        crate::chrome::destructive::button("削除する").control_size(ControlSize::Regular),
    );
    style::pill(tree, preview_confirm, false);
    crate::chrome::destructive::set_armed(tree, preview_confirm, false);
    actions.push((preview_confirm, Action::Confirm));

    let share_panel = column(tree, root, 12.0);
    style::reading_width(tree, share_panel, READING_WIDTH);
    label(tree, share_panel, "共有する資料", Text::Heading);
    let attachment_path = input(tree, share_panel, "資料ファイルの絶対パス");
    let attachment_buttons = row(tree, share_panel);
    let preview_file = button(
        tree,
        attachment_buttons,
        "内容を確認",
        Action::PreviewFile,
        &mut actions,
    );
    button(
        tree,
        attachment_buttons,
        "共有資料を外す",
        Action::ClearAttachments,
        &mut actions,
    );
    label(
        tree,
        share_panel,
        "内容を確認してから共有できます。送信時点の内容を読み取ります。",
        Text::Note,
    );
    let attachment_summary = label(tree, root, "", Text::Note);
    let editors = vec![
        (composer, composer_style),
        (objective, style::wide_patch()),
        (memory_text, style::wide_patch()),
        (project_path, style::wide_patch()),
        (attachment_path, style::wide_patch()),
        (history_search, search_patch()),
        (activity_search, search_patch()),
    ];
    let (status_bar, trailing) = status::status_bar(tree, root, (0.0, 360.0));
    let retry = button(
        tree,
        trailing,
        "受付を再確認",
        Action::RetryPending,
        &mut actions,
    );
    (
        Ids {
            shell,
            navigation,
            navigation_buttons,
            pages,
            status,
            status_bar,
            retry,
            scope,
            scope_label,
            history,
            history_scroll,
            history_search,
            history_search_row,
            history_search_toggle,
            history_summary,
            history_older,
            history_newer,
            history_latest,
            composer,
            send,
            stop,
            request_list,
            request_scroll,
            request_form: request_frame,
            new_request,
            close_request,
            objective,
            activity_search,
            activity_search_row,
            activity_search_toggle,
            activity_hidden,
            activity_hidden_tag,
            activity_show_attention,
            reuse_panels: [conversation_reuse, request_reuse],
            reuse_labels: [conversation_reuse_label, request_reuse_label],
            kind,
            start,
            archive_toggle,
            activity_filters,
            activity_summary,
            memory_list,
            memory_scroll,
            memory_text,
            memory_scope,
            memory_scope_label,
            memory_save,
            agents,
            agent_notes,
            form_note,
            notifications,
            project_path,
            settings_save,
            backend_notice,
            share_panel,
            attachment_path,
            attachment_summary,
            preview_file,
            preview_page,
            preview_back,
            preview_title,
            preview_body,
            preview_note,
            preview_share,
            preview_open,
            preview_confirm,
            editors,
        },
        actions,
    )
}

impl EmberScreen {
    /// Whether the activity list shows `run` under `filter`, search aside: the
    /// scope, the kind and the archived-run toggle.
    fn activity_run_listed(&self, run: &Run, filter: ActivityFilter) -> bool {
        run.scope == self.scope
            && (run.kind != RunKind::Conversation
                || ActivityFilter::NeedsAttention.matches(run.status))
            && (self.show_archived || !run.archived)
            && filter.matches(run.status)
    }

    pub(super) fn activity_run_matches(&self, run: &Run, filter: ActivityFilter) -> bool {
        self.activity_run_listed(run, filter) && self.activity_matches(run)
    }

    /// The runs of the scope that wait on the person, whatever the search says:
    /// the tab's 要確認 count, so a search cannot hide work waiting on someone.
    pub(super) fn attention_total(&self) -> usize {
        self.view
            .state
            .runs
            .iter()
            .filter(|run| self.activity_run_listed(run, ActivityFilter::NeedsAttention))
            .count()
    }

    pub(super) fn sync_chrome(&mut self) {
        self.reset_discovery_scope();
        let counts = ActivityFilter::ALL.map(|filter| {
            self.view
                .state
                .runs
                .iter()
                .filter(|run| self.activity_run_matches(run, filter))
                .count()
        });
        let attention = self.attention_total();
        let hidden = attention.saturating_sub(counts[3]);
        self.tree.set_hidden(self.ids.activity_hidden, hidden == 0);
        if hidden > 0 {
            let tag = format!("要確認 {hidden}件");
            self.tree.update::<crate::chrome::tag::Tag, _>(
                self.ids.activity_hidden_tag,
                |tag_widget, cx| tag_widget.set_text(cx, tag),
            );
            self.tree.set_accessible_label(
                self.ids.activity_show_attention,
                format!("検索を解除して要確認の依頼 {attention}件を表示"),
            );
        }
        let agent = self.picked_agent().command();
        let status = if self.demo {
            format!("{agent} · サンプルの会話と依頼")
        } else if !self.connected {
            format!("{agent} · 設定から再接続できます")
        } else if !self.view.backend_available() {
            format!("{agent} · 設定から接続してください")
        } else if counts[1] > 0 {
            format!(
                "{} · {}件の依頼を進めています",
                self.picked_agent().command(),
                counts[1]
            )
        } else {
            format!("{} · 相談を受け付けています", self.picked_agent().command())
        };
        self.tree
            .set_accessible_label(self.ids.status, status.clone());
        self.label(self.ids.status, status);
        let presence = if self.demo {
            Some(Presence::demo(""))
        } else if !self.connected {
            Some(Presence::new(
                "未接続",
                Tone::Critical,
                "エンバーのサービスに接続していません",
            ))
        } else {
            None
        };
        let notice = if !self.notice.is_empty() {
            self.notice.clone()
        } else if let Some(notice) = self.view.notice.clone() {
            notice
        } else if presence.is_some() && !self.demo {
            "エンバーのサービスに接続していません。設定から再接続してください。".to_owned()
        } else {
            String::new()
        };
        status::show_status(
            &mut self.tree,
            &self.ids.status_bar,
            presence.as_ref(),
            &excerpt(&notice, 700),
        );
        let scope = excerpt(&scope_description(&self.scope), 72);
        self.tree
            .set_accessible_label(self.ids.scope_label, format!("参照範囲: {scope}"));
        self.label(self.ids.scope_label, scope);
        self.label(
            self.ids.activity_summary,
            format!(
                "{} · {}件 · 進行中 {} · 完了 {} · 要確認 {}{}",
                excerpt(&self.scope.label(), 32),
                counts[0],
                counts[1],
                counts[2],
                counts[3],
                if self.activity_query.is_empty() {
                    ""
                } else {
                    " · 検索中"
                },
            ),
        );
        let messages = self.history_matches();
        let (start, end) = self.history_range(&messages);
        let total = messages.len();
        self.label(
            self.ids.history_summary,
            if total == 0 {
                if self.history_query.is_empty() {
                    "会話はまだありません"
                } else {
                    "一致する会話はありません"
                }
                .into()
            } else {
                format!(
                    "{}–{} / {}件{}",
                    start + 1,
                    end,
                    total,
                    if self.history_query.is_empty() {
                        ""
                    } else {
                        " · 検索中"
                    }
                )
            },
        );
        self.tree.set_enabled(self.ids.history_older, start > 0);
        self.tree.set_enabled(self.ids.history_newer, end < total);
        self.tree
            .set_enabled(self.ids.history_latest, self.history_anchor.is_some());
        let one_page = start == 0 && end == total && self.history_anchor.is_none();
        for id in [
            self.ids.history_older,
            self.ids.history_newer,
            self.ids.history_latest,
        ] {
            self.tree.set_hidden(id, one_page);
        }
        for (index, page) in [Page::Conversation, Page::Requests].into_iter().enumerate() {
            self.tree.set_hidden(
                self.ids.reuse_panels[index],
                self.reuse_drafts[index].is_none(),
            );
            if let Some(draft) = &self.reuse_drafts[index] {
                let message = self.reuse_summary(draft, page);
                self.label(self.ids.reuse_labels[index], message);
            }
            let compatible = self.reuse_drafts[index]
                .as_ref()
                .is_none_or(|draft| draft.scope == self.scope);
            if !compatible && self.page == page {
                self.label(
                    self.ids.reuse_labels[index],
                    "再利用する依頼の範囲が異なります。元の範囲へ戻すか、利用を解除してください。",
                );
            }
        }
        for ((id, filter), count) in self
            .ids
            .activity_filters
            .into_iter()
            .zip(ActivityFilter::ALL)
            .zip(counts)
        {
            self.tree.update::<Button, _>(id, |button, cx| {
                button.set_selected(cx, self.activity_filter == filter);
                button.set_label(cx, format!("{} {count}", filter.label()));
            });
        }
        self.tree
            .update::<PopUpButton, _>(self.ids.scope, |picker, cx| {
                picker.set_selected(cx, usize::from(matches!(self.scope, Scope::Project { .. })))
            });
        self.tree
            .update::<PopUpButton, _>(self.ids.memory_scope, |picker, cx| {
                picker.set_selected(
                    cx,
                    usize::from(matches!(self.memory_scope, Scope::Project { .. })),
                )
            });
        self.label(
            self.ids.memory_scope_label,
            format!("保存先：{}", scope_description(&self.memory_scope)),
        );
        self.tree
            .update::<Button, _>(self.ids.memory_save, |button, cx| {
                button.set_label(
                    cx,
                    if self.memory_edit.is_some() {
                        "記憶を更新"
                    } else {
                        "記憶に保存"
                    },
                )
            });
        self.tree
            .update::<Button, _>(self.ids.archive_toggle, |button, cx| {
                button.set_label(
                    cx,
                    if self.show_archived {
                        "保管済みを隠す"
                    } else {
                        "保管済みも表示"
                    },
                )
            });
        for (index, page) in [Page::Conversation, Page::Requests].into_iter().enumerate() {
            let (row, toggle, query) = if page == Page::Conversation {
                (
                    self.ids.history_search_row,
                    self.ids.history_search_toggle,
                    &self.history_query,
                )
            } else {
                (
                    self.ids.activity_search_row,
                    self.ids.activity_search_toggle,
                    &self.activity_query,
                )
            };
            let open = self.search_open[index] || !query.is_empty();
            self.tree.set_hidden(row, !open);
            self.tree.set_hidden(toggle, open);
        }
        let draft = !self.area(self.ids.objective).is_empty()
            || self.composing(self.ids.objective)
            || self.reuse_drafts[1].is_some();
        let empty = !self
            .view
            .state
            .runs
            .iter()
            .any(|run| self.activity_run_matches(run, ActivityFilter::All));
        let form = self.request_form_open || draft || empty;
        self.tree.set_hidden(self.ids.request_form, !form);
        self.tree.set_hidden(self.ids.new_request, form);
        self.tree.set_hidden(self.ids.close_request, draft || empty);
        if let Some(Preview::Confirm(command, name)) = &self.preview {
            let title = match command {
                ember::model::Command::DeleteRun { .. } => "依頼と成果物を削除",
                ember::model::Command::DeleteMemory { .. } => "記憶を削除",
                _ => "会話と依頼を削除",
            };
            let accessible = format!("{title}: {name}");
            self.tree
                .update::<Button, _>(self.ids.preview_confirm, |button, cx| {
                    button.set_label(cx, title)
                });
            self.tree
                .set_accessible_label(self.ids.preview_confirm, accessible);
        }
        for page in Page::ALL {
            self.tree.set_hidden(
                self.ids.pages[page.index()],
                self.preview.is_some() || self.page != page,
            );
            let (title, name) = if page == Page::Requests && attention > 0 {
                (
                    format!("{} · 要確認 {}", page.label(), attention),
                    format!("{}を表示（要確認 {}件）", page.label(), attention),
                )
            } else {
                (page.label().to_owned(), format!("{}を表示", page.label()))
            };
            let tab = self.ids.navigation_buttons[page.index()];
            self.tree.set_accessible_label(tab, name);
            self.tree.update::<Button, _>(tab, |button, cx| {
                button.set_selected(cx, self.page == page);
                button.set_label(cx, title);
            });
        }
        self.tree
            .set_hidden(self.ids.preview_page, self.preview.is_none());
        self.tree.set_hidden(
            self.ids.preview_share,
            !matches!(self.preview, Some(Preview::Attachment { .. })),
        );
        self.tree.set_hidden(
            self.ids.preview_open,
            !matches!(self.preview, Some(Preview::Handoff(_))),
        );
        self.tree.set_hidden(
            self.ids.preview_confirm,
            !matches!(self.preview, Some(Preview::Confirm(..))),
        );
        self.tree.set_hidden(
            self.ids.share_panel,
            !self.share_open
                || self.preview.is_some()
                || !matches!(self.page, Page::Conversation | Page::Requests),
        );
        self.tree.set_hidden(
            self.ids.attachment_summary,
            self.attachments.is_empty()
                || self.preview.is_some()
                || !matches!(self.page, Page::Conversation | Page::Requests),
        );
        let names = self
            .attachments
            .iter()
            .map(|attachment| {
                std::path::Path::new(&attachment.path)
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
            })
            .collect::<Vec<_>>()
            .join("、");
        self.label(
            self.ids.attachment_summary,
            format!(
                "  次の送信で共有する資料 {}件：{}",
                self.attachments.len(),
                excerpt(&names, 120)
            ),
        );
        let pending = self.pending.is_some();
        let writable = self.connected && !self.demo && !pending;
        let can_send = writable && self.view.backend_available();
        self.tree.set_enabled(
            self.ids.send,
            can_send
                && !self.area(self.ids.composer).trim().is_empty()
                && self.active_conversation().is_none()
                && self.reuse_drafts[0]
                    .as_ref()
                    .is_none_or(|draft| draft.scope == self.scope),
        );
        self.tree.set_enabled(
            self.ids.stop,
            writable && self.active_conversation().is_some(),
        );
        self.tree
            .set_hidden(self.ids.stop, self.active_conversation().is_none());
        self.tree
            .set_hidden(self.ids.send, self.active_conversation().is_some());
        self.tree.set_enabled(
            self.ids.memory_save,
            writable && !self.area(self.ids.memory_text).trim().is_empty(),
        );
        self.tree
            .set_enabled(self.ids.settings_save, writable && self.settings_dirty);
        self.tree.set_enabled(
            self.ids.preview_file,
            !self.demo
                && self.preview_pending.is_none()
                && !self.field(self.ids.attachment_path).trim().is_empty(),
        );
        self.tree.set_hidden(
            self.ids.retry,
            self.pending
                .as_ref()
                .is_none_or(|pending| pending.in_flight),
        );
        self.refresh_git();
        for (index, kind) in AgentKind::ALL.into_iter().enumerate() {
            let installed = self.agent_installed(kind);
            self.tree
                .update::<Button, _>(self.ids.agents[index], |button, cx| {
                    button.set_selected(cx, self.agent_choice == kind)
                });
            self.tree.set_enabled(self.ids.agents[index], installed);
            let note = if !installed {
                format!(
                    "{}: 見つかりません。インストールしてログインすると選べます。",
                    kind.command()
                )
            } else if self.view.readiness.agents.is_none() {
                format!("{}: インストールは確認できていません。", kind.command())
            } else {
                format!("{}: 利用できます。", kind.command())
            };
            self.label(self.ids.agent_notes[index], note);
        }
        let change_kind = self.selected_kind() == RunKind::Change;
        let form_note = if change_kind && !self.git.1 {
            NOT_GIT.to_owned()
        } else if change_kind && self.reuse_drafts[1].is_some() {
            "現在の HEAD から新しい作業用 worktree を作って編集します。元の worktree は残ります。リポジトリの外への書き込みは防げません。".to_owned()
        } else if change_kind {
            "専用の worktree で編集します。作業ツリーと共有 Git 領域は前後で確認します。リポジトリの外への書き込みは防げません。完了後に差分を確認し、Workflow に引き継げます。".to_owned()
        } else {
            "Noaと端末が稼働している間は、画面を閉じても依頼が進みます。".to_owned()
        };
        self.label(self.ids.form_note, form_note);
        self.tree.set_enabled(
            self.ids.start,
            can_send
                && !self.area(self.ids.objective).trim().is_empty()
                && (!change_kind || self.git.1)
                && self.reuse_drafts[1]
                    .as_ref()
                    .is_none_or(|draft| draft.scope == self.scope),
        );
        let readiness = if self.demo {
            "接続状態のサンプルです。Noa には接続していません。".to_owned()
        } else {
            self.view.readiness.guidance(self.view.state.settings.agent)
        };
        self.label(self.ids.backend_notice, readiness);
        let gates: Vec<(WidgetId, Gate)> = self
            .actions
            .iter()
            .map(|(id, action)| (*id, self.gate(action)))
            .collect();
        let mut blocked = Vec::new();
        for (id, gate) in gates {
            match gate {
                Gate::Untouched => {}
                Gate::Open => self.tree.set_enabled(id, true),
                Gate::Blocked(reason) => {
                    self.tree.set_enabled(id, false);
                    blocked.push((id, reason));
                }
            }
        }
        let backend = (!self.view.backend_available()).then_some(NO_BACKEND);
        let settings =
            self.write_block()
                .or((!self.settings_dirty).then_some(if self.settings_saved {
                    SAVED
                } else {
                    NO_CHANGES
                }));
        for (id, reason) in [
            (self.ids.send, self.write_block().or(backend)),
            (self.ids.start, self.write_block().or(backend)),
            (self.ids.memory_save, self.write_block()),
            (self.ids.settings_save, settings),
        ] {
            if let Some(reason) = reason {
                blocked.push((id, reason));
            }
        }
        self.explain(blocked);
    }

    fn write_block(&self) -> Option<&'static str> {
        if self.demo {
            Some(DEMO_BLOCKED)
        } else if !self.connected {
            Some(OFFLINE)
        } else if self.pending.is_some() {
            Some(BUSY)
        } else {
            None
        }
    }

    pub(super) fn gate(&self, action: &Action) -> Gate {
        let first = |blocks: &[Option<&'static str>]| {
            blocks
                .iter()
                .flatten()
                .next()
                .map_or(Gate::Open, |reason| Gate::Blocked(reason))
        };
        let write = self.write_block();
        let held = |matches: &dyn Fn(&Run) -> bool| {
            self.view
                .state
                .runs
                .iter()
                .any(|r| matches(r) && r.held)
                .then_some(HELD)
        };
        let previewing = self.preview_pending.is_some().then_some(PREVIEWING);
        match action {
            // A held run cannot be deleted (its agent may still run).
            Action::DeleteRun(run_id) => first(&[write, held(&|r| r.id == *run_id)]),
            Action::ClearConversation => first(&[write, held(&|r| r.scope == self.scope)]),
            Action::DeleteMemory(_)
            | Action::Cancel(_)
            | Action::Archive(..)
            | Action::Confirm
            | Action::OpenHandoff
            | Action::ResolveChange(_) => first(&[write]),
            Action::PrepareHandoff(_) | Action::Export => first(&[write, previewing]),
            Action::Artifact(_) => first(&[
                (!(self.demo || self.connected)).then_some(OFFLINE),
                previewing,
            ]),
            Action::PrepareReuse(..) => {
                first(&[write, self.reuse_pending.is_some().then_some(REUSING)])
            }
            Action::ClearReuse(_) => first(&[self.pending.is_some().then_some(BUSY)]),
            Action::ChangePreview(_) => first(&[
                self.demo.then_some(DEMO_BLOCKED),
                (!self.connected).then_some(OFFLINE),
                self.diff_pending.is_some().then_some(DIFFING),
            ]),
            Action::Reconnect | Action::ApplyProject => first(&[self.demo.then_some(DEMO_BLOCKED)]),
            Action::Suggest(Suggestion::Change) => {
                first(&[(!self.git.1).then_some(CHANGE_NEEDS_GIT)])
            }
            Action::FocusRun(_) => first(&[
                (!self.connected).then_some(OFFLINE),
                self.pending.is_some().then_some(BUSY),
            ]),
            _ => Gate::Untouched,
        }
    }

    fn explain(&mut self, blocked: Vec<(WidgetId, &'static str)>) {
        self.explanations
            .retain(|row, label| self.tree.contains(*row) && self.tree.contains(*label));
        let mut rows: Vec<(WidgetId, Vec<&'static str>)> = Vec::new();
        for (id, reason) in blocked {
            if self.hidden(id) {
                continue;
            }
            let Some(row) = self.tree.parent(id) else {
                continue;
            };
            match rows.iter_mut().find(|(r, _)| *r == row) {
                Some((_, reasons)) if !reasons.contains(&reason) => reasons.push(reason),
                Some(_) => {}
                None => rows.push((row, vec![reason])),
            }
        }
        for (row, label) in &self.explanations {
            if !rows.iter().any(|(r, _)| r == row) {
                self.tree.set_hidden(*label, true);
            }
        }
        for (row, reasons) in rows {
            let label = match self.explanations.get(&row) {
                Some(label) => *label,
                None => {
                    let label = label(&mut self.tree, row, "", Text::Note);
                    self.explanations.insert(row, label);
                    label
                }
            };
            self.tree.set_hidden(label, false);
            self.label(label, reasons.join(" · "));
        }
    }

    pub(super) fn refresh_lists(&mut self, text: &mut TextStore) {
        self.refresh_git();
        let focused = self.tree.focused().and_then(|focused| {
            self.actions
                .iter()
                .find(|(id, _)| *id == focused)
                .map(|(_, action)| action.clone())
        });
        let scrolls = [
            self.ids.history_scroll,
            self.ids.request_scroll,
            self.ids.memory_scroll,
        ];
        let offsets = scrolls.map(|id| {
            self.tree
                .get::<ScrollView>(id)
                .map(|scroll| (scroll.scroll_position(), scroll.is_following_end()))
        });
        for parent in [
            self.ids.history,
            self.ids.request_list,
            self.ids.memory_list,
        ] {
            for child in self.tree.children(parent).to_vec() {
                self.tree.remove(child, text);
            }
        }
        self.actions.retain(|(id, _)| self.tree.contains(*id));
        self.history();
        self.requests();
        self.memories();
        for (id, offset) in scrolls.into_iter().zip(offsets) {
            if let Some((offset, following_end)) = offset {
                self.tree.update::<ScrollView, _>(id, |scroll, cx| {
                    if following_end {
                        scroll.scroll_to_end(cx);
                    } else {
                        scroll.set_scroll_position(cx, offset);
                    }
                });
            }
        }
        // The welcome reads from its top; the first message then follows the end.
        let welcome = self.history_query.is_empty() && self.history_matches().is_empty();
        if welcome || std::mem::replace(&mut self.welcome_shown, welcome) {
            self.history_scroll_reset = Some(!welcome);
        }
        if let Some(latest) = self.history_scroll_reset.take() {
            self.tree
                .update::<ScrollView, _>(self.ids.history_scroll, |scroll, cx| {
                    if latest {
                        scroll.scroll_to_end(cx);
                    } else {
                        scroll.set_offset(cx, 0.0);
                    }
                });
        }
        if let Some(action) = focused
            && let Some((id, _)) = self
                .actions
                .iter()
                .find(|(id, candidate)| *candidate == action && !self.tree.is_hidden(*id))
        {
            self.tree.set_focus(Some(*id));
        }
        self.refresh_needed = false;
        self.sync_chrome();
    }

    fn requests(&mut self) {
        let runs = self
            .view
            .state
            .runs
            .iter()
            .rev()
            .filter(|run| self.activity_run_matches(run, self.activity_filter))
            .cloned()
            .collect::<Vec<_>>();
        if runs.is_empty() {
            muted(
                &mut self.tree,
                self.ids.request_list,
                if !self.activity_query.is_empty() {
                    "検索に一致する依頼はありません。検索語、状態、保管済みの表示を確認してください。"
                } else if self.activity_filter == ActivityFilter::All {
                    "この会話の依頼はまだありません。上の入力欄から、文書の作成や資料の調査を任せられます。"
                } else {
                    "この状態の依頼はありません。「すべて」で他の依頼を確認できます。"
                },
            );
        }
        for run in runs {
            let card = self.tree.insert(
                Some(self.ids.request_list),
                Container::column()
                    .padding(space(16.0))
                    .gap(space(8.0))
                    .background(Role::Surface)
                    .border(1.0, Role::Separator)
                    .radius(18.0),
            );
            runcard::heading(
                &mut self.tree,
                card,
                &run,
                format!(
                    "{}{}",
                    run.kind.label(),
                    if run.archived { " · 保管済み" } else { "" }
                ),
            );
            let title = artifact_title(&run);
            label(
                &mut self.tree,
                card,
                excerpt(title.unwrap_or(&run.objective), 180),
                Text::Heading,
            );
            if title.is_some() {
                label(
                    &mut self.tree,
                    card,
                    excerpt(&run.objective, 180),
                    Text::Note,
                );
            }
            if let Some(error) = &run.error {
                label(&mut self.tree, card, excerpt(error, 350), Text::Body);
            }
            // The actions come before the details, so the next step of a run that
            // waits on a person shows with its state even in a short window.
            let controls = row(&mut self.tree, card);
            runcard::controls(
                &mut self.tree,
                controls,
                &run,
                &self.view.state.messages,
                &self.view.focusable_runs,
                &mut self.actions,
            );
            if run.artifact.is_some() {
                button(
                    &mut self.tree,
                    controls,
                    "成果物を見る",
                    Action::Artifact(run.id.clone()),
                    &mut self.actions,
                );
            }
            if !run.status.terminal() && run.status != RunStatus::CancelRequested {
                button(
                    &mut self.tree,
                    controls,
                    "停止",
                    Action::Cancel(run.id.clone()),
                    &mut self.actions,
                );
            }
            if run.status == RunStatus::Completed && matches!(run.scope, Scope::Project { .. }) {
                button(
                    &mut self.tree,
                    controls,
                    runcard::handoff_title(&run),
                    Action::PrepareHandoff(run.id.clone()),
                    &mut self.actions,
                );
            }
            if run.status.terminal() {
                button(
                    &mut self.tree,
                    controls,
                    if run.archived {
                        "一覧に戻す"
                    } else {
                        "保管"
                    },
                    Action::Archive(run.id.clone(), !run.archived),
                    &mut self.actions,
                );
                button(
                    &mut self.tree,
                    controls,
                    "削除…",
                    Action::DeleteRun(run.id.clone()),
                    &mut self.actions,
                );
            }
            runcard::name_controls(&mut self.tree, controls, title.unwrap_or(&run.objective));
            if run.status == RunStatus::Uncertain {
                label(
                    &mut self.tree,
                    card,
                    "結果が確定していないため、自動では同じ処理をやり直しません。",
                    Text::Note,
                );
            }
            if run.status == RunStatus::Canceled {
                label(
                    &mut self.tree,
                    card,
                    "停止しました。この依頼の結果は保存していません。",
                    Text::Note,
                );
            }
            runcard::details(&mut self.tree, card, &run);
        }
    }

    fn memories(&mut self) {
        let entries = self
            .view
            .state
            .memories
            .iter()
            .filter(|memory| memory.scope == Scope::Global || memory.scope == self.scope)
            .cloned()
            .collect::<Vec<_>>();
        if entries.is_empty() {
            muted(
                &mut self.tree,
                self.ids.memory_list,
                "この範囲で使う記憶はありません。会話の「記憶に保存…」から内容を選ぶこともできます。",
            );
        }
        for memory in entries {
            let card = self.tree.insert(
                Some(self.ids.memory_list),
                Container::column()
                    .padding(space(14.0))
                    .gap(space(8.0))
                    .background(Role::Surface)
                    .radius(16.0),
            );
            label(
                &mut self.tree,
                card,
                scope_description(&memory.scope),
                Text::Note,
            );
            label(&mut self.tree, card, visible(&memory.text), Text::Body);
            let controls = row(&mut self.tree, card);
            button(
                &mut self.tree,
                controls,
                "編集",
                Action::EditMemory(memory.id.clone()),
                &mut self.actions,
            );
            button(
                &mut self.tree,
                controls,
                "削除…",
                Action::DeleteMemory(memory.id),
                &mut self.actions,
            );
            runcard::name_controls(
                &mut self.tree,
                controls,
                &format!("記憶「{}」", memory.text),
            );
        }
    }
}
