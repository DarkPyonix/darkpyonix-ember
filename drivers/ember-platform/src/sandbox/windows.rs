//! The Windows enforcer (SPEC `FR-X9l`): codex-rs `windows-sandbox-rs`'s restricted-token
//! backend at rust-v0.167.0 (Apache-2.0, <https://github.com/openai/codex>), as its non-elevated
//! session builds it (`spawn_prep.rs`, `token.rs`, `acl.rs`, `cap.rs`, `desktop.rs`,
//! `wrapper.rs`).
//!
//! [`RestrictedToken::wrap_run`] plans the sandbox ([`plan`]), gives each writable root its
//! capability SID with an inheritable allow-write ACE and each read-only path inside one a
//! deny-write ACE, and rewrites the command to start through the node's supervisor
//! (`<program> __sandbox-run`, as codex-rs's `--run-as-windows-sandbox` wrapper). The supervisor
//! ([`supervise_main`]) creates the missing read-only paths' placeholders, starts the command
//! with a `WRITE_RESTRICTED` token on a private desktop inside a kill-on-close job, waits
//! for it, removes the placeholders no other run holds, and exits with the command's code.
//!
//! Network off, restricted reads and denied reads need codex-rs's elevated backend, which an
//! administrator provisions once with `ember-node sandbox setup` ([`setup`], [`wfp`]); until then
//! [`plan`] refuses them with the reason. On a set-up node the supervisor holds the sandbox
//! accounts' read and deny-read ACEs for the run and starts itself as the run's sandbox account
//! ([`elevated`]); that second supervisor starts the command with the restricted token as above,
//! the account's SID among the restricting SIDs.

pub mod acl;
pub mod elevated;
pub mod plan;
pub mod setup;
pub mod sid;
pub mod station;
pub mod token;
pub mod wfp;

use std::collections::BTreeMap;
use std::io::{self, Write as _};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use windows_sys::Win32::Foundation::{
    SetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, STILL_ACTIVE,
};
use windows_sys::Win32::Storage::FileSystem::{LockFileEx, LOCKFILE_EXCLUSIVE_LOCK};
use windows_sys::Win32::System::Console::{
    GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows_sys::Win32::System::Threading::{
    CreateProcessAsUserW, GetExitCodeProcess, OpenProcess, ResumeThread, TerminateProcess,
    WaitForSingleObject, CREATE_SUSPENDED, INFINITE, PROCESS_INFORMATION,
    PROCESS_QUERY_LIMITED_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOW,
};
use windows_sys::Win32::System::IO::OVERLAPPED;

use self::plan::{Placeholder, PlaceholderKind, Plan};
use self::setup::Account;
use self::sid::LocalSid;
use crate::sandbox::{
    Mechanism, RunContext, Sandbox, SandboxEnforcer, Unavailable, SUPERVISOR_SUBCOMMAND,
};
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
    Unavailable {
        reason: reason.into(),
    }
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

    fn wrap_run(
        &self,
        sandbox: &Sandbox,
        command: &mut CommandSpec,
        run: &RunContext<'_>,
    ) -> Result<Mechanism, Unavailable> {
        let argv = match &command.program {
            Program::Argv(v) if v.is_empty() => {
                return Err(refuse("the sandboxed command is empty"))
            }
            Program::Argv(v) => v.clone(),
            Program::Shell(s) => vec!["cmd.exe".into(), "/C".into(), s.clone()],
        };
        let me = std::env::current_exe().map_err(|e| {
            refuse(format!(
                "cannot find this program to supervise the sandbox: {e}"
            ))
        })?;
        let program = me
            .to_str()
            .ok_or_else(|| refuse(format!("{} is not valid Unicode", me.display())))?
            .to_string();
        let target = Launch {
            state_dir: run.state_dir,
            tmpdir: &crate::sandbox::temp_dir(),
            cwd: &command.cwd,
            program: &program,
            terminal: run.terminal,
        };
        if let Some(argv) = prepare(sandbox, argv, &target)? {
            command.program = Program::Argv(argv);
        }
        Ok(Mechanism::WindowsRestrictedToken)
    }
}

/// Where and how one sandboxed command runs.
pub struct Launch<'a> {
    /// The node's state directory.
    pub state_dir: Option<&'a Path>,
    /// The node's temporary folder.
    pub tmpdir: &'a Path,
    /// The command's folder.
    pub cwd: &'a Path,
    /// The supervisor program (this executable).
    pub program: &'a str,
    /// The command runs under a PTY.
    pub terminal: bool,
}

