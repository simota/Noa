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
            Text::Screen | Text::Heading => label.weight(STRONG),
            Text::Body => label,
            Text::Note => label.color(Role::Muted),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_roles_keep_their_order_of_size() {
        let larger_first = [Text::Screen, Text::Body, Text::Heading, Text::Note];
        for (at, larger) in larger_first.iter().enumerate() {
            for smaller in &larger_first[at + 1..] {
                assert!(
                    larger.size() > smaller.size(),
                    "{larger:?} {} vs {smaller:?} {}",
                    larger.size(),
                    smaller.size()
                );
            }
        }
    }
}
