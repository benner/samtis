use std::num::NonZeroU64;
use std::time::Duration;

use samtis_core::{Action, BLOCK_SIZE, Block, Core, Event, EventKind, ImageId, Input, Step};
use samtis_simulator::{
    Conditions, DelayChange, PlannedRead, Problem, Program, Report, SpeedChange, run_in,
};

const IMAGE: ImageId = ImageId(0);

fn numbered(number: u64) -> Block {
    let image = IMAGE;
    Block { image, number }
}

const DELAY: Duration = Duration::from_millis(40);
const BYTES_PER_SECOND: u64 = 3_000_000;
const FAST_DISK: u64 = 100_000_000;
const SLOW_DISK: u64 = 2_000_000;
const BLOCK_COUNT: u64 = 1_024;

fn conditions(reads: Vec<PlannedRead>) -> Conditions {
    conditions_with(1, reads)
}

fn conditions_with(image_count: u64, reads: Vec<PlannedRead>) -> Conditions {
    Conditions {
        image_sizes: vec![BLOCK_COUNT / image_count * BLOCK_SIZE; image_count as usize],
        delay: DELAY,
        longest_extra_delay: Duration::ZERO,
        bytes_per_second: BYTES_PER_SECOND,
        speed_change: None,
        delay_changes: Vec::new(),
        disk_bytes_per_second: FAST_DISK,
        in_background: true,
        reads,
        crashes: Vec::new(),
        cuts: Vec::new(),
        lost_answers: Vec::new(),
        stalling_blocks: Vec::new(),
        gone_at_a_reconnect: Vec::new(),
        low_space: Vec::new(),
        pauses: Vec::new(),
        speed_limit: None,
        failures: Vec::new(),
        disk_failures: Vec::new(),
        stop: None,
        bad_blocks: Vec::new(),
    }
}

fn scattered_reads(run: u64) -> Vec<PlannedRead> {
    scattered_reads_of(1, run)
}

fn scattered_reads_of(image_count: u64, run: u64) -> Vec<PlannedRead> {
    (1..=100)
        .map(|read| PlannedRead {
            at: Duration::from_millis(read * 150 + run * 13),
            image: ImageId((read % image_count) as usize),
            offset: (run * 97 + read * 611) % (BLOCK_COUNT / image_count) * BLOCK_SIZE,
            length: BLOCK_SIZE,
        })
        .collect()
}

fn waits_for_the_line(report: &Report) -> Vec<Duration> {
    let events = report.events.iter();
    events
        .filter_map(|event| match event.kind {
            EventKind::ReadAnswered { waited, .. } if !waited.line.is_zero() => {
                Some(waited.total())
            }
            _ => None,
        })
        .collect()
}

fn assert_waits_are_short(image_count: u64, disk_bytes_per_second: u64, delay: Duration) {
    let mut waits: Vec<Duration> = (0..10)
        .flat_map(|run| {
            let reads = scattered_reads_of(image_count, run);
            let conditions = Conditions {
                disk_bytes_per_second,
                delay,
                ..conditions_with(image_count, reads)
            };
            waits_for_the_line(&run_in(&conditions, run, &mut Core::new(&[])).unwrap())
        })
        .collect();
    waits.sort_unstable();

    let count = waits.len();
    let (median, slowest_percent) = (waits[count / 2], waits[count * 99 / 100]);
    let longest = waits[count - 1];
    let measured = format!("{count} reads, {median:?}, {slowest_percent:?}, {longest:?}");
    assert!(count >= 500, "{measured}");
    assert!(longest <= delay + Duration::from_secs(1), "{measured}");
}

#[test]
fn piece_under_a_speed_limit_is_a_quarter_of_a_second_long() {
    let conditions = Conditions {
        bytes_per_second: 30_000_000,
        speed_limit: NonZeroU64::new(16 * BLOCK_SIZE),
        ..conditions(Vec::new())
    };

    let report = run_in(&conditions, 1, &mut Core::new(&[])).unwrap();

    let counts = report.events.iter().filter_map(|event| match event.kind {
        EventKind::BackgroundRequested { count, .. } => Some(count),
        _ => None,
    });
    assert_eq!(counts.max(), Some(4));
}

