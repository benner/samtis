use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ops::ControlFlow;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use samtis_core::{Action, BLOCK_SIZE, Block, Core, Event, ImageId, Input, ReadId, Step};

use crate::message::Message;
use crate::source::{Answers, Line, Source};

const LONGEST_SLEEP: Duration = Duration::from_secs(3600);

pub(crate) enum SaveTask {
    Sync,
    AddToMap(Vec<u64>),
}

pub(crate) struct ImageState {
    pub(crate) source: Arc<dyn Source>,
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
    messages: Sender<Message>,
    listener: Box<dyn FnMut(Event) + Send>,
    inputs: VecDeque<Input>,
    timers: BTreeSet<Duration>,
    fetched: BTreeMap<Block, Vec<u8>>,
    reads: BTreeMap<ReadId, Sender<bool>>,
    next_read: u64,
}

impl EventLoop {
    pub(crate) fn new(
        core: Core,
        images: Vec<ImageState>,
        messages: Sender<Message>,
        listener: Box<dyn FnMut(Event) + Send>,
    ) -> Self {
        Self {
            started: Instant::now(),
            core,
            images,
            messages,
            listener,
            inputs: VecDeque::new(),
            timers: BTreeSet::new(),
            fetched: BTreeMap::new(),
            reads: BTreeMap::new(),
            next_read: 0,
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
                match self.input_of(message) {
                    ControlFlow::Continue(input) => self.inputs.extend(input),
                    ControlFlow::Break(()) => return,
                }
            }
            while let Some(input) = self.inputs.pop_front() {
                let step = self.core.handle(self.started.elapsed(), input);
                self.follow(step);
            }
        }
    }

    fn input_of(&mut self, message: Message) -> ControlFlow<(), Option<Input>> {
        let input = match message {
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
            Message::Answer { block, line, bytes } => {
                let image = &self.images[block.image.0];
                if line != image.line_number {
                    return ControlFlow::Continue(None);
                }
                let length = image.length_of(block.number);
                match bytes {
                    Ok(bytes) if bytes.len() as u64 == length => {
                        self.fetched.insert(block, bytes);
                        Some(Input::BlockFetched(block))
                    }
                    _ => Some(Input::BlockRejected(block)),
                }
            }
            Message::LineLost { image, line } => {
                let state = &mut self.images[image.0];
                if line != state.line_number {
                    return ControlFlow::Continue(None);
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
                        state.line = Some(connected);
                        Some(Input::LineReady(image))
                    }
                    _ => {
                        state.close_line();
                        Some(Input::ConnectFailed(image))
                    }
                }
            }
            Message::Written(block) => Some(Input::BlockWritten(block)),
            Message::Synced(image) => Some(Input::DataSynced(image)),
            Message::AddedToMap(image) => Some(Input::AddedToMap(image)),
            Message::DiskFailed { image, error } => {
                let state = &mut self.images[image.0];
                state.close_line();
                let _ = state.failure.set(error.to_string());
                Some(Input::DiskFailed(image))
            }
            Message::Stop => return ControlFlow::Break(()),
        };
        ControlFlow::Continue(input)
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
            (self.listener)(event);
        }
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
        let (source, messages) = (state.source.clone(), self.messages.clone());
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

    use super::*;
    use crate::local_file::LocalFile;

    #[test]
    fn disconnect_closes_the_line_and_is_reported_once() {
        let (messages, _waiting) = channel();
        let source = Arc::new(LocalFile::new(Path::new("/dev/null")).unwrap());
        let image = ImageId(0);
        let answers = Answers {
            image,
            line: 0,
            messages: messages.clone(),
        };
        let line = source.connect(answers).unwrap();
        let state = ImageState {
            source,
            size: BLOCK_SIZE,
            line: Some(line),
            line_number: 0,
            writer: channel().0,
            saver: channel().0,
            failure: Arc::default(),
        };
        let core = Core::resume(&[BLOCK_SIZE], []);
        let mut event_loop = EventLoop::new(core, vec![state], messages, Box::new(drop));

        let block = Block { image, number: 0 };
        event_loop.follow(Step {
            actions: vec![
                Action::Disconnect(image),
                Action::Fetch(block),
                Action::Answer(ReadId(5)),
            ],
            events: vec![],
        });

        assert!(event_loop.images[0].line.is_none());
        assert_eq!(event_loop.inputs, [Input::LineLost(image)]);
        for line in [0, 1] {
            let late = event_loop.input_of(Message::LineLost { image, line });
            assert!(matches!(late, ControlFlow::Continue(None)));
        }
    }
}
