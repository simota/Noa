use super::*;
use crate::auto_approve::{
    self, Approval, AutoApproveSignature, DetectContext, MatchedPrompt, PromptKind,
};
use crate::io_thread::{AutoApproveFeedback, QueueInputResult, set_tab_auto_approve_enabled};
use crate::session_store::{AutoApproveAuditEntry, SessionDelta};
use crate::sidebar::agent_display_name;

const AUTO_APPROVE_FLASH_DURATION: Duration = Duration::from_millis(700);

fn local_io_threads(
    state: &WindowState,
) -> impl Iterator<Item = &crate::io_thread::IoThreadHandle> {
    state
        .surfaces
        .values()
        .filter_map(|surface| match &surface.transport {
            SurfaceTransport::Local(local) => local.io_thread.as_ref(),
            SurfaceTransport::Remote(_) => None,
        })
}

impl App {
    pub(super) fn handle_auto_approve(
        &mut self,
        id: SessionCardId,
        signature: AutoApproveSignature,
        region_hash: u64,
        disable_after: bool,
    ) {
        let window_id = WindowId::from(id.window_id.0);
        let pane_id = id.pane_id;
        if self.is_quick_terminal_window(window_id) || self.is_scratch_terminal_window(window_id) {
            return;
        }

        let Some((feedback_tx, pane_live, auto_enabled)) =
            self.windows.get(&window_id).and_then(|state| {
                state.surfaces.get(&pane_id).and_then(|surface| {
                    let SurfaceTransport::Local(local) = &surface.transport else {
                        return None;
                    };
                    Some((
                        local.auto_approve_feedback_tx.clone(),
                        state.contains_pane(pane_id),
                        state.auto_approve_enabled.load(Ordering::Relaxed),
                    ))
                })
            })
        else {
            return;
        };
        let reject = |why: &str| {
            if auto_approve::trace_enabled() {
                eprintln!("[auto-approve] reject {signature:?}: {why}");
            }
            let _ = feedback_tx.send(AutoApproveFeedback {
                signature,
                region_hash,
                accepted: false,
            });
        };
        let trust_anyway =
            signature.kind() == PromptKind::Trust && auto_approve::trust_in_every_tab();
        if !pane_live || !(auto_enabled || trust_anyway) {
            reject(if pane_live { "mode off" } else { "pane gone" });
            return;
        }

        let agent = signature.agent();
        if !self
            .session_store
            .get(&id)
            .is_some_and(|card| card.agent.can_auto_approve(agent))
        {
            reject("pane executable does not match the prompt's agent");
            return;
        }

        let live_match = {
            let Some(surface) = self
                .windows
                .get(&window_id)
                .and_then(|state| state.surfaces.get(&pane_id))
            else {
                reject("surface gone");
                return;
            };
            let terminal = surface.terminal.lock();
            let ctx = DetectContext {
                now: Instant::now(),
                alt_screen: terminal.active_is_alt,
                scrollback_offset: terminal.viewport_offset(),
                guards: *surface.auto_approve_guards.lock(),
                agent_awaits_answer: terminal.agent_awaits_answer(),
            };
            let rows = auto_approve::live_rows_from_terminal(&terminal);
            let cursor = terminal.active().cursor;
            auto_approve::rescan_signature(
                &rows,
                signature,
                Point {
                    x: cursor.x,
                    y: cursor.y,
                },
                ctx,
            )
        };
        if live_match.is_none_or(|matched| matched.region_hash != region_hash) {
            reject("prompt changed or suppressed at injection time");
            return;
        }

        match self.queue_pane_pty_bytes(window_id, pane_id, signature.bytes()) {
            QueueInputResult::Queued | QueueInputResult::Deferred => {}
            QueueInputResult::Dropped | QueueInputResult::Disconnected => {
                reject("pty input queue refused the bytes");
                return;
            }
        }
        if auto_approve::trace_enabled() {
            eprintln!("[auto-approve] sent {signature:?} to {agent:?}");
        }
        let _ = feedback_tx.send(AutoApproveFeedback {
            signature,
            region_hash,
            accepted: true,
        });

        self.session_store.record_auto_approve(
            id,
            AutoApproveAuditEntry {
                at: crate::localtime::wall_clock_now(),
                agent: agent_display_name(agent, "").to_string(),
                prompt: signature.label().to_string(),
            },
        );
        self.auto_approve_flash_until
            .insert(id, Instant::now() + AUTO_APPROVE_FLASH_DURATION);

        if disable_after && auto_enabled {
            if let Some(state) = self.windows.get(&window_id) {
                set_tab_auto_approve_enabled(
                    &state.auto_approve_enabled,
                    false,
                    local_io_threads(state),
                );
            }
            self.session_store
                .set_auto_approve_for_window(id.window_id, false);
            self.sync_macos_auto_approve_menu_state(window_id);
            self.apply_session_delta(SessionDelta::Attention { id });
        }

        self.mark_overview_tile_dirty(OverviewTileId::new(window_id, pane_id));
        self.request_sidebar_redraw();
        self.request_window_redraw(window_id);
    }

