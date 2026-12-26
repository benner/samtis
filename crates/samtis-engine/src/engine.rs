use std::error::Error;
use std::fmt::{self, Display, Formatter};
use std::io;
use std::path::Path;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, OnceLock};
use std::thread::{self, JoinHandle};

use samtis_core::{Block, Core, Event, ImageId};
use samtis_store::{DataFile, Folder, OpenError};

use crate::event_loop::{EventLoop, ImageState, SaveTask};
use crate::message::Message;
use crate::source::{Answers, NamedSource, Source};
use crate::worker;

#[derive(Debug)]
pub enum StartError {
    Source { address: String, error: io::Error },
    Store(OpenError),
}

impl Display for StartError {
    fn fmt(&self, formatter: &mut Formatter) -> fmt::Result {
        match self {
            Self::Source { address, error } => write!(formatter, "{address}: {error}"),
            Self::Store(error) => error.fmt(formatter),
        }
    }
}

impl Error for StartError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    pub id: ImageId,
    pub name: String,
    pub size: u64,
    pub blocks_at_start: u64,
}

struct SharedImage {
    image: Image,
    data: Arc<DataFile>,
}

pub struct Engine {
    messages: Sender<Message>,
    images: Vec<SharedImage>,
    failure: Arc<OnceLock<String>>,
    threads: Vec<JoinHandle<()>>,
    _folder: Folder,
}

impl Engine {
    pub fn start(
        path: &Path,
        sources: Vec<NamedSource>,
        listener: Box<dyn FnMut(Event) + Send>,
    ) -> Result<Self, StartError> {
        let mut folder = Folder::open(path).map_err(StartError::Store)?;
        let (messages, waiting) = channel();
        let (mut images, mut states) = (Vec::new(), Vec::new());
        let (mut saved, mut workers) = (Vec::new(), Vec::new());
        for (position, NamedSource { name, source }) in sources.into_iter().enumerate() {
            let image = ImageId(position);
            let source: Arc<dyn Source> = source.into();
            let address = source.address();
            let answers = Answers {
                image,
                line: 0,
                messages: messages.clone(),
            };
            let connected = source
                .size()
                .and_then(|size| Ok((size, source.connect(answers)?)));
            let (size, line) = connected.map_err(|error| StartError::Source {
                address: address.clone(),
                error,
            })?;
            let files = folder.open_image(&name, &address, size);
            let files = files.map_err(StartError::Store)?;
            let numbers = files.map.blocks();
            let already_saved = saved.len();
            saved.extend(numbers.map(|number| Block { image, number }));
            let blocks_at_start = (saved.len() - already_saved) as u64;
            let (data, mut map) = (Arc::new(files.data), files.map);
            let written = data.clone();
            let (writer, writing) =
                worker::start(messages.clone(), move |(number, bytes): (u64, Vec<u8>)| {
                    written.write_block(number, &bytes)?;
                    Ok(Message::Written(Block { image, number }))
                });
            let synced = data.clone();
            let (saver, saving) = worker::start(messages.clone(), move |task| match task {
                SaveTask::Sync => synced.sync().map(|()| Message::Synced(image)),
                SaveTask::AddToMap(numbers) => {
                    map.add(&numbers).map(|()| Message::AddedToMap(image))
                }
            });
            workers.extend([writing, saving]);
            let image = Image {
                id: image,
                name,
                size,
                blocks_at_start,
            };
            images.push(SharedImage { image, data });
            states.push(ImageState {
                source,
                size,
                line: Some(line),
                line_number: 0,
                writer,
                saver,
            });
        }
        let sizes: Vec<u64> = images.iter().map(|shared| shared.image.size).collect();
        let core = Core::resume(&sizes, saved);
        let mut event_loop = EventLoop::new(core, states, messages.clone(), listener);
        let failure = Arc::new(OnceLock::new());
        let failed = failure.clone();
        let mut threads = vec![thread::spawn(move || {
            if let Some(error) = event_loop.run(&waiting) {
                let _ = failed.set(error.to_string());
            }
        })];
        threads.extend(workers);
        Ok(Self {
            messages,
            images,
            failure,
            threads,
            _folder: folder,
        })
    }

    pub fn start_background(&self) {
        let _ = self.messages.send(Message::StartBackground);
    }

    pub fn images(&self) -> impl Iterator<Item = &Image> {
        self.images.iter().map(|shared| &shared.image)
    }

    pub fn failure(&self) -> Option<&str> {
        self.failure.get().map(String::as_str)
    }

    pub fn read(&self, image: ImageId, offset: u64, length: u64) -> io::Result<Vec<u8>> {
        let SharedImage {
            image: shared,
            data,
        } = &self.images[image.0];
        let length = length.min(shared.size.saturating_sub(offset));
        let (reply, answer) = channel();
        let _ = self.messages.send(Message::Read {
            image,
            offset,
            length,
            reply,
        });
        let is_here = answer.recv().map_err(|_| self.stopped())?;
        if !is_here {
            return Err(io::Error::other("the source does not deliver this data"));
        }
        let mut bytes = vec![0; length as usize];
        data.read(offset, &mut bytes)?;
        Ok(bytes)
    }

    fn stopped(&self) -> io::Error {
        io::Error::other(self.failure().unwrap_or("samtis has stopped"))
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.messages.send(Message::Stop);
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::Line;

    struct NeverAnswers;

    impl Source for NeverAnswers {
        fn address(&self) -> String {
            "test".to_string()
        }

        fn size(&self) -> io::Result<u64> {
            Ok(5)
        }

        fn connect(&self, _: Answers) -> io::Result<Box<dyn Line>> {
            Ok(Box::new(Self))
        }
    }

    impl Line for NeverAnswers {
        fn request(&mut self, _: u64) {}
    }

    #[test]
    fn failed_disk_ends_waiting_and_later_reads_with_its_error() {
        let path = std::env::temp_dir().join(format!("samtis-engine-{}", std::process::id()));
        let source = NamedSource {
            name: "disk".to_string(),
            source: Box::new(NeverAnswers),
        };
        let engine = Engine::start(&path, vec![source], Box::new(|_| {})).unwrap();

        let waiting = thread::scope(|scope| {
            let waiting = scope.spawn(|| engine.read(ImageId(0), 0, 5));
            thread::sleep(std::time::Duration::from_millis(50));
            let full = io::Error::other("the disk is full");
            engine.messages.send(Message::DiskFailed(full)).unwrap();
            waiting.join().unwrap()
        });
        let later = engine.read(ImageId(0), 0, 5);

        std::fs::remove_dir_all(&path).unwrap();
        for result in [waiting, later] {
            assert_eq!(result.unwrap_err().to_string(), "the disk is full");
        }
    }
}
