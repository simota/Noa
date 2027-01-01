//! Input-driven `App` operations — terminal/font/search actions,
//! search prompt & command palette keys, clipboard, confirm dialog,
//! PTY writes, split-drag, scrollbar, and hover-link handling.

mod clipboard_confirm;
mod copy_mode;
mod ime;
mod kitty_clipboard;
mod layout;
mod overlays;
mod pointer;
mod process_monitor;
mod scrollbar;
mod search;
mod tab_title;
mod terminal;
mod text_panel;
mod theme_settings;

pub(in crate::app) use clipboard_confirm::CLIPBOARD_READ_ARM_DELAY;
pub(in crate::app) use copy_mode::{
    copy_mode_should_exit_for_pty_bytes, copy_mode_should_swallow_super_key,
};
pub(in crate::app) use ime::SentImeCursorAreas;
#[cfg(test)]
pub(in crate::app) use kitty_clipboard::{ReplyPath, send_replies};
pub(in crate::app) use overlays::ActiveOverlay;
pub(crate) use pointer::resolve_hover_path_with;
pub(in crate::app) use pointer::{
    PATH_PROBE_CACHE_CAP, PATH_PROBE_TTL, hover_range, path_hover_range,
};
pub(in crate::app) use search::chord_is_not_text;
pub(crate) use terminal::{ime_trace_enabled, ime_trace_text};
