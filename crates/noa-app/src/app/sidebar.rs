//! Session-sidebar subsystem — the `App`-side glue that turns the pure
//! [`crate::session_store`] + [`crate::sidebar`] modules into a live feature:
//! applying io-thread deltas, garbage-collecting torn-down sessions,
//! per-window toggle + grid-first resize, click routing, and the draw path.
//!
//! Everything visual/windowing lives here (not in the two pure modules), so
//! `session_store.rs`/`sidebar.rs` stay GUI-agnostic (NFR-6). The draw path
//! reads only the store and the pure layout — it never locks a `Terminal`
//! (NFR-1/AC-17).

use super::*;
use crate::session_store::{AgentKind, SessionCard, SessionDelta, StatusDot, status_dot};
use crate::sidebar::{
    CARD_MENU_ITEMS, CardLines, CardRects, SidebarMetrics, SidebarRect, agent_display_name,
    card_lines, icon_glyph,
};
use noa_core::Rgb;
use std::collections::HashSet;

/// Whether an io-thread [`SessionDelta`] targeting a window with the given
/// sidebar eligibility should reach the store (FR-14/AC-16b). Quick-terminal
/// windows are ineligible and must never get a card, so their io-thread-posted
/// `Upsert`/`Bell` are dropped here at the apply boundary — a QT pane shares the
/// app-wide publish gate, so with a sidebar open elsewhere it would otherwise
/// leak a card into every window's sidebar. App-originated `Remove`/`Branch`/
/// `Rename` only ever target real windows, so they pass through unconditionally
/// (and dropping a QT `Remove` would be harmless anyway).
///
/// Only the selected pane in the OS-focused window is already being read.
/// Notifications from its sibling panes must still reach the sidebar.
fn session_delta_should_apply(
    delta: &SessionDelta,
    window_eligible: bool,
    pane_os_focused: bool,
) -> bool {
    match delta {
        SessionDelta::Upsert { .. }
        | SessionDelta::Progress { .. }
        | SessionDelta::AgentStatus { .. }
        | SessionDelta::ProgressComplete { .. }
        | SessionDelta::ProgressError { .. } => window_eligible,
        SessionDelta::Bell { .. } | SessionDelta::Attention { .. } => {
            window_eligible && !pane_os_focused
        }
        SessionDelta::Remove { .. }
        | SessionDelta::Branch { .. }
        | SessionDelta::Rename { .. }
        | SessionDelta::Process { .. }
        | SessionDelta::Metrics { .. } => true,
    }
}

/// Sidebar palette: the shared `crate::chrome` palette (polarity chosen from
/// the terminal theme at startup) so the sidebar and the tab overview stay
/// visually unified. The card faces double as the toolbar `+` button's hover
/// fill, and `fg`/`dim_fg` as its glyph rest/hover tones.
fn chrome() -> crate::chrome::ChromePalette {
    crate::chrome::palette()
}

// Flat card color tuning. The base row mostly follows the resolved terminal
// panel background so it does not read as a separate navy card surface.
const SIDEBAR_CARD_PANEL_BG_MIX: f32 = 0.08;
const SIDEBAR_CARD_SELECTED_BG_MIX: f32 = 0.20;
const SIDEBAR_CARD_HOVER_BG_MIX: f32 = 0.10;
const SIDEBAR_CARD_AUTO_FLASH_ACCENT_MIX: f32 = 0.12;
const SIDEBAR_CARD_ATTENTION_FLASH_MIX: f32 = 0.10;
const SIDEBAR_CARD_PROGRESS_FLASH_MIX: f32 = 0.12;

// Toolbar `+` button chrome (logical px). Borderless: just the `+` glyph at
// rest, with a subtle rounded fill + brighter glyph on hover.
const TOOLBAR_BUTTON_RADIUS: f32 = crate::chrome::RADIUS_SM;
/// The `+` glyph geometry (logical px): each arm's length and the bar thickness.
const TOOLBAR_PLUS_ARM: f32 = 12.0;
const TOOLBAR_PLUS_THICKNESS: f32 = 2.0;

