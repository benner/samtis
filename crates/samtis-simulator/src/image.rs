use samtis_core::Block;

use crate::disk::{Disk, bytes_of};
use crate::random::Random;

pub(crate) struct Image {
    pub(crate) original: Vec<u8>,
    pub(crate) disk: Disk,
}

impl Image {
    pub(crate) fn new(size: u64, random: &mut Random) -> Self {
        Self {
            original: random.bytes_without_zero(size),
            disk: Disk::new(size),
        }
    }

    pub(crate) fn size(&self) -> u64 {
        self.original.len() as u64
    }

    pub(crate) fn length_of(&self, block: Block) -> u64 {
        bytes_of(block, self.original.len()).len() as u64
    }
}
