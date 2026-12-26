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

fn read(number: u64) -> Input {
    Input::ReadArrived {
        image: IMAGE,
        read: ReadId(number),
        offset: number * BLOCK_SIZE,
        length: BLOCK_SIZE,
    }
}

fn blamed(step: &Step) -> Vec<EventKind> {
    let kinds = step.events.iter().map(|event| event.kind);
    let is_blame = |kind: &EventKind| {
        matches!(
            kind,
            EventKind::BlockSuspected { .. } | EventKind::BlockUnreadable(_)
        )
    };
    kinds.filter(is_blame).collect()
}

fn suspected(number: u64, attempt: u32) -> EventKind {
    let block = block(number);
    EventKind::BlockSuspected { block, attempt }
}

fn lose_and_reconnect(core: &mut Core, second: u64) -> (Vec<EventKind>, Step) {
    let lost = core.handle(at(second), Input::LineLost(IMAGE));
    core.handle(at(second + 60), Input::Woke);
    let ready = core.handle(at(second + 60), Input::LineReady(IMAGE));
    (blamed(&lost), ready)
}

#[test]
fn background_goes_past_a_block_that_stalls_three_lines() {
    let mut core = Core::new(&[3 * BLOCK_SIZE]);
    core.handle(at(0), Input::StartBackground);

    let (first, _) = lose_and_reconnect(&mut core, 15);
    let (second, _) = lose_and_reconnect(&mut core, 90);
    let (third, ready) = lose_and_reconnect(&mut core, 165);

    assert_eq!(first, [suspected(0, 1)]);
    assert_eq!(second, [suspected(0, 2)]);
    assert_eq!(
        third,
        [suspected(0, 3), EventKind::BlockUnreadable(block(0))]
    );
    let requested: Vec<&Action> = ready
        .actions
        .iter()
        .filter(|action| !matches!(action, Action::WakeAt(_)))
        .collect();
    let fetch = |number| Action::FetchInBackground {
        first: block(number),
        count: 1,
    };
    assert_eq!(requested, [&fetch(1), &fetch(2)]);
}

#[test]
fn no_block_is_blamed_after_an_answer() {
    for answer in [
        Input::BlockFetched(block(0)),
        Input::BlockRejected(block(0)),
    ] {
        let mut core = Core::new(&[3 * BLOCK_SIZE]);
        core.handle(at(0), Input::StartBackground);
        core.handle(at(1), answer);

        let (blamed, _) = lose_and_reconnect(&mut core, 16);

        assert_eq!(blamed, []);
    }
}

#[test]
fn no_block_is_blamed_when_nothing_was_requested() {
    let mut core = Core::new(&[3 * BLOCK_SIZE]);

    let (blamed, _) = lose_and_reconnect(&mut core, 16);

    assert_eq!(blamed, []);
}

#[test]
fn block_that_a_read_waits_for_is_not_blamed() {
    let mut core = Core::new(&[3 * BLOCK_SIZE]);
    core.handle(at(0), read(1));

    let lost = core.handle(at(15), Input::LineLost(IMAGE));

    assert_eq!(blamed(&lost), []);
}
