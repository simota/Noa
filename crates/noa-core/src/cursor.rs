use crate::Rgb;

/// Ghostty `Config.TerminalColor`: `cursor-color` / `cursor-text` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalColor {
    Rgb(Rgb),
    CellForeground,
    CellBackground,
}

impl TerminalColor {
    /// `cell_fg` / `cell_bg` are the cell's colors after SGR 7 inverse, which
    /// is how Ghostty swaps `cell-foreground` and `cell-background` on an
    /// inverse cell.
    pub fn resolve(self, cell_fg: Rgb, cell_bg: Rgb) -> Rgb {
        match self {
            TerminalColor::Rgb(rgb) => rgb,
            TerminalColor::CellForeground => cell_fg,
            TerminalColor::CellBackground => cell_bg,
        }
    }

    pub fn rgb(self) -> Option<Rgb> {
        match self {
            TerminalColor::Rgb(rgb) => Some(rgb),
            TerminalColor::CellForeground | TerminalColor::CellBackground => None,
        }
    }
}

/// Ghostty `font.Metrics.Modifier`: `20%` grows a metric by a fifth, `-2`
/// shrinks it by two pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MetricModifier {
    Percent(f32),
    Absolute(i32),
}

impl MetricModifier {
    pub fn apply(self, value: f32) -> f32 {
        match self {
            MetricModifier::Percent(percent) => (value * (1.0 + percent / 100.0).max(0.0)).round(),
            MetricModifier::Absolute(delta) => (value + delta as f32).max(0.0),
        }
    }
}

/// `cursor-style-unfocused`: the cursor a pane draws while it does not own
/// the keyboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UnfocusedCursorStyle {
    #[default]
    BlockHollow,
    Block,
    Bar,
    Underline,
    Hidden,
}

/// `cursor-animation`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CursorAnimation {
    #[default]
    None,
    Smooth,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cell_colors_resolve_to_the_cell_and_rgb_ignores_it() {
        let fg = Rgb::new(1, 2, 3);
        let bg = Rgb::new(4, 5, 6);
        let red = Rgb::new(255, 0, 0);
        assert_eq!(TerminalColor::CellForeground.resolve(fg, bg), fg);
        assert_eq!(TerminalColor::CellBackground.resolve(fg, bg), bg);
        assert_eq!(TerminalColor::Rgb(red).resolve(fg, bg), red);
        assert_eq!(TerminalColor::CellForeground.rgb(), None);
        assert_eq!(TerminalColor::Rgb(red).rgb(), Some(red));
    }

    #[test]
    fn modifiers_apply_like_ghostty() {
        assert_eq!(MetricModifier::Percent(20.0).apply(10.0), 12.0);
        assert_eq!(MetricModifier::Percent(-50.0).apply(10.0), 5.0);
        assert_eq!(MetricModifier::Percent(-150.0).apply(10.0), 0.0);
        assert_eq!(MetricModifier::Absolute(3).apply(10.0), 13.0);
        assert_eq!(MetricModifier::Absolute(-30).apply(10.0), 0.0);
    }
}
