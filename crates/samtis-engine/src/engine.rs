use std::error::Error;
use std::fmt::{self, Display, Formatter};
use std::io;
use std::num::NonZeroU64;
use std::path::Path;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use samtis_core::{Block, Core, ImageId, Input};
use samtis_store::{DataFile, Folder, OpenError};

use crate::earlier_data::is_from;
use crate::event_loop::{EventLoop, ImageState, Listener, SaveTask};
use crate::message::Message;
use crate::original::{Original, watch};
use crate::source::{Answers, NamedSource, Source};
use crate::worker;

#[derive(Debug)]
pub enum StartError {
    Source { address: String, error: io::Error },
    Store(OpenError),
    OtherData { address: String },
}

impl Display for StartError {
    fn fmt(&self, formatter: &mut Formatter) -> fmt::Result {
        match self {
            Self::Source { address, error } => write!(formatter, "{address}: {error}"),
            Self::Store(error) => error.fmt(formatter),
            Self::OtherData { address } => write!(
                formatter,
                "{address}: its data differs from what was downloaded before, \
                 use a new folder for another disk"
            ),
        }
    }
}

impl Error for StartError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    pub id: ImageId,
    pub name: String,
    pub line_name: String,
    pub size: u64,
    pub blocks_at_start: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnLineLoss {
    Fail,
    Wait,
}

