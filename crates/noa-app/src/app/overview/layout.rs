use super::super::*;
// v3 paging pure fns: imported locally (rather than through app.rs's shared
// `use crate::session_overview::{...}` block) to keep this file's diff
// self-contained.
use crate::session_overview::{
    TileStatus, TitleMark, clamp_overview_page, overview_page_count, overview_page_slice_range,
};

fn progress_label(progress: noa_grid::TerminalProgress) -> String {
    use noa_grid::TerminalProgress;
    let (marker, value) = match progress {
        TerminalProgress::Normal(value) => ("", Some(value.get())),
        TerminalProgress::Error(None) => return "[!···]".to_string(),
        TerminalProgress::Error(Some(value)) => ("!", Some(value.get())),
        TerminalProgress::Indeterminate => return "[···]".to_string(),
        TerminalProgress::Paused(None) => return "[Ⅱ···]".to_string(),
        TerminalProgress::Paused(Some(value)) => ("Ⅱ", Some(value.get())),
    };
    let value = value.expect("determinate progress always carries a value");
    let filled = (usize::from(value) * 4).div_ceil(100);
    format!(
        "[{marker}{}{} {value}%]",
        "█".repeat(filled),
        "░".repeat(4 - filled)
    )
}

impl App {
    /// REQ-OV-16: the "Search sessions" filter narrows the source set here,
    /// the single seam every downstream consumer (redraw / hit-test / nav /
    /// Cmd+N / title bars / placeholders) reads, so the whole Overview sees
    /// one filtered order. This runs on every redraw — including a pure
    /// hover repaint that changes nothing about the tab/pane set — and with
    /// a live query it reformats and clones every tab's title to filter, so
    /// the result is memoized on `OverviewWindowState.source_tile_ids_cache`.
    ///
    /// The memo key is the *unfiltered* order and each tab's focused pane
    /// (cheap: `WindowId` / `PaneId` pairs, no strings) plus the query string,
    /// compared against what produced the cached result. A hit requires all
    /// three to match exactly, so tab/pane add, remove, reorder, focus changes,
    /// cross-tab pane moves, or query edits invalidate it without relying on
    /// every mutation path to remember a separate signal. An empty query is
    /// the identity (short-circuited to skip both the filter and the cache on
    /// the common path).
    pub(in crate::app) fn overview_source_tab_ids(&self) -> Vec<WindowId> {
        // Overview tiles are tab-unit (U1): one tile per live window, in
        // `window_order`. The overview no longer owns its own window (it
        // renders into the host), so nothing is excluded here.
        let ordered: Vec<WindowId> = self
            .window_order
            .iter()
            .copied()
            .filter(|id| self.windows.contains_key(id))
            .collect();
        let query = self
            .overview_window
            .as_ref()
            .map_or("", |overview| overview.search_query.as_str());
        if query.is_empty() {
            return ordered;
        }
        let focused_panes: Vec<_> = ordered
            .iter()
            .filter_map(|id| self.windows.get(id).map(|state| (*id, state.split_focus())))
            .collect();
        if let Some(overview) = self.overview_window.as_ref() {
            let cache = overview.source_tile_ids_cache.borrow();
            if let Some(cached) = cache.as_ref()
                && let Some(hit) = overview_source_tile_ids_cache_hit(
                    &cached.unfiltered,
                    &cached.focused_panes,
                    &cached.query,
                    &cached.result,
                    &ordered,
                    &focused_panes,
                    query,
                )
            {
                return hit.to_vec();
            }
        }
        // REQ-OV-16: the filter narrows by TAB title (each tile is a tab), so
        // typing a query keeps the tabs whose title matches.
        let titles: Vec<(WindowId, String)> = ordered
            .iter()
            .map(|id| {
                let title = self.overview_tab_label(*id).unwrap_or_default();
                (*id, title)
            })
            .collect();
        let result = overview_tab_filter(query, &titles);
        if let Some(overview) = self.overview_window.as_ref() {
            *overview.source_tile_ids_cache.borrow_mut() = Some(OverviewSourceTileIdsCache {
                unfiltered: ordered,
                focused_panes,
                query: query.to_string(),
                result: result.clone(),
            });
        }
        result
    }

