//! The permission panel (`permission-panel`): while an agent waits for an
//! approval, a panel floats over every app with one card per waiting pane,
//! the dialog read from its screen, and buttons to approve it or go to it.
//! It never takes keyboard focus, so typing elsewhere cannot approve.

use std::collections::HashSet;

use crate::session_store::SessionCardId;

mod native;

pub(crate) use native::PermissionPanel;

/// Most dialog rows a card shows; a longer dialog keeps its first rows (the
/// heading and the start of the command) and its last rows (the question and
/// the choices), and drops the middle.
const MAX_DIALOG_LINES: usize = 14;
/// Leading rows a cut dialog keeps above the `…`.
const HEAD_DIALOG_LINES: usize = 4;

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
    /// Every dialog row, uncut, for the tooltip and the accessibility value.
    pub full_dialog: String,
    /// The dialog Approve answers, as the identity of its screen region
    /// (`MatchedPrompt::region_hash`) when the card was built; `None` when
    /// no such dialog is on screen.
    pub question: Option<u64>,
}

/// What 許可する on a card drawn for the dialog `drawn` does, given the
/// dialog the pane shows when the press arrives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PressedApprove {
    /// The same dialog is still there: answer it.
    Answer,
    /// Another dialog took its place: send nothing and show the new one.
    Redraw,
    /// No dialog is left to answer: show the pane.
    Jump,
}

pub(crate) fn pressed_approve(drawn: u64, now: Option<u64>) -> PressedApprove {
    match now {
        Some(now) if now == drawn => PressedApprove::Answer,
        Some(_) => PressedApprove::Redraw,
        None => PressedApprove::Jump,
    }
}

/// The dialog rows a card shows: trailing blanks trimmed, blank rows at
/// either end dropped, and at most [`MAX_DIALOG_LINES`]: the first
/// [`HEAD_DIALOG_LINES`] and the last ones, a `…` row between them.
pub(crate) fn dialog_lines(rows: &[String]) -> Vec<String> {
    let shown = trimmed_dialog(rows);
    if shown.len() <= MAX_DIALOG_LINES {
        return shown;
    }
    let tail = MAX_DIALOG_LINES - HEAD_DIALOG_LINES;
    let mut out = Vec::with_capacity(MAX_DIALOG_LINES + 1);
    out.extend(shown[..HEAD_DIALOG_LINES].iter().cloned());
    out.push("…".to_string());
    out.extend(shown[shown.len() - tail..].iter().cloned());
    out
}

/// Every dialog row, trimmed as [`dialog_lines`] trims them but not cut.
pub(crate) fn full_dialog_text(rows: &[String]) -> String {
    trimmed_dialog(rows).join("\n")
}

fn trimmed_dialog(rows: &[String]) -> Vec<String> {
    let lines: Vec<String> = rows.iter().map(|row| row.trim_end().to_string()).collect();
    let Some(first) = lines.iter().position(|line| !line.is_empty()) else {
        return Vec::new();
    };
    let last = lines
        .iter()
        .rposition(|line| !line.is_empty())
        .unwrap_or(first);
    lines[first..=last].to_vec()
}

/// How many rows `line` takes when wrapped by character at `cols` cells (a
/// wide character counts two); an empty line still takes one.
pub(crate) fn wrapped_rows(line: &str, cols: usize) -> usize {
    use unicode_width::UnicodeWidthChar;
    let cols = cols.max(1);
    let mut rows = 1;
    let mut used = 0;
    for c in line.chars() {
        let w = c.width().unwrap_or(0);
        if used + w > cols {
            rows += 1;
            used = 0;
        }
        used += w;
    }
    rows
}

/// The order the panel shows `waiting` in: panes it already shows keep their
/// place, newly waiting ones go below them, so a card never moves down under
/// the pointer when another pane starts waiting.
pub(crate) fn stable_order(
    shown: &[SessionCardId],
    waiting: &[SessionCardId],
) -> Vec<SessionCardId> {
    let mut order: Vec<SessionCardId> = shown
        .iter()
        .copied()
        .filter(|id| waiting.contains(id))
        .collect();
    order.extend(waiting.iter().copied().filter(|id| !shown.contains(id)));
    order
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

    // PERM-1: a long dialog keeps its heading and the start of the command
    // as well as the question and choices; only the middle gives way.
    #[test]
    fn a_long_dialog_keeps_its_first_and_last_rows_around_an_ellipsis() {
        let long: Vec<String> = (0..20).map(|n| format!("row {n}")).collect();
        let shown = dialog_lines(&long);
        assert_eq!(shown.len(), MAX_DIALOG_LINES + 1);
        assert_eq!(shown[0], "row 0");
        assert_eq!(shown[HEAD_DIALOG_LINES - 1], "row 3");
        assert_eq!(shown[HEAD_DIALOG_LINES], "…");
        assert_eq!(shown[HEAD_DIALOG_LINES + 1], "row 10");
        assert_eq!(shown.last().unwrap(), "row 19");
        let full = full_dialog_text(&long);
        assert_eq!(full.lines().count(), 20);
        assert!(full.contains("row 7"));
    }

    #[test]
    fn wrapped_rows_count_wide_characters_twice() {
        assert_eq!(wrapped_rows("", 10), 1);
        assert_eq!(wrapped_rows("abcdefghij", 10), 1);
        assert_eq!(wrapped_rows("abcdefghijk", 10), 2);
        assert_eq!(wrapped_rows("日本語日本", 4), 3);
    }

    // PERM-2: a pane that starts waiting goes below the cards already shown,
    // whatever its sidebar position, and an answered pane just leaves.
    #[test]
    fn newly_waiting_panes_go_below_the_shown_ones() {
        assert_eq!(
            stable_order(&[id(2), id(3)], &[id(1), id(2), id(3)]),
            [id(2), id(3), id(1)]
        );
        assert_eq!(stable_order(&[id(2), id(3)], &[id(3)]), [id(3)]);
        assert_eq!(stable_order(&[], &[id(5), id(4)]), [id(5), id(4)]);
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
