use std::cell::Cell;

use noa_gpui_core::widgets::{Kbd, TextField};
use noa_gpui_core::{UiTree, WidgetId};

use crate::chrome::{self, Text};
use crate::fleet::Worker;

use super::filter::Filter;

pub(super) const SCREEN: &str = "Agent Dashboard";
pub(super) const CONTEXT: &str = "この Noa のエージェントペイン";

/// Space between the header's items and the bar's side padding: what `fit`
/// needs to know of the bar's box (its 1 px border is only painted).
const BAR_GAP: f32 = 12.0;
const BAR_PADDING: f32 = 16.0;

/// The title comes back only when it fits with this much to spare, so the
/// header cannot flicker at the width where it goes.
const SHOW_SLACK: f32 = 8.0;

/// The header's widgets, for `fit`. `Dashboard` reads only `filter_field`
/// and `match_count`.
pub(super) struct HeaderParts {
    pub(super) bar: WidgetId,
    pub(super) title: WidgetId,
    pub(super) actions: WidgetId,
    pub(super) filter_field: WidgetId,
    pub(super) match_count: WidgetId,
    /// The title's width when it was last shown (`fit` cannot read a hidden
    /// item's width from the layout).
    title_width: Cell<f32>,
}

pub(super) fn header(
    tree: &mut UiTree,
    root: WidgetId,
    workers: &[Worker],
    filter: &Filter,
) -> HeaderParts {
    let parts = chrome::header(tree, root, SCREEN, CONTEXT);
    let filter_field = tree.insert(
        Some(parts.actions),
        TextField::new("絞り込み（/）", crate::appearance::font(160.0)),
    );
    let caret = filter.caret.min(filter.query.len());
    tree.update::<TextField, _>(filter_field, |field, cx| {
        field.set_text(cx, filter.query.as_str());
        field.select(cx, caret..caret);
    });
    let match_count = tree.insert(
        Some(parts.actions),
        Text::Note.label(match_text(workers, filter)),
    );
    tree.set_hidden(match_count, !filter.active());
    tree.insert(Some(parts.actions), Kbd::new(["?"]));
    HeaderParts {
        bar: parts.bar,
        title: parts.title,
        actions: parts.actions,
        filter_field,
        match_count,
        title_width: Cell::new(0.0),
    }
}

/// "{matching} / {total} 件".
pub(super) fn match_text(workers: &[Worker], filter: &Filter) -> String {
    let matching = workers.iter().filter(|w| filter.matches(w)).count();
    format!("{matching} / {} 件", workers.len())
}

/// Drops the title when the header does not fit, and brings it back when it
/// has room again; true when it changed the tree. The context shrinks to
/// nothing before the title goes; the filter field, the match count and the
/// `?` keycap are never dropped.
pub(super) fn fit(tree: &mut UiTree, parts: &HeaderParts) -> bool {
    let width_of = |tree: &UiTree, id: WidgetId| tree.layout(id).map_or(0.0, |l| l.rect.width);
    if !tree.is_hidden(parts.title) {
        parts.title_width.set(width_of(tree, parts.title));
    }
    let gaps = crate::appearance::space(BAR_GAP) * 2.0;
    let with = parts.title_width.get() + gaps + width_of(tree, parts.actions);
    let inner = width_of(tree, parts.bar) - 2.0 * BAR_PADDING;
    let hidden = tree.is_hidden(parts.title);
    let hide = if hidden {
        with + SHOW_SLACK > inner
    } else {
        with > inner
    };
    if hide != hidden {
        tree.set_hidden(parts.title, hide);
    }
    hide != hidden
}
