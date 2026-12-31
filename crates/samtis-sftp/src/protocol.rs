use std::io::{self, ErrorKind, Read};

use samtis_engine::FileState;

use crate::messages::printable;

pub(crate) const INIT: u8 = 1;
pub(crate) const VERSION: u8 = 2;
pub(crate) const OPEN: u8 = 3;
pub(crate) const CLOSE: u8 = 4;
pub(crate) const READ: u8 = 5;
pub(crate) const FILE_STATE: u8 = 8;
pub(crate) const STATUS: u8 = 101;
pub(crate) const HANDLE: u8 = 102;
pub(crate) const DATA: u8 = 103;
pub(crate) const ATTRIBUTES: u8 = 105;

pub(crate) const PROTOCOL_VERSION: u32 = 3;
pub(crate) const OPEN_FOR_READING: u32 = 1;

const NO_SUCH_FILE: u32 = 2;
const PERMISSION_DENIED: u32 = 3;
const HAS_SIZE: u32 = 1;
const HAS_OWNER: u32 = 2;
const HAS_MODE: u32 = 4;
const HAS_TIMES: u32 = 8;
const FILE_TYPE: u32 = 0o170_000;
const REGULAR_FILE: u32 = 0o100_000;
const LONGEST_MESSAGE: u32 = 1024 * 1024;
const LONGEST_ERROR_TEXT: usize = 200;

pub(crate) fn damaged() -> io::Error {
    io::Error::new(ErrorKind::InvalidData, "the server sent a damaged message")
}

pub(crate) struct Request(Vec<u8>);

impl Request {
    pub(crate) fn new(kind: u8) -> Self {
        Self(vec![0, 0, 0, 0, kind])
    }

    pub(crate) fn number(mut self, number: u32) -> Self {
        self.0.extend(number.to_be_bytes());
        self
    }

    pub(crate) fn long_number(mut self, number: u64) -> Self {
        self.0.extend(number.to_be_bytes());
        self
    }

    pub(crate) fn text(mut self, text: &[u8]) -> Self {
        self = self.number(text.len() as u32);
        self.0.extend(text);
        self
    }

    pub(crate) fn into_bytes(mut self) -> Vec<u8> {
        let length = self.0.len() as u32 - 4;
        self.0[..4].copy_from_slice(&length.to_be_bytes());
        self.0
    }
}

pub(crate) struct Answer {
    pub(crate) kind: u8,
    bytes: Vec<u8>,
    position: usize,
}

impl Answer {
    pub(crate) fn read(input: &mut impl Read) -> io::Result<Self> {
        let mut length = [0; 4];
        input.read_exact(&mut length)?;
        let length = u32::from_be_bytes(length);
        if length == 0 || length > LONGEST_MESSAGE {
            return Err(damaged());
        }
        let mut bytes = vec![0; length as usize];
        input.read_exact(&mut bytes)?;
        Ok(Self {
            kind: bytes[0],
            bytes,
            position: 1,
        })
    }

    fn take(&mut self, length: usize) -> io::Result<&[u8]> {
        let start = self.position;
        self.position += length;
        self.bytes.get(start..self.position).ok_or_else(damaged)
    }

    pub(crate) fn number(&mut self) -> io::Result<u32> {
        let mut bytes = [0; 4];
        bytes.copy_from_slice(self.take(4)?);
        Ok(u32::from_be_bytes(bytes))
    }

    pub(crate) fn long_number(&mut self) -> io::Result<u64> {
        let (high, low) = (self.number()?, self.number()?);
        Ok(u64::from(high) << 32 | u64::from(low))
    }

    pub(crate) fn text(&mut self) -> io::Result<&[u8]> {
        let length = self.number()?;
        self.take(length as usize)
    }

    pub(crate) fn error(&mut self) -> io::Error {
        let code = self.number().unwrap_or_default();
        let kind = match code {
            NO_SUCH_FILE => return ErrorKind::NotFound.into(),
            PERMISSION_DENIED => return ErrorKind::PermissionDenied.into(),
            _ => ErrorKind::Other,
        };
        let text = self.text().unwrap_or_default();
        let text: String = printable(text).chars().take(LONGEST_ERROR_TEXT).collect();
        io::Error::new(kind, format!("the server answered: {text} ({code})"))
    }

    pub(crate) fn file_state(&mut self) -> io::Result<FileState> {
        let flags = self.number()?;
        let refused = |text| io::Error::new(ErrorKind::InvalidInput, text);
        if flags & HAS_SIZE == 0 {
            return Err(refused("the server does not tell the size"));
        }
        let size = self.long_number()?;
        if flags & HAS_OWNER != 0 {
            self.take(8)?;
        }
        if flags & HAS_MODE != 0 && self.number()? & FILE_TYPE != REGULAR_FILE {
            return Err(refused("not a file"));
        }
        let modified = if flags & HAS_TIMES == 0 {
            None
        } else {
            self.take(4)?;
            Some(u64::from(self.number()?))
        };
        Ok(FileState { size, modified })
    }
}
