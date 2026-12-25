use std::sync::LazyLock;
use std::time::Duration;

use samtis_core::{Action, Block, Core, Event, EventKind, Input, ReadId, Step};
use samtis_simulator::{Failure, Problem, Program, run, run_with};

const SEEDS: u64 = 1_000;

static RUNS: LazyLock<Vec<Vec<Event>>> =
    LazyLock::new(|| (0..SEEDS).map(|seed| run(seed).unwrap()).collect());

struct Damaged<Damage> {
    core: Core,
    damage: Damage,
}

impl<Damage: FnMut(Input, &mut Step)> Program for Damaged<Damage> {
    fn start(&mut self, image_size: u64, saved: Vec<Block>) {
        self.core.start(image_size, saved);
    }

    fn handle(&mut self, now: Duration, input: Input) -> Step {
        let mut step = self.core.handle(now, input);
        (self.damage)(input, &mut step);
        step
    }
}

fn failure_with(damage: impl FnMut(Input, &mut Step)) -> Failure {
    let core = Core::new(0);
    run_with(4711, &mut Damaged { core, damage }).unwrap_err()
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
    for event in RUNS.iter().flatten() {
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
    for run in RUNS.iter() {
        let (mut saves, mut saving) = (0, false);
        for event in run {
            match event.kind {
                EventKind::SaveStarted { .. } => (saves, saving) = (saves + 1, true),
                EventKind::SaveFinished { .. } => saving = false,
                EventKind::BlockWritten(_) if saving => written_during_save += 1,
                _ => {}
            }
        }
        runs_with_several_saves += u64::from(saves > 1);
    }

    assert!(
        runs_with_several_saves > SEEDS / 4,
        "{runs_with_several_saves}"
    );
    assert!(written_during_save > SEEDS / 5, "{written_during_save}");
}

#[test]
fn same_seed_gives_the_same_run() {
    assert_eq!(run(4711), run(4711));
    assert_ne!(run(4711), run(4712));
}

#[test]
fn failure_names_the_seed_and_the_time() {
    let failure = failure_with(|_, step| *step = Step::default());

    assert_eq!(failure.seed, 4711);
    assert!(failure.at > Duration::ZERO);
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
    let problem = problem_with(|_, step| step.actions.insert(0, Action::Fetch(Block(u64::MAX))));

    assert_eq!(problem, Problem::FetchedWithoutReader(Block(u64::MAX)));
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

    assert_eq!(problem, Problem::AnswerNotReported(ReadId(0)));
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
            step.actions.push(Action::AddToMap(vec![block]));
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
            .retain(|action| !matches!(action, Action::WakeAt(_)));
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
