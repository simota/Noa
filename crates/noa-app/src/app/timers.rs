//! Timer-driven `App` operations: cursor blink, attention blink, sidebar clock,
//! and delayed overview redraw wake-ups.

use super::*;

/// What one window's split zoom tween needs at `now`
/// (`docs/specs/split-zoom-animation.md`, AC3 and "Frames").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SplitZoomTick {
    /// No tween in flight: no frame and no wake-up, so an idle window stops
    /// drawing.
    Idle,
    /// Still moving: draw another frame after each present, and wake at
    /// `end` to finish it.
    Running { end: Instant },
    /// Ran its full length: clear it and relayout once (an unzoom's single
    /// grid resize to the tile).
    Finish,
}

/// The tick decision for a live tween (`WindowState::live_split_zoom_anim`).
pub(super) fn split_zoom_tick(
    anim: Option<split_tree::SplitZoomAnim>,
    now: Instant,
) -> SplitZoomTick {
    match anim {
        None => SplitZoomTick::Idle,
        Some(anim) if anim.done(now) => SplitZoomTick::Finish,
        Some(anim) => SplitZoomTick::Running { end: anim.end() },
    }
}

/// Whether finishing a tween must resolve the pointer again. The final
/// relayout moves the animating pane's grid off the clip origin it was
/// mapped through mid-tween, so a pointer at rest in the window would keep
/// the cell it resolved then, and the next button event, with no tween
/// live and no hover change, would not look again.
pub(super) fn zoom_finish_reresolves_pointer(tick: SplitZoomTick, pointer_in_window: bool) -> bool {
    tick == SplitZoomTick::Finish && pointer_in_window
}

/// Whether cached cursor state (see `Surface::cursor_blink_state`) is
/// currently blink-eligible: visible, at the live viewport (not scrolled into
/// scrollback), and rendered in one of the `Blinking*` DECSCUSR styles.
fn cursor_blink_state_wants_blink(cached: &CursorBlinkState) -> bool {
    cached.visible
        && cached.at_live_viewport
        && matches!(
            cached.style,
            CursorStyle::BlinkingBlock
                | CursorStyle::BlinkingUnderline
                | CursorStyle::BlinkingBar
                | CursorStyle::BlinkingBlockHollow
        )
}

fn cursor_blink_focus_gate<Window: Copy + PartialEq>(
    sticky_focused: Option<Window>,
    os_focused: Option<Window>,
    window_id: Window,
    occluded: bool,
) -> bool {
    sticky_focused == Some(window_id) && os_focused == Some(window_id) && !occluded
}

/// Whether an IME event is user typing for the purposes of cursor-blink
/// bookkeeping. `Preedit` updates and `Commit`s are composition keystrokes —
/// they must reset the blink phase (and with it the
/// `cursor-stop-blinking-after` idle clock) exactly like the raw keypresses
/// in the `KeyboardInput` path; while a composition is active those raw
/// events are swallowed by the IME, so without this a CJK composition paused
/// longer than the idle window freezes the cursor solid mid-preedit.
/// `Enabled`/`Disabled` are IME lifecycle transitions (focus changes flip
/// them programmatically), not typing.
pub(super) fn ime_event_is_cursor_blink_activity(event: &winit::event::Ime) -> bool {
    matches!(
        event,
        winit::event::Ime::Preedit(..) | winit::event::Ime::Commit(_)
    )
}

/// Whether the `cursor-stop-blinking-after` idle window has fully elapsed:
/// a non-zero configured stop (`0` = never stop, Ghostty-parity) whose
/// `stop_after_secs` have passed since the last focused-surface activity.
/// Once true, `tick_cursor_blink` settles the cursor solid (visible) and
/// stops scheduling blink wake-ups — the single per-blink-interval wake an
/// otherwise idle app would keep paying forever.
fn cursor_blink_idle_elapsed(stop_after_secs: u64, activity_at: Instant, now: Instant) -> bool {
    stop_after_secs != 0
        && now.saturating_duration_since(activity_at) >= Duration::from_secs(stop_after_secs)
}

const LIVE_WALLPAPER_FADE_DURATION: Duration = Duration::from_secs(2);
const LIVE_WALLPAPER_FADE_FRAME_INTERVAL: Duration = Duration::from_millis(16);

/// Post-burst quiescence before deferred scrollback is settled and freed
/// heap pages are offered back to the OS (see [`App::tick_memory_trim`]).
///
/// Deliberately long: firing between the bursts of a periodic workload was
/// tried at 8s and measured *counterproductive* on macOS 26 — each settle's
/// free/alloc churn lands on fresh pages under the xzone allocator's
/// quarantine, growing the dirty-page union by more than the settle
/// releases (5-cycle flood/idle: +13MB dirty vs. never trimming). At 30s
/// the trim only fires once a burst source is genuinely done, where
/// converting parked rows into packed pages is a pure live-heap win.
pub(super) const MEMORY_TRIM_QUIESCENCE: Duration = Duration::from_secs(30);

fn live_wallpaper_timer_step(
    deadline: Option<Instant>,
    now: Instant,
    interval: Duration,
    eligible: bool,
    wants_rotation: bool,
) -> (Option<Instant>, bool) {
    if !eligible || !wants_rotation {
        return (None, false);
    }
    match deadline {
        None => (Some(now + interval), false),
        Some(deadline) if now < deadline => (Some(deadline), false),
        Some(_) => (Some(now + interval), true),
    }
}

