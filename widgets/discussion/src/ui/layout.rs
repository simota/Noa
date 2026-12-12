//! A narrow window shows one of the three panes at a time (論点ツリー,
//! チャット, 議事録), switched from one bar above them that also takes the
//! chat pane's チャット / マップ choice, so the panes keep their height.
//! Switching never
//! rebuilds the composer or the start form, so drafts, the filter and the
//! scroll positions survive; widening restores the split and its sizes.

use noa_gpui_core::WidgetId;
use noa_gpui_core::style::AlignItems;
use noa_gpui_core::widgets::{
    Container, ControlSize, SegmentMode, SegmentedControl, SplitPane, SplitView, Tone,
};
use noa_gpui_text::TextStore;

use discussion::model::types::{DebateStatus, Session};

use super::{
    Action, CENTER_MIN, Discussion, MINUTES_MIN, MINUTES_WIDTH, TREE_MIN, TREE_WIDTH,
    clear_children, debate_in_play, tag,
};
use crate::chrome::controls::control_size;
use crate::chrome::emphasis::{Emphasis, button};

/// The panes a narrow window switches between, in split order.
pub(crate) const PANE_NAMES: [&str; 3] = ["論点ツリー", "チャット", "議事録"];
pub(crate) const CHAT_PANE: usize = 1;
pub(crate) const MINUTES_PANE: usize = 2;

/// The narrow window's bar: the panes, with the center pane's two views.
pub(crate) const NAVIGATION: [(&str, Action); 4] = [
    ("論点ツリー", Action::CompactPane(0)),
    ("チャット", Action::ShowChat),
    ("マップ", Action::ShowMap),
    ("議事録", Action::CompactPane(MINUTES_PANE)),
];

/// Below this width the three panes no longer fit side by side.
pub(crate) const SPLIT_WIDTH: f32 =
    TREE_WIDTH + CENTER_MIN + MINUTES_WIDTH + 2.0 * noa_gpui_core::widgets::DIVIDER;

/// The parts of the narrow layout that outlive every rebuild.
pub(super) struct Layout {
    pub(super) bar: WidgetId,
    pub(super) switch: WidgetId,
    /// What waits on the person in a pane that is not shown.
    attention: WidgetId,
    split: WidgetId,
    panes: [WidgetId; 3],
    pub(super) compact: bool,
    pub(super) pane: usize,
    /// The pane and bar choice last applied.
    applied: Option<(usize, usize)>,
    wide_sizes: (f32, f32),
    pub(super) width: f32,
}

impl Layout {
    pub(super) fn insert(
        tree: &mut noa_gpui_core::UiTree,
        meeting: WidgetId,
    ) -> (Self, WidgetId, WidgetId, WidgetId) {
        let bar = tree.insert(
            Some(meeting),
            Container::wrapping_row(8.0, 4.0)
                .align_items(AlignItems::CENTER)
                .padding(crate::appearance::space(8.0)),
        );
        let switch = tree.insert(
            Some(bar),
            SegmentedControl::new(NAVIGATION.map(|(label, _)| label), SegmentMode::SelectOne)
                .control_size(control_size(ControlSize::Small))
                .with_selected(&[1]),
        );
        tree.set_accessible_label(switch, "表示するペイン");
        let attention = tree.insert(
            Some(bar),
            Container::wrapping_row(6.0, 4.0).align_items(AlignItems::CENTER),
        );
        tree.set_hidden(bar, true);
        let split = tree.insert(
            Some(meeting),
            SplitView::horizontal()
                .pane(SplitPane::fixed(TREE_WIDTH).min(TREE_MIN))
                .pane(SplitPane::flexible().min(CENTER_MIN))
                .pane(SplitPane::fixed(MINUTES_WIDTH).min(MINUTES_MIN)),
        );
        let tree_host = tree.insert(
            Some(split),
            super::pane_column(noa_gpui_core::Role::Surface),
        );
        let center = tree.insert(
            Some(split),
            super::pane_column(noa_gpui_core::Role::Background),
        );
        let minutes = tree.insert(
            Some(split),
            super::pane_column(noa_gpui_core::Role::Surface),
        );
        (
            Self {
                bar,
                switch,
                attention,
                split,
                panes: [tree_host, center, minutes],
                compact: false,
                pane: CHAT_PANE,
                applied: None,
                wide_sizes: (TREE_WIDTH, MINUTES_WIDTH),
                width: SPLIT_WIDTH,
            },
            tree_host,
            center,
            minutes,
        )
    }
}

/// What waits on the person in the chat pane: a proposed debate to decide
/// on, or briefs that failed and can be sent again.
pub(crate) fn chat_attention(session: &Session) -> Option<(&'static str, &'static str, Action)> {
    if let Some(debate) = debate_in_play(session)
        && debate.status == DebateStatus::Proposed
    {
        return Some((
            "討論の提案",
            "確認する",
            Action::ShowDebate(debate.id.clone()),
        ));
    }
    let failed = !session.closed
        && session
            .current_round()
            .is_some_and(|round| !round.retryable().is_empty());
    failed.then_some(("送信失敗", "チャットで確認", Action::ShowChat))
}

