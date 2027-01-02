use super::super::*;

impl App {
    pub(in crate::app) fn request_window_redraw(&self, window_id: WindowId) {
        if let Some(state) = self.windows.get(&window_id) {
            state.window.request_redraw();
        }
    }

    pub(in crate::app) fn window_titlebar_inset_px(&self, window_id: WindowId) -> u32 {
        self.window_chrome_top_px(window_id) + self.tab_bar_height_px(window_id)
    }

    /// The OS titlebar chrome over the top of `window_id`'s content, which
    /// the in-window tab bar sits below.
    pub(in crate::app) fn window_chrome_top_px(&self, window_id: WindowId) -> u32 {
        let Some(state) = self.windows.get(&window_id) else {
            return 0;
        };
        crate::macos_window::top_chrome_inset_px(&state.window).unwrap_or_else(|| {
            titlebar_top_inset_px(
                self.config.macos_titlebar_style,
                state.window.scale_factor(),
            )
        })
    }

    /// Physical left/right/bottom margin around the pane area — non-zero only
    /// under the `transparent` titlebar style (see [`content_margin_px`]).
    pub(in crate::app) fn window_content_margin_px(&self, window_id: WindowId) -> u32 {
        let scale = self
            .windows
            .get(&window_id)
            .map_or(1.0, |state| state.window.scale_factor());
        content_margin_px(self.config.macos_titlebar_style, scale)
    }

    /// The pane-area bounds for `window_id`: the full window minus the
    /// sidebar band and the transparent-titlebar chrome insets. The single
    /// source of truth shared by layout, zoom, and divider hit-testing so
    /// they can never disagree.
    pub(in crate::app) fn window_pane_bounds(&self, window_id: WindowId) -> PaneRectApp {
        let Some(state) = self.windows.get(&window_id) else {
            return PaneRectApp::new(0, 0, 0, 0);
        };
        content_inset_bounds(
            sidebar_inset_bounds(
                self.quick_terminal_overlay_panel_rect(window_id)
                    .unwrap_or_else(|| pane_bounds_for_size(state.window.inner_size())),
                self.window_sidebar_inset_px(window_id),
            ),
            self.window_titlebar_inset_px(window_id),
            self.window_content_margin_px(window_id),
        )
    }

    /// The split zoom transition's frame for `window_id` at `now`, or `None`
    /// when no tween is in flight. The tile and the bounds are re-read here,
    /// so a window resize mid-tween stays correct.
    pub(in crate::app) fn split_zoom_frame(
        &self,
        window_id: WindowId,
        now: Instant,
    ) -> Option<split_tree::ZoomFrame> {
        let state = self.windows.get(&window_id)?;
        let anim = state.live_split_zoom_anim()?;
        let bounds = self.window_pane_bounds(window_id);
        let (_, tile) = split_tree::compute_layout(&state.split_tree, bounds)
            .into_iter()
            .find(|(pane, _)| *pane == anim.pane())?;
        let mut frame = split_tree::zoom_frame(&anim, tile, bounds, now);
        if state
            .surfaces
            .get(&anim.pane())
            .is_some_and(|surface| surface.orchestration_chrome.is_some())
            && let Some(gpu) = self.gpu.as_ref()
        {
            let metrics = gpu.fonts.get(self.window_font_px(window_id)).metrics();
            frame.content =
                orchestration_chrome::split_rect(frame.content, metrics, self.padding).1;
        }
        Some(frame)
    }

    /// The padding a pane at `rect` draws its grid with: the explicit
    /// padding balanced under `window-padding-balance`, as the renderer
    /// places it. Sizing the grid keeps the explicit padding; the cell count
    /// comes out the same either way.
    pub(in crate::app) fn pane_grid_padding(
        &self,
        rect: PaneRectApp,
        metrics: noa_font::Metrics,
    ) -> GridPadding {
        self.padding.balanced(
            rect.w as f32,
            rect.h as f32,
            noa_core::CellSize {
                w: metrics.cell_w,
                h: metrics.cell_h,
            },
            self.config.window_padding_balance,
        )
    }

