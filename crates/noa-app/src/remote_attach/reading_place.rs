use noa_core::CellAttrs;
use noa_grid::{Row, Terminal};

const ROWS_BEFORE: usize = 10;
const ROWS_AFTER: usize = 200;

pub(super) struct ReadingPlace {
    text_around: String,
    anchor: usize,
    rows_above_anchor: usize,
}

impl ReadingPlace {
    pub(super) fn of(terminal: &Terminal) -> Option<Self> {
        if terminal.active_is_alt || terminal.viewport_offset() == 0 {
            return None;
        }
        let screen = &terminal.primary;
        let top = screen.visible_row_base();
        let end = screen.scrollback_len().min(top + ROWS_AFTER);
        let mut text_around = String::new();
        for y in top.saturating_sub(ROWS_BEFORE)..top {
            push_ink(&screen.absolute_row(y)?, &mut text_around);
        }
        let anchor = text_around.len();
        let mut rows_above_anchor = None;
        for y in top..end {
            push_ink(&screen.absolute_row(y)?, &mut text_around);
            if rows_above_anchor.is_none() && text_around.len() > anchor {
                rows_above_anchor = Some(y - top);
            }
        }
        Some(Self {
            text_around,
            anchor,
            rows_above_anchor: rows_above_anchor?,
        })
    }

    pub(super) fn show_in(&self, terminal: &mut Terminal) {
        if terminal.active_is_alt || terminal.viewport_offset() > 0 {
            return;
        }
        let screen = &mut terminal.primary;
        let mut text = String::new();
        let mut row_starts = Vec::with_capacity(screen.total_rows());
        for y in 0..screen.total_rows() {
            row_starts.push(text.len());
            if let Some(row) = screen.absolute_row(y) {
                push_ink(&row, &mut text);
            }
        }
        if let Some(found) = text.find(&self.text_around) {
            let anchor = found + self.anchor;
            let row = row_starts.partition_point(|start| *start <= anchor) - 1;
            screen.scroll_viewport_to_history_index(row.saturating_sub(self.rows_above_anchor));
        }
    }
}

fn push_ink(row: &Row, text: &mut String) {
    for cell in &row.cells[..row.occupied()] {
        if !cell.attrs.contains(CellAttrs::WIDE_SPACER) && !cell.ch.is_whitespace() {
            cell.push_text_to(text);
        }
    }
}
