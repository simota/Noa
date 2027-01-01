use super::super::*;

/// How long a hover-path probe answer stays authoritative before a
/// background revalidation is kicked off (files appear and vanish under a
/// live shell).
pub(in crate::app) const PATH_PROBE_TTL: std::time::Duration = std::time::Duration::from_secs(3);
/// Probe-cache size cap; completed entries are dropped wholesale when full
/// (hover churn is tiny — this only guards unbounded growth over a long
/// session), while in-flight entries always survive.
pub(in crate::app) const PATH_PROBE_CACHE_CAP: usize = 1024;
/// Global cap on concurrently outstanding probe workers. A wedged network
/// volume holds its slot until the stat returns; once every slot is
/// occupied, new probes are deferred (retried by later hover events) rather
/// than spawning threads without bound.
const PATH_PROBE_MAX_IN_FLIGHT: usize = 16;

impl App {
    /// OSC 133 `click_events`: a plain left click (pressed in this pane, no
    /// drag, no selection left behind) at the shell's prompt is sent to the shell as an SGR
    /// left press so it can move its cursor there (`cursor-click-to-move`).
    pub(in crate::app) fn send_prompt_click(&mut self, window_id: WindowId, pane_id: PaneId) {
        if !self.config.cursor_click_to_move {
            return;
        }
        let Some(surface) = self
            .windows
            .get(&window_id)
            .and_then(|state| state.surfaces.get(&pane_id))
        else {
            return;
        };
        let Some(cell) = surface.last_mouse_cell else {
            return;
        };
        let report = {
            let terminal = surface.terminal.lock();
            if terminal.active().selection.is_some() {
                return;
            }
            terminal.prompt_click_report(cell)
        };
        if let Some(report) = report {
            self.mark_pane_user_input(window_id, pane_id);
            self.write_pane_pty_bytes(window_id, pane_id, report.into_bytes());
        }
    }

    pub(in crate::app) fn apply_selection_gesture(
        &mut self,
        window_id: WindowId,
        pane_id: PaneId,
        gesture: SelectionGesture,
    ) {
        if gesture == SelectionGesture::None {
            return;
        }

        if let Some(surface) = self
            .windows
            .get_mut(&window_id)
            .and_then(|state| state.surfaces.get_mut(&pane_id))
        {
            let mut terminal = surface.terminal.lock();
            match gesture {
                SelectionGesture::None => {}
                SelectionGesture::Clear { anchor } => {
                    terminal.clear_selection();
                    // Pin the drag anchor to content at press time; extending
                    // against this storage coordinate keeps the selection on
                    // the same text even if output scrolls mid-drag.
                    surface.selection_anchor = Some((
                        terminal.viewport_point_to_selection_point(anchor),
                        terminal.selection_rows_evicted(),
                    ));
                }
                SelectionGesture::Extend { anchor, focus } => {
                    let anchor = match surface.selection_anchor {
                        Some((point, evicted_then)) => {
                            // Rows evicted since capture shifted every storage
                            // coordinate up; re-align (a fully evicted anchor
                            // clamps to the oldest retained row).
                            let shift = terminal.selection_rows_evicted() - evicted_then;
                            if shift > point.y {
                                noa_grid::SelectionPoint::new(0, 0)
                            } else {
                                noa_grid::SelectionPoint::new(point.x, point.y - shift)
                            }
                        }
                        // No pinned anchor (e.g. tracking-mode handoff):
                        // fall back to the gesture's viewport anchor.
                        None => terminal.viewport_point_to_selection_point(anchor),
                    };
                    let focus = terminal.viewport_point_to_selection_point(focus);
                    terminal.set_selection(anchor, focus);
                }
                SelectionGesture::SelectWord(point) => {
                    surface.selection_anchor = None;
                    terminal.select_word_at_viewport_point(point)
                }
                SelectionGesture::SelectLine(point) => {
                    surface.selection_anchor = None;
                    terminal.select_line_at_viewport_point(point)
                }
            }
        }

        if let Some(state) = self.windows.get(&window_id) {
            state.window.request_redraw();
        }
    }

