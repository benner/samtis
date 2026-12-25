use core::time::Duration;

use crate::{Action, EventKind, ImageId, SILENCE_LIMIT, Step};

#[derive(Default)]
pub(crate) struct Silence {
    blocks_on_the_way: u64,
    since: Duration,
    check_at: Option<Duration>,
    is_disconnecting: bool,
}

impl Silence {
    pub(crate) fn blocks_requested(&mut self, now: Duration, count: u64, step: &mut Step) {
        if self.blocks_on_the_way == 0 {
            self.since = now;
        }
        self.blocks_on_the_way += count;
        if self.check_at.is_none() && !self.is_disconnecting {
            self.schedule_check(step);
        }
    }

    pub(crate) fn block_arrived(&mut self, now: Duration) {
        self.blocks_on_the_way -= 1;
        self.since = now;
    }

    pub(crate) fn check_if_due(&mut self, now: Duration, image: ImageId, step: &mut Step) {
        if self.check_at.is_none_or(|check_at| now < check_at) {
            return;
        }
        self.check_at = None;
        if self.blocks_on_the_way == 0 {
            return;
        }
        let silent_for = now - self.since;
        if silent_for < SILENCE_LIMIT {
            self.schedule_check(step);
            return;
        }
        self.is_disconnecting = true;
        step.actions.push(Action::Disconnect(image));
        step.report(now, EventKind::LineSilent { image, silent_for });
    }

    fn schedule_check(&mut self, step: &mut Step) {
        let check_at = self.since + SILENCE_LIMIT;
        self.check_at = Some(check_at);
        step.actions.push(Action::WakeAt(check_at));
    }
}
