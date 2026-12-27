//! The Linux sandbox enforcer: runs a command under bubblewrap (`bwrap`).
//!
//! The bind and mask layout follows codex-rs `linux-sandbox/src/bwrap.rs` at tag rust-v0.167.0
//! (<https://github.com/openai/codex>, Copyright 2025 OpenAI, Apache License 2.0), so a command
//! Codex sends to a node sees the filesystem Codex's own Linux sandbox would give it:
//!
//! 1. `--ro-bind / /` when the whole filesystem is readable, else `--tmpfs /` with a read-only
//!    bind of each readable entry (and of the platform defaults for `Minimal`); `--dev /dev`.
//! 2. Then, from the shallowest path to the deepest: `--bind` for each writable entry, a
//!    read-only bind for each readable entry inside a writable one, and a mask for each denied
//!    path (a directory gets an empty mode-000 tmpfs that is then made read-only; a file gets a
//!    read-only bind of an empty mode-000 file, so reads fail with `EACCES`). Deny globs are
//!    expanded on the node into denied paths.
//! 3. `--new-session --die-with-parent`, new user, PID and IPC namespaces, `--unshare-net`
//!    unless the network is allowed, a fresh `/proc`, and `--cap-drop ALL`.
//! 4. With the network off, `--seccomp` with [`network_off_filter`]: the command makes IP and
//!    netlink sockets of its own empty namespace and connected local pairs, and no others.
//!
//! A readable or denied path inside a writable entry that does not exist yet is protected from
//! creation as codex-rs does: its first missing component gets a read-only placeholder (an empty
//! directory for a protected metadata name, else `/dev/null`), which bubblewrap creates on the
//! node's disk as the mount point. Such a run starts `bwrap` through the node's supervisor
//! ([`supervise_main`], `__sandbox-run`), which records the placeholders in a registry in the
//! node's state directory ([`registry_in`]) and
//! removes them after bwrap exits unless another running sandbox recorded them too, as
//! codex-rs's launcher (`linux_run_main.rs`, synthetic mount targets) does. The supervisor also
//! hands bwrap the filter of a run with the network off; with no placeholder to remove, it then
//! becomes bwrap, so the run has no process more. A path the command
//! could redirect through a symlink inside a writable entry is refused.
//!
//! A run without a PTY gets `--new-session` (codex-rs's guard against terminal injection); a PTY
//! run keeps its controlling terminal.
//!
//! [`bwrap_args`] builds the argument list and [`Bubblewrap`] is the [`SandboxEnforcer`] that
//! finds `bwrap` (`EMBER_NODE_BWRAP`, else `PATH`), checks once that it can create the
//! namespaces, and rewrites the command.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use crate::sandbox::{RunContext, SUPERVISOR_SUBCOMMAND};

use crate::sandbox::{Access, Mechanism, Sandbox, SandboxEnforcer, Target, Unavailable};
use crate::types::{CommandSpec, Program};

/// The environment variable that names the `bwrap` program, before `PATH` is searched.
pub const BWRAP_ENV: &str = "EMBER_NODE_BWRAP";

/// Read-only system paths a `Minimal` read entry adds (codex-rs `LINUX_PLATFORM_DEFAULT_READ_ROOTS`).
pub const PLATFORM_DEFAULT_READ_ROOTS: &[&str] =
    &["/bin", "/sbin", "/usr", "/etc", "/lib", "/lib64", "/nix/store", "/run/current-system/sw"];

/// More deny-glob matches than this is refused (codex-rs `MAX_UNREADABLE_GLOB_MATCHES`).
pub const MAX_GLOB_MATCHES: usize = 8192;

/// More patterns than this after brace expansion is refused.
const MAX_BRACE_EXPANSIONS: usize = 1024;

/// WSL's Windows interop sockets, hidden from a restricted command.
pub const WSL_INTEROP_DIR: &str = "/run/WSL";
/// WSLg's second view of the root filesystem, hidden from a restricted command.
pub const WSLG_DISTRO_ROOT: &str = "/mnt/wslg/distro";

fn refuse(reason: impl Into<String>) -> Unavailable {
    Unavailable { reason: reason.into() }
}

/// What the node knows about its own machine when it builds a sandbox.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Host {
    /// The node's `$TMPDIR` (the `Tmpdir` special path), when set to an absolute path.
    pub tmpdir: Option<PathBuf>,
    /// `/run/WSL` exists (WSL's interop sockets).
    pub wsl_interop: bool,
    /// `/mnt/wslg/distro` is a second view of `/`.
    pub wslg_duplicate_root: bool,
    /// Where running sandboxes record their placeholders, in the node's state directory
    /// ([`registry_in`]); it also holds the unreadable file bound over denied files.
    pub registry: Option<PathBuf>,
    /// The node runs as root: the command gets [`UNPRIVILEGED_ID`] inside its user namespace.
    pub root: bool,
    /// The installed bubblewrap opens the folders above a bound path for reading
    /// ([`reads_parent_folders`]). Asked only on a root node.
    pub reads_parents: bool,
}

/// The uid and gid a root node's command runs as inside its user namespace (`nobody`). The
/// namespace maps it to the node's own uid, so the node's files keep their owner bits while the
/// command holds no capability.
pub const UNPRIVILEGED_ID: &str = "65534";

/// The user namespace flags: a new namespace always (codex-rs passes `--unshare-user` explicitly
/// because bubblewrap skips its automatic one for a uid-0 caller), and for a root node an
/// unprivileged uid and gid inside it.
fn user_namespace(args: &mut Vec<String>, root: bool) {
    args.push("--unshare-user".into());
    if root {
        push(args, ["--uid", UNPRIVILEGED_ID, "--gid", UNPRIVILEGED_ID]);
    }
}

/// Whether the bubblewrap that prints `version` (`bwrap --version`) opens every folder above a
/// bound path for reading, so that searching it is not enough. Older ones only call `stat`, and
/// 0.13.1 opens them with `O_PATH`.
pub fn reads_parent_folders(version: &str) -> bool {
    matches!(version.split_whitespace().last(), Some("0.12.0" | "0.13.0"))
}

/// What a root node's sandbox may not do with a directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Missing {
    Search,
    Read,
}

/// The first existing directory above `path` that a root node's namespace cannot search, or with
/// `read` cannot read. Its
/// uid and gid (65534) map to root and nothing else is mapped, so its capabilities do not apply
/// to files of other owners: bubblewrap resolves each bind as that uid, and only the owner bits
/// of a root directory, the group bits of a group-root one or the other bits help.
fn blocked_ancestor(path: &Path, read: bool) -> Option<(PathBuf, Missing)> {
    use std::os::unix::fs::MetadataExt;
    path.ancestors().skip(1).filter_map(|dir| std::fs::metadata(dir).ok().map(|m| (dir, m))).find_map(|(dir, meta)| {
        let shift = if meta.uid() == 0 {
            6
        } else if meta.gid() == 0 {
            3
        } else {
            0
        };
        let bits = meta.mode() >> shift;
        let missing = if bits & 0o1 == 0 {
            Missing::Search
        } else if read && bits & 0o4 == 0 {
            Missing::Read
        } else {
            return None;
        };
        Some((dir.to_path_buf(), missing))
    })
}

/// Codex's protected metadata names (codex-rs protocol `PROTECTED_METADATA_PATH_NAMES`): a
/// missing one gets an empty directory as its placeholder.
pub const PROTECTED_METADATA_NAMES: &[&str] = &[".git", ".agents", ".codex", ".aws"];

/// What bubblewrap creates on the node's disk as the mount point of a placeholder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaceholderKind {
    File,
    Dir,
}

/// A path a sandbox keeps from being created by mounting over it; the supervisor removes it
/// after the command exits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placeholder {
    pub path: PathBuf,
    pub kind: PlaceholderKind,
}

/// The bubblewrap arguments of one run and the placeholders they mount.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// Everything between `bwrap` and `--`.
    pub args: Vec<String>,
    /// Empty when nothing needs removing afterwards, so `bwrap` can start directly.
    pub placeholders: Vec<Placeholder>,
}

/// The placeholder registry of a node: `<state dir>/sandbox-placeholders`, by the state
/// directory's real path when it exists. The state directory is the node's home override
/// (`EMBER_NODE_STATE_DIR`, the local node's own), never looked up here.
pub fn registry_in(state_dir: &Path) -> PathBuf {
    state_dir.canonicalize().unwrap_or_else(|_| state_dir.to_path_buf()).join("sandbox-placeholders")
}

/// The empty mode-000 file in `registry` that is bound over denied files.
pub fn denied_file(registry: &Path) -> PathBuf {
    registry.join("denied")
}

/// Makes the registry folder, private to this user, and its unreadable [`denied_file`].
pub fn create_registry(registry: &Path) -> io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(registry)?;
    let denied = denied_file(registry);
    let ok = std::fs::symlink_metadata(&denied).is_ok_and(|m| m.is_file() && m.len() == 0 && m.permissions().mode() & 0o777 == 0);
    if !ok {
        // Made under a name of its own and renamed into place: runs that make the registry at
        // the same time never see `denied` missing and never collide on one name (EEXIST).
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let fresh = registry.join(format!(".denied.{}.{n}", std::process::id()));
        let made = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o000)
            .open(&fresh)
            .and_then(|_| std::fs::set_permissions(&fresh, std::fs::Permissions::from_mode(0o000)))
            .and_then(|()| std::fs::rename(&fresh, &denied));
        if made.is_err() {
            let _ = std::fs::remove_file(&fresh);
        }
        made?;
    }
    Ok(())
}

impl Host {
    /// This machine, for a node whose state directory is `state_dir`.
    pub fn probe(state_dir: Option<&Path>) -> Host {
        Host {
            tmpdir: std::env::var_os("TMPDIR").map(PathBuf::from).filter(|p| p.is_absolute()),
            wsl_interop: Path::new(WSL_INTEROP_DIR).is_dir(),
            wslg_duplicate_root: is_duplicate_root(Path::new(WSLG_DISTRO_ROOT)),
            registry: state_dir.map(registry_in),
            // SAFETY: geteuid has no preconditions.
            root: unsafe { libc::geteuid() } == 0,
            reads_parents: false,
        }
    }
}

