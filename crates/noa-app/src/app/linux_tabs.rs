//! In-window tabs: off macOS, and on macOS for a window opened with
//! `tab-bar-position = sidebar`.
//!
//! macOS tabs are native by default: every tab is its own `NSWindow` and
//! AppKit's tabbing groups them into one frame. winit offers nothing
//! comparable elsewhere, so off macOS the tabs of a logical window (a
//! `WindowState` group) share a single OS window and its wgpu surface —
//! Ghostty's GTK (libadwaita `TabView`) shape. A macOS window whose tabs the
//! sidebar lists does the same, as AppKit's tab bar cannot be hidden once a
//! window joins a tab group (`sidebar::tabs::TabHosting`). Each tab keeps its
//! own `WindowState` under a synthetic `WindowId`; `tab_hosts` maps the OS
//! window to the tab in front, and that tab paints a tab bar across the top
//! once there are two or more, or a row per tab in the sidebar
//! (`sidebar::tabs`).
//!
//! Tabs behind the front one reuse the occlusion machinery (`occluded`: no
//! drawing, background pane-cache refresh, reveal fast path) and also set
//! `background_tab`, because unlike a genuinely occluded window they do not
//! own the surface they hold and must never (re)configure it.

use super::sidebar::TabHosting;
use super::*;

/// Synthetic tab ids live far above anything a windowing backend hands out
/// (X11 XIDs are 29-bit, Wayland ids are small pointers-as-ints in winit).
const SYNTHETIC_TAB_ID_BASE: u64 = 0xFFFF_0000_0000_0000;

/// Minimum segment width (columns) that still fits a close mark.
const MIN_CLOSABLE_SEGMENT_COLS: u16 = 6;
/// Trailing columns of a closable segment: space, `×`, space.
const CLOSE_ZONE_COLS: u16 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TabBarHit {
    Select(WindowId),
    Close(WindowId),
}

impl App {
    pub(super) fn mint_tab_window_id(&mut self) -> WindowId {
        self.next_tab_id += 1;
        WindowId::from(SYNTHETIC_TAB_ID_BASE + self.next_tab_id)
    }

    /// The OS window, surface and surface configuration a new tab joining
    /// `group` shares. Always `None` for native macOS tabs, where every tab
    /// is its own window.
    pub(super) fn shared_tab_host(
        &self,
        group: WindowGroupId,
    ) -> Option<(
        Arc<Window>,
        Arc<wgpu::Surface<'static>>,
        wgpu::SurfaceConfiguration,
    )> {
        if self.group_tab_hosting(group) == TabHosting::Native {
            return None;
        }
        let host = self
            .window_order
            .iter()
            .filter_map(|id| self.windows.get(id))
            .find(|state| state.group == group && !state.background_tab)?;
        Some((
            host.window.clone(),
            host.surface.clone(),
            host.surface_config.clone(),
        ))
    }

    /// Every tab sharing `tab`'s OS window, in tab order (`tab` included).
    /// A native macOS tab is its own window, so that is just `tab`.
    pub(super) fn tab_siblings(&self, tab: WindowId) -> Vec<WindowId> {
        let Some(group) = self.windows.get(&tab).map(|state| state.group) else {
            return Vec::new();
        };
        if self.group_tab_hosting(group) == TabHosting::Native {
            return vec![tab];
        }
        ids_in_group(
            &self.window_order,
            |id| self.windows.get(&id).map(|state| state.group),
            group,
        )
    }

    pub(super) fn relayout_tab_siblings(&mut self, tab: WindowId) {
        for sibling in self.tab_siblings(tab) {
            self.relayout_and_resize_window(sibling);
        }
    }

