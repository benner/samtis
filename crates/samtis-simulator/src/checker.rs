use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;
use std::ops::Range;
use std::time::Duration;

use samtis_core::{
    BACKGROUND_QUEUE_TIME, BLOCK_ATTEMPTS, BLOCK_SIZE, Block, Event, EventKind, ImageId,
    READ_TIME_LIMIT, RETRY_PAUSE, ReadId, Waited,
};

use crate::conditions::Conditions;
use crate::image::Image;
use crate::telemetry::BackgroundState;

const SMALLEST_BACKGROUND_LIMIT: u64 = 256 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Problem {
    FetchedTwice(Block),
    FetchedWithoutReader(Block),
    FetchedWithoutLine(Block),
    RetriedTooEarly(Block),
    NotRetried(Block),
    UnexpectedConnect(ImageId),
    DisconnectedTooEarly(ImageId),
    SilentTooLong(ImageId),
    AnswerMissedTooLong(Block),
    NeverConnected(ImageId),
    WrittenWithoutFetch(Block),
    BackgroundDuringRead(Block),
    BackgroundOutOfOrder(Block),
    BackgroundWithoutSpace(Block),
    BackgroundDuringPause(Block),
    BackgroundTooFast(Block),
    TooMuchInBackground(Block),
    FetchNotReported(Block),
    WrongBytes(ReadId),
    UnexpectedAnswer(ReadId),
    WrongImage(ReadId),
    NeverAnswered(ReadId),
    FailedTooEarly(ReadId),
    WaitedTooLong(ReadId),
    AnswerNotReported(ReadId),
    AddedToMapBeforeSync(Block),
    TwoSyncsAtOnce,
    FailedDiskUsed(ImageId),
    NeverFetched(Block),
    NeverSaved(Block),
    NeverEnds,
    WrongEvent(EventKind),
    EventMissing(EventKind),
    WrongSaveSize(ImageId),
    HeldTooLong,
    WrongWait {
        read: ReadId,
        reported: Waited,
        real: Waited,
    },
}

struct Read {
    image: ImageId,
    bytes: Range<u64>,
    arrived: Duration,
    last_progress: Duration,
    given_up: Option<Duration>,
    failed: bool,
    fetched_at: Option<Duration>,
    answered: Option<Waited>,
    reported: bool,
}

impl Read {
    fn blocks(&self) -> impl Iterator<Item = Block> {
        let image = self.image;
        block_numbers(&self.bytes).map(move |number| Block { image, number })
    }

    fn needs(&self, block: Block) -> bool {
        self.image == block.image && block_numbers(&self.bytes).contains(&block.number)
    }
}

struct Progress {
    block_count: u64,
    first_missing: u64,
    is_lost: bool,
    has_failed: bool,
    is_paused: bool,
    expected_pause: Option<bool>,
    lost_since: Duration,
    retried: Option<u64>,
}

#[derive(Default)]
pub(crate) struct Checker {
    pub(crate) reads_may_fail: bool,
    pub(crate) space_is_low: bool,
    reported_low_space: bool,
    images: Vec<Progress>,
    reads: BTreeMap<ReadId, Read>,
    requested: BTreeSet<Block>,
    reported_requests: BTreeSet<Block>,
    fetched: BTreeMap<Block, Duration>,
    bad_answers: BTreeMap<Block, u32>,
    paused_until: BTreeMap<Block, Duration>,
    unreadable: BTreeSet<Block>,
    saved_at_start: BTreeSet<Block>,
    not_written: BTreeSet<Block>,
    written: BTreeSet<Block>,
    shares_expected: BTreeSet<(Block, ReadId)>,
    background_not_written: BTreeSet<Block>,
    background_limit: u64,
    speed_limit: Option<NonZeroU64>,
    last_piece: Option<(Duration, u64)>,
}

