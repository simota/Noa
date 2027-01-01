use super::*;

fn arm_attention_flash(
    flashes: &mut HashMap<SessionCardId, Instant>,
    id: SessionCardId,
    already_pending: bool,
    now: Instant,
) {
    if !already_pending {
        flashes.insert(id, now + ATTENTION_FLASH_DURATION);
    }
}

fn newly_reported(delta: &SessionDelta) -> Option<&noa_grid::AgentStatus> {
    match delta {
        SessionDelta::AgentStatus {
            status,
            reports: 1..,
            ..
        } => status.as_ref(),
        _ => None,
    }
}

fn ends_a_turn(delta: &SessionDelta, card: Option<&SessionCard>) -> bool {
    newly_reported(delta).is_some_and(|status| status.state == noa_grid::AgentState::Finished)
        && card.is_some_and(|card| !card.agent_ended())
}

fn asks_anew(delta: &SessionDelta, card: Option<&SessionCard>) -> bool {
    newly_reported(delta).is_some_and(|status| {
        status.state.needs_attention()
            && card.is_some_and(|card| card.agent_status.as_ref() != Some(status))
    })
}

fn progress_flash_for_delta(delta: &SessionDelta) -> Option<(ProgressFlashKind, Duration)> {
    match delta {
        SessionDelta::ProgressComplete { .. } => {
            Some((ProgressFlashKind::Success, PROGRESS_SUCCESS_FLASH_DURATION))
        }
        SessionDelta::ProgressError { .. } => {
            Some((ProgressFlashKind::Error, PROGRESS_ERROR_FLASH_DURATION))
        }
        _ => None,
    }
}

fn delta_changes_overview_label(delta: &SessionDelta) -> bool {
    matches!(
        delta,
        SessionDelta::Bell { .. }
            | SessionDelta::Attention { .. }
            | SessionDelta::Progress { .. }
            | SessionDelta::AgentStatus { .. }
    )
}

/// The directory to re-poll the git branch for after `delta`, if any
/// (FR-8, REL-06). Beyond a cwd change (or a new card), a branch can change
/// in place — `git switch` in the same directory — so the poll also follows
/// a shell command ending (`busy` falling) and an agent's turn ending
/// (`finished`/`input`/`error`). A card with no cwd of its own (an agent
/// spawned without a shell sends no OSC 7) polls `spawn_cwd`. The worker's
/// per-cwd throttle bounds the extra polls.
fn branch_poll_cwd(
    delta: &SessionDelta,
    card: Option<&crate::session_store::SessionCard>,
    spawn_cwd: Option<&str>,
) -> Option<String> {
    let own_or_spawn = |cwd: &str| {
        if cwd.is_empty() {
            spawn_cwd.map(str::to_string)
        } else {
            Some(cwd.to_string())
        }
    };
    match delta {
        SessionDelta::Upsert { cwd, busy, .. } => match card {
            None => own_or_spawn(cwd),
            Some(card) if !cwd.is_empty() && &card.cwd != cwd => Some(cwd.clone()),
            Some(card) if card.busy && !busy => own_or_spawn(cwd),
            Some(_) => None,
        },
        SessionDelta::AgentStatus {
            status: Some(status),
            ..
        } => {
            let card = card?;
            let ends_turn = matches!(
                status.state,
                noa_grid::AgentState::Finished
                    | noa_grid::AgentState::Input
                    | noa_grid::AgentState::Error
            );
            let became = card.agent_status.as_ref().map(|old| old.state) != Some(status.state);
            (ends_turn && became)
                .then(|| own_or_spawn(&card.cwd))
                .flatten()
        }
        _ => None,
    }
}

impl App {
    /// The GUI-agnostic card key for a window/pane (NFR-6): winit's stable
    /// `WindowId` ↔ `u64` mapping is the single conversion point, matching what
    /// the io thread posts.
    pub(in crate::app) fn session_card_id(window_id: WindowId, pane_id: PaneId) -> SessionCardId {
        SessionCardId::new(SessionWindowId(u64::from(window_id)), pane_id)
    }

    /// The [`SessionWindowId`]s of every tab sharing `window_id`'s logical
    /// window (`WindowGroupId`), for scoping the sidebar to one window
    /// (R1/R2). Empty when `window_id` has no entry in `self.windows` (a
    /// window mid-teardown), degrading to the header-only empty-store draw
    /// path.
    pub(in crate::app) fn session_windows_for_window(
        &self,
        window_id: WindowId,
    ) -> HashSet<SessionWindowId> {
        let Some(target_group) = self.windows.get(&window_id).map(|state| state.group) else {
            return HashSet::new();
        };
        let pairs = self.window_order.iter().filter_map(|id| {
            self.windows
                .get(id)
                .map(|state| (SessionWindowId(u64::from(*id)), state.group))
        });
        windows_in_group(pairs, target_group)
    }

    /// The cards `window_id`'s sidebar lists, in display order: every pane of
    /// its logical window except floating panes.
    pub(in crate::app) fn sidebar_card_ids(&self, window_id: WindowId) -> Vec<SessionCardId> {
        let windows = self.session_windows_for_window(window_id);
        let mut ids = self.session_store.ordered_ids_for_windows(&windows);
        ids.retain(|id| !self.session_card_is_float(id));
        ids
    }

