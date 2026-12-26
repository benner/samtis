use std::time::Duration;

use samtis_core::{Action, BLOCK_SIZE, Block, Core, EventKind, ImageId, Input, ReadId, Step};

const DISK_C: ImageId = ImageId(0);
const DISK_D: ImageId = ImageId(1);
const IMAGE_SIZE: u64 = 100 * BLOCK_SIZE;

fn at(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

fn block(image: ImageId, number: u64) -> Block {
    Block { image, number }
}

fn read(read: u64, image: ImageId, first: u64) -> Input {
    Input::ReadArrived {
        image,
        read: ReadId(read),
        offset: first * BLOCK_SIZE,
        length: BLOCK_SIZE,
    }
}

fn kinds(step: &Step) -> Vec<EventKind> {
    step.events.iter().map(|event| event.kind).collect()
}

fn write(core: &mut Core, second: u64, id: u64, block: Block) {
    core.handle(at(second), read(id, block.image, block.number));
    core.handle(at(second), Input::BlockFetched(block));
    core.handle(at(second), Input::BlockWritten(block));
}

#[test]
fn reads_fail_that_wait_for_the_line_or_for_the_disk() {
    let mut core = Core::new(&[IMAGE_SIZE, IMAGE_SIZE]);
    core.handle(at(0), read(1, DISK_C, 5));
    core.handle(at(0), Input::BlockFetched(block(DISK_C, 5)));
    core.handle(at(0), read(2, DISK_C, 6));
    core.handle(at(0), read(3, DISK_D, 7));
    core.handle(at(0), read(4, DISK_C, 8));

    let failed = core.handle(at(1), Input::DiskFailed(DISK_C));
    let other = core.handle(at(2), Input::BlockFetched(block(DISK_D, 7)));

    assert_eq!(failed.actions, [1, 2, 4].map(|id| Action::Fail(ReadId(id))));
    let (image, blocks) = (DISK_C, 1);
    assert_eq!(kinds(&failed)[0], EventKind::DiskFailed { image, blocks });
    assert_eq!(other.actions, [Action::Write(block(DISK_D, 7))]);
}

#[test]
fn only_saved_blocks_can_be_read_afterwards() {
    let mut core = Core::resume(&[IMAGE_SIZE], [block(DISK_C, 1)]);
    write(&mut core, 0, 1, block(DISK_C, 2));
    core.handle(at(2), Input::Woke);
    core.handle(at(2), Input::DataSynced(DISK_C));
    core.handle(at(2), Input::AddedToMap(DISK_C));
    write(&mut core, 3, 2, block(DISK_C, 3));
    core.handle(at(5), Input::Woke);
    write(&mut core, 5, 3, block(DISK_C, 4));

    let failed = core.handle(at(6), Input::DiskFailed(DISK_C));

    let (image, blocks) = (DISK_C, 2);
    assert_eq!(kinds(&failed), [EventKind::DiskFailed { image, blocks }]);
    for number in 1..=5 {
        let id = ReadId(10 + number);
        let step = core.handle(at(7), read(10 + number, DISK_C, number));
        let expected = [Action::Fail(id), Action::Answer(id)][usize::from(number <= 2)].clone();
        assert_eq!(step.actions, [expected]);
    }
    assert_eq!(core.handle(at(100), Input::Woke), Step::default());
}

#[test]
fn late_disk_messages_are_ignored_and_reported() {
    for late in [
        Input::BlockWritten(block(DISK_C, 5)),
        Input::DataSynced(DISK_C),
        Input::AddedToMap(DISK_C),
        Input::DiskFailed(DISK_C),
    ] {
        let mut core = Core::new(&[IMAGE_SIZE]);
        core.handle(at(0), Input::DiskFailed(DISK_C));

        let ignored = core.handle(at(1), late);

        assert_eq!(ignored.actions, []);
        assert_eq!(kinds(&ignored), [EventKind::LateDiskMessageIgnored(DISK_C)]);
    }
}

#[test]
fn background_goes_on_with_the_other_image() {
    let mut core = Core::new(&[4 * BLOCK_SIZE, IMAGE_SIZE]);
    core.handle(at(0), Input::StartBackground);
    core.handle(at(0), Input::BlockFetched(block(DISK_C, 0)));

    let failed = core.handle(at(1), Input::DiskFailed(DISK_C));

    let requested = |action: &Action| match action {
        Action::FetchInBackground { first, count } if first.image == DISK_D => *count,
        _ => 0,
    };
    assert_eq!(failed.actions.iter().map(requested).sum::<u64>(), 4);
}

#[test]
fn image_without_a_line_is_not_connected_again() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    core.handle(at(0), Input::LineLost(DISK_C));

    core.handle(at(1), Input::DiskFailed(DISK_C));

    assert_eq!(core.handle(at(100), Input::Woke), Step::default());
}
