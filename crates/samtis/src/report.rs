use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Instant;

use samtis_core::{BLOCK_SIZE, Block, EventKind, ImageId};
use samtis_engine::Image;

use crate::speed::Speed;
use crate::status::{ImageState, ImageStatus, Status};

struct Progress {
    name: String,
    line_name: String,
    size: u64,
    blocks: u64,
    blocks_here: u64,
    blocks_saved: u64,
    has_line: bool,
    is_paused: bool,
    failure: Option<ImageState>,
}

impl Progress {
    fn percent(&self) -> u64 {
        (self.blocks_here * 100)
            .checked_div(self.blocks)
            .unwrap_or(100)
    }

    fn status(&self, unreadable_blocks: u64) -> ImageStatus {
        let state = if let Some(failure) = self.failure {
            failure
        } else if self.blocks_saved == self.blocks {
            ImageState::Complete
        } else if self.has_line {
            ImageState::Incomplete
        } else {
            ImageState::NoConnection
        };
        let bytes = |blocks: u64| (blocks * BLOCK_SIZE).min(self.size);
        ImageStatus {
            name: self.name.clone(),
            state,
            is_paused: self.is_paused,
            size: self.size,
            bytes_here: bytes(self.blocks_here),
            bytes_saved: bytes(self.blocks_saved),
            unreadable_blocks,
        }
    }
}

pub(crate) struct Report {
    images: Vec<Progress>,
    lost_lines: BTreeMap<String, Option<ImageId>>,
    unreadable: BTreeSet<Block>,
    space_is_low: bool,
    started: Instant,
    speed: Speed,
}

