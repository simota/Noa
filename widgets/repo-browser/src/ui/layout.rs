//! Below [`INSPECTOR_MIN_WINDOW`] one pane shows at a time: the list (the
//! repository, worktree and file columns), the diff, or the panel (terminal,
//! review prompt, commits). Switching panes or layouts never rebuilds the
//! editors, so the prompt, the diff selection and the terminal survive; focus
//! in a pane that goes away moves to the pane switch.

use noa_gpui_core::WidgetId;
use noa_gpui_core::widgets::{SegmentedControl, SplitPane, SplitView};
use noa_gpui_scene::Size;

use super::{INSPECTOR_MIN_WINDOW, RepoBrowser};

/// The pane a narrow window shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Pane {
    List,
    Diff,
    Panel,
}

impl Pane {
    pub(super) const ALL: [Pane; 3] = [Pane::List, Pane::Diff, Pane::Panel];

    pub(super) fn label(self) -> &'static str {
        match self {
            Pane::List => "一覧",
            Pane::Diff => "差分",
            Pane::Panel => "パネル",
        }
    }

    fn index(self) -> usize {
        Pane::ALL.iter().position(|p| *p == self).unwrap_or(1)
    }
}

/// The panel folds to a rail this wide in a wide window.
pub(super) const RAIL: f32 = 36.0;
const LEFT_MIN: f32 = 520.0;
const PANEL_MIN: f32 = 260.0;
const BROWSER_MIN: f32 = 140.0;
const BROWSER_HEIGHT: f32 = 250.0;
const BROWSER_SHARE: f32 = 0.35;
/// The most of the window's height the list takes to show all its rows.
const BROWSER_MOST: f32 = 0.45;
const DIFF_MIN: f32 = 200.0;

impl RepoBrowser {
    pub(super) fn is_compact(&self) -> bool {
        self.applied_layout.is_some_and(|(compact, _)| compact)
    }

    /// Lays the panes out for a window of `viewport`.
    pub(super) fn adapt_layout(&mut self, viewport: Size) {
        let compact = viewport.width < INSPECTOR_MIN_WINDOW;
        let pane = if compact { self.pane } else { Pane::Diff };
        if self.applied_layout == Some((compact, pane)) {
            return;
        }
        if self.applied_layout.is_some_and(|(was, _)| !was) {
            self.remember_wide_sizes();
        }
        let focused = self.tree.focused();
        self.applied_layout = Some((compact, pane));
        let hidden = || SplitPane::fixed(0.0).collapsed(true);
        let (outer, left) = if compact {
            let panel = pane == Pane::Panel;
            let list = pane == Pane::List;
            (
                SplitView::horizontal()
                    .pane(if panel {
                        hidden()
                    } else {
                        SplitPane::flexible()
                    })
                    .pane(if panel {
                        SplitPane::flexible()
                    } else {
                        hidden()
                    }),
                SplitView::vertical()
                    .pane(if list {
                        SplitPane::flexible()
                    } else {
                        hidden()
                    })
                    .pane(if list {
                        hidden()
                    } else {
                        SplitPane::flexible()
                    }),
            )
        } else {
            let open = !self.inspector_folded;
            // The list starts at a share of the window, so large text leaves
            // the diff its room; a height the user dragged to is kept.
            let browser = *self.wide_sizes.0.get_or_insert_with(|| {
                crate::appearance::font(BROWSER_HEIGHT)
                    .min(BROWSER_SHARE * viewport.height)
                    .max(BROWSER_MIN)
            });
            (
                SplitView::horizontal()
                    .pane(SplitPane::flexible().min(LEFT_MIN))
                    .pane(
                        SplitPane::fixed(self.wide_sizes.1)
                            .min(PANEL_MIN)
                            .rail(RAIL)
                            .collapsed(!open),
                    ),
                SplitView::vertical()
                    .pane(SplitPane::fixed(browser).min(BROWSER_MIN))
                    .pane(SplitPane::flexible().min(DIFF_MIN)),
            )
        };
        for (id, view) in [(self.outer_split, outer), (self.left_split, left)] {
            self.tree.update::<SplitView, _>(id, |split, cx| {
                *split = view;
                cx.request_layout();
            });
        }
        let shown = |p: Pane| !compact || pane == p;
        self.tree
            .set_hidden(self.left_split, compact && pane == Pane::Panel);
        self.tree.set_hidden(self.browser_pane, !shown(Pane::List));
        self.tree
            .set_hidden(self.diff_col, compact && pane != Pane::Diff);
        self.tree.set_hidden(self.side_wrap, !shown(Pane::Panel));
        let open = compact || !self.inspector_folded;
        self.tree.set_hidden(self.side_tabs, !open);
        self.tree.set_hidden(self.rail, open);
        self.tree.set_hidden(self.pane_bar, !compact);
        self.tree.set_hidden(self.toggle_side_btn, compact);
        self.tree
            .update::<SegmentedControl, _>(self.pane_switch, |switch, cx| {
                switch.set_selected(cx, &[pane.index()]);
            });
        if focused.is_some_and(|id| self.is_hidden_within(id)) {
            self.tree.set_focus(Some(self.pane_switch));
        }
    }

