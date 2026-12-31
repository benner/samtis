#![no_std]

extern crate alloc;

mod background;
mod block_set;
mod core;
mod image;
mod lost_line;
mod message;
mod rejections;
mod saver;
mod silence;
mod space;
mod speed_limit;

use ::core::time::Duration;

pub use crate::core::Core;
pub use crate::message::{Action, Block, Event, EventKind, ImageId, Input, ReadId, Step, Waited};

pub const ANSWER_TIME_LIMIT: Duration = Duration::from_secs(30);
pub const BLOCK_SIZE: u64 = 64 * 1024;
pub const BACKGROUND_QUEUE_TIME: Duration = Duration::from_millis(500);
pub const BLOCK_ATTEMPTS: u32 = 3;
pub const RETRY_PAUSE: Duration = Duration::from_secs(1);
pub const LONGEST_CONNECT_PAUSE: Duration = Duration::from_secs(60);
pub const READ_TIME_LIMIT: Duration = Duration::from_secs(60);
pub const ROUND_TRIP_INTERVAL: Duration = Duration::from_secs(30);
pub const SAVE_INTERVAL: Duration = Duration::from_secs(2);
pub const SILENCE_LIMIT: Duration = Duration::from_secs(15);
pub const SPACE_CHECK_INTERVAL: Duration = Duration::from_secs(10);
pub const SPEED_INTERVAL: Duration = Duration::from_millis(500);
pub const SAVE_SIZE: u64 = 64 * 1024 * 1024;