impl OnLineLoss {
    fn apply(self, core: Core) -> Core {
        match self {
            Self::Fail => core,
            Self::Wait => core.wait_for_lost_lines(),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Settings {
    pub on_line_loss: OnLineLoss,
    pub keep_free: u64,
    pub speed_limit: Option<NonZeroU64>,
    pub accept_changed_files: bool,
    pub pause_between_checks: Duration,
}

struct SharedImage {
    image: Image,
    data: Arc<DataFile>,
    failure: Arc<OnceLock<String>>,
}

pub struct Engine {
    messages: Sender<Message>,
    images: Vec<SharedImage>,
    threads: Mutex<Vec<JoinHandle<()>>>,
    _watching: Sender<()>,
    _folder: Folder,
}

impl Engine {
    pub fn start(
        path: &Path,
        sources: Vec<NamedSource>,
        settings: Settings,
        listener: Listener,
    ) -> Result<Self, StartError> {
        let mut folder = Folder::open(path).map_err(StartError::Store)?;
        let (messages, waiting) = channel();
        let (mut images, mut states) = (Vec::new(), Vec::new());
        let (mut saved, mut workers) = (Vec::new(), Vec::new());
        let mut originals = Vec::new();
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
                .state()
                .and_then(|state| Ok((state, source.connect(answers)?)));
            let (state, line) = connected.map_err(|error| StartError::Source {
                address: address.clone(),
                error,
            })?;
            let size = state.size;
            let files = match folder.open_image(&name, &address, state) {
                Err(OpenError::Changed { before, .. })
                    if settings.accept_changed_files && before.size == size =>
                {
                    folder.open_image(&name, &address, before)
                }
                files => files,
            };
            let files = files.map_err(StartError::Store)?;
            let numbers: Vec<u64> = files.map.blocks().collect();
            let read = |start, bytes: &mut [u8]| files.data.read(start, bytes);
            match is_from(&*source, size, &numbers, &read, "the saved blocks") {
                Ok(true) => {}
                Ok(false) => return Err(StartError::OtherData { address }),
                Err(error) => return Err(StartError::Source { address, error }),
            }
            let blocks_at_start = numbers.len() as u64;
            saved.extend(numbers.into_iter().map(|number| Block { image, number }));
            let (data, mut map) = (Arc::new(files.data), files.map);
            let final_name = files.final_name;
            let written = data.clone();
            let (writer, writing) = worker::start(
                messages.clone(),
                image,
                move |(number, bytes): (u64, Vec<u8>)| {
                    written.write_block(number, &bytes)?;
                    Ok(Message::Written(Block { image, number }))
                },
            );
            let is_complete = map.missing_blocks() == 0;
            let original = Arc::new(Original::new(source.clone(), state, is_complete));
            originals.push(original.clone());
            let (checked, changes) = (original.clone(), messages.clone());
            let synced = data.clone();
            let (saver, saving) = worker::start(messages.clone(), image, move |task| match task {
                SaveTask::Sync => synced.sync().map(|()| Message::Synced(image)),
                SaveTask::AddToMap(numbers) => {
                    map.add(&numbers)?;
                    if map.missing_blocks() == 0 {
                        if let Some(change) = checked.change_now() {
                            let _ = changes.send(Message::Changed { image, change });
                        } else {
                            final_name.give_to(&synced)?;
                            checked.completed();
                        }
                    }
                    Ok(Message::AddedToMap(image))
                }
            });
            workers.extend([writing, saving]);
            let image = Image {
                id: image,
                name,
                line_name: source.line_name(),
                size,
                blocks_at_start,
            };
            let failure = Arc::new(OnceLock::new());
            images.push(SharedImage {
                image,
                data,
                failure: failure.clone(),
            });
            states.push(ImageState {
                original,
                size,
                line: Some(line),
                line_number: 0,
                writer,
                saver,
                failure,
            });
        }
        let sizes: Vec<u64> = images.iter().map(|shared| shared.image.size).collect();
        let mut core = settings.on_line_loss.apply(Core::resume(&sizes, saved));
        if let Some(limit) = settings.speed_limit {
            core.handle(Duration::ZERO, Input::LimitBackground(limit));
        }
        let space = folder.free_space().map_err(StartError::Store)?;
        let space_is_low = Box::new(move || {
            let free = space.bytes();
            free.is_ok_and(|free| free < settings.keep_free)
        });
        let mut event_loop = EventLoop::new(core, states, space_is_low, messages.clone(), listener);
        let (watching, stopped) = channel();
        let changes = messages.clone();
        thread::spawn(move || {
            watch(
                &originals,
                settings.pause_between_checks,
                &changes,
                &stopped,
            );
        });
        let mut threads = vec![thread::spawn(move || event_loop.run(&waiting))];
        threads.extend(workers);
        Ok(Self {
            messages,
            images,
            threads: Mutex::new(threads),
            _watching: watching,
            _folder: folder,
        })
    }

    pub fn start_background(&self) {
        let _ = self.messages.send(Message::StartBackground);
    }

    pub fn pause(&self, image: ImageId) {
        let _ = self.messages.send(Message::Pause(image));
    }

    pub fn resume(&self, image: ImageId) {
        let _ = self.messages.send(Message::Resume(image));
    }

    pub fn stop(&self) {
        let _ = self.messages.send(Message::Stop);
        let threads = self.threads.lock();
        for thread in threads.unwrap_or_else(PoisonError::into_inner).drain(..) {
            let _ = thread.join();
        }
    }

    pub fn images(&self) -> impl Iterator<Item = &Image> {
        self.images.iter().map(|shared| &shared.image)
    }

    pub fn failure(&self, image: ImageId) -> Option<&str> {
        self.images[image.0].failure.get().map(String::as_str)
    }

    pub fn read(&self, image: ImageId, offset: u64, length: u64) -> io::Result<Vec<u8>> {
        let SharedImage {
            image: shared,
            data,
            ..
        } = &self.images[image.0];
        let length = length.min(shared.size.saturating_sub(offset));
        let (reply, answer) = channel();
        let _ = self.messages.send(Message::Read {
            image,
            offset,
            length,
            reply,
        });
        let stopped = |_| io::Error::other("samtis has stopped");
        if !answer.recv().map_err(stopped)? {
            let failure = self.failure(image);
            let reason = failure.unwrap_or("the source does not deliver this data");
            return Err(io::Error::other(reason));
        }
        let mut bytes = vec![0; length as usize];
        data.read(offset, &mut bytes)?;
        Ok(bytes)
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use samtis_core::{Action, Input, READ_TIME_LIMIT, ReadId};

    use samtis_store::FileState;

    use super::*;
    use crate::local_file::LocalFile;
    use crate::source::Line;

    struct NeverAnswers;

    impl Source for NeverAnswers {
        fn address(&self) -> String {
            "test".to_string()
        }

        fn state(&self) -> io::Result<FileState> {
            Ok(Line::state(self))
        }

        fn connect(&self, _: Answers) -> io::Result<Box<dyn Line>> {
            Ok(Box::new(Self))
        }
    }

    impl Line for NeverAnswers {
        fn state(&self) -> FileState {
            5.into()
        }

        fn request(&mut self, _: u64) {}
    }

    #[test]
    fn reads_get_a_time_limit_only_when_they_shall_fail() {
        for (on_line_loss, is_limited) in [(OnLineLoss::Fail, true), (OnLineLoss::Wait, false)] {
            let mut core = on_line_loss.apply(Core::new(&[5]));
            let image = ImageId(0);
            let read = Input::ReadArrived {
                image,
                read: ReadId(1),
                offset: 0,
                length: 5,
            };
            core.handle(Duration::ZERO, read);

            let lost = core.handle(Duration::ZERO, Input::LineLost(image));

            let limit = Action::WakeAt(READ_TIME_LIMIT);
            assert_eq!(lost.actions.contains(&limit), is_limited);
        }
    }

    #[test]
    fn failed_disk_ends_only_the_reads_of_its_image() {
        let path = std::env::temp_dir().join(format!("samtis-engine-{}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("source"), "works").unwrap();
        let sources = vec![
            NamedSource {
                name: "fails".to_string(),
                source: Box::new(NeverAnswers),
            },
            NamedSource {
                name: "works".to_string(),
                source: Box::new(LocalFile::new(&path.join("source")).unwrap()),
            },
        ];
        let settings = Settings {
            on_line_loss: OnLineLoss::Fail,
            keep_free: 0,
            speed_limit: None,
            accept_changed_files: false,
            pause_between_checks: Duration::from_secs(60),
        };
        let engine = Engine::start(&path, sources, settings, Box::new(|_, _| {})).unwrap();
        let (fails, works) = (ImageId(0), ImageId(1));

        let waiting = thread::scope(|scope| {
            let waiting = scope.spawn(|| engine.read(fails, 0, 5));
            thread::sleep(std::time::Duration::from_millis(50));
            let error = io::Error::other("the disk is full");
            let failed = Message::DiskFailed {
                image: fails,
                error,
            };
            engine.messages.send(failed).unwrap();
            waiting.join().unwrap()
        });
        let later = engine.read(fails, 0, 5);
        let other = engine.read(works, 0, 5);

        std::fs::remove_dir_all(&path).unwrap();
        for result in [waiting, later] {
            assert_eq!(
                result.unwrap_err().to_string(),
                "cannot save data: the disk is full"
            );
        }
        assert_eq!(
            engine.failure(fails),
            Some("cannot save data: the disk is full")
        );
        assert_eq!(engine.failure(works), None);
        assert_eq!(other.unwrap(), b"works");
        engine.stop();
        let stopped = engine.read(works, 0, 5).unwrap_err();
        assert_eq!(stopped.to_string(), "samtis has stopped");
    }
}
