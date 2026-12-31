use std::hash::{Hash, Hasher};

use noa_render::{CommandPaletteSnapshot, OverlayStyle, PaletteRow};

/// Opaque `CGColorRef` for `msg_send!` returns/arguments. The `-CGColor`
/// property returns `^{CGColor=}`, not an object (`@`) — typing it as
/// `*mut AnyObject` trips objc2's debug-mode encoding verification and
/// aborts. Shared with `macos_window.rs`.
#[cfg(target_os = "macos")]
pub(crate) mod cg {
    #[repr(C)]
    pub(crate) struct CGColor {
        _priv: [u8; 0],
    }
    // SAFETY: `CGColor` is a zero-sized opaque marker only ever used behind a
    // raw pointer; the encoding matches CoreGraphics' `CGColorRef`.
    unsafe impl objc2::encode::RefEncode for CGColor {
        const ENCODING_REF: objc2::encode::Encoding =
            objc2::encode::Encoding::Pointer(&objc2::encode::Encoding::Struct("CGColor", &[]));
    }
}

/// Last-synced model hash per overlay kind, stored per window. A `sync_*`
/// call whose model hashes identically is a no-op; `None` means the overlay
/// is currently absent.
#[derive(Default)]
pub(crate) struct NativeOverlayCache {
    pub(crate) palette: Option<u64>,
    pub(crate) theme_settings: Option<u64>,
    pub(crate) process_monitor: Option<u64>,
    pub(crate) confirm: Option<u64>,
    pub(crate) title_prompt: Option<u64>,
    pub(crate) toast: Option<u64>,
    /// The scratch terminal popup's identity badge (kaizen cycle 2) —
    /// distinct from `toast` so a live resize-overlay toast on the popup
    /// (if it were ever resizable) can never collide with this persistent
    /// badge's cache slot.
    pub(crate) scratch_badge: Option<u64>,
    /// Every pane's child-exited bar, as one set.
    pub(crate) child_exited: Option<u64>,
    /// The pane whose child-exited bar the pointer is over; that bar is
    /// hidden so the text under it shows, as in Ghostty.
    pub(crate) child_exited_hovered: Option<crate::split_tree::PaneId>,
    /// Last announced selection label while the command palette is open
    /// (`None` while closed).
    pub(super) palette_ax: Option<Option<String>>,
    /// Last `(mode, selection_label, error)` announced while theme/settings is open
    /// (`None` while closed).
    pub(super) theme_settings_ax: Option<(
        crate::theme_settings::ThemeSettingsMode,
        Option<String>,
        Option<String>,
    )>,
    /// Last selected `(index, process, location)` while process monitor is
    /// open (`None` while closed). Metric ticks keep this identical so they
    /// never spam VoiceOver announcements.
    pub(super) process_monitor_ax: Option<Option<(usize, String, String)>>,
    /// Last `(message, hint)` announced while a confirm dialog is open
    /// (`None` while closed).
    pub(super) confirm_ax: Option<(String, String)>,
    /// Whether the "Set Tab Title" prompt was open on the previous sync.
    pub(super) title_prompt_open: bool,
    /// Debug-only instrumentation (NFR-7/AC-58, mirrors the app-wide
    /// `ChromeTextures::record_rebuild`/`rebuild_count` pattern):
    /// incremented once per real `sync_theme_settings` dispatch to
    /// `imp::rebuild_theme_settings` (an actual `view_fingerprint` change),
    /// never on an idempotent sync. Absent in release builds — it exists
    /// only to be asserted on in tests.
    #[cfg(debug_assertions)]
    theme_settings_rebuild_count: std::sync::atomic::AtomicUsize,
}

impl NativeOverlayCache {
    /// Whether any modal AppKit overlay card is currently mounted on this
    /// window (toast, scratch badge, and child-exited bars are non-modal).
    pub(crate) fn has_modal(&self) -> bool {
        self.palette.is_some()
            || self.theme_settings.is_some()
            || self.process_monitor.is_some()
            || self.confirm.is_some()
            || self.title_prompt.is_some()
    }

