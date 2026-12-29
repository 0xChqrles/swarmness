//! What runs a goal: the engine, the keeper loop with its workers, calls and services, the
//! versions, and what agents and the owner's window ask of them.

pub mod ask;
mod awake;
mod calls;
pub mod common;
pub mod control;
pub mod engine;
pub mod goal;
pub mod images;
mod instrument;
pub mod keeper_loop;
pub mod keeper_prompt;
mod leftovers;
pub mod notices;
pub mod records;
pub mod services;
pub mod versions;