/// `path` is the root directory seen through another mount. An error other than "not there"
/// counts as yes, so the view is hidden rather than left open.
fn is_duplicate_root(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match std::fs::symlink_metadata(path) {
        Ok(meta) => match std::fs::metadata("/") {
            Ok(root) => meta.is_dir() && (meta.dev(), meta.ino()) == (root.dev(), root.ino()),
            Err(_) => true,
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        Err(e) if e.raw_os_error() == Some(libc::ENOTDIR) => false,
        Err(_) => true,
    }
}

/// The bubblewrap arguments (everything between `bwrap` and `--`) that confine a command
/// started in `cwd` to `sandbox`, with the placeholders they mount, or `None` when the sandbox
/// restricts nothing (the whole filesystem writable and the network allowed, which codex-rs also
/// runs unwrapped). `terminal` is a PTY run, which keeps its controlling terminal.
pub fn bwrap_args(sandbox: &Sandbox, cwd: &Path, host: &Host, terminal: bool) -> Result<Option<Plan>, Unavailable> {
    let mut entries = resolve_entries(sandbox, host)?;
    add_gitdirs(&mut entries);
    let globs = expand_deny_globs(&sandbox.deny_read_globs, cwd)?;
    let root = Path::new("/");

    let full_write = entries.get(root) == Some(&Access::Write) && entries.iter().all(|(p, a)| p == root || *a == Access::Write);
    if full_write && sandbox.deny_read_globs.is_empty() {
        if sandbox.network {
            return Ok(None);
        }
        return Ok(Some(Plan { args: full_filesystem_args(sandbox.network, terminal, host.root), placeholders: Vec::new() }));
    }

    for path in entries.keys().map(PathBuf::as_path).chain([cwd]) {
        if host.wslg_duplicate_root && path.starts_with(WSLG_DISTRO_ROOT) {
            return Err(refuse(format!(
                "the sandbox cannot use paths under {WSLG_DISTRO_ROOT} ({}); use the same path under /",
                path.display()
            )));
        }
    }

    if host.root {
        let state = host.registry.as_deref().and_then(Path::parent);
        for path in entries.keys().map(PathBuf::as_path).chain([cwd]).chain(state) {
            if let Some((dir, missing)) = blocked_ancestor(path, host.reads_parents) {
                let (dir, path) = (dir.display(), path.display());
                return Err(refuse(match missing {
                    Missing::Search => format!(
                        "this node runs as root and its sandbox cannot search {dir} (needed for {path}): inside the user namespace only \
                         root is mapped, so a directory of another user must be searchable by its other bits"
                    ),
                    Missing::Read => format!(
                        "this node runs as root and its sandbox cannot read {dir} (needed for {path}): bubblewrap 0.12.0 and 0.13.0 read \
                         every folder above a path, so a directory of another user must be readable by its other bits; \
                         bubblewrap 0.13.1 or newer does not need this"
                    ),
                }));
            }
        }
    }

    // Writable entries that exist, bound at their real location (codex-rs skips missing ones).
    let mut writable: Vec<PathBuf> = Vec::new();
    for (path, access) in &entries {
        if *access == Access::Write && path.exists() {
            writable.push(canonical_if_symlinked(path).unwrap_or_else(|| path.clone()));
        }
    }
    writable.sort();
    writable.dedup();
    // Every path the command can write through: the logical entries and their real targets.
    let mut write_paths: Vec<PathBuf> = writable.clone();
    write_paths.extend(entries.iter().filter(|(p, a)| **a == Access::Write && p.exists()).map(|(p, _)| p.clone()));
    let under_write = |p: &Path| write_paths.iter().any(|w| p.starts_with(w));
    // A placeholder another running sandbox recorded: this run records it too, so it stays.
    let recorded = |p: &Path| host.registry.as_deref().is_some_and(|r| marker_dir(r, p).is_dir());

    // Placeholders to record, and the missing ones this run mounts.
    let mut placeholders: Vec<Placeholder> = Vec::new();
    let mut missing: Vec<Placeholder> = Vec::new();

    // Denied paths: the entries and the glob matches, at their real location when they exist.
    let mut denied: BTreeSet<PathBuf> = BTreeSet::new();
    for path in entries.iter().filter(|(_, a)| **a == Access::Deny).map(|(p, _)| p).chain(globs.iter()) {
        if let Some(link) = writable_symlink_component(path, &write_paths) {
            return Err(refuse(format!(
                "cannot deny {} because it crosses {}, a symlink the command can change",
                path.display(),
                link.display()
            )));
        }
        if std::fs::symlink_metadata(path).is_err() {
            // codex-rs `append_unreadable_root_args`: an empty file on the first missing
            // component, so the command cannot create the path.
            if let Some(point) = protect_point(path, &recorded) {
                if under_write(&point) {
                    missing.push(Placeholder { path: point, kind: PlaceholderKind::File });
                }
            }
            continue;
        }
        if recorded(path) {
            placeholders.push(Placeholder { path: path.clone(), kind: kind_of(path) });
        }
        if let Some(real) = canonical_if_symlinked(path) {
            denied.insert(real);
        }
        denied.insert(path.clone());
    }
    let is_denied = |p: &Path| denied.iter().any(|d| p.starts_with(d));

    // Readable entries inside a writable one are bound read-only again after it.
    let mut carveouts: Vec<PathBuf> = Vec::new();
    for (path, access) in &entries {
        if *access != Access::Read || is_denied(path) || !write_paths.iter().any(|w| path.starts_with(w) && path != w) {
            continue;
        }
        if let Some(link) = writable_symlink_component(path, &write_paths) {
            return Err(refuse(format!(
                "cannot keep {} read-only because it crosses {}, a symlink the command can change",
                path.display(),
                link.display()
            )));
        }
        if std::fs::symlink_metadata(path).is_err() {
            // codex-rs `append_missing_read_only_subpath_args`: an empty directory for a
            // protected metadata name, else an empty file, on the first missing component.
            if let Some(point) = protect_point(path, &recorded) {
                let metadata = point.file_name().is_some_and(|n| PROTECTED_METADATA_NAMES.iter().any(|m| n == *m));
                let kind = if metadata && !point.exists() { PlaceholderKind::Dir } else { kind_of(&point) };
                missing.push(Placeholder { path: point, kind });
            }
            continue;
        }
        if recorded(path) {
            placeholders.push(Placeholder { path: path.clone(), kind: kind_of(path) });
        }
        carveouts.push(path.clone());
    }
    // A placeholder below a denied path stays hidden by that mask instead.
    missing.retain(|p| !denied.iter().any(|d| p.path.starts_with(d) && p.path != *d));
    missing.sort_by(|a, b| a.path.cmp(&b.path));
    missing.dedup_by(|a, b| a.path == b.path);
    placeholders.extend(missing.iter().cloned());
    placeholders.sort_by(|a, b| a.path.cmp(&b.path));
    placeholders.dedup_by(|a, b| a.path == b.path);
    if !placeholders.is_empty() && host.registry.is_none() {
        return Err(refuse("protecting a missing path needs the placeholder registry in the node's state directory, and this node has none"));
    }

    let readable: BTreeSet<PathBuf> =
        entries.iter().filter(|(p, a)| **a != Access::Deny && p.exists()).map(|(p, _)| p.clone()).collect();
    let read_all = sandbox.read_all || readable.contains(root);
    let visible = |p: &Path| read_all || readable.iter().chain(&writable).any(|r| p.starts_with(r));

    let mut args: Vec<String> = Vec::new();
    if !terminal {
        args.push("--new-session".into());
    }
    args.push("--die-with-parent".into());
    if read_all {
        push(&mut args, ["--ro-bind", "/", "/", "--dev", "/dev"]);
    } else {
        push(&mut args, ["--tmpfs", "/", "--dev", "/dev"]);
        for path in &readable {
            let mount = if under_write(path) { canonical_if_symlinked(path).unwrap_or_else(|| path.clone()) } else { path.clone() };
            let m = text(&mount)?;
            push(&mut args, ["--ro-bind", m, m]);
        }
    }

    // Writable binds, read-only carveouts, placeholders and masks, shallowest first; on one
    // depth a bind comes before a carveout or placeholder, and those before a mask.
    enum Op {
        Write,
        Carveout,
        Placeholder(PlaceholderKind),
        Deny,
    }
    let mut ops: Vec<(usize, u8, PathBuf, Op)> = Vec::new();
    for w in &writable {
        ops.push((depth(w), 0, w.clone(), Op::Write));
    }
    for c in &carveouts {
        ops.push((depth(c), 1, c.clone(), Op::Carveout));
    }
    // The registry stays read-only where a writable bind exposes it (codex-rs protects its
    // synthetic mount registry the same way).
    if let Some(registry) = host.registry.as_deref() {
        if registry.exists() && under_write(registry) && !is_denied(registry) {
            ops.push((depth(registry), 1, registry.to_path_buf(), Op::Carveout));
        }
    }
    for p in &missing {
        ops.push((depth(&p.path), 1, p.path.clone(), Op::Placeholder(p.kind)));
    }
    for d in &denied {
        if visible(d) || writable.iter().any(|w| w.starts_with(d)) {
            ops.push((depth(d), 2, d.clone(), Op::Deny));
        }
    }
    ops.sort_by(|a, b| (a.0, a.1, &a.2).cmp(&(b.0, b.1, &b.2)));
    for (_, _, path, op) in ops {
        let p = text(&path)?;
        match op {
            Op::Write => {
                push(&mut args, ["--bind", p, p]);
                if path == root {
                    // The root bind shadows the device tree: recreate the standard devices.
                    push(&mut args, ["--dev", "/dev", "--bind-try", "/dev/shm", "/dev/shm"]);
                }
            }
            Op::Carveout => push(&mut args, ["--ro-bind", p, p]),
            Op::Placeholder(PlaceholderKind::Dir) => push(&mut args, ["--perms", "555", "--tmpfs", p, "--remount-ro", p]),
            Op::Placeholder(PlaceholderKind::File) => push(&mut args, ["--ro-bind", "/dev/null", p]),
            Op::Deny => mask(&mut args, &path, &writable, host.registry.as_deref())?,
        }
    }

    if host.wsl_interop {
        push(&mut args, ["--tmpfs", WSL_INTEROP_DIR]);
    }
    if host.wslg_duplicate_root && visible(Path::new(WSLG_DISTRO_ROOT)) && !is_denied(Path::new(WSLG_DISTRO_ROOT)) {
        push(&mut args, ["--perms", "000", "--tmpfs", WSLG_DISTRO_ROOT, "--remount-ro", WSLG_DISTRO_ROOT]);
    }

    user_namespace(&mut args, host.root);
    push(&mut args, ["--unshare-pid", "--unshare-ipc"]);
    if !sandbox.network {
        args.push("--unshare-net".into());
    }
    push(&mut args, ["--proc", "/proc"]);
    if let Ok(real_cwd) = cwd.canonicalize() {
        if real_cwd != cwd {
            args.push("--chdir".into());
            args.push(text(&real_cwd)?.to_string());
        }
    }
    push(&mut args, ["--cap-drop", "ALL"]);
    Ok(Some(Plan { args, placeholders }))
}

/// The whole filesystem writable, only the network removed (codex-rs
/// `create_bwrap_flags_full_filesystem`).
fn full_filesystem_args(network: bool, terminal: bool, root: bool) -> Vec<String> {
    let mut args: Vec<String> = Vec::new();
    if !terminal {
        args.push("--new-session".into());
    }
    push(&mut args, ["--die-with-parent", "--bind", "/", "/", "--dev", "/dev", "--bind-try", "/dev/shm", "/dev/shm"]);
    user_namespace(&mut args, root);
    push(&mut args, ["--unshare-ipc", "--unshare-pid"]);
    if !network {
        args.push("--unshare-net".into());
    }
    push(&mut args, ["--proc", "/proc", "--cap-drop", "ALL"]);
    args
}

/// What an existing path would be recorded as.
fn kind_of(path: &Path) -> PlaceholderKind {
    if path.is_dir() {
        PlaceholderKind::Dir
    } else {
        PlaceholderKind::File
    }
}

/// Where to mount the placeholder that keeps `path` from being created: its first missing
/// component, or an existing non-directory component on the way that another sandbox recorded
/// as its placeholder.
fn protect_point(path: &Path, recorded: &dyn Fn(&Path) -> bool) -> Option<PathBuf> {
    let mut current = PathBuf::new();
    for c in path.components() {
        current.push(c.as_os_str());
        match std::fs::symlink_metadata(&current) {
            Err(_) => return Some(current),
            Ok(meta) if !meta.is_dir() && current != path && recorded(&current) => return Some(current),
            Ok(_) => {}
        }
    }
    None
}

/// Adds a read entry for the git folder a `.git` file in a writable entry points to (a
/// worktree or submodule), as codex-rs protocol `permissions.rs` (`resolve_gitdir_from_file`)
/// does, unless the sandbox names that folder itself.
fn add_gitdirs(entries: &mut BTreeMap<PathBuf, Access>) {
    let roots: Vec<PathBuf> = entries.iter().filter(|(_, a)| **a == Access::Write).map(|(p, _)| p.clone()).collect();
    for root in roots {
        let dot_git = root.join(".git");
        if !dot_git.is_file() {
            continue;
        }
        if let Some(gitdir) = gitdir_from_file(&dot_git) {
            entries.entry(gitdir).or_insert(Access::Read);
        }
    }
}

/// The existing folder named by a `.git` file's `gitdir: <path>` line, relative to the file's
/// folder.
pub fn gitdir_from_file(dot_git: &Path) -> Option<PathBuf> {
    let contents = std::fs::read_to_string(dot_git).ok()?;
    let (prefix, raw) = contents.trim().split_once(':')?;
    let raw = raw.trim();
    if prefix.trim() != "gitdir" || raw.is_empty() {
        return None;
    }
    let path = normalize(&dot_git.parent()?.join(raw));
    path.exists().then_some(path)
}

/// Hide `path`: a directory behind an empty tmpfs, made read-only (traversable only when a
/// writable path below it is bound again), a file behind the registry's empty mode-000 file, so
/// a read fails with `EACCES` either way.
fn mask(args: &mut Vec<String>, path: &Path, writable: &[PathBuf], registry: Option<&Path>) -> Result<(), Unavailable> {
    let p = text(path)?;
    if !path.is_dir() {
        let Some(registry) = registry else {
            return Err(refuse(format!(
                "denying the file {} needs the node's state directory for its unreadable stand-in, and this node has none",
                path.display()
            )));
        };
        let denied = denied_file(registry);
        push(args, ["--ro-bind", text(&denied)?, p]);
        return Ok(());
    }
    let mut below: Vec<&PathBuf> = writable.iter().filter(|w| w.as_path() != path && w.starts_with(path)).collect();
    below.sort_by_key(|w| depth(w));
    push(args, ["--perms", if below.is_empty() { "000" } else { "111" }, "--tmpfs", p]);
    // The mount points of the writable paths below, made before the tmpfs turns read-only.
    let mut made: BTreeSet<PathBuf> = BTreeSet::new();
    for w in below {
        let dir = if w.is_dir() { w.as_path() } else { w.parent().unwrap_or(w.as_path()) };
        let mut chain: Vec<&Path> = dir.ancestors().take_while(|a| *a != path).collect();
        chain.reverse();
        for d in chain {
            if made.insert(d.to_path_buf()) {
                args.push("--dir".into());
                args.push(text(d)?.to_string());
            }
        }
    }
    push(args, ["--remount-ro", p]);
    Ok(())
}

/// The sandbox's entries as absolute paths on this computer, one access per path: the most
/// restrictive of the entries naming it (deny, then read, then write).
fn resolve_entries(sandbox: &Sandbox, host: &Host) -> Result<BTreeMap<PathBuf, Access>, Unavailable> {
    let rank = |a: Access| match a {
        Access::Write => 0,
        Access::Read => 1,
        Access::Deny => 2,
    };
    let mut out: BTreeMap<PathBuf, Access> = BTreeMap::new();
    let mut add = |path: PathBuf, access: Access| {
        let slot = out.entry(path).or_insert(access);
        if rank(access) > rank(*slot) {
            *slot = access;
        }
    };
    for entry in &sandbox.paths {
        match &entry.target {
            Target::Path(p) => {
                if !p.is_absolute() {
                    return Err(refuse(format!("sandbox path {} is not absolute", p.display())));
                }
                add(normalize(p), entry.access);
            }
            Target::Tmpdir => {
                if let Some(t) = &host.tmpdir {
                    add(normalize(t), entry.access);
                }
            }
            Target::SlashTmp => add(PathBuf::from("/tmp"), entry.access),
            Target::Minimal => {
                if entry.access != Access::Read {
                    return Err(refuse("the platform defaults (minimal) can only be readable"));
                }
                for root in PLATFORM_DEFAULT_READ_ROOTS {
                    if Path::new(root).exists() {
                        add(PathBuf::from(root), Access::Read);
                    }
                }
            }
        }
    }
    Ok(out)
}

/// `path` with `.` and `..` removed, without touching the disk.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn depth(path: &Path) -> usize {
    path.components().count()
}