fn live_wallpaper_fade_progress(
    started_at: Instant,
    now: Instant,
    duration: Duration,
) -> (f32, bool) {
    if duration.is_zero() {
        return (1.0, true);
    }
    let elapsed = now.saturating_duration_since(started_at);
    if elapsed >= duration {
        return (1.0, true);
    }
    let linear = (elapsed.as_secs_f32() / duration.as_secs_f32()).clamp(0.0, 1.0);
    let eased = linear * linear * (3.0 - 2.0 * linear);
    (eased, false)
}

impl App {
    /// Whether the focused pane has a displayable `Blinking*` cursor. Reads
    /// `Surface::cursor_blink_state` — refreshed by `redraw` under the
    /// terminal lock it already takes per pane — instead of locking the
    /// terminal here: this runs on every blink-interval wake, and `redraw`
    /// already pays for the read this tick would otherwise duplicate.
    fn focused_cursor_wants_blink(&self) -> bool {
        let Some(window_id) = self.focused else {
            return false;
        };
        let Some(state) = self.windows.get(&window_id) else {
            return false;
        };
        if !cursor_blink_focus_gate(self.focused, self.os_focused, window_id, state.occluded) {
            return false;
        }
        let Some(surface) = state.focused_surface() else {
            return false;
        };
        cursor_blink_state_wants_blink(&surface.cursor_blink_state)
    }

    pub(super) fn reset_cursor_blink_phase(&mut self) {
        self.cursor_blink_visible = true;
        self.cursor_blink_deadline = None;
        // Every phase reset is user-visible activity (keyboard input, focus
        // gain, de-occlusion, config reload): restart the
        // `cursor-stop-blinking-after` idle clock so blinking resumes.
        self.cursor_blink_activity_at = Instant::now();
    }

    /// Restart the `cursor-stop-blinking-after` idle clock without touching
    /// the blink phase: pty output on the focused surface resumes (or keeps)
    /// blinking but must not snap the cursor's current phase the way a
    /// keypress does — a program printing mid-blink would otherwise pin the
    /// cursor solid for as long as it keeps printing.
    pub(super) fn note_cursor_blink_activity(&mut self) {
        self.cursor_blink_activity_at = Instant::now();
    }

    /// Re-arm the post-burst memory trim: called on every pty-driven redraw,
    /// so the one-shot fires [`MEMORY_TRIM_QUIESCENCE`] after the *last*
    /// output of a burst. A field store per event — nothing else happens
    /// until quiescence.
    pub(super) fn arm_memory_trim(&mut self) {
        self.memory_trim_deadline = Some(Instant::now() + MEMORY_TRIM_QUIESCENCE);
    }

    /// One-shot post-quiescence memory trim (see `crate::memory`). Returns
    /// the pending deadline while armed, `None` (and trims) once it passes.
    pub(super) fn tick_memory_trim(&mut self) -> Option<Instant> {
        let deadline = self.memory_trim_deadline?;
        if Instant::now() < deadline {
            // Still inside a burst (the deadline keeps getting re-armed):
            // nothing fires until quiescence — deliberately. RSS sampled
            // *mid-suite* under back-to-back floods therefore reads a
            // transient high-water (the xzone allocator keeps freed pages
            // dirty on its own schedule, and a mid-burst
            // `malloc_zone_pressure_relief` is a measured no-op there —
            // see `crate::memory`'s caveat), not a leak: the retained
            // structures are all bounded (per-page style/grapheme tables
            // die with their evicted pages, the span arena keeps one
            // cleared quarter-limit buffer, the recycled-row pool and
            // spare-page pool are hard-capped), and the post-quiescence
            // trim below settles everything back to the packed history.
            return Some(deadline);
        }
        self.memory_trim_deadline = None;
        // Settle each pane's deferred scrollback and drop its flood-sized
        // scratch (recycled-row pool, spare page, parked pack workers) so
        // the pressure relief below has actual free pages to return. The
        // panes are quiescent — the lock is uncontended and held briefly.
        for state in self.windows.values() {
            for surface in state.surfaces.values() {
                surface.terminal.lock().trim_memory();
            }
        }
        crate::memory::release_reclaimable_memory();
        // Eviction during the burst may have eaten into a restored record;
        // re-narrow the gutter ranges here, where every terminal is already
        // being locked and the panes are quiescent, rather than per frame.
        self.prune_record_regions();
        None
    }

    /// Advance the cursor blink phase and return the next wake-up deadline.
    pub(super) fn tick_cursor_blink(&mut self) -> Option<Instant> {
        if !self.focused_cursor_wants_blink() {
            self.reset_cursor_blink_phase();
            return None;
        }

        let now = Instant::now();
        // `cursor-stop-blinking-after` idle stop (deviation from Ghostty —
        // see the key's doc in `noa-config`): settle solid and disarm. No
        // wake-up is scheduled for the stop boundary itself; the blink chain
        // is already awake every CURSOR_BLINK_INTERVAL, so the first tick
        // past the boundary lands here at most one interval late. Any resume
        // (keypress, focused-surface pty output) refreshes the idle clock
        // *and* wakes the loop, so the next `about_to_wait` re-arms below.
        if cursor_blink_idle_elapsed(
            self.config.cursor_stop_blinking_after_secs,
            self.cursor_blink_activity_at,
            now,
        ) {
            if !self.cursor_blink_visible {
                // Stopped mid-invisible-phase: repaint once so the settled
                // cursor is solid, not stuck hidden.
                self.cursor_blink_visible = true;
                if let Some(window_id) = self.focused
                    && let Some(state) = self.windows.get(&window_id)
                {
                    state.window.request_redraw();
                }
            }
            self.cursor_blink_deadline = None;
            return None;
        }
        let deadline = *self
            .cursor_blink_deadline
            .get_or_insert(now + CURSOR_BLINK_INTERVAL);
        if now < deadline {
            return Some(deadline);
        }

        self.cursor_blink_visible = !self.cursor_blink_visible;
        let next = now + CURSOR_BLINK_INTERVAL;
        self.cursor_blink_deadline = Some(next);
        if let Some(window_id) = self.focused
            && let Some(state) = self.windows.get(&window_id)
        {
            state.window.request_redraw();
        }
        Some(next)
    }

