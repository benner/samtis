use std::collections::BTreeSet;
use std::num::NonZeroU64;
use std::sync::LazyLock;
use std::thread;
use std::time::Duration;

use samtis_core::{
    Action, BLOCK_SIZE, Block, Core, Event, EventKind, ImageId, Input, LONGEST_CONNECT_PAUSE,
    ReadId, Step,
};
use samtis_simulator::{
    Conditions, Crash, Cut, DelayChange, Failure, PlannedRead, Problem, Program, Report, Restart,
    run, run_in, run_with,
};

const IMAGE: ImageId = ImageId(0);

fn numbered(number: u64) -> Block {
    let image = IMAGE;
    Block { image, number }
}

const SEEDS: u64 = 1_000;

const THREADS: u64 = 4;

static RUNS: LazyLock<Vec<Report>> = LazyLock::new(|| {
    let part = SEEDS / THREADS;
    let run_part = |first: u64| (first..first + part).map(|seed| run(seed).unwrap());
    thread::scope(|scope| {
        let parts: Vec<_> = (0..THREADS)
            .map(|index| scope.spawn(move || run_part(index * part).collect::<Vec<_>>()))
            .collect();
        let finished = parts.into_iter().map(|part| part.join().unwrap());
        finished.flatten().collect()
    })
});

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

fn failure_with(damage: impl FnMut(Input, &mut Step)) -> Failure {
    let core = Core::new(&[]);
    let mut program = Damaged { core, damage };
    (0..SEEDS)
        .find_map(|seed| run_with(seed, &mut program).err())
        .unwrap()
}

fn problem_with(damage: impl FnMut(Input, &mut Step)) -> Problem {
    failure_with(damage).problem
}

#[test]
fn every_seed_passes() {
    assert_eq!(RUNS.len() as u64, SEEDS);
}

#[test]
fn seeds_reach_shared_fetches_and_reads_of_blocks_that_are_here() {
    let (mut shared, mut without_wait) = (0, 0);
    for event in RUNS.iter().flat_map(|run| &run.events) {
        match event.kind {
            EventKind::FetchShared { .. } => shared += 1,
            EventKind::ReadAnswered { waited, .. } if waited.total().is_zero() => without_wait += 1,
            _ => {}
        }
    }

    assert!(shared > SEEDS, "{shared}");
    assert!(without_wait > SEEDS, "{without_wait}");
}

#[test]
fn seeds_reach_several_saves_and_blocks_written_during_a_save() {
    let (mut runs_with_several_saves, mut written_during_save) = (0, 0);
    let mut started_during_another_save = 0;
    for run in RUNS.iter() {
        let (mut saves, mut saving) = ([0; 3], BTreeSet::new());
        for event in &run.events {
            match event.kind {
                EventKind::SaveStarted { image, .. } => {
                    started_during_another_save += u64::from(!saving.is_empty());
                    saves[image.0] += 1;
                    saving.insert(image);
                }
                EventKind::SaveFinished { image, .. } => {
                    saving.remove(&image);
                }
                EventKind::BlockWritten(block) if saving.contains(&block.image) => {
                    written_during_save += 1;
                }
                _ => {}
            }
        }
        runs_with_several_saves += u64::from(saves.iter().any(|&count| count > 1));
    }

    assert!(
        started_during_another_save > SEEDS / 5,
        "{started_during_another_save}"
    );
    assert!(
        runs_with_several_saves > SEEDS / 4,
        "{runs_with_several_saves}"
    );
    assert!(written_during_save > SEEDS / 5, "{written_during_save}");
}

#[test]
fn seeds_reach_both_crashes_at_every_stage_of_saving() {
    for crash in [Crash::Kill, Crash::PowerLoss] {
        let restarts = || {
            RUNS.iter()
                .flat_map(|run| &run.restarts)
                .filter(move |restart| restart.crash == crash)
        };
        let count = |wanted: fn(&Restart) -> bool| restarts().filter(|&run| wanted(run)).count();
        let reached = [
            count(|restart| restart.saved_blocks > 0),
            count(|restart| restart.unsaved_blocks > 0),
            count(|restart| restart.interrupted.write),
            count(|restart| restart.interrupted.sync),
            count(|restart| restart.interrupted.map_update),
        ];

        assert!(
            reached.iter().all(|&count| count > 20),
            "{crash:?} {reached:?}"
        );
    }
}

