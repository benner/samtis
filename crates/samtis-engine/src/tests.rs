use std::env;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::num::NonZeroU64;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{self, Command};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, UNIX_EPOCH};

use crate::earlier_data::is_from;
use crate::{
    Answers, Engine, Line, LocalFile, NamedSource, OnLineLoss, Settings, Source, StartError,
};
use samtis_core::{BLOCK_SIZE, Event, EventKind, ImageId};
use samtis_store::{FileState, Folder};

const IMAGE: ImageId = ImageId(0);
const SETTINGS: Settings = Settings {
    on_line_loss: OnLineLoss::Fail,
    keep_free: 0,
    speed_limit: None,
    accept_changed_files: false,
    pause_between_checks: Duration::from_secs(60),
};
const PATIENCE: Duration = Duration::from_secs(20);

struct TestFolder(PathBuf);

impl TestFolder {
    fn new(test: &str) -> Self {
        let name = format!("samtis-{}-{test}", process::id());
        let path = env::temp_dir().join(name);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, bytes).unwrap();
        path
    }

    fn images(&self) -> PathBuf {
        self.0.join("images")
    }

    fn start(&self, sources: Vec<NamedSource>) -> (Engine, Receiver<Event>) {
        let (events, received) = channel();
        let listener = move |event, _: Option<&str>| {
            let _ = events.send(event);
        };
        let engine = Engine::start(&self.images(), sources, SETTINGS, Box::new(listener)).unwrap();
        (engine, received)
    }

    fn error(&self, sources: Vec<NamedSource>) -> String {
        let result = Engine::start(&self.images(), sources, SETTINGS, Box::new(|_, _| {}));
        result.err().unwrap().to_string()
    }
}

impl Drop for TestFolder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn random(state: &mut u64) -> u64 {
    *state = state
        .wrapping_mul(6_364_136_223_846_793_005)
        .wrapping_add(1);
    *state >> 33
}

fn content(size: u64, seed: u64) -> Vec<u8> {
    let mut state = seed;
    let mut bytes: Vec<u8> = (0..size / 4 + 1)
        .flat_map(|_| (random(&mut state) as u32).to_le_bytes())
        .collect();
    bytes.truncate(size as usize);
    for block in bytes.chunks_mut(BLOCK_SIZE as usize).skip(3).step_by(5) {
        block.fill(0);
    }
    bytes
}

fn local(name: &str, path: &Path) -> NamedSource {
    NamedSource {
        name: name.to_string(),
        source: Box::new(LocalFile::new(path).unwrap()),
    }
}

fn wait_for(events: &Receiver<Event>, count: usize, wanted: impl Fn(&EventKind) -> u64) {
    let deadline = Instant::now() + PATIENCE;
    let mut missing = count as u64;
    while missing > 0 {
        let left = deadline.saturating_duration_since(Instant::now());
        missing -= wanted(&events.recv_timeout(left).unwrap().kind);
    }
}

fn wait_until_saved(events: &Receiver<Event>, blocks: usize) {
    wait_for(events, blocks, |kind| match kind {
        EventKind::SaveFinished { blocks, .. } => *blocks,
        _ => 0,
    });
}

#[derive(Clone, Copy, Debug)]
enum Behavior {
    Works,
    ArrivesSlowly,
    Silent,
    LosesTheLine,
    WorksOnceAndThenLosesTheLine,
    AnswersTooLittle,
    Fails,
    FailsOnce,
}

struct Shared {
    behavior: Behavior,
    requested: Vec<u64>,
    refused_connects: u32,
    lines_lost_while_connecting: u32,
    lines: Vec<Answers>,
    modified: u64,
}

#[derive(Clone)]
struct TestSource {
    bytes: Arc<Vec<u8>>,
    shared: Arc<Mutex<Shared>>,
}

impl TestSource {
    fn new(blocks: u64, behavior: Behavior) -> Self {
        Self {
            bytes: Arc::new(content(blocks * BLOCK_SIZE, 1)),
            shared: Arc::new(Mutex::new(Shared {
                behavior,
                requested: Vec::new(),
                refused_connects: 0,
                lines_lost_while_connecting: 0,
                lines: Vec::new(),
                modified: 1_000,
            })),
        }
    }

    fn named(&self) -> Vec<NamedSource> {
        vec![NamedSource {
            name: "test.img".to_string(),
            source: Box::new(self.clone()),
        }]
    }

    fn block(&self, number: u64) -> &[u8] {
        let start = (number * BLOCK_SIZE) as usize;
        &self.bytes[start..start + BLOCK_SIZE as usize]
    }

    fn set(&self, behavior: Behavior) {
        self.shared.lock().unwrap().behavior = behavior;
    }

    fn requested(&self) -> Vec<u64> {
        self.shared.lock().unwrap().requested.clone()
    }
}

