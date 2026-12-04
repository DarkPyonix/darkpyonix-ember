//! What a Windows sandbox run needs (SPEC `FR-X9l`): the writable roots that get a capability
//! SID, the read-only paths inside them, the placeholders for read-only paths that do not exist
//! yet, or a refusal with the reason.
//!
//! The rules follow codex-rs `windows-sandbox-rs` at rust-v0.167.0 (Apache-2.0,
//! <https://github.com/openai/codex>): `allow.rs` (`compute_allow_paths_for_permissions`: writable
//! roots that exist, read-only subpaths inside them) and `lib.rs`
//! (`run_windows_sandbox_capture_with_filesystem_overrides`: restricted reads and deny-read need
//! the elevated backend, which runs them as a sandbox account; `deny_read_acl.rs` creates a
//! missing denied path so the command cannot make it). The placeholder and `.git` file rules
//! are the Linux enforcer's (codex-rs `linux-sandbox` and protocol `permissions.rs`).

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use super::setup::Account;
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
    /// A missing denied path (elevated runs): the sandbox accounts may not read it either.
    pub deny_read: bool,
}

impl Placeholder {
    pub fn read_only(path: PathBuf, kind: PlaceholderKind) -> Placeholder {
        Placeholder {
            path,
            kind,
            deny_read: false,
        }
    }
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
    /// What the elevated backend needs, when the run needs it.
    pub elevated: Option<Elevated>,
}

/// A run of the elevated backend: the sandbox account it runs as and its reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Elevated {
    pub account: Account,
    /// Existing readable entries, by their real paths, outside every denied path.
    pub read: Vec<PathBuf>,
    /// Existing denied entries, by their paths and real paths.
    pub deny: Vec<PathBuf>,
    /// The sandbox's deny-read globs, expanded when the run starts.
    pub deny_globs: Vec<String>,
}

fn refuse(reason: impl Into<String>) -> Unavailable {
    Unavailable {
        reason: reason.into(),
    }
}

