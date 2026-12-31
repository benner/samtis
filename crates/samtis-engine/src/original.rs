use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

use samtis_core::ImageId;
use samtis_store::FileState;

use crate::message::Message;
use crate::source::Source;

pub(crate) struct Original {
    pub(crate) source: Arc<dyn Source>,
    state: FileState,
    is_complete: AtomicBool,
}

impl Original {
    pub(crate) fn new(source: Arc<dyn Source>, state: FileState, is_complete: bool) -> Self {
        Self {
            source,
            state,
            is_complete: AtomicBool::new(is_complete),
        }
    }

    pub(crate) fn completed(&self) {
        self.is_complete.store(true, Ordering::SeqCst);
    }

    pub(crate) fn change(&self, now: FileState) -> Option<String> {
        let is_needed = !self.is_complete.load(Ordering::SeqCst);
        let before = self.state;
        (is_needed && before.is_changed_to(now))
            .then(|| format!("the original was changed: now {now}, before {before}"))
    }

    pub(crate) fn change_now(&self) -> Option<String> {
        let now = self.source.state().ok()?;
        self.change(now)
    }
}

pub(crate) fn watch(
    originals: &[Arc<Original>],
    pause: Duration,
    messages: &Sender<Message>,
    stopped: &Receiver<()>,
) {
    while stopped.recv_timeout(pause) == Err(RecvTimeoutError::Timeout) {
        for (position, original) in originals.iter().enumerate() {
            if original.is_complete.load(Ordering::SeqCst) {
                continue;
            }
            if let Some(change) = original.change_now() {
                original.completed();
                let image = ImageId(position);
                let _ = messages.send(Message::Changed { image, change });
            }
        }
    }
}