impl Source for TestSource {
    fn address(&self) -> String {
        "test://source".to_string()
    }

    fn state(&self) -> io::Result<FileState> {
        Ok(FileState {
            size: self.bytes.len() as u64,
            modified: Some(self.shared.lock().unwrap().modified),
        })
    }

    fn connect(&self, answers: Answers) -> io::Result<Box<dyn Line>> {
        let mut shared = self.shared.lock().unwrap();
        let is_first = shared.lines.is_empty();
        shared.lines.push(answers.clone());
        if !is_first && shared.refused_connects > 0 {
            shared.refused_connects -= 1;
            return Err(io::ErrorKind::ConnectionRefused.into());
        }
        if !is_first && shared.lines_lost_while_connecting > 0 {
            shared.lines_lost_while_connecting -= 1;
            answers.line_lost();
        }
        let source = self.clone();
        Ok(Box::new(TestLine { source, answers }))
    }
}

struct TestLine {
    source: TestSource,
    answers: Answers,
}

impl Line for TestLine {
    fn state(&self) -> FileState {
        self.source.state().unwrap()
    }

    fn request(&mut self, block: u64) {
        let mut shared = self.source.shared.lock().unwrap();
        shared.requested.push(block);
        let bytes = self.source.block(block);
        match shared.behavior {
            Behavior::Works => self.answers.answer(block, Ok(bytes.to_vec())),
            Behavior::ArrivesSlowly => {
                self.answers.line_alive();
                self.answers.answer(block, Ok(bytes.to_vec()));
            }
            Behavior::Silent => {}
            Behavior::LosesTheLine => {
                shared.behavior = Behavior::Works;
                self.answers.line_lost();
                self.answers.line_lost();
            }
            Behavior::WorksOnceAndThenLosesTheLine => {
                shared.behavior = Behavior::LosesTheLine;
                self.answers.answer(block, Ok(bytes.to_vec()));
            }
            Behavior::AnswersTooLittle => self.answers.answer(block, Ok(bytes[1..].to_vec())),
            Behavior::Fails => self
                .answers
                .answer(block, Err(io::Error::other("bad sector"))),
            Behavior::FailsOnce => {
                shared.behavior = Behavior::Works;
                let error = io::Error::other("bad sector");
                self.answers.answer(block, Err(error));
            }
        }
    }
}

#[test]
fn random_reads_during_the_download_are_right_and_the_copy_is_equal() {
    let folder = TestFolder::new("random-reads");
    let size = 50 * 1024 * 1024 + 123;
    let original = content(size, 7);
    let path = folder.write("disk.img", &original);
    let (engine, events) = folder.start(vec![local("disk.img", &path)]);
    engine.start_background();

    thread::scope(|scope| {
        for seed in 1..=4 {
            let (engine, original) = (&engine, &original);
            scope.spawn(move || {
                let mut state = seed;
                for _ in 0..250 {
                    let offset = random(&mut state) % (size + 1_000);
                    let length = random(&mut state) % 300_000;
                    let bytes = engine.read(IMAGE, offset, length).unwrap();
                    let start = offset.min(size) as usize;
                    let end = (offset + length).min(size) as usize;
                    assert!(bytes == original[start..end], "{offset} {length}");
                }
            });
        }
    });
    wait_until_saved(&events, size.div_ceil(BLOCK_SIZE) as usize);

    let data = folder.images().join("data");
    let copy = fs::read(data.join("disk.img")).unwrap();
    assert!(!data.join("disk.img.partial").exists());
    assert!(copy == original);
    assert!(fs::read(path).unwrap() == original);
}

#[test]
fn saved_blocks_are_not_requested_again_after_a_restart() {
    let folder = TestFolder::new("restart");
    let source = TestSource::new(20, Behavior::Works);
    let (engine, events) = folder.start(source.named());
    engine.read(IMAGE, 5 * BLOCK_SIZE, 2 * BLOCK_SIZE).unwrap();
    engine.stop();
    wait_until_saved(&events, 2);
    let after_the_stop = events.try_iter().count();
    assert_eq!(after_the_stop, 0);
    assert_eq!(events.try_recv(), Err(TryRecvError::Disconnected));
    drop(engine);

    let (engine, events) = folder.start(source.named());
    let blocks_at_start: Vec<u64> = engine.images().map(|image| image.blocks_at_start).collect();
    assert_eq!(blocks_at_start, [2]);
    engine.start_background();
    wait_until_saved(&events, 18);

    let mut requested = source.requested();
    assert_eq!(
        requested[..4],
        [5, 6, 5, 6],
        "two reads and two comparisons"
    );
    requested.drain(..2);
    requested.sort_unstable();
    assert_eq!(requested, (0..20).collect::<Vec<u64>>());
    let bytes = engine.read(IMAGE, 0, u64::MAX).unwrap();
    assert!(bytes == *source.bytes);
}

