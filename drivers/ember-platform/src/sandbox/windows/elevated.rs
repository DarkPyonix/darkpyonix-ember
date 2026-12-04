//! The elevated Windows sandbox at run time (SPEC `FR-X9l`): the sandbox accounts' read and
//! deny-read ACEs, the deny-glob expansion, and the supervisor starting itself as a sandbox
//! account. Adapted from codex-rs `windows-sandbox-rs` at rust-v0.167.0 (Apache-2.0,
//! <https://github.com/openai/codex>): `setup.rs` (`USERPROFILE_ROOT_EXCLUSIONS`,
//! `profile_read_roots`, `gather_full_read_roots_for_permissions`), `deny_read_acl.rs`
//! (`plan_deny_read_acl_paths`, `apply_deny_read_acls`), `elevated_impl.rs`, its runner client and
//! `runner_pipe.rs` (the command starts as the sandbox account through `CreateProcessWithLogonW`,
//! its standard handles crossing named pipes only the account may open), and the Linux
//! enforcer's glob expansion (codex-rs `glob_files`).

use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::io::{self, Read as _, Write as _};
use std::mem::ManuallyDrop;
use std::os::windows::io::{AsRawHandle, FromRawHandle, IntoRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use windows_sys::Win32::Foundation::{
    DuplicateHandle, LocalFree, DUPLICATE_SAME_ACCESS, ERROR_LOGON_TYPE_NOT_GRANTED,
    ERROR_PIPE_CONNECTED, HANDLE, HLOCAL, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::Cryptography::{
    BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG,
};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_INBOUND, PIPE_ACCESS_OUTBOUND,
};
use windows_sys::Win32::System::Console::{
    GetStdHandle, SetStdHandle, STD_ERROR_HANDLE, STD_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
};
use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, PIPE_READMODE_BYTE,
    PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows_sys::Win32::System::Threading::{
    CreateProcessWithLogonW, GetCurrentProcess, GetCurrentThread, GetExitCodeProcess, ResumeThread,
    TerminateProcess, WaitForSingleObject, CREATE_NO_WINDOW, CREATE_SUSPENDED,
    CREATE_UNICODE_ENVIRONMENT, INFINITE, PROCESS_INFORMATION, STARTF_FORCEOFFFEEDBACK,
    STARTUPINFOW,
};
use windows_sys::Win32::System::IO::CancelSynchronousIo;

use super::plan::{key, normalize, simplify, under};
use super::setup::Account;
use super::{acl, quote_arg, wide};
use crate::sandbox::{Unavailable, SUPERVISOR_SUBCOMMAND};

/// codex-rs `USERPROFILE_ROOT_EXCLUSIONS`: profile folders a full-read run is never granted.
pub const PROFILE_EXCLUSIONS: &[&str] = &[
    ".ssh",
    ".tsh",
    ".brev",
    ".gnupg",
    ".aws",
    ".azure",
    ".kube",
    ".docker",
    ".config",
    ".npm",
    ".pki",
    ".terraform.d",
];

/// codex-rs's limit on the paths deny globs may match.
pub const MAX_GLOB_MATCHES: usize = 8192;
const MAX_BRACE_EXPANSIONS: usize = 256;

fn refuse(reason: impl Into<String>) -> Unavailable {
    Unavailable {
        reason: reason.into(),
    }
}

/// The entries of the node's profile folder a full-read run may read: each one but the
/// [`PROFILE_EXCLUSIONS`], without case (codex-rs `profile_read_roots`).
pub fn profile_read_roots(profile: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(profile) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            !PROFILE_EXCLUSIONS
                .iter()
                .any(|x| x.eq_ignore_ascii_case(&name))
        })
        .map(|e| e.path())
        .collect();
    out.sort_by_key(|p| key(p));
    out
}

/// What the run's account is granted to read for the run only: the readable entries, the
/// supervisor program and, for an account that reads everything, the command's folder. The
/// supervisor leaves out denied paths ([`without_denied`]) when it grants them.
pub fn run_reads(account: Account, cwd: &Path, read: &[PathBuf], program: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = read.to_vec();
    out.push(program.to_path_buf());
    if account.reads_all() {
        out.push(cwd.to_path_buf());
    }
    out.sort_by_key(|p| key(p));
    out.dedup_by_key(|p| key(p));
    out
}

