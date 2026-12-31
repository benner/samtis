use std::io::{self, Read};
use std::time::{Duration, Instant};

const LINE_ALIVE_INTERVAL: Duration = Duration::from_secs(1);

pub(crate) type OnAlive = Box<dyn Fn() + Send>;

pub(crate) struct Watched {
    input: Box<dyn Read + Send>,
    on_alive: OnAlive,
    told: Instant,
}

impl Watched {
    pub(crate) fn new(input: Box<dyn Read + Send>, on_alive: OnAlive) -> Self {
        let told = Instant::now();
        Self {
            input,
            on_alive,
            told,
        }
    }
}

impl Read for Watched {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let length = self.input.read(bytes)?;
        if length > 0 && self.told.elapsed() >= LINE_ALIVE_INTERVAL {
            self.told = Instant::now();
            (self.on_alive)();
        }
        Ok(length)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;

    use super::*;

    #[test]
    fn end_of_the_connection_is_not_a_sign_of_life() {
        let (sender, signs) = channel();
        let tell = move || sender.send(()).unwrap();
        let mut watched = Watched::new(Box::new(&[1, 2][..]), Box::new(tell));
        let mut signs_after_a_read = |waited| {
            watched.told = Instant::now() - waited;
            let length = watched.read(&mut [0]).unwrap();
            (length, signs.try_iter().count())
        };

        assert_eq!(signs_after_a_read(Duration::ZERO), (1, 0));
        assert_eq!(signs_after_a_read(LINE_ALIVE_INTERVAL), (1, 1));
        assert_eq!(signs_after_a_read(LINE_ALIVE_INTERVAL), (0, 0));
    }
}
