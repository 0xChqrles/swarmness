//! M3 Release subsystem: fail-closed export filter, leave-one-out calibration
//! panel validation, D39 release rule (`P_now`, `h`, `P_later`), D40 per-tree
//! approval and standing rule, mock official server, D41 readiness/controller
//! state machine, post-release & bar-moved handlers, and public history replay.

pub mod actuator;
pub mod approval;
pub mod blocks;
pub mod controller;
pub mod error;
pub mod export;
pub mod mock_server;
pub mod panel;
pub mod rule;

pub use error::{ReleaseError, Result};

/// Returns the crate version string.
pub fn crate_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}
