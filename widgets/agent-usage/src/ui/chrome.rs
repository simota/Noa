//! The window's frame: the header band (screen name, its context, then the
//! view switches) and the status bar (the demo badge and the log coverage).

use noa_gpui_core::style::{Rect as LayoutRect, length};
use noa_gpui_core::widgets::{Container, Label, StatusBar, Tag, Tone};
use noa_gpui_core::{Length, Role, StylePatch, UiTree, WidgetId};

use super::style::{self, GUTTER};

/// The screen's name as View → Agent Usage calls it.
pub const TITLE: &str = "Agent Usage";

/// The header band: the screen name and its context, muted, at the start.
/// The view switches and the refresh button go into the band after them.
pub fn header(tree: &mut UiTree, root: WidgetId, context: &str) -> WidgetId {
    let band = tree.insert(
        Some(root),
        Container::new(noa_gpui_core::Style {
            padding: LayoutRect {
                left: length(GUTTER),
                right: length(GUTTER),
                top: length(crate::appearance::space(10.0)),
                bottom: length(crate::appearance::space(10.0)),
            },
            align_items: noa_gpui_core::style::AlignItems::CENTER,
            ..style::wrap_row(10.0)
        })
        .background(Role::Surface),
    );
    let name = tree.insert(Some(band), Container::new(style::row(8.0)));
    tree.insert(
        Some(name),
        Label::new(TITLE)
            .font_size(crate::appearance::font(15.0))
            .weight(700),
    );
    tree.insert(
        Some(name),
        Label::new(context.to_owned())
            .font_size(crate::appearance::font(12.0))
            .color(Role::Muted),
    );
    band
}

pub struct Status {
    badge: WidgetId,
    message: WidgetId,
    detail: WidgetId,
}

/// What the status bar says: the badge (the demo, a failure) with its
/// sentence at the left end, the coverage at the right.
pub struct StatusText {
    pub badge: Option<(&'static str, Tone)>,
    pub message: String,
    pub detail: String,
}

/// The status bar along the window's foot.
pub fn status_bar(tree: &mut UiTree, root: WidgetId) -> Status {
    let parts = StatusBar::insert(tree, root);
    // The bar's own height fits 11 pt text; it grows with the user's size.
    let mut grow = StylePatch::default();
    grow.min_height = Some(Length::Px(crate::appearance::font(11.0) * 1.4 + 8.0));
    tree.set_inline_style(parts.bar, grow);
    let badge = tree.insert(Some(parts.leading), Tag::new(""));
    let message = tree.insert(
        Some(parts.leading),
        Label::new("")
            .font_size(crate::appearance::font(11.0))
            .color(Role::Muted),
    );
    let detail = tree.insert(
        Some(parts.trailing),
        Label::new("")
            .font_size(crate::appearance::font(11.0))
            .color(Role::Muted),
    );
    Status {
        badge,
        message,
        detail,
    }
}

pub fn set_status(tree: &mut UiTree, status: &Status, text: StatusText) {
    tree.set_hidden(status.badge, text.badge.is_none());
    if let Some((badge, tone)) = text.badge {
        tree.update::<Tag, _>(status.badge, |tag, cx| {
            tag.set_text(cx, badge);
            tag.set_tone(cx, tone);
        });
    }
    tree.update::<Label, _>(status.message, |l, cx| l.set_text(cx, text.message));
    tree.update::<Label, _>(status.detail, |l, cx| l.set_text(cx, text.detail));
}

/// The texts of the status bar, for tests: badge, message, detail.
#[cfg(test)]
pub fn status_texts(tree: &UiTree, status: &Status) -> (Option<String>, String, String) {
    let badge = (!tree.is_hidden(status.badge))
        .then(|| tree.get::<Tag>(status.badge).map(|t| t.text().to_owned()))
        .flatten();
    let text = |id| {
        tree.get::<Label>(id)
            .map(|l| l.text().to_owned())
            .unwrap_or_default()
    };
    (badge, text(status.message), text(status.detail))
}
