//! A served filesystem ([`crate::vfs::Filesystem`]) projected into a Windows directory through
//! the Projected File System (feature `projfs`, SPEC `FR-X8`).
//!
//! ProjFS is part of Windows (10 version 1809 and later, Windows Server 2019 and later) as the
//! optional feature `Client-ProjFS`; it needs no third-party driver. This module needs the
//! symlink calls of Windows 10 version 2004 (Windows Server 2022). `ProjectedFSLib.dll` is
//! loaded when a projection starts, not linked, so a server where the feature is off still
//! starts and [`Projection::start`] says how to turn it on.
//!
//! # How the projection behaves
//!
//! The virtualization root is a real NTFS directory. ProjFS asks this provider for directory
//! listings, for a file's attributes when a name is first touched (a placeholder), and for its
//! contents when it is first read (hydration). From then on the process reading or writing it
//! works on a local file at local speed. Changes go to the filesystem from ProjFS notifications:
//!
//! | What the process does | Notification | What the filesystem gets |
//! |-|-|-|
//! | creates a file, directory or symlink | new file created (after) | `create`, `mkdir` or `symlink` |
//! | writes and closes a file, or overwrites it | handle closed modified, overwritten (after) | the whole local file: `setattr` size, then `write` in chunks |
//! | deletes | pre-delete (before, may veto) | `remove`; a refusal fails the delete |
//! | renames inside the root | pre-rename (before, may veto) | `rename`; a refusal fails the rename |
//! | moves something out of the root | pre-rename | refused with `ERROR_NOT_SAME_DEVICE`, so a mover copies and deletes as across volumes |
//! | moves something into the root | renamed (after) | the moved tree, created and written |
//! | makes a hard link | pre-set-hardlink | refused (the filesystem has no hard links) |
//!
//! A change that fails after the fact (a create or a write at close, which cannot be vetoed) is
//! kept as dirty and sent again when the projection stops ([`Projection::stop`]); what still
//! fails then is kept on disk and named in the error.
//!
//! A rename replaces an existing name on the filesystem before Windows checks the caller's
//! replace flag (ProjFS does not pass it), the same as a POSIX rename. A placeholder keeps the
//! attributes it was given until the projection stops; listings are asked for each time a
//! directory that was not written to is listed, so names added on the filesystem show up.
//!
//! Names Windows cannot hold (`\ / : * ? " < > |`, control characters, a trailing dot or space,
//! device names such as `CON`) are left out of listings, and of two names that differ only in
//! case the first in Windows order is shown.
//!
//! The provider logic ([`Provider`]) is plain Rust with no Windows types and is tested on every
//! OS; the ProjFS calls are in the Windows backend, whose tests run on Windows only.

use std::collections::{BTreeSet, HashMap};
use std::ffi::OsStr;
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use tokio::runtime::Handle;

use crate::vfs::{Attr, Errno, Filesystem, Kind, SetAttr, ROOT};

/// Whether [`Projection::start`] can project on this OS (Windows).
pub const AVAILABLE: bool = cfg!(windows);

/// How to turn ProjFS on, for errors.
pub const ENABLE_HINT: &str = "turn on ProjFS once as an administrator: \
     Enable-WindowsOptionalFeature -Online -FeatureName Client-ProjFS -NoRestart";

/// The largest read from or write to the filesystem in one call (a multiple of every sector
/// size, so chunks after the first stay aligned for `PrjWriteFileData`).
pub const CHUNK: usize = 1 << 20;

/// Win32 error codes the provider answers, as `HRESULT_FROM_WIN32` of these.
pub mod win32 {
    pub const FILE_NOT_FOUND: u32 = 2;
    pub const PATH_NOT_FOUND: u32 = 3;
    pub const ACCESS_DENIED: u32 = 5;
    pub const NOT_SAME_DEVICE: u32 = 17;
    pub const WRITE_PROTECT: u32 = 19;
    pub const UNEXP_NET_ERR: u32 = 59;
    pub const FILE_EXISTS: u32 = 80;
    pub const INVALID_PARAMETER: u32 = 87;
    pub const DISK_FULL: u32 = 112;
    pub const INSUFFICIENT_BUFFER: u32 = 122;
    pub const DIR_NOT_EMPTY: u32 = 145;
    pub const BUSY: u32 = 170;
    pub const FILENAME_EXCED_RANGE: u32 = 206;
    pub const NOT_ENOUGH_MEMORY: u32 = 8;
}

