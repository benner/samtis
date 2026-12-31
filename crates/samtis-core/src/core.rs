use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec;
use alloc::vec::Vec;
use core::time::Duration;

use crate::background::Background;
use crate::image::Image;
use crate::lost_line::LostLine;
use crate::rejections::Verdict;
use crate::silence::Silence;
use crate::space::Space;
use crate::speed_limit::SpeedLimit;
use crate::{Action, Block, EventKind, ImageId, Input, READ_TIME_LIMIT, ReadId, Step, Waited};

#[derive(Debug, Eq, PartialEq)]
enum Stage {
    WaitingForLine,
    WaitingForRetry,
    Fetching,
    Writing,
}

struct PendingBlock {
    stage: Stage,
    in_background: bool,
    requested: Duration,
    readers: Vec<ReadId>,
}

struct PendingRead {
    image: ImageId,
    not_fetched: u64,
    not_written: u64,
    last_progress: Duration,
    counted_until: Duration,
    waited: Waited,
}

impl PendingRead {
    fn count_time(&mut self, now: Duration) {
        let passed = now - self.counted_until;
        if self.not_fetched > 0 {
            self.waited.line += passed;
        } else {
            self.waited.disk += passed;
        }
        self.counted_until = now;
    }
}

pub struct Core {
    images: Vec<Image>,
    pending_blocks: BTreeMap<Block, PendingBlock>,
    pending_reads: BTreeMap<ReadId, PendingRead>,
    background: Option<Background>,
    space: Space,
    speed_limit: SpeedLimit,
    read_time_limit: Option<Duration>,
    is_stopping: bool,
}

impl Core {
    pub fn new(image_sizes: &[u64]) -> Self {
        Self::resume(image_sizes, [])
    }

    pub fn resume(image_sizes: &[u64], saved: impl IntoIterator<Item = Block>) -> Self {
        let mut images: Vec<Image> = image_sizes
            .iter()
            .enumerate()
            .map(|(position, &size)| Image::new(ImageId(position), size))
            .collect();
        for block in saved {
            images[block.image.0].here.insert(block);
        }
        Self {
            images,
            pending_blocks: BTreeMap::new(),
            pending_reads: BTreeMap::new(),
            background: None,
            space: Space::default(),
            speed_limit: SpeedLimit::default(),
            read_time_limit: Some(READ_TIME_LIMIT),
            is_stopping: false,
        }
    }

    pub fn wait_for_lost_lines(mut self) -> Self {
        self.read_time_limit = None;
        self
    }

    pub fn has_stopped(&self) -> bool {
        self.is_stopping
            && self.pending_blocks.is_empty()
            && self.images.iter().all(|image| image.saver.is_idle())
    }

