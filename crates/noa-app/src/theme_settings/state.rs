use noa_config::ConfigKeyword as _;
use std::collections::HashSet;
use std::hash::{Hash, Hasher};
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use noa_config::{
    BackgroundImageFit, BackgroundImagePosition, CursorShape, GlassLevel, MacosOptionAsAlt,
    MacosTitlebarStyle, ScrollbackPersist, TabBarPosition,
};
use noa_core::{CursorAnimation, UnfocusedCursorStyle};

use crate::command_palette::fuzzy_match;
use crate::debounce::Debouncer;

use super::{
    Attribute, Liveness, RestartReason, RevertValues, RowDraft, RowEffect, Section,
    SettingsListItem, SettingsRow, SettingsRowKind, ThemePairContext, ThemeSettingsCarryover,
    ThemeSettingsInit, ThemeSettingsMode, TokenCopyStatus, attribute_of,
    rows::{color_row_text, color_text_is_valid, settings_list_items, with_color_row_text},
};

/// The color-row values ←→ steps through: unset, then Ghostty's two cell
/// keywords. A typed color sits outside the cycle until ←→ moves it on.
const CURSOR_COLOR_PRESETS: [&str; 3] = ["", "cell-foreground", "cell-background"];

/// The injectable config-writer seam [`ThemeSettings::commit`] takes
/// (R-12/AC-8/AC-23): production passes a thin closure over
/// [`noa_config::write_config_updates`]; tests pass a spy or a
/// failure-injecting closure.
pub(crate) type ConfigWriteFn<'a, T> = dyn FnMut(&Path, &[(String, String)]) -> io::Result<T> + 'a;

/// ~150ms debounce window for font-size (R-9/AC-6): a burst of ←→ presses or
/// digit keystrokes fires once, `apply_runtime_font_size` runs on the final
/// value.
const FONT_SIZE_DEBOUNCE_WINDOW: std::time::Duration = std::time::Duration::from_millis(150);

/// R-32/FM-07: wheel/trackpad delta magnitude needed to move
/// [`ThemeSettings::apply_wheel`]'s highlight/selection by one row — its
/// own dedicated constant, deliberately not
/// `crate::session_overview::WHEEL_PAGE_THRESHOLD` (that one paginates a
/// whole grid of Overview tiles per crossing; this steps a single list row).
pub(crate) const WHEEL_ROW_THRESHOLD: f32 = 40.0;

/// Font-size step per ←→ press. Mirrors the coarser `cmd+=`/`cmd+-` step
/// (`app/helpers.rs`'s runtime font actions use whole points); this row uses
/// a finer half-point step per the SHAPE table.
const FONT_SIZE_STEP: f32 = 0.5;
/// Local mirror of `app::helpers::{MIN,MAX}_RUNTIME_FONT_SIZE` — the pure
/// module can't reach that `pub(super)` constant across the `app` privacy
/// boundary (see the module doc on the file split). Harmless if it ever
/// drifts: `App::apply_runtime_font_size` re-clamps with the real constants
/// before touching the font, so this only bounds the *draft* value shown in
/// the row while editing.
const FONT_SIZE_MIN: f32 = 6.0;
const FONT_SIZE_MAX: f32 = 96.0;

/// R-7/C-5: how long the post-Reset row highlight flashes — the only
/// misfire-detection cue for a confirmation-free reset.
const RESET_FLASH_DURATION: std::time::Duration = std::time::Duration::from_millis(220);

/// Background-opacity step per ←→ press (SHAPE table: `0.0–1.0 step 0.05`).
const OPACITY_STEP: f32 = 0.05;
/// Background-image-opacity step per ←→ press.
const BACKGROUND_IMAGE_OPACITY_STEP: f32 = 0.05;
/// Background-image-interval step per ←→ press, in seconds.
const BACKGROUND_IMAGE_INTERVAL_STEP_SECS: u64 = 5;
/// Background-blur-radius step per ←→ press, and its config-documented cap
/// (`noa-config`'s `background_blur_radius` doc comment: `0..=64`).
const BLUR_STEP: i32 = 1;
const BLUR_MAX: u16 = 64;
/// Window-padding step per ←→ press (both x and y move together — a single
/// row adjusts uniform padding; see [`ThemeSettings::adjust`]'s doc for why).
const WINDOW_PADDING_STEP: f32 = 1.0;
/// Sidebar preview line count step per ←→ press.
const SIDEBAR_PREVIEW_LINES_STEP: i32 = 1;
/// Sidebar width step per ←→ press, in points. Bounds are
/// `noa_config::MIN_SIDEBAR_WIDTH`/`MAX_SIDEBAR_WIDTH` directly, so they
/// never drift from the config-layer validation.
const SIDEBAR_WIDTH_STEP: f32 = 10.0;
/// Sidebar tab row height step per ←→ press, in points. Bounds are
/// `noa_config::MIN_SIDEBAR_TAB_HEIGHT`/`MAX_SIDEBAR_TAB_HEIGHT` directly, so
/// they never drift from the config-layer validation.
const SIDEBAR_TAB_HEIGHT_STEP: f32 = 2.0;
/// Sidebar font size step per ←→ press, in points. Bounds are
/// `noa_config::MIN_SIDEBAR_FONT_SIZE`/`MAX_SIDEBAR_FONT_SIZE` directly, so
/// they never drift from the config-layer validation.
const SIDEBAR_FONT_SIZE_STEP: f32 = 0.5;
/// Quick terminal height fraction step per ←→ press.
const QUICK_TERMINAL_SIZE_STEP: f32 = 0.05;
const QUICK_TERMINAL_SIZE_MIN: f32 = 0.1;
const QUICK_TERMINAL_SIZE_MAX: f32 = 1.0;
/// Scratch terminal cols/rows step per ←→ press (moved together, like
/// `WindowPadding`'s x/y — one row, one gesture) and a pragmatic UI range;
/// `noa-config` itself only requires both sides positive.
const SCRATCH_TERMINAL_COLS_STEP: i32 = 5;
const SCRATCH_TERMINAL_ROWS_STEP: i32 = 1;
const SCRATCH_TERMINAL_COLS_MIN: u16 = 10;
const SCRATCH_TERMINAL_COLS_MAX: u16 = 500;
const SCRATCH_TERMINAL_ROWS_MIN: u16 = 5;
const SCRATCH_TERMINAL_ROWS_MAX: u16 = 200;

/// R-9: `scrollback-limit` step per ←→ press (1 MB), and a pragmatic UI
/// ceiling (`noa-config` itself has no documented maximum — this only
/// bounds how far repeated presses can push the *draft*, matching
/// `FONT_SIZE_MIN`/`MAX`'s "bounds the draft only" role).
const SCROLLBACK_LIMIT_STEP: usize = 1_000_000;
const SCROLLBACK_LIMIT_MAX: usize = 1_000_000_000;
/// `minimum-contrast` step per ←→ press, over its documented `1.0..=21.0`
/// WCAG ratio range (`noa_config::parser::values::parse_minimum_contrast`).
const MINIMUM_CONTRAST_STEP: f32 = 1.0;
const MINIMUM_CONTRAST_MIN: f32 = 1.0;
const MINIMUM_CONTRAST_MAX: f32 = 21.0;

/// `server-port` step per ←→ press, clamped to the documented valid TCP
/// range (`noa_config`'s `server_port` doc comment excludes the reserved
/// `0..1024` range).
const SERVER_PORT_STEP: i32 = 1;
const SERVER_PORT_MIN: u16 = 1024;
const SERVER_PORT_MAX: u16 = 65535;
/// `server-scopes` cycle presets, in ←→ order. `control`, `input`, and the
/// raw Client Mode `attach` scope are independently additive over `read`;
/// keeping the four non-attach presets first preserves the familiar cycle
/// before exposing the four explicit attach grants.
const SERVER_SCOPES_PRESETS: [&str; 8] = [
    "read",
    "read,control",
    "read,input",
    "read,control,input",
    "read,attach",
    "read,control,attach",
    "read,input,attach",
    "read,control,input,attach",
];
/// `server-bind` cycle presets, in ←→ order (v2 LAN opt-in): loopback-only
/// (the default) and `0.0.0.0` (all interfaces, LAN-exposed).
const SERVER_BIND_PRESETS: [&str; 2] = ["127.0.0.1", "0.0.0.0"];

/// One theme catalog match: an index into `noa_theme::THEMES` plus the fuzzy
/// match char positions (for highlight rendering), reusing
/// [`crate::command_palette::fuzzy_match`] rather than a second matcher.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ThemeMatch {
    index: usize,
    positions: Vec<usize>,
}

/// R-28: one fuzzy match of a font-family query against
/// `available_font_families` — [`ThemeSettings::filter_font_families`]'s
/// result type, the `FontFamily` row's analog of [`ThemeMatch`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FontMatch {
    pub(crate) name: String,
    pub(crate) positions: Vec<usize>,
}

/// The open theme-settings overlay's editable state (R-2..R-11, R-16). Holds
/// no window/GPU binding of its own — that lives in the `App`-side session,
/// mirroring [`crate::command_palette::CommandPalette`].
///
/// `Clone` exists so `App`'s `ThemeSettingsSession.state` can wrap this in an
/// `Arc` (settings-panel-enrichment R-4): `App::redraw` snapshots it out
/// early with `Arc::clone` (a refcount bump, not a deep copy of the
/// catalog-sized `filtered` list) instead of holding a live borrow of
/// `App::theme_settings` across the redraw's later `&mut self` calls, and
/// every mutating method is reached through `Arc::make_mut`, which only
/// actually invokes this `Clone` impl on the rare turn a render snapshot is
/// still alive when a mutation lands (verified never to allocate on the
/// steady-state redraw path by
/// `app::state::theme_settings_session_tests::consecutive_redraw_snapshots_share_the_same_allocation`,
/// AC-9/NFR-1). On top of that, `filtered`/`available_font_families` are
/// themselves `Arc`-wrapped (ADR-1/R-19/AC-25) so even that rare copy-on-write
/// clone never deep-copies the catalog-sized match list — it shares the same
/// allocation via a refcount bump, the same zero-copy effect a dedicated
/// render-payload type would have had, without a second type or a second set
/// of accessors for the two draw paths to agree on.
#[derive(Clone)]
pub(crate) struct ThemeSettings {
    mode: ThemeSettingsMode,
    section: Section,
    filter: String,
    /// `Arc`-wrapped (ADR-1): always replaced wholesale on a real recompute
    /// (`recompute_filtered`/`refilter`), never mutated in place — so
    /// `Arc::as_ptr` identity doubles as an O(1) "did the result set
    /// change" signal for [`Self::view_fingerprint`] (ADR-2).
    filtered: Arc<Vec<ThemeMatch>>,
    /// Index into `filtered`, meaningless (and unused) while `filtered` is
    /// empty (AC-16: the picker stays empty without resetting anything).
    highlighted: usize,
    /// R-6: becomes `true` the first time the highlight actually changes
    /// (navigation or a non-empty-result filter edit) — opening the overlay
    /// previews nothing until then. Also feeds [`Self::badge_visible`].
    highlight_moved: bool,
    selected_row: usize,
    rows: [SettingsRow; SettingsRowKind::COUNT],
    /// The `BackgroundOpacity` / `BackgroundBlurRadius` rows exactly as they
    /// stood when `glassmorphism` was switched on in this session and took
    /// them over. `None` until that happens (and again once they are handed
    /// back), so a session that merely *opened* under glassmorphism has
    /// nothing to restore. See [`Self::snap_glass_managed_rows`] /
    /// [`Self::restore_glass_managed_rows`].
    pre_glass_rows: Option<(SettingsRow, SettingsRow)>,
    snapshot: RevertValues,
    font_size_debounce: Debouncer<f32>,
    /// Accumulates digit keystrokes typed directly into the focused
    /// font-size row (R-2's "数値行は直接入力も可"); reset whenever
    /// navigation leaves the row. `None` between edits.
    font_size_digits: Option<String>,
    /// Text-entry buffer for `background-image`. `None` means the first typed
    /// printable character replaces the current path; after that, text appends.
    background_image_text: Option<String>,
    /// R-28: fuzzy-search query buffer for the focused `FontFamily` row —
    /// each edit resolves [`Self::filter_font_families`] and, on a match,
    /// sets the row's draft to the best result (touched). `None` between
    /// edits, reset on navigation like `font_size_digits`/
    /// `background_image_text`.
    font_family_query: Option<String>,
    /// Text-entry buffer for `scratch-terminal-key` (kaizen item 3) — same
    /// append-only shape as `background_image_text`.
    scratch_terminal_key_text: Option<String>,
    /// Text-entry buffer for the color rows (`CursorColor`, `CursorText`,
    /// `CursorColorUnfocused`) — same append-only shape as
    /// `background_image_text`; only the selected row is ever being typed.
    cursor_color_text: Option<String>,
    /// R-11 gate: set once at open from the opacity at that moment. A
    /// window can't transition opaque<->transparent at runtime, so this
    /// never changes for the life of one overlay session.
    opaque_at_startup: bool,
    /// `Arc`-wrapped for the same reason as `filtered` (ADR-1) — this list
    /// never changes after `open()`, so every clone would otherwise
    /// duplicate it for nothing.
    available_font_families: Arc<Vec<String>>,
    /// R-12/AC-23: set by a failed [`Self::commit`] write, rendered as a
    /// one-line error in the existing overlay text style. `None` normally,
    /// and on every successful [`Self::commit`] (a stale error from an
    /// earlier failed attempt must not survive a later success).
    commit_error: Option<String>,
    /// R-5: whether the `Section::SettingsRows` modal sub-state (Tab
    /// gesture) currently owns ↑↓/text input for row search instead of the
    /// normal row navigation/edit paths. Only ever `true` in
    /// [`ThemeSettingsMode::Settings`] sessions — Theme mode's Tab stays the
    /// existing `toggle_section` no-op (never routes here).
    settings_search_active: bool,
    settings_filter: String,
    /// Indices into `SettingsRowKind::ALL`/`rows`, best match first —
    /// mirrors `filtered`/`ThemeMatch` for the theme picker, minus the match
    /// positions (row labels are short enough not to need highlight spans).
    settings_filtered: Vec<usize>,
    /// Index into `settings_filtered` — a separate index space from
    /// `selected_row` (Addendum D-3/FM-02), never itself an index into
    /// `SettingsRowKind::ALL`.
    settings_highlight: usize,
    /// `selected_row` at the moment search was entered — restored on a
    /// Tab-exit-without-confirming (Addendum B: Tab exits search restoring
    /// the pre-search selection; only Enter confirms the highlighted row).
    settings_pre_search_selected: usize,
    /// R-7/C-5: brief post-Reset highlight deadline, the only misfire
    /// detection cue for a confirmation-free destructive-ish action. `App`
    /// polls this on its existing theme-settings timer tick and clears it
    /// (with a redraw) once elapsed; rendering only needs to know whether
    /// `now < deadline`.
    reset_flash_until: Option<Instant>,
    /// R-34/ADR-4: `Some` when the config's `theme` directive is a
    /// `light:X,dark:Y` pair — see [`ThemePairContext`]. Read only by
    /// [`Self::commit_updates`]; never mutated after `open()`.
    theme_pair: Option<ThemePairContext>,
    /// R-29/ADR-5: the App-owned favorites set, mirrored in here read-only
    /// — this session never mutates the store itself (`App::commit`-style
    /// commit-only-writer pattern); a `⌃F` toggle round-trips through
    /// `App` (which persists it) and comes back via [`Self::set_favorites`].
    /// Never consulted by [`Self::commit_updates`] (AC-40).
    favorites: Arc<HashSet<String>>,
    /// Bumped by [`Self::set_favorites`] on every real change — part of
    /// [`Self::view_fingerprint`] since the `Arc` pointer alone can't tell
    /// "the *set* changed" apart from "a fresh clone of the same contents"
    /// the way `filtered`'s all-or-nothing replacement does.
    favorites_epoch: u64,
    /// R-29 (⌃⇧F): the "show only favorites" *view* filter — narrows
    /// `filtered` alongside the fuzzy text query; never touches
    /// `commit_updates()` (AC-40).
    favorites_only: bool,
    /// R-30 (⌃D): the light/dark attribute view filter — same "narrows
    /// `filtered`, never reaches `commit_updates()`" contract as
    /// `favorites_only`.
    attribute_filter: Option<Attribute>,
    /// R-32: sub-threshold wheel/trackpad delta accumulated since the last
    /// row step — see [`Self::apply_wheel`].
    wheel_accum: f32,
}