#[test]
fn two_images_do_not_mix() {
    let folder = TestFolder::new("two-images");
    let (first, second) = (content(300_000, 1), content(200_000, 2));
    let paths = [folder.write("C", &first), folder.write("D", &second)];
    let sources = vec![local("C.img", &paths[0]), local("D.img", &paths[1])];
    let (engine, _events) = folder.start(sources);

    let images: Vec<_> = engine
        .images()
        .map(|image| (image.name.as_str(), image.size))
        .collect();
    assert_eq!(images, [("C.img", 300_000), ("D.img", 200_000)]);
    assert!(engine.read(ImageId(1), 0, 1_000_000).unwrap() == second);
    assert!(engine.read(ImageId(0), 0, 1_000_000).unwrap() == first);
}

#[test]
fn read_gets_its_data_after_the_line_was_lost() {
    let source = TestSource::new(20, Behavior::LosesTheLine);
    source.shared.lock().unwrap().refused_connects = 1;
    check_second_connect(&source, "lost-line");
}

#[test]
fn line_that_is_lost_while_connecting_counts_as_a_failed_connect() {
    let source = TestSource::new(20, Behavior::LosesTheLine);
    source.shared.lock().unwrap().lines_lost_while_connecting = 1;
    check_second_connect(&source, "lost-while-connecting");
}

fn check_second_connect(source: &TestSource, test: &str) {
    let folder = TestFolder::new(test);
    let (engine, events) = folder.start(source.named());

    let started = Instant::now();
    let bytes = engine.read(IMAGE, 7 * BLOCK_SIZE, BLOCK_SIZE).unwrap();
    let waited = started.elapsed();

    assert!(bytes == source.block(7));
    assert!(waited >= Duration::from_secs(3), "{waited:?}");
    assert!(waited < PATIENCE, "{waited:?}");
    wait_for(&events, 1, |kind| {
        u64::from(matches!(kind, EventKind::ConnectFailed { .. }))
    });
}

#[test]
fn late_messages_of_a_closed_line_are_ignored() {
    let folder = TestFolder::new("late-messages");
    let source = TestSource::new(20, Behavior::LosesTheLine);
    let (engine, _events) = folder.start(source.named());
    engine.read(IMAGE, 0, BLOCK_SIZE).unwrap();
    source.set(Behavior::Silent);

    let bytes = thread::scope(|scope| {
        let waiting = scope.spawn(|| engine.read(IMAGE, 7 * BLOCK_SIZE, BLOCK_SIZE));
        while source.requested().last() != Some(&7) {
            thread::sleep(Duration::from_millis(1));
        }
        let lines = source.shared.lock().unwrap().lines.clone();
        let [old_line, line] = &lines[..] else {
            panic!("{} lines", lines.len());
        };
        let wrong = vec![9; BLOCK_SIZE as usize];
        old_line.answer(7, Ok(wrong));
        old_line.line_lost();
        source.set(Behavior::Works);
        engine.read(IMAGE, 8 * BLOCK_SIZE, BLOCK_SIZE).unwrap();
        assert!(!waiting.is_finished());
        line.answer(7, Ok(source.block(7).to_vec()));
        waiting.join().unwrap()
    });

    assert!(bytes.unwrap() == source.block(7));
}

#[test]
fn bad_answers_are_tried_three_times_and_then_the_read_fails() {
    for behavior in [Behavior::AnswersTooLittle, Behavior::Fails] {
        let folder = TestFolder::new(&format!("bad-answers-{behavior:?}"));
        let source = TestSource::new(20, behavior);
        let (engine, _events) = folder.start(source.named());

        let failed = engine.read(IMAGE, 7 * BLOCK_SIZE, 1);
        source.set(Behavior::Works);
        let works = engine.read(IMAGE, 7 * BLOCK_SIZE, 1);

        let message = failed.unwrap_err().to_string();
        assert_eq!(message, "the source does not deliver this data");
        assert_eq!(source.requested(), [7; 4]);
        assert_eq!(works.unwrap(), source.block(7)[..1]);
    }
}

#[test]
fn missing_block_does_not_hold_up_data_that_is_here() {
    let folder = TestFolder::new("no-waiting");
    let source = TestSource::new(20, Behavior::Works);
    let (engine, _events) = folder.start(source.named());
    engine.read(IMAGE, 0, BLOCK_SIZE).unwrap();
    source.set(Behavior::Silent);

    thread::scope(|scope| {
        let waiting = scope.spawn(|| engine.read(IMAGE, 7 * BLOCK_SIZE, 1));
        while source.requested().last() != Some(&7) {
            thread::sleep(Duration::from_millis(1));
        }
        for _ in 0..100 {
            assert!(engine.read(IMAGE, 0, BLOCK_SIZE).unwrap() == source.block(0));
        }
        assert!(!waiting.is_finished());
        let line = source.shared.lock().unwrap().lines[0].clone();
        line.answer(7, Ok(source.block(7).to_vec()));
        assert_eq!(waiting.join().unwrap().unwrap(), source.block(7)[..1]);
    });
}