    #[cfg(debug_assertions)]
    pub(crate) fn record_theme_settings_rebuild(&self) {
        self.theme_settings_rebuild_count
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    /// Not yet read outside tests — mirrors `ChromeTextures::rebuild_count`,
    /// which carries the same note (a future GUI-integrated assertion can
    /// read this live).
    #[cfg(debug_assertions)]
    #[allow(dead_code)]
    pub(crate) fn theme_settings_rebuild_count(&self) -> usize {
        self.theme_settings_rebuild_count
            .load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// Accessibility notification plan emitted by a modal overlay sync step.
/// Computed purely from previous vs. current modal state so every open,
/// close, focus-transfer, and selection-announcement transition is
/// unit-testable headlessly without an AppKit window.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ModalAxActions {
    /// Move VoiceOver / AX focus to the modal root
    /// (`NSAccessibilityFocusedUIElementChangedNotification`).
    pub(crate) focus_modal: bool,
    /// Notify AX clients that the window's overlay layout changed
    /// (`NSAccessibilityLayoutChangedNotification`).
    pub(crate) layout_changed: bool,
    /// Request a VoiceOver announcement: `(text, high_priority)`.
    pub(crate) announcement: Option<(String, bool)>,
}

/// Format an item's accessible row label / selection announcement as
/// `"{title}, {hint}"` when a non-empty hint or value is present, else
/// `"{title}"`.
pub(crate) fn format_ax_item(title: &str, hint: Option<&str>) -> String {
    match hint.map(str::trim).filter(|h| !h.is_empty()) {
        Some(hint) => format!("{title}, {hint}"),
        None => title.to_string(),
    }
}

/// Format a modal dialog's open announcement from its primary message/title
/// and optional key-hint line.
pub(crate) fn format_dialog_announcement(message: &str, hint: &str) -> String {
    let message = message.trim();
    let hint = hint.trim();
    if hint.is_empty() {
        message.to_string()
    } else if message.is_empty() {
        hint.to_string()
    } else if message.ends_with(['.', '?', '!']) {
        format!("{message} {hint}")
    } else {
        format!("{message}. {hint}")
    }
}

/// Accessible label for a theme row in the Theme picker: the name, then
/// "Current" for the theme Esc returns to and "Favorite" for a starred one.
pub(crate) fn theme_row_ax_label(name: &str, favorite: bool, current: bool) -> String {
    let mut label = name.to_string();
    if current {
        label.push_str(", Current");
    }
    if favorite {
        label.push_str(", Favorite");
    }
    label
}

/// Accessible label for a settings row: its name and value, then every
/// state the row shows beside the value — unsaved, refused, or fixed by
/// Glassmorphism — so VoiceOver hears what the eye sees.
pub(crate) fn settings_row_ax_label(row: &SettingsRowView) -> String {
    let mut label = format_ax_item(&row.label, Some(&row.value));
    if row.invalid {
        label.push_str(", invalid, will not be saved");
    } else if row.touched {
        label.push_str(", unsaved");
    }
    if row.glass_managed {
        label.push_str(", ");
        label.push_str(crate::theme_settings::GLASS_MANAGED_NOTE);
    }
    label
}

/// Accessible label for a row in the Process Monitor table.
pub(crate) fn process_monitor_row_ax_label(row: &ProcessMonitorRowView) -> String {
    format_ax_item(
        &row.process,
        (!row.location.is_empty()).then_some(row.location.as_str()),
    )
}

/// The currently selected palette entry formatted as `"{title}, {hint}"` (or
/// `"{title}"` without a hint), or `None` when no entry is selected.
pub(crate) fn palette_selected_ax_label(snap: &CommandPaletteSnapshot) -> Option<String> {
    match snap.rows.get(snap.selected)? {
        PaletteRow::Entry { title, hint, .. } => Some(format_ax_item(title, hint.as_deref())),
        PaletteRow::Header { .. } => None,
    }
}

/// The currently selected theme or settings row formatted for VoiceOver
/// selection announcements.
pub(crate) fn theme_settings_selected_ax_label(vm: &ThemeSettingsViewModel) -> Option<String> {
    match vm.mode {
        crate::theme_settings::ThemeSettingsMode::Theme => vm
            .themes
            .iter()
            .find(|row| row.highlighted)
            .map(|row| theme_row_ax_label(&row.name, row.favorite, row.current)),
        crate::theme_settings::ThemeSettingsMode::Settings => {
            vm.settings_visible.iter().copied().find_map(|idx| {
                let row = vm.rows.get(idx)?;
                row.selected.then(|| settings_row_ax_label(row))
            })
        }
    }
}

/// Key legend under the "Set Tab Title" prompt's input row (tab-title
/// REQ-TTL-3's empty-clears affordance). Shared with the non-macOS fallback
/// card in `app.rs`.
pub(crate) const TITLE_PROMPT_HINT: &str = "Enter to set \u{b7} Empty clears \u{b7} Esc to cancel";

/// Card metrics (points) shared by the AppKit card builders (`imp/appkit.rs`)
/// and the IME caret anchors below, so the candidate window and the drawn
/// input row can't drift apart.
pub(crate) const PALETTE_WIDTH: f64 = 560.0;
pub(crate) const QUERY_ROW_H: f64 = 44.0;
pub(crate) const CARD_PAD_H: f64 = 16.0;
pub(crate) const ENTRY_ROW_H: f64 = 26.0;
pub(crate) const HEADER_ROW_H: f64 = 24.0;
pub(crate) const LIST_PAD_V: f64 = 6.0;
/// The palette's key legend row under the list (PAL-7).
pub(crate) const PALETTE_FOOTER_H: f64 = 26.0;
/// Maximum visible list rows, including headers.
const PALETTE_CAPACITY: usize = 12;
pub(crate) const TITLE_PROMPT_WIDTH: f64 = 420.0;
pub(crate) const TITLE_PROMPT_H: f64 = 104.0;
pub(crate) const THEME_SETTINGS_WIDTH: f64 = 660.0;
/// Mean advance of the 15pt system font the input rows use — an estimate
/// (the labels are proportional), good enough to put the candidate window
/// at the end of the typed text rather than at its start.
const INPUT_FONT_ADVANCE: f64 = 8.3;
const INPUT_ROW_H: f64 = 20.0;

/// A caret rectangle in points, relative to the pane rect's origin (the
/// cards are laid out inside the focused pane's frame).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CaretPt {
    pub(crate) x: f64,
    pub(crate) y: f64,
    pub(crate) w: f64,
    pub(crate) h: f64,
}

/// Card placement and visible rows shared by native drawing and IME.
pub(crate) struct PaletteCardLayout {
    pub(crate) card_w: f64,
    pub(crate) card_h: f64,
    pub(crate) card_x: f64,
    pub(crate) card_top: f64,
    pub(crate) offset: usize,
    pub(crate) shown: usize,
}

impl PaletteCardLayout {
    pub(crate) fn new(pane: PaneRectPt, snapshot: &CommandPaletteSnapshot) -> Self {
        let capacity = (((pane.h - 24.0 - QUERY_ROW_H - 1.0 - LIST_PAD_V * 2.0 - PALETTE_FOOTER_H)
            / ENTRY_ROW_H) as usize)
            .clamp(3, PALETTE_CAPACITY);
        let (offset, shown) =
            overlay_scroll_window(snapshot.rows.len(), snapshot.selected, capacity);
        let visible = &snapshot.rows[offset..offset + shown];
        let list_h = if visible.is_empty() {
            36.0
        } else {
            visible
                .iter()
                .map(|row| match row {
                    PaletteRow::Header { .. } => HEADER_ROW_H,
                    PaletteRow::Entry { .. } => ENTRY_ROW_H,
                })
                .sum::<f64>()
                + LIST_PAD_V * 2.0
        };
        let card_w = palette_card_width(pane.w);
        let card_h = (QUERY_ROW_H + 1.0 + list_h + PALETTE_FOOTER_H).min(pane.h - 24.0);
        Self {
            card_w,
            card_h,
            card_x: ((pane.w - card_w) / 2.0).max(0.0),
            card_top: (pane.h * 0.14).min(pane.h - card_h).max(8.0),
            offset,
            shown,
        }
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn palette_has_room(
    pane: PaneRectPt,
    snapshot: &CommandPaletteSnapshot,
    title_w: f64,
) -> bool {
    let layout = PaletteCardLayout::new(pane, snapshot);
    let rows_h = snapshot.rows.len() as f64 * ENTRY_ROW_H + LIST_PAD_V * 2.0;
    layout.shown == snapshot.rows.len()
        && layout.card_h >= QUERY_ROW_H + 1.0 + rows_h + PALETTE_FOOTER_H
        && title_w <= layout.card_w - CARD_PAD_H * 2.0
}

// Never wider than the pane less an 8pt margin each side, so a
// narrow pane does not push the card over its neighbours (PAL-5).
fn palette_card_width(pane_w: f64) -> f64 {
    PALETTE_WIDTH
        .min(pane_w - 32.0)
        .max(280.0)
        .min((pane_w - 16.0).max(0.0))
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn palette_columns(pane_w: f64) -> usize {
    const WIDE_CHARACTER_ADVANCE: f64 = 10.5;
    ((palette_card_width(pane_w) - CARD_PAD_H * 2.0) / WIDE_CHARACTER_ADVANCE).max(1.0) as usize
}

/// The palette query row's caret after `query_chars` characters, including
/// the remote endpoint field, which uses the same card.
pub(crate) fn palette_query_caret(
    pane: PaneRectPt,
    snapshot: &CommandPaletteSnapshot,
    query_chars: usize,
) -> CaretPt {
    let layout = PaletteCardLayout::new(pane, snapshot);
    CaretPt {
        x: layout.card_x + CARD_PAD_H + 22.0 + query_chars as f64 * INPUT_FONT_ADVANCE,
        y: layout.card_top + 13.0,
        w: 1.0,
        h: INPUT_ROW_H,
    }
}

/// The "Set Tab Title" prompt's caret: its input row is centred, so the
/// caret sits half the text's width right of the card's centre line.
pub(crate) fn title_prompt_caret(pane: PaneRectPt, input_chars: usize) -> CaretPt {
    let card_w = TITLE_PROMPT_WIDTH.min(pane.w - 32.0).max(240.0);
    let card_x = (pane.w - card_w) / 2.0;
    let card_top = (pane.h * 0.30).min(pane.h - TITLE_PROMPT_H);
    CaretPt {
        x: card_x + card_w / 2.0 + input_chars as f64 * INPUT_FONT_ADVANCE / 2.0,
        y: card_top + 40.0,
        w: 1.0,
        h: INPUT_ROW_H,
    }
}

/// The search/filter field uses the same content-driven card height as the
/// native builder, including filtered/empty lists and the Settings mode.
pub(crate) fn theme_settings_caret(
    pane: PaneRectPt,
    state: &crate::theme_settings::ThemeSettings,
) -> CaretPt {
    use crate::theme_settings::ThemeSettingsMode;
    let card_w = theme_settings_card_w(pane.w);
    let settings_total = state.settings_list().len();
    let layout = ThemeSettingsLayout::new(
        pane.h,
        state.mode(),
        state.filtered_len().min(THEME_LIST_ROWS),
        settings_total,
        state.commit_error().is_some(),
    );
    let card_x = (pane.w - card_w) / 2.0;
    let card_top = (pane.h - layout.card_h) / 2.0;
    let input_top = match state.mode() {
        ThemeSettingsMode::Theme => THEME_FILTER_TOP,
        ThemeSettingsMode::Settings => SETTINGS_SEARCH_TOP,
    };
    CaretPt {
        x: card_x + 20.0,
        y: card_top + input_top,
        w: 1.0,
        h: SETTINGS_SEARCH_H,
    }
}

/// A pane rectangle in AppKit points, top-left origin relative to the
/// window's content view (i.e. physical px / scale factor).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PaneRectPt {
    pub(crate) x: f64,
    pub(crate) y: f64,
    pub(crate) w: f64,
    pub(crate) h: f64,
}

impl PaneRectPt {
    pub(crate) fn from_px(x: u32, y: u32, w: u32, h: u32, scale: f64) -> Self {
        PaneRectPt {
            x: x as f64 / scale,
            y: y as f64 / scale,
            w: w as f64 / scale,
            h: h as f64 / scale,
        }
    }

    pub(crate) fn hash_into(&self, hasher: &mut impl Hasher) {
        self.x.to_bits().hash(hasher);
        self.y.to_bits().hash(hasher);
        self.w.to_bits().hash(hasher);
        self.h.to_bits().hash(hasher);
    }
}

/// One pane's failed-launch bar (Ghostty 1.4.0's `ChildExitedMessageBar` at
/// its error level): full pane width along its bottom edge, the text centered
/// on one line.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ChildExitedBar {
    pub(crate) rect: PaneRectPt,
    pub(crate) font_size: f64,
    pub(crate) text: String,
    /// Char indices drawn bold.
    pub(crate) bold: std::ops::Range<usize>,
}

impl ChildExitedBar {
    /// Ghostty's padding: 8 points across, 4 above and below the text.
    pub(crate) const PAD_H: f64 = 8.0;
    pub(crate) const PAD_V: f64 = 4.0;

