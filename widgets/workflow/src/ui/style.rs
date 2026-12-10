use noa_gpui_core::style::{
    FlexDirection, Position, Rect as LayoutRect, Size as LayoutSize, auto, length, percent,
};
use noa_gpui_core::widgets::Tone;
use noa_gpui_core::{Appearance, Style, Theme};
use noa_gpui_scene::Color;
use workflow::model::NodeState;

pub(super) const MIN_CONNECTION_TARGET: f32 = 32.0;

pub(super) fn fill() -> Style {
    Style {
        flex_grow: 1.0,
        flex_shrink: 1.0,
        flex_basis: length(0.0),
        min_size: LayoutSize {
            width: length(0.0),
            height: length(0.0),
        },
        ..Default::default()
    }
}
pub(super) fn column() -> Style {
    Style {
        flex_direction: FlexDirection::Column,
        gap: LayoutSize {
            width: length(crate::appearance::space(8.0)),
            height: length(crate::appearance::space(8.0)),
        },
        ..fill()
    }
}
pub(super) fn root() -> Style {
    Style {
        flex_direction: FlexDirection::Column,
        size: LayoutSize {
            width: percent(1.0),
            height: percent(1.0),
        },
        ..Default::default()
    }
}
pub(super) fn absolute(x: f32, y: f32, w: f32, h: f32) -> Style {
    Style {
        position: Position::Absolute,
        inset: LayoutRect {
            left: length(x),
            top: length(y),
            right: auto(),
            bottom: auto(),
        },
        size: LayoutSize {
            width: length(w),
            height: length(h),
        },
        ..Default::default()
    }
}
pub(super) fn theme() -> Theme {
    Theme::for_appearance(Appearance::Dark)
}
pub(super) fn state_tone(state: NodeState) -> Tone {
    match state {
        NodeState::Succeeded => Tone::Success,
        NodeState::Waiting | NodeState::Paused => Tone::Warning,
        NodeState::Failed | NodeState::Uncertain => Tone::Critical,
        NodeState::Running | NodeState::Pending | NodeState::Canceled => Tone::Neutral,
    }
}
pub(super) fn state_is_quiet(state: NodeState) -> bool {
    matches!(
        state,
        NodeState::Succeeded | NodeState::Pending | NodeState::Canceled
    )
}
pub(super) fn tone_color(theme: &Theme, tone: Tone) -> Option<Color> {
    match tone {
        Tone::Warning => Some(theme.warning),
        Tone::Critical => Some(theme.critical),
        Tone::Success | Tone::Neutral | Tone::Accent => None,
    }
}
pub(super) fn state_symbol(state: NodeState) -> &'static str {
    match state {
        NodeState::Succeeded => "✓",
        NodeState::Running => "●",
        NodeState::Waiting => "◇",
        NodeState::Failed => "!",
        NodeState::Uncertain => "?",
        NodeState::Paused => "Ⅱ",
        NodeState::Canceled => "×",
        NodeState::Pending => "○",
    }
}