#[test]
fn local_file_that_became_shorter_gives_an_error_and_no_zeros() {
    let folder = TestFolder::new("shorter-file");
    let path = folder.write("disk", &content(10 * BLOCK_SIZE, 1));
    let (engine, _events) = folder.start(vec![local("disk.img", &path)]);
    let file = fs::File::options().write(true).open(&path).unwrap();
    file.set_len(5 * BLOCK_SIZE).unwrap();

    assert!(engine.read(IMAGE, 7 * BLOCK_SIZE, 1).is_err());
    assert!(engine.read(IMAGE, 0, 1).is_ok());
}

#[test]
fn events_come_with_the_reason() {
    let folder = TestFolder::new("reasons");
    let source = TestSource::new(20, Behavior::AnswersTooLittle);
    source.shared.lock().unwrap().refused_connects = 1;
    let (reasons, received) = channel();
    let listener = move |event: Event, reason: Option<&str>| {
        if let Some(reason) = reason {
            let _ = reasons.send((event.kind, reason.to_string()));
        }
    };
    let engine = Engine::start(
        &folder.images(),
        source.named(),
        SETTINGS,
        Box::new(listener),
    )
    .unwrap();

    engine.read(IMAGE, 0, 1).unwrap_err();
    source.set(Behavior::Fails);
    engine.read(IMAGE, BLOCK_SIZE, 1).unwrap_err();
    source.set(Behavior::LosesTheLine);
    engine.read(IMAGE, 2 * BLOCK_SIZE, 1).unwrap();
    engine.stop();
    drop(engine);

    let reasons: Vec<_> = received.iter().collect();
    let reason_of = |wanted: &dyn Fn(&EventKind) -> bool| {
        let found = reasons.iter().filter(|(event, _)| wanted(event));
        found.map(|(_, reason)| reason.as_str()).collect::<Vec<_>>()
    };
    let unreadable = |event: &EventKind| matches!(event, EventKind::BlockUnreadable(_));
    let not_connected = |event: &EventKind| matches!(event, EventKind::ConnectFailed { .. });
    let expected = ["65535 bytes instead of 65536", "bad sector"];
    assert_eq!(reason_of(&unreadable), expected);
    assert_eq!(reason_of(&not_connected), ["connection refused"]);
}

#[test]
fn line_of_a_local_file_tells_the_state_at_its_start() {
    let folder = TestFolder::new("other-size");
    let source = LocalFile::new(&folder.write("disk", &[1; 5])).unwrap();
    assert_eq!(source.state().unwrap().size, 5);
    let (messages, _waiting) = channel();
    let answers = Answers {
        image: IMAGE,
        line: 0,
        messages,
    };

    folder.write("disk", &[1; 6]);
    let line = source.connect(answers).unwrap();
    folder.write("disk", &[1; 7]);

    assert_eq!(line.state().size, 6);
}

#[test]
fn dropped_local_line_does_not_read_the_rest() {
    let folder = TestFolder::new("dropped-line");
    let path = folder.write("disk", b"x");
    let source = LocalFile::new(&path).unwrap();
    let (messages, answers) = channel();
    let mut line = source
        .connect(Answers {
            image: IMAGE,
            line: 0,
            messages,
        })
        .unwrap();

    for _ in 0..200_000 {
        line.request(0);
    }
    drop(line);

    assert!(answers.iter().count() < 200_000);
}

fn download_some_blocks(folder: &TestFolder, source: NamedSource) {
    let (engine, events) = folder.start(vec![source]);
    engine.read(IMAGE, 5 * BLOCK_SIZE, 2 * BLOCK_SIZE).unwrap();
    drop(engine);
    wait_until_saved(&events, 2);
    assert_eq!(events.try_recv(), Err(TryRecvError::Disconnected));
}

#[test]
fn two_blocks_are_saved() {
    let folder = TestFolder::new("two-blocks");
    let source = TestSource::new(20, Behavior::Works);
    download_some_blocks(&folder, source.named().remove(0));
}

#[test]
fn finished_image_gets_its_final_name() {
    let folder = TestFolder::new("final-name");
    let source = TestSource::new(20, Behavior::Works);
    let data = folder.images().join("data");
    let (engine, events) = folder.start(source.named());
    engine.read(IMAGE, 0, 19 * BLOCK_SIZE).unwrap();
    wait_until_saved(&events, 19);
    assert!(data.join("test.img.partial").exists());
    assert!(!data.join("test.img").exists());

    engine.read(IMAGE, 19 * BLOCK_SIZE, 1).unwrap();
    wait_until_saved(&events, 1);

    assert!(!data.join("test.img.partial").exists());
    let finished = fs::metadata(data.join("test.img")).unwrap();
    assert!(finished.permissions().readonly());
    let everything = engine.read(IMAGE, 0, 20 * BLOCK_SIZE).unwrap();
    assert!(everything == *source.bytes);
    drop(engine);
    let (engine, _events) = folder.start(source.named());
    let again = engine.read(IMAGE, 0, 20 * BLOCK_SIZE).unwrap();
    assert!(again == *source.bytes);
}

