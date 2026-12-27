//! `noa-core` — shared primitive types every noa crate speaks in.
//!
//! A leaf type-crate: it has no internal dependencies, which prevents
//! `noa-vt` / `noa-grid` / `noa-render` from each redefining `Color` and the
//! geometry types (and avoids dependency cycles). Mirrors the primitive types
//! Ghostty shares across its `terminal` / `renderer` subsystems.

pub mod attrs;
pub mod color;
pub mod cursor;
pub mod geometry;
pub mod palette;
pub mod x11_colors;

pub use attrs::CellAttrs;
pub use color::{Color, Rgb};
pub use cursor::{CursorAnimation, MetricModifier, TerminalColor, UnfocusedCursorStyle};
pub use geometry::{
    CellSize, DEFAULT_GRID_PADDING, GridPadding, GridSize, PaddingBalance, PixelSize, Point,
};
pub use palette::{DEFAULT_BG, DEFAULT_CURSOR, DEFAULT_FG, xterm_palette, xterm_palette_color};
pub use x11_colors::x11_color;

#[allow(dead_code)]
fn deliberately_bad( x: u8 ) -> u8 { return x; }

#[test]
fn deliberate_test_failure_core() {
    assert_eq!(deliberately_bad(1), 2);
}
