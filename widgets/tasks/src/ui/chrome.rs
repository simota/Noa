use noa_gpui_core::style::{AlignItems, FlexDirection, FlexWrap, Rect as LayoutRect, length};
use noa_gpui_core::widgets::{Button, ButtonStyle, Container, ControlSize, Label, Tag, Tone};
use noa_gpui_core::{Role, Style, UiTree, WidgetId};

use super::style::{self, GUTTER};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Weight {
    Primary,
    Normal,
    Quiet,
}

pub fn action(tree: &mut UiTree, parent: WidgetId, label: &str, weight: Weight) -> WidgetId {
    let button = Button::new(label).control_size(ControlSize::Small);
    let button = match weight {
        Weight::Primary => button.default_button(true),
        Weight::Normal => button,
        Weight::Quiet => button.style(ButtonStyle::Recessed),
    };
    tree.insert(Some(parent), button)
}

pub struct HeaderParts<const N: usize> {
    pub sidebar: WidgetId,
    pub context: WidgetId,
    pub actions: [WidgetId; N],
}

pub fn header<const N: usize>(
    tree: &mut UiTree,
    root: WidgetId,
    name: &str,
    actions: [(&str, Weight); N],
) -> HeaderParts<N> {
    let bar = style::bar(tree, root, 10.0);
    let sidebar = action(tree, bar, "ビュー", Weight::Quiet);
    tree.insert(
        Some(bar),
        Label::new(name)
            .font_size(crate::appearance::font(15.0))
            .weight(700),
    );
    let context_host = tree.insert(
        Some(bar),
        Container::new(Style {
            flex_grow: 1.0,
            flex_shrink: 1.0,
            flex_basis: length(0.0),
            min_size: noa_gpui_core::style::Size {
                width: length(crate::appearance::font(60.0)),
                height: noa_gpui_core::style::auto(),
            },
            ..Default::default()
        }),
    );
    let context = tree.insert(
        Some(context_host),
        Label::new("")
            .font_size(crate::appearance::font(12.0))
            .color(Role::Muted)
            .max_lines(1),
    );
    let actions = actions.map(|(label, weight)| action(tree, bar, label, weight));
    HeaderParts {
        sidebar,
        context,
        actions,
    }
}

pub fn alert_strip(tree: &mut UiTree, root: WidgetId) -> WidgetId {
    tree.insert(
        Some(root),
        Container::new(Style {
            flex_direction: FlexDirection::Row,
            flex_wrap: FlexWrap::Wrap,
            align_items: AlignItems::CENTER,
            gap: style::gap(8.0),
            flex_shrink: 0.0,
            padding: LayoutRect {
                left: length(GUTTER),
                right: length(GUTTER),
                top: length(crate::appearance::space(6.0)),
                bottom: length(crate::appearance::space(6.0)),
            },
            ..Default::default()
        })
        .background(Role::SurfaceAlt),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Demo,
    Live,
}

pub const DEMO_BADGE: &str = "デモ";
pub const DEMO_SENTENCE: &str = "実エージェントは起動せず、変更も保存しません";

pub fn status_bar(tree: &mut UiTree, root: WidgetId, mode: Mode) -> WidgetId {
    style::hairline(tree, root);
    let bar = tree.insert(
        Some(root),
        Container::new(Style {
            padding: LayoutRect {
                left: length(GUTTER),
                right: length(GUTTER),
                top: length(crate::appearance::space(5.0)),
                bottom: length(crate::appearance::space(5.0)),
            },
            flex_wrap: FlexWrap::Wrap,
            ..style::row(10.0)
        })
        .background(Role::Surface),
    );
    if mode == Mode::Demo {
        tree.insert(Some(bar), Tag::new(DEMO_BADGE).tone(Tone::Neutral));
        tree.insert(
            Some(bar),
            Label::new(DEMO_SENTENCE)
                .font_size(crate::appearance::font(11.0))
                .color(Role::Muted),
        );
    }
    tree.insert(Some(bar), Container::new(style::row(8.0)))
}
