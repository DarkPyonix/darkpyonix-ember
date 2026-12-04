//! File helpers that need no path policy: SHA-256 of a file, a reader or bytes, the modification
//! time in milliseconds, and the portable name of an OS error number.
//!
//! All functions are blocking.

use std::fs::{File, Metadata};
use std::io::{self, Read};
use std::path::Path;
use std::time::UNIX_EPOCH;

use sha2::{Digest, Sha256};

/// Modification time in milliseconds since the Unix epoch.
pub fn mtime_ms(m: &Metadata) -> Option<u64> {
    m.modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_millis() as u64)
}

/// SHA-256 of the file at `path`, as lowercase hex.
pub fn sha256_file(path: &Path) -> io::Result<String> {
    sha256_reader(&mut File::open(path)?)
}

/// SHA-256 of everything `f` yields from its current position.
pub fn sha256_reader(f: &mut impl Read) -> io::Result<String> {
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex::encode(h.finalize()))
}

pub fn sha256_bytes(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

/// The portable name of an OS error number, for the `errno` field of a node error body.
pub fn errno_name(raw: i32) -> Option<&'static str> {
    Some(match raw {
        libc::EPERM => "EPERM",
        libc::ENOENT => "ENOENT",
        libc::EIO => "EIO",
        libc::EACCES => "EACCES",
        libc::EBUSY => "EBUSY",
        libc::EEXIST => "EEXIST",
        libc::EXDEV => "EXDEV",
        libc::ENOTDIR => "ENOTDIR",
        libc::EISDIR => "EISDIR",
        libc::EINVAL => "EINVAL",
        #[cfg(unix)]
        libc::ETXTBSY => "ETXTBSY",
        libc::EFBIG => "EFBIG",
        libc::ENOSPC => "ENOSPC",
        libc::EROFS => "EROFS",
        libc::EMLINK => "EMLINK",
        libc::ENAMETOOLONG => "ENAMETOOLONG",
        libc::ENOTEMPTY => "ENOTEMPTY",
        #[cfg(unix)]
        libc::ELOOP => "ELOOP",
        #[cfg(unix)]
        libc::EDQUOT => "EDQUOT",
        #[cfg(unix)]
        libc::ENOTSUP => "ENOTSUP",
        _ => return None,
    })
}

/// [`errno_name`] for an I/O error, falling back to its kind when it carries no OS error.
pub fn io_errno(e: &io::Error) -> Option<&'static str> {
    if let Some(n) = e.raw_os_error().and_then(errno_name) {
        return Some(n);
    }
    Some(match e.kind() {
        io::ErrorKind::NotFound => "ENOENT",
        io::ErrorKind::PermissionDenied => "EACCES",
        io::ErrorKind::AlreadyExists => "EEXIST",
        io::ErrorKind::InvalidInput => "EINVAL",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_of_bytes_reader_and_file_agree() {
        let empty = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        assert_eq!(sha256_bytes(b""), empty);
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("f");
        std::fs::write(&p, b"hello").unwrap();
        assert_eq!(sha256_file(&p).unwrap(), sha256_bytes(b"hello"));
        assert_eq!(
            sha256_reader(&mut &b"hello"[..]).unwrap(),
            sha256_bytes(b"hello")
        );
    }

    #[test]
    fn errno_names_are_portable() {
        assert_eq!(errno_name(libc::ENOENT), Some("ENOENT"));
        assert_eq!(
            io_errno(&io::Error::from(io::ErrorKind::NotFound)),
            Some("ENOENT")
        );
        assert_eq!(io_errno(&io::Error::other("x")), None);
    }
}
