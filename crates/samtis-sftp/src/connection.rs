use std::collections::BTreeMap;
use std::fmt::Display;
use std::io::{self, BufReader, ErrorKind, Read, Write};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use samtis_core::BLOCK_SIZE;
use samtis_engine::{Answers, Line};

use crate::protocol::{self, Answer, Request, damaged};
use crate::watched::{OnAlive, Watched};

const READ_BUFFER_SIZE: usize = 256 * 1024;

#[derive(Clone)]
struct RemoteFile {
    handle: Vec<u8>,
    size: u64,
}

impl RemoteFile {
    fn length_of(&self, number: u32) -> u64 {
        BLOCK_SIZE.min(self.size - u64::from(number) * BLOCK_SIZE)
    }

    fn read_rest(&self, number: u32, here: u64) -> Vec<u8> {
        Request::new(protocol::READ)
            .number(number)
            .text(&self.handle)
            .long_number(u64::from(number) * BLOCK_SIZE + here)
            .number((self.length_of(number) - here) as u32)
            .into_bytes()
    }
}

#[derive(Clone, Default)]
struct Requested(Arc<Mutex<BTreeMap<u32, Vec<u8>>>>);

impl Requested {
    fn blocks(&self) -> MutexGuard<'_, BTreeMap<u32, Vec<u8>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[derive(Clone, Default)]
struct Step(Arc<Mutex<&'static str>>);

impl Step {
    fn start(&self, name: &'static str) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = name;
    }

    fn failed(&self, kind: ErrorKind, problem: impl Display) -> io::Error {
        let name = *self.0.lock().unwrap_or_else(PoisonError::into_inner);
        io::Error::new(kind, format!("{problem} while {name}"))
    }
}

pub(crate) struct Connection {
    file: RemoteFile,
    requested: Requested,
    requests: Sender<Vec<u8>>,
    start: Sender<Answers>,
    _process: Box<dyn Send>,
}

impl Connection {
    pub(crate) fn open(
        input: Box<dyn Read + Send>,
        mut output: Box<dyn Write + Send>,
        process: Box<dyn Send>,
        path: &str,
        time_limit: Duration,
    ) -> io::Result<Self> {
        let (requests, waiting) = channel::<Vec<u8>>();
        thread::spawn(move || {
            let mut requests = waiting.iter();
            let _ = requests.try_for_each(|request| output.write_all(&request));
        });
        let requested = Requested::default();
        let on_alive = OnAlive::default();
        let input = Watched::new(input, on_alive.clone());
        let step = Step::default();
        let mut receiver = Receiver {
            input: BufReader::with_capacity(READ_BUFFER_SIZE, input),
            requests: requests.clone(),
            requested: requested.clone(),
            step: step.clone(),
        };
        let (opened, result) = channel();
        let (start, started) = channel::<Answers>();
        let path = path.to_string();
        thread::spawn(move || {
            let file = receiver.open_file(&path);
            let remote_file = file.as_ref().ok().cloned();
            let _ = opened.send(file);
            if let (Some(file), Ok(answers)) = (remote_file, started.recv()) {
                let alive = answers.clone();
                let _ = on_alive.set(Box::new(move || alive.line_alive()));
                let _ = receiver.deliver(&file, &answers);
                answers.line_lost();
            }
        });
        let silent = |_| step.failed(ErrorKind::TimedOut, "the server does not answer");
        let file = result.recv_timeout(time_limit).map_err(silent)??;
        Ok(Self {
            file,
            requested,
            requests,
            start,
            _process: process,
        })
    }

    pub(crate) fn size(&self) -> u64 {
        self.file.size
    }

    pub(crate) fn start(&self, answers: Answers) {
        let _ = self.start.send(answers);
    }
}

impl Line for Connection {
    fn request(&mut self, block: u64) {
        let number = block as u32;
        self.requested.blocks().insert(number, Vec::new());
        let _ = self.requests.send(self.file.read_rest(number, 0));
    }
}

struct Receiver {
    input: BufReader<Watched>,
    requests: Sender<Vec<u8>>,
    requested: Requested,
    step: Step,
}

impl Receiver {
    fn ask(&mut self, step: &'static str, request: Request, kind: u8) -> io::Result<Answer> {
        self.step.start(step);
        self.answer_to(request, kind)
            .map_err(|error| match error.kind() {
                ErrorKind::UnexpectedEof => {
                    self.step.failed(ErrorKind::ConnectionAborted, "ssh ended")
                }
                kind => self.step.failed(kind, error),
            })
    }

    fn answer_to(&mut self, request: Request, kind: u8) -> io::Result<Answer> {
        let _ = self.requests.send(request.into_bytes());
        let mut answer = Answer::read(&mut self.input)?;
        answer.number()?;
        match answer.kind {
            found if found == kind => Ok(answer),
            protocol::STATUS => Err(answer.error()),
            _ => Err(damaged()),
        }
    }

    fn open_file(&mut self, path: &str) -> io::Result<RemoteFile> {
        let hello = Request::new(protocol::INIT).number(protocol::PROTOCOL_VERSION);
        self.ask("connecting", hello, protocol::VERSION)?;
        let open = Request::new(protocol::OPEN)
            .number(0)
            .text(path.as_bytes())
            .number(protocol::OPEN_FOR_READING)
            .number(0);
        let handle = self
            .ask("opening the file", open, protocol::HANDLE)?
            .text()?
            .to_vec();
        let state = Request::new(protocol::FILE_STATE).number(0).text(&handle);
        let size = self
            .ask("reading the size", state, protocol::ATTRIBUTES)?
            .file_size()?;
        if size.div_ceil(BLOCK_SIZE) > u64::from(u32::MAX) {
            return Err(io::Error::new(
                ErrorKind::FileTooLarge,
                "the file is too large",
            ));
        }
        Ok(RemoteFile { handle, size })
    }

    fn deliver(&mut self, file: &RemoteFile, answers: &Answers) -> io::Result<()> {
        loop {
            let mut answer = Answer::read(&mut self.input)?;
            let number = answer.number()?;
            let requested = self.requested.blocks().remove(&number);
            let mut bytes = requested.ok_or_else(damaged)?;
            let result = match answer.kind {
                protocol::DATA => {
                    let more = answer.text()?;
                    bytes.extend(more);
                    let here = bytes.len() as u64;
                    if !more.is_empty() && here < file.length_of(number) {
                        self.requested.blocks().insert(number, bytes);
                        let _ = self.requests.send(file.read_rest(number, here));
                        continue;
                    }
                    Ok(bytes)
                }
                protocol::STATUS => Err(answer.error()),
                _ => return Err(damaged()),
            };
            answers.answer(u64::from(number), result);
        }
    }
}