fn push<const N: usize>(args: &mut Vec<String>, items: [&str; N]) {
    args.extend(items.iter().map(|s| s.to_string()));
}

/// The path as an argument; a path that is not UTF-8 cannot be passed and is refused.
fn text(path: &Path) -> Result<&str, Unavailable> {
    path.to_str().ok_or_else(|| refuse(format!("sandbox path {} is not UTF-8", path.display())))
}

/// The real path when some component of `path` is a symlink (codex-rs
/// `canonical_target_if_symlinked_path`).
fn canonical_if_symlinked(path: &Path) -> Option<PathBuf> {
    let mut current = PathBuf::new();
    for c in path.components() {
        current.push(c.as_os_str());
        if matches!(c, Component::RootDir) {
            continue;
        }
        let meta = std::fs::symlink_metadata(&current).ok()?;
        if meta.file_type().is_symlink() {
            let real = std::fs::canonicalize(path).ok()?;
            return (real != path).then_some(real);
        }
    }
    None
}

/// The first symlink along `path` that lies inside a writable path: the command could point it
/// elsewhere after the mounts are made (codex-rs `first_writable_symlink_component_in_path`).
fn writable_symlink_component(path: &Path, write_paths: &[PathBuf]) -> Option<PathBuf> {
    let mut current = PathBuf::new();
    for c in path.components() {
        current.push(c.as_os_str());
        if matches!(c, Component::RootDir) {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&current) else { break };
        if meta.file_type().is_symlink() && write_paths.iter().any(|w| current.starts_with(w)) {
            return Some(current);
        }
    }
    None
}

// ---------------------------------------------------------------------------------------------
// Deny globs

/// The existing files and symlinks matching `patterns` (relative ones against `cwd`), each
/// symlink's target too. Each pattern is split at its first glob character; the directory before
/// it is walked without following symlinked directories, as codex-rs `glob_files` does with
/// `literal_separator`: `*`, `?` and `[...]` stay in one component, `**` spans components, and
/// `{a,b}` alternates. A pattern with no glob character is a plain path.
pub fn expand_deny_globs(patterns: &[String], cwd: &Path) -> Result<Vec<PathBuf>, Unavailable> {
    let mut by_root: BTreeMap<PathBuf, Vec<Glob>> = BTreeMap::new();
    let mut out: BTreeSet<PathBuf> = BTreeSet::new();
    for pattern in patterns {
        for alternative in expand_braces(pattern)? {
            let absolute = if Path::new(&alternative).is_absolute() {
                alternative.clone()
            } else {
                format!("{}/{}", cwd.to_string_lossy().trim_end_matches('/'), alternative)
            };
            let Some(first) = absolute.find(['*', '?', '[', ']']) else {
                out.insert(normalize(Path::new(&absolute)));
                continue;
            };
            let prefix = &absolute[..first];
            if prefix.is_empty() || prefix == "/" {
                return Err(refuse(format!(
                    "deny glob `{pattern}` cannot be expanded safely; use a pattern with a directory prefix below /"
                )));
            }
            let end = if prefix.ends_with('/') { prefix.len() - 1 } else { prefix.rfind('/').unwrap_or(0) };
            let search_root = if end == 0 { PathBuf::from("/") } else { PathBuf::from(&absolute[..end]) };
            let rest = &absolute[end + 1..];
            if rest.is_empty() {
                return Err(refuse(format!("deny glob `{pattern}` cannot be expanded safely")));
            }
            match std::fs::metadata(&search_root) {
                Ok(m) if m.is_dir() => by_root.entry(search_root).or_default().push(Glob::parse(rest)),
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound || e.raw_os_error() == Some(libc::ENOTDIR) => {}
                Err(e) => {
                    return Err(refuse(format!(
                        "cannot inspect {} to expand deny glob `{pattern}`: {e}",
                        search_root.display()
                    )))
                }
            }
        }
    }
    for (root, globs) in by_root {
        let mut found = Vec::new();
        walk(&root, &root, &globs, &mut found)?;
        for path in found {
            if let Some(real) = canonical_if_symlinked(&path) {
                out.insert(real);
            }
            out.insert(path);
            if out.len() > MAX_GLOB_MATCHES {
                return Err(refuse(format!(
                    "deny globs under {} match more than {MAX_GLOB_MATCHES} paths",
                    root.display()
                )));
            }
        }
    }
    Ok(out.into_iter().collect())
}

fn walk(root: &Path, dir: &Path, globs: &[Glob], found: &mut Vec<PathBuf>) -> Result<(), Unavailable> {
    let fail = |e: io::Error| refuse(format!("cannot read {} to expand deny globs: {e}", dir.display()));
    for entry in std::fs::read_dir(dir).map_err(fail)? {
        let entry = entry.map_err(fail)?;
        let path = entry.path();
        let kind = entry.file_type().map_err(fail)?;
        if kind.is_file() || kind.is_symlink() {
            let rel = path.strip_prefix(root).unwrap_or(&path);
            let parts: Vec<String> = rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
            if globs.iter().any(|g| g.matches(&parts)) {
                found.push(path.clone());
                if found.len() > MAX_GLOB_MATCHES {
                    return Err(refuse(format!(
                        "deny globs under {} match more than {MAX_GLOB_MATCHES} paths",
                        root.display()
                    )));
                }
            }
        }
        if kind.is_dir() {
            walk(root, &path, globs, found)?;
        }
    }
    Ok(())
}

/// `{a,b}` alternatives written out, nested ones too.
fn expand_braces(pattern: &str) -> Result<Vec<String>, Unavailable> {
    let chars: Vec<char> = pattern.chars().collect();
    let mut open = None;
    let mut level = 0;
    let mut commas = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '\\' => i += 1,
            '{' => {
                if level == 0 {
                    open = Some(i);
                    commas.clear();
                }
                level += 1;
            }
            ',' if level == 1 => commas.push(i),
            '}' if level > 0 => {
                level -= 1;
                if level == 0 {
                    let start = open.unwrap_or(0);
                    let head: String = chars[..start].iter().collect();
                    let tail: String = chars[i + 1..].iter().collect();
                    let mut bounds = vec![start];
                    bounds.extend(&commas);
                    bounds.push(i);
                    let mut out = Vec::new();
                    for w in bounds.windows(2) {
                        let alt: String = chars[w[0] + 1..w[1]].iter().collect();
                        for rest in expand_braces(&format!("{head}{alt}{tail}"))? {
                            out.push(rest);
                            if out.len() > MAX_BRACE_EXPANSIONS {
                                return Err(refuse(format!("deny glob `{pattern}` has too many alternatives")));
                            }
                        }
                    }
                    return Ok(out);
                }
            }
            _ => {}
        }
        i += 1;
    }
    Ok(vec![pattern.to_string()])
}

/// One glob, as path components: `**` alone in a component spans components.
struct Glob(Vec<Part>);

enum Part {
    AnyDepth,
    Name(Vec<Tok>),
}

enum Tok {
    Lit(char),
    Star,
    One,
    Class { negated: bool, ranges: Vec<(char, char)> },
}

impl Glob {
    fn parse(pattern: &str) -> Glob {
        Glob(
            pattern
                .split('/')
                .filter(|s| !s.is_empty())
                .map(|s| if s == "**" { Part::AnyDepth } else { Part::Name(parse_name(s)) })
                .collect(),
        )
    }

    fn matches(&self, parts: &[String]) -> bool {
        fn go(pat: &[Part], parts: &[String]) -> bool {
            match pat.split_first() {
                None => parts.is_empty(),
                // A trailing `**` matches what is below, not the directory itself.
                Some((Part::AnyDepth, [])) => !parts.is_empty(),
                Some((Part::AnyDepth, rest)) => (0..=parts.len()).any(|k| go(rest, &parts[k..])),
                Some((Part::Name(toks), rest)) => {
                    !parts.is_empty() && {
                        let name: Vec<char> = parts[0].chars().collect();
                        name_matches(toks, &name) && go(rest, &parts[1..])
                    }
                }
            }
        }
        go(&self.0, parts)
    }
}

