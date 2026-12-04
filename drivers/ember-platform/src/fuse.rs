//! A filesystem served from this process through FUSE (feature `fuse`, SPEC `FR-D3`, `FR-X2`).
//!
//! A unit implements [`Filesystem`] (`crate::vfs`: inode numbers, attributes, errno values) and [`mount`]s it
//! at a directory. On Linux this goes through the `fuser` crate and the setuid `fusermount3`
//! helper (Debian / Raspberry Pi OS package `fuse3`); no root is needed when the mount point is
//! owned by this user. Elsewhere [`AVAILABLE`] is false and [`mount`] answers `Unsupported`.
//!
//! Each request is answered from a task on the caller's tokio runtime, so a slow operation
//! blocks neither the FUSE session thread nor other requests. The filesystem should bound
//! every operation, so every request gets an answer (`EIO` / `ETIMEDOUT` at worst) and no
//! process is left in uninterruptible sleep; if this process dies the kernel fails requests
//! with `ENOTCONN`.
//!
//! Written against `fuser` 0.18.0 (`Filesystem` with `&self` methods and `INodeNo` /
//! `FileHandle` newtypes), read from the published crate source; **not compiled**.

use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use tokio::runtime::Handle;

use crate::vfs::Filesystem;

/// Whether [`mount`] can mount on this OS (Linux).
pub const AVAILABLE: bool = crate::os::CURRENT.is_linux();

/// A mounted FUSE session; unmounts when [`Mount::unmount`] is called or it is dropped.
pub struct Mount {
    inner: backend::Session,
}

impl Mount {
    pub fn unmount(self) -> io::Result<()> {
        self.inner.unmount()
    }
}

/// Mount `fs` at `at` (an existing directory owned by this user). `ttl` is the kernel cache
/// lifetime for entries and attributes; requests run on `rt`. `Unsupported` where
/// [`AVAILABLE`] is false.
pub fn mount<F: Filesystem>(fs: Arc<F>, at: &Path, ttl: Duration, rt: Handle) -> io::Result<Mount> {
    backend::mount(fs, at, ttl, rt).map(|inner| Mount { inner })
}

#[cfg(target_os = "linux")]
mod backend {
    use std::ffi::OsStr;
    use std::io;
    use std::path::Path;
    use std::sync::Arc;
    use std::time::{Duration, SystemTime};

    use fuser::{
        Errno, FileAttr, FileHandle, FileType, FopenFlags, Generation, INodeNo, LockOwner,
        OpenFlags, RenameFlags, ReplyAttr, ReplyCreate, ReplyData, ReplyDirectory, ReplyEmpty,
        ReplyEntry, ReplyOpen, ReplyWrite, Request, TimeOrNow, WriteFlags,
    };
    use tokio::runtime::Handle;

    use crate::vfs::{ms_of, time_of, Attr, Filesystem, Kind, SetAttr, SetTime};

    pub struct Session(Option<fuser::BackgroundSession>);

    impl Session {
        pub fn unmount(mut self) -> io::Result<()> {
            match self.0.take() {
                Some(s) => s.umount_and_join(),
                None => Ok(()),
            }
        }
    }

    pub fn mount<F: Filesystem>(
        fs: Arc<F>,
        at: &Path,
        ttl: Duration,
        rt: Handle,
    ) -> io::Result<Session> {
        let mut cfg = fuser::Config::default();
        cfg.mount_options = vec![
            fuser::MountOption::FSName(fs.label()),
            fuser::MountOption::Subtype("ember".into()),
            fuser::MountOption::NoDev,
            fuser::MountOption::NoSuid,
            fuser::MountOption::DefaultPermissions,
        ];
        cfg.n_threads = Some(2);
        let session = fuser::spawn_mount(Adapter::new(fs, rt, ttl), at, &cfg)?;
        Ok(Session(Some(session)))
    }

    /// A [`Filesystem`] as a `fuser` filesystem.
    struct Adapter<F> {
        fs: Arc<F>,
        rt: Handle,
        /// Kernel cache lifetime for entries and attributes (same as the mount's attribute TTL).
        ttl: Duration,
        uid: u32,
        gid: u32,
    }

    impl<F: Filesystem> Adapter<F> {
        fn new(fs: Arc<F>, rt: Handle, ttl: Duration) -> Self {
            // SAFETY: getuid/getgid cannot fail.
            let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
            Adapter {
                fs,
                rt,
                ttl,
                uid,
                gid,
            }
        }

