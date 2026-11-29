//! The per-user directory for Ember's unix sockets and the length check before a bind (SPEC
//! `FR-D3a`).
//!
//! A unix socket path must fit `sun_path`: 104 bytes on macOS and the BSDs, 108 on Linux, one of
//! them the closing NUL. `TMPDIR` alone is about 49 bytes on macOS and a data dir can be any
//! length, so sockets never go there. They go in one short directory:
//!
//! 1. `$EMBER_SOCKET_DIR` ([`DIR_ENV`]) when set;
//! 2. else, outside Apple systems, `$XDG_RUNTIME_DIR/ember` when that is set and leaves room for a
//!    [`NAME_BUDGET`]-byte name;
//! 3. else `/tmp/ember-<uid>` (on Android `<temp dir>/ember-<uid>`, as Android has no `/tmp`).
//!
//! The directory is created mode 0700. An existing one must be a real directory owned by this
//! user that neither group nor others may write, else it is refused ([`ensure_private_dir`]).
//! Every path is checked against the platform limit before it is handed out ([`check_len`]), so an
//! over-long one fails with [`SocketPathError::TooLong`] naming the path and the limit instead of
//! a bind error later. Windows uses named pipes; this module is unix-only.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// Overrides the socket directory. The override is still length-checked.
pub const DIR_ENV: &str = "EMBER_SOCKET_DIR";

/// The longest socket name the directory choice leaves room for. Names from [`short_name`] are
/// 22 bytes or less with a prefix of up to 5 characters.
pub const NAME_BUDGET: usize = 32;

/// Why a socket path could not be handed out.
#[derive(Debug)]
pub enum SocketPathError {
    /// The full path is longer than `sun_path` allows.
    TooLong { path: PathBuf, len: usize, max: usize },
    /// The directory exists but is not safe for sockets.
    UnsafeDir { dir: PathBuf, reason: String },
    /// The directory could not be created or inspected.
    Io { dir: PathBuf, source: io::Error },
}

impl fmt::Display for SocketPathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SocketPathError::TooLong { path, len, max } => write!(
                f,
                "unix socket path {} is {len} bytes, longer than the platform limit of {max} bytes; set {DIR_ENV} to a shorter directory",
                path.display()
            ),
            SocketPathError::UnsafeDir { dir, reason } => {
                write!(f, "socket directory {} is refused: {reason}", dir.display())
            }
            SocketPathError::Io { dir, source } => write!(f, "socket directory {}: {source}", dir.display()),
        }
    }
}

impl std::error::Error for SocketPathError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            SocketPathError::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

impl From<SocketPathError> for io::Error {
    fn from(e: SocketPathError) -> io::Error {
        let kind = match &e {
            SocketPathError::TooLong { .. } => io::ErrorKind::InvalidInput,
            SocketPathError::UnsafeDir { .. } => io::ErrorKind::PermissionDenied,
            SocketPathError::Io { source, .. } => source.kind(),
        };
        io::Error::new(kind, e.to_string())
    }
}

/// The longest socket path this platform binds: `sun_path`'s size less the closing NUL (103 on
/// macOS and the BSDs, 107 on Linux).
pub fn max_path_len() -> usize {
    // SAFETY: sockaddr_un is plain data; an all-zero value is valid and only its size is read.
    let addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    addr.sun_path.len() - 1
}

/// Fails with [`SocketPathError::TooLong`] when `path` is longer than [`max_path_len`].
pub fn check_len(path: &Path) -> Result<(), SocketPathError> {
    let len = path.as_os_str().as_bytes().len();
    let max = max_path_len();
    if len > max {
        return Err(SocketPathError::TooLong { path: path.to_path_buf(), len, max });
    }
    Ok(())
}