    /// The bar for a pane at `pane` (points) whose cells are `cell_h`
    /// points tall. Ghostty sizes the font at 80% of a cell, at most 30.
    pub(crate) fn new(
        pane: PaneRectPt,
        cell_h: f64,
        text: String,
        bold: std::ops::Range<usize>,
    ) -> Self {
        let font_size = (cell_h * 0.8).min(30.0);
        let h = Self::line_h(font_size) + 2.0 * Self::PAD_V;
        Self {
            rect: PaneRectPt {
                x: pane.x,
                y: pane.y + pane.h - h,
                w: pane.w,
                h,
            },
            font_size,
            text,
            bold,
        }
    }

    /// One line of the system font at `font_size`.
    pub(crate) fn line_h(font_size: f64) -> f64 {
        (font_size * 1.25).ceil()
    }

    /// Whether the point (`x`, `y`) in window points falls on the bar.
    pub(crate) fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.rect.x
            && x < self.rect.x + self.rect.w
            && y >= self.rect.y
            && y < self.rect.y + self.rect.h
    }

    fn hash_into(&self, hasher: &mut impl Hasher) {
        self.rect.hash_into(hasher);
        self.font_size.to_bits().hash(hasher);
        self.text.hash(hasher);
        self.bold.hash(hasher);
    }
}

/// The fingerprint `sync_child_exited_bars` compares; `None` for no bars.
pub(crate) fn child_exited_bars_hash(bars: &[ChildExitedBar]) -> Option<u64> {
    if bars.is_empty() {
        return None;
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for bar in bars {
        bar.hash_into(&mut hasher);
    }
    Some(hasher.finish())
}

/// Theme-derived colors for the native overlays, resolved from the same
/// [`OverlayStyle`] the wgpu cards use so the two paths share one visual
/// language (and the preview theme keeps working).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct OverlayColors {
    pub(crate) surface_fg: [f32; 4],
    pub(crate) muted: [f32; 4],
    pub(crate) accent: [f32; 4],
    pub(crate) danger: [f32; 4],
    pub(crate) selected_bg: [f32; 4],
    pub(crate) surface_bg: [f32; 4],
    pub(crate) border: [f32; 4],
}

impl OverlayColors {
    pub(crate) fn from_style(style: &OverlayStyle, danger: noa_core::Rgb) -> Self {
        OverlayColors {
            surface_fg: style.surface_fg(),
            muted: style.muted_fg(),
            accent: style.accent(),
            danger: [
                danger.r as f32 / 255.0,
                danger.g as f32 / 255.0,
                danger.b as f32 / 255.0,
                1.0,
            ],
            selected_bg: style.selected_bg(),
            surface_bg: style.surface_bg(),
            border: style.border(),
        }
    }

    /// Whether the theme surface is dark — picks the vibrant appearance for
    /// the blur material so it harmonizes with the terminal theme.
    pub(crate) fn is_dark(&self) -> bool {
        let [r, g, b, _] = self.surface_bg;
        0.2126 * r + 0.7152 * g + 0.0722 * b < 0.5
    }

    pub(crate) fn hash_into(&self, hasher: &mut impl Hasher) {
        for c in [
            self.surface_fg,
            self.muted,
            self.accent,
            self.danger,
            self.selected_bg,
            self.surface_bg,
            self.border,
        ] {
            for v in c {
                v.to_bits().hash(hasher);
            }
        }
    }

