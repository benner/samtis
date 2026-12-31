use std::env;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{self, Command, Output};
use std::time::UNIX_EPOCH;

const PROGRAM: &str = env!("CARGO_BIN_EXE_samtis");
const BLOCK_SIZE: usize = 65536;
const SIZE: usize = 10 * BLOCK_SIZE + 100;

struct TestFolder(PathBuf);

impl TestFolder {
    fn new(test: &str) -> Self {
        let name = format!("samtis-import-{}-{test}", process::id());
        let path = env::temp_dir().join(name);
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("disk.img"), content()).unwrap();
        Self(path)
    }

    fn address(&self) -> String {
        format!("file://{}", self.0.join("disk.img").display())
    }

    fn images(&self) -> PathBuf {
        self.0.join("images")
    }

    fn data(&self) -> Vec<u8> {
        let data = self.images().join("data");
        let finished = fs::read(data.join("disk.img"));
        finished.unwrap_or_else(|_| fs::read(data.join("disk.img.partial")).unwrap())
    }

    fn copy(&self, bytes: &[u8]) -> PathBuf {
        let path = self.0.join("copy");
        fs::write(&path, bytes).unwrap();
        path
    }

    fn import(&self, program: &mut Command, copy: &Path) -> Output {
        program.arg("import").arg("--folder").arg(self.images());
        program.arg("--from").arg(copy).arg(self.address());
        program.output().unwrap()
    }

    fn lines(&self, copy: &Path) -> Vec<String> {
        let output = self.import(&mut Command::new(PROGRAM), copy);
        assert!(output.status.success(), "{output:?}");
        let text = String::from_utf8(output.stdout).unwrap();
        text.lines().map(str::to_string).collect()
    }

    fn error(&self, copy: &Path) -> String {
        let output = self.import(&mut Command::new(PROGRAM), copy);
        assert_eq!(output.status.code(), Some(1));
        String::from_utf8(output.stderr).unwrap()
    }
}

impl Drop for TestFolder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn content() -> Vec<u8> {
    let byte = |position| (position / 7 % 251 + 1) as u8;
    (0..SIZE).map(byte).collect()
}

#[test]
fn front_part_of_an_image_is_taken_over() {
    let folder = TestFolder::new("front");
    let front = &content()[..5 * BLOCK_SIZE + 10];
    let copy = folder.copy(front);

    let lines = folder.lines(&copy);

    let expected = [
        "disk.img: 20% is copied",
        "disk.img: 40% is copied",
        "disk.img: 60% is copied",
        "disk.img: 80% is copied",
        "disk.img: 100% is copied",
        "disk.img: 45% is here, get the rest with samtis serve",
    ];
    assert_eq!(lines, expected);
    let data = folder.data();
    assert_eq!(data.len(), SIZE);
    assert!(data[..5 * BLOCK_SIZE] == content()[..5 * BLOCK_SIZE]);
    assert!(data[5 * BLOCK_SIZE..].iter().all(|&byte| byte == 0));
    assert!(fs::read(&copy).unwrap() == front);
    let again = folder.error(&copy);
    let expected = "samtis: disk.img: the folder already has data of it, nothing was imported\n";
    assert_eq!(again, expected);
    let original = File::options()
        .write(true)
        .open(folder.0.join("disk.img"))
        .unwrap();
    original.set_modified(UNIX_EPOCH).unwrap();
    let changed = folder.error(&copy);
    assert!(changed.contains("the original was changed"), "{changed}");
}

#[test]
fn whole_copy_includes_the_short_last_block() {
    let folder = TestFolder::new("whole");
    let content = content().repeat(20);
    fs::write(folder.0.join("disk.img"), &content).unwrap();

    let lines = folder.lines(&folder.copy(&content));

    let expected = "disk.img: 100% is here, get the rest with samtis serve";
    assert_eq!(lines.last().unwrap(), expected);
    assert_eq!(lines.len(), 101);
    assert!(folder.images().join("data/disk.img").exists());
    assert!(folder.data() == content);
}

#[test]
fn holes_of_the_copy_are_not_taken_over() {
    let folder = TestFolder::new("holes");
    let mut copy = content();
    copy[4 * BLOCK_SIZE + 1000..].fill(0);

    let lines = folder.lines(&folder.copy(&copy));

    let expected = [
        "disk.img: 7 blocks have gaps or many zeros and are downloaded again",
        "disk.img: 36% is here, get the rest with samtis serve",
    ];
    assert_eq!(lines[lines.len() - 2..], expected);
}

