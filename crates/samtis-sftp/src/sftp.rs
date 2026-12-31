use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use samtis_engine::{Answers, FirstSize, Line, Source};

use crate::address::Address;
use crate::connection::{Connection, OpenedFile};
use crate::server::Server;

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
            first_size: FirstSize::default(),
        })
    }
}

pub struct Sftp {
    text: String,
    pub(crate) server: Arc<Server>,
    path: String,
    name: String,
    opened: Mutex<Option<OpenedFile>>,
    first_size: FirstSize,
}

impl Sftp {
    pub fn file_name(&self) -> &str {
        &self.name
    }

    fn open_on(&self, connection: &Arc<Connection>) -> io::Result<OpenedFile> {
        let file = connection.open_file(&self.path)?;
        self.first_size.check(file.size())?;
        Ok(file)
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

    fn size(&self) -> io::Result<u64> {
        let file = self.open_on(&self.server.connection()?)?;
        let size = file.size();
        let opened = self.opened.lock();
        *opened.unwrap_or_else(PoisonError::into_inner) = Some(file);
        Ok(size)
    }

    fn connect(&self, answers: Answers) -> io::Result<Box<dyn Line>> {
        let file = match self.take_opened() {
            Some(file) => file,
            None => self
                .open_on(&self.server.connection()?)
                .map_err(|error| io::Error::new(error.kind(), format!("{}: {error}", self.name)))?,
        };
        file.start(answers);
        Ok(Box::new(file))
    }
}