    /// R-10: the WCAG 2.x contrast ratio between two `[f32; 4]` RGBA colors
    /// (order-independent — always `lighter / darker`). A pure algebraic
    /// check over already-resolved theme colors, no external crate: this is
    /// a regression guard that the selected-row background/foreground and
    /// accent/surface pairs stay legible if either token's *source* ever
    /// changes, not a new tokenization (both call sites already go through
    /// theme-derived tokens — `colors.selected_bg`/`accent:
    /// Rgb`/`colors.surface_bg` — per the code audit in
    /// `settings-panel-enrichment.md`'s R-10 section). Only exercised by
    /// its own regression tests today (mirrors the `restart_note`/
    /// `opaque_at_startup` `#[allow(dead_code)]` precedent elsewhere in
    /// this crate) — no production call site needs it yet.
    #[allow(dead_code)]
    pub(crate) fn contrast_ratio(a: [f32; 4], b: [f32; 4]) -> f32 {
        fn relative_luminance([r, g, b, _]: [f32; 4]) -> f32 {
            fn channel(c: f32) -> f32 {
                if c <= 0.03928 {
                    c / 12.92
                } else {
                    ((c + 0.055) / 1.055).powf(2.4)
                }
            }
            0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b)
        }
        let la = relative_luminance(a);
        let lb = relative_luminance(b);
        let (lighter, darker) = if la > lb { (la, lb) } else { (lb, la) };
        (lighter + 0.05) / (darker + 0.05)
    }
}

/// How a transient toast is drawn and spoken (OVL-1).
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub(crate) enum ToastTone {
    /// The live `cols × rows` resize readout: neutral, never announced
    /// (it changes every drag frame).
    Readout,
    /// A confirmation such as the post-save Undo toast: neutral, announced.
    Notice,
    /// A failure: danger ink behind a "⚠", announced at high priority.
    Error,
}

impl ToastTone {
    /// The text as drawn and spoken — a failure leads with "⚠" so it is not
    /// told apart by colour alone.
    pub(crate) fn display_text(self, text: &str) -> String {
        match self {
            ToastTone::Error => format!("\u{26a0} {text}"),
            ToastTone::Readout | ToastTone::Notice => text.to_string(),
        }
    }
}

/// The widest a toast may be inside a `bounds_w`-point window: 16pt clear of
/// each edge, so a long message wraps instead of running off-window.
pub(crate) fn toast_max_width(bounds_w: f64) -> f64 {
    (bounds_w - 32.0).max(72.0)
}

/// Windowing shared with the wgpu path's policy: show up to `capacity` rows,
/// keeping `selected` centered once the list overflows. Returns
/// `(offset, shown)`.
pub(crate) fn overlay_scroll_window(
    len: usize,
    selected: usize,
    capacity: usize,
) -> (usize, usize) {
    if len <= capacity {
        return (0, len);
    }
    let offset = selected.saturating_sub(capacity / 2).min(len - capacity);
    (offset, capacity)
}

/// One settings row's display data (R-1/R-3/R-6): label, current value, the
/// always-visible [`crate::theme_settings::Liveness`] badge and
/// [`crate::theme_settings::RestartReason`] note (independent signals, R-3),
/// and whether this row is the currently selected/highlighted one.
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub(crate) struct SettingsRowView {
    pub(crate) label: String,
    pub(crate) value: String,
    pub(crate) liveness: crate::theme_settings::Liveness,
    pub(crate) restart_reason: crate::theme_settings::RestartReason,
    pub(crate) selected: bool,
    /// The value is being typed into (head-truncated so the caret shows).
    pub(crate) editing: bool,
    /// Save would write this row (SET-2's unsaved mark).
    pub(crate) touched: bool,
    /// Save refuses this value (SET-4).
    pub(crate) invalid: bool,
    /// `glassmorphism` sets this row; ← / → do nothing (SET-10).
    pub(crate) glass_managed: bool,
}

/// One Theme-picker row.
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub(crate) struct ThemeRowView {
    pub(crate) name: String,
    pub(crate) highlighted: bool,
    pub(crate) favorite: bool,
    /// The theme the overlay opened with — what Esc returns to.
    pub(crate) current: bool,
}

/// R-33: one representative sample text row, colors resolved to `u8` RGB
/// triples like `ansi_swatches`/`semantic_swatches` already are (the
/// established "native model stores plain RGB, not `noa_core::Rgb`"
/// convention in this struct).
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub(crate) struct SampleLineModel {
    /// (text, fg) runs, all on `bg`.
    pub(crate) spans: Vec<(String, (u8, u8, u8))>,
    pub(crate) bg: (u8, u8, u8),
}

/// A plain-data description of the theme-settings card, mirroring
/// `theme_settings_overlay_text` (the wgpu path) so the two renderings show
/// the same content. Structured instead of ANSI so the native layer can lay
/// out real labels/swatches.
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub(crate) struct ThemeSettingsViewModel {
    /// Which overlay this is — "Theme" picker or "Settings" rows. The
    /// picker fields (`filter`/`themes`/`*_swatches`) are only meaningful
    /// (and only rendered) in [`crate::theme_settings::ThemeSettingsMode::Theme`];
    /// `rows`/`settings_*` only in `Settings`.
    pub(crate) mode: crate::theme_settings::ThemeSettingsMode,
    pub(crate) badge: Option<&'static str>,
    pub(crate) theme_section_focused: bool,
    pub(crate) filter: String,
    /// R-26: `"{n} / {m}"` / `"No matches"` — [`crate::theme_settings::match_count_label`].
    pub(crate) match_count: String,
    /// R-30: the All/Dark/Light chip row, one segment `active`.
    pub(crate) attribute_segments: [crate::theme_settings::AttributeChipSegment; 3],
    /// R-30: the attribute chip's local `⌃D cycle` hint text.
    pub(crate) attribute_hint: &'static str,
    /// R-29: the favorites chip's full label (already carries its `⌃⇧F`
    /// local hint — [`crate::theme_settings::favorites_chip_label`]).
    pub(crate) favorites_chip: &'static str,
    pub(crate) favorites_only: bool,
    /// Windowed theme list.
    pub(crate) themes: Vec<ThemeRowView>,
    /// ANSI 16 sample swatches (rgb), in palette order.
    pub(crate) ansi_swatches: Vec<(u8, u8, u8)>,
    /// Semantic swatches (fg/bg/cursor/selection), in order.
    pub(crate) semantic_swatches: Vec<(u8, u8, u8)>,
    pub(crate) show_truecolor_ramp: bool,
    /// R-33: 3 representative sample text rows.
    pub(crate) sample_lines: Vec<SampleLineModel>,
    /// R-27: `("Contrast 4.8:1", false)` or the low-contrast warning form —
    /// [`crate::theme_settings::contrast_label`].
    pub(crate) contrast: Option<(String, bool)>,
    pub(crate) settings_focused: bool,
    /// Every settings row, in `SettingsRowKind::ALL` order (not the search
    /// filter's order — see [`Self::settings_visible`] for which of these to
    /// actually show right now).
    pub(crate) rows: Vec<SettingsRowView>,
    /// Indices into [`Self::rows`] currently shown: every row in `ALL` order
    /// while search is inactive, or the R-5 fuzzy-filtered subset (best
    /// match first) while it is.
    pub(crate) settings_visible: Vec<usize>,
    pub(crate) settings_items: Vec<crate::theme_settings::SettingsListItem>,
    /// R-5: whether the row-search modal sub-state is active.
    pub(crate) search_active: bool,
    pub(crate) search_query: String,
    /// R-6: the highlighted row's description — the selected row's, or
    /// while searching the search highlight's (empty when nothing matches).
    pub(crate) selected_description: &'static str,
    /// R-7/C-5: whether the post-Reset highlight is still showing.
    pub(crate) reset_flash: bool,
    /// The footer's key hints; optional ones drop first when narrow.
    pub(crate) footer: Vec<crate::theme_settings::FooterHintLine>,
    /// A failed or refused save, drawn on its own wrapping band above the
    /// footer in the danger tone (SET-4/SET-6) — never in place of it.
    pub(crate) error: Option<String>,
    /// The title row's pending-edit count, `None` with nothing unsaved.
    pub(crate) unsaved: Option<String>,
}