#[test]
fn seeds_reach_large_images_with_crashes_and_blocks_out_of_order() {
    let (mut largest_pieces, mut measured_runs, mut out_of_order_runs) = (0, 0, 0);
    let mut restarts_with_many_blocks = 0;
    for run in RUNS.iter() {
        let kinds = || run.events.iter().map(|event| event.kind);
        largest_pieces += kinds()
            .filter(|kind| matches!(kind, EventKind::BackgroundRequested { count: 16, .. }))
            .count();
        let is_speed = |kind| matches!(kind, EventKind::SpeedMeasured { .. });
        measured_runs += u64::from(kinds().any(is_speed));
        let requested: Vec<Block> = kinds()
            .filter_map(|kind| match kind {
                EventKind::BackgroundRequested { first, .. } => Some(first),
                _ => None,
            })
            .collect();
        let fetched: Vec<Block> = kinds()
            .filter_map(|kind| match kind {
                EventKind::BlockFetched(block) if requested.contains(&block) => Some(block),
                _ => None,
            })
            .collect();
        out_of_order_runs += u64::from(run.restarts.is_empty() && !fetched.is_sorted());
        let many = |restart: &&Restart| restart.saved_blocks > 64;
        restarts_with_many_blocks += run.restarts.iter().filter(many).count();
    }

    assert!(largest_pieces > 10, "{largest_pieces}");
    assert!(restarts_with_many_blocks > 5, "{restarts_with_many_blocks}");
    assert!(measured_runs > SEEDS / 10, "{measured_runs}");
    assert!(out_of_order_runs > SEEDS / 50, "{out_of_order_runs}");
}

#[test]
fn seeds_reach_lost_lines_at_every_moment() {
    let mut reached = [0; 11];
    for run in RUNS.iter() {
        let mut lost = BTreeSet::new();
        for event in &run.events {
            match event.kind {
                EventKind::LineLost { image, blocks } => {
                    lost.insert(image);
                    reached[0] += u64::from(blocks > 0);
                }
                EventKind::ConnectFailed { pause, .. } => {
                    reached[1] += u64::from(pause == LONGEST_CONNECT_PAUSE);
                }
                EventKind::LineRestored { image, .. } => {
                    lost.remove(&image);
                    reached[2] += 1;
                }
                EventKind::BackgroundRequested { .. } => {
                    reached[3] += u64::from(!lost.is_empty());
                }
                EventKind::ReadAnswered { image, .. } => {
                    reached[4] += u64::from(lost.contains(&image));
                }
                EventKind::LateBlockIgnored(_) => reached[5] += 1,
                EventKind::ReadFailed { .. } => reached[6] += 1,
                EventKind::LineSilent { .. } => reached[7] += 1,
                EventKind::ImageFailed { .. } => reached[8] += 1,
                EventKind::LateLineMessageIgnored(_) => reached[9] += 1,
                EventKind::AnswerLost { .. } => reached[10] += 1,
                _ => {}
            }
        }
    }

    assert!(reached.iter().all(|&count| count > 20), "{reached:?}");
}

#[test]
fn seeds_reach_failing_disks_at_every_moment() {
    let mut reached = [0; 6];
    for run in RUNS.iter() {
        let (mut failed, mut failed_at) = (BTreeSet::new(), None);
        for event in &run.events {
            match event.kind {
                EventKind::DiskFailed { image, blocks } => {
                    failed.insert(image);
                    failed_at = Some(event.at);
                    reached[usize::from(blocks > 0)] += 1;
                }
                EventKind::LateDiskMessageIgnored(_) => reached[2] += 1,
                EventKind::ReadFailed { image, waited, .. } if failed.contains(&image) => {
                    let waited_for_the_disk = waited.disk > Duration::ZERO;
                    reached[3] += u64::from(failed_at == Some(event.at) && waited_for_the_disk);
                }
                EventKind::ReadAnswered { image, .. } => {
                    reached[4] += u64::from(failed.contains(&image));
                }
                EventKind::BlockWritten(block) => {
                    let is_other = !failed.is_empty() && !failed.contains(&block.image);
                    reached[5] += u64::from(is_other);
                }
                _ => {}
            }
        }
    }

    assert!(reached.iter().all(|&count| count > 10), "{reached:?}");
}

#[test]
fn seeds_reach_stops_at_every_moment() {
    let mut reached = [0; 5];
    for run in RUNS.iter() {
        let mut stopped_at = None;
        for event in &run.events {
            let is_stopping = stopped_at.is_some();
            match event.kind {
                EventKind::Stopping => {
                    stopped_at = Some(event.at);
                    reached[0] += 1;
                }
                EventKind::ReadFailed { .. } => {
                    reached[1] += u64::from(stopped_at == Some(event.at));
                }
                EventKind::BlockWritten(_) => reached[2] += u64::from(is_stopping),
                EventKind::SaveFinished { .. } => reached[3] += u64::from(is_stopping),
                EventKind::ReadAnswered { .. } => reached[4] += u64::from(is_stopping),
                _ => {}
            }
        }
    }

    assert!(reached.iter().all(|&count| count > 20), "{reached:?}");
}

#[test]
fn seeds_reach_a_second_try_with_both_results() {
    let mut reached = [0; 3];
    for run in RUNS.iter() {
        let (mut unreadable, mut retried) = (BTreeSet::new(), BTreeSet::new());
        for event in &run.events {
            match event.kind {
                EventKind::BlockUnreadable(block) => {
                    unreadable.insert(block);
                    reached[0] += u64::from(retried.contains(&block));
                }
                EventKind::UnreadableRetried { image, .. } => {
                    reached[1] += 1;
                    let of_image = unreadable.iter().filter(|block| block.image == image);
                    retried.extend(of_image.copied());
                }
                EventKind::BlockFetched(block) => {
                    reached[2] += u64::from(retried.remove(&block));
                }
                _ => {}
            }
        }
    }

    assert!(reached.iter().all(|&count| count > 10), "{reached:?}");
}

