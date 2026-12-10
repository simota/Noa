use noa_gpui_core::widgets::{Button, ButtonStyle};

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

#[cfg(test)]
mod tests {
    use super::*;
    use noa_gpui_core::Widget;

    #[test]
    fn primary_fills_without_taking_enter_from_the_screen() {
        assert!(
            button("承認画面へ", Emphasis::Primary)
                .key_equivalent()
                .is_none()
        );
        assert!(
            Button::new("x")
                .default_button(true)
                .key_equivalent()
                .is_some()
        );
        assert!(button("詳細", Emphasis::Quiet).key_equivalent().is_none());
        assert!(!button("詳細", Emphasis::Normal).is_selected());
    }
}