#[test]
fn state_of_a_local_file_has_the_time_of_the_last_change() {
    let folder = TestFolder::new("state");
    fs::create_dir_all(&folder.0).unwrap();
    let path = folder.0.join("disk.img");
    fs::write(&path, [1; 5]).unwrap();
    let file = fs::File::options().write(true).open(&path).unwrap();
    file.set_modified(UNIX_EPOCH + Duration::from_secs(1_234_567))
        .unwrap();

    let state = LocalFile::new(&path).unwrap().state().unwrap();

    let modified = Some(1_234_567);
    assert_eq!(state, FileState { size: 5, modified });
}

struct ChangingFile {
    folder: TestFolder,
    path: PathBuf,
}

impl ChangingFile {
    fn new(test: &str, blocks: u64) -> Self {
        let folder = TestFolder::new(test);
        fs::create_dir_all(&folder.0).unwrap();
        let path = folder.0.join("original");
        fs::write(&path, vec![7; (blocks * BLOCK_SIZE) as usize]).unwrap();
        let file = Self { folder, path };
        file.change(1_000);
        file
    }

    fn change(&self, modified: u64) {
        let file = fs::File::options().write(true).open(&self.path).unwrap();
        file.set_modified(UNIX_EPOCH + Duration::from_secs(modified))
            .unwrap();
    }

    fn start(&self, settings: Settings) -> Result<(Engine, Receiver<Event>), StartError> {
        let source = NamedSource {
            name: "disk.img".to_string(),
            source: Box::new(LocalFile::new(&self.path).unwrap()),
        };
        let (events, received) = channel();
        let listener = move |event: Event, _: Option<&str>| {
            let _ = events.send(event);
        };
        let images = self.folder.images();
        let engine = Engine::start(&images, vec![source], settings, Box::new(listener))?;
        Ok((engine, received))
    }

    fn exists(&self, name: &str) -> bool {
        self.folder.images().join("data").join(name).exists()
    }
}

fn wait_until(events: &Receiver<Event>, is_wanted: impl Fn(EventKind) -> bool) {
    while !is_wanted(events.recv_timeout(PATIENCE).unwrap().kind) {}
}

fn has_failed(event: EventKind) -> bool {
    matches!(event, EventKind::ImageFailed { .. })
}

fn is_saved(event: EventKind) -> bool {
    matches!(event, EventKind::SaveFinished { .. })
}

const CHANGE: &str = "the original was changed: now 196608 bytes from 1970-01-01 00:33:20 UTC, \
                      before 196608 bytes from 1970-01-01 00:16:40 UTC";

#[test]
fn change_during_the_download_stops_the_image_and_saved_data_can_be_read() {
    let file = ChangingFile::new("changed", 3);
    let settings = Settings {
        pause_between_checks: Duration::from_millis(20),
        ..SETTINGS
    };
    let (engine, events) = file.start(settings).unwrap();
    engine.read(IMAGE, 0, 1).unwrap();
    wait_until(&events, is_saved);

    file.change(2_000);
    wait_until(&events, has_failed);

    assert_eq!(engine.read(IMAGE, 5, 2).unwrap(), [7, 7]);
    let missing = engine.read(IMAGE, BLOCK_SIZE, 1).unwrap_err();
    assert_eq!(missing.to_string(), CHANGE);
    assert_eq!(engine.failure(IMAGE), Some(CHANGE));
}

#[test]
fn change_during_a_lost_line_is_noticed_at_the_reconnect() {
    let folder = TestFolder::new("reconnect");
    let source = TestSource::new(3, Behavior::Works);
    let (engine, _events) = folder.start(source.named());
    let first = engine.read(IMAGE, 0, 5).unwrap();

    source.shared.lock().unwrap().modified = 2_000;
    source.set(Behavior::LosesTheLine);
    let missing = engine.read(IMAGE, BLOCK_SIZE, 1).unwrap_err();

    assert_eq!(missing.to_string(), CHANGE);
    assert_eq!(source.requested(), [0, 1]);
    assert!(engine.read(IMAGE, 0, 5).unwrap() == first);
}

#[test]
fn change_before_the_last_block_is_saved_costs_the_final_name() {
    let file = ChangingFile::new("late-change", 3);
    let (engine, events) = file.start(SETTINGS).unwrap();

    file.change(2_000);
    engine.read(IMAGE, 0, u64::MAX).unwrap();
    wait_until(&events, has_failed);
    engine.stop();

    assert_eq!(engine.failure(IMAGE), Some(CHANGE));
    assert!(file.exists("disk.img.partial") && !file.exists("disk.img"));
}

