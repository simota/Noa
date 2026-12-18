//! `tab-bar-position = sidebar`: the sidebar lists the window's tabs, one row
//! each, in place of the session cards and of the in-window tab bar
//! (`linux_tabs`), whose labels, order and press behaviour it keeps. A tab
//! with several panes can be expanded to list its panes under it.

use super::model::{px_to_cell, waiting_cue_run, window_run};
use super::*;
use crate::app::linux_tabs::BarTab;
use crate::sidebar::{TabListEntry, TabRowColumns, TabRowHit};

/// The rows a window's sidebar lists: its tabs in tab order, each with its
/// split panes in tree order, and the rows they make.
pub(in crate::app) struct TabList {
    pub(in crate::app) tabs: Vec<WindowId>,
    pub(in crate::app) panes: Vec<Vec<PaneId>>,
    pub(in crate::app) entries: Vec<TabListEntry>,
}

impl TabList {
    fn tab_span(&self, tab: WindowId) -> Option<(usize, usize)> {
        let index = self.tabs.iter().position(|id| *id == tab)?;
        crate::sidebar::tab_entry_span(&self.entries, index)
    }
}

/// One pane row as the list shows it.
struct PaneRow {
    label: String,
    waiting: bool,
    focused: bool,
}

/// How a logical window holds its tabs. Fixed when the window opens: an
/// NSWindow that joined a native tab group keeps AppKit's tab bar for good
/// (it cannot be hidden on macOS 26), so the two are never converted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) enum TabHosting {
    /// macOS: every tab is its own NSWindow in a native tab group.
    Native,
    /// The tabs share one OS window and its surface (`linux_tabs`); that
    /// window never joins a native tab group.
    Shared,
}

/// How a window opened under `position` holds its tabs: natively on macOS
/// while the tabs sit at the top, shared everywhere else.
fn tab_hosting(macos: bool, position: noa_config::TabBarPosition) -> TabHosting {
    if macos && position == noa_config::TabBarPosition::Top {
        TabHosting::Native
    } else {
        TabHosting::Shared
    }
}

/// Whether a window whose tabs `hosting` holds lists them in the sidebar
/// rather than in a bar across its top. Off macOS that follows `position`,
/// including after a reload. On macOS it follows the position the window
/// opened with, which its hosting records: a reload leaves open windows as
/// they are and applies to windows opened afterwards.
fn lists_tabs(macos: bool, hosting: TabHosting, position: noa_config::TabBarPosition) -> bool {
    match hosting {
        TabHosting::Native => false,
        TabHosting::Shared if macos => true,
        TabHosting::Shared => position == noa_config::TabBarPosition::Sidebar,
    }
}

/// Whether a reload that moves `tab-bar-position` moves the tabs of the
/// windows already open. Not on macOS, where that would convert native tab
/// groups to shared windows or back.
fn reload_moves_open_tabs(macos: bool) -> bool {
    !macos
}

impl App {
    /// How `group`'s tabs are held.
    pub(in crate::app) fn group_tab_hosting(&self, group: WindowGroupId) -> TabHosting {
        if !cfg!(target_os = "macos") || self.shared_tab_groups.contains(&group) {
            TabHosting::Shared
        } else {
            TabHosting::Native
        }
    }

    /// How the group `window_id` belongs to holds its tabs.
    pub(in crate::app) fn window_tab_hosting(&self, window_id: WindowId) -> Option<TabHosting> {
        let group = self.windows.get(&window_id)?.group;
        Some(self.group_tab_hosting(group))
    }

    /// Record how the fresh `group` holds its tabs, from `tab-bar-position`
    /// as it stands now.
    pub(in crate::app) fn settle_tab_hosting(&mut self, group: WindowGroupId) {
        let hosting = tab_hosting(cfg!(target_os = "macos"), self.config.tab_bar_position);
        self.inherit_tab_hosting(group, hosting);
    }

    /// Give `group` the tab `hosting` of the group a tab left it from.
    pub(in crate::app) fn inherit_tab_hosting(
        &mut self,
        group: WindowGroupId,
        hosting: TabHosting,
    ) {
        if hosting == TabHosting::Shared {
            self.shared_tab_groups.insert(group);
        }
    }

    /// Whether a window opened now lists its tabs in the sidebar.
    pub(in crate::app) fn new_windows_list_tabs(&self) -> bool {
        let macos = cfg!(target_os = "macos");
        let position = self.config.tab_bar_position;
        lists_tabs(macos, tab_hosting(macos, position), position)
    }

