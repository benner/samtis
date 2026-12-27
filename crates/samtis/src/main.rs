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
        addresses,
    } = Arguments::parse().command;
    let mount = mount.unwrap_or_else(|| folder.join("mount"));
    match serve::serve(&folder, &mount, Access::Owner, &addresses) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let _ = writeln!(io::stderr(), "samtis: {error}");
            ExitCode::FAILURE
        }
    }
}
