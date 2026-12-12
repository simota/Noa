//! The repository, worktree and file columns, and the commit list.
//!
//! noa-gpui 0.4's `BrowserView` and `TableView` draw 13 px rows that ignore the
//! text scale, one string per row, so a narrow column cut the state words off its
//! end. These rows are the widget's own: the name on one line (cut at its tail),
//! then the states that need a person as tags and the rest as a muted note, which
//! wrap onto further lines instead of being cut. Each row is pressed as a whole and
//! is announced by its full title.

use noa_gpui_core::style::{
    AlignItems, FlexDirection, FlexWrap, Overflow, Rect as LayoutRect, Size as LayoutSize, auto,
    length, percent,
};
use noa_gpui_core::widgets::{Container, Pressable, ScrollView, Truncation};
use noa_gpui_core::{Role, Style, UiTree, WidgetId};
use noa_gpui_text::TextStore;

use crate::chrome::look::{Look, state_mark};
use crate::chrome::text::Text;

/// One row: what it selects, its name, its states and the rest in words.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Row<K> {
    pub kind: K,
    pub name: String,
    pub states: Vec<Look>,
    pub note: String,
    /// The row's whole title: its accessible name and tooltip.
    pub title: String,
    /// Whether choosing it fills the next column.
    pub opens: bool,
    pub selected: bool,
}

/// A scrolling list of rows; rebuilt only when what it shows changes, so a
/// change of selection keeps its scroll position and the focused row.
pub(super) struct List<K> {
    list: WidgetId,
    shown: Vec<Row<K>>,
    empty: String,
    rows: Vec<WidgetId>,
}

impl<K: Clone + PartialEq> List<K> {
    pub fn new(tree: &mut UiTree, parent: WidgetId, style: Style) -> Self {
        let scroll = tree.insert(Some(parent), ScrollView::new(style));
        let list = tree.insert(
            Some(scroll),
            Container::new(Style {
                flex_direction: FlexDirection::Column,
                gap: LayoutSize {
                    width: length(0.0),
                    height: length(crate::appearance::space(2.0)),
                },
                padding: LayoutRect::length(crate::appearance::space(4.0)),
                size: LayoutSize {
                    width: percent(1.0),
                    height: auto(),
                },
                ..Default::default()
            }),
        );
        Self {
            list,
            shown: Vec::new(),
            empty: String::new(),
            rows: Vec::new(),
        }
    }

    /// Shows `rows`, or `empty` in words when there are none.
    pub fn show(
        &mut self,
        tree: &mut UiTree,
        text: &mut TextStore,
        rows: Vec<Row<K>>,
        empty: &str,
    ) {
        let unselected = |rows: &[Row<K>]| {
            rows.iter()
                .map(|r| Row {
                    selected: false,
                    ..r.clone()
                })
                .collect::<Vec<_>>()
        };
        if unselected(&rows) == unselected(&self.shown) && empty == self.empty {
            for (row, &id) in rows.iter().zip(&self.rows) {
                tree.update::<Pressable, _>(id, |p, cx| p.set_selected(cx, row.selected));
            }
            self.shown = rows;
            return;
        }
        let focused = tree
            .focused()
            .and_then(|f| self.rows.iter().position(|&id| id == f))
            .and_then(|at| self.shown.get(at))
            .map(|row| row.kind.clone());
        for child in tree.children(self.list).to_vec() {
            tree.remove(child, text);
        }
        self.rows.clear();
        if rows.is_empty() && !empty.is_empty() {
            tree.insert(
                Some(self.list),
                Text::Note.label(empty).wrap(true).max_lines(3),
            );
        }
        for row in &rows {
            let id = insert_row(tree, self.list, row);
            if focused.as_ref() == Some(&row.kind) {
                tree.set_focus(Some(id));
            }
            self.rows.push(id);
        }
        self.shown = rows;
        self.empty = empty.to_owned();
    }

    /// What the row `id` selects, when it is one of this list's.
    pub fn kind_of(&self, id: WidgetId) -> Option<&K> {
        let at = self.rows.iter().position(|&row| row == id)?;
        self.shown.get(at).map(|row| &row.kind)
    }

    #[cfg(test)]
    pub fn row_of(&self, kind: &K) -> Option<WidgetId> {
        let at = self.shown.iter().position(|row| row.kind == *kind)?;
        self.rows.get(at).copied()
    }

