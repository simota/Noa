use super::model::{
    CARD_PAD_H, ModalAxActions, NativeOverlayCache, OverlayColors, PALETTE_WIDTH, PaneRectPt,
    ProcessMonitorRowView, ProcessMonitorViewModel, THEME_SETTINGS_WIDTH, TITLE_PROMPT_HINT,
    format_ax_item, format_dialog_announcement, overlay_scroll_window, palette_columns,
    palette_query_caret, theme_settings_caret, theme_settings_view_model, title_prompt_caret,
};
use super::sync::{
    ClearedOverlays, clear_overlays_decision, confirm_sync_decision, palette_sync_decision,
    process_monitor_sync_decision, theme_settings_sync_decision, title_prompt_sync_decision,
};
use crate::theme_settings::{Liveness, ThemeSettings, ThemeSettingsInit, ThemeSettingsMode};
use noa_render::{CommandPaletteSnapshot, ConfirmDialogSnapshot, PaletteRow};

fn palette_snapshot(entries: usize) -> CommandPaletteSnapshot {
    CommandPaletteSnapshot {
        query: String::new(),
        rows: (0..entries)
            .map(|index| PaletteRow::Entry {
                title: format!("Result {index}"),
                hint: None,
                match_positions: Vec::new(),
                enabled: true,
            })
            .collect(),
        selected: 0,
        total_entries: entries,
        query_caret: None,
    }
}

fn settings_init() -> ThemeSettingsInit {
    ThemeSettingsInit {
        mode: ThemeSettingsMode::Settings,
        current_theme: "3024 Day".to_string(),
        font_size: 14.0,
        cursor_style: noa_config::CursorShape::Block,
        // Opaque (1.0) by default, matching `theme_settings/tests.rs`'s own
        // `settings_init` convention — the C-6 opaque downgrade is what
        // most tests here are NOT trying to exercise, so the liveness test
        // below uses `transparent_settings_init` instead.
        background_opacity: 1.0,
        background_blur_radius: 0,
        configured_background_opacity: 1.0,
        configured_background_blur_radius: 0,
        window_created_transparent: false,
        background_image: String::new(),
        background_image_opacity: 1.0,
        background_image_position: noa_config::BackgroundImagePosition::Center,
        background_image_fit: noa_config::BackgroundImageFit::Contain,
        background_image_repeat: false,
        background_image_interval_secs: noa_config::DEFAULT_BACKGROUND_IMAGE_INTERVAL_SECS,
        ember_idle_after_secs: 0,
        window_padding_x: 2.0,
        window_padding_y: 2.0,
        macos_titlebar_style: noa_config::MacosTitlebarStyle::Native,
        sidebar_preview_lines: noa_config::DEFAULT_SIDEBAR_PREVIEW_LINES,
        sidebar_width: noa_config::DEFAULT_SIDEBAR_WIDTH,
        sidebar_tab_height: noa_config::DEFAULT_SIDEBAR_TAB_HEIGHT,
        sidebar_font_size: noa_config::DEFAULT_SIDEBAR_FONT_SIZE,
        tab_bar_position: noa_config::TabBarPosition::Top,
        quick_terminal_size: 0.4,
        glassmorphism: noa_config::GlassLevel::Off,
        confirm_quit: true,
        send_selection_send_enter: false,
        file_link_editor: noa_config::FileLinkEditor::Default,
        font_family: "Menlo".to_string(),
        available_font_families: Vec::new(),
        scrollback_limit: noa_config::DEFAULT_SCROLLBACK_LIMIT,
        cursor_style_blink: None,
        cursor_color: String::new(),
        cursor_text: String::new(),
        cursor_opacity: 1.0,
        cursor_style_unfocused: noa_core::UnfocusedCursorStyle::BlockHollow,
        cursor_color_unfocused: String::new(),
        cursor_animation: noa_core::CursorAnimation::None,
        minimum_contrast: noa_config::DEFAULT_MINIMUM_CONTRAST,
        macos_option_as_alt: noa_config::MacosOptionAsAlt::None,
        server_enable: false,
        server_port: noa_config::DEFAULT_SERVER_PORT,
        server_bind: noa_config::DEFAULT_SERVER_BIND.to_string(),
        server_scopes: "read".to_string(),
        server_status: "Stopped".to_string(),
        scratch_terminal_key: "cmd+shift+t".to_string(),
        scratch_terminal_size: (100, 25),
        scrollback_persist: noa_config::ScrollbackPersist::default(),
        theme_pair: None,
        carryover: None,
        favorites: std::sync::Arc::new(std::collections::HashSet::new()),
        favorites_epoch: 0,
    }
}

/// A transparent-started variant of [`settings_init`] — the C-6 opaque
/// downgrade never applies, so every row's [`Liveness`] matches the static
/// `is_live()` classification.
fn transparent_settings_init() -> ThemeSettingsInit {
    ThemeSettingsInit {
        background_opacity: 0.9,
        configured_background_opacity: 0.9,
        // R-11's gate reads the window's creation-time capability now, not
        // this opacity — a session over a see-through window.
        window_created_transparent: true,
        ..settings_init()
    }
}

