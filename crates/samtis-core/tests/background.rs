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
        line.give(Input::BackgroundStarted);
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
                self.give(Input::BlockFetched(numbered(block)))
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

    let started = core.handle(at(0), Input::BackgroundStarted);
    let started_again = core.handle(at(1), Input::BackgroundStarted);

    assert_eq!(pieces(&started), [(0, 2), (2, 2)]);
    assert_eq!(started_again, Step::default());
    assert_eq!(
        kinds(started),
        [
            EventKind::BackgroundRequested {
                first: numbered(0),
                count: 2,
                in_flight: 2
            },
            EventKind::BackgroundRequested {
                first: numbered(2),
                count: 2,
                in_flight: 4
            },
        ]
    );
}

#[test]
fn next_piece_is_requested_when_there_is_room_for_it() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    core.handle(at(0), Input::BackgroundStarted);

    let first = core.handle(at(10), Input::BlockFetched(numbered(0)));
    let second = core.handle(at(20), Input::BlockFetched(numbered(1)));

    assert_eq!(pieces(&first), []);
    assert_eq!(pieces(&second), [(4, 2)]);
}

#[test]
fn blocks_that_are_here_or_on_the_way_are_skipped() {
    let mut core = Core::resume(&[IMAGE_SIZE], [0, 1, 3, 6].map(numbered));
    core.handle(at(0), read(4));
    core.handle(at(5), Input::BlockFetched(numbered(4)));

    let started = core.handle(at(6), Input::BackgroundStarted);
    core.handle(at(7), Input::BlockFetched(numbered(2)));
    let later = core.handle(at(8), Input::BlockFetched(numbered(5)));

    assert_eq!(pieces(&started), [(2, 1), (5, 1), (7, 2)]);
    assert_eq!(pieces(&later), [(9, 2)]);
}

#[test]
fn half_a_second_of_the_line_is_on_the_way() {
    let mut line = SteadyLine::new(Core::new(&[IMAGE_SIZE]));
    let three_megabytes_per_second = 20;

    let steps = line.deliver(200, three_megabytes_per_second);

    let speeds: Vec<u64> = steps
        .into_iter()
        .flat_map(kinds)
        .filter_map(|kind| match kind {
            EventKind::SpeedMeasured { bytes_per_second } => Some(bytes_per_second),
            _ => None,
        })
        .collect();
    assert_eq!(speeds, [BLOCK_SIZE * 50; 8]);
    assert!(
        (14..=25).contains(&line.waiting.len()),
        "{}",
        line.waiting.len()
    );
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
    assert!(line.waiting.len() <= 5, "{}", line.waiting.len());
}

#[test]
fn background_waits_while_a_read_waits_for_the_line() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    core.handle(at(0), Input::BackgroundStarted);

    let arrived = core.handle(at(10), read(900));
    let held = (0..4).map(|block| core.handle(at(20), Input::BlockFetched(numbered(block))));
    let held: Vec<_> = held.flat_map(|step| pieces(&step)).collect();
    let fetched = core.handle(at(110), Input::BlockFetched(numbered(900)));

    assert_eq!(arrived.actions, [Action::Fetch(numbered(900))]);
    assert_eq!(kinds(arrived).last(), Some(&EventKind::BackgroundHeld));
    assert_eq!(held, []);
    assert_eq!(pieces(&fetched), [(4, 2), (6, 2)]);
    assert!(kinds(fetched).contains(&EventKind::BackgroundReleased { held: at(100) }));
}

#[test]
fn read_waits_for_a_block_that_the_background_already_requested() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    core.handle(at(0), Input::BackgroundStarted);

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
    core.handle(at(0), Input::BackgroundStarted);

    let arrived = core.handle(at(10), read(2));

    assert!(!kinds(arrived).contains(&EventKind::BackgroundHeld));
}

#[test]
fn urgent_blocks_do_not_make_room_for_the_background() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    core.handle(at(0), Input::BackgroundStarted);
    core.handle(at(1), read(900));
    core.handle(at(1), read(901));

    core.handle(at(50), Input::BlockFetched(numbered(900)));
    let released = core.handle(at(51), Input::BlockFetched(numbered(901)));

    assert_eq!(pieces(&released), []);
}

#[test]
fn time_without_background_requests_does_not_count_for_the_speed() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    core.handle(at(0), Input::BackgroundStarted);
    core.handle(at(10), read(900));
    for block in 0..4 {
        core.handle(at(100), Input::BlockFetched(numbered(block)));
    }

    let after_pause = core.handle(at(10_100), Input::BlockFetched(numbered(900)));
    let next = core.handle(at(10_200), Input::BlockFetched(numbered(4)));

    let measured = [after_pause, next]
        .into_iter()
        .flat_map(kinds)
        .any(|kind| matches!(kind, EventKind::SpeedMeasured { .. }));
    assert!(!measured);
}

#[test]
fn short_last_block_counts_with_its_real_size() {
    let mut core = Core::new(&[3 * BLOCK_SIZE + 1]);
    core.handle(at(0), Input::BackgroundStarted);
    for block in 0..3 {
        core.handle(at(100), Input::BlockFetched(numbered(block)));
    }

    let last = core.handle(at(1_000), Input::BlockFetched(numbered(3)));

    let bytes_per_second = 3 * BLOCK_SIZE + 1;
    assert!(kinds(last).contains(&EventKind::SpeedMeasured { bytes_per_second }));
}
