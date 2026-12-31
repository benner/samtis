use std::fs::File;
use std::io;

use rustix::fs::fstatvfs;

pub struct FreeSpace {
    pub(crate) folder: File,
}

impl FreeSpace {
    pub fn bytes(&self) -> io::Result<u64> {
        let state = fstatvfs(&self.folder)?;
        Ok(state.f_bavail * state.f_frsize)
    }
}
