use std::collections::BTreeSet;
use std::mem;
use std::ops::Range;

use samtis_core::{BLOCK_SIZE, Block};

use crate::checker::Problem;

pub(crate) struct Disk {
    bytes: Vec<u8>,
    not_synced: BTreeSet<Block>,
    syncing: BTreeSet<Block>,
    synced: BTreeSet<Block>,
    adding: Vec<Block>,
    map: BTreeSet<Block>,
}

impl Disk {
    pub(crate) fn new(image_size: u64) -> Self {
        Self {
            bytes: vec![0; image_size as usize],
            not_synced: BTreeSet::new(),
            syncing: BTreeSet::new(),
            synced: BTreeSet::new(),
            adding: Vec::new(),
            map: BTreeSet::new(),
        }
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub(crate) fn map(&self) -> &BTreeSet<Block> {
        &self.map
    }

    pub(crate) fn finish_write(&mut self, block: Block, original: &[u8]) {
        let range = bytes_of(block, original.len());
        self.bytes[range.clone()].copy_from_slice(&original[range]);
        self.synced.remove(&block);
        self.not_synced.insert(block);
    }

    pub(crate) fn start_sync(&mut self) {
        self.syncing.clone_from(&self.not_synced);
    }

    pub(crate) fn finish_sync(&mut self) {
        for block in mem::take(&mut self.syncing) {
            self.not_synced.remove(&block);
            self.synced.insert(block);
        }
    }

    pub(crate) fn start_adding_to_map(&mut self, blocks: Vec<Block>) -> Result<(), Problem> {
        if let Some(block) = blocks.iter().find(|block| !self.synced.contains(block)) {
            return Err(Problem::AddedToMapBeforeSync(*block));
        }
        self.adding = blocks;
        Ok(())
    }

    pub(crate) fn finish_adding_to_map(&mut self) {
        self.map.extend(mem::take(&mut self.adding));
    }
}

pub(crate) fn bytes_of(block: Block, image_size: usize) -> Range<usize> {
    let start = (block.0 * BLOCK_SIZE) as usize;
    start..image_size.min(start + BLOCK_SIZE as usize)
}
