//! A window narrower than the three panes shows one of them at a time,
//! switched from the view bar: 順位・参加者, 比較, 結果・講評. Switching never
//! rebuilds a pane, so the draft, the selection, the opened details and
//! the scroll stay; widening the window brings the three panes back at
//! their earlier sizes. The start view stacks its two cards instead.

use noa_gpui_core::WidgetId;
use noa_gpui_core::widgets::{DIVIDER, SegmentedControl, SplitPane, SplitView};

use super::{CENTER_MIN, Competition, LEFT_MIN, LEFT_WIDTH, RIGHT_MIN, RIGHT_WIDTH};

/// The view bar's names of the panes, in pane order.
pub(super) const PANE_NAMES: [&str; 3] = ["順位・参加者", "比較", "結果・講評"];

/// The pane a narrow window shows first: the comparison.
pub(super) const CENTER_PANE: usize = 1;
#[cfg(test)]
pub(super) const LEFT_PANE: usize = 0;
pub(super) const RIGHT_PANE: usize = 2;

/// The narrowest window that holds the three panes side by side.
pub(super) const THREE_PANES: f32 = LEFT_MIN + CENTER_MIN + RIGHT_MIN + 2.0 * DIVIDER;

impl Competition {
    pub(super) fn adapt_layout(&mut self, width: f32) {
        super::start::adapt(&mut self.tree, &mut self.start, width);
        let focused = self.tree.focused();
        let compact = width < THREE_PANES;
        self.tree.set_hidden(self.navigation, !compact);
        let pane = self.compact_pane.min(RIGHT_PANE);
        if compact == self.compact && (!compact || self.applied_pane == Some(pane)) {
            return;
        }
        if !self.compact
            && let Some(view) = self.tree.get::<SplitView>(self.split)
        {
            let sizes = view.sizes();
            self.wide_sizes = (
                sizes.first().copied().flatten().unwrap_or(LEFT_WIDTH),
                sizes.get(2).copied().flatten().unwrap_or(RIGHT_WIDTH),
            );
        }
        self.compact = compact;
        self.applied_pane = Some(pane);
        let split = if compact {
            (0..3).fold(SplitView::horizontal(), |view, index| {
                view.pane(if index == pane {
                    SplitPane::flexible()
                } else {
                    SplitPane::fixed(0.0).collapsed(true)
                })
            })
        } else {
            SplitView::horizontal()
                .pane(SplitPane::fixed(self.wide_sizes.0).min(LEFT_MIN))
                .pane(SplitPane::flexible().min(CENTER_MIN))
                .pane(SplitPane::fixed(self.wide_sizes.1).min(RIGHT_MIN))
        };
        self.tree.update::<SplitView, _>(self.split, |view, cx| {
            *view = split;
            cx.request_layout();
        });
        let roots = self.pane_roots;
        let losing_focus = focused.is_some_and(|id| {
            roots
                .iter()
                .enumerate()
                .any(|(index, root)| compact && index != pane && self.within(id, *root))
        });
        for (index, root) in roots.into_iter().enumerate() {
            self.tree.set_hidden(root, compact && index != pane);
        }
        self.tree
            .update::<SegmentedControl, _>(self.navigation_switch, |switch, cx| {
                switch.set_selected(cx, &[pane]);
            });
        if losing_focus || std::mem::take(&mut self.refocus_bar) {
            self.tree.set_focus(Some(self.navigation_switch));
        }
    }

    /// Shows `pane` when the window shows one pane at a time. Focus in the
    /// pane it hides moves to the view bar (the control that had it may be
    /// rebuilt before the switch is applied).
    pub(super) fn show_pane(&mut self, pane: usize) {
        self.compact_pane = pane;
        if self.compact {
            self.applied_pane = None;
            let roots = self.pane_roots;
            self.refocus_bar |= self.tree.focused().is_some_and(|id| {
                roots
                    .iter()
                    .enumerate()
                    .any(|(index, root)| index != pane && self.within(id, *root))
            });
        }
    }

    pub(super) fn within(&self, mut id: WidgetId, root: WidgetId) -> bool {
        loop {
            if id == root {
                return true;
            }
            match self.tree.parent(id) {
                Some(parent) => id = parent,
                None => return false,
            }
        }
    }
}