// Seam treatment between the sidebar band and the terminal panes (logical px,
// scaled at draw time): a soft shadow the band casts rightward plus a crisp
// 1px hairline, so the two independently-themed surfaces meet with depth
// instead of a bare color boundary.
const SEAM_SHADOW_WIDTH: f32 = 5.0;
const SEAM_HAIRLINE_WIDTH: f32 = 1.0;

/// Pointer travel (logical px, scaled at use) that promotes a card press to a
/// drag-reorder. Below it a press-then-release stays a plain card-select click.
const SIDEBAR_DRAG_THRESHOLD: f32 = 5.0;

/// Thickness (logical px, scaled) of the drop-indicator line drawn at the
/// insertion gap during an active card drag.
const SIDEBAR_DROP_INDICATOR_H: f32 = 2.0;

// Brand accents for recognized AI agents (agent branding). Truecolor, applied
// to the process row + header whenever the process classifies, busy or idle.
const AGENT_CLAUDE_FG: Rgb = Rgb::new(0xd9, 0x77, 0x57); // Anthropic clay
const AGENT_CODEX_FG: Rgb = Rgb::new(0x10, 0xa3, 0x7f); // OpenAI teal
const AGENT_AGY_FG: Rgb = Rgb::new(0x42, 0x85, 0xf4); // Google blue

/// Text contrast floor for every sidebar ink (WCAG AA body text). The
/// status glyphs and rails reuse the same inks, so they clear the 3:1
/// non-text floor with room to spare.
const SIDEBAR_TEXT_MIN_CONTRAST: f32 = 4.5;

/// Every colour the sidebar draws text, glyphs and markers in, each clamped
/// to [`SIDEBAR_TEXT_MIN_CONTRAST`] against every ground a card can show
/// (the terminal background the static rows sit on, and the resting,
/// hovered and selected fills). The palette's and the brands' fixed hues
/// stay as they are wherever they already read; only the ones a theme makes
/// illegible move toward black or white. `ring` is the selected card's
/// outline: the theme accent at the 3:1 non-text floor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct SidebarInk {
    fg: Rgb,
    dim: Rgb,
    accent: Rgb,
    ring: Rgb,
    blue: Rgb,
    green: Rgb,
    yellow: Rgb,
    red: Rgb,
    claude: Rgb,
    codex: Rgb,
    agy: Rgb,
    rust: Rgb,
    node: Rgb,
    terraform: Rgb,
    go: Rgb,
    python: Rgb,
    git: Rgb,
}

impl SidebarInk {
    fn derive(panel_bg: Rgb, chrome: crate::chrome::ChromePalette) -> Self {
        let grounds = sidebar_card_grounds(panel_bg, chrome);
        let ink = |color| crate::chrome::readable_on(color, &grounds, SIDEBAR_TEXT_MIN_CONTRAST);
        Self {
            fg: ink(chrome.fg),
            dim: ink(chrome.dim_fg),
            accent: ink(chrome.accent),
            ring: noa_render::accent_on(chrome.accent, &grounds),
            blue: ink(chrome.dot_blue),
            green: ink(chrome.dot_green),
            yellow: ink(chrome.dot_yellow),
            red: ink(chrome.dot_red),
            claude: ink(AGENT_CLAUDE_FG),
            codex: ink(AGENT_CODEX_FG),
            agy: ink(AGENT_AGY_FG),
            rust: ink(Rgb::new(0xd9, 0x82, 0x5a)),
            node: ink(Rgb::new(0x6c, 0xc2, 0x4a)),
            terraform: ink(Rgb::new(0x84, 0x4f, 0xba)),
            go: ink(Rgb::new(0x4c, 0xb9, 0xd4)),
            python: ink(Rgb::new(0x5a, 0x9f, 0xd4)),
            git: ink(Rgb::new(0xe0, 0x6c, 0x4e)),
        }
    }

