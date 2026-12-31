use std::env;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{self, Child, Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant, UNIX_EPOCH};

const PROGRAM: &str = env!("CARGO_BIN_EXE_samtis");

struct TestFolder(PathBuf);

impl TestFolder {
    fn new(test: &str) -> Self {
        let name = format!("samtis-serve-{}-{test}", process::id());
        let path = env::temp_dir().join(name);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn image(&self, name: &str, size: usize) -> (String, Vec<u8>) {
        let path = self.0.join(name);
        let bytes: Vec<u8> = (0..size)
            .map(|position| (position / 7 % 251) as u8)
            .collect();
        fs::write(&path, &bytes).unwrap();
        (format!("file://{}", path.display()), bytes)
    }

    fn images(&self) -> PathBuf {
        self.0.join("images")
    }

    fn mounted(&self, name: &str) -> PathBuf {
        self.images().join("mount").join(name)
    }

    fn command(&self, addresses: &[&str]) -> Command {
        let mut command = Command::new(PROGRAM);
        command.args(["serve", "--keep-free", "0", "--folder"]);
        command.arg(self.images()).args(addresses);
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        command
    }

    fn error(&self, addresses: &[&str]) -> String {
        let output = self.command(addresses).output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        String::from_utf8(output.stderr).unwrap()
    }
}

impl Drop for TestFolder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Program {
    child: Child,
    lines: BufReader<Box<dyn Read>>,
    mount: PathBuf,
}

impl Program {
    fn start(command: &mut Command, mount: PathBuf) -> Self {
        let mut child = command.spawn().unwrap();
        let lines = BufReader::new(Box::new(child.stdout.take().unwrap()) as Box<dyn Read>);
        Self {
            child,
            lines,
            mount,
        }
    }

    fn wait_for(&mut self, end: &str) -> String {
        let mut line = String::new();
        while !line.trim_end().ends_with(end) {
            line.clear();
            let length = self.lines.read_line(&mut line).unwrap();
            assert!(length > 0, "no line ends with {end:?}");
        }
        line
    }

    fn stop(mut self, signal: &str) -> (Option<i32>, String) {
        self.send(signal);
        self.end()
    }

    fn send(&self, signal: &str) {
        let id = self.child.id().to_string();
        let sent = Command::new("kill").arg(signal).arg(id).status().unwrap();
        assert!(sent.success());
    }

