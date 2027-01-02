use super::*;

impl App {
    pub(in crate::app) fn focus_next_notification(&mut self) {
        let Some(window_id) = self.focused else {
            return;
        };
        let windows = self.session_windows_for_window(window_id);
        let current = self
            .windows
            .get(&window_id)
            .map(|state| Self::session_card_id(window_id, state.focused_pane));
        if let Some(card) = self.session_store.next_notification(&windows, current) {
            self.hide_tab_overview();
            self.focus_session_card(card);
        }
    }

    /// Route a left-press at `point` (physical px) that lands in the focused
    /// window's sidebar band. Returns `true` when the click was consumed, so
    /// the caller stops before the terminal/split handling sees it (the
    /// terminal must never see a sidebar click). Card hits switch focus to that
    /// session's window (FR-3, A-flavor); the toolbar `+` opens a cwd-inherited
    /// new tab (FR-6); a card `…` opens/closes its close-menu (FR-7).
    pub(in crate::app) fn handle_sidebar_press(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        point: split_tree::Point,
    ) -> bool {
        // Any click while an inline rename is open cancels it, in the band or
        // in a terminal (mirrors the `…` popup's click-anywhere dismissal);
        // the click still routes. Left open, the rename would keep taking
        // the keys the user now means for the shell.
        self.cancel_sidebar_rename();
        let inset = self.window_sidebar_inset_px(window_id);
        if inset == 0 || point.x >= inset {
            self.close_sidebar_menu(window_id);
            return false;
        }
        if self.tabs_in_sidebar(window_id) {
            self.press_tab_row(event_loop, window_id, point);
            return true;
        }
        let metrics = self.sidebar_metrics(window_id);

        // An open card `…` menu takes the click first: an item hit runs the
        // action, anything else dismisses the popup (and falls through to normal
        // routing so the same click still selects/scrolls). Remember which card
        // was dismissed so a click on its own `…` button doesn't immediately
        // reopen the menu it just closed (a toggle-then-retoggle).
        let mut dismissed_menu: Option<SessionCardId> = None;
        if let Some(open) = self.windows.get(&window_id).and_then(|s| s.sidebar_menu) {
            if let Some(anchor) = self.card_menu_anchor(window_id, open) {
                let height = self
                    .windows
                    .get(&window_id)
                    .map_or(0, |s| s.window.inner_size().height);
                // The same placement the drawer uses (upward near the bottom).
                let popup =
                    metrics.card_menu_popup_rect(anchor, CARD_MENU_ITEMS.len(), inset, height);
                if let Some(item) = metrics.card_menu_hit_test(popup, point) {
                    self.close_sidebar_menu(window_id);
                    self.activate_card_menu_item(event_loop, window_id, open, item);
                    return true;
                }
            }
            self.close_sidebar_menu(window_id);
            dismissed_menu = Some(open);
        }

        let (bounds, scroll) = {
            let Some(state) = self.windows.get(&window_id) else {
                return false;
            };
            (
                self.sidebar_layout_bounds(window_id, inset),
                state.sidebar_scroll,
            )
        };
        let ids = self.sidebar_card_ids(window_id);
        match metrics.hit_test(bounds, &ids, scroll, point) {
            Some(crate::sidebar::SidebarHit::Card(card)) => {
                // Begin a *pending* drag-reorder rather than focusing now: a
                // plain click (release without moving past the threshold) still
                // selects the card in `finish_active_sidebar_drag`, while a drag
                // reorders it. `grab_dy` anchors the floating card to the cursor.
                let card_top = metrics
                    .layout(bounds, &ids, scroll)
                    .cards
                    .iter()
                    .find(|c| c.id == card)
                    .map_or(point.y as i64, |c| c.bounds.y as i64);
                if let Some(state) = self.windows.get_mut(&window_id) {
                    state.sidebar_drag = Some(SidebarDrag {
                        card,
                        start_y: point.y as i64,
                        grab_dy: point.y as i64 - card_top,
                        current_y: point.y as i64,
                        active: false,
                    });
                }
                true
            }
            Some(crate::sidebar::SidebarHit::CardMenu(card)) => {
                // If this same click just dismissed this card's open menu, leave
                // it closed instead of reopening it (toggle-then-retoggle).
                if dismissed_menu != Some(card) {
                    self.toggle_sidebar_menu(window_id, card);
                }
                true
            }
            Some(crate::sidebar::SidebarHit::NewSession) => {
                self.open_tab_from_sidebar(event_loop);
                true
            }
            // Inside the band but not on any actionable target: consume it too,
            // since the band is not part of the terminal surface.
            None => true,
        }
    }