    pub fn handle(&mut self, now: Duration, input: Input) -> Step {
        let mut step = Step::default();
        match input {
            Input::ReadArrived {
                image,
                read,
                offset,
                length,
            } => self.read_arrived(now, image, read, offset, length, &mut step),
            Input::StartBackground => {
                self.background.get_or_insert_default();
            }
            Input::SpaceChecked { is_low } => {
                if !self.is_stopping {
                    self.space.checked(now, is_low, &mut step);
                }
            }
            Input::LimitBackground(limit) => self.speed_limit.bytes_per_second = Some(limit),
            Input::Pause(image) => self.set_paused(now, image, true, &mut step),
            Input::Resume(image) => self.set_paused(now, image, false, &mut step),
            Input::BlockFetched(block) => self.block_fetched(now, block, &mut step),
            Input::BlockRejected(block) => self.block_rejected(now, block, &mut step),
            Input::BlockWritten(Block { image, .. })
            | Input::DataSynced(image)
            | Input::AddedToMap(image)
            | Input::DiskFailed(image)
                if self.images[image.0].disk_has_failed =>
            {
                step.report(now, EventKind::LateDiskMessageIgnored(image));
            }
            Input::BlockWritten(block) => self.block_written(now, block, &mut step),
            Input::DataSynced(image) => self.images[image.0].saver.data_synced(now, &mut step),
            Input::AddedToMap(image) => self.images[image.0].saver.added_to_map(now, &mut step),
            Input::LineAlive(image) => self.images[image.0].silence.bytes_arrived(now),
            Input::LineLost(image)
            | Input::LineReady(image)
            | Input::ConnectFailed(image)
            | Input::ImageFailed(image)
                if self.images[image.0].has_failed =>
            {
                step.report(now, EventKind::LateLineMessageIgnored(image));
            }
            Input::DiskFailed(image) => self.disk_failed(now, image, &mut step),
            Input::LineLost(image) => self.line_lost(now, image, &mut step),
            Input::ConnectFailed(image) => {
                let lost_line = self.images[image.0].lost_line.as_mut();
                let lost_line = lost_line.expect("the line was lost");
                lost_line.connect_failed(now, &mut step);
            }
            Input::ImageFailed(image) => self.image_failed(now, image, &mut step),
            Input::LineReady(image) => self.line_ready(now, image, &mut step),
            Input::Stop => self.stop(now, &mut step),
            Input::Woke => {
                self.space.check_if_due(now, &mut step);
                self.fail_hopeless_reads(now, &mut step);
                for (position, image) in self.images.iter_mut().enumerate() {
                    image.saver.start_if_due(now, &mut step);
                    image
                        .silence
                        .check_if_due(now, ImageId(position), &mut step);
                    if let Some(lost_line) = &mut image.lost_line {
                        lost_line.connect_if_due(now, &mut step);
                    }
                }
            }
        }
        self.retry_due_blocks(now, &mut step);
        self.fetch_in_background(now, &mut step);
        if matches!(input, Input::StartBackground | Input::DataSynced(_)) {
            self.check_space(&mut step);
        }
        step
    }

    fn set_paused(&mut self, now: Duration, image: ImageId, is_paused: bool, step: &mut Step) {
        let state = &mut self.images[image.0];
        if state.is_paused != is_paused {
            state.is_paused = is_paused;
            let event = [EventKind::Resumed(image), EventKind::Paused(image)];
            step.report(now, event[usize::from(is_paused)]);
        }
    }

    fn check_space(&mut self, step: &mut Step) {
        let is_pending = |block: &Block| self.pending_blocks.contains_key(block);
        let has_work = |image: &mut Image| image.find_background_work(is_pending);
        let is_running = self.background.is_some() && !self.is_stopping;
        if is_running && self.images.iter_mut().any(has_work) {
            self.space.check(step);
        }
    }

    fn read_arrived(
        &mut self,
        now: Duration,
        image: ImageId,
        read: ReadId,
        offset: u64,
        length: u64,
        step: &mut Step,
    ) {
        step.report(
            now,
            EventKind::ReadArrived {
                image,
                read,
                offset,
                length,
            },
        );
        let mut pending_read = PendingRead {
            image,
            not_fetched: 0,
            not_written: 0,
            last_progress: now,
            counted_until: now,
            waited: Waited::default(),
        };
        for number in self.images[image.0].blocks_of(offset, length) {
            let block = Block { image, number };
            if self.images[image.0].here.contains(block) {
                continue;
            }
            let pending_block = self.pending_blocks.get_mut(&block);
            if pending_block
                .as_ref()
                .is_none_or(|pending_block| pending_block.readers.is_empty())
            {
                self.images[image.0].rejections.start_again(number);
            }
            if let Some(pending_block) = pending_block {
                pending_block.readers.push(read);
                match pending_block.stage {
                    Stage::WaitingForLine | Stage::WaitingForRetry | Stage::Fetching => {
                        pending_read.not_fetched += 1;
                    }
                    Stage::Writing => pending_read.not_written += 1,
                }
                step.report(now, EventKind::FetchShared { block, read });
            } else {
                let stage = if !self.images[image.0].has_line() {
                    Stage::WaitingForLine
                } else if self.images[image.0].rejections.is_paused(number) {
                    Stage::WaitingForRetry
                } else {
                    Stage::Fetching
                };
                let is_fetching = stage == Stage::Fetching;
                self.pending_blocks.insert(
                    block,
                    PendingBlock {
                        stage,
                        in_background: false,
                        requested: now,
                        readers: vec![read],
                    },
                );
                pending_read.not_fetched += 1;
                if is_fetching {
                    step.actions.push(Action::Fetch(block));
                    step.report(now, EventKind::FetchRequested { block, read });
                    self.images[image.0]
                        .silence
                        .blocks_requested(now, number..number + 1, step);
                }
            }
        }
        let has_failed = self.images[image.0].has_failed;
        if self.images[image.0].lost_line.is_some() && pending_read.not_fetched > 0 {
            self.wake_at_time_limit(now, step);
        }
        let previous = self.pending_reads.insert(read, pending_read);
        assert!(previous.is_none(), "{read:?} is already waiting");
        self.answer_if_ready(now, read, step);
        if has_failed {
            self.fail_hopeless_reads(now, step);
        }
    }

