use std::fs::{self, File, Permissions};
use std::io;
use std::os::unix::fs::{FileExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use rustix::fs::statvfs;
use samtis_core::BLOCK_SIZE;
use samtis_store::{FileState, Folder, ImageFiles, OpenError};

const NAME: &str = "foo.img";
const SOURCE: &str = "sftp://server/data/foo.img";
const SIZE: u64 = 10 * BLOCK_SIZE + 5;
const HEADER_SIZE: u64 = 4096;

struct TestFolder(PathBuf);

impl TestFolder {
    fn new(test: &str) -> Self {
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(test);
        let _ = fs::remove_dir_all(&path);
        Self(path)
    }

    fn open(&self) -> Result<ImageFiles, OpenError> {
        self.open_as(NAME, SOURCE, SIZE)
    }

    fn open_as(&self, name: &str, source: &str, size: u64) -> Result<ImageFiles, OpenError> {
        Folder::open(&self.0)?.open_image(name, source, size)
    }

    fn message(&self) -> String {
        self.open().err().unwrap().to_string()
    }

    fn data(&self) -> PathBuf {
        self.0.join("data/foo.img.partial")
    }

    fn map(&self) -> PathBuf {
        self.0.join("data/foo.img.map")
    }
}

impl Drop for TestFolder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn block(number: u64) -> Vec<u8> {
    vec![number as u8 + 1; BLOCK_SIZE as usize]
}

fn save(files: &mut ImageFiles, numbers: &[u64]) {
    for &number in numbers {
        files.data.write_block(number, &block(number)).unwrap();
    }
    files.data.sync().unwrap();
    files.map.add(numbers).unwrap();
}

fn finish(files: &mut ImageFiles) {
    save(files, &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9]);
    files.data.write_block(10, &[7; 5]).unwrap();
    files.map.add(&[10]).unwrap();
}

fn blocks(files: &ImageFiles) -> Vec<u64> {
    files.map.blocks().collect()
}

#[test]
fn only_the_owner_can_read_the_data() {
    let folder = TestFolder::new("private");
    folder.open().unwrap();

    let permissions = |path: &Path| fs::metadata(path).unwrap().mode() & 0o777;

    assert_eq!(permissions(&folder.0.join("data")), 0o700);
    assert_eq!(permissions(&folder.data()), 0o600);
    assert_eq!(permissions(&folder.map()), 0o600);
}

#[test]
fn saved_blocks_are_here_after_a_restart() {
    let folder = TestFolder::new("restart");
    let mut files = folder.open().unwrap();
    assert_eq!(blocks(&files), []);
    save(&mut files, &[7, 0]);
    save(&mut files, &[8]);
    drop(files);

    let files = folder.open().unwrap();

    let mut bytes = vec![0; BLOCK_SIZE as usize + 2];
    files.data.read(8 * BLOCK_SIZE - 1, &mut bytes).unwrap();
    assert_eq!(blocks(&files), [0, 7, 8]);
    assert_eq!(bytes[..2], [8, 9]);
    assert_eq!(bytes[BLOCK_SIZE as usize + 1..], [0]);
}

#[test]
fn block_that_was_not_added_to_the_map_is_missing_after_a_restart() {
    let folder = TestFolder::new("not-added");
    let mut files = folder.open().unwrap();
    save(&mut files, &[1]);
    files.data.write_block(2, &block(2)).unwrap();
    files.data.sync().unwrap();
    drop(files);

    assert_eq!(blocks(&folder.open().unwrap()), [1]);
}

#[test]
fn last_block_is_shorter_and_can_be_saved() {
    let folder = TestFolder::new("last-block");
    let mut files = folder.open().unwrap();
    files.data.write_block(10, &[7; 5]).unwrap();
    files.map.add(&[10]).unwrap();

    let mut bytes = [0; 5];
    files.data.read(10 * BLOCK_SIZE, &mut bytes).unwrap();
    assert_eq!(bytes, [7; 5]);
    assert_eq!(blocks(&folder.open().unwrap()), [10]);
}