#[test]
fn urgent_read_waits_at_most_one_round_trip_and_a_second() {
    assert_waits_are_short(1, FAST_DISK, DELAY);
}

#[test]
fn urgent_read_waits_no_longer_with_two_images() {
    assert_waits_are_short(2, FAST_DISK, DELAY);
}

#[test]
fn urgent_read_waits_no_longer_with_a_disk_slower_than_the_line() {
    assert_waits_are_short(1, SLOW_DISK, DELAY);
}

#[test]
fn urgent_read_waits_one_long_round_trip_and_a_second() {
    assert_waits_are_short(1, FAST_DISK, Duration::from_millis(400));
}

#[test]
fn read_of_four_blocks_waits_no_longer_than_promised() {
    let mut waits = Vec::new();
    for run in 0..10 {
        let mut reads = scattered_reads(run);
        for read in &mut reads {
            read.at *= 2;
            read.length = 4 * BLOCK_SIZE;
        }
        reads.truncate(60);
        waits.extend(waits_for_the_line(
            &run_in(&conditions(reads), run, &mut Core::new(&[])).unwrap(),
        ));
    }

    let longest = waits.iter().max().unwrap();
    assert!(waits.len() >= 300, "{}", waits.len());
    assert!(*longest <= DELAY + Duration::from_secs(1), "{longest:?}");
}

#[test]
fn waits_are_short_again_after_the_line_got_ten_times_slower() {
    let slower_since = Duration::from_secs(3);
    let reads = |after: Duration| {
        (0..10)
            .map(|read| PlannedRead {
                at: slower_since + after + Duration::from_millis(500 * read),
                image: IMAGE,
                offset: (BLOCK_COUNT - 1 - read) * BLOCK_SIZE,
                length: BLOCK_SIZE,
            })
            .collect()
    };
    let longest_wait = |after| {
        let conditions = Conditions {
            bytes_per_second: 10_000_000,
            speed_change: Some(SpeedChange {
                at: slower_since,
                bytes_per_second: 1_000_000,
            }),
            ..conditions(reads(after))
        };
        let report = run_in(&conditions, 1, &mut Core::new(&[])).unwrap();
        waits_for_the_line(&report).into_iter().max().unwrap()
    };

    let at_once = longest_wait(Duration::ZERO);
    let later = longest_wait(Duration::from_secs(8));

    let promised = DELAY + Duration::from_secs(1);
    assert!(at_once > promised, "{at_once:?}");
    assert!(at_once < Duration::from_secs(6), "{at_once:?}");
    assert!(later <= promised, "{later:?}");
}

#[test]
fn background_gets_up_to_speed_on_a_line_with_a_long_delay() {
    for milliseconds in [200, 400, 600] {
        let conditions = Conditions {
            delay: Duration::from_millis(milliseconds),
            ..conditions(Vec::new())
        };

        let report = run_in(&conditions, 1, &mut Core::new(&[])).unwrap();

        let arrivals: Vec<Duration> = report
            .events
            .iter()
            .filter(|event| matches!(event.kind, EventKind::BlockFetched(_)))
            .map(|event| event.at)
            .collect();
        let second_half = &arrivals[arrivals.len() / 2..];
        let bytes = (second_half.len() as u64 - 1) * BLOCK_SIZE;
        let passed = second_half[second_half.len() - 1] - second_half[0];
        let used = bytes as f64 / BYTES_PER_SECOND as f64 / passed.as_secs_f64();
        assert!(used > 0.9, "{milliseconds} ms: {used}");
    }
}