    fn fetch_in_background(&mut self, now: Duration, step: &mut Step) {
        let Some(background) = &mut self.background else {
            return;
        };
        if self.space.is_low {
            background.release(now, step);
            return;
        }
        let waits_for_line =
            |read: &PendingRead| read.not_fetched > 0 && self.images[read.image.0].has_line();
        if self.pending_reads.values().any(waits_for_line) {
            let is_pending = |block: &Block| self.pending_blocks.contains_key(block);
            let has_work = |image: &mut Image| {
                image.is_in_background() && image.find_background_work(is_pending)
            };
            if self.images.iter_mut().any(has_work) {
                background.hold(now, step);
            } else {
                background.release(now, step);
            }
            return;
        }
        background.release(now, step);
        for (position, image) in self.images.iter_mut().enumerate() {
            if !image.is_in_background() {
                continue;
            }
            let id = ImageId(position);
            let numbers = [0, u64::MAX].map(|number| Block { image: id, number });
            let has_pending = self.pending_blocks.range(numbers[0]..=numbers[1]).next();
            if has_pending.is_none()
                && let Some(blocks) = image.retry_unreadable()
            {
                step.report(now, EventKind::UnreadableRetried { image: id, blocks });
            }
            let block_count = image.block_count();
            let numbered = |number| Block {
                image: ImageId(position),
                number,
            };
            let mut next = image.next_in_background;
            loop {
                let is_missing = |number| {
                    let block = numbered(number);
                    image.is_open(block) && !self.pending_blocks.contains_key(&block)
                };
                let largest = self.speed_limit.largest_piece_blocks(now);
                let piece = background.next_piece(now, &mut next, block_count, largest, is_missing);
                let Some(piece) = piece else {
                    break;
                };
                let first = numbered(piece.start);
                let count = piece.end - piece.start;
                for block in piece.map(numbered) {
                    self.pending_blocks.insert(
                        block,
                        PendingBlock {
                            stage: Stage::Fetching,
                            in_background: true,
                            requested: now,
                            readers: Vec::new(),
                        },
                    );
                }
                step.actions
                    .push(Action::FetchInBackground { first, count });
                self.speed_limit.requested(now, count, step);
                image
                    .silence
                    .blocks_requested(now, first.number..first.number + count, step);
                step.report(
                    now,
                    EventKind::BackgroundRequested {
                        first,
                        count,
                        blocks_not_written: background.blocks_not_written(),
                    },
                );
            }
            image.next_in_background = next;
        }
    }

    fn line_lost(&mut self, now: Duration, image: ImageId, step: &mut Step) {
        let state = &mut self.images[image.0];
        assert!(state.has_line(), "the line is lost already");
        let suspect = state.silence.oldest_without_any_answer();
        let blocks = self.drop_blocks_on_the_way(image);
        step.report(now, EventKind::LineLost { image, blocks });
        let state = &mut self.images[image.0];
        state.lost_line = Some(LostLine::new(now, image, &state.trust, step));
        if let Some(number) = suspect {
            self.suspect(now, Block { image, number }, step);
        }
        self.fail_hopeless_reads(now, step);
        let waiting_since: BTreeSet<Duration> = self
            .pending_reads
            .values()
            .filter(|read| read.image == image && read.not_fetched > 0)
            .map(|read| read.last_progress)
            .collect();
        for since in waiting_since {
            self.wake_at_time_limit(since, step);
        }
    }

