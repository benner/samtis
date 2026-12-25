use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::time::Duration;

use crate::numbered;
use samtis_core::{BACKGROUND_WINDOW, BLOCK_SIZE, Block, Event, EventKind, ReadId, Waited};

const SMALLEST_BACKGROUND_LIMIT: u64 = 256 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Problem {
    FetchedTwice(Block),
    FetchedWithoutReader(Block),
    BackgroundDuringRead(Block),
    BackgroundOutOfOrder(Block),
    TooMuchInBackground(Block),
    FetchNotReported(Block),
    WrongBytes(ReadId),
    UnexpectedAnswer(ReadId),
    NeverAnswered(ReadId),
    AnswerNotReported(ReadId),
    AddedToMapBeforeSync(Block),
    TwoSyncsAtOnce,
    NeverFetched(Block),
    NeverSaved(Block),
    NeverEnds,
    WrongWait {
        read: ReadId,
        reported: Waited,
        real: Waited,
    },
}

struct Read {
    bytes: Range<u64>,
    arrived: Duration,
    answered: Option<Waited>,
    reported: bool,
}

#[derive(Default)]
pub(crate) struct Checker {
    reads: BTreeMap<ReadId, Read>,
    requested: BTreeSet<Block>,
    reported_requests: BTreeSet<Block>,
    fetched: BTreeMap<Block, Duration>,
    urgent_on_the_way: BTreeSet<Block>,
    background_on_the_way: BTreeSet<Block>,
    background_limit: u64,
    first_missing: u64,
}

impl Checker {
    pub(crate) fn new(bytes_per_second: u64) -> Self {
        let window = bytes_per_second * BACKGROUND_WINDOW.as_millis() as u64 / 1_000;
        Self {
            background_limit: SMALLEST_BACKGROUND_LIMIT.max(window + BLOCK_SIZE),
            ..Self::default()
        }
    }

    pub(crate) fn read_arrived(&mut self, now: Duration, read: ReadId, bytes: Range<u64>) {
        self.reads.insert(
            read,
            Read {
                bytes,
                arrived: now,
                answered: None,
                reported: false,
            },
        );
    }

    pub(crate) fn fetch_requested(&mut self, block: Block) -> Result<(), Problem> {
        if !self.requested.insert(block) {
            return Err(Problem::FetchedTwice(block));
        }
        self.urgent_on_the_way.insert(block);
        let wanted = self
            .reads
            .values()
            .any(|read| read.answered.is_none() && blocks(&read.bytes).contains(&block.number));
        if wanted {
            Ok(())
        } else {
            Err(Problem::FetchedWithoutReader(block))
        }
    }

    pub(crate) fn fetch_requested_in_background(&mut self, block: Block) -> Result<(), Problem> {
        if self.a_read_waits_for_the_line() {
            return Err(Problem::BackgroundDuringRead(block));
        }
        while self.requested.contains(&numbered(self.first_missing)) {
            self.first_missing += 1;
        }
        if !self.requested.insert(block) {
            return Err(Problem::FetchedTwice(block));
        }
        if block.number != self.first_missing {
            return Err(Problem::BackgroundOutOfOrder(block));
        }
        self.background_on_the_way.insert(block);
        if self.background_on_the_way.len() as u64 * BLOCK_SIZE > self.background_limit {
            return Err(Problem::TooMuchInBackground(block));
        }
        Ok(())
    }

    fn a_read_waits_for_the_line(&self) -> bool {
        let on_the_way = |block| {
            self.urgent_on_the_way.contains(&block) || self.background_on_the_way.contains(&block)
        };
        self.reads
            .values()
            .filter(|read| read.answered.is_none())
            .any(|read| blocks(&read.bytes).map(numbered).any(on_the_way))
    }

    pub(crate) fn block_fetched(&mut self, now: Duration, block: Block) {
        self.fetched.insert(block, now);
        self.urgent_on_the_way.remove(&block);
        self.background_on_the_way.remove(&block);
    }

