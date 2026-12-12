use noa_gpui_core::style::{
    AlignItems, FlexDirection, LengthPercentage, Rect as LayoutRect, Size as LayoutSize, auto,
    length, percent,
};
use noa_gpui_core::widgets::{Container, Label, Tone, Truncation};
use noa_gpui_core::{Role, Style, UiTree, WidgetId};

use super::tag::Tag;
use super::text::Text;

/// What gives way first when the bar is short: the presence sentence shrinks to its
/// floor before the notice (the current processing state) is cut. The later factor
/// stays 1: below 1, flexbox hands a lone shrinking item only part of the overflow.
const SENTENCE_GIVES_WAY: f32 = 1000.0;
const NOTICE_GIVES_WAY: f32 = 1.0;

const DEMO: &str = "デモ";
const FOCUS_RING: f32 = 3.0;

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

/// One line: presence word and sentence, notice, then the trailing slot (returned)
/// for controls. `sentence` is (floor, max) at 100 % text: the presence sentence
/// keeps `floor` even when the notice must be cut (0 when the notice carries the
/// current state) and takes at most `max`.
pub fn status_bar(
    tree: &mut UiTree,
    parent: WidgetId,
    sentence: (f32, f32),
) -> (StatusBar, WidgetId) {
    let (floor, max) = sentence;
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
    let sentence_slot = tree.insert(
        Some(leading),
        Container::new(Style {
            flex_shrink: SENTENCE_GIVES_WAY,
            min_size: LayoutSize {
                width: length(crate::appearance::font(floor)),
                height: auto(),
            },
            max_size: LayoutSize {
                width: length(crate::appearance::font(max)),
                height: auto(),
            },
            ..Default::default()
        })
        .clip(true),
    );
    let sentence = tree.insert(
        Some(sentence_slot),
        Text::Note.label("").truncation(Truncation::Tail),
    );
    let notice_slot = tree.insert(
        Some(leading),
        Container::new(Style {
            flex_grow: 1.0,
            flex_shrink: NOTICE_GIVES_WAY,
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
            padding: LayoutRect {
                left: length(0.0),
                right: length(0.0),
                top: length(FOCUS_RING),
                bottom: length(FOCUS_RING),
            },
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

pub fn show_status(tree: &mut UiTree, bar: &StatusBar, presence: Option<&Presence>, notice: &str) {
    tree.set_accessible_label(bar.notice, notice);
    let notice = notice.to_owned();
    tree.update::<Label, _>(bar.notice, |label, cx| label.set_text(cx, notice));
    tree.set_hidden(bar.badge, presence.is_none());
    tree.set_hidden(bar.sentence, presence.is_none());
    let Some(presence) = presence else {
        return;
    };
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

    fn window() -> (UiTree, WidgetId) {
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
        (tree, root)
    }

    #[test]
    fn the_demo_badge_reads_the_same_everywhere() {
        let demo = Presence::demo("実エージェントは起動しません");
        assert_eq!((demo.word, demo.tone), ("デモ", Tone::Neutral));
    }

    #[test]
    fn a_screen_without_a_badge_hides_it_and_can_show_it_again() {
        let (mut tree, root) = window();
        let (bar, _trailing) = status_bar(&mut tree, root, (140.0, 360.0));
        show_status(&mut tree, &bar, None, "同期しました");
        assert!(tree.is_hidden(bar.badge) && tree.is_hidden(bar.sentence));
        assert!(!tree.is_hidden(bar.notice));
        let demo = Presence::demo("サンプルです");
        show_status(&mut tree, &bar, Some(&demo), "");
        assert!(!tree.is_hidden(bar.badge) && !tree.is_hidden(bar.sentence));
        assert_eq!(tree.get::<Tag>(bar.badge).unwrap().text(), "デモ");
    }

    #[test]
    fn the_whole_notice_is_readable_where_the_line_cuts_it() {
        let (mut tree, root) = window();
        let (bar, _trailing) = status_bar(&mut tree, root, (140.0, 360.0));
        let notice = "保存できません: ".to_owned() + &"理由".repeat(80);
        show_status(&mut tree, &bar, None, &notice);
        let mut text = TextStore::new(Default::default());
        tree.prepare(Size::new(480.0, 300.0), &mut text);
        let label = tree.get::<Label>(bar.notice).unwrap();
        assert_ne!(label.shown_text(), notice);
        assert_eq!(tree.accessible_label(bar.notice), Some(notice.as_str()));
    }

    #[test]
    fn a_focused_trailing_button_keeps_its_ring_inside_the_bar() {
        let (mut tree, root) = window();
        let (_bar, trailing) = status_bar(&mut tree, root, (140.0, 360.0));
        let button = tree.insert(
            Some(trailing),
            Button::new("再取得").control_size(noa_gpui_core::widgets::ControlSize::Small),
        );
        let mut text = TextStore::new(Default::default());
        tree.prepare(Size::new(800.0, 300.0), &mut text);
        let bar = tree.parent(trailing).unwrap();
        let bar_top = tree.window_origin(bar).unwrap().y;
        let bar_bottom = bar_top + tree.layout(bar).unwrap().rect.height;
        let top = tree.window_origin(button).unwrap().y;
        let bottom = top + tree.layout(button).unwrap().rect.height;
        assert!(top - FOCUS_RING >= bar_top, "{top} - ring above {bar_top}");
        assert!(
            bottom + FOCUS_RING <= bar_bottom,
            "{bottom} + ring below {bar_bottom}"
        );
    }

    #[test]
    fn the_notice_keeps_its_words_and_nothing_is_drawn_over_another() {
        let (mut tree, root) = window();
        let (bar, trailing) = status_bar(&mut tree, root, (0.0, 360.0));
        let demo = Presence::demo("組み込みのデータです。実エージェントは起動しません");
        let notice = "R1 (独立レビュー) · 完了";
        show_status(&mut tree, &bar, Some(&demo), notice);
        tree.insert(Some(trailing), Button::new("ラウンドごとに停止"));
        tree.insert(Some(trailing), Button::new("終了"));
        let mut text = TextStore::new(Default::default());
        for width in [720.0, 600.0, 480.0] {
            tree.prepare(Size::new(width, 300.0), &mut text);
            let shown = tree
                .get::<Label>(bar.notice)
                .unwrap()
                .shown_text()
                .to_owned();
            assert_eq!(shown, notice, "at {width}");
            let rect = |id| tree.window_rect(id).unwrap();
            let line = tree.parent(trailing).unwrap();
            let height = tree.layout(line).unwrap().rect.height;
            let (badge, sentence, notice, trailing) = (
                rect(bar.badge),
                rect(tree.parent(bar.sentence).unwrap()),
                rect(tree.parent(bar.notice).unwrap()),
                rect(trailing),
            );
            assert!(badge.x + badge.width <= sentence.x + 0.5, "at {width}");
            assert!(sentence.x + sentence.width <= notice.x + 0.5, "at {width}");
            assert!(notice.x + notice.width <= trailing.x + 0.5, "at {width}");
            assert!(trailing.x + trailing.width <= width + 0.5, "at {width}");
            if let Some(drawn) = tree.visible_rect(bar.sentence) {
                assert!(
                    drawn.x + drawn.width <= notice.x + 0.5,
                    "at {width}: {drawn:?}"
                );
            }
            for part in [badge, sentence, notice, trailing] {
                assert!(part.height <= height, "one line at {width}: {part:?}");
            }
        }
        let sentence = tree.get::<Label>(bar.sentence).unwrap();
        assert_ne!(sentence.shown_text(), sentence.text());
    }

    #[test]
    fn the_trailing_actions_stay_in_a_narrow_window() {
        let (mut tree, root) = window();
        let (bar, trailing) = status_bar(&mut tree, root, (140.0, 360.0));
        let presence = Presence::new("未接続", Tone::Critical, "理由".repeat(60));
        show_status(&mut tree, &bar, Some(&presence), &"通知".repeat(80));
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

    #[test]
    fn a_kept_sentence_holds_its_floor_and_draws_over_nothing() {
        let (mut tree, root) = window();
        let (bar, trailing) = status_bar(&mut tree, root, (140.0, 360.0));
        let presence = Presence::new("未接続", Tone::Critical, "理由".repeat(60));
        show_status(&mut tree, &bar, Some(&presence), &"通知".repeat(80));
        tree.insert(Some(trailing), Button::new("再接続"));
        let mut text = TextStore::new(Default::default());
        tree.prepare(Size::new(560.0, 300.0), &mut text);
        let sentence = tree
            .window_rect(tree.parent(bar.sentence).unwrap())
            .unwrap();
        let notice = tree.window_rect(tree.parent(bar.notice).unwrap()).unwrap();
        let trailing = tree.window_rect(trailing).unwrap();
        assert!(sentence.width >= 140.0 - 0.5, "{sentence:?}");
        assert!(sentence.x + sentence.width <= notice.x + 0.5);
        assert!(notice.x + notice.width <= trailing.x + 0.5);
    }
}