impl Checker {
    pub(crate) fn new(conditions: &Conditions) -> Self {
        let window = (BACKGROUND_QUEUE_TIME + conditions.longest_round_trip()).as_micros() as u64;
        let window_bytes = conditions.fastest_measured_speed() * window / 1_000_000;
        let images = conditions.image_sizes.iter().map(|size| Progress {
            block_count: size.div_ceil(BLOCK_SIZE),
            first_missing: 0,
            is_lost: false,
            has_failed: false,
            is_paused: false,
            expected_pause: None,
            lost_since: Duration::ZERO,
            retried: None,
        });
        Self {
            images: images.collect(),
            speed_limit: conditions.speed_limit,
            background_limit: SMALLEST_BACKGROUND_LIMIT.max(window_bytes + 3 * BLOCK_SIZE),
            ..Self::default()
        }
    }

    pub(crate) fn read_arrived(
        &mut self,
        now: Duration,
        image: ImageId,
        read: ReadId,
        bytes: Range<u64>,
    ) {
        let state = Read {
            image,
            bytes,
            arrived: now,
            last_progress: now,
            given_up: None,
            failed: false,
            fetched_at: None,
            answered: None,
            reported: false,
        };
        let is_shared = |block: &Block| {
            let is_here = self.saved_at_start.contains(block) || self.written.contains(block);
            !is_here && (self.requested.contains(block) || self.is_wanted(*block))
        };
        let shares = state.blocks().filter(is_shared);
        self.shares_expected = shares.map(|block| (block, read)).collect();
        let is_new = |block: &Block| !self.is_wanted(*block);
        let new_blocks: Vec<Block> = state.blocks().filter(is_new).collect();
        for block in new_blocks {
            self.bad_answers
                .entry(block)
                .and_modify(|bad_answers| *bad_answers = 0);
        }
        self.reads.insert(read, state);
    }

    pub(crate) fn fetch_requested(&mut self, block: Block) -> Result<(), Problem> {
        if self.images[block.image.0].is_lost {
            return Err(Problem::FetchedWithoutLine(block));
        }
        if self.paused_until.contains_key(&block) {
            return Err(Problem::RetriedTooEarly(block));
        }
        if !self.requested.insert(block) {
            return Err(Problem::FetchedTwice(block));
        }
        if self.is_wanted(block) {
            Ok(())
        } else {
            Err(Problem::FetchedWithoutReader(block))
        }
    }

    pub(crate) fn fetch_requested_in_background(&mut self, block: Block) -> Result<(), Problem> {
        if self.images[block.image.0].is_lost {
            return Err(Problem::FetchedWithoutLine(block));
        }
        if self.a_read_waits_for_the_line() {
            return Err(Problem::BackgroundDuringRead(block));
        }
        if self.space_is_low {
            return Err(Problem::BackgroundWithoutSpace(block));
        }
        if self.images[block.image.0].is_paused {
            return Err(Problem::BackgroundDuringPause(block));
        }
        self.retry_unreadable();
        let first_missing = self.first_missing();
        if !self.requested.insert(block) {
            return Err(Problem::FetchedTwice(block));
        }
        if first_missing != Some(block) {
            return Err(Problem::BackgroundOutOfOrder(block));
        }
        self.background_not_written.insert(block);
        if self.background_not_written.len() as u64 * BLOCK_SIZE > self.background_limit {
            return Err(Problem::TooMuchInBackground(block));
        }
        Ok(())
    }

    pub(crate) fn background_state(&mut self) -> BackgroundState {
        BackgroundState {
            read_waits: self.a_read_waits_for_the_line(),
            may_go_on: !self.space_is_low && self.first_missing().is_some(),
        }
    }

    fn retry_unreadable(&mut self) {
        for position in 0..self.images.len() {
            let is_of_image = |block: &&Block| block.image == ImageId(position);
            let unreadable = self.unreadable.iter().filter(is_of_image).count() as u64;
            let is_pending = |block: &&Block| {
                !self.written.contains(block) && !self.saved_at_start.contains(block)
            };
            let progress = &self.images[position];
            let is_wanted = unreadable > 0
                && progress.retried.is_none()
                && !progress.is_lost
                && !progress.is_paused
                && !self.bad_answers.keys().any(|block| is_of_image(&block))
                && !self
                    .requested
                    .iter()
                    .filter(is_of_image)
                    .any(|block| is_pending(&block));
            let is_missing = |number: u64| {
                let block = Block {
                    image: ImageId(position),
                    number,
                };
                !self.requested.contains(&block) && !self.unreadable.contains(&block)
            };
            if is_wanted && !(0..progress.block_count).any(is_missing) {
                self.unreadable
                    .retain(|block| block.image != ImageId(position));
                self.images[position].retried = Some(unreadable);
                self.images[position].first_missing = 0;
            }
        }
    }

