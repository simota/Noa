//! Colours that tell series and identities apart (chart lines, speaker names), made
//! readable on the theme's background, surface and alternate surface.
//!
//! The hues come in a fixed order and wrap after [`COUNT`]; a chart with more series
//! needs a second cue (a label, a line style). Colour is never the only cue: a series
//! also carries its name in a legend or beside its mark.

use noa_gpui_core::Theme;
use noa_gpui_core::theme::{MARK_CONTRAST, TEXT_CONTRAST, readable};
use noa_gpui_scene::Color;

/// How many hues there are before they repeat.
pub const COUNT: usize = 6;

const HUES: [Color; COUNT] = [
    Color::hex(0x3b82f6),
    Color::hex(0xe8743b),
    Color::hex(0x2e9e6b),
    Color::hex(0x9b6bdf),
    Color::hex(0xd9569a),
    Color::hex(0xa8932a),
];

/// The colour of series `index` for lines and marks: at least 3:1 on every ground.
pub fn mark(theme: &Theme, index: usize) -> Color {
    on_grounds(theme, index, MARK_CONTRAST)
}

/// The colour of series `index` for text such as a speaker's name: at least 4.5:1
/// on every ground.
pub fn ink(theme: &Theme, index: usize) -> Color {
    on_grounds(theme, index, TEXT_CONTRAST)
}

/// The series index of an agent, the same in every widget: Noa, claude, codex, agy,
/// then any other.
pub fn of_agent(name: &str) -> usize {
    match name.to_ascii_lowercase().as_str() {
        "noa" => 0,
        "claude" => 1,
        "codex" => 2,
        "agy" | "antigravity" | "gemini" => 3,
        _ => 4,
    }
}

fn on_grounds(theme: &Theme, index: usize, min: f32) -> Color {
    let hue = HUES[index % COUNT];
    readable(hue, theme.text, &super::tag::grounds(theme), min)
}

#[cfg(test)]
mod tests {
    use super::*;
    use noa_gpui_core::Appearance;
    use noa_gpui_core::theme::{Design, contrast};

    fn lab(c: Color) -> [f32; 3] {
        let lin = |v: f32| {
            if v <= 0.040_45 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        let (r, g, b) = (lin(c.r), lin(c.g), lin(c.b));
        let x = (0.4124 * r + 0.3576 * g + 0.1805 * b) / 0.950_47;
        let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        let z = (0.0193 * r + 0.1192 * g + 0.9505 * b) / 1.088_83;
        let f = |t: f32| {
            if t > 0.008_856 {
                t.cbrt()
            } else {
                7.787 * t + 16.0 / 116.0
            }
        };
        let (fx, fy, fz) = (f(x), f(y), f(z));
        [116.0 * fy - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz)]
    }

    fn distance(a: Color, b: Color) -> f32 {
        let (a, b) = (lab(a), lab(b));
        ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
    }

    #[test]
    fn series_read_on_every_ground_and_stay_apart_in_both_appearances() {
        for design in Design::ALL {
            for appearance in [Appearance::Light, Appearance::Dark] {
                let theme = Theme::new(design, appearance);
                let at = format!("{design:?} {appearance:?}");
                for index in 0..COUNT {
                    for ground in super::super::tag::grounds(&theme) {
                        let text = contrast(ink(&theme, index), ground);
                        let line = contrast(mark(&theme, index), ground);
                        assert!(text >= TEXT_CONTRAST, "{at} #{index} text {text:.2}");
                        assert!(line >= MARK_CONTRAST, "{at} #{index} mark {line:.2}");
                    }
                    for other in index + 1..COUNT {
                        for pick in [ink, mark] {
                            let apart = distance(pick(&theme, index), pick(&theme, other));
                            assert!(apart >= 20.0, "{at} #{index} and #{other}: {apart:.1}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn an_agent_has_one_colour_everywhere() {
        assert_eq!(of_agent("Claude"), of_agent("claude"));
        let named = ["noa", "claude", "codex", "agy"].map(of_agent);
        for (at, index) in named.iter().enumerate() {
            assert!(!named[at + 1..].contains(index));
        }
        assert_eq!(ink(&Theme::default(), COUNT), ink(&Theme::default(), 0));
    }
}
