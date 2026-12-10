use noa_gpui_core::style::{
    AlignItems, FlexDirection, FlexWrap, LengthPercentage, Rect as LayoutRect, Size as LayoutSize,
    auto, length, percent,
};
use noa_gpui_core::widgets::{Container, Label, Tag, Tone, Truncation};
use noa_gpui_core::{Role, Style, UiTree, WidgetId};

use super::text::Text;

const DEMO: &str = "デモ";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Presence {
    pub word: &'static str,
    pub tone: Tone,
    pub sentence: String,
}

impl Presence {
    pub fn new(word: &'static str, tone: Tone, sentence: impl Into<String>) -> Self {
        Self {
            word,
            tone,
            sentence: sentence.into(),
        }
    }

    pub fn demo(sentence: impl Into<String>) -> Self {
        Self::new(DEMO, Tone::Neutral, sentence)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StatusBar {
    pub badge: WidgetId,
    pub sentence: WidgetId,
    pub notice: WidgetId,
}

pub fn status_bar(
    tree: &mut UiTree,
    parent: WidgetId,
    sentence_width: (f32, f32),
) -> (StatusBar, WidgetId) {
    let bar = tree.insert(
        Some(parent),
        Container::new(Style {
            flex_direction: FlexDirection::Row,
            align_items: AlignItems::CENTER,
            gap: gap(12.0),
            padding: LayoutRect {
                left: length(12.0),
                right: length(12.0),
                top: length(crate::appearance::space(2.0)),
                bottom: length(crate::appearance::space(2.0)),
            },
            size: LayoutSize {
                width: percent(1.0),
                height: auto(),
            },
            min_size: LayoutSize {
                width: length(0.0),
                height: length(crate::appearance::font(24.0)),
            },
            flex_shrink: 0.0,
            ..Default::default()
        })
        .background(Role::Surface)
        .border(1.0, Role::Separator),
    );
    let leading = tree.insert(
        Some(bar),
        Container::new(Style {
            flex_direction: FlexDirection::Row,
            flex_wrap: FlexWrap::Wrap,
            align_items: AlignItems::CENTER,
            gap: gap(10.0),
            flex_grow: 1.0,
            flex_shrink: 1.0,
            flex_basis: length(0.0),
            min_size: LayoutSize {
                width: length(0.0),
                height: auto(),
            },
            ..Default::default()
        }),
    );
    let badge = tree.insert(Some(leading), Tag::new(DEMO).tone(Tone::Neutral));
    let (min, max) = sentence_width;
    let sentence_slot = tree.insert(
        Some(leading),
        Container::new(Style {
            flex_shrink: 1.0,
            min_size: LayoutSize {
                width: length(crate::appearance::font(min)),
                height: auto(),
            },
            max_size: LayoutSize {
                width: length(crate::appearance::font(max)),
                height: auto(),
            },
            ..Default::default()
        }),
    );
    let sentence = tree.insert(
        Some(sentence_slot),
        Text::Note.label("").truncation(Truncation::Tail),
    );
    let notice_slot = tree.insert(
        Some(leading),
        Container::new(Style {
            flex_grow: 1.0,
            flex_shrink: 1.0,
            flex_basis: length(0.0),
            min_size: LayoutSize {
                width: length(0.0),
                height: auto(),
            },
            ..Default::default()
        }),
    );
    let notice = tree.insert(
        Some(notice_slot),
        Text::Note
            .label("")
            .color(Role::Text)
            .truncation(Truncation::Tail),
    );
    let trailing = tree.insert(
        Some(bar),
        Container::new(Style {
            flex_direction: FlexDirection::Row,
            align_items: AlignItems::CENTER,
            gap: gap(8.0),
            flex_shrink: 0.0,
            ..Default::default()
        }),
    );
    (
        StatusBar {
            badge,
            sentence,
            notice,
        },
        trailing,
    )
}

pub fn show_status(tree: &mut UiTree, bar: &StatusBar, presence: &Presence, notice: &str) {
    let (word, tone) = (presence.word, presence.tone);
    tree.update::<Tag, _>(bar.badge, |tag, cx| {
        tag.set_text(cx, word);
        tag.set_tone(cx, tone);
    });
    let color = match tone {
        Tone::Warning | Tone::Critical => Role::Text,
        _ => Role::Muted,
    };
    let sentence = presence.sentence.clone();
    tree.set_accessible_label(bar.badge, format!("{word}: {sentence}"));
    tree.update::<Label, _>(bar.sentence, |label, cx| {
        label.set_text(cx, sentence);
        label.set_color(cx, color);
    });
    let notice = notice.to_owned();
    tree.update::<Label, _>(bar.notice, |label, cx| label.set_text(cx, notice));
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
    use noa_gpui_core::widgets::Button;
    use noa_gpui_scene::Size;
    use noa_gpui_text::TextStore;

    #[test]
    fn the_demo_badge_reads_the_same_everywhere() {
        let demo = Presence::demo("実エージェントは起動しません");
        assert_eq!((demo.word, demo.tone), ("デモ", Tone::Neutral));
    }

    #[test]
    fn the_trailing_actions_stay_in_a_narrow_window() {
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
        let (bar, trailing) = status_bar(&mut tree, root, (140.0, 360.0));
        let presence = Presence::new("未接続", Tone::Critical, "理由".repeat(60));
        show_status(&mut tree, &bar, &presence, &"通知".repeat(80));
        let action = tree.insert(Some(trailing), Button::new("再接続"));
        let mut text = TextStore::new(Default::default());
        let width = 360.0;
        tree.prepare(Size::new(width, 300.0), &mut text);
        let origin = tree.window_origin(action).unwrap();
        let rect = tree.layout(action).unwrap().rect;
        assert!(origin.x >= 0.0 && origin.x + rect.width <= width + 0.5);
        let tag = tree.get::<Tag>(bar.badge).unwrap();
        assert_eq!(tag.text(), "未接続");
        let notice = tree.get::<Label>(bar.notice).unwrap();
        assert!(notice.text().starts_with("通知"));
        let sentence = tree.get::<Label>(bar.sentence).unwrap();
        assert!(sentence.shown_text().starts_with("理由"));
    }
}
