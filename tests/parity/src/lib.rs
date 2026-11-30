//! `noa-parity` — fixture-based screen-dump regression harness.
//!
//! Feeds raw byte streams through the real parse→state pipeline
//! ([`noa_vt::Stream`] → [`noa_grid::Terminal`]) and renders the final screen
//! as a stable, diffable text dump. Fixture files under `fixtures/` pin the
//! observable behavior. The `parity-oracle` binary replays the same inputs
//! in two reference terminals, xterm ([`xterm`]) and Ghostty's own VT core
//! ([`ghostty`]), and fuzzes against Ghostty ([`fuzz`]). See `README.md` in
//! this directory for the fixture format, the bless workflow and the oracle.

pub mod diff;
pub mod dump;
pub mod fixture;
pub mod fuzz;
pub mod ghostty;
pub mod oracle;
pub mod xterm;

#[cfg(test)]
mod tests;

pub use diff::render_diff;
pub use dump::{DumpMode, run_fixture, run_fixture_with_mode};
pub use fixture::{DivergenceKind, Fixture};
