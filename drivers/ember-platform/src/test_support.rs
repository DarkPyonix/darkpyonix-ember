//! Test support (feature `test-support`, SPEC FR-D3a, FR-P9): a short socket directory inside the
//! repository, so no test binds a socket under `/tmp` or the product default, and real core terminal
//! keepers ([`CoreKeepers`]) in one, and the one way a test starts Ember's programs ([`ember_program`]). Units turn the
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

/// The command every test starts ember-server, ember-node or ember-app with: the program keeps its
/// keys in files in its own data directory. Without this it would put them into the OS keystore of
/// the person who runs the tests (SPEC FR-S13). `check-test-keystore.sh` fails a test that starts
/// one of them in another way. For tokio: `tokio::process::Command::from(ember_program(bin))`.
pub fn ember_program(bin: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    let mut command = std::process::Command::new(bin);
    command.env("EMBER_KEYSTORE", "file");
    command
}

/// Real terminal keepers of the core darkpyonix package (SPEC FR-P9), for tests of anything that
/// makes terminals through a node.
///
/// `DARKPYONIX_CORE` names a checkout of the core repository; its Python package
/// (`darkpyonix/kernel`, imported as `darkpyonix`) runs the keepers with `python3`. Each fixture has
/// its own `DARKPYONIX_HOME` in a [`ScratchSocketDir`], so its keepers' sockets fit `sun_path` and
/// its discovery sees no other test's keepers. Hand [`CoreKeepers::bin`] to the node
/// (`Node::with_darkpyonix_bin`). Dropping the fixture kills every keeper and child it started.
pub struct CoreKeepers {
    // Held so the keepers' home and sockets live as long as the fixture.
    _home: ScratchSocketDir,
    bin: PathBuf,
}

impl CoreKeepers {
    pub fn new() -> Self {
        let core = std::env::var_os("DARKPYONIX_CORE").filter(|v| !v.is_empty()).map(PathBuf::from).expect(
            "DARKPYONIX_CORE must name a darkpyonix core checkout: the terminal keepers (FR-P9) come from its Python package",
        );
        let kernel = core.join("darkpyonix").join("kernel");
        assert!(kernel.join("_term.py").is_file(), "{} has no _term.py", kernel.display());
        let home = ScratchSocketDir::new();
        let src = home.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        let keeper_home = home.path().join("home");
        #[cfg(unix)]
        let bin = {
            use std::os::unix::fs::PermissionsExt;
            std::os::unix::fs::symlink(&kernel, src.join("darkpyonix")).unwrap();
            let bin = home.path().join("darkpyonix");
            let script = format!(
                "#!/bin/sh\nexport DARKPYONIX_HOME='{home}'\nexport PYTHONPATH='{src}'\n[ \"$1\" = term ] && shift\nexec python3 -m darkpyonix._term \"$@\"\n",
                home = keeper_home.display(),
                src = src.display(),
            );
            std::fs::write(&bin, script).unwrap();
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
            bin
        };
        #[cfg(windows)]
        let bin = {
            // No symlink without privileges: a copy of the package, and a launcher that drops the
            // leading `term` (`%*` ignores `shift` in cmd).
            copy_dir(&kernel, &src.join("darkpyonix"));
            let launcher = home.path().join("launcher.py");
            let py = format!(
                "import os, runpy, sys\nos.environ['DARKPYONIX_HOME'] = {home:?}\nos.environ['PYTHONPATH'] = {src:?}\nsys.path.insert(0, {src:?})\nargs = sys.argv[1:]\nif args[:1] == ['term']:\n    args = args[1:]\nsys.argv = ['darkpyonix._term'] + args\nrunpy.run_module('darkpyonix._term', run_name='__main__', alter_sys=True)\n",
                home = keeper_home.display().to_string(),
                src = src.display().to_string(),
            );
            std::fs::write(&launcher, py).unwrap();
            let bin = home.path().join("darkpyonix.cmd");
            std::fs::write(&bin, "@python \"%~dp0launcher.py\" %*\r\n").unwrap();
            bin
        };
        CoreKeepers { _home: home, bin }
    }

    /// The `darkpyonix` a node under test runs.
    pub fn bin(&self) -> &Path {
        &self.bin
    }