impl ThemeSettings {
    /// Open the overlay: theme picker focused, filter empty (full 574-entry
    /// catalog shown), the picker's initial highlight on the currently
    /// active theme (SHAPE), every settings row seeded from `init`'s live
    /// values with `touched = false`.
    pub(crate) fn open(init: ThemeSettingsInit) -> Self {
        let (snapshot, rows, opaque_at_startup, pre_glass_rows) = match &init.carryover {
            // R-25/FM-04: a Tab reopen carries the whole-editing-task
            // snapshot/rows/opacity-gate forward untouched rather than
            // re-deriving them from `init`'s live values — see
            // `ThemeSettingsCarryover`'s doc comment for why. The glass
            // restore point travels with the rows for the same reason: the
            // rows arrive already snapped, so a rebuilt restore point would
            // capture the glass pair instead of the user's own values.
            Some(carry) => (
                carry.snapshot.clone(),
                carry.rows.clone(),
                carry.opaque_at_startup,
                carry.pre_glass_rows.clone(),
            ),
            None => (
                RevertValues {
                    ember_idle_after_secs: init.ember_idle_after_secs,
                    theme_name: init.current_theme.clone(),
                    font_size: init.font_size,
                    cursor_style: init.cursor_style,
                    background_opacity: init.background_opacity,
                    background_blur_radius: init.background_blur_radius,
                    configured_background_opacity: init.configured_background_opacity,
                    configured_background_blur_radius: init.configured_background_blur_radius,
                    sidebar_preview_lines: init.sidebar_preview_lines,
                    sidebar_width: init.sidebar_width,
                    sidebar_tab_height: init.sidebar_tab_height,
                    sidebar_font_size: init.sidebar_font_size,
                    font_family: init.font_family.clone(),
                },
                std::array::from_fn(|i| SettingsRow {
                    draft: initial_row_draft(SettingsRowKind::ALL[i], &init),
                    touched: false,
                }),
                !init.window_created_transparent,
                // A fresh session has nothing to restore: `glassmorphism`
                // has not been switched on *within* it yet.
                None,
            ),
        };
        let filter = init
            .carryover
            .as_ref()
            .map(|carry| carry.filter.clone())
            .unwrap_or_default();
        let selected_row = init
            .carryover
            .as_ref()
            .map(|carry| carry.selected_row.min(SettingsRowKind::COUNT - 1))
            .unwrap_or(0);
        let mut settings = ThemeSettings {
            mode: init.mode,
            section: init.mode.fixed_section(),
            filter,
            filtered: Arc::new(Vec::new()),
            highlighted: 0,
            highlight_moved: false,
            selected_row,
            rows,
            pre_glass_rows,
            snapshot,
            font_size_debounce: Debouncer::new(FONT_SIZE_DEBOUNCE_WINDOW),
            font_size_digits: None,
            background_image_text: None,
            font_family_query: None,
            scratch_terminal_key_text: None,
            cursor_color_text: None,
            opaque_at_startup,
            available_font_families: Arc::new(init.available_font_families),
            commit_error: None,
            settings_search_active: false,
            settings_filter: String::new(),
            settings_filtered: Vec::new(),
            settings_highlight: 0,
            settings_pre_search_selected: 0,
            reset_flash_until: None,
            theme_pair: init.theme_pair,
            favorites: init.favorites,
            favorites_epoch: init.favorites_epoch,
            // Deliberately not carried across a Tab hop (unlike
            // filter/highlighted/selected_row/rows/snapshot) — these are
            // view filters scoped to "what am I looking at right now", not
            // part of the editing task's persistent state, so each fresh
            // Theme-mode open starts from "All"/unfiltered.
            favorites_only: false,
            attribute_filter: None,
            wheel_accum: 0.0,
        };
        // A session opened with `glassmorphism` already on shows the values
        // the resolver installs for it, not whatever `background-opacity` /
        // `background-blur-radius` happen to sit in the config file (the
        // running config already has the glass pair — this keeps the panel
        // honest even if it were opened from a staler snapshot).
        //
        // The restore point has to be seeded from the *configured* pair
        // first, though: the rows already hold the derived values here, so
        // letting `snap_glass_managed_rows` stash them would make the glass
        // pair its own restore point — turning the toggle off would then
        // show `0.50 / 64` instead of the user's fallback `0.9 / 5`, and the
        // next adjustment would overwrite that fallback from the wrong base.
        let opened_glass_level = settings.glass_draft();
        if opened_glass_level.is_on() {
            settings.seed_glass_restore_point_from_configured();
            settings.snap_glass_managed_rows(opened_glass_level);
        }
        settings.recompute_filtered();
        match &init.carryover {
            // R-25 (AC-34): restore the carried highlight rather than
            // re-locating the live-active theme — the filter (and so the
            // `filtered` result set) is carried too, so the same index is
            // still meaningful; clamp defensively in case the set somehow
            // came back shorter.
            Some(carry) => {
                settings.highlighted = carry
                    .highlighted
                    .min(settings.filtered.len().saturating_sub(1));
                // `highlight_moved` is deliberately *not* carried (stays
                // the fresh-open default `false` set above, for every mode
                // — including a Theme-mode destination). AC-36's actual
                // guarantee is about runtime values (`gpu.preview_theme`,
                // live font-size, etc.), and `App::tab_theme_settings`/
                // `open_theme_settings_session` never touch those at all —
                // so `gpu.preview_theme` already stays exactly what it was
                // through any number of Tab hops without this flag's help.
                // Carrying it would only matter for AC-56's opposite
                // invariant ("Settings mode's `highlight_moved` is always
                // false" — `sync_theme_settings_preview` has no mode check
                // of its own and relies entirely on this), and multi-hop
                // chains that pass back through Settings can't preserve
                // "was it ever moved" through that leg anyway (Settings
                // mode's own carryover legitimately reports `false`) — so
                // there is no consistent semantics to carry here, only a
                // guaranteed-safe default.
            }
            None => {
                if let Some(pos) = settings
                    .filtered
                    .iter()
                    .position(|m| noa_theme::THEMES[m.index].0 == settings.snapshot.theme_name)
                {
                    settings.highlighted = pos;
                }
            }
        }
        settings
    }

    /// R-25: the carryover payload for a Tab-driven reopen into the other
    /// mode — see [`ThemeSettingsCarryover`]'s doc comment for what each
    /// field means and why it's carried instead of re-derived.
    pub(crate) fn carryover(&self) -> ThemeSettingsCarryover {
        ThemeSettingsCarryover {
            filter: self.filter.clone(),
            highlighted: self.highlighted,
            selected_row: self.selected_row,
            rows: self.rows.clone(),
            snapshot: self.snapshot.clone(),
            opaque_at_startup: self.opaque_at_startup,
            pre_glass_rows: self.pre_glass_rows.clone(),
        }
    }

    pub(crate) fn section(&self) -> Section {
        self.section
    }

    /// Which overlay this session is — "Theme" picker or "Settings" rows.
    pub(crate) fn mode(&self) -> ThemeSettingsMode {
        self.mode
    }

    pub(crate) fn filter(&self) -> &str {
        &self.filter
    }

    pub(crate) fn filtered_len(&self) -> usize {
        self.filtered.len()
    }

    pub(crate) fn highlighted_index(&self) -> usize {
        self.highlighted
    }

    /// The theme name + fuzzy match positions at `filtered` index `i`.
    pub(crate) fn filtered_entry(&self, i: usize) -> Option<(&'static str, &[usize])> {
        self.filtered
            .get(i)
            .map(|m| (noa_theme::THEMES[m.index].0, m.positions.as_slice()))
    }

    /// The theme the overlay opened with — what Esc restores and what the
    /// picker marks as current.
    pub(crate) fn current_theme_name(&self) -> &str {
        &self.snapshot.theme_name
    }