    /// Whether `window_id` lists its tabs in the sidebar rather than in a bar
    /// across its top, whether or not the sidebar is shown.
    pub(in crate::app) fn sidebar_lists_tabs(&self, window_id: WindowId) -> bool {
        self.window_tab_hosting(window_id).is_some_and(|hosting| {
            lists_tabs(
                cfg!(target_os = "macos"),
                hosting,
                self.config.tab_bar_position,
            )
        })
    }

    /// Whether `window_id` shows its tabs in the sidebar right now. While the
    /// sidebar is hidden the top tab bar stands in, so the tabs never vanish.
    pub(in crate::app) fn tabs_in_sidebar(&self, window_id: WindowId) -> bool {
        self.sidebar_lists_tabs(window_id)
            && self.window_sidebar_visible(window_id)
            && self.window_sidebar_eligible(window_id)
    }

    /// Whether a fresh logical window opens with its sidebar shown.
    pub(in crate::app) fn sidebar_starts_visible(&self) -> bool {
        self.config.sidebar_enabled || self.new_windows_list_tabs()
    }

    /// The reload just applied moved `tab-bar-position` from where new
    /// windows listed their tabs before (`listed_before`): whether the
    /// windows already open follow it, which the caller then relayouts.
    pub(in crate::app) fn tab_bar_moved(&mut self, listed_before: bool) -> bool {
        if self.new_windows_list_tabs() == listed_before
            || !reload_moves_open_tabs(cfg!(target_os = "macos"))
        {
            return false;
        }
        self.apply_tab_bar_position();
        true
    }

    /// Move every window's tabs to where a reloaded `tab-bar-position` puts
    /// them, with the sidebar shown or hidden as a new window would have it.
    fn apply_tab_bar_position(&mut self) {
        self.cancel_sidebar_rename();
        self.sidebar_visible_groups = if self.sidebar_starts_visible() {
            self.windows.values().map(|state| state.group).collect()
        } else {
            HashSet::new()
        };
        for state in self.windows.values_mut() {
            state.sidebar_scroll = 0;
            state.sidebar_menu = None;
            state.sidebar_card_hover = None;
            state.sidebar_drag = None;
        }
        self.refresh_sidebar_visible_gate();
    }

    /// The rows `window_id`'s sidebar lists while it lists tabs.
    pub(in crate::app) fn tab_list(&self, window_id: WindowId) -> TabList {
        let tabs = self.tab_siblings(window_id);
        let panes: Vec<Vec<PaneId>> = tabs
            .iter()
            .map(|tab| self.overview_pane_ids_for_window(*tab))
            .collect();
        let counts: Vec<usize> = panes.iter().map(Vec::len).collect();
        let expanded: Vec<bool> = tabs
            .iter()
            .map(|tab| self.sidebar_expanded_tabs.contains(tab))
            .collect();
        let entries = crate::sidebar::tab_list_entries(&counts, &expanded);
        TabList {
            tabs,
            panes,
            entries,
        }
    }

    /// Show or hide `tab`'s pane rows under it in its window's sidebar,
    /// keeping each sibling's scroll within the list's new length.
    pub(in crate::app) fn toggle_tab_panes(&mut self, tab: WindowId) {
        if !self.sidebar_expanded_tabs.remove(&tab) {
            self.sidebar_expanded_tabs.insert(tab);
        }
        let list = self.tab_list(tab);
        for id in list.tabs.iter().copied() {
            if !self.tabs_in_sidebar(id) {
                continue;
            }
            let bounds = self.sidebar_layout_bounds(id, self.window_sidebar_inset_px(id));
            let metrics = self.sidebar_metrics(id);
            if let Some(state) = self.windows.get_mut(&id) {
                state.sidebar_scroll =
                    metrics.scroll_within_rows(bounds, list.entries.len(), state.sidebar_scroll);
            }
        }
        self.mark_sidebar_ax_dirty();
        if let Some(state) = self.windows.get(&tab) {
            state.window.request_redraw();
        }
    }

