//! The repository, worktree and file columns, and the commit list.
//!
//! noa-gpui 0.4's `BrowserView` and `TableView` draw 13 px rows that ignore the
//! text scale, one string per row, so a narrow column cut the state words off its
//! end. These rows are the widget's own: the name, then the states that need a
//! person as tags, then the rest as a muted note, on one line while they fit; the
//! tags and note wrap onto a second line instead of being cut, and the name is cut
//! at its tail. Each row is pressed as a whole and is announced by its full title.
//! A list with rows below its fold says how many under it. The keyboard steps
//! through a list as the table it replaced did: ↑↓, Home/End, PageUp/PageDown.

use noa_gpui_core::style::{
    AlignItems, FlexDirection, FlexWrap, Overflow, Rect as LayoutRect, Size as LayoutSize, auto,
    length, percent,
};
use noa_gpui_core::widgets::{Container, Label, Pressable, ScrollView, Truncation};
use noa_gpui_core::{Key, Role, Style, UiTree, WidgetId};
use noa_gpui_text::TextStore;

use crate::chrome::look::{Look, state_mark};
use crate::chrome::text::Text;

/// One row: what it selects, its name, its states and the rest in words.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Row<K> {
    pub kind: K,
    /// What the row stands for whatever its place: a repository's root, a
    /// worktree's cwd, a file's cwd and path, a commit's cwd and SHA. A list
    /// rebuilt after a refresh gives the focus back to the row with the same
    /// identity, not to whatever row now has the old one's place.
    pub id: String,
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
    pub(super) scroll: WidgetId,
    list: WidgetId,
    /// "▼ ほかに n 件" under the list while rows lie below its fold.
    pub(super) cue: WidgetId,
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
        let cue = tree.insert(
            Some(parent),
            Text::Note
                .label("")
                .max_lines(1)
                .truncation(Truncation::Tail),
        );
        tree.set_hidden(cue, true);
        Self {
            scroll,
            list,
            cue,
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
            .map(|row| row.id.clone());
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
            if focused.as_ref() == Some(&row.id) {
                tree.set_focus(Some(id));
            }
            self.rows.push(id);
        }
        self.shown = rows;
        self.empty = empty.to_owned();
    }

    /// Says how many rows lie below the fold, under the list; true when that
    /// changed what is shown, so the layout must be prepared again.
    pub fn update_cue(&self, tree: &mut UiTree) -> bool {
        let Some(view) = tree.window_rect(self.scroll) else {
            return false;
        };
        let below = self
            .rows
            .iter()
            .filter_map(|&row| tree.window_rect(row))
            .filter(|row| row.y + row.height > view.y + view.height + 0.5)
            .count();
        let text = format!("▼ ほかに {below} 件");
        let hidden = below == 0;
        let shown = tree.get::<Label>(self.cue).map(|l| l.text().to_owned());
        if hidden == tree.is_hidden(self.cue) && (hidden || shown.as_deref() == Some(&text)) {
            return false;
        }
        tree.set_hidden(self.cue, hidden);
        tree.update::<Label, _>(self.cue, |label, cx| label.set_text(cx, text));
        true
    }

    /// The height the rows take, all of them shown.
    pub fn content_height(&self, tree: &UiTree) -> f32 {
        tree.layout(self.list).map_or(0.0, |l| l.rect.height)
    }

    /// The row a key moves from: the focused one, if it is this list's.
    pub fn focused(&self, tree: &UiTree) -> Option<&K> {
        tree.focused().and_then(|id| self.kind_of(id))
    }

    /// What the row `id` selects, when it is one of this list's.
    pub fn kind_of(&self, id: WidgetId) -> Option<&K> {
        let at = self.rows.iter().position(|&row| row == id)?;
        self.shown.get(at).map(|row| &row.kind)
    }

    /// The row a vertical move key goes to from the focused row of this list:
    /// ↑↓ one row, Home/End the first and last, PageUp/PageDown as many rows
    /// as the list shows at once; it stays at either end. None when the key
    /// is another or no row of this list has the focus.
    pub fn step(&self, tree: &UiTree, key: Key) -> Option<K> {
        let at = tree
            .focused()
            .and_then(|f| self.rows.iter().position(|&id| id == f))?;
        let last = self.shown.len().checked_sub(1)?;
        let page = self.page(tree);
        let to = match key {
            Key::ArrowUp => at.saturating_sub(1),
            Key::ArrowDown => (at + 1).min(last),
            Key::Home => 0,
            Key::End => last,
            Key::PageUp => at.saturating_sub(page),
            Key::PageDown => (at + page).min(last),
            _ => return None,
        };
        self.shown.get(to).map(|row| row.kind.clone())
    }

    /// How many rows the list shows whole at once; at least one.
    fn page(&self, tree: &UiTree) -> usize {
        let Some(view) = tree.window_rect(self.scroll) else {
            return 1;
        };
        self.rows
            .iter()
            .filter_map(|&row| tree.window_rect(row))
            .filter(|row| row.y >= view.y - 0.5 && row.y + row.height <= view.y + view.height + 0.5)
            .count()
            .max(1)
    }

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
            flex_direction: FlexDirection::Row,
            align_items: AlignItems::CENTER,
            flex_shrink: 0.0,
            gap: LayoutSize {
                width: length(crate::appearance::space(4.0)),
                height: length(0.0),
            },
            padding: LayoutRect {
                left: length(crate::appearance::space(8.0)),
                right: length(crate::appearance::space(6.0)),
                top: length(crate::appearance::space(3.0)),
                bottom: length(crate::appearance::space(3.0)),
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
    let line = tree.insert(
        Some(press),
        Container::new(Style {
            flex_direction: FlexDirection::Row,
            flex_wrap: FlexWrap::Wrap,
            align_items: AlignItems::CENTER,
            flex_grow: 1.0,
            flex_shrink: 1.0,
            flex_basis: length(0.0),
            gap: LayoutSize {
                width: length(crate::appearance::space(6.0)),
                height: length(crate::appearance::space(2.0)),
            },
            min_size: LayoutSize {
                width: length(0.0),
                height: auto(),
            },
            ..Default::default()
        }),
    );
    tree.insert(
        Some(line),
        Text::Body
            .label(row.name.clone())
            .truncation(Truncation::Tail),
    );
    for look in &row.states {
        state_mark(tree, line, look.clone());
    }
    if !row.note.is_empty() {
        tree.insert(
            Some(line),
            Text::Note
                .label(row.note.clone())
                .truncation(Truncation::Tail),
        );
    }
    if row.opens {
        tree.insert(Some(press), Text::Note.label("›"));
    }
    press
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
        .background(Role::Separator)
        .focus_group(true),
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