#[test]
fn empty_image_can_be_imported() {
    let folder = TestFolder::new("empty");
    fs::write(folder.0.join("disk.img"), "").unwrap();

    let lines = folder.lines(&folder.copy(&[]));

    let expected = ["disk.img: 100% is here, get the rest with samtis serve"];
    assert_eq!(lines, expected);
}

#[test]
fn wrong_copies_are_refused_and_the_right_one_works_afterwards() {
    let folder = TestFolder::new("wrong");
    let address = folder.address();
    let mut other = content();
    other[3 * BLOCK_SIZE] ^= 1;
    let mut longer = content();
    longer.push(1);
    let empty = vec![0; 3 * BLOCK_SIZE];
    let shorter = &content()[..BLOCK_SIZE - 1];

    let missing = folder.error(&folder.0.join("missing"));
    let not_a_file = folder.error(&folder.0);
    let longer = folder.error(&folder.copy(&longer));
    let other = folder.error(&folder.copy(&other));
    let shorter = folder.error(&folder.copy(shorter));
    let empty = folder.error(&folder.copy(&empty));

    let copy = folder.0.join("copy");
    let copy = copy.display();
    assert!(missing.contains("missing: No such file"), "{missing}");
    assert!(not_a_file.ends_with(": not a file\n"), "{not_a_file}");
    let expected = format!("samtis: {copy}: it has 655461 bytes, but {address} has only 655460\n");
    assert_eq!(longer, expected);
    let expected =
        format!("samtis: {copy}: its data differs from {address}, nothing was imported\n");
    assert_eq!(other, expected);
    let expected =
        format!("samtis: {copy}: all 3 blocks that were looked at have gaps or many zeros\n");
    assert_eq!(empty, expected);
    let expected = format!("samtis: {copy}: it is shorter than one block of 65536 bytes\n");
    assert_eq!(shorter, expected);
    folder.lines(&folder.copy(&content()));
}

#[test]
fn folder_and_image_problems_are_explained() {
    let folder = TestFolder::new("problems");
    let copy = folder.copy(&content());
    let data = folder.images().join("data");
    fs::create_dir_all(&data).unwrap();
    fs::write(data.join("disk.img.partial"), "old").unwrap();

    let without_map = folder.error(&copy);
    fs::remove_dir_all(folder.images()).unwrap();
    fs::write(folder.images(), "").unwrap();
    let no_folder = folder.error(&copy);
    fs::remove_file(folder.images()).unwrap();
    let mut gone = Command::new(PROGRAM);
    gone.args(["import", "--folder"]).arg(folder.images());
    gone.arg("--from").arg(&copy).arg("file:///missing.img");
    let gone = String::from_utf8(gone.output().unwrap().stderr).unwrap();

    assert!(without_map.contains("its map is missing"), "{without_map}");
    assert!(no_folder.contains("images/data"), "{no_folder}");
    let expected = "samtis: file:///missing.img: No such file";
    assert!(gone.starts_with(expected), "{gone}");
}

#[test]
fn problems_with_the_server_are_explained() {
    let folder = TestFolder::new("server");
    let programs = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/programs/refusing");
    let mut command = Command::new(PROGRAM);
    command.arg("import").arg("--folder").arg(folder.images());
    command.arg("--from").arg(folder.copy(&content()));
    command.arg("sftp://server/disk.img");
    let path = format!("{programs}:{}", env::var("PATH").unwrap());

    let output = command.env("PATH", path).output().unwrap();

    let error = String::from_utf8(output.stderr).unwrap();
    let expected = "samtis: sftp://server/disk.img: ssh ended while connecting\n";
    assert!(error.ends_with(expected), "{error}");
}

#[test]
fn full_disk_marks_nothing_and_the_import_can_be_repeated() {
    let folder = TestFolder::new("full");
    let copy = folder.copy(&content());
    let data = folder.images().join("data");
    fs::create_dir_all(&data).unwrap();
    let partial = fs::File::create(data.join("disk.img.partial")).unwrap();
    partial.set_len(SIZE as u64).unwrap();

    let limited = "trap '' XFSZ; ulimit -f 500; exec \"$@\"";
    let mut command = Command::new("sh");
    command.args(["-c", limited, "sh", PROGRAM]);
    let output = folder.import(&mut command, &copy);

    let expected = "samtis: disk.img: cannot save data: File too large (os error 27)\n";
    assert_eq!(String::from_utf8(output.stderr).unwrap(), expected);
    assert_eq!(output.status.code(), Some(1));
    folder.lines(&copy);
    assert!(folder.data() == content());
}
