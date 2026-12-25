use std::time::Duration;

use samtis_core::{Action, BLOCK_SIZE, Block, Core, EventKind, ImageId, Input, ReadId, Step};

const BLOCK_COUNT: u64 = 1_000;
const IMAGE_SIZE: u64 = BLOCK_COUNT * BLOCK_SIZE - 5;
const IMAGE: ImageId = ImageId(0);

fn numbered(number: u64) -> Block {
    let image = IMAGE;
    Block { image, number }
}

fn at(milliseconds: u64) -> Duration {
    Duration::from_millis(milliseconds)
}

fn read(block: u64) -> Input {
    Input::ReadArrived {
        image: IMAGE,
        read: ReadId(block),
        offset: block * BLOCK_SIZE,
        length: 1,
    }
}

fn pieces(step: &Step) -> Vec<(u64, u64)> {
    step.actions
        .iter()
        .filter_map(|action| match action {
            Action::FetchInBackground { first, count } => Some((first.number, *count)),
            _ => None,
        })
        .collect()
}

fn kinds(step: Step) -> Vec<EventKind> {
    step.events.into_iter().map(|event| event.kind).collect()
}

fn arrive(core: &mut Core, now: Duration, number: u64) -> Step {
    let mut step = core.handle(now, Input::BlockFetched(numbered(number)));
    let written = core.handle(now, Input::BlockWritten(numbered(number)));
    step.actions.extend(written.actions);
    step.events.extend(written.events);
    step
}

struct SteadyLine {
    core: Core,
    waiting: Vec<u64>,
    now: Duration,
}

impl SteadyLine {
    fn new(core: Core) -> Self {
        let mut line = Self {
            core,
            waiting: Vec::new(),
            now: at(0),
        };
        line.give(Input::StartBackground);
        line
    }

    fn give(&mut self, input: Input) -> Step {
        let step = self.core.handle(self.now, input);
        for (first, count) in pieces(&step) {
            self.waiting.extend(first..first + count);
        }
        step
    }

    fn deliver(&mut self, count: u64, milliseconds_per_block: u64) -> Vec<Step> {
        (0..count)
            .map(|_| {
                self.now += at(milliseconds_per_block);
                let block = self.waiting.remove(0);
                let mut step = self.give(Input::BlockFetched(numbered(block)));
                let written = self.give(Input::BlockWritten(numbered(block)));
                step.actions.extend(written.actions);
                step.events.extend(written.events);
                step
            })
            .collect()
    }
}

#[test]
fn nothing_is_fetched_before_the_background_is_started() {
    let mut core = Core::new(&[IMAGE_SIZE]);

    assert_eq!(core.handle(at(0), Input::Woke), Step::default());
}

#[test]
fn background_starts_small_and_in_order() {
    let mut core = Core::new(&[IMAGE_SIZE]);

    let started = core.handle(at(0), Input::StartBackground);
    let started_again = core.handle(at(1), Input::StartBackground);

    assert_eq!(pieces(&started), [(0, 1), (1, 1), (2, 1), (3, 1)]);
    assert_eq!(started_again, Step::default());
    let requested = [1, 2, 3, 4].map(|blocks_not_written| EventKind::BackgroundRequested {
        first: numbered(blocks_not_written - 1),
        count: 1,
        blocks_not_written,
    });
    assert_eq!(kinds(started), requested);
}

#[test]
fn next_piece_is_requested_when_there_is_room_for_it() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    core.handle(at(0), Input::StartBackground);

    let fetched = core.handle(at(10), Input::BlockFetched(numbered(0)));
    let written = core.handle(at(11), Input::BlockWritten(numbered(0)));

    assert_eq!(pieces(&fetched), []);
    assert_eq!(pieces(&written), [(4, 1)]);
}

#[test]
fn blocks_that_are_here_or_on_the_way_are_skipped() {
    let mut core = Core::resume(&[IMAGE_SIZE], [0, 1, 3, 6].map(numbered));
    core.handle(at(0), read(4));
    arrive(&mut core, at(5), 4);

    let started = core.handle(at(6), Input::StartBackground);
    arrive(&mut core, at(7), 2);
    let later = arrive(&mut core, at(8), 5);

    assert_eq!(pieces(&started), [(2, 1), (5, 1), (7, 1), (8, 1)]);
    assert_eq!(pieces(&later), [(10, 1)]);
}

