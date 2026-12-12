use std::cell::Cell;

use noa_gpui_core::style::{
    AlignContent, AlignItems, FlexDirection, FlexWrap, JustifyContent, LengthPercentage,
    Rect as LayoutRect, Size as LayoutSize, auto, length, percent,
};
use noa_gpui_core::widgets::{Container, Label, Truncation};
use noa_gpui_core::{Role, Style, UiTree, WidgetId};

use super::text::Text;

/// The band's height while its tags and actions fit on one line; it grows when they wrap.
pub const HEIGHT: f32 = 48.0;
const PADDING: f32 = 16.0;
const GAP: f32 = 12.0;
const ROW_GAP: f32 = 8.0;
const SHOW_SLACK: f32 = 8.0;
/// Once tags and actions may wrap, the context still gives way before they do.
const CONTEXT_GIVES_WAY: f32 = 1000.0;

pub struct Header {
    pub bar: WidgetId,
    pub title: WidgetId,
    pub context: WidgetId,
    pub tags: WidgetId,
    pub actions: WidgetId,
    title_width: Cell<f32>,
    wrapping: Cell<bool>,
}

/// The header band: title, context, tags and actions. Insert tags and actions into
/// the returned rows; call [`fit`] after each layout.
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
                top: length(crate::appearance::space(ROW_GAP)),
                bottom: length(crate::appearance::space(ROW_GAP)),
            },
            size: LayoutSize {
                width: percent(1.0),
                height: auto(),
            },
            min_size: LayoutSize {
                width: length(0.0),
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
            flex_shrink: CONTEXT_GIVES_WAY,
            min_size: LayoutSize {
                width: length(0.0),
                height: auto(),
            },
            ..Default::default()
        })
        .clip(true),
    );
    let context = tree.insert(
        Some(slot),
        Text::Note.label("").truncation(Truncation::Tail),
    );
    let tags = tree.insert(Some(bar), Container::new(row_style(false)));
    tree.insert(Some(bar), Container::row().grow(1.0));
    let actions = tree.insert(Some(bar), Container::new(row_style(false)));
    Header {
        bar,
        title,
        context,
        tags,
        actions,
        title_width: Cell::new(0.0),
        wrapping: Cell::new(false),
    }
}

/// Shows `context` (one line, cut at the tail) beside the title.
pub fn set_context(tree: &mut UiTree, header: &Header, context: &str) {
    let shown = context.replace(['\n', '\r', '\t'], " ");
    tree.set_accessible_label(header.context, shown.clone());
    tree.update::<Label, _>(header.context, |label, cx| label.set_text(cx, shown));
}

/// Hides the title when the tags and actions need its room on one line, and lets them
/// wrap onto further lines when even that is not enough (the context gives way
/// before either); true when the layout must be prepared again.
pub fn fit(tree: &mut UiTree, header: &Header) -> bool {
    let width_of = |tree: &UiTree, id: WidgetId| tree.layout(id).map_or(0.0, |l| l.rect.width);
    if !tree.is_hidden(header.title) {
        header.title_width.set(width_of(tree, header.title));
    }
    let kept = one_line(tree, header.tags) + one_line(tree, header.actions);
    let with = header.title_width.get() + kept + crate::appearance::space(GAP) * 4.0;
    let inner = width_of(tree, header.bar) - 2.0 * PADDING;
    let hidden = tree.is_hidden(header.title);
    let hide = if hidden {
        with + SHOW_SLACK > inner
    } else {
        with > inner
    };
    let mut changed = hide != hidden;
    if changed {
        tree.set_hidden(header.title, hide);
    }
    let wrap = kept + crate::appearance::space(GAP) * 3.0 > inner;
    if wrap != header.wrapping.get() {
        header.wrapping.set(wrap);
        for row in [header.tags, header.actions] {
            tree.update::<Container, _>(row, |row, cx| row.set_style(cx, row_style(wrap)));
        }
        changed = true;
    }
    changed
}

/// The width `row`'s shown children take side by side, wrapped or not.
fn one_line(tree: &UiTree, row: WidgetId) -> f32 {
    let widths: Vec<f32> = tree
        .children(row)
        .iter()
        .filter(|&&child| !tree.is_hidden(child))
        .filter_map(|&child| tree.layout(child).map(|l| l.rect.width))
        .collect();
    let gaps = widths.len().saturating_sub(1) as f32 * crate::appearance::space(8.0);
    widths.iter().sum::<f32>() + gaps
}

fn gap(px: f32) -> LayoutSize<LengthPercentage> {
    LayoutSize {
        width: length(crate::appearance::space(px)),
        height: length(crate::appearance::space(px)),
    }
}