    /// The toolbar `+`: new tab in the focused window, cwd inherited from the
    /// active session via the existing new-tab path (FR-6/AC-8). A spawn
    /// failure is surfaced (not silently swallowed) so a dead `+` click leaves
    /// a trace instead of looking like a no-op.
    pub(super) fn open_tab_from_sidebar(&mut self, event_loop: &ActiveEventLoop) {
        if self.route_in_mirror(AppCommand::NewTab) {
            return;
        }
        if let Err(err) = self.spawn_tab(event_loop, SpawnTarget::CurrentWindow) {
            log::warn!("sidebar +: failed to spawn new tab: {err:#}");
        }
    }

    /// Run a chosen card `…` menu item (FR-7). `Close` routes through the
    /// existing pane teardown for that session (which cascades to `close_tab`
    /// when it is the tab's last pane), so the card disappears via the normal GC
    /// choke point (AC-9b). `Rename` opens the inline name editor on the card,
    /// bound to `window_id` — the window whose sidebar the menu was clicked in.
    fn activate_card_menu_item(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        card: SessionCardId,
        item: crate::sidebar::CardMenuItem,
    ) {
        match item {
            crate::sidebar::CardMenuItem::Close => {
                let target_window = WindowId::from(card.window_id.0);
                self.request_close_pane(event_loop, target_window, card.pane_id);
            }
            crate::sidebar::CardMenuItem::Rename => self.start_sidebar_rename(window_id, card),
        }
    }

    /// The focused session's card in `window_id`'s sidebar, if it lists one
    /// (a float or a window with no sidebar has none).
    pub(in crate::app) fn current_session_card(
        &self,
        window_id: WindowId,
    ) -> Option<SessionCardId> {
        if !self.window_sidebar_eligible(window_id) {
            return None;
        }
        let state = self.windows.get(&window_id)?;
        let card = Self::session_card_id(window_id, state.focused_pane);
        self.sidebar_card_ids(window_id)
            .contains(&card)
            .then_some(card)
    }

    /// Whether Rename Session… has something to rename in `window_id`.
    pub(in crate::app) fn can_rename_session(&self, window_id: WindowId) -> bool {
        rename_session_available(
            self.sidebar_lists_tabs(window_id) && self.window_sidebar_eligible(window_id),
            self.current_session_card(window_id).is_some(),
        )
    }

    /// Rename Session… (SB-7): open the inline rename on the focused
    /// session's card from the keyboard, showing the sidebar first when it
    /// is hidden and scrolling the card into view. A sidebar that lists tabs
    /// has no card to rename on, so the tab's own title prompt opens.
    pub(in crate::app) fn rename_current_session(&mut self) {
        let Some(window_id) = self.focused else {
            return;
        };
        if self.sidebar_lists_tabs(window_id) {
            if self.can_rename_session(window_id) {
                self.open_tab_title_prompt();
            }
            return;
        }
        let Some(card) = self.current_session_card(window_id) else {
            return;
        };
        if !self.window_sidebar_visible(window_id)
            && let Some(group) = self.windows.get(&window_id).map(|state| state.group)
        {
            self.set_group_sidebar_visible(group, true);
        }
        let inset = self.window_sidebar_inset_px(window_id);
        let bounds = self.sidebar_layout_bounds(window_id, inset);
        let metrics = self.sidebar_metrics(window_id);
        let ids = self.sidebar_card_ids(window_id);
        if let Some(index) = ids.iter().position(|id| *id == card)
            && let Some(state) = self.windows.get_mut(&window_id)
        {
            state.sidebar_scroll =
                metrics.scroll_to_show(bounds, ids.len(), index, state.sidebar_scroll);
        }
        self.start_sidebar_rename(window_id, card);
    }

    /// Open the inline rename editor on `card` (FR-7 Rename), seeded with the
    /// name the card currently displays — including a shadowing tab title
    /// (tab-title REQ-TTL-11) — so a small correction doesn't require
    /// retyping.
    fn start_sidebar_rename(&mut self, window_id: WindowId, card: SessionCardId) {
        let tab_title = self.tab_title_override_for_card(&card);
        let buffer = match self.title_on_the_host(WindowId::from(card.window_id.0)) {
            Some(title) => title,
            None => self
                .session_store
                .get(&card)
                .map(|c| match (&c.name_override, tab_title) {
                    (None, Some(title)) => title,
                    _ => c.display_name().to_string(),
                })
                .unwrap_or_default(),
        };
        self.sidebar_rename = Some(SidebarRenameSession {
            window_id,
            card,
            buffer,
        });
        self.request_sidebar_redraw();
    }

