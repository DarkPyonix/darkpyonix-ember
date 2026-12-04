//! SPEC `FR-X9l` on Windows: commands run through the restricted-token enforcer write only where
//! their sandbox allows, and after the elevated backend's setup network-off and deny-read runs are
//! enforced. The test binary is its own supervisor (`harness = false`): the enforcer starts
//! `<this binary> __sandbox-run ...`, and `main` hands that to the driver as ember-node's `main`
//! does; it is also the probe the sandboxed runs start (`__probe-connect`, `__probe-read`). The
//! setup tests change the machine (local accounts, groups, a logon right, WFP filters) and need
//! an administrator, so they run only when `EMBER_TEST_WINDOWS_SANDBOX_SETUP=1` is set, as the
//! CI runner sets it; otherwise they report that they are skipped. Every path, the node state directory
//! included, is in the repository's `.scratch/`. Elsewhere than Windows the test reports that it
//! does not apply.

#[cfg(windows)]
mod windows {
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    use ember_platform::sandbox::windows::plan::simplify;
    use ember_platform::sandbox::windows::setup;

    use super::{ERROR_ACCESS_DENIED, PROBE_ECHOED, PROBE_REFUSED, PROBE_STDERR};
    use ember_platform::sandbox::{Access, RunContext, Sandbox, SandboxPath, Target};
    use ember_platform::types::{CommandSpec, Program};

    struct Scratch {
        _dir: tempfile::TempDir,
        root: PathBuf,
        state: PathBuf,
    }

    fn scratch() -> Scratch {
        let base = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../.scratch/platform-sandbox-windows-run");
        std::fs::create_dir_all(&base).unwrap();
        let dir = tempfile::tempdir_in(&base).unwrap();
        let real = simplify(&std::fs::canonicalize(dir.path()).unwrap());
        let (root, state) = (real.join("root"), real.join("state"));
        std::fs::create_dir_all(root.join("proj")).unwrap();
        std::fs::create_dir_all(root.join("outside")).unwrap();
        std::fs::create_dir_all(&state).unwrap();
        Scratch {
            _dir: dir,
            root,
            state,
        }
    }

    fn entry(path: &Path, access: Access) -> SandboxPath {
        SandboxPath {
            target: Target::Path(path.to_path_buf()),
            access,
        }
    }

    fn sandbox(paths: Vec<SandboxPath>) -> Sandbox {
        Sandbox {
            read_all: true,
            paths,
            network: true,
            deny_read_globs: vec![],
        }
    }

    fn command(argv: Vec<String>, cwd: &Path) -> CommandSpec {
        CommandSpec {
            program: Program::Argv(argv),
            cwd: cwd.to_path_buf(),
            env: Default::default(),
            env_clear: false,
        }
    }

    /// Runs `cmd.exe /C <line>` under `sandbox` and answers whether it exited with 0.
    fn run(s: &Scratch, sandbox: &Sandbox, line: &str) -> bool {
        run_argv(
            s,
            sandbox,
            vec!["cmd.exe".into(), "/C".into(), line.into()],
            &s.root,
        ) == Some(0)
    }