    fn live_wallpaper_eligible(&self) -> bool {
        self.os_focused.is_some() && self.windows.values().any(|state| !state.occluded)
    }

    fn live_wallpaper_interval(&self) -> Duration {
        Duration::from_secs(
            self.config
                .background_image_interval_secs
                .max(noa_config::MIN_BACKGROUND_IMAGE_INTERVAL_SECS),
        )
    }

    pub(super) fn sync_current_background_image_to_window(&mut self, window_id: WindowId) {
        self.sync_background_image_to_window(window_id, Instant::now());
    }

    fn sync_background_image_to_window(&mut self, window_id: WindowId, now: Instant) {
        let transition = self.live_wallpaper_transition.as_ref().map(|transition| {
            let (progress, _) =
                live_wallpaper_fade_progress(transition.started_at, now, transition.duration);
            (
                transition.previous.clone(),
                transition.current.clone(),
                progress,
            )
        });
        let image = self.background_image.current_image();
        let Some(gpu) = self.gpu.as_ref() else {
            return;
        };
        let Some(state) = self.windows.get_mut(&window_id) else {
            return;
        };
        if let Some((previous, current, progress)) = transition {
            state.renderer.set_background_image_transition(
                &gpu.device,
                &gpu.queue,
                previous,
                current,
                progress,
            );
        } else {
            state
                .renderer
                .set_background_image(&gpu.device, &gpu.queue, image);
        }
    }

    fn sync_current_background_image_to_visible_windows(&mut self) {
        let image = self.background_image.current_image();
        let Some(gpu) = self.gpu.as_ref() else {
            return;
        };
        for state in self.windows.values_mut() {
            if state.occluded {
                continue;
            }
            state
                .renderer
                .set_background_image(&gpu.device, &gpu.queue, image.clone());
            state.window.request_redraw();
        }
    }

    fn begin_live_wallpaper_transition(
        &mut self,
        previous: Option<noa_render::BackgroundImage>,
        current: Option<noa_render::BackgroundImage>,
        now: Instant,
    ) {
        self.live_wallpaper_transition = Some(LiveWallpaperTransition {
            previous,
            current,
            started_at: now,
            duration: LIVE_WALLPAPER_FADE_DURATION,
        });
        self.sync_live_wallpaper_transition_to_visible_windows(now);
    }

    fn sync_live_wallpaper_transition_to_visible_windows(&mut self, now: Instant) {
        let Some(transition) = self.live_wallpaper_transition.as_ref() else {
            return;
        };
        let (progress, _) =
            live_wallpaper_fade_progress(transition.started_at, now, transition.duration);
        let Some(gpu) = self.gpu.as_ref() else {
            return;
        };
        for state in self.windows.values_mut() {
            if state.occluded {
                continue;
            }
            state.renderer.set_background_image_transition(
                &gpu.device,
                &gpu.queue,
                transition.previous.clone(),
                transition.current.clone(),
                progress,
            );
            state.window.request_redraw();
        }
    }

    fn update_live_wallpaper_transition_progress(&mut self, progress: f32) {
        for state in self.windows.values_mut() {
            if state.occluded {
                continue;
            }
            state
                .renderer
                .set_background_image_transition_progress(progress);
            state.window.request_redraw();
        }
    }

    /// Advance Kitty-graphics animations across every pane and return the next
    /// frame-due wake-up. `noa-grid` holds no timer: it advances against a
    /// monotonic ms clock (`kitty_anim_origin`) supplied here, and reports the
    /// soonest next deadline, which this schedules like the other tick sources.
    pub(super) fn tick_kitty_animations(&mut self) -> Option<Instant> {
        let now = Instant::now();
        let origin = self.kitty_anim_origin.unwrap_or(now);
        let now_ms = now.saturating_duration_since(origin).as_millis() as u64;

        let mut next_wake_ms: Option<u64> = None;
        let mut any_running = false;
        let mut dirty_windows: Vec<WindowId> = Vec::new();
        for (window_id, state) in &self.windows {
            let mut changed = false;
            for surface in state.surfaces.values() {
                // Cheap atomic poll before locking: the common case is no
                // animation anywhere, and this skips the terminal lock
                // entirely for it instead of taking it just to ask.
                if !surface.kitty_animation_flag.load(Ordering::Relaxed) {
                    continue;
                }
                any_running = true;
                let mut term = surface.terminal.lock();
                let tick = term.advance_kitty_animations(now_ms);
                changed |= tick.changed;
                if let Some(w) = tick.next_wake {
                    next_wake_ms = Some(next_wake_ms.map_or(w, |cur| cur.min(w)));
                }
            }
            if changed {
                dirty_windows.push(*window_id);
            }
        }

        if !any_running {
            self.kitty_anim_origin = None;
            self.kitty_anim_deadline = None;
            return None;
        }
        self.kitty_anim_origin = Some(origin);
        for window_id in dirty_windows {
            if let Some(state) = self.windows.get(&window_id) {
                state.window.request_redraw();
            }
        }
        self.kitty_anim_deadline = next_wake_ms.map(|ms| origin + Duration::from_millis(ms));
        self.kitty_anim_deadline
    }

