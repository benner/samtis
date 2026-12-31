use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::{self, Child, Command, Output, Stdio};
use std::{env, thread};

use serde_json::Value;

const PROGRAM: &str = env!("CARGO_BIN_EXE_samtis");

struct TestFolder(PathBuf);

impl TestFolder {
    fn new(test: &str) -> Self {
        let name = format!("samtis-control-{}-{test}", process::id());
        let path = env::temp_dir().join(name);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn images(&self) -> PathBuf {
        self.0.join("images")
    }

    fn socket(&self) -> PathBuf {
        self.images().join("data/control.socket")
    }

    fn serve(&self) -> Program {
        let image = self.0.join("disk.img");
        if !image.exists() {
            fs::write(&image, vec![7; 200_000]).unwrap();
        }
        let mut command = Command::new(PROGRAM);
        command.args(["serve", "--keep-free", "0", "--folder"]);
        command.arg(self.images());
        command.arg(format!("file://{}", image.display()));
        let mut child = command.stdout(Stdio::piped()).spawn().unwrap();
        let lines = BufReader::new(child.stdout.take().unwrap());
        Program {
            child,
            lines,
            mount: self.images().join("mount"),
        }
    }

    fn status(&self, options: &[&str]) -> (Option<i32>, String, String) {
        self.control(&[&["status"], options].concat())
    }

    fn control(&self, arguments: &[&str]) -> (Option<i32>, String, String) {
        let mut command = Command::new(PROGRAM);
        command.args(["control", "--folder"]).arg(self.images());
        let output = command.args(arguments).output().unwrap();
        let [text, errors] = [output.stdout, output.stderr].map(String::from_utf8);
        (output.status.code(), text.unwrap(), errors.unwrap())
    }
}

impl Drop for TestFolder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Program {
    child: Child,
    lines: BufReader<process::ChildStdout>,
    mount: PathBuf,
}

impl Program {
    fn wait_for(&mut self, text: &str) {
        let mut line = String::new();
        while !line.contains(text) {
            line.clear();
            assert!(self.lines.read_line(&mut line).unwrap() > 0, "no {text:?}");
        }
    }

    fn stop(&mut self) {
        let id = self.child.id().to_string();
        let sent = Command::new("kill").args(["-INT", &id]).status().unwrap();
        assert!(sent.success());
        assert!(self.child.wait().unwrap().success());
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let mut unmount = Command::new("fusermount3");
        unmount.args(["-u", "-z"]).arg(&self.mount);
        let _: Option<Output> = unmount.output().ok();
    }
}

#[test]
fn status_of_a_running_program_is_shown_and_ends_with_it() {
    let folder = TestFolder::new(&"long".repeat(40));
    let mut program = folder.serve();
    program.wait_for("everything is saved");

    let (code, text, _) = folder.status(&[]);
    let (_, json, _) = folder.status(&["--json"]);
    let mode = fs::metadata(folder.socket()).unwrap().permissions().mode();
    program.stop();
    let after = folder.status(&[]);

    assert_eq!(code, Some(0));
    assert_eq!(
        text,
        "disk.img: 100% is here, 0.0 of 0.0 GiB, everything is saved\n"
    );
    let image = &serde_json::from_str::<Value>(&json).unwrap()["images"][0];
    assert_eq!(image["state"], "complete");
    assert_eq!(image["bytes_saved"], 200_000);
    assert_eq!(mode & 0o777, 0o600);
    let error = format!(
        "samtis: no samtis serve is running with {}\n",
        folder.images().display()
    );
    assert_eq!(after, (Some(1), String::new(), error));
    assert!(!folder.socket().exists());
}

#[test]
fn background_can_be_paused_and_the_program_stopped_from_outside() {
    let folder = TestFolder::new("pause");
    let mut program = folder.serve();
    program.wait_for("everything is saved");

    let unknown = folder.control(&["pause", "disk.img", "other.img"]);
    let paused = folder.control(&["pause"]);
    program.wait_for("disk.img: the background download is paused");
    let status = folder.status(&[]);
    let paused_json = folder.status(&["--json"]);
    let resumed = folder.control(&["resume", "disk.img"]);
    program.wait_for("disk.img: the background download goes on");
    let resumed_json = folder.status(&["--json"]);
    let stopped = folder.control(&["stop"]);

    assert!(program.child.wait().unwrap().success());
    let error = "samtis: no image is called other.img\n";
    assert_eq!(unknown, (Some(1), String::new(), error.to_string()));
    assert_eq!(paused.1, "the background download is paused\n");
    assert!(status.1.ends_with("everything is saved\n"));
    let is_paused = |status: &str| {
        serde_json::from_str::<Value>(status).unwrap()["images"][0]["is_paused"].clone()
    };
    assert_eq!(is_paused(&paused_json.1), true);
    assert_eq!(is_paused(&resumed_json.1), false);
    assert_eq!(resumed.1, "the background download goes on\n");
    let text = "samtis serve stops as soon as nothing uses the images\n";
    assert_eq!(stopped, (Some(0), text.to_string(), String::new()));
}

#[test]
fn socket_of_a_killed_program_is_replaced() {
    let folder = TestFolder::new("killed");
    let mut program = folder.serve();
    program.wait_for("everything is saved");
    drop(program);
    let while_dead = folder.status(&[]);

    let mut again = folder.serve();
    again.wait_for("is here");
    let running = folder.status(&[]);

    assert!(while_dead.2.contains("no samtis serve is running"));
    assert_eq!(running.0, Some(0));
}

#[test]
fn unknown_request_gets_an_error_and_the_program_goes_on() {
    let folder = TestFolder::new("unknown");
    let mut program = folder.serve();
    program.wait_for("is here");
    let mut stream = UnixStream::connect(folder.socket()).unwrap();

    stream.write_all(b"\"dance\"\n").unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();

    assert!(answer.contains("unknown request"), "{answer}");
    assert_eq!(folder.status(&[]).0, Some(0));
    program.stop();
}

#[test]
fn error_of_the_running_program_is_shown() {
    let folder = TestFolder::new("error");
    fs::create_dir_all(folder.images().join("data")).unwrap();
    let listener = UnixListener::bind(folder.socket()).unwrap();
    let answering = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = String::new();
        BufReader::new(&stream).read_line(&mut request).unwrap();
        stream.write_all(b"{\"Err\":\"too old\"}\n").unwrap();
        request
    });

    let (code, _, errors) = folder.status(&[]);

    assert_eq!((code, errors.as_str()), (Some(1), "samtis: too old\n"));
    assert_eq!(answering.join().unwrap(), "\"status\"\n");
}

#[test]
fn folder_that_cannot_be_used_is_named() {
    let folder = TestFolder::new("file");
    fs::create_dir(folder.images()).unwrap();
    fs::write(folder.images().join("data"), "").unwrap();

    let (code, _, errors) = folder.status(&[]);

    assert_eq!(code, Some(1));
    assert!(errors.contains("Not a directory"), "{errors}");
}

#[test]
fn images_are_served_without_a_socket() {
    let folder = TestFolder::new("no-socket");
    fs::create_dir_all(folder.socket()).unwrap();
    let mut program = folder.serve();

    program.wait_for("samtis control does not work");
    program.wait_for("everything is saved");
    program.stop();
}
