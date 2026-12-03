//! The elevated Windows sandbox at run time (SPEC `FR-X9l`): the sandbox accounts' read and
//! deny-read ACEs, the deny-glob expansion, and the supervisor starting itself as a sandbox
//! account. Adapted from codex-rs `windows-sandbox-rs` at rust-v0.167.0 (Apache-2.0,
//! <https://github.com/openai/codex>): `setup.rs` (`USERPROFILE_ROOT_EXCLUSIONS`,
//! `profile_read_roots`, `gather_full_read_roots_for_permissions`), `deny_read_acl.rs`
//! (`plan_deny_read_acl_paths`, `apply_deny_read_acls`), `elevated_impl.rs` and its runner client
//! (the command starts as the sandbox account through `CreateProcessWithLogonW`), and the Linux
//! enforcer's glob expansion (codex-rs `glob_files`).

use std::collections::BTreeSet;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};

use windows_sys::Win32::Foundation::{SetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};
use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
use windows_sys::Win32::System::Threading::{
    CreateProcessWithLogonW, GetExitCodeProcess, ResumeThread, TerminateProcess, WaitForSingleObject, CREATE_NO_WINDOW, CREATE_SUSPENDED,
    CREATE_UNICODE_ENVIRONMENT, INFINITE, LOGON_WITH_PROFILE, PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOW,
};

use super::plan::{key, normalize, simplify, under};
use super::setup::Account;
use super::{acl, quote_arg, wide};
use crate::sandbox::Unavailable;

/// codex-rs `USERPROFILE_ROOT_EXCLUSIONS`: profile folders a full-read run is never granted.
pub const PROFILE_EXCLUSIONS: &[&str] = &[".ssh", ".tsh", ".brev", ".gnupg", ".aws", ".azure", ".kube", ".docker", ".config", ".npm", ".pki", ".terraform.d"];

/// codex-rs's limit on the paths deny globs may match.
pub const MAX_GLOB_MATCHES: usize = 8192;
const MAX_BRACE_EXPANSIONS: usize = 256;

fn refuse(reason: impl Into<String>) -> Unavailable {
    Unavailable { reason: reason.into() }
}

/// The entries of the node's profile folder a full-read run may read: each one but the
/// [`PROFILE_EXCLUSIONS`], without case (codex-rs `profile_read_roots`).
pub fn profile_read_roots(profile: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(profile) else { return Vec::new() };
    let mut out: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            !PROFILE_EXCLUSIONS.iter().any(|x| x.eq_ignore_ascii_case(&name))
        })
        .map(|e| e.path())
        .collect();
    out.sort_by_key(|p| key(p));
    out
}

/// What a full-read account is granted for one run: the profile entries, the command's folder,
/// the readable entries and the supervisor program; `deny` entries and what lies below them are
/// left out (a denied path wins).
pub fn full_read_paths(profile: Option<&Path>, cwd: &Path, read: &[PathBuf], program: &Path, deny: &[PathBuf]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = profile.map(profile_read_roots).unwrap_or_default();
    out.push(cwd.to_path_buf());
    out.extend(read.iter().cloned());
    out.push(program.to_path_buf());
    without_denied(out, deny)
}

/// `paths` without those equal to or below a `deny` path, by key, sorted and deduplicated.
pub fn without_denied(paths: Vec<PathBuf>, deny: &[PathBuf]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = paths.into_iter().filter(|p| !deny.iter().any(|d| under(p, d))).collect();
    out.sort_by_key(|p| key(p));
    out.dedup_by_key(|p| key(p));
    out
}

/// Each denied path and, when it exists, its real path (codex-rs `plan_deny_read_acl_paths`).
pub fn with_real_paths(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for p in paths {
        out.push(p.clone());
        if let Ok(real) = std::fs::canonicalize(p) {
            out.push(simplify(&real));
        }
    }
    out.sort_by_key(|p| key(p));
    out.dedup_by_key(|p| key(p));
    out
}

// ---------------------------------------------------------------------------------------------
// Deny globs