    pub(in crate::app) fn start_split_drag_at_last_mouse_point(
        &mut self,
        window_id: WindowId,
    ) -> bool {
        // A scripted press targets its terminal, never a divider.
        if self.script_mouse_pane.is_some() {
            return false;
        }
        let Some(target) = self.split_drag_target_at_last_mouse_point(window_id) else {
            return false;
        };
        let Some(state) = self.windows.get_mut(&window_id) else {
            return false;
        };
        self.focused = Some(window_id);
        state.last_mouse_pane = None;
        state.active_split_drag = Some(target);
        true
    }

    pub(in crate::app) fn split_drag_target_at_last_mouse_point(
        &self,
        window_id: WindowId,
    ) -> Option<SplitResizeDrag> {
        let state = self.windows.get(&window_id)?;
        // No divider is drawn while zoomed or during a zoom transition.
        if state.zoomed.is_some() || state.live_split_zoom_anim().is_some() {
            return None;
        }
        let point = state.last_mouse_point?;
        // Same bounds as `relayout_and_resize_window`, so divider hit-testing
        // lines up with where the panes were actually laid out.
        let bounds = self.window_pane_bounds(window_id);
        split_resize_drag_target_at_point(&state.split_tree, bounds, point)
    }

    pub(in crate::app) fn drag_active_split(
        &mut self,
        window_id: WindowId,
        point: split_tree::Point,
    ) -> bool {
        let window = {
            let Some(state) = self.windows.get_mut(&window_id) else {
                return false;
            };
            let Some(target) = state.active_split_drag.clone() else {
                return false;
            };
            if state.mirror.is_some() {
                state.window.request_redraw();
                if let Some(ratio) = target.ratio_at(point) {
                    self.want_ratio_on_host(window_id, ratio);
                }
                return true;
            }
            resize_split_to_drag_point(&mut state.split_tree, &target, point);
            state.window.clone()
        };
        self.relayout_and_resize_window(window_id);
        self.update_focused_ime_cursor_area(window_id);
        window.request_redraw();
        true
    }

    pub(in crate::app) fn finish_active_split_drag(&mut self, window_id: WindowId) -> bool {
        let Some(state) = self.windows.get_mut(&window_id) else {
            return false;
        };
        let was_dragged = state.active_split_drag.take().is_some();
        if was_dragged && state.mirror.is_some() {
            state.window.request_redraw();
        }
        was_dragged
    }

    pub(in crate::app) fn pane_cell_at_position(
        &self,
        window_id: WindowId,
        position: PhysicalPosition<f64>,
        metrics: noa_font::Metrics,
    ) -> Option<(PaneId, Point)> {
        let state = self.windows.get(&window_id)?;
        let point = split_point_from_physical_position(position)?;
        // A float shields what is under it: its terminal takes the event, its
        // chrome swallows it (floating-panes REQ-011).
        if let Some(hit) = self.float_hit_at(window_id, point) {
            if hit.part != crate::floating::FloatHitPart::Content {
                return None;
            }
            let cell = self.pane_cell_in(window_id, hit.id, position, metrics)?;
            return Some((hit.id, cell));
        }
        let layout = visible_pane_ids(&state.split_tree, state.draw_zoomed())
            .into_iter()
            .filter_map(|pane_id| {
                state
                    .surfaces
                    .get(&pane_id)
                    .map(|surface| (pane_id, surface.rect))
            })
            .collect::<Vec<_>>();
        // During a zoom transition the pane is hit where it is visible (its
        // clip, ahead of the siblings drawn under it).
        let layout = match self.split_zoom_frame(window_id, Instant::now()) {
            Some(frame) => split_tree::transition_hit_layout(&layout, &frame),
            None => layout,
        };
        let pane_id = match hit_test(&layout, point) {
            Some(HitTarget::Pane(pane_id)) => pane_id,
            Some(HitTarget::Divider) | None => return None,
        };
        let cell = self.pane_cell_in(window_id, pane_id, position, metrics)?;
        Some((pane_id, cell))
    }