#[test]
fn seeds_reach_failures_while_connecting_and_answers_while_closing() {
    let mut reached = [0; 2];
    for run in RUNS.iter() {
        let (mut closing, mut connecting) = (BTreeSet::new(), BTreeSet::new());
        for event in &run.events {
            match event.kind {
                EventKind::LineSilent { image, .. }
                | EventKind::AnswerLost {
                    block: Block { image, .. },
                    ..
                } => {
                    closing.insert(image);
                }
                EventKind::LineLost { image, .. } => {
                    closing.remove(&image);
                }
                EventKind::BlockFetched(block) => {
                    reached[0] += u64::from(closing.contains(&block.image));
                }
                EventKind::ConnectStarted { image, .. } => {
                    connecting.insert(image);
                }
                EventKind::ConnectFailed { image, .. } | EventKind::LineRestored { image, .. } => {
                    connecting.remove(&image);
                }
                EventKind::ImageFailed { image, .. } => {
                    reached[1] += u64::from(connecting.contains(&image));
                }
                _ => {}
            }
        }
    }

    assert!(reached.iter().all(|&count| count > 30), "{reached:?}");
}

#[test]
fn seeds_reach_low_disk_space_that_ends_again() {
    let count = |kind| {
        let events = RUNS.iter().flat_map(|run| &run.events);
        events.filter(|event| event.kind == kind).count()
    };

    let (low, free) = (count(EventKind::SpaceIsLow), count(EventKind::SpaceIsFree));

    assert!(low > 50 && free > 50, "{low} {free}");
}

#[test]
fn background_waits_until_space_is_free() {
    let conditions = Conditions {
        in_background: true,
        low_space: vec![Duration::ZERO..Duration::from_secs(60)],
        ..one_image(&[], None)
    };

    let report = run_in(&conditions, 1, &mut Core::new(&[])).unwrap();

    let time_of = |kind| report.events.iter().find(|event| event.kind == kind);
    let free = time_of(EventKind::SpaceIsFree).unwrap().at;
    assert!(free >= Duration::from_secs(60) && free <= Duration::from_secs(71));
    assert!(report.events.last().unwrap().at > free);
}

#[test]
fn background_that_goes_on_with_low_space_is_found() {
    struct Deaf(Core);
    impl Program for Deaf {
        fn start(&mut self, image_sizes: &[u64], saved: Vec<Block>) {
            self.0.start(image_sizes, saved);
        }

        fn handle(&mut self, now: Duration, input: Input) -> Step {
            match input {
                Input::SpaceChecked { .. } => Step {
                    events: vec![Event {
                        at: now,
                        kind: EventKind::SpaceIsLow,
                    }],
                    ..Step::default()
                },
                _ => self.0.handle(now, input),
            }
        }
    }
    let conditions = Conditions {
        in_background: true,
        low_space: vec![Duration::ZERO..Duration::from_secs(60)],
        ..one_image(&[], None)
    };

    let failure = run_in(&conditions, 1, &mut Deaf(Core::new(&[]))).unwrap_err();

    assert!(
        matches!(failure.problem, Problem::BackgroundWithoutSpace(_)),
        "{failure:?}"
    );
}

#[test]
fn seeds_reach_pauses_that_end_again() {
    let mut counts = [0, 0];
    for event in RUNS.iter().flat_map(|run| &run.events) {
        match event.kind {
            EventKind::Paused(_) => counts[0] += 1,
            EventKind::Resumed(_) => counts[1] += 1,
            _ => {}
        }
    }

    assert!(counts.iter().all(|&count| count > 100), "{counts:?}");
}

#[test]
fn background_that_goes_on_during_a_pause_is_found() {
    struct Deaf(Core);
    impl Program for Deaf {
        fn start(&mut self, image_sizes: &[u64], saved: Vec<Block>) {
            self.0.start(image_sizes, saved);
        }

        fn handle(&mut self, now: Duration, input: Input) -> Step {
            let kind = match input {
                Input::Pause(image) => EventKind::Paused(image),
                _ => return self.0.handle(now, input),
            };
            let events = vec![Event { at: now, kind }];
            let mut step = self.0.handle(now, Input::Woke);
            step.events.extend(events);
            step
        }
    }
    let conditions = Conditions {
        in_background: true,
        pauses: vec![(Duration::from_millis(1)..Duration::from_secs(60), IMAGE)],
        ..one_image(&[], None)
    };

    let failure = run_in(&conditions, 1, &mut Deaf(Core::new(&[]))).unwrap_err();

    assert!(
        matches!(failure.problem, Problem::BackgroundDuringPause(_)),
        "{failure:?}"
    );
}