// AC-7: opening the overlay (nothing touched yet) already carries every
// row's live/next-launch/on-save classification — zero-lie display from
// the first frame. Fix F1: only the three genuine persist-only rows read
// `OnLaunch`; every other non-live row reads `OnSave`.
#[test]
fn view_model_rows_carry_liveness_before_anything_is_touched() {
    let state = ThemeSettings::open(transparent_settings_init());
    let vm = theme_settings_view_model(&state);

    assert_eq!(vm.rows.len(), crate::theme_settings::SettingsRowKind::COUNT);
    for (idx, kind) in crate::theme_settings::SettingsRowKind::ALL
        .iter()
        .enumerate()
    {
        let expected = if kind.is_live() {
            Liveness::Live
        } else if matches!(
            kind,
            crate::theme_settings::SettingsRowKind::FontFamily
                | crate::theme_settings::SettingsRowKind::WindowPadding
                | crate::theme_settings::SettingsRowKind::MacosTitlebarStyle
                | crate::theme_settings::SettingsRowKind::MacosOptionAsAlt
        ) {
            Liveness::OnLaunch
        } else {
            Liveness::OnSave
        };
        assert_eq!(vm.rows[idx].liveness, expected, "{kind:?}");
    }
}

// AC-8: editing a live row leaves its badge classification unchanged.
#[test]
fn view_model_liveness_is_unaffected_by_editing_a_live_row() {
    let mut state = ThemeSettings::open(settings_init());
    state.adjust(1, std::time::Instant::now()); // row 0 = FontSize (live)
    let vm = theme_settings_view_model(&state);

    assert_eq!(vm.rows[0].liveness, Liveness::Live);
}

#[test]
fn view_model_includes_live_idle_ember_row() {
    let state = ThemeSettings::open(settings_init());
    let vm = theme_settings_view_model(&state);
    let idx = crate::theme_settings::SettingsRowKind::ALL
        .iter()
        .position(|kind| *kind == crate::theme_settings::SettingsRowKind::EmberIdleAfter)
        .unwrap();
    assert_eq!(vm.rows[idx].liveness, Liveness::Live);
    assert_eq!(vm.rows[idx].label, "Idle Ember");
    assert_eq!(vm.rows[idx].value, "Off");
}

// AC-17: outside search, `selected_description` matches
// `SettingsRowKind::ALL[selected_row].description()`.
#[test]
fn view_model_selected_description_matches_the_selected_row() {
    let mut state = ThemeSettings::open(settings_init());
    state.move_down();
    state.move_down();
    let vm = theme_settings_view_model(&state);

    assert_eq!(
        vm.selected_description,
        crate::theme_settings::SettingsRowKind::ALL[state.selected_row()].description()
    );
}

// R-5: while search is active, `settings_visible` carries the fuzzy-
// filtered subset (not the full row list), and the highlighted match is the
// row flagged `selected` — the two index spaces (search highlight vs
// `selected_row`) converge into one flag for rendering.
#[test]
fn view_model_settings_visible_reflects_the_active_search_filter() {
    let mut state = ThemeSettings::open(settings_init());
    state.toggle_settings_search();
    // "cursor style" (not a shorter prefix): `fuzzy_match` is a subsequence
    // matcher, and a shorter query also scatter-matches unrelated labels
    // (see `theme_settings::tests::search_filters_rows_by_label_fuzzy_match`'s
    // comment, including R-9's "Cursor Blink" row) — this asserts the
    // unambiguous single-match case.
    state.push_text("cursor style", std::time::Instant::now());
    let vm = theme_settings_view_model(&state);

    assert_eq!(vm.settings_visible.len(), 1);
    let row_idx = vm.settings_visible[0];
    assert_eq!(
        vm.rows[row_idx].label,
        crate::theme_settings::SettingsRowKind::CursorStyle.label()
    );
    assert!(vm.rows[row_idx].selected);
    assert!(vm.search_active);
    assert_eq!(vm.search_query, "cursor style");
}

#[test]
fn settings_search_exposes_editor_choice_and_agent_guide() {
    for (query, label, value, liveness) in [
        (
            "file link editor",
            "File Link Editor",
            "Cursor",
            Liveness::OnSave,
        ),
        (
            "agent workflows",
            "Agent Workflows",
            "Open Guide",
            Liveness::Live,
        ),
    ] {
        let mut state = ThemeSettings::open(ThemeSettingsInit {
            file_link_editor: noa_config::FileLinkEditor::Cursor,
            ..settings_init()
        });
        state.toggle_settings_search();
        state.push_text(query, std::time::Instant::now());
        let model = theme_settings_view_model(&state);
        assert_eq!(model.settings_visible.len(), 1);
        let row = &model.rows[model.settings_visible[0]];
        assert_eq!(row.label, label);
        assert_eq!(row.value, value);
        assert_eq!(row.liveness, liveness);
        assert!(row.selected);
    }
}

fn test_colors() -> OverlayColors {
    OverlayColors {
        surface_fg: [1.0, 1.0, 1.0, 1.0],
        muted: [0.5, 0.5, 0.5, 1.0],
        accent: [0.2, 0.4, 0.8, 1.0],
        danger: [0.8, 0.2, 0.2, 1.0],
        selected_bg: [0.3, 0.3, 0.3, 1.0],
        surface_bg: [0.1, 0.1, 0.1, 1.0],
        border: [0.4, 0.4, 0.4, 1.0],
    }
}

