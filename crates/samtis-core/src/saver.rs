use alloc::vec::Vec;
use core::mem;
use core::time::Duration;

use crate::{Action, BLOCK_SIZE, Block, EventKind, ImageId, SAVE_INTERVAL, SAVE_SIZE, Step};

struct Save {
    blocks: Vec<Block>,
    started: Duration,
    synced: Option<Duration>,
}

pub(crate) struct Saver {
    image: ImageId,
    waiting: Vec<Block>,
    waiting_since: Duration,
    running: Option<Save>,
    is_stopping: bool,
}

impl Saver {
    pub(crate) fn new(image: ImageId) -> Self {
        Self {
            image,
            waiting: Vec::new(),
            waiting_since: Duration::ZERO,
            running: None,
            is_stopping: false,
        }
    }

    pub(crate) fn block_written(&mut self, now: Duration, block: Block, step: &mut Step) {
        if self.waiting.is_empty() {
            self.waiting_since = now;
            step.actions.push(Action::WakeAt(now + SAVE_INTERVAL));
        }
        self.waiting.push(block);
        self.start_if_due(now, step);
    }

    pub(crate) fn save_at_once(&mut self, now: Duration, step: &mut Step) {
        self.is_stopping = true;
        self.start_if_due(now, step);
    }

    pub(crate) fn is_idle(&self) -> bool {
        self.running.is_none() && self.waiting.is_empty()
    }

    pub(crate) fn give_up(&mut self) -> Vec<Block> {
        let running = self.running.take().map(|save| save.blocks);
        let mut not_saved = running.unwrap_or_default();
        not_saved.append(&mut self.waiting);
        not_saved
    }

    pub(crate) fn start_if_due(&mut self, now: Duration, step: &mut Step) {
        let full = self.waiting.len() as u64 * BLOCK_SIZE >= SAVE_SIZE;
        let old = now - self.waiting_since >= SAVE_INTERVAL;
        if self.running.is_some() || self.waiting.is_empty() || !(full || old || self.is_stopping) {
            return;
        }
        let blocks = mem::take(&mut self.waiting);
        step.report(
            now,
            EventKind::SaveStarted {
                image: self.image,
                blocks: blocks.len() as u64,
            },
        );
        step.actions.push(Action::SyncData(self.image));
        self.running = Some(Save {
            blocks,
            started: now,
            synced: None,
        });
    }

    pub(crate) fn data_synced(&mut self, now: Duration, step: &mut Step) {
        let save = self.running.as_mut().expect("a sync is running");
        assert!(save.synced.is_none(), "the data is already synced");
        save.synced = Some(now);
        step.actions.push(Action::AddToMap {
            image: self.image,
            blocks: save.blocks.clone(),
        });
    }

    pub(crate) fn added_to_map(&mut self, now: Duration, step: &mut Step) {
        let save = self
            .running
            .take()
            .expect("blocks are being added to the map");
        let synced = save.synced.expect("the data is synced before the map");
        step.report(
            now,
            EventKind::SaveFinished {
                image: self.image,
                blocks: save.blocks.len() as u64,
                sync: synced - save.started,
                map: now - synced,
            },
        );
        self.start_if_due(now, step);
    }
}
