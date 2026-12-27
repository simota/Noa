//! Workflow definitions, the deterministic execution state machine, and durable
//! local storage. The native window and live Noa adapters are separate callers.

pub mod adapters;
pub mod bundle;
pub mod client;
pub mod command;
pub mod ember;
pub mod engine;
pub mod integration;
pub mod metrics;
pub mod model;
pub mod planning;
pub mod runner;
pub mod service;
pub mod start;
pub mod store;
pub mod tasks;

#[test]
fn deliberate_test_failure_preview() {
    assert_eq!(1 + 1, 3);
}