fn test_rect() -> PaneRectPt {
    PaneRectPt {
        x: 0.0,
        y: 0.0,
        w: 800.0,
        h: 600.0,
    }
}

fn test_theme_settings_init() -> ThemeSettingsInit {
    ThemeSettingsInit {
        mode: ThemeSettingsMode::Theme,
        current_theme: noa_theme::THEMES[0].0.to_string(),
        font_size: 14.0,
        cursor_style: noa_config::CursorShape::Block,
        background_opacity: 1.0,
        background_blur_radius: 0,
        configured_background_opacity: 1.0,
        configured_background_blur_radius: 0,
        window_created_transparent: false,
        background_image: String::new(),
        background_image_opacity: 1.0,
        background_image_position: noa_config::BackgroundImagePosition::Center,
        background_image_fit: noa_config::BackgroundImageFit::Contain,
        background_image_repeat: false,
        background_image_interval_secs: noa_config::DEFAULT_BACKGROUND_IMAGE_INTERVAL_SECS,
        ember_idle_after_secs: 0,
        window_padding_x: 2.0,
        window_padding_y: 2.0,
        macos_titlebar_style: noa_config::MacosTitlebarStyle::Native,
        sidebar_preview_lines: noa_config::DEFAULT_SIDEBAR_PREVIEW_LINES,
        sidebar_width: noa_config::DEFAULT_SIDEBAR_WIDTH,
        sidebar_tab_height: noa_config::DEFAULT_SIDEBAR_TAB_HEIGHT,
        sidebar_font_size: noa_config::DEFAULT_SIDEBAR_FONT_SIZE,
        tab_bar_position: noa_config::TabBarPosition::Top,
        quick_terminal_size: 0.4,
        glassmorphism: noa_config::GlassLevel::Off,
        confirm_quit: true,
        send_selection_send_enter: false,
        file_link_editor: noa_config::FileLinkEditor::Default,
        font_family: "Menlo".to_string(),
        available_font_families: Vec::new(),
        scrollback_limit: noa_config::DEFAULT_SCROLLBACK_LIMIT,
        cursor_style_blink: None,
        cursor_color: String::new(),
        cursor_text: String::new(),
        cursor_opacity: 1.0,
        cursor_style_unfocused: noa_core::UnfocusedCursorStyle::BlockHollow,
        cursor_color_unfocused: String::new(),
        cursor_animation: noa_core::CursorAnimation::None,
        minimum_contrast: noa_config::DEFAULT_MINIMUM_CONTRAST,
        macos_option_as_alt: noa_config::MacosOptionAsAlt::None,
        server_enable: false,
        server_port: noa_config::DEFAULT_SERVER_PORT,
        server_bind: noa_config::DEFAULT_SERVER_BIND.to_string(),
        server_scopes: "read".to_string(),
        server_status: "Stopped".to_string(),
        scratch_terminal_key: "cmd+shift+t".to_string(),
        scratch_terminal_size: (100, 25),
        scrollback_persist: noa_config::ScrollbackPersist::default(),
        theme_pair: None,
        carryover: None,
        favorites: std::sync::Arc::new(std::collections::HashSet::new()),
        favorites_epoch: 0,
    }
}

// AC-26/NFR-7 (R-20, ADR-2): a second sync of the exact same state — the
// idempotent-frame case `App::redraw` hits every frame the overlay sits
// open without changing — must not build a new `ThemeSettingsViewModel` at
// all. `theme_settings_sync_decision` returning `None` is that witness (a
// `Some` would mean a fresh ViewModel got built).
#[test]
fn idempotent_frame_never_rebuilds_the_view_model() {
    let settings = ThemeSettings::open(test_theme_settings_init());
    let colors = test_colors();
    let mut cache = NativeOverlayCache::default();

    let first = theme_settings_sync_decision(&mut cache, Some((&settings, test_rect())), &colors);
    assert!(
        first.is_some(),
        "the first sync always builds (no prior cache)"
    );

    let second = theme_settings_sync_decision(&mut cache, Some((&settings, test_rect())), &colors);
    assert!(
        second.is_none(),
        "an unchanged frame must not rebuild the ViewModel"
    );
}

// AC-27 (R-20): a real state change (the highlight moving) must never be
// missed by the lightweight fingerprint comparison.
#[test]
fn changed_state_always_rebuilds_the_view_model() {
    let mut settings = ThemeSettings::open(test_theme_settings_init());
    let colors = test_colors();
    let mut cache = NativeOverlayCache::default();

    theme_settings_sync_decision(&mut cache, Some((&settings, test_rect())), &colors);
    settings.move_down();

    let after_change =
        theme_settings_sync_decision(&mut cache, Some((&settings, test_rect())), &colors);
    assert!(
        after_change.is_some(),
        "a real highlight change must be detected and rebuild the ViewModel"
    );
}

