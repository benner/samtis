use std::collections::BTreeMap;
use std::time::Duration;

use samtis_core::{Action, BLOCK_SIZE, Block, Core, Event, Input, ReadId, Step};

use crate::checker::{Checker, Problem};
use crate::random::Random;

const PAGE_SIZE: u64 = 4096;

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
    disk: Vec<u8>,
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
            disk: vec![0; image_size as usize],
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
            arrival += self.random.microseconds(0..=20_000);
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
            Input::BlockWritten(block) => {
                let start = (block.0 * BLOCK_SIZE) as usize;
                let end = start + self.block_length(block) as usize;
                self.disk[start..end].copy_from_slice(&self.original[start..end]);
            }
            Input::DataSynced | Input::AddedToMap | Input::Woke => {}
        }
        Some(input)
    }

    fn block_length(&self, block: Block) -> u64 {
        BLOCK_SIZE.min(self.image_size() - block.0 * BLOCK_SIZE)
    }

    fn follow(&mut self, step: Step) -> Result<(), Problem> {
        for action in step.actions {
            match action {
                Action::Fetch(block) => {
                    self.checker.fetch_requested(block)?;
                    let delivered = self.line.deliver(self.now, self.block_length(block));
                    self.schedule(delivered, Input::BlockFetched(block));
                }
                Action::Write(block) => {
                    let written = self.now + self.random.microseconds(0..=5_000);
                    self.schedule(written, Input::BlockWritten(block));
                }
                Action::SyncData => {
                    let synced = self.now + self.random.microseconds(0..=50_000);
                    self.schedule(synced, Input::DataSynced);
                }
                Action::AddToMap(_) => {
                    let written = self.now + self.random.microseconds(0..=5_000);
                    self.schedule(written, Input::AddedToMap);
                }
                Action::WakeAt(time) => self.schedule(time, Input::Woke),
                Action::Answer(read) => {
                    self.checker
                        .read_answered(self.now, read, &self.disk, &self.original)?;
                }
            }
        }
        for event in step.events {
            self.checker.event(event)?;
            self.events.push(event);
        }
        Ok(())
    }

    fn run(
        mut self,
        seed: u64,
        handle: &mut dyn FnMut(Duration, Input) -> Step,
    ) -> Result<Vec<Event>, Failure> {
        match self.play(handle) {
            Ok(()) => Ok(self.events),
            Err(problem) => Err(Failure {
                seed,
                at: self.now,
                problem,
            }),
        }
    }

    fn play(&mut self, handle: &mut dyn FnMut(Duration, Input) -> Step) -> Result<(), Problem> {
        while let Some(input) = self.next_input() {
            self.follow(handle(self.now, input))?;
        }
        self.checker.finished()
    }
}

pub fn run(seed: u64) -> Result<Vec<Event>, Failure> {
    run_with(seed, |image_size| {
        let mut core = Core::new(image_size);
        move |now, input| core.handle(now, input)
    })
}

pub fn run_with<Handle>(seed: u64, start: impl FnOnce(u64) -> Handle) -> Result<Vec<Event>, Failure>
where
    Handle: FnMut(Duration, Input) -> Step,
{
    let world = World::new(seed);
    let mut handle = start(world.image_size());
    world.run(seed, &mut handle)
}