    fn end(&mut self) -> (Option<i32>, String) {
        let status = self.child.wait().unwrap();
        let mut errors = String::new();
        let mut stream = self.child.stderr.take().unwrap();
        stream.read_to_string(&mut errors).unwrap();
        (status.code(), errors)
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let mut unmount = Command::new("fusermount3");
        unmount.arg("-u").arg("-z").arg(&self.mount);
        let _: Option<Output> = unmount.output().ok();
    }
}

#[test]
fn images_appear_are_copied_and_disappear_at_the_end() {
    for signal in ["-INT", "-TERM", "-HUP"] {
        let folder = TestFolder::new(&format!("copy{signal}"));
        let (first, content) = folder.image("C.img", 3_000_000);
        let (second, _) = folder.image("D.img", 0);
        let mount = folder.images().join("mount");
        let mut command = folder.command(&[&first, &second]);
        let mut program = Program::start(&mut command, mount.clone());

        let line = program.wait_for("C.img: 0% is here");
        let path = folder.mounted("C.img");
        assert_eq!(line, format!("{}: 0% is here\n", path.display()));
        program.wait_for("D.img: 100% is here");
        assert!(fs::read(path).unwrap() == content);
        assert_eq!(fs::read(folder.mounted("D.img")).unwrap(), []);
        program.wait_for("C.img: 100% is here");

        assert_eq!(program.stop(signal), (Some(0), String::new()));
        assert_eq!(fs::read_dir(&mount).unwrap().count(), 0);

        let mut again = Program::start(&mut command, mount);
        let line = again.wait_for("% is here");
        assert!(line.ends_with("C.img: 100% is here\n"), "{line}");
        assert_eq!(again.stop(signal), (Some(0), String::new()));
    }
}

#[test]
fn root_is_let_in_only_when_asked() {
    for (option, permissions, is_shared) in
        [(None, 0o444, false), (Some("--allow-root"), 0o400, true)]
    {
        let folder = TestFolder::new(&format!("root-{is_shared}"));
        let (address, content) = folder.image("disk.img", 300_000);
        let mount = folder.images().join("mount");
        let mut command = folder.command(&[&address]);
        let mut program = Program::start(command.args(option), mount.clone());
        program.wait_for("% is here");

        let mounts = fs::read_to_string("/proc/mounts").unwrap();
        let mount = mount.to_str().unwrap();
        let line = mounts.lines().find(|line| line.contains(mount)).unwrap();
        let metadata = fs::metadata(folder.mounted("disk.img")).unwrap();
        let folder_metadata = fs::metadata(mount).unwrap();

        assert_eq!(line.contains("allow_other"), is_shared);
        assert_eq!(metadata.mode() & 0o777, permissions);
        assert_eq!(
            folder_metadata.mode() & 0o777,
            permissions | permissions >> 2
        );
        assert!(fs::read(folder.mounted("disk.img")).unwrap() == content);
        assert_eq!(program.stop("-INT"), (Some(0), String::new()));
    }
}

#[test]
fn refused_mount_is_explained() {
    let folder = TestFolder::new("refused");
    let (address, _) = folder.image("disk.img", 100);
    let refuses = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/programs/fusermount3-refuses"
    );
    let expected = [
        (
            "option allow_other only allowed if 'user_allow_other' is set in /etc/fuse.conf",
            "root access needs the line user_allow_other in /etc/fuse.conf",
        ),
        ("too many mounts", "fusermount3: too many mounts"),
    ];

    for (refusal, explanation) in expected {
        let mut command = folder.command(&["--allow-root", &address]);
        command
            .env("FUSERMOUNT_PATH", refuses)
            .env("REFUSAL", refusal);
        let output = command.output().unwrap();

        let mount = folder.images().join("mount");
        let start = format!("samtis: {}: {explanation}\n", mount.display());
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(error.starts_with(&start), "{error}");
        assert_eq!(output.status.code(), Some(1));
    }
}

#[test]
fn killed_program_can_be_started_again() {
    let folder = TestFolder::new("killed");
    let (address, content) = folder.image("disk.img", 3_000_000);
    let other = folder.0.join("other");
    let mut command = folder.command(&["--mount", other.to_str().unwrap(), &address]);
    let mut program = Program::start(&mut command, PathBuf::from("/nowhere"));
    program.wait_for("disk.img: everything is saved");
    drop(program);
    assert!(fs::read_dir(&other).is_err());

    let mut program = Program::start(&mut command, other.clone());
    let line = program.wait_for("% is here");
    assert!(line.ends_with(": 100% is here\n"), "{line}");

    assert!(fs::read(other.join("disk.img")).unwrap() == content);
    assert_eq!(program.stop("-INT"), (Some(0), String::new()));
}

#[test]
fn killed_program_can_be_started_again_while_a_file_is_open() {
    let folder = TestFolder::new("killed-open");
    let (address, content) = folder.image("disk.img", 3_000_000);
    let mount = folder.images().join("mount");
    let mut command = folder.command(&[&address]);
    let mut program = Program::start(&mut command, PathBuf::from("/nowhere"));
    program.wait_for("% is here");
    let _open = File::open(folder.mounted("disk.img")).unwrap();
    drop(program);

    let mut program = Program::start(&mut command, mount);
    program.wait_for("% is here");

    assert!(fs::read(folder.mounted("disk.img")).unwrap() == content);
    assert_eq!(program.stop("-INT"), (Some(0), String::new()));
}

