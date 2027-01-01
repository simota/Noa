//! winit event-loop glue — the [`ApplicationHandler`] impl plus the
//! `on_*` window/mouse/IME handlers it dispatches to.

use super::applescript::{
    closes_held_pane_exempt, ime_event_types_text, swallow_held_pane_close_key,
};
use super::*;
use winit::platform::modifier_supplement::KeyEventExtModifierSupplement;

fn input_modifiers_for_window(
    _shared: winit::keyboard::ModifiersState,
    window: winit::keyboard::ModifiersState,
) -> winit::keyboard::ModifiersState {
    window
}

fn shared_modifiers_after_window_update(
    shared: ModifiersState,
    window: ModifiersState,
    is_input_target: bool,
) -> ModifiersState {
    if is_input_target { window } else { shared }
}

fn shared_modifiers_after_focus_loss(
    shared: ModifiersState,
    was_input_target: bool,
) -> ModifiersState {
    if was_input_target {
        ModifiersState::empty()
    } else {
        shared
    }
}

/// The app-level OS focus after `window_id` reports `Focused(false)`. When
/// macOS switches between two of our own windows the incoming window's
/// `Focused(true)` can land first and already repoint `os_focused`; the
/// outgoing window's loss must then leave it alone. Every consumer that
/// needs "is this *app* still frontmost" (Secure Keyboard Entry above all)
/// derives it from this result, never from the per-window boolean.
fn os_focused_after_focus_loss(
    os_focused: Option<WindowId>,
    window_id: WindowId,
) -> Option<WindowId> {
    if os_focused == Some(window_id) {
        None
    } else {
        os_focused
    }
}

/// The pane a button event routes to: the pane holding the live left-button
/// capture first, then the pane under the pointer, then the focused pane
/// (for events with no pointer position at all).
fn mouse_gesture_pane(
    captured: Option<PaneId>,
    hovered: Option<PaneId>,
    focused: PaneId,
) -> PaneId {
    captured.or(hovered).unwrap_or(focused)
}

/// Whether a real (unscripted) button or wheel event re-resolves the pointer
/// before it routes: the pane under it changed since the last motion, or a
/// split zoom tween is sliding panes and content under a pointer at rest, so
/// the pane and cell that motion cached no longer match what is drawn there.
fn pointer_needs_reresolve(scripted: bool, hover_changed: bool, zoom_tween_live: bool) -> bool {
    !scripted && (hover_changed || zoom_tween_live)
}

/// Whether a press's own focus step moved the pane layout under a pointer at
/// rest, leaving the cell the press resolved before it stale. Focusing a
/// sibling still visible during a zoom-in tween re-zooms to it instantly,
/// which moves that pane's grid to the content rect's origin (split-zoom
/// "Pointer"). A scripted event names its cell and never re-resolves.
fn press_focus_moved_layout(
    scripted: bool,
    zoomed_before: Option<PaneId>,
    zoomed_after: Option<PaneId>,
) -> bool {
    !scripted && zoomed_before != zoomed_after
}

impl App {
    /// The pane a scripted mouse event being delivered in `state` names
    /// (agent-automation REQ-011). It outranks a live left-button capture
    /// and the pane under the pointer for motion, buttons and the wheel.
    fn script_target(&self, state: &WindowState) -> Option<PaneId> {
        self.script_mouse_pane
            .filter(|pane| state.contains_pane(*pane))
    }

    /// Focus the pane a button press landed on. When that focus re-zoomed
    /// the split layout, the pointer is resolved again so the press selects
    /// and reports the cell now drawn under it, not the one it hit before.
    fn focus_pane_for_press(&mut self, window_id: WindowId, pane_id: PaneId, scripted: bool) {
        let zoomed = |app: &Self| app.windows.get(&window_id).and_then(|tab| tab.zoomed);
        let before = zoomed(self);
        self.focus_pane(window_id, pane_id);
        if press_focus_moved_layout(scripted, before, zoomed(self))
            && let Some(position) = self
                .windows
                .get(&window_id)
                .and_then(|tab| tab.last_mouse_physical_position)
        {
            self.on_cursor_moved(window_id, position);
        }
    }

    /// Pane-dnd P1-1 remediation (`docs/specs/pane-dnd.md` L2(e)): re-resolve
    /// a pane-scoped `UserEvent`'s window at *receive* time rather than
    /// trusting the `window_id` baked into the message. The io thread's
    /// shared `io_window_id` cell (`current_card_target`,
    /// `io_thread/spawn.rs`) only changes what *future* sends see — a
    /// `Redraw`/`PtyExit`/`SessionDelta`/`Clipboard{Write,Read}`/`Notify`/
    /// `AutoApprove` event already sitting in the `EventLoopProxy`'s queue
    /// when a cross-tab move commits still carries the pre-move id, since
    /// that id is copied into the message the moment it's constructed.
    ///
    /// `PaneId` is process-global and never reused ([`PaneId::alloc`]), so at
    /// most one live `WindowState` can ever contain a given pane — falling
    /// back to a full scan when the event's own `window_id` no longer holds
    /// it is therefore unambiguous. Returns `None` only when the pane isn't
    /// live anywhere (it closed since the event was sent), which every call
    /// site already treats as a droppable stale event.
    pub(super) fn resolve_pane_window(
        &self,
        window_id: WindowId,
        pane_id: PaneId,
    ) -> Option<WindowId> {
        if self
            .windows
            .get(&window_id)
            .is_some_and(|state| state.contains_pane(pane_id))
        {
            return Some(window_id);
        }
        self.windows
            .iter()
            .find(|(_, state)| state.contains_pane(pane_id))
            .map(|(id, _)| *id)
    }

    /// Pure decision for a queued `UserEvent::SessionDelta` once its target
    /// pane's *current* window has been resolved via [`resolve_pane_window`]
    /// (P2-3, pane-dnd review round 4). `None` drops the delta outright;
    /// `Some` carries the delta to apply, re-targeted to `resolved`'s id when
    /// it differs from the id the delta already carries.
    ///
    /// The `None` case (the pane no longer lives *anywhere*) needs its own
    /// per-variant reasoning: [`SessionDelta::Remove`] is generated
    /// specifically to retire a dead card, so this is its ordinary path —
    /// dropping it would leave a ghost card behind forever (the same failure
    /// shape, in reverse, as the stale-id resurrection this whole function
    /// exists to prevent elsewhere). Every other variant describes still-live
    /// state for a pane that is now fully gone; applying any of them — with
    /// either the stale id or a guessed one — would only resurrect or mutate
    /// a ghost card, so those are dropped.
    fn resolved_session_delta(
        resolved: Option<WindowId>,
        original_id: crate::session_store::SessionCardId,
        delta: crate::session_store::SessionDelta,
    ) -> Option<crate::session_store::SessionDelta> {
        let original_window = WindowId::from(original_id.window_id.0);
        match resolved {
            Some(resolved) if resolved != original_window => {
                Some(delta.with_id(Self::session_card_id(resolved, original_id.pane_id)))
            }
            Some(_) => Some(delta),
            None => {
                matches!(delta, crate::session_store::SessionDelta::Remove { .. }).then_some(delta)
            }
        }
    }
}