#[test]
fn background_gets_back_to_speed_after_the_delay_grows() {
    let bytes_per_second = 1_000_000;
    let conditions = Conditions {
        image_sizes: vec![1_800 * BLOCK_SIZE],
        delay: Duration::from_millis(20),
        bytes_per_second,
        delay_changes: vec![DelayChange {
            at: Duration::from_secs(10),
            image: IMAGE,
            delay: Duration::from_secs(1),
        }],
        ..conditions(Vec::new())
    };

    let report = run_in(&conditions, 1, &mut Core::new(&[])).unwrap();

    let (from, until) = (Duration::from_secs(50), Duration::from_secs(110));
    let arrived = report.events.iter().filter(|event| {
        matches!(event.kind, EventKind::BlockFetched(_)) && (from..until).contains(&event.at)
    });
    let bytes = arrived.count() as u64 * BLOCK_SIZE;
    let used = bytes as f64 / bytes_per_second as f64 / (until - from).as_secs_f64();
    assert!(used > 0.9, "{used}");
}

#[test]
fn measuring_the_round_trip_again_costs_little() {
    for (milliseconds, least_used) in [(40, 0.98), (600, 0.95)] {
        let bytes_per_second = 1_000_000;
        let conditions = Conditions {
            image_sizes: vec![1_600 * BLOCK_SIZE],
            delay: Duration::from_millis(milliseconds),
            bytes_per_second,
            ..conditions(Vec::new())
        };

        let report = run_in(&conditions, 1, &mut Core::new(&[])).unwrap();

        let (from, until) = (Duration::from_secs(20), Duration::from_secs(100));
        let mut bytes = 0;
        for event in &report.events {
            if !(from..until).contains(&event.at) {
                continue;
            }
            match event.kind {
                EventKind::BlockFetched(_) => bytes += BLOCK_SIZE,
                EventKind::SpeedMeasured {
                    average_bytes_per_second,
                } => assert!(
                    average_bytes_per_second > bytes_per_second * 9 / 10,
                    "{event:?}"
                ),
                _ => {}
            }
        }
        let used = bytes as f64 / bytes_per_second as f64 / (until - from).as_secs_f64();
        assert!(used > least_used, "{milliseconds} ms: {used}");
    }
}

#[test]
fn background_uses_nearly_the_whole_speed_of_a_slow_disk() {
    let conditions = Conditions {
        disk_bytes_per_second: SLOW_DISK,
        ..conditions(Vec::new())
    };

    let report = run_in(&conditions, 1, &mut Core::new(&[])).unwrap();

    let is_written = |event: &&Event| matches!(event.kind, EventKind::BlockWritten(_));
    let last_block = report.events.iter().rfind(is_written).unwrap();
    let full_speed = Duration::from_micros(BLOCK_COUNT * BLOCK_SIZE * 1_000_000 / SLOW_DISK);
    assert!(last_block.at < full_speed.mul_f64(1.05), "{last_block:?}");
}

#[test]
fn background_uses_nearly_the_whole_line() {
    for image_count in [1, 2] {
        let conditions = conditions_with(image_count, Vec::new());
        let report = run_in(&conditions, 1, &mut Core::new(&[])).unwrap();

        let last_block = report
            .events
            .iter()
            .rfind(|event| matches!(event.kind, EventKind::BlockFetched(_)))
            .unwrap();
        let full_speed =
            Duration::from_micros(BLOCK_COUNT * BLOCK_SIZE * 1_000_000 / BYTES_PER_SECOND);
        assert!(last_block.at < full_speed.mul_f64(1.05), "{last_block:?}");
    }
}

struct Damaged<Damage> {
    core: Core,
    damage: Damage,
}

impl<Damage: FnMut(&mut Step)> Program for Damaged<Damage> {
    fn start(&mut self, image_sizes: &[u64], saved: Vec<Block>) {
        self.core.start(image_sizes, saved);
    }

    fn handle(&mut self, now: Duration, input: Input) -> Step {
        let mut step = self.core.handle(now, input);
        (self.damage)(&mut step);
        step
    }
}

fn problem_with(damage: impl FnMut(&mut Step)) -> Problem {
    problem_in(&conditions(scattered_reads(0)), damage)
}

fn problem_in(conditions: &Conditions, damage: impl FnMut(&mut Step)) -> Problem {
    let core = Core::new(&[]);
    run_in(conditions, 1, &mut Damaged { core, damage })
        .unwrap_err()
        .problem
}