        fn remove(&self, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
            let (fs, name) = (self.fs.clone(), name.to_owned());
            self.rt.spawn(async move {
                match fs.remove(parent.0, &name).await {
                    Ok(()) => reply.ok(),
                    Err(e) => reply.error(Errno::from_i32(e)),
                }
            });
        }
    }

    pub(super) fn file_type(k: Kind) -> FileType {
        match k {
            Kind::Dir => FileType::Directory,
            Kind::Symlink => FileType::Symlink,
            Kind::File => FileType::RegularFile,
        }
    }

    pub(super) fn file_attr(a: &Attr, uid: u32, gid: u32) -> FileAttr {
        FileAttr {
            ino: INodeNo(a.id),
            size: a.size,
            blocks: a.size.div_ceil(512),
            atime: time_of(a.atime_ms),
            mtime: time_of(a.mtime_ms),
            ctime: time_of(a.ctime_ms),
            crtime: time_of(a.ctime_ms),
            kind: file_type(a.kind),
            perm: (a.perm & 0o7777) as u16,
            nlink: a.nlink.max(1),
            uid,
            gid,
            rdev: 0,
            blksize: 4096,
            flags: 0,
        }
    }

    fn set_time(t: Option<TimeOrNow>) -> Option<SetTime> {
        match t? {
            TimeOrNow::Now => Some(SetTime::Now),
            TimeOrNow::SpecificTime(st) => Some(SetTime::UnixMs(ms_of(st))),
        }
    }

    impl<F: Filesystem> fuser::Filesystem for Adapter<F> {
        fn lookup(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEntry) {
            let (fs, ttl, uid, gid, name) = (
                self.fs.clone(),
                self.ttl,
                self.uid,
                self.gid,
                name.to_owned(),
            );
            self.rt.spawn(async move {
                match fs.lookup(parent.0, &name).await {
                    Ok(a) => reply.entry(&ttl, &file_attr(&a, uid, gid), Generation(0)),
                    Err(e) => reply.error(Errno::from_i32(e)),
                }
            });
        }

        fn getattr(&self, _req: &Request, ino: INodeNo, _fh: Option<FileHandle>, reply: ReplyAttr) {
            let (fs, ttl, uid, gid) = (self.fs.clone(), self.ttl, self.uid, self.gid);
            self.rt.spawn(async move {
                match fs.getattr(ino.0).await {
                    Ok(a) => reply.attr(&ttl, &file_attr(&a, uid, gid)),
                    Err(e) => reply.error(Errno::from_i32(e)),
                }
            });
        }

        fn setattr(
            &self,
            _req: &Request,
            ino: INodeNo,
            mode: Option<u32>,
            _uid: Option<u32>,
            _gid: Option<u32>,
            size: Option<u64>,
            atime: Option<TimeOrNow>,
            mtime: Option<TimeOrNow>,
            _ctime: Option<SystemTime>,
            _fh: Option<FileHandle>,
            _crtime: Option<SystemTime>,
            _chgtime: Option<SystemTime>,
            _bkuptime: Option<SystemTime>,
            _flags: Option<fuser::BsdFileFlags>,
            reply: ReplyAttr,
        ) {
            // Ownership changes are ignored (everything is shown as this user's).
            let set = SetAttr {
                perm: mode.map(|m| m & 0o7777),
                size,
                atime: set_time(atime),
                mtime: set_time(mtime),
            };
            let (fs, ttl, uid, gid) = (self.fs.clone(), self.ttl, self.uid, self.gid);
            self.rt.spawn(async move {
                match fs.setattr(ino.0, set).await {
                    Ok(a) => reply.attr(&ttl, &file_attr(&a, uid, gid)),
                    Err(e) => reply.error(Errno::from_i32(e)),
                }
            });
        }

        fn readlink(&self, _req: &Request, ino: INodeNo, reply: ReplyData) {
            let fs = self.fs.clone();
            self.rt.spawn(async move {
                use std::os::unix::ffi::OsStrExt;
                match fs.readlink(ino.0).await {
                    Ok(t) => reply.data(t.as_os_str().as_bytes()),
                    Err(e) => reply.error(Errno::from_i32(e)),
                }
            });
        }

