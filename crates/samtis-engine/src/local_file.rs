use std::fs::{self, File};
use std::io::{self, ErrorKind, Seek, SeekFrom};
use std::os::unix::fs::{FileExt, FileTypeExt, MetadataExt};
use std::path::{Path, absolute};
use std::sync::Arc;
use std::sync::mpsc::{Sender, channel};
use std::thread;

use samtis_core::BLOCK_SIZE;
use samtis_store::FileState;

use crate::first_size::FirstSize;
use crate::source::{Answers, Line, Source};

pub struct LocalFile {
    path: String,
    first_size: FirstSize,
}

impl LocalFile {
    pub fn new(path: &Path) -> io::Result<Self> {
        let not_text = || io::Error::new(ErrorKind::InvalidFilename, "the path is not UTF-8 text");
        let path = absolute(path)?.into_os_string().into_string();
        let path = path.map_err(|_| not_text())?;
        let kind = fs::metadata(&path)?.file_type();
        if !kind.is_file() && !kind.is_block_device() {
            let error = "neither a file nor a disk";
            return Err(io::Error::new(ErrorKind::InvalidInput, error));
        }
        File::open(&path)?;
        let first_size = FirstSize::default();
        Ok(Self { path, first_size })
    }
}

impl Source for LocalFile {
    fn address(&self) -> String {
        format!("file://{}", self.path)
    }

    fn state(&self) -> io::Result<FileState> {
        let state = state_of(&mut File::open(&self.path)?)?;
        self.first_size.check(state.size)?;
        Ok(state)
    }

    fn connect(&self, answers: Answers) -> io::Result<Box<dyn Line>> {
        let file = File::open(&self.path)?;
        let size = self.state()?.size;
        let (requests, waiting) = channel();
        let line = Arc::new(());
        let is_wanted = Arc::downgrade(&line);
        thread::spawn(move || {
            for number in waiting.iter().take_while(|_| is_wanted.strong_count() > 0) {
                answers.answer(number, read_block(&file, size, number));
            }
        });
        Ok(Box::new(LocalLine {
            requests,
            _line: line,
        }))
    }
}

fn state_of(file: &mut File) -> io::Result<FileState> {
    let size = file.seek(SeekFrom::End(0))?;
    let state = file.metadata()?;
    let modified = state.is_file().then(|| state.mtime().max(0) as u64);
    Ok(FileState { size, modified })
}

struct LocalLine {
    requests: Sender<u64>,
    _line: Arc<()>,
}

impl Line for LocalLine {
    fn request(&mut self, block: u64) {
        let _ = self.requests.send(block);
    }
}

fn read_block(file: &File, size: u64, number: u64) -> io::Result<Vec<u8>> {
    let start = number * BLOCK_SIZE;
    let length = size.saturating_sub(start).min(BLOCK_SIZE);
    let mut bytes = vec![0; length as usize];
    file.read_exact_at(&mut bytes, start)?;
    Ok(bytes)
}