    pub(super) fn tick_live_wallpaper(&mut self) -> Option<Instant> {
        let now = Instant::now();
        let eligible = self.live_wallpaper_eligible();
        if !eligible {
            self.live_wallpaper_deadline = None;
            if self.live_wallpaper_transition.take().is_some() {
                self.sync_current_background_image_to_visible_windows();
            }
            return None;
        }
        if let Some(transition) = self.live_wallpaper_transition.as_ref() {
            let (progress, finished) =
                live_wallpaper_fade_progress(transition.started_at, now, transition.duration);
            if finished {
                self.live_wallpaper_transition = None;
                self.sync_current_background_image_to_visible_windows();
                return self.live_wallpaper_deadline;
            }
            self.update_live_wallpaper_transition_progress(progress);
            let frame_deadline = now + LIVE_WALLPAPER_FADE_FRAME_INTERVAL;
            return Some(match self.live_wallpaper_deadline {
                Some(rotation_deadline) => frame_deadline.min(rotation_deadline),
                None => frame_deadline,
            });
        }
        let (deadline, should_rotate) = live_wallpaper_timer_step(
            self.live_wallpaper_deadline,
            now,
            self.live_wallpaper_interval(),
            eligible,
            self.background_image.wants_rotation(),
        );
        self.live_wallpaper_deadline = deadline;
        if should_rotate {
            let previous = self.background_image.current_image();
            if self.background_image.advance() {
                let current = self.background_image.current_image();
                self.begin_live_wallpaper_transition(previous, current, now);
                return Some(now + LIVE_WALLPAPER_FADE_FRAME_INTERVAL);
            }
        }
        if !self.background_image.wants_rotation() {
            self.live_wallpaper_deadline = None;
        }
        self.live_wallpaper_deadline
    }

    /// Repaint visible sidebars once a minute so relative timestamps advance.
    pub(super) fn tick_sidebar_clock(&mut self) -> Option<Instant> {
        if !self.any_session_cards_visible() {
            self.sidebar_clock_deadline = None;
            return None;
        }
        let now = Instant::now();
        match self.sidebar_clock_deadline {
            Some(deadline) if now < deadline => Some(deadline),
            _ => {
                if self.sidebar_clock_deadline.take().is_some() {
                    self.request_sidebar_redraw();
                }
                let next = now + Duration::from_secs(60);
                self.sidebar_clock_deadline = Some(next);
                Some(next)
            }
        }
    }

    /// Re-sort visible sidebars' cards by update recency every
    /// `SIDEBAR_AUTOSORT_INTERVAL`, repainting only when the order actually
    /// changed. The refresh also fires on the arming tick (sidebar just became
    /// visible), so a stale order never shows for a full interval. A tick that
    /// lands while the person is aiming at a card (see
    /// [`App::sidebar_order_is_held`]) skips the refresh and retries next
    /// interval.
    pub(super) fn tick_sidebar_autosort(&mut self) -> Option<Instant> {
        if !self.any_session_cards_visible() {
            self.sidebar_autosort_deadline = None;
            return None;
        }
        let now = Instant::now();
        match self.sidebar_autosort_deadline {
            Some(deadline) if now < deadline => Some(deadline),
            _ => {
                if !self.sidebar_order_is_held() && self.session_store.refresh_auto_order() {
                    self.request_sidebar_redraw();
                }
                let next = now + SIDEBAR_AUTOSORT_INTERVAL;
                self.sidebar_autosort_deadline = Some(next);
                Some(next)
            }
        }
    }

    /// Expire transient visual effects, repainting the affected surfaces when
    /// an effect ends, and report the earliest pending expiry.
    pub(super) fn tick_transient_overlays(&mut self) -> Option<Instant> {
        let now = Instant::now();
        let mut next: Option<Instant> = None;
        for state in self.windows.values_mut() {
            if let Some(toast) = &state.resize_overlay {
                if now >= toast.until {
                    state.resize_overlay = None;
                    state.window.request_redraw();
                } else {
                    let until = toast.until;
                    next = Some(next.map_or(until, |n| n.min(until)));
                }
            }
            if let Some(until) = state.bell_flash_until {
                if now >= until {
                    state.bell_flash_until = None;
                    state.window.request_redraw();
                } else {
                    next = Some(next.map_or(until, |n| n.min(until)));
                }
            }
        }
        let before = self.auto_approve_flash_until.len();
        self.auto_approve_flash_until.retain(|_, until| {
            if now >= *until {
                false
            } else {
                next = Some(next.map_or(*until, |n| n.min(*until)));
                true
            }
        });
        if self.auto_approve_flash_until.len() != before {
            self.request_sidebar_redraw();
        }
        let mut expired_attention = Vec::new();
        self.attention_flash_until.retain(|id, until| {
            if now >= *until {
                expired_attention.push(*id);
                false
            } else {
                next = Some(next.map_or(*until, |n| n.min(*until)));
                true
            }
        });
        if !expired_attention.is_empty() {
            self.request_sidebar_redraw();
            for id in expired_attention {
                let window_id = WindowId::from(id.window_id.0);
                self.mark_overview_tile_dirty(OverviewTileId::new(window_id, id.pane_id));
            }
            self.request_overview_redraw();
        }
        let before = self.progress_flashes.len();
        self.progress_flashes.retain(|_, flash| {
            if now >= flash.until {
                false
            } else {
                next = Some(next.map_or(flash.until, |n| n.min(flash.until)));
                true
            }
        });
        if self.progress_flashes.len() != before {
            self.request_sidebar_redraw();
        }
        next
    }

