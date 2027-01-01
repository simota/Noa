//! Pure split-pane tree and layout math.
//!
//! This module intentionally stays independent of `winit`, `wgpu`, terminals,
//! and ptys so split behavior can be unit-tested without constructing a
//! window or GPU context.

mod close;
mod commands;
mod focus;
mod hit_test;
mod layout;
mod ops;
mod reposition;
mod resize;
#[cfg(test)]
mod tests;
mod types;
mod zoom;
mod zoom_anim;

pub use close::{CloseOutcome, close_pane};
pub use commands::{ImeOp, focus_switch_plan, resolve_pane_command_target};
pub use focus::{focus_in_direction, focus_in_direction_in_layout};
pub use hit_test::{HitTarget, hit_test};
pub use layout::compute_layout;
pub use ops::{
    can_add_pane_in_direction, contains_pane, equalize, split_pane, split_pane_in_direction,
};
pub use reposition::{MoveError, RemoveOutcome, extract_pane, move_pane, swap_pane};
pub use resize::{
    ChildSide, SplitRatio, SplitResizeDrag, resize_split, resize_split_to_drag_point,
    same_splits_at_any_ratio, set_split_ratio, split_resize_drag_target_at_point,
    stepped_split_ratio,
};
pub use types::{
    DIVIDER_HIT_ZONE_PX, DIVIDER_WIDTH_PX, Direction, MAX_PANES_PER_AXIS, MAX_PANES_PER_TAB,
    MIN_PANE_SIZE_PX, PaneId, Point, Rect, SPLIT_RESIZE_STEP_PX, SplitOrientation, SplitTree,
};
pub use zoom::{
    ZoomCloseOutcome, ZoomDecision, ZoomMoveOutcome, ZoomSwapOutcome, close_pane_with_zoom,
    move_pane_with_zoom, swap_pane_with_zoom, zoom_decision, zoom_resize_targets, zoom_toggle,
};
pub use zoom_anim::{
    SplitZoomAnim, ZoomFrame, draw_zoomed, grid_zoomed, lerp_rect, live_split_zoom_anim,
    next_split_zoom_anim, pane_mapping_rect, transition_hit_layout, zoom_frame,
};
