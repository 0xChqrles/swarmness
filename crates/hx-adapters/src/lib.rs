//! The tools of the vendors: which accounts there are and what they have left ([`accounts`]), how a
//! session of `claude`, `codex` or `agy` is started, read and ended ([`Adapter`]), and what an agent
//! is doing in it ([`activity`]).

pub mod accounts;
pub mod activity;
pub mod adapter;
pub mod agy;
pub mod claude;
pub mod clock;
pub mod codex;
pub mod env;
pub mod error;
mod folders;
#[cfg(target_os = "linux")]
pub mod proc;
mod setup;
pub mod stream;
pub mod types;

pub use adapter::{is_process_group_alive, spawn_in_process_group, stop_process_group, Adapter};
pub use agy::parse_agy_stream;
pub use claude::parse_claude_stream;
pub use clock::{Clock, SystemClock, TestClock};
pub use codex::parse_codex_stream;
pub use env::is_forbidden_api_key_var;
pub use error::AdapterError;
pub use folders::remove_tree_force;
pub use types::{
    LegStartSpec, NormalEventKind, ParsedStream, ProviderKind, QuotaProbeRow, PAID_USAGE,
};