#[test]
fn change_of_a_finished_image_does_not_matter_until_the_next_start() {
    let file = ChangingFile::new("finished", 3);
    let settings = Settings {
        pause_between_checks: Duration::from_millis(20),
        ..SETTINGS
    };
    let (engine, events) = file.start(settings).unwrap();
    engine.read(IMAGE, 0, u64::MAX).unwrap();
    wait_until(&events, is_saved);
    assert!(file.exists("disk.img"));

    file.change(2_000);
    thread::sleep(Duration::from_millis(200));

    assert_eq!(engine.failure(IMAGE), None);
}

#[test]
fn saved_data_of_a_changed_file_is_used_only_when_that_is_accepted() {
    let file = ChangingFile::new("accept", 3);
    let accept = Settings {
        accept_changed_files: true,
        ..SETTINGS
    };
    let (engine, events) = file.start(SETTINGS).unwrap();
    engine.read(IMAGE, 0, 1).unwrap();
    wait_until(&events, is_saved);
    drop(engine);
    file.change(2_000);

    let refused = file.start(SETTINGS).err().unwrap().to_string();
    let (engine, _) = file.start(accept).unwrap();
    let blocks_at_start = engine.images().next().unwrap().blocks_at_start;
    engine.read(IMAGE, 0, u64::MAX).unwrap();
    drop(engine);
    fs::write(&file.path, "new").unwrap();
    let other_size = file.start(accept).err().unwrap().to_string();

    let now = "the original was changed: now 196608 bytes from 1970-01-01 00:33:20 UTC, but ";
    assert!(refused.starts_with(now), "{refused}");
    assert!(refused.contains("was started with 196608 bytes from 1970-01-01 00:16:40 UTC"));
    assert_eq!(blocks_at_start, 1);
    assert!(other_size.starts_with("the original was changed: now 3 bytes"));
}

#[test]
fn only_a_resumed_image_is_downloaded_in_the_background() {
    let folder = TestFolder::new("paused");
    let source = TestSource::new(20, Behavior::Works);
    let (events, received) = channel();
    let listener = move |event: Event, _: Option<&str>| {
        let _ = events.send(event.kind);
    };
    let images = folder.images();
    let engine = Engine::start(&images, source.named(), SETTINGS, Box::new(listener)).unwrap();

    engine.pause(IMAGE);
    engine.start_background();
    let bytes = engine.read(IMAGE, 19 * BLOCK_SIZE, BLOCK_SIZE).unwrap();
    let while_paused = source.requested().len();
    engine.resume(IMAGE);
    let mut saved = 0;
    while saved < 20 {
        let event = received.recv_timeout(PATIENCE).unwrap();
        if let EventKind::SaveFinished { blocks, .. } = event {
            saved += blocks;
        }
    }

    assert!(bytes == source.block(19));
    assert_eq!(while_paused, 1);
}

#[test]
fn background_waits_when_the_disk_is_nearly_full_and_reads_work() {
    let folder = TestFolder::new("low-space");
    let source = TestSource::new(20, Behavior::Works);
    let (events, received) = channel();
    let listener = move |event: Event, _: Option<&str>| {
        let _ = events.send(event.kind);
    };
    let settings = Settings {
        keep_free: u64::MAX,
        ..SETTINGS
    };
    let engine = Engine::start(
        &folder.images(),
        source.named(),
        settings,
        Box::new(listener),
    );
    let engine = engine.unwrap();

    engine.start_background();
    while received.recv_timeout(PATIENCE).unwrap() != EventKind::SpaceIsLow {}
    let bytes = engine.read(IMAGE, 19 * BLOCK_SIZE, BLOCK_SIZE).unwrap();
    engine.stop();

    assert!(bytes == source.block(19));
    assert!(source.requested().len() < 20);
}

#[test]
fn background_keeps_to_the_speed_limit_and_reads_do_not() {
    let folder = TestFolder::new("speed-limit");
    let source = TestSource::new(20, Behavior::Works);
    let settings = Settings {
        speed_limit: NonZeroU64::new(BLOCK_SIZE),
        ..SETTINGS
    };
    let engine = Engine::start(
        &folder.images(),
        source.named(),
        settings,
        Box::new(|_, _| {}),
    );
    let engine = engine.unwrap();

    let started = Instant::now();
    engine.start_background();
    engine.read(IMAGE, 5 * BLOCK_SIZE, 10 * BLOCK_SIZE).unwrap();
    thread::sleep(Duration::from_millis(1100));
    let in_background = source.requested().len() - 10;

    let seconds = started.elapsed().as_secs() as usize;
    assert!(
        (2..=seconds + 1).contains(&in_background),
        "{in_background}"
    );
}