#[test]
fn background_is_as_fast_as_its_limit_and_not_faster() {
    let conditions = Conditions {
        in_background: true,
        speed_limit: NonZeroU64::new(BLOCK_SIZE / 2),
        ..one_image(&[], None)
    };

    let report = run_in(&conditions, 1, &mut Core::new(&[])).unwrap();

    let requested = report.events.iter().filter_map(|event| match event.kind {
        EventKind::BackgroundRequested { first, count, .. } => {
            Some((event.at, first.number, count))
        }
        _ => None,
    });
    let expected = (0..10).map(|number| (Duration::from_secs(2 * number), number, 1));
    assert!(requested.eq(expected));
}

#[test]
fn background_that_ignores_its_limit_is_found() {
    struct Deaf(Core);
    impl Program for Deaf {
        fn start(&mut self, image_sizes: &[u64], saved: Vec<Block>) {
            self.0.start(image_sizes, saved);
        }

        fn handle(&mut self, now: Duration, input: Input) -> Step {
            match input {
                Input::LimitBackground(_) => Step::default(),
                _ => self.0.handle(now, input),
            }
        }
    }
    let conditions = Conditions {
        in_background: true,
        speed_limit: NonZeroU64::new(500_000),
        ..one_image(&[], None)
    };

    let failure = run_in(&conditions, 1, &mut Deaf(Core::new(&[]))).unwrap_err();

    assert!(
        matches!(failure.problem, Problem::BackgroundTooFast(_)),
        "{failure:?}"
    );
}

#[test]
fn missing_event_about_a_pause_is_found() {
    let problem = problem_with(|_, step| {
        step.events
            .retain(|event| !matches!(event.kind, EventKind::Paused(_)));
    });

    assert!(
        matches!(problem, Problem::EventMissing(EventKind::Paused(_))),
        "{problem:?}"
    );
}

#[test]
fn missing_event_about_low_space_is_found() {
    let problem = problem_with(|_, step| {
        step.events
            .retain(|event| event.kind != EventKind::SpaceIsLow);
    });

    assert_eq!(problem, Problem::EventMissing(EventKind::SpaceIsLow));
}

#[test]
fn seeds_reach_blocks_that_stall_the_server() {
    let mut reached = [0; 4];
    for run in RUNS.iter() {
        let mut suspected = BTreeSet::new();
        for event in &run.events {
            match event.kind {
                EventKind::BlockSuspected { block, attempt } => {
                    reached[attempt as usize - 1] += 1;
                    suspected.insert(block);
                }
                EventKind::BlockFetched(block) => {
                    reached[3] += u64::from(suspected.remove(&block));
                }
                _ => {}
            }
        }
    }

    assert!(reached.iter().all(|&count| count > 10), "{reached:?}");
}

#[test]
fn seeds_reach_bad_answers_at_every_moment() {
    let mut reached = [0; 6];
    for run in RUNS.iter() {
        let (mut unreadable, mut rejected) = (BTreeSet::new(), BTreeSet::new());
        let mut failed_at = None;
        for event in &run.events {
            match event.kind {
                EventKind::BlockRejected { block, attempt } => {
                    reached[attempt as usize - 1] += 1;
                    rejected.insert(block);
                }
                EventKind::BlockUnreadable(block) => {
                    unreadable.insert(block);
                    failed_at = Some(event.at);
                }
                EventKind::ReadFailed { .. } => {
                    reached[3] += u64::from(failed_at == Some(event.at))
                }
                EventKind::BlockFetched(block) => {
                    reached[4] += u64::from(unreadable.remove(&block));
                    reached[5] += u64::from(rejected.remove(&block));
                }
                _ => {}
            }
        }
    }

    assert!(reached.iter().all(|&count| count > 20), "{reached:?}");
}

#[test]
fn same_seed_gives_the_same_run() {
    assert_eq!(run(4711), run(4711));
    assert_ne!(run(4711), run(4712));
}

#[test]
fn failure_can_be_repeated_from_its_seed() {
    let without_answers = |_, step: &mut Step| {
        step.actions
            .retain(|action| !matches!(action, Action::Answer(_)));
        step.events
            .retain(|event| !matches!(event.kind, EventKind::ReadAnswered { .. }));
    };

    let failure = failure_with(without_answers);
    let (core, damage) = (Core::new(&[]), without_answers);
    let repeated = run_with(failure.seed, &mut Damaged { core, damage });

    let is_found = matches!(
        failure.problem,
        Problem::NeverAnswered(_) | Problem::WaitedTooLong(_)
    );
    assert!(is_found, "{failure:?}");
    assert!(failure.at > Duration::ZERO);
    assert_eq!(repeated, Err(failure));
}

#[test]
fn use_of_a_failed_disk_is_found() {
    for action in [
        Action::Write(numbered(0)),
        Action::SyncData(ImageId(0)),
        Action::AddToMap {
            image: ImageId(0),
            blocks: vec![],
        },
    ] {
        let problem = problem_with(|input, step| {
            if input == Input::DiskFailed(ImageId(0)) {
                step.actions.insert(0, action.clone());
            }
        });

        assert_eq!(problem, Problem::FailedDiskUsed(ImageId(0)));
    }
}