/// `HRESULT_FROM_WIN32(code)`.
pub fn hresult_from_win32(code: u32) -> i32 {
    if code == 0 {
        0
    } else {
        ((code & 0xFFFF) | 0x8007_0000) as i32
    }
}

/// The Win32 error for an errno a filesystem answered. An error with no closer match (the
/// computer unreachable or slow, `EIO`) is a network error, which is what it is.
pub fn win32_of(errno: Errno) -> u32 {
    match errno {
        libc::ENOENT => win32::FILE_NOT_FOUND,
        libc::ENOTDIR => win32::PATH_NOT_FOUND,
        libc::EEXIST => win32::FILE_EXISTS,
        libc::ENOTEMPTY => win32::DIR_NOT_EMPTY,
        libc::EACCES | libc::EPERM | libc::EISDIR => win32::ACCESS_DENIED,
        libc::EINVAL => win32::INVALID_PARAMETER,
        libc::ENAMETOOLONG => win32::FILENAME_EXCED_RANGE,
        libc::ENOSPC => win32::DISK_FULL,
        libc::EROFS => win32::WRITE_PROTECT,
        libc::EBUSY => win32::BUSY,
        libc::EXDEV => win32::NOT_SAME_DEVICE,
        libc::ENOMEM => win32::NOT_ENOUGH_MEMORY,
        _ => win32::UNEXP_NET_ERR,
    }
}

/// The `HRESULT` for an errno.
pub fn hresult_of(errno: Errno) -> i32 {
    hresult_from_win32(win32_of(errno))
}

/// Milliseconds since the Unix epoch as a Windows `FILETIME` value (100 ns since 1601).
pub fn filetime_of_ms(ms: u64) -> i64 {
    (ms as i64).saturating_mul(10_000).saturating_add(116_444_736_000_000_000)
}

/// Whether Windows can hold `name` as a file name.
pub fn windows_name_ok(name: &str) -> bool {
    if name.is_empty() || name == "." || name == ".." || name.ends_with('.') || name.ends_with(' ') {
        return false;
    }
    if name.chars().any(|c| (c as u32) < 0x20 || "\\/:*?\"<>|".contains(c)) {
        return false;
    }
    let stem = name.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit()
            && stem.as_bytes()[3] != b'0');
    !device
}

/// Whether two names are the same name on Windows (case-insensitive).
pub fn same_name(a: &str, b: &str) -> bool {
    a.to_uppercase() == b.to_uppercase()
}

/// The order ProjFS expects entries in: case-insensitive, by UTF-16 code unit (the order of
/// `PrjFileNameCompare`).
pub fn name_order(a: &str, b: &str) -> std::cmp::Ordering {
    a.to_uppercase().encode_utf16().cmp(b.to_uppercase().encode_utf16())
}

/// What separates the names of a relative path (ProjFS gives `\`; `/` is taken too).
const SEPARATORS: &[char] = &['\\', '/'];

/// The components of a path relative to the root (`\` or `/` separated, `""` is the root).
pub fn components(rel: &str) -> impl Iterator<Item = &str> {
    rel.split(SEPARATORS).filter(|c| !c.is_empty())
}

/// `(parent, name)` of a relative path; the parent of a top-level name is `""`.
pub fn split_parent(rel: &str) -> (&str, &str) {
    let rel = rel.trim_end_matches(SEPARATORS);
    match rel.rfind(SEPARATORS) {
        Some(i) => (&rel[..i], &rel[i + 1..]),
        None => ("", rel),
    }
}

/// A symlink target from the filesystem as Windows writes it (`\` separators).
pub fn link_target_for_windows(target: &Path) -> String {
    target.to_string_lossy().replace('/', "\\")
}

