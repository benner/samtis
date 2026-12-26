use std::collections::BTreeSet;
use std::mem;
use std::ops::Range;

use samtis_core::{BLOCK_SIZE, Block};

use crate::checker::Problem;
use crate::random::Random;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Crash {
    Kill,
    PowerLoss,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Interrupted {
    pub write: bool,
    pub sync: bool,
    pub map_update: bool,
}

pub(crate) struct Disk {
    bytes: Vec<u8>,
    writing: BTreeSet<Block>,
    not_synced: BTreeSet<Block>,
    syncing: Option<BTreeSet<Block>>,
    synced: BTreeSet<Block>,
    adding: Vec<Block>,
    map: BTreeSet<Block>,
    pub(crate) has_failed: bool,
}

impl Disk {
    pub(crate) fn new(image_size: u64) -> Self {
        Self {
            bytes: vec![0; image_size as usize],
            writing: BTreeSet::new(),
            not_synced: BTreeSet::new(),
            syncing: None,
            synced: BTreeSet::new(),
            adding: Vec::new(),
            map: BTreeSet::new(),
            has_failed: false,
        }
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub(crate) fn map(&self) -> &BTreeSet<Block> {
        &self.map
    }

    pub(crate) fn start_write(&mut self, block: Block) {
        self.synced.remove(&block);
        self.writing.insert(block);
    }

    pub(crate) fn finish_write(&mut self, block: Block, original: &[u8]) {
        let range = bytes_of(block, original.len());
        self.bytes[range.clone()].copy_from_slice(&original[range]);
        self.writing.remove(&block);
        self.not_synced.insert(block);
    }

    pub(crate) fn start_sync(&mut self) -> Result<(), Problem> {
        match self.syncing.replace(self.not_synced.clone()) {
            Some(_) => Err(Problem::TwoSyncsAtOnce),
            None => Ok(()),
        }
    }

    pub(crate) fn finish_sync(&mut self) {
        for block in self.syncing.take().into_iter().flatten() {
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

    pub(crate) fn crash(
        &mut self,
        crash: Crash,
        original: &[u8],
        random: &mut Random,
    ) -> Interrupted {
        let interrupted = Interrupted {
            write: !self.writing.is_empty(),
            sync: self.syncing.take().is_some(),
            map_update: !self.adding.is_empty(),
        };
        let mut at_risk = mem::take(&mut self.writing);
        if crash == Crash::PowerLoss {
            at_risk.append(&mut self.not_synced);
        }
        for block in at_risk {
            self.tear(block, original, random);
        }
        for block in mem::take(&mut self.adding) {
            if random.number(0..=1) == 1 {
                self.map.insert(block);
            }
        }
        interrupted
    }

    pub(crate) fn fail(&mut self, original: &[u8], random: &mut Random) {
        self.crash(Crash::PowerLoss, original, random);
        self.has_failed = true;
    }

    fn tear(&mut self, block: Block, original: &[u8], random: &mut Random) {
        let range = bytes_of(block, original.len());
        let length = range.len() as u64;
        let kept = [0, random.number(0..=length), length][random.number(0..=2) as usize];
        let cut = range.start + kept as usize;
        self.bytes[range.start..cut].copy_from_slice(&original[range.start..cut]);
        self.bytes[cut..range.end].fill(0);
    }
}

pub(crate) fn bytes_of(block: Block, image_size: usize) -> Range<usize> {
    let start = (block.number * BLOCK_SIZE) as usize;
    start..image_size.min(start + BLOCK_SIZE as usize)
}

#[cfg(test)]
mod tests {
    use super::*;
    use samtis_core::ImageId;

    const IMAGE: ImageId = ImageId(0);
    const FIRST: Block = Block {
        image: IMAGE,
        number: 0,
    };
    const SECOND: Block = Block {
        image: IMAGE,
        number: 1,
    };
    const IMAGE_SIZE: usize = 2 * BLOCK_SIZE as usize;

    fn write(disk: &mut Disk, block: Block) {
        disk.start_write(block);
        disk.finish_write(block, &[7; IMAGE_SIZE]);
    }

    fn sync(disk: &mut Disk) {
        disk.start_sync().unwrap();
        disk.finish_sync();
    }

    fn after_crash(crash: Crash, prepare: impl Fn(&mut Disk)) -> Vec<Disk> {
        (0..100)
            .map(|seed| {
                let mut disk = Disk::new(IMAGE_SIZE as u64);
                prepare(&mut disk);
                disk.crash(crash, &[7; IMAGE_SIZE], &mut Random::new(seed));
                disk
            })
            .collect()
    }

    fn count_kept_torn_and_lost(disks: &[Disk]) -> [usize; 3] {
        let mut counts = [0; 3];
        for disk in disks {
            let bytes = &disk.bytes()[bytes_of(FIRST, IMAGE_SIZE)];
            match (bytes.contains(&7), bytes.contains(&0)) {
                (true, false) => counts[0] += 1,
                (true, true) => counts[1] += 1,
                (false, _) => counts[2] += 1,
            }
        }
        counts
    }

    #[test]
    fn kill_keeps_a_block_that_is_not_synced() {
        let disks = after_crash(Crash::Kill, |disk| write(disk, FIRST));

        assert_eq!(count_kept_torn_and_lost(&disks), [100, 0, 0]);
    }

    #[test]
    fn power_loss_keeps_a_synced_block() {
        let disks = after_crash(Crash::PowerLoss, |disk| {
            write(disk, FIRST);
            sync(disk);
        });

        assert_eq!(count_kept_torn_and_lost(&disks), [100, 0, 0]);
    }

    #[test]
    fn power_loss_keeps_tears_or_drops_a_block_that_is_not_synced() {
        let written = after_crash(Crash::PowerLoss, |disk| write(disk, FIRST));
        let syncing = after_crash(Crash::PowerLoss, |disk| {
            write(disk, FIRST);
            disk.start_sync().unwrap();
        });

        for disks in [written, syncing] {
            let counts = count_kept_torn_and_lost(&disks);
            assert!(counts.iter().all(|&count| count > 10), "{counts:?}");
        }
    }

    #[test]
    fn both_crashes_keep_tear_or_drop_a_block_that_is_being_written() {
        for crash in [Crash::Kill, Crash::PowerLoss] {
            let disks = after_crash(crash, |disk| disk.start_write(FIRST));

            let counts = count_kept_torn_and_lost(&disks);
            assert!(counts.iter().all(|&count| count > 10), "{counts:?}");
        }
    }

    #[test]
    fn crash_during_a_map_update_adds_any_part_of_it() {
        let disks = after_crash(Crash::Kill, |disk| {
            write(disk, FIRST);
            write(disk, SECOND);
            sync(disk);
            disk.start_adding_to_map(vec![FIRST, SECOND]).unwrap();
        });

        let found: BTreeSet<Vec<Block>> = disks
            .iter()
            .map(|disk| disk.map().iter().copied().collect())
            .collect();
        let all = [vec![], vec![FIRST], vec![FIRST, SECOND], vec![SECOND]];
        assert_eq!(found, BTreeSet::from(all));
    }

    #[test]
    fn sync_that_a_crash_stopped_does_not_count() {
        let mut disk = Disk::new(IMAGE_SIZE as u64);
        write(&mut disk, FIRST);
        disk.start_sync().unwrap();
        disk.crash(Crash::Kill, &[7; IMAGE_SIZE], &mut Random::new(1));
        disk.finish_sync();

        assert_eq!(
            disk.start_adding_to_map(vec![FIRST]),
            Err(Problem::AddedToMapBeforeSync(FIRST))
        );
    }

    #[test]
    fn synced_block_that_is_written_again_needs_a_new_sync() {
        let mut disk = Disk::new(IMAGE_SIZE as u64);
        write(&mut disk, FIRST);
        sync(&mut disk);
        disk.start_write(FIRST);

        assert_eq!(
            disk.start_adding_to_map(vec![FIRST]),
            Err(Problem::AddedToMapBeforeSync(FIRST))
        );
    }
}
