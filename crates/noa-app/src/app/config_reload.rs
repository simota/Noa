//! Live config reload: file polling, reload command, and runtime apply paths.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use super::*;
use crate::theme_settings::{SettingsRowKind, ThemeSettings};

/// How often the config file's signature is re-stat'd. This poll is the one
/// wake-up an otherwise fully idle noa keeps forever, so it is deliberately
/// slow: the common "edited externally, switched back to noa" flow doesn't
/// wait on it at all — window focus gain expedites an immediate check (see
/// [`ConfigWatcher::expedite`]) — leaving only save-while-noa-stays-focused
/// (e.g. `vim` inside a pane) to ride the slow interval.
const CONFIG_WATCH_INTERVAL: Duration = Duration::from_secs(3);

#[derive(Debug)]
pub(super) struct ConfigWatcher {
    path: Option<PathBuf>,
    signature: Option<ConfigFileSignature>,
    /// Files pulled in via `config-file` (transitively, optional-and-absent
    /// ones included) with the last observed signature. Editing a
    /// split-out child config must reload just like editing the main file
    /// (B02, 2026-09 audit). The list is re-derived whenever a watched file
    /// changes, even if the resulting configuration cannot be applied.
    includes: Vec<(PathBuf, Option<ConfigFileSignature>)>,
    next_check: Option<Instant>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ConfigFileSignature {
    modified: Option<SystemTime>,
    len: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConfigWatchTick {
    Inactive,
    Waiting(Instant),
    Changed(Instant),
}

impl ConfigWatcher {
    /// `config_default_files: false` (Ghostty parity) disables the watcher
    /// entirely: the startup config never read the file, so a file edit must
    /// not trigger a reload that would suddenly apply it.
    pub(super) fn new(config_default_files: bool) -> Self {
        Self::with_path(
            config_default_files
                .then(noa_config::default_config_path)
                .flatten(),
        )
    }

    fn with_path(path: Option<PathBuf>) -> Self {
        let signature = path.as_deref().and_then(config_file_signature);
        let includes = path.as_deref().map(include_signatures).unwrap_or_default();
        let next_check = path
            .as_ref()
            .map(|_| Instant::now() + CONFIG_WATCH_INTERVAL);
        Self {
            path,
            signature,
            includes,
            next_check,
        }
    }

    fn tick(&mut self, now: Instant) -> ConfigWatchTick {
        let Some(path) = self.path.as_deref() else {
            return ConfigWatchTick::Inactive;
        };
        let Some(next_check) = self.next_check else {
            return ConfigWatchTick::Inactive;
        };
        if now < next_check {
            return ConfigWatchTick::Waiting(next_check);
        }

        let next = now + CONFIG_WATCH_INTERVAL;
        self.next_check = Some(next);
        let signature = config_file_signature(path);
        let mut changed = signature != self.signature;
        self.signature = signature;
        for (include, seen) in &mut self.includes {
            let current = config_file_signature(include);
            if current != *seen {
                *seen = current;
                changed = true;
            }
        }
        if changed {
            // Dependencies belong to the files on disk, even when validation
            // fails and the application keeps its previous configuration.
            self.includes = include_signatures(path);
            ConfigWatchTick::Changed(next)
        } else {
            ConfigWatchTick::Waiting(next)
        }
    }

    /// Pull the next signature check forward to "now". Called on window
    /// focus gain so a config edited in another app is picked up by the
    /// `about_to_wait` pass that immediately follows the focus event,
    /// instead of waiting out the (slow) [`CONFIG_WATCH_INTERVAL`]. A no-op
    /// on an inactive watcher; never schedules extra checks — it only
    /// re-times the one already pending.
    fn expedite(&mut self, now: Instant) {
        if self.path.is_some() && self.next_check.is_some() {
            self.next_check = Some(now);
        }
    }

    fn mark_current(&mut self) {
        if let Some(path) = self.path.as_deref() {
            self.signature = config_file_signature(path);
            self.includes = include_signatures(path);
        }
    }
}

fn include_signatures(path: &Path) -> Vec<(PathBuf, Option<ConfigFileSignature>)> {
    noa_config::config_include_paths(path)
        .into_iter()
        .map(|include| {
            let signature = config_file_signature(&include);
            (include, signature)
        })
        .collect()
}

fn config_file_signature(path: &Path) -> Option<ConfigFileSignature> {
    let metadata = fs::metadata(path).ok()?;
    metadata.is_file().then_some(ConfigFileSignature {
        modified: metadata.modified().ok(),
        len: metadata.len(),
    })
}

impl App {
    /// See [`ConfigWatcher::expedite`]: check the config file on the wake
    /// that follows a window gaining focus.
    pub(super) fn expedite_config_watch(&mut self) {
        self.config_watcher.expedite(Instant::now());
    }

    pub(super) fn tick_config_watch(&mut self) -> Option<Instant> {
        match self.config_watcher.tick(Instant::now()) {
            ConfigWatchTick::Inactive => None,
            ConfigWatchTick::Waiting(deadline) => Some(deadline),
            ConfigWatchTick::Changed(deadline) => {
                self.reload_config_from_disk();
                Some(deadline)
            }
        }
    }

    pub(in crate::app) fn reload_config_from_disk(&mut self) {
        self.reload_config_from_disk_with_previews(None);
    }

    pub(super) fn reload_config_from_disk_with_previews(
        &mut self,
        previews: Option<&ThemeSettings>,
    ) -> bool {
        let cli_overrides = self.config.cli_overrides.clone();
        let loaded = if self.config.config_default_files {
            noa_config::load_startup_config(cli_overrides.clone())
        } else {
            // Startup skipped the default config files; the explicit reload
            // command must not sneak them back in.
            noa_config::load_startup_config_without_files(cli_overrides.clone())
        };
        let (startup, diagnostics) = match loaded {
            Ok(loaded) => loaded,
            Err(error) => {
                log::warn!("config reload failed: {error:#}");
                return false;
            }
        };
        for diagnostic in diagnostics {
            log::warn!("config reload: {}", diagnostic.message);
        }

        let mut next =
            AppConfig::from_startup(startup, self.config.cli_grid_override, cli_overrides);
        // `-e` is CLI-only (never in a config file): carry it across the
        // reload so newly spawned panes keep running the requested command.
        next.launch_command = self.config.launch_command.clone();
        // CLI-only as well: a reload must not flip the file-skipping mode.
        next.config_default_files = self.config.config_default_files;
        self.apply_reloaded_config(next, previews);
        self.config_watcher.mark_current();
        log::info!("config reloaded");
        true
    }

    /// Shared by config reload and Settings preview/save/undo.
    pub(super) fn apply_ember_idle_after(&mut self, seconds: u64) {
        if self.config.ember_idle_after_secs != seconds {
            self.config.ember_idle_after_secs = seconds;
            self.note_user_activity();
            self.clear_idle_ember();
        }
    }

    fn apply_reloaded_config(&mut self, next: AppConfig, previews: Option<&ThemeSettings>) {
        // scratch-terminal R4-e: config reload never applies to a live
        // popup (Scope: out — no live-reload path for it), so a shown
        // popup is discarded outright rather than risking stale settings.
        self.destroy_scratch_terminal();

        let previous = self.config.clone();
        let mut applied = next;

        // A live preview can differ from both configs when a CLI override wins.
        let previewed = |kind| previews.is_some_and(|settings| settings.row_touched(kind));
        let font_changed = previous.font != applied.font
            || previous.font_size != applied.font_size
            || (previewed(SettingsRowKind::FontSize)
                && self.runtime_font_size != applied.font_size);
        let font_applied = if font_changed {
            self.rebuild_runtime_fonts(&applied.font, applied.font_size)
        } else {
            false
        };
        if font_changed && !font_applied {
            applied.font = previous.font.clone();
            applied.font_size = previous.font_size;
        }

        let padding_changed = previous.window_padding_x != applied.window_padding_x
            || previous.window_padding_y != applied.window_padding_y
            || previous.window_padding_balance != applied.window_padding_balance;
        let theme_changed = theme_inputs_changed(&previous, &applied);
        let cursor_changed =
            cursor_inputs_changed(&previous, &applied) || previewed(SettingsRowKind::CursorStyle);
        let background_image_changed = background_image_inputs_changed(&previous, &applied);
        let background_image_interval_changed =
            previous.background_image_interval_secs != applied.background_image_interval_secs;
        let opacity_changed = previous.background_opacity != applied.background_opacity
            || previewed(SettingsRowKind::BackgroundOpacity)
            || previewed(SettingsRowKind::Glassmorphism);
        let blur_changed = previous.background_blur_radius != applied.background_blur_radius
            || previewed(SettingsRowKind::BackgroundBlurRadius);
        let glassmorphism_changed = previous.glassmorphism != applied.glassmorphism;
        let scrollbar_changed = scrollbar_inputs_changed(&previous, &applied);
        let terminal_policy_changed = terminal_policy_inputs_changed(&previous, &applied);
        let sidebar_preview_changed =
            previous.sidebar_preview_lines != applied.sidebar_preview_lines;
        let sidebar_font_size_changed = previous.sidebar_font_size != applied.sidebar_font_size;
        let sidebar_hotkey_changed = previous.sidebar_hotkey != applied.sidebar_hotkey;
        let scratch_terminal_key_changed =
            previous.scratch_terminal_key != applied.scratch_terminal_key;
        let palette_entries_changed =
            previous.command_palette_entries != applied.command_palette_entries;
        // `sidebar-hotkey`/`scratch-terminal-key` feed the keybind engine
        // (in-app chords), so a change to any of these rebuilds it.
        let keybinds_changed = previous.keybinds != applied.keybinds
            || sidebar_hotkey_changed
            || scratch_terminal_key_changed;
        let server_restart = decide_server_restart(&previous, &applied);
        let quick_terminal_hotkey_changed =
            previous.quick_terminal_hotkey != applied.quick_terminal_hotkey;
        let hotkeys_changed = quick_terminal_hotkey_changed;
        #[cfg(target_os = "macos")]
        let ember_changed = previous.ember != applied.ember;

        let link_osc8_changed = previous.link_osc8 != applied.link_osc8;

        let scrollback_persist_disabled = previous.scrollback_persist.persists()
            && !(applied.scrollback_persist.persists() && applied.window_save_state.restores());

        self.apply_ember_idle_after(applied.ember_idle_after_secs);
        self.apply_auto_approve_trust(applied.auto_approve_trust);
        let listed_tabs = self.new_windows_list_tabs();
        self.config = applied;
        let tab_bar_moved = self.tab_bar_moved(listed_tabs);
        if scrollbar_changed {
            self.clear_scrollbar_pointers();
        }

        if scrollback_persist_disabled {
            // Turning it off means "stop keeping this", not "stop keeping it
            // the next time you happen to launch" — drop what is already on
            // disk now (`docs/specs/scrollback-persistence.md` §4.6).
            self.purge_scrollback_snapshots();
        }
        // Re-arm the announcement so a later re-enable warns again.
        if !self.config.scrollback_persist.persists() {
            self.scrollback_persist_announced = false;
        }

        if padding_changed {
            self.padding =
                resolve_grid_padding(self.config.window_padding_x, self.config.window_padding_y);
            for state in self.windows.values_mut() {
                state.renderer.set_grid_padding(self.padding);
                state
                    .renderer
                    .set_padding_balance(self.config.window_padding_balance);
            }
        }

        if theme_changed || glassmorphism_changed {
            self.apply_reloaded_theme();
        }
        if background_image_changed {
            self.apply_reloaded_background_image();
        } else if background_image_interval_changed {
            self.live_wallpaper_deadline = None;
        }
        if opacity_changed {
            self.apply_reloaded_background_opacity();
        }
        if blur_changed || opacity_changed {
            self.apply_reloaded_background_blur();
        }
        if cursor_changed {
            self.apply_reloaded_cursor_style();
        }
        if terminal_policy_changed {
            self.apply_reloaded_terminal_policies();
        }
        // The Cmd-hover link is otherwise only re-derived on pointer and
        // modifier events, so an OSC 8 link would keep (or not gain) its
        // underline until the mouse moves.
        if link_osc8_changed
            && let Some(window_id) = self
                .hovered_link
                .map(|(window_id, _)| window_id)
                .or(self.focused)
        {
            self.sync_hover_link(window_id);
        }
        if sidebar_preview_changed {
            self.sidebar_preview_lines_gate
                .store(self.config.sidebar_preview_lines, Ordering::Relaxed);
            self.request_sidebar_redraw();
        }
        // `rebuild_runtime_fonts` above (when it ran) rebuilt the sidebar font
        // too, but using `self.config.sidebar_font_size` as it stood *before*
        // `self.config = applied` — i.e. the pre-reload value. Rebuild again,
        // unconditionally, whenever `sidebar-font-size` actually changed, so
        // it ends up at the now-current (post-assign) value even if a
        // terminal font/font-size change landed in the same reload.
        if sidebar_font_size_changed {
            self.rebuild_sidebar_font(self.config.sidebar_font_size);
        }
        if server_restart == ServerRestartAction::Restart {
            self.restart_ipc_server();
        }
        self.follow_remote_host_settings();
        self.follow_remote_viewer_settings();
        if palette_entries_changed {
            let (entries, diagnostics) = crate::command_palette::resolve_palette_entries(
                &self.config.command_palette_entries,
            );
            for diagnostic in diagnostics {
                log::warn!("config reload {diagnostic}");
            }
            self.palette_entries = entries;
        }
        if keybinds_changed {
            let (mut keybinds, diagnostics) = KeybindEngine::from_config(
                &self.config.keybinds,
                self.config.sidebar_hotkey.as_deref(),
            );
            for diagnostic in diagnostics {
                log::warn!("config reload keybind: {diagnostic}");
            }
            for diagnostic in
                keybinds.apply_scratch_terminal_key(self.config.scratch_terminal_key.as_deref())
            {
                log::warn!("config reload keybind: {diagnostic}");
            }
            self.keybinds = keybinds;
            self.request_all_windows_redraw();
            self.request_overview_redraw();
        }
        #[cfg(target_os = "macos")]
        {
            if ember_changed {
                self.set_ember_visible(self.config.ember);
            }
            if quick_terminal_hotkey_changed && let Some(menu) = self.macos_menu.as_ref() {
                menu.set_quick_terminal_hotkey(self.config.quick_terminal_hotkey.as_deref());
            }
            // Any engine rebuild can move the effective ToggleSidebar chord
            // (sidebar-hotkey or an explicit keybind), so resync the menu
            // accelerator from the engine, not from the raw config value.
            if keybinds_changed && let Some(menu) = self.macos_menu.as_ref() {
                menu.set_sidebar_chord(
                    self.keybinds
                        .chord_for(crate::commands::AppCommand::ToggleSidebar)
                        .as_deref(),
                );
                // Same reasoning for the Scratch Terminal item's accelerator
                // (kaizen item 1): `scratch-terminal-key` or an explicit
                // keybind can both move the effective chord.
                menu.set_scratch_terminal_chord(
                    self.keybinds
                        .chord_for(crate::commands::AppCommand::ToggleScratchTerminal)
                        .as_deref(),
                );
            }
        }
        if hotkeys_changed {
            self.quick_terminal_hotkey = None;
            self.hotkey_install_attempted = false;
        }

        // `macos-titlebar-proxy-icon` has no dedicated apply step here by
        // design (REQ-PXI-6, Ghostty parity): the native setter only runs
        // from the render-loop diff-cache keyed on the focused pane's raw
        // cwd (`render.rs`), so a config-only toggle visibly applies on that
        // pane's *next* cwd change, not immediately on reload.
        if font_applied
            || padding_changed
            || self.config.sidebar_width != previous.sidebar_width
            || self.config.sidebar_tab_height != previous.sidebar_tab_height
            || sidebar_font_size_changed
            || tab_bar_moved
        {
            self.relayout_all_windows();
            if sidebar_font_size_changed || tab_bar_moved {
                self.reveal_tab_rows();
            }
        } else if theme_changed
            || scrollbar_changed
            || glassmorphism_changed
            || background_image_changed
            || opacity_changed
            || blur_changed
        {
            self.request_all_windows_redraw();
        }
    }

    fn rebuild_runtime_fonts(&mut self, font: &noa_config::FontConfig, point_size: f32) -> bool {
        let point_size = clamp_runtime_font_size(point_size);
        let scale_factor = self
            .focused
            .or_else(|| self.window_order.first().copied())
            .and_then(|window_id| {
                self.windows
                    .get(&window_id)
                    .map(|state| state.window.scale_factor())
            })
            .unwrap_or(1.0);

        let px = font_pixel_size(point_size, scale_factor);
        let sidebar_px = sidebar_font_pixel_size(self.config.sidebar_font_size, scale_factor);
        let cfg = font_config_from_noa_config(font);

        let Some(gpu) = self.gpu.as_mut() else {
            self.runtime_font_size = point_size;
            return true;
        };

        // A point-size change moves EVERY window, each to its own scale's
        // pixel size — unlike a scale change, which moves one.
        //
        // Both replacement grids are built before either is installed. The
        // caller reverts `AppConfig` when this returns false, so installing
        // into the terminal map and then failing on the sidebar would leave
        // the app's configuration and its actual fonts disagreeing.
        let prepared_terminal = match gpu.fonts.prepare_config(&cfg, px) {
            Ok(grid) => grid,
            Err(err) => {
                log::warn!(
                    "config reload: failed to rebuild font for size {point_size} at scale factor {scale_factor}: {err}"
                );
                return false;
            }
        };
        let prepared_sidebar = match gpu.sidebar_fonts.prepare_config(&cfg, sidebar_px) {
            Ok(grid) => grid,
            Err(err) => {
                log::warn!(
                    "config reload: failed to rebuild sidebar font at scale factor {scale_factor}: {err}"
                );
                return false;
            }
        };
        gpu.fonts.install_config(cfg.clone(), prepared_terminal);
        gpu.sidebar_fonts.install_config(cfg, prepared_sidebar);
        // `set_config` short-circuits when the config is unchanged — a
        // size-only reload — so it reports success without building anything
        // and this is the only place a build failure at the new size shows up.
        // Build both before promoting either, and commit no state unless both
        // succeeded: otherwise `runtime_font_size` and every `state.font_px`
        // would claim a size the app had silently fallen back from.
        if !gpu.fonts.ensure(px) {
            log::warn!(
                "config reload: no usable font at {point_size} pt / scale factor {scale_factor}"
            );
            return false;
        }
        if !gpu.sidebar_fonts.ensure(sidebar_px) {
            log::warn!("config reload: no usable sidebar font at scale factor {scale_factor}");
            return false;
        }
        gpu.fonts.ensure_primary(px);
        gpu.sidebar_fonts.ensure_primary(sidebar_px);

        self.runtime_font_size = point_size;
        for state in self.windows.values_mut() {
            let window_px = font_pixel_size(point_size, state.window.scale_factor());
            gpu.fonts.ensure(window_px);
            // The sidebar band draws per window at the window's own scale, and
            // `get_mut` no longer builds on a miss, so its grid has to exist
            // for every live window before the next frame.
            gpu.sidebar_fonts.ensure(sidebar_font_pixel_size(
                self.config.sidebar_font_size,
                state.window.scale_factor(),
            ));
            state.font_px = window_px;
            let surface_format = state.surface_config.format;
            let atlases = gpu.font_atlases.get(
                &gpu.device,
                &gpu.queue,
                surface_format,
                gpu.fonts.get(window_px),
            );
            state.renderer.rebind_glyph_atlases(&gpu.device, &atlases);
            state
                .renderer
                .sync_atlas(&gpu.device, &gpu.queue, gpu.fonts.get_mut(window_px));
        }
        true
    }

    /// Rebuild only the dedicated sidebar `FontGrid`, at `point_size` and the
    /// focused (or first) window's current scale factor — the same
    /// scale-factor lookup [`Self::rebuild_runtime_fonts`] uses. Shared by the
    /// config-reload `sidebar-font-size` diff above and the Settings panel's
    /// live `sidebar-font-size` apply (`input_ops/theme_settings.rs`).
    /// Returns whether the rebuild succeeded; `false` leaves `gpu.sidebar_font`
    /// untouched, so the caller must not treat the new size as applied.
    pub(in crate::app) fn rebuild_sidebar_font(&mut self, point_size: f32) -> bool {
        let scale_factor = self
            .focused
            .or_else(|| self.window_order.first().copied())
            .and_then(|window_id| {
                self.windows
                    .get(&window_id)
                    .map(|state| state.window.scale_factor())
            })
            .unwrap_or(1.0);
        let Some(gpu) = self.gpu.as_mut() else {
            return true;
        };
        let px = sidebar_font_pixel_size(point_size, scale_factor);
        // Every live window, not just the focused one: on a mixed-DPI setup
        // the others draw their band at their own scale, and `get_mut` no
        // longer builds on a miss.
        for state in self.windows.values() {
            gpu.sidebar_fonts.ensure(sidebar_font_pixel_size(
                point_size,
                state.window.scale_factor(),
            ));
        }
        match gpu.sidebar_fonts.ensure_primary(px) {
            true => true,
            false => {
                log::warn!(
                    "failed to rebuild sidebar font for size {point_size} at scale factor {scale_factor}"
                );
                false
            }
        }
    }

    /// `WindowEvent::ThemeChanged`: the OS light/dark appearance flipped.
    /// Only load-bearing when `theme = light:...,dark:...` is configured —
    /// a plain `theme` name is appearance-independent.
    pub(in crate::app) fn on_system_appearance_changed(&mut self, theme: winit::window::Theme) {
        if self.system_appearance == theme {
            return;
        }
        self.system_appearance = theme;
        if self.config.theme_appearance.is_some() {
            self.apply_reloaded_theme();
        }
    }

    fn apply_reloaded_theme(&mut self) {
        let overrides = theme_overrides_for_config(&self.config);
        let palette_overrides = self.config.palette.clone();
        let glassmorphism = self.config.glassmorphism;
        let Some(gpu) = self.gpu.as_mut() else {
            return;
        };
        gpu.theme = crate::theme::resolve_theme_with_overrides(
            effective_theme_name(&self.config, self.system_appearance).as_deref(),
            &overrides,
        );
        gpu.preview_theme = None;
        crate::chrome::select_palette(&gpu.theme, glassmorphism);
        gpu.chrome_textures.reset();

        let default_fg = gpu.theme.default_fg;
        let default_bg = gpu.theme.default_bg;
        let cursor = gpu.theme.cursor;
        let palette = apply_palette_overrides(gpu.theme.palette, &palette_overrides);
        for state in self.windows.values() {
            for surface in state.surfaces.values() {
                surface
                    .terminal
                    .lock()
                    .set_base_colors(default_fg, default_bg, cursor, palette);
            }
        }
        self.tell_hosts_the_colors();
        self.refresh_macos_window_backgrounds();
    }

    pub(in crate::app) fn apply_reloaded_background_image(&mut self) {
        self.background_image = load_background_image_runtime(&self.config);
        self.live_wallpaper_deadline = None;
        self.live_wallpaper_transition = None;
        let image = self.background_image.current_image();
        {
            let Some(gpu) = self.gpu.as_mut() else {
                return;
            };
            for state in self.windows.values_mut() {
                state
                    .renderer
                    .set_background_image(&gpu.device, &gpu.queue, image.clone());
            }
        }
        self.refresh_macos_window_backgrounds();
    }

    /// Apply `self.config.background_opacity` to every window *completely*:
    /// the swapchain's alpha mode, the renderer, and the macOS window
    /// background.
    pub(in crate::app) fn apply_reloaded_background_opacity(&mut self) {
        self.apply_background_opacity_to_windows(self.config.background_opacity);
    }

    /// The `background-opacity` windows show: as configured, or `1.0` while
    /// `toggle_background_opacity` holds them opaque.
    pub(in crate::app) fn shown_background_opacity(&self) -> f32 {
        self.shown_opacity(self.config.background_opacity)
    }

    fn shown_opacity(&self, opacity: f32) -> f32 {
        if self.background_opaque { 1.0 } else { opacity }
    }

    /// Apply `opacity` to every window completely — swapchain alpha mode,
    /// renderer uniform, macOS window background — for an explicit value
    /// that may not be in `self.config` yet (the Settings panel's live
    /// preview).
    ///
    /// The alpha mode is the part that cannot be skipped: an `Opaque`
    /// swapchain discards the alpha the renderer writes, so a preview that
    /// only moved the uniform shows nothing. That case is reachable whenever
    /// a see-through window is currently resolved to `1.0`, for example
    /// after switching glassmorphism off.
    pub(in crate::app) fn apply_background_opacity_to_windows(&mut self, opacity: f32) {
        let opacity = self.shown_opacity(opacity);
        let overlay_window = self
            .quick_terminal
            .as_ref()
            .filter(|qt| qt.is_overlay())
            .map(|qt| qt.window_id);
        let Some(gpu) = self.gpu.as_mut() else {
            return;
        };
        for (window_id, state) in &mut self.windows {
            let transparent =
                window_surface_transparent(opacity, overlay_window == Some(*window_id));
            let caps = state.surface.get_capabilities(&gpu.adapter);
            let alpha_mode = preferred_surface_alpha_mode(&caps, transparent);
            if state.surface_config.alpha_mode != alpha_mode {
                state.surface_config.alpha_mode = alpha_mode;
                // A background in-window tab shares its host's surface; the
                // shown tab reconfigures it.
                if !state.background_tab {
                    configure_wgpu_surface(
                        &state.surface,
                        &gpu.device,
                        &state.surface_config,
                        state.occluded,
                        &state.window,
                    );
                }
            }
            state.renderer.set_background_opacity(opacity);
        }
        self.refresh_macos_window_backgrounds_at(opacity);
    }

    fn apply_reloaded_background_blur(&self) {
        for state in self.windows.values() {
            crate::macos_blur::apply_background_blur(
                &state.window,
                self.config.background_blur_radius,
                self.shown_background_opacity(),
            );
        }
    }

    fn apply_reloaded_cursor_style(&mut self) {
        for state in self.windows.values() {
            for surface in state.surfaces.values() {
                self.config
                    .apply_default_cursor_style(&mut surface.terminal.lock());
            }
        }
        self.reset_cursor_blink_phase();
    }

    fn apply_reloaded_terminal_policies(&mut self) {
        for state in self.windows.values() {
            for surface in state.surfaces.values() {
                let mut terminal = surface.terminal.lock();
                super::lifecycle::apply_clipboard_policy(&mut terminal, &self.config);
                terminal.title_report = self.config.title_report;
                terminal.word_boundaries = self.config.word_boundaries.clone();
                super::lifecycle::apply_xt_checksum_policy(&mut terminal, &self.config);
                terminal.scrollback_compression = self.config.scrollback_compression;
                terminal.set_scrollback_limit_bytes(self.config.scrollback_limit);
                terminal.set_scrollback_limit_lines(
                    self.config.scrollback_limit_lines.unwrap_or(usize::MAX),
                );
                terminal.set_kitty_image_limit(self.config.image_storage_limit);
            }
        }
    }

    pub(in crate::app) fn relayout_all_windows(&mut self) {
        let windows = self
            .windows
            .iter()
            .map(|(id, state)| (*id, state.window.clone()))
            .collect::<Vec<_>>();
        for (window_id, _) in &windows {
            self.relayout_and_resize_window(*window_id);
        }
        for (_, window) in windows {
            window.request_redraw();
        }
    }

    fn request_all_windows_redraw(&self) {
        for state in self.windows.values() {
            state.window.request_redraw();
        }
        self.request_overview_redraw();
    }

    #[cfg(target_os = "macos")]
    fn refresh_macos_window_backgrounds(&self) {
        self.refresh_macos_window_backgrounds_at(self.config.background_opacity);
    }

    /// During a Settings preview the window background tracks the live opacity.
    #[cfg(target_os = "macos")]
    fn refresh_macos_window_backgrounds_at(&self, opacity: f32) {
        let opacity = self.shown_opacity(opacity);
        let Some(gpu) = self.gpu.as_ref() else {
            return;
        };
        let needs_titlebar_backdrop = needs_macos_titlebar_backdrop(
            self.config.macos_titlebar_style,
            opacity,
            self.background_image.has_visible_image(),
            self.config.glassmorphism.is_on(),
        );
        for state in self.windows.values() {
            crate::macos_window::set_window_background_color(
                &state.window,
                gpu.theme.default_bg,
                opacity,
            );
            if needs_titlebar_backdrop {
                crate::macos_window::install_titlebar_backdrop(
                    &state.window,
                    gpu.theme.default_bg,
                    self.config.glassmorphism.is_on(),
                );
            } else {
                crate::macos_window::remove_titlebar_backdrop(&state.window);
            }
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn refresh_macos_window_backgrounds(&self) {}

    #[cfg(not(target_os = "macos"))]
    fn refresh_macos_window_backgrounds_at(&self, _opacity: f32) {}
}

fn theme_inputs_changed(previous: &AppConfig, next: &AppConfig) -> bool {
    previous.theme != next.theme
        || previous.theme_appearance != next.theme_appearance
        || previous.palette != next.palette
        || previous.background != next.background
        || previous.foreground != next.foreground
        || previous.cursor_appearance() != next.cursor_appearance()
        || previous.selection_foreground != next.selection_foreground
        || previous.selection_background != next.selection_background
        || previous.minimum_contrast != next.minimum_contrast
}

fn scrollbar_inputs_changed(previous: &AppConfig, next: &AppConfig) -> bool {
    previous.scrollbar != next.scrollbar
}

fn background_image_inputs_changed(previous: &AppConfig, next: &AppConfig) -> bool {
    previous.background_image != next.background_image
        || previous.background_image_opacity != next.background_image_opacity
        || previous.background_image_position != next.background_image_position
        || previous.background_image_fit != next.background_image_fit
        || previous.background_image_repeat != next.background_image_repeat
}

/// R-9 (settings-panel-enrichment): also the reload-diff proof that
/// `cursor-style-blink` is one of the three keys `ConfigWatcher` picks up
/// within its 500ms poll after any config write — including the Settings
/// panel's own commit — matching `terminal_policy_inputs_changed`'s and
/// `theme_inputs_changed`'s role for `scrollback-limit`/`minimum-contrast`.
fn cursor_inputs_changed(previous: &AppConfig, next: &AppConfig) -> bool {
    previous.cursor_style != next.cursor_style
        || previous.cursor_style_blink != next.cursor_style_blink
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ServerRestartAction {
    None,
    Restart,
}

/// Pure decision for the `noa-ipc` server's live-reload path (G-2): any
/// change to the keys that shape how/whether the server runs
/// (enable/port/bind/token/scopes) requires tearing down the running
/// `ServerHandle` and re-installing, since none of those are read again
/// after `Server::start`.
fn decide_server_restart(previous: &AppConfig, next: &AppConfig) -> ServerRestartAction {
    if previous.server_enable != next.server_enable
        || previous.server_port != next.server_port
        || previous.server_bind != next.server_bind
        || previous.server_token != next.server_token
        || previous.server_scopes != next.server_scopes
    {
        ServerRestartAction::Restart
    } else {
        ServerRestartAction::None
    }
}

fn terminal_policy_inputs_changed(previous: &AppConfig, next: &AppConfig) -> bool {
    previous.clipboard_read != next.clipboard_read
        || previous.clipboard_write != next.clipboard_write
        || previous.clipboard_write_limit_bytes != next.clipboard_write_limit_bytes
        || previous.title_report != next.title_report
        || previous.word_boundaries != next.word_boundaries
        || previous.vt_xt_checksum_report != next.vt_xt_checksum_report
        || previous.vt_xt_checksum_extension != next.vt_xt_checksum_extension
        || previous.scrollback_compression != next.scrollback_compression
        || previous.scrollback_limit != next.scrollback_limit
        || previous.scrollback_limit_lines != next.scrollback_limit_lines
        || previous.image_storage_limit != next.image_storage_limit
}

fn theme_overrides_for_config(config: &AppConfig) -> crate::theme::ThemeOverrides {
    crate::theme::ThemeOverrides {
        background: config.background,
        foreground: config.foreground,
        cursor: config.cursor_color.and_then(noa_core::TerminalColor::rgb),
        cursor_appearance: config.cursor_appearance(),
        selection_fg: config.selection_foreground,
        selection_bg: config.selection_background,
        minimum_contrast: config.minimum_contrast,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_config_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "noa-config-watch-{}-{}-{name}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    #[test]
    fn watcher_detects_file_create_update_and_delete() {
        let path = temp_config_path("config");
        let mut watcher = ConfigWatcher::with_path(Some(path.clone()));
        let due = Instant::now() + CONFIG_WATCH_INTERVAL;

        assert!(matches!(watcher.tick(due), ConfigWatchTick::Waiting(_)));

        fs::write(&path, "font-size = 15\n").unwrap();
        assert!(matches!(
            watcher.tick(due + CONFIG_WATCH_INTERVAL),
            ConfigWatchTick::Changed(_)
        ));

        fs::write(&path, "font-size = 16\nbackground-opacity = 0.9\n").unwrap();
        assert!(matches!(
            watcher.tick(due + CONFIG_WATCH_INTERVAL * 2),
            ConfigWatchTick::Changed(_)
        ));

        fs::remove_file(&path).unwrap();
        assert!(matches!(
            watcher.tick(due + CONFIG_WATCH_INTERVAL * 3),
            ConfigWatchTick::Changed(_)
        ));
    }

    /// Editing only a `config-file` child (main file untouched) must still
    /// reload; a `?`-optional include that appears later must too, and a
    /// newly added include becomes tracked after `mark_current`.
    #[test]
    fn watcher_detects_edits_to_included_files() {
        let dir = temp_config_path("includes");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config");
        let child = dir.join("child.conf");
        fs::write(&child, "font-size = 18\n").unwrap();
        fs::write(
            &path,
            "font-size = 14\nconfig-file = child.conf\nconfig-file = ?optional.conf\n",
        )
        .unwrap();
        let mut watcher = ConfigWatcher::with_path(Some(path.clone()));
        let mut now = Instant::now() + CONFIG_WATCH_INTERVAL;
        assert!(matches!(watcher.tick(now), ConfigWatchTick::Waiting(_)));

        // Child edited, main file's mtime/len unchanged. Force a distinct
        // signature via length so a same-second mtime cannot mask it.
        fs::write(&child, "font-size = 20\n\n").unwrap();
        now += CONFIG_WATCH_INTERVAL;
        assert!(matches!(watcher.tick(now), ConfigWatchTick::Changed(_)));
        now += CONFIG_WATCH_INTERVAL;
        assert!(matches!(watcher.tick(now), ConfigWatchTick::Waiting(_)));

        // Optional include comes into existence.
        fs::write(dir.join("optional.conf"), "theme = X\n").unwrap();
        now += CONFIG_WATCH_INTERVAL;
        assert!(matches!(watcher.tick(now), ConfigWatchTick::Changed(_)));

        // A new include added to the main file is tracked after reload.
        let extra = dir.join("extra.conf");
        fs::write(&extra, "font-size = 30\n").unwrap();
        fs::write(
            &path,
            "config-file = child.conf\nconfig-file = extra.conf\n\n\n",
        )
        .unwrap();
        watcher.mark_current();
        assert!(watcher.includes.iter().any(|(p, _)| p == &extra));
        now += CONFIG_WATCH_INTERVAL;
        assert!(matches!(watcher.tick(now), ConfigWatchTick::Waiting(_)));
        fs::write(&extra, "font-size = 31\n\n").unwrap();
        now += CONFIG_WATCH_INTERVAL;
        assert!(matches!(watcher.tick(now), ConfigWatchTick::Changed(_)));

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn watcher_detects_new_include_edits_after_failed_reload() {
        let dir = temp_config_path("failed-reload");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config");
        let child = dir.join("child.conf");
        let grandchild = dir.join("grandchild.conf");
        let legacy = dir.join("config.toml");
        fs::write(&path, "config-file = child.conf\n").unwrap();
        fs::write(&child, "font-size = 18\n").unwrap();
        let load = || {
            noa_config::load_startup_config_from(
                &path,
                &legacy,
                noa_config::ConfigOverrides::default(),
            )
        };
        assert_eq!(load().unwrap().0.font_size, 18.0);
        let mut watcher = ConfigWatcher::with_path(Some(path.clone()));
        let mut now = Instant::now() + CONFIG_WATCH_INTERVAL;

        fs::write(
            &grandchild,
            format!(
                "client-token-file = {}\n",
                dir.join("missing-token").display()
            ),
        )
        .unwrap();
        fs::write(&child, "font-size = 18\nconfig-file = grandchild.conf\n").unwrap();
        assert!(matches!(watcher.tick(now), ConfigWatchTick::Changed(_)));
        assert!(
            load()
                .unwrap_err()
                .to_string()
                .contains("client-token-file")
        );

        // A failed reload does not call mark_current. Without another edit
        // it should stay idle, while still watching the newly added child.
        now += CONFIG_WATCH_INTERVAL;
        assert!(matches!(watcher.tick(now), ConfigWatchTick::Waiting(_)));
        fs::write(&grandchild, "font-size = 22\n").unwrap();
        now += CONFIG_WATCH_INTERVAL;
        assert!(matches!(watcher.tick(now), ConfigWatchTick::Changed(_)));
        assert_eq!(load().unwrap().0.font_size, 22.0);
        watcher.mark_current();

        // Removing the include must also remove it from the watch list,
        // even when the replacement configuration still fails to load.
        fs::write(
            &child,
            format!(
                "client-token-file = {}\n",
                dir.join("missing-token").display()
            ),
        )
        .unwrap();
        now += CONFIG_WATCH_INTERVAL;
        assert!(matches!(watcher.tick(now), ConfigWatchTick::Changed(_)));
        assert!(load().is_err());
        fs::write(&grandchild, "font-size = 24\n\n").unwrap();
        now += CONFIG_WATCH_INTERVAL;
        assert!(matches!(watcher.tick(now), ConfigWatchTick::Waiting(_)));

        fs::remove_dir_all(&dir).unwrap();
    }

    /// `expedite` (focus gain) must make the very
    /// next tick stat the file instead of waiting out the slow
    /// `CONFIG_WATCH_INTERVAL`, and must only re-time the pending check —
    /// a no-change expedited tick still reports `Waiting`, not `Changed`.
    #[test]
    fn watcher_expedite_pulls_the_next_check_to_now() {
        let path = temp_config_path("expedite");
        let mut watcher = ConfigWatcher::with_path(Some(path.clone()));
        let now = Instant::now();

        // Freshly armed: the check is a full interval away.
        assert!(matches!(watcher.tick(now), ConfigWatchTick::Waiting(_)));

        fs::write(&path, "font-size = 15\n").unwrap();
        // Without expedite the same instant would still be Waiting …
        assert!(matches!(watcher.tick(now), ConfigWatchTick::Waiting(_)));
        // … with it, the change is picked up immediately.
        watcher.expedite(now);
        assert!(matches!(watcher.tick(now), ConfigWatchTick::Changed(_)));

        // Expediting with nothing changed re-checks but stays quiet.
        watcher.expedite(now);
        assert!(matches!(watcher.tick(now), ConfigWatchTick::Waiting(_)));

        fs::remove_file(&path).ok();
    }

    #[test]
    fn changed_input_helpers_are_narrow() {
        let base = AppConfig::from_startup(
            noa_config::StartupConfig::default(),
            false,
            noa_config::ConfigOverrides::default(),
        );
        let mut themed = base.clone();
        themed.cursor_color = Some(noa_core::TerminalColor::Rgb(noa_core::Rgb::new(1, 2, 3)));
        assert!(theme_inputs_changed(&base, &themed));
        for change in [
            |c: &mut AppConfig| c.cursor_text = Some(noa_core::TerminalColor::CellForeground),
            |c: &mut AppConfig| c.cursor_opacity = 0.5,
            |c: &mut AppConfig| {
                c.adjust_cursor_thickness = Some(noa_core::MetricModifier::Absolute(1))
            },
            |c: &mut AppConfig| {
                c.adjust_cursor_height = Some(noa_core::MetricModifier::Percent(10.0))
            },
            |c: &mut AppConfig| c.cursor_style_unfocused = noa_core::UnfocusedCursorStyle::Hidden,
            |c: &mut AppConfig| {
                c.cursor_color_unfocused = Some(noa_core::TerminalColor::CellBackground)
            },
        ] {
            let mut cursor = base.clone();
            change(&mut cursor);
            assert!(theme_inputs_changed(&base, &cursor), "{cursor:?}");
        }
        assert!(!background_image_inputs_changed(&base, &themed));

        let mut image = base.clone();
        image.background_image_opacity = 0.5;
        assert!(background_image_inputs_changed(&base, &image));
        assert!(!terminal_policy_inputs_changed(&base, &image));
    }

    #[test]
    fn settings_save_and_undo_resolve_runtime_and_new_pane_defaults() {
        let path = temp_config_path("settings");
        let original =
            "quick-terminal-size = 50%,800px\ncursor-style = underline\ncursor-style-blink = false";
        fs::write(&path, original).unwrap();
        let load = || {
            let cli = noa_config::ConfigOverrides {
                font_size: Some(20.0),
                ..Default::default()
            };
            let (startup, diagnostics) = noa_config::load_startup_config_from(
                &path,
                &path.with_extension("toml"),
                cli.clone(),
            )
            .unwrap();
            assert!(
                diagnostics
                    .iter()
                    .all(|d| d.message.contains("glassmorphism")),
                "{diagnostics:?}"
            );
            AppConfig::from_startup(startup, false, cli)
        };
        let before = load();
        let updates = [
            ("font-size", "21"),
            ("cursor-style", "bar"),
            ("quick-terminal-size", "0.45"),
            ("confirm-quit", "false"),
            ("send-selection-send-enter", "true"),
            ("background-opacity", "0.80"),
            ("background-blur-radius", "12"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()));
        let undo = noa_config::write_config_updates_with_undo(&path, &updates).unwrap();
        let saved = load();
        let new_cursor = |config: &AppConfig| {
            let mut term = Terminal::new(GridSize::new(10, 5));
            config.apply_default_cursor_style(&mut term);
            term.primary.cursor.style
        };
        assert!(cursor_inputs_changed(&before, &saved));
        assert_eq!(new_cursor(&saved), CursorStyle::SteadyBar);
        assert_eq!(saved.font_size, 20.0);
        assert_eq!(
            saved.quick_terminal_size.primary,
            Some(noa_config::QuickTerminalSizeDim::Percent(45.0))
        );
        assert!(!saved.confirm_quit && saved.send_selection_send_enter);
        assert_eq!(
            (
                saved.background_opacity,
                saved.configured_background_opacity
            ),
            (0.8, 0.8)
        );
        assert_eq!(
            (
                saved.background_blur_radius,
                saved.configured_background_blur_radius
            ),
            (12, 12)
        );

        let glass = noa_config::write_config_updates_with_undo(
            &path,
            &[("glassmorphism".into(), "1".into())],
        )
        .unwrap();
        let frosted = load();
        assert_ne!(saved.glassmorphism, frosted.glassmorphism);
        assert_eq!(
            frosted.background_opacity,
            noa_config::glass_background_opacity(frosted.glassmorphism)
        );
        glass.restore().unwrap();
        assert_eq!(load().background_opacity, 0.8);

        undo.restore().unwrap();
        let restored = load();
        assert!(cursor_inputs_changed(&saved, &restored));
        assert_eq!(new_cursor(&restored), CursorStyle::SteadyUnderline);
        assert_eq!(restored.quick_terminal_size, before.quick_terminal_size);
        assert_eq!(restored.confirm_quit, before.confirm_quit);
        assert_eq!(
            restored.send_selection_send_enter,
            before.send_selection_send_enter
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        fs::remove_file(path).unwrap();
    }

    // R-9/Addendum D-1's FM-01 test clause: `scrollback-limit`,
    // `cursor-style-blink`, and `minimum-contrast` are each picked up by a
    // reload-diff function (so `ConfigWatcher`'s 500ms poll re-applies them
    // after the Settings panel's own commit, no restart needed — the badge
    // classification this backs is `theme_settings::rows::Liveness::OnSave`,
    // `RestartReason::None`), while `macos-option-as-alt` is picked up by
    // none of them (it's read only at pty spawn, `RestartReason::CommitOnly`
    // / `Liveness::OnLaunch`).
    #[test]
    fn scrollback_cursor_blink_and_contrast_are_reload_diffed_but_option_as_alt_is_not() {
        let base = AppConfig::from_startup(
            noa_config::StartupConfig::default(),
            false,
            noa_config::ConfigOverrides::default(),
        );

        let mut scrollback = base.clone();
        scrollback.scrollback_limit += 1;
        assert!(terminal_policy_inputs_changed(&base, &scrollback));
        assert!(!theme_inputs_changed(&base, &scrollback));
        assert!(!cursor_inputs_changed(&base, &scrollback));

        let mut blink = base.clone();
        blink.cursor_style_blink = Some(!blink.cursor_style_blink.unwrap_or(true));
        assert!(cursor_inputs_changed(&base, &blink));

        let mut contrast = base.clone();
        contrast.minimum_contrast += 1.0;
        assert!(theme_inputs_changed(&base, &contrast));
        assert!(!terminal_policy_inputs_changed(&base, &contrast));
        assert!(!cursor_inputs_changed(&base, &contrast));

        let mut option_as_alt = base.clone();
        option_as_alt.macos_option_as_alt = match option_as_alt.macos_option_as_alt {
            noa_config::MacosOptionAsAlt::None => noa_config::MacosOptionAsAlt::Both,
            _ => noa_config::MacosOptionAsAlt::None,
        };
        assert!(
            !theme_inputs_changed(&base, &option_as_alt),
            "macos-option-as-alt must not be reload-diffed by any of these — it's read only at pty spawn"
        );
        assert!(!terminal_policy_inputs_changed(&base, &option_as_alt));
        assert!(!cursor_inputs_changed(&base, &option_as_alt));
        assert!(!background_image_inputs_changed(&base, &option_as_alt));
    }

    /// Review finding: switching `scrollbar` between `system` and `never`
    /// asked for no redraw, so the change showed only on the next frame
    /// something else caused, and a drag under way kept going.
    #[test]
    fn a_scrollbar_change_is_seen_and_nothing_else_is() {
        let base = AppConfig::from_startup(
            noa_config::StartupConfig::default(),
            false,
            noa_config::ConfigOverrides::default(),
        );
        let mut never = base.clone();
        never.scrollbar = noa_config::Scrollbar::Never;
        let mut speed = base.clone();
        speed.mouse_scroll_multiplier.discrete += 1.0;

        assert!(scrollbar_inputs_changed(&base, &never));
        assert!(scrollbar_inputs_changed(&never, &base));
        assert!(!scrollbar_inputs_changed(&base, &speed));
        assert!(!theme_inputs_changed(&base, &never));
    }

    #[test]
    fn reloaded_config_carries_the_remote_keys_without_a_server_restart() {
        let dir = temp_config_path("remote-keys");
        fs::create_dir(&dir).unwrap();
        let path = dir.join("config");
        let load = || {
            let (startup, diagnostics) = noa_config::load_startup_config_from(
                &path,
                &path.with_extension("toml"),
                noa_config::ConfigOverrides::default(),
            )
            .unwrap();
            assert!(diagnostics.is_empty(), "{diagnostics:?}");
            AppConfig::from_startup(startup, false, noa_config::ConfigOverrides::default())
        };
        fs::write(&path, "").unwrap();
        let before = load();
        fs::write(
            &path,
            "remote-hub = noa@hub.example:443\nremote-name = home-mini\nremote-host = true\n",
        )
        .unwrap();
        let after = load();
        fs::remove_dir_all(&dir).unwrap();

        assert_eq!(before.remote_hub, None);
        assert_eq!(before.remote_name, None);
        assert!(!before.remote_host);
        assert_eq!(
            after.remote_hub,
            noa_config::RemoteHub::parse("noa@hub.example:443")
        );
        assert_eq!(
            after.remote_name,
            noa_config::RemoteName::parse("home-mini")
        );
        assert!(after.remote_name.is_some());
        assert!(after.remote_host);
        assert_eq!(
            decide_server_restart(&before, &after),
            ServerRestartAction::None
        );
    }

    #[test]
    fn server_restart_is_decided_by_enable_port_bind_token_and_scopes_only() {
        let base = AppConfig::from_startup(
            noa_config::StartupConfig::default(),
            false,
            noa_config::ConfigOverrides::default(),
        );
        assert_eq!(
            decide_server_restart(&base, &base),
            ServerRestartAction::None
        );

        let mut enabled = base.clone();
        enabled.server_enable = !enabled.server_enable;
        assert_eq!(
            decide_server_restart(&base, &enabled),
            ServerRestartAction::Restart
        );

        let mut port = base.clone();
        port.server_port = port.server_port.wrapping_add(1);
        assert_eq!(
            decide_server_restart(&base, &port),
            ServerRestartAction::Restart
        );

        let mut bind = base.clone();
        bind.server_bind = "0.0.0.0".to_string();
        assert_eq!(
            decide_server_restart(&base, &bind),
            ServerRestartAction::Restart
        );

        let mut token = base.clone();
        token.server_token = Some("changed".to_string());
        assert_eq!(
            decide_server_restart(&base, &token),
            ServerRestartAction::Restart
        );

        let mut scopes = base.clone();
        scopes.server_scopes = format!("{}x", scopes.server_scopes);
        assert_eq!(
            decide_server_restart(&base, &scopes),
            ServerRestartAction::Restart
        );

        let mut unrelated = base.clone();
        unrelated.font_size += 1.0;
        assert_eq!(
            decide_server_restart(&base, &unrelated),
            ServerRestartAction::None,
            "unrelated keys must not trigger a server restart"
        );
    }
}