    /// `darkpyonix term <args>`, its standard output.
    pub fn term(&self, args: &[&str]) -> String {
        let out = std::process::Command::new(&self.bin).arg("term").args(args).output().expect("run darkpyonix term");
        assert!(out.status.success(), "darkpyonix term {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// `darkpyonix term list --json` of this fixture's keepers, as printed.
    pub fn list_json(&self) -> String {
        self.term(&["list", "--json"])
    }

    /// The ids of this fixture's keepers.
    pub fn ids(&self) -> Vec<String> {
        strings_in(&self.list_json(), "\"term_id\":")
    }

    /// `darkpyonix term <args>` whose failure is ignored (teardown).
    fn try_term(&self, args: &[&str]) {
        let _ = std::process::Command::new(&self.bin)
            .arg("term")
            .args(args)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}

/// `from` copied into `to`, recursively (the keeper package on Windows).
#[cfg(windows)]
fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap().flatten() {
        let path = entry.path();
        let name = entry.file_name();
        if name == "__pycache__" {
            continue;
        }
        if path.is_dir() {
            copy_dir(&path, &to.join(&name));
        } else {
            std::fs::copy(&path, to.join(&name)).unwrap();
        }
    }
}

impl Default for CoreKeepers {
    fn default() -> Self {
        Self::new()
    }
}

/// The string values of every `key` (such as `"id":`) in `json` (no JSON parser in this crate).
fn strings_in(json: &str, key: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = json;
    while let Some(at) = rest.find(key) {
        rest = rest[at + key.len()..].trim_start();
        if let Some(body) = rest.strip_prefix('"') {
            if let Some(end) = body.find('"') {
                out.push(body[..end].to_string());
            }
        }
    }
    out
}

/// The numbers of every `key` (such as `"pid":`) in `json`.
#[cfg_attr(not(unix), allow(dead_code))]
fn numbers_in(json: &str, key: &str) -> Vec<i64> {
    let mut out = Vec::new();
    let mut rest = json;
    while let Some(at) = rest.find(key) {
        rest = rest[at + key.len()..].trim_start();
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        if let Ok(n) = digits.parse() {
            out.push(n);
        }
    }
    out
}

impl Drop for CoreKeepers {
    /// Each keeper kills its own child (`term kill --signal SIGKILL`) and then ends (`term rm`),
    /// so no process id that may have been reused is signalled. Each of those commands is a Python
    /// start of about 0.1 s, so 50 keepers take longer than 10 s one after another on a CI
    /// machine: a few run at once, and the 10 s count from the last round that ended a keeper.
    /// Keepers still listed when no more end are killed by their own pids (they answered the list,
    /// so the pids are theirs) and the test fails.
    fn drop(&mut self) {
        const AT_ONCE: usize = 4;
        let mut fewest = usize::MAX;
        let mut progress = std::time::Instant::now();
        loop {
            let left = self.ids();
            if left.is_empty() {
                break;
            }
            if left.len() < fewest {
                fewest = left.len();
                progress = std::time::Instant::now();
            }
            if progress.elapsed() >= std::time::Duration::from_secs(10) {
                #[cfg(unix)]
                for pid in numbers_in(&self.list_json(), "\"pid\":") {
                    // SAFETY: a keeper that just answered this fixture's list.
                    unsafe {
                        libc::kill(pid as libc::pid_t, libc::SIGKILL);
                    }
                }
                let error = format!("terminal keepers outlived their fixture: {left:?}");
                if std::thread::panicking() {
                    eprintln!("{error}");
                } else {
                    panic!("{error}");
                }
                break;
            }
            let this = &*self;
            std::thread::scope(|scope| {
                for ids in left.chunks(left.len().div_ceil(AT_ONCE)) {
                    scope.spawn(move || {
                        for id in ids {
                            this.try_term(&["kill", id, "--signal", "SIGKILL"]);
                            this.try_term(&["rm", id]);
                        }
                    });
                }
            });
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn fr_s13_a_test_starts_embers_programs_with_their_keys_in_files() {
        let command = super::ember_program("ember-server");
        let set = command.get_envs().find(|(name, _)| *name == "EMBER_KEYSTORE");
        assert_eq!(set.and_then(|(_, value)| value), Some(std::ffi::OsStr::new("file")));
    }

    #[test]
    fn fr_p9_ids_and_pids_are_read_from_a_keeper_list() {
        let json = r#"[{"term_id": "a1", "pid": 12, "child_pid": 34}, {"term_id":"b2", "pid":56, "child_pid": null}]"#;
        assert_eq!(super::strings_in(json, "\"term_id\":"), vec!["a1", "b2"]);
        assert_eq!(super::numbers_in(json, "\"pid\":"), vec![12, 56]);
    }
}