// AC-58/NFR-7 (FM-05): the debug rebuild counter increments exactly once
// per true state change dispatched through the sync decision, and stays
// flat across idempotent frames.
#[cfg(debug_assertions)]
#[test]
fn rebuild_counter_tracks_true_state_changes_only() {
    let mut settings = ThemeSettings::open(test_theme_settings_init());
    let colors = test_colors();
    let mut cache = NativeOverlayCache::default();

    theme_settings_sync_decision(&mut cache, Some((&settings, test_rect())), &colors);
    assert_eq!(cache.theme_settings_rebuild_count(), 1);

    theme_settings_sync_decision(&mut cache, Some((&settings, test_rect())), &colors);
    assert_eq!(
        cache.theme_settings_rebuild_count(),
        1,
        "an idempotent sync must not bump the rebuild counter"
    );

    settings.move_down();
    theme_settings_sync_decision(&mut cache, Some((&settings, test_rect())), &colors);
    assert_eq!(cache.theme_settings_rebuild_count(), 2);
}

#[test]
fn scroll_window_clamps_and_centers() {
    // Short lists show everything.
    assert_eq!(overlay_scroll_window(5, 2, 12), (0, 5));
    // Long lists center the selection…
    assert_eq!(overlay_scroll_window(40, 20, 12), (14, 12));
    // …and clamp at both ends.
    assert_eq!(overlay_scroll_window(40, 0, 12), (0, 12));
    assert_eq!(overlay_scroll_window(40, 39, 12), (28, 12));
}

#[test]
fn pane_rect_pt_scales_from_px() {
    let rect = PaneRectPt::from_px(200, 100, 800, 600, 2.0);
    assert_eq!(rect.x, 100.0);
    assert_eq!(rect.y, 50.0);
    assert_eq!(rect.w, 400.0);
    assert_eq!(rect.h, 300.0);
}

// N12: the modal caret anchors land inside their card's input row, not at
// the terminal cursor, and advance with the typed text.
#[test]
fn modal_caret_anchors_sit_in_the_input_row_and_follow_the_text() {
    let pane = PaneRectPt {
        x: 0.0,
        y: 0.0,
        w: 1200.0,
        h: 800.0,
    };
    let card_x = (1200.0 - PALETTE_WIDTH) / 2.0;
    let snapshot = palette_snapshot(0);
    let empty = palette_query_caret(pane, &snapshot, 0);
    assert_eq!(empty.x, card_x + CARD_PAD_H + 22.0);
    assert_eq!(empty.y, 800.0 * 0.14 + 13.0);
    let typed = palette_query_caret(pane, &snapshot, 10);
    assert!(typed.x > empty.x && typed.y == empty.y);

    let title = title_prompt_caret(pane, 0);
    assert_eq!(title.x, 600.0);
    assert_eq!(title.y, 800.0 * 0.30 + 40.0);
    assert!(title_prompt_caret(pane, 4).x > title.x);

    let theme_state = ThemeSettings::open(ThemeSettingsInit {
        mode: ThemeSettingsMode::Theme,
        ..settings_init()
    });
    let theme = theme_settings_caret(pane, &theme_state);
    assert_eq!(theme.x, (1200.0 - THEME_SETTINGS_WIDTH) / 2.0 + 20.0);
    assert_eq!(theme.y, 298.0);

    // A pane narrower than the card clamps the card to the pane's width
    // minus its margins; the caret must stay inside it.
    let narrow = PaneRectPt {
        x: 0.0,
        y: 0.0,
        w: 400.0,
        h: 300.0,
    };
    let caret = palette_query_caret(narrow, &snapshot, 0);
    assert!(caret.x >= 16.0 && caret.x < 400.0 - 16.0);
    assert!(caret.y > 0.0 && caret.y < 300.0);
}

#[test]
fn theme_caret_uses_filtered_rows_short_panes_and_settings_search_layout() {
    let pane = PaneRectPt {
        x: 0.0,
        y: 0.0,
        w: 1200.0,
        h: 800.0,
    };
    let mut theme = ThemeSettings::open(ThemeSettingsInit {
        mode: ThemeSettingsMode::Theme,
        ..settings_init()
    });
    // Eight displayed rows give a 332pt card; a 300pt pane fits five rows
    // in a 260pt card. Both anchors sit 64pt below the actual card top.
    assert_eq!(theme_settings_caret(pane, &theme).y, 298.0);
    assert_eq!(
        theme_settings_caret(PaneRectPt { h: 300.0, ..pane }, &theme).y,
        84.0
    );
    theme.push_text("no-such-theme-999999999", std::time::Instant::now());
    assert_eq!(theme.filtered_len(), 0);
    // Empty lists retain one row: 106 + 24 + 34 = 164pt.
    assert_eq!(theme_settings_caret(pane, &theme).y, 382.0);

    let mut settings = ThemeSettings::open(settings_init());
    settings.toggle_settings_search();
    settings.push_text("no-such-setting-999999999", std::time::Instant::now());
    assert!(settings.settings_search_active());
    assert_eq!(settings.settings_filtered_len(), 0);
    // Settings reserve two description lines (SET-8), yielding 157pt; the
    // search input reuses the 46pt search-hint line rather than adding one.
    assert_eq!(theme_settings_caret(pane, &settings).y, 367.5);
}