#[test]
fn background_request_while_a_read_waits_is_found() {
    let problem = problem_with(|step| {
        if matches!(step.actions.first(), Some(Action::Fetch(_))) {
            let (first, count) = (numbered(BLOCK_COUNT - 1), 1);
            step.actions
                .push(Action::FetchInBackground { first, count });
        }
    });

    assert_eq!(problem, Problem::BackgroundDuringRead(numbered(1_023)));
}

#[test]
fn background_request_out_of_order_is_found() {
    let problem = problem_with(|step| step.actions.reverse());

    assert_eq!(problem, Problem::BackgroundOutOfOrder(numbered(3)));
}

#[test]
fn second_background_request_of_a_block_is_found() {
    let problem = problem_with(|step| {
        if let Some(action) = step.actions.first().cloned() {
            step.actions.push(action);
        }
    });

    assert_eq!(problem, Problem::FetchedTwice(numbered(0)));
}

#[test]
fn too_much_on_the_way_is_found() {
    let problem = problem_with(|step| {
        let (first, count) = (numbered(0), BLOCK_COUNT);
        step.actions = vec![Action::FetchInBackground { first, count }];
    });

    let largest_window = (BYTES_PER_SECOND * 540 / 1_000).div_ceil(BLOCK_SIZE) + 2;
    assert_eq!(
        problem,
        Problem::TooMuchInBackground(numbered(largest_window))
    );
}

#[test]
fn background_that_stops_early_is_found() {
    let mut has_started = false;
    let problem = problem_in(&conditions(Vec::new()), |step| {
        if has_started {
            step.actions.retain(|action| {
                !matches!(
                    action,
                    Action::FetchInBackground { .. } | Action::Disconnect(_)
                )
            });
            step.events.retain(|event| {
                !matches!(
                    event.kind,
                    EventKind::BackgroundRequested { .. } | EventKind::LineSilent { .. }
                )
            });
        }
        has_started = true;
    });

    assert_eq!(problem, Problem::NeverFetched(numbered(4)));
}

#[test]
fn second_image_before_the_first_is_found() {
    let second_image = Block {
        image: ImageId(1),
        number: 0,
    };
    let problem = problem_in(&conditions_with(2, Vec::new()), |step| {
        if let Some(Action::FetchInBackground { first, .. }) = step.actions.first_mut() {
            *first = second_image;
        }
    });

    assert_eq!(problem, Problem::BackgroundOutOfOrder(second_image));
}

#[test]
fn measured_speed_is_close_to_the_real_one() {
    let report = run_in(&conditions(Vec::new()), 1, &mut Core::new(&[])).unwrap();

    let last_speed = report
        .events
        .iter()
        .rev()
        .find_map(|event| match event.kind {
            EventKind::SpeedMeasured {
                average_bytes_per_second,
            } => Some(average_bytes_per_second),
            _ => None,
        });
    assert!(last_speed.unwrap().abs_diff(BYTES_PER_SECOND) < BYTES_PER_SECOND / 20);
}

#[test]
fn background_request_before_the_urgent_one_is_found() {
    let last_block = numbered(BLOCK_COUNT - 1);
    let problem = problem_with(|step| {
        if matches!(step.actions.first(), Some(Action::Fetch(_))) {
            let (first, count) = (last_block, 1);
            step.actions
                .insert(0, Action::FetchInBackground { first, count });
        }
    });

    assert_eq!(problem, Problem::BackgroundDuringRead(last_block));
}

#[test]
fn background_request_while_a_read_shares_a_block_is_found() {
    let reads = vec![PlannedRead {
        at: Duration::from_millis(1),
        image: IMAGE,
        offset: 0,
        length: 1,
    }];
    let problem = problem_in(&conditions(reads), |step| {
        let is_shared = |event: &Event| matches!(event.kind, EventKind::FetchShared { .. });
        if step.events.iter().any(is_shared) {
            let (first, count) = (numbered(4), 1);
            step.actions
                .push(Action::FetchInBackground { first, count });
        }
    });

    assert_eq!(problem, Problem::BackgroundDuringRead(numbered(4)));
}
