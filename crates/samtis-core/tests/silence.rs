use std::time::Duration;

use samtis_core::{Action, BLOCK_SIZE, Block, Core, EventKind, ImageId, Input, ReadId, Step};

const IMAGE: ImageId = ImageId(0);

fn at(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

fn numbered(number: u64) -> Block {
    let image = IMAGE;
    Block { image, number }
}

fn read(number: u64) -> Input {
    Input::ReadArrived {
        image: IMAGE,
        read: ReadId(number),
        offset: number * BLOCK_SIZE,
        length: BLOCK_SIZE,
    }
}

fn new_core() -> Core {
    Core::new(&[100 * BLOCK_SIZE])
}

fn is_disconnected(step: &Step) -> bool {
    step.actions.contains(&Action::Disconnect(IMAGE))
}

#[test]
fn line_is_disconnected_after_fifteen_silent_seconds() {
    let mut core = new_core();
    let arrived = core.handle(at(1), read(1));

    let early = core.handle(at(16) - Duration::from_nanos(1), Input::Woke);
    let due = core.handle(at(16), Input::Woke);
    let later = [
        core.handle(at(17), read(2)),
        core.handle(at(40), Input::Woke),
    ];

    let (image, silent_for) = (IMAGE, at(15));
    assert!(arrived.actions.contains(&Action::WakeAt(at(16))));
    assert_eq!(early, Step::default());
    assert_eq!(due.actions, [Action::Disconnect(IMAGE)]);
    assert_eq!(
        due.events[0].kind,
        EventKind::LineSilent { image, silent_for }
    );
    assert_eq!(later[0].actions, [Action::Fetch(numbered(2))]);
    assert_eq!(later[1], Step::default());
}

#[test]
fn every_block_that_arrives_starts_the_time_again() {
    let mut core = new_core();
    core.handle(at(0), read(1));
    core.handle(at(5), read(2));
    core.handle(at(10), Input::BlockFetched(numbered(1)));

    let checked = core.handle(at(15), Input::Woke);
    let due = core.handle(at(25), Input::Woke);

    assert_eq!(checked.actions, [Action::WakeAt(at(25))]);
    assert!(is_disconnected(&due));
}

#[test]
fn line_without_requests_may_be_silent() {
    let mut core = new_core();
    core.handle(at(0), read(1));
    core.handle(at(1), Input::BlockFetched(numbered(1)));

    let idle = core.handle(at(100), Input::Woke);
    let requested = core.handle(at(200), read(2));

    assert_eq!(idle, Step::default());
    assert!(requested.actions.contains(&Action::WakeAt(at(215))));
}

#[test]
fn new_line_is_watched_again() {
    let mut core = new_core();
    core.handle(at(0), read(1));
    core.handle(at(15), Input::Woke);
    core.handle(at(15), Input::LineLost(IMAGE));
    core.handle(at(16), Input::Woke);
    let ready = core.handle(at(16), Input::LineReady(IMAGE));

    let due = core.handle(at(31), Input::Woke);

    assert!(ready.actions.contains(&Action::WakeAt(at(31))));
    assert!(is_disconnected(&due));
}
