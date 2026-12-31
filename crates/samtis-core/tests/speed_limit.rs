use std::num::NonZeroU64;
use std::time::Duration;

use samtis_core::{Action, BLOCK_SIZE, Core, ImageId, Input, ReadId, Step};

const IMAGE: ImageId = ImageId(0);

fn at(milliseconds: u64) -> Duration {
    Duration::from_millis(milliseconds)
}

fn limited(blocks_per_second: u64) -> Core {
    let mut core = Core::new(&[100 * BLOCK_SIZE, 100 * BLOCK_SIZE]);
    let limit = NonZeroU64::new(blocks_per_second * BLOCK_SIZE).unwrap();
    assert_eq!(
        core.handle(at(0), Input::LimitBackground(limit)),
        Step::default()
    );
    core
}

fn pieces(step: &Step) -> Vec<(u64, u64)> {
    let pieces = step.actions.iter().filter_map(|action| match action {
        Action::FetchInBackground { first, count } => Some((first.number, *count)),
        _ => None,
    });
    pieces.collect()
}

#[test]
fn next_piece_waits_for_the_time_of_the_last_one() {
    let mut core = limited(2);

    let started = core.handle(at(0), Input::StartBackground);
    let early = core.handle(at(499), Input::Woke);
    let in_time = core.handle(at(500), Input::Woke);

    assert_eq!(pieces(&started), [(0, 1)]);
    assert!(started.actions.contains(&Action::WakeAt(at(500))));
    assert_eq!(early, Step::default());
    assert_eq!(pieces(&in_time), [(1, 1)]);
    assert!(in_time.actions.contains(&Action::WakeAt(at(1000))));
}

#[test]
fn urgent_read_is_not_limited_and_does_not_count() {
    let mut core = limited(2);
    core.handle(at(0), Input::StartBackground);

    let read = Input::ReadArrived {
        image: IMAGE,
        read: ReadId(1),
        offset: 50 * BLOCK_SIZE,
        length: 4 * BLOCK_SIZE,
    };
    let urgent = core.handle(at(1), read);
    let is_fetch = |action: &&Action| matches!(action, Action::Fetch(_));
    assert_eq!(urgent.actions.iter().filter(is_fetch).count(), 4);
    for number in 50..54 {
        let block = samtis_core::Block {
            image: IMAGE,
            number,
        };
        core.handle(at(2), Input::BlockFetched(block));
    }

    assert_eq!(pieces(&core.handle(at(500), Input::Woke)), [(1, 1)]);
}