    /// Bring `tab` to the front of its shared OS window. The tab it replaces
    /// becomes a background tab and loses (terminal) focus; `tab` inherits
    /// the shared surface's configuration and, when the OS window has focus,
    /// the input focus.
    pub(super) fn activate_tab(&mut self, tab: WindowId) {
        let Some(os_window) = self.windows.get(&tab).map(|state| state.window.id()) else {
            return;
        };
        let prev = self.tab_hosts.get(&os_window).copied();
        if prev == Some(tab) {
            return;
        }
        let was_os_focused = prev.is_some_and(|prev| self.os_focused == Some(prev));
        let mut inherited = None;
        if let Some(prev) = prev {
            self.end_copy_mode_for_window(prev);
            self.cancel_mouse_capture(prev);
            self.finish_active_split_drag(prev);
            self.finish_scrollbar_drag(prev);
            self.interrupt_float_pointer(prev, floating::DragInterrupt::TabHidden);
            self.unfocus_float_on_tab_hide(prev);
            self.drop_ime_composition(prev);
            self.leave_os_window_chrome(prev);
            if was_os_focused {
                self.report_focus_event(prev, false);
            }
            if let Some(state) = self.windows.get_mut(&prev) {
                inherited = Some((
                    state.occluded,
                    state.surface_config.clone(),
                    state.modifiers,
                    std::mem::take(&mut state.key_modifiers),
                    // The pointer stays where it was; the incoming tab must
                    // see it without waiting for the next motion event.
                    state.last_mouse_point.take(),
                    state.last_mouse_physical_position.take(),
                    state.sidebar_scroll,
                ));
                state.background_tab = true;
                state.occluded = true;
                state.modifiers = ModifiersState::empty();
                // Same stash invalidation as a real `Occluded(true)`: a
                // reveal snapshot that never got its follow-up redraw already
                // consumed the terminal's row damage.
                for (&pane_id, surface) in state.surfaces.iter_mut() {
                    if surface.pending_reveal_snapshot.take().is_some() {
                        state.renderer.invalidate_pane(render_pane_id(pane_id));
                    }
                }
            }
        }
        self.adopt_window_floats(tab);
        let lists_tabs = self.sidebar_lists_tabs(tab);
        let Some(state) = self.windows.get_mut(&tab) else {
            return;
        };
        state.background_tab = false;
        if let Some((
            occluded,
            surface_config,
            modifiers,
            key_modifiers,
            mouse_point,
            mouse_physical_position,
            sidebar_scroll,
        )) = inherited
        {
            state.occluded = occluded;
            state.surface_config = surface_config;
            state.modifiers = modifiers;
            state.key_modifiers = key_modifiers;
            state.last_mouse_point = mouse_point;
            state.last_mouse_physical_position = mouse_physical_position;
            if lists_tabs {
                state.sidebar_scroll = sidebar_scroll;
            }
        }
        state.reveal_fast_path_pending = !state.occluded;
        // Force the OS window title and proxy icon to re-resolve from this
        // tab: the window still shows the ones of the tab it replaces.
        state.title.clear();
        clear_proxy_icon(state);
        self.tab_hosts.insert(os_window, tab);
        self.mark_sidebar_ax_dirty();
        self.dirty_occluded_windows.remove(&tab);
        self.sync_current_background_image_to_window(tab);
        if prev.is_none() || self.focused == prev {
            self.focused = Some(tab);
        }
        if was_os_focused {
            self.os_focused = Some(tab);
        }
        self.relayout_and_resize_window(tab);
        self.reveal_tab_row(tab);
        if let Some(prev) = prev {
            self.sync_pane_visibility(prev);
        }
        self.sync_pane_visibility(tab);
        if was_os_focused {
            self.reset_cursor_blink_phase();
            self.report_focus_event(tab, true);
        }
        self.request_window_redraw(tab);
    }

    /// Take what `tab` hangs on its OS window's view off it, as the tab
    /// goes behind another tab of that window or moves to another window:
    /// its AppKit overlay cards and its accessibility elements, which the
    /// tab puts back on whichever window shows it next.
    pub(super) fn leave_os_window_chrome(&mut self, tab: WindowId) {
        #[cfg(target_os = "macos")]
        {
            self.clear_native_overlays(tab);
            self.sidebar_ax.remove(&tab);
            if let Some(state) = self.windows.get_mut(&tab) {
                state.ax.detach();
            }
        }
        #[cfg(not(target_os = "macos"))]
        let _ = tab;
    }

    /// Take `tab`'s AppKit overlay cards off the OS window it shares.
    #[cfg(target_os = "macos")]
    fn clear_native_overlays(&mut self, tab: WindowId) {
        let Some(gpu) = self.gpu.as_ref() else {
            return;
        };
        let theme = active_theme(&gpu.theme, &gpu.preview_theme);
        let style = noa_render::OverlayStyle::from_theme(theme);
        let colors = crate::macos_overlay::OverlayColors::from_style(
            &style,
            crate::chrome::overlay_danger(theme, &style),
        );
        let Some(state) = self.windows.get_mut(&tab) else {
            return;
        };
        crate::macos_overlay::clear_overlays(&state.window, &mut state.native_overlays, &colors);
    }

    /// Bring `tab` to the front of its OS window (when it shares one) and
    /// give that window OS focus.
    pub(super) fn focus_tab(&mut self, tab: WindowId) {
        if self
            .windows
            .get(&tab)
            .is_some_and(|state| state.background_tab)
        {
            self.activate_tab(tab);
        }
        self.focused = Some(tab);
        if let Some(state) = self.windows.get(&tab) {
            state.window.focus_window();
        }
    }

    /// [`Self::focus_tab`] without activating the app, for focus a script
    /// moves: the tab comes to the front of its window and becomes key within
    /// Noa, but another app the user is in stays in front.
    pub(super) fn raise_tab_without_activating(&mut self, tab: WindowId) {
        if self
            .windows
            .get(&tab)
            .is_some_and(|state| state.background_tab)
        {
            self.activate_tab(tab);
        }
        self.focused = Some(tab);
        if let Some(state) = self.windows.get(&tab) {
            crate::macos_window::make_key_without_activating(&state.window);
        }
    }