/// The effective user id.
pub fn uid() -> u32 {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

/// Chooses the socket directory without touching the file system (see the module docs). An
/// empty variable counts as unset.
pub fn choose_dir(override_dir: Option<&OsStr>, xdg_runtime_dir: Option<&OsStr>, uid: u32) -> PathBuf {
    if let Some(dir) = override_dir.filter(|d| !d.is_empty()) {
        return PathBuf::from(dir);
    }
    if !cfg!(target_vendor = "apple") {
        if let Some(xdg) = xdg_runtime_dir.filter(|d| !d.is_empty()) {
            let dir = Path::new(xdg).join("ember");
            if dir.as_os_str().len() + 1 + NAME_BUDGET <= max_path_len() {
                return dir;
            }
        }
    }
    let base = if cfg!(target_os = "android") { std::env::temp_dir() } else { PathBuf::from("/tmp") };
    base.join(format!("ember-{uid}"))
}

/// [`choose_dir`] over the variables `var` returns ([`DIR_ENV`], `XDG_RUNTIME_DIR`). Tests pass
/// their own `var`, so the process environment is never read or changed.
pub fn dir_from_vars(var: impl Fn(&str) -> Option<OsString>) -> PathBuf {
    choose_dir(var(DIR_ENV).as_deref(), var("XDG_RUNTIME_DIR").as_deref(), uid())
}

/// The socket directory for this process's environment, not created.
pub fn dir() -> PathBuf {
    dir_from_vars(|name| std::env::var_os(name))
}

/// Creates `dir` (and missing parents) mode 0700, or checks an existing one: it must be a real
/// directory owned by this user that neither group nor others may write. One that group or
/// others may only read or enter is tightened to 0700.
pub fn ensure_private_dir(dir: &Path) -> Result<(), SocketPathError> {
    let io_err = |source| SocketPathError::Io { dir: dir.to_path_buf(), source };
    let refuse = |reason: String| SocketPathError::UnsafeDir { dir: dir.to_path_buf(), reason };
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir).map_err(io_err)?;
    let md = std::fs::symlink_metadata(dir).map_err(io_err)?;
    if md.file_type().is_symlink() {
        return Err(refuse("it is a symbolic link".into()));
    }
    if !md.is_dir() {
        return Err(refuse("it is not a directory".into()));
    }
    let me = uid();
    if md.uid() != me {
        return Err(refuse(format!("it is owned by uid {}, not by this user (uid {me})", md.uid())));
    }
    let mode = md.mode() & 0o7777;
    if mode & 0o022 != 0 {
        return Err(refuse(format!("its mode {mode:o} lets group or others write to it")));
    }
    if mode & 0o077 != 0 {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).map_err(io_err)?;
    }
    Ok(())
}

/// `dir/name`, length-checked, with `dir` made private ([`ensure_private_dir`]). The length is
/// checked first, so an over-long path creates nothing.
pub fn socket_path_in(dir: &Path, name: &str) -> Result<PathBuf, SocketPathError> {
    let path = dir.join(name);
    check_len(&path)?;
    ensure_private_dir(dir)?;
    Ok(path)
}

/// `name` in this process's socket directory ([`dir`]), length-checked, the directory made
/// private.
pub fn socket_path(name: &str) -> Result<PathBuf, SocketPathError> {
    socket_path_in(&dir(), name)
}

/// `<dir>/<sub>/<name>`, length-checked, with both [`dir`] and its subdirectory `sub` made private.
/// A caller that hides [`dir`] from some processes can let them reach one subdirectory again (the
/// agent sandbox does so for the sockets agents use, SPEC FR-A11).
pub fn socket_path_under(sub: &str, name: &str) -> Result<PathBuf, SocketPathError> {
    socket_path_under_in(&dir(), sub, name)
}

/// [`socket_path_under`] with the socket directory `base` given (a test's own directory).
pub fn socket_path_under_in(base: &Path, sub: &str, name: &str) -> Result<PathBuf, SocketPathError> {
    let path = base.join(sub).join(name);
    check_len(&path)?;
    ensure_private_dir(base)?;
    socket_path_in(&base.join(sub), name)
}

/// `name` in `sockets` when a caller gives its own socket directory (tests do, SPEC FR-D3a),
/// else in this process's socket directory ([`socket_path`]).
pub fn socket_path_or_default(sockets: Option<&Path>, name: &str) -> Result<PathBuf, SocketPathError> {
    match sockets {
        Some(dir) => socket_path_in(dir, name),
        None => socket_path(name),
    }
}

/// A short, stable socket name for `key`: `<prefix>-<first 12 hex of SHA-256(key)>.sock`. For
/// sockets whose natural key (a directory and an id) is too long to be the name.
pub fn short_name(prefix: &str, key: &[u8]) -> String {
    let digest = Sha256::digest(key);
    format!("{prefix}-{}.sock", hex::encode(&digest[..6]))
}

/// Test support (feature `test-support`, SPEC FR-D3a): a short socket directory inside the
/// repository, so no test binds a socket under `/tmp` or the product default.
#[cfg(feature = "test-support")]
pub mod testing {
    use std::os::unix::fs::DirBuilderExt;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::OnceLock;

