use std::env;
use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::{self, Command};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use samtis_core::BLOCK_SIZE;
use samtis_engine::{
    Answers, Engine, FileState, Line, LocalFile, NamedSource, OnLineLoss, Settings, Source,
};

use crate::{Access, Mount};

const SETTINGS: Settings = Settings {
    on_line_loss: OnLineLoss::Fail,
    keep_free: 0,
    speed_limit: None,
    accept_changed_files: false,
    pause_between_checks: Duration::from_secs(60),
};

struct TestFolder(PathBuf);

impl TestFolder {
    fn new(test: &str) -> Self {
        let name = format!("samtis-mount-{}-{test}", process::id());
        let path = env::temp_dir().join(name);
        fs::create_dir_all(path.join("mount")).unwrap();
        Self(path)
    }

    fn mounted(&self) -> PathBuf {
        self.0.join("mount")
    }

    fn engine(&self, sources: Vec<NamedSource>) -> Arc<Engine> {
        let engine = Engine::start(
            &self.0.join("images"),
            sources,
            SETTINGS,
            Box::new(|_, _| {}),
        );
        Arc::new(engine.unwrap())
    }

    fn mount(&self, sources: Vec<NamedSource>) -> Mount {
        Mount::new(self.engine(sources), &self.mounted(), Access::Owner, || {}).unwrap()
    }

    fn local(&self, name: &str, bytes: &[u8]) -> NamedSource {
        let path = self.0.join(name);
        fs::write(&path, bytes).unwrap();
        named(name, LocalFile::new(&path).unwrap())
    }
}

impl Drop for TestFolder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn named(name: &str, source: impl Source) -> NamedSource {
    NamedSource {
        name: name.to_string(),
        source: Box::new(source),
    }
}

fn random(state: &mut u64) -> u64 {
    *state = state
        .wrapping_mul(6_364_136_223_846_793_005)
        .wrapping_add(1);
    *state >> 33
}

fn content(size: usize, seed: u64) -> Vec<u8> {
    let mut state = seed;
    (0..size).map(|_| random(&mut state) as u8).collect()
}

fn names(folder: &Path) -> Vec<String> {
    let entries = fs::read_dir(folder).unwrap();
    let mut names: Vec<String> = entries
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort_unstable();
    names
}

#[derive(Clone, Default)]
struct HeldBack {
    waiting: Arc<Mutex<Vec<(u64, Answers)>>>,
}

const HELD_BACK_SIZE: u64 = 400 * BLOCK_SIZE;

impl Source for HeldBack {
    fn address(&self) -> String {
        "test://held-back".to_string()
    }

    fn state(&self) -> io::Result<FileState> {
        Ok(HELD_BACK_SIZE.into())
    }

    fn connect(&self, answers: Answers) -> io::Result<Box<dyn Line>> {
        let source = self.clone();
        Ok(Box::new(HeldBackLine { source, answers }))
    }
}

struct HeldBackLine {
    source: HeldBack,
    answers: Answers,
}

impl Line for HeldBackLine {
    fn state(&self) -> FileState {
        HELD_BACK_SIZE.into()
    }

    fn request(&mut self, block: u64) {
        if block < 8 {
            self.answers.answer(block, Ok(vec![1; BLOCK_SIZE as usize]));
        } else {
            let mut waiting = self.source.waiting.lock().unwrap();
            waiting.push((block, self.answers.clone()));
        }
    }
}

#[test]
fn images_are_files_with_the_right_names_sizes_and_content() {
    let folder = TestFolder::new("content");
    let (first, second) = (content(5_000_123, 1), content(70_000, 2));
    let sources = vec![
        folder.local("disk C.img", &first),
        folder.local("D.img", &second),
    ];
    let mount = folder.mount(sources);
    let (path, other) = (
        folder.mounted().join("disk C.img"),
        folder.mounted().join("D.img"),
    );

    assert_eq!(names(&folder.mounted()), ["D.img", "disk C.img"]);
    let metadata = fs::metadata(&path).unwrap();
    assert!(metadata.is_file());
    assert_eq!(metadata.len(), 5_000_123);
    assert_eq!(metadata.blocks(), 9_766);
    assert_eq!(metadata.mode() & 0o777, 0o444);
    let owner = fs::metadata(&folder.0).unwrap();
    assert_eq!((metadata.uid(), metadata.gid()), (owner.uid(), owner.gid()));
    assert!(fs::metadata(folder.mounted()).unwrap().is_dir());

    let file = File::open(&path).unwrap();
    let mut state = 3;
    for _ in 0..200 {
        let offset = random(&mut state) as usize % first.len();
        let mut bytes = vec![0; random(&mut state) as usize % 200_000];
        let length = file.read_at(&mut bytes, offset as u64).unwrap();
        assert_eq!(length, bytes.len().min(first.len() - offset));
        assert!(bytes[..length] == first[offset..offset + length]);
    }
    assert!(fs::read(&path).unwrap() == first);
    assert!(fs::read(&other).unwrap() == second);

    drop(file);
    mount.unmount().unwrap();
    assert!(names(&folder.mounted()).is_empty());
}

#[test]
fn nothing_can_be_changed() {
    let folder = TestFolder::new("read-only");
    let mount = folder.mount(vec![folder.local("disk.img", &[7; 100])]);
    let path = folder.mounted().join("disk.img");

    let results = [
        File::options().write(true).open(&path).map(drop),
        File::create(folder.mounted().join("new")).map(drop),
        fs::remove_file(&path),
        fs::rename(&path, folder.mounted().join("other")),
    ];

    for result in results {
        assert_eq!(result.unwrap_err().kind(), ErrorKind::ReadOnlyFilesystem);
    }
    let missing = File::open(folder.mounted().join("other"));
    assert_eq!(missing.unwrap_err().kind(), ErrorKind::NotFound);
    assert_eq!(fs::read(&path).unwrap(), [7; 100]);
    mount.unmount_if_free().unwrap();
    assert!(names(&folder.mounted()).is_empty());
    mount.unmount().unwrap();
}

