use std::ffi::OsStr;
use std::fs;
use std::io::{self, ErrorKind, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex, Weak};
use std::thread;
use std::time::{Duration, Instant, UNIX_EPOCH};

use samtis_core::{BLOCK_SIZE, Block, Event, EventKind, ImageId};
use samtis_engine::{
    Answers, Engine, FileState, Line, Listener, NamedSource, OnLineLoss, Settings, Source,
};

use crate::address::{Address, ServerAddress, has_password};
use crate::connection::Connection;
use crate::messages::forward;
use crate::protocol::{self, Answer, Request};
use crate::server::Server;
use crate::sftp::{Servers, Sftp};
use crate::suspicion::Suspicion;

const IMAGE: ImageId = ImageId(0);
const OTHER_IMAGE: ImageId = ImageId(1);
const MOMENT: Duration = Duration::from_millis(100);
const SETTINGS: Settings = Settings {
    on_line_loss: OnLineLoss::Fail,
    keep_free: 0,
    speed_limit: None,
    accept_changed_files: false,
    pause_between_checks: Duration::from_secs(60),
};
const PATIENCE: Duration = Duration::from_secs(10);
const REGULAR_FILE: u32 = 0o100_644;
const MODIFIED: u32 = 1_798_700_000;
const FOLDER: u32 = 0o040_755;

struct TestFolder(PathBuf);

