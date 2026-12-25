use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;
use core::time::Duration;

use crate::background::Background;
use crate::image::Image;
use crate::{Action, Block, EventKind, ImageId, Input, ReadId, Step, Waited};

#[derive(Debug, Eq, PartialEq)]
enum Stage {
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
    fetching: u64,
    writing: u64,
    counted_until: Duration,
    waited: Waited,
}

impl PendingRead {
    fn count_time(&mut self, now: Duration) {
        let passed = now - self.counted_until;
        if self.fetching > 0 {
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
        }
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
            Input::Woke => {
                for image in &mut self.images {
                    image.saver.start_if_due(now, &mut step);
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
            fetching: 0,
            writing: 0,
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
                    Stage::Fetching => pending_read.fetching += 1,
                    Stage::Writing => pending_read.writing += 1,
                }
                step.report(now, EventKind::FetchShared { block, read });
            } else {
                self.pending_blocks.insert(
                    block,
                    PendingBlock {
                        stage: Stage::Fetching,
                        in_background: false,
                        requested: now,
                        readers: vec![read],
                    },
                );
                pending_read.fetching += 1;
                step.actions.push(Action::Fetch(block));
                step.report(now, EventKind::FetchRequested { block, read });
            }
        }
        let previous = self.pending_reads.insert(read, pending_read);
        assert!(previous.is_none(), "{read:?} is already waiting");
        self.answer_if_ready(now, read, step);
    }

    fn fetch_in_background(&mut self, now: Duration, step: &mut Step) {
        let Some(background) = &mut self.background else {
            return;
        };
        if self.pending_reads.values().any(|read| read.fetching > 0) {
            let is_pending = |block: &Block| self.pending_blocks.contains_key(block);
            let has_work = |image: &mut Image| image.has_background_work(is_pending);
            if self.images.iter_mut().any(has_work) {
                background.hold(now, step);
            }
            return;
        }
        background.release(now, step);
        for (position, image) in self.images.iter_mut().enumerate() {
            let block_count = image.block_count();
            let numbered = |number| Block {
                image: ImageId(position),
                number,
            };
            while let Some(piece) =
                background.next_piece(now, &mut image.next_in_background, block_count, |number| {
                    let block = numbered(number);
                    !image.here.contains(block) && !self.pending_blocks.contains_key(&block)
                })
            {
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
                step.report(
                    now,
                    EventKind::BackgroundRequested {
                        first,
                        count,
                        blocks_in_flight: background.blocks_in_flight(),
                    },
                );
            }
        }
    }

    fn block_fetched(&mut self, now: Duration, block: Block, step: &mut Step) {
        let pending_block = self
            .pending_blocks
            .get_mut(&block)
            .expect("a fetched block was requested");
        assert_eq!(pending_block.stage, Stage::Fetching, "{block:?}");
        pending_block.stage = Stage::Writing;
        for read in &pending_block.readers {
            let pending_read = waiting(&mut self.pending_reads, *read);
            pending_read.count_time(now);
            pending_read.fetching -= 1;
            pending_read.writing += 1;
        }
        step.actions.push(Action::Write(block));
        step.report(now, EventKind::BlockFetched(block));
        if let Some(background) = &mut self.background {
            background.round_trip_finished(now, pending_block.requested, step);
            background.measure(now, self.images[block.image.0].length_of(block), step);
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
            background.block_written();
        }
        self.images[block.image.0].here.insert(block);
        step.report(now, EventKind::BlockWritten(block));
        for read in pending_block.readers {
            let pending_read = waiting(&mut self.pending_reads, read);
            pending_read.count_time(now);
            pending_read.writing -= 1;
            self.answer_if_ready(now, read, step);
        }
        self.images[block.image.0]
            .saver
            .block_written(now, block, step);
    }

    fn answer_if_ready(&mut self, now: Duration, read: ReadId, step: &mut Step) {
        let pending_read = waiting(&mut self.pending_reads, read);
        if pending_read.fetching + pending_read.writing > 0 {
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