#[test]
fn palette_caret_uses_twelve_result_rows_in_a_short_pane() {
    let pane = PaneRectPt {
        h: 400.0,
        ..test_rect()
    };
    // Twelve 26pt entries + 12pt list padding + 45pt query/rule = 369pt.
    // The card starts at 400 - 369 = 31pt, and the query at 31 + 13 = 44pt.
    assert_eq!(palette_query_caret(pane, &palette_snapshot(12), 10).y, 44.0);
}

#[test]
fn palette_caret_tracks_visible_headers_selection_and_pane_height() {
    let pane = PaneRectPt {
        h: 400.0,
        ..test_rect()
    };
    let mut snapshot = palette_snapshot(20);
    snapshot.rows[0] = PaletteRow::Header {
        label: "Commands".to_string(),
    };
    // One 24pt header and eleven 26pt entries make a 367pt card.
    assert_eq!(palette_query_caret(pane, &snapshot, 0).y, 46.0);
    snapshot.selected = 19;
    // Scrolling the header out replaces it with a 26pt entry.
    assert_eq!(palette_query_caret(pane, &snapshot, 0).y, 44.0);
    assert_eq!(palette_query_caret(pane, &palette_snapshot(0), 0).y, 69.0);

    let short = PaneRectPt { h: 300.0, ..pane };
    // Eight entries fit (265pt card), placing the query at 35 + 13pt.
    assert_eq!(palette_query_caret(short, &snapshot, 0).y, 48.0);
    let tiny = PaneRectPt { h: 100.0, ..pane };
    // The card height is capped at pane.h - 24 even at the three-row floor.
    assert!((palette_query_caret(tiny, &snapshot, 0).y - 27.0).abs() < 1e-9);
}

#[test]
fn confirm_dialog_ax_focuses_announces_transitions_and_closes() {
    let colors = test_colors();
    let rect = test_rect();
    let mut cache = NativeOverlayCache::default();
    assert!(!cache.has_modal());

    let quit = ConfirmDialogSnapshot {
        message: "Quit Noa?".to_string(),
        hint: "Enter / Y to quit · Esc / N to cancel".to_string(),
    };
    let open = confirm_sync_decision(&mut cache, Some((&quit, rect)), &colors)
        .expect("opening confirm dialog emits AX actions");
    assert!(cache.has_modal());
    assert!(open.focus_modal);
    assert!(open.layout_changed);
    assert_eq!(
        open.announcement,
        Some((
            "Quit Noa? Enter / Y to quit · Esc / N to cancel".to_string(),
            true,
        ))
    );

    // Resizing the pane while the same dialog stays open rebuilds geometry
    // without re-announcing or re-stealing focus.
    let resized = PaneRectPt { w: 900.0, ..rect };
    let on_resize = confirm_sync_decision(&mut cache, Some((&quit, resized)), &colors)
        .expect("resize changes hash");
    assert_eq!(on_resize, ModalAxActions::default());

    // Transitioning directly to a different confirmation prompt re-focuses
    // and announces the new prompt.
    let paste = ConfirmDialogSnapshot {
        message: "Paste 3 line(s) of text?".to_string(),
        hint: "Enter / Y to paste · Esc / N to cancel".to_string(),
    };
    let switched = confirm_sync_decision(&mut cache, Some((&paste, resized)), &colors)
        .expect("switching dialog emits AX actions");
    assert!(switched.focus_modal);
    assert_eq!(
        switched.announcement,
        Some((
            "Paste 3 line(s) of text? Enter / Y to paste · Esc / N to cancel".to_string(),
            true,
        ))
    );

    let closed = confirm_sync_decision(&mut cache, None, &colors)
        .expect("closing confirm dialog emits layout change");
    assert!(!cache.has_modal());
    assert!(!closed.focus_modal);
    assert!(closed.layout_changed);
    assert_eq!(closed.announcement, None);
}

