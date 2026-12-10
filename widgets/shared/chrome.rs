//! Window chrome shared by the standalone native widgets: the header band, the
//! status bar with the demo / connection badge, button emphasis, state looks
//! and text roles. Included as source so widgets keep their independent Cargo
//! workspaces.

use noa_gpui_core::style::{
    AlignItems, FlexDirection, Rect as LayoutRect, Size as LayoutSize, auto, length, percent,
};
use noa_gpui_core::theme::{TEXT_CONTRAST, mix, over, readable};
use noa_gpui_core::widgets::{Button, ButtonStyle, Container, Label, Tag, Tone, Truncation};
use noa_gpui_core::{Paint, Role, Style, Theme, UiTree, WidgetId};
use noa_gpui_scene::Color;

pub const HEADER_HEIGHT: f32 = 48.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Text {
    Screen,
    Heading,
    Body,
    Note,
}

impl Text {
    pub fn size(self) -> f32 {
        crate::appearance::font(match self {
            Text::Screen => 16.0,
            Text::Heading => 13.0,
            Text::Body => 14.0,
            Text::Note => 12.0,
        })
    }

    pub fn label(self, text: impl Into<String>) -> Label {
        let label = Label::new(text).font_size(self.size());
        match self {
            Text::Screen | Text::Heading => label.weight(700),
            Text::Body => label,
            Text::Note => label.color(Role::Muted),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Emphasis {
    Primary,
    Normal,
    Quiet,
}

pub fn button(label: impl Into<String>, emphasis: Emphasis) -> Button {
    let button = Button::new(label);
    match emphasis {
        Emphasis::Primary => button.default_button(true).cancel_button(false),
        Emphasis::Normal => button,
        Emphasis::Quiet => button.style(ButtonStyle::Recessed),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Look {
    pub tone: Tone,
    pub label: &'static str,
}

impl Look {
    pub const fn new(tone: Tone, label: &'static str) -> Self {
        Self { tone, label }
    }

    pub fn ink(self, theme: &Theme) -> Paint {
        match self.tone {
            Tone::Neutral => Role::Muted.into(),
            tone => tone_ink(theme, tone).into(),
        }
    }

    pub fn text(self, theme: &Theme, role: Text) -> Label {
        let label = role.label(self.label).color(self.ink(theme));
        match self.tone {
            Tone::Neutral => label,
            _ => label.weight(700),
        }
    }

    pub fn tag(self) -> Tag {
        Tag::new(self.label).tone(self.tone)
    }
}

pub fn tone_ink(theme: &Theme, tone: Tone) -> Color {
    let (base, toward_text) = match tone {
        Tone::Neutral => return theme.text,
        Tone::Accent => (theme.accent, 0.15),
        Tone::Warning => (theme.warning, 0.6),
        Tone::Success => (theme.success, 0.3),
        Tone::Critical => (theme.critical, 0.3),
    };
    let surface = over(theme.surface, theme.background);
    let grounds = [theme.background, surface, over(theme.surface_alt, surface)];
    readable(
        mix(base, theme.text, toward_text),
        theme.text,
        &grounds,
        TEXT_CONTRAST,
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeaderParts {
    pub bar: WidgetId,
    pub title: WidgetId,
    pub context: WidgetId,
    pub actions: WidgetId,
}

pub fn header(tree: &mut UiTree, parent: WidgetId, screen: &str, context: &str) -> HeaderParts {
    let bar = tree.insert(
        Some(parent),
        Container::new(Style {
            flex_direction: FlexDirection::Row,
            align_items: AlignItems::CENTER,
            gap: gap(12.0),
            padding: LayoutRect {
                left: length(16.0),
                right: length(16.0),
                top: length(0.0),
                bottom: length(0.0),
            },
            size: LayoutSize {
                width: percent(1.0),
                height: length(HEADER_HEIGHT),
            },
            flex_shrink: 0.0,
            ..Default::default()
        })
        .background(Role::Surface)
        .border(1.0, Role::Separator),
    );
    let title = tree.insert(Some(bar), Text::Screen.label(screen));
    let slot = tree.insert(Some(bar), Container::new(shrinking(1.0)));
    let context = tree.insert(
        Some(slot),
        Text::Note.label(context).truncation(Truncation::Tail),
    );
    let actions = tree.insert(Some(bar), row(10.0));
    HeaderParts {
        bar,
        title,
        context,
        actions,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Connection {
    Demo,
    Connecting,
    Connected,
    Stale,
    Disconnected,
}

impl Connection {
    pub fn look(self) -> Look {
        match self {
            Connection::Demo => Look::new(Tone::Neutral, "デモ"),
            Connection::Connecting => Look::new(Tone::Neutral, "接続待ち"),
            Connection::Connected => Look::new(Tone::Success, "接続済み"),
            Connection::Stale => Look::new(Tone::Warning, "遅延"),
            Connection::Disconnected => Look::new(Tone::Critical, "切断"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StatusBarParts {
    pub bar: WidgetId,
    pub badge: WidgetId,
    pub state: WidgetId,
    pub message: WidgetId,
}

pub fn status_bar(tree: &mut UiTree, parent: WidgetId, state_width: (f32, f32)) -> StatusBarParts {
    let bar = tree.insert(
        Some(parent),
        Container::new(Style {
            flex_direction: FlexDirection::Row,
            align_items: AlignItems::CENTER,
            gap: gap(10.0),
            padding: LayoutRect {
                left: length(12.0),
                right: length(12.0),
                top: length(0.0),
                bottom: length(0.0),
            },
            size: LayoutSize {
                width: percent(1.0),
                height: length(crate::appearance::font(24.0)),
            },
            flex_shrink: 0.0,
            ..Default::default()
        })
        .background(Role::Surface)
        .border(1.0, Role::Separator),
    );
    let badge = tree.insert(Some(bar), Connection::Demo.look().tag());
    let (min, max) = state_width;
    let state_slot = tree.insert(
        Some(bar),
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
    let state = tree.insert(
        Some(state_slot),
        Text::Note.label("").truncation(Truncation::Tail),
    );
    let message_slot = tree.insert(Some(bar), Container::new(shrinking(1.0)));
    let message = tree.insert(
        Some(message_slot),
        Text::Note
            .label("")
            .color(Role::Text)
            .truncation(Truncation::Tail),
    );
    StatusBarParts {
        bar,
        badge,
        state,
        message,
    }
}

pub fn show_connection(
    tree: &mut UiTree,
    parts: &StatusBarParts,
    connection: Connection,
    sentence: impl Into<String>,
) {
    let look = connection.look();
    tree.update::<Tag, _>(parts.badge, |tag, cx| {
        tag.set_text(cx, look.label);
        tag.set_tone(cx, look.tone);
    });
    let sentence = sentence.into();
    let color = match connection {
        Connection::Stale | Connection::Disconnected => Role::Text,
        _ => Role::Muted,
    };
    tree.update::<Label, _>(parts.state, |label, cx| {
        label.set_text(cx, sentence);
        label.set_color(cx, color);
    });
}

fn gap(px: f32) -> LayoutSize<noa_gpui_core::style::LengthPercentage> {
    LayoutSize {
        width: length(crate::appearance::space(px)),
        height: length(crate::appearance::space(px)),
    }
}

fn row(gap_px: f32) -> Container {
    Container::new(Style {
        flex_direction: FlexDirection::Row,
        align_items: AlignItems::CENTER,
        gap: gap(gap_px),
        flex_shrink: 0.0,
        ..Default::default()
    })
}

fn shrinking(grow: f32) -> Style {
    Style {
        flex_grow: grow,
        flex_shrink: 1.0,
        flex_basis: length(0.0),
        min_size: LayoutSize {
            width: length(0.0),
            height: auto(),
        },
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use noa_gpui_core::theme::{Design, contrast};
    use noa_gpui_core::{Appearance, Widget};

    #[test]
    fn primary_fills_without_taking_enter_from_the_screen() {
        let primary = button("承認画面へ", Emphasis::Primary);
        assert!(primary.key_equivalent().is_none());
        let filled = Button::new("x").default_button(true);
        assert!(filled.key_equivalent().is_some());
        assert!(button("詳細", Emphasis::Quiet).key_equivalent().is_none());
    }

    #[test]
    fn state_ink_reads_on_every_ground_in_both_appearances() {
        for design in Design::ALL {
            for appearance in [Appearance::Light, Appearance::Dark] {
                let theme = Theme::new(design, appearance);
                let surface = over(theme.surface, theme.background);
                let grounds = [theme.background, surface, over(theme.surface_alt, surface)];
                for tone in [Tone::Accent, Tone::Success, Tone::Warning, Tone::Critical] {
                    let ink = tone_ink(&theme, tone);
                    for ground in grounds {
                        let ratio = contrast(ink, ground);
                        assert!(
                            ratio >= TEXT_CONTRAST,
                            "{design:?} {appearance:?} {tone:?}: {ratio:.2}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn neutral_states_stay_muted_and_others_take_their_ink() {
        let theme = Theme::for_appearance(Appearance::Light);
        let running = Look::new(Tone::Neutral, "実行中");
        assert_eq!(running.ink(&theme), Paint::Role(Role::Muted));
        let waiting = Look::new(Tone::Warning, "承認待ち");
        assert_eq!(
            waiting.ink(&theme),
            Paint::Fixed(tone_ink(&theme, Tone::Warning))
        );
        assert_ne!(tone_ink(&theme, Tone::Warning), theme.warning);
    }

    #[test]
    fn the_header_shrinks_its_context_before_anything_else() {
        let mut tree = UiTree::new();
        let root = tree.insert(None, Container::column());
        let parts = header(&mut tree, root, "Agent Dashboard", &"文脈".repeat(80));
        tree.insert(Some(parts.actions), Button::new("操作"));
        let mut text = noa_gpui_text::TextStore::new(Default::default());
        tree.prepare(noa_gpui_scene::Size::new(480.0, 200.0), &mut text);
        let title = tree.get::<Label>(parts.title).unwrap();
        assert_eq!(title.shown_text(), "Agent Dashboard");
        let context = tree.get::<Label>(parts.context).unwrap();
        assert_ne!(context.shown_text(), context.text());
        let bar = tree.layout(parts.bar).unwrap().rect;
        let actions = tree.layout(parts.actions).unwrap().rect;
        assert!(actions.x + actions.width <= bar.width - 16.0 + 0.5);
    }
}