#[test]
fn read_without_an_answer_is_found() {
    let core = Core::new(&[]);
    let damage = |_, step: &mut Step| {
        step.actions
            .retain(|action| !matches!(action, Action::Answer(_)));
        step.events
            .retain(|event| !matches!(event.kind, EventKind::ReadAnswered { .. }));
    };

    let conditions = one_image(&[(0, 0, 1)], None);
    let failure = run_in(&conditions, 1, &mut Damaged { core, damage }).unwrap_err();

    assert_eq!(failure.problem, Problem::NeverAnswered(ReadId(0)));
}

#[test]
fn second_fetch_of_a_block_is_found() {
    let problem = problem_with(|_, step| {
        if let Some(Action::Fetch(block)) = step.actions.first().cloned() {
            step.actions.push(Action::Fetch(block));
        }
    });

    assert!(matches!(problem, Problem::FetchedTwice(_)), "{problem:?}");
}

#[test]
fn fetch_that_no_read_needs_is_found() {
    let problem = problem_with(|_, step| step.actions.insert(0, Action::Fetch(numbered(u64::MAX))));

    assert_eq!(problem, Problem::FetchedWithoutReader(numbered(u64::MAX)));
}

#[test]
fn answer_before_the_data_is_here_is_found() {
    let problem = problem_with(|input, step| {
        if let (Input::ReadArrived { read, .. }, Some(Action::Fetch(_))) =
            (input, step.actions.first())
        {
            step.actions.push(Action::Answer(read));
        }
    });

    assert!(matches!(problem, Problem::WrongBytes(_)), "{problem:?}");
}

#[test]
fn second_answer_is_found() {
    let problem = problem_with(|_, step| {
        let answer = |action: &&Action| matches!(action, Action::Answer(_));
        if let Some(answer) = step.actions.iter().find(answer).cloned() {
            step.actions.push(answer);
        }
    });

    assert!(
        matches!(problem, Problem::UnexpectedAnswer(_)),
        "{problem:?}"
    );
}

#[test]
fn answer_that_is_only_reported_is_found() {
    let problem = problem_with(|_, step| {
        step.actions
            .retain(|action| !matches!(action, Action::Answer(_)));
    });

    assert!(
        matches!(problem, Problem::UnexpectedAnswer(_)),
        "{problem:?}"
    );
}

#[test]
fn missing_answer_event_is_found() {
    let problem = problem_with(|_, step| {
        step.events
            .retain(|event| !matches!(event.kind, EventKind::ReadAnswered { .. }));
    });

    assert!(
        matches!(problem, Problem::AnswerNotReported(_)),
        "{problem:?}"
    );
}

#[test]
fn missing_fetch_event_is_found() {
    let problem = problem_with(|_, step| {
        step.events
            .retain(|event| !matches!(event.kind, EventKind::FetchRequested { .. }));
    });

    assert!(
        matches!(problem, Problem::FetchNotReported(_)),
        "{problem:?}"
    );
}

#[test]
fn wrong_waiting_time_is_found() {
    let problem = problem_with(|_, step| {
        for event in &mut step.events {
            if let EventKind::ReadAnswered { waited, .. } = &mut event.kind {
                waited.line += Duration::from_micros(1);
            }
        }
    });

    assert!(matches!(problem, Problem::WrongWait { .. }), "{problem:?}");
}

#[test]
fn block_added_to_the_map_before_its_sync_is_found() {
    let problem = problem_with(|input, step| {
        if let Input::BlockWritten(block) = input {
            step.actions.push(Action::AddToMap {
                image: block.image,
                blocks: vec![block],
            });
        }
    });

    assert!(
        matches!(problem, Problem::AddedToMapBeforeSync(_)),
        "{problem:?}"
    );
}

#[test]
fn block_that_is_never_saved_is_found() {
    let problem = problem_with(|_, step| {
        step.actions
            .retain(|action| !matches!(action, Action::SyncData(_)));
        step.events
            .retain(|event| !matches!(event.kind, EventKind::SaveStarted { .. }));
    });

    assert!(matches!(problem, Problem::NeverSaved(_)), "{problem:?}");
}

#[test]
fn run_that_never_ends_is_stopped() {
    let problem = problem_with(|input, step| {
        if input == Input::Woke {
            step.actions.push(Action::WakeAt(Duration::ZERO));
        }
    });

    assert_eq!(problem, Problem::NeverEnds);
}

#[test]
fn second_sync_during_a_sync_is_found() {
    let problem = problem_with(|_, step| {
        if step.actions.contains(&Action::SyncData(IMAGE)) {
            step.actions.push(Action::SyncData(IMAGE));
        }
    });

    assert_eq!(problem, Problem::TwoSyncsAtOnce);
}

struct ForgetsSavedBlocks(Core);

impl Program for ForgetsSavedBlocks {
    fn start(&mut self, image_sizes: &[u64], _saved: Vec<Block>) {
        self.0.start(image_sizes, Vec::new());
    }

    fn handle(&mut self, now: Duration, input: Input) -> Step {
        self.0.handle(now, input)
    }
}

