mod arguments;
mod report;
mod serve;

use std::io::{self, Write};
use std::process::ExitCode;

use clap::Parser;
use samtis_mount::Access;

use crate::arguments::{Arguments, Command};

fn main() -> ExitCode {
    let Command::Serve {
        folder,
        mount,
        allow_root,
        on_line_loss,
        addresses,
    } = Arguments::parse().command;
    let mount = mount.unwrap_or_else(|| folder.join("mount"));
    let access = if allow_root {
        Access::OwnerAndRoot
    } else {
        Access::Owner
    };
    match serve::serve(&folder, &mount, access, on_line_loss.into(), &addresses) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let _ = writeln!(io::stderr(), "samtis: {error}");
            ExitCode::FAILURE
        }
    }
}
