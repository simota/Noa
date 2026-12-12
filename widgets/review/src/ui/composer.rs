//! The composer under the center pane: user instructions to everyone, the
//! lead, or one reviewer. In a short window it folds to one line that opens
//! it, so the findings keep their room; folding hides the editor and never
//! drops the draft.

use noa_gpui_core::style::{
    AlignItems, FlexDirection, Rect as LayoutRect, Size as LayoutSize, auto, length, percent,
};
use noa_gpui_core::widgets::{Button, Container, ControlSize, PopUpButton, TextArea};
use noa_gpui_core::{Role, Style, UiTree, WidgetId};
use noa_gpui_text::TextStore;

use review::model::types::{LEAD_ID, PartId, Session};

use super::{caption, clear_children, fill, gap, note};
use crate::chrome::emphasis::{self, Emphasis};

pub(super) struct Parts {
    pub(super) root: WidgetId,
    recipients_host: WidgetId,
    pub(super) recipients: WidgetId,
    pub(super) area: WidgetId,
    pub(super) send: WidgetId,
    /// The row the send button ends.
    row: WidgetId,
    /// Whether the send button is the screen's default (Return) button.
    send_is_default: bool,
    built_for: Option<String>,
    /// The editor's lines (recipients, text, send, and the note under them).
    editor: [WidgetId; 2],
    /// The folded composer: the button that opens it, and what it says.
    folded: WidgetId,
    pub(super) open: WidgetId,
    /// Folds the opened composer again (shown only in a short window).
    pub(super) fold: WidgetId,
    /// The window is short: the composer is folded unless opened.
    short: bool,
    opened: bool,
}

const DELIVERY: &str =
    "追加指示は次のラウンドのブリーフで宛先に届きます（リードには全員分が届きます）";

pub(crate) fn choices(session: &Session) -> Vec<(String, Vec<PartId>)> {
    let mut out = vec![
        ("全員".to_owned(), Vec::new()),
        ("リード".to_owned(), vec![PartId::new(LEAD_ID)]),
    ];
    out.extend(
        session
            .reviewers
            .iter()
            .map(|p| (p.id.to_string(), vec![p.id.clone()])),
    );
    out
}

pub(super) fn insert(tree: &mut UiTree, parent: WidgetId) -> Parts {
    let root = tree.insert(
        Some(parent),
        Container::new(Style {
            flex_direction: FlexDirection::Column,
            flex_shrink: 0.0,
            gap: gap(6.0),
            padding: LayoutRect {
                left: length(12.0),
                right: length(12.0),
                top: length(8.0),
                bottom: length(10.0),
            },
            size: LayoutSize {
                width: percent(1.0),
                height: auto(),
            },
            ..Default::default()
        })
        .background(Role::SurfaceAlt),
    );
    let row = tree.insert(
        Some(root),
        Container::row()
            .align_items(AlignItems::END)
            .gap(crate::appearance::space(8.0)),
    );
    let recipients_host = tree.insert(
        Some(row),
        Container::column()
            .gap(crate::appearance::space(4.0))
            .align_items(AlignItems::START),
    );
    caption(tree, recipients_host, "宛先");
    let recipients = tree.insert(
        Some(recipients_host),
        PopUpButton::new(["全員"])
            .control_size(crate::chrome::controls::control_size(ControlSize::Small)),
    );
    let field = tree.insert(Some(row), Container::new(fill()));
    let area = tree.insert(
        Some(field),
        TextArea::new("追加指示を送る（例: 認可まわりを重点的に見てください）").min_lines(2),
    );
    let send = tree.insert(Some(row), send_button(true));
    let foot = tree.insert(
        Some(root),
        Container::row()
            .align_items(AlignItems::CENTER)
            .gap(crate::appearance::space(8.0)),
    );
    let delivery = tree.insert(Some(foot), Container::new(fill()));
    note(tree, delivery, DELIVERY);
    let fold = tree.insert(
        Some(foot),
        emphasis::button("たたむ", Emphasis::Quiet).control_size(ControlSize::Small),
    );
    tree.set_accessible_label(fold, "追加指示の欄をたたむ（下書きは残ります）");
    tree.set_hidden(fold, true);
    let folded = tree.insert(
        Some(root),
        Container::wrapping_row(8.0, 4.0).align_items(AlignItems::CENTER),
    );
    let open = tree.insert(
        Some(folded),
        Button::new(OPEN_EMPTY)
            .control_size(ControlSize::Small)
            .tooltip(DELIVERY),
    );
    note(tree, folded, "次のラウンドのブリーフで宛先に届きます");
    tree.set_hidden(folded, true);
    Parts {
        root,
        recipients_host,
        recipients,
        area,
        send,
        row,
        send_is_default: true,
        built_for: None,
        editor: [row, foot],
        folded,
        open,
        fold,
        short: false,
        opened: false,
    }
}