#[test]
fn final_name_that_was_taken_meanwhile_is_not_overwritten() {
    let folder = TestFolder::new("taken-name");
    let source = TestSource::new(3, Behavior::Works);
    let (engine, events) = folder.start(source.named());
    let finished = folder.images().join("data/test.img");
    fs::write(&finished, "mine").unwrap();

    engine.read(IMAGE, 0, 3 * BLOCK_SIZE).unwrap();
    let has_failed = |event: Event| matches!(event.kind, EventKind::DiskFailed { .. });
    while !has_failed(events.recv_timeout(PATIENCE).unwrap()) {}

    let failure = engine.failure(IMAGE).unwrap();
    assert!(failure.ends_with("test.img\" already exists"), "{failure}");
    assert_eq!(fs::read(&finished).unwrap(), b"mine");
}

fn system_calls(folder: &TestFolder, calls: &str, test: &str) -> String {
    let list = folder.0.join("calls");
    let mut command = Command::new("strace");
    command.args(["-f", "-y", "-e", &format!("trace={calls}"), "-o"]);
    command.arg(&list).arg(env::current_exe().unwrap());
    let output = command.args(["--exact", test]).output();
    let output = output.expect("strace is installed");
    assert!(output.status.success(), "{output:?}");
    fs::read_to_string(list).unwrap()
}

#[test]
fn map_is_synced_before_the_final_name() {
    let folder = TestFolder::new("order-of-names");
    let test = "tests::finished_image_gets_its_final_name";
    let list = system_calls(&folder, "/fdatasync|fsync|rename.*", test);

    let position = |text: &str| list.lines().position(|line| line.contains(text)).unwrap();
    let last = |text: &str| {
        list.lines().count()
            - 1
            - list
                .lines()
                .rev()
                .position(|line| line.contains(text))
                .unwrap()
    };
    let renamed = position("test.img.partial\"");
    assert!(last("test.img.map>") < renamed, "{list}");
    assert!(last("/data>") > renamed, "{list}");
}

#[test]
fn data_is_synced_before_the_map_is_written() {
    let folder = TestFolder::new("order");
    let list = system_calls(&folder, "pwrite64,fdatasync", "tests::two_blocks_are_saved");
    let call = |line: &str| {
        let (_, call) = line.split_once(' ')?;
        let (name, rest) = call.trim_start().split_once('(')?;
        let (path, _) = rest.split_once('<')?.1.split_once('>')?;
        let file = path.rsplit('/').next()?;
        (file != "test.img.map.new").then(|| format!("{name} {file}"))
    };
    let calls: Vec<String> = list.lines().filter_map(call).collect();

    let expected = [
        "pwrite64 test.img.partial",
        "pwrite64 test.img.partial",
        "fdatasync test.img.partial",
        "pwrite64 test.img.map",
        "fdatasync test.img.map",
    ];
    assert_eq!(calls, expected);
}

#[test]
fn other_disk_behind_the_same_name_is_refused() {
    let folder = TestFolder::new("other-disk");
    let size = 20 * BLOCK_SIZE;
    let right = folder.write("right", &content(size, 1));
    let wrong = folder.write("wrong", &content(size, 2));
    for path in [&right, &wrong] {
        let file = fs::File::options().write(true).open(path).unwrap();
        file.set_modified(UNIX_EPOCH).unwrap();
    }
    let link = folder.0.join("by-id");
    symlink(&right, &link).unwrap();
    download_some_blocks(&folder, local("disk.img", &link));

    fs::remove_file(&link).unwrap();
    symlink(&wrong, &link).unwrap();
    let error = folder.error(vec![local("disk.img", &link)]);
    let other_name = folder.error(vec![local("disk.img", &right)]);
    fs::remove_file(&link).unwrap();
    fs::rename(&right, folder.0.join("moved")).unwrap();
    symlink(folder.0.join("moved"), &link).unwrap();
    let (engine, _events) = folder.start(vec![local("disk.img", &link)]);

    let start = format!("file://{}: its data differs from", link.display());
    assert!(error.starts_with(&start), "{error}");
    assert!(other_name.contains("right"), "{other_name}");
    assert!(engine.read(IMAGE, 0, size).unwrap() == content(size, 1));
}

#[test]
fn restart_compares_what_the_source_can_deliver() {
    let folder = TestFolder::new("compare");
    let source = TestSource::new(20, Behavior::Works);
    download_some_blocks(&folder, source.named().remove(0));

    source.set(Behavior::LosesTheLine);
    assert_eq!(
        folder.error(source.named()),
        "test://source: the connection was lost while comparing the saved blocks"
    );
    source.set(Behavior::WorksOnceAndThenLosesTheLine);
    drop(folder.start(source.named()));
    source.set(Behavior::FailsOnce);
    let (engine, _events) = folder.start(source.named());

    assert!(engine.read(IMAGE, 5 * BLOCK_SIZE, BLOCK_SIZE).unwrap() == source.block(5));
}

