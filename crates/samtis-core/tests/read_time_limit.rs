use std::time::Duration;

use samtis_core::{
    Action, BLOCK_SIZE, Block, Core, EventKind, ImageId, Input, ReadId, Step, Waited,
};

const IMAGE: ImageId = ImageId(0);
const IMAGE_SIZE: u64 = 100 * BLOCK_SIZE;

fn at(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

fn numbered(number: u64) -> Block {
    let image = IMAGE;
    Block { image, number }
}

fn read(read: u64, first: u64, count: u64) -> Input {
    Input::ReadArrived {
        image: IMAGE,
        read: ReadId(read),
        offset: first * BLOCK_SIZE,
        length: count * BLOCK_SIZE,
    }
}

fn without_timers(step: &Step) -> Vec<Action> {
    let is_timer = |action: &&Action| matches!(action, Action::WakeAt(_));
    let actions = step.actions.iter();
    actions
        .filter(|action| !is_timer(action))
        .cloned()
        .collect()
}

fn failed(step: &Step) -> Vec<ReadId> {
    let reads = step.actions.iter().filter_map(|action| match action {
        Action::Fail(read) => Some(*read),
        _ => None,
    });
    reads.collect()
}

#[test]
fn read_fails_after_a_minute_without_a_line() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    core.handle(at(0), Input::LineLost(IMAGE));
    let arrived = core.handle(at(5), read(1, 7, 1));

    let early = core.handle(at(64), Input::Woke);
    let late = core.handle(at(65), Input::Woke);
    let again = core.handle(at(66), Input::Woke);

    let kind = EventKind::ReadFailed {
        image: IMAGE,
        read: ReadId(1),
        waited: Waited {
            line: at(60),
            disk: at(0),
        },
    };
    assert_eq!(arrived.actions, [Action::WakeAt(at(65))]);
    assert_eq!(failed(&early), []);
    assert_eq!(failed(&late), [ReadId(1)]);
    assert!(late.events.iter().any(|event| event.kind == kind));
    assert_eq!(failed(&again), []);
}

#[test]
fn time_starts_again_with_every_block_that_arrives() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    core.handle(at(0), read(1, 7, 2));
    core.handle(at(50), Input::BlockFetched(numbered(7)));

    let lost = core.handle(at(70), Input::LineLost(IMAGE));
    let early = core.handle(at(109), Input::Woke);
    let late = core.handle(at(110), Input::Woke);
    let written = core.handle(at(111), Input::BlockWritten(numbered(7)));

    assert!(lost.actions.contains(&Action::WakeAt(at(110))));
    assert_eq!(failed(&early), []);
    assert_eq!(failed(&late), [ReadId(1)]);
    assert!(!written.actions.contains(&Action::Answer(ReadId(1))));
}

#[test]
fn line_that_keeps_dropping_does_not_hold_a_read_for_longer() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    core.handle(at(0), read(1, 7, 1));
    core.handle(at(58), Input::LineLost(IMAGE));
    core.handle(at(59), Input::Woke);
    core.handle(at(59), Input::LineReady(IMAGE));

    let on_the_line = core.handle(at(60), Input::Woke);
    let lost_again = core.handle(at(61), Input::LineLost(IMAGE));

    assert_eq!(failed(&on_the_line), []);
    assert_eq!(failed(&lost_again), [ReadId(1)]);
}

#[test]
fn block_of_a_failed_read_goes_to_the_reads_that_are_left_or_the_background() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    core.handle(at(0), read(1, 0, 2));
    core.handle(at(0), Input::StartBackground);
    core.handle(at(0), Input::LineLost(IMAGE));
    core.handle(at(10), read(2, 1, 1));
    core.handle(at(60), Input::Woke);

    let ready = core.handle(at(60), Input::LineReady(IMAGE));
    let fetched = core.handle(at(60), Input::BlockFetched(numbered(1)));
    let written = core.handle(at(60), Input::BlockWritten(numbered(1)));

    let (first, count) = (numbered(0), 1);
    let requested = EventKind::FetchRequested {
        block: numbered(1),
        read: ReadId(2),
    };
    assert_eq!(without_timers(&ready), [Action::Fetch(numbered(1))]);
    assert!(ready.events.iter().any(|event| event.kind == requested));
    assert!(
        fetched
            .actions
            .contains(&Action::FetchInBackground { first, count })
    );
    assert!(written.actions.contains(&Action::Answer(ReadId(2))));
}

#[test]
fn read_waits_for_good_when_asked_to() {
    let mut core = Core::new(&[IMAGE_SIZE]).wait_for_lost_lines();
    core.handle(at(0), read(1, 7, 1));
    let lost = core.handle(at(0), Input::LineLost(IMAGE));

    let woke = core.handle(at(100_000), Input::Woke);
    let ready = core.handle(at(100_000), Input::LineReady(IMAGE));

    assert_eq!(lost.actions, [Action::WakeAt(at(1))]);
    assert_eq!(failed(&woke), []);
    assert_eq!(without_timers(&ready), [Action::Fetch(numbered(7))]);
}

#[test]
fn only_reads_that_miss_blocks_of_the_lost_image_get_a_time_limit() {
    let other = ImageId(1);
    let mut core = Core::new(&[IMAGE_SIZE, IMAGE_SIZE]);
    core.handle(at(0), read(1, 7, 1));
    core.handle(at(1), Input::BlockFetched(numbered(7)));
    core.handle(
        at(2),
        Input::ReadArrived {
            image: other,
            read: ReadId(2),
            offset: 0,
            length: BLOCK_SIZE,
        },
    );

    let lost = core.handle(at(3), Input::LineLost(IMAGE));

    assert_eq!(lost.actions, [Action::WakeAt(at(4))]);
}
