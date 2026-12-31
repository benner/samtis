use std::env;
use std::fs::{self, File, Permissions};
use std::os::unix::fs::{FileExt, PermissionsExt};
use std::path::PathBuf;
use std::process::{self, Command, Output};

const PROGRAM: &str = env!("CARGO_BIN_EXE_samtis");
const SIZE: usize = 40_000_000;

struct TestFolder(PathBuf);

impl TestFolder {
    fn new(test: &str) -> Self {
        let name = format!("samtis-verify-{}-{test}", process::id());
        let path = env::temp_dir().join(name);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn import(&self, name: &str, bytes: &[u8], length: usize) {
        let source = self.0.join(name);
        let copy = self.0.join("copy");
        fs::write(&source, bytes).unwrap();
        fs::write(&copy, &bytes[..length]).unwrap();
        let mut command = Command::new(PROGRAM);
        command.args(["import", "--folder"]).arg(self.images());
        command.arg("--from").arg(copy);
        command.arg(format!("file://{}", source.display()));
        assert!(command.output().unwrap().status.success());
    }

    fn images(&self) -> PathBuf {
        self.0.join("images")
    }

    fn verify(&self, arguments: &[&str]) -> Output {
        let mut command = Command::new(PROGRAM);
        command.args(["verify", "--folder"]).arg(self.images());
        command.args(arguments).output().unwrap()
    }

    fn lines(&self, arguments: &[&str]) -> Vec<String> {
        let output = self.verify(arguments);
        assert!(output.status.success(), "{output:?}");
        let text = String::from_utf8(output.stdout).unwrap();
        text.lines().map(str::to_string).collect()
    }

    fn error(&self, arguments: &[&str]) -> String {
        let output = self.verify(arguments);
        assert_eq!(output.status.code(), Some(1));
        String::from_utf8(output.stderr).unwrap()
    }

    fn checksum(&self, program: &str, name: &str) -> String {
        let output = Command::new(program).arg(self.0.join(name)).output();
        let text = String::from_utf8(output.unwrap().stdout).unwrap();
        text.split(' ').next().unwrap().to_string()
    }
}

impl Drop for TestFolder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn content(size: usize) -> Vec<u8> {
    let byte = |position| (position / 7 % 251 + 1) as u8;
    (0..size).map(byte).collect()
}

#[test]
fn checksums_are_the_same_as_those_of_other_programs() {
    let folder = TestFolder::new("same");
    folder.import("disk.img", &content(SIZE), SIZE);
    folder.import("empty.img", &[], 0);

    let lines = folder.lines(&["disk.img", "empty.img"]);

    let sums = |name| {
        [
            ("SHA-256", "sha256sum"),
            ("SHA-1  ", "sha1sum"),
            ("MD5    ", "md5sum"),
        ]
        .map(|(kind, program)| format!("{name}: {kind} {}", folder.checksum(program, name)))
    };
    let progress = [41, 83, 100].map(|percent| format!("disk.img: {percent}% is checked"));
    let expected = [progress, sums("disk.img"), sums("empty.img")].concat();
    assert_eq!(lines, expected);
}

#[test]
fn expected_checksum_of_every_kind_is_compared() {
    let folder = TestFolder::new("expect");
    folder.import("disk.img", &content(SIZE), SIZE);

    for (kind, program) in [
        ("SHA-256", "sha256sum"),
        ("SHA-1", "sha1sum"),
        ("MD5", "md5sum"),
    ] {
        let right = folder.checksum(program, "disk.img").to_uppercase();
        let lines = folder.lines(&["--expect", &right, "disk.img"]);
        let expected = format!("disk.img: {kind} is as expected");
        assert_eq!(lines[6..], [expected]);

        let wrong = "0".repeat(right.len());
        let error = folder.error(&["--expect", &wrong, "disk.img"]);
        let expected = format!("samtis: disk.img: {kind} differs, expected is {wrong}\n");
        assert_eq!(error, expected);
    }
}

#[test]
fn one_changed_byte_in_the_saved_data_is_found() {
    let folder = TestFolder::new("changed");
    folder.import("disk.img", &content(SIZE), SIZE);
    let right = folder.checksum("sha256sum", "disk.img");
    let data = folder.images().join("data/disk.img");
    fs::set_permissions(&data, Permissions::from_mode(0o600)).unwrap();
    let data = File::options().write(true).open(data).unwrap();
    data.write_all_at(&[0], SIZE as u64 - 1).unwrap();

    let error = folder.error(&["--expect", &right, "disk.img"]);

    assert!(error.contains("SHA-256 differs"), "{error}");
}

#[test]
fn unfinished_and_unknown_images_are_refused() {
    let folder = TestFolder::new("refused");
    let missing = folder.error(&["disk.img"]);
    folder.import("whole.img", &content(SIZE), SIZE);
    folder.import("half.img", &content(SIZE), SIZE / 2);

    let output = folder.verify(&["whole.img", "half.img"]);
    let half = String::from_utf8(output.stderr).unwrap();
    let unknown = folder.error(&["other.img"]);

    assert!(missing.contains("images/data"), "{missing}");
    let expected = "samtis: half.img: 306 of 611 blocks are missing, \
                    get them with samtis serve first\n";
    assert_eq!(half, expected);
    assert_eq!(output.stdout, []);
    let expected = "samtis: the folder has no data of \"other.img\"\n";
    assert_eq!(unknown, expected);
}

#[test]
fn wrong_expectations_are_explained() {
    let folder = TestFolder::new("expectations");
    let wrong_digit = "g".repeat(32);
    for expected in ["abc", &wrong_digit] {
        let error = folder.error(&["--expect", expected, "disk.img"]);
        let text = "not a SHA-256, SHA-1 or MD5 checksum";
        assert_eq!(error, format!("samtis: {expected}: {text}\n"));
    }

    let two_names = folder.error(&["--expect", &"0".repeat(40), "a.img", "b.img"]);
    assert_eq!(two_names, "samtis: --expect works with one name only\n");
}
