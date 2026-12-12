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
/// The context gives way first; tags and actions wrap onto further lines only once it
/// has no room left. The later factor stays 1: below 1, flexbox hands a lone
/// shrinking item only part of the overflow.
const CONTEXT_GIVES_WAY: f32 = 1000.0;
const WRAPS_LAST: f32 = 1.0;

pub struct Header {
    pub bar: WidgetId,
    pub title: WidgetId,
    pub context: WidgetId,
    pub tags: WidgetId,
    pub actions: WidgetId,
    title_width: Cell<f32>,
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

/// Shows `context` (one line, cut at the tail) beside the title.
pub fn set_context(tree: &mut UiTree, header: &Header, context: &str) {
    let shown = context.replace(['\n', '\r', '\t'], " ");
    tree.set_accessible_label(header.context, shown.clone());
    tree.update::<Label, _>(header.context, |label, cx| label.set_text(cx, shown));
}

/// Hides the title when the tags and actions would need its room on one line (they
/// wrap onto further lines past that); true when the layout must be prepared again.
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
    if hide != hidden {
        tree.set_hidden(header.title, hide);
    }
    hide != hidden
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

fn row() -> Container {
    Container::new(Style {
        flex_direction: FlexDirection::Row,
        flex_wrap: FlexWrap::Wrap,
        align_items: AlignItems::CENTER,
        align_content: AlignContent::CENTER,
        justify_content: JustifyContent::FLEX_END,
        gap: gap(8.0),
        flex_shrink: WRAPS_LAST,
        ..Default::default()
    })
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
    fn the_band_stays_one_line_while_everything_fits() {
        let (tree, header, _text) = laid_out(1280.0);
        assert!(!tree.is_hidden(header.title));
        assert_eq!(tree.layout(header.bar).unwrap().rect.height, HEIGHT);
    }
}
