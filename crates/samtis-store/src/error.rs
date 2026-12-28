use std::error::Error;
use std::fmt::{self, Display, Formatter};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub enum OpenError {
    NotLocked {
        path: PathBuf,
        error: io::Error,
    },
    InvalidName(String),
    NameTaken(String),
    NoData(String),
    NotAMap(PathBuf),
    SourceTooLong(String),
    DataWithoutMap(PathBuf),
    DataMissing(PathBuf),
    WrongLength {
        path: PathBuf,
        found: u64,
        expected: u64,
    },
    OtherImage {
        path: PathBuf,
        found: String,
        expected: String,
    },
    System {
        path: PathBuf,
        error: io::Error,
    },
}

impl OpenError {
    pub(crate) fn at(path: &Path) -> impl FnOnce(io::Error) -> Self {
        let path = path.to_path_buf();
        |error| Self::System { path, error }
    }
}

impl Display for OpenError {
    fn fmt(&self, formatter: &mut Formatter) -> fmt::Result {
        match self {
            Self::NotLocked { path, error } if error.kind() == ErrorKind::WouldBlock => {
                write!(formatter, "another samtis uses {path:?}")
            }
            Self::NotLocked { path, error } => {
                write!(formatter, "{path:?} cannot be locked: {error}")
            }
            Self::InvalidName(name) => write!(formatter, "{name:?} is not a file name"),
            Self::NameTaken(name) => write!(formatter, "two images are called {name:?}"),
            Self::NoData(name) => write!(formatter, "the folder has no data of {name:?}"),
            Self::NotAMap(path) => write!(formatter, "{path:?} is not a map of samtis"),
            Self::SourceTooLong(source) => write!(formatter, "the address {source:?} is too long"),
            Self::DataWithoutMap(path) => write!(
                formatter,
                "{path:?} has content, but its map is missing, so nobody knows which parts are valid"
            ),
            Self::DataMissing(path) => {
                write!(formatter, "{path:?} is missing, but its map is there")
            }
            Self::WrongLength {
                path,
                found,
                expected,
            } => write!(
                formatter,
                "{path:?} has {found} bytes instead of {expected}"
            ),
            Self::OtherImage {
                path,
                found,
                expected,
            } => write!(
                formatter,
                "{path:?} belongs to something else: it says {found:?}, expected is {expected:?}"
            ),
            Self::System { path, error } => write!(formatter, "{path:?}: {error}"),
        }
    }
}

impl Error for OpenError {}
