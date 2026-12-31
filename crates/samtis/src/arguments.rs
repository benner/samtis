use std::num::NonZeroU32;
use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};
use samtis_engine::OnLineLoss;

const ADDRESS_HELP: &str =
    "sftp://[USER@]SERVER[:PORT]/PATH with %20 for a space, or file:///PATH with the path as it is";
const SSH_CONFIG_HELP: &str =
    "Settings for ssh, used instead of ~/.ssh/config and /etc/ssh/ssh_config";

const IMAGE_NAMES_HELP: &str = "File names of the images, like disk_C.img [default: all]";

#[derive(Parser)]
#[command(version, about)]
pub(crate) struct Arguments {
    #[command(subcommand)]
    pub(crate) command: Command,
}

#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum LineLossChoice {
    #[value(help = "Fails after 60 seconds")]
    Error,
    #[value(help = "Waits until the line is back")]
    Wait,
}

impl From<LineLossChoice> for OnLineLoss {
    fn from(choice: LineLossChoice) -> Self {
        match choice {
            LineLossChoice::Error => Self::Fail,
            LineLossChoice::Wait => Self::Wait,
        }
    }
}

#[derive(Subcommand)]
pub(crate) enum Command {
    #[command(about = "Show images as files and download them in the background")]
    Serve {
        #[arg(long, help = "Keeps the downloaded data")]
        folder: PathBuf,
        #[arg(
            long,
            help = "Empty folder where the images appear [default: FOLDER/mount]"
        )]
        mount: Option<PathBuf>,
        #[arg(
            long,
            help = "Lets root read the images too, for losetup and mount [needs user_allow_other in /etc/fuse.conf]"
        )]
        allow_root: bool,
        #[arg(
            long,
            value_enum,
            default_value_t = LineLossChoice::Error,
            help = "What a read of missing data does while the line is lost"
        )]
        on_line_loss: LineLossChoice,
        #[arg(
            long,
            value_name = "GIB",
            default_value_t = 40,
            help = "Free disk space at which the background download waits"
        )]
        keep_free: u32,
        #[arg(
            long,
            value_name = "MIB",
            help = "Largest speed of the background download per second, for all images together"
        )]
        speed_limit: Option<NonZeroU32>,
        #[arg(
            long,
            help = "Goes on with saved data although the time of the original is different now"
        )]
        accept_changed_files: bool,
        #[arg(
            long,
            value_name = "FILE",
            help = SSH_CONFIG_HELP
        )]
        ssh_config: Option<PathBuf>,
        #[arg(
            long,
            value_name = "FILE",
            help = "Text file with one address per line; empty lines and lines with # are skipped"
        )]
        list: Option<PathBuf>,
        #[arg(
            required_unless_present = "list",
            value_name = "ADDRESS",
            help = ADDRESS_HELP
        )]
        addresses: Vec<String>,
    },
    #[command(about = "Talk to a running samtis serve")]
    Control {
        #[arg(long, help = "The folder of samtis serve")]
        folder: PathBuf,
        #[command(subcommand)]
        command: ControlCommand,
    },
    #[command(about = "Take over a copy that was started with another program")]
    Import {
        #[arg(long, help = "Folder for samtis serve, without data of this image")]
        folder: PathBuf,
        #[arg(
            long,
            value_name = "FILE",
            help = "The copy, complete or only its front part; it is not changed"
        )]
        from: PathBuf,
        #[arg(long, value_name = "FILE", help = SSH_CONFIG_HELP)]
        ssh_config: Option<PathBuf>,
        #[arg(value_name = "ADDRESS", help = ADDRESS_HELP)]
        address: String,
    },
    #[command(about = "Show the checksums of finished images, without the server")]
    Verify {
        #[arg(long, help = "The folder of samtis serve")]
        folder: PathBuf,
        #[arg(
            long,
            value_name = "CHECKSUM",
            help = "SHA-256, SHA-1 or MD5 that the image must have, only with one NAME"
        )]
        expect: Option<String>,
        #[arg(
            required = true,
            value_name = "NAME",
            help = "File name of the image, like disk_C.img"
        )]
        names: Vec<String>,
    },
}

#[derive(Subcommand)]
pub(crate) enum ControlCommand {
    #[command(about = "Show how much of every image is here")]
    Status {
        #[arg(long, help = "Print JSON for scripts, sizes in bytes")]
        json: bool,
    },
    #[command(about = "Pause the background download; reads of your tools go on")]
    Pause {
        #[arg(value_name = "NAME", help = IMAGE_NAMES_HELP)]
        names: Vec<String>,
    },
    #[command(about = "Go on with the background download")]
    Resume {
        #[arg(value_name = "NAME", help = IMAGE_NAMES_HELP)]
        names: Vec<String>,
    },
    #[command(about = "Stop samtis serve, the same as Ctrl+C there")]
    Stop,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_wait_for_the_line_only_when_asked() {
        for (options, expected) in [
            (&[][..], OnLineLoss::Fail),
            (&["--on-line-loss", "error"], OnLineLoss::Fail),
            (&["--on-line-loss", "wait"], OnLineLoss::Wait),
        ] {
            let start = [
                "samtis",
                "serve",
                "--folder",
                "images",
                "sftp://server/disk.img",
            ];
            let arguments = Arguments::parse_from(start.iter().chain(options));

            assert!(matches!(
                arguments.command,
                Command::Serve { on_line_loss, .. } if OnLineLoss::from(on_line_loss) == expected
            ));
        }
    }
}
