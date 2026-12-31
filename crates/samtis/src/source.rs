use std::fs;
use std::path::Path;

use samtis_engine::{LocalFile, NamedSource};
use samtis_sftp::{Servers, has_password};

pub(crate) fn sources(
    list: Option<&Path>,
    addresses: &[String],
    servers: &mut Servers,
) -> Result<Vec<NamedSource>, String> {
    let mut sources = Vec::new();
    if let Some(list) = list {
        let place = list.display();
        let text = fs::read_to_string(list).map_err(|error| format!("{place}: {error}"))?;
        let lines = text.trim_start_matches('\u{feff}').lines().zip(1..);
        let lines = lines.map(|(line, number)| (line.trim(), number));
        for (line, number) in lines.filter(|(line, _)| !line.is_empty() && !line.starts_with('#')) {
            let source = source(line, servers);
            sources.push(source.map_err(|error| format!("{place}: line {number}: {error}"))?);
        }
    }
    for address in addresses {
        sources.push(source(address, servers)?);
    }
    if sources.is_empty() {
        return Err("the list has no addresses".to_string());
    }
    Ok(sources)
}

pub(crate) fn source(address: &str, servers: &mut Servers) -> Result<NamedSource, String> {
    if has_password(address) {
        return Err("a password in the address is not supported, use an ssh key".to_string());
    }
    if let Some(source) = servers.file(address) {
        return Ok(NamedSource {
            name: source.file_name().to_string(),
            source: Box::new(source),
        });
    }
    let path = address.strip_prefix("file://").map(Path::new);
    let Some((path, name)) = path.and_then(|path| Some((path, path.file_name()?.to_str()?))) else {
        return Err(format!(
            "{address}: not an address like sftp://server/path/disk.img or file:///path/disk.img"
        ));
    };
    let source = LocalFile::new(path).map_err(|error| format!("{address}: {error}"))?;
    Ok(NamedSource {
        name: name.to_string(),
        source: Box::new(source),
    })
}
