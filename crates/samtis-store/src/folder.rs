use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use crate::{BlockMap, DataFile, FileState, FinalName, FreeSpace, OpenError};

pub const CONTROL_SOCKET: &str = "control.socket";
const OWN_NAMES: [&str; 2] = ["lock", CONTROL_SOCKET];
const OWN_ENDINGS: [&str; 3] = [".map", ".map.new", ".partial"];

pub struct ImageFiles {
    pub data: DataFile,
    pub map: BlockMap,
    pub final_name: FinalName,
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

    pub fn free_space(&self) -> Result<FreeSpace, OpenError> {
        let folder = self.opened.try_clone();
        let folder = folder.map_err(OpenError::at(&self.path))?;
        Ok(FreeSpace { folder })
    }

    pub fn open_saved_image(&mut self, name: &str) -> Result<SavedImage, OpenError> {
        check_name(name)?;
        let map_path = self.path.join(format!("{name}.map"));
        if !map_path.try_exists().map_err(OpenError::at(&map_path))? {
            return Err(OpenError::NoData(name.to_string()));
        }
        let (source, state) = BlockMap::image_of(&map_path)?;
        let files = self.open_image(name, &source, state)?;
        let size = state.size;
        Ok(SavedImage { size, files })
    }

    pub fn open_image(
        &mut self,
        name: &str,
        source: &str,
        state: impl Into<FileState>,
    ) -> Result<ImageFiles, OpenError> {
        let state = state.into();
        let size = state.size;
        check_name(name)?;
        if self.names.contains(name) {
            return Err(OpenError::NameTaken(name.to_string()));
        }
        let partial = self.path.join(format!("{name}.partial"));
        let finished = self.path.join(name);
        let map_path = self.path.join(format!("{name}.map"));
        let has_map = map_path.try_exists().map_err(OpenError::at(&map_path))?;
        let known_map = has_map.then(|| BlockMap::open(&map_path, source, state));
        let known_map = known_map.transpose()?;
        let is_complete = known_map.as_ref().map(BlockMap::missing_blocks) == Some(0);
        let has_partial = partial.try_exists().map_err(OpenError::at(&partial))?;
        let is_finished = is_complete && !has_partial;
        let has_finished = finished.try_exists().map_err(OpenError::at(&finished))?;
        if has_finished && !is_finished {
            return Err(OpenError::InTheWay(finished));
        }
        let (data, map) = match known_map {
            Some(map) if is_finished => (DataFile::open(&finished, size, false)?, map),
            Some(map) => (DataFile::open(&partial, size, true)?, map),
            None => {
                let data = DataFile::create(&partial, size)?;
                let map = BlockMap::create(&map_path, source, state, &self.opened)?;
                (data, map)
            }
        };
        let folder = self.opened.try_clone();
        let final_name = FinalName {
            folder: folder.map_err(OpenError::at(&self.path))?,
            partial,
            finished,
        };
        if map.missing_blocks() == 0 {
            let renamed = final_name.give_to(&data);
            renamed.map_err(OpenError::at(&final_name.finished))?;
        }
        self.names.insert(name.to_string());
        Ok(ImageFiles {
            data,
            map,
            final_name,
        })
    }
}

fn check_name(name: &str) -> Result<(), OpenError> {
    if Path::new(name).file_name() != Some(OsStr::new(name)) {
        return Err(OpenError::InvalidName(name.to_string()));
    }
    if OWN_NAMES.contains(&name) || OWN_ENDINGS.iter().any(|ending| name.ends_with(ending)) {
        return Err(OpenError::ReservedName(name.to_string()));
    }
    Ok(())
}