    /// The pane under `point` within `window_id`'s tab tile (Overview U1), or
    /// `None` when the point is over a divider gap / outside the tile. Resolves
    /// the tab's tile rect from `tile_rects` (index-parallel with `slice`),
    /// carves off its title band, lays the tab's `SplitTree` into the content
    /// region at thumbnail scale, and hit-tests the scaled pane sub-rects — the
    /// pure `session_overview::tab_tile_*` seam.
    pub(in crate::app) fn overview_tab_pane_at_point(
        &self,
        window_id: WindowId,
        tile_rects: &[PaneRectApp],
        slice: &[WindowId],
        point: split_tree::Point,
    ) -> Option<PaneId> {
        let index = slice.iter().position(|id| *id == window_id)?;
        let tile = *tile_rects.get(index)?;
        let metrics = self.overview_metrics()?;
        let state = self.windows.get(&window_id)?;
        let content = crate::session_overview::tab_tile_content_rect(tile, metrics.title_bar_h);
        let pane_rects = crate::session_overview::tab_tile_pane_rects(content, &state.split_tree);
        crate::session_overview::tab_tile_pane_at_point(&pane_rects, point)
    }

    pub(in crate::app) fn overview_pane_ids_for_window(&self, window_id: WindowId) -> Vec<PaneId> {
        let Some(state) = self.windows.get(&window_id) else {
            return Vec::new();
        };
        split_tree::compute_layout(&state.split_tree, PaneRectApp::new(0, 0, 1001, 1001))
            .into_iter()
            .filter_map(|(pane_id, _)| state.contains_pane(pane_id).then_some(pane_id))
            .collect()
    }

    /// A tab tile's title (Overview U1): the window's title, after the
    /// progress label when one is set, and before the process and directory
    /// that the host of a mirrored pane lists. The state mark is not part of it (see
    /// [`Self::overview_tab_mark`]), so the search filter matches the title
    /// alone. `None` for a window that no longer exists.
    pub(in crate::app) fn overview_tab_label(&self, window_id: WindowId) -> Option<String> {
        let state = self.windows.get(&window_id)?;
        let id = Self::session_card_id(window_id, state.split_focus());
        let progress = self
            .session_store
            .get(&id)
            .and_then(|card| card.progress)
            .map(progress_label);
        let listed = state.surfaces.get(&state.split_focus());
        let title = match listed.and_then(Surface::host_panel) {
            Some(panel) => panel.beside(&state.title),
            None => state.title.clone(),
        };
        Some(progress.map_or(title.clone(), |progress| format!("{progress} {title}")))
    }

    /// The strongest state across a tab's panes, its floats included as the
    /// tab title's wait mark includes them (Overview U1): attention outranks
    /// an unread bell outranks a busy program; `None` when every pane is
    /// idle. The first pane that waits on the person supplies the state
    /// word. The thumbnail's shape still comes from the split tree alone.
    pub(in crate::app) fn overview_tab_status(
        &self,
        window_id: WindowId,
    ) -> Option<(TileStatus, Option<&'static str>)> {
        let state = self.windows.get(&window_id)?;
        let panes = tab_status_panes(
            self.overview_pane_ids_for_window(window_id),
            state.surfaces.keys().copied(),
        );
        strongest_tile_status(
            panes
                .into_iter()
                .map(|pane_id| self.overview_tile_status(OverviewTileId::new(window_id, pane_id))),
        )
    }

    /// The title-band mark for a tab tile: its state's glyph, word and tone,
    /// the tone held at text contrast against the band it is drawn on.
    pub(in crate::app) fn overview_tab_mark(&self, window_id: WindowId) -> Option<TitleMark> {
        let (status, word) = self.overview_tab_status(window_id)?;
        let palette = crate::chrome::palette();
        let tone = match status {
            TileStatus::Attention => palette.dot_red,
            TileStatus::Bell => palette.dot_yellow,
            TileStatus::Busy => palette.dot_blue,
        };
        Some(TitleMark {
            status,
            word,
            color: crate::chrome::readable_on(
                tone,
                &[palette.band],
                crate::chrome::TEXT_MIN_CONTRAST,
            ),
        })
    }