    /// One keystroke for the open inline rename (FR-7 Rename): printable text
    /// appends, Backspace pops, Enter commits the trimmed buffer as a
    /// [`SessionDelta::Rename`] (an all-whitespace buffer clears the rename,
    /// so the card goes back to its automatic name rather than going blank),
    /// Escape cancels. Everything is consumed — the session is modal for its
    /// window's keyboard. The card shows the keys while the field is open.
    pub(in crate::app) fn handle_sidebar_rename_key(&mut self, event: &KeyEvent) {
        match &event.logical_key {
            Key::Named(NamedKey::Escape) => {
                self.cancel_sidebar_rename();
            }
            Key::Named(NamedKey::Enter) => {
                let Some(session) = self.sidebar_rename.take() else {
                    return;
                };
                let name = committed_rename_name(&session.buffer);
                let tab = WindowId::from(session.card.window_id.0);
                if !self.set_title_on_host(tab, &name) {
                    self.session_store.apply(SessionDelta::Rename {
                        id: session.card,
                        name,
                    });
                }
                self.request_sidebar_redraw();
            }
            Key::Named(NamedKey::Backspace) => {
                if let Some(session) = self.sidebar_rename.as_mut() {
                    session.buffer.pop();
                }
                self.request_sidebar_redraw();
            }
            _ => {
                // Cmd/Ctrl/Alt combos are not text; swallow them (modal) but
                // don't edit the buffer.
                if self.modifiers.super_key()
                    || self.modifiers.control_key()
                    || self.modifiers.alt_key()
                {
                    return;
                }
                let Some(text) = event.text.as_deref() else {
                    return;
                };
                self.push_sidebar_rename_text(text);
            }
        }
    }

    /// Append printable text to the open rename buffer (typed keys and
    /// committed IME compositions share this path).
    pub(in crate::app) fn push_sidebar_rename_text(&mut self, text: &str) {
        let sanitized = sanitize_rename_input(text);
        if sanitized.is_empty() {
            return;
        }
        if let Some(session) = self.sidebar_rename.as_mut() {
            session.buffer.push_str(&sanitized);
            self.request_sidebar_redraw();
        }
    }

    /// Drop the open inline rename without committing, repainting so the
    /// original name returns.
    pub(in crate::app) fn cancel_sidebar_rename(&mut self) {
        if self.sidebar_rename.take().is_some() {
            self.request_sidebar_redraw();
        }
    }

    /// Toggle the `…` menu popup for `card` in `window_id` (FR-7): a click on the
    /// already-open card's button closes it, otherwise it opens for that card.
    fn toggle_sidebar_menu(&mut self, window_id: WindowId, card: SessionCardId) {
        if let Some(state) = self.windows.get_mut(&window_id) {
            state.sidebar_menu = if state.sidebar_menu == Some(card) {
                None
            } else {
                Some(card)
            };
            state.window.request_redraw();
        }
    }

    /// A key press while `window_id`'s card `…` menu is open: Escape closes
    /// it and is consumed; any other key closes it and goes on to its usual
    /// handler, the way a click elsewhere does. Returns whether the key was
    /// consumed.
    pub(in crate::app) fn handle_sidebar_menu_key(
        &mut self,
        window_id: WindowId,
        event: &KeyEvent,
    ) -> bool {
        if self
            .windows
            .get(&window_id)
            .is_none_or(|state| state.sidebar_menu.is_none())
        {
            return false;
        }
        self.close_sidebar_menu(window_id);
        matches!(event.logical_key, Key::Named(NamedKey::Escape))
    }

    /// The palette's entries for `window_id` with the toggles it shows a
    /// state for titled by that state (PAL-1).
    pub(in crate::app) fn palette_entries_with_state(
        &self,
        window_id: WindowId,
    ) -> Vec<crate::command_palette::PaletteEntry> {
        let auto_approve = self
            .windows
            .get(&window_id)
            .is_some_and(|state| state.auto_approve_enabled.load(Ordering::Relaxed));
        crate::command_palette::with_toggle_states(
            self.palette_entries.clone(),
            &[
                (AppCommand::ToggleAutoApprove, auto_approve),
                (
                    AppCommand::ToggleSidebar,
                    self.window_sidebar_visible(window_id),
                ),
            ],
        )
    }