    /// Apply one io-thread [`SessionDelta`] to the store (FR-1) and repaint any
    /// window whose sidebar is showing, so a card's cwd/preview/bell refresh is
    /// visible. The main thread owns the store, so this is the only apply site.
    ///
    /// Deltas for an ineligible (quick-terminal) window are dropped here
    /// (FR-14/AC-16b): a QT pane shares the app-wide publish gate, so without
    /// this guard its output would leak a card into every window's sidebar
    /// whenever a sidebar is open elsewhere. Because the card never enters, no
    /// reconcile is needed when the quick terminal is torn down. Only the
    /// pane currently being read is exempt from unread notifications.
    pub(in crate::app) fn apply_session_delta(&mut self, delta: SessionDelta) {
        let window_id = WindowId::from(delta.id().window_id.0);
        // An agent session's bell is an interaction request, not a generic beep
        // (FR-A3): escalate it to an attention delta before the eligibility gate
        // so it flows through the same path as an OSC 9/777 request.
        let delta = self.escalate_agent_bell(delta);
        if !session_delta_should_apply(
            &delta,
            self.window_sidebar_eligible(window_id),
            self.session_card_is_focused(delta.id()),
        ) {
            return;
        }
        // Emphasize only the false→true attention transition. A repeat request
        // cannot restart the effect while attention is already pending, and an
        // unknown card gets no stray timer entry because `apply` drops it.
        if let SessionDelta::Attention { id } = &delta
            && let Some(card) = self.session_store.get(id)
        {
            arm_attention_flash(
                &mut self.attention_flash_until,
                *id,
                card.attention,
                Instant::now(),
            );
        }
        if let Some((kind, duration)) = progress_flash_for_delta(&delta)
            && self.session_store.get(&delta.id()).is_some()
        {
            self.progress_flashes.insert(
                delta.id(),
                ProgressFlash {
                    kind,
                    until: Instant::now() + duration,
                },
            );
        }
        // A cwd change, a finished command or agent turn triggers a branch +
        // icon poll on the dedicated worker (FR-8/FR-9), never on the io read
        // loop (NFR-2/AC-18). Compared before `apply` moves the delta.
        let surface = self
            .windows
            .get(&window_id)
            .and_then(|state| state.surfaces.get(&delta.id().pane_id));
        let spawn_cwd = surface
            .and_then(|surface| surface.orchestration.as_ref())
            .and_then(|orchestration| orchestration.cwd.as_deref());
        if !surface.is_some_and(Surface::is_remote)
            && let Some(cwd) =
                branch_poll_cwd(&delta, self.session_store.get(&delta.id()), spawn_cwd)
        {
            self.request_branch_poll(delta.id(), cwd);
        }
        // Bell/attention/progress also surface in the searchable Overview
        // label. Remember that before `apply` moves the delta; the shared
        // label-dirty path below invalidates the filter after the new state is
        // visible and redraws every tile when the live result set can reflow.
        let mut flags_overview_tile = delta_changes_overview_label(&delta);
        let upsert_window = match &delta {
            SessionDelta::Upsert { id, .. } => Some(id.window_id),
            _ => None,
        };
        let pane_id = delta.id().pane_id;
        let card = self.session_store.get(&delta.id());
        let ended_turn = ends_a_turn(&delta, card).then(|| delta.id());
        let is_read_there = surface.is_some_and(Surface::is_read_at_the_host);
        let agent_notification = (asks_anew(&delta, card) && !is_read_there).then(|| delta.id());
        // panel-metrics-view FR-7: a metrics tick refreshes the open
        // process-monitor overlay's rows (checked before `apply` moves the
        // delta) — a no-op when the overlay is closed.
        let is_metrics_delta = matches!(delta, SessionDelta::Metrics { .. });
        // Output ticks redraw the sidebar but rarely change what its
        // accessibility rows say; only a new name, cwd or busy state does.
        let changes_ax_rows = match &delta {
            SessionDelta::Upsert {
                id,
                name,
                cwd,
                busy,
                ..
            } => self
                .session_store
                .get(id)
                .is_none_or(|card| &card.name != name || &card.cwd != cwd || card.busy != *busy),
            SessionDelta::Progress { .. }
            | SessionDelta::ProgressComplete { .. }
            | SessionDelta::ProgressError { .. }
            | SessionDelta::Metrics { .. } => false,
            _ => true,
        };
        // Checked before `apply` moves the delta; drives the tab-title repaint
        // below (a process change is otherwise invisible to the render path,
        // which reads the store, not the delta stream).
        let is_process_delta = matches!(delta, SessionDelta::Process { .. });
        // A process change can clear a departed agent's status, which the
        // Overview label shows like an `AgentStatus` delta would.
        let card_id = delta.id();
        let had_status = is_process_delta
            && self
                .session_store
                .get(&card_id)
                .is_some_and(|card| card.agent_status.is_some());
        self.session_store.apply(delta);
        if had_status
            && self
                .session_store
                .get(&card_id)
                .is_some_and(|card| card.agent_status.is_none())
        {
            flags_overview_tile = true;
        }
        if let Some(id) = agent_notification {
            if !self.session_card_is_focused(id)
                && self.posts_notices_of(id)
                && let Some(card) = self.session_store.get(&id)
                && let Some(status) = &card.agent_status
            {
                crate::macos_sidebar_ax::announce(&format!(
                    "{}: {}",
                    card.display_name(),
                    status.state.label()
                ));
            }
            self.apply_session_delta(SessionDelta::Attention { id });
        }
        if let Some(id) = ended_turn
            && !self.session_card_is_focused(id)
        {
            self.session_store.mark_turn_unseen(id);
        }
        if is_metrics_delta {
            self.refresh_process_monitor();
        }
        if let Some(session_window_id) = upsert_window
            && let Some(state) = self.windows.get(&WindowId::from(session_window_id.0))
        {
            self.session_store.set_auto_approve_for_window(
                session_window_id,
                state.auto_approve_enabled.load(Ordering::Relaxed),
            );
        }
        if changes_ax_rows {
            self.mark_sidebar_ax_dirty();
        }
        self.redraw_sidebars();
        // A foreground-process change also feeds the dynamic tab-title fallback
        // (geometry::resolved_tab_title), so repaint the affected window even
        // when its sidebar is closed. cwd (OSC 7) and OSC 0/2 title changes
        // already ride the io thread's own Redraw, so they need no nudge here.
        if is_process_delta {
            self.request_window_redraw(window_id);
        }
        if flags_overview_tile {
            self.mark_overview_label_dirty(OverviewTileId::new(window_id, pane_id));
        }
    }

