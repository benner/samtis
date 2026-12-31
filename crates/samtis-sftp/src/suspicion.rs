use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

const LOSSES_UNTIL_ALONE: u32 = 2;

#[derive(Default)]
struct Losses {
    block: u64,
    in_a_row: u32,
}

#[derive(Clone, Default)]
pub(crate) struct Suspicion(Arc<Mutex<Losses>>);

impl Suspicion {
    fn losses(&self) -> MutexGuard<'_, Losses> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn add(&self, block: u64) {
        let mut losses = self.losses();
        let before = if losses.block == block {
            losses.in_a_row
        } else {
            0
        };
        *losses = Losses {
            block,
            in_a_row: before + 1,
        };
    }

    pub(crate) fn needs_own_connection(&self) -> bool {
        self.losses().in_a_row >= LOSSES_UNTIL_ALONE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_block_that_costs_two_connections_in_a_row_needs_its_own() {
        let suspicion = Suspicion::default();

        let needs = [0, 7, 7, 7, 8, 7, 7].map(|block| {
            suspicion.add(block);
            suspicion.needs_own_connection()
        });

        assert_eq!(needs, [false, false, true, true, false, false, true]);
    }
}
