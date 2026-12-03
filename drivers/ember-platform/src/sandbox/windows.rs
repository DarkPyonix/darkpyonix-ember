//! The Windows enforcer (SPEC `FR-X9l`): codex-rs `windows-sandbox-rs`'s restricted-token
//! backend at rust-v0.167.0 (Apache-2.0, <https://github.com/openai/codex>), as its legacy
//! session builds it (`spawn_prep.rs`, `token.rs`, `acl.rs`, `cap.rs`, `desktop.rs`,
//! `wrapper.rs`).
//!
//! [`RestrictedToken::wrap_run`] plans the sandbox ([`plan`]), gives each writable root its
//! capability SID with an inheritable allow-write ACE and each read-only path inside one a
//! deny-write ACE, and rewrites the command to start through the node's supervisor
//! (`<program> __sandbox-run`, as codex-rs's `--run-as-windows-sandbox` wrapper). The supervisor
//! ([`supervise_main`]) creates the missing read-only paths' placeholders, starts the command
//! with a `WRITE_RESTRICTED` token on a private window station inside a kill-on-close job, waits
//! for it, removes the placeholders no other run holds, and exits with the command's code.
//!
//! Network off, restricted reads and denied reads need codex-rs's elevated backend, which an
//! administrator provisions once with `ember-node sandbox setup`; until then [`plan`] refuses them
//! with the reason.

pub mod acl;
pub mod plan;
pub mod sid;
pub mod station;
pub mod token;

use std::collections::BTreeMap;
use std::io::{self, Write as _};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use windows_sys::Win32::Foundation::{SetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, STILL_ACTIVE};
use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows_sys::Win32::System::Threading::{
    CreateProcessAsUserW, GetExitCodeProcess, OpenProcess, ResumeThread, TerminateProcess, WaitForSingleObject, CREATE_SUSPENDED,
    INFINITE, PROCESS_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOW,
};

use self::plan::{Placeholder, PlaceholderKind, Plan};
use self::sid::LocalSid;
use crate::sandbox::{Mechanism, RunContext, Sandbox, SandboxEnforcer, Unavailable, SUPERVISOR_SUBCOMMAND};
use crate::types::{CommandSpec, Program};

/// The Windows enforcer [`crate::sandbox::enforcer`] returns.
pub static RESTRICTED_TOKEN: RestrictedToken = RestrictedToken;

/// codex-rs's restricted-token backend.
pub struct RestrictedToken;

/// A NUL-terminated UTF-16 string.
pub fn wide(text: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    text.as_ref().encode_wide().chain([0]).collect()
}

fn refuse(reason: impl Into<String>) -> Unavailable {
    Unavailable { reason: reason.into() }
}

/// The node's capability SIDs: `<state dir>/sandbox-capabilities`.
pub fn capabilities_in(state_dir: &Path) -> PathBuf {
    state_dir.join("sandbox-capabilities")
}

/// The node's placeholder registry: `<state dir>/sandbox-placeholders`.
pub fn registry_in(state_dir: &Path) -> PathBuf {
    state_dir.join("sandbox-placeholders")
}

impl SandboxEnforcer for RestrictedToken {
    fn wrap(&self, sandbox: &Sandbox, command: &mut CommandSpec) -> Result<Mechanism, Unavailable> {
        self.wrap_run(sandbox, command, &RunContext::default())
    }

    fn wrap_run(&self, sandbox: &Sandbox, command: &mut CommandSpec, run: &RunContext<'_>) -> Result<Mechanism, Unavailable> {
        let argv = match &command.program {
            Program::Argv(v) if v.is_empty() => return Err(refuse("the sandboxed command is empty")),
            Program::Argv(v) => v.clone(),
            Program::Shell(s) => vec!["cmd.exe".into(), "/C".into(), s.clone()],
        };
        let me = std::env::current_exe().map_err(|e| refuse(format!("cannot find this program to supervise the sandbox: {e}")))?;
        let program = me.to_str().ok_or_else(|| refuse(format!("{} is not valid Unicode", me.display())))?.to_string();
        if let Some(argv) = prepare(sandbox, argv, run.state_dir, &crate::sandbox::temp_dir(), &program)? {
            command.program = Program::Argv(argv);
        }
        Ok(Mechanism::WindowsRestrictedToken)
    }
}