    /// The grid cell of `pane_id` under a window-relative `position`, with no
    /// hit test: a position outside the pane's rect clamps to its edge cells.
    /// This is how a captured drag keeps reporting cells of the pane that saw
    /// the press after the pointer has crossed a divider. `None` only when
    /// the pane no longer exists in `window_id`.
    pub(in crate::app) fn pane_cell_in(
        &self,
        window_id: WindowId,
        pane_id: PaneId,
        position: PhysicalPosition<f64>,
        metrics: noa_font::Metrics,
    ) -> Option<Point> {
        let surface = self.windows.get(&window_id)?.surfaces.get(&pane_id)?;
        let rect = self.pane_mapping_rect(window_id, pane_id, surface.rect);
        let local_x = position.x - f64::from(rect.x);
        let local_y = position.y - f64::from(rect.y);
        Some(mouse::physical_position_to_grid_point(
            local_x,
            local_y,
            metrics.cell_w,
            metrics.cell_h,
            surface.grid_size,
            self.pane_grid_padding(rect, metrics),
        ))
    }

    /// The rect window pixels map to `pane_id`'s grid cells through: its
    /// `surface_rect`, except for the pane of a zoom transition, whose
    /// full-size grid is drawn from the clip's origin (split-zoom
    /// "Pointer"), so clicks, selection and mouse reports land on the cell
    /// drawn under the pointer.
    fn pane_mapping_rect(
        &self,
        window_id: WindowId,
        pane_id: PaneId,
        surface_rect: PaneRectApp,
    ) -> PaneRectApp {
        match self.split_zoom_frame(window_id, Instant::now()) {
            Some(frame) => split_tree::pane_mapping_rect(pane_id, surface_rect, &frame),
            None => surface_rect,
        }
    }

    /// The DEC 1016 position of a window-relative `position` in `pane_id`:
    /// pixels from its grid's top-left. Unlike [`Self::pane_cell_in`] it is
    /// not clamped, so a captured drag beyond the pane reports as it is.
    pub(in crate::app) fn pane_pixel_in(
        &self,
        window_id: WindowId,
        pane_id: PaneId,
        position: PhysicalPosition<f64>,
        metrics: noa_font::Metrics,
    ) -> Option<mouse::MousePos> {
        let surface = self.windows.get(&window_id)?.surfaces.get(&pane_id)?;
        let rect = self.pane_mapping_rect(window_id, pane_id, surface.rect);
        Some(mouse::physical_position_to_grid_pixel(
            position.x - f64::from(rect.x),
            position.y - f64::from(rect.y),
            self.pane_grid_padding(rect, metrics),
        ))
    }

    /// The position a mouse report for `pane_id` carries: `cell` for the
    /// cell-based formats, or under DEC 1016 the pane's last pixel position
    /// (recorded with `cell`, and kept with it while a drag is captured).
    pub(in crate::app) fn mouse_report_point(
        &self,
        window_id: WindowId,
        pane_id: PaneId,
        format: MouseFormat,
        cell: Point,
    ) -> mouse::MousePos {
        if format != MouseFormat::SgrPixels {
            return cell.into();
        }
        let last_pixel = self
            .windows
            .get(&window_id)
            .and_then(|state| state.surfaces.get(&pane_id))
            .and_then(|surface| surface.last_mouse_pixel);
        let cell_size = self.gpu.as_ref().map(|gpu| {
            let metrics = gpu.fonts.get(self.window_font_px(window_id)).metrics();
            (metrics.cell_w, metrics.cell_h)
        });
        mouse::report_point(format, cell, last_pixel, cell_size)
    }