impl TestFolder {
    fn new(name: &str) -> Self {
        let name = format!("samtis-sftp-{name}-{}", std::process::id());
        let path = std::env::temp_dir().join(name);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn engine(&self, source: impl Source) -> Engine {
        self.start(vec![source], Box::new(|_, _| {}))
    }

    fn start(&self, sources: Vec<impl Source>, listener: Listener) -> Engine {
        let named = |(number, source)| NamedSource {
            name: format!("disk_{number}.img"),
            source: Box::new(source) as Box<dyn Source>,
        };
        let sources = sources.into_iter().enumerate().map(named).collect();
        Engine::start(&self.0.join("images"), sources, SETTINGS, listener).unwrap()
    }
}

impl Drop for TestFolder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn content(length: u64) -> Vec<u8> {
    (0..length).map(|position| (position % 251) as u8).collect()
}

fn file(address: &str) -> Option<Sftp> {
    Servers::new(None).file(address)
}

fn server_of(source: &mut Sftp) -> &mut Server {
    Arc::get_mut(&mut source.server).unwrap()
}

fn list_processes(server: &mut Server, list: &Path) {
    let note = format!("echo $$ >> '{}'; exec \"$0\" \"$@\"", list.display());
    let shell = ["sh".to_string(), "-c".to_string(), note];
    server.program.splice(0..0, shell);
}

fn kill_last_of(list: &Path) {
    let processes = fs::read_to_string(list).unwrap();
    let last = processes.lines().last().unwrap();
    let killed = Command::new("kill").args(["-KILL", last]).status();
    assert!(killed.unwrap().success());
}

fn parsed(address: &str) -> Option<(Option<String>, String, Option<u16>, String)> {
    let Address { server, path } = Address::parse(address)?;
    let ServerAddress { user, host, port } = server;
    Some((user, host, port, path))
}

#[test]
fn addresses_are_understood() {
    for (address, user, host, port, path) in [
        ("sftp://server/disk.img", None, "server", None, "/disk.img"),
        (
            "sftp://me@server:2222/data/disk%20C.img",
            Some("me"),
            "server",
            Some(2222),
            "/data/disk C.img",
        ),
        ("sftp://a%40b@server/x", Some("a@b"), "server", None, "/x"),
        ("sftp://[::1]/x", None, "::1", None, "/x"),
        ("sftp://[::1]:22/x", None, "::1", Some(22), "/x"),
    ] {
        let expected = (
            user.map(str::to_string),
            host.to_string(),
            port,
            path.to_string(),
        );
        assert_eq!(parsed(address), Some(expected), "{address}");
    }
}

#[test]
fn wrong_addresses_are_refused() {
    for address in [
        "https://server/disk.img",
        "sftp://server",
        "sftp:///disk.img",
        "sftp://-oProxyCommand=evil/disk.img",
        "sftp://-l@server/disk.img",
        "sftp://@server/disk.img",
        "sftp://me:secret@server/disk.img",
        "sftp://me%3Asecret@server/disk.img",
        "sftp://server:port/disk.img",
        "sftp://[::1/disk.img",
        "sftp://[::1]22/disk.img",
        "sftp://server/disk%2",
        "sftp://server/disk%zz",
        "sftp://server/disk%+1",
        "sftp://server/disk%00",
        "sftp://server/disk%ff",
        "sftp://server/",
        "sftp://server/data/",
        "sftp://server/data/..",
    ] {
        assert!(file(address).is_none(), "{address}");
    }
}

#[test]
fn password_in_an_address_is_noticed() {
    for (address, expected) in [
        ("sftp://me:secret@server/disk.img", true),
        ("sftp://me%3Asecret@server/disk.img", true),
        ("sftp://me%3asecret@server/disk.img", true),
        ("sftp://me:sec/ret@server/disk.img", true),
        ("sftp://me%3Asec/ret@server/disk.img", true),
        ("sftp://me:%zz@server/disk.img", true),
        ("sftp://me@server:22/disk.img", false),
        ("sftp://server:22/a@b/disk.img", false),
        ("sftp://server:port/disk.img", false),
        ("sftp://server", false),
        ("sftp://server/a:b@c/disk.img", false),
        ("file:///a:b@c/disk.img", false),
    ] {
        assert_eq!(has_password(address), expected, "{address}");
    }
}

#[test]
fn ssh_gets_only_what_the_address_says() {
    for (address, expected) in [
        ("sftp://server/x", vec!["-s", "--", "server", "sftp"]),
        (
            "sftp://me@server:2222/x",
            vec!["-l", "me", "-p", "2222", "-s", "--", "server", "sftp"],
        ),
    ] {
        let command = file(address).unwrap().server.command();

        let arguments: Vec<&str> = command
            .get_args()
            .filter_map(|text| text.to_str())
            .collect();
        let options = arguments.iter().filter(|text| **text == "-o").count();
        assert!(arguments.contains(&"BatchMode=yes"));
        assert_eq!(arguments[2 * options..], expected);
        let settings: Vec<_> = command.get_envs().collect();
        let never_ask = [("SSH_ASKPASS", "false"), ("SSH_ASKPASS_REQUIRE", "force")];
        let never_ask = never_ask.map(|(name, value)| (OsStr::new(name), Some(OsStr::new(value))));
        assert_eq!(settings, never_ask);
    }
}

fn version() -> Vec<u8> {
    Request::new(protocol::VERSION).number(3).into_bytes()
}

fn handle() -> Vec<u8> {
    let handle = Request::new(protocol::HANDLE).number(0);
    handle.text(b"file").into_bytes()
}

fn state(size: u64, mode: u32) -> Vec<u8> {
    let state = Request::new(protocol::ATTRIBUTES)
        .number(0)
        .number(1 | 2 | 4 | 8);
    let state = state.long_number(size).number(1000).number(1000);
    state.number(mode).number(1).number(MODIFIED).into_bytes()
}

fn status(number: u32, code: u32) -> Vec<u8> {
    let status = Request::new(protocol::STATUS).number(number).number(code);
    status.text(b"it broke").text(b"en").into_bytes()
}

fn opened(answers: &[Vec<u8>]) -> io::Result<u64> {
    let (client, mut server) = UnixStream::pair()?;
    let answers = answers.to_vec();
    let serving = thread::spawn(move || {
        for mut answer in answers {
            let mut request = Answer::read(&mut server).unwrap();
            if request.kind != protocol::INIT {
                let number = request.number().unwrap();
                answer[5..9].copy_from_slice(&number.to_be_bytes());
            }
            server.write_all(&answer).unwrap();
        }
        server.shutdown(Shutdown::Write).unwrap();
        while Answer::read(&mut server).is_ok() {}
    });
    let (input, output) = (Box::new(client.try_clone()?), Box::new(client.try_clone()?));
    let connection = Connection::open(input, output, Box::new(()), PATIENCE);
    let size =
        connection.and_then(|connection| Ok(connection.open_file("/disk.img")?.state().size));
    client.shutdown(Shutdown::Both)?;
    serving.join().unwrap();
    size
}

fn opening_error(answers: &[Vec<u8>]) -> io::Error {
    opened(answers).unwrap_err()
}

#[test]
fn text_of_the_server_cannot_control_the_terminal() {
    let text = format!("\x1b[2J\u{9b}2J{}", "x".repeat(1000));
    let answer = Request::new(protocol::STATUS).number(0).number(4);
    let answer = answer.text(text.as_bytes()).into_bytes();

    let error = opening_error(&[version(), answer]).to_string();

    let expected = format!(
        "the server answered:  [2J 2J{} (4) while opening the file",
        "x".repeat(193)
    );
    assert_eq!(error, expected);
}

#[test]
fn messages_of_ssh_get_the_image_name() {
    let input = "Welcome\r\n\x1b[31mred\n".to_string() + &"x".repeat(1500);
    let mut output = Vec::new();

    forward("disk.img", input.as_bytes(), &mut output);

    let (long, rest) = ("x".repeat(1000), "x".repeat(500));
    let expected =
        format!("disk.img: Welcome\ndisk.img:  [31mred\ndisk.img: {long}\ndisk.img: {rest}\n");
    assert_eq!(String::from_utf8(output).unwrap(), expected);
}

#[test]
fn every_problem_while_opening_is_explained() {
    let damaged = "the server sent a damaged message";
    let damaged_hello = "the server sent a damaged message while connecting";
    let no_handle = Request::new(protocol::HANDLE).number(0);
    let no_size = Request::new(protocol::ATTRIBUTES).number(0).number(0);
    let half_a_state = Request::new(protocol::ATTRIBUTES).number(0).number(1);
    let only_size = Request::new(protocol::ATTRIBUTES).number(0).number(1);
    let only_size = only_size.long_number(u64::MAX);
    let while_opening = |problem: &str| format!("{problem} while opening the file");
    let missing = while_opening(&io::Error::from(ErrorKind::NotFound).to_string());
    let denied = while_opening(&io::Error::from(ErrorKind::PermissionDenied).to_string());
    for (answers, expected) in [
        (vec![], "ssh ended while connecting"),
        (vec![version()], &while_opening("ssh ended")),
        (
            vec![version(), handle()],
            "ssh ended while reading the size",
        ),
        (vec![b"Welcome to the server".to_vec()], damaged_hello),
        (vec![vec![0; 8]], damaged_hello),
        (vec![status(0, 2)], damaged_hello),
        (vec![version(), version()], &while_opening(damaged)),
        (vec![version(), no_handle.into_bytes()], damaged),
        (vec![version(), status(0, 2)], &missing),
        (vec![version(), status(0, 3)], &denied),
        (
            vec![version(), status(0, 4)],
            &while_opening("the server answered: it broke (4)"),
        ),
        (
            vec![version(), handle(), no_size.into_bytes()],
            "the server does not tell the size",
        ),
        (
            vec![version(), handle(), half_a_state.into_bytes()],
            damaged,
        ),
        (vec![version(), handle(), state(4096, FOLDER)], "not a file"),
        (
            vec![version(), handle(), only_size.into_bytes()],
            "the file is too large",
        ),
    ] {
        assert_eq!(opening_error(&answers).to_string(), expected);
    }
}

#[test]
fn largest_file_is_accepted() {
    let largest = u64::from(u32::MAX) * BLOCK_SIZE;

    let size = opened(&[version(), handle(), state(largest, REGULAR_FILE)]);

    assert_eq!(size.unwrap(), largest);
}

struct Ends(Arc<AtomicU32>);

impl Drop for Ends {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn silent_server_is_given_up_and_its_process_ends() {
    let (input, _server) = UnixStream::pair().unwrap();
    let ended = Arc::new(AtomicU32::new(0));
    let process = Box::new(Ends(ended.clone()));

