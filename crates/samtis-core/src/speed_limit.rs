use core::num::NonZeroU64;
use core::time::Duration;

use crate::{Action, BLOCK_SIZE, Step};

const PIECES_PER_SECOND: u64 = 4;
const MICROSECONDS_PER_SECOND: u64 = 1_000_000;

#[derive(Default)]
pub(crate) struct SpeedLimit {
    pub(crate) bytes_per_second: Option<NonZeroU64>,
    next_piece_at: Duration,
}

impl SpeedLimit {
    pub(crate) fn largest_piece_blocks(&self, now: Duration) -> u64 {
        if now < self.next_piece_at {
            return 0;
        }
        self.bytes_per_second.map_or(u64::MAX, |limit| {
            (limit.get() / PIECES_PER_SECOND / BLOCK_SIZE).max(1)
        })
    }

    pub(crate) fn requested(&mut self, now: Duration, blocks: u64, step: &mut Step) {
        if let Some(limit) = self.bytes_per_second {
            let microseconds =
                (blocks * BLOCK_SIZE * MICROSECONDS_PER_SECOND).div_ceil(limit.get());
            self.next_piece_at = now + Duration::from_micros(microseconds);
            step.actions.push(Action::WakeAt(self.next_piece_at));
        }
    }
}
