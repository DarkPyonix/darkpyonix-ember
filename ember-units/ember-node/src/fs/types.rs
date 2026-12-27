//! The node's file requests and answers, as [`super`]'s operations take and return them. The
//! work receiver converts the work wire's messages to and from these (`crate::work`, SPEC
//! `FR-X9j`).

use std::path::PathBuf;

/// Largest range one read returns.
pub use ember_network::work::MAX_READ;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    File,
    Dir,
    Symlink,
    Other,
}

#[derive(Debug, Clone)]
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
    pub ino: Option<u64>,
    /// Hard link count.
    pub nlink: Option<u64>,
    /// Access time, milliseconds since the Unix epoch.
    pub atime_ms: Option<u64>,
    /// Status change time, milliseconds since the Unix epoch.
    pub ctime_ms: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct ReadRequest {
    pub path: PathBuf,
    /// First byte to return.
    pub offset: u64,
    /// Maximum bytes to return (unset and the cap: [`MAX_READ`]).
    pub len: Option<u64>,
    /// Hash the whole file.
    pub hash: bool,
}


#[derive(Debug, Clone)]
pub struct ReadResponse {
    pub path: PathBuf,
    /// Size of the whole file.
    pub size: u64,
    pub mtime_ms: Option<u64>,
    /// SHA-256 of the **whole file** (hex), the observation key of FR-S7. `None` if `hash: false`.
    pub sha256: Option<String>,
    pub offset: u64,
    pub data: Vec<u8>,
    /// True when the returned range reaches the end of the file.
    pub eof: bool,
    /// `None` on Windows.
    pub ino: Option<u64>,
}

/// Write precondition, checked under the node's write lock immediately before the rename.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Expect {
    /// The file must not exist (create-only).
    Absent,
    /// The file must exist with exactly this SHA-256 (hex).
    Sha256(String),
}

#[derive(Debug, Clone)]
pub struct WriteRequest {
    pub path: PathBuf,
    pub data: Vec<u8>,
    pub expect: Option<Expect>,
    /// Create missing parent directories (inside an allowed root).
    pub create_parents: bool,
}

#[derive(Debug, Clone)]
pub struct WriteResponse {
    pub path: PathBuf,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone)]
pub struct DirEntry {
    pub name: String,
    pub kind: FileKind,
    pub size: u64,
    pub mtime_ms: Option<u64>,
    /// Unix mode bits of the entry itself (not following a symlink).
    pub mode: Option<u32>,
    pub ino: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct ListResponse {
    pub path: PathBuf,
    /// Sorted by name.
    pub entries: Vec<DirEntry>,
}

/// The target of a symbolic link.
#[derive(Debug, Clone)]
pub struct ReadlinkResponse {
    pub path: PathBuf,
    /// The link's target exactly as stored (may be relative, may point outside the roots).
    pub target: PathBuf,
}

/// Create a symbolic link at `path` pointing to `target`. The target is stored as given and is
/// checked against the roots by [`super::symlink`].
#[derive(Debug, Clone)]
pub struct SymlinkRequest {
    pub path: PathBuf,
    pub target: PathBuf,
}

#[derive(Debug, Clone)]
pub struct MkdirRequest {
    pub path: PathBuf,
    /// Create missing parents too, and succeed if the directory already exists (`mkdir -p`).
    pub parents: bool,
    /// Permission bits for the new directory (unset: 0o777 minus the node's umask).
    pub mode: Option<u32>,
}

/// Remove a file, symbolic link (never its target) or directory.
#[derive(Debug, Clone)]
pub struct RemoveRequest {
    pub path: PathBuf,
    /// For a directory: remove its contents too (`rm -r`). Without it only an empty directory is
    /// removed (`ENOTEMPTY` otherwise).
    pub recursive: bool,
}

/// Rename (move) within the roots. Both paths name the entries themselves: a symbolic link is
/// moved, not its target.
#[derive(Debug, Clone)]
pub struct RenameRequest {
    pub from: PathBuf,
    pub to: PathBuf,
    /// Replace an existing `to` (as `rename(2)`). When false an existing `to` is
    /// `EEXIST`; the check is not atomic with the rename.
    pub overwrite: bool,
}

/// A time to set: the node's current time, or an explicit one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetTime {
    Now,
    /// Milliseconds since the Unix epoch.
    UnixMs(u64),
}

/// Change attributes in one call: what NFS `SETATTR` and FUSE `setattr` need. Fields left out
/// are unchanged. Applied in the order size, mode, times. Follows a symbolic link (like
/// `chmod(2)`, `truncate(2)`, `utimensat(2)` without `AT_SYMLINK_NOFOLLOW`).
#[derive(Debug, Clone, Default)]
pub struct SetAttrRequest {
    pub path: PathBuf,
    /// Permission bits (`chmod`).
    pub mode: Option<u32>,
    /// New length (`truncate`); extends with zeros. In place, not atomic.
    pub size: Option<u64>,
    pub atime: Option<SetTime>,
    pub mtime: Option<SetTime>,
}

/// Write `data` at `offset` into an existing regular file, in place (not atomic, unlike
/// [`WriteRequest`]): the primitive a mounted filesystem's `write` needs.
#[derive(Debug, Clone)]
pub struct PwriteRequest {
    pub path: PathBuf,
    pub offset: u64,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct GlobRequest {
    /// Directory to search under.
    pub root: PathBuf,
    /// Glob matched against the path relative to `root`; `*` does not cross `/`, `**` does.
    pub pattern: String,
    /// Skip files ignored by `.gitignore`/`.ignore` and hidden files, like `rg`.
    pub respect_ignore: bool,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct GlobResponse {
    /// Absolute paths, most recently modified first.
    pub paths: Vec<PathBuf>,
    pub truncated: bool,
}

#[derive(Debug, Clone)]
pub struct GrepRequest {
    /// File or directory to search.
    pub root: PathBuf,
    /// Regular expression (Rust `regex` syntax, as ripgrep).
    pub pattern: String,
    /// Only search files whose path relative to `root` matches this glob.
    pub glob: Option<String>,
    pub case_insensitive: bool,
    pub respect_ignore: bool,
    /// Maximum matching lines returned (unset: 1000).
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrepMatch {
    pub path: PathBuf,
    /// 1-based.
    pub line: u64,
    /// The matching line without its terminator, lossily decoded, truncated to 2000 bytes.
    pub text: String,
}

#[derive(Debug, Clone)]
pub struct GrepResponse {
    pub matches: Vec<GrepMatch>,
    pub truncated: bool,
}
