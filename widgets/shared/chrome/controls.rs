use noa_gpui_core::widgets::ControlSize;

/// The toolkit control size closest to `base` at the saved text scale, for menus,
/// segments and steppers, whose text ignores the stylesheet (largest step: 115 %).
pub fn control_size(base: ControlSize) -> ControlSize {
    crate::appearance::control_size_at(base, crate::appearance::font(1.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controls_whose_text_ignores_the_stylesheet_follow_the_text_scale() {
        assert_eq!(control_size(ControlSize::Small), ControlSize::Small);
        let at = crate::appearance::control_size_at;
        assert_eq!(at(ControlSize::Small, 1.0), ControlSize::Small);
        assert_eq!(at(ControlSize::Small, 1.15), ControlSize::Regular);
        assert_eq!(at(ControlSize::Small, 1.3), ControlSize::Large);
        assert_eq!(at(ControlSize::Small, 1.5), ControlSize::Large);
        assert_eq!(at(ControlSize::Regular, 1.0), ControlSize::Regular);
        assert_eq!(at(ControlSize::Regular, 1.15), ControlSize::Large);
        assert_eq!(at(ControlSize::Mini, 1.15), ControlSize::Small);
        assert_eq!(at(ControlSize::Mini, 1.5), ControlSize::Large);
        assert_eq!(at(ControlSize::Large, 1.5), ControlSize::Large);
    }
}
