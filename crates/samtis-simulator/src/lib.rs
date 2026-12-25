mod checker;
mod conditions;
mod disk;
mod program;
mod random;
mod simulation;

use samtis_core::{Block, ImageId};

pub use checker::Problem;
pub use conditions::{Conditions, PlannedRead};
pub use disk::{Crash, Interrupted};
pub use program::Program;
pub use simulation::{Failure, Report, Restart, run, run_in, run_with};

const IMAGE: ImageId = ImageId(0);

const fn numbered(number: u64) -> Block {
    let image = IMAGE;
    Block { image, number }
}