    pub(crate) fn read_answered(
        &mut self,
        now: Duration,
        id: ReadId,
        disk: &[u8],
        original: &[u8],
    ) -> Result<(), Problem> {
        let read = self
            .reads
            .get_mut(&id)
            .filter(|read| read.answered.is_none())
            .ok_or(Problem::UnexpectedAnswer(id))?;
        let last_fetch = self
            .fetched
            .iter()
            .filter(|(block, _)| blocks(&read.bytes).contains(&block.number))
            .map(|(_, fetched)| *fetched)
            .max()
            .unwrap_or_default()
            .max(read.arrived);
        read.answered = Some(Waited {
            line: last_fetch - read.arrived,
            disk: now - last_fetch,
        });
        let bytes = read.bytes.start as usize..read.bytes.end as usize;
        if disk[bytes.clone()] == original[bytes] {
            Ok(())
        } else {
            Err(Problem::WrongBytes(id))
        }
    }

    pub(crate) fn event(&mut self, event: Event) -> Result<(), Problem> {
        match event.kind {
            EventKind::FetchRequested { block, .. } => {
                self.reported_requests.insert(block);
                Ok(())
            }
            EventKind::BackgroundRequested { first, count, .. } => {
                let blocks = (first.number..first.number + count).map(numbered);
                self.reported_requests.extend(blocks);
                Ok(())
            }
            EventKind::ReadAnswered { read, waited, .. } => self.answer_reported(read, waited),
            _ => Ok(()),
        }
    }

    fn answer_reported(&mut self, id: ReadId, reported: Waited) -> Result<(), Problem> {
        let unexpected = Problem::UnexpectedAnswer(id);
        let read = self.reads.get_mut(&id).ok_or(unexpected)?;
        let real = read.answered.ok_or(unexpected)?;
        if reported != real {
            return Err(Problem::WrongWait {
                read: id,
                reported,
                real,
            });
        }
        read.reported = true;
        Ok(())
    }

    pub(crate) fn unsaved_blocks(&self, map: &BTreeSet<Block>) -> u64 {
        let fetched = |block: &&Block| self.fetched.contains_key(block);
        self.requested.difference(map).filter(fetched).count() as u64
    }

    pub(crate) fn restarted(&mut self, map: &BTreeSet<Block>) -> Result<(), Problem> {
        self.reads.retain(|_, read| read.answered.is_some());
        self.everything_is_reported()?;
        self.fetched.clear();
        self.urgent_on_the_way.clear();
        self.background_on_the_way.clear();
        self.first_missing = 0;
        self.requested.clone_from(map);
        self.reported_requests.clone_from(map);
        Ok(())
    }

    pub(crate) fn finished(
        &self,
        map: &BTreeSet<Block>,
        background_blocks: u64,
    ) -> Result<(), Problem> {
        self.everything_is_reported()?;
        let mut wanted = (0..background_blocks).map(numbered);
        if let Some(block) = wanted.find(|block| !self.requested.contains(block)) {
            return Err(Problem::NeverFetched(block));
        }
        if let Some(block) = self.requested.difference(map).next() {
            return Err(Problem::NeverSaved(*block));
        }
        Ok(())
    }

    fn everything_is_reported(&self) -> Result<(), Problem> {
        if let Some(block) = self.requested.difference(&self.reported_requests).next() {
            return Err(Problem::FetchNotReported(*block));
        }
        for (id, read) in &self.reads {
            if read.answered.is_none() {
                return Err(Problem::NeverAnswered(*id));
            }
            if !read.reported {
                return Err(Problem::AnswerNotReported(*id));
            }
        }
        Ok(())
    }
}

fn blocks(bytes: &Range<u64>) -> Range<u64> {
    if bytes.is_empty() {
        0..0
    } else {
        bytes.start / BLOCK_SIZE..bytes.end.div_ceil(BLOCK_SIZE)
    }
}