/// Plans `sandbox`, applies its ACEs and answers the supervisor's argv, or `None` when the
/// command runs unconfined.
pub fn prepare(sandbox: &Sandbox, argv: Vec<String>, state_dir: Option<&Path>, tmpdir: &Path, program: &str) -> Result<Option<Vec<String>>, Unavailable> {
    let registry_for_check = state_dir.map(registry_in);
    let recorded = |p: &Path| registry_for_check.as_deref().is_some_and(|r| marker_dir(r, p).is_dir());
    let confined = match plan::plan(sandbox, tmpdir, &recorded)? {
        Plan::Unconfined => return Ok(None),
        Plan::Confined(c) => c,
    };
    let state_dir = state_dir.ok_or_else(|| refuse("the Windows sandbox needs the node's state directory for its capability SIDs, and this node has none"))?;
    let registry = registry_in(state_dir);
    std::fs::create_dir_all(&registry).map_err(|e| refuse(format!("cannot make the sandbox registry {}: {e}", registry.display())))?;
    let capabilities = capabilities_in(state_dir);

    let mut caps: Vec<(PathBuf, String, LocalSid)> = Vec::new();
    for root in &confined.write_roots {
        let sid = root_sid(&capabilities, root).map_err(|e| refuse(format!("cannot keep the sandbox capability SIDs in {}: {e}", capabilities.display())))?;
        let psid = LocalSid::from_string(&sid).map_err(|e| refuse(e.to_string()))?;
        acl::allow_write(root, psid.as_ptr()).map_err(|e| refuse(format!("cannot grant writes on {}: {e}", root.display())))?;
        caps.push((root.clone(), sid, psid));
    }
    // A read-only path, and the node's own sandbox files, stay unwritable for every capability
    // of this run (codex-rs `deny_root_capabilities_for_path` takes the overlapping roots; every
    // root is at least as strict).
    let protected = confined.read_only.iter().cloned().chain([registry.clone(), capabilities.clone()]);
    for path in protected {
        if !path.exists() {
            continue;
        }
        for (_, _, psid) in &caps {
            acl::deny_write(&path, psid.as_ptr()).map_err(|e| refuse(format!("cannot keep {} read-only: {e}", path.display())))?;
        }
    }
    Ok(Some(supervisor_argv(program, &registry, caps.iter().map(|(_, sid, _)| sid.as_str()), &confined.placeholders, argv)))
}

/// `<program> __sandbox-run --registry <dir> (--cap <sid>)... (--file|--dir <path>)... -- <argv>`.
pub fn supervisor_argv<'a>(program: &str, registry: &Path, caps: impl Iterator<Item = &'a str>, placeholders: &[Placeholder], argv: Vec<String>) -> Vec<String> {
    let mut out = vec![program.to_string(), SUPERVISOR_SUBCOMMAND.to_string(), "--registry".into(), registry.to_string_lossy().into_owned()];
    for sid in caps {
        out.push("--cap".into());
        out.push(sid.to_string());
    }
    for p in placeholders {
        out.push(match p.kind {
            PlaceholderKind::File => "--file".into(),
            PlaceholderKind::Dir => "--dir".into(),
        });
        out.push(p.path.to_string_lossy().into_owned());
    }
    out.push("--".into());
    out.extend(argv);
    out
}

// ---------------------------------------------------------------------------------------------
// Capability SIDs (codex-rs `cap.rs`)

static CAPABILITIES_LOCK: Mutex<()> = Mutex::new(());

