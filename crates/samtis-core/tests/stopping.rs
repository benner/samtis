use std::time::Duration;

use samtis_core::{Action, BLOCK_SIZE, Block, Core, EventKind, ImageId, Input, ReadId};

const IMAGE: ImageId = ImageId(0);
const IMAGE_SIZE: u64 = 100 * BLOCK_SIZE;

fn at(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

fn block(number: u64) -> Block {
    let image = IMAGE;
    Block { image, number }
}

fn read(read: u64, first: u64) -> Input {
    Input::ReadArrived {
        image: IMAGE,
        read: ReadId(read),
        offset: first * BLOCK_SIZE,
        length: BLOCK_SIZE,
    }
}

fn add_to_map(blocks: &[u64]) -> Action {
    let blocks = blocks.iter().copied().map(block).collect();
    Action::AddToMap {
        image: IMAGE,
        blocks,
    }
}

#[test]
fn idle_core_stops_at_once() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    assert!(!core.has_stopped());

    let stopping = core.handle(at(1), Input::Stop);

    assert_eq!(stopping.actions, []);
    assert_eq!(stopping.events[0].kind, EventKind::Stopping);
    assert!(core.has_stopped());
}

#[test]
fn written_blocks_are_saved_without_waiting() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    core.handle(at(0), read(1, 5));
    core.handle(at(0), Input::BlockFetched(block(5)));
    core.handle(at(0), Input::BlockWritten(block(5)));

    let stopping = core.handle(at(1), Input::Stop);
    let synced = core.handle(at(1), Input::DataSynced(IMAGE));
    assert!(!core.has_stopped());
    let saved = core.handle(at(1), Input::AddedToMap(IMAGE));

    assert_eq!(stopping.actions, [Action::SyncData(IMAGE)]);
    assert_eq!(synced.actions, [add_to_map(&[5])]);
    assert_eq!(saved.actions, []);
    assert!(core.has_stopped());
}

#[test]
fn block_that_is_being_written_is_answered_and_saved() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    core.handle(at(0), read(1, 5));
    core.handle(at(0), Input::BlockFetched(block(5)));

    let stopping = core.handle(at(1), Input::Stop);
    assert!(!core.has_stopped());
    let written = core.handle(at(1), Input::BlockWritten(block(5)));

    assert_eq!(stopping.actions, []);
    assert!(written.actions.contains(&Action::Answer(ReadId(1))));
    assert!(written.actions.contains(&Action::SyncData(IMAGE)));
}

#[test]
fn nothing_new_is_fetched_and_waiting_reads_fail() {
    let mut core = Core::new(&[IMAGE_SIZE, IMAGE_SIZE]);
    core.handle(at(0), Input::StartBackground);
    core.handle(at(0), read(1, 50));
    core.handle(at(0), Input::LineLost(ImageId(1)));

    let stopping = core.handle(at(1), Input::Stop);
    let late = core.handle(at(1), Input::BlockFetched(block(50)));
    let new = core.handle(at(1), read(2, 60));
    let woke = core.handle(at(100), Input::Woke);

    assert_eq!(stopping.actions, [Action::Fail(ReadId(1))]);
    assert_eq!(late.actions, []);
    assert_eq!(new.actions, [Action::Fail(ReadId(2))]);
    assert_eq!(woke.actions, []);
    assert!(core.has_stopped());
}
