use std::ffi::OsStr;
use std::fs::Metadata;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, SystemTime};

use fuser::{
    Errno, FileAttr, FileHandle, FileType, Filesystem, FopenFlags, Generation, INodeNo,
    KernelConfig, LockOwner, OpenFlags, ReplyAttr, ReplyData, ReplyDirectory, ReplyEntry,
    ReplyOpen, Request,
};
use samtis_core::{BLOCK_SIZE, ImageId};
use samtis_engine::Engine;

use crate::access::Access;

const CACHE_TIME: Duration = Duration::from_secs(3600);
const FIRST_FILE: u64 = 2;
const READS_AHEAD_AT_ONCE: u16 = 1024;
const READ_AHEAD_SIZE: u32 = 128 * 1024;

pub(crate) struct Files {
    engine: Arc<Engine>,
    user: u32,
    group: u32,
    permissions: u16,
    started: SystemTime,
    at_the_end: Box<dyn Fn() + Send + Sync>,
}

impl Files {
    pub(crate) fn new(
        engine: Arc<Engine>,
        folder: &Metadata,
        access: Access,
        at_the_end: Box<dyn Fn() + Send + Sync>,
    ) -> Self {
        Self {
            engine,
            user: folder.uid(),
            group: folder.gid(),
            permissions: access.permissions(),
            started: SystemTime::now(),
            at_the_end,
        }
    }

    fn folder(&self) -> FileAttr {
        let permissions = self.permissions | self.permissions >> 2;
        self.attributes(INodeNo::ROOT, FileType::Directory, permissions, 0)
    }

    fn files(&self) -> impl Iterator<Item = (&str, FileAttr)> {
        self.engine.images().map(|image| {
            let inode = INodeNo(image.id.0 as u64 + FIRST_FILE);
            let file = self.attributes(inode, FileType::RegularFile, self.permissions, image.size);
            (image.name.as_str(), file)
        })
    }

    fn attributes(&self, ino: INodeNo, kind: FileType, perm: u16, size: u64) -> FileAttr {
        FileAttr {
            ino,
            size,
            blocks: size.div_ceil(512),
            atime: self.started,
            mtime: self.started,
            ctime: self.started,
            crtime: self.started,
            kind,
            perm,
            nlink: 1,
            uid: self.user,
            gid: self.group,
            rdev: 0,
            blksize: BLOCK_SIZE as u32,
            flags: 0,
        }
    }
}

impl Filesystem for Files {
    fn init(&mut self, _: &Request, config: &mut KernelConfig) -> io::Result<()> {
        let _ = config.set_max_background(READS_AHEAD_AT_ONCE);
        let _ = config.set_max_readahead(READ_AHEAD_SIZE);
        Ok(())
    }

    fn destroy(&self) {
        (self.at_the_end)();
    }

    fn lookup(&self, _: &Request, _: INodeNo, name: &OsStr, reply: ReplyEntry) {
        match self.files().find(|(file, _)| *file == name) {
            Some((_, file)) => reply.entry(&CACHE_TIME, &file, Generation(0)),
            None => reply.error(Errno::ENOENT),
        }
    }

    fn getattr(&self, _: &Request, inode: INodeNo, _: Option<FileHandle>, reply: ReplyAttr) {
        let file = self.files().find(|(_, file)| file.ino == inode);
        let attributes = file.map_or_else(|| self.folder(), |(_, file)| file);
        reply.attr(&CACHE_TIME, &attributes);
    }

    fn open(&self, _: &Request, _: INodeNo, _: OpenFlags, _: bool, reply: ReplyOpen) {
        reply.opened(FileHandle(0), FopenFlags::FOPEN_KEEP_CACHE);
    }

    fn read(
        &self,
        _: &Request,
        inode: INodeNo,
        _: FileHandle,
        offset: u64,
        size: u32,
        _: OpenFlags,
        _: Option<LockOwner>,
        reply: ReplyData,
    ) {
        let engine = self.engine.clone();
        let _is_started = thread::Builder::new().spawn(move || {
            let image = ImageId((inode.0 - FIRST_FILE) as usize);
            match engine.read(image, offset, size.into()) {
                Ok(bytes) => reply.data(&bytes),
                Err(_) => reply.error(Errno::EIO),
            }
        });
    }

    fn readdir(
        &self,
        _: &Request,
        _: INodeNo,
        _: FileHandle,
        offset: u64,
        mut reply: ReplyDirectory,
    ) {
        let folders = [(".", self.folder()), ("..", self.folder())];
        let entries = folders.into_iter().chain(self.files());
        let _is_full = (1..)
            .zip(entries)
            .skip(offset as usize)
            .any(|(position, (name, file))| reply.add(file.ino, position, file.kind, name));
        reply.ok();
    }
}