    /// Poll the open theme-settings overlay's font-size debouncer (R-9) and
    /// its R-7/C-5 post-Reset flash: if a font-size burst has settled, apply
    /// it via the real runtime-font-size path; if the flash just elapsed,
    /// clear it and force one more redraw (nothing else would repaint an
    /// otherwise-idle overlay right at that instant). Reports the next
    /// wake-up only while something is still pending — an idle overlay (no
    /// font-size edits, no recent reset) never re-arms this tick at all
    /// (NFR-2: no busy-polling).
    pub(super) fn tick_theme_settings_debounce(&mut self) -> Option<Instant> {
        let session = self.theme_settings.as_mut()?;
        let now = Instant::now();
        if let Some(value) = std::sync::Arc::make_mut(&mut session.state).poll_font_size(now) {
            let window_id = session.window_id;
            self.apply_runtime_font_size(window_id, value);
        }
        let session = self.theme_settings.as_mut()?;
        let window_id = session.window_id;
        if std::sync::Arc::make_mut(&mut session.state).poll_reset_flash(now) {
            self.request_window_redraw(window_id);
        }
        self.theme_settings.as_ref().and_then(|session| {
            let debounce_deadline = session
                .state
                .font_size_debounce_pending()
                .then_some(now + Duration::from_millis(30));
            let flash_deadline = session.state.reset_flash_deadline();
            match (debounce_deadline, flash_deadline) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (Some(a), None) | (None, Some(a)) => Some(a),
                (None, None) => None,
            }
        })
    }

    /// Flush the debounced native-tab-title re-assert (reviewer P2 round 2 on
    /// the native-tab-title relayout fix): `relayout_and_resize_window` only
    /// pushes `native_tab_title_flush_deadline` forward rather than pushing
    /// `NSWindowTab.title` inline or on every `about_to_wait` pass, because it
    /// runs once per `Resized` event during a divider drag — either of those
    /// would cost O(events × windows) across a drag with many tabs. Standard
    /// `about_to_wait` timer shape: `None` pending → report no deadline;
    /// still inside the debounce window → report the deadline back so
    /// `about_to_wait` arms `WaitUntil` and the flush isn't stranded waiting
    /// for the next unrelated event; due → clear it and do the single
    /// all-window pass. A continuous drag keeps pushing the deadline back
    /// (see `relayout_and_resize_window`), so it collapses to exactly one
    /// pass after the drag goes quiet; a one-off relayout (font/sidebar/
    /// split) still flushes `NATIVE_TAB_TITLE_FLUSH_DEBOUNCE` later even if
    /// the app goes idle immediately after.
    #[cfg(target_os = "macos")]
    pub(super) fn tick_native_tab_titles(&mut self) -> Option<Instant> {
        let deadline = self.native_tab_title_flush_deadline?;
        let now = Instant::now();
        if now < deadline {
            return Some(deadline);
        }
        self.native_tab_title_flush_deadline = None;
        for state in self.windows.values() {
            // A tab behind another in a shared OS window owns no NSWindow
            // tab button; the tab in front pushes the window's.
            if !state.title.is_empty() && !state.background_tab {
                crate::macos_window::set_native_tab_title(
                    &state.window,
                    &tab_label(&state.title, state.title_zoom_mark, state.title_wait_mark),
                );
            }
        }
        None
    }

    /// Fire any window's due grid-reflow throttle (item 1) and report the
    /// earliest pending trailing wake-up. Each window's `resize_throttle`
    /// coalesced its mid-drag relayouts; this delivers the trailing apply —
    /// including the final authoritative size once the drag stops — via the
    /// same `about_to_wait` + `WaitUntil` mechanism the other ticks use. The
    /// apply reflows the grid (grid-first) and sends the pty winsize; a pane
    /// that closed mid-drag is skipped inside `apply_pane_grid_resize`, and a
    /// window with nothing pending schedules no wake-up (no busy-polling).
    pub(super) fn tick_resize_throttle(&mut self) -> Option<Instant> {
        let now = Instant::now();
        let mut next: Option<Instant> = None;
        let copy_resize_due = self.copy_mode.as_ref().is_some_and(|session| {
            self.windows
                .get(&session.window_id)
                .and_then(|state| state.resize_throttle.next_deadline())
                .is_some_and(|deadline| deadline <= now)
        });
        if copy_resize_due {
            self.end_copy_mode();
        }
        for state in self.windows.values_mut() {
            if let Some(targets) = state.resize_throttle.poll(now) {
                apply_pane_grid_resize(&mut state.operating_side, &mut state.surfaces, &targets);
                // The reflowed grid must repaint; the surface/rects were
                // already live, so this shows the freshly reflowed content.
                state.window.request_redraw();
            }
            if let Some(deadline) = state.resize_throttle.next_deadline() {
                next = Some(next.map_or(deadline, |n| n.min(deadline)));
            }
        }
        next
    }

    /// End every split zoom tween that has run its length: drop it, relayout
    /// the window once (for an unzoom, the one grid resize to the tile; for
    /// either direction, pane-anchored floats are placed again) and draw the
    /// settled frame. Runs from `about_to_wait`, not `redraw`, so a tween
    /// still finishes while its window is occluded. Returns the earliest
    /// running tween's end; `None` with no tween in flight, so an idle
    /// window adds no wake-up.
    pub(super) fn tick_split_zoom_anims(&mut self) -> Option<Instant> {
        let now = Instant::now();
        let mut next: Option<Instant> = None;
        let mut finished = Vec::new();
        for (window_id, state) in &mut self.windows {
            // A tween whose pane left this tree (moved to another tab
            // mid-shrink) is simply forgotten.
            state.split_zoom_anim = state.live_split_zoom_anim();
            match split_zoom_tick(state.split_zoom_anim, now) {
                SplitZoomTick::Idle => {}
                SplitZoomTick::Running { end } => {
                    next = Some(next.map_or(end, |n| n.min(end)));
                }
                SplitZoomTick::Finish => finished.push(*window_id),
            }
        }
        for window_id in finished {
            let Some(state) = self.windows.get_mut(&window_id) else {
                continue;
            };
            state.split_zoom_anim = None;
            let window = state.window.clone();
            let pointer = state.last_mouse_physical_position;
            self.relayout_and_resize_window(window_id);
            if zoom_finish_reresolves_pointer(SplitZoomTick::Finish, pointer.is_some())
                && let Some(position) = pointer
            {
                self.on_cursor_moved(window_id, position);
            }
            window.request_redraw();
        }
        next
    }

    /// Wake the Session Overview once the earliest throttle-blocked dirty tile
    /// becomes due.
    pub(super) fn tick_overview_backlog(&mut self) -> Option<Instant> {
        let deadline = self.overview_wake_deadline?;
        if Instant::now() < deadline {
            return Some(deadline);
        }
        self.overview_wake_deadline = None;
        self.request_overview_redraw();
        None
    }

    /// One-shot trailing retry for the tab-switch-stall background pane-cache
    /// refresh's backlog (kaizen cycle 6, finding P2): fires exactly one
    /// `maybe_background_refresh_pane_cache` attempt once the global throttle
    /// reopens, closing the gap where a dirty occluded window is blocked
    /// purely by timing and no further pty output ever arrives to re-trigger
    /// a check. That call itself re-derives the next deadline (see
    /// `bg_refresh_wake_deadline`) from whatever backlog remains afterward —
    /// draining `dirty_occluded_windows` one throttle interval at a time
    /// until it empties, at which point this returns `None` and the app goes
    /// fully idle again (no periodic self-wakeup once there is truly nothing
    /// left to do).
    pub(super) fn tick_bg_refresh_wake(&mut self) -> Option<Instant> {
        let deadline = self.bg_refresh_wake_deadline?;
        if Instant::now() < deadline {
            return Some(deadline);
        }
        self.maybe_background_refresh_pane_cache();
        self.bg_refresh_wake_deadline
    }
}

