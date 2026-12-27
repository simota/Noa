//! The review widget's core: target capture, the event-sourced model, the
//! engine that runs blind and cross-examination rounds, and the session
//! store. The binary (`main.rs`) adds the UI and the live link to Noa.

pub mod auto_assign;
pub mod capture;
pub mod engine;
pub mod follow_up;
pub mod fsx;
pub mod model;
pub mod sibling;
pub mod store;
pub mod task_links;
pub mod timeline;

#[cfg(test)]
pub(crate) mod testkit;

pub fn deliberate_type_error() -> u8 {
    "not a number"
}