    fn pane_row(&self, tab: WindowId, pane: PaneId) -> PaneRow {
        let card = self.session_store.get(&Self::session_card_id(tab, pane));
        let label = card
            .map(crate::sidebar::pane_row_name)
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "Noa".to_string());
        PaneRow {
            label,
            waiting: card.is_some_and(|card| card.agent_needs_attention()),
            focused: self
                .windows
                .get(&tab)
                .is_some_and(|state| state.split_focus() == pane),
        }
    }

    /// How many rows `window_id`'s sidebar scrolls over.
    pub(in crate::app) fn sidebar_row_count(&self, window_id: WindowId) -> usize {
        if self.tabs_in_sidebar(window_id) {
            self.tab_list(window_id).entries.len()
        } else {
            self.sidebar_card_ids(window_id).len()
        }
    }

    /// Scroll `tab`'s own row into view in the sidebar it paints. For a tab
    /// that came to the front and for a list whose shape changed; any other
    /// relayout leaves the list where the wheel put it.
    pub(in crate::app) fn reveal_tab_row(&mut self, tab: WindowId) {
        if !self.tabs_in_sidebar(tab) {
            return;
        }
        let list = self.tab_list(tab);
        let Some((index, _)) = list.tab_span(tab) else {
            return;
        };
        let bounds = self.sidebar_layout_bounds(tab, self.window_sidebar_inset_px(tab));
        let metrics = self.sidebar_metrics(tab);
        if let Some(state) = self.windows.get_mut(&tab) {
            state.sidebar_scroll =
                metrics.scroll_to_show(bounds, list.entries.len(), index, state.sidebar_scroll);
        }
    }

    /// [`Self::reveal_tab_row`] in every window.
    pub(in crate::app) fn reveal_tab_rows(&mut self) {
        for tab in self.window_order.clone() {
            self.reveal_tab_row(tab);
        }
    }

    /// `tab` is about to leave its window: keep the other rows its sidebar
    /// shows on screen.
    pub(in crate::app) fn drop_tab_row(&mut self, tab: WindowId) {
        let list = self.tab_list(tab);
        let Some((index, rows)) = list.tab_span(tab) else {
            return;
        };
        for id in list.tabs.iter().copied().filter(|id| *id != tab) {
            if !self.tabs_in_sidebar(id) {
                continue;
            }
            let bounds = self.sidebar_layout_bounds(id, self.window_sidebar_inset_px(id));
            let metrics = self.sidebar_metrics(id);
            if let Some(state) = self.windows.get_mut(&id) {
                state.sidebar_scroll = metrics.scroll_without_rows(
                    bounds,
                    list.entries.len(),
                    index,
                    rows,
                    state.sidebar_scroll,
                );
            }
        }
    }

    pub(in crate::app) fn tab_row_hit(
        &self,
        window_id: WindowId,
        point: split_tree::Point,
    ) -> Option<TabRowHit> {
        let state = self.windows.get(&window_id)?;
        let bounds = self.sidebar_layout_bounds(window_id, self.window_sidebar_inset_px(window_id));
        self.sidebar_metrics(window_id).tab_row_hit(
            bounds,
            &self.tab_list(window_id).entries,
            state.sidebar_scroll,
            point,
        )
    }

    /// A left press inside the band while it lists tabs.
    pub(in crate::app) fn press_tab_row(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        point: split_tree::Point,
    ) {
        let tab_at = |app: &Self, index: usize| app.tab_siblings(window_id).get(index).copied();
        match self.tab_row_hit(window_id, point) {
            Some(TabRowHit::Select(index)) => {
                if let Some(tab) = tab_at(self, index) {
                    self.focus_tab(tab);
                }
            }
            Some(TabRowHit::Close(index)) => {
                if let Some(tab) = tab_at(self, index) {
                    self.request_close_tab(event_loop, tab);
                }
            }
            Some(TabRowHit::ToggleExpanded(index)) => {
                if let Some(tab) = tab_at(self, index) {
                    self.toggle_tab_panes(tab);
                }
            }
            Some(TabRowHit::SelectPane { tab, pane }) => {
                let list = self.tab_list(window_id);
                if let (Some(&tab), Some(&pane)) = (
                    list.tabs.get(tab),
                    list.panes.get(tab).and_then(|panes| panes.get(pane)),
                ) {
                    self.focus_session_card(Self::session_card_id(tab, pane));
                }
            }
            Some(TabRowHit::NewTab) => self.open_tab_from_sidebar(event_loop),
            None => {}
        }
    }

    /// The tab rows `window_id`'s sidebar shows, as the accessibility tree
    /// reads them, with a hash of what they were built from. Pressing a row
    /// goes to that tab's focused pane.
    #[cfg(target_os = "macos")]
    pub(super) fn tab_rows_ax(
        &self,
        window_id: WindowId,
        inset: u32,
    ) -> (u64, crate::macos_sidebar_ax::AxSidebar) {
        use std::hash::{Hash, Hasher};
        let height = self
            .windows
            .get(&window_id)
            .map_or(1, |state| state.window.inner_size().height.max(1));
        let scroll = self
            .windows
            .get(&window_id)
            .map_or(0, |state| state.sidebar_scroll);
        let list = self.tab_list(window_id);
        let tabs = self.bar_tabs(&list.tabs);
        let entries: Vec<(SessionCardId, String, bool)> = list
            .entries
            .iter()
            .map(|entry| match *entry {
                TabListEntry::Tab { tab, .. } => {
                    let id = list.tabs[tab];
                    (
                        Self::session_card_id(id, self.windows[&id].focused_pane),
                        tabs[tab].title.clone(),
                        id == window_id,
                    )
                }
                TabListEntry::Pane { tab, pane } => {
                    let id = list.tabs[tab];
                    let pane = list.panes[tab][pane];
                    let row = self.pane_row(id, pane);
                    (
                        Self::session_card_id(id, pane),
                        row.label,
                        id == window_id && row.focused,
                    )
                }
            })
            .collect();
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (inset, scroll, height, window_id).hash(&mut hasher);
        for (entry, (card, label, selected)) in list.entries.iter().zip(&entries) {
            let tab_row = matches!(entry, TabListEntry::Tab { .. });
            (
                card.window_id.0,
                card.pane_id.get(),
                tab_row,
                label,
                selected,
            )
                .hash(&mut hasher);
        }
        let bounds = self.sidebar_layout_bounds(window_id, inset);
        let metrics = self.sidebar_metrics(window_id);
        let rows = metrics
            .tab_rows(bounds, entries.len(), scroll)
            .into_iter()
            .filter(|row| row.bounds.h > 0)
            .map(|row| {
                let (id, label, selected) = entries[row.index].clone();
                crate::macos_sidebar_ax::AxCard {
                    id,
                    tab_row: matches!(list.entries[row.index], TabListEntry::Tab { .. }),
                    label,
                    selected,
                    rect: row.bounds,
                }
            })
            .collect();
        let sidebar = crate::macos_sidebar_ax::AxSidebar {
            band: Some(PaneRectApp::new(0, 0, inset, height)),
            new_button: Some(metrics.new_button_rect(metrics.bands(bounds).toolbar)),
            cards: rows,
        };
        (hasher.finish(), sidebar)
    }

    pub(super) fn tab_rows_draw_model(&self, window_id: WindowId) -> Option<SidebarDrawModel> {
        let inset = self.window_sidebar_inset_px(window_id);
        if inset == 0 {
            return None;
        }
        let gpu = self.gpu.as_ref()?;
        let state = self.windows.get(&window_id)?;
        let font = gpu
            .sidebar_fonts
            .get(crate::app::helpers::sidebar_font_pixel_size(
                self.config.sidebar_font_size,
                state.window.scale_factor(),
            ))
            .metrics();
        let scale = state.window.scale_factor() as f32 * self.sidebar_font_zoom();
        let metrics = self.sidebar_metrics(window_id);
        let height = state.window.inner_size().height.max(1);
        let grid =
            grid_size_for_pane_rect(PaneRectApp::new(0, 0, inset, height), font, self.padding);
        let bounds = self.sidebar_layout_bounds(window_id, inset);
        let list = self.tab_list(window_id);
        let tabs = self.bar_tabs(&list.tabs);
        let panel_bg = active_theme(&gpu.theme, &gpu.preview_theme).default_bg;
        let ink = SidebarInk::on(panel_bg);

        let waiting: Vec<bool> = list
            .entries
            .iter()
            .map(|entry| match *entry {
                TabListEntry::Tab { tab, .. } => tabs[tab].waiting,
                TabListEntry::Pane { .. } => false,
            })
            .collect();
        let hidden = metrics.waiting_tab_rows_out_of_view(bounds, &waiting, state.sidebar_scroll);
        let toolbar = metrics.bands(bounds).toolbar;
        let new_button = metrics.new_button_rect(toolbar);
        let cell = CellPlacement::new(font, self.padding, grid);
        let runs = waiting_cue_run(
            &|x, y| cell.at(x, y),
            toolbar,
            new_button,
            font.cell_h,
            scale,
            hidden,
            ink.red,
        )
        .into_iter()
        .collect();

        let texture = TabRowTexture::new(metrics.card_h, font, self.padding);
        let row_grid = grid_size_for_pane_rect(
            PaneRectApp::new(0, 0, inset, texture.height),
            font,
            self.padding,
        );
        let row_cell = CellPlacement::new(font, self.padding, row_grid);
        let to_cell = |x| row_cell.at(x, texture.text_y);
        let cards = metrics
            .tab_rows(bounds, list.entries.len(), state.sidebar_scroll)
            .into_iter()
            .map(|row| {
                let entry = list.entries[row.index];
                let (front, runs) = match entry {
                    TabListEntry::Tab {
                        tab,
                        panes,
                        expanded,
                    } => {
                        let front = list.tabs[tab] == window_id;
                        let disclosure = entry.discloses().then_some((panes, expanded));
                        let columns = metrics.tab_row_columns(inset, disclosure.is_some());
                        let runs = tab_row_runs(
                            &tabs[tab],
                            front,
                            disclosure,
                            columns,
                            &to_cell,
                            font.cell_w,
                            &ink,
                        );
                        (front, runs)
                    }
                    TabListEntry::Pane { tab, pane } => {
                        let id = list.tabs[tab];
                        let pane = self.pane_row(id, list.panes[tab][pane]);
                        let runs = pane_row_runs(
                            &pane,
                            id == window_id,
                            metrics.pane_row_title(inset),
                            &to_cell,
                            &ink,
                        );
                        (false, runs)
                    }
                };
                SidebarCardDraw {
                    rect: row.bounds,
                    grid: row_grid,
                    bg: if front {
                        sidebar_selected_card_bg(panel_bg)
                    } else {
                        sidebar_card_bg(panel_bg)
                    },
                    filled: front,
                    selected: front,
                    attention: false,
                    status_rail: None,
                    progress_bar: None,
                    runs,
                    src_uv: texture.slice(row.cut_top, row.bounds.h),
                }
            })
            .collect();

        Some(SidebarDrawModel {
            inset,
            height,
            scale,
            card_h: texture.height,
            card_w: inset,
            grid,
            runs,
            new_button,
            new_button_hover: state.sidebar_button_hover,
            cards,
            menu: None,
            dragging: None,
            drop_indicator: None,
            background_opacity: self.shown_background_opacity(),
        })
    }
}

