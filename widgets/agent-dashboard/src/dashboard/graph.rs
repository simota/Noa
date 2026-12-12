//! What the relation views share (the map, the statistics, the timeline
//! tab and the drawer): a worker's mark and the edge between two nodes.

use noa_gpui_core::widgets::{Container, Tone};
use noa_gpui_core::{Role, Theme, UiTree, WidgetId};
use noa_gpui_scene::Color;

use crate::fleet::{State, Worker};

use super::style::{fixed_width, ink, need_tone};

/// A worker's symbol and its ink, readable on every ground: what it needs
/// (! approval, ? question, × failure, … quiet), else ✓ finished or ●
/// running. The symbol is the cue; its colour repeats it.
pub(super) fn mark(theme: &Theme, worker: &Worker) -> (&'static str, Color) {
    match (worker.need(), worker.state) {
        (Some(need), _) => (need.symbol(), ink(theme, need_tone(need))),
        (None, State::Finished) => ("✓", ink(theme, None)),
        (None, _) => ("●", ink(theme, Some(Tone::Success))),
    }
}

pub(super) fn edge(tree: &mut UiTree, row: WidgetId, length_px: f32) {
    tree.insert(
        Some(row),
        Container::new(fixed_width(length_px))
            .height(1.0)
            .background(Role::Outline),
    );
}
