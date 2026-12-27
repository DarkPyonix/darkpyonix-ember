//! File work (SPEC `FR-X9j`): the `Fs*` kinds, carried out by the node's file operations
//! ([`crate::fs`]) under its path policy, exactly as its HTTP file routes did.
//!
//! The unary kinds answer one `Output`. A read answers its head and then its bytes in chunks,
//! which the receiver sends ([`read`] returns both). A write or pwrite first takes its bytes from
//! `FileChunk` inputs ([`receive`]) and then acts ([`write`]). A watch ([`watch`]) streams the
//! changes of one path until the server cancels or drops it. Everything that changes the tree
//! holds the node's write lock, so it never interleaves with a write's precondition check and
//! rename.

use std::io;
use std::path::{Path, PathBuf};

use ember_network::work as wire;
use ember_network::work::{fs_write, input, output, set_time, work, RefusalCode};

use super::{out, Inputs, Outputs};
use crate::api::Node;
use crate::fs::{self, FsError};
use crate::fs_watch::{ChangeKind, Next, WatchRefusal, Watching};
use crate::policy::PolicyError;

/// The refusal for a failed file operation: the code its HTTP route answered with, and the
/// portable errno name.
pub(super) fn refusal(error: &FsError) -> wire::Output {
    let errno = error.errno();
    let bad_path = |io: &io::Error| {
        io.kind() == io::ErrorKind::InvalidInput
            || matches!(ember_platform::fs::io_errno(io), Some("ENOTDIR" | "EINVAL" | "ENAMETOOLONG" | "ELOOP"))
    };
    let code = match error {
        FsError::Policy(PolicyError::NotAbsolute(_)) => RefusalCode::BadRequest,
        FsError::Policy(PolicyError::Outside(_)) => RefusalCode::ForbiddenPath,
        FsError::Policy(PolicyError::Io(_, io)) | FsError::Io(io) if io.kind() == io::ErrorKind::NotFound => {
            RefusalCode::NotFound
        }
        FsError::Policy(PolicyError::Io(_, io)) if bad_path(io) => RefusalCode::BadRequest,
        FsError::Policy(PolicyError::Io(..)) => RefusalCode::Internal,
        FsError::Io(_) => match errno {
            Some("EEXIST" | "ENOTEMPTY") => RefusalCode::Conflict,
            Some("ENOTDIR" | "EISDIR" | "EINVAL" | "ENAMETOOLONG" | "ELOOP") => RefusalCode::BadRequest,
            _ => RefusalCode::Internal,
        },
        FsError::BadRequest(_) => RefusalCode::BadRequest,
        FsError::Precondition { actual, .. } => {
            let mut refused = wire::refused(RefusalCode::PreconditionFailed, error.to_string());
            if let Some(output::Kind::Refused(r)) = refused.kind.as_mut() {
                r.actual_sha256 = actual.clone();
            }
            return refused;
        }
    };
    wire::refused_errno(code, error.to_string(), errno)
}

