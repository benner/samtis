use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::path::PathBuf;

use crate::DataFile;

#[derive(Debug)]
pub struct FinalName {
    pub(crate) partial: PathBuf,
    pub(crate) finished: PathBuf,
    pub(crate) folder: File,
}

impl FinalName {
    pub fn give_to(&self, data: &DataFile) -> io::Result<()> {
        if self.partial.try_exists()? {
            if self.finished.try_exists()? {
                let text = format!("{:?} already exists", self.finished);
                return Err(io::Error::new(ErrorKind::AlreadyExists, text));
            }
            fs::rename(&self.partial, &self.finished)?;
            self.folder.sync_all()?;
        }
        data.protect();
        Ok(())
    }
}
