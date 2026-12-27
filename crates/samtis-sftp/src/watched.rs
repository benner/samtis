use std::io::{self, Read};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use samtis_engine::Answers;

const LINE_ALIVE_INTERVAL: Duration = Duration::from_secs(1);

pub(crate) struct Watched {
    input: Box<dyn Read + Send>,
    answers: Arc<OnceLock<Answers>>,
    told: Instant,
}

impl Watched {
    pub(crate) fn new(input: Box<dyn Read + Send>, answers: Arc<OnceLock<Answers>>) -> Self {
        let told = Instant::now();
        Self {
            input,
            answers,
            told,
        }
    }
}

impl Read for Watched {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let length = self.input.read(bytes)?;
        if let Some(answers) = self.answers.get()
            && self.told.elapsed() >= LINE_ALIVE_INTERVAL
        {
            self.told = Instant::now();
            answers.line_alive();
        }
        Ok(length)
    }
}