fn parse_name(s: &str) -> Vec<Tok> {
    let chars: Vec<char> = s.chars().collect();
    let mut toks = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '\\' if i + 1 < chars.len() => {
                toks.push(Tok::Lit(chars[i + 1]));
                i += 2;
                continue;
            }
            '*' => {
                // `**` inside a component is two stars.
                toks.push(Tok::Star);
            }
            '?' => toks.push(Tok::One),
            '[' => {
                let mut j = i + 1;
                let negated = j < chars.len() && (chars[j] == '!' || chars[j] == '^');
                if negated {
                    j += 1;
                }
                let first = j;
                let mut ranges = Vec::new();
                let mut closed = false;
                while j < chars.len() {
                    if chars[j] == ']' && j > first {
                        closed = true;
                        break;
                    }
                    if j + 2 < chars.len() && chars[j + 1] == '-' && chars[j + 2] != ']' {
                        ranges.push((chars[j], chars[j + 2]));
                        j += 3;
                    } else {
                        ranges.push((chars[j], chars[j]));
                        j += 1;
                    }
                }
                if closed {
                    toks.push(Tok::Class { negated, ranges });
                    i = j + 1;
                    continue;
                }
                // An unclosed `[` is a literal (codex-rs `allow_unclosed_class`).
                toks.push(Tok::Lit('['));
            }
            c => toks.push(Tok::Lit(c)),
        }
        i += 1;
    }
    toks
}

