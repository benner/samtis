use std::time::Duration;

use samtis_core::{Action, BLOCK_SIZE, Block, Core, EventKind, ImageId, Input, ReadId, Step};

const IMAGE: ImageId = ImageId(0);
const IMAGE_SIZE: u64 = 100 * BLOCK_SIZE;

fn at(milliseconds: u64) -> Duration {
    Duration::from_millis(milliseconds)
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

fn kinds(step: &Step) -> Vec<EventKind> {
    step.events.iter().map(|event| event.kind).collect()
}

fn without_timers(step: &Step) -> Vec<Action> {
    let is_timer = |action: &&Action| matches!(action, Action::WakeAt(_));
    let actions = step.actions.iter();
    actions
        .filter(|action| !is_timer(action))
        .cloned()
        .collect()
}

fn give_up(core: &mut Core, number: u64) -> Step {
    core.handle(at(100), Input::BlockRejected(numbered(number)));
    core.handle(at(200), Input::BlockRejected(numbered(number)));
    core.handle(at(1_200), Input::Woke);
    core.handle(at(1_300), Input::BlockRejected(numbered(number)))
}

#[test]
fn block_is_tried_three_times_before_its_read_fails() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    core.handle(at(0), read(1, 7, 1));

    let first = core.handle(at(100), Input::BlockRejected(numbered(7)));
    let second = core.handle(at(200), Input::BlockRejected(numbered(7)));
    let early = core.handle(at(1_199), Input::Woke);
    let due = core.handle(at(1_200), Input::Woke);
    let third = core.handle(at(1_300), Input::BlockRejected(numbered(7)));

    let block = numbered(7);
    assert_eq!(without_timers(&first), [Action::Fetch(block)]);
    assert_eq!(second.actions, [Action::WakeAt(at(1_200))]);
    assert_eq!(early, Step::default());
    assert_eq!(without_timers(&due), [Action::Fetch(block)]);
    assert_eq!(third.actions, [Action::Fail(ReadId(1))]);
    assert_eq!(
        kinds(&third)[..2],
        [
            EventKind::BlockRejected { block, attempt: 3 },
            EventKind::BlockUnreadable(block)
        ]
    );
}

fn attempt(core: &mut Core, now: Duration) -> u32 {
    let step = core.handle(now, Input::BlockRejected(numbered(0)));
    let attempts = kinds(&step).into_iter().filter_map(|kind| match kind {
        EventKind::BlockRejected { attempt, .. } => Some(attempt),
        _ => None,
    });
    attempts.sum()
}

#[test]
fn read_does_not_pay_for_bad_answers_before_it() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    core.handle(at(0), Input::StartBackground);

    let in_background = [attempt(&mut core, at(100)), attempt(&mut core, at(200))];
    core.handle(at(300), read(1, 0, 1));
    core.handle(at(1_200), Input::Woke);
    let for_the_read = [attempt(&mut core, at(1_300)), attempt(&mut core, at(1_400))];

    assert_eq!(in_background, [1, 2]);
    assert_eq!(for_the_read, [1, 2]);
}

#[test]
fn read_that_joins_the_background_gets_three_tries() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    core.handle(at(0), Input::StartBackground);
    let in_background = attempt(&mut core, at(100));

    core.handle(at(150), read(1, 0, 1));

    assert_eq!([in_background, attempt(&mut core, at(200))], [1, 1]);
}

#[test]
fn many_reads_of_a_bad_block_do_not_keep_it_from_failing() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    core.handle(at(0), read(1, 0, 1));
    let first = attempt(&mut core, at(100));

    core.handle(at(150), read(2, 0, 1));

    assert_eq!([first, attempt(&mut core, at(200))], [1, 2]);
}

#[test]
fn new_read_tries_an_unreadable_block_again() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    core.handle(at(0), read(1, 7, 1));
    give_up(&mut core, 7);

    let again = core.handle(at(2_000), read(2, 7, 1));
    core.handle(at(2_100), Input::BlockFetched(numbered(7)));
    let written = core.handle(at(2_100), Input::BlockWritten(numbered(7)));
    let here = core.handle(at(2_200), read(3, 7, 1));

    assert_eq!(without_timers(&again), [Action::Fetch(numbered(7))]);
    assert!(written.actions.contains(&Action::Answer(ReadId(2))));
    assert_eq!(here.actions, [Action::Answer(ReadId(3))]);
}

