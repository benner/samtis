use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind};
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::path::Path;

use rustix::fs::{FallocateFlags, fallocate};
use samtis_core::BLOCK_SIZE;

use crate::OpenError;

static ZEROS: [u8; BLOCK_SIZE as usize] = [0; BLOCK_SIZE as usize];

#[derive(Debug)]
pub struct DataFile {
    file: File,
    size: u64,
}

impl DataFile {
    pub(crate) fn create(path: &Path, size: u64) -> Result<Self, OpenError> {
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        let file = options
            .mode(0o600)
            .open(path)
            .map_err(OpenError::at(path))?;
        let found = file.metadata().map_err(OpenError::at(path))?;
        let is_unused = found.blocks() == 0 && [0, size].contains(&found.len());
        if !is_unused {
            return Err(OpenError::DataWithoutMap(path.to_path_buf()));
        }
        file.set_len(size).map_err(OpenError::at(path))?;
        file.sync_all().map_err(OpenError::at(path))?;
        Ok(Self { file, size })
    }

    pub(crate) fn open(path: &Path, size: u64, is_writable: bool) -> Result<Self, OpenError> {
        let file = OpenOptions::new().read(true).write(is_writable).open(path);
        let file = file.map_err(|error| match error.kind() {
            ErrorKind::NotFound => OpenError::DataMissing(path.to_path_buf()),
            _ => OpenError::at(path)(error),
        })?;
        let found = file.metadata().map_err(OpenError::at(path))?.len();
        if found != size {
            return Err(OpenError::WrongLength {
                path: path.to_path_buf(),
                found,
                expected: size,
            });
        }
        Ok(Self { file, size })
    }

    pub fn write_block(&self, number: u64, bytes: &[u8]) -> io::Result<()> {
        let start = number * BLOCK_SIZE;
        let expected = BLOCK_SIZE.min(self.size - start);
        assert_eq!(bytes.len() as u64, expected, "length of block {number}");
        if bytes == &ZEROS[..bytes.len()] && self.make_hole(start).is_ok() {
            return Ok(());
        }
        self.file.write_all_at(bytes, start)
    }

    fn make_hole(&self, start: u64) -> rustix::io::Result<()> {
        let flags = FallocateFlags::PUNCH_HOLE.union(FallocateFlags::KEEP_SIZE);
        fallocate(&self.file, flags, start, BLOCK_SIZE)
    }

    pub fn read(&self, offset: u64, bytes: &mut [u8]) -> io::Result<()> {
        self.file.read_exact_at(bytes, offset)
    }

    pub(crate) fn protect(&self) {
        let _ = self.file.metadata().and_then(|state| {
            let mut permissions = state.permissions();
            permissions.set_readonly(true);
            self.file.set_permissions(permissions)
        });
    }

    pub fn sync(&self) -> io::Result<()> {
        self.file.sync_data()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zeros_are_written_where_holes_are_not_possible() {
        let write_to = |device| {
            let file = File::options().write(true).open(device).unwrap();
            DataFile { file, size: 5 }.write_block(0, &[0; 5])
        };

        assert!(write_to("/dev/null").is_ok());
        assert!(write_to("/dev/full").is_err());
    }

    #[test]
    fn failed_sync_is_reported() {
        let file = File::open("/dev/null").unwrap();

        assert!(DataFile { file, size: 0 }.sync().is_err());
    }
}
