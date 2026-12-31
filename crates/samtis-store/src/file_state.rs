#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileState {
    pub size: u64,
    pub modified: Option<u64>,
}

impl From<u64> for FileState {
    fn from(size: u64) -> Self {
        let modified = None;
        Self { size, modified }
    }
}
