use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec;
use alloc::vec::Vec;
use core::time::Duration;

use crate::background::Background;
use crate::image::Image;
use crate::lost_line::LostLine;
use crate::silence::Silence;
use crate::{Action, Block, EventKind, ImageId, Input, READ_TIME_LIMIT, ReadId, Step, Waited};

#[derive(Debug, Eq, PartialEq)]
enum Stage {
    WaitingForLine,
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
    read_time_limit: Option<Duration>,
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
            read_time_limit: Some(READ_TIME_LIMIT),
        }
    }

    pub fn wait_for_lost_lines(mut self) -> Self {
        self.read_time_limit = None;
        self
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
            Input::BlockFetched(block) => self.block_fetched(now, block, &mut step),
            Input::BlockWritten(block) => self.block_written(now, block, &mut step),
            Input::DataSynced(image) => self.images[image.0].saver.data_synced(now, &mut step),
            Input::AddedToMap(image) => self.images[image.0].saver.added_to_map(now, &mut step),
            Input::LineLost(image) => self.line_lost(now, image, &mut step),
            Input::ConnectFailed(image) => {
                let lost_line = self.images[image.0].lost_line.as_mut();
                let lost_line = lost_line.expect("the line was lost");
                lost_line.connect_failed(now, &mut step);
            }
            Input::ImageFailed(image) => self.image_failed(now, image, &mut step),
            Input::LineReady(image) => self.line_ready(now, image, &mut step),
            Input::Woke => {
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
        self.fetch_in_background(now, &mut step);
        step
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
            if let Some(pending_block) = self.pending_blocks.get_mut(&block) {
                pending_block.readers.push(read);
                match pending_block.stage {
                    Stage::WaitingForLine | Stage::Fetching => pending_read.not_fetched += 1,
                    Stage::Writing => pending_read.not_written += 1,
                }
                step.report(now, EventKind::FetchShared { block, read });
            } else {
                let has_line = self.images[image.0].has_line();
                self.pending_blocks.insert(
                    block,
                    PendingBlock {
                        stage: if has_line {
                            Stage::Fetching
                        } else {
                            Stage::WaitingForLine
                        },
                        in_background: false,
                        requested: now,
                        readers: vec![read],
                    },
                );
                pending_read.not_fetched += 1;
                if has_line {
                    step.actions.push(Action::Fetch(block));
                    step.report(now, EventKind::FetchRequested { block, read });
                    self.images[image.0].silence.blocks_requested(now, 1, step);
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
        let waits_for_line =
            |read: &PendingRead| read.not_fetched > 0 && self.images[read.image.0].has_line();
        if self.pending_reads.values().any(waits_for_line) {
            let is_pending = |block: &Block| self.pending_blocks.contains_key(block);
            let has_work =
                |image: &mut Image| image.has_line() && image.find_background_work(is_pending);
            if self.images.iter_mut().any(has_work) {
                background.hold(now, step);
            } else {
                background.release(now, step);
            }
            return;
        }
        background.release(now, step);
        for (position, image) in self.images.iter_mut().enumerate() {
            if !image.has_line() {
                continue;
            }
            let block_count = image.block_count();
            let numbered = |number| Block {
                image: ImageId(position),
                number,
            };
            let mut next = image.next_in_background;
            while let Some(piece) = background.next_piece(now, &mut next, block_count, |number| {
                let block = numbered(number);
                image.is_open(block) && !self.pending_blocks.contains_key(&block)
            }) {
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
                image.silence.blocks_requested(now, count, step);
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
        let blocks = self.drop_blocks_on_the_way(image);
        step.report(now, EventKind::LineLost { image, blocks });
        let state = &mut self.images[image.0];
        state.lost_line = Some(LostLine::new(now, image, &state.trust, step));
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

    fn image_failed(&mut self, now: Duration, image: ImageId, step: &mut Step) {
        let state = &mut self.images[image.0];
        assert!(!state.has_failed, "the image failed already");
        state.has_failed = true;
        state.lost_line = None;
        let blocks = self.drop_blocks_on_the_way(image);
        step.report(now, EventKind::ImageFailed { image, blocks });
        self.fail_hopeless_reads(now, step);
    }

    fn drop_blocks_on_the_way(&mut self, image: ImageId) -> u64 {
        let state = &mut self.images[image.0];
        state.silence = Silence::default();
        let (mut blocks, mut background_blocks) = (0, 0);
        self.pending_blocks.retain(|block, pending_block| {
            if block.image != image || pending_block.stage != Stage::Fetching {
                return true;
            }
            blocks += 1;
            background_blocks += u64::from(pending_block.in_background);
            pending_block.in_background = false;
            pending_block.stage = Stage::WaitingForLine;
            let is_wanted = !pending_block.readers.is_empty();
            if !is_wanted {
                state.next_in_background = state.next_in_background.min(block.number);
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
            let is_wanted =
                pending_block.stage != Stage::WaitingForLine || !pending_block.readers.is_empty();
            if !is_wanted {
                let next = &mut self.images[block.image.0].next_in_background;
                *next = (*next).min(block.number);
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
            block.image != image && pending_block.stage != Stage::WaitingForLine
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
            state.silence.blocks_requested(now, 1, step);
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
        self.images[block.image.0].silence.block_arrived(now);
        if let Some(background) = &mut self.background {
            background.measure(now, self.images[block.image.0].length_of(block), step);
            background.round_trip_finished(now, pending_block.requested, step);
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
