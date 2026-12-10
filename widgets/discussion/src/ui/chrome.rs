//! The header band and the status bar's link badge, built only here so
//! every view of the window shows them alike.

use noa_gpui_core::style::{AlignItems, FlexDirection, Rect as LayoutRect, length};
use noa_gpui_core::widgets::{Badge, Container, Label, Tone, Truncation};
use noa_gpui_core::{Role, Style, UiTree, WidgetId};

pub(crate) const SCREEN_NAME: &str = "Discussion";

/// Returns the context label that [`set_context`] fills.
pub(crate) fn header(tree: &mut UiTree, root: WidgetId) -> WidgetId {
    let pad = |px: f32| length(crate::appearance::space(px));
    let band = tree.insert(
        Some(root),
        Container::new(Style {
            flex_direction: FlexDirection::Row,
            align_items: AlignItems::CENTER,
            flex_shrink: 0.0,
            gap: super::gap(10.0),
            padding: LayoutRect {
                left: pad(14.0),
                right: pad(14.0),
                top: pad(7.0),
                bottom: pad(7.0),
            },
            ..Default::default()
        })
        .background(Role::Surface),
    );
    tree.insert(
        Some(band),
        Label::new(SCREEN_NAME)
            .font_size(crate::appearance::font(15.0))
            .weight(700),
    );
    tree.insert(
        Some(band),
        Label::new("")
            .font_size(crate::appearance::font(12.0))
            .color(Role::Muted)
            .truncation(Truncation::Tail),
    )
}

pub(crate) fn set_context(tree: &mut UiTree, label: WidgetId, context: &str) {
    let shown = context.replace(['\n', '\r'], " ");
    tree.update::<Label, _>(label, |l, cx| l.set_text(cx, shown.clone()));
    tree.set_accessible_label(label, shown);
}

/// Where what the window shows comes from.
pub(crate) enum Presence<'a> {
    Demo,
    Connected,
    Connecting,
    Offline(&'a str),
    /// A stored session shown as it was left: nothing runs it.
    ReadOnly,
}

pub(crate) fn presence(tree: &mut UiTree, host: WidgetId, presence: Presence) -> WidgetId {
    let (label, tone, note) = match presence {
        Presence::Demo => ("デモ", Tone::Neutral, Some("実エージェントは起動しません")),
        Presence::Connected => ("Noa 接続中", Tone::Neutral, None),
        Presence::Connecting => ("Noa に接続しています", Tone::Neutral, None),
        Presence::Offline(why) => ("Noa 未接続", Tone::Critical, Some(why)),
        Presence::ReadOnly => (
            "閲覧専用",
            Tone::Neutral,
            Some("エージェントは動いていません"),
        ),
    };
    let badge = tree.insert(Some(host), Badge::text(label).tone(tone));
    if let Some(note) = note {
        tree.set_accessible_label(badge, format!("{label}: {note}"));
        tree.insert(
            Some(host),
            Label::new(note)
                .font_size(crate::appearance::font(12.0))
                .color(Role::Muted)
                .truncation(Truncation::Tail),
        );
    }
    badge
}

pub(crate) fn demo_note(what: &str) -> String {
    format!("デモ: {what}")
}
