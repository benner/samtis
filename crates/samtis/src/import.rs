use std::error::Error;
use std::path::{self, Path};

use samtis_engine::Imported;
use samtis_sftp::Servers;

use crate::progress::{percent_lines, print};
use crate::source::source;

pub(crate) fn import(
    folder: &Path,
    copy: &Path,
    ssh_config: Option<&Path>,
    address: &str,
) -> Result<(), Box<dyn Error>> {
    let ssh_config = ssh_config.map(path::absolute).transpose()?;
    let source = source(address, &mut Servers::new(ssh_config))?;
    let name = source.name.clone();
    let on_progress = percent_lines(&name, "copied");
    let imported = samtis_engine::import(folder, source, copy, on_progress)?;
    let Imported {
        blocks_here,
        blocks_in_image,
        doubtful_blocks,
    } = imported;
    if doubtful_blocks > 0 {
        let text = "blocks have gaps or many zeros and are downloaded again";
        print(&name, &format!("{doubtful_blocks} {text}"));
    }
    let percent = (blocks_here * 100)
        .checked_div(blocks_in_image)
        .unwrap_or(100);
    let text = format!("{percent}% is here, get the rest with samtis serve");
    print(&name, &text);
    Ok(())
}