#[test]
#[should_panic(expected = "length of block 10")]
fn block_with_a_wrong_length_is_refused() {
    let folder = TestFolder::new("block-length");
    let files = folder.open().unwrap();
    let _ = files.data.write_block(10, &block(10));
}

#[test]
#[should_panic(expected = "block 11 is in the image")]
fn block_after_the_end_is_not_added() {
    let folder = TestFolder::new("after-the-end");
    let mut files = folder.open().unwrap();
    let _ = files.map.add(&[11]);
}

#[test]
fn data_file_has_the_full_size_but_uses_little_space() {
    let folder = TestFolder::new("sparse");
    let size = 1 << 40;
    let mut files = folder.open_as(NAME, SOURCE, size).unwrap();
    save(&mut files, &[9]);

    let data = fs::metadata(folder.data()).unwrap();
    assert_eq!(data.len(), size);
    assert!(data.blocks() * 512 < 1024 * 1024, "{}", data.blocks());
    assert_eq!(fs::metadata(folder.map()).unwrap().len(), 4096 + (2 << 20));
}

fn used_space(path: &Path) -> u64 {
    fs::metadata(path).unwrap().blocks() * 512
}

#[test]
fn block_of_zeros_takes_no_space_and_is_here_after_a_restart() {
    let folder = TestFolder::new("zeros");
    let zeros = vec![0; BLOCK_SIZE as usize];
    let mut files = folder.open().unwrap();
    files.data.write_block(3, &zeros).unwrap();
    files.data.write_block(10, &zeros[..5]).unwrap();
    files.data.sync().unwrap();
    files.map.add(&[3, 10]).unwrap();
    drop(files);

    let files = folder.open().unwrap();

    let mut bytes = block(3);
    files.data.read(3 * BLOCK_SIZE, &mut bytes).unwrap();
    assert_eq!(blocks(&files), [3, 10]);
    assert!(bytes == zeros);
    assert_eq!(used_space(&folder.data()), 0);
    assert_eq!(fs::metadata(folder.data()).unwrap().len(), SIZE);
}

#[test]
fn zeros_replace_old_data_and_free_its_space() {
    let folder = TestFolder::new("old-data");
    let files = folder.open().unwrap();
    for number in 2..=4 {
        files.data.write_block(number, &block(number)).unwrap();
    }
    files.data.write_block(10, &[7; 5]).unwrap();
    files.data.sync().unwrap();
    let before = used_space(&folder.data());

    let zeros = vec![0; BLOCK_SIZE as usize];
    files.data.write_block(3, &zeros).unwrap();
    files.data.write_block(10, &zeros[..5]).unwrap();
    files.data.sync().unwrap();

    let mut bytes = vec![1; 8 * BLOCK_SIZE as usize + 5];
    files.data.read(2 * BLOCK_SIZE, &mut bytes).unwrap();
    let expected = [
        block(2),
        zeros.clone(),
        block(4),
        zeros.repeat(5),
        vec![0; 5],
    ]
    .concat();
    assert!(bytes == expected);
    assert!(before - used_space(&folder.data()) >= BLOCK_SIZE);
}

#[test]
fn single_byte_that_is_not_zero_is_written() {
    let folder = TestFolder::new("nearly-zeros");
    let files = folder.open().unwrap();
    let mut nearly_zeros = vec![0; BLOCK_SIZE as usize];
    nearly_zeros[BLOCK_SIZE as usize - 1] = 1;
    files.data.write_block(3, &nearly_zeros).unwrap();

    let mut bytes = vec![0; BLOCK_SIZE as usize];
    files.data.read(3 * BLOCK_SIZE, &mut bytes).unwrap();
    assert!(bytes == nearly_zeros);
}