/// Plans `sandbox`, applies its ACEs and answers the supervisor's argv, or `None` when the
/// command runs unconfined.
pub fn prepare(
    sandbox: &Sandbox,
    argv: Vec<String>,
    target: &Launch<'_>,
) -> Result<Option<Vec<String>>, Unavailable> {
    let state_dir = target.state_dir;
    let registry_for_check = state_dir.map(registry_in);
    let recorded = |p: &Path| {
        registry_for_check
            .as_deref()
            .is_some_and(|r| marker_dir(r, p).is_dir())
    };
    let setup_done = || match state_dir {
        Some(dir) => setup::status(dir).map_err(|missing| setup::not_set_up(Some(dir), &missing)),
        None => Err(setup::not_set_up(None, "this node has no state directory")),
    };
    let confined = match plan::plan(sandbox, target.tmpdir, &recorded, &setup_done)? {
        Plan::Unconfined => return Ok(None),
        Plan::Confined(c) => c,
    };
    let state_dir = state_dir.ok_or_else(|| refuse("the Windows sandbox needs the node's state directory for its capability SIDs, and this node has none"))?;
    if confined.elevated.is_some() && target.terminal {
        return Err(refuse(
            "the elevated Windows sandbox starts the command as a sandbox account, which cannot share the node's terminal; run it without a PTY",
        ));
    }
    let registry = registry_in(state_dir);
    std::fs::create_dir_all(&registry).map_err(|e| {
        refuse(format!(
            "cannot make the sandbox registry {}: {e}",
            registry.display()
        ))
    })?;
    let capabilities = capabilities_in(state_dir);

    let mut caps: Vec<(PathBuf, String, LocalSid)> = Vec::new();
    for root in &confined.write_roots {
        let sid = root_sid(&capabilities, root).map_err(|e| {
            refuse(format!(
                "cannot keep the sandbox capability SIDs in {}: {e}",
                capabilities.display()
            ))
        })?;
        let psid = LocalSid::from_string(&sid).map_err(|e| refuse(e.to_string()))?;
        acl::allow_write(root, psid.as_ptr())
            .map_err(|e| refuse(format!("cannot grant writes on {}: {e}", root.display())))?;
        // Commands write to NUL; a node that may not change the device's DACL (not an
        // administrator, and no earlier run granted it) runs them anyway, and their NUL writes fail.
        let _ = acl::allow_null_device(psid.as_ptr());
        caps.push((root.clone(), sid, psid));
    }
    // A read-only path, and the node's own sandbox files, stay unwritable for every capability
    // of this run (codex-rs `deny_root_capabilities_for_path` takes the overlapping roots; every
    // root is at least as strict).
    let protected = confined.read_only.iter().cloned().chain([
        registry.clone(),
        capabilities.clone(),
        setup::sandbox_dir(state_dir),
    ]);
    for path in protected {
        if !path.exists() {
            continue;
        }
        for (_, _, psid) in &caps {
            acl::deny_write(&path, psid.as_ptr())
                .map_err(|e| refuse(format!("cannot keep {} read-only: {e}", path.display())))?;
        }
    }
    let program = target.program;
    let mut out = supervisor_argv(
        program,
        &registry,
        caps.iter().map(|(_, sid, _)| sid.as_str()),
        &confined.placeholders,
        argv,
    );
    if let Some(run) = &confined.elevated {
        // Validated here so a glob that cannot be expanded refuses the request; the supervisor
        // expands it again when the command starts.
        elevated::expand_deny_globs(&run.deny_globs, target.cwd)?;
        let mut args = vec![
            "--account".to_string(),
            run.account.arg().to_string(),
            "--state".into(),
            state_dir.to_string_lossy().into_owned(),
        ];
        if run.account.reads_all() {
            // The profile entries are the same for every run, so the readers group keeps them
            // (codex-rs `profile_read_roots`). A profile entry the node cannot change (a hive in
            // use) stays unreadable to the command, which is stricter than asked.
            let readers = setup::account_sid(setup::READERS_GROUP).map_err(|e| {
                refuse(format!(
                    "cannot find the group {}: {e}",
                    setup::READERS_GROUP
                ))
            })?;
            let readers = LocalSid::from_string(&readers).map_err(|e| refuse(e.to_string()))?;
            let profile = std::env::var_os("USERPROFILE").map(PathBuf::from);
            let deny = elevated::with_real_paths(&run.deny);
            for path in elevated::without_denied(
                profile
                    .as_deref()
                    .map(elevated::profile_read_roots)
                    .unwrap_or_default(),
                &deny,
            ) {
                let _ = acl::allow_read(&path, readers.as_ptr());
            }
        }
        // Every other grant is the run's own: the supervisor holds it for the account and
        // revokes it when the run ends.
        for path in elevated::run_reads(run.account, target.cwd, &run.read, Path::new(program)) {
            args.push("--read".into());
            args.push(path.to_string_lossy().into_owned());
        }
        for root in &confined.write_roots {
            args.push("--write".into());
            args.push(root.to_string_lossy().into_owned());
        }
        for path in &run.deny {
            args.push("--deny".into());
            args.push(path.to_string_lossy().into_owned());
        }
        for glob in &run.deny_globs {
            args.push("--deny-glob".into());
            args.push(glob.clone());
        }
        // After `<program> __sandbox-run`.
        out.splice(2..2, args);
    }
    Ok(Some(out))
}