#[test]
fn palette_ax_focuses_on_open_and_announces_title_and_hint_on_selection_change() {
    let colors = test_colors();
    let rect = test_rect();
    let mut cache = NativeOverlayCache::default();

    let mut snap = CommandPaletteSnapshot {
        query: String::new(),
        rows: vec![
            PaletteRow::Header {
                label: "Splits".to_string(),
            },
            PaletteRow::Entry {
                title: "Split Right".to_string(),
                hint: Some("⌘D".to_string()),
                match_positions: Vec::new(),
                enabled: true,
            },
            PaletteRow::Entry {
                title: "Close Pane".to_string(),
                hint: None,
                match_positions: Vec::new(),
                enabled: true,
            },
        ],
        selected: 1,
        total_entries: 2,
        query_caret: None,
    };

    let open = palette_sync_decision(&mut cache, Some((&snap, rect)), &colors)
        .expect("opening palette emits AX actions");
    assert!(cache.has_modal());
    assert!(open.focus_modal);
    assert!(open.layout_changed);
    let (open_text, high) = open.announcement.expect("open announcement");
    assert!(high);
    assert!(open_text.contains("Command Palette"));
    assert!(open_text.contains("Split Right, ⌘D"));

    // Moving selection announces "{title}, {hint}" (or "{title}" without hint).
    snap.selected = 2;
    let moved = palette_sync_decision(&mut cache, Some((&snap, rect)), &colors)
        .expect("selection move emits AX actions");
    assert!(!moved.focus_modal);
    assert!(!moved.layout_changed);
    assert_eq!(moved.announcement, Some(("Close Pane".to_string(), false)));

    snap.selected = 1;
    let moved_back = palette_sync_decision(&mut cache, Some((&snap, rect)), &colors)
        .expect("selection move back emits AX actions");
    assert_eq!(
        moved_back.announcement,
        Some(("Split Right, ⌘D".to_string(), false))
    );

    // Query change keeping the same selected entry does not re-announce.
    snap.query = "sp".to_string();
    let typed = palette_sync_decision(&mut cache, Some((&snap, rect)), &colors)
        .expect("query change rebuilds");
    assert_eq!(typed, ModalAxActions::default());

    // Filtering down to zero matches announces the empty state.
    snap.rows.clear();
    snap.selected = 0;
    let empty = palette_sync_decision(&mut cache, Some((&snap, rect)), &colors)
        .expect("empty filter emits announcement");
    assert_eq!(
        empty.announcement,
        Some(("No matching commands".to_string(), false))
    );

    let closed = palette_sync_decision(&mut cache, None, &colors).expect("closing palette");
    assert!(!cache.has_modal());
    assert!(closed.layout_changed);
}

#[test]
fn theme_settings_ax_announces_open_selection_mode_switch_and_value_adjustment() {
    let colors = test_colors();
    let rect = test_rect();
    let mut cache = NativeOverlayCache::default();
    let mut state = ThemeSettings::open(test_theme_settings_init());

    let (_, open) = theme_settings_sync_decision(&mut cache, Some((&state, rect)), &colors)
        .expect("opening theme picker emits AX actions");
    assert!(cache.has_modal());
    assert!(open.focus_modal);
    assert!(open.layout_changed);
    let (open_text, high) = open.announcement.expect("open announcement");
    assert!(high);
    assert!(open_text.starts_with("Theme."));

    // Moving down in the theme list announces the newly highlighted theme.
    state.move_down();
    let expected_theme = state.highlighted_theme_name().unwrap().to_string();
    let (_, moved) = theme_settings_sync_decision(&mut cache, Some((&state, rect)), &colors)
        .expect("moving theme selection emits AX actions");
    assert!(!moved.focus_modal);
    assert_eq!(moved.announcement, Some((expected_theme, false)));

    // Switching to Settings mode re-focuses and announces Settings.
    let mut settings = ThemeSettings::open(settings_init());
    let (_, switched) = theme_settings_sync_decision(&mut cache, Some((&settings, rect)), &colors)
        .expect("mode switch emits AX actions");
    assert!(switched.focus_modal);
    assert!(switched.layout_changed);
    let (switch_text, switch_high) = switched.announcement.expect("mode switch announcement");
    assert!(switch_high);
    assert!(switch_text.starts_with("Settings."));

    // Adjusting the selected setting's value announces "{label}, {value}".
    settings.adjust(1, std::time::Instant::now());
    let (_, adjusted) = theme_settings_sync_decision(&mut cache, Some((&settings, rect)), &colors)
        .expect("value adjustment emits AX actions");
    assert!(!adjusted.focus_modal);
    let (adj_text, adj_high) = adjusted.announcement.expect("value announcement");
    assert!(!adj_high);
    assert!(adj_text.starts_with("Font Size, "));

    // Closing clears modal state and signals layout change.
    let (_, closed) = theme_settings_sync_decision(&mut cache, None, &colors).expect("closing");
    assert!(!cache.has_modal());
    assert!(closed.layout_changed);
}