    /// The currently highlighted theme's name, or `None` on an empty result
    /// set (AC-16).
    pub(crate) fn highlighted_theme_name(&self) -> Option<&'static str> {
        self.filtered
            .get(self.highlighted)
            .map(|m| noa_theme::THEMES[m.index].0)
    }

    /// R-6: whether `App` should (re)resolve [`Self::highlighted_theme_name`]
    /// into `gpu.preview_theme`. `true` from the first highlight-changing
    /// action onward for the life of this session.
    pub(crate) fn should_preview(&self) -> bool {
        self.highlight_moved
    }

    pub(crate) fn selected_row(&self) -> usize {
        self.selected_row
    }

    pub(crate) fn row_touched(&self, kind: SettingsRowKind) -> bool {
        self.rows[row_index(kind)].touched
    }

    /// Whether Enter has anything to save: always in Settings mode; in
    /// Theme mode only while a theme is highlighted (SET-5).
    pub(crate) fn can_save(&self) -> bool {
        self.mode == ThemeSettingsMode::Settings || self.highlighted_theme_name().is_some()
    }

    /// How many edits Save would write and Esc would throw away: every
    /// touched row, plus a picked theme other than the one the overlay
    /// opened with (only a Theme-mode session can change the theme).
    pub(crate) fn unsaved_count(&self) -> usize {
        let theme_changed = self.section == Section::ThemePicker
            && self
                .highlighted_theme_name()
                .is_some_and(|name| name != self.snapshot.theme_name);
        self.saved_rows().filter(|row| row.touched).count() + usize::from(theme_changed)
    }

    /// The rows Save writes from (each when touched): the live rows, and the
    /// opacity and blur rows `glassmorphism` took over mid-session, stashed
    /// with whatever the user had typed into them. The live rows swapped in
    /// for those hold derived values and are untouched.
    fn saved_rows(&self) -> impl Iterator<Item = &SettingsRow> {
        let stashed = self
            .pre_glass_rows
            .iter()
            .flat_map(|(opacity, blur)| [opacity, blur]);
        self.rows.iter().chain(stashed)
    }

    /// Whether `kind`'s draft is a value Save refuses to write — today only
    /// a non-empty `scratch-terminal-key` that is not a valid key chord.
    pub(crate) fn row_is_invalid(&self, kind: SettingsRowKind) -> bool {
        match &self.rows[row_index(kind)].draft {
            RowDraft::ScratchTerminalKey(chord) => {
                let normalized = normalize_scratch_terminal_key(chord);
                !normalized.is_empty() && !crate::commands::is_valid_keybind_chord(&normalized)
            }
            draft => color_row_text(draft).is_some_and(|text| !color_text_is_valid(text)),
        }
    }

    /// Why Save must not write right now, said so the person can act on it:
    /// a touched row holding a value [`Self::row_is_invalid`] refuses.
    /// `None` when every touched row can be written.
    pub(crate) fn validation_error(&self) -> Option<String> {
        SettingsRowKind::ALL
            .iter()
            .find(|kind| self.row_touched(**kind) && self.row_is_invalid(**kind))
            .map(|kind| {
                let draft = &self.rows[row_index(*kind)].draft;
                let value = draft.display_value();
                let what = if color_row_text(draft).is_some() {
                    "a color"
                } else {
                    "a valid key chord"
                };
                format!(
                    "Not saved: {} \u{201c}{value}\u{201d} is not {what}. \
                     Fix it, or press {} on the row to reset it.",
                    kind.label(),
                    super::rich::FOOTER_KEY_RESET,
                )
            })
    }

    pub(crate) fn rows(&self) -> &[SettingsRow; SettingsRowKind::COUNT] {
        &self.rows
    }

    /// Currently read only from tests — `restart_note` below checks the
    /// `opaque_at_startup` field directly rather than through this accessor.
    /// Kept `pub(crate)` as inspection/test support (e.g. asserting a
    /// session's startup mode) rather than made test-only.
    #[allow(dead_code)]
    pub(crate) fn opaque_at_startup(&self) -> bool {
        self.opaque_at_startup
    }

    /// The `glassmorphism` row's current draft level — `GlassLevel::Off` if
    /// the panel was somehow built with a mismatched draft variant
    /// (unreachable: `rows[i]` always holds `SettingsRowKind::ALL[i]`'s
    /// variant).
    fn glass_draft(&self) -> GlassLevel {
        match self.rows[row_index(SettingsRowKind::Glassmorphism)].draft {
            RowDraft::Glassmorphism(level) => level,
            _ => GlassLevel::Off,
        }
    }

    /// Rows `glassmorphism` takes over: while it is on any level,
    /// `background-opacity` and `background-blur-radius` resolve to that
    /// level's recommended glass pair (`noa_config::apply_glassmorphism_defaults`)
    /// no matter what this panel or the config file says, so editing them
    /// here would show a value the next reload throws away. They are
    /// displayed (snapped to the values that will actually apply) but not
    /// adjustable.
    pub(crate) fn row_is_glass_managed(&self, row: SettingsRowKind) -> bool {
        self.glass_draft().is_on()
            && matches!(
                row,
                SettingsRowKind::BackgroundOpacity | SettingsRowKind::BackgroundBlurRadius
            )
    }

    /// Pull the two managed rows onto the values `level` resolves to, so the
    /// panel never displays an opacity/blur the running config will not
    /// have. Left `touched = false`: the toggle itself is what gets written,
    /// and the resolver derives these from it — writing them too would bake
    /// a redundant pair of keys into the config file that goes stale the
    /// moment glassmorphism is turned back off.
    ///
    /// Called on every move onto or between on-levels (`Off -> 1`, but also
    /// `1 -> 2`, `2 -> 3`, …) — the second case is why the restore-point
    /// stash below is gated on `pre_glass_rows.is_none()` rather than on
    /// "was the previous level Off": a level change while already on must
    /// re-snap the *displayed* pair to the new level without disturbing the
    /// restore point, which still has to be the user's own pre-glass values.
    fn snap_glass_managed_rows(&mut self, level: GlassLevel) {
        let opacity = row_index(SettingsRowKind::BackgroundOpacity);
        let blur = row_index(SettingsRowKind::BackgroundBlurRadius);
        // Stash what the two rows held so switching glassmorphism back off in
        // the same session can hand them back (`restore_glass_managed_rows`).
        // Only the first snap (the `Off -> `some on-level` transition)
        // stashes: a later one (a level change while staying on) would
        // capture the glass pair itself and lose the user's values.
        // Cloning the whole `SettingsRow` carries `touched` too — an edit
        // made before the toggle must still commit if the toggle is undone.
        if self.pre_glass_rows.is_none() {
            self.pre_glass_rows = Some((self.rows[opacity].clone(), self.rows[blur].clone()));
        }
        self.rows[opacity] = SettingsRow {
            draft: RowDraft::BackgroundOpacity(noa_config::glass_background_opacity(level)),
            touched: false,
        };
        self.rows[blur] = SettingsRow {
            draft: RowDraft::BackgroundBlurRadius(noa_config::glass_background_blur_radius(level)),
            touched: false,
        };
    }

    /// Build the glass restore point from the *configured* pair — the values
    /// the config asked for before `glassmorphism` took the two keys over
    /// (`noa_config::StartupConfig::configured_background_*`, carried here
    /// through [`RevertValues`]). Used only when a session opens with the
    /// toggle already on, where the rows arrive holding the derived pair and
    /// so cannot supply a restore point themselves.
    ///
    /// Untouched: these are what the config file already says, so switching
    /// the toggle off and saving writes nothing for them. A later edit marks
    /// them the usual way.
    ///
    /// Never overwrites an existing restore point — a Tab hop carries one
    /// forward, and it holds edits this session made before the toggle.
    fn seed_glass_restore_point_from_configured(&mut self) {
        if self.pre_glass_rows.is_some() {
            return;
        }
        self.pre_glass_rows = Some((
            SettingsRow {
                draft: RowDraft::BackgroundOpacity(self.snapshot.configured_background_opacity),
                touched: false,
            },
            SettingsRow {
                draft: RowDraft::BackgroundBlurRadius(
                    self.snapshot.configured_background_blur_radius,
                ),
                touched: false,
            },
        ));
    }

    /// Undo [`Self::snap_glass_managed_rows`] when the toggle goes back off:
    /// the two rows return to the drafts (and `touched` flags) they held
    /// before glassmorphism took them over. Without this, turning the toggle
    /// on and off again would leave the glass pair behind as if the user had
    /// chosen it — a later ← / → step would move off `0.50` instead of their
    /// own value, and even an untouched save would show a panel that
    /// disagrees with the config the next reload resolves.
    ///
    /// The restore point comes from one of two places, and both are the
    /// user's own values: rows stashed when the toggle was switched on in
    /// this session, or — for a session that *opened* with it on — the
    /// configured pair ([`Self::seed_glass_restore_point_from_configured`]).
    /// A no-op only when the toggle has never been on at all, where there is
    /// nothing to hand back.
    fn restore_glass_managed_rows(&mut self) {
        let Some((opacity_row, blur_row)) = self.pre_glass_rows.take() else {
            return;
        };
        self.rows[row_index(SettingsRowKind::BackgroundOpacity)] = opacity_row;
        self.rows[row_index(SettingsRowKind::BackgroundBlurRadius)] = blur_row;
    }

    /// Rows whose effect needs a see-through window: the two transparency
    /// keys themselves, and `glassmorphism` once its draft is on (frosted
    /// chrome over an opaque window shows nothing through, and a window
    /// created opaque cannot become translucent in place — R-11's original
    /// constraint, now reachable through the toggle too).
    fn row_needs_a_transparent_window(&self, row: SettingsRowKind) -> bool {
        match row {
            SettingsRowKind::BackgroundOpacity | SettingsRowKind::BackgroundBlurRadius => true,
            SettingsRowKind::Glassmorphism => self.glass_draft().is_on(),
            _ => false,
        }
    }

    /// R-1/R-11: why `row` should show the "applies after restart" note
    /// instead of a live preview right now. Two independent cases: a row that
    /// needs a see-through window in a session that started opaque (R-11's
    /// original opacity/blur case, plus `Glassmorphism` switched on — see
    /// [`Self::row_needs_a_transparent_window`]; `FontSize`/`CursorStyle`
    /// always apply live regardless), or any *commit-only* row
    /// (`FontFamily`/`WindowPadding`/`MacosTitlebarStyle`) the user has
    /// actually edited — those have no runtime-apply path at all
    /// (`App::commit_theme_settings`), so a touched edit persists to config
    /// but only takes effect on the next launch. The two cases carry distinct
    /// [`RestartReason`] variants so the UI can explain *why* (AC-1/AC-2)
    /// instead of one blanket note.
    pub(crate) fn restart_reason(&self, row: SettingsRowKind) -> RestartReason {
        if self.opaque_at_startup && self.row_needs_a_transparent_window(row) {
            return RestartReason::OpaqueStartup;
        }
        if row.is_live() {
            return RestartReason::None;
        }
        if is_reload_exempt(row) {
            return RestartReason::None;
        }
        if self.rows[row_index(row)].touched {
            RestartReason::CommitOnly
        } else {
            RestartReason::None
        }
    }

    /// Compatibility wrapper (Addendum C-2): the 28 existing test call sites
    /// keep calling this `bool` form unchanged. New code calls
    /// [`Self::restart_reason`] directly, so this has no production caller
    /// left — kept `pub(crate)` rather than `#[cfg(test)]` per C-2's "thin
    /// compatibility wrapper" framing, mirroring `opaque_at_startup` above.
    #[allow(dead_code)]
    pub(crate) fn restart_note(&self, row: SettingsRowKind) -> bool {
        self.restart_reason(row) != RestartReason::None
    }

    /// R-3: the always-visible live/next-launch/on-save badge for `row`,
    /// independent of `touched` (never lies — this is the same value the
    /// instant the overlay opens as after any amount of editing). C-6: a
    /// live-class row downgraded by [`RestartReason::OpaqueStartup`]
    /// reports its *effective* liveness (`OnLaunch`) for this session, not
    /// the static [`SettingsRowKind::is_live`] classification. A
    /// reload-exempt row (fix F1) reports `OnSave`, not `OnLaunch` — it has
    /// no live preview, and the config reload applies it on save.
    pub(crate) fn liveness(&self, row: SettingsRowKind) -> Liveness {
        if self.restart_reason(row) == RestartReason::OpaqueStartup {
            Liveness::OnLaunch
        } else if row.is_live() {
            Liveness::Live
        } else if is_reload_exempt(row) {
            Liveness::OnSave
        } else {
            Liveness::OnLaunch
        }
    }

    /// AC-4a: the "Chrome updates on Save" badge is visible once the
    /// session has ever previewed a different theme, or any *live*-kind row
    /// has been edited away from its snapshot value.
    pub(crate) fn badge_visible(&self) -> bool {
        self.highlight_moved
            || SettingsRowKind::ALL
                .iter()
                .enumerate()
                .any(|(i, kind)| kind.is_live() && self.rows[i].touched)
    }

    /// ↑↓: theme-list highlight in `ThemePicker`, row selection (or, while
    /// R-5 search is active, the search highlight over `settings_filtered` —
    /// a separate index space, Addendum D-3/FM-02) in `SettingsRows` — never
    /// a value adjustment (R-2).
    pub(crate) fn move_up(&mut self) {
        match self.section {
            Section::ThemePicker => {
                if self.highlighted > 0 {
                    self.highlighted -= 1;
                    self.highlight_moved = true;
                }
            }
            Section::SettingsRows => {
                if self.settings_search_active {
                    if self.settings_highlight > 0 {
                        self.settings_highlight -= 1;
                    }
                    return;
                }
                if self.selected_row > 0 {
                    self.selected_row -= 1;
                    self.clear_row_input_state();
                }
            }
        }
    }

    pub(crate) fn move_down(&mut self) {
        match self.section {
            Section::ThemePicker => {
                if !self.filtered.is_empty() && self.highlighted + 1 < self.filtered.len() {
                    self.highlighted += 1;
                    self.highlight_moved = true;
                }
            }
            Section::SettingsRows => {
                if self.settings_search_active {
                    if !self.settings_filtered.is_empty()
                        && self.settings_highlight + 1 < self.settings_filtered.len()
                    {
                        self.settings_highlight += 1;
                    }
                    return;
                }
                if self.selected_row + 1 < SettingsRowKind::ALL.len() {
                    self.selected_row += 1;
                    self.clear_row_input_state();
                }
            }
        }
    }

    /// R-32: accumulate one wheel/trackpad `delta_y` and step the current
    /// section's highlight/selection by at most one row — the same
    /// bounded-remainder accumulation pattern
    /// `session_overview::page_after_wheel` uses (crossing the threshold
    /// steps by exactly one, the excess carries forward, clamping resets
    /// the accumulator instead of building up latent scroll), adapted from
    /// "one page" to "one row" and using its own dedicated threshold
    /// (FM-07: never `session_overview::WHEEL_PAGE_THRESHOLD` — that
    /// constant paginates a grid of Overview tiles, an unrelated unit).
    /// Positive `delta_y` (scroll up) moves up; negative moves down.
    /// Returns whether a step actually happened, so `App` knows whether to
    /// resync the preview/redraw.
    pub(crate) fn apply_wheel(&mut self, delta_y: f32) -> bool {
        let accum = self.wheel_accum + delta_y;
        if accum.abs() < WHEEL_ROW_THRESHOLD {
            self.wheel_accum = accum;
            return false;
        }
        let before = (self.highlighted, self.selected_row);
        if accum > 0.0 {
            self.move_up();
        } else {
            self.move_down();
        }
        let moved = before != (self.highlighted, self.selected_row);
        let carry = accum % WHEEL_ROW_THRESHOLD;
        self.wheel_accum = if moved { carry } else { 0.0 };
        moved
    }

    /// Printable text: fuzzy-filters the theme picker, or feeds direct digit
    /// entry into a focused font-size row (R-2). `now` drives the font-size
    /// debounce the same way [`Self::adjust`] does.
    pub(crate) fn push_text(&mut self, text: &str, now: Instant) {
        match self.section {
            Section::ThemePicker => {
                let filtered: String = text.chars().filter(|c| !c.is_control()).collect();
                if filtered.is_empty() {
                    return;
                }
                let previous_filter = self.filter.clone();
                self.filter.push_str(&filtered);
                self.refilter_and_mark(&previous_filter);
            }
            Section::SettingsRows => {
                if self.settings_search_active {
                    let filtered: String = text.chars().filter(|c| !c.is_control()).collect();
                    if filtered.is_empty() {
                        return;
                    }
                    self.settings_filter.push_str(&filtered);
                    self.recompute_settings_filtered();
                    return;
                }
                match SettingsRowKind::ALL[self.selected_row] {
                    SettingsRowKind::FontSize => self.push_font_size_digits(text, now),
                    SettingsRowKind::BackgroundImage => self.push_background_image_text(text),
                    SettingsRowKind::FontFamily => self.push_font_family_query(text),
                    SettingsRowKind::ScratchTerminalKey => {
                        self.push_scratch_terminal_key_text(text)
                    }
                    SettingsRowKind::CursorColor
                    | SettingsRowKind::CursorText
                    | SettingsRowKind::CursorColorUnfocused => self.push_cursor_color_text(text),
                    _ => {}
                }
            }
        }
    }

    /// Backspace: pops one filter character in `ThemePicker`, or pops one
    /// digit from the in-progress font-size entry in `SettingsRows`.
    pub(crate) fn backspace(&mut self, now: Instant) {
        match self.section {
            Section::ThemePicker => {
                let previous_filter = self.filter.clone();
                if self.filter.pop().is_some() {
                    self.refilter_and_mark(&previous_filter);
                }
            }
            Section::SettingsRows => {
                if self.settings_search_active {
                    if self.settings_filter.pop().is_some() {
                        self.recompute_settings_filtered();
                    }
                    return;
                }
                match SettingsRowKind::ALL[self.selected_row] {
                    SettingsRowKind::FontSize => {
                        if let Some(digits) = &mut self.font_size_digits {
                            digits.pop();
                            if let Ok(value) = digits.parse::<f32>() {
                                self.set_font_size(value, now);
                            }
                        }
                    }
                    SettingsRowKind::BackgroundImage => {
                        let idx = self.selected_row;
                        let next = {
                            let text =
                                self.background_image_text.get_or_insert_with(|| {
                                    match &self.rows[idx].draft {
                                        RowDraft::BackgroundImage(path) => path.clone(),
                                        _ => String::new(),
                                    }
                                });
                            text.pop();
                            text.clone()
                        };
                        self.set_background_image_text(next);
                    }
                    SettingsRowKind::FontFamily => {
                        if let Some(query) = &mut self.font_family_query {
                            query.pop();
                            let query = query.clone();
                            self.apply_font_family_query(&query);
                        }
                    }
                    SettingsRowKind::ScratchTerminalKey => {
                        let idx = self.selected_row;
                        let next = {
                            let text = self.scratch_terminal_key_text.get_or_insert_with(|| {
                                match &self.rows[idx].draft {
                                    RowDraft::ScratchTerminalKey(chord) => chord.clone(),
                                    _ => String::new(),
                                }
                            });
                            text.pop();
                            text.clone()
                        };
                        self.set_scratch_terminal_key_text(next);
                    }
                    SettingsRowKind::CursorColor
                    | SettingsRowKind::CursorText
                    | SettingsRowKind::CursorColorUnfocused => {
                        let idx = self.selected_row;
                        let next = {
                            let text = self.cursor_color_text.get_or_insert_with(|| {
                                color_row_text(&self.rows[idx].draft)
                                    .unwrap_or_default()
                                    .to_string()
                            });
                            text.pop();
                            text.clone()
                        };
                        self.set_cursor_color_text(next);
                    }
                    _ => {}
                }
            }
        }
    }

    fn clear_row_input_state(&mut self) {
        self.font_size_digits = None;
        self.background_image_text = None;
        self.font_family_query = None;
        self.scratch_terminal_key_text = None;
        self.cursor_color_text = None;
    }

    fn push_font_size_digits(&mut self, text: &str, now: Instant) {
        if SettingsRowKind::ALL[self.selected_row] != SettingsRowKind::FontSize {
            return;
        }
        let digits = self.font_size_digits.get_or_insert_with(String::new);
        for ch in text.chars() {
            if ch.is_ascii_digit() || (ch == '.' && !digits.contains('.')) {
                digits.push(ch);
            }
        }
        if let Ok(value) = digits.parse::<f32>() {
            self.set_font_size(value, now);
        }
    }

    fn push_background_image_text(&mut self, text: &str) {
        let filtered: String = text.chars().filter(|c| !c.is_control()).collect();
        if filtered.is_empty() {
            return;
        }
        let next = {
            let text = self.background_image_text.get_or_insert_with(String::new);
            text.push_str(&filtered);
            text.clone()
        };
        self.set_background_image_text(next);
    }

    fn push_font_family_query(&mut self, text: &str) {
        let filtered: String = text.chars().filter(|c| !c.is_control()).collect();
        if filtered.is_empty() {
            return;
        }
        let query = {
            let query = self.font_family_query.get_or_insert_with(String::new);
            query.push_str(&filtered);
            query.clone()
        };
        self.apply_font_family_query(&query);
    }

    /// R-28: resolve `query` via [`Self::filter_font_families`] and, on a
    /// match, set the focused `FontFamily` row's draft to the best result
    /// (touched) — an empty result set leaves the draft as it was (the last
    /// good match, or the value the row opened with).
    fn apply_font_family_query(&mut self, query: &str) {
        let idx = self.selected_row;
        if SettingsRowKind::ALL[idx] != SettingsRowKind::FontFamily {
            return;
        }
        let Some(best) = self.filter_font_families(query).into_iter().next() else {
            return;
        };
        if !matches!(&self.rows[idx].draft, RowDraft::FontFamily(current) if current == &best.name)
        {
            self.rows[idx].draft = RowDraft::FontFamily(best.name);
            self.rows[idx].touched = true;
        }
    }

    fn set_background_image_text(&mut self, value: String) {
        let idx = self.selected_row;
        let RowDraft::BackgroundImage(current) = &self.rows[idx].draft else {
            return;
        };
        if current != &value {
            self.rows[idx].draft = RowDraft::BackgroundImage(value);
            self.rows[idx].touched = true;
        }
    }

    fn push_scratch_terminal_key_text(&mut self, text: &str) {
        let filtered: String = text.chars().filter(|c| !c.is_control()).collect();
        if filtered.is_empty() {
            return;
        }
        // Mirrors `push_background_image_text`: the first typed character
        // starts a fresh buffer (replacing whatever chord was there),
        // matching the free-text `BackgroundImage` row's own convention.
        let next = {
            let text = self
                .scratch_terminal_key_text
                .get_or_insert_with(String::new);
            text.push_str(&filtered);
            text.clone()
        };
        self.set_scratch_terminal_key_text(next);
    }

    fn set_scratch_terminal_key_text(&mut self, value: String) {
        let idx = self.selected_row;
        let RowDraft::ScratchTerminalKey(current) = &self.rows[idx].draft else {
            return;
        };
        if current != &value {
            self.rows[idx].draft = RowDraft::ScratchTerminalKey(value);
            self.rows[idx].touched = true;
        }
    }

    fn push_cursor_color_text(&mut self, text: &str) {
        let filtered: String = text.chars().filter(|c| !c.is_control()).collect();
        if filtered.is_empty() {
            return;
        }
        let next = {
            let text = self.cursor_color_text.get_or_insert_with(String::new);
            text.push_str(&filtered);
            text.clone()
        };
        self.set_cursor_color_text(next);
    }

    fn set_cursor_color_text(&mut self, value: String) {
        let idx = self.selected_row;
        if color_row_text(&self.rows[idx].draft).is_none_or(|current| current == value) {
            return;
        }
        self.rows[idx].draft = with_color_row_text(&self.rows[idx].draft, value);
        self.rows[idx].touched = true;
    }

    fn set_font_size(&mut self, value: f32, now: Instant) {
        let clamped = value.clamp(FONT_SIZE_MIN, FONT_SIZE_MAX);
        let RowDraft::FontSize(current) = &mut self.rows[0].draft else {
            return;
        };
        if (*current - clamped).abs() > f32::EPSILON {
            *current = clamped;
            self.rows[0].touched = true;
            self.font_size_debounce.submit(clamped, now);
        }
    }

    /// ←→ on the focused settings row: step a numeric row or cycle a
    /// sample-set row (R-2). A no-op (and `RowEffect::None`) while the theme
    /// picker owns the section, per R-2's "no-op in theme list". Window
    /// padding intentionally moves x and y together on a single ←→ step —
    /// the SHAPE table places both on one row and the spec doesn't carve out
    /// a distinct gesture for the second axis; a future increment can split
    /// them if that turns out to matter.
    pub(crate) fn adjust(&mut self, delta: i32, now: Instant) -> RowEffect {
        if self.section != Section::SettingsRows || delta == 0 || self.settings_search_active {
            return RowEffect::None;
        }
        let idx = self.selected_row;
        if self.row_is_glass_managed(SettingsRowKind::ALL[idx]) {
            return RowEffect::None;
        }
        match SettingsRowKind::ALL[idx] {
            SettingsRowKind::FontSize => {
                let RowDraft::FontSize(current) = self.rows[idx].draft else {
                    return RowEffect::None;
                };
                self.set_font_size(current + delta as f32 * FONT_SIZE_STEP, now);
                RowEffect::None
            }
            SettingsRowKind::BackgroundOpacity => {
                let RowDraft::BackgroundOpacity(current) = self.rows[idx].draft else {
                    return RowEffect::None;
                };
                let new = (current + delta as f32 * OPACITY_STEP).clamp(0.0, 1.0);
                if (new - current).abs() > f32::EPSILON {
                    self.rows[idx].draft = RowDraft::BackgroundOpacity(new);
                    self.rows[idx].touched = true;
                }
                if self.opaque_at_startup {
                    RowEffect::None
                } else {
                    RowEffect::Opacity(new)
                }
            }
            SettingsRowKind::BackgroundBlurRadius => {
                let RowDraft::BackgroundBlurRadius(current) = self.rows[idx].draft else {
                    return RowEffect::None;
                };
                let new =
                    (i32::from(current) + delta * BLUR_STEP).clamp(0, i32::from(BLUR_MAX)) as u16;
                if new != current {
                    self.rows[idx].draft = RowDraft::BackgroundBlurRadius(new);
                    self.rows[idx].touched = true;
                }
                if self.opaque_at_startup {
                    RowEffect::None
                } else {
                    RowEffect::Blur(new)
                }
            }
            SettingsRowKind::BackgroundImage => RowEffect::None,
            SettingsRowKind::BackgroundImageOpacity => {
                let RowDraft::BackgroundImageOpacity(current) = self.rows[idx].draft else {
                    return RowEffect::None;
                };
                let new = (current + delta as f32 * BACKGROUND_IMAGE_OPACITY_STEP).clamp(0.0, 1.0);
                if (new - current).abs() > f32::EPSILON {
                    self.rows[idx].draft = RowDraft::BackgroundImageOpacity(new);
                    self.rows[idx].touched = true;
                }
                RowEffect::None
            }
            SettingsRowKind::BackgroundImagePosition => {
                let RowDraft::BackgroundImagePosition(current) = self.rows[idx].draft else {
                    return RowEffect::None;
                };
                let new = cycle(
                    &[
                        BackgroundImagePosition::TopLeft,
                        BackgroundImagePosition::TopCenter,
                        BackgroundImagePosition::TopRight,
                        BackgroundImagePosition::CenterLeft,
                        BackgroundImagePosition::Center,
                        BackgroundImagePosition::CenterRight,
                        BackgroundImagePosition::BottomLeft,
                        BackgroundImagePosition::BottomCenter,
                        BackgroundImagePosition::BottomRight,
                    ],
                    current,
                    delta,
                );
                if new != current {
                    self.rows[idx].draft = RowDraft::BackgroundImagePosition(new);
                    self.rows[idx].touched = true;
                }
                RowEffect::None
            }
            SettingsRowKind::BackgroundImageFit => {
                let RowDraft::BackgroundImageFit(current) = self.rows[idx].draft else {
                    return RowEffect::None;
                };
                let new = cycle(
                    &[
                        BackgroundImageFit::None,
                        BackgroundImageFit::Contain,
                        BackgroundImageFit::Cover,
                        BackgroundImageFit::Stretch,
                    ],
                    current,
                    delta,
                );
                if new != current {
                    self.rows[idx].draft = RowDraft::BackgroundImageFit(new);
                    self.rows[idx].touched = true;
                }
                RowEffect::None
            }
            SettingsRowKind::BackgroundImageRepeat => {
                let RowDraft::BackgroundImageRepeat(current) = self.rows[idx].draft else {
                    return RowEffect::None;
                };
                self.rows[idx].draft = RowDraft::BackgroundImageRepeat(!current);
                self.rows[idx].touched = true;
                RowEffect::None
            }
            SettingsRowKind::BackgroundImageInterval => {
                let RowDraft::BackgroundImageInterval(current) = self.rows[idx].draft else {
                    return RowEffect::None;
                };
                let new = adjust_background_image_interval(current, delta);
                if new != current {
                    self.rows[idx].draft = RowDraft::BackgroundImageInterval(new);
                    self.rows[idx].touched = true;
                }
                RowEffect::None
            }
            SettingsRowKind::EmberIdleAfter => {
                let RowDraft::EmberIdleAfter(current) = self.rows[idx].draft else {
                    return RowEffect::None;
                };
                let step = 30 * u64::from(delta.unsigned_abs());
                let new = if delta.is_negative() {
                    current.saturating_sub(step)
                } else {
                    current.saturating_add(step)
                }
                // Same upper bound as noa-config's parse_ember_idle_after.
                .min(86_400);
                if new == current {
                    return RowEffect::None;
                }
                self.rows[idx].draft = RowDraft::EmberIdleAfter(new);
                self.rows[idx].touched = true;
                RowEffect::EmberIdleAfter(new)
            }
            SettingsRowKind::CursorStyle => {
                let RowDraft::CursorStyle(current) = self.rows[idx].draft else {
                    return RowEffect::None;
                };
                let new = cycle(
                    &[
                        CursorShape::Block,
                        CursorShape::Bar,
                        CursorShape::Underline,
                        CursorShape::BlockHollow,
                    ],
                    current,
                    delta,
                );
                if new != current {
                    self.rows[idx].draft = RowDraft::CursorStyle(new);
                    self.rows[idx].touched = true;
                }
                RowEffect::CursorStyle(new)
            }
            SettingsRowKind::FontFamily => {
                let RowDraft::FontFamily(current) = self.rows[idx].draft.clone() else {
                    return RowEffect::None;
                };
                let new = self.cycle_font_family(&current, delta);
                if new != current {
                    self.rows[idx].draft = RowDraft::FontFamily(new);
                    self.rows[idx].touched = true;
                }
                RowEffect::None
            }
            SettingsRowKind::WindowPadding => {
                let RowDraft::WindowPadding(x, y) = self.rows[idx].draft else {
                    return RowEffect::None;
                };
                let step = delta as f32 * WINDOW_PADDING_STEP;
                let new_x = (x + step).max(0.0);
                let new_y = (y + step).max(0.0);
                if (new_x - x).abs() > f32::EPSILON {
                    self.rows[idx].draft = RowDraft::WindowPadding(new_x, new_y);
                    self.rows[idx].touched = true;
                }
                RowEffect::None
            }
            SettingsRowKind::MacosTitlebarStyle => {
                let RowDraft::MacosTitlebarStyle(current) = self.rows[idx].draft else {
                    return RowEffect::None;
                };
                let new = cycle(
                    &[MacosTitlebarStyle::Native, MacosTitlebarStyle::Transparent],
                    current,
                    delta,
                );
                if new != current {
                    self.rows[idx].draft = RowDraft::MacosTitlebarStyle(new);
                    self.rows[idx].touched = true;
                }
                RowEffect::None
            }
            SettingsRowKind::SidebarPreviewLines => {
                let RowDraft::SidebarPreviewLines(current) = self.rows[idx].draft else {
                    return RowEffect::None;
                };
                let new = (current as i32 + delta * SIDEBAR_PREVIEW_LINES_STEP)
                    .clamp(0, noa_config::MAX_SIDEBAR_PREVIEW_LINES as i32)
                    as usize;
                if new != current {
                    self.rows[idx].draft = RowDraft::SidebarPreviewLines(new);
                    self.rows[idx].touched = true;
                    return RowEffect::SidebarPreviewLines(new);
                }
                RowEffect::None
            }
            SettingsRowKind::SidebarWidth => {
                let RowDraft::SidebarWidth(current) = self.rows[idx].draft else {
                    return RowEffect::None;
                };
                let new = (current + delta as f32 * SIDEBAR_WIDTH_STEP)
                    .clamp(noa_config::MIN_SIDEBAR_WIDTH, noa_config::MAX_SIDEBAR_WIDTH);
                if (new - current).abs() > f32::EPSILON {
                    self.rows[idx].draft = RowDraft::SidebarWidth(new);
                    self.rows[idx].touched = true;
                    return RowEffect::SidebarWidth(new);
                }
                RowEffect::None
            }
            SettingsRowKind::SidebarTabHeight => {
                let RowDraft::SidebarTabHeight(current) = self.rows[idx].draft else {
                    return RowEffect::None;
                };
                let new = (current + delta as f32 * SIDEBAR_TAB_HEIGHT_STEP).clamp(
                    noa_config::MIN_SIDEBAR_TAB_HEIGHT,
                    noa_config::MAX_SIDEBAR_TAB_HEIGHT,
                );
                if (new - current).abs() > f32::EPSILON {
                    self.rows[idx].draft = RowDraft::SidebarTabHeight(new);
                    self.rows[idx].touched = true;
                    return RowEffect::SidebarTabHeight(new);
                }
                RowEffect::None
            }
            SettingsRowKind::SidebarFontSize => {
                let RowDraft::SidebarFontSize(current) = self.rows[idx].draft else {
                    return RowEffect::None;
                };
                let new = (current + delta as f32 * SIDEBAR_FONT_SIZE_STEP).clamp(
                    noa_config::MIN_SIDEBAR_FONT_SIZE,
                    noa_config::MAX_SIDEBAR_FONT_SIZE,
                );
                if (new - current).abs() > f32::EPSILON {
                    self.rows[idx].draft = RowDraft::SidebarFontSize(new);
                    self.rows[idx].touched = true;
                    return RowEffect::SidebarFontSize(new);
                }
                RowEffect::None
            }
            SettingsRowKind::TabBarPosition => {
                let RowDraft::TabBarPosition(current) = self.rows[idx].draft else {
                    return RowEffect::None;
                };
                let new = cycle(
                    &[TabBarPosition::Top, TabBarPosition::Sidebar],
                    current,
                    delta,
                );
                if new != current {
                    self.rows[idx].draft = RowDraft::TabBarPosition(new);
                    self.rows[idx].touched = true;
                }
                RowEffect::None
            }
            SettingsRowKind::QuickTerminalHeight => {
                let RowDraft::QuickTerminalHeight(current) = self.rows[idx].draft else {
                    return RowEffect::None;
                };
                let new = (current + delta as f32 * QUICK_TERMINAL_SIZE_STEP)
                    .clamp(QUICK_TERMINAL_SIZE_MIN, QUICK_TERMINAL_SIZE_MAX);
                if (new - current).abs() > f32::EPSILON {
                    self.rows[idx].draft = RowDraft::QuickTerminalHeight(new);
                    self.rows[idx].touched = true;
                }
                RowEffect::None
            }
            // Cycles `Off -> 1 -> .. -> 5 -> Off` (delta = +1) or the reverse
            // (delta = -1), same `cycle` helper every other sample-set row
            // uses. A level change that stays on (`1 -> 2`, `2 -> 3`, …) must
            // re-snap the managed rows to the new pair without disturbing
            // the restore point; only the `Off <-> on` transitions snap/
            // restore the toggle-level machinery itself.
            //
            // `GlassLevel::ALL`, never a literal list: a slice written out
            // here keeps compiling when a level is added and silently drops
            // it off the end of the cycle, leaving it reachable only by
            // hand-editing the config file.
            SettingsRowKind::Glassmorphism => {
                let RowDraft::Glassmorphism(current) = self.rows[idx].draft else {
                    return RowEffect::None;
                };
                let new = cycle(&GlassLevel::ALL, current, delta);
                if new != current {
                    self.rows[idx].draft = RowDraft::Glassmorphism(new);
                    self.rows[idx].touched = true;
                    if new.is_on() {
                        self.snap_glass_managed_rows(new);
                    } else {
                        self.restore_glass_managed_rows();
                    }
                }
                RowEffect::None
            }
            SettingsRowKind::ConfirmQuit => {
                let RowDraft::ConfirmQuit(current) = self.rows[idx].draft else {
                    return RowEffect::None;
                };
                let new = !current;
                self.rows[idx].draft = RowDraft::ConfirmQuit(new);
                self.rows[idx].touched = true;
                RowEffect::None
            }
            SettingsRowKind::SendSelectionSendEnter => {
                let RowDraft::SendSelectionSendEnter(current) = self.rows[idx].draft else {
                    return RowEffect::None;
                };
                let new = !current;
                self.rows[idx].draft = RowDraft::SendSelectionSendEnter(new);
                self.rows[idx].touched = true;
                RowEffect::None
            }
            // R-9: all four rows are persist-only (no runtime-apply path
            // from this row directly — the reload-exempt three still show
            // `Liveness::OnSave` because `ConfigWatcher` re-applies them
            // after the commit lands, not because `adjust` does).
            SettingsRowKind::ScrollbackLimit => {
                let RowDraft::ScrollbackLimit(current) = self.rows[idx].draft else {
                    return RowEffect::None;
                };
                let step = delta.unsigned_abs() as usize * SCROLLBACK_LIMIT_STEP;
                let new = if delta.is_negative() && current == usize::MAX {
                    // `unlimited` steps down to the UI ceiling.
                    SCROLLBACK_LIMIT_MAX
                } else if delta.is_negative() {
                    current.saturating_sub(step)
                } else if current >= SCROLLBACK_LIMIT_MAX {
                    // G2: a config-set value can start above the UI ceiling
                    // (this row's own steps can never produce that, but a
                    // hand-edited config file can) — clamping the increase
                    // down to the ceiling would make the increase key
                    // *decrease* the value, so it's a no-op instead.
                    current
                } else {
                    current.saturating_add(step).min(SCROLLBACK_LIMIT_MAX)
                };
                if new != current {
                    self.rows[idx].draft = RowDraft::ScrollbackLimit(new);
                    self.rows[idx].touched = true;
                }
                RowEffect::None
            }
            SettingsRowKind::CursorStyleBlink => {
                let RowDraft::CursorStyleBlink(current) = self.rows[idx].draft else {
                    return RowEffect::None;
                };
                let new = !current;
                self.rows[idx].draft = RowDraft::CursorStyleBlink(new);
                self.rows[idx].touched = true;
                RowEffect::None
            }
            SettingsRowKind::CursorColor
            | SettingsRowKind::CursorText
            | SettingsRowKind::CursorColorUnfocused => {
                let Some(current) = color_row_text(&self.rows[idx].draft) else {
                    return RowEffect::None;
                };
                let new = cycle(&CURSOR_COLOR_PRESETS, current, delta);
                if new != current {
                    self.rows[idx].draft =
                        with_color_row_text(&self.rows[idx].draft, new.to_string());
                    self.rows[idx].touched = true;
                }
                self.cursor_color_text = None;
                RowEffect::None
            }
            SettingsRowKind::CursorOpacity => {
                let RowDraft::CursorOpacity(current) = self.rows[idx].draft else {
                    return RowEffect::None;
                };
                let new = (current + delta as f32 * OPACITY_STEP).clamp(0.0, 1.0);
                if (new - current).abs() > f32::EPSILON {
                    self.rows[idx].draft = RowDraft::CursorOpacity(new);
                    self.rows[idx].touched = true;
                }
                RowEffect::None
            }
            SettingsRowKind::CursorStyleUnfocused => {
                let RowDraft::CursorStyleUnfocused(current) = self.rows[idx].draft else {
                    return RowEffect::None;
                };
                let new = cycle(
                    &[
                        UnfocusedCursorStyle::BlockHollow,
                        UnfocusedCursorStyle::Block,
                        UnfocusedCursorStyle::Bar,
                        UnfocusedCursorStyle::Underline,
                        UnfocusedCursorStyle::Hidden,
                    ],
                    current,
                    delta,
                );
                if new != current {
                    self.rows[idx].draft = RowDraft::CursorStyleUnfocused(new);
                    self.rows[idx].touched = true;
                }
                RowEffect::None
            }
            SettingsRowKind::CursorAnimation => {
                let RowDraft::CursorAnimation(current) = self.rows[idx].draft else {
                    return RowEffect::None;
                };
                let new = match current {
                    CursorAnimation::None => CursorAnimation::Smooth,
                    CursorAnimation::Smooth => CursorAnimation::None,
                };
                self.rows[idx].draft = RowDraft::CursorAnimation(new);
                self.rows[idx].touched = true;
                RowEffect::None
            }
            SettingsRowKind::MinimumContrast => {
                let RowDraft::MinimumContrast(current) = self.rows[idx].draft else {
                    return RowEffect::None;
                };
                let new = (current + delta as f32 * MINIMUM_CONTRAST_STEP)
                    .clamp(MINIMUM_CONTRAST_MIN, MINIMUM_CONTRAST_MAX);
                if (new - current).abs() > f32::EPSILON {
                    self.rows[idx].draft = RowDraft::MinimumContrast(new);
                    self.rows[idx].touched = true;
                }
                RowEffect::None
            }
            SettingsRowKind::MacosOptionAsAlt => {
                let RowDraft::MacosOptionAsAlt(current) = self.rows[idx].draft else {
                    return RowEffect::None;
                };
                let new = cycle(
                    &[
                        MacosOptionAsAlt::None,
                        MacosOptionAsAlt::Left,
                        MacosOptionAsAlt::Right,
                        MacosOptionAsAlt::Both,
                    ],
                    current,
                    delta,
                );
                if new != current {
                    self.rows[idx].draft = RowDraft::MacosOptionAsAlt(new);
                    self.rows[idx].touched = true;
                }
                RowEffect::None
            }
            SettingsRowKind::ServerEnable => {
                let RowDraft::ServerEnable(current) = self.rows[idx].draft else {
                    return RowEffect::None;
                };
                let new = !current;
                self.rows[idx].draft = RowDraft::ServerEnable(new);
                self.rows[idx].touched = true;
                RowEffect::None
            }
            // Read-only display row (mirrors `ServerTokenCopy`'s "no value
            // to adjust" no-op, see `SettingsRowKind::ServerStatus`'s doc
            // comment): ←→ does nothing, never sets `touched`.
            SettingsRowKind::ServerStatus => RowEffect::None,
            SettingsRowKind::ServerPort => {
                let RowDraft::ServerPort(current) = self.rows[idx].draft else {
                    return RowEffect::None;
                };
                let new = (current as i32 + delta * SERVER_PORT_STEP)
                    .clamp(SERVER_PORT_MIN as i32, SERVER_PORT_MAX as i32)
                    as u16;
                if new != current {
                    self.rows[idx].draft = RowDraft::ServerPort(new);
                    self.rows[idx].touched = true;
                }
                RowEffect::None
            }
            // Mirrors `ServerScopes`'s off-preset fallback below: a
            // hand-edited `server-bind` doesn't have to be `127.0.0.1` or
            // `0.0.0.0` — `cycle`'s shared not-found fallback treats it as
            // sitting at preset index 0 and steps from there.
            SettingsRowKind::ServerBind => {
                let RowDraft::ServerBind(current) = &self.rows[idx].draft else {
                    return RowEffect::None;
                };
                let new = cycle(&SERVER_BIND_PRESETS, current.as_str(), delta);
                if new != current.as_str() {
                    self.rows[idx].draft = RowDraft::ServerBind(new.to_string());
                    self.rows[idx].touched = true;
                }
                RowEffect::None
            }
            // A hand-edited config's `server-scopes` doesn't have to be one
            // of `SERVER_SCOPES_PRESETS` — `cycle`'s shared not-found
            // fallback treats it as sitting at preset index 0 and steps
            // from there, so the first ←→ press from an off-preset value
            // always lands on a real preset instead of panicking or
            // getting stuck.
            SettingsRowKind::ServerScopes => {
                let RowDraft::ServerScopes(current) = &self.rows[idx].draft else {
                    return RowEffect::None;
                };
                let new = cycle(&SERVER_SCOPES_PRESETS, current.as_str(), delta);
                if new != current.as_str() {
                    self.rows[idx].draft = RowDraft::ServerScopes(new.to_string());
                    self.rows[idx].touched = true;
                }
                RowEffect::None
            }
            SettingsRowKind::ServerRemoteAppQr => RowEffect::ShowRemoteAppQr,
            SettingsRowKind::AgentWorkflowGuide => RowEffect::OpenAgentWorkflowGuide,
            SettingsRowKind::FileLinkEditor => {
                use noa_config::FileLinkEditor;
                const EDITORS: [FileLinkEditor; 5] = [
                    FileLinkEditor::Default,
                    FileLinkEditor::Code,
                    FileLinkEditor::Cursor,
                    FileLinkEditor::Zed,
                    FileLinkEditor::Subl,
                ];
                let RowDraft::FileLinkEditor(current) = self.rows[idx].draft else {
                    return RowEffect::None;
                };
                let index = EDITORS
                    .iter()
                    .position(|editor| *editor == current)
                    .unwrap();
                let next = (index as i32 + delta).rem_euclid(EDITORS.len() as i32) as usize;
                if EDITORS[next] != current {
                    self.rows[idx].draft = RowDraft::FileLinkEditor(EDITORS[next]);
                    self.rows[idx].touched = true;
                }
                RowEffect::None
            }
            // Action row (R-2's exception, see `SettingsRowKind::ServerTokenCopy`'s
            // doc comment): never sets `touched` and never rewrites its own
            // draft here — `App` performs the actual clipboard write and
            // reports the outcome back through `set_server_token_copy_status`.
            SettingsRowKind::ServerTokenCopy => RowEffect::CopyServerToken,
            // Free-typed chord text (like `FontFamily`'s query, but with no
            // catalog to cycle through) — ←→ has nothing to step.
            SettingsRowKind::ScratchTerminalKey => RowEffect::None,
            // Cols and rows move together on one ←→ step, same reasoning as
            // `WindowPadding`'s x/y (one row, one gesture; a future increment
            // can split them if that turns out to matter).
            SettingsRowKind::ScratchTerminalSize => {
                let RowDraft::ScratchTerminalSize(cols, rows) = self.rows[idx].draft else {
                    return RowEffect::None;
                };
                let new_cols = (cols as i32 + delta * SCRATCH_TERMINAL_COLS_STEP).clamp(
                    SCRATCH_TERMINAL_COLS_MIN as i32,
                    SCRATCH_TERMINAL_COLS_MAX as i32,
                ) as u16;
                let new_rows = (rows as i32 + delta * SCRATCH_TERMINAL_ROWS_STEP).clamp(
                    SCRATCH_TERMINAL_ROWS_MIN as i32,
                    SCRATCH_TERMINAL_ROWS_MAX as i32,
                ) as u16;
                if new_cols != cols || new_rows != rows {
                    self.rows[idx].draft = RowDraft::ScratchTerminalSize(new_cols, new_rows);
                    self.rows[idx].touched = true;
                }
                RowEffect::None
            }
            // Two-state flip, same shape as `ConfirmQuit` — no runtime apply
            // path from `adjust` itself (see this kind's doc comment).
            SettingsRowKind::ScrollbackPersist => {
                let RowDraft::ScrollbackPersist(current) = self.rows[idx].draft else {
                    return RowEffect::None;
                };
                let new = match current {
                    ScrollbackPersist::Never => ScrollbackPersist::Tail,
                    ScrollbackPersist::Tail => ScrollbackPersist::Never,
                };
                self.rows[idx].draft = RowDraft::ScrollbackPersist(new);
                self.rows[idx].touched = true;
                RowEffect::None
            }
        }
    }

    fn cycle_font_family(&self, current: &str, delta: i32) -> String {
        if self.available_font_families.is_empty() {
            return current.to_string();
        }
        let len = self.available_font_families.len() as i32;
        let idx = self
            .available_font_families
            .iter()
            .position(|f| f == current)
            .map_or(0, |i| i as i32);
        let next = (idx + delta).rem_euclid(len) as usize;
        self.available_font_families[next].clone()
    }

    /// R-28: fuzzy-filter `available_font_families` by `query`, best match
    /// first — reuses [`fuzzy_match`] (AC-39: no second matcher, same
    /// scoring/highlight-position contract as the theme picker/command
    /// palette). Read-only: [`Self::cycle_font_family`]'s ←→ full-list
    /// cycling is unchanged by this — `FontFamily` stays a commit-only row
    /// (`SettingsRowKind::is_live() == false`).
    pub(crate) fn filter_font_families(&self, query: &str) -> Vec<FontMatch> {
        let mut matches: Vec<(i32, FontMatch)> = self
            .available_font_families
            .iter()
            .filter_map(|name| {
                fuzzy_match(query, name).map(|(score, positions)| {
                    (
                        score,
                        FontMatch {
                            name: name.clone(),
                            positions,
                        },
                    )
                })
            })
            .collect();
        matches.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        matches.into_iter().map(|(_, m)| m).collect()
    }

    /// Always a full 574-entry catalog rescan — used only by [`Self::open`],
    /// where there is no previous `filtered` result set to narrow from.
    fn recompute_filtered(&mut self) {
        self.filtered = Arc::new(filter_themes(
            &self.filter,
            &self.favorites,
            self.favorites_only,
            self.attribute_filter,
        ));
        self.highlighted = 0;
    }

    /// R-5: whether the row-search modal sub-state currently owns ↑↓/text
    /// input in `Section::SettingsRows`.
    pub(crate) fn settings_search_active(&self) -> bool {
        self.settings_search_active
    }

    pub(crate) fn settings_filter(&self) -> &str {
        &self.settings_filter
    }

    pub(crate) fn settings_filtered_len(&self) -> usize {
        self.settings_filtered.len()
    }

    pub(crate) fn settings_highlighted_index(&self) -> usize {
        self.settings_highlight
    }

    /// The `SettingsRowKind::ALL`/`rows` index at filtered position `i`, or
    /// `None` past the end (AC-14: an empty result never panics on lookup).
    pub(crate) fn settings_filtered_row_index(&self, i: usize) -> Option<usize> {
        self.settings_filtered.get(i).copied()
    }

    pub(crate) fn settings_list(&self) -> Vec<SettingsListItem> {
        if self.settings_search_active {
            settings_list_items(&self.settings_filtered, self.settings_filter.is_empty())
        } else {
            let all: Vec<usize> = (0..SettingsRowKind::COUNT).collect();
            settings_list_items(&all, true)
        }
    }

    pub(crate) fn settings_list_highlight(&self, list: &[SettingsListItem]) -> Option<usize> {
        let row = if self.settings_search_active {
            *self.settings_filtered.get(self.settings_highlight)?
        } else {
            self.selected_row
        };
        list.iter()
            .position(|item| *item == SettingsListItem::Row(row))
    }

    /// Tab (R-5): enter search (seed the full row list, remember the
    /// pre-search selection) if inactive, or exit *without* confirming if
    /// already active — Addendum B: Tab-exit restores the pre-search
    /// selection, unlike Enter which confirms the highlight (see
    /// [`Self::confirm_settings_search`]). Only meaningful in
    /// `Section::SettingsRows`; Theme mode's Tab never calls this
    /// (`toggle_section` stays its existing no-op).
    pub(crate) fn toggle_settings_search(&mut self) {
        if self.settings_search_active {
            self.settings_search_active = false;
            self.selected_row = self.settings_pre_search_selected;
            self.clear_row_input_state();
            return;
        }
        self.settings_pre_search_selected = self.selected_row;
        self.settings_search_active = true;
        self.settings_filter.clear();
        self.recompute_settings_filtered();
        self.settings_highlight = self
            .settings_filtered
            .iter()
            .position(|&idx| idx == self.selected_row)
            .unwrap_or(0);
        self.clear_row_input_state();
    }

    /// Enter while searching (R-5/Addendum B): commit the highlighted match
    /// as the row selection and leave search. Never touches config/commit —
    /// the router gates this before `commit_theme_settings` ever runs
    /// (Addendum D-3/FM-02). A no-op selection change (but still exits
    /// search) when the filtered list is empty.
    pub(crate) fn confirm_settings_search(&mut self) {
        if let Some(&idx) = self.settings_filtered.get(self.settings_highlight) {
            self.selected_row = idx;
        }
        self.settings_search_active = false;
        self.clear_row_input_state();
    }

    fn recompute_settings_filtered(&mut self) {
        self.settings_filtered = filter_settings_rows(&self.settings_filter);
        self.settings_highlight = 0;
    }

    /// Delete / Cmd+Backspace (R-7): replace the selected row's draft with
    /// [`RowDraft::default_for`]'s `StartupConfig::default()`-derived value
    /// and mark it touched — an explicit reset always marks touched
    /// (AC-19), even when the default happens to equal the untouched
    /// snapshot, so the user's intent is never silently dropped by
    /// `commit_updates()`'s touched-gate. Clears any in-progress digit/path
    /// entry exactly like navigation does (Addendum D-3/FM-06) so a stale
    /// buffer can't resurrect the pre-reset value on the next keystroke. A
    /// no-op (both in effect and in the flash cue) outside
    /// `Section::SettingsRows` or while search is active — search owns the
    /// keyboard's editing semantics while it's up.
    pub(crate) fn reset_selected_row(&mut self, now: Instant) -> RowEffect {
        if self.section != Section::SettingsRows || self.settings_search_active {
            return RowEffect::None;
        }
        let idx = self.selected_row;
        let kind = SettingsRowKind::ALL[idx];
        // `ServerTokenCopy`/`ServerStatus` hold no persisted value —
        // Delete/⌘Backspace resetting either to a default and marking it
        // `touched` would falsely surface a "changes pending" badge for a
        // row `commit_updates` never writes anyway. Treat reset as a no-op
        // here, same as each row's `adjust` never marking `touched`.
        if matches!(
            kind,
            SettingsRowKind::ServerTokenCopy
                | SettingsRowKind::ServerRemoteAppQr
                | SettingsRowKind::ServerStatus
                | SettingsRowKind::AgentWorkflowGuide
        ) {
            return RowEffect::None;
        }
        // Same reason `adjust` refuses these: while `glassmorphism` owns the
        // two transparency keys, resetting one to its default would display
        // — and, being `touched`, write — a value the next reload discards.
        if self.row_is_glass_managed(kind) {
            return RowEffect::None;
        }
        let default = RowDraft::default_for(kind);
        let glass_was_on = self.glass_draft().is_on();
        self.rows[idx].draft = default.clone();
        self.rows[idx].touched = true;
        // Reset is the other way `glassmorphism` can go off (its default is
        // `GlassLevel::Off`), and it has to hand the two managed rows back
        // exactly as the toggle does — otherwise the restore point stays
        // stashed while the rows keep displaying the glass pair, and the
        // next adjustment would edit *that* instead of the user's own value.
        if kind == SettingsRowKind::Glassmorphism && glass_was_on && !self.glass_draft().is_on() {
            self.restore_glass_managed_rows();
        }
        self.clear_row_input_state();
        // G1: `FontFamily`'s default is the empty string, which
        // `commit_updates()` only writes (as a `font-family = ` list reset,
        // B06) when the config had a family to clear. When it had none the
        // save writes nothing, and flashing would tell the user the reset
        // "worked" for a no-op — so that one case skips the flash. Every
        // other row's reset always writes on commit, so it keeps the flash.
        let commits_nothing_on_save = matches!(&self.rows[idx].draft, RowDraft::FontFamily(name)
            if name.is_empty() && self.snapshot.font_family.is_empty());
        if !commits_nothing_on_save {
            self.reset_flash_until = Some(now + RESET_FLASH_DURATION);
        }
        match (kind, default) {
            // Font-size never returns a live `RowEffect` directly — like
            // every other edit to this row, it always routes through the
            // debouncer (`poll_font_size`), per R-9's existing contract.
            (SettingsRowKind::FontSize, RowDraft::FontSize(value)) => {
                self.font_size_debounce.submit(value, now);
                RowEffect::None
            }
            (SettingsRowKind::BackgroundOpacity, RowDraft::BackgroundOpacity(value)) => {
                if self.opaque_at_startup {
                    RowEffect::None
                } else {
                    RowEffect::Opacity(value)
                }
            }
            (SettingsRowKind::BackgroundBlurRadius, RowDraft::BackgroundBlurRadius(value)) => {
                if self.opaque_at_startup {
                    RowEffect::None
                } else {
                    RowEffect::Blur(value)
                }
            }
            (SettingsRowKind::CursorStyle, RowDraft::CursorStyle(value)) => {
                RowEffect::CursorStyle(value)
            }
            (SettingsRowKind::SidebarPreviewLines, RowDraft::SidebarPreviewLines(value)) => {
                RowEffect::SidebarPreviewLines(value)
            }
            (SettingsRowKind::SidebarWidth, RowDraft::SidebarWidth(value)) => {
                RowEffect::SidebarWidth(value)
            }
            (SettingsRowKind::SidebarTabHeight, RowDraft::SidebarTabHeight(value)) => {
                RowEffect::SidebarTabHeight(value)
            }
            (SettingsRowKind::SidebarFontSize, RowDraft::SidebarFontSize(value)) => {
                RowEffect::SidebarFontSize(value)
            }
            (SettingsRowKind::EmberIdleAfter, RowDraft::EmberIdleAfter(value)) => {
                RowEffect::EmberIdleAfter(value)
            }
            _ => RowEffect::None,
        }
    }

    /// R-7/C-5: whether the post-Reset highlight is still showing at `now` —
    /// the view-model build reads this every frame while the overlay is
    /// open.
    pub(crate) fn reset_flash_active(&self, now: Instant) -> bool {
        self.reset_flash_until.is_some_and(|until| now < until)
    }

    /// `App`'s timer tick (mirrors [`Self::poll_font_size`]'s poll shape):
    /// clears an elapsed flash and reports whether it just turned off — a
    /// `true` return means `App` must force one more redraw, since nothing
    /// else would repaint an otherwise-idle overlay right at the deadline.
    pub(crate) fn poll_reset_flash(&mut self, now: Instant) -> bool {
        if self.reset_flash_until.is_some_and(|until| now >= until) {
            self.reset_flash_until = None;
            return true;
        }
        false
    }

    /// The still-pending flash deadline, if any — `App`'s timer tick uses
    /// this to keep re-arming its wake-up until the flash actually clears
    /// (NFR-2: no busy-polling once it has).
    pub(crate) fn reset_flash_deadline(&self) -> Option<Instant> {
        self.reset_flash_until
    }

    /// R-21/NFR-8 (ADR-3): re-filter from `self.filter` after it changed
    /// from `previous_filter`, then mark the highlight moved — unless the
    /// new filter matches nothing, in which case the picker stays empty
    /// without disturbing the last preview (AC-16).
    ///
    /// A forward edit — `self.filter` strictly extends `previous_filter`
    /// (typing ahead) — only rescans the *previous* `filtered` result set
    /// (AC-28): a theme that didn't match the shorter filter can never
    /// match a longer one that starts with it, so the full catalog needs no
    /// second look. Anything else (Backspace breaking the prefix
    /// relationship, a wholesale replace) falls back to a full rescan
    /// (AC-29) — never a narrowed one, which could otherwise hide a theme
    /// the new, unrelated filter should have matched.
    fn refilter_and_mark(&mut self, previous_filter: &str) {
        self.filtered = if self.filter.len() > previous_filter.len()
            && self.filter.starts_with(previous_filter)
        {
            Arc::new(narrow_filtered(
                &self.filtered,
                &self.filter,
                &self.favorites,
                self.favorites_only,
                self.attribute_filter,
            ))
        } else {
            Arc::new(filter_themes(
                &self.filter,
                &self.favorites,
                self.favorites_only,
                self.attribute_filter,
            ))
        };
        self.highlighted = 0;
        if !self.filtered.is_empty() {
            self.highlight_moved = true;
        }
    }

    /// R-29/R-30/AC-52 (Addendum A-2): re-run the fuzzy filter after a
    /// favorites/attribute *condition* changed (⌃⇧F, ⌃D, or an externally
    /// refreshed favorites set via [`Self::set_favorites`]) — always a full
    /// rescan, never [`narrow_filtered`]'s prefix-narrowing: a condition
    /// change can both re-admit a previously-excluded entry and exclude a
    /// previously-included one, which narrowing's "the prior set is a
    /// superset of the answer" assumption doesn't hold for.
    ///
    /// Three-way highlight contract: (a) the highlighted theme is still
    /// present in the new set → track it there, `preview_theme` stays
    /// whatever it was; (b) excluded but the list is non-empty → jump to
    /// index 0 *without* firing a new preview (`highlight_moved` reset, so
    /// `App` won't resolve a new `preview_theme` until the user explicitly
    /// navigates — flipping a filter must never change what's previewed by
    /// itself); (c) empty → AC-16's existing "list empty, last preview
    /// stands" behavior falls out for free (nothing to highlight either
    /// way).
    fn recompute_after_condition_change(&mut self) {
        let previously_highlighted = self
            .filtered
            .get(self.highlighted)
            .map(|m| noa_theme::THEMES[m.index].0);
        self.filtered = Arc::new(filter_themes(
            &self.filter,
            &self.favorites,
            self.favorites_only,
            self.attribute_filter,
        ));
        match previously_highlighted.and_then(|name| {
            self.filtered
                .iter()
                .position(|m| noa_theme::THEMES[m.index].0 == name)
        }) {
            Some(pos) => self.highlighted = pos,
            None => {
                self.highlighted = 0;
                self.highlight_moved = false;
            }
        }
    }

    /// R-29 (⌃⇧F): toggle the "show only favorites" view filter (§4/§5
    /// chip). Never touches `commit_updates()`'s output (AC-40).
    pub(crate) fn toggle_favorites_only(&mut self) {
        self.favorites_only = !self.favorites_only;
        self.recompute_after_condition_change();
    }

    pub(crate) fn favorites_only(&self) -> bool {
        self.favorites_only
    }

    /// R-30 (⌃D): cycle All → Dark → Light → All (ux.md §5).
    pub(crate) fn cycle_attribute_filter(&mut self) {
        self.attribute_filter = match self.attribute_filter {
            None => Some(Attribute::Dark),
            Some(Attribute::Dark) => Some(Attribute::Light),
            Some(Attribute::Light) => None,
        };
        self.recompute_after_condition_change();
    }

    pub(crate) fn attribute_filter(&self) -> Option<Attribute> {
        self.attribute_filter
    }

    /// R-29 (§4): whether `name` is currently favorited — drives the ★
    /// marker in both draw paths.
    pub(crate) fn is_favorite(&self, name: &str) -> bool {
        self.favorites.contains(name)
    }

    /// R-29/ADR-5: `App` calls this after it has persisted a `⌃F` toggle to
    /// the on-disk favorites store — this session never writes the store
    /// itself, only mirrors the freshly updated `Arc`+epoch (the same
    /// "swap in a new immutable snapshot" pattern [`Self::recompute_filtered`]
    /// already uses for `filtered`) and re-runs the condition-change
    /// contract (a `favorites_only` view might now include/exclude the
    /// just-toggled theme).
    pub(crate) fn set_favorites(&mut self, favorites: Arc<HashSet<String>>, epoch: u64) {
        self.favorites = favorites;
        self.favorites_epoch = epoch;
        self.recompute_after_condition_change();
    }

    /// The live `background-opacity` draft (row 1), for `App` to re-apply
    /// alongside a blur-radius change (the two are drawn as a pair, R-10).
    pub(crate) fn live_background_opacity(&self) -> f32 {
        match self.rows[1].draft {
            RowDraft::BackgroundOpacity(v) => v,
            _ => 1.0,
        }
    }

    /// Whether a font-size value is still waiting out its debounce window —
    /// `App`'s timer tick uses this to decide whether to keep re-arming its
    /// wake-up (NFR-2: no busy-polling once the burst has settled).
    pub(crate) fn font_size_debounce_pending(&self) -> bool {
        self.font_size_debounce.is_pending()
    }

    /// R-9/AC-6: poll the font-size debouncer. `App` calls this on its own
    /// schedule (a timer tick while the overlay is open); a `Some` return
    /// means the burst has settled and `App` must apply it via the existing
    /// `runtime_font_size` path.
    pub(crate) fn poll_font_size(&mut self, now: Instant) -> Option<f32> {
        self.font_size_debounce.poll(now)
    }

    /// Esc (R-16): cancel any pending font-size debounce (an unfired value
    /// is discarded, never applied) and return the values `App` must
    /// restore live state to. Row drafts/touched flags need no explicit
    /// reset here — `App` drops the whole session right after this call.
    pub(crate) fn revert(&mut self) -> RevertValues {
        self.font_size_debounce.cancel();
        self.snapshot.clone()
    }

    /// `App`'s callback after handling [`RowEffect::CopyServerToken`]:
    /// record whether the clipboard write actually succeeded, without ever
    /// routing the token itself back through the pure state machine. A
    /// no-op if the session has since navigated off the row or closed
    /// (`self.rows` no longer holding a `ServerTokenCopy` draft can't
    /// happen in practice — the kind is fixed per index — but this stays a
    /// plain index write rather than asserting, matching the rest of this
    /// module's no-panic style).
    pub(crate) fn set_server_token_copy_status(&mut self, status: TokenCopyStatus) {
        let index = SettingsRowKind::ALL
            .iter()
            .position(|kind| *kind == SettingsRowKind::ServerTokenCopy)
            .expect("SettingsRowKind::ALL contains ServerTokenCopy");
        self.rows[index].draft = RowDraft::ServerTokenCopy(status);
    }

    /// Refresh the `ServerStatus` row's display text — `App` calls this
    /// whenever it re-runs `install_ipc_server_if_needed`/
    /// `restart_ipc_server` while this session happens to be open (config
    /// reload's `server-enable`/`server-port`/`server-scopes` diff, or the
    /// panel's own commit landing through that same reload path), so a
    /// toggle reflects in the row within one `ConfigWatcher` poll tick
    /// instead of needing the panel reopened. Never marks `touched` — same
    /// no-value-to-save contract as [`Self::set_server_token_copy_status`].
    pub(crate) fn set_server_status(&mut self, status: String) {
        let index = SettingsRowKind::ALL
            .iter()
            .position(|kind| *kind == SettingsRowKind::ServerStatus)
            .expect("SettingsRowKind::ALL contains ServerStatus");
        self.rows[index].draft = RowDraft::ServerStatus(status);
    }

    /// The current error text set by a failed [`Self::commit`], if any
    /// (AC-23) — `App`'s render path shows this in place of the normal
    /// keybind hint line.
    pub(crate) fn commit_error(&self) -> Option<&str> {
        self.commit_error.as_deref()
    }

    /// Record a commit failure that happened before [`Self::commit`] could
    /// even be called — `App` has no writable config path to try (no home
    /// directory resolvable). Never exercised by [`Self::commit`] itself;
    /// kept separate so `commit`'s error path stays exclusively about the
    /// injected writer failing (AC-23's contract).
    pub(crate) fn set_commit_error(&mut self, message: String) {
        self.commit_error = Some(message);
    }

    /// R-12 step 1 / R-17, NFR-6: the exact config updates a commit should
    /// write — `theme = <highlighted name>` only if it differs from the
    /// theme active before this overlay session (`self.snapshot`), plus one
    /// entry per *touched* row (window-padding contributes two). An
    /// untouched row is never included: its `draft` may equal a CLI-only
    /// override value (the overlay seeds every draft from the live session
    /// value, CLI included), but only an actual edit flips `touched`, so a
    /// CLI override can never leak into the written config just by having
    /// been active while the user changed something else.
    pub(crate) fn commit_updates(&self) -> Vec<(String, String)> {
        let mut updates = Vec::new();
        // R-25/FM-03 (AC-57): gated on `Section::ThemePicker`, not just "is
        // `highlighted_theme_name` non-`None` and different from the
        // snapshot" — a Settings-mode session's `filtered`/`highlighted`
        // can carry a moved position from a *prior* Theme-mode session in
        // the same Tab chain (R-25's carryover, for view continuity across
        // the hop), but Settings mode can never itself change the theme
        // (DEC-2 architecture), so that carried position must never be
        // read as a pending theme diff here regardless of what it is.
        // AC-56 pins the same invariant one layer up (`highlight_moved`
        // stays false in Settings mode); this is the second, independent
        // place a stray theme diff could otherwise leak from.
        if self.section == Section::ThemePicker
            && let Some(name) = self.highlighted_theme_name()
            && name != self.snapshot.theme_name
        {
            // R-34/ADR-4: a `light:X,dark:Y` pair config rewrites only the
            // currently active side, keeping the other side's value intact
            // — never the bare single-name overwrite below, which would
            // silently drop the pair syntax (AC-49/AC-50). `writer::
            // apply_updates` itself needs no change for this: it just
            // replaces the `theme` key's value verbatim, so handing it a
            // pre-built `light:_,dark:_` string is enough (NFR-9).
            match &self.theme_pair {
                Some(ctx) => {
                    let (light, dark) = if ctx.active_is_light {
                        (name, ctx.dark.as_str())
                    } else {
                        (ctx.light.as_str(), name)
                    };
                    updates.push(("theme".to_string(), format!("light:{light},dark:{dark}")));
                }
                None => updates.push(("theme".to_string(), name.to_string())),
            }
        }
        // Rows `glassmorphism` took over mid-session are stashed rather than
        // edited from here on, and the stash keeps whatever the user had
        // already typed into them. Those edits still have to reach disk: with
        // the toggle on they are the *fallback* appearance — what the window
        // returns to the moment glassmorphism is turned back off — so
        // dropping them would silently discard a deliberate setting. The
        // stashed rows commit exactly like any other touched row
        // (`saved_rows`), and count among the unsaved edits the same way.
        for row in self.saved_rows() {
            if !row.touched {
                continue;
            }
            match &row.draft {
                RowDraft::FontSize(v) => updates.push(("font-size".to_string(), format!("{v}"))),
                RowDraft::BackgroundOpacity(v) => {
                    updates.push(("background-opacity".to_string(), format!("{v:.2}")));
                }
                RowDraft::BackgroundBlurRadius(v) => {
                    updates.push(("background-blur-radius".to_string(), v.to_string()));
                }
                RowDraft::BackgroundImage(path) => {
                    updates.push(("background-image".to_string(), path.clone()));
                }
                RowDraft::BackgroundImageOpacity(v) => {
                    updates.push(("background-image-opacity".to_string(), format!("{v:.2}")));
                }
                RowDraft::BackgroundImagePosition(position) => {
                    updates.push((
                        "background-image-position".to_string(),
                        position.keyword().to_string(),
                    ));
                }
                RowDraft::BackgroundImageFit(fit) => {
                    updates.push((
                        "background-image-fit".to_string(),
                        fit.keyword().to_string(),
                    ));
                }
                RowDraft::BackgroundImageRepeat(repeat) => {
                    updates.push(("background-image-repeat".to_string(), repeat.to_string()));
                }
                RowDraft::BackgroundImageInterval(secs) => {
                    updates.push(("background-image-interval".to_string(), secs.to_string()));
                }
                RowDraft::CursorStyle(shape) => {
                    updates.push(("cursor-style".to_string(), shape.keyword().to_string()));
                }
                // An empty name is `RowDraft::default_for`'s reset value
                // ("no override configured"). The writer places an empty
                // `font-family = ` line after the last existing entry and
                // the parser treats it as a list reset (Ghostty parity), so
                // the reset now persists across restarts (B06, 2026-09
                // audit). It is only worth writing when the config actually
                // had a family to clear — a config that never set one must
                // not gain a stray reset line.
                RowDraft::FontFamily(name) if name.is_empty() => {
                    if !self.snapshot.font_family.is_empty() {
                        updates.push(("font-family".to_string(), String::new()));
                    }
                }
                RowDraft::FontFamily(name) => {
                    updates.push(("font-family".to_string(), name.clone()));
                }
                RowDraft::WindowPadding(x, y) => {
                    updates.push(("window-padding-x".to_string(), format!("{x}")));
                    updates.push(("window-padding-y".to_string(), format!("{y}")));
                }
                RowDraft::MacosTitlebarStyle(style) => {
                    updates.push((
                        "macos-titlebar-style".to_string(),
                        style.keyword().to_string(),
                    ));
                }
                RowDraft::SidebarPreviewLines(lines) => {
                    updates.push(("sidebar-preview-lines".to_string(), lines.to_string()));
                }
                RowDraft::SidebarWidth(w) => {
                    updates.push(("sidebar-width".to_string(), format!("{w}")));
                }
                RowDraft::SidebarTabHeight(h) => {
                    updates.push(("sidebar-tab-height".to_string(), format!("{h}")));
                }
                RowDraft::SidebarFontSize(v) => {
                    updates.push(("sidebar-font-size".to_string(), format!("{v}")));
                }
                RowDraft::TabBarPosition(position) => {
                    updates.push((
                        "tab-bar-position".to_string(),
                        position.keyword().to_string(),
                    ));
                }
                RowDraft::QuickTerminalHeight(size) => {
                    updates.push(("quick-terminal-size".to_string(), format!("{size:.2}")));
                }
                RowDraft::Glassmorphism(level) => {
                    updates.push(("glassmorphism".to_string(), level.to_string()));
                }
                RowDraft::ConfirmQuit(confirm) => {
                    updates.push(("confirm-quit".to_string(), confirm.to_string()));
                }
                RowDraft::EmberIdleAfter(secs) => {
                    updates.push(("ember-idle-after".to_string(), secs.to_string()));
                }
                RowDraft::SendSelectionSendEnter(send_enter) => {
                    updates.push((
                        "send-selection-send-enter".to_string(),
                        send_enter.to_string(),
                    ));
                }
                RowDraft::ScrollbackLimit(bytes) => {
                    updates.push((
                        "scrollback-limit-bytes".to_string(),
                        noa_config::scrollback_limit_config_value(*bytes),
                    ));
                }
                RowDraft::CursorStyleBlink(blink) => {
                    updates.push(("cursor-style-blink".to_string(), blink.to_string()));
                }
                RowDraft::CursorColor(text) => {
                    if color_text_is_valid(text) {
                        updates.push(("cursor-color".to_string(), text.trim().to_string()));
                    }
                }
                RowDraft::CursorText(text) => {
                    if color_text_is_valid(text) {
                        updates.push(("cursor-text".to_string(), text.trim().to_string()));
                    }
                }
                RowDraft::CursorOpacity(v) => {
                    updates.push(("cursor-opacity".to_string(), format!("{v:.2}")));
                }
                RowDraft::CursorStyleUnfocused(style) => {
                    updates.push((
                        "cursor-style-unfocused".to_string(),
                        style.keyword().to_string(),
                    ));
                }
                RowDraft::CursorColorUnfocused(text) => {
                    if color_text_is_valid(text) {
                        updates.push((
                            "cursor-color-unfocused".to_string(),
                            text.trim().to_string(),
                        ));
                    }
                }
                RowDraft::CursorAnimation(animation) => {
                    updates.push((
                        "cursor-animation".to_string(),
                        animation.keyword().to_string(),
                    ));
                }
                RowDraft::MinimumContrast(v) => {
                    updates.push(("minimum-contrast".to_string(), format!("{v}")));
                }
                RowDraft::MacosOptionAsAlt(mode) => {
                    updates.push((
                        "macos-option-as-alt".to_string(),
                        mode.keyword().to_string(),
                    ));
                }
                RowDraft::ServerEnable(enabled) => {
                    updates.push(("server-enable".to_string(), enabled.to_string()));
                }
                RowDraft::ServerPort(port) => {
                    updates.push(("server-port".to_string(), port.to_string()));
                }
                RowDraft::ServerBind(bind_addr) => {
                    updates.push(("server-bind".to_string(), bind_addr.clone()));
                }
                RowDraft::ServerScopes(scopes) => {
                    updates.push(("server-scopes".to_string(), scopes.clone()));
                }
                // Never touched (`adjust`/`reset_selected_row` both no-op
                // this kind), so this arm is unreachable in practice — kept
                // explicit rather than folded into a wildcard so a future
                // `RowDraft` variant can't silently skip a real config write
                // by landing here instead.
                RowDraft::ServerTokenCopy(_) => {}
                RowDraft::AgentWorkflowGuide => {}
                RowDraft::FileLinkEditor(editor) => {
                    updates.push(("file-link-editor".to_string(), editor.keyword().to_string()));
                }
                // Same "never touched" contract as `ServerTokenCopy` above.
                RowDraft::ServerStatus(_) => {}
                // Mirrors `FontFamily`'s empty-default skip: an invalid,
                // non-empty chord is never written (validated with the same
                // grammar `noa-config`'s parser and `KeybindEngine` use), so
                // a typo can't silently persist a chord nothing will ever
                // resolve. `none`/`off`/`false` (case-insensitive) are
                // normalized to the empty disable sentinel first — the same
                // sentinels `noa-config`'s own parser and
                // CONFIGURATION.md's documented `scratch-terminal-key`
                // values accept — so typing one of them here doesn't get
                // rejected as "invalid" and silently dropped; it disables
                // the command like the config file would. An empty/
                // normalized value IS meaningful and is written normally.
                RowDraft::ScratchTerminalKey(chord) => {
                    let normalized = normalize_scratch_terminal_key(chord);
                    if normalized.is_empty() || crate::commands::is_valid_keybind_chord(&normalized)
                    {
                        updates.push(("scratch-terminal-key".to_string(), normalized));
                    }
                }
                RowDraft::ScratchTerminalSize(cols, rows) => {
                    updates.push((
                        "scratch-terminal-size".to_string(),
                        format!("{cols}x{rows}"),
                    ));
                }
                RowDraft::ScrollbackPersist(mode) => {
                    updates.push(("scrollback-persist".to_string(), mode.keyword().to_string()));
                }
            }
        }
        updates
    }

    /// Enter's failable step (R-12 step 2): write [`Self::commit_updates`]
    /// through the injected `write` callback (production: a thin closure
    /// over [`noa_config::write_config_updates`]; tests: a spy/failing
    /// closure, AC-8/AC-23) against `config_path`.
    ///
    /// On failure, records [`Self::commit_error`] and returns `None` —
    /// nothing else on `self` changes (no drafts/preview/touched-flag
    /// mutation happens anywhere in this method on the error path), so the
    /// overlay is left exactly as the user last saw it (AC-23). On success,
    /// clears any stale error and returns the writer's receipt for Undo.
    pub(crate) fn commit<T>(
        &mut self,
        config_path: &Path,
        write: &mut ConfigWriteFn<'_, T>,
    ) -> Option<T> {
        let updates = self.commit_updates();
        match write(config_path, &updates) {
            Ok(result) => {
                self.commit_error = None;
                Some(result)
            }
            Err(err) => {
                self.commit_error = Some(format!("Failed to save settings: {err}"));
                None
            }
        }
    }

    /// Cheap, allocation-free identity for
    /// [`crate::macos_overlay::sync_theme_settings`]'s change-detection key
    /// (ADR-2/R-20/NFR-7): every field that can influence
    /// [`crate::macos_overlay::theme_settings_view_model`]'s output funnels
    /// into this hash, so a caller can tell "did the ViewModel just become
    /// stale" without ever constructing one. `filtered`/
    /// `available_font_families` compare by `Arc` pointer identity (ADR-1
    /// replaces the whole `Arc` on every real recompute, never mutates it
    /// in place) rather than hashing every catalog entry.
    ///
    /// Whoever adds a mutator that changes what the ViewModel shows must
    /// add the corresponding field here — AC-60's property test
    /// (`every_mutator_that_changes_state_changes_the_fingerprint`) walks
    /// every existing mutator and asserts this holds; extend it alongside
    /// any new one.
    pub(crate) fn view_fingerprint(&self, hasher: &mut impl Hasher) {
        self.mode.hash(hasher);
        self.section.hash(hasher);
        self.filter.hash(hasher);
        (Arc::as_ptr(&self.filtered) as usize).hash(hasher);
        self.highlighted.hash(hasher);
        self.highlight_moved.hash(hasher);
        self.selected_row.hash(hasher);
        for row in &self.rows {
            std::mem::discriminant(&row.draft).hash(hasher);
            hash_row_draft_value(&row.draft, hasher);
            row.touched.hash(hasher);
        }
        self.commit_error.hash(hasher);
        // R-5 search sub-state: the ViewModel renders the query line, the
        // filtered row subset, and the search highlight, so all of them
        // must funnel in — omitting them freezes the native panel across
        // every search interaction (Tab toggle, ↑↓, typing).
        self.settings_search_active.hash(hasher);
        self.settings_filter.hash(hasher);
        self.settings_filtered.hash(hasher);
        self.settings_highlight.hash(hasher);
        self.font_size_digits.hash(hasher);
        self.background_image_text.hash(hasher);
        self.opaque_at_startup.hash(hasher);
        (Arc::as_ptr(&self.available_font_families) as usize).hash(hasher);
        self.favorites_epoch.hash(hasher);
        self.favorites_only.hash(hasher);
        self.attribute_filter.hash(hasher);
    }

    /// Test-only convenience over [`Self::view_fingerprint`] — a `u64`
    /// digest instead of a raw hasher, so property tests can compare
    /// before/after values with a plain `assert_ne!`.
    #[cfg(test)]
    pub(crate) fn view_fingerprint_u64(&self) -> u64 {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        self.view_fingerprint(&mut hasher);
        hasher.finish()
    }

    /// AC-25/ADR-1 (R-19): the `filtered` list's `Arc` strong count — a
    /// test-only introspection hook proving `Clone` shares the catalog-sized
    /// match list instead of deep-copying it.
    #[cfg(test)]
    pub(crate) fn filtered_arc_strong_count(&self) -> usize {
        Arc::strong_count(&self.filtered)
    }
}

