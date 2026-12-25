use std::ops::Range;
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

fn read(read: u64, image: ImageId, number: u64) -> Input {
    Input::ReadArrived {
        image,
        read: ReadId(read),
        offset: number * BLOCK_SIZE,
        length: BLOCK_SIZE,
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

fn kinds(step: &Step) -> Vec<EventKind> {
    step.events.iter().map(|event| event.kind).collect()
}

fn background_blocks(step: &Step) -> Vec<(ImageId, u64)> {
    let pieces = step.actions.iter().filter_map(|action| match action {
        Action::FetchInBackground { first, count } => Some((first, count)),
        _ => None,
    });
    pieces
        .flat_map(|(first, count)| (0..*count).map(|more| (first.image, first.number + more)))
        .collect()
}

fn reconnect(core: &mut Core, now: Duration) -> Step {
    let woke = core.handle(now, Input::Woke);
    assert!(woke.actions.contains(&Action::Connect(DISK_C)));
    core.handle(now, Input::LineReady(DISK_C))
}

#[test]
fn only_blocks_that_were_on_the_way_are_requested_again() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    core.handle(at(0), read(1, DISK_C, 7));
    core.handle(at(0), read(2, DISK_C, 8));
    core.handle(at(0), Input::BlockFetched(in_c(7)));

    let lost = core.handle(at(10), Input::LineLost(DISK_C));
    core.handle(at(10), Input::BlockWritten(in_c(7)));
    let ready = reconnect(&mut core, at(11));

    let (image, blocks) = (DISK_C, 1);
    assert_eq!(
        lost.actions,
        [Action::WakeAt(at(11)), Action::WakeAt(at(60))]
    );
    assert_eq!(kinds(&lost), [EventKind::LineLost { image, blocks }]);
    assert_eq!(without_timers(&ready), [Action::Fetch(in_c(8))]);
    assert_eq!(
        kinds(&ready),
        [
            EventKind::LineRestored {
                image,
                lost_for: at(1),
                attempts: 1
            },
            EventKind::FetchRequested {
                block: in_c(8),
                read: ReadId(2)
            },
        ]
    );
}

#[test]
fn pauses_between_tries_grow_to_one_minute() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    let mut now = at(0);
    core.handle(now, Input::LineLost(DISK_C));
    now += at(1);

    let pauses: Vec<u64> = (1..=8)
        .map(|attempt| {
            let early = core.handle(now - Duration::from_nanos(1), Input::Woke);
            let due = core.handle(now, Input::Woke);
            let again = core.handle(now, Input::Woke);
            let failed = core.handle(now, Input::ConnectFailed(DISK_C));

            let image = DISK_C;
            assert_eq!(early, Step::default());
            assert_eq!(due.actions, [Action::Connect(DISK_C)]);
            assert_eq!(kinds(&due), [EventKind::ConnectStarted { image, attempt }]);
            assert_eq!(again, Step::default());
            let [EventKind::ConnectFailed { pause, .. }] = kinds(&failed)[..] else {
                panic!("{failed:?}");
            };
            now += pause;
            assert_eq!(failed.actions, [Action::WakeAt(now)]);
            pause.as_secs()
        })
        .collect();

    assert_eq!(pauses, [2, 4, 8, 16, 32, 60, 60, 60]);
}

#[test]
fn data_that_is_here_can_be_read_while_the_line_is_lost() {
    let mut core = Core::resume(&[IMAGE_SIZE], [in_c(3)]);
    core.handle(at(0), Input::LineLost(DISK_C));

    let here = core.handle(at(1), read(1, DISK_C, 3));
    let missing = core.handle(at(1), read(2, DISK_C, 4));
    let shared = core.handle(at(1), read(3, DISK_C, 4));
    let ready = reconnect(&mut core, at(2));

    assert_eq!(here.actions, [Action::Answer(ReadId(1))]);
    assert_eq!(missing.actions, [Action::WakeAt(at(61))]);
    assert_eq!(shared.actions, [Action::WakeAt(at(61))]);
    assert_eq!(without_timers(&ready), [Action::Fetch(in_c(4))]);
}

#[test]
fn background_goes_on_with_the_next_image_and_comes_back() {
    let mut core = Core::new(&[IMAGE_SIZE, IMAGE_SIZE]);
    core.handle(at(0), Input::StartBackground);
    core.handle(at(0), read(1, DISK_C, 2));

    let lost = core.handle(at(1), Input::LineLost(DISK_C));
    let woke = core.handle(at(2), Input::Woke);
    let ready = core.handle(at(3), Input::LineReady(DISK_C));
    core.handle(at(3), Input::BlockFetched(in_c(2)));
    let image = DISK_D;
    core.handle(at(3), Input::BlockFetched(Block { image, number: 0 }));
    let written = core.handle(at(3), Input::BlockWritten(Block { image, number: 0 }));

    assert_eq!(
        background_blocks(&lost),
        [0, 1, 2, 3].map(|number| (DISK_D, number))
    );
    assert_eq!(woke.actions, [Action::Connect(DISK_C)]);
    assert_eq!(without_timers(&ready), [Action::Fetch(in_c(2))]);
    assert_eq!(background_blocks(&written), [(DISK_C, 0)]);
}