    /// Re-hit-test the physical pointer after delivering mouse-up to the
    /// captured pane. This updates routing without synthesizing mouse motion.
    pub(in crate::app) fn release_mouse_capture(&mut self, window_id: WindowId) {
        let hovered = (|| {
            let state = self.windows.get(&window_id)?;
            let position = state.last_mouse_physical_position?;
            let metrics = self.gpu.as_ref()?.fonts.get(state.font_px).metrics();
            let (pane_id, cell) = self.pane_cell_at_position(window_id, position, metrics)?;
            let pixel = self.pane_pixel_in(window_id, pane_id, position, metrics);
            Some((pane_id, cell, pixel))
        })();
        if let Some(state) = self.windows.get_mut(&window_id) {
            state.mouse_capture_pane = None;
            state.last_mouse_pane = hovered.map(|(pane_id, ..)| pane_id);
            for (pane_id, surface) in &mut state.surfaces {
                let here = hovered.filter(|(hovered_pane, ..)| hovered_pane == pane_id);
                surface.last_mouse_cell = here.map(|(_, cell, _)| cell);
                surface.last_mouse_pixel = here.and_then(|(.., pixel)| pixel);
                surface.reported_cell = surface.last_mouse_cell;
                surface.reported_pixel = surface.last_mouse_pixel;
            }
        }
        self.sync_hover_link(window_id);
    }

    /// Abandon the live left-button capture in `window_id` (focus loss): the
    /// capturing pane's pressed-button and selection-drag state are cleared
    /// as if its release had arrived, so a later motion can't keep extending
    /// a selection or report a phantom button-held drag to a tracking TUI.
    pub(in crate::app) fn cancel_mouse_capture(&mut self, window_id: WindowId) {
        let Some(state) = self.windows.get_mut(&window_id) else {
            return;
        };
        let Some(pane_id) = state.mouse_capture_pane.take() else {
            return;
        };
        if let Some(surface) = state.surfaces.get_mut(&pane_id) {
            surface.pressed_mouse_buttons.clear();
            let _ = surface.mouse_selection.left_released();
        }
        self.release_mouse_capture(window_id);
    }

    /// The Cmd+hover link under the mouse in `window_id`'s focused-under-
    /// pointer pane, if the link modifier ([`link_modifier_held`]) is held
    /// and the cell under `last_mouse_cell` carries an OSC 8 hyperlink or
    /// sits inside an auto-detected `https?://` URL run. Reuses
    /// `last_mouse_pane`/`last_mouse_cell` (already kept up to date by every
    /// `CursorMoved`) instead of recomputing a pixel hit-test, so it can also
    /// be called from `ModifiersChanged` with the mouse stationary.
    pub(in crate::app) fn hover_link_target(
        &mut self,
        window_id: WindowId,
    ) -> Option<(PaneId, HoverLink)> {
        if !link_modifier_held(self.modifiers) {
            return None;
        }
        let state = self.windows.get(&window_id)?;
        let pane_id = state.last_mouse_pane?;
        let surface = state.surfaces.get(&pane_id)?;
        let cell = surface.last_mouse_cell?;

        let terminal = surface.terminal.lock();
        let line = terminal.active().visible_logical_line(cell.y)?;
        if self.config.link_osc8
            && let Some(link_id) = line
                .row()
                .cells
                .get(cell.x as usize)
                .and_then(|c| c.hyperlink)
        {
            return Some((pane_id, HoverLink::Registry(link_id.get())));
        }
        if let Some(url) = line.url_at(cell.x) {
            let range = hover_range(
                &line,
                (url.start_row, url.start_x),
                (url.end_row, url.end_x),
            );
            return Some((pane_id, range));
        }
        // Paths in a remote pane's output live on the remote host — never
        // detect (let alone open) them as local files, even when a same-named
        // local file happens to exist.
        if surface.is_remote() {
            drop(terminal);
            return self.hover_host_path(window_id, pane_id);
        }
        // Path detection needs no more of the terminal than the line already
        // borrowed and `cwd` for relative-path resolution; drop the lock
        // before the existence probe below.
        let path_match = line
            .path_at(cell.x)
            .map(|m| (path_hover_range(&line, &m), m));
        let cwd = terminal.cwd.clone();
        drop(terminal);
        let (range, path_match) = path_match?;
        let resolved = resolve_hover_path(&path_match.path, cwd.as_deref())?;
        if !self.probe_path_exists(window_id, resolved) {
            return None;
        }
        Some((pane_id, range))
    }