#[test]
fn closed_output_does_not_stop_anything() {
    let folder = TestFolder::new("closed-output");
    let (address, content) = folder.image("disk.img", 30_000_000);
    let mount = folder.images().join("mount");
    let mut command = folder.command(&["--on-line-loss", "wait", &address]);
    let mut program = Program::start(&mut command, mount);
    program.wait_for("disk.img: 0% is here");
    let (closed, _) = io::pipe().unwrap();
    program.lines = BufReader::new(Box::new(closed));

    let is_equal = fs::read(folder.mounted("disk.img")).unwrap() == content;

    assert!(is_equal);
    assert_eq!(program.stop("-INT"), (Some(0), String::new()));
}

#[test]
fn hangup_is_ignored_under_nohup() {
    let folder = TestFolder::new("nohup");
    let (address, _) = folder.image("disk.img", 100);
    let mut command = Command::new("sh");
    command.args(["-c", "trap '' HUP; exec \"$@\"", "sh", PROGRAM, "serve"]);
    command.arg("--folder").arg(folder.images()).arg(&address);
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut program = Program::start(&mut command, folder.images().join("mount"));
    program.wait_for("% is here");

    program.send("-HUP");
    thread::sleep(Duration::from_millis(300));

    assert_eq!(fs::read(folder.mounted("disk.img")).unwrap().len(), 100);
    assert_eq!(program.stop("-INT"), (Some(0), String::new()));
}

#[test]
fn image_over_ssh_survives_ctrl_c_in_a_terminal() {
    let folder = TestFolder::new("ssh");
    let (address, content) = folder.image("disk.img", 5_000_000);
    let address = address.replace("file://", "sftp://server");
    let programs = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/programs");
    let path = format!("{programs}:{}", env::var("PATH").unwrap());
    let mount = folder.images().join("mount");
    let mut command = folder.command(&[&address]);
    command.env("PATH", path).process_group(0);
    let mut program = Program::start(&mut command, mount);
    program.wait_for("disk.img: 100% is here");
    let is_equal = fs::read(folder.mounted("disk.img")).unwrap() == content;

    let group = format!("-{}", program.child.id());
    let sent = Command::new("kill").args(["-INT", "--", &group]).status();
    let mut rest = String::new();
    program.lines.read_to_string(&mut rest).unwrap();

    assert!(is_equal);
    assert!(sent.unwrap().success());
    assert!(!rest.contains("lost"), "{rest}");
    assert_eq!(program.end(), (Some(0), String::new()));
}

#[test]
fn last_words_of_ssh_are_printed_with_the_server_name() {
    let folder = TestFolder::new("refusing-ssh");
    let address = "sftp://server/disk.img";
    let programs = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/programs/refusing");
    let path = format!("{programs}:{}", env::var("PATH").unwrap());

    let output = folder.command(&[address]).env("PATH", path).output();

    let output = output.unwrap();
    let expected = "server: Permission denied (publickey).\n\
                    samtis: sftp://server/disk.img: ssh ended while connecting\n";
    assert_eq!(String::from_utf8(output.stderr).unwrap(), expected);
    assert_eq!(output.status.code(), Some(1));
}

#[test]
fn ssh_takes_its_settings_from_the_given_file() {
    let folder = TestFolder::new("ssh-config");
    let settings = "Host case\nProxyCommand touch used\n";
    fs::write(folder.0.join("settings"), settings).unwrap();
    let start = |file| {
        let mut command = folder.command(&["--ssh-config", file, "sftp://case/disk.img"]);
        let output = command.current_dir(&folder.0).output().unwrap();
        String::from_utf8(output.stderr).unwrap()
    };

    let missing = start("missing");
    let was_used = folder.0.join("used").exists();
    let used = start("settings");

    let path = folder.0.join("missing");
    let expected = format!("open user config file {}", path.display());
    assert!(missing.contains(&expected), "{missing}");
    assert!(!was_used);
    assert!(folder.0.join("used").exists(), "{used}");
}

