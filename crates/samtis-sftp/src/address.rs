use std::fmt::{self, Display, Formatter};

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ServerAddress {
    pub(crate) user: Option<String>,
    pub(crate) host: String,
    pub(crate) port: Option<u16>,
}

impl Display for ServerAddress {
    fn fmt(&self, formatter: &mut Formatter) -> fmt::Result {
        if let Some(user) = &self.user {
            write!(formatter, "{user}@")?;
        }
        match self.port {
            Some(port) if self.host.contains(':') => write!(formatter, "[{}]:{port}", self.host),
            Some(port) => write!(formatter, "{}:{port}", self.host),
            None => write!(formatter, "{}", self.host),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Address {
    pub(crate) server: ServerAddress,
    pub(crate) path: String,
}

impl Address {
    pub(crate) fn parse(address: &str) -> Option<Self> {
        let (server, path) = address.strip_prefix("sftp://")?.split_once('/')?;
        let (user, server) = match server.rsplit_once('@') {
            Some((user, server)) => (Some(decode(user)?), server),
            None => (None, server),
        };
        let (host, port) = match server.strip_prefix('[') {
            Some(server) => {
                let (host, port) = server.split_once(']')?;
                (
                    host,
                    port.strip_prefix(':').or(port.is_empty().then_some("")),
                )
            }
            None => server
                .split_once(':')
                .map_or((server, Some("")), |(host, port)| (host, Some(port))),
        };
        let port = match port? {
            "" => None,
            port => Some(port.parse().ok()?),
        };
        let is_name = |name: &str| !name.is_empty() && !name.starts_with('-');
        let is_user = |user: &str| is_name(user) && !user.contains(':');
        let is_valid = is_name(host) && user.as_deref().is_none_or(is_user);
        is_valid.then_some(Self {
            server: ServerAddress {
                user,
                host: host.to_string(),
                port,
            },
            path: format!("/{}", decode(path)?),
        })
    }
}

pub fn has_password(address: &str) -> bool {
    let Some(rest) = address.strip_prefix("sftp://") else {
        return false;
    };
    let server = rest.split_once('/').map_or(rest, |(server, _)| server);
    let hides_a_colon = |text: &str| text.to_ascii_lowercase().contains("%3a");
    match server.rsplit_once('@') {
        Some((user, _)) => user.contains(':') || hides_a_colon(user),
        None => {
            let has_wrong_port = server.contains(':') && Address::parse(address).is_none();
            rest.contains('@') && (has_wrong_port || hides_a_colon(server))
        }
    }
}

fn decode(text: &str) -> Option<String> {
    let mut bytes = Vec::new();
    let mut rest = text.as_bytes();
    while let Some((&byte, after)) = rest.split_first() {
        rest = after;
        if byte == b'%' {
            let digits = std::str::from_utf8(rest.get(..2)?).ok()?;
            let is_number = digits.bytes().all(|digit| digit.is_ascii_hexdigit());
            let decoded = u8::from_str_radix(digits, 16).ok();
            bytes.push(decoded.filter(|&byte| is_number && byte != 0)?);
            rest = &rest[2..];
        } else {
            bytes.push(byte);
        }
    }
    String::from_utf8(bytes).ok()
}
