use std::num::NonZeroU64;
use std::ops::Range;
use std::time::Duration;

use samtis_core::{BLOCK_SIZE, Block, ImageId, SAVE_INTERVAL, SPEED_INTERVAL};

use crate::disk::Crash;
use crate::random::Random;

const PAGE_SIZE: u64 = 4096;
const READS_AROUND_A_LOST_ANSWER: u64 = 40;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlannedRead {
    pub at: Duration,
    pub image: ImageId,
    pub offset: u64,
    pub length: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Cut {
    pub at: Duration,
    pub image: ImageId,
    pub lasts: Duration,
    pub is_silent: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SpeedChange {
    pub at: Duration,
    pub bytes_per_second: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DelayChange {
    pub at: Duration,
    pub image: ImageId,
    pub delay: Duration,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BadBlock {
    pub block: Block,
    pub bad_answers: u32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Conditions {
    pub image_sizes: Vec<u64>,
    pub delay: Duration,
    pub longest_extra_delay: Duration,
    pub bytes_per_second: u64,
    pub speed_change: Option<SpeedChange>,
    pub delay_changes: Vec<DelayChange>,
    pub disk_bytes_per_second: u64,
    pub in_background: bool,
    pub reads: Vec<PlannedRead>,
    pub crashes: Vec<(Duration, Crash)>,
    pub cuts: Vec<Cut>,
    pub failures: Vec<(Duration, ImageId)>,
    pub disk_failures: Vec<(Duration, ImageId)>,
    pub stop: Option<Duration>,
    pub bad_blocks: Vec<BadBlock>,
    pub lost_answers: Vec<Block>,
    pub stalling_blocks: Vec<(Block, u32)>,
    pub gone_at_a_reconnect: Vec<ImageId>,
    pub low_space: Vec<Range<Duration>>,
    pub pauses: Vec<(Range<Duration>, ImageId)>,
    pub speed_limit: Option<NonZeroU64>,
}

impl Conditions {
    pub(crate) fn longest_round_trip(&self) -> Duration {
        let changed = self.delay_changes.iter().map(|change| change.delay);
        self.delay.max(changed.max().unwrap_or_default()) + self.longest_extra_delay
    }

    pub(crate) fn fastest_measured_speed(&self) -> u64 {
        let changed = self.speed_change.map(|change| change.bytes_per_second);
        let fastest = self.bytes_per_second.max(changed.unwrap_or_default());
        let measured = SPEED_INTERVAL + self.longest_extra_delay;
        fastest * measured.as_micros() as u64 / SPEED_INTERVAL.as_micros() as u64
    }

    fn lose_an_answer_among_many_reads(&mut self, random: &mut Random) {
        let image = ImageId(random.number(0..=self.image_sizes.len() as u64 - 1) as usize);
        let size = self.image_sizes[image.0].max(READS_AROUND_A_LOST_ANSWER * BLOCK_SIZE);
        self.image_sizes[image.0] = size;
        let block_count = size.div_ceil(BLOCK_SIZE);
        let lost = random.number(0..=block_count - 1);
        self.lost_answers.push(Block {
            image,
            number: lost,
        });
        let mut at = random.microseconds(0..=1_000_000);
        for position in 0..READS_AROUND_A_LOST_ANSWER {
            let number = (lost + position) % block_count;
            self.reads.push(PlannedRead {
                at,
                image,
                offset: number * BLOCK_SIZE,
                length: BLOCK_SIZE,
            });
            at += random.microseconds(500_000..=2_000_000);
        }
    }

    pub(crate) fn random(random: &mut Random) -> Self {
        let longest_delay = [600_000, 60_000][random.number(0..=4).min(1) as usize];
        let image_count = random.number(1..=3);
        let (largest_image, fastest_line) =
            [(400, 30_000_000), (20, 10_000_000)][random.number(0..=9).min(1) as usize];
        let image_sizes = (0..image_count).map(|_| random.number(1..=largest_image * BLOCK_SIZE));
        let mut conditions = Self {
            image_sizes: image_sizes.collect(),
            delay: random.microseconds(1_000..=longest_delay),
            longest_extra_delay: random.microseconds(0..=100_000) * random.number(0..=1) as u32,
            bytes_per_second: random.number(1_000_000..=fastest_line),
            speed_change: None,
            delay_changes: Vec::new(),
            disk_bytes_per_second: random.number(500_000..=100_000_000),
            in_background: random.number(0..=1) == 1,
            reads: Vec::new(),
            crashes: Vec::new(),
            cuts: Vec::new(),
            failures: Vec::new(),
            disk_failures: Vec::new(),
            stop: None,
            bad_blocks: Vec::new(),
            lost_answers: Vec::new(),
            stalling_blocks: Vec::new(),
            gone_at_a_reconnect: Vec::new(),
            low_space: Vec::new(),
            pauses: Vec::new(),
            speed_limit: None,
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
        for _ in 0..random.number(0..=2) {
            let longest_cut = [200_000_000, 3_000_000][random.number(0..=4).min(1) as usize];
            let last_moment = end.as_micros() as u64 / [1, 8][random.number(0..=1) as usize];
            conditions.cuts.push(Cut {
                at: random.microseconds(0..=last_moment),
                image: ImageId(random.number(0..=image_count - 1) as usize),
                lasts: random.microseconds(0..=longest_cut),
                is_silent: random.number(0..=2) == 0,
            });
        }
        for image in 0..conditions.image_sizes.len() {
            let cuts = conditions.cuts.iter().filter(|cut| cut.image.0 == image);
            let mut moments: Vec<Duration> = cuts.map(|cut| cut.at).collect();
            moments.push(Duration::ZERO);
            moments.push(random.microseconds(0..=end.as_micros() as u64));
            for at in moments {
                if random.number(0..=2) == 0 {
                    conditions.delay_changes.push(DelayChange {
                        at,
                        image: ImageId(image),
                        delay: random.microseconds(1_000..=longest_delay),
                    });
                }
            }
        }
        if random.number(0..=7) == 0 {
            let image = ImageId(random.number(0..=image_count - 1) as usize);
            let at = random.microseconds(0..=end.as_micros() as u64);
            conditions.failures.push((at, image));
            if random.number(0..=1) == 0 {
                let again = at + random.microseconds(0..=500_000);
                conditions.failures.push((again, image));
            }
        }
        for _ in 0..random.number(0..=3) * random.number(0..=1) {
            let image = ImageId(random.number(0..=image_count - 1) as usize);
            let block_count = conditions.image_sizes[image.0].div_ceil(BLOCK_SIZE);
            let number = random.number(0..=block_count - 1);
            conditions.bad_blocks.push(BadBlock {
                block: Block { image, number },
                bad_answers: random.number(1..=7) as u32,
            });
        }
        if random.number(0..=3) == 0 {
            conditions.speed_change = Some(SpeedChange {
                at: random.microseconds(0..=end.as_micros() as u64),
                bytes_per_second: random.number(1_000_000..=fastest_line),
            });
        }
        for _ in 0..random.number(0..=2) * random.number(0..=1) {
            let read = random.number(0..=conditions.reads.len() as u64 - 1) as usize;
            let PlannedRead { image, offset, .. } = conditions.reads[read];
            let number = offset / BLOCK_SIZE;
            conditions.lost_answers.push(Block { image, number });
        }
        if random.number(0..=3) == 0 {
            conditions.lose_an_answer_among_many_reads(random);
        }
        if random.number(0..=5) == 0 {
            let image = ImageId(random.number(0..=image_count - 1) as usize);
            let at = random.microseconds(0..=end.as_micros() as u64);
            conditions.disk_failures.push((at, image));
            if random.number(0..=1) == 0 {
                let again = at + random.microseconds(0..=500_000);
                conditions.disk_failures.push((again, image));
            }
        }
        if random.number(0..=5) == 0 {
            conditions.stop = Some(random.microseconds(0..=end.as_micros() as u64));
        }
        if random.number(0..=5) == 0 {
            let image = ImageId(random.number(0..=image_count - 1) as usize);
            let block_count = conditions.image_sizes[image.0].div_ceil(BLOCK_SIZE);
            let number = random.number(0..=block_count - 1);
            let stalls = random.number(1..=7) as u32;
            let block = Block { image, number };
            conditions.stalling_blocks.push((block, stalls));
        }
        if random.number(0..=5) == 0 {
            let image = ImageId(random.number(0..=image_count - 1) as usize);
            conditions.gone_at_a_reconnect.push(image);
        }
        for _ in 0..random.number(0..=2) * random.number(0..=1) {
            let start = random.microseconds(0..=end.as_micros() as u64);
            let end = start + random.microseconds(0..=30_000_000);
            conditions.low_space.push(start..end);
        }
        for _ in 0..random.number(0..=2) * random.number(0..=1) {
            let image = ImageId(random.number(0..=image_count - 1) as usize);
            let start = random.microseconds(0..=end.as_micros() as u64);
            let end = start + random.microseconds(0..=10_000_000);
            conditions.pauses.push((start..end, image));
        }
        if random.number(0..=3) == 0 {
            conditions.speed_limit = NonZeroU64::new(random.number(200_000..=20_000_000));
        }
        conditions
    }
}