    /// The tab in front of the OS window `tab` is in: `tab` itself unless it
    /// is behind another tab of a shared window.
    pub(super) fn front_tab(&self, tab: WindowId) -> WindowId {
        self.windows
            .get(&tab)
            .and_then(|state| self.tab_hosts.get(&state.window.id()))
            .copied()
            .unwrap_or(tab)
    }

    /// Whether `tab` is the one in front of its OS window; `None` when only
    /// the window could tell and cannot be reached (off macOS, a tab in
    /// front of its window).
    pub(super) fn tab_is_in_front(&self, tab: WindowId) -> Option<bool> {
        let state = self.windows.get(&tab)?;
        if state.background_tab {
            return Some(false);
        }
        crate::macos_window::native_tab_is_selected(&state.window)
    }

    /// Height of the in-window tab bar `tab` paints: zero for a native macOS
    /// tab, while the OS window holds a single tab, and while the sidebar
    /// lists the tabs.
    pub(super) fn tab_bar_height_px(&self, tab: WindowId) -> u32 {
        if self.tab_siblings(tab).len() < 2 || self.tabs_in_sidebar(tab) {
            return 0;
        }
        let (Some(gpu), Some(state)) = (self.gpu.as_ref(), self.windows.get(&tab)) else {
            return 0;
        };
        sidebar::tab_bar_geometry(gpu.fonts.get(state.font_px).metrics()).1
    }

    /// `tab`'s siblings as the tab bar `tab` paints them, plus the index of
    /// `tab` among them; `None` while there is no bar.
    pub(super) fn tab_bar_model(&self, tab: WindowId) -> Option<(Vec<BarTab>, usize)> {
        let siblings = self.tab_siblings(tab);
        if siblings.len() < 2 || self.tabs_in_sidebar(tab) {
            return None;
        }
        let active = siblings.iter().position(|id| *id == tab)?;
        Some((self.bar_tabs(&siblings), active))
    }

    /// `tabs` as a tab list shows them.
    pub(super) fn bar_tabs(&self, tabs: &[WindowId]) -> Vec<BarTab> {
        tabs.iter()
            .map(|id| {
                let state = self.windows.get(id);
                let title = state
                    .map(|state| state.title.as_str())
                    .filter(|title| !title.is_empty())
                    .unwrap_or("Noa");
                let zoomed = state.is_some_and(|state| state.zoomed.is_some());
                let waiting = self.tab_waits_on_person(*id);
                BarTab {
                    title: tab_label(title, zoomed, waiting).into_owned(),
                    waiting,
                }
            })
            .collect()
    }

    /// What a pointer press at `point` (window pixels) inside `tab`'s tab
    /// bar targets, if it lands on the bar at all.
    pub(super) fn tab_bar_hit(&self, tab: WindowId, point: split_tree::Point) -> Option<TabBarHit> {
        let x0 = self.window_sidebar_inset_px(tab);
        let top = self.window_chrome_top_px(tab);
        if !in_tab_bar(point, x0, top, self.tab_bar_height_px(tab)) {
            return None;
        }
        let gpu = self.gpu.as_ref()?;
        let state = self.windows.get(&tab)?;
        let metrics = gpu.fonts.get(state.font_px).metrics();
        let (pad_x, _) = sidebar::tab_bar_geometry(metrics);
        let width = state.surface_config.width.saturating_sub(x0);
        let cols = tab_bar_cols(width, pad_x, metrics.cell_w);
        let rel = (point.x - x0).checked_sub(pad_x)?;
        let col = (rel as f32 / metrics.cell_w) as u16;
        let siblings = self.tab_siblings(tab);
        let active = siblings.iter().position(|id| *id == tab)?;
        Some(match tab_bar_hit_at(siblings.len(), active, cols, col)? {
            SegmentHit::Select(index) => TabBarHit::Select(siblings[index]),
            SegmentHit::Close(index) => TabBarHit::Close(siblings[index]),
        })
    }
}

/// Whether `point` lands on a tab bar `height` tall drawn from `x0` across
/// at `top`, below the titlebar chrome.
fn in_tab_bar(point: split_tree::Point, x0: u32, top: u32, height: u32) -> bool {
    point.x >= x0 && point.y >= top && point.y < top + height
}

/// Make `state`'s next frame set its OS window's titlebar proxy icon, which
/// shows another tab's directory or that of a window `state` left.
pub(super) fn clear_proxy_icon(state: &mut WindowState) {
    crate::macos_window::set_represented_url(&state.window, None);
    state.proxy_icon_cwd = None;
}

/// Whether a new tab is keyed by its OS window's id rather than a minted
/// one. Never a tab joining a shared window. Nor the first tab of a shared
/// macOS window: a tab moved out of its window keeps its key, and AppKit can
/// hand the address, which is the id, of a closed window to a new one.
pub(super) fn tab_keyed_by_os_window(
    macos: bool,
    hosting: TabHosting,
    joins_shared_window: bool,
) -> bool {
    !(joins_shared_window || (macos && hosting == TabHosting::Shared))
}

