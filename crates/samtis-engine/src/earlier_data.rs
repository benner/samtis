use std::collections::BTreeMap;
use std::io::{self, ErrorKind};
use std::sync::mpsc::channel;

use samtis_core::{ANSWER_TIME_LIMIT, BLOCK_SIZE, ImageId};
use samtis_store::DataFile;

use crate::message::Message;
use crate::source::{Answers, Source};

const BLOCKS_COMPARED: usize = 16;
const BLOCKS_LOOKED_AT: usize = 256;

pub(crate) fn is_from(
    source: &dyn Source,
    data: &DataFile,
    size: u64,
    saved: &[u64],
) -> io::Result<bool> {
    let mut samples = BTreeMap::new();
    for number in spread(saved, BLOCKS_LOOKED_AT) {
        let start = number * BLOCK_SIZE;
        let mut bytes = vec![0; BLOCK_SIZE.min(size - start) as usize];
        data.read(start, &mut bytes)?;
        if bytes.iter().any(|&byte| byte != 0) {
            samples.insert(number, bytes);
        }
    }
    let numbers: Vec<u64> = samples.keys().copied().collect();
    let numbers = spread(&numbers, BLOCKS_COMPARED);
    if numbers.is_empty() {
        return Ok(true);
    }
    let (messages, received) = channel();
    let (image, line) = (ImageId(0), 0);
    let mut line = source.connect(Answers {
        image,
        line,
        messages,
    })?;
    for &number in &numbers {
        line.request(number);
    }
    for _ in numbers {
        match received.recv_timeout(ANSWER_TIME_LIMIT) {
            Ok(Message::Answer {
                block,
                bytes: Ok(bytes),
                ..
            }) if samples[&block.number] != bytes => return Ok(false),
            Ok(Message::Answer { .. }) => {}
            _ => return Err(ErrorKind::ConnectionAborted.into()),
        }
    }
    Ok(true)
}

fn spread(numbers: &[u64], count: usize) -> Vec<u64> {
    let step = numbers.len().div_ceil(count).max(1);
    numbers.iter().copied().step_by(step).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_are_taken_from_everywhere() {
        let numbers: Vec<u64> = (0..100).collect();

        assert_eq!(spread(&numbers, 4), [0, 25, 50, 75]);
        assert_eq!(spread(&numbers[..5], 4), [0, 2, 4]);
        assert_eq!(spread(&numbers[..3], 4), [0, 1, 2]);
        assert_eq!(spread(&[], 4), []);
    }
}
