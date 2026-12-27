use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs::{DirBuilder, File};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use crate::{BlockMap, DataFile, OpenError};

pub struct ImageFiles {
    pub data: DataFile,
    pub map: BlockMap,
}

pub struct Folder {
    path: PathBuf,
    locked: File,
    names: BTreeSet<String>,
}

impl Folder {
    pub fn open(folder: &Path) -> Result<Self, OpenError> {
        let path = folder.join("data");
        let mut builder = DirBuilder::new();
        let created = builder.recursive(true).mode(0o700).create(&path);
        created.map_err(OpenError::at(&path))?;
        let locked = File::open(&path).map_err(OpenError::at(&path))?;
        locked.try_lock().map_err(|error| OpenError::NotLocked {
            path: folder.to_path_buf(),
            error: error.into(),
        })?;
        Ok(Self {
            path,
            locked,
            names: BTreeSet::new(),
        })
    }

    pub fn open_image(
        &mut self,
        name: &str,
        source: &str,
        size: u64,
    ) -> Result<ImageFiles, OpenError> {
        if Path::new(name).file_name() != Some(OsStr::new(name)) {
            return Err(OpenError::InvalidName(name.to_string()));
        }
        if self.names.contains(name) {
            return Err(OpenError::NameTaken(name.to_string()));
        }
        let data_path = self.path.join(format!("{name}.partial"));
        let map_path = self.path.join(format!("{name}.map"));
        let has_map = map_path.try_exists().map_err(OpenError::at(&map_path))?;
        let files = if has_map {
            ImageFiles {
                map: BlockMap::open(&map_path, source, size)?,
                data: DataFile::open(&data_path, size)?,
            }
        } else {
            ImageFiles {
                data: DataFile::create(&data_path, size)?,
                map: BlockMap::create(&map_path, source, size, &self.locked)?,
            }
        };
        self.names.insert(name.to_string());
        Ok(files)
    }
}
