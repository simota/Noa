use noa_gpui_core::style::{LengthPercentage, Size as LayoutSize, auto, length};
use noa_gpui_core::theme::{MARK_CONTRAST, TEXT_CONTRAST, mix, readable};
use noa_gpui_core::widgets::{Container, Label, Tone};
use noa_gpui_core::{Style, Theme, UiTree, WidgetId};
use noa_gpui_scene::Color;

use crate::chrome::look::tone_ink;
use crate::chrome::tag::grounds;
use crate::chrome::text::Text;
use crate::fleet::{Need, Phase};

pub(super) const GUTTER: f32 = 12.0;

pub(super) fn gap(px: f32) -> LayoutSize<LengthPercentage> {
    LayoutSize {
        width: length(crate::appearance::space(px)),
        height: length(crate::appearance::space(px)),
    }
}

pub(super) fn fill_remaining() -> Style {
    Style {
        flex_grow: 1.0,
        flex_basis: length(0.0),
        min_size: LayoutSize {
            width: length(0.0),
            height: length(0.0),
        },
        ..Default::default()
    }
}

pub(super) fn spacer(tree: &mut UiTree, parent: WidgetId) {
    tree.insert(Some(parent), Container::row().grow(1.0));
}

/// The tone a need is said in: a decision waits (warning), a failure is
/// critical, a notice is the accent; a quiet worker is muted (`None`).
pub(super) fn need_tone(need: Need) -> Option<Tone> {
    match need {
        Need::Approval | Need::Question => Some(Tone::Warning),
        Need::Failure => Some(Tone::Critical),
        Need::Notice => Some(Tone::Accent),
        Need::Quiet => None,
    }
}

/// Text or a mark in `tone`, readable on every ground (muted for `None`).
pub(super) fn ink(theme: &Theme, tone: Option<Tone>) -> Color {
    match tone {
        Some(tone) => tone_ink(theme, tone),
        None => readable(theme.muted, theme.text, &grounds(theme), TEXT_CONTRAST),
    }
}

/// A phase's colour for bars and swatches: its theme role's hue, made at
/// least 3:1 on every ground in either appearance. A bar also carries its
/// phase in the legend and its lane's accessible name, never by colour only.
pub(super) fn phase_mark(theme: &Theme, phase: Phase) -> Color {
    let base = match phase {
        Phase::Running => theme.success,
        Phase::Quiet => mix(theme.success, theme.muted, 0.7),
        Phase::Permission => theme.warning,
        Phase::Input => mix(theme.warning, theme.critical, 0.55),
        Phase::Ended => theme.muted,
    };
    readable(base, theme.text, &grounds(theme), MARK_CONTRAST)
}

pub(super) fn fixed_width(width: f32) -> Style {
    Style {
        size: LayoutSize {
            width: length(width),
            height: auto(),
        },
        flex_shrink: 0.0,
        ..Default::default()
    }
}

pub(super) fn caption(tree: &mut UiTree, parent: WidgetId, text: impl Into<String>) -> WidgetId {
    tree.insert(Some(parent), Text::Note.label(text))
}

pub(super) fn set_label(tree: &mut UiTree, id: WidgetId, text: String) {
    tree.update::<Label, _>(id, |l, cx| l.set_text(cx, text));
}

/// The parts that are known, joined by `separator`.
pub(super) fn joined(parts: &[&str], separator: &str) -> String {
    parts
        .iter()
        .filter(|part| !part.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join(separator)
}

#[cfg(test)]
mod tests {
    use super::*;
    use noa_gpui_core::Appearance;
    use noa_gpui_core::theme::{Design, contrast, over};

    /// D-11: a phase's bar and a need's symbol read in either appearance,
    /// and no two phases share a colour: the bars of one lane stay apart.
    #[test]
    fn phase_marks_and_need_inks_read_on_every_ground() {
        for design in Design::ALL {
            for appearance in [Appearance::Light, Appearance::Dark] {
                let theme = Theme::new(design, appearance);
                let at = format!("{design:?} {appearance:?}");
                let marks: Vec<Color> = Phase::LEGEND
                    .iter()
                    .map(|phase| phase_mark(&theme, *phase))
                    .collect();
                for ground in grounds(&theme) {
                    for (phase, mark) in Phase::LEGEND.iter().zip(&marks) {
                        let ratio = contrast(over(*mark, ground), ground);
                        assert!(ratio >= MARK_CONTRAST, "{at} {phase:?} {ratio:.2}");
                    }
                    for need in [
                        Need::Approval,
                        Need::Failure,
                        Need::Question,
                        Need::Notice,
                        Need::Quiet,
                    ] {
                        let ratio = contrast(ink(&theme, need_tone(need)), ground);
                        assert!(ratio >= TEXT_CONTRAST, "{at} {need:?} {ratio:.2}");
                    }
                }
                for (i, a) in marks.iter().enumerate() {
                    for b in &marks[i + 1..] {
                        assert_ne!(a, b, "{at}: two phases share a colour");
                    }
                }
            }
        }
    }
}