    let limit = Duration::from_millis(50);
    let (input, output) = (Box::new(input), Box::new(io::sink()));
    let opened = Connection::open(input, output, process, limit);

    let error = opened.err().unwrap();
    let expected = "the server does not answer while connecting";
    assert_eq!(error.to_string(), expected);
    assert_eq!(ended.load(Ordering::SeqCst), 1);
}

#[test]
fn server_that_is_silent_after_the_greeting_is_given_up_and_its_process_ends() {
    let (client, mut server) = UnixStream::pair().unwrap();
    let ended = Arc::new(AtomicU32::new(0));
    let process = Box::new(Ends(ended.clone()));
    server.write_all(&version()).unwrap();

    let limit = Duration::from_millis(50);
    let (input, output) = (Box::new(client), Box::new(io::sink()));
    let connection = Connection::open(input, output, process, limit).unwrap();
    let error = connection.open_file("/disk.img").err().unwrap();

    let expected = "the server does not answer while opening the file";
    assert_eq!(error.to_string(), expected);
    assert_eq!(ended.load(Ordering::SeqCst), 1);
    assert!(connection.has_ended());
}

#[derive(Clone, Copy, PartialEq)]
enum Fault {
    None,
    ShortAnswers,
    EmptyAnswer,
    BadAnswer,
    AnswerNobodyAskedFor,
    WrongKind,
    End,
    EndBeforeTheStart,
    EndLater,
    Silence,
    SilenceForTheBadFile,
    SkipsTheBadFile,
    Slow,
}

#[derive(Clone)]
struct FakeServer {
    content: Vec<u8>,
    fault: Fault,
    faults_left: Arc<AtomicU32>,
    connections: Arc<AtomicU32>,
    connection: Arc<Mutex<Weak<Connection>>>,
    reads: Arc<AtomicU32>,
    name: &'static str,
    suspicion: Suspicion,
}

impl FakeServer {
    fn new(fault: Fault, faults: u32) -> Self {
        Self {
            content: content(3 * BLOCK_SIZE + 100),
            fault,
            faults_left: Arc::new(AtomicU32::new(faults)),
            connections: Arc::default(),
            connection: Arc::default(),
            reads: Arc::default(),
            name: "file",
            suspicion: Suspicion::default(),
        }
    }

    fn take_fault(&self) -> bool {
        let take_one = |left: u32| left.checked_sub(1);
        let order = Ordering::SeqCst;
        self.faults_left.try_update(order, order, take_one).is_ok()
    }

    fn data(&self, number: u32, start: usize, length: usize) -> Vec<u8> {
        let data = Request::new(protocol::DATA).number(number);
        data.text(&self.content[start..start + length]).into_bytes()
    }

    fn open(&self) -> io::Result<Arc<Connection>> {
        self.connections.fetch_add(1, Ordering::SeqCst);
        let (client, stream) = UnixStream::pair()?;
        let server = self.clone();
        thread::spawn(move || server.serve(stream));
        let (input, output) = (Box::new(client.try_clone()?), Box::new(client.try_clone()?));
        Connection::open(input, output, Box::new(Closes(client)), PATIENCE)
    }

