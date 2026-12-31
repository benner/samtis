use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, BufReader, ErrorKind, Read, Write};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use samtis_core::BLOCK_SIZE;
use samtis_engine::{Answers, FileState, Line};

use crate::protocol::{self, Answer, Request, damaged};
use crate::suspicion::Suspicion;
use crate::watched::Watched;

const READ_BUFFER_SIZE: usize = 256 * 1024;
const LONGEST_SILENCE: Duration = Duration::from_secs(10);

struct RemoteFile {
    handle: Vec<u8>,
    state: FileState,
}

impl RemoteFile {
    fn length_of(&self, block: u64) -> u64 {
        let start = block * BLOCK_SIZE;
        BLOCK_SIZE.min(self.state.size.saturating_sub(start))
    }

    fn read_rest(&self, number: u32, block: u64, here: u64) -> Vec<u8> {
        Request::new(protocol::READ)
            .number(number)
            .text(&self.handle)
            .long_number(block * BLOCK_SIZE + here)
            .number((self.length_of(block) - here) as u32)
            .into_bytes()
    }
}

enum Waiting {
    Block {
        file: u32,
        block: u64,
        bytes: Vec<u8>,
    },
    Question(Sender<io::Result<Answer>>),
    Nobody,
}

struct StartedFile {
    remote: Arc<RemoteFile>,
    answers: Answers,
    suspicion: Suspicion,
}

struct State {
    has_ended: bool,
    heard: Instant,
    next_number: u32,
    newest_answered: u32,
    waiting: BTreeMap<u32, Waiting>,
    files: BTreeMap<u32, StartedFile>,
}

impl State {
    fn new_number(&mut self) -> u32 {
        self.next_number += 1;
        self.next_number
    }

    fn add(&mut self, waiting: Waiting) -> u32 {
        let number = self.new_number();
        self.waiting.insert(number, waiting);
        number
    }

    fn overtaken_files(&self) -> BTreeSet<u32> {
        let overtaken = self.waiting.range(..self.newest_answered);
        let files = overtaken.filter_map(|(_, waiting)| match waiting {
            Waiting::Block { file, .. } => Some(*file),
            _ => None,
        });
        files.collect()
    }

    fn suspect(&self) -> Option<(u32, u64)> {
        match self.waiting.values().next()? {
            Waiting::Block { file, block, .. } => Some((*file, *block)),
            _ => None,
        }
    }
}

#[derive(Clone)]
struct SharedState(Arc<Mutex<State>>);

impl SharedState {
    fn get(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn heard(&self) {
        let mut state = self.get();
        state.heard = Instant::now();
        let overtaken = state.overtaken_files();
        for (number, file) in &state.files {
            if !overtaken.contains(number) {
                file.answers.line_alive();
            }
        }
    }

    fn end(&self, error: &io::Error) {
        let mut state = self.get();
        state.has_ended = true;
        let suspect = state.suspect();
        let waiting = std::mem::take(&mut state.waiting);
        for (number, file) in std::mem::take(&mut state.files) {
            match suspect {
                Some((suspect, block)) if suspect == number => file.suspicion.add(block),
                _ => file.answers.line_alive(),
            }
            file.answers.line_lost();
        }
        let questions = waiting.into_values().filter_map(|waiting| match waiting {
            Waiting::Question(reply) => Some(reply),
            _ => None,
        });
        for reply in questions {
            let _ = reply.send(Err(io::Error::new(error.kind(), error.to_string())));
        }
    }
}

pub(crate) struct Connection {
    state: SharedState,
    requests: Sender<Vec<u8>>,
    process: Mutex<Option<Box<dyn Send>>>,
    time_limit: Duration,
}

impl Connection {
    pub(crate) fn open(
        input: Box<dyn Read + Send>,
        mut output: Box<dyn Write + Send>,
        process: Box<dyn Send>,
        time_limit: Duration,
    ) -> io::Result<Arc<Self>> {
        let (requests, waiting) = channel::<Vec<u8>>();
        thread::spawn(move || {
            let mut requests = waiting.iter();
            let _ = requests.try_for_each(|request| output.write_all(&request));
        });
        let state = SharedState(Arc::new(Mutex::new(State {
            has_ended: false,
            heard: Instant::now(),
            next_number: 0,
            newest_answered: 0,
            waiting: BTreeMap::new(),
            files: BTreeMap::new(),
        })));
        let hello = Request::new(protocol::INIT).number(protocol::PROTOCOL_VERSION);
        let _ = requests.send(hello.into_bytes());
        let alive = state.clone();
        let input = Watched::new(input, Box::new(move || alive.heard()));
        let mut receiver = Receiver {
            input: BufReader::with_capacity(READ_BUFFER_SIZE, input),
            requests: requests.clone(),
            state: state.clone(),
        };
        let (greeted, greeting) = channel();
        thread::spawn(move || {
            let hello = receiver.greet();
            let is_greeted = hello.is_ok();
            let _ = greeted.send(hello);
            if is_greeted {
                let ended = receiver.deliver();
                receiver.state.end(&ended);
            }
        });
        let connection = Self {
            state,
            requests,
            process: Mutex::new(Some(process)),
            time_limit,
        };
        let step = "connecting";
        let greeting = greeting.recv_timeout(time_limit);
        greeting
            .map_err(|_| silent(step))?
            .map_err(|error| failed(&error, step))?;
        Ok(Arc::new(connection))
    }

