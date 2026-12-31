use std::io;
use std::sync::mpsc::Sender;

use samtis_core::{Block, ImageId};
use samtis_store::FileState;

use crate::message::Message;

pub trait Source: Send + Sync + 'static {
    fn address(&self) -> String;
    fn line_name(&self) -> String {
        self.address()
    }
    fn state(&self) -> io::Result<FileState>;
    fn connect(&self, answers: Answers) -> io::Result<Box<dyn Line>>;
}

pub trait Line: Send {
    fn state(&self) -> FileState;
    fn request(&mut self, block: u64);
}

pub struct NamedSource {
    pub name: String,
    pub source: Box<dyn Source>,
}

#[derive(Clone)]
pub struct Answers {
    pub(crate) image: ImageId,
    pub(crate) line: u64,
    pub(crate) messages: Sender<Message>,
}

impl Answers {
    pub fn answer(&self, number: u64, bytes: io::Result<Vec<u8>>) {
        let image = self.image;
        let _ = self.messages.send(Message::Answer {
            block: Block { image, number },
            line: self.line,
            bytes,
        });
    }

    pub fn line_alive(&self) {
        let (image, line) = (self.image, self.line);
        let _ = self.messages.send(Message::LineAlive { image, line });
    }

    pub fn line_lost(&self) {
        let (image, line) = (self.image, self.line);
        let _ = self.messages.send(Message::LineLost { image, line });
    }
}
