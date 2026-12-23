//! The JSON bodies of the server's file relay (`/api/computers/{id}/fs/{op}`, SPEC `FR-W4`): the
//! requests a client sends and the answers it gets, unchanged from when the relay passed the
//! node's own JSON through. The relay converts them to and from file work (SPEC `FR-X9j`). Byte
//! payloads are base64 strings.

use std::path::PathBuf;

use ember_network::work as wire;
use ember_platform::types::b64;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PathRequest {
    pub path: PathBuf,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FileKind {
    File,
    Dir,
    Symlink,
    Other,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Stat {
    /// The canonical path (symlinks resolved; for `lstat`, the parent's canonical path plus the
    /// final component as given).
    pub path: PathBuf,
    pub kind: FileKind,
    pub size: u64,
    /// Modification time, milliseconds since the Unix epoch.
    pub mtime_ms: Option<u64>,
    /// Unix permission bits.
    pub mode: u32,
    pub readonly: bool,
    /// Inode number on the node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ino: Option<u64>,
    /// Hard link count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nlink: Option<u64>,
    /// Access time, milliseconds since the Unix epoch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub atime_ms: Option<u64>,
    /// Status change time, milliseconds since the Unix epoch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ctime_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadRequest {
    pub path: PathBuf,
    /// First byte to return (default 0).
    #[serde(default)]
    pub offset: u64,
    /// Maximum bytes to return (default and cap: the node's 16 MiB, `ember_network::work::MAX_READ`).
    #[serde(default)]
    pub len: Option<u64>,
    /// Hash the whole file (default true). Turn off for large files when only a range is needed.
    #[serde(default = "yes")]
    pub hash: bool,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadResponse {
    pub path: PathBuf,
    /// Size of the whole file.
    pub size: u64,
    pub mtime_ms: Option<u64>,
    /// SHA-256 of the **whole file** (hex), the observation key of FR-S7. `None` if `hash: false`.
    pub sha256: Option<String>,
    pub offset: u64,
    #[serde(with = "b64")]
    pub data: Vec<u8>,
    /// True when the returned range reaches the end of the file.
    pub eof: bool,
}

/// Write precondition, checked under the node's write lock immediately before the rename.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case", tag = "kind", content = "sha256")]
pub enum Expect {
    /// The file must not exist (create-only).
    Absent,
    /// The file must exist with exactly this SHA-256 (hex).
    Sha256(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WriteRequest {
    pub path: PathBuf,
    #[serde(with = "b64")]
    pub data: Vec<u8>,
    #[serde(default)]
    pub expect: Option<Expect>,
    /// Create missing parent directories (inside an allowed root).
    #[serde(default)]
    pub create_parents: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WriteResponse {
    pub path: PathBuf,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirEntry {
    pub name: String,
    pub kind: FileKind,
    pub size: u64,
    pub mtime_ms: Option<u64>,
    /// Unix mode bits of the entry itself (not following a symlink).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ino: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListResponse {
    pub path: PathBuf,
    /// Sorted by name.
    pub entries: Vec<DirEntry>,
}

/// `POST /api/computers/{id}/fs/readlink` response.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadlinkResponse {
    pub path: PathBuf,
    /// The link's target exactly as stored (may be relative, may point outside the roots).
    pub target: PathBuf,
}

/// Create a symbolic link at `path` pointing to `target`. The target is stored as given and is
/// checked against the node's roots.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SymlinkRequest {
    pub path: PathBuf,
    pub target: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MkdirRequest {
    pub path: PathBuf,
    /// Create missing parents too, and succeed if the directory already exists (`mkdir -p`).
    #[serde(default)]
    pub parents: bool,
    /// Permission bits for the new directory (default 0o777 minus the node's umask).
    #[serde(default)]
    pub mode: Option<u32>,
}

/// Remove a file, symbolic link (never its target) or directory.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoveRequest {
    pub path: PathBuf,
    /// For a directory: remove its contents too (`rm -r`). Without it only an empty directory is
    /// removed (`ENOTEMPTY` otherwise).
    #[serde(default)]
    pub recursive: bool,
}

/// Rename (move) within the roots. Both paths name the entries themselves: a symbolic link is
/// moved, not its target.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenameRequest {
    pub from: PathBuf,
    pub to: PathBuf,
    /// Replace an existing `to` (default true, as `rename(2)`). When false an existing `to` is
    /// `EEXIST`; the check is not atomic with the rename.
    #[serde(default = "yes")]
    pub overwrite: bool,
}

/// A time to set: the node's current time, or an explicit one.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case", tag = "kind", content = "ms")]
pub enum SetTime {
    Now,
    /// Milliseconds since the Unix epoch.
    UnixMs(u64),
}

/// Change attributes in one call: what NFS `SETATTR` and FUSE `setattr` need. Fields left out
/// are unchanged. Applied in the order size, mode, times. Follows a symbolic link (like
/// `chmod(2)`, `truncate(2)`, `utimensat(2)` without `AT_SYMLINK_NOFOLLOW`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SetAttrRequest {
    pub path: PathBuf,
    /// Permission bits (`chmod`).
    #[serde(default)]
    pub mode: Option<u32>,
    /// New length (`truncate`); extends with zeros. In place, not atomic.
    #[serde(default)]
    pub size: Option<u64>,
    #[serde(default)]
    pub atime: Option<SetTime>,
    #[serde(default)]
    pub mtime: Option<SetTime>,
}

/// Write `data` at `offset` into an existing regular file, in place (not atomic, unlike
/// [`WriteRequest`]): the primitive a mounted filesystem's `write` needs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PwriteRequest {
    pub path: PathBuf,
    pub offset: u64,
    #[serde(with = "b64")]
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GlobRequest {
    /// Directory to search under.
    pub root: PathBuf,
    /// Glob matched against the path relative to `root`; `*` does not cross `/`, `**` does.
    pub pattern: String,
    /// Skip files ignored by `.gitignore`/`.ignore` and hidden files (default true, like `rg`).
    #[serde(default = "yes")]
    pub respect_ignore: bool,
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GlobResponse {
    /// Absolute paths, most recently modified first.
    pub paths: Vec<PathBuf>,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GrepRequest {
    /// File or directory to search.
    pub root: PathBuf,
    /// Regular expression (Rust `regex` syntax, as ripgrep).
    pub pattern: String,
    /// Only search files whose path relative to `root` matches this glob.
    #[serde(default)]
    pub glob: Option<String>,
    #[serde(default)]
    pub case_insensitive: bool,
    #[serde(default = "yes")]
    pub respect_ignore: bool,
    /// Maximum matching lines returned (default 1000).
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GrepMatch {
    pub path: PathBuf,
    /// 1-based.
    pub line: u64,
    /// The matching line without its terminator, lossily decoded, truncated to 2000 bytes.
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GrepResponse {
    pub matches: Vec<GrepMatch>,
    pub truncated: bool,
}

// ---------------------------------------------------------------------------------------------
// To and from file work (SPEC FR-X9j)


/// A path as the work wire carries it.
pub(super) fn text(path: &std::path::Path) -> String {
    path.to_string_lossy().into_owned()
}

fn kind(kind: i32) -> FileKind {
    match wire::FileKind::try_from(kind) {
        Ok(wire::FileKind::File) => FileKind::File,
        Ok(wire::FileKind::Dir) => FileKind::Dir,
        Ok(wire::FileKind::Symlink) => FileKind::Symlink,
        _ => FileKind::Other,
    }
}

impl From<wire::FileStat> for Stat {
    fn from(s: wire::FileStat) -> Stat {
        Stat {
            path: s.path.into(),
            kind: kind(s.kind),
            size: s.size,
            mtime_ms: s.mtime_ms,
            mode: s.mode,
            readonly: s.readonly,
            ino: s.ino,
            nlink: s.nlink,
            atime_ms: s.atime_ms,
            ctime_ms: s.ctime_ms,
        }
    }
}

impl From<wire::DirListing> for ListResponse {
    fn from(l: wire::DirListing) -> ListResponse {
        ListResponse {
            path: l.path.into(),
            entries: l
                .entries
                .into_iter()
                .map(|e| DirEntry { kind: kind(e.kind), name: e.name, size: e.size, mtime_ms: e.mtime_ms, mode: e.mode, ino: e.ino })
                .collect(),
        }
    }
}

impl From<ember_network::work::client::FileRead> for ReadResponse {
    fn from(r: ember_network::work::client::FileRead) -> ReadResponse {
        ReadResponse {
            path: r.head.path.into(),
            size: r.head.size,
            mtime_ms: r.head.mtime_ms,
            sha256: r.head.sha256,
            offset: r.head.offset,
            data: r.data,
            eof: r.head.eof,
        }
    }
}

impl From<wire::FileWritten> for WriteResponse {
    fn from(w: wire::FileWritten) -> WriteResponse {
        WriteResponse { path: w.path.into(), size: w.size, sha256: w.sha256 }
    }
}

impl From<wire::LinkTarget> for ReadlinkResponse {
    fn from(l: wire::LinkTarget) -> ReadlinkResponse {
        ReadlinkResponse { path: l.path.into(), target: l.target.into() }
    }
}

impl From<wire::GlobMatches> for GlobResponse {
    fn from(g: wire::GlobMatches) -> GlobResponse {
        GlobResponse { paths: g.paths.into_iter().map(PathBuf::from).collect(), truncated: g.truncated }
    }
}

impl From<wire::GrepMatches> for GrepResponse {
    fn from(g: wire::GrepMatches) -> GrepResponse {
        GrepResponse {
            matches: g.matches.into_iter().map(|m| GrepMatch { path: m.path.into(), line: m.line, text: m.text }).collect(),
            truncated: g.truncated,
        }
    }
}

fn set_time(time: Option<SetTime>) -> Option<wire::SetTime> {
    let kind = match time? {
        SetTime::Now => wire::set_time::Kind::Now(wire::Empty {}),
        SetTime::UnixMs(ms) => wire::set_time::Kind::UnixMs(ms),
    };
    Some(wire::SetTime { kind: Some(kind) })
}

fn limit(limit: Option<usize>) -> Option<u32> {
    limit.map(|l| l.min(u32::MAX as usize) as u32)
}

impl ReadRequest {
    pub(super) fn work(&self) -> wire::FsRead {
        wire::FsRead { path: text(&self.path), offset: self.offset, len: self.len, hash: self.hash }
    }
}

impl WriteRequest {
    pub(super) fn work(&self) -> wire::FsWrite {
        let expect = self.expect.clone().map(|expect| match expect {
            Expect::Absent => wire::fs_write::Expect::Absent(wire::Empty {}),
            Expect::Sha256(sha256) => wire::fs_write::Expect::Sha256(sha256),
        });
        wire::FsWrite { path: text(&self.path), size: self.data.len() as u64, expect, create_parents: self.create_parents }
    }
}

impl SetAttrRequest {
    pub(super) fn work(&self) -> wire::FsSetattr {
        wire::FsSetattr {
            path: text(&self.path),
            mode: self.mode,
            size: self.size,
            atime: set_time(self.atime),
            mtime: set_time(self.mtime),
        }
    }
}

impl MkdirRequest {
    pub(super) fn work(&self) -> wire::FsMkdir {
        wire::FsMkdir { path: text(&self.path), parents: self.parents, mode: self.mode }
    }
}

impl RenameRequest {
    pub(super) fn work(&self) -> wire::FsRename {
        wire::FsRename { from: text(&self.from), to: text(&self.to), overwrite: self.overwrite }
    }
}

impl GlobRequest {
    pub(super) fn work(&self) -> wire::FsGlob {
        wire::FsGlob { root: text(&self.root), pattern: self.pattern.clone(), respect_ignore: self.respect_ignore, limit: limit(self.limit) }
    }
}

impl GrepRequest {
    pub(super) fn work(&self) -> wire::FsGrep {
        wire::FsGrep {
            root: text(&self.root),
            pattern: self.pattern.clone(),
            glob: self.glob.clone(),
            case_insensitive: self.case_insensitive,
            respect_ignore: self.respect_ignore,
            limit: limit(self.limit),
        }
    }
}