#[test]
fn map_with_several_pages_keeps_blocks_of_every_page() {
    let folder = TestFolder::new("several-pages");
    let blocks_in_a_page = 4096 * 8;
    let size = (3 * blocks_in_a_page + 1) * BLOCK_SIZE;
    let mut files = folder.open_as(NAME, SOURCE, size).unwrap();
    let numbers = [
        0,
        blocks_in_a_page - 1,
        blocks_in_a_page,
        2 * blocks_in_a_page + 9,
        3 * blocks_in_a_page,
    ];
    files.map.add(&numbers[..3]).unwrap();
    files.map.add(&numbers[3..]).unwrap();
    drop(files);

    let files = folder.open_as(NAME, SOURCE, size).unwrap();

    assert_eq!(blocks(&files), numbers);
}

#[test]
fn map_can_be_read_by_a_person() {
    let folder = TestFolder::new("readable");
    folder.open().unwrap();

    let content = fs::read(folder.map()).unwrap();
    let text = String::from_utf8_lossy(&content);
    let lines: Vec<&str> = text.lines().take(5).collect();
    assert_eq!(
        lines,
        [
            "samtis map",
            "version 1",
            "block size 65536",
            "image size 655365",
            "source sftp://server/data/foo.img"
        ]
    );
}

#[test]
fn empty_image_can_be_opened_again() {
    let folder = TestFolder::new("empty");
    for _ in 0..2 {
        let files = folder.open_as(NAME, SOURCE, 0).unwrap();
        assert_eq!(blocks(&files), []);
    }
}

#[test]
fn start_that_stopped_before_the_map_was_ready_is_repeated() {
    let folder = TestFolder::new("stopped-start");
    for prepared_size in [0, SIZE] {
        fs::create_dir_all(folder.0.join("data")).unwrap();
        let data = File::create(folder.data()).unwrap();
        data.set_len(prepared_size).unwrap();
        fs::write(folder.0.join("data/foo.img.map.new"), "half a header").unwrap();

        assert_eq!(blocks(&folder.open().unwrap()), []);
        fs::remove_dir_all(&folder.0).unwrap();
    }
}

#[test]
fn data_without_a_map_is_refused_and_kept() {
    let folder = TestFolder::new("lost-map");
    save(&mut folder.open().unwrap(), &[3]);
    fs::remove_file(folder.map()).unwrap();
    let before = fs::read(folder.data()).unwrap();

    let message = folder.message();

    assert!(message.contains("its map is missing"), "{message}");
    assert!(fs::read(folder.data()).unwrap() == before);
    assert!(!folder.map().exists());
}

#[test]
fn empty_file_with_another_length_and_no_map_is_refused() {
    let folder = TestFolder::new("foreign-file");
    fs::create_dir_all(folder.0.join("data")).unwrap();
    let data = File::create(folder.data()).unwrap();
    data.set_len(SIZE + 1).unwrap();

    let message = folder.message();

    assert!(message.contains("its map is missing"), "{message}");
}

#[test]
fn map_without_its_data_is_refused() {
    let folder = TestFolder::new("lost-data");
    folder.open().unwrap();
    fs::remove_file(folder.data()).unwrap();

    let message = folder.message();

    assert!(message.contains("is missing, but its map"), "{message}");
    assert!(!folder.data().exists());
}

#[test]
fn files_with_a_wrong_length_are_refused() {
    let folder = TestFolder::new("wrong-length");
    folder.open().unwrap();
    let map_size = HEADER_SIZE + 2;
    for (path, right, wrong) in [
        (folder.data(), SIZE, SIZE - 1),
        (folder.map(), map_size, map_size - 1),
        (folder.map(), map_size, map_size + 1),
        (folder.map(), map_size, HEADER_SIZE - 1),
        (folder.map(), map_size, 0),
    ] {
        let file = File::options().write(true).open(&path).unwrap();
        let content = fs::read(&path).unwrap();
        file.set_len(wrong).unwrap();

        let message = folder.message();

        let expected = format!("has {wrong} bytes instead of {right}");
        assert!(message.contains(&expected), "{message}");
        file.write_all_at(&content, 0).unwrap();
        file.set_len(right).unwrap();
    }
    folder.open().unwrap();
}