/// `paths` without those equal to or below a `deny` path, by key, sorted and deduplicated.
pub fn without_denied(paths: Vec<PathBuf>, deny: &[PathBuf]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = paths
        .into_iter()
        .filter(|p| !deny.iter().any(|d| under(p, d)))
        .collect();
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
            let absolute = if is_absolute(&alternative) {
                alternative
            } else {
                format!("{}/{alternative}", base.trim_end_matches('/'))
            };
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
            return Err(refuse(format!(
                "deny globs match more than {MAX_GLOB_MATCHES} paths"
            )));
        }
    }
    let mut paths = Vec::new();
    for path in found {
        if out.insert(key(&path)) {
            paths.push(path.clone());
        }
        let is_link = std::fs::symlink_metadata(&path)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false);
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
        return Err(refuse(format!(
            "deny globs match more than {MAX_GLOB_MATCHES} paths"
        )));
    }
    paths.sort_by_key(|p| key(p));
    Ok(paths)
}

fn is_absolute(pattern: &str) -> bool {
    let b = pattern.as_bytes();
    pattern.starts_with("//") || (b.len() >= 3 && b[1] == b':' && b[2] == b'/')
}

fn walk(root: &Path, dir: &Path, rest: &str, found: &mut Vec<PathBuf>) -> Result<(), Unavailable> {
    let fail = |e: io::Error| {
        refuse(format!(
            "cannot read {} to expand deny globs: {e}",
            dir.display()
        ))
    };
    for entry in std::fs::read_dir(dir).map_err(fail)? {
        let entry = entry.map_err(fail)?;
        let path = entry.path();
        let kind = entry.file_type().map_err(fail)?;
        if kind.is_file() || kind.is_symlink() {
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/")
                .to_lowercase();
            if crate::sandbox::glob_matches(&format!("/{rest}"), Path::new(&format!("/{rel}"))) {
                found.push(path.clone());
                if found.len() > MAX_GLOB_MATCHES {
                    return Err(refuse(format!(
                        "deny globs under {} match more than {MAX_GLOB_MATCHES} paths",
                        root.display()
                    )));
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
                            return Err(refuse(format!(
                                "deny glob `{pattern}` has too many alternatives"
                            )));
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

/// The registry folder of an account's per-run grants: one folder per grant set, holding
/// the set (`paths`) and a file per supervisor that holds it.
fn grants_dir(registry: &Path, account: Account) -> PathBuf {
    registry.join(format!("grants-{}", account.arg()))
}

/// The lines of a grant set: `r <path>` for reads, `w <path>` for writable roots.
pub fn grant_lines(read: &[PathBuf], write: &[PathBuf]) -> String {
    let mut lines: Vec<String> = read
        .iter()
        .map(|p| format!("r {}", p.display()))
        .chain(write.iter().map(|p| format!("w {}", p.display())))
        .collect();
    lines.sort_by_key(|l| l.to_lowercase());
    lines.dedup_by_key(|l| l.to_lowercase());
    lines.join("\n") + "\n"
}

fn set_name(lines: &str) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(lines.to_lowercase().as_bytes()))
}

/// An account's grants this supervisor holds.
pub struct HeldGrants {
    dir: PathBuf,
    file: PathBuf,
}

/// Waits until no running supervisor of `account` holds a different grant set, then grants the
/// account reads on `read` and writes on `write` and records this supervisor as a holder, so one
/// run's grants never widen another's. Sets that no live supervisor holds are revoked first.
pub fn hold_grants(
    registry: &Path,
    account: Account,
    account_sid: *mut std::ffi::c_void,
    read: &[PathBuf],
    write: &[PathBuf],
) -> io::Result<HeldGrants> {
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
    let Ok(_lock) = super::lock(registry) else {
        return;
    };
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
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|n| n.parse::<u32>().ok())
            else {
                continue;
            };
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
    let Ok(text) = std::fs::read_to_string(dir.join("paths")) else {
        return;
    };
    for line in text.lines() {
        if let Some(path) = line.get(2..) {
            let _ = acl::revoke(Path::new(path), account_sid);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Starting as the sandbox account

/// How long the first supervisor waits for the second to open each pipe (codex-rs
/// `RUNNER_PIPE_CONNECT_TIMEOUT`).
pub const PIPE_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// The three pipes of one elevated run's standard input, output and error:
/// `\\.\pipe\ember-sandbox-<nonce>-in`, `-out` and `-err` (codex-rs `pipe_pair`).
pub fn pipe_names(nonce: &str) -> [String; 3] {
    let base = format!(r"\\.\pipe\ember-sandbox-{nonce}");
    [
        format!("{base}-in"),
        format!("{base}-out"),
        format!("{base}-err"),
    ]
}

/// 16 random bytes from the system's preferred RNG, as hex.
fn nonce() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    // SAFETY: the system RNG filling a buffer of the given length.
    let status = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            bytes.as_mut_ptr(),
            bytes.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status != 0 {
        return Err(io::Error::other(format!(
            "BCryptGenRandom failed: 0x{status:08X}"
        )));
    }
    Ok(hex::encode(bytes))
}

/// The environment of the second supervisor and its command: this process's, with `TEMP` and
/// `TMP` naming `temp`, sorted without case as Windows wants an environment block.
pub fn account_environment(
    vars: impl IntoIterator<Item = (String, String)>,
    temp: &Path,
) -> Vec<(String, String)> {
    let temp = temp.to_string_lossy().into_owned();
    let mut out: Vec<(String, String)> = vars
        .into_iter()
        .filter(|(k, _)| !k.eq_ignore_ascii_case("TEMP") && !k.eq_ignore_ascii_case("TMP"))
        .collect();
    out.push(("TEMP".into(), temp.clone()));
    out.push(("TMP".into(), temp));
    out.sort_by_key(|(k, _)| k.to_uppercase());
    out
}

/// What an elevated run that could not start reports: a logon right a security policy withholds
/// (codex-rs `RunnerLogonError`), a node running as `LocalSystem`, or the Windows error.
pub fn start_failure(username: &str, error: &io::Error, local_system: bool) -> String {
    if error.raw_os_error() == Some(ERROR_LOGON_TYPE_NOT_GRANTED as i32) {
        return format!(
            "cannot start the sandbox as {username}: Windows security policy does not let {username} log on locally (error 1385); an administrator allows it in \"Allow log on locally\" and removes it from \"Deny log on locally\""
        );
    }
    if local_system {
        return format!("cannot start the sandbox as {username}: a node running as LocalSystem cannot start a process as another account ({error})");
    }
    format!("cannot start the sandbox as {username}: {error}")
}

/// A server end of one pipe whose DACL admits only `account_sid` (codex-rs `create_named_pipe`).
fn create_pipe(name: &str, access: u32, account_sid: &str) -> io::Result<File> {
    let sddl = wide(format!("D:(A;;GA;;;{account_sid})"));
    let mut descriptor: *mut std::ffi::c_void = std::ptr::null_mut();
    // SAFETY: a NUL-terminated SDDL string and an out pointer, freed below.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let attributes = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor,
        bInheritHandle: 0,
    };
    // SAFETY: a NUL-terminated name and security attributes that outlive the call.
    let pipe = unsafe {
        CreateNamedPipeW(
            wide(name).as_ptr(),
            access | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
            1,
            65536,
            65536,
            0,
            &attributes,
        )
    };
    let error = io::Error::last_os_error();
    // SAFETY: allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW.
    unsafe { LocalFree(descriptor as HLOCAL) };
    if pipe.is_null() || pipe == INVALID_HANDLE_VALUE {
        return Err(error);
    }
    // SAFETY: a pipe handle this function owns.
    Ok(unsafe { File::from_raw_handle(pipe) })
}

/// A raw handle passed to the thread that waits on it; the caller keeps it open.
struct Raw(HANDLE);

// SAFETY: a handle is a process-wide value; the owner keeps it open while the thread uses it.
unsafe impl Send for Raw {}

impl Raw {
    fn get(&self) -> HANDLE {
        self.0
    }
}

/// Waits for `pid` to open `pipe` (codex-rs `connect_pipe`).
fn connect_now(pipe: HANDLE, pid: u32) -> io::Result<()> {
    // SAFETY: a pipe server handle the caller keeps open; synchronous.
    if unsafe { ConnectNamedPipe(pipe, std::ptr::null_mut()) } == 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(ERROR_PIPE_CONNECTED as i32) {
            return Err(error);
        }
    }
    let mut client = 0u32;
    // SAFETY: a connected pipe and an out pointer.
    if unsafe { GetNamedPipeClientProcessId(pipe, &mut client) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if client != pid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("the pipe's client is process {client}, not the sandbox's process {pid}"),
        ));
    }
    Ok(())
}

