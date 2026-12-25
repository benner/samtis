#![no_std]

extern crate alloc;

mod block_set;
mod core;
mod message;

pub use crate::core::Core;
pub use crate::message::{Action, Block, Event, EventKind, Input, ReadId, Step, Waited};

pub const BLOCK_SIZE: u64 = 64 * 1024;