    /// Switch `auto-approve-trust`, waking every local pane when it turns on
    /// so a trust screen already static on one is answered without waiting
    /// for new pty output.
    pub(super) fn apply_auto_approve_trust(&self, enabled: bool) {
        set_tab_auto_approve_enabled(
            auto_approve::trust_in_every_tab_flag(),
            enabled,
            self.windows.values().flat_map(local_io_threads),
        );
    }

    /// The permission dialog `id`'s pane shows that one press of Approve
    /// answers, with the screen's live rows it was found in. `None` for a
    /// remote pane, or one whose foreground program is not the agent the
    /// dialog belongs to.
    pub(super) fn person_prompt(&self, id: SessionCardId) -> Option<(MatchedPrompt, Vec<String>)> {
        let agent = self.session_store.get(&id)?.agent;
        if !agent.can_auto_approve(agent.kind) {
            return None;
        }
        let surface = self
            .windows
            .get(&WindowId::from(id.window_id.0))?
            .surfaces
            .get(&id.pane_id)?;
        let SurfaceTransport::Local(_) = &surface.transport else {
            return None;
        };
        let terminal = surface.terminal.lock();
        let rows = auto_approve::live_rows_from_terminal(&terminal);
        let cursor = terminal.active().cursor;
        let matched = auto_approve::find_person_prompt(
            &rows,
            Point {
                x: cursor.x,
                y: cursor.y,
            },
            agent.kind,
            terminal.agent_awaits_answer(),
        )?;
        Some((matched, rows))
    }

    /// Approve pressed in Ember or the permission panel: answer the dialog
    /// on `id`'s screen now with its first choice. Nothing is sent when no
    /// dialog is there any more (already answered, or scrolled away).
    pub(super) fn approve_pane(&mut self, id: SessionCardId) -> bool {
        let Some((matched, _)) = self.person_prompt(id) else {
            return false;
        };
        self.approve_prompt(id, &matched)
    }

    /// Answers `matched`, the dialog just read from `id`'s screen, with its
    /// first choice.
    pub(super) fn approve_prompt(&mut self, id: SessionCardId, matched: &MatchedPrompt) -> bool {
        let window_id = WindowId::from(id.window_id.0);
        let mut approvals = std::mem::take(&mut self.person_approvals);
        let approval = approvals.approve(id, matched.region_hash, Instant::now(), || {
            matches!(
                self.queue_pane_pty_bytes(window_id, id.pane_id, matched.signature.bytes()),
                QueueInputResult::Queued | QueueInputResult::Deferred
            )
        });
        self.person_approvals = approvals;
        if approval == Approval::Sent {
            self.mark_overview_tile_dirty(OverviewTileId::new(window_id, id.pane_id));
            self.request_sidebar_redraw();
            self.request_window_redraw(window_id);
        }
        approval != Approval::NotSent
    }

