use serde::{Deserialize, Serialize};

const MEBIBYTE: u64 = 1024 * 1024;
const GIBIBYTE: f64 = 1024.0 * 1024.0 * 1024.0;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ImageState {
    Complete,
    Incomplete,
    NoConnection,
    DiskFailed,
    OriginalChanged,
}

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct ImageStatus {
    pub(crate) name: String,
    pub(crate) state: ImageState,
    pub(crate) is_paused: bool,
    pub(crate) size: u64,
    pub(crate) bytes_here: u64,
    pub(crate) bytes_saved: u64,
    pub(crate) unreadable_blocks: u64,
}

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct Status {
    pub(crate) bytes_per_second: u64,
    pub(crate) disk_space_is_low: bool,
    pub(crate) images: Vec<ImageStatus>,
}

impl ImageStatus {
    fn line(&self) -> String {
        let percent = (u128::from(self.bytes_here) * 100)
            .checked_div(u128::from(self.size))
            .unwrap_or(100);
        let [here, size] = [self.bytes_here, self.size].map(|bytes| bytes as f64 / GIBIBYTE);
        let state = match self.state {
            ImageState::Complete => ", everything is saved",
            ImageState::Incomplete => "",
            ImageState::NoConnection => ", no connection",
            ImageState::DiskFailed => ", cannot save data",
            ImageState::OriginalChanged => ", the original was changed",
        };
        let is_waiting = self.is_paused && self.state != ImageState::Complete;
        let paused = if is_waiting { ", paused" } else { "" };
        let unreadable = match self.unreadable_blocks {
            0 => String::new(),
            blocks => format!(", {blocks} unreadable blocks"),
        };
        let name = &self.name;
        format!("{name}: {percent}% is here, {here:.1} of {size:.1} GiB{state}{paused}{unreadable}")
    }
}

impl Status {
    pub(crate) fn lines(&self) -> Vec<String> {
        let mut lines: Vec<String> = self.images.iter().map(ImageStatus::line).collect();
        if self.disk_space_is_low {
            lines.push("disk space is low, the background download waits".to_string());
        }
        let missing = |image: &ImageStatus| image.size - image.bytes_here;
        let missing: u64 = self.images.iter().map(missing).sum();
        if missing > 0 {
            let speed = self.bytes_per_second / MEBIBYTE;
            let left = missing.checked_div(self.bytes_per_second);
            let left = left.map_or_else(String::new, |seconds| {
                let minutes = seconds.div_ceil(60);
                format!(", about {} h {} min left", minutes / 60, minutes % 60)
            });
            lines.push(format!("{speed} MiB/s{left}"));
        }
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(name: &str, state: ImageState, bytes_here: u64) -> ImageStatus {
        ImageStatus {
            name: name.to_string(),
            state,
            is_paused: false,
            size: 10 << 30,
            bytes_here,
            bytes_saved: 0,
            unreadable_blocks: 0,
        }
    }

    #[test]
    fn state_is_shown_in_plain_words() {
        let mut status = Status {
            bytes_per_second: 2 << 20,
            disk_space_is_low: true,
            images: vec![
                image("C.img", ImageState::Complete, 10 << 30),
                image("D.img", ImageState::Incomplete, (10 << 30) - 1),
                image("E.img", ImageState::NoConnection, 5 << 30),
                image("F.img", ImageState::DiskFailed, 0),
                image("G.img", ImageState::OriginalChanged, 10 << 30),
            ],
        };
        status.images[2].unreadable_blocks = 3;
        status.images[0].is_paused = true;
        status.images[2].is_paused = true;

        let expected = [
            "C.img: 100% is here, 10.0 of 10.0 GiB, everything is saved",
            "D.img: 99% is here, 10.0 of 10.0 GiB",
            "E.img: 50% is here, 5.0 of 10.0 GiB, no connection, paused, 3 unreadable blocks",
            "F.img: 0% is here, 0.0 of 10.0 GiB, cannot save data",
            "G.img: 100% is here, 10.0 of 10.0 GiB, the original was changed",
            "disk space is low, the background download waits",
            "2 MiB/s, about 2 h 8 min left",
        ];
        assert_eq!(status.lines(), expected);

        status.bytes_per_second = 0;
        assert_eq!(status.lines().last().unwrap(), "0 MiB/s");
    }

    #[test]
    fn finished_images_have_no_speed() {
        let mut empty = image("C.img", ImageState::Complete, 0);
        empty.size = 0;
        let status = Status {
            bytes_per_second: 5,
            disk_space_is_low: false,
            images: vec![empty],
        };

        let expected = ["C.img: 100% is here, 0.0 of 0.0 GiB, everything is saved"];
        assert_eq!(status.lines(), expected);
    }
}