/// The capability SID of a writable root, made and recorded the first time (codex-rs
/// `writable_root_cap_sid_for_path`). The file holds `<sid>\t<root key>` lines.
pub fn root_sid(file: &Path, root: &Path) -> io::Result<String> {
    let _guard = CAPABILITIES_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let key = plan::key(root);
    let mut known: BTreeMap<String, String> = BTreeMap::new();
    match std::fs::read_to_string(file) {
        Ok(text) => {
            for line in text.lines() {
                if let Some((sid, path)) = line.split_once('\t') {
                    known.insert(path.to_string(), sid.to_string());
                }
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    if let Some(sid) = known.get(&key) {
        return Ok(sid.clone());
    }
    let sid = sid::random_sid_string();
    known.insert(key, sid.clone());
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut text = String::new();
    for (path, sid) in &known {
        text.push_str(&format!("{sid}\t{path}\n"));
    }
    let partial = file.with_extension("partial");
    std::fs::write(&partial, text)?;
    std::fs::rename(&partial, file)?;
    Ok(sid)
}

// ---------------------------------------------------------------------------------------------
// Supervisor

/// `<program> __sandbox-run ...` on Windows: returns the command's exit code, or 125 when the
/// sandbox could not be set up (nothing ran) and 127 when the command could not start.
pub fn supervise_main(args: &[String]) -> i32 {
    let parsed = match parse_supervisor_args(args) {
        Ok(parsed) => parsed,
        Err(e) => {
            eprintln!("{SUPERVISOR_SUBCOMMAND}: {e}");
            return 125;
        }
    };
    let marks = match register(&parsed.registry, &parsed.placeholders, &parsed.caps) {
        Ok(marks) => marks,
        Err(e) => {
            eprintln!("{SUPERVISOR_SUBCOMMAND}: cannot set up the sandbox placeholders in {}: {e}", parsed.registry.display());
            return 125;
        }
    };
    let code = match run(&parsed.caps, &parsed.argv) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("{SUPERVISOR_SUBCOMMAND}: cannot start {} in the sandbox: {e}", parsed.argv[0]);
            127
        }
    };
    release(&parsed.registry, &marks);
    let _ = io::stderr().flush();
    code
}

struct SupervisorArgs {
    registry: PathBuf,
    caps: Vec<String>,
    placeholders: Vec<Placeholder>,
    argv: Vec<String>,
}

fn parse_supervisor_args(args: &[String]) -> Result<SupervisorArgs, String> {
    let mut it = args.iter();
    let (mut registry, mut caps, mut placeholders) = (None, Vec::new(), Vec::new());
    loop {
        match it.next().map(String::as_str) {
            Some("--registry") => registry = Some(PathBuf::from(it.next().ok_or("--registry needs a folder")?)),
            Some("--cap") => caps.push(it.next().ok_or("--cap needs a SID")?.clone()),
            Some("--file") => placeholders.push(Placeholder { path: it.next().ok_or("--file needs a path")?.into(), kind: PlaceholderKind::File }),
            Some("--dir") => placeholders.push(Placeholder { path: it.next().ok_or("--dir needs a path")?.into(), kind: PlaceholderKind::Dir }),
            Some("--") => break,
            Some(other) => return Err(format!("unknown argument {other}")),
            None => return Err("no command after --".into()),
        }
    }
    let argv: Vec<String> = it.cloned().collect();
    if argv.is_empty() {
        return Err("no command after --".into());
    }
    Ok(SupervisorArgs { registry: registry.ok_or("--registry is required")?, caps, placeholders, argv })
}

/// The registry folder of one placeholder path: running sandboxes leave a file named by their
/// supervisor's process id in it.
pub fn marker_dir(registry: &Path, path: &Path) -> PathBuf {
    use sha2::{Digest, Sha256};
    registry.join(hex::encode(Sha256::digest(plan::key(path).as_bytes())))
}

/// The registry's lock, held while recording and releasing.
fn lock(registry: &Path) -> io::Result<std::fs::File> {
    let file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(registry.join(".lock"))?;
    file.lock()?;
    Ok(file)
}

struct Mark {
    dir: PathBuf,
    file: PathBuf,
    placeholder: Placeholder,
}

/// Records each placeholder for this supervisor, creates the missing ones and denies every
/// capability writes to them, before the command starts.
fn register(registry: &Path, placeholders: &[Placeholder], caps: &[String]) -> io::Result<Vec<Mark>> {
    if placeholders.is_empty() {
        return Ok(Vec::new());
    }
    let _lock = lock(registry)?;
    let sids = caps.iter().map(|s| LocalSid::from_string(s)).collect::<io::Result<Vec<_>>>()?;
    let pid = std::process::id().to_string();
    let mut marks = Vec::new();
    for p in placeholders {
        let dir = marker_dir(registry, &p.path);
        std::fs::create_dir_all(&dir)?;
        let file = dir.join(&pid);
        std::fs::write(&file, format!("{:?}\n{}\n", p.kind, p.path.display()))?;
        marks.push(Mark { dir, file, placeholder: p.clone() });
        if std::fs::symlink_metadata(&p.path).is_err() {
            match p.kind {
                PlaceholderKind::Dir => std::fs::create_dir(&p.path)?,
                PlaceholderKind::File => drop(std::fs::OpenOptions::new().write(true).create_new(true).open(&p.path)?),
            }
        }
        for sid in &sids {
            acl::deny_write(&p.path, sid.as_ptr())?;
        }
    }
    Ok(marks)
}

/// Drops this supervisor's records and removes each placeholder no live supervisor holds and
/// that is still empty (codex-rs `remove_synthetic_mount_target`).
fn release(registry: &Path, marks: &[Mark]) {
    if marks.is_empty() {
        return;
    }
    let Ok(_lock) = lock(registry) else { return };
    for mark in marks {
        let _ = std::fs::remove_file(&mark.file);
        let mut active = false;
        if let Ok(entries) = std::fs::read_dir(&mark.dir) {
            for entry in entries.flatten() {
                let pid = entry.file_name().to_str().and_then(|n| n.parse::<u32>().ok());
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

fn process_alive(pid: u32) -> bool {
    // SAFETY: opens a query-only handle, closed by OwnedHandle.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return false;
    }
    // SAFETY: a process handle this function owns.
    let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
    let mut code = 0u32;
    // SAFETY: a process handle with query access and an out pointer.
    let ok = unsafe { GetExitCodeProcess(handle.as_raw_handle() as HANDLE, &mut code) };
    ok != 0 && code == STILL_ACTIVE as u32
}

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

/// codex-rs `quote_windows_arg`: one argument quoted as `CommandLineToArgvW` reads it.
pub fn quote_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.chars().any(|c| matches!(c, ' ' | '\t' | '\n' | '\r' | '"')) {
        return arg.to_string();
    }
    let mut quoted = String::with_capacity(arg.len() + 2);
    quoted.push('"');
    let mut backslashes = 0;
    for ch in arg.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                quoted.push_str(&"\\".repeat(backslashes * 2 + 1));
                quoted.push('"');
                backslashes = 0;
            }
            _ => {
                quoted.push_str(&"\\".repeat(backslashes));
                backslashes = 0;
                quoted.push(ch);
            }
        }
    }
    quoted.push_str(&"\\".repeat(backslashes * 2));
    quoted.push('"');
    quoted
}