    /// Every session the palette can go to from `window_id` (SB-7), in the
    /// sidebar's order — the most urgent wait first — across every window,
    /// leaving out the pane already in front.
    pub(in crate::app) fn palette_sessions(
        &self,
        window_id: WindowId,
    ) -> Vec<crate::command_palette::PaletteSession> {
        let current = self
            .windows
            .get(&window_id)
            .map(|state| Self::session_card_id(window_id, state.focused_pane));
        let now = crate::localtime::wall_clock_now();
        let home = std::env::var("HOME").ok();
        self.session_store
            .ordered_ids()
            .into_iter()
            .filter(|id| Some(*id) != current)
            .filter(|id| self.windows.contains_key(&WindowId::from(id.window_id.0)))
            .filter_map(|id| {
                let card = self.session_store.get(&id)?;
                let tab_title = self.tab_title_override_for_card(&id);
                let home = self.home_of_card(&id, home.as_deref());
                let lines = card_lines(card, now, home, tab_title.as_deref());
                Some(crate::command_palette::PaletteSession {
                    card: id,
                    title: palette_session_title(card, &lines),
                    keywords: palette_session_keywords(card, &lines),
                })
            })
            .collect()
    }

    /// Whether the recency re-sort must wait: the person is aiming at a card
    /// (hovering one, pressing or dragging one, its menu is open, or a
    /// rename is being typed). Re-sorting then would move the card from
    /// under the pointer, so a click or menu item would land on another
    /// session.
    pub(in crate::app) fn sidebar_order_is_held(&self) -> bool {
        self.sidebar_rename.is_some()
            || self.windows.values().any(|state| {
                state.sidebar_drag.is_some()
                    || state.sidebar_menu.is_some()
                    || state.sidebar_card_hover.is_some()
            })
    }

    /// Close any open card `…` menu in `window_id`.
    pub(in crate::app) fn close_sidebar_menu(&mut self, window_id: WindowId) {
        if let Some(state) = self.windows.get_mut(&window_id)
            && state.sidebar_menu.take().is_some()
        {
            state.window.request_redraw();
        }
    }

    /// The on-screen anchor (the card's `menu_button` rect) for an open menu, or
    /// `None` when that card has scrolled out of view. Recomputes the pure
    /// layout the drawer uses so the popup tracks the card.
    fn card_menu_anchor(&self, window_id: WindowId, card: SessionCardId) -> Option<SidebarRect> {
        let inset = self.window_sidebar_inset_px(window_id);
        if inset == 0 {
            return None;
        }
        let state = self.windows.get(&window_id)?;
        let bounds = self.sidebar_layout_bounds(window_id, inset);
        let ids = self.sidebar_card_ids(window_id);
        let layout = self
            .sidebar_metrics(window_id)
            .layout(bounds, &ids, state.sidebar_scroll);
        layout
            .cards
            .iter()
            .find(|c| c.id == card)
            .map(|c| c.menu_button)
    }

    /// Scroll the sidebar card list when the wheel turns over the band
    /// (FR-15). Returns `true` when consumed (so the terminal never scrolls).
    /// `lines` is the wheel delta in card-stride units; positive scrolls down.
    pub(in crate::app) fn handle_sidebar_wheel(&mut self, window_id: WindowId, lines: f32) -> bool {
        let inset = self.window_sidebar_inset_px(window_id);
        let point = self
            .windows
            .get(&window_id)
            .and_then(|s| s.last_mouse_point);
        if inset == 0 || point.is_none_or(|p| p.x >= inset) {
            return false;
        }
        let bounds = self.sidebar_layout_bounds(window_id, inset);
        let metrics = self.sidebar_metrics(window_id);
        let viewport_h = metrics.bands(bounds).viewport.h;
        let content_h = metrics.content_height(self.sidebar_row_count(window_id));
        let step = metrics.card_stride as f32;
        let delta = (-lines * step).round() as i64;
        let Some(state) = self.windows.get_mut(&window_id) else {
            return false;
        };
        let shown = crate::sidebar::clamp_scroll(state.sidebar_scroll, content_h, viewport_h);
        let next = (shown as i64 + delta).max(0) as u32;
        state.sidebar_scroll = crate::sidebar::clamp_scroll(next, content_h, viewport_h);
        state.window.request_redraw();
        self.mark_sidebar_ax_dirty();
        // The pointer hasn't moved but the cards under it have: recompute the
        // hover so the lifted face follows the scroll instead of sticking.
        self.update_sidebar_button_hover(window_id, point);
        true
    }