#[test]
fn read_that_waits_for_a_lost_line_does_not_hold_other_images() {
    let mut core = Core::new(&[IMAGE_SIZE, IMAGE_SIZE]);
    core.handle(at(0), Input::LineLost(DISK_C));
    core.handle(at(0), read(1, DISK_C, 2));

    let started = core.handle(at(0), Input::StartBackground);

    assert_eq!(background_blocks(&started).len(), 4);
    assert!(!kinds(&started).contains(&EventKind::BackgroundHeld));
}

#[test]
fn background_is_not_held_for_an_image_without_a_line() {
    let mut core = Core::new(&[IMAGE_SIZE, BLOCK_SIZE]);
    core.handle(at(0), Input::LineLost(DISK_C));
    core.handle(at(0), Input::StartBackground);

    let arrived = core.handle(at(0), read(1, DISK_D, 0));

    assert!(!kinds(&arrived).contains(&EventKind::BackgroundHeld));
}

#[test]
fn round_trip_is_measured_again_when_nothing_else_is_on_the_way() {
    for (image_sizes, is_measured) in [(vec![IMAGE_SIZE], true), (vec![IMAGE_SIZE; 2], false)] {
        let mut core = Core::new(&image_sizes);
        core.handle(at(0), Input::StartBackground);
        core.handle(at(1), Input::BlockFetched(in_c(0)));
        core.handle(at(1), Input::LineLost(DISK_C));
        core.handle(at(1), read(1, DISK_C, 1));
        reconnect(&mut core, at(2));

        let fetched = core.handle(at(5), Input::BlockFetched(in_c(1)));

        let shortest = at(3);
        let found = kinds(&fetched).contains(&EventKind::RoundTripMeasured { shortest });
        assert_eq!(found, is_measured);
    }
}

#[test]
#[should_panic(expected = "the line was lost")]
fn line_that_was_not_lost_cannot_come_back() {
    Core::new(&[IMAGE_SIZE]).handle(at(0), Input::LineReady(DISK_C));
}

#[test]
#[should_panic(expected = "the line is lost already")]
fn line_is_not_lost_twice() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    core.handle(at(0), Input::LineLost(DISK_C));
    core.handle(at(0), Input::LineLost(DISK_C));
}

#[test]
fn read_that_waited_longest_goes_first_after_a_reconnect() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    core.handle(at(0), read(1, DISK_C, 90));
    core.handle(at(0), read(2, DISK_C, 50));
    core.handle(at(1), read(3, DISK_C, 40));
    core.handle(at(2), Input::LineLost(DISK_C));
    core.handle(at(2), read(4, DISK_C, 10));

    let ready = reconnect(&mut core, at(3));

    let expected = [90, 50, 40, 10].map(|number| Action::Fetch(in_c(number)));
    assert_eq!(without_timers(&ready), expected);
}

fn pause_after(lost: &Step, now: Duration) -> u64 {
    let [Action::WakeAt(connect_at), ..] = lost.actions[..] else {
        panic!("{lost:?}");
    };
    (connect_at - now).as_secs()
}

#[test]
fn pauses_grow_when_the_line_drops_right_after_every_connect() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    core.handle(at(0), Input::StartBackground);
    let mut now = at(0);

    let mut pauses: Vec<u64> = (0..8)
        .map(|_| {
            let lost = core.handle(now, Input::LineLost(DISK_C));
            let pause = pause_after(&lost, now);
            now += at(pause);
            reconnect(&mut core, now);
            pause
        })
        .collect();
    core.handle(now, Input::BlockFetched(in_c(0)));
    pauses.push(pause_after(&core.handle(now, Input::LineLost(DISK_C)), now));

    assert_eq!(pauses, [1, 2, 4, 8, 16, 32, 60, 60, 1]);
}

#[test]
fn line_that_lasted_a_minute_without_data_is_tried_again_soon() {
    for (lasted, pause) in [(59, 2), (60, 1)] {
        let mut core = Core::new(&[IMAGE_SIZE]);
        core.handle(at(0), Input::LineLost(DISK_C));
        reconnect(&mut core, at(1));

        let lost = core.handle(at(1 + lasted), Input::LineLost(DISK_C));

        assert_eq!(pause_after(&lost, at(1 + lasted)), pause);
    }
}

fn largest_request(steps: &[Step]) -> u64 {
    let requests = steps.iter().flat_map(kinds).filter_map(|kind| match kind {
        EventKind::BackgroundRequested {
            blocks_not_written, ..
        } => Some(blocks_not_written),
        _ => None,
    });
    requests.max().unwrap()
}

