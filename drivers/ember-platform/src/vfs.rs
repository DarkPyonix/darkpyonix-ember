//! A filesystem this process serves to the OS (SPEC `FR-X2`, `FR-X8`): the operations a unit
//! implements once, and each OS front end of the driver ([`crate::projfs`] on Windows) puts into
//! the kernel.
//!
//! Inodes are numbers the filesystem hands out; [`ROOT`] is the root directory. Reads and writes
//! go by inode (no open file state). A failed operation answers an errno value (`libc::ENOENT`
//! and so on), which each front end turns into what its OS expects.

use std::ffi::{OsStr, OsString};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// The inode number of the root directory.
pub const ROOT: u64 = 1;

/// What an inode is. Anything that is not a directory or a symlink is shown as a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
    Symlink,
}

/// An inode's attributes. Ownership is always this process's user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attr {
    pub id: u64,
    pub kind: Kind,
    pub size: u64,
    /// Permission bits only (no file type bits).
    pub perm: u32,
    pub nlink: u32,
    pub atime_ms: u64,
    pub mtime_ms: u64,
    pub ctime_ms: u64,
}

/// A time to set: now, or milliseconds since the Unix epoch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetTime {
    Now,
    UnixMs(u64),
}

/// The attributes a `setattr` or `create` asks to change.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SetAttr {
    pub perm: Option<u32>,
    pub size: Option<u64>,
    pub atime: Option<SetTime>,
    pub mtime: Option<SetTime>,
}

/// An errno value (`libc::EIO` and so on) a failed operation answers.
pub type Errno = i32;

/// The operations a served filesystem answers.
pub trait Filesystem: Send + Sync + 'static {
    /// The name shown as the mount's source.
    fn label(&self) -> String;
    fn lookup(&self, parent: u64, name: &OsStr) -> impl Future<Output = Result<Attr, Errno>> + Send;
    fn getattr(&self, id: u64) -> impl Future<Output = Result<Attr, Errno>> + Send;
    fn setattr(&self, id: u64, set: SetAttr) -> impl Future<Output = Result<Attr, Errno>> + Send;
    fn readlink(&self, id: u64) -> impl Future<Output = Result<PathBuf, Errno>> + Send;
    fn mkdir(&self, parent: u64, name: &OsStr, perm: Option<u32>) -> impl Future<Output = Result<Attr, Errno>> + Send;
    /// Remove a file, symlink or empty directory.
    fn remove(&self, parent: u64, name: &OsStr) -> impl Future<Output = Result<(), Errno>> + Send;
    fn symlink(&self, parent: u64, name: &OsStr, target: &Path) -> impl Future<Output = Result<Attr, Errno>> + Send;
    /// Rename within the filesystem, replacing an existing `new_name`.
    fn rename(&self, parent: u64, name: &OsStr, new_parent: u64, new_name: &OsStr) -> impl Future<Output = Result<(), Errno>> + Send;
    fn read(&self, id: u64, offset: u64, size: u32) -> impl Future<Output = Result<Vec<u8>, Errno>> + Send;
    fn write(&self, id: u64, offset: u64, data: &[u8]) -> impl Future<Output = Result<(), Errno>> + Send;
    /// The entries of a directory, without `.` and `..`.
    fn readdir(&self, id: u64) -> impl Future<Output = Result<Vec<(OsString, Attr)>, Errno>> + Send;
    /// Create a regular file; `exclusive` fails with `EEXIST` when the name exists.
    fn create(&self, parent: u64, name: &OsStr, set: SetAttr, exclusive: bool) -> impl Future<Output = Result<Attr, Errno>> + Send;
}

/// A time in milliseconds since the Unix epoch as a `SystemTime`.
pub fn time_of(ms: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_millis(ms)
}

/// A `SystemTime` as milliseconds since the Unix epoch (0 before it).
pub fn ms_of(t: SystemTime) -> u64 {
    t.duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}
