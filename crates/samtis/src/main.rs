mod arguments;
mod control;
mod import;
mod progress;
mod report;
mod serve;
mod source;
mod speed;
mod status;
mod verify;

use std::error::Error;
use std::io::{self, Write};
use std::num::NonZeroU64;
use std::process::ExitCode;
use std::time::Duration;

use clap::Parser;
use samtis_engine::Settings;
use samtis_mount::Access;

use crate::arguments::{Arguments, Command};

const PAUSE_BETWEEN_CHECKS: Duration = Duration::from_secs(60);
const MEBIBYTE: NonZeroU64 = NonZeroU64::new(1024 * 1024).unwrap();
const GIBIBYTE: u64 = 1024 * 1024 * 1024;

fn main() -> ExitCode {
    match run(Arguments::parse().command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let _ = writeln!(io::stderr(), "samtis: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(command: Command) -> Result<(), Box<dyn Error>> {
    match command {
        Command::Serve {
            folder,
            mount,
            allow_root,
            on_line_loss,
            keep_free,
            speed_limit,
            accept_changed_files,
            ssh_config,
            list,
            addresses,
        } => {
            let mount = mount.unwrap_or_else(|| folder.join("mount"));
            let access = if allow_root {
                Access::OwnerAndRoot
            } else {
                Access::Owner
            };
            let settings = Settings {
                on_line_loss: on_line_loss.into(),
                keep_free: u64::from(keep_free) * GIBIBYTE,
                speed_limit: speed_limit
                    .map(|limit| NonZeroU64::from(limit).saturating_mul(MEBIBYTE)),
                accept_changed_files,
                pause_between_checks: PAUSE_BETWEEN_CHECKS,
            };
            serve::serve(
                &folder,
                &mount,
                access,
                settings,
                ssh_config.as_deref(),
                list.as_deref(),
                &addresses,
            )
        }
        Command::Control { folder, command } => control::control(&folder, command),
        Command::Import {
            folder,
            from,
            ssh_config,
            address,
        } => import::import(&folder, &from, ssh_config.as_deref(), &address),
        Command::Verify {
            folder,
            expect,
            names,
        } => verify::verify(&folder, &names, expect.as_deref()),
    }
}