    /// Runs `argv` in `cwd` under `sandbox` and answers its exit code.
    fn run_argv(s: &Scratch, sandbox: &Sandbox, argv: Vec<String>, cwd: &Path) -> Option<i32> {
        let mut command = command(argv, cwd);
        let run = RunContext {
            terminal: false,
            state_dir: Some(&s.state),
        };
        ember_platform::sandbox::enforcer()
            .wrap_run(sandbox, &mut command, &run)
            .expect("the sandbox is enforced");
        let Program::Argv(argv) = &command.program else {
            panic!("the enforcer answers an argv")
        };
        assert_eq!(
            argv[1],
            ember_platform::sandbox::SUPERVISOR_SUBCOMMAND,
            "{argv:?}"
        );
        let out = Command::new(&argv[0])
            .args(&argv[1..])
            .current_dir(cwd)
            .output()
            .unwrap();
        eprintln!(
            "{argv:?}: {:?} {} {}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        out.status.code()
    }

    /// This test binary run as a probe: `__probe-connect <port>` or `__probe-read <path>`.
    fn probe(args: &[&str]) -> Vec<String> {
        let me = std::env::current_exe()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        std::iter::once(me)
            .chain(args.iter().map(|a| a.to_string()))
            .collect()
    }

    fn icacls_grant(path: &Path, sid: &str) {
        let status = Command::new("icacls")
            .arg(path)
            .args(["/grant", &format!("*{sid}:(OI)(CI)F")])
            .status()
            .unwrap();
        assert!(status.success(), "icacls {} {sid}", path.display());
    }

    pub fn fr_x9l_windows_denied_write_fails_and_allowed_write_succeeds() {
        let s = scratch();
        let sb = sandbox(vec![entry(&s.root.join("proj"), Access::Write)]);
        let allowed = s.root.join("proj").join("ok.txt");
        assert!(run(&s, &sb, &format!("echo x> {}", allowed.display())));
        assert!(allowed.is_file(), "the allowed write landed");
        let denied = s.root.join("outside").join("no.txt");
        assert!(!run(&s, &sb, &format!("echo x> {}", denied.display())));
        assert!(!denied.exists(), "the denied write did not land");
        // Writing to NUL still works: the run's capability SID may write the null device.
        assert!(run(&s, &sb, "echo x> NUL"));
    }

    pub fn fr_x9l_windows_everyone_writable_folders_stay_read_only() {
        let s = scratch();
        let open = s.root.join("outside");
        // Everyone, Authenticated Users and Users may write here; the sandbox still may not.
        icacls_grant(&open, "S-1-1-0");
        icacls_grant(&open, "S-1-5-11");
        icacls_grant(&open, "S-1-5-32-545");
        let sb = sandbox(vec![entry(&s.root.join("proj"), Access::Write)]);
        let target = open.join("everyone.txt");
        assert!(!run(&s, &sb, &format!("echo x> {}", target.display())));
        assert!(
            !target.exists(),
            "a broad write grant does not reach the sandbox"
        );
    }

    pub fn fr_x9l_windows_read_only_entries_inside_a_writable_root() {
        let s = scratch();
        let proj = s.root.join("proj");
        std::fs::create_dir_all(proj.join(".git")).unwrap();
        let sb = sandbox(vec![
            entry(&proj, Access::Write),
            entry(&proj.join(".git"), Access::Read),
            entry(&proj.join(".codex"), Access::Read),
            entry(&proj.join("notes.txt"), Access::Read),
        ]);
        assert!(!run(
            &s,
            &sb,
            &format!("echo x> {}", proj.join(".git").join("config").display())
        ));
        assert!(!proj.join(".git").join("config").exists());
        // Missing read-only paths get placeholders: they cannot be created or removed, and they
        // are gone after the run.
        assert!(!run(
            &s,
            &sb,
            &format!("echo x> {}", proj.join(".codex").join("f").display())
        ));
        assert!(!run(
            &s,
            &sb,
            &format!("echo x> {}", proj.join("notes.txt").display())
        ));
        assert!(!run(
            &s,
            &sb,
            &format!("rmdir {}", proj.join(".codex").display())
        ));
        assert!(
            !proj.join(".codex").exists(),
            "the placeholder folder was removed after the run"
        );
        assert!(
            !proj.join("notes.txt").exists(),
            "the placeholder file was removed after the run"
        );
        assert!(run(
            &s,
            &sb,
            &format!("echo x> {}", proj.join("free.txt").display())
        ));
    }

    pub fn fr_x9l_windows_network_off_or_deny_read_before_setup_is_refused_with_the_reason() {
        let s = scratch();
        let run = RunContext {
            terminal: false,
            state_dir: Some(&s.state),
        };
        let mut cmd = command(vec!["cmd.exe".into()], &s.root);
        let mut off = sandbox(vec![entry(&s.root.join("proj"), Access::Write)]);
        off.network = false;
        let err = ember_platform::sandbox::enforcer()
            .wrap_run(&off, &mut cmd, &run)
            .unwrap_err();
        assert!(
            err.reason.contains("network off") && err.reason.contains("ember-node sandbox setup"),
            "{err}"
        );
        let deny = sandbox(vec![
            entry(&s.root.join("proj"), Access::Write),
            entry(&s.root.join("proj").join("secret"), Access::Deny),
        ]);
        let err = ember_platform::sandbox::enforcer()
            .wrap_run(&deny, &mut cmd, &run)
            .unwrap_err();
        assert!(
            err.reason.contains("denies reads") && err.reason.contains("ember-node sandbox setup"),
            "{err}"
        );
        assert_eq!(
            cmd.program,
            Program::Argv(vec!["cmd.exe".into()]),
            "a refused command is left as it was"
        );
    }

    /// A listener on 127.0.0.1 counting the connections it accepts.
    fn listener() -> (u16, Arc<AtomicUsize>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let accepted = Arc::new(AtomicUsize::new(0));
        let count = accepted.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                if stream.is_ok() {
                    count.fetch_add(1, Ordering::SeqCst);
                }
            }
        });
        (port, accepted)
    }

    pub fn fr_x9l_windows_after_setup_network_off_cannot_reach_a_local_listener() {
        let s = scratch();
        let report = setup::run(&s.state).expect("the setup runs on an administrator runner");
        eprintln!("{}", report.join("\n"));
        assert_eq!(setup::status(&s.state), Ok(()), "the node sees the setup");
        // The accounts are hidden from the sign-in screen.
        let key = format!(r"HKLM\{}", setup::HIDDEN_USERS_KEY);
        for account in setup::Account::ALL {
            let out = Command::new("reg")
                .args(["query", &key, "/v", account.username()])
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&out.stdout);
            assert!(
                out.status.success() && text.contains("REG_DWORD") && text.contains("0x0"),
                "{} is hidden: {text}",
                account.username()
            );
        }
        // Only the accounts that read everything are in Users (S-1-5-32-545).
        let out = Command::new("powershell")
            .args([
                "-NoProfile",
                "-Command",
                "Get-LocalGroupMember -SID S-1-5-32-545 | ForEach-Object { $_.Name }",
            ])
            .output()
            .unwrap();
        let members = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success(),
            "Users members: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        for account in setup::Account::ALL {
            let listed = members
                .lines()
                .any(|line| line.trim().rsplit('\\').next() == Some(account.username()));
            assert_eq!(
                listed,
                account.reads_all(),
                "{} in Users: {members}",
                account.username()
            );
        }
        let (port, accepted) = listener();
        let port = port.to_string();
        let proj = s.root.join("proj");
        let mut sb = sandbox(vec![entry(&proj, Access::Write)]);
        // With the network on the probe connects.
        assert_eq!(
            run_argv(&s, &sb, probe(&["__probe-connect", &port]), &proj),
            Some(0)
        );
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert_eq!(accepted.load(Ordering::SeqCst), 1);
        // With it off the probe runs as the offline account and cannot open the connection.
        sb.network = false;
        assert_eq!(
            run_argv(&s, &sb, probe(&["__probe-connect", &port]), &proj),
            Some(PROBE_REFUSED)
        );
        // And without full reads (the limited offline account) neither.
        sb.read_all = false;
        assert_eq!(
            run_argv(&s, &sb, probe(&["__probe-connect", &port]), &proj),
            Some(PROBE_REFUSED)
        );
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert_eq!(
            accepted.load(Ordering::SeqCst),
            1,
            "no sandboxed connection reached the listener"
        );
        // The command still writes its writable root.
        sb.read_all = true;
        assert!(run(
            &s,
            &sb,
            &format!("echo x> {}", proj.join("offline.txt").display())
        ));
        assert!(proj.join("offline.txt").is_file());
    }

    pub fn fr_x9l_windows_after_setup_a_denied_read_fails_with_access_denied() {
        let s = scratch();
        setup::run(&s.state).expect("the setup runs on an administrator runner");
        let proj = s.root.join("proj");
        let (secret, free) = (proj.join("secret.txt"), proj.join("free.txt"));
        std::fs::write(&secret, "secret").unwrap();
        std::fs::write(&free, "free").unwrap();
        std::fs::write(proj.join("key.pem"), "key").unwrap();
        let mut sb = sandbox(vec![
            entry(&proj, Access::Write),
            entry(&secret, Access::Deny),
        ]);
        sb.deny_read_globs = vec!["*.pem".into()];
        let read = |sb: &Sandbox, path: &Path| {
            run_argv(
                &s,
                sb,
                probe(&["__probe-read", &path.to_string_lossy()]),
                &proj,
            )
        };
        assert_eq!(
            read(&sb, &secret),
            Some(ERROR_ACCESS_DENIED),
            "the denied file is not readable"
        );
        assert_eq!(
            read(&sb, &proj.join("key.pem")),
            Some(ERROR_ACCESS_DENIED),
            "the glob match is not readable"
        );
        assert_eq!(
            read(&sb, &free),
            Some(0),
            "the rest of the writable root is readable"
        );
        // A missing denied path cannot be created and read back.
        let later = proj.join("later.env");
        sb.paths.push(entry(&later, Access::Deny));
        assert!(!run(
            &s,
            &sb,
            &format!("echo x> {}", later.join("f").display())
        ));
        assert!(
            !later.exists(),
            "the placeholder of the missing denied path was removed after the run"
        );
        // The deny ends with the run: a sandbox without it reads the file.
        sb.paths.truncate(1);
        sb.deny_read_globs.clear();
        sb.network = false;
        assert_eq!(read(&sb, &secret), Some(0));
        // A limited run reads its entries.
        let data = s.root.join("outside");
        std::fs::write(data.join("data.txt"), "data").unwrap();
        sb.read_all = false;
        sb.paths.push(entry(&data, Access::Read));
        assert_eq!(read(&sb, &data.join("data.txt")), Some(0));
        assert_eq!(read(&sb, &free), Some(0));
    }

    /// Wraps `argv` for `sandbox` and starts the supervisor with piped standard handles, as the
    /// node starts it.
    fn spawn_piped(
        s: &Scratch,
        sandbox: &Sandbox,
        argv: Vec<String>,
        cwd: &Path,
    ) -> std::process::Child {
        let mut command = command(argv, cwd);
        let run = RunContext {
            terminal: false,
            state_dir: Some(&s.state),
        };
        ember_platform::sandbox::enforcer()
            .wrap_run(sandbox, &mut command, &run)
            .expect("the sandbox is enforced");
        let Program::Argv(argv) = &command.program else {
            panic!("the enforcer answers an argv")
        };
        Command::new(&argv[0])
            .args(&argv[1..])
            .current_dir(cwd)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    }

    pub fn fr_x9l_windows_after_setup_elevated_stdio_crosses_the_pipes_byte_for_byte() {
        use std::io::Write as _;
        let s = scratch();
        setup::run(&s.state).expect("the setup runs on an administrator runner");
        let proj = s.root.join("proj");
        let input: Vec<u8> = b"line one\r\nbinary \x00\xff\xfe\x80 end\n"
            .iter()
            .copied()
            .chain((0..=255u8).cycle().take(200_000))
            .collect();
        for read_all in [true, false] {
            let mut sb = sandbox(vec![entry(&proj, Access::Write)]);
            sb.network = false;
            sb.read_all = read_all;
            let mut child = spawn_piped(&s, &sb, probe(&["__probe-echo"]), &proj);
            let mut stdin = child.stdin.take().unwrap();
            let data = input.clone();
            let writer = std::thread::spawn(move || {
                stdin.write_all(&data).unwrap();
                // Dropping stdin ends the command's input.
            });
            let out = child.wait_with_output().unwrap();
            writer.join().unwrap();
            assert_eq!(
                out.status.code(),
                Some(PROBE_ECHOED),
                "read_all {read_all}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert!(
                out.stdout == input,
                "read_all {read_all}: stdout is the input byte for byte ({} of {} bytes)",
                out.stdout.len(),
                input.len()
            );
            assert_eq!(
                out.stderr, PROBE_STDERR,
                "read_all {read_all}: stderr byte for byte"
            );
        }
    }

    pub fn fr_x9l_windows_after_setup_elevated_runs_write_their_own_temp() {
        let s = scratch();
        setup::run(&s.state).expect("the setup runs on an administrator runner");
        let proj = s.root.join("proj");
        for (read_all, account) in [
            (true, setup::Account::Offline),
            (false, setup::Account::LimitedOffline),
        ] {
            let mut sb = sandbox(vec![entry(&proj, Access::Write)]);
            sb.network = false;
            sb.read_all = read_all;
            let mut command = command(probe(&["__probe-temp"]), &proj);
            let run = RunContext {
                terminal: false,
                state_dir: Some(&s.state),
            };
            ember_platform::sandbox::enforcer()
                .wrap_run(&sb, &mut command, &run)
                .unwrap();
            let Program::Argv(argv) = &command.program else {
                panic!()
            };
            let out = Command::new(&argv[0])
                .args(&argv[1..])
                .current_dir(&proj)
                .output()
                .unwrap();
            let temp = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
            assert_eq!(
                out.status.code(),
                Some(0),
                "{account:?} writes its TEMP {}: {}",
                temp.display(),
                String::from_utf8_lossy(&out.stderr)
            );
            assert!(
                temp.starts_with(setup::temp_dir(&s.state, account)),
                "{account:?}: TEMP {} is in the account's folder",
                temp.display()
            );
            assert!(
                !temp.exists(),
                "the run's TEMP {} is removed after the run",
                temp.display()
            );
        }
    }

    pub fn fr_x9l_windows_after_setup_a_later_run_cannot_write_an_earlier_runs_root() {
        let s = scratch();
        setup::run(&s.state).expect("the setup runs on an administrator runner");
        let (x, y) = (s.root.join("proj"), s.root.join("outside"));
        for read_all in [true, false] {
            let mut first = sandbox(vec![entry(&x, Access::Write)]);
            first.network = false;
            first.read_all = read_all;
            let earlier = x.join(format!("first-{read_all}.txt"));
            let line = |path: &Path| {
                vec![
                    "cmd.exe".to_string(),
                    "/C".into(),
                    format!("echo x> {}", path.display()),
                ]
            };
            assert_eq!(
                run_argv(&s, &first, line(&earlier), &x),
                Some(0),
                "read_all {read_all}: the first run writes its root"
            );
            assert!(earlier.is_file());
            let mut second = sandbox(vec![entry(&y, Access::Write)]);
            second.network = false;
            second.read_all = read_all;
            let later = x.join(format!("second-{read_all}.txt"));
            assert_ne!(
                run_argv(&s, &second, line(&later), &y),
                Some(0),
                "read_all {read_all}: the second run cannot write the first run's root"
            );
            assert!(!later.exists());
        }
    }
}

