use core::ops::Range;
use core::time::Duration;

use crate::{
    BACKGROUND_QUEUE_TIME, BLOCK_SIZE, EventKind, ROUND_TRIP_INTERVAL, SPEED_INTERVAL, Step,
};

const SMALLEST_WINDOW_BLOCKS: u64 = 256 * 1024 / BLOCK_SIZE;
const LARGEST_PIECE_BLOCKS: u64 = 1024 * 1024 / BLOCK_SIZE;
const MICROSECONDS_PER_SECOND: u64 = 1_000_000;

#[derive(Default)]
pub(crate) struct Background {
    blocks_not_written: u64,
    held_since: Option<Duration>,
    average_bytes_per_second: Option<u64>,
    shortest_round_trip: Option<Duration>,
    round_trip_is_old: bool,
    round_trip_since: Duration,
    measured_until: Duration,
    measured_time: Duration,
    measured_bytes: u64,
}

impl Background {
    pub(crate) fn hold(&mut self, now: Duration, step: &mut Step) {
        if self.held_since.is_none() {
            self.held_since = Some(now);
            step.report(now, EventKind::BackgroundHeld);
        }
    }

    pub(crate) fn release(&mut self, now: Duration, step: &mut Step) {
        if let Some(since) = self.held_since.take() {
            step.report(now, EventKind::BackgroundReleased { held: now - since });
        }
    }

    pub(crate) fn next_piece(
        &mut self,
        now: Duration,
        next: &mut u64,
        block_count: u64,
        largest_piece_blocks: u64,
        is_missing: impl Fn(u64) -> bool,
    ) -> Option<Range<u64>> {
        if now - self.round_trip_since >= ROUND_TRIP_INTERVAL && self.shortest_round_trip.is_some()
        {
            if self.blocks_not_written > 0 {
                return None;
            }
            self.round_trip_is_old = true;
            self.round_trip_since = now;
        }
        let window = self.window_blocks();
        let largest = (window / 4)
            .min(LARGEST_PIECE_BLOCKS)
            .min(largest_piece_blocks);
        if self.blocks_not_written + largest > window {
            return None;
        }
        let first = (*next..block_count).find(|&block| is_missing(block));
        let first = first.unwrap_or(block_count);
        let longest = first..block_count.min(first + largest);
        let end = longest.clone().find(|&block| !is_missing(block));
        *next = end.unwrap_or(longest.end);
        let piece = first..*next;
        if piece.is_empty() {
            return None;
        }
        if self.blocks_not_written == 0 {
            self.measured_until = now;
        }
        self.blocks_not_written += piece.end - piece.start;
        Some(piece)
    }

    pub(crate) fn round_trip_finished(
        &mut self,
        now: Duration,
        requested: Duration,
        step: &mut Step,
    ) {
        let shortest = now - requested;
        if self.shortest_round_trip.is_none() {
            self.round_trip_since = now;
        }
        let is_shorter = self
            .shortest_round_trip
            .is_none_or(|previous| shortest < previous);
        if is_shorter || self.round_trip_is_old {
            self.round_trip_is_old = false;
            self.shortest_round_trip = Some(shortest);
            step.report(now, EventKind::RoundTripMeasured { shortest });
        }
    }

    pub(crate) fn blocks_not_written(&self) -> u64 {
        self.blocks_not_written
    }

    pub(crate) fn measure(&mut self, now: Duration, bytes: u64, step: &mut Step) {
        if self.blocks_not_written == 0 {
            return;
        }
        if self.round_trip_is_old {
            self.measured_until = now;
            return;
        }
        self.measured_time += now - self.measured_until;
        self.measured_until = now;
        self.measured_bytes += bytes;
        if self.measured_time < SPEED_INTERVAL {
            return;
        }
        let microseconds = self.measured_time.as_micros() as u64;
        let measured = self.measured_bytes * MICROSECONDS_PER_SECOND / microseconds;
        let average_bytes_per_second = self
            .average_bytes_per_second
            .map_or(measured, |previous| previous.midpoint(measured));
        self.average_bytes_per_second = Some(average_bytes_per_second);
        self.measured_time = Duration::ZERO;
        self.measured_bytes = 0;
        step.report(
            now,
            EventKind::SpeedMeasured {
                average_bytes_per_second,
            },
        );
    }

    pub(crate) fn ignore_time_until(&mut self, now: Duration) {
        self.measured_until = now;
    }

    pub(crate) fn make_room(&mut self, blocks: u64) {
        self.blocks_not_written -= blocks;
    }

    pub(crate) fn forget_measurements(&mut self, now: Duration) {
        self.average_bytes_per_second = None;
        self.shortest_round_trip = None;
        self.round_trip_is_old = false;
        self.measured_until = now;
        self.measured_time = Duration::ZERO;
        self.measured_bytes = 0;
    }

    fn window_blocks(&self) -> u64 {
        let window = BACKGROUND_QUEUE_TIME + self.shortest_round_trip.unwrap_or_default();
        let microseconds = window.as_micros() as u64;
        let bytes = self.average_bytes_per_second.unwrap_or_default() * microseconds
            / MICROSECONDS_PER_SECOND;
        bytes.div_ceil(BLOCK_SIZE).max(SMALLEST_WINDOW_BLOCKS)
    }
}