#[test]
fn title_prompt_and_process_monitor_ax_actions_and_non_modal_cache_isolation() {
    let colors = test_colors();
    let rect = test_rect();
    let mut cache = NativeOverlayCache::default();

    // Non-modal overlays (toast, scratch badge, child-exited bars) never mark
    // the window as having a modal open.
    cache.toast = Some(1);
    cache.scratch_badge = Some(2);
    cache.child_exited = Some(3);
    assert!(!cache.has_modal());

    // Set Tab Title opens with focus + hint announcement, and typing stays quiet.
    let open_title = title_prompt_sync_decision(&mut cache, Some(("", rect)), &colors)
        .expect("opening title prompt");
    assert!(cache.has_modal());
    assert!(open_title.focus_modal);
    assert!(open_title.layout_changed);
    assert_eq!(
        open_title.announcement,
        Some((
            format_dialog_announcement("Set Tab Title", TITLE_PROMPT_HINT),
            true,
        ))
    );
    let typed = title_prompt_sync_decision(&mut cache, Some(("Build", rect)), &colors)
        .expect("typing updates title prompt");
    assert_eq!(typed, ModalAxActions::default());
    let closed_title = title_prompt_sync_decision(&mut cache, None, &colors).expect("closing");
    assert!(!cache.has_modal());
    assert!(closed_title.layout_changed);

    // Process Monitor announces on open and selection move, but stays quiet
    // across periodic CPU/MEM ticks on the same selected row.
    let mut pm = ProcessMonitorViewModel {
        sort_label: "CPU",
        rows: vec![
            ProcessMonitorRowView {
                process: "cargo".to_string(),
                cpu: "12.0%".to_string(),
                mem: "200M".to_string(),
                proc_count: "3".to_string(),
                elapsed: "01:00".to_string(),
                location: "Tab 1".to_string(),
                selected: true,
            },
            ProcessMonitorRowView {
                process: "zsh".to_string(),
                cpu: "0.1%".to_string(),
                mem: "10M".to_string(),
                proc_count: "1".to_string(),
                elapsed: "05:00".to_string(),
                location: "Tab 2".to_string(),
                selected: false,
            },
        ],
    };
    let (_, open_pm) = process_monitor_sync_decision(&mut cache, Some((pm.clone(), rect)), &colors)
        .expect("opening process monitor");
    assert!(cache.has_modal());
    assert!(open_pm.focus_modal);
    assert!(open_pm.layout_changed);
    assert!(
        open_pm
            .announcement
            .as_ref()
            .is_some_and(|(t, h)| *h && t.contains("Process Monitor"))
    );

    pm.rows[0].cpu = "18.5%".to_string();
    let (_, tick_pm) = process_monitor_sync_decision(&mut cache, Some((pm.clone(), rect)), &colors)
        .expect("metric tick rebuilds view");
    assert_eq!(tick_pm, ModalAxActions::default());

    pm.rows[0].selected = false;
    pm.rows[1].selected = true;
    let (_, moved_pm) = process_monitor_sync_decision(&mut cache, Some((pm, rect)), &colors)
        .expect("selection change announces new row");
    assert_eq!(
        moved_pm.announcement,
        Some((format_ax_item("zsh", Some("Tab 2")), false))
    );

    let (_, closed_pm) =
        process_monitor_sync_decision(&mut cache, None, &colors).expect("closing process monitor");
    assert!(!cache.has_modal());
    assert!(closed_pm.layout_changed);
}

#[test]
fn view_model_lists_settings_under_section_headings() {
    use crate::theme_settings::{SettingsListItem, SettingsRowKind};
    let state = ThemeSettings::open(settings_init());
    let vm = theme_settings_view_model(&state);
    assert_eq!(vm.settings_items, state.settings_list());
    let labels: Vec<&str> = vm
        .settings_items
        .iter()
        .filter_map(|item| match item {
            SettingsListItem::Heading(section) => Some(section.label()),
            SettingsListItem::Row(_) => None,
        })
        .collect();
    assert_eq!(
        labels,
        [
            "Text",
            "Cursor",
            "Window",
            "Background Image",
            "Sidebar",
            "Quick & Scratch Terminals",
            "Scrollback",
            "Behavior",
            "Agents",
            "Control Server",
        ]
    );
    let row_count = vm
        .settings_items
        .iter()
        .filter(|item| matches!(item, SettingsListItem::Row(_)))
        .count();
    assert_eq!(row_count, SettingsRowKind::COUNT);
}

#[test]
fn view_model_drops_headings_while_a_query_is_typed() {
    use crate::theme_settings::SettingsListItem;
    let mut state = ThemeSettings::open(settings_init());
    state.toggle_settings_search();
    assert!(
        theme_settings_view_model(&state)
            .settings_items
            .iter()
            .any(|item| matches!(item, SettingsListItem::Heading(_)))
    );
    state.push_text("cursor style", std::time::Instant::now());
    let vm = theme_settings_view_model(&state);
    assert_eq!(
        vm.settings_items,
        vec![SettingsListItem::Row(vm.settings_visible[0])]
    );
}

#[test]
fn settings_footer_hints_follow_the_search_state() {
    let mut state = ThemeSettings::open(settings_init());
    let vm = theme_settings_view_model(&state);
    assert_eq!(
        vm.footer_line(),
        crate::theme_settings::footer_text(ThemeSettingsMode::Settings, false, 0, true)
    );
    assert!(vm.footer_line().contains(" Reset"), "{}", vm.footer_line());
    state.toggle_settings_search();
    let vm = theme_settings_view_model(&state);
    assert_eq!(
        vm.footer_line(),
        crate::theme_settings::footer_text(ThemeSettingsMode::Settings, true, 0, true)
    );
    assert!(vm.footer_line().contains(" Go to setting"));
    assert!(vm.footer_line().contains(" Show all"));
}

#[test]
fn short_settings_card_marks_the_lines_it_cuts_off() {
    use super::model::ThemeSettingsLayout;
    use crate::theme_settings::{SettingsListItem, SettingsRowKind, settings_list_window};
    let mut state = ThemeSettings::open(settings_init());
    let items = state.settings_list().len();
    let layout = ThemeSettingsLayout::new(500.0, ThemeSettingsMode::Settings, 0, items, false);
    assert!(layout.settings_rows < items);
    let list = state.settings_list();
    let first = settings_list_window(
        items,
        state.settings_list_highlight(&list).unwrap(),
        layout.settings_rows,
    );
    assert!(!first.more_above && first.more_below);
    assert_eq!(
        list[first.offset],
        SettingsListItem::Heading(SettingsRowKind::FontSize.section())
    );

    while state.selected_row() + 1 < SettingsRowKind::COUNT {
        state.move_down();
        let list = state.settings_list();
        let highlight = state.settings_list_highlight(&list).unwrap();
        let window = settings_list_window(items, highlight, layout.settings_rows);
        assert!((window.offset..window.offset + window.shown).contains(&highlight));
    }
    let list = state.settings_list();
    let last = settings_list_window(
        items,
        state.settings_list_highlight(&list).unwrap(),
        layout.settings_rows,
    );
    assert!(last.more_above && !last.more_below);
}