/// Normalize a typed `scratch-terminal-key` value the same way
/// `noa-config`'s parser does for the config-file key (and `sidebar-hotkey`/
/// `quick-terminal-hotkey` before it): `none`/`off`/`false` (trimmed,
/// case-insensitive), or already-empty/whitespace-only text, all become the
/// empty disable sentinel; anything else passes through unchanged (still
/// unvalidated as a chord — the caller checks that separately).
fn normalize_scratch_terminal_key(chord: &str) -> String {
    match chord.trim().to_ascii_lowercase().as_str() {
        "" | "none" | "off" | "false" => String::new(),
        _ => chord.to_string(),
    }
}

fn initial_row_draft(kind: SettingsRowKind, init: &ThemeSettingsInit) -> RowDraft {
    match kind {
        SettingsRowKind::FontSize => RowDraft::FontSize(init.font_size),
        SettingsRowKind::BackgroundOpacity => RowDraft::BackgroundOpacity(init.background_opacity),
        SettingsRowKind::BackgroundBlurRadius => {
            RowDraft::BackgroundBlurRadius(init.background_blur_radius)
        }
        SettingsRowKind::BackgroundImage => {
            RowDraft::BackgroundImage(init.background_image.clone())
        }
        SettingsRowKind::BackgroundImageOpacity => {
            RowDraft::BackgroundImageOpacity(init.background_image_opacity)
        }
        SettingsRowKind::BackgroundImagePosition => {
            RowDraft::BackgroundImagePosition(init.background_image_position)
        }
        SettingsRowKind::BackgroundImageFit => {
            RowDraft::BackgroundImageFit(init.background_image_fit)
        }
        SettingsRowKind::BackgroundImageRepeat => {
            RowDraft::BackgroundImageRepeat(init.background_image_repeat)
        }
        SettingsRowKind::BackgroundImageInterval => {
            RowDraft::BackgroundImageInterval(init.background_image_interval_secs)
        }
        SettingsRowKind::CursorStyle => RowDraft::CursorStyle(init.cursor_style),
        SettingsRowKind::FontFamily => RowDraft::FontFamily(init.font_family.clone()),
        SettingsRowKind::WindowPadding => {
            RowDraft::WindowPadding(init.window_padding_x, init.window_padding_y)
        }
        SettingsRowKind::MacosTitlebarStyle => {
            RowDraft::MacosTitlebarStyle(init.macos_titlebar_style)
        }
        SettingsRowKind::SidebarPreviewLines => {
            RowDraft::SidebarPreviewLines(init.sidebar_preview_lines)
        }
        SettingsRowKind::SidebarWidth => RowDraft::SidebarWidth(init.sidebar_width),
        SettingsRowKind::SidebarTabHeight => RowDraft::SidebarTabHeight(init.sidebar_tab_height),
        SettingsRowKind::SidebarFontSize => RowDraft::SidebarFontSize(init.sidebar_font_size),
        SettingsRowKind::TabBarPosition => RowDraft::TabBarPosition(init.tab_bar_position),
        SettingsRowKind::QuickTerminalHeight => {
            RowDraft::QuickTerminalHeight(init.quick_terminal_size)
        }
        SettingsRowKind::Glassmorphism => RowDraft::Glassmorphism(init.glassmorphism),
        SettingsRowKind::ConfirmQuit => RowDraft::ConfirmQuit(init.confirm_quit),
        SettingsRowKind::SendSelectionSendEnter => {
            RowDraft::SendSelectionSendEnter(init.send_selection_send_enter)
        }
        SettingsRowKind::EmberIdleAfter => RowDraft::EmberIdleAfter(init.ember_idle_after_secs),
        SettingsRowKind::ScrollbackLimit => RowDraft::ScrollbackLimit(init.scrollback_limit),
        SettingsRowKind::CursorStyleBlink => {
            RowDraft::CursorStyleBlink(init.cursor_style_blink.unwrap_or(true))
        }
        SettingsRowKind::CursorColor => RowDraft::CursorColor(init.cursor_color.clone()),
        SettingsRowKind::CursorText => RowDraft::CursorText(init.cursor_text.clone()),
        SettingsRowKind::CursorOpacity => RowDraft::CursorOpacity(init.cursor_opacity),
        SettingsRowKind::CursorStyleUnfocused => {
            RowDraft::CursorStyleUnfocused(init.cursor_style_unfocused)
        }
        SettingsRowKind::CursorColorUnfocused => {
            RowDraft::CursorColorUnfocused(init.cursor_color_unfocused.clone())
        }
        SettingsRowKind::CursorAnimation => RowDraft::CursorAnimation(init.cursor_animation),
        SettingsRowKind::MinimumContrast => RowDraft::MinimumContrast(init.minimum_contrast),
        SettingsRowKind::MacosOptionAsAlt => RowDraft::MacosOptionAsAlt(init.macos_option_as_alt),
        SettingsRowKind::ServerEnable => RowDraft::ServerEnable(init.server_enable),
        SettingsRowKind::ServerStatus => RowDraft::ServerStatus(init.server_status.clone()),
        SettingsRowKind::ServerPort => RowDraft::ServerPort(init.server_port),
        SettingsRowKind::ServerBind => RowDraft::ServerBind(init.server_bind.clone()),
        SettingsRowKind::ServerScopes => RowDraft::ServerScopes(init.server_scopes.clone()),
        SettingsRowKind::ServerRemoteAppQr => RowDraft::ServerTokenCopy(TokenCopyStatus::Idle),
        SettingsRowKind::ServerTokenCopy => RowDraft::ServerTokenCopy(TokenCopyStatus::Idle),
        SettingsRowKind::ScratchTerminalKey => {
            RowDraft::ScratchTerminalKey(init.scratch_terminal_key.clone())
        }
        SettingsRowKind::ScratchTerminalSize => RowDraft::ScratchTerminalSize(
            init.scratch_terminal_size.0,
            init.scratch_terminal_size.1,
        ),
        SettingsRowKind::ScrollbackPersist => RowDraft::ScrollbackPersist(init.scrollback_persist),
        SettingsRowKind::FileLinkEditor => RowDraft::FileLinkEditor(init.file_link_editor),
        SettingsRowKind::AgentWorkflowGuide => RowDraft::AgentWorkflowGuide,
    }
}

