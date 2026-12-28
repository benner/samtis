use std::io::{self, ErrorKind};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use rustix::process::{Pid, Signal, kill_process_group};
use samtis_engine::{Answers, FirstSize, Line, Source};

use crate::address::Address;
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

pub struct Sftp {
    text: String,
    address: Address,
    name: String,
    pub(crate) program: Vec<String>,
    config: Option<PathBuf>,
    opened: Mutex<Option<Connection>>,
    first_size: FirstSize,
}

impl Sftp {
    pub fn new(address: &str) -> Option<Self> {
        let text = address.to_string();
        let address = Address::parse(address)?;
        let name = address.file_name()?.to_string();
        Some(Self {
            text,
            address,
            name,
            program: vec!["ssh".to_string()],
            config: None,
            opened: Mutex::default(),
            first_size: FirstSize::default(),
        })
    }

    pub fn with_config(self, config: Option<PathBuf>) -> Self {
        Self { config, ..self }
    }

    pub fn file_name(&self) -> &str {
        &self.name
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

    fn open(&self) -> io::Result<Connection> {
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
        let name = self.name.clone();
        let (ended, messages_ended) = channel();
        thread::spawn(move || {
            forward(&name, errors, &mut io::stderr());
            let _ = ended.send(());
        });
        let connection = Connection::open(
            Box::new(input),
            Box::new(output),
            Box::new(Process {
                child: process,
                messages_ended,
            }),
            &self.address.path,
            CONNECT_TIME_LIMIT,
        )?;
        self.first_size.check(connection.size())?;
        Ok(connection)
    }

    fn take_opened(&self) -> Option<Connection> {
        let opened = self.opened.lock();
        opened.unwrap_or_else(PoisonError::into_inner).take()
    }
}

impl Source for Sftp {
    fn address(&self) -> String {
        self.text.clone()
    }

    fn size(&self) -> io::Result<u64> {
        let connection = self.open()?;
        let size = connection.size();
        let opened = self.opened.lock();
        *opened.unwrap_or_else(PoisonError::into_inner) = Some(connection);
        Ok(size)
    }

    fn connect(&self, answers: Answers) -> io::Result<Box<dyn Line>> {
        let connection = self.take_opened().map_or_else(|| self.open(), Ok)?;
        connection.start(answers);
        Ok(Box::new(connection))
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