impl Report {
    pub(crate) fn new<'a>(images: impl Iterator<Item = &'a Image>) -> Self {
        let images = images.map(|image| Progress {
            name: image.name.clone(),
            line_name: image.line_name.clone(),
            size: image.size,
            blocks: image.size.div_ceil(BLOCK_SIZE),
            blocks_here: image.blocks_at_start,
            blocks_saved: image.blocks_at_start,
            has_line: true,
            is_paused: false,
            failure: None,
        });
        Self {
            images: images.collect(),
            lost_lines: BTreeMap::new(),
            unreadable: BTreeSet::new(),
            space_is_low: false,
            started: Instant::now(),
            speed: Speed::default(),
        }
    }

    pub(crate) fn start(&self, mount: &Path) -> Vec<String> {
        let line = |image: &Progress| {
            let path = mount.join(&image.name);
            format!("{}: {}% is here", path.display(), image.percent())
        };
        self.images.iter().map(line).collect()
    }

    pub(crate) fn status(&self) -> Status {
        let images = (0..).map(ImageId).zip(&self.images);
        let images = images.map(|(id, image)| {
            let unreadable = self.unreadable.iter().filter(|block| block.image == id);
            image.status(unreadable.count() as u64)
        });
        Status {
            bytes_per_second: self.speed.bytes_per_second(self.started.elapsed()),
            disk_space_is_low: self.space_is_low,
            images: images.collect(),
        }
    }

    fn note(&mut self, event: &EventKind) {
        match event {
            EventKind::BlockWritten(block) => {
                self.unreadable.remove(block);
                self.speed.add(self.started.elapsed(), BLOCK_SIZE);
            }
            EventKind::BlockUnreadable(block) => {
                self.unreadable.insert(*block);
            }
            EventKind::UnreadableRetried { image, .. } => {
                self.unreadable.retain(|block| block.image != *image);
            }
            EventKind::LineLost { image, .. } => self.images[image.0].has_line = false,
            EventKind::LineRestored { image, .. } => self.images[image.0].has_line = true,
            EventKind::DiskFailed { image, .. } => {
                self.images[image.0].failure = Some(ImageState::DiskFailed);
            }
            EventKind::ImageFailed { image, .. } => {
                self.images[image.0].failure = Some(ImageState::OriginalChanged);
            }
            EventKind::Paused(image) => self.images[image.0].is_paused = true,
            EventKind::Resumed(image) => self.images[image.0].is_paused = false,
            EventKind::SpaceIsLow => self.space_is_low = true,
            EventKind::SpaceIsFree => self.space_is_low = false,
            _ => {}
        }
    }

    pub(crate) fn line(&mut self, event: &EventKind, reason: Option<String>) -> Option<String> {
        self.note(event);
        if let EventKind::DiskFailed { image, .. } | EventKind::ImageFailed { image, .. } = event {
            self.lost_lines
                .retain(|_, speaker| *speaker != Some(*image));
            return Some(self.failed_image(*image, &reason.unwrap_or_default()));
        }
        match event {
            EventKind::SpaceIsLow => {
                let text = "disk space is low, the background download waits; make space or use a smaller --keep-free";
                return Some(text.to_string());
            }
            EventKind::SpaceIsFree => {
                return Some(
                    "enough disk space again, the background download goes on".to_string(),
                );
            }
            _ => {}
        }
        if let EventKind::ConnectFailed { image, pause } = event {
            let of_file = reason.as_deref().and_then(|reason| {
                let name = &self.images[image.0].name;
                reason.strip_prefix(name)?.strip_prefix(": ")
            });
            if let Some(problem) = of_file {
                return Some(self.about_file(*image, pause.as_secs(), problem));
            }
        }
        let because = reason.map_or_else(String::new, |reason| format!(": {reason}"));
        let (image, text) = match event {
            EventKind::BlockWritten(block) => {
                let percent = self.count(block.image)?;
                (block.image, format!("{percent}% is here"))
            }
            EventKind::SaveFinished { image, blocks, .. } => {
                let progress = &mut self.images[image.0];
                progress.blocks_saved += blocks;
                let is_complete =
                    progress.blocks_saved == progress.blocks && progress.failure.is_none();
                (
                    *image,
                    is_complete.then_some("everything is saved")?.to_string(),
                )
            }
            EventKind::Paused(image) => (*image, "the background download is paused".to_string()),
            EventKind::Resumed(image) => (*image, "the background download goes on".to_string()),
            EventKind::BlockUnreadable(block) => {
                let position = block.number * BLOCK_SIZE;
                let text =
                    format!("the source does not deliver the data at byte {position}{because}");
                (block.image, text)
            }
            EventKind::UnreadableRetried { image, blocks } => (
                *image,
                format!("trying {blocks} unreadable blocks once more"),
            ),
            EventKind::LineLost { image, .. } => {
                return self.about_line(*image, "the line is lost");
            }
            EventKind::ConnectFailed { image, pause } => {
                let text = format!("no connection, next try in {} s{because}", pause.as_secs());
                return self.about_line(*image, &text);
            }
            EventKind::LineRestored {
                image, lost_for, ..
            } => {
                let name = &self.images[image.0].line_name;
                self.lost_lines.remove(name)?;
                return Some(format!(
                    "{name}: connected again after {} s",
                    lost_for.as_secs()
                ));
            }
            _ => return None,
        };
        Some(format!("{}: {text}", self.images[image.0].name))
    }

    fn about_line(&mut self, image: ImageId, text: &str) -> Option<String> {
        let name = &self.images[image.0].line_name;
        let speaker = self.lost_lines.entry(name.clone()).or_default();
        (*speaker.get_or_insert(image) == image).then(|| format!("{name}: {text}"))
    }

    fn about_file(&mut self, image: ImageId, pause: u64, problem: &str) -> String {
        let Progress {
            name, line_name, ..
        } = &self.images[image.0];
        if let Some(speaker) = self.lost_lines.get_mut(line_name) {
            *speaker = None;
        }
        format!("{name}: cannot be opened, next try in {pause} s: {problem}")
    }

    pub(crate) fn failed_image(&self, image: ImageId, failure: &str) -> String {
        let name = &self.images[image.0].name;
        format!("{name}: {failure}; only saved data can be read until a restart")
    }

    fn count(&mut self, image: ImageId) -> Option<u64> {
        let image = &mut self.images[image.0];
        let before = image.percent();
        image.blocks_here += 1;
        let percent = image.percent();
        (percent != before).then_some(percent)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn image(name: &str, size: u64, blocks_at_start: u64) -> Image {
        Image {
            id: ImageId(0),
            name: name.to_string(),
            line_name: "server".to_string(),
            size,
            blocks_at_start,
        }
    }

    fn report(size: u64, blocks_at_start: u64) -> Report {
        Report::new([image("disk.img", size, blocks_at_start)].iter())
    }

    #[test]
    fn progress_is_reported_once_per_percent() {
        let mut report = report(199 * BLOCK_SIZE + 1, 3);
        let written = |number| {
            let image = ImageId(0);
            EventKind::BlockWritten(Block { image, number })
        };

        assert_eq!(report.start(Path::new("/m")), ["/m/disk.img: 1% is here"]);
        let lines: Vec<_> = (3..200)
            .filter_map(|number| report.line(&written(number), None))
            .collect();

        assert_eq!(lines.len(), 99);
        assert_eq!(lines[0], "disk.img: 2% is here");
        assert_eq!(lines[98], "disk.img: 100% is here");
    }

    #[test]
    fn end_of_the_download_is_reported_once_when_all_is_saved() {
        let mut report = report(10 * BLOCK_SIZE, 3);
        let saved = |blocks| EventKind::SaveFinished {
            image: ImageId(0),
            blocks,
            sync: Duration::ZERO,
            map: Duration::ZERO,
        };

        assert_eq!(report.line(&saved(6), None), None);
        let line = report.line(&saved(1), None);

        assert_eq!(line.unwrap(), "disk.img: everything is saved");
    }

    #[test]
    fn empty_image_is_complete() {
        let start = report(0, 0).start(Path::new("/m"));
        assert_eq!(start, ["/m/disk.img: 100% is here"]);
    }

    #[test]
    fn trouble_is_reported_in_plain_words() {
        let mut report = report(BLOCK_SIZE, 0);
        let image = ImageId(0);
        let events = [
            EventKind::BlockUnreadable(Block { image, number: 2 }),
            EventKind::UnreadableRetried { image, blocks: 9 },
            EventKind::LineLost { image, blocks: 3 },
            EventKind::ConnectFailed {
                image,
                pause: Duration::from_secs(4),
            },
            EventKind::LineRestored {
                image,
                lost_for: Duration::from_secs(7),
                attempts: 2,
            },
            EventKind::DiskFailed { image, blocks: 1 },
            EventKind::BackgroundHeld,
            EventKind::Paused(image),
            EventKind::Resumed(image),
            EventKind::SpaceIsLow,
            EventKind::SpaceIsFree,
        ];

        let lines: Vec<_> = events
            .iter()
            .filter_map(|event| report.line(event, Some("it broke".to_string())))
            .collect();

        let expected = [
            "disk.img: the source does not deliver the data at byte 131072: it broke",
            "disk.img: trying 9 unreadable blocks once more",
            "server: the line is lost",
            "server: no connection, next try in 4 s: it broke",
            "server: connected again after 7 s",
            "disk.img: it broke; only saved data can be read until a restart",
            "disk.img: the background download is paused",
            "disk.img: the background download goes on",
            "disk space is low, the background download waits; make space or use a smaller --keep-free",
            "enough disk space again, the background download goes on",
        ];
        assert_eq!(lines, expected);
    }

    #[test]
    fn status_follows_the_events() {
        let images = ["C.img", "D.img"].map(|name| image(name, 2 * BLOCK_SIZE - 1, 0));
        let mut report = Report::new(images.iter());
        let [c, d] = [0, 1].map(ImageId);
        let block = |image, number| Block { image, number };
        let saved = EventKind::SaveFinished {
            image: c,
            blocks: 2,
            sync: Duration::ZERO,
            map: Duration::ZERO,
        };
        let restored = EventKind::LineRestored {
            image: c,
            lost_for: Duration::ZERO,
            attempts: 1,
        };
        let mut after = |events: &[EventKind]| {
            for event in events {
                report.line(event, None);
            }
            let status = report.status();
            let [c, d] = [0, 1].map(|image| {
                let image = &status.images[image];
                (image.state, image.bytes_here, image.unreadable_blocks)
            });
            (c, d, status.disk_space_is_low)
        };
        let nothing = (ImageState::Incomplete, 0, 0);
        let full = 2 * BLOCK_SIZE - 1;

        let low = after(&[
            EventKind::SpaceIsLow,
            EventKind::LineLost {
                image: c,
                blocks: 0,
            },
        ]);
        let unreadable = after(&[
            EventKind::SpaceIsFree,
            restored,
            EventKind::BlockUnreadable(block(c, 0)),
            EventKind::BlockUnreadable(block(c, 1)),
            EventKind::BlockUnreadable(block(d, 0)),
            EventKind::BlockUnreadable(block(d, 1)),
            EventKind::BlockWritten(block(d, 1)),
        ]);
        let retried = after(&[
            EventKind::UnreadableRetried {
                image: d,
                blocks: 1,
            },
            EventKind::BlockWritten(block(c, 0)),
            EventKind::BlockWritten(block(c, 1)),
        ]);
        let ended = after(&[
            saved,
            EventKind::DiskFailed {
                image: d,
                blocks: 0,
            },
        ]);

        assert_eq!(low, ((ImageState::NoConnection, 0, 0), nothing, true));
        let d_here = (ImageState::Incomplete, BLOCK_SIZE, 1);
        assert_eq!(unreadable, ((ImageState::Incomplete, 0, 2), d_here, false));
        let d_here = (ImageState::Incomplete, BLOCK_SIZE, 0);
        assert_eq!(retried, ((ImageState::Incomplete, full, 0), d_here, false));
        let d_failed = (ImageState::DiskFailed, BLOCK_SIZE, 0);
        assert_eq!(ended, ((ImageState::Complete, full, 0), d_failed, false));
    }

    #[test]
    fn changed_original_is_reported_and_never_complete() {
        let mut report = report(BLOCK_SIZE, 0);
        let image = ImageId(0);
        let block = Block { image, number: 0 };
        report.line(&EventKind::BlockWritten(block), None);

        let changed = EventKind::ImageFailed { image, blocks: 0 };
        let changed = report.line(&changed, Some("the original was changed".to_string()));
        let saved = EventKind::SaveFinished {
            image,
            blocks: 1,
            sync: Duration::ZERO,
            map: Duration::ZERO,
        };
        let saved = report.line(&saved, None);

        let expected = "disk.img: the original was changed; \
                        only saved data can be read until a restart";
        assert_eq!(changed.as_deref(), Some(expected));
        assert_eq!(saved, None);
        assert_eq!(report.status().images[0].state, ImageState::OriginalChanged);
    }

    #[test]
    fn line_of_several_images_is_reported_once() {
        let images = ["C.img", "D.img"].map(|name| image(name, BLOCK_SIZE, 0));
        let mut report = Report::new(images.iter());
        let [c, d] = [0, 1].map(ImageId);
        let mut lines = |events: &[EventKind]| -> Vec<String> {
            let line = |event| report.line(event, Some("it broke".to_string()));
            events.iter().filter_map(line).collect()
        };
        let lost = |image| EventKind::LineLost { image, blocks: 0 };
        let failed = |image| EventKind::ConnectFailed {
            image,
            pause: Duration::from_secs(2),
        };
        let restored = |image| EventKind::LineRestored {
            image,
            lost_for: Duration::from_secs(3),
            attempts: 1,
        };

        let once = lines(&[
            lost(d),
            lost(c),
            failed(c),
            failed(d),
            restored(c),
            restored(d),
        ]);
        let only_c_fails = lines(&[lost(d), lost(c), restored(d), failed(c), restored(c)]);
        let disk_failed = EventKind::DiskFailed {
            image: d,
            blocks: 0,
        };
        let without_d = lines(&[lost(d), disk_failed, failed(c)]);

        let (is_lost, has_failed, is_back) = (
            "server: the line is lost",
            "server: no connection, next try in 2 s: it broke",
            "server: connected again after 3 s",
        );
        assert_eq!(once, [is_lost, has_failed, is_back]);
        assert_eq!(only_c_fails, [is_lost, is_back, has_failed, is_back]);
        assert_eq!([&without_d[0], &without_d[2]], [is_lost, has_failed]);
    }

    #[test]
    fn file_that_cannot_be_opened_speaks_only_for_itself() {
        let images = ["C.img", "D.img"].map(|name| image(name, BLOCK_SIZE, 0));
        let mut report = Report::new(images.iter());
        let [c, d] = [0, 1].map(ImageId);
        let lost = |image| EventKind::LineLost { image, blocks: 0 };
        let failed = |image| EventKind::ConnectFailed {
            image,
            pause: Duration::from_secs(2),
        };
        let restored = |image| EventKind::LineRestored {
            image,
            lost_for: Duration::from_secs(3),
            attempts: 1,
        };
        let events = [
            (lost(c), None),
            (lost(d), None),
            (failed(c), Some("C.img: no such file")),
            (restored(d), None),
            (failed(c), Some("C.img: no such file")),
            (lost(d), None),
            (failed(c), Some("ssh ended")),
            (failed(d), Some("ssh ended")),
            (restored(d), None),
        ];

        let lines: Vec<_> = events
            .iter()
            .filter_map(|(event, reason)| report.line(event, reason.map(str::to_string)))
            .collect();

        let cannot_open = "C.img: cannot be opened, next try in 2 s: no such file";
        let expected = [
            "server: the line is lost",
            cannot_open,
            "server: connected again after 3 s",
            cannot_open,
            "server: the line is lost",
            "server: no connection, next try in 2 s: ssh ended",
            "server: connected again after 3 s",
        ];
        assert_eq!(lines, expected);
    }
}
