use noa_gpui_core::Role;
use noa_gpui_core::widgets::Label;

pub const STRONG: u16 = 600;
const _: () = assert!(STRONG <= 600);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Text {
    Screen,
    Heading,
    Body,
    Note,
}

impl Text {
    /// The role's size at 100 % text.
    pub fn points(self) -> f32 {
        match self {
            Text::Screen => 16.0,
            Text::Heading => 13.0,
            Text::Body => 14.0,
            Text::Note => 12.0,
        }
    }

    /// The role's size at the saved text scale.
    pub fn size(self) -> f32 {
        crate::appearance::font(self.points())
    }

    /// The role's weight.
    pub fn weight(self) -> u16 {
        match self {
            Text::Screen | Text::Heading => STRONG,
            Text::Body | Text::Note => 400,
        }
    }

    pub fn label(self, text: impl Into<String>) -> Label {
        let label = Label::new(text)
            .font_size(self.size())
            .weight(self.weight());
        match self {
            Text::Note => label.color(Role::Muted),
            _ => label,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use noa_gpui_core::widgets::Container;
    use noa_gpui_core::{Theme, UiTree};
    use noa_gpui_scene::{Color, DrawCommand, Size};
    use noa_gpui_text::TextStore;

    struct Drawn {
        size: f32,
        weight: u16,
        color: Color,
    }

    fn drawn(role: Text) -> Drawn {
        let mut tree = UiTree::new();
        let root = tree.insert(None, Container::column());
        tree.insert(Some(root), role.label("Agent 一覧"));
        let mut text = TextStore::new(Default::default());
        tree.prepare(Size::new(400.0, 200.0), &mut text);
        let (layout, color) = tree
            .display_list()
            .commands()
            .iter()
            .find_map(|command| match command {
                DrawCommand::Text { layout, color, .. } => Some((*layout, *color)),
                _ => None,
            })
            .expect("the label is drawn");
        let glyphs: Vec<(f32, u16)> = text
            .layouts()
            .buffer(layout)
            .layout_runs()
            .flat_map(|run| run.glyphs.iter())
            .map(|glyph| (glyph.font_size, glyph.font_weight.0))
            .collect();
        let (size, weight) = glyphs[0];
        assert!(glyphs.iter().all(|&glyph| glyph == (size, weight)));
        Drawn {
            size,
            weight,
            color,
        }
    }

    #[test]
    fn each_role_draws_its_own_size_weight_and_colour() {
        let larger_first = [Text::Screen, Text::Body, Text::Heading, Text::Note];
        let drawn: Vec<Drawn> = larger_first.iter().map(|&role| drawn(role)).collect();
        for (at, larger) in drawn.iter().enumerate() {
            for (smaller, role) in drawn[at + 1..].iter().zip(&larger_first[at + 1..]) {
                assert!(
                    larger.size > smaller.size,
                    "{:?} draws {} and {role:?} {}",
                    larger_first[at],
                    larger.size,
                    smaller.size
                );
            }
        }
        for (role, drawn) in larger_first.iter().zip(&drawn) {
            assert_eq!(drawn.size, role.size(), "{role:?}");
            let weight = match role {
                Text::Screen | Text::Heading => STRONG,
                Text::Body | Text::Note => 400,
            };
            assert_eq!(drawn.weight, weight, "{role:?}");
        }
        let theme = Theme::default();
        let [_, body, _, note] = &drawn[..] else {
            unreachable!()
        };
        assert_eq!(body.color, theme.color(Role::Text));
        assert_eq!(note.color, theme.color(Role::Muted));
    }
}
