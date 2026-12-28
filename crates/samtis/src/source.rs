use std::path::{Path, PathBuf};

use samtis_engine::{LocalFile, NamedSource};
use samtis_sftp::{Sftp, has_password};

pub(crate) fn source(address: &str, ssh_config: Option<PathBuf>) -> Result<NamedSource, String> {
    if has_password(address) {
        return Err("a password in the address is not supported, use an ssh key".to_string());
    }
    if let Some(source) = Sftp::new(address) {
        return Ok(NamedSource {
            name: source.file_name().to_string(),
            source: Box::new(source.with_config(ssh_config)),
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
