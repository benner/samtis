use core::ops::Range;

use crate::block_set::BlockSet;
use crate::lost_line::{LostLine, Trust};
use crate::rejections::Rejections;
use crate::saver::Saver;
use crate::silence::Silence;
use crate::{BLOCK_SIZE, Block, ImageId};

pub(crate) struct Image {
    id: ImageId,
    size: u64,
    pub(crate) here: BlockSet,
    pub(crate) unreadable: BlockSet,
    has_retried_unreadable: bool,
    pub(crate) rejections: Rejections,
    pub(crate) saver: Saver,
    pub(crate) next_in_background: u64,
    pub(crate) lost_line: Option<LostLine>,
    pub(crate) has_failed: bool,
    pub(crate) is_paused: bool,
    pub(crate) disk_has_failed: bool,
    pub(crate) trust: Trust,
    pub(crate) silence: Silence,
}

impl Image {
    pub(crate) fn new(id: ImageId, size: u64) -> Self {
        Self {
            id,
            size,
            here: BlockSet::new(size.div_ceil(BLOCK_SIZE)),
            unreadable: BlockSet::new(size.div_ceil(BLOCK_SIZE)),
            has_retried_unreadable: false,
            rejections: Rejections::default(),
            saver: Saver::new(id),
            next_in_background: 0,
            lost_line: None,
            has_failed: false,
            is_paused: false,
            disk_has_failed: false,
            trust: Trust::default(),
            silence: Silence::default(),
        }
    }

    pub(crate) fn has_line(&self) -> bool {
        self.lost_line.is_none() && !self.has_failed
    }

    pub(crate) fn is_in_background(&self) -> bool {
        self.has_line() && !self.is_paused
    }

    pub(crate) fn block_count(&self) -> u64 {
        self.size.div_ceil(BLOCK_SIZE)
    }

    pub(crate) fn is_open(&self, block: Block) -> bool {
        !self.here.contains(block)
            && !self.unreadable.contains(block)
            && !self.rejections.is_paused(block.number)
    }

    pub(crate) fn return_to_background(&mut self, number: u64) {
        self.next_in_background = self.next_in_background.min(number);
    }

    pub(crate) fn find_background_work(&mut self, is_pending: impl Fn(&Block) -> bool) -> bool {
        while self.next_in_background < self.block_count() {
            let block = Block {
                image: self.id,
                number: self.next_in_background,
            };
            if self.is_open(block) && !is_pending(&block) {
                return true;
            }
            self.next_in_background += 1;
        }
        false
    }

    pub(crate) fn retry_unreadable(&mut self) -> Option<u64> {
        let blocks = self.unreadable.count();
        let is_wanted = blocks > 0 && !self.has_retried_unreadable && self.rejections.is_empty();
        if !is_wanted || self.find_background_work(|_| false) {
            return None;
        }
        self.has_retried_unreadable = true;
        self.unreadable.clear();
        self.next_in_background = 0;
        Some(blocks)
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
