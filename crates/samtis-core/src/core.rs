use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;
use core::ops::Range;
use core::time::Duration;

use crate::block_set::BlockSet;
use crate::{Action, BLOCK_SIZE, Block, Event, EventKind, Input, ReadId, Step, Waited};

#[derive(Debug, Eq, PartialEq)]
enum Stage {
    Fetching,
    Writing,
}

struct PendingBlock {
    stage: Stage,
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
}

impl Core {
    pub fn new(image_size: u64) -> Self {
        Self {
            image_size,
            here: BlockSet::new(image_size.div_ceil(BLOCK_SIZE)),
            pending_blocks: BTreeMap::new(),
            pending_reads: BTreeMap::new(),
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
            Input::BlockFetched(block) => self.block_fetched(now, block, &mut step),
            Input::BlockWritten(block) => self.block_written(now, block, &mut step),
        }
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
        report(
            step,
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
                report(step, now, EventKind::FetchShared { block, read });
            } else {
                self.pending_blocks.insert(
                    block,
                    PendingBlock {
                        stage: Stage::Fetching,
                        readers: vec![read],
                    },
                );
                pending_read.fetching += 1;
                step.actions.push(Action::Fetch(block));
                report(step, now, EventKind::FetchRequested { block, read });
            }
        }
        let previous = self.pending_reads.insert(read, pending_read);
        assert!(previous.is_none(), "{read:?} is already waiting");
        self.answer_if_ready(now, read, step);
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
        report(step, now, EventKind::BlockFetched(block));
    }

    fn block_written(&mut self, now: Duration, block: Block, step: &mut Step) {
        let pending_block = self
            .pending_blocks
            .remove(&block)
            .expect("a written block was fetched");
        assert_eq!(pending_block.stage, Stage::Writing, "{block:?}");
        self.here.insert(block);
        report(step, now, EventKind::BlockWritten(block));
        for read in pending_block.readers {
            let pending_read = waiting(&mut self.pending_reads, read);
            pending_read.count_time(now);
            pending_read.writing -= 1;
            self.answer_if_ready(now, read, step);
        }
    }

    fn answer_if_ready(&mut self, now: Duration, read: ReadId, step: &mut Step) {
        let pending_read = waiting(&mut self.pending_reads, read);
        if pending_read.fetching + pending_read.writing > 0 {
            return;
        }
        let waited = pending_read.waited;
        self.pending_reads.remove(&read);
        step.actions.push(Action::Answer(read));
        report(step, now, EventKind::ReadAnswered { read, waited });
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

fn report(step: &mut Step, now: Duration, kind: EventKind) {
    step.events.push(Event { at: now, kind });
}
