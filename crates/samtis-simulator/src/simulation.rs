use std::collections::{BTreeMap, BTreeSet};
use std::mem;
use std::num::NonZeroU64;
use std::ops::Range;
use std::time::Duration;

use samtis_core::{Action, Block, Core, Event, ImageId, Input, ReadId, Step};

use crate::checker::{Checker, Problem};
use crate::conditions::{Conditions, Cut, DelayChange, SpeedChange};
use crate::disk::{Crash, Interrupted};
use crate::image::Image;
use crate::program::Program;
use crate::random::Random;
use crate::telemetry::Telemetry;

const STEP_LIMIT: u64 = 10_000;
const LINE_ALIVE_INTERVAL: Duration = Duration::from_secs(1);
const SPACE_CHECK_TIME: Duration = Duration::from_millis(1);
const LONGEST_LATENESS: u64 = 500_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Failure {
    pub seed: u64,
    pub at: Duration,
    pub problem: Problem,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Restart {
    pub at: Duration,
    pub crash: Crash,
    pub saved_blocks: u64,
    pub unsaved_blocks: u64,
    pub interrupted: Interrupted,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Report {
    pub events: Vec<Event>,
    pub restarts: Vec<Restart>,
}

enum Happening {
    Input(Input),
    Crash(Crash),
    Cut(Cut),
    Failure(ImageId),
    DiskFailure(ImageId),
    Stop,
    DelayChange(DelayChange),
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Connection {
    Ready,
    Silent,
    Stalled,
    Lost,
    Connecting,
    Failed,
}

#[derive(Clone, Copy)]
struct Server {
    connection: Connection,
    away_until: Duration,
    delay: Duration,
}

impl Server {
    fn has_line(&self) -> bool {
        matches!(
            self.connection,
            Connection::Ready | Connection::Silent | Connection::Stalled
        )
    }
}

struct Pipe {
    bytes_per_second: u64,
    change: Option<SpeedChange>,
    busy_until: Duration,
}

fn answered_block(happening: &Happening) -> Option<Block> {
    match happening {
        Happening::Input(Input::BlockFetched(block) | Input::BlockRejected(block)) => Some(*block),
        _ => None,
    }
}

impl Pipe {
    fn transfer(&mut self, earliest: Duration, bytes: u64) -> Duration {
        let start = self.busy_until.max(earliest);
        let bytes_per_second = match self.change {
            Some(change) if start >= change.at => change.bytes_per_second,
            _ => self.bytes_per_second,
        };
        self.busy_until = start + Duration::from_micros(bytes * 1_000_000 / bytes_per_second);
        self.busy_until
    }
}

struct World {
    now: Duration,
    random: Random,
    images: Vec<Image>,
    servers: Vec<Server>,
    line: Pipe,
    disk: Pipe,
    schedule: BTreeMap<(Duration, u64), Happening>,
    scheduled: u64,
    checker: Checker,
    telemetry: Telemetry,
    longest_extra_delay: Duration,
    in_background: bool,
    speed_limit: Option<NonZeroU64>,
    bad_answers: BTreeMap<Block, u32>,
    lost_answers: BTreeSet<Block>,
    stalls: BTreeMap<Block, u32>,
    gone_at_a_reconnect: BTreeSet<ImageId>,
    low_space: Vec<Range<Duration>>,
    withheld: BTreeSet<Block>,
    is_stopping: bool,
    report: Report,
}

impl World {
    fn new(conditions: &Conditions, mut random: Random) -> Self {
        let sizes = &conditions.image_sizes;
        let mut world = Self {
            now: Duration::ZERO,
            images: sizes
                .iter()
                .map(|&size| Image::new(size, &mut random))
                .collect(),
            servers: vec![
                Server {
                    connection: Connection::Ready,
                    away_until: Duration::ZERO,
                    delay: conditions.delay,
                };
                sizes.len()
            ],
            line: Pipe {
                bytes_per_second: conditions.bytes_per_second,
                change: conditions.speed_change,
                busy_until: Duration::ZERO,
            },
            disk: Pipe {
                bytes_per_second: conditions.disk_bytes_per_second,
                change: None,
                busy_until: Duration::ZERO,
            },
            random,
            schedule: BTreeMap::new(),
            scheduled: 0,
            checker: Checker::new(conditions),
            telemetry: Telemetry::new(conditions.fastest_measured_speed()),
            longest_extra_delay: conditions.longest_extra_delay,
            in_background: conditions.in_background,
            speed_limit: conditions.speed_limit,
            bad_answers: conditions
                .bad_blocks
                .iter()
                .map(|bad| (bad.block, bad.bad_answers))
                .collect(),
            lost_answers: conditions.lost_answers.iter().copied().collect(),
            stalls: conditions.stalling_blocks.iter().copied().collect(),
            gone_at_a_reconnect: conditions.gone_at_a_reconnect.iter().copied().collect(),
            low_space: conditions.low_space.clone(),
            withheld: BTreeSet::new(),
            is_stopping: false,
            report: Report::default(),
        };
        for (read, planned) in (0..).zip(&conditions.reads) {
            let input = Input::ReadArrived {
                image: planned.image,
                read: ReadId(read),
                offset: planned.offset,
                length: planned.length,
            };
            world.schedule(planned.at, input);
        }
        for &(at, crash) in &conditions.crashes {
            world.schedule_happening(at, Happening::Crash(crash));
        }
        for &cut in &conditions.cuts {
            world.schedule_happening(cut.at, Happening::Cut(cut));
        }
        for &(at, image) in &conditions.failures {
            world.schedule_happening(at, Happening::Failure(image));
        }
        for &(at, image) in &conditions.disk_failures {
            world.schedule_happening(at, Happening::DiskFailure(image));
        }
        for (paused, image) in &conditions.pauses {
            world.schedule(paused.start, Input::Pause(*image));
            world.schedule(paused.end, Input::Resume(*image));
        }
        if let Some(at) = conditions.stop {
            world.schedule_happening(at, Happening::Stop);
        }
        for &change in &conditions.delay_changes {
            world.schedule_happening(change.at, Happening::DelayChange(change));
        }
        world
    }

    fn map(&self) -> BTreeSet<Block> {
        let maps = self.images.iter().map(|image| image.disk.map());
        maps.flatten().copied().collect()
    }

    fn deliver(&mut self, block: Block) {
        let server = &mut self.servers[block.image.0];
        if server.connection == Connection::Stalled {
            return;
        }
        if server.connection != Connection::Ready || self.lost_answers.remove(&block) {
            self.withheld.insert(block);
            return;
        }
        if let Some(left) = self.stalls.get_mut(&block)
            && *left > 0
        {
            *left -= 1;
            server.connection = Connection::Stalled;
            return;
        }
        let length = self.images[block.image.0].length_of(block);
        let earliest = self.now + self.servers[block.image.0].delay;
        let delivered = self.line.transfer(earliest, length);
        let mut alive_at = earliest + LINE_ALIVE_INTERVAL;
        while alive_at < delivered {
            self.schedule(alive_at, Input::LineAlive(block.image));
            alive_at += LINE_ALIVE_INTERVAL;
        }
        let longest_extra_delay = self.longest_extra_delay.as_micros() as u64;
        let extra_delay = self.random.microseconds(0..=longest_extra_delay);
        let answer = match self.bad_answers.get_mut(&block) {
            Some(left) if *left > 0 => {
                *left -= 1;
                Input::BlockRejected(block)
            }
            _ => Input::BlockFetched(block),
        };
        self.schedule(delivered + extra_delay, answer);
    }

    fn schedule(&mut self, at: Duration, input: Input) {
        self.schedule_happening(at, Happening::Input(input));
    }

    fn schedule_happening(&mut self, at: Duration, happening: Happening) {
        self.schedule.insert((at, self.scheduled), happening);
        self.scheduled += 1;
    }

    fn next(&mut self) -> Option<Happening> {
        let ((now, _), happening) = self.schedule.pop_first()?;
        self.now = now;
        Some(happening)
    }

    fn apply(&mut self, input: Input) -> Result<(), Problem> {
        self.telemetry.input(self.now, input);
        match input {
            Input::ReadArrived {
                image,
                read,
                offset,
                length,
            } => {
                let size = self.images[image.0].size();
                let bytes = offset.min(size)..offset.saturating_add(length).min(size);
                self.checker.read_arrived(self.now, image, read, bytes);
            }
            Input::BlockFetched(block) => {
                if self.servers[block.image.0].has_line() {
                    self.checker.block_fetched(self.now, block);
                }
            }
            Input::BlockRejected(block) => {
                if self.servers[block.image.0].has_line() {
                    let attempt = self.checker.block_rejected(self.now, block)?;
                    self.telemetry.block_rejected(block, attempt);
                }
            }
            Input::BlockWritten(Block { image, .. })
            | Input::DataSynced(image)
            | Input::AddedToMap(image)
            | Input::DiskFailed(image)
                if self.images[image.0].disk.has_failed => {}
            Input::DiskFailed(image) => {
                self.servers[image.0].connection = Connection::Failed;
                let state = &mut self.images[image.0];
                let map = state.disk.map().clone();
                state.disk.fail(&state.original, &mut self.random);
                let blocks = self.checker.disk_failed(self.now, image, &map)?;
                self.telemetry.disk_failed(image, blocks);
            }
            Input::BlockWritten(block) => {
                let image = &mut self.images[block.image.0];
                image.disk.finish_write(block, &image.original);
                self.checker.block_written(block);
            }
            Input::DataSynced(image) => self.images[image.0].disk.finish_sync(),
            Input::AddedToMap(image) => self.images[image.0].disk.finish_adding_to_map(),
            Input::LineLost(image)
            | Input::LineReady(image)
            | Input::ConnectFailed(image)
            | Input::ImageFailed(image)
                if self.servers[image.0].connection == Connection::Failed => {}
            Input::LineLost(image) => {
                self.servers[image.0].connection = Connection::Lost;
                self.withheld.retain(|block| block.image != image);
                self.checker.line_lost(self.now, image)?;
                if let Some(block) = self.telemetry.take_suspect()
                    && let Some(attempt) = self.checker.block_suspected(self.now, block)
                {
                    self.telemetry.block_suspected(block, attempt);
                }
            }
            Input::ConnectFailed(image) => self.servers[image.0].connection = Connection::Lost,
            Input::ImageFailed(image) => {
                self.servers[image.0].connection = Connection::Failed;
                self.checker.image_failed(self.now, image)?;
            }
            Input::LineReady(image) => {
                self.servers[image.0].connection = Connection::Ready;
                self.checker.line_ready(image);
            }
            Input::Stop => {
                self.is_stopping = true;
                for position in 0..self.servers.len() {
                    self.servers[position].connection = Connection::Failed;
                    self.checker.image_failed(self.now, ImageId(position))?;
                }
            }
            Input::SpaceChecked { is_low } => {
                self.checker.space_is_low = is_low && !self.is_stopping;
            }
            Input::Pause(image) => self.checker.set_paused(image, true),
            Input::Resume(image) => self.checker.set_paused(image, false),
            Input::LimitBackground(_)
            | Input::StartBackground
            | Input::LineAlive(_)
            | Input::Woke => {}
        }
        Ok(())
    }

    fn cut(&mut self, cut: Cut) -> Option<Input> {
        let server = &mut self.servers[cut.image.0];
        server.away_until = server.away_until.max(self.now + cut.lasts);
        let input = match server.connection {
            Connection::Lost | Connection::Failed => return None,
            Connection::Connecting => Input::ConnectFailed(cut.image),
            Connection::Ready if cut.is_silent => {
                server.connection = Connection::Silent;
                let is_of_image = |_: &(Duration, u64), happening: &mut Happening| {
                    answered_block(happening).is_some_and(|block| block.image == cut.image)
                };
                let answers = self.schedule.extract_if(.., is_of_image);
                let blocks = answers.filter_map(|(_, answer)| answered_block(&answer));
                self.withheld.extend(blocks);
                self.end_traffic(cut.image);
                return None;
            }
            Connection::Ready | Connection::Silent | Connection::Stalled => {
                Input::LineLost(cut.image)
            }
        };
        self.schedule.retain(|_, happening| match happening {
            Happening::Input(
                Input::ConnectFailed(image) | Input::LineReady(image) | Input::LineLost(image),
            ) => *image != cut.image,
            _ => true,
        });
        self.lose_answers(cut.image);
        Some(input)
    }

    fn wake_up(&mut self, image: ImageId, closed: Duration) {
        let of_image = |block: &Block| block.image == image;
        let withheld: Vec<Block> = self.withheld.extract_if(.., of_image).collect();
        for block in withheld {
            if self.random.number(0..=3) == 0 {
                let until_closed = (closed - self.now).as_micros() as u64;
                let arrived = self.now + self.random.microseconds(0..=until_closed);
                self.schedule(arrived, Input::BlockFetched(block));
            }
        }
    }

    fn end_traffic(&mut self, closed: ImageId) {
        self.schedule.retain(|_, happening| {
            !matches!(happening, Happening::Input(Input::LineAlive(image)) if *image == closed)
        });
    }

    fn lose_answers(&mut self, closed: ImageId) {
        self.end_traffic(closed);
        self.withheld.retain(|block| block.image != closed);
        let is_late = |_: &(Duration, u64), happening: &mut Happening| {
            answered_block(happening).is_some_and(|block| block.image == closed)
        };
        let late_answers: Vec<Happening> = self
            .schedule
            .extract_if(.., is_late)
            .map(|(_, answer)| answer)
            .collect();
        for answer in late_answers {
            if self.random.number(0..=3) == 0 {
                let arrived = self.now + self.random.microseconds(0..=LONGEST_LATENESS);
                self.schedule_happening(arrived, answer);
            }
        }
    }

    fn connect(&mut self, image: ImageId) -> Result<(), Problem> {
        let server = &mut self.servers[image.0];
        if server.connection != Connection::Lost {
            return Err(Problem::UnexpectedConnect(image));
        }
        server.connection = Connection::Connecting;
        let finished = self.now + server.delay;
        let is_away = finished < server.away_until;
        if !is_away && self.gone_at_a_reconnect.contains(&image) {
            self.schedule_happening(finished, Happening::Failure(image));
            return Ok(());
        }
        let result = [Input::LineReady(image), Input::ConnectFailed(image)][usize::from(is_away)];
        self.schedule(finished, result);
        Ok(())
    }

    fn crash(&mut self, crash: Crash, program: &mut dyn Program) -> Result<(), Problem> {
        let mut interrupted = Interrupted::default();
        for image in &mut self.images {
            let found = image.disk.crash(crash, &image.original, &mut self.random);
            interrupted.write |= found.write;
            interrupted.sync |= found.sync;
            interrupted.map_update |= found.map_update;
        }
        let map = self.map();
        let unsaved_blocks = self.checker.unsaved_blocks(&map);
        self.checker.restarted(&map)?;
        self.telemetry.restarted();
        self.schedule.retain(|_, happening| {
            matches!(
                happening,
                Happening::Crash(_)
                    | Happening::Cut(_)
                    | Happening::Failure(_)
                    | Happening::DiskFailure(_)
                    | Happening::Stop
                    | Happening::DelayChange(_)
                    | Happening::Input(
                        Input::ReadArrived { .. } | Input::Pause(_) | Input::Resume(_)
                    )
            )
        });
        self.withheld.clear();
        self.line.busy_until = self.now;
        self.disk.busy_until = self.now;
        self.report.restarts.push(Restart {
            at: self.now,
            crash,
            saved_blocks: map.len() as u64,
            unsaved_blocks,
            interrupted,
        });
        self.start(program);
        Ok(())
    }

    fn start(&mut self, program: &mut dyn Program) {
        let sizes: Vec<u64> = self.images.iter().map(Image::size).collect();
        program.start(&sizes, self.map().into_iter().collect());
        self.checker.reads_may_fail = !program.waits_for_lost_lines();
        if let Some(limit) = self.speed_limit {
            self.schedule(self.now, Input::LimitBackground(limit));
        }
        if self.in_background {
            self.schedule(self.now, Input::StartBackground);
        }
        let had_stopped = mem::take(&mut self.is_stopping);
        for position in 0..self.servers.len() {
            let server = &mut self.servers[position];
            let had_failed_disk = mem::take(&mut self.images[position].disk.has_failed);
            let is_healthy = had_failed_disk || had_stopped;
            if server.connection == Connection::Failed && !is_healthy {
                server.connection = Connection::Ready;
                self.schedule_happening(self.now, Happening::Failure(ImageId(position)));
                continue;
            }
            server.connection = Connection::Ready;
            if server.away_until > self.now {
                let cut = Cut {
                    at: self.now,
                    image: ImageId(position),
                    lasts: server.away_until - self.now,
                    is_silent: false,
                };
                self.schedule_happening(cut.at, Happening::Cut(cut));
            }
        }
    }

    fn check_disk(&self, image: ImageId) -> Result<(), Problem> {
        if self.images[image.0].disk.has_failed {
            Err(Problem::FailedDiskUsed(image))
        } else {
            Ok(())
        }
    }

    fn follow(&mut self, step: Step) -> Result<(), Problem> {
        for action in step.actions {
            self.telemetry.action(self.now, &action)?;
            match action {
                Action::Fetch(block) => {
                    self.checker.fetch_requested(block)?;
                    self.deliver(block);
                }
                Action::FetchInBackground { first, count } => {
                    for number in first.number..first.number + count {
                        let block = Block { number, ..first };
                        self.checker.fetch_requested_in_background(block)?;
                        self.deliver(block);
                    }
                }
                Action::Write(block) => {
                    self.check_disk(block.image)?;
                    self.checker.write_started(block)?;
                    let image = &mut self.images[block.image.0];
                    image.disk.start_write(block);
                    let transferred = self.disk.transfer(self.now, image.length_of(block));
                    let written = transferred + self.random.microseconds(0..=200_000);
                    self.schedule(written, Input::BlockWritten(block));
                }
                Action::SyncData(image) => {
                    self.check_disk(image)?;
                    self.images[image.0].disk.start_sync()?;
                    let synced = self.now + self.random.microseconds(0..=3_000_000);
                    self.schedule(synced, Input::DataSynced(image));
                }
                Action::AddToMap { image, blocks } => {
                    self.check_disk(image)?;
                    self.images[image.0].disk.start_adding_to_map(blocks)?;
                    let written = self.now + self.random.microseconds(0..=1_000_000);
                    self.schedule(written, Input::AddedToMap(image));
                }
                Action::Connect(image) => self.connect(image)?,
                Action::Disconnect(image) => {
                    let closed = self.now + self.random.microseconds(0..=LONGEST_LATENESS);
                    self.wake_up(image, closed);
                    self.schedule(closed, Input::LineLost(image));
                }
                Action::CheckSpace => {
                    let is_low = self.low_space.iter().any(|low| low.contains(&self.now));
                    let checked = self.now + SPACE_CHECK_TIME;
                    self.schedule(checked, Input::SpaceChecked { is_low });
                }
                Action::WakeAt(time) => self.schedule(time.max(self.now), Input::Woke),
                Action::Fail(read) => self.checker.read_failed(self.now, read)?,
                Action::Answer(read) => {
                    self.checker.read_answered(self.now, read, &self.images)?;
                }
            }
        }
        let background_state = self.checker.background_state();
        for event in step.events {
            self.checker.event(event)?;
            self.telemetry.event(self.now, event, background_state)?;
            self.report.events.push(event);
        }
        self.checker.step_finished(self.now)?;
        self.telemetry.step_finished(self.now, background_state)
    }

    fn run(mut self, seed: u64, program: &mut dyn Program) -> Result<Report, Failure> {
        match self.play(program) {
            Ok(()) => Ok(self.report),
            Err(problem) => Err(Failure {
                seed,
                at: self.now,
                problem,
            }),
        }
    }

    fn give(&mut self, input: Input, program: &mut dyn Program) -> Result<(), Problem> {
        self.checker.end_pauses(self.now);
        self.apply(input)?;
        self.follow(program.handle(self.now, input))
    }

    fn play(&mut self, program: &mut dyn Program) -> Result<(), Problem> {
        self.start(program);
        for _ in 0..STEP_LIMIT {
            match self.next() {
                Some(Happening::Input(input)) => self.give(input, program)?,
                Some(Happening::Cut(cut)) => {
                    if let Some(input) = self.cut(cut) {
                        self.give(input, program)?;
                    }
                }
                Some(Happening::Failure(image)) => {
                    self.lose_answers(image);
                    self.give(Input::ImageFailed(image), program)?;
                }
                Some(Happening::DiskFailure(image)) => {
                    self.lose_answers(image);
                    self.give(Input::DiskFailed(image), program)?;
                }
                Some(Happening::Stop) => {
                    for position in 0..self.servers.len() {
                        self.lose_answers(ImageId(position));
                    }
                    self.give(Input::Stop, program)?;
                }
                Some(Happening::DelayChange(change)) => {
                    self.servers[change.image.0].delay = change.delay;
                }
                Some(Happening::Crash(crash)) => self.crash(crash, program)?,
                None => {
                    self.telemetry.run_finished()?;
                    return self.checker.finished(&self.map(), self.in_background);
                }
            }
        }
        Err(Problem::NeverEnds)
    }
}

pub fn run(seed: u64) -> Result<Report, Failure> {
    run_with(seed, &mut Core::new(&[]))
}

pub fn run_with(seed: u64, program: &mut dyn Program) -> Result<Report, Failure> {
    let mut random = Random::new(seed);
    let conditions = Conditions::random(&mut random);
    World::new(&conditions, random).run(seed, program)
}

pub fn run_in(
    conditions: &Conditions,
    seed: u64,
    program: &mut dyn Program,
) -> Result<Report, Failure> {
    World::new(conditions, Random::new(seed)).run(seed, program)
}