    /// Escalate an agent session's bell to an attention request (FR-A3): a bell
    /// from a card that identifies a known coding agent
    /// (`claude`/`codex`/`agy`/…) means it wants the user, so it becomes an
    /// `Attention` delta; a generic bell is returned unchanged. On the first
    /// escalation of an unfocused window, bounce the Dock once (FR-A5) — no OS
    /// notification, since bells are frequent. Any other delta passes through.
    fn escalate_agent_bell(&self, delta: SessionDelta) -> SessionDelta {
        let SessionDelta::Bell { id } = delta else {
            return delta;
        };
        let Some(card) = self.session_store.get(&id) else {
            return delta;
        };
        if !crate::sidebar::bell_escalates_to_attention(card.agent.kind) {
            return delta;
        }
        // Bounce the Dock only on the transition into attention for an unfocused
        // window, so a burst of bells doesn't bounce repeatedly.
        let window_id = WindowId::from(id.window_id.0);
        if !card.attention && self.os_focused != Some(window_id) && self.posts_notices_of(id) {
            self.request_window_attention(window_id);
        }
        SessionDelta::Attention { id }
    }

    /// Keep each window's session sidebar in the accessibility tree (SB-8):
    /// one row per visible card, labelled with what the card shows (and what
    /// it has to cut), the current card selected, plus the `+` button.
    /// Runs only after something marked the rows dirty, and hashes what the
    /// rows are built from first, so an unchanged sidebar formats no label.
    #[cfg(target_os = "macos")]
    pub(in crate::app) fn sync_sidebar_accessibility(&mut self) {
        use std::hash::{Hash, Hasher};
        let window_ids: Vec<WindowId> = self.windows.keys().copied().collect();
        self.sidebar_ax.retain(|id, _| window_ids.contains(id));
        for window_id in window_ids {
            let Some(state) = self.windows.get(&window_id) else {
                continue;
            };
            // A tab behind another in a shared OS window shows no sidebar of
            // its own (`leave_os_window_chrome`); the tab in front speaks for
            // the window.
            if state.background_tab {
                continue;
            }
            let inset = self.window_sidebar_inset_px(window_id);
            if inset != 0 && self.tabs_in_sidebar(window_id) {
                let (signature, sidebar) = self.tab_rows_ax(window_id, inset);
                let ax = self.sidebar_ax.entry(window_id).or_default();
                if ax.is_current(signature) {
                    continue;
                }
                let scale = state.window.scale_factor();
                let window = state.window.clone();
                if let Some(ax) = self.sidebar_ax.get_mut(&window_id) {
                    ax.sync(&window, scale, sidebar, &self.proxy);
                }
                continue;
            }
            let ids = if inset == 0 {
                Vec::new()
            } else {
                self.sidebar_card_ids(window_id)
            };
            let selected = Self::session_card_id(window_id, state.focused_pane);
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            (
                inset,
                state.sidebar_scroll,
                state.window.inner_size().height,
            )
                .hash(&mut hasher);
            (selected.window_id.0, selected.pane_id.get()).hash(&mut hasher);
            for id in &ids {
                (id.window_id.0, id.pane_id.get()).hash(&mut hasher);
                if let Some(card) = self.session_store.get(id) {
                    (card.display_name(), &card.cwd, &card.branch, &card.process).hash(&mut hasher);
                    (
                        card.attention,
                        card.unread_bell,
                        card.busy,
                        card.auto_approve_enabled,
                    )
                        .hash(&mut hasher);
                    card.agent_status
                        .as_ref()
                        .map(|status| (status.state.label(), &status.detail))
                        .hash(&mut hasher);
                    self.tab_title_override_for_card(id).hash(&mut hasher);
                }
            }
            let signature = hasher.finish();
            let ax = self.sidebar_ax.entry(window_id).or_default();
            if ax.is_current(signature) {
                continue;
            }
            let sidebar = if inset == 0 {
                crate::macos_sidebar_ax::AxSidebar::default()
            } else {
                let bounds = self.sidebar_layout_bounds(window_id, inset);
                let layout =
                    self.sidebar_metrics(window_id)
                        .layout(bounds, &ids, state.sidebar_scroll);
                let home = std::env::var("HOME").ok();
                let now = crate::localtime::wall_clock_now();
                let cards = layout
                    .cards
                    .iter()
                    .filter(|rects| rects.bounds.h > 0)
                    .filter_map(|rects| {
                        let card = self.session_store.get(&rects.id)?;
                        let tab_title = self.tab_title_override_for_card(&rects.id);
                        let home = self.home_of_card(&rects.id, home.as_deref());
                        let lines = card_lines(card, now, home, tab_title.as_deref());
                        Some(crate::macos_sidebar_ax::AxCard {
                            id: rects.id,
                            tab_row: false,
                            label: sidebar_card_ax_label(card, &lines),
                            selected: rects.id == selected,
                            rect: rects.bounds,
                        })
                    })
                    .collect();
                crate::macos_sidebar_ax::AxSidebar {
                    band: Some(PaneRectApp::new(
                        0,
                        0,
                        inset,
                        state.window.inner_size().height,
                    )),
                    new_button: Some(layout.new_button),
                    cards,
                }
            };
            let scale = state.window.scale_factor();
            let window = state.window.clone();
            if let Some(ax) = self.sidebar_ax.get_mut(&window_id) {
                ax.sync(&window, scale, sidebar, &self.proxy);
            }
        }
    }

