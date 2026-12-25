use std::time::Duration;

use samtis_core::{Action, BLOCK_SIZE, Block, Core, EventKind, ImageId, Input, ReadId, Step};

const DISK_C: ImageId = ImageId(0);
const DISK_D: ImageId = ImageId(1);
const IMAGE_SIZE: u64 = 100 * BLOCK_SIZE;

fn at(milliseconds: u64) -> Duration {
    Duration::from_millis(milliseconds)
}

fn read(read: u64, image: ImageId, number: u64) -> Input {
    Input::ReadArrived {
        image,
        read: ReadId(read),
        offset: number * BLOCK_SIZE,
        length: BLOCK_SIZE,
    }
}

fn pieces(step: &Step) -> Vec<(ImageId, u64, u64)> {
    step.actions
        .iter()
        .filter_map(|action| match action {
            Action::FetchInBackground { first, count } => Some((first.image, first.number, *count)),
            _ => None,
        })
        .collect()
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

fn write(core: &mut Core, now: Duration, image: ImageId, number: u64) -> Step {
    let block = Block { image, number };
    core.handle(now, Input::BlockFetched(block));
    core.handle(now, Input::BlockWritten(block))
}

#[test]
fn same_block_number_in_two_images_is_not_the_same_block() {
    let mut core = Core::new(&[IMAGE_SIZE, IMAGE_SIZE]);
    let [in_c, in_d] = [DISK_C, DISK_D].map(|image| Block { image, number: 7 });

    let first = core.handle(at(0), read(1, DISK_C, 7));
    let second = core.handle(at(0), read(2, DISK_D, 7));
    core.handle(at(10), Input::BlockFetched(in_d));
    let written = core.handle(at(20), Input::BlockWritten(in_d));
    let again = core.handle(at(30), read(3, DISK_C, 7));

    assert_eq!(without_timers(&first), [Action::Fetch(in_c)]);
    assert_eq!(without_timers(&second), [Action::Fetch(in_d)]);
    assert_eq!(written.actions[0], Action::Answer(ReadId(2)));
    assert!(matches!(
        kinds(&written)[1],
        EventKind::ReadAnswered { image: DISK_D, .. }
    ));
    assert_eq!(again.actions, []);
}

#[test]
fn background_takes_the_images_in_the_given_order() {
    let mut core = Core::new(&[3 * BLOCK_SIZE, 0, IMAGE_SIZE]);

    let started = core.handle(at(0), Input::StartBackground);
    let next = write(&mut core, at(10), DISK_C, 0);

    assert_eq!(
        pieces(&started),
        [
            (DISK_C, 0, 1),
            (DISK_C, 1, 1),
            (DISK_C, 2, 1),
            (ImageId(2), 0, 1)
        ]
    );
    assert_eq!(pieces(&next), [(ImageId(2), 1, 1)]);
}

#[test]
fn all_images_share_one_limit() {
    let mut core = Core::new(&[BLOCK_SIZE; 10]);

    let started = core.handle(at(0), Input::StartBackground);

    let requested: Vec<usize> = pieces(&started)
        .into_iter()
        .map(|(image, ..)| image.0)
        .collect();
    assert_eq!(requested, [0, 1, 2, 3]);
}

#[test]
fn read_of_one_image_holds_the_background_of_another() {
    let mut core = Core::new(&[IMAGE_SIZE, IMAGE_SIZE]);
    core.handle(at(0), Input::StartBackground);

    let arrived = core.handle(at(10), read(1, DISK_D, 50));
    let held = (0..4).flat_map(|number| {
        let step = write(&mut core, at(20), DISK_C, number);
        pieces(&step)
    });
    assert_eq!(held.count(), 0);
    let fetched = core.handle(
        at(60),
        Input::BlockFetched(Block {
            image: DISK_D,
            number: 50,
        }),
    );

    assert!(kinds(&arrived).contains(&EventKind::BackgroundHeld));
    assert_eq!(
        pieces(&fetched),
        [4, 5, 6, 7].map(|number| (DISK_C, number, 1))
    );
}

#[test]
fn background_is_held_only_while_an_image_has_blocks_left_to_request() {
    for (last_size, is_held) in [(BLOCK_SIZE, false), (IMAGE_SIZE, true)] {
        let mut core = Core::new(&[BLOCK_SIZE, last_size]);
        core.handle(at(0), Input::StartBackground);

        let arrived = core.handle(at(10), read(1, DISK_C, 0));

        let found = kinds(&arrived).contains(&EventKind::BackgroundHeld);
        assert_eq!(found, is_held);
    }
}

#[test]
fn every_image_is_saved_on_its_own() {
    let mut core = Core::new(&[IMAGE_SIZE, IMAGE_SIZE]);
    for (id, image) in [(1, DISK_C), (2, DISK_D)] {
        core.handle(at(0), read(id, image, id));
        write(&mut core, at(0), image, id);
    }

    let woke = core.handle(at(2_000), Input::Woke);
    let synced = core.handle(at(2_100), Input::DataSynced(DISK_D));
    let finished = core.handle(at(2_105), Input::AddedToMap(DISK_D));
    let other_synced = core.handle(at(3_000), Input::DataSynced(DISK_C));

    assert_eq!(
        woke.actions,
        [Action::SyncData(DISK_C), Action::SyncData(DISK_D)]
    );
    assert_eq!(
        kinds(&woke),
        [DISK_C, DISK_D].map(|image| EventKind::SaveStarted { image, blocks: 1 })
    );
    let added = |image, number| {
        [Action::AddToMap {
            image,
            blocks: vec![Block { image, number }],
        }]
    };
    assert_eq!(synced.actions, added(DISK_D, 2));
    assert_eq!(
        kinds(&finished),
        [EventKind::SaveFinished {
            image: DISK_D,
            blocks: 1,
            sync: at(100),
            map: at(5)
        }]
    );
    assert_eq!(other_synced.actions, added(DISK_C, 1));
}

#[test]
fn saved_blocks_belong_to_their_own_image() {
    let saved = [0, 1].map(|number| Block {
        image: DISK_D,
        number,
    });
    let mut core = Core::resume(&[BLOCK_SIZE, IMAGE_SIZE], saved);

    let started = core.handle(at(0), Input::StartBackground);

    assert_eq!(
        pieces(&started),
        [
            (DISK_C, 0, 1),
            (DISK_D, 2, 1),
            (DISK_D, 3, 1),
            (DISK_D, 4, 1)
        ]
    );
}

#[test]
fn speed_counts_the_real_size_of_the_last_block_of_each_image() {
    let mut core = Core::new(&[BLOCK_SIZE, 1]);
    core.handle(at(0), Input::StartBackground);
    core.handle(
        at(500),
        Input::BlockFetched(Block {
            image: DISK_C,
            number: 0,
        }),
    );

    let last = core.handle(
        at(1_000),
        Input::BlockFetched(Block {
            image: DISK_D,
            number: 0,
        }),
    );

    let average = u64::midpoint(2 * BLOCK_SIZE, 2);
    assert!(kinds(&last).contains(&EventKind::SpeedMeasured {
        average_bytes_per_second: average
    }));
}

#[test]
fn block_of_the_second_image_is_read_again_without_a_fetch() {
    let mut core = Core::new(&[BLOCK_SIZE, IMAGE_SIZE]);

    let first = core.handle(at(0), read(1, DISK_D, 50));
    write(&mut core, at(10), DISK_D, 50);
    let again = core.handle(at(20), read(2, DISK_D, 50));

    assert_eq!(without_timers(&first).len(), 1);
    assert_eq!(again.actions, [Action::Answer(ReadId(2))]);
}

#[test]
fn background_is_not_held_when_the_rest_is_saved() {
    let saved = [
        Block {
            image: DISK_C,
            number: 5,
        },
        Block {
            image: DISK_D,
            number: 0,
        },
    ];
    let mut core = Core::resume(&[6 * BLOCK_SIZE, BLOCK_SIZE], saved);
    core.handle(at(0), Input::StartBackground);

    let with_one_block_left = core.handle(at(10), read(1, DISK_C, 0));
    write(&mut core, at(20), DISK_C, 0);
    let with_nothing_left = core.handle(at(30), read(2, DISK_C, 1));

    let is_held = |step: &Step| kinds(step).contains(&EventKind::BackgroundHeld);
    assert!(is_held(&with_one_block_left));
    assert!(!is_held(&with_nothing_left));
}
