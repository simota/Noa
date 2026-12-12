use noa_gpui_core::style::{
    FlexDirection, Position, Rect as LayoutRect, Size as LayoutSize, auto, length, percent,
};
use noa_gpui_core::widgets::Tone;

use crate::chrome::look::Look;
use noa_gpui_core::{Appearance, Style, Theme};
use workflow::model::NodeState;

pub(super) const MIN_CONNECTION_TARGET: f32 = 32.0;
/// A text field's width is the most it takes; this lets it fill its column.
pub(super) const FILL_WIDTH: f32 = 4096.0;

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
/// A scrolling pane's column: as wide as its pane, so text wraps and fields
/// fill it instead of widening the pane.
pub(super) fn pane(padding: f32, gap: f32) -> Style {
    let padding = length(crate::appearance::space(padding));
    let gap = length(crate::appearance::space(gap));
    Style {
        flex_direction: FlexDirection::Column,
        size: LayoutSize {
            width: percent(1.0),
            height: auto(),
        },
        padding: LayoutRect {
            left: padding,
            right: padding,
            top: padding,
            bottom: padding,
        },
        gap: LayoutSize {
            width: gap,
            height: gap,
        },
        ..Default::default()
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
pub(super) fn state_look(state: NodeState) -> Look {
    match state {
        NodeState::Succeeded => Look::new(Tone::Success, "✓ 完了"),
        NodeState::Running => Look::new(Tone::Neutral, "● 実行中"),
        NodeState::Waiting => Look::new(Tone::Warning, "◇ 判断待ち"),
        NodeState::Failed => Look::new(Tone::Critical, "! 問題あり"),
        NodeState::Uncertain => Look::new(Tone::Critical, "? 結果確認中"),
        NodeState::Paused => Look::new(Tone::Warning, "Ⅱ 一時停止"),
        NodeState::Canceled => Look::new(Tone::Neutral, "× 中断"),
        NodeState::Pending => Look::new(Tone::Neutral, "○ 未開始"),
    }
}