impl ApplicationHandler<UserEvent> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        crate::startup_trace::mark("resumed");
        // Install the Apple Event handlers once, after `NSApp` finished
        // launching (applescript R-2/Amendment 3). Guarded by its own flag so a
        // later resume can't double-register, independent of the windows check.
        self.install_applescript_if_needed();
        self.install_ipc_server_if_needed();
        self.follow_remote_host_settings();
        self.follow_remote_viewer_settings();
        if !self.windows.is_empty() {
            return;
        }
        if !self.session_restore_attempted {
            self.session_restore_attempted = true;
            self.restore_session_if_enabled(event_loop);
        }
        // Restore may have found no session, an empty one, or failed every
        // spawn — always guarantee at least one window.
        if self.windows.is_empty()
            && let Err(err) = self.spawn_tab(event_loop, SpawnTarget::CurrentWindow)
        {
            // No window exists and the fallback spawn also failed: the app
            // would otherwise sit invisible with zero windows and never
            // become reachable. Fail loudly and exit rather than hang.
            log::error!("failed to spawn initial window: {err:#}");
            eprintln!("noa: failed to spawn initial window: {err:#}");
            event_loop.exit();
        }
    }

    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        let remote_host = self.remote_host.quit();
        let remote_viewer = self.remote_viewer.quit();
        // Release Secure Keyboard Entry if we still hold it, so the process
        // never leaves the process-global switch enabled for the rest of the
        // system after quitting.
        self.secure_input
            .disable_for_exit(&mut crate::secure_input::CarbonSecureInput);
        // Clean-quit (cmd+Q) path: windows are still live here, so capture the
        // freshest topology/cwd/focus. The all-windows-closed path leaves the
        // last file written by `persist_session` intact (this is a no-op when
        // `windows` is empty), matching "restore the last session".
        // Capture before `persist_session`: the topology document records each
        // pane's snapshot key, and a key is minted here for panes that have
        // not been checkpointed yet.
        self.capture_scrollback_snapshots(false);
        self.persist_session();
        self.shutdown_remote_requests();
        remote_host.wait();
        remote_viewer.wait();
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::AppCommand(command) => {
                // Only the native menus send this, and they produce no winit
                // input event for the idle clock to see.
                self.note_user_activity();
                self.handle_app_command(event_loop, command, CommandOrigin::App)
            }
            UserEvent::ToggleQuickTerminal => self.toggle_quick_terminal(event_loop),
            UserEvent::SessionDelta(delta) => {
                // P1-1/P2-3: re-target a delta queued before a cross-tab move
                // committed, or drop one whose pane has since closed entirely
                // — see `resolved_session_delta`.
                let original_id = delta.id();
                let resolved = self.resolve_pane_window(
                    WindowId::from(original_id.window_id.0),
                    original_id.pane_id,
                );
                let Some(delta) = Self::resolved_session_delta(resolved, original_id, delta) else {
                    return;
                };
                if let crate::session_store::SessionDelta::Bell { id } = &delta {
                    let window_id = WindowId::from(id.window_id.0);
                    if self.windows.contains_key(&window_id)
                        && self.posts_notices_of(*id)
                        && crate::notification::should_ring_audible_bell(
                            self.config.audible_bell,
                            self.config.audible_bell_when_unfocused,
                            self.os_focused,
                            window_id,
                        )
                    {
                        crate::notification::beep();
                        if self.config.audible_bell_dock_bounce
                            && crate::notification::should_notify(self.os_focused, window_id)
                            && !self.agent_bell_will_bounce_dock(*id)
                        {
                            self.request_window_attention(window_id);
                        }
                    }
                    // `visual-bell`: BEL flashes its window briefly (the
                    // desktop notification is suppressed for the focused
                    // window, so this is the visible cue there).
                    if self.config.visual_bell
                        && let Some(state) = self.windows.get_mut(&window_id)
                    {
                        state.bell_flash_until = Some(Instant::now() + BELL_FLASH_DURATION);
                        state.window.request_redraw();
                    }
                }
                self.apply_session_delta(delta)
            }
            UserEvent::AutoApprove {
                id,
                signature,
                region_hash,
                disable_after,
            } => {
                // P1-1: rebuild `id` against the pane's current window before
                // dispatching, same rationale as the `SessionDelta` arm above.
                let id = match self.resolve_pane_window(WindowId::from(id.window_id.0), id.pane_id)
                {
                    Some(resolved) => Self::session_card_id(resolved, id.pane_id),
                    None => id,
                };
                self.handle_auto_approve(id, signature, region_hash, disable_after)
            }
            UserEvent::ClipboardWrite {
                window_id,
                pane_id,
                text,
            } => {
                // P1-1: a stale `window_id` must not drop a still-live pane's
                // OSC 52 write just because it moved tabs after this event was
                // queued.
                let Some(window_id) = self.resolve_pane_window(window_id, pane_id) else {
                    return;
                };
                match self.config.clipboard_write {
                    noa_config::ClipboardAccess::Allow => {
                        if let Err(err) = self.clipboard.set_text(&text) {
                            log::warn!("failed to write OSC 52 clipboard text: {err}");
                        }
                    }
                    noa_config::ClipboardAccess::Ask => {
                        self.prompt_clipboard_write(window_id, text)
                    }
                    // The grid drops writes when denied; a Deny here is a
                    // stale policy.
                    noa_config::ClipboardAccess::Deny => {}
                }
            }
            UserEvent::ClipboardRead {
                window_id,
                pane_id,
                target,
            } => {
                // P1-1: resolve to the pane's current window so a moved
                // pane's read prompt/fulfillment lands in the right tab.
                let Some(window_id) = self.resolve_pane_window(window_id, pane_id) else {
                    return;
                };
                match self.config.clipboard_read {
                    noa_config::ClipboardAccess::Allow => {
                        self.fulfill_clipboard_read(window_id, pane_id, &target);
                    }
                    noa_config::ClipboardAccess::Ask => {
                        self.prompt_clipboard_read(window_id, pane_id, target);
                    }
                    // The grid only queues reads when not denied; a Deny here
                    // would be a stale policy — ignore it.
                    noa_config::ClipboardAccess::Deny => {}
                }
            }
            UserEvent::KittyClipboard {
                window_id,
                pane_id,
                request,
            } => self.handle_kitty_clipboard(window_id, pane_id, request),
            UserEvent::WindowResizeRequest {
                window_id,
                pane_id,
                request,
            } => {
                if let Some(window_id) = self.resolve_pane_window(window_id, pane_id) {
                    self.handle_window_resize_request(window_id, request);
                }
            }
            UserEvent::ProgramResume {
                window_id,
                pane_id,
                reports,
            } => self.record_program_resumes(window_id, pane_id, reports),
            UserEvent::MouseShapeChanged(window_id, pane_id) => {
                if let Some(window_id) = self.resolve_pane_window(window_id, pane_id) {
                    self.update_cursor_icon(window_id);
                }
            }
            UserEvent::Notify {
                window_id,
                pane_id,
                title,
                body,
            } => {
                // P1-1: resolve to the pane's current window — both the
                // focus check below and the Attention delta's card id must
                // agree with where the pane actually lives now.
                let Some(window_id) = self.resolve_pane_window(window_id, pane_id) else {
                    return;
                };
                let id = Self::session_card_id(window_id, pane_id);
                if self.posts_notices_of(id)
                    && crate::notification::should_notify(self.os_focused, window_id)
                {
                    let title = crate::notification::title_from(
                        self.mirror_device(window_id),
                        title.as_deref(),
                    );
                    crate::notification::post_notification(title.as_deref(), &body);
                    // macOS's post already bounced the Dock; elsewhere mark
                    // the window urgent so the taskbar/dock highlights it.
                    #[cfg(not(target_os = "macos"))]
                    self.request_window_attention(window_id);
                }
                // Desktop alerts are window-scoped; unread state is pane-scoped.
                self.apply_session_delta(crate::session_store::SessionDelta::Attention { id });
            }
            UserEvent::TextPanelInput {
                window_id,
                pane_id,
                process,
                text,
                paste,
            } => {
                self.handle_text_panel_input(window_id, pane_id, process, text, paste);
            }
            UserEvent::TextPanelReturn { window_id, pane_id } => {
                self.return_from_text_panel(window_id, pane_id)
            }
            UserEvent::FilePreview {
                window_id,
                pane_id,
                title,
                text,
            } => self.show_file_preview(window_id, pane_id, title, text),
            UserEvent::TextReady => self.finish_text_work(event_loop),
            UserEvent::SearchUpdated(window_id, pane_id) => {
                if let Some(window_id) = self.resolve_pane_window(window_id, pane_id)
                    && let Some(state) = self.windows.get(&window_id)
                {
                    state.window.request_redraw();
                }
            }
            UserEvent::Redraw(window_id, pane_id) => {
                #[cfg(target_os = "macos")]
                if let Some(panel) = &self.text_panel {
                    panel.note_output(pane_id);
                }
                // P1-1/P1-2: resolve to the pane's current window. This is
                // also what neutralizes a `Remote`-transport pane's
                // `WinitConnectionNotifier`, which bakes in its `window_id`
                // at attach time and is never re-pointed on a cross-tab move
                // (see `App::move_pane_to_tab_at`'s doc comment) — every Redraw
                // it sends is re-targeted right here regardless.
                let Some(window_id) = self.resolve_pane_window(window_id, pane_id) else {
                    return;
                };
                self.note_idle_ember_output(window_id, pane_id);
                // Every pty-driven redraw pushes the post-burst memory trim
                // out; it fires once, MEMORY_TRIM_QUIESCENCE after the burst.
                self.arm_memory_trim();
                // Output means this pane's record is stale; the next idle
                // checkpoint re-captures it.
                self.mark_scrollback_dirty(window_id, pane_id);
                // Pty output on the focused surface is activity for the
                // `cursor-stop-blinking-after` idle stop: it restarts the
                // idle clock (resuming blink if it had settled solid)
                // without snapping the blink phase like a keypress does.
                if self.focused == Some(window_id)
                    && self
                        .windows
                        .get(&window_id)
                        .is_some_and(|state| state.focused_pane == pane_id)
                {
                    self.note_cursor_blink_activity();
                }
                self.refresh_remote_session_card(window_id, pane_id);
                let pane_state = self
                    .windows
                    .get(&window_id)
                    .map(|state| (state.contains_pane(pane_id), state.occluded));
                if pane_state.is_some_and(|(pane_exists, _)| pane_exists) {
                    self.mark_overview_tile_dirty(OverviewTileId::new(window_id, pane_id));
                }
                let pane_decision = pane_user_event_redraw_decision(pane_state);
                let overview_decision = self.overview_redraw_decision_for_pane(window_id, pane_id);

                if pane_decision == TargetedRedrawDecision::Request
                    && let Some(state) = self.windows.get(&window_id)
                {
                    state.window.request_redraw();
                } else if pane_decision == TargetedRedrawDecision::Suppress {
                    // The window is occluded, so the request above is dropped —
                    // this pty output would otherwise sit invisible until the
                    // window reveals, at which point a long-hidden busy pane
                    // forces a full pane-cache rebuild synchronously (the
                    // tab-switch stall). Mark it dirty and let the GLOBAL
                    // (not per-window — see `background_refresh_selection`)
                    // throttle decide whether — and which occluded window's —
                    // cache gets opportunistically refreshed right now.
                    self.dirty_occluded_windows.insert(window_id);
                    // Re-assert the tab title now, decoupled from the throttled
                    // pane-cache rebuild below: the title update is cheap (brief
                    // terminal lock + string build + a diff-guarded set_title),
                    // so an occluded tab's label must not wait for its turn in
                    // the once-per-interval, one-window-at-a-time refresh
                    // selection (which an idle or occlusion-flapped tab may
                    // never win) — keep-occluded-tab-titles-fresh.
                    self.refresh_window_title(window_id);
                    self.maybe_background_refresh_pane_cache();
                }
                if overview_decision == TargetedRedrawDecision::Request {
                    self.request_overview_redraw();
                }
            }
            UserEvent::AppleScript => self.drain_applescript_actions(event_loop),
            UserEvent::IpcAction { request_id } => self.handle_ipc_action(event_loop, request_id),
            UserEvent::RemoteRequestCompleted { request_id } => {
                self.handle_remote_request_completed(event_loop, request_id)
            }
            UserEvent::RemoteListIsOld { window_id, pane_id } => {
                self.read_the_remote_list_again(event_loop, window_id, pane_id)
            }
            UserEvent::RemoteHost(event) => self.on_remote_host_event(event),
            UserEvent::RemoteViewer(event) => self.on_remote_viewer_event(event),
            UserEvent::HostFile(event) => self.on_host_file_event(event),
            UserEvent::MirrorHeard => self.on_mirror_heard(event_loop),
            UserEvent::HostTransferEnded {
                window_id,
                pane_id,
                transfer,
                outcome,
            } => self.on_host_transfer_ended(window_id, pane_id, transfer, outcome),
            UserEvent::RemoteDevices(event) => self.on_remote_devices_event(event),
            UserEvent::HelperProgramFailed(message) => self.show_error_toast(message),
            UserEvent::EmberApprove(id) => {
                // No dialog left on the screen to answer: show the pane.
                if !self.approve_pane(id) {
                    #[cfg(target_os = "macos")]
                    self.ember_jump(id);
                }
            }
            UserEvent::PermissionPanelApprove(id, question) => {
                #[cfg(target_os = "macos")]
                self.permission_panel_approve(id, question);
                #[cfg(not(target_os = "macos"))]
                let _ = (id, question);
            }
            UserEvent::PermissionPanelJump(id) => {
                #[cfg(target_os = "macos")]
                self.jump_to_pane(id);
                #[cfg(not(target_os = "macos"))]
                let _ = id;
            }
            UserEvent::PermissionPanelClosed =>
            {
                #[cfg(target_os = "macos")]
                self.permission_panel_closed()
            }
            UserEvent::SidebarFocusCard(id) => self.focus_session_card(id),
            UserEvent::OverviewTilePressed(tab) => {
                #[cfg(target_os = "macos")]
                self.press_overview_tile(tab);
                #[cfg(not(target_os = "macos"))]
                let _ = tab;
            }
            UserEvent::EmberJump(id) => {
                #[cfg(target_os = "macos")]
                self.ember_jump(id);
                #[cfg(not(target_os = "macos"))]
                let _ = id;
            }
            UserEvent::RestoreFocus { window_id } => {
                let target_exists = self.windows.contains_key(&window_id);
                if should_apply_deferred_focus_restore(window_id, self.focused, target_exists)
                    && let Some(window) = self.windows.get_mut(&window_id).map(|state| {
                        // Defensive twin of the `Focused(false)` reset: the
                        // tab-close teardown can eat Cmd-up. Keep the app and
                        // this winit view's cache aligned before restoring it.
                        state.modifiers = ModifiersState::empty();
                        state.window.clone()
                    })
                {
                    self.modifiers = ModifiersState::empty();
                    // The target may sit behind another tab of a shared
                    // OS window.
                    self.focus_tab(window_id);
                    // AppKit's native-tab teardown drops first responder off
                    // winit's content view, so `focus_window` (already-key
                    // window) leaves `KeyboardInput` dead. Re-target first
                    // responder at the content view, then discard any stale
                    // marked text by toggling IME off/on (same clear the
                    // `Focused(false)` path uses).
                    #[cfg(target_os = "macos")]
                    {
                        crate::macos_window::focus_content_view(&window);
                        window.set_ime_allowed(false);
                        window.set_ime_allowed(true);
                    }
                    // The promoted tab's title only refreshes inside a redraw;
                    // when close_tab's deferred restore promotes an already-
                    // visible window (no `Occluded(false)` to trigger one), ask
                    // for a redraw so the newly-focused pane's title replaces
                    // the closed tab's (tab-close title-freeze fix).
                    //
                    // Clear the applied-title mirror first: the promoted tab's
                    // resolved title usually equals its own mirror (steady
                    // state), so `refresh_window_title`'s `tab_title_update`
                    // diff would skip `set_title` and leave the shared native
                    // titlebar showing the just-closed tab's title. Zeroing the
                    // mirror forces the next refresh to re-assert unconditionally.
                    if let Some(state) = self.windows.get_mut(&window_id) {
                        state.title.clear();
                    }
                    window.request_redraw();
                }
            }
            UserEvent::PathProbe {
                generation,
                path,
                exists,
            } => {
                // A mismatched generation is a superseded straggler (a newer
                // probe answered first, or the cache was cleared): recording
                // it would overwrite the fresher answer.
                if let Some(entry) = self.path_probe_cache.get_mut(&path)
                    && entry.in_flight == Some(generation)
                {
                    entry.answer = Some(exists);
                    entry.at = std::time::Instant::now();
                    entry.in_flight = None;
                    // Re-sync every window that hovered this path while the
                    // probe was in flight, so it underlines (and the cursor
                    // switches) without the mouse having to move again — but
                    // skip any waiter when a *different* window holds the
                    // current hover: syncing a stale waiter would see no
                    // target there and clear that live hover.
                    for waiter in std::mem::take(&mut entry.waiters) {
                        if self
                            .hovered_link
                            .is_none_or(|(hovered, _)| hovered == waiter)
                        {
                            self.sync_hover_link(waiter);
                        }
                    }
                }
            }
            UserEvent::PtyExit(window_id, pane_id, exit) => {
                // P1-1: resolve to the pane's current window so a pty exit
                // racing a cross-tab move closes the right tab's pane instead
                // of silently no-oping against the old (still-live) window.
                let Some(window_id) = self.resolve_pane_window(window_id, pane_id) else {
                    return;
                };
                self.on_child_exit(event_loop, window_id, pane_id, exit);
            }
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: WindowEvent,
    ) {
        self.on_window_event(event_loop, window_id, event);
        // Before the next key reaches winit: a modal this event opened or
        // closed must not inherit a held lead surrogate.
        #[cfg(target_os = "macos")]
        self.sync_ime_input_target(self.tab_hosts.get(&window_id).copied().unwrap_or(window_id));
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        #[cfg(target_os = "macos")]
        self.install_macos_menu_if_needed();
        #[cfg(target_os = "macos")]
        self.sync_macos_close_menu_label();
        self.install_global_hotkey_if_needed();
        let native_mirror_close_deadline = self.tick_native_mirror_closes(event_loop);
        // Keep the AppleScript snapshot fresh for synchronous property reads
        // (a no-op when the bridge was never installed).
        self.sync_applescript_snapshot();
        // Menus, IPC and scripts open modals outside a window event.
        #[cfg(target_os = "macos")]
        for window_id in self.windows.keys().copied().collect::<Vec<_>>() {
            self.sync_ime_input_target(window_id);
        }
        // Keep each tab's accessibility elements on its pane layout (a
        // lock-free no-op unless a split, close, focus or resize moved it).
        self.sync_accessibility();
        #[cfg(target_os = "macos")]
        if std::mem::take(&mut self.sidebar_ax_dirty) {
            self.sync_sidebar_accessibility();
        }
        // Keep the noa-ipc read snapshot fresh (a no-op when the server was
        // never started).
        self.sync_ipc_snapshot();
        #[cfg(target_os = "macos")]
        self.sync_ember();
        // Each tick reports its own next wake-up instead of setting
        // `ControlFlow` directly, so a `WaitUntil` from one can't clobber a
        // more urgent one from the others — this pass sets it exactly once,
        // at the earliest across them.
        let blink_deadline = self.tick_cursor_blink();
        let resize_throttle_deadline = self.tick_resize_throttle();
        #[cfg(target_os = "macos")]
        let native_tab_title_deadline = self.tick_native_tab_titles();
        // Off-macOS `native_tab_title_flush_deadline` doesn't exist (the
        // native-tab-title quirk is macOS-only), so this tick never has
        // anything to report there — keep the aggregation array below
        // cross-platform rather than cfg-splitting it too.
        #[cfg(not(target_os = "macos"))]
        let native_tab_title_deadline: Option<Instant> = None;
        let overview_deadline = self.tick_overview_backlog();
        let quick_terminal_deadline = self.tick_quick_terminal();
        let sidebar_clock_deadline = self.tick_sidebar_clock();
        let sidebar_autosort_deadline = self.tick_sidebar_autosort();
        let transient_overlay_deadline = self.tick_transient_overlays();
        let theme_settings_deadline = self.tick_theme_settings_debounce();
        let config_watch_deadline = self.tick_config_watch();
        let idle_ember_deadline = self.tick_idle_ember();
        let live_wallpaper_deadline = self.tick_live_wallpaper();
        let kitty_anim_deadline = self.tick_kitty_animations();
        let memory_trim_deadline = self.tick_memory_trim();
        let bg_refresh_wake_deadline = self.tick_bg_refresh_wake();
        let scrollback_checkpoint_deadline = self.tick_scrollback_checkpoint();
        let split_zoom_deadline = self.tick_split_zoom_anims();
        #[cfg(target_os = "macos")]
        let permission_panel_deadline = self.tick_permission_panel();
        #[cfg(not(target_os = "macos"))]
        let permission_panel_deadline: Option<Instant> = None;
        let held_remote_request_deadline = self.tick_held_remote_requests();
        let remote_layout_deadline = self.sync_remote_layout();
        let mirror_divider_deadline = self.tick_mirror_dividers();
        let host_transfer_deadline = self.tick_host_transfers();
        let deadline = [
            blink_deadline,
            resize_throttle_deadline,
            native_tab_title_deadline,
            overview_deadline,
            quick_terminal_deadline,
            sidebar_clock_deadline,
            sidebar_autosort_deadline,
            transient_overlay_deadline,
            theme_settings_deadline,
            config_watch_deadline,
            idle_ember_deadline,
            live_wallpaper_deadline,
            kitty_anim_deadline,
            memory_trim_deadline,
            bg_refresh_wake_deadline,
            scrollback_checkpoint_deadline,
            split_zoom_deadline,
            permission_panel_deadline,
            held_remote_request_deadline,
            remote_layout_deadline,
            native_mirror_close_deadline,
            mirror_divider_deadline,
            host_transfer_deadline,
        ]
        .into_iter()
        .flatten()
        .min();
        event_loop.set_control_flow(match deadline {
            Some(deadline) => ControlFlow::WaitUntil(deadline),
            None => ControlFlow::Wait,
        });
    }
}