#[test]
fn core_that_forgets_saved_blocks_is_found() {
    let mut program = ForgetsSavedBlocks(Core::new(&[]));

    let problem = (0..SEEDS)
        .find_map(|seed| run_with(seed, &mut program).err())
        .unwrap()
        .problem;

    assert!(matches!(problem, Problem::FetchedTwice(_)), "{problem:?}");
}

struct HidesFetchesUntilRestart {
    core: Core,
    starts: u64,
}

impl Program for HidesFetchesUntilRestart {
    fn start(&mut self, image_sizes: &[u64], saved: Vec<Block>) {
        self.starts += 1;
        self.core.start(image_sizes, saved);
    }

    fn handle(&mut self, now: Duration, input: Input) -> Step {
        let mut step = self.core.handle(now, input);
        step.events.retain(|event| {
            let is_fetch = matches!(
                event.kind,
                EventKind::FetchRequested { .. } | EventKind::BackgroundRequested { .. }
            );
            self.starts > 1 || !is_fetch
        });
        step
    }
}

#[test]
fn fetch_event_that_is_missing_before_a_crash_is_found() {
    let is_lost = |event: &Event| matches!(event.kind, EventKind::LineLost { .. });
    let had_blocks = |run: &Report| {
        let had_blocks = |restart: &Restart| restart.saved_blocks > 0;
        run.restarts.first().is_some_and(had_blocks) && !run.events.iter().any(is_lost)
    };
    let seed = RUNS.iter().position(had_blocks).unwrap();
    let (core, starts) = (Core::new(&[]), 0);

    let failure =
        run_with(seed as u64, &mut HidesFetchesUntilRestart { core, starts }).unwrap_err();

    assert!(matches!(failure.problem, Problem::FetchNotReported(_)));
    assert_eq!(failure.at, RUNS[seed].restarts[0].at);
}

#[test]
fn run_follows_the_given_conditions() {
    let conditions = Conditions {
        image_sizes: vec![10 * BLOCK_SIZE],
        delay: Duration::from_millis(40),
        longest_extra_delay: Duration::ZERO,
        bytes_per_second: BLOCK_SIZE * 100,
        speed_change: None,
        delay_changes: Vec::new(),
        disk_bytes_per_second: BLOCK_SIZE,
        in_background: false,
        reads: vec![PlannedRead {
            at: Duration::from_secs(1),
            image: IMAGE,
            offset: BLOCK_SIZE,
            length: BLOCK_SIZE,
        }],
        crashes: vec![(Duration::from_secs(20), Crash::Kill)],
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
    };

    let report = run_in(&conditions, 1, &mut Core::new(&[])).unwrap();

    let fetched: Vec<_> = report
        .events
        .iter()
        .filter(|event| matches!(event.kind, EventKind::BlockFetched(_)))
        .map(|event| (event.at, event.kind))
        .collect();
    let arrival = Duration::from_millis(1_050);
    assert_eq!(fetched, [(arrival, EventKind::BlockFetched(numbered(1)))]);
    let is_written = |event: &&Event| matches!(event.kind, EventKind::BlockWritten(_));
    let written = report.events.iter().find(is_written).unwrap();
    assert!(written.at >= arrival + Duration::from_secs(1));
    assert_eq!(report.restarts[0].at, Duration::from_secs(20));
    assert_eq!(report.restarts[0].saved_blocks, 1);
}

#[test]
fn answer_reported_for_another_image_is_found() {
    let problem = problem_with(|_, step| {
        for event in &mut step.events {
            if let EventKind::ReadAnswered { image, .. } = &mut event.kind {
                image.0 += 1;
            }
        }
    });

    assert!(matches!(problem, Problem::WrongImage(_)), "{problem:?}");
}

#[test]
fn every_wrong_number_in_an_event_is_found() {
    let microsecond = Duration::from_micros(1);
    let damages: [fn(&mut EventKind, Duration); 14] = [
        |kind, _| {
            if let EventKind::ReadArrived { offset, .. } = kind {
                *offset += 1
            }
        },
        |kind, _| {
            if let EventKind::FetchRequested { read, .. } = kind {
                read.0 += 1_000
            }
        },
        |kind, _| {
            if let EventKind::FetchShared { read, .. } = kind {
                read.0 += 1_000
            }
        },
        |kind, _| {
            if let EventKind::BackgroundRequested { count, .. } = kind {
                *count += 1
            }
        },
        |kind, _| {
            if let EventKind::BackgroundRequested {
                blocks_not_written, ..
            } = kind
            {
                *blocks_not_written += 1
            }
        },
        |kind, more| {
            if let EventKind::BackgroundReleased { held } = kind {
                *held += more
            }
        },
        |kind, more| {
            if let EventKind::RoundTripMeasured { shortest } = kind {
                *shortest += more
            }
        },
        |kind, _| {
            if let EventKind::SpeedMeasured {
                average_bytes_per_second,
            } = kind
            {
                *average_bytes_per_second *= 4
            }
        },
        |kind, _| {
            if let EventKind::BlockFetched(block) = kind {
                block.number += 1
            }
        },
        |kind, _| {
            if let EventKind::BlockWritten(block) = kind {
                block.image.0 += 1
            }
        },
        |kind, _| {
            if let EventKind::SaveStarted { image, .. } = kind {
                image.0 += 1
            }
        },
        |kind, _| {
            if let EventKind::SaveFinished { blocks, .. } = kind {
                *blocks += 1
            }
        },
        |kind, more| {
            if let EventKind::SaveFinished { sync, .. } = kind {
                *sync += more
            }
        },
        |kind, more| {
            if let EventKind::SaveFinished { map, .. } = kind {
                *map += more
            }
        },
    ];

    for (position, damage) in damages.into_iter().enumerate() {
        let problem = problem_with(|_, step| {
            for event in &mut step.events {
                damage(&mut event.kind, microsecond);
            }
        });

        assert!(
            matches!(problem, Problem::WrongEvent(_)),
            "{position} {problem:?}"
        );
    }
}