    /// Queue a branch/icon poll for a card whose cwd just changed (FR-8/FR-9).
    /// Forwarded to the dedicated worker thread so `git` never runs on the io
    /// read loop (NFR-2). A no-op if the worker has already been torn down.
    fn request_branch_poll(&self, id: SessionCardId, cwd: String) {
        if let Some(worker) = self.branch_poll.as_ref() {
            worker.request(id, cwd);
        }
    }

    /// Whether `window_id`'s logical window (tab group) currently shows its
    /// sidebar (FR-4). Visibility is tracked per group so every tab of one
    /// native window agrees, while other windows keep their own state.
    pub(in crate::app) fn window_sidebar_visible(&self, window_id: WindowId) -> bool {
        self.windows
            .get(&window_id)
            .is_some_and(|state| self.sidebar_visible_groups.contains(&state.group))
    }

    /// Whether any eligible window is currently showing session cards: the
    /// io-thread preview gate and the card timers key off this.
    pub(in crate::app) fn any_session_cards_visible(&self) -> bool {
        self.windows.keys().any(|window_id| {
            !self.sidebar_lists_tabs(*window_id)
                && self.window_sidebar_visible(*window_id)
                && self.window_sidebar_eligible(*window_id)
        })
    }

    /// Request a redraw of every window currently showing its sidebar. Cheap:
    /// the sidebar is off by default and rarely on more than one window.
    /// What the sidebar shows changed, so its accessibility rows are synced
    /// again too.
    pub(in crate::app) fn request_sidebar_redraw(&mut self) {
        self.mark_sidebar_ax_dirty();
        self.redraw_sidebars();
    }

    /// Have the next event-loop pass bring the sidebar's accessibility rows
    /// up to date. A no-op off macOS, which has no such rows.
    pub(in crate::app) fn mark_sidebar_ax_dirty(&mut self) {
        #[cfg(target_os = "macos")]
        {
            self.sidebar_ax_dirty = true;
        }
    }

    fn redraw_sidebars(&self) {
        for (window_id, state) in self.windows.iter() {
            if self.window_sidebar_visible(*window_id) && self.window_sidebar_eligible(*window_id) {
                state.window.request_redraw();
            }
        }
    }