impl ThemeSettingsViewModel {
    /// Every footer hint on one line, as announced to VoiceOver.
    pub(crate) fn footer_line(&self) -> String {
        self.footer
            .iter()
            .map(|hint| format!("{} {}", hint.key, hint.action))
            .collect::<Vec<_>>()
            .join("   ")
    }
}

/// Rows the theme list shows at once in the native card.
const THEME_LIST_ROWS: usize = 8;

pub(crate) const THEME_FILTER_TOP: f64 = 64.0;
pub(crate) const THEME_LIST_TOP: f64 = 106.0;
pub(crate) const THEME_ROW_H: f64 = 24.0;
pub(crate) const SETTINGS_TOP: f64 = 66.0;
pub(crate) const SETTINGS_ROW_H: f64 = 23.0;
pub(crate) const SETTINGS_FOOTER_H: f64 = 34.0;
/// Two 12pt lines: a description is wrapped, not cut (SET-8).
pub(crate) const SETTINGS_DESCRIPTION_H: f64 = 34.0;
/// A failed or refused save's own band above the footer: up to four 12pt
/// lines, the widgets' alert-band depth, so an OS error is not cut (SET-6).
pub(crate) const SETTINGS_ERROR_H: f64 = 68.0;
/// Below this card width the Theme card drops its sample column and the
/// Settings card its apply-timing column, so names and values keep the room
/// (SET-1). The terminal itself still previews the highlighted theme, and
/// the selected row's timing moves into its description line.
pub(crate) const THEME_SETTINGS_NARROW_W: f64 = 480.0;
pub(crate) const SETTINGS_SEARCH_H: f64 = 16.0;
pub(crate) const SETTINGS_SEARCH_TOP: f64 = 46.0;

pub(crate) struct ThemeSettingsLayout {
    pub(crate) list_rows: usize,
    pub(crate) settings_rows: usize,
    pub(crate) card_h: f64,
}

impl ThemeSettingsLayout {
    /// `has_error` reserves [`SETTINGS_ERROR_H`] above the footer; the list
    /// gives up rows for it — down to one when the window is that short —
    /// rather than the card outgrowing the area it is centred in.
    pub(crate) fn new(
        area_h: f64,
        mode: crate::theme_settings::ThemeSettingsMode,
        theme_rows: usize,
        settings_total: usize,
        has_error: bool,
    ) -> Self {
        use crate::theme_settings::ThemeSettingsMode;
        let avail = (area_h - 24.0).max(240.0);
        let error_h = if has_error { SETTINGS_ERROR_H } else { 0.0 };
        let floor = if has_error { 1 } else { 3 };
        match mode {
            ThemeSettingsMode::Theme => {
                let needed = |rows: usize| {
                    THEME_LIST_TOP + rows as f64 * THEME_ROW_H + error_h + SETTINGS_FOOTER_H
                };
                let mut list_rows = theme_rows.max(1);
                while needed(list_rows) > avail && list_rows > floor {
                    list_rows -= 1;
                }
                Self {
                    list_rows,
                    settings_rows: 0,
                    card_h: needed(list_rows).min(avail),
                }
            }
            ThemeSettingsMode::Settings => {
                let (mut settings_rows, _) = settings_rows_budget(
                    settings_total,
                    avail,
                    SETTINGS_TOP,
                    SETTINGS_ROW_H,
                    SETTINGS_FOOTER_H + error_h,
                    SETTINGS_DESCRIPTION_H,
                );
                let needed = |rows: usize| {
                    SETTINGS_TOP
                        + rows as f64 * SETTINGS_ROW_H
                        + SETTINGS_FOOTER_H
                        + error_h
                        + SETTINGS_DESCRIPTION_H
                };
                while needed(settings_rows) > avail && settings_rows > floor {
                    settings_rows -= 1;
                }
                Self {
                    list_rows: 0,
                    settings_rows,
                    card_h: needed(settings_rows).min(avail),
                }
            }
        }
    }
}

/// The theme/settings card's width inside an area `area_w` points wide:
/// the full 660pt card when it fits with a 16pt margin each side, else
/// the area minus that margin — never wider than the area itself.
pub(crate) fn theme_settings_card_w(area_w: f64) -> f64 {
    THEME_SETTINGS_WIDTH
        .min(area_w - 32.0)
        .max(240.0)
        .min(area_w)
}

/// One Settings row's column geometry at a card `card_w` points wide
/// (x values relative to the card). At full width this is D-2's fixed
/// layout (label 20+170, badge 172+70, value from 250); narrower cards
/// shrink the name column first, and below [`THEME_SETTINGS_NARROW_W`] the
/// apply-timing badge column gives way (`badge` is `None`) so a value
/// keeps at least a third of the card (SET-1).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SettingsColumns {
    pub(crate) label_x: f64,
    pub(crate) label_w: f64,
    /// `(x, w)` of the right-aligned apply-timing badge, when shown.
    pub(crate) badge: Option<(f64, f64)>,
    pub(crate) value_x: f64,
    pub(crate) value_w: f64,
}

/// Room each Settings row keeps at its right for the scroll cue.
pub(crate) const SETTINGS_CUE_W: f64 = 16.0;

pub(crate) fn settings_columns(card_w: f64) -> SettingsColumns {
    const PAD: f64 = 20.0;
    const FULL_W: f64 = 560.0;
    const BADGE_W: f64 = 70.0;
    let (label_w, badge, value_x) = if card_w >= FULL_W {
        (170.0, Some((172.0, BADGE_W)), PAD + 230.0)
    } else if card_w >= THEME_SETTINGS_NARROW_W {
        let label_w = card_w * 0.26;
        let badge_x = PAD + label_w + 2.0;
        (label_w, Some((badge_x, BADGE_W)), badge_x + BADGE_W + 8.0)
    } else {
        let label_w = (card_w * 0.36).clamp(96.0, 170.0);
        (label_w, None, PAD + label_w + 8.0)
    };
    SettingsColumns {
        label_x: PAD,
        label_w,
        badge,
        value_x,
        value_w: (card_w - PAD - SETTINGS_CUE_W - value_x).max(0.0),
    }
}

