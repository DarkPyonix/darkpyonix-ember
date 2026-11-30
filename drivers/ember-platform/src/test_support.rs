//! Test support (feature `test-support`, SPEC FR-D3a): a short socket directory inside the
//! repository, so no test binds a socket under `/tmp` or the product default. Units turn the
//! feature on in their dev-dependencies only.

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

/// A fresh socket directory `<main checkout>/.scratch/s/<8 hex>`, mode 0700 on unix, removed with
/// everything in it on drop. Pass [`ScratchSocketDir::path`] where an API takes a socket
/// directory, and set it as `EMBER_SOCKET_DIR` only on child processes.
pub struct ScratchSocketDir {
    path: PathBuf,
}

impl ScratchSocketDir {
    /// The variable a child process reads its socket directory from, on every platform so a
    /// harness sets it without a `cfg`: `socket::DIR_ENV` on unix, unread elsewhere.
    pub const ENV: &'static str = "EMBER_SOCKET_DIR";

    pub fn new() -> ScratchSocketDir {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let root = scratch_root();
        private_builder().recursive(true).create(root).expect("create .scratch/s");
        loop {
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let tag = (std::process::id().wrapping_mul(2654435761)).wrapping_add(n.wrapping_mul(40503));
            let path = root.join(format!("{tag:08x}"));
            match private_builder().create(&path) {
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

/// A directory builder that creates mode 0700 on unix.
fn private_builder() -> std::fs::DirBuilder {
    #[allow(unused_mut)]
    let mut b = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(0o700);
    }
    b
}