impl App {
    /// End a composition `window_id` has open, in a modal or its focused
    /// pane, as it stops getting the keys: on a focus loss, or as it goes
    /// behind another tab of its OS window. Left open, it keeps
    /// `keyboard_preedit_should_swallow_key` swallowing every key once the
    /// keys return, until the IME happens to emit another event — same
    /// failure shape `focus_switch_plan` guards against for intra-window pane
    /// switches — and its marked text would commit into the tab in front.
    pub(super) fn drop_ime_composition(&mut self, window_id: WindowId) {
        let modal_had_preedit = self
            .modal_preedit
            .as_ref()
            .is_some_and(|preedit| preedit.window_id == window_id);
        if modal_had_preedit {
            self.modal_preedit = None;
        }
        if let Some(state) = self.windows.get_mut(&window_id) {
            let mut had_preedit = modal_had_preedit;
            if let Some(surface) = state.focused_surface_mut()
                && surface.ime_state.preedit_active()
            {
                had_preedit = true;
                surface.ime_state.commit_preedit();
                surface.auto_approve_guards.lock().ime_preedit_active = false;
            }
            // The OS-level composition session survives the local clear (see
            // focus_pane); toggling IME off/on discards the marked text so
            // refocus starts clean instead of replaying the stale
            // composition. On macOS it also drops a Unicode Hex Input lead
            // surrogate, which waits with no preedit and would pair with a
            // trail typed into the tab brought forward.
            split_ops::reset_ime_for_focus_switch(&state.window, had_preedit);
        }
    }