/// Plans `sandbox` on this computer. `tmpdir` is the node's temporary folder; `recorded` says
/// whether another running sandbox recorded a path as its placeholder; `setup` says whether the
/// elevated backend is set up, or why it is not (see [`super::setup::not_set_up`]), and is asked
/// only when the run needs it.
pub fn plan(
    sandbox: &Sandbox,
    tmpdir: &Path,
    recorded: &dyn Fn(&Path) -> bool,
    setup: &dyn Fn() -> Result<(), String>,
) -> Result<Plan, Unavailable> {
    let reads_all = sandbox.read_all
        || sandbox.paths.iter().any(|p| {
            p.access == Access::Read
                && matches!(&p.target, Target::Path(path) if path.as_os_str() == "/")
        });
    let needs = elevated_needs(sandbox, reads_all)?;
    let elevated = !needs.is_empty();
    if elevated {
        if let Err(missing) = setup() {
            return Err(refuse(format!(
                "the request {}, which needs the elevated Windows sandbox; {missing}",
                needs.join(" and ")
            )));
        }
    }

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
                // Reads of every root: the run reads everything.
                Access::Read => {}
                Access::Deny => {
                    return Err(refuse(
                        "the sandbox denies reads of every root, so no command can start in it",
                    ))
                }
            },
            Target::Path(p) => {
                if !p.is_absolute() {
                    return Err(refuse(format!(
                        "sandbox path {} is not absolute",
                        p.display()
                    )));
                }
                add(normalize(p), entry.access);
            }
            Target::Tmpdir => add(normalize(tmpdir), entry.access),
            // No `/tmp` on Windows: nothing to grant.
            Target::SlashTmp => {}
            Target::Minimal => {
                if entry.access != Access::Read {
                    return Err(refuse(
                        "the platform defaults (minimal) can only be readable",
                    ));
                }
            }
        }
    }

    let drive_root_write = entries
        .values()
        .find(|(p, a)| *a == Access::Write && p.parent().is_none())
        .map(|(p, _)| p.clone());
    if every_root {
        if !elevated && entries.values().all(|(_, a)| *a == Access::Write) {
            return Ok(Plan::Unconfined);
        }
        return Err(refuse(
            "every root is writable while the sandbox still restricts the command; a drive root takes no capability ACE, so the Windows sandbox cannot confine this",
        ));
    }
    if let Some(root) = drive_root_write {
        return Err(refuse(format!(
            "the drive root {} is writable; a drive root takes no capability ACE, so the Windows sandbox cannot confine this",
            root.display()
        )));
    }

    add_gitdirs(&mut entries);

    // A denied path wins over the writable or readable entries inside it.
    let denied: Vec<PathBuf> = entries
        .values()
        .filter(|(_, a)| *a == Access::Deny)
        .map(|(p, _)| p.clone())
        .collect();
    let denied_real: Vec<PathBuf> = denied
        .iter()
        .map(|p| {
            std::fs::canonicalize(p)
                .map(|r| simplify(&r))
                .unwrap_or_else(|_| p.clone())
        })
        .collect();
    let is_denied = |p: &Path| denied.iter().chain(&denied_real).any(|d| under(p, d));

    let mut confined = Confined::default();
    for (path, access) in entries.values() {
        if *access == Access::Write {
            if let Ok(real) = std::fs::canonicalize(path) {
                let real = simplify(&real);
                if !is_denied(&real) {
                    confined.write_roots.push(real);
                }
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
                    placeholders.push(Placeholder::read_only(
                        real.clone(),
                        kind_of_existing(&real),
                    ));
                }
                read_only.push(real);
            }
            Err(_) => {
                let Some(missing) = first_missing_component(path) else {
                    continue;
                };
                let Some(parent) = missing.parent() else {
                    continue;
                };
                let real_parent = std::fs::canonicalize(parent)
                    .map(|p| simplify(&p))
                    .unwrap_or_else(|_| parent.to_path_buf());
                if !in_write(&real_parent) {
                    continue;
                }
                if key(&real_parent) != key(parent) {
                    return Err(crosses_link(path, &real_parent));
                }
                let name = missing
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or_default();
                let kind = if PROTECTED_METADATA_NAMES
                    .iter()
                    .any(|m| m.eq_ignore_ascii_case(name))
                {
                    PlaceholderKind::Dir
                } else {
                    PlaceholderKind::File
                };
                placeholders.push(Placeholder::read_only(missing, kind));
            }
        }
    }
    if elevated {
        let mut read = Vec::new();
        for (path, access) in entries.values() {
            if *access != Access::Read {
                continue;
            }
            if let Ok(real) = std::fs::canonicalize(path) {
                let real = simplify(&real);
                if !is_denied(&real) {
                    read.push(real);
                }
            }
        }
        let mut deny = Vec::new();
        for path in &denied {
            if path.parent().is_none() {
                return Err(refuse(format!(
                    "the sandbox denies reads of the drive root {}, so no command can start in it",
                    path.display()
                )));
            }
            match std::fs::canonicalize(path) {
                Ok(real) => {
                    let real = simplify(&real);
                    if in_write(&real) && recorded(&real) {
                        placeholders.push(Placeholder {
                            path: real.clone(),
                            kind: kind_of_existing(&real),
                            deny_read: true,
                        });
                    }
                    deny.push(path.clone());
                    deny.push(real);
                }
                Err(_) => {
                    // A missing denied path inside a writable root gets an empty folder the
                    // command can neither read nor change (codex-rs `apply_deny_read_acls`
                    // creates it); elsewhere the command cannot create it.
                    let Some(missing) = first_missing_component(path) else {
                        continue;
                    };
                    let Some(parent) = missing.parent() else {
                        continue;
                    };
                    let real_parent = std::fs::canonicalize(parent)
                        .map(|p| simplify(&p))
                        .unwrap_or_else(|_| parent.to_path_buf());
                    if in_write(&real_parent) {
                        if key(&real_parent) != key(parent) {
                            return Err(crosses_link(path, &real_parent));
                        }
                        placeholders.push(Placeholder {
                            path: missing,
                            kind: PlaceholderKind::Dir,
                            deny_read: true,
                        });
                    }
                }
            }
        }
        read.sort_by_key(|p| key(p));
        read.dedup_by_key(|p| key(p));
        deny.sort_by_key(|p| key(p));
        deny.dedup_by_key(|p| key(p));
        confined.elevated = Some(Elevated {
            account: Account::for_run(sandbox.network, reads_all),
            read,
            deny,
            deny_globs: sandbox.deny_read_globs.clone(),
        });
    }
    read_only.sort_by_key(|p| key(p));
    read_only.dedup_by_key(|p| key(p));
    placeholders.sort_by_key(|p| key(&p.path));
    placeholders.dedup_by_key(|p| key(&p.path));
    confined.read_only = read_only;
    confined.placeholders = placeholders;
    Ok(Plan::Confined(confined))
}