/// [`connect_now`] on a thread, cancelled after [`PIPE_CONNECT_TIMEOUT`] (codex-rs
/// `connect_pipe_with_timeout`).
fn connect(pipe: &File, pid: u32, label: &str) -> io::Result<()> {
    let handle = Raw(pipe.as_raw_handle() as HANDLE);
    let (thread_tx, thread_rx) = mpsc::sync_channel::<io::Result<Raw>>(1);
    let (done_tx, done_rx) = mpsc::sync_channel::<io::Result<()>>(1);
    std::thread::spawn(move || {
        let mut thread: HANDLE = std::ptr::null_mut();
        // SAFETY: this thread's pseudo handle duplicated into a real one for the waiter.
        let ok = unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                GetCurrentThread(),
                GetCurrentProcess(),
                &mut thread,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            )
        };
        if ok == 0 {
            let _ = thread_tx.send(Err(io::Error::last_os_error()));
            return;
        }
        let _ = thread_tx.send(Ok(Raw(thread)));
        let _ = done_tx.send(connect_now(handle.get(), pid));
    });
    let thread = thread_rx.recv().map_err(|_| {
        io::Error::other(format!("the {label} pipe's waiting thread ended early"))
    })??;
    // SAFETY: the duplicated thread handle, owned here.
    let thread = unsafe { OwnedHandle::from_raw_handle(thread.get()) };
    match done_rx.recv_timeout(PIPE_CONNECT_TIMEOUT) {
        Ok(result) => result.map_err(|e| io::Error::new(e.kind(), format!("{label} pipe: {e}"))),
        Err(_) => {
            // SAFETY: the waiting thread's handle; a wait that already ended is not affected.
            unsafe { CancelSynchronousIo(thread.as_raw_handle() as HANDLE) };
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!(
                    "the sandbox did not open its {label} pipe within {} s",
                    PIPE_CONNECT_TIMEOUT.as_secs()
                ),
            ))
        }
    }
}

