use noa_gpui_core::widgets::{Kbd, TextField};
use noa_gpui_core::{UiTree, WidgetId};

use crate::chrome::header::{self, Header};
use crate::chrome::text::Text;
use crate::fleet::Worker;

use super::filter::Filter;

pub(super) const SCREEN: &str = "Agent Dashboard";
pub(super) const CONTEXT: &str = "この Noa のエージェントペイン";

/// The header's widgets: the shared band (`chrome::header`), and the filter
/// field and its match count in the band's actions.
pub(super) struct HeaderParts {
    pub(super) band: Header,
    pub(super) filter_field: WidgetId,
    pub(super) match_count: WidgetId,
}

pub(super) fn header(
    tree: &mut UiTree,
    root: WidgetId,
    workers: &[Worker],
    filter: &Filter,
) -> HeaderParts {
    let band = header::header(tree, root, SCREEN);
    header::set_context(tree, &band, CONTEXT);
    let filter_field = tree.insert(
        Some(band.actions),
        TextField::new("絞り込み（/）", crate::appearance::font(160.0)),
    );
    let caret = filter.caret.min(filter.query.len());
    tree.update::<TextField, _>(filter_field, |field, cx| {
        field.set_text(cx, filter.query.as_str());
        field.select(cx, caret..caret);
    });
    let match_count = tree.insert(
        Some(band.actions),
        Text::Note.label(match_text(workers, filter)),
    );
    tree.set_hidden(match_count, !filter.active());
    tree.insert(Some(band.actions), Kbd::new(["?"]));
    HeaderParts {
        band,
        filter_field,
        match_count,
    }
}

/// "{matching} / {total} 件".
pub(super) fn match_text(workers: &[Worker], filter: &Filter) -> String {
    let matching = workers.iter().filter(|w| filter.matches(w)).count();
    format!("{matching} / {} 件", workers.len())
}