#[test]
fn wrong_number_of_blocks_in_a_started_save_is_found() {
    let problem = problem_with(|_, step| {
        for event in &mut step.events {
            if let EventKind::SaveStarted { blocks, .. } = &mut event.kind {
                *blocks += 1;
            }
        }
    });

    assert!(matches!(problem, Problem::WrongSaveSize(_)), "{problem:?}");
}

#[test]
fn event_with_a_wrong_time_is_found() {
    let problem = problem_with(|_, step| {
        for event in &mut step.events {
            event.at += Duration::from_micros(1);
        }
    });

    assert!(matches!(problem, Problem::WrongEvent(_)), "{problem:?}");
}

#[test]
fn repeated_events_are_found() {
    let wanted: [fn(&EventKind) -> bool; 9] = [
        |kind| matches!(kind, EventKind::ReadArrived { .. }),
        |kind| matches!(kind, EventKind::FetchRequested { .. }),
        |kind| matches!(kind, EventKind::BackgroundRequested { .. }),
        |kind| matches!(kind, EventKind::BackgroundHeld),
        |kind| matches!(kind, EventKind::BackgroundReleased { .. }),
        |kind| matches!(kind, EventKind::RoundTripMeasured { .. }),
        |kind| matches!(kind, EventKind::BlockWritten(_)),
        |kind| matches!(kind, EventKind::ReadAnswered { .. }),
        |kind| matches!(kind, EventKind::SaveStarted { .. }),
    ];

    for is_wanted in wanted {
        let problem = problem_with(|_, step| {
            let repeated = step
                .events
                .iter()
                .find(|event| is_wanted(&event.kind))
                .copied();
            step.events.extend(repeated);
        });

        assert!(
            matches!(
                problem,
                Problem::WrongEvent(_) | Problem::UnexpectedAnswer(_)
            ),
            "{problem:?}"
        );
    }
}

#[test]
fn missing_events_are_found() {
    let dropped: [fn(&EventKind) -> bool; 5] = [
        |kind| matches!(kind, EventKind::ReadArrived { .. }),
        |kind| matches!(kind, EventKind::BlockFetched(_)),
        |kind| matches!(kind, EventKind::BlockWritten(_)),
        |kind| matches!(kind, EventKind::SaveFinished { .. }),
        |kind| matches!(kind, EventKind::BackgroundHeld),
    ];

    for is_dropped in dropped {
        let problem = problem_with(|_, step| step.events.retain(|event| !is_dropped(&event.kind)));

        assert!(matches!(problem, Problem::EventMissing(_)), "{problem:?}");
    }
}

#[test]
fn missing_release_of_the_background_is_found() {
    let problem = problem_with(|_, step| {
        step.events
            .retain(|event| !matches!(event.kind, EventKind::BackgroundReleased { .. }));
    });

    assert_eq!(problem, Problem::HeldTooLong);
}

