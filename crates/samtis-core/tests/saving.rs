use std::time::Duration;

use samtis_core::{
    Action, BLOCK_SIZE, Block, Core, EventKind, ImageId, Input, ReadId, SAVE_INTERVAL, SAVE_SIZE,
    Step,
};

const BLOCKS_PER_SAVE: u64 = SAVE_SIZE / BLOCK_SIZE;
const IMAGE_SIZE: u64 = 3 * SAVE_SIZE;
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
        length: BLOCK_SIZE,
    }
}

fn write(core: &mut Core, now: Duration, block: u64) -> Step {
    core.handle(now, read(block));
    core.handle(now, Input::BlockFetched(numbered(block)));
    core.handle(now, Input::BlockWritten(numbered(block)))
}

fn starts_save(step: &Step) -> bool {
    step.actions.contains(&Action::SyncData(IMAGE))
}

#[test]
fn map_is_written_only_after_the_data_is_synced() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    write(&mut core, at(0), 100);
    write(&mut core, at(300), 101);

    let woke = core.handle(at(2_000), Input::Woke);
    let synced = core.handle(at(2_100), Input::DataSynced(IMAGE));
    let finished = core.handle(at(2_105), Input::AddedToMap(IMAGE));

    assert_eq!(woke.actions, [Action::SyncData(IMAGE)]);
    assert_eq!(
        synced.actions,
        [Action::AddToMap {
            image: IMAGE,
            blocks: vec![numbered(100), numbered(101)]
        }]
    );
    assert_eq!(finished.actions, []);
    assert_eq!(
        woke.events[0].kind,
        EventKind::SaveStarted {
            image: IMAGE,
            blocks: 2
        }
    );
    assert_eq!(
        finished.events[0].kind,
        EventKind::SaveFinished {
            image: IMAGE,
            blocks: 2,
            sync: at(100),
            map: at(5)
        }
    );
}

#[test]
fn only_the_first_block_of_a_group_asks_to_be_woken() {
    let mut core = Core::new(&[IMAGE_SIZE]);

    let first = write(&mut core, at(10), 0);
    let second = write(&mut core, at(20), 1);

    assert!(
        first
            .actions
            .contains(&Action::WakeAt(at(10) + SAVE_INTERVAL))
    );
    assert_eq!(second.actions, [Action::Answer(ReadId(1))]);
}

#[test]
fn waking_too_early_or_without_new_blocks_saves_nothing() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    assert_eq!(core.handle(at(5_000), Input::Woke), Step::default());

    write(&mut core, at(6_000), 0);

    assert_eq!(core.handle(at(7_999), Input::Woke), Step::default());
    assert!(starts_save(&core.handle(at(8_000), Input::Woke)));
}

#[test]
fn full_group_is_saved_without_waiting() {
    let mut core = Core::new(&[IMAGE_SIZE]);

    let started: Vec<u64> = (0..BLOCKS_PER_SAVE + 1)
        .filter(|&block| starts_save(&write(&mut core, at(1), block)))
        .collect();

    assert_eq!(started, [BLOCKS_PER_SAVE - 1]);
}

#[test]
fn blocks_written_during_a_save_go_into_the_next_one() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    write(&mut core, at(0), 0);
    core.handle(at(2_000), Input::Woke);

    write(&mut core, at(2_010), 1);
    let first_map = core.handle(at(2_020), Input::DataSynced(IMAGE));
    let while_running = core.handle(at(4_010), Input::Woke);
    let after_first = core.handle(at(5_000), Input::AddedToMap(IMAGE));
    let second_map = core.handle(at(5_010), Input::DataSynced(IMAGE));

    assert_eq!(
        first_map.actions,
        [Action::AddToMap {
            image: IMAGE,
            blocks: vec![numbered(0)]
        }]
    );
    assert_eq!(while_running, Step::default());
    assert!(starts_save(&after_first));
    assert_eq!(
        second_map.actions,
        [Action::AddToMap {
            image: IMAGE,
            blocks: vec![numbered(1)]
        }]
    );
}

#[test]
fn young_group_waits_for_its_own_wake_up_after_a_save() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    write(&mut core, at(10), 0);
    core.handle(at(2_010), Input::Woke);

    let during_save = write(&mut core, at(2_020), 1);
    core.handle(at(2_030), Input::DataSynced(IMAGE));
    let after_save = core.handle(at(2_040), Input::AddedToMap(IMAGE));
    let woke = core.handle(at(4_020), Input::Woke);
    let synced = core.handle(at(4_030), Input::DataSynced(IMAGE));

    assert!(
        during_save
            .actions
            .contains(&Action::WakeAt(at(2_020) + SAVE_INTERVAL))
    );
    assert_eq!(after_save.actions, []);
    assert!(starts_save(&woke));
    assert_eq!(
        synced.actions,
        [Action::AddToMap {
            image: IMAGE,
            blocks: vec![numbered(1)]
        }]
    );
}

#[test]
fn group_that_fills_up_during_a_save_is_saved_right_after_it() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    write(&mut core, at(10), 0);
    core.handle(at(2_010), Input::Woke);

    let started_during_save =
        (1..=BLOCKS_PER_SAVE).any(|block| starts_save(&write(&mut core, at(2_020), block)));
    core.handle(at(2_030), Input::DataSynced(IMAGE));
    let after_save = core.handle(at(2_040), Input::AddedToMap(IMAGE));

    assert!(!started_during_save);
    assert!(starts_save(&after_save));
}

#[test]
fn block_can_be_read_before_it_is_saved() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    write(&mut core, at(0), 5);

    let step = core.handle(at(1), read(5));

    assert_eq!(step.actions, [Action::Answer(ReadId(5))]);
}

#[test]
fn resumed_core_fetches_only_blocks_that_were_not_saved() {
    let mut core = Core::resume(&[IMAGE_SIZE], [numbered(1), numbered(3)]);

    let step = core.handle(
        at(0),
        Input::ReadArrived {
            image: IMAGE,
            read: ReadId(0),
            offset: 0,
            length: 5 * BLOCK_SIZE,
        },
    );

    let fetches = [0, 2, 4].map(|block| Action::Fetch(numbered(block)));
    assert!(fetches.iter().all(|fetch| step.actions.contains(fetch)));
    assert_eq!(step.actions.len(), fetches.len() + 1);
}

#[test]
#[should_panic(expected = "a sync is running")]
fn sync_nobody_asked_for_is_refused() {
    Core::new(&[IMAGE_SIZE]).handle(at(0), Input::DataSynced(IMAGE));
}

#[test]
#[should_panic(expected = "the data is already synced")]
fn data_is_not_synced_twice() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    write(&mut core, at(0), 0);
    core.handle(at(2_000), Input::Woke);
    core.handle(at(2_001), Input::DataSynced(IMAGE));
    core.handle(at(2_002), Input::DataSynced(IMAGE));
}

#[test]
#[should_panic(expected = "blocks are being added to the map")]
fn map_nobody_asked_for_is_refused() {
    Core::new(&[IMAGE_SIZE]).handle(at(0), Input::AddedToMap(IMAGE));
}

#[test]
#[should_panic(expected = "the data is synced before the map")]
fn map_is_not_written_before_the_sync() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    write(&mut core, at(0), 0);
    core.handle(at(2_000), Input::Woke);
    core.handle(at(2_001), Input::AddedToMap(IMAGE));
}
