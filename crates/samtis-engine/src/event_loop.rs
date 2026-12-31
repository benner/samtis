use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use samtis_core::{Action, BLOCK_SIZE, Block, Core, Event, ImageId, Input, ReadId, Step};

use crate::message::Message;
use crate::original::Original;
use crate::source::{Answers, Line};

pub type Listener = Box<dyn FnMut(Event, Option<&str>) + Send>;

const LONGEST_SLEEP: Duration = Duration::from_secs(3600);

pub(crate) enum SaveTask {
    Sync,
    AddToMap(Vec<u64>),
}

pub(crate) struct ImageState {
    pub(crate) original: Arc<Original>,
    pub(crate) size: u64,
    pub(crate) line: Option<Box<dyn Line>>,
    pub(crate) line_number: u64,
    pub(crate) writer: Sender<(u64, Vec<u8>)>,
    pub(crate) saver: Sender<SaveTask>,
    pub(crate) failure: Arc<OnceLock<String>>,
}

impl ImageState {
    fn close_line(&mut self) {
        self.line = None;
        self.line_number += 1;
    }

    fn length_of(&self, number: u64) -> u64 {
        BLOCK_SIZE.min(self.size - number * BLOCK_SIZE)
    }
}

pub(crate) struct EventLoop {
    started: Instant,
    core: Core,
    images: Vec<ImageState>,
    space_is_low: Box<dyn Fn() -> bool + Send>,
    messages: Sender<Message>,
    listener: Listener,
    inputs: VecDeque<Input>,
    timers: BTreeSet<Duration>,
    fetched: BTreeMap<Block, Vec<u8>>,
    reads: BTreeMap<ReadId, Sender<bool>>,
    next_read: u64,
    reason: Option<String>,
}

impl EventLoop {
    pub(crate) fn new(
        core: Core,
        images: Vec<ImageState>,
        space_is_low: Box<dyn Fn() -> bool + Send>,
        messages: Sender<Message>,
        listener: Listener,
    ) -> Self {
        Self {
            started: Instant::now(),
            core,
            images,
            space_is_low,
            messages,
            listener,
            inputs: VecDeque::new(),
            timers: BTreeSet::new(),
            fetched: BTreeMap::new(),
            reads: BTreeMap::new(),
            next_read: 0,
            reason: None,
        }
    }

    pub(crate) fn run(&mut self, waiting: &Receiver<Message>) {
        loop {
            let now = self.started.elapsed();
            let next_timer = self.timers.first().copied();
            let sleep = next_timer.map_or(LONGEST_SLEEP, |time| time.saturating_sub(now));
            if sleep.is_zero() {
                self.timers.pop_first();
                self.inputs.push_back(Input::Woke);
            } else if let Ok(message) = waiting.recv_timeout(sleep) {
                let input = self.input_of(message);
                self.inputs.extend(input);
            }
            while let Some(input) = self.inputs.pop_front() {
                let step = self.core.handle(self.started.elapsed(), input);
                self.follow(step);
            }
            if self.core.has_stopped() {
                return;
            }
        }
    }

    fn input_of(&mut self, message: Message) -> Option<Input> {
        match message {
            Message::Read {
                image,
                offset,
                length,
                reply,
            } => {
                let read = ReadId(self.next_read);
                self.next_read += 1;
                self.reads.insert(read, reply);
                Some(Input::ReadArrived {
                    image,
                    read,
                    offset,
                    length,
                })
            }
            Message::StartBackground => Some(Input::StartBackground),
            Message::Pause(image) => Some(Input::Pause(image)),
            Message::Resume(image) => Some(Input::Resume(image)),
            Message::Answer { block, line, bytes } => {
                let image = &self.images[block.image.0];
                if line != image.line_number {
                    return None;
                }
                let length = image.length_of(block.number);
                match bytes {
                    Ok(bytes) if bytes.len() as u64 == length => {
                        self.fetched.insert(block, bytes);
                        Some(Input::BlockFetched(block))
                    }
                    result => {
                        self.reason = Some(match result {
                            Ok(bytes) => format!("{} bytes instead of {length}", bytes.len()),
                            Err(error) => error.to_string(),
                        });
                        Some(Input::BlockRejected(block))
                    }
                }
            }
            Message::LineAlive { image, line } => {
                let is_current = line == self.images[image.0].line_number;
                is_current.then_some(Input::LineAlive(image))
            }
            Message::LineLost { image, line } => {
                let state = &mut self.images[image.0];
                if line != state.line_number {
                    return None;
                }
                let was_ready = state.line.is_some();
                state.close_line();
                was_ready.then_some(Input::LineLost(image))
            }
            Message::Connected {
                image,
                line,
                result,
            } => {
                let state = &mut self.images[image.0];
                match result {
                    Ok(connected) if line == state.line_number => {
                        match state.original.change(connected.state()) {
                            Some(change) => self.changed(image, change),
                            None => {
                                state.line = Some(connected);
                                Some(Input::LineReady(image))
                            }
                        }
                    }
                    result => {
                        self.reason = result.err().map(|error| error.to_string());
                        state.close_line();
                        Some(Input::ConnectFailed(image))
                    }
                }
            }
            Message::Written(block) => Some(Input::BlockWritten(block)),
            Message::Synced(image) => Some(Input::DataSynced(image)),
            Message::AddedToMap(image) => Some(Input::AddedToMap(image)),
            Message::Changed { image, change } => self.changed(image, change),
            Message::DiskFailed { image, error } => {
                self.fail(image, format!("cannot save data: {error}"));
                Some(Input::DiskFailed(image))
            }
            Message::Stop => Some(Input::Stop),
        }
    }

