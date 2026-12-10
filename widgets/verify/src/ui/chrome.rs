//! The window's frame, built only here: the header band across the top
//! (the screen name as the menu names it, what it is about, then the
//! state) and the badge at the status bar's left end that says whether
//! this is the demo or how Noa is reached.

use noa_gpui_core::style::{AlignItems, Size as LayoutSize, auto, length};
use noa_gpui_core::widgets::{Container, Label, Tone, Truncation};
use noa_gpui_core::{Role, Style, UiTree, WidgetId};

use super::{caption, tag};
use crate::live::Link;

/// The name the app menu gives this window.
pub(super) const SCREEN_NAME: &str = "Verify";

/// The header band's parts: `tags` takes the state after the name and
/// context, `trailing` the buttons at the row's right end, and `column`
/// further rows under it.
pub(super) struct Band {
    pub tags: WidgetId,
    pub trailing: WidgetId,
    pub column: WidgetId,
}

/// Inserts the band into `host`: the screen name, then `context` in muted
/// text. The context gives way first when the row runs short; its full
/// text stays in the target card.
pub(super) fn header_band(tree: &mut UiTree, host: WidgetId, context: &str) -> Band {
    let column = tree.insert(
        Some(host),
        Container::column()
            .gap(crate::appearance::space(6.0))
            .padding(crate::appearance::space(10.0))
            .background(Role::Surface)
            .grow(1.0),
    );
    let row = tree.insert(
        Some(column),
        Container::row()
            .align_items(AlignItems::CENTER)
            .gap(crate::appearance::space(8.0)),
    );
    tree.insert(
        Some(row),
        Label::new(SCREEN_NAME)
            .font_size(crate::appearance::font(15.0))
            .weight(700),
    );
    let context_box = tree.insert(
        Some(row),
        Container::new(Style {
            flex_shrink: 1.0,
            min_size: LayoutSize {
                width: length(0.0),
                height: auto(),
            },
            ..Default::default()
        }),
    );
    tree.insert(
        Some(context_box),
        Label::new(context)
            .font_size(crate::appearance::font(13.0))
            .color(Role::Muted)
            .truncation(Truncation::Tail),
    );
    let tags = tree.insert(
        Some(row),
        Container::row()
            .align_items(AlignItems::CENTER)
            .gap(crate::appearance::space(6.0)),
    );
    super::spacer(tree, row);
    let trailing = tree.insert(
        Some(row),
        Container::row()
            .align_items(AlignItems::CENTER)
            .gap(crate::appearance::space(6.0)),
    );
    Band {
        tags,
        trailing,
        column,
    }
}

/// Where the window's verification runs.
pub(super) enum Reach<'a> {
    /// Built-in demo data: nothing reaches Noa or starts an agent.
    Demo,
    Noa(&'a Link),
}

/// The status bar's first item: デモ with what it means, or the link to Noa.
pub(super) fn status_badge(tree: &mut UiTree, leading: WidgetId, reach: Reach) {
    let (label, tone) = match reach {
        Reach::Demo => {
            tag(tree, leading, "デモ", Tone::Neutral);
            caption(tree, leading, "実エージェントは起動しません");
            return;
        }
        Reach::Noa(Link::Live) => ("Noa 接続中", Tone::Neutral),
        Reach::Noa(Link::Connecting) => ("Noa 接続待ち…", Tone::Warning),
        Reach::Noa(Link::Down(_)) => ("Noa 未接続", Tone::Critical),
    };
    tag(tree, leading, label, tone);
}