/// Columns of tab bar text that fit `width_px` after the side padding.
pub(super) fn tab_bar_cols(width_px: u32, pad_x: u32, cell_w: f32) -> u16 {
    let usable = width_px.saturating_sub(2 * pad_x) as f32;
    ((usable / cell_w).floor().max(1.0) as usize).min(u16::MAX as usize) as u16
}

/// Narrowest segment a tab gets before the bar scrolls: room for a couple of
/// title characters, the ellipsis and the close mark.
const MIN_SEGMENT_COLS: u16 = 10;
/// Columns of an overflow marker (`‹ 12` / `12 ›`) at a scrolled bar's edge,
/// with room for the `!` that says a tab scrolled off that way waits.
const OVERFLOW_MARKER_COLS: u16 = 6;

/// One tab as the bar shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct BarTab {
    /// The label, `! ` in front while the tab waits on the person.
    pub(super) title: String,
    /// An agent in the tab waits on the person (approval, reply, error).
    pub(super) waiting: bool,
}

/// Where each tab and overflow marker of a bar sits, in columns.
#[derive(Clone, Debug, PartialEq, Eq)]
struct TabBarLayout {
    /// `(tab index, start, width)` of every visible tab, in order. A segment
    /// that is not the last visible one ends in a one-column separator.
    segments: Vec<(usize, u16, u16)>,
    /// Tabs scrolled off before the first visible one.
    hidden_before: usize,
    /// Tabs scrolled off after the last visible one.
    hidden_after: usize,
}

/// Lay `count` tabs across `cols` columns. Equal segments while each gets at
/// least [`MIN_SEGMENT_COLS`]; past that the bar scrolls: the visible run
/// keeps `active` in it, and each edge with tabs scrolled off shows a marker
/// that selects the nearest hidden tab, so every tab stays reachable.
fn tab_bar_layout(count: usize, active: usize, cols: u16) -> TabBarLayout {
    let mut layout = TabBarLayout {
        segments: Vec::new(),
        hidden_before: 0,
        hidden_after: 0,
    };
    if count == 0 || cols == 0 {
        return layout;
    }
    let active = active.min(count - 1);
    let fits = (cols / MIN_SEGMENT_COLS).max(1) as usize;
    let (first, visible) = if count <= fits {
        (0, count)
    } else {
        let room = cols.saturating_sub(2 * OVERFLOW_MARKER_COLS);
        let visible = ((room / MIN_SEGMENT_COLS).max(1) as usize).min(count);
        let first = active.saturating_sub(visible / 2).min(count - visible);
        (first, visible)
    };
    layout.hidden_before = first;
    layout.hidden_after = count - first - visible;
    let lead = if layout.hidden_before > 0 {
        OVERFLOW_MARKER_COLS
    } else {
        0
    };
    let trail = if layout.hidden_after > 0 {
        OVERFLOW_MARKER_COLS
    } else {
        0
    };
    let room = cols.saturating_sub(lead + trail);
    let visible_u16 = visible as u16;
    let base = room / visible_u16;
    let extra = room % visible_u16;
    let mut start = lead;
    for i in 0..visible_u16 {
        let width = base + u16::from(i < extra);
        layout.segments.push((first + i as usize, start, width));
        start += width;
    }
    layout
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SegmentHit {
    Select(usize),
    Close(usize),
}

fn tab_bar_hit_at(count: usize, active: usize, cols: u16, col: u16) -> Option<SegmentHit> {
    let layout = tab_bar_layout(count, active, cols);
    let last = layout.segments.len().saturating_sub(1);
    if let Some((visible_index, &(index, start, width))) = layout
        .segments
        .iter()
        .enumerate()
        .find(|(_, (_, start, width))| col >= *start && col < start + width)
    {
        let label_width = width - u16::from(visible_index < last);
        let in_close = label_width >= MIN_CLOSABLE_SEGMENT_COLS
            && col >= start + label_width - CLOSE_ZONE_COLS;
        return Some(if in_close && col < start + label_width {
            SegmentHit::Close(index)
        } else {
            SegmentHit::Select(index)
        });
    }
    let first = layout.segments.first()?;
    let end = layout
        .segments
        .last()
        .map(|(_, start, width)| start + width)?;
    if layout.hidden_before > 0 && col < first.1 {
        return Some(SegmentHit::Select(first.0 - 1));
    }
    if layout.hidden_after > 0 && col >= end && col < cols {
        return Some(SegmentHit::Select(layout.segments[last].0 + 1));
    }
    None
}

/// `title` centered in exactly `width` display columns, truncated with `…`
/// when it does not fit. Control characters are dropped: the label is fed
/// through a VT stream.
fn centered_label(title: &str, width: u16) -> String {
    use unicode_width::UnicodeWidthChar;
    let width = width as usize;
    let chars: Vec<(char, usize)> = title
        .chars()
        .filter(|c| !c.is_control())
        .map(|c| (c, c.width().unwrap_or(0)))
        .collect();
    let full: usize = chars.iter().map(|(_, w)| w).sum();
    let mut text = String::new();
    let mut used = 0;
    if full <= width {
        text.extend(chars.iter().map(|(c, _)| c));
        used = full;
    } else if width > 0 {
        for (c, w) in &chars {
            if used + w > width - 1 {
                break;
            }
            text.push(*c);
            used += w;
        }
        text.push('…');
        used += 1;
    }
    let left = (width - used) / 2;
    let right = width - used - left;
    format!("{}{}{}", " ".repeat(left), text, " ".repeat(right))
}

/// One tab's segment text, exactly `width` columns: the centered title and,
/// when it fits, a trailing close mark.
fn segment_label(title: &str, width: u16) -> String {
    if width >= MIN_CLOSABLE_SEGMENT_COLS {
        format!(" {} × ", centered_label(title, width - 1 - CLOSE_ZONE_COLS))
    } else {
        centered_label(title, width)
    }
}

/// One piece of a tab bar row, in order across the bar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum TabBarPiece {
    /// A tab's label; `front` for the tab in front, `waiting` while it
    /// waits on the person.
    Tab {
        label: String,
        front: bool,
        waiting: bool,
    },
    /// The one-column line between two tabs.
    Separator,
    /// The count of tabs scrolled off at an edge, with its arrow, and `!`
    /// while one of them waits on the person.
    Overflow { label: String, waiting: bool },
}