/// A symlink target made on Windows as the filesystem's (`/` separators, which every node takes).
pub fn link_target_for_node(target: &Path) -> PathBuf {
    PathBuf::from(target.to_string_lossy().replace('\\', "/"))
}

/// Whether `path` is `dir` or inside it (relative paths, case-insensitive).
fn is_under(path: &str, dir: &str) -> bool {
    let (p, d): (Vec<&str>, Vec<&str>) = (components(path).collect(), components(dir).collect());
    p.len() >= d.len() && p.iter().zip(&d).all(|(a, b)| same_name(a, b))
}

/// `path` with its leading `from` replaced by `to` (`path` is under `from`).
fn moved(path: &str, from: &str, to: &str) -> String {
    let rest: Vec<&str> = components(path).skip(components(from).count()).collect();
    let mut out: Vec<&str> = components(to).collect();
    out.extend(rest);
    out.join("\\")
}

fn io_errno(e: io::Error) -> Errno {
    match e.kind() {
        io::ErrorKind::NotFound => libc::ENOENT,
        io::ErrorKind::PermissionDenied => libc::EACCES,
        _ => e.raw_os_error().filter(|_| cfg!(unix)).unwrap_or(libc::EIO),
    }
}

/// A name the filesystem has, as ProjFS is given it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placeholder {
    /// The path relative to the root with the filesystem's case, `\` separated.
    pub path: String,
    pub attr: Attr,
    /// The symlink target, `\` separated, when it is a symlink.
    pub link: Option<String>,
}

/// One entry of a directory listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub attr: Attr,
    pub link: Option<String>,
}

/// What the directory entry buffer did with an entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fill {
    Added,
    /// The buffer is full; the entry is offered again on the next call.
    Full,
    /// ProjFS refused this entry; it is left out.
    Skipped,
}

/// Why an enumeration call failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FillError {
    /// Not even the first entry fit (`ERROR_INSUFFICIENT_BUFFER`).
    BufferTooSmall,
    /// No enumeration with that id was started.
    Unknown,
}