/// `row`'s index into [`SettingsRowKind::ALL`] — the same index its draft
/// occupies in [`ThemeSettings::rows`] (the two arrays are kept in lockstep
/// order by construction).
fn row_index(row: SettingsRowKind) -> usize {
    SettingsRowKind::ALL
        .iter()
        .position(|kind| *kind == row)
        .expect("SettingsRowKind::ALL contains every variant")
}

fn is_reload_exempt(row: SettingsRowKind) -> bool {
    matches!(
        row,
        SettingsRowKind::BackgroundImage
            | SettingsRowKind::BackgroundImageOpacity
            | SettingsRowKind::BackgroundImagePosition
            | SettingsRowKind::BackgroundImageFit
            | SettingsRowKind::BackgroundImageRepeat
            | SettingsRowKind::BackgroundImageInterval
            | SettingsRowKind::Glassmorphism
            | SettingsRowKind::ConfirmQuit
            | SettingsRowKind::FileLinkEditor
            | SettingsRowKind::SendSelectionSendEnter
            | SettingsRowKind::QuickTerminalHeight
            | SettingsRowKind::TabBarPosition
            // R-9/Addendum D-1's FM-01 correction: these three are picked up
            // by `ConfigWatcher`'s 500ms poll (`app/config_reload.rs`'s
            // `terminal_policy_inputs_changed`/`cursor_inputs_changed`/
            // `theme_inputs_changed`) after any config write, including the
            // Settings panel's own commit — `macos-option-as-alt` is
            // deliberately absent (read only at pty spawn, genuinely
            // persist-only).
            | SettingsRowKind::ScrollbackLimit
            | SettingsRowKind::CursorStyleBlink
            | SettingsRowKind::MinimumContrast
            // The cursor appearance rows: `theme_inputs_changed` re-resolves
            // the theme the renderer reads them from, and `App::redraw`
            // reads `cursor-animation` from the reloaded config each frame.
            | SettingsRowKind::CursorColor
            | SettingsRowKind::CursorText
            | SettingsRowKind::CursorOpacity
            | SettingsRowKind::CursorStyleUnfocused
            | SettingsRowKind::CursorColorUnfocused
            | SettingsRowKind::CursorAnimation
            // `server-enable`/`server-port`/`server-scopes`: same
            // `ConfigWatcher`-picked-up shape as the three above —
            // `app/config_reload.rs`'s `decide_server_restart` diffs the
            // whole reloaded config unconditionally (not gated by this
            // list), so `App::restart_ipc_server` fires within one poll
            // tick of the panel's commit regardless; this list only decides
            // whether these rows badge `OnSave` (here) or `OnLaunch`.
            | SettingsRowKind::ServerEnable
            | SettingsRowKind::ServerPort
            | SettingsRowKind::ServerBind
            | SettingsRowKind::ServerScopes
            // scratch-terminal kaizen item 3: `App::apply_reloaded_config`'s
            // `scratch_terminal_key_changed` diff rebinds the keybind engine
            // and `App::request_quit`'s explicit teardown/`config_reload.rs`'s
            // unconditional `destroy_scratch_terminal` cover the rest — same
            // "picked up without a restart" shape as the group above.
            | SettingsRowKind::ScratchTerminalKey
            | SettingsRowKind::ScratchTerminalSize
            // `scrollback-persist`: read fresh only when a pane is created,
            // so like the group above there is no running state for this
            // row to apply to directly — `ConfigWatcher`'s normal reload
            // picks up the written value for the next pane, same shape as
            // `ScrollbackLimit`/`CursorStyleBlink`/`MinimumContrast`.
            | SettingsRowKind::ScrollbackPersist
    )
}