/// Where a synthetic sidebar grid's `Renderer` puts window or texture pixels.
struct CellPlacement {
    metrics: noa_font::Metrics,
    padding: GridPadding,
    grid: GridSize,
}

impl CellPlacement {
    fn new(metrics: noa_font::Metrics, padding: GridPadding, grid: GridSize) -> Self {
        Self {
            metrics,
            padding,
            grid,
        }
    }

    fn at(&self, x: u32, y: u32) -> (u16, u16) {
        px_to_cell(
            x,
            y,
            self.padding.left,
            self.padding.top,
            self.metrics.cell_w.max(1.0),
            self.metrics.cell_h.max(1.0),
            self.grid,
        )
    }
}

/// The scratch texture a tab row is rasterized into. A row is shorter than
/// two cells, so no cell row lies on its middle; the text goes on the
/// texture's second cell row and the row samples the slice centered on it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct TabRowTexture {
    height: u32,
    text_y: u32,
    slice_top: u32,
}

impl TabRowTexture {
    fn new(row_h: u32, font: noa_font::Metrics, padding: GridPadding) -> Self {
        let text_top = padding.top + font.cell_h;
        let slice_top = (text_top + font.cell_h / 2.0 - row_h as f32 / 2.0)
            .round()
            .max(0.0) as u32;
        let text_bottom = (text_top + font.cell_h + padding.bottom).ceil() as u32;
        Self {
            height: (slice_top + row_h).max(text_bottom),
            text_y: text_top.round() as u32,
            slice_top,
        }
    }

