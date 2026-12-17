//! `tab-bar-position = sidebar`: the sidebar lists the window's tabs, one row
//! each, in place of the session cards and of the in-window tab bar
//! (`linux_tabs`), whose labels, order and press behaviour it keeps.

use super::model::{px_to_cell, waiting_cue_run, window_run};
use super::*;
use crate::app::linux_tabs::BarTab;
use crate::sidebar::TabRowHit;

/// Whether the sidebar lists tabs rather than session cards. Never on macOS:
/// AppKit owns the tab bar there.
fn lists_tabs(position: noa_config::TabBarPosition) -> bool {
    !cfg!(target_os = "macos") && position == noa_config::TabBarPosition::Sidebar
}

impl App {
    pub(in crate::app) fn sidebar_lists_tabs(&self) -> bool {
        lists_tabs(self.config.tab_bar_position)
    }

    /// Whether `window_id` shows its tabs in the sidebar right now. While the
    /// sidebar is hidden the top tab bar stands in, so the tabs never vanish.
    pub(in crate::app) fn tabs_in_sidebar(&self, window_id: WindowId) -> bool {
        self.sidebar_lists_tabs()
            && self.window_sidebar_visible(window_id)
            && self.window_sidebar_eligible(window_id)
    }

    /// Whether a fresh logical window opens with its sidebar shown.
    pub(in crate::app) fn sidebar_starts_visible(&self) -> bool {
        self.config.sidebar_enabled || self.sidebar_lists_tabs()
    }

    /// Move every window's tabs to where a reloaded `tab-bar-position` puts
    /// them, with the sidebar shown or hidden as a new window would have it.
    /// The caller relayouts.
    pub(in crate::app) fn apply_tab_bar_position(&mut self) {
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

    /// How many rows `window_id`'s sidebar scrolls over.
    pub(in crate::app) fn sidebar_row_count(&self, window_id: WindowId) -> usize {
        if self.tabs_in_sidebar(window_id) {
            self.tab_siblings(window_id).len()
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
        let siblings = self.tab_siblings(tab);
        let Some(index) = siblings.iter().position(|id| *id == tab) else {
            return;
        };
        let bounds = self.sidebar_layout_bounds(tab, self.window_sidebar_inset_px(tab));
        let metrics = self.sidebar_metrics(tab);
        if let Some(state) = self.windows.get_mut(&tab) {
            state.sidebar_scroll =
                metrics.scroll_to_show(bounds, siblings.len(), index, state.sidebar_scroll);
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
        let siblings = self.tab_siblings(tab);
        let Some(index) = siblings.iter().position(|id| *id == tab) else {
            return;
        };
        for id in siblings.iter().copied().filter(|id| *id != tab) {
            if !self.tabs_in_sidebar(id) {
                continue;
            }
            let bounds = self.sidebar_layout_bounds(id, self.window_sidebar_inset_px(id));
            let metrics = self.sidebar_metrics(id);
            if let Some(state) = self.windows.get_mut(&id) {
                state.sidebar_scroll =
                    metrics.scroll_without_row(bounds, siblings.len(), index, state.sidebar_scroll);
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
            self.tab_siblings(window_id).len(),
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
            Some(TabRowHit::NewTab) => self.open_tab_from_sidebar(event_loop),
            None => {}
        }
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
        let siblings = self.tab_siblings(window_id);
        let tabs = self.bar_tabs(&siblings);
        let panel_bg = active_theme(&gpu.theme, &gpu.preview_theme).default_bg;
        let ink = SidebarInk::on(panel_bg);

        let waiting: Vec<bool> = tabs.iter().map(|tab| tab.waiting).collect();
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
        let cards = metrics
            .tab_rows(bounds, tabs.len(), state.sidebar_scroll)
            .into_iter()
            .map(|row| {
                let front = siblings[row.index] == window_id;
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
                    runs: tab_row_runs(
                        &tabs[row.index],
                        front,
                        metrics.tab_row_columns(inset),
                        &|x| row_cell.at(x, texture.text_y),
                        font.cell_w,
                        &ink,
                    ),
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

/// One row's text: the label the top tab bar would show, cut with `…` before
/// the close mark. The front tab is bold, a waiting one bold in red.
fn tab_row_runs(
    tab: &BarTab,
    front: bool,
    ((title_x, title_w), (close_x, close_w)): ((u32, u32), (u32, u32)),
    to_cell: &impl Fn(u32) -> (u16, u16),
    cell_w: f32,
    ink: &SidebarInk,
) -> Vec<SidebarTextRun> {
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
    if close_w > 0 {
        let mark_x = close_x + (close_w as f32 - cell_w).max(0.0) as u32 / 2;
        let (col, row) = to_cell(mark_x);
        runs.push(SidebarTextRun::new(col, row, "×".to_string(), ink.dim));
    }
    runs
}

#[cfg(test)]
mod tests {
    use super::*;
    use noa_config::TabBarPosition;

    #[test]
    fn only_the_sidebar_position_off_macos_lists_tabs() {
        assert!(!lists_tabs(TabBarPosition::Top));
        assert_eq!(
            lists_tabs(TabBarPosition::Sidebar),
            !cfg!(target_os = "macos")
        );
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
            tab_row_runs(&tab, front, ((10, 150), (160, 40)), &to_cell, 10.0, &ink)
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
    fn a_tab_gives_up_its_row_before_it_leaves_the_window() {
        let source = include_str!("../lifecycle.rs");
        for (name, leaves) in [
            ("fn close_tab(", "self.windows.remove(&window_id)"),
            ("fn move_tab_to_new_window(", "state.group = new_group"),
        ] {
            let body = &source[source.rfind(name).expect(name)..];
            let dropped = body.find("self.drop_tab_row(").expect(name);
            assert!(dropped < body.find(leaves).expect(leaves), "{name}");
        }
    }
}
