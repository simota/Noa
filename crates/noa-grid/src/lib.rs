//! `noa-grid` — the terminal state model: screen grid, cursor, modes, tab
//! stops, and the [`noa_vt::Handler`] implementation that mutates them.
//!
//! Ghostty analog: `terminal/Terminal.zig`, `Screen.zig`, `page.zig`,
//! `modes.zig`. The active area is a flat `Vec<Row>` of inlined `Cell`s;
//! scrollback is paged, style-interned, byte-bounded storage (`scrollback.rs`)
//! sized by the `scrollback-limit` config.

pub mod cell;
mod charset;
pub mod copy_mode;
pub mod cursor;
mod glyph_protocol;
mod grapheme;
pub mod kitty;
pub mod kitty_clipboard;
pub mod kitty_keyboard;
pub mod kitty_placeholder;
mod logical_line;
pub mod modes;
mod osc;
pub mod path;
pub mod screen;
mod scrollback;
pub mod search;
pub mod selection;
mod sixel;
pub mod snapshot;
pub mod tabstops;
pub mod terminal;
pub mod url;
mod word;
mod xt_checksum;

#[cfg(test)]
mod tests;

pub use cell::{Cell, Hyperlink, HyperlinkId, RingGrid, Row};
pub use copy_mode::{CopyDirection, CopyModeCancel, CopyModeState, CopyMotion};
pub use cursor::{Cursor, CursorStyle, HorizontalMargins, ScrollRegion};
pub use grapheme::GraphemeId;
pub use kitty::{ImageStore, KittyImage};
pub use kitty_keyboard::{
    KITTY_ALL_FLAGS, KITTY_DISAMBIGUATE, KITTY_REPORT_ALL_KEYS, KITTY_REPORT_ALTERNATE_KEYS,
    KITTY_REPORT_ASSOCIATED_TEXT, KITTY_REPORT_EVENT_TYPES, KittyKeyboard, SetMode,
};
pub use kitty_placeholder::{PLACEHOLDER, PlaceholderRun, scan_row};
pub use logical_line::LogicalLine;
pub use modes::ModeState;
pub use osc::{
    AgentBlock, AgentState, AgentStatus, AnswerColors, Notification, Osc52Policy,
    ProgramResumeAction, ProgramResumeReport, ProgressCue, ProgressUpdate, ProgressValue,
    TerminalColors, TerminalProgress, file_uri_path_on, local_file_uri_path,
};
pub use path::{PathMatch, detect_path_at_column};
pub use screen::{KittyParent, KittyPlacement, Screen, VisibleKittyPlacement, kitty_image_size};
pub use search::{SearchAnchor, SearchMatch, SearchState};
pub use selection::{Selection, SelectionPoint, SelectionSnapshot};
pub use snapshot::{
    EncodedHistoryRows, HistoryPage, HistoryRows, MAX_HISTORY_PAGE_ROWS, ScrollbackSnapshot,
    ScrollbackSnapshotInput,
};
pub use tabstops::Tabstops;
pub use terminal::{
    HistoryPosition, PromptJump, ShellIntegrationMark, ShellIntegrationMarkKind, Terminal,
    WindowResizeRequest,
};
pub use url::{UrlMatch, detect_url_at_column};
pub use word::WordBoundaries;
pub use xt_checksum::XtChecksumFlags;
