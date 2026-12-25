use std::time::Duration;

use samtis_core::{BLOCK_SIZE, ImageId, SAVE_INTERVAL};

use crate::disk::Crash;
use crate::random::Random;

const PAGE_SIZE: u64 = 4096;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlannedRead {
    pub at: Duration,
    pub image: ImageId,
    pub offset: u64,
    pub length: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Conditions {
    pub image_sizes: Vec<u64>,
    pub delay: Duration,
    pub bytes_per_second: u64,
    pub disk_bytes_per_second: u64,
    pub in_background: bool,
    pub reads: Vec<PlannedRead>,
    pub crashes: Vec<(Duration, Crash)>,
}

impl Conditions {
    pub(crate) fn random(random: &mut Random) -> Self {
        let longest_delay = [600_000, 60_000][random.number(0..=4).min(1) as usize];
        let image_count = random.number(1..=3);
        let image_sizes = (0..image_count).map(|_| random.number(1..=20 * BLOCK_SIZE));
        let mut conditions = Self {
            image_sizes: image_sizes.collect(),
            delay: random.microseconds(1_000..=longest_delay),
            bytes_per_second: random.number(1_000_000..=10_000_000),
            disk_bytes_per_second: random.number(500_000..=100_000_000),
            in_background: random.number(0..=1) == 1,
            reads: Vec::new(),
            crashes: Vec::new(),
        };
        let mut at = Duration::ZERO;
        for _ in 0..random.number(1..=60) {
            let longest_pause = [1_500_000, 20_000][random.number(0..=4).min(1) as usize];
            at += random.microseconds(0..=longest_pause);
            let unit = [1, PAGE_SIZE][random.number(0..=1) as usize];
            let image = ImageId(random.number(0..=image_count - 1) as usize);
            conditions.reads.push(PlannedRead {
                at,
                image,
                offset: random.number(0..=conditions.image_sizes[image.0] + BLOCK_SIZE) / unit
                    * unit,
                length: random.number(0..=4 * BLOCK_SIZE) / unit * unit,
            });
        }
        let end = at + SAVE_INTERVAL + SAVE_INTERVAL;
        for _ in 0..random.number(0..=3) {
            let at = random.microseconds(0..=end.as_micros() as u64);
            let crash = [Crash::Kill, Crash::PowerLoss][random.number(0..=1) as usize];
            conditions.crashes.push((at, crash));
        }
        conditions
    }
}
