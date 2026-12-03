//! What a Windows sandbox run needs (SPEC `FR-X9l`): the writable roots that get a capability
//! SID, the read-only paths inside them, the placeholders for read-only paths that do not exist
//! yet, or a refusal with the reason.
//!
//! The rules follow codex-rs `windows-sandbox-rs` at rust-v0.167.0 (Apache-2.0,
//! <https://github.com/openai/codex>): `allow.rs` (`compute_allow_paths_for_permissions`: writable
//! roots that exist, read-only subpaths inside them) and `lib.rs`
//! (`run_windows_sandbox_capture_with_filesystem_overrides`: restricted reads and deny-read need
//! the elevated backend). The placeholder and `.git` file rules are the Linux enforcer's
//! (codex-rs `linux-sandbox` and protocol `permissions.rs`).

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use crate::sandbox::{Access, Sandbox, Target, Unavailable};

/// Codex's protected metadata names (codex-rs protocol `PROTECTED_METADATA_PATH_NAMES`): a
/// missing one gets an empty folder as its placeholder.
pub const PROTECTED_METADATA_NAMES: &[&str] = &[".git", ".agents", ".codex", ".aws"];

/// The command an administrator runs once to provision the elevated backend.
pub const SETUP_COMMAND: &str = "ember-node sandbox setup";

/// What the supervisor creates to keep a missing read-only path from being created.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaceholderKind {
    File,
    Dir,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placeholder {
    pub path: PathBuf,
    pub kind: PlaceholderKind,
}

/// The outcome of planning a sandbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// Every root writable, every path readable and the network on: nothing to confine.
    Unconfined,
    Confined(Confined),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Confined {
    /// Existing writable entries, by their real paths: each gets its capability SID.
    pub write_roots: Vec<PathBuf>,
    /// Existing read-only entries inside a writable root, by their real paths.
    pub read_only: Vec<PathBuf>,
    /// Missing read-only entries inside a writable root (their first missing component), and
    /// placeholders of other running sandboxes this run also relies on.
    pub placeholders: Vec<Placeholder>,
}

fn refuse(reason: impl Into<String>) -> Unavailable {
    Unavailable { reason: reason.into() }
}

/// Plans `sandbox` on this computer. `tmpdir` is the node's temporary folder; `recorded` says
/// whether another running sandbox recorded a path as its placeholder.
pub fn plan(sandbox: &Sandbox, tmpdir: &Path, recorded: &dyn Fn(&Path) -> bool) -> Result<Plan, Unavailable> {
    elevated_needs(sandbox)?;

    // Resolve the entries; among entries on one path the most restrictive wins.
    let mut entries: BTreeMap<String, (PathBuf, Access)> = BTreeMap::new();
    let mut every_root = false;
    let rank = |a: Access| match a {
        Access::Write => 0,
        Access::Read => 1,
        Access::Deny => 2,
    };
    let mut add = |path: PathBuf, access: Access| {
        let slot = entries.entry(key(&path)).or_insert((path, access));
        if rank(access) > rank(slot.1) {
            slot.1 = access;
        }
    };
    for entry in &sandbox.paths {
        match &entry.target {
            Target::Path(p) if p.as_os_str() == "/" => match entry.access {
                Access::Write => every_root = true,
                // `read_all` already reads every root.
                Access::Read | Access::Deny => {}
            },
            Target::Path(p) => {
                if !p.is_absolute() {
                    return Err(refuse(format!("sandbox path {} is not absolute", p.display())));
                }
                add(normalize(p), entry.access);
            }
            Target::Tmpdir => add(normalize(tmpdir), entry.access),
            // No `/tmp` on Windows: nothing to grant.
            Target::SlashTmp => {}
            Target::Minimal => {
                if entry.access != Access::Read {
                    return Err(refuse("the platform defaults (minimal) can only be readable"));
                }
            }
        }
    }

    let drive_root_write = entries.values().find(|(p, a)| *a == Access::Write && p.parent().is_none()).map(|(p, _)| p.clone());
    if every_root {
        if entries.values().all(|(_, a)| *a == Access::Write) {
            return Ok(Plan::Unconfined);
        }
        return Err(refuse(
            "every root is writable but some paths must stay read-only; a drive root takes no capability ACE, so the Windows sandbox cannot confine this",
        ));
    }
    if let Some(root) = drive_root_write {
        return Err(refuse(format!(
            "the drive root {} is writable; a drive root takes no capability ACE, so the Windows sandbox cannot confine this",
            root.display()
        )));
    }

    add_gitdirs(&mut entries);

    let mut confined = Confined::default();
    for (path, access) in entries.values() {
        if *access == Access::Write {
            if let Ok(real) = std::fs::canonicalize(path) {
                confined.write_roots.push(simplify(&real));
            }
        }
    }
    confined.write_roots.sort_by_key(|p| key(p));
    confined.write_roots.dedup_by_key(|p| key(p));
    let in_write = |p: &Path| confined.write_roots.iter().any(|root| under(p, root));

    let mut read_only = Vec::new();
    let mut placeholders: Vec<Placeholder> = Vec::new();
    for (path, access) in entries.values() {
        if *access != Access::Read {
            continue;
        }
        match std::fs::canonicalize(path) {
            Ok(real) => {
                let real = simplify(&real);
                if !in_write(&real) {
                    continue;
                }
                if key(&real) != key(path) {
                    return Err(crosses_link(path, &real));
                }
                if recorded(&real) {
                    placeholders.push(Placeholder { kind: kind_of_existing(&real), path: real.clone() });
                }
                read_only.push(real);
            }
            Err(_) => {
                let Some(missing) = first_missing_component(path) else { continue };
                let Some(parent) = missing.parent() else { continue };
                let real_parent = std::fs::canonicalize(parent).map(|p| simplify(&p)).unwrap_or_else(|_| parent.to_path_buf());
                if !in_write(&real_parent) {
                    continue;
                }
                if key(&real_parent) != key(parent) {
                    return Err(crosses_link(path, &real_parent));
                }
                let name = missing.file_name().and_then(|n| n.to_str()).unwrap_or_default();
                let kind = if PROTECTED_METADATA_NAMES.iter().any(|m| m.eq_ignore_ascii_case(name)) {
                    PlaceholderKind::Dir
                } else {
                    PlaceholderKind::File
                };
                placeholders.push(Placeholder { path: missing, kind });
            }
        }
    }
    read_only.sort_by_key(|p| key(p));
    read_only.dedup_by_key(|p| key(p));
    placeholders.sort_by_key(|p| key(&p.path));
    placeholders.dedup_by_key(|p| key(&p.path));
    confined.read_only = read_only;
    confined.placeholders = placeholders;
    Ok(Plan::Confined(confined))
}