    /// Reconcile the sidebar hover state for `window_id` from the pointer at
    /// `point` (window px, or `None` when the pointer left the surface): the
    /// toolbar `+` button (hover style + pointer cursor) and the hovered card
    /// (lifted face + visible `…` glyph). On a change it repaints the sidebar.
    /// Returns whether the pointer is currently over the `+` button, so the
    /// caller can gate the cursor icon without recomputing the hit-test.
    pub(in crate::app) fn update_sidebar_button_hover(
        &mut self,
        window_id: WindowId,
        point: Option<split_tree::Point>,
    ) -> bool {
        let inset = self.window_sidebar_inset_px(window_id);
        let point = point.filter(|point| inset != 0 && point.x < inset);
        if self.tabs_in_sidebar(window_id) {
            let hovered = point.and_then(|point| self.tab_row_hit(window_id, point))
                == Some(crate::sidebar::TabRowHit::NewTab);
            if let Some(state) = self.windows.get_mut(&window_id)
                && state.sidebar_button_hover != hovered
            {
                state.sidebar_button_hover = hovered;
                state.window.request_redraw();
            }
            return hovered;
        }
        let hit = point.and_then(|point| -> Option<crate::sidebar::SidebarHit> {
            let state = self.windows.get(&window_id)?;
            // No card hover feedback while a drag-reorder floats a card
            // over the list — the float carries the emphasis.
            if state.sidebar_drag.is_some_and(|drag| drag.active) {
                return None;
            }
            let metrics = self.sidebar_metrics(window_id);
            let bounds = self.sidebar_layout_bounds(window_id, inset);
            let ids = self.sidebar_card_ids(window_id);
            metrics.hit_test(bounds, &ids, state.sidebar_scroll, point)
        });
        let hovered = matches!(hit, Some(crate::sidebar::SidebarHit::NewSession));
        let hovered_card = match hit {
            Some(crate::sidebar::SidebarHit::Card(id))
            | Some(crate::sidebar::SidebarHit::CardMenu(id)) => Some(id),
            _ => None,
        };
        if let Some(state) = self.windows.get_mut(&window_id)
            && (state.sidebar_button_hover != hovered || state.sidebar_card_hover != hovered_card)
        {
            state.sidebar_button_hover = hovered;
            state.sidebar_card_hover = hovered_card;
            state.window.request_redraw();
        }
        hovered
    }

    /// Every live session-card id across all sidebar-eligible windows
    /// (quick-terminal excluded — FR-14). The GC choke point feeds this to
    /// [`SessionStore::reconcile_sessions`].
    pub(in crate::app) fn live_session_card_ids(&self) -> Vec<SessionCardId> {
        let mut ids = Vec::new();
        for (window_id, state) in &self.windows {
            if self.is_quick_terminal_window(*window_id)
                || self.is_scratch_terminal_window(*window_id)
            {
                continue;
            }
            for pane_id in state.surfaces.keys() {
                ids.push(Self::session_card_id(*window_id, *pane_id));
            }
        }
        ids
    }

    /// Drop every store entry whose session no longer exists (FR-12). Funnelled
    /// through by all five teardown sites (close_tab / close_pane /
    /// close_pane_after_pty_exit / window remove / quit) so the store cannot
    /// outlive the panes it mirrors (Omen T7); `close_pane_after_pty_exit` and
    /// window-remove reach it transitively via `close_pane`/`close_tab`.
    pub(in crate::app) fn reconcile_session_store(&mut self) {
        let live = self.live_session_card_ids();
        let live_panes: HashSet<_> = self
            .windows
            .values()
            .flat_map(|state| state.surfaces.keys().copied())
            .collect();
        self.prompt_drafts
            .retain(|pane, _| live_panes.contains(pane));
        #[cfg(target_os = "macos")]
        if self
            .text_panel
            .as_ref()
            .is_some_and(|panel| !live_panes.contains(&panel.pane_id()))
        {
            self.text_panel = None;
        }
        self.session_store.reconcile_sessions(&live);
        // Prune foreground-process probes for torn-down sessions at the same
        // choke point, so a closed pane's dup'd fd is released.
        if let Some(worker) = self.branch_poll.as_ref() {
            worker.retain_process_probes(&live);
        }
        // Drop transient attention emphasis for sessions that no longer exist.
        self.attention_flash_until.retain(|id, _| live.contains(id));
        self.progress_flashes.retain(|id, _| live.contains(id));
        // An inline rename on a torn-down card has nothing to commit to — and
        // one whose *editing* window closed is just as stranded: the card can
        // belong to another window in the group and stay live, but key routing
        // requires the session's own window, so not even Escape would reach it.
        if self.sidebar_rename.as_ref().is_some_and(|session| {
            !live.contains(&session.card) || !self.windows.contains_key(&session.window_id)
        }) {
            self.sidebar_rename = None;
        }
        if let Some(window_id) = self.os_focused {
            self.clear_focused_session_bell(window_id);
        }
    }

    fn session_card_is_focused(&self, id: SessionCardId) -> bool {
        let window_id = WindowId::from(id.window_id.0);
        !self.overview_visible
            && self.os_focused == Some(window_id)
            && self
                .windows
                .get(&window_id)
                .is_some_and(|state| state.focused_pane == id.pane_id)
    }

    pub(in crate::app) fn clear_focused_session_bell(&mut self, window_id: WindowId) {
        let Some(pane_id) = self.windows.get(&window_id).map(|state| state.focused_pane) else {
            return;
        };
        let id = Self::session_card_id(window_id, pane_id);
        if !self.session_card_is_focused(id) {
            return;
        }
        self.acknowledge_session_card(window_id, pane_id);
    }

    /// Clear one pane's unread bell and attention. Returns whether it had
    /// either.
    pub(in crate::app) fn acknowledge_session_card(
        &mut self,
        window_id: WindowId,
        pane_id: PaneId,
    ) -> bool {
        let id = Self::session_card_id(window_id, pane_id);
        let had_unread = self
            .session_store
            .get(&id)
            .is_some_and(|card| card.attention || card.unread_bell);
        self.session_store.clear_bell_for_card(id);
        self.attention_flash_until.remove(&id);
        self.request_sidebar_redraw();
        self.mark_overview_label_dirty(OverviewTileId::new(window_id, pane_id));
        had_unread
    }