/// The existing files and links matching `patterns` (relative ones against `cwd`), each link's
/// target too. Paths compare without case and `\` is a separator. Each pattern is walked from
/// the folder before its first `*` or `?`, without following links; `*` and `?` stay in one
/// component, `**` spans components and `{a,b}` alternates. A pattern with no glob character
/// is a plain path. A pattern with no folder prefix below a drive root, a character class, or
/// patterns matching more than [`MAX_GLOB_MATCHES`] paths are refused.
pub fn expand_deny_globs(patterns: &[String], cwd: &Path) -> Result<Vec<PathBuf>, Unavailable> {
    let mut out: BTreeSet<String> = BTreeSet::new();
    let mut found: Vec<PathBuf> = Vec::new();
    let base = cwd.to_string_lossy().replace('\\', "/");
    for pattern in patterns {
        if pattern.contains(['[', ']']) {
            return Err(refuse(format!("deny glob `{pattern}` has a character class, which the Windows sandbox does not expand; list the paths instead")));
        }
        for alternative in expand_braces(pattern)? {
            let alternative = alternative.replace('\\', "/");
            let absolute = if is_absolute(&alternative) { alternative } else { format!("{}/{alternative}", base.trim_end_matches('/')) };
            let Some(first) = absolute.find(['*', '?']) else {
                found.push(normalize(Path::new(&absolute.replace('/', "\\"))));
                continue;
            };
            let end = absolute[..first].rfind('/').unwrap_or(0);
            let root = &absolute[..end];
            if root.trim_start_matches('/').is_empty() || (root.len() <= 2 && root.ends_with(':')) {
                return Err(refuse(format!("deny glob `{pattern}` cannot be expanded safely; use a pattern with a folder prefix below the drive root")));
            }
            let rest = absolute[end + 1..].to_lowercase();
            let root = PathBuf::from(root.replace('/', "\\"));
            if root.is_dir() {
                walk(&root, &root, &rest, &mut found)?;
            }
        }
        if found.len() > MAX_GLOB_MATCHES {
            return Err(refuse(format!("deny globs match more than {MAX_GLOB_MATCHES} paths")));
        }
    }
    let mut paths = Vec::new();
    for path in found {
        if out.insert(key(&path)) {
            paths.push(path.clone());
        }
        let is_link = std::fs::symlink_metadata(&path).map(|m| m.file_type().is_symlink()).unwrap_or(false);
        if is_link {
            if let Ok(real) = std::fs::canonicalize(&path) {
                let real = simplify(&real);
                if out.insert(key(&real)) {
                    paths.push(real);
                }
            }
        }
    }
    if paths.len() > MAX_GLOB_MATCHES {
        return Err(refuse(format!("deny globs match more than {MAX_GLOB_MATCHES} paths")));
    }
    paths.sort_by_key(|p| key(p));
    Ok(paths)
}

fn is_absolute(pattern: &str) -> bool {
    let b = pattern.as_bytes();
    pattern.starts_with("//") || (b.len() >= 3 && b[1] == b':' && b[2] == b'/')
}

fn walk(root: &Path, dir: &Path, rest: &str, found: &mut Vec<PathBuf>) -> Result<(), Unavailable> {
    let fail = |e: io::Error| refuse(format!("cannot read {} to expand deny globs: {e}", dir.display()));
    for entry in std::fs::read_dir(dir).map_err(fail)? {
        let entry = entry.map_err(fail)?;
        let path = entry.path();
        let kind = entry.file_type().map_err(fail)?;
        if kind.is_file() || kind.is_symlink() {
            let rel = path.strip_prefix(root).unwrap_or(&path).to_string_lossy().replace('\\', "/").to_lowercase();
            if crate::sandbox::glob_matches(&format!("/{rest}"), Path::new(&format!("/{rel}"))) {
                found.push(path.clone());
                if found.len() > MAX_GLOB_MATCHES {
                    return Err(refuse(format!("deny globs under {} match more than {MAX_GLOB_MATCHES} paths", root.display())));
                }
            }
        }
        if kind.is_dir() && !kind.is_symlink() {
            walk(root, &path, rest, found)?;
        }
    }
    Ok(())
}

