use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::Path;

use samtis_core::BLOCK_SIZE;

use crate::{FileState, OpenError};

const PAGE_SIZE: usize = 4096;
const BITS_PER_BYTE: u64 = u8::BITS as u64;

#[derive(Debug)]
pub struct BlockMap {
    file: File,
    bits: Vec<u8>,
    block_count: u64,
    missing_blocks: u64,
}

impl BlockMap {
    pub(crate) fn create(
        path: &Path,
        source: &str,
        state: FileState,
        folder: &File,
    ) -> Result<Self, OpenError> {
        let block_count = state.size.div_ceil(BLOCK_SIZE);
        let bits = vec![0; bytes_for(block_count)];
        let mut content = header(source, state)?;
        content.extend(&bits);
        let new_path = path.with_added_extension("new");
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(true);
        let file = options
            .mode(0o600)
            .open(&new_path)
            .map_err(OpenError::at(&new_path))?;
        let written = file
            .write_all_at(&content, 0)
            .and_then(|()| file.sync_all());
        written.map_err(OpenError::at(&new_path))?;
        let renamed = fs::rename(&new_path, path).and_then(|()| folder.sync_all());
        renamed.map_err(OpenError::at(path))?;
        Ok(Self {
            file,
            bits,
            block_count,
            missing_blocks: block_count,
        })
    }

    pub(crate) fn image_of(path: &Path) -> Result<(String, FileState), OpenError> {
        let content = fs::read(path).map_err(OpenError::at(path))?;
        image_in(&content).ok_or_else(|| OpenError::NotAMap(path.to_path_buf()))
    }

    pub(crate) fn open(path: &Path, source: &str, state: FileState) -> Result<Self, OpenError> {
        let file = OpenOptions::new().read(true).write(true).open(path);
        let file = file.map_err(OpenError::at(path))?;
        let content = fs::read(path).map_err(OpenError::at(path))?;
        let before = image_in(&content).filter(|(found, _)| found == source);
        let before = before.map_or(state, |(_, before)| before);
        if before.is_changed_to(state) {
            return Err(OpenError::Changed {
                path: path.to_path_buf(),
                before,
                now: state,
            });
        }
        let expected_header = header(source, before)?;
        if let Some(header) = content.get(..PAGE_SIZE)
            && header != expected_header
        {
            let (found, expected) = first_difference(header, &expected_header);
            return Err(OpenError::OtherImage {
                path: path.to_path_buf(),
                found,
                expected,
            });
        }
        let block_count = state.size.div_ceil(BLOCK_SIZE);
        let expected = PAGE_SIZE + bytes_for(block_count);
        if content.len() != expected {
            return Err(OpenError::WrongLength {
                path: path.to_path_buf(),
                found: content.len() as u64,
                expected: expected as u64,
            });
        }
        let mut map = Self {
            file,
            bits: content[PAGE_SIZE..].to_vec(),
            block_count,
            missing_blocks: block_count,
        };
        map.missing_blocks -= map.blocks().count() as u64;
        Ok(map)
    }

    pub fn blocks(&self) -> impl Iterator<Item = u64> {
        (0..self.block_count).filter(|&number| self.has(number))
    }

    pub fn missing_blocks(&self) -> u64 {
        self.missing_blocks
    }

    fn has(&self, number: u64) -> bool {
        self.bits[byte_of(number)] & bit_of(number) != 0
    }

    pub fn add(&mut self, blocks: &[u64]) -> io::Result<()> {
        let mut changed_pages = BTreeSet::new();
        for &number in blocks {
            assert!(number < self.block_count, "block {number} is in the image");
            self.missing_blocks -= u64::from(!self.has(number));
            self.bits[byte_of(number)] |= bit_of(number);
            changed_pages.insert(byte_of(number) / PAGE_SIZE);
        }
        for page in changed_pages {
            let start = page * PAGE_SIZE;
            let end = self.bits.len().min(start + PAGE_SIZE);
            let position = (PAGE_SIZE + start) as u64;
            self.file.write_all_at(&self.bits[start..end], position)?;
        }
        self.file.sync_data()
    }
}

fn image_in(content: &[u8]) -> Option<(String, FileState)> {
    let header = String::from_utf8_lossy(content.get(..PAGE_SIZE)?);
    let value = |name| header.lines().find_map(|line| line.strip_prefix(name));
    let size = value("image size ")?.parse().ok()?;
    let modified = value("modified ").and_then(|time| time.parse().ok());
    Some((value("source ")?.to_string(), FileState { size, modified }))
}

fn header(source: &str, state: FileState) -> Result<Vec<u8>, OpenError> {
    let size = state.size;
    let modified = state.modified;
    let modified = modified.map_or_else(String::new, |time| format!("modified {time}\n"));
    let text = format!(
        "samtis map\nversion 1\nblock size {BLOCK_SIZE}\nimage size {size}\nsource {source}\n{modified}"
    );
    let mut page = text.into_bytes();
    if page.len() > PAGE_SIZE {
        return Err(OpenError::SourceTooLong(source.to_string()));
    }
    page.resize(PAGE_SIZE, 0);
    Ok(page)
}

fn first_difference(found: &[u8], expected: &[u8]) -> (String, String) {
    let [found, expected] = [found, expected].map(String::from_utf8_lossy);
    let mut found = found.lines();
    expected
        .lines()
        .map(|expected| (found.next().unwrap_or_default(), expected))
        .find(|(found, expected)| found != expected)
        .map(|(found, expected)| (shortened(found), shortened(expected)))
        .unwrap_or_default()
}

fn shortened(line: &str) -> String {
    let text = line.trim_end_matches('\0');
    text.chars().take(200).collect()
}

fn bytes_for(block_count: u64) -> usize {
    byte_of(block_count.next_multiple_of(BITS_PER_BYTE))
}

fn byte_of(number: u64) -> usize {
    usize::try_from(number / BITS_PER_BYTE).expect("the block map fits in memory")
}

fn bit_of(number: u64) -> u8 {
    1 << (number % BITS_PER_BYTE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_write_and_failed_sync_are_reported() {
        for device in ["/dev/full", "/dev/null"] {
            let mut map = BlockMap {
                file: File::options().write(true).open(device).unwrap(),
                bits: vec![0],
                block_count: 8,
                missing_blocks: 8,
            };

            assert!(map.add(&[0]).is_err(), "{device}");
        }
    }
}