    pub(crate) fn has_ended(&self) -> bool {
        let is_closed = self.process().is_none();
        is_closed || self.state.get().has_ended
    }

    fn process(&self) -> MutexGuard<'_, Option<Box<dyn Send>>> {
        self.process.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn open_file(self: &Arc<Self>, path: &str) -> io::Result<OpenedFile> {
        let mut handle = self.ask("opening the file", protocol::HANDLE, |number| {
            Request::new(protocol::OPEN)
                .number(number)
                .text(path.as_bytes())
                .number(protocol::OPEN_FOR_READING)
                .number(0)
        })?;
        let handle = handle.text()?.to_vec();
        let mut file = OpenedFile {
            remote: Arc::new(RemoteFile {
                handle,
                state: 0.into(),
            }),
            number: self.state.get().new_number(),
            connection: self.clone(),
        };
        let handle = &file.remote.handle;
        let mut state = self.ask("reading the size", protocol::ATTRIBUTES, |number| {
            let request = Request::new(protocol::FILE_STATE).number(number);
            request.text(handle)
        })?;
        let state = state.file_state()?;
        if state.size.div_ceil(BLOCK_SIZE) > u64::from(u32::MAX) {
            let error = "the file is too large";
            return Err(io::Error::new(ErrorKind::FileTooLarge, error));
        }
        file.remote = Arc::new(RemoteFile {
            handle: handle.clone(),
            state,
        });
        Ok(file)
    }

    fn ask(
        &self,
        step: &str,
        kind: u8,
        request: impl FnOnce(u32) -> Request,
    ) -> io::Result<Answer> {
        let (reply, answer) = channel();
        let mut state = self.state.get();
        if state.has_ended {
            return Err(failed(&ErrorKind::UnexpectedEof.into(), step));
        }
        let asked = Instant::now();
        let number = state.add(Waiting::Question(reply));
        let _ = self.requests.send(request(number).into_bytes());
        drop(state);
        let answer = answer.recv_timeout(self.time_limit);
        let is_late = matches!(answer, Err(RecvTimeoutError::Timeout));
        if is_late && self.state.get().heard < asked {
            self.close();
        }
        let answer = answer.map_err(|_| silent(step))?;
        let is_right = |mut answer: Answer| match answer.kind {
            found if found == kind => Ok(answer),
            protocol::STATUS => Err(answer.error()),
            _ => Err(damaged()),
        };
        answer
            .and_then(is_right)
            .map_err(|error| failed(&error, step))
    }

    fn close(&self) {
        let process = self.process().take();
        drop(process);
    }
}

fn silent(step: &str) -> io::Error {
    let error = io::Error::new(ErrorKind::TimedOut, "the server does not answer");
    failed(&error, step)
}

fn failed(error: &io::Error, step: &str) -> io::Error {
    match error.kind() {
        ErrorKind::UnexpectedEof => {
            let problem = format!("ssh ended while {step}");
            io::Error::new(ErrorKind::ConnectionAborted, problem)
        }
        kind => io::Error::new(kind, format!("{error} while {step}")),
    }
}

pub(crate) struct OpenedFile {
    remote: Arc<RemoteFile>,
    number: u32,
    connection: Arc<Connection>,
}

impl OpenedFile {
    pub(crate) fn start(&self, answers: Answers, suspicion: Suspicion) {
        let mut state = self.connection.state.get();
        if state.has_ended {
            answers.line_lost();
            return;
        }
        let remote = self.remote.clone();
        state.files.insert(
            self.number,
            StartedFile {
                remote,
                answers,
                suspicion,
            },
        );
    }
}

impl Line for OpenedFile {
    fn state(&self) -> FileState {
        self.remote.state
    }

    fn request(&mut self, block: u64) {
        let mut state = self.connection.state.get();
        let (file, bytes) = (self.number, Vec::new());
        let number = state.add(Waiting::Block { file, block, bytes });
        let request = self.remote.read_rest(number, block, 0);
        let _ = self.connection.requests.send(request);
    }
}

impl Drop for OpenedFile {
    fn drop(&mut self) {
        let mut state = self.connection.state.get();
        let is_own = |waiting: &Waiting| matches!(waiting, Waiting::Block { file, .. } if *file == self.number);
        let is_silent = state.heard.elapsed() >= LONGEST_SILENCE;
        if is_silent && state.waiting.values().any(is_own) {
            drop(state);
            self.connection.close();
            return;
        }
        state.files.remove(&self.number);
        for waiting in state.waiting.values_mut().filter(|waiting| is_own(waiting)) {
            *waiting = Waiting::Nobody;
        }
        if !state.has_ended {
            let number = state.add(Waiting::Nobody);
            let close = Request::new(protocol::CLOSE).number(number);
            let close = close.text(&self.remote.handle).into_bytes();
            let _ = self.connection.requests.send(close);
        }
    }
}

struct Receiver {
    input: BufReader<Watched>,
    requests: Sender<Vec<u8>>,
    state: SharedState,
}

impl Receiver {
    fn greet(&mut self) -> io::Result<()> {
        let mut hello = Answer::read(&mut self.input)?;
        hello.number()?;
        if hello.kind == protocol::VERSION {
            Ok(())
        } else {
            Err(damaged())
        }
    }