/// [`ThemeSettings::view_fingerprint`]'s per-`RowDraft` half — the
/// discriminant itself is hashed by the caller (once, per row), so this
/// only needs each variant's inner value. `f32` fields go through
/// `to_bits()` (floats aren't `Hash`); the `noa_config` enums without a
/// `Hash` impl reuse their existing config-string serializers instead of
/// adding one just for this.
fn hash_row_draft_value(draft: &RowDraft, hasher: &mut impl Hasher) {
    match draft {
        RowDraft::FontSize(v)
        | RowDraft::BackgroundOpacity(v)
        | RowDraft::BackgroundImageOpacity(v)
        | RowDraft::SidebarWidth(v)
        | RowDraft::SidebarTabHeight(v)
        | RowDraft::SidebarFontSize(v)
        | RowDraft::QuickTerminalHeight(v) => v.to_bits().hash(hasher),
        RowDraft::BackgroundBlurRadius(v) => v.hash(hasher),
        RowDraft::BackgroundImage(s) | RowDraft::FontFamily(s) => s.hash(hasher),
        RowDraft::BackgroundImagePosition(position) => {
            position.keyword().hash(hasher);
        }
        RowDraft::BackgroundImageFit(fit) => fit.keyword().hash(hasher),
        RowDraft::BackgroundImageRepeat(v)
        | RowDraft::ConfirmQuit(v)
        | RowDraft::SendSelectionSendEnter(v) => v.hash(hasher),
        // `GlassLevel` has no `Hash` impl (not in its derive list — kept
        // minimal like every other `noa_config` enum here), so reuse its
        // `Display` string the same way the other config enums below do.
        RowDraft::Glassmorphism(level) => level.to_string().hash(hasher),
        RowDraft::BackgroundImageInterval(v) | RowDraft::EmberIdleAfter(v) => v.hash(hasher),
        RowDraft::CursorStyle(shape) => shape.keyword().hash(hasher),
        RowDraft::WindowPadding(x, y) => {
            x.to_bits().hash(hasher);
            y.to_bits().hash(hasher);
        }
        RowDraft::MacosTitlebarStyle(style) => {
            style.keyword().hash(hasher);
        }
        RowDraft::TabBarPosition(position) => position.keyword().hash(hasher),
        RowDraft::SidebarPreviewLines(v) => v.hash(hasher),
        RowDraft::ScrollbackLimit(v) => v.hash(hasher),
        RowDraft::CursorStyleBlink(v) => v.hash(hasher),
        RowDraft::MinimumContrast(v) | RowDraft::CursorOpacity(v) => v.to_bits().hash(hasher),
        RowDraft::CursorColor(s) | RowDraft::CursorText(s) | RowDraft::CursorColorUnfocused(s) => {
            s.hash(hasher)
        }
        RowDraft::CursorStyleUnfocused(style) => style.keyword().hash(hasher),
        RowDraft::CursorAnimation(animation) => animation.keyword().hash(hasher),
        RowDraft::MacosOptionAsAlt(mode) => mode.keyword().hash(hasher),
        RowDraft::ServerEnable(v) => v.hash(hasher),
        RowDraft::ServerStatus(s) | RowDraft::ServerScopes(s) | RowDraft::ServerBind(s) => {
            s.hash(hasher)
        }
        RowDraft::ServerPort(v) => v.hash(hasher),
        RowDraft::ServerTokenCopy(status) => (*status as u8).hash(hasher),
        RowDraft::ScratchTerminalKey(chord) => chord.hash(hasher),
        RowDraft::ScratchTerminalSize(cols, rows) => {
            cols.hash(hasher);
            rows.hash(hasher);
        }
        RowDraft::ScrollbackPersist(mode) => mode.keyword().hash(hasher),
        RowDraft::FileLinkEditor(editor) => editor.keyword().hash(hasher),
        RowDraft::AgentWorkflowGuide => {}
    }
}