    fn serve(&self, mut stream: UnixStream) -> io::Result<()> {
        loop {
            let mut request = Answer::read(&mut stream)?;
            let number = request.number()?;
            let answer = match request.kind {
                protocol::INIT => version(),
                protocol::OPEN => {
                    let handle = Request::new(protocol::HANDLE).number(number);
                    handle.text(&request.text()?[1..]).into_bytes()
                }
                protocol::FILE_STATE => {
                    let mut state = state(self.content.len() as u64, REGULAR_FILE);
                    state[5..9].copy_from_slice(&number.to_be_bytes());
                    if self.fault == Fault::EndBeforeTheStart && self.take_fault() {
                        return stream.write_all(&state);
                    }
                    state
                }
                protocol::CLOSE => status(number, 0),
                _ => {
                    self.reads.fetch_add(1, Ordering::SeqCst);
                    let is_bad = request.text()? == b"bad";
                    let start = request.long_number()? as usize;
                    let length = request.number()? as usize;
                    match self.fault {
                        Fault::SkipsTheBadFile if is_bad => continue,
                        Fault::SilenceForTheBadFile if is_bad => loop {
                            Answer::read(&mut stream)?;
                        },
                        _ if !self.take_fault() => self.data(number, start, length),
                        Fault::None
                        | Fault::EndBeforeTheStart
                        | Fault::SilenceForTheBadFile
                        | Fault::SkipsTheBadFile => self.data(number, start, length),
                        Fault::ShortAnswers => self.data(number, start, length.min(30_000)),
                        Fault::EmptyAnswer => self.data(number, start, 0),
                        Fault::BadAnswer => status(number, 4),
                        Fault::AnswerNobodyAskedFor => self.data(number + 1_000, start, length),
                        Fault::WrongKind => {
                            let handle = Request::new(protocol::HANDLE).number(number);
                            handle.text(b"file").into_bytes()
                        }
                        Fault::End => return Ok(()),
                        Fault::EndLater => {
                            thread::sleep(3 * MOMENT);
                            return Ok(());
                        }
                        Fault::Silence => loop {
                            Answer::read(&mut stream)?;
                        },
                        Fault::Slow => {
                            let answer = self.data(number, start, length);
                            for bytes in answer.chunks(answer.len() / 9) {
                                stream.write_all(bytes)?;
                                thread::sleep(Duration::from_secs(2));
                            }
                            continue;
                        }
                    }
                }
            };
            stream.write_all(&answer)?;
        }
    }
}

struct Closes(UnixStream);

impl Drop for Closes {
    fn drop(&mut self) {
        let _ = self.0.shutdown(Shutdown::Both);
    }
}

impl Source for FakeServer {
    fn address(&self) -> String {
        "fake".to_string()
    }

    fn state(&self) -> io::Result<FileState> {
        Ok((self.content.len() as u64).into())
    }