    /// Whether `path` is known to exist, per the probe cache. A miss (or an
    /// entry older than [`PATH_PROBE_TTL`]) answers `false` *now* and kicks
    /// off a worker-thread `stat` — the filesystem is never touched on the
    /// main thread, where a slow or wedged network volume would stall
    /// rendering and input. The worker posts [`UserEvent::PathProbe`], whose
    /// handler re-syncs the hover link so a confirmed path underlines
    /// without the mouse having to move again.
    fn probe_path_exists(&mut self, window_id: WindowId, path: std::path::PathBuf) -> bool {
        let now = Instant::now();
        // Global bound on worker threads: every wedged stat occupies its
        // slot until it answers, so hovering many distinct paths on a dead
        // volume defers new probes instead of spawning without limit (a
        // deferred path is simply retried by a later hover event).
        let slot_free = self
            .path_probe_cache
            .values()
            .filter(|entry| entry.in_flight.is_some())
            .count()
            < PATH_PROBE_MAX_IN_FLIGHT;
        if let Some(entry) = self.path_probe_cache.get_mut(&path) {
            if entry.in_flight.is_some() {
                // At most one worker probe per path: a stat wedged on a dead
                // network volume must not spawn a sibling on every pointer
                // move. Remember who's asking so the answer re-syncs them.
                if !entry.waiters.contains(&window_id) {
                    entry.waiters.push(window_id);
                }
                return entry.answer == Some(true);
            }
            let answer = entry.answer;
            if now.duration_since(entry.at) < PATH_PROBE_TTL || !slot_free {
                // Fresh — or expired with every probe slot occupied, in
                // which case the stale answer keeps being served until a
                // slot frees up (`at` deliberately isn't bumped, so any
                // later hover retries the revalidation).
                return answer == Some(true);
            }
            // Expired: serve the stale answer (no underline flicker on a
            // stationary hover) and revalidate in the background.
            entry.in_flight = Some(self.next_path_probe_generation);
            entry.waiters = vec![window_id];
            self.start_path_probe(path);
            return answer == Some(true);
        }
        if !slot_free {
            return false;
        }
        if self.path_probe_cache.len() >= PATH_PROBE_CACHE_CAP {
            // Evict only completed entries: dropping an in-flight one would
            // orphan its worker (its answer then dies as a generation
            // mismatch) and let the next hover of the same path spawn a
            // sibling thread — unbounded when a volume has stats wedged.
            // In-flight survivors keep the map at most cap + wedged-probes.
            self.path_probe_cache
                .retain(|_, entry| entry.in_flight.is_some());
        }
        self.path_probe_cache.insert(
            path.clone(),
            PathProbeEntry {
                answer: None,
                at: now,
                in_flight: Some(self.next_path_probe_generation),
                waiters: vec![window_id],
            },
        );
        self.start_path_probe(path);
        false
    }

    /// Whether `path`'s last probe answered "exists" — the click-time gate:
    /// only a path the hover machinery actually confirmed may be opened.
    pub(in crate::app) fn path_probe_confirmed(&self, path: &std::path::Path) -> bool {
        self.path_probe_cache
            .get(path)
            .is_some_and(|entry| entry.answer == Some(true))
    }

    /// Stat `path` on a detached worker and post the answer back to the
    /// event loop as [`UserEvent::PathProbe`], stamped with the generation
    /// the caller just recorded in the entry's `in_flight` (consumed here).
    fn start_path_probe(&mut self, path: std::path::PathBuf) {
        let generation = self.next_path_probe_generation;
        self.next_path_probe_generation += 1;
        let proxy = self.proxy.clone();
        std::thread::spawn(move || {
            let exists = path.exists();
            let _ = proxy.send_event(UserEvent::PathProbe {
                generation,
                path,
                exists,
            });
        });
    }