/// This process's standard handle `kind` as a file that is never closed here, or `None`.
fn std_file(kind: STD_HANDLE) -> Option<ManuallyDrop<File>> {
    // SAFETY: reads this process's standard handle.
    let handle = unsafe { GetStdHandle(kind) };
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return None;
    }
    // SAFETY: the handle stays this process's; ManuallyDrop never closes it.
    Some(ManuallyDrop::new(unsafe { File::from_raw_handle(handle) }))
}

/// Copies `from` to this process's standard handle `kind` until `from` ends, unchanged; with no
/// such handle the bytes are read and dropped.
fn pump_out(mut from: File, kind: STD_HANDLE) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut to = std_file(kind);
        let mut buffer = [0u8; 8192];
        loop {
            match from.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if let Some(to) = to.as_mut() {
                        if to.write_all(&buffer[..n]).is_err() {
                            break;
                        }
                    }
                }
            }
        }
    })
}

/// Copies this process's standard input to `to`, unchanged, and closes `to` when the input ends
/// so the command sees its end.
fn pump_in(mut to: File) {
    std::thread::spawn(move || {
        let Some(mut from) = std_file(STD_INPUT_HANDLE) else {
            return;
        };
        let mut buffer = [0u8; 8192];
        loop {
            match from.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if to.write_all(&buffer[..n]).is_err() {
                        break;
                    }
                }
            }
        }
    });
}

