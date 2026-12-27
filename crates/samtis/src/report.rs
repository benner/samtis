use std::path::Path;

use samtis_core::{BLOCK_SIZE, EventKind, ImageId};
use samtis_engine::Image;

struct Progress {
    name: String,
    blocks: u64,
    blocks_here: u64,
    blocks_saved: u64,
}

impl Progress {
    fn percent(&self) -> u64 {
        (self.blocks_here * 100)
            .checked_div(self.blocks)
            .unwrap_or(100)
    }
}

pub(crate) struct Report {
    images: Vec<Progress>,
}

impl Report {
    pub(crate) fn new<'a>(images: impl Iterator<Item = &'a Image>) -> Self {
        let images = images.map(|image| Progress {
            name: image.name.clone(),
            blocks: image.size.div_ceil(BLOCK_SIZE),
            blocks_here: image.blocks_at_start,
            blocks_saved: image.blocks_at_start,
        });
        Self {
            images: images.collect(),
        }
    }

    pub(crate) fn start(&self, mount: &Path) -> Vec<String> {
        let line = |image: &Progress| {
            let path = mount.join(&image.name);
            format!("{}: {}% is here", path.display(), image.percent())
        };
        self.images.iter().map(line).collect()
    }

    pub(crate) fn line(&mut self, event: &EventKind, reason: Option<String>) -> Option<String> {
        if let EventKind::DiskFailed { image, .. } = event {
            return Some(self.failed_disk(*image, &reason.unwrap_or_default()));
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
                let is_complete = progress.blocks_saved == progress.blocks;
                (
                    *image,
                    is_complete.then_some("everything is saved")?.to_string(),
                )
            }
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
            EventKind::LineLost { image, .. } => (*image, "the line is lost".to_string()),
            EventKind::ConnectFailed { image, pause } => {
                let text = format!("no connection, next try in {} s{because}", pause.as_secs());
                (*image, text)
            }
            EventKind::LineRestored {
                image, lost_for, ..
            } => {
                let text = format!("connected again after {} s", lost_for.as_secs());
                (*image, text)
            }
            _ => return None,
        };
        Some(format!("{}: {text}", self.images[image.0].name))
    }

    pub(crate) fn failed_disk(&self, image: ImageId, error: &str) -> String {
        let name = &self.images[image.0].name;
        format!("{name}: cannot save data: {error}; only saved data can be read until a restart")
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

    use samtis_core::Block;

    use super::*;

    fn report(size: u64, blocks_at_start: u64) -> Report {
        let image = Image {
            id: ImageId(0),
            name: "disk.img".to_string(),
            size,
            blocks_at_start,
        };
        Report::new([image].iter())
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
        ];

        let lines: Vec<_> = events
            .iter()
            .filter_map(|event| report.line(event, Some("it broke".to_string())))
            .collect();

        let expected = [
            "disk.img: the source does not deliver the data at byte 131072: it broke",
            "disk.img: trying 9 unreadable blocks once more",
            "disk.img: the line is lost",
            "disk.img: no connection, next try in 4 s: it broke",
            "disk.img: connected again after 7 s",
            "disk.img: cannot save data: it broke; only saved data can be read until a restart",
        ];
        assert_eq!(lines, expected);
    }
}