#[test]
fn unmount_from_outside_ends_the_program() {
    let folder = TestFolder::new("outside");
    let (address, _) = folder.image("disk.img", 100);
    let mount = folder.images().join("mount");
    let mut program = Program::start(&mut folder.command(&[&address]), mount.clone());
    program.wait_for("% is here");

    let unmount = Command::new("fusermount3").arg("-u").arg(mount).status();

    assert!(unmount.unwrap().success());
    assert_eq!(program.end(), (Some(0), String::new()));
}

#[test]
fn stop_waits_until_the_image_is_free() {
    let folder = TestFolder::new("in-use");
    let (address, content) = folder.image("disk.img", 3_000_000);
    let mount = folder.images().join("mount");
    let mut program = Program::start(&mut folder.command(&[&address]), mount);
    program.wait_for("disk.img: everything is saved");
    let file = File::open(folder.mounted("disk.img")).unwrap();

    program.send("-INT");
    program.wait_for("press Ctrl+C again to stop now");
    thread::sleep(Duration::from_millis(1500));
    let is_equal = fs::read(folder.mounted("disk.img")).unwrap() == content;
    drop(file);
    let mut rest = String::new();
    program.lines.read_to_string(&mut rest).unwrap();

    assert!(is_equal);
    assert_eq!(rest, "");
    assert_eq!(program.end(), (Some(0), String::new()));
}

#[test]
fn second_signal_stops_while_the_image_is_in_use() {
    let folder = TestFolder::new("open");
    let (address, _) = folder.image("disk.img", 100);
    let mount = folder.images().join("mount");
    let mut program = Program::start(&mut folder.command(&[&address]), mount.clone());
    program.wait_for("disk.img: 100% is here");
    let _file = File::open(folder.mounted("disk.img")).unwrap();

    program.send("-INT");
    program.wait_for("press Ctrl+C again to stop now");
    let (code, errors) = program.stop("-INT");

    assert_eq!(code, Some(1));
    let start = format!("samtis: {}: Device or resource busy", mount.display());
    assert!(errors.starts_with(&start), "{errors}");
}

#[test]
fn second_signal_ends_a_program_that_hangs() {
    let folder = TestFolder::new("hangs");
    let (address, _) = folder.image("disk.img", 100);
    let mount = folder.images().join("mount");
    let (output, mut full) = io::pipe().unwrap();
    full.write_all(&[b'x'; 65536]).unwrap();
    let mut command = folder.command(&[&address]);
    let child = command.stdout(full).spawn().unwrap();
    let lines = BufReader::new(Box::new(output) as Box<dyn Read>);
    let mut program = Program {
        child,
        lines,
        mount,
    };
    while !folder.mounted("disk.img").exists() {
        thread::sleep(Duration::from_millis(10));
    }

    program.send("-INT");
    thread::sleep(Duration::from_millis(200));
    program.send("-INT");

    let error = "samtis: stopped before everything was saved\n";
    assert_eq!(program.end(), (Some(1), error.to_string()));
}

#[test]
fn stop_works_without_fusermount_in_the_path() {
    let folder = TestFolder::new("no-path");
    let (address, _) = folder.image("disk.img", 100);
    let mount = folder.images().join("mount");
    let mut command = folder.command(&[&address]);
    let mut program = Program::start(command.env("PATH", "/nowhere"), mount);
    program.wait_for("% is here");

    assert_eq!(program.stop("-INT"), (Some(0), String::new()));
}

