use std::fmt::{self, Display, Formatter};

const DAYS_FROM_YEAR_0_TO_1970: u64 = 719_468;
const DAYS_IN_400_YEARS: u64 = 146_097;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileState {
    pub size: u64,
    pub modified: Option<u64>,
}

impl FileState {
    pub fn is_changed_to(self, now: Self) -> bool {
        let times = self.modified.zip(now.modified);
        self.size != now.size || times.is_some_and(|(before, now)| before != now)
    }
}

impl From<u64> for FileState {
    fn from(size: u64) -> Self {
        let modified = None;
        Self { size, modified }
    }
}

impl Display for FileState {
    fn fmt(&self, formatter: &mut Formatter) -> fmt::Result {
        let time = self.modified.map(|modified| {
            let (year, month, day) = date_of(modified / 86_400);
            let (hour, minute) = (modified / 3600 % 24, modified / 60 % 60);
            let second = modified % 60;
            format!(" from {year}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02} UTC")
        });
        write!(formatter, "{} bytes{}", self.size, time.unwrap_or_default())
    }
}

fn date_of(days_since_1970: u64) -> (u64, u64, u64) {
    let days = days_since_1970 + DAYS_FROM_YEAR_0_TO_1970;
    let day = days % DAYS_IN_400_YEARS;
    let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let month_from_march = (5 * day + 2) / 153;
    let day = day - (153 * month_from_march + 2) / 5 + 1;
    let month = (month_from_march + 2) % 12 + 1;
    let year = days / DAYS_IN_400_YEARS * 400 + year + u64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_is_shown_with_a_readable_time() {
        for (modified, expected) in [
            (0, "1970-01-01 00:00:00"),
            (951_782_400, "2000-02-29 00:00:00"),
            (951_868_799, "2000-02-29 23:59:59"),
            (951_868_800, "2000-03-01 00:00:00"),
            (1_735_689_599, "2024-12-31 23:59:59"),
            (1_798_700_000, "2026-12-31 06:53:20"),
            (4_107_542_400, "2100-03-01 00:00:00"),
        ] {
            let modified = Some(modified);
            let state = FileState { size: 7, modified };

            assert_eq!(state.to_string(), format!("7 bytes from {expected} UTC"));
        }
        assert_eq!(FileState::from(7).to_string(), "7 bytes");
    }

    #[test]
    fn unknown_time_is_not_a_change() {
        let state = |size, modified| FileState { size, modified };
        let before = state(5, Some(1));

        let changed = [
            state(5, Some(1)),
            state(5, None),
            state(5, Some(2)),
            state(6, Some(1)),
            state(6, None),
        ]
        .map(|now| before.is_changed_to(now));

        assert_eq!(changed, [false, false, true, true, true]);
        assert!(!state(5, None).is_changed_to(before));
    }
}
