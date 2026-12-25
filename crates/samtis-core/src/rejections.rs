use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::time::Duration;

use crate::{BLOCK_ATTEMPTS, RETRY_PAUSE};

struct Rejection {
    attempts: u32,
    retry_at: Option<Duration>,
}

pub(crate) enum Verdict {
    RetryNow,
    RetryAt(Duration),
    GiveUp,
}

#[derive(Default)]
pub(crate) struct Rejections {
    blocks: BTreeMap<u64, Rejection>,
}

impl Rejections {
    pub(crate) fn add(&mut self, now: Duration, number: u64) -> (u32, Verdict) {
        let rejection = self.blocks.entry(number).or_insert(Rejection {
            attempts: 0,
            retry_at: None,
        });
        rejection.attempts += 1;
        let attempts = rejection.attempts;
        if attempts == BLOCK_ATTEMPTS {
            self.blocks.remove(&number);
            return (attempts, Verdict::GiveUp);
        }
        if attempts == 1 {
            return (attempts, Verdict::RetryNow);
        }
        let retry_at = now + RETRY_PAUSE;
        rejection.retry_at = Some(retry_at);
        (attempts, Verdict::RetryAt(retry_at))
    }

    pub(crate) fn forget(&mut self, number: u64) {
        self.blocks.remove(&number);
    }

    pub(crate) fn is_paused(&self, number: u64) -> bool {
        let rejection = self.blocks.get(&number);
        rejection.is_some_and(|rejection| rejection.retry_at.is_some())
    }

    pub(crate) fn take_due(&mut self, now: Duration) -> Vec<u64> {
        let mut due = Vec::new();
        for (&number, rejection) in &mut self.blocks {
            if rejection.retry_at.is_some_and(|retry_at| now >= retry_at) {
                rejection.retry_at = None;
                due.push(number);
            }
        }
        due
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_that_arrived_takes_no_memory() {
        let mut rejections = Rejections::default();
        rejections.add(Duration::ZERO, 7);

        rejections.forget(7);

        assert!(rejections.blocks.is_empty());
    }
}
