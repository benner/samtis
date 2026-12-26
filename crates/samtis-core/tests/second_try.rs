use std::time::Duration;

use samtis_core::{Action, BLOCK_SIZE, Block, Core, EventKind, ImageId, Input, ReadId, Step};

const IMAGE: ImageId = ImageId(0);

fn at(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

fn block(number: u64) -> Block {
    let image = IMAGE;
    Block { image, number }
}

fn arrive(core: &mut Core, second: u64, number: u64) -> Step {
    core.handle(at(second), Input::BlockFetched(block(number)));
    core.handle(at(second), Input::BlockWritten(block(number)))
}

fn give_up(core: &mut Core, second: u64, number: u64) -> Step {
    core.handle(at(second), Input::BlockRejected(block(number)));
    core.handle(at(second), Input::BlockRejected(block(number)));
    core.handle(at(second + 1), Input::Woke);
    core.handle(at(second + 1), Input::BlockRejected(block(number)))
}

fn retried(step: &Step) -> Option<u64> {
    step.events.iter().find_map(|event| match event.kind {
        EventKind::UnreadableRetried { blocks, .. } => Some(blocks),
        _ => None,
    })
}

fn fetch(number: u64) -> Action {
    let first = block(number);
    Action::FetchInBackground { first, count: 1 }
}

#[test]
fn unreadable_block_is_tried_once_more_when_the_rest_is_here() {
    let mut core = Core::new(&[3 * BLOCK_SIZE]);
    core.handle(at(0), Input::StartBackground);
    arrive(&mut core, 0, 0);
    let given_up = give_up(&mut core, 0, 1);

    let rest = arrive(&mut core, 5, 2);
    let given_up_again = give_up(&mut core, 6, 1);

    assert_eq!(retried(&given_up), None);
    assert_eq!(retried(&rest), Some(1));
    assert!(rest.actions.contains(&fetch(1)));
    assert_eq!(retried(&given_up_again), None);
    assert_eq!(core.handle(at(9), Input::StartBackground).actions, []);
}

#[test]
fn second_try_waits_for_other_bad_blocks() {
    let mut core = Core::new(&[2 * BLOCK_SIZE]);
    core.handle(at(0), Input::StartBackground);
    core.handle(at(0), Input::BlockRejected(block(0)));
    core.handle(at(0), Input::BlockRejected(block(0)));
    core.handle(at(1), Input::BlockRejected(block(1)));
    core.handle(at(1), Input::BlockRejected(block(1)));
    core.handle(at(1), Input::Woke);

    let first = core.handle(at(1), Input::BlockRejected(block(0)));
    core.handle(at(2), Input::Woke);
    let second = core.handle(at(2), Input::BlockRejected(block(1)));

    assert_eq!(retried(&first), None);
    assert_eq!(retried(&second), Some(2));
}

#[test]
fn block_that_a_read_got_meanwhile_is_not_tried_again() {
    let mut core = Core::new(&[2 * BLOCK_SIZE]);
    core.handle(at(0), Input::StartBackground);
    give_up(&mut core, 0, 0);
    core.handle(
        at(2),
        Input::ReadArrived {
            image: IMAGE,
            read: ReadId(1),
            offset: 0,
            length: 1,
        },
    );
    arrive(&mut core, 2, 0);

    let rest = arrive(&mut core, 3, 1);

    assert_eq!(retried(&rest), None);
}

#[test]
fn nothing_is_tried_again_without_the_background() {
    let mut core = Core::new(&[BLOCK_SIZE]);
    core.handle(
        at(0),
        Input::ReadArrived {
            image: IMAGE,
            read: ReadId(1),
            offset: 0,
            length: 1,
        },
    );

    let given_up = give_up(&mut core, 0, 0);

    assert_eq!(retried(&given_up), None);
}