/// Refuses what only the elevated backend enforces, naming each need and the setup command
/// (leader decision 2026-12-03).
fn elevated_needs(sandbox: &Sandbox) -> Result<(), Unavailable> {
    let mut needs = Vec::new();
    if !sandbox.network {
        needs.push("turns the network off".to_string());
    }
    if !sandbox.read_all {
        needs.push("limits reads to its entries".to_string());
    }
    let denied: Vec<String> = sandbox
        .paths
        .iter()
        .filter(|p| p.access == Access::Deny)
        .map(|p| match &p.target {
            Target::Path(path) => path.display().to_string(),
            Target::Tmpdir => "the temporary folder".to_string(),
            Target::SlashTmp => "/tmp".to_string(),
            Target::Minimal => "the platform defaults".to_string(),
        })
        .collect();
    if !denied.is_empty() {
        needs.push(format!("denies reads of {}", denied.join(", ")));
    }
    if !sandbox.deny_read_globs.is_empty() {
        needs.push(format!("denies reads matching {}", sandbox.deny_read_globs.join(", ")));
    }
    if needs.is_empty() {
        return Ok(());
    }
    Err(refuse(elevated_reason(&needs)))
}

/// The reason of a request that needs the elevated backend.
pub fn elevated_reason(needs: &[String]) -> String {
    format!(
        "the request {}, which needs the elevated Windows sandbox; it is not set up on this node. An administrator runs \"{SETUP_COMMAND}\" once",
        needs.join(" and ")
    )
}

fn crosses_link(path: &Path, real: &Path) -> Unavailable {
    refuse(format!(
        "cannot keep {} read-only because it crosses a symlink or junction (it is {}), which the command could replace",
        path.display(),
        real.display()
    ))
}

