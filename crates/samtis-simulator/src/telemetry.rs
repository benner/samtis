use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use samtis_core::{
    ANSWER_TIME_LIMIT, Action, BLOCK_ATTEMPTS, BLOCK_SIZE, Block, Event, EventKind, ImageId, Input,
    LONGEST_CONNECT_PAUSE, ROUND_TRIP_INTERVAL, SILENCE_LIMIT,
};

use crate::checker::Problem;

struct Save {
    started: Duration,
    synced: Duration,
    reported_blocks: Option<u64>,
    added_blocks: Option<u64>,
}

struct LostLine {
    since: Duration,
    attempts: u32,
    attempts_before: u32,
    connect_at: Duration,
}

impl LostLine {
    fn pause(&self) -> Duration {
        let seconds = 2_u64.saturating_pow(self.attempts_before + self.attempts);
        Duration::from_secs(seconds).min(LONGEST_CONNECT_PAUSE)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct BackgroundState {
    pub(crate) read_waits: bool,
    pub(crate) may_go_on: bool,
}

impl BackgroundState {
    fn must_wait(self) -> bool {
        self.read_waits && self.may_go_on
    }
}

#[derive(Default)]
pub(crate) struct Telemetry {
    fastest: u64,
    expected: Vec<EventKind>,
    lost_lines: BTreeMap<ImageId, LostLine>,
    failed_images: BTreeSet<ImageId>,
    failed_disks: BTreeSet<ImageId>,
    is_stopping: bool,
    silent_since: BTreeMap<ImageId, Duration>,
    newest_answered: BTreeMap<ImageId, Duration>,
    attempts_without_a_block: BTreeMap<ImageId, (Duration, u32)>,
    requested: BTreeMap<Block, Duration>,
    suspect: Option<Block>,
    not_written: BTreeSet<Block>,
    in_background: BTreeSet<Block>,
    blocks_not_written: u64,
    round_trip: Duration,
    shortest_round_trip: Option<Duration>,
    round_trip_since: Duration,
    round_trip_is_old: bool,
    background_started: bool,
    held_since: Option<Duration>,
    saves: BTreeMap<ImageId, Save>,
}

impl Telemetry {
    pub(crate) fn new(bytes_per_second: u64) -> Self {
        Self {
            fastest: (bytes_per_second + 2 * BLOCK_SIZE) * 101 / 100,
            ..Self::default()
        }
    }

    pub(crate) fn restarted(&mut self) {
        *self = Self {
            fastest: self.fastest,
            ..Self::default()
        };
    }

    pub(crate) fn input(&mut self, now: Duration, input: Input) {
        let expected = match input {
            Input::ReadArrived {
                image,
                read,
                offset,
                length,
            } => Some(EventKind::ReadArrived {
                image,
                read,
                offset,
                length,
            }),
            Input::BlockFetched(block) | Input::BlockRejected(block)
                if !self.has_line(block.image) =>
            {
                Some(EventKind::LateBlockIgnored(block))
            }
            Input::BlockFetched(block) => {
                self.answered(now, block);
                self.attempts_without_a_block.remove(&block.image);
                self.answer_arrived(now, block.image);
                Some(EventKind::BlockFetched(block))
            }
            Input::BlockRejected(block) => {
                self.answered(now, block);
                self.not_written.remove(&block);
                self.background_block_gone(block);
                self.answer_arrived(now, block.image);
                None
            }
            Input::BlockWritten(Block { image, .. })
            | Input::DataSynced(image)
            | Input::AddedToMap(image)
            | Input::DiskFailed(image)
                if self.failed_disks.contains(&image) =>
            {
                Some(EventKind::LateDiskMessageIgnored(image))
            }
            Input::DiskFailed(image) => {
                self.lost_lines.remove(&image);
                self.failed_images.insert(image);
                self.failed_disks.insert(image);
                self.saves.remove(&image);
                self.drop_blocks_on_the_way(image);
                let is_of_image = |block: &Block| block.image == image;
                let being_written: Vec<Block> =
                    self.not_written.extract_if(.., is_of_image).collect();
                for block in being_written {
                    self.background_block_gone(block);
                }
                None
            }
            Input::BlockWritten(block) => {
                self.not_written.remove(&block);
                self.background_block_gone(block);
                Some(EventKind::BlockWritten(block))
            }
            Input::DataSynced(image) => {
                self.saves.entry(image).and_modify(|save| save.synced = now);
                None
            }
            Input::AddedToMap(image) => {
                self.saves
                    .remove(&image)
                    .map(|save| EventKind::SaveFinished {
                        image,
                        blocks: save.added_blocks.unwrap_or_default(),
                        sync: save.synced - save.started,
                        map: now - save.synced,
                    })
            }
            Input::LineAlive(image) => {
                self.answer_arrived(now, image);
                None
            }
            Input::LineLost(image)
            | Input::LineReady(image)
            | Input::ConnectFailed(image)
            | Input::ImageFailed(image)
                if self.has_failed(image) =>
            {
                Some(EventKind::LateLineMessageIgnored(image))
            }
            Input::LineLost(image) => Some(self.line_lost(now, image)),
            Input::ImageFailed(image) => {
                self.lost_lines.remove(&image);
                self.failed_images.insert(image);
                let blocks = self.drop_blocks_on_the_way(image);
                Some(EventKind::ImageFailed { image, blocks })
            }
            Input::ConnectFailed(image) => self.lost_lines.get_mut(&image).map(|lost_line| {
                let pause = lost_line.pause();
                lost_line.connect_at = now + pause;
                EventKind::ConnectFailed { image, pause }
            }),
            Input::LineReady(image) => {
                if self.not_written.iter().all(|block| block.image == image) {
                    self.shortest_round_trip = None;
                }
                let restored = self.lost_lines.remove(&image);
                restored.map(|lost_line| {
                    let attempts = lost_line.attempts_before + lost_line.attempts;
                    self.attempts_without_a_block.insert(image, (now, attempts));
                    EventKind::LineRestored {
                        image,
                        lost_for: now - lost_line.since,
                        attempts: lost_line.attempts,
                    }
                })
            }
            Input::StartBackground => {
                self.background_started = true;
                None
            }
            Input::Stop => {
                self.is_stopping = true;
                self.lost_lines.clear();
                let images: BTreeSet<ImageId> =
                    self.requested.keys().map(|block| block.image).collect();
                for image in images {
                    self.drop_blocks_on_the_way(image);
                }
                Some(EventKind::Stopping)
            }
            Input::LimitBackground(_)
            | Input::Pause(_)
            | Input::Resume(_)
            | Input::SpaceChecked { .. }
            | Input::Woke => None,
        };
        self.expected = expected.into_iter().collect();
    }

    pub(crate) fn disk_failed(&mut self, image: ImageId, blocks: u64) {
        self.expected.push(EventKind::DiskFailed { image, blocks });
    }

    pub(crate) fn take_suspect(&mut self) -> Option<Block> {
        self.suspect.take()
    }

    pub(crate) fn block_suspected(&mut self, block: Block, attempt: u32) {
        self.expected
            .push(EventKind::BlockSuspected { block, attempt });
        self.expect_unreadable(block, attempt);
    }

    pub(crate) fn block_rejected(&mut self, block: Block, attempt: u32) {
        self.expected
            .push(EventKind::BlockRejected { block, attempt });
        self.expect_unreadable(block, attempt);
    }

    fn expect_unreadable(&mut self, block: Block, attempt: u32) {
        if attempt == BLOCK_ATTEMPTS {
            self.expected.push(EventKind::BlockUnreadable(block));
        }
    }

    fn answered(&mut self, now: Duration, block: Block) {
        let requested = self.requested.remove(&block).unwrap_or(now);
        self.round_trip = now - requested;
        let newest = self.newest_answered.entry(block.image).or_default();
        *newest = requested.max(*newest);
    }

    fn lost_answer(&self, now: Duration, image: ImageId, limit: Duration) -> Option<EventKind> {
        let (block, requested) = self.oldest_on_the_way(image)?;
        let is_overtaken = requested < self.newest_answered.get(&image).copied()?;
        let waited = now - requested;
        let is_lost = is_overtaken && waited >= limit;
        is_lost.then_some(EventKind::AnswerLost { block, waited })
    }

    fn oldest_on_the_way(&self, image: ImageId) -> Option<(Block, Duration)> {
        let on_the_way = self.requested.iter();
        on_the_way
            .filter(|(block, _)| block.image == image)
            .map(|(&block, &requested)| (block, requested))
            .min_by_key(|&(block, requested)| (requested, block))
    }

    fn answer_arrived(&mut self, now: Duration, image: ImageId) {
        if self.is_on_the_way(image) {
            self.silent_since.insert(image, now);
        } else {
            self.silent_since.remove(&image);
        }
    }

    fn line_lost(&mut self, now: Duration, image: ImageId) -> EventKind {
        let attempts_before = match self.attempts_without_a_block.remove(&image) {
            Some((ready, attempts)) if now - ready < LONGEST_CONNECT_PAUSE => attempts,
            _ => 0,
        };
        let mut lost_line = LostLine {
            since: now,
            attempts: 0,
            attempts_before,
            connect_at: now,
        };
        lost_line.connect_at += lost_line.pause();
        self.lost_lines.insert(image, lost_line);
        let has_answer = self.newest_answered.contains_key(&image);
        let oldest = self.oldest_on_the_way(image).filter(|_| !has_answer);
        self.suspect = oldest.map(|(block, _)| block);
        let blocks = self.drop_blocks_on_the_way(image);
        EventKind::LineLost { image, blocks }
    }

    fn has_failed(&self, image: ImageId) -> bool {
        self.is_stopping || self.failed_images.contains(&image)
    }

    fn has_line(&self, image: ImageId) -> bool {
        !self.lost_lines.contains_key(&image) && !self.has_failed(image)
    }

    fn drop_blocks_on_the_way(&mut self, image: ImageId) -> u64 {
        self.silent_since.remove(&image);
        self.newest_answered.remove(&image);
        let is_lost = |block: &Block, _: &mut Duration| block.image == image;
        let mut blocks = 0;
        let lost: Vec<Block> = self
            .requested
            .extract_if(.., is_lost)
            .map(|(block, _)| block)
            .collect();
        for block in lost {
            blocks += 1;
            self.not_written.remove(&block);
            self.background_block_gone(block);
        }
        blocks
    }

    fn background_block_gone(&mut self, block: Block) {
        let gone = u64::from(self.in_background.remove(&block));
        self.blocks_not_written = self.blocks_not_written.saturating_sub(gone);
    }

    fn check_age_of_round_trip(&mut self, now: Duration) {
        let is_due = now - self.round_trip_since >= ROUND_TRIP_INTERVAL;
        if self.blocks_not_written == 0 && is_due && !self.round_trip_is_old {
            self.round_trip_is_old = true;
            self.round_trip_since = now;
        }
    }

    fn is_on_the_way(&self, image: ImageId) -> bool {
        self.requested.keys().any(|block| block.image == image)
    }

    fn requested(&mut self, now: Duration, block: Block) {
        if !self.is_on_the_way(block.image) {
            self.silent_since.insert(block.image, now);
        }
        self.requested.insert(block, now);
        self.not_written.insert(block);
    }

    pub(crate) fn action(&mut self, now: Duration, action: &Action) -> Result<(), Problem> {
        match action {
            Action::Fetch(block) => {
                self.requested(now, *block);
            }
            Action::FetchInBackground { first, count } => {
                for number in first.number..first.number + count {
                    let block = Block { number, ..*first };
                    self.requested(now, block);
                    self.in_background.insert(block);
                }
            }
            Action::SyncData(image) => {
                let save = Save {
                    started: now,
                    synced: now,
                    reported_blocks: None,
                    added_blocks: None,
                };
                self.saves.insert(*image, save);
            }
            Action::AddToMap { image, blocks } => {
                if let Some(save) = self.saves.get_mut(image) {
                    save.added_blocks = Some(blocks.len() as u64);
                }
            }
            Action::Connect(image) => {
                if let Some(lost_line) = self.lost_lines.get_mut(image)
                    && lost_line.connect_at == now
                {
                    lost_line.attempts += 1;
                    self.expected.push(EventKind::ConnectStarted {
                        image: *image,
                        attempt: lost_line.attempts,
                    });
                }
            }
            Action::Disconnect(image) => {
                let since = self.silent_since.remove(image).unwrap_or(now);
                let silent_for = now - since;
                let is_silent = silent_for >= SILENCE_LIMIT;
                let silent = is_silent.then_some(EventKind::LineSilent {
                    image: *image,
                    silent_for,
                });
                let problem = silent.or_else(|| self.lost_answer(now, *image, ANSWER_TIME_LIMIT));
                let problem = problem.ok_or(Problem::DisconnectedTooEarly(*image))?;
                self.expected.push(problem);
            }
            Action::Write(_)
            | Action::Answer(_)
            | Action::Fail(_)
            | Action::CheckSpace
            | Action::WakeAt(_) => {}
        }
        Ok(())
    }

    pub(crate) fn event(
        &mut self,
        now: Duration,
        event: Event,
        background_state: BackgroundState,
    ) -> Result<(), Problem> {
        let is_true = match event.kind {
            EventKind::ReadArrived { .. }
            | EventKind::BlockFetched(_)
            | EventKind::BlockWritten(_)
            | EventKind::LineLost { .. }
            | EventKind::LateBlockIgnored(_)
            | EventKind::LateLineMessageIgnored(_)
            | EventKind::LateDiskMessageIgnored(_)
            | EventKind::DiskFailed { .. }
            | EventKind::Stopping
            | EventKind::BlockRejected { .. }
            | EventKind::BlockSuspected { .. }
            | EventKind::BlockUnreadable(_)
            | EventKind::ImageFailed { .. }
            | EventKind::LineSilent { .. }
            | EventKind::AnswerLost { .. }
            | EventKind::ConnectStarted { .. }
            | EventKind::ConnectFailed { .. }
            | EventKind::LineRestored { .. }
            | EventKind::SaveFinished { .. } => {
                let found = self.expected.iter().position(|&kind| kind == event.kind);
                found
                    .map(|position| self.expected.remove(position))
                    .is_some()
            }
            EventKind::BackgroundRequested {
                count,
                blocks_not_written,
                ..
            } => {
                self.check_age_of_round_trip(now);
                self.blocks_not_written += count;
                blocks_not_written == self.blocks_not_written
            }
            EventKind::BackgroundHeld => {
                let is_new = self.held_since.replace(now).is_none();
                is_new && background_state.must_wait()
            }
            EventKind::BackgroundReleased { held } => {
                let real = self.held_since.take().map(|since| now - since);
                real == Some(held) && !background_state.must_wait()
            }
            EventKind::RoundTripMeasured { shortest } => {
                let previous = self.shortest_round_trip.replace(shortest);
                if previous.is_none() {
                    self.round_trip_since = now;
                }
                let is_shorter = previous.is_none_or(|previous| shortest < previous);
                let is_allowed = is_shorter || self.round_trip_is_old;
                self.round_trip_is_old &= is_shorter;
                shortest == self.round_trip && is_allowed
            }
            EventKind::SpeedMeasured {
                average_bytes_per_second,
            } => average_bytes_per_second <= self.fastest,
            EventKind::SaveStarted { image, blocks } => {
                self.saves.get_mut(&image).is_some_and(|save| {
                    save.started == now && save.reported_blocks.replace(blocks).is_none()
                })
            }
            EventKind::FetchRequested { .. }
            | EventKind::FetchShared { .. }
            | EventKind::UnreadableRetried { .. }
            | EventKind::ReadFailed { .. }
            | EventKind::Paused(_)
            | EventKind::Resumed(_)
            | EventKind::SpaceIsLow
            | EventKind::SpaceIsFree
            | EventKind::ReadAnswered { .. } => true,
        };
        if is_true && event.at == now {
            Ok(())
        } else {
            Err(Problem::WrongEvent(event.kind))
        }
    }

    pub(crate) fn run_finished(&self) -> Result<(), Problem> {
        match self.silent_since.first_key_value() {
            Some((image, _)) => Err(Problem::SilentTooLong(*image)),
            None => Ok(()),
        }
    }

    pub(crate) fn step_finished(
        &mut self,
        now: Duration,
        background_state: BackgroundState,
    ) -> Result<(), Problem> {
        self.check_age_of_round_trip(now);
        let is_overdue = |since: Duration| now - since > SILENCE_LIMIT;
        if let Some((image, _)) = self
            .silent_since
            .iter()
            .find(|(_, since)| is_overdue(**since))
        {
            return Err(Problem::SilentTooLong(*image));
        }
        for image in self.newest_answered.keys() {
            let limit = ANSWER_TIME_LIMIT + 2 * SILENCE_LIMIT;
            if let Some(EventKind::AnswerLost { block, .. }) = self.lost_answer(now, *image, limit)
            {
                return Err(Problem::AnswerMissedTooLong(block));
            }
        }
        if let Some(expected) = self.expected.first() {
            return Err(Problem::EventMissing(*expected));
        }
        let must_be_held = self.background_started && background_state.must_wait();
        if must_be_held && self.held_since.is_none() {
            return Err(Problem::EventMissing(EventKind::BackgroundHeld));
        }
        for (image, save) in &self.saves {
            let is_true = save.added_blocks.is_none() || save.added_blocks == save.reported_blocks;
            if !is_true {
                return Err(Problem::WrongSaveSize(*image));
            }
        }
        if self.held_since.is_some() && !background_state.must_wait() {
            return Err(Problem::HeldTooLong);
        }
        Ok(())
    }
}