    /// Recompute the Cmd+hover target for `window_id` and reconcile it into
    /// `Surface::hover_link` + the window's cursor icon. Called from every
    /// event that can change the answer: `CursorMoved` (pointer or pane
    /// moved) and `ModifiersChanged` (Cmd pressed/released with the mouse
    /// stationary).
    pub(in crate::app) fn sync_hover_link(&mut self, window_id: WindowId) {
        let target = self.hover_link_target(window_id);
        let target_pane = target.as_ref().map(|(pane_id, _)| *pane_id);

        // Clear a stale hover on whichever pane held it previously, if the
        // target has moved to a different pane/window or disappeared. This
        // is the only place a hover can go stale outside its own pane: a
        // pane's own hover_link is otherwise only ever written here.
        if let Some((prev_window, prev_pane)) = self.hovered_link
            && (prev_window != window_id || Some(prev_pane) != target_pane)
        {
            let cleared = self
                .windows
                .get_mut(&prev_window)
                .and_then(|state| state.surfaces.get_mut(&prev_pane))
                .is_some_and(|surface| surface.hover_link.take().is_some());
            if cleared && let Some(state) = self.windows.get(&prev_window) {
                state.window.request_redraw();
            }
            self.hovered_link = None;
        }

        if let Some((pane_id, link)) = target {
            self.hovered_link = Some((window_id, pane_id));
            let changed = self
                .windows
                .get_mut(&window_id)
                .and_then(|state| state.surfaces.get_mut(&pane_id))
                .is_some_and(|surface| {
                    let changed = surface.hover_link != Some(link);
                    surface.hover_link = Some(link);
                    changed
                });
            if changed && let Some(state) = self.windows.get(&window_id) {
                state.window.request_redraw();
            }
        }

        self.update_cursor_icon(window_id);
    }

    /// Pointer cursor while a link is Cmd+hovered in `window_id`'s
    /// under-the-mouse pane (or the sidebar `+` button is under the pointer),
    /// else that pane's `OSC 22` shape, else the platform default.
    pub(in crate::app) fn update_cursor_icon(&self, window_id: WindowId) {
        let Some(state) = self.windows.get(&window_id) else {
            return;
        };
        // A float's chrome sets its own shape: a resize arrow on its edges,
        // a pointer on its buttons.
        let float_icon = state
            .last_mouse_point
            .and_then(|point| self.float_hit_at(window_id, point))
            .and_then(|hit| match hit.part {
                crate::floating::FloatHitPart::Resize(edges) => Some(
                    match (edges.left || edges.right, edges.top || edges.bottom) {
                        (true, false) => CursorIcon::EwResize,
                        (false, _) => CursorIcon::NsResize,
                        (true, true) if edges.left == edges.top => CursorIcon::NwseResize,
                        (true, true) => CursorIcon::NeswResize,
                    },
                ),
                crate::floating::FloatHitPart::Button(_) => Some(CursorIcon::Pointer),
                crate::floating::FloatHitPart::Strip => Some(CursorIcon::Default),
                crate::floating::FloatHitPart::Content => None,
            });
        if let Some(icon) = float_icon {
            state.window.set_cursor(icon);
            return;
        }
        let pane = state
            .last_mouse_pane
            .and_then(|pane_id| state.surfaces.get(&pane_id));
        let hovering =
            state.sidebar_button_hover || pane.is_some_and(|surface| surface.hover_link.is_some());
        state.window.set_cursor(if hovering {
            CursorIcon::Pointer
        } else {
            pane.and_then(|surface| surface.terminal.lock().mouse_shape().and_then(cursor_icon))
                .unwrap_or(CursorIcon::Default)
        });
    }