fn one_image(reads: &[(u64, u64, u64)], crash: Option<(u64, Crash)>) -> Conditions {
    let reads = reads
        .iter()
        .map(|&(milliseconds, offset, length)| PlannedRead {
            at: Duration::from_millis(milliseconds),
            image: IMAGE,
            offset,
            length,
        });
    let crashes = crash
        .into_iter()
        .map(|(milliseconds, crash)| (Duration::from_millis(milliseconds), crash));
    Conditions {
        image_sizes: vec![10 * BLOCK_SIZE],
        delay: Duration::from_millis(40),
        longest_extra_delay: Duration::ZERO,
        bytes_per_second: BLOCK_SIZE,
        speed_change: None,
        delay_changes: Vec::new(),
        disk_bytes_per_second: 100_000_000,
        in_background: false,
        reads: reads.collect(),
        crashes: crashes.collect(),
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

#[test]
fn read_that_starts_past_the_end_gets_nothing() {
    for offset in [10 * BLOCK_SIZE + 1, u64::MAX] {
        let conditions = one_image(&[(0, offset, u64::MAX)], None);

        let report = run_in(&conditions, 1, &mut Core::new(&[])).unwrap();

        assert_eq!(report.events.len(), 2);
    }
}

#[test]
fn write_of_a_block_that_was_not_fetched_is_found() {
    let problem = problem_with(|_, step| {
        if let Some(Action::Fetch(block)) = step.actions.first().cloned() {
            step.actions.push(Action::Write(block));
        }
    });

    assert!(
        matches!(problem, Problem::WrittenWithoutFetch(_)),
        "{problem:?}"
    );
}

#[test]
fn second_write_of_a_block_is_found() {
    let problem = problem_with(|_, step| {
        if let Some(Action::Write(block)) = step.actions.first().cloned() {
            step.actions.push(Action::Write(block));
        }
    });

    assert!(
        matches!(problem, Problem::WrittenWithoutFetch(_)),
        "{problem:?}"
    );
}

struct TrustsUnsavedBlocks {
    core: Core,
    written: Vec<Block>,
}

impl Program for TrustsUnsavedBlocks {
    fn start(&mut self, image_sizes: &[u64], _saved: Vec<Block>) {
        self.core.start(image_sizes, self.written.clone());
    }

    fn handle(&mut self, now: Duration, input: Input) -> Step {
        if let Input::BlockWritten(block) = input {
            self.written.push(block);
        }
        self.core.handle(now, input)
    }
}

#[test]
fn only_a_power_loss_damages_blocks_that_are_not_synced() {
    let failures = [Crash::Kill, Crash::PowerLoss].map(|crash| {
        let conditions = one_image(&[(0, 0, 1), (2_000, 0, BLOCK_SIZE)], Some((1_500, crash)));
        let run = |seed| {
            let (core, written) = (Core::new(&[]), Vec::new());
            run_in(
                &conditions,
                seed,
                &mut TrustsUnsavedBlocks { core, written },
            )
            .err()
        };
        (0..100)
            .filter_map(run)
            .map(|failure| failure.problem)
            .collect::<Vec<_>>()
    });

    assert_eq!(failures[0], []);
    assert!(failures[1].len() > 20, "{}", failures[1].len());
    assert!(
        failures[1]
            .iter()
            .all(|&problem| problem == Problem::WrongBytes(ReadId(1)))
    );
}

#[test]
fn crash_empties_the_line() {
    let ten_seconds_of_data = (0, 0, 10 * BLOCK_SIZE);
    let conditions = one_image(
        &[ten_seconds_of_data, (1_500, 0, 1)],
        Some((1_000, Crash::Kill)),
    );

    let report = run_in(&conditions, 1, &mut Core::new(&[])).unwrap();

    let is_fetched = |event: &&Event| matches!(event.kind, EventKind::BlockFetched(_));
    let fetched = report.events.iter().rfind(is_fetched).unwrap();
    assert_eq!(fetched.at, Duration::from_millis(2_540));
}

#[test]
fn missing_event_about_a_shared_block_is_found() {
    let cut = Cut {
        at: Duration::from_millis(1),
        image: IMAGE,
        lasts: Duration::from_secs(5),
        is_silent: false,
    };
    for cuts in [vec![], vec![cut]] {
        let conditions = Conditions {
            cuts,
            ..one_image(&[(2, 0, 1), (3, 0, 1)], None)
        };
        let is_shared = |event: &Event| matches!(event.kind, EventKind::FetchShared { .. });
        let core = Core::new(&[]);
        let damage = |_, step: &mut Step| step.events.retain(|event| !is_shared(event));
        let failure = run_in(&conditions, 1, &mut Damaged { core, damage }).unwrap_err();

        let missing = EventKind::FetchShared {
            block: numbered(0),
            read: ReadId(1),
        };
        assert_eq!(failure.problem, Problem::EventMissing(missing));
    }
}

#[test]
fn every_image_has_its_own_delay_and_it_can_change() {
    let second_image = ImageId(1);
    let change = |seconds, image, milliseconds| DelayChange {
        at: Duration::from_secs(seconds),
        image,
        delay: Duration::from_millis(milliseconds),
    };
    let read = |seconds, image, number| PlannedRead {
        at: Duration::from_secs(seconds),
        image,
        offset: number * BLOCK_SIZE,
        length: 1,
    };
    let conditions = Conditions {
        image_sizes: vec![10 * BLOCK_SIZE; 2],
        bytes_per_second: 100 * BLOCK_SIZE,
        delay_changes: vec![change(0, second_image, 300), change(5, IMAGE, 100)],
        reads: vec![
            read(1, IMAGE, 0),
            read(2, second_image, 0),
            read(6, IMAGE, 1),
            read(7, second_image, 1),
        ],
        ..one_image(&[], None)
    };

    let report = run_in(&conditions, 1, &mut Core::new(&[])).unwrap();

    let waits: Vec<u128> = report
        .events
        .iter()
        .filter_map(|event| match event.kind {
            EventKind::ReadAnswered { waited, .. } => Some(waited.line.as_millis()),
            _ => None,
        })
        .collect();
    assert_eq!(waits, [50, 310, 110, 310]);
}