fn name_matches(toks: &[Tok], name: &[char]) -> bool {
    match toks.split_first() {
        None => name.is_empty(),
        Some((Tok::Star, rest)) => (0..=name.len()).any(|k| name_matches(rest, &name[k..])),
        Some((tok, rest)) => {
            let Some((&c, tail)) = name.split_first() else { return false };
            let ok = match tok {
                Tok::Lit(l) => *l == c,
                Tok::One => true,
                Tok::Class { negated, ranges } => ranges.iter().any(|(a, b)| *a <= c && c <= *b) != *negated,
                Tok::Star => unreachable!(),
            };
            ok && name_matches(rest, tail)
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The enforcer

/// The Linux [`SandboxEnforcer`]: bubblewrap, found and checked once.
pub struct Bubblewrap {
    found: OnceLock<Result<PathBuf, String>>,
    reads_parents: OnceLock<bool>,
}

/// The enforcer [`crate::sandbox::enforcer`] answers on Linux.
pub static BUBBLEWRAP: Bubblewrap = Bubblewrap::new();

impl Bubblewrap {
    pub const fn new() -> Bubblewrap {
        Bubblewrap { found: OnceLock::new(), reads_parents: OnceLock::new() }
    }

    /// The checked `bwrap` program, or why there is none.
    pub fn program(&self) -> Result<&Path, Unavailable> {
        self.found
            .get_or_init(|| {
                let bwrap = find(std::env::var_os(BWRAP_ENV), std::env::var_os("PATH")).map_err(|e| e.reason)?;
                // SAFETY: geteuid has no preconditions.
                check(&bwrap, unsafe { libc::geteuid() } == 0).map_err(|e| e.reason)?;
                Ok(bwrap)
            })
            .as_deref()
            .map_err(|reason| refuse(reason.clone()))
    }

    /// [`reads_parent_folders`] of the installed program. False when it does not tell: then a run
    /// that needs the read bit fails with bubblewrap's own words.
    fn reads_parents(&self) -> bool {
        *self.reads_parents.get_or_init(|| {
            self.program().is_ok_and(|bwrap| {
                let out = std::process::Command::new(bwrap).arg("--version").stdin(std::process::Stdio::null()).output();
                out.is_ok_and(|out| reads_parent_folders(&String::from_utf8_lossy(&out.stdout)))
            })
        })
    }
}

impl Default for Bubblewrap {
    fn default() -> Self {
        Bubblewrap::new()
    }
}

impl SandboxEnforcer for Bubblewrap {
    fn wrap(&self, sandbox: &Sandbox, command: &mut CommandSpec) -> Result<Mechanism, Unavailable> {
        self.wrap_run(sandbox, command, &RunContext::default())
    }

    fn wrap_run(&self, sandbox: &Sandbox, command: &mut CommandSpec, run: &RunContext<'_>) -> Result<Mechanism, Unavailable> {
        let argv = match &command.program {
            Program::Argv(v) if v.is_empty() => return Err(refuse("the sandboxed command is empty")),
            Program::Argv(v) => v.clone(),
            Program::Shell(s) => vec!["/bin/sh".into(), "-c".into(), s.clone()],
        };
        let mut host = Host::probe(run.state_dir);
        host.reads_parents = host.root && self.reads_parents();
        // Made before the arguments, so a registry inside a writable path is bound read-only.
        if let Some(registry) = host.registry.as_deref() {
            create_registry(registry)
                .map_err(|e| refuse(format!("cannot make the sandbox registry {}: {e}", registry.display())))?;
        }
        let Some(plan) = bwrap_args(sandbox, &command.cwd, &host, run.terminal)? else {
            return Ok(Mechanism::LinuxBubblewrap);
        };
        let bwrap = self.program()?;
        let wrapped = wrap_argv(text(bwrap)?, plan.args, argv);
        let network_off = !sandbox.network;
        if network_off && network_off_filter(std::env::consts::ARCH).is_none() {
            return Err(refuse(format!("the network cannot be turned off for a command on {}", std::env::consts::ARCH)));
        }
        let argv = if network_off || !plan.placeholders.is_empty() {
            let me = std::env::current_exe().map_err(|e| refuse(format!("cannot find this program to supervise the sandbox: {e}")))?;
            supervisor_argv(text(&me)?, network_off, host.registry.as_deref(), &plan.placeholders, wrapped)?
        } else {
            wrapped
        };
        command.program = Program::Argv(argv);
        Ok(Mechanism::LinuxBubblewrap)
    }
}

/// `bwrap <args> -- <argv>`.
pub fn wrap_argv(bwrap: &str, args: Vec<String>, argv: Vec<String>) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len() + argv.len() + 2);
    out.push(bwrap.to_string());
    out.extend(args);
    out.push("--".into());
    out.extend(argv);
    out
}

/// `<program> __sandbox-run [--network-off] [--registry <dir> (--file|--dir <path>)...] -- <bwrap argv>`.
pub fn supervisor_argv(
    program: &str,
    network_off: bool,
    registry: Option<&Path>,
    placeholders: &[Placeholder],
    bwrap_argv: Vec<String>,
) -> Result<Vec<String>, Unavailable> {
    let mut out = vec![program.to_string(), SUPERVISOR_SUBCOMMAND.to_string()];
    if network_off {
        out.push("--network-off".into());
    }
    if !placeholders.is_empty() {
        let registry = registry.ok_or_else(|| refuse("the sandbox needs the node's state directory to record its placeholders"))?;
        push(&mut out, ["--registry", text(registry)?]);
    }
    for p in placeholders {
        out.push(match p.kind {
            PlaceholderKind::File => "--file".into(),
            PlaceholderKind::Dir => "--dir".into(),
        });
        out.push(text(&p.path)?.to_string());
    }
    out.push("--".into());
    out.extend(bwrap_argv);
    Ok(out)
}

/// The `bwrap` program: `EMBER_NODE_BWRAP` when set, else the first `bwrap` on `PATH`.
pub fn find(env_override: Option<OsString>, path: Option<OsString>) -> Result<PathBuf, Unavailable> {
    if let Some(named) = env_override.filter(|v| !v.is_empty()) {
        let named = PathBuf::from(named);
        return if named.is_file() {
            Ok(named)
        } else {
            Err(refuse(format!("{BWRAP_ENV} names {}, which is not a file, so sandboxed commands do not run", named.display())))
        };
    }
    std::env::split_paths(&path.unwrap_or_default()).map(|d| d.join("bwrap")).find(|p| p.is_file()).ok_or_else(|| {
        refuse(
            "bubblewrap (bwrap) is not installed on this node, so sandboxed commands do not run; \
             install it with install-bwrap.sh from the node archive or the distribution's bubblewrap package",
        )
    })
}

/// Run a command under the namespaces every sandbox uses, so a kernel without user namespaces
/// is reported before any work. On a root node (`root`) the command reads its own status and
/// must show uid 65534 and empty effective and bounding capability sets, or root's privileges
/// would survive and every sandboxed run is refused.
pub fn check(bwrap: &Path, root: bool) -> Result<(), Unavailable> {
    let find = |names: [&'static str; 2], fallback: &'static str| names.into_iter().find(|p| Path::new(p).is_file()).unwrap_or(fallback);
    let mut args: Vec<String> = Vec::new();
    user_namespace(&mut args, root);
    push(&mut args, ["--unshare-pid", "--unshare-ipc", "--unshare-net", "--ro-bind", "/", "/"]);
    push(&mut args, ["--dev", "/dev", "--proc", "/proc", "--die-with-parent", "--cap-drop", "ALL", "--"]);
    if root {
        push(&mut args, [find(["/usr/bin/cat", "/bin/cat"], "cat"), "/proc/self/status"]);
    } else {
        args.push(find(["/usr/bin/true", "/bin/true"], "true").into());
    }
    let out = std::process::Command::new(bwrap)
        .args(&args)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| refuse(format!("cannot run {}: {e}", bwrap.display())))?;
    if out.status.success() {
        if !root {
            return Ok(());
        }
        return root_dropped(&String::from_utf8_lossy(&out.stdout)).map_err(|why| {
            refuse(format!(
                "this node runs as root and {} could not drop root inside the sandbox ({why}), so sandboxed commands do not run",
                bwrap.display()
            ))
        });
    }
    if root {
        return Err(refuse(format!(
            "this node runs as root and {} cannot create a user namespace to drop root in ({}), so sandboxed commands do not run",
            bwrap.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Err(refuse(format!(
        "{} cannot create a sandbox here ({}), so sandboxed commands do not run; the kernel must allow unprivileged \
         user namespaces (on Ubuntu, kernel.apparmor_restrict_unprivileged_userns=0 or an AppArmor profile for bwrap)",
        bwrap.display(),
        String::from_utf8_lossy(&out.stderr).trim()
    )))
}

/// `Ok` when `/proc/self/status` text shows uid 65534 and no effective or bounding capability.
pub fn root_dropped(status: &str) -> Result<(), String> {
    let field = |name: &str| status.lines().find_map(|l| l.strip_prefix(name)).map(str::trim).unwrap_or("");
    let uid = field("Uid:");
    if uid.is_empty() || uid.split_whitespace().any(|u| u != UNPRIVILEGED_ID) {
        return Err(format!("uid inside is `{uid}`"));
    }
    for cap in ["CapEff:", "CapBnd:", "CapPrm:", "CapAmb:"] {
        let value = field(cap);
        if value.is_empty() || value.chars().any(|c| c != '0') {
            return Err(format!("{cap} `{value}`"));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// The network filter

/// One instruction of a classic BPF program, as `struct sock_filter` lays it out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Instruction {
    pub code: u16,
    pub jump_true: u8,
    pub jump_false: u8,
    pub value: u32,
}

const LOAD: u16 = 0x20; // BPF_LD | BPF_W | BPF_ABS
const AND: u16 = 0x54; // BPF_ALU | BPF_AND | BPF_K
const IF_EQUAL: u16 = 0x15; // BPF_JMP | BPF_JEQ | BPF_K
const IF_AT_LEAST: u16 = 0x35; // BPF_JMP | BPF_JGE | BPF_K
const RETURN: u16 = 0x06; // BPF_RET | BPF_K

const ALLOW: u32 = 0x7fff_0000; // SECCOMP_RET_ALLOW
const REFUSE: u32 = 0x0005_0001; // SECCOMP_RET_ERRNO | EPERM
const KILL: u32 = 0x8000_0000; // SECCOMP_RET_KILL_PROCESS

// Offsets in `struct seccomp_data`; an argument's low half comes first on both architectures.
const SYSCALL: u32 = 0;
const ARCHITECTURE: u32 = 4;
const FIRST_ARGUMENT: u32 = 16;
const SECOND_ARGUMENT: u32 = 24;

/// The seccomp program of a run with the network off, for the machine `arch`
/// ([`std::env::consts::ARCH`]); `None` for one its system call numbers are not known for.
///
/// `socket` makes IPv4, IPv6 and netlink sockets, which belong to the run's own network
/// namespace, and `socketpair` makes connected local pairs. Every other socket, and io_uring,
/// which makes sockets without either call, is refused with `EPERM`. A call of another
/// architecture, whose numbers mean other calls, ends the process.
pub fn network_off_filter(arch: &str) -> Option<Vec<Instruction>> {
    let (audit_arch, socket, socketpair, other_abi) = match arch {
        // x32 calls come with x86_64's architecture and this bit in the number.
        "x86_64" => (0xc000_003e, 41, 53, Some(0x4000_0000)),
        "aarch64" => (0xc000_00b7, 198, 199, None),
        _ => return None,
    };
    let op = |code, value| Instruction { code, jump_true: 0, jump_false: 0, value };
    // `jump_true` skips the next `skip` instructions, `jump_false` goes on.
    let skip_if = |code, value, skip| Instruction { code, jump_true: skip, jump_false: 0, value };
    // Returns `verdict` when the value read last compares true with `value`.
    let return_if = |code, value, verdict| [Instruction { code, jump_true: 0, jump_false: 1, value }, op(RETURN, verdict)];

    let mut program = vec![op(LOAD, ARCHITECTURE), skip_if(IF_EQUAL, audit_arch, 1), op(RETURN, KILL), op(LOAD, SYSCALL)];
    if let Some(bit) = other_abi {
        program.extend(return_if(IF_AT_LEAST, bit, KILL));
    }
    for io_uring in [425, 426, 427] {
        program.extend(return_if(IF_EQUAL, io_uring, REFUSE));
    }
    let mut families = vec![op(LOAD, FIRST_ARGUMENT)];
    // AF_INET, AF_INET6, AF_NETLINK
    for family in [2, 10, 16] {
        families.extend(return_if(IF_EQUAL, family, ALLOW));
    }
    families.push(op(RETURN, REFUSE));
    // AF_UNIX, then SOCK_STREAM or SOCK_SEQPACKET without the flags beside the type.
    let mut pairs = vec![op(LOAD, FIRST_ARGUMENT), skip_if(IF_EQUAL, 1, 1), op(RETURN, REFUSE), op(LOAD, SECOND_ARGUMENT), op(AND, 0xf)];
    for kind in [1, 5] {
        pairs.extend(return_if(IF_EQUAL, kind, ALLOW));
    }
    pairs.push(op(RETURN, REFUSE));

    program.push(Instruction { code: IF_EQUAL, jump_true: 0, jump_false: families.len() as u8, value: socket });
    program.extend(families);
    program.push(Instruction { code: IF_EQUAL, jump_true: 0, jump_false: pairs.len() as u8, value: socketpair });
    program.extend(pairs);
    program.push(op(RETURN, ALLOW));
    Some(program)
}

/// The bwrap command `argv` with the filter of a run with the network off, and the pipe it reads
/// the filter from, to keep until bwrap has started. bwrap closes its end before the command.
fn with_network_off(argv: &[String]) -> io::Result<(std::process::Command, io::PipeReader)> {
    use std::io::Write;
    use std::os::fd::AsRawFd;
    let program = network_off_filter(std::env::consts::ARCH)
        .ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, format!("no network filter for {}", std::env::consts::ARCH)))?;
    let bytes: Vec<u8> = program
        .iter()
        .flat_map(|i| {
            let [a, b] = i.code.to_ne_bytes();
            let [v0, v1, v2, v3] = i.value.to_ne_bytes();
            [a, b, i.jump_true, i.jump_false, v0, v1, v2, v3]
        })
        .collect();
    let (reader, mut writer) = io::pipe()?;
    // Far less than a pipe holds, so nothing has to read it yet.
    writer.write_all(&bytes)?;
    drop(writer);
    // SAFETY: clears close-on-exec on a descriptor this function owns, so bwrap inherits it.
    if unsafe { libc::fcntl(reader.as_raw_fd(), libc::F_SETFD, 0) } == -1 {
        return Err(io::Error::last_os_error());
    }
    let mut command = std::process::Command::new(&argv[0]);
    command.args(["--seccomp", &reader.as_raw_fd().to_string()]).args(&argv[1..]);
    Ok((command, reader))
}

// ---------------------------------------------------------------------------------------------
// The supervisor

/// How a supervised command ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    Code(i32),
    Signal(i32),
}

extern "C" fn survive(_: libc::c_int) {}

/// `__sandbox-run`: the process between the node and `bwrap` when a run mounts placeholders or
/// has the network off. Without placeholders it becomes `bwrap`.
/// Interrupts and terminations sent to the command's process group reach `bwrap` directly;
/// the supervisor outlives them (a handler, which `exec` resets, not an ignored signal, which
/// the command would inherit), removes the placeholders, and ends as `bwrap` ended.
pub fn supervise_main(args: &[String]) -> i32 {
    for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT] {
        // SAFETY: installs an empty handler, which is async-signal-safe.
        unsafe { libc::signal(sig, survive as extern "C" fn(libc::c_int) as libc::sighandler_t) };
    }
    match run_supervised(args) {
        Exit::Code(code) => code,
        Exit::Signal(sig) => {
            // SAFETY: restores the default action and re-raises the signal bwrap died of.
            unsafe {
                libc::signal(sig, libc::SIG_DFL);
                libc::raise(sig);
            }
            128 + sig
        }
    }
}

/// Records the placeholders, runs the `bwrap` command, then removes each placeholder that is
/// still empty and that no other running sandbox recorded (codex-rs `linux_run_main.rs`,
/// `run_bwrap_in_child_with_synthetic_mount_cleanup`).
pub fn run_supervised(args: &[String]) -> Exit {
    let SupervisorArgs { network_off, recorded, argv } = match parse_supervisor_args(args) {
        Ok(parsed) => parsed,
        Err(e) => {
            eprintln!("{SUPERVISOR_SUBCOMMAND}: {e}");
            return Exit::Code(125);
        }
    };
    // The pipe stays open until bwrap has it.
    let (mut command, _filter) = if network_off {
        match with_network_off(&argv) {
            Ok((command, filter)) => (command, Some(filter)),
            Err(e) => {
                eprintln!("{SUPERVISOR_SUBCOMMAND}: cannot turn the network off: {e}");
                return Exit::Code(125);
            }
        }
    } else {
        let mut command = std::process::Command::new(&argv[0]);
        command.args(&argv[1..]);
        (command, None)
    };
    let Some((registry, placeholders)) = recorded else {
        use std::os::unix::process::CommandExt;
        let e = command.exec();
        eprintln!("{SUPERVISOR_SUBCOMMAND}: cannot start {}: {e}", argv[0]);
        return Exit::Code(127);
    };
    let marks = match register(&registry, &placeholders) {
        Ok(marks) => marks,
        Err(e) => {
            eprintln!("{SUPERVISOR_SUBCOMMAND}: cannot record the sandbox placeholders in {}: {e}", registry.display());
            return Exit::Code(125);
        }
    };
    let status = command.status();
    release(&registry, &marks);
    match status {
        Ok(status) => {
            use std::os::unix::process::ExitStatusExt;
            match (status.code(), status.signal()) {
                (Some(code), _) => Exit::Code(code),
                (None, Some(sig)) => Exit::Signal(sig),
                (None, None) => Exit::Code(1),
            }
        }
        Err(e) => {
            eprintln!("{SUPERVISOR_SUBCOMMAND}: cannot start {}: {e}", argv[0]);
            Exit::Code(127)
        }
    }
}

struct SupervisorArgs {
    network_off: bool,
    /// The registry and the placeholders to record in it, when the run mounts any.
    recorded: Option<(PathBuf, Vec<Placeholder>)>,
    argv: Vec<String>,
}

fn parse_supervisor_args(args: &[String]) -> Result<SupervisorArgs, String> {
    let mut it = args.iter();
    let mut network_off = false;
    let mut registry = None;
    let mut placeholders = Vec::new();
    loop {
        match it.next().map(String::as_str) {
            Some("--network-off") => network_off = true,
            Some("--registry") => registry = Some(PathBuf::from(it.next().ok_or("--registry needs a directory")?)),
            Some("--file") => {
                placeholders.push(Placeholder { path: it.next().ok_or("--file needs a path")?.into(), kind: PlaceholderKind::File })
            }
            Some("--dir") => {
                placeholders.push(Placeholder { path: it.next().ok_or("--dir needs a path")?.into(), kind: PlaceholderKind::Dir })
            }
            Some("--") => break,
            Some(other) => return Err(format!("unknown argument {other}")),
            None => return Err("no command after --".into()),
        }
    }
    let argv: Vec<String> = it.cloned().collect();
    if argv.is_empty() {
        return Err("no command after --".into());
    }
    let recorded = match (registry, placeholders.is_empty()) {
        (Some(registry), _) => Some((registry, placeholders)),
        (None, true) => None,
        (None, false) => return Err("--registry is required".into()),
    };
    Ok(SupervisorArgs { network_off, recorded, argv })
}

/// The registry folder of one placeholder path: running sandboxes leave a file named by their
/// supervisor's process id in it.
fn marker_dir(registry: &Path, path: &Path) -> PathBuf {
    use sha2::{Digest, Sha256};
    use std::os::unix::ffi::OsStrExt;
    registry.join(hex::encode(Sha256::digest(path.as_os_str().as_bytes())))
}

/// The registry's lock, held while recording and releasing.
struct RegistryLock(#[allow(dead_code)] std::fs::File);

fn lock(registry: &Path) -> io::Result<RegistryLock> {
    use std::os::unix::io::AsRawFd;
    let file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(registry.join(".lock"))?;
    // SAFETY: flock on a descriptor this function owns; it is released when the file closes.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(RegistryLock(file))
}

struct Mark {
    dir: PathBuf,
    file: PathBuf,
    placeholder: Placeholder,
}

fn register(registry: &Path, placeholders: &[Placeholder]) -> io::Result<Vec<Mark>> {
    let _lock = lock(registry)?;
    let pid = std::process::id().to_string();
    let mut marks = Vec::new();
    for p in placeholders {
        let dir = marker_dir(registry, &p.path);
        std::fs::create_dir_all(&dir)?;
        let file = dir.join(&pid);
        std::fs::write(&file, format!("{:?}\n{}\n", p.kind, p.path.display()))?;
        marks.push(Mark { dir, file, placeholder: p.clone() });
    }
    Ok(marks)
}

fn release(registry: &Path, marks: &[Mark]) {
    let Ok(_lock) = lock(registry) else { return };
    for mark in marks {
        let _ = std::fs::remove_file(&mark.file);
        let mut active = false;
        if let Ok(entries) = std::fs::read_dir(&mark.dir) {
            for entry in entries.flatten() {
                let pid = entry.file_name().to_str().and_then(|n| n.parse::<i32>().ok());
                if pid.is_some_and(process_alive) {
                    active = true;
                } else {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
        if active {
            continue;
        }
        remove_placeholder(&mark.placeholder);
        let _ = std::fs::remove_dir(&mark.dir);
    }
}

fn process_alive(pid: i32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    pid > 0 && (unsafe { libc::kill(pid, 0) } == 0 || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM))
}

/// Removes a placeholder that is still what bubblewrap made: an empty file or an empty folder
/// (codex-rs `remove_synthetic_mount_target`).
fn remove_placeholder(p: &Placeholder) {
    let Ok(meta) = std::fs::symlink_metadata(&p.path) else { return };
    match p.kind {
        PlaceholderKind::File if meta.is_file() && meta.len() == 0 => {
            let _ = std::fs::remove_file(&p.path);
        }
        PlaceholderKind::Dir if meta.is_dir() => {
            let _ = std::fs::remove_dir(&p.path);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sandbox::SandboxPath;

    /// A fresh directory in the repository's `.scratch/`, by its real path.
    fn scratch() -> (tempfile::TempDir, PathBuf) {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch/sandbox-linux");
        std::fs::create_dir_all(&base).unwrap();
        let dir = tempfile::Builder::new().prefix("x9l").tempdir_in(&base).unwrap();
        let real = dir.path().canonicalize().unwrap();
        (dir, real)
    }

    fn entry(path: &Path, access: Access) -> SandboxPath {
        SandboxPath { target: Target::Path(path.to_path_buf()), access }
    }

    fn s(p: &Path) -> String {
        p.to_str().unwrap().to_string()
    }

    /// Index of the window `w` in `args`.
    fn find_seq(args: &[String], w: &[&str]) -> Option<usize> {
        args.windows(w.len()).position(|x| x.iter().zip(w).all(|(a, b)| a == b))
    }

    /// A registry shared by the argument tests, in the repository's `.scratch/`.
    fn unit_registry() -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch/sandbox-linux/unit-state");
        std::fs::create_dir_all(&dir).unwrap();
        registry_in(&dir)
    }

    fn unit_host() -> Host {
        Host { registry: Some(unit_registry()), ..Host::default() }
    }

    fn build(sandbox: &Sandbox, cwd: &Path) -> Vec<String> {
        bwrap_args(sandbox, cwd, &unit_host(), false).unwrap().expect("wrapped").args
    }

    #[test]
    fn fr_x9l_linux_write_only_where_asked() {
        let (_d, root) = scratch();
        let proj = root.join("proj");
        std::fs::create_dir(&proj).unwrap();
        let sandbox = Sandbox { read_all: true, paths: vec![entry(&proj, Access::Write)], network: true, deny_read_globs: vec![] };
        let args = build(&sandbox, &proj);
        assert_eq!(&args[..2], ["--new-session", "--die-with-parent"]);
        assert!(find_seq(&args, &["--ro-bind", "/", "/", "--dev", "/dev"]).is_some(), "{args:?}");
        let p = s(&proj);
        assert!(find_seq(&args, &["--bind", &p, &p]).is_some(), "{args:?}");
        assert_eq!(args.iter().filter(|a| *a == "--bind").count(), 1, "one writable bind only: {args:?}");
        for flag in ["--unshare-user", "--unshare-pid", "--unshare-ipc", "--cap-drop"] {
            assert!(args.iter().any(|a| a == flag), "{flag} missing: {args:?}");
        }
        assert!(!args.iter().any(|a| a == "--unshare-net"));
    }

    #[test]
    fn fr_x9l_linux_network_off_unshares_the_network() {
        let (_d, root) = scratch();
        let sandbox = Sandbox { read_all: true, paths: vec![], network: false, deny_read_globs: vec![] };
        let args = build(&sandbox, &root);
        assert!(args.iter().any(|a| a == "--unshare-net"), "{args:?}");
        assert!(!args.iter().any(|a| a == "--bind"), "nothing writable: {args:?}");
    }

    #[test]
    fn fr_x9l_linux_full_access_runs_unwrapped_and_full_write_without_network_is_wrapped() {
        let (_d, root) = scratch();
        let open = Sandbox { read_all: true, paths: vec![entry(Path::new("/"), Access::Write)], network: true, deny_read_globs: vec![] };
        assert_eq!(bwrap_args(&open, &root, &Host::default(), false).unwrap(), None);
        let offline = Sandbox { network: false, ..open };
        let args = build(&offline, &root);
        assert!(find_seq(&args, &["--bind", "/", "/"]).is_some(), "{args:?}");
        assert!(args.iter().any(|a| a == "--unshare-net"), "{args:?}");
    }

    #[test]
    fn fr_x9l_linux_denied_directory_and_file_are_masked_after_the_binds() {
        let (_d, root) = scratch();
        let proj = root.join("proj");
        let secrets = proj.join("secrets");
        std::fs::create_dir_all(&secrets).unwrap();
        let key = proj.join("key.pem");
        std::fs::write(&key, "k").unwrap();
        let sandbox = Sandbox {
            read_all: true,
            paths: vec![entry(&proj, Access::Write), entry(&secrets, Access::Deny), entry(&key, Access::Deny)],
            network: true,
            deny_read_globs: vec![],
        };
        let args = build(&sandbox, &proj);
        let (p, sec, k) = (s(&proj), s(&secrets), s(&key));
        let bind = find_seq(&args, &["--bind", &p, &p]).unwrap();
        let dir_mask = find_seq(&args, &["--perms", "000", "--tmpfs", &sec, "--remount-ro", &sec]).expect("dir masked");
        let denied = s(&denied_file(&unit_registry()));
        let file_mask = find_seq(&args, &["--ro-bind", &denied, &k]).expect("file masked");
        assert!(bind < dir_mask && bind < file_mask, "{args:?}");
    }

    #[test]
    fn fr_x9l_linux_a_denied_parent_of_a_writable_path_stays_traversable_only() {
        let (_d, root) = scratch();
        let home = root.join("home");
        let out = home.join("a/out");
        std::fs::create_dir_all(&out).unwrap();
        let sandbox = Sandbox {
            read_all: true,
            paths: vec![entry(&home, Access::Deny), entry(&out, Access::Write)],
            network: true,
            deny_read_globs: vec![],
        };
        let args = build(&sandbox, &root);
        let (h, a, o) = (s(&home), s(&home.join("a")), s(&out));
        let mask = find_seq(&args, &["--perms", "111", "--tmpfs", &h, "--dir", &a, "--dir", &o, "--remount-ro", &h]).expect("masked");
        let bind = find_seq(&args, &["--bind", &o, &o]).expect("bound");
        assert!(mask < bind, "{args:?}");
    }

    #[test]
    fn fr_x9l_linux_read_entry_inside_a_writable_one_is_bound_read_only_after_it() {
        let (_d, root) = scratch();
        let proj = root.join("proj");
        let git = proj.join(".git");
        std::fs::create_dir_all(&git).unwrap();
        let sandbox = Sandbox {
            read_all: true,
            paths: vec![entry(&proj, Access::Write), entry(&git, Access::Read)],
            network: true,
            deny_read_globs: vec![],
        };
        let args = build(&sandbox, &proj);
        let (p, g) = (s(&proj), s(&git));
        assert!(find_seq(&args, &["--bind", &p, &p]).unwrap() < find_seq(&args, &["--ro-bind", &g, &g]).unwrap(), "{args:?}");
    }

    #[test]
    fn fr_x9l_linux_the_most_restrictive_entry_on_a_path_wins() {
        let (_d, root) = scratch();
        let proj = root.join("proj");
        std::fs::create_dir(&proj).unwrap();
        let sandbox = Sandbox {
            read_all: true,
            paths: vec![entry(&proj, Access::Write), entry(&proj, Access::Deny)],
            network: true,
            deny_read_globs: vec![],
        };
        let args = build(&sandbox, &root);
        assert!(!args.iter().any(|a| a == "--bind"), "{args:?}");
        assert!(find_seq(&args, &["--tmpfs", &s(&proj)]).is_some(), "{args:?}");
    }

    #[test]
    fn fr_x9l_linux_restricted_read_starts_from_an_empty_root() {
        let (_d, root) = scratch();
        let proj = root.join("proj");
        std::fs::create_dir(&proj).unwrap();
        let sandbox = Sandbox {
            read_all: false,
            paths: vec![SandboxPath { target: Target::Minimal, access: Access::Read }, entry(&proj, Access::Write)],
            network: true,
            deny_read_globs: vec![],
        };
        let args = build(&sandbox, &proj);
        assert_eq!(&args[2..6], ["--tmpfs", "/", "--dev", "/dev"]);
        assert!(find_seq(&args, &["--ro-bind", "/", "/"]).is_none(), "{args:?}");
        assert!(find_seq(&args, &["--ro-bind", "/usr", "/usr"]).is_some(), "{args:?}");
        let p = s(&proj);
        assert!(find_seq(&args, &["--bind", &p, &p]).is_some(), "{args:?}");
    }

    #[test]
    fn fr_x9l_linux_deny_globs_are_expanded_and_masked() {
        let (_d, root) = scratch();
        let proj = root.join("proj");
        std::fs::create_dir_all(proj.join("a/b")).unwrap();
        for f in [".env", "a/.env", "a/b/.env", "a/x.txt", "a/b/id.key"] {
            std::fs::write(proj.join(f), "s").unwrap();
        }
        let sandbox = Sandbox {
            read_all: true,
            paths: vec![entry(&proj, Access::Write)],
            network: true,
            deny_read_globs: vec![format!("{}/**/.env", s(&proj)), "a/**/*.{key,pem}".into()],
        };
        let args = build(&sandbox, &proj);
        for f in [".env", "a/.env", "a/b/.env", "a/b/id.key"] {
            let m = s(&proj.join(f));
            assert!(find_seq(&args, &["--ro-bind", &s(&denied_file(&unit_registry())), &m]).is_some(), "{f} not masked: {args:?}");
        }
        assert!(!args.iter().any(|a| a.ends_with("x.txt")), "{args:?}");
    }

    #[test]
    fn fr_x9l_linux_glob_matching_follows_codex() {
        let m = |p: &str, path: &str| {
            let parts: Vec<String> = path.split('/').map(String::from).collect();
            Glob::parse(p).matches(&parts)
        };
        assert!(m("**/.env", ".env"));
        assert!(m("**/.env", "a/b/.env"));
        assert!(!m("*.env", "a/x.env"), "* stays in one component");
        assert!(m("*.env", "x.env"));
        assert!(m("a/**", "a/b/c"));
        assert!(!m("a/**", "a"));
        assert!(m("id_[a-z]sa", "id_rsa"));
        assert!(!m("id_[!r]sa", "id_rsa"));
        assert!(m("x[1", "x[1"), "an unclosed class is literal");
        assert!(m("?.key", "a.key") && !m("?.key", "ab.key"));
        assert_eq!(expand_braces("a/{b,c{d,e}}/f").unwrap(), ["a/b/f", "a/cd/f", "a/ce/f"]);
    }

    #[test]
    fn fr_x9l_linux_refuses_what_it_cannot_enforce() {
        let (_d, root) = scratch();
        let proj = root.join("proj");
        std::fs::create_dir(&proj).unwrap();
        let base = Sandbox { read_all: true, paths: vec![entry(&proj, Access::Write)], network: true, deny_read_globs: vec![] };
        let err = |sandbox: Sandbox| bwrap_args(&sandbox, &proj, &Host::default(), false).unwrap_err().reason;

        let relative = Sandbox { paths: vec![entry(Path::new("rel"), Access::Write)], ..base.clone() };
        assert!(err(relative).contains("not absolute"));

        let minimal_write = Sandbox { paths: vec![SandboxPath { target: Target::Minimal, access: Access::Write }], ..base.clone() };
        assert!(err(minimal_write).contains("minimal"));

        let root_glob = Sandbox { deny_read_globs: vec!["/*.env".into()], ..base.clone() };
        assert!(err(root_glob).contains("directory prefix"));

        let mut no_registry = base.clone();
        no_registry.paths.push(entry(&proj.join(".codex"), Access::Read));
        assert!(err(no_registry).contains("registry"));

        let link = proj.join("link");
        std::os::unix::fs::symlink(&root, &link).unwrap();
        let mut through_link = base.clone();
        through_link.paths.push(entry(&link.join("proj"), Access::Deny));
        assert!(err(through_link).contains("symlink"));
    }

    #[test]
    fn fr_x9l_linux_a_missing_denied_path_outside_writable_paths_needs_no_mask() {
        let (_d, root) = scratch();
        let sandbox = Sandbox {
            read_all: true,
            paths: vec![entry(&root.join("nothing/here"), Access::Deny)],
            network: true,
            deny_read_globs: vec![],
        };
        let args = build(&sandbox, &root);
        assert!(!args.iter().any(|a| a.contains("nothing")), "{args:?}");
    }

    #[test]
    fn fr_x9l_linux_wsl_views_are_hidden() {
        let (_d, root) = scratch();
        let sandbox = Sandbox { read_all: true, paths: vec![], network: true, deny_read_globs: vec![] };
        let host = Host { tmpdir: None, wsl_interop: true, wslg_duplicate_root: true, registry: None, ..Host::default() };
        let args = bwrap_args(&sandbox, &root, &host, false).unwrap().unwrap().args;
        assert!(find_seq(&args, &["--tmpfs", WSL_INTEROP_DIR]).is_some(), "{args:?}");
        assert!(find_seq(&args, &["--perms", "000", "--tmpfs", WSLG_DISTRO_ROOT]).is_some(), "{args:?}");
        let inside = bwrap_args(&sandbox, Path::new("/mnt/wslg/distro/home"), &host, false).unwrap_err();
        assert!(inside.reason.contains(WSLG_DISTRO_ROOT));
    }

    #[test]
    fn fr_x9l_linux_special_paths_resolve_on_the_node() {
        let (_d, root) = scratch();
        let tmp = root.join("tmp");
        std::fs::create_dir(&tmp).unwrap();
        let sandbox = Sandbox {
            read_all: true,
            paths: vec![SandboxPath { target: Target::Tmpdir, access: Access::Write }],
            network: true,
            deny_read_globs: vec![],
        };
        let host = Host { tmpdir: Some(tmp.clone()), ..Host::default() };
        let args = bwrap_args(&sandbox, &root, &host, false).unwrap().unwrap().args;
        let t = s(&tmp);
        assert!(find_seq(&args, &["--bind", &t, &t]).is_some(), "{args:?}");
    }

    #[test]
    fn fr_x9l_linux_missing_bwrap_is_refused_with_the_reason() {
        let none = find(None, Some(OsString::from("/nonexistent-ember-bin"))).unwrap_err();
        assert!(none.reason.contains("bubblewrap") && none.reason.contains("install-bwrap.sh"), "{none}");
        let named = find(Some(OsString::from("/nonexistent-ember-bin/bwrap")), None).unwrap_err();
        assert!(named.reason.contains(BWRAP_ENV), "{named}");
    }

    #[test]
    fn fr_x9l_linux_wrap_puts_the_command_after_the_separator() {
        let argv = wrap_argv("/usr/bin/bwrap", vec!["--unshare-net".into()], vec!["ls".into(), "-l".into()]);
        assert_eq!(argv, ["/usr/bin/bwrap", "--unshare-net", "--", "ls", "-l"]);
    }

    /// A host whose placeholder registry is `registry`.
    fn host_with(registry: &Path) -> Host {
        std::fs::create_dir_all(registry).unwrap();
        Host { registry: Some(registry.to_path_buf()), ..Host::default() }
    }

    #[test]
    fn fr_x9l_linux_missing_protected_paths_get_placeholders_instead_of_a_refusal() {
        let (_d, root) = scratch();
        let proj = root.join("proj");
        std::fs::create_dir(&proj).unwrap();
        let sandbox = Sandbox {
            read_all: true,
            paths: vec![
                entry(&proj, Access::Write),
                entry(&proj.join(".codex"), Access::Read),
                entry(&proj.join("notes.md"), Access::Read),
                entry(&proj.join("later/secret"), Access::Deny),
            ],
            network: true,
            deny_read_globs: vec![],
        };
        let plan = bwrap_args(&sandbox, &proj, &host_with(&root.join("registry")), false).unwrap().unwrap();
        let (p, codex, notes, later) = (s(&proj), s(&proj.join(".codex")), s(&proj.join("notes.md")), s(&proj.join("later")));
        let bind = find_seq(&plan.args, &["--bind", &p, &p]).unwrap();
        let dir = find_seq(&plan.args, &["--perms", "555", "--tmpfs", &codex, "--remount-ro", &codex]).expect("empty read-only dir");
        let file = find_seq(&plan.args, &["--ro-bind", "/dev/null", &notes]).expect("empty read-only file");
        let deny = find_seq(&plan.args, &["--ro-bind", "/dev/null", &later]).expect("first missing component");
        assert!(bind < dir && bind < file && bind < deny, "{:?}", plan.args);
        assert_eq!(
            plan.placeholders,
            [
                Placeholder { path: proj.join(".codex"), kind: PlaceholderKind::Dir },
                Placeholder { path: proj.join("later"), kind: PlaceholderKind::File },
                Placeholder { path: proj.join("notes.md"), kind: PlaceholderKind::File },
            ]
        );
        // Nothing is created while the arguments are built.
        assert!(!proj.join(".codex").exists() && !proj.join("later").exists());
    }

    #[test]
    fn fr_x9l_linux_existing_protected_paths_need_no_placeholder() {
        let (_d, root) = scratch();
        let proj = root.join("proj");
        std::fs::create_dir_all(proj.join(".git")).unwrap();
        let sandbox = Sandbox {
            read_all: true,
            paths: vec![entry(&proj, Access::Write), entry(&proj.join(".git"), Access::Read)],
            network: true,
            deny_read_globs: vec![],
        };
        let plan = bwrap_args(&sandbox, &proj, &host_with(&root.join("registry")), false).unwrap().unwrap();
        assert!(plan.placeholders.is_empty(), "{:?}", plan.placeholders);
    }

    #[test]
    fn fr_x9l_linux_the_placeholder_registry_is_read_only_inside_a_writable_path() {
        let (_d, root) = scratch();
        let registry = root.join("home/.ember/sandbox-placeholders");
        let sandbox = Sandbox { read_all: true, paths: vec![entry(&root, Access::Write)], network: true, deny_read_globs: vec![] };
        let args = bwrap_args(&sandbox, &root, &host_with(&registry), false).unwrap().unwrap().args;
        let (r, reg) = (s(&root), s(&registry));
        assert!(find_seq(&args, &["--bind", &r, &r]).unwrap() < find_seq(&args, &["--ro-bind", &reg, &reg]).unwrap(), "{args:?}");
    }

    #[test]
    fn fr_x9l_linux_pipes_get_a_new_session_and_a_pty_run_keeps_its_terminal() {
        let (_d, root) = scratch();
        let proj = root.join("proj");
        std::fs::create_dir(&proj).unwrap();
        let sandbox = Sandbox { read_all: true, paths: vec![entry(&proj, Access::Write)], network: false, deny_read_globs: vec![] };
        let pipes = bwrap_args(&sandbox, &proj, &Host::default(), false).unwrap().unwrap().args;
        assert_eq!(&pipes[..2], ["--new-session", "--die-with-parent"]);
        let pty = bwrap_args(&sandbox, &proj, &Host::default(), true).unwrap().unwrap().args;
        assert!(!pty.iter().any(|a| a == "--new-session"), "{pty:?}");
        assert_eq!(pty[0], "--die-with-parent");
        assert!(find_seq(&pty, &["--dev", "/dev"]).is_some(), "a fresh /dev with /dev/pts and /dev/tty: {pty:?}");
        assert_eq!(pty.len() + 1, pipes.len(), "only --new-session differs");

        let offline = Sandbox { read_all: true, paths: vec![entry(Path::new("/"), Access::Write)], network: false, deny_read_globs: vec![] };
        assert_eq!(full_filesystem_args(false, false, false)[0], "--new-session");
        assert!(!bwrap_args(&offline, &proj, &Host::default(), true).unwrap().unwrap().args.iter().any(|a| a == "--new-session"));
    }

    #[test]
    fn fr_x9l_linux_git_file_points_to_a_read_only_gitdir() {
        let (_d, root) = scratch();
        let main = root.join("main");
        let gitdir = main.join(".git/worktrees/wt");
        let wt = root.join("wt");
        std::fs::create_dir_all(&gitdir).unwrap();
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::write(wt.join(".git"), "gitdir: ../main/.git/worktrees/wt\n").unwrap();
        assert_eq!(gitdir_from_file(&wt.join(".git")), Some(gitdir.clone()));
        let sandbox = Sandbox {
            read_all: true,
            paths: vec![entry(&wt, Access::Write), entry(&main, Access::Write), entry(&wt.join(".git"), Access::Read)],
            network: true,
            deny_read_globs: vec![],
        };
        let args = bwrap_args(&sandbox, &wt, &host_with(&root.join("registry")), false).unwrap().unwrap().args;
        let (m, g, f) = (s(&main), s(&gitdir), s(&wt.join(".git")));
        let bind = find_seq(&args, &["--bind", &m, &m]).unwrap();
        let ro = find_seq(&args, &["--ro-bind", &g, &g]).expect("the gitdir is read-only");
        assert!(bind < ro, "{args:?}");
        assert!(find_seq(&args, &["--ro-bind", &f, &f]).is_some(), "the .git file itself is read-only: {args:?}");

        // A pointer to a folder that does not exist adds nothing.
        std::fs::write(wt.join(".git"), "gitdir: /nonexistent-ember/gitdir\n").unwrap();
        assert_eq!(gitdir_from_file(&wt.join(".git")), None);
    }

    #[test]
    fn fr_x9l_linux_supervisor_removes_its_placeholders_unless_another_run_holds_them() {
        let (_d, root) = scratch();
        let registry = root.join("registry");
        std::fs::create_dir(&registry).unwrap();
        // What bubblewrap leaves as mount points.
        let file = root.join("later");
        let dir = root.join(".codex");
        std::fs::write(&file, "").unwrap();
        std::fs::create_dir(&dir).unwrap();
        let args = |code: i32| -> Vec<String> {
            let mut a = vec!["--registry".to_string(), s(&registry), "--file".into(), s(&file), "--dir".into(), s(&dir), "--".into()];
            a.extend(["/bin/sh".to_string(), "-c".into(), format!("exit {code}")]);
            a
        };
        // Another running sandbox (a live process: this test's parent) recorded the file.
        let held = marker_dir(&registry, &file);
        std::fs::create_dir_all(&held).unwrap();
        // SAFETY: getppid has no preconditions.
        let other = unsafe { libc::getppid() };
        std::fs::write(held.join(other.to_string()), "").unwrap();
        assert_eq!(run_supervised(&args(3)), Exit::Code(3));
        assert!(file.exists(), "a placeholder another run holds stays");
        assert!(!dir.exists(), "an unheld placeholder is removed");

        // That run ended; its record is stale.
        std::fs::remove_file(held.join(other.to_string())).unwrap();
        std::fs::write(held.join("999999999"), "").unwrap();
        assert_eq!(run_supervised(&args(0)), Exit::Code(0));
        assert!(!file.exists(), "removed once nobody holds it");
        assert!(!marker_dir(&registry, &file).exists());

        // A placeholder something wrote to is not a placeholder any more.
        std::fs::write(&file, "real data").unwrap();
        assert_eq!(run_supervised(&args(0)), Exit::Code(0));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "real data");
        assert_eq!(run_supervised(&["--registry".into()]), Exit::Code(125));
    }

    #[test]
    fn fr_x9l_linux_supervisor_argv_names_the_placeholders_then_bwrap() {
        let argv = supervisor_argv(
            "/opt/ember-node",
            false,
            Some(Path::new("/home/u/.ember/sandbox-placeholders")),
            &[Placeholder { path: "/p/.codex".into(), kind: PlaceholderKind::Dir }, Placeholder { path: "/p/x".into(), kind: PlaceholderKind::File }],
            vec!["/usr/bin/bwrap".into(), "--".into(), "ls".into()],
        )
        .unwrap();
        assert_eq!(
            argv,
            [
                "/opt/ember-node", SUPERVISOR_SUBCOMMAND, "--registry", "/home/u/.ember/sandbox-placeholders", "--dir", "/p/.codex",
                "--file", "/p/x", "--", "/usr/bin/bwrap", "--", "ls",
            ]
        );
        let parsed = parse_supervisor_args(&argv[2..]).unwrap();
        let (registry, placeholders) = parsed.recorded.unwrap();
        assert_eq!(registry, Path::new("/home/u/.ember/sandbox-placeholders"));
        assert_eq!(placeholders.len(), 2);
        assert_eq!(parsed.argv, ["/usr/bin/bwrap", "--", "ls"]);
        assert!(!parsed.network_off);
    }

    #[test]
    fn fr_x9l_linux_supervisor_argv_of_a_run_with_the_network_off() {
        let bwrap = || vec!["/usr/bin/bwrap".to_string(), "--".into(), "ls".into()];
        let argv = supervisor_argv("/opt/ember-node", true, None, &[], bwrap()).unwrap();
        assert_eq!(argv, ["/opt/ember-node", SUPERVISOR_SUBCOMMAND, "--network-off", "--", "/usr/bin/bwrap", "--", "ls"]);
        let parsed = parse_supervisor_args(&argv[2..]).unwrap();
        assert!(parsed.network_off && parsed.recorded.is_none());
        assert_eq!(parsed.argv, bwrap());
        let placeholder = Placeholder { path: "/p/x".into(), kind: PlaceholderKind::File };
        assert!(supervisor_argv("/opt/ember-node", true, None, &[placeholder], bwrap()).is_err(), "a placeholder needs the registry");
    }

    /// What the kernel answers for one system call: the program run on its `seccomp_data`.
    fn verdict(program: &[Instruction], arch: u32, call: u32, args: [u64; 2]) -> u32 {
        let mut data = Vec::new();
        data.extend(call.to_le_bytes());
        data.extend(arch.to_le_bytes());
        data.extend(0u64.to_le_bytes());
        args.iter().for_each(|a| data.extend(a.to_le_bytes()));
        let (mut at, mut held) = (0, 0);
        loop {
            let i = program[at];
            at += 1;
            let jump = |yes: bool| usize::from(if yes { i.jump_true } else { i.jump_false });
            match i.code {
                LOAD => held = u32::from_le_bytes(data[i.value as usize..][..4].try_into().unwrap()),
                AND => held &= i.value,
                IF_EQUAL => at += jump(held == i.value),
                IF_AT_LEAST => at += jump(held >= i.value),
                RETURN => return i.value,
                other => panic!("instruction {other:#x}"),
            }
        }
    }

    #[test]
    fn fr_x9l_linux_network_off_filter_names_the_sockets_a_command_makes() {
        for (name, arch, socket, socketpair) in [("x86_64", 0xc000_003e, 41, 53), ("aarch64", 0xc000_00b7, 198, 199)] {
            let program = network_off_filter(name).unwrap();
            let ask = |call, args| verdict(&program, arch, call, args);
            let (stream, dgram, seqpacket) = (1, 2, 5);
            let flags = 0o2_004_000; // SOCK_CLOEXEC | SOCK_NONBLOCK
            for family in [2, 10, 16] {
                assert_eq!(ask(socket, [family, stream | flags]), ALLOW, "{name}: socket family {family}");
            }
            for family in [0, 1, 17, 40, 0xffff_ffff] {
                assert_eq!(ask(socket, [family, stream]), REFUSE, "{name}: socket family {family}");
            }
            // The kernel reads the low half of the argument only.
            assert_eq!(ask(socket, [(1 << 32) | 1, stream]), REFUSE);
            for kind in [stream, seqpacket] {
                assert_eq!(ask(socketpair, [1, kind | flags]), ALLOW, "{name}: pair of type {kind}");
            }
            assert_eq!(ask(socketpair, [1, dgram]), REFUSE);
            assert_eq!(ask(socketpair, [2, stream]), REFUSE);
            for call in 425..=427 {
                assert_eq!(ask(call, [0, 0]), REFUSE, "{name}: call {call}");
            }
            for call in [0, 1, 56, 424, 428, 435] {
                assert_eq!(ask(call, [1, 2]), ALLOW, "{name}: call {call}");
            }
            assert_eq!(verdict(&program, 0x4000_0003, 1, [0, 0]), KILL, "{name}: a 32-bit call");
        }
        let x86_64 = network_off_filter("x86_64").unwrap();
        assert_eq!(verdict(&x86_64, 0xc000_003e, 0x4000_0000 | 41, [1, 1]), KILL, "an x32 call");
        assert!(network_off_filter("riscv64").is_none());
    }

    #[test]
    fn fr_x9l_linux_registry_is_in_the_node_state_dir() {
        use std::os::unix::fs::PermissionsExt;
        let (_d, root) = scratch();
        let state = root.join("state");
        std::fs::create_dir(&state).unwrap();
        let registry = registry_in(&state);
        assert_eq!(registry, state.join("sandbox-placeholders"));
        assert_eq!(Host::probe(Some(&state)).registry, Some(registry.clone()));
        assert_eq!(Host::probe(None).registry, None, "no state directory, no registry: $HOME is never used");
        create_registry(&registry).unwrap();
        let denied = std::fs::metadata(denied_file(&registry)).unwrap();
        assert!(denied.is_file() && denied.len() == 0 && denied.permissions().mode() & 0o777 == 0);
        // A stand-in someone changed is made again.
        std::fs::set_permissions(denied_file(&registry), std::fs::Permissions::from_mode(0o644)).unwrap();
        create_registry(&registry).unwrap();
        assert_eq!(std::fs::metadata(denied_file(&registry)).unwrap().permissions().mode() & 0o777, 0);
        std::fs::set_permissions(denied_file(&registry), std::fs::Permissions::from_mode(0o600)).unwrap();

        // Denying a file needs the registry.
        let proj = root.join("proj");
        std::fs::create_dir(&proj).unwrap();
        std::fs::write(proj.join("k"), "k").unwrap();
        let sandbox = Sandbox { read_all: true, paths: vec![entry(&proj.join("k"), Access::Deny)], network: true, deny_read_globs: vec![] };
        let refused = bwrap_args(&sandbox, &proj, &Host::default(), false).unwrap_err();
        assert!(refused.reason.contains("state directory"), "{refused}");
    }

    #[test]
    fn fr_x9l_linux_registry_is_made_again_and_concurrently_without_eexist() {
        use std::os::unix::fs::PermissionsExt;
        let (_d, root) = scratch();
        let registry = registry_in(&root.join("state"));
        create_registry(&registry).unwrap();
        create_registry(&registry).unwrap();
        // Every run finds the stand-in changed and makes it again at the same time.
        let threads: Vec<_> = (0..16)
            .map(|_| {
                let registry = registry.clone();
                std::thread::spawn(move || {
                    for _ in 0..50 {
                        let _ = std::fs::set_permissions(denied_file(&registry), std::fs::Permissions::from_mode(0o600));
                        create_registry(&registry).unwrap();
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        create_registry(&registry).unwrap();
        let denied = std::fs::metadata(denied_file(&registry)).unwrap();
        assert!(denied.is_file() && denied.len() == 0 && denied.permissions().mode() & 0o777 == 0);
        let left: Vec<_> = std::fs::read_dir(&registry).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(left, [std::ffi::OsString::from("denied")], "no half-made stand-in is left behind");
    }

    #[test]
    fn fr_x9l_linux_root_node_runs_the_command_unprivileged() {
        // Only the arguments are built, nothing is written. A root node refuses a folder whose
        // ancestors its sandbox cannot search (a runner's home is 0750), so the folder is one
        // every user can search; so is its state folder (it need not exist, only be searchable).
        let proj = PathBuf::from("/usr");
        let root_host = Host { root: true, registry: Some(PathBuf::from("/usr/share/ember-unit-state/sandbox")), ..unit_host() };
        let sandbox = Sandbox { read_all: true, paths: vec![entry(&proj, Access::Write)], network: false, deny_read_globs: vec![] };
        let args = bwrap_args(&sandbox, &proj, &root_host, false).unwrap().unwrap().args;
        assert!(find_seq(&args, &["--unshare-user", "--uid", "65534", "--gid", "65534"]).is_some(), "{args:?}");
        assert!(find_seq(&args, &["--cap-drop", "ALL"]).is_some(), "{args:?}");
        let user = bwrap_args(&sandbox, &proj, &unit_host(), false).unwrap().unwrap().args;
        assert!(!user.iter().any(|a| a == "--uid"), "a user node keeps its own uid: {user:?}");
        assert!(find_seq(&user, &["--cap-drop", "ALL"]).is_some());

        let offline = Sandbox { read_all: true, paths: vec![entry(Path::new("/"), Access::Write)], network: false, deny_read_globs: vec![] };
        let full = bwrap_args(&offline, &proj, &root_host, false).unwrap().unwrap().args;
        assert!(find_seq(&full, &["--unshare-user", "--uid", "65534", "--gid", "65534"]).is_some(), "{full:?}");
        assert!(find_seq(&full, &["--cap-drop", "ALL"]).is_some());
    }

    /// #1557: only bubblewrap 0.12.0 and 0.13.0 read the folders above a path, so only with them is
    /// a folder that can be entered but not read refused, and the notice names the way out.
    #[test]
    fn fr_x9l_linux_root_node_asks_for_the_read_bit_only_where_bubblewrap_needs_it() {
        for (version, reads) in [
            ("bubblewrap 0.9.0\n", false),
            ("bubblewrap 0.11.2\n", false),
            ("bubblewrap 0.12.0\n", true),
            ("bubblewrap 0.13.0\n", true),
            ("bubblewrap 0.13.1\n", false),
            ("bubblewrap 0.14.0\n", false),
            ("", false),
        ] {
            assert_eq!(reads_parent_folders(version), reads, "{version:?}");
        }

        use std::os::unix::fs::PermissionsExt;
        let (_d, root) = scratch();
        let home = root.join("home");
        let proj = home.join("proj");
        std::fs::create_dir_all(&proj).unwrap();
        // Every class has the same bits, so it does not matter who runs the test.
        let missing = |mode: u32, read: bool| {
            std::fs::set_permissions(&home, PermissionsExt::from_mode(mode)).unwrap();
            let found = blocked_ancestor(&proj, read).filter(|(dir, _)| *dir == home).map(|(_, missing)| missing);
            std::fs::set_permissions(&home, PermissionsExt::from_mode(0o755)).unwrap();
            found
        };
        assert_eq!(missing(0o111, false), None);
        assert_eq!(missing(0o111, true), Some(Missing::Read));
        assert_eq!(missing(0o444, true), Some(Missing::Search));
        assert_eq!(missing(0o555, true), None);
    }

    #[test]
    fn fr_x9l_linux_root_check_reads_the_command_status() {
        let dropped = "Name:\tcat\nUid:\t65534\t65534\t65534\t65534\nCapPrm:\t0000000000000000\nCapEff:\t0000000000000000\nCapBnd:\t0000000000000000\nCapAmb:\t0000000000000000\n";
        assert_eq!(root_dropped(dropped), Ok(()));
        assert!(root_dropped(&dropped.replace("Uid:\t65534\t65534", "Uid:\t0\t0")).unwrap_err().contains("uid"));
        assert!(root_dropped(&dropped.replace("CapBnd:\t0000000000000000", "CapBnd:\t000001ffffffffff")).unwrap_err().contains("CapBnd"));
        assert!(root_dropped("Name:\tcat\n").is_err(), "missing fields fail closed");
    }
}
