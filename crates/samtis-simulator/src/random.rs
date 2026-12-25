use std::ops::RangeInclusive;
use std::time::Duration;

const LOWEST_BIT_OF_EVERY_BYTE: u64 = 0x0101_0101_0101_0101;

pub(crate) struct Random {
    state: u64,
}

impl Random {
    pub(crate) fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut mixed = self.state;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        mixed ^ (mixed >> 31)
    }

    pub(crate) fn number(&mut self, range: RangeInclusive<u64>) -> u64 {
        range.start() + self.next() % (range.end() - range.start() + 1)
    }

    pub(crate) fn microseconds(&mut self, range: RangeInclusive<u64>) -> Duration {
        Duration::from_micros(self.number(range))
    }

    pub(crate) fn bytes_without_zero(&mut self, count: u64) -> Vec<u8> {
        let mut bytes = vec![0; count as usize];
        for chunk in bytes.chunks_mut(8) {
            let random = (self.next() | LOWEST_BIT_OF_EVERY_BYTE).to_le_bytes();
            chunk.copy_from_slice(&random[..chunk.len()]);
        }
        bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_match_the_published_splitmix64_sequence() {
        let mut random = Random::new(1_234_567);

        assert_eq!(random.next(), 6_457_827_717_110_365_317);
        assert_eq!(random.next(), 3_203_168_211_198_807_973);
    }

    #[test]
    fn bytes_are_never_zero() {
        let bytes = Random::new(1).bytes_without_zero(10_001);

        assert_eq!(bytes.len(), 10_001);
        assert!(!bytes.contains(&0));
    }

    #[test]
    fn numbers_cover_the_whole_range() {
        let mut random = Random::new(1);
        let mut found: Vec<u64> = (0..100).map(|_| random.number(3..=5)).collect();
        found.sort_unstable();
        found.dedup();

        assert_eq!(found, [3, 4, 5]);
    }
}