/// A row of tags or actions: one line, or wrapping onto further lines in the room
/// left once the context is gone.
fn row_style(wrap: bool) -> Style {
    Style {
        flex_direction: FlexDirection::Row,
        flex_wrap: FlexWrap::Wrap,
        align_items: AlignItems::CENTER,
        align_content: AlignContent::CENTER,
        justify_content: JustifyContent::FLEX_END,
        gap: gap(8.0),
        flex_shrink: if wrap { 1.0 } else { 0.0 },
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chrome::tag::Tag;
    use noa_gpui_core::styling::StyleSheet;
    use noa_gpui_core::widgets::Button;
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

    #[test]
    fn every_action_stays_inside_the_band_at_large_text() {
        for width in [720.0, 600.0, 480.0] {
            let mut tree = UiTree::new();
            tree.set_stylesheet(StyleSheet::parse("Button { font-size: 21px; }").unwrap());
            let root = tree.insert(None, Container::column());
            let header = header(&mut tree, root, "Tasks");
            set_context(&mut tree, &header, "noa-dev/noa · /Users/me/repos/noa");
            tree.insert(Some(header.tags), Tag::new("デモ"));
            let actions: Vec<WidgetId> = [
                "ビュー",
                "Noaに計画を依頼",
                "新規 (C)",
                "コマンド ⌘K",
                "再取得 (R)",
            ]
            .into_iter()
            .map(|label| tree.insert(Some(header.actions), Button::new(label)))
            .collect();
            let mut text = TextStore::new(Default::default());
            let size = Size::new(width, 640.0);
            tree.prepare(size, &mut text);
            while fit(&mut tree, &header) {
                tree.prepare(size, &mut text);
            }
            let band = tree.window_rect(header.bar).unwrap();
            let rects: Vec<_> = actions
                .iter()
                .map(|&id| tree.window_rect(id).unwrap())
                .collect();
            for (at, rect) in rects.iter().enumerate() {
                assert!(
                    rect.x >= band.x && rect.y >= band.y,
                    "{width}: {rect:?} in {band:?}"
                );
                assert!(
                    rect.x + rect.width <= band.x + band.width - PADDING + 0.5,
                    "{width}: {rect:?}"
                );
                assert!(
                    rect.y + rect.height <= band.y + band.height + 0.5,
                    "{width}: {rect:?}"
                );
                for other in &rects[at + 1..] {
                    let apart = rect.x + rect.width <= other.x + 0.5
                        || other.x + other.width <= rect.x + 0.5
                        || rect.y + rect.height <= other.y + 0.5
                        || other.y + other.height <= rect.y + 0.5;
                    assert!(apart, "{width}: {rect:?} overlaps {other:?}");
                }
            }
            assert!(
                band.height <= 640.0 / 4.0,
                "{width}: {band:?} crowds out the content"
            );
        }
    }

    #[test]
    fn the_actions_wrap_only_once_the_context_and_title_are_gone() {
        let (one, single, _text) = laid_out(320.0);
        let first = one.layout(single.actions).unwrap().rect;
        assert!(!single.wrapping.get(), "one action still fits: {first:?}");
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
        let band = header(&mut tree, root, "Agent Dashboard");
        set_context(&mut tree, &band, "この Noa のエージェントペイン");
        for label in ["絞り込み", "再取得", "分析"] {
            tree.insert(Some(band.actions), Button::new(label));
        }
        let mut text = TextStore::new(Default::default());
        for (width, wraps) in [
            (640.0, false),
            (360.0, false),
            (220.0, true),
            (640.0, false),
        ] {
            let size = Size::new(width, 400.0);
            tree.prepare(size, &mut text);
            while fit(&mut tree, &band) {
                tree.prepare(size, &mut text);
            }
            assert_eq!(band.wrapping.get(), wraps, "at {width}");
            let slot = tree.parent(band.context).unwrap();
            let context = tree.layout(slot).map_or(0.0, |l| l.rect.width);
            if let Some(drawn) = tree.visible_rect(band.context) {
                assert!(drawn.width <= context + 0.5, "at {width}: {drawn:?}");
            }
            if wraps {
                assert!(
                    tree.is_hidden(band.title) && context < 1.0,
                    "at {width}: title hidden {}, context {context}",
                    tree.is_hidden(band.title)
                );
            }
        }
    }

    #[test]
    fn the_band_stays_one_line_while_everything_fits() {
        let (tree, header, _text) = laid_out(1280.0);
        assert!(!tree.is_hidden(header.title));
        assert_eq!(tree.layout(header.bar).unwrap().rect.height, HEIGHT);
    }
}