    fn suspect(&mut self, now: Duration, block: Block, step: &mut Step) {
        if self.pending_blocks.contains_key(&block) {
            return;
        }
        let image = &mut self.images[block.image.0];
        let (attempt, verdict) = image.rejections.add(now, block.number);
        step.report(now, EventKind::BlockSuspected { block, attempt });
        if let Verdict::GiveUp = verdict {
            image.unreadable.insert(block);
            step.report(now, EventKind::BlockUnreadable(block));
        }
    }

    fn image_failed(&mut self, now: Duration, image: ImageId, step: &mut Step) {
        let state = &mut self.images[image.0];
        state.has_failed = true;
        state.lost_line = None;
        let blocks = self.drop_blocks_on_the_way(image);
        step.report(now, EventKind::ImageFailed { image, blocks });
        self.fail_hopeless_reads(now, step);
    }

    fn disk_failed(&mut self, now: Duration, image: ImageId, step: &mut Step) {
        let state = &mut self.images[image.0];
        state.has_failed = true;
        state.disk_has_failed = true;
        state.lost_line = None;
        state.silence = Silence::default();
        let not_saved = state.saver.give_up();
        let mut blocks = not_saved.len() as u64;
        for block in not_saved {
            state.here.remove(block);
        }
        let mut background_blocks = 0;
        self.pending_blocks.retain(|block, pending_block| {
            if block.image != image {
                return true;
            }
            blocks += u64::from(pending_block.stage == Stage::Writing);
            background_blocks += u64::from(pending_block.in_background);
            false
        });
        if let Some(background) = &mut self.background {
            background.make_room(background_blocks);
        }
        step.report(now, EventKind::DiskFailed { image, blocks });
        let is_of_image = |_: &ReadId, read: &mut PendingRead| read.image == image;
        let failed_reads = self.pending_reads.extract_if(.., is_of_image).collect();
        self.fail_reads(now, failed_reads, step);
    }

    fn stop(&mut self, now: Duration, step: &mut Step) {
        step.report(now, EventKind::Stopping);
        self.is_stopping = true;
        for position in 0..self.images.len() {
            let image = &mut self.images[position];
            image.has_failed = true;
            image.lost_line = None;
            image.saver.save_at_once(now, step);
            self.drop_blocks_on_the_way(ImageId(position));
        }
        self.fail_hopeless_reads(now, step);
    }

    fn drop_blocks_on_the_way(&mut self, image: ImageId) -> u64 {
        let state = &mut self.images[image.0];
        state.silence = Silence::default();
        let (mut blocks, mut background_blocks) = (0, 0);
        self.pending_blocks.retain(|block, pending_block| {
            if block.image != image || pending_block.stage == Stage::Writing {
                return true;
            }
            blocks += u64::from(pending_block.stage == Stage::Fetching);
            background_blocks += u64::from(pending_block.in_background);
            pending_block.in_background = false;
            pending_block.stage = Stage::WaitingForLine;
            let is_wanted = !pending_block.readers.is_empty();
            if !is_wanted {
                state.return_to_background(block.number);
            }
            is_wanted
        });
        if let Some(background) = &mut self.background {
            background.make_room(background_blocks);
        }
        blocks
    }

    fn wake_at_time_limit(&self, since: Duration, step: &mut Step) {
        if let Some(limit) = self.read_time_limit {
            step.actions.push(Action::WakeAt(since + limit));
        }
    }

    fn fail_hopeless_reads(&mut self, now: Duration, step: &mut Step) {
        let is_hopeless = |_: &ReadId, read: &mut PendingRead| {
            let image = &self.images[read.image.0];
            let waited = now - read.last_progress;
            let is_late = self.read_time_limit.is_some_and(|limit| waited >= limit);
            read.not_fetched > 0 && (image.has_failed || !image.has_line() && is_late)
        };
        let failed_reads = self.pending_reads.extract_if(.., is_hopeless).collect();
        self.fail_reads(now, failed_reads, step);
    }

