use std::time::Duration;

use samtis_core::{Action, BLOCK_SIZE, Block, Core, EventKind, ImageId, Input, ReadId, Step};

const DISK_C: ImageId = ImageId(0);
const DISK_D: ImageId = ImageId(1);
const IMAGE_SIZE: u64 = 100 * BLOCK_SIZE;

fn at(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

fn in_c(number: u64) -> Block {
    let image = DISK_C;
    Block { image, number }
}

fn read(read: u64, first: u64, count: u64) -> Input {
    Input::ReadArrived {
        image: DISK_C,
        read: ReadId(read),
        offset: first * BLOCK_SIZE,
        length: count * BLOCK_SIZE,
    }
}

fn kinds(step: &Step) -> Vec<EventKind> {
    step.events.iter().map(|event| event.kind).collect()
}

#[test]
fn waiting_reads_fail_at_once_and_the_other_image_goes_on() {
    let mut core = Core::new(&[IMAGE_SIZE, IMAGE_SIZE]);
    core.handle(at(0), Input::StartBackground);
    core.handle(at(0), read(1, 50, 1));

    let failed = core.handle(at(1), Input::ImageFailed(DISK_C));

    let (image, blocks) = (DISK_C, 5);
    assert_eq!(kinds(&failed)[0], EventKind::ImageFailed { image, blocks });
    assert_eq!(failed.actions[0], Action::Fail(ReadId(1)));
    let pieces = &failed.actions[1..];
    let is_from_d = |action: &Action| matches!(action, Action::FetchInBackground { first, .. } if first.image == DISK_D);
    assert_eq!(pieces.iter().filter(|action| is_from_d(action)).count(), 4);
}

#[test]
fn only_reads_of_data_that_is_here_work_afterwards() {
    for core in [
        Core::resume(&[IMAGE_SIZE], [in_c(3)]),
        Core::resume(&[IMAGE_SIZE], [in_c(3)]).wait_for_lost_lines(),
    ] {
        let mut core = core;
        core.handle(at(0), Input::ImageFailed(DISK_C));

        let here = core.handle(at(1), read(1, 3, 1));
        let missing = core.handle(at(1), read(2, 3, 2));
        let woke = core.handle(at(100), Input::Woke);

        assert_eq!(here.actions, [Action::Answer(ReadId(1))]);
        assert_eq!(missing.actions, [Action::Fail(ReadId(2))]);
        assert_eq!(woke, Step::default());
    }
}

#[test]
fn failed_image_is_not_connected_again() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    core.handle(at(0), Input::LineLost(DISK_C));
    core.handle(at(1), Input::Woke);
    core.handle(at(1), Input::ImageFailed(DISK_C));

    assert_eq!(core.handle(at(100), Input::Woke), Step::default());
}

#[test]
fn block_that_already_arrived_is_written_and_saved() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    core.handle(at(0), read(1, 7, 1));
    core.handle(at(1), Input::BlockFetched(in_c(7)));

    let failed = core.handle(at(1), Input::ImageFailed(DISK_C));
    let written = core.handle(at(2), Input::BlockWritten(in_c(7)));
    let due = core.handle(at(4), Input::Woke);

    assert_eq!(failed.actions, []);
    assert!(written.actions.contains(&Action::Answer(ReadId(1))));
    assert_eq!(due.actions, [Action::SyncData(DISK_C)]);
}

#[test]
fn late_line_messages_are_ignored_and_reported() {
    for late in [
        Input::LineLost(DISK_C),
        Input::LineReady(DISK_C),
        Input::ConnectFailed(DISK_C),
        Input::ImageFailed(DISK_C),
    ] {
        let mut core = Core::new(&[IMAGE_SIZE]);
        core.handle(at(0), Input::ImageFailed(DISK_C));

        let ignored = core.handle(at(1), late);
        let missing = core.handle(at(2), read(1, 3, 1));
        let woke = core.handle(at(100), Input::Woke);

        assert_eq!(ignored.actions, []);
        assert_eq!(kinds(&ignored), [EventKind::LateLineMessageIgnored(DISK_C)]);
        assert_eq!(missing.actions, [Action::Fail(ReadId(1))]);
        assert_eq!(woke, Step::default());
    }
}