    fn first_missing(&mut self) -> Option<Block> {
        for (position, progress) in self.images.iter_mut().enumerate() {
            let may_go_on = !progress.is_lost && !progress.is_paused;
            while may_go_on && progress.first_missing < progress.block_count {
                let block = Block {
                    image: ImageId(position),
                    number: progress.first_missing,
                };
                let is_skipped = self.requested.contains(&block)
                    || self.unreadable.contains(&block)
                    || self.paused_until.contains_key(&block);
                if !is_skipped {
                    return Some(block);
                }
                progress.first_missing += 1;
            }
        }
        None
    }

    fn a_read_waits_for_the_line(&self) -> bool {
        self.reads
            .values()
            .any(|read| !self.images[read.image.0].is_lost && self.is_missing_blocks(read))
    }

    fn is_missing_blocks(&self, read: &Read) -> bool {
        let is_missing =
            |block| !self.saved_at_start.contains(&block) && !self.fetched.contains_key(&block);
        read.answered.is_none() && read.blocks().any(is_missing)
    }

    fn fails_at(&self, read: &Read) -> Option<Duration> {
        if read.answered.is_none() && read.given_up.is_some() {
            return read.given_up;
        }
        let progress = &self.images[read.image.0];
        if progress.has_failed && self.is_missing_blocks(read) {
            return Some(progress.lost_since.max(read.arrived));
        }
        let may_fail = self.reads_may_fail && progress.is_lost && self.is_missing_blocks(read);
        may_fail.then(|| {
            progress
                .lost_since
                .max(read.last_progress + READ_TIME_LIMIT)
        })
    }

    pub(crate) fn read_failed(&mut self, now: Duration, id: ReadId) -> Result<(), Problem> {
        let read = self.reads.get(&id).ok_or(Problem::UnexpectedAnswer(id))?;
        match self.fails_at(read) {
            Some(fails_at) if now > fails_at => return Err(Problem::WaitedTooLong(id)),
            Some(fails_at) if now == fails_at => {}
            _ => return Err(Problem::FailedTooEarly(id)),
        }
        self.reads.entry(id).and_modify(|read| {
            read.failed = true;
            let fetched_at = read.fetched_at.unwrap_or(now);
            read.answered = Some(Waited {
                line: fetched_at - read.arrived,
                disk: now - fetched_at,
            });
        });
        Ok(())
    }

    pub(crate) fn line_lost(&mut self, now: Duration, image: ImageId) -> Result<(), Problem> {
        let on_the_way = |block: &&Block| {
            block.image == image
                && !self.fetched.contains_key(block)
                && !self.saved_at_start.contains(block)
        };
        let lost: Vec<Block> = self.requested.iter().filter(on_the_way).copied().collect();
        for block in lost {
            if !self.reported_requests.remove(&block) {
                return Err(Problem::FetchNotReported(block));
            }
            self.requested.remove(&block);
            self.background_not_written.remove(&block);
        }
        let progress = &mut self.images[image.0];
        progress.first_missing = 0;
        progress.is_lost = true;
        progress.lost_since = now;
        Ok(())
    }

    pub(crate) fn image_failed(&mut self, now: Duration, image: ImageId) -> Result<(), Problem> {
        self.images[image.0].has_failed = true;
        self.line_lost(now, image)
    }

