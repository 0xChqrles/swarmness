//! The window of `hx`. It reads the records of a goal and never writes to them: what the owner
//! asks for goes to the engine.
//!
//! [`alpha`] reads, decides what keys do and draws, with the parts in `kit`; `fx` has the last word
//! on every frame.

pub mod alpha;
mod composer;
mod desktop;
mod fx;
mod kit;
mod terminal;
mod text;
pub mod theme;

pub use desktop::Copied;
pub use fx::Depth;
pub use text::is_clean;