    /// The Overview window's search / grid / hint bands (REQ-OV-11/16/17).
    /// The grid is laid out inside `grid_bounds`, so P3's search-field draw
    /// won't reflow the tiles, and the hint bar draws into `hint_band`.
    /// The chrome design metrics resolved for the host window's scale factor
    /// (DPR) — the overlay lays out in physical pixels, so every band/pill
    /// dimension must scale with the fonts or a Retina band clips its text.
    pub(in crate::app) fn overview_metrics(&self) -> Option<OverviewMetrics> {
        let host = self.overview_host()?;
        let state = self.windows.get(&host)?;
        Some(OverviewMetrics::new(state.window.scale_factor() as f32))
    }

    pub(in crate::app) fn overview_chrome(&self) -> Option<OverviewChrome> {
        let host = self.overview_host()?;
        let state = self.windows.get(&host)?;
        let metrics = OverviewMetrics::new(state.window.scale_factor() as f32);
        // The Overview is a full-window overlay (no sidebar inset), but its top
        // chrome must still clear the transparent titlebar / native tab bar, or
        // the search band renders under it. Reuse the same titlebar + content
        // margin insets as the normal pane path (`window_pane_bounds`).
        let bounds = content_inset_bounds(
            pane_bounds_for_size(state.window.inner_size()),
            self.window_titlebar_inset_px(host),
            self.window_content_margin_px(host),
        );
        Some(overview_chrome_bands(bounds, metrics))
    }

    pub(in crate::app) fn overview_layout(
        &self,
        source_tab_ids: &[WindowId],
    ) -> Option<OverviewLayout> {
        let metrics = self.overview_metrics()?;
        let chrome = self.overview_chrome()?;
        Some(compute_overview_grid(
            source_tab_ids.len(),
            chrome.grid_bounds,
            OVERVIEW_GRID_CAP,
            metrics.tile_gutter,
            metrics.outer_margin,
        ))
    }

    /// The single paging seam (v3, REQ-OV-18/19/20): the current page's tile
    /// slice, the (clamped) page index and total page count, and the
    /// (clamped) page-local selection. Every interactive/render consumer that
    /// used to walk the full `overview_source_tile_ids()` order now reads
    /// this instead, so a page holds *only* live tiles (no placeholder rows —
    /// v3 supersedes the v1/v2 overflow-placeholder degradation, see
    /// `docs/specs/tab-overview.md` §v3).
    ///
    /// `overview_source_tile_ids()` stays the memoized, page-independent
    /// source order (its cache key has no page in it, by design — a page
    /// flip must not invalidate that memo). The stored `page`/`selected` are
    /// clamped here against the *current* filtered length rather than
    /// written back — clamping is idempotent and cheap (no `&mut self`
    /// needed), and every mutating call site that changes `page` already
    /// calls `clamp_overview_page` itself before storing.
    pub(in crate::app) fn overview_page_view(&self) -> OverviewPageView {
        let source_tab_ids = self.overview_source_tab_ids();
        let len = source_tab_ids.len();
        let page_count = overview_page_count(len, OVERVIEW_GRID_CAP);
        let raw_page = self
            .overview_window
            .as_ref()
            .map_or(0, |overview| overview.page);
        let page = clamp_overview_page(raw_page, len, OVERVIEW_GRID_CAP);
        let range = overview_page_slice_range(len, OVERVIEW_GRID_CAP, page);
        let slice = source_tab_ids[range].to_vec();
        let raw_selected = self
            .overview_window
            .as_ref()
            .map_or(0, |overview| overview.selected);
        let selected_in_page = raw_selected.min(slice.len().saturating_sub(1));
        OverviewPageView {
            slice,
            page,
            page_count,
            selected_in_page,
        }
    }
}