/// The pieces of a `cols`-wide bar for `tabs` with `active` in front,
/// left to right, exactly `cols` columns together.
pub(super) fn tab_bar_pieces(tabs: &[BarTab], active: usize, cols: u16) -> Vec<TabBarPiece> {
    let layout = tab_bar_layout(tabs.len(), active, cols);
    let mut pieces = Vec::new();
    if layout.hidden_before > 0 {
        let waiting = tabs[..layout.hidden_before].iter().any(|tab| tab.waiting);
        let mark = if waiting { "!" } else { "" };
        let marker = format!("{mark}\u{2039} {}", layout.hidden_before);
        pieces.push(TabBarPiece::Overflow {
            label: centered_label(&marker, OVERFLOW_MARKER_COLS),
            waiting,
        });
    }
    let last = layout.segments.len().saturating_sub(1);
    for (visible_index, &(index, _, width)) in layout.segments.iter().enumerate() {
        let separated = visible_index < last;
        let label = segment_label(&tabs[index].title, width - u16::from(separated));
        pieces.push(TabBarPiece::Tab {
            label,
            front: index == active,
            waiting: tabs[index].waiting,
        });
        if separated {
            pieces.push(TabBarPiece::Separator);
        }
    }
    if layout.hidden_after > 0 {
        let waiting = tabs[tabs.len() - layout.hidden_after..]
            .iter()
            .any(|tab| tab.waiting);
        let mark = if waiting { "!" } else { "" };
        let marker = format!("{} \u{203A}{mark}", layout.hidden_after);
        pieces.push(TabBarPiece::Overflow {
            label: centered_label(&marker, OVERFLOW_MARKER_COLS),
            waiting,
        });
    }
    pieces
}

/// The tones a tab bar row is drawn in, each already held at its contrast
/// floor on the ground it sits on.
pub(super) struct TabBarTones {
    /// Inactive titles, overflow counts and separators on the bar.
    pub(super) muted: noa_core::Rgb,
    /// The front tab's title on its own ground.
    pub(super) active_fg: noa_core::Rgb,
    pub(super) active_bg: noa_core::Rgb,
    /// The front tab's underline, the cue that does not rest on the small
    /// ground step alone.
    pub(super) active_mark: noa_core::Rgb,
    /// A tab behind the front one, or an edge's hidden tabs, that waits on
    /// the person: drawn bold behind its `!` in this tone on the bar.
    pub(super) waiting: noa_core::Rgb,
}

impl TabBarTones {
    /// Tones for a bar on `bar_bg` with the front tab on `active_bg`: text at
    /// 4.5:1, the separator and underline at 3:1; `danger` is the tone of a
    /// tab that waits on the person.
    pub(super) fn new(
        muted: noa_core::Rgb,
        fg: noa_core::Rgb,
        accent: noa_core::Rgb,
        danger: noa_core::Rgb,
        bar_bg: noa_core::Rgb,
        active_bg: noa_core::Rgb,
    ) -> Self {
        Self {
            waiting: crate::chrome::readable_on(
                danger,
                &[bar_bg],
                crate::chrome::TEXT_MIN_CONTRAST,
            ),
            muted: crate::chrome::readable_on(muted, &[bar_bg], crate::chrome::TEXT_MIN_CONTRAST),
            active_fg: crate::chrome::readable_on(
                fg,
                &[active_bg],
                crate::chrome::TEXT_MIN_CONTRAST,
            ),
            active_bg,
            active_mark: noa_render::ensure_minimum_contrast(
                accent,
                active_bg,
                crate::chrome::MARK_MIN_CONTRAST,
            ),
        }
    }
}

