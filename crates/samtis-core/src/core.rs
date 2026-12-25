use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;
use core::ops::Range;
use core::time::Duration;

use crate::background::Background;
use crate::block_set::BlockSet;
use crate::saver::Saver;
use crate::{Action, BLOCK_SIZE, Block, EventKind, Input, ReadId, Step, Waited};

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
    image_size: u64,
    here: BlockSet,
    pending_blocks: BTreeMap<Block, PendingBlock>,
    pending_reads: BTreeMap<ReadId, PendingRead>,
    saver: Saver,
    background: Option<Background>,
}

impl Core {
    pub fn new(image_size: u64) -> Self {
        Self::resume(image_size, [])
    }

    pub fn resume(image_size: u64, saved: impl IntoIterator<Item = Block>) -> Self {
        let mut here = BlockSet::new(image_size.div_ceil(BLOCK_SIZE));
        for block in saved {
            here.insert(block);
        }
        Self {
            image_size,
            here,
            pending_blocks: BTreeMap::new(),
            pending_reads: BTreeMap::new(),
            saver: Saver::default(),
            background: None,
        }
    }

    pub fn handle(&mut self, now: Duration, input: Input) -> Step {
        let mut step = Step::default();
        match input {
            Input::ReadArrived {
                read,
                offset,
                length,
            } => self.read_arrived(now, read, offset, length, &mut step),
            Input::BackgroundStarted => {
                self.background.get_or_insert_default();
            }
            Input::BlockFetched(block) => self.block_fetched(now, block, &mut step),
            Input::BlockWritten(block) => self.block_written(now, block, &mut step),
            Input::DataSynced => self.saver.data_synced(now, &mut step),
            Input::AddedToMap => self.saver.added_to_map(now, &mut step),
            Input::Woke => self.saver.start_if_due(now, &mut step),
        }
        self.fetch_in_background(now, &mut step);
        step
    }

    fn read_arrived(
        &mut self,
        now: Duration,
        read: ReadId,
        offset: u64,
        length: u64,
        step: &mut Step,
    ) {
        step.report(
            now,
            EventKind::ReadArrived {
                read,
                offset,
                length,
            },
        );
        let mut pending_read = PendingRead {
            fetching: 0,
            writing: 0,
            counted_until: now,
            waited: Waited::default(),
        };
        for block in self.blocks_of(offset, length).map(Block) {
            if self.here.contains(block) {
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
        let block_count = self.image_size.div_ceil(BLOCK_SIZE);
        if self.pending_reads.values().any(|read| read.fetching > 0) {
            background.hold(now, block_count, step);
            return;
        }
        background.release(now, step);
        while let Some(piece) = background.next_piece(now, block_count, |block| {
            !self.here.contains(Block(block)) && !self.pending_blocks.contains_key(&Block(block))
        }) {
            let first = Block(piece.start);
            let count = piece.end - piece.start;
            for block in piece {
                self.pending_blocks.insert(
                    Block(block),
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
            let length = BLOCK_SIZE.min(self.image_size - block.0 * BLOCK_SIZE);
            background.measure(now, length, step);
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
        self.here.insert(block);
        step.report(now, EventKind::BlockWritten(block));
        for read in pending_block.readers {
            let pending_read = waiting(&mut self.pending_reads, read);
            pending_read.count_time(now);
            pending_read.writing -= 1;
            self.answer_if_ready(now, read, step);
        }
        self.saver.block_written(now, block, step);
    }

    fn answer_if_ready(&mut self, now: Duration, read: ReadId, step: &mut Step) {
        let pending_read = waiting(&mut self.pending_reads, read);
        if pending_read.fetching + pending_read.writing > 0 {
            return;
        }
        let waited = pending_read.waited;
        self.pending_reads.remove(&read);
        step.actions.push(Action::Answer(read));
        step.report(now, EventKind::ReadAnswered { read, waited });
    }

    fn blocks_of(&self, offset: u64, length: u64) -> Range<u64> {
        let end = offset.saturating_add(length).min(self.image_size);
        if offset < end {
            offset / BLOCK_SIZE..end.div_ceil(BLOCK_SIZE)
        } else {
            0..0
        }
    }
}

fn waiting(reads: &mut BTreeMap<ReadId, PendingRead>, read: ReadId) -> &mut PendingRead {
    reads.get_mut(&read).expect("the read is waiting")
}
