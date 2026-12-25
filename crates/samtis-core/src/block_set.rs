use alloc::vec;
use alloc::vec::Vec;

use crate::Block;

const BITS_PER_WORD: u64 = u64::BITS as u64;

pub(crate) struct BlockSet {
    words: Vec<u64>,
}

impl BlockSet {
    pub(crate) fn new(block_count: u64) -> Self {
        Self {
            words: vec![0; word_index(block_count.next_multiple_of(BITS_PER_WORD))],
        }
    }

    pub(crate) fn contains(&self, block: Block) -> bool {
        self.words[word_index(block.0)] & bit(block) != 0
    }

    pub(crate) fn insert(&mut self, block: Block) {
        self.words[word_index(block.0)] |= bit(block);
    }
}

fn word_index(position: u64) -> usize {
    usize::try_from(position / BITS_PER_WORD).expect("block map fits in memory")
}

fn bit(block: Block) -> u64 {
    1 << (block.0 % BITS_PER_WORD)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inserting_a_block_does_not_touch_its_neighbors() {
        let mut blocks = BlockSet::new(130);
        for inserted in [0, 63, 64, 129] {
            blocks.insert(Block(inserted));
        }

        let found: Vec<u64> = (0..130)
            .filter(|&block| blocks.contains(Block(block)))
            .collect();

        assert_eq!(found, [0, 63, 64, 129]);
    }
}