/// The second supervisor: opens the first supervisor's pipes and makes them this process's
/// standard input, output and error, which the command then inherits.
pub fn open_pipes(names: &[String; 3]) -> io::Result<()> {
    let input = OpenOptions::new().read(true).open(&names[0])?;
    let output = OpenOptions::new().write(true).open(&names[1])?;
    let error = OpenOptions::new().write(true).open(&names[2])?;
    for (kind, file) in [
        (STD_INPUT_HANDLE, input),
        (STD_OUTPUT_HANDLE, output),
        (STD_ERROR_HANDLE, error),
    ] {
        // The handle becomes this process's standard handle for the rest of its life.
        let handle = file.into_raw_handle();
        // SAFETY: an open handle this process keeps.
        if unsafe { SetStdHandle(kind, handle as HANDLE) } == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// The sandbox account an elevated run starts as, and the node's desktop it starts on.
pub struct Logon<'a> {
    /// The account's name.
    pub username: &'a str,
    /// Its password.
    pub password: &'a str,
    /// Its SID, which alone may open the pipes.
    pub sid: &'a str,
    /// `<station>\<desktop>`.
    pub desktop: &'a str,
}

/// Starts `<program> __sandbox-run --as-account --stdin .. --stdout .. --stderr .. <tail>` as
/// `username` through `CreateProcessWithLogonW` as codex-rs starts its command runner: no
/// profile, no standard handles, this process's folder and environment with `TEMP` and `TMP` at
/// `temp`, suspended until it is in `job`. Its standard handles are three pipes only the account
/// may open, which this process connects and copies to and from its own; then it waits for the
/// exit code. It starts on `logon.desktop`, which the node made, so `CreateProcessWithLogonW`
/// grants the new logon session that desktop and its window station.
pub fn run_as(
    logon: &Logon<'_>,
    program: &str,
    tail: &[String],
    temp: &Path,
    job: &OwnedHandle,
) -> io::Result<i32> {
    let (username, password, account_sid) = (logon.username, logon.password, logon.sid);
    let names = pipe_names(&nonce()?);
    let input = create_pipe(&names[0], PIPE_ACCESS_OUTBOUND, account_sid)?;
    let output = create_pipe(&names[1], PIPE_ACCESS_INBOUND, account_sid)?;
    let error = create_pipe(&names[2], PIPE_ACCESS_INBOUND, account_sid)?;
    let mut argv = vec![
        program.to_string(),
        SUPERVISOR_SUBCOMMAND.to_string(),
        "--as-account".into(),
    ];
    for (flag, name) in ["--stdin", "--stdout", "--stderr"].into_iter().zip(&names) {
        argv.push(flag.into());
        argv.push(name.clone());
    }
    argv.extend(tail.iter().cloned());

    let vars = account_environment(
        std::env::vars_os().map(|(k, v)| {
            (
                k.to_string_lossy().into_owned(),
                v.to_string_lossy().into_owned(),
            )
        }),
        temp,
    );
    let mut environment: Vec<u16> = Vec::new();
    for (k, v) in &vars {
        environment.extend(format!("{k}={v}").encode_utf16());
        environment.push(0);
    }
    environment.push(0);
    let folder = std::env::current_dir()?;
    let line = argv
        .iter()
        .map(|a| quote_arg(a))
        .collect::<Vec<_>>()
        .join(" ");
    let mut line = wide(&line);
    let (user, domain, secret, program, folder) = (
        wide(username),
        wide("."),
        wide(password),
        wide(program),
        wide(&folder),
    );
    let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
    startup.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
    startup.dwFlags = STARTF_FORCEOFFFEEDBACK;
    let mut desktop = wide(logon.desktop);
    startup.lpDesktop = desktop.as_mut_ptr();
    let mut info: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: NUL-terminated strings, a writable command line, an environment block and out info.
    let ok = unsafe {
        CreateProcessWithLogonW(
            user.as_ptr(),
            domain.as_ptr(),
            secret.as_ptr(),
            0,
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
    let (process, thread) = unsafe {
        (
            OwnedHandle::from_raw_handle(info.hProcess),
            OwnedHandle::from_raw_handle(info.hThread),
        )
    };
    let raw = process.as_raw_handle() as HANDLE;
    let started = (|| {
        // SAFETY: a job and a suspended process this process holds.
        if unsafe { AssignProcessToJobObject(job.as_raw_handle() as HANDLE, raw) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the suspended main thread.
        if unsafe { ResumeThread(thread.as_raw_handle() as HANDLE) } == u32::MAX {
            return Err(io::Error::last_os_error());
        }
        for (pipe, label) in [(&input, "input"), (&output, "output"), (&error, "error")] {
            connect(pipe, info.dwProcessId, label)?;
        }
        Ok(())
    })();
    drop(thread);
    if let Err(e) = started {
        // SAFETY: a process this process started; it is stopped because it could not be set up.
        unsafe { TerminateProcess(raw, 1) };
        return Err(e);
    }
    pump_in(input);
    let pumps = [
        pump_out(output, STD_OUTPUT_HANDLE),
        pump_out(error, STD_ERROR_HANDLE),
    ];
    // SAFETY: a process handle this process holds.
    if unsafe { WaitForSingleObject(raw, INFINITE) } != WAIT_OBJECT_0 {
        let e = io::Error::last_os_error();
        // SAFETY: as above.
        unsafe { TerminateProcess(raw, 1) };
        return Err(e);
    }
    let mut code = 0u32;
    // SAFETY: a process handle and an out pointer.
    if unsafe { GetExitCodeProcess(raw, &mut code) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // The second supervisor's job ended its command's tree with it, so every writer of the
    // output pipes is gone and the pumps end.
    for pump in pumps {
        let _ = pump.join();
    }
    Ok(code as i32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch() -> (tempfile::TempDir, PathBuf) {
        let base =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch/platform-sandbox-windows");
        std::fs::create_dir_all(&base).unwrap();
        let dir = tempfile::tempdir_in(&base).unwrap();
        let real = simplify(&std::fs::canonicalize(dir.path()).unwrap());
        (dir, real)
    }

    #[test]
    fn fr_x9l_windows_full_read_runs_keep_the_profile_entries_but_its_secrets_and_denied_paths() {
        let (_d, root) = scratch();
        let profile = root.join("profile");
        for name in ["Documents", ".SSH", ".aws", "projects", ".gitconfig"] {
            std::fs::create_dir_all(profile.join(name)).unwrap();
        }
        let roots = profile_read_roots(&profile);
        let names: Vec<String> = roots
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, [".gitconfig", "Documents", "projects"]);

        let kept = without_denied(roots, &[profile.join("Documents")]);
        assert!(
            kept.contains(&profile.join("projects")) && !kept.contains(&profile.join("Documents")),
            "{kept:?}"
        );
    }

    #[test]
    fn fr_x9l_windows_each_run_reads_its_entries_and_the_program_and_a_full_read_run_its_folder() {
        let (program, cwd, data) = (
            PathBuf::from(r"C:\ember-node.exe"),
            PathBuf::from(r"C:\work"),
            PathBuf::from(r"C:\data"),
        );
        let full = run_reads(
            Account::Offline,
            &cwd,
            &[data.clone(), PathBuf::from(r"c:\DATA")],
            &program,
        );
        assert_eq!(full, [data.clone(), program.clone(), cwd.clone()]);
        let limited = run_reads(Account::LimitedOffline, &cwd, &[data.clone()], &program);
        assert_eq!(limited, [data, program]);
    }

    #[test]
    fn fr_x9l_windows_elevated_runs_get_their_own_temp() {
        let temp = PathBuf::from(r"C:\state\sandbox-temp\offline\42");
        let vars = [
            ("Path", r"C:\Windows"),
            ("temp", r"C:\Users\me\AppData\Local\Temp"),
            ("TMP", r"C:\Users\me\AppData\Local\Temp"),
            ("A", "1"),
        ];
        let env = account_environment(
            vars.iter().map(|(k, v)| (k.to_string(), v.to_string())),
            &temp,
        );
        let want: Vec<(String, String)> = [
            ("A", "1"),
            ("Path", r"C:\Windows"),
            ("TEMP", r"C:\state\sandbox-temp\offline\42"),
            ("TMP", r"C:\state\sandbox-temp\offline\42"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        assert_eq!(env, want);
    }

    #[test]
    fn fr_x9l_windows_elevated_stdio_pipes_are_named_per_run() {
        assert_eq!(
            pipe_names("ab12"),
            [
                r"\\.\pipe\ember-sandbox-ab12-in",
                r"\\.\pipe\ember-sandbox-ab12-out",
                r"\\.\pipe\ember-sandbox-ab12-err"
            ]
        );
        let (a, b) = (nonce().unwrap(), nonce().unwrap());
        assert_eq!(a.len(), 32);
        assert_ne!(a, b);
    }

    #[test]
    fn fr_x9l_windows_a_withheld_logon_right_is_reported_as_the_policy() {
        let denied = io::Error::from_raw_os_error(ERROR_LOGON_TYPE_NOT_GRANTED as i32);
        let text = start_failure("EmberSandboxOffline", &denied, false);
        assert!(
            text.contains("security policy")
                && text.contains("Allow log on locally")
                && text.contains("1385"),
            "{text}"
        );
        assert!(!text.contains("LocalSystem"), "{text}");
        let other = io::Error::from_raw_os_error(5);
        assert!(start_failure("EmberSandboxOffline", &other, true).contains("LocalSystem"));
        let plain = start_failure("EmberSandboxOffline", &other, false);
        assert!(
            !plain.contains("LocalSystem") && !plain.contains("policy"),
            "{plain}"
        );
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
        let found = expand_deny_globs(
            &["**/.env".into(), "*.{pem,key}".into()],
            &root.join("proj"),
        )
        .unwrap();
        let mut expect = vec![
            root.join("proj").join(".env"),
            root.join("proj").join("sub").join(".ENV"),
            root.join("proj").join("a.pem"),
            root.join("proj").join("b.key"),
        ];
        expect.sort_by_key(|p| key(p));
        assert_eq!(found, expect);

        let absolute = format!("{}/proj/sub/*.txt", root.display());
        assert_eq!(
            expand_deny_globs(&[absolute], &root).unwrap(),
            vec![root.join("proj").join("sub").join("keep.txt")]
        );
        let plain = root.join("proj").join("missing.txt");
        assert_eq!(
            expand_deny_globs(&[plain.display().to_string()], &root).unwrap(),
            vec![plain]
        );
    }

    #[test]
    fn fr_x9l_windows_deny_globs_that_cannot_be_expanded_safely_are_refused() {
        let (_d, root) = scratch();
        let drive = &root.to_string_lossy()[..2];
        assert!(expand_deny_globs(&[format!("{drive}/**/*.env")], &root)
            .unwrap_err()
            .reason
            .contains("folder prefix"));
        assert!(expand_deny_globs(&["[ab].txt".into()], &root)
            .unwrap_err()
            .reason
            .contains("character class"));
    }

    #[test]
    fn fr_x9l_windows_grant_sets_are_named_by_their_paths_without_case() {
        let a = grant_lines(&[PathBuf::from(r"C:\Data")], &[PathBuf::from(r"C:\Work")]);
        let b = grant_lines(&[PathBuf::from(r"c:\data")], &[PathBuf::from(r"c:\work")]);
        assert_eq!(a, "r C:\\Data\nw C:\\Work\n");
        assert_eq!(set_name(&a), set_name(&b));
        assert_ne!(
            set_name(&a),
            set_name(&grant_lines(&[], &[PathBuf::from(r"C:\Work")]))
        );
    }
}
