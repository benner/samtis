use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use crate::{BlockMap, DataFile, OpenError};

pub struct ImageFiles {
    pub data: DataFile,
    pub map: BlockMap,
}

pub struct SavedImage {
    pub size: u64,
    pub files: ImageFiles,
}

pub struct Folder {
    path: PathBuf,
    opened: File,
    _locked: File,
    names: BTreeSet<String>,
}

impl Folder {
    pub fn open_existing(folder: &Path) -> Result<Self, OpenError> {
        let path = folder.join("data");
        fs::metadata(&path).map_err(OpenError::at(&path))?;
        Self::open(folder)
    }

    pub fn open(folder: &Path) -> Result<Self, OpenError> {
        let path = folder.join("data");
        let mut builder = DirBuilder::new();
        let created = builder.recursive(true).mode(0o700).create(&path);
        created.map_err(OpenError::at(&path))?;
        let opened = File::open(&path).map_err(OpenError::at(&path))?;
        let lock_path = path.join("lock");
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(false).mode(0o600);
        let locked = options.open(&lock_path);
        let locked = locked.map_err(OpenError::at(&lock_path))?;
        locked.try_lock().map_err(|error| OpenError::NotLocked {
            path: folder.to_path_buf(),
            error: error.into(),
        })?;
        Ok(Self {
            path,
            opened,
            _locked: locked,
            names: BTreeSet::new(),
        })
    }

    pub fn open_saved_image(&mut self, name: &str) -> Result<SavedImage, OpenError> {
        check_name(name)?;
        let map_path = self.path.join(format!("{name}.map"));
        if !map_path.try_exists().map_err(OpenError::at(&map_path))? {
            return Err(OpenError::NoData(name.to_string()));
        }
        let (source, size) = BlockMap::image_of(&map_path)?;
        let files = self.open_image(name, &source, size)?;
        Ok(SavedImage { size, files })
    }

    pub fn open_image(
        &mut self,
        name: &str,
        source: &str,
        size: u64,
    ) -> Result<ImageFiles, OpenError> {
        check_name(name)?;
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
                map: BlockMap::create(&map_path, source, size, &self.opened)?,
            }
        };
        self.names.insert(name.to_string());
        Ok(files)
    }
}

fn check_name(name: &str) -> Result<(), OpenError> {
    if Path::new(name).file_name() == Some(OsStr::new(name)) {
        Ok(())
    } else {
        Err(OpenError::InvalidName(name.to_string()))
    }
}