/// `{a,b}` alternatives written out, nested ones too.
fn expand_braces(pattern: &str) -> Result<Vec<String>, Unavailable> {
    let chars: Vec<char> = pattern.chars().collect();
    let (mut open, mut level, mut commas) = (0usize, 0usize, Vec::new());
    for (i, c) in chars.iter().enumerate() {
        match c {
            '{' => {
                if level == 0 {
                    open = i;
                    commas.clear();
                }
                level += 1;
            }
            ',' if level == 1 => commas.push(i),
            '}' if level > 0 => {
                level -= 1;
                if level == 0 {
                    let head: String = chars[..open].iter().collect();
                    let tail: String = chars[i + 1..].iter().collect();
                    let mut bounds = vec![open];
                    bounds.extend(&commas);
                    bounds.push(i);
                    let mut out = Vec::new();
                    for w in bounds.windows(2) {
                        let alt: String = chars[w[0] + 1..w[1]].iter().collect();
                        out.extend(expand_braces(&format!("{head}{alt}{tail}"))?);
                        if out.len() > MAX_BRACE_EXPANSIONS {
                            return Err(refuse(format!("deny glob `{pattern}` has too many alternatives")));
                        }
                    }
                    return Ok(out);
                }
            }
            _ => {}
        }
    }
    Ok(vec![pattern.to_string()])
}

// ---------------------------------------------------------------------------------------------
// Grants held while a run lasts

/// The registry folder of a limited account's per-run grants: one folder per grant set, holding
/// the set (`paths`) and a file per supervisor that holds it.
fn grants_dir(registry: &Path, account: Account) -> PathBuf {
    registry.join(format!("grants-{}", account.arg()))
}

/// The lines of a grant set: `r <path>` for reads, `w <path>` for writable roots.
pub fn grant_lines(read: &[PathBuf], write: &[PathBuf]) -> String {
    let mut lines: Vec<String> = read.iter().map(|p| format!("r {}", p.display())).chain(write.iter().map(|p| format!("w {}", p.display()))).collect();
    lines.sort_by_key(|l| l.to_lowercase());
    lines.dedup_by_key(|l| l.to_lowercase());
    lines.join("\n") + "\n"
}

fn set_name(lines: &str) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(lines.to_lowercase().as_bytes()))
}

/// A limited account's grants this supervisor holds.
pub struct HeldGrants {
    dir: PathBuf,
    file: PathBuf,
}

/// Waits until no running supervisor of `account` holds a different grant set, then grants the
/// account reads on `read` and writes on `write` and records this supervisor as a holder, so one
/// run's grants never widen another's. Sets that no live supervisor holds are revoked first.
pub fn hold_grants(registry: &Path, account: Account, account_sid: *mut std::ffi::c_void, read: &[PathBuf], write: &[PathBuf]) -> io::Result<HeldGrants> {
    let lines = grant_lines(read, write);
    let name = set_name(&lines);
    let all = grants_dir(registry, account);
    std::fs::create_dir_all(&all)?;
    loop {
        let lock = super::lock(registry)?;
        let mut busy = false;
        for entry in std::fs::read_dir(&all)?.flatten() {
            let dir = entry.path();
            if !dir.is_dir() {
                continue;
            }
            if live_holders(&dir) == 0 {
                revoke_set(&dir, account_sid);
                let _ = std::fs::remove_dir_all(&dir);
            } else if entry.file_name().to_string_lossy() != name {
                busy = true;
            }
        }
        if busy {
            drop(lock);
            std::thread::sleep(std::time::Duration::from_millis(200));
            continue;
        }
        let dir = all.join(&name);
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("paths"), &lines)?;
        let file = dir.join(std::process::id().to_string());
        std::fs::write(&file, "")?;
        let held = HeldGrants { dir, file };
        let applied = (|| {
            for p in read {
                acl::allow_read(p, account_sid)?;
            }
            for p in write {
                acl::allow_write(p, account_sid)?;
            }
            Ok(())
        })();
        drop(lock);
        if let Err(e) = applied {
            release_grants(registry, &held, account_sid);
            return Err(e);
        }
        return Ok(held);
    }
}

