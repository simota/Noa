use noa_gpui_core::style::{
    AlignItems, FlexDirection, LengthPercentage, Rect as LayoutRect, Size as LayoutSize, auto,
    length, percent,
};
use noa_gpui_core::widgets::{Container, Label, ScrollView};
use noa_gpui_core::{Role, Style, UiTree, WidgetId};

use super::look::Look;
use super::tag::Tag;
use super::text::Text;

const MOST_LINES: f32 = 4.0;

fn most_height() -> f32 {
    noa_gpui_text::TextStyle::new(Text::Body.size()).line_height * MOST_LINES
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Alert {
    pub band: WidgetId,
    pub tag: WidgetId,
    pub body: WidgetId,
}

pub fn alert(tree: &mut UiTree, parent: WidgetId) -> (Alert, WidgetId) {
    let band = tree.insert(
        Some(parent),
        Container::new(Style {
            flex_direction: FlexDirection::Row,
            align_items: AlignItems::START,
            gap: gap(10.0),
            padding: LayoutRect {
                left: length(16.0),
                right: length(16.0),
                top: length(crate::appearance::space(8.0)),
                bottom: length(crate::appearance::space(8.0)),
            },
            size: LayoutSize {
                width: percent(1.0),
                height: auto(),
            },
            flex_shrink: 0.0,
            ..Default::default()
        })
        .background(Role::SurfaceAlt)
        .border(1.0, Role::Separator),
    );
    let tag = tree.insert(Some(band), Tag::new(""));
    let slot = tree.insert(
        Some(band),
        ScrollView::new(Style {
            flex_direction: FlexDirection::Column,
            flex_grow: 1.0,
            flex_shrink: 1.0,
            flex_basis: length(0.0),
            min_size: LayoutSize {
                width: length(0.0),
                height: auto(),
            },
            max_size: LayoutSize {
                width: auto(),
                height: length(most_height()),
            },
            ..Default::default()
        }),
    );
    let body = tree.insert(
        Some(slot),
        Text::Body.label("").color(Role::Text).wrap(true),
    );
    let actions = tree.insert(
        Some(band),
        Container::new(Style {
            flex_direction: FlexDirection::Row,
            align_items: AlignItems::CENTER,
            gap: gap(8.0),
            flex_shrink: 0.0,
            ..Default::default()
        }),
    );
    tree.set_hidden(band, true);
    (Alert { band, tag, body }, actions)
}

pub fn show_alert(tree: &mut UiTree, alert: &Alert, content: Option<(Look, &str)>) {
    tree.set_hidden(alert.band, content.is_none());
    let Some((look, body)) = content else {
        return;
    };
    tree.update::<Tag, _>(alert.tag, |tag, cx| {
        tag.set_text(cx, look.label);
        tag.set_tone(cx, look.tone);
    });
    let body = body.to_owned();
    tree.set_accessible_label(alert.body, body.clone());
    tree.update::<Label, _>(alert.body, |label, cx| label.set_text(cx, body));
}

fn gap(px: f32) -> LayoutSize<LengthPercentage> {
    LayoutSize {
        width: length(crate::appearance::space(px)),
        height: length(crate::appearance::space(px)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use noa_gpui_core::widgets::{Button, Tone};
    use noa_gpui_scene::Size;
    use noa_gpui_text::TextStore;

    fn window() -> (UiTree, WidgetId, WidgetId) {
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
        let host = tree.insert(Some(root), Container::column());
        (tree, root, host)
    }

    fn height(tree: &UiTree, id: WidgetId) -> f32 {
        tree.layout(id).map_or(0.0, |l| l.rect.height)
    }

    #[test]
    fn the_band_takes_no_room_until_there_is_something_to_say() {
        let (mut tree, _root, host) = window();
        let (alert, actions) = alert(&mut tree, host);
        tree.insert(Some(actions), Button::new("再試行"));
        let mut text = TextStore::new(Default::default());
        tree.prepare(Size::new(720.0, 400.0), &mut text);
        assert_eq!(height(&tree, alert.band), 0.0);

        let failure = Look::new(Tone::Critical, "取得に失敗");
        show_alert(
            &mut tree,
            &alert,
            Some((failure, "GitHub に接続できません")),
        );
        tree.prepare(Size::new(720.0, 400.0), &mut text);
        assert!(height(&tree, alert.band) > 0.0);
        assert_eq!(tree.get::<Tag>(alert.tag).unwrap().text(), "取得に失敗");

        show_alert(&mut tree, &alert, None);
        tree.prepare(Size::new(720.0, 400.0), &mut text);
        assert_eq!(height(&tree, alert.band), 0.0);
    }

    #[test]
    fn a_long_body_wraps_whole_inside_a_narrow_window() {
        let (mut tree, _root, host) = window();
        let (alert, _actions) = alert(&mut tree, host);
        let body = "保存した後に別の場所で変更されました。".repeat(8);
        let warning = Look::new(Tone::Warning, "保存の競合");
        show_alert(&mut tree, &alert, Some((warning, &body)));
        let mut text = TextStore::new(Default::default());
        tree.prepare(Size::new(720.0, 600.0), &mut text);
        let label = tree.get::<Label>(alert.body).unwrap();
        assert_eq!(label.shown_text(), body);
        let line = noa_gpui_text::TextStyle::new(Text::Body.size()).line_height;
        assert!(height(&tree, alert.body) >= line * 2.0);
        let band = tree.layout(alert.band).unwrap().rect;
        assert!(band.width <= 720.0 + 0.5);
        assert_eq!(tree.accessible_label(alert.body), Some(body.as_str()));
    }

    #[test]
    fn a_body_longer_than_the_band_scrolls_inside_it_and_keeps_the_window_for_the_rest() {
        let (mut tree, root, host) = window();
        let (alert, _actions) = alert(&mut tree, host);
        let rest = tree.insert(
            Some(root),
            Container::new(Style {
                flex_grow: 1.0,
                ..Default::default()
            }),
        );
        let body = "接続に失敗しました。".repeat(240);
        let failure = Look::new(Tone::Critical, "切断");
        show_alert(&mut tree, &alert, Some((failure, &body)));
        let mut text = TextStore::new(Default::default());
        tree.prepare(Size::new(900.0, 640.0), &mut text);

        let viewport = tree.parent(alert.body).unwrap();
        assert!(tree.get::<ScrollView>(viewport).is_some());
        assert!(height(&tree, viewport) <= most_height() + 0.5);
        assert!(height(&tree, alert.body) > height(&tree, viewport));
        let label = tree.get::<Label>(alert.body).unwrap();
        assert_eq!(label.shown_text(), body);
        assert_eq!(tree.accessible_label(alert.body), Some(body.as_str()));
        assert!(height(&tree, rest) > 640.0 / 2.0);
    }

    #[test]
    fn a_band_shown_while_its_ancestor_was_hidden_appears_with_the_ancestor() {
        let (mut tree, _root, host) = window();
        let (alert, _actions) = alert(&mut tree, host);
        tree.set_hidden(host, true);
        let notice = Look::new(Tone::Warning, "要対応");
        show_alert(&mut tree, &alert, Some((notice, "確認してください")));
        tree.set_hidden(host, false);
        let mut text = TextStore::new(Default::default());
        tree.prepare(Size::new(720.0, 400.0), &mut text);
        assert!(!tree.is_hidden(alert.band));
        assert!(height(&tree, alert.band) > 0.0);
        tree.set_hidden(host, true);
        show_alert(&mut tree, &alert, None);
        tree.set_hidden(host, false);
        tree.prepare(Size::new(720.0, 400.0), &mut text);
        assert_eq!(height(&tree, alert.band), 0.0);
    }
}