    pub(crate) fn disk_failed(
        &mut self,
        now: Duration,
        image: ImageId,
        map: &BTreeSet<Block>,
    ) -> Result<u64, Problem> {
        let waits_for_the_disk: Vec<ReadId> = self
            .reads
            .iter()
            .filter(|(_, read)| read.image == image && read.answered.is_none())
            .filter(|(_, read)| !self.is_missing_blocks(read))
            .map(|(id, _)| *id)
            .collect();
        for id in waits_for_the_disk {
            let fetched_at = self.last_fetch(&self.reads[&id]);
            self.reads
                .entry(id)
                .and_modify(|read| read.fetched_at = Some(fetched_at));
        }
        let is_forgotten =
            |block: &Block, _: &mut Duration| block.image == image && !map.contains(block);
        let forgotten = self.fetched.extract_if(.., is_forgotten).count();
        self.written
            .retain(|block| block.image != image || map.contains(block));
        self.image_failed(now, image)?;
        Ok(forgotten as u64)
    }

    pub(crate) fn set_paused(&mut self, image: ImageId, is_paused: bool) {
        let progress = &mut self.images[image.0];
        if progress.is_paused != is_paused {
            progress.is_paused = is_paused;
            progress.expected_pause = Some(is_paused);
        }
    }

    pub(crate) fn line_ready(&mut self, image: ImageId) {
        self.images[image.0].is_lost = false;
    }

    pub(crate) fn end_pauses(&mut self, now: Duration) {
        let is_over = |_: &Block, until: &mut Duration| now >= *until;
        for (block, _) in self.paused_until.extract_if(.., is_over) {
            let first_missing = &mut self.images[block.image.0].first_missing;
            *first_missing = block.number.min(*first_missing);
        }
    }

    pub(crate) fn block_rejected(&mut self, now: Duration, block: Block) -> Result<u32, Problem> {
        if !self.reported_requests.remove(&block) {
            return Err(Problem::FetchNotReported(block));
        }
        self.requested.remove(&block);
        self.background_not_written.remove(&block);
        let first_missing = &mut self.images[block.image.0].first_missing;
        *first_missing = block.number.min(*first_missing);
        Ok(self.count_bad_try(now, block))
    }

    pub(crate) fn block_suspected(&mut self, now: Duration, block: Block) -> Option<u32> {
        (!self.is_wanted(block)).then(|| self.count_bad_try(now, block))
    }

    fn count_bad_try(&mut self, now: Duration, block: Block) -> u32 {
        let bad_answers = self.bad_answers.entry(block).or_default();
        *bad_answers += 1;
        let attempt = *bad_answers;
        if attempt == BLOCK_ATTEMPTS {
            self.bad_answers.remove(&block);
            self.unreadable.insert(block);
            for read in self.reads.values_mut() {
                if read.answered.is_none() && read.needs(block) {
                    read.given_up = Some(now);
                }
            }
        } else if attempt > 1 {
            self.paused_until.insert(block, now + RETRY_PAUSE);
        }
        attempt
    }

    pub(crate) fn block_fetched(&mut self, now: Duration, block: Block) {
        self.bad_answers.remove(&block);
        self.unreadable.remove(&block);
        self.fetched.insert(block, now);
        for read in self.reads.values_mut() {
            if read.answered.is_none() && read.needs(block) {
                read.last_progress = now;
            }
        }
        self.not_written.insert(block);
    }

    pub(crate) fn write_started(&mut self, block: Block) -> Result<(), Problem> {
        if self.not_written.remove(&block) {
            Ok(())
        } else {
            Err(Problem::WrittenWithoutFetch(block))
        }
    }

    pub(crate) fn block_written(&mut self, block: Block) {
        self.background_not_written.remove(&block);
        self.written.insert(block);
    }

    pub(crate) fn read_answered(
        &mut self,
        now: Duration,
        id: ReadId,
        images: &[Image],
    ) -> Result<(), Problem> {
        let read = self
            .reads
            .get(&id)
            .filter(|read| read.answered.is_none())
            .ok_or(Problem::UnexpectedAnswer(id))?;
        let last_fetch = self.last_fetch(read);
        let waited = Waited {
            line: last_fetch - read.arrived,
            disk: now - last_fetch,
        };
        let bytes = read.bytes.start as usize..read.bytes.end as usize;
        let image = &images[read.image.0];
        self.reads
            .entry(id)
            .and_modify(|read| read.answered = Some(waited));
        if image.disk.bytes()[bytes.clone()] == image.original[bytes] {
            Ok(())
        } else {
            Err(Problem::WrongBytes(id))
        }
    }

