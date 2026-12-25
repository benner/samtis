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

const ONLY_IMAGE: ImageId = ImageId(0);

pub struct Core {
    image: Image,
    pending_blocks: BTreeMap<Block, PendingBlock>,
    pending_reads: BTreeMap<ReadId, PendingRead>,
    background: Option<Background>,
}

impl Core {
    pub fn new(image_size: u64) -> Self {
        Self::resume(image_size, [])
    }

    pub fn resume(image_size: u64, saved: impl IntoIterator<Item = Block>) -> Self {
        let mut image = Image::new(ONLY_IMAGE, image_size);
        for block in saved {
            image.here.insert(block);
        }
        Self {
            image,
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
            Input::BackgroundStarted => {
                self.background.get_or_insert_default();
            }
            Input::BlockFetched(block) => self.block_fetched(now, block, &mut step),
            Input::BlockWritten(block) => self.block_written(now, block, &mut step),
            Input::DataSynced(_) => self.image.saver.data_synced(now, &mut step),
            Input::AddedToMap(_) => self.image.saver.added_to_map(now, &mut step),
            Input::Woke => self.image.saver.start_if_due(now, &mut step),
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
        for number in self.image.blocks_of(offset, length) {
            let block = Block { image, number };
            if self.image.here.contains(block) {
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
        let block_count = self.image.block_count();
        if self.pending_reads.values().any(|read| read.fetching > 0) {
            background.hold(now, block_count, step);
            return;
        }
        background.release(now, step);
        while let Some(piece) = background.next_piece(now, block_count, |number| {
            let image = ONLY_IMAGE;
            let block = Block { image, number };
            !self.image.here.contains(block) && !self.pending_blocks.contains_key(&block)
        }) {
            let image = ONLY_IMAGE;
            let first = Block {
                image,
                number: piece.start,
            };
            let count = piece.end - piece.start;
            for number in piece {
                self.pending_blocks.insert(
                    Block { image, number },
                    PendingBlock {
                        stage: Stage::Fetching,
                        in_background: true,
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
                    in_flight: background.in_flight(),
                },
            );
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
            background.measure(now, self.image.length_of(block), step);
            if pending_block.in_background {
                background.block_arrived();
            }
        }
    }

    fn block_written(&mut self, now: Duration, block: Block, step: &mut Step) {
        let pending_block = self
            .pending_blocks
            .remove(&block)
            .expect("a written block was fetched");
        assert_eq!(pending_block.stage, Stage::Writing, "{block:?}");
        self.image.here.insert(block);
        step.report(now, EventKind::BlockWritten(block));
        for read in pending_block.readers {
            let pending_read = waiting(&mut self.pending_reads, read);
            pending_read.count_time(now);
            pending_read.writing -= 1;
            self.answer_if_ready(now, read, step);
        }
        self.image.saver.block_written(now, block, step);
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
