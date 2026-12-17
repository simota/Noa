//! Pure layout and hit-testing of the sidebar's tab rows
//! (`tab-bar-position = sidebar`): one fixed-height row per tab, in tab
//! order, under the same toolbar and scrolling the session cards use.

use super::{CARD_PAD, Point, SidebarMetrics, SidebarRect, clamp_scroll};

/// Width of the close zone at a row's right end.
const TAB_CLOSE_W: u32 = 34;

/// One tab row at least partly inside the viewport.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TabRow {
    pub index: usize,
    /// The visible part of the row, in window pixels.
    pub bounds: SidebarRect,
    /// Pixels of the row scrolled off above `bounds`.
    pub cut_top: u32,
}

/// What a press on the sidebar resolves to while it lists tabs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabRowHit {
    Select(usize),
    Close(usize),
    NewTab,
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

    /// The columns of a row `row_w` wide, as `(x, width)` from its left edge:
    /// the title, then the close zone.
    pub fn tab_row_columns(&self, row_w: u32) -> ((u32, u32), (u32, u32)) {
        let close_w = self.s(TAB_CLOSE_W).min(row_w);
        let close_x = row_w - close_w;
        let title_x = self.s(CARD_PAD).min(close_x);
        ((title_x, close_x - title_x), (close_x, close_w))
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
        count: usize,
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
            .tab_rows(bounds, count, scroll_offset)
            .into_iter()
            .find(|row| row.bounds.contains(point))?;
        let (_, (close_x, _)) = self.tab_row_columns(row.bounds.w);
        Some(if point.x - row.bounds.x >= close_x {
            TabRowHit::Close(row.index)
        } else {
            TabRowHit::Select(row.index)
        })
    }

    /// The scroll offset once the row at `index` of `count` is gone: what it
    /// took up above the viewport goes with it, so no other row in view leaves.
    pub fn scroll_without_row(
        &self,
        bounds: SidebarRect,
        count: usize,
        index: usize,
        scroll_offset: u32,
    ) -> u32 {
        let vp_h = self.bands(bounds).viewport.h;
        let scroll = clamp_scroll(scroll_offset, self.content_height(count), vp_h);
        let top = index as u32 * self.card_stride;
        let cut = scroll.saturating_sub(top).min(self.card_stride);
        clamp_scroll(scroll - cut, self.content_height(count - 1), vp_h)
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
        let hit = |x, y, scroll| metrics().tab_row_hit(BOUNDS, 10, scroll, Point::new(x, y));
        assert_eq!(hit(10, 35, 0), Some(TabRowHit::Select(0)));
        assert_eq!(hit(165, 65, 0), Some(TabRowHit::Select(1)));
        assert_eq!(hit(166, 65, 0), Some(TabRowHit::Close(1)));
        assert_eq!(hit(10, 35, 60), Some(TabRowHit::Select(2)));
        assert_eq!(hit(180, 15, 60), Some(TabRowHit::NewTab));
        assert_eq!(hit(10, 15, 0), None);
        let below_the_last = Point::new(10, 70);
        assert_eq!(metrics().tab_row_hit(BOUNDS, 1, 0, below_the_last), None);
    }

    #[test]
    fn rows_and_hits_scale_with_the_display() {
        let metrics = SidebarMetrics::for_tab_rows(2.0, noa_config::DEFAULT_SIDEBAR_TAB_HEIGHT);
        let bounds = SidebarRect::new(0, 0, 400, 240);
        let rows = metrics.tab_rows(bounds, 2, 0);
        assert_eq!(rows[1].bounds, SidebarRect::new(0, 120, 400, 60));
        assert_eq!(
            metrics.tab_row_hit(bounds, 2, 0, Point::new(332, 130)),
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
        let hit = |x, y| metrics.tab_row_hit(BOUNDS, 3, 0, Point::new(x, y));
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
                let after = metrics.scroll_without_row(BOUNDS, count, closed, scroll);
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
        assert_eq!(metrics.scroll_without_row(BOUNDS, count, 0, 90), 60);
        assert_eq!(metrics.scroll_without_row(BOUNDS, count, 4, 90), 90);
        assert_eq!(metrics.scroll_without_row(BOUNDS, count, 9, 210), 180);
        assert_eq!(metrics.scroll_without_row(BOUNDS, 1, 0, 0), 0);
    }
}
