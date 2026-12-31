use std::error::Error;
use std::fs::{self, File, Permissions};
use std::io::{self, BufRead, BufReader, ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use samtis_store::CONTROL_SOCKET;
use serde::{Deserialize, Serialize};

use crate::arguments::ControlCommand;
use crate::progress::print_line;
use crate::status::Status;

const TIME_LIMIT: Duration = Duration::from_secs(5);
const LONGEST_REQUEST: u64 = 4096;

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Request {
    Status,
    Pause(Vec<String>),
    Resume(Vec<String>),
    Stop,
}

struct SocketPath {
    _folder: File,
    path: PathBuf,
}

impl SocketPath {
    fn new(folder: &Path) -> io::Result<Self> {
        let folder = File::open(folder.join("data"))?;
        let number = folder.as_raw_fd();
        let path = PathBuf::from(format!("/proc/self/fd/{number}/{CONTROL_SOCKET}"));
        Ok(Self {
            _folder: folder,
            path,
        })
    }
}

pub(crate) struct Control(SocketPath);

impl Control {
    pub(crate) fn listen(
        folder: &Path,
        answer: impl Fn(Request) -> Result<Status, String> + Send + 'static,
    ) -> io::Result<Self> {
        let socket = SocketPath::new(folder)?;
        let _ = fs::remove_file(&socket.path);
        let listener = UnixListener::bind(&socket.path)?;
        let control = Self(socket);
        fs::set_permissions(&control.0.path, Permissions::from_mode(0o600))?;
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let _ = reply(&stream, &answer);
            }
        });
        Ok(control)
    }
}

impl Drop for Control {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0.path);
    }
}

fn reply(
    mut stream: &UnixStream,
    answer: impl Fn(Request) -> Result<Status, String>,
) -> io::Result<()> {
    stream.set_read_timeout(Some(TIME_LIMIT))?;
    stream.set_write_timeout(Some(TIME_LIMIT))?;
    let mut line = String::new();
    BufReader::new(stream.take(LONGEST_REQUEST)).read_line(&mut line)?;
    let request = serde_json::from_str(&line);
    let request = request.map_err(|error| format!("unknown request: {error}"));
    let result = request.and_then(answer);
    let mut bytes = serde_json::to_vec(&result)?;
    bytes.push(b'\n');
    stream.write_all(&bytes)
}

fn ask(folder: &Path, request: &Request) -> Result<Status, Box<dyn Error>> {
    let connected = SocketPath::new(folder).and_then(|socket| UnixStream::connect(&socket.path));
    let mut stream = connected.map_err(|error| match error.kind() {
        ErrorKind::NotFound | ErrorKind::ConnectionRefused => {
            format!("no samtis serve is running with {}", folder.display())
        }
        _ => format!("{}: {error}", folder.display()),
    })?;
    stream.set_read_timeout(Some(TIME_LIMIT))?;
    let mut line = serde_json::to_vec(request)?;
    line.push(b'\n');
    stream.write_all(&line)?;
    let mut answer = String::new();
    stream.read_to_string(&mut answer)?;
    let result: Result<Status, String> = serde_json::from_str(&answer)?;
    Ok(result?)
}

pub(crate) fn control(folder: &Path, command: ControlCommand) -> Result<(), Box<dyn Error>> {
    match command {
        ControlCommand::Status { json } => {
            let status = ask(folder, &Request::Status)?;
            if json {
                print_line(&serde_json::to_string_pretty(&status)?);
            } else {
                status.lines().iter().for_each(|line| print_line(line));
            }
        }
        ControlCommand::Pause { names } => {
            ask(folder, &Request::Pause(names))?;
            print_line("the background download is paused");
        }
        ControlCommand::Resume { names } => {
            ask(folder, &Request::Resume(names))?;
            print_line("the background download goes on");
        }
        ControlCommand::Stop => {
            ask(folder, &Request::Stop)?;
            print_line("samtis serve stops as soon as nothing uses the images");
        }
    }
    Ok(())
}