    fn on_window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: WindowEvent,
    ) {
        // An OS window may host several tabs (`linux_tabs`): its events
        // belong to the tab in front, and geometry changes reach the tabs
        // behind it too.
        let window_id = {
            let front = match self.tab_hosts.get(&window_id) {
                Some(front) => *front,
                // A tab keyed by the OS window it was moved out of: the old
                // window's late events (after its last tab closed) are not
                // the moved tab's.
                None if self
                    .windows
                    .get(&window_id)
                    .is_some_and(|state| state.window.id() != window_id) =>
                {
                    return;
                }
                None => window_id,
            };
            let background = || {
                self.tab_siblings(front)
                    .into_iter()
                    .filter(move |id| *id != front)
            };
            match &event {
                WindowEvent::Resized(size) => {
                    for tab in background().collect::<Vec<_>>() {
                        self.on_resize(tab, *size);
                    }
                }
                WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                    for tab in background().collect::<Vec<_>>() {
                        self.on_scale_factor_changed(tab, *scale_factor);
                    }
                }
                WindowEvent::Moved(_) => {
                    for tab in background().collect::<Vec<_>>() {
                        self.refresh_redraw_floor(tab);
                    }
                }
                _ => {}
            }
            front
        };
        if !self.windows.contains_key(&window_id) {
            return;
        }
        if let WindowEvent::ModifiersChanged(modifiers) = &event {
            let modifiers = modifiers.state();
            if let Some(state) = self.windows.get_mut(&window_id) {
                state.modifiers = modifiers;
            }
            self.modifiers = shared_modifiers_after_window_update(
                self.modifiers,
                modifiers,
                self.os_focused == Some(window_id),
            );
        }
        // `self.modifiers` is a dispatch scratch value, not an authoritative
        // global snapshot. Queued events from different windows can be
        // interleaved, so every modifier-consuming input must load the
        // originating window's event-time state before any interceptor runs.
        // In particular, Overview handles keyboard input before the normal
        // match below, and pointer handlers must not inherit modifiers from a
        // queued keyboard event belonging to another window.
        if matches!(
            &event,
            WindowEvent::KeyboardInput { .. }
                | WindowEvent::CursorMoved { .. }
                | WindowEvent::MouseInput { .. }
                | WindowEvent::MouseWheel { .. }
                | WindowEvent::TouchpadPressure { .. }
        ) {
            let window_modifiers = self
                .windows
                .get(&window_id)
                .map_or(ModifiersState::empty(), |state| state.modifiers);
            self.modifiers = input_modifiers_for_window(self.modifiers, window_modifiers);
        }
        if idle_ember::is_user_activity(&event) {
            self.note_user_activity();
        }
        // While the Session Overview overlay is visible, its host window's
        // redraws and input belong to the Overview; structural events
        // (resize, focus, occlusion, close) fall through to the normal
        // handling below.
        if self.overview_active_for(window_id)
            && self.overview_intercept_window_event(event_loop, &event)
        {
            return;
        }

        if super::ime_trace_enabled() {
            match &event {
                WindowEvent::Ime(ime) => eprintln!("[ime-trace] Ime: {ime:?}"),
                WindowEvent::KeyboardInput { event, .. } => eprintln!(
                    "[ime-trace] Key: state={:?} logical={:?} text={:?} repeat={}",
                    event.state, event.logical_key, event.text, event.repeat
                ),
                _ => {}
            }
        }

        match event {
            WindowEvent::CloseRequested if self.is_quick_terminal_window(window_id) => {
                // Closing the drop-down just hides it; it isn't a real tab.
                self.end_copy_mode_for_window(window_id);
                self.start_quick_terminal_hide();
            }
            WindowEvent::CloseRequested if self.is_scratch_terminal_window(window_id) => {
                self.destroy_scratch_terminal();
            }
            // The window's close button closes every tab it hosts; a native
            // macOS tab is its own window.
            WindowEvent::CloseRequested
                if self.window_tab_hosting(window_id) == Some(sidebar::TabHosting::Native) =>
            {
                self.request_close_native_tab(event_loop, window_id)
            }
            WindowEvent::CloseRequested => self.request_close_window_of(event_loop, window_id),
            WindowEvent::RedrawRequested => self.redraw(window_id),
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                self.mark_sidebar_ax_dirty();
                self.on_scale_factor_changed(window_id, scale_factor)
            }
            // A dragged-across-monitors window can land on a different
            // refresh rate without a scale-factor change (e.g. two Retina
            // displays at 60Hz and 120Hz) — re-derive the redraw floor here
            // too (FIX 1).
            WindowEvent::Moved(_) => self.refresh_redraw_floor(window_id),
            WindowEvent::Resized(size) => {
                if let Some(state) = self.windows.get_mut(&window_id) {
                    window_resize::acknowledge_window_resize(&mut state.vt_resize_pending, size);
                }
                self.end_copy_mode_for_window(window_id);
                self.close_context_menu(window_id);
                self.mark_sidebar_ax_dirty();
                self.on_resize(window_id, size);
            }
            WindowEvent::ThemeChanged(theme) => self.on_system_appearance_changed(theme),
            WindowEvent::Focused(true) => {
                self.focused = Some(window_id);
                self.os_focused = Some(window_id);
                self.modifiers = self
                    .windows
                    .get(&window_id)
                    .map_or(ModifiersState::empty(), |state| state.modifiers);
                self.end_copy_mode_if_focus_changed();
                if self.is_quick_terminal_window(window_id) {
                    self.mark_quick_terminal_focused(window_id);
                }
                if self.is_scratch_terminal_window(window_id) {
                    self.mark_scratch_terminal_focused(window_id);
                }
                self.unfocus_floats_in_sibling_tabs(window_id);
                self.adopt_window_floats(window_id);
                self.reset_cursor_blink_phase();
                // Another app's find bar may have changed the shared needle
                // (Ghostty rereads it when the app becomes active).
                if self
                    .search_prompt
                    .as_ref()
                    .is_some_and(|session| session.window_id == window_id)
                    && let Some(text) = crate::clipboard::find_text()
                {
                    self.sync_search_prompt_from_find_pasteboard(window_id, &text);
                }
                // Focus gain is the moment an externally edited config should
                // apply: expedite the (slow) watcher so the `about_to_wait`
                // pass right after this event stats the file immediately.
                self.expedite_config_watch();
                self.clear_focused_session_bell(window_id);
                // The native tab bar appears/disappears without a `Resized`
                // event (a full-size content view keeps `inner_size` fixed),
                // and every tab add/switch/close focuses the surviving
                // window — so re-derive the top chrome inset here. A no-op
                // when the layout is unchanged (same grid ⇒ no SIGWINCH).
                self.relayout_and_resize_window(window_id);
                self.report_focus_event(window_id, true);
                self.sync_macos_auto_approve_menu_state(window_id);
                self.secure_input
                    .on_focus_change(true, &mut crate::secure_input::CarbonSecureInput);
                if let Some(state) = self.windows.get(&window_id) {
                    state.window.request_redraw();
                }
            }
            WindowEvent::Focused(false) => {
                // Focus transitions can eat the modifier-up event — most
                // notably native-tab teardown on ⌘W, where the Cmd-release
                // `flagsChanged` lands on the torn-down view and never reaches
                // winit — leaving `self.modifiers` stuck holding SUPER. Stale
                // held modifiers then mis-resolve the next plain keypress as a
                // chord (a plain `f` → `cmd+f` → Search/Find). Clear on focus
                // loss; winit re-sends `ModifiersChanged` on the next real
                // modifier press, so nothing is lost.
                if let Some(state) = self.windows.get_mut(&window_id) {
                    state.modifiers = ModifiersState::empty();
                    state.key_modifiers.clear();
                }
                self.end_copy_mode_for_window(window_id);
                self.close_context_menu(window_id);
                // Only clear if this window is the one we recorded as focused —
                // when macOS switches between our own windows the incoming
                // `Focused(true)` may already have repointed `os_focused`, and
                // the outgoing window's `Focused(false)` must not undo it.
                let was_input_target = self.os_focused == Some(window_id);
                self.modifiers =
                    shared_modifiers_after_focus_loss(self.modifiers, was_input_target);
                self.os_focused = os_focused_after_focus_loss(self.os_focused, window_id);
                // A left-button gesture captured by one of this window's panes
                // can't complete once focus is gone (the release may never
                // arrive): drop it now so the pane isn't left "pressed".
                self.cancel_mouse_capture(window_id);
                self.finish_active_split_drag(window_id);
                self.finish_scrollbar_drag(window_id);
                self.interrupt_float_pointer(window_id, floating::DragInterrupt::FocusLost);
                // Cancel an in-flight overview pane drag when its host window
                // loses focus (Cmd-Tab / native tab switch mid-drag): the
                // eventual mouse-up may land elsewhere or never arrive, so the
                // drag must not survive the defocus.
                if self.overview_host() == Some(window_id) {
                    self.cancel_overview_pane_drag();
                }
                self.drop_ime_composition(window_id);
                self.report_focus_event(window_id, false);
                // Release Secure Keyboard Entry while backgrounded so it never
                // blocks key input to the rest of the system; a matching
                // `Focused(true)` restores it. The decision is made from the
                // *app-level* focus computed above, not this window's boolean:
                // when another of our windows already took focus (its
                // `Focused(true)` arrived first) the app is still frontmost
                // and the protection must stay up (N01).
                self.secure_input.on_focus_change(
                    self.os_focused.is_some(),
                    &mut crate::secure_input::CarbonSecureInput,
                );
                if let Some(state) = self.windows.get(&window_id) {
                    state.window.request_redraw();
                }
                if self.is_quick_terminal_window(window_id) {
                    self.maybe_autohide_quick_terminal();
                }
                if self.is_scratch_terminal_window(window_id) {
                    // R4-b: the popup's own focus loss destroys it outright
                    // (no autohide toggle — always on, unlike the quick
                    // terminal's `quick-terminal-autohide`).
                    self.maybe_autoclose_scratch_terminal(window_id);
                }
            }
            WindowEvent::Occluded(occluded) => {
                // The quick terminal intentionally starts off-screen and
                // slides on/off screen, so occlusion events would shrink its
                // surface to 1×1 mid-slide (RC2) and cause repaint churn. It
                // gates its own hidden-state redraws instead — see
                // `quick_terminal_redraw_suppressed`.
                if self.is_quick_terminal_window(window_id) {
                    return;
                }
                if occluded {
                    self.interrupt_float_pointer(window_id, floating::DragInterrupt::Occluded);
                    if floating::hide_unfocuses_float(floating::HideCause::Occluded) {
                        self.unfocus_float_on_tab_hide(window_id);
                    }
                }
                if !occluded {
                    // The tab now on screen holds its window's floats
                    // (floating-panes L2.3), also when it came forward
                    // without taking focus.
                    self.adopt_window_floats(window_id);
                    self.reset_cursor_blink_phase();
                    // NOA_TAB_SWITCH_TRACE t0: begin the occlusion-reveal
                    // sample (see `tab_switch_trace` module docs).
                    crate::tab_switch_trace::on_reveal_start();
                }
                let gpu = self.gpu.as_ref();
                if let Some(state) = self.windows.get_mut(&window_id) {
                    state.occluded = occluded;
                    if occluded {
                        // A stashed reveal snapshot from a previous fast-path
                        // frame that never got its guaranteed follow-up
                        // redraw (e.g. re-occluded before winit delivered it)
                        // must not simply be dropped (kaizen cycle 5): its
                        // capturing read already consumed the terminal's row
                        // damage, so a later rebuild trusting `row_dirty`
                        // would see those rows as clean and never re-derive
                        // them — even though this pane's render cache never
                        // actually applied that content, leaving it stuck
                        // showing pre-capture output indefinitely if nothing
                        // else ever re-dirties those exact rows (e.g. a
                        // one-shot in-place TUI redraw with no further
                        // output). `invalidate_pane` sidesteps needing the
                        // stash's content at all: it forces this pane's next
                        // rebuild (whichever comes first — a real redraw's
                        // fresh terminal read, or a background refresh) to
                        // rebuild every row unconditionally, straight from
                        // the terminal's actual (still-correct) live content
                        // at that time, bypassing `row_dirty` entirely. Only
                        // needed for panes that actually had a stash — a
                        // pane with none is already consistent.
                        for (&pane_id, surface) in state.surfaces.iter_mut() {
                            if surface.pending_reveal_snapshot.take().is_some() {
                                state.renderer.invalidate_pane(render_pane_id(pane_id));
                            }
                        }
                    }
                    if let Some(gpu) = gpu {
                        let trace_configure_start = crate::tab_switch_trace::configure_start();
                        configure_wgpu_surface(
                            &state.surface,
                            &gpu.device,
                            &state.surface_config,
                            state.occluded,
                            &state.window,
                        );
                        crate::tab_switch_trace::on_surface_configured(trace_configure_start);
                    }
                }
                self.sync_pane_visibility(window_id);
                if !occluded {
                    // A reveal redraws with fresh terminal content, so any
                    // pending background-refresh candidacy is obsolete; keep
                    // dirty state scoped to a single occlusion cycle so a
                    // stale candidate can't consume a refresh slot later.
                    self.dirty_occluded_windows.remove(&window_id);
                    self.sync_current_background_image_to_window(window_id);
                    if let Some(state) = self.windows.get_mut(&window_id) {
                        // Tab-switch stall fix: let the next `redraw()` present
                        // whatever the renderer already has cached (kept warm
                        // by background refreshes while occluded) instead of
                        // forcing a full rebuild synchronously on this frame.
                        state.reveal_fast_path_pending = true;
                        state.window.request_redraw();
                    }
                }
            }
            WindowEvent::ModifiersChanged(mods) => {
                let _ = mods;
                // Cmd pressed/released with the mouse stationary must still
                // toggle the hover underline + pointer cursor.
                if self.os_focused == Some(window_id) {
                    self.sync_hover_link(window_id);
                }
            }
            WindowEvent::CursorLeft { .. } => self.on_cursor_left(window_id),
            WindowEvent::CursorMoved { position, .. } => self.on_cursor_moved(window_id, position),
            WindowEvent::MouseInput { state, button, .. } => {
                self.on_mouse_input(event_loop, window_id, state, button)
            }
            WindowEvent::MouseWheel { delta, .. } => self.on_mouse_wheel(window_id, delta),
            WindowEvent::TouchpadPressure { stage, .. } => {
                self.on_touchpad_pressure(window_id, stage)
            }
            WindowEvent::HoveredFile(path) => self.on_hovered_file(window_id, path),
            WindowEvent::HoveredFileCancelled => self.on_hovered_file_cancelled(window_id),
            WindowEvent::DroppedFile(path) => self.on_dropped_file(window_id, path),
            WindowEvent::Ime(event) => self.on_ime_event(event_loop, window_id, event),
            WindowEvent::KeyboardInput { event, .. } => {
                let pressed = event.state == ElementState::Pressed;
                // Pair before any modal/shortcut early return so every
                // release also retires the physical key's classification.
                let event_alt_sends_esc = !cfg!(target_os = "macos")
                    || event.text.as_deref().is_none_or(str::is_empty)
                    || event.text.as_deref() != event.text_with_all_modifiers();
                let alt_sends_esc =
                    self.windows
                        .get_mut(&window_id)
                        .map_or(event_alt_sends_esc, |state| {
                            state.key_modifiers.alt_sends_esc(
                                event.physical_key,
                                pressed,
                                event.repeat,
                                event_alt_sends_esc,
                            )
                        });
                if pressed {
                    // NOA_LATENCY_TRACE t0: winit key-event receipt, before
                    // any routing — this is the earliest app-side timestamp
                    // a keystroke has.
                    crate::latency_trace::on_key_pressed();
                }
                // The rest of a key that closed a held pane: its repeats and
                // release would otherwise land in the newly focused pane. A
                // fresh press means the release was lost (focus moved away).
                if swallow_held_pane_close_key(
                    &mut self.held_pane_close_keys,
                    event.physical_key,
                    pressed,
                    event.repeat,
                ) {
                    return;
                }
                if pressed
                    && self.copy_mode_key_repeat_is_suppressed(event.physical_key, event.repeat)
                {
                    return;
                }
                if pressed {
                    // Any keypress snaps the focused cursor back to its visible
                    // blink phase and restarts the interval, matching common
                    // terminal behavior (typing shouldn't leave the cursor
                    // stuck invisible mid-blink).
                    self.reset_cursor_blink_phase();
                }
                // Copy mode suppresses only releases paired with presses it
                // consumed. Unmatched releases continue to normal encoding;
                // the mode exits later only if that encoding produces actual
                // pty bytes. This runs before modal release swallowing so a
                // key that opened a modal cannot leave stale pairing state.
                if !pressed && self.handle_copy_mode_key_release(window_id, event.physical_key) {
                    return;
                }
                // IME composition and the modal UI layers (confirm dialog,
                // search prompt, command palette) fully own the keyboard while
                // active — they act on presses and swallow releases so nothing
                // leaks to keybinds or the pty. Only the Kitty keyboard
                // protocol (below) ever emits release events.
                let modal_preedit_owner =
                    self.modal_preedit.as_ref().map(|preedit| preedit.window_id);
                let pane_preedit_active = self
                    .windows
                    .get(&window_id)
                    .and_then(WindowState::focused_surface)
                    .is_some_and(|surface| surface.ime_state.preedit_active());
                if keyboard_preedit_should_swallow_key(
                    modal_preedit_owner,
                    window_id,
                    pane_preedit_active,
                ) {
                    return;
                }
                // An open right-click menu is the topmost layer: it takes
                // the keyboard until it is dismissed.
                if self.context_menu_open_in(window_id) {
                    if pressed {
                        self.handle_context_menu_key(event_loop, window_id, &event);
                    }
                    return;
                }
                // A confirmation dialog is fully modal — it sits ahead of
                // every other keyboard branch so nothing (search prompt,
                // palette, keybinds, pty) sees a key while it is up.
                if self
                    .confirm_dialog
                    .as_ref()
                    .is_some_and(|session| session.window_id == window_id)
                {
                    if pressed {
                        self.handle_confirm_dialog_key(event_loop, window_id, &event);
                    }
                    return;
                }
                if self
                    .remote_ui
                    .as_ref()
                    .is_some_and(|session| session.window_id == window_id)
                {
                    if pressed {
                        self.handle_remote_ui_key(event_loop, window_id, &event);
                    }
                    return;
                }
                if self
                    .send_selection_picker
                    .as_ref()
                    .is_some_and(|session| session.window_id == window_id)
                {
                    if pressed {
                        self.handle_send_selection_picker_key(window_id, &event);
                    }
                    return;
                }
                // The "Set Tab Title" prompt owns this window's keyboard
                // (tab-title REQ-TTL-NF-4): printable text edits the buffer,
                // Enter commits, Escape cancels — nothing leaks to keybinds
                // or the pty while it is up. Sits right below the confirm
                // dialog, mirroring `App::modal_ime_target`'s priority order.
                if self
                    .tab_title_prompt
                    .as_ref()
                    .is_some_and(|session| session.window_id == window_id)
                {
                    if pressed {
                        self.handle_tab_title_prompt_key(&event);
                    }
                    return;
                }
                if self
                    .search_prompt
                    .as_ref()
                    .is_some_and(|session| session.window_id == window_id)
                {
                    if pressed {
                        self.handle_search_prompt_key(event_loop, window_id, &event);
                    }
                    return;
                }
                // C2 (FM2): the palette branch sits exactly between the
                // search-prompt branch and keybind-resolve. Order is
                // load-bearing — IME-preedit → search_prompt → palette →
                // keybind-resolve. Because search_prompt is checked first a
                // palette cannot open while it is up (its keys are consumed
                // there); because this branch consumes every key while the
                // palette is open, nothing leaks to keybind-resolve or the
                // pty (modal).
                if self
                    .command_palette
                    .as_ref()
                    .is_some_and(|session| session.window_id == window_id)
                {
                    if pressed {
                        let copy_mode_was_active = self.copy_mode.is_some();
                        self.handle_command_palette_key(event_loop, window_id, &event);
                        self.remember_copy_mode_activation_press(
                            window_id,
                            event.physical_key,
                            copy_mode_was_active,
                        );
                    }
                    return;
                }
                // The theme-settings overlay (theme-settings-ui R-3) sits at
                // the same priority tier as the palette: mutually exclusive
                // with both it and the search prompt (checked above), so at
                // most one of these three branches is ever live at once.
                // Every key is consumed while it's open — nothing leaks to
                // keybind-resolve or the pty.
                if self
                    .theme_settings
                    .as_ref()
                    .is_some_and(|session| session.window_id == window_id)
                {
                    if pressed {
                        self.handle_theme_settings_key(window_id, &event);
                    }
                    return;
                }
                // The process-monitor overlay (panel-metrics-view R-3) sits at
                // the same priority tier as the palette/theme-settings:
                // mutually exclusive with all three, every key consumed while
                // it's open.
                if self
                    .process_monitor
                    .as_ref()
                    .is_some_and(|session| session.window_id == window_id)
                {
                    if pressed {
                        self.handle_process_monitor_key(window_id, &event);
                    }
                    return;
                }
                // An open inline sidebar-card rename owns this window's
                // keyboard (FR-7 Rename): printable text edits the buffer,
                // Enter commits, Escape cancels — nothing leaks to keybinds or
                // the pty while it is up.
                if self
                    .sidebar_rename
                    .as_ref()
                    .is_some_and(|session| session.window_id == window_id)
                {
                    if pressed {
                        self.handle_sidebar_rename_key(&event);
                    }
                    return;
                }
                if pressed && self.handle_sidebar_menu_key(window_id, &event) {
                    return;
                }
                if pressed
                    && self.copy_mode.is_some()
                    && self.handle_copy_mode_key(event_loop, window_id, &event)
                {
                    return;
                }
                if pressed
                    && self
                        .windows
                        .get_mut(&window_id)
                        .and_then(WindowState::focused_surface_mut)
                        .is_some_and(|surface| {
                            surface.ime_state.consume_commit_echo(event.text.as_deref())
                        })
                {
                    return;
                }
                // A pane held open after its process exited closes on the
                // next key press (agent-automation REQ-005) — not on a bare
                // modifier or a Cmd shortcut, so copying its output or
                // switching apps still works.
                if pressed
                    && !closes_held_pane_exempt(&event.logical_key, self.modifiers)
                    && let Some(pane_id) = self.exited_focused_pane(window_id)
                {
                    self.held_pane_close_keys.insert(event.physical_key);
                    self.close_exited_pane(event_loop, window_id, pane_id);
                    return;
                }
                let resolved_command = self.keybinds.resolve(&event.logical_key, self.modifiers);
                let mut copy_mode_directional_passthrough =
                    resolved_command.is_some_and(|command| {
                        self.copy_mode_directional_action_passes_through(window_id, command)
                    });
                if pressed
                    && let Some(command) = resolved_command
                    && !copy_mode_directional_passthrough
                {
                    let copy_mode_was_active = self.copy_mode.is_some();
                    if let AppCommand::CopyMode(action @ CopyModeAction::Extend(_)) = command {
                        if self.start_copy_mode(window_id, action) {
                            self.remember_copy_mode_activation_press(
                                window_id,
                                event.physical_key,
                                copy_mode_was_active,
                            );
                            return;
                        }
                        // The terminal may have switched to the alternate
                        // screen after the first check. A rejected directional
                        // start must fall through to the pty encoder, including
                        // bypassing the generic Cmd-key swallow below.
                        copy_mode_directional_passthrough = true;
                    } else {
                        self.handle_app_command(event_loop, command, CommandOrigin::TerminalWindow);
                        self.remember_copy_mode_activation_press(
                            window_id,
                            event.physical_key,
                            copy_mode_was_active,
                        );
                        return;
                    }
                }
                // R-31: ⌘Z re-commits a still-live theme-settings Undo
                // toast. Checked here (past every modal branch above, so it
                // can never race `handle_theme_settings_key`'s own key
                // handling while the overlay is open) and ahead of the
                // generic Cmd-swallow right below, which would otherwise
                // eat it silently either way — this just gives it an actual
                // effect first.
                if pressed
                    && self.modifiers.super_key()
                    && !self.modifiers.control_key()
                    && !self.modifiers.alt_key()
                    && !self.modifiers.shift_key()
                    && matches!(&event.logical_key, Key::Character(c) if c.eq_ignore_ascii_case("z"))
                    && self.undo_theme_settings_commit(window_id)
                {
                    return;
                }
                // The Overview has its own window/event path. If a terminal
                // window receives this key while the Overview is still visible,
                // that terminal owns focus and must keep accepting shell input.
                // Cmd-based combos are app shortcuts, not shell input. Unknown
                // Cmd combos remain swallowed to match the previous behavior.
                if input_ops::copy_mode_should_swallow_super_key(
                    self.modifiers,
                    copy_mode_directional_passthrough,
                ) {
                    return;
                }
                if pressed
                    && !closes_held_pane_exempt(&event.logical_key, self.modifiers)
                    && let Some((pane_id, holder)) = self.held_focused_pane(window_id)
                {
                    if !event.repeat {
                        self.ask_to_take_over(window_id, pane_id, &holder);
                    }
                    return;
                }
                let (
                    app_cursor_keys,
                    app_keypad,
                    kitty_flags,
                    modify_other_keys,
                    backarrow_key_mode,
                ) = self.key_encode_modes(window_id);
                let unmodified_key = event.key_without_modifiers();
                let bytes = input::encode_key_with_modes(
                    &event.logical_key,
                    Some(&unmodified_key),
                    Some(event.physical_key),
                    event.text.as_deref(),
                    self.modifiers,
                    alt_sends_esc,
                    app_cursor_keys,
                    app_keypad,
                    kitty_flags,
                    modify_other_keys,
                    backarrow_key_mode,
                    pressed,
                    event.repeat,
                );
                if input_ops::copy_mode_should_exit_for_pty_bytes(
                    self.copy_mode.is_some(),
                    &event.logical_key,
                    event.physical_key,
                    bytes.as_deref(),
                ) {
                    self.end_copy_mode_for_window(window_id);
                }
                if let Some(bytes) = bytes {
                    if pressed && !closes_held_pane_exempt(&event.logical_key, self.modifiers) {
                        self.take_tab_back(window_id);
                    }
                    if pressed {
                        // A later pty-bound repeat/press for the same physical
                        // key supersedes an older copy-mode-consumed press;
                        // its eventual release must now reach the pty.
                        self.copy_mode_suppressed_releases
                            .remove(&event.physical_key);
                        self.copy_mode_suppressed_repeats
                            .remove(&event.physical_key);
                    }
                    // Typing follows the prompt: writing keyboard input snaps
                    // a scrolled-back viewport to the live bottom (Ghostty
                    // behavior).
                    self.mark_focused_pane_user_input(window_id);
                    self.snap_focused_viewport_to_bottom(window_id);
                    let pressed_byte = pressed
                        .then(|| {
                            host_transfers::byte_of_key(&bytes, self.modifiers, || {
                                input::encode_key_with_modes(
                                    &event.logical_key,
                                    Some(&unmodified_key),
                                    Some(event.physical_key),
                                    event.text.as_deref(),
                                    self.modifiers,
                                    alt_sends_esc,
                                    false,
                                    false,
                                    0,
                                    false,
                                    false,
                                    true,
                                    event.repeat,
                                )
                            })
                        })
                        .flatten();
                    self.type_key(window_id, event.physical_key, pressed_byte, bytes);
                }
            }
            _ => {}
        }
    }
}

