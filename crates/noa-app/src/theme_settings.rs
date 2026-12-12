//! Theme-settings overlay (theme-settings-ui) — the GUI-agnostic half.
//! Mirrors `command_palette.rs`/`search_prompt.rs`: pure state + pure logic
//! with no winit/window/GPU types, so the state machine is unit-testable
//! without a display. `App` owns a `ThemeSettingsSession` wrapping
//! [`ThemeSettings`]; its `KeyboardInput` handler drives it, applies the
//! live-preview side effects ([`RowEffect`]) to `GpuState`/live terminals,
//! and feeds the rendered result into the overlay card (mirroring the
//! command palette's own card).
//!
//! Increment D landed the picker/rows/live-preview/Esc-revert state machine
//! plus the sample-pane data (R-1..R-11, R-16). Increment E adds the Enter
//! commit sequence's pure half: [`ThemeSettings::commit_updates`] (the
//! config write's payload) and [`ThemeSettings::commit`] (the injectable
//! write call itself, R-12); `App::commit_theme_settings`
//! (`app/input_ops.rs`) drives the GPU/window side effects that follow a
//! successful write.

mod rich;
mod rows;
mod sample;
mod state;

pub(crate) use rich::{
    ATTRIBUTE_CHIP_HINT, Attribute, AttributeChipSegment, CURRENT_THEME_NOTE, FOOTER_KEY_BACKTAB,
    FooterHintLine, GLASS_MANAGED_NOTE, INVALID_VALUE_NOTE, attribute_chip_segments, attribute_of,
    contrast_label, favorites_chip_label, footer_hint_list, match_count_label, sample_lines,
    unsaved_label,
};
#[cfg(test)]
pub(crate) use rich::{footer_text, settings_footer_hints};
pub(crate) use rows::{
    Liveness, RestartReason, RevertValues, RowDraft, RowEffect, Section, SettingsListItem,
    SettingsRow, SettingsRowKind, ThemePairContext, ThemeSettingsCarryover, ThemeSettingsInit,
    ThemeSettingsMode, TokenCopyStatus, color_text, format_server_status, settings_list_window,
    settings_row_display_value,
};
pub(crate) use sample::{Swatch, sample_swatches};
#[cfg(test)]
pub(crate) use state::take_scan_count;
pub(crate) use state::{ThemeSettings, WHEEL_ROW_THRESHOLD};

#[cfg(test)]
pub(crate) mod tests;