    fn deliver(&mut self) -> io::Error {
        loop {
            let answer = Answer::read(&mut self.input);
            if let Err(error) = answer.and_then(|answer| self.pass_on(answer)) {
                return error;
            }
        }
    }

    fn pass_on(&mut self, mut answer: Answer) -> io::Result<()> {
        let number = answer.number()?;
        let mut state = self.state.get();
        let (file, block, mut bytes) = match state.waiting.remove(&number).ok_or_else(damaged)? {
            Waiting::Block { file, block, bytes } => (file, block, bytes),
            Waiting::Question(reply) => {
                let _ = reply.send(Ok(answer));
                return Ok(());
            }
            Waiting::Nobody => return Ok(()),
        };
        state.newest_answered = state.newest_answered.max(number);
        let StartedFile {
            remote, answers, ..
        } = &state.files[&file];
        let result = match answer.kind {
            protocol::DATA => {
                let more = answer.text()?;
                bytes.extend(more);
                let here = bytes.len() as u64;
                if !more.is_empty() && here < remote.length_of(block) {
                    let remote = remote.clone();
                    let rest = state.add(Waiting::Block { file, block, bytes });
                    let _ = self.requests.send(remote.read_rest(rest, block, here));
                    return Ok(());
                }
                Ok(bytes)
            }
            protocol::STATUS => Err(answer.error()),
            _ => return Err(damaged()),
        };
        answers.answer(block, result);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixStream;

    use super::*;

    fn connected(limit: Duration) -> (Arc<Connection>, UnixStream) {
        let (client, mut server) = UnixStream::pair().unwrap();
        let hello = Request::new(protocol::VERSION).number(3);
        server.write_all(&hello.into_bytes()).unwrap();
        let (input, output) = (client.try_clone().unwrap(), client);
        let process = Box::new(());
        let connection = Connection::open(Box::new(input), Box::new(output), process, limit);
        Answer::read(&mut server).unwrap();
        (connection.unwrap(), server)
    }

    #[test]
    fn late_answer_ends_the_connection_only_when_nothing_else_arrives() {
        for (others_are_served, expected) in [(true, false), (false, true)] {
            let (connection, mut server) = connected(Duration::from_millis(500));
            let asking = connection.clone();
            let opening = thread::spawn(move || asking.open_file("/disk.img").err());
            Answer::read(&mut server).unwrap();
            if others_are_served {
                connection.state.heard();
            }

            let error = opening.join().unwrap().unwrap();

            assert_eq!(error.kind(), ErrorKind::TimedOut);
            assert_eq!(connection.has_ended(), expected);
        }
    }

    #[test]
    fn file_without_requests_is_closed_and_the_quiet_connection_stays() {
        let (connection, mut server) = connected(Duration::from_secs(10));
        connection.state.get().heard = Instant::now() - 2 * LONGEST_SILENCE;
        let handle = b"file".to_vec();

        drop(OpenedFile {
            remote: Arc::new(RemoteFile {
                handle,
                state: 5.into(),
            }),
            number: 7,
            connection: connection.clone(),
        });

        assert!(!connection.has_ended());
        let mut close = Answer::read(&mut server).unwrap();
        assert_eq!(close.kind, protocol::CLOSE);
        close.number().unwrap();
        assert_eq!(close.text().unwrap(), b"file");
    }

    #[test]
    fn file_is_overtaken_while_an_older_block_waits() {
        let (connection, _server) = connected(Duration::from_secs(10));
        let mut state = connection.state.get();
        for file in [5, 6] {
            let (block, bytes) = (0, Vec::new());
            state.add(Waiting::Block { file, block, bytes });
            state.add(Waiting::Nobody);
        }

        let overtaken = [0, 1, 2, 9].map(|newest| {
            state.newest_answered = newest;
            state.overtaken_files().into_iter().collect::<Vec<_>>()
        });

        assert_eq!(overtaken, [vec![], vec![], vec![5], vec![5, 6]]);
    }

    #[test]
    fn only_a_block_can_be_suspected() {
        let (connection, _server) = connected(Duration::from_secs(10));
        let mut state = connection.state.get();
        let nothing = state.suspect();
        let (file, block, bytes) = (5, 7, Vec::new());
        state.add(Waiting::Block { file, block, bytes });
        let first = state.suspect();
        state.waiting.insert(0, Waiting::Nobody);

        assert_eq!(
            [nothing, first, state.suspect()],
            [None, Some((5, 7)), None]
        );
    }
}
