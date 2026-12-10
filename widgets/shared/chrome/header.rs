use std::cell::Cell;

use noa_gpui_core::style::{
    AlignItems, FlexDirection, LengthPercentage, Rect as LayoutRect, Size as LayoutSize, auto,
    length, percent,
};
use noa_gpui_core::widgets::{Container, Label, Truncation};
use noa_gpui_core::{Role, Style, UiTree, WidgetId};

use super::text::Text;

pub const HEIGHT: f32 = 48.0;
const PADDING: f32 = 16.0;
const GAP: f32 = 12.0;
const SHOW_SLACK: f32 = 8.0;

pub struct Header {
    pub bar: WidgetId,
    pub title: WidgetId,
    pub context: WidgetId,
    pub tags: WidgetId,
    pub actions: WidgetId,
    title_width: Cell<f32>,
}

pub fn header(tree: &mut UiTree, parent: WidgetId, screen: &str) -> Header {
    let bar = tree.insert(
        Some(parent),
        Container::new(Style {
            flex_direction: FlexDirection::Row,
            align_items: AlignItems::CENTER,
            gap: gap(GAP),
            padding: LayoutRect {
                left: length(PADDING),
                right: length(PADDING),
                top: length(0.0),
                bottom: length(0.0),
            },
            size: LayoutSize {
                width: percent(1.0),
                height: length(HEIGHT),
            },
            flex_shrink: 0.0,
            ..Default::default()
        })
        .background(Role::Surface)
        .border(1.0, Role::Separator),
    );
    let title = tree.insert(Some(bar), Text::Screen.label(screen));
    let slot = tree.insert(
        Some(bar),
        Container::new(Style {
            flex_shrink: 1.0,
            min_size: LayoutSize {
                width: length(0.0),
                height: auto(),
            },
            ..Default::default()
        }),
    );
    let context = tree.insert(
        Some(slot),
        Text::Note.label("").truncation(Truncation::Tail),
    );
    let tags = tree.insert(Some(bar), row());
    tree.insert(Some(bar), Container::row().grow(1.0));
    let actions = tree.insert(Some(bar), row());
    Header {
        bar,
        title,
        context,
        tags,
        actions,
        title_width: Cell::new(0.0),
    }
}

pub fn set_context(tree: &mut UiTree, header: &Header, context: &str) {
    let shown = context.replace(['\n', '\r', '\t'], " ");
    tree.set_accessible_label(header.context, shown.clone());
    tree.update::<Label, _>(header.context, |label, cx| label.set_text(cx, shown));
}

pub fn fit(tree: &mut UiTree, header: &Header) -> bool {
    let width_of = |tree: &UiTree, id: WidgetId| tree.layout(id).map_or(0.0, |l| l.rect.width);
    if !tree.is_hidden(header.title) {
        header.title_width.set(width_of(tree, header.title));
    }
    let kept = width_of(tree, header.tags) + width_of(tree, header.actions);
    let with = header.title_width.get() + kept + crate::appearance::space(GAP) * 4.0;
    let inner = width_of(tree, header.bar) - 2.0 * PADDING;
    let hidden = tree.is_hidden(header.title);
    let hide = if hidden {
        with + SHOW_SLACK > inner
    } else {
        with > inner
    };
    if hide != hidden {
        tree.set_hidden(header.title, hide);
    }
    hide != hidden
}

fn gap(px: f32) -> LayoutSize<LengthPercentage> {
    LayoutSize {
        width: length(crate::appearance::space(px)),
        height: length(crate::appearance::space(px)),
    }
}

fn row() -> Container {
    Container::new(Style {
        flex_direction: FlexDirection::Row,
        align_items: AlignItems::CENTER,
        gap: gap(8.0),
        flex_shrink: 0.0,
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use noa_gpui_core::widgets::{Button, Tag};
    use noa_gpui_scene::Size;
    use noa_gpui_text::TextStore;

    fn laid_out(width: f32) -> (UiTree, Header, TextStore) {
        let mut tree = UiTree::new();
        let root = tree.insert(
            None,
            Container::new(Style {
                flex_direction: FlexDirection::Column,
                size: LayoutSize {
                    width: percent(1.0),
                    height: percent(1.0),
                },
                ..Default::default()
            }),
        );
        let header = header(&mut tree, root, "Agent Dashboard");
        set_context(&mut tree, &header, &"対象\nの文脈".repeat(40));
        tree.insert(Some(header.tags), Tag::new("要対応"));
        tree.insert(Some(header.actions), Button::new("操作"));
        let mut text = TextStore::new(Default::default());
        tree.prepare(Size::new(width, 200.0), &mut text);
        if fit(&mut tree, &header) {
            tree.prepare(Size::new(width, 200.0), &mut text);
        }
        (tree, header, text)
    }

    #[test]
    fn the_context_gives_way_first_and_stays_readable_whole() {
        let (tree, header, _text) = laid_out(560.0);
        let title = tree.get::<Label>(header.title).unwrap();
        assert_eq!(title.shown_text(), "Agent Dashboard");
        let context = tree.get::<Label>(header.context).unwrap();
        assert_ne!(context.shown_text(), context.text());
        assert!(!context.text().contains('\n'));
        let bar = tree.layout(header.bar).unwrap().rect;
        let actions = tree.layout(header.actions).unwrap().rect;
        assert!(actions.x + actions.width <= bar.width - PADDING + 0.5);
        let tags = tree.layout(header.tags).unwrap().rect;
        assert!(tags.width > 0.0 && tags.x + tags.width <= actions.x);
    }

    #[test]
    fn the_title_goes_only_when_the_tags_and_actions_need_its_room() {
        let (tree, header, _text) = laid_out(560.0);
        assert!(!tree.is_hidden(header.title));
        let (tree, header, _text) = laid_out(200.0);
        assert!(tree.is_hidden(header.title));
        let bar = tree.layout(header.bar).unwrap().rect;
        let actions = tree.layout(header.actions).unwrap().rect;
        assert!(actions.x + actions.width <= bar.width - PADDING + 0.5);
    }
}