fn download_fast(core: &mut Core, blocks: Range<u64>) -> (Duration, Range<u64>) {
    let on_the_way = blocks.end;
    let mut steps = vec![core.handle(at(0), Input::StartBackground)];
    let mut now = at(0);
    for number in blocks {
        now += Duration::from_millis(10);
        steps.push(core.handle(now, Input::BlockFetched(in_c(number))));
        steps.push(core.handle(now, Input::BlockWritten(in_c(number))));
    }
    let requested = steps.iter().flat_map(background_blocks);
    let last = requested.map(|(_, number)| number).max().unwrap();
    (now, on_the_way..last + 1)
}

#[test]
fn speed_is_measured_from_the_start_after_a_reconnect() {
    let mut core = Core::new(&[4 * IMAGE_SIZE]);
    let (mut now, _) = download_fast(&mut core, 0..70);
    core.handle(now, Input::BlockFetched(in_c(70)));
    core.handle(now, Input::LineLost(DISK_C));
    now += at(1);

    let mut steps = vec![reconnect(&mut core, now)];
    for number in 71..=75 {
        now += Duration::from_millis(100);
        steps.push(core.handle(now, Input::BlockFetched(in_c(number))));
        if number < 75 {
            steps.push(core.handle(now, Input::BlockWritten(in_c(number))));
        }
    }

    let average_bytes_per_second = 10 * BLOCK_SIZE;
    let measured = EventKind::SpeedMeasured {
        average_bytes_per_second,
    };
    let last = steps.pop().unwrap();
    assert_eq!(largest_request(&steps), 4);
    assert!(kinds(&last).contains(&measured));
}

#[test]
fn reconnect_of_one_image_keeps_the_speed_of_a_busy_one() {
    let mut core = Core::new(&[4 * IMAGE_SIZE, BLOCK_SIZE]);
    core.handle(at(0), Input::LineLost(DISK_D));
    let (now, on_the_way) = download_fast(&mut core, 0..100);
    core.handle(at(1), Input::Woke);
    for number in on_the_way.clone() {
        core.handle(now, Input::BlockFetched(in_c(number)));
    }

    core.handle(now, Input::LineReady(DISK_D));
    let steps: Vec<Step> = on_the_way
        .map(|number| core.handle(now, Input::BlockWritten(in_c(number))))
        .collect();

    assert!(largest_request(&steps) > 40);
}

#[test]
fn image_that_is_still_lost_does_not_keep_old_measurements() {
    let mut core = Core::new(&[IMAGE_SIZE, IMAGE_SIZE]);
    core.handle(at(0), Input::StartBackground);
    core.handle(at(1), Input::BlockFetched(in_c(0)));
    core.handle(at(1), read(1, DISK_C, 50));
    core.handle(at(1), read(2, DISK_D, 50));
    core.handle(at(1), Input::LineLost(DISK_D));
    core.handle(at(1), Input::LineLost(DISK_C));
    reconnect(&mut core, at(2));

    let fetched = core.handle(at(5), Input::BlockFetched(in_c(50)));

    let shortest = at(3);
    assert!(kinds(&fetched).contains(&EventKind::RoundTripMeasured { shortest }));
}

#[test]
fn background_is_held_only_while_it_has_something_to_do() {
    let mut core = Core::new(&[IMAGE_SIZE, BLOCK_SIZE]);
    core.handle(at(0), read(1, DISK_D, 0));
    core.handle(at(0), Input::StartBackground);

    let lost = core.handle(at(1), Input::LineLost(DISK_C));

    assert!(kinds(&lost).contains(&EventKind::BackgroundReleased { held: at(1) }));
}

#[test]
fn block_that_arrives_after_the_cut_is_ignored_and_requested_again() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    core.handle(at(0), Input::StartBackground);
    core.handle(at(0), read(1, DISK_C, 50));
    core.handle(at(0), Input::LineLost(DISK_C));

    let late = [0, 50].map(|number| core.handle(at(0), Input::BlockFetched(in_c(number))));
    let ready = reconnect(&mut core, at(1));

    for (step, number) in late.iter().zip([0, 50]) {
        assert_eq!(step.actions, []);
        assert_eq!(kinds(step), [EventKind::LateBlockIgnored(in_c(number))]);
    }
    assert_eq!(without_timers(&ready), [Action::Fetch(in_c(50))]);
}

#[test]
#[should_panic(expected = "a fetched block was requested")]
fn block_from_an_old_line_after_the_reconnect_is_refused() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    core.handle(at(0), Input::LineLost(DISK_C));
    reconnect(&mut core, at(1));
    core.handle(at(1), Input::BlockFetched(in_c(0)));
}

#[test]
#[should_panic(expected = "nobody asked to connect")]
fn line_cannot_come_back_before_a_connect() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    core.handle(at(0), Input::LineLost(DISK_C));
    core.handle(at(0), Input::LineReady(DISK_C));
}

#[test]
#[should_panic(expected = "nobody asked to connect")]
fn connect_cannot_fail_before_it_started() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    core.handle(at(0), Input::LineLost(DISK_C));
    core.handle(at(0), Input::ConnectFailed(DISK_C));
}