#[cfg(test)]
mod tests {
    use super::{
        LIVE_WALLPAPER_FADE_DURATION, SplitZoomTick, cursor_blink_focus_gate,
        cursor_blink_idle_elapsed, cursor_blink_state_wants_blink, live_wallpaper_fade_progress,
        live_wallpaper_timer_step, split_zoom_tick, zoom_finish_reresolves_pointer,
    };
    use crate::anim::DUR_SPLIT_ZOOM;
    use crate::app::state::CursorBlinkState;
    use crate::split_tree::{PaneId, SplitZoomAnim};
    use noa_grid::CursorStyle;
    use std::time::{Duration, Instant};

    /// `tick_cursor_blink` reads this cache instead of locking the terminal
    /// (see `Surface::cursor_blink_state`), so the gate it feeds must react
    /// to every field the old locked read checked: visibility, viewport
    /// position, and DECSCUSR style — a stale-cache bug here would silently
    /// keep (or stop) blinking regardless of the pane's real state.
    #[test]
    fn cursor_blink_state_wants_blink_checks_visibility_viewport_and_style() {
        let blinking_and_live = CursorBlinkState {
            visible: true,
            style: CursorStyle::BlinkingBar,
            at_live_viewport: true,
        };
        assert!(cursor_blink_state_wants_blink(&blinking_and_live));

        assert!(
            !cursor_blink_state_wants_blink(&CursorBlinkState {
                visible: false,
                ..blinking_and_live
            }),
            "an invisible cursor must never blink even if the style is Blinking*"
        );
        assert!(
            !cursor_blink_state_wants_blink(&CursorBlinkState {
                at_live_viewport: false,
                ..blinking_and_live
            }),
            "scrolled into scrollback must not blink the (not-drawn) live cursor"
        );
        assert!(
            !cursor_blink_state_wants_blink(&CursorBlinkState {
                style: CursorStyle::SteadyBar,
                ..blinking_and_live
            }),
            "a Steady* style must never blink regardless of visibility/viewport"
        );
    }