#[test]
fn half_a_second_and_one_round_trip_of_the_line_are_on_the_way() {
    let mut line = SteadyLine::new(Core::new(&[IMAGE_SIZE]));
    let three_megabytes_per_second = 20;

    let steps = line.deliver(200, three_megabytes_per_second);

    let speeds: Vec<u64> = steps
        .into_iter()
        .flat_map(kinds)
        .filter_map(|kind| match kind {
            EventKind::SpeedMeasured {
                average_bytes_per_second,
            } => Some(average_bytes_per_second),
            _ => None,
        })
        .collect();
    assert_eq!(speeds, [BLOCK_SIZE * 50; 8]);
    assert_eq!(line.waiting.len(), 26);
}

#[test]
fn piece_is_never_larger_than_one_megabyte() {
    let mut line = SteadyLine::new(Core::new(&[IMAGE_SIZE]));

    let steps = line.deliver(700, 1);

    let largest = steps.iter().flat_map(pieces).map(|(_, count)| count).max();
    assert_eq!(largest, Some(16));
}

#[test]
fn window_follows_a_line_that_gets_slower() {
    let mut line = SteadyLine::new(Core::new(&[IMAGE_SIZE]));
    line.deliver(200, 10);
    let fast = line.waiting.len();

    line.deliver(200, 100);

    assert!(fast > 25, "{fast}");
    assert!(line.waiting.len() <= 6, "{}", line.waiting.len());
}

#[test]
fn background_waits_while_a_read_waits_for_the_line() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    core.handle(at(0), Input::StartBackground);

    let arrived = core.handle(at(10), read(900));
    let held = (0..4).map(|block| arrive(&mut core, at(20), block));
    let held: Vec<_> = held.flat_map(|step| pieces(&step)).collect();
    let fetched = arrive(&mut core, at(110), 900);

    assert_eq!(arrived.actions, [Action::Fetch(numbered(900))]);
    assert_eq!(kinds(arrived).last(), Some(&EventKind::BackgroundHeld));
    assert_eq!(held, []);
    assert_eq!(pieces(&fetched), [(4, 1), (5, 1), (6, 1), (7, 1)]);
    assert!(kinds(fetched).contains(&EventKind::BackgroundReleased { held: at(100) }));
}

#[test]
fn read_waits_for_a_block_that_the_background_already_requested() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    core.handle(at(0), Input::StartBackground);

    let arrived = core.handle(at(10), read(3));
    core.handle(at(50), Input::BlockFetched(numbered(3)));
    let written = core.handle(at(51), Input::BlockWritten(numbered(3)));

    assert_eq!(arrived.actions, []);
    assert!(written.actions.contains(&Action::Answer(ReadId(3))));
}

#[test]
fn whole_image_is_fetched_once_and_in_order() {
    let mut line = SteadyLine::new(Core::new(&[IMAGE_SIZE]));
    let mut fetched = Vec::new();

    while let Some(&block) = line.waiting.first() {
        fetched.push(block);
        line.deliver(1, 20);
    }

    assert_eq!(fetched, Vec::from_iter(0..BLOCK_COUNT));
}

#[test]
fn background_with_nothing_left_to_request_is_not_held() {
    let mut core = Core::new(&[3 * BLOCK_SIZE]);
    core.handle(at(0), Input::StartBackground);

    let arrived = core.handle(at(10), read(2));

    assert!(!kinds(arrived).contains(&EventKind::BackgroundHeld));
}

#[test]
fn urgent_blocks_do_not_make_room_for_the_background() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    core.handle(at(0), Input::StartBackground);
    core.handle(at(1), read(900));
    core.handle(at(1), read(901));

    arrive(&mut core, at(50), 900);
    let released = arrive(&mut core, at(51), 901);

    assert_eq!(pieces(&released), []);
}

