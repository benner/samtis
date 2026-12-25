use alloc::vec::Vec;
use core::time::Duration;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Block(pub u64);

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct ReadId(pub u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Input {
    ReadArrived {
        read: ReadId,
        offset: u64,
        length: u64,
    },
    BlockFetched(Block),
    BlockSaved(Block),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    Fetch(Block),
    Save(Block),
    Answer(ReadId),
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Waited {
    pub line: Duration,
    pub disk: Duration,
}

impl Waited {
    pub fn total(&self) -> Duration {
        self.line + self.disk
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EventKind {
    ReadArrived {
        read: ReadId,
        offset: u64,
        length: u64,
    },
    FetchRequested {
        block: Block,
        read: ReadId,
    },
    FetchShared {
        block: Block,
        read: ReadId,
    },
    BlockFetched(Block),
    BlockSaved(Block),
    ReadAnswered {
        read: ReadId,
        waited: Waited,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Event {
    pub at: Duration,
    pub kind: EventKind,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Step {
    pub actions: Vec<Action>,
    pub events: Vec<Event>,
}
