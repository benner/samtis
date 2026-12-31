use std::collections::BTreeSet;
use std::time::Duration;

use samtis_core::{
    Action, BLOCK_SIZE, Block, Core, Event, EventKind, ImageId, Input, ReadId, Step,
};
use samtis_simulator::{BadBlock, Conditions, PlannedRead, Problem, Program, Report, run_in};

const IMAGE: ImageId = ImageId(0);
const BLOCK_COUNT: u64 = 100;
const BAD: Block = Block {
    image: IMAGE,
    number: 50,
};

fn conditions(bad_answers: u32, in_background: bool, reads_at: &[u64]) -> Conditions {
    let reads = reads_at.iter().map(|&at| PlannedRead {
        at: Duration::from_millis(at),
        image: IMAGE,
        offset: BAD.number * BLOCK_SIZE,
        length: BLOCK_SIZE,
    });
    Conditions {
        image_sizes: vec![BLOCK_COUNT * BLOCK_SIZE],
        delay: Duration::from_millis(40),
        longest_extra_delay: Duration::ZERO,
        bytes_per_second: 3_000_000,
        speed_change: None,
        delay_changes: Vec::new(),
        disk_bytes_per_second: 100_000_000,
        in_background,
        reads: reads.collect(),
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
        bad_blocks: vec![BadBlock {
            block: BAD,
            bad_answers,
        }],
    }
}

fn count(report: &Report, wanted: fn(&EventKind) -> bool) -> usize {
    let kinds = report.events.iter().map(|event| event.kind);
    kinds.filter(wanted).count()
}

struct Damaged<Damage> {
    core: Core,
    damage: Damage,
}

impl<Damage: FnMut(Input, &mut Step)> Program for Damaged<Damage> {
    fn start(&mut self, image_sizes: &[u64], saved: Vec<Block>) {
        self.core.start(image_sizes, saved);
    }

    fn handle(&mut self, now: Duration, input: Input) -> Step {
        let mut step = self.core.handle(now, input);
        (self.damage)(input, &mut step);
        step
    }
}

fn problem_with(damage: impl FnMut(Input, &mut Step)) -> Problem {
    let core = Core::new(&[]);
    let mut program = Damaged { core, damage };
    let result = run_in(&conditions(3, false, &[0]), 1, &mut program);
    result.unwrap_err().problem
}

fn hide_fetches(step: &mut Step) {
    step.actions
        .retain(|action| !matches!(action, Action::Fetch(_)));
    step.events
        .retain(|event| !matches!(event.kind, EventKind::FetchRequested { .. }));
}

#[test]
fn background_gets_everything_except_the_bad_block() {
    let report = run_in(&conditions(u32::MAX, true, &[]), 1, &mut Core::new(&[])).unwrap();

    let written = report.events.iter().filter_map(|event| match event.kind {
        EventKind::BlockWritten(block) => Some(block),
        _ => None,
    });
    let written: BTreeSet<Block> = written.collect();
    assert_eq!(written.len() as u64, BLOCK_COUNT - 1);
    assert!(!written.contains(&BAD));
}

#[test]
fn later_read_gets_a_block_that_became_readable() {
    let conditions = conditions(3, true, &[0, 20_000]);
    let report = run_in(&conditions, 1, &mut Core::new(&[])).unwrap();

    let failed = count(&report, |kind| matches!(kind, EventKind::ReadFailed { .. }));
    let answered = count(&report, |kind| {
        matches!(kind, EventKind::ReadAnswered { .. })
    });
    assert_eq!((failed, answered), (1, 1));
}

#[test]
fn bad_answer_that_is_not_requested_again_is_found() {
    let problem = problem_with(|input, step| {
        if matches!(input, Input::BlockRejected(_)) {
            hide_fetches(step);
        }
    });

    assert_eq!(problem, Problem::NotRetried(BAD));
}

#[test]
fn block_that_is_not_requested_after_the_pause_is_found() {
    let problem = problem_with(|input, step| {
        if input == Input::Woke {
            hide_fetches(step);
        }
    });

    assert_eq!(problem, Problem::NotRetried(BAD));
}

#[test]
fn retry_without_a_pause_is_found() {
    let mut bad_answers = 0;
    let problem = problem_with(|input, step| {
        bad_answers += u32::from(matches!(input, Input::BlockRejected(_)));
        if bad_answers == 2 {
            step.actions.push(Action::Fetch(BAD));
        }
    });

    assert_eq!(problem, Problem::RetriedTooEarly(BAD));
}

#[test]
fn read_that_does_not_fail_with_its_block_is_found() {
    let problem = problem_with(|_, step| {
        step.actions
            .retain(|action| !matches!(action, Action::Fail(_)));
        step.events
            .retain(|event| !matches!(event.kind, EventKind::ReadFailed { .. }));
    });

    assert_eq!(problem, Problem::WaitedTooLong(ReadId(0)));
}

#[test]
fn rejected_block_that_was_never_reported_is_found() {
    let problem = problem_with(|_, step| {
        step.events
            .retain(|event| !matches!(event.kind, EventKind::FetchRequested { .. }));
    });

    assert_eq!(problem, Problem::FetchNotReported(BAD));
}

#[test]
fn many_bad_blocks_do_not_slow_down_the_background() {
    let bad_blocks = (500..1_500).filter(|number| number % 10 != 0);
    let bad_blocks = bad_blocks.map(|number| BadBlock {
        block: Block {
            image: IMAGE,
            number,
        },
        bad_answers: u32::MAX,
    });
    let conditions = Conditions {
        image_sizes: vec![2_000 * BLOCK_SIZE],
        delay: Duration::from_millis(600),
        bytes_per_second: 10_000_000,
        bad_blocks: bad_blocks.collect(),
        ..conditions(0, true, &[])
    };
    let report = run_in(&conditions, 1, &mut Core::new(&[])).unwrap();

    let is_fetched = |event: &&Event| matches!(event.kind, EventKind::BlockFetched(_));
    let last = report.events.iter().rfind(is_fetched).unwrap().at;
    assert!(last < Duration::from_secs(40), "{last:?}");
}

#[test]
fn round_trip_of_an_unreadable_block_may_be_measured_again_every_thirty_seconds() {
    let conditions = conditions(u32::MAX, true, &[40_000, 60_000, 72_000, 85_000]);
    let report = run_in(&conditions, 1, &mut Core::new(&[])).unwrap();

    let is_late = |event: &&Event| event.at > Duration::from_secs(50);
    let is_round_trip = |event: &&Event| matches!(event.kind, EventKind::RoundTripMeasured { .. });
    let measured = report.events.iter().filter(is_late).filter(is_round_trip);
    assert_eq!(measured.count(), 2);
}
