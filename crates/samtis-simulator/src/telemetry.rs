use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use samtis_core::{Action, BLOCK_SIZE, Block, Event, EventKind, ImageId, Input};

use crate::checker::Problem;

struct Save {
    started: Duration,
    synced: Duration,
    reported_blocks: Option<u64>,
    added_blocks: Option<u64>,
}

#[derive(Clone, Copy)]
pub(crate) struct Line {
    pub(crate) read_waits: bool,
    pub(crate) blocks_are_missing: bool,
}

#[derive(Default)]
pub(crate) struct Telemetry {
    fastest: u64,
    expected: Option<EventKind>,
    requested: BTreeMap<Block, Duration>,
    in_background: BTreeSet<Block>,
    blocks_in_flight: u64,
    round_trip: Duration,
    shortest_round_trip: Option<Duration>,
    background_started: bool,
    held_since: Option<Duration>,
    saves: BTreeMap<ImageId, Save>,
}

impl Telemetry {
    pub(crate) fn new(bytes_per_second: u64) -> Self {
        Self {
            fastest: (bytes_per_second + 2 * BLOCK_SIZE) * 101 / 100,
            ..Self::default()
        }
    }

    pub(crate) fn restarted(&mut self) {
        *self = Self {
            fastest: self.fastest,
            ..Self::default()
        };
    }

    pub(crate) fn input(&mut self, now: Duration, input: Input) {
        self.expected = match input {
            Input::ReadArrived {
                image,
                read,
                offset,
                length,
            } => Some(EventKind::ReadArrived {
                image,
                read,
                offset,
                length,
            }),
            Input::BlockFetched(block) => {
                self.round_trip = now - self.requested[&block];
                Some(EventKind::BlockFetched(block))
            }
            Input::BlockWritten(block) => {
                self.blocks_in_flight -= u64::from(self.in_background.remove(&block));
                Some(EventKind::BlockWritten(block))
            }
            Input::DataSynced(image) => {
                self.saves.entry(image).and_modify(|save| save.synced = now);
                None
            }
            Input::AddedToMap(image) => {
                self.saves
                    .remove(&image)
                    .map(|save| EventKind::SaveFinished {
                        image,
                        blocks: save.added_blocks.unwrap_or_default(),
                        sync: save.synced - save.started,
                        map: now - save.synced,
                    })
            }
            Input::StartBackground => {
                self.background_started = true;
                None
            }
            Input::Woke => None,
        };
    }

    pub(crate) fn action(&mut self, now: Duration, action: &Action) {
        match action {
            Action::Fetch(block) => {
                self.requested.insert(*block, now);
            }
            Action::FetchInBackground { first, count } => {
                for number in first.number..first.number + count {
                    let block = Block { number, ..*first };
                    self.requested.insert(block, now);
                    self.in_background.insert(block);
                }
            }
            Action::SyncData(image) => {
                let save = Save {
                    started: now,
                    synced: now,
                    reported_blocks: None,
                    added_blocks: None,
                };
                self.saves.insert(*image, save);
            }
            Action::AddToMap { image, blocks } => {
                if let Some(save) = self.saves.get_mut(image) {
                    save.added_blocks = Some(blocks.len() as u64);
                }
            }
            Action::Write(_) | Action::Answer(_) | Action::WakeAt(_) => {}
        }
    }

    pub(crate) fn event(&mut self, now: Duration, event: Event, line: Line) -> Result<(), Problem> {
        let is_true = match event.kind {
            EventKind::ReadArrived { .. }
            | EventKind::BlockFetched(_)
            | EventKind::BlockWritten(_)
            | EventKind::SaveFinished { .. } => self.expected.take() == Some(event.kind),
            EventKind::BackgroundRequested {
                count,
                blocks_in_flight,
                ..
            } => {
                self.blocks_in_flight += count;
                blocks_in_flight == self.blocks_in_flight
            }
            EventKind::BackgroundHeld => {
                let is_new = self.held_since.replace(now).is_none();
                is_new && line.read_waits && line.blocks_are_missing
            }
            EventKind::BackgroundReleased { held } => {
                let real = self.held_since.take().map(|since| now - since);
                real == Some(held) && !line.read_waits
            }
            EventKind::RoundTripMeasured { shortest } => {
                let previous = self.shortest_round_trip.replace(shortest);
                shortest == self.round_trip && previous.is_none_or(|previous| shortest < previous)
            }
            EventKind::SpeedMeasured {
                average_bytes_per_second,
            } => average_bytes_per_second <= self.fastest,
            EventKind::SaveStarted { image, blocks } => {
                self.saves.get_mut(&image).is_some_and(|save| {
                    save.started == now && save.reported_blocks.replace(blocks).is_none()
                })
            }
            EventKind::FetchRequested { .. }
            | EventKind::FetchShared { .. }
            | EventKind::ReadAnswered { .. } => true,
        };
        if is_true && event.at == now {
            Ok(())
        } else {
            Err(Problem::WrongEvent(event.kind))
        }
    }

    pub(crate) fn step_finished(&self, line: Line) -> Result<(), Problem> {
        if let Some(expected) = self.expected {
            return Err(Problem::EventMissing(expected));
        }
        let must_be_held = self.background_started && line.read_waits && line.blocks_are_missing;
        if must_be_held && self.held_since.is_none() {
            return Err(Problem::EventMissing(EventKind::BackgroundHeld));
        }
        for (image, save) in &self.saves {
            let is_true = save.added_blocks.is_none() || save.added_blocks == save.reported_blocks;
            if !is_true {
                return Err(Problem::WrongSaveSize(*image));
            }
        }
        if self.held_since.is_some() && !line.read_waits {
            return Err(Problem::HeldTooLong);
        }
        Ok(())
    }
}