/// `<program> __sandbox-run --registry <dir> (--cap <sid>)... (--file|--dir|--deny-dir <path>)...
/// -- <argv>`; an elevated run adds its account and reads after `__sandbox-run`.
pub fn supervisor_argv<'a>(
    program: &str,
    registry: &Path,
    caps: impl Iterator<Item = &'a str>,
    placeholders: &[Placeholder],
    argv: Vec<String>,
) -> Vec<String> {
    let mut out = vec![
        program.to_string(),
        SUPERVISOR_SUBCOMMAND.to_string(),
        "--registry".into(),
        registry.to_string_lossy().into_owned(),
    ];
    for sid in caps {
        out.push("--cap".into());
        out.push(sid.to_string());
    }
    for p in placeholders {
        out.push(match (p.kind, p.deny_read) {
            (_, true) => "--deny-dir".into(),
            (PlaceholderKind::File, false) => "--file".into(),
            (PlaceholderKind::Dir, false) => "--dir".into(),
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
    let code = match parsed.registry.as_deref() {
        Some(registry) => supervise(registry, &parsed),
        // The second supervisor of an elevated run, already the sandbox account: its standard
        // handles are the first supervisor's pipes.
        None => match parsed.pipes.as_ref().map(elevated::open_pipes) {
            Some(Ok(())) => start(&parsed.caps, &parsed.argv, parsed.desktop.as_deref()),
            Some(Err(e)) => {
                eprintln!("{SUPERVISOR_SUBCOMMAND}: cannot open the pipes of the sandbox's standard handles: {e}");
                125
            }
            None => {
                eprintln!("{SUPERVISOR_SUBCOMMAND}: --as-account needs --stdin, --stdout, --stderr and --desktop");
                125
            }
        },
    };
    let _ = io::stderr().flush();
    code
}

/// Starts the command with the restricted token and answers its exit code, or 127. `desktop`
/// is the node's desktop for the second supervisor of an elevated run.
fn start(caps: &[String], argv: &[String], desktop: Option<&str>) -> i32 {
    match run(caps, argv, desktop) {
        Ok(code) => code,
        Err(e) => {
            eprintln!(
                "{SUPERVISOR_SUBCOMMAND}: cannot start {} in the sandbox: {e}",
                argv[0]
            );
            127
        }
    }
}

/// The first supervisor: holds the run's ACEs and placeholders, runs the command (as the sandbox
/// account when elevated) and releases what no other run holds.
fn supervise(registry: &Path, parsed: &SupervisorArgs) -> i32 {
    let holds = match &parsed.elevated {
        None => None,
        Some(run) => match Holds::take(registry, run) {
            Ok(holds) => Some(holds),
            Err(e) => {
                eprintln!(
                    "{SUPERVISOR_SUBCOMMAND}: cannot set up the elevated sandbox for {}: {e}",
                    run.account.username()
                );
                return 125;
            }
        },
    };
    let group = holds.as_ref().map(|h| h.group.as_ptr());
    let marks = match register(registry, &parsed.placeholders, &parsed.caps, group) {
        Ok(marks) => marks,
        Err(e) => {
            eprintln!(
                "{SUPERVISOR_SUBCOMMAND}: cannot set up the sandbox placeholders in {}: {e}",
                registry.display()
            );
            if let Some(holds) = holds {
                holds.release(registry);
            }
            return 125;
        }
    };
    let code = match &parsed.elevated {
        None => start(&parsed.caps, &parsed.argv, None),
        Some(run) => run_elevated(run, parsed),
    };
    release(registry, &marks, group);
    if let Some(holds) = holds {
        holds.release(registry);
    }
    code
}

/// Starts this program again as the run's sandbox account, as the second supervisor, inside a
/// kill-on-close job, and answers its exit code (125 when it could not start).
fn run_elevated(run: &ElevatedArgs, parsed: &SupervisorArgs) -> i32 {
    let username = run.account.username();
    let password = match setup::password(&run.state, run.account) {
        Ok(password) => password,
        Err(e) => {
            eprintln!("{SUPERVISOR_SUBCOMMAND}: cannot read the password of {username}: {e}");
            return 125;
        }
    };
    let me = match std::env::current_exe() {
        Ok(me) => me.to_string_lossy().into_owned(),
        Err(e) => {
            eprintln!("{SUPERVISOR_SUBCOMMAND}: cannot find this program: {e}");
            return 125;
        }
    };
    let account_sid = match setup::account_sid(username) {
        Ok(sid) => sid,
        Err(e) => {
            eprintln!("{SUPERVISOR_SUBCOMMAND}: cannot find the account {username}: {e}");
            return 125;
        }
    };
    // The node makes the run's desktop on its window station and grants it to the account
    // (codex-rs `shared_private_desktop_for_user`): the account may not create one.
    let desktop = match node_desktop(&account_sid) {
        Ok(desktop) => desktop,
        Err(e) => {
            eprintln!(
                "{SUPERVISOR_SUBCOMMAND}: cannot make the sandbox desktop for {username}: {e}"
            );
            return 125;
        }
    };
    let mut tail = vec!["--desktop".to_string(), desktop.name().to_string()];
    for sid in &parsed.caps {
        tail.push("--cap".to_string());
        tail.push(sid.clone());
    }
    tail.push("--".into());
    tail.extend(parsed.argv.iter().cloned());
    // The run's own folder in the account's temporary folder, which the setup made writable to
    // the account; the node's own TEMP is in its profile, which the account cannot write.
    let temp = setup::temp_dir(&run.state, run.account).join(std::process::id().to_string());
    if let Err(e) = std::fs::create_dir_all(&temp) {
        eprintln!(
            "{SUPERVISOR_SUBCOMMAND}: cannot make the sandbox's temporary folder {}: {e}",
            temp.display()
        );
        return 125;
    }
    let job = match kill_on_close_job() {
        Ok(job) => job,
        Err(e) => {
            eprintln!("{SUPERVISOR_SUBCOMMAND}: cannot make the sandbox job: {e}");
            let _ = std::fs::remove_dir_all(&temp);
            return 125;
        }
    };
    let logon = elevated::Logon {
        username,
        password: &password,
        sid: &account_sid,
        desktop: desktop.name(),
    };
    let code = match elevated::run_as(&logon, &me, &tail, &temp, &job) {
        Ok(code) => code,
        Err(e) => {
            eprintln!(
                "{SUPERVISOR_SUBCOMMAND}: {}",
                elevated::start_failure(username, &e, running_as_local_system())
            );
            125
        }
    };
    drop(job);
    drop(desktop);
    let _ = std::fs::remove_dir_all(&temp);
    code
}

/// The desktop of an elevated run: the node's user SID gets full access and the account
/// participant access; the window station lets the account and `RESTRICTED` in. Without the
/// station grant the account's process cannot load `user32`, so a failure fails the run.
fn node_desktop(account_sid: &str) -> io::Result<station::PrivateDesktop> {
    let account = LocalSid::from_string(account_sid)?;
    station::allow_account_on_station(account.as_ptr())?;
    let base = token::current()?;
    // SAFETY: a token handle with TOKEN_QUERY.
    let mut owner = unsafe { sid::user_sid(base.as_raw_handle() as HANDLE)? };
    station::PrivateDesktop::for_account(owner.as_mut_ptr().cast(), account.as_ptr())
}

/// Lets every sandbox token onto the node's window station. A node that may not change the
/// station's DACL runs the command anyway; a command that loads `user32` then fails to start.
fn allow_station() {
    let _ = station::allow_restricted_on_station();
}

/// Whether this process runs as `LocalSystem`, which cannot call `CreateProcessWithLogonW`.
fn running_as_local_system() -> bool {
    let Ok(base) = token::current() else {
        return false;
    };
    // SAFETY: a token handle with TOKEN_QUERY.
    let Ok(mut bytes) = (unsafe { sid::user_sid(base.as_raw_handle() as HANDLE) }) else {
        return false;
    };
    setup::sid_string(bytes.as_mut_ptr().cast()).is_ok_and(|sid| sid == LOCAL_SYSTEM)
}

/// The `LocalSystem` account's SID.
const LOCAL_SYSTEM: &str = "S-1-5-18";

/// What an elevated run's first supervisor holds: the deny-read ACEs of the sandbox group and the
/// account's grants.
struct Holds {
    group: LocalSid,
    account: LocalSid,
    grants: Option<elevated::HeldGrants>,
    denies: Vec<Mark>,
}

impl Holds {
    fn take(registry: &Path, run: &ElevatedArgs) -> io::Result<Holds> {
        let group = LocalSid::from_string(&setup::account_sid(setup::USERS_GROUP)?)?;
        let account = LocalSid::from_string(&setup::account_sid(run.account.username())?)?;
        let cwd = std::env::current_dir()?;
        let mut deny = run.deny.clone();
        deny.extend(
            elevated::expand_deny_globs(&run.deny_globs, &cwd)
                .map_err(|u| io::Error::other(u.reason))?,
        );
        let deny = elevated::with_real_paths(&deny);
        let denies = hold_denies(registry, &deny, group.as_ptr())?;
        let mut holds = Holds {
            group,
            account,
            grants: None,
            denies,
        };
        let read = elevated::without_denied(run.read.clone(), &deny);
        let write = elevated::without_denied(run.write.clone(), &deny);
        match elevated::hold_grants(registry, run.account, holds.account.as_ptr(), &read, &write) {
            Ok(grants) => holds.grants = Some(grants),
            Err(e) => {
                holds.release(registry);
                return Err(e);
            }
        }
        Ok(holds)
    }

    fn release(self, registry: &Path) {
        if let Some(grants) = &self.grants {
            elevated::release_grants(registry, grants, self.account.as_ptr());
        }
        release(registry, &self.denies, Some(self.group.as_ptr()));
    }
}

/// The arguments of an elevated run.
#[derive(Debug)]
struct ElevatedArgs {
    account: Account,
    state: PathBuf,
    read: Vec<PathBuf>,
    write: Vec<PathBuf>,
    deny: Vec<PathBuf>,
    deny_globs: Vec<String>,
}

#[derive(Debug)]
struct SupervisorArgs {
    /// `None` for the second supervisor of an elevated run (`--as-account`).
    registry: Option<PathBuf>,
    /// The second supervisor's standard input, output and error pipes.
    pipes: Option<[String; 3]>,
    /// The second supervisor's desktop, `<station>\<desktop>`, which the node made.
    desktop: Option<String>,
    caps: Vec<String>,
    placeholders: Vec<Placeholder>,
    elevated: Option<ElevatedArgs>,
    argv: Vec<String>,
}

fn parse_supervisor_args(args: &[String]) -> Result<SupervisorArgs, String> {
    let mut it = args.iter();
    let (mut registry, mut caps, mut placeholders, mut as_account) =
        (None, Vec::new(), Vec::new(), false);
    let (mut account, mut state, mut read, mut write, mut deny, mut deny_globs) =
        (None, None, Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let (mut stdin, mut stdout, mut stderr, mut desktop) = (None, None, None, None);
    let value = |it: &mut std::slice::Iter<'_, String>, flag: &str| {
        it.next().cloned().ok_or(format!("{flag} needs a value"))
    };
    loop {
        match it.next().map(String::as_str) {
            Some("--registry") => registry = Some(PathBuf::from(value(&mut it, "--registry")?)),
            Some("--cap") => caps.push(value(&mut it, "--cap")?),
            Some("--file") => placeholders.push(Placeholder::read_only(
                value(&mut it, "--file")?.into(),
                PlaceholderKind::File,
            )),
            Some("--dir") => placeholders.push(Placeholder::read_only(
                value(&mut it, "--dir")?.into(),
                PlaceholderKind::Dir,
            )),
            Some("--deny-dir") => placeholders.push(Placeholder {
                path: value(&mut it, "--deny-dir")?.into(),
                kind: PlaceholderKind::Dir,
                deny_read: true,
            }),
            Some("--as-account") => as_account = true,
            Some("--stdin") => stdin = Some(value(&mut it, "--stdin")?),
            Some("--stdout") => stdout = Some(value(&mut it, "--stdout")?),
            Some("--stderr") => stderr = Some(value(&mut it, "--stderr")?),
            Some("--desktop") => desktop = Some(value(&mut it, "--desktop")?),
            Some("--account") => {
                let arg = value(&mut it, "--account")?;
                account =
                    Some(Account::from_arg(&arg).ok_or(format!("unknown sandbox account {arg}"))?);
            }
            Some("--state") => state = Some(PathBuf::from(value(&mut it, "--state")?)),
            Some("--read") => read.push(PathBuf::from(value(&mut it, "--read")?)),
            Some("--write") => write.push(PathBuf::from(value(&mut it, "--write")?)),
            Some("--deny") => deny.push(PathBuf::from(value(&mut it, "--deny")?)),
            Some("--deny-glob") => deny_globs.push(value(&mut it, "--deny-glob")?),
            Some("--") => break,
            Some(other) => return Err(format!("unknown argument {other}")),
            None => return Err("no command after --".into()),
        }
    }
    let argv: Vec<String> = it.cloned().collect();
    if argv.is_empty() {
        return Err("no command after --".into());
    }
    let elevated = match account {
        Some(account) => Some(ElevatedArgs {
            account,
            state: state.ok_or("--account needs --state")?,
            read,
            write,
            deny,
            deny_globs,
        }),
        None => None,
    };
    if registry.is_none() && !as_account {
        return Err("--registry is required".into());
    }
    let pipes = match (stdin, stdout, stderr) {
        (Some(i), Some(o), Some(e)) => Some([i, o, e]),
        (None, None, None) => None,
        _ => return Err("--stdin, --stdout and --stderr go together".into()),
    };
    if as_account && pipes.is_none() {
        return Err("--as-account needs --stdin, --stdout and --stderr".into());
    }
    if as_account != desktop.is_some() {
        return Err("--desktop goes with --as-account".into());
    }
    Ok(SupervisorArgs {
        registry: if as_account { None } else { registry },
        pipes,
        desktop,
        caps,
        placeholders,
        elevated,
        argv,
    })
}

/// The registry folder of one held path: running sandboxes leave a file named by their
/// supervisor's process id in it.
pub fn marker_dir(registry: &Path, path: &Path) -> PathBuf {
    use sha2::{Digest, Sha256};
    registry.join(hex::encode(Sha256::digest(plan::key(path).as_bytes())))
}

/// The registry folder of one denied path's deny-read ACE.
fn deny_marker_dir(registry: &Path, path: &Path) -> PathBuf {
    marker_dir(
        registry,
        Path::new(&format!("deny-read:{}", path.display())),
    )
}

/// The registry's lock, held while recording and releasing: an exclusive `LockFileEx` lock on
/// `<registry>/.lock`, released when the returned file closes.
fn lock(registry: &Path) -> io::Result<std::fs::File> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(registry.join(".lock"))?;
    let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
    // SAFETY: an open file handle and a zeroed OVERLAPPED for offset 0; the call blocks until the
    // lock is held.
    if unsafe {
        LockFileEx(
            file.as_raw_handle() as HANDLE,
            LOCKFILE_EXCLUSIVE_LOCK,
            0,
            u32::MAX,
            u32::MAX,
            &mut overlapped,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(file)
}

/// What one record in the registry holds.
enum Held {
    Placeholder(Placeholder),
    DenyRead(PathBuf),
}

struct Mark {
    dir: PathBuf,
    file: PathBuf,
    held: Held,
}

fn record(dir: PathBuf, what: String, held: Held) -> io::Result<Mark> {
    std::fs::create_dir_all(&dir)?;
    let file = dir.join(std::process::id().to_string());
    std::fs::write(&file, what)?;
    Ok(Mark { dir, file, held })
}

/// Records each placeholder for this supervisor, creates the missing ones and denies every
/// capability writes to them (and the sandbox group reads of a denied one), before the command
/// starts.
fn register(
    registry: &Path,
    placeholders: &[Placeholder],
    caps: &[String],
    group: Option<*mut std::ffi::c_void>,
) -> io::Result<Vec<Mark>> {
    if placeholders.is_empty() {
        return Ok(Vec::new());
    }
    let _lock = lock(registry)?;
    let sids = caps
        .iter()
        .map(|s| LocalSid::from_string(s))
        .collect::<io::Result<Vec<_>>>()?;
    let mut marks = Vec::new();
    for p in placeholders {
        marks.push(record(
            marker_dir(registry, &p.path),
            format!("{:?}\n{}\n", p.kind, p.path.display()),
            Held::Placeholder(p.clone()),
        )?);
        if std::fs::symlink_metadata(&p.path).is_err() {
            match p.kind {
                PlaceholderKind::Dir => std::fs::create_dir(&p.path)?,
                PlaceholderKind::File => drop(
                    std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&p.path)?,
                ),
            }
        }
        for sid in &sids {
            acl::deny_write(&p.path, sid.as_ptr())?;
        }
        if p.deny_read {
            let group = group.ok_or_else(|| {
                io::Error::other(format!(
                    "{} must not be read, which needs the elevated sandbox",
                    p.path.display()
                ))
            })?;
            acl::deny_read(&p.path, group)?;
        }
    }
    Ok(marks)
}

/// Records each denied path for this supervisor and denies the sandbox group reads of each one
/// that exists (codex-rs `apply_deny_read_acls`).
fn hold_denies(
    registry: &Path,
    deny: &[PathBuf],
    group: *mut std::ffi::c_void,
) -> io::Result<Vec<Mark>> {
    if deny.is_empty() {
        return Ok(Vec::new());
    }
    let lock = lock(registry)?;
    let mut marks = Vec::new();
    let applied = (|| {
        for path in deny {
            marks.push(record(
                deny_marker_dir(registry, path),
                format!("deny-read\n{}\n", path.display()),
                Held::DenyRead(path.clone()),
            )?);
            if path.exists() {
                acl::deny_read(path, group)?;
            }
        }
        Ok(())
    })();
    drop(lock);
    if let Err(e) = applied {
        release(registry, &marks, Some(group));
        return Err(e);
    }
    Ok(marks)
}

/// Drops this supervisor's records and, for each one no live supervisor holds, removes the
/// placeholder if it is still empty (codex-rs `remove_synthetic_mount_target`) or revokes the
/// sandbox group's deny-read ACE.
fn release(registry: &Path, marks: &[Mark], group: Option<*mut std::ffi::c_void>) {
    if marks.is_empty() {
        return;
    }
    let Ok(_lock) = lock(registry) else { return };
    for mark in marks {
        let _ = std::fs::remove_file(&mark.file);
        let mut active = false;
        if let Ok(entries) = std::fs::read_dir(&mark.dir) {
            for entry in entries.flatten() {
                let pid = entry
                    .file_name()
                    .to_str()
                    .and_then(|n| n.parse::<u32>().ok());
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
        match &mark.held {
            Held::Placeholder(p) => remove_placeholder(p),
            Held::DenyRead(path) => {
                if let Some(group) = group {
                    let _ = acl::revoke(path, group);
                }
            }
        }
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
    let Ok(meta) = std::fs::symlink_metadata(&p.path) else {
        return;
    };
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
    if !arg.is_empty()
        && !arg
            .chars()
            .any(|c| matches!(c, ' ' | '\t' | '\n' | '\r' | '"'))
    {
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

/// Starts `argv` with the restricted token on a private desktop inside a kill-on-close job, with
/// this process's standard handles, working folder and environment, and waits for it (codex-rs
/// `create_process_as_user` and `run_windows_sandbox_capture`). `desktop` names the node's
/// desktop of an elevated run; otherwise the run makes its own.
fn run(caps: &[String], argv: &[String], desktop: Option<&str>) -> io::Result<i32> {
    let as_account = desktop.is_some();
    let base = token::current().map_err(at("open this process's token"))?;
    // SAFETY: a token handle with TOKEN_QUERY.
    let mut logon = unsafe { sid::logon_sid(base.as_raw_handle() as HANDLE) }
        .map_err(at("find the logon SID"))?;
    let session = LocalSid::from_string(&sid::random_sid_string())?;
    let restricted_sid = LocalSid::from_string(sid::RESTRICTED)?;
    let cap_sids = caps
        .iter()
        .map(|s| LocalSid::from_string(s))
        .collect::<io::Result<Vec<_>>>()?;
    // The sandbox account's own SID restricts too, so the network filters, which match the
    // account, match the command (codex-rs `create_workspace_write_token_with_caps_and_user_from`).
    let user = if as_account {
        // SAFETY: a token handle with TOKEN_QUERY.
        let mut bytes = unsafe { sid::user_sid(base.as_raw_handle() as HANDLE)? };
        Some(LocalSid::from_string(&setup::sid_string(
            bytes.as_mut_ptr().cast(),
        )?)?)
    } else {
        None
    };
    let mut restricting: Vec<&LocalSid> = cap_sids.iter().collect();
    restricting.extend(user.as_ref());
    restricting.push(&session);
    restricting.push(&restricted_sid);
    let logon_ptr: *mut std::ffi::c_void = logon.as_mut_ptr().cast();
    let token = token::restricted(&base, &restricting, &[logon_ptr, session.as_ptr()])
        .map_err(at("make the restricted token"))?;
    let own = match desktop {
        Some(_) => None,
        None => {
            allow_station();
            Some(
                station::PrivateDesktop::for_run(logon_ptr, session.as_ptr())
                    .map_err(at("make the private desktop"))?,
            )
        }
    };
    let mut desktop_name = wide(
        own.as_ref()
            .map(station::PrivateDesktop::name)
            .or(desktop)
            .unwrap_or_default(),
    );
    let job = kill_on_close_job().map_err(at("make the job"))?;

    let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
    startup.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
    startup.lpDesktop = desktop_name.as_mut_ptr();
    startup.dwFlags = STARTF_USESTDHANDLES;
    // SAFETY: this process's standard handles; each valid one is made inheritable.
    unsafe {
        for (kind, slot) in [
            (STD_INPUT_HANDLE, &mut startup.hStdInput),
            (STD_OUTPUT_HANDLE, &mut startup.hStdOutput),
            (STD_ERROR_HANDLE, &mut startup.hStdError),
        ] {
            let handle = GetStdHandle(kind);
            if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
                SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT);
                *slot = handle;
            }
        }
    }
    let line = argv
        .iter()
        .map(|a| quote_arg(a))
        .collect::<Vec<_>>()
        .join(" ");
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
        return Err(at("CreateProcessAsUserW")(io::Error::last_os_error()));
    }
    // SAFETY: handles CreateProcessAsUserW returned to this process.
    let (process, thread) = unsafe {
        (
            OwnedHandle::from_raw_handle(info.hProcess),
            OwnedHandle::from_raw_handle(info.hThread),
        )
    };
    // SAFETY: a job and a suspended process this process holds.
    if unsafe {
        AssignProcessToJobObject(
            job.as_raw_handle() as HANDLE,
            process.as_raw_handle() as HANDLE,
        )
    } == 0
    {
        let error = at("put the command in its job")(io::Error::last_os_error());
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
    drop(own);
    Ok(code as i32)
}

/// Names the step of [`run`] that failed, keeping the error's kind.
fn at(step: &'static str) -> impl FnOnce(io::Error) -> io::Error {
    move |e| io::Error::new(e.kind(), format!("{step}: {e}"))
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
        let base =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch/platform-sandbox-windows");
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
            &[
                Placeholder::read_only(r"C:\p\.git".into(), PlaceholderKind::Dir),
                Placeholder {
                    path: r"C:\p\later.env".into(),
                    kind: PlaceholderKind::Dir,
                    deny_read: true,
                },
            ],
            vec!["cmd.exe".into(), "/C".into(), "echo hi".into()],
        );
        assert_eq!(
            argv,
            [
                r"C:\ember-node.exe",
                "__sandbox-run",
                "--registry",
                r"C:\state\sandbox-placeholders",
                "--cap",
                "S-1-5-21-1-2-3-4",
                "--dir",
                r"C:\p\.git",
                "--deny-dir",
                r"C:\p\later.env",
                "--",
                "cmd.exe",
                "/C",
                "echo hi"
            ]
        );
        let parsed = parse_supervisor_args(&argv[2..]).unwrap();
        assert_eq!(parsed.caps, ["S-1-5-21-1-2-3-4"]);
        assert_eq!(parsed.argv, ["cmd.exe", "/C", "echo hi"]);
        assert!(parsed.placeholders[1].deny_read && parsed.elevated.is_none());
        assert_eq!(
            parsed.registry.as_deref(),
            Some(Path::new(r"C:\state\sandbox-placeholders"))
        );
    }

    #[test]
    fn fr_x9l_windows_elevated_supervisor_arguments_name_the_account_and_its_reads() {
        let args: Vec<String> = [
            "--account",
            "limited-offline",
            "--state",
            r"C:\state",
            "--read",
            r"C:\data",
            "--write",
            r"C:\work",
            "--deny",
            r"C:\work\secret",
            "--deny-glob",
            "**/*.pem",
            "--registry",
            r"C:\state\sandbox-placeholders",
            "--",
            "cmd.exe",
        ]
        .iter()
        .map(|a| a.to_string())
        .collect();
        let parsed = parse_supervisor_args(&args).unwrap();
        let run = parsed.elevated.unwrap();
        assert_eq!(run.account, Account::LimitedOffline);
        assert_eq!(run.state, PathBuf::from(r"C:\state"));
        assert_eq!(
            (run.read, run.write, run.deny),
            (
                vec![PathBuf::from(r"C:\data")],
                vec![PathBuf::from(r"C:\work")],
                vec![PathBuf::from(r"C:\work\secret")]
            )
        );
        assert_eq!(run.deny_globs, ["**/*.pem"]);

        // The second supervisor, already the sandbox account, has no registry and names the
        // pipes of its standard handles.
        let pipes = [
            r"\\.\pipe\ember-sandbox-1-in",
            r"\\.\pipe\ember-sandbox-1-out",
            r"\\.\pipe\ember-sandbox-1-err",
        ];
        let desk = r"Service-0x0-3e7$\EmberSandboxDesktop1";
        let inner: Vec<String> = [
            "--as-account",
            "--stdin",
            pipes[0],
            "--stdout",
            pipes[1],
            "--stderr",
            pipes[2],
            "--desktop",
            desk,
            "--cap",
            "S-1-5-21-1-2-3-4",
            "--",
            "cmd.exe",
        ]
        .iter()
        .map(|a| a.to_string())
        .collect();
        let parsed = parse_supervisor_args(&inner).unwrap();
        assert!(parsed.registry.is_none() && parsed.elevated.is_none());
        assert_eq!(parsed.pipes, Some(pipes.map(String::from)));
        assert_eq!(parsed.desktop.as_deref(), Some(desk));
        let no_desktop: Vec<String> = inner[..7]
            .iter()
            .cloned()
            .chain(["--".to_string(), "x".to_string()])
            .collect();
        assert!(parse_supervisor_args(&no_desktop)
            .unwrap_err()
            .contains("--desktop"));
        assert!(parse_supervisor_args(&inner[1..])
            .unwrap_err()
            .contains("--registry"));
        let no_pipes: Vec<String> = ["--as-account", "--", "cmd.exe"]
            .iter()
            .map(|a| a.to_string())
            .collect();
        assert!(parse_supervisor_args(&no_pipes)
            .unwrap_err()
            .contains("--stdin"));
        assert!(parse_supervisor_args(
            &inner[..3]
                .iter()
                .cloned()
                .chain(["--".to_string(), "x".to_string()])
                .collect::<Vec<_>>()
        )
        .unwrap_err()
        .contains("go together"));
        assert!(parse_supervisor_args(
            &args[..2]
                .iter()
                .cloned()
                .chain(["--".to_string(), "x".to_string()])
                .collect::<Vec<_>>()
        )
        .unwrap_err()
        .contains("--state"));
    }

    #[test]
    fn fr_x9l_windows_denied_paths_and_placeholders_are_recorded_apart() {
        let registry = Path::new(r"C:\state\sandbox-placeholders");
        let path = Path::new(r"C:\work\secret");
        assert_ne!(deny_marker_dir(registry, path), marker_dir(registry, path));
        assert_eq!(
            deny_marker_dir(registry, path),
            deny_marker_dir(registry, Path::new(r"c:\WORK\secret"))
        );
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