pub(crate) fn theme_settings_view_model(
    state: &crate::theme_settings::ThemeSettings,
) -> ThemeSettingsViewModel {
    use crate::theme_settings::{
        ATTRIBUTE_CHIP_HINT, Section, SettingsRowKind, Swatch, attribute_chip_segments,
        contrast_label, favorites_chip_label, footer_hint_list, sample_lines, sample_swatches,
        settings_row_display_value, unsaved_label,
    };

    let total = state.filtered_len();
    let highlighted = state.highlighted_index();
    let (offset, shown) = overlay_scroll_window(total, highlighted, THEME_LIST_ROWS);
    let themes = (offset..offset + shown)
        .filter_map(|idx| {
            state.filtered_entry(idx).map(|(name, _)| ThemeRowView {
                name: name.to_string(),
                highlighted: idx == highlighted,
                favorite: state.is_favorite(name),
                current: name == state.current_theme_name(),
            })
        })
        .collect();

    let mut ansi_swatches = Vec::new();
    let mut semantic_swatches = Vec::new();
    let mut show_truecolor_ramp = false;
    let mut sample_line_models = Vec::new();
    let mut contrast = None;
    if let Some(theme_def) = state.highlighted_theme_name().and_then(noa_theme::resolve) {
        for swatch in sample_swatches(theme_def) {
            match swatch {
                Swatch::Ansi(_, color) => ansi_swatches.push((color.r, color.g, color.b)),
                Swatch::Foreground(color)
                | Swatch::Background(color)
                | Swatch::Cursor(color)
                | Swatch::Selection(color) => {
                    semantic_swatches.push((color.r, color.g, color.b));
                }
                Swatch::Truecolor(_) => show_truecolor_ramp = true,
            }
        }
        sample_line_models = sample_lines(theme_def)
            .into_iter()
            .map(|line| SampleLineModel {
                spans: line
                    .spans
                    .into_iter()
                    .map(|span| (span.text.to_string(), (span.fg.r, span.fg.g, span.fg.b)))
                    .collect(),
                bg: (line.bg.r, line.bg.g, line.bg.b),
            })
            .collect();
        contrast = Some(contrast_label(theme_def.default_fg, theme_def.default_bg));
    }

    // R-5: while search is active, the highlighted row (a `settings_filtered`
    // index) is the visually "selected" one instead of `selected_row` (which
    // only updates on confirm, Addendum B) — both converge to the same
    // `SettingsRowKind::ALL` index space so `SettingsRowView::selected` stays
    // a single flag regardless of which mode is driving it.
    let search_active = state.settings_search_active();
    let highlighted_all_index = if search_active {
        state.settings_filtered_row_index(state.settings_highlighted_index())
    } else {
        Some(state.selected_row())
    };

    let rows: Vec<SettingsRowView> = SettingsRowKind::ALL
        .iter()
        .enumerate()
        .map(|(idx, kind)| {
            let editing = !search_active
                && idx == state.selected_row()
                && state.section() == Section::SettingsRows;
            SettingsRowView {
                label: kind.label().to_string(),
                value: settings_row_display_value(*kind, &state.rows()[idx].draft, editing),
                liveness: state.liveness(*kind),
                restart_reason: state.restart_reason(*kind),
                selected: Some(idx) == highlighted_all_index,
                editing,
                touched: state.row_touched(*kind),
                invalid: state.row_is_invalid(*kind),
                glass_managed: state.row_is_glass_managed(*kind),
            }
        })
        .collect();

    let settings_visible: Vec<usize> = if search_active {
        (0..state.settings_filtered_len())
            .filter_map(|i| state.settings_filtered_row_index(i))
            .collect()
    } else {
        (0..SettingsRowKind::COUNT).collect()
    };

    let settings_items = state.settings_list();
    let selected_description =
        highlighted_all_index.map_or("", |idx| SettingsRowKind::ALL[idx].description());

    let unsaved = state.unsaved_count();
    let footer = footer_hint_list(state.mode(), search_active, unsaved, state.can_save());

    ThemeSettingsViewModel {
        mode: state.mode(),
        badge: state
            .badge_visible()
            .then_some("Chrome/tabs update on Save"),
        theme_section_focused: state.section() == Section::ThemePicker,
        filter: state.filter().to_string(),
        match_count: crate::theme_settings::match_count_label(highlighted, total),
        attribute_segments: attribute_chip_segments(state.attribute_filter()),
        attribute_hint: ATTRIBUTE_CHIP_HINT,
        favorites_chip: favorites_chip_label(state.favorites_only()),
        favorites_only: state.favorites_only(),
        themes,
        ansi_swatches,
        semantic_swatches,
        show_truecolor_ramp,
        sample_lines: sample_line_models,
        contrast,
        settings_focused: state.section() == Section::SettingsRows,
        rows,
        settings_visible,
        settings_items,
        search_active,
        search_query: state.settings_filter().to_string(),
        selected_description,
        reset_flash: state.reset_flash_active(std::time::Instant::now()),
        footer,
        error: state.commit_error().map(str::to_string),
        unsaved: unsaved_label(unsaved),
    }
}

/// Settings-mode row-shrink policy (Addendum D-3/FM-04): how many rows fit
/// `avail` height once the footer and the always-on description line are
/// reserved — the same floor-of-3 degradation the pre-existing Theme-mode
/// list policy uses, extended to account for R-6's fixed description line so
/// the shrink loop re-solves with it included. Returns
/// `(row_count, card_height)`.
pub(crate) fn settings_rows_budget(
    total_rows: usize,
    avail: f64,
    settings_top: f64,
    row_h: f64,
    footer_h: f64,
    description_h: f64,
) -> (usize, f64) {
    let needed = |rows: usize| settings_top + rows as f64 * row_h + footer_h + description_h;
    let mut rows = total_rows.max(1);
    while needed(rows) > avail && rows > 3 {
        rows -= 1;
    }
    (rows, needed(rows).min(avail))
}

/// One process-monitor row's plain-data display strings (panel-metrics-view
/// FR-3), already formatted through `process_monitor`'s pure formatters —
/// the native layer only lays labels out, it never re-derives a value.
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub(crate) struct ProcessMonitorRowView {
    pub(crate) process: String,
    pub(crate) cpu: String,
    pub(crate) mem: String,
    pub(crate) proc_count: String,
    pub(crate) elapsed: String,
    pub(crate) location: String,
    pub(crate) selected: bool,
}

/// A plain-data description of the process-monitor card (panel-metrics-view),
/// mirroring `ThemeSettingsViewModel` — structured instead of ANSI so the
/// native layer can lay out real columns.
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub(crate) struct ProcessMonitorViewModel {
    pub(crate) sort_label: &'static str,
    pub(crate) rows: Vec<ProcessMonitorRowView>,
}

/// Rows the native card shows at once, matching the wgpu path's card height
/// budget closely enough for the two renderings to look equivalent.
const PROCESS_MONITOR_LIST_ROWS: usize = 10;