    pub(super) fn toggle_auto_approve(&mut self) {
        let Some(window_id) = self.focused else {
            return;
        };
        if self.is_quick_terminal_window(window_id) || self.is_scratch_terminal_window(window_id) {
            return;
        }
        let Some(state) = self.windows.get(&window_id) else {
            return;
        };
        let enabled = !state.auto_approve_enabled.load(Ordering::Relaxed);
        self.set_tab_auto_approve(window_id, enabled);
    }

    /// Set `window_id`'s per-tab auto approval, as Toggle Auto Approve does.
    pub(in crate::app) fn set_tab_auto_approve(&mut self, window_id: WindowId, enabled: bool) {
        let Some(state) = self.windows.get(&window_id) else {
            return;
        };
        set_tab_auto_approve_enabled(
            &state.auto_approve_enabled,
            enabled,
            local_io_threads(state),
        );
        self.session_store
            .set_auto_approve_for_window(SessionWindowId(u64::from(window_id)), enabled);
        // The menu mirrors the focused tab; a background tab's change shows
        // when it is focused (`WindowEvent::Focused`).
        if self.focused == Some(window_id) {
            self.sync_macos_auto_approve_menu_state(window_id);
        }
        self.request_sidebar_redraw();
        self.request_window_redraw(window_id);
    }

    #[cfg(target_os = "macos")]
    pub(in crate::app) fn sync_macos_auto_approve_menu_state(&self, window_id: WindowId) {
        let Some(menu) = self.macos_menu.as_ref() else {
            return;
        };
        let enabled = self
            .windows
            .get(&window_id)
            .is_some_and(|state| state.auto_approve_enabled.load(Ordering::Relaxed));
        menu.set_auto_approve_checked(enabled);
    }

    #[cfg(not(target_os = "macos"))]
    pub(in crate::app) fn sync_macos_auto_approve_menu_state(&self, _window_id: WindowId) {}

    /// Name what ⌘W closes in the native menus, judged as `CloseTab` judges
    /// it (`close_targets_pane`): a focused float, else the focused pane
    /// while the tab is split, else the tab.
    #[cfg(target_os = "macos")]
    pub(in crate::app) fn sync_macos_close_menu_label(&self) {
        let Some(menu) = self.macos_menu.as_ref() else {
            return;
        };
        let pane = self
            .focused
            .and_then(|window_id| self.windows.get(&window_id))
            .is_some_and(|state| {
                close_targets_pane(state.is_float(state.focused_pane), state.pane_count())
            });
        menu.set_close_targets_pane(pane);
        let in_a_mirror = self
            .focused
            .is_some_and(|window_id| self.mirror_device(window_id).is_some());
        menu.set_in_a_mirror(in_a_mirror);
    }

    pub(in crate::app) fn mark_focused_pane_user_input(&mut self, window_id: WindowId) {
        let Some(pane_id) = self.windows.get(&window_id).map(|state| state.focused_pane) else {
            return;
        };
        self.mark_pane_user_input(window_id, pane_id);
    }

    pub(in crate::app) fn mark_pane_user_input(&mut self, window_id: WindowId, pane_id: PaneId) {
        self.mark_pane_auto_approve_input(window_id, pane_id, false);
    }

    pub(in crate::app) fn mark_pane_paste_input(&mut self, window_id: WindowId, pane_id: PaneId) {
        self.mark_pane_auto_approve_input(window_id, pane_id, true);
    }

    fn mark_pane_auto_approve_input(&mut self, window_id: WindowId, pane_id: PaneId, paste: bool) {
        let Some(surface) = self
            .windows
            .get(&window_id)
            .and_then(|state| state.surfaces.get(&pane_id))
        else {
            return;
        };
        let now = Instant::now();
        let mut guards = surface.auto_approve_guards.lock();
        if paste {
            guards.mark_paste(now);
        } else {
            guards.mark_user_input(now);
        }
    }
}