    /// The inks for cards over `panel_bg` under the active chrome palette.
    /// Memoized on both: the sidebar redraws often and its theme rarely
    /// changes, so the contrast search runs once per theme.
    pub(super) fn on(panel_bg: Rgb) -> Self {
        thread_local! {
            static MEMO: std::cell::Cell<Option<(Rgb, crate::chrome::ChromePalette, SidebarInk)>> =
                const { std::cell::Cell::new(None) };
        }
        let chrome = chrome();
        MEMO.with(|memo| match memo.get() {
            Some((bg, palette, ink)) if bg == panel_bg && palette == chrome => ink,
            _ => {
                let ink = Self::derive(panel_bg, chrome);
                memo.set(Some((panel_bg, chrome, ink)));
                ink
            }
        })
    }
}

/// Every ground a card's text can sit on: the terminal background behind a
/// static row, and the resting, hovered and selected card fills.
fn sidebar_card_grounds(panel_bg: Rgb, chrome: crate::chrome::ChromePalette) -> [Rgb; 4] {
    let card = mix_rgb(panel_bg, chrome.card, SIDEBAR_CARD_PANEL_BG_MIX);
    [
        panel_bg,
        card,
        mix_rgb(card, chrome.card_selected, SIDEBAR_CARD_SELECTED_BG_MIX),
        mix_rgb(card, chrome.card_selected, SIDEBAR_CARD_HOVER_BG_MIX),
    ]
}

/// The glyph + accent color + display label for a card's running process. A
/// recognized agent gets its brand glyph/color/name regardless of busy; a
/// generic process keeps the busy/idle dot semantics (green `✳` while running,
/// dim `❯` while idle). Glyphs: `✳` (proven), `◆` for Codex (a hexagon risks
/// tofu), `✦` for agy (a distinct four-point star; `★` is the safe fallback).
fn process_badge(ink: &SidebarInk, kind: AgentKind, process: &str, busy: bool) -> (String, Rgb) {
    match kind {
        AgentKind::ClaudeCode => (
            format!("✳ {}", agent_display_name(AgentKind::ClaudeCode, process)),
            ink.claude,
        ),
        AgentKind::Codex => (
            format!("◆ {}", agent_display_name(AgentKind::Codex, process)),
            ink.codex,
        ),
        AgentKind::Agy => (
            format!("✦ {}", agent_display_name(AgentKind::Agy, process)),
            ink.agy,
        ),
        AgentKind::Generic => {
            let glyph = if busy { "✳" } else { "❯" };
            let fg = if busy { ink.green } else { ink.dim };
            (format!("{glyph} {process}"), fg)
        }
    }
}

/// A project icon's tint (FR-9 mockup parity), so the icon column carries a
/// little color rather than flat gray.
fn icon_color(ink: &SidebarInk, icon: crate::session_store::IconKind) -> Rgb {
    use crate::session_store::IconKind;
    match icon {
        IconKind::Rust => ink.rust,
        IconKind::Node => ink.node,
        IconKind::Terraform => ink.terraform,
        IconKind::Go => ink.go,
        IconKind::Python => ink.python,
        IconKind::Git => ink.git,
        IconKind::Folder => ink.dim,
    }
}