        fn mkdir(
            &self,
            _req: &Request,
            parent: INodeNo,
            name: &OsStr,
            mode: u32,
            umask: u32,
            reply: ReplyEntry,
        ) {
            let (fs, ttl, uid, gid, name) = (
                self.fs.clone(),
                self.ttl,
                self.uid,
                self.gid,
                name.to_owned(),
            );
            self.rt.spawn(async move {
                match fs
                    .mkdir(parent.0, &name, Some(mode & !umask & 0o7777))
                    .await
                {
                    Ok(a) => reply.entry(&ttl, &file_attr(&a, uid, gid), Generation(0)),
                    Err(e) => reply.error(Errno::from_i32(e)),
                }
            });
        }

        fn unlink(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
            self.remove(parent, name, reply);
        }

        fn rmdir(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
            self.remove(parent, name, reply);
        }

        fn symlink(
            &self,
            _req: &Request,
            parent: INodeNo,
            link_name: &OsStr,
            target: &Path,
            reply: ReplyEntry,
        ) {
            let (fs, ttl, uid, gid) = (self.fs.clone(), self.ttl, self.uid, self.gid);
            let (name, target) = (link_name.to_owned(), target.to_owned());
            self.rt.spawn(async move {
                match fs.symlink(parent.0, &name, &target).await {
                    Ok(a) => reply.entry(&ttl, &file_attr(&a, uid, gid), Generation(0)),
                    Err(e) => reply.error(Errno::from_i32(e)),
                }
            });
        }

        fn rename(
            &self,
            _req: &Request,
            parent: INodeNo,
            name: &OsStr,
            newparent: INodeNo,
            newname: &OsStr,
            flags: RenameFlags,
            reply: ReplyEmpty,
        ) {
            if !flags.is_empty() {
                // RENAME_NOREPLACE / RENAME_EXCHANGE are not supported; callers (e.g. `mv -n`)
                // fall back to a plain rename after EINVAL.
                reply.error(Errno::EINVAL);
                return;
            }
            let (fs, name, newname) = (self.fs.clone(), name.to_owned(), newname.to_owned());
            self.rt.spawn(async move {
                match fs.rename(parent.0, &name, newparent.0, &newname).await {
                    Ok(()) => reply.ok(),
                    Err(e) => reply.error(Errno::from_i32(e)),
                }
            });
        }

        fn open(&self, _req: &Request, _ino: INodeNo, _flags: OpenFlags, reply: ReplyOpen) {
            // Stateless: reads and writes go by inode. Do not keep the kernel page cache across
            // opens, so a file changed underneath is re-read (close-to-open, like NFS).
            reply.opened(FileHandle(0), FopenFlags::empty());
        }

        fn read(
            &self,
            _req: &Request,
            ino: INodeNo,
            _fh: FileHandle,
            offset: u64,
            size: u32,
            _flags: OpenFlags,
            _lock_owner: Option<LockOwner>,
            reply: ReplyData,
        ) {
            let fs = self.fs.clone();
            self.rt.spawn(async move {
                match fs.read(ino.0, offset, size).await {
                    Ok(data) => reply.data(&data),
                    Err(e) => reply.error(Errno::from_i32(e)),
                }
            });
        }

        fn write(
            &self,
            _req: &Request,
            ino: INodeNo,
            _fh: FileHandle,
            offset: u64,
            data: &[u8],
            _write_flags: WriteFlags,
            _flags: OpenFlags,
            _lock_owner: Option<LockOwner>,
            reply: ReplyWrite,
        ) {
            let (fs, data) = (self.fs.clone(), data.to_vec());
            self.rt.spawn(async move {
                match fs.write(ino.0, offset, &data).await {
                    Ok(()) => reply.written(data.len() as u32),
                    Err(e) => reply.error(Errno::from_i32(e)),
                }
            });
        }

        fn flush(
            &self,
            _req: &Request,
            _ino: INodeNo,
            _fh: FileHandle,
            _lock_owner: LockOwner,
            reply: ReplyEmpty,
        ) {
            // Writes are already done.
            reply.ok();
        }

        fn fsync(
            &self,
            _req: &Request,
            _ino: INodeNo,
            _fh: FileHandle,
            _datasync: bool,
            reply: ReplyEmpty,
        ) {
            reply.ok();
        }

