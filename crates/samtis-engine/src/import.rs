use std::error::Error;
use std::fmt::{self, Display, Formatter};
use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

use samtis_core::BLOCK_SIZE;
use samtis_store::{Folder, ImageFiles, OpenError};

use crate::earlier_data::{BLOCKS_LOOKED_AT, is_from, spread};
use crate::source::NamedSource;

#[derive(Debug)]
pub enum ImportError {
    Copy { path: PathBuf, problem: String },
    Differs { path: PathBuf, address: String },
    HasData { name: String },
    NotSaved { name: String, error: io::Error },
    Source { address: String, error: io::Error },
    Store(OpenError),
}

impl Display for ImportError {
    fn fmt(&self, formatter: &mut Formatter) -> fmt::Result {
        match self {
            Self::Copy { path, problem } => write!(formatter, "{}: {problem}", path.display()),
            Self::Differs { path, address } => write!(
                formatter,
                "{}: its data differs from {address}, nothing was imported",
                path.display()
            ),
            Self::HasData { name } => write!(
                formatter,
                "{name}: the folder already has data of it, nothing was imported"
            ),
            Self::NotSaved { name, error } => {
                write!(formatter, "{name}: cannot save data: {error}")
            }
            Self::Source { address, error } => write!(formatter, "{address}: {error}"),
            Self::Store(error) => error.fmt(formatter),
        }
    }
}

impl Error for ImportError {}

#[derive(Debug, PartialEq, Eq)]
pub struct Imported {
    pub blocks_here: u64,
    pub blocks_in_image: u64,
    pub empty_blocks: u64,
}

pub fn import(
    folder: &Path,
    NamedSource { name, source }: NamedSource,
    copy: &Path,
    mut on_progress: impl FnMut(u64, u64),
) -> Result<Imported, ImportError> {
    let bad_copy = |problem: String| ImportError::Copy {
        path: copy.to_path_buf(),
        problem,
    };
    let unreadable = |error: io::Error| bad_copy(error.to_string());
    let file = File::open(copy).map_err(unreadable)?;
    let state = file.metadata().map_err(unreadable)?;
    if !state.is_file() {
        return Err(bad_copy("not a file".to_string()));
    }
    let mut folder = Folder::open(folder).map_err(ImportError::Store)?;
    let address = source.address();
    let at_source = |error| ImportError::Source {
        address: address.clone(),
        error,
    };
    let size = source.size().map_err(at_source)?;
    let length = state.len();
    if length > size {
        let problem = format!("it has {length} bytes, but {address} has only {size}");
        return Err(bad_copy(problem));
    }
    let blocks_in_image = size.div_ceil(BLOCK_SIZE);
    let is_whole = length == size;
    let count = if is_whole {
        blocks_in_image
    } else {
        length / BLOCK_SIZE
    };
    let numbers: Vec<u64> = (0..count).collect();
    let read = |start, bytes: &mut [u8]| file.read_exact_at(bytes, start);
    let block_with_data = |number: u64| {
        let start = number * BLOCK_SIZE;
        let mut bytes = vec![0; BLOCK_SIZE.min(size - start) as usize];
        read(start, &mut bytes).map_err(unreadable)?;
        let has_data = bytes.iter().any(|&byte| byte != 0);
        Ok(has_data.then_some(bytes))
    };
    let samples = spread(&numbers, BLOCKS_LOOKED_AT);
    let looked_at = samples.len();
    let mut with_data = Vec::new();
    for number in samples {
        with_data.extend(block_with_data(number)?.map(|_| number));
    }
    if with_data.is_empty() && looked_at > 0 {
        let problem = format!("all {looked_at} blocks that were looked at have only zeros");
        return Err(bad_copy(problem));
    }
    let problem = "the copy cannot be read";
    if !is_from(&*source, size, &with_data, &read, problem).map_err(at_source)? {
        let path = copy.to_path_buf();
        return Err(ImportError::Differs { path, address });
    }
    let files = folder.open_image(&name, &address, size);
    let ImageFiles { data, mut map } = files.map_err(ImportError::Store)?;
    if map.blocks().next().is_some() {
        return Err(ImportError::HasData { name });
    }
    let not_saved = |error| ImportError::NotSaved {
        name: name.clone(),
        error,
    };
    let mut here = Vec::new();
    for number in numbers {
        if let Some(bytes) = block_with_data(number)? {
            data.write_block(number, &bytes).map_err(not_saved)?;
            here.push(number);
        }
        on_progress(number + 1, count);
    }
    data.sync().map_err(not_saved)?;
    map.add(&here).map_err(not_saved)?;
    let blocks_here = here.len() as u64;
    Ok(Imported {
        blocks_here,
        blocks_in_image,
        empty_blocks: count - blocks_here,
    })
}