#[test]
fn failed_disk_stops_only_its_image() {
    let folder = TestFolder::new("failed-disk");
    let (address, _) = folder.image("disk.img", 3_000_000);
    let (small_address, content) = folder.image("small.img", 200_000);
    let mount = folder.images().join("mount");
    let data = folder.images().join("data");
    fs::create_dir_all(&data).unwrap();
    let data = File::create(data.join("disk.img.partial")).unwrap();
    data.set_len(3_000_000).unwrap();

    let limited = "trap '' XFSZ; ulimit -f 1000; exec \"$@\"";
    let mut command = Command::new("sh");
    command.args(["-c", limited, "sh", PROGRAM, "serve", "--keep-free", "0"]);
    command
        .arg("--folder")
        .arg(folder.images())
        .arg(&address)
        .arg(&small_address);
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut program = Program::start(&mut command, mount.clone());

    let line = program.wait_for("until a restart");
    program.wait_for("small.img: 100% is here");
    let small = fs::read(folder.mounted("small.img")).unwrap();
    let failed = fs::read(folder.mounted("disk.img"));
    let (code, errors) = program.stop("-INT");

    let expected = "disk.img: cannot save data: File too large (os error 27); \
                    only saved data can be read until a restart\n";
    assert_eq!(line, expected);
    assert!(small == content);
    assert!(failed.is_err());
    assert_eq!(code, Some(1));
    assert_eq!(errors, format!("samtis: {expected}"));
    assert_eq!(fs::read_dir(mount).unwrap().count(), 0);
}

#[test]
fn changed_original_is_used_only_when_that_is_accepted() {
    let folder = TestFolder::new("changed");
    let (address, content) = folder.image("disk.img", 200_000);
    let mount = folder.images().join("mount");
    let mut program = Program::start(&mut folder.command(&[&address]), mount.clone());
    program.wait_for("everything is saved");
    program.stop("-INT");
    let original = File::options()
        .write(true)
        .open(folder.0.join("disk.img"))
        .unwrap();
    original.set_modified(UNIX_EPOCH).unwrap();

    let refused = folder.error(&[&address]);
    let mut command = folder.command(&["--accept-changed-files", &address]);
    let mut program = Program::start(&mut command, mount);
    program.wait_for("disk.img: 100% is here");
    let accepted = fs::read(folder.mounted("disk.img")).unwrap();

    let expected = "the original was changed: now 200000 bytes from 1970-01-01 00:00:00 UTC, but ";
    assert!(refused.contains(expected), "{refused}");
    assert!(refused.contains("--accept-changed-files"), "{refused}");
    assert!(accepted == content);
    assert_eq!(program.stop("-INT"), (Some(0), String::new()));
}

#[test]
fn background_is_not_faster_than_the_speed_limit() {
    let folder = TestFolder::new("speed-limit");
    let (address, content) = folder.image("disk.img", 2_000_000);
    let mut command = folder.command(&["--speed-limit", "1", &address]);
    let started = Instant::now();
    let mut program = Program::start(&mut command, folder.images().join("mount"));

    program.wait_for("everything is saved");
    let elapsed = started.elapsed();

    assert!(elapsed >= Duration::from_millis(1750), "{elapsed:?}");
    assert!(fs::read(folder.mounted("disk.img")).unwrap() == content);
    assert_eq!(program.stop("-INT"), (Some(0), String::new()));
}

#[test]
fn addresses_can_come_from_a_list() {
    let folder = TestFolder::new("list");
    let [c, d, e] = ["C.img", "D 1.img", "E.img"].map(|name| folder.image(name, 100).0);
    let list = folder.0.join("list");
    let text = format!("\u{feff}# case 7\r\n{c}\r\n\r\n  # later: F.img\n  {d}  ");
    fs::write(&list, text).unwrap();
    let mut command = folder.command(&["--list", list.to_str().unwrap(), &e]);
    let mount = folder.images().join("mount");
    let mut program = Program::start(&mut command, mount.clone());

    program.wait_for("E.img: 0% is here");

    let names = fs::read_dir(mount).unwrap();
    let names = names.map(|entry| entry.unwrap().file_name().into_string().unwrap());
    let mut names: Vec<String> = names.collect();
    names.sort();
    assert_eq!(names, ["C.img", "D 1.img", "E.img"]);
    assert_eq!(program.stop("-INT"), (Some(0), String::new()));
}