/// Adds a read entry for the git folder a `.git` file in a writable entry points to (a
/// worktree or submodule), as codex-rs protocol `permissions.rs` (`resolve_gitdir_from_file`)
/// does, unless the sandbox names that folder itself.
fn add_gitdirs(entries: &mut BTreeMap<String, (PathBuf, Access)>) {
    let roots: Vec<PathBuf> = entries.values().filter(|(_, a)| *a == Access::Write).map(|(p, _)| p.clone()).collect();
    for root in roots {
        let dot_git = root.join(".git");
        if !dot_git.is_file() {
            continue;
        }
        if let Some(gitdir) = gitdir_from_file(&dot_git) {
            entries.entry(key(&gitdir)).or_insert((gitdir, Access::Read));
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

fn kind_of_existing(path: &Path) -> PlaceholderKind {
    if path.is_dir() {
        PlaceholderKind::Dir
    } else {
        PlaceholderKind::File
    }
}

/// The first component of `path` that does not exist.
fn first_missing_component(path: &Path) -> Option<PathBuf> {
    let mut current = PathBuf::new();
    for c in path.components() {
        current.push(c.as_os_str());
        if std::fs::symlink_metadata(&current).is_err() {
            return Some(current);
        }
    }
    None
}

/// `path` with `.` and `..` removed and `/` read as `\`, without touching the disk.
pub fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// A real path without the `\\?\` prefix `canonicalize` adds (`\\?\C:\x` is `C:\x`,
/// `\\?\UNC\host\share` is `\\host\share`).
pub fn simplify(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    match text.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => path.to_path_buf(),
    }
}

/// A path's comparison key: Windows paths compare without case and with `\`.
pub fn key(path: &Path) -> String {
    let text = path.to_string_lossy().replace('/', "\\").to_lowercase();
    match text.strip_suffix('\\') {
        Some(trimmed) if !trimmed.ends_with(':') => trimmed.to_string(),
        _ => text,
    }
}

/// `path` is `root` or below it.
pub fn under(path: &Path, root: &Path) -> bool {
    let (p, r) = (key(path), key(root));
    p == r || p.starts_with(&format!("{}\\", r.trim_end_matches('\\')))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sandbox::SandboxPath;

    /// A fresh folder in the repository's `.scratch/`, by its real path.
    fn scratch() -> (tempfile::TempDir, PathBuf) {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch/platform-sandbox-windows");
        std::fs::create_dir_all(&base).unwrap();
        let dir = tempfile::tempdir_in(&base).unwrap();
        let real = simplify(&std::fs::canonicalize(dir.path()).unwrap());
        (dir, real)
    }

    fn entry(path: &Path, access: Access) -> SandboxPath {
        SandboxPath { target: Target::Path(path.to_path_buf()), access }
    }

    fn open(paths: Vec<SandboxPath>) -> Sandbox {
        Sandbox { read_all: true, paths, network: true, deny_read_globs: vec![] }
    }

    fn confined(plan: Plan) -> Confined {
        match plan {
            Plan::Confined(c) => c,
            Plan::Unconfined => panic!("expected a confined plan"),
        }
    }

    const NONE: &dyn Fn(&Path) -> bool = &|_| false;

    #[test]
    fn fr_x9l_windows_network_off_and_deny_read_before_setup_are_refused_with_the_reason() {
        let (_d, root) = scratch();
        let mut sandbox = open(vec![entry(&root, Access::Write)]);
        sandbox.network = false;
        let err = plan(&sandbox, &root, NONE).unwrap_err();
        assert!(err.reason.contains("turns the network off"), "{err}");
        assert!(err.reason.contains("ember-node sandbox setup"), "{err}");

        let sandbox = open(vec![entry(&root, Access::Write), entry(&root.join("secret"), Access::Deny)]);
        let err = plan(&sandbox, &root, NONE).unwrap_err();
        assert!(err.reason.contains("denies reads of"), "{err}");
        assert!(err.reason.contains("ember-node sandbox setup"), "{err}");

        let mut sandbox = open(vec![]);
        sandbox.deny_read_globs = vec!["**/.env".into()];
        assert!(plan(&sandbox, &root, NONE).unwrap_err().reason.contains("denies reads matching **/.env"));

        let mut sandbox = open(vec![]);
        sandbox.read_all = false;
        assert!(plan(&sandbox, &root, NONE).unwrap_err().reason.contains("limits reads"));
    }

    #[test]
    fn fr_x9l_windows_writable_roots_and_read_only_entries_inside_them() {
        let (_d, root) = scratch();
        std::fs::create_dir_all(root.join("proj/.git")).unwrap();
        std::fs::create_dir_all(root.join("docs")).unwrap();
        let sandbox = open(vec![
            entry(&root.join("proj"), Access::Write),
            entry(&root.join("proj/.git"), Access::Read),
            entry(&root.join("docs"), Access::Read),
            entry(&root.join("missing-root"), Access::Write),
        ]);
        let c = confined(plan(&sandbox, &root, NONE).unwrap());
        assert_eq!(c.write_roots, vec![root.join("proj")]);
        // `docs` is outside every writable root: read_all already reads it.
        assert_eq!(c.read_only, vec![root.join("proj").join(".git")]);
        assert!(c.placeholders.is_empty());
    }

    #[test]
    fn fr_x9l_windows_missing_read_only_paths_get_placeholders_instead_of_a_refusal() {
        let (_d, root) = scratch();
        std::fs::create_dir_all(root.join("proj")).unwrap();
        let sandbox = open(vec![
            entry(&root.join("proj"), Access::Write),
            entry(&root.join("proj/.codex"), Access::Read),
            entry(&root.join("proj/notes/keep.txt"), Access::Read),
        ]);
        let c = confined(plan(&sandbox, &root, NONE).unwrap());
        assert_eq!(
            c.placeholders,
            vec![
                Placeholder { path: root.join("proj").join(".codex"), kind: PlaceholderKind::Dir },
                Placeholder { path: root.join("proj").join("notes"), kind: PlaceholderKind::File },
            ]
        );
        // An existing path another run recorded as its placeholder is recorded by this run too.
        std::fs::create_dir_all(root.join("proj/.codex")).unwrap();
        let held = root.join("proj").join(".codex");
        let recorded = |p: &Path| key(p) == key(&held);
        let c = confined(plan(&sandbox, &root, &recorded).unwrap());
        assert!(c.placeholders.contains(&Placeholder { path: held.clone(), kind: PlaceholderKind::Dir }));
        assert!(c.read_only.contains(&held));
    }

    #[test]
    fn fr_x9l_windows_git_file_points_to_a_read_only_gitdir() {
        let (_d, root) = scratch();
        std::fs::create_dir_all(root.join("main/.git/worktrees/wt")).unwrap();
        std::fs::create_dir_all(root.join("wt")).unwrap();
        std::fs::write(root.join("wt/.git"), "gitdir: ../main/.git/worktrees/wt\n").unwrap();
        let sandbox = open(vec![entry(&root.join("wt"), Access::Write), entry(&root.join("main"), Access::Write)]);
        let c = confined(plan(&sandbox, &root, NONE).unwrap());
        assert!(c.read_only.contains(&root.join("main").join(".git").join("worktrees").join("wt")), "{:?}", c.read_only);
    }

    #[test]
    fn fr_x9l_windows_drive_roots_run_unconfined_only_with_full_access() {
        let (_d, root) = scratch();
        let every = |extra: Vec<SandboxPath>| {
            let mut paths = vec![SandboxPath { target: Target::Path("/".into()), access: Access::Write }];
            paths.extend(extra);
            open(paths)
        };
        assert_eq!(plan(&every(vec![]), &root, NONE).unwrap(), Plan::Unconfined);
        let err = plan(&every(vec![entry(&root.join("x"), Access::Read)]), &root, NONE).unwrap_err();
        assert!(err.reason.contains("drive root"), "{err}");
        let drive = PathBuf::from(&root.to_string_lossy()[..3]);
        let err = plan(&open(vec![entry(&drive, Access::Write)]), &root, NONE).unwrap_err();
        assert!(err.reason.contains("drive root"), "{err}");
    }

    #[test]
    fn fr_x9l_windows_special_paths_resolve_on_the_node() {
        let (_d, root) = scratch();
        let sandbox = open(vec![
            SandboxPath { target: Target::Tmpdir, access: Access::Write },
            SandboxPath { target: Target::SlashTmp, access: Access::Write },
            SandboxPath { target: Target::Minimal, access: Access::Read },
        ]);
        let c = confined(plan(&sandbox, &root, NONE).unwrap());
        assert_eq!(c.write_roots, vec![root.clone()]);
        let minimal = open(vec![SandboxPath { target: Target::Minimal, access: Access::Write }]);
        assert!(plan(&minimal, &root, NONE).is_err());
        let relative = open(vec![entry(Path::new("rel"), Access::Write)]);
        assert!(plan(&relative, &root, NONE).unwrap_err().reason.contains("not absolute"));
    }

    #[test]
    fn fr_x9l_windows_paths_compare_without_case() {
        assert!(under(Path::new(r"C:\Work\Proj\src"), Path::new(r"c:\work\proj")));
        assert!(!under(Path::new(r"C:\Work\Project"), Path::new(r"C:\Work\Proj")));
        assert_eq!(simplify(Path::new(r"\\?\C:\x")), PathBuf::from(r"C:\x"));
        assert_eq!(simplify(Path::new(r"\\?\UNC\h\s\x")), PathBuf::from(r"\\h\s\x"));
        assert_eq!(normalize(Path::new(r"C:\a\.\b\..\c")), PathBuf::from(r"C:\a\c"));
    }
}
