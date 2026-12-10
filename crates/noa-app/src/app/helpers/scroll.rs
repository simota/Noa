//! Viewport-scroll and terminal-action application helpers.

use super::*;

/// Apply `action` to `terminal`. Returns whether the caller must write a
/// form feed (`0x0C`) to the pty afterward — only `Clear` at a shell prompt
/// asks for this (see [`Terminal::clear_screen_and_scrollback`]).
pub(crate) fn apply_terminal_action(
    terminal: &mut Terminal,
    action: TerminalAction,
    is_remote_replica: bool,
) -> bool {
    // `Clear` rewrites cursor/grid state, so applying it only to a remote
    // replica makes the next raw bytes diverge from the authoritative server
    // terminal. The other actions are local view/selection operations and do
    // not change how future VT bytes are interpreted.
    if is_remote_replica && action == TerminalAction::Clear {
        return false;
    }
    match action {
        TerminalAction::Clear => return terminal.clear_screen_and_scrollback(),
        TerminalAction::ClearScrollback => terminal.clear_scrollback(),
        TerminalAction::SelectAll => terminal.select_all(),
    }
    false
}

pub(crate) fn apply_viewport_scroll(
    terminal: &mut Terminal,
    grid_size: GridSize,
    scroll: ViewportScroll,
) {
    let page_rows = usize::from(grid_size.rows.saturating_sub(1).max(1));
    match scroll {
        ViewportScroll::LineUp => terminal.scroll_viewport_up(1),
        ViewportScroll::LineDown => terminal.scroll_viewport_down(1),
        ViewportScroll::PageUp => terminal.scroll_viewport_up(page_rows),
        ViewportScroll::PageDown => terminal.scroll_viewport_down(page_rows),
        ViewportScroll::Top => terminal.scroll_viewport_to_top(),
        ViewportScroll::Bottom => terminal.scroll_viewport_to_bottom(),
        ViewportScroll::PrevPrompt => {
            terminal.scroll_to_prompt(PromptJump::Prev);
        }
        ViewportScroll::NextPrompt => {
            terminal.scroll_to_prompt(PromptJump::Next);
        }
    }
}

pub(crate) fn apply_viewport_scroll_and_snapshot(
    terminal: &mut Terminal,
    grid_size: GridSize,
    scroll: ViewportScroll,
) -> Arc<FrameSnapshot> {
    apply_viewport_scroll(terminal, grid_size, scroll);
    Arc::new(FrameSnapshot::peek(terminal))
}

/// `delta` scaled by `mouse-scroll-multiplier`: a pixel delta comes from a
/// precision device (trackpad), a line delta from a discrete one (wheel), as
/// in Ghostty's `scrollCallback`.
pub(crate) fn scale_wheel_delta(
    delta: MouseScrollDelta,
    multiplier: noa_config::MouseScrollMultiplier,
) -> MouseScrollDelta {
    match delta {
        MouseScrollDelta::LineDelta(x, y) => {
            MouseScrollDelta::LineDelta(x, (f64::from(y) * multiplier.discrete) as f32)
        }
        MouseScrollDelta::PixelDelta(position) => MouseScrollDelta::PixelDelta(
            PhysicalPosition::new(position.x, position.y * multiplier.precision),
        ),
    }
}

/// Turn a wheel event into whole rows, carrying the fraction of a row in
/// `pending` (per pane) to the next event, as Ghostty does: a trackpad's
/// small pixel deltas add up to a row instead of each scrolling (or
/// reporting) one, and a fractional line delta does the same.
pub(crate) fn mouse_wheel_viewport_scroll(
    delta: MouseScrollDelta,
    cell_height: f32,
    pending: &mut f32,
) -> Option<MouseWheelViewportScroll> {
    let rows = match delta {
        MouseScrollDelta::LineDelta(_, y) => y,
        MouseScrollDelta::PixelDelta(position) => position.y as f32 / cell_height.max(f32::EPSILON),
    };
    if !rows.is_finite() || rows == 0.0 {
        return None;
    }
    // A turn the other way starts over rather than first paying back the
    // fraction left from this one.
    if pending.signum() != rows.signum() {
        *pending = 0.0;
    }
    let total = *pending + rows;
    let whole = total.trunc();
    *pending = total - whole;
    // A runaway delta (a broken device or synthetic event) must not ask for
    // billions of reports or rows; no screen needs more than this at once.
    const MAX_ROWS_PER_EVENT: f32 = 10_000.0;
    let count = whole.abs().min(MAX_ROWS_PER_EVENT) as usize;
    match count {
        0 => None,
        _ if whole > 0.0 => Some(MouseWheelViewportScroll::Up(count)),
        _ => Some(MouseWheelViewportScroll::Down(count)),
    }
}

pub(crate) fn mouse_wheel_should_send_cursor_keys(
    tracking: MouseTracking,
    active_is_alt: bool,
    alternate_scroll_mode: bool,
) -> bool {
    if tracking != MouseTracking::Off || !alternate_scroll_mode {
        return false;
    }
    active_is_alt
}

pub(crate) fn apply_mouse_wheel_viewport_scroll(
    terminal: &mut Terminal,
    scroll: MouseWheelViewportScroll,
) {
    match scroll {
        MouseWheelViewportScroll::Up(rows) => terminal.scroll_viewport_up(rows),
        MouseWheelViewportScroll::Down(rows) => terminal.scroll_viewport_down(rows),
    }
}

pub(crate) fn apply_mouse_wheel_viewport_scroll_and_snapshot(
    terminal: &mut Terminal,
    scroll: MouseWheelViewportScroll,
) -> Arc<FrameSnapshot> {
    apply_mouse_wheel_viewport_scroll(terminal, scroll);
    Arc::new(FrameSnapshot::peek(terminal))
}