/// Starts `argv` with the restricted token on a private window station inside a kill-on-close
/// job, with this process's standard handles, working folder and environment, and waits for it
/// (codex-rs `create_process_as_user` and `run_windows_sandbox_capture`).
fn run(caps: &[String], argv: &[String]) -> io::Result<i32> {
    let base = token::current()?;
    // SAFETY: a token handle with TOKEN_QUERY.
    let mut logon = unsafe { sid::logon_sid(base.as_raw_handle() as HANDLE)? };
    let session = LocalSid::from_string(&sid::random_sid_string())?;
    let restricted_sid = LocalSid::from_string(sid::RESTRICTED)?;
    let cap_sids = caps.iter().map(|s| LocalSid::from_string(s)).collect::<io::Result<Vec<_>>>()?;
    let mut restricting: Vec<&LocalSid> = cap_sids.iter().collect();
    restricting.push(&session);
    restricting.push(&restricted_sid);
    let logon_ptr: *mut std::ffi::c_void = logon.as_mut_ptr().cast();
    let token = token::restricted(&base, &restricting, &[logon_ptr, session.as_ptr()])?;
    let mut station = station::PrivateStation::create(logon_ptr, session.as_ptr())?;
    let job = kill_on_close_job()?;

    let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
    startup.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
    startup.lpDesktop = station.startup_name();
    startup.dwFlags = STARTF_USESTDHANDLES;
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
    let line = argv.iter().map(|a| quote_arg(a)).collect::<Vec<_>>().join(" ");
    let mut line = wide(&line);
    let mut info: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: the restricted token, a writable command line, inherited environment and folder.
    let ok = unsafe {
        CreateProcessAsUserW(
            token.as_raw_handle() as HANDLE,
            std::ptr::null(),
            line.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1,
            CREATE_SUSPENDED,
            std::ptr::null(),
            std::ptr::null(),
            &startup,
            &mut info,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: handles CreateProcessAsUserW returned to this process.
    let (process, thread) = unsafe { (OwnedHandle::from_raw_handle(info.hProcess), OwnedHandle::from_raw_handle(info.hThread)) };
    // SAFETY: a job and a suspended process this process holds.
    if unsafe { AssignProcessToJobObject(job.as_raw_handle() as HANDLE, process.as_raw_handle() as HANDLE) } == 0 {
        let error = io::Error::last_os_error();
        // SAFETY: the suspended process never ran.
        unsafe { TerminateProcess(process.as_raw_handle() as HANDLE, 1) };
        return Err(error);
    }
    // SAFETY: the suspended main thread.
    unsafe { ResumeThread(thread.as_raw_handle() as HANDLE) };
    drop(thread);
    // SAFETY: a process handle this process holds.
    unsafe { WaitForSingleObject(process.as_raw_handle() as HANDLE, INFINITE) };
    let mut code = 1u32;
    // SAFETY: a process handle and an out pointer.
    unsafe { GetExitCodeProcess(process.as_raw_handle() as HANDLE, &mut code) };
    drop(station);
    Ok(code as i32)
}

/// A job that kills the command's whole tree when the supervisor exits.
fn kill_on_close_job() -> io::Result<OwnedHandle> {
    // SAFETY: an unnamed job with default security.
    let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    if job.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a job handle this function owns.
    let job = unsafe { OwnedHandle::from_raw_handle(job) };
    let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: the job above and a limit structure of the right size.
    let ok = unsafe {
        SetInformationJobObject(
            job.as_raw_handle() as HANDLE,
            JobObjectExtendedLimitInformation,
            (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(job)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch() -> (tempfile::TempDir, PathBuf) {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch/platform-sandbox-windows");
        std::fs::create_dir_all(&base).unwrap();
        let dir = tempfile::tempdir_in(&base).unwrap();
        let real = plan::simplify(&std::fs::canonicalize(dir.path()).unwrap());
        (dir, real)
    }

    #[test]
    fn fr_x9l_windows_capability_sids_are_kept_per_root_in_the_state_dir() {
        let (_d, state) = scratch();
        let file = capabilities_in(&state);
        let a = root_sid(&file, Path::new(r"C:\Work\A")).unwrap();
        assert_eq!(root_sid(&file, Path::new(r"c:\work\a")).unwrap(), a);
        let b = root_sid(&file, Path::new(r"C:\Work\B")).unwrap();
        assert_ne!(a, b);
        assert!(a.starts_with("S-1-5-21-"), "{a}");
        assert!(file.starts_with(&state));
        assert_eq!(registry_in(&state), state.join("sandbox-placeholders"));
    }

    #[test]
    fn fr_x9l_windows_supervisor_argv_names_the_capabilities_and_placeholders() {
        let argv = supervisor_argv(
            r"C:\ember-node.exe",
            Path::new(r"C:\state\sandbox-placeholders"),
            ["S-1-5-21-1-2-3-4"].into_iter(),
            &[Placeholder { path: r"C:\p\.git".into(), kind: PlaceholderKind::Dir }],
            vec!["cmd.exe".into(), "/C".into(), "echo hi".into()],
        );
        assert_eq!(
            argv,
            [r"C:\ember-node.exe", "__sandbox-run", "--registry", r"C:\state\sandbox-placeholders", "--cap", "S-1-5-21-1-2-3-4", "--dir", r"C:\p\.git", "--", "cmd.exe", "/C", "echo hi"]
        );
        let parsed = parse_supervisor_args(&argv[2..]).unwrap();
        assert_eq!(parsed.caps, ["S-1-5-21-1-2-3-4"]);
        assert_eq!(parsed.argv, ["cmd.exe", "/C", "echo hi"]);
    }

    #[test]
    fn fr_x9l_windows_arguments_are_quoted_as_codex_quotes_them() {
        assert_eq!(quote_arg("plain"), "plain");
        assert_eq!(quote_arg("two words"), "\"two words\"");
        assert_eq!(quote_arg(r#"say "hi""#), r#""say \"hi\"""#);
        assert_eq!(quote_arg(r"C:\dir with space\"), r#""C:\dir with space\\""#);
        assert_eq!(quote_arg(""), "\"\"");
    }
}