    fn fail_reads(
        &mut self,
        now: Duration,
        failed_reads: BTreeMap<ReadId, PendingRead>,
        step: &mut Step,
    ) {
        if failed_reads.is_empty() {
            return;
        }
        self.pending_blocks.retain(|block, pending_block| {
            pending_block
                .readers
                .retain(|read| !failed_reads.contains_key(read));
            let is_requested = matches!(pending_block.stage, Stage::Fetching | Stage::Writing);
            let is_wanted = is_requested || !pending_block.readers.is_empty();
            if !is_wanted {
                self.images[block.image.0].return_to_background(block.number);
            }
            is_wanted
        });
        for (read, mut pending_read) in failed_reads {
            pending_read.count_time(now);
            let (image, waited) = (pending_read.image, pending_read.waited);
            step.actions.push(Action::Fail(read));
            step.report(
                now,
                EventKind::ReadFailed {
                    image,
                    read,
                    waited,
                },
            );
        }
    }

    fn line_ready(&mut self, now: Duration, image: ImageId, step: &mut Step) {
        let state = &mut self.images[image.0];
        let lost_line = state.lost_line.take().expect("the line was lost");
        state.trust = lost_line.restored(now, step);
        let is_busy_elsewhere = |(block, pending_block): (&Block, &PendingBlock)| {
            block.image != image && matches!(pending_block.stage, Stage::Fetching | Stage::Writing)
        };
        if let Some(background) = &mut self.background
            && !self.pending_blocks.iter().any(is_busy_elsewhere)
        {
            background.forget_measurements(now);
        }
        let mut waiting_blocks: Vec<_> = self
            .pending_blocks
            .iter_mut()
            .filter(|(block, pending_block)| {
                block.image == image && pending_block.stage == Stage::WaitingForLine
            })
            .collect();
        waiting_blocks.sort_by_key(|(block, pending_block)| {
            (pending_block.requested, pending_block.readers[0], **block)
        });
        for (&block, pending_block) in waiting_blocks {
            pending_block.stage = Stage::Fetching;
            pending_block.requested = now;
            let read = pending_block.readers[0];
            step.actions.push(Action::Fetch(block));
            step.report(now, EventKind::FetchRequested { block, read });
            state
                .silence
                .blocks_requested(now, block.number..block.number + 1, step);
        }
    }

    fn block_fetched(&mut self, now: Duration, block: Block, step: &mut Step) {
        if !self.images[block.image.0].has_line() {
            step.report(now, EventKind::LateBlockIgnored(block));
            return;
        }
        let pending_block = self
            .pending_blocks
            .get_mut(&block)
            .expect("a fetched block was requested");
        assert_eq!(pending_block.stage, Stage::Fetching, "{block:?}");
        pending_block.stage = Stage::Writing;
        for read in &pending_block.readers {
            let pending_read = waiting(&mut self.pending_reads, *read);
            pending_read.count_time(now);
            pending_read.last_progress = now;
            pending_read.not_fetched -= 1;
            pending_read.not_written += 1;
        }
        step.actions.push(Action::Write(block));
        step.report(now, EventKind::BlockFetched(block));
        self.images[block.image.0].trust.block_arrived();
        self.images[block.image.0].silence.block_arrived(
            now,
            pending_block.requested,
            block.number,
        );
        self.images[block.image.0].rejections.forget(block.number);
        self.images[block.image.0].unreadable.remove(block);
        if let Some(background) = &mut self.background {
            background.measure(now, self.images[block.image.0].length_of(block), step);
            background.round_trip_finished(now, pending_block.requested, step);
        }
    }

