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
    fn each_role_has_its_own_size() {
        let sizes = [Text::Screen, Text::Heading, Text::Body, Text::Note].map(Text::size);
        assert!(sizes.windows(2).all(|pair| pair[0] != pair[1]));
    }
}
