use alloc::collections::BTreeSet;
use core::ops::Range;
use core::time::Duration;

use crate::{ANSWER_TIME_LIMIT, Action, Block, EventKind, ImageId, SILENCE_LIMIT, Step};

#[derive(Default)]
pub(crate) struct Silence {
    on_the_way: BTreeSet<(Duration, u64)>,
    since: Duration,
    newest_answered: Duration,
    has_answer: bool,
    check_at: Option<Duration>,
    is_disconnecting: bool,
}

impl Silence {
    pub(crate) fn blocks_requested(&mut self, now: Duration, blocks: Range<u64>, step: &mut Step) {
        if self.on_the_way.is_empty() {
            self.since = now;
        }
        self.on_the_way.extend(blocks.map(|number| (now, number)));
        if self.check_at.is_none() && !self.is_disconnecting {
            self.schedule_check(now, step);
        }
    }

    pub(crate) fn block_arrived(&mut self, now: Duration, requested: Duration, number: u64) {
        self.on_the_way.remove(&(requested, number));
        self.newest_answered = self.newest_answered.max(requested);
        self.bytes_arrived(now);
    }

    pub(crate) fn bytes_arrived(&mut self, now: Duration) {
        self.has_answer = true;
        self.since = now;
    }

    pub(crate) fn oldest_without_any_answer(&self) -> Option<u64> {
        let oldest = self.on_the_way.first().filter(|_| !self.has_answer);
        oldest.map(|&(_, number)| number)
    }

    pub(crate) fn check_if_due(&mut self, now: Duration, image: ImageId, step: &mut Step) {
        if self.check_at.is_none_or(|check_at| now < check_at) {
            return;
        }
        self.check_at = None;
        let Some(&(requested, number)) = self.on_the_way.first() else {
            return;
        };
        let (silent_for, waited) = (now - self.since, now - requested);
        let problem = if silent_for >= SILENCE_LIMIT {
            EventKind::LineSilent { image, silent_for }
        } else if requested < self.newest_answered && waited >= ANSWER_TIME_LIMIT {
            let block = Block { image, number };
            EventKind::AnswerLost { block, waited }
        } else {
            self.schedule_check(now, step);
            return;
        };
        self.is_disconnecting = true;
        step.actions.push(Action::Disconnect(image));
        step.report(now, problem);
    }

    fn schedule_check(&mut self, now: Duration, step: &mut Step) {
        let oldest = self.on_the_way.first();
        let lost_at = oldest.map(|(requested, _)| *requested + ANSWER_TIME_LIMIT);
        let silent_at = self.since + SILENCE_LIMIT;
        let check_at = lost_at
            .filter(|&lost_at| lost_at > now)
            .map_or(silent_at, |lost_at| lost_at.min(silent_at));
        self.check_at = Some(check_at);
        step.actions.push(Action::WakeAt(check_at));
    }
}