impl App {
    /// Ask the desktop to draw the user's eye to `window_id` once: a single
    /// Dock bounce on macOS, the window's urgency hint (taskbar/dock
    /// highlight, cleared on focus) on X11/Wayland.
    pub(super) fn request_window_attention(&self, window_id: WindowId) {
        #[cfg(target_os = "macos")]
        {
            let _ = window_id;
            crate::notification::bounce_dock();
        }
        #[cfg(not(target_os = "macos"))]
        if let Some(state) = self.windows.get(&window_id) {
            state
                .window
                .request_user_attention(Some(winit::window::UserAttentionType::Informational));
        }
    }

    pub(super) fn posts_notices_of(&self, id: SessionCardId) -> bool {
        self.windows
            .get(&WindowId::from(id.window_id.0))
            .and_then(|state| state.surfaces.get(&id.pane_id))
            .is_none_or(Surface::posts_notices)
    }

    fn agent_bell_will_bounce_dock(&self, id: SessionCardId) -> bool {
        let window_id = WindowId::from(id.window_id.0);
        self.os_focused != Some(window_id)
            && self.session_store.get(&id).is_some_and(|card| {
                !card.attention && crate::sidebar::bell_escalates_to_attention(card.agent.kind)
            })
    }
}

impl App {
    pub(super) fn on_hovered_file(&mut self, window_id: WindowId, path: std::path::PathBuf) {
        if let Some(state) = self.windows.get_mut(&window_id) {
            state.file_drop.hover(path);
        }
    }

    pub(super) fn on_hovered_file_cancelled(&mut self, window_id: WindowId) {
        if let Some(state) = self.windows.get_mut(&window_id) {
            state.file_drop.cancel_hover();
        }
    }

    pub(super) fn on_dropped_file(&mut self, window_id: WindowId, path: std::path::PathBuf) {
        let Some((pane_id, paths)) = self.windows.get_mut(&window_id).and_then(|state| {
            state
                .file_drop
                .dropped_paths(path)
                .map(|paths| (state.focused_pane, paths))
        }) else {
            return;
        };

        self.paste_file_paths_to_pane(window_id, pane_id, &paths);
    }

    /// Re-derive this window's redraw floor from its current monitor's
    /// actual refresh rate (FIX 1: a fixed 120Hz-derived floor on a 60Hz
    /// display causes ~2x more full redraw cycles than frames the display
    /// can show). Called on window creation and whenever the window might
    /// have changed monitors.
    pub(super) fn refresh_redraw_floor(&mut self, window_id: WindowId) {
        let Some(state) = self.windows.get(&window_id) else {
            return;
        };
        let millihertz = state
            .window
            .current_monitor()
            .and_then(|monitor| monitor.refresh_rate_millihertz());
        state.redraw_floor.set_min_interval(
            crate::io_thread::redraw_floor_from_refresh_millihertz(millihertz),
        );
    }

    /// The pixel size `window_id` rasterizes at, or the app's current runtime
    /// size when that window is gone. Every metrics read that feeds layout or
    /// hit-testing must go through this rather than picking an arbitrary grid,
    /// or a window on a differently-scaled display gets another window's cell
    /// geometry.
    pub(super) fn window_font_px(&self, window_id: WindowId) -> f32 {
        self.windows
            .get(&window_id)
            .map(|state| state.font_px)
            .unwrap_or_else(|| font_pixel_size(self.runtime_font_size, 1.0))
    }

    pub(super) fn on_scale_factor_changed(&mut self, window_id: WindowId, scale_factor: f64) {
        self.refresh_redraw_floor(window_id);
        self.reveal_tab_row(window_id);
        // Only THIS window's pixel size changes. Every other window keeps the
        // grid and the atlas set it is already on — which is the point: the
        // terminal font used to be app-wide and rebuilt at whichever window
        // last reported a scale change, leaving every other window
        // rasterizing at a size that was not its own.
        let px = font_pixel_size(self.runtime_font_size, scale_factor);
        let sidebar_px = sidebar_font_pixel_size(self.config.sidebar_font_size, scale_factor);
        let rebuilt = if let Some(gpu) = self.gpu.as_mut() {
            if gpu.fonts.ensure(px) {
                // The sidebar chrome renderer is a single app-wide object, so
                // its size follows `primary`. Promoting here restores the
                // pre-per-window behaviour: the sidebar tracks the window whose
                // scale last changed. Under mixed DPI that is still one size
                // for every window — the remaining gap, which needs per-window
                // chrome renderers rather than per-window grids.
                if !gpu.sidebar_fonts.ensure_primary(sidebar_px) {
                    log::warn!("failed to build sidebar font for scale factor {scale_factor}");
                }
                if let Some(state) = self.windows.get_mut(&window_id) {
                    state.font_px = px;
                    let surface_format = state.surface_config.format;
                    // Glyph atlases are keyed by pixel size, so this window's
                    // renderer has to move to the set for its new size: its
                    // bind groups and per-row instance caches still point into
                    // the old one.
                    let atlases = gpu.font_atlases.get(
                        &gpu.device,
                        &gpu.queue,
                        surface_format,
                        gpu.fonts.get(px),
                    );
                    state.renderer.rebind_glyph_atlases(&gpu.device, &atlases);
                    state
                        .renderer
                        .sync_atlas(&gpu.device, &gpu.queue, gpu.fonts.get_mut(px));
                }
                true
            } else {
                log::warn!("failed to build font for scale factor {scale_factor}");
                false
            }
        } else {
            false
        };

        if rebuilt {
            // The rebuilt font is shared by every window: relayout + repaint
            // them all so none keeps stale cell metrics (mirrors the runtime
            // font-size change path).
            let windows = self
                .window_order
                .iter()
                .filter_map(|id| {
                    self.windows
                        .get(id)
                        .map(|state| (*id, state.window.clone()))
                })
                .collect::<Vec<_>>();
            for (id, _) in &windows {
                self.relayout_and_resize_window(*id);
            }
            for (_, window) in windows {
                window.request_redraw();
            }
            return;
        }

        let Some(state) = self.windows.get(&window_id) else {
            return;
        };
        let window = state.window.clone();
        self.relayout_and_resize_window(window_id);
        window.request_redraw();
    }

    pub(super) fn on_resize(&mut self, window_id: WindowId, size: PhysicalSize<u32>) {
        let Some(gpu) = self.gpu.as_mut() else {
            return;
        };
        let Some(state) = self.windows.get_mut(&window_id) else {
            return;
        };
        if size.width == 0 || size.height == 0 {
            return;
        }
        state.surface_config.width = size.width;
        state.surface_config.height = size.height;
        // A background in-window tab shares its host's surface; only the
        // shown tab configures it.
        if !state.background_tab {
            configure_wgpu_surface(
                &state.surface,
                &gpu.device,
                &state.surface_config,
                state.occluded,
                &state.window,
            );
        }
        state.renderer.resize(PixelSize {
            w: size.width,
            h: size.height,
        });
        let window = state.window.clone();
        self.relayout_and_resize_window(window_id);
        self.reveal_tab_row(window_id);
        // A host resize invalidates the Overview's shared scratch (sized to
        // the host surface); the next overview frame rebuilds it and
        // re-renders every tile into the new grid.
        if self.overview_host() == Some(window_id) {
            if let Some(overview) = self.overview_window.as_mut() {
                overview.thumbnails = None;
            }
            self.mark_all_overview_tiles_dirty();
        }
        window.request_redraw();
    }

    pub(super) fn on_cursor_moved(&mut self, window_id: WindowId, position: PhysicalPosition<f64>) {
        let Some(gpu) = self.gpu.as_ref() else {
            return;
        };
        // This window's own grid: hit-testing against another window's cell
        // metrics would misplace every mouse coordinate on a mixed-DPI setup.
        let font_px = self.window_font_px(window_id);
        let metrics = gpu.fonts.get(font_px).metrics();
        let point = split_point_from_physical_position(position);
        if let Some(state) = self.windows.get_mut(&window_id) {
            state.last_mouse_point = point;
            // Kept for handlers with no position of their own (Quick Look
            // force-click, `TouchpadPressure`).
            state.last_mouse_physical_position = Some(position);
        }
        #[cfg(target_os = "macos")]
        self.sync_child_exited_hover(window_id);
        // Keep the toolbar `+` hover state (style + cursor) in sync with the
        // pointer before any early return below; a no-op when the sidebar is
        // hidden (inset 0).
        self.update_sidebar_button_hover(window_id, point);
        if point.is_some_and(|point| self.context_menu_cursor_moved(window_id, point)) {
            return;
        }
        if self.script_mouse_pane.is_none() && self.drag_active_scrollbar(window_id, position) {
            return;
        }
        let Some(point) = point else {
            self.context_menu_pointer_left(window_id);
            if let Some(state) = self.windows.get_mut(&window_id) {
                state.last_mouse_pane = None;
            }
            self.sync_scrollbar_hover(window_id, None, None);
            self.sync_hover_link(window_id);
            return;
        };
        // A user's sidebar-card or divider drag in progress belongs to the
        // real pointer; a scripted motion neither moves it nor is swallowed
        // by it (agent-automation REQ-011).
        if self.script_mouse_pane.is_none() {
            if self.drag_active_sidebar(window_id, point) {
                return;
            }
            if self.drag_active_float(window_id, point) {
                return;
            }
            if self.drag_active_split(window_id, point) {
                return;
            }
        }

        // A left press captured a pane: this motion belongs to it (the cell is
        // computed against *its* rect, clamped at the edges), not to whatever
        // pane the pointer is over now. That keeps a selection or SGR drag
        // that crosses a divider extending in the pane that saw the press,
        // and lets that pane — not the neighbour — receive the release (N03).
        // A scripted mouse event names its pane outright (agent-automation
        // REQ-011): it resolves like a captured drag, ahead of any real
        // capture, never by hit-testing.
        let captured = self
            .windows
            .get(&window_id)
            .and_then(|state| self.script_target(state).or(state.mouse_capture_pane));
        let resolved = match captured {
            Some(pane_id) => self
                .pane_cell_in(window_id, pane_id, position, metrics)
                .map(|cell| (pane_id, cell)),
            None => self.pane_cell_at_position(window_id, position, metrics),
        };
        let Some((pane_id, cell)) = resolved else {
            if let Some(state) = self.windows.get_mut(&window_id) {
                state.last_mouse_pane = None;
            }
            self.sync_scrollbar_hover(window_id, None, None);
            self.sync_hover_link(window_id);
            return;
        };

        let pixel = self.pane_pixel_in(window_id, pane_id, position, metrics);
        let (mut prev_cell, mut prev_pixel) = (None, None);
        if let Some(state) = self.windows.get_mut(&window_id) {
            state.last_mouse_pane = Some(pane_id);
            if let Some(surface) = state.surfaces.get_mut(&pane_id) {
                // Deduplicated against what the terminal last saw, which a
                // scripted motion may have moved away from the real pointer.
                surface.last_mouse_cell = Some(cell);
                surface.last_mouse_pixel = pixel;
                prev_pixel = std::mem::replace(&mut surface.reported_pixel, pixel);
                prev_cell = surface.reported_cell.replace(cell);
                // Real motion over the pane makes the real pointer the one a
                // later scripted button or wheel event lands at again.
                if self.script_mouse_pane.is_none() {
                    surface.script_pointer_live = false;
                }
            }
        }
        self.sync_hover_link(window_id);
        // A drag captured by the pane keeps the strip it was not pressed in
        // from lighting up under the pointer.
        let hover_pane = (captured.is_none()).then_some(pane_id);
        self.sync_scrollbar_hover(window_id, hover_pane, Some(point));

        let (tracking, format, capture_shift) = self.mouse_report_modes(window_id, pane_id);
        if tracking != MouseTracking::Off && (!self.modifiers.shift_key() || capture_shift) {
            // Motion is reported per cell, not per pixel (xterm/Ghostty):
            // sub-cell jitter must not flood the application with duplicate
            // reports — bursts of identical SGR motion sequences can break
            // TUI input parsers mid-paste. DEC 1016 asked for pixels, so it
            // reports every pixel move (Ghostty `mouse_encode`), still never
            // the same position twice.
            let unchanged = if format == MouseFormat::SgrPixels {
                prev_pixel == pixel
            } else {
                prev_cell == Some(cell)
            };
            if unchanged {
                return;
            }
            let pressed_mouse_button = self
                .windows
                .get(&window_id)
                .and_then(|state| state.surfaces.get(&pane_id))
                .and_then(|surface| surface.pressed_mouse_buttons.reported());
            let point = self.mouse_report_point(window_id, pane_id, format, cell);
            if let Some(bytes) = mouse::encode_mouse_motion(
                format,
                tracking,
                pressed_mouse_button,
                point,
                self.modifiers,
            ) {
                self.mark_pane_user_input(window_id, pane_id);
                self.write_pane_pty_bytes(window_id, pane_id, bytes);
            }
            return;
        }

        let gesture = self
            .windows
            .get_mut(&window_id)
            .and_then(|state| state.surfaces.get_mut(&pane_id))
            .map(|surface| surface.mouse_selection.cursor_moved(cell))
            .unwrap_or(SelectionGesture::None);
        self.apply_selection_gesture(window_id, pane_id, gesture);
    }

