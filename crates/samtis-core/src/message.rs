use alloc::vec::Vec;
use core::num::NonZeroU64;
use core::time::Duration;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct ImageId(pub usize);

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Block {
    pub image: ImageId,
    pub number: u64,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct ReadId(pub u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Input {
    ReadArrived {
        image: ImageId,
        read: ReadId,
        offset: u64,
        length: u64,
    },
    StartBackground,
    BlockFetched(Block),
    BlockRejected(Block),
    BlockWritten(Block),
    DataSynced(ImageId),
    AddedToMap(ImageId),
    LineAlive(ImageId),
    LineLost(ImageId),
    LineReady(ImageId),
    ConnectFailed(ImageId),
    ImageFailed(ImageId),
    DiskFailed(ImageId),
    LimitBackground(NonZeroU64),
    Pause(ImageId),
    Resume(ImageId),
    SpaceChecked {
        is_low: bool,
    },
    Stop,
    Woke,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Action {
    Fetch(Block),
    FetchInBackground { first: Block, count: u64 },
    Write(Block),
    Answer(ReadId),
    Fail(ReadId),
    SyncData(ImageId),
    AddToMap { image: ImageId, blocks: Vec<Block> },
    CheckSpace,
    WakeAt(Duration),
    Connect(ImageId),
    Disconnect(ImageId),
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
        image: ImageId,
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
    BackgroundRequested {
        first: Block,
        count: u64,
        blocks_not_written: u64,
    },
    BackgroundHeld,
    Paused(ImageId),
    Resumed(ImageId),
    SpaceIsLow,
    SpaceIsFree,
    BackgroundReleased {
        held: Duration,
    },
    LineLost {
        image: ImageId,
        blocks: u64,
    },
    ImageFailed {
        image: ImageId,
        blocks: u64,
    },
    DiskFailed {
        image: ImageId,
        blocks: u64,
    },
    LineSilent {
        image: ImageId,
        silent_for: Duration,
    },
    AnswerLost {
        block: Block,
        waited: Duration,
    },
    ConnectStarted {
        image: ImageId,
        attempt: u32,
    },
    ConnectFailed {
        image: ImageId,
        pause: Duration,
    },
    Stopping,
    LateBlockIgnored(Block),
    LateLineMessageIgnored(ImageId),
    LateDiskMessageIgnored(ImageId),
    BlockRejected {
        block: Block,
        attempt: u32,
    },
    BlockSuspected {
        block: Block,
        attempt: u32,
    },
    BlockUnreadable(Block),
    UnreadableRetried {
        image: ImageId,
        blocks: u64,
    },
    LineRestored {
        image: ImageId,
        lost_for: Duration,
        attempts: u32,
    },
    RoundTripMeasured {
        shortest: Duration,
    },
    SpeedMeasured {
        average_bytes_per_second: u64,
    },
    BlockFetched(Block),
    BlockWritten(Block),
    ReadFailed {
        image: ImageId,
        read: ReadId,
        waited: Waited,
    },
    ReadAnswered {
        image: ImageId,
        read: ReadId,
        waited: Waited,
    },
    SaveStarted {
        image: ImageId,
        blocks: u64,
    },
    SaveFinished {
        image: ImageId,
        blocks: u64,
        sync: Duration,
        map: Duration,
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

impl Step {
    pub(crate) fn report(&mut self, now: Duration, kind: EventKind) {
        self.events.push(Event { at: now, kind });
    }
}