/// Cycle `current` to the next (`delta > 0`) or previous (`delta < 0`) value
/// in `order`, wrapping. Falls back to `order[0]` if `current` isn't found
/// (never happens in practice — every row's draft is always one of `order`'s
/// values — but avoids a panic over an `unwrap`).
fn cycle<T: Copy + PartialEq>(order: &[T], current: T, delta: i32) -> T {
    let len = order.len() as i32;
    let idx = order.iter().position(|v| *v == current).unwrap_or(0) as i32;
    let next = (idx + delta).rem_euclid(len);
    order[next as usize]
}

fn adjust_background_image_interval(current: u64, delta: i32) -> u64 {
    let step = BACKGROUND_IMAGE_INTERVAL_STEP_SECS * u64::from(delta.unsigned_abs());
    let next = if delta.is_negative() {
        current.saturating_sub(step)
    } else {
        current.saturating_add(step)
    };
    next.max(noa_config::MIN_BACKGROUND_IMAGE_INTERVAL_SECS)
}

// Test-only scan-scope instrumentation for AC-28/AC-29/NFR-8 (ADR-3):
// `score_and_sort` records how many catalog *candidates* it visited
// (before scoring), so a test can assert the first keystroke scans the
// full 574-entry catalog while a forward-extension edit only rescans the
// previous `filtered` result set, and a non-prefix edit falls back to a
// full rescan again. Thread-local (not a shared static) so parallel test
// threads never see each other's counts.
#[cfg(test)]
thread_local! {
    static SCAN_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn take_scan_count() -> usize {
    SCAN_COUNT.with(|c| c.replace(0))
}

/// Fuzzy-score `indices` against `filter` (reusing [`fuzzy_match`] — no
/// second matcher, per the contract), best match first. Shared by
/// [`filter_themes`] (the full catalog) and [`narrow_filtered`] (a prior
/// result set), so the scoring/sort logic lives in exactly one place.
fn score_and_sort(filter: &str, indices: impl ExactSizeIterator<Item = usize>) -> Vec<ThemeMatch> {
    #[cfg(test)]
    SCAN_COUNT.with(|c| c.set(indices.len()));

    let mut matches: Vec<(i32, ThemeMatch)> = indices
        .filter_map(|index| {
            let name = noa_theme::THEMES[index].0;
            fuzzy_match(filter, name)
                .map(|(score, positions)| (score, ThemeMatch { index, positions }))
        })
        .collect();
    matches.sort_by_key(|b| std::cmp::Reverse(b.0));
    matches.into_iter().map(|(_, m)| m).collect()
}

/// R-5: `SettingsRowKind::ALL` fuzzy-filtered by label, best match first,
/// reusing [`fuzzy_match`] like [`filter_themes`] does. An empty filter
/// matches every row in `ALL` order (AC-15), mirroring `filter_themes`'s own
/// empty-query behavior. Rows whose label does not match but whose
/// description contains the query (case-insensitive) follow, in `ALL`
/// order — so a word that only the description uses ("transparent",
/// "restart") still finds its setting.
fn filter_settings_rows(filter: &str) -> Vec<usize> {
    let mut matches: Vec<(i32, usize)> = SettingsRowKind::ALL
        .iter()
        .enumerate()
        .filter_map(|(index, kind)| {
            fuzzy_match(filter, kind.label()).map(|(score, _)| (score, index))
        })
        .collect();
    matches.sort_by_key(|b| std::cmp::Reverse(b.0));
    let mut rows: Vec<usize> = matches.into_iter().map(|(_, idx)| idx).collect();
    let needle = filter.trim().to_lowercase();
    if !needle.is_empty() {
        let described = SettingsRowKind::ALL
            .iter()
            .enumerate()
            .filter(|(index, kind)| {
                !rows.contains(index) && kind.description().to_lowercase().contains(&needle)
            })
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        rows.extend(described);
    }
    rows
}

/// R-29/R-30: whether catalog entry `index` survives the current
/// favorites-only / attribute view filters — applied *before* fuzzy scoring
/// in both [`filter_themes`] and [`narrow_filtered`], so those conditions
/// narrow the same candidate set the fuzzy text query then scores (and the
/// AC-28/29 scan-count instrumentation reflects the post-condition
/// candidate count, not the raw 574). A no-op predicate (always `true`) when
/// neither condition is active, which is every existing call site before
/// this increment — preserves their exact prior scan counts.
fn matches_conditions(
    index: usize,
    favorites: &HashSet<String>,
    favorites_only: bool,
    attribute_filter: Option<Attribute>,
) -> bool {
    if favorites_only && !favorites.contains(noa_theme::THEMES[index].0) {
        return false;
    }
    if let Some(attr) = attribute_filter
        && attribute_of(&noa_theme::THEMES[index].1) != attr
    {
        return false;
    }
    true
}

/// The full theme catalog fuzzy-filtered by `filter`, narrowed first by the
/// favorites/attribute view conditions (R-29/R-30). An empty filter matches
/// every surviving entry in catalog order (score 0, no highlight), mirroring
/// [`crate::command_palette::command_palette_matches`]'s empty-query
/// behavior.
fn filter_themes(
    filter: &str,
    favorites: &HashSet<String>,
    favorites_only: bool,
    attribute_filter: Option<Attribute>,
) -> Vec<ThemeMatch> {
    let candidates: Vec<usize> = (0..noa_theme::THEMES.len())
        .filter(|&index| matches_conditions(index, favorites, favorites_only, attribute_filter))
        .collect();
    score_and_sort(filter, candidates.into_iter())
}

/// R-21/ADR-3: re-score only `prior`'s entries against `filter` — used when
/// `filter` is a strict extension of the filter that produced `prior`
/// (AC-28): a theme that didn't match the shorter filter can never match a
/// longer one that starts with it. Re-applies the same view conditions
/// `prior` was already built under (a no-op filter in practice, since
/// conditions never change between two calls this narrows between — only
/// [`ThemeSettings::recompute_after_condition_change`]'s full rescan runs
/// when they do), keeping this and [`filter_themes`] symmetric.
fn narrow_filtered(
    prior: &[ThemeMatch],
    filter: &str,
    favorites: &HashSet<String>,
    favorites_only: bool,
    attribute_filter: Option<Attribute>,
) -> Vec<ThemeMatch> {
    let candidates: Vec<usize> = prior
        .iter()
        .map(|m| m.index)
        .filter(|&index| matches_conditions(index, favorites, favorites_only, attribute_filter))
        .collect();
    score_and_sort(filter, candidates.into_iter())
}