    pub(super) fn on_cursor_left(&mut self, window_id: WindowId) {
        if let Some(state) = self.windows.get_mut(&window_id) {
            state.last_mouse_point = None;
            state.last_mouse_physical_position = None;
            // A captured gesture survives the pointer leaving the window: the
            // release still arrives here (macOS delivers mouse-up to the
            // window that saw mouse-down) and must find the pane and its last
            // cell intact.
            let captured = state.mouse_capture_pane;
            state.last_mouse_pane = captured;
            for (pane_id, surface) in &mut state.surfaces {
                if Some(*pane_id) != captured {
                    surface.last_mouse_cell = None;
                    surface.last_mouse_pixel = None;
                    surface.reported_cell = None;
                    surface.reported_pixel = None;
                }
            }
        }
        self.update_sidebar_button_hover(window_id, None);
        self.context_menu_pointer_left(window_id);
        self.sync_scrollbar_hover(window_id, None, None);
        self.sync_hover_link(window_id);
        #[cfg(target_os = "macos")]
        self.sync_child_exited_hover(window_id);

        let overview_changed = self
            .overview_window
            .as_mut()
            .filter(|overview| overview.host == window_id)
            .is_some_and(|overview| {
                overview.last_cursor_point.take().is_some() || overview.hovered.take().is_some()
            });
        if overview_changed {
            self.request_overview_redraw();
        }
    }

    /// Force-click detection (REQ-QLK-1): only the transition *into*
    /// pressure stage 2 fires Quick Look — repeated samples already at
    /// stage 2 within the same press must not retrigger it.
    pub(super) fn on_touchpad_pressure(&mut self, window_id: WindowId, stage: i64) {
        let Some(state) = self.windows.get_mut(&window_id) else {
            return;
        };
        let previous_stage = state.last_touchpad_stage;
        state.last_touchpad_stage = stage;
        if stage != 2 || previous_stage == 2 {
            return;
        }
        // Read live rather than memoized (force-clicks are rare, and
        // NSUserDefaults caches internally): a System Settings change to
        // `com.apple.trackpad.forceClick` must take effect without an app
        // restart, matching Ghostty's per-event read.
        if !crate::macos_window::force_click_preference_enabled() {
            return;
        }
        self.trigger_quick_look(window_id);
    }

    /// Quick Look force-click (REQ-QLK-3/4/5): map the last known pointer
    /// position to a grid cell, look up the word there without touching
    /// selection, and show the system definition popup anchored at the
    /// word's start cell. No word at that point ⇒ no-op.
    fn trigger_quick_look(&mut self, window_id: WindowId) {
        let Some(gpu) = self.gpu.as_ref() else {
            return;
        };
        let font_px = self.window_font_px(window_id);
        let metrics = gpu.fonts.get(font_px).metrics();
        let Some(position) = self
            .windows
            .get(&window_id)
            .and_then(|state| state.last_mouse_physical_position)
        else {
            return;
        };
        let Some((pane_id, cell)) = self.pane_cell_at_position(window_id, position, metrics) else {
            return;
        };
        let Some(state) = self.windows.get(&window_id) else {
            return;
        };
        let Some(surface) = state.surfaces.get(&pane_id) else {
            return;
        };
        let word = {
            let terminal = surface.terminal.lock();
            terminal.word_at_viewport_point(cell)
        };
        let Some((word, start)) = word else {
            return;
        };

        // Word start cell → window-relative physical px (inverse of the
        // pointer→cell mapping) → AppKit view point (scale + y-flip).
        let (local_x, local_y) = mouse::grid_point_to_physical(
            start,
            metrics.cell_w,
            metrics.cell_h,
            self.pane_grid_padding(surface.rect, metrics),
        );
        let physical_x = f64::from(surface.rect.x) + local_x;
        let physical_y = f64::from(surface.rect.y) + local_y;
        let scale_factor = state.window.scale_factor();
        let view_height_points = f64::from(state.window.inner_size().height) / scale_factor;
        let (point_x, point_y) = mouse::physical_to_appkit_point(
            physical_x,
            physical_y,
            scale_factor,
            view_height_points,
        );

        let font_name = self.config.font.families.first().map(String::as_str);
        crate::macos_window::show_definition(
            &state.window,
            &word,
            font_name,
            self.config.font_size,
            point_x,
            point_y,
        );
    }

    pub(super) fn on_mouse_input(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        state: ElementState,
        button: MouseButton,
    ) {
        if state == ElementState::Pressed {
            self.end_copy_mode_for_window(window_id);
        }
        // A scripted event goes to the pane it names: it neither takes nor
        // ends the real pointer's capture, and never starts, moves or ends a
        // sidebar or divider drag — a user's drag in progress keeps going.
        let scripted = self
            .windows
            .get(&window_id)
            .and_then(|tab| self.script_target(tab));
        // An open right-click menu owns the next press (see `context_menu`).
        // A release whose press never reached a pane ends here.
        if scripted.is_none() {
            match state {
                ElementState::Pressed
                    if self.context_menu_mouse_press(event_loop, window_id, button) =>
                {
                    return;
                }
                ElementState::Released if self.swallows_release(button) => {
                    return;
                }
                _ => {}
            }
        }
        // A left press on the in-window tab bar selects or closes
        // a tab and goes no further.
        if button == MouseButton::Left
            && state == ElementState::Pressed
            && scripted.is_none()
            && let Some(point) = self
                .windows
                .get(&window_id)
                .and_then(|s| s.last_mouse_point)
            && let Some(hit) = self.tab_bar_hit(window_id, point)
        {
            self.take_press(button, sidebar::PressTaker::TabBar);
            match hit {
                linux_tabs::TabBarHit::Select(tab) => self.focus_tab(tab),
                linux_tabs::TabBarHit::Close(tab) => self.request_close_tab(event_loop, tab),
            }
            return;
        }
        // A left press inside the sidebar band is consumed there (card switch,
        // toolbar `+`/`…`, per-card menu) and never reaches the terminal/split
        // handling (FR-3/FR-6/FR-7).
        if button == MouseButton::Left
            && state == ElementState::Pressed
            && scripted.is_none()
            && let Some(point) = self
                .windows
                .get(&window_id)
                .and_then(|s| s.last_mouse_point)
            && self.handle_sidebar_press(event_loop, window_id, point)
        {
            let starts_drag = self
                .windows
                .get(&window_id)
                .is_some_and(|tab| tab.sidebar_drag.is_some());
            self.take_press(button, sidebar::PressTaker::Sidebar { starts_drag });
            return;
        }
        // The float layer sees every button first (floating-panes REQ-011):
        // its strip and edges swallow the right and middle buttons, and a
        // press on its terminal goes there whatever the last pointer motion
        // resolved to.
        if scripted.is_none() {
            let hit = self
                .windows
                .get(&window_id)
                .and_then(|tab| tab.last_mouse_point)
                .and_then(|point| self.float_hit_at(window_id, point));
            let role_hit = if hit.is_none() {
                self.windows
                    .get(&window_id)
                    .and_then(|tab| tab.last_mouse_point)
                    .and_then(|point| self.orchestration_header_at(window_id, point))
            } else {
                None
            };
            let over_chrome = role_hit.is_some()
                || hit.is_some_and(|hit| hit.part != crate::floating::FloatHitPart::Content);
            // The pane that saw this button go down, if this is its release.
            let owed = (state == ElementState::Released)
                .then(|| {
                    self.windows.get(&window_id).and_then(|tab| {
                        tab.surfaces
                            .iter()
                            .find(|(_, surface)| surface.pressed_mouse_buttons.contains(button))
                            .map(|(pane, _)| *pane)
                    })
                })
                .flatten();
            if floating::chrome_swallows_button(
                over_chrome,
                button == MouseButton::Left,
                false,
                owed.is_some(),
            ) {
                return;
            }
            if button == MouseButton::Left
                && state == ElementState::Pressed
                && let Some(pane) = role_hit
            {
                // A role strip focuses its pane; neither half of the click
                // becomes a terminal mouse report or starts a selection.
                self.focus_pane(window_id, pane);
                if let Some(tab) = self.windows.get_mut(&window_id) {
                    tab.float_press_consumed = true;
                    tab.window.request_redraw();
                }
                return;
            }
            let (hovered, position, tween_live) =
                self.windows
                    .get(&window_id)
                    .map_or((None, None, false), |tab| {
                        (
                            tab.last_mouse_pane,
                            tab.last_mouse_physical_position,
                            tab.live_split_zoom_anim().is_some(),
                        )
                    });
            let hover_changed = state == ElementState::Pressed && !tween_live && {
                let content = hit
                    .filter(|hit| hit.part == crate::floating::FloatHitPart::Content)
                    .map(|hit| hit.id);
                let split_under = match (content, position, self.gpu.as_ref()) {
                    (None, Some(position), Some(gpu)) if !over_chrome => {
                        let metrics = gpu.fonts.get(self.window_font_px(window_id)).metrics();
                        self.pane_cell_at_position(window_id, position, metrics)
                            .map(|(pane, _)| pane)
                    }
                    _ => None,
                };
                floating::press_hover(content, split_under, hovered) != hovered
            };
            if pointer_needs_reresolve(false, hover_changed, tween_live)
                && let Some(position) = position
            {
                // Re-resolve the pointer so the float's cell is fresh too,
                // and, mid-tween, so the press and its release land on the
                // pane and cell drawn under the pointer now.
                self.on_cursor_moved(window_id, position);
            }
            if over_chrome
                && let Some(owed) = owed
                && let Some(tab) = self.windows.get_mut(&window_id)
            {
                tab.last_mouse_pane = Some(owed);
            }
        }
        if button == MouseButton::Left {
            match state {
                ElementState::Pressed => {
                    // Floats sit above the split layout: their chrome takes
                    // the press, and their terminal shields the divider
                    // under it.
                    let float_press = if scripted.is_none() {
                        self.float_mouse_press(event_loop, window_id)
                    } else {
                        floating::FloatPress::Miss
                    };
                    if let Some(tab) = self.windows.get_mut(&window_id) {
                        tab.float_press_consumed = floating::chrome_press_flag(
                            if float_press == floating::FloatPress::Consumed {
                                floating::ChromePressEvent::PressConsumed
                            } else {
                                floating::ChromePressEvent::PressOther
                            },
                        );
                    }
                    if float_press == floating::FloatPress::Consumed {
                        return;
                    }
                    if float_press == floating::FloatPress::Miss
                        && self.start_split_drag_at_last_mouse_point(window_id)
                    {
                        return;
                    }
                    if scripted.is_none() && self.start_scrollbar_drag(window_id) {
                        return;
                    }
                    // Cmd+click on a hovered link opens it and is fully
                    // consumed: no selection start, no SGR mouse report.
                    // Without a hovered link this falls through to the
                    // existing click handling below.
                    if let Some(target) = self.open_hovered_link(window_id) {
                        self.take_tab_back(window_id);
                        if let Some(state) = self.windows.get_mut(&window_id) {
                            state.link_click_in_flight = true;
                        }
                        match target {
                            LinkTarget::Uri(uri) => link_open::open_uri(&uri),
                            LinkTarget::OnDevice(device, url) => {
                                self.remote_viewer.open_link(device, url);
                            }
                            LinkTarget::HostFile(link) => self.open_host_file(window_id, link),
                            LinkTarget::FileUri(path) => {
                                if self.modifiers.alt_key() {
                                    self.open_file_preview(window_id, path, None);
                                } else {
                                    link_open::open_file_uri(path, self.config.file_link_editor);
                                }
                            }
                            LinkTarget::Path { path, line, column } => {
                                if self.modifiers.alt_key() {
                                    self.open_file_preview(window_id, path, line);
                                } else {
                                    link_open::open_path(
                                        &path,
                                        line,
                                        column,
                                        self.config.file_link_editor,
                                    );
                                }
                            }
                        }
                        return;
                    }
                }
                ElementState::Released => {
                    if scripted.is_none() && self.finish_active_sidebar_drag(window_id) {
                        return;
                    }
                    if scripted.is_none() {
                        let drag_finished = self.finish_float_drag(window_id);
                        let press_consumed = self.windows.get_mut(&window_id).is_some_and(|tab| {
                            std::mem::replace(
                                &mut tab.float_press_consumed,
                                floating::chrome_press_flag(floating::ChromePressEvent::Release),
                            )
                        });
                        if floating::left_release_swallowed(drag_finished, press_consumed) {
                            return;
                        }
                    }
                    if scripted.is_none() && self.finish_active_split_drag(window_id) {
                        return;
                    }
                    if scripted.is_none() && self.finish_scrollbar_drag(window_id) {
                        if let Some(position) = self
                            .windows
                            .get(&window_id)
                            .and_then(|tab| tab.last_mouse_physical_position)
                        {
                            self.on_cursor_moved(window_id, position);
                        }
                        return;
                    }
                    // The matching half of the Cmd+click-to-open consume
                    // above: swallow the release only when its press was
                    // consumed, so an unrelated selection drag or SGR press
                    // still sees its mouse-up.
                    if let Some(state) = self.windows.get_mut(&window_id)
                        && state.link_click_in_flight
                    {
                        state.link_click_in_flight = false;
                        return;
                    }
                }
            }
        }

        if state == ElementState::Pressed
            && scripted.is_none()
            && self.take_tab_back(window_id)
            && let Some(position) = self
                .windows
                .get(&window_id)
                .and_then(|tab| tab.last_mouse_physical_position)
        {
            self.on_cursor_moved(window_id, position);
        }

        let pane_id = self.windows.get(&window_id).map(|tab| {
            mouse_gesture_pane(
                scripted.or(tab.mouse_capture_pane),
                tab.last_mouse_pane,
                tab.focused_pane,
            )
        });
        let Some(pane_id) = pane_id else {
            return;
        };

        // The left button captures the pane it pressed in until its release
        // (see `on_cursor_moved`); the release always goes to the capturing
        // pane, so a press in A and a release over B still clears A's
        // pressed/drag state instead of handing B a release it never saw the
        // press for.
        if button == MouseButton::Left
            && state == ElementState::Pressed
            && scripted.is_none()
            && let Some(tab) = self.windows.get_mut(&window_id)
        {
            tab.mouse_capture_pane = Some(pane_id);
        }

        if button == MouseButton::Left && state == ElementState::Pressed {
            self.focus_pane_for_press(window_id, pane_id, scripted.is_some());
        }

        let (tracking, format, capture_shift) = self.mouse_report_modes(window_id, pane_id);
        if tracking != MouseTracking::Off && (!self.modifiers.shift_key() || capture_shift) {
            let last_mouse_cell = self
                .windows
                .get(&window_id)
                .and_then(|state| state.surfaces.get(&pane_id))
                .and_then(|surface| surface.last_mouse_cell);
            if let Some(cell) = last_mouse_cell
                && let point = self.mouse_report_point(window_id, pane_id, format, cell)
                && let Some(bytes) = mouse::encode_mouse_input(
                    format,
                    tracking,
                    button,
                    state,
                    point,
                    self.modifiers,
                )
            {
                self.mark_pane_user_input(window_id, pane_id);
                self.write_pane_pty_bytes(window_id, pane_id, bytes);
            }

            if let Some(tab) = self.windows.get_mut(&window_id)
                && let Some(surface) = tab.surfaces.get_mut(&pane_id)
            {
                match state {
                    ElementState::Pressed => surface.pressed_mouse_buttons.press(button),
                    ElementState::Released => {
                        surface.pressed_mouse_buttons.release(button);
                        // A selection drag whose press predates the program
                        // enabling mouse tracking still needs its mouse-up,
                        // or the drag state sticks and keeps extending the
                        // selection after tracking turns back off.
                        if button == MouseButton::Left {
                            let _ = surface.mouse_selection.left_released();
                        }
                    }
                }
            }
            if button == MouseButton::Left && state == ElementState::Released && scripted.is_none()
            {
                self.release_mouse_capture(window_id);
            }
            return;
        }

        if button == MouseButton::Right {
            if state == ElementState::Pressed {
                self.focused = Some(window_id);
                self.focus_pane_for_press(window_id, pane_id, scripted.is_some());
                if self.right_click(window_id, pane_id) {
                    #[cfg(target_os = "macos")]
                    {
                        self.install_macos_menu_if_needed();
                        self.show_macos_split_context_menu(window_id);
                    }
                    #[cfg(not(target_os = "macos"))]
                    self.open_context_menu(window_id);
                }
            }
            return;
        }

        if button == MouseButton::Middle {
            if state == ElementState::Pressed {
                self.focus_pane_for_press(window_id, pane_id, scripted.is_some());
                self.middle_click(window_id, pane_id);
            }
            return;
        }
        if button != MouseButton::Left {
            return;
        }
        if let Some(cell) = self
            .windows
            .get(&window_id)
            .and_then(|tab| tab.surfaces.get(&pane_id))
            .and_then(|surface| surface.last_mouse_cell)
            && let Some(tab) = self.windows.get_mut(&window_id)
            && let Some(surface) = tab.surfaces.get_mut(&pane_id)
        {
            let _ = surface.mouse_selection.cursor_moved(cell);
        }

        let mut plain_click = false;
        let gesture = self
            .windows
            .get_mut(&window_id)
            .and_then(|tab| tab.surfaces.get_mut(&pane_id))
            .map(|surface| match state {
                ElementState::Pressed => surface.mouse_selection.left_pressed(Instant::now()),
                ElementState::Released => {
                    plain_click = surface.mouse_selection.is_plain_click();
                    surface.mouse_selection.left_released()
                }
            })
            .unwrap_or(SelectionGesture::None);
        self.apply_selection_gesture(window_id, pane_id, gesture);
        if state == ElementState::Released {
            self.copy_selection_on_select(window_id, pane_id);
            if plain_click {
                self.send_prompt_click(window_id, pane_id);
            }
            if scripted.is_none() {
                self.release_mouse_capture(window_id);
            }
        }
    }

