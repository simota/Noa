//! `noa-ipc` — JSON-RPC-over-WebSocket external control surface.
//!
//! Ghostty analog: none (new surface). Mirrors the pattern noa's existing
//! AppleScript bridge uses — mutation via an injected command channel,
//! reads via a snapshot the app publishes — but exposes it over loopback
//! TCP so non-macOS/non-AppleScript clients (CLI tools, dashboards, iOS via
//! tunnel) can drive noa. See `docs/specs/noa-server.md` for the locked
//! spec this crate implements (FR-1..19, NFR-1..5).
//!
//! This crate is GUI-agnostic: it does not depend on `winit`/`wgpu`/
//! `noa-app`. A later integration wires [`backend::IpcBackend`] to real
//! panel state and calls [`server::Server::start`] from the app.
//!
//! Concurrency model (NFR-3): no async runtime. Sync `tungstenite` +
//! thread-per-connection + `crossbeam`/`parking_lot`, matching the rest of
//! the codebase's `io_thread` model.

mod attach;
pub mod auth;
pub mod backend;
pub mod client;
pub mod error;
mod file_client;
pub mod files;
pub mod history;
pub mod layout;
pub mod protocol;
pub mod push;
#[cfg(unix)]
mod rest;
pub mod server;
pub mod timeline;
pub mod timeline_outbox;
pub mod widget;

pub use attach::{
    ATTACH_BACKPRESSURE_TIMEOUT, ATTACH_BINARY_CHUNK_BYTES, ATTACH_OUTPUT_CAPACITY_BYTES,
    ATTACH_TOKEN_TTL, ATTACH_UNACKNOWLEDGED_LIMIT_BYTES, AttachOutputError, AttachOutputReceiver,
    AttachOutputSender, acknowledged_output_channel,
};
pub use auth::{Scope, ScopeSet, constant_time_eq, load_or_create_token};
pub use backend::{
    AttachSeed, GridResult, IpcBackend, PaneRef, Reseed, SpawnTarget, TextResult, WindowRef,
};
pub use client::{
    AttachClient, AttachOutput, CONTROL_REQUEST_TIMEOUT, Client, ClientError,
    DEFAULT_ATTACH_POLL_TIMEOUT, MAX_SEND_TEXT_BYTES, Notification, SendTextOptions,
};
pub use error::{ErrorCode, IpcError};
pub use file_client::FileTransferError;
pub use files::{
    CAPABILITY_CLIPBOARD_IMAGE_V1, CAPABILITY_HOST_FILES_V1, HostFile, HostFileKind, HostFiles,
};
pub use history::{
    CAPABILITY_STYLED_HISTORY_V1, HistoryAnswer, HistoryPosition, MAX_HISTORY_PAGE_BYTES,
    StyledRows,
};
pub use layout::{
    ApplyLayoutParams, CAPABILITY_REMOTE_WINDOWS_V1, ClosingPane, ClosingPaneKind, LayoutApplied,
    LayoutChange, LayoutNode, TabLayout, WindowLayout,
};
pub use protocol::{
    AttachParams, AttachRepaint, AttachResult, Attr, CAPABILITY_ATTACH_ACKNOWLEDGE,
    CAPABILITY_BOARD_TAB, CAPABILITY_BOARD_TIMELINE_V1, CAPABILITY_PANE_ASKS_V1, DetachParams,
    EventKind, FieldMask, GetTextResult, ListPanelsResult, PALETTE_COLORS, PROTOCOL_VERSION,
    PaneColors, PaneIdResult, Panel, PanelAgent, PanelExit, PanelField, PanelSpawn,
    ResizePaneParams, Row, Span, SpanColor, SpawnConfig, SpawnParams, SplitDirection,
    SplitPlacement, TextSource, UpdateSubscriptionParams, WireId, is_plain_shell,
};
pub use push::{Broadcaster, ChangedPanel, EventMask, PushQueue};
#[cfg(unix)]
pub use rest::{Waker, Wakes, wake_pair};
pub use server::{
    ATTACH_ACKNOWLEDGEMENT_CLOSE_REASON, ATTACH_HANDSHAKE_CLOSE_REASON,
    ATTACH_TAKEN_OVER_CLOSE_REASON, MESSAGE_TOO_BIG_REASON, Server, ServerConfig, ServerHandle,
    TOO_MANY_CONNECTIONS_REASON,
};
pub use timeline::{Seq, TimelineCall, TimelineError, TimelineErrorKind};
pub use widget::{CAPABILITY_REPO_WIDGETS_V1, WidgetCall, WidgetError, WidgetErrorKind};