    fn changed(&mut self, image: ImageId, change: String) -> Option<Input> {
        self.fail(image, change);
        Some(Input::ImageFailed(image))
    }

    fn fail(&mut self, image: ImageId, failure: String) {
        let state = &mut self.images[image.0];
        state.close_line();
        let _ = state.failure.set(failure.clone());
        self.reason = Some(failure);
    }

    fn follow(&mut self, step: Step) {
        for action in step.actions {
            match action {
                Action::Fetch(block) => self.request(block, 1),
                Action::FetchInBackground { first, count } => self.request(first, count),
                Action::Write(block) => {
                    let bytes = self.fetched.remove(&block).unwrap_or_default();
                    let _ = self.images[block.image.0]
                        .writer
                        .send((block.number, bytes));
                }
                Action::Answer(read) => self.reply(read, true),
                Action::Fail(read) => self.reply(read, false),
                Action::SyncData(image) => {
                    let _ = self.images[image.0].saver.send(SaveTask::Sync);
                }
                Action::AddToMap { image, blocks } => {
                    let numbers = blocks.iter().map(|block| block.number).collect();
                    let _ = self.images[image.0].saver.send(SaveTask::AddToMap(numbers));
                }
                Action::CheckSpace => {
                    let is_low = (self.space_is_low)();
                    self.inputs.push_back(Input::SpaceChecked { is_low });
                }
                Action::WakeAt(time) => {
                    self.timers.insert(time);
                }
                Action::Connect(image) => self.connect(image),
                Action::Disconnect(image) => {
                    self.images[image.0].close_line();
                    self.inputs.push_back(Input::LineLost(image));
                }
            }
        }
        for event in step.events {
            (self.listener)(event, self.reason.as_deref());
        }
        self.reason = None;
    }

    fn request(&mut self, first: Block, count: u64) {
        if let Some(line) = &mut self.images[first.image.0].line {
            for number in first.number..first.number + count {
                line.request(number);
            }
        }
    }

    fn reply(&mut self, read: ReadId, is_here: bool) {
        if let Some(reply) = self.reads.remove(&read) {
            let _ = reply.send(is_here);
        }
    }

    fn connect(&mut self, image: ImageId) {
        let state = &self.images[image.0];
        let (source, messages) = (state.original.source.clone(), self.messages.clone());
        let line = state.line_number;
        let answers = Answers {
            image,
            line,
            messages: messages.clone(),
        };
        thread::spawn(move || {
            let result = source.connect(answers);
            let _ = messages.send(Message::Connected {
                image,
                line,
                result,
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::mpsc::channel;

    use samtis_core::EventKind;

    use super::*;
    use crate::local_file::LocalFile;
    use crate::source::Source;

    #[test]
    fn disconnect_closes_the_line_and_is_reported_once() {
        let (messages, _waiting) = channel();
        let source = Arc::new(LocalFile::new(Path::new("/proc/self/exe")).unwrap());
        let image = ImageId(0);
        let answers = Answers {
            image,
            line: 0,
            messages: messages.clone(),
        };
        let line = source.connect(answers).unwrap();
        let state = ImageState {
            original: Arc::new(Original::new(source, BLOCK_SIZE.into(), false)),
            size: BLOCK_SIZE,
            line: Some(line),
            line_number: 0,
            writer: channel().0,
            saver: channel().0,
            failure: Arc::default(),
        };
        let core = Core::resume(&[BLOCK_SIZE], []);
        let mut event_loop = EventLoop::new(
            core,
            vec![state],
            Box::new(|| false),
            messages,
            Box::new(|_, _| {}),
        );

        let block = Block { image, number: 0 };
        event_loop.follow(Step {
            actions: vec![
                Action::Disconnect(image),
                Action::Fetch(block),
                Action::Answer(ReadId(5)),
            ],
            events: vec![Event {
                at: Duration::ZERO,
                kind: EventKind::Stopping,
            }],
        });

        assert!(event_loop.images[0].line.is_none());
        assert_eq!(event_loop.inputs, [Input::LineLost(image)]);
        let alive = [0, 1].map(|line| event_loop.input_of(Message::LineAlive { image, line }));
        assert_eq!(alive, [None, Some(Input::LineAlive(image))]);
        for line in [0, 1] {
            let late = event_loop.input_of(Message::LineLost { image, line });
            assert_eq!(late, None);
        }
    }
}