/// What only the elevated backend enforces, each as the request's need (leader decision
/// 2026-12-03: refused with these and the setup command until the setup is done).
fn elevated_needs(sandbox: &Sandbox, reads_all: bool) -> Result<Vec<String>, Unavailable> {
    let mut needs = Vec::new();
    if !sandbox.network {
        needs.push("turns the network off".to_string());
    }
    if !reads_all {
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
        needs.push(format!(
            "denies reads matching {}",
            sandbox.deny_read_globs.join(", ")
        ));
    }
    Ok(needs)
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
    let roots: Vec<PathBuf> = entries
        .values()
        .filter(|(_, a)| *a == Access::Write)
        .map(|(p, _)| p.clone())
        .collect();
    for root in roots {
        let dot_git = root.join(".git");
        if !dot_git.is_file() {
            continue;
        }
        if let Some(gitdir) = gitdir_from_file(&dot_git) {
            entries
                .entry(key(&gitdir))
                .or_insert((gitdir, Access::Read));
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
        let base =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch/platform-sandbox-windows");
        std::fs::create_dir_all(&base).unwrap();
        let dir = tempfile::tempdir_in(&base).unwrap();
        let real = simplify(&std::fs::canonicalize(dir.path()).unwrap());
        (dir, real)
    }

    fn entry(path: &Path, access: Access) -> SandboxPath {
        SandboxPath {
            target: Target::Path(path.to_path_buf()),
            access,
        }
    }

    fn open(paths: Vec<SandboxPath>) -> Sandbox {
        Sandbox {
            read_all: true,
            paths,
            network: true,
            deny_read_globs: vec![],
        }
    }

    fn confined(plan: Plan) -> Confined {
        match plan {
            Plan::Confined(c) => c,
            Plan::Unconfined => panic!("expected a confined plan"),
        }
    }

    const NONE: &dyn Fn(&Path) -> bool = &|_| false;
    const SET_UP: &dyn Fn() -> Result<(), String> = &|| Ok(());
    const NOT_SET_UP: &dyn Fn() -> Result<(), String> = &|| {
        Err(crate::sandbox::windows::setup::not_set_up(
            Some(Path::new(r"C:\state")),
            "C:\\state\\sandbox\\setup.json does not exist",
        ))
    };

    #[test]
    fn fr_x9l_windows_network_off_and_deny_read_before_setup_are_refused_with_the_reason() {
        let (_d, root) = scratch();
        let mut sandbox = open(vec![entry(&root, Access::Write)]);
        sandbox.network = false;
        let err = plan(&sandbox, &root, NONE, NOT_SET_UP).unwrap_err();
        assert!(err.reason.contains("turns the network off"), "{err}");
        assert!(err.reason.contains("ember-node sandbox setup"), "{err}");

        let sandbox = open(vec![
            entry(&root, Access::Write),
            entry(&root.join("secret"), Access::Deny),
        ]);
        let err = plan(&sandbox, &root, NONE, NOT_SET_UP).unwrap_err();
        assert!(err.reason.contains("denies reads of"), "{err}");
        assert!(err.reason.contains("ember-node sandbox setup"), "{err}");

        let mut sandbox = open(vec![]);
        sandbox.deny_read_globs = vec!["**/.env".into()];
        assert!(plan(&sandbox, &root, NONE, NOT_SET_UP)
            .unwrap_err()
            .reason
            .contains("denies reads matching **/.env"));

        let mut sandbox = open(vec![]);
        sandbox.read_all = false;
        let err = plan(&sandbox, &root, NONE, NOT_SET_UP).unwrap_err();
        assert!(err.reason.contains("limits reads"), "{err}");
        assert!(err.reason.contains(r#"setup.json does not exist). An administrator runs "ember-node sandbox setup --state-dir C:\state" once"#), "{err}");
        // Reads of every root are full reads.
        sandbox.paths = vec![SandboxPath {
            target: Target::Path("/".into()),
            access: Access::Read,
        }];
        assert!(plan(&sandbox, &root, NONE, NOT_SET_UP).is_ok());
    }

    fn elevated(plan: Plan) -> (Confined, Elevated) {
        let c = confined(plan);
        let e = c.elevated.clone().expect("an elevated plan");
        (c, e)
    }

    #[test]
    fn fr_x9l_windows_after_setup_network_off_runs_as_the_offline_account() {
        let (_d, root) = scratch();
        let mut sandbox = open(vec![entry(&root, Access::Write)]);
        sandbox.network = false;
        let (c, e) = elevated(plan(&sandbox, &root, NONE, SET_UP).unwrap());
        assert_eq!(c.write_roots, vec![root.clone()]);
        assert_eq!(e.account, Account::Offline);
        assert!(e.read.is_empty() && e.deny.is_empty());

        sandbox.network = true;
        sandbox.read_all = false;
        let (_, e) = elevated(plan(&sandbox, &root, NONE, SET_UP).unwrap());
        assert_eq!(e.account, Account::LimitedOnline);
        // Without a need the run stays on the restricted token alone.
        sandbox.read_all = true;
        assert_eq!(
            confined(plan(&sandbox, &root, NONE, SET_UP).unwrap()).elevated,
            None
        );
    }

    #[test]
    fn fr_x9l_windows_after_setup_denied_paths_win_and_missing_ones_get_placeholders() {
        let (_d, root) = scratch();
        std::fs::create_dir_all(root.join("proj/secrets")).unwrap();
        std::fs::create_dir_all(root.join("proj/secrets/inner")).unwrap();
        std::fs::create_dir_all(root.join("data")).unwrap();
        let mut sandbox = open(vec![
            entry(&root.join("proj"), Access::Write),
            entry(&root.join("proj/secrets"), Access::Deny),
            entry(&root.join("proj/secrets/inner"), Access::Write),
            entry(&root.join("proj/later.env"), Access::Deny),
            entry(&root.join("elsewhere/missing"), Access::Deny),
            entry(&root.join("data"), Access::Read),
        ]);
        sandbox.read_all = false;
        sandbox.deny_read_globs = vec!["**/*.pem".into()];
        let (c, e) = elevated(plan(&sandbox, &root, NONE, SET_UP).unwrap());
        assert_eq!(e.account, Account::LimitedOnline);
        // The writable entry inside the denied folder is neither writable nor readable.
        assert_eq!(c.write_roots, vec![root.join("proj")]);
        assert_eq!(e.read, vec![root.join("data")]);
        assert_eq!(e.deny, vec![root.join("proj").join("secrets")]);
        assert_eq!(e.deny_globs, ["**/*.pem"]);
        assert!(
            c.placeholders.contains(&Placeholder {
                path: root.join("proj").join("later.env"),
                kind: PlaceholderKind::Dir,
                deny_read: true
            }),
            "{:?}",
            c.placeholders
        );
        assert!(!c
            .placeholders
            .iter()
            .any(|p| p.path.starts_with(root.join("elsewhere"))));

        let every = open(vec![
            entry(&root, Access::Write),
            SandboxPath {
                target: Target::Path("/".into()),
                access: Access::Deny,
            },
        ]);
        assert!(plan(&every, &root, NONE, SET_UP)
            .unwrap_err()
            .reason
            .contains("every root"));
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
        let c = confined(plan(&sandbox, &root, NONE, NOT_SET_UP).unwrap());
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
        let c = confined(plan(&sandbox, &root, NONE, NOT_SET_UP).unwrap());
        assert_eq!(
            c.placeholders,
            vec![
                Placeholder::read_only(root.join("proj").join(".codex"), PlaceholderKind::Dir),
                Placeholder::read_only(root.join("proj").join("notes"), PlaceholderKind::File),
            ]
        );
        // An existing path another run recorded as its placeholder is recorded by this run too.
        std::fs::create_dir_all(root.join("proj/.codex")).unwrap();
        let held = root.join("proj").join(".codex");
        let recorded = |p: &Path| key(p) == key(&held);
        let c = confined(plan(&sandbox, &root, &recorded, NOT_SET_UP).unwrap());
        assert!(c
            .placeholders
            .contains(&Placeholder::read_only(held.clone(), PlaceholderKind::Dir)));
        assert!(c.read_only.contains(&held));
    }

    #[test]
    fn fr_x9l_windows_git_file_points_to_a_read_only_gitdir() {
        let (_d, root) = scratch();
        std::fs::create_dir_all(root.join("main/.git/worktrees/wt")).unwrap();
        std::fs::create_dir_all(root.join("wt")).unwrap();
        std::fs::write(root.join("wt/.git"), "gitdir: ../main/.git/worktrees/wt\n").unwrap();
        let sandbox = open(vec![
            entry(&root.join("wt"), Access::Write),
            entry(&root.join("main"), Access::Write),
        ]);
        let c = confined(plan(&sandbox, &root, NONE, NOT_SET_UP).unwrap());
        assert!(
            c.read_only
                .contains(&root.join("main").join(".git").join("worktrees").join("wt")),
            "{:?}",
            c.read_only
        );
    }

    #[test]
    fn fr_x9l_windows_drive_roots_run_unconfined_only_with_full_access() {
        let (_d, root) = scratch();
        let every = |extra: Vec<SandboxPath>| {
            let mut paths = vec![SandboxPath {
                target: Target::Path("/".into()),
                access: Access::Write,
            }];
            paths.extend(extra);
            open(paths)
        };
        assert_eq!(
            plan(&every(vec![]), &root, NONE, NOT_SET_UP).unwrap(),
            Plan::Unconfined
        );
        let err = plan(
            &every(vec![entry(&root.join("x"), Access::Read)]),
            &root,
            NONE,
            NOT_SET_UP,
        )
        .unwrap_err();
        assert!(err.reason.contains("drive root"), "{err}");
        let drive = PathBuf::from(&root.to_string_lossy()[..3]);
        let err = plan(
            &open(vec![entry(&drive, Access::Write)]),
            &root,
            NONE,
            NOT_SET_UP,
        )
        .unwrap_err();
        assert!(err.reason.contains("drive root"), "{err}");
    }

    #[test]
    fn fr_x9l_windows_special_paths_resolve_on_the_node() {
        let (_d, root) = scratch();
        let sandbox = open(vec![
            SandboxPath {
                target: Target::Tmpdir,
                access: Access::Write,
            },
            SandboxPath {
                target: Target::SlashTmp,
                access: Access::Write,
            },
            SandboxPath {
                target: Target::Minimal,
                access: Access::Read,
            },
        ]);
        let c = confined(plan(&sandbox, &root, NONE, NOT_SET_UP).unwrap());
        assert_eq!(c.write_roots, vec![root.clone()]);
        let minimal = open(vec![SandboxPath {
            target: Target::Minimal,
            access: Access::Write,
        }]);
        assert!(plan(&minimal, &root, NONE, NOT_SET_UP).is_err());
        let relative = open(vec![entry(Path::new("rel"), Access::Write)]);
        assert!(plan(&relative, &root, NONE, NOT_SET_UP)
            .unwrap_err()
            .reason
            .contains("not absolute"));
    }

    #[test]
    fn fr_x9l_windows_paths_compare_without_case() {
        assert!(under(
            Path::new(r"C:\Work\Proj\src"),
            Path::new(r"c:\work\proj")
        ));
        assert!(!under(
            Path::new(r"C:\Work\Project"),
            Path::new(r"C:\Work\Proj")
        ));
        assert_eq!(simplify(Path::new(r"\\?\C:\x")), PathBuf::from(r"C:\x"));
        assert_eq!(
            simplify(Path::new(r"\\?\UNC\h\s\x")),
            PathBuf::from(r"\\h\s\x")
        );
        assert_eq!(
            normalize(Path::new(r"C:\a\.\b\..\c")),
            PathBuf::from(r"C:\a\c")
        );
    }
}