/// Return value of [`App::overview_page_view`] — see its doc comment.
pub(in crate::app) struct OverviewPageView {
    /// The current page's tab tiles, in row-major source order — always ≤
    /// `OVERVIEW_GRID_CAP` and always live (no placeholders).
    pub(in crate::app) slice: Vec<WindowId>,
    /// The clamped 0-indexed current page.
    pub(in crate::app) page: usize,
    /// Total pages (`ceil(filtered_len / OVERVIEW_GRID_CAP)`, minimum 1).
    pub(in crate::app) page_count: usize,
    /// The clamped selection, indexing into `slice` (page-local).
    pub(in crate::app) selected_in_page: usize,
}

/// Hit/miss rule for `App::overview_source_tile_ids`'s memo: the cached
/// filtered `result` is reusable only if the unfiltered order, focused pane
/// fingerprint, and query that produced it all match the current call exactly.
/// Generic over both key element types so the rule is unit-testable without
/// constructing live `winit::window::WindowId`s.
fn overview_source_tile_ids_cache_hit<'a, T: PartialEq, F: PartialEq>(
    cached_unfiltered: &[T],
    cached_focused_panes: &[F],
    cached_query: &str,
    cached_result: &'a [T],
    ordered: &[T],
    focused_panes: &[F],
    query: &str,
) -> Option<&'a [T]> {
    (cached_unfiltered == ordered && cached_focused_panes == focused_panes && cached_query == query)
        .then_some(cached_result)
}

/// The panes a tab's state is gathered from: its split panes in layout
/// order, then every other pane it holds (its floats) by id.
pub(in crate::app) fn tab_status_panes(
    split: Vec<PaneId>,
    all: impl IntoIterator<Item = PaneId>,
) -> Vec<PaneId> {
    let mut rest: Vec<PaneId> = all
        .into_iter()
        .filter(|pane| !split.contains(pane))
        .collect();
    rest.sort_unstable_by_key(|pane| pane.get());
    split.into_iter().chain(rest).collect()
}