#[test]
fn problems_before_the_comparison_are_explained() {
    let folder = TestFolder::new("compare-problems");
    let source = TestSource::new(20, Behavior::Works);
    let (engine, _events) = folder.start(source.named());
    drop(engine);
    let size = source.state().unwrap().size;
    let mut images = Folder::open(&folder.images()).unwrap();
    let files = images.open_image("test.img", &source.address(), size);
    let data = files.unwrap().data;
    let read = |start, bytes: &mut [u8]| data.read(start, bytes);
    let error = || is_from(&source, size, &[5], &read, "the copy").unwrap_err();

    source.shared.lock().unwrap().refused_connects = 1;
    let refused = error().to_string();
    let partial = folder.images().join("data/test.img.partial");
    let partial = fs::File::options().write(true).open(partial).unwrap();
    partial.set_len(0).unwrap();
    let unreadable = error().to_string();

    let expected = "no connection to compare the copy: connection refused";
    assert_eq!(refused, expected);
    assert!(
        unreadable.starts_with("the copy cannot be read: "),
        "{unreadable}"
    );
}

#[test]
fn restart_works_over_a_slow_line() {
    let folder = TestFolder::new("compare-slow");
    let source = TestSource::new(20, Behavior::ArrivesSlowly);
    download_some_blocks(&folder, source.named().remove(0));

    let mut other = source.clone();
    let mut bytes = source.bytes.to_vec();
    bytes[6 * BLOCK_SIZE as usize] ^= 1;
    other.bytes = Arc::new(bytes);
    let error = folder.error(other.named());
    let (engine, _events) = folder.start(source.named());

    assert!(error.contains("its data differs"), "{error}");
    assert_eq!(engine.images().next().unwrap().blocks_at_start, 2);
}

#[test]
fn restart_is_refused_when_nothing_can_be_compared() {
    let folder = TestFolder::new("compare-nothing");
    let source = TestSource::new(20, Behavior::Works);
    download_some_blocks(&folder, source.named().remove(0));

    for behavior in [Behavior::Fails, Behavior::AnswersTooLittle] {
        source.set(behavior);
        let error = folder.error(source.named());
        let start = "test://source: none of the compared blocks can be read there";
        assert!(error.starts_with(start), "{error}");
    }
}

#[test]
fn empty_blocks_are_compared_too() {
    let folder = TestFolder::new("compare-empty");
    let source = TestSource::new(20, Behavior::Works);
    let (engine, events) = folder.start(source.named());
    engine.read(IMAGE, 3 * BLOCK_SIZE, 1).unwrap();
    wait_until_saved(&events, 1);
    drop(engine);

    let mut other = source.clone();
    other.bytes = Arc::new(vec![1; source.bytes.len()]);
    let error = folder.error(other.named());
    let (engine, _events) = folder.start(source.named());

    assert!(error.contains("its data differs"), "{error}");
    assert_eq!(engine.images().next().unwrap().blocks_at_start, 1);
    assert_eq!(source.requested(), [3, 3, 3]);
}

#[test]
fn few_blocks_are_compared_and_those_with_data_first() {
    let folder = TestFolder::new("compare-few");
    let source = TestSource::new(100, Behavior::Works);
    let (engine, events) = folder.start(source.named());
    engine.read(IMAGE, 0, 100 * BLOCK_SIZE).unwrap();
    wait_until_saved(&events, 100);
    drop(engine);

    folder.start(source.named());

    let compared = source.requested().split_off(100);
    assert_eq!(compared.len(), 16);
    assert!(
        compared.iter().all(|number| number % 5 != 3),
        "{compared:?}"
    );
}

#[test]
fn path_that_is_not_text_is_refused() {
    let folder = TestFolder::new("not-text");
    let path = folder.0.join(OsStr::from_bytes(b"case\xff"));
    fs::write(&path, "data").unwrap();

    let error = LocalFile::new(&path).err().unwrap();

    assert_eq!(error.to_string(), "the path is not UTF-8 text");
}

#[test]
fn start_names_the_source_or_file_that_does_not_work() {
    let folder = TestFolder::new("start-errors");
    let path = folder.write("disk", &[1; 5]);
    let is_a_folder = LocalFile::new(&folder.0).err().unwrap().to_string();
    let same_name = folder.error(vec![local("a", &path), local("a", &path)]);
    let gone = local("b", &path);
    fs::remove_file(&path).unwrap();
    let missing = folder.error(vec![gone]);

    assert_eq!(is_a_folder, "neither a file nor a disk");
    assert_eq!(same_name, "two images are called \"a\"");
    assert!(
        missing.contains("start-errors/disk: No such file"),
        "{missing}"
    );
    assert!(LocalFile::new(&path).is_err());
}