/// Categorical status-rail geometry. The rail deliberately never represents a
/// percentage: `Activity` is segmented, `UnreadBell` is a short notch, and
/// `Attention` is a solid full-height marker. Idle cards have no rail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StatusRailKind {
    Activity,
    UnreadBell,
    Attention,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct StatusRail {
    kind: StatusRailKind,
    color: Rgb,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProgressBarKind {
    Determinate(u8),
    Indeterminate,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ProgressBar {
    kind: ProgressBarKind,
    color: Rgb,
}

fn card_progress_bar(ink: &SidebarInk, card: &SessionCard) -> Option<ProgressBar> {
    use noa_grid::TerminalProgress;
    let progress = card.progress?;
    let (kind, color) = match progress {
        TerminalProgress::Normal(value) => (ProgressBarKind::Determinate(value.get()), ink.blue),
        TerminalProgress::Error(value) => (
            value.map_or(ProgressBarKind::Indeterminate, |value| {
                ProgressBarKind::Determinate(value.get())
            }),
            ink.red,
        ),
        TerminalProgress::Indeterminate => (ProgressBarKind::Indeterminate, ink.blue),
        TerminalProgress::Paused(value) => (
            value.map_or(ProgressBarKind::Indeterminate, |value| {
                ProgressBarKind::Determinate(value.get())
            }),
            ink.yellow,
        ),
    };
    Some(ProgressBar { kind, color })
}

/// The status rail along a card's left edge. Precedence mirrors
/// [`status_dot`]: attention > bell > busy > idle.
fn card_status_rail(ink: &SidebarInk, card: &SessionCard) -> Option<StatusRail> {
    if card.attention || card.agent_needs_attention() {
        return Some(StatusRail {
            kind: StatusRailKind::Attention,
            color: ink.red,
        });
    }
    if card.unread_bell {
        return Some(StatusRail {
            kind: StatusRailKind::UnreadBell,
            color: ink.yellow,
        });
    }
    if card.is_running() {
        return Some(StatusRail {
            kind: StatusRailKind::Activity,
            color: ink.blue,
        });
    }
    None
}

/// Linear mix of two chrome tones (`t` = 0 → `a`, 1 → `b`), for derived states
/// the palette has no dedicated slot for (the card hover face sits between the
/// resting and selected faces).
fn mix_rgb(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let mix = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t).round() as u8;
    Rgb::new(mix(a.r, b.r), mix(a.g, b.g), mix(a.b, b.b))
}

fn sidebar_card_bg(panel_bg: Rgb) -> Rgb {
    mix_rgb(panel_bg, chrome().card, SIDEBAR_CARD_PANEL_BG_MIX)
}

fn sidebar_selected_card_bg(panel_bg: Rgb) -> Rgb {
    mix_rgb(
        sidebar_card_bg(panel_bg),
        chrome().card_selected,
        SIDEBAR_CARD_SELECTED_BG_MIX,
    )
}

fn sidebar_hover_card_bg(panel_bg: Rgb) -> Rgb {
    mix_rgb(
        sidebar_card_bg(panel_bg),
        chrome().card_selected,
        SIDEBAR_CARD_HOVER_BG_MIX,
    )
}

fn sidebar_auto_flash_card_bg(panel_bg: Rgb) -> Rgb {
    mix_rgb(
        sidebar_selected_card_bg(panel_bg),
        chrome().accent,
        SIDEBAR_CARD_AUTO_FLASH_ACCENT_MIX,
    )
}

fn sidebar_attention_flash_card_bg(panel_bg: Rgb, selected: bool) -> Rgb {
    let base = if selected {
        sidebar_selected_card_bg(panel_bg)
    } else {
        sidebar_card_bg(panel_bg)
    };
    mix_rgb(base, chrome().dot_red, SIDEBAR_CARD_ATTENTION_FLASH_MIX)
}

fn sidebar_progress_flash_card_bg(panel_bg: Rgb, selected: bool, kind: ProgressFlashKind) -> Rgb {
    let base = if selected {
        sidebar_selected_card_bg(panel_bg)
    } else {
        sidebar_card_bg(panel_bg)
    };
    let accent = match kind {
        ProgressFlashKind::Success => chrome().dot_green,
        ProgressFlashKind::Error => chrome().dot_red,
    };
    mix_rgb(base, accent, SIDEBAR_CARD_PROGRESS_FLASH_MIX)
}

/// A fixed-slot status indicator with shape and color redundancy. The Nerd Font
/// fallback already bundled by `noa-font` covers these Font Awesome codepoints.
fn status_indicator(ink: &SidebarInk, dot: StatusDot) -> (&'static str, Rgb) {
    match dot {
        StatusDot::Blue => ("\u{f04b}", ink.blue),      // play
        StatusDot::Green => ("\u{f10c}", ink.green),    // circle-o
        StatusDot::Yellow => ("\u{f0f3}", ink.yellow),  // bell
        StatusDot::Red => ("\u{f12a}", ink.red),        // exclamation
        StatusDot::Ended => ("\u{f04d}", ink.dim),      // stop
        StatusDot::EndedUnseen => ("\u{f111}", ink.fg), // circle: not read yet
    }
}

/// The word an ended turn nobody has looked at carries after its state, on
/// the card and in its spoken label. Neutral: it is not a wait.
const UNSEEN_LABEL: &str = "unseen";

/// A card's spoken label (SB-8): the words the card shows, in full.
#[cfg(target_os = "macos")]
fn sidebar_card_ax_label(card: &SessionCard, lines: &CardLines) -> String {
    let program = match card.agent.kind {
        AgentKind::Generic => lines.process.as_str(),
        kind => agent_display_name(kind, &lines.process),
    };
    let state = card
        .agent_status
        .as_ref()
        .map(|status| {
            if card.turn_unseen && status.state == noa_grid::AgentState::Finished {
                format!("{}, {UNSEEN_LABEL}", status.state.label())
            } else {
                status.state.label().to_string()
            }
        })
        .or(card.attention.then(|| ATTENTION_LABEL.to_string()))
        .or(card.unread_bell.then(|| "unread bell".to_string()));
    let detail = card
        .agent_status
        .as_ref()
        .map_or("", |status| status.detail.as_str());
    let program = if card.auto_approve_enabled {
        format!("{program}, auto approve on")
    } else {
        program.to_string()
    };
    crate::macos_sidebar_ax::card_label(
        &lines.name,
        state.as_deref(),
        &program,
        detail,
        &lines.branch,
        &lines.cwd,
    )
}

/// OSC 9/777 means a notification exists, not necessarily that a program is
/// blocked on user input. Keep the label accurate until a dedicated
/// response-required protocol exists.
const ATTENTION_LABEL: &str = "notification";

fn rgb_to_rgba(color: Rgb) -> [f32; 4] {
    [
        color.r as f32 / 255.0,
        color.g as f32 / 255.0,
        color.b as f32 / 255.0,
        1.0,
    ]
}

/// One positioned text run in a synthetic sidebar grid (already converted from
/// the pure layout's pixel rects to cell coordinates). `bg` fills the run's
/// cells (used by the `…` menu popup and selected-card treatment); `None`
/// leaves the underlying background showing. `bold` renders the run's cells in
/// the bold weight (card names).
#[derive(Clone, Debug, PartialEq)]
struct SidebarTextRun {
    col: u16,
    row: u16,
    text: String,
    fg: Rgb,
    bg: Option<Rgb>,
    bold: bool,
}

impl SidebarTextRun {
    fn new(col: u16, row: u16, text: String, fg: Rgb) -> Self {
        Self {
            col,
            row,
            text,
            fg,
            bg: None,
            bold: false,
        }
    }
}

/// One session card's own rounded-card render: its window-space rect, the
/// per-card grid, background color, selection flag, and the text runs in the
/// card's local texture space. Fully-visible cards get one; a partially
/// scrolled card carries a clipping `src_uv`.
#[derive(Clone, Debug, PartialEq)]
struct SidebarCardDraw {
    rect: SidebarRect,
    grid: GridSize,
    bg: Rgb,
    /// Whether `bg` is painted as the card's surface. A resting card is
    /// text-only over the seamless band; the current card, the hovered card
    /// and a card in a bounded arrival/progress cue are filled.
    filled: bool,
    selected: bool,
    /// A pending interaction request (FR-16): non-focused cards get a red ring
    /// and glow, while the focused card keeps its blue focus ring and uses the
    /// red indicator/label for the request state.
    attention: bool,
    /// Categorical status marker along the card's left edge, or `None` for
    /// idle. Its shape, not its filled length, carries the meaning.
    status_rail: Option<StatusRail>,
    /// Actual `OSC 9;4` progress along the card's bottom edge. This is kept
    /// separate from the categorical left rail so percentage and status are
    /// never encoded by the same geometry.
    progress_bar: Option<ProgressBar>,
    runs: Vec<SidebarTextRun>,
    /// Source-UV sub-rect `[u, v, w, h]` for sampling the full-height card
    /// texture. `[0, 0, 1, 1]` for a fully-visible card; a partial (edge-
    /// clipped) drop-target card samples only its visible vertical slice so its
    /// full-height content is not squashed into the clipped `rect`.
    src_uv: [f32; 4],
}

/// The open card `…` menu popup, composited above the cards so a rounded card
/// can never hide it.
#[derive(Clone, Debug, PartialEq)]
struct SidebarMenuDraw {
    rect: SidebarRect,
    grid: GridSize,
    runs: Vec<SidebarTextRun>,
}

/// The full per-frame sidebar draw model. Built with only the store + pure
/// layout (no `Terminal` lock — AC-17). `runs` is the flat dark backdrop
/// (header/toolbar chrome + every card's text) rasterized into the band
/// texture; `cards` are the per-card rounded overlays drawn on top for fully
/// visible cards; `menu` is the optional popup above them all.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct SidebarDrawModel {
    inset: u32,
    height: u32,
    scale: f32,
    /// The scaled height of one card, sizing the per-card scratch texture.
    card_h: u32,
    /// The scaled width of one card (the inset minus the horizontal card
    /// margin on both sides), sizing the per-card scratch texture.
    card_w: u32,
    grid: GridSize,
    runs: Vec<SidebarTextRun>,
    /// The toolbar `+` button: its window-space rect and whether the pointer is
    /// over it. Drawn as its own rounded chrome tile with a geometric `+` glyph
    /// (two centered bars — not a font glyph, which the coarse cell grid can't
    /// center in a small tile) so it reads as a real, hoverable button.
    new_button: SidebarRect,
    new_button_hover: bool,
    cards: Vec<SidebarCardDraw>,
    menu: Option<SidebarMenuDraw>,
    /// The floating copy of the card being drag-reordered, positioned under the
    /// cursor and composited above every static card. `None` unless a drag is
    /// active in this window.
    dragging: Option<SidebarCardDraw>,
    /// The accent drop-indicator line at the insertion gap during an active
    /// drag, or `None`.
    drop_indicator: Option<SidebarRect>,
    /// `background-opacity` (FR: sidebar translucency), applied to the flat
    /// band and card backdrops so they show the macOS blur the same way the
    /// terminal panes do. The divider hairline and the `…` menu popup stay
    /// opaque regardless (crisp seam edge / readable transient overlay).
    background_opacity: f32,
}