    pub(in crate::app) fn relayout_and_resize_window(&mut self, window_id: WindowId) {
        // Window/sidebar/font/fullscreen/split reflows all converge here.
        // Copy coordinates are not remapped across resize (FR-11).
        self.end_copy_mode_for_window(window_id);
        if let Some(state) = self.windows.get_mut(&window_id) {
            let surfaces = &state.surfaces;
            let is_here = |pane| surfaces.contains_key(&pane);
            if state.operating_side.keep_live(is_here) {
                state.window.request_redraw();
                self.publish_operators();
            }
        }
        #[cfg(target_os = "macos")]
        let has_visible_background_image = self.background_image.has_visible_image();
        #[cfg(target_os = "macos")]
        if let Some(state) = self.windows.get(&window_id)
            && let Some(gpu) = self.gpu.as_ref()
        {
            crate::macos_window::set_window_background_color(
                &state.window,
                gpu.theme.default_bg,
                self.shown_background_opacity(),
            );
            if needs_macos_titlebar_backdrop(
                self.config.macos_titlebar_style,
                self.shown_background_opacity(),
                has_visible_background_image,
                self.config.glassmorphism.is_on(),
            ) {
                crate::macos_window::install_titlebar_backdrop(
                    &state.window,
                    gpu.theme.default_bg,
                    self.config.glassmorphism.is_on(),
                );
            }
        }
        // AppKit re-derives a tab button's label from its window's `.title`
        // on every tab-group layout pass (macos_window.rs:69), and the direct
        // AppKit calls above (background color, titlebar backdrop) can
        // retrigger one — so a relayout here can silently regress *another*
        // window's already-correct tab title back to a stale cached value.
        // Push the debounce deadline back rather than re-asserting every
        // window's `NSWindowTab.title` inline: this function runs once per
        // `Resized` event during a divider drag, and even a per-iteration
        // flush (round 1 of this fix) is O(events × windows) across a drag
        // with many tabs (reviewer P2 round 2). `tick_native_tab_titles`
        // (pumped in `about_to_wait`) fires the single all-window pass only
        // once the drag has gone quiet for `NATIVE_TAB_TITLE_FLUSH_DEBOUNCE`.
        #[cfg(target_os = "macos")]
        {
            self.native_tab_title_flush_deadline =
                Some(Instant::now() + NATIVE_TAB_TITLE_FLUSH_DEBOUNCE);
        }

        let font_px = self.window_font_px(window_id);
        let Some(metrics) = self
            .gpu
            .as_ref()
            .map(|gpu| gpu.fonts.get(font_px).metrics())
        else {
            return;
        };
        let padding = self.padding;
        // The pane area is the window minus the sidebar band and the
        // transparent-titlebar chrome (Omen P1: `pane_bounds_for_size` itself
        // is untouched — the insets live in `window_pane_bounds`).
        let bounds = self.window_pane_bounds(window_id);
        self.sync_quick_terminal_overlay(window_id);
        let Some(state) = self.windows.get(&window_id) else {
            return;
        };
        // `grid_zoomed`, not the logical zoom: a pane shrinking back from
        // zoom keeps its full-size grid until `tick_split_zoom_anims` ends
        // the tween, so its pty sees exactly one resize (split-zoom AC3).
        let mut targets = zoom_resize_targets(&state.split_tree, state.grid_zoomed(), bounds)
            .into_iter()
            .map(|(pane_id, rect)| {
                let rect = if state
                    .surfaces
                    .get(&pane_id)
                    .is_some_and(|surface| surface.orchestration_chrome.is_some())
                {
                    orchestration_chrome::split_rect(rect, metrics, padding).1
                } else {
                    rect
                };
                (
                    pane_id,
                    rect,
                    grid_size_for_pane_rect(rect, metrics, padding),
                )
            })
            .collect::<Vec<_>>();

        let Some(state) = self.windows.get_mut(&window_id) else {
            return;
        };
        // Live half runs every relayout: pane rects + pixel metrics track the
        // window size frame-by-frame (no letterboxing during a drag).
        apply_pane_layout_live(state, &targets, metrics, padding);
        // Floats resolve against the split panes' fresh rects, then join the
        // same live/throttled halves (floating-panes REQ-007).
        state.sync_return_pane();
        let float_targets =
            crate::app::floating::float_layout_targets(state, bounds, metrics, padding);
        state
            .floats
            .set_laid_out(float_targets.iter().map(|(pane_id, _, _)| *pane_id));
        apply_pane_layout_live(state, &float_targets, metrics, padding);
        targets.extend(float_targets);
        // Throttled half: the scrollback-walking grid reflow + pty winsize.
        // Item 1 — during a continuous resize this coalesces to at most one
        // apply per interval instead of firing on every cell-width boundary
        // (which blocks the main thread AND the io thread on deep scrollback).
        // The leading edge (first resize, or first after a quiet gap) applies
        // immediately for live Ghostty-style feedback; trailing applies (and
        // the final authoritative size) land via `App::tick_resize_throttle`.
        let grid_targets: Vec<(PaneId, GridSize)> = targets
            .iter()
            .map(|(pane_id, _, grid_size)| (*pane_id, *grid_size))
            .collect();
        if let Some(to_apply) = state.resize_throttle.submit(grid_targets, Instant::now()) {
            apply_pane_grid_resize(&mut state.operating_side, &mut state.surfaces, &to_apply);
        }

        // Resize overlay (Ghostty `resize-overlay`): surface the focused
        // pane's new `cols × rows` as a transient toast when the grid
        // actually changed. Under `after-first` the window's initial layout
        // (no previous grid) stays silent.
        if state.operating_side.operator().is_none()
            && let Some(grid) = targets
                .iter()
                .find(|(pane_id, _, _)| *pane_id == state.focused_pane)
                .map(|(_, _, grid)| (grid.cols, grid.rows))
        {
            let now = (state.focused_pane, grid);
            let (changed, first) =
                crate::app::floating::resize_overlay_change(state.last_grid, now);
            state.last_grid = Some(now);
            let show = match self.config.resize_overlay {
                noa_config::ResizeOverlay::Never => false,
                noa_config::ResizeOverlay::Always => changed || first,
                noa_config::ResizeOverlay::AfterFirst => changed,
            };
            if show {
                state.resize_overlay = Some(Toast {
                    text: format!("{} × {}", grid.0, grid.1),
                    until: Instant::now() + RESIZE_OVERLAY_DURATION,
                    kind: ToastKind::Resize,
                });
                state.window.request_redraw();
            }
        }
        self.sync_float_focus(window_id);
    }
}
