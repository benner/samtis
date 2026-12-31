use std::time::Duration;

use samtis_core::{Action, BLOCK_SIZE, Block, Core, EventKind, ImageId, Input, ReadId, Step};

const IMAGE: ImageId = ImageId(0);

fn at(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

fn low(is_low: bool) -> Input {
    Input::SpaceChecked { is_low }
}

fn checks(step: &Step) -> bool {
    step.actions.contains(&Action::CheckSpace)
}

fn fetches(step: &Step) -> bool {
    let is_fetch = |action: &Action| matches!(action, Action::FetchInBackground { .. });
    step.actions.iter().any(is_fetch)
}

fn kinds(step: &Step) -> Vec<EventKind> {
    step.events.iter().map(|event| event.kind).collect()
}

fn save(core: &mut Core, number: u64) -> Step {
    let block = Block {
        image: IMAGE,
        number,
    };
    core.handle(at(number), Input::BlockFetched(block));
    core.handle(at(number), Input::BlockWritten(block));
    core.handle(at(number + 2), Input::Woke);
    core.handle(at(number + 2), Input::DataSynced(IMAGE))
}

#[test]
fn space_is_checked_at_the_start_and_after_a_sync_but_once_at_a_time() {
    let mut core = Core::new(&[100 * BLOCK_SIZE]);

    let started = core.handle(at(0), Input::StartBackground);
    let saved = save(&mut core, 0);
    core.handle(at(2), low(false));
    core.handle(at(2), Input::AddedToMap(IMAGE));
    let saved_again = save(&mut core, 1);

    assert_eq!(
        [&started, &saved, &saved_again].map(checks),
        [true, false, true]
    );
    assert!(fetches(&started));
}

#[test]
fn background_waits_for_space_and_urgent_reads_go_on() {
    let mut core = Core::new(&[100 * BLOCK_SIZE]);
    core.handle(at(0), Input::StartBackground);

    let is_low = core.handle(at(1), low(true));
    let still_low = [
        core.handle(at(10), Input::Woke),
        core.handle(at(11), Input::Woke),
    ];
    let again = core.handle(at(12), low(true));
    let read = Input::ReadArrived {
        image: IMAGE,
        read: ReadId(1),
        offset: 50 * BLOCK_SIZE,
        length: 1,
    };
    let urgent = core.handle(at(13), read);
    core.handle(at(22), Input::Woke);
    let is_free = core.handle(at(23), low(false));

    assert_eq!(is_low.actions, [Action::WakeAt(at(11))]);
    assert_eq!(kinds(&is_low), [EventKind::SpaceIsLow]);
    assert_eq!(still_low.each_ref().map(checks), [false, true]);
    assert_eq!(again.actions, [Action::WakeAt(at(22))]);
    assert_eq!(kinds(&again), []);
    assert!(matches!(urgent.actions[0], Action::Fetch(_)));
    assert_eq!(kinds(&is_free)[0], EventKind::SpaceIsFree);
}

#[test]
fn space_is_not_checked_when_nothing_is_left_or_the_program_stops() {
    let block = |number| Block {
        image: IMAGE,
        number,
    };
    let mut complete = Core::resume(&[BLOCK_SIZE], [block(0)]);
    let mut stopping = Core::new(&[100 * BLOCK_SIZE]);
    stopping.handle(at(0), Input::StartBackground);
    stopping.handle(at(0), Input::BlockFetched(block(0)));
    stopping.handle(at(0), Input::BlockWritten(block(0)));
    stopping.handle(at(0), low(false));

    let nothing_left = complete.handle(at(0), Input::StartBackground);
    let stopped = stopping.handle(at(0), Input::Stop);
    let synced = stopping.handle(at(1), Input::DataSynced(IMAGE));
    let late = stopping.handle(at(1), low(true));

    assert!(!checks(&nothing_left));
    assert!(stopped.actions.contains(&Action::SyncData(IMAGE)));
    assert!(!checks(&stopped) && !checks(&synced));
    assert_eq!(late, Step::default());
}