    /// In a wide window the list takes the height its rows need, between
    /// [`BROWSER_MIN`] and [`BROWSER_MOST`] of the window, until the person
    /// drags its divider; true when it changed.
    pub(super) fn fit_browser(&mut self, viewport: Size) -> bool {
        if self.is_compact() || !self.browser_fits || self.tree.is_hidden(self.columns_host) {
            return false;
        }
        let height = |id| self.tree.layout(id).map(|l| l.rect.height);
        let (Some(pane), Some(host)) = (height(self.browser_pane), height(self.columns_host))
        else {
            return false;
        };
        let rows = self
            .columns
            .iter()
            .map(|list| list.content_height(&self.tree))
            .fold(0.0, f32::max);
        let wanted = (pane - host + rows)
            .ceil()
            .min(BROWSER_MOST * viewport.height)
            .max(BROWSER_MIN);
        if (wanted - pane).abs() < 1.0 {
            return false;
        }
        self.wide_sizes.0 = Some(wanted);
        let left = SplitView::vertical()
            .pane(SplitPane::fixed(wanted).min(BROWSER_MIN))
            .pane(SplitPane::flexible().min(DIFF_MIN));
        self.tree
            .update::<SplitView, _>(self.left_split, |split, cx| {
                *split = left;
                cx.request_layout();
            });
        true
    }

    /// Shows `pane` when the window is narrow; remembered for when it narrows.
    pub(super) fn show_compact_pane(&mut self, pane: Pane) {
        self.pane = pane;
        if let Some((true, _)) = self.applied_layout {
            self.adapt_layout(Size::new(0.0, 0.0));
        }
    }

    pub(super) fn choose_compact_pane(&mut self, index: usize) {
        if let Some(&pane) = Pane::ALL.get(index) {
            self.show_compact_pane(pane);
        }
    }

    fn remember_wide_sizes(&mut self) {
        let size = |tree: &noa_gpui_core::UiTree, id, at: usize| {
            tree.get::<SplitView>(id)
                .and_then(|s| s.sizes().get(at).copied().flatten())
        };
        if let Some(browser) = size(&self.tree, self.left_split, 0) {
            self.wide_sizes.0 = Some(browser);
        }
        if let Some(panel) = size(&self.tree, self.outer_split, 1) {
            self.wide_sizes.1 = panel;
        }
    }

    /// Whether `id` sits in a pane that is hidden now.
    fn is_hidden_within(&self, mut id: WidgetId) -> bool {
        loop {
            if self.tree.is_hidden(id) {
                return true;
            }
            match self.tree.parent(id) {
                Some(parent) => id = parent,
                None => return false,
            }
        }
    }
}