pub(crate) fn process_monitor_view_model(
    monitor: &crate::process_monitor::ProcessMonitor,
) -> ProcessMonitorViewModel {
    use crate::process_monitor::{
        format_cpu, format_elapsed, format_mem, format_proc_count, format_process, sort_label,
    };

    let now = std::time::SystemTime::now();
    let (offset, shown) = overlay_scroll_window(
        monitor.rows().len(),
        monitor.selected(),
        PROCESS_MONITOR_LIST_ROWS,
    );
    let rows = monitor.rows()[offset..offset + shown]
        .iter()
        .enumerate()
        .map(|(i, row)| ProcessMonitorRowView {
            process: format_process(row.process.as_deref()).to_string(),
            cpu: format_cpu(row.cpu_permille),
            mem: format_mem(row.mem_bytes),
            proc_count: format_proc_count(row.proc_count),
            elapsed: format_elapsed(row.started_at, now),
            location: row.location.clone(),
            selected: offset + i == monitor.selected(),
        })
        .collect();
    ProcessMonitorViewModel {
        sort_label: sort_label(monitor.sort()),
        rows,
    }
}

/// Narrowest a process monitor column is still drawn at.
const PROCESS_MONITOR_MIN_COLUMN_W: f64 = 40.0;

/// The width a process monitor column at `x`, `w` wide, is drawn at on a
/// card with `available` points of row: cut to what is left, or `None` when
/// less than [`PROCESS_MONITOR_MIN_COLUMN_W`] is, so no column runs past
/// the card.
pub(crate) fn process_monitor_column_width(x: f64, w: f64, available: f64) -> Option<f64> {
    let room = available - x;
    (room >= PROCESS_MONITOR_MIN_COLUMN_W.min(w)).then(|| w.min(room))
}

/// Where the confirm card's wrapped message and key hint sit (points, from
/// the card's top) and how tall the card is: the message on as many lines
/// as it needs, the hint below it, the card growing to hold both — up to
/// what the pane leaves, where the message gives way first and the hint
/// keeps its place.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ConfirmCardGeometry {
    pub(crate) card_h: f64,
    pub(crate) message_top: f64,
    pub(crate) message_h: f64,
    pub(crate) hint_top: f64,
    pub(crate) hint_h: f64,
}

impl ConfirmCardGeometry {
    const TOP: f64 = 18.0;
    const GAP: f64 = 12.0;
    const BOTTOM: f64 = 21.0;
    const MESSAGE_LINE: f64 = 18.0;
    const HINT_LINE: f64 = 15.0;

    /// For a message `message_h` and a hint `hint_h` points tall once
    /// wrapped, in a pane `pane_h` points tall (the card keeps 16pt clear
    /// above and below). One line of each gives the 84pt card it always was.
    pub(crate) fn new(message_h: f64, hint_h: f64, pane_h: f64) -> Self {
        let hint_h = hint_h.max(Self::HINT_LINE);
        let chrome = Self::TOP + Self::GAP + hint_h + Self::BOTTOM;
        let room = (pane_h - 32.0 - chrome).max(Self::MESSAGE_LINE);
        let message_h = message_h.max(Self::MESSAGE_LINE).min(room);
        let hint_top = Self::TOP + message_h + Self::GAP;
        Self {
            card_h: hint_top + hint_h + Self::BOTTOM,
            message_top: Self::TOP,
            message_h,
            hint_top,
            hint_h,
        }
    }
}

#[cfg(test)]
mod tests {
    // A 360pt pane leaves the process monitor card 296pt of row: the
    // columns past it are dropped, the one it cuts into is narrowed, and no
    // column ends past the card.
    #[test]
    fn process_monitor_columns_stay_inside_a_narrow_card() {
        let available = 328.0 - 32.0;
        let columns = [
            (0.0, 150.0),
            (150.0, 60.0),
            (210.0, 80.0),
            (290.0, 40.0),
            (330.0, 80.0),
            (410.0, 180.0),
        ];
        let shown: Vec<(f64, f64)> = columns
            .iter()
            .filter_map(|&(x, w)| {
                super::process_monitor_column_width(x, w, available).map(|w| (x, w))
            })
            .collect();
        assert_eq!(shown.len(), 3, "{shown:?}");
        assert!(shown.iter().all(|(x, w)| x + w <= available), "{shown:?}");
        assert_eq!(
            super::process_monitor_column_width(410.0, 180.0, 800.0 - 32.0),
            Some(180.0)
        );
    }

    // The confirm card grows with its wrapped message instead of cutting
    // it at the right; one line each keeps the 84pt card; a pane too short
    // for every line squeezes the message, never the key hint.
    #[test]
    fn the_confirm_card_grows_with_a_wrapped_message() {
        let one = super::ConfirmCardGeometry::new(17.0, 15.0, 600.0);
        assert_eq!(one.card_h, 84.0);
        assert_eq!((one.message_top, one.hint_top), (18.0, 48.0));
        let three = super::ConfirmCardGeometry::new(54.0, 15.0, 600.0);
        assert_eq!(three.card_h, 84.0 + 36.0);
        assert!(three.hint_top >= three.message_top + 54.0);
        let squeezed = super::ConfirmCardGeometry::new(400.0, 30.0, 200.0);
        assert!(squeezed.card_h <= 200.0 - 32.0, "{squeezed:?}");
        assert_eq!(squeezed.hint_h, 30.0);
    }

    use super::*;

    // R-10: the selected-row background/foreground pair stays legible (WCAG
    // AA Large Text floor, 3.0:1) for a real theme fixture — the same
    // "3024 Day" fixture `theme_settings/tests.rs` already uses. Not
    // exhaustive across every theme (Out-of-scope per R-10's spec text); a
    // regression guard against `selected_bg`/`surface_fg` ever silently
    // degrading to a low-contrast hardcoded value.
    //
    // `accent` holds the same floor: `OverlayStyle::accent()` is the theme's
    // UI accent clamped to 3.0:1 against `surface_bg` (`noa_render::accent_on`).
    #[test]
    fn selected_row_and_accent_colors_meet_the_contrast_floor_for_a_real_theme() {
        let theme = crate::theme::resolve_theme(Some("3024 Day"));
        let style = noa_render::OverlayStyle::from_theme(&theme);
        let colors =
            OverlayColors::from_style(&style, crate::chrome::overlay_danger(&theme, &style));

        const WCAG_AA_LARGE_TEXT_FLOOR: f32 = 3.0;
        let selected_contrast =
            OverlayColors::contrast_ratio(colors.selected_bg, colors.surface_fg);
        assert!(
            selected_contrast >= WCAG_AA_LARGE_TEXT_FLOOR,
            "selected_bg vs surface_fg contrast {selected_contrast} is below the {WCAG_AA_LARGE_TEXT_FLOOR}:1 floor"
        );

        const ACCENT_CONTRAST_FLOOR: f32 = WCAG_AA_LARGE_TEXT_FLOOR;
        let accent_contrast = OverlayColors::contrast_ratio(colors.accent, colors.surface_bg);
        assert!(
            accent_contrast >= ACCENT_CONTRAST_FLOOR,
            "accent vs surface_bg contrast {accent_contrast} is below the {ACCENT_CONTRAST_FLOOR}:1 floor"
        );
    }

