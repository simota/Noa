//! Pure layout and hit-testing of the sidebar's tab rows
//! (`tab-bar-position = sidebar`): one fixed-height row per tab, in tab
//! order, each expanded tab followed by one row per pane, under the same
//! toolbar and scrolling the session cards use.

use super::{CARD_PAD, Point, SidebarMetrics, SidebarRect, clamp_scroll};

/// Width of the close zone at a row's right end.
const TAB_CLOSE_W: u32 = 34;
/// Width of the zone before the close zone that expands or collapses a tab
/// with more than one pane.
const TAB_DISCLOSE_W: u32 = 30;
/// How far a pane row's title sits right of a tab row's.
const PANE_INDENT: u32 = 16;

/// One row of the tab list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabListEntry {
    /// The tab at `tab` with its `panes` split panes; `expanded` while its
    /// pane rows follow it.
    Tab {
        tab: usize,
        panes: usize,
        expanded: bool,
    },
    /// The pane at `pane`, in split-tree order, of the expanded tab at `tab`.
    Pane { tab: usize, pane: usize },
}

impl TabListEntry {
    /// Whether the row carries the mark that expands or collapses its tab.
    pub fn discloses(self) -> bool {
        matches!(self, Self::Tab { panes, .. } if panes > 1)
    }
}

/// The rows of tabs with `pane_counts[i]` panes each, a tab at `i` expanded
/// when `expanded[i]`. A tab with one pane never expands: its row is the pane.
pub fn tab_list_entries(pane_counts: &[usize], expanded: &[bool]) -> Vec<TabListEntry> {
    let mut entries = Vec::with_capacity(pane_counts.len());
    for (tab, &panes) in pane_counts.iter().enumerate() {
        let expanded = panes > 1 && expanded.get(tab).copied().unwrap_or(false);
        entries.push(TabListEntry::Tab {
            tab,
            panes,
            expanded,
        });
        if expanded {
            entries.extend((0..panes).map(|pane| TabListEntry::Pane { tab, pane }));
        }
    }
    entries
}

/// The index of the row of the tab at `tab`, and how many rows it and its
/// pane rows take.
pub fn tab_entry_span(entries: &[TabListEntry], tab: usize) -> Option<(usize, usize)> {
    let start = entries
        .iter()
        .position(|entry| matches!(entry, TabListEntry::Tab { tab: t, .. } if *t == tab))?;
    let len = 1 + entries[start + 1..]
        .iter()
        .take_while(|entry| matches!(entry, TabListEntry::Pane { .. }))
        .count();
    Some((start, len))
}

/// One tab row at least partly inside the viewport.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TabRow {
    pub index: usize,
    /// The visible part of the row, in window pixels.
    pub bounds: SidebarRect,
    /// Pixels of the row scrolled off above `bounds`.
    pub cut_top: u32,
}

/// What a press on the sidebar resolves to while it lists tabs. Tabs and
/// panes are named by their index among the tabs and in their tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabRowHit {
    Select(usize),
    Close(usize),
    ToggleExpanded(usize),
    SelectPane { tab: usize, pane: usize },
    NewTab,
}

/// Where a tab row's parts sit, each as `(x, width)` from the row's left
/// edge. `disclose` is empty on a row without the expand mark.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TabRowColumns {
    pub title: (u32, u32),
    pub disclose: (u32, u32),
    pub close: (u32, u32),
}

impl SidebarMetrics {
    /// The metrics of a sidebar that lists tabs: the card dimensions hold one
    /// tab row, so scrolling and content height follow the rows. `row_height`
    /// is one row's height in points (`sidebar-tab-height`).
    pub fn for_tab_rows(scale: f32, row_height: f32) -> Self {
        let mut metrics = Self::new_with_preview_lines(scale, 0);
        metrics.card_h = ((row_height * scale).round() as u32).max(1);
        metrics.card_stride = metrics.card_h + metrics.card_gutter;
        metrics
    }