    fn last_fetch(&self, read: &Read) -> Duration {
        let needed = |(block, _): &(&Block, &Duration)| read.needs(**block);
        let fetches = self.fetched.iter().filter(needed);
        let last = fetches.map(|(_, fetched)| *fetched).max();
        last.unwrap_or_default().max(read.arrived)
    }

    pub(crate) fn event(&mut self, event: Event) -> Result<(), Problem> {
        let wrong = Problem::WrongEvent(event.kind);
        match event.kind {
            EventKind::FetchRequested { block, read } => {
                let is_true = self.read_needs(read, block)
                    && self.requested.contains(&block)
                    && self.reported_requests.insert(block);
                is_true.then_some(()).ok_or(wrong)
            }
            EventKind::FetchShared { block, read } => {
                let is_true = self.shares_expected.remove(&(block, read));
                is_true.then_some(()).ok_or(wrong)
            }
            EventKind::BackgroundRequested { first, count, .. } => {
                let last_piece = self.last_piece.replace((event.at, count * BLOCK_SIZE));
                if let (Some(limit), Some((at, bytes))) = (self.speed_limit, last_piece) {
                    let allowed = (event.at - at).as_micros() * u128::from(limit.get());
                    if allowed < u128::from(bytes) * 1_000_000 {
                        return Err(Problem::BackgroundTooFast(first));
                    }
                }
                let blocks =
                    (first.number..first.number + count).map(|number| Block { number, ..first });
                let is_true = blocks.into_iter().all(|block| {
                    self.requested.contains(&block) && self.reported_requests.insert(block)
                });
                is_true.then_some(()).ok_or(wrong)
            }
            EventKind::ReadAnswered {
                image,
                read,
                waited,
            } => self.answer_reported(image, read, waited, false),
            EventKind::ReadFailed {
                image,
                read,
                waited,
            } => self.answer_reported(image, read, waited, true),
            EventKind::UnreadableRetried { image, blocks } => {
                self.retry_unreadable();
                let is_true = self.images[image.0].retried == Some(blocks);
                is_true.then_some(()).ok_or(wrong)
            }
            EventKind::Paused(image) | EventKind::Resumed(image) => {
                let is_paused = matches!(event.kind, EventKind::Paused(_));
                let reported = self.images[image.0].expected_pause.take();
                (reported == Some(is_paused)).then_some(()).ok_or(wrong)
            }
            EventKind::SpaceIsLow | EventKind::SpaceIsFree => {
                self.reported_low_space = !self.reported_low_space;
                let is_low = matches!(event.kind, EventKind::SpaceIsLow);
                let is_true = [self.reported_low_space, self.space_is_low] == [is_low; 2];
                is_true.then_some(()).ok_or(wrong)
            }
            _ => Ok(()),
        }
    }

    pub(crate) fn step_finished(&self, now: Duration) -> Result<(), Problem> {
        let is_overdue = |read: &Read| self.fails_at(read).is_some_and(|fails_at| now >= fails_at);
        if let Some((&id, _)) = self.reads.iter().find(|(_, read)| is_overdue(read)) {
            return Err(Problem::WaitedTooLong(id));
        }
        let must_be_requested = |block: &&Block| {
            !self.images[block.image.0].is_lost
                && !self.requested.contains(block)
                && !self.paused_until.contains_key(block)
                && self.is_wanted(**block)
        };
        if let Some(block) = self.bad_answers.keys().find(must_be_requested) {
            return Err(Problem::NotRetried(*block));
        }
        let expected = |(position, progress): (usize, &Progress)| {
            let image = ImageId(position);
            let event = [EventKind::Resumed(image), EventKind::Paused(image)];
            Some(event[usize::from(progress.expected_pause?)])
        };
        if let Some(event) = self.images.iter().enumerate().find_map(expected) {
            return Err(Problem::EventMissing(event));
        }
        if self.space_is_low && !self.reported_low_space {
            return Err(Problem::EventMissing(EventKind::SpaceIsLow));
        }
        match self.shares_expected.first() {
            Some(&(block, read)) => {
                let missing = EventKind::FetchShared { block, read };
                Err(Problem::EventMissing(missing))
            }
            None => Ok(()),
        }
    }