/// Drops this supervisor's hold and revokes the set when no live supervisor holds it.
pub fn release_grants(registry: &Path, held: &HeldGrants, account_sid: *mut std::ffi::c_void) {
    let Ok(_lock) = super::lock(registry) else { return };
    let _ = std::fs::remove_file(&held.file);
    if live_holders(&held.dir) == 0 {
        revoke_set(&held.dir, account_sid);
        let _ = std::fs::remove_dir_all(&held.dir);
    }
}

/// The live supervisors recorded in `dir`; files of dead ones are removed.
fn live_holders(dir: &Path) -> usize {
    let mut live = 0;
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
            if super::process_alive(pid) {
                live += 1;
            } else {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    live
}

fn revoke_set(dir: &Path, account_sid: *mut std::ffi::c_void) {
    let Ok(text) = std::fs::read_to_string(dir.join("paths")) else { return };
    for line in text.lines() {
        if let Some(path) = line.get(2..) {
            let _ = acl::revoke(Path::new(path), account_sid);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Starting as the sandbox account

/// Starts `argv` as `username` with `password` through `CreateProcessWithLogonW`, with this
/// process's standard handles, folder and environment, suspended until it is in `job`, and
/// waits for its exit code (codex-rs starts its command runner as the sandbox account this way).
pub fn run_as(username: &str, password: &str, argv: &[String], job: &OwnedHandle) -> io::Result<i32> {
    let mut startup = STARTUPINFOW { cb: std::mem::size_of::<STARTUPINFOW>() as u32, dwFlags: STARTF_USESTDHANDLES, ..Default::default() };
    // SAFETY: this process's standard handles; each valid one is made inheritable.
    unsafe {
        for (kind, slot) in [(STD_INPUT_HANDLE, &mut startup.hStdInput), (STD_OUTPUT_HANDLE, &mut startup.hStdOutput), (STD_ERROR_HANDLE, &mut startup.hStdError)] {
            let handle = GetStdHandle(kind);
            if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
                SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT);
                *slot = handle;
            }
        }
    }
    let mut vars: Vec<(String, String)> = std::env::vars_os().map(|(k, v)| (k.to_string_lossy().into_owned(), v.to_string_lossy().into_owned())).collect();
    vars.sort_by_key(|(k, _)| k.to_uppercase());
    let mut environment: Vec<u16> = Vec::new();
    for (k, v) in &vars {
        environment.extend(format!("{k}={v}").encode_utf16());
        environment.push(0);
    }
    environment.push(0);
    let folder = std::env::current_dir()?;
    let line = argv.iter().map(|a| quote_arg(a)).collect::<Vec<_>>().join(" ");
    let mut line = wide(&line);
    let (user, domain, secret, program, folder) = (wide(username), wide("."), wide(password), wide(&argv[0]), wide(&folder));
    let mut info: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: NUL-terminated strings, a writable command line, an environment block and out info.
    let ok = unsafe {
        CreateProcessWithLogonW(
            user.as_ptr(),
            domain.as_ptr(),
            secret.as_ptr(),
            LOGON_WITH_PROFILE,
            program.as_ptr(),
            line.as_mut_ptr(),
            CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT | CREATE_NO_WINDOW,
            environment.as_ptr().cast(),
            folder.as_ptr(),
            &startup,
            &mut info,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: handles CreateProcessWithLogonW returned to this process.
    let (process, thread) = unsafe { (OwnedHandle::from_raw_handle(info.hProcess), OwnedHandle::from_raw_handle(info.hThread)) };
    // SAFETY: a job and a suspended process this process holds.
    if unsafe { AssignProcessToJobObject(job.as_raw_handle() as HANDLE, process.as_raw_handle() as HANDLE) } == 0 {
        let error = io::Error::last_os_error();
        // SAFETY: the suspended process never ran.
        unsafe { TerminateProcess(process.as_raw_handle() as HANDLE, 1) };
        return Err(error);
    }
    // SAFETY: the suspended main thread, then the process handle.
    unsafe { ResumeThread(thread.as_raw_handle() as HANDLE) };
    drop(thread);
    unsafe { WaitForSingleObject(process.as_raw_handle() as HANDLE, INFINITE) };
    let mut code = 1u32;
    // SAFETY: a process handle and an out pointer.
    unsafe { GetExitCodeProcess(process.as_raw_handle() as HANDLE, &mut code) };
    Ok(code as i32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch() -> (tempfile::TempDir, PathBuf) {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch/platform-sandbox-windows");
        std::fs::create_dir_all(&base).unwrap();
        let dir = tempfile::tempdir_in(&base).unwrap();
        let real = simplify(&std::fs::canonicalize(dir.path()).unwrap());
        (dir, real)
    }

    #[test]
    fn fr_x9l_windows_full_read_runs_skip_the_profile_secrets_and_denied_paths() {
        let (_d, root) = scratch();
        let profile = root.join("profile");
        for name in ["Documents", ".SSH", ".aws", "projects", ".gitconfig"] {
            std::fs::create_dir_all(profile.join(name)).unwrap();
        }
        let roots = profile_read_roots(&profile);
        let names: Vec<String> = roots.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(names, [".gitconfig", "Documents", "projects"]);

        let program = root.join("ember-node.exe");
        let paths = full_read_paths(Some(&profile), &root.join("work"), &[root.join("data")], &program, &[profile.join("Documents")]);
        assert!(paths.contains(&profile.join("projects")) && paths.contains(&root.join("work")) && paths.contains(&program));
        assert!(paths.contains(&root.join("data")));
        assert!(!paths.contains(&profile.join("Documents")), "{paths:?}");
    }

    #[test]
    fn fr_x9l_windows_deny_globs_expand_below_their_folder_without_case() {
        let (_d, root) = scratch();
        std::fs::create_dir_all(root.join("proj/sub")).unwrap();
        std::fs::write(root.join("proj/.env"), "x").unwrap();
        std::fs::write(root.join("proj/sub/.ENV"), "x").unwrap();
        std::fs::write(root.join("proj/sub/keep.txt"), "x").unwrap();
        std::fs::write(root.join("proj/a.pem"), "x").unwrap();
        std::fs::write(root.join("proj/b.key"), "x").unwrap();
        let found = expand_deny_globs(&["**/.env".into(), "*.{pem,key}".into()], &root.join("proj")).unwrap();
        let mut expect = vec![root.join("proj").join(".env"), root.join("proj").join("sub").join(".ENV"), root.join("proj").join("a.pem"), root.join("proj").join("b.key")];
        expect.sort_by_key(|p| key(p));
        assert_eq!(found, expect);

        let absolute = format!("{}/proj/sub/*.txt", root.display());
        assert_eq!(expand_deny_globs(&[absolute], &root).unwrap(), vec![root.join("proj").join("sub").join("keep.txt")]);
        let plain = root.join("proj").join("missing.txt");
        assert_eq!(expand_deny_globs(&[plain.display().to_string()], &root).unwrap(), vec![plain]);
    }

    #[test]
    fn fr_x9l_windows_deny_globs_that_cannot_be_expanded_safely_are_refused() {
        let (_d, root) = scratch();
        let drive = &root.to_string_lossy()[..2];
        assert!(expand_deny_globs(&[format!("{drive}/**/*.env")], &root).unwrap_err().reason.contains("folder prefix"));
        assert!(expand_deny_globs(&["[ab].txt".into()], &root).unwrap_err().reason.contains("character class"));
    }

    #[test]
    fn fr_x9l_windows_grant_sets_are_named_by_their_paths_without_case() {
        let a = grant_lines(&[PathBuf::from(r"C:\Data")], &[PathBuf::from(r"C:\Work")]);
        let b = grant_lines(&[PathBuf::from(r"c:\data")], &[PathBuf::from(r"c:\work")]);
        assert_eq!(a, "r C:\\Data\nw C:\\Work\n");
        assert_eq!(set_name(&a), set_name(&b));
        assert_ne!(set_name(&a), set_name(&grant_lines(&[], &[PathBuf::from(r"C:\Work")])));
    }
}