    /// Switch focus to the window/pane a clicked card belongs to (FR-3,
    /// A-flavor: focus only, never an active-swap). Converts the card's
    /// GUI-agnostic window id back to the winit `WindowId`.
    pub(in crate::app) fn focus_session_card(&mut self, card: SessionCardId) {
        let window_id = WindowId::from(card.window_id.0);
        if !self.windows.contains_key(&window_id) {
            return;
        }
        // floating-panes REQ-016: a float's card brings it into view first.
        if self.session_card_is_float(&card) {
            self.focus_tab(window_id);
            self.reveal_float(window_id, card.pane_id);
            return;
        }
        self.focus_pane(window_id, card.pane_id);
        self.focus_tab(window_id);
    }

    /// Advance an in-flight sidebar card drag on a cursor move. Returns `true`
    /// whenever a press-originated drag is pending for this window, so the caller
    /// stops before the terminal's selection/mouse-report handling sees the move
    /// (a pending drag must never start a text selection). The drag only flips to
    /// `active` — and starts requesting redraws for the floating card / drop
    /// indicator — once the pointer moves past a small DPR-scaled threshold.
    pub(in crate::app) fn drag_active_sidebar(
        &mut self,
        window_id: WindowId,
        point: split_tree::Point,
    ) -> bool {
        let scale = self
            .windows
            .get(&window_id)
            .map_or(1.0, |s| s.window.scale_factor() as f32);
        let threshold = (SIDEBAR_DRAG_THRESHOLD * scale).max(1.0) as i64;
        let Some(state) = self.windows.get_mut(&window_id) else {
            return false;
        };
        let Some(drag) = state.sidebar_drag.as_mut() else {
            return false;
        };
        drag.current_y = point.y as i64;
        if !drag.active && (drag.current_y - drag.start_y).abs() >= threshold {
            drag.active = true;
        }
        if drag.active {
            state.window.request_redraw();
        }
        true
    }

    /// Finish a sidebar card drag on left-release. A release that never crossed
    /// the drag threshold is a plain click and selects the card (the focus we
    /// deferred at press time). An active drag commits the reorder by mapping the
    /// drop position to a neighbor anchor and calling
    /// [`SessionStore::move_card_before`]. Returns `true` when a drag was in
    /// flight (so the caller swallows the release).
    pub(in crate::app) fn finish_active_sidebar_drag(&mut self, window_id: WindowId) -> bool {
        let Some(drag) = self
            .windows
            .get_mut(&window_id)
            .and_then(|s| s.sidebar_drag.take())
        else {
            return false;
        };
        if !drag.active {
            self.focus_session_card(drag.card);
            return true;
        }
        let anchor = self.sidebar_drop_anchor(window_id, drag.current_y);
        if self.session_store.move_card_before(drag.card, anchor) {
            self.request_sidebar_redraw();
        } else if let Some(state) = self.windows.get(&window_id) {
            // Order unchanged (dropped in place): repaint so the floating card
            // snaps back to its slot.
            state.window.request_redraw();
        }
        true
    }

    /// The neighbor card a drop at `pointer_y` (physical px) should insert
    /// *before*, or `None` for a drop past the last card (append). Recomputes the
    /// pure layout the drawer uses so the drop target matches what's on screen.
    fn sidebar_drop_anchor(&self, window_id: WindowId, pointer_y: i64) -> Option<SessionCardId> {
        let inset = self.window_sidebar_inset_px(window_id);
        if inset == 0 {
            return None;
        }
        let state = self.windows.get(&window_id)?;
        let bounds = self.sidebar_layout_bounds(window_id, inset);
        let metrics = self.sidebar_metrics(window_id);
        let vp = metrics.bands(bounds).viewport;
        let ids = self.sidebar_card_ids(window_id);
        let py = pointer_y.clamp(0, u32::MAX as i64) as u32;
        let idx = metrics.drop_index(vp, ids.len(), state.sidebar_scroll, py);
        ids.get(idx).copied()
    }
}

fn rename_session_available(renames_tab: bool, has_card: bool) -> bool {
    renames_tab || has_card
}

/// What took a mouse press before it could reach a pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) enum PressTaker {
    TabBar,
    /// `starts_drag` when the press opened a card drag, whose own release
    /// handling selects or drops the card.
    Sidebar {
        starts_drag: bool,
    },
}

