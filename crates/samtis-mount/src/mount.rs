use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use fuser::{BackgroundSession, Config, MountOption, spawn_mount};
use samtis_engine::Engine;

use crate::access::Access;
use crate::files::Files;

pub struct Mount {
    session: BackgroundSession,
    folder: PathBuf,
}

impl Mount {
    pub fn new(
        engine: Arc<Engine>,
        folder: &Path,
        access: Access,
        at_the_end: impl Fn() + Send + Sync + 'static,
    ) -> io::Result<Self> {
        if fs::read_dir(folder)?.next().is_some() {
            return Err(io::ErrorKind::DirectoryNotEmpty.into());
        }
        let files = Files::new(
            engine,
            &fs::metadata("/proc/self")?,
            access,
            Box::new(at_the_end),
        );
        let mut config = Config::default();
        config.acl = access.who();
        config.mount_options = vec![
            MountOption::RO,
            MountOption::DefaultPermissions,
            MountOption::FSName("samtis".to_string()),
            MountOption::Subtype("samtis".to_string()),
        ];
        let session = spawn_mount(files, folder, &config).map_err(|error| {
            if error.to_string().contains("user_allow_other") {
                io::Error::other("root access needs the line user_allow_other in /etc/fuse.conf")
            } else {
                error
            }
        })?;
        Ok(Self {
            session,
            folder: folder.to_path_buf(),
        })
    }

    pub fn unmount_if_free(&self) -> io::Result<()> {
        let mut command = Command::new("fusermount3");
        command.env("LC_ALL", "C");
        let output = command.args(["-u", "--"]).arg(&self.folder).output()?;
        let error = String::from_utf8_lossy(&output.stderr);
        if output.status.success() {
            Ok(())
        } else if error.trim_end().ends_with(": Device or resource busy") {
            Err(io::ErrorKind::ResourceBusy.into())
        } else {
            Err(io::Error::other(error))
        }
    }

    pub fn unmount(self) -> io::Result<()> {
        self.session.umount_and_join()
    }
}