    pub(super) fn on_mouse_wheel(&mut self, window_id: WindowId, delta: MouseScrollDelta) {
        self.end_copy_mode_for_window(window_id);
        // Scrolling under an open menu would move the content its commands
        // act on; dismiss it like a GTK popover.
        self.close_context_menu(window_id);
        // A wheel turn over the sidebar band scrolls its card list (FR-15),
        // consuming the event so the terminal viewport doesn't also scroll.
        let sidebar_lines = match delta {
            MouseScrollDelta::LineDelta(_, y) => y,
            MouseScrollDelta::PixelDelta(position) => position.y as f32 / 40.0,
        };
        if self.handle_sidebar_wheel(window_id, sidebar_lines) {
            return;
        }
        // R-32: the theme-settings overlay owns the wheel while open, the
        // same way it already owns every key (R-3 direction 2) — checked
        // right after the sidebar (mirroring that branch's early-return
        // position) and before any pane-scroll routing below.
        if self.active_overlay(window_id) == ActiveOverlay::ThemeSettings
            && self.handle_theme_settings_wheel(window_id, delta)
        {
            return;
        }
        // Mid-tween the panes slide under a pointer at rest: route the wheel
        // to the pane and cell drawn under it now, not the last motion's.
        if let Some(position) = self
            .windows
            .get(&window_id)
            .filter(|state| {
                pointer_needs_reresolve(
                    self.script_target(state).is_some(),
                    false,
                    state.live_split_zoom_anim().is_some(),
                )
            })
            .and_then(|state| state.last_mouse_physical_position)
        {
            self.on_cursor_moved(window_id, position);
        }
        let pane_id = self.windows.get(&window_id).and_then(|state| {
            let over_float_chrome = state.last_mouse_point.is_some_and(|point| {
                match self.float_hit_at(window_id, point) {
                    Some(hit) => hit.part != crate::floating::FloatHitPart::Content,
                    None => self.orchestration_header_at(window_id, point).is_some(),
                }
            });
            floating::wheel_pane(
                self.script_target(state),
                state.last_mouse_pane,
                state.focused_pane,
                over_float_chrome,
            )
        });
        let Some(pane_id) = pane_id else {
            return;
        };

        let (
            tracking,
            format,
            active_is_alt,
            alternate_scroll_mode,
            app_cursor_keys,
            capture_shift,
        ) = self.mouse_wheel_modes(window_id, pane_id);
        let cell = self
            .windows
            .get(&window_id)
            .and_then(|state| state.surfaces.get(&pane_id))
            .and_then(|surface| surface.last_mouse_cell)
            .map(|cell| self.mouse_report_point(window_id, pane_id, format, cell));
        let font_px = self.window_font_px(window_id);
        let cell_h = self
            .gpu
            .as_ref()
            .map(|gpu| gpu.fonts.get(font_px).metrics().cell_h)
            .unwrap_or(1.0);
        let Some(scroll) = self
            .windows
            .get_mut(&window_id)
            .and_then(|state| state.surfaces.get_mut(&pane_id))
            .and_then(|surface| {
                mouse_wheel_viewport_scroll(
                    scale_wheel_delta(delta, self.config.mouse_scroll_multiplier),
                    cell_h,
                    &mut surface.wheel_pending_rows,
                )
            })
        else {
            // Less than a row so far: nothing to report or scroll yet.
            return;
        };
        let (up, rows) = match scroll {
            MouseWheelViewportScroll::Up(rows) => (true, rows),
            MouseWheelViewportScroll::Down(rows) => (false, rows),
        };
        // A tracked mode that reports this wheel event consumes it, one
        // report per row (Ghostty); otherwise (X10, Shift override, no known
        // cell) fall through to local scrolling.
        if let Some(report) = mouse::route_mouse_wheel(
            tracking,
            format,
            self.modifiers.shift_key() && !capture_shift,
            if up { 1.0 } else { -1.0 },
            cell,
            self.modifiers,
        ) {
            self.mark_pane_user_input(window_id, pane_id);
            self.write_pane_pty_bytes(window_id, pane_id, report.repeat(rows));
            return;
        }

        {
            // DECSET 1007 alternate-scroll maps wheel turns to cursor keys
            // only on the alternate screen. Primary-screen apps such as Codex
            // should keep local terminal scrollback instead of receiving
            // cursor keys that their input area can consume.
            let send_cursor_keys =
                mouse_wheel_should_send_cursor_keys(tracking, active_is_alt, alternate_scroll_mode);
            if send_cursor_keys {
                let bytes = mouse::alternate_scroll_bytes(up, rows, app_cursor_keys);
                self.mark_pane_user_input(window_id, pane_id);
                self.write_pane_pty_bytes(window_id, pane_id, bytes);
                return;
            }
            self.scroll_mouse_wheel_viewport(window_id, pane_id, scroll);
        }
    }

