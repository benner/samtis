use std::time::Duration;

use samtis_core::{Block, Core, Input, Step};

pub trait Program {
    fn start(&mut self, image_sizes: &[u64], saved: Vec<Block>);
    fn handle(&mut self, now: Duration, input: Input) -> Step;

    fn waits_for_lost_lines(&self) -> bool {
        false
    }
}

impl Program for Core {
    fn start(&mut self, image_sizes: &[u64], saved: Vec<Block>) {
        *self = Self::resume(image_sizes, saved);
    }

    fn handle(&mut self, now: Duration, input: Input) -> Step {
        Self::handle(self, now, input)
    }
}
