use core::time::Duration;

use crate::{Action, EventKind, ImageId, LONGEST_CONNECT_PAUSE, Step};

const FIRST_CONNECT_PAUSE: Duration = Duration::from_secs(1);
const MOST_DOUBLINGS: u32 = 6;

pub(crate) struct LostLine {
    image: ImageId,
    since: Duration,
    attempts: u32,
    connect_at: Option<Duration>,
}

impl LostLine {
    pub(crate) fn new(now: Duration, image: ImageId, step: &mut Step) -> Self {
        let mut lost_line = Self {
            image,
            since: now,
            attempts: 0,
            connect_at: None,
        };
        lost_line.pause(now, step);
        lost_line
    }

    pub(crate) fn connect_failed(&mut self, now: Duration, step: &mut Step) {
        assert!(self.connect_at.is_none(), "nobody asked to connect");
        let (image, pause) = (self.image, self.pause(now, step));
        step.report(now, EventKind::ConnectFailed { image, pause });
    }

    pub(crate) fn connect_if_due(&mut self, now: Duration, step: &mut Step) {
        if self.connect_at.is_none_or(|connect_at| now < connect_at) {
            return;
        }
        self.connect_at = None;
        self.attempts += 1;
        let (image, attempt) = (self.image, self.attempts);
        step.actions.push(Action::Connect(image));
        step.report(now, EventKind::ConnectStarted { image, attempt });
    }

    pub(crate) fn restored(self, now: Duration, step: &mut Step) {
        step.report(
            now,
            EventKind::LineRestored {
                image: self.image,
                lost_for: now - self.since,
                attempts: self.attempts,
            },
        );
    }

    fn pause(&mut self, now: Duration, step: &mut Step) -> Duration {
        let doubled = FIRST_CONNECT_PAUSE * (1 << self.attempts.min(MOST_DOUBLINGS));
        let pause = doubled.min(LONGEST_CONNECT_PAUSE);
        self.connect_at = Some(now + pause);
        step.actions.push(Action::WakeAt(now + pause));
        pause
    }
}