#[test]
fn map_of_another_image_is_refused() {
    let folder = TestFolder::new("another-image");
    folder.open().unwrap();

    let refused = |source, size| {
        let result = folder.open_as(NAME, source, size);
        result.err().unwrap().to_string()
    };
    let size = refused(SOURCE, SIZE + 1);
    let source = refused("sftp://other/foo.img", SIZE);

    let expected = "the original was changed: now 655366 bytes, but ";
    assert!(size.starts_with(expected), "{size}");
    assert!(size.contains("was started with 655365 bytes;"), "{size}");
    let expected = "it says \"source sftp://server/data/foo.img\", expected is \"source sftp://other/foo.img\"";
    assert!(source.contains(expected), "{source}");
}

#[test]
fn time_of_the_original_is_compared_only_when_the_map_has_it() {
    let folder = TestFolder::new("time");
    let open = |name: &str, modified| {
        let state = FileState {
            size: SIZE,
            modified,
        };
        let opened = Folder::open(&folder.0)
            .unwrap()
            .open_image(name, SOURCE, state);
        opened.map(drop).map_err(|error| error.to_string())
    };

    let without_time = [None, Some(1), Some(2)].map(|time| open("old.img", time));
    let with_time = [Some(1), None, Some(1)].map(|time| open("new.img", time));
    let changed = open("new.img", Some(2)).unwrap_err();

    assert_eq!(without_time, [Ok(()), Ok(()), Ok(())]);
    assert_eq!(with_time, [Ok(()), Ok(()), Ok(())]);
    let expected = "now 655365 bytes from 1970-01-01 00:00:02 UTC, but ";
    assert!(changed.contains(expected), "{changed}");
}

#[test]
fn map_of_another_version_or_program_is_refused() {
    let folder = TestFolder::new("another-version");
    folder.open().unwrap();
    let map = File::options().write(true).open(folder.map()).unwrap();

    map.write_all_at(b"2", "samtis map\nversion ".len() as u64)
        .unwrap();
    let version = folder.message();
    map.write_all_at(&[0; HEADER_SIZE as usize], 0).unwrap();
    let program = folder.message();

    let expected = "it says \"version 2\", expected is \"version 1\"";
    assert!(version.contains(expected), "{version}");
    let expected = "it says \"\", expected is \"samtis map\"";
    assert!(program.contains(expected), "{program}");
}

#[test]
fn folder_is_used_by_one_program_at_a_time() {
    let folder = TestFolder::new("locked");
    let first = Folder::open(&folder.0).unwrap();

    let second = Folder::open(&folder.0).err().unwrap().to_string();
    drop(first);

    assert_eq!(second, format!("another samtis uses {:?}", folder.0));
    Folder::open(&folder.0).unwrap();
}

#[test]
fn folder_that_cannot_be_locked_is_not_blamed_on_another_program() {
    let path = PathBuf::from("/images");
    let error = io::Error::other("no locks available");

    let message = OpenError::NotLocked { path, error }.to_string();

    assert_eq!(message, "\"/images\" cannot be locked: no locks available");
}

#[test]
fn several_images_share_a_folder_but_not_a_name() {
    let folder = TestFolder::new("several-images");
    let mut opened = Folder::open(&folder.0).unwrap();
    let mut disk_c = opened.open_image("disk_C.img", "a", SIZE).unwrap();
    let disk_d = opened.open_image("disk_D.img", "b", SIZE).unwrap();
    save(&mut disk_c, &[4]);

    let again = opened.open_image("disk_C.img", "c", SIZE).err().unwrap();

    assert_eq!((blocks(&disk_c), blocks(&disk_d)), (vec![4], vec![]));
    assert_eq!(again.to_string(), "two images are called \"disk_C.img\"");
}

#[test]
fn name_that_leaves_the_folder_is_refused() {
    let folder = TestFolder::new("names");
    for name in ["", ".", "..", "../foo", "a/b", "/foo", "foo/"] {
        let message = folder.open_as(name, SOURCE, SIZE).err().unwrap();
        assert_eq!(message.to_string(), format!("{name:?} is not a file name"));
    }
}