/// The strongest of `statuses`; between equals, the first with a word.
pub(in crate::app) fn strongest_tile_status(
    statuses: impl IntoIterator<Item = Option<(TileStatus, Option<&'static str>)>>,
) -> Option<(TileStatus, Option<&'static str>)> {
    let mut best: Option<(TileStatus, Option<&'static str>)> = None;
    for status in statuses.into_iter().flatten() {
        let stronger = best.is_none_or(|(current, word)| {
            status.0 > current || (status.0 == current && word.is_none() && status.1.is_some())
        });
        if stronger {
            best = Some(status);
        }
    }
    best
}

#[cfg(test)]
mod tests {
    // R-6: a float that waits on the person marks its tab's tile, as it
    // marks the tab title, though the thumbnail shows the splits only.
    #[test]
    fn a_waiting_float_marks_its_tabs_tile() {
        use super::{PaneId, TileStatus};
        let split = PaneId::new(1);
        let float = PaneId::new(7);
        let panes = super::tab_status_panes(vec![split], [float, split]);
        assert_eq!(panes, vec![split, float]);
        let status = |pane: PaneId| {
            (pane == float).then_some((TileStatus::Attention, Some("approval needed")))
        };
        assert_eq!(
            super::strongest_tile_status(panes.into_iter().map(status)),
            Some((TileStatus::Attention, Some("approval needed")))
        );
    }

    use super::{overview_source_tile_ids_cache_hit, progress_label};

    #[test]
    fn progress_label_is_compact_and_state_redundant() {
        let value = |value| noa_grid::ProgressValue::new(value).unwrap();
        assert_eq!(
            progress_label(noa_grid::TerminalProgress::Normal(value(50))),
            "[██░░ 50%]"
        );
        assert_eq!(
            progress_label(noa_grid::TerminalProgress::Paused(Some(value(25)))),
            "[Ⅱ█░░░ 25%]"
        );
        assert_eq!(
            progress_label(noa_grid::TerminalProgress::Error(Some(value(75)))),
            "[!███░ 75%]"
        );
        assert_eq!(
            progress_label(noa_grid::TerminalProgress::Error(None)),
            "[!···]"
        );
        assert_eq!(
            progress_label(noa_grid::TerminalProgress::Paused(None)),
            "[Ⅱ···]"
        );
        assert_eq!(
            progress_label(noa_grid::TerminalProgress::Indeterminate),
            "[···]"
        );
    }

    #[test]
    fn cache_hits_when_order_and_query_are_unchanged() {
        let unfiltered = [1, 2, 3];
        let focused = [(1, 11), (2, 21), (3, 31)];
        let result = [1, 3];
        let hit = overview_source_tile_ids_cache_hit(
            &unfiltered,
            &focused,
            "a",
            &result,
            &unfiltered,
            &focused,
            "a",
        );
        assert_eq!(hit, Some(result.as_slice()));
    }

    #[test]
    fn cache_misses_when_query_changes() {
        let unfiltered = [1, 2, 3];
        let focused = [(1, 11), (2, 21), (3, 31)];
        let result = [1, 3];
        let hit = overview_source_tile_ids_cache_hit(
            &unfiltered,
            &focused,
            "a",
            &result,
            &unfiltered,
            &focused,
            "ab",
        );
        assert_eq!(hit, None);
    }

    #[test]
    fn cache_misses_when_a_tabs_focused_pane_changes() {
        let unfiltered = [1, 2, 3];
        let cached_focused = [(1, 11), (2, 21), (3, 31)];
        let current_focused = [(1, 11), (2, 22), (3, 31)];
        let result = [1, 3];
        let hit = overview_source_tile_ids_cache_hit(
            &unfiltered,
            &cached_focused,
            "50%",
            &result,
            &unfiltered,
            &current_focused,
            "50%",
        );
        assert_eq!(hit, None);
    }

    #[test]
    fn cache_misses_when_a_tile_is_added_or_removed() {
        let unfiltered = [1, 2, 3];
        let focused = [(1, 11), (2, 21), (3, 31)];
        let result = [1, 3];
        let grown = [1, 2, 3, 4];
        let grown_focused = [(1, 11), (2, 21), (3, 31), (4, 41)];
        assert_eq!(
            overview_source_tile_ids_cache_hit(
                &unfiltered,
                &focused,
                "a",
                &result,
                &grown,
                &grown_focused,
                "a"
            ),
            None
        );
        let shrunk = [1, 2];
        let shrunk_focused = [(1, 11), (2, 21)];
        assert_eq!(
            overview_source_tile_ids_cache_hit(
                &unfiltered,
                &focused,
                "a",
                &result,
                &shrunk,
                &shrunk_focused,
                "a"
            ),
            None
        );
    }

    #[test]
    fn cache_misses_when_tiles_reorder_with_the_same_members() {
        let unfiltered = [1, 2, 3];
        let focused = [(1, 11), (2, 21), (3, 31)];
        let result = [1, 3];
        let reordered = [3, 2, 1];
        let reordered_focused = [(3, 31), (2, 21), (1, 11)];
        let hit = overview_source_tile_ids_cache_hit(
            &unfiltered,
            &focused,
            "a",
            &result,
            &reordered,
            &reordered_focused,
            "a",
        );
        assert_eq!(hit, None);
    }

    // C1 (v3 paging): page is not part of the memo key, so a page flip cannot
    // invalidate the cache while order, focused panes, and query are stable.
    #[test]
    fn cache_hit_is_unaffected_by_page_flips_because_page_is_not_part_of_the_key() {
        let unfiltered: Vec<u32> = (0..25).collect();
        let focused: Vec<_> = unfiltered.iter().map(|id| (*id, id + 100)).collect();
        let result = unfiltered.clone();
        for _ in 0..3 {
            let hit = overview_source_tile_ids_cache_hit(
                &unfiltered,
                &focused,
                "",
                &result,
                &unfiltered,
                &focused,
                "",
            );
            assert_eq!(hit, Some(result.as_slice()));
        }
    }
}