    fn connect(&self, answers: Answers) -> io::Result<Box<dyn Line>> {
        let mut shared = self.connection.lock().unwrap();
        let connection = match shared.upgrade() {
            _ if self.suspicion.needs_own_connection() => self.open()?,
            Some(connection) if !connection.has_ended() => connection,
            _ => {
                let connection = self.open()?;
                *shared = Arc::downgrade(&connection);
                connection
            }
        };
        drop(shared);
        let file = connection.open_file(&format!("/{}", self.name))?;
        assert_eq!(file.state().size, self.state()?.size);
        if self.fault == Fault::EndBeforeTheStart {
            thread::sleep(MOMENT);
        }
        file.start(answers, self.suspicion.clone());
        Ok(Box::new(file))
    }
}

#[test]
fn image_is_right_after_every_kind_of_fault() {
    for (name, fault, faults, connections) in [
        ("none", Fault::None, 0, 1),
        ("short", Fault::ShortAnswers, u32::MAX, 1),
        ("empty", Fault::EmptyAnswer, 1, 1),
        ("bad", Fault::BadAnswer, 1, 1),
        ("unknown", Fault::AnswerNobodyAskedFor, 1, 2),
        ("kind", Fault::WrongKind, 1, 2),
        ("end", Fault::End, 1, 2),
        ("early", Fault::EndBeforeTheStart, 1, 2),
    ] {
        let folder = TestFolder::new(name);
        let server = FakeServer::new(fault, faults);
        let engine = folder.engine(server.clone());

        let bytes = engine.read(IMAGE, 0, u64::MAX).unwrap();

        assert!(bytes == server.content, "{name}");
        let connected = server.connections.load(Ordering::SeqCst);
        assert_eq!(connected, connections, "{name}");
    }
}

#[test]
fn block_that_arrives_very_slowly_does_not_cost_the_line() {
    let folder = TestFolder::new("slow");
    let server = FakeServer::new(Fault::Slow, 1);
    let engine = folder.engine(server.clone());

    let bytes = engine.read(IMAGE, 0, 100).unwrap();

    assert!(bytes == server.content[..100]);
    assert_eq!(server.connections.load(Ordering::SeqCst), 1);
    assert_eq!(server.reads.load(Ordering::SeqCst), 1);
}

#[test]
fn every_block_is_asked_for_once() {
    let folder = TestFolder::new("once");
    let server = FakeServer::new(Fault::None, 0);
    let engine = folder.engine(server.clone());

    engine.read(IMAGE, 0, u64::MAX).unwrap();

    assert_eq!(server.reads.load(Ordering::SeqCst), 4);
}

fn read_both(engine: &Engine, server: &FakeServer) {
    let is_right = |image| engine.read(image, 0, u64::MAX).unwrap() == server.content;
    thread::scope(|scope| {
        let first = scope.spawn(|| is_right(IMAGE));
        thread::sleep(MOMENT);
        assert!(is_right(OTHER_IMAGE));
        assert!(first.join().unwrap());
    });
}

#[test]
fn files_share_a_connection_and_one_that_is_closed_does_not_disturb() {
    let folder = TestFolder::new("shared");
    let server = FakeServer::new(Fault::None, 0);
    let engine = folder.start(vec![server.clone(), server.clone()], Box::new(|_, _| {}));
    read_both(&engine, &server);
    engine.stop();
    drop(engine);
    let engine = folder.start(vec![server.clone(), server.clone()], Box::new(|_, _| {}));
    read_both(&engine, &server);

    assert_eq!(server.connections.load(Ordering::SeqCst), 2);
}

#[test]
fn only_the_first_block_in_the_queue_is_suspected_of_ending_the_connection() {
    let folder = TestFolder::new("suspect");
    let mut server = FakeServer::new(Fault::EndLater, 1);
    server.content.truncate(BLOCK_SIZE as usize + 100);
    let (events, received) = channel();
    let listener = move |event: Event, _: Option<&str>| {
        let _ = events.send(event.kind);
    };
    let sources = vec![server.clone(), server.clone()];
    let engine = folder.start(sources, Box::new(listener));

    engine.start_background();
    let is_saved = |event: &EventKind| matches!(event, EventKind::SaveFinished { .. });
    let next_event = || received.recv_timeout(PATIENCE).unwrap();
    let mut events = Vec::new();
    while events.iter().filter(|event| is_saved(event)).count() < 2 {
        events.push(next_event());
    }
    read_both(&engine, &server);

    let suspected = events.iter().filter_map(|event| match event {
        EventKind::BlockSuspected { block, .. } => Some(*block),
        _ => None,
    });
    let first = Block {
        image: IMAGE,
        number: 0,
    };
    assert_eq!(suspected.collect::<Vec<_>>(), [first]);
    let is_lost = |event: &&EventKind| matches!(event, EventKind::LineLost { blocks: 2, .. });
    assert_eq!(events.iter().filter(is_lost).count(), 2);
    assert_eq!(server.connections.load(Ordering::SeqCst), 2);
}

#[test]
fn silent_connection_is_replaced_for_all_files() {
    let folder = TestFolder::new("silent");
    let server = FakeServer::new(Fault::Silence, 1);
    let with_an_idle_one = vec![server.clone(), server.clone(), server.clone()];
    let engine = folder.start(with_an_idle_one, Box::new(|_, _| {}));

    let started = Instant::now();
    read_both(&engine, &server);
    let waited = started.elapsed();

    assert_eq!(server.connections.load(Ordering::SeqCst), 2);
    assert!(waited < Duration::from_secs(22), "{waited:?}");
}

#[test]
fn file_that_hangs_on_every_connection_does_not_stop_the_others() {
    let folder = TestFolder::new("hangs");
    let server = FakeServer::new(Fault::SilenceForTheBadFile, 0);
    let bad = FakeServer {
        name: "bad",
        suspicion: Suspicion::default(),
        ..server.clone()
    };
    let engine = folder.start(vec![bad, server.clone()], Box::new(|_, _| {}));

    let started = Instant::now();
    thread::scope(|scope| {
        let hanging = scope.spawn(|| engine.read(IMAGE, 0, 1));
        thread::sleep(MOMENT);
        let bytes = engine.read(OTHER_IMAGE, 0, u64::MAX);
        let waited = started.elapsed();
        assert!(bytes.unwrap() == server.content);
        assert!(waited < Duration::from_secs(45), "{waited:?}");
        engine.stop();
        assert!(hanging.join().unwrap().is_err());
    });
}

#[test]
fn hanging_block_is_noticed_while_other_files_get_data() {
    let folder = TestFolder::new("skips");
    let mut server = FakeServer::new(Fault::SkipsTheBadFile, 0);
    server.content = content(40 * BLOCK_SIZE);
    let bad = FakeServer {
        name: "bad",
        ..server.clone()
    };
    let (events, received) = channel();
    let listener = move |event: Event, _: Option<&str>| {
        let _ = events.send(event.kind);
    };
    let engine = folder.start(vec![bad, server], Box::new(listener));

    thread::scope(|scope| {
        let hanging = scope.spawn(|| engine.read(IMAGE, 0, 1));
        let is_noticed = (0..40).any(|block| {
            engine.read(OTHER_IMAGE, block * BLOCK_SIZE, 1).unwrap();
            thread::sleep(6 * MOMENT);
            let is_lost = |event| matches!(event, EventKind::LineLost { image: IMAGE, .. });
            received.try_iter().any(is_lost)
        });
        engine.stop();
        assert!(is_noticed);
        assert!(hanging.join().unwrap().is_err());
    });
}

fn server_program() -> &'static str {
    let programs = ["/usr/sbin/sshd", "/usr/bin/sshd"];
    let program = programs.into_iter().find(|path| Path::new(path).exists());
    program.expect("sshd is installed")
}

struct SshServer {
    folder: TestFolder,
    port: u16,
    process: Child,
}

impl SshServer {
    fn start(name: &str) -> Self {
        let folder = TestFolder::new(name);
        let path = folder.0.display();
        for key in ["host", "user"] {
            let mut command = Command::new("ssh-keygen");
            command.args(["-q", "-t", "ed25519", "-N", "", "-f"]);
            let made = command.arg(folder.0.join(key)).status().unwrap();
            assert!(made.success());
        }
        let (process, port) = (0..10)
            .find_map(|_| Self::listen(&folder))
            .expect("sshd finds a free port");
        let key = fs::read_to_string(folder.0.join("host.pub")).unwrap();
        let known = format!("[127.0.0.1]:{port} {key}");
        fs::write(folder.0.join("known"), known).unwrap();
        let client = format!(
            "IdentityFile {path}/user\nIdentitiesOnly yes\nIdentityAgent none\n\
             UserKnownHostsFile {path}/known\n"
        );
        fs::write(folder.0.join("client"), client).unwrap();
        Self {
            folder,
            port,
            process,
        }
    }