    /// `Surface::cursor_blink_state` is refreshed only inside `redraw`, which
    /// returns before reaching the per-pane cache refresh while
    /// `state.occluded` is true (see `redraw`'s early `if state.occluded {
    /// return; }` in `render.rs`). So on re-occlusion the cache can still say
    /// "blink-eligible" from just before the window was hidden.
    /// `focused_cursor_wants_blink` combines `cursor_blink_focus_gate` with
    /// this cache, and must not blink on a stale cache alone — occlusion has
    /// to independently veto it regardless of what the cache says.
    #[test]
    fn occluded_window_suppresses_blink_even_with_a_stale_blink_eligible_cache() {
        let stale_cache_says_blink = CursorBlinkState {
            visible: true,
            style: CursorStyle::BlinkingBlock,
            at_live_viewport: true,
        };
        assert!(
            cursor_blink_state_wants_blink(&stale_cache_says_blink),
            "test setup: the cache alone must read as blink-eligible"
        );
        assert!(
            !cursor_blink_focus_gate(Some(1_u8), Some(1_u8), 1_u8, true),
            "occlusion must veto blink regardless of a stale blink-eligible cache"
        );
    }

    /// The `cursor-stop-blinking-after` idle gate (`tick_cursor_blink`'s
    /// settle-solid branch): elapses only once the full configured window has
    /// passed since the last activity, and `0` — the Ghostty-parity value —
    /// must never elapse no matter how stale the activity timestamp is.
    #[test]
    fn cursor_blink_idle_elapses_after_configured_window_and_never_for_zero() {
        let activity = Instant::now();

        assert!(
            !cursor_blink_idle_elapsed(10, activity, activity + Duration::from_secs(9)),
            "must keep blinking strictly inside the idle window"
        );
        assert!(
            cursor_blink_idle_elapsed(10, activity, activity + Duration::from_secs(10)),
            "must settle solid once the idle window fully elapses"
        );
        assert!(cursor_blink_idle_elapsed(
            10,
            activity,
            activity + Duration::from_secs(3600)
        ));
        assert!(
            !cursor_blink_idle_elapsed(0, activity, activity + Duration::from_secs(3600)),
            "0 = never stop (Ghostty parity), regardless of idle time"
        );
    }

    /// Fresh activity restarts the idle clock: a timestamp at (or absurdly,
    /// after) `now` must read as not-elapsed — this is what a keypress or
    /// focused-surface pty output relies on to resume blinking.
    #[test]
    fn cursor_blink_idle_restarts_from_fresh_activity() {
        let now = Instant::now();
        assert!(!cursor_blink_idle_elapsed(10, now, now));
        assert!(
            !cursor_blink_idle_elapsed(10, now + Duration::from_secs(5), now),
            "an activity timestamp ahead of now must saturate, not underflow"
        );
    }

    /// IME composition events feed the same idle clock a raw keypress does
    /// (`on_ime_event` calls `reset_cursor_blink_phase` for these): `Preedit`
    /// updates and `Commit`s are typing — a CJK composition paused past the
    /// `cursor-stop-blinking-after` window must not freeze the cursor solid
    /// mid-preedit. `Enabled`/`Disabled` flip programmatically on focus
    /// changes and must not count.
    #[test]
    fn cursor_blink_ime_preedit_and_commit_count_as_activity() {
        use winit::event::Ime;
        assert!(super::ime_event_is_cursor_blink_activity(&Ime::Preedit(
            "か".to_string(),
            Some((0, 3)),
        )));
        assert!(
            super::ime_event_is_cursor_blink_activity(&Ime::Preedit(String::new(), None)),
            "cancelling a composition (empty preedit) is still a user action"
        );
        assert!(super::ime_event_is_cursor_blink_activity(&Ime::Commit(
            "漢字".to_string()
        )));
        assert!(!super::ime_event_is_cursor_blink_activity(&Ime::Enabled));
        assert!(!super::ime_event_is_cursor_blink_activity(&Ime::Disabled));
    }

    #[test]
    fn cursor_blink_focus_gate_requires_real_os_focus_and_visibility() {
        assert!(cursor_blink_focus_gate(Some(1_u8), Some(1_u8), 1_u8, false));
        assert!(
            !cursor_blink_focus_gate(Some(1_u8), None, 1_u8, false),
            "sticky focus alone must not keep cursor blink armed while the app is backgrounded"
        );
        assert!(!cursor_blink_focus_gate(
            Some(1_u8),
            Some(2_u8),
            1_u8,
            false
        ));
        assert!(!cursor_blink_focus_gate(Some(1_u8), Some(1_u8), 1_u8, true));
        assert!(!cursor_blink_focus_gate(None, Some(1_u8), 1_u8, false));
    }

    #[test]
    fn live_wallpaper_timer_arms_waits_and_rotates_one_step_when_due() {
        let now = Instant::now();
        let interval = Duration::from_secs(5);

        let (deadline, rotate) = live_wallpaper_timer_step(None, now, interval, true, true);
        assert_eq!(deadline, Some(now + interval));
        assert!(!rotate);

        let (deadline, rotate) =
            live_wallpaper_timer_step(deadline, now + Duration::from_secs(4), interval, true, true);
        assert_eq!(deadline, Some(now + interval));
        assert!(!rotate);

        let (deadline, rotate) =
            live_wallpaper_timer_step(deadline, now + interval, interval, true, true);
        assert_eq!(deadline, Some(now + interval + interval));
        assert!(rotate);
    }

