use std::time::Duration;

use samtis_core::{Action, BLOCK_SIZE, Core, EventKind, ImageId, Input, ReadId, Step};

const NOW: Duration = Duration::ZERO;
const C: ImageId = ImageId(0);
const D: ImageId = ImageId(1);

fn kinds(step: &Step) -> Vec<EventKind> {
    step.events.iter().map(|event| event.kind).collect()
}

fn background_images(step: &Step) -> Vec<ImageId> {
    let images = step.actions.iter().filter_map(|action| match action {
        Action::FetchInBackground { first, .. } => Some(first.image),
        _ => None,
    });
    images.collect()
}

#[test]
fn paused_image_is_left_out_until_it_is_resumed() {
    let mut core = Core::new(&[BLOCK_SIZE, BLOCK_SIZE]);

    let paused = core.handle(NOW, Input::Pause(C));
    let again = core.handle(NOW, Input::Pause(C));
    let started = core.handle(NOW, Input::StartBackground);
    let resumed = core.handle(NOW, Input::Resume(C));
    let resumed_again = core.handle(NOW, Input::Resume(C));

    assert_eq!(kinds(&paused), [EventKind::Paused(C)]);
    assert_eq!(background_images(&started), [D]);
    assert_eq!(kinds(&resumed)[0], EventKind::Resumed(C));
    assert_eq!(background_images(&resumed), [C]);
    assert_eq!([again, resumed_again], [Step::default(), Step::default()]);
}

#[test]
fn read_of_a_paused_image_is_fetched_at_once() {
    let mut core = Core::new(&[100 * BLOCK_SIZE]);
    core.handle(NOW, Input::StartBackground);
    core.handle(NOW, Input::Pause(C));

    let read = Input::ReadArrived {
        image: C,
        read: ReadId(1),
        offset: 50 * BLOCK_SIZE,
        length: 1,
    };
    let step = core.handle(NOW, read);

    assert!(matches!(step.actions[0], Action::Fetch(block) if block.number == 50));
    assert!(!kinds(&step).contains(&EventKind::BackgroundHeld));
}