    // The contrast function itself, pinned against known extremes —
    // black-on-white is the WCAG-canonical 21:1 maximum, and identical
    // colors are always exactly 1:1 (zero contrast).
    #[test]
    fn contrast_ratio_matches_known_wcag_extremes() {
        let black = [0.0, 0.0, 0.0, 1.0];
        let white = [1.0, 1.0, 1.0, 1.0];
        assert!((OverlayColors::contrast_ratio(black, white) - 21.0).abs() < 0.01);
        assert!((OverlayColors::contrast_ratio(black, black) - 1.0).abs() < 0.01);
        // Order-independent.
        assert_eq!(
            OverlayColors::contrast_ratio(black, white),
            OverlayColors::contrast_ratio(white, black)
        );
    }

    // FM-04: at the smallest supported pane, the floor-of-3 row budget must
    // still fit `avail` with the description line included — the AppKit
    // card's `avail` floor is 240.0 (`(pane.h - 24.0).max(240.0)`), so this
    // proves the shrink loop never needs the "drop the description before
    // violating the row floor" fallback D-3 describes.
    #[test]
    fn settings_rows_budget_floor_of_three_fits_smallest_pane_with_search() {
        let avail = 240.0_f64;

        let (rows, height) = settings_rows_budget(
            3,
            avail,
            SETTINGS_TOP,
            SETTINGS_ROW_H,
            SETTINGS_FOOTER_H,
            SETTINGS_DESCRIPTION_H,
        );
        assert_eq!(rows, 3);
        assert!(height <= avail, "needed(3) must fit avail");
        const {
            assert!(
                SETTINGS_SEARCH_TOP + SETTINGS_SEARCH_H <= SETTINGS_TOP,
                "the search line sits above the first row, not inside the budget"
            )
        };
        let layout = ThemeSettingsLayout::new(
            avail + 24.0,
            crate::theme_settings::ThemeSettingsMode::Settings,
            0,
            3,
            false,
        );
        assert_eq!((layout.settings_rows, layout.card_h), (rows, height));
    }

    // SET-1: the card is sized from the pane area beside the sidebar, and
    // at every width rule 1 names (a 360pt split or a 720pt window with the
    // 360pt sidebar) a value keeps at least a third of the card; the full
    // card keeps D-2's absolute layout.
    #[test]
    fn settings_columns_keep_values_readable_at_narrow_widths() {
        let full = settings_columns(theme_settings_card_w(1200.0));
        assert_eq!((full.label_x, full.label_w), (20.0, 170.0));
        assert_eq!(full.badge, Some((172.0, 70.0)));
        assert_eq!(full.value_x, 250.0);
        for area_w in [360.0, 400.0, 512.0, 600.0, 720.0] {
            let card_w = theme_settings_card_w(area_w);
            assert!(card_w <= area_w, "{area_w}: card {card_w}");
            let columns = settings_columns(card_w);
            assert!(
                columns.value_w >= card_w / 3.0,
                "{area_w}: value column {} of {card_w}",
                columns.value_w
            );
            assert!(columns.value_x + columns.value_w <= card_w);
            if let Some((badge_x, badge_w)) = columns.badge {
                // The right-aligned "ON LAUNCH" (64pt at 9.5pt semibold)
                // starts after the longest label (144pt) or its cut.
                let badge_text_x = badge_x + badge_w - 64.0;
                assert!(badge_text_x >= columns.label_x + columns.label_w.min(144.0));
                assert!(badge_x + badge_w <= columns.value_x);
            } else {
                assert!(card_w < THEME_SETTINGS_NARROW_W);
            }
        }
    }

    // SET-6: an error band is reserved without the card outgrowing its area
    // — the list gives up rows instead, down to one in a short window.
    #[test]
    fn an_error_band_fits_by_shrinking_the_list() {
        use crate::theme_settings::ThemeSettingsMode;
        for mode in [ThemeSettingsMode::Theme, ThemeSettingsMode::Settings] {
            for area_h in [264.0, 400.0, 800.0] {
                let plain = ThemeSettingsLayout::new(area_h, mode, 8, 40, false);
                let error = ThemeSettingsLayout::new(area_h, mode, 8, 40, true);
                let avail = (area_h - 24.0_f64).max(240.0);
                assert!(error.card_h <= avail, "{mode:?} {area_h}: {}", error.card_h);
                let rows = |layout: &ThemeSettingsLayout| match mode {
                    ThemeSettingsMode::Theme => layout.list_rows,
                    ThemeSettingsMode::Settings => layout.settings_rows,
                };
                assert!(rows(&error) >= 1 && rows(&error) <= rows(&plain));
                let needed = match mode {
                    ThemeSettingsMode::Theme => {
                        THEME_LIST_TOP
                            + rows(&error) as f64 * THEME_ROW_H
                            + SETTINGS_ERROR_H
                            + SETTINGS_FOOTER_H
                    }
                    ThemeSettingsMode::Settings => {
                        SETTINGS_TOP
                            + rows(&error) as f64 * SETTINGS_ROW_H
                            + SETTINGS_ERROR_H
                            + SETTINGS_FOOTER_H
                            + SETTINGS_DESCRIPTION_H
                    }
                };
                assert_eq!(error.card_h, needed, "{mode:?} {area_h}");
            }
        }
    }

    // OVL-1: a failure toast leads with a glyph (not colour alone) and no
    // toast is wider than the window less a 16pt margin each side.
    #[test]
    fn error_toasts_carry_a_glyph_and_toasts_fit_the_window() {
        assert_eq!(ToastTone::Error.display_text("boom"), "\u{26a0} boom");
        assert_eq!(ToastTone::Notice.display_text("saved"), "saved");
        assert_eq!(ToastTone::Readout.display_text("80 × 24"), "80 × 24");
        assert_eq!(toast_max_width(720.0), 688.0);
        assert!(toast_max_width(40.0) >= 72.0);
    }

    #[test]
    fn settings_rows_budget_shrinks_to_floor_of_three_when_too_small() {
        let (rows, height) = settings_rows_budget(16, 100.0, 66.0, 23.0, 34.0, 19.0);
        assert_eq!(rows, 3, "never shrinks below the floor of 3 rows");
        assert!(height <= 100.0f64.max(240.0));
    }

    #[test]
    fn settings_rows_budget_shows_every_row_when_it_fits() {
        let (rows, _) = settings_rows_budget(16, 1000.0, 66.0, 23.0, 34.0, 19.0);
        assert_eq!(rows, 16);
    }

    // Radar edge case: the two tests above only exercise the shrink loop's
    // extremes (fits everything, or bottoms out at the floor of 3). This
    // pins a middle value — the AppKit floor pane (240.0) —
    // to prove the decrement loop actually converges to the row count that
    // fits, rather than always landing on one of the two extremes.
    #[test]
    fn settings_rows_budget_shrinks_partially_to_the_row_count_that_fits() {
        let (rows, height) = settings_rows_budget(16, 240.0, 66.0, 23.0, 34.0, 19.0);
        assert_eq!(
            rows, 5,
            "must land strictly between the floor (3) and the full count (16)"
        );
        assert!(height <= 240.0);
    }
}
