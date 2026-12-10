use noa_gpui_core::widgets::ControlSize;

const SIZES: [ControlSize; 4] = [
    ControlSize::Mini,
    ControlSize::Small,
    ControlSize::Regular,
    ControlSize::Large,
];

pub fn control_size(base: ControlSize) -> ControlSize {
    scaled(base, crate::appearance::font(1.0))
}

fn scaled(base: ControlSize, scale: f32) -> ControlSize {
    let wanted = base.scale() * scale;
    SIZES
        .into_iter()
        .filter(|size| size.scale() >= base.scale())
        .min_by(|a, b| {
            let gap = |s: &ControlSize| (s.scale() - wanted).abs();
            gap(a)
                .total_cmp(&gap(b))
                .then(b.scale().total_cmp(&a.scale()))
        })
        .unwrap_or(base)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controls_whose_text_ignores_the_stylesheet_follow_the_text_scale() {
        assert_eq!(control_size(ControlSize::Small), ControlSize::Small);
        let at = |base, scale| scaled(base, scale);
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