#[test]
fn wrong_list_is_explained() {
    let folder = TestFolder::new("wrong-list");
    let list = folder.0.join("list");
    let list = list.to_str().unwrap();
    let error = || folder.error(&["--list", list]);

    let missing = error();
    fs::write(list, "\n# nothing\n").unwrap();
    let empty = error();
    fs::write(
        list,
        "\nfile:///dev/null/a.img\nsftp://me:secret@server/a.img",
    )
    .unwrap();
    let wrong = error();
    fs::write(list, "\n\nsftp://me:secret@server/a.img").unwrap();
    let password = error();

    assert!(
        missing.starts_with(&format!("samtis: {list}: No such file")),
        "{missing}"
    );
    assert_eq!(empty, "samtis: the list has no addresses\n");
    let expected = format!("samtis: {list}: line 2: file:///dev/null/a.img: Not a directory");
    assert!(wrong.starts_with(&expected), "{wrong}");
    let expected = format!("samtis: {list}: line 3: a password in the address is not supported");
    assert!(password.starts_with(&expected), "{password}");
}

#[test]
fn background_waits_when_the_disk_has_too_little_free_space() {
    let folder = TestFolder::new("low-space");
    let (address, content) = folder.image("disk.img", 3_000_000);
    let mount = folder.images().join("mount");
    let mut command = Command::new(PROGRAM);
    let more_than_any_disk = u32::MAX.to_string();
    command.args(["serve", "--keep-free", &more_than_any_disk, "--folder"]);
    command.arg(folder.images()).arg(&address);
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut program = Program::start(&mut command, mount);

    program.wait_for("use a smaller --keep-free");

    assert!(fs::read(folder.mounted("disk.img")).unwrap() == content);
    assert_eq!(program.stop("-INT"), (Some(0), String::new()));
}

#[test]
fn many_images_do_not_run_out_of_open_files() {
    let folder = TestFolder::new("many");
    let images = (0..40).map(|number| folder.image(&format!("{number}.img"), 100).0);
    let addresses: Vec<String> = images.collect();
    let limited = "ulimit -S -n 64; exec \"$@\"";
    let mut command = Command::new("sh");
    command.args(["-c", limited, "sh", PROGRAM, "serve", "--keep-free", "0"]);
    command
        .arg("--folder")
        .arg(folder.images())
        .args(&addresses);
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mount = folder.images().join("mount");
    let mut program = Program::start(&mut command, mount);

    program.wait_for("39.img: everything is saved");

    assert_eq!(program.stop("-INT"), (Some(0), String::new()));
}

#[test]
fn wrong_start_is_explained() {
    let folder = TestFolder::new("errors");
    let (address, _) = folder.image("disk.img", 100);
    let is_a_file = folder.0.join("disk.img");
    let is_a_file = is_a_file.to_str().unwrap();

    let expected = [
        (
            vec!["http://host/a.img"],
            "http://host/a.img: not an address like",
        ),
        (vec!["file://"], "file://: not an address like"),
        (
            vec!["sftp://me:secret@server/a.img"],
            "a password in the address is not supported, use an ssh key",
        ),
        (
            vec!["file:///missing.img"],
            "file:///missing.img: No such file",
        ),
        (vec![address.as_str(); 2], "two images are called"),
        (vec!["--mount", is_a_file, &address], is_a_file),
        (
            vec!["--mount", folder.0.to_str().unwrap(), &address],
            folder.0.to_str().unwrap(),
        ),
    ];

    for (arguments, start) in expected {
        let error = folder.error(&arguments);
        assert!(error.starts_with(&format!("samtis: {start}")), "{error}");
        assert!(!error.contains("secret"), "{error}");
    }
}
