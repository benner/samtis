use std::collections::BTreeMap;
use std::time::Duration;

use samtis_core::{Action, BLOCK_SIZE, Core, Event, Input, ReadId, Step};

use crate::checker::{Checker, Problem};
use crate::disk::{Disk, bytes_of};
use crate::program::Program;
use crate::random::Random;

const PAGE_SIZE: u64 = 4096;
const STEP_LIMIT: u64 = 10_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Failure {
    pub seed: u64,
    pub at: Duration,
    pub problem: Problem,
}

struct Line {
    delay: Duration,
    bytes_per_second: u64,
    busy_until: Duration,
}

impl Line {
    fn deliver(&mut self, now: Duration, bytes: u64) -> Duration {
        let transfer = Duration::from_micros(bytes * 1_000_000 / self.bytes_per_second);
        self.busy_until = self.busy_until.max(now + self.delay) + transfer;
        self.busy_until
    }
}

struct World {
    now: Duration,
    random: Random,
    original: Vec<u8>,
    disk: Disk,
    line: Line,
    schedule: BTreeMap<(Duration, u64), Input>,
    scheduled: u64,
    checker: Checker,
    events: Vec<Event>,
}

impl World {
    fn new(seed: u64) -> Self {
        let mut random = Random::new(seed);
        let image_size = random.number(1..=20 * BLOCK_SIZE);
        let mut world = Self {
            now: Duration::ZERO,
            original: random.bytes_without_zero(image_size),
            disk: Disk::new(image_size),
            line: Line {
                delay: random.microseconds(1_000..=60_000),
                bytes_per_second: random.number(1_000_000..=10_000_000),
                busy_until: Duration::ZERO,
            },
            random,
            schedule: BTreeMap::new(),
            scheduled: 0,
            checker: Checker::default(),
            events: Vec::new(),
        };
        world.schedule_reads();
        world
    }

    fn image_size(&self) -> u64 {
        self.original.len() as u64
    }

    fn schedule_reads(&mut self) {
        let mut arrival = Duration::ZERO;
        for read in 0..self.random.number(1..=60) {
            let longest_pause = [1_500_000, 20_000][self.random.number(0..=4).min(1) as usize];
            arrival += self.random.microseconds(0..=longest_pause);
            let unit = [1, PAGE_SIZE][self.random.number(0..=1) as usize];
            let input = Input::ReadArrived {
                read: ReadId(read),
                offset: self.random.number(0..=self.image_size()) / unit * unit,
                length: self.random.number(0..=4 * BLOCK_SIZE) / unit * unit,
            };
            self.schedule(arrival, input);
        }
    }

    fn schedule(&mut self, at: Duration, input: Input) {
        self.schedule.insert((at, self.scheduled), input);
        self.scheduled += 1;
    }

    fn next_input(&mut self) -> Option<Input> {
        let ((now, _), input) = self.schedule.pop_first()?;
        self.now = now;
        match input {
            Input::ReadArrived {
                read,
                offset,
                length,
            } => {
                let end = (offset + length).min(self.image_size());
                self.checker.read_arrived(now, read, offset..end);
            }
            Input::BlockFetched(block) => self.checker.block_fetched(now, block),
            Input::BlockWritten(block) => self.disk.finish_write(block, &self.original),
            Input::DataSynced => self.disk.finish_sync(),
            Input::AddedToMap => self.disk.finish_adding_to_map(),
            Input::Woke => {}
        }
        Some(input)
    }

    fn follow(&mut self, step: Step) -> Result<(), Problem> {
        for action in step.actions {
            match action {
                Action::Fetch(block) => {
                    self.checker.fetch_requested(block)?;
                    let delivered = self
                        .line
                        .deliver(self.now, bytes_of(block, self.original.len()).len() as u64);
                    self.schedule(delivered, Input::BlockFetched(block));
                }
                Action::Write(block) => {
                    let written = self.now + self.random.microseconds(0..=5_000);
                    self.schedule(written, Input::BlockWritten(block));
                }
                Action::SyncData => {
                    self.disk.start_sync();
                    let synced = self.now + self.random.microseconds(0..=1_000_000);
                    self.schedule(synced, Input::DataSynced);
                }
                Action::AddToMap(blocks) => {
                    self.disk.start_adding_to_map(blocks)?;
                    let written = self.now + self.random.microseconds(0..=5_000);
                    self.schedule(written, Input::AddedToMap);
                }
                Action::WakeAt(time) => self.schedule(time.max(self.now), Input::Woke),
                Action::Answer(read) => {
                    self.checker.read_answered(
                        self.now,
                        read,
                        self.disk.bytes(),
                        &self.original,
                    )?;
                }
            }
        }
        for event in step.events {
            self.checker.event(event)?;
            self.events.push(event);
        }
        Ok(())
    }

    fn run(mut self, seed: u64, program: &mut dyn Program) -> Result<Vec<Event>, Failure> {
        match self.play(program) {
            Ok(()) => Ok(self.events),
            Err(problem) => Err(Failure {
                seed,
                at: self.now,
                problem,
            }),
        }
    }

    fn play(&mut self, program: &mut dyn Program) -> Result<(), Problem> {
        program.start(self.image_size(), Vec::new());
        for _ in 0..STEP_LIMIT {
            let Some(input) = self.next_input() else {
                return self.checker.finished(self.disk.map());
            };
            self.follow(program.handle(self.now, input))?;
        }
        Err(Problem::NeverEnds)
    }
}

pub fn run(seed: u64) -> Result<Vec<Event>, Failure> {
    run_with(seed, &mut Core::new(0))
}

pub fn run_with(seed: u64, program: &mut dyn Program) -> Result<Vec<Event>, Failure> {
    World::new(seed).run(seed, program)
}
