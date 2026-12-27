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
fn line_that_brings_only_a_part_of_a_block_is_not_silent() {
    let mut core = new_core();
    core.handle(at(0), read(1));
    core.handle(at(10), Input::LineAlive(IMAGE));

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

fn arrive(core: &mut Core, now: Duration, number: u64) {
    core.handle(now, Input::BlockFetched(numbered(number)));
}

fn follow_other_reads(core: &mut Core, seconds: u64) -> Vec<(Duration, EventKind)> {
    let mut problems = Vec::new();
    for second in 1..=seconds {
        let number = 2 + second;
        let woke = core.handle(at(second), Input::Woke);
        if is_disconnected(&woke) {
            problems.extend(woke.events.iter().map(|event| (event.at, event.kind)));
        }
        core.handle(at(second), read(number));
        arrive(core, at(second), number);
    }
    problems
}

#[test]
fn one_lost_answer_among_others_disconnects_the_line_once_after_thirty_seconds() {
    let mut core = new_core();
    core.handle(at(0), read(1));

    let problems = follow_other_reads(&mut core, 50);

    let (block, waited) = (numbered(1), at(30));
    assert_eq!(
        problems,
        [(at(30), EventKind::AnswerLost { block, waited })]
    );
}

#[test]
fn read_with_a_lost_answer_gets_its_data_from_the_new_line() {
    let mut core = new_core();
    core.handle(at(0), read(1));
    follow_other_reads(&mut core, 30);

    let lost = core.handle(at(30), Input::LineLost(IMAGE));
    core.handle(at(31), Input::Woke);
    let ready = core.handle(at(31), Input::LineReady(IMAGE));

    assert!(!lost.actions.contains(&Action::Fail(ReadId(1))));
    assert!(ready.actions.contains(&Action::Fetch(numbered(1))));
}

#[test]
fn long_queue_on_a_slow_line_is_not_a_lost_answer() {
    let mut core = new_core();
    for number in 0..10 {
        core.handle(at(0), read(number));
    }
    let mut disconnected = false;
    for number in 0..10 {
        let now = at(10 * (number + 1));
        disconnected |= is_disconnected(&core.handle(now - at(1), Input::Woke));
        arrive(&mut core, now, number);
        disconnected |= is_disconnected(&core.handle(now, Input::Woke));
        core.handle(now, read(20 + number));
    }

    assert!(!disconnected);
}

#[test]
fn lost_answer_is_checked_at_the_right_moment() {
    let mut core = new_core();
    core.handle(at(0), read(1));
    core.handle(at(7), read(2));
    arrive(&mut core, at(8), 2);
    let first = core.handle(at(15), Input::Woke);
    core.handle(at(21), read(3));
    arrive(&mut core, at(22), 3);
    let second = core.handle(at(23), Input::Woke);

    let due = core.handle(at(30), Input::Woke);

    assert_eq!(first.actions, [Action::WakeAt(at(23))]);
    assert_eq!(second.actions, [Action::WakeAt(at(30))]);
    assert!(is_disconnected(&due));
}

#[test]
fn block_that_nothing_overtook_is_checked_again_only_when_the_line_is_silent() {
    let mut core = new_core();
    for number in 1..=3 {
        core.handle(at(0), read(number));
    }
    arrive(&mut core, at(10), 2);
    core.handle(at(15), Input::Woke);
    arrive(&mut core, at(20), 3);
    core.handle(at(25), Input::Woke);

    let checked = core.handle(at(30), Input::Woke);

    assert_eq!(checked.actions, [Action::WakeAt(at(35))]);
}
