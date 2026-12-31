use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use samtis_engine::{Answers, FileState, Line, Source};

use crate::address::Address;
use crate::connection::{Connection, OpenedFile};
use crate::server::Server;
use crate::suspicion::Suspicion;

pub struct Servers {
    config: Option<PathBuf>,
    pub(crate) known: Vec<Arc<Server>>,
}

impl Servers {
    pub fn new(config: Option<PathBuf>) -> Self {
        let known = Vec::new();
        Self { config, known }
    }

    pub fn file(&mut self, address: &str) -> Option<Sftp> {
        let text = address.to_string();
        let Address { server, path } = Address::parse(address)?;
        let name = path.rsplit('/').next()?.to_string();
        if matches!(name.as_str(), "" | "." | "..") {
            return None;
        }
        let known = self.known.iter().find(|known| known.address == server);
        let server = known.cloned().unwrap_or_else(|| {
            let new = Arc::new(Server::new(server, self.config.clone()));
            self.known.push(new.clone());
            new
        });
        Some(Sftp {
            text,
            server,
            path,
            name,
            opened: Mutex::default(),
            was_connected: AtomicBool::new(false),
            suspicion: Suspicion::default(),
        })
    }
}

pub struct Sftp {
    text: String,
    pub(crate) server: Arc<Server>,
    path: String,
    name: String,
    pub(crate) opened: Mutex<Option<OpenedFile>>,
    pub(crate) was_connected: AtomicBool,
    pub(crate) suspicion: Suspicion,
}

impl Sftp {
    pub fn file_name(&self) -> &str {
        &self.name
    }

    fn open_on(&self, connection: &Arc<Connection>) -> io::Result<OpenedFile> {
        connection.open_file(&self.path)
    }

    fn take_opened(&self) -> Option<OpenedFile> {
        let opened = self.opened.lock();
        opened.unwrap_or_else(PoisonError::into_inner).take()
    }
}

impl Source for Sftp {
    fn address(&self) -> String {
        self.text.clone()
    }

    fn line_name(&self) -> String {
        self.server.address.to_string()
    }

    fn state(&self) -> io::Result<FileState> {
        let file = self.open_on(&self.server.connection()?)?;
        let state = file.state();
        if !self.was_connected.load(Ordering::SeqCst) {
            let opened = self.opened.lock();
            *opened.unwrap_or_else(PoisonError::into_inner) = Some(file);
        }
        Ok(state)
    }

    fn connect(&self, answers: Answers) -> io::Result<Box<dyn Line>> {
        self.was_connected.store(true, Ordering::SeqCst);
        let file = match self.take_opened() {
            Some(file) => file,
            None => {
                let of_file = |error: io::Error| {
                    io::Error::new(error.kind(), format!("{}: {error}", self.name))
                };
                let connection = if self.suspicion.needs_own_connection() {
                    self.server.connect().map_err(of_file)?
                } else {
                    self.server.connection()?
                };
                self.open_on(&connection).map_err(of_file)?
            }
        };
        file.start(answers, self.suspicion.clone());
        Ok(Box::new(file))
    }
}