#[test]
fn time_without_background_requests_does_not_count_for_the_speed() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    core.handle(at(0), Input::StartBackground);
    core.handle(at(10), read(900));
    for block in 0..4 {
        arrive(&mut core, at(100), block);
    }

    let after_pause = arrive(&mut core, at(10_100), 900);
    let next = arrive(&mut core, at(10_200), 4);

    let measured = [after_pause, next]
        .into_iter()
        .flat_map(kinds)
        .any(|kind| matches!(kind, EventKind::SpeedMeasured { .. }));
    assert!(!measured);
}

#[test]
fn short_last_block_counts_with_its_real_size() {
    let mut core = Core::new(&[3 * BLOCK_SIZE + 1]);
    core.handle(at(0), Input::StartBackground);
    for block in 0..3 {
        arrive(&mut core, at(100), block);
    }

    let last = arrive(&mut core, at(1_000), 3);

    let average_bytes_per_second = 3 * BLOCK_SIZE + 1;
    assert!(kinds(last).contains(&EventKind::SpeedMeasured {
        average_bytes_per_second
    }));
}

#[test]
fn blocks_that_wait_for_the_disk_leave_no_room_for_new_ones() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    core.handle(at(0), Input::StartBackground);

    let fetched: Vec<_> = (0..4)
        .flat_map(|block| {
            let step = core.handle(at(10), Input::BlockFetched(numbered(block)));
            pieces(&step)
        })
        .collect();
    let first_written = core.handle(at(900), Input::BlockWritten(numbered(0)));

    assert_eq!(fetched, []);
    assert_eq!(pieces(&first_written), [(4, 1)]);
}

#[test]
fn only_a_shorter_round_trip_is_reported() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    core.handle(at(0), Input::StartBackground);

    let round_trips = [(300, 0), (310, 1), (500, 4), (600, 5)].map(|(milliseconds, block)| {
        let step = arrive(&mut core, at(milliseconds), block);
        kinds(step).into_iter().find_map(|kind| match kind {
            EventKind::RoundTripMeasured { shortest } => Some(shortest),
            _ => None,
        })
    });

    assert_eq!(round_trips, [Some(at(300)), None, Some(at(200)), None]);
}

#[test]
fn part_of_a_block_still_makes_the_window_one_block_larger() {
    let mut line = SteadyLine::new(Core::new(&[IMAGE_SIZE]));
    let blocks_in_the_window = 570.0 / 70.0;
    line.deliver(200, 70);

    let most_on_the_way = (0..4)
        .map(|_| {
            line.deliver(1, 70);
            line.waiting.len()
        })
        .max();

    assert_eq!(
        most_on_the_way,
        Some(f64::ceil(blocks_in_the_window) as usize)
    );
}

#[test]
fn urgent_blocks_count_for_the_speed() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    core.handle(at(0), Input::StartBackground);
    core.handle(at(0), read(900));
    core.handle(at(250), Input::BlockFetched(numbered(900)));

    let step = core.handle(at(500), Input::BlockFetched(numbered(0)));

    let average_bytes_per_second = 4 * BLOCK_SIZE;
    assert!(kinds(step).contains(&EventKind::SpeedMeasured {
        average_bytes_per_second
    }));
}

#[test]
fn round_trip_is_measured_again_on_an_empty_line_after_thirty_seconds() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    core.handle(at(0), Input::StartBackground);
    core.handle(at(20), Input::BlockFetched(numbered(0)));
    let before = core.handle(at(30_019), Input::BlockWritten(numbered(0)));
    for number in 1..=4 {
        core.handle(at(30_020), Input::BlockFetched(numbered(number)));
    }

    let written: Vec<usize> = (1..=4)
        .map(|number| {
            let step = core.handle(at(30_020), Input::BlockWritten(numbered(number)));
            step.actions
                .iter()
                .filter(|action| matches!(action, Action::FetchInBackground { .. }))
                .count()
        })
        .collect();
    let fetched = core.handle(at(31_020), Input::BlockFetched(numbered(5)));

    let shortest = Duration::from_secs(1);
    assert_eq!(before.actions.len(), 2);
    assert_eq!(written, [0, 0, 0, 4]);
    assert!(kinds(fetched).contains(&EventKind::RoundTripMeasured { shortest }));
}