/// A file system operation ProjFS reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notice<'a> {
    Created { rel: &'a str, dir: bool },
    Overwritten { rel: &'a str },
    /// A handle was closed after the file's contents changed.
    Modified { rel: &'a str },
    PreDelete { rel: &'a str },
    /// `from` is `""` when moved in from outside the root, `to` is `""` when moved out.
    PreRename { from: &'a str, to: &'a str },
    Renamed { from: &'a str, to: &'a str },
    PreHardlink { rel: &'a str },
}

#[derive(Default)]
struct Enumeration {
    entries: Option<Vec<Entry>>,
    next: usize,
    search: Option<String>,
}

struct Resolved {
    /// Provider-cased relative path.
    path: String,
    attr: Attr,
    /// The parent directory's inode (the root's own for the root).
    parent: u64,
    name: String,
}

/// The provider logic between ProjFS and a [`Filesystem`]: path resolution, listings, reads and
/// the changes notifications carry. `local` is the virtualization root on disk.
pub struct Provider<F> {
    fs: Arc<F>,
    local: PathBuf,
    enums: Mutex<HashMap<u128, Enumeration>>,
    /// Paths whose change could not reach the filesystem yet.
    dirty: Mutex<BTreeSet<String>>,
    /// Paths deleted or renamed away through the projection (ProjFS keeps a tombstone there).
    removed: Mutex<BTreeSet<String>>,
    /// After [`Provider::detach`]: nothing reaches the filesystem, listings are empty.
    detached: AtomicBool,
}

impl<F: Filesystem> Provider<F> {
    pub fn new(fs: Arc<F>, local: PathBuf) -> Provider<F> {
        Provider {
            fs,
            local,
            enums: Mutex::new(HashMap::new()),
            dirty: Mutex::new(BTreeSet::new()),
            removed: Mutex::new(BTreeSet::new()),
            detached: AtomicBool::new(false),
        }
    }

    /// Stop passing anything to the filesystem, so the root can be cleared without the deletes
    /// reaching it.
    pub fn detach(&self) {
        self.detached.store(true, Ordering::SeqCst);
    }

    fn is_detached(&self) -> bool {
        self.detached.load(Ordering::SeqCst)
    }

    /// The paths whose change has not reached the filesystem.
    pub fn dirty(&self) -> Vec<String> {
        self.dirty.lock().unwrap().iter().cloned().collect()
    }

    /// The paths ProjFS keeps a tombstone for.
    pub fn removed(&self) -> Vec<String> {
        self.removed.lock().unwrap().iter().cloned().collect()
    }

    /// Where `rel` is on disk.
    pub fn local_path(&self, rel: &str) -> PathBuf {
        components(rel).fold(self.local.clone(), |p, c| p.join(c))
    }

    async fn resolve(&self, rel: &str) -> Result<Resolved, Errno> {
        let mut r = Resolved { path: String::new(), attr: self.fs.getattr(ROOT).await?, parent: ROOT, name: String::new() };
        for part in components(rel) {
            if r.attr.kind != Kind::Dir {
                return Err(libc::ENOTDIR);
            }
            let (name, attr) = match self.fs.lookup(r.attr.id, OsStr::new(part)).await {
                Ok(a) => (part.to_string(), a),
                Err(libc::ENOENT) => self
                    .fs
                    .readdir(r.attr.id)
                    .await?
                    .into_iter()
                    .filter_map(|(n, a)| n.into_string().ok().map(|n| (n, a)))
                    .filter(|(n, _)| same_name(n, part))
                    .min_by(|(a, _), (b, _)| a.cmp(b))
                    .ok_or(libc::ENOENT)?,
                Err(e) => return Err(e),
            };
            if !r.path.is_empty() {
                r.path.push('\\');
            }
            r.path.push_str(&name);
            r.parent = r.attr.id;
            r.attr = attr;
            r.name = name;
        }
        Ok(r)
    }

    /// The parent directory's inode and the last name of `rel` as given.
    async fn parent_of<'a>(&self, rel: &'a str) -> Result<(u64, &'a str), Errno> {
        let (parent, name) = split_parent(rel);
        if name.is_empty() {
            return Err(libc::EINVAL);
        }
        let p = self.resolve(parent).await?;
        if p.attr.kind != Kind::Dir {
            return Err(libc::ENOTDIR);
        }
        Ok((p.attr.id, name))
    }

    /// The placeholder for `rel` (GetPlaceholderInfo), found case-insensitively.
    pub async fn placeholder(&self, rel: &str) -> Result<Placeholder, Errno> {
        if self.is_detached() {
            return Err(libc::ENOENT);
        }
        let r = self.resolve(rel).await?;
        let link = match r.attr.kind {
            Kind::Symlink => Some(link_target_for_windows(&self.fs.readlink(r.attr.id).await?)),
            _ => None,
        };
        Ok(Placeholder { path: r.path, attr: r.attr, link })
    }

    async fn listing(&self, rel: &str) -> Result<Vec<Entry>, Errno> {
        let dir = self.resolve(rel).await?;
        if dir.attr.kind != Kind::Dir {
            return Err(libc::ENOTDIR);
        }
        let mut entries = Vec::new();
        for (name, attr) in self.fs.readdir(dir.attr.id).await? {
            let Ok(name) = name.into_string() else { continue };
            if !windows_name_ok(&name) {
                continue;
            }
            let link = match attr.kind {
                Kind::Symlink => match self.fs.readlink(attr.id).await {
                    Ok(t) => Some(link_target_for_windows(&t)),
                    Err(_) => continue,
                },
                _ => None,
            };
            entries.push(Entry { name, attr, link });
        }
        // Windows order; of names equal but for case, the first in byte order stays.
        entries.sort_by(|a, b| name_order(&a.name, &b.name).then_with(|| a.name.cmp(&b.name)));
        entries.dedup_by(|b, a| same_name(&a.name, &b.name));
        Ok(entries)
    }

    /// StartDirectoryEnumeration.
    pub fn enum_start(&self, id: u128) {
        self.enums.lock().unwrap().insert(id, Enumeration::default());
    }

    /// EndDirectoryEnumeration.
    pub fn enum_end(&self, id: u128) {
        self.enums.lock().unwrap().remove(&id);
    }

    /// The first half of GetDirectoryEnumeration: list `rel` on the first call or a restart,
    /// and keep the search expression given then.
    pub async fn enum_load(&self, id: u128, rel: &str, restart: bool, search: Option<&str>) -> Result<(), Errno> {
        let needed = match self.enums.lock().unwrap().get(&id) {
            None => return Err(libc::EINVAL),
            Some(e) => restart || e.entries.is_none(),
        };
        if !needed {
            return Ok(());
        }
        let entries = if self.is_detached() { Vec::new() } else { self.listing(rel).await? };
        let mut enums = self.enums.lock().unwrap();
        let e = enums.get_mut(&id).ok_or(libc::EINVAL)?;
        e.entries = Some(entries);
        e.next = 0;
        e.search = search.filter(|s| !s.is_empty()).map(str::to_owned);
        Ok(())
    }

    /// The second half of GetDirectoryEnumeration: hand the entries that match the search to
    /// `fill` from where the last call stopped. Returns how many were added.
    pub fn enum_fill(
        &self,
        id: u128,
        matches: &dyn Fn(&str, &str) -> bool,
        fill: &mut dyn FnMut(&Entry) -> Fill,
    ) -> Result<usize, FillError> {
        let mut enums = self.enums.lock().unwrap();
        let Enumeration { entries, next, search } = enums.get_mut(&id).ok_or(FillError::Unknown)?;
        let entries = entries.as_ref().ok_or(FillError::Unknown)?;
        let mut added = 0;
        while let Some(entry) = entries.get(*next) {
            if search.as_deref().is_some_and(|p| !matches(&entry.name, p)) {
                *next += 1;
                continue;
            }
            match fill(entry) {
                Fill::Added => {
                    added += 1;
                    *next += 1;
                }
                Fill::Skipped => *next += 1,
                Fill::Full if added == 0 => return Err(FillError::BufferTooSmall),
                Fill::Full => break,
            }
        }
        Ok(added)
    }

    /// GetFileData: `len` bytes of `rel` at `offset`, handed to `sink` in chunks of [`CHUNK`].
    pub async fn read(
        &self,
        rel: &str,
        offset: u64,
        len: u32,
        sink: &mut dyn FnMut(u64, &[u8]) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        if self.is_detached() {
            return Err(libc::ENOENT);
        }
        let r = self.resolve(rel).await?;
        if r.attr.kind == Kind::Dir {
            return Err(libc::EISDIR);
        }
        let end = offset + u64::from(len);
        let mut at = offset;
        while at < end {
            let want = (end - at).min(CHUNK as u64) as usize;
            let mut buf = Vec::with_capacity(want);
            while buf.len() < want {
                let got = self.fs.read(r.attr.id, at + buf.len() as u64, (want - buf.len()) as u32).await?;
                if got.is_empty() {
                    // The file is shorter on the filesystem than its placeholder says.
                    return Err(libc::EIO);
                }
                buf.extend_from_slice(&got);
            }
            buf.truncate(want);
            sink(at, &buf)?;
            at += want as u64;
        }
        Ok(())
    }

    /// A notification: pass the change on. An error from a pre-operation notification vetoes
    /// the operation.
    pub async fn notify(&self, n: Notice<'_>) -> Result<(), Errno> {
        if self.is_detached() {
            return Ok(());
        }
        match n {
            Notice::Created { rel, dir } => {
                let res = self.push_new(rel, dir).await;
                self.record(rel, res)
            }
            Notice::Overwritten { rel } | Notice::Modified { rel } => {
                let res = self.push_file(rel).await;
                self.record(rel, res)
            }
            Notice::PreDelete { rel } => self.delete(rel).await,
            Notice::PreRename { from, to } => self.rename(from, to).await,
            Notice::Renamed { from: "", to } => {
                let res = self.import(to).await;
                self.record(to, res)
            }
            Notice::Renamed { .. } => Ok(()),
            Notice::PreHardlink { .. } => Err(libc::EPERM),
        }
    }

    fn record(&self, rel: &str, res: Result<(), Errno>) -> Result<(), Errno> {
        let mut dirty = self.dirty.lock().unwrap();
        match res {
            Ok(()) => {
                dirty.remove(rel);
            }
            Err(_) => {
                dirty.insert(rel.to_owned());
            }
        }
        res
    }

    async fn push_new(&self, rel: &str, dir: bool) -> Result<(), Errno> {
        let local = self.local_path(rel);
        let (parent, name) = self.parent_of(rel).await?;
        let name = OsStr::new(name);
        let meta = std::fs::symlink_metadata(&local).map_err(io_errno)?;
        if meta.file_type().is_symlink() {
            return self.push_link(rel).await;
        }
        let res = if dir || meta.is_dir() {
            self.fs.mkdir(parent, name, None).await.map(drop)
        } else {
            self.fs.create(parent, name, SetAttr::default(), false).await.map(drop)
        };
        match res {
            Err(libc::EEXIST) => Ok(()),
            other => other,
        }
    }

    async fn push_link(&self, rel: &str) -> Result<(), Errno> {
        let target = std::fs::read_link(self.local_path(rel)).map_err(io_errno)?;
        match self.resolve(rel).await {
            Ok(r) => self.fs.remove(r.parent, OsStr::new(&r.name)).await?,
            Err(libc::ENOENT) => {}
            Err(e) => return Err(e),
        }
        let (parent, name) = self.parent_of(rel).await?;
        self.fs.symlink(parent, OsStr::new(name), &link_target_for_node(&target)).await.map(drop)
    }

    /// Send the whole local file: truncate to its length, then write it.
    async fn push_file(&self, rel: &str) -> Result<(), Errno> {
        let local = self.local_path(rel);
        let meta = std::fs::symlink_metadata(&local).map_err(io_errno)?;
        if meta.is_dir() {
            return Ok(());
        }
        if meta.file_type().is_symlink() {
            return self.push_link(rel).await;
        }
        let data = std::fs::read(&local).map_err(io_errno)?;
        let id = match self.resolve(rel).await {
            Ok(r) if r.attr.kind == Kind::File => r.attr.id,
            Ok(_) => return Err(libc::EISDIR),
            Err(libc::ENOENT) => {
                let (parent, name) = self.parent_of(rel).await?;
                self.fs.create(parent, OsStr::new(name), SetAttr::default(), false).await?.id
            }
            Err(e) => return Err(e),
        };
        self.fs.setattr(id, SetAttr { size: Some(data.len() as u64), ..SetAttr::default() }).await?;
        for (i, chunk) in data.chunks(CHUNK).enumerate() {
            self.fs.write(id, (i * CHUNK) as u64, chunk).await?;
        }
        Ok(())
    }

    async fn delete(&self, rel: &str) -> Result<(), Errno> {
        if components(rel).next().is_none() {
            return Err(libc::EACCES);
        }
        match self.resolve(rel).await {
            Ok(r) => match self.fs.remove(r.parent, OsStr::new(&r.name)).await {
                Ok(()) | Err(libc::ENOENT) => {}
                Err(e) => return Err(e),
            },
            Err(libc::ENOENT) => {}
            Err(e) => return Err(e),
        }
        self.dirty.lock().unwrap().retain(|d| !is_under(d, rel));
        self.removed.lock().unwrap().insert(rel.to_owned());
        Ok(())
    }

    async fn rename(&self, from: &str, to: &str) -> Result<(), Errno> {
        if from.is_empty() {
            // Moved in from outside: sent when it has landed (`Renamed`).
            return Ok(());
        }
        if to.is_empty() {
            // Out of the root is another volume to the caller: it copies and deletes instead.
            return Err(libc::EXDEV);
        }
        match self.resolve(from).await {
            Ok(src) => {
                let (to_parent, to_name) = self.parent_of(to).await?;
                self.fs.rename(src.parent, OsStr::new(&src.name), to_parent, OsStr::new(to_name)).await?;
            }
            // Made here but not yet on the filesystem: it follows its dirty mark.
            Err(libc::ENOENT) if self.dirty.lock().unwrap().iter().any(|d| is_under(d, from)) => {}
            Err(e) => return Err(e),
        }
        {
            let mut dirty = self.dirty.lock().unwrap();
            let under: Vec<String> = dirty.iter().filter(|d| is_under(d, from)).cloned().collect();
            for d in under {
                dirty.remove(&d);
                dirty.insert(moved(&d, from, to));
            }
        }
        self.removed.lock().unwrap().insert(from.to_owned());
        Ok(())
    }

    /// Send a local tree that is not on the filesystem yet (moved in, or dirty).
    fn import<'a>(&'a self, rel: &'a str) -> Pin<Box<dyn Future<Output = Result<(), Errno>> + Send + 'a>> {
        Box::pin(async move {
            let local = self.local_path(rel);
            let meta = std::fs::symlink_metadata(&local).map_err(io_errno)?;
            if meta.file_type().is_symlink() {
                return self.push_link(rel).await;
            }
            if !meta.is_dir() {
                return self.push_file(rel).await;
            }
            self.push_new(rel, true).await?;
            let mut names: Vec<String> = std::fs::read_dir(&local)
                .map_err(io_errno)?
                .filter_map(|e| e.ok().and_then(|e| e.file_name().into_string().ok()))
                .collect();
            names.sort();
            for name in names {
                self.import(&format!("{rel}\\{name}")).await?;
            }
            Ok(())
        })
    }

    /// Send every dirty change again; returns the paths that still failed. A dirty path that is
    /// gone from disk (deleted or renamed after it failed) is dropped.
    pub async fn flush(&self) -> Vec<String> {
        let mut failed = Vec::new();
        for rel in self.dirty() {
            if std::fs::symlink_metadata(self.local_path(&rel)).is_err() {
                self.dirty.lock().unwrap().remove(&rel);
                continue;
            }
            let res = self.import(&rel).await;
            if self.record(&rel, res).is_err() {
                failed.push(rel);
            }
        }
        failed
    }
}

/// What a running projection needs from its provider, whatever its filesystem type.
#[cfg_attr(not(windows), allow(dead_code))]
trait Control: Send + Sync {
    fn detach(&self);
    fn flush(&self) -> Pin<Box<dyn Future<Output = Vec<String>> + Send + '_>>;
    fn removed(&self) -> Vec<String>;
}

impl<F: Filesystem> Control for Provider<F> {
    fn detach(&self) {
        Provider::detach(self)
    }

    fn flush(&self) -> Pin<Box<dyn Future<Output = Vec<String>> + Send + '_>> {
        Box::pin(Provider::flush(self))
    }

    fn removed(&self) -> Vec<String> {
        Provider::removed(self)
    }
}

/// A filesystem with nothing in it, for clearing a root left by an earlier run.
struct Nothing;

impl Filesystem for Nothing {
    fn label(&self) -> String {
        "nothing".into()
    }
    async fn lookup(&self, _: u64, _: &OsStr) -> Result<Attr, Errno> {
        Err(libc::ENOENT)
    }
    async fn getattr(&self, _: u64) -> Result<Attr, Errno> {
        Err(libc::ENOENT)
    }
    async fn setattr(&self, _: u64, _: SetAttr) -> Result<Attr, Errno> {
        Err(libc::ENOENT)
    }
    async fn readlink(&self, _: u64) -> Result<PathBuf, Errno> {
        Err(libc::ENOENT)
    }
    async fn mkdir(&self, _: u64, _: &OsStr, _: Option<u32>) -> Result<Attr, Errno> {
        Err(libc::EROFS)
    }
    async fn remove(&self, _: u64, _: &OsStr) -> Result<(), Errno> {
        Err(libc::ENOENT)
    }
    async fn symlink(&self, _: u64, _: &OsStr, _: &Path) -> Result<Attr, Errno> {
        Err(libc::EROFS)
    }
    async fn rename(&self, _: u64, _: &OsStr, _: u64, _: &OsStr) -> Result<(), Errno> {
        Err(libc::ENOENT)
    }
    async fn read(&self, _: u64, _: u64, _: u32) -> Result<Vec<u8>, Errno> {
        Err(libc::ENOENT)
    }
    async fn write(&self, _: u64, _: u64, _: &[u8]) -> Result<(), Errno> {
        Err(libc::EROFS)
    }
    async fn readdir(&self, _: u64) -> Result<Vec<(std::ffi::OsString, Attr)>, Errno> {
        Ok(Vec::new())
    }
    async fn create(&self, _: u64, _: &OsStr, _: SetAttr, _: bool) -> Result<Attr, Errno> {
        Err(libc::EROFS)
    }
}

/// A running projection; [`Projection::stop`] ends it.
pub struct Projection {
    session: backend::Session,
}

impl Projection {
    /// Project `fs` at `root`, which must not exist yet: it is created and made a
    /// virtualization root here. ProjFS callbacks run the filesystem's calls on `rt`; call this
    /// and [`Projection::stop`] outside the runtime's async context (`spawn_blocking`).
    /// `Unsupported` where [`AVAILABLE`] is false or ProjFS is off (the error says how to turn
    /// it on).
    pub fn start<F: Filesystem>(fs: Arc<F>, root: &Path, rt: Handle) -> io::Result<Projection> {
        if !AVAILABLE {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "ProjFS exists only on Windows"));
        }
        if root.exists() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("{} exists; a projection starts in a new directory", root.display()),
            ));
        }
        backend::check()?;
        std::fs::create_dir_all(root)?;
        let started = backend::mark(root)
            .and_then(|()| backend::start(Arc::new(Provider::new(fs, root.to_path_buf())), root, rt));
        match started {
            Ok(session) => Ok(Projection { session }),
            Err(e) => {
                let _ = std::fs::remove_dir_all(root);
                Err(e)
            }
        }
    }

    /// Send what is still dirty, then stop and remove the root with everything in it, without
    /// the removal reaching the filesystem. When a change still cannot be sent, the root is
    /// kept (its written files are local) and the error names it.
    pub fn stop(self) -> io::Result<()> {
        self.session.stop()
    }
}

