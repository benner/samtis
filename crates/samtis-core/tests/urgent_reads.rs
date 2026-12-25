use std::time::Duration;

use samtis_core::{
    Action, BLOCK_SIZE, Block, Core, EventKind, ImageId, Input, ReadId, SAVE_INTERVAL, Waited,
};

const IMAGE_SIZE: u64 = 10 * BLOCK_SIZE + 5;
const IMAGE: ImageId = ImageId(0);

fn numbered(number: u64) -> Block {
    let image = IMAGE;
    Block { image, number }
}

fn at(milliseconds: u64) -> Duration {
    Duration::from_millis(milliseconds)
}

fn read(read: u64, offset: u64, length: u64) -> Input {
    Input::ReadArrived {
        image: IMAGE,
        read: ReadId(read),
        offset,
        length,
    }
}

fn waited(core: &mut Core, milliseconds: u64, input: Input) -> Vec<(ReadId, Waited)> {
    core.handle(at(milliseconds), input)
        .events
        .into_iter()
        .filter_map(|event| match event.kind {
            EventKind::ReadAnswered { read, waited, .. } => Some((read, waited)),
            _ => None,
        })
        .collect()
}

fn core_with_block(block: u64) -> Core {
    let mut core = Core::new(&[IMAGE_SIZE]);
    core.handle(at(0), read(0, block * BLOCK_SIZE, 1));
    core.handle(at(0), Input::BlockFetched(numbered(block)));
    core.handle(at(0), Input::BlockWritten(numbered(block)));
    core
}

#[test]
fn missing_block_is_fetched_written_and_then_answered() {
    let mut core = Core::new(&[IMAGE_SIZE]);

    let arrived = core.handle(at(0), read(7, 3 * BLOCK_SIZE, BLOCK_SIZE));
    let fetched = core.handle(at(250), Input::BlockFetched(numbered(3)));
    let written = core.handle(at(251), Input::BlockWritten(numbered(3)));

    assert_eq!(
        arrived.actions,
        [Action::Fetch(numbered(3)), Action::WakeAt(at(15_000))]
    );
    assert_eq!(fetched.actions, [Action::Write(numbered(3))]);
    assert_eq!(
        written.actions,
        [
            Action::Answer(ReadId(7)),
            Action::WakeAt(at(251) + SAVE_INTERVAL)
        ]
    );
}

#[test]
fn events_tell_what_happened_to_a_read() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    let inputs = [
        (0, read(7, 0, 1)),
        (250, Input::BlockFetched(numbered(0))),
        (251, Input::BlockWritten(numbered(0))),
    ];

    let events: Vec<_> = inputs
        .into_iter()
        .flat_map(|(milliseconds, input)| core.handle(at(milliseconds), input).events)
        .map(|event| (event.at, event.kind))
        .collect();

    let (read, block) = (ReadId(7), numbered(0));
    let waited = Waited {
        line: at(250),
        disk: at(1),
    };
    assert_eq!(
        events,
        [
            (
                at(0),
                EventKind::ReadArrived {
                    image: IMAGE,
                    read,
                    offset: 0,
                    length: 1
                }
            ),
            (at(0), EventKind::FetchRequested { block, read }),
            (at(250), EventKind::BlockFetched(block)),
            (at(251), EventKind::BlockWritten(block)),
            (
                at(251),
                EventKind::ReadAnswered {
                    image: IMAGE,
                    read,
                    waited
                }
            ),
        ]
    );
    assert_eq!(waited.total(), at(251));
}

#[test]
fn block_that_is_here_is_answered_at_once() {
    let mut core = core_with_block(3);

    let step = core.handle(at(9), read(1, 3 * BLOCK_SIZE, BLOCK_SIZE));

    assert_eq!(step.actions, [Action::Answer(ReadId(1))]);
}

#[test]
fn only_missing_blocks_are_fetched() {
    let mut core = core_with_block(3);

    let step = core.handle(at(9), read(1, 2 * BLOCK_SIZE + 1, 2 * BLOCK_SIZE));

    assert_eq!(
        step.actions,
        [Action::Fetch(numbered(2)), Action::Fetch(numbered(4))]
    );
}

#[test]
fn two_readers_of_one_block_share_the_fetch() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    core.handle(at(0), read(1, 0, 10));

    let while_fetching = core.handle(at(100), read(2, 20, 10));
    core.handle(at(250), Input::BlockFetched(numbered(0)));
    let while_writing = core.handle(at(251), read(3, 40, 10));

    assert_eq!(while_fetching.actions, []);
    assert_eq!(while_writing.actions, []);
    assert_eq!(
        waited(&mut core, 253, Input::BlockWritten(numbered(0))),
        [
            (
                ReadId(1),
                Waited {
                    line: at(250),
                    disk: at(3)
                }
            ),
            (
                ReadId(2),
                Waited {
                    line: at(150),
                    disk: at(3)
                }
            ),
            (
                ReadId(3),
                Waited {
                    line: at(0),
                    disk: at(2)
                }
            ),
        ]
    );
}

#[test]
fn waiting_counts_as_line_while_any_block_is_on_the_way() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    core.handle(at(0), read(1, 0, 2 * BLOCK_SIZE));
    core.handle(at(100), Input::BlockFetched(numbered(0)));

    let after_first_write = waited(&mut core, 110, Input::BlockWritten(numbered(0)));
    core.handle(at(300), Input::BlockFetched(numbered(1)));
    let after_last_write = waited(&mut core, 305, Input::BlockWritten(numbered(1)));

    assert_eq!(after_first_write, []);
    assert_eq!(
        after_last_write,
        [(
            ReadId(1),
            Waited {
                line: at(300),
                disk: at(5)
            }
        )]
    );
}

#[test]
fn read_over_the_end_stops_at_the_last_block() {
    let mut core = Core::new(&[IMAGE_SIZE]);

    let step = core.handle(at(0), read(1, 10 * BLOCK_SIZE, u64::MAX));

    assert_eq!(
        step.actions,
        [Action::Fetch(numbered(10)), Action::WakeAt(at(15_000))]
    );
}

#[test]
fn read_without_bytes_is_answered_at_once() {
    for (offset, length) in [(0, 0), (IMAGE_SIZE, 1), (u64::MAX, u64::MAX)] {
        let mut core = Core::new(&[IMAGE_SIZE]);

        let step = core.handle(at(0), read(1, offset, length));

        assert_eq!(step.actions, [Action::Answer(ReadId(1))]);
    }
}

#[test]
#[should_panic(expected = "ReadId(1) is already waiting")]
fn read_id_is_not_reused_while_it_waits() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    core.handle(at(0), read(1, 0, 1));
    core.handle(at(0), read(1, 0, 1));
}

#[test]
#[should_panic(expected = "a fetched block was requested")]
fn block_nobody_asked_for_is_refused() {
    Core::new(&[IMAGE_SIZE]).handle(at(0), Input::BlockFetched(numbered(0)));
}

#[test]
#[should_panic(expected = "number: 0")]
fn block_is_not_fetched_twice() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    core.handle(at(0), read(1, 0, 1));
    core.handle(at(1), Input::BlockFetched(numbered(0)));
    core.handle(at(2), Input::BlockFetched(numbered(0)));
}

#[test]
#[should_panic(expected = "number: 0")]
fn block_is_not_written_before_it_is_fetched() {
    let mut core = Core::new(&[IMAGE_SIZE]);
    core.handle(at(0), read(1, 0, 1));
    core.handle(at(1), Input::BlockWritten(numbered(0)));
}