/// The probe's exit code when its connection is refused or blocked.
const PROBE_REFUSED: i32 = 3;
/// `__probe-echo`'s exit code.
#[cfg_attr(not(windows), allow(dead_code))]
const PROBE_ECHOED: i32 = 7;
/// What `__probe-echo` writes to its standard error: not UTF-8, so a relay that changes bytes
/// shows.
#[cfg_attr(not(windows), allow(dead_code))]
const PROBE_STDERR: &[u8] = b"err \xff\x00\r\n";
/// `ERROR_ACCESS_DENIED`, the probe's exit code when a read is denied.
#[cfg_attr(not(windows), allow(dead_code))]
const ERROR_ACCESS_DENIED: i32 = 5;

/// `__probe-connect <port>`: 0 when a TCP connection to 127.0.0.1 opens, else [`PROBE_REFUSED`].
/// `__probe-read <path>`: 0 when the file reads, else the OS error code.
/// `__probe-echo`: copies its standard input to its standard output until the input ends, writes
/// [`PROBE_STDERR`] to its standard error and exits with [`PROBE_ECHOED`].
/// `__probe-temp`: writes a file in `%TEMP%`, prints `%TEMP%` and exits with 0, else the OS
/// error code.
fn probe_main(args: &[String]) -> Option<i32> {
    use std::io::{Read as _, Write as _};
    match args.get(1).map(String::as_str) {
        Some("__probe-echo") => {
            let mut input = Vec::new();
            if let Err(e) = std::io::stdin().lock().read_to_end(&mut input) {
                eprintln!("read stdin: {e}");
                return Some(1);
            }
            let mut out = std::io::stdout().lock();
            let mut err = std::io::stderr().lock();
            let written = out
                .write_all(&input)
                .and_then(|()| out.flush())
                .and_then(|()| err.write_all(PROBE_STDERR))
                .and_then(|()| err.flush());
            Some(if written.is_ok() { PROBE_ECHOED } else { 1 })
        }
        Some("__probe-temp") => {
            let temp = std::env::var_os("TEMP")?;
            println!("{}", std::path::Path::new(&temp).display());
            Some(
                match std::fs::write(std::path::Path::new(&temp).join("probe.txt"), "x") {
                    Ok(()) => 0,
                    Err(e) => {
                        eprintln!("write in {}: {e}", std::path::Path::new(&temp).display());
                        e.raw_os_error().unwrap_or(1)
                    }
                },
            )
        }
        Some("__probe-connect") => {
            let port: u16 = args.get(2)?.parse().ok()?;
            let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
            Some(
                match std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_secs(5))
                {
                    Ok(_) => 0,
                    Err(e) => {
                        eprintln!("connect 127.0.0.1:{port}: {e}");
                        PROBE_REFUSED
                    }
                },
            )
        }
        Some("__probe-read") => Some(match std::fs::read(args.get(2)?) {
            Ok(_) => 0,
            Err(e) => {
                eprintln!("read {}: {e}", args[2]);
                e.raw_os_error().unwrap_or(1)
            }
        }),
        _ => None,
    }
}