#[test]
fn settings_description_follows_the_search_highlight() {
    use crate::theme_settings::SettingsRowKind;
    let mut state = ThemeSettings::open(settings_init());
    while SettingsRowKind::ALL[state.selected_row()] != SettingsRowKind::FileLinkEditor {
        state.move_down();
    }
    state.toggle_settings_search();
    state.push_text("cur", std::time::Instant::now());
    let highlighted = state
        .settings_filtered_row_index(state.settings_highlighted_index())
        .unwrap();
    assert_ne!(
        SettingsRowKind::ALL[highlighted],
        SettingsRowKind::FileLinkEditor
    );
    let vm = theme_settings_view_model(&state);
    assert_eq!(
        vm.selected_description,
        SettingsRowKind::ALL[highlighted].description()
    );

    state.move_down();
    let highlighted = state
        .settings_filtered_row_index(state.settings_highlighted_index())
        .unwrap();
    assert_eq!(
        theme_settings_view_model(&state).selected_description,
        SettingsRowKind::ALL[highlighted].description()
    );

    state.push_text("zzzzzz", std::time::Instant::now());
    assert_eq!(state.settings_filtered_len(), 0);
    assert_eq!(theme_settings_view_model(&state).selected_description, "");
}

#[test]
fn settings_search_line_takes_the_hint_line_instead_of_adding_one() {
    use super::model::ThemeSettingsLayout;
    let pane = PaneRectPt {
        x: 0.0,
        y: 0.0,
        w: 1200.0,
        h: 800.0,
    };
    let mut state = ThemeSettings::open(settings_init());
    let idle_caret = theme_settings_caret(pane, &state);
    state.toggle_settings_search();
    let search_caret = theme_settings_caret(pane, &state);
    assert_eq!(search_caret, idle_caret);
    let layout = ThemeSettingsLayout::new(
        pane.h,
        ThemeSettingsMode::Settings,
        0,
        state.settings_list().len(),
        false,
    );
    assert_eq!(search_caret.y, (pane.h - layout.card_h) / 2.0 + 46.0);
}

// PAL-5: in a pane narrower than the palette's 280pt floor the card stays
// inside the pane instead of overlapping its neighbours or the window edge.
#[test]
fn the_palette_card_stays_inside_a_narrow_pane() {
    let pane = PaneRectPt {
        x: 0.0,
        y: 0.0,
        w: 240.0,
        h: 600.0,
    };
    let layout = super::model::PaletteCardLayout::new(pane, &palette_snapshot(0));
    assert!(layout.card_x >= 0.0, "{}", layout.card_x);
    assert!(layout.card_x + layout.card_w <= pane.w, "{}", layout.card_w);
    let wide = super::model::PaletteCardLayout::new(
        PaneRectPt { w: 1200.0, ..pane },
        &palette_snapshot(0),
    );
    assert_eq!(wide.card_w, PALETTE_WIDTH);
}

#[test]
fn clearing_a_tab_that_goes_behind_takes_down_every_card_it_shows_once() {
    let colors = test_colors();
    let rect = test_rect();
    let mut cache = NativeOverlayCache::default();
    let quit = ConfirmDialogSnapshot {
        message: "Quit Noa?".to_string(),
        hint: "Enter: confirm    Esc: cancel".to_string(),
    };
    palette_sync_decision(&mut cache, Some((&palette_snapshot(3), rect)), &colors);
    confirm_sync_decision(&mut cache, Some((&quit, rect)), &colors);
    title_prompt_sync_decision(&mut cache, Some(("tab", rect)), &colors);
    cache.toast = Some(1);
    cache.scratch_badge = Some(2);
    cache.child_exited = Some(3);
    assert!(cache.has_modal());

    let cleared = clear_overlays_decision(&mut cache, &colors);
    assert!(cleared.palette.is_some());
    assert!(cleared.confirm.is_some());
    assert!(cleared.title_prompt.is_some());
    assert_eq!(
        (cleared.theme_settings, cleared.process_monitor),
        (None, None)
    );
    assert!(cleared.toast && cleared.scratch_badge && cleared.child_exited);
    assert!(!cache.has_modal());
    assert_eq!(
        (cache.toast, cache.scratch_badge, cache.child_exited),
        (None, None, None)
    );

    assert_eq!(
        clear_overlays_decision(&mut cache, &colors),
        ClearedOverlays::default()
    );
}

#[test]
fn a_fingerprint_fits_one_line_of_the_widest_palette_and_less_of_a_narrow_one() {
    assert_eq!(palette_columns(1200.0), 50);
    assert_eq!(palette_columns(300.0), 23);
    assert_eq!(palette_columns(0.0), 1);
}