        fn readdir(
            &self,
            _req: &Request,
            ino: INodeNo,
            _fh: FileHandle,
            offset: u64,
            mut reply: ReplyDirectory,
        ) {
            let fs = self.fs.clone();
            self.rt.spawn(async move {
                match fs.readdir(ino.0).await {
                    Ok(entries) => {
                        // Offsets: 1 = ".", 2 = "..", 3.. = entries; `offset` is the last one seen.
                        let mut all =
                            vec![(OsStr::new(".").to_owned(), ino.0, FileType::Directory)];
                        all.push((OsStr::new("..").to_owned(), ino.0, FileType::Directory));
                        all.extend(
                            entries
                                .into_iter()
                                .map(|(n, a)| (n, a.id, file_type(a.kind))),
                        );
                        for (i, (name, id, kind)) in
                            all.into_iter().enumerate().skip(offset as usize)
                        {
                            if reply.add(INodeNo(id), i as u64 + 1, kind, &name) {
                                break;
                            }
                        }
                        reply.ok();
                    }
                    Err(e) => reply.error(Errno::from_i32(e)),
                }
            });
        }

        fn create(
            &self,
            _req: &Request,
            parent: INodeNo,
            name: &OsStr,
            mode: u32,
            umask: u32,
            flags: i32,
            reply: ReplyCreate,
        ) {
            let exclusive = flags & libc::O_EXCL != 0;
            let mut set = SetAttr {
                perm: Some(mode & !umask & 0o7777),
                ..SetAttr::default()
            };
            if flags & libc::O_TRUNC != 0 {
                set.size = Some(0);
            }
            let (fs, ttl, uid, gid, name) = (
                self.fs.clone(),
                self.ttl,
                self.uid,
                self.gid,
                name.to_owned(),
            );
            self.rt.spawn(async move {
                match fs.create(parent.0, &name, set, exclusive).await {
                    Ok(a) => reply.created(
                        &ttl,
                        &file_attr(&a, uid, gid),
                        Generation(0),
                        FileHandle(0),
                        FopenFlags::empty(),
                    ),
                    Err(e) => reply.error(Errno::from_i32(e)),
                }
            });
        }

        fn statfs(&self, _req: &Request, _ino: INodeNo, reply: fuser::ReplyStatfs) {
            // Unknown capacity: report plenty so tools do not refuse to write.
            reply.statfs(1 << 30, 1 << 29, 1 << 29, 1 << 20, 1 << 19, 4096, 255, 4096);
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod backend {
    use std::io;
    use std::path::Path;
    use std::sync::Arc;
    use std::time::Duration;

    use tokio::runtime::Handle;

    use super::Filesystem;

    pub enum Session {}

    impl Session {
        pub fn unmount(self) -> io::Result<()> {
            match self {}
        }
    }

    pub fn mount<F: Filesystem>(
        _fs: Arc<F>,
        _at: &Path,
        _ttl: Duration,
        _rt: Handle,
    ) -> io::Result<Session> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "FUSE mounts are Linux only",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "linux")]
    use crate::vfs::{time_of, Attr, Kind};

    #[test]
    fn fr_x2_fuse_is_available_on_linux_only() {
        assert_eq!(AVAILABLE, crate::os::CURRENT.is_linux());
    }

    #[tokio::test]
    async fn fr_x2_mount_is_unsupported_where_fuse_is_not_available() {
        if AVAILABLE {
            return; // a real mount needs fusermount3 and is the server's integration test
        }
        let dir = tempfile::tempdir().unwrap();
        let err = mount(
            Arc::new(crate::vfs::Empty),
            dir.path(),
            Duration::from_secs(1),
            Handle::current(),
        )
        .err()
        .expect("no FUSE here");
        assert_eq!(err.kind(), io::ErrorKind::Unsupported);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn fr_x2_attributes_map_to_fuse_with_this_user_and_permission_bits_only() {
        let a = Attr {
            id: 7,
            kind: Kind::Symlink,
            size: 1025,
            perm: 0o100644,
            nlink: 0,
            atime_ms: 1,
            mtime_ms: 2,
            ctime_ms: 3,
        };
        let f = backend::file_attr(&a, 501, 20);
        assert_eq!(f.ino.0, 7);
        assert_eq!(f.blocks, 3);
        assert_eq!(f.perm, 0o644);
        assert_eq!(f.nlink, 1, "never zero links");
        assert_eq!((f.uid, f.gid), (501, 20));
        assert_eq!(f.kind, fuser::FileType::Symlink);
        assert_eq!(f.mtime, time_of(2));
        assert_eq!(backend::file_type(Kind::File), fuser::FileType::RegularFile);
        assert_eq!(backend::file_type(Kind::Dir), fuser::FileType::Directory);
    }
}