    #[test]
    fn live_wallpaper_timer_does_not_catch_up_after_background_pause() {
        let now = Instant::now();
        let interval = Duration::from_secs(5);
        let (deadline, rotate) = live_wallpaper_timer_step(None, now, interval, true, true);
        assert_eq!(deadline, Some(now + interval));
        assert!(!rotate);

        let paused = now + Duration::from_secs(20);
        let (deadline, rotate) = live_wallpaper_timer_step(deadline, paused, interval, false, true);
        assert_eq!(deadline, None);
        assert!(!rotate);

        let (deadline, rotate) = live_wallpaper_timer_step(None, paused, interval, true, true);
        assert_eq!(deadline, Some(paused + interval));
        assert!(
            !rotate,
            "resume must arm a fresh interval instead of replaying missed rotations"
        );
    }

    #[test]
    fn live_wallpaper_timer_disarms_without_rotation_work() {
        let now = Instant::now();
        let interval = Duration::from_secs(5);
        let stale_deadline = Some(now - Duration::from_secs(5));

        let (deadline, rotate) =
            live_wallpaper_timer_step(stale_deadline, now, interval, true, false);
        assert_eq!(deadline, None);
        assert!(!rotate);
    }

    #[test]
    fn live_wallpaper_fade_progress_clamps_and_completes() {
        let now = Instant::now();
        let duration = LIVE_WALLPAPER_FADE_DURATION;
        assert_eq!(duration, Duration::from_secs(2));

        assert_eq!(
            live_wallpaper_fade_progress(now, now - Duration::from_millis(10), duration),
            (0.0, false)
        );
        let (mid, done) = live_wallpaper_fade_progress(now, now + duration / 2, duration);
        assert!(
            (mid - 0.5).abs() < 0.001,
            "smoothstep midpoint should be 0.5: {mid}"
        );
        assert!(!done);
        assert_eq!(
            live_wallpaper_fade_progress(now, now + duration, duration),
            (1.0, true)
        );
        assert_eq!(
            live_wallpaper_fade_progress(now, now, Duration::ZERO),
            (1.0, true)
        );
    }

    /// A tween runs, then finishes exactly once, and an idle window asks
    /// for nothing: no frame and no wake-up once the tween is cleared.
    #[test]
    fn split_zoom_tick_runs_finishes_then_goes_idle() {
        let t0 = Instant::now();
        let anim = SplitZoomAnim::zoom_in(PaneId::new(1), t0);
        assert_eq!(
            split_zoom_tick(Some(anim), t0),
            SplitZoomTick::Running {
                end: t0 + DUR_SPLIT_ZOOM
            }
        );
        assert_eq!(
            split_zoom_tick(Some(anim), t0 + DUR_SPLIT_ZOOM - Duration::from_millis(1)),
            SplitZoomTick::Running {
                end: t0 + DUR_SPLIT_ZOOM
            }
        );
        assert_eq!(
            split_zoom_tick(Some(anim), t0 + DUR_SPLIT_ZOOM),
            SplitZoomTick::Finish
        );
        // The tick clears the tween on `Finish`; from then on nothing is due.
        assert_eq!(
            split_zoom_tick(None, t0 + DUR_SPLIT_ZOOM),
            SplitZoomTick::Idle
        );
    }

    /// A reversal right at the start has nothing to travel back: it is due
    /// at once rather than holding the window in the frame loop.
    #[test]
    fn split_zoom_tick_finishes_a_zero_length_reversal_at_once() {
        let t0 = Instant::now();
        let back = SplitZoomAnim::zoom_in(PaneId::new(1), t0).reversed(t0);
        assert_eq!(split_zoom_tick(Some(back), t0), SplitZoomTick::Finish);
    }

    /// PR review: a pointer that came to rest on the zooming pane mid-tween
    /// mapped its cell through the clip origin of that moment; once the
    /// tween ends the grid sits at the content rect's origin, so the cell
    /// under the pointer differs and the finish must resolve it again.
    #[test]
    fn finishing_a_zoom_re_resolves_a_pointer_at_rest() {
        use crate::split_tree::{Rect, pane_mapping_rect, zoom_frame};
        let pane = PaneId::new(1);
        let (tile, bounds) = (Rect::new(400, 0, 400, 600), Rect::new(0, 0, 800, 600));
        let t0 = Instant::now();
        let anim = SplitZoomAnim::zoom_in(pane, t0);
        let mid = zoom_frame(&anim, tile, bounds, t0 + DUR_SPLIT_ZOOM / 4);
        let col = |rect: Rect| (500 - rect.x) / 10;
        assert_ne!(col(pane_mapping_rect(pane, bounds, &mid)), col(bounds));
        let end = t0 + DUR_SPLIT_ZOOM;
        assert!(zoom_finish_reresolves_pointer(
            split_zoom_tick(Some(anim), end),
            true
        ));
        assert!(!zoom_finish_reresolves_pointer(
            split_zoom_tick(Some(anim), end),
            false
        ));
        assert!(!zoom_finish_reresolves_pointer(
            split_zoom_tick(Some(anim), t0),
            true
        ));
        assert!(!zoom_finish_reresolves_pointer(
            split_zoom_tick(None, end),
            true
        ));
    }
}