    /// Whether a window may host a sidebar (FR-14, scratch-terminal R6):
    /// everything but the quick-terminal window and the scratch terminal
    /// popup.
    pub(in crate::app) fn window_sidebar_eligible(&self, window_id: WindowId) -> bool {
        crate::sidebar::is_sidebar_eligible(
            self.is_quick_terminal_window(window_id) || self.is_scratch_terminal_window(window_id),
        )
    }

    /// The sidebar's pixel inset for a window's pane area (FR-4/FR-14): the
    /// configured points times this window's scale factor when the sidebar is
    /// both visible and the window eligible, else 0. Recomputed from the live
    /// scale factor so a DPR change is picked up (Omen T8). The exclusion rule
    /// itself lives in the pure `sidebar::sidebar_inset` (AC-16a).
    pub(in crate::app) fn window_sidebar_inset_px(&self, window_id: WindowId) -> u32 {
        let Some(state) = self.windows.get(&window_id) else {
            return 0;
        };
        let scale = state.window.scale_factor() as f32;
        let inset = crate::sidebar::sidebar_inset(
            self.window_sidebar_visible(window_id),
            self.window_sidebar_eligible(window_id),
            crate::sidebar::sidebar_width_for_window(
                self.config.sidebar_width * scale,
                state.window.inner_size().width,
            ),
        );
        inset.round().max(0.0) as u32
    }

    /// The sidebar's card-layout bounds for `window_id`: the full band minus
    /// the transparent-titlebar top inset, so the toolbar `+` and the cards
    /// start below the titlebar (and its traffic lights) exactly like the
    /// panes do. The band *background* still paints full-height — only the
    /// layout/hit-test bounds shift. Shared by the draw model and every
    /// hit-test site so they can never disagree.
    pub(in crate::app) fn sidebar_layout_bounds(
        &self,
        window_id: WindowId,
        inset: u32,
    ) -> crate::sidebar::SidebarRect {
        let height = self
            .windows
            .get(&window_id)
            .map_or(0, |state| state.window.inner_size().height.max(1));
        let top = self.window_titlebar_inset_px(window_id).min(height);
        crate::sidebar::SidebarRect::new(0, top, inset, height - top)
    }

    /// The sidebar's own zoom factor, from `sidebar-font-size` relative to
    /// [`SIDEBAR_FONT_POINT_SIZE`] — the layout-design baseline the whole
    /// sidebar chrome (card height, padding, drop-indicator, glyph size) was
    /// designed against. `1.0` at the default; folding this single factor
    /// into both [`Self::sidebar_metrics`] (layout/hit-test) and
    /// `sidebar_draw_model`'s `scale` (chrome drawing, `model.rs`) keeps the
    /// two choke points — and everything downstream of them — in lockstep,
    /// the same way DPR itself is threaded through.
    pub(in crate::app) fn sidebar_font_zoom(&self) -> f32 {
        self.config.sidebar_font_size / SIDEBAR_FONT_POINT_SIZE
    }

    /// The DPR-scaled layout metrics for a window (FR-4): built from the live
    /// scale factor, the same source as [`window_sidebar_inset_px`](Self::window_sidebar_inset_px),
    /// so the card heights and interior offsets scale with the inset. Falls back
    /// to scale 1.0 for an unknown window. Also folds in [`Self::sidebar_font_zoom`]
    /// so the sidebar's own font-size setting scales cards and hit-testing
    /// coherently with the chrome drawn from `sidebar_draw_model`.
    pub(in crate::app) fn sidebar_metrics(&self, window_id: WindowId) -> SidebarMetrics {
        let scale = self
            .windows
            .get(&window_id)
            .map_or(1.0, |state| state.window.scale_factor() as f32)
            * self.sidebar_font_zoom();
        if self.tabs_in_sidebar(window_id) {
            return SidebarMetrics::for_tab_rows(scale, self.config.sidebar_tab_height);
        }
        SidebarMetrics::new_with_preview_lines(scale, self.config.sidebar_preview_lines)
    }

    /// Recompute the app-wide io-thread gate: on while any eligible window
    /// shows session cards (Omen T1 — a distinct flag from the overview gate).
    pub(in crate::app) fn refresh_sidebar_visible_gate(&self) {
        self.sidebar_visible_gate.store(
            self.any_session_cards_visible(),
            std::sync::atomic::Ordering::Relaxed,
        );
    }

    /// Toggle the session sidebar for the focused logical window (FR-4): the
    /// shown state is shared by every tab of that window's group, so one toggle
    /// flips all of its tabs at once and each is grid-first resized to its new
    /// pane area (Omen P3/AC-5) — other windows keep their own state. A no-op
    /// when no eligible window can be resolved (only a quick terminal).
    pub(in crate::app) fn toggle_sidebar(&mut self) {
        // Resolve the target group: the focused window's, falling back to the
        // OS-focused window (a global-hotkey toggle can fire without winit
        // focus), then to the most recently opened eligible window.
        let target = [self.focused, self.os_focused]
            .into_iter()
            .flatten()
            .find(|window_id| self.window_sidebar_eligible(*window_id))
            .or_else(|| {
                self.window_order
                    .iter()
                    .rev()
                    .copied()
                    .find(|window_id| self.window_sidebar_eligible(*window_id))
            });
        let Some(group) =
            target.and_then(|window_id| self.windows.get(&window_id).map(|state| state.group))
        else {
            return;
        };
        let visible = !self.sidebar_visible_groups.contains(&group);
        self.set_group_sidebar_visible(group, visible);
    }