    /// Resolve the currently Cmd+hovered link in `window_id`'s under-the-
    /// mouse pane to its open target, re-deriving it from live grid state
    /// (rather than caching it on `Surface::hover_link`, which the renderer
    /// only needs the geometry of). Keep the line/column for editor navigation.
    pub(in crate::app) fn open_hovered_link(&self, window_id: WindowId) -> Option<LinkTarget> {
        let state = self.windows.get(&window_id)?;
        let pane_id = state.last_mouse_pane?;
        let surface = state.surfaces.get(&pane_id)?;
        let hover_link = surface.hover_link?;
        let cell = surface.last_mouse_cell?;

        let terminal = surface.terminal.lock();
        let line = terminal.active().visible_logical_line(cell.y)?;
        if self.config.link_osc8
            && let Some(link_id) = line
                .row()
                .cells
                .get(cell.x as usize)
                .and_then(|c| c.hyperlink)
        {
            let uri = &terminal.hyperlinks.get(link_id.get())?.uri;
            // Same remote gate as below: a remote pane's `file://` names
            // another host's file even when its host part looks local.
            return Some(
                match noa_grid::local_file_uri_path(uri).filter(|_| !surface.is_remote()) {
                    Some(path) => LinkTarget::FileUri(path.into()),
                    None => link_open::uri_target(uri, surface.mirrored_from()),
                },
            );
        }
        if let Some(url) = line.url_at(cell.x) {
            return Some(link_open::uri_target(&url.uri, surface.mirrored_from()));
        }
        // Same remote gate as `hover_link_target` — a remote pane's paths
        // are another host's files.
        if surface.is_remote() {
            drop(terminal);
            return surface.underlined_host_file().map(LinkTarget::HostFile);
        }
        let path_match = line
            .path_at(cell.x)
            .map(|m| (path_hover_range(&line, &m), m));
        let cwd = terminal.cwd.clone();
        drop(terminal);
        let (expected, path_match) = path_match?;
        // The row may have been rewritten under a stationary pointer (a PTY
        // redraw doesn't re-sync the hover), leaving `hover_link` pointing
        // at text that no longer matches what was underlined. Only open a
        // path the hover machinery actually vetted: same geometry as the
        // live hover, and a probe that answered "exists".
        if hover_link != expected {
            return None;
        }
        let resolved = resolve_hover_path(&path_match.path, cwd.as_deref())?;
        self.path_probe_confirmed(&resolved)
            .then_some(LinkTarget::Path {
                path: resolved,
                line: path_match.line,
                column: path_match.column,
            })
    }
}

pub(in crate::app) struct PathUnderPointer {
    pub(in crate::app) range: HoverLink,
    pub(in crate::app) found: noa_grid::PathMatch,
    pub(in crate::app) cwd: Option<String>,
}

impl Surface {
    pub(in crate::app) fn path_under_pointer(&self) -> Option<PathUnderPointer> {
        let cell = self.last_mouse_cell?;
        let terminal = self.terminal.lock();
        let line = terminal.active().visible_logical_line(cell.y)?;
        let found = line.path_at(cell.x)?;
        Some(PathUnderPointer {
            range: path_hover_range(&line, &found),
            found,
            cwd: terminal.cwd.clone(),
        })
    }
}

/// The viewport underline range for a match spanning `start..=end`
/// (`(row index in line.rows, x)` corners).
fn hover_range(
    line: &noa_grid::LogicalLine<'_>,
    start: (usize, u16),
    end: (usize, u16),
) -> HoverLink {
    let ((y_start, x_start), (y_end, x_end)) = line.viewport_span(start, end);
    HoverLink::Range {
        y_start,
        x_start,
        y_end,
        x_end,
    }
}

fn path_hover_range(line: &noa_grid::LogicalLine<'_>, m: &noa_grid::PathMatch) -> HoverLink {
    hover_range(line, (m.start_row, m.start_x), (m.end_row, m.end_x))
}

/// Whether the modifier that arms link hover/click is held: Cmd on macOS,
/// Ctrl elsewhere (Ghostty's GTK default — Super+click is the desktop's,
/// e.g. GNOME's window move).
fn link_modifier_held(mods: ModifiersState) -> bool {
    if cfg!(target_os = "macos") {
        mods.super_key()
    } else {
        mods.control_key()
    }
}

/// Resolve a detected path token to an absolute filesystem path: `~/...`
/// expands against `$HOME`, `/...` is used as-is, and anything else is
/// joined onto `cwd` (the owning pane's `Terminal::cwd`, from OSC 7).
/// Returns `None` when a relative path has no `cwd` to resolve against —
/// noa-grid's bare-relative-path heuristic (any token with an interior `/`)
/// only stays safe once paired with both this resolution *and* the
/// existence check the caller performs on the result.
fn resolve_hover_path(path: &str, cwd: Option<&str>) -> Option<std::path::PathBuf> {
    resolve_hover_path_with(path, cwd, std::env::var_os("HOME").as_deref())
}

