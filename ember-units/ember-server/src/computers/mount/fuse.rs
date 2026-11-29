//! FUSE front end for [`RemoteFs`] (feature `mount-fuse`): [`RemoteFs`] as the platform
//! driver's [`ember_platform::fuse::Filesystem`], which the driver mounts through `fuser` and
//! `fusermount3` on Linux (and answers `Unsupported` elsewhere).
//!
//! [`RemoteFs`] bounds every node call, so every request gets an answer (`EIO` / `ETIMEDOUT`
//! at worst) and no process is left in uninterruptible sleep.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ember_network::node_proto::{FileKind, SetTime};
use ember_platform::fuse as pf;
use tokio::runtime::Handle;

use super::remote_fs::{Attr, FsErr, RemoteFs, SetAttr};

fn errno(e: FsErr) -> pf::Errno {
    e.errno()
}

/// A node attribute as the driver's: a kind that is not a directory or a symlink is a file.
pub fn attr(a: Attr) -> pf::Attr {
    pf::Attr {
        id: a.id,
        kind: match a.kind {
            FileKind::Dir => pf::Kind::Dir,
            FileKind::Symlink => pf::Kind::Symlink,
            FileKind::File | FileKind::Other => pf::Kind::File,
        },
        size: a.size,
        perm: a.perm,
        nlink: a.nlink,
        atime_ms: a.atime_ms,
        mtime_ms: a.mtime_ms,
        ctime_ms: a.ctime_ms,
    }
}

/// The driver's attribute change as the node's.
pub fn set_attr(s: pf::SetAttr) -> SetAttr {
    let time = |t: pf::SetTime| match t {
        pf::SetTime::Now => SetTime::Now,
        pf::SetTime::UnixMs(ms) => SetTime::UnixMs(ms),
    };
    SetAttr { perm: s.perm, size: s.size, atime: s.atime.map(time), mtime: s.mtime.map(time) }
}

impl pf::Filesystem for RemoteFs {
    fn label(&self) -> String {
        format!("ember:{}", self.root().display())
    }

    async fn lookup(&self, parent: u64, name: &OsStr) -> Result<pf::Attr, pf::Errno> {
        RemoteFs::lookup(self, parent, name).await.map(attr).map_err(errno)
    }

    async fn getattr(&self, id: u64) -> Result<pf::Attr, pf::Errno> {
        RemoteFs::getattr(self, id).await.map(attr).map_err(errno)
    }

    async fn setattr(&self, id: u64, set: pf::SetAttr) -> Result<pf::Attr, pf::Errno> {
        RemoteFs::setattr(self, id, set_attr(set)).await.map(attr).map_err(errno)
    }

    async fn readlink(&self, id: u64) -> Result<PathBuf, pf::Errno> {
        RemoteFs::readlink(self, id).await.map_err(errno)
    }

    async fn mkdir(&self, parent: u64, name: &OsStr, perm: Option<u32>) -> Result<pf::Attr, pf::Errno> {
        RemoteFs::mkdir(self, parent, name, perm).await.map(attr).map_err(errno)
    }

    async fn remove(&self, parent: u64, name: &OsStr) -> Result<(), pf::Errno> {
        RemoteFs::remove(self, parent, name).await.map_err(errno)
    }

    async fn symlink(&self, parent: u64, name: &OsStr, target: &Path) -> Result<pf::Attr, pf::Errno> {
        RemoteFs::symlink(self, parent, name, target).await.map(attr).map_err(errno)
    }

    async fn rename(&self, parent: u64, name: &OsStr, new_parent: u64, new_name: &OsStr) -> Result<(), pf::Errno> {
        RemoteFs::rename(self, parent, name, new_parent, new_name).await.map_err(errno)
    }

    async fn read(&self, id: u64, offset: u64, size: u32) -> Result<Vec<u8>, pf::Errno> {
        RemoteFs::read(self, id, offset, size).await.map(|(data, _eof)| data).map_err(errno)
    }

    async fn write(&self, id: u64, offset: u64, data: &[u8]) -> Result<(), pf::Errno> {
        RemoteFs::write(self, id, offset, data).await.map(|_| ()).map_err(errno)
    }

    async fn readdir(&self, id: u64) -> Result<Vec<(OsString, pf::Attr)>, pf::Errno> {
        RemoteFs::readdir(self, id)
            .await
            .map(|entries| entries.into_iter().map(|(n, a)| (n, attr(a))).collect())
            .map_err(errno)
    }

    async fn create(&self, parent: u64, name: &OsStr, set: pf::SetAttr, exclusive: bool) -> Result<pf::Attr, pf::Errno> {
        RemoteFs::create(self, parent, name, set_attr(set), exclusive).await.map(attr).map_err(errno)
    }
}

/// A mounted FUSE session; unmounts when [`FuseMount::unmount`] is called or it is dropped.
pub struct FuseMount(pf::Mount);

impl FuseMount {
    /// Mount `fs` at `at` (an existing directory owned by this user).
    pub fn mount(fs: Arc<RemoteFs>, at: &Path, ttl: Duration, rt: Handle) -> std::io::Result<FuseMount> {
        pf::mount(fs, at, ttl, rt).map(FuseMount)
    }

    pub fn unmount(self) -> std::io::Result<()> {
        self.0.unmount()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_x2_node_attributes_map_to_the_driver_and_back() {
        assert_eq!(super::super::remote_fs::ROOT_ID, pf::ROOT, "FUSE's root inode is the node tree's root");
        let a = Attr { id: 9, kind: FileKind::Other, size: 3, perm: 0o600, nlink: 2, mtime_ms: 5, atime_ms: 4, ctime_ms: 6 };
        assert_eq!(
            attr(a),
            pf::Attr { id: 9, kind: pf::Kind::File, size: 3, perm: 0o600, nlink: 2, atime_ms: 4, mtime_ms: 5, ctime_ms: 6 }
        );
        let s = set_attr(pf::SetAttr { perm: Some(0o640), size: Some(0), atime: Some(pf::SetTime::Now), mtime: Some(pf::SetTime::UnixMs(7)) });
        assert_eq!(s.perm, Some(0o640));
        assert_eq!(s.size, Some(0));
        assert_eq!(s.atime, Some(SetTime::Now));
        assert_eq!(s.mtime, Some(SetTime::UnixMs(7)));
    }
}
