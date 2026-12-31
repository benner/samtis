use std::collections::BTreeMap;
use std::time::Duration;

const MEASURED_SECONDS: u64 = 10;

#[derive(Default)]
pub(crate) struct Speed {
    bytes_by_second: BTreeMap<u64, u64>,
}

impl Speed {
    pub(crate) fn add(&mut self, now: Duration, bytes: u64) {
        let second = now.as_secs();
        *self.bytes_by_second.entry(second).or_default() += bytes;
        let oldest = second.saturating_sub(MEASURED_SECONDS);
        self.bytes_by_second = self.bytes_by_second.split_off(&oldest);
    }

    pub(crate) fn bytes_per_second(&self, now: Duration) -> u64 {
        let end = now.as_secs();
        let start = end.saturating_sub(MEASURED_SECONDS);
        let bytes: u64 = self
            .bytes_by_second
            .range(start..end)
            .map(|(_, bytes)| bytes)
            .sum();
        bytes.checked_div(end - start).unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speed_is_the_average_of_the_last_ten_full_seconds() {
        let at = Duration::from_millis;
        let mut speed = Speed::default();
        assert_eq!(speed.bytes_per_second(at(900)), 0);

        speed.add(at(100), 300);
        speed.add(at(1_900), 100);
        speed.add(at(2_100), 5_000);

        assert_eq!(speed.bytes_per_second(at(2_200)), 200);
        assert_eq!(speed.bytes_per_second(at(10_000)), 540);
        assert_eq!(speed.bytes_per_second(at(12_000)), 500);
        assert_eq!(speed.bytes_per_second(at(13_000)), 0);

        speed.add(at(12_500), 10);
        assert_eq!(speed.bytes_by_second.len(), 2);
    }
}
