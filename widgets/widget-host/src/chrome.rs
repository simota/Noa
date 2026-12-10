//! The frame shared by the catalogue and a widget's window: the header band
//! (the screen's name, its context muted beside it) and the status line at
//! the foot, led by the badge that says what kind of window this is.

use noa_gpui_core::widgets::{Container, Label, Tag, Tone};
use noa_gpui_core::{Role, UiTree, WidgetId};

use crate::appearance::{font, space};
use crate::style;

pub struct Header {
    /// The band: what goes under the title row is inserted here.
    pub band: WidgetId,
    /// The muted context beside the title.
    pub context: WidgetId,
}

pub fn header(tree: &mut UiTree, root: WidgetId, title: &str, context: &str) -> Header {
    let band = tree.insert(
        Some(root),
        Container::new(style::wide(style::column(6.0)))
            .padding(space(20.0))
            .background(Role::Surface),
    );
    let line = tree.insert(
        Some(band),
        Container::new(style::wide(style::row(12.0))).wrap(true),
    );
    tree.insert(
        Some(line),
        Label::new(title)
            .font_size(font(20.0))
            .weight(700)
            .max_lines(3),
    );
    let context = tree.insert(
        Some(line),
        Label::new(context)
            .font_size(font(12.0))
            .color(Role::Muted)
            .max_lines(3),
    );
    Header { band, context }
}

pub struct Status {
    /// The status column: more lines and controls go under the first.
    pub footer: WidgetId,
    pub message: WidgetId,
}

/// The foot of the window: `badge` (when there is one) and `message` on
/// its first line.
pub fn status(
    tree: &mut UiTree,
    root: WidgetId,
    badge: Option<(&str, Tone)>,
    message: impl Into<String>,
) -> Status {
    let footer = tree.insert(
        Some(root),
        Container::new(style::wide(style::column(8.0)))
            .padding(space(14.0))
            .background(Role::Surface),
    );
    let line = tree.insert(
        Some(footer),
        Container::new(style::wide(style::row(10.0))).wrap(true),
    );
    let (text, tone) = badge.unwrap_or(("", Tone::Neutral));
    let badge_id = tree.insert(Some(line), Tag::new(text).tone(tone));
    tree.set_hidden(badge_id, badge.is_none());
    let message = tree.insert(
        Some(line),
        Label::new(message.into())
            .font_size(font(12.0))
            .color(Role::Muted)
            .max_lines(4),
    );
    Status { footer, message }
}

/// A row that keeps its children at their own width.
pub fn start_row(tree: &mut UiTree, parent: WidgetId) -> WidgetId {
    tree.insert(Some(parent), Container::new(style::row(8.0)).wrap(true))
}
