use std::io::{self, ErrorKind};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::thread;
use std::time::Duration;

use rustix::process::{Pid, Signal, kill_process_group};

use crate::address::ServerAddress;
use crate::connection::Connection;
use crate::messages::forward;

const CONNECT_TIME_LIMIT: Duration = Duration::from_secs(60);
const LAST_MESSAGE_TIME_LIMIT: Duration = Duration::from_secs(1);
const OPTIONS: [&str; 12] = [
    "BatchMode=yes",
    "ClearAllForwardings=yes",
    "ConnectTimeout=15",
    "ControlMaster=no",
    "ControlPath=none",
    "ForwardAgent=no",
    "ForwardX11=no",
    "PermitLocalCommand=no",
    "RemoteCommand=none",
    "RequestTTY=no",
    "ServerAliveCountMax=3",
    "ServerAliveInterval=5",
];

#[derive(Default)]
struct LastConnection {
    connection: Weak<Connection>,
    error: Option<io::Error>,
}

pub(crate) struct Server {
    pub(crate) address: ServerAddress,
    pub(crate) program: Vec<String>,
    config: Option<PathBuf>,
    last: Mutex<LastConnection>,
    failures: AtomicU64,
}

impl Server {
    pub(crate) fn new(address: ServerAddress, config: Option<PathBuf>) -> Self {
        Self {
            address,
            program: vec!["ssh".to_string()],
            config,
            last: Mutex::default(),
            failures: AtomicU64::new(0),
        }
    }

    pub(crate) fn connection(&self) -> io::Result<Arc<Connection>> {
        let failures = self.failures.load(Ordering::SeqCst);
        self.connection_after(failures)
    }

    pub(crate) fn connection_after(&self, failures: u64) -> io::Result<Arc<Connection>> {
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(connection) = last.connection.upgrade()
            && !connection.has_ended()
        {
            return Ok(connection);
        }
        if self.failures.load(Ordering::SeqCst) != failures
            && let Some(error) = &last.error
        {
            return Err(io::Error::new(error.kind(), error.to_string()));
        }
        let connected = self.connect();
        match &connected {
            Ok(connection) => last.connection = Arc::downgrade(connection),
            Err(error) => {
                last.error = Some(io::Error::new(error.kind(), error.to_string()));
                self.failures.fetch_add(1, Ordering::SeqCst);
            }
        }
        connected
    }

    pub(crate) fn command(&self) -> Command {
        let mut command = Command::new(&self.program[0]);
        command.args(&self.program[1..]);
        command.env("SSH_ASKPASS", "false");
        command.env("SSH_ASKPASS_REQUIRE", "force");
        if let Some(config) = &self.config {
            command.arg("-F").arg(config);
        }
        for option in OPTIONS {
            command.args(["-o", option]);
        }
        if let Some(user) = &self.address.user {
            command.args(["-l", user]);
        }
        if let Some(port) = self.address.port {
            command.args(["-p", &port.to_string()]);
        }
        command.args(["-s", "--", &self.address.host, "sftp"]);
        command
    }

    pub(crate) fn connect(&self) -> io::Result<Arc<Connection>> {
        let mut process = self
            .command()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn()
            .map_err(|error| {
                io::Error::new(error.kind(), format!("{}: {error}", self.program[0]))
            })?;
        let output = process.stdin.take().ok_or(ErrorKind::BrokenPipe)?;
        let input = process.stdout.take().ok_or(ErrorKind::BrokenPipe)?;
        let errors = process.stderr.take().ok_or(ErrorKind::BrokenPipe)?;
        let name = self.address.to_string();
        let (ended, messages_ended) = channel();
        thread::spawn(move || {
            forward(&name, errors, &mut io::stderr());
            let _ = ended.send(());
        });
        let process = Process {
            child: process,
            messages_ended,
        };
        Connection::open(
            Box::new(input),
            Box::new(output),
            Box::new(process),
            CONNECT_TIME_LIMIT,
        )
    }
}

struct Process {
    child: Child,
    messages_ended: Receiver<()>,
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = kill_process_group(Pid::from_child(&self.child), Signal::KILL);
        let _ = self.child.wait();
        let _ = self.messages_ended.recv_timeout(LAST_MESSAGE_TIME_LIMIT);
    }
}