    #[cfg(test)]
    pub fn shown(&self) -> &[Row<K>] {
        &self.shown
    }

    #[cfg(test)]
    pub fn rows(&self) -> &[WidgetId] {
        &self.rows
    }
}

fn insert_row<K>(tree: &mut UiTree, parent: WidgetId, row: &Row<K>) -> WidgetId {
    let press = tree.insert(
        Some(parent),
        Pressable::new(Style {
            flex_direction: FlexDirection::Column,
            flex_shrink: 0.0,
            gap: LayoutSize {
                width: length(0.0),
                height: length(crate::appearance::space(3.0)),
            },
            padding: LayoutRect {
                left: length(crate::appearance::space(8.0)),
                right: length(crate::appearance::space(6.0)),
                top: length(crate::appearance::space(4.0)),
                bottom: length(crate::appearance::space(4.0)),
            },
            size: LayoutSize {
                width: percent(1.0),
                height: auto(),
            },
            ..Default::default()
        })
        .label(row.title.clone())
        .tooltip(row.title.clone())
        .selected(row.selected),
    );
    let line = tree.insert(Some(press), line_style(false));
    tree.insert(
        Some(line),
        Text::Body
            .label(row.name.clone())
            .truncation(Truncation::Tail),
    );
    if row.opens {
        tree.insert(Some(line), Container::row().grow(1.0));
        tree.insert(Some(line), Text::Note.label("›"));
    }
    if row.states.is_empty() && row.note.is_empty() {
        return press;
    }
    let more = tree.insert(Some(press), line_style(true));
    for look in &row.states {
        state_mark(tree, more, look.clone());
    }
    if !row.note.is_empty() {
        tree.insert(Some(more), Text::Note.label(row.note.clone()).wrap(true));
    }
    press
}

fn line_style(wrap: bool) -> Container {
    Container::new(Style {
        flex_direction: FlexDirection::Row,
        flex_wrap: if wrap {
            FlexWrap::Wrap
        } else {
            FlexWrap::NoWrap
        },
        align_items: AlignItems::CENTER,
        gap: LayoutSize {
            width: length(crate::appearance::space(6.0)),
            height: length(crate::appearance::space(3.0)),
        },
        size: LayoutSize {
            width: percent(1.0),
            height: auto(),
        },
        min_size: LayoutSize {
            width: length(0.0),
            height: auto(),
        },
        ..Default::default()
    })
}

/// A list that fills its parent and scrolls on its own.
pub(super) fn fill_style() -> Style {
    Style {
        flex_direction: FlexDirection::Column,
        flex_grow: 1.0,
        flex_shrink: 1.0,
        flex_basis: length(0.0),
        size: LayoutSize {
            width: percent(1.0),
            height: auto(),
        },
        min_size: LayoutSize {
            width: length(0.0),
            height: length(0.0),
        },
        overflow: noa_gpui_core::style::Point {
            x: Overflow::Hidden,
            y: Overflow::Scroll,
        },
        ..Default::default()
    }
}

/// Three lists side by side with a separator line between each, in a row that
/// fills `parent`; returns the row.
pub(super) fn columns<K: Clone + PartialEq>(
    tree: &mut UiTree,
    parent: WidgetId,
) -> (WidgetId, [List<K>; 3]) {
    let host = tree.insert(
        Some(parent),
        Container::new(Style {
            flex_direction: FlexDirection::Row,
            flex_grow: 1.0,
            flex_shrink: 1.0,
            flex_basis: length(0.0),
            gap: LayoutSize {
                width: length(1.0),
                height: length(0.0),
            },
            size: LayoutSize {
                width: percent(1.0),
                height: auto(),
            },
            min_size: LayoutSize {
                width: auto(),
                height: length(0.0),
            },
            ..Default::default()
        })
        .background(Role::Separator),
    );
    let lists = [(); 3].map(|()| {
        let cell = tree.insert(
            Some(host),
            Container::new(Style {
                flex_direction: FlexDirection::Column,
                flex_grow: 1.0,
                flex_shrink: 1.0,
                flex_basis: length(0.0),
                size: LayoutSize {
                    width: auto(),
                    height: percent(1.0),
                },
                min_size: LayoutSize {
                    width: length(0.0),
                    height: length(0.0),
                },
                ..Default::default()
            })
            .background(Role::Surface)
            .clip(true),
        );
        List::new(tree, cell, fill_style())
    });
    (host, lists)
}