    fn block_rejected(&mut self, now: Duration, block: Block, step: &mut Step) {
        let image = &mut self.images[block.image.0];
        if !image.has_line() {
            step.report(now, EventKind::LateBlockIgnored(block));
            return;
        }
        let mut pending_block = self
            .pending_blocks
            .remove(&block)
            .expect("a rejected block was requested");
        assert_eq!(pending_block.stage, Stage::Fetching, "{block:?}");
        image
            .silence
            .block_arrived(now, pending_block.requested, block.number);
        let (attempt, verdict) = image.rejections.add(now, block.number);
        step.report(now, EventKind::BlockRejected { block, attempt });
        if let Some(background) = &mut self.background {
            background.make_room(u64::from(pending_block.in_background));
            background.ignore_time_until(now);
            background.round_trip_finished(now, pending_block.requested, step);
        }
        if let Verdict::RetryAt(retry_at) = verdict {
            step.actions.push(Action::WakeAt(retry_at));
        }
        if let Verdict::GiveUp = verdict {
            image.unreadable.insert(block);
            step.report(now, EventKind::BlockUnreadable(block));
            let needs_block =
                |read: &ReadId, _: &mut PendingRead| pending_block.readers.contains(read);
            let failed_reads = self.pending_reads.extract_if(.., needs_block).collect();
            self.fail_reads(now, failed_reads, step);
            return;
        }
        if pending_block.readers.is_empty() {
            image.return_to_background(block.number);
            return;
        }
        pending_block.in_background = false;
        pending_block.stage = Stage::WaitingForRetry;
        self.pending_blocks.insert(block, pending_block);
        if let Verdict::RetryNow = verdict {
            self.retry(now, block, step);
        }
    }

    fn retry_due_blocks(&mut self, now: Duration, step: &mut Step) {
        for position in 0..self.images.len() {
            let image = ImageId(position);
            for number in self.images[position].rejections.take_due(now) {
                self.retry(now, Block { image, number }, step);
            }
        }
    }

    fn retry(&mut self, now: Duration, block: Block, step: &mut Step) {
        let image = &mut self.images[block.image.0];
        match self.pending_blocks.get_mut(&block) {
            Some(pending_block) if pending_block.stage == Stage::WaitingForRetry => {
                pending_block.stage = Stage::Fetching;
                pending_block.requested = now;
                let read = pending_block.readers[0];
                step.actions.push(Action::Fetch(block));
                step.report(now, EventKind::FetchRequested { block, read });
                image
                    .silence
                    .blocks_requested(now, block.number..block.number + 1, step);
            }
            _ => image.return_to_background(block.number),
        }
    }

    fn block_written(&mut self, now: Duration, block: Block, step: &mut Step) {
        let pending_block = self
            .pending_blocks
            .remove(&block)
            .expect("a written block was fetched");
        assert_eq!(pending_block.stage, Stage::Writing, "{block:?}");
        if let Some(background) = &mut self.background
            && pending_block.in_background
        {
            background.make_room(1);
        }
        self.images[block.image.0].here.insert(block);
        step.report(now, EventKind::BlockWritten(block));
        for read in pending_block.readers {
            let pending_read = waiting(&mut self.pending_reads, read);
            pending_read.count_time(now);
            pending_read.not_written -= 1;
            self.answer_if_ready(now, read, step);
        }
        self.images[block.image.0]
            .saver
            .block_written(now, block, step);
    }

    fn answer_if_ready(&mut self, now: Duration, read: ReadId, step: &mut Step) {
        let pending_read = waiting(&mut self.pending_reads, read);
        if pending_read.not_fetched + pending_read.not_written > 0 {
            return;
        }
        let (image, waited) = (pending_read.image, pending_read.waited);
        self.pending_reads.remove(&read);
        step.actions.push(Action::Answer(read));
        step.report(
            now,
            EventKind::ReadAnswered {
                image,
                read,
                waited,
            },
        );
    }
}

fn waiting(reads: &mut BTreeMap<ReadId, PendingRead>, read: ReadId) -> &mut PendingRead {
    reads.get_mut(&read).expect("the read is waiting")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::BLOCK_SIZE;

    #[test]
    fn background_goes_on_behind_the_last_request() {
        let mut core = Core::new(&[100 * BLOCK_SIZE]);

        let step = core.handle(Duration::ZERO, Input::StartBackground);

        let counts = step.actions.iter().map(|action| match action {
            Action::FetchInBackground { count, .. } => *count,
            _ => 0,
        });
        let requested: u64 = counts.sum();
        assert!(requested > 0);
        assert_eq!(core.images[0].next_in_background, requested);
    }
}
