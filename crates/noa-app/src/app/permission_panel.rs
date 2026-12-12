//! The permission panel in the event loop: which panes wait for an
//! approval, what their screens show, and when the panel is up.

use super::*;
use crate::ember::{self, Pane};
use crate::permission_panel::{
    Dismissed, PermissionCard, PermissionPanel, PressedApprove, dialog_lines, full_dialog_text,
    pressed_approve, stable_order,
};

/// How often waiting panes' screens are read again while any waits: the
/// dialog is drawn after the report that the agent waits.
const RESCAN_EVERY: Duration = Duration::from_millis(400);

#[derive(Default)]
pub(super) struct PermissionPanelState {
    panel: Option<PermissionPanel>,
    shown: Vec<PermissionCard>,
    dismissed: Dismissed,
    next_scan: Option<Instant>,
}

impl PermissionPanelState {
    /// The close button was pressed: dismiss the panes it showed, not
    /// ones that began waiting since the last scan.
    fn close(&mut self) {
        let shown: Vec<SessionCardId> = self.shown.iter().map(|card| card.id).collect();
        self.dismissed.dismiss(&shown);
        self.shown.clear();
    }

    fn hides(&self, waiting: &[SessionCardId]) -> bool {
        self.dismissed.hides(waiting)
    }

    /// Show Approval Panel: forget what closing dismissed, and look at the
    /// waiting screens on the next tick.
    fn reopen(&mut self) {
        self.dismissed = Dismissed::default();
        self.next_scan = None;
    }
}

impl App {
    /// Panes whose agent waits for an approval, in sidebar order.
    fn panes_awaiting_permission(&self) -> Vec<SessionCardId> {
        self.session_store
            .ordered_cards()
            .into_iter()
            .filter(|(id, card)| {
                let window_id = WindowId::from(id.window_id.0);
                card.awaits_permission()
                    && !self.is_quick_terminal_window(window_id)
                    && !self.is_scratch_terminal_window(window_id)
                    && self
                        .windows
                        .get(&window_id)
                        .is_some_and(|state| state.contains_pane(id.pane_id))
            })
            .map(|(id, _)| id)
            .collect()
    }

    fn permission_card(&self, id: SessionCardId, home: Option<&str>) -> Option<PermissionCard> {
        let pane = Pane::from_card(id, self.session_store.get(&id)?);
        let prompt = self.person_prompt(id);
        Some(PermissionCard {
            id,
            title: ember::title(&pane),
            detail: ember::detail(&pane, home),
            dialog: prompt
                .as_ref()
                .map(|(matched, rows)| dialog_lines(&rows[matched.region.clone()]))
                .unwrap_or_default(),
            full_dialog: prompt
                .as_ref()
                .map(|(matched, rows)| full_dialog_text(&rows[matched.region.clone()]))
                .unwrap_or_default(),
            question: prompt.as_ref().map(|(matched, _)| matched.region_hash),
        })
    }

    /// Shows, refreshes or hides the panel; the next time it wants to look
    /// at the waiting screens again.
    pub(super) fn tick_permission_panel(&mut self) -> Option<Instant> {
        let waiting = if self.config.permission_panel {
            self.panes_awaiting_permission()
        } else {
            Vec::new()
        };
        let state = &mut self.permission_panel;
        state.dismissed.forget_all_but(&waiting);
        if waiting.is_empty() || state.hides(&waiting) {
            if let Some(panel) = state.panel.as_ref() {
                panel.hide();
            }
            state.shown.clear();
            state.next_scan = None;
            return None;
        }
        let now = Instant::now();
        if let Some(next) = state.next_scan.filter(|next| *next > now) {
            return Some(next);
        }
        let home = dirs::home_dir().map(|home| home.to_string_lossy().into_owned());
        let shown: Vec<SessionCardId> = state.shown.iter().map(|card| card.id).collect();
        let cards: Vec<PermissionCard> = stable_order(&shown, &waiting)
            .iter()
            .filter_map(|id| self.permission_card(*id, home.as_deref()))
            .collect();
        let proxy = self.proxy.clone();
        let state = &mut self.permission_panel;
        let panel = state.panel.get_or_insert_with(|| {
            PermissionPanel::new(Box::new(move |event| {
                let _ = proxy.send_event(event);
            }))
        });
        if cards != state.shown || !panel.is_visible() {
            panel.show(&cards);
            state.shown = cards;
        }
        let next = now + RESCAN_EVERY;
        state.next_scan = Some(next);
        Some(next)
    }

    /// The panel's close button: stay hidden until another pane waits, or
    /// until Show Approval Panel.
    pub(super) fn permission_panel_closed(&mut self) {
        self.permission_panel.close();
    }

    /// Whether any pane's agent waits for an approval the panel could show.
    pub(super) fn approval_panel_has_waiting(&self) -> bool {
        !self.panes_awaiting_permission().is_empty()
    }

    /// Show the panel again after its close button hid it (PERM-4); the
    /// event loop's next tick shows it.
    pub(super) fn reopen_permission_panel(&mut self) {
        self.permission_panel.reopen();
    }

    /// 許可する on a card drawn for the dialog `question`. Only that dialog
    /// is answered: when another one has taken its place since the card was
    /// drawn, nothing is sent and the panel shows the new one. With no
    /// dialog left on the pane's screen to answer (it was answered or moved
    /// on), the pane is shown instead, as Ember does, so the press is never
    /// silently lost.
    pub(super) fn permission_panel_approve(&mut self, id: SessionCardId, question: u64) {
        let prompt = self.person_prompt(id).map(|(matched, _)| matched);
        let shown = match pressed_approve(question, prompt.as_ref().map(|m| m.region_hash)) {
            PressedApprove::Answer => {
                prompt.is_some_and(|matched| self.approve_prompt(id, &matched))
            }
            PressedApprove::Redraw => true,
            PressedApprove::Jump => false,
        };
        if !shown {
            self.jump_to_pane(id);
        }
        self.permission_panel.next_scan = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_store::SessionWindowId;

    fn card(pane: u64) -> PermissionCard {
        PermissionCard {
            id: SessionCardId::new(SessionWindowId(1), PaneId::new(pane)),
            title: String::new(),
            detail: String::new(),
            dialog: Vec::new(),
            full_dialog: String::new(),
            question: None,
        }
    }

    // Review finding: a pane that began waiting after the last scan was not
    // on the panel yet, but closing the panel dismissed it too, so the panel
    // stayed hidden while it waited.
    #[test]
    fn closing_dismisses_only_the_panes_the_panel_showed() {
        let mut state = PermissionPanelState {
            shown: vec![card(1)],
            ..Default::default()
        };
        let both = [card(1).id, card(2).id];
        state.close();
        assert!(!state.hides(&both));
        assert!(state.hides(&[card(1).id]));
    }
}