    /// The `[u, v, w, h]` of a row's visible `h` pixels below `cut_top`.
    fn slice(&self, cut_top: u32, h: u32) -> [f32; 4] {
        let height = self.height as f32;
        [
            0.0,
            (self.slice_top + cut_top) as f32 / height,
            1.0,
            h as f32 / height,
        ]
    }
}

/// The mark that expands a collapsed tab of `panes` panes or collapses an
/// expanded one.
fn disclosure_mark(panes: usize, expanded: bool) -> String {
    format!("{panes}{}", if expanded { '▾' } else { '▸' })
}

/// One row's text: the label the top tab bar would show, cut with `…` before
/// the expand mark of a tab with several panes (`disclosure`, its pane count
/// and whether it is expanded) and the close mark. The front tab is bold, a
/// waiting one bold in red.
fn tab_row_runs(
    tab: &BarTab,
    front: bool,
    disclosure: Option<(usize, bool)>,
    columns: TabRowColumns,
    to_cell: &impl Fn(u32) -> (u16, u16),
    cell_w: f32,
    ink: &SidebarInk,
) -> Vec<SidebarTextRun> {
    let TabRowColumns {
        title: (title_x, title_w),
        disclose: (disclose_x, disclose_w),
        close: (close_x, close_w),
    } = columns;
    let title_fg = match (tab.waiting, front) {
        (true, _) => ink.red,
        (false, true) => ink.fg,
        (false, false) => ink.dim,
    };
    let title: String = tab.title.chars().filter(|c| !c.is_control()).collect();
    let on_row = |x: u32, _: u32| to_cell(x);
    let mut runs: Vec<SidebarTextRun> = window_run(
        &on_row,
        SidebarRect::new(title_x, 0, title_w, 1),
        title,
        title_fg,
        front || tab.waiting,
    )
    .into_iter()
    .collect();
    if let Some((panes, expanded)) = disclosure
        && disclose_w > 0
    {
        let mark = disclosure_mark(panes, expanded);
        let mark_w = cell_w * mark.chars().count() as f32;
        let mark_x = disclose_x + (disclose_w as f32 - mark_w).max(0.0) as u32 / 2;
        let (col, row) = to_cell(mark_x);
        runs.push(SidebarTextRun::new(col, row, mark, ink.dim));
    }
    if close_w > 0 {
        let mark_x = close_x + (close_w as f32 - cell_w).max(0.0) as u32 / 2;
        let (col, row) = to_cell(mark_x);
        runs.push(SidebarTextRun::new(col, row, "×".to_string(), ink.dim));
    }
    runs
}