#[test]
fn many_waiting_reads_do_not_hold_up_data_that_is_here() {
    let folder = TestFolder::new("waiting");
    let source = HeldBack::default();
    let mount = folder.mount(vec![named("disk.img", source.clone())]);
    let file = File::open(folder.mounted().join("disk.img")).unwrap();

    thread::scope(|scope| {
        let read = |block: u64| {
            let mut bytes = [0; 4096];
            file.read_exact_at(&mut bytes, block * BLOCK_SIZE).unwrap();
            bytes
        };
        let reads: Vec<_> = (1..=60)
            .map(|number| scope.spawn(move || read(number * 6 + 4)))
            .collect();
        while source.waiting.lock().unwrap().len() < 59 {
            thread::sleep(Duration::from_millis(1));
        }

        for block in 0..4 {
            assert_eq!(read(block), [1; 4096]);
        }
        assert!(reads[1..].iter().all(|read| !read.is_finished()));

        while !reads.iter().all(|read| read.is_finished()) {
            for (block, answers) in source.waiting.lock().unwrap().drain(..) {
                answers.answer(block, Ok(vec![2; BLOCK_SIZE as usize]));
            }
            thread::sleep(Duration::from_millis(1));
        }
        for read in reads {
            assert_eq!(read.join().unwrap(), [2; 4096]);
        }
    });
    drop(file);
    mount.unmount().unwrap();
}

#[test]
fn data_that_the_source_does_not_deliver_is_a_read_error() {
    let folder = TestFolder::new("read-error");
    let source = folder.local("disk.img", &content(40 * BLOCK_SIZE as usize, 1));
    let mount = folder.mount(vec![source]);
    let original = File::options().write(true).open(folder.0.join("disk.img"));
    original.unwrap().set_len(20 * BLOCK_SIZE).unwrap();

    let file = File::open(folder.mounted().join("disk.img")).unwrap();
    let failed = file.read_at(&mut [0; 100], 30 * BLOCK_SIZE).unwrap_err();
    let works = file.read_at(&mut [0; 100], 0);

    assert_eq!(failed.to_string(), "Input/output error (os error 5)");
    assert_eq!(works.unwrap(), 100);
    drop(file);
    mount.unmount().unwrap();
}

#[test]
fn linux_reads_only_a_little_ahead() {
    let folder = TestFolder::new("read-ahead");
    let mount = folder.mount(vec![folder.local("disk.img", b"data")]);

    let device = fs::metadata(folder.mounted()).unwrap().dev();
    let (major, minor) = (device >> 8, device & 0xff | device >> 12 & 0xfff00);
    let setting = format!("/sys/class/bdi/{}:{minor}/read_ahead_kb", major & 0xfff);

    assert_eq!(fs::read_to_string(setting).unwrap(), "128\n");
    mount.unmount().unwrap();
}

#[test]
fn unmount_reports_a_file_that_is_still_open() {
    let folder = TestFolder::new("still-open");
    let mount = folder.mount(vec![folder.local("disk.img", b"data")]);
    let file = File::open(folder.mounted().join("disk.img")).unwrap();

    let waits = mount.unmount_if_free().unwrap_err();
    let is_here = names(&folder.mounted()) == ["disk.img"];
    let error = mount.unmount().unwrap_err();

    assert_eq!(waits.kind(), ErrorKind::ResourceBusy);
    assert!(is_here);
    assert_eq!(error.kind(), ErrorKind::ResourceBusy);
    assert!(names(&folder.mounted()).is_empty());
    assert_eq!(file.read_at(&mut [0; 9], 0).unwrap(), 4);
}

#[test]
fn unmount_from_outside_is_reported() {
    let folder = TestFolder::new("outside-busy");
    let engine = folder.engine(vec![folder.local("disk.img", b"data")]);
    let (ended, end) = channel();
    let at_the_end = move || ended.send(()).unwrap();
    let mount = Mount::new(engine, &folder.mounted(), Access::Owner, at_the_end).unwrap();
    assert!(end.recv_timeout(Duration::from_millis(100)).is_err());

    let mut unmount = Command::new("fusermount3");
    let unmounted = unmount.arg("-u").arg(folder.mounted()).status().unwrap();

    assert!(unmounted.success());
    end.recv_timeout(Duration::from_secs(10)).unwrap();
    let error = mount.unmount_if_free().unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Other);
    mount.unmount().unwrap();
}

#[test]
fn many_images_are_all_listed() {
    let folder = TestFolder::new("many");
    let expected: Vec<String> = (100..150)
        .map(|number| format!("{number}-{}.img", "x".repeat(100)))
        .collect();
    let sources = expected.iter().map(|name| folder.local(name, b"data"));
    let mount = folder.mount(sources.collect());

    assert_eq!(names(&folder.mounted()), expected);
    mount.unmount().unwrap();
}

#[test]
fn only_an_empty_folder_is_used() {
    let folder = TestFolder::new("not-empty");
    let engine = folder.engine(vec![folder.local("disk.img", b"data")]);
    fs::write(folder.mounted().join("file"), "mine").unwrap();

    let not_empty = Mount::new(engine.clone(), &folder.mounted(), Access::Owner, || {});
    let missing = Mount::new(engine, &folder.0.join("missing"), Access::Owner, || {});

    let error = |result: io::Result<Mount>| result.err().unwrap().kind();
    assert_eq!(error(not_empty), ErrorKind::DirectoryNotEmpty);
    assert_eq!(error(missing), ErrorKind::NotFound);
}