#[test]
fn address_that_does_not_fit_into_the_map_is_refused() {
    let folder = TestFolder::new("long-address");
    let rest = "samtis map\nversion 1\nblock size 65536\nimage size 655365\nsource \n".len();
    let longest = "a".repeat(HEADER_SIZE as usize - rest);

    let too_long = folder.open_as(NAME, &format!("{longest}a"), SIZE).err();
    folder.open_as(NAME, &longest, SIZE).unwrap();
    folder.open_as(NAME, &longest, SIZE).unwrap();

    let message = too_long.unwrap().to_string();
    assert!(message.ends_with("is too long"), "{message}");
}

#[test]
fn errors_of_the_system_name_the_file() {
    let folder = TestFolder::new("system-errors");
    let data = folder.0.join("data");
    fs::create_dir_all(folder.data()).unwrap();
    let data_is_a_folder = folder.message();
    folder_as_file(&folder.data(), &data.join("foo.img.map.new"));
    let new_map_is_a_folder = folder.message();
    folder_as_file(&data.join("foo.img.map.new"), &folder.map());
    let map_is_a_folder = folder.message();
    fs::remove_dir_all(&folder.0).unwrap();
    folder.open().unwrap();
    fs::remove_file(folder.data()).unwrap();
    fs::create_dir(folder.data()).unwrap();
    let known_data_is_a_folder = folder.message();
    fs::remove_dir_all(&data).unwrap();
    fs::write(&data, "").unwrap();
    let no_folder = folder.message();

    for (message, file) in [
        (data_is_a_folder, "data/foo.img.partial"),
        (new_map_is_a_folder, "data/foo.img.map.new"),
        (map_is_a_folder, "data/foo.img.map"),
        (known_data_is_a_folder, "data/foo.img.partial"),
        (no_folder, "data"),
    ] {
        assert!(message.contains(&format!("{file}\": ")), "{message}");
        assert!(message.contains("os error"), "{message}");
    }
}

fn folder_as_file(old: &Path, new: &Path) {
    fs::remove_dir(old).unwrap();
    fs::create_dir(new).unwrap();
}

#[test]
fn saved_image_is_opened_without_its_address() {
    let folder = TestFolder::new("saved");
    save(&mut folder.open().unwrap(), &[2, 7]);

    let mut opened = Folder::open_existing(&folder.0).unwrap();
    let saved = opened.open_saved_image(NAME).unwrap();
    let twice = opened.open_saved_image(NAME).err().unwrap();
    let unknown = opened.open_saved_image("other.img").err().unwrap();
    let outside = opened.open_saved_image("../data/foo.img").err().unwrap();

    assert_eq!(saved.size, SIZE);
    assert_eq!(blocks(&saved.files), [2, 7]);
    assert_eq!(twice.to_string(), "two images are called \"foo.img\"");
    let expected = "the folder has no data of \"other.img\"";
    assert_eq!(unknown.to_string(), expected);
    let expected = "\"../data/foo.img\" is not a file name";
    assert_eq!(outside.to_string(), expected);
    assert!(!folder.0.join("data/other.img.partial").exists());
}

#[test]
fn missing_blocks_are_counted_once() {
    let folder = TestFolder::new("missing");
    let mut files = folder.open().unwrap();
    assert_eq!(files.map.missing_blocks(), 11);

    save(&mut files, &[2, 9]);
    save(&mut files, &[2, 3]);
    let missing = files.map.missing_blocks();
    drop(files);

    assert_eq!(missing, 8);
    assert_eq!(folder.open().unwrap().map.missing_blocks(), 8);
}