/// Runs a blocking file operation on the blocking pool and answers its result as `answer` says.
async fn blocking<T: Send + 'static>(
    operation: impl FnOnce() -> Result<T, FsError> + Send + 'static,
    answer: impl FnOnce(T) -> output::Kind,
) -> wire::Output {
    match tokio::task::spawn_blocking(operation).await {
        Ok(Ok(value)) => out(answer(value)),
        Ok(Err(error)) => refusal(&error),
        Err(error) => wire::refused(RefusalCode::Internal, error.to_string()),
    }
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn file_kind(kind: fs::FileKind) -> i32 {
    (match kind {
        fs::FileKind::File => wire::FileKind::File,
        fs::FileKind::Dir => wire::FileKind::Dir,
        fs::FileKind::Symlink => wire::FileKind::Symlink,
        fs::FileKind::Other => wire::FileKind::Other,
    }) as i32
}

fn stat(s: fs::Stat) -> output::Kind {
    output::Kind::FileStat(wire::FileStat {
        path: text(&s.path),
        kind: file_kind(s.kind),
        size: s.size,
        mtime_ms: s.mtime_ms,
        mode: s.mode,
        readonly: s.readonly,
        ino: s.ino,
        nlink: s.nlink,
        atime_ms: s.atime_ms,
        ctime_ms: s.ctime_ms,
    })
}

fn set_time(time: Option<wire::SetTime>) -> Option<fs::SetTime> {
    match time?.kind? {
        set_time::Kind::Now(_) => Some(fs::SetTime::Now),
        set_time::Kind::UnixMs(ms) => Some(fs::SetTime::UnixMs(ms)),
    }
}

fn done(_: ()) -> output::Kind {
    output::Kind::Done(wire::Done {})
}

/// The unary file kinds: everything but read, write and pwrite.
pub(super) async fn unary(node: &Node, kind: work::Kind) -> wire::Output {
    let n = node.clone();
    match kind {
        work::Kind::FsStat(r) => blocking(move || fs::stat(n.policy(), Path::new(&r.path)), stat).await,
        work::Kind::FsLstat(r) => blocking(move || fs::lstat(n.policy(), Path::new(&r.path)), stat).await,
        work::Kind::FsList(r) => {
            blocking(move || fs::list(n.policy(), Path::new(&r.path)), |listing| {
                output::Kind::DirListing(wire::DirListing {
                    path: text(&listing.path),
                    entries: listing
                        .entries
                        .into_iter()
                        .map(|e| wire::DirEntry {
                            name: e.name,
                            kind: file_kind(e.kind),
                            size: e.size,
                            mtime_ms: e.mtime_ms,
                            mode: e.mode,
                            ino: e.ino,
                        })
                        .collect(),
                })
            })
            .await
        }
        work::Kind::FsReadlink(r) => {
            blocking(move || fs::readlink(n.policy(), Path::new(&r.path)), |link| {
                output::Kind::LinkTarget(wire::LinkTarget { path: text(&link.path), target: text(&link.target) })
            })
            .await
        }
        work::Kind::FsGlob(r) => {
            let request = fs::GlobRequest {
                root: r.root.into(),
                pattern: r.pattern,
                respect_ignore: r.respect_ignore,
                limit: r.limit.map(|limit| limit as usize),
            };
            blocking(move || fs::glob(n.policy(), &request), |found| {
                output::Kind::GlobMatches(wire::GlobMatches {
                    paths: found.paths.iter().map(|p| text(p)).collect(),
                    truncated: found.truncated,
                })
            })
            .await
        }
        work::Kind::FsGrep(r) => {
            let request = fs::GrepRequest {
                root: r.root.into(),
                pattern: r.pattern,
                glob: r.glob,
                case_insensitive: r.case_insensitive,
                respect_ignore: r.respect_ignore,
                limit: r.limit.map(|limit| limit as usize),
            };
            blocking(move || fs::grep(n.policy(), &request), |found| {
                output::Kind::GrepMatches(wire::GrepMatches {
                    matches: found
                        .matches
                        .into_iter()
                        .map(|m| wire::GrepMatch { path: text(&m.path), line: m.line, text: m.text })
                        .collect(),
                    truncated: found.truncated,
                })
            })
            .await
        }
        changing => {
            let _guard = node.write_lock().lock().await;
            match changing {
                work::Kind::FsMkdir(r) => {
                    let request = fs::MkdirRequest { path: r.path.into(), parents: r.parents, mode: r.mode };
                    blocking(move || fs::mkdir(n.policy(), &request), stat).await
                }
                work::Kind::FsRemove(r) => {
                    let request = fs::RemoveRequest { path: r.path.into(), recursive: r.recursive };
                    blocking(move || fs::remove(n.policy(), &request), done).await
                }
                work::Kind::FsRename(r) => {
                    let request = fs::RenameRequest { from: r.from.into(), to: r.to.into(), overwrite: r.overwrite };
                    blocking(move || fs::rename(n.policy(), &request), done).await
                }
                work::Kind::FsSymlink(r) => {
                    let request = fs::SymlinkRequest { path: r.path.into(), target: r.target.into() };
                    blocking(move || fs::symlink(n.policy(), &request), stat).await
                }
                work::Kind::FsSetattr(r) => {
                    let request = fs::SetAttrRequest {
                        path: r.path.into(),
                        mode: r.mode,
                        size: r.size,
                        atime: set_time(r.atime),
                        mtime: set_time(r.mtime),
                    };
                    blocking(move || fs::setattr(n.policy(), &request), stat).await
                }
                other => wire::refused(
                    RefusalCode::Internal,
                    format!("{} is not unary file work", wire::work_name(&other)),
                ),
            }
        }
    }
}

/// Reads the range `read` names: the head to answer first and the bytes its chunks carry.
pub(super) async fn read(node: &Node, read: wire::FsRead) -> Result<(wire::FileReadHead, Vec<u8>), Box<wire::Output>> {
    let n = node.clone();
    let request = fs::ReadRequest { path: PathBuf::from(read.path), offset: read.offset, len: read.len, hash: read.hash };
    match tokio::task::spawn_blocking(move || fs::read(n.policy(), &request)).await {
        Ok(Ok(r)) => {
            let head = wire::FileReadHead {
                path: text(&r.path),
                size: r.size,
                mtime_ms: r.mtime_ms,
                sha256: r.sha256,
                offset: r.offset,
                len: r.data.len() as u64,
                eof: r.eof,
                ino: r.ino,
            };
            Ok((head, r.data))
        }
        Ok(Err(error)) => Err(Box::new(refusal(&error))),
        Err(error) => Err(Box::new(wire::refused(RefusalCode::Internal, error.to_string()))),
    }
}

/// Takes the bytes of a write, pwrite, transfer write (`FR-X9d`) or VSIX from its `FileChunk` inputs:
/// exactly the size it names, in order from its offset (0 for a write), at most
/// [`wire::MAX_WRITE`].
pub(super) async fn receive(kind: &work::Kind, inputs: &mut Inputs) -> Result<Vec<u8>, Box<wire::Output>> {
    let (size, start) = match kind {
        work::Kind::FsWrite(w) => (w.size, 0),
        work::Kind::FsPwrite(p) => (p.size, p.offset),
        work::Kind::TransferWrite(t) => (t.size, t.offset),
        work::Kind::OseVsixPut(v) => (v.size, 0),
        other => {
            return Err(Box::new(wire::refused(RefusalCode::Internal, format!("{} takes no file data", wire::work_name(other)))))
        }
    };
    if size > wire::MAX_WRITE {
        return Err(Box::new(wire::refused_errno(
            RefusalCode::TooLarge,
            format!("a write of {size} bytes is over the {} byte limit", wire::MAX_WRITE),
            Some("EFBIG"),
        )));
    }
    let bad = |message: String| Box::new(wire::refused_errno(RefusalCode::BadRequest, message, Some("EINVAL")));
    let mut data = Vec::with_capacity(size.min(4 << 20) as usize);
    while (data.len() as u64) < size {
        let input = match inputs.recv().await {
            Some(Ok(input)) => input,
            Some(Err(error)) => return Err(Box::new(error.refusal())),
            None => return Err(bad(format!("the stream ended after {} of {size} bytes", data.len()))),
        };
        match wire::input_for(kind, &input)? {
            input::Kind::FileChunk(chunk) => {
                let at = start + data.len() as u64;
                if chunk.offset != at {
                    return Err(bad(format!("a chunk at offset {} where {at} was next", chunk.offset)));
                }
                if (data.len() + chunk.data.len()) as u64 > size {
                    return Err(bad(format!("more bytes than the {size} the write names")));
                }
                data.extend_from_slice(&chunk.data);
            }
            input::Kind::Cancel(_) => return Err(Box::new(wire::refused(RefusalCode::BadRequest, "the write was cancelled"))),
            other => return Err(Box::new(wire::refused(RefusalCode::WrongInput, format!("{other:?} is not file data")))),
        }
    }
    Ok(data)
}

/// Carries out a write or pwrite with its bytes, under the write lock.
pub(super) async fn write(node: &Node, kind: work::Kind, data: Vec<u8>) -> wire::Output {
    let _guard = node.write_lock().lock().await;
    let n = node.clone();
    match kind {
        work::Kind::FsWrite(w) => {
            let expect = match w.expect {
                None => None,
                Some(fs_write::Expect::Absent(_)) => Some(fs::Expect::Absent),
                Some(fs_write::Expect::Sha256(sha256)) => Some(fs::Expect::Sha256(sha256)),
            };
            let request = fs::WriteRequest { path: w.path.into(), data, expect, create_parents: w.create_parents };
            blocking(move || fs::write(n.policy(), &request), |written| {
                output::Kind::FileWritten(wire::FileWritten {
                    path: text(&written.path),
                    size: written.size,
                    sha256: written.sha256,
                })
            })
            .await
        }
        work::Kind::FsPwrite(p) => {
            let request = fs::PwriteRequest { path: p.path.into(), offset: p.offset, data };
            blocking(move || fs::pwrite(n.policy(), &request), stat).await
        }
        other => wire::refused(RefusalCode::Internal, format!("{} takes no file data", wire::work_name(&other))),
    }
}

/// Runs one `FsWatch`: `watching` or the refusal, then its changes and overflows until the server
/// sends `Cancel`, drops the stream, or the stream fails.
pub(super) async fn watch(node: &Node, watch: wire::FsWatch, inputs: &mut Inputs, out: &mut Outputs) {
    let mut watching = match Watching::open(node, Path::new(&watch.path), watch.recursive) {
        Ok(watching) => watching,
        Err((refusal, message)) => {
            let (code, errno) = match refusal {
                WatchRefusal::BadRequest => (RefusalCode::BadRequest, "EINVAL"),
                WatchRefusal::ForbiddenPath => (RefusalCode::ForbiddenPath, "EACCES"),
                WatchRefusal::NotFound => (RefusalCode::NotFound, "ENOENT"),
                WatchRefusal::TooManyWatches => (RefusalCode::Conflict, "ENOSPC"),
                WatchRefusal::WatchFailed => (RefusalCode::Internal, "EIO"),
            };
            let _ = out.send(&wire::refused_errno(code, message, Some(errno))).await;
            return;
        }
    };
    if out.send(&out_watch(wire::fs_watch_event::Kind::Watching(text(watching.root())))).await.is_err() {
        return;
    }
    let kind = work::Kind::FsWatch(watch);
    loop {
        tokio::select! {
            input = inputs.recv() => match input {
                Some(Ok(input)) => match wire::input_for(&kind, &input) {
                    // Cancel is the only input a watch takes.
                    Ok(_) => return,
                    Err(refusal) => {
                        let _ = out.send(&refusal).await;
                        return;
                    }
                },
                Some(Err(error)) => {
                    let _ = out.send(&error.refusal()).await;
                    return;
                }
                // The server dropped the stream.
                None => return,
            },
            next = watching.next() => {
                let kind = match next {
                    Next::Changes(events) => wire::fs_watch_event::Kind::Changes(wire::FsChanges {
                        events: events
                            .into_iter()
                            .map(|e| wire::FsChange {
                                kind: change_kind(e.kind) as i32,
                                path: text(&e.path),
                                to: e.to.as_deref().map(text),
                            })
                            .collect(),
                    }),
                    Next::Overflow => wire::fs_watch_event::Kind::Overflow(wire::Empty {}),
                };
                if out.send(&out_watch(kind)).await.is_err() {
                    return;
                }
            }
        }
    }
}

fn out_watch(kind: wire::fs_watch_event::Kind) -> wire::Output {
    out(output::Kind::FsWatchEvent(wire::FsWatchEvent { kind: Some(kind) }))
}

fn change_kind(kind: ChangeKind) -> wire::FsChangeKind {
    match kind {
        ChangeKind::Created => wire::FsChangeKind::Created,
        ChangeKind::Changed => wire::FsChangeKind::Changed,
        ChangeKind::Removed => wire::FsChangeKind::Removed,
        ChangeKind::Renamed => wire::FsChangeKind::Renamed,
    }
}