impl Discussion {
    /// Shows `pane` when the window is narrow; a wide window shows all three.
    pub(super) fn show_pane(&mut self, pane: usize, text: &mut TextStore) {
        self.layout.pane = pane.min(MINUTES_PANE);
        self.adapt_layout(self.layout.width);
        self.rebuild_attention(text);
    }

    /// The bar choice that shows `pane` with the center pane's view.
    fn navigation_index(&self, pane: usize) -> usize {
        match pane {
            0 => 0,
            CHAT_PANE if self.center == super::Center::Map => 2,
            CHAT_PANE => 1,
            _ => 3,
        }
    }

    /// Lays the panes out for `width`; true when the window turned narrow
    /// or wide, which changes where the center pane's view choice sits.
    pub(super) fn adapt_layout(&mut self, width: f32) -> bool {
        self.layout.width = width;
        super::start::adapt(&mut self.tree, &mut self.start, width);
        let compact = width < SPLIT_WIDTH;
        self.tree
            .set_hidden(self.layout.bar, !compact || self.session.is_none());
        let pane = self.layout.pane;
        let applied = (pane, self.navigation_index(pane));
        let switched = compact != self.layout.compact;
        if !switched && (!compact || self.layout.applied == Some(applied)) {
            return false;
        }
        if !self.layout.compact
            && let Some(view) = self.tree.get::<SplitView>(self.layout.split)
        {
            let sizes = view.sizes();
            self.layout.wide_sizes = (
                sizes.first().copied().flatten().unwrap_or(TREE_WIDTH),
                sizes.get(2).copied().flatten().unwrap_or(MINUTES_WIDTH),
            );
        }
        self.layout.compact = compact;
        self.layout.applied = Some(applied);
        let split = if compact {
            (0..3).fold(SplitView::horizontal(), |view, index| {
                view.pane(if index == pane {
                    SplitPane::flexible()
                } else {
                    SplitPane::fixed(0.0).collapsed(true)
                })
            })
        } else {
            let (tree, minutes) = self.layout.wide_sizes;
            let room = width - CENTER_MIN - 2.0 * noa_gpui_core::widgets::DIVIDER;
            let extra_tree = (tree - TREE_MIN).max(0.0);
            let extra_minutes = (minutes - MINUTES_MIN).max(0.0);
            let scale = ((room - TREE_MIN - MINUTES_MIN) / (extra_tree + extra_minutes).max(1.0))
                .clamp(0.0, 1.0);
            SplitView::horizontal()
                .pane(SplitPane::fixed(TREE_MIN + extra_tree * scale).min(TREE_MIN))
                .pane(SplitPane::flexible().min(CENTER_MIN))
                .pane(SplitPane::fixed(MINUTES_MIN + extra_minutes * scale).min(MINUTES_MIN))
        };
        self.tree
            .update::<SplitView, _>(self.layout.split, |view, cx| {
                *view = split;
                cx.request_layout();
            });
        let focused = self.tree.focused();
        let losing_focus = focused.is_some_and(|id| {
            self.layout
                .panes
                .iter()
                .enumerate()
                .any(|(index, root)| compact && index != pane && self.within(id, *root))
        });
        for (index, root) in self.layout.panes.into_iter().enumerate() {
            self.tree.set_hidden(root, compact && index != pane);
        }
        self.tree
            .update::<SegmentedControl, _>(self.layout.switch, |switch, cx| {
                switch.set_selected(cx, &[applied.1]);
            });
        if losing_focus {
            self.tree.set_focus(Some(self.layout.switch));
        }
        switched
    }

    /// The cue beside the pane switch for what waits on the person in a
    /// pane that is not shown, with the click that goes there.
    pub(super) fn rebuild_attention(&mut self, text: &mut TextStore) {
        clear_children(&mut self.tree, self.layout.attention, text);
        let Some(session) = self.session.clone() else {
            return;
        };
        if self.layout.pane == CHAT_PANE && self.center == super::Center::Map {
            let save = self.tree.insert(
                Some(self.layout.attention),
                button("画像で保存…", Emphasis::Normal).control_size(ControlSize::Small),
            );
            self.tree.set_accessible_label(save, "マップを画像で保存");
            self.actions.push((save, Action::ExportMap));
        }
        if self.read_only() {
            return;
        }
        let mut cues = Vec::new();
        if let Some(cue) = chat_attention(&session) {
            cues.push((CHAT_PANE, cue));
        }
        if self.task_transfer.visible() {
            cues.push((
                MINUTES_PANE,
                ("Tasks 登録の確認中", "議事録で確認", Action::ShowMinutes),
            ));
        }
        let shown: Vec<_> = cues
            .into_iter()
            .filter(|(pane, _)| *pane != self.layout.pane)
            .collect();
        if shown.is_empty() {
            return;
        }
        for (pane, (what, go, action)) in shown {
            tag(&mut self.tree, self.layout.attention, what, Tone::Warning);
            let open = self.tree.insert(
                Some(self.layout.attention),
                button(go, Emphasis::Normal).control_size(ControlSize::Small),
            );
            self.tree
                .set_accessible_label(open, format!("{what}: {} ペインで{go}", PANE_NAMES[pane]));
            self.actions.push((open, action));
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
