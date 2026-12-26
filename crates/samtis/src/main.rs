mod arguments;
mod report;
mod serve;

use std::process::ExitCode;

use clap::Parser;

use crate::arguments::{Arguments, Command};

fn main() -> ExitCode {
    let Command::Serve {
        folder,
        mount,
        addresses,
    } = Arguments::parse().command;
    let mount = mount.unwrap_or_else(|| folder.join("mount"));
    match serve::serve(&folder, &mount, &addresses) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("samtis: {error}");
            ExitCode::FAILURE
        }
    }
}