    /// The columns of a tab row `row_w` wide: the title, the expand mark
    /// when the row `discloses`, then the close zone.
    pub fn tab_row_columns(&self, row_w: u32, discloses: bool) -> TabRowColumns {
        let close_w = self.s(TAB_CLOSE_W).min(row_w);
        let close_x = row_w - close_w;
        let disclose_w = if discloses {
            self.s(TAB_DISCLOSE_W).min(close_x)
        } else {
            0
        };
        let disclose_x = close_x - disclose_w;
        let title_x = self.s(CARD_PAD).min(disclose_x);
        TabRowColumns {
            title: (title_x, disclose_x - title_x),
            disclose: (disclose_x, disclose_w),
            close: (close_x, close_w),
        }
    }

    /// The title of a pane row `row_w` wide, as `(x, width)` from its left
    /// edge: indented under its tab's, running to the row's end pad.
    pub fn pane_row_title(&self, row_w: u32) -> (u32, u32) {
        let end = row_w.saturating_sub(self.s(CARD_PAD));
        let x = self.s(CARD_PAD + PANE_INDENT).min(end);
        (x, end - x)
    }

    pub fn tab_rows(&self, bounds: SidebarRect, count: usize, scroll_offset: u32) -> Vec<TabRow> {
        let vp = self.bands(bounds).viewport;
        let scroll = clamp_scroll(scroll_offset, self.content_height(count), vp.h);
        (0..count)
            .filter_map(|index| {
                let top = index as u32 * self.card_stride;
                let visible_top = top.max(scroll);
                let visible_bottom = (top + self.card_h).min(scroll + vp.h);
                (visible_bottom > visible_top).then(|| TabRow {
                    index,
                    bounds: SidebarRect::new(
                        vp.x,
                        vp.y + visible_top - scroll,
                        vp.w,
                        visible_bottom - visible_top,
                    ),
                    cut_top: visible_top - top,
                })
            })
            .collect()
    }

    pub fn tab_row_hit(
        &self,
        bounds: SidebarRect,
        entries: &[TabListEntry],
        scroll_offset: u32,
        point: Point,
    ) -> Option<TabRowHit> {
        if self
            .new_button_rect(self.bands(bounds).toolbar)
            .contains(point)
        {
            return Some(TabRowHit::NewTab);
        }
        let row = self
            .tab_rows(bounds, entries.len(), scroll_offset)
            .into_iter()
            .find(|row| row.bounds.contains(point))?;
        let entry = entries[row.index];
        let tab = match entry {
            TabListEntry::Tab { tab, .. } => tab,
            TabListEntry::Pane { tab, pane } => return Some(TabRowHit::SelectPane { tab, pane }),
        };
        let columns = self.tab_row_columns(row.bounds.w, entry.discloses());
        let x = point.x - row.bounds.x;
        Some(if x >= columns.close.0 {
            TabRowHit::Close(tab)
        } else if x >= columns.disclose.0 && columns.disclose.1 > 0 {
            TabRowHit::ToggleExpanded(tab)
        } else {
            TabRowHit::Select(tab)
        })
    }

    /// `scroll_offset` kept within a list of `count` rows, for a list that
    /// just changed length under it.
    pub fn scroll_within_rows(&self, bounds: SidebarRect, count: usize, scroll_offset: u32) -> u32 {
        clamp_scroll(
            scroll_offset,
            self.content_height(count),
            self.bands(bounds).viewport.h,
        )
    }

    /// The scroll offset once the `removed` rows from `index` of `count` are
    /// gone: what they took up above the viewport goes with them, so no other
    /// row in view leaves.
    pub fn scroll_without_rows(
        &self,
        bounds: SidebarRect,
        count: usize,
        index: usize,
        removed: usize,
        scroll_offset: u32,
    ) -> u32 {
        let vp_h = self.bands(bounds).viewport.h;
        let scroll = clamp_scroll(scroll_offset, self.content_height(count), vp_h);
        let top = index as u32 * self.card_stride;
        let cut = scroll.saturating_sub(top).min(self.content_height(removed));
        clamp_scroll(scroll - cut, self.content_height(count - removed), vp_h)
    }

