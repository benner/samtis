use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use samtis_core::{
    Action, BLOCK_SIZE, Block, Core, Event, EventKind, ImageId, Input, ReadId, Step,
};
use samtis_simulator::{
    Conditions, Crash, Cut, PlannedRead, Problem, Program, Report, run_in, run_with,
};

const DISK_C: ImageId = ImageId(0);
const DISK_D: ImageId = ImageId(1);
const BLOCK_COUNT: u64 = 100;

fn milliseconds(count: u64) -> Duration {
    Duration::from_millis(count)
}

fn conditions(cuts: &[(u64, u64)]) -> Conditions {
    let cuts = cuts.iter().map(|&(at, lasts)| Cut {
        at: milliseconds(at),
        image: DISK_C,
        lasts: milliseconds(lasts),
        is_silent: false,
    });
    Conditions {
        image_sizes: vec![BLOCK_COUNT * BLOCK_SIZE; 2],
        delay: milliseconds(40),
        longest_extra_delay: Duration::ZERO,
        bytes_per_second: 3_000_000,
        speed_change: None,
        delay_changes: Vec::new(),
        disk_bytes_per_second: 100_000_000,
        in_background: true,
        reads: Vec::new(),
        crashes: Vec::new(),
        cuts: cuts.collect(),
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

fn read(at: u64, image: ImageId, number: u64) -> PlannedRead {
    PlannedRead {
        at: milliseconds(at),
        image,
        offset: number * BLOCK_SIZE,
        length: BLOCK_SIZE,
    }
}

fn kinds(report: &Report) -> impl Iterator<Item = EventKind> {
    report.events.iter().map(|event| event.kind)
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
    let result = run_in(&conditions(&[(500, 5_000)]), 1, &mut program);
    result.unwrap_err().problem
}

#[test]
fn every_block_arrives_once_although_the_line_is_cut_twice() {
    let cuts = [(500, 5_000), (9_000, 0)];
    let report = run_in(&conditions(&cuts), 1, &mut Core::new(&[])).unwrap();

    let mut arrived = BTreeMap::new();
    for kind in kinds(&report) {
        if let EventKind::BlockFetched(block) = kind {
            *arrived.entry(block).or_insert(0) += 1;
        }
    }
    let lost_blocks: Vec<u64> = kinds(&report)
        .filter_map(|kind| match kind {
            EventKind::LineLost { blocks, .. } => Some(blocks),
            _ => None,
        })
        .collect();
    assert_eq!(arrived.len() as u64, 2 * BLOCK_COUNT);
    assert!(arrived.values().all(|&count| count == 1));
    assert!(lost_blocks.iter().all(|&blocks| blocks > 0));
    assert_eq!(lost_blocks.len(), 2);
}

#[test]
fn read_waits_for_the_line_and_goes_first_when_it_is_back() {
    let conditions = Conditions {
        reads: vec![read(1_000, DISK_C, 90), read(1_000, DISK_D, 90)],
        ..conditions(&[(500, 5_000)])
    };
    let report = run_in(&conditions, 1, &mut Core::new(&[])).unwrap();

    let waited = |wanted| {
        kinds(&report).find_map(|kind| match kind {
            EventKind::ReadAnswered { image, waited, .. } if image == wanted => Some(waited.line),
            _ => None,
        })
    };
    assert!(waited(DISK_D).unwrap() < milliseconds(1_040));
    let connected = milliseconds(500 + 1_000 + 2_000 + 4_000 + 3 * 40);
    let longest = connected - milliseconds(1_000) + milliseconds(1_040);
    assert!(waited(DISK_C).unwrap() < longest);
}

#[test]
fn cut_while_connecting_is_a_failed_try() {
    let report = run_in(&conditions(&[(500, 0), (1_520, 0)]), 1, &mut Core::new(&[])).unwrap();

    let (image, pause) = (DISK_C, milliseconds(2_000));
    let failed = EventKind::ConnectFailed { image, pause };
    let restored = EventKind::LineRestored {
        image,
        lost_for: milliseconds(1_020 + 2_000 + 40),
        attempts: 2,
    };
    assert_eq!(kinds(&report).filter(|&kind| kind == failed).count(), 1);
    assert_eq!(kinds(&report).filter(|&kind| kind == restored).count(), 1);
}

#[test]
fn line_is_still_lost_after_a_restart() {
    let conditions = Conditions {
        crashes: vec![(milliseconds(2_000), Crash::Kill)],
        ..conditions(&[(500, 10_000)])
    };
    let report = run_in(&conditions, 1, &mut Core::new(&[])).unwrap();

    let is_lost = |kind: &EventKind| matches!(kind, EventKind::LineLost { .. });
    let is_restored = |kind: &EventKind| matches!(kind, EventKind::LineRestored { .. });
    assert_eq!(kinds(&report).filter(is_lost).count(), 2);
    assert_eq!(kinds(&report).filter(is_restored).count(), 1);
}

#[test]
fn request_on_a_lost_line_is_found() {
    let first = Block {
        image: DISK_C,
        number: 90,
    };
    for request in [
        Action::Fetch(first),
        Action::FetchInBackground { first, count: 1 },
    ] {
        let problem = problem_with(|input, step| {
            if matches!(input, Input::LineLost(_)) {
                step.actions.push(request.clone());
            }
        });
        assert_eq!(problem, Problem::FetchedWithoutLine(first));
    }
}

#[test]
fn shared_block_that_nobody_else_wants_is_found() {
    let conditions = Conditions {
        reads: vec![read(600, DISK_C, 90)],
        ..conditions(&[(500, 5_000)])
    };
    let shared = EventKind::FetchShared {
        block: Block {
            image: DISK_C,
            number: 90,
        },
        read: ReadId(0),
    };
    let core = Core::new(&[]);
    let damage = |input, step: &mut Step| {
        if matches!(input, Input::ReadArrived { .. }) {
            let at = step.events[0].at;
            step.events.push(Event { at, kind: shared });
        }
    };
    let failure = run_in(&conditions, 1, &mut Damaged { core, damage }).unwrap_err();

    assert_eq!(failure.problem, Problem::WrongEvent(shared));
}

#[test]
fn late_block_that_is_written_is_found() {
    let mut late = None;
    let problem = problem_with(|_, step| {
        for event in &step.events {
            if let EventKind::LateBlockIgnored(block) = event.kind {
                step.actions.push(Action::Write(block));
                late = late.or(Some(block));
            }
        }
    });
    assert_eq!(problem, Problem::WrittenWithoutFetch(late.unwrap()));
}

fn long_cut() -> Conditions {
    Conditions {
        in_background: false,
        reads: vec![read(1_000, DISK_C, 90)],
        ..conditions(&[(500, 200_000)])
    }
}

struct Patient(Core);

impl Program for Patient {
    fn start(&mut self, image_sizes: &[u64], saved: Vec<Block>) {
        self.0 = Core::resume(image_sizes, saved).wait_for_lost_lines();
    }

    fn handle(&mut self, now: Duration, input: Input) -> Step {
        self.0.handle(now, input)
    }

    fn waits_for_lost_lines(&self) -> bool {
        true
    }
}

#[test]
fn read_fails_after_a_minute_or_waits_for_good() {
    let answers = |program: &mut dyn Program| {
        let report = run_in(&long_cut(), 1, program).unwrap();
        let is_failed = |kind: &EventKind| matches!(kind, EventKind::ReadFailed { .. });
        let is_answered = |kind: &EventKind| matches!(kind, EventKind::ReadAnswered { .. });
        (
            kinds(&report).filter(is_failed).count(),
            kinds(&report).filter(is_answered).count(),
        )
    };

    assert_eq!(answers(&mut Core::new(&[])), (1, 0));
    assert_eq!(answers(&mut Patient(Core::new(&[]))), (0, 1));
}

#[test]
fn seeds_pass_when_reads_wait_for_good() {
    for seed in 0..200 {
        run_with(seed, &mut Patient(Core::new(&[]))).unwrap();
    }
}

#[test]
fn read_that_fails_at_a_wrong_time_is_found() {
    let core = Core::new(&[]);
    let damage = |_, step: &mut Step| {
        step.actions
            .retain(|action| !matches!(action, Action::Fail(_)));
        step.events
            .retain(|event| !matches!(event.kind, EventKind::ReadFailed { .. }));
    };
    let never = run_in(&long_cut(), 1, &mut Damaged { core, damage }).unwrap_err();

    let core = Core::new(&[]);
    let early = |input, step: &mut Step| {
        if matches!(input, Input::ReadArrived { .. }) {
            step.actions.push(Action::Fail(ReadId(0)));
        }
    };
    let mut program = Damaged {
        core,
        damage: early,
    };
    let early = run_in(&long_cut(), 1, &mut program).unwrap_err();

    assert_eq!(never.at, milliseconds(61_000));
    assert_eq!(never.problem, Problem::WaitedTooLong(ReadId(0)));
    assert_eq!(early.problem, Problem::FailedTooEarly(ReadId(0)));
}

#[test]
fn failed_read_that_is_reported_as_answered_is_found() {
    let core = Core::new(&[]);
    let damage = |_, step: &mut Step| {
        for event in &mut step.events {
            if let EventKind::ReadFailed {
                image,
                read,
                waited,
            } = event.kind
            {
                event.kind = EventKind::ReadAnswered {
                    image,
                    read,
                    waited,
                };
            }
        }
    };
    let failure = run_in(&long_cut(), 1, &mut Damaged { core, damage }).unwrap_err();

    assert_eq!(failure.problem, Problem::UnexpectedAnswer(ReadId(0)));
}

fn silent_cut() -> Conditions {
    let mut conditions = conditions(&[(500, 5_000)]);
    conditions.cuts[0].is_silent = true;
    conditions
}

#[test]
fn silent_line_is_noticed_and_connected_again() {
    let report = run_in(&silent_cut(), 1, &mut Core::new(&[])).unwrap();

    let silences: Vec<Duration> = kinds(&report)
        .filter_map(|kind| match kind {
            EventKind::LineSilent { silent_for, .. } => Some(silent_for),
            _ => None,
        })
        .collect();
    assert_eq!(silences, [milliseconds(15_000)]);
}

#[test]
fn silent_line_that_nobody_notices_is_found() {
    for reads in [vec![], vec![read(30_000, DISK_D, 90)]] {
        let conditions = Conditions {
            reads,
            ..silent_cut()
        };
        let core = Core::new(&[]);
        let damage = |_, step: &mut Step| {
            step.actions
                .retain(|action| !matches!(action, Action::Disconnect(_)));
            step.events
                .retain(|event| !matches!(event.kind, EventKind::LineSilent { .. }));
        };
        let failure = run_in(&conditions, 1, &mut Damaged { core, damage }).unwrap_err();

        assert_eq!(failure.problem, Problem::SilentTooLong(DISK_C));
    }
}

#[test]
fn disconnect_of_a_working_line_is_found() {
    let problem = problem_with(|input, step| {
        if matches!(input, Input::BlockFetched(_)) {
            step.actions.push(Action::Disconnect(DISK_C));
        }
    });
    assert_eq!(problem, Problem::DisconnectedTooEarly(DISK_C));
}

fn failing_image() -> Conditions {
    Conditions {
        failures: vec![(milliseconds(600), DISK_C)],
        reads: vec![read(550, DISK_C, 90), read(2_000, DISK_C, 91)],
        crashes: vec![(milliseconds(1_500), Crash::Kill)],
        ..conditions(&[(500, 5_000)])
    }
}

#[test]
fn failed_image_stays_failed_and_the_other_one_is_completed() {
    let report = run_in(&failing_image(), 1, &mut Core::new(&[])).unwrap();

    let blocks_of_d = kinds(&report).filter_map(|kind| match kind {
        EventKind::BlockWritten(block) if block.image == DISK_D => Some(block),
        _ => None,
    });
    let count = |wanted: fn(&EventKind) -> bool| kinds(&report).filter(wanted).count();
    assert_eq!(
        blocks_of_d.collect::<BTreeSet<_>>().len() as u64,
        BLOCK_COUNT
    );
    assert_eq!(
        count(|kind| matches!(kind, EventKind::ImageFailed { .. })),
        2
    );
    assert_eq!(
        count(|kind| matches!(kind, EventKind::ReadFailed { .. })),
        2
    );
}

#[test]
fn read_of_a_failed_image_that_does_not_fail_at_once_is_found() {
    let core = Core::new(&[]);
    let damage = |_, step: &mut Step| {
        step.actions
            .retain(|action| !matches!(action, Action::Fail(_)));
        step.events
            .retain(|event| !matches!(event.kind, EventKind::ReadFailed { .. }));
    };
    let failure = run_in(&failing_image(), 1, &mut Damaged { core, damage }).unwrap_err();

    assert_eq!(failure.at, milliseconds(600));
    assert_eq!(failure.problem, Problem::WaitedTooLong(ReadId(0)));
}

#[test]
fn second_connect_is_found() {
    let problem = problem_with(|_, step| {
        if step.actions.contains(&Action::Connect(DISK_C)) {
            step.actions.push(Action::Connect(DISK_C));
        }
    });
    assert_eq!(problem, Problem::UnexpectedConnect(DISK_C));
}

#[test]
fn connect_without_a_pause_is_found() {
    let started = EventKind::ConnectStarted {
        image: DISK_C,
        attempt: 1,
    };
    let problem = problem_with(|input, step| {
        if matches!(input, Input::LineLost(_)) {
            step.actions.push(Action::Connect(DISK_C));
            let at = step.events[0].at;
            step.events.push(Event { at, kind: started });
        }
    });
    assert_eq!(problem, Problem::WrongEvent(started));
}

#[test]
fn core_that_never_connects_again_is_found() {
    let problem = problem_with(|_, step| {
        step.actions
            .retain(|action| !matches!(action, Action::Connect(_)));
        step.events
            .retain(|event| !matches!(event.kind, EventKind::ConnectStarted { .. }));
    });
    assert_eq!(problem, Problem::NeverConnected(DISK_C));
}

#[test]
fn request_that_is_not_reported_before_a_cut_is_found() {
    let conditions = Conditions {
        in_background: false,
        reads: vec![read(490, DISK_C, 90)],
        ..conditions(&[(500, 5_000)])
    };
    let core = Core::new(&[]);
    let damage = |_, step: &mut Step| {
        step.events
            .retain(|event| !matches!(event.kind, EventKind::FetchRequested { .. }));
    };
    let failure = run_in(&conditions, 1, &mut Damaged { core, damage }).unwrap_err();

    let hidden = Block {
        image: DISK_C,
        number: 90,
    };
    assert_eq!(failure.at, milliseconds(500));
    assert_eq!(failure.problem, Problem::FetchNotReported(hidden));
}

#[test]
fn wrong_and_missing_events_about_the_line_are_found() {
    let changes: [fn(&mut EventKind) -> bool; 5] = [
        |kind| match kind {
            EventKind::LineLost { blocks, .. } => {
                *blocks += 1;
                true
            }
            _ => false,
        },
        |kind| match kind {
            EventKind::ConnectStarted { attempt, .. } => {
                *attempt += 1;
                true
            }
            _ => false,
        },
        |kind| match kind {
            EventKind::ConnectFailed { pause, .. } => {
                *pause *= 2;
                true
            }
            _ => false,
        },
        |kind| match kind {
            EventKind::LineRestored { lost_for, .. } => {
                *lost_for *= 2;
                true
            }
            _ => false,
        },
        |kind| match kind {
            EventKind::LineRestored { attempts, .. } => {
                *attempts += 1;
                true
            }
            _ => false,
        },
    ];
    for change in changes {
        let mut changed = None;
        let wrong = problem_with(|_, step| {
            for event in &mut step.events {
                if changed.is_none() && change(&mut event.kind) {
                    changed = Some(event.kind);
                }
            }
        });
        assert_eq!(wrong, Problem::WrongEvent(changed.unwrap()));

        let mut missing = None;
        let hidden = problem_with(|_, step| {
            step.events.retain(|event| {
                let is_hidden = change(&mut event.kind.clone());
                missing = missing.or(is_hidden.then_some(event.kind));
                !is_hidden
            });
        });
        assert_eq!(hidden, Problem::EventMissing(missing.unwrap()));
    }
}

struct Listener {
    core: Core,
    late: Vec<Input>,
}

impl Program for Listener {
    fn start(&mut self, image_sizes: &[u64], saved: Vec<Block>) {
        self.core.start(image_sizes, saved);
    }

    fn handle(&mut self, now: Duration, input: Input) -> Step {
        let step = self.core.handle(now, input);
        let is_late = |event: &Event| matches!(event.kind, EventKind::LateLineMessageIgnored(_));
        self.late
            .extend(step.events.iter().any(is_late).then_some(input));
        step
    }
}

fn late_messages(conditions: &Conditions) -> Vec<Input> {
    let (core, late) = (Core::new(&[]), Vec::new());
    let mut listener = Listener { core, late };
    run_in(conditions, 1, &mut listener).unwrap();
    listener.late
}

#[test]
fn every_message_about_the_line_can_arrive_after_the_image_failed() {
    let failing_at = |at: &[Duration], conditions: Conditions| Conditions {
        failures: at.iter().map(|&at| (at, DISK_C)).collect(),
        ..conditions
    };
    let while_connecting = [milliseconds(1_520)];
    let mut silent = conditions(&[(500, 0)]);
    silent.cuts[0].is_silent = true;
    let report = run_in(&silent, 1, &mut Core::new(&[])).unwrap();
    let is_silent = |event: &&Event| matches!(event.kind, EventKind::LineSilent { .. });
    let disconnected = report.events.iter().find(is_silent).unwrap().at;
    let while_closing = [disconnected + Duration::from_micros(1)];
    let twice = [milliseconds(600), milliseconds(700)];

    for (late, conditions) in [
        (
            Input::ConnectFailed(DISK_C),
            failing_at(&while_connecting, conditions(&[(500, 5_000)])),
        ),
        (
            Input::LineReady(DISK_C),
            failing_at(&while_connecting, conditions(&[(500, 0)])),
        ),
        (Input::LineLost(DISK_C), failing_at(&while_closing, silent)),
        (
            Input::ImageFailed(DISK_C),
            failing_at(&twice, conditions(&[])),
        ),
    ] {
        assert_eq!(late_messages(&conditions), [late]);
    }
}

fn lost_answer_among_other_reads() -> Conditions {
    let others = (1..=60).map(|number| read(number * 1_000, DISK_C, number));
    Conditions {
        in_background: false,
        reads: [read(0, DISK_C, 90)].into_iter().chain(others).collect(),
        lost_answers: vec![Block {
            image: DISK_C,
            number: 90,
        }],
        ..conditions(&[])
    }
}

#[test]
fn read_whose_answer_got_lost_is_answered_by_a_new_line() {
    let conditions = lost_answer_among_other_reads();
    let report = run_in(&conditions, 1, &mut Core::new(&[])).unwrap();

    let is_failed = |kind: &EventKind| matches!(kind, EventKind::ReadFailed { .. });
    let waited = kinds(&report).find_map(|kind| match kind {
        EventKind::ReadAnswered {
            read: ReadId(0),
            waited,
            ..
        } => Some(waited.line),
        _ => None,
    });
    let waited = waited.unwrap();
    assert!(!kinds(&report).any(|kind| is_failed(&kind)));
    assert!(waited > Duration::from_secs(30), "{waited:?}");
    assert!(waited < Duration::from_secs(33), "{waited:?}");
}

#[test]
fn very_slow_line_is_kept_and_no_block_is_given_up() {
    let conditions = Conditions {
        image_sizes: vec![6 * BLOCK_SIZE; 2],
        bytes_per_second: 3_000,
        reads: vec![read(1_000, DISK_C, 4)],
        ..conditions(&[])
    };

    let report = run_in(&conditions, 1, &mut Core::new(&[])).unwrap();

    let is_trouble = |kind: &EventKind| {
        matches!(
            kind,
            EventKind::LineSilent { .. }
                | EventKind::LineLost { .. }
                | EventKind::BlockSuspected { .. }
                | EventKind::BlockUnreadable(_)
        )
    };
    assert_eq!(kinds(&report).find(is_trouble), None);
    let is_written = |kind: &EventKind| matches!(kind, EventKind::BlockWritten(_));
    assert_eq!(kinds(&report).filter(is_written).count(), 12);
}

#[test]
fn only_the_block_that_stalls_the_server_stays_missing() {
    for (stalls, tries, is_missing) in [(2, 1, false), (5, 3, false), (100, 6, true)] {
        let stalling = Block {
            image: DISK_C,
            number: 50,
        };
        let conditions = Conditions {
            stalling_blocks: vec![(stalling, stalls)],
            ..conditions(&[])
        };
        let report = run_in(&conditions, 1, &mut Core::new(&[])).unwrap();

        let fetched: BTreeSet<Block> = kinds(&report)
            .filter_map(|kind| match kind {
                EventKind::BlockFetched(block) => Some(block),
                _ => None,
            })
            .collect();
        let suspicions: Vec<Block> = kinds(&report)
            .filter_map(|kind| match kind {
                EventKind::BlockSuspected { block, .. } => Some(block),
                _ => None,
            })
            .collect();
        assert_eq!(fetched.contains(&stalling), !is_missing);
        assert_eq!(
            fetched.len() as u64,
            2 * BLOCK_COUNT - u64::from(is_missing)
        );
        assert_eq!(suspicions, vec![stalling; tries]);
    }
}

#[test]
fn lost_answer_that_nobody_notices_is_found() {
    let core = Core::new(&[]);
    let damage = |_, step: &mut Step| {
        step.actions
            .retain(|action| !matches!(action, Action::Disconnect(_)));
        step.events
            .retain(|event| !matches!(event.kind, EventKind::AnswerLost { .. }));
    };
    let conditions = lost_answer_among_other_reads();
    let failure = run_in(&conditions, 1, &mut Damaged { core, damage }).unwrap_err();

    let lost = conditions.lost_answers[0];
    assert_eq!(failure.problem, Problem::AnswerMissedTooLong(lost));
}
