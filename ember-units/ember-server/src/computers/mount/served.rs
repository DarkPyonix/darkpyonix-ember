//! [`RemoteFs`] as the platform driver's served filesystem ([`ember_platform::vfs::Filesystem`]),
//! which the driver puts into the OS: FUSE on a Linux server (feature `mount-fuse`, SPEC `FR-X2`)
//! and a ProjFS projection on a Windows server (feature `mount-projfs`, SPEC `FR-X8`).
//!
//! [`RemoteFs`] bounds every node call, so every request gets an answer (a network error or a
//! timeout at worst) and no process waits forever.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use ember_network::node_proto::{FileKind, SetTime};
use ember_platform::vfs;

use super::remote_fs::{Attr, FsErr, RemoteFs, SetAttr};

fn errno(e: FsErr) -> vfs::Errno {
    e.errno()
}

/// A node attribute as the driver's: a kind that is not a directory or a symlink is a file.
pub fn attr(a: Attr) -> vfs::Attr {
    vfs::Attr {
        id: a.id,
        kind: match a.kind {
            FileKind::Dir => vfs::Kind::Dir,
            FileKind::Symlink => vfs::Kind::Symlink,
            FileKind::File | FileKind::Other => vfs::Kind::File,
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
pub fn set_attr(s: vfs::SetAttr) -> SetAttr {
    let time = |t: vfs::SetTime| match t {
        vfs::SetTime::Now => SetTime::Now,
        vfs::SetTime::UnixMs(ms) => SetTime::UnixMs(ms),
    };
    SetAttr { perm: s.perm, size: s.size, atime: s.atime.map(time), mtime: s.mtime.map(time) }
}

impl vfs::Filesystem for RemoteFs {
    fn label(&self) -> String {
        format!("ember:{}", self.root().display())
    }

    async fn lookup(&self, parent: u64, name: &OsStr) -> Result<vfs::Attr, vfs::Errno> {
        RemoteFs::lookup(self, parent, name).await.map(attr).map_err(errno)
    }

    async fn getattr(&self, id: u64) -> Result<vfs::Attr, vfs::Errno> {
        RemoteFs::getattr(self, id).await.map(attr).map_err(errno)
    }

    async fn setattr(&self, id: u64, set: vfs::SetAttr) -> Result<vfs::Attr, vfs::Errno> {
        RemoteFs::setattr(self, id, set_attr(set)).await.map(attr).map_err(errno)
    }

    async fn readlink(&self, id: u64) -> Result<PathBuf, vfs::Errno> {
        RemoteFs::readlink(self, id).await.map_err(errno)
    }

    async fn mkdir(&self, parent: u64, name: &OsStr, perm: Option<u32>) -> Result<vfs::Attr, vfs::Errno> {
        RemoteFs::mkdir(self, parent, name, perm).await.map(attr).map_err(errno)
    }

    async fn remove(&self, parent: u64, name: &OsStr) -> Result<(), vfs::Errno> {
        RemoteFs::remove(self, parent, name).await.map_err(errno)
    }

    async fn symlink(&self, parent: u64, name: &OsStr, target: &Path) -> Result<vfs::Attr, vfs::Errno> {
        RemoteFs::symlink(self, parent, name, target).await.map(attr).map_err(errno)
    }

    async fn rename(&self, parent: u64, name: &OsStr, new_parent: u64, new_name: &OsStr) -> Result<(), vfs::Errno> {
        RemoteFs::rename(self, parent, name, new_parent, new_name).await.map_err(errno)
    }

    async fn read(&self, id: u64, offset: u64, size: u32) -> Result<Vec<u8>, vfs::Errno> {
        RemoteFs::read(self, id, offset, size).await.map(|(data, _eof)| data).map_err(errno)
    }

    async fn write(&self, id: u64, offset: u64, data: &[u8]) -> Result<(), vfs::Errno> {
        RemoteFs::write(self, id, offset, data).await.map(drop).map_err(errno)
    }

    async fn readdir(&self, id: u64) -> Result<Vec<(OsString, vfs::Attr)>, vfs::Errno> {
        RemoteFs::readdir(self, id).await.map(|v| v.into_iter().map(|(n, a)| (n, attr(a))).collect()).map_err(errno)
    }

    async fn create(&self, parent: u64, name: &OsStr, set: vfs::SetAttr, exclusive: bool) -> Result<vfs::Attr, vfs::Errno> {
        RemoteFs::create(self, parent, name, set_attr(set), exclusive).await.map(attr).map_err(errno)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use ember_platform::vfs::Filesystem;

    use super::super::remote_fs::tests::FakeNode;
    use super::super::remote_fs::{CacheConfig, ROOT_ID};
    use super::*;

    const ROOT: &str = "/home/pi/proj";

    fn served() -> (Arc<FakeNode>, RemoteFs) {
        let node = FakeNode::new(ROOT);
        node.put_dir("/home/pi/proj/src");
        node.put_file("/home/pi/proj/src/main.rs", b"fn main() {}");
        let cfg = CacheConfig { attr_ttl: Duration::from_secs(60), op_timeout: Duration::from_millis(200), ..CacheConfig::default() };
        let fs = RemoteFs::new(node.clone(), ROOT.into(), cfg);
        (node, fs)
    }

    fn os(s: &str) -> &OsStr {
        OsStr::new(s)
    }

    #[test]
    fn fr_x2_node_attributes_map_to_the_driver_and_back() {
        assert_eq!(ROOT_ID, vfs::ROOT, "the served root inode is the node tree's root");
        let a = Attr { id: 9, kind: FileKind::Other, size: 3, perm: 0o600, nlink: 2, mtime_ms: 5, atime_ms: 4, ctime_ms: 6 };
        assert_eq!(
            attr(a),
            vfs::Attr { id: 9, kind: vfs::Kind::File, size: 3, perm: 0o600, nlink: 2, atime_ms: 4, mtime_ms: 5, ctime_ms: 6 }
        );
        let s = set_attr(vfs::SetAttr { perm: Some(0o640), size: Some(0), atime: Some(vfs::SetTime::Now), mtime: Some(vfs::SetTime::UnixMs(7)) });
        assert_eq!(s.perm, Some(0o640));
        assert_eq!(s.size, Some(0));
        assert_eq!(s.atime, Some(SetTime::Now));
        assert_eq!(s.mtime, Some(SetTime::UnixMs(7)));
    }

    /// FR-X8: the project mount's file calls (lstat, list, read, pwrite, create new, mkdir,
    /// remove, rename, symlink, readlink, setattr) reach the node through the served filesystem
    /// a Windows server projects.
    #[tokio::test]
    async fn fr_x8_the_served_filesystem_reaches_the_node_for_every_file_call() {
        let (node, fs) = served();
        let root = Filesystem::getattr(&fs, vfs::ROOT).await.unwrap();
        assert_eq!(root.kind, vfs::Kind::Dir);
        let names: Vec<OsString> = Filesystem::readdir(&fs, vfs::ROOT).await.unwrap().into_iter().map(|(n, _)| n).collect();
        assert_eq!(names, ["src"]);
        let src = Filesystem::lookup(&fs, vfs::ROOT, os("src")).await.unwrap();
        let main = Filesystem::lookup(&fs, src.id, os("main.rs")).await.unwrap();
        assert_eq!((main.kind, main.size), (vfs::Kind::File, 12));
        assert_eq!(Filesystem::read(&fs, main.id, 3, 4).await.unwrap(), b"main");

        let new = Filesystem::create(&fs, src.id, os("lib.rs"), vfs::SetAttr::default(), true).await.unwrap();
        assert_eq!(Filesystem::create(&fs, src.id, os("lib.rs"), vfs::SetAttr::default(), true).await.unwrap_err(), libc::EEXIST);
        Filesystem::write(&fs, new.id, 0, b"pub fn x() {}").await.unwrap();
        assert_eq!(node.get("/home/pi/proj/src/lib.rs").unwrap(), b"pub fn x() {}");
        let cut = Filesystem::setattr(&fs, new.id, vfs::SetAttr { size: Some(3), ..Default::default() }).await.unwrap();
        assert_eq!(cut.size, 3);
        assert_eq!(node.get("/home/pi/proj/src/lib.rs").unwrap(), b"pub");

        let docs = Filesystem::mkdir(&fs, vfs::ROOT, os("docs"), None).await.unwrap();
        assert_eq!(docs.kind, vfs::Kind::Dir);
        Filesystem::rename(&fs, src.id, os("lib.rs"), docs.id, os("x.rs")).await.unwrap();
        assert!(!node.exists("/home/pi/proj/src/lib.rs") && node.exists("/home/pi/proj/docs/x.rs"));
        let link = Filesystem::symlink(&fs, vfs::ROOT, os("l"), Path::new("src/main.rs")).await.unwrap();
        assert_eq!(link.kind, vfs::Kind::Symlink);
        assert_eq!(Filesystem::readlink(&fs, link.id).await.unwrap(), Path::new("src/main.rs"));
        Filesystem::remove(&fs, docs.id, os("x.rs")).await.unwrap();
        assert!(!node.exists("/home/pi/proj/docs/x.rs"));
        assert_eq!(Filesystem::remove(&fs, vfs::ROOT, os("src")).await.unwrap_err(), libc::ENOTEMPTY);
        assert_eq!(Filesystem::lookup(&fs, vfs::ROOT, os("nope")).await.unwrap_err(), libc::ENOENT);
        assert!(Filesystem::label(&fs).contains(ROOT));
    }

    /// An unreachable computer answers an error the driver turns into a network error.
    #[tokio::test]
    async fn fr_x8_an_unreachable_computer_is_an_error_not_a_hang() {
        let (node, fs) = served();
        node.down.store(true, std::sync::atomic::Ordering::SeqCst);
        let e = Filesystem::lookup(&fs, vfs::ROOT, os("src")).await.unwrap_err();
        assert_eq!(e, libc::EIO);
    }
}