    fn listen(folder: &TestFolder) -> Option<(Child, u16)> {
        let path = folder.0.display();
        let free = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = free.local_addr().unwrap().port();
        drop(free);
        let server = format!(
            "ListenAddress 127.0.0.1\nPort {port}\nHostKey {path}/host\n\
             AuthorizedKeysFile {path}/user.pub\nPidFile none\nStrictModes no\n\
             UsePAM no\nSubsystem sftp internal-sftp\n"
        );
        fs::write(folder.0.join("server"), server).unwrap();
        let mut process = Command::new(server_program())
            .args(["-D", "-e", "-f"])
            .arg(folder.0.join("server"))
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let started = Instant::now();
        let mut is_ready = false;
        while !is_ready && process.try_wait().unwrap().is_none() {
            assert!(started.elapsed() < PATIENCE, "sshd does not start");
            thread::sleep(Duration::from_millis(20));
            is_ready = TcpStream::connect(("127.0.0.1", port)).is_ok();
        }
        is_ready.then_some((process, port))
    }

    fn address(&self, file: &str) -> String {
        let user = Command::new("id").arg("-un").output().unwrap().stdout;
        let user = String::from_utf8(user).unwrap();
        let (user, port, path) = (user.trim(), self.port, self.folder.0.display());
        format!("sftp://{user}@127.0.0.1:{port}{path}/{file}")
    }

    fn servers(&self) -> Servers {
        Servers::new(Some(self.folder.0.join("client")))
    }