/// The ANSI row the bar's one-row terminal is fed: autowrap off, the front
/// tab bold and underlined on its own ground, a waiting tab or edge bold in
/// the waiting tone, the rest in the muted tone.
pub(super) fn tab_bar_row_ansi(
    tabs: &[BarTab],
    active: usize,
    cols: u16,
    tones: &TabBarTones,
) -> String {
    use std::fmt::Write as _;
    let sgr_fg = |c: noa_core::Rgb| format!("38;2;{};{};{}", c.r, c.g, c.b);
    let muted = sgr_fg(tones.muted);
    let waiting = sgr_fg(tones.waiting);
    let mut text = String::from("\x1b[?7l");
    for piece in tab_bar_pieces(tabs, active, cols) {
        match piece {
            TabBarPiece::Tab {
                label, front: true, ..
            } => {
                let (bg, mark) = (tones.active_bg, tones.active_mark);
                let _ = write!(
                    text,
                    "\x1b[1;4;{};48;2;{};{};{};58;2;{};{};{}m{label}\x1b[0m",
                    sgr_fg(tones.active_fg),
                    bg.r,
                    bg.g,
                    bg.b,
                    mark.r,
                    mark.g,
                    mark.b,
                );
            }
            TabBarPiece::Tab {
                label,
                waiting: true,
                ..
            }
            | TabBarPiece::Overflow {
                label,
                waiting: true,
            } => {
                let _ = write!(text, "\x1b[1;{waiting}m{label}\x1b[0m");
            }
            TabBarPiece::Tab { label, .. } | TabBarPiece::Overflow { label, .. } => {
                let _ = write!(text, "\x1b[{muted}m{label}\x1b[0m");
            }
            TabBarPiece::Separator => {
                let _ = write!(text, "\x1b[{muted}m\u{2502}\x1b[0m");
            }
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use unicode_width::UnicodeWidthStr;

    fn segments(count: usize, active: usize, cols: u16) -> Vec<(u16, u16)> {
        tab_bar_layout(count, active, cols)
            .segments
            .into_iter()
            .map(|(_, start, width)| (start, width))
            .collect()
    }

    fn piece_text(piece: &TabBarPiece) -> String {
        match piece {
            TabBarPiece::Tab { label, .. } | TabBarPiece::Overflow { label, .. } => label.clone(),
            TabBarPiece::Separator => "\u{2502}".to_string(),
        }
    }

    fn bar_tabs(titles: &[&str]) -> Vec<BarTab> {
        titles
            .iter()
            .map(|title| BarTab {
                title: title.to_string(),
                waiting: false,
            })
            .collect()
    }

    // R-10: a tab scrolled off the bar that waits on the person puts a `!`
    // on its edge's marker, drawn bold in the waiting tone; the other edge
    // stays plain, and the bar still fills exactly.
    #[test]
    fn an_edge_hiding_a_waiting_tab_says_so() {
        let names: Vec<String> = (0..20).map(|i| format!("tab{i}")).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let mut tabs = bar_tabs(&names);
        tabs[19].waiting = true;
        let pieces = tab_bar_pieces(&tabs, 0, 40);
        let Some(TabBarPiece::Overflow { label, waiting }) = pieces.last() else {
            panic!("{pieces:?}");
        };
        assert!(*waiting && label.contains('!'), "{label:?}");
        let text: String = pieces.iter().map(piece_text).collect();
        assert_eq!(text.width(), 40, "{text:?}");

        let plain = tab_bar_pieces(&bar_tabs(&names), 0, 40);
        let Some(TabBarPiece::Overflow { label, waiting }) = plain.last() else {
            panic!("{plain:?}");
        };
        assert!(!*waiting && !label.contains('!'), "{label:?}");

        tabs[19].waiting = false;
        tabs[0].waiting = true;
        let from_end = tab_bar_pieces(&tabs, 19, 40);
        assert!(matches!(
            from_end.first(),
            Some(TabBarPiece::Overflow { waiting: true, .. })
        ));
        let theme = noa_render::Theme::new();
        let style = noa_render::OverlayStyle::from_theme(&theme);
        let rgb = |c: [f32; 4]| {
            noa_core::Rgb::new(
                (c[0] * 255.0).round() as u8,
                (c[1] * 255.0).round() as u8,
                (c[2] * 255.0).round() as u8,
            )
        };
        let tones = TabBarTones::new(
            rgb(style.muted_fg()),
            rgb(style.surface_fg()),
            rgb(style.accent()),
            crate::chrome::overlay_danger(&theme, &style),
            rgb(style.surface_bg()),
            theme.default_bg,
        );
        let waiting = tones.waiting;
        let ansi = tab_bar_row_ansi(&tabs, 19, 40, &tones);
        let bold_waiting = format!("\x1b[1;38;2;{};{};{}m", waiting.r, waiting.g, waiting.b);
        assert!(
            ansi.contains(&format!("{bold_waiting}!\u{2039}")),
            "{ansi:?}"
        );
    }

    #[test]
    fn the_tab_bar_takes_presses_only_between_the_titlebar_and_the_panes() {
        let hit = |x, y| in_tab_bar(split_tree::Point::new(x, y), 100, 56, 30);
        assert!(!hit(150, 0), "on the titlebar");
        assert!(!hit(150, 55), "on the titlebar's last row");
        assert!(hit(150, 56));
        assert!(hit(150, 85));
        assert!(!hit(150, 86), "on the panes");
        assert!(!hit(99, 70), "on the sidebar");
        assert!(!in_tab_bar(split_tree::Point::new(150, 0), 0, 0, 0));
        assert!(in_tab_bar(split_tree::Point::new(0, 0), 0, 0, 30));
    }

    #[test]
    fn a_tab_going_behind_resets_the_ime_even_with_nothing_marked() {
        let source = include_str!("event_loop.rs");
        let drop = &source[source
            .find("fn drop_ime_composition(")
            .expect("drop_ime_composition")..];
        let drop = &drop[..drop.find("\n    }\n").expect("drop_ime_composition")];
        assert!(
            drop.contains("split_ops::reset_ime_for_focus_switch(&state.window, had_preedit)"),
            "a lead surrogate has no preedit, so the reset must not wait for one"
        );
        assert!(!drop.contains("if had_preedit"));
    }

    #[test]
    fn a_tab_takes_its_chrome_off_a_window_it_leaves() {
        let source = include_str!("linux_tabs.rs");
        let activate = &source[source.find("fn activate_tab(").expect("activate_tab")..];
        let activate = &activate[..activate.find("\n    }\n").expect("activate_tab")];
        for call in [
            "self.drop_ime_composition(prev)",
            "self.leave_os_window_chrome(prev)",
            "clear_proxy_icon(state)",
            "self.mark_sidebar_ax_dirty()",
        ] {
            assert!(activate.contains(call), "activate_tab: {call}");
        }
        let lifecycle = include_str!("lifecycle.rs");
        let moved = &lifecycle[lifecycle
            .find("fn move_shared_tab_to_new_window(")
            .expect("move_shared_tab_to_new_window")..];
        let left = moved
            .find("self.leave_os_window_chrome(tab)")
            .expect("the moved tab leaves its old window's chrome");
        let swapped = moved.find("state.window = window.clone()").expect("swap");
        assert!(left < swapped);
        let after_swap = &moved[swapped..];
        let cleared = after_swap
            .find("clear_proxy_icon(state)")
            .expect("proxy icon");
        let shown = after_swap.find("self.activate_tab(tab)").expect("activate");
        assert!(cleared < shown);
    }

    #[test]
    fn only_a_window_never_shared_keys_its_tab_by_the_os_window() {
        assert!(tab_keyed_by_os_window(false, TabHosting::Shared, false));
        assert!(!tab_keyed_by_os_window(false, TabHosting::Shared, true));
        assert!(tab_keyed_by_os_window(true, TabHosting::Native, false));
        assert!(!tab_keyed_by_os_window(true, TabHosting::Shared, false));
        assert!(!tab_keyed_by_os_window(true, TabHosting::Shared, true));
    }

    #[test]
    fn segments_split_evenly_with_leading_remainder() {
        assert_eq!(segments(3, 0, 32), vec![(0, 11), (11, 11), (22, 10)]);
        assert_eq!(segments(2, 0, 20), vec![(0, 10), (10, 10)]);
        assert!(segments(0, 0, 10).is_empty());
    }

    // TAB-2: past the minimum segment width the bar scrolls instead of
    // giving the trailing tabs zero columns; the front tab is always shown
    // and each edge with hidden tabs has a marker that selects the nearest.
    #[test]
    fn more_tabs_than_fit_scroll_and_stay_reachable() {
        let count = 20;
        for active in 0..count {
            let layout = tab_bar_layout(count, active, 80);
            assert!(
                layout
                    .segments
                    .iter()
                    .all(|(_, _, w)| *w >= MIN_SEGMENT_COLS)
            );
            assert!(layout.segments.iter().any(|(index, _, _)| *index == active));
            assert_eq!(
                layout.hidden_before + layout.segments.len() + layout.hidden_after,
                count
            );
        }
        let middle = tab_bar_layout(count, 10, 80);
        assert!(middle.hidden_before > 0 && middle.hidden_after > 0);
        let first = middle.segments[0].0;
        let last = middle.segments.last().unwrap().0;
        assert_eq!(
            tab_bar_hit_at(count, 10, 80, 0),
            Some(SegmentHit::Select(first - 1))
        );
        assert_eq!(
            tab_bar_hit_at(count, 10, 80, 79),
            Some(SegmentHit::Select(last + 1))
        );
    }

    #[test]
    fn pieces_fill_the_bar_exactly_with_separators() {
        let titles = bar_tabs(&["zsh", "日本語のとても長いタイトル"]);
        let pieces = tab_bar_pieces(&titles, 0, 31);
        let text: String = pieces.iter().map(piece_text).collect();
        assert_eq!(text.width(), 31);
        assert_eq!(pieces[1], TabBarPiece::Separator);
        assert!(piece_text(&pieces[0]).ends_with(" × "));
        assert!(piece_text(&pieces[2]).contains('…'));
        let names: Vec<String> = (0..20).map(|i| format!("tab{i}")).collect();
        let many = bar_tabs(&names.iter().map(String::as_str).collect::<Vec<_>>());
        for cols in [40u16, 80, 120] {
            let text: String = tab_bar_pieces(&many, 7, cols)
                .iter()
                .map(piece_text)
                .collect();
            assert_eq!(text.width(), cols as usize, "{text:?}");
        }
    }

    // TAB-2 / X-1: inactive titles reach 4.5:1 on the bar and the front tab's
    // underline 3:1 on its ground, in every bundled theme.
    #[test]
    fn tab_bar_tones_clear_the_contrast_floor_in_every_theme() {
        let rgb = |c: [f32; 4]| {
            noa_core::Rgb::new(
                (c[0] * 255.0).round() as u8,
                (c[1] * 255.0).round() as u8,
                (c[2] * 255.0).round() as u8,
            )
        };
        for (name, _) in noa_theme::THEMES {
            let theme = crate::theme::resolve_theme(Some(name));
            let style = noa_render::OverlayStyle::from_theme(&theme);
            let bar = rgb(style.surface_bg());
            let tones = TabBarTones::new(
                rgb(style.muted_fg()),
                rgb(style.surface_fg()),
                rgb(style.accent()),
                crate::chrome::overlay_danger(&theme, &style),
                bar,
                theme.default_bg,
            );
            let ratio = noa_render::contrast_ratio;
            assert!(ratio(tones.waiting, bar) >= 4.5, "{name}");
            assert!(ratio(tones.muted, bar) >= 4.5, "{name}");
            assert!(ratio(tones.active_fg, tones.active_bg) >= 4.5, "{name}");
            assert!(ratio(tones.active_mark, tones.active_bg) >= 3.0, "{name}");
        }
    }

    #[test]
    fn short_title_is_centered() {
        assert_eq!(centered_label("ab", 6), "  ab  ");
        assert_eq!(centered_label("abc", 6), " abc  ");
    }

    #[test]
    fn long_title_is_truncated_with_ellipsis() {
        assert_eq!(centered_label("abcdefgh", 5), "abcd…");
        // A wide char that would straddle the limit is dropped, and the
        // shortfall is padded.
        assert_eq!(centered_label("日本語", 4).width(), 4);
        assert_eq!(centered_label("日本語", 4), "日… ");
    }

    #[test]
    fn control_characters_are_dropped() {
        assert_eq!(centered_label("a\x1bb", 2), "ab");
    }

    #[test]
    fn narrow_segment_has_no_close_mark() {
        assert_eq!(segment_label("abc", 5), " abc ");
        // Two tabs in 10 columns scroll: a 4-column segment, then the
        // 6-column marker for the hidden one. The segment's last column
        // selects, as it has no close zone.
        assert_eq!(tab_bar_hit_at(2, 0, 10, 3), Some(SegmentHit::Select(0)));
        assert_eq!(tab_bar_hit_at(2, 0, 10, 4), Some(SegmentHit::Select(1)));
    }

    #[test]
    fn hit_test_separates_title_and_close_zone() {
        // Two 10-column segments: the first ends in a separator, so its
        // close zone is columns 6-8; the last has no separator (17-19).
        assert_eq!(tab_bar_hit_at(2, 0, 20, 0), Some(SegmentHit::Select(0)));
        assert_eq!(tab_bar_hit_at(2, 0, 20, 5), Some(SegmentHit::Select(0)));
        assert_eq!(tab_bar_hit_at(2, 0, 20, 6), Some(SegmentHit::Close(0)));
        assert_eq!(tab_bar_hit_at(2, 0, 20, 8), Some(SegmentHit::Close(0)));
        assert_eq!(tab_bar_hit_at(2, 0, 20, 9), Some(SegmentHit::Select(0)));
        assert_eq!(tab_bar_hit_at(2, 0, 20, 10), Some(SegmentHit::Select(1)));
        assert_eq!(tab_bar_hit_at(2, 0, 20, 19), Some(SegmentHit::Close(1)));
        assert_eq!(tab_bar_hit_at(2, 0, 20, 20), None);
    }

    #[test]
    fn cols_respect_padding_and_never_drop_to_zero() {
        assert_eq!(tab_bar_cols(100, 10, 8.0), 10);
        assert_eq!(tab_bar_cols(10, 10, 8.0), 1);
    }
}
