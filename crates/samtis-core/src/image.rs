use core::ops::Range;

use crate::block_set::BlockSet;
use crate::saver::Saver;
use crate::{BLOCK_SIZE, Block, ImageId};

pub(crate) struct Image {
    size: u64,
    pub(crate) here: BlockSet,
    pub(crate) saver: Saver,
    pub(crate) next_in_background: u64,
}

impl Image {
    pub(crate) fn new(id: ImageId, size: u64) -> Self {
        Self {
            size,
            here: BlockSet::new(size.div_ceil(BLOCK_SIZE)),
            saver: Saver::new(id),
            next_in_background: 0,
        }
    }

    pub(crate) fn block_count(&self) -> u64 {
        self.size.div_ceil(BLOCK_SIZE)
    }

    pub(crate) fn has_background_work(&self) -> bool {
        self.next_in_background < self.block_count()
    }

    pub(crate) fn length_of(&self, block: Block) -> u64 {
        BLOCK_SIZE.min(self.size - block.number * BLOCK_SIZE)
    }

    pub(crate) fn blocks_of(&self, offset: u64, length: u64) -> Range<u64> {
        let end = offset.saturating_add(length).min(self.size);
        if offset < end {
            offset / BLOCK_SIZE..end.div_ceil(BLOCK_SIZE)
        } else {
            0..0
        }
    }
}
