use alloc::vec;
use alloc::vec::Vec;

use crate::Block;

const BITS_PER_WORD: u64 = u64::BITS as u64;

pub(crate) struct BlockSet {
    words: Vec<u64>,
    count: u64,
}

impl BlockSet {
    pub(crate) fn new(block_count: u64) -> Self {
        Self {
            words: vec![0; word_index(block_count.next_multiple_of(BITS_PER_WORD))],
            count: 0,
        }
    }

    pub(crate) fn contains(&self, block: Block) -> bool {
        self.words[word_index(block.number)] & bit(block) != 0
    }

    pub(crate) fn insert(&mut self, block: Block) {
        self.count += u64::from(!self.contains(block));
        self.words[word_index(block.number)] |= bit(block);
    }

    pub(crate) fn remove(&mut self, block: Block) {
        self.count -= u64::from(self.contains(block));
        self.words[word_index(block.number)] &= !bit(block);
    }

    pub(crate) fn count(&self) -> u64 {
        self.count
    }

    pub(crate) fn clear(&mut self) {
        self.words.fill(0);
        self.count = 0;
    }
}

fn word_index(position: u64) -> usize {
    usize::try_from(position / BITS_PER_WORD).expect("block map fits in memory")
}

fn bit(block: Block) -> u64 {
    1 << (block.number % BITS_PER_WORD)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ImageId;

    fn numbered(number: u64) -> Block {
        let image = ImageId(0);
        Block { image, number }
    }

    #[test]
    fn every_block_takes_one_bit_of_memory() {
        let words = |block_count| BlockSet::new(block_count).words.len();

        assert_eq!([0, 1, 64, 65, 130].map(words), [0, 1, 1, 2, 3]);
    }

    #[test]
    fn inserting_a_block_does_not_touch_its_neighbors() {
        let mut blocks = BlockSet::new(130);
        for inserted in [0, 63, 64, 129] {
            blocks.insert(numbered(inserted));
        }

        let found: Vec<u64> = (0..130)
            .filter(|&block| blocks.contains(numbered(block)))
            .collect();

        assert_eq!(found, [0, 63, 64, 129]);
    }

    #[test]
    fn removing_a_block_does_not_touch_its_neighbors() {
        let mut blocks = BlockSet::new(130);
        for inserted in 62..66 {
            blocks.insert(numbered(inserted));
        }
        for removed in [63, 64, 64, 129] {
            blocks.remove(numbered(removed));
        }

        let found: Vec<u64> = (0..130)
            .filter(|&block| blocks.contains(numbered(block)))
            .collect();

        assert_eq!(found, [62, 65]);
        assert_eq!(blocks.count(), 2);
    }

    #[test]
    fn blocks_are_counted_once() {
        let mut blocks = BlockSet::new(130);
        for inserted in [5, 5, 129] {
            blocks.insert(numbered(inserted));
        }
        assert_eq!(blocks.count(), 2);

        blocks.clear();

        assert_eq!(blocks.count(), 0);
        assert!(!blocks.contains(numbered(5)));
    }
}
