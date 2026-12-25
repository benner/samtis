use core::time::Duration;

use crate::{Action, EventKind, ImageId, LONGEST_CONNECT_PAUSE, Step};

const FIRST_CONNECT_PAUSE: Duration = Duration::from_secs(1);
const MOST_DOUBLINGS: u32 = 6;

#[derive(Default)]
pub(crate) struct Trust {
    failed_attempts: u32,
    ready_since: Duration,
}

impl Trust {
    pub(crate) fn block_arrived(&mut self) {
        self.failed_attempts = 0;
    }

    fn attempts_before(&self, now: Duration) -> u32 {
        if now - self.ready_since >= LONGEST_CONNECT_PAUSE {
            0
        } else {
            self.failed_attempts
        }
    }
}

pub(crate) struct LostLine {
    image: ImageId,
    since: Duration,
    attempts: u32,
    attempts_before: u32,
    connect_at: Option<Duration>,
}

impl LostLine {
    pub(crate) fn new(now: Duration, image: ImageId, trust: &Trust, step: &mut Step) -> Self {
        let mut lost_line = Self {
            image,
            since: now,
            attempts: 0,
            attempts_before: trust.attempts_before(now),
            connect_at: None,
        };
        lost_line.schedule_next_attempt(now, step);
        lost_line
    }

    pub(crate) fn connect_failed(&mut self, now: Duration, step: &mut Step) {
        self.assert_connecting();
        let (image, pause) = (self.image, self.schedule_next_attempt(now, step));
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

    pub(crate) fn restored(self, now: Duration, step: &mut Step) -> Trust {
        self.assert_connecting();
        step.report(
            now,
            EventKind::LineRestored {
                image: self.image,
                lost_for: now - self.since,
                attempts: self.attempts,
            },
        );
        Trust {
            failed_attempts: self.attempts_before + self.attempts,
            ready_since: now,
        }
    }

    fn assert_connecting(&self) {
        assert!(self.connect_at.is_none(), "nobody asked to connect");
    }

    fn schedule_next_attempt(&mut self, now: Duration, step: &mut Step) -> Duration {
        let attempts = self.attempts_before + self.attempts;
        let doubled = FIRST_CONNECT_PAUSE * (1 << attempts.min(MOST_DOUBLINGS));
        let pause = doubled.min(LONGEST_CONNECT_PAUSE);
        self.connect_at = Some(now + pause);
        step.actions.push(Action::WakeAt(now + pause));
        pause
    }
}
