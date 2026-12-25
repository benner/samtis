#![no_std]

extern crate alloc;

mod block_set;
mod core;
mod message;
mod saver;

use ::core::time::Duration;

pub use crate::core::Core;
pub use crate::message::{Action, Block, Event, EventKind, Input, ReadId, Step, Waited};

pub const BLOCK_SIZE: u64 = 64 * 1024;
pub const SAVE_INTERVAL: Duration = Duration::from_secs(2);
pub const SAVE_SIZE: u64 = 64 * 1024 * 1024;
