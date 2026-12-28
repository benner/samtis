use std::error::Error;
use std::io::{self, Write};
use std::path::{self, Path};

use samtis_engine::Imported;

use crate::source::source;

pub(crate) fn import(
    folder: &Path,
    copy: &Path,
    ssh_config: Option<&Path>,
    address: &str,
) -> Result<(), Box<dyn Error>> {
    let ssh_config = ssh_config.map(path::absolute).transpose()?;
    let source = source(address, ssh_config)?;
    let name = source.name.clone();
    let print = |text: String| {
        let _ = writeln!(io::stdout(), "{name}: {text}");
    };
    let mut percent = 0;
    let on_progress = |copied: u64, count: u64| {
        let now = copied * 100 / count;
        if now != percent {
            percent = now;
            print(format!("{percent}% is copied"));
        }
    };
    let imported = samtis_engine::import(folder, source, copy, on_progress)?;
    let Imported {
        blocks_here,
        blocks_in_image,
        doubtful_blocks,
    } = imported;
    if doubtful_blocks > 0 {
        print(format!(
            "{doubtful_blocks} blocks have gaps or many zeros and are downloaded again"
        ));
    }
    let percent = (blocks_here * 100)
        .checked_div(blocks_in_image)
        .unwrap_or(100);
    print(format!(
        "{percent}% is here, get the rest with samtis serve"
    ));
    Ok(())
}