    /// How many of the `waiting` rows are less than half in view, `(above,
    /// below)` the viewport.
    pub fn waiting_tab_rows_out_of_view(
        &self,
        bounds: SidebarRect,
        waiting: &[bool],
        scroll_offset: u32,
    ) -> (usize, usize) {
        let vp_h = self.bands(bounds).viewport.h;
        let scroll = clamp_scroll(scroll_offset, self.content_height(waiting.len()), vp_h);
        let mut counts = (0, 0);
        for (index, _) in waiting.iter().enumerate().filter(|(_, waits)| **waits) {
            let middle = index as u32 * self.card_stride + self.card_h / 2;
            if middle < scroll {
                counts.0 += 1;
            } else if middle >= scroll + vp_h {
                counts.1 += 1;
            }
        }
        counts
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 200px-wide band with the 30px toolbar and room for three rows.
    const BOUNDS: SidebarRect = SidebarRect {
        x: 0,
        y: 0,
        w: 200,
        h: 120,
    };

    fn metrics() -> SidebarMetrics {
        SidebarMetrics::for_tab_rows(1.0, noa_config::DEFAULT_SIDEBAR_TAB_HEIGHT)
    }

    /// `count` tabs of one pane each.
    fn single_pane_tabs(count: usize) -> Vec<TabListEntry> {
        tab_list_entries(&vec![1; count], &[])
    }

    #[test]
    fn rows_stack_one_per_tab_below_the_toolbar() {
        let rows = metrics().tab_rows(BOUNDS, 2, 0);
        assert_eq!(
            rows,
            vec![
                TabRow {
                    index: 0,
                    bounds: SidebarRect::new(0, 30, 200, 30),
                    cut_top: 0
                },
                TabRow {
                    index: 1,
                    bounds: SidebarRect::new(0, 60, 200, 30),
                    cut_top: 0
                },
            ]
        );
        assert!(metrics().tab_rows(BOUNDS, 0, 0).is_empty());
    }

    #[test]
    fn scrolled_rows_are_cut_at_both_viewport_edges() {
        let rows = metrics().tab_rows(BOUNDS, 10, 10);
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].bounds, SidebarRect::new(0, 30, 200, 20));
        assert_eq!(rows[0].cut_top, 10);
        assert_eq!(rows[3].bounds, SidebarRect::new(0, 110, 200, 10));
        assert_eq!(rows[3].cut_top, 0);
    }

    #[test]
    fn a_press_selects_closes_or_opens_a_tab() {
        let tabs = single_pane_tabs(10);
        let hit = |x, y, scroll| metrics().tab_row_hit(BOUNDS, &tabs, scroll, Point::new(x, y));
        assert_eq!(hit(10, 35, 0), Some(TabRowHit::Select(0)));
        assert_eq!(hit(165, 65, 0), Some(TabRowHit::Select(1)));
        assert_eq!(hit(166, 65, 0), Some(TabRowHit::Close(1)));
        assert_eq!(hit(10, 35, 60), Some(TabRowHit::Select(2)));
        assert_eq!(hit(180, 15, 60), Some(TabRowHit::NewTab));
        assert_eq!(hit(10, 15, 0), None);
        let below_the_last = Point::new(10, 70);
        assert_eq!(
            metrics().tab_row_hit(BOUNDS, &single_pane_tabs(1), 0, below_the_last),
            None
        );
    }

    #[test]
    fn rows_and_hits_scale_with_the_display() {
        let metrics = SidebarMetrics::for_tab_rows(2.0, noa_config::DEFAULT_SIDEBAR_TAB_HEIGHT);
        let bounds = SidebarRect::new(0, 0, 400, 240);
        let rows = metrics.tab_rows(bounds, 2, 0);
        assert_eq!(rows[1].bounds, SidebarRect::new(0, 120, 400, 60));
        assert_eq!(
            metrics.tab_row_hit(bounds, &single_pane_tabs(2), 0, Point::new(332, 130)),
            Some(TabRowHit::Close(1))
        );
    }

    #[test]
    fn rows_and_hits_follow_a_non_default_height() {
        let metrics = SidebarMetrics::for_tab_rows(1.0, 50.0);
        let rows = metrics.tab_rows(BOUNDS, 2, 0);
        assert_eq!(rows[0].bounds, SidebarRect::new(0, 30, 200, 50));
        assert_eq!(rows[1].bounds, SidebarRect::new(0, 80, 200, 40));
        assert_eq!(rows[1].cut_top, 0);
        let tabs = single_pane_tabs(3);
        let hit = |x, y| metrics.tab_row_hit(BOUNDS, &tabs, 0, Point::new(x, y));
        assert_eq!(hit(10, 79), Some(TabRowHit::Select(0)));
        assert_eq!(hit(10, 80), Some(TabRowHit::Select(1)));
        assert_eq!(hit(180, 100), Some(TabRowHit::Close(1)));
        let scaled = SidebarMetrics::for_tab_rows(2.0, 50.0);
        assert_eq!(scaled.card_h, 100);
        assert_eq!(
            metrics.content_height(4),
            SidebarMetrics::for_tab_rows(1.0, 30.0).content_height(4) + 4 * 20
        );
    }

    #[test]
    fn waiting_rows_out_of_view_are_counted_by_side() {
        let mut waiting = [false; 10];
        waiting[0] = true;
        waiting[4] = true;
        waiting[8] = true;
        waiting[9] = true;
        let count = |scroll| metrics().waiting_tab_rows_out_of_view(BOUNDS, &waiting, scroll);
        assert_eq!(count(0), (0, 3));
        assert_eq!(count(90), (1, 2));
        assert_eq!(count(u32::MAX), (2, 0));
    }

    #[test]
    fn the_front_tab_is_scrolled_into_view() {
        let metrics = metrics();
        let scroll = metrics.scroll_to_show(BOUNDS, 10, 9, 0);
        let last = metrics.tab_rows(BOUNDS, 10, scroll).pop().unwrap();
        assert_eq!(
            (last.index, last.bounds.h, last.cut_top),
            (9, metrics.card_h, 0)
        );
    }

    #[test]
    fn a_row_leaving_the_list_keeps_the_rows_in_view() {
        let metrics = metrics();
        let count = 10;
        let shown = |count, scroll| -> Vec<usize> {
            metrics
                .tab_rows(BOUNDS, count, scroll)
                .into_iter()
                .filter(|row| row.bounds.h == metrics.card_h)
                .map(|row| row.index)
                .collect()
        };
        for scroll in 0..=metrics.content_height(count) - 90 {
            for closed in 0..count {
                let after = metrics.scroll_without_rows(BOUNDS, count, closed, 1, scroll);
                let now = shown(count - 1, after);
                for row in shown(count, scroll)
                    .into_iter()
                    .filter(|row| *row != closed)
                {
                    let row = row - usize::from(row > closed);
                    assert!(now.contains(&row), "{closed} closed at {scroll}: {now:?}");
                }
            }
        }
        assert_eq!(metrics.scroll_without_rows(BOUNDS, count, 0, 1, 90), 60);
        assert_eq!(metrics.scroll_without_rows(BOUNDS, count, 4, 1, 90), 90);
        assert_eq!(metrics.scroll_without_rows(BOUNDS, count, 9, 1, 210), 180);
        assert_eq!(metrics.scroll_without_rows(BOUNDS, 1, 0, 1, 0), 0);
    }

    #[test]
    fn an_expanded_tab_is_followed_by_its_pane_rows() {
        use TabListEntry::{Pane, Tab};
        let entries = tab_list_entries(&[2, 1, 3, 2], &[true, true, false, true]);
        assert_eq!(
            entries,
            vec![
                Tab {
                    tab: 0,
                    panes: 2,
                    expanded: true
                },
                Pane { tab: 0, pane: 0 },
                Pane { tab: 0, pane: 1 },
                Tab {
                    tab: 1,
                    panes: 1,
                    expanded: false
                },
                Tab {
                    tab: 2,
                    panes: 3,
                    expanded: false
                },
                Tab {
                    tab: 3,
                    panes: 2,
                    expanded: true
                },
                Pane { tab: 3, pane: 0 },
                Pane { tab: 3, pane: 1 },
            ]
        );
        let discloses: Vec<bool> = entries.iter().map(|entry| entry.discloses()).collect();
        assert_eq!(
            discloses,
            [true, false, false, false, true, true, false, false]
        );
        assert_eq!(tab_entry_span(&entries, 0), Some((0, 3)));
        assert_eq!(tab_entry_span(&entries, 1), Some((3, 1)));
        assert_eq!(tab_entry_span(&entries, 2), Some((4, 1)));
        assert_eq!(tab_entry_span(&entries, 3), Some((5, 3)));
        assert_eq!(tab_entry_span(&entries, 4), None);
        assert_eq!(tab_list_entries(&[2], &[]).len(), 1);
    }

    #[test]
    fn a_press_toggles_a_tab_or_selects_one_of_its_panes() {
        let entries = tab_list_entries(&[2, 1], &[true]);
        let hit = |x, y| metrics().tab_row_hit(BOUNDS, &entries, 0, Point::new(x, y));
        assert_eq!(hit(10, 35), Some(TabRowHit::Select(0)));
        assert_eq!(hit(135, 35), Some(TabRowHit::Select(0)));
        assert_eq!(hit(136, 35), Some(TabRowHit::ToggleExpanded(0)));
        assert_eq!(hit(165, 35), Some(TabRowHit::ToggleExpanded(0)));
        assert_eq!(hit(166, 35), Some(TabRowHit::Close(0)));
        assert_eq!(hit(10, 65), Some(TabRowHit::SelectPane { tab: 0, pane: 0 }));
        assert_eq!(
            hit(190, 95),
            Some(TabRowHit::SelectPane { tab: 0, pane: 1 })
        );
        assert_eq!(
            metrics().tab_row_hit(BOUNDS, &entries, 30, Point::new(150, 95)),
            Some(TabRowHit::Select(1))
        );
    }

    #[test]
    fn only_a_tab_with_several_panes_gives_room_to_the_expand_mark() {
        let metrics = metrics();
        let plain = metrics.tab_row_columns(200, false);
        assert_eq!(plain.title, (12, 154));
        assert_eq!(plain.disclose, (166, 0));
        assert_eq!(plain.close, (166, 34));
        let grouped = metrics.tab_row_columns(200, true);
        assert_eq!(grouped.title, (12, 124));
        assert_eq!(grouped.disclose, (136, 30));
        assert_eq!(grouped.close, plain.close);
        assert_eq!(metrics.pane_row_title(200), (28, 160));
        assert_eq!(metrics.pane_row_title(20), (8, 0));
    }

    #[test]
    fn a_list_that_shrinks_under_its_scroll_answers_the_next_wheel_turn() {
        let metrics = metrics();
        let max = |count| metrics.content_height(count) - 90;
        let wheel_up =
            |scroll: u32, count| clamp_scroll(scroll - 30, metrics.content_height(count), 90);
        let stale = max(10);
        assert_eq!(
            wheel_up(stale, 4),
            max(4),
            "a stale offset swallows the turn"
        );
        let kept = metrics.scroll_within_rows(BOUNDS, 4, stale);
        assert_eq!(kept, max(4));
        assert_eq!(wheel_up(kept, 4), max(4) - 30);
        assert_eq!(metrics.scroll_within_rows(BOUNDS, 10, 60), 60);
        assert_eq!(metrics.scroll_within_rows(BOUNDS, 2, 60), 0);
    }

    #[test]
    fn a_tab_leaving_with_its_pane_rows_keeps_the_rows_in_view() {
        let metrics = metrics();
        assert_eq!(metrics.scroll_without_rows(BOUNDS, 10, 0, 3, 120), 30);
        assert_eq!(metrics.scroll_without_rows(BOUNDS, 10, 2, 3, 120), 60);
        assert_eq!(metrics.scroll_without_rows(BOUNDS, 10, 6, 3, 120), 120);
        assert_eq!(metrics.scroll_without_rows(BOUNDS, 10, 7, 3, 210), 120);
    }
}
