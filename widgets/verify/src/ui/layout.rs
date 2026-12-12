//! A narrow window shows one of the existing panes at a time. Switching
//! layout never rebuilds editors, so drafts, selection and scroll survive.

use noa_gpui_core::WidgetId;
use noa_gpui_core::widgets::{SegmentedControl, SplitPane, SplitView};

use noa_gpui_core::widgets::SegmentMode;

use super::{CENTER_MIN, COMPACT_PANES, LEFT_WIDTH, RIGHT_WIDTH, Selected, Verify, start};

impl Verify {
    /// The pane names a narrow window switches between; the third names
    /// what it shows (the verdict, or the criterion or defect chosen).
    fn pane_names(&self) -> [String; 3] {
        let detail = match self.shown_selection() {
            Some(Selected::Criterion(id)) => format!("基準 {id}"),
            Some(Selected::Defect(id)) => format!("不具合 {id}"),
            None => "判定・修正依頼".to_owned(),
        };
        [
            COMPACT_PANES[0].to_owned(),
            COMPACT_PANES[1].to_owned(),
            detail,
        ]
    }

    /// Renames the pane switch when the third pane's subject changes; its
    /// focus and selected pane go to the new switch.
    pub(super) fn name_panes(&mut self, text: &mut noa_gpui_text::TextStore) {
        let names = self.pane_names();
        if self.pane_labels == names {
            return;
        }
        let old = self.navigation_switch;
        let focused = self.tree.focused() == Some(old);
        let selected = self.compact_pane.min(2);
        // The switch is the bar's only child: the new one takes its place.
        self.tree.remove(old, text);
        let switch = self.tree.insert(
            Some(self.navigation),
            SegmentedControl::new(names.clone(), SegmentMode::SelectOne)
                .control_size(crate::chrome::controls::control_size(
                    noa_gpui_core::widgets::ControlSize::Small,
                ))
                .with_selected(&[selected]),
        );
        self.tree.set_accessible_label(switch, "表示するペイン");
        for (id, _) in &mut self.actions {
            if *id == old {
                *id = switch;
            }
        }
        self.navigation_switch = switch;
        self.pane_labels = names;
        if focused {
            self.tree.set_focus(Some(switch));
        }
    }

    pub(super) fn adapt_layout(&mut self, width: f32) {
        self.viewport_width = width;
        start::adapt(&mut self.tree, &mut self.start, width);
        let focused = self.tree.focused();
        let compact = width < LEFT_WIDTH + CENTER_MIN + RIGHT_WIDTH + 12.0;
        self.tree
            .set_hidden(self.navigation, !compact || self.session.is_none());
        let pane = self.compact_pane.min(2);
        if compact == self.compact && (!compact || self.applied_pane == Some(pane)) {
            return;
        }
        if !self.compact {
            if let Some(view) = self.tree.get::<SplitView>(self.split) {
                let sizes = view.sizes();
                self.wide_sizes = (
                    sizes.first().copied().flatten().unwrap_or(LEFT_WIDTH),
                    sizes.get(2).copied().flatten().unwrap_or(RIGHT_WIDTH),
                );
            }
        }
        self.compact = compact;
        self.applied_pane = Some(pane);
        let split = if compact {
            (0..3).fold(SplitView::horizontal(), |view, index| {
                view.pane(if index == pane {
                    SplitPane::flexible().min(CENTER_MIN)
                } else {
                    SplitPane::fixed(0.0).collapsed(true)
                })
            })
        } else {
            let room = width - CENTER_MIN - 12.0;
            let extra_left = (self.wide_sizes.0 - 220.0).max(0.0);
            let extra_right = (self.wide_sizes.1 - 260.0).max(0.0);
            let scale = ((room - 480.0) / (extra_left + extra_right).max(1.0)).min(1.0);
            SplitView::horizontal()
                .pane(SplitPane::fixed(220.0 + extra_left * scale).min(220.0))
                .pane(SplitPane::flexible().min(CENTER_MIN))
                .pane(SplitPane::fixed(260.0 + extra_right * scale).min(260.0))
        };
        self.tree.update::<SplitView, _>(self.split, |view, cx| {
            *view = split;
            cx.request_layout();
        });
        let losing_focus = focused.is_some_and(|id| {
            self.pane_roots
                .iter()
                .enumerate()
                .any(|(index, root)| compact && index != pane && self.within(id, *root))
        });
        for (index, root) in self.pane_roots.into_iter().enumerate() {
            self.tree.set_hidden(root, compact && index != pane);
        }
        self.tree
            .update::<SegmentedControl, _>(self.navigation_switch, |switch, cx| {
                switch.set_selected(cx, &[pane]);
            });
        if losing_focus {
            self.tree.set_focus(Some(self.navigation_switch));
        } else if !compact && focused.is_some_and(|id| self.within(id, self.navigation)) {
            self.focus_action(&super::Action::ShowTab(self.tab), 0);
        }
    }

    /// The active pane's own hidden flag is already cleared, but a
    /// collapsed SplitView child stays hidden until the layout pass.
    pub(super) fn awaits_pane_layout(&self, id: WidgetId) -> bool {
        self.session.is_some()
            && self.pane_roots.iter().enumerate().any(|(index, root)| {
                (!self.compact || index == self.compact_pane)
                    && self.tree.is_hidden(*root)
                    && self.within(id, *root)
            })
    }

    fn within(&self, mut id: WidgetId, root: WidgetId) -> bool {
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
