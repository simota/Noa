//! The keyboard help overlay (AC5). `Dashboard` opens and closes the overlay
//! and routes its keys; this fills in the content from `keymap::BINDINGS`.

use noa_gpui_core::style::{AlignItems, FlexDirection, Size as LayoutSize, auto, length};
use noa_gpui_core::widgets::{Button, Container, ControlSize, Kbd, ScrollView};
use noa_gpui_core::{Style, UiTree, WidgetId};

use crate::chrome::text::Text;

use super::keymap::{BINDINGS, Mode};
use super::style::gap;

/// What one row of the list stands for.
pub(super) const ROW_NOTE: &str = "1 行 = 1 ワーカーペイン（依頼の件数ではありません）";

/// Width of the keycaps column.
const KEYS_WIDTH: f32 = 104.0;

const SECTIONS: [(Mode, &str); 3] = [
    (Mode::Browse, "一覧"),
    (Mode::Filter, "絞り込み中"),
    (Mode::Help, "ヘルプ"),
];

/// One help row: the keys of every binding of `mode` sharing `title`.
struct Row {
    keys: Vec<&'static str>,
    title: &'static str,
}

/// The rows of `mode`: one per distinct title, in `BINDINGS` order, with the
/// keys of the bindings that share the title (j and ↓) side by side.
fn rows(mode: Mode) -> Vec<Row> {
    let mut rows: Vec<Row> = Vec::new();
    for binding in BINDINGS.iter().filter(|b| b.mode == mode) {
        match rows.iter_mut().find(|row| row.title == binding.title) {
            Some(row) => row.keys.extend(binding.keys),
            None => rows.push(Row {
                keys: binding.keys.to_vec(),
                title: binding.title,
            }),
        }
    }
    rows
}

/// Fills the overlay `root`: the title, the bindings in a scroll view that
/// gives way when the window is too short for them, and the footer with
/// 閉じる, which stays in view. Returns the scroll view (the keys move it,
/// `Dashboard::scroll_help`) and 閉じる.
pub(super) fn build(tree: &mut UiTree, root: WidgetId) -> (WidgetId, WidgetId) {
    tree.insert(Some(root), Text::Screen.label("キーボード操作"));
    let list = tree.insert(
        Some(root),
        ScrollView::new(Style {
            flex_direction: FlexDirection::Column,
            gap: gap(5.0),
            flex_shrink: 1.0,
            min_size: LayoutSize {
                width: length(0.0),
                height: length(0.0),
            },
            ..Default::default()
        }),
    );
    for (mode, heading) in SECTIONS {
        tree.insert(Some(list), Text::Heading.label(heading));
        for row in rows(mode) {
            let line = tree.insert(
                Some(list),
                Container::row()
                    .align_items(AlignItems::CENTER)
                    .gap(crate::appearance::space(8.0)),
            );
            let keys = tree.insert(
                Some(line),
                Container::new(Style {
                    align_items: AlignItems::CENTER,
                    gap: gap(4.0),
                    size: LayoutSize {
                        width: length(crate::appearance::font(KEYS_WIDTH)),
                        height: auto(),
                    },
                    flex_shrink: 0.0,
                    ..Default::default()
                }),
            );
            for key in row.keys {
                tree.insert(Some(keys), Kbd::new([key]));
            }
            // Wrapped, so a long description (`/`'s) stays inside the
            // help instead of running past its right edge.
            tree.insert(Some(line), Text::Body.label(row.title).wrap(true));
        }
    }
    // What a row is: a pane, which can be given more tasks.
    tree.insert(Some(list), Text::Note.label(ROW_NOTE).wrap(true));
    // The footer: the note on the mouse, and 閉じる at the row's end.
    let footer = tree.insert(
        Some(root),
        Container::row()
            .align_items(AlignItems::CENTER)
            .gap(crate::appearance::space(8.0)),
    );
    let note = tree.insert(
        Some(footer),
        Container::new(Style {
            flex_grow: 1.0,
            flex_shrink: 1.0,
            min_size: LayoutSize {
                width: length(0.0),
                height: auto(),
            },
            ..Default::default()
        }),
    );
    tree.insert(
        Some(note),
        Text::Note
            .label("マウス: 行のボタン・表示の切替・分析はクリックでも操作できます")
            .wrap(true),
    );
    let close = tree.insert(
        Some(footer),
        Button::new("閉じる").control_size(ControlSize::Small),
    );
    (list, close)
}
