//! `noa-app` — the apprt: winit event loop, window/surface, io thread, input
//! encoding, and the hardcoded inc-1 theme. The only crate in the workspace
//! (besides `noa-render`, which stays surface-less) that touches `winit` or
//! `wgpu`.

mod anim;
mod app;
mod app_actions;
// macOS-native integration: off macOS these compile to no-op shims whose
// helpers/view models are intentionally unused.
#[cfg_attr(
    not(target_os = "macos"),
    allow(dead_code, unused_imports, unused_variables)
)]
mod applescript_keys;
mod atomic_write;
pub mod auto_approve;
mod branch_poll;
mod chrome;
mod cli;
mod clipboard;
mod command_palette;
mod commands;
mod connection_qr;
mod ctl;
pub mod debounce;
#[cfg(target_os = "macos")]
mod ember;
mod ember_sprite;
mod events;
mod floating;
mod helper_program;
mod idle_ember;
mod input;
mod io_thread;
mod ipc_bridge;
mod latency_trace;
mod launch;
mod link_open;
mod localtime;
// macOS-native integration: off macOS these compile to no-op shims whose
// helpers/view models are intentionally unused.
#[cfg_attr(
    not(target_os = "macos"),
    allow(dead_code, unused_imports, unused_variables)
)]
mod macos_accessibility;
#[cfg(target_os = "macos")]
mod macos_overview_ax;
// macOS-native integration: off macOS these compile to no-op shims whose
// helpers/view models are intentionally unused.
#[cfg_attr(
    not(target_os = "macos"),
    allow(dead_code, unused_imports, unused_variables)
)]
mod macos_sidebar_ax;
// macOS-native integration: off macOS these compile to no-op shims whose
// helpers/view models are intentionally unused.
#[cfg_attr(
    not(target_os = "macos"),
    allow(dead_code, unused_imports, unused_variables)
)]
mod macos_applescript;
mod macos_blur;
// macOS-native integration: off macOS these compile to no-op shims whose
// helpers/view models are intentionally unused.
#[cfg_attr(
    not(target_os = "macos"),
    allow(dead_code, unused_imports, unused_variables)
)]
mod macos_hotkey;
#[cfg(target_os = "macos")]
mod macos_menu;
// macOS-native integration: off macOS these compile to no-op shims whose
// helpers/view models are intentionally unused.
#[cfg_attr(
    not(target_os = "macos"),
    allow(dead_code, unused_imports, unused_variables)
)]
mod macos_overlay;
// macOS-native integration: off macOS these compile to no-op shims whose
// helpers/view models are intentionally unused.
#[cfg_attr(
    not(target_os = "macos"),
    allow(dead_code, unused_imports, unused_variables)
)]
mod macos_window;
mod memory;
pub mod mirror;
pub mod mirror_sync;
mod mouse;
mod notification;
#[cfg(target_os = "macos")]
mod permission_panel;
mod process_monitor;
mod program_resume;
mod record_view;
mod remote_attach;
mod remote_cli;
mod remote_files;
mod scrollback_crypt;
mod scrollback_persist;
mod search_prompt;
mod search_worker;
mod secure_input;
mod session;
pub mod session_overview;
mod session_persist;
mod session_store;
mod sidebar;
mod skills;
pub mod split_tree;
pub mod startup_trace;
mod tab_switch_trace;
// macOS-native integration: off macOS these compile to no-op shims whose
// helpers/view models are intentionally unused.
#[cfg_attr(
    not(target_os = "macos"),
    allow(dead_code, unused_imports, unused_variables)
)]
mod text_panel;
mod theme;
mod theme_favorites;
mod theme_settings;
mod timeline;
mod widget;
#[cfg(not(target_os = "macos"))]
mod x11_window;

pub use app::AppConfig;
#[doc(hidden)]
pub use app::{mirror_windows, serve_windows};
pub use app_actions::BuildInfo;
pub use cli::{CliAction, Invocation, parse_invocation, run_action, unknown_action_message};
pub use commands::{AppCommand, FontSizeAction, SearchAction, TerminalAction, ViewportScroll};
pub use events::UserEvent;
pub use input::encode_paste;

use winit::event_loop::EventLoop;

/// Launch the terminal. Blocks until the window closes.
pub fn run(config: AppConfig) -> anyhow::Result<()> {
    // Font discovery (~60 ms) and GPU bring-up (~15 ms) are the longest
    // items on the first window's critical path; start them on workers
    // before anything else so they overlap event-loop construction,
    // `App::new`, and window creation (startup W1). See `StartupTasks`.
    // Elsewhere the GPU instance needs the event loop's display handle, so
    // the workers start right after the loop is built instead.
    #[cfg(target_os = "macos")]
    let startup_tasks = app::StartupTasks::spawn(&config, None);
    let mut builder = EventLoop::<UserEvent>::with_user_event();

    // Present as a real foreground macOS app even when launched from a plain
    // `cargo run` (not just from the .app bundle). noa installs its own
    // native menu from the winit app lifecycle, so keep winit's default menu
    // disabled to avoid duplicate app menus.
    #[cfg(target_os = "macos")]
    {
        use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
        builder.with_activation_policy(ActivationPolicy::Regular);
        builder.with_default_menu(false);
    }

    let event_loop = builder.build()?;
    #[cfg(not(target_os = "macos"))]
    let startup_tasks = app::StartupTasks::spawn(&config, Some(event_loop.owned_display_handle()));
    startup_trace::mark("event-loop-built");
    let proxy = event_loop.create_proxy();
    let mut app = app::App::new(config, proxy, startup_tasks);
    startup_trace::mark("app-constructed");
    event_loop.run_app(&mut app)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use noa_core::{Color, GridSize};
    use noa_grid::Terminal;

    /// Proves the parse -> grid path `noa-app`'s io thread relies on: feed a
    /// byte fixture with SGR color through a `Stream` into a `Terminal`, and
    /// assert specific cells carry the expected char + palette fg. No GPU or
    /// window needed.
    #[test]
    fn sgr_color_feed_produces_expected_cells() {
        let mut terminal = Terminal::new(GridSize::new(80, 24));
        let mut stream = noa_vt::Stream::new();

        let fixture: &[u8] = b"\x1b[31mRED\x1b[0m normal\r\n\x1b[32mgreen\x1b[0m";
        stream.feed(fixture, &mut terminal);

        let row0 = &terminal.active().grid[0];
        // "RED" in red (palette 1), then " normal" in default fg.
        assert_eq!(row0.cells[0].ch, 'R');
        assert_eq!(row0.cells[0].fg, Color::Palette(1));
        assert_eq!(row0.cells[1].ch, 'E');
        assert_eq!(row0.cells[1].fg, Color::Palette(1));
        assert_eq!(row0.cells[2].ch, 'D');
        assert_eq!(row0.cells[2].fg, Color::Palette(1));

        assert_eq!(row0.cells[3].ch, ' ');
        assert_eq!(row0.cells[3].fg, Color::Default);
        assert_eq!(row0.cells[4].ch, 'n');
        assert_eq!(row0.cells[4].fg, Color::Default);

        let row1 = &terminal.active().grid[1];
        assert_eq!(row1.cells[0].ch, 'g');
        assert_eq!(row1.cells[0].fg, Color::Palette(2));
        assert_eq!(row1.cells[4].ch, 'n');
        assert_eq!(row1.cells[4].fg, Color::Palette(2));

        // Cursor ends up right after "green" on row 1.
        assert_eq!(terminal.active().cursor.y, 1);
        assert_eq!(terminal.active().cursor.x, 5);
    }
}
