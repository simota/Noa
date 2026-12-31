#[cfg(test)]
mod tests;

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Closing {
    Pane {
        window_id: WindowId,
        pane_id: PaneId,
    },
    Tab {
        window_id: WindowId,
    },
    Review(Review),
}

impl Closing {
    pub(super) fn of(action: &ConfirmAction) -> Option<Self> {
        match *action {
            ConfirmAction::ClosePane { window_id, pane_id } => {
                Some(Self::Pane { window_id, pane_id })
            }
            ConfirmAction::CloseTab { window_id } => Some(Self::Tab { window_id }),
            ConfirmAction::CloseWindow { group } => {
                Some(Self::Review(Review::CloseWindow { group }))
            }
            ConfirmAction::Quit => Some(Self::Review(Review::Quit)),
            ConfirmAction::ReviewWindows { review, .. }
            | ConfirmAction::ReviewTab { review, .. } => Some(Self::Review(review)),
            ConfirmAction::AttachRemote { .. }
            | ConfirmAction::RetryDetachedRemote { .. }
            | ConfirmAction::Paste { .. }
            | ConfirmAction::ClipboardRead { .. }
            | ConfirmAction::KittyClipboardRead { .. }
            | ConfirmAction::KittyClipboardWrite { .. }
            | ConfirmAction::ClipboardWrite { .. } => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum QuitRequest {
    Command,
    AskAgain,
}

impl QuitRequest {
    pub(super) fn exits_unasked(self, confirm_quit: bool) -> bool {
        self == Self::Command && !confirm_quit
    }
}

fn ends_an_unnamed_session(named: &HashSet<PaneId>, ended: &HashSet<PaneId>) -> bool {
    !ended.is_subset(named)
}

fn every_tab_ends(mut split_panes: impl Iterator<Item = PaneId>, ended: &HashSet<PaneId>) -> bool {
    split_panes.all(|pane| ended.contains(&pane))
}

impl App {
    fn every_session(&self) -> HashSet<PaneId> {
        self.windows
            .values()
            .flat_map(|state| state.surfaces.keys().copied())
            .collect()
    }

    pub(super) fn sessions_ended_by(&self, closing: Closing) -> HashSet<PaneId> {
        let panes = match closing {
            Closing::Pane { window_id, pane_id } => {
                let mut panes = self.floats_closing_with_pane(window_id, pane_id);
                panes.push((window_id, pane_id));
                panes
            }
            Closing::Tab { window_id } => {
                self.panes_closing_with_tab(window_id, floating::CloseScope::Tab)
            }
            Closing::Review(Review::CloseWindow { group }) => self.panes_closing_with_group(group),
            Closing::Review(Review::Quit) => return self.every_session(),
        };
        let ended = panes.into_iter().map(|(_, pane)| pane).collect();
        let split_panes = self
            .window_order
            .iter()
            .filter_map(|tab| self.windows.get(tab))
            .flat_map(|state| {
                let panes = state.surfaces.keys().copied();
                panes.filter(|pane| !state.is_float(*pane))
            });
        if every_tab_ends(split_panes, &ended) {
            return self.every_session();
        }
        ended
    }

    pub(super) fn outgrown_close_question(
        &self,
        question: &ConfirmDialogSession,
    ) -> Option<Closing> {
        Closing::of(&question.action).filter(|closing| {
            ends_an_unnamed_session(&question.named, &self.sessions_ended_by(*closing))
        })
    }

    pub(super) fn ask_to_close(&mut self, event_loop: &ActiveEventLoop, closing: Closing) {
        match closing {
            Closing::Pane { window_id, pane_id } => self.ask_to_close_pane(window_id, pane_id),
            Closing::Tab { window_id } => self.ask_to_close_tab(window_id),
            Closing::Review(review) => self.restart_review_request(event_loop, review, false),
        }
    }
}