/// Whether the release of a press `taker` took must be kept from the panes
/// as well: a program that reports the mouse would otherwise see a button
/// come up that it never saw go down.
pub(in crate::app) fn press_owes_release(taker: PressTaker) -> bool {
    taker != PressTaker::Sidebar { starts_drag: true }
}

/// A session's palette title: a state that waits on the person leads it
/// (`approval needed — noa (Claude Code)`), so a query for the state finds
/// it first and a narrow palette keeps it; any other state follows the
/// program (`noa (Codex · running)`). The words are the sidebar's.
fn palette_session_title(card: &SessionCard, lines: &CardLines) -> String {
    let program = match card.agent.kind {
        AgentKind::Generic => lines.process.as_str(),
        kind => agent_display_name(kind, &lines.process),
    };
    let state = card
        .agent_status
        .as_ref()
        .map(|status| status.state.label())
        .or(card.attention.then_some(ATTENTION_LABEL));
    match state {
        Some(state) if card.waiting_rank().is_some() => {
            format!("{state} \u{2014} {} ({program})", lines.name)
        }
        Some(state) => format!("{} ({program} \u{b7} {state})", lines.name),
        None => format!("{} ({program})", lines.name),
    }
}

/// The further words a session is found by: its state in English and in
/// the Japanese the agent dashboard uses, "waiting" words while it waits,
/// and its branch and cwd.
fn palette_session_keywords(card: &SessionCard, lines: &CardLines) -> String {
    use noa_grid::AgentState;
    let state = match card.agent_status.as_ref().map(|status| status.state) {
        Some(AgentState::Permission) => "承認待ち 承認 許可 approve approval permission",
        Some(AgentState::Input) => "入力待ち 質問 返答 reply question input",
        Some(AgentState::Error) => "失敗 エラー failed failure",
        Some(AgentState::Finished) => "応答終了 終了 response ended finished",
        Some(AgentState::Running) => "実行中 作業中",
        None if card.attention => "通知あり 通知",
        None => "",
    };
    let waiting = if card.waiting_rank().is_some() {
        "waiting 待ち 要対応"
    } else {
        ""
    };
    format!(
        "session セッション 移動 {state} {waiting} {} {}",
        lines.branch, lines.cwd
    )
}

/// Strip control characters from a chunk of rename input (typed keys and
/// committed IME compositions share this), yielding only the printable text to
/// append to the buffer.
fn sanitize_rename_input(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).collect()
}

/// The name a rename buffer commits to on Enter: the buffer trimmed. Empty
/// once trimmed means "clear the rename" — the card is never named blank
/// (FR-7).
fn committed_rename_name(buffer: &str) -> String {
    buffer.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_rename_input_keeps_printable_text() {
        assert_eq!(sanitize_rename_input("build"), "build");
        assert_eq!(sanitize_rename_input("プロジェクト"), "プロジェクト");
    }

    #[test]
    fn sanitize_rename_input_drops_control_characters() {
        // Newline, tab, carriage return and NUL are all control chars.
        assert_eq!(sanitize_rename_input("a\nb\tc\r"), "abc");
        assert_eq!(sanitize_rename_input("\u{0}\u{7}"), "");
    }

    #[test]
    fn sanitize_rename_input_preserves_interior_spaces() {
        // A space is not a control char, so it survives; only the buffer's
        // eventual trim (on commit) removes leading/trailing whitespace.
        assert_eq!(sanitize_rename_input("my repo"), "my repo");
    }

    #[test]
    fn committed_rename_name_trims_and_keeps_nonempty() {
        assert_eq!(committed_rename_name("  build  "), "build");
        assert_eq!(committed_rename_name("build"), "build");
    }

    #[test]
    fn committed_rename_name_turns_a_blank_buffer_into_a_clear() {
        assert_eq!(committed_rename_name(""), "");
        assert_eq!(committed_rename_name("   "), "");
        assert_eq!(committed_rename_name("\t\n"), "");
    }

    #[test]
    fn a_float_can_rename_while_the_sidebar_lists_tabs() {
        let (tabs, cards) = (true, false);
        let on_float = false;
        assert!(rename_session_available(tabs, on_float));
        assert!(!rename_session_available(cards, on_float));
        assert!(rename_session_available(cards, true));
    }

    #[test]
    fn the_release_of_a_press_on_a_tab_reaches_no_pane() {
        assert!(press_owes_release(PressTaker::TabBar));
        assert!(press_owes_release(PressTaker::Sidebar {
            starts_drag: false
        }));
        assert!(!press_owes_release(PressTaker::Sidebar {
            starts_drag: true
        }));
    }
}
