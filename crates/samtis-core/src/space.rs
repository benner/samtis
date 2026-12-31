use core::time::Duration;

use crate::{Action, EventKind, SPACE_CHECK_INTERVAL, Step};

#[derive(Default)]
pub(crate) struct Space {
    pub(crate) is_low: bool,
    is_checking: bool,
    check_at: Option<Duration>,
}

impl Space {
    pub(crate) fn check(&mut self, step: &mut Step) {
        if !self.is_checking && self.check_at.is_none() {
            self.is_checking = true;
            step.actions.push(Action::CheckSpace);
        }
    }

    pub(crate) fn check_if_due(&mut self, now: Duration, step: &mut Step) {
        if self.check_at.is_some_and(|check_at| now >= check_at) {
            self.check_at = None;
            self.check(step);
        }
    }

    pub(crate) fn checked(&mut self, now: Duration, is_low: bool, step: &mut Step) {
        self.is_checking = false;
        if is_low {
            let check_at = now + SPACE_CHECK_INTERVAL;
            self.check_at = Some(check_at);
            step.actions.push(Action::WakeAt(check_at));
        }
        if is_low != self.is_low {
            self.is_low = is_low;
            let event = [EventKind::SpaceIsFree, EventKind::SpaceIsLow][usize::from(is_low)];
            step.report(now, event);
        }
    }
}