#[test]
fn next_start_gives_the_final_name_that_a_kill_prevented() {
    let folder = TestFolder::new("final-name");
    let finished = folder.0.join("data").join(NAME);
    finish(&mut folder.open().unwrap());
    let permissions = |mode| fs::set_permissions(&finished, Permissions::from_mode(mode));
    let mode = || fs::metadata(&finished).unwrap().mode() & 0o777;
    assert!(folder.data().exists());

    drop(folder.open().unwrap());
    let after_the_rename = mode();
    permissions(0o644).unwrap();
    let files = folder.open().unwrap();
    let mut bytes = [0; 5];
    files.data.read(10 * BLOCK_SIZE, &mut bytes).unwrap();

    assert_eq!((after_the_rename, mode()), (0o400, 0o444));
    assert!(!folder.data().exists());
    assert_eq!(bytes, [7; 5]);
    drop(files);
    let mut opened = Folder::open_existing(&folder.0).unwrap();
    let saved = opened.open_saved_image(NAME).unwrap();
    assert_eq!(saved.files.map.missing_blocks(), 0);
}

#[test]
fn file_with_the_final_name_is_never_overwritten() {
    let folder = TestFolder::new("in-the-way");
    let finished = folder.0.join("data").join(NAME);
    fs::create_dir_all(folder.0.join("data")).unwrap();
    let refused = || {
        fs::write(&finished, "mine").unwrap();
        let message = folder.message();
        assert_eq!(fs::read(&finished).unwrap(), b"mine");
        fs::remove_file(&finished).unwrap();
        message
    };

    let new = refused();
    assert!(!folder.data().exists());
    save(&mut folder.open().unwrap(), &[1]);
    let begun = refused();
    let partial = fs::read(folder.data()).unwrap();
    fs::remove_file(folder.data()).unwrap();
    let lost = refused();
    fs::write(folder.data(), partial).unwrap();
    finish(&mut folder.open().unwrap());
    let complete = refused();

    for message in [new, begun, lost, complete] {
        assert!(message.contains("foo.img\" already exists"), "{message}");
    }
    folder.open().unwrap();
    assert!(finished.exists());
}

#[test]
fn finished_file_that_is_gone_is_named() {
    let folder = TestFolder::new("lost-finished");
    finish(&mut folder.open().unwrap());
    fs::remove_file(folder.data()).unwrap();

    let message = folder.message();

    assert!(message.contains("foo.img\" is missing, but"), "{message}");
}

#[test]
fn names_of_own_files_are_refused() {
    let folder = TestFolder::new("own-names");
    for name in ["lock", "control.socket", "a.map", "a.map.new", "a.partial"] {
        let message = folder.open_as(name, SOURCE, SIZE).err().unwrap();
        let expected = format!("an image cannot be called {name:?}");
        assert!(message.to_string().starts_with(&expected), "{message}");
    }
    for name in ["lock.img", "map", "a.map.img"] {
        folder.open_as(name, SOURCE, SIZE).unwrap();
    }
}

#[test]
fn free_space_is_that_of_the_disk_with_the_folder() {
    let folder = TestFolder::new("free-space");
    let space = Folder::open(&folder.0).unwrap().free_space().unwrap();
    let state = statvfs(&folder.0).unwrap();
    let expected = state.f_bavail * state.f_frsize;

    let difference = space.bytes().unwrap().abs_diff(expected);

    assert!(difference < expected / 10, "{difference} {expected}");
}

#[test]
fn missing_folder_is_not_created_and_a_broken_map_is_refused() {
    let folder = TestFolder::new("not-saved");
    let missing = Folder::open_existing(&folder.0).err().unwrap();
    assert!(!folder.0.exists());
    assert!(
        missing
            .to_string()
            .contains("not-saved/data\": No such file")
    );

    drop(folder.open().unwrap());
    for content in ["", "samtis map\nimage size many\nsource x\n"] {
        let mut page = content.as_bytes().to_vec();
        page.resize(4096, 0);
        fs::write(folder.map(), page).unwrap();
        let mut opened = Folder::open_existing(&folder.0).unwrap();
        let broken = opened.open_saved_image(NAME).err().unwrap().to_string();
        assert!(broken.ends_with("is not a map of samtis"), "{broken}");
    }
}