/// The setup tests change the machine, so they run only when this is `1`.
#[cfg(windows)]
const SETUP_OPT_IN: &str = "EMBER_TEST_WINDOWS_SANDBOX_SETUP";

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some(ember_platform::sandbox::SUPERVISOR_SUBCOMMAND) {
        std::process::exit(ember_platform::sandbox::supervisor_main(&args[2..]));
    }
    if let Some(code) = probe_main(&args) {
        std::process::exit(code);
    }
    #[cfg(windows)]
    {
        let tests: [(&str, fn()); 9] = [
            ("fr_x9l_windows_denied_write_fails_and_allowed_write_succeeds", windows::fr_x9l_windows_denied_write_fails_and_allowed_write_succeeds),
            ("fr_x9l_windows_everyone_writable_folders_stay_read_only", windows::fr_x9l_windows_everyone_writable_folders_stay_read_only),
            ("fr_x9l_windows_read_only_entries_inside_a_writable_root", windows::fr_x9l_windows_read_only_entries_inside_a_writable_root),
            (
                "fr_x9l_windows_network_off_or_deny_read_before_setup_is_refused_with_the_reason",
                windows::fr_x9l_windows_network_off_or_deny_read_before_setup_is_refused_with_the_reason,
            ),
            (
                "fr_x9l_windows_after_setup_network_off_cannot_reach_a_local_listener",
                windows::fr_x9l_windows_after_setup_network_off_cannot_reach_a_local_listener,
            ),
            (
                "fr_x9l_windows_after_setup_a_denied_read_fails_with_access_denied",
                windows::fr_x9l_windows_after_setup_a_denied_read_fails_with_access_denied,
            ),
            (
                "fr_x9l_windows_after_setup_elevated_stdio_crosses_the_pipes_byte_for_byte",
                windows::fr_x9l_windows_after_setup_elevated_stdio_crosses_the_pipes_byte_for_byte,
            ),
            ("fr_x9l_windows_after_setup_elevated_runs_write_their_own_temp", windows::fr_x9l_windows_after_setup_elevated_runs_write_their_own_temp),
            (
                "fr_x9l_windows_after_setup_a_later_run_cannot_write_an_earlier_runs_root",
                windows::fr_x9l_windows_after_setup_a_later_run_cannot_write_an_earlier_runs_root,
            ),
        ];
        let filter = args.iter().skip(1).find(|a| !a.starts_with('-')).cloned();
        let setup_opted_in = std::env::var_os(SETUP_OPT_IN).is_some_and(|v| v == "1");
        let mut failed = 0;
        for (name, test) in tests {
            if filter.as_deref().is_some_and(|f| !name.contains(f)) {
                continue;
            }
            if name.contains("_after_setup_") && !setup_opted_in {
                println!("test {name} ... skipped ({SETUP_OPT_IN} is not 1)");
                continue;
            }
            match std::panic::catch_unwind(test) {
                Ok(()) => println!("test {name} ... ok"),
                Err(_) => {
                    println!("test {name} ... FAILED");
                    failed += 1;
                }
            }
        }
        if failed > 0 {
            std::process::exit(1);
        }
    }
    #[cfg(not(windows))]
    println!("fr_x9l_windows_sandbox: the Windows enforcer is tested on Windows only");
}
