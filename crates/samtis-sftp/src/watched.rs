use std::io::{self, Read};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

const LINE_ALIVE_INTERVAL: Duration = Duration::from_secs(1);

pub(crate) type OnAlive = Arc<OnceLock<Box<dyn Fn() + Send + Sync>>>;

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
        if length > 0
            && let Some(on_alive) = self.on_alive.get()
            && self.told.elapsed() >= LINE_ALIVE_INTERVAL
        {
            self.told = Instant::now();
            on_alive();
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
        let on_alive = OnAlive::default();
        let tell = move || sender.send(()).unwrap();
        assert!(on_alive.set(Box::new(tell)).is_ok());
        let mut watched = Watched::new(Box::new(&[1, 2][..]), on_alive);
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