#[test]
fn background_goes_on_after_a_bad_block() {
    let mut core = Core::new(&[6 * BLOCK_SIZE]);
    core.handle(at(0), Input::StartBackground);
    let mut requested = Vec::new();
    let mut follow = |step: Step| {
        for action in step.actions {
            if let Action::FetchInBackground { first, .. } = action {
                requested.push(first.number);
            }
        }
    };
    follow(core.handle(at(100), Input::BlockRejected(numbered(0))));
    follow(core.handle(at(200), Input::BlockRejected(numbered(0))));
    follow(core.handle(at(1_200), Input::Woke));
    follow(core.handle(at(1_300), Input::BlockFetched(numbered(1))));
    follow(core.handle(at(1_300), Input::BlockWritten(numbered(1))));
    follow(core.handle(at(1_400), Input::BlockRejected(numbered(0))));
    follow(core.handle(at(1_500), Input::BlockFetched(numbered(2))));
    follow(core.handle(at(1_500), Input::BlockWritten(numbered(2))));

    assert_eq!(requested, [0, 4, 0, 5]);
}

#[test]
fn read_that_joins_a_paused_block_waits_for_the_same_try() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    core.handle(at(0), Input::StartBackground);
    core.handle(at(100), Input::BlockRejected(numbered(0)));
    core.handle(at(200), Input::BlockRejected(numbered(0)));

    let joined = core.handle(at(300), read(1, 0, 1));
    let shared = core.handle(at(400), read(2, 0, 1));
    let due = core.handle(at(1_200), Input::Woke);

    let (block, read) = (numbered(0), ReadId(2));
    assert_eq!(joined.actions, []);
    assert!(kinds(&shared).contains(&EventKind::FetchShared { block, read }));
    assert_eq!(without_timers(&due), [Action::Fetch(block)]);
}

#[test]
fn other_blocks_of_a_failed_read_are_still_kept() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    core.handle(at(0), read(1, 7, 2));
    give_up(&mut core, 7);

    let fetched = core.handle(at(1_400), Input::BlockFetched(numbered(8)));

    assert_eq!(fetched.actions, [Action::Write(numbered(8))]);
}

#[test]
fn cut_line_does_not_reset_the_tries() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    core.handle(at(0), read(1, 7, 1));
    core.handle(at(100), Input::BlockRejected(numbered(7)));
    core.handle(at(150), Input::LineLost(IMAGE));
    let late = core.handle(at(160), Input::BlockRejected(numbered(7)));
    core.handle(at(1_150), Input::Woke);
    core.handle(at(1_200), Input::LineReady(IMAGE));

    let second = core.handle(at(1_300), Input::BlockRejected(numbered(7)));

    let (block, attempt) = (numbered(7), 2);
    assert_eq!(kinds(&late), [EventKind::LateBlockIgnored(block)]);
    assert_eq!(
        kinds(&second),
        [EventKind::BlockRejected { block, attempt }]
    );
}

#[test]
fn block_is_not_requested_when_the_line_is_lost_at_the_moment_of_the_retry() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    core.handle(at(0), read(1, 7, 1));
    core.handle(at(100), Input::BlockRejected(numbered(7)));
    core.handle(at(200), Input::BlockRejected(numbered(7)));

    let lost = core.handle(at(1_200), Input::LineLost(IMAGE));
    core.handle(at(2_200), Input::Woke);
    let ready = core.handle(at(2_300), Input::LineReady(IMAGE));

    assert_eq!(without_timers(&lost), []);
    assert_eq!(without_timers(&ready), [Action::Fetch(numbered(7))]);
}

#[test]
fn time_of_a_bad_answer_does_not_count_for_the_speed() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    core.handle(at(0), Input::StartBackground);
    core.handle(at(3_000), Input::BlockRejected(numbered(0)));

    let fetched = core.handle(at(3_500), Input::BlockFetched(numbered(1)));

    let average_bytes_per_second = 2 * BLOCK_SIZE;
    assert!(kinds(&fetched).contains(&EventKind::SpeedMeasured {
        average_bytes_per_second
    }));
}

#[test]
fn bad_answer_shows_the_round_trip_too() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    core.handle(at(0), Input::StartBackground);

    let rejected = core.handle(at(300), Input::BlockRejected(numbered(0)));
    let fetched = core.handle(at(400), Input::BlockFetched(numbered(1)));

    let is_round_trip = |kind: &EventKind| matches!(kind, EventKind::RoundTripMeasured { .. });
    let shortest = at(300);
    assert!(kinds(&rejected).contains(&EventKind::RoundTripMeasured { shortest }));
    assert!(!kinds(&fetched).iter().any(is_round_trip));
}
