use super::*;

pub(crate) struct KeptHistory {
    scrollback: PagedScrollback,
    rows_evicted: usize,
    viewport_offset: usize,
}

impl Screen {
    pub(crate) fn take_history(&mut self) -> KeptHistory {
        let mut emptied = PagedScrollback::new(self.scrollback.limit_bytes());
        emptied.set_limit_lines(self.scrollback.limit_lines());
        KeptHistory {
            scrollback: std::mem::replace(&mut self.scrollback, emptied),
            rows_evicted: self.rows_evicted,
            viewport_offset: self.viewport_offset,
        }
    }

    pub(crate) fn put_history_back_above_a_gap(&mut self, kept: KeptHistory) {
        self.scrollback = kept.scrollback;
        self.rows_evicted = kept.rows_evicted;
        self.viewport_offset = kept.viewport_offset;
        self.clamp_viewport();
        self.history_gap_ends_at = Some(self.rows_evicted + self.scrollback.len());
    }

    pub(crate) fn has_history_gap(&self) -> bool {
        self.history_gap_ends_at.is_some()
    }

    fn rows_above_the_gap(&self) -> usize {
        let first_row_below = self.history_gap_ends_at.unwrap_or(0);
        first_row_below
            .saturating_sub(self.rows_evicted)
            .min(self.scrollback.len())
    }

    pub(crate) fn text_below_the_gap(&self) -> Option<String> {
        self.text_snapshot_from(self.rows_above_the_gap())?
            .into_text()
    }

    pub(crate) fn discard_history_above_the_gap(&mut self) {
        self.discard_history_prefix(self.rows_above_the_gap());
        self.history_gap_ends_at = None;
    }
}