/// The `SessionWindowId`s belonging to `target` among `pairs` (spec
/// `sidebar-per-window-sessions` R1/R2): a pure, winit-independent derivation
/// so the sidebar's group-scoping can be unit-tested without a window
/// (AC-10). Native tabs share one `WindowGroupId` but have distinct winit
/// `WindowId`s, so this is what makes sibling tabs' sessions show up
/// together in the sidebar.
fn windows_in_group(
    pairs: impl IntoIterator<Item = (SessionWindowId, WindowGroupId)>,
    target: WindowGroupId,
) -> HashSet<SessionWindowId> {
    pairs
        .into_iter()
        .filter(|(_, group)| *group == target)
        .map(|(window_id, _)| window_id)
        .collect()
}

mod interaction;
mod model;
mod palette;
mod render;
mod state;
mod tabs;

pub(super) use interaction::{PressTaker, press_owes_release};
pub(super) use palette::{
    ScrollThumb, draw_bell_flash, draw_moving_divider, draw_scrollbar_thumbs, draw_tab_bar,
    tab_bar_geometry,
};
pub(super) use tabs::TabHosting;
// The wgpu modal cards are the non-macOS fallback; macOS composites native
// AppKit cards instead (`crate::macos_overlay`).
#[cfg(not(target_os = "macos"))]
pub(super) use palette::{
    context_menu_geometry, draw_command_palette_card, draw_confirm_dialog_card, draw_context_menu,
    draw_process_monitor_card, draw_theme_settings_card, draw_toast_card,
};
pub(super) use render::{SidebarRasterCacheKey, draw_sidebar_band};
