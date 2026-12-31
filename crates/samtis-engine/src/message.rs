use std::io;
use std::sync::mpsc::Sender;

use samtis_core::{Block, ImageId};

use crate::source::Line;

pub(crate) enum Message {
    Read {
        image: ImageId,
        offset: u64,
        length: u64,
        reply: Sender<bool>,
    },
    StartBackground,
    Pause(ImageId),
    Resume(ImageId),
    Answer {
        block: Block,
        line: u64,
        bytes: io::Result<Vec<u8>>,
    },
    LineAlive {
        image: ImageId,
        line: u64,
    },
    LineLost {
        image: ImageId,
        line: u64,
    },
    Connected {
        image: ImageId,
        line: u64,
        result: io::Result<Box<dyn Line>>,
    },
    Written(Block),
    Synced(ImageId),
    AddedToMap(ImageId),
    Changed {
        image: ImageId,
        change: String,
    },
    DiskFailed {
        image: ImageId,
        error: io::Error,
    },
    Stop,
}