const OPEN_EMPTY: &str = "追加指示を書く…";
const OPEN_DRAFT: &str = "追加指示の下書きを開く…";

/// Folds the composer in a `short` window, unless the person opened it or
/// is working in it (the text, the recipients or the send button has the
/// focus, which folding would drop).
pub(super) fn fit(tree: &mut UiTree, parts: &mut Parts, short: bool) {
    if parts.short == short {
        return;
    }
    let working = has_focus(tree, parts);
    parts.short = short;
    if short && working {
        parts.opened = true;
    }
    show(tree, parts);
}

/// Whether the keyboard focus is in the composer.
fn has_focus(tree: &UiTree, parts: &Parts) -> bool {
    let mut at = tree.focused();
    while let Some(id) = at {
        if id == parts.root {
            return true;
        }
        at = tree.parent(id);
    }
    false
}

/// Opens the folded composer (focusing its text) or folds it again
/// (focusing the button that opens it).
pub(super) fn set_open(tree: &mut UiTree, parts: &mut Parts, open: bool) {
    parts.opened = open;
    show(tree, parts);
    tree.set_focus(Some(if open { parts.area } else { parts.open }));
}

/// Whether the editor shows (the window is tall enough, or it was opened).
pub(super) fn is_open(parts: &Parts) -> bool {
    !parts.short || parts.opened
}

fn show(tree: &mut UiTree, parts: &Parts) {
    let open = is_open(parts);
    for id in parts.editor {
        tree.set_hidden(id, !open);
    }
    tree.set_hidden(parts.folded, open);
    tree.set_hidden(parts.fold, !(open && parts.short));
    if !open {
        let label = if text(tree, parts).is_empty() {
            OPEN_EMPTY
        } else {
            OPEN_DRAFT
        };
        tree.update::<Button, _>(parts.open, |b, cx| b.set_label(cx, label));
    }
}

fn send_button(default: bool) -> Button {
    Button::new("送信")
        .default_button(default)
        .control_size(ControlSize::Small)
}

/// Makes the send button the screen's default (Return) button, or not: a
/// held review's default is 次のラウンドへ, and Return goes to the first
/// default button in the tree.
pub(super) fn set_send_default(
    tree: &mut UiTree,
    parts: &mut Parts,
    default: bool,
    text: &mut TextStore,
) {
    if parts.send_is_default == default {
        return;
    }
    let focused = tree.focused() == Some(parts.send);
    tree.remove(parts.send, text);
    parts.send = tree.insert(Some(parts.row), send_button(default));
    parts.send_is_default = default;
    if focused {
        tree.set_focus(Some(parts.send));
    }
}

pub(super) fn sync(tree: &mut UiTree, parts: &mut Parts, session: &Session, text: &mut TextStore) {
    if parts.built_for.as_deref() == Some(session.id.as_str()) {
        return;
    }
    parts.built_for = Some(session.id.to_string());
    clear_children(tree, parts.recipients_host, text);
    caption(tree, parts.recipients_host, "宛先");
    let labels: Vec<String> = choices(session).into_iter().map(|(l, _)| l).collect();
    parts.recipients = tree.insert(
        Some(parts.recipients_host),
        PopUpButton::new(labels)
            .control_size(crate::chrome::controls::control_size(ControlSize::Small)),
    );
}

pub(super) fn recipient(tree: &UiTree, parts: &Parts, session: &Session) -> (String, Vec<PartId>) {
    let index = tree
        .get::<PopUpButton>(parts.recipients)
        .map_or(0, PopUpButton::selected);
    let mut all = choices(session);
    if index < all.len() {
        all.swap_remove(index)
    } else {
        all.swap_remove(0)
    }
}

pub(super) fn text(tree: &UiTree, parts: &Parts) -> String {
    tree.get::<TextArea>(parts.area)
        .map(|a| a.text().trim().to_owned())
        .unwrap_or_default()
}

/// Empties the draft, folds the composer again in a short window (its
/// opening line saying it is empty) and has the recipients rebuilt for the
/// next session.
pub(super) fn reset(tree: &mut UiTree, parts: &mut Parts) {
    clear(tree, parts);
    parts.opened = false;
    parts.built_for = None;
    show(tree, parts);
}

pub(super) fn clear(tree: &mut UiTree, parts: &Parts) {
    tree.update::<TextArea, _>(parts.area, |a, cx| a.set_text(cx, ""));
}
