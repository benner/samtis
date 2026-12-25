#![no_std]

extern crate alloc;

mod background;
mod block_set;
mod core;
mod image;
mod message;
mod saver;

use ::core::time::Duration;

pub use crate::core::Core;
pub use crate::message::{Action, Block, Event, EventKind, ImageId, Input, ReadId, Step, Waited};

pub const BLOCK_SIZE: u64 = 64 * 1024;
pub const BACKGROUND_WINDOW: Duration = Duration::from_millis(500);
pub const SAVE_INTERVAL: Duration = Duration::from_secs(2);
pub const SAVE_SIZE: u64 = 64 * 1024 * 1024;
