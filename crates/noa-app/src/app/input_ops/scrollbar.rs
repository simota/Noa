//! Pointer handling for pane scrollbars: hovering a pane's right edge shows
//! its scrollbar, and the left button drags the thumb or jumps to a point on
//! the track.

use super::super::scrollbar::{self, ScrollState};
use super::super::*;

impl App {
    fn scrollbar_enabled(&self) -> bool {
        self.config.scrollbar == noa_config::Scrollbar::System
    }

    fn pane_scroll_state(&self, window_id: WindowId, pane_id: PaneId) -> Option<ScrollState> {
        let surface = self.windows.get(&window_id)?.surfaces.get(&pane_id)?;
        let terminal = surface.terminal.lock();
        Some(ScrollState {
            offset: terminal.viewport_offset(),
            scrollback: terminal.scrollback_len(),
            viewport_rows: terminal.active().rows,
        })
    }

    /// The floats drawn over `pane_id`, which hide its scrollbar where they
    /// meet its strip.
    pub(in crate::app) fn scrollbar_covers(
        &self,
        window_id: WindowId,
        pane_id: PaneId,
    ) -> Vec<PaneRectApp> {
        scrollbar::covers_above(&self.float_outer_rects(window_id), pane_id)
    }

    /// Record which pane's scrollbar `point` is on (`pane` is the pane under
    /// the pointer), redrawing when that changes.
    pub(in crate::app) fn sync_scrollbar_hover(
        &mut self,
        window_id: WindowId,
        pane: Option<PaneId>,
        point: Option<split_tree::Point>,
    ) {
        let enabled = self.scrollbar_enabled();
        let hovered = match (pane, point) {
            (Some(pane), Some(point)) if enabled => {
                self.windows.get(&window_id).and_then(|state| {
                    let rect = state.surfaces.get(&pane)?.rect;
                    let scale = state.window.scale_factor() as f32;
                    (state.live_split_zoom_anim().is_none()
                        && scrollbar::takes_pointer(
                            rect,
                            scale,
                            point,
                            &self.scrollbar_covers(window_id, pane),
                        ))
                    .then_some(pane)
                })
            }
            _ => None,
        };
        let Some(state) = self.windows.get_mut(&window_id) else {
            return;
        };
        if state.scrollbar.hover != hovered {
            state.scrollbar.hover = hovered;
            state.window.request_redraw();
        }
    }

    /// A left press on the hovered pane's scrollbar takes the thumb.
    pub(in crate::app) fn start_scrollbar_drag(&mut self, window_id: WindowId) -> bool {
        if !self.scrollbar_enabled() {
            return false;
        }
        let Some((pane, point, scale, rect)) = self.windows.get(&window_id).and_then(|state| {
            let pane = state.scrollbar.hover?;
            Some((
                pane,
                state.last_mouse_point?,
                state.window.scale_factor() as f32,
                state.surfaces.get(&pane)?.rect,
            ))
        }) else {
            return false;
        };
        let Some(scroll) = self.pane_scroll_state(window_id, pane) else {
            return false;
        };
        let covers = self.scrollbar_covers(window_id, pane);
        let Some((drag, jump)) = scrollbar::press(pane, rect, scroll, scale, point, &covers) else {
            return false;
        };
        self.focused = Some(window_id);
        self.focus_pane(window_id, pane);
        if let Some(state) = self.windows.get_mut(&window_id) {
            state.scrollbar.drag = Some(drag);
            state.window.request_redraw();
        }
        if let Some(target) = jump {
            self.scroll_pane_viewport_to(window_id, pane, |_| target);
        }
        true
    }

    /// Pointer motion to `position` while a thumb is held scrolls its pane.
    pub(in crate::app) fn drag_active_scrollbar(
        &mut self,
        window_id: WindowId,
        position: PhysicalPosition<f64>,
    ) -> bool {
        let Some((drag, rect, scale)) = self.windows.get(&window_id).and_then(|state| {
            let drag = state.scrollbar.drag?;
            Some((
                drag,
                state.surfaces.get(&drag.pane).map(|surface| surface.rect),
                state.window.scale_factor() as f32,
            ))
        }) else {
            return false;
        };
        if let (Some(rect), Some(pointer_y)) = (rect, scrollbar::drag_pointer_y(position)) {
            self.scroll_pane_viewport_to(window_id, drag.pane, |scroll| {
                drag.offset_at(rect, scroll, scale, pointer_y)
            });
        }
        true
    }

    /// End a drag; `true` if one was under way. The hover it held is dropped
    /// with it, for the next pointer motion to find again.
    pub(in crate::app) fn finish_scrollbar_drag(&mut self, window_id: WindowId) -> bool {
        let Some(state) = self.windows.get_mut(&window_id) else {
            return false;
        };
        let finished = state.scrollbar.end_drag();
        if finished {
            state.window.request_redraw();
        }
        finished
    }

    /// Forget every window's scrollbar hover and drag.
    pub(in crate::app) fn clear_scrollbar_pointers(&mut self) {
        for state in self.windows.values_mut() {
            if state.scrollbar.clear() {
                state.window.request_redraw();
            }
        }
    }

    fn scroll_pane_viewport_to(
        &mut self,
        window_id: WindowId,
        pane_id: PaneId,
        target: impl FnOnce(ScrollState) -> usize,
    ) {
        self.scroll_pane_viewport(window_id, pane_id, |terminal| {
            let scroll = ScrollState {
                offset: terminal.viewport_offset(),
                scrollback: terminal.scrollback_len(),
                viewport_rows: terminal.active().rows,
            };
            let target = target(scroll);
            match target.cmp(&scroll.offset) {
                std::cmp::Ordering::Greater => terminal.scroll_viewport_up(target - scroll.offset),
                std::cmp::Ordering::Less => terminal.scroll_viewport_down(scroll.offset - target),
                std::cmp::Ordering::Equal => {}
            }
            Arc::new(FrameSnapshot::peek(terminal))
        });
    }
}
