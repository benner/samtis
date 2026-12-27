use std::path::PathBuf;

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(version, about)]
pub(crate) struct Arguments {
    #[command(subcommand)]
    pub(crate) command: Command,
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
            required = true,
            value_name = "ADDRESS",
            help = "sftp://server/path/disk.img or file:///path/disk.img"
        )]
        addresses: Vec<String>,
    },
}