    fn source(&self, file: &str) -> Sftp {
        let address = self.address(file);
        let source = self.servers().file(&address).unwrap();
        assert_eq!(source.address(), address);
        source
    }
}

impl Drop for SshServer {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

#[test]
fn image_is_read_from_a_real_ssh_server() {
    let server = SshServer::start("real");
    let expected = content(40 * BLOCK_SIZE + 7);
    fs::write(server.folder.0.join("disk C.img"), &expected).unwrap();
    let source = server.source("disk%20C.img");
    assert_eq!(source.file_name(), "disk C.img");

    let first = server.folder.engine(source);
    let bytes = first.read(IMAGE, 0, u64::MAX).unwrap();
    first.stop();
    drop(first);
    let again = server.folder.engine(server.source("disk%20C.img"));
    let saved = again.images().next().unwrap().blocks_at_start;

    assert!(bytes == expected);
    assert_eq!(saved, 41);
}

#[test]
fn settings_for_interactive_use_do_not_matter() {
    let server = SshServer::start("settings");
    let expected = content(100);
    fs::write(server.folder.0.join("disk.img"), &expected).unwrap();
    let shared = server.folder.0.join("shared");
    let config = server.folder.0.join("client");
    let settings = format!(
        "ControlMaster auto\nControlPath {}\nForwardAgent yes\nForwardX11 yes\n\
         PermitLocalCommand yes\nLocalCommand echo hello\nRemoteCommand tmux attach\n\
         RequestTTY force\n",
        shared.display()
    );
    let all = fs::read_to_string(&config).unwrap() + &settings;
    fs::write(&config, all).unwrap();
    let source = server.source("disk.img");
    let mut shows_settings = server.source("disk.img");
    server_of(&mut shows_settings)
        .program
        .push("-G".to_string());

    let used = shows_settings.server.command().output().unwrap();
    let engine = server.folder.engine(source);
    let bytes = engine.read(IMAGE, 0, 100).unwrap();

    assert!(bytes == expected);
    assert!(!shared.exists());
    let used = String::from_utf8(used.stdout).unwrap();
    for setting in ["forwardagent no", "forwardx11 no"] {
        assert!(used.lines().any(|line| line == setting), "{used}");
    }
}

#[test]
fn one_ssh_process_is_enough_and_ends_with_the_engine() {
    let server = SshServer::start("process");
    fs::write(server.folder.0.join("disk.img"), content(100)).unwrap();
    let list = server.folder.0.join("processes");
    let mut source = server.source("disk.img");
    list_processes(server_of(&mut source), &list);

    let engine = server.folder.engine(source);
    engine.read(IMAGE, 0, 100).unwrap();
    let processes = fs::read_to_string(list).unwrap();
    let process = Path::new("/proc").join(processes.trim());
    let was_running = process.exists();
    drop(engine);

    assert_eq!(processes.lines().count(), 1);
    assert!(was_running);
    assert!(!process.exists());
}

#[test]
fn thirty_files_need_one_ssh_process_also_after_it_was_killed() {
    let server = SshServer::start("many");
    let names: Vec<String> = (0..30).map(|number| format!("disk_{number}.img")).collect();
    let content_of = |number: usize| vec![number as u8 + 1; 100_000 + number];
    for (number, name) in names.iter().enumerate() {
        fs::write(server.folder.0.join(name), content_of(number)).unwrap();
    }
    let list = server.folder.0.join("processes");
    let processes = || fs::read_to_string(&list).unwrap();
    let start = || {
        let mut servers = server.servers();
        drop(servers.file(&server.address("disk_0.img")));
        list_processes(Arc::get_mut(&mut servers.known[0]).unwrap(), &list);
        let sources = names.iter().map(|name| servers.file(&server.address(name)));
        let sources = sources.map(Option::unwrap).collect();
        server.folder.start(sources, Box::new(|_, _| {}))
    };
    let are_right = |engine: &Engine, start: u64| {
        (0..names.len()).all(|number| {
            let bytes = engine.read(ImageId(number), start, u64::MAX).unwrap();
            bytes == content_of(number)[start as usize..]
        })
    };

    let engine = start();
    assert!(are_right(&engine, BLOCK_SIZE));
    drop(engine);
    assert_eq!(processes().lines().count(), 1);

    let engine = start();
    kill_last_of(&list);
    assert!(are_right(&engine, 0));
    assert_eq!(processes().lines().count(), 3);
}

#[test]
fn suspected_file_gets_its_own_connection() {
    let server = SshServer::start("own");
    let list = server.folder.0.join("processes");
    let bytes = content(2 * BLOCK_SIZE);
    let mut servers = server.servers();
    drop(servers.file(&server.address("C.img")));
    list_processes(Arc::get_mut(&mut servers.known[0]).unwrap(), &list);
    let sources = ["C.img", "D.img"].map(|name| {
        fs::write(server.folder.0.join(name), &bytes).unwrap();
        servers.file(&server.address(name)).unwrap()
    });
    for _ in 0..2 {
        sources[0].suspicion.add(1);
    }
    let engine = server
        .folder
        .start(sources.into_iter().collect(), Box::new(|_, _| {}));
    let are_right = |start: u64| {
        [IMAGE, OTHER_IMAGE].map(|image| {
            let read = engine.read(image, start, BLOCK_SIZE).unwrap();
            read == bytes[start as usize..][..BLOCK_SIZE as usize]
        })
    };

    assert_eq!(are_right(0), [true, true]);
    kill_last_of(&list);
    assert_eq!(are_right(BLOCK_SIZE), [true, true]);

    let processes = fs::read_to_string(&list).unwrap();
    assert_eq!(processes.lines().count(), 3);
}

#[test]
fn files_that_waited_for_a_failed_attempt_do_not_try_again() {
    let folder = TestFolder::new("attempts");
    let list = folder.0.join("attempts");
    let mut source = file("sftp://server/disk.img").unwrap();
    let note = format!("echo try >> '{}'; echo no; exit 1", list.display());
    server_of(&mut source).program = ["sh", "-c", &note].map(str::to_string).to_vec();
    let attempts = || fs::read_to_string(&list).unwrap().lines().count();

    let first = source.server.connection().err().unwrap();
    let waited = source.server.connection_after(0).err().unwrap();
    let after_waiting = attempts();
    let later = source.server.connection().err().unwrap();

    assert_eq!(waited.to_string(), first.to_string());
    assert_eq!(waited.kind(), first.kind());
    assert_eq!(later.to_string(), first.to_string());
    assert_eq!((after_waiting, attempts()), (1, 2));
}

#[test]
fn only_files_of_the_same_user_host_and_port_share_a_server() {
    let mut servers = Servers::new(None);
    let mut server_of = |address| servers.file(address).unwrap().server;

    let first = server_of("sftp://me@server/a");

    assert!(Arc::ptr_eq(&first, &server_of("sftp://me@server/b")));
    for (other, name) in [
        ("sftp://server/a", "server"),
        ("sftp://me@other/a", "me@other"),
        ("sftp://me@server:22/a", "me@server:22"),
        ("sftp://me@[::1]:22/a", "me@[::1]:22"),
        ("sftp://me@[::1]/a", "me@::1"),
    ] {
        let source = servers.file(other).unwrap();
        assert!(!Arc::ptr_eq(&first, &source.server), "{other}");
        assert_eq!(source.line_name(), name);
    }
}

#[test]
fn file_that_is_gone_at_a_reconnect_is_named() {
    let server = SshServer::start("gone");
    let path = server.folder.0.join("disk.img");
    fs::write(&path, content(100)).unwrap();
    let list = server.folder.0.join("processes");
    let mut source = server.source("disk.img");
    list_processes(server_of(&mut source), &list);
    let (reasons, received) = channel();
    let listener = move |event: Event, reason: Option<&str>| {
        if let EventKind::ConnectFailed { .. } = event.kind {
            let _ = reasons.send(reason.unwrap_or_default().to_string());
        }
    };
    let _engine = server.folder.start(vec![source], Box::new(listener));
    fs::remove_file(&path).unwrap();
    kill_last_of(&list);

    let reason = received.recv_timeout(PATIENCE).unwrap();

    let start = "disk.img: ";
    assert!(reason.starts_with(start), "{reason}");
    assert!(reason.ends_with("while opening the file"), "{reason}");
}

#[test]
fn proxy_of_ssh_ends_with_it() {
    let server = SshServer::start("proxy");
    let path = server.folder.0.display();
    fs::write(server.folder.0.join("disk.img"), content(100)).unwrap();
    let (list, config) = (
        server.folder.0.join("proxy"),
        server.folder.0.join("client"),
    );
    let program = server_program();
    let proxy = format!("echo $$ > {path}/proxy\n{program} -i -f {path}/server\nsleep 60\n");
    fs::write(server.folder.0.join("script"), proxy).unwrap();
    let all = fs::read_to_string(&config).unwrap() + &format!("ProxyCommand sh {path}/script\n");
    fs::write(&config, all).unwrap();

    let source = server.source("disk.img");
    let size = source.state().unwrap().size;
    let process = fs::read_to_string(list).unwrap();
    let process = Path::new("/proc").join(process.trim());
    let was_running = process.exists();
    drop(source);

    assert_eq!(size, 100);
    assert!(was_running);
    let stopped = Instant::now();
    while process.exists() {
        assert!(stopped.elapsed() < PATIENCE, "the proxy is still running");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn state_has_the_size_and_the_time_of_the_last_change() {
    let server = SshServer::start("state");
    let path = server.folder.0.join("disk.img");
    fs::write(&path, content(100)).unwrap();
    let modified = Duration::from_secs(MODIFIED.into());
    let file = fs::File::options().write(true).open(path).unwrap();
    file.set_modified(UNIX_EPOCH + modified).unwrap();

    let state = server.source("disk.img").state().unwrap();

    let expected = FileState {
        size: 100,
        modified: Some(MODIFIED.into()),
    };
    assert_eq!(state, expected);
}

#[test]
fn changed_file_is_not_used_after_a_reconnect() {
    let server = SshServer::start("changed");
    let list = server.folder.0.join("processes");
    let path = server.folder.0.join("disk.img");
    fs::write(&path, content(3 * BLOCK_SIZE)).unwrap();
    let mut source = server.source("disk.img");
    list_processes(server_of(&mut source), &list);
    let engine = server.folder.engine(source);
    let first = engine.read(IMAGE, 0, 100).unwrap();

    fs::write(&path, content(100)).unwrap();
    kill_last_of(&list);
    let missing = engine.read(IMAGE, 2 * BLOCK_SIZE, 100).unwrap_err();
    let saved = engine.read(IMAGE, 0, 100).unwrap();

    let expected = "the original was changed: now 100 bytes";
    assert!(missing.to_string().starts_with(expected), "{missing}");
    assert!(first == saved);
}

#[test]
fn later_look_at_the_state_does_not_keep_the_file_open() {
    let server = SshServer::start("look");
    fs::write(server.folder.0.join("disk.img"), content(5)).unwrap();
    let source = server.source("disk.img");
    let is_kept = || source.opened.lock().unwrap().is_some();

    source.state().unwrap();
    let at_the_start = is_kept();
    source.opened.lock().unwrap().take();
    source.was_connected.store(true, Ordering::SeqCst);
    source.state().unwrap();

    assert!(at_the_start && !is_kept());
}

#[test]
fn missing_file_and_missing_program_are_explained() {
    let server = SshServer::start("missing");
    let mut source = server.source("nothing.img");

    let missing_file = source.state().unwrap_err();
    server_of(&mut source).program = vec!["/nowhere/ssh".to_string()];
    let missing_program = source.state().unwrap_err();

    assert_eq!(missing_file.kind(), ErrorKind::NotFound);
    assert!(missing_program.to_string().starts_with("/nowhere/ssh: "));
}
