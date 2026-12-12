use noa_gpui_core::widgets::{Button, ControlSize, TextField};
use noa_gpui_core::{UiTree, WidgetId};

use crate::chrome::controls::control_size;
use crate::chrome::header::{self, Header};
use crate::chrome::text::Text;
use crate::fleet::Worker;

use super::filter::Filter;

pub(super) const SCREEN: &str = "Agent Dashboard";
pub(super) const CONTEXT: &str = "この Noa のエージェントペイン";

pub(super) struct HeaderParts {
    pub(super) band: Header,
    pub(super) filter_field: WidgetId,
    pub(super) match_count: WidgetId,
    /// 「?」: the keyboard help, for the pointer too.
    pub(super) help: WidgetId,
}

/// What the header's 「?」 is named by and says when pointed at.
pub(super) const HELP_NAME: &str = "キーボード操作のヘルプ（?）";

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
    let help = tree.insert(
        Some(band.actions),
        Button::new("?")
            .control_size(control_size(ControlSize::Small))
            .tooltip(HELP_NAME),
    );
    tree.set_accessible_label(help, HELP_NAME);
    HeaderParts {
        band,
        filter_field,
        match_count,
        help,
    }
}

/// "{matching} / {total} 件".
pub(super) fn match_text(workers: &[Worker], filter: &Filter) -> String {
    let matching = workers.iter().filter(|w| filter.matches(w)).count();
    format!("{matching} / {} 件", workers.len())
}