    pub(super) fn on_ime_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: Ime,
    ) {
        // Composition traffic is typing: `Preedit` updates and `Commit`s
        // reset the blink phase (and the `cursor-stop-blinking-after` idle
        // clock) exactly like the raw keypresses in `KeyboardInput` — which
        // the IME swallows while composing, so without this a composition
        // paused past the idle window freezes the cursor solid mid-preedit.
        if timers::ime_event_is_cursor_blink_activity(&event) {
            self.reset_cursor_blink_phase();
            self.note_user_activity();
        }
        if matches!(event, Ime::Enabled | Ime::Disabled)
            && let Some(state) = self.windows.get(&window_id)
        {
            self.sent_ime_cursor_areas.clear(state.window.id());
        }
        // The modal layers own the keyboard in the same order as
        // `KeyboardInput`: confirm dialog → search prompt → palette → rename.
        // While one is up the composition belongs to *it*: the pane's
        // `ime_state` must not observe the event (its preedit run would draw
        // at the terminal cursor, behind the modal). Preedit text mirrors
        // into `modal_preedit` so the owning modal's input row renders it
        // live, and a commit edits that modal's buffer (or is swallowed by
        // the confirm dialog) instead of being written to the pty.
        if let Some(target) = self.modal_ime_target(window_id) {
            match &event {
                Ime::Preedit(text, _) => {
                    self.modal_preedit = (!text.is_empty()).then(|| ModalPreedit {
                        window_id,
                        text: text.clone(),
                    });
                }
                Ime::Commit(text) => {
                    self.modal_preedit = None;
                    self.commit_modal_ime_text(window_id, target, text);
                }
                Ime::Enabled | Ime::Disabled => self.modal_preedit = None,
            }
            // The candidate window follows the modal's caret (N12): re-anchor
            // on every composition step so it tracks the typed text rather
            // than the terminal cursor behind the card.
            self.update_focused_ime_cursor_area(window_id);
            self.request_window_redraw(window_id);
            return;
        }
        // No modal owns the composition (anymore): a leftover modal preedit
        // (e.g. the modal closed mid-composition) must not ghost into the
        // next modal's input row.
        self.modal_preedit = None;

        // A pane held open after its process exited closes on any typing,
        // IME included (agent-automation REQ-005): composing reports
        // `Preedit`/`Commit`, not `KeyboardInput`. The composition is
        // dropped with the pane rather than leaking into the next one.
        if ime_event_types_text(&event)
            && let Some(pane_id) = self.exited_focused_pane(window_id)
        {
            self.close_exited_pane(event_loop, window_id, pane_id);
            if let Some(window) = self.windows.get(&window_id).map(|s| s.window.clone()) {
                window.set_ime_allowed(false);
                window.set_ime_allowed(true);
            }
            return;
        }

        if ime_event_types_text(&event)
            && let Some((pane_id, holder)) = self.held_focused_pane(window_id)
        {
            self.ask_to_take_over(window_id, pane_id, &holder);
            if let Some(state) = self.windows.get_mut(&window_id) {
                state.end_pane_preedit(pane_id);
                split_ops::reset_ime_for_focus_switch(&state.window, true);
            }
            return;
        }

        let pane_id = self.windows.get(&window_id).map(|state| state.focused_pane);
        let bytes = self
            .windows
            .get_mut(&window_id)
            .and_then(|state| state.focused_surface_mut())
            .and_then(|surface| {
                let bytes = surface.ime_state.handle_event(&event);
                surface.auto_approve_guards.lock().ime_preedit_active =
                    surface.ime_state.preedit_active();
                bytes
            });

        if let (Some(pane_id), Some(bytes)) = (pane_id, bytes) {
            if Self::ime_commit_should_end_copy_mode(false, &event, true) {
                self.end_copy_mode_for_window(window_id);
            }
            self.take_tab_back(window_id);
            // Committed IME text follows the prompt like typed keys do.
            self.mark_pane_user_input(window_id, pane_id);
            self.snap_focused_viewport_to_bottom(window_id);
            self.type_into_pane(window_id, pane_id, bytes);
        }

        // Pre-edit changes (Preedit/Enabled/Disabled) write no pty bytes and so
        // would otherwise trigger no repaint; request one here so the inline
        // composition run repaints live on every keystroke. (A Commit already
        // pokes a redraw indirectly via the pty write above, but redrawing
        // unconditionally is simplest and correct.)
        if let Some(state) = self.windows.get(&window_id) {
            state.window.request_redraw();
        }
    }

    pub(super) fn scroll_viewport(&mut self, scroll: ViewportScroll) {
        let Some((window_id, pane_id)) =
            self.resolve_pane_command_target(AppCommand::ScrollViewport(scroll))
        else {
            return;
        };
        let Some((terminal, grid_size, overview_snapshot)) = self
            .windows
            .get(&window_id)
            .and_then(|state| state.surfaces.get(&pane_id))
            .map(|surface| {
                (
                    surface.terminal.clone(),
                    surface.grid_size,
                    surface.overview_snapshot.clone(),
                )
            })
        else {
            return;
        };

        let (snapshot, viewport_changed) = {
            let mut terminal = terminal.lock();
            let viewport_before = terminal.viewport_offset();
            let snapshot = apply_viewport_scroll_and_snapshot(&mut terminal, grid_size, scroll);
            (snapshot, terminal.viewport_offset() != viewport_before)
        };
        if viewport_changed {
            self.invalidate_copy_mode_held_snapshot(window_id, pane_id);
        }
        *overview_snapshot.lock() = Some(snapshot);
        self.mark_overview_tile_dirty(OverviewTileId::new(window_id, pane_id));
        self.request_overview_redraw();

        if let Some(state) = self.windows.get(&window_id) {
            state.window.request_redraw();
        }
    }

    pub(super) fn scroll_mouse_wheel_viewport(
        &mut self,
        window_id: WindowId,
        pane_id: PaneId,
        scroll: MouseWheelViewportScroll,
    ) {
        self.scroll_pane_viewport(window_id, pane_id, |terminal| {
            apply_mouse_wheel_viewport_scroll_and_snapshot(terminal, scroll)
        });
    }

    /// Move `pane_id`'s viewport with `scroll`, which returns the snapshot
    /// it leaves, under one terminal lock, and bring the copy-mode, overview
    /// and window frames along.
    pub(super) fn scroll_pane_viewport(
        &mut self,
        window_id: WindowId,
        pane_id: PaneId,
        scroll: impl FnOnce(&mut Terminal) -> Arc<FrameSnapshot>,
    ) {
        let Some((terminal, overview_snapshot)) = self
            .windows
            .get(&window_id)
            .and_then(|state| state.surfaces.get(&pane_id))
            .map(|surface| (surface.terminal.clone(), surface.overview_snapshot.clone()))
        else {
            return;
        };

        let (snapshot, viewport_changed) = {
            let mut terminal = terminal.lock();
            let viewport_before = terminal.viewport_offset();
            let snapshot = scroll(&mut terminal);
            (snapshot, terminal.viewport_offset() != viewport_before)
        };
        if viewport_changed {
            self.invalidate_copy_mode_held_snapshot(window_id, pane_id);
        }
        *overview_snapshot.lock() = Some(snapshot);
        self.mark_overview_tile_dirty(OverviewTileId::new(window_id, pane_id));
        self.request_overview_redraw();

        if let Some(state) = self.windows.get(&window_id) {
            state.window.request_redraw();
        }
    }
}

#[cfg(test)]
mod resolved_session_delta_tests {
    use super::*;
    use crate::session_store::SessionDelta;

    fn card(window: u64, pane: u64) -> SessionCardId {
        SessionCardId::new(SessionWindowId(window), PaneId::new(pane))
    }

    // P2-3 (pane-dnd review round 4): the pane is still live at the id the
    // delta already carries — pass it through untouched.
    #[test]
    fn same_window_delta_is_returned_unchanged() {
        let id = card(10, 1);
        let delta = SessionDelta::Bell { id };

        let resolved = App::resolved_session_delta(Some(WindowId::from(10u64)), id, delta);

        assert_eq!(resolved.map(|delta| delta.id()), Some(id));
    }

    // A cross-tab move rekeyed the pane to a new window before this queued
    // delta arrived — re-target it (P1-1) rather than resurrecting a ghost
    // card at the stale id.
    #[test]
    fn moved_pane_delta_is_retargeted_to_the_new_window() {
        let original = card(10, 1);
        let delta = SessionDelta::Bell { id: original };

        let resolved = App::resolved_session_delta(Some(WindowId::from(20u64)), original, delta);

        assert_eq!(resolved.map(|delta| delta.id()), Some(card(20, 1)));
    }

    // The pane has closed entirely (live nowhere) since this `Remove` was
    // queued. `Remove` exists to retire exactly that dead card, so this is
    // its expected path — apply it unchanged rather than leaving a ghost
    // card behind forever.
    #[test]
    fn remove_for_a_fully_gone_pane_still_applies() {
        let id = card(10, 1);
        let delta = SessionDelta::Remove { id };

        let resolved = App::resolved_session_delta(None, id, delta);

        assert_eq!(resolved.map(|delta| delta.id()), Some(id));
    }

    // Every other delta kind describes still-live state for a pane that's
    // now fully gone — applying it (old id or not) would only resurrect or
    // mutate a ghost card, so it must be dropped instead.
    #[test]
    fn non_remove_delta_for_a_fully_gone_pane_is_dropped() {
        let id = card(10, 1);
        let delta = SessionDelta::Bell { id };

        let resolved = App::resolved_session_delta(None, id, delta);

        assert!(resolved.is_none());
    }
}

#[cfg(test)]
mod window_modifier_tests {
    use super::*;

    #[test]
    fn input_uses_origin_window_modifiers() {
        assert_eq!(
            input_modifiers_for_window(
                winit::keyboard::ModifiersState::empty(),
                winit::keyboard::ModifiersState::SHIFT,
            ),
            winit::keyboard::ModifiersState::SHIFT
        );
        assert_eq!(
            input_modifiers_for_window(
                winit::keyboard::ModifiersState::SUPER,
                winit::keyboard::ModifiersState::empty(),
            ),
            winit::keyboard::ModifiersState::empty()
        );
    }

    #[test]
    fn interleaved_window_inputs_reload_each_origin_snapshot() {
        let after_window_a =
            input_modifiers_for_window(ModifiersState::SHIFT, ModifiersState::SUPER);
        let after_window_b = input_modifiers_for_window(after_window_a, ModifiersState::SHIFT);

        assert_eq!(after_window_a, ModifiersState::SUPER);
        assert_eq!(after_window_b, ModifiersState::SHIFT);
    }

    #[test]
    fn non_target_window_events_do_not_overwrite_shared_modifiers() {
        assert_eq!(
            shared_modifiers_after_window_update(
                ModifiersState::SHIFT,
                ModifiersState::empty(),
                false,
            ),
            ModifiersState::SHIFT
        );
        assert_eq!(
            shared_modifiers_after_focus_loss(ModifiersState::SHIFT, false),
            ModifiersState::SHIFT
        );
        assert_eq!(
            shared_modifiers_after_focus_loss(ModifiersState::SHIFT, true),
            ModifiersState::empty()
        );
    }
}

#[cfg(test)]
mod focus_loss_tests {
    use super::*;
    use crate::secure_input::{SecureInput, SecureInputBackend};

    struct Recording(Vec<bool>);
    impl SecureInputBackend for Recording {
        fn set_enabled(&mut self, enabled: bool) {
            self.0.push(enabled);
        }
    }

    fn window(id: u64) -> WindowId {
        WindowId::from(id)
    }

    // N01: `B Focused(true)` → `A Focused(false)` (macOS reorders the pair
    // when switching between our own windows). A's loss must not read as
    // "the app lost focus": `os_focused` still points at B.
    #[test]
    fn outgoing_window_loss_keeps_app_focus_when_successor_already_focused() {
        let (a, b) = (window(1), window(2));
        let os_focused = Some(b);
        assert_eq!(os_focused_after_focus_loss(os_focused, a), Some(b));
        assert_eq!(os_focused_after_focus_loss(Some(a), a), None);
        assert_eq!(os_focused_after_focus_loss(None, a), None);
    }

    // The Secure Keyboard Entry state driven from that app-level focus:
    // `A true → B true → A false` leaves the protection up; only `B false`
    // (the last window) releases it.
    #[test]
    fn secure_input_survives_intra_app_window_switch() {
        let (a, b) = (window(1), window(2));
        let mut secure = SecureInput::new();
        let mut backend = Recording(Vec::new());
        let mut os_focused = Some(a);
        secure.toggle(os_focused.is_some(), &mut backend);
        assert_eq!(backend.0, [true]);

        // B gains focus first …
        os_focused = Some(b);
        secure.on_focus_change(os_focused.is_some(), &mut backend);
        // … then A's loss arrives: still frontmost, nothing released.
        os_focused = os_focused_after_focus_loss(os_focused, a);
        secure.on_focus_change(os_focused.is_some(), &mut backend);
        assert_eq!(
            backend.0,
            [true],
            "A's stale loss must not release the switch"
        );

        // B's loss is the real backgrounding.
        os_focused = os_focused_after_focus_loss(os_focused, b);
        secure.on_focus_change(os_focused.is_some(), &mut backend);
        assert_eq!(backend.0, [true, false]);
    }

    // N03: a live left-button capture wins over the pane under the pointer,
    // so the release of a press in A that ends over B still routes to A.
    #[test]
    fn captured_pane_outranks_hovered_pane_for_button_events() {
        let (a, b, focused) = (PaneId::new(1), PaneId::new(2), PaneId::new(3));
        assert_eq!(mouse_gesture_pane(Some(a), Some(b), focused), a);
        assert_eq!(mouse_gesture_pane(None, Some(b), focused), b);
        assert_eq!(mouse_gesture_pane(None, None, focused), focused);
    }

    // Split-zoom review: with the pointer at rest over a pane sliding under
    // it, a press, release or wheel re-resolves the pointer whatever the
    // last motion found; at rest with no tween, only a changed hover does.
    // A scripted event names its pane and never re-resolves.
    #[test]
    fn a_zoom_tween_re_resolves_a_pointer_at_rest() {
        assert!(pointer_needs_reresolve(false, false, true));
        assert!(pointer_needs_reresolve(false, true, false));
        assert!(!pointer_needs_reresolve(false, false, false));
        assert!(!pointer_needs_reresolve(true, true, true));
    }

    // Codex review: left|right split, left pane zooming in. A press on the
    // right pane, still visible beside the growing clip, resolves its cell
    // from the right tile's origin; the press then focuses the right pane,
    // which re-zooms to it instantly and moves its grid to the content
    // rect's origin. The cell under the pointer changes, so the press must
    // re-resolve before it starts a selection or sends a mouse report.
    #[test]
    fn a_press_that_re_zooms_re_resolves_the_pointer() {
        use crate::anim::DUR_SPLIT_ZOOM;
        use crate::split_tree::{
            HitTarget, Point, Rect, SplitZoomAnim, hit_test, pane_mapping_rect,
            transition_hit_layout, zoom_frame,
        };
        let (left, right) = (PaneId::new(1), PaneId::new(2));
        let bounds = Rect::new(0, 0, 800, 600);
        let (left_tile, right_tile) = (Rect::new(0, 0, 400, 600), Rect::new(400, 0, 400, 600));
        let start = std::time::Instant::now();
        let anim = SplitZoomAnim::zoom_in(left, start);
        let frame = zoom_frame(&anim, left_tile, bounds, start + DUR_SPLIT_ZOOM / 4);
        let pointer = Point::new(780, 300);
        let layout = transition_hit_layout(&[(left, left_tile), (right, right_tile)], &frame);
        assert_eq!(hit_test(&layout, pointer), Some(HitTarget::Pane(right)));
        let col = |rect: Rect| (pointer.x - rect.x) / 10;
        let at_press = col(pane_mapping_rect(right, right_tile, &frame));
        let after_focus = col(bounds);
        assert_ne!(at_press, after_focus);
        assert!(press_focus_moved_layout(false, Some(left), Some(right)));
        assert!(!press_focus_moved_layout(false, Some(left), Some(left)));
        assert!(!press_focus_moved_layout(false, None, None));
        assert!(!press_focus_moved_layout(true, Some(left), Some(right)));
    }
}