    /// `<main checkout>/.scratch/s`: the main checkout, not the worktree, because a worktree's
    /// path is often too deep for `sun_path`. Found with `git rev-parse --git-common-dir` from
    /// this crate's folder, which every worktree shares.
    pub fn scratch_root() -> &'static Path {
        static ROOT: OnceLock<PathBuf> = OnceLock::new();
        ROOT.get_or_init(|| {
            let out = std::process::Command::new("git")
                .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
                .current_dir(env!("CARGO_MANIFEST_DIR"))
                .output()
                .expect("git rev-parse --git-common-dir runs (tests keep their sockets in the repository)");
            assert!(out.status.success(), "git rev-parse --git-common-dir: {}", String::from_utf8_lossy(&out.stderr));
            let common = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
            let main = common.parent().expect("the common git dir has a parent").to_path_buf();
            main.join(".scratch").join("s")
        })
    }

    /// A fresh socket directory `<main checkout>/.scratch/s/<8 hex>`, mode 0700, removed with
    /// everything in it on drop. Pass [`ScratchSocketDir::path`] where an API takes a socket
    /// directory, and set it as `EMBER_SOCKET_DIR` only on child processes.
    pub struct ScratchSocketDir {
        path: PathBuf,
    }

    impl ScratchSocketDir {
        pub fn new() -> ScratchSocketDir {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let root = scratch_root();
            std::fs::DirBuilder::new().recursive(true).mode(0o700).create(root).expect("create .scratch/s");
            loop {
                let n = NEXT.fetch_add(1, Ordering::Relaxed);
                let tag = (std::process::id().wrapping_mul(2654435761)).wrapping_add(n.wrapping_mul(40503));
                let path = root.join(format!("{tag:08x}"));
                match std::fs::DirBuilder::new().mode(0o700).create(&path) {
                    Ok(()) => return ScratchSocketDir { path },
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(e) => panic!("create {}: {e}", path.display()),
                }
            }
        }

        pub fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Default for ScratchSocketDir {
        fn default() -> Self {
            Self::new()
        }
    }

    impl Drop for ScratchSocketDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A directory inside the repository for the directory checks (no test writes under `/tmp`).
    fn tempdir() -> testing::ScratchSocketDir {
        testing::ScratchSocketDir::new()
    }

    #[test]
    fn fr_d3a_test_socket_dir_is_short_private_and_in_the_repository() {
        let t = tempdir();
        let path = t.path().to_path_buf();
        assert!(path.starts_with(testing::scratch_root()));
        assert!(testing::scratch_root().ends_with(".scratch/s"));
        assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o777, 0o700);
        assert!(path.join("agent/mount-0123456789ab.sock").as_os_str().len() <= max_path_len(), "{}", path.display());
        let other = tempdir();
        assert_ne!(other.path(), path.as_path());
        drop(t);
        assert!(!path.exists(), "removed on drop");
    }

    /// Variables with only the override set.
    fn vars(dir: PathBuf) -> impl Fn(&str) -> Option<OsString> {
        move |name| (name == DIR_ENV).then(|| dir.clone().into_os_string())
    }

    #[test]
    fn fr_d3a_limit_is_sun_path_less_the_nul() {
        if cfg!(any(target_vendor = "apple", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd")) {
            assert_eq!(max_path_len(), 103);
        }
        if cfg!(any(target_os = "linux", target_os = "android")) {
            assert_eq!(max_path_len(), 107);
        }
    }

    #[test]
    fn fr_d3a_length_check_is_exact_at_the_limit() {
        let max = max_path_len();
        let at = PathBuf::from(format!("/{}", "a".repeat(max - 1)));
        assert_eq!(at.as_os_str().len(), max);
        check_len(&at).unwrap();

        let over = PathBuf::from(format!("/{}", "a".repeat(max)));
        match check_len(&over) {
            Err(SocketPathError::TooLong { path, len, max: m }) => {
                assert_eq!(path, over);
                assert_eq!(len, max + 1);
                assert_eq!(m, max);
            }
            other => panic!("expected TooLong, got {other:?}"),
        }
    }

    #[test]
    fn fr_d3a_too_long_error_names_the_path_and_the_limit() {
        let max = max_path_len();
        let over = PathBuf::from(format!("/{}", "b".repeat(max + 9)));
        let text = check_len(&over).unwrap_err().to_string();
        assert!(text.contains(&over.display().to_string()), "{text}");
        assert!(text.contains(&format!("{} bytes", max + 10)), "{text}");
        assert!(text.contains(&format!("limit of {max} bytes")), "{text}");
        assert!(text.contains(DIR_ENV), "{text}");
        let io: io::Error = check_len(&over).unwrap_err().into();
        assert_eq!(io.kind(), io::ErrorKind::InvalidInput);
        assert!(io.to_string().contains(&over.display().to_string()));
    }

    #[test]
    fn fr_d3a_over_long_path_creates_nothing() {
        let t = tempdir();
        let dir = t.path().join("never");
        let name = "n".repeat(max_path_len());
        assert!(matches!(socket_path_in(&dir, &name), Err(SocketPathError::TooLong { .. })));
        assert!(!dir.exists());
    }

    #[test]
    fn fr_d3a_new_dir_is_created_owner_only() {
        let t = tempdir();
        let dir = t.path().join("s");
        let path = socket_path_in(&dir, "x.sock").unwrap();
        assert_eq!(path, dir.join("x.sock"));
        let md = std::fs::metadata(&dir).unwrap();
        assert_eq!(md.mode() & 0o777, 0o700);
        assert_eq!(md.uid(), uid());
    }

    #[test]
    fn fr_d3a_world_or_group_writable_dir_is_refused() {
        for mode in [0o777, 0o770, 0o702] {
            let t = tempdir();
            let dir = t.path().join("w");
            std::fs::create_dir(&dir).unwrap();
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode)).unwrap();
            match ensure_private_dir(&dir) {
                Err(SocketPathError::UnsafeDir { dir: d, reason }) => {
                    assert_eq!(d, dir);
                    assert!(reason.contains("write"), "{reason}");
                }
                other => panic!("mode {mode:o}: expected UnsafeDir, got {other:?}"),
            }
        }
    }

    #[test]
    fn fr_d3a_readable_dir_is_tightened_to_owner_only() {
        let t = tempdir();
        let dir = t.path().join("r");
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        ensure_private_dir(&dir).unwrap();
        assert_eq!(std::fs::metadata(&dir).unwrap().mode() & 0o777, 0o700);
    }

    #[test]
    fn fr_d3a_dir_owned_by_another_user_is_refused() {
        if uid() == 0 {
            return; // root owns "/"; there is no foreign directory to try.
        }
        match ensure_private_dir(Path::new("/")) {
            Err(SocketPathError::UnsafeDir { reason, .. }) => assert!(reason.contains("owned by uid"), "{reason}"),
            other => panic!("expected UnsafeDir, got {other:?}"),
        }
    }

    #[test]
    fn fr_d3a_symlinked_dir_is_refused() {
        let t = tempdir();
        let real = t.path().join("real");
        std::fs::create_dir(&real).unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o700)).unwrap();
        let link = t.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        match ensure_private_dir(&link) {
            Err(SocketPathError::UnsafeDir { reason, .. }) => assert!(reason.contains("symbolic link"), "{reason}"),
            other => panic!("expected UnsafeDir, got {other:?}"),
        }
    }

    #[test]
    fn fr_d3a_override_is_used_and_still_checked() {
        let t = tempdir();
        let short = t.path().join("o");
        assert_eq!(dir_from_vars(vars(short.clone())), short);
        socket_path_in(&dir_from_vars(vars(short.clone())), "a.sock").unwrap();

        let long = t.path().join("d".repeat(max_path_len()));
        let chosen = dir_from_vars(vars(long.clone()));
        assert_eq!(chosen, long);
        assert!(matches!(socket_path_in(&chosen, "a.sock"), Err(SocketPathError::TooLong { .. })));
    }

    #[test]
    fn fr_d3a_default_dir_is_short_and_ignores_tmpdir() {
        let deep = format!("/{}", "t".repeat(120));
        let var = |name: &str| match name {
            "TMPDIR" => Some(OsString::from(&deep)),
            _ => None,
        };
        let dir = dir_from_vars(var);
        assert!(!dir.starts_with(&deep), "{}", dir.display());
        if !cfg!(target_os = "android") {
            assert_eq!(dir, PathBuf::from(format!("/tmp/ember-{}", uid())));
        }
        assert!(dir.as_os_str().len() + 1 + NAME_BUDGET <= max_path_len());
    }

    #[test]
    fn fr_d3a_xdg_runtime_dir_is_used_on_linux_when_short() {
        let chosen = choose_dir(None, Some(OsStr::new("/run/user/1000")), 1000);
        if cfg!(target_vendor = "apple") {
            assert_eq!(chosen, PathBuf::from("/tmp/ember-1000"));
        } else {
            assert_eq!(chosen, PathBuf::from("/run/user/1000/ember"));
        }
        let long = format!("/{}", "x".repeat(90));
        let chosen = choose_dir(None, Some(OsStr::new(&long)), 1000);
        assert!(!chosen.starts_with(&long), "a runtime dir with no room for a name is skipped");
        assert_eq!(choose_dir(Some(OsStr::new("")), None, 7), choose_dir(None, None, 7));
    }

    #[test]
    fn fr_d3a_subdirectory_name_fits_the_budget() {
        // `agent/mount-<12 hex>.sock`, the longest name the server uses.
        assert!("agent/mount-0123456789ab.sock".len() <= NAME_BUDGET);
    }

    #[test]
    fn fr_d3a_short_name_is_short_and_stable() {
        let a = short_name("shim", b"/some/very/long/dir\0session-id");
        assert_eq!(a, short_name("shim", b"/some/very/long/dir\0session-id"));
        assert_ne!(a, short_name("shim", b"/other\0session-id"));
        assert!(a.starts_with("shim-") && a.ends_with(".sock"));
        assert_eq!(a.len(), "shim-".len() + 12 + ".sock".len());
        assert!(a.len() <= NAME_BUDGET);
    }
}