/// A pane row's text, indented under its tab. The pane that has focus in the
/// front tab is bold, a waiting one bold in red.
fn pane_row_runs(
    pane: &PaneRow,
    in_front_tab: bool,
    (title_x, title_w): (u32, u32),
    to_cell: &impl Fn(u32) -> (u16, u16),
    ink: &SidebarInk,
) -> Vec<SidebarTextRun> {
    let current = in_front_tab && pane.focused;
    let fg = match (pane.waiting, current) {
        (true, _) => ink.red,
        (false, true) => ink.fg,
        (false, false) => ink.dim,
    };
    let label: String = pane.label.chars().filter(|c| !c.is_control()).collect();
    window_run(
        &|x: u32, _: u32| to_cell(x),
        SidebarRect::new(title_x, 0, title_w, 1),
        label,
        fg,
        current || pane.waiting,
    )
    .into_iter()
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use noa_config::TabBarPosition;

    #[test]
    fn only_macos_tabs_at_the_top_are_native() {
        assert_eq!(tab_hosting(true, TabBarPosition::Top), TabHosting::Native);
        assert_eq!(
            tab_hosting(true, TabBarPosition::Sidebar),
            TabHosting::Shared
        );
        for position in [TabBarPosition::Top, TabBarPosition::Sidebar] {
            assert_eq!(tab_hosting(false, position), TabHosting::Shared);
        }
    }

    #[test]
    fn a_window_opens_listing_its_tabs_where_the_position_says() {
        for macos in [false, true] {
            for (position, listed) in [
                (TabBarPosition::Top, false),
                (TabBarPosition::Sidebar, true),
            ] {
                let hosting = tab_hosting(macos, position);
                assert_eq!(lists_tabs(macos, hosting, position), listed, "{macos}");
            }
        }
    }

    #[test]
    fn a_group_holds_its_tabs_one_way_from_opening_to_closing() {
        let source = include_str!("../lifecycle.rs");
        let body = |name: &str| {
            let body = &source[source.find(name).expect(name)..];
            &body[..body.find("\n    }\n").expect(name)]
        };
        let spawn = body("fn spawn_tab_with_initial_pane_in_group(");
        let fresh = spawn.find("GroupChoice::Fresh => {").expect("fresh group");
        let settled = spawn
            .find("self.settle_tab_hosting(group)")
            .expect("settle");
        let created = spawn.find("self.create_tab_window(").expect("create");
        assert!(fresh < settled && settled < created);

        let moved = body("fn move_shared_tab_to_new_window(");
        let inherited = moved
            .find("self.inherit_tab_hosting(new_group, sidebar::TabHosting::Shared)")
            .expect("the new group holds its tabs as the old one");
        assert!(inherited < moved.find("self.create_tab_window(").expect("create"));

        let close = body("fn close_tab(");
        assert!(close.contains(
            "self.shared_tab_groups\n            .retain(|group| live_groups.contains(group))"
        ));
    }

    #[test]
    fn a_reload_moves_open_tabs_only_off_macos() {
        use TabBarPosition::{Sidebar, Top};
        assert!(reload_moves_open_tabs(false));
        assert!(!reload_moves_open_tabs(true));
        // Off macOS an open window follows the reloaded position.
        let shared = tab_hosting(false, Top);
        assert!(lists_tabs(false, shared, Sidebar));
        assert!(!lists_tabs(false, shared, Top));
        // On macOS it keeps the position it opened with: a sidebar window
        // keeps its rows, a native one its AppKit tab bar.
        let sidebar_window = tab_hosting(true, Sidebar);
        assert!(lists_tabs(true, sidebar_window, Top));
        let native_window = tab_hosting(true, Top);
        assert!(!lists_tabs(true, native_window, Sidebar));
    }

    fn font(cell_w: f32, cell_h: f32) -> noa_font::Metrics {
        noa_font::Metrics {
            cell_w,
            cell_h,
            ascent: 0.0,
            descent: 0.0,
            line_gap: 0.0,
            underline_position: 0.0,
            underline_thickness: 1.0,
        }
    }

    #[test]
    fn a_row_samples_the_slice_centered_on_its_text() {
        for (row_h, cell_h, pad) in [(30, 15.0, 2.0), (60, 29.0, 4.0), (30, 14.0, 40.0)] {
            let padding = GridPadding::new(pad, pad, pad, pad);
            let font = font(8.0, cell_h);
            let texture = TabRowTexture::new(row_h, font, padding);
            let text_middle = pad + cell_h * 1.5;
            let row_middle = texture.slice_top as f32 + row_h as f32 / 2.0;
            assert!((text_middle - row_middle).abs() <= 0.5, "{texture:?}");
            let [_, v, _, h] = texture.slice(0, row_h);
            assert!(v + h <= 1.0, "{texture:?}");

            let grid =
                grid_size_for_pane_rect(PaneRectApp::new(0, 0, 200, texture.height), font, padding);
            let (_, row) = CellPlacement::new(font, padding, grid).at(0, texture.text_y);
            assert_eq!(row, 1, "{texture:?}");
        }
    }

    #[test]
    fn a_clipped_row_samples_only_its_visible_pixels() {
        let texture = TabRowTexture::new(30, font(8.0, 15.0), GridPadding::ZERO);
        let [_, full_v, _, full_h] = texture.slice(0, 30);
        let [_, v, _, h] = texture.slice(10, 20);
        let px = 1.0 / texture.height as f32;
        assert!((v - (full_v + 10.0 * px)).abs() < 1e-6);
        assert!((h - (full_h - 10.0 * px)).abs() < 1e-6);
    }

    #[test]
    fn a_row_shows_the_title_before_the_close_mark() {
        let ink = SidebarInk::on(Rgb::new(0, 0, 0));
        let runs = |title: &str, waiting, front| {
            let tab = BarTab {
                title: title.to_string(),
                waiting,
            };
            let to_cell = |x: u32| ((x / 10) as u16, 1);
            let columns = TabRowColumns {
                title: (10, 150),
                disclose: (160, 0),
                close: (160, 40),
            };
            tab_row_runs(&tab, front, None, columns, &to_cell, 10.0, &ink)
        };
        let resting = runs("a long title that\x1b cannot fit", false, false);
        assert_eq!(resting[0].text, "a long title t\u{2026}");
        assert_eq!((resting[0].fg, resting[0].bold), (ink.dim, false));
        assert_eq!((resting[1].text.as_str(), resting[1].col), ("×", 17));

        let front = &runs("zsh", false, true)[0];
        assert_eq!((front.fg, front.bold), (ink.fg, true));
        let waiting = &runs("! claude", true, false)[0];
        assert_eq!((waiting.fg, waiting.bold), (ink.red, true));
    }

    #[test]
    fn a_tab_with_several_panes_shows_its_count_and_whether_it_is_open() {
        let ink = SidebarInk::on(Rgb::new(0, 0, 0));
        let tab = BarTab {
            title: "a long title that cannot fit".to_string(),
            waiting: false,
        };
        let columns = TabRowColumns {
            title: (10, 120),
            disclose: (130, 30),
            close: (160, 40),
        };
        let to_cell = |x: u32| ((x / 10) as u16, 1);
        let runs = |disclosure| tab_row_runs(&tab, true, disclosure, columns, &to_cell, 10.0, &ink);
        let collapsed = runs(Some((3, false)));
        assert_eq!(collapsed[0].text, "a long titl\u{2026}");
        assert_eq!((collapsed[1].text.as_str(), collapsed[1].col), ("3▸", 13));
        assert_eq!(collapsed[1].fg, ink.dim);
        assert_eq!(collapsed[2].text, "×");
        assert_eq!(runs(Some((12, true)))[1].text, "12▾");
        assert_eq!(runs(None).len(), 2);
    }

    #[test]
    fn a_pane_row_marks_the_focused_pane_of_the_front_tab() {
        let ink = SidebarInk::on(Rgb::new(0, 0, 0));
        let to_cell = |x: u32| ((x / 10) as u16, 1);
        let runs = |label: &str, waiting, focused, in_front_tab| {
            let pane = PaneRow {
                label: label.to_string(),
                waiting,
                focused,
            };
            pane_row_runs(&pane, in_front_tab, (30, 60), &to_cell, &ink)
        };
        let current = &runs("vim", false, true, true)[0];
        assert_eq!((current.col, current.text.as_str()), (3, "vim"));
        assert_eq!((current.fg, current.bold), (ink.fg, true));
        let behind = &runs("vim", false, true, false)[0];
        assert_eq!((behind.fg, behind.bold), (ink.dim, false));
        let waiting = &runs("claude", true, false, false)[0];
        assert_eq!((waiting.fg, waiting.bold), (ink.red, true));
        assert_eq!(
            runs("a pane named too long", false, false, true)[0].text,
            "a pan\u{2026}"
        );
    }

    #[test]
    fn a_frame_lists_the_titles_it_just_resolved() {
        let source = include_str!("../render.rs");
        let redraw = &source[source
            .find("pub(super) fn redraw(&mut self")
            .expect("redraw must exist")..];
        let at = |call: &str| redraw.find(call).expect(call);
        assert!(
            at("self.refresh_window_title(window_id)") < at("self.sidebar_draw_model(window_id)"),
            "the sidebar's tab rows read the title refresh_window_title applies"
        );
    }

    #[test]
    fn only_a_change_to_the_front_row_scrolls_the_list_to_it() {
        let reveals = |source: &str, name: &str| {
            let body = &source[source.find(name).expect(name)..];
            body[..body.find("\n    }\n").expect(name)].contains("reveal_tab_row")
        };
        assert!(
            !reveals(
                include_str!("../input_ops/layout.rs"),
                "fn relayout_and_resize_window("
            ),
            "closing a background tab or splitting a pane relayouts the front tab too"
        );
        for (source, name) in [
            (include_str!("../linux_tabs.rs"), "fn activate_tab("),
            (include_str!("../lifecycle.rs"), "fn move_tab("),
            (include_str!("../event_loop.rs"), "fn on_resize("),
            (
                include_str!("../event_loop.rs"),
                "fn on_scale_factor_changed(",
            ),
            (include_str!("state.rs"), "fn set_group_sidebar_visible("),
            (
                include_str!("../config_reload.rs"),
                "fn apply_reloaded_config(",
            ),
            (
                include_str!("../input_ops/theme_settings.rs"),
                "fn apply_live_sidebar_font_size(",
            ),
        ] {
            assert!(reveals(source, name), "{name}");
        }
    }

    #[test]
    fn folding_a_tab_keeps_every_sibling_scroll_within_the_shorter_list() {
        let source = include_str!("tabs.rs");
        let body = &source[source
            .find("fn toggle_tab_panes(")
            .expect("toggle_tab_panes")..];
        let body = &body[..body.find("\n    }\n").expect("toggle_tab_panes")];
        let toggled = body.find("self.sidebar_expanded_tabs").expect("toggle");
        let kept = body
            .find("scroll_within_rows(")
            .expect("the siblings' scroll is clamped to the new row count");
        assert!(toggled < kept);
        assert!(body.contains("for id in list.tabs"));
    }

    #[test]
    fn the_wheel_turns_from_the_offset_the_shorter_list_shows() {
        let source = include_str!("interaction.rs");
        let body = &source[source
            .find("fn handle_sidebar_wheel(")
            .expect("handle_sidebar_wheel")..];
        let body = &body[..body.find("\n    }\n").expect("handle_sidebar_wheel")];
        let shown = body
            .find("clamp_scroll(state.sidebar_scroll, content_h, viewport_h)")
            .expect("a pane closing shortens the list without touching the stored offset");
        assert!(shown < body.find("+ delta").expect("delta"));
    }

    #[test]
    fn a_tab_gives_up_its_row_before_it_leaves_the_window() {
        let source = include_str!("../lifecycle.rs");
        for (name, leaves) in [
            ("fn close_tab(", "self.windows.remove(&window_id)"),
            (
                "fn move_shared_tab_to_new_window(",
                "state.group = new_group",
            ),
        ] {
            let body = &source[source.rfind(name).expect(name)..];
            let dropped = body.find("self.drop_tab_row(").expect(name);
            assert!(dropped < body.find(leaves).expect(leaves), "{name}");
        }
    }
}