/// Remove a root an earlier run left (it crashed while projecting), without anything reaching a
/// filesystem: its written files are lost, as they never reached the computer.
pub fn discard(root: &Path, rt: Handle) -> io::Result<()> {
    if !root.exists() {
        return Ok(());
    }
    if !AVAILABLE || backend::check().is_err() {
        return std::fs::remove_dir_all(root);
    }
    let provider = Arc::new(Provider::new(Arc::new(Nothing), root.to_path_buf()));
    provider.detach();
    match backend::start(provider, root, rt) {
        Ok(session) => session.stop(),
        // Never made a virtualization root (stopped before `mark`): a plain directory.
        Err(_) => std::fs::remove_dir_all(root),
    }
}

#[cfg(windows)]
#[path = "projfs/windows.rs"]
mod backend;

#[cfg(not(windows))]
mod backend {
    use super::*;

    pub struct Session;

    impl Session {
        pub fn stop(self) -> io::Result<()> {
            Ok(())
        }
    }

    fn unsupported() -> io::Error {
        io::Error::new(io::ErrorKind::Unsupported, "ProjFS exists only on Windows")
    }

    pub fn check() -> io::Result<()> {
        Err(unsupported())
    }

    pub fn mark(_root: &Path) -> io::Result<()> {
        Err(unsupported())
    }

    pub fn start<F: Filesystem>(_p: Arc<Provider<F>>, _root: &Path, _rt: Handle) -> io::Result<Session> {
        Err(unsupported())
    }
}

#[cfg(test)]
#[path = "projfs/tests.rs"]
mod tests;
