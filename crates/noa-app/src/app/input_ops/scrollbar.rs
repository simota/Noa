//! Pointer handling for pane scrollbars: hovering a pane's right edge shows
//! its scrollbar, and the left button drags the thumb or jumps to a point on
//! the track.

use super::super::scrollbar::{self, Hit, ScrollState};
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

    /// Record which pane's scrollbar strip `point` is over (`pane` is the
    /// pane under the pointer), redrawing when that changes.
    pub(in crate::app) fn sync_scrollbar_hover(
        &mut self,
        window_id: WindowId,
        pane: Option<PaneId>,
        point: Option<split_tree::Point>,
    ) {
        let enabled = self.scrollbar_enabled();
        let Some(state) = self.windows.get_mut(&window_id) else {
            return;
        };
        let scale = state.window.scale_factor() as f32;
        let hovered = pane.filter(|pane| {
            enabled
                && state.live_split_zoom_anim().is_none()
                && point.is_some_and(|point| {
                    state.surfaces.get(pane).is_some_and(|surface| {
                        scrollbar::strip(surface.rect, scale).contains(point)
                    })
                })
        });
        if state.scrollbar_hover != hovered {
            state.scrollbar_hover = hovered;
            state.window.request_redraw();
        }
    }

    /// A left press on the hovered pane's scrollbar takes the thumb: on the
    /// thumb where it was grabbed, on the track centred under the pointer
    /// (which scrolls there at once).
    pub(in crate::app) fn start_scrollbar_drag(&mut self, window_id: WindowId) -> bool {
        if !self.scrollbar_enabled() {
            return false;
        }
        let Some((pane, point, scale)) = self.windows.get(&window_id).and_then(|state| {
            Some((
                state.scrollbar_hover?,
                state.last_mouse_point?,
                state.window.scale_factor() as f32,
            ))
        }) else {
            return false;
        };
        let Some(rect) = self
            .windows
            .get(&window_id)
            .and_then(|state| state.surfaces.get(&pane))
            .map(|surface| surface.rect)
        else {
            return false;
        };
        let Some(scroll) = self.pane_scroll_state(window_id, pane) else {
            return false;
        };
        let grab = match scrollbar::hit(rect, scroll, scale, point) {
            None => return false,
            Some(Hit::Thumb { grab }) => grab,
            Some(Hit::Track) => scrollbar::centred_grab(rect, scroll, scale),
        };
        self.focused = Some(window_id);
        self.focus_pane(window_id, pane);
        if let Some(state) = self.windows.get_mut(&window_id) {
            state.scrollbar_drag = Some(ScrollbarDrag { pane, grab });
            state.window.request_redraw();
        }
        self.scroll_to_scrollbar_pointer(window_id, pane, point.y, grab);
        true
    }

    /// Pointer motion while a thumb is held scrolls its pane.
    pub(in crate::app) fn drag_active_scrollbar(
        &mut self,
        window_id: WindowId,
        point: split_tree::Point,
    ) -> bool {
        let Some(drag) = self
            .windows
            .get(&window_id)
            .and_then(|state| state.scrollbar_drag)
        else {
            return false;
        };
        self.scroll_to_scrollbar_pointer(window_id, drag.pane, point.y, drag.grab);
        true
    }

    pub(in crate::app) fn finish_scrollbar_drag(&mut self, window_id: WindowId) -> bool {
        let Some(state) = self.windows.get_mut(&window_id) else {
            return false;
        };
        let finished = state.scrollbar_drag.take().is_some();
        if finished {
            state.window.request_redraw();
        }
        finished
    }

    fn scroll_to_scrollbar_pointer(
        &mut self,
        window_id: WindowId,
        pane_id: PaneId,
        pointer_y: u32,
        grab: u32,
    ) {
        let Some((rect, scale)) = self.windows.get(&window_id).and_then(|state| {
            Some((
                state.surfaces.get(&pane_id)?.rect,
                state.window.scale_factor() as f32,
            ))
        }) else {
            return;
        };
        self.scroll_pane_viewport(window_id, pane_id, |terminal| {
            let scroll = ScrollState {
                offset: terminal.viewport_offset(),
                scrollback: terminal.scrollback_len(),
                viewport_rows: terminal.active().rows,
            };
            let target = scrollbar::offset_for_pointer(rect, scroll, scale, pointer_y, grab);
            match target.cmp(&scroll.offset) {
                std::cmp::Ordering::Greater => terminal.scroll_viewport_up(target - scroll.offset),
                std::cmp::Ordering::Less => terminal.scroll_viewport_down(scroll.offset - target),
                std::cmp::Ordering::Equal => {}
            }
            Arc::new(FrameSnapshot::peek(terminal))
        });
    }
}