    fn is_wanted(&self, block: Block) -> bool {
        self.reads
            .values()
            .any(|read| read.answered.is_none() && read.needs(block))
    }

    fn read_needs(&self, id: ReadId, block: Block) -> bool {
        self.reads.get(&id).is_some_and(|read| read.needs(block))
    }

    fn answer_reported(
        &mut self,
        image: ImageId,
        id: ReadId,
        reported: Waited,
        failed: bool,
    ) -> Result<(), Problem> {
        let unexpected = Problem::UnexpectedAnswer(id);
        let read = self.reads.get_mut(&id).ok_or(unexpected)?;
        let is_true = !read.reported && read.failed == failed;
        let real = read.answered.filter(|_| is_true).ok_or(unexpected)?;
        if read.image != image {
            return Err(Problem::WrongImage(id));
        }
        if reported != real {
            return Err(Problem::WrongWait {
                read: id,
                reported,
                real,
            });
        }
        read.reported = true;
        Ok(())
    }

    pub(crate) fn unsaved_blocks(&self, map: &BTreeSet<Block>) -> u64 {
        let fetched = |block: &&Block| self.fetched.contains_key(block);
        self.requested.difference(map).filter(fetched).count() as u64
    }

    pub(crate) fn restarted(&mut self, map: &BTreeSet<Block>) -> Result<(), Problem> {
        self.space_is_low = false;
        self.reported_low_space = false;
        self.reads.retain(|_, read| read.answered.is_some());
        self.everything_is_reported()?;
        self.fetched.clear();
        self.bad_answers.clear();
        self.paused_until.clear();
        self.unreadable.clear();
        self.saved_at_start.clone_from(map);
        self.not_written.clear();
        self.written.clear();
        self.background_not_written.clear();
        self.last_piece = None;
        for progress in &mut self.images {
            progress.first_missing = 0;
            progress.is_lost = false;
            progress.has_failed = false;
            progress.is_paused = false;
            progress.expected_pause = None;
            progress.retried = None;
        }
        self.requested.clone_from(map);
        self.reported_requests.clone_from(map);
        Ok(())
    }

    pub(crate) fn finished(
        &mut self,
        map: &BTreeSet<Block>,
        in_background: bool,
    ) -> Result<(), Problem> {
        self.everything_is_reported()?;
        if let Some(position) = self
            .images
            .iter()
            .position(|progress| progress.is_lost && !progress.has_failed)
        {
            return Err(Problem::NeverConnected(ImageId(position)));
        }
        if in_background {
            self.retry_unreadable();
            if let Some(block) = self.first_missing() {
                return Err(Problem::NeverFetched(block));
            }
        }
        if let Some(block) = self.requested.difference(map).next() {
            return Err(Problem::NeverSaved(*block));
        }
        Ok(())
    }

    fn everything_is_reported(&self) -> Result<(), Problem> {
        if let Some(block) = self.requested.difference(&self.reported_requests).next() {
            return Err(Problem::FetchNotReported(*block));
        }
        for (id, read) in &self.reads {
            if read.answered.is_none() {
                return Err(Problem::NeverAnswered(*id));
            }
            if !read.reported {
                return Err(Problem::AnswerNotReported(*id));
            }
        }
        Ok(())
    }
}

fn block_numbers(bytes: &Range<u64>) -> Range<u64> {
    if bytes.is_empty() {
        0..0
    } else {
        bytes.start / BLOCK_SIZE..bytes.end.div_ceil(BLOCK_SIZE)
    }
}