    /// Force `group`'s sidebar to `visible` (pane-dnd FR-13): the shared core
    /// [`toggle_sidebar`](Self::toggle_sidebar) (FR-4) funnels through this
    /// too, so a manual toggle and a drag's auto-reveal/restore can never
    /// disagree about what a visibility change resets (scroll/menu/rename) or
    /// how it's applied (grid-first relayout). A no-op when `group` already
    /// matches `visible`.
    pub(in crate::app) fn set_group_sidebar_visible(
        &mut self,
        group: WindowGroupId,
        visible: bool,
    ) {
        if self.sidebar_visible_groups.contains(&group) == visible {
            return;
        }
        if visible {
            self.sidebar_visible_groups.insert(group);
        } else {
            self.sidebar_visible_groups.remove(&group);
        }
        let tabs: Vec<WindowId> = self
            .window_order
            .iter()
            .copied()
            .filter(|window_id| {
                self.windows
                    .get(window_id)
                    .is_some_and(|state| state.group == group)
            })
            .collect();
        // Per-window sidebar UI state resets on any visibility change: scroll
        // returns to the top and any open card menu closes.
        for window_id in &tabs {
            if let Some(state) = self.windows.get_mut(window_id) {
                state.sidebar_scroll = 0;
                state.sidebar_menu = None;
            }
        }
        // A visibility change invalidates an inline rename hosted by this
        // group (the editor is a sidebar surface); a rename in another window
        // survives, since its sidebar didn't change.
        if self.sidebar_rename.as_ref().is_some_and(|session| {
            self.windows
                .get(&session.window_id)
                .is_none_or(|state| state.group == group)
        }) {
            self.sidebar_rename = None;
        }

        self.refresh_sidebar_visible_gate();
        self.mark_sidebar_ax_dirty();
        // Grid-first for every tab of the group: `relayout_and_resize_window`
        // applies the inset then routes through `pane_resize_batch_plan` (grid
        // resize before pty winsize).
        for window_id in &tabs {
            self.relayout_and_resize_window(*window_id);
            self.reveal_tab_row(*window_id);
            if let Some(state) = self.windows.get(window_id) {
                state.window.request_redraw();
            }
        }
        if let Some(focused) = self.focused {
            self.update_focused_ime_cursor_area(focused);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unread_notifications_are_suppressed_only_for_the_selected_pane() {
        let id = SessionCardId::new(SessionWindowId(1), PaneId::new(2));
        for delta in [SessionDelta::Bell { id }, SessionDelta::Attention { id }] {
            assert!(session_delta_should_apply(&delta, true, false));
            assert!(!session_delta_should_apply(&delta, true, true));
            assert!(!session_delta_should_apply(&delta, false, false));
        }
    }

    #[test]
    fn a_state_that_a_host_lists_for_the_first_time_is_no_news() {
        let id = SessionCardId::new(SessionWindowId(1), PaneId::new(2));
        let at = crate::localtime::wall_clock_now();
        let mut store = SessionStore::new();
        store.apply(SessionDelta::Upsert {
            id,
            seq: 1,
            name: String::new(),
            cwd: String::new(),
            busy: false,
            updated_at: at,
            preview: None,
        });
        let told = |state, reports| SessionDelta::AgentStatus {
            id,
            status: Some(noa_grid::AgentStatus {
                state,
                detail: String::new(),
                blocked: None,
                app: None,
            }),
            at,
            reports,
        };
        let (permission, finished) = (
            noa_grid::AgentState::Permission,
            noa_grid::AgentState::Finished,
        );
        for (reports, is_news) in [(0, false), (1, true), (2, true)] {
            let card = store.get(&id);
            assert_eq!(asks_anew(&told(permission, reports), card), is_news);
            assert_eq!(ends_a_turn(&told(finished, reports), card), is_news);
            assert!(!asks_anew(&told(finished, reports), card));
            assert!(!ends_a_turn(&told(permission, reports), card));
        }

        store.apply(told(permission, 1));
        assert!(!asks_anew(&told(permission, 1), store.get(&id)));
        store.apply(told(finished, 1));
        assert!(!ends_a_turn(&told(finished, 1), store.get(&id)));
    }

    #[test]
    fn repeated_attention_does_not_restart_one_shot_emphasis() {
        let id = SessionCardId::new(SessionWindowId(1), PaneId::new(2));
        let now = Instant::now();
        let mut flashes = HashMap::new();
        arm_attention_flash(&mut flashes, id, false, now);
        let first_deadline = flashes[&id];

        arm_attention_flash(&mut flashes, id, true, now + Duration::from_millis(50));

        assert_eq!(flashes[&id], first_deadline);
        assert_eq!(first_deadline, now + ATTENTION_FLASH_DURATION);
    }

    #[test]
    fn only_one_shot_progress_deltas_arm_flashes() {
        let id = SessionCardId::new(SessionWindowId(1), PaneId::new(2));
        let pct = |value| noa_grid::ProgressValue::new(value).unwrap();
        let synced_complete = SessionDelta::Progress {
            id,
            progress: Some(noa_grid::TerminalProgress::Normal(pct(100))),
        };
        let synced_error = SessionDelta::Progress {
            id,
            progress: Some(noa_grid::TerminalProgress::Error(None)),
        };

        assert_eq!(progress_flash_for_delta(&synced_complete), None);
        assert_eq!(progress_flash_for_delta(&synced_error), None);
        assert_eq!(
            progress_flash_for_delta(&SessionDelta::ProgressComplete { id }),
            Some((ProgressFlashKind::Success, PROGRESS_SUCCESS_FLASH_DURATION))
        );
        assert_eq!(
            progress_flash_for_delta(&SessionDelta::ProgressError { id }),
            Some((ProgressFlashKind::Error, PROGRESS_ERROR_FLASH_DURATION))
        );
    }

    fn card(cwd: &str, busy: bool, state: Option<noa_grid::AgentState>) -> SessionCard {
        let id = SessionCardId::new(SessionWindowId(1), PaneId::new(2));
        let mut store = crate::session_store::SessionStore::new();
        store.apply(upsert(cwd, busy));
        let mut card = store.get(&id).unwrap().clone();
        card.agent_status = state.map(status);
        card
    }

    fn upsert(cwd: &str, busy: bool) -> SessionDelta {
        SessionDelta::Upsert {
            id: SessionCardId::new(SessionWindowId(1), PaneId::new(2)),
            name: "pane".to_string(),
            cwd: cwd.to_string(),
            busy,
            preview: None,
            updated_at: crate::localtime::wall_clock_now(),
            seq: 2,
        }
    }

    fn status(state: noa_grid::AgentState) -> noa_grid::AgentStatus {
        noa_grid::AgentStatus {
            state,
            detail: String::new(),
            blocked: None,
            app: None,
        }
    }

    fn report(state: noa_grid::AgentState) -> SessionDelta {
        SessionDelta::AgentStatus {
            id: SessionCardId::new(SessionWindowId(1), PaneId::new(2)),
            status: Some(status(state)),
            at: crate::localtime::wall_clock_now(),
            reports: 1,
        }
    }

    #[test]
    fn a_cwd_change_or_a_new_card_polls_the_branch_as_before() {
        let shell = card("/repo", false, None);
        assert_eq!(
            branch_poll_cwd(&upsert("/repo/sub", false), Some(&shell), None).as_deref(),
            Some("/repo/sub")
        );
        assert_eq!(
            branch_poll_cwd(&upsert("/repo", false), None, None).as_deref(),
            Some("/repo")
        );
        assert_eq!(
            branch_poll_cwd(&upsert("/repo", false), Some(&shell), None),
            None
        );
    }

    // REL-06: `git switch` in the same directory left `Panel.branch` stale;
    // a command ending re-polls it.
    #[test]
    fn a_command_ending_in_the_same_directory_polls_the_branch() {
        let running = card("/repo", true, None);
        assert_eq!(
            branch_poll_cwd(&upsert("/repo", false), Some(&running), None).as_deref(),
            Some("/repo")
        );
        assert_eq!(
            branch_poll_cwd(&upsert("/repo", true), Some(&running), None),
            None
        );
    }

    // REL-06: an agent's turn ending re-polls the branch; a worker spawned
    // without a shell has no cwd of its own and polls its spawn directory.
    #[test]
    fn an_agent_turn_ending_polls_the_branch_of_the_spawn_directory() {
        use noa_grid::AgentState;
        let working = card("", false, Some(AgentState::Running));
        for state in [AgentState::Finished, AgentState::Input, AgentState::Error] {
            assert_eq!(
                branch_poll_cwd(&report(state), Some(&working), Some("/repo-wt/fix")).as_deref(),
                Some("/repo-wt/fix")
            );
        }
        assert_eq!(
            branch_poll_cwd(
                &report(AgentState::Running),
                Some(&working),
                Some("/repo-wt/fix")
            ),
            None
        );
        let finished = card("/repo", false, Some(AgentState::Finished));
        assert_eq!(
            branch_poll_cwd(&report(AgentState::Finished), Some(&finished), None),
            None,
            "a repeated report is not a new turn ending"
        );
        assert_eq!(
            branch_poll_cwd(&upsert("", false), None, Some("/repo-wt/fix")).as_deref(),
            Some("/repo-wt/fix")
        );
    }

    #[test]
    fn progress_delta_changes_the_overview_label() {
        let id = SessionCardId::new(SessionWindowId(1), PaneId::new(2));
        assert!(delta_changes_overview_label(&SessionDelta::Progress {
            id,
            progress: Some(noa_grid::TerminalProgress::Indeterminate),
        }));
    }
}