/// Pure core of [`resolve_hover_path`] with `$HOME` injected, so tests can
/// exercise `~/` expansion without mutating process-global environment
/// state (cargo runs tests multi-threaded; `set_var` is unsafe there).
pub(crate) fn resolve_hover_path_with(
    path: &str,
    cwd: Option<&str>,
    home: Option<&std::ffi::OsStr>,
) -> Option<std::path::PathBuf> {
    if let Some(rest) = path.strip_prefix("~/") {
        return Some(std::path::Path::new(home?).join(rest));
    }
    if path.starts_with('/') {
        return Some(std::path::PathBuf::from(path));
    }
    Some(std::path::Path::new(cwd?).join(path))
}

#[cfg(test)]
mod path_resolution_tests {
    use super::resolve_hover_path_with;
    use std::ffi::OsStr;

    #[test]
    fn resolves_absolute_path_as_is() {
        assert_eq!(
            resolve_hover_path_with("/usr/bin/env", Some("/home/x"), None),
            Some(std::path::PathBuf::from("/usr/bin/env"))
        );
    }

    #[test]
    fn resolves_home_relative_path_against_home() {
        assert_eq!(
            resolve_hover_path_with("~/notes/todo.md", None, Some(OsStr::new("/Users/example"))),
            Some(std::path::PathBuf::from("/Users/example/notes/todo.md"))
        );
    }

    #[test]
    fn refuses_home_relative_path_with_no_home() {
        assert_eq!(resolve_hover_path_with("~/notes/todo.md", None, None), None);
    }

    #[test]
    fn resolves_bare_relative_path_against_cwd() {
        assert_eq!(
            resolve_hover_path_with("src/main.rs", Some("/repo"), None),
            Some(std::path::PathBuf::from("/repo/src/main.rs"))
        );
    }

    #[test]
    fn refuses_relative_path_with_no_cwd() {
        assert_eq!(resolve_hover_path_with("src/main.rs", None, None), None);
    }
}

/// An `OSC 22` shape name as a winit cursor: the CSS `cursor` names, plus
/// the common X11 cursor-font aliases Ghostty also accepts.
fn cursor_icon(name: &str) -> Option<CursorIcon> {
    let css = match name {
        "left_ptr" | "arrow" | "top_left_arrow" => "default",
        "xterm" | "ibeam" => "text",
        "hand1" | "hand2" | "pointing_hand" => "pointer",
        "watch" => "wait",
        "left_ptr_watch" => "progress",
        "question_arrow" | "whats_this" => "help",
        "fleur" => "move",
        "sb_h_double_arrow" => "ew-resize",
        "sb_v_double_arrow" => "ns-resize",
        name => name,
    };
    css.parse().ok()
}

#[cfg(test)]
mod link_modifier_tests {
    use super::*;

    #[test]
    fn link_modifier_is_cmd_on_macos_and_ctrl_elsewhere() {
        let (armed, other) = if cfg!(target_os = "macos") {
            (ModifiersState::SUPER, ModifiersState::CONTROL)
        } else {
            (ModifiersState::CONTROL, ModifiersState::SUPER)
        };
        assert!(link_modifier_held(armed));
        assert!(link_modifier_held(armed | ModifiersState::ALT));
        assert!(!link_modifier_held(other));
        assert!(!link_modifier_held(ModifiersState::empty()));
    }
}

#[cfg(test)]
mod cursor_icon_tests {
    use super::*;

    #[test]
    fn osc22_names_map_to_winit_cursors() {
        assert_eq!(cursor_icon("pointer"), Some(CursorIcon::Pointer));
        assert_eq!(cursor_icon("col-resize"), Some(CursorIcon::ColResize));
        assert_eq!(cursor_icon("xterm"), Some(CursorIcon::Text));
        assert_eq!(cursor_icon("hand2"), Some(CursorIcon::Pointer));
        assert_eq!(cursor_icon("no-such-cursor"), None);
    }
}
