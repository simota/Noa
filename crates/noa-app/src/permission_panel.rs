//! The permission panel (`permission-panel`): while an agent waits for an
//! approval, a panel floats over every app with one card per waiting pane,
//! the dialog read from its screen, and buttons to approve it or go to it.
//! It never takes keyboard focus, so typing elsewhere cannot approve.

use std::collections::HashSet;

use crate::session_store::SessionCardId;

mod native;

pub(crate) use native::PermissionPanel;

/// Most dialog rows a card shows; a longer dialog keeps its last rows, where
/// the question and the choices are.
const MAX_DIALOG_LINES: usize = 14;

/// One waiting pane as the panel shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PermissionCard {
    pub id: SessionCardId,
    /// `name · process`.
    pub title: String,
    /// `branch · ~/cwd`.
    pub detail: String,
    /// The dialog's rows on the pane's screen; empty when none is found.
    pub dialog: Vec<String>,
    /// A dialog Approve answers is on screen.
    pub approvable: bool,
}

/// The dialog rows a card shows: trailing blanks trimmed, blank rows at
/// either end dropped, and at most [`MAX_DIALOG_LINES`], the last ones.
pub(crate) fn dialog_lines(rows: &[String]) -> Vec<String> {
    let lines: Vec<String> = rows.iter().map(|row| row.trim_end().to_string()).collect();
    let Some(first) = lines.iter().position(|line| !line.is_empty()) else {
        return Vec::new();
    };
    let last = lines
        .iter()
        .rposition(|line| !line.is_empty())
        .unwrap_or(first);
    let shown = &lines[first..=last];
    let skip = shown.len().saturating_sub(MAX_DIALOG_LINES);
    let mut out = Vec::with_capacity(shown.len() - skip + 1);
    if skip > 0 {
        out.push("…".to_string());
    }
    out.extend(shown[skip..].iter().cloned());
    out
}

/// The waiting panes the panel was closed on. Closing hides the panel until
/// a pane not among them waits; a pane that stops waiting is forgotten, so
/// its next approval shows the panel again.
#[derive(Debug, Default)]
pub(crate) struct Dismissed(HashSet<SessionCardId>);

impl Dismissed {
    pub(crate) fn dismiss(&mut self, waiting: &[SessionCardId]) {
        self.0.extend(waiting.iter().copied());
    }

    pub(crate) fn forget_all_but(&mut self, waiting: &[SessionCardId]) {
        self.0.retain(|id| waiting.contains(id));
    }

    /// Whether the panel stays hidden for `waiting`.
    pub(crate) fn hides(&self, waiting: &[SessionCardId]) -> bool {
        waiting.iter().all(|id| self.0.contains(id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_store::SessionWindowId;
    use crate::split_tree::PaneId;

    fn id(pane: u64) -> SessionCardId {
        SessionCardId::new(SessionWindowId(1), PaneId::new(pane))
    }

    fn rows(lines: &[&str]) -> Vec<String> {
        lines.iter().map(|line| line.to_string()).collect()
    }

    #[test]
    fn dialog_lines_drop_blank_edges_and_trailing_spaces() {
        assert_eq!(
            dialog_lines(&rows(&["", " Bash command   ", "", "   ls  ", ""])),
            rows(&[" Bash command", "", "   ls"])
        );
        assert!(dialog_lines(&rows(&["", "  "])).is_empty());
    }

    #[test]
    fn a_long_dialog_keeps_its_last_rows_under_an_ellipsis() {
        let long: Vec<String> = (0..20).map(|n| format!("row {n}")).collect();
        let shown = dialog_lines(&long);
        assert_eq!(shown.len(), MAX_DIALOG_LINES + 1);
        assert_eq!(shown[0], "…");
        assert_eq!(shown[1], "row 6");
        assert_eq!(shown.last().unwrap(), "row 19");
    }

    #[test]
    fn closing_hides_the_panel_until_another_pane_waits() {
        let mut dismissed = Dismissed::default();
        assert!(!dismissed.hides(&[id(1)]));
        dismissed.dismiss(&[id(1)]);
        assert!(dismissed.hides(&[id(1)]));
        assert!(!dismissed.hides(&[id(1), id(2)]));
    }

    #[test]
    fn a_pane_that_waits_again_shows_the_panel_again() {
        let mut dismissed = Dismissed::default();
        dismissed.dismiss(&[id(1)]);
        dismissed.forget_all_but(&[]);
        assert!(!dismissed.hides(&[id(1)]));
    }
}
