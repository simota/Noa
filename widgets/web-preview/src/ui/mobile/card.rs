use noa_gpui_core::style::{
    AlignItems, FlexDirection, JustifyContent, Rect as LayoutRect, Size as LayoutSize, auto,
    length, percent,
};
use noa_gpui_core::widgets::{Button, Container};
use noa_gpui_core::{Role, Style, UiTree, WidgetId};

use super::super::feedback::set_label;
use crate::appearance::space;
use crate::chrome::emphasis::{Emphasis, button};
use crate::chrome::text::Text;

const WIDTH: f32 = 460.0;
const MOST_LINES: u32 = 8;

/// What the person can do about a screen that is not shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Way {
    Boot,
    BootAgain,
    Reconnect,
    LookAgain,
}

impl Way {
    fn label(self) -> &'static str {
        match self {
            Way::Boot => "起動",
            Way::BootAgain => "もう一度起動",
            Way::Reconnect => "つなぎ直す",
            Way::LookAgain => "もう一度探す",
        }
    }
}

/// Stands in the place of the device's screen while there is none to operate.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Card {
    pub title: String,
    pub cause: String,
    pub way: Option<Way>,
}

impl Card {
    pub fn waiting(title: impl Into<String>, cause: impl Into<String>) -> Card {
        Card {
            title: title.into(),
            cause: cause.into(),
            way: None,
        }
    }

    pub fn stopped(title: impl Into<String>, cause: impl Into<String>, way: Way) -> Card {
        Card {
            way: Some(way),
            ..Self::waiting(title, cause)
        }
    }
}

pub(super) struct CardWidgets {
    pub panel: WidgetId,
    pub title: WidgetId,
    pub cause: WidgetId,
    pub way: WidgetId,
}

impl CardWidgets {
    pub fn build(tree: &mut UiTree, parent: WidgetId) -> CardWidgets {
        let gap = space(12.0);
        let panel = tree.insert(
            Some(parent),
            Container::new(Style {
                flex_direction: FlexDirection::Column,
                align_items: AlignItems::CENTER,
                justify_content: JustifyContent::CENTER,
                flex_grow: 1.0,
                padding: LayoutRect::length(gap),
                size: LayoutSize {
                    width: percent(1.0),
                    height: auto(),
                },
                ..Default::default()
            })
            .background(Role::SurfaceAlt),
        );
        let content = tree.insert(
            Some(panel),
            Container::new(Style {
                flex_direction: FlexDirection::Column,
                gap: LayoutSize::length(gap),
                size: LayoutSize {
                    width: percent(1.0),
                    height: auto(),
                },
                max_size: LayoutSize {
                    width: length(WIDTH),
                    height: auto(),
                },
                ..Default::default()
            }),
        );
        let title = tree.insert(Some(content), Text::Screen.label("").wrap(true));
        let cause = tree.insert(
            Some(content),
            Text::Body
                .label("")
                .wrap(true)
                .max_lines(MOST_LINES)
                .selectable(true),
        );
        let row = tree.insert(Some(content), Container::row());
        let way = tree.insert(Some(row), button("", Emphasis::Primary));
        CardWidgets {
            panel,
            title,
            cause,
            way,
        }
    }

    pub fn show(&self, tree: &mut UiTree, card: Option<&Card>) {
        tree.set_hidden(self.panel, card.is_none());
        let Some(card) = card else { return };
        set_label(tree, self.title, &card.title);
        set_label(tree, self.cause, &card.cause);
        tree.set_hidden(self.cause, card.cause.is_empty());
        tree.set_hidden(self.way, card.way.is_none());
        if let Some(way) = card.way {
            tree.update::<Button, _>(self.way, |button, cx| button.set_label(cx, way.label()));
        }
    }
}
