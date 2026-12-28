use std::collections::BTreeMap;
use std::io::{self, ErrorKind};
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use samtis_core::{ANSWER_TIME_LIMIT, BLOCK_SIZE, Block, ImageId};

use crate::message::Message;
use crate::source::{Answers, Source};

const BLOCKS_COMPARED: usize = 16;
pub(crate) const BLOCKS_LOOKED_AT: usize = 256;

pub(crate) fn is_from(
    source: &dyn Source,
    size: u64,
    saved: &[u64],
    read: &dyn Fn(u64, &mut [u8]) -> io::Result<()>,
    compared: &str,
) -> io::Result<bool> {
    if saved.is_empty() {
        return Ok(true);
    }
    let mut samples = BTreeMap::new();
    for number in spread(saved, BLOCKS_LOOKED_AT) {
        let start = number * BLOCK_SIZE;
        let mut bytes = vec![0; BLOCK_SIZE.min(size - start) as usize];
        read(start, &mut bytes)
            .map_err(|error| explained(&format!("{compared} cannot be read"), &error))?;
        samples.insert(number, bytes);
    }
    let (empty, with_data): (Vec<u64>, Vec<u64>) = samples
        .keys()
        .partition(|number| samples[number].iter().all(|&byte| byte == 0));
    let mut numbers = spread(&with_data, BLOCKS_COMPARED);
    numbers.extend(spread(&empty, BLOCKS_COMPARED));
    numbers.truncate(BLOCKS_COMPARED);
    let (messages, received) = channel();
    let (image, line) = (ImageId(0), 0);
    let connected = source.connect(Answers {
        image,
        line,
        messages,
    });
    let mut line = connected
        .map_err(|error| explained(&format!("no connection to compare {compared}"), &error))?;
    for &number in &numbers {
        line.request(number);
    }
    let mut is_compared = false;
    for _ in numbers {
        let (block, bytes) = match next_answer(&received, ANSWER_TIME_LIMIT, compared) {
            Err(_) if is_compared => break,
            answer => answer?,
        };
        let sample = &samples[&block.number];
        if let Some(bytes) = bytes.ok().filter(|bytes| bytes.len() == sample.len()) {
            if bytes != *sample {
                return Ok(false);
            }
            is_compared = true;
        }
    }
    if is_compared {
        Ok(true)
    } else {
        Err(io::Error::other(
            "none of the compared blocks can be read there, so nobody knows if this is the same disk",
        ))
    }
}

fn explained(problem: &str, error: &io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("{problem}: {error}"))
}

fn next_answer(
    received: &Receiver<Message>,
    time_limit: Duration,
    compared: &str,
) -> io::Result<(Block, io::Result<Vec<u8>>)> {
    loop {
        let (kind, problem) = match received.recv_timeout(time_limit) {
            Ok(Message::Answer { block, bytes, .. }) => return Ok((block, bytes)),
            Ok(Message::LineAlive { .. }) => continue,
            Ok(_) => (ErrorKind::ConnectionAborted, "the connection was lost"),
            Err(_) => (ErrorKind::TimedOut, "the source does not answer"),
        };
        let problem = format!("{problem} while comparing {compared}");
        return Err(io::Error::new(kind, problem));
    }
}

pub(crate) fn spread(numbers: &[u64], count: usize) -> Vec<u64> {
    let step = numbers.len().div_ceil(count).max(1);
    numbers.iter().copied().step_by(step).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silent_source_is_given_up() {
        let (_messages, received) = channel();

        let error = next_answer(&received, Duration::ZERO, "the copy")
            .err()
            .unwrap();

        let expected = "the source does not answer while comparing the copy";
        assert_eq!(error.to_string(), expected);
    }

    #[test]
    fn blocks_are_taken_from_everywhere() {
        let numbers: Vec<u64> = (0..100).collect();

        assert_eq!(spread(&numbers, 4), [0, 25, 50, 75]);
        assert_eq!(spread(&numbers[..5], 4), [0, 2, 4]);
        assert_eq!(spread(&numbers[..3], 4), [0, 1, 2]);
        assert_eq!(spread(&[], 4), []);
    }
}
